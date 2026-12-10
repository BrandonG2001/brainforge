//! The BrainForge main window: ribbon, settings, and either the vault picker or the
//! open vault's workspace.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use eframe::{App, CreationContext, Frame};
use egui::{
    Align, CentralPanel, Context, Event, IconData, Key, KeyboardShortcut, Layout, Panel, RichText,
    ScrollArea, TextEdit, Ui, ViewportCommand, Window,
};

use crate::attachments::{ImageClipboard, SystemClipboard};
use crate::commands::{Command, Hotkeys, format_shortcut};
use crate::config::{AppConfig, default_cache_dir, default_config_path};
use crate::icons::{Icon, icon_button};
use crate::palette::CommandPalette;
use crate::picker::{self, FolderDialog, NativeFolderDialog, PickerAction, PickerState};
use crate::theme::ThemeChoice;
use crate::workspace::{Workspace, WorkspaceIo};

/// Display name shown in the title bar and used for platform directories.
pub const APP_NAME: &str = "BrainForge";

/// Smallest and largest UI zoom factor reachable with Ctrl+scroll.
const ZOOM_RANGE: std::ops::RangeInclusive<f32> = 0.5..=3.0;

/// Zoom change per Ctrl+= or Ctrl+- press.
const ZOOM_STEP: f32 = 1.1;

/// Width of the icon ribbon on the far left.
const RIBBON_WIDTH: f32 = 40.0;

/// 512x512 application icon. `include_bytes!` embeds the file in the executable at
/// compile time, so no asset files need to ship next to it.
const ICON_PNG: &[u8] = include_bytes!("../../../assets/icon.png");

/// Decode the embedded application icon for the window title bar and taskbar.
///
/// # Returns
///
/// RGBA icon data for [`egui::ViewportBuilder::with_icon`]
///
/// # Errors
///
/// Returns an error if the embedded PNG cannot be decoded.
pub fn window_icon() -> Result<IconData> {
    eframe::icon_data::from_png_bytes(ICON_PNG).context("embedded icon is not a valid PNG")
}

/// Outside services the app talks to; tests replace them with fakes.
pub struct Services {
    /// Folder chooser for opening and creating vaults.
    pub dialog: Box<dyn FolderDialog>,
    /// Image source for Ctrl+V.
    pub clipboard: Box<dyn ImageClipboard>,
    /// Opens URLs and files in the system's default app.
    pub opener: Box<dyn Fn(&str)>,
}

impl Services {
    /// The real platform services.
    pub fn system() -> Self {
        Self {
            dialog: Box::new(NativeFolderDialog),
            clipboard: Box::new(SystemClipboard),
            opener: Box::new(|target: &str| {
                if let Err(error) = open::that_detached(target) {
                    tracing::warn!(%error, "cannot open a link externally");
                }
            }),
        }
    }
}

/// Where the app keeps its own files; `None` disables saving (tests).
#[derive(Debug, Clone, Default)]
pub struct AppPaths {
    /// Settings file.
    pub config: Option<PathBuf>,
    /// Folder for per-vault metadata caches.
    pub cache_dir: Option<PathBuf>,
}

impl AppPaths {
    /// The platform's settings and cache locations; missing ones are logged and skipped.
    pub fn platform() -> Self {
        let warn =
            |error: anyhow::Error| tracing::warn!(error = %format!("{error:#}"), "no app folder");
        Self {
            config: default_config_path().map_err(warn).ok(),
            cache_dir: default_cache_dir().map_err(warn).ok(),
        }
    }
}

/// Application state.
pub struct BrainForgeApp {
    config: AppConfig,
    paths: AppPaths,
    services: Services,
    picker: PickerState,
    workspace: Option<Workspace>,
    settings_open: bool,
    hotkeys: Hotkeys,
    palette: CommandPalette,
    /// Command whose new hotkey is being recorded in the settings window.
    recording: Option<Command>,
    /// Filter for the hotkey list in the settings window.
    hotkey_filter: String,
}

impl BrainForgeApp {
    /// Create the app with the platform's settings and services.
    ///
    /// # Arguments
    ///
    /// * `creation_context` - eframe startup context holding the egui context
    pub fn new(creation_context: &CreationContext<'_>) -> Self {
        Self::with_parts(
            &creation_context.egui_ctx,
            AppPaths::platform(),
            Services::system(),
        )
    }

    /// Create the app with explicit file locations and services.
    ///
    /// Loads settings, applies the theme and zoom, and reopens the last vault if enabled.
    ///
    /// # Arguments
    ///
    /// * `ctx` - The egui context
    /// * `paths` - Settings and cache locations
    /// * `services` - Dialogs, clipboard and opener
    pub fn with_parts(ctx: &Context, paths: AppPaths, services: Services) -> Self {
        egui_extras::install_image_loaders(ctx);
        let config = paths
            .config
            .as_deref()
            .map_or_else(AppConfig::default, |path| {
                AppConfig::load(path).unwrap_or_else(|error| {
                    tracing::warn!(error = %format!("{error:#}"), "using default settings");
                    AppConfig::default()
                })
            });
        config.theme().apply(ctx);
        ctx.set_zoom_factor(config.zoom());
        // Zoom keys are ordinary commands here, so users can rebind them.
        ctx.options_mut(|options| options.zoom_with_keyboard = false);
        let hotkeys = Hotkeys::from_overrides(config.hotkeys());
        let startup = config.startup_vault().map(Path::to_path_buf);
        let mut app = Self {
            config,
            paths,
            services,
            picker: PickerState::default(),
            workspace: None,
            settings_open: false,
            hotkeys,
            palette: CommandPalette::default(),
            recording: None,
            hotkey_filter: String::new(),
        };
        if let Some(vault) = startup {
            app.open_vault(ctx, &vault);
        }
        app
    }

    /// The open workspace, if a vault is open.
    #[cfg(test)]
    pub fn workspace(&self) -> Option<&Workspace> {
        self.workspace.as_ref()
    }

    fn open_vault(&mut self, ctx: &Context, root: &Path) {
        self.close_vault();
        let cache = self
            .paths
            .cache_dir
            .as_ref()
            .map(|folder| folder.join(cache_file_name(root)));
        match Workspace::open(root, cache) {
            Ok(workspace) => {
                let name = root.file_name().map_or_else(
                    || root.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                );
                ctx.send_viewport_cmd(ViewportCommand::Title(format!("{name} - {APP_NAME}")));
                self.workspace = Some(workspace);
                self.config.remember_vault(root.to_path_buf());
                self.save_config();
            }
            Err(error) => self.picker.set_error(format!("{error:#}")),
        }
    }

    fn close_vault(&mut self) {
        if let Some(mut workspace) = self.workspace.take() {
            workspace.close();
        }
    }

    fn save_config(&self) {
        if let Some(path) = &self.paths.config
            && let Err(error) = self.config.save(path)
        {
            tracing::warn!(error = %format!("{error:#}"), "cannot save settings");
        }
    }

    fn ribbon(&mut self, ui: &mut Ui) {
        let mut command = None;
        Panel::left("brainforge-ribbon")
            .resizable(false)
            .exact_size(RIBBON_WIDTH)
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.vertical_centered(|ui| {
                    if let Some(workspace) = &mut self.workspace {
                        let left = workspace.left_open();
                        if icon_button(ui, Icon::LeftSidebar, "Toggle file explorer", left)
                            .clicked()
                        {
                            command = Some(Command::ToggleLeftSidebar);
                        }
                        if icon_button(ui, Icon::QuickSwitcher, "Open quick switcher", false)
                            .clicked()
                        {
                            command = Some(Command::QuickSwitcher);
                        }
                        if icon_button(ui, Icon::NewNote, "New note", false).clicked() {
                            command = Some(Command::NewNote);
                        }
                    }
                    if icon_button(ui, Icon::CommandPalette, "Open command palette", false)
                        .clicked()
                    {
                        command = Some(Command::CommandPalette);
                    }
                });
                ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
                    ui.add_space(6.0);
                    let settings_open = self.settings_open;
                    if icon_button(ui, Icon::Settings, "Settings", settings_open).clicked() {
                        self.settings_open = !self.settings_open;
                    }
                    if self.workspace.is_some()
                        && icon_button(ui, Icon::SwitchVault, "Switch vault", false).clicked()
                    {
                        command = Some(Command::SwitchVault);
                    }
                    if let Some(workspace) = &self.workspace {
                        let right = workspace.right_open();
                        if icon_button(ui, Icon::RightSidebar, "Toggle right sidebar", right)
                            .clicked()
                        {
                            command = Some(Command::ToggleRightSidebar);
                        }
                    }
                });
            });
        if let Some(command) = command {
            self.run_command(ui.ctx(), command);
        }
    }

    /// Run a command: app commands here, the rest in the workspace.
    fn run_command(&mut self, ctx: &Context, command: Command) {
        let zoom_to = |zoom: f32| {
            ctx.set_zoom_factor(zoom.clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end()));
        };
        match command {
            Command::CommandPalette => self.palette.open(),
            Command::OpenSettings => self.settings_open = true,
            Command::SwitchVault => {
                self.close_vault();
                ctx.send_viewport_cmd(ViewportCommand::Title(APP_NAME.to_owned()));
            }
            Command::ZoomIn => zoom_to(ctx.zoom_factor() * ZOOM_STEP),
            Command::ZoomOut => zoom_to(ctx.zoom_factor() / ZOOM_STEP),
            Command::ResetZoom => zoom_to(1.0),
            _ => {
                if let Some(workspace) = &mut self.workspace {
                    workspace.execute(ctx, command, self.services.opener.as_ref());
                }
            }
        }
    }

    /// Run the commands whose hotkeys were pressed (unless a popup has the keyboard).
    fn dispatch_hotkeys(&mut self, ctx: &Context) {
        if self.recording.is_some()
            || self.palette.is_open()
            || self.workspace.as_ref().is_some_and(Workspace::modal_open)
        {
            return;
        }
        let editor_scope = self
            .workspace
            .as_ref()
            .is_some_and(|workspace| workspace.editor_scope(ctx));
        for command in self.hotkeys.take_pressed(ctx, editor_scope) {
            self.run_command(ctx, command);
        }
    }

    /// While recording, bind the next key press to the command (Escape cancels).
    fn record_hotkey(&mut self, ctx: &Context) {
        let Some(command) = self.recording else {
            return;
        };
        let pressed = ctx.input_mut(|input| {
            let found = input
                .events
                .iter()
                .position(|event| matches!(event, Event::Key { pressed: true, .. }));
            // `swap_remove` would reorder events; `remove` keeps the rest in order.
            found.map(|at| input.events.remove(at))
        });
        let Some(Event::Key { key, modifiers, .. }) = pressed else {
            return;
        };
        self.recording = None;
        if key == Key::Escape && modifiers.is_none() {
            return;
        }
        self.hotkeys
            .set(command, vec![KeyboardShortcut::new(modifiers, key)]);
        self.config.set_hotkeys(self.hotkeys.overrides());
        self.save_config();
    }

    fn settings_window(&mut self, ctx: &Context) {
        let mut open = self.settings_open;
        let mut changed = false;
        Window::new("Settings")
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.strong("Theme");
                let mut theme = self.config.theme();
                for choice in ThemeChoice::ALL {
                    changed |= ui.radio_value(&mut theme, choice, choice.label()).changed();
                }
                if theme != self.config.theme() {
                    self.config.set_theme(theme);
                    theme.apply(ctx);
                }
                ui.separator();
                let mut reopen = self.config.reopen_last_vault();
                if ui
                    .checkbox(&mut reopen, "Reopen the last vault on startup")
                    .changed()
                {
                    self.config.set_reopen_last_vault(reopen);
                    changed = true;
                }
                ui.separator();
                changed |= self.hotkey_settings(ui);
            });
        self.settings_open = open;
        if changed {
            self.save_config();
        }
    }
}

impl BrainForgeApp {
    /// The hotkey list: filter, record a new shortcut, reset, and conflict warnings.
    ///
    /// # Returns
    ///
    /// True if a hotkey changed (the settings need saving)
    fn hotkey_settings(&mut self, ui: &mut Ui) -> bool {
        let mut changed = false;
        let heading = ui.strong("Hotkeys");
        ui.add(
            TextEdit::singleline(&mut self.hotkey_filter)
                .hint_text("Filter commands...")
                .desired_width(f32::INFINITY),
        )
        .labelled_by(heading.id);
        let conflicts = self.hotkeys.conflicts();
        let filter = self.hotkey_filter.to_lowercase();
        ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            for &command in Command::ALL {
                if !command.name().to_lowercase().contains(&filter) {
                    continue;
                }
                let keys = self.hotkeys.keys(command).to_vec();
                let clashing: Vec<&str> = conflicts
                    .iter()
                    .filter(|(shortcut, commands)| {
                        keys.contains(shortcut) && commands.contains(&command)
                    })
                    .flat_map(|(_, commands)| commands.iter())
                    .filter(|other| **other != command)
                    .map(|other| other.name())
                    .collect();
                ui.horizontal(|ui| {
                    ui.label(command.name());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if keys.as_slice() != command.default_keys()
                            && ui
                                .small_button("Reset")
                                .on_hover_text("Restore the default")
                                .clicked()
                        {
                            self.hotkeys.set(command, command.default_keys().to_vec());
                            changed = true;
                        }
                        if !keys.is_empty() && ui.small_button("Clear").clicked() {
                            self.hotkeys.set(command, Vec::new());
                            changed = true;
                        }
                        let recording = self.recording == Some(command);
                        let label = if recording {
                            "Press a key...".to_owned()
                        } else if keys.is_empty() {
                            "Blank".to_owned()
                        } else {
                            keys.iter()
                                .map(format_shortcut)
                                .collect::<Vec<_>>()
                                .join(", ")
                        };
                        let button = ui
                            .selectable_label(recording, label)
                            .on_hover_text(format!("Set the hotkey for {}", command.name()));
                        if button.clicked() {
                            self.recording = (!recording).then_some(command);
                        }
                    });
                });
                if !clashing.is_empty() {
                    ui.label(
                        RichText::new(format!("Also used by: {}", clashing.join(", ")))
                            .color(ui.visuals().warn_fg_color)
                            .small(),
                    );
                }
            }
        });
        if changed {
            self.config.set_hotkeys(self.hotkeys.overrides());
        }
        changed
    }
}

impl App for BrainForgeApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut Frame) {
        let ctx = ui.ctx().clone();
        apply_ctrl_scroll_zoom(&ctx);
        if ctx.input(|input| input.viewport().close_requested()) {
            self.close_vault();
            self.config.set_zoom(ctx.zoom_factor());
            self.save_config();
        }

        self.record_hotkey(&ctx);
        self.dispatch_hotkeys(&ctx);
        self.ribbon(ui);
        self.settings_window(&ctx);
        if let Some(command) = self.palette.show(&ctx, &self.hotkeys) {
            self.run_command(&ctx, command);
        }
        if let Some(workspace) = &mut self.workspace {
            let mut io = WorkspaceIo {
                clipboard: self.services.clipboard.as_mut(),
                opener: self.services.opener.as_ref(),
                code_theme: self.config.theme().code_theme(),
            };
            workspace.show(ui, &mut io);
            return;
        }
        let action = CentralPanel::default()
            .show(ui, |ui| {
                picker::show(
                    ui,
                    &mut self.picker,
                    self.config.recent_vaults(),
                    self.services.dialog.as_ref(),
                )
            })
            .inner;
        match action {
            Some(PickerAction::Open(folder)) => self.open_vault(&ctx, &folder),
            Some(PickerAction::Forget(folder)) => {
                self.config.forget_vault(&folder);
                self.save_config();
            }
            None => {}
        }
    }
}

/// Cache file for a vault: a hash of its folder, so each vault gets its own file.
fn cache_file_name(root: &Path) -> String {
    let mut hasher = DefaultHasher::new();
    root.hash(&mut hasher);
    format!("{:016x}.cache", hasher.finish())
}

/// Scale the whole UI by this frame's Ctrl+scroll (or pinch) zoom, within [`ZOOM_RANGE`].
/// Ctrl+= and Ctrl+- are the zoom commands (see [`BrainForgeApp::run_command`]).
fn apply_ctrl_scroll_zoom(ctx: &Context) {
    // `ctx.input` takes a closure because egui guards its input state with a lock.
    let zoom_delta = ctx.input(|input| input.zoom_delta());
    if zoom_delta != 1.0 {
        let zoom = (ctx.zoom_factor() * zoom_delta).clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end());
        ctx.set_zoom_factor(zoom);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, MouseWheelSource, MouseWheelUnit, Theme, TouchPhase, Vec2};
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    struct NoDialog;

    impl FolderDialog for NoDialog {
        fn pick_folder(&self, _title: &str) -> Option<PathBuf> {
            None
        }
    }

    struct NoClipboard;

    impl ImageClipboard for NoClipboard {
        fn image(&mut self) -> Option<crate::attachments::ClipboardImage> {
            None
        }
    }

    fn fake_services() -> Services {
        Services {
            dialog: Box::new(NoDialog),
            clipboard: Box::new(NoClipboard),
            opener: Box::new(|_: &str| {}),
        }
    }

    fn harness_with(config: &Path) -> Harness<'static, BrainForgeApp> {
        let paths = AppPaths {
            config: Some(config.to_path_buf()),
            cache_dir: config.parent().map(Path::to_path_buf),
        };
        Harness::builder()
            .with_size(Vec2::new(1000.0, 700.0))
            .build_eframe(move |creation_context| {
                BrainForgeApp::with_parts(&creation_context.egui_ctx, paths, fake_services())
            })
    }

    fn harness() -> Harness<'static, BrainForgeApp> {
        Harness::new_eframe(|creation_context| {
            BrainForgeApp::with_parts(
                &creation_context.egui_ctx,
                AppPaths::default(),
                fake_services(),
            )
        })
    }

    fn ctrl_scroll(harness: &mut Harness<'_, BrainForgeApp>, lines: f32) {
        harness.event(Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: Vec2::new(0.0, lines),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Unknown,
            modifiers: Modifiers::CTRL,
        });
        harness.run();
    }

    fn vault_with_note() -> tempfile::TempDir {
        let vault = tempfile::tempdir().unwrap();
        std::fs::write(
            vault.path().join("Welcome.md"),
            "# Welcome\n\nHello [[Other]]\n",
        )
        .unwrap();
        vault
    }

    #[test]
    fn window_icon_decodes_to_512_square() {
        let icon = window_icon().unwrap();

        assert_eq!((icon.width, icon.height), (512, 512));
    }

    #[test]
    fn app_starts_dark_on_the_vault_picker() {
        let mut harness = harness();

        harness.run();

        assert_eq!(harness.ctx.theme(), Theme::Dark);
        harness.get_by_label(APP_NAME);
        harness.get_by_label("Open folder as vault");
    }

    #[test]
    fn ctrl_scroll_up_zooms_in_and_down_zooms_out() {
        let mut harness = harness();
        harness.run();

        ctrl_scroll(&mut harness, 1.0);
        let zoomed_in = harness.ctx.zoom_factor();
        ctrl_scroll(&mut harness, -2.0);
        let zoomed_out = harness.ctx.zoom_factor();

        assert!(zoomed_in > 1.0);
        assert!(zoomed_out < zoomed_in);
    }

    #[test]
    fn zoom_is_clamped_to_range() {
        let mut harness = harness();
        harness.run();

        harness.event(Event::Zoom(100.0));
        harness.run();

        assert_eq!(harness.ctx.zoom_factor(), *ZOOM_RANGE.end());
    }

    #[test]
    fn settings_window_switches_theme_and_saves_it() {
        let folder = tempfile::tempdir().unwrap();
        let config = folder.path().join("settings.toml");
        let mut harness = harness_with(&config);
        harness.run();

        harness.get_by_label("Settings").click();
        harness.run();
        harness.get_by_label("Light").click();
        harness.run();

        assert_eq!(harness.ctx.theme(), Theme::Light);
        assert_eq!(
            AppConfig::load(&config).unwrap().theme(),
            ThemeChoice::Light
        );
    }

    #[test]
    fn last_vault_reopens_with_explorer_and_sidebars() {
        let folder = tempfile::tempdir().unwrap();
        let config_path = folder.path().join("settings.toml");
        let vault = vault_with_note();
        let mut config = AppConfig::default();
        config.remember_vault(vault.path().to_path_buf());
        config.save(&config_path).unwrap();

        let mut harness = harness_with(&config_path);
        harness.run();

        assert!(harness.state().workspace().is_some());
        harness.get_by_label("Welcome").click();
        harness.run();
        harness.get_by_label("Backlinks");
        harness.get_by_label("Outline");
        harness.get_by_label("Toggle file explorer").click();
        harness.run();
        assert!(!harness.state().workspace().unwrap().left_open());
    }

    #[test]
    fn ctrl_p_opens_the_command_palette_and_ctrl_equals_zooms() {
        let mut harness = harness();
        harness.run();

        harness.key_press_modifiers(Modifiers::COMMAND, egui::Key::P);
        harness.run();
        harness.get_by_label("Command palette");
        harness.key_press(egui::Key::Escape);
        harness.run();
        harness.key_press_modifiers(Modifiers::COMMAND, egui::Key::Equals);
        harness.run();

        assert!(!harness.state().palette.is_open());
        assert!(harness.ctx.zoom_factor() > 1.0);
    }

    #[test]
    fn hotkeys_are_rebound_in_settings_and_saved() {
        let folder = tempfile::tempdir().unwrap();
        let config = folder.path().join("settings.toml");
        let mut harness = harness_with(&config);
        harness.run();
        harness.get_by_label("Settings").click();
        harness.run();

        let filter = harness.get_by_role_and_label(egui::Role::TextInput, "Hotkeys");
        filter.focus();
        filter.type_text("toggle bold");
        harness.run();
        harness.get_by_label("Ctrl+B").click();
        harness.run();
        harness.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, egui::Key::B);
        harness.run();

        let saved = AppConfig::load(&config).unwrap();
        assert_eq!(
            saved.hotkeys().get("editor:toggle-bold").map(Vec::len),
            Some(1)
        );
        assert_ne!(
            harness.state().hotkeys.keys(Command::Bold),
            Command::Bold.default_keys()
        );
    }

    #[test]
    fn closing_the_window_saves_zoom() {
        let folder = tempfile::tempdir().unwrap();
        let config_path = folder.path().join("settings.toml");
        let mut harness = harness_with(&config_path);
        harness.run();
        ctrl_scroll(&mut harness, 1.0);
        let zoom = harness.ctx.zoom_factor();

        harness
            .input_mut()
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
        harness.run();

        assert_eq!(AppConfig::load(&config_path).unwrap().zoom(), zoom);
    }
}

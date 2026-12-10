//! Vault picker: open a folder, reopen a recent vault, or create a new one.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use egui::{Align, Layout, RichText, Ui};

use crate::app::APP_NAME;

/// Shows a native "choose folder" dialog.
pub trait FolderDialog {
    /// Ask the user for a folder; `None` if they cancel.
    fn pick_folder(&self, title: &str) -> Option<PathBuf>;
}

/// The platform's folder dialog.
#[derive(Debug, Default)]
pub struct NativeFolderDialog;

impl FolderDialog for NativeFolderDialog {
    fn pick_folder(&self, title: &str) -> Option<PathBuf> {
        rfd::FileDialog::new().set_title(title).pick_folder()
    }
}

/// What the user chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerAction {
    /// Open this vault folder.
    Open(PathBuf),
    /// Remove this folder from the recent list.
    Forget(PathBuf),
}

/// Picker state that persists between frames.
#[derive(Debug, Clone, Default)]
pub struct PickerState {
    new_name: String,
    new_location: Option<PathBuf>,
    error: Option<String>,
}

impl PickerState {
    /// Show an error under the buttons (e.g. a vault that failed to open).
    pub fn set_error(&mut self, error: impl Into<String>) {
        self.error = Some(error.into());
    }
}

/// Draw the picker.
///
/// # Arguments
///
/// * `ui` - Where to draw
/// * `state` - Picker state
/// * `recent` - Recently opened vaults
/// * `dialog` - Folder dialog to use
///
/// # Returns
///
/// The user's choice this frame, if any
pub fn show(
    ui: &mut Ui,
    state: &mut PickerState,
    recent: &[PathBuf],
    dialog: &dyn FolderDialog,
) -> Option<PickerAction> {
    let mut action = None;
    ui.with_layout(Layout::top_down(Align::Center), |ui| {
        ui.add_space(ui.available_height() * 0.12);
        ui.heading(RichText::new(APP_NAME).size(32.0));
        ui.add_space(24.0);
        ui.set_max_width(460.0);

        if ui.button("Open folder as vault").clicked()
            && let Some(folder) = dialog.pick_folder("Open folder as vault")
        {
            action = Some(PickerAction::Open(folder));
        }
        ui.add_space(16.0);
        ui.group(|ui| {
            ui.label(RichText::new("Create new vault").strong());
            ui.horizontal(|ui| {
                let label = ui.label("Name");
                ui.text_edit_singleline(&mut state.new_name)
                    .labelled_by(label.id);
            });
            ui.horizontal(|ui| {
                let location = state.new_location.as_ref().map_or_else(
                    || "No location chosen".to_owned(),
                    |path| path.display().to_string(),
                );
                ui.label(location);
                if ui.button("Browse").clicked() {
                    state.new_location = dialog.pick_folder("Choose where to create the vault");
                }
            });
            let ready = !state.new_name.trim().is_empty() && state.new_location.is_some();
            if ui.add_enabled(ready, egui::Button::new("Create")).clicked()
                && let Some(location) = &state.new_location
            {
                match create_vault(location, &state.new_name) {
                    Ok(folder) => action = Some(PickerAction::Open(folder)),
                    Err(error) => state.error = Some(format!("{error:#}")),
                }
            }
        });
        if !recent.is_empty() {
            ui.add_space(16.0);
            ui.label(RichText::new("Recent vaults").strong());
            for vault in recent {
                ui.horizontal(|ui| {
                    let name = vault.file_name().map_or_else(
                        || vault.display().to_string(),
                        |name| name.to_string_lossy().into_owned(),
                    );
                    if ui
                        .link(name)
                        .on_hover_text(vault.display().to_string())
                        .clicked()
                    {
                        action = Some(PickerAction::Open(vault.clone()));
                    }
                    if ui.small_button("Remove").clicked() {
                        action = Some(PickerAction::Forget(vault.clone()));
                    }
                });
            }
        }
        if let Some(error) = &state.error {
            ui.add_space(12.0);
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    });
    action
}

/// Create a new vault folder `name` inside `location`.
///
/// # Arguments
///
/// * `location` - Parent folder
/// * `name` - Vault (folder) name
///
/// # Returns
///
/// The new vault's folder
///
/// # Errors
///
/// Returns an error if the name is not a plain folder name, the folder already exists
/// and is not empty, or it cannot be created.
pub fn create_vault(location: &Path, name: &str) -> Result<PathBuf> {
    let name = name.trim();
    if name.is_empty() || name.contains(['/', '\\', ':']) || name.starts_with('.') {
        bail!("\"{name}\" is not a valid folder name");
    }
    let folder = location.join(name);
    if folder.exists()
        && fs::read_dir(&folder)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(true)
    {
        bail!("{} already exists and is not empty", folder.display());
    }
    fs::create_dir_all(&folder).with_context(|| format!("cannot create {}", folder.display()))?;
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;

    /// Returns queued folders instead of showing a dialog.
    struct FakeDialog(RefCell<Vec<PathBuf>>);

    impl FolderDialog for FakeDialog {
        fn pick_folder(&self, _title: &str) -> Option<PathBuf> {
            self.0.borrow_mut().pop()
        }
    }

    fn run_picker(
        recent: Vec<PathBuf>,
        dialog: FakeDialog,
        steps: impl FnOnce(&mut Harness<'_>),
    ) -> Vec<PickerAction> {
        let mut state = PickerState::default();
        let mut actions = Vec::new();
        {
            let mut harness = Harness::new_ui(|ui| {
                if let Some(action) = show(ui, &mut state, &recent, &dialog) {
                    actions.push(action);
                }
            });
            harness.run();
            steps(&mut harness);
        }
        actions
    }

    #[test]
    fn open_folder_uses_the_dialog() {
        let dialog = FakeDialog(RefCell::new(vec![PathBuf::from("/vaults/notes")]));

        let actions = run_picker(Vec::new(), dialog, |harness| {
            harness.get_by_label("Open folder as vault").click();
            harness.run();
        });

        assert_eq!(
            actions,
            [PickerAction::Open(PathBuf::from("/vaults/notes"))]
        );
    }

    #[test]
    fn recent_vaults_open_and_can_be_removed() {
        let recent = vec![PathBuf::from("/vaults/work")];

        let actions = run_picker(recent, FakeDialog(RefCell::new(Vec::new())), |harness| {
            harness.get_by_label("work").click();
            harness.run();
            harness.get_by_label("Remove").click();
            harness.run();
        });

        assert_eq!(
            actions,
            [
                PickerAction::Open(PathBuf::from("/vaults/work")),
                PickerAction::Forget(PathBuf::from("/vaults/work"))
            ]
        );
    }

    #[test]
    fn create_vault_makes_the_folder() {
        let parent = tempfile::tempdir().unwrap();
        let dialog = FakeDialog(RefCell::new(vec![parent.path().to_path_buf()]));

        let actions = run_picker(Vec::new(), dialog, |harness| {
            harness.get_by_label("Browse").click();
            harness.run();
            harness.get_by_label("Name").focus();
            harness.run();
            harness.get_by_label("Name").type_text("Brain");
            harness.run();
            harness.get_by_label("Create").click();
            harness.run();
        });

        let created = parent.path().join("Brain");
        assert!(created.is_dir());
        assert_eq!(actions, [PickerAction::Open(created)]);
    }

    #[test]
    fn create_vault_rejects_bad_names_and_full_folders() {
        let parent = tempfile::tempdir().unwrap();
        fs::create_dir(parent.path().join("full")).unwrap();
        fs::write(parent.path().join("full").join("a.md"), "x").unwrap();

        assert!(create_vault(parent.path(), "a/b").is_err());
        assert!(create_vault(parent.path(), ".hidden").is_err());
        assert!(create_vault(parent.path(), "full").is_err());
        assert!(create_vault(parent.path(), "fresh").is_ok());
    }
}

//! Every user action as a named [`Command`], with customizable hotkeys.
//!
//! The command palette lists [`Command::ALL`]; hotkeys map key presses to commands.
//! Users can rebind any command; [`Hotkeys::conflicts`] reports shortcuts bound to
//! more than one command.

use std::collections::BTreeMap;

use egui::{Context, Event, Key, KeyboardShortcut, ModifierNames, Modifiers};

use crate::editor::EditorCommand;

/// Where a command applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Anywhere in the app.
    Global,
    /// In the active note's editor; its hotkeys only fire while no other text field
    /// has keyboard focus.
    Editor,
}

const NONE: &[KeyboardShortcut] = &[];
const CTRL: Modifiers = Modifiers::COMMAND;
const CTRL_SHIFT: Modifiers = Modifiers::COMMAND.plus(Modifiers::SHIFT);
const CTRL_ALT: Modifiers = Modifiers::COMMAND.plus(Modifiers::ALT);

const fn keys(modifiers: Modifiers, key: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(modifiers, key)
}

/// Defines [`Command`] and its tables from one list, so a command cannot be added
/// without its id, name, scope and default keys.
macro_rules! commands {
    ($($variant:ident, $id:literal, $name:literal, $scope:ident, [$($key:expr),*];)*) => {
        /// A user action, reachable from the command palette and bindable to hotkeys.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Command {
            $(
                #[doc = $name]
                $variant,
            )*
        }

        impl Command {
            /// Every command, in palette order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

            /// Stable id used in the settings file, e.g. `editor:toggle-bold`.
            pub fn id(self) -> &'static str {
                match self {
                    $(Self::$variant => $id,)*
                }
            }

            /// Name shown in the command palette.
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }

            /// Where the command applies.
            pub fn scope(self) -> Scope {
                match self {
                    $(Self::$variant => Scope::$scope,)*
                }
            }

            /// Built-in hotkeys.
            pub fn default_keys(self) -> &'static [KeyboardShortcut] {
                match self {
                    $(Self::$variant => {
                        const KEYS: &[KeyboardShortcut] = &[$($key),*];
                        if KEYS.is_empty() { NONE } else { KEYS }
                    })*
                }
            }
        }
    };
}

commands! {
    CommandPalette, "app:command-palette", "Open command palette", Global, [keys(CTRL, Key::P)];
    QuickSwitcher, "app:quick-switcher", "Open quick switcher", Global, [keys(CTRL, Key::O)];
    NewNote, "file:new-note", "Create new note", Global, [keys(CTRL, Key::N)];
    NewFolder, "file:new-folder", "Create new folder", Global, [];
    Save, "file:save", "Save current file", Global, [keys(CTRL, Key::S)];
    RenameFile, "file:rename", "Rename current file", Global, [keys(Modifiers::NONE, Key::F2)];
    DeleteFile, "file:delete", "Delete current file", Global, [];
    RevealFile, "file:reveal", "Reveal current file in file explorer", Global, [];
    OpenExternally, "file:open-externally", "Open current file in default app", Global, [];
    CloseTab, "workspace:close-tab", "Close current tab", Global, [keys(CTRL, Key::W)];
    CloseOtherTabs, "workspace:close-others", "Close all other tabs", Global, [];
    NextTab, "workspace:next-tab", "Go to next tab", Global, [keys(CTRL, Key::Tab)];
    PreviousTab, "workspace:previous-tab", "Go to previous tab", Global,
        [keys(CTRL_SHIFT, Key::Tab)];
    GoBack, "workspace:back", "Navigate back", Global, [keys(CTRL_ALT, Key::ArrowLeft)];
    GoForward, "workspace:forward", "Navigate forward", Global,
        [keys(CTRL_ALT, Key::ArrowRight)];
    TogglePin, "workspace:toggle-pin", "Toggle pin", Global, [];
    SplitRight, "workspace:split-right", "Split right", Global, [];
    SplitDown, "workspace:split-down", "Split down", Global, [];
    FocusNextPane, "workspace:focus-next-pane", "Focus next pane", Global, [];
    ToggleLinkPane, "workspace:toggle-link", "Link or unlink with next pane", Global, [];
    MoveToNewWindow, "workspace:new-window", "Move current tab to new window", Global, [];
    ToggleLeftSidebar, "app:toggle-left-sidebar", "Toggle left sidebar", Global, [];
    ToggleRightSidebar, "app:toggle-right-sidebar", "Toggle right sidebar", Global, [];
    ToggleReadingView, "view:toggle-reading", "Toggle reading view", Global,
        [keys(CTRL, Key::E)];
    SourceMode, "view:source", "Switch to source mode", Global, [];
    LivePreviewMode, "view:live-preview", "Switch to live preview", Global, [];
    ShowFiles, "view:files", "Show file explorer", Global, [];
    ShowSearch, "view:search", "Search in all files", Global, [keys(CTRL_SHIFT, Key::F)];
    ReplaceInFiles, "search:replace", "Search and replace in all files", Global, [];
    ShowBookmarks, "view:bookmarks", "Show bookmarks", Global, [];
    ShowTags, "view:tags", "Show tags", Global, [];
    ShowProperties, "view:properties", "Show all properties", Global, [];
    ShowBacklinks, "view:backlinks", "Show backlinks", Global, [];
    ShowOutgoingLinks, "view:outgoing-links", "Show outgoing links", Global, [];
    ShowOutline, "view:outline", "Show outline", Global, [];
    OpenGraph, "graph:open", "Open graph view", Global, [keys(CTRL, Key::G)];
    ShowLocalGraph, "graph:open-local", "Open local graph", Global, [];
    BookmarkFile, "bookmarks:file", "Bookmark current file", Global, [];
    BookmarkHeading, "bookmarks:heading", "Bookmark heading at cursor", Editor, [];
    OpenSettings, "app:settings", "Open settings", Global, [keys(CTRL, Key::Comma)];
    SwitchVault, "app:switch-vault", "Open another vault", Global, [];
    ZoomIn, "app:zoom-in", "Zoom in", Global, [keys(CTRL, Key::Equals), keys(CTRL, Key::Plus)];
    ZoomOut, "app:zoom-out", "Zoom out", Global, [keys(CTRL, Key::Minus)];
    ResetZoom, "app:reset-zoom", "Reset zoom", Global, [keys(CTRL, Key::Num0)];
    Bold, "editor:toggle-bold", "Toggle bold", Editor, [keys(CTRL, Key::B)];
    Italic, "editor:toggle-italics", "Toggle italic", Editor, [keys(CTRL, Key::I)];
    Code, "editor:toggle-code", "Toggle inline code", Editor, [keys(CTRL_SHIFT, Key::K)];
    Highlight, "editor:toggle-highlight", "Toggle highlight", Editor,
        [keys(CTRL_SHIFT, Key::H)];
    Strikethrough, "editor:toggle-strikethrough", "Toggle strikethrough", Editor,
        [keys(CTRL_SHIFT, Key::X)];
    ToggleTask, "editor:toggle-checklist", "Toggle checklist item", Editor,
        [keys(CTRL, Key::L)];
    Heading1, "editor:heading-1", "Set heading 1", Editor, [keys(CTRL, Key::Num1)];
    Heading2, "editor:heading-2", "Set heading 2", Editor, [keys(CTRL, Key::Num2)];
    Heading3, "editor:heading-3", "Set heading 3", Editor, [keys(CTRL, Key::Num3)];
    Heading4, "editor:heading-4", "Set heading 4", Editor, [keys(CTRL, Key::Num4)];
    Heading5, "editor:heading-5", "Set heading 5", Editor, [keys(CTRL, Key::Num5)];
    Heading6, "editor:heading-6", "Set heading 6", Editor, [keys(CTRL, Key::Num6)];
    RemoveHeading, "editor:remove-heading", "Remove heading", Editor, [];
    Indent, "editor:indent", "Indent list", Editor, [];
    Outdent, "editor:outdent", "Outdent list", Editor, [];
    Undo, "editor:undo", "Undo", Editor, [keys(CTRL, Key::Z)];
    Redo, "editor:redo", "Redo", Editor, [keys(CTRL, Key::Y), keys(CTRL_SHIFT, Key::Z)];
    SelectAll, "editor:select-all", "Select all", Editor, [keys(CTRL, Key::A)];
    SelectNextOccurrence, "editor:select-next", "Add next occurrence to selection", Editor,
        [keys(CTRL, Key::D)];
    AddCursorAbove, "editor:add-cursor-above", "Add cursor above", Editor,
        [keys(CTRL_ALT, Key::ArrowUp)];
    AddCursorBelow, "editor:add-cursor-below", "Add cursor below", Editor,
        [keys(CTRL_ALT, Key::ArrowDown)];
    Find, "editor:find", "Search current file", Editor, [keys(CTRL, Key::F)];
    Replace, "editor:replace", "Search and replace in current file", Editor,
        [keys(CTRL, Key::H)];
    FindNext, "editor:find-next", "Find next", Editor, [keys(Modifiers::NONE, Key::F3)];
    FindPrevious, "editor:find-previous", "Find previous", Editor,
        [keys(Modifiers::SHIFT, Key::F3)];
}

impl Command {
    /// The editor action this command runs, for editor commands.
    pub fn editor_command(self) -> Option<EditorCommand> {
        Some(match self {
            Self::Bold => EditorCommand::Bold,
            Self::Italic => EditorCommand::Italic,
            Self::Code => EditorCommand::Code,
            Self::Highlight => EditorCommand::Highlight,
            Self::Strikethrough => EditorCommand::Strikethrough,
            Self::ToggleTask => EditorCommand::ToggleTask,
            Self::Heading1 => EditorCommand::Heading(1),
            Self::Heading2 => EditorCommand::Heading(2),
            Self::Heading3 => EditorCommand::Heading(3),
            Self::Heading4 => EditorCommand::Heading(4),
            Self::Heading5 => EditorCommand::Heading(5),
            Self::Heading6 => EditorCommand::Heading(6),
            Self::RemoveHeading => EditorCommand::Heading(0),
            Self::Indent => EditorCommand::Indent,
            Self::Outdent => EditorCommand::Outdent,
            Self::Undo => EditorCommand::Undo,
            Self::Redo => EditorCommand::Redo,
            Self::SelectAll => EditorCommand::SelectAll,
            Self::SelectNextOccurrence => EditorCommand::SelectNextOccurrence,
            Self::AddCursorAbove => EditorCommand::AddCursorAbove,
            Self::AddCursorBelow => EditorCommand::AddCursorBelow,
            Self::Find => EditorCommand::Find,
            Self::Replace => EditorCommand::Replace,
            Self::FindNext => EditorCommand::FindNext,
            Self::FindPrevious => EditorCommand::FindPrevious,
            _ => return None,
        })
    }

    /// Look a command up by its [`Command::id`].
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|command| command.id() == id)
    }

    /// Position in [`Command::ALL`]; `as usize` reads a fieldless enum's index.
    fn index(self) -> usize {
        self as usize
    }
}

/// A shortcut as text, e.g. `Ctrl+Shift+P` (Ctrl means Cmd on macOS).
///
/// # Arguments
///
/// * `shortcut` - The shortcut
pub fn format_shortcut(shortcut: &KeyboardShortcut) -> String {
    shortcut.format(&ModifierNames::NAMES, false)
}

/// Parse text from [`format_shortcut`].
///
/// # Arguments
///
/// * `text` - E.g. `Ctrl+Alt+ArrowLeft` or `F2`
///
/// # Returns
///
/// The shortcut, or `None` for unknown modifiers or keys
pub fn parse_shortcut(text: &str) -> Option<KeyboardShortcut> {
    let (prefix, key) = text.rsplit_once('+').unwrap_or(("", text));
    // `Ctrl++` (the plus key) splits into "Ctrl+" and "".
    let (prefix, key) = if key.is_empty() {
        (prefix.strip_suffix('+')?, "+")
    } else {
        (prefix, key)
    };
    let mut modifiers = Modifiers::NONE;
    for name in prefix.split('+').filter(|name| !name.is_empty()) {
        modifiers = modifiers.plus(match name {
            "Ctrl" | "Cmd" => Modifiers::COMMAND,
            "Shift" => Modifiers::SHIFT,
            "Alt" | "Option" => Modifiers::ALT,
            _ => return None,
        });
    }
    Some(KeyboardShortcut::new(modifiers, Key::from_name(key)?))
}

/// The hotkeys of every command: defaults plus the user's changes.
#[derive(Debug, Clone, PartialEq)]
pub struct Hotkeys {
    /// Indexed like [`Command::ALL`].
    bindings: Vec<Vec<KeyboardShortcut>>,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            bindings: Command::ALL
                .iter()
                .map(|command| command.default_keys().to_vec())
                .collect(),
        }
    }
}

impl Hotkeys {
    /// Defaults with the user's changes applied.
    ///
    /// # Arguments
    ///
    /// * `overrides` - Command id to shortcut texts, as saved by [`Hotkeys::overrides`];
    ///   unknown ids and shortcuts are skipped
    pub fn from_overrides(overrides: &BTreeMap<String, Vec<String>>) -> Self {
        let mut hotkeys = Self::default();
        for (id, texts) in overrides {
            if let Some(command) = Command::from_id(id) {
                let keys = texts
                    .iter()
                    .filter_map(|text| parse_shortcut(text))
                    .collect();
                hotkeys.set(command, keys);
            }
        }
        hotkeys
    }

    /// The user's changes from the defaults, for saving.
    pub fn overrides(&self) -> BTreeMap<String, Vec<String>> {
        Command::ALL
            .iter()
            .filter(|command| self.keys(**command) != command.default_keys())
            .map(|command| {
                let texts = self.keys(*command).iter().map(format_shortcut).collect();
                (command.id().to_owned(), texts)
            })
            .collect()
    }

    /// The shortcuts bound to `command`.
    pub fn keys(&self, command: Command) -> &[KeyboardShortcut] {
        &self.bindings[command.index()]
    }

    /// Replace the shortcuts of `command` (an empty list unbinds it).
    pub fn set(&mut self, command: Command, keys: Vec<KeyboardShortcut>) {
        self.bindings[command.index()] = keys;
    }

    /// Shortcuts bound to more than one command, each with those commands.
    pub fn conflicts(&self) -> Vec<(KeyboardShortcut, Vec<Command>)> {
        let mut by_shortcut: BTreeMap<String, (KeyboardShortcut, Vec<Command>)> = BTreeMap::new();
        for &command in Command::ALL {
            for shortcut in self.keys(command) {
                by_shortcut
                    .entry(format_shortcut(shortcut))
                    .or_insert_with(|| (*shortcut, Vec::new()))
                    .1
                    .push(command);
            }
        }
        by_shortcut
            .into_values()
            .filter(|(_, commands)| commands.len() > 1)
            .collect()
    }

    /// The commands whose hotkeys were pressed this frame, consuming those key presses
    /// so widgets do not also act on them.
    ///
    /// # Arguments
    ///
    /// * `ctx` - The egui context
    /// * `editor_scope` - Whether editor commands may fire (no other text field has
    ///   keyboard focus)
    ///
    /// # Returns
    ///
    /// Commands in the order their keys were pressed
    pub fn take_pressed(&self, ctx: &Context, editor_scope: bool) -> Vec<Command> {
        let mut pressed = Vec::new();
        ctx.input_mut(|input| {
            input.events.retain(|event| {
                let Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                else {
                    return true;
                };
                let found = Command::ALL.iter().copied().find(|&command| {
                    (editor_scope || command.scope() == Scope::Global)
                        && self.keys(command).iter().any(|shortcut| {
                            shortcut.logical_key == *key
                                && modifiers.matches_exact(shortcut.modifiers)
                        })
                });
                found.inspect(|&command| pressed.push(command)).is_none()
            });
        });
        pressed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_round_trip() {
        let ids: std::collections::BTreeSet<_> = Command::ALL.iter().map(|c| c.id()).collect();

        assert_eq!(ids.len(), Command::ALL.len());
        assert!(
            Command::ALL
                .iter()
                .all(|&command| Command::from_id(command.id()) == Some(command))
        );
        assert_eq!(Command::Bold.editor_command(), Some(EditorCommand::Bold));
        assert_eq!(Command::Save.editor_command(), None);
    }

    #[test]
    fn defaults_have_no_conflicts() {
        assert!(Hotkeys::default().conflicts().is_empty());
    }

    #[test]
    fn shortcuts_format_and_parse() {
        for text in ["Ctrl+Shift+P", "F2", "Ctrl+Alt+Left", "Shift+F3", "Ctrl+="] {
            let shortcut = parse_shortcut(text).unwrap();
            assert_eq!(
                parse_shortcut(&format_shortcut(&shortcut)),
                Some(shortcut),
                "{text}"
            );
        }
        assert_eq!(
            parse_shortcut("Ctrl++"),
            Some(KeyboardShortcut::new(Modifiers::COMMAND, Key::Plus))
        );
        assert!(parse_shortcut("Hyper+P").is_none());
        assert!(parse_shortcut("Ctrl+Nope").is_none());
    }

    #[test]
    fn overrides_round_trip_and_conflicts_are_found() {
        let mut hotkeys = Hotkeys::default();
        hotkeys.set(Command::SplitRight, vec![keys(CTRL, Key::B)]);
        hotkeys.set(Command::Save, Vec::new());

        let restored = Hotkeys::from_overrides(&hotkeys.overrides());

        assert_eq!(restored, hotkeys);
        assert_eq!(hotkeys.overrides().len(), 2);
        let conflicts = hotkeys.conflicts();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].1, [Command::SplitRight, Command::Bold]);
    }

    #[test]
    fn pressed_keys_match_exactly_and_respect_scope() {
        let ctx = Context::default();
        let hotkeys = Hotkeys::default();
        let press = |key, modifiers| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let input = egui::RawInput {
            events: vec![
                press(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT),
                press(Key::B, Modifiers::COMMAND),
                press(Key::P, Modifiers::COMMAND),
            ],
            ..Default::default()
        };

        let mut pressed = Vec::new();
        // Unused frame output must have its texture changes cleared before dropping.
        ctx.run_ui(input, |ui| pressed = hotkeys.take_pressed(ui.ctx(), false))
            .textures_delta
            .clear();

        assert_eq!(pressed, [Command::CommandPalette]);
        let input = egui::RawInput {
            events: vec![press(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT)],
            ..Default::default()
        };
        ctx.run_ui(input, |ui| pressed = hotkeys.take_pressed(ui.ctx(), true))
            .textures_delta
            .clear();
        assert_eq!(pressed, [Command::Redo]);
    }
}

//! A search-as-you-type popup list, used by the command palette and quick switcher,
//! and the command palette itself.

use egui::text::{LayoutJob, TextFormat};
use egui::{
    Context, Event, FontId, Id, Key, Label, Modal, Modifiers, RichText, Role, ScrollArea, Sense,
    TextEdit, Ui, WidgetInfo,
};

use crate::commands::{Command, Hotkeys, format_shortcut};
use crate::fuzzy::rank;

/// Width of the popup.
const WIDTH: f32 = 560.0;
/// Most rows listed.
pub const MAX_ROWS: usize = 50;
/// Most recently used commands shown first in an empty palette.
const RECENT_COMMANDS: usize = 5;

/// One row of a popup list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    /// Main text.
    pub label: String,
    /// Char indices of `label` to highlight (fuzzy matches).
    pub positions: Vec<usize>,
    /// Secondary text on the right (a hotkey or folder).
    pub detail: Option<String>,
}

/// The user's choice in a popup list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListOutcome {
    /// Still choosing.
    Pending,
    /// Closed without choosing (Escape or a click outside).
    Cancelled,
    /// Row `index` was chosen; `modifiers` are those held (Ctrl+Enter opens in a new tab).
    Chosen {
        /// Row index.
        index: usize,
        /// Keys held when choosing.
        modifiers: Modifiers,
    },
}

/// Text and selection of an open popup list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListState {
    /// What the user typed.
    pub query: String,
    /// Highlighted row.
    pub selected: usize,
    focused: bool,
}

impl ListState {
    /// A list pre-filled with `query`.
    pub fn with_query(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            ..Self::default()
        }
    }
}

/// Show a popup list in a modal and handle its keys.
///
/// # Arguments
///
/// * `ctx` - The egui context
/// * `title` - Heading, also the search field's accessible name
/// * `hint` - Placeholder in the search field
/// * `state` - Query and selection (update `items` when the query changes)
/// * `items` - Rows for the current query
///
/// # Returns
///
/// What the user did this frame
pub fn show_list(
    ctx: &Context,
    title: &str,
    hint: &str,
    state: &mut ListState,
    items: &[ListItem],
) -> ListOutcome {
    let (moves, chosen, cancelled) = take_list_keys(ctx);
    let count = items.len();
    if count > 0 {
        // `rem_euclid` wraps a negative step around to the end of the list.
        let step = moves.rem_euclid(count as isize) as usize;
        state.selected = (state.selected.min(count - 1) + step) % count;
    }
    let mut outcome = match chosen {
        Some(modifiers) if count > 0 => ListOutcome::Chosen {
            index: state.selected.min(count - 1),
            modifiers,
        },
        _ if cancelled => ListOutcome::Cancelled,
        _ => ListOutcome::Pending,
    };
    let modal = Modal::new(Id::unique(("brainforge-list", title))).show(ctx, |ui| {
        ui.set_width(WIDTH);
        let heading = ui.label(RichText::new(title).strong());
        let field = ui.add(
            TextEdit::singleline(&mut state.query)
                .hint_text(hint)
                .desired_width(f32::INFINITY),
        );
        let field = field.labelled_by(heading.id);
        if !state.focused {
            field.request_focus();
            state.focused = true;
        }
        if field.changed() {
            state.selected = 0;
        }
        ui.separator();
        ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
            if items.is_empty() {
                ui.weak("No matches");
            }
            for (index, item) in items.iter().enumerate() {
                let selected = index == state.selected;
                let response = row(ui, item, selected);
                if selected && moves != 0 {
                    response.scroll_to_me(None);
                }
                if response.clicked() {
                    outcome = ListOutcome::Chosen {
                        index,
                        modifiers: ui.input(|input| input.modifiers),
                    };
                }
            }
        });
    });
    if outcome == ListOutcome::Pending && modal.should_close() {
        ListOutcome::Cancelled
    } else {
        outcome
    }
}

/// Up/Down steps, Enter (with its modifiers) and Escape pressed this frame; consumed
/// so the search field does not also act on them.
fn take_list_keys(ctx: &Context) -> (isize, Option<Modifiers>, bool) {
    let mut moves = 0_isize;
    let mut chosen = None;
    let mut cancelled = false;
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
            match key {
                Key::ArrowDown => moves += 1,
                Key::ArrowUp => moves -= 1,
                Key::Enter => chosen = Some(*modifiers),
                Key::Escape => cancelled = true,
                _ => return true,
            }
            false
        });
    });
    (moves, chosen, cancelled)
}

/// One row: label with highlighted matches, detail on the right.
fn row(ui: &mut Ui, item: &ListItem, selected: bool) -> egui::Response {
    let visuals = ui.visuals();
    let font = FontId::proportional(14.0);
    let normal = TextFormat::simple(font.clone(), visuals.text_color());
    let mut strong = TextFormat::simple(font, visuals.strong_text_color());
    strong.underline = egui::Stroke::new(1.0, visuals.strong_text_color());
    let mut job = LayoutJob::default();
    let mut matches = item.positions.iter().peekable();
    for (index, char) in item.label.chars().enumerate() {
        let format = if matches.next_if_eq(&&index).is_some() {
            strong.clone()
        } else {
            normal.clone()
        };
        job.append(char.encode_utf8(&mut [0; 4]), 0.0, format);
    }
    let response = ui
        .horizontal(|ui| {
            ui.set_width(ui.available_width());
            let label = ui.add(Label::new(job).selectable(false).sense(Sense::click()));
            if let Some(detail) = &item.detail {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak(detail);
                });
            }
            label
        })
        .inner;
    let response = response.union(ui.interact(
        response.rect.expand2(egui::vec2(ui.available_width(), 2.0)),
        response.id.with("row"),
        Sense::click(),
    ));
    if selected {
        ui.painter().rect_filled(
            response.rect.expand(2.0),
            2.0,
            ui.visuals().selection.bg_fill.gamma_multiply(0.35),
        );
    }
    response.widget_info(|| WidgetInfo::selected(Role::ListBoxOption, true, selected, &item.label));
    response
}

/// The command palette: fuzzy search over every command.
#[derive(Debug, Clone, Default)]
pub struct CommandPalette {
    list: ListState,
    /// Recently run commands, most recent first.
    recent: Vec<Command>,
    open: bool,
}

impl CommandPalette {
    /// Open the palette with an empty query.
    pub fn open(&mut self) {
        self.list = ListState::default();
        self.open = true;
    }

    /// True while the palette is shown.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Note that `command` ran, so it is listed first next time.
    pub fn remember(&mut self, command: Command) {
        self.recent.retain(|&recent| recent != command);
        self.recent.insert(0, command);
        self.recent.truncate(RECENT_COMMANDS);
    }

    /// Show the palette if open.
    ///
    /// # Arguments
    ///
    /// * `ctx` - The egui context
    /// * `hotkeys` - Shown next to each command
    ///
    /// # Returns
    ///
    /// The command to run, if one was chosen
    pub fn show(&mut self, ctx: &Context, hotkeys: &Hotkeys) -> Option<Command> {
        if !self.open {
            return None;
        }
        let candidates: Vec<Command> = if self.list.query.is_empty() {
            let rest = Command::ALL
                .iter()
                .filter(|command| !self.recent.contains(command));
            self.recent.iter().chain(rest).copied().collect()
        } else {
            Command::ALL.to_vec()
        };
        let ranked = rank(
            candidates,
            |command| command.name(),
            &self.list.query,
            MAX_ROWS,
        );
        let items: Vec<ListItem> = ranked
            .iter()
            .map(|(command, found)| ListItem {
                label: command.name().to_owned(),
                positions: found.positions.clone(),
                detail: hotkeys.keys(*command).first().map(format_shortcut),
            })
            .collect();
        match show_list(
            ctx,
            "Command palette",
            "Type a command...",
            &mut self.list,
            &items,
        ) {
            ListOutcome::Pending => None,
            ListOutcome::Cancelled => {
                self.open = false;
                None
            }
            ListOutcome::Chosen { index, .. } => {
                self.open = false;
                let command = ranked[index].0;
                self.remember(command);
                Some(command)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;

    #[test]
    fn palette_filters_and_runs_the_chosen_command() {
        let mut harness = Harness::new_ui_state(
            |ui, (palette, chosen): &mut (CommandPalette, Option<Command>)| {
                if let Some(command) = palette.show(ui.ctx(), &Hotkeys::default()) {
                    *chosen = Some(command);
                }
            },
            (CommandPalette::default(), None),
        );
        harness.state_mut().0.open();
        harness.run();

        harness.get_by_label("Command palette").focus();
        harness
            .get_by_label("Command palette")
            .type_text("split rig");
        harness.run();
        harness.get_by_label("Split right");
        harness.key_press(Key::Enter);
        harness.run();

        assert_eq!(harness.state().1, Some(Command::SplitRight));
        assert!(!harness.state().0.is_open());
    }

    #[test]
    fn empty_palette_lists_recent_commands_first_and_escape_closes() {
        let mut palette = CommandPalette::default();
        palette.remember(Command::ShowTags);
        palette.open();
        let mut harness = Harness::new_ui_state(
            |ui, palette: &mut CommandPalette| {
                palette.show(ui.ctx(), &Hotkeys::default());
            },
            palette,
        );
        harness.run();

        let first = harness
            .get_all_by_role(Role::ListBoxOption)
            .next()
            .map(|node| node.rect());
        assert_eq!(first, Some(harness.get_by_label("Show tags").rect()));
        harness.key_press(Key::ArrowDown);
        harness.key_press(Key::Escape);
        harness.run();
        assert!(!harness.state().is_open());
    }
}

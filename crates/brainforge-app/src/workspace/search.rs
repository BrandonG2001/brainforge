//! The search pane: a query box with live, grouped results, and vault-wide find and
//! replace with a preview of every change.
//!
//! Searches run on a background thread a moment after typing stops, and run again
//! whenever the index changes, so results stay current while notes are edited.

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use brainforge_core::{Vault, VaultPath};
use brainforge_search::{FindOptions, Finder, Query, Replacement};
use egui::{Context, Id, Key, RichText, TextEdit, Ui};
// `prelude::*` brings rayon's parallel-iterator traits (`par_iter`) into scope.
use rayon::prelude::*;

use super::{Action, OpenIn, Workspace};
use crate::search::{Hits, SearchHandle, show_hits, spawn_job, take_result};

/// Seconds after the last keystroke before the query runs.
const DEBOUNCE_SECONDS: f64 = 0.15;
/// Changes previewed per file (all of them are made).
const PREVIEW_LINES: usize = 20;
/// Shown while the query box is empty.
const SYNTAX_HELP: &str = "Words match anywhere; \"quoted phrases\", /regex/, OR, -exclude and \
                           (groups) combine them. Operators: file: path: tag: line: block: \
                           section: task: task-todo: task-done: [property:value]";

/// A search's results, or why it failed.
type Outcome = Result<Arc<Hits>, String>;

/// Planned replacements in one file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FilePlan {
    path: VaultPath,
    edits: Vec<Replacement>,
    /// Still checked in the preview.
    apply: bool,
}

/// The find and replace section.
#[derive(Debug, Default)]
struct ReplacePanel {
    open: bool,
    find: String,
    with: String,
    options: FindOptions,
    job: Option<Receiver<Result<Vec<FilePlan>, String>>>,
    plan: Option<Result<Vec<FilePlan>, String>>,
    /// What the last "Replace all" did.
    done: Option<String>,
}

impl ReplacePanel {
    fn finder(&self) -> Result<Option<Finder>, String> {
        Finder::new(&self.find, self.options).map_err(|error| error.to_string())
    }
}

/// State of the search pane.
#[derive(Debug, Default)]
pub struct SearchPane {
    query: String,
    /// When the query was last edited (egui time), until it runs.
    edited_at: Option<f64>,
    /// Query and index version of the shown results or the running search.
    ran: Option<(String, u64)>,
    job: Option<Receiver<Outcome>>,
    outcome: Option<Outcome>,
    /// Move keyboard focus to the query box on the next frame.
    focus: bool,
    replace: ReplacePanel,
}

impl SearchPane {
    /// Search for `query` right away.
    pub fn set_query(&mut self, query: String) {
        self.query = query;
        self.edited_at = None;
    }

    /// Put the keyboard in the query box.
    pub fn focus(&mut self) {
        self.focus = true;
    }

    /// Show the find and replace section.
    pub fn open_replace(&mut self) {
        self.replace.open = true;
    }

    /// Plan the replacement in every note on a background thread.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Repainted when the preview is ready
    /// * `vault` - The notes to search
    /// * `root` - The vault folder (notes are read from disk)
    pub fn preview_replace(&mut self, ctx: &Context, vault: &Vault, root: &Path) {
        let replace = &mut self.replace;
        replace.done = None;
        let finder = match replace.finder() {
            Ok(Some(finder)) => finder,
            Ok(None) => return,
            Err(error) => {
                replace.plan = Some(Err(error));
                return;
            }
        };
        let with = replace.with.clone();
        let notes: Vec<(VaultPath, std::path::PathBuf)> = vault
            .index()
            .files()
            .filter(|(_, path)| path.is_markdown())
            .map(|(_, path)| (path.clone(), path.to_fs_path(root)))
            .collect();
        replace.plan = None;
        replace.job = Some(spawn_job(ctx, move || {
            let mut plans: Vec<FilePlan> = notes
                .par_iter()
                .filter_map(|(path, file)| {
                    let text = std::fs::read_to_string(file).ok()?;
                    let edits = finder.plan(&text, &with);
                    (!edits.is_empty()).then(|| FilePlan {
                        path: path.clone(),
                        edits,
                        apply: true,
                    })
                })
                .collect();
            plans.sort_unstable_by(|first, second| first.path.cmp(&second.path));
            Ok(plans)
        }));
    }

    /// The checked files of the preview with the finder and replacement, clearing it.
    fn take_plan(&mut self) -> Option<(Finder, String, Vec<VaultPath>)> {
        let replace = &mut self.replace;
        let plans = replace.plan.take()?.ok()?;
        let finder = replace.finder().ok()??;
        let paths = plans
            .into_iter()
            .filter(|plan| plan.apply)
            .map(|plan| plan.path)
            .collect();
        Some((finder, replace.with.clone(), paths))
    }

    /// Run the query if typing has paused and the results are missing or stale.
    fn run_due(&mut self, ctx: &Context, handle: &SearchHandle) {
        if let Some(outcome) = take_result(&mut self.job) {
            self.outcome = Some(outcome);
        }
        let now = ctx.input(|input| input.time);
        if let Some(edited_at) = self.edited_at {
            let waited = now - edited_at;
            if waited < DEBOUNCE_SECONDS {
                ctx.request_repaint_after(Duration::from_secs_f64(DEBOUNCE_SECONDS - waited));
                return;
            }
        }
        let wanted = self.query.trim();
        let version = handle.version();
        if self
            .ran
            .as_ref()
            .is_some_and(|(ran, ran_version)| ran == wanted && *ran_version == version)
        {
            return;
        }
        self.edited_at = None;
        self.ran = Some((wanted.to_owned(), version));
        self.job = None;
        match Query::parse(wanted) {
            Ok(Some(query)) => self.job = Some(handle.spawn_search(ctx, query)),
            Ok(None) => self.outcome = None,
            Err(error) => self.outcome = Some(Err(error.to_string())),
        }
    }

    /// The query box.
    fn query_box(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let label = ui.label("Query");
            let response = ui
                .add(
                    TextEdit::singleline(&mut self.query)
                        .id(Id::unique("brainforge-search-query"))
                        .hint_text("Search all files")
                        .desired_width(f32::INFINITY),
                )
                .labelled_by(label.id);
            if std::mem::take(&mut self.focus) {
                response.request_focus();
            }
            if response.changed() {
                self.edited_at = Some(ui.input(|input| input.time));
            }
            if response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                self.edited_at = None;
            }
        });
    }

    /// Result count, results and the bookmark button.
    fn results(&self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let searching = self.job.is_some();
        match &self.outcome {
            None if searching => {
                ui.weak("Searching...");
            }
            None => {
                ui.weak(SYNTAX_HELP);
            }
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            Some(Ok(hits)) => {
                ui.horizontal(|ui| {
                    ui.weak(match hits.total {
                        1 => "1 file".to_owned(),
                        total => format!("{total} files"),
                    });
                    if searching {
                        ui.weak("Searching...");
                    }
                    if ui.small_button("Bookmark search").clicked() {
                        actions.push(Action::BookmarkSearch(self.query.trim().to_owned()));
                    }
                });
                match show_hits(ui, hits) {
                    Some((path, Some(line))) => actions.push(Action::OpenAt { path, line }),
                    Some((path, None)) => actions.push(Action::Open {
                        path,
                        how: OpenIn::Current,
                    }),
                    None => {}
                }
            }
        }
    }

    /// The find and replace section.
    fn replace_panel(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let replace = &mut self.replace;
        if let Some(plan) = take_result(&mut replace.job) {
            replace.plan = Some(plan);
        }
        let mut edited = false;
        for (name, text) in [
            ("Find", &mut replace.find),
            ("Replace with", &mut replace.with),
        ] {
            ui.horizontal(|ui| {
                let label = ui.label(name);
                edited |= ui
                    .add(TextEdit::singleline(text).desired_width(f32::INFINITY))
                    .labelled_by(label.id)
                    .changed();
            });
        }
        ui.horizontal_wrapped(|ui| {
            let options = &mut replace.options;
            edited |= ui.checkbox(&mut options.regex, "Regex").changed();
            edited |= ui.checkbox(&mut options.match_case, "Match case").changed();
            edited |= ui.checkbox(&mut options.whole_word, "Whole word").changed();
        });
        if edited {
            // The preview no longer shows what "Replace all" would do.
            replace.plan = None;
            replace.job = None;
        }
        ui.horizontal(|ui| {
            let ready = !replace.find.is_empty() && replace.job.is_none();
            if ui
                .add_enabled(ready, egui::Button::new("Preview"))
                .clicked()
            {
                actions.push(Action::PreviewReplace);
            }
            if replace.job.is_some() {
                ui.weak("Searching...");
            }
        });
        if let Some(done) = &replace.done {
            ui.weak(done);
        }
        match &mut replace.plan {
            None => {}
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error.as_str());
            }
            Some(Ok(plans)) if plans.is_empty() => {
                ui.weak("No matches.");
            }
            Some(Ok(plans)) => plan_preview(ui, plans, actions),
        }
    }
}

/// Every planned change with a checkbox per file, and the button that makes them.
fn plan_preview(ui: &mut Ui, plans: &mut [FilePlan], actions: &mut Vec<Action>) {
    let checked: Vec<&FilePlan> = plans.iter().filter(|plan| plan.apply).collect();
    let matches: usize = checked.iter().map(|plan| plan.edits.len()).sum();
    let label = format!("Replace {matches} matches in {} files", checked.len());
    if ui
        .add_enabled(matches > 0, egui::Button::new(label))
        .clicked()
    {
        actions.push(Action::ApplyReplace);
    }
    for plan in plans {
        let name = plan.path.as_str().trim_end_matches(".md");
        ui.checkbox(&mut plan.apply, format!("{name}  ({})", plan.edits.len()));
        for edit in plan.edits.iter().take(PREVIEW_LINES) {
            ui.indent(
                ("brainforge-replace", plan.path.as_str(), edit.range.start),
                |ui| {
                    ui.label(RichText::new(edit.before.trim()).strikethrough().weak());
                    ui.label(edit.after.trim());
                },
            );
        }
        if plan.edits.len() > PREVIEW_LINES {
            ui.weak(format!("and {} more", plan.edits.len() - PREVIEW_LINES));
        }
    }
}

impl Workspace {
    /// Draw the search pane.
    pub(super) fn search_view(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let pane = &mut self.search_pane;
        pane.query_box(ui);
        let open = pane.replace.open;
        if ui.selectable_label(open, "Replace in files").clicked() {
            pane.replace.open = !open;
        }
        if pane.replace.open {
            pane.replace_panel(ui, actions);
        }
        ui.separator();
        pane.run_due(ui.ctx(), self.search.handle());
        pane.results(ui, actions);
    }

    /// Make the previewed replacements in the checked files, re-planned against their
    /// current text. Open notes change in their editor (so the change can be undone)
    /// and are saved at once.
    pub(super) fn apply_replace(&mut self) {
        let Some((finder, with, paths)) = self.search_pane.take_plan() else {
            return;
        };
        let mut changed = Vec::with_capacity(paths.len());
        let mut count = 0;
        for path in paths {
            let current = match self.docs.get(&path) {
                Some(doc) => Ok(doc.buffer.text()),
                None => self.vault.read_text(&path).map_err(anyhow::Error::from),
            };
            let result = current.and_then(|text| {
                let edits = finder.plan(&text, &with);
                count += edits.len();
                if edits.is_empty() {
                    return Ok(false);
                }
                let replaced = brainforge_search::apply(&text, &edits);
                match self.docs.get_mut(&path) {
                    Some(doc) => {
                        doc.buffer.replace_all(&replaced);
                        doc.touch();
                    }
                    None => {
                        self.vault.write_note(&path, &replaced)?;
                    }
                }
                Ok(true)
            });
            match result {
                Ok(true) => changed.push(path),
                Ok(false) => {}
                Err(error) => self.error = Some(format!("Cannot replace in {path}: {error:#}")),
            }
        }
        for path in &changed {
            self.save_doc(path, false);
        }
        self.invalidate(false);
        self.search.update(&self.vault, &changed);
        self.search_pane.replace.done = Some(format!(
            "Replaced {count} matches in {} files.",
            changed.len()
        ));
    }
}

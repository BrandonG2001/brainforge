//! Workspace tests: headless UI runs with `egui_kittest` against a temporary vault.

use std::cell::RefCell;
use std::fs;
use std::rc::Rc;
use std::time::Duration;

use egui::{Key, Modifiers, Pos2, Role, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

use super::*;
use crate::attachments::ClipboardImage;
use crate::commands::Hotkeys;

/// Clipboard fake that hands out one image.
#[derive(Default)]
struct FakeClipboard {
    image: Option<ClipboardImage>,
}

impl ImageClipboard for FakeClipboard {
    fn image(&mut self) -> Option<ClipboardImage> {
        self.image.take()
    }
}

struct Fixture {
    vault: tempfile::TempDir,
    opened: Rc<RefCell<Vec<String>>>,
}

fn fixture() -> Fixture {
    let vault = tempfile::tempdir().unwrap();
    fs::write(
        vault.path().join("Home.md"),
        "# Home\n\nSee [[Other]] and [[Missing]].\n\n- [ ] task\n\n## Later\n",
    )
    .unwrap();
    fs::write(
        vault.path().join("Other.md"),
        "# Other\n\nBack to [[Home]] #project\n",
    )
    .unwrap();
    Fixture {
        vault,
        opened: Rc::default(),
    }
}

/// A workspace drawn every frame, with hotkeys dispatched as the app does.
fn harness(fixture: &Fixture, clipboard: FakeClipboard) -> Harness<'static, Workspace> {
    let workspace = Workspace::open(fixture.vault.path(), None).unwrap();
    let opened = Rc::clone(&fixture.opened);
    let mut clipboard = clipboard;
    let hotkeys = Hotkeys::default();
    let opener = move |target: &str| opened.borrow_mut().push(target.to_owned());
    Harness::builder()
        .with_size(vec2(1200.0, 800.0))
        // The 500 ms poll timer and background searches can each add a repaint on a
        // slow machine; allow enough frames for those to settle.
        .with_max_steps(16)
        .build_ui_state(
            move |ui, workspace: &mut Workspace| {
                let ctx = ui.ctx().clone();
                if !workspace.modal_open() {
                    let scope = workspace.editor_scope(&ctx);
                    for command in hotkeys.take_pressed(&ctx, scope) {
                        workspace.execute(&ctx, command, &opener);
                    }
                }
                let mut io = WorkspaceIo {
                    clipboard: &mut clipboard,
                    opener: &opener,
                    code_theme: CodeTheme::Dark,
                };
                workspace.show(ui, &mut io);
            },
            workspace,
        )
}

fn open(harness: &mut Harness<'_, Workspace>, name: &str) {
    let path = VaultPath::new(name).unwrap();
    let ctx = harness.ctx.clone();
    harness.state_mut().open_path(&ctx, &path, OpenIn::Current);
    harness.run();
}

fn run(harness: &mut Harness<'_, Workspace>, command: Command) {
    let ctx = harness.ctx.clone();
    harness.state_mut().execute(&ctx, command, &|_| {});
    harness.run();
}

fn act(harness: &mut Harness<'_, Workspace>, action: Action) {
    let ctx = harness.ctx.clone();
    harness.state_mut().apply(&ctx, action, &|_| {});
    harness.run();
}

fn type_into_editor(harness: &mut Harness<'_, Workspace>, text: &str) {
    let editor = harness.get_by_label("Note editor");
    editor.focus();
    editor.type_text(text);
    harness.run();
}

fn read(fixture: &Fixture, name: &str) -> String {
    fs::read_to_string(fixture.vault.path().join(name)).unwrap()
}

fn path(name: &str) -> VaultPath {
    VaultPath::new(name).unwrap()
}

/// The file each pane's active tab shows, in reading order.
fn shown(workspace: &Workspace) -> Vec<Option<&str>> {
    workspace
        .layout
        .panes()
        .iter()
        .map(|pane| {
            pane.active_tab()
                .and_then(|tab| tab.history.current())
                .map(VaultPath::as_str)
        })
        .collect()
}

/// Line of the active tab's cursor.
fn cursor_line(workspace: &mut Workspace) -> usize {
    let (tab, docs) = workspace.active_note_tab().unwrap();
    let path = tab.history.current().cloned().unwrap();
    let view = tab.note_view().unwrap().editor.view();
    let doc = docs.get_mut(&path).unwrap();
    doc.buffer.activate_view(view);
    doc.buffer.line_of(doc.buffer.primary().head)
}

/// Run frames until `label` appears (background work finishing), or fail.
fn wait_for(harness: &mut Harness<'_, Workspace>, label: &str) {
    for _ in 0..200 {
        harness.run();
        if harness.query_by_label(label).is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("{label} never appeared");
}

#[test]
fn explorer_lists_notes_and_opens_them_in_tabs() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    harness.run();

    harness.get_by_label("Home").click();
    harness.run();

    assert_eq!(harness.state().active_path().unwrap().as_str(), "Home.md");
    harness.get_by_label("Note editor");
    harness.get_by_label("Close Home");
}

#[test]
fn typing_marks_unsaved_and_ctrl_s_saves() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");

    type_into_editor(&mut harness, "Hi ");
    harness.get_by_label("Unsaved");
    harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
    harness.run();

    harness.get_by_label("Saved");
    assert!(read(&fixture, "Home.md").starts_with("Hi # Home"));
}

#[test]
fn editor_hotkeys_run_editor_commands() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Other.md");
    type_into_editor(&mut harness, "x");

    harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::B);
    harness.run();

    let text = harness.state().active_text().unwrap();
    assert!(text.starts_with("**x# Other"), "{text}");
}

#[test]
fn external_edit_during_typing_raises_conflict_and_keeps_both() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");
    type_into_editor(&mut harness, "Mine ");

    fs::write(fixture.vault.path().join("Home.md"), "Theirs\n").unwrap();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
    harness.run();

    harness.get_by_label("This note changed on disk while you were editing it.");
    assert_eq!(read(&fixture, "Home.md"), "Theirs\n");
    harness.get_by_label("Keep my version").click();
    harness.run();
    assert!(read(&fixture, "Home.md").starts_with("Mine # Home"));
}

#[test]
fn load_disk_version_replaces_the_buffer_undoably() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");
    type_into_editor(&mut harness, "Mine ");
    fs::write(fixture.vault.path().join("Home.md"), "Theirs\n").unwrap();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
    harness.run();

    harness.get_by_label("Load disk version").click();
    harness.run();

    assert_eq!(harness.state().active_text().unwrap(), "Theirs\n");
    harness.get_by_label("Saved");
}

#[test]
fn clean_tab_reloads_external_edits_and_flags_deletion() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");
    let home = path("Home.md");

    fs::write(fixture.vault.path().join("Home.md"), "Changed\n").unwrap();
    let workspace = harness.state_mut();
    let doc = workspace.docs.get_mut(&home).unwrap();
    doc.sync_from_disk(&workspace.vault, &home);
    assert_eq!(doc.buffer.text(), "Changed\n");
    assert!(!doc.is_dirty());

    fs::remove_file(fixture.vault.path().join("Home.md")).unwrap();
    doc.sync_from_disk(&workspace.vault, &home);
    harness.run();
    harness.get_by_label("This note was deleted on disk. Your text is still here.");
    harness.get_by_label("Recreate file").click();
    harness.run();
    assert_eq!(read(&fixture, "Home.md"), "Changed\n");
}

#[test]
fn closing_in_conflict_is_refused_and_save_all_writes_a_copy() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");
    type_into_editor(&mut harness, "Mine ");
    fs::write(fixture.vault.path().join("Home.md"), "Theirs\n").unwrap();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
    harness.run();

    harness.key_press_modifiers(Modifiers::COMMAND, Key::W);
    harness.run();
    assert_eq!(harness.state().layout.panes()[0].tabs.len(), 1);
    harness.state_mut().save_all(true);

    assert_eq!(read(&fixture, "Home.md"), "Theirs\n");
    assert!(read(&fixture, "Home (conflicted copy).md").starts_with("Mine # Home"));
}

#[test]
fn reading_view_renders_and_toggles_tasks() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");

    harness.key_press_modifiers(Modifiers::COMMAND, Key::E);
    harness.run();
    assert!(harness.query_by_label("Note editor").is_none());
    harness.get_by_label_contains("See Other");
    harness.get_by_role(Role::CheckBox).click();
    harness.run();

    assert!(
        harness
            .state()
            .active_text()
            .unwrap()
            .contains("- [x] task")
    );
    harness.get_by_label("Unsaved");
}

#[test]
fn unresolved_link_creates_the_note_and_urls_open_externally() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");
    let ctx = harness.ctx.clone();
    let source = path("Home.md");
    let opened = RefCell::new(Vec::new());
    let opener = |url: &str| opened.borrow_mut().push(url.to_owned());

    let workspace = harness.state_mut();
    let missing = HitTarget::Note("Missing".into());
    workspace.follow_link(&ctx, &missing, &source, None, OpenIn::Current, &opener);
    let url = HitTarget::External("https://example.com".into());
    workspace.follow_link(&ctx, &url, &source, None, OpenIn::Current, &opener);

    assert_eq!(workspace.active_path().unwrap().as_str(), "Missing.md");
    assert!(fixture.vault.path().join("Missing.md").exists());
    assert_eq!(*opened.borrow(), ["https://example.com"]);
}

#[test]
fn links_navigate_and_back_forward_retrace_them() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");
    run(&mut harness, Command::ToggleLeftSidebar);
    run(&mut harness, Command::ShowOutgoingLinks);

    harness.get_by_label("Other").click();
    harness.run();
    assert_eq!(harness.state().active_path().unwrap().as_str(), "Other.md");
    harness.key_press_modifiers(Modifiers::COMMAND | Modifiers::ALT, Key::ArrowLeft);
    harness.run();
    assert_eq!(harness.state().active_path().unwrap().as_str(), "Home.md");
    harness.key_press_modifiers(Modifiers::COMMAND | Modifiers::ALT, Key::ArrowRight);
    harness.run();

    assert_eq!(harness.state().active_path().unwrap().as_str(), "Other.md");
    assert_eq!(harness.state().layout.panes()[0].tabs.len(), 1);
    // Home is no longer shown, so its document was saved and dropped.
    assert_eq!(harness.state().docs.len(), 1);
}

#[test]
fn outline_jumps_to_headings_and_status_counts_backlinks() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");
    run(&mut harness, Command::ShowOutline);

    harness.get_by_label("Later").click();
    harness.run();

    assert_eq!(cursor_line(harness.state_mut()), 6);
    harness.get_by_label("1 backlinks");
}

#[test]
fn backlinks_list_linked_and_unlinked_mentions() {
    let fixture = fixture();
    fs::write(
        fixture.vault.path().join("Diary.md"),
        "Went home early.\nhomework is not home-made\n",
    )
    .unwrap();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");
    run(&mut harness, Command::ToggleLeftSidebar);

    wait_for(&mut harness, "Linked mentions  1");

    harness.get_by_label("Unlinked mentions  2").click();
    harness.run();
    harness.get_by_label("Diary");
    harness.get_by_label("Back to [[Home]] #project").click();
    harness.run();
    assert_eq!(harness.state().active_path().unwrap().as_str(), "Other.md");
    assert_eq!(cursor_line(harness.state_mut()), 2);
}

#[test]
fn outgoing_links_list_resolved_and_unresolved_targets() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");
    run(&mut harness, Command::ShowOutgoingLinks);

    harness.get_by_label("Links  1");
    harness.get_by_label("Unresolved links  1");
    harness.get_by_label("Missing").click();
    harness.run();

    assert_eq!(
        harness.state().active_path().unwrap().as_str(),
        "Missing.md"
    );
}

#[test]
fn tags_and_properties_views_summarize_the_vault() {
    let fixture = fixture();
    fs::write(
        fixture.vault.path().join("Task.md"),
        "---\nstatus: done\ntags: [project/alpha]\n---\nBody\n",
    )
    .unwrap();
    let mut harness = harness(&fixture, FakeClipboard::default());
    harness.run();

    run(&mut harness, Command::ShowTags);
    harness.get_by_label("#project  2").click();
    harness.run();
    harness.get_by_label("#alpha  1");
    run(&mut harness, Command::ShowProperties);
    harness.get_by_label_contains("status  (text)  1").click();
    harness.run();
    harness.get_by_label("Task: done").click();
    harness.run();

    assert_eq!(harness.state().active_path().unwrap().as_str(), "Task.md");
}

#[test]
fn status_bar_switches_modes_and_counts_words() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Other.md");

    harness.get_by_label("6 words");
    harness.get_by_label("Source").click();
    harness.run();

    let (tab, _) = harness.state_mut().active_note_tab().unwrap();
    assert_eq!(tab.note_view().unwrap().edit_mode, EditorMode::Source);
}

#[test]
fn new_note_shortcut_creates_untitled_notes() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    harness.run();

    harness.key_press_modifiers(Modifiers::COMMAND, Key::N);
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::N);
    harness.run();

    assert!(fixture.vault.path().join("Untitled.md").exists());
    assert_eq!(
        harness.state().active_path().unwrap().as_str(),
        "Untitled 1.md"
    );
}

#[test]
fn pasting_an_image_saves_and_embeds_it() {
    let fixture = fixture();
    let clipboard = FakeClipboard {
        image: Some(ClipboardImage {
            width: 2,
            height: 2,
            rgba: vec![255; 16],
        }),
    };
    let mut harness = harness(&fixture, clipboard);
    open(&mut harness, "Other.md");
    harness.get_by_label("Note editor").focus();
    harness.run();

    harness.key_press_modifiers(Modifiers::COMMAND, Key::V);
    harness.run();

    let text = harness.state().active_text().unwrap();
    assert!(text.starts_with("![[Pasted image "), "{text}");
    assert!(
        harness
            .state()
            .vault
            .index()
            .files()
            .any(|(_, path)| path.extension() == Some("png"))
    );
}

#[test]
fn hover_preview_loads_the_linked_section() {
    let fixture = fixture();
    let workspace = Workspace::open(fixture.vault.path(), None).unwrap();
    let source = path("Other.md");

    let preview = workspace
        .load_hover("Home#Later", &source, Pos2::ZERO)
        .unwrap();

    assert_eq!(preview.path.as_str(), "Home.md");
    assert_eq!(preview.subpath, Some(Subpath::Heading("Later".into())));
    assert!(
        workspace
            .load_hover("Nowhere", &source, Pos2::ZERO)
            .is_none()
    );
}

#[test]
fn split_right_shows_one_shared_document_in_two_panes() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");

    run(&mut harness, Command::SplitRight);
    harness.state_mut().insert_into_active("Shared ");
    harness.run();

    let workspace = harness.state();
    assert_eq!(shown(workspace), [Some("Home.md"), Some("Home.md")]);
    assert_eq!(workspace.docs.len(), 1);
    assert_eq!(workspace.active_pane, workspace.layout.panes()[1].id);
    assert_eq!(harness.get_all_by_label("Note editor").count(), 2);
    run(&mut harness, Command::CloseTab);
    assert_eq!(harness.state().layout.panes().len(), 1);
    assert!(
        harness
            .state()
            .active_text()
            .unwrap()
            .starts_with("Shared # Home")
    );
}

#[test]
fn pinned_tabs_keep_their_file_and_survive_close_others() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");
    run(&mut harness, Command::TogglePin);

    open(&mut harness, "Other.md");
    let ctx = harness.ctx.clone();
    harness
        .state_mut()
        .open_path(&ctx, &path("Missing.md"), OpenIn::NewTab);
    harness.run();
    act(
        &mut harness,
        Action::Activate {
            pane: PaneId(0),
            tab: 0,
        },
    );
    run(&mut harness, Command::CloseOtherTabs);

    let pane = harness.state().layout.panes()[0];
    let tabs: Vec<&str> = pane
        .tabs
        .iter()
        .filter_map(|tab| tab.history.current().map(VaultPath::as_str))
        .collect();
    assert_eq!(tabs, ["Home.md"]);
    harness.get_by_label("Unpin Home");
}

#[test]
fn links_in_a_linked_pane_open_in_its_partner() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");
    run(&mut harness, Command::SplitRight);
    run(&mut harness, Command::ToggleLinkPane);
    let first = harness.state().layout.panes()[0].id;

    act(
        &mut harness,
        Action::Follow {
            target: HitTarget::Note("Other".into()),
            source: path("Home.md"),
            pane: Some(first),
            how: OpenIn::Current,
        },
    );

    assert_eq!(shown(harness.state()), [Some("Home.md"), Some("Other.md")]);
    assert_eq!(harness.get_all_by_label("Linked").count(), 2);
}

#[test]
fn quick_switcher_opens_matches_and_creates_missing_notes() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    harness.run();

    harness.key_press_modifiers(Modifiers::COMMAND, Key::O);
    harness.run();
    harness.get_by_label("Quick switcher").focus();
    harness.get_by_label("Quick switcher").type_text("oth");
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    assert_eq!(harness.state().active_path().unwrap().as_str(), "Other.md");

    run(&mut harness, Command::QuickSwitcher);
    harness.get_by_label("Quick switcher").focus();
    harness
        .get_by_label("Quick switcher")
        .type_text("Ideas/Brand new");
    harness.run();
    harness.get_by_label("Create new note: Ideas/Brand new");
    harness.key_press_modifiers(Modifiers::COMMAND, Key::Enter);
    harness.run();

    assert!(fixture.vault.path().join("Ideas/Brand new.md").exists());
    assert_eq!(harness.state().layout.panes()[0].tabs.len(), 2);
    assert!(!harness.state().modal_open());
}

#[test]
fn moving_a_file_into_a_folder_keeps_its_tab_open() {
    let fixture = fixture();
    fs::create_dir(fixture.vault.path().join("Sub")).unwrap();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Other.md");

    act(
        &mut harness,
        Action::Move {
            from: path("Other.md"),
            folder: "Sub".to_owned(),
        },
    );

    assert!(fixture.vault.path().join("Sub/Other.md").exists());
    assert_eq!(
        harness.state().active_path().unwrap().as_str(),
        "Sub/Other.md"
    );
    harness.get_by_label("Sub");
}

#[test]
fn rename_dialog_renames_the_file_and_its_tab() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Other.md");

    harness.key_press(Key::F2);
    harness.run();
    harness.get_by_label("Rename").focus();
    harness.get_by_label("Rename").type_text(" 2");
    harness.key_press(Key::Enter);
    harness.run();

    assert!(fixture.vault.path().join("Other 2.md").exists());
    assert_eq!(
        harness.state().active_path().unwrap().as_str(),
        "Other 2.md"
    );
    assert!(read(&fixture, "Home.md").contains("[[Other 2]]"));
}

#[test]
fn delete_dialog_trashes_the_file_and_closes_its_tab() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Other.md");

    run(&mut harness, Command::DeleteFile);
    harness.get_by_label("Delete").click();
    harness.run();

    assert!(!fixture.vault.path().join("Other.md").exists());
    assert_eq!(harness.state().active_path(), None);
}

#[test]
fn bookmarks_are_saved_in_obsidian_format_and_open_files() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");

    run(&mut harness, Command::BookmarkFile);
    run(&mut harness, Command::ToggleRightSidebar);
    open(&mut harness, "Other.md");
    run(&mut harness, Command::ShowBookmarks);
    harness.get_by_label("Home").click();
    harness.run();

    let saved = read(&fixture, ".obsidian/bookmarks.json");
    assert!(saved.contains("\"path\": \"Home.md\""), "{saved}");
    assert_eq!(harness.state().active_path().unwrap().as_str(), "Home.md");
}

#[test]
fn layout_is_saved_on_close_and_restored_on_open() {
    let fixture = fixture();
    {
        let mut harness = harness(&fixture, FakeClipboard::default());
        open(&mut harness, "Home.md");
        run(&mut harness, Command::ToggleReadingView);
        let ctx = harness.ctx.clone();
        harness
            .state_mut()
            .open_path(&ctx, &path("Other.md"), OpenIn::Split(SplitAxis::Vertical));
        run(&mut harness, Command::TogglePin);
        run(&mut harness, Command::ToggleLeftSidebar);
        harness.state_mut().close();
    }

    let mut harness = harness(&fixture, FakeClipboard::default());
    harness.run();

    let workspace = harness.state_mut();
    assert_eq!(shown(workspace), [Some("Home.md"), Some("Other.md")]);
    assert!(!workspace.left_open());
    assert_eq!(workspace.active_path().unwrap().as_str(), "Other.md");
    assert!(workspace.layout.panes()[1].tabs[0].pinned);
    let first = workspace.layout.panes()[0].id;
    workspace.active_pane = first;
    let (tab, _) = workspace.active_note_tab().unwrap();
    assert!(tab.note_view().unwrap().reading);
}

#[test]
fn tabs_move_to_a_window_and_return_when_it_closes() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");
    let ctx = harness.ctx.clone();
    harness
        .state_mut()
        .open_path(&ctx, &path("Other.md"), OpenIn::NewTab);
    harness.run();

    run(&mut harness, Command::MoveToNewWindow);
    assert_eq!(harness.state().windows.len(), 1);
    assert_eq!(harness.state().active_path().unwrap().as_str(), "Other.md");
    assert_eq!(harness.state().layout.panes()[0].tabs.len(), 1);
    let saved = SavedWorkspace::capture(harness.state());
    harness.state_mut().windows[0].closed = true;
    harness.run();

    assert!(harness.state().windows.is_empty());
    assert_eq!(harness.state().layout.panes()[0].tabs.len(), 2);
    assert_eq!(saved, SavedWorkspace::capture(harness.state()));
}

/// Wait until the search index has caught up with everything sent to it.
fn index_settled(harness: &mut Harness<'_, Workspace>) {
    harness.state().search.flush();
    harness.run();
}

#[test]
fn search_pane_groups_results_and_opens_the_clicked_line() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    index_settled(&mut harness);

    act(
        &mut harness,
        Action::OpenSearch("back tag:project".to_owned()),
    );
    wait_for(&mut harness, "1 file");
    harness.get_by_label("Back to [[Home]] #project").click();
    harness.run();

    assert_eq!(harness.state().active_path(), Some(&path("Other.md")));
    assert_eq!(cursor_line(harness.state_mut()), 2);
}

#[test]
fn search_pane_runs_typed_queries_and_reports_errors() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    index_settled(&mut harness);
    run(&mut harness, Command::ShowSearch);

    let query = harness.get_by_label("Query");
    query.focus();
    query.type_text("task-todo:task");
    wait_for(&mut harness, "- [ ] task");
    act(&mut harness, Action::OpenSearch("(open".to_owned()));
    wait_for(&mut harness, "missing closing `)`");
    assert!(harness.query_by_label("Bookmark search").is_none());

    act(&mut harness, Action::OpenSearch("task".to_owned()));
    wait_for(&mut harness, "1 file");
    harness.get_by_label("Bookmark search").click();
    harness.run();
    let items = harness.state().bookmarks.items();
    assert_eq!(
        bookmarks::Bookmark::of(&items[items.len() - 1]),
        bookmarks::Bookmark::Search("task")
    );
}

#[test]
fn saved_edits_are_searchable() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Other.md");
    type_into_editor(&mut harness, "zebra ");

    run(&mut harness, Command::Save);
    index_settled(&mut harness);
    act(&mut harness, Action::OpenSearch("zebra".to_owned()));

    wait_for(&mut harness, "1 file");
}

#[test]
fn replace_previews_changes_and_applies_to_checked_files() {
    let fixture = fixture();
    fs::write(fixture.vault.path().join("Third.md"), "Home sweet home\n").unwrap();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");
    run(&mut harness, Command::ToggleRightSidebar);
    run(&mut harness, Command::ReplaceInFiles);

    for (field, text) in [("Find", "home"), ("Replace with", "House")] {
        let field = harness.get_by_label(field);
        field.focus();
        field.type_text(text);
        harness.run();
    }
    harness.run();
    harness.get_by_label("Match case").click();
    harness.get_by_label("Preview").click();
    wait_for(&mut harness, "Replace 1 matches in 1 files");
    harness.get_by_label("Match case").click();
    harness.get_by_label("Preview").click();
    wait_for(&mut harness, "Replace 4 matches in 3 files");
    harness.get_by_label("Third  (2)").click();
    harness.run();
    harness.get_by_label("Replace 2 matches in 2 files").click();
    harness.run();

    harness.get_by_label("Replaced 2 matches in 2 files.");
    assert!(read(&fixture, "Home.md").starts_with("# House\n"));
    assert_eq!(
        harness.state().active_text().unwrap(),
        read(&fixture, "Home.md")
    );
    assert_eq!(
        read(&fixture, "Other.md"),
        "# Other\n\nBack to [[House]] #project\n"
    );
    assert_eq!(read(&fixture, "Third.md"), "Home sweet home\n");
}

#[test]
fn query_blocks_show_results_in_reading_view() {
    let fixture = fixture();
    fs::write(
        fixture.vault.path().join("Queries.md"),
        "```query\ntag:project\n```\n",
    )
    .unwrap();
    let mut harness = harness(&fixture, FakeClipboard::default());
    index_settled(&mut harness);
    run(&mut harness, Command::ToggleLeftSidebar);
    run(&mut harness, Command::ToggleRightSidebar);
    open(&mut harness, "Queries.md");

    run(&mut harness, Command::ToggleReadingView);
    wait_for(&mut harness, "1 result");
    harness.get_by_label("Other").click();
    harness.run();

    assert_eq!(harness.state().active_path(), Some(&path("Other.md")));
}

/// The graph shown in the active tab.
fn graph_tab(workspace: &Workspace) -> &GraphView {
    let pane = workspace.pane(workspace.active_pane).unwrap();
    match &pane.active_tab().unwrap().content {
        TabContent::Graph(graph) => graph,
        TabContent::Empty | TabContent::Note(_) | TabContent::File(_) => panic!("not a graph tab"),
    }
}

/// Run frames until the graph's layout has come to rest.
fn settle(harness: &mut Harness<'_, Workspace>, graph: impl Fn(&Workspace) -> &GraphView) {
    for _ in 0..500 {
        harness.run();
        if graph(harness.state()).rested() {
            // One more frame draws the final positions.
            harness.run();
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the graph layout never settled");
}

/// Click the primary button at a screen position.
fn click_at(harness: &mut Harness<'_, Workspace>, position: Pos2) {
    harness.hover_at(position);
    harness.run();
    harness.drag_at(position);
    harness.step();
    harness.drop_at(position);
    harness.run();
}

#[test]
fn graph_tab_shows_the_vault_and_opens_clicked_notes_beside_it() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());

    run(&mut harness, Command::OpenGraph);
    settle(&mut harness, graph_tab);
    let mut keys = graph_tab(harness.state()).node_keys();
    keys.sort_unstable();
    assert_eq!(keys, ["Home.md", "Other.md"]);
    harness.get_by_role_and_label(Role::Image, "Graph view");
    let other = graph_tab(harness.state())
        .node_screen_pos("Other.md")
        .unwrap();
    click_at(&mut harness, other);

    let pane = harness.state().pane(harness.state().active_pane).unwrap();
    assert_eq!(pane.tabs.len(), 2);
    assert!(matches!(pane.tabs[0].content, TabContent::Graph(_)));
    assert_eq!(harness.state().active_path(), Some(&path("Other.md")));
}

#[test]
fn dragging_a_node_moves_it_and_settings_change_the_graph() {
    let fixture = fixture();
    let mut harness = harness(&fixture, FakeClipboard::default());
    run(&mut harness, Command::OpenGraph);
    settle(&mut harness, graph_tab);

    let home = graph_tab(harness.state())
        .node_screen_pos("Home.md")
        .unwrap();
    harness.hover_at(home);
    harness.run();
    harness.drag_at(home);
    harness.step();
    let target = home + vec2(-80.0, 40.0);
    harness.hover_at(target);
    harness.step();
    let dragged = graph_tab(harness.state())
        .node_screen_pos("Home.md")
        .unwrap();
    harness.drop_at(target);
    harness.run();
    assert!((dragged - target).length() < 1.0, "node at {dragged:?}");

    harness.get_by_label("Graph settings").click();
    harness.run();
    harness
        .get_by_role_and_label(Role::CheckBox, "Tags")
        .click();
    harness.get_by_label("Existing files only").click();
    settle(&mut harness, graph_tab);
    let mut keys = graph_tab(harness.state()).node_keys();
    keys.sort_unstable();
    assert_eq!(keys, ["#project", "?missing", "Home.md", "Other.md"]);

    let filter = harness.get_by_label("Search files");
    filter.focus();
    filter.type_text("file:Home");
    for _ in 0..200 {
        harness.run();
        if graph_tab(harness.state()).node_keys() == ["Home.md", "?missing"] {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!(
        "filter never applied: {:?}",
        graph_tab(harness.state()).node_keys()
    );
}

#[test]
fn local_graph_follows_the_active_note() {
    let fixture = fixture();
    fs::write(fixture.vault.path().join("Far.md"), "[[Other]]").unwrap();
    let mut harness = harness(&fixture, FakeClipboard::default());
    open(&mut harness, "Home.md");

    run(&mut harness, Command::ShowLocalGraph);
    settle(&mut harness, |workspace| &workspace.local_graph);
    let mut near: Vec<String> = harness
        .state()
        .local_graph
        .node_keys()
        .into_iter()
        .map(str::to_owned)
        .collect();
    near.sort_unstable();
    open(&mut harness, "Far.md");
    settle(&mut harness, |workspace| &workspace.local_graph);
    let mut far = harness.state().local_graph.node_keys();
    far.sort_unstable();

    assert_eq!(near, ["Home.md", "Other.md"]);
    assert_eq!(far, ["Far.md", "Other.md"]);
    harness.get_by_label("Local graph");
}

#[test]
fn graph_tabs_are_restored_with_the_layout() {
    let fixture = fixture();
    {
        let mut harness = harness(&fixture, FakeClipboard::default());
        run(&mut harness, Command::OpenGraph);
        harness.state_mut().close();
    }

    let mut harness = harness(&fixture, FakeClipboard::default());
    harness.run();

    graph_tab(harness.state());
    harness.get_by_role_and_label(Role::Image, "Graph view");
}

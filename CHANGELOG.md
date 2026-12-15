# Changelog

All notable changes to BrainForge are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Graph view (Phase 6):
  - Global graph (Ctrl+G) in a tab, restored with the layout, and a local graph of the
    active note in the right sidebar with a depth of one to five links.
  - Force-directed layout (link springs, Barnes-Hut repulsion computed in parallel with
    rayon, centering) on its own thread, paced to the frame rate and stopping once it
    settles.
  - Filters: search query, tags, attachments, existing files only, orphans; color groups
    by search query; display settings (node size, link thickness, arrows, label fade) and
    force sliders.
  - Pan, zoom around the pointer, drag nodes, hover to highlight neighbors, click to open.
  - Custom painter: one anti-aliased mesh per frame with viewport culling and simpler
    shapes for tiny nodes; labels fade in with zoom.
  - Frame benchmarks at 10,000 nodes: a layout step takes ~5 ms and a frame's mesh
    ~2.3 ms, within the 16 ms budget for 60 FPS.
- Search (Phase 5):
  - `brainforge-search`: a tantivy index of note text, names, tags, properties and paths,
    stored next to the metadata cache and updated incrementally (only files whose
    modification time or size changed are re-read).
  - Query language: words, `"phrases"`, `/regex/`, `OR`, `-` exclusion, parentheses,
    `file:`, `path:`, `tag:`, `line:`, `block:`, `section:`, `task:`, `task-todo:`,
    `task-done:` and `[property:value]`. The index narrows candidates and the rest are
    checked in parallel; typical queries take under 25 ms on 50,000 notes.
  - Search pane (Ctrl+Shift+F) with results grouped by file, highlighted matching lines,
    click-to-jump, live re-runs as notes change, and "Bookmark search".
  - Vault-wide search and replace with a per-file preview (regex with `$1` groups, match
    case, whole word); open notes change in their editor so the change can be undone.
  - ` ```query ` code blocks show live search results in reading view.
  - "Search for this tag" in the tags pane's context menu; search bookmarks open the
    search pane.
  - Query-latency benchmarks on a 50,000-note vault.
- Navigation and workspace (Phase 4):
  - Horizontal and vertical splits with draggable dividers; a note open in several panes
    shares one document, with its own cursor and scroll position per tab.
  - Pinned tabs, linked panes (links open in the partner pane), per-tab back/forward
    history, and pop-out windows whose tabs return to the main window when closed.
  - Quick switcher (Ctrl+O): fuzzy search over paths and aliases, recent files when
    empty, create on miss.
  - Command palette (Ctrl+P) with every action registered as a command; recent commands
    first.
  - Customizable hotkeys in Settings with conflict warnings; saved in the app settings.
  - File explorer tree with empty folders, four sort orders, drag-and-drop moves and
    context menus (open in new tab or to the right, rename, delete, bookmark, new note or
    folder).
  - Sidebar views: backlinks with linked and unlinked mentions and their lines (searched
    in parallel in the background), outgoing links (resolved and unresolved), outline
    tree that jumps to headings, nested tags with counts, and every property in the vault.
  - Bookmarks for files, headings, folders and searches, stored in Obsidian's
    `.obsidian/bookmarks.json` (unknown fields are kept).
  - Workspace layout (panes, tabs, view modes, scroll positions, sidebars, explorer sort,
    recent files) saved to `.brainforge/workspace.json` and restored on open.
- `brainforge-core`: `Vault::folders` lists every folder, including empty ones.
- Desktop app (Phase 3):
  - Vault picker: open a folder, create a vault, recent vaults; the last vault reopens at
    startup. Settings and the recent list are saved in the platform config folder.
  - Layout with ribbon, resizable file explorer, tabs, backlinks and outline sidebar, and a
    status bar with word and character counts, save state and view mode.
  - Themes: dark (default), light, dark blue and gray.
  - Rope-based Markdown editor: undo/redo with typing grouped, multiple cursors, find and
    replace, word wrap, a spellcheck hook, list continuation, and commands for bold,
    italic, code, highlight, strikethrough, checklists, heading levels and indentation.
  - Live preview (rendered except on lines being edited, with images and Mermaid diagrams
    inline) and a reading view with clickable links, embedded notes and images, callouts,
    tables, footnotes and task checkboxes.
  - Autocomplete for note names after `[[` and tags after `#`; Ctrl+hover link previews.
  - Debounced autosave; external edits reload clean notes, and conflict with unsaved edits
    asks which version to keep. Deleted notes keep their text and can be recreated.
  - Image, PDF (pure-Rust rendering on background threads) and audio viewers; video opens
    in the system player.
  - Drag-and-drop files and Ctrl+V images into notes, saved to the attachment folder.
  - Headless `egui_kittest` tests for every view and editor benchmarks.
- `brainforge-markdown`: Mermaid diagrams rendered to SVG in pure Rust (`render_mermaid`,
  via `ariel-rs`), and safe-subset HTML (`sanitize_html`, via `ammonia`; `html_runs` for
  display).
- `brainforge-core`: `Vault::create_file` for attachments.
- `brainforge-markdown` Obsidian-flavored Markdown:
  - `parse_document`: syntax tree with source spans for callouts (types, titles, folding),
    `==highlights==`, tags, task lists, tables, footnotes, inline and display math, code
    blocks, wikilinks and embeds with heading and block subpaths.
  - `%%comments%%` (inline and multi-line) are dropped by both parsers; links and tags in
    comments, code, math and escaped `\#text` are ignored.
  - `Frontmatter`: typed properties (text, list, number, checkbox, date, date-time).
  - `highlight_code`: syntax highlighting for code blocks with dark and light themes.
  - Property tests over generated Markdown, a corpus of realistic notes, and parse
    throughput benchmarks.
- `brainforge-markdown`: one-pass metadata extraction with `pulldown-cmark`: wikilinks,
  embeds, Markdown links to vault files, inline and frontmatter tags, aliases, headings,
  block IDs.
- `brainforge-core` vault engine:
  - `Vault`: parallel vault scan (hidden and excluded folders skipped), create, atomic
    write, delete to system trash, and rename/move of files and folders that rewrites
    every link to them.
  - `VaultIndex`: Obsidian-style link resolution, backlinks and unresolved links, updated
    incrementally.
  - `MetadataCache`: persisted metadata so reopening only re-parses changed notes.
  - `VaultWatcher`: debounced detection of changes made outside BrainForge.
  - `VaultSettings`: reads `.obsidian/app.json`, stores overrides in
    `.brainforge/settings.toml`; attachment folder and link format settings.
- Benchmarks for opening a 10k-note vault with and without the metadata cache.

- Cargo workspace with crates `brainforge-core`, `brainforge-markdown`, `brainforge-search`,
  `brainforge-plugin`, `brainforge-app` and `brainforge-testkit`.
- Desktop window (`brainforge` binary) with dark theme by default and Ctrl+scroll zoom.

### Changed

- Editor shortcuts are now commands run through the hotkey system, so they can be
  rebound. Ctrl+0 resets zoom; "Remove heading" has no default shortcut.
- Saving bookmarks or the layout creates `.obsidian/` or `.brainforge/` when missing.
- CI installs ALSA development headers on Linux for audio playback.
- Application icon, embedded in the Windows executable and set as the window icon.
- Logging to a daily rolling file in the platform data directory, configurable with `RUST_LOG`.
- `brainforge-testkit`: deterministic, parallel synthetic vault generator, the `vaultgen` CLI,
  and `criterion` benchmarks.
- GitHub Actions CI: format, clippy, tests, docs and benchmark build on Windows x86-64,
  Linux x86-64 and Linux ARM64.
- Dual MIT / Apache-2.0 license.

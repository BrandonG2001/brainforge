<p align="center"><img src="assets/icon.png" width="128" alt="BrainForge icon"></p>

# BrainForge

BrainForge is a fast, local-first Markdown knowledge base written in Rust. It works on a
folder of plain `.md` files (a vault), links notes with `[[wikilinks]]`, and is designed to
open existing Obsidian vaults without conversion.

**Status:** early development. The vault engine (`brainforge-core`) indexes vaults, resolves
links and updates them on rename; the Markdown parser (`brainforge-markdown`) covers
Obsidian's syntax, including Mermaid diagrams and safe HTML. The app opens and creates
vaults and edits notes in source, live preview or reading view.

## Using the app

- **Vaults:** the start screen opens a folder as a vault, creates a new one, or reopens a
  recent one. The last vault reopens at startup (Settings, in the ribbon, turns this off).
- **Layout:** ribbon on the far left; a left sidebar with files, search, bookmarks, tags
  and properties; tabs in the center; backlinks (linked and unlinked mentions), outgoing
  links, outline and local graph on the right; status bar with word count and view mode at the bottom.
- **Panes:** split right or down (drag the divider to resize), pin tabs, link two panes so
  links clicked in one open in the other, and move a tab to its own window. Each tab has
  back/forward history. Panes, tabs, sidebars and scroll positions are restored when the
  vault reopens (saved in `.brainforge/workspace.json`).
- **File explorer:** sort by name or modified time, drag files and folders onto a folder
  to move them (links are updated), right-click for rename, delete, bookmark and more.
- **Bookmarks** are shared with Obsidian (`.obsidian/bookmarks.json`).
- **Search (Ctrl+Shift+F)** finds notes as you type and lists each file's matching lines
  with the matches highlighted; click a line to jump to it. "Bookmark search" saves the
  query. "Replace in files" previews every change, file by file, before making it.
  Right-click a tag in the tags pane to search for it.
- **Graph view (Ctrl+G)** shows every note as a dot and every link as a line. Scroll to
  zoom, drag the background to pan, drag a dot to move it, hover to highlight its
  neighbors, and click to open the note in a new tab (Ctrl+click: in a split). "Graph
  settings" filters by search query, shows tags, attachments, orphans and missing notes,
  colors groups of notes by query, and adjusts sizes, arrows, label fading and the layout
  forces. The **local graph** in the right sidebar shows the active note's neighborhood,
  up to five links away.
- **Embedded searches:** a ` ```query ` code block shows live results in reading view.
- **Command palette (Ctrl+P)** lists every action. **Hotkeys** can be changed in Settings,
  which warns when two commands share a shortcut.
- **Themes:** dark (default), light, dark blue and gray, in Settings. Ctrl+scroll zooms.
- **Notes save automatically** two seconds after you stop typing. If a note changes on
  disk while you have unsaved edits, BrainForge asks which version to keep instead of
  overwriting; on exit an unresolved conflict is saved as `Note (conflicted copy).md`.
- **Files:** images, PDFs and audio open in tabs; video opens in your system player.
  Drop files on a note or paste an image with Ctrl+V to add them to the attachment folder.

| Shortcut | Action |
| --- | --- |
| Ctrl+P | Command palette (every action) |
| Ctrl+O | Quick switcher: open a file by name or alias; Ctrl+Enter opens a new tab, Shift+Enter creates the note |
| Ctrl+N / Ctrl+W / Ctrl+S | New note / close tab / save now |
| Ctrl+Tab, Ctrl+Shift+Tab | Next, previous tab |
| Ctrl+Alt+Left, Ctrl+Alt+Right | Navigate back, forward |
| F2 | Rename current file |
| Ctrl+Comma | Settings |
| Ctrl+=, Ctrl+-, Ctrl+0 | Zoom in, out, reset |
| Ctrl+E | Switch between editing and reading view |
| Ctrl+B, Ctrl+I | Bold, italic |
| Ctrl+Shift+K, Ctrl+Shift+H, Ctrl+Shift+X | Inline code, highlight, strikethrough |
| Ctrl+L | Toggle checklist item |
| Ctrl+1 ... Ctrl+6 | Heading level 1-6 ("Remove heading" is in the command palette) |
| Tab, Shift+Tab | Indent, outdent list items |
| Ctrl+F, Ctrl+H, F3, Shift+F3 | Find, replace, next match, previous match |
| Ctrl+D, Alt+click, Ctrl+Alt+Up/Down | Add cursors |
| Ctrl+Z, Ctrl+Y | Undo, redo |
| `[[`, `#` | Autocomplete note names, tags |
| Ctrl+click, Ctrl+hover | Follow a link, preview a link |
| Ctrl+Shift+F | Search all files |
| Ctrl+G | Graph view |

Every shortcut can be changed in Settings.

### Search syntax

Words match at the start of a word anywhere in a note's name or text, ignoring case;
several words must all appear. Combine terms with `OR`, exclude with `-term`, and group
with parentheses.

| Syntax | Finds notes |
| --- | --- |
| `"exact phrase"` | containing the phrase |
| `/regex/` | matching a regular expression |
| `file:name`, `path:folder` | by file name or path |
| `tag:#tag` | with the tag (or a tag nested under it) |
| `line:(a b)`, `block:(a b)`, `section:(a b)` | with the terms on one line, block or section |
| `task:x`, `task-todo:x`, `task-done:x` | with a matching task (any, open, done) |
| `[status]`, `[status:draft]` | with the property (and value) |

The search index is kept next to the metadata cache, outside the vault, and only files
that changed since the last run are re-read when a vault opens.

## Performance

Opening a generated 10,000-note vault (`cargo bench -p brainforge-core --bench vault`):

| Case | Time |
| --- | --- |
| Without metadata cache (every note parsed) | ~97 ms |
| With metadata cache | ~34 ms |

Parsing (`cargo bench -p brainforge-markdown --bench parse`), single thread:

| Parser | Throughput |
| --- | --- |
| Metadata extraction (`extract_metadata`) | ~150 MiB/s |
| Full syntax tree (`parse_document`) | ~113 MiB/s |

Editor and rendering (`cargo bench -p brainforge-app --bench editor` and
`cargo bench -p brainforge-markdown --bench parse -- extras`):

| Operation | Time |
| --- | --- |
| Type one character in a 10,000-line note | ~0.5 µs |
| Classify all lines of a 10,000-line note for live preview | ~0.1 ms |
| Find every match in a 10,000-line note | ~0.36 ms |
| Render one rich line for live preview | ~4.5 µs |
| Render a Mermaid flowchart to SVG | ~0.5 ms |
| Sanitize an HTML block | ~7 µs |
| Rank 20,000 file names for the quick switcher (parallel) | ~1.2 ms |

Search on a generated 50,000-note vault (`cargo bench -p brainforge-search --bench search`):

| Query | Time |
| --- | --- |
| `anvil` | ~6.3 ms |
| `note 004217` | ~1.3 ms |
| `anvil OR forge -brain` | ~8.7 ms |
| `tag:#tag-7 -tag:#tag-3` | ~0.7 ms |
| `[tags:tag-12]` | ~20 ms |
| `"forge brain"` | ~4.7 ms |
| `path:folder-003 tag:tag-1` | ~0.9 ms |
| `line:(forge brain) tag:tag-2` | ~3.7 ms |
| `/note 0042\d\d/` | ~11.6 ms |

Graph view at 10,000 nodes and 30,000 links (`cargo bench -p brainforge-app --bench graph`);
a 60 FPS frame has 16 ms:

| Work | Thread | Time |
| --- | --- | --- |
| One layout step (Barnes-Hut, parallel) | layout | ~5.2 ms |
| Frame mesh with the whole graph in view | UI | ~2.3 ms |
| Frame mesh zoomed in (off-screen items culled) | UI | ~0.9 ms |
| Hover hit test | UI | ~0.02 ms |

Measured on a 20-thread x86-64 Windows desktop with a warm OS file cache.

## Platforms

| Platform | Status |
| --- | --- |
| Windows x86-64 | Supported |
| Linux x86-64 | Supported |
| Linux ARM64 | Supported |

## Building

Requires the latest stable Rust toolchain ([rustup.rs](https://rustup.rs)).

On Debian/Ubuntu, install the windowing and audio (ALSA) libraries first:

```sh
sudo apt-get install libxkbcommon-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libwayland-dev libasound2-dev
```

Then:

```sh
cargo run --release -p brainforge-app        # run the app
cargo test --workspace                       # run all tests
cargo bench --workspace                      # run benchmarks
```

## Workspace

| Crate | Responsibility |
| --- | --- |
| `brainforge-core` | Vault, note model, link graph, metadata cache |
| `brainforge-markdown` | Obsidian-flavored Markdown parsing |
| `brainforge-search` | Full-text search index and query language |
| `brainforge-plugin` | WASM plugin host and API |
| `brainforge-app` | Desktop application (`brainforge` binary): picker, workspace, editor, viewers |
| `brainforge-testkit` | Synthetic vault generator for tests and benchmarks |

## Test vaults

`vaultgen` writes a deterministic synthetic vault for testing and profiling:

```sh
cargo run --release -p brainforge-testkit --bin vaultgen -- target/vault-10k --notes 10000
```

Run with `--help` for folder, link, word, tag and seed options. It refuses to write into a
non-empty directory.

## Logs

Logs go to a daily rolling file (7 kept):

- Windows: `%LOCALAPPDATA%\BrainForge\data\logs`
- Linux: `~/.local/share/brainforge/logs`

Set `RUST_LOG` to change the level, e.g. `RUST_LOG=brainforge=debug`.

## Contributing

Before each commit:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT),
at your option.

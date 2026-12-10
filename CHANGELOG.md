# Changelog

All notable changes to BrainForge are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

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

- CI installs ALSA development headers on Linux for audio playback.
- Application icon, embedded in the Windows executable and set as the window icon.
- Logging to a daily rolling file in the platform data directory, configurable with `RUST_LOG`.
- `brainforge-testkit`: deterministic, parallel synthetic vault generator, the `vaultgen` CLI,
  and `criterion` benchmarks.
- GitHub Actions CI: format, clippy, tests, docs and benchmark build on Windows x86-64,
  Linux x86-64 and Linux ARM64.
- Dual MIT / Apache-2.0 license.

# Changelog

All notable changes to BrainForge are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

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
- Application icon, embedded in the Windows executable and set as the window icon.
- Logging to a daily rolling file in the platform data directory, configurable with `RUST_LOG`.
- `brainforge-testkit`: deterministic, parallel synthetic vault generator, the `vaultgen` CLI,
  and `criterion` benchmarks.
- GitHub Actions CI: format, clippy, tests, docs and benchmark build on Windows x86-64,
  Linux x86-64 and Linux ARM64.
- Dual MIT / Apache-2.0 license.

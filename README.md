<p align="center"><img src="assets/icon.png" width="128" alt="BrainForge icon"></p>

# BrainForge

BrainForge is a fast, local-first Markdown knowledge base written in Rust. It works on a
folder of plain `.md` files (a vault), links notes with `[[wikilinks]]`, and is designed to
open existing Obsidian vaults without conversion.

**Status:** early development. The vault engine (`brainforge-core`) indexes vaults, resolves
links and updates them on rename; the Markdown parser (`brainforge-markdown`) covers
Obsidian's syntax. The app currently opens an empty window.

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

Measured on a 20-thread x86-64 Windows desktop with a warm OS file cache.

## Platforms

| Platform | Status |
| --- | --- |
| Windows x86-64 | Supported |
| Linux x86-64 | Supported |
| Linux ARM64 | Supported |

## Building

Requires the latest stable Rust toolchain ([rustup.rs](https://rustup.rs)).

On Debian/Ubuntu, install the windowing libraries first:

```sh
sudo apt-get install libxkbcommon-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libwayland-dev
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
| `brainforge-app` | Desktop application (`brainforge` binary) |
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

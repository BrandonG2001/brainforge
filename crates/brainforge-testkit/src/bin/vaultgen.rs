//! `vaultgen`: write a synthetic vault to disk for manual testing and profiling.
//!
//! ```text
//! cargo run --release -p brainforge-testkit --bin vaultgen -- target/vault-10k --notes 10000
//! ```

use std::fs;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use brainforge_testkit::{FsVaultWriter, VaultSpec, generate_vault};
use clap::Parser;

/// Generate a synthetic BrainForge vault.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Args {
    /// Directory to create the vault in; must be empty or not exist yet.
    output: PathBuf,
    /// Number of notes.
    #[arg(long, default_value = "1000")]
    notes: NonZeroUsize,
    /// Number of folders the notes are spread across.
    #[arg(long, default_value = "20")]
    folders: NonZeroUsize,
    /// Wikilinks per note.
    #[arg(long, default_value_t = 5)]
    links: usize,
    /// Body words per note.
    #[arg(long, default_value_t = 200)]
    words: usize,
    /// Frontmatter tags per note.
    #[arg(long, default_value_t = 2)]
    tags: usize,
    /// Random seed; the same arguments always produce the same vault.
    #[arg(long, default_value_t = 0)]
    seed: u64,
}

fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(
        is_missing_or_empty(&args.output)?,
        "{} is not empty; refusing to write into it",
        args.output.display()
    );

    let spec = VaultSpec::new(args.notes)
        .with_folder_count(args.folders)
        .with_links_per_note(args.links)
        .with_words_per_note(args.words)
        .with_tags_per_note(args.tags)
        .with_seed(args.seed);
    let started = Instant::now();
    let report = generate_vault(&spec, &FsVaultWriter::new(&args.output))?;

    eprintln!(
        "wrote {} notes ({} bytes) to {} in {:.2?}",
        report.notes_written(),
        report.bytes_written(),
        args.output.display(),
        started.elapsed()
    );
    Ok(())
}

/// True when `path` does not exist or is an empty directory, so no user files are overwritten.
fn is_missing_or_empty(path: &Path) -> Result<bool> {
    match fs::read_dir(path) {
        Ok(mut entries) => Ok(entries.next().is_none()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

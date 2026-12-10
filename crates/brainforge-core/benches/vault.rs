//! Vault loading benchmarks on a generated 10k-note vault (Phase 1 exit criterion:
//! under 1 s with a metadata cache, under 5 s without).
//!
//! "Without cache" parses every note; the OS file cache is warm in both cases, since a
//! truly cold disk cannot be reproduced between iterations.

// `criterion_group!` expands to undocumented public functions.
#![allow(missing_docs)]

use std::num::NonZeroUsize;
use std::path::Path;

use brainforge_core::{MetadataCache, Vault};
use brainforge_testkit::{FsVaultWriter, VaultSpec, generate_vault};
use criterion::{Criterion, criterion_group, criterion_main};

const NOTE_COUNT: usize = 10_000;

fn bench_load(criterion: &mut Criterion) {
    let folder = tempfile::tempdir().expect("temporary folder");
    let root = folder.path().join("vault");
    let spec = VaultSpec::new(NonZeroUsize::new(NOTE_COUNT).expect("non-zero"))
        .with_folder_count(NonZeroUsize::new(50).expect("non-zero"));
    generate_vault(&spec, &FsVaultWriter::new(&root)).expect("vault generated");
    let cache_file = folder.path().join("cache.bin");
    Vault::open(&root, None)
        .and_then(|vault| vault.save_cache(&cache_file))
        .expect("cache saved");

    let mut group = criterion.benchmark_group("vault_load_10k");
    group.sample_size(10);
    group.bench_function("without_cache", |bencher| {
        bencher.iter(|| Vault::open(&root, None).expect("vault opens"));
    });
    group.bench_function("with_cache", |bencher| {
        bencher.iter(|| open_with_cache(&root, &cache_file));
    });
    group.finish();
}

fn open_with_cache(root: &Path, cache_file: &Path) -> Vault {
    let cache = MetadataCache::load(cache_file).expect("cache loads");
    Vault::open(root, Some(cache)).expect("vault opens")
}

criterion_group!(benches, bench_load);
criterion_main!(benches);

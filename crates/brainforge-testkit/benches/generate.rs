//! Benchmarks for the synthetic vault generator.

// `criterion_group!` expands to undocumented public functions.
#![allow(missing_docs)]

use std::hint::black_box;
use std::io;
use std::num::NonZeroUsize;
use std::path::Path;

use brainforge_testkit::{VaultSpec, VaultWriter, generate_vault};
use criterion::{Criterion, Throughput, criterion_group, criterion_main};

/// Discards everything, so benchmarks measure rendering and parallelism, not disk speed.
struct NullWriter;

impl VaultWriter for NullWriter {
    fn create_dir(&self, _relative: &Path) -> io::Result<()> {
        Ok(())
    }

    fn write_note(&self, _relative: &Path, contents: &str) -> io::Result<()> {
        black_box(contents);
        Ok(())
    }
}

fn spec(note_count: usize) -> VaultSpec {
    VaultSpec::new(NonZeroUsize::new(note_count).expect("benchmark note counts are non-zero"))
        .with_folder_count(NonZeroUsize::new(50).expect("50 is non-zero"))
}

fn bench_render_note(criterion: &mut Criterion) {
    let spec = spec(10_000);
    criterion.bench_function("render_note/200_words", |bencher| {
        bencher.iter(|| spec.render_note(black_box(1234)));
    });
}

fn bench_generate_vault(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("generate_vault");
    for note_count in [1_000, 10_000] {
        let spec = spec(note_count);
        group.throughput(Throughput::Elements(note_count as u64));
        group.bench_function(format!("{note_count}_notes"), |bencher| {
            bencher.iter(|| generate_vault(&spec, &NullWriter).expect("NullWriter never fails"));
        });
    }
    group.finish();
}

criterion_group!(benches, bench_render_note, bench_generate_vault);
criterion_main!(benches);

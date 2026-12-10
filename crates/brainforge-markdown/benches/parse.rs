//! Parse throughput for both parsers on generated notes and a feature-rich note.

// `criterion_group!` expands to undocumented public functions.
#![allow(missing_docs)]

use std::hint::black_box;
use std::num::NonZeroUsize;

use brainforge_markdown::{extract_metadata, parse_document};
use brainforge_testkit::VaultSpec;
use criterion::{Criterion, Throughput, criterion_group, criterion_main};

const RICH_NOTE: &str = include_str!("../tests/corpus/project-plan.md");

fn bench_parse(criterion: &mut Criterion) {
    let spec = VaultSpec::new(NonZeroUsize::new(1_000).expect("non-zero"));
    let notes: Vec<String> = (0..spec.note_count())
        .map(|i| spec.render_note(i))
        .collect();
    let generated_bytes: usize = notes.iter().map(String::len).sum();

    let mut group = criterion.benchmark_group("parse");
    // `as u64` widens `usize`, which is at most 64 bits on every target.
    group.throughput(Throughput::Bytes(generated_bytes as u64));
    group.bench_function("metadata_1k_generated", |bencher| {
        bencher.iter(|| {
            notes
                .iter()
                .for_each(|note| drop(extract_metadata(black_box(note))))
        });
    });
    group.bench_function("document_1k_generated", |bencher| {
        bencher.iter(|| {
            notes
                .iter()
                .for_each(|note| drop(parse_document(black_box(note))))
        });
    });
    group.throughput(Throughput::Bytes(RICH_NOTE.len() as u64));
    group.bench_function("metadata_rich_note", |bencher| {
        bencher.iter(|| extract_metadata(black_box(RICH_NOTE)));
    });
    group.bench_function("document_rich_note", |bencher| {
        bencher.iter(|| parse_document(black_box(RICH_NOTE)));
    });
    group.finish();
}

criterion_group!(benches, bench_parse);
criterion_main!(benches);

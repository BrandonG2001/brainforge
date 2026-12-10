//! Parse throughput for both parsers on generated notes and a feature-rich note.

// `criterion_group!` expands to undocumented public functions.
#![allow(missing_docs)]

use std::hint::black_box;
use std::num::NonZeroUsize;

use brainforge_markdown::{
    CodeTheme, extract_metadata, html_runs, parse_document, render_mermaid, sanitize_html,
};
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

const FLOWCHART: &str = "graph TD\n    A[Start] --> B{Ready?}\n    B -->|yes| C[Ship]\n    B -->|no| D[Fix]\n    D --> B\n";
const HTML: &str = "<div><b>Bold</b> <i>italic</i> <a href=\"https://example.com\" onclick=\"x()\">link</a><script>alert(1)</script><ul><li>one</li><li>two</li></ul></div>";

fn bench_extras(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("extras");
    group.bench_function("mermaid_flowchart", |bencher| {
        bencher.iter(|| render_mermaid(black_box(FLOWCHART), CodeTheme::Dark));
    });
    group.bench_function("sanitize_html", |bencher| {
        bencher.iter(|| sanitize_html(black_box(HTML)));
    });
    group.bench_function("html_runs", |bencher| {
        bencher.iter(|| html_runs(black_box(HTML)));
    });
    group.finish();
}

criterion_group!(benches, bench_parse, bench_extras);
criterion_main!(benches);

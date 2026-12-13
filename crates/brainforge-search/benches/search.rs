//! Query latency on a synthetic 50,000-note vault (`cargo bench -p brainforge-search`).
// `criterion_group!` expands to undocumented public functions.
#![allow(missing_docs)]

use std::collections::HashMap;
use std::hint::black_box;
use std::num::NonZeroUsize;

use brainforge_search::{NoteInput, Query, SearchIndex};
use brainforge_testkit::VaultSpec;
use criterion::{Criterion, criterion_group, criterion_main};

const NOTES: usize = 50_000;

fn bench_search(criterion: &mut Criterion) {
    let spec = VaultSpec::new(NonZeroUsize::new(NOTES).expect("non-zero"));
    let notes: HashMap<String, String> = (0..NOTES)
        .map(|index| {
            let path = spec.note_path(index).to_string_lossy().replace('\\', "/");
            (path, spec.render_note(index))
        })
        .collect();
    let index = SearchIndex::open(None).expect("in-memory index");
    let mut writer = index.writer().expect("writer");
    for (path, text) in &notes {
        writer
            .upsert(NoteInput {
                path,
                text,
                stamp: 0,
            })
            .expect("indexed");
    }
    writer.commit().expect("committed");
    index.reload().expect("reloaded");
    let source = |path: &str| notes.get(path).cloned();

    let mut group = criterion.benchmark_group("search 50k notes");
    for text in [
        "anvil",
        "note 004217",
        "anvil OR forge -brain",
        "tag:#tag-7 -tag:#tag-3",
        "[tags:tag-12]",
        "\"forge brain\"",
        "path:folder-003 tag:tag-1",
        "line:(forge brain) tag:tag-2",
        "/note 0042\\d\\d/",
    ] {
        let query = Query::parse(text).expect("valid").expect("non-empty");
        group.bench_function(text, |bencher| {
            bencher.iter(|| {
                index
                    .search(black_box(&query), &source)
                    .expect("search runs")
            });
        });
    }
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(20);
    targets = bench_search
}
criterion_main!(benches);

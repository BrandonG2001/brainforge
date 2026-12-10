//! Editor hot paths on a large note: typing, search, list continuation and preview.

// `criterion_group!` expands to undocumented public functions.
#![allow(missing_docs)]

use std::hint::black_box;

use brainforge_app::editor::buffer::{EditBuffer, EditKind, Selection};
use brainforge_app::editor::commands::newline;
use brainforge_app::editor::preview::{BlockContext, EditorStyle, preview_line};
use brainforge_app::fuzzy::rank;
use criterion::{Criterion, criterion_group, criterion_main};

/// Lines in the benchmark note (about 600 KB).
const LINES: usize = 10_000;

fn large_note() -> String {
    (0..LINES)
        .map(|line| match line % 4 {
            0 => format!("## Heading {line}\n"),
            1 => format!("- [ ] task {line} with **bold** and [[Note {line}]]\n"),
            2 => format!("Plain text line {line} with `code` and a #tag and ==highlight==.\n"),
            _ => "\n".to_owned(),
        })
        .collect()
}

fn bench_editor(criterion: &mut Criterion) {
    let text = large_note();
    let middle = text.chars().count() / 2;
    let style = EditorStyle::from_visuals(&egui::Visuals::dark(), 16.0);
    let mut group = criterion.benchmark_group("editor");

    group.bench_function("type_char_mid_10k_lines", |bencher| {
        let mut buffer = EditBuffer::new(&text);
        buffer.set_selection(Selection::cursor(middle));
        bencher.iter(|| buffer.insert(black_box("a"), EditKind::Typing));
    });
    group.bench_function("newline_in_list_10k_lines", |bencher| {
        let mut buffer = EditBuffer::new(&text);
        let line_two_end = buffer.line_end(1);
        buffer.set_selection(Selection::cursor(line_two_end));
        bencher.iter(|| newline(black_box(&mut buffer)));
    });
    group.bench_function("find_all_10k_lines", |bencher| {
        let buffer = EditBuffer::new(&text);
        bencher.iter(|| buffer.find_all(black_box("note 5"), false));
    });
    group.bench_function("block_context_10k_lines", |bencher| {
        bencher.iter(|| BlockContext::new(black_box(&text).lines()));
    });
    group.bench_function("preview_rich_line", |bencher| {
        let line = "- [ ] task with **bold**, *italic*, `code`, [[Note|alias]] and ==mark==";
        bencher.iter(|| preview_line(black_box(line), &style));
    });
    group.finish();
}

/// Quick switcher ranking over a 20 000-file vault (runs on every keystroke).
fn bench_fuzzy(criterion: &mut Criterion) {
    let names: Vec<String> = (0..20_000)
        .map(|index| format!("Projects/Area {}/Meeting notes {index}", index % 50))
        .collect();
    criterion.bench_function("rank 20k names", |bencher| {
        bencher.iter(|| {
            rank(
                names.iter(),
                |name| name.as_str(),
                black_box("mtg nts 19"),
                50,
            )
        });
    });
}

criterion_group!(benches, bench_editor, bench_fuzzy);
criterion_main!(benches);

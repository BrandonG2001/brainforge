//! Property tests: both parsers accept any input without panicking, and every span
//! they report is inside the source and on character boundaries (so slicing the
//! source with it cannot panic either).

use std::ops::Range;

use brainforge_markdown::{
    Block, BlockKind, Callout, Inline, InlineKind, extract_metadata, parse_document,
};
use proptest::prelude::*;

/// Markdown made from fragments that exercise the tricky syntax: nesting, unclosed
/// markers, comments, frontmatter fences and multibyte text.
fn markdown() -> impl Strategy<Value = String> {
    let fragment = prop::sample::select(vec![
        "---\n",
        "a: [b, c]\n",
        "# ",
        "> ",
        "> [!note]- ",
        "- ",
        "1. ",
        "- [x] ",
        "```",
        "$$",
        "$",
        "`",
        "%%",
        "==",
        "**",
        "*",
        "~~",
        "[[",
        "]]",
        "![[",
        "|",
        "#",
        "^id",
        "[^1]",
        "[^1]: ",
        "[a](b)",
        "<https://x.y>",
        "| a | b |\n|---|:-:|\n",
        "<div>",
        "\n",
        "\n\n",
        "  ",
        "\t",
        "word",
        " ",
        "é",
        "漢字",
        "\\",
        "&amp;",
        "#tag/sub",
    ]);
    prop::collection::vec(fragment, 0..60).prop_map(|parts| parts.concat())
}

fn assert_span(source: &str, span: &Range<usize>) {
    assert!(
        span.start <= span.end && span.end <= source.len(),
        "{span:?} out of bounds"
    );
    assert!(source.is_char_boundary(span.start) && source.is_char_boundary(span.end));
}

fn check_blocks(source: &str, blocks: &[Block]) {
    for block in blocks {
        assert_span(source, &block.span());
        match block.kind() {
            BlockKind::Paragraph(inlines)
            | BlockKind::Heading {
                content: inlines, ..
            } => {
                check_inlines(source, inlines);
            }
            BlockKind::Quote(blocks) | BlockKind::Footnote { blocks, .. } => {
                check_blocks(source, blocks);
            }
            BlockKind::Callout(callout) => check_callout(source, callout),
            BlockKind::List { items, .. } => {
                for item in items {
                    assert_span(source, &item.span());
                    check_blocks(source, item.blocks());
                }
            }
            BlockKind::Table(table) => {
                let cells = table.header().iter().chain(table.rows().iter().flatten());
                for cell in cells {
                    check_inlines(source, cell);
                }
            }
            BlockKind::Code { .. } | BlockKind::Rule | BlockKind::Html(_) => {}
        }
    }
}

fn check_callout(source: &str, callout: &Callout) {
    check_inlines(source, callout.title());
    check_blocks(source, callout.body());
}

fn check_inlines(source: &str, inlines: &[Inline]) {
    for inline in inlines {
        assert_span(source, &inline.span());
        match inline.kind() {
            InlineKind::Emphasis(children)
            | InlineKind::Strong(children)
            | InlineKind::Strikethrough(children)
            | InlineKind::Highlight(children) => check_inlines(source, children),
            InlineKind::Link(link) => check_inlines(source, link.content()),
            InlineKind::Text(_)
            | InlineKind::Code(_)
            | InlineKind::Tag(_)
            | InlineKind::Math { .. }
            | InlineKind::FootnoteRef(_)
            | InlineKind::SoftBreak
            | InlineKind::HardBreak
            | InlineKind::Html(_) => {}
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    #[test]
    fn document_spans_are_valid(source in markdown()) {
        let document = parse_document(&source);

        if let Some(span) = document.frontmatter_span() {
            assert_span(&source, &span);
        }
        check_blocks(&source, document.blocks());
    }

    #[test]
    fn metadata_spans_are_valid(source in markdown()) {
        let metadata = extract_metadata(&source);

        let spans = metadata
            .links()
            .iter()
            .map(|link| link.span())
            .chain(metadata.headings().iter().map(|heading| heading.span()))
            .chain(metadata.block_ids().iter().map(|block_id| block_id.span()));
        for span in spans {
            assert_span(&source, &span);
        }
    }

    #[test]
    fn arbitrary_text_never_panics(source in any::<String>()) {
        parse_document(&source);
        extract_metadata(&source);
    }
}

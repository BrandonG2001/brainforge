//! Realistic notes in `tests/corpus/` with the links, embeds, tags and structure
//! Obsidian reports for them (Phase 2 exit criterion).

use brainforge_markdown::{
    BlockKind, CalloutFold, Document, LinkKind, NoteMetadata, PropertyValue, Subpath,
    extract_metadata, parse_document,
};

/// `include_str!` embeds the file into the test binary at compile time.
const PROJECT_PLAN: &str = include_str!("corpus/project-plan.md");
const DAILY_NOTE: &str = include_str!("corpus/daily-note.md");

/// `(target, subpath, display, embed)` for every internal link, in order.
type LinkSummary<'a> = (&'a str, Option<&'a Subpath>, Option<&'a str>, bool);

fn links(metadata: &NoteMetadata) -> Vec<LinkSummary<'_>> {
    metadata
        .links()
        .iter()
        .map(|link| {
            (
                link.target(),
                link.subpath(),
                link.display(),
                link.is_embed(),
            )
        })
        .collect()
}

fn tags(metadata: &NoteMetadata) -> Vec<&str> {
    metadata.tags().iter().map(|tag| tag.as_str()).collect()
}

fn block_kinds(document: &Document) -> Vec<&'static str> {
    document
        .blocks()
        .iter()
        .map(|block| match block.kind() {
            BlockKind::Paragraph(_) => "paragraph",
            BlockKind::Heading { .. } => "heading",
            BlockKind::Quote(_) => "quote",
            BlockKind::Callout(_) => "callout",
            BlockKind::List { .. } => "list",
            BlockKind::Code { .. } => "code",
            BlockKind::Table(_) => "table",
            BlockKind::Rule => "rule",
            BlockKind::Html(_) => "html",
            BlockKind::Footnote { .. } => "footnote",
        })
        .collect()
}

#[test]
fn project_plan_metadata() {
    let metadata = extract_metadata(PROJECT_PLAN);

    let heading = |text: &str| Subpath::Heading(text.into());
    let block = Subpath::Block("key-quote".into());
    assert_eq!(
        links(&metadata),
        vec![
            (
                "Ideas",
                Some(&heading("Next steps")),
                Some("next steps"),
                false
            ),
            ("research/Sources", None, None, false),
            (
                "specs/Spec v2.md",
                Some(&heading("Scope")),
                Some("the spec"),
                false
            ),
            ("People/Dana", None, None, false),
            ("People/Sam", None, None, false),
            ("diagrams/architecture.png", None, None, true),
            ("Ideas", Some(&block), None, true),
            (
                "research/Sources",
                Some(&heading("2025")),
                Some("2025 survey"),
                false
            ),
        ]
    );
    assert_eq!(metadata.links()[2].kind(), LinkKind::Markdown);
    assert_eq!(
        tags(&metadata),
        [
            "project",
            "planning/q1",
            "risk",
            "team/core",
            "status/blocked"
        ]
    );
    assert_eq!(metadata.aliases(), ["Plan", "Roadmap 2026"]);
    assert_eq!(metadata.block_ids()[0].id(), "build-step");
    let link_text = &PROJECT_PLAN[metadata.links()[0].span()];
    assert_eq!(link_text, "[[Ideas#Next steps|next steps]]");
}

#[test]
fn project_plan_document() {
    let document = parse_document(PROJECT_PLAN);

    assert_eq!(
        block_kinds(&document),
        [
            "heading",
            "paragraph",
            "callout",
            "heading",
            "table",
            "list",
            "paragraph",
            "code",
            "paragraph",
            "paragraph",
            "paragraph",
            "footnote",
        ]
    );
    let frontmatter = document.frontmatter().expect("frontmatter");
    assert_eq!(
        frontmatter.get("priority"),
        Some(&PropertyValue::Number(2.0))
    );
    assert_eq!(
        frontmatter.get("reviewed"),
        Some(&PropertyValue::Checkbox(true))
    );
    assert!(matches!(
        frontmatter.get("due"),
        Some(PropertyValue::Date(_))
    ));
    let BlockKind::Callout(callout) = document.blocks()[2].kind() else {
        panic!("expected a callout");
    };
    assert_eq!(callout.kind(), "warning");
    assert_eq!(callout.fold(), Some(CalloutFold::Collapsed));
    assert_eq!(&PROJECT_PLAN[callout.title()[0].span()], "Open risks");
    let BlockKind::Table(table) = document.blocks()[4].kind() else {
        panic!("expected a table");
    };
    assert_eq!(table.rows().len(), 2);
}

#[test]
fn daily_note_metadata() {
    let metadata = extract_metadata(DAILY_NOTE);

    let heading = |text: &str| Subpath::Heading(text.into());
    assert_eq!(
        links(&metadata),
        vec![
            ("People/Dana", None, Some("Dana"), false),
            ("Reading list", None, None, true),
            ("Ideas", None, None, false),
            ("Quotes", Some(&heading("Seneca")), None, false),
            ("", Some(&heading("Tasks")), None, false),
        ]
    );
    // Not tags: `#hashtags` in code, `\#not-tag` (escaped), `#123` (all digits), and
    // `#secret` (in a comment).
    assert_eq!(
        tags(&metadata),
        ["budget", "lieu/café", "quote-tag", "meta"]
    );
}

#[test]
fn daily_note_document() {
    let document = parse_document(DAILY_NOTE);

    assert_eq!(
        block_kinds(&document),
        [
            "heading",
            "heading",
            "list",
            "quote",
            "callout",
            "paragraph"
        ]
    );
    let BlockKind::List { items, .. } = document.blocks()[2].kind() else {
        panic!("expected a list");
    };
    let checked: Vec<_> = items.iter().map(|item| item.checked()).collect();
    assert_eq!(checked, [Some(true), Some(false), None]);
    let nested = items[1].blocks().last().map(|block| block.kind());
    assert!(matches!(nested, Some(BlockKind::List { .. })));
}

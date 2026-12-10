//! Writing link text: choosing a link path for a target and retargeting an existing
//! link in place while keeping its subpath, display text and embed marker.

use std::ops::Range;

use brainforge_markdown::LinkKind;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};

use crate::path::VaultPath;
use crate::settings::LinkFormat;

/// Characters percent-encoded in Markdown link destinations (Obsidian encodes spaces;
/// the rest would end or confuse the destination).
const MARKDOWN_DEST: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'(')
    .add(b')')
    .add(b'<')
    .add(b'>')
    .add(b'#')
    .add(b'%');

/// How to write a link to one file from one note.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LinkStyle {
    /// Path style.
    pub format: LinkFormat,
    /// True when no other file shares the target's name.
    pub name_is_unique: bool,
}

/// Link path for `target` as written in `source`.
///
/// Wikilinks drop `.md`; Markdown links keep it and are percent-encoded.
pub(crate) fn link_path(
    target: &VaultPath,
    source: &VaultPath,
    kind: LinkKind,
    style: LinkStyle,
) -> String {
    let path = match style.format {
        LinkFormat::Shortest if style.name_is_unique => target.file_name().to_owned(),
        LinkFormat::Shortest | LinkFormat::Absolute => target.as_str().to_owned(),
        LinkFormat::Relative => relative_path(source.parent(), target.as_str()),
    };
    match kind {
        LinkKind::Wiki if target.is_markdown() => path[..path.len() - ".md".len()].to_owned(),
        LinkKind::Wiki => path,
        LinkKind::Markdown => utf8_percent_encode(&path, MARKDOWN_DEST).to_string(),
    }
}

/// Path from `folder` to `target`, both vault-relative.
fn relative_path(folder: &str, target: &str) -> String {
    let from: Vec<&str> = folder
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let to: Vec<&str> = target.split('/').collect();
    let shared = from
        .iter()
        .zip(&to)
        .take_while(|(left, right)| left == right)
        .count();
    let mut parts: Vec<&str> = vec![".."; from.len() - shared];
    parts.extend_from_slice(&to[shared..]);
    parts.join("/")
}

/// Rewrite the path of a link's raw source text, keeping everything else.
///
/// # Arguments
///
/// * `raw` - The link exactly as in the note, e.g. `![[Old#Part|shown]]` or `[x](Old.md#Part)`
/// * `kind` - Syntax of the link
/// * `new_path` - Replacement path from [`link_path`]
///
/// # Returns
///
/// The rewritten link, or `None` if `raw` is not a link of that kind.
pub(crate) fn retarget(raw: &str, kind: LinkKind, new_path: &str) -> Option<String> {
    let path = path_range(raw, kind)?;
    let mut rewritten = String::with_capacity(raw.len() + new_path.len());
    rewritten.push_str(&raw[..path.start]);
    rewritten.push_str(new_path);
    rewritten.push_str(&raw[path.end..]);
    Some(rewritten)
}

/// Byte range of the path part (before `#`, `|` and any title) inside a raw link.
fn path_range(raw: &str, kind: LinkKind) -> Option<Range<usize>> {
    match kind {
        LinkKind::Wiki => {
            let start = raw.find("[[")? + 2;
            let inner_end = raw.rfind("]]")?;
            let inner = raw.get(start..inner_end)?;
            let end = inner.find(['#', '|']).unwrap_or(inner.len());
            Some(start..start + end)
        }
        LinkKind::Markdown => {
            // The last `](` starts the destination even when the text holds an image.
            let open = raw.rfind("](")? + 2;
            let destination = raw.get(open..raw.len().checked_sub(1)?)?;
            let (offset, destination) = match destination.strip_prefix('<') {
                Some(bracketed) => (1, &bracketed[..bracketed.find('>')?]),
                None => (
                    0,
                    &destination[..destination
                        .find(char::is_whitespace)
                        .unwrap_or(destination.len())],
                ),
            };
            let end = destination.find('#').unwrap_or(destination.len());
            Some(open + offset..open + offset + end)
        }
    }
}

/// Apply non-overlapping replacements to `text` in one pass.
pub(crate) fn apply_edits(text: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
    edits.sort_unstable_by_key(|(range, _)| range.start);
    let mut output =
        String::with_capacity(text.len() + edits.iter().map(|(_, new)| new.len()).sum::<usize>());
    let mut position = 0;
    for (range, replacement) in edits {
        output.push_str(&text[position..range.start]);
        output.push_str(&replacement);
        position = range.end;
    }
    output.push_str(&text[position..]);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> VaultPath {
        VaultPath::new(text).unwrap()
    }

    fn style(format: LinkFormat, name_is_unique: bool) -> LinkStyle {
        LinkStyle {
            format,
            name_is_unique,
        }
    }

    #[test]
    fn link_path_formats() {
        let target = path("Projects/My Plan.md");
        let source = path("Journal/2026/Day.md");

        assert_eq!(
            link_path(
                &target,
                &source,
                LinkKind::Wiki,
                style(LinkFormat::Shortest, true)
            ),
            "My Plan"
        );
        assert_eq!(
            link_path(
                &target,
                &source,
                LinkKind::Wiki,
                style(LinkFormat::Shortest, false)
            ),
            "Projects/My Plan"
        );
        assert_eq!(
            link_path(
                &target,
                &source,
                LinkKind::Wiki,
                style(LinkFormat::Absolute, true)
            ),
            "Projects/My Plan"
        );
        assert_eq!(
            link_path(
                &target,
                &source,
                LinkKind::Wiki,
                style(LinkFormat::Relative, true)
            ),
            "../../Projects/My Plan"
        );
        assert_eq!(
            link_path(
                &target,
                &source,
                LinkKind::Markdown,
                style(LinkFormat::Absolute, true)
            ),
            "Projects/My%20Plan.md"
        );
    }

    #[test]
    fn attachments_keep_their_extension_in_wikilinks() {
        let target = path("img/a b.png");

        assert_eq!(
            link_path(
                &target,
                &path("n.md"),
                LinkKind::Wiki,
                style(LinkFormat::Shortest, true)
            ),
            "a b.png"
        );
    }

    #[test]
    fn relative_path_in_same_and_child_folders() {
        assert_eq!(relative_path("A", "A/x.md"), "x.md");
        assert_eq!(relative_path("", "A/x.md"), "A/x.md");
        assert_eq!(relative_path("A/B", "A/C/x.md"), "../C/x.md");
    }

    #[test]
    fn retarget_wikilinks_keeps_subpath_alias_and_embed() {
        assert_eq!(
            retarget("[[Old]]", LinkKind::Wiki, "New").unwrap(),
            "[[New]]"
        );
        assert_eq!(
            retarget("![[Old#Part|shown]]", LinkKind::Wiki, "Dir/New").unwrap(),
            "![[Dir/New#Part|shown]]"
        );
        assert_eq!(
            retarget("[[Old|a|b]]", LinkKind::Wiki, "New").unwrap(),
            "[[New|a|b]]"
        );
    }

    #[test]
    fn retarget_markdown_links_keeps_fragment_title_and_text() {
        assert_eq!(
            retarget("[x](Old.md)", LinkKind::Markdown, "New.md").unwrap(),
            "[x](New.md)"
        );
        assert_eq!(
            retarget(
                "[x](Old%20One.md#Part \"title\")",
                LinkKind::Markdown,
                "New.md"
            )
            .unwrap(),
            "[x](New.md#Part \"title\")"
        );
        assert_eq!(
            retarget("[x](<Old One.md>)", LinkKind::Markdown, "New.md").unwrap(),
            "[x](<New.md>)"
        );
        assert_eq!(
            retarget("[![i](a.png)](Old.md)", LinkKind::Markdown, "New.md").unwrap(),
            "[![i](a.png)](New.md)"
        );
    }

    #[test]
    fn retarget_rejects_non_links() {
        assert!(retarget("plain", LinkKind::Wiki, "x").is_none());
        assert!(retarget("plain", LinkKind::Markdown, "x").is_none());
    }

    #[test]
    fn apply_edits_in_any_order() {
        let edited = apply_edits(
            "a [[x]] b [[y]] c",
            vec![(10..15, "[[Y2]]".into()), (2..7, "[[X]]".into())],
        );

        assert_eq!(edited, "a [[X]] b [[Y2]] c");
    }
}

//! Fast metadata extraction for the vault index: one streaming pass, no syntax tree.

use std::ops::Range;

use percent_encoding::percent_decode_str;
use pulldown_cmark::{CowStr, Event, LinkType, MetadataBlockKind, Tag as MdTag, TagEnd};
use serde::{Deserialize, Serialize};

use crate::events::events;
use crate::frontmatter::Frontmatter;
use crate::syntax::{
    Subpath, eq_ignore_case, find_tags, is_escaped, is_external, split_subpath, trailing_block_id,
};

/// Everything the vault index needs to know about one note.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NoteMetadata {
    frontmatter: Option<String>,
    aliases: Vec<String>,
    tags: Vec<Tag>,
    links: Vec<LinkRef>,
    headings: Vec<Heading>,
    block_ids: Vec<BlockId>,
}

impl NoteMetadata {
    /// Raw YAML between the frontmatter `---` fences, if the note has frontmatter.
    /// Parse it with [`Frontmatter::parse`] for typed properties.
    pub fn frontmatter(&self) -> Option<&str> {
        self.frontmatter.as_deref()
    }

    /// Alternative names from the `aliases` (or `alias`) frontmatter property.
    pub fn aliases(&self) -> &[String] {
        &self.aliases
    }

    /// Unique tags (case-insensitive) from frontmatter and body, in order of first use.
    pub fn tags(&self) -> &[Tag] {
        &self.tags
    }

    /// Links and embeds to vault files, in document order.
    pub fn links(&self) -> &[LinkRef] {
        &self.links
    }

    /// Headings in document order.
    pub fn headings(&self) -> &[Heading] {
        &self.headings
    }

    /// Block IDs (`^id`) in document order.
    pub fn block_ids(&self) -> &[BlockId] {
        &self.block_ids
    }

    /// Add a tag unless an equal one (ignoring case) is already present.
    fn push_tag(&mut self, name: &str) {
        if !name.is_empty()
            && !self
                .tags
                .iter()
                .any(|tag| eq_ignore_case(tag.as_str(), name))
        {
            self.tags.push(Tag(name.to_owned()));
        }
    }
}

/// A tag without its leading `#`, e.g. `project/active`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Tag(String);

impl Tag {
    /// The tag text without `#`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Syntax a link was written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LinkKind {
    /// `[[target]]` or `![[target]]`.
    Wiki,
    /// `[text](target)` or `![alt](target)`.
    Markdown,
}

/// One link or embed to a vault file, as written in the note.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LinkRef {
    kind: LinkKind,
    embed: bool,
    target: String,
    subpath: Option<Subpath>,
    display: Option<String>,
    span: Range<usize>,
}

impl LinkRef {
    /// Syntax the link was written in.
    pub fn kind(&self) -> LinkKind {
        self.kind
    }

    /// True for embeds (`![[...]]`, `![...](...)`).
    pub fn is_embed(&self) -> bool {
        self.embed
    }

    /// Link path as written, percent-decoded, without subpath, e.g. `folder/Note`.
    /// Empty for links into the same note (`[[#Heading]]`).
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Heading or block the link points into.
    pub fn subpath(&self) -> Option<&Subpath> {
        self.subpath.as_ref()
    }

    /// Display text: the part after `|` in a wikilink, or a Markdown link's text.
    pub fn display(&self) -> Option<&str> {
        self.display.as_deref()
    }

    /// Byte range of the whole link in the note, including `!` for embeds.
    pub fn span(&self) -> Range<usize> {
        self.span.clone()
    }
}

/// A heading and its plain text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heading {
    level: u8,
    text: String,
    span: Range<usize>,
}

impl Heading {
    /// Level 1 to 6.
    pub fn level(&self) -> u8 {
        self.level
    }

    /// Heading text without `#` markers or formatting.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Byte range of the heading line(s) in the note.
    pub fn span(&self) -> Range<usize> {
        self.span.clone()
    }
}

/// A `^block-id` marker and the block it identifies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockId {
    id: String,
    span: Range<usize>,
}

impl BlockId {
    /// The ID without `^`.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Byte range of the paragraph or list item that ends with the marker.
    pub fn span(&self) -> Range<usize> {
        self.span.clone()
    }
}

/// Extract links, tags, headings, block IDs and frontmatter from a note in one pass.
/// Content inside `%%comments%%`, code and math is ignored.
///
/// # Arguments
///
/// * `text` - The note's full Markdown source
///
/// # Returns
///
/// The note's metadata; malformed frontmatter YAML is kept raw but yields no tags or aliases.
pub fn extract_metadata(text: &str) -> NoteMetadata {
    let mut extractor = Extractor {
        source: text,
        ..Extractor::default()
    };
    for (event, range) in events(text) {
        extractor.handle(event, range);
    }
    extractor.metadata
}

/// A link whose display text is still being collected.
#[derive(Debug)]
struct PendingLink {
    link: LinkRef,
    keep_display: bool,
    display: String,
}

/// Streaming state for [`extract_metadata`]. `'a` is the lifetime of the note text,
/// which borrowed text events point into.
#[derive(Debug, Default)]
struct Extractor<'a> {
    /// The whole note, to look behind text events for escapes.
    source: &'a str,
    metadata: NoteMetadata,
    in_frontmatter: bool,
    in_code_block: bool,
    heading: Option<(u8, usize, String)>,
    /// `None` entries keep the stack balanced for external links, which are not recorded.
    links: Vec<Option<PendingLink>>,
    block_start: usize,
    last_text: Option<CowStr<'a>>,
}

impl<'a> Extractor<'a> {
    fn handle(&mut self, event: Event<'a>, range: Range<usize>) {
        match event {
            Event::Start(tag) => self.start(tag, range),
            Event::End(tag) => self.end(tag, range),
            Event::Text(text) => self.text(text, is_escaped(self.source, range.start)),
            Event::Code(code) => {
                self.append_inline_text(&code);
                self.last_text = None;
            }
            Event::SoftBreak | Event::HardBreak => self.append_inline_text(" "),
            Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::Html(_)
            | Event::InlineHtml(_)
            | Event::FootnoteReference(_)
            | Event::Rule
            | Event::TaskListMarker(_) => self.last_text = None,
        }
    }

    fn start(&mut self, tag: MdTag<'a>, range: Range<usize>) {
        match tag {
            MdTag::MetadataBlock(MetadataBlockKind::YamlStyle) => self.in_frontmatter = true,
            MdTag::CodeBlock(_) => self.in_code_block = true,
            MdTag::Heading { level, .. } => {
                // `level as u8` converts the H1..H6 enum to 1..6.
                self.heading = Some((level as u8, range.start, String::new()));
            }
            MdTag::Link {
                link_type,
                dest_url,
                ..
            } => {
                self.links
                    .push(pending_link(link_type, &dest_url, false, range));
            }
            MdTag::Image {
                link_type,
                dest_url,
                ..
            } => {
                self.links
                    .push(pending_link(link_type, &dest_url, true, range));
            }
            MdTag::Paragraph | MdTag::Item => {
                self.block_start = range.start;
                self.last_text = None;
            }
            // A nested list inside a tight list item ends the item's own text.
            MdTag::List(_) => self.take_block_id(range.start),
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd, range: Range<usize>) {
        match tag {
            TagEnd::MetadataBlock(MetadataBlockKind::YamlStyle) => self.in_frontmatter = false,
            TagEnd::CodeBlock => self.in_code_block = false,
            TagEnd::Heading(_) => {
                if let Some((level, start, text)) = self.heading.take() {
                    self.metadata.headings.push(Heading {
                        level,
                        text: text.trim().to_owned(),
                        span: start..range.end,
                    });
                }
            }
            TagEnd::Link | TagEnd::Image => {
                if let Some(Some(pending)) = self.links.pop() {
                    let mut link = pending.link;
                    if pending.keep_display && !pending.display.is_empty() {
                        link.display = Some(pending.display);
                    }
                    self.metadata.links.push(link);
                }
                self.last_text = None;
            }
            TagEnd::Paragraph | TagEnd::Item => self.take_block_id(range.end),
            _ => {}
        }
    }

    fn text(&mut self, text: CowStr<'a>, escaped: bool) {
        if self.in_frontmatter {
            self.parse_frontmatter(&text);
            return;
        }
        if self.in_code_block {
            return;
        }
        self.append_inline_text(&text);
        if self.links.is_empty() {
            for (_, name) in find_tags(&text, escaped) {
                self.metadata.push_tag(name);
            }
            self.last_text = Some(text);
        }
    }

    /// Add inline text to the open heading and the innermost open link's display text.
    fn append_inline_text(&mut self, text: &str) {
        if let Some((_, _, heading)) = &mut self.heading {
            heading.push_str(text);
        }
        if let Some(Some(pending)) = self.links.last_mut() {
            pending.display.push_str(text);
        }
    }

    /// Record a `^id` at the end of the block's last text, if present.
    fn take_block_id(&mut self, block_end: usize) {
        let Some(text) = self.last_text.take() else {
            return;
        };
        if let Some((_, id)) = trailing_block_id(&text) {
            self.metadata.block_ids.push(BlockId {
                id: id.to_owned(),
                span: self.block_start..block_end,
            });
        }
    }

    fn parse_frontmatter(&mut self, yaml: &str) {
        self.metadata.frontmatter = Some(yaml.to_owned());
        let frontmatter = Frontmatter::parse(yaml);
        for tag in frontmatter.tags() {
            self.metadata.push_tag(tag);
        }
        self.metadata
            .aliases
            .extend_from_slice(frontmatter.aliases());
    }
}

/// Classify a parsed link; external URLs and autolinks become `None`.
fn pending_link(
    link_type: LinkType,
    dest: &str,
    embed: bool,
    span: Range<usize>,
) -> Option<PendingLink> {
    let (kind, keep_display, dest) = match link_type {
        LinkType::WikiLink { has_pothole } => (LinkKind::Wiki, has_pothole, dest.to_owned()),
        LinkType::Inline
        | LinkType::Reference
        | LinkType::ReferenceUnknown
        | LinkType::Collapsed
        | LinkType::CollapsedUnknown
        | LinkType::Shortcut
        | LinkType::ShortcutUnknown => {
            if dest.is_empty() || is_external(dest) {
                return None;
            }
            (
                LinkKind::Markdown,
                true,
                percent_decode_str(dest).decode_utf8_lossy().into_owned(),
            )
        }
        LinkType::Autolink | LinkType::Email => return None,
    };
    let (target, subpath) = split_subpath(&dest);
    Some(PendingLink {
        link: LinkRef {
            kind,
            embed,
            target: target.to_owned(),
            subpath,
            display: None,
            span,
        },
        keep_display,
        display: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag_names(metadata: &NoteMetadata) -> Vec<&str> {
        metadata.tags().iter().map(Tag::as_str).collect()
    }

    #[test]
    fn wikilink_with_heading_and_alias() {
        let text = "See [[Folder/Note#Part two|the note]] now.";

        let metadata = extract_metadata(text);

        let link = &metadata.links()[0];
        assert_eq!(link.kind(), LinkKind::Wiki);
        assert!(!link.is_embed());
        assert_eq!(link.target(), "Folder/Note");
        assert_eq!(link.subpath(), Some(&Subpath::Heading("Part two".into())));
        assert_eq!(link.display(), Some("the note"));
        assert_eq!(&text[link.span()], "[[Folder/Note#Part two|the note]]");
    }

    #[test]
    fn plain_wikilink_has_no_display() {
        assert_eq!(extract_metadata("[[Note]]").links()[0].display(), None);
    }

    #[test]
    fn embed_span_includes_bang() {
        let text = "x ![[image.png|300]] y";

        let metadata = extract_metadata(text);

        let embed = &metadata.links()[0];
        assert!(embed.is_embed());
        assert_eq!(embed.target(), "image.png");
        assert_eq!(&text[embed.span()], "![[image.png|300]]");
    }

    #[test]
    fn block_and_same_note_links() {
        let metadata = extract_metadata("[[Note#^abc-1]] and [[#Local]]");

        assert_eq!(
            metadata.links()[0].subpath(),
            Some(&Subpath::Block("abc-1".into()))
        );
        assert_eq!(metadata.links()[1].target(), "");
        assert_eq!(
            metadata.links()[1].subpath(),
            Some(&Subpath::Heading("Local".into()))
        );
    }

    #[test]
    fn markdown_links_are_decoded_and_external_links_skipped() {
        let text = "[a](My%20Note.md) [b](https://example.com) [c](mailto:x@y.z) ![i](img/a.png) <https://x.y>";

        let metadata = extract_metadata(text);

        let targets: Vec<_> = metadata
            .links()
            .iter()
            .map(|link| (link.target(), link.is_embed()))
            .collect();
        assert_eq!(targets, vec![("My Note.md", false), ("img/a.png", true)]);
        assert_eq!(metadata.links()[0].kind(), LinkKind::Markdown);
        assert_eq!(metadata.links()[0].display(), Some("a"));
    }

    #[test]
    fn links_in_code_and_comments_are_ignored() {
        let metadata =
            extract_metadata("`[[No]]` %%[[Hidden]] #hidden%%\n\n```\n[[No]] #no\n```\n\n[[Yes]]");

        let targets: Vec<_> = metadata.links().iter().map(LinkRef::target).collect();
        assert_eq!(targets, vec!["Yes"]);
        assert!(metadata.tags().is_empty());
    }

    #[test]
    fn tags_follow_obsidian_rules() {
        let text =
            "#alpha mid#no #2024 #y2024 #nested/tag-x_1 #Alpha (#paren) $#math$ [#inlink](x.md)";

        let metadata = extract_metadata(text);

        assert_eq!(
            tag_names(&metadata),
            vec!["alpha", "y2024", "nested/tag-x_1"]
        );
    }

    #[test]
    fn frontmatter_tags_and_aliases() {
        let text =
            "---\ntags: [one, '#two']\naliases: First, Second\nother: 3\n---\nbody #one #three\n";

        let metadata = extract_metadata(text);

        assert_eq!(tag_names(&metadata), vec!["one", "two", "three"]);
        assert_eq!(metadata.aliases(), ["First", "Second"]);
        assert!(
            metadata
                .frontmatter()
                .is_some_and(|yaml| yaml.contains("other: 3"))
        );
    }

    #[test]
    fn malformed_frontmatter_is_kept_raw() {
        let metadata = extract_metadata("---\ntags: [unclosed\n---\ntext\n");

        assert!(metadata.tags().is_empty());
        assert_eq!(metadata.frontmatter(), Some("tags: [unclosed\n"));
    }

    #[test]
    fn headings_have_plain_text_and_level() {
        let metadata = extract_metadata("# Title with `code` and [[Link]]\n\n### Third #tag\n");

        let headings: Vec<_> = metadata
            .headings()
            .iter()
            .map(|h| (h.level(), h.text()))
            .collect();
        assert_eq!(
            headings,
            vec![(1, "Title with code and Link"), (3, "Third #tag")]
        );
        assert_eq!(tag_names(&metadata), vec!["tag"]);
    }

    #[test]
    fn block_ids_in_paragraphs_and_list_items() {
        let text = "Para text ^para1\n\n- item one ^item-1\n  - child\n- item two\n\nx^notid\n";

        let metadata = extract_metadata(text);

        let ids: Vec<_> = metadata.block_ids().iter().map(BlockId::id).collect();
        assert_eq!(ids, vec!["para1", "item-1"]);
        assert_eq!(&text[metadata.block_ids()[0].span()], "Para text ^para1\n");
    }

    #[test]
    fn link_at_end_of_paragraph_is_not_a_block_id() {
        assert!(
            extract_metadata("see [[Note#^abc]]\n")
                .block_ids()
                .is_empty()
        );
    }

    #[test]
    fn metadata_round_trips_through_serde() {
        let metadata = extract_metadata("---\ntags: a\n---\n# H\n[[L]] ^b\n");

        let yaml = serde_yaml_ng::to_string(&metadata).unwrap();
        let back: NoteMetadata = serde_yaml_ng::from_str(&yaml).unwrap();

        assert_eq!(back, metadata);
    }
}

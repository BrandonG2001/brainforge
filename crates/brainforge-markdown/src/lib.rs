//! Obsidian-flavored Markdown parsing for BrainForge.
//!
//! - [`extract_metadata`]: a fast single pass for the vault index, giving
//!   [`NoteMetadata`] (links, embeds, tags, aliases, headings, block IDs, frontmatter).
//! - [`parse_document`]: the full syntax tree ([`Document`]) with source spans, for
//!   rendering: callouts, highlights, tags, tasks, tables, math, footnotes, embeds.
//! - [`Frontmatter`]: typed properties (text, list, number, checkbox, date).
//! - [`highlight_code`]: syntax highlighting for code blocks.
//!
//! Both parsers share one event stream (`pulldown-cmark` with Obsidian's extensions),
//! drop `%%comments%%`, and ignore code and math when looking for links and tags.
//!
//! # Examples
//!
//! ```
//! use brainforge_markdown::{Subpath, extract_metadata};
//!
//! let note = "---\naliases: [Forge]\n---\n# Plan\nSee [[Ideas#Next|next steps]] #todo ^plan-1\n";
//! let metadata = extract_metadata(note);
//!
//! assert_eq!(metadata.aliases(), ["Forge"]);
//! assert_eq!(metadata.headings()[0].text(), "Plan");
//! assert_eq!(metadata.links()[0].target(), "Ideas");
//! assert_eq!(metadata.links()[0].subpath(), Some(&Subpath::Heading("Next".into())));
//! assert_eq!(metadata.tags()[0].as_str(), "todo");
//! assert_eq!(metadata.block_ids()[0].id(), "plan-1");
//! ```

mod document;
mod events;
mod frontmatter;
mod highlight;
mod metadata;
mod syntax;

pub use document::{
    Alignment, Block, BlockKind, Callout, CalloutFold, Destination, Document, Inline, InlineKind,
    Link, ListItem, Table, parse_document,
};
pub use frontmatter::{Frontmatter, Property, PropertyValue};
pub use highlight::{CodeTheme, StyledSpan, highlight_code};
pub use metadata::{BlockId, Heading, LinkKind, LinkRef, NoteMetadata, Tag, extract_metadata};
pub use syntax::Subpath;

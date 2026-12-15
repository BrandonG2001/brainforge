//! Full-text search for BrainForge vaults.
//!
//! - [`Query::parse`] reads Obsidian's search syntax (`tag:`, `line:`, `[property:value]`,
//!   `OR`, `-`, quoted phrases, `/regex/`).
//! - [`SearchIndex`] keeps a `tantivy` index of paths, names, text, tags and properties,
//!   updated file by file with an [`Indexer`], and runs queries against it.
//! - [`line_matches`] finds the lines to show as result snippets.
//! - [`Finder`] plans and [`apply`] performs find-and-replace with a preview.
//!
//! # Examples
//!
//! ```
//! use brainforge_search::{NoteInput, Query, SearchIndex};
//!
//! let index = SearchIndex::open(None).unwrap();
//! let mut writer = index.writer().unwrap();
//! writer.upsert(NoteInput { path: "Ideas.md", text: "Ship the #alpha", stamp: 1 }).unwrap();
//! writer.commit().unwrap();
//! index.reload().unwrap();
//!
//! let query = Query::parse("tag:alpha ship").unwrap().unwrap();
//! let found = index.search(&query, &|_: &str| None).unwrap();
//! assert_eq!(found, ["Ideas.md"]);
//! ```

mod eval;
mod index;
mod query;
mod replace;

pub use eval::{LineMatch, NoteFacts, Subject, line_matches, needs_text};
pub use index::{Indexer, NoteInput, SearchError, SearchIndex, TextSource};
pub use query::{Field, ParseError, Pattern, PatternKind, Query, TagPattern, Unit};
pub use replace::{FindOptions, Finder, Replacement, apply};

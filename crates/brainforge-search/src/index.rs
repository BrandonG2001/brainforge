//! The tantivy index and query execution.
//!
//! A query is compiled into a tantivy query that finds candidate notes. Words, tags and
//! property names are answered exactly by the index; phrases, regexes, `path:`/`file:`
//! and unit operators (`line:` and friends) only narrow the candidates, which are then
//! checked one by one, in parallel, against their text.

use std::collections::HashMap;
use std::path::Path;

use rayon::prelude::*;
use tantivy::collector::{Collector, SegmentCollector};
use tantivy::columnar::StrColumn;
use tantivy::directory::MmapDirectory;
use tantivy::query::{
    AllQuery, BooleanQuery, Occur, PhrasePrefixQuery, Query as IndexQuery, RegexQuery, TermQuery,
};
use tantivy::schema::{FAST, Field as IndexField, IndexRecordOption, STORED, STRING, Schema, TEXT};
use tantivy::tokenizer::TextAnalyzer;
use tantivy::{
    DocId, Index, IndexReader, IndexWriter, ReloadPolicy, Score, SegmentOrdinal, SegmentReader,
    TantivyDocument, Term,
};
use thiserror::Error;

use crate::eval::{NoteFacts, Subject, needs_text};
use crate::query::{Field, Pattern, PatternKind, Query};

/// Memory the writer may use before flushing a segment, split across its threads.
const WRITER_HEAP_BYTES: usize = 64 * 1024 * 1024;
/// Separates a property name from a value word in the `prop_terms` field.
const PROPERTY_SEPARATOR: char = '\u{1f}';

/// What can go wrong in the search index.
#[derive(Debug, Error)]
pub enum SearchError {
    /// tantivy failed to read or write the index.
    #[error("search index error: {0}")]
    Index(#[from] tantivy::TantivyError),
    /// The index folder cannot be opened.
    #[error("cannot open the search index folder: {0}")]
    Directory(#[from] tantivy::directory::error::OpenDirectoryError),
    /// A file of the index cannot be read or removed.
    #[error("cannot read the search index: {0}")]
    Io(#[from] std::io::Error),
}

/// Where the search engine gets a note's current text when it must check one.
///
/// `Sync` because candidates are checked on several threads at once.
pub trait TextSource: Sync {
    /// The text of the note at `path`, or `None` if it cannot be read.
    fn text(&self, path: &str) -> Option<String>;
}

/// Any `Fn(&str) -> Option<String>` closure is a text source.
impl<F: Fn(&str) -> Option<String> + Sync> TextSource for F {
    fn text(&self, path: &str) -> Option<String> {
        self(path)
    }
}

/// One file to index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteInput<'a> {
    /// Vault-relative path, e.g. `folder/Note.md`.
    pub path: &'a str,
    /// Its text (empty for attachments, which are found by name only).
    pub text: &'a str,
    /// Changes whenever the file changes (from its modification time and size).
    pub stamp: u64,
}

/// The index's fields.
#[derive(Debug, Clone, Copy)]
struct Fields {
    path: IndexField,
    name: IndexField,
    content: IndexField,
    tags: IndexField,
    prop_keys: IndexField,
    prop_terms: IndexField,
    stamp: IndexField,
}

impl Fields {
    fn schema() -> (Schema, Self) {
        let mut builder = Schema::builder();
        let fields = Self {
            // Exact path: deletes by term, sorts results and holds stamps' keys.
            path: builder.add_text_field("path", STRING | FAST),
            name: builder.add_text_field("name", TEXT),
            content: builder.add_text_field("content", TEXT),
            tags: builder.add_text_field("tags", STRING),
            prop_keys: builder.add_text_field("prop_keys", STRING),
            prop_terms: builder.add_text_field("prop_terms", STRING),
            stamp: builder.add_u64_field("stamp", FAST | STORED),
        };
        (builder.build(), fields)
    }
}

/// A file name without its extension.
fn stem(path: &str) -> &str {
    let name = path.rsplit_once('/').map_or(path, |(_, name)| name);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// Candidates for a query: every file, or those matching an index query.
enum Candidates {
    All,
    Some(Box<dyn IndexQuery>),
}

/// A compiled query and whether its candidates are exactly the matches.
struct Compiled {
    candidates: Candidates,
    exact: bool,
}

impl Compiled {
    fn all() -> Self {
        Self {
            candidates: Candidates::All,
            exact: false,
        }
    }

    fn exact(query: Box<dyn IndexQuery>) -> Self {
        Self {
            candidates: Candidates::Some(query),
            exact: true,
        }
    }
}

/// The search index of one vault.
pub struct SearchIndex {
    index: Index,
    reader: IndexReader,
    fields: Fields,
    tokenizer: TextAnalyzer,
}

impl std::fmt::Debug for SearchIndex {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SearchIndex")
            .finish_non_exhaustive()
    }
}

impl SearchIndex {
    /// Open the index stored in `folder` (created if missing, rebuilt empty if it is from
    /// another version), or an in-memory index when `folder` is `None`.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder cannot be created or the index cannot be opened.
    pub fn open(folder: Option<&Path>) -> Result<Self, SearchError> {
        let (schema, fields) = Fields::schema();
        let index = match folder {
            None => Index::create_in_ram(schema),
            Some(folder) => {
                std::fs::create_dir_all(folder)?;
                match Index::open_or_create(MmapDirectory::open(folder)?, schema.clone()) {
                    Ok(index) => index,
                    Err(_) => {
                        // Another format or schema: the index is a disposable cache.
                        std::fs::remove_dir_all(folder)?;
                        std::fs::create_dir_all(folder)?;
                        Index::open_or_create(MmapDirectory::open(folder)?, schema)?
                    }
                }
            }
        };
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        let tokenizer = index.tokenizer_for_field(fields.content)?;
        Ok(Self {
            index,
            reader,
            fields,
            tokenizer,
        })
    }

    /// A writer for adding and removing notes. Only one can exist at a time.
    ///
    /// # Errors
    ///
    /// Returns an error if another writer holds the index lock.
    pub fn writer(&self) -> Result<Indexer, SearchError> {
        Ok(Indexer {
            writer: self.index.writer(WRITER_HEAP_BYTES)?,
            fields: self.fields,
            tokenizer: self.tokenizer.clone(),
        })
    }

    /// Make the last commit visible to searches.
    ///
    /// # Errors
    ///
    /// Returns an error if the new segments cannot be opened.
    pub fn reload(&self) -> Result<(), SearchError> {
        Ok(self.reader.reload()?)
    }

    /// Every indexed path with its stamp, to find files changed since they were indexed.
    ///
    /// # Errors
    ///
    /// Returns an error if the index cannot be read.
    pub fn stamps(&self) -> Result<HashMap<String, u64>, SearchError> {
        let searcher = self.reader.searcher();
        let mut stamps = HashMap::with_capacity(usize::try_from(searcher.num_docs()).unwrap_or(0));
        for segment in searcher.segment_readers() {
            let Some(paths) = segment.fast_fields().str("path")? else {
                continue;
            };
            let stamp_column = segment.fast_fields().u64("stamp")?;
            let mut rows: Vec<(u64, u64)> = segment
                .doc_ids_alive()
                .filter_map(|doc| Some((paths.ords().first(doc)?, stamp_column.first(doc)?)))
                .collect();
            rows.sort_unstable();
            let ords: Vec<u64> = rows.iter().map(|(ord, _)| *ord).collect();
            let mut values = rows.iter().map(|(_, stamp)| *stamp);
            paths.dictionary().sorted_ords_to_term_cb(&ords, |bytes| {
                if let Some(stamp) = values.next() {
                    stamps.insert(String::from_utf8_lossy(bytes).into_owned(), stamp);
                }
            })?;
        }
        Ok(stamps)
    }

    /// Number of indexed files.
    pub fn len(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    /// True if nothing is indexed.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Find the files matching `query`.
    ///
    /// # Arguments
    ///
    /// * `query` - A parsed query
    /// * `texts` - Supplies note text when candidates must be checked
    ///
    /// # Returns
    ///
    /// Matching paths, sorted
    ///
    /// # Errors
    ///
    /// Returns an error if the index cannot be read.
    pub fn search(
        &self,
        query: &Query,
        texts: &dyn TextSource,
    ) -> Result<Vec<String>, SearchError> {
        let compiled = self.compile(query, false)?;
        let candidates = self.collect(&compiled.candidates)?;
        if compiled.exact {
            return Ok(candidates);
        }
        // Parts of a top-level AND that the index answered exactly need no re-check.
        let residual = match query {
            Query::And(parts) => {
                let mut rest = Vec::with_capacity(parts.len());
                for part in parts {
                    if !self.compile(part, false)?.exact {
                        rest.push(part.clone());
                    }
                }
                if rest.len() == 1 {
                    rest.pop().unwrap_or_else(|| query.clone())
                } else {
                    Query::And(rest)
                }
            }
            other => other.clone(),
        };
        let read_text = needs_text(&residual);
        Ok(candidates
            .into_par_iter()
            .filter(|path| {
                let text = if read_text { texts.text(path) } else { None };
                Subject::new(path, text.as_deref().unwrap_or("")).matches(&residual)
            })
            .collect())
    }

    /// Paths of every document `candidates` selects, sorted.
    fn collect(&self, candidates: &Candidates) -> Result<Vec<String>, SearchError> {
        let searcher = self.reader.searcher();
        let mut paths = match candidates {
            Candidates::All => searcher.search(&AllQuery, &PathCollector)?,
            Candidates::Some(query) => searcher.search(query.as_ref(), &PathCollector)?,
        };
        paths.sort_unstable();
        Ok(paths)
    }

    /// Lowercase index tokens of `text`, as the content field stores them.
    fn tokens(&self, text: &str) -> Vec<String> {
        let mut tokenizer = self.tokenizer.clone();
        let mut stream = tokenizer.token_stream(text);
        let mut tokens = Vec::new();
        while stream.advance() {
            tokens.push(stream.token().text.clone());
        }
        tokens
    }

    /// Candidates for a word or phrase in one text field.
    fn pattern_query(&self, field: IndexField, pattern: &Pattern) -> Result<Compiled, SearchError> {
        if pattern.kind() == PatternKind::Regex {
            return Ok(Compiled::all());
        }
        let tokens = self.tokens(pattern.text());
        let query: Box<dyn IndexQuery> = match tokens.as_slice() {
            [] => return Ok(Compiled::all()),
            [token] => Box::new(RegexQuery::from_pattern(
                &format!("{}.*", regex::escape(token)),
                field,
            )?),
            _ => Box::new(PhrasePrefixQuery::new(
                tokens
                    .iter()
                    .map(|token| Term::from_field_text(field, token))
                    .collect(),
            )),
        };
        // A single clean word is answered exactly: its token is the word itself.
        let exact =
            pattern.kind() == PatternKind::Word && tokens.len() == 1 && tokens[0] == pattern.text();
        Ok(Compiled {
            candidates: Candidates::Some(query),
            exact,
        })
    }

    /// Compile `query`; in `unit_mode` (inside `line:` and friends) only a superset of
    /// matches is needed, and negation cannot narrow it.
    fn compile(&self, query: &Query, unit_mode: bool) -> Result<Compiled, SearchError> {
        Ok(match query {
            Query::And(parts) => {
                let mut exact = true;
                let mut clauses: Vec<(Occur, Box<dyn IndexQuery>)> = Vec::new();
                for part in parts {
                    let compiled = self.compile(part, unit_mode)?;
                    exact &= compiled.exact;
                    if let Candidates::Some(query) = compiled.candidates {
                        clauses.push((Occur::Must, query));
                    }
                }
                Compiled {
                    candidates: if clauses.is_empty() {
                        Candidates::All
                    } else {
                        Candidates::Some(Box::new(BooleanQuery::new(clauses)))
                    },
                    exact,
                }
            }
            Query::Or(parts) => {
                let mut exact = true;
                let mut clauses: Vec<(Occur, Box<dyn IndexQuery>)> =
                    Vec::with_capacity(parts.len());
                for part in parts {
                    let compiled = self.compile(part, unit_mode)?;
                    exact &= compiled.exact;
                    match compiled.candidates {
                        // One branch could match anything, so the whole OR can.
                        Candidates::All => return Ok(Compiled::all()),
                        Candidates::Some(query) => clauses.push((Occur::Should, query)),
                    }
                }
                Compiled {
                    candidates: Candidates::Some(Box::new(BooleanQuery::new(clauses))),
                    exact,
                }
            }
            Query::Not(inner) => {
                if unit_mode {
                    return Ok(Compiled::all());
                }
                let inner = self.compile(inner, false)?;
                match (inner.exact, inner.candidates) {
                    (true, Candidates::Some(query)) => {
                        Compiled::exact(Box::new(BooleanQuery::new(vec![
                            (Occur::Must, Box::new(AllQuery)),
                            (Occur::MustNot, query),
                        ])))
                    }
                    _ => Compiled::all(),
                }
            }
            Query::Match { field, pattern } => match field {
                Field::File | Field::Path => Compiled::all(),
                Field::Content => self.pattern_query(self.fields.content, pattern)?,
                Field::Any => {
                    let content = self.pattern_query(self.fields.content, pattern)?;
                    let name = self.pattern_query(self.fields.name, pattern)?;
                    match (content.candidates, name.candidates) {
                        (Candidates::Some(content_query), Candidates::Some(name_query)) => {
                            Compiled {
                                candidates: Candidates::Some(Box::new(BooleanQuery::new(vec![
                                    (Occur::Should, content_query),
                                    (Occur::Should, name_query),
                                ]))),
                                exact: content.exact && name.exact,
                            }
                        }
                        _ => Compiled::all(),
                    }
                }
            },
            Query::Within { query, .. } => Compiled {
                exact: false,
                ..self.compile(query, true)?
            },
            Query::Tag(tag) => Compiled::exact(Box::new(TermQuery::new(
                Term::from_field_text(self.fields.tags, tag.name()),
                IndexRecordOption::Basic,
            ))),
            Query::Property { key, value } => self.property_query(key, value.as_deref())?,
        })
    }

    /// Candidates for `[key]` or `[key:value]`.
    fn property_query(&self, key: &str, value: Option<&Query>) -> Result<Compiled, SearchError> {
        let has_key = || -> Box<dyn IndexQuery> {
            Box::new(TermQuery::new(
                Term::from_field_text(self.fields.prop_keys, key),
                IndexRecordOption::Basic,
            ))
        };
        let Some(value) = value else {
            return Ok(Compiled::exact(has_key()));
        };
        // Value words are looked up as `key<sep>word` terms, the last as a prefix. A single
        // clean word is exact; longer values and other queries are checked afterwards.
        let Query::Match {
            field: Field::Any | Field::Content,
            pattern,
        } = value
        else {
            return Ok(Compiled {
                candidates: Candidates::Some(has_key()),
                exact: false,
            });
        };
        let tokens = self.tokens(pattern.text());
        let Some((last, rest)) = tokens
            .split_last()
            .filter(|_| pattern.kind() != PatternKind::Regex)
        else {
            return Ok(Compiled {
                candidates: Candidates::Some(has_key()),
                exact: false,
            });
        };
        let term = |token: &str| format!("{key}{PROPERTY_SEPARATOR}{token}");
        let mut clauses: Vec<(Occur, Box<dyn IndexQuery>)> = rest
            .iter()
            .map(|token| -> (Occur, Box<dyn IndexQuery>) {
                (
                    Occur::Must,
                    Box::new(TermQuery::new(
                        Term::from_field_text(self.fields.prop_terms, &term(token)),
                        IndexRecordOption::Basic,
                    )),
                )
            })
            .collect();
        clauses.push((
            Occur::Must,
            Box::new(RegexQuery::from_pattern(
                &format!("{}.*", regex::escape(&term(last))),
                self.fields.prop_terms,
            )?),
        ));
        Ok(Compiled {
            candidates: Candidates::Some(Box::new(BooleanQuery::new(clauses))),
            exact: pattern.kind() == PatternKind::Word
                && rest.is_empty()
                && *last == pattern.text(),
        })
    }
}

/// Collects the paths of matching documents from the `path` fast field.
struct PathCollector;

/// The matching documents of one segment, as path ordinals.
struct SegmentPaths {
    column: Option<StrColumn>,
    ords: Vec<u64>,
}

impl SegmentCollector for SegmentPaths {
    type Fruit = (Option<StrColumn>, Vec<u64>);

    fn collect(&mut self, doc: DocId, _score: Score) {
        if let Some(ord) = self
            .column
            .as_ref()
            .and_then(|column| column.ords().first(doc))
        {
            self.ords.push(ord);
        }
    }

    fn harvest(self) -> Self::Fruit {
        (self.column, self.ords)
    }
}

impl Collector for PathCollector {
    type Fruit = Vec<String>;
    type Child = SegmentPaths;

    fn for_segment(
        &self,
        _segment_ord: SegmentOrdinal,
        segment: &SegmentReader,
    ) -> tantivy::Result<SegmentPaths> {
        Ok(SegmentPaths {
            column: segment.fast_fields().str("path")?,
            ords: Vec::new(),
        })
    }

    fn requires_scoring(&self) -> bool {
        false
    }

    fn merge_fruits(
        &self,
        segments: Vec<(Option<StrColumn>, Vec<u64>)>,
    ) -> tantivy::Result<Vec<String>> {
        let mut paths = Vec::with_capacity(segments.iter().map(|(_, ords)| ords.len()).sum());
        for (column, mut ords) in segments {
            let Some(column) = column else {
                continue;
            };
            // Sorted ordinals are resolved in one pass over the term dictionary.
            ords.sort_unstable();
            column.dictionary().sorted_ords_to_term_cb(&ords, |bytes| {
                paths.push(String::from_utf8_lossy(bytes).into_owned());
            })?;
        }
        Ok(paths)
    }
}

/// Adds, replaces and removes notes in a [`SearchIndex`].
pub struct Indexer {
    writer: IndexWriter,
    fields: Fields,
    tokenizer: TextAnalyzer,
}

impl std::fmt::Debug for Indexer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Indexer").finish_non_exhaustive()
    }
}

impl Indexer {
    /// Index a file, replacing what was indexed for its path.
    ///
    /// # Errors
    ///
    /// Returns an error if the writer has failed.
    pub fn upsert(&mut self, note: NoteInput<'_>) -> Result<(), SearchError> {
        self.remove(note.path);
        let fields = self.fields;
        let mut document = TantivyDocument::default();
        document.add_text(fields.path, note.path);
        document.add_text(fields.name, stem(note.path));
        document.add_u64(fields.stamp, note.stamp);
        if !note.text.is_empty() {
            document.add_text(fields.content, note.text);
            let facts = NoteFacts::from_text(note.text);
            for tag in &facts.tags {
                document.add_text(fields.tags, tag);
            }
            for (key, value) in &facts.properties {
                document.add_text(fields.prop_keys, key);
                let mut stream = self.tokenizer.token_stream(value);
                while stream.advance() {
                    let term = format!("{key}{PROPERTY_SEPARATOR}{}", stream.token().text);
                    document.add_text(fields.prop_terms, &term);
                }
            }
        }
        self.writer.add_document(document)?;
        Ok(())
    }

    /// Remove a file from the index.
    pub fn remove(&mut self, path: &str) {
        self.writer
            .delete_term(Term::from_field_text(self.fields.path, path));
    }

    /// Remove everything.
    ///
    /// # Errors
    ///
    /// Returns an error if the writer has failed.
    pub fn clear(&mut self) -> Result<(), SearchError> {
        self.writer.delete_all_documents()?;
        Ok(())
    }

    /// Save the changes; call [`SearchIndex::reload`] afterwards to search them.
    ///
    /// # Errors
    ///
    /// Returns an error if the index cannot be written.
    pub fn commit(&mut self) -> Result<(), SearchError> {
        self.writer.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notes() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "Projects/Plan.md",
                "---\nstatus: in progress\ntags: [work/q4]\n---\n# Plan\nShip the alpha release.\n- [ ] write docs\n",
            ),
            (
                "Journal/2026-12-01.md",
                "Met Dana about the alpha. #idea\nQuick brown fox\n",
            ),
            (
                "Recipes/Bread.md",
                "---\nstatus: done\n---\nFlour, water, salt.\n",
            ),
            ("attachments/diagram.png", ""),
        ]
    }

    fn index() -> SearchIndex {
        let index = SearchIndex::open(None).expect("in-memory index");
        let mut writer = index.writer().expect("writer");
        for (stamp, (path, text)) in (0_u64..).zip(notes()) {
            writer
                .upsert(NoteInput { path, text, stamp })
                .expect("indexed");
        }
        writer.commit().expect("committed");
        index.reload().expect("reloaded");
        index
    }

    fn find(index: &SearchIndex, text: &str) -> Vec<String> {
        let notes = notes();
        let source = |path: &str| {
            notes
                .iter()
                .find(|(known, _)| *known == path)
                .map(|(_, text)| (*text).to_owned())
        };
        let query = Query::parse(text).expect("valid").expect("non-empty");
        index.search(&query, &source).expect("search runs")
    }

    #[test]
    fn exact_queries_use_the_index_alone() {
        // Arrange
        let index = index();

        // Assert
        assert_eq!(
            find(&index, "alpha"),
            ["Journal/2026-12-01.md", "Projects/Plan.md"]
        );
        assert_eq!(find(&index, "alpha -ship"), ["Journal/2026-12-01.md"]);
        assert_eq!(
            find(&index, "flour OR diagram"),
            ["Recipes/Bread.md", "attachments/diagram.png"]
        );
        assert_eq!(find(&index, "tag:#work"), ["Projects/Plan.md"]);
        assert_eq!(find(&index, "#idea"), ["Journal/2026-12-01.md"]);
        assert_eq!(find(&index, "[status]").len(), 2);
        assert_eq!(find(&index, "[status:done]"), ["Recipes/Bread.md"]);
        assert_eq!(find(&index, "rel"), ["Projects/Plan.md"]);
    }

    #[test]
    fn checked_queries_verify_candidates() {
        // Arrange
        let index = index();

        // Assert
        assert_eq!(find(&index, "\"quick brown\""), ["Journal/2026-12-01.md"]);
        assert!(find(&index, "\"brown quick\"").is_empty());
        assert_eq!(find(&index, "/w.ter/"), ["Recipes/Bread.md"]);
        assert_eq!(
            find(&index, "path:journal alpha"),
            ["Journal/2026-12-01.md"]
        );
        assert_eq!(find(&index, "file:png"), ["attachments/diagram.png"]);
        assert_eq!(find(&index, "line:(ship alpha)"), ["Projects/Plan.md"]);
        assert!(find(&index, "line:(ship docs)").is_empty());
        assert_eq!(find(&index, "task-todo:docs"), ["Projects/Plan.md"]);
        assert_eq!(
            find(&index, "[status:\"in progress\"]"),
            ["Projects/Plan.md"]
        );
    }

    #[test]
    fn upserts_replace_and_stamps_track_files() {
        // Arrange
        let index = index();
        let mut writer = index.writer().expect("writer");

        // Act
        writer
            .upsert(NoteInput {
                path: "Recipes/Bread.md",
                text: "Rye only",
                stamp: 99,
            })
            .expect("indexed");
        writer.remove("attachments/diagram.png");
        writer.commit().expect("committed");
        index.reload().expect("reloaded");

        // Assert
        assert!(find(&index, "flour").is_empty());
        let stamps = index.stamps().expect("stamps");
        assert_eq!(stamps.len(), 3);
        assert_eq!(stamps.get("Recipes/Bread.md"), Some(&99));
        assert_eq!(index.len(), 3);
    }

    #[test]
    fn on_disk_index_survives_reopening() {
        // Arrange
        let folder = tempfile::tempdir().expect("temporary folder");
        {
            let index = SearchIndex::open(Some(folder.path())).expect("index");
            let mut writer = index.writer().expect("writer");
            writer
                .upsert(NoteInput {
                    path: "A.md",
                    text: "kept",
                    stamp: 1,
                })
                .expect("indexed");
            writer.commit().expect("committed");
        }

        // Act
        let index = SearchIndex::open(Some(folder.path())).expect("reopened");

        // Assert
        assert_eq!(index.stamps().expect("stamps").get("A.md"), Some(&1));
    }
}

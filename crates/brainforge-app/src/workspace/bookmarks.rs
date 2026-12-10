//! Bookmarks, stored in Obsidian's `.obsidian/bookmarks.json` so they carry over.
//!
//! Items are kept as raw JSON values: kinds BrainForge does not know (and fields it
//! does not use) are saved back unchanged.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use brainforge_core::{Vault, VaultFs, VaultPath};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::util::write_vault_file;

/// Where Obsidian keeps bookmarks, relative to the vault.
const BOOKMARKS_FILE: &str = ".obsidian/bookmarks.json";

/// One bookmark, read from its JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bookmark<'a> {
    /// A file, or a heading in it when `subpath` is `#Heading`.
    File {
        /// Vault path.
        path: &'a str,
        /// `#Heading` or `#^block`.
        subpath: Option<&'a str>,
    },
    /// A folder.
    Folder(&'a str),
    /// A saved search query.
    Search(&'a str),
    /// A named group of bookmarks.
    Group(&'a [Value]),
    /// A kind BrainForge does not know (kept as is).
    Other,
}

impl<'a> Bookmark<'a> {
    /// Interpret one bookmark's JSON.
    pub fn of(item: &'a Value) -> Self {
        let text = |key| item.get(key).and_then(Value::as_str);
        match text("type") {
            Some("file") => text("path").map_or(Self::Other, |path| Self::File {
                path,
                subpath: text("subpath"),
            }),
            Some("folder") => text("path").map_or(Self::Other, Self::Folder),
            Some("search") => text("query").map_or(Self::Other, Self::Search),
            Some("group") => item
                .get("items")
                .and_then(Value::as_array)
                .map_or(Self::Other, |items| Self::Group(items)),
            _ => Self::Other,
        }
    }
}

/// The label for a bookmark: its title, or a name derived from what it points at.
pub fn bookmark_title(item: &Value) -> String {
    if let Some(title) = item.get("title").and_then(Value::as_str) {
        return title.to_owned();
    }
    match Bookmark::of(item) {
        Bookmark::File { path, subpath } => {
            let name = path.rsplit('/').next().unwrap_or(path);
            let name = name.strip_suffix(".md").unwrap_or(name);
            match subpath {
                Some(subpath) => format!("{name} > {}", subpath.trim_start_matches(['#', '^'])),
                None => name.to_owned(),
            }
        }
        Bookmark::Folder(path) => path.to_owned(),
        Bookmark::Search(query) => query.to_owned(),
        Bookmark::Group(_) => "Group".to_owned(),
        Bookmark::Other => "Unsupported bookmark".to_owned(),
    }
}

/// The file's JSON: `items` plus any other top-level fields, kept as read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct BookmarksFile {
    #[serde(default)]
    items: Vec<Value>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

/// A vault's bookmarks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bookmarks {
    file: BookmarksFile,
}

impl Bookmarks {
    /// Read the vault's bookmarks; none if the file does not exist.
    ///
    /// # Errors
    ///
    /// Returns an error if the file exists but cannot be read or parsed.
    pub fn load(vault: &Vault) -> Result<Self> {
        let path = bookmarks_path();
        let Some(_) = vault.fs().stat(&path).context("cannot inspect bookmarks")? else {
            return Ok(Self::default());
        };
        let bytes = vault.fs().read(&path).context("cannot read bookmarks")?;
        let file = serde_json::from_slice(&bytes).context("invalid bookmarks file")?;
        Ok(Self { file })
    }

    /// Write the bookmarks back atomically.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be written.
    pub fn save(&self, vault: &Vault) -> Result<()> {
        let json = serde_json::to_vec_pretty(&self.file).context("cannot encode bookmarks")?;
        write_vault_file(vault, &bookmarks_path(), &json).context("cannot save bookmarks")
    }

    /// Top-level items.
    pub fn items(&self) -> &[Value] {
        &self.file.items
    }

    /// True if `path` (with `subpath`) is bookmarked at the top level.
    pub fn contains(&self, path: &VaultPath, subpath: Option<&str>) -> bool {
        self.position(path, subpath).is_some()
    }

    fn position(&self, path: &VaultPath, subpath: Option<&str>) -> Option<usize> {
        self.file.items.iter().position(|item| {
            Bookmark::of(item)
                == Bookmark::File {
                    path: path.as_str(),
                    subpath,
                }
        })
    }

    /// Bookmark a file or heading, or remove the bookmark if it exists.
    ///
    /// # Returns
    ///
    /// True if the bookmark now exists
    pub fn toggle_file(&mut self, path: &VaultPath, subpath: Option<&str>) -> bool {
        if let Some(index) = self.position(path, subpath) {
            self.file.items.remove(index);
            return false;
        }
        let mut item = json!({ "type": "file", "ctime": now_millis(), "path": path.as_str() });
        if let Some(subpath) = subpath {
            item["subpath"] = json!(subpath);
        }
        self.file.items.push(item);
        true
    }

    /// Bookmark a folder or search (no-op if it already exists).
    pub fn add(&mut self, bookmark: Bookmark<'_>) {
        let item = match bookmark {
            Bookmark::Folder(path) => {
                json!({ "type": "folder", "ctime": now_millis(), "path": path })
            }
            Bookmark::Search(query) => {
                json!({ "type": "search", "ctime": now_millis(), "query": query })
            }
            Bookmark::File { .. } | Bookmark::Group(_) | Bookmark::Other => return,
        };
        if !self
            .file
            .items
            .iter()
            .any(|existing| Bookmark::of(existing) == bookmark)
        {
            self.file.items.push(item);
        }
    }

    /// Remove the item at `location` (indices from the top level into groups).
    pub fn remove(&mut self, location: &[usize]) {
        let Some((&last, parents)) = location.split_last() else {
            return;
        };
        let mut items = &mut self.file.items;
        for &index in parents {
            let Some(children) = items
                .get_mut(index)
                .and_then(|item| item.get_mut("items"))
                .and_then(Value::as_array_mut)
            else {
                return;
            };
            items = children;
        }
        if last < items.len() {
            items.remove(last);
        }
    }

    /// Point bookmarks at `to` after `from` (a file or folder) moved.
    ///
    /// # Returns
    ///
    /// True if any bookmark changed
    pub fn rebase(&mut self, from: &VaultPath, to: &VaultPath) -> bool {
        let mut changed = false;
        visit_mut(&mut self.file.items, &mut |item| {
            let moved = item
                .get("path")
                .and_then(Value::as_str)
                .and_then(|path| VaultPath::new(path).ok())
                .and_then(|path| path.rebase(from, to));
            if let Some(moved) = moved {
                item["path"] = json!(moved.as_str());
                changed = true;
            }
        });
        changed
    }

    /// Drop bookmarks of `deleted` (a file or folder) and anything inside it.
    ///
    /// # Returns
    ///
    /// True if any bookmark was removed
    pub fn remove_path(&mut self, deleted: &VaultPath) -> bool {
        fn prune(items: &mut Vec<Value>, deleted: &VaultPath) -> bool {
            let before = items.len();
            items.retain(|item| {
                !item
                    .get("path")
                    .and_then(Value::as_str)
                    .and_then(|path| VaultPath::new(path).ok())
                    .is_some_and(|path| path.starts_with(deleted))
            });
            let mut changed = items.len() != before;
            for item in items.iter_mut() {
                if let Some(children) = item.get_mut("items").and_then(Value::as_array_mut) {
                    changed |= prune(children, deleted);
                }
            }
            changed
        }
        prune(&mut self.file.items, deleted)
    }
}

fn bookmarks_path() -> VaultPath {
    VaultPath::new(BOOKMARKS_FILE).expect("the bookmarks path is a valid vault path")
}

/// Visit every item, including those inside groups.
fn visit_mut(items: &mut [Value], visit: &mut dyn FnMut(&mut Value)) {
    for item in items {
        visit(item);
        if let Some(children) = item.get_mut("items").and_then(Value::as_array_mut) {
            visit_mut(children, visit);
        }
    }
}

/// Milliseconds since 1970, Obsidian's `ctime` format.
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const OBSIDIAN_JSON: &str = r##"{
  "items": [
    {"type": "file", "ctime": 1, "path": "Notes/A.md"},
    {"type": "file", "ctime": 2, "path": "B.md", "subpath": "#Intro", "title": "Intro"},
    {"type": "group", "ctime": 3, "title": "Work", "items": [
      {"type": "folder", "ctime": 4, "path": "Notes"},
      {"type": "search", "ctime": 5, "query": "tag:#x"}
    ]},
    {"type": "graph", "ctime": 6, "options": {"depth": 2}}
  ],
  "version": 1
}"##;

    fn vault() -> (tempfile::TempDir, Vault) {
        let folder = tempfile::tempdir().unwrap();
        fs::create_dir_all(folder.path().join(".obsidian")).unwrap();
        fs::write(folder.path().join(BOOKMARKS_FILE), OBSIDIAN_JSON).unwrap();
        let vault = Vault::open(folder.path(), None).unwrap();
        (folder, vault)
    }

    fn path(text: &str) -> VaultPath {
        VaultPath::new(text).unwrap()
    }

    #[test]
    fn reads_obsidian_bookmarks_and_keeps_unknown_fields() {
        let (folder, vault) = vault();

        let bookmarks = Bookmarks::load(&vault).unwrap();
        bookmarks.save(&vault).unwrap();

        let titles: Vec<String> = bookmarks.items().iter().map(bookmark_title).collect();
        assert_eq!(titles, ["A", "Intro", "Work", "Unsupported bookmark"]);
        let Bookmark::Group(children) = Bookmark::of(&bookmarks.items()[2]) else {
            panic!()
        };
        assert_eq!(Bookmark::of(&children[1]), Bookmark::Search("tag:#x"));
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(folder.path().join(BOOKMARKS_FILE)).unwrap())
                .unwrap();
        let original: Value = serde_json::from_str(OBSIDIAN_JSON).unwrap();
        assert_eq!(saved, original);
    }

    #[test]
    fn toggles_files_and_headings_and_follows_moves() {
        let (_folder, vault) = vault();
        let mut bookmarks = Bookmarks::load(&vault).unwrap();

        assert!(bookmarks.toggle_file(&path("C.md"), Some("#Top")));
        assert!(bookmarks.contains(&path("C.md"), Some("#Top")));
        assert!(!bookmarks.toggle_file(&path("Notes/A.md"), None));
        assert!(bookmarks.rebase(&path("Notes"), &path("Archive")));
        let Bookmark::Group(children) = Bookmark::of(&bookmarks.items()[1]) else {
            panic!()
        };
        assert_eq!(Bookmark::of(&children[0]), Bookmark::Folder("Archive"));

        assert!(bookmarks.remove_path(&path("Archive")));
        bookmarks.remove(&[1, 0]);
        bookmarks.add(Bookmark::Search("q"));
        bookmarks.add(Bookmark::Search("q"));
        let kinds: Vec<_> = bookmarks.items().iter().map(Bookmark::of).collect();
        assert_eq!(kinds.len(), 5);
        assert_eq!(kinds[4], Bookmark::Search("q"));
        assert_eq!(bookmark_title(&bookmarks.items()[3]), "C > Top");
    }

    #[test]
    fn missing_file_means_no_bookmarks() {
        let folder = tempfile::tempdir().unwrap();
        let vault = Vault::open(folder.path(), None).unwrap();

        assert!(Bookmarks::load(&vault).unwrap().items().is_empty());
    }
}

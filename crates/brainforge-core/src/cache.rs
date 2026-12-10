//! Persistent metadata cache, so reopening a vault only re-parses changed notes.
//!
//! The cache is a single `postcard` file written outside the vault (the app chooses
//! where). It is disposable: a missing, corrupt or outdated cache just means notes are
//! parsed again.

use std::fs;
use std::io::{self, BufWriter, Write as _};
use std::path::Path;

use brainforge_markdown::NoteMetadata;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use crate::error::{VaultError, VaultResult};
use crate::fs::FileStamp;
use crate::index::VaultIndex;
use crate::path::VaultPath;

/// Bump when the encoded layout of [`NoteMetadata`] or the cache changes.
const CACHE_FORMAT: u32 = 1;

/// Note metadata from a previous session, keyed by path and checked by stamp.
#[derive(Debug, Default)]
pub struct MetadataCache {
    entries: FxHashMap<VaultPath, (FileStamp, NoteMetadata)>,
}

#[derive(Deserialize)]
struct CacheFile {
    /// Already checked before decoding; present so the layout matches [`CacheFileRef`].
    _format: u32,
    entries: Vec<(VaultPath, FileStamp, NoteMetadata)>,
}

/// Borrowing twin of [`CacheFile`]; `postcard` encodes both identically, so saving
/// does not clone the metadata.
#[derive(Serialize)]
struct CacheFileRef<'a> {
    format: u32,
    entries: Vec<(&'a VaultPath, FileStamp, &'a NoteMetadata)>,
}

impl MetadataCache {
    /// Load a cache file. A missing file or one from another format version gives an
    /// empty cache.
    ///
    /// # Arguments
    ///
    /// * `path` - Cache file location
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::Io`] if the file exists but cannot be read, or
    /// [`VaultError::Cache`] if it cannot be decoded.
    pub fn load(path: &Path) -> VaultResult<Self> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(VaultError::io(path.display(), error)),
        };
        // The format number is the first field, so a newer layout is detected before
        // the rest is decoded.
        let (format, _) = postcard::take_from_bytes::<u32>(&bytes)?;
        if format != CACHE_FORMAT {
            return Ok(Self::default());
        }
        let file: CacheFile = postcard::from_bytes(&bytes)?;
        Ok(Self {
            entries: file
                .entries
                .into_iter()
                .map(|(path, stamp, metadata)| (path, (stamp, metadata)))
                .collect(),
        })
    }

    /// Write every note's metadata in `index` to a cache file, atomically.
    ///
    /// # Arguments
    ///
    /// * `index` - Index to save
    /// * `path` - Cache file location; parent folders are created
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::Io`] if the file cannot be written.
    pub fn save(index: &VaultIndex, path: &Path) -> VaultResult<()> {
        let io_error = |error| VaultError::io(path.display(), error);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
        }
        let file = CacheFileRef {
            format: CACHE_FORMAT,
            entries: index.notes().collect(),
        };
        let temporary = path.with_extension("tmp");
        let mut writer = BufWriter::new(fs::File::create(&temporary).map_err(io_error)?);
        postcard::to_io(&file, &mut writer)?;
        writer.flush().map_err(io_error)?;
        drop(writer);
        fs::rename(&temporary, path).map_err(io_error)
    }

    /// Number of cached notes.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True if nothing is cached.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Take a note's cached metadata if its stamp still matches.
    pub(crate) fn take(&mut self, path: &VaultPath, stamp: FileStamp) -> Option<NoteMetadata> {
        match self.entries.remove(path) {
            Some((cached_stamp, metadata)) if cached_stamp == stamp => Some(metadata),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::IndexedFile;
    use brainforge_markdown::extract_metadata;

    fn index() -> VaultIndex {
        VaultIndex::build(vec![
            IndexedFile {
                path: VaultPath::new("a.md").unwrap(),
                stamp: FileStamp::new(5, 9),
                metadata: Some(extract_metadata("[[b]] #tag")),
            },
            IndexedFile {
                path: VaultPath::new("b.png").unwrap(),
                stamp: FileStamp::new(1, 1),
                metadata: None,
            },
        ])
    }

    #[test]
    fn save_then_load_returns_matching_metadata() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("nested").join("cache.bin");
        MetadataCache::save(&index(), &file).unwrap();

        let mut cache = MetadataCache::load(&file).unwrap();
        let path = VaultPath::new("a.md").unwrap();

        assert_eq!(cache.len(), 1);
        assert_eq!(
            cache.take(&path, FileStamp::new(5, 9)),
            Some(extract_metadata("[[b]] #tag"))
        );
    }

    #[test]
    fn stale_stamp_is_a_miss() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("cache.bin");
        MetadataCache::save(&index(), &file).unwrap();

        let mut cache = MetadataCache::load(&file).unwrap();

        assert_eq!(
            cache.take(&VaultPath::new("a.md").unwrap(), FileStamp::new(6, 9)),
            None
        );
    }

    #[test]
    fn missing_or_other_format_is_empty() {
        let folder = tempfile::tempdir().unwrap();
        let other_format = folder.path().join("old.bin");
        fs::write(
            &other_format,
            postcard::to_stdvec(&(CACHE_FORMAT + 1, 0u8)).unwrap(),
        )
        .unwrap();

        assert!(
            MetadataCache::load(&folder.path().join("none.bin"))
                .unwrap()
                .is_empty()
        );
        assert!(MetadataCache::load(&other_format).unwrap().is_empty());
    }

    #[test]
    fn corrupt_cache_is_an_error() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("bad.bin");
        fs::write(&file, [CACHE_FORMAT as u8, 0xff, 0xff, 0xff]).unwrap();

        assert!(matches!(
            MetadataCache::load(&file),
            Err(VaultError::Cache(_))
        ));
    }
}

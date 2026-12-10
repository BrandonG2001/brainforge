//! Vault, note model, link graph and metadata cache for BrainForge.
//!
//! This crate has no GUI dependency so it can be tested and benchmarked on its own.
//!
//! - [`Vault`] opens a folder, indexes it in parallel and performs file operations
//!   (create, atomic write, rename with link updates, delete to trash).
//! - [`VaultIndex`] resolves links the way Obsidian does and tracks backlinks and
//!   unresolved links, updating incrementally.
//! - [`MetadataCache`] persists parsed metadata so reopening only re-parses changed notes.
//! - [`VaultWatcher`] reports changes made outside BrainForge.
//!
//! # Examples
//!
//! ```no_run
//! use std::path::Path;
//! use brainforge_core::{MetadataCache, Vault, VaultPath};
//!
//! let cache_file = Path::new("cache.bin");
//! let cache = MetadataCache::load(cache_file).unwrap_or_default();
//! let mut vault = Vault::open(Path::new("MyVault"), Some(cache))?;
//! let plan = VaultPath::new("Projects/Plan.md")?;
//! vault.rename(&plan, &VaultPath::new("Archive/Plan.md")?)?;
//! vault.save_cache(cache_file)?;
//! # Ok::<(), brainforge_core::VaultError>(())
//! ```

mod cache;
mod error;
mod fs;
mod index;
mod links;
mod path;
mod settings;
mod vault;
mod watch;

pub use brainforge_markdown::{LinkKind, LinkRef, NoteMetadata, Subpath, Tag};
pub use cache::MetadataCache;
pub use error::{VaultError, VaultResult};
pub use fs::{FileEntry, FileStamp, OsFs, PathKind, VaultFs};
pub use index::{FileId, IndexedFile, VaultIndex};
pub use path::VaultPath;
pub use settings::{AttachmentFolder, LinkFormat, VaultSettings};
pub use vault::{RenameReport, Vault};
pub use watch::{VaultChanges, VaultWatcher};

//! Error type for vault operations.

use std::io;
use std::path::PathBuf;

use thiserror::Error;

use crate::path::VaultPath;

/// Errors from opening, indexing and changing a vault.
#[derive(Debug, Error)]
pub enum VaultError {
    /// A string is not a valid vault-relative path.
    #[error("invalid vault path {path:?}: {reason}")]
    InvalidPath {
        /// The rejected path.
        path: String,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// The vault root is missing or is not a folder.
    #[error("{} is not a folder", .0.display())]
    NotAFolder(PathBuf),
    /// The destination of a create or rename already exists.
    #[error("{0} already exists")]
    AlreadyExists(VaultPath),
    /// The file or folder does not exist.
    #[error("{0} not found")]
    NotFound(VaultPath),
    /// A file-system operation failed.
    #[error("I/O error on {path}")]
    Io {
        /// Path the operation was on.
        path: String,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// A settings file exists but could not be parsed.
    #[error("invalid settings file {path}: {message}")]
    Settings {
        /// Vault-relative settings file.
        path: VaultPath,
        /// Parser message.
        message: String,
    },
    /// The metadata cache could not be encoded or decoded.
    #[error("metadata cache is unreadable")]
    Cache(#[from] postcard::Error),
}

impl VaultError {
    /// Wrap an I/O error with the path it happened on.
    pub(crate) fn io(path: impl ToString, source: io::Error) -> Self {
        Self::Io {
            path: path.to_string(),
            source,
        }
    }
}

/// Result alias for vault operations.
pub type VaultResult<T> = Result<T, VaultError>;

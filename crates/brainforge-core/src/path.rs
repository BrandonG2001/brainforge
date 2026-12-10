//! Vault-relative paths.

use std::fmt;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{VaultError, VaultResult};

/// A normalized path inside a vault, with `/` separators and no leading `/`,
/// e.g. `Projects/Plan.md`. It cannot be empty or escape the vault (`..`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct VaultPath(String);

impl VaultPath {
    /// Parse and normalize a vault-relative path; `\` is accepted as a separator.
    ///
    /// # Arguments
    ///
    /// * `path` - Path relative to the vault root
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::InvalidPath`] if the path is empty, absolute, contains
    /// `.` or `..` segments, or has empty segments.
    ///
    /// # Examples
    ///
    /// ```
    /// use brainforge_core::VaultPath;
    ///
    /// let path = VaultPath::new(r"Projects\Plan.md")?;
    /// assert_eq!(path.as_str(), "Projects/Plan.md");
    /// assert_eq!(path.stem(), "Plan");
    /// # Ok::<(), brainforge_core::VaultError>(())
    /// ```
    pub fn new(path: &str) -> VaultResult<Self> {
        let invalid = |reason| VaultError::InvalidPath {
            path: path.to_owned(),
            reason,
        };
        if path.is_empty() {
            return Err(invalid("empty"));
        }
        let normalized = path.replace('\\', "/");
        if normalized.starts_with('/') || Path::new(path).has_root() {
            return Err(invalid("absolute"));
        }
        for segment in normalized.split('/') {
            match segment {
                "" => return Err(invalid("empty segment")),
                "." | ".." => return Err(invalid("relative segment")),
                _ => {}
            }
        }
        Ok(Self(normalized))
    }

    /// Convert an OS path relative to the vault root.
    ///
    /// # Arguments
    ///
    /// * `relative` - Path relative to the vault root
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::InvalidPath`] if it is not a plain relative path or is not UTF-8.
    pub fn from_relative(relative: &Path) -> VaultResult<Self> {
        let invalid = |reason| VaultError::InvalidPath {
            path: relative.display().to_string(),
            reason,
        };
        let mut joined = String::with_capacity(relative.as_os_str().len());
        for component in relative.components() {
            let Component::Normal(segment) = component else {
                return Err(invalid("not a plain relative path"));
            };
            if !joined.is_empty() {
                joined.push('/');
            }
            joined.push_str(segment.to_str().ok_or_else(|| invalid("not UTF-8"))?);
        }
        Self::new(&joined)
    }

    /// The path as a `/`-separated string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Last segment, e.g. `Plan.md`.
    pub fn file_name(&self) -> &str {
        self.0.rsplit_once('/').map_or(&self.0, |(_, name)| name)
    }

    /// Folder part, e.g. `Projects`; empty for files at the vault root.
    pub fn parent(&self) -> &str {
        self.0.rsplit_once('/').map_or("", |(parent, _)| parent)
    }

    /// File name without its extension, e.g. `Plan`.
    pub fn stem(&self) -> &str {
        let name = self.file_name();
        match name.rfind('.') {
            Some(dot) if dot > 0 => &name[..dot],
            _ => name,
        }
    }

    /// Extension without the dot, e.g. `md`.
    pub fn extension(&self) -> Option<&str> {
        let name = self.file_name();
        name.rfind('.')
            .filter(|&dot| dot > 0)
            .map(|dot| &name[dot + 1..])
    }

    /// True for Markdown notes (`.md`, any case).
    pub fn is_markdown(&self) -> bool {
        self.extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
    }

    /// True if `self` is `folder` or inside it.
    ///
    /// # Arguments
    ///
    /// * `folder` - Candidate ancestor folder
    pub fn starts_with(&self, folder: &VaultPath) -> bool {
        self.0
            .strip_prefix(folder.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }

    /// Replace the leading `from` folder with `to` (for folder moves).
    ///
    /// # Arguments
    ///
    /// * `from` - Folder `self` is inside
    /// * `to` - Folder to move it under
    ///
    /// # Returns
    ///
    /// `None` if `self` is not inside `from`.
    pub fn rebase(&self, from: &VaultPath, to: &VaultPath) -> Option<Self> {
        self.starts_with(from)
            .then(|| Self(format!("{}{}", to.as_str(), &self.0[from.0.len()..])))
    }

    /// Append a child segment or relative path.
    ///
    /// # Arguments
    ///
    /// * `child` - Path below `self`
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::InvalidPath`] if `child` is not a valid relative path.
    pub fn join(&self, child: &str) -> VaultResult<Self> {
        Self::new(&format!("{}/{child}", self.0))
    }

    /// A path in `folder` (empty string for the vault root).
    ///
    /// # Arguments
    ///
    /// * `folder` - Folder path, or `""` for the root
    /// * `file_name` - Name of the file
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::InvalidPath`] if the result is not a valid path.
    pub fn in_folder(folder: &str, file_name: &str) -> VaultResult<Self> {
        if folder.is_empty() {
            Self::new(file_name)
        } else {
            Self::new(&format!("{folder}/{file_name}"))
        }
    }

    /// Absolute OS path under `root`.
    ///
    /// # Arguments
    ///
    /// * `root` - Vault root folder
    pub fn to_fs_path(&self, root: &Path) -> PathBuf {
        // `extend` with `/`-split segments produces native separators on every platform.
        let mut path = root.to_path_buf();
        path.extend(self.0.split('/'));
        path
    }
}

impl fmt::Display for VaultPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_normalizes_backslashes() {
        assert_eq!(VaultPath::new(r"a\b\c.md").unwrap().as_str(), "a/b/c.md");
    }

    #[test]
    fn new_rejects_unsafe_paths() {
        for bad in ["", "/a.md", "a//b", "a/../b", "./a", "a/"] {
            assert!(VaultPath::new(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn parts_of_a_path() {
        let path = VaultPath::new("Folder/Sub/My.Note.md").unwrap();

        assert_eq!(path.file_name(), "My.Note.md");
        assert_eq!(path.parent(), "Folder/Sub");
        assert_eq!(path.stem(), "My.Note");
        assert_eq!(path.extension(), Some("md"));
        assert!(path.is_markdown());
    }

    #[test]
    fn dotfile_has_no_extension() {
        let path = VaultPath::new(".hidden").unwrap();

        assert_eq!(path.stem(), ".hidden");
        assert_eq!(path.extension(), None);
        assert_eq!(path.parent(), "");
    }

    #[test]
    fn starts_with_respects_segment_boundaries() {
        let folder = VaultPath::new("Pro").unwrap();

        assert!(VaultPath::new("Pro/a.md").unwrap().starts_with(&folder));
        assert!(
            !VaultPath::new("Projects/a.md")
                .unwrap()
                .starts_with(&folder)
        );
    }

    #[test]
    fn rebase_moves_into_new_folder() {
        let from = VaultPath::new("Old").unwrap();
        let to = VaultPath::new("New/Place").unwrap();

        let moved = VaultPath::new("Old/x/a.md").unwrap().rebase(&from, &to);

        assert_eq!(moved.unwrap().as_str(), "New/Place/x/a.md");
    }

    #[test]
    fn from_relative_round_trips_os_paths() {
        let os_path = VaultPath::new("a/b.md").unwrap().to_fs_path(Path::new(""));

        assert_eq!(
            VaultPath::from_relative(&os_path).unwrap().as_str(),
            "a/b.md"
        );
    }
}

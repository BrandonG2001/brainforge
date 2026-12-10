//! Per-vault settings.
//!
//! Loaded in layers: built-in defaults, then Obsidian's `.obsidian/app.json` (so an
//! existing vault keeps its behavior), then BrainForge's `.brainforge/settings.toml`.
//! Only `.brainforge/settings.toml` is ever written.

use std::io;

use serde::{Deserialize, Serialize};

use crate::error::{VaultError, VaultResult};
use crate::fs::VaultFs;
use crate::path::VaultPath;

/// Obsidian's app settings file.
const OBSIDIAN_APP_JSON: &str = ".obsidian/app.json";
/// BrainForge's settings file.
const BRAINFORGE_SETTINGS: &str = ".brainforge/settings.toml";

/// Where new attachments (pasted images, dropped files) are saved.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AttachmentFolder {
    /// The vault root (Obsidian: `/`).
    #[default]
    VaultRoot,
    /// The same folder as the note (Obsidian: `./`).
    SameAsNote,
    /// A subfolder of the note's folder (Obsidian: `./name`).
    SubfolderOfNote(String),
    /// A fixed folder in the vault (Obsidian: `name`).
    Folder(VaultPath),
}

impl AttachmentFolder {
    /// Parse Obsidian's `attachmentFolderPath` syntax; invalid values fall back to the root.
    fn parse(value: &str) -> Self {
        match value.trim().trim_end_matches('/') {
            "" => Self::VaultRoot,
            "." => Self::SameAsNote,
            other => match other.strip_prefix("./") {
                Some(sub) if !sub.is_empty() => Self::SubfolderOfNote(sub.to_owned()),
                _ => VaultPath::new(other).map_or(Self::VaultRoot, Self::Folder),
            },
        }
    }

    /// Obsidian's `attachmentFolderPath` syntax for this value.
    fn to_setting(&self) -> String {
        match self {
            Self::VaultRoot => "/".to_owned(),
            Self::SameAsNote => "./".to_owned(),
            Self::SubfolderOfNote(sub) => format!("./{sub}"),
            Self::Folder(folder) => folder.to_string(),
        }
    }

    /// Folder a new attachment for `note` goes in (`""` = vault root).
    ///
    /// # Arguments
    ///
    /// * `note` - Note the attachment is added to
    pub fn folder_for(&self, note: &VaultPath) -> String {
        match self {
            Self::VaultRoot => String::new(),
            Self::SameAsNote => note.parent().to_owned(),
            Self::SubfolderOfNote(sub) if note.parent().is_empty() => sub.clone(),
            Self::SubfolderOfNote(sub) => format!("{}/{sub}", note.parent()),
            Self::Folder(folder) => folder.to_string(),
        }
    }
}

/// How links are written when BrainForge creates or updates them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkFormat {
    /// The file name alone when it is unique in the vault, else the full path.
    #[default]
    Shortest,
    /// Path relative to the linking note.
    Relative,
    /// Full path from the vault root.
    Absolute,
}

/// Settings of one vault.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VaultSettings {
    attachment_folder: AttachmentFolder,
    link_format: LinkFormat,
    use_markdown_links: bool,
    excluded_folders: Vec<VaultPath>,
}

/// Fields BrainForge reads from `.obsidian/app.json`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ObsidianAppJson {
    attachment_folder_path: Option<String>,
    new_link_format: Option<LinkFormat>,
    use_markdown_links: Option<bool>,
}

/// On-disk form of `.brainforge/settings.toml`; every field is optional when reading.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct SettingsFile {
    attachment_folder: Option<String>,
    link_format: Option<LinkFormat>,
    use_markdown_links: Option<bool>,
    excluded_folders: Option<Vec<String>>,
}

impl VaultSettings {
    /// Load settings from the vault, layering Obsidian's and BrainForge's files over defaults.
    ///
    /// # Arguments
    ///
    /// * `fs` - The vault's file system
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::Settings`] if a settings file exists but cannot be parsed,
    /// or [`VaultError::Io`] if it cannot be read.
    pub fn load(fs: &impl VaultFs) -> VaultResult<Self> {
        let mut settings = Self::default();
        if let Some(text) = read_optional(fs, OBSIDIAN_APP_JSON)? {
            let app: ObsidianAppJson = serde_json::from_str(&text)
                .map_err(|error| settings_error(OBSIDIAN_APP_JSON, error))?;
            settings.apply(
                app.attachment_folder_path,
                app.new_link_format,
                app.use_markdown_links,
                None,
            );
        }
        if let Some(text) = read_optional(fs, BRAINFORGE_SETTINGS)? {
            let file: SettingsFile = toml::from_str(&text)
                .map_err(|error| settings_error(BRAINFORGE_SETTINGS, error))?;
            settings.apply(
                file.attachment_folder,
                file.link_format,
                file.use_markdown_links,
                file.excluded_folders,
            );
        }
        Ok(settings)
    }

    /// Write all settings to `.brainforge/settings.toml`.
    ///
    /// # Arguments
    ///
    /// * `fs` - The vault's file system
    ///
    /// # Errors
    ///
    /// Returns [`VaultError::Io`] if the file cannot be written.
    pub fn save(&self, fs: &impl VaultFs) -> VaultResult<()> {
        let file = SettingsFile {
            attachment_folder: Some(self.attachment_folder.to_setting()),
            link_format: Some(self.link_format),
            use_markdown_links: Some(self.use_markdown_links),
            excluded_folders: Some(
                self.excluded_folders
                    .iter()
                    .map(VaultPath::to_string)
                    .collect(),
            ),
        };
        let text = toml::to_string(&file).expect("settings always serialize to TOML");
        let path = settings_path(BRAINFORGE_SETTINGS);
        let result = match fs.stat(&path) {
            Ok(Some(_)) => fs.write_atomic(&path, text.as_bytes()),
            Ok(None) => fs.create_new(&path, text.as_bytes()),
            Err(error) => Err(error),
        };
        result.map_err(|error| VaultError::io(&path, error))
    }

    fn apply(
        &mut self,
        attachment_folder: Option<String>,
        link_format: Option<LinkFormat>,
        use_markdown_links: Option<bool>,
        excluded_folders: Option<Vec<String>>,
    ) {
        if let Some(folder) = attachment_folder {
            self.attachment_folder = AttachmentFolder::parse(&folder);
        }
        if let Some(format) = link_format {
            self.link_format = format;
        }
        if let Some(markdown) = use_markdown_links {
            self.use_markdown_links = markdown;
        }
        if let Some(folders) = excluded_folders {
            self.excluded_folders = folders
                .iter()
                .filter_map(|folder| VaultPath::new(folder.trim_matches('/')).ok())
                .collect();
        }
    }

    /// Where new attachments are saved.
    pub fn attachment_folder(&self) -> &AttachmentFolder {
        &self.attachment_folder
    }

    /// Set where new attachments are saved.
    ///
    /// # Arguments
    ///
    /// * `folder` - New attachment location
    pub fn set_attachment_folder(&mut self, folder: AttachmentFolder) {
        self.attachment_folder = folder;
    }

    /// How new and updated links are written.
    pub fn link_format(&self) -> LinkFormat {
        self.link_format
    }

    /// Set how new and updated links are written.
    ///
    /// # Arguments
    ///
    /// * `format` - New link format
    pub fn set_link_format(&mut self, format: LinkFormat) {
        self.link_format = format;
    }

    /// True if new links are written as `[text](path.md)` instead of `[[wikilinks]]`.
    pub fn use_markdown_links(&self) -> bool {
        self.use_markdown_links
    }

    /// Choose Markdown links (`true`) or wikilinks (`false`) for new links.
    ///
    /// # Arguments
    ///
    /// * `use_markdown_links` - Whether to write Markdown links
    pub fn set_use_markdown_links(&mut self, use_markdown_links: bool) {
        self.use_markdown_links = use_markdown_links;
    }

    /// Folders that are not indexed.
    pub fn excluded_folders(&self) -> &[VaultPath] {
        &self.excluded_folders
    }

    /// Set the folders that are not indexed.
    ///
    /// # Arguments
    ///
    /// * `folders` - Folders to skip when scanning
    pub fn set_excluded_folders(&mut self, folders: Vec<VaultPath>) {
        self.excluded_folders = folders;
    }
}

fn settings_path(path: &str) -> VaultPath {
    VaultPath::new(path).expect("settings paths are valid vault paths")
}

/// Read a settings file as text, or `None` if it does not exist.
fn read_optional(fs: &impl VaultFs, path: &str) -> VaultResult<Option<String>> {
    match fs.read(&settings_path(path)) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(VaultError::io(path, error)),
    }
}

fn settings_error(path: &str, error: impl ToString) -> VaultError {
    VaultError::Settings {
        path: settings_path(path),
        message: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::memory::MemoryFs;

    fn path(text: &str) -> VaultPath {
        VaultPath::new(text).unwrap()
    }

    #[test]
    fn defaults_without_settings_files() {
        let settings = VaultSettings::load(&MemoryFs::default()).unwrap();

        assert_eq!(settings, VaultSettings::default());
    }

    #[test]
    fn reads_obsidian_app_json() {
        let fs = MemoryFs::with_files(&[(
            OBSIDIAN_APP_JSON,
            r#"{"attachmentFolderPath":"./assets","newLinkFormat":"relative","useMarkdownLinks":true,"other":1}"#,
        )]);

        let settings = VaultSettings::load(&fs).unwrap();

        assert_eq!(
            settings.attachment_folder(),
            &AttachmentFolder::SubfolderOfNote("assets".into())
        );
        assert_eq!(settings.link_format(), LinkFormat::Relative);
        assert!(settings.use_markdown_links());
    }

    #[test]
    fn brainforge_settings_override_obsidian() {
        let fs = MemoryFs::with_files(&[
            (
                OBSIDIAN_APP_JSON,
                r#"{"attachmentFolderPath":"Files","newLinkFormat":"relative"}"#,
            ),
            (
                BRAINFORGE_SETTINGS,
                "link_format = \"absolute\"\nexcluded_folders = [\"Archive/\"]\n",
            ),
        ]);

        let settings = VaultSettings::load(&fs).unwrap();

        assert_eq!(
            settings.attachment_folder(),
            &AttachmentFolder::Folder(path("Files"))
        );
        assert_eq!(settings.link_format(), LinkFormat::Absolute);
        assert_eq!(settings.excluded_folders(), [path("Archive")]);
    }

    #[test]
    fn invalid_settings_file_is_an_error() {
        let fs = MemoryFs::with_files(&[(OBSIDIAN_APP_JSON, "{not json")]);

        assert!(matches!(
            VaultSettings::load(&fs),
            Err(VaultError::Settings { .. })
        ));
    }

    #[test]
    fn save_then_load_round_trips() {
        let fs = MemoryFs::default();
        let mut settings = VaultSettings::default();
        settings.set_attachment_folder(AttachmentFolder::SameAsNote);
        settings.set_link_format(LinkFormat::Relative);
        settings.set_use_markdown_links(true);
        settings.set_excluded_folders(vec![path("Templates")]);

        settings.save(&fs).unwrap();
        settings.save(&fs).unwrap();

        assert_eq!(VaultSettings::load(&fs).unwrap(), settings);
    }

    #[test]
    fn attachment_folder_for_note() {
        let note = path("Projects/Plan.md");
        let root_note = path("Plan.md");

        assert_eq!(AttachmentFolder::parse("/").folder_for(&note), "");
        assert_eq!(AttachmentFolder::parse("./").folder_for(&note), "Projects");
        assert_eq!(
            AttachmentFolder::parse("./img").folder_for(&note),
            "Projects/img"
        );
        assert_eq!(
            AttachmentFolder::parse("./img").folder_for(&root_note),
            "img"
        );
        assert_eq!(
            AttachmentFolder::parse("Assets/").folder_for(&note),
            "Assets"
        );
    }
}

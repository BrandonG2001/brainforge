//! Adding files to notes: dropped files are copied into the attachment folder and
//! pasted images are saved as PNG, then linked from the note.

use std::io::Cursor;
use std::path::Path;

use anyhow::{Context as _, Result};
use brainforge_core::{Vault, VaultFs, VaultPath};
use image::{ImageFormat, RgbaImage};

/// An image read from the clipboard (RGBA, 8 bits per channel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardImage {
    /// Width in pixels.
    pub width: usize,
    /// Height in pixels.
    pub height: usize,
    /// Pixels, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

/// Reads images from the system clipboard.
pub trait ImageClipboard {
    /// The clipboard image, if it holds one (and no text).
    fn image(&mut self) -> Option<ClipboardImage>;
}

/// The system clipboard via `arboard`.
#[derive(Debug, Default)]
pub struct SystemClipboard;

impl ImageClipboard for SystemClipboard {
    fn image(&mut self) -> Option<ClipboardImage> {
        let mut clipboard = arboard::Clipboard::new().ok()?;
        if clipboard.get_text().is_ok_and(|text| !text.is_empty()) {
            return None;
        }
        let image = clipboard.get_image().ok()?;
        Some(ClipboardImage {
            width: image.width,
            height: image.height,
            rgba: image.bytes.into_owned(),
        })
    }
}

/// Copy a file into the vault next to `note` (or reuse it if it is already inside).
///
/// # Arguments
///
/// * `vault` - The vault
/// * `root` - The vault's folder on disk
/// * `note` - Note the file is attached to
/// * `source` - File on disk
///
/// # Returns
///
/// The file's vault path
///
/// # Errors
///
/// Returns an error if the file cannot be read or written.
pub fn import_file<F: VaultFs>(
    vault: &mut Vault<F>,
    root: &Path,
    note: &VaultPath,
    source: &Path,
) -> Result<VaultPath> {
    if let Ok(relative) = source.strip_prefix(root)
        && let Ok(inside) = VaultPath::from_relative(relative)
    {
        return Ok(inside);
    }
    let name = source
        .file_name()
        .context("dropped item has no file name")?
        .to_string_lossy()
        .into_owned();
    let bytes =
        std::fs::read(source).with_context(|| format!("cannot read {}", source.display()))?;
    let path = vault.attachment_path(note, &name)?;
    vault.create_file(&path, &bytes)?;
    Ok(path)
}

/// Save a clipboard image as `Pasted image YYYYMMDDHHMMSS.png` next to `note`.
///
/// # Arguments
///
/// * `vault` - The vault
/// * `note` - Note the image is pasted into
/// * `image` - Clipboard pixels
/// * `timestamp` - `YYYYMMDDHHMMSS` for the file name
///
/// # Returns
///
/// The new image's vault path
///
/// # Errors
///
/// Returns an error if the pixels are inconsistent or the file cannot be written.
pub fn save_pasted_image<F: VaultFs>(
    vault: &mut Vault<F>,
    note: &VaultPath,
    image: ClipboardImage,
    timestamp: &str,
) -> Result<VaultPath> {
    let width = u32::try_from(image.width).context("image too wide")?;
    let height = u32::try_from(image.height).context("image too tall")?;
    let pixels =
        RgbaImage::from_raw(width, height, image.rgba).context("clipboard image size mismatch")?;
    let mut png = Cursor::new(Vec::new());
    pixels
        .write_to(&mut png, ImageFormat::Png)
        .context("cannot encode PNG")?;
    let path = vault.attachment_path(note, &format!("Pasted image {timestamp}.png"))?;
    vault.create_file(&path, png.get_ref())?;
    Ok(path)
}

/// The embed to insert for `file` in `note`, following the vault's link settings:
/// `![[name.png]]` (shortest unique path) or `![](path%20with%20spaces.png)`.
///
/// # Arguments
///
/// * `vault` - The vault
/// * `file` - Attached file
pub fn embed_text<F: VaultFs>(vault: &Vault<F>, file: &VaultPath) -> String {
    if vault.settings().use_markdown_links() {
        // Obsidian only escapes spaces in the links it generates.
        return format!("![]({})", file.as_str().replace(' ', "%20"));
    }
    let unique = vault
        .index()
        .id(file)
        .is_some_and(|id| vault.index().is_name_unique(id));
    if unique {
        format!("![[{}]]", file.file_name())
    } else {
        format!("![[{}]]", file.as_str())
    }
}

#[cfg(test)]
mod tests {
    use brainforge_core::Vault;

    use super::*;

    fn vault() -> (tempfile::TempDir, Vault) {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("note.md"), "").unwrap();
        let vault = Vault::open(folder.path(), None).unwrap();
        (folder, vault)
    }

    #[test]
    fn dropped_files_are_copied_once_and_linked() {
        let (folder, mut vault) = vault();
        let outside = tempfile::tempdir().unwrap();
        let file = outside.path().join("my pic.png");
        std::fs::write(&file, [1, 2, 3]).unwrap();
        let note = VaultPath::new("note.md").unwrap();

        let copied = import_file(&mut vault, folder.path(), &note, &file).unwrap();

        assert_eq!(copied.as_str(), "my pic.png");
        assert_eq!(
            std::fs::read(folder.path().join("my pic.png")).unwrap(),
            [1, 2, 3]
        );
        assert_eq!(embed_text(&vault, &copied), "![[my pic.png]]");
        let inside = import_file(
            &mut vault,
            folder.path(),
            &note,
            &folder.path().join("my pic.png"),
        )
        .unwrap();
        assert_eq!(inside, copied);
    }

    #[test]
    fn pasted_images_become_png_files() {
        let (folder, mut vault) = vault();
        let note = VaultPath::new("note.md").unwrap();
        let image = ClipboardImage {
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 255],
        };

        let path = save_pasted_image(&mut vault, &note, image, "20261209120000").unwrap();

        assert_eq!(path.as_str(), "Pasted image 20261209120000.png");
        let decoded = image::open(folder.path().join(path.as_str())).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2, 1));
    }

    #[test]
    fn mismatched_clipboard_pixels_are_rejected() {
        let (_folder, mut vault) = vault();
        let note = VaultPath::new("note.md").unwrap();
        let image = ClipboardImage {
            width: 4,
            height: 4,
            rgba: vec![0; 3],
        };

        assert!(save_pasted_image(&mut vault, &note, image, "1").is_err());
    }

    #[test]
    fn markdown_link_setting_changes_embed_text() {
        let (_folder, mut vault) = vault();
        let mut settings = vault.settings().clone();
        settings.set_use_markdown_links(true);
        vault.set_settings(settings).unwrap();

        let text = embed_text(&vault, &VaultPath::new("a b/c.png").unwrap());

        assert_eq!(text, "![](a%20b/c.png)");
    }
}

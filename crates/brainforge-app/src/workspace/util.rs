//! Small helpers shared by the workspace modules.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, anyhow};
use brainforge_core::{Vault, VaultError, VaultFs, VaultPath};
use brainforge_markdown::Subpath;

use super::doc::TextCounts;

/// Text shown for a file in tabs and lists: the name without `.md` for notes.
pub fn display_name(path: &VaultPath) -> &str {
    if path.is_markdown() {
        path.stem()
    } else {
        path.file_name()
    }
}

/// Hash of a note's text, used to notice changes made on disk.
pub fn text_hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Count words (runs of non-whitespace) and chars over text chunks (e.g. a rope's),
/// without copying the text. ASCII chunks are scanned as bytes, which is much faster.
pub fn count_text<'a>(chunks: impl Iterator<Item = &'a str>) -> TextCounts {
    let mut counts = TextCounts { words: 0, chars: 0 };
    let mut in_word = false;
    let mut visit = |word_char: bool| {
        if word_char && !in_word {
            counts.words += 1;
        }
        in_word = word_char;
    };
    for chunk in chunks {
        if chunk.is_ascii() {
            chunk
                .bytes()
                .for_each(|byte| visit(!byte.is_ascii_whitespace()));
            counts.chars += chunk.len();
        } else {
            chunk
                .chars()
                .for_each(|character| visit(!character.is_whitespace()));
            counts.chars += chunk.chars().count();
        }
    }
    counts
}

/// An ATX heading line (`## Title ##`): its level and text.
pub fn atx_heading(line: &str) -> Option<(u8, &str)> {
    let body = line
        .strip_prefix("   ")
        .or_else(|| line.strip_prefix("  "))
        .or_else(|| line.strip_prefix(' '))
        .unwrap_or(line);
    let level = body.bytes().take_while(|&byte| byte == b'#').count();
    let rest = &body[level..];
    if !(1..=6).contains(&level) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let text = rest.trim();
    // Drop an optional closing run of `#` that follows a space.
    let without_closing = text.trim_end_matches('#');
    let text = if without_closing.is_empty() || without_closing.ends_with([' ', '\t']) {
        without_closing.trim_end()
    } else {
        text
    };
    // `as u8` is lossless: `level` is at most 6 here.
    Some((level as u8, text))
}

/// Split `Note#Heading` or `Note#^block` into the note and its subpath.
pub fn split_target(target: &str) -> (&str, Option<Subpath>) {
    match target.split_once('#') {
        None => (target, None),
        Some((name, rest)) => {
            let subpath = match rest.strip_prefix('^') {
                Some(block) => Subpath::Block(block.to_owned()),
                None => Subpath::Heading(rest.to_owned()),
            };
            (name, (!rest.is_empty()).then_some(subpath))
        }
    }
}

/// First free `folder/base.ext`, `folder/base 1.ext`, ...
pub fn unique_path(vault: &Vault, folder: &str, base: &str, extension: &str) -> Result<VaultPath> {
    for counter in 0_u32.. {
        let name = if counter == 0 {
            format!("{base}.{extension}")
        } else {
            format!("{base} {counter}.{extension}")
        };
        let path = VaultPath::in_folder(folder, &name)?;
        if vault
            .fs()
            .stat(&path)
            .with_context(|| format!("cannot inspect {path}"))?
            .is_none()
        {
            return Ok(path);
        }
    }
    Err(anyhow!("no free name for {base}"))
}

/// Write a file of the vault's settings atomically, creating its folder if needed.
///
/// # Arguments
///
/// * `vault` - The vault
/// * `path` - Vault-relative file, e.g. `.obsidian/bookmarks.json`
/// * `contents` - New contents
///
/// # Errors
///
/// Returns an error if the folder or the file cannot be written.
pub fn write_vault_file(vault: &Vault, path: &VaultPath, contents: &[u8]) -> Result<()> {
    if !path.parent().is_empty() {
        let folder = VaultPath::new(path.parent())?;
        vault
            .fs()
            .create_dir_all(&folder)
            .with_context(|| format!("cannot create {folder}"))?;
    }
    vault
        .fs()
        .write_atomic(path, contents)
        .with_context(|| format!("cannot write {path}"))
}

/// Create the note an unresolved link points at.
pub fn create_linked_note(vault: &mut Vault, target: &str) -> Result<VaultPath> {
    let has_extension = target
        .rsplit('/')
        .next()
        .is_some_and(|name| name.contains('.'));
    let path = if has_extension {
        VaultPath::new(target)?
    } else {
        VaultPath::new(&format!("{target}.md"))?
    };
    match vault.create_note(&path, "") {
        Ok(_) | Err(VaultError::AlreadyExists(_)) => Ok(path),
        Err(error) => Err(error.into()),
    }
}

/// `YYYYMMDDHHMMSS` in UTC, as Obsidian names pasted images.
pub fn timestamp(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}{:02}{:02}{:02}",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn helpers_split_targets_count_text_and_format_time() {
        assert_eq!(split_target("Note"), ("Note", None));
        assert_eq!(
            split_target("Note#^id"),
            ("Note", Some(Subpath::Block("id".into())))
        );
        assert_eq!(split_target("Note#"), ("Note", None));
        assert_eq!(
            count_text(["two wo", "rds\n  é"].into_iter()),
            TextCounts {
                words: 3,
                chars: 13
            }
        );
        assert_eq!(atx_heading("## Title ##"), Some((2, "Title")));
        assert_eq!(atx_heading("# C#"), Some((1, "C#")));
        assert_eq!(atx_heading("#tag"), None);
        assert_eq!(atx_heading("    # code"), None);
        assert_eq!(atx_heading("#"), Some((1, "")));
        assert_eq!(timestamp(UNIX_EPOCH), "19700101000000");
        assert_eq!(
            timestamp(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            "20231114221320"
        );
        assert_eq!(
            timestamp(UNIX_EPOCH + Duration::from_secs(951_782_400)),
            "20000229000000"
        );
    }
}

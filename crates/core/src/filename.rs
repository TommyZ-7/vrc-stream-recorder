// SPDX-License-Identifier: GPL-3.0-or-later

//! Filename template validation, rendering, and collision handling.
//!
//! A template must be a plain file name with no directory separators,
//! traversal, Windows-forbidden characters, or reserved device name, and it
//! may only use a small whitelist of `strftime` specifiers.
//! Rendering appends `.mp4` when the result has no extension, and
//! [`unique_path`] picks the first free `_NNN` suffix beside an existing file.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};

/// Default output filename template.
pub use crate::config::DEFAULT_FILENAME_TEMPLATE as DEFAULT_TEMPLATE;

/// Why a filename template was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FilenameError {
    #[error("filename template must not be empty")]
    Empty,
    #[error("filename template must not contain path separators")]
    PathSeparator,
    #[error("filename template must not contain `..`")]
    ParentTraversal,
    #[error("filename template contains forbidden character {0:?}")]
    InvalidCharacter(char),
    #[error("`{0}` is a reserved filename on Windows")]
    ReservedName(String),
    #[error("filename template contains an unsupported strftime specifier")]
    UnsupportedSpecifier,
}

/// Characters that are not allowed in Windows file names.
const WINDOWS_FORBIDDEN: [char; 7] = ['<', '>', ':', '"', '|', '?', '*'];

/// `strftime` specifiers accepted in a filename template.
///
/// This is a deliberate whitelist: chrono supports many more specifiers, but
/// only these are meaningful in a file name and portable across platforms.
const SUPPORTED_SPECIFIERS: [char; 11] = ['Y', 'y', 'm', 'd', 'H', 'M', 'S', 'f', 'z', 'Z', '%'];

/// Validate a filename template.
///
/// The template must be a plain file name: no directory separators, no
/// traversal, no characters that Windows forbids, no reserved device name, and
/// no `strftime` specifier outside the supported whitelist.
pub fn validate_template(template: &str) -> Result<(), FilenameError> {
    if template.is_empty() {
        return Err(FilenameError::Empty);
    }
    if template.contains('/') || template.contains('\\') {
        return Err(FilenameError::PathSeparator);
    }
    if template.contains("..") {
        return Err(FilenameError::ParentTraversal);
    }
    if template.contains('\0') {
        return Err(FilenameError::InvalidCharacter('\0'));
    }
    if let Some(ch) = template.chars().find(|ch| WINDOWS_FORBIDDEN.contains(ch)) {
        return Err(FilenameError::InvalidCharacter(ch));
    }
    validate_specifiers(template)?;

    // Windows treats the part before the first dot as the device name.
    let stem = template.split_once('.').map_or(template, |(stem, _)| stem);
    if stem.is_empty() || stem == "." {
        return Err(FilenameError::Empty);
    }
    if is_reserved_windows_name(stem) {
        return Err(FilenameError::ReservedName(stem.to_string()));
    }

    Ok(())
}

/// Reject any `%` that is not followed by a whitelisted specifier.
fn validate_specifiers(template: &str) -> Result<(), FilenameError> {
    let mut chars = template.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            match chars.next() {
                Some(specifier) if SUPPORTED_SPECIFIERS.contains(&specifier) => {}
                _ => return Err(FilenameError::UnsupportedSpecifier),
            }
        }
    }
    Ok(())
}

/// Render a validated template at the given local time.
///
/// A `.mp4` extension is appended when the rendered name has no extension, so
/// the result is always a file name with a container extension.
pub fn render_filename(template: &str, at: DateTime<Local>) -> Result<String, FilenameError> {
    validate_template(template)?;
    let rendered = at.format(template).to_string();
    if rendered.is_empty() {
        return Err(FilenameError::Empty);
    }
    if Path::new(&rendered).extension().is_some() {
        Ok(rendered)
    } else {
        Ok(format!("{rendered}.mp4"))
    }
}

/// Return the first free path for `file_name` inside `dir`.
///
/// If the path already exists, `_001` through `_9999` are tried before the
/// extension. The returned path is never created; if every suffix is taken,
/// the `_9999` candidate is returned so the caller still has a usable path.
pub fn unique_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }

    let path = Path::new(file_name);
    let stem = path.file_stem().map_or_else(
        || file_name.to_string(),
        |stem| stem.to_string_lossy().into_owned(),
    );
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().into_owned());

    let mut last = candidate;
    for suffix in 1..=9999u32 {
        let name = match &extension {
            Some(extension) => format!("{stem}_{suffix:03}.{extension}"),
            None => format!("{stem}_{suffix:03}"),
        };
        last = dir.join(name);
        if !last.exists() {
            return last;
        }
    }
    last
}

fn is_reserved_windows_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = upper.as_bytes();
    bytes.len() == 4
        && (bytes.starts_with(b"COM") || bytes.starts_with(b"LPT"))
        && (b'1'..=b'9').contains(&bytes[3])
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn dt() -> chrono::DateTime<Local> {
        Local.with_ymd_and_hms(2026, 12, 8, 15, 30, 0).unwrap()
    }

    #[test]
    fn default_template_renders_local_timestamp() {
        assert_eq!(
            render_filename(DEFAULT_TEMPLATE, dt()).unwrap(),
            "VRChat_20261208_153000.mp4"
        );
    }

    #[test]
    fn missing_extension_gets_mp4() {
        assert_eq!(
            render_filename("clip_%Y%m%d", dt()).unwrap(),
            "clip_20261208.mp4"
        );
    }

    #[test]
    fn collision_appends_three_digit_suffix() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("VRChat_20261208_153000.mp4"), b"x").unwrap();
        let p = unique_path(dir.path(), "VRChat_20261208_153000.mp4");
        assert_eq!(p.file_name().unwrap(), "VRChat_20261208_153000_001.mp4");
        assert!(!p.exists(), "unique_path must not create the returned path");
    }

    #[test]
    fn whitelisted_strftime_specifiers_are_accepted() {
        assert!(validate_template("%Y-%y-%m-%d %H-%M-%S %f %z %Z 100%%.mp4").is_ok());
    }

    #[test]
    fn invalid_strftime_specifier_is_rejected() {
        assert_eq!(
            validate_template("x_%Q.mp4"),
            Err(FilenameError::UnsupportedSpecifier)
        );
    }

    #[test]
    fn empty_names_are_rejected() {
        assert!(validate_template("").is_err());
    }

    #[test]
    fn path_separators_and_parent_refs_are_rejected() {
        assert!(validate_template("../x.mp4").is_err());
        assert!(validate_template("a/b.mp4").is_err());
        assert!(validate_template("a\\b.mp4").is_err());
    }

    #[test]
    fn null_and_windows_forbidden_characters_are_rejected() {
        for name in [
            "a\0b.mp4", "a<b.mp4", "a>b.mp4", "a:b.mp4", "a\"b.mp4", "a|b.mp4", "a?b.mp4",
            "a*b.mp4",
        ] {
            assert!(
                validate_template(name).is_err(),
                "{name:?} should be rejected"
            );
        }
    }

    #[test]
    fn windows_reserved_names_are_rejected() {
        assert!(validate_template("CON.mp4").is_err());
        assert!(validate_template("aux.txt").is_err());
        assert!(validate_template("Lpt9").is_err());
        assert!(validate_template("nul.tar.gz").is_err());
    }

    #[test]
    fn valid_default_template_is_accepted() {
        assert!(validate_template("VRChat_%Y%m%d_%H%M%S.mp4").is_ok());
        assert!(validate_template("clip_%Y%m%d").is_ok());
    }
}

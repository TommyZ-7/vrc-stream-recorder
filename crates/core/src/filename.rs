// SPDX-License-Identifier: GPL-3.0-or-later

//! Filename template validation.
//!
//! This module currently validates templates only. Rendering, `.mp4` extension
//! handling, and collision suffixes are added in a later task.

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

/// Validate a filename template.
///
/// The template must be a plain file name: no directory separators, no
/// traversal, no characters that Windows forbids, and no reserved device name.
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

    // Windows treats the part before the first dot as the device name.
    let stem = template.split('.').next().unwrap_or(template);
    if is_reserved_windows_name(stem) {
        return Err(FilenameError::ReservedName(stem.to_string()));
    }

    Ok(())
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

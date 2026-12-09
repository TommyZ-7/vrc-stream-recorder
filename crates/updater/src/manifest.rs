// SPDX-License-Identifier: GPL-3.0-or-later

//! The `latest.json` update manifest and its per-platform asset keys.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::UpdateError;

/// Asset key for the Windows per-user installer.
pub const ASSET_WINDOWS: &str = "windows-x86_64";
/// Asset key for the Linux AppImage.
pub const ASSET_LINUX_APPIMAGE: &str = "linux-x86_64-appimage";
/// Asset key for the Ubuntu deb package.
pub const ASSET_LINUX_DEB: &str = "linux-x86_64-deb";
/// Asset key for the portable Linux tar.gz archive.
pub const ASSET_LINUX_TAR: &str = "linux-x86_64-tar";
/// Asset key for the Arch Linux package.
pub const ASSET_LINUX_ARCH: &str = "linux-x86_64-arch";

/// One downloadable release artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateAsset {
    /// Absolute URL of the artifact.
    pub url: String,
    /// Lowercase or uppercase hexadecimal SHA-256 of the artifact.
    pub sha256: String,
    /// Exact size of the artifact in bytes.
    pub size: u64,
}

/// The signed `latest.json` document.
///
/// Serialization order is fixed by the struct field order, and both maps are
/// `BTreeMap`s so keys are sorted. That makes [`manifest_bytes`] stable for the
/// same logical manifest; the signer always signs the exact bytes written to
/// disk.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateManifest {
    /// New version, as a SemVer string.
    pub version: String,
    /// Release notes keyed by language tag (for example `ja` and `en`).
    #[serde(default)]
    pub notes: BTreeMap<String, String>,
    /// Artifacts keyed by [`UpdateTarget::asset_key`].
    #[serde(default)]
    pub assets: BTreeMap<String, UpdateAsset>,
}

/// A package format that the running application can update from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpdateTarget {
    /// Windows per-user installer.
    Windows,
    /// Linux AppImage.
    LinuxAppImage,
    /// Ubuntu/Debian package.
    LinuxDeb,
    /// Portable Linux tar.gz archive.
    LinuxTar,
    /// Arch Linux package.
    LinuxArch,
}

impl UpdateTarget {
    /// Every package format the updater knows about.
    pub const ALL: [Self; 5] = [
        Self::Windows,
        Self::LinuxAppImage,
        Self::LinuxDeb,
        Self::LinuxTar,
        Self::LinuxArch,
    ];

    /// Key used in [`UpdateManifest::assets`].
    #[must_use]
    pub const fn asset_key(self) -> &'static str {
        match self {
            Self::Windows => ASSET_WINDOWS,
            Self::LinuxAppImage => ASSET_LINUX_APPIMAGE,
            Self::LinuxDeb => ASSET_LINUX_DEB,
            Self::LinuxTar => ASSET_LINUX_TAR,
            Self::LinuxArch => ASSET_LINUX_ARCH,
        }
    }
}

impl fmt::Display for UpdateTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.asset_key())
    }
}

impl UpdateManifest {
    /// Return the asset for `target`, or [`UpdateError::MissingAsset`].
    pub fn asset_for(&self, target: UpdateTarget) -> Result<&UpdateAsset, UpdateError> {
        self.assets
            .get(target.asset_key())
            .ok_or(UpdateError::MissingAsset)
    }
}

/// Serialize a manifest as stable pretty JSON, without a trailing newline.
///
/// Sign these exact bytes. `xtask sign-manifest` reads its input file byte for
/// byte, so a file with a trailing newline is signed with that newline.
pub fn manifest_bytes(manifest: &UpdateManifest) -> Result<Vec<u8>, UpdateError> {
    serde_json::to_vec_pretty(manifest)
        .map_err(|err| UpdateError::Parse(format!("serialize latest.json: {err}")))
}

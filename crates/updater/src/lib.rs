// SPDX-License-Identifier: GPL-3.0-or-later

//! Signed update manifests and the update check/download client.
//!
//! The release manifest (`latest.json`) is signed over its exact bytes with
//! Ed25519. This crate verifies the signature before parsing the manifest and
//! streams every downloaded asset into a temporary file while verifying its
//! SHA-256 checksum.

pub mod apply;
pub mod client;
pub mod download;
mod manifest;
mod sign;

pub use apply::{
    AppImageApplier, ArchApplier, CommandRunner, DebApplier, SystemCommandRunner, TarApplier,
    UpdateApplier, WindowsInstallerApplier, portable_install_dir,
};
pub use client::{
    DEFAULT_ASSET_TIMEOUT, DEFAULT_METADATA_TIMEOUT, HttpGet, MAX_ASSET_BYTES, UpdateClient,
    UpdateInfo, UreqHttpGet,
};
pub use download::{checksum_file, cleanup_stale_temp_files};
pub use manifest::{UpdateAsset, UpdateManifest, UpdateTarget, manifest_bytes};
pub use sign::{
    TrustedKeys, default_public_key, default_trusted_keys, parse_public_key, parse_public_keys,
    parse_signing_key, sign_manifest, verify_manifest, verify_manifest_with_keys,
};

/// Why an update operation failed.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// Fetching the manifest, signature, or an asset failed.
    #[error("network error: {0}")]
    Network(String),
    /// The manifest signature is malformed or does not match a trusted key.
    #[error("invalid update signature")]
    Signature,
    /// A downloaded asset does not match its manifest SHA-256 or size.
    #[error("checksum mismatch")]
    Checksum,
    /// The manifest could not be parsed or serialized.
    #[error("invalid update data: {0}")]
    Parse(String),
    /// Local file or temporary-file I/O failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The manifest has no asset for the requested target.
    #[error("no update asset for this platform")]
    MissingAsset,
    /// No trusted update public key is configured.
    #[error("no trusted update public key is configured")]
    MissingPublicKey,
    /// An embedded or supplied public key is not a valid Ed25519 key.
    #[error("invalid update public key")]
    InvalidPublicKey,
    /// A supplied signing key is not a valid Ed25519 seed.
    #[error("invalid update signing key")]
    InvalidSigningKey,
    /// An installer or package-manager command failed.
    #[error("update command failed: {0}")]
    CommandFailed(String),
    /// The installation directory is not writable by this user.
    #[error("update target is not writable: {0}")]
    NotWritable(String),
    /// The running package format cannot apply this update.
    #[error("unsupported update operation: {0}")]
    Unsupported(String),
}

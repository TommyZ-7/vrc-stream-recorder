// SPDX-License-Identifier: GPL-3.0-or-later

//! Ed25519 signing and strict verification for update manifests.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

use crate::UpdateError;

/// Development public key used when no release key is configured and the crate
/// is built for development (debug or the `dev-key` feature). The matching
/// private key is not committed.
#[cfg(any(debug_assertions, feature = "dev-key"))]
pub const DEV_PUBLIC_KEY: &str = include_str!("../dev-public-key.txt");

/// One or more Ed25519 public keys trusted for update manifests.
///
/// A set is used during key rotation: a transitional release embeds both the
/// old and new keys, and a signature from either key is accepted.
#[derive(Debug, Clone, Default)]
pub struct TrustedKeys {
    keys: Vec<VerifyingKey>,
}

impl TrustedKeys {
    /// Build a trusted set from already-parsed keys.
    #[must_use]
    pub fn new(keys: Vec<VerifyingKey>) -> Self {
        Self { keys }
    }

    /// Build a trusted set with exactly one key.
    #[must_use]
    pub fn from_key(key: VerifyingKey) -> Self {
        Self { keys: vec![key] }
    }

    /// Keys in this set, in preference order.
    #[must_use]
    pub fn keys(&self) -> &[VerifyingKey] {
        &self.keys
    }

    /// Whether the set has no keys.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Strictly verify `signature` over `bytes` with any trusted key.
    ///
    /// Returns [`UpdateError::MissingPublicKey`] for an empty set and
    /// [`UpdateError::Signature`] when no key accepts the signature.
    pub fn verify(&self, bytes: &[u8], signature: &str) -> Result<(), UpdateError> {
        if self.keys.is_empty() {
            return Err(UpdateError::MissingPublicKey);
        }
        let signature = decode_signature(signature)?;
        for key in &self.keys {
            if key.verify_strict(bytes, &signature).is_ok() {
                return Ok(());
            }
        }
        Err(UpdateError::Signature)
    }
}

impl From<VerifyingKey> for TrustedKeys {
    fn from(key: VerifyingKey) -> Self {
        Self::from_key(key)
    }
}

impl From<Vec<VerifyingKey>> for TrustedKeys {
    fn from(keys: Vec<VerifyingKey>) -> Self {
        Self::new(keys)
    }
}

impl From<&[VerifyingKey]> for TrustedKeys {
    fn from(keys: &[VerifyingKey]) -> Self {
        Self::new(keys.to_vec())
    }
}

/// Return the trusted key set embedded at build time.
///
/// `UPDATE_PUBLIC_KEY` may contain one base64 key or a comma-separated list for
/// rotation. Release builds without it fail in `build.rs`. Debug builds and
/// builds with the `dev-key` feature fall back to the development key.
pub fn default_trusted_keys() -> Result<TrustedKeys, UpdateError> {
    match option_env!("VRC_UPDATE_PUBLIC_KEY") {
        Some(encoded) if !encoded.trim().is_empty() => {
            Ok(TrustedKeys::new(parse_public_keys(encoded)?))
        }
        _ => dev_trusted_keys(),
    }
}

/// Return the first embedded trusted public key.
///
/// Prefer [`default_trusted_keys`] for verification; this helper exists for
/// callers that need a single key.
pub fn default_public_key() -> Result<VerifyingKey, UpdateError> {
    default_trusted_keys()?
        .keys()
        .first()
        .cloned()
        .ok_or(UpdateError::MissingPublicKey)
}

#[cfg(any(debug_assertions, feature = "dev-key"))]
fn dev_trusted_keys() -> Result<TrustedKeys, UpdateError> {
    Ok(TrustedKeys::from_key(parse_public_key(DEV_PUBLIC_KEY)?))
}

#[cfg(not(any(debug_assertions, feature = "dev-key")))]
fn dev_trusted_keys() -> Result<TrustedKeys, UpdateError> {
    Err(UpdateError::MissingPublicKey)
}

/// Decode a comma-separated list of base64 Ed25519 public keys.
///
/// Whitespace around entries and empty entries are ignored. An empty list is
/// rejected with [`UpdateError::InvalidPublicKey`].
pub fn parse_public_keys(encoded: &str) -> Result<Vec<VerifyingKey>, UpdateError> {
    let mut keys = Vec::new();
    for entry in encoded.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        keys.push(parse_public_key(entry)?);
    }
    if keys.is_empty() {
        return Err(UpdateError::InvalidPublicKey);
    }
    Ok(keys)
}

/// Decode a base64 Ed25519 public key.
pub fn parse_public_key(encoded: &str) -> Result<VerifyingKey, UpdateError> {
    let bytes = STANDARD
        .decode(encoded.trim())
        .map_err(|_| UpdateError::InvalidPublicKey)?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| UpdateError::InvalidPublicKey)?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| UpdateError::InvalidPublicKey)
}

/// Decode a base64 Ed25519 32-byte signing seed.
pub fn parse_signing_key(encoded: &str) -> Result<SigningKey, UpdateError> {
    let bytes = STANDARD
        .decode(encoded.trim())
        .map_err(|_| UpdateError::InvalidSigningKey)?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| UpdateError::InvalidSigningKey)?;
    Ok(SigningKey::from_bytes(&bytes))
}

/// Sign manifest bytes and return the base64 signature.
///
/// The signature covers the exact byte sequence; callers must not re-serialize
/// the manifest after signing.
#[must_use]
pub fn sign_manifest(bytes: &[u8], signing_key: &SigningKey) -> String {
    STANDARD.encode(signing_key.sign(bytes).to_bytes())
}

/// Strictly verify a base64 signature over the exact manifest bytes.
///
/// Uses [`VerifyingKey::verify_strict`], which rejects malleable signatures.
pub fn verify_manifest(
    bytes: &[u8],
    signature: &str,
    public_key: &VerifyingKey,
) -> Result<(), UpdateError> {
    let signature = decode_signature(signature)?;
    public_key
        .verify_strict(bytes, &signature)
        .map_err(|_| UpdateError::Signature)
}

/// Strictly verify a signature with any key in `trusted_keys`.
pub fn verify_manifest_with_keys(
    bytes: &[u8],
    signature: &str,
    trusted_keys: &TrustedKeys,
) -> Result<(), UpdateError> {
    trusted_keys.verify(bytes, signature)
}

fn decode_signature(signature: &str) -> Result<Signature, UpdateError> {
    let raw = STANDARD
        .decode(signature.trim())
        .map_err(|_| UpdateError::Signature)?;
    let raw: [u8; 64] = raw.try_into().map_err(|_| UpdateError::Signature)?;
    Ok(Signature::from_bytes(&raw))
}

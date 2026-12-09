// SPDX-License-Identifier: GPL-3.0-or-later

//! Ed25519 signing and strict verification for update manifests.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

use crate::UpdateError;

/// Development public key used when `UPDATE_PUBLIC_KEY` is not set at build
/// time. The matching private key is not committed.
pub const DEV_PUBLIC_KEY: &str = include_str!("../dev-public-key.txt");

/// Return the public key embedded at build time.
///
/// Release builds set `UPDATE_PUBLIC_KEY` to the base64 public key from the
/// signing secret. Local builds fall back to [`DEV_PUBLIC_KEY`].
pub fn default_public_key() -> Result<VerifyingKey, UpdateError> {
    parse_public_key(option_env!("UPDATE_PUBLIC_KEY").unwrap_or(DEV_PUBLIC_KEY))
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
    let raw = STANDARD
        .decode(signature.trim())
        .map_err(|_| UpdateError::Signature)?;
    let raw: [u8; 64] = raw.try_into().map_err(|_| UpdateError::Signature)?;
    let signature = Signature::from_bytes(&raw);
    public_key
        .verify_strict(bytes, &signature)
        .map_err(|_| UpdateError::Signature)
}

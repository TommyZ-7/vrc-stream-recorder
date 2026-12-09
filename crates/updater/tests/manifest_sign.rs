// SPDX-License-Identifier: GPL-3.0-or-later

//! Integration tests for manifest serialization, signing, and asset selection.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::SigningKey;
use vrc_updater::{
    TrustedKeys, UpdateAsset, UpdateManifest, UpdateTarget, default_public_key,
    default_trusted_keys, manifest_bytes, parse_public_keys, sign_manifest, verify_manifest,
    verify_manifest_with_keys,
};

fn sample_manifest() -> UpdateManifest {
    let mut notes = BTreeMap::new();
    notes.insert("en".to_owned(), "Fixes and improvements".to_owned());
    notes.insert("ja".to_owned(), "修正と改善".to_owned());

    let mut assets = BTreeMap::new();
    assets.insert(
        UpdateTarget::Windows.asset_key().to_owned(),
        UpdateAsset {
            url: "https://example/win.exe".to_owned(),
            sha256: "00".repeat(32),
            size: 1234,
        },
    );
    assets.insert(
        UpdateTarget::LinuxAppImage.asset_key().to_owned(),
        UpdateAsset {
            url: "https://example/app.AppImage".to_owned(),
            sha256: "11".repeat(32),
            size: 5678,
        },
    );

    UpdateManifest {
        version: "0.2.0".to_owned(),
        notes,
        assets,
    }
}

#[test]
fn manifest_roundtrip_and_signature() {
    let manifest = sample_manifest();
    let bytes = manifest_bytes(&manifest).unwrap();
    let signing = SigningKey::from_bytes(&[7_u8; 32]);
    let sig = sign_manifest(&bytes, &signing);
    let verifying = signing.verifying_key();
    assert!(verify_manifest(&bytes, &sig, &verifying).is_ok());

    let mut tampered = bytes.clone();
    tampered.push(b' ');
    assert!(verify_manifest(&tampered, &sig, &verifying).is_err());
}

#[test]
fn target_asset_selection() {
    let manifest = sample_manifest();
    assert_eq!(
        manifest.asset_for(UpdateTarget::Windows).unwrap().url,
        "https://example/win.exe"
    );
    assert_eq!(
        manifest.asset_for(UpdateTarget::LinuxAppImage).unwrap().url,
        "https://example/app.AppImage"
    );
    assert!(matches!(
        manifest.asset_for(UpdateTarget::LinuxDeb),
        Err(vrc_updater::UpdateError::MissingAsset)
    ));
}

#[test]
fn manifest_bytes_are_stable_pretty_json() {
    let manifest = sample_manifest();
    let first = manifest_bytes(&manifest).unwrap();
    let second = manifest_bytes(&manifest).unwrap();
    assert_eq!(first, second);
    assert!(!first.ends_with(b"\n"));

    let text = String::from_utf8(first).unwrap();
    assert!(text.starts_with("{\n  \"version\": \"0.2.0\",\n"));
    // BTreeMap keys sort, regardless of insertion order.
    assert!(text.contains("\"linux-x86_64-appimage\""));
    assert!(text.contains("\"windows-x86_64\""));
}

#[test]
fn default_public_key_is_usable() {
    default_public_key().expect("embedded dev public key must parse");
    default_trusted_keys().expect("embedded dev trusted key set must parse");
}

#[test]
fn trusted_key_set_accepts_old_and_new_keys() {
    let bytes = manifest_bytes(&sample_manifest()).unwrap();
    let old = SigningKey::from_bytes(&[1_u8; 32]);
    let new = SigningKey::from_bytes(&[2_u8; 32]);
    let signature = sign_manifest(&bytes, &new);

    let both = TrustedKeys::new(vec![old.verifying_key(), new.verifying_key()]);
    assert!(verify_manifest_with_keys(&bytes, &signature, &both).is_ok());

    let old_only = TrustedKeys::from_key(old.verifying_key());
    assert!(matches!(
        verify_manifest_with_keys(&bytes, &signature, &old_only),
        Err(vrc_updater::UpdateError::Signature)
    ));
    assert!(matches!(
        TrustedKeys::default().verify(&bytes, &signature),
        Err(vrc_updater::UpdateError::MissingPublicKey)
    ));
}

#[test]
fn parse_public_keys_accepts_comma_separated_set() {
    let old = SigningKey::from_bytes(&[1_u8; 32]).verifying_key();
    let new = SigningKey::from_bytes(&[2_u8; 32]).verifying_key();
    let encoded = format!(
        "{}, \n {}",
        STANDARD.encode(old.to_bytes()),
        STANDARD.encode(new.to_bytes())
    );
    let parsed = parse_public_keys(&encoded).expect("parse key set");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].to_bytes(), old.to_bytes());
    assert_eq!(parsed[1].to_bytes(), new.to_bytes());
    assert!(matches!(
        parse_public_keys(" , "),
        Err(vrc_updater::UpdateError::InvalidPublicKey)
    ));
}

#[test]
fn missing_or_invalid_signature_is_rejected() {
    let bytes = manifest_bytes(&sample_manifest()).unwrap();
    let verifying = SigningKey::from_bytes(&[9_u8; 32]).verifying_key();
    assert!(matches!(
        verify_manifest(&bytes, "not-base64!", &verifying),
        Err(vrc_updater::UpdateError::Signature)
    ));
    assert!(matches!(
        verify_manifest(&bytes, "", &verifying),
        Err(vrc_updater::UpdateError::Signature)
    ));
}

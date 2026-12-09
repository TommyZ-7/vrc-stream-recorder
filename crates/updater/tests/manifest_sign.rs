// SPDX-License-Identifier: GPL-3.0-or-later

//! Integration tests for manifest serialization, signing, and asset selection.

use std::collections::BTreeMap;

use ed25519_dalek::SigningKey;
use vrc_updater::{
    UpdateAsset, UpdateManifest, UpdateTarget, default_public_key, manifest_bytes, sign_manifest,
    verify_manifest,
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

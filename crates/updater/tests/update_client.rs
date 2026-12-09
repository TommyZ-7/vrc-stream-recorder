// SPDX-License-Identifier: GPL-3.0-or-later

//! Update check/download tests against a local HTTP server. No external
//! network access is used.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ed25519_dalek::{SigningKey, VerifyingKey};
use semver::Version;
use sha2::{Digest, Sha256};
use vrc_updater::{
    UpdateAsset, UpdateClient, UpdateError, UpdateManifest, UpdateTarget, UreqHttpGet,
    checksum_file, manifest_bytes, sign_manifest,
};

const TEST_SEED: [u8; 32] = [7_u8; 32];
const ASSET_PATH: &str = "asset";

#[derive(Clone)]
struct Route {
    status: u16,
    body: Vec<u8>,
}

struct TestServer {
    addr: SocketAddr,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TestServer {
    fn new() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind local test server");
        let addr = listener.local_addr().expect("read local address");
        listener
            .set_nonblocking(true)
            .expect("set nonblocking listener");
        let routes = Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let thread_routes = Arc::clone(&routes);
        let thread_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let path = read_request_path(&mut stream);
                        let route = path.and_then(|path| {
                            thread_routes
                                .lock()
                                .expect("lock test routes")
                                .get(&path)
                                .cloned()
                        });
                        write_response(&mut stream, route.as_ref());
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            routes,
            stop,
            thread: Some(thread),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}/", self.addr)
    }

    fn set(&self, path: &str, body: Vec<u8>) {
        self.routes
            .lock()
            .expect("lock test routes")
            .insert(path.to_owned(), Route { status: 200, body });
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn read_request_path(stream: &mut TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).ok()?;
    let path = request_line.split_whitespace().nth(1)?.to_owned();

    let mut header = String::new();
    loop {
        header.clear();
        let read = reader.read_line(&mut header).ok()?;
        if read == 0 || header == "\r\n" {
            break;
        }
    }
    Some(path)
}

fn write_response(stream: &mut TcpStream, route: Option<&Route>) {
    let (status, body) = match route {
        Some(route) => (route.status, route.body.as_slice()),
        None => (404, b"not found".as_slice()),
    };
    let reason = if status == 200 { "OK" } else { "Not Found" };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn sample_notes() -> BTreeMap<String, String> {
    BTreeMap::from([("en".to_owned(), "Release notes".to_owned())])
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn manifest_for(
    version: &str,
    base_url: &str,
    asset: &[u8],
    sha256: Option<&str>,
    target: UpdateTarget,
) -> Vec<u8> {
    let mut assets = BTreeMap::new();
    assets.insert(
        target.asset_key().to_owned(),
        UpdateAsset {
            url: format!("{base_url}{ASSET_PATH}"),
            sha256: sha256.map_or_else(|| sha256_hex(asset), str::to_owned),
            size: asset.len() as u64,
        },
    );
    let manifest = UpdateManifest {
        version: version.to_owned(),
        notes: sample_notes(),
        assets,
    };
    manifest_bytes(&manifest).expect("serialize test manifest")
}

fn signing_key() -> SigningKey {
    SigningKey::from_bytes(&TEST_SEED)
}

fn public_key() -> VerifyingKey {
    signing_key().verifying_key()
}

/// Create a server with a signed manifest and its asset.
fn server_with(
    version: &str,
    asset: &[u8],
    sha256: Option<&str>,
    target: UpdateTarget,
) -> (TestServer, Vec<u8>) {
    let server = TestServer::new();
    let manifest = manifest_for(version, &server.base_url(), asset, sha256, target);
    let signature = sign_manifest(&manifest, &signing_key());

    server.set("/latest.json", manifest.clone());
    server.set("/latest.json.sig", format!("{signature}\n").into_bytes());
    server.set(&format!("/{ASSET_PATH}"), asset.to_vec());
    (server, manifest)
}

fn client_for(server: &TestServer, current: &str) -> UpdateClient {
    UpdateClient::new(
        Box::new(UreqHttpGet::new("VRCStreamRecorder/test")),
        "test/repo",
        Version::parse(current).expect("test version"),
        UpdateTarget::LinuxAppImage,
        public_key(),
    )
    .with_base_url(server.base_url())
}

#[test]
fn update_available_when_latest_is_newer() {
    let (server, manifest) =
        server_with("0.2.0", b"new app image", None, UpdateTarget::LinuxAppImage);
    let client = client_for(&server, "0.1.0");
    let info = client
        .check()
        .expect("check succeeds")
        .expect("update exists");

    assert_eq!(info.version, Version::new(0, 2, 0));
    assert_eq!(info.asset.url, format!("{}{ASSET_PATH}", server.base_url()));
    assert_eq!(info.asset.sha256, sha256_hex(b"new app image"));
    assert_eq!(info.notes, sample_notes());
    assert_eq!(info.manifest_bytes, manifest);
}

#[test]
fn up_to_date_returns_none() {
    let (server, _) = server_with(
        "0.1.0",
        b"current app image",
        None,
        UpdateTarget::LinuxAppImage,
    );
    let client = client_for(&server, "0.1.0");
    assert!(client.check().expect("check succeeds").is_none());
}

#[test]
fn older_release_returns_none() {
    let (server, _) = server_with("0.0.9", b"old app image", None, UpdateTarget::LinuxAppImage);
    let client = client_for(&server, "0.1.0");
    assert!(client.check().expect("check succeeds").is_none());
}

#[test]
fn bad_signature_is_rejected() {
    let (server, _) = server_with("0.2.0", b"new app image", None, UpdateTarget::LinuxAppImage);
    server.set("/latest.json.sig", b"invalid".to_vec());
    let client = client_for(&server, "0.1.0");
    assert!(matches!(client.check(), Err(UpdateError::Signature)));
}

#[test]
fn tampered_manifest_is_rejected() {
    let (server, mut manifest) =
        server_with("0.2.0", b"new app image", None, UpdateTarget::LinuxAppImage);
    // Flip the version after signing; the detached signature must fail.
    let position = manifest
        .windows(b"0.2.0".len())
        .position(|window| window == b"0.2.0")
        .expect("version in manifest");
    manifest[position] = b'9';
    server.set("/latest.json", manifest);

    assert!(matches!(
        client_for(&server, "0.1.0").check(),
        Err(UpdateError::Signature)
    ));
}

#[test]
fn checksum_mismatch_is_rejected() {
    let (server, _) = server_with(
        "0.2.0",
        b"new app image",
        Some(&"00".repeat(32)),
        UpdateTarget::LinuxAppImage,
    );
    let client = client_for(&server, "0.1.0");
    let info = client
        .check()
        .expect("check succeeds")
        .expect("update exists");

    let temp = tempfile::tempdir().expect("temp dir");
    let dest = temp.path().join("VRCStreamRecorder.AppImage");
    let result = client.download(&info, &dest, &mut |_, _| {});
    assert!(matches!(result, Err(UpdateError::Checksum)));
    assert!(!dest.exists(), "rejected download must not create dest");
    assert_eq!(
        std::fs::read_dir(temp.path())
            .expect("read temp dir")
            .count(),
        0,
        "temporary file must be deleted on checksum mismatch"
    );
}

#[test]
fn download_verifies_and_reports_progress() {
    let asset = b"verified app image bytes".repeat(10_000);
    let (server, _) = server_with("0.2.0", &asset, None, UpdateTarget::LinuxAppImage);
    let client = client_for(&server, "0.1.0");
    let info = client
        .check()
        .expect("check succeeds")
        .expect("update exists");

    let temp = tempfile::tempdir().expect("temp dir");
    let dest = temp
        .path()
        .join("downloads")
        .join("VRCStreamRecorder.AppImage");
    let mut calls = Vec::new();
    let path = client
        .download(&info, &dest, &mut |written, total| {
            calls.push((written, total))
        })
        .expect("download succeeds");

    assert_eq!(path, dest);
    assert_eq!(std::fs::read(&dest).expect("read download"), asset);
    assert_eq!(
        checksum_file(&dest).expect("checksum download"),
        info.asset.sha256
    );
    assert_eq!(calls.first(), Some(&(0, asset.len() as u64)));
    assert_eq!(
        calls.last(),
        Some(&(asset.len() as u64, asset.len() as u64))
    );
}

#[test]
fn missing_asset_for_target_is_rejected() {
    let (server, _) = server_with("0.2.0", b"new app image", None, UpdateTarget::Windows);
    let client = client_for(&server, "0.1.0");
    assert!(matches!(client.check(), Err(UpdateError::MissingAsset)));
}

#[test]
fn missing_manifest_is_a_network_error() {
    let server = TestServer::new();
    let client = client_for(&server, "0.1.0");
    assert!(matches!(client.check(), Err(UpdateError::Network(_))));
}

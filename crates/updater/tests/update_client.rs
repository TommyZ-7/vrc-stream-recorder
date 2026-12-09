// SPDX-License-Identifier: GPL-3.0-or-later

//! Update check/download tests against a local HTTP server. No external
//! network access is used.

use std::collections::{BTreeMap, HashMap};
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
    DEFAULT_ASSET_TIMEOUT, DEFAULT_METADATA_TIMEOUT, HttpGet, TrustedKeys, UpdateAsset,
    UpdateClient, UpdateError, UpdateManifest, UpdateTarget, UreqHttpGet, checksum_file,
    cleanup_stale_temp_files, manifest_bytes, sign_manifest,
};

const TEST_SEED: [u8; 32] = [7_u8; 32];
const ASSET_PATH: &str = "asset";
const TEST_USER_AGENT: &str = "VRCStreamRecorder/test";

#[derive(Clone)]
struct Route {
    status: u16,
    body: Vec<u8>,
}

struct TestServer {
    addr: SocketAddr,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    requests: Arc<Mutex<Vec<HashMap<String, String>>>>,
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
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let thread_routes = Arc::clone(&routes);
        let thread_requests = Arc::clone(&requests);
        let thread_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let request = read_request(&mut stream);
                        let route = request.as_ref().and_then(|(path, headers)| {
                            thread_requests
                                .lock()
                                .expect("lock test requests")
                                .push(headers.clone());
                            thread_routes
                                .lock()
                                .expect("lock test routes")
                                .get(path)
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
            requests,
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

    fn request_headers(&self) -> Vec<HashMap<String, String>> {
        self.requests.lock().expect("lock test requests").clone()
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

fn read_request(stream: &mut TcpStream) -> Option<(String, HashMap<String, String>)> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).ok()?;
    let path = request_line.split_whitespace().nth(1)?.to_owned();

    let mut headers = HashMap::new();
    let mut header = String::new();
    loop {
        header.clear();
        let read = reader.read_line(&mut header).ok()?;
        if read == 0 || header == "\r\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    Some((path, headers))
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

fn test_http() -> UreqHttpGet {
    UreqHttpGet::allow_http_for_tests(
        TEST_USER_AGENT,
        Duration::from_secs(5),
        Duration::from_secs(10),
    )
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

fn client_for_keys(server: &TestServer, current: &str, keys: TrustedKeys) -> UpdateClient {
    UpdateClient::new(
        Box::new(test_http()),
        "test/repo",
        Version::parse(current).expect("test version"),
        UpdateTarget::LinuxAppImage,
        keys,
    )
    .with_base_url(server.base_url())
}

fn client_for(server: &TestServer, current: &str) -> UpdateClient {
    client_for_keys(server, current, TrustedKeys::from_key(public_key()))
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
fn build_metadata_does_not_affect_precedence() {
    let (same, _) = server_with(
        "0.1.0+server.2",
        b"same version",
        None,
        UpdateTarget::LinuxAppImage,
    );
    assert!(
        client_for(&same, "0.1.0+local.1")
            .check()
            .expect("check succeeds")
            .is_none()
    );

    let (newer, _) = server_with(
        "0.2.0+build.7",
        b"newer version",
        None,
        UpdateTarget::LinuxAppImage,
    );
    let info = client_for(&newer, "0.1.0+build.9")
        .check()
        .expect("check succeeds")
        .expect("version precedence is newer");
    assert_eq!(info.version, Version::parse("0.2.0+build.7").unwrap());
}

#[test]
fn bad_signature_is_rejected() {
    let (server, _) = server_with("0.2.0", b"new app image", None, UpdateTarget::LinuxAppImage);
    server.set("/latest.json.sig", b"invalid".to_vec());
    let client = client_for(&server, "0.1.0");
    assert!(matches!(client.check(), Err(UpdateError::Signature)));
}

#[test]
fn wrong_key_is_rejected() {
    let (server, _) = server_with("0.2.0", b"new app image", None, UpdateTarget::LinuxAppImage);
    let other = SigningKey::from_bytes(&[8_u8; 32]).verifying_key();
    let client = client_for_keys(&server, "0.1.0", TrustedKeys::from_key(other));
    assert!(matches!(client.check(), Err(UpdateError::Signature)));
}

#[test]
fn trusted_key_set_accepts_a_signature_from_either_key() {
    let (server, _) = server_with("0.2.0", b"new app image", None, UpdateTarget::LinuxAppImage);
    let other = SigningKey::from_bytes(&[8_u8; 32]).verifying_key();
    let keys = TrustedKeys::new(vec![other, public_key()]);
    let info = client_for_keys(&server, "0.1.0", keys)
        .check()
        .expect("check succeeds")
        .expect("update exists");
    assert_eq!(info.version, Version::new(0, 2, 0));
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
fn invalid_json_after_a_valid_signature_is_a_parse_error() {
    let (server, _) = server_with("0.2.0", b"new app image", None, UpdateTarget::LinuxAppImage);
    let invalid = b"{ this is not json".to_vec();
    let signature = sign_manifest(&invalid, &signing_key());
    server.set("/latest.json", invalid);
    server.set("/latest.json.sig", signature.into_bytes());

    assert!(matches!(
        client_for(&server, "0.1.0").check(),
        Err(UpdateError::Parse(_))
    ));
}

#[test]
fn signature_is_checked_before_json_parsing() {
    let (server, _) = server_with("0.2.0", b"new app image", None, UpdateTarget::LinuxAppImage);
    server.set("/latest.json", b"{ this is not json".to_vec());
    server.set("/latest.json.sig", b"invalid".to_vec());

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
fn size_mismatch_is_rejected() {
    let (server, _) = server_with("0.2.0", b"new app image", None, UpdateTarget::LinuxAppImage);
    let client = client_for(&server, "0.1.0");
    let mut info = client
        .check()
        .expect("check succeeds")
        .expect("update exists");
    info.asset.size += 1;

    let temp = tempfile::tempdir().expect("temp dir");
    let dest = temp.path().join("VRCStreamRecorder.AppImage");
    assert!(matches!(
        client.download(&info, &dest, &mut |_, _| {}),
        Err(UpdateError::Checksum)
    ));
    assert!(!dest.exists());
}

#[test]
fn uppercase_sha256_is_accepted() {
    let asset = b"new app image";
    let uppercase = sha256_hex(asset).to_uppercase();
    let (server, _) = server_with(
        "0.2.0",
        asset,
        Some(&uppercase),
        UpdateTarget::LinuxAppImage,
    );
    let client = client_for(&server, "0.1.0");
    let info = client
        .check()
        .expect("check succeeds")
        .expect("update exists");

    let temp = tempfile::tempdir().expect("temp dir");
    let dest = temp.path().join("VRCStreamRecorder.AppImage");
    client
        .download(&info, &dest, &mut |_, _| {})
        .expect("uppercase checksum is accepted");
    assert_eq!(std::fs::read(&dest).unwrap(), asset);
}

#[test]
fn malformed_sha256_is_rejected() {
    let (server, _) = server_with(
        "0.2.0",
        b"new app image",
        Some("not-a-sha256"),
        UpdateTarget::LinuxAppImage,
    );
    let client = client_for(&server, "0.1.0");
    let info = client
        .check()
        .expect("check succeeds")
        .expect("update exists");

    let temp = tempfile::tempdir().expect("temp dir");
    let dest = temp.path().join("VRCStreamRecorder.AppImage");
    assert!(matches!(
        client.download(&info, &dest, &mut |_, _| {}),
        Err(UpdateError::Parse(_))
    ));
    assert!(!dest.exists());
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
    assert!(
        calls
            .iter()
            .any(|(written, total)| *written > 0 && *written < *total),
        "progress should be reported during the transfer: {calls:?}"
    );
}

#[test]
fn user_agent_is_sent() {
    let (server, _) = server_with("0.2.0", b"new app image", None, UpdateTarget::LinuxAppImage);
    let http = UreqHttpGet::allow_http_for_tests(
        "VRCStreamRecorder/0.1.0",
        Duration::from_secs(5),
        Duration::from_secs(10),
    );
    let client = UpdateClient::new(
        Box::new(http),
        "test/repo",
        Version::parse("0.1.0").unwrap(),
        UpdateTarget::LinuxAppImage,
        public_key(),
    )
    .with_base_url(server.base_url());
    client.check().expect("check succeeds");

    let headers = server.request_headers();
    assert!(
        headers
            .iter()
            .any(|headers| headers.get("user-agent").map(String::as_str)
                == Some("VRCStreamRecorder/0.1.0")),
        "requests did not carry the expected User-Agent: {headers:?}"
    );
}

#[test]
fn timeouts_are_configured_separately() {
    let defaults = UreqHttpGet::new("VRCStreamRecorder/test");
    assert_eq!(defaults.metadata_timeout(), DEFAULT_METADATA_TIMEOUT);
    assert_eq!(defaults.asset_timeout(), DEFAULT_ASSET_TIMEOUT);
    assert!(defaults.https_only());

    let custom = UreqHttpGet::with_timeouts(
        "VRCStreamRecorder/test",
        Duration::from_secs(3),
        Duration::from_secs(42),
    );
    assert_eq!(custom.metadata_timeout(), Duration::from_secs(3));
    assert_eq!(custom.asset_timeout(), Duration::from_secs(42));
    assert!(custom.https_only());
    assert_eq!(DEFAULT_METADATA_TIMEOUT, Duration::from_secs(120));
    assert_eq!(DEFAULT_ASSET_TIMEOUT, Duration::from_secs(30 * 60));
}

#[test]
fn production_client_rejects_plain_http() {
    let server = TestServer::new();
    let http = UreqHttpGet::new("VRCStreamRecorder/test");
    assert!(http.https_only());
    let result = http.get(&format!("{}latest.json", server.base_url()));
    assert!(matches!(result, Err(UpdateError::Network(_))));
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

#[test]
fn stale_temp_files_are_cleaned_up() {
    let temp = tempfile::tempdir().expect("temp dir");
    let stale = temp.path().join(".vrc-update-stale");
    let unrelated = temp.path().join("keep.bin");
    std::fs::write(&stale, b"partial").unwrap();
    std::fs::write(&unrelated, b"keep").unwrap();
    thread::sleep(Duration::from_millis(5));

    let removed = cleanup_stale_temp_files(temp.path(), Duration::from_millis(1)).expect("cleanup");
    assert_eq!(removed, 1);
    assert!(!stale.exists());
    assert!(unrelated.exists());
}

// SPDX-License-Identifier: GPL-3.0-or-later

//! Update checks over HTTP and the blocking `ureq` transport.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::Duration;

use semver::Version;
use sha2::{Digest, Sha256};

use crate::UpdateError;
use crate::download::{TEMP_PREFIX, copy_stream, sha256_hex};
use crate::manifest::{UpdateAsset, UpdateManifest, UpdateTarget};
use crate::sign::{TrustedKeys, default_trusted_keys};

const MANIFEST_NAME: &str = "latest.json";
const SIGNATURE_SUFFIX: &str = ".sig";
const PROGRESS_CHUNK: usize = 64 * 1024;

/// Timeout for the manifest and signature requests.
pub const DEFAULT_METADATA_TIMEOUT: Duration = Duration::from_secs(120);
/// Timeout for a release asset download.
pub const DEFAULT_ASSET_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Upper bound for an update response body or asset.
pub const MAX_ASSET_BYTES: u64 = 512 * 1024 * 1024;

/// Minimal HTTP interface so tests and the application can plug in different
/// transports.
pub trait HttpGet: Send + Sync {
    /// Fetch `url` and return the response body.
    fn get(&self, url: &str) -> Result<Vec<u8>, UpdateError>;

    /// Fetch `url` and stream the body into `writer`, calling
    /// `progress(written, total)` while transferring. `total` may be `0` when
    /// the server does not provide a content length.
    ///
    /// The default implementation buffers through [`Self::get`] and then
    /// writes in chunks. [`UreqHttpGet`] overrides it with a real streaming
    /// reader.
    fn get_to_writer(
        &self,
        url: &str,
        writer: &mut dyn Write,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<u64, UpdateError> {
        let bytes = self.get(url)?;
        if bytes.len() as u64 > MAX_ASSET_BYTES {
            return Err(UpdateError::Network(format!(
                "response exceeds the {MAX_ASSET_BYTES} byte limit"
            )));
        }
        let total = bytes.len() as u64;
        let mut cursor = bytes.as_slice();
        copy_stream(&mut cursor, writer, total, progress)
    }
}

/// Blocking HTTP implementation backed by `ureq` with rustls and the ring
/// crypto provider.
#[derive(Clone)]
pub struct UreqHttpGet {
    metadata_agent: ureq::Agent,
    asset_agent: ureq::Agent,
    metadata_timeout: Duration,
    asset_timeout: Duration,
    https_only: bool,
}

impl UreqHttpGet {
    /// Build a production client: HTTPS-only, metadata timeout 120 seconds,
    /// asset timeout 30 minutes, and the supplied User-Agent.
    #[must_use]
    pub fn new(user_agent: impl Into<String>) -> Self {
        Self::build(
            user_agent.into(),
            DEFAULT_METADATA_TIMEOUT,
            DEFAULT_ASSET_TIMEOUT,
            true,
        )
    }

    /// Build a production client with explicit metadata and asset timeouts.
    #[must_use]
    pub fn with_timeouts(
        user_agent: impl Into<String>,
        metadata_timeout: Duration,
        asset_timeout: Duration,
    ) -> Self {
        Self::build(user_agent.into(), metadata_timeout, asset_timeout, true)
    }

    /// Build a client that allows plain HTTP. Intended only for local
    /// integration tests; production code must use [`Self::new`].
    #[doc(hidden)]
    #[must_use]
    pub fn allow_http_for_tests(
        user_agent: impl Into<String>,
        metadata_timeout: Duration,
        asset_timeout: Duration,
    ) -> Self {
        Self::build(user_agent.into(), metadata_timeout, asset_timeout, false)
    }

    fn build(
        user_agent: String,
        metadata_timeout: Duration,
        asset_timeout: Duration,
        https_only: bool,
    ) -> Self {
        install_crypto_provider();
        Self {
            metadata_agent: build_agent(&user_agent, metadata_timeout, https_only),
            asset_agent: build_agent(&user_agent, asset_timeout, https_only),
            metadata_timeout,
            asset_timeout,
            https_only,
        }
    }

    /// Metadata request timeout.
    #[must_use]
    pub fn metadata_timeout(&self) -> Duration {
        self.metadata_timeout
    }

    /// Asset download timeout.
    #[must_use]
    pub fn asset_timeout(&self) -> Duration {
        self.asset_timeout
    }

    /// Whether plain HTTP requests are rejected.
    #[must_use]
    pub fn https_only(&self) -> bool {
        self.https_only
    }
}

fn build_agent(user_agent: &str, timeout: Duration, https_only: bool) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .timeout_recv_body(Some(timeout))
        .user_agent(user_agent.to_owned())
        .https_only(https_only)
        .build()
        .into()
}

#[allow(deprecated)]
fn install_crypto_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        // Another crate may have installed a provider already; that is fine.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

impl HttpGet for UreqHttpGet {
    fn get(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
        let mut response = self.metadata_agent.get(url).call().map_err(network_error)?;
        response
            .body_mut()
            .with_config()
            .limit(MAX_ASSET_BYTES)
            .read_to_vec()
            .map_err(network_error)
    }

    fn get_to_writer(
        &self,
        url: &str,
        writer: &mut dyn Write,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<u64, UpdateError> {
        let mut response = self.asset_agent.get(url).call().map_err(network_error)?;
        let total = response.body().content_length().unwrap_or(0);
        let mut reader = response
            .body_mut()
            .with_config()
            .limit(MAX_ASSET_BYTES)
            .reader();

        let mut buffer = [0_u8; PROGRESS_CHUNK];
        let mut written = 0_u64;
        progress(0, total);
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    writer.write_all(&buffer[..read])?;
                    written += read as u64;
                    progress(written, total);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(UpdateError::Network(err.to_string())),
            }
        }
        Ok(written)
    }
}

fn network_error(err: impl std::fmt::Display) -> UpdateError {
    UpdateError::Network(err.to_string())
}

/// A newer release that has a valid signature and an asset for this target.
#[derive(Debug, Clone)]
pub struct UpdateInfo {
    /// Version from the signed manifest.
    pub version: Version,
    /// Release notes from the signed manifest.
    pub notes: BTreeMap<String, String>,
    /// The artifact selected for the client's target.
    pub asset: UpdateAsset,
    /// Exact manifest bytes covered by the signature.
    pub manifest_bytes: Vec<u8>,
}

/// Checks GitHub releases and downloads verified update artifacts.
pub struct UpdateClient {
    /// HTTP transport.
    pub http: Box<dyn HttpGet>,
    /// GitHub repository, for example `TommyZ-7/vrc-stream-recorder`.
    pub repo: String,
    /// Version of the running application.
    pub current_version: Version,
    /// Package format the running application can apply.
    pub target: UpdateTarget,
    /// Trusted keys; a signature from any of them is accepted.
    pub trusted_keys: TrustedKeys,
    base_url: String,
}

impl UpdateClient {
    /// Build a client that reads `latest.json` from GitHub's `releases/latest`
    /// download URL for `repo`.
    ///
    /// `trusted_keys` accepts either a single [`ed25519_dalek::VerifyingKey`]
    /// or a [`TrustedKeys`] set (for key rotation).
    #[must_use]
    pub fn new<K: Into<TrustedKeys>>(
        http: Box<dyn HttpGet>,
        repo: impl Into<String>,
        current_version: Version,
        target: UpdateTarget,
        trusted_keys: K,
    ) -> Self {
        let repo = repo.into();
        let base_url = format!("https://github.com/{repo}/releases/latest/download");
        Self {
            http,
            repo,
            current_version,
            target,
            trusted_keys: trusted_keys.into(),
            base_url,
        }
    }

    /// Build a client using [`UreqHttpGet`] with a
    /// `VRCStreamRecorder/<version>` User-Agent.
    #[must_use]
    pub fn with_ureq<K: Into<TrustedKeys>>(
        repo: impl Into<String>,
        current_version: Version,
        target: UpdateTarget,
        trusted_keys: K,
    ) -> Self {
        let user_agent = format!("VRCStreamRecorder/{current_version}");
        Self::new(
            Box::new(UreqHttpGet::new(user_agent)),
            repo,
            current_version,
            target,
            trusted_keys,
        )
    }

    /// Build a client using [`UreqHttpGet`] and the build-time trusted keys.
    pub fn with_default_keys(
        repo: impl Into<String>,
        current_version: Version,
        target: UpdateTarget,
    ) -> Result<Self, UpdateError> {
        Ok(Self::with_ureq(
            repo,
            current_version,
            target,
            default_trusted_keys()?,
        ))
    }

    /// Replace the release download base URL. Tests point this at a local
    /// server; production code keeps the GitHub URL.
    #[must_use]
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_owned();
        self
    }

    /// URL of the signed manifest.
    #[must_use]
    pub fn manifest_url(&self) -> String {
        format!("{}/{MANIFEST_NAME}", self.base_url)
    }

    /// URL of the detached signature.
    #[must_use]
    pub fn signature_url(&self) -> String {
        format!("{}{SIGNATURE_SUFFIX}", self.manifest_url())
    }

    /// Check the latest release.
    ///
    /// The signature is verified over the exact downloaded manifest bytes
    /// before the manifest is parsed. Returns `Ok(None)` only when the latest
    /// SemVer precedence is not newer than [`Self::current_version`]. Build
    /// metadata does not affect precedence.
    pub fn check(&self) -> Result<Option<UpdateInfo>, UpdateError> {
        let manifest_bytes = self.http.get(&self.manifest_url())?;
        let signature_bytes = self.http.get(&self.signature_url())?;
        let signature =
            std::str::from_utf8(&signature_bytes).map_err(|_| UpdateError::Signature)?;
        self.trusted_keys
            .verify(&manifest_bytes, signature)
            .map_err(|err| match err {
                UpdateError::MissingPublicKey => err,
                _ => UpdateError::Signature,
            })?;

        let manifest: UpdateManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|err| UpdateError::Parse(format!("latest.json: {err}")))?;
        let version = Version::parse(&manifest.version)
            .map_err(|err| UpdateError::Parse(format!("latest.json version: {err}")))?;
        if version.cmp_precedence(&self.current_version) != Ordering::Greater {
            return Ok(None);
        }

        let asset = manifest.asset_for(self.target)?.clone();
        Ok(Some(UpdateInfo {
            version,
            notes: manifest.notes,
            asset,
            manifest_bytes,
        }))
    }

    /// Download and verify the artifact for `info`, writing it to `dest`.
    ///
    /// The response is streamed into a temporary file next to `dest`; SHA-256
    /// and size are checked before the file is persisted. A failed or truncated
    /// download never replaces a good installer, and the temporary file is
    /// removed on mismatch. `progress` is called with `(written, total)` while
    /// the transfer is in progress.
    pub fn download(
        &self,
        info: &UpdateInfo,
        dest: &Path,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<PathBuf, UpdateError> {
        let expected_sha256 = normalize_sha256(&info.asset.sha256)?;

        let parent = match dest.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        std::fs::create_dir_all(parent)?;

        let mut temp = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .tempfile_in(parent)?;
        let (written, actual_sha256) = {
            let mut sink = HashingWriter {
                inner: &mut temp,
                hasher: Sha256::new(),
                written: 0,
            };
            let transferred = self
                .http
                .get_to_writer(&info.asset.url, &mut sink, progress)?;
            if transferred != sink.written {
                return Err(UpdateError::Parse(format!(
                    "downloaded {transferred} bytes but wrote {}",
                    sink.written
                )));
            }
            (sink.written, sha256_hex(&sink.hasher.finalize()))
        };
        temp.flush()?;
        sync_all(temp.as_file())?;

        if written != info.asset.size || actual_sha256 != expected_sha256 {
            // Dropping `temp` removes the verified-bad file.
            return Err(UpdateError::Checksum);
        }

        temp.persist(dest)
            .map_err(|err| UpdateError::Io(err.error))?;
        Ok(dest.to_path_buf())
    }
}

struct HashingWriter<'a> {
    inner: &'a mut dyn Write,
    hasher: Sha256,
    written: u64,
}

impl Write for HashingWriter<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.written.saturating_add(buffer.len() as u64) > MAX_ASSET_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "update asset exceeds the 512 MiB limit",
            ));
        }
        let written = self.inner.write(buffer)?;
        self.hasher.update(&buffer[..written]);
        self.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn normalize_sha256(value: &str) -> Result<String, UpdateError> {
    if value.len() != 64 || !value.as_bytes().iter().all(u8::is_ascii_hexdigit) {
        return Err(UpdateError::Parse(
            "asset sha256 must be 64 hexadecimal characters".to_owned(),
        ));
    }
    Ok(value.to_ascii_lowercase())
}

fn sync_all(file: &std::fs::File) -> io::Result<()> {
    loop {
        match file.sync_all() {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

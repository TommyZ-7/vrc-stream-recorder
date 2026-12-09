// SPDX-License-Identifier: GPL-3.0-or-later

//! Update checks over HTTP and the blocking `ureq` transport.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ed25519_dalek::VerifyingKey;
use semver::Version;
use sha2::{Digest, Sha256};

use crate::UpdateError;
use crate::download::sha256_hex;
use crate::manifest::{UpdateAsset, UpdateManifest, UpdateTarget};
use crate::sign::verify_manifest;

const MANIFEST_NAME: &str = "latest.json";
const SIGNATURE_SUFFIX: &str = ".sig";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
/// Upper bound for a response body. Release assets are much smaller, but the
/// whole artifact is downloaded through [`HttpGet::get`].
const MAX_BODY_BYTES: u64 = 512 * 1024 * 1024;
const PROGRESS_CHUNK: usize = 64 * 1024;

/// Minimal HTTP GET interface so tests and the application can plug in
/// different transports.
pub trait HttpGet: Send + Sync {
    /// Fetch `url` and return the response body.
    fn get(&self, url: &str) -> Result<Vec<u8>, UpdateError>;
}

/// Blocking HTTP GET implementation backed by `ureq` with rustls.
#[derive(Clone)]
pub struct UreqHttpGet {
    agent: ureq::Agent,
}

impl UreqHttpGet {
    /// Build a client with a global timeout and the supplied User-Agent.
    #[must_use]
    pub fn new(user_agent: impl Into<String>) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(DEFAULT_TIMEOUT))
            .user_agent(user_agent.into())
            .build();
        Self {
            agent: config.into(),
        }
    }
}

impl HttpGet for UreqHttpGet {
    fn get(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
        let mut response = self
            .agent
            .get(url)
            .call()
            .map_err(|err| UpdateError::Network(err.to_string()))?;
        response
            .body_mut()
            .with_config()
            .limit(MAX_BODY_BYTES)
            .read_to_vec()
            .map_err(|err| UpdateError::Network(err.to_string()))
    }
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
    /// Key used to verify `latest.json.sig`.
    pub public_key: VerifyingKey,
    base_url: String,
}

impl UpdateClient {
    /// Build a client that reads `latest.json` from GitHub's `releases/latest`
    /// download URL for `repo`.
    #[must_use]
    pub fn new(
        http: Box<dyn HttpGet>,
        repo: impl Into<String>,
        current_version: Version,
        target: UpdateTarget,
        public_key: VerifyingKey,
    ) -> Self {
        let repo = repo.into();
        let base_url = format!("https://github.com/{repo}/releases/latest/download");
        Self {
            http,
            repo,
            current_version,
            target,
            public_key,
            base_url,
        }
    }

    /// Build a client using [`UreqHttpGet`] with a
    /// `VRCStreamRecorder/<version>` User-Agent.
    #[must_use]
    pub fn with_ureq(
        repo: impl Into<String>,
        current_version: Version,
        target: UpdateTarget,
        public_key: VerifyingKey,
    ) -> Self {
        let user_agent = format!("VRCStreamRecorder/{current_version}");
        Self::new(
            Box::new(UreqHttpGet::new(user_agent)),
            repo,
            current_version,
            target,
            public_key,
        )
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
    /// before the manifest is parsed. Returns `Ok(None)` when the latest
    /// version is not newer than [`Self::current_version`].
    pub fn check(&self) -> Result<Option<UpdateInfo>, UpdateError> {
        let manifest_bytes = self.http.get(&self.manifest_url())?;
        let signature_bytes = self.http.get(&self.signature_url())?;
        let signature =
            std::str::from_utf8(&signature_bytes).map_err(|_| UpdateError::Signature)?;
        verify_manifest(&manifest_bytes, signature, &self.public_key)?;

        let manifest: UpdateManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|err| UpdateError::Parse(format!("latest.json: {err}")))?;
        let version = Version::parse(&manifest.version)
            .map_err(|err| UpdateError::Parse(format!("latest.json version: {err}")))?;
        if version <= self.current_version {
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
    /// The file is written to a temporary file next to `dest` so a failed or
    /// truncated download never replaces a good installer. The temporary file
    /// is removed on checksum or size mismatch. `progress` is called with
    /// `(written, total)` while the bytes are written.
    pub fn download(
        &self,
        info: &UpdateInfo,
        dest: &Path,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<PathBuf, UpdateError> {
        let bytes = self.http.get(&info.asset.url)?;
        let total = info.asset.size;
        progress(0, total);

        let parent = match dest.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        std::fs::create_dir_all(parent)?;

        let mut temp = tempfile::Builder::new()
            .prefix(".vrc-update-")
            .tempfile_in(parent)?;
        let mut hasher = Sha256::new();
        let mut written = 0_u64;
        for chunk in bytes.chunks(PROGRESS_CHUNK) {
            std::io::Write::write_all(&mut temp, chunk)?;
            hasher.update(chunk);
            written += chunk.len() as u64;
            progress(written, total);
        }
        std::io::Write::flush(&mut temp)?;

        let actual = sha256_hex(&hasher.finalize());
        if written != total || !actual.eq_ignore_ascii_case(&info.asset.sha256) {
            // Dropping `temp` removes the verified-bad file.
            return Err(UpdateError::Checksum);
        }

        temp.persist(dest)
            .map_err(|err| UpdateError::Io(err.error))?;
        Ok(dest.to_path_buf())
    }
}

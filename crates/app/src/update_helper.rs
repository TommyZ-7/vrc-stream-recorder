// SPDX-License-Identifier: GPL-3.0-or-later

//! Portable tar.gz update helper.
//!
//! The running application starts itself with `--apply-update` just before it
//! exits. This helper waits for the old process, extracts the archive to a
//! temporary directory next to the installation, replaces the install files,
//! and starts the new launcher. It deliberately does not initialize GStreamer
//! or any platform service.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::shell::ApplyUpdateArgs;

/// Maximum time the helper waits for the old process to exit.
const WAIT_TIMEOUT: Duration = Duration::from_secs(120);
/// Polling interval while waiting for the old process.
const WAIT_POLL: Duration = Duration::from_millis(100);

/// Run the helper described by `args`.
pub fn run(args: &ApplyUpdateArgs) -> Result<(), String> {
    let result = run_inner(args);
    // The downloaded archive is always consumed by the helper, on success or
    // failure, so a failed attempt does not leave a large stale file behind.
    let _ = fs::remove_file(&args.archive);
    result
}

fn run_inner(args: &ApplyUpdateArgs) -> Result<(), String> {
    wait_for_pid_exit(args.wait_pid, WAIT_TIMEOUT)?;

    let target = &args.target;
    let parent = target
        .parent()
        .ok_or_else(|| format!("install directory {} has no parent", target.display()))?;
    fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;

    let temp = tempfile::Builder::new()
        .prefix(".vrc-update-extract-")
        .tempdir_in(parent)
        .map_err(|err| format!("create extraction directory: {err}"))?;
    extract_archive(&args.archive, temp.path())?;
    replace_tree(temp.path(), target)?;

    let launcher = target.join("vrc-stream-recorder");
    let executable = if launcher.exists() {
        launcher
    } else {
        target.join("usr/bin/vrc-stream-recorder")
    };
    Command::new(&executable)
        .spawn()
        .map(|_child| ())
        .map_err(|err| format!("restart {}: {err}", executable.display()))
}

/// Wait until `pid` no longer exists, or fail after `timeout`.
pub fn wait_for_pid_exit(pid: u32, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    while pid_exists(pid) {
        if Instant::now() >= deadline {
            return Err(format!(
                "process {pid} did not exit within {} seconds",
                timeout.as_secs()
            ));
        }
        std::thread::sleep(WAIT_POLL);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn pid_exists(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(not(target_os = "linux"))]
fn pid_exists(_pid: u32) -> bool {
    false
}

/// Extract a tar.gz archive, dropping its single top-level directory.
pub fn extract_archive(archive: &Path, dest: &Path) -> Result<(), String> {
    let file =
        fs::File::open(archive).map_err(|err| format!("open {}: {err}", archive.display()))?;
    let decoder = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|err| format!("read archive: {err}"))?;

    for entry in entries {
        let mut entry = entry.map_err(|err| format!("read archive entry: {err}"))?;
        let path = entry
            .path()
            .map_err(|err| format!("archive entry path: {err}"))?
            .into_owned();
        let Some(relative) = strip_archive_root(&path) else {
            continue;
        };
        let destination = dest.join(&relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("create {}: {err}", parent.display()))?;
        }
        entry
            .unpack(&destination)
            .map_err(|err| format!("extract {}: {err}", destination.display()))?;
    }
    Ok(())
}

/// Remove the package's leading directory from an archive path.
fn strip_archive_root(path: &Path) -> Option<PathBuf> {
    let mut components = path.components();
    match components.next() {
        Some(Component::Normal(_)) => {}
        _ => return None,
    }
    let relative: PathBuf = components.collect();
    if relative.as_os_str().is_empty() {
        return None;
    }
    if relative
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    Some(relative)
}

/// Copy every file from `source` over `target`, creating directories.
fn replace_tree(source: &Path, target: &Path) -> Result<(), String> {
    fs::create_dir_all(target).map_err(|err| format!("create {}: {err}", target.display()))?;
    for entry in fs::read_dir(source).map_err(|err| format!("read {}: {err}", source.display()))? {
        let entry = entry.map_err(|err| format!("read {}: {err}", source.display()))?;
        let path = entry.path();
        let destination = target.join(entry.file_name());
        let metadata = entry
            .metadata()
            .map_err(|err| format!("stat {}: {err}", path.display()))?;

        if metadata.is_dir() {
            replace_tree(&path, &destination)?;
        } else if metadata.is_file() {
            fs::copy(&path, &destination)
                .map_err(|err| format!("copy {}: {err}", destination.display()))?;
            fs::set_permissions(&destination, metadata.permissions())
                .map_err(|err| format!("chmod {}: {err}", destination.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn sample_archive(path: &Path) {
        let file = fs::File::create(path).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);

        let payload = b"#!/bin/sh\necho new\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(
                &mut header,
                "VRCStreamRecorder/usr/bin/vrc-stream-recorder",
                &payload[..],
            )
            .unwrap();

        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "VRCStreamRecorder/README.md", &b"doc"[..])
            .unwrap();

        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap().flush().unwrap();
    }

    #[test]
    fn extraction_strips_the_top_level_directory() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("update.tar.gz");
        sample_archive(&archive);
        let dest = temp.path().join("extract");
        extract_archive(&archive, &dest).unwrap();

        assert_eq!(
            fs::read(dest.join("usr/bin/vrc-stream-recorder")).unwrap(),
            b"#!/bin/sh\necho new\n"
        );
        assert_eq!(fs::read(dest.join("README.md")).unwrap(), b"doc");
        assert!(!dest.join("VRCStreamRecorder").exists());
    }

    #[test]
    fn replace_tree_overwrites_files_and_keeps_existing_ones() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        fs::create_dir_all(source.join("usr/bin")).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(source.join("usr/bin/app"), b"new").unwrap();
        fs::write(target.join("keep.txt"), b"keep").unwrap();

        replace_tree(&source, &target).unwrap();

        assert_eq!(fs::read(target.join("usr/bin/app")).unwrap(), b"new");
        assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"keep");
    }

    #[test]
    fn archive_root_stripping_rejects_absolute_and_parent_paths() {
        assert_eq!(
            strip_archive_root(Path::new("VRCStreamRecorder/usr/bin/app")),
            Some(PathBuf::from("usr/bin/app"))
        );
        assert_eq!(strip_archive_root(Path::new("VRCStreamRecorder")), None);
        assert_eq!(strip_archive_root(Path::new("/etc/passwd")), None);
        assert_eq!(
            strip_archive_root(Path::new("VRCStreamRecorder/../../escape")),
            None
        );
    }
}

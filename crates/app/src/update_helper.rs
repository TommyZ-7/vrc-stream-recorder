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
///
/// The archive is removed only after the new tree is in place and the launcher
/// has been started. On failure it is kept so the user can retry the helper or
/// apply the archive manually; the returned error includes its path.
pub fn run(args: &ApplyUpdateArgs) -> Result<(), String> {
    match run_inner(args) {
        Ok(()) => {
            if let Err(err) = fs::remove_file(&args.archive) {
                log::warn!(
                    "could not remove downloaded update {}: {err}",
                    args.archive.display()
                );
            }
            Ok(())
        }
        Err(err) => Err(format!(
            "{err}; downloaded update kept at {}",
            args.archive.display()
        )),
    }
}

fn run_inner(args: &ApplyUpdateArgs) -> Result<(), String> {
    wait_for_pids(&args.wait_pids, WAIT_TIMEOUT)?;

    let target = &args.target;
    let parent = target
        .parent()
        .ok_or_else(|| format!("install directory {} has no parent", target.display()))?;
    fs::create_dir_all(parent).map_err(|err| format!("create {}: {err}", parent.display()))?;

    recover_interrupted(target)?;

    let temp = tempfile::Builder::new()
        .prefix(".vrc-update-extract-")
        .tempdir_in(parent)
        .map_err(|err| format!("create extraction directory: {err}"))?;
    extract_archive(&args.archive, temp.path())?;
    swap_into_place(temp.path(), target)?;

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

/// Wait until every PID in `pids` no longer exists, using one overall
/// deadline, or fail listing the processes still alive.
pub fn wait_for_pids(pids: &[u32], timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        let alive: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| pid_exists(*pid))
            .collect();
        if alive.is_empty() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let list = alive
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "process(es) {list} did not exit within {} seconds",
                timeout.as_secs()
            ));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(WAIT_POLL.min(remaining));
    }
}

/// Wait until one `pid` no longer exists, or fail after `timeout`.
pub fn wait_for_pid_exit(pid: u32, timeout: Duration) -> Result<(), String> {
    wait_for_pids(&[pid], timeout)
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

/// Path of the previous installation kept during the atomic directory swap.
fn backup_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_os_string();
    name.push(".old");
    PathBuf::from(name)
}

/// Remove a file, symlink, or directory tree without following symlinks.
fn remove_path(path: &Path) -> Result<(), String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|err| format!("stat {}: {err}", path.display()))?;
    if metadata.is_dir() {
        fs::remove_dir_all(path).map_err(|err| format!("remove {}: {err}", path.display()))
    } else {
        fs::remove_file(path).map_err(|err| format!("remove {}: {err}", path.display()))
    }
}

/// Finish an interrupted swap before extracting a new update.
///
/// A missing target with a `.old` sibling means the process stopped after
/// moving the old tree aside but before moving the new tree into place, so the
/// old tree is restored. An existing target with a `.old` sibling means the
/// swap completed and only backup cleanup was interrupted, so the backup is
/// removed.
fn recover_interrupted(target: &Path) -> Result<(), String> {
    let backup = backup_path(target);
    if !backup.exists() {
        return Ok(());
    }
    if target.exists() {
        remove_path(&backup)
    } else {
        fs::rename(&backup, target).map_err(|err| {
            format!(
                "restore interrupted update backup {} to {}: {err}",
                backup.display(),
                target.display()
            )
        })
    }
}

/// Replace `target` with the fully extracted staging tree.
///
/// The old tree is renamed to `<target>.old`, the staging tree is renamed into
/// place, and the backup is removed. Both renames happen in the same parent
/// directory, so each one is atomic. If the second rename fails, the first is
/// rolled back. A failure after the swap leaves the new tree usable and keeps
/// the `.old` backup for the next recovery attempt.
fn swap_into_place(staging: &Path, target: &Path) -> Result<(), String> {
    let backup = backup_path(target);
    if backup.exists() {
        remove_path(&backup)?;
    }

    let had_target = target.exists();
    if had_target {
        fs::rename(target, &backup).map_err(|err| {
            format!(
                "move previous installation {} to {}: {err}",
                target.display(),
                backup.display()
            )
        })?;
    }

    if let Err(err) = fs::rename(staging, target) {
        if had_target {
            match fs::rename(&backup, target) {
                Ok(()) => {
                    return Err(format!(
                        "move extracted update into {}: {err}; previous installation restored",
                        target.display()
                    ));
                }
                Err(rollback) => {
                    return Err(format!(
                        "move extracted update into {}: {err}; restoring {} failed: {rollback}; previous installation kept at {}",
                        target.display(),
                        target.display(),
                        backup.display()
                    ));
                }
            }
        }
        return Err(format!(
            "move extracted update into {}: {err}",
            target.display()
        ));
    }

    if had_target {
        if let Err(err) = remove_path(&backup) {
            log::warn!(
                "update succeeded but backup {} could not be removed: {err}",
                backup.display()
            );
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

        let payload = b"#!/bin/sh\n: > \"$(dirname \"$0\")/../../launched\"\n";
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

    #[cfg(target_os = "linux")]
    fn finished_pid() -> u32 {
        let mut child = Command::new("sh").arg("-c").arg("exit 0").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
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
            b"#!/bin/sh\n: > \"$(dirname \"$0\")/../../launched\"\n"
        );
        assert_eq!(fs::read(dest.join("README.md")).unwrap(), b"doc");
        assert!(!dest.join("VRCStreamRecorder").exists());
    }

    #[test]
    fn swap_replaces_the_whole_tree_and_removes_stale_files() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        fs::create_dir_all(source.join("usr/bin")).unwrap();
        fs::create_dir_all(source.join("plugins")).unwrap();
        fs::create_dir_all(target.join("usr/bin")).unwrap();
        fs::create_dir_all(target.join("plugins")).unwrap();
        fs::write(source.join("usr/bin/app"), b"new").unwrap();
        fs::write(source.join("plugins/new.dll"), b"new plugin").unwrap();
        fs::write(target.join("usr/bin/app"), b"old").unwrap();
        fs::write(target.join("plugins/stale.dll"), b"stale plugin").unwrap();
        let config = temp.path().join("config.toml");
        fs::write(&config, b"user config").unwrap();

        swap_into_place(&source, &target).unwrap();

        assert_eq!(fs::read(target.join("usr/bin/app")).unwrap(), b"new");
        assert_eq!(
            fs::read(target.join("plugins/new.dll")).unwrap(),
            b"new plugin"
        );
        assert!(
            !target.join("plugins/stale.dll").exists(),
            "files absent from the new tree must not survive the update"
        );
        assert!(!backup_path(&target).exists());
        assert_eq!(fs::read(&config).unwrap(), b"user config");
    }

    #[test]
    fn swap_rolls_back_when_the_staging_tree_cannot_be_moved() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("missing-source");
        let target = temp.path().join("target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("app"), b"old").unwrap();

        let error = swap_into_place(&source, &target).unwrap_err();

        assert!(error.contains("previous installation restored"), "{error}");
        assert_eq!(fs::read(target.join("app")).unwrap(), b"old");
        assert!(!backup_path(&target).exists());
    }

    #[test]
    fn recovery_restores_the_old_tree_after_an_interrupted_swap() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let backup = backup_path(&target);
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join("app"), b"old").unwrap();

        recover_interrupted(&target).unwrap();

        assert_eq!(fs::read(target.join("app")).unwrap(), b"old");
        assert!(!backup.exists());
    }

    #[test]
    fn recovery_removes_a_stale_backup_after_a_completed_swap() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let backup = backup_path(&target);
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&backup).unwrap();
        fs::write(target.join("app"), b"new").unwrap();
        fs::write(backup.join("app"), b"old").unwrap();

        recover_interrupted(&target).unwrap();

        assert_eq!(fs::read(target.join("app")).unwrap(), b"new");
        assert!(!backup.exists());
    }

    #[test]
    fn failed_helper_keeps_the_archive_for_a_manual_retry() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("broken.tar.gz");
        fs::write(&archive, b"not a gzip archive").unwrap();
        let target = temp.path().join("target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("app"), b"old").unwrap();
        let args = crate::shell::ApplyUpdateArgs {
            archive: archive.clone(),
            target: target.clone(),
            wait_pids: vec![u32::MAX],
        };

        let error = run(&args).unwrap_err();

        assert!(
            error.contains(&archive.display().to_string()),
            "error must report the kept archive: {error}"
        );
        assert!(archive.exists(), "failed extraction must keep the archive");
        assert_eq!(fs::read(target.join("app")).unwrap(), b"old");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn successful_helper_swaps_the_tree_and_removes_the_archive() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("update.tar.gz");
        sample_archive(&archive);
        let target = temp.path().join("target");
        fs::create_dir_all(target.join("plugins")).unwrap();
        fs::write(target.join("plugins/stale.dll"), b"stale").unwrap();
        let args = crate::shell::ApplyUpdateArgs {
            archive: archive.clone(),
            target: target.clone(),
            wait_pids: vec![finished_pid()],
        };

        run(&args).unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !target.join("launched").exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            target.join("launched").exists(),
            "the helper did not start the new launcher"
        );
        assert_eq!(
            fs::read(target.join("usr/bin/vrc-stream-recorder")).unwrap(),
            b"#!/bin/sh\n: > \"$(dirname \"$0\")/../../launched\"\n"
        );
        assert!(!target.join("plugins/stale.dll").exists());
        assert!(!backup_path(&target).exists());
        assert!(!archive.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wait_for_pids_accepts_multiple_processes_with_one_overall_deadline() {
        use std::process::{Command, Stdio};
        use std::time::Instant;

        let mut first = Command::new("sh")
            .args(["-c", "sleep 0.2"])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut second = Command::new("sh")
            .args(["-c", "sleep 0.5"])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let pids = [first.id(), second.id()];
        // Reap in background threads so the PIDs disappear from /proc instead
        // of lingering as zombies owned by the test process.
        let reap_first = std::thread::spawn(move || {
            let _ = first.wait();
        });
        let reap_second = std::thread::spawn(move || {
            let _ = second.wait();
        });
        wait_for_pids(&pids, Duration::from_secs(3)).unwrap();
        reap_first.join().unwrap();
        reap_second.join().unwrap();

        let mut stuck_a = Command::new("sh")
            .args(["-c", "sleep 5"])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut stuck_b = Command::new("sh")
            .args(["-c", "sleep 5"])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let started = Instant::now();
        let error = wait_for_pids(
            &[stuck_a.id(), stuck_b.id()],
            Duration::from_millis(250),
        )
        .unwrap_err();
        let elapsed = started.elapsed();
        let _ = stuck_a.kill();
        let _ = stuck_b.kill();
        let _ = stuck_a.wait();
        let _ = stuck_b.wait();
        assert!(error.contains(&stuck_a.id().to_string()));
        assert!(error.contains(&stuck_b.id().to_string()));
        assert!(
            elapsed < Duration::from_millis(700),
            "timeout must be one overall deadline, took {elapsed:?}"
        );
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

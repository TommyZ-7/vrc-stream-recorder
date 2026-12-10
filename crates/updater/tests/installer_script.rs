// SPDX-License-Identifier: GPL-3.0-or-later

//! Static checks for the Inno Setup script used by Windows updates.
//!
//! The installer is not executed here; `scripts/test-installer.ps1` performs
//! the runtime smoke test on Windows.

const INSTALLER: &str = include_str!("../../../packaging/windows/installer.iss");

fn section(name: &str) -> String {
    let mut selected = String::new();
    let mut inside = false;
    for line in INSTALLER.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            inside = trimmed.eq_ignore_ascii_case(name);
            continue;
        }
        if inside {
            selected.push_str(line);
            selected.push('\n');
        }
    }
    selected
}

#[test]
fn every_run_entry_relaunches_after_a_silent_install() {
    let run = section("[Run]");
    let entries: Vec<&str> = run
        .lines()
        .filter(|line| !line.trim_start().starts_with(';'))
        .collect();
    assert!(
        entries.iter().all(|line| !line.contains("skipifsilent")),
        "a silent update must still relaunch the application:\n{run}"
    );

    let silent = entries
        .iter()
        .copied()
        .find(|line| line.contains("--autostart"))
        .expect("silent relaunch entry");
    assert!(silent.contains("WizardSilent"), "{silent}");
    assert!(silent.contains("nowait"), "{silent}");

    let interactive = entries
        .iter()
        .copied()
        .find(|line| line.contains("not WizardSilent"))
        .expect("interactive launch entry");
    assert!(interactive.contains("postinstall"), "{interactive}");
    assert!(
        interactive.contains("vrc-stream-recorder.exe"),
        "{interactive}"
    );
}

#[test]
fn setup_does_not_close_or_restart_applications_implicitly() {
    let setup = section("[Setup]");
    assert!(
        setup.contains("CloseApplications=no"),
        "interactive installs must not close the running app implicitly:\n{setup}"
    );
    assert!(
        setup.contains("RestartApplications=no"),
        "the [Run] entries own the relaunch:\n{setup}"
    );
}

#[test]
fn installer_keeps_the_autostart_registry_task() {
    let registry = section("[Registry]");
    assert!(registry.contains("VRCStreamRecorder"), "{registry}");
    assert!(registry.contains("uninsdeletevalue"), "{registry}");
    assert!(registry.contains("Tasks: autostart"), "{registry}");
}

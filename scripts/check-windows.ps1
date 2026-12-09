#!/usr/bin/env pwsh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Windows compile/test/environment checks for VRC Stream Recorder.
#
# This script is automated evidence only. It does not claim Spout2 shared
# texture, AMF, WASAPI, tray, OSC, autostart, or installer acceptance; those
# are manual checks on the AMD Windows 11 machine.
#
# Usage:
#   pwsh -File scripts/check-windows.ps1
#   pwsh -File scripts/check-windows.ps1 -SkipTests
#   pwsh -File scripts/check-windows.ps1 -SkipCheck
#   pwsh -File scripts/check-windows.ps1 -PluginDir C:\path\to\gstspout2
#
# Exit code 0 means every selected automated step passed.

[CmdletBinding()]
param(
    # Skip the cargo test steps. fmt, clippy, and compile checks still run.
    [switch]$SkipTests,

    # Skip the built-binary `--check` step.
    [switch]$SkipCheck,

    # Directory containing gstspout2.dll. When omitted, target\debug or
    # target\release is detected, and the plugin is built if neither exists.
    [string]$PluginDir
)

$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Push-Location $repoRoot

function Invoke-Checked {
    param(
        [Parameter(Mandatory = $true)][string]$Name,
        [Parameter(Mandatory = $true)][scriptblock]$Command
    )

    Write-Host "==> $Name"
    & $Command
    if ($LASTEXITCODE -ne 0) {
        throw "$Name failed with exit code $LASTEXITCODE"
    }
}

function Find-PluginDir {
    foreach ($profile in @('debug', 'release')) {
        $candidate = Join-Path $repoRoot "target\$profile"
        if (Test-Path (Join-Path $candidate 'gstspout2.dll')) {
            return $candidate
        }
    }
    return $null
}

function Resolve-PluginDir {
    if ($PluginDir) {
        $resolved = (Resolve-Path $PluginDir).Path
        if (-not (Test-Path (Join-Path $resolved 'gstspout2.dll'))) {
            throw "gstspout2.dll was not found in -PluginDir $resolved."
        }
        return $resolved
    }

    $resolved = Find-PluginDir
    if ($resolved) {
        return $resolved
    }

    Write-Host '==> gstspout2.dll was not found; building vrc-spout2src'
    & cargo build -p vrc-spout2src
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build -p vrc-spout2src failed with exit code $LASTEXITCODE"
    }

    $resolved = Find-PluginDir
    if (-not $resolved -or -not (Test-Path (Join-Path $resolved 'gstspout2.dll'))) {
        throw 'gstspout2.dll was not found after building vrc-spout2src.'
    }
    return $resolved
}

try {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw 'cargo was not found. Install Rust from https://rustup.rs and reopen the terminal.'
    }

    Write-Host "Repository: $repoRoot"

    Invoke-Checked 'cargo fmt --check' { cargo fmt --check }
    Invoke-Checked 'cargo clippy --workspace --all-targets' {
        cargo clippy --workspace --all-targets -- -D warnings
    }
    # Compile the Windows `--test-source` branch; the feature-gated test is
    # run below once the Spout2 plugin is on GST_PLUGIN_PATH.
    Invoke-Checked 'cargo check -p vrc-app --features test-source --all-targets' {
        cargo check -p vrc-app --features test-source --all-targets
    }

    # The app Windows platform test now asserts that every required element,
    # including spout2src, is present. Resolve the plugin before tests so the
    # test and `--check` see the same GST_PLUGIN_PATH.
    $needsPlugin = (-not $SkipTests) -or (-not $SkipCheck)
    $resolvedPluginDir = $null
    if ($needsPlugin) {
        $resolvedPluginDir = Resolve-PluginDir
        $env:GST_PLUGIN_PATH = $resolvedPluginDir
        $env:GST_PLUGIN_PATH_1_0 = $resolvedPluginDir
        Write-Host "Using Spout2 plugin from: $resolvedPluginDir"
    }

    if (-not $SkipTests) {
        # The spout2src inspect test needs a live GStreamer plugin build; run
        # the rest of the workspace suite here and compile that test below.
        Invoke-Checked 'cargo test (workspace, excluding vrc-spout2src)' {
            cargo test --workspace --exclude vrc-spout2src -- --test-threads=1
        }
        Invoke-Checked 'cargo test -p vrc-app --test windows_platform --features test-source' {
            cargo test -p vrc-app --test windows_platform --features test-source -- --test-threads=1
        }
        Invoke-Checked 'cargo test -p vrc-spout2src --no-run' {
            cargo test -p vrc-spout2src --no-run
        }
    }

    if (-not $SkipCheck) {
        Invoke-Checked 'cargo run -p vrc-app -- --check' {
            cargo run -p vrc-app -- --check
        }
    }

    Write-Host ''
    Write-Host 'PASS: selected Windows compile/test/environment checks passed.'
    Write-Host 'NOTE: Real AMD Windows 11 acceptance (Spout2, AMF, WASAPI, tray, OSC,'
    Write-Host '      autostart, install) remains manual. See docs/acceptance.md section 7.'
    exit 0
}
catch {
    Write-Host ''
    Write-Host "FAIL: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
finally {
    Pop-Location
}

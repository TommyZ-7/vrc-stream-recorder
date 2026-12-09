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
    # Skip the cargo test steps. fmt and clippy still run.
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

try {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw 'cargo was not found. Install Rust from https://rustup.rs and reopen the terminal.'
    }

    Write-Host "Repository: $repoRoot"

    Invoke-Checked 'cargo fmt --check' { cargo fmt --check }
    Invoke-Checked 'cargo clippy --workspace --all-targets' {
        cargo clippy --workspace --all-targets -- -D warnings
    }

    if (-not $SkipTests) {
        # The spout2src inspect test needs a live GStreamer plugin build; run
        # the rest of the workspace suite here and compile that test below.
        Invoke-Checked 'cargo test (workspace, excluding vrc-spout2src)' {
            cargo test --workspace --exclude vrc-spout2src -- --test-threads=1
        }
        Invoke-Checked 'cargo test -p vrc-spout2src --no-run' {
            cargo test -p vrc-spout2src --no-run
        }
    }

    if (-not $SkipCheck) {
        $resolvedPluginDir = $null
        if ($PluginDir) {
            $resolvedPluginDir = (Resolve-Path $PluginDir).Path
        } else {
            $resolvedPluginDir = Find-PluginDir
            if (-not $resolvedPluginDir) {
                Write-Host '==> gstspout2.dll was not found; building vrc-spout2src'
                & cargo build -p vrc-spout2src
                if ($LASTEXITCODE -ne 0) {
                    throw "cargo build -p vrc-spout2src failed with exit code $LASTEXITCODE"
                }
                $resolvedPluginDir = Find-PluginDir
            }
        }

        if (-not $resolvedPluginDir -or -not (Test-Path (Join-Path $resolvedPluginDir 'gstspout2.dll'))) {
            throw 'gstspout2.dll was not found. Build vrc-spout2src or pass -PluginDir.'
        }

        # `--check` requires spout2src in the required-element list. Point
        # GStreamer at the freshly built plugin, matching the CI workflow.
        $env:GST_PLUGIN_PATH = $resolvedPluginDir
        $env:GST_PLUGIN_PATH_1_0 = $resolvedPluginDir
        Write-Host "Using Spout2 plugin from: $resolvedPluginDir"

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

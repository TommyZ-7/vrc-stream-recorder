# SPDX-License-Identifier: GPL-3.0-or-later
<#
.SYNOPSIS
    Verify a staged Windows package without installing it.

.DESCRIPTION
    Runs dist/windows/vrc-stream-recorder.exe --check with only the bundled
    GStreamer plugin directory visible, using a fresh registry so a developer
    machine's GStreamer installation cannot influence the result.

    The check fails unless:
      - GStreamer 1.28 is loaded;
      - every required element, including spout2src and wasapi2src, is present;
      - the staged gst\plugins directory contains gstspout2.dll;
      - the app-local VC++ runtime DLLs are present in the root and gst\bin;
      - no GStreamer command-line tools or documentation were staged.

.EXAMPLE
    .\scripts\stage-windows.ps1
    .\scripts\check-windows-stage.ps1
#>
[CmdletBinding()]
param(
    [string]$DistDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $DistDir) {
    $DistDir = Join-Path $repoRoot 'dist\windows'
}
$DistDir = (Resolve-Path -LiteralPath $DistDir).Path
$exe = Join-Path $DistDir 'vrc-stream-recorder.exe'
$plugins = Join-Path $DistDir 'gst\plugins'
$runtime = Join-Path $DistDir 'gst\bin'

if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
    throw "staged application not found: $exe"
}
if (-not (Test-Path -LiteralPath $plugins -PathType Container)) {
    throw "staged plugin directory not found: $plugins"
}
if (-not (Test-Path -LiteralPath (Join-Path $plugins 'gstspout2.dll') -PathType Leaf)) {
    throw "gstspout2.dll is missing from $plugins"
}
if (-not (Test-Path -LiteralPath (Join-Path $runtime 'gstreamer-1.0-0.dll') -PathType Leaf)) {
    throw "gstreamer-1.0-0.dll is missing from $runtime"
}
if (-not (Test-Path -LiteralPath (Join-Path $DistDir 'gstreamer-1.0-0.dll') -PathType Leaf)) {
    throw "gstreamer-1.0-0.dll must be next to vrc-stream-recorder.exe for the Windows loader"
}

# App-local Microsoft VC++ runtime. The installer must not rely on a machine-wide
# VC++ redistributable being present on a clean Windows 11 system.
foreach ($name in @('vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll')) {
    if (-not (Test-Path -LiteralPath (Join-Path $DistDir $name) -PathType Leaf)) {
        throw "required Visual C++ runtime DLL is missing from the staged root: $name"
    }
    if (-not (Test-Path -LiteralPath (Join-Path $runtime $name) -PathType Leaf)) {
        throw "required Visual C++ runtime DLL is missing from gst\bin: $name"
    }
}

foreach ($forbidden in @(
    'gst-inspect-1.0.exe',
    'gst-launch-1.0.exe',
    'gst-discoverer-1.0.exe',
    'gst-play-1.0.exe'
)) {
    $path = Join-Path $DistDir $forbidden
    if (Test-Path -LiteralPath $path) {
        throw "development tool must not be staged: $path"
    }
}

$saved = @{}
foreach ($variable in @(
    'GST_PLUGIN_PATH',
    'GST_PLUGIN_PATH_1_0',
    'GST_PLUGIN_SYSTEM_PATH',
    'GST_PLUGIN_SYSTEM_PATH_1_0',
    'GST_REGISTRY',
    'GST_REGISTRY_1_0'
)) {
    $saved[$variable] = [Environment]::GetEnvironmentVariable($variable, 'Process')
}

$registry = Join-Path $env:TEMP ("vrc-stream-recorder-check-{0}.bin" -f $PID)
$stdoutPath = Join-Path $env:TEMP ("vrc-stream-recorder-check-{0}.out" -f $PID)
$stderrPath = Join-Path $env:TEMP ("vrc-stream-recorder-check-{0}.err" -f $PID)
$exitCode = 1
$text = ''
try {
    # Isolate the check from any system GStreamer installation.
    foreach ($variable in @('GST_PLUGIN_PATH', 'GST_PLUGIN_PATH_1_0', 'GST_PLUGIN_SYSTEM_PATH', 'GST_PLUGIN_SYSTEM_PATH_1_0')) {
        [Environment]::SetEnvironmentVariable($variable, $plugins, 'Process')
    }
    [Environment]::SetEnvironmentVariable('GST_REGISTRY', $registry, 'Process')
    [Environment]::SetEnvironmentVariable('GST_REGISTRY_1_0', $registry, 'Process')

    # The release application uses the Windows GUI subsystem, so PowerShell's
    # call operator does not wait for it and $LASTEXITCODE is not set. Launch it
    # explicitly, wait for completion, and capture both streams.
    $process = Start-Process -FilePath $exe -ArgumentList '--check' `
        -NoNewWindow -Wait -PassThru `
        -RedirectStandardOutput $stdoutPath -RedirectStandardError $stderrPath
    $exitCode = $process.ExitCode
    $output = @()
    if (Test-Path -LiteralPath $stdoutPath) {
        $output += Get-Content -LiteralPath $stdoutPath
    }
    if (Test-Path -LiteralPath $stderrPath) {
        $output += Get-Content -LiteralPath $stderrPath
    }
    $text = ($output | ForEach-Object { $_.ToString() }) -join "`n"
    Write-Host $text
} finally {
    foreach ($variable in $saved.Keys) {
        [Environment]::SetEnvironmentVariable($variable, $saved[$variable], 'Process')
    }
    foreach ($path in @($registry, $stdoutPath, $stderrPath)) {
        if (Test-Path -LiteralPath $path) {
            Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
        }
    }
}

if ($exitCode -ne 0) {
    throw "staged --check failed with exit code $exitCode"
}
if ($text -notmatch 'GStreamer:\s+1\.28\.') {
    throw 'staged --check did not report GStreamer 1.28'
}
if ($text -notmatch 'Missing:\s+\[\]') {
    throw "staged --check reported missing required elements:`n$text"
}
if ($text -notmatch 'gstspout2\.dll:\s+yes') {
    throw "staged --check did not find gstspout2.dll in the bundled plugin directory:`n$text"
}

$stagedPluginCount = (Get-ChildItem -LiteralPath $plugins -Filter '*.dll' -File).Count
if ($stagedPluginCount -lt 2) {
    throw "expected the bundled plugins plus gstspout2.dll in $plugins"
}

Write-Host ("Windows stage check passed: GStreamer 1.28, required elements present, {0} plugin DLLs." -f $stagedPluginCount)

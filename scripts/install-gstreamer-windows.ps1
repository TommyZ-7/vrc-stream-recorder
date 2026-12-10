# SPDX-License-Identifier: GPL-3.0-or-later
<#
.SYNOPSIS
    Download, verify, and install the pinned GStreamer MSVC x86_64 package.

.DESCRIPTION
    The GStreamer Windows installer URL is versioned, but a versioned URL alone
    does not authenticate the download. This helper pins the SHA-256 published
    for gstreamer-1.0-msvc-x86_64-1.28.8.exe and refuses to install a mismatch.

    When run in GitHub Actions it appends GSTREAMER_1_0_ROOT_MSVC_X86_64,
    PKG_CONFIG_PATH, and the GStreamer bin directory to the job environment.
    Locally it also updates the current process environment.

.PARAMETER Version
    GStreamer MSVC package version. The default SHA-256 matches 1.28.8; pass
    -Sha256 when testing another version.

.PARAMETER Sha256
    Expected lowercase SHA-256 of the installer executable.

.PARAMETER InstallDir
    Full installation directory. Must not contain spaces because the Inno
    Setup /DIR argument is not quoted.

.EXAMPLE
    .\scripts\install-gstreamer-windows.ps1

.EXAMPLE
    .\scripts\install-gstreamer-windows.ps1 -Version 1.28.9 -Sha256 <sha256>
#>
[CmdletBinding()]
param(
    [string]$Version = '1.28.8',
    [string]$Sha256 = 'e4c41ee6ee9c6c32a45d198463ec08d79bac3bd5fa58adc93d13fe4a08abc9d9',
    [string]$InstallDir = 'C:\gstreamer\1.0\msvc_x86_64'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($InstallDir -match '\s') {
    throw "InstallDir must not contain spaces: $InstallDir"
}

$url = "https://gstreamer.freedesktop.org/data/pkg/windows/$Version/msvc/gstreamer-1.0-msvc-x86_64-$Version.exe"
$installer = Join-Path $env:TEMP "gstreamer-1.0-msvc-x86_64-$Version.exe"

try {
    Write-Host "Downloading $url"
    Invoke-WebRequest -Uri $url -OutFile $installer

    $actual = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $Sha256.ToLowerInvariant()) {
        throw "GStreamer installer checksum mismatch: expected $Sha256, got $actual"
    }

    $process = Start-Process -FilePath $installer -ArgumentList @(
        '/VERYSILENT',
        '/SUPPRESSMSGBOXES',
        '/NORESTART',
        '/TYPE=devel',
        "/DIR=$InstallDir"
    ) -Wait -PassThru
    if ($process.ExitCode -ne 0) {
        throw "GStreamer installer failed with exit code $($process.ExitCode)"
    }
} finally {
    if (Test-Path -LiteralPath $installer) {
        Remove-Item -LiteralPath $installer -Force -ErrorAction SilentlyContinue
    }
}

$bin = Join-Path $InstallDir 'bin'
$pkgConfig = Join-Path $InstallDir 'lib\pkgconfig'
if (-not (Test-Path -LiteralPath (Join-Path $bin 'gstreamer-1.0-0.dll') -PathType Leaf)) {
    throw "GStreamer installation is incomplete: $(Join-Path $bin 'gstreamer-1.0-0.dll') not found"
}
if (-not (Test-Path -LiteralPath $pkgConfig -PathType Container)) {
    throw "GStreamer pkg-config directory not found: $pkgConfig"
}

$env:GSTREAMER_1_0_ROOT_MSVC_X86_64 = $InstallDir
$env:PKG_CONFIG_PATH = $pkgConfig
$env:PATH = "$bin;$env:PATH"

if ($env:GITHUB_ENV) {
    Add-Content -LiteralPath $env:GITHUB_ENV -Value "GSTREAMER_1_0_ROOT_MSVC_X86_64=$InstallDir" -Encoding ascii
    Add-Content -LiteralPath $env:GITHUB_ENV -Value "PKG_CONFIG_PATH=$pkgConfig" -Encoding ascii
}
if ($env:GITHUB_PATH) {
    Add-Content -LiteralPath $env:GITHUB_PATH -Value $bin -Encoding ascii
}

Write-Host "Installed GStreamer $Version at $InstallDir (verified SHA-256 $Sha256)"

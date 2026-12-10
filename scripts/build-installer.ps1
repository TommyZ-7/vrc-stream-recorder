# SPDX-License-Identifier: GPL-3.0-or-later
<#
.SYNOPSIS
    Compile the per-user Windows installer from the staged dist/windows tree.

.DESCRIPTION
    Reads the workspace version from cargo metadata, locates Inno Setup 6
    (ISCC.exe), and writes
    dist/VRCStreamRecorder-<version>-windows-x86_64-setup.exe.

    Code signing is optional. Set WINDOWS_CERT_PFX to a PFX path, or set
    WINDOWS_CERT_PFX_BASE64 to a base64-encoded PFX for CI, together with
    WINDOWS_CERT_PASSWORD. When neither is set the unsigned installer is kept
    and SmartScreen may warn, as documented.

.PARAMETER Version
    Override the version read from cargo metadata.

.PARAMETER StageDir
    Staged application directory. Defaults to dist/windows.

.PARAMETER OutputDir
    Installer output directory. Defaults to dist.

.PARAMETER InnoCompiler
    Explicit path to ISCC.exe.

.EXAMPLE
    .\scripts\build-installer.ps1
#>
[CmdletBinding()]
param(
    [string]$Version,
    [string]$StageDir,
    [string]$OutputDir,
    [string]$InnoCompiler
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

if (-not $Version) {
    $metadataText = & cargo metadata --no-deps --format-version 1
    if ($LASTEXITCODE -ne 0) {
        throw "cargo metadata failed with exit code $LASTEXITCODE"
    }
    $metadata = $metadataText | ConvertFrom-Json
    $package = $metadata.packages | Where-Object { $_.name -eq 'vrc-app' } | Select-Object -First 1
    if (-not $package) {
        throw 'cargo metadata did not contain the vrc-app package'
    }
    $Version = $package.version
}
if ($Version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+') {
    throw "unexpected application version: $Version"
}

if (-not $StageDir) {
    $StageDir = Join-Path $repoRoot 'dist\windows'
}
if (-not (Test-Path -LiteralPath $StageDir -PathType Container)) {
    throw "staged directory not found: $StageDir (run scripts\stage-windows.ps1 first)"
}
$StageDir = (Resolve-Path -LiteralPath $StageDir).Path
foreach ($required in @(
    'vrc-stream-recorder.exe',
    'gstreamer-1.0-0.dll',
    'vcruntime140.dll',
    'vcruntime140_1.dll',
    'msvcp140.dll',
    'gst\plugins\gstspout2.dll',
    'gst\bin\gstreamer-1.0-0.dll'
)) {
    $path = Join-Path $StageDir $required
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "staged file missing: $path (run scripts\stage-windows.ps1 again)"
    }
}

if (-not $OutputDir) {
    $OutputDir = Join-Path $repoRoot 'dist'
}
New-Item -ItemType Directory -Path $OutputDir -Force | Out-Null
$OutputDir = (Resolve-Path -LiteralPath $OutputDir).Path

function Find-Iscc {
    param([string]$Explicit)

    $candidates = New-Object System.Collections.Generic.List[string]
    if ($Explicit) {
        $candidates.Add($Explicit)
    }

    $command = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($command) {
        $candidates.Add($command.Source)
    }

    $candidates.Add((Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'))
    $candidates.Add((Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe'))
    $candidates.Add((Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'))
    $candidates.Add('C:\ProgramData\chocolatey\bin\ISCC.exe')

    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }
    return $null
}

$iscc = Find-Iscc -Explicit $InnoCompiler
if (-not $iscc) {
    throw 'ISCC.exe not found. Install Inno Setup 6 (choco install innosetup) or pass -InnoCompiler.'
}

$script = Join-Path $repoRoot 'packaging\windows\installer.iss'
if (-not (Test-Path -LiteralPath $script -PathType Leaf)) {
    throw "installer script not found: $script"
}

Write-Host "Compiling installer $Version with $iscc"
& $iscc "/DAppVersion=$Version" "/DSourceRoot=$StageDir" "/DOutputDir=$OutputDir" $script
if ($LASTEXITCODE -ne 0) {
    throw "ISCC failed with exit code $LASTEXITCODE"
}

$installer = Join-Path $OutputDir "VRCStreamRecorder-$Version-windows-x86_64-setup.exe"
if (-not (Test-Path -LiteralPath $installer -PathType Leaf)) {
    throw "installer was not produced: $installer"
}

$temporaryPfx = $null
try {
    $pfx = $env:WINDOWS_CERT_PFX
    if ($env:WINDOWS_CERT_PFX_BASE64) {
        $temporaryPfx = Join-Path $env:TEMP ("vrc-stream-recorder-{0}.pfx" -f $PID)
        [System.IO.File]::WriteAllBytes($temporaryPfx, [Convert]::FromBase64String($env:WINDOWS_CERT_PFX_BASE64))
        $pfx = $temporaryPfx
    }

    if ($pfx) {
        if (-not (Test-Path -LiteralPath $pfx -PathType Leaf)) {
            throw "WINDOWS_CERT_PFX does not exist: $pfx"
        }
        if (-not $env:WINDOWS_CERT_PASSWORD) {
            throw 'WINDOWS_CERT_PASSWORD is required when signing is configured.'
        }

        $signtool = Get-Command signtool.exe -ErrorAction SilentlyContinue
        if (-not $signtool) {
            $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
            if (Test-Path -LiteralPath $kits) {
                $found = Get-ChildItem -LiteralPath $kits -Filter 'signtool.exe' -Recurse -File |
                    Where-Object { $_.FullName -match '\\x64\\' } |
                    Sort-Object FullName -Descending |
                    Select-Object -First 1
                if ($found) {
                    $signtool = $found
                }
            }
        }
        if (-not $signtool) {
            throw 'signtool.exe not found; install the Windows SDK or unset the signing variables.'
        }

        $signtoolPath = if ($signtool -is [System.IO.FileInfo]) {
            $signtool.FullName
        } else {
            $signtool.Source
        }

        $timestamp = if ($env:WINDOWS_TIMESTAMP_URL) {
            $env:WINDOWS_TIMESTAMP_URL
        } else {
            'http://timestamp.digicert.com'
        }

        Write-Host "Signing $installer"
        & $signtoolPath sign /f $pfx /p $env:WINDOWS_CERT_PASSWORD /fd SHA256 /tr $timestamp /td SHA256 $installer
        if ($LASTEXITCODE -ne 0) {
            throw "signtool sign failed with exit code $LASTEXITCODE"
        }
        & $signtoolPath verify /pa $installer
        if ($LASTEXITCODE -ne 0) {
            throw "signtool verify failed with exit code $LASTEXITCODE"
        }
    } else {
        Write-Host 'Code signing skipped (WINDOWS_CERT_PFX / WINDOWS_CERT_PFX_BASE64 not set).'
    }
} finally {
    if ($temporaryPfx -and (Test-Path -LiteralPath $temporaryPfx)) {
        Remove-Item -LiteralPath $temporaryPfx -Force -ErrorAction SilentlyContinue
    }
}

Write-Host ("Installer: {0} ({1:N1} MiB)" -f $installer, ((Get-Item -LiteralPath $installer).Length / 1MB))

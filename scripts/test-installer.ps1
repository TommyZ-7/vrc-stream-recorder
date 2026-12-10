# SPDX-License-Identifier: GPL-3.0-or-later
<#
.SYNOPSIS
    Silently install, check, and uninstall the Windows package.

.DESCRIPTION
    Exercises the installer on a disposable user profile (normally a GitHub
    Actions windows-latest runner):

      - installs with /VERYSILENT and the optional autostart task;
      - checks the installed files and HKCU Run value;
      - runs the installed vrc-stream-recorder.exe --check against only the
        bundled GStreamer runtime;
      - uninstalls and verifies the application files, Start menu group, and
        Run value are gone;
      - verifies files outside the installation directory (config and videos)
        are untouched.

    This is package smoke evidence, not Windows 11 / AMD acceptance. Real
    Spout2, AMF, WASAPI, tray, and VRChat checks remain manual.

.PARAMETER InstallerPath
    Installer to test. Defaults to the newest dist/ setup executable.

.PARAMETER InstallDir
    Expected install directory. Defaults to
    %LOCALAPPDATA%\Programs\VRCStreamRecorder.

.PARAMETER KeepInstalled
    Leave the application installed for debugging instead of uninstalling.

.EXAMPLE
    .\scripts\build-installer.ps1
    .\scripts\test-installer.ps1
#>
[CmdletBinding()]
param(
    [string]$InstallerPath,
    [string]$InstallDir,
    [switch]$KeepInstalled
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $InstallerPath) {
    $candidate = Get-ChildItem -LiteralPath (Join-Path $repoRoot 'dist') -Filter 'VRCStreamRecorder-*-windows-x86_64-setup.exe' -File |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if (-not $candidate) {
        throw 'no installer found under dist; run scripts\build-installer.ps1 first'
    }
    $InstallerPath = $candidate.FullName
}
$InstallerPath = (Resolve-Path -LiteralPath $InstallerPath).Path

if (-not $InstallDir) {
    $InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\VRCStreamRecorder'
}
$InstallDir = [System.IO.Path]::GetFullPath($InstallDir)
$exe = Join-Path $InstallDir 'vrc-stream-recorder.exe'
$uninstaller = Join-Path $InstallDir 'unins000.exe'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$runValueName = 'VRCStreamRecorder'
$startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\VRC Stream Recorder'
$configSentinel = Join-Path $env:APPDATA 'VRCStreamRecorder\installer-keep-test.txt'
$videoSentinel = Join-Path $env:USERPROFILE 'Videos\VRChat\installer-keep-test.txt'

function Get-RunValue {
    $item = Get-ItemProperty -Path $runKey -Name $runValueName -ErrorAction SilentlyContinue
    if ($null -eq $item) {
        return $null
    }
    return $item.$runValueName
}

function Invoke-Installer {
    param([string]$Path, [string[]]$Arguments)

    Write-Host ("Running {0} {1}" -f $Path, ($Arguments -join ' '))
    $process = Start-Process -FilePath $Path -ArgumentList $Arguments -Wait -PassThru
    if ($process.ExitCode -ne 0) {
        throw "installer exited with $($process.ExitCode): $Path"
    }
}

$createdSentinels = New-Object System.Collections.Generic.List[string]
try {
    if (Test-Path -LiteralPath $InstallDir) {
        throw "install directory already exists: $InstallDir (uninstall the existing copy or run on a disposable profile)"
    }
    if (Get-RunValue) {
        throw "HKCU Run value '$runValueName' already exists; remove it before running this test"
    }

    # The installer must not touch config or recordings. They live outside the
    # installation directory, but the sentinels prove the uninstaller leaves
    # them alone as well.
    foreach ($sentinel in @($configSentinel, $videoSentinel)) {
        New-Item -ItemType Directory -Path (Split-Path -Parent $sentinel) -Force | Out-Null
        Set-Content -LiteralPath $sentinel -Value 'keep me' -Encoding Ascii
        $createdSentinels.Add($sentinel)
    }

    Invoke-Installer -Path $InstallerPath -Arguments @(
        '/VERYSILENT',
        '/SUPPRESSMSGBOXES',
        '/NORESTART',
        '/SP-',
        '/TASKS=autostart'
    )

    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
        throw "installed executable not found: $exe"
    }
    if (-not (Test-Path -LiteralPath (Join-Path $InstallDir 'gst\plugins\gstspout2.dll') -PathType Leaf)) {
        throw 'installed gstspout2.dll is missing'
    }
    foreach ($name in @('vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll')) {
        if (-not (Test-Path -LiteralPath (Join-Path $InstallDir $name) -PathType Leaf)) {
            throw "installed Visual C++ runtime DLL is missing: $name"
        }
        if (-not (Test-Path -LiteralPath (Join-Path $InstallDir "gst\bin\$name") -PathType Leaf)) {
            throw "installed gst\bin Visual C++ runtime DLL is missing: $name"
        }
    }
    $runValue = Get-RunValue
    if (-not $runValue -or $runValue -notmatch 'vrc-stream-recorder\.exe') {
        throw "autostart Run value was not created: $runValue"
    }

    # Run --check against only the installed runtime. Clear any developer
    # GStreamer variables and use a fresh registry so the check cannot pass by
    # loading a separately installed GStreamer.
    $saved = @{}
    foreach ($variable in @('GST_PLUGIN_PATH', 'GST_PLUGIN_PATH_1_0', 'GST_PLUGIN_SYSTEM_PATH', 'GST_PLUGIN_SYSTEM_PATH_1_0', 'GST_REGISTRY', 'GST_REGISTRY_1_0')) {
        $saved[$variable] = [Environment]::GetEnvironmentVariable($variable, 'Process')
        [Environment]::SetEnvironmentVariable($variable, $null, 'Process')
    }
    $registry = Join-Path $env:TEMP ("vrc-installed-check-{0}.bin" -f $PID)
    try {
        [Environment]::SetEnvironmentVariable('GST_REGISTRY', $registry, 'Process')
        [Environment]::SetEnvironmentVariable('GST_REGISTRY_1_0', $registry, 'Process')
        $output = & $exe --check 2>&1
        $checkCode = $LASTEXITCODE
        $text = ($output | ForEach-Object { $_.ToString() }) -join "`n"
        Write-Host $text
        if ($checkCode -ne 0) {
            throw "installed --check failed with exit code $checkCode"
        }
        if ($text -notmatch 'Missing:\s+\[\]') {
            throw "installed --check reported missing required elements:`n$text"
        }
        if ($text -notmatch 'gstspout2\.dll:\s+yes') {
            throw "installed --check did not find the bundled Spout2 plugin:`n$text"
        }
    } finally {
        foreach ($variable in $saved.Keys) {
            [Environment]::SetEnvironmentVariable($variable, $saved[$variable], 'Process')
        }
        if (Test-Path -LiteralPath $registry) {
            Remove-Item -LiteralPath $registry -Force -ErrorAction SilentlyContinue
        }
    }

    if ($KeepInstalled) {
        Write-Warning "Keeping $InstallDir installed for debugging; autostart remains enabled."
        return
    }

    if (-not (Test-Path -LiteralPath $uninstaller -PathType Leaf)) {
        throw "uninstaller not found: $uninstaller"
    }
    Invoke-Installer -Path $uninstaller -Arguments @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART')

    $deadline = (Get-Date).AddSeconds(30)
    while ((Test-Path -LiteralPath $exe) -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 500
    }
    if (Test-Path -LiteralPath $exe) {
        throw "application executable still exists after uninstall: $exe"
    }
    if (Get-RunValue) {
        throw "HKCU Run value '$runValueName' still exists after uninstall"
    }
    if (Test-Path -LiteralPath $startMenu) {
        throw "Start menu group still exists after uninstall: $startMenu"
    }
    foreach ($sentinel in $createdSentinels) {
        if (-not (Test-Path -LiteralPath $sentinel -PathType Leaf)) {
            throw "uninstall removed a file outside the installation directory: $sentinel"
        }
    }

    Write-Host 'Installer smoke test passed: silent install, bundled --check, silent uninstall, no leftover Run value.'
} finally {
    foreach ($sentinel in $createdSentinels) {
        if (Test-Path -LiteralPath $sentinel) {
            Remove-Item -LiteralPath $sentinel -Force -ErrorAction SilentlyContinue
        }
    }
}

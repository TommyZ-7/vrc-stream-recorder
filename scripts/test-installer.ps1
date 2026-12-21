# SPDX-License-Identifier: GPL-3.0-or-later
<#
.SYNOPSIS
    Silently install, check, and uninstall the Windows package.

.DESCRIPTION
    Exercises the installer on a disposable user profile (normally a GitHub
    Actions windows-latest runner):

      - statically checks that the installer relaunches after a silent install;
      - installs with /VERYSILENT and the optional autostart task;
      - checks the installed files and HKCU Run value;
      - waits for the silent install to leave the application running, rechecks
        the Run value after startup, then terminates the smoke instance;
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

function Assert-SilentRelaunchEntry {
    $script = Join-Path $repoRoot 'packaging\windows\installer.iss'
    if (-not (Test-Path -LiteralPath $script -PathType Leaf)) {
        throw "installer script not found: $script"
    }

    $inRun = $false
    $runLines = New-Object System.Collections.Generic.List[string]
    foreach ($line in Get-Content -LiteralPath $script) {
        $trimmed = $line.Trim()
        if ($trimmed -match '^\[(.+)\]$') {
            $inRun = ($Matches[1] -ieq 'Run')
            continue
        }
        if ($inRun -and $trimmed) {
            if (-not $trimmed.StartsWith(';')) {
                $runLines.Add($trimmed)
            }
        }
    }

    if ($runLines.Count -eq 0) {
        throw 'installer.iss has no [Run] section'
    }
    if (($runLines -join "`n") -match 'skipifsilent') {
        throw 'installer.iss [Run] still uses skipifsilent; silent updates would not relaunch'
    }
    $silent = @($runLines | Where-Object {
        $_ -match 'vrc-stream-recorder\.exe' -and $_ -match 'WizardSilent' -and $_ -match 'nowait'
    })
    if ($silent.Count -eq 0) {
        throw 'installer.iss has no nowait silent relaunch entry'
    }
    if (($silent -join "`n") -notmatch '--autostart') {
        throw 'installer.iss silent relaunch must start the daemon only with --autostart'
    }
    $interactive = @($runLines | Where-Object {
        $_ -match 'not WizardSilent' -and $_ -match 'postinstall'
    })
    if ($interactive.Count -eq 0) {
        throw 'installer.iss has no interactive launch entry'
    }
    $installerText = Get-Content -LiteralPath $script -Raw
    if ($installerText -notmatch '--show-settings') {
        throw 'installer.iss Settings shortcut must keep --show-settings'
    }
}

function Get-InstalledAppProcesses {
    return @(Get-Process -Name 'vrc-stream-recorder' -ErrorAction SilentlyContinue | Where-Object {
        $process = $_
        try {
            $process.MainModule.FileName -eq $exe
        } catch {
            $false
        }
    })
}

function Wait-InstalledApp {
    param([int]$TimeoutSeconds = 30)

    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    do {
        $apps = @(Get-InstalledAppProcesses)
        if ($apps.Count -gt 0) {
            return $apps
        }
        Start-Sleep -Milliseconds 250
    } while ((Get-Date) -lt $deadline)
    return @()
}

function Stop-InstalledApp {
    param([System.Diagnostics.Process]$Process)

    Stop-Process -Id $Process.Id -Force -ErrorAction SilentlyContinue
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-Process -Id $Process.Id -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 250
    }
    if (Get-Process -Id $Process.Id -ErrorAction SilentlyContinue) {
        throw "application did not exit after Stop-Process: $($Process.Id)"
    }
}

function Invoke-Installer {
    param([string]$Path, [string[]]$Arguments)

    Write-Host ("Running {0} {1}" -f $Path, ($Arguments -join ' '))
    # Do not use Start-Process -Wait here: PowerShell waits for the whole
    # descendant tree, and a silent install intentionally leaves the tray
    # application running. Wait only for the installer process itself.
    $process = Start-Process -FilePath $Path -ArgumentList $Arguments -PassThru
    if (-not $process.WaitForExit(180000)) {
        throw "installer did not exit within 180 seconds: $Path"
    }
    if ($process.ExitCode -ne 0) {
        throw "installer exited with $($process.ExitCode): $Path"
    }
}

$createdSentinels = New-Object System.Collections.Generic.List[string]
$launchedApp = $null
try {
    Assert-SilentRelaunchEntry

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

    # Silent installs must leave the application running. The installer starts
    # it through the [Run] section after setup finishes; before the audit fix
    # skipifsilent made this process disappear. Recheck the Run value after the
    # app's startup path has run so an installer or app-side deletion is caught.
    $apps = @(Wait-InstalledApp -TimeoutSeconds 30)
    if ($apps.Count -eq 0) {
        throw 'silent install did not leave the application running'
    }
    if ($apps.Count -gt 1) {
        throw "silent install launched $($apps.Count) application instances"
    }
    $launchedApp = $apps[0]
    $cimProcess = Get-CimInstance Win32_Process -Filter "ProcessId = $($launchedApp.Id)" -ErrorAction SilentlyContinue
    if (-not $cimProcess -or $cimProcess.CommandLine -notmatch '--autostart') {
        throw "installed autostart process is not the daemon-only --autostart process: $($cimProcess.CommandLine)"
    }
    if ($launchedApp.MainWindowHandle -ne [IntPtr]::Zero) {
        throw '--autostart opened a settings window; autostart must start the daemon only'
    }
    Start-Sleep -Seconds 5
    if (-not (Get-Process -Id $launchedApp.Id -ErrorAction SilentlyContinue)) {
        throw 'the application launched by the installer exited during startup'
    }
    $runValueAfterStart = Get-RunValue
    if (-not $runValueAfterStart -or $runValueAfterStart -notmatch 'vrc-stream-recorder\.exe') {
        throw "autostart Run value disappeared after application startup: $runValueAfterStart"
    }
    Stop-InstalledApp -Process $launchedApp
    $launchedApp = $null
    if (@(Get-InstalledAppProcesses).Count -ne 0) {
        throw 'an installed application process survived the smoke-test shutdown'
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
    $stdoutPath = Join-Path $env:TEMP ("vrc-installed-check-{0}.out" -f $PID)
    $stderrPath = Join-Path $env:TEMP ("vrc-installed-check-{0}.err" -f $PID)
    try {
        [Environment]::SetEnvironmentVariable('GST_REGISTRY', $registry, 'Process')
        [Environment]::SetEnvironmentVariable('GST_REGISTRY_1_0', $registry, 'Process')
        # The release executable uses the Windows GUI subsystem. Use
        # Start-Process so PowerShell waits for it and supplies an exit code;
        # the call operator does not wait for GUI-subsystem programs.
        $checkProcess = Start-Process -FilePath $exe -ArgumentList '--check' `
            -NoNewWindow -Wait -PassThru `
            -RedirectStandardOutput $stdoutPath -RedirectStandardError $stderrPath
        $checkCode = $checkProcess.ExitCode
        $output = @()
        if (Test-Path -LiteralPath $stdoutPath) {
            $output += Get-Content -LiteralPath $stdoutPath
        }
        if (Test-Path -LiteralPath $stderrPath) {
            $output += Get-Content -LiteralPath $stderrPath
        }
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
        foreach ($path in @($registry, $stdoutPath, $stderrPath)) {
            if (Test-Path -LiteralPath $path) {
                Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
            }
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

    Write-Host 'Installer smoke test passed: silent install + relaunch, autostart retained, bundled --check, silent uninstall, no leftover Run value.'
} finally {
    if ($launchedApp -and (Get-Process -Id $launchedApp.Id -ErrorAction SilentlyContinue)) {
        Stop-Process -Id $launchedApp.Id -Force -ErrorAction SilentlyContinue
    }
    foreach ($sentinel in $createdSentinels) {
        if (Test-Path -LiteralPath $sentinel) {
            Remove-Item -LiteralPath $sentinel -Force -ErrorAction SilentlyContinue
        }
    }
}

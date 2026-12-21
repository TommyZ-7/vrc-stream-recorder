#!/usr/bin/env pwsh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# AMD Windows 11 acceptance helper for VRC Stream Recorder.
#
# What this script automates:
#   - resolves the binary and bundled gstspout2.dll
#   - runs `--check`
#   - starts spout2-test-sender.exe (unless -SkipSender or -TestSource)
#   - starts the app with --autostart (daemon only, no settings window),
#     triggers recording through a real OSC UDP datagram, records for -Seconds,
#     stops it, and waits for finalization
#   - ffprobes the newest VRChat_*.mp4 for H.264 High 1920x1080 60/1 and
#     AAC 48 kHz stereo (unless -SkipAudioCheck)
#   - checks the --debug log for the AMF encoder (unless -AllowSoftwareEncoder)
#
# What this script does NOT automate:
#   - tray menu clicks, balloon visibility, settings-window focus
#   - VRChat camera setup, Windows Graphics Settings, login autostart
#   - installation and SmartScreen
#   Those remain manual checks in docs/acceptance.md section 7.
#
# Usage:
#   pwsh -File scripts/acceptance-windows.ps1
#   pwsh -File scripts/acceptance-windows.ps1 -Installed          # installed app
#   pwsh -File scripts/acceptance-windows.ps1 -SkipSender          # use VRChat's camera
#   pwsh -File scripts/acceptance-windows.ps1 -TestSource          # no VRChat/Spout2
#   pwsh -File scripts/acceptance-windows.ps1 -AllowSoftwareEncoder
#
# Exit code 0 means the automated recording checks passed. Manual checks are
# still required and are printed at the end.

[CmdletBinding()]
param(
    # vrc-stream-recorder.exe. Defaults to target\release, then target\debug.
    [string]$AppPath,

    # spout2-test-sender.exe. Defaults to build-spout2-sender\Release.
    [string]$SenderPath,

    # Directory holding VRChat_*.mp4. Defaults to %USERPROFILE%\Videos\VRChat.
    [string]$OutputDir,

    # Recording length in seconds.
    [int]$Seconds = 30,

    # Use the synthetic test sources instead of Spout2/VRChat audio.
    [switch]$TestSource,

    # Do not start spout2-test-sender.exe; use VRChat's own VRCSender1.
    [switch]$SkipSender,

    # Do not require an AAC 48 kHz stereo track.
    [switch]$SkipAudioCheck,

    # Do not require amfh264enc in the log.
    [switch]$AllowSoftwareEncoder,

    # ffprobe executable.
    [string]$Ffprobe = 'ffprobe',

    # Use the per-user installed application instead of target\release/debug.
    [switch]$Installed,

    # Application OSC receive port.
    [int]$OscPort = 9001
)

$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Push-Location $repoRoot

$appProcess = $null
$senderProcess = $null
$logOut = Join-Path $env:TEMP "vrc-acceptance-$PID-out.log"
$logErr = Join-Path $env:TEMP "vrc-acceptance-$PID-err.log"

function Write-Step([string]$Message) {
    Write-Host "==> $Message"
}

function Send-OscBool {
    param(
        [Parameter(Mandatory = $true)][bool]$Value,
        [int]$Port = 9001
    )

    # OSC strings are NUL-terminated and padded to a 4-byte boundary. Bool
    # arguments use the T/F type tags and carry no payload.
    function Get-OscStringBytes([string]$Text) {
        $bytes = [System.Text.Encoding]::ASCII.GetBytes($Text)
        $length = [int]([math]::Ceiling(($bytes.Length + 1) / 4.0) * 4)
        $padded = New-Object byte[] $length
        [Array]::Copy($bytes, $padded, $bytes.Length)
        return $padded
    }

    $address = Get-OscStringBytes '/avatar/parameters/VRCStreamCam_Record'
    $typeTag = Get-OscStringBytes $(if ($Value) { ',T' } else { ',F' })
    $message = New-Object byte[] ($address.Length + $typeTag.Length)
    [Array]::Copy($address, 0, $message, 0, $address.Length)
    [Array]::Copy($typeTag, 0, $message, $address.Length, $typeTag.Length)

    $udp = New-Object System.Net.Sockets.UdpClient
    try {
        [void]$udp.Send($message, $message.Length, '127.0.0.1', $Port)
    }
    finally {
        $udp.Dispose()
    }
}

function Find-AppPath {
    if ($AppPath) {
        return (Resolve-Path $AppPath).Path
    }
    if ($Installed) {
        $installed = Join-Path $env:LOCALAPPDATA 'Programs\VRCStreamRecorder\vrc-stream-recorder.exe'
        if (Test-Path $installed) {
            return (Resolve-Path $installed).Path
        }
        throw "Installed application not found at $installed. Run the release installer first, or pass -AppPath."
    }
    foreach ($profile in @('release', 'debug')) {
        $candidate = Join-Path $repoRoot "target\$profile\vrc-stream-recorder.exe"
        if (Test-Path $candidate) {
            return $candidate
        }
    }
    throw 'vrc-stream-recorder.exe was not found. Build it or pass -AppPath / -Installed.'
}

function Find-SenderPath {
    if ($SenderPath) {
        return (Resolve-Path $SenderPath).Path
    }
    $candidates = @(
        (Join-Path $repoRoot 'build-spout2-sender\Release\spout2-test-sender.exe'),
        (Join-Path $repoRoot 'build-spout2-sender\Debug\spout2-test-sender.exe')
    )
    foreach ($candidate in $candidates) {
        if (Test-Path $candidate) {
            return $candidate
        }
    }
    throw 'spout2-test-sender.exe was not found. Build it with: cmake -S tools\spout2-test-sender -B build-spout2-sender -A x64; cmake --build build-spout2-sender --config Release. Or pass -SenderPath / -SkipSender.'
}

function Find-PluginDir([string]$App) {
    $appDir = Split-Path -Parent $App
    $bundled = Join-Path $appDir 'gst\plugins'
    if (Test-Path (Join-Path $bundled 'gstspout2.dll')) {
        return $bundled
    }
    foreach ($profile in @('release', 'debug')) {
        $candidate = Join-Path $repoRoot "target\$profile"
        if (Test-Path (Join-Path $candidate 'gstspout2.dll')) {
            return $candidate
        }
    }
    throw 'gstspout2.dll was not found next to the app or in target\. Build vrc-spout2src.'
}

function Read-Log([string]$Path) {
    if (Test-Path $Path) {
        return (Get-Content -Raw -Path $Path)
    }
    return ''
}

function Wait-ForRecordingStart {
    param([string]$Directory, [datetime]$Since, [int]$TimeoutSeconds = 15)

    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        $file = Get-ChildItem -Path $Directory -Filter 'VRChat_*.mp4' -File -ErrorAction SilentlyContinue |
            Where-Object { $_.LastWriteTime -ge $Since } |
            Sort-Object LastWriteTime -Descending |
            Select-Object -First 1
        if ($file) {
            return $file
        }
        Start-Sleep -Milliseconds 500
    }
    return $null
}

function Wait-ForFinalization {
    param([string]$Directory, [datetime]$Since, [int]$TimeoutSeconds = 30)

    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        $log = (Read-Log $logOut) + (Read-Log $logErr)
        if ($log -match 'recording stopped:') {
            break
        }
        Start-Sleep -Milliseconds 500
    }

    $file = Get-ChildItem -Path $Directory -Filter 'VRChat_*.mp4' -File -ErrorAction SilentlyContinue |
        Where-Object { $_.LastWriteTime -ge $Since } |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if (-not $file) {
        throw 'No recording appeared in the output directory.'
    }

    # Wait until the size stops growing so ffprobe sees the finalized file.
    $previous = -1
    for ($i = 0; $i -lt 20; $i++) {
        $length = (Get-Item $file.FullName).Length
        if ($length -gt 0 -and $length -eq $previous) {
            return $file
        }
        $previous = $length
        Start-Sleep -Milliseconds 500
    }
    return $file
}

try {
    $app = Find-AppPath
    Write-Host "Application: $app"

    $pluginDir = Find-PluginDir $app
    $env:GST_PLUGIN_PATH = $pluginDir
    $env:GST_PLUGIN_PATH_1_0 = $pluginDir
    Write-Host "Spout2 plugin: $pluginDir"

    if (-not (Get-Command $Ffprobe -ErrorAction SilentlyContinue)) {
        throw "ffprobe was not found: $Ffprobe. Install FFmpeg or pass -Ffprobe."
    }

    if ($TestSource) {
        if (-not $SkipSender) {
            Write-Host 'Test-source mode: the Spout2 sender is not started.'
        }
    } elseif (-not $SkipSender) {
        $sender = Find-SenderPath
        Write-Step "Starting Spout2 test sender: $sender"
        $senderArgs = @(
            '--sender', 'VRCSender1',
            '--width', '1920',
            '--height', '1080',
            '--fps', '60',
            '--seconds', ([string]($Seconds + 15))
        )
        $senderProcess = Start-Process -FilePath $sender -ArgumentList $senderArgs -PassThru
        Start-Sleep -Seconds 2
        if ($senderProcess.HasExited) {
            throw "spout2-test-sender.exe exited early with code $($senderProcess.ExitCode)."
        }
    } else {
        Write-Host 'Using the VRChat camera sender. Ensure VRCSender1 is streaming.'
    }

    Write-Step 'Running --check'
    $checkOutput = & $app --check 2>&1
    $checkExit = $LASTEXITCODE
    $checkText = ($checkOutput | Out-String)
    Write-Host $checkText
    if ($checkExit -ne 0) {
        throw "--check failed with exit code $checkExit."
    }

    if (-not $TestSource -and -not $AllowSoftwareEncoder) {
        $encoderLine = $checkOutput |
            Where-Object { $_ -match '^Encoders:' } |
            Select-Object -First 1
        if (-not $encoderLine -or $encoderLine -notmatch 'amfh264enc') {
            throw 'amfh264enc was not listed in --check Encoders. Install the AMD driver/GStreamer AMF plugin or pass -AllowSoftwareEncoder.'
        }
    }

    if (-not $TestSource -and -not $SkipAudioCheck -and $checkText -notmatch 'audio session active') {
        throw 'VRChat audio session is not active. Start VRChat and play audio, or pass -SkipAudioCheck.'
    }

    if (-not $OutputDir) {
        $OutputDir = Join-Path $env:USERPROFILE 'Videos\VRChat'
    }
    New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
    Write-Host "Output: $OutputDir"

    Write-Step 'Starting the application'
    $appArgs = @('--autostart', '--debug')
    if ($TestSource) {
        $appArgs += '--test-source'
    }
    # --autostart runs the recording daemon in this process. With no-role
    # launcher semantics the daemon would detach and this PID would exit, so
    # acceptance uses --autostart directly to own and observe the daemon.
    $appProcess = Start-Process -FilePath $app -ArgumentList $appArgs -PassThru `
        -RedirectStandardOutput $logOut -RedirectStandardError $logErr
    Start-Sleep -Seconds 3

    if ($appProcess.HasExited) {
        throw "The application exited early with code $($appProcess.ExitCode). See $logErr."
    }

    # The OSC parameter is edge-triggered after a 2-second grace period from
    # the first packet. Seed `false`, wait past the grace, then send `true`.
    Write-Step 'Sending OSC record=true'
    for ($i = 0; $i -lt 4; $i++) {
        Send-OscBool -Value $false -Port $OscPort
        Start-Sleep -Milliseconds 500
    }
    Start-Sleep -Milliseconds 500
    $startedAt = (Get-Date).AddSeconds(-5)
    Send-OscBool -Value $true -Port $OscPort

    $recording = Wait-ForRecordingStart -Directory $OutputDir -Since $startedAt
    if (-not $recording) {
        throw 'Recording did not start. Check the --debug log and the VRChat camera/audio state.'
    }

    Write-Step "Recording for $Seconds seconds"
    Start-Sleep -Seconds $Seconds
    Send-OscBool -Value $false -Port $OscPort

    Write-Step 'Waiting for finalization'
    $recording = Wait-ForFinalization -Directory $OutputDir -Since $startedAt
    Write-Host "Recording file: $($recording.FullName) ($($recording.Length) bytes)"

    $combinedLog = (Read-Log $logOut) + (Read-Log $logErr)
    if (-not $TestSource -and -not $AllowSoftwareEncoder) {
        if ($combinedLog -notmatch 'encoder=amfh264enc') {
            throw 'The --debug log did not report encoder=amfh264enc. Check the AMF/GPU setup or pass -AllowSoftwareEncoder.'
        }
    }

    Write-Step "Probing $($recording.Name)"
    $probeOutput = & $Ffprobe -v error -show_streams -show_format -of json $recording.FullName
    if ($LASTEXITCODE -ne 0) {
        throw "ffprobe failed with exit code $LASTEXITCODE."
    }
    $probe = ConvertFrom-Json -InputObject ($probeOutput -join "`n")
    $video = @($probe.streams | Where-Object { $_.codec_type -eq 'video' })[0]
    if (-not $video) {
        throw 'ffprobe found no video stream.'
    }

    $expectations = @(
        @{ Name = 'codec'; Actual = $video.codec_name; Expected = 'h264' },
        @{ Name = 'profile'; Actual = $video.profile; Expected = 'High' },
        @{ Name = 'width'; Actual = [int]$video.width; Expected = 1920 },
        @{ Name = 'height'; Actual = [int]$video.height; Expected = 1080 },
        @{ Name = 'frame rate'; Actual = $video.r_frame_rate; Expected = '60/1' }
    )
    foreach ($expectation in $expectations) {
        if ($expectation.Actual -ne $expectation.Expected) {
            throw "Video $($expectation.Name) was '$($expectation.Actual)', expected '$($expectation.Expected)'."
        }
    }

    if (-not $SkipAudioCheck) {
        $audio = @($probe.streams | Where-Object { $_.codec_type -eq 'audio' })[0]
        if (-not $audio) {
            throw 'ffprobe found no audio stream.'
        }
        if ($audio.codec_name -ne 'aac') {
            throw "Audio codec was '$($audio.codec_name)', expected 'aac'."
        }
        if ([int]$audio.sample_rate -ne 48000) {
            throw "Audio sample rate was '$($audio.sample_rate)', expected 48000."
        }
        if ([int]$audio.channels -ne 2) {
            throw "Audio channels were '$($audio.channels)', expected 2."
        }
    }

    Write-Host ''
    Write-Host 'PASS: automated Windows recording checks passed.' -ForegroundColor Green
    Write-Host 'MANUAL CHECKS STILL REQUIRED (not verified by this script):'
    Write-Host '  - tray left click opens settings; right-click menu start/stop/folder/quit'
    Write-Host '  - start/stop/failure balloons are visible'
    Write-Host '  - closing the settings window during recording leaves daemon/tray/OSC running'
    Write-Host '  - killing/hanging the settings GUI does not stop the daemon recording'
    Write-Host '  - tray Quit stops/finalizes the MP4 before the daemon exits'
    Write-Host '  - a second launch focuses the running settings window (no duplicate window)'
    Write-Host '  - autostart starts the daemon only and survives logout/login'
    Write-Host '  - staged folder or installed app starts after SmartScreen "More info" -> "Run"'
    Write-Host '  - release SHA256SUMS and latest.json.sig verify'
    Write-Host '  - auto-update check, confirmation, apply; NOT during recording'
    Write-Host '  - update with settings GUI open (and stalled GUI bound) closes the GUI and restarts through launcher semantics'
    Write-Host '  - real VRChat camera and audio path, if a test sender was used'
    exit 0
}
catch {
    Write-Host ''
    Write-Host "FAIL: $($_.Exception.Message)" -ForegroundColor Red
    $appLog = Read-Log $logErr
    if ($appLog) {
        Write-Host '--- application stderr (tail) ---'
        Write-Host (($appLog -split "`n" | Select-Object -Last 30) -join "`n")
    }
    exit 1
}
finally {
    # $appProcess is the recording daemon (--autostart), never a GUI window.
    # The recording was already finalized above; stop the remaining daemon.
    if ($appProcess -and -not $appProcess.HasExited) {
        try { Stop-Process -Id $appProcess.Id -Force -ErrorAction SilentlyContinue } catch { }
    }
    if ($senderProcess -and -not $senderProcess.HasExited) {
        try { Stop-Process -Id $senderProcess.Id -Force -ErrorAction SilentlyContinue } catch { }
    }
    Pop-Location
}

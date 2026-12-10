# SPDX-License-Identifier: GPL-3.0-or-later
<#
.SYNOPSIS
    Stage the trimmed Windows application and GStreamer runtime.

.DESCRIPTION
    Copies vrc-stream-recorder.exe, gstspout2.dll, the selected GStreamer
    plugins, the GStreamer core DLLs, the app-local Microsoft VC++ runtime,
    and the third-party license files into dist/windows. The resulting
    directory is what installer.iss packages.

    The plugin list lives in packaging/windows/gstreamer-plugins.txt and the
    minimum core runtime list in packaging/windows/gstreamer-dlls.txt. When
    dumpbin is available, PE dependencies are copied recursively. Otherwise
    every DLL in the GStreamer bin directory is copied; executables and
    documentation are never copied.

.PARAMETER GStreamerRoot
    GStreamer 1.28 MSVC x86_64 installation root. Defaults to
    $env:GSTREAMER_1_0_ROOT_MSVC_X86_64.

.PARAMETER TargetDir
    Cargo target directory containing the release build. Defaults to
    target/release, honoring CARGO_TARGET_DIR.

.EXAMPLE
    $env:GSTREAMER_1_0_ROOT_MSVC_X86_64 = 'C:\gstreamer\1.0\msvc_x86_64'
    cargo build --release -p vrc-app -p vrc-spout2src
    .\scripts\stage-windows.ps1
#>
[CmdletBinding()]
param(
    [string]$GStreamerRoot = $env:GSTREAMER_1_0_ROOT_MSVC_X86_64,
    [string]$TargetDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$distDir = Join-Path $repoRoot 'dist\windows'
$gstDist = Join-Path $distDir 'gst'
$binDist = Join-Path $gstDist 'bin'
$pluginDist = Join-Path $gstDist 'plugins'

function Read-NameList {
    param([Parameter(Mandatory)][string]$Path)

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "list file not found: $Path"
    }

    Get-Content -LiteralPath $Path |
        ForEach-Object { $_.Trim() } |
        Where-Object { $_ -and -not $_.StartsWith('#') }
}

function Copy-RequiredFile {
    param(
        [Parameter(Mandatory)][string]$Source,
        [Parameter(Mandatory)][string]$Destination
    )

    if (-not (Test-Path -LiteralPath $Source -PathType Leaf)) {
        throw "required file not found: $Source"
    }
    Copy-Item -LiteralPath $Source -Destination $Destination -Force
}

if (-not $GStreamerRoot) {
    throw 'GStreamerRoot is empty. Set GSTREAMER_1_0_ROOT_MSVC_X86_64 or pass -GStreamerRoot.'
}

$GStreamerRoot = (Resolve-Path -LiteralPath $GStreamerRoot).Path
$gstBin = Join-Path $GStreamerRoot 'bin'
$gstPlugins = Join-Path $GStreamerRoot 'lib\gstreamer-1.0'
if (-not (Test-Path -LiteralPath $gstBin -PathType Container)) {
    throw "GStreamer bin directory not found: $gstBin"
}
if (-not (Test-Path -LiteralPath $gstPlugins -PathType Container)) {
    throw "GStreamer plugin directory not found: $gstPlugins"
}

if (-not $TargetDir) {
    $TargetDir = if ($env:CARGO_TARGET_DIR) {
        $env:CARGO_TARGET_DIR
    } else {
        Join-Path $repoRoot 'target\release'
    }
}
$TargetDir = (Resolve-Path -LiteralPath $TargetDir).Path
$appExe = Join-Path $TargetDir 'vrc-stream-recorder.exe'
$spoutPlugin = Join-Path $TargetDir 'gstspout2.dll'
if (-not (Test-Path -LiteralPath $appExe -PathType Leaf)) {
    throw "application binary not found: $appExe (run cargo build --release -p vrc-app -p vrc-spout2src first)"
}
if (-not (Test-Path -LiteralPath $spoutPlugin -PathType Leaf)) {
    throw "Spout2 plugin not found: $spoutPlugin (run cargo build --release -p vrc-spout2src first)"
}

if (Test-Path -LiteralPath $distDir) {
    Remove-Item -LiteralPath $distDir -Recurse -Force
}
New-Item -ItemType Directory -Path $binDist -Force | Out-Null
New-Item -ItemType Directory -Path $pluginDist -Force | Out-Null

Copy-RequiredFile -Source $appExe -Destination (Join-Path $distDir 'vrc-stream-recorder.exe')
Copy-RequiredFile -Source $spoutPlugin -Destination (Join-Path $pluginDist 'gstspout2.dll')

$dllList = Read-NameList -Path (Join-Path $repoRoot 'packaging\windows\gstreamer-dlls.txt')
$pluginList = Read-NameList -Path (Join-Path $repoRoot 'packaging\windows\gstreamer-plugins.txt')
$optionalPluginList = Read-NameList -Path (Join-Path $repoRoot 'packaging\windows\gstreamer-plugins-optional.txt')

$copiedRuntime = New-Object System.Collections.Generic.List[string]
$copiedPlugins = New-Object System.Collections.Generic.List[string]
$copiedOptionalPlugins = New-Object System.Collections.Generic.List[string]

foreach ($name in $dllList) {
    $source = Join-Path $gstBin $name
    Copy-RequiredFile -Source $source -Destination (Join-Path $binDist $name)
    $copiedRuntime.Add((Join-Path $binDist $name))
}

foreach ($name in $pluginList) {
    $source = Join-Path $gstPlugins $name
    Copy-RequiredFile -Source $source -Destination (Join-Path $pluginDist $name)
    $copiedPlugins.Add((Join-Path $pluginDist $name))
}

foreach ($name in $optionalPluginList) {
    $source = Join-Path $gstPlugins $name
    if (Test-Path -LiteralPath $source -PathType Leaf) {
        $destination = Join-Path $pluginDist $name
        Copy-Item -LiteralPath $source -Destination $destination -Force
        $copiedOptionalPlugins.Add($destination)
    } else {
        Write-Host "    optional plugin not present: $name"
    }
}

# Copy non-system dependencies that dumpbin reports. The official GStreamer
# package keeps most transitive dependencies in bin; plugins in particular
# must never resolve against a separately installed GStreamer runtime.
$dumpbin = Get-Command dumpbin.exe -ErrorAction SilentlyContinue
if ($dumpbin) {
    $queue = New-Object System.Collections.Generic.Queue[string]
    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($file in @($appExe, $spoutPlugin) + $copiedRuntime + $copiedPlugins + $copiedOptionalPlugins) {
        $queue.Enqueue($file)
    }

    while ($queue.Count -gt 0) {
        $file = $queue.Dequeue()
        if (-not $seen.Add($file)) {
            continue
        }

        $lines = & $dumpbin.Source /nologo /dependents $file 2>&1
        if ($LASTEXITCODE -ne 0) {
            throw "dumpbin failed for $file with exit code $LASTEXITCODE`n$($lines -join "`n")"
        }

        foreach ($line in $lines) {
            if ($line -match '^\s+([A-Za-z0-9_.\-]+\.dll)\s*$') {
                $dependency = $Matches[1]
                $existing = Join-Path $binDist $dependency
                if (Test-Path -LiteralPath $existing -PathType Leaf) {
                    $queue.Enqueue($existing)
                    continue
                }

                $source = Join-Path $gstBin $dependency
                if (Test-Path -LiteralPath $source -PathType Leaf) {
                    $destination = Join-Path $binDist $dependency
                    Copy-Item -LiteralPath $source -Destination $destination -Force
                    $copiedRuntime.Add($destination)
                    $queue.Enqueue($destination)
                }
                # Anything not found in the GStreamer bin directory is a
                # Windows system DLL (kernel32, d3d11, mfplat, ...) and is not
                # redistributed.
            }
        }
    }
} else {
    Write-Warning 'dumpbin.exe not found; copying every GStreamer bin DLL instead of walking PE dependencies.'
    foreach ($dll in Get-ChildItem -LiteralPath $gstBin -Filter '*.dll' -File) {
        $destination = Join-Path $binDist $dll.Name
        if (-not (Test-Path -LiteralPath $destination -PathType Leaf)) {
            Copy-Item -LiteralPath $dll.FullName -Destination $destination -Force
            $copiedRuntime.Add($destination)
        }
    }
}

# Windows resolves the executable's import table before main(), so the
# GStreamer core DLLs must be next to vrc-stream-recorder.exe. Keep the planned
# gst\bin copies as well for layout, diagnostics, and plugin dependency
# discovery; solid compression makes the duplicate payload cheap.
foreach ($dll in Get-ChildItem -LiteralPath $binDist -Filter '*.dll' -File) {
    Copy-Item -LiteralPath $dll.FullName -Destination (Join-Path $distDir $dll.Name) -Force
}

# GStreamer MSVC binaries and the Rust executable use the Microsoft Visual C++
# runtime. A clean Windows 11 install does not guarantee the VC++ redistributable
# is present, so deploy the x64 runtime DLLs app-locally. Use the GStreamer bin
# copy when the package provides one, otherwise the build host's System32 copy.
$vcRuntimeNames = @('vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll')
foreach ($name in $vcRuntimeNames) {
    $source = @(
        (Join-Path $gstBin $name),
        (Join-Path $env:SystemRoot "System32\$name")
    ) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if (-not $source) {
        throw "required Visual C++ runtime DLL not found: $name (install the x64 VC++ redistributable on the build host)"
    }
    foreach ($destinationDir in @($distDir, $binDist)) {
        $destination = Join-Path $destinationDir $name
        if (-not (Test-Path -LiteralPath $destination -PathType Leaf)) {
            Copy-Item -LiteralPath $source -Destination $destination -Force
        }
    }
}

# Licenses: application, third-party notices, and the full texts referenced by
# the notices. Keep them next to the GStreamer runtime so the installed tree is
# self-describing.
Copy-RequiredFile -Source (Join-Path $repoRoot 'LICENSE') -Destination (Join-Path $distDir 'LICENSE')
Copy-RequiredFile -Source (Join-Path $repoRoot 'packaging\windows\THIRD_PARTY_LICENSES.txt') `
    -Destination (Join-Path $distDir 'THIRD_PARTY_LICENSES.txt')

$licenseFiles = @{
    'LICENSE-GStreamer-LGPL-2.1.txt'    = 'packaging\licenses\LGPL-2.1.txt'
    'LICENSE-x264-GPL-2.0.txt'          = 'packaging\licenses\GPL-2.0.txt'
    'LICENSE-FDK-AAC.txt'               = 'packaging\licenses\FDK-AAC.txt'
    'LICENSE-Spout2-BSD-2-Clause.txt'   = 'packaging\licenses\BSD-2-Clause-Spout2.txt'
    'LICENSE-NotoSansJP-OFL-1.1.txt'    = 'packaging\licenses\OFL-1.1-NotoSansJP.txt'
    'LICENSE-spout2src-LGPL-2.1.txt'    = 'crates\spout2src\LICENSE.LGPL-2.1'
}
foreach ($destinationName in $licenseFiles.Keys) {
    Copy-RequiredFile -Source (Join-Path $repoRoot $licenseFiles[$destinationName]) `
        -Destination (Join-Path $gstDist $destinationName)
}

$forbidden = Get-ChildItem -LiteralPath $distDir -Recurse -File |
    Where-Object { $_.Extension -in @('.exe', '.pdb', '.lib', '.a') -and $_.Name -ne 'vrc-stream-recorder.exe' }
if ($forbidden) {
    throw "unexpected executables or development files were staged:`n$($forbidden.FullName -join "`n")"
}

$runtimeBytes = ($copiedRuntime | ForEach-Object { (Get-Item -LiteralPath $_).Length } | Measure-Object -Sum).Sum
$pluginBytes = ($copiedPlugins | ForEach-Object { (Get-Item -LiteralPath $_).Length } | Measure-Object -Sum).Sum
$optionalBytes = if ($copiedOptionalPlugins.Count -gt 0) {
    ($copiedOptionalPlugins | ForEach-Object { (Get-Item -LiteralPath $_).Length } | Measure-Object -Sum).Sum
} else {
    0
}

Write-Host ("Staged {0}" -f $distDir)
Write-Host ("  runtime DLLs: {0} ({1:N1} MiB)" -f $copiedRuntime.Count, ($runtimeBytes / 1MB))
Write-Host ("  plugins:      {0} ({1:N1} MiB)" -f $copiedPlugins.Count, ($pluginBytes / 1MB))
Write-Host ("  optional:     {0} ({1:N1} MiB)" -f $copiedOptionalPlugins.Count, ($optionalBytes / 1MB))
Write-Host "Next: .\scripts\check-windows-stage.ps1"

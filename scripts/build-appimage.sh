#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Build the self-contained AppImage from the supplied GStreamer 1.28.8
# prefix. The bundled runtime is trimmed to the plugins used by the
# application; see packaging/linux/gstreamer-plugins.txt. Release builds
# require GSTREAMER_PREFIX and never stage the host GStreamer.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/lib/package-common.sh
source "$root/scripts/lib/package-common.sh"
# shellcheck source=scripts/lib/linux-appdir.sh
source "$root/scripts/lib/linux-appdir.sh"

appdir_only=0
skip_build="${VRC_SKIP_BUILD:-0}"
while (($# > 0)); do
    case "$1" in
        --appdir-only)
            appdir_only=1
            ;;
        --skip-build)
            skip_build=1
            ;;
        -h|--help)
            echo "usage: $0 [--appdir-only] [--skip-build]"
            exit 0
            ;;
        *)
            echo "unknown argument: $1" >&2
            exit 2
            ;;
    esac
    shift
done

version="${VRC_VERSION:-$(workspace_version "$root")}"
appdir="${APPIMAGE_APPDIR:-$root/dist/appimage/AppDir}"
output="$root/dist/VRCStreamRecorder-${version}-linux-x86_64.AppImage"

if [[ "$skip_build" != 1 ]]; then
    echo "==> cargo build --release -p vrc-app"
    cargo build --release -p vrc-app --manifest-path "$root/Cargo.toml"
fi

stage_linux_appdir "$appdir" "$root"

if [[ "$appdir_only" == 1 ]]; then
    echo "==> AppDir ready: $appdir"
    exit 0
fi

tool="${APPIMAGETOOL:-}"
if [[ -z "$tool" ]]; then
    tool="$(command -v appimagetool || true)"
fi
if [[ -z "$tool" ]]; then
    tool="$root/dist/.tools/appimagetool-x86_64.AppImage"
    if [[ ! -x "$tool" ]]; then
        url="${APPIMAGETOOL_URL:-https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage}"
        mkdir -p "$(dirname "$tool")"
        echo "==> downloading appimagetool from $url"
        if command -v curl >/dev/null 2>&1; then
            curl -fL --retry 3 --retry-delay 2 -o "$tool" "$url"
        elif command -v wget >/dev/null 2>&1; then
            wget -O "$tool" "$url"
        else
            echo "error: neither curl nor wget is available; install appimagetool or set APPIMAGETOOL" >&2
            exit 1
        fi
        chmod 0755 "$tool"
    fi
fi
if [[ ! -x "$tool" ]]; then
    echo "error: appimagetool is not executable: $tool" >&2
    exit 1
fi

mkdir -p "$root/dist"
rm -f "$output"
echo "==> packaging $output"
# APPIMAGE_EXTRACT_AND_RUN lets the AppImage tool run on hosts without FUSE.
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$tool" "$appdir" "$output"

if [[ ! -x "$output" ]]; then
    echo "error: AppImage was not produced: $output" >&2
    exit 1
fi
echo "==> $output"
ls -lh "$output"

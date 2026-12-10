#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Build the self-contained AppImage from the supplied GStreamer 1.28.8
# prefix. The bundled runtime is trimmed to the plugins used by the
# application; see packaging/linux/gstreamer-plugins.txt. Release builds
# require GSTREAMER_PREFIX and never stage the host GStreamer. The fallback
# appimagetool download is pinned to version 1.9.1 and verified by SHA-256.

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
    appimagetool_version="${APPIMAGETOOL_VERSION:-1.9.1}"
    default_url="https://github.com/AppImage/appimagetool/releases/download/${appimagetool_version}/appimagetool-x86_64.AppImage"
    # SHA-256 of appimagetool 1.9.1 x86_64 from the GitHub release digest.
    default_sha256="ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0"
    url="${APPIMAGETOOL_URL:-$default_url}"
    sha256="${APPIMAGETOOL_SHA256:-}"
    if [[ -z "$sha256" && "$appimagetool_version" == "1.9.1" && "$url" == "$default_url" ]]; then
        sha256="$default_sha256"
    fi
    if [[ -z "$sha256" ]]; then
        echo "error: APPIMAGETOOL_SHA256 is required when APPIMAGETOOL_URL is overridden" >&2
        exit 1
    fi
    if ! command -v sha256sum >/dev/null 2>&1; then
        echo "error: sha256sum is required to verify appimagetool" >&2
        exit 1
    fi

    tool="$root/dist/.tools/appimagetool-${appimagetool_version}-x86_64.AppImage"
    if [[ -x "$tool" ]]; then
        actual="$(sha256sum "$tool" | awk '{print $1}')"
        if [[ "$actual" != "$sha256" ]]; then
            echo "warning: cached appimagetool checksum mismatch; downloading again" >&2
            rm -f "$tool"
        fi
    fi
    if [[ ! -x "$tool" ]]; then
        mkdir -p "$(dirname "$tool")"
        partial="$tool.part"
        rm -f "$partial"
        echo "==> downloading appimagetool ${appimagetool_version} from $url"
        if command -v curl >/dev/null 2>&1; then
            curl -fL --retry 3 --retry-delay 2 -o "$partial" "$url"
        elif command -v wget >/dev/null 2>&1; then
            wget -O "$partial" "$url"
        else
            echo "error: neither curl nor wget is available; install appimagetool or set APPIMAGETOOL" >&2
            exit 1
        fi
        actual="$(sha256sum "$partial" | awk '{print $1}')"
        if [[ "$actual" != "$sha256" ]]; then
            rm -f "$partial"
            echo "error: appimagetool checksum mismatch: expected $sha256, got $actual" >&2
            exit 1
        fi
        chmod 0755 "$partial"
        mv -f "$partial" "$tool"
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

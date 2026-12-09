#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Build the portable tar.gz with the same bundled GStreamer 1.28.8 runtime as
# the AppImage. Release builds require GSTREAMER_PREFIX.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/lib/package-common.sh
source "$root/scripts/lib/package-common.sh"
# shellcheck source=scripts/lib/linux-appdir.sh
source "$root/scripts/lib/linux-appdir.sh"

skip_build="${VRC_SKIP_BUILD:-0}"
while (($# > 0)); do
    case "$1" in
        --skip-build)
            skip_build=1
            ;;
        -h|--help)
            echo "usage: $0 [--skip-build]"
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
appdir="$root/dist/tar/AppDir"
tarroot="$root/dist/tar/VRCStreamRecorder"
output="$root/dist/VRCStreamRecorder-${version}-linux-x86_64.tar.gz"

if [[ "$skip_build" != 1 ]]; then
    echo "==> cargo build --release -p vrc-app"
    cargo build --release -p vrc-app --manifest-path "$root/Cargo.toml"
fi

stage_linux_appdir "$appdir" "$root"

rm -rf "$tarroot"
mkdir -p "$tarroot"
cp -a "$appdir/." "$tarroot/"
# The plan's portable test invokes VRCStreamRecorder/vrc-stream-recorder
# directly. AppRun and the root launcher are the same POSIX script; AppRun
# supports AppImage and the root launcher works after extraction.
install -m 0755 "$tarroot/AppRun" "$tarroot/vrc-stream-recorder"
install -m 0644 "$root/README.md" "$tarroot/README.md"

mkdir -p "$root/dist"
rm -f "$output"
tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
    -czf "$output" -C "$root/dist/tar" VRCStreamRecorder

echo "==> $output"
ls -lh "$output"

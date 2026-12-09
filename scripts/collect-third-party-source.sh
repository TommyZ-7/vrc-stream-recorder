#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Collect the corresponding source for third-party code shipped in the
# Linux AppImage/tar.gz (GStreamer 1.24) and the Windows installer
# (GStreamer 1.28), plus x264. The resulting archive is uploaded as a release
# asset so every binary release has a complete source offer.
#
# Usage:
#   scripts/collect-third-party-source.sh --output dist --app-version 0.1.0
#   scripts/collect-third-party-source.sh --list
#
# The download step is intentionally not run by ordinary CI jobs; it runs only
# in the release publish job. `--list` prints the inventory without network
# access so the URLs and filenames can be reviewed locally.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

gstreamer_128="1.28.8"
gstreamer_124="1.24.2"
output="$root/dist"
app_version=""
x264_url="https://code.videolan.org/videolan/x264/-/archive/stable/x264-stable.tar.bz2"
x264_fallback_url="https://github.com/mirror/x264/archive/refs/heads/stable.tar.gz"
list_only=0

usage() {
    cat <<'EOF'
usage: collect-third-party-source.sh [options]

options:
  --output DIR              Output directory for third-party-source.tar.gz and
                            SOURCE-OFFER.txt (default: dist).
  --app-version VERSION     Application version recorded in the source offer.
                            Defaults to [workspace.package] version in Cargo.toml.
  --gstreamer-128 VERSION   GStreamer version bundled on Windows (default: 1.28.8).
  --gstreamer-124 VERSION   GStreamer version bundled in AppImage/tar.gz
                            (default: 1.24.2; the Ubuntu 24.04 runtime).
  --x264-url URL            Primary x264 source URL.
  --x264-fallback-url URL   Fallback x264 source URL.
  --list                    Print the source inventory and exit without
                            downloading anything.
  -h, --help                Show this help.
EOF
}

while (($# > 0)); do
    case "$1" in
        --output)
            output=$2
            shift 2
            ;;
        --app-version)
            app_version=$2
            shift 2
            ;;
        --gstreamer-128)
            gstreamer_128=$2
            shift 2
            ;;
        --gstreamer-124)
            gstreamer_124=$2
            shift 2
            ;;
        --x264-url)
            x264_url=$2
            shift 2
            ;;
        --x264-fallback-url)
            x264_fallback_url=$2
            shift 2
            ;;
        --list)
            list_only=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [[ -z "$app_version" ]]; then
    app_version="$(awk '
        /^\[workspace\.package\]/ { in_section = 1; next }
        /^\[/ { in_section = 0 }
        in_section && $1 == "version" {
            gsub(/"/, "", $3)
            print $3
            exit
        }
    ' "$root/Cargo.toml")"
fi
if [[ -z "$app_version" ]]; then
    echo "error: could not read the application version from Cargo.toml" >&2
    exit 1
fi

gstreamer_modules=(
    gstreamer
    gst-plugins-base
    gst-plugins-good
    gst-plugins-bad
    gst-plugins-ugly
    gst-libav
)

source_url_for() {
    local module=$1
    local version=$2
    printf 'https://gstreamer.freedesktop.org/src/%s/%s-%s.tar.xz\n' "$module" "$module" "$version"
}

print_inventory() {
    echo "VRC Stream Recorder corresponding source inventory"
    echo "  application: VRCStreamRecorder-${app_version}-source.tar.gz"
    echo "  GStreamer ${gstreamer_128} (Windows):"
    local module
    for module in "${gstreamer_modules[@]}"; do
        echo "    $(source_url_for "$module" "$gstreamer_128")"
    done
    echo "  GStreamer ${gstreamer_124} (AppImage/tar.gz):"
    for module in "${gstreamer_modules[@]}"; do
        echo "    $(source_url_for "$module" "$gstreamer_124")"
    done
    echo "  x264:"
    echo "    $x264_url"
    echo "    fallback: $x264_fallback_url"
    echo "  licenses: packaging/licenses, LICENSE, THIRD_PARTY_LICENSES.txt"
}

if [[ "$list_only" == 1 ]]; then
    print_inventory
    exit 0
fi

for tool in curl tar sha256sum; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "error: required tool not found: $tool" >&2
        exit 1
    fi
done

mkdir -p "$output"
output="$(cd "$output" && pwd)"
work="$(mktemp -d "${TMPDIR:-/tmp}/vrc-third-party-source.XXXXXX")"
trap 'rm -rf "$work"' EXIT

download() {
    local name=$1
    local url=$2
    local destination="$work/downloads/$name"
    mkdir -p "$work/downloads"
    echo "==> downloading $name"
    if ! curl -fL --retry 3 --retry-delay 2 --silent --show-error \
        --connect-timeout 30 --max-time 900 -o "$destination" "$url"; then
        rm -f "$destination"
        return 1
    fi
    if [[ ! -s "$destination" ]]; then
        echo "error: downloaded file is empty: $name" >&2
        return 1
    fi
    case "$name" in
        *.tar.xz|*.tar.gz|*.tar.bz2)
            if ! tar -tf "$destination" >/dev/null 2>&1; then
                echo "error: downloaded file is not a valid tar archive: $name" >&2
                return 1
            fi
            ;;
    esac
}

stage="$work/third-party-source"
mkdir -p "$stage/licenses"

# Download both GStreamer source sets. Keep the module/version directories so
# the archive is easy to audit.
for version in "$gstreamer_128" "$gstreamer_124"; do
    mkdir -p "$stage/gstreamer-$version"
    for module in "${gstreamer_modules[@]}"; do
        file="$module-$version.tar.xz"
        download "$file" "$(source_url_for "$module" "$version")"
        cp "$work/downloads/$file" "$stage/gstreamer-$version/$file"
    done
done

mkdir -p "$stage/x264"
x264_file="x264-stable.tar.bz2"
if ! download "$x264_file" "$x264_url"; then
    echo "warning: primary x264 URL failed; trying the mirror" >&2
    x264_file="x264-stable.tar.gz"
    download "$x264_file" "$x264_fallback_url"
fi
cp "$work/downloads/$x264_file" "$stage/x264/$x264_file"

# License texts shipped with the release assets.
cp "$root/LICENSE" "$stage/licenses/LICENSE"
cp "$root/packaging/linux/THIRD_PARTY_LICENSES.txt" "$stage/licenses/THIRD_PARTY_LICENSES-linux.txt"
cp "$root/packaging/windows/THIRD_PARTY_LICENSES.txt" "$stage/licenses/THIRD_PARTY_LICENSES-windows.txt"
cp "$root/packaging/licenses/LGPL-2.1.txt" "$stage/licenses/LICENSE-GStreamer-LGPL-2.1.txt"
cp "$root/packaging/licenses/GPL-2.0.txt" "$stage/licenses/LICENSE-x264-GPL-2.0.txt"
cp "$root/packaging/licenses/BSD-2-Clause-Spout2.txt" "$stage/licenses/LICENSE-Spout2-BSD-2-Clause.txt"
cp "$root/packaging/licenses/OFL-1.1-NotoSansJP.txt" "$stage/licenses/LICENSE-NotoSansJP-OFL-1.1.txt"
cp "$root/crates/ui/assets/fonts/OFL.txt" "$stage/licenses/OFL.txt"

cat > "$stage/README.txt" <<EOF
VRC Stream Recorder ${app_version} - corresponding source
=========================================================

This archive contains the source code for the third-party components that are
redistributed in the release packages:

  GStreamer ${gstreamer_128} (Windows installer; source for the bundled
  GStreamer runtime and plugins)
  GStreamer ${gstreamer_124} (Linux AppImage and tar.gz; source for the bundled
  GStreamer runtime and plugins)
  x264 (the GPL H.264 encoder used through the x264enc GStreamer plugin)

The application source is published separately as
VRCStreamRecorder-${app_version}-source.tar.gz. The application is licensed
under GPL-3.0-or-later. GStreamer is LGPL-2.1-or-later unless a module states
otherwise. x264 is GPL-2.0-or-later.

The source archives are the upstream release tarballs. Their SHA-256 values are
recorded in SHA256SUMS inside this archive. The license texts shipped with the
packages are under licenses/.

No warranty is provided by the copyright holders. See the license texts for the
exact terms.
EOF

(
    cd "$stage"
    find . -type f ! -name SHA256SUMS -print0 |
        LC_ALL=C sort -z |
        xargs -0 sha256sum > SHA256SUMS
)

archive_name="third-party-source.tar.gz"
rm -f "$output/$archive_name"
tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
    -czf "$output/$archive_name" -C "$work" third-party-source

cat > "$output/SOURCE-OFFER.txt" <<EOF
VRC Stream Recorder ${app_version} - source code offer
=====================================================

This release includes the complete corresponding source for the GPL/LGPL
components distributed in its packages:

  VRCStreamRecorder-${app_version}-source.tar.gz
      The application source at the release tag.

  third-party-source.tar.gz
      GStreamer ${gstreamer_128} source (Windows installer)
      GStreamer ${gstreamer_124} source (Linux AppImage/tar.gz)
      x264 source
      License texts

The application is GPL-3.0-or-later. GStreamer is LGPL-2.1-or-later unless a
module states otherwise. x264 is GPL-2.0-or-later. The deb and Arch packages use
the distribution's GStreamer and do not redistribute it; their source is
available from the distribution.

The archives are also available from this GitHub release. If you received a
binary without the source archive, open an issue at
https://github.com/TommyZ-7/vrc-stream-recorder/issues and we will provide the
corresponding source.

No warranty is provided by the copyright holders.
EOF

echo "==> $output/$archive_name"
ls -lh "$output/$archive_name"
echo "==> $output/SOURCE-OFFER.txt"

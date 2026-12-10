#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Collect the corresponding source for third-party code shipped in every
# VRC Stream Recorder package:
#   - GStreamer 1.28.8 for the Windows installer and the Ubuntu portable
#     deb / AppImage / tar.gz packages;
#   - the native Arch Linux GStreamer version for the Arch package (detected by
#     the release workflow and passed explicitly);
#   - x264.
# The resulting archive is uploaded as a release asset so every binary release
# has a complete source offer.
#
# The Arch package does not bundle the portable 1.28.8 prefix. When the exact
# Arch package version is known, this script includes the matching upstream
# GStreamer monorepo tarball and the Arch packaging archive (PKGBUILD and
# patches) so the offer matches that package instead of advertising 1.28.8.
#
# Usage:
#   scripts/collect-third-party-source.sh --output dist --app-version 0.2.2
#   scripts/collect-third-party-source.sh --output dist --app-version 0.2.2 \
#     --arch-gstreamer 1.28.9 --arch-gstreamer-package-version 1.28.9-3
#   scripts/collect-third-party-source.sh --list
#
# The download step is intentionally not run by ordinary CI jobs; it runs only
# in the release publish job. `--list` prints the inventory without network
# access so the URLs and filenames can be reviewed locally.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

gstreamer_version="1.28.8"
arch_gstreamer_version=""
arch_gstreamer_package_version=""
arch_gstreamer_packages=""
output="$root/dist"
app_version=""
x264_url="https://code.videolan.org/videolan/x264/-/archive/stable/x264-stable.tar.bz2"
x264_fallback_url="https://github.com/mirror/x264/archive/refs/heads/stable.tar.gz"
list_only=0

usage() {
    cat <<'EOF'
usage: collect-third-party-source.sh [options]

options:
  --output DIR              Output directory for third-party-source.tar.gz
                            (default: dist). SOURCE-OFFER.txt is written inside
                            the archive, not as a separate release asset.
  --app-version VERSION     Application version recorded in the source offer.
                            Defaults to [workspace.package] version in Cargo.toml.
  --gstreamer VERSION       GStreamer version bundled in the Windows installer
                            and Ubuntu portable packages (default: 1.28.8).
                            --gstreamer-128 is an alias.
  --arch-gstreamer VERSION  Upstream GStreamer version used by the native Arch
                            package (for example 1.28.9). Requires
                            --arch-gstreamer-package-version.
  --arch-gstreamer-package-version VERSION
                            Exact Arch package version, including pkgrel
                            (for example 1.28.9-3). Used to pin the Arch
                            packaging archive URL.
  --arch-gstreamer-packages LIST
                            Optional semicolon-separated name=version list from
                            `pacman -Q` for the GStreamer/PipeWire packages
                            staged by the Arch build. Recorded in provenance.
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
        --gstreamer|--gstreamer-128)
            gstreamer_version=$2
            shift 2
            ;;
        --arch-gstreamer)
            arch_gstreamer_version=$2
            shift 2
            ;;
        --arch-gstreamer-package-version)
            arch_gstreamer_package_version=$2
            shift 2
            ;;
        --arch-gstreamer-packages)
            arch_gstreamer_packages=$2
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

if [[ -n "$arch_gstreamer_version" || -n "$arch_gstreamer_package_version" ]]; then
    if [[ -z "$arch_gstreamer_version" || -z "$arch_gstreamer_package_version" ]]; then
        echo "error: --arch-gstreamer and --arch-gstreamer-package-version must be used together" >&2
        exit 2
    fi
    if [[ "$arch_gstreamer_package_version" != "$arch_gstreamer_version"-* ]]; then
        echo "error: --arch-gstreamer-package-version must start with the upstream version: $arch_gstreamer_package_version" >&2
        exit 2
    fi
fi
if [[ -n "$arch_gstreamer_packages" && -z "$arch_gstreamer_version" ]]; then
    echo "error: --arch-gstreamer-packages requires --arch-gstreamer and --arch-gstreamer-package-version" >&2
    exit 2
fi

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

arch_upstream_source_url() {
    local module=$1
    local version=$2
    printf 'https://gstreamer.freedesktop.org/src/%s/%s-%s.tar.xz\n' "$module" "$module" "$version"
}

arch_packaging_source_url() {
    printf 'https://gitlab.archlinux.org/archlinux/packaging/packages/gstreamer/-/archive/%s.tar.gz\n' "$1"
}

print_inventory() {
    echo "VRC Stream Recorder corresponding source inventory"
    echo "  application: VRCStreamRecorder-${app_version}-source.tar.gz"
    echo "  GStreamer ${gstreamer_version} (Windows installer and Ubuntu portable packages):"
    local module
    for module in "${gstreamer_modules[@]}"; do
        echo "    $(source_url_for "$module" "$gstreamer_version")"
    done
    if [[ -n "$arch_gstreamer_version" ]]; then
        echo "  Arch native GStreamer ${arch_gstreamer_version} (package ${arch_gstreamer_package_version}):"
        local arch_module
        for arch_module in "${gstreamer_modules[@]}"; do
            echo "    $(arch_upstream_source_url "$arch_module" "$arch_gstreamer_version")"
        done
        echo "    $(arch_packaging_source_url "$arch_gstreamer_package_version")"
    else
        echo "  Arch native GStreamer: exact version is recorded from the Arch build"
        echo "    when --arch-gstreamer and --arch-gstreamer-package-version are passed."
    fi
    echo "  x264:"
    echo "    $x264_url"
    echo "    fallback: $x264_fallback_url"
    echo "  licenses: packaging/licenses, LICENSE, THIRD_PARTY_LICENSES.txt, BUNDLED_LIBRARIES.txt"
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
# SOURCE-OFFER.txt belongs inside the archive; remove a stale standalone copy
# left by older versions of this script so it cannot become a release asset.
rm -f "$output/SOURCE-OFFER.txt"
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

# Download the GStreamer source set used by the Windows installer and the
# Ubuntu portable packages. Keep the module/version directory so the archive is
# easy to audit.
mkdir -p "$stage/gstreamer-$gstreamer_version"
for module in "${gstreamer_modules[@]}"; do
    file="$module-$gstreamer_version.tar.xz"
    download "$file" "$(source_url_for "$module" "$gstreamer_version")"
    cp "$work/downloads/$file" "$stage/gstreamer-$gstreamer_version/$file"
done

# The Arch package stages Arch's native GStreamer packages. Include the exact
# upstream monorepo source and the matching Arch packaging archive (PKGBUILD
# and patches) when the release workflow supplies the detected version. Never
# label the portable 1.28.8 source as the Arch source.
if [[ -n "$arch_gstreamer_version" ]]; then
    arch_dir="$stage/arch-gstreamer-$arch_gstreamer_package_version"
    mkdir -p "$arch_dir"
    for arch_module in "${gstreamer_modules[@]}"; do
        arch_upstream_file="$arch_module-$arch_gstreamer_version.tar.xz"
        download "$arch_upstream_file" "$(arch_upstream_source_url "$arch_module" "$arch_gstreamer_version")"
        cp "$work/downloads/$arch_upstream_file" "$arch_dir/$arch_upstream_file"
    done
    arch_packaging_file="gstreamer-$arch_gstreamer_package_version.tar.gz"
    download "$arch_packaging_file" "$(arch_packaging_source_url "$arch_gstreamer_package_version")"
    # Do not use `grep -q` here: with `set -o pipefail`, grep exits early,
    # tar receives SIGPIPE, and a perfectly valid archive is rejected.
    if ! tar -tf "$work/downloads/$arch_packaging_file" | grep -F '/PKGBUILD' >/dev/null; then
        echo "error: Arch packaging archive does not contain PKGBUILD: $arch_packaging_file" >&2
        exit 1
    fi
    cp "$work/downloads/$arch_packaging_file" "$arch_dir/$arch_packaging_file"
fi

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
cp "$root/packaging/linux/BUNDLED_LIBRARIES.txt" "$stage/licenses/BUNDLED_LIBRARIES-linux.txt"
cp "$root/packaging/windows/THIRD_PARTY_LICENSES.txt" "$stage/licenses/THIRD_PARTY_LICENSES-windows.txt"
cp "$root/packaging/licenses/LGPL-2.1.txt" "$stage/licenses/LICENSE-GStreamer-LGPL-2.1.txt"
cp "$root/packaging/licenses/LGPL-2.1-glib.txt" "$stage/licenses/LICENSE-glib-LGPL-2.1.txt"
cp "$root/packaging/licenses/LGPL-2.1-libpulse.txt" "$stage/licenses/LICENSE-libpulse-LGPL-2.1.txt"
cp "$root/packaging/licenses/GPL-2.0.txt" "$stage/licenses/LICENSE-x264-GPL-2.0.txt"
cp "$root/packaging/licenses/GPL-2.0-libx264.txt" "$stage/licenses/LICENSE-libx264-GPL-2.0.txt"
cp "$root/packaging/licenses/FDK-AAC.txt" "$stage/licenses/LICENSE-FDK-AAC.txt"
cp "$root/packaging/licenses/Apache-2.0.txt" "$stage/licenses/LICENSE-Apache-2.0.txt"
cp "$root/packaging/licenses/MIT-PipeWire.txt" "$stage/licenses/LICENSE-PipeWire-MIT.txt"
cp "$root/packaging/licenses/BSD-2-Clause-Spout2.txt" "$stage/licenses/LICENSE-Spout2-BSD-2-Clause.txt"
cp "$root/packaging/licenses/OFL-1.1-NotoSansJP.txt" "$stage/licenses/LICENSE-NotoSansJP-OFL-1.1.txt"
cp "$root/crates/ui/assets/fonts/OFL.txt" "$stage/licenses/OFL.txt"

if [[ -n "$arch_gstreamer_version" ]]; then
    arch_gstreamer_label="GStreamer ${arch_gstreamer_version} (Arch package ${arch_gstreamer_package_version})"
    arch_gstreamer_upstreams=""
    for arch_module in "${gstreamer_modules[@]}"; do
        arch_gstreamer_upstreams+="      $(arch_upstream_source_url "$arch_module" "$arch_gstreamer_version")"$'\n'
    done
    arch_gstreamer_section="  ${arch_gstreamer_label}
      upstream:
${arch_gstreamer_upstreams}      Arch packaging (PKGBUILD and patches):
        $(arch_packaging_source_url "$arch_gstreamer_package_version")"
    arch_gstreamer_note="The Arch package uses Arch's native GStreamer ${arch_gstreamer_version}
(package ${arch_gstreamer_package_version}). The upstream GStreamer module
sources and Arch packaging archive are included under
arch-gstreamer-${arch_gstreamer_package_version}/."
else
    arch_gstreamer_label="native Arch GStreamer (exact version not supplied to this collector)"
    arch_gstreamer_section="  ${arch_gstreamer_label}
      No 1.28.8 source is claimed for the Arch package. The release workflow
      records the exact Arch version; see ARCH-GSTREAMER-PROVENANCE.txt."
    arch_gstreamer_note="The Arch package uses Arch's native GStreamer, not the portable 1.28.8
prefix. This archive did not receive the exact Arch package version, so it does
not claim that the 1.28.8 source also covers Arch. See
ARCH-GSTREAMER-PROVENANCE.txt and the matching Arch Linux package repository."
fi

cat > "$stage/ARCH-GSTREAMER-PROVENANCE.txt" <<EOF
VRC Stream Recorder ${app_version} - Arch Linux native GStreamer provenance
===========================================================================

The Arch package is built in an Arch Linux container and bundles a private copy
of the native Arch GStreamer runtime. It does not bundle the Windows/Ubuntu
portable GStreamer ${gstreamer_version} prefix.

Arch GStreamer upstream version: ${arch_gstreamer_version:-not supplied to this collector}
Arch GStreamer package version:  ${arch_gstreamer_package_version:-not supplied to this collector}
Arch packages recorded by the build:
$(if [[ -n "$arch_gstreamer_packages" ]]; then
    printf '%s\n' "$arch_gstreamer_packages" | tr ';' '\n' | sed 's/^/  /'
else
    echo "  (not supplied; see the Arch package database for the exact build versions)"
fi)

Pinned upstream sources:
$(if [[ -n "$arch_gstreamer_version" ]]; then
    for arch_module in "${gstreamer_modules[@]}"; do
        echo "  $(arch_upstream_source_url "$arch_module" "$arch_gstreamer_version")"
    done
else
    echo "  (not recorded)"
fi)
Pinned Arch packaging source (PKGBUILD, patches, checksums):
  $(if [[ -n "$arch_gstreamer_package_version" ]]; then arch_packaging_source_url "$arch_gstreamer_package_version"; else echo "(not recorded)"; fi)

${arch_gstreamer_note}

The Arch package also bundles distro libraries such as libpipewire, libpulse,
glib, libfdk-aac, libx264, and libva. They are unmodified Arch Linux binaries;
their exact package names, source package names, licenses, and upstream URLs are
listed in licenses/BUNDLED_LIBRARIES-linux.txt. Their corresponding source is
available from the Arch Linux package repositories at the exact build package
versions (the GStreamer/PipeWire versions are recorded above; the inventory
lists the remaining packages). This file does not claim that every distro
source tarball is present in this archive.
EOF

cat > "$stage/DISTRO-SOURCE-PROVENANCE.txt" <<EOF
VRC Stream Recorder ${app_version} - distro-provided bundled libraries
======================================================================

The portable Linux prefix (deb / AppImage / tar.gz) is built on Ubuntu 24.04.
Its non-excluded ELF dependencies are copied from the Ubuntu 24.04 build host.
The Arch package is built natively in an Arch Linux container and stages the
same kind of private runtime from ${arch_gstreamer_label} and dependency
packages.

The complete inventory with Arch package names, Ubuntu 24.04 source package
names, license identifiers, and upstream source URLs is
licenses/BUNDLED_LIBRARIES-linux.txt (also installed in each package as
/usr/share/doc/vrc-stream-recorder/BUNDLED_LIBRARIES.txt). It covers glib,
libpulse, libpipewire/libspa, libfdk-aac, libx264, systemd/libudev, libdrm,
libsndfile, lame, mpg123, opus, vorbis, FLAC, libasyncns, alsa-lib, bluez,
fftw, tiff, webp, webrtc-audio-processing, and the other linked distro
libraries.

Those libraries are unmodified distribution binaries. Their source packages
are identified by the exact package names/URLs in that inventory and are
available from the matching Ubuntu 24.04 archive or Arch Linux repository
versions. They are not duplicated in third-party-source.tar.gz; the GStreamer
source sets listed in README.txt and the x264 source are included.

This file is a provenance statement and package inventory, not a claim that
every distro source tarball is present in this archive.
EOF

cat > "$stage/README.txt" <<EOF
VRC Stream Recorder ${app_version} - corresponding source
=========================================================

This archive contains the source code for the third-party components that are
redistributed in the release packages:

${arch_gstreamer_section}
  GStreamer ${gstreamer_version} (Windows installer and Ubuntu portable
  deb / AppImage / tar.gz packages; source for the bundled runtime and plugins)
  x264 (the GPL H.264 encoder used through the x264enc GStreamer plugin)

${arch_gstreamer_note}

The application source is published separately as
VRCStreamRecorder-${app_version}-source.tar.gz. The application is licensed
under GPL-3.0-or-later. GStreamer is LGPL-2.1-or-later unless a module states
otherwise. x264 is GPL-2.0-or-later. PipeWire and the PipeWire GStreamer
plugin are MIT licensed.

The source archives are the upstream release tarballs. Their SHA-256 values are
recorded in SHA256SUMS inside this archive. The license texts shipped with the
packages are under licenses/. SOURCE-OFFER.txt is also inside this archive, not
a separate release asset.

No warranty is provided by the copyright holders. See the license texts for the
exact terms.
EOF

cat > "$stage/SOURCE-OFFER.txt" <<EOF
VRC Stream Recorder ${app_version} - source code offer
=====================================================

This release provides the source offer for the GPL/LGPL components distributed
in its packages. The following source is included:

  VRCStreamRecorder-${app_version}-source.tar.gz
      The application source at the release tag.

  third-party-source.tar.gz
      GStreamer ${gstreamer_version} source (Windows installer and Ubuntu
      portable deb / AppImage / tar.gz packages)
      ${arch_gstreamer_label}
      x264 source
      License texts
      BUNDLED_LIBRARIES-linux.txt (distro library inventory)
      DISTRO-SOURCE-PROVENANCE.txt (distro-provided bundled libraries)
      ARCH-GSTREAMER-PROVENANCE.txt (Arch native GStreamer provenance)

The application is GPL-3.0-or-later. GStreamer is LGPL-2.1-or-later unless a
module states otherwise. x264 is GPL-2.0-or-later. The Linux packages bundle
GStreamer and do not use a distribution GStreamer runtime.

The archive includes the GStreamer and x264 corresponding source. Other
bundled LGPL libraries (glib, libpulse, libpipewire/libspa, libfdk-aac,
systemd/libudev, libdrm, libsndfile, lame, mpg123, opus, vorbis, FLAC,
libasyncns, and the rest of the linked distro libraries) are unmodified
binaries from the matching Ubuntu 24.04 archive (portable prefix) or Arch
Linux package repository (Arch package). Their exact package/source
inventory is in licenses/BUNDLED_LIBRARIES-linux.txt and
DISTRO-SOURCE-PROVENANCE.txt, with package names, licenses, and upstream URLs.
Their source is covered by the distro source locations for those package
versions; it is not duplicated in this archive. The GStreamer source sets
listed above and the x264 source are included here. This is an explicit
distro-source provenance offer, not a claim that every distro source tarball
is present in this archive.

The archives are also available from this GitHub release. If you received a
binary without the source archive, open an issue at
https://github.com/TommyZ-7/vrc-stream-recorder/issues and we will provide the
corresponding source.

No warranty is provided by the copyright holders.
EOF

# Rehash now that SOURCE-OFFER.txt is inside the archive.
archive_name="third-party-source.tar.gz"
(
    cd "$stage"
    find . -type f ! -name SHA256SUMS -print0 |
        LC_ALL=C sort -z |
        xargs -0 sha256sum > SHA256SUMS
)
rm -f "$output/$archive_name"
tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
    -czf "$output/$archive_name" -C "$work" third-party-source

echo "==> $output/$archive_name"
ls -lh "$output/$archive_name"
echo "==> SOURCE-OFFER.txt is inside the archive"

#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Build the Ubuntu 24.04 amd64 deb package. The app and a private GStreamer
# 1.28.8 runtime are installed under /opt/vrc-stream-recorder; the package has
# no system GStreamer runtime dependency.
#
# Release builds require GSTREAMER_PREFIX. Development builds may set
# VRC_DEV_ALLOW_SYSTEM_GSTREAMER=1 (or GSTREAMER_PREFIX=/usr); those packages
# must be labelled dev and are not Ubuntu acceptance.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/lib/package-common.sh
source "$root/scripts/lib/package-common.sh"
# shellcheck source=scripts/lib/linux-private-runtime.sh
source "$root/scripts/lib/linux-private-runtime.sh"

version="${VRC_VERSION:-$(workspace_version "$root")}"
stage="$root/dist/deb/vrc-stream-recorder_${version}_amd64"
output="$root/dist/VRCStreamRecorder-${version}-linux-x86_64.deb"
private_root="$stage/opt/vrc-stream-recorder"

echo "==> cargo build --release -p vrc-app"
cargo build --release -p vrc-app --manifest-path "$root/Cargo.toml"

rm -rf "$stage"
mkdir -p "$stage"

# The private runtime stage creates /opt/vrc-stream-recorder, so install it
# before adding the application binary there.
stage_linux_private_runtime "$root" "$private_root"
install -Dm755 "$root/target/release/vrc-stream-recorder" "$private_root/vrc-stream-recorder"
if command -v strip >/dev/null 2>&1; then
    strip --strip-unneeded "$private_root/vrc-stream-recorder"
fi
# The runtime stage only walks plugin/scanner dependencies. The application
# binary links glib/gio directly, so copy its private closure too.
vrc_copy_elf_dependencies "$private_root/vrc-stream-recorder"
# Debian's lintian requires shared objects to be non-executable. GStreamer's
# install tree marks plugins 0755; dlopen does not need the executable bit.
find "$private_root" -type f -name '*.so*' -exec chmod 0644 {} +
install_linux_private_launcher "$root" "$stage/usr/bin/vrc-stream-recorder"

# Static package payload: desktop entry, icon, copyright, changelog template.
cp -a "$root/packaging/linux/deb/." "$stage/"

installed_size="$(du -sk "$stage" | awk '{print $1}')"
sed \
    -e "s/__VERSION__/$version/g" \
    -e "s/__INSTALLED_SIZE__/$installed_size/g" \
    "$root/packaging/linux/deb/DEBIAN/control" > "$stage/DEBIAN/control"
chmod 0644 "$stage/DEBIAN/control"
chmod 0755 "$stage/DEBIAN/postinst" "$stage/DEBIAN/postrm"

changelog="$stage/usr/share/doc/vrc-stream-recorder/changelog"
sed \
    -e "s/__VERSION__/$version/g" \
    -e "s/__DATE__/$(LC_ALL=C date -R)/g" \
    "$changelog" | gzip -9n > "$stage/usr/share/doc/vrc-stream-recorder/changelog.Debian.gz"
rm -f "$changelog"

copy_linux_licenses "$root" "$stage/usr/share/doc/vrc-stream-recorder"

# dpkg-deb does not generate md5sums for a hand-built tree.
(
    cd "$stage"
    find usr opt -type f -print0 | LC_ALL=C sort -z | xargs -0 md5sum > DEBIAN/md5sums
)
chmod 0644 "$stage/DEBIAN/md5sums"

mkdir -p "$root/dist"
if command -v dpkg-deb >/dev/null 2>&1; then
    dpkg-deb --build --root-owner-group -Zxz "$stage" "$output"
    dpkg-deb --info "$output" >/dev/null
    dpkg-deb --contents "$output" >/dev/null
else
    # Minimal Debian package writer for hosts without dpkg-deb (for example an
    # Arch development machine). The CI job uses dpkg-deb on Ubuntu 24.04.
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    printf '2.0\n' > "$tmp/debian-binary"
    # The control archive's members are relative to DEBIAN/ (./control,
    # ./postinst, ...), not nested under a DEBIAN directory.
    tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
        -C "$stage/DEBIAN" -czf "$tmp/control.tar.gz" .
    tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
        -C "$stage" --exclude='./DEBIAN' -czf "$tmp/data.tar.gz" .
    (
        cd "$tmp"
        ar rcs "$output" debian-binary control.tar.gz data.tar.gz
    )
    echo "warning: dpkg-deb is unavailable; wrote the package with ar/tar instead" >&2
fi

echo "==> $output"
ls -lh "$output"

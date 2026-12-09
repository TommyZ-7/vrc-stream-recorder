#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Shared AppDir staging for the AppImage and portable tar.gz packages. This
# file is sourced, and expects package-common.sh to be sourced first.
#
# Release staging requires GSTREAMER_PREFIX and copies only that prefix. There
# is no host GStreamer search in release mode.

set -euo pipefail

# shellcheck source=scripts/lib/linux-runtime.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/linux-runtime.sh"

# Build a complete portable tree:
#   <appdir>/AppRun, <appdir>/<app-id>.desktop, <appdir>/<app-id>.png
#   <appdir>/usr/bin/vrc-stream-recorder
#   <appdir>/usr/lib/x86_64-linux-gnu/*.so*
#   <appdir>/usr/lib/x86_64-linux-gnu/gstreamer-1.0/*.so + gst-plugin-scanner
#   <appdir>/usr/lib/spa-0.2/*
#   <appdir>/usr/share/{applications,icons,doc}
stage_linux_appdir() {
    local appdir=$1
    local root=$2

    local plugin_dir lib_dir spa_dir scanner
    if [[ -z "${GSTREAMER_PLUGIN_DIR:-}" ]]; then
        local prefix
        if ! prefix="$(linux_gstreamer_prefix)"; then
            return 1
        fi
        if [[ "$prefix" == /usr || "$prefix" == /usr/local ]] &&
            [[ "${VRC_NATIVE_GSTREAMER_PREFIX:-0}" != 1 ]]; then
            _vrc_warn_dev_prefix "$prefix"
        fi
    fi
    if ! plugin_dir="$(linux_gstreamer_plugin_dir)"; then
        return 1
    fi
    if ! lib_dir="$(linux_gstreamer_lib_dir "$plugin_dir")"; then
        return 1
    fi
    if ! spa_dir="$(linux_gstreamer_spa_dir "$plugin_dir")"; then
        return 1
    fi
    if ! scanner="$(linux_gstreamer_scanner "$plugin_dir")"; then
        return 1
    fi

    echo "==> staging AppDir: $appdir"
    echo "    GStreamer plugins: $plugin_dir"
    echo "    GStreamer libraries: $lib_dir"
    echo "    SPA plugins: $spa_dir"

    rm -rf "$appdir"
    install -d \
        "$appdir/usr/bin" \
        "$appdir/usr/lib/x86_64-linux-gnu/gstreamer-1.0" \
        "$appdir/usr/share/applications" \
        "$appdir/usr/share/icons/hicolor/128x128/apps" \
        "$appdir/usr/share/doc/vrc-stream-recorder"

    install -m 0755 "$root/target/release/vrc-stream-recorder" "$appdir/usr/bin/vrc-stream-recorder"
    if command -v strip >/dev/null 2>&1; then
        strip --strip-unneeded "$appdir/usr/bin/vrc-stream-recorder"
    fi

    install -m 0755 "$root/packaging/linux/appimage/AppRun" "$appdir/AppRun"
    install -m 0644 "$root/packaging/linux/deb/usr/share/applications/io.github.tommyz7.VRCStreamRecorder.desktop" \
        "$appdir/usr/share/applications/io.github.tommyz7.VRCStreamRecorder.desktop"
    install -m 0644 "$root/packaging/linux/deb/usr/share/icons/hicolor/128x128/apps/io.github.tommyz7.VRCStreamRecorder.png" \
        "$appdir/usr/share/icons/hicolor/128x128/apps/io.github.tommyz7.VRCStreamRecorder.png"

    # appimagetool wants the desktop file and icon at the AppDir root, with the
    # icon name matching the desktop file's Icon= key.
    install -m 0644 "$appdir/usr/share/applications/io.github.tommyz7.VRCStreamRecorder.desktop" \
        "$appdir/io.github.tommyz7.VRCStreamRecorder.desktop"
    install -m 0644 "$appdir/usr/share/icons/hicolor/128x128/apps/io.github.tommyz7.VRCStreamRecorder.png" \
        "$appdir/io.github.tommyz7.VRCStreamRecorder.png"
    ln -sfn "io.github.tommyz7.VRCStreamRecorder.png" "$appdir/.DirIcon"

    local dest_plugins="$appdir/usr/lib/x86_64-linux-gnu/gstreamer-1.0"
    VRC_LIB_SEARCH_PATH="$lib_dir"
    VRC_LIB_DEST="$appdir/usr/lib/x86_64-linux-gnu"
    VRC_SEEN_LIBS=()

    vrc_stage_gstreamer_plugins "$root" "$plugin_dir" "$dest_plugins"

    install -m 0755 "$scanner" "$dest_plugins/gst-plugin-scanner"

    # Copy the SPA client plugins so a bundled libpipewire does not depend on
    # the build host's absolute /usr/lib path.
    cp -a "$spa_dir" "$appdir/usr/lib/spa-0.2"

    # Copy non-system shared libraries for the binary, plugins, and scanner.
    vrc_copy_elf_dependencies "$appdir/usr/bin/vrc-stream-recorder"
    local plugin
    for plugin in "$dest_plugins"/*.so; do
        vrc_copy_elf_dependencies "$plugin"
    done
    vrc_copy_elf_dependencies "$dest_plugins/gst-plugin-scanner"

    # SPA plugins can also carry non-system dependencies (for example ALSA or
    # Bluetooth codec libraries); copy them into the same private lib dir.
    local spa_plugin
    while IFS= read -r -d '' spa_plugin; do
        vrc_copy_elf_dependencies "$spa_plugin"
    done < <(find "$appdir/usr/lib/spa-0.2" -type f -name '*.so*' -print0)

    copy_linux_licenses "$root" "$appdir/usr/share/doc/vrc-stream-recorder"
    install -m 0644 "$root/README.md" "$appdir/usr/share/doc/vrc-stream-recorder/README.md"

    local library_count=${#VRC_SEEN_LIBS[@]}
    echo "    bundled plugins: $VRC_STAGED_REQUIRED_PLUGINS required, $VRC_STAGED_OPTIONAL_PLUGINS optional"
    echo "    bundled libraries: $library_count"
}

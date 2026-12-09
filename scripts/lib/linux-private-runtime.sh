#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Private GStreamer runtime staging for the deb and Arch packages. This file
# is sourced, and expects package-common.sh to be sourced first.
#
# Layout:
#   <dest>/lib/*.so*
#   <dest>/lib/gstreamer-1.0/*.so
#   <dest>/libexec/gstreamer-1.0/gst-plugin-scanner
#   <dest>/spa-0.2/*
#   <dest>/share/licenses/... (caller installs the app licenses)

set -euo pipefail

# shellcheck source=scripts/lib/linux-runtime.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/linux-runtime.sh"

# Stage only the supplied GStreamer prefix under dest. Release builds never
# search the host for GStreamer.
stage_linux_private_runtime() {
    local root=$1
    local dest=$2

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

    echo "==> staging private GStreamer runtime: $dest"
    echo "    GStreamer plugins: $plugin_dir"
    echo "    GStreamer libraries: $lib_dir"
    echo "    SPA plugins: $spa_dir"
    echo "    scanner: $scanner"

    rm -rf "$dest"
    install -d \
        "$dest/lib" \
        "$dest/lib/gstreamer-1.0" \
        "$dest/libexec/gstreamer-1.0" \
        "$dest/spa-0.2"

    VRC_LIB_SEARCH_PATH="$lib_dir"
    VRC_LIB_DEST="$dest/lib"
    VRC_SEEN_LIBS=()

    vrc_stage_gstreamer_plugins "$root" "$plugin_dir" "$dest/lib/gstreamer-1.0"
    install -m 0755 "$scanner" "$dest/libexec/gstreamer-1.0/gst-plugin-scanner"
    cp -a "$spa_dir/." "$dest/spa-0.2/"

    # Copy the non-excluded dependencies of every plugin and the scanner. This
    # pulls in libgstreamer/libgst support libraries, glib, libpipewire,
    # libpulse, and the codec libraries without bundling the X11/GL ABI.
    local plugin
    for plugin in "$dest/lib/gstreamer-1.0"/*.so; do
        vrc_copy_elf_dependencies "$plugin"
    done
    vrc_copy_elf_dependencies "$dest/libexec/gstreamer-1.0/gst-plugin-scanner"

    local spa_plugin
    while IFS= read -r -d '' spa_plugin; do
        vrc_copy_elf_dependencies "$spa_plugin"
    done < <(find "$dest/spa-0.2" -type f -name '*.so*' -print0)

    echo "    bundled plugins: $VRC_STAGED_REQUIRED_PLUGINS required, $VRC_STAGED_OPTIONAL_PLUGINS optional"
    echo "    bundled libraries: ${#VRC_SEEN_LIBS[@]}"
}

# Install the /usr/bin wrapper that execs the private binary.
install_linux_private_launcher() {
    local root=$1
    local dest=$2
    install -Dm755 "$root/packaging/linux/vrc-stream-recorder-private.sh" "$dest"
}

#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Shared AppDir staging for the AppImage and portable tar.gz packages. This
# file is sourced, and expects package-common.sh to be sourced first.

set -euo pipefail

# GStreamer plugin directory on the build host, or GSTREAMER_PLUGIN_DIR.
linux_plugin_dir() {
    if [[ -n "${GSTREAMER_PLUGIN_DIR:-}" ]]; then
        printf '%s\n' "$GSTREAMER_PLUGIN_DIR"
        return 0
    fi

    local candidate
    for candidate in \
        /usr/lib/x86_64-linux-gnu/gstreamer-1.0 \
        /usr/lib64/gstreamer-1.0 \
        /usr/lib/gstreamer-1.0; do
        if [[ -d "$candidate" ]]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

# GStreamer shared-library directory on the build host, or GSTREAMER_LIB_DIR.
linux_lib_dir() {
    local plugin_dir=$1
    if [[ -n "${GSTREAMER_LIB_DIR:-}" ]]; then
        printf '%s\n' "$GSTREAMER_LIB_DIR"
        return 0
    fi
    dirname "$plugin_dir"
}

# SPA plugin directory (PipeWire client plugins), when the host provides one.
linux_spa_dir() {
    local plugin_dir=$1
    local parent
    parent="$(dirname "$plugin_dir")"

    local candidate
    for candidate in \
        "$parent/spa-0.2" \
        /usr/lib/x86_64-linux-gnu/spa-0.2 \
        /usr/lib64/spa-0.2 \
        /usr/lib/spa-0.2; do
        if [[ -d "$candidate" ]]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

# GStreamer's out-of-process plugin scanner.
linux_find_scanner() {
    local plugin_dir=$1
    local parent
    parent="$(dirname "$plugin_dir")"

    local candidate
    for candidate in \
        "$plugin_dir/gst-plugin-scanner" \
        "$parent/gstreamer1.0/gstreamer-1.0/gst-plugin-scanner" \
        "$parent/libexec/gstreamer-1.0/gst-plugin-scanner" \
        /usr/libexec/gstreamer-1.0/gst-plugin-scanner; do
        if [[ -x "$candidate" ]]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

# Libraries that the target Ubuntu 24.04 desktop (or the graphics driver)
# must provide. Bundling the C runtime or the windowing/GL stack is unsafe
# across drivers, and the plan explicitly keeps X11 and Wayland external.
vrc_is_excluded_library() {
    local name=$1
    case "$name" in
        ld-linux*|libc.so*|libm.so*|libpthread.so*|libdl.so*|librt.so*|\
        libresolv.so*|libutil.so*|libanl.so*|libnsl.so*|\
        libgcc_s.so*|libstdc++.so*|\
        libX11*|libXext.so*|libXau.so*|libXdmcp.so*|libxcb*|\
        libXcursor.so*|libXrandr.so*|libXi.so*|libXfixes.so*|libXrender.so*|\
        libXinerama.so*|libXxf86vm.so*|libxkbcommon*|libwayland-*.so*|\
        libGL.so*|libGLX.so*|libGLdispatch.so*|libOpenGL.so*|libEGL.so*|\
        libgbm.so*)
            return 0
            ;;
        *)
            return 1
            ;;
    esac
}

declare -A VRC_SEEN_LIBS=()
VRC_LIB_DEST=''

# Copy an ELF's non-system dependencies, recursively. Called for the
# application binary, every bundled plugin, and the plugin scanner.
vrc_copy_elf_dependencies() {
    local elf=$1
    local library name

    while IFS= read -r library; do
        [[ -n "$library" && -f "$library" ]] || continue
        name="$(basename "$library")"
        if vrc_is_excluded_library "$name"; then
            continue
        fi
        if [[ -n "${VRC_SEEN_LIBS[$name]:-}" ]]; then
            continue
        fi
        VRC_SEEN_LIBS[$name]=1
        cp -L "$library" "$VRC_LIB_DEST/$name"
        vrc_copy_elf_dependencies "$VRC_LIB_DEST/$name"
    done < <(ldd "$elf" 2>/dev/null | awk '
        /=> \// { print $3 }
        /^[[:space:]]*\/.*\(0x/ { print $1 }
    ')
}

vrc_read_list() {
    local path=$1
    grep -v '^[[:space:]]*#' "$path" | tr -d '\r' | grep -v '^[[:space:]]*$' || true
}

vrc_plugin_has_missing_deps() {
    local plugin=$1
    ldd "$plugin" 2>/dev/null | grep -q 'not found'
}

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
    if ! plugin_dir="$(linux_plugin_dir)"; then
        echo "error: GStreamer plugin directory not found (set GSTREAMER_PLUGIN_DIR)" >&2
        return 1
    fi
    lib_dir="$(linux_lib_dir "$plugin_dir")"
    if ! spa_dir="$(linux_spa_dir "$plugin_dir")"; then
        echo "error: SPA plugin directory not found; install PipeWire runtime first" >&2
        return 1
    fi
    if ! scanner="$(linux_find_scanner "$plugin_dir")"; then
        echo "error: gst-plugin-scanner not found; install the GStreamer runtime first" >&2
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
    local name count=0
    while IFS= read -r name; do
        if [[ ! -f "$plugin_dir/$name" ]]; then
            echo "error: required GStreamer plugin missing: $plugin_dir/$name" >&2
            return 1
        fi
        if vrc_plugin_has_missing_deps "$plugin_dir/$name"; then
            echo "error: required GStreamer plugin has unresolved dependencies: $plugin_dir/$name" >&2
            ldd "$plugin_dir/$name" >&2 || true
            return 1
        fi
        install -m 0755 "$plugin_dir/$name" "$dest_plugins/$name"
        count=$((count + 1))
    done < <(vrc_read_list "$root/packaging/linux/gstreamer-plugins.txt")

    local optional_count=0
    while IFS= read -r name; do
        if [[ ! -f "$plugin_dir/$name" ]]; then
            continue
        fi
        if vrc_plugin_has_missing_deps "$plugin_dir/$name"; then
            echo "    skipping optional plugin with unresolved dependencies: $name"
            continue
        fi
        install -m 0755 "$plugin_dir/$name" "$dest_plugins/$name"
        optional_count=$((optional_count + 1))
    done < <(vrc_read_list "$root/packaging/linux/gstreamer-plugins-optional.txt")

    if [[ -f "$plugin_dir/libgstfdkaac.so" ]] && ! vrc_plugin_has_missing_deps "$plugin_dir/libgstfdkaac.so"; then
        :
    elif [[ -f "$plugin_dir/libgstvoaacenc.so" ]] && ! vrc_plugin_has_missing_deps "$plugin_dir/libgstvoaacenc.so"; then
        :
    else
        echo "error: no loadable AAC encoder plugin found (need libgstfdkaac.so or libgstvoaacenc.so)" >&2
        return 1
    fi

    install -m 0755 "$scanner" "$dest_plugins/gst-plugin-scanner"

    # Copy the SPA client plugins so a bundled libpipewire does not depend on
    # the build host's absolute /usr/lib path.
    cp -a "$spa_dir" "$appdir/usr/lib/spa-0.2"

    # Copy non-system shared libraries for the binary, plugins, and scanner.
    VRC_SEEN_LIBS=()
    VRC_LIB_DEST="$appdir/usr/lib/x86_64-linux-gnu"
    vrc_copy_elf_dependencies "$appdir/usr/bin/vrc-stream-recorder"
    local plugin
    for plugin in "$dest_plugins"/*.so; do
        vrc_copy_elf_dependencies "$plugin"
    done
    vrc_copy_elf_dependencies "$dest_plugins/gst-plugin-scanner"

    copy_linux_licenses "$root" "$appdir/usr/share/doc/vrc-stream-recorder"
    install -m 0644 "$root/README.md" "$appdir/usr/share/doc/vrc-stream-recorder/README.md"

    local library_count=${#VRC_SEEN_LIBS[@]}
    echo "    bundled plugins: $count required, $optional_count optional"
    echo "    bundled libraries: $library_count"
}

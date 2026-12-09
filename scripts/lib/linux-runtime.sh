#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Shared GStreamer prefix discovery and ELF staging helpers for the Linux
# packages. This file is sourced, not executed directly.
#
# Release builds must set GSTREAMER_PREFIX to the CI-built GStreamer 1.28.8
# prefix. Release staging never searches the host for GStreamer. Development
# builds may opt into the host runtime with VRC_DEV_ALLOW_SYSTEM_GSTREAMER=1 or
# an explicit GSTREAMER_PREFIX=/usr; those artifacts are dev builds only.

set -euo pipefail

VRC_GSTREAMER_PREFIX_WARNED="${VRC_GSTREAMER_PREFIX_WARNED:-0}"

_vrc_warn_dev_prefix() {
    local prefix=$1
    if [[ "$VRC_GSTREAMER_PREFIX_WARNED" == 0 ]]; then
        echo "warning: using development GStreamer prefix: $prefix" >&2
        echo "warning: this package is a dev build, not an Ubuntu 24.04 release build." >&2
        VRC_GSTREAMER_PREFIX_WARNED=1
    fi
}

# Refuse to recursively delete obvious system roots. Used by prefix builds.
vrc_assert_safe_rm_prefix() {
    local prefix=$1
    case "$prefix" in
        ''|/|/usr|/usr/|/usr/local|/usr/local/|/opt|/opt/)
            echo "error: refusing to remove unsafe prefix: '$prefix'" >&2
            return 1
            ;;
    esac
}

# Print the GStreamer install prefix. Fails when no prefix is supplied.
linux_gstreamer_prefix() {
    local prefix="${GSTREAMER_PREFIX:-}"
    if [[ -z "$prefix" && "${VRC_NATIVE_GSTREAMER_PREFIX:-0}" == 1 ]]; then
        prefix=/usr
    fi
    if [[ -z "$prefix" && "${VRC_DEV_ALLOW_SYSTEM_GSTREAMER:-0}" == 1 ]]; then
        prefix=/usr
    fi
    if [[ -z "$prefix" ]]; then
        echo "error: GSTREAMER_PREFIX is not set." >&2
        echo "error: release packages must bundle the CI-built GStreamer 1.28.8 prefix." >&2
        echo "hint: set GSTREAMER_PREFIX, or VRC_DEV_ALLOW_SYSTEM_GSTREAMER=1 for a labelled dev build." >&2
        return 1
    fi
    if [[ ! -d "$prefix" ]]; then
        echo "error: GStreamer prefix does not exist: $prefix" >&2
        return 1
    fi
    prefix="$(cd "$prefix" && pwd)"
    printf '%s\n' "$prefix"
}

# Print the plugin directory from GSTREAMER_PREFIX (or GSTREAMER_PLUGIN_DIR).
linux_gstreamer_plugin_dir() {
    if [[ -n "${GSTREAMER_PLUGIN_DIR:-}" ]]; then
        if [[ ! -d "$GSTREAMER_PLUGIN_DIR" ]]; then
            echo "error: GSTREAMER_PLUGIN_DIR does not exist: $GSTREAMER_PLUGIN_DIR" >&2
            return 1
        fi
        printf '%s\n' "$GSTREAMER_PLUGIN_DIR"
        return 0
    fi

    local prefix candidate
    if ! prefix="$(linux_gstreamer_prefix)"; then
        return 1
    fi
    for candidate in \
        "$prefix/lib/gstreamer-1.0" \
        "$prefix/lib64/gstreamer-1.0" \
        "$prefix/lib/x86_64-linux-gnu/gstreamer-1.0"; do
        if [[ -d "$candidate" ]]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    echo "error: GStreamer plugin directory not found under prefix $prefix" >&2
    echo "error: build the portable GStreamer prefix (scripts/build-gstreamer-linux.sh)." >&2
    return 1
}

# Print the directory containing libgstreamer/libgst*.so.
linux_gstreamer_lib_dir() {
    local plugin_dir=$1
    if [[ -n "${GSTREAMER_LIB_DIR:-}" ]]; then
        if [[ ! -d "$GSTREAMER_LIB_DIR" ]]; then
            echo "error: GSTREAMER_LIB_DIR does not exist: $GSTREAMER_LIB_DIR" >&2
            return 1
        fi
        printf '%s\n' "$GSTREAMER_LIB_DIR"
        return 0
    fi
    local lib_dir
    lib_dir="$(dirname "$plugin_dir")"
    if [[ ! -d "$lib_dir" ]]; then
        echo "error: GStreamer library directory does not exist: $lib_dir" >&2
        return 1
    fi
    printf '%s\n' "$lib_dir"
}

# Print the PipeWire SPA client plugin directory (spa-0.2).
linux_gstreamer_spa_dir() {
    local plugin_dir=$1
    if [[ -n "${GSTREAMER_SPA_DIR:-}" ]]; then
        if [[ ! -d "$GSTREAMER_SPA_DIR" ]]; then
            echo "error: GSTREAMER_SPA_DIR does not exist: $GSTREAMER_SPA_DIR" >&2
            return 1
        fi
        printf '%s\n' "$GSTREAMER_SPA_DIR"
        return 0
    fi

    local candidate
    for candidate in \
        "$(dirname "$plugin_dir")/spa-0.2" \
        "$(dirname "$plugin_dir")/../spa-0.2"; do
        if [[ -d "$candidate" ]]; then
            printf '%s\n' "$(cd "$candidate" && pwd)"
            return 0
        fi
    done

    local prefix
    if prefix="$(linux_gstreamer_prefix 2>/dev/null)"; then
        for candidate in \
            "$prefix/lib/spa-0.2" \
            "$prefix/lib64/spa-0.2" \
            "$prefix/lib/x86_64-linux-gnu/spa-0.2"; do
            if [[ -d "$candidate" ]]; then
                printf '%s\n' "$candidate"
                return 0
            fi
        done
    fi

    echo "error: SPA client plugin directory (spa-0.2) not found." >&2
    echo "error: the portable prefix must include lib/spa-0.2 (PipeWire client plugins)." >&2
    return 1
}

# Print the out-of-process GStreamer plugin scanner.
linux_gstreamer_scanner() {
    local plugin_dir=$1
    if [[ -n "${GSTREAMER_SCANNER:-}" ]]; then
        if [[ ! -x "$GSTREAMER_SCANNER" ]]; then
            echo "error: GSTREAMER_SCANNER is not executable: $GSTREAMER_SCANNER" >&2
            return 1
        fi
        printf '%s\n' "$GSTREAMER_SCANNER"
        return 0
    fi

    local prefix candidate
    if prefix="$(linux_gstreamer_prefix 2>/dev/null)"; then
        for candidate in \
            "$prefix/libexec/gstreamer-1.0/gst-plugin-scanner" \
            "$prefix/lib/x86_64-linux-gnu/gstreamer-1.0/gst-plugin-scanner" \
            "$prefix/lib/gstreamer-1.0/gst-plugin-scanner" \
            "$prefix/lib64/gstreamer-1.0/gst-plugin-scanner"; do
            if [[ -x "$candidate" ]]; then
                printf '%s\n' "$candidate"
                return 0
            fi
        done
    fi
    if [[ -x "$plugin_dir/gst-plugin-scanner" ]]; then
        printf '%s\n' "$plugin_dir/gst-plugin-scanner"
        return 0
    fi

    echo "error: gst-plugin-scanner not found in the supplied GStreamer prefix." >&2
    return 1
}

# Libraries that the target desktop (or the graphics driver) must provide.
# Bundling the C runtime or the windowing/GL stack is unsafe across drivers.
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
        libgbm.so*|libvulkan.so*|libmvec.so*|libfakeroot*.so*)
            return 0
            ;;
        *)
            return 1
            ;;
    esac
}

declare -A VRC_SEEN_LIBS=()
VRC_LIB_DEST=''
VRC_LIB_SEARCH_PATH=''

_vrc_ldd() {
    local elf=$1
    if [[ -n "$VRC_LIB_SEARCH_PATH" ]]; then
        env -u LD_PRELOAD -u LD_AUDIT \
            LD_LIBRARY_PATH="$VRC_LIB_SEARCH_PATH${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
            ldd "$elf" 2>/dev/null
    else
        env -u LD_PRELOAD -u LD_AUDIT ldd "$elf" 2>/dev/null
    fi
}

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
        if [[ "$library" == "$VRC_LIB_DEST/$name" ]]; then
            VRC_SEEN_LIBS[$name]=1
            vrc_copy_elf_dependencies "$library"
            continue
        fi
        VRC_SEEN_LIBS[$name]=1
        cp -L "$library" "$VRC_LIB_DEST/$name"
        vrc_copy_elf_dependencies "$VRC_LIB_DEST/$name"
    done < <(_vrc_ldd "$elf" | awk '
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
    _vrc_ldd "$plugin" | grep -q 'not found'
}

VRC_STAGED_REQUIRED_PLUGINS=0
VRC_STAGED_OPTIONAL_PLUGINS=0

# Copy the required and optional GStreamer plugins from plugin_dir into dest.
# The caller must set VRC_LIB_SEARCH_PATH so plugin dependency checks resolve
# the prefix's own libraries rather than a host installation.
vrc_stage_gstreamer_plugins() {
    local root=$1
    local plugin_dir=$2
    local dest=$3
    local list name

    install -d "$dest"
    VRC_STAGED_REQUIRED_PLUGINS=0
    VRC_STAGED_OPTIONAL_PLUGINS=0

    for list in "$root/packaging/linux/gstreamer-plugins.txt"; do
        while IFS= read -r name; do
            if [[ ! -f "$plugin_dir/$name" ]]; then
                echo "error: required GStreamer plugin missing: $plugin_dir/$name" >&2
                return 1
            fi
            if vrc_plugin_has_missing_deps "$plugin_dir/$name"; then
                echo "error: required GStreamer plugin has unresolved dependencies: $plugin_dir/$name" >&2
                _vrc_ldd "$plugin_dir/$name" >&2 || true
                return 1
            fi
            install -m 0755 "$plugin_dir/$name" "$dest/$name"
            VRC_STAGED_REQUIRED_PLUGINS=$((VRC_STAGED_REQUIRED_PLUGINS + 1))
        done < <(vrc_read_list "$list")
    done

    for list in "$root/packaging/linux/gstreamer-plugins-optional.txt"; do
        while IFS= read -r name; do
            if [[ ! -f "$plugin_dir/$name" ]]; then
                continue
            fi
            if vrc_plugin_has_missing_deps "$plugin_dir/$name"; then
                echo "    skipping optional plugin with unresolved dependencies: $name" >&2
                continue
            fi
            install -m 0755 "$plugin_dir/$name" "$dest/$name"
            VRC_STAGED_OPTIONAL_PLUGINS=$((VRC_STAGED_OPTIONAL_PLUGINS + 1))
        done < <(vrc_read_list "$list")
    done

    if [[ -f "$plugin_dir/libgstfdkaac.so" ]] && ! vrc_plugin_has_missing_deps "$plugin_dir/libgstfdkaac.so"; then
        :
    elif [[ -f "$plugin_dir/libgstvoaacenc.so" ]] && ! vrc_plugin_has_missing_deps "$plugin_dir/libgstvoaacenc.so"; then
        :
    else
        echo "error: no loadable AAC encoder plugin found (need libgstfdkaac.so or libgstvoaacenc.so)" >&2
        return 1
    fi
}

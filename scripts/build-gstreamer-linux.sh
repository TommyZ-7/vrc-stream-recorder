#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Build a portable GStreamer 1.28.8 prefix on Ubuntu 24.04 for the Linux
# packages. The prefix is consumed by deb, AppImage, and tar.gz packaging;
# Arch stages its native GStreamer 1.28.8 prefix instead. Release packaging
# never uses the host GStreamer.
#
# The upstream GStreamer 1.28 tarballs no longer ship libgstpipewire.so. The
# PipeWire project builds that plugin (versioned with PipeWire, not GStreamer),
# so this script installs Ubuntu's gstreamer1.0-pipewire plugin and the SPA
# client plugins into the prefix and verifies pipewiresrc there.
#
# The prefix is made self-contained by copying the non-excluded ELF
# dependencies of its libraries, plugins, scanner, and SPA plugins. Vulkan
# Video is disabled: Ubuntu 24.04's Vulkan-Headers cannot build the GStreamer
# 1.28.8 Vulkan Video plugin, so the portable prefix does not claim it.
#
# Usage:
#   sudo apt-get install ...   # see the CI job / --check-deps output
#   scripts/build-gstreamer-linux.sh \
#     --prefix "$RUNNER_TEMP/gstreamer/gstreamer-1.28.8" \
#     --output "$RUNNER_TEMP"
#
# This script is intended for Ubuntu 24.04 CI. It is not executed by local
# development package builds, which may stage the host 1.28.8 prefix instead.
# Requires Meson >= 1.4; Ubuntu 24.04 apt ships 1.3.2, so CI installs Meson
# >= 1.7 in a venv and the --check-deps path enforces the version.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/lib/linux-runtime.sh
source "$root/scripts/lib/linux-runtime.sh"
version="${GSTREAMER_VERSION:-1.28.8}"
prefix="${GSTREAMER_BUILD_PREFIX:-$root/dist/gstreamer-$version-linux-x86_64}"
output="${GSTREAMER_BUILD_OUTPUT:-$root/dist}"
work="${GSTREAMER_BUILD_WORK:-$root/dist/gstreamer-build}"
jobs="${JOBS:-$(nproc)}"
skip_download=0
keep_work=0
check_deps_only=0
no_package=0

usage() {
    cat <<'EOF'
usage: build-gstreamer-linux.sh [options]

options:
  --prefix DIR       Install prefix (default: dist/gstreamer-<version>-linux-x86_64).
  --output DIR       Directory for gstreamer-<version>-linux-x86_64.tar.xz.
  --work DIR         Build/download working directory.
  --version VERSION  GStreamer version (default: 1.28.8; checksums are pinned
                     for 1.28.8).
  --jobs N           Parallel build jobs (default: nproc).
  --skip-download    Require tarballs to exist in <work>/downloads.
  --keep-work        Keep the build directory.
  --check-deps       Check tools, pkg-config modules, and plugin sources, then
                     exit without building.
  --no-package       Build the prefix but do not create the .tar.xz.

Requires Meson >= 1.4 (Ubuntu 24.04 apt has 1.3.2; CI installs Meson >= 1.7
in a venv). --check-deps reports the detected Meson version.

The prefix layout is:
  bin/gst-inspect-1.0
  lib/libgstreamer-1.0.so*
  lib/libgst*.so*
  lib/gstreamer-1.0/*.so
  libexec/gstreamer-1.0/gst-plugin-scanner
  lib/spa-0.2/*
  share/licenses/gstreamer-<version>/*
EOF
}

while (($# > 0)); do
    case "$1" in
        --prefix)
            prefix=$2
            shift 2
            ;;
        --output)
            output=$2
            shift 2
            ;;
        --work)
            work=$2
            shift 2
            ;;
        --version)
            version=$2
            shift 2
            ;;
        --jobs)
            jobs=$2
            shift 2
            ;;
        --skip-download)
            skip_download=1
            shift
            ;;
        --keep-work)
            keep_work=1
            shift
            ;;
        --check-deps)
            check_deps_only=1
            shift
            ;;
        --no-package)
            no_package=1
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

gstreamer_modules=(gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly gst-libav)

declare -A checksums=(
    [gstreamer]="baa8e86985ad6417cc0ad6e7b79ff2884c6779c8b1c7a6240e7121822c86e524"
    [gst-plugins-base]="ade70e3381fcbb024f1f20aa9ede9b5654aeed39d5bd70b1a98f53015e501117"
    [gst-plugins-good]="a7670ed900d3d03be744d25c1873b239896e9a82ce6d17f8febc6fffbaee9521"
    [gst-plugins-bad]="670d888bde8242579b0d8e91f60cf337aa7be20ca7c315ebfbdd6e5a9218d104"
    [gst-plugins-ugly]="51ae53002e3bbe9ed0f2215020c5a248bf0ed41b9d9a2a4e102b8583fedab61c"
    [gst-libav]="98ad3d7f8932c495e268708903f1c3388d5f26a0db34727a9f861ee23b724177"
)

die() {
    echo "error: $*" >&2
    exit 1
}

require_tool() {
    local tool=$1
    command -v "$tool" >/dev/null 2>&1 || die "required tool not found: $tool"
}

require_pkg() {
    local module=$1
    if ! pkg-config --exists "$module"; then
        die "required pkg-config module not found: $module (install the matching -dev package)"
    fi
}

check_deps() {
    local tool
    for tool in curl tar xz sha256sum meson ninja pkg-config cc c++ python3 make; do
        require_tool "$tool"
    done
    local meson_version
    meson_version="$(meson --version)"
    if ! printf '1.4\n%s\n' "$meson_version" | sort -V -C; then
        die "Meson >= 1.4 is required (found $meson_version); Ubuntu 24.04's 1.3.2 is too old. Install with: python3 -m venv ... && pip install 'meson>=1.7,<2'"
    fi
    echo "    meson: $meson_version (>= 1.4)"

    local module
    for module in \
        glib-2.0 gobject-2.0 gmodule-2.0 gio-2.0 gio-unix-2.0 \
        libva x264 fdk-aac libpulse libpipewire-0.3 \
        libavcodec libavformat libavutil libavfilter libswscale libswresample \
        libdrm x11 xext xfixes xi xrandr wayland-client gudev-1.0; do
        require_pkg "$module"
    done

    local spa_dir
    spa_dir="$(pkg-config --variable=plugindir libspa-0.2 2>/dev/null || true)"
    if [[ -z "$spa_dir" || ! -d "$spa_dir" ]]; then
        local candidate found=0
        for candidate in \
            /usr/lib/x86_64-linux-gnu/spa-0.2 \
            /usr/lib64/spa-0.2 \
            /usr/lib/spa-0.2; do
            if [[ -d "$candidate" ]]; then
                found=1
                break
            fi
        done
        [[ "$found" == 1 ]] || die "SPA client plugins not found: install libspa-0.2-modules / pipewire"
    fi

    local plugin_dir
    plugin_dir="$(pkg-config --variable=pluginsdir gstreamer-1.0 2>/dev/null || true)"
    if [[ -z "$plugin_dir" || ! -f "$plugin_dir/libgstpipewire.so" ]]; then
        # pkg-config in this check should be the system one; search the usual
        # multiarch locations if it is not on the default path.
        local candidate found=0
        for candidate in \
            /usr/lib/x86_64-linux-gnu/gstreamer-1.0/libgstpipewire.so \
            /usr/lib64/gstreamer-1.0/libgstpipewire.so \
            /usr/lib/gstreamer-1.0/libgstpipewire.so; do
            if [[ -f "$candidate" ]]; then
                found=1
                break
            fi
        done
        [[ "$found" == 1 ]] || die "libgstpipewire.so not found: install gstreamer1.0-pipewire"
    fi
}

check_deps
if [[ "$check_deps_only" == 1 ]]; then
    echo "==> dependency check passed for GStreamer $version"
    exit 0
fi

mkdir -p "$work/downloads" "$work/src" "$work/build" "$output"
work="$(cd "$work" && pwd)"
output="$(cd "$output" && pwd)"
prefix="$(mkdir -p "$prefix" && cd "$prefix" && pwd)"

download_tarballs() {
    local module file url expected actual
    for module in "${gstreamer_modules[@]}"; do
        file="$module-$version.tar.xz"
        url="https://gstreamer.freedesktop.org/src/$module/$file"
        if [[ "$skip_download" == 0 ]]; then
            if [[ ! -f "$work/downloads/$file" ]]; then
                echo "==> downloading $url"
                curl -fL --retry 3 --retry-delay 2 --silent --show-error \
                    -o "$work/downloads/$file" "$url"
            fi
        elif [[ ! -f "$work/downloads/$file" ]]; then
            die "--skip-download was set but $work/downloads/$file is missing"
        fi
        expected="${checksums[$module]:-}"
        if [[ -n "$expected" ]]; then
            actual="$(sha256sum "$work/downloads/$file" | awk '{print $1}')"
            if [[ "$actual" != "$expected" ]]; then
                die "checksum mismatch for $file: expected $expected, got $actual"
            fi
        fi
    done
}

extract_tarballs() {
    local module src
    for module in "${gstreamer_modules[@]}"; do
        src="$work/src/$module-$version"
        if [[ ! -d "$src" ]]; then
            echo "==> extracting $module-$version"
            tar -xJf "$work/downloads/$module-$version.tar.xz" -C "$work/src"
        fi
    done
}

build_module() {
    local module=$1
    shift
    local src="$work/src/$module-$version"
    local build="$work/build/$module"

    if [[ ! -d "$src" ]]; then
        die "source directory missing for $module: $src"
    fi
    rm -rf "$build"
    echo "==> configuring $module ($*)"
    PKG_CONFIG_PATH="$prefix/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}" \
    LD_LIBRARY_PATH="$prefix/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
        meson setup "$build" "$src" \
            --prefix="$prefix" \
            --libdir=lib \
            --libexecdir=libexec \
            --buildtype=release \
            --default-library=shared \
            --wrap-mode=nodownload \
            --strip \
            "$@"
    echo "==> building $module"
    meson compile -C "$build" -j "$jobs"
    echo "==> installing $module"
    meson install -C "$build"
}

echo "==> GStreamer $version portable prefix"
echo "    prefix: $prefix"
echo "    work:   $work"

download_tarballs
extract_tarballs

# Start from a clean prefix so stale host/plugin files cannot leak in.
if ! vrc_assert_safe_rm_prefix "$prefix"; then
    exit 1
fi
rm -rf "$prefix"
mkdir -p "$prefix"

build_module gstreamer \
    -Ddoc=disabled -Dtests=disabled -Dexamples=disabled -Dbenchmarks=disabled \
    -Dintrospection=disabled -Dtools=enabled
build_module gst-plugins-base \
    -Ddoc=disabled -Dtests=disabled -Dexamples=disabled -Dintrospection=disabled \
    -Dtools=disabled -Dx11=disabled -Dgl=disabled
build_module gst-plugins-good \
    -Ddoc=disabled -Dtests=disabled -Dexamples=disabled \
    -Dpulse=enabled -Djack=disabled -Doss=disabled -Doss4=disabled \
    -Dv4l2=disabled
build_module gst-plugins-bad \
    -Ddoc=disabled -Dtests=disabled -Dexamples=disabled -Dintrospection=disabled \
    -Dtools=disabled -Dva=enabled -Dvulkan=disabled -Dfdkaac=enabled \
    -Dwayland=disabled -Dx11=disabled -Dgl=disabled -Dnvcodec=disabled
build_module gst-plugins-ugly \
    -Ddoc=disabled -Dtests=disabled -Dgpl=enabled -Dx264=enabled
build_module gst-libav \
    -Ddoc=disabled -Dtests=disabled

plugin_dir="$prefix/lib/gstreamer-1.0"
[[ -d "$plugin_dir" ]] || die "GStreamer plugin directory was not installed: $plugin_dir"

# Upstream GStreamer 1.28 no longer carries the PipeWire plugin. Install the
# distro plugin (from the PipeWire project) into the prefix so the runtime and
# the source/license set are complete.
if [[ ! -f "$plugin_dir/libgstpipewire.so" ]]; then
    pipewire_plugin=""
    for candidate in \
        /usr/lib/x86_64-linux-gnu/gstreamer-1.0/libgstpipewire.so \
        /usr/lib64/gstreamer-1.0/libgstpipewire.so \
        /usr/lib/gstreamer-1.0/libgstpipewire.so; do
        if [[ -f "$candidate" ]]; then
            pipewire_plugin=$candidate
            break
        fi
    done
    [[ -n "$pipewire_plugin" ]] || die "libgstpipewire.so not found: install gstreamer1.0-pipewire"
    echo "==> installing PipeWire GStreamer plugin: $pipewire_plugin"
    install -m 0755 "$pipewire_plugin" "$plugin_dir/libgstpipewire.so"
fi

# Bundle the SPA client plugins so pipewiresrc works without host SPA paths.
spa_dir="$(pkg-config --variable=plugindir libspa-0.2 2>/dev/null || true)"
if [[ -z "$spa_dir" || ! -d "$spa_dir" ]]; then
    for candidate in \
        /usr/lib/x86_64-linux-gnu/spa-0.2 \
        /usr/lib64/spa-0.2 \
        /usr/lib/spa-0.2; do
        if [[ -d "$candidate" ]]; then
            spa_dir=$candidate
            break
        fi
    done
fi
[[ -n "$spa_dir" && -d "$spa_dir" ]] || die "SPA plugin directory not found"
echo "==> bundling SPA client plugins: $spa_dir"
rm -rf "$prefix/lib/spa-0.2"
cp -a "$spa_dir" "$prefix/lib/spa-0.2"

# Make the prefix self-contained for packaging. Copy the non-excluded ELF
# dependencies of the prefix libraries, plugins, scanner, and SPA plugins
# (glib, libpipewire, libpulse, libfdk-aac, libx264, ...). The copier strips
# LD_PRELOAD/LD_AUDIT and excludes the C runtime, X11/Wayland/GL, and
# libfakeroot.
echo "==> copying non-excluded ELF dependencies into $prefix/lib"
VRC_LIB_SEARCH_PATH="$prefix/lib"
VRC_LIB_DEST="$prefix/lib"
VRC_SEEN_LIBS=()
for lib in "$prefix/lib"/*.so*; do
    [[ -e "$lib" ]] || continue
    VRC_SEEN_LIBS["$(basename "$lib")"]=1
done
for lib in "$prefix/lib"/*.so*; do
    [[ -e "$lib" ]] || continue
    vrc_copy_elf_dependencies "$lib"
done
for plugin in "$prefix/lib/gstreamer-1.0"/*.so; do
    [[ -e "$plugin" ]] || continue
    vrc_copy_elf_dependencies "$plugin"
done
vrc_copy_elf_dependencies "$prefix/libexec/gstreamer-1.0/gst-plugin-scanner"
while IFS= read -r -d '' spa_plugin; do
    vrc_copy_elf_dependencies "$spa_plugin"
done < <(find "$prefix/lib/spa-0.2" -type f -name '*.so*' -print0)

if find "$prefix" -name 'libfakeroot*.so*' -print -quit | grep -q .; then
    die "libfakeroot leaked into the GStreamer prefix"
fi

# Keep the license texts with the prefix. The package scripts also install the
# application's third-party license files.
license_dir="$prefix/share/licenses/gstreamer-$version"
mkdir -p "$license_dir"
for module in "${gstreamer_modules[@]}"; do
    src="$work/src/$module-$version"
    if [[ -f "$src/COPYING" ]]; then
        cp "$src/COPYING" "$license_dir/$module-COPYING"
    elif [[ -f "$src/COPYING.LIB" ]]; then
        cp "$src/COPYING.LIB" "$license_dir/$module-COPYING.LIB"
    fi
done
if [[ -f "$root/packaging/licenses/MIT-PipeWire.txt" ]]; then
    cp "$root/packaging/licenses/MIT-PipeWire.txt" "$license_dir/PipeWire-MIT.txt"
fi

# Runtime-only prefix: drop headers, static archives, pkg-config, docs, and
# introspection data. Packages only need libs/plugins/scanner/SPA/licenses.
rm -rf \
    "$prefix/include" \
    "$prefix/lib/pkgconfig" \
    "$prefix/lib/gstreamer-1.0/include" \
    "$prefix/share/aclocal" \
    "$prefix/share/gir-1.0" \
    "$prefix/share/vala" \
    "$prefix/share/man" \
    "$prefix/share/gtk-doc" \
    "$prefix/share/gstreamer-1.0"
find "$prefix/lib" -maxdepth 1 -type f -name '*.a' -delete
find "$prefix/lib" -maxdepth 1 -type l -name '*.a' -delete

# Verify the bundled elements with the private plugin path only.
verify_prefix() {
    local inspect="$prefix/bin/gst-inspect-1.0"
    local scanner="$prefix/libexec/gstreamer-1.0/gst-plugin-scanner"
    [[ -x "$inspect" ]] || die "gst-inspect-1.0 missing from prefix: $inspect"
    [[ -x "$scanner" ]] || die "gst-plugin-scanner missing from prefix: $scanner"

    export LD_LIBRARY_PATH="$prefix/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    export GST_PLUGIN_SYSTEM_PATH_1_0="$plugin_dir"
    export GST_PLUGIN_PATH_1_0="$plugin_dir"
    export GST_PLUGIN_SCANNER="$scanner"

    local reported
    reported="$("$inspect" --version 2>&1 | head -n 2 | tr '\n' ' ')"
    echo "==> $reported"
    if ! printf '%s' "$reported" | grep -q "GStreamer $version"; then
        die "gst-inspect-1.0 reports an unexpected version: $reported"
    fi

    local element missing=()
    for element in \
        x264enc pipewiresrc pulsesrc mp4mux vah264enc \
        appsrc appsink videotestsrc audiotestsrc videoconvertscale \
        videorate audioresample audioconvert volume audiodynamic; do
        if ! "$inspect" --exists "$element" >/dev/null 2>&1; then
            # Ubuntu 24.04's GStreamer 1.24 VA plugin is ABI-compatible with
            # the 1.28.8 runtime and is the distro-tested VA plugin. Prefer the
            # locally built plugin, but fall back to the distro one if the
            # 1.28.8 VA plugin fails to register on the CI libva stack.
            if [[ "$element" == vah264enc ]]; then
                for candidate in \
                    /usr/lib/x86_64-linux-gnu/gstreamer-1.0/libgstva.so \
                    /usr/lib64/gstreamer-1.0/libgstva.so \
                    /usr/lib/gstreamer-1.0/libgstva.so; do
                    if [[ -f "$candidate" ]]; then
                        echo "==> falling back to distro VA plugin: $candidate" >&2
                        install -m 0755 "$candidate" "$plugin_dir/libgstva.so"
                        vrc_copy_elf_dependencies "$plugin_dir/libgstva.so"
                        break
                    fi
                done
                if "$inspect" --exists "$element" >/dev/null 2>&1; then
                    continue
                fi
            fi
            echo "==> gst-inspect could not find $element; plugin load diagnostics:" >&2
            GST_DEBUG=GST_PLUGIN_LOADING:5 "$inspect" "$element" 2>&1 | tail -80 >&2 || true
            if [[ -f "$plugin_dir/libgstva.so" ]]; then
                echo "==> libgstva.so dependencies:" >&2
                _vrc_ldd "$plugin_dir/libgstva.so" >&2 || true
            fi
            missing+=("$element")
        fi
    done
    if ! "$inspect" --exists fdkaacenc >/dev/null 2>&1; then
        missing+=("fdkaacenc")
    fi
    if ((${#missing[@]} > 0)); then
        die "required GStreamer elements missing from $plugin_dir: ${missing[*]} (check the matching build deps and plugin lists)"
    fi
    echo "==> verified required elements: x264enc pipewiresrc pulsesrc mp4mux vah264enc fdkaacenc appsrc appsink"

    for dep in libgstreamer-1.0.so.0 libx264.so libfdk-aac.so libpipewire-0.3.so libpulse.so libglib-2.0.so.0; do
        if ! compgen -G "$prefix/lib/$dep*" >/dev/null; then
            die "bundled dependency missing from prefix: $dep"
        fi
    done
    echo "==> verified self-contained dependency libraries in $prefix/lib"
}

verify_prefix

if [[ "$no_package" == 1 ]]; then
    echo "==> prefix ready: $prefix"
    exit 0
fi

stage="$work/stage/gstreamer-$version"
rm -rf "$work/stage"
mkdir -p "$work/stage"
cp -a "$prefix" "$stage"
archive="$output/gstreamer-$version-linux-x86_64.tar.xz"
rm -f "$archive"
echo "==> packaging $archive"
tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
    -cJf "$archive" -C "$work/stage" "gstreamer-$version"

echo "==> $archive"
ls -lh "$archive"

if [[ "$keep_work" != 1 ]]; then
    rm -rf "$work/build" "$work/src" "$work/stage"
fi

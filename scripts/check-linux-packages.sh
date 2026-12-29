#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Verify that Linux packages carry their own GStreamer 1.28.x runtime and do
# not depend on a system GStreamer package.
#
# This script runs `--check` through the installed private wrapper/AppRun and
# inspects ldd and package metadata. It does not prove Ubuntu 24.04 acceptance:
# a dev package built from the host prefix is still a dev build, and a clean
# machine install/record test remains required for release acceptance.
#
# Usage:
#   scripts/check-linux-packages.sh --deb dist/*.deb --appimage dist/*.AppImage \
#     --tar dist/*.tar.gz --arch dist/*.pkg.tar.zst
#   scripts/check-linux-packages.sh --all dist

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/lib/linux-runtime.sh
source "$root/scripts/lib/linux-runtime.sh"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/vrc-linux-packages.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

deb_paths=()
appimage_paths=()
tar_paths=()
arch_paths=()
list_only=0

usage() {
    cat <<'EOF'
usage: check-linux-packages.sh [options]

options:
  --deb PATH        Verify a .deb package (repeatable).
  --appimage PATH   Verify an AppImage (repeatable).
  --tar PATH        Verify a portable tar.gz (repeatable).
  --arch PATH       Verify an Arch .pkg.tar.zst (repeatable).
  --all DIR         Verify every supported artifact in DIR.
  --list            Print the artifacts classified by --all/--deb/... and exit.
                    Source archives under --all are listed as skipped.
  -h, --help        Show this help.

--all only treats VRCStreamRecorder-*-linux-x86_64.tar.gz as the portable
application tarball. Application source archives, third-party-source.tar.gz,
and unrelated tarballs are skipped so they are never unpacked as an app.

Exit code 0 means every supplied artifact passed the private-runtime checks.
EOF
}

while (($# > 0)); do
    case "$1" in
        --deb) deb_paths+=("$2"); shift 2 ;;
        --appimage) appimage_paths+=("$2"); shift 2 ;;
        --tar) tar_paths+=("$2"); shift 2 ;;
        --arch) arch_paths+=("$2"); shift 2 ;;
        --all)
            dir=$2
            for path in "$dir"/*.deb; do [[ -f "$path" ]] && deb_paths+=("$path"); done
            for path in "$dir"/*.AppImage; do [[ -f "$path" ]] && appimage_paths+=("$path"); done
            for path in "$dir"/*.tar.gz; do
                [[ -f "$path" ]] || continue
                base="${path##*/}"
                case "$base" in
                    *-source.tar.gz|third-party-source.tar.gz)
                        echo "==> skipping source archive: $path" >&2
                        ;;
                    VRCStreamRecorder-*-linux-x86_64.tar.gz)
                        tar_paths+=("$path")
                        ;;
                    *)
                        echo "==> skipping non-application tarball: $path" >&2
                        ;;
                esac
            done
            for path in "$dir"/*.pkg.tar.zst; do [[ -f "$path" ]] && arch_paths+=("$path"); done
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

if ((list_only)); then
    for path in "${deb_paths[@]}"; do printf 'deb %s\n' "$path"; done
    for path in "${appimage_paths[@]}"; do printf 'appimage %s\n' "$path"; done
    for path in "${tar_paths[@]}"; do printf 'tar %s\n' "$path"; done
    for path in "${arch_paths[@]}"; do printf 'arch %s\n' "$path"; done
    exit 0
fi

if ((${#deb_paths[@]} + ${#appimage_paths[@]} + ${#tar_paths[@]} + ${#arch_paths[@]} == 0)); then
    usage >&2
    exit 2
fi

passes=0
failures=0

pass() {
    printf 'PASS: %s\n' "$*"
    passes=$((passes + 1))
}

fail() {
    printf 'FAIL: %s\n' "$*" >&2
    failures=$((failures + 1))
}

require_file() {
    local path=$1
    if [[ ! -f "$path" ]]; then
        fail "artifact not found: $path"
        return 1
    fi
}

absolute_path() {
    local path=$1
    printf '%s/%s\n' "$(cd "$(dirname "$path")" && pwd)" "$(basename "$path")"
}

check_no_gstreamer_dependency() {
    local label=$1
    local metadata=$2
    if printf '%s\n' "$metadata" | grep -Eiq '(^|[ ,(])(lib)?gstreamer[0-9.0-9-]*|gst-plugins-|gst-plugin-'; then
        fail "$label: metadata contains a GStreamer runtime dependency"
        printf '%s\n' "$metadata" | grep -Ei 'gstreamer|gst-plugins-|gst-plugin-' >&2 || true
        return 1
    fi
    pass "$label: no GStreamer runtime package dependency"
}

check_required_plugins() {
    local label=$1
    local plugindir=$2
    local name
    for name in libgstx264.so libgstva.so libgstfdkaac.so libgstpipewire.so libgstpulseaudio.so libgstopengl.so; do
        if [[ -f "$plugindir/$name" ]]; then
            continue
        fi
        fail "$label: required bundled plugin missing: $name"
        return 1
    done
    pass "$label: required x264/VA/FDK AAC/PipeWire/PulseAudio/OpenGL plugins present"
}

check_plugin_ldd() {
    local label=$1
    local plugindir=$2
    local libdir=$3
    local plugin output rc=0
    for plugin in "$plugindir"/*.so; do
        [[ -e "$plugin" ]] || continue
        output="$(env -u LD_PRELOAD -u LD_AUDIT \
            LD_LIBRARY_PATH="$libdir${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
            ldd "$plugin" 2>&1)" || rc=$?
        if [[ "$rc" != 0 ]] || printf '%s\n' "$output" | grep -q 'not found'; then
            fail "$label: bundled plugin has unresolved dependencies: $(basename "$plugin")"
            printf '%s\n' "$output" >&2
            return 1
        fi
    done
    pass "$label: bundled plugin ldd checks passed"
}

check_no_fakeroot() {
    local label=$1
    local libdir=$2
    if find "$libdir" -maxdepth 1 -name 'libfakeroot*.so*' -print -quit | grep -q .; then
        fail "$label: libfakeroot leaked into the private runtime"
        return 1
    fi
    if find "$libdir" -maxdepth 1 \( -name 'libvulkan.so*' -o -name 'libmvec.so*' \) -print -quit | grep -q .; then
        fail "$label: host-provided libvulkan/libmvec leaked into the private runtime"
        return 1
    fi
    pass "$label: no libfakeroot/libvulkan/libmvec in the private runtime"
}

check_private_elf_closure() {
    local label=$1
    local libdir=$2
    shift 2
    local -a roots=()
    local lib elf out path name arg
    for arg in "$@"; do
        if [[ -d "$arg" ]]; then
            while IFS= read -r -d '' elf; do
                roots+=("$elf")
            done < <(find "$arg" -type f \( -name '*.so' -o -name '*.so.*' \) -print0)
        elif [[ -e "$arg" ]]; then
            roots+=("$arg")
        fi
    done

    for lib in "$libdir"/*.so*; do
        [[ -e "$lib" ]] && roots+=("$lib")
    done

    for elf in "${roots[@]}"; do
        [[ -e "$elf" ]] || continue
        out="$(env -u LD_PRELOAD -u LD_AUDIT \
            LD_LIBRARY_PATH="$libdir${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
            ldd "$elf" 2>&1)" || {
            fail "$label: ldd failed for $elf"
            printf '%s\n' "$out" >&2
            return 1
        }
        if printf '%s\n' "$out" | grep -q 'not found'; then
            fail "$label: unresolved dependency in $elf"
            printf '%s\n' "$out" >&2
            return 1
        fi
        while IFS= read -r path; do
            [[ -n "$path" ]] || continue
            name="${path##*/}"
            if vrc_is_excluded_library "$name"; then
                continue
            fi
            if [[ "$path" == "$libdir/"* ]]; then
                continue
            fi
            fail "$label: dependency resolves outside the private runtime: $path (from $(basename "$elf"))"
            return 1
        done < <(printf '%s\n' "$out" | awk '
            /=> \// { print $3 }
            /^[[:space:]]*\/.*\(0x/ { print $1 }
        ')
    done
    pass "$label: all non-excluded ELF dependencies resolve under the private runtime"
}

check_private_files() {
    local label=$1
    local libdir=$2
    local plugindir=$3
    local scanner=$4
    local spadir=$5

    if [[ -f "$libdir/libgstreamer-1.0.so.0" && -d "$plugindir" && -x "$scanner" && -d "$spadir" ]]; then
        pass "$label: private GStreamer libs/plugins/scanner/SPA present"
    else
        fail "$label: private runtime incomplete (libdir=$libdir plugindir=$plugindir scanner=$scanner spadir=$spadir)"
        return 1
    fi
    check_required_plugins "$label" "$plugindir"
    if [[ -f "$plugindir/libgstx264.so" || -f "$plugindir/libgstx264.so.0" ]]; then
        pass "$label: bundled x264 plugin present"
    else
        fail "$label: bundled x264 plugin missing"
        return 1
    fi
}

check_private_ldd() {
    local label=$1
    local binary=$2
    local libdir=$3
    local output
    output="$(env -u LD_PRELOAD -u LD_AUDIT \
        LD_LIBRARY_PATH="$libdir${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
        ldd "$binary" 2>&1)"
    if printf '%s\n' "$output" | grep -q 'not found'; then
        fail "$label: unresolved ELF dependencies"
        printf '%s\n' "$output" >&2
        return 1
    fi
    local resolved
    resolved="$(printf '%s\n' "$output" | grep -E 'libgstreamer|libgst[a-z]' | awk '{print $3}')"
    if [[ -z "$resolved" ]]; then
        fail "$label: ldd found no GStreamer libraries"
        return 1
    fi
    while IFS= read -r path; do
        [[ -z "$path" ]] && continue
        if [[ "$path" != "$libdir"/* ]]; then
            fail "$label: GStreamer library resolved outside the private runtime: $path"
            return 1
        fi
    done <<< "$resolved"
    pass "$label: ldd resolves GStreamer under the private runtime"
}

run_private_check() {
    local label=$1
    local launcher=$2
    local prefix=$3
    local appdir_mode=${4:-0}
    local output rc=0

    mkdir -p "$tmp/$label-home" "$tmp/$label-cache"
    output="$(
        env \
            HOME="$tmp/$label-home" \
            XDG_CACHE_HOME="$tmp/$label-cache" \
            XDG_CONFIG_HOME="$tmp/$label-home/.config" \
            XDG_RUNTIME_DIR="$tmp/$label-home" \
            VRC_STREAM_RECORDER_PREFIX="$prefix" \
            APPIMAGE_EXTRACT_AND_RUN=1 \
            NO_AT_BRIDGE=1 \
            "$launcher" --check 2>&1
    )" || rc=$?
    printf '%s\n' "$output" | sed 's/^/    /'
    if [[ "$rc" != 0 ]]; then
        fail "$label: --check exited $rc"
        return 1
    fi
    if ! printf '%s\n' "$output" | grep -q '^GStreamer: 1\.28\.'; then
        fail "$label: --check did not report GStreamer 1.28.x"
        return 1
    fi
    if ! printf '%s\n' "$output" | grep -q '^Missing: \[\]'; then
        fail "$label: --check reported missing required elements"
        return 1
    fi
    if ! printf '%s\n' "$output" | grep -Eq '^Encoders: .*x264enc'; then
        fail "$label: --check did not report x264enc"
        return 1
    fi
    if ! printf '%s\n' "$output" | grep -Eq '^AAC: (fdkaacenc|aacenc)$'; then
        fail "$label: --check did not report a required AAC encoder"
        return 1
    fi
    pass "$label: --check reports GStreamer 1.28.x, Missing: [], x264 and AAC"
}

extract_deb() {
    local archive=$1
    local dest=$2
    mkdir -p "$dest"
    if command -v dpkg-deb >/dev/null 2>&1; then
        dpkg-deb -x "$archive" "$dest/root"
        dpkg-deb -f "$archive" Depends > "$dest/Depends"
        dpkg-deb -f "$archive" Package > "$dest/Package"
        return 0
    fi
    local ardir="$dest/ar"
    mkdir -p "$ardir" "$dest/root"
    (
        cd "$ardir"
        ar x "$archive"
    )
    local data control
    data="$(find "$ardir" -maxdepth 1 -type f -name 'data.tar.*' | head -n 1)"
    control="$(find "$ardir" -maxdepth 1 -type f -name 'control.tar.*' | head -n 1)"
    [[ -n "$data" && -n "$control" ]] || return 1
    tar -xf "$data" -C "$dest/root"
    mkdir -p "$dest/control"
    tar -xf "$control" -C "$dest/control"
    cp "$dest/control/control" "$dest/control.txt"
    awk '/^Depends:/ { sub(/^Depends:[[:space:]]*/, ""); print; exit }' \
        "$dest/control.txt" > "$dest/Depends"
    awk '/^Package:/ { print $2; exit }' "$dest/control.txt" > "$dest/Package"
}

verify_deb() {
    local archive=$1
    require_file "$archive" || return 0
    archive="$(absolute_path "$archive")"
    local name
    name="deb:$(basename "$archive")"
    echo "==> $name"
    local dest="$tmp/$(basename "$archive").extract"
    export LC_ALL=C
    if ! extract_deb "$archive" "$dest"; then
        fail "$name: extraction failed"
        return 0
    fi
    local label
    label="$(cat "$dest/Package" 2>/dev/null || echo vrc-stream-recorder)"
    check_no_gstreamer_dependency "$name" "$(cat "$dest/Depends")"
    local prefix="$dest/root/opt/vrc-stream-recorder"
    check_private_files "$name" "$prefix/lib" "$prefix/lib/gstreamer-1.0" \
        "$prefix/libexec/gstreamer-1.0/gst-plugin-scanner" "$prefix/spa-0.2"
    check_private_ldd "$name" "$prefix/vrc-stream-recorder" "$prefix/lib"
    check_plugin_ldd "$name" "$prefix/lib/gstreamer-1.0" "$prefix/lib"
    check_no_fakeroot "$name" "$prefix/lib"
    check_private_elf_closure "$name" "$prefix/lib" \
        "$prefix/vrc-stream-recorder" \
        "$prefix/libexec/gstreamer-1.0/gst-plugin-scanner" \
        "$prefix/lib/gstreamer-1.0" "$prefix/spa-0.2"
    if [[ ! -x "$dest/root/usr/bin/vrc-stream-recorder" ]]; then
        fail "$name: /usr/bin/vrc-stream-recorder wrapper missing"
        return 0
    fi
    run_private_check "$name" "$dest/root/usr/bin/vrc-stream-recorder" "$prefix"
}

verify_appimage() {
    local archive=$1
    require_file "$archive" || return 0
    archive="$(absolute_path "$archive")"
    local name
    name="appimage:$(basename "$archive")"
    echo "==> $name"
    local dest="$tmp/$(basename "$archive").extract"
    mkdir -p "$dest"
    chmod +x "$archive"
    if ! (cd "$dest" && "$archive" --appimage-extract >/dev/null 2>&1); then
        fail "$name: extraction failed"
        return 0
    fi
    local appdir="$dest/squashfs-root"
    check_private_files "$name" "$appdir/usr/lib/x86_64-linux-gnu" \
        "$appdir/usr/lib/x86_64-linux-gnu/gstreamer-1.0" \
        "$appdir/usr/lib/x86_64-linux-gnu/gstreamer-1.0/gst-plugin-scanner" \
        "$appdir/usr/lib/spa-0.2"
    check_private_ldd "$name" "$appdir/usr/bin/vrc-stream-recorder" \
        "$appdir/usr/lib/x86_64-linux-gnu"
    check_plugin_ldd "$name" "$appdir/usr/lib/x86_64-linux-gnu/gstreamer-1.0" \
        "$appdir/usr/lib/x86_64-linux-gnu"
    check_no_fakeroot "$name" "$appdir/usr/lib/x86_64-linux-gnu"
    check_private_elf_closure "$name" "$appdir/usr/lib/x86_64-linux-gnu" \
        "$appdir/usr/bin/vrc-stream-recorder" \
        "$appdir/usr/lib/x86_64-linux-gnu/gstreamer-1.0" \
        "$appdir/usr/lib/x86_64-linux-gnu/gstreamer-1.0/gst-plugin-scanner" \
        "$appdir/usr/lib/spa-0.2"
    run_private_check "$name" "$appdir/AppRun" "$appdir" 1
}

verify_tar() {
    local archive=$1
    require_file "$archive" || return 0
    archive="$(absolute_path "$archive")"
    local name
    name="tar:$(basename "$archive")"
    echo "==> $name"
    local dest="$tmp/$(basename "$archive").extract"
    mkdir -p "$dest"
    if ! tar -xzf "$archive" -C "$dest"; then
        fail "$name: extraction failed"
        return 0
    fi
    local appdir="$dest/VRCStreamRecorder"
    check_private_files "$name" "$appdir/usr/lib/x86_64-linux-gnu" \
        "$appdir/usr/lib/x86_64-linux-gnu/gstreamer-1.0" \
        "$appdir/usr/lib/x86_64-linux-gnu/gstreamer-1.0/gst-plugin-scanner" \
        "$appdir/usr/lib/spa-0.2"
    check_private_ldd "$name" "$appdir/usr/bin/vrc-stream-recorder" \
        "$appdir/usr/lib/x86_64-linux-gnu"
    check_plugin_ldd "$name" "$appdir/usr/lib/x86_64-linux-gnu/gstreamer-1.0" \
        "$appdir/usr/lib/x86_64-linux-gnu"
    check_no_fakeroot "$name" "$appdir/usr/lib/x86_64-linux-gnu"
    check_private_elf_closure "$name" "$appdir/usr/lib/x86_64-linux-gnu" \
        "$appdir/usr/bin/vrc-stream-recorder" \
        "$appdir/usr/lib/x86_64-linux-gnu/gstreamer-1.0" \
        "$appdir/usr/lib/x86_64-linux-gnu/gstreamer-1.0/gst-plugin-scanner" \
        "$appdir/usr/lib/spa-0.2"
    run_private_check "$name" "$appdir/vrc-stream-recorder" "$appdir" 1
}

verify_arch() {
    local archive=$1
    require_file "$archive" || return 0
    archive="$(absolute_path "$archive")"
    local name
    name="arch:$(basename "$archive")"
    echo "==> $name"
    local dest="$tmp/$(basename "$archive").extract"
    mkdir -p "$dest"
    if ! tar --zstd -xf "$archive" -C "$dest"; then
        fail "$name: extraction failed"
        return 0
    fi
    if [[ ! -f "$dest/.PKGINFO" ]]; then
        fail "$name: .PKGINFO missing"
        return 0
    fi
    check_no_gstreamer_dependency "$name" "$(grep '^depend = ' "$dest/.PKGINFO" || true)"
    local prefix="$dest/opt/vrc-stream-recorder"
    check_private_files "$name" "$prefix/lib" "$prefix/lib/gstreamer-1.0" \
        "$prefix/libexec/gstreamer-1.0/gst-plugin-scanner" "$prefix/spa-0.2"
    check_private_ldd "$name" "$prefix/vrc-stream-recorder" "$prefix/lib"
    check_plugin_ldd "$name" "$prefix/lib/gstreamer-1.0" "$prefix/lib"
    check_no_fakeroot "$name" "$prefix/lib"
    check_private_elf_closure "$name" "$prefix/lib" \
        "$prefix/vrc-stream-recorder" \
        "$prefix/libexec/gstreamer-1.0/gst-plugin-scanner" \
        "$prefix/lib/gstreamer-1.0" "$prefix/spa-0.2"
    if [[ ! -x "$dest/usr/bin/vrc-stream-recorder" ]]; then
        fail "$name: /usr/bin/vrc-stream-recorder wrapper missing"
        return 0
    fi
    run_private_check "$name" "$dest/usr/bin/vrc-stream-recorder" "$prefix"
}

for path in "${deb_paths[@]}"; do verify_deb "$path"; done
for path in "${appimage_paths[@]}"; do verify_appimage "$path"; done
for path in "${tar_paths[@]}"; do verify_tar "$path"; done
for path in "${arch_paths[@]}"; do verify_arch "$path"; done

cat <<'EOF'

NOTE: these are package-runtime checks, not Ubuntu 24.04 acceptance. A dev
build made from the host GStreamer prefix is not release proof. Release
acceptance still needs CI-built packages installed on a clean Ubuntu 24.04
machine (apt/dpkg install, --check, recording).
EOF

echo "Summary: $passes passed, $failures failed."
if ((failures != 0)); then
    exit 1
fi

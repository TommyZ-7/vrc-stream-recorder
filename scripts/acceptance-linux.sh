#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Linux acceptance helper for VRC Stream Recorder.
#
# What this script automates:
#   - runs `--check`
#   - starts the app with `--test-source` in an isolated XDG/HOME tree
#   - starts and stops recording through real OSC UDP packets
#   - ffprobes the output for H.264 High, BT.709 limited range, CFR 30/60,
#     resolution caps, and 1/2/3 AAC tracks
#   - optionally kills the process with SIGKILL and probes the fragmented MP4
#   - optionally fills a small tmpfs and verifies the disk-threshold auto-stop
#
# What this script does NOT automate:
#   - a real VRChat / Spout2PW / PipeWire camera source
#   - tray menu clicks, balloon visibility, or settings-window focus
#   - GPU (VAAPI/NVENC/Vulkan) encode; the matrix forces x264
#   - a real install through apt/dpkg/pacman
#
# Build the binary with the synthetic sources first:
#   cargo build --release -p vrc-app --features test-source
#
# Usage:
#   scripts/acceptance-linux.sh --quick
#   scripts/acceptance-linux.sh                  # full 30-second matrix
#   scripts/acceptance-linux.sh --app ./dist/VRCStreamRecorder-0.2.5-linux-x86_64.AppImage --quick
#   sudo scripts/acceptance-linux.sh --disk-test
#
# Exit code 0 means every case that ran passed. Skipped cases (no root, no
# tmpfs) are reported separately and do not count as passes.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
app="${VRC_APP:-$root/target/release/vrc-stream-recorder}"
seconds=30
mode=full
keep=0
check_only=0
run_crash=0
disk_test=0
osc_port=9001
ffprobe_bin="${FFPROBE:-ffprobe}"

usage() {
    cat <<'EOF'
usage: acceptance-linux.sh [options]

options:
  --app PATH          Application binary or AppImage (default: target/release).
  --seconds N         Recording length per case (default: 30).
  --quick             Run one 1080p30, 1-track case instead of the full matrix.
  --check-only        Run `--check` and exit.
  --crash             Run the SIGKILL fragmented-MP4 case in addition.
  --disk-test         Run the tmpfs disk-threshold case (requires root/mount).
  --keep              Keep per-case temporary directories and logs.
  --osc-port N        OSC listen port (default: 9001).
  --ffprobe PATH      ffprobe executable (default: ffprobe, or $FFPROBE).
  -h, --help          Show this help.
EOF
}

while (($# > 0)); do
    case "$1" in
        --app)
            app=$2
            shift 2
            ;;
        --seconds)
            seconds=$2
            shift 2
            ;;
        --quick)
            mode=quick
            shift
            ;;
        --check-only)
            check_only=1
            shift
            ;;
        --crash)
            run_crash=1
            shift
            ;;
        --disk-test)
            disk_test=1
            shift
            ;;
        --keep)
            keep=1
            shift
            ;;
        --osc-port)
            osc_port=$2
            shift 2
            ;;
        --ffprobe)
            ffprobe_bin=$2
            shift 2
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

if [[ ! -x "$app" ]]; then
    echo "error: application is not executable: $app" >&2
    echo "build it with: cargo build --release -p vrc-app --features test-source" >&2
    exit 2
fi
app="$(cd "$(dirname "$app")" && pwd)/$(basename "$app")"

for tool in "$ffprobe_bin" python3 tar; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "error: required tool not found: $tool" >&2
        exit 2
    fi
done

tmp_root="$(mktemp -d "${TMPDIR:-/tmp}/vrc-acceptance-linux.XXXXXX")"
declare -a cleanup_dirs=()
cleanup() {
    if [[ "$keep" != 1 ]]; then
        rm -rf "$tmp_root"
    else
        echo "kept temporary files under $tmp_root"
    fi
}
trap cleanup EXIT

passes=0
failures=0
skips=0

pass() {
    printf 'PASS: %s\n' "$*"
    passes=$((passes + 1))
}

fail() {
    printf 'FAIL: %s\n' "$*" >&2
    failures=$((failures + 1))
}

skip() {
    printf 'SKIP: %s\n' "$*"
    skips=$((skips + 1))
}

send_osc() {
    local port=$1
    local value=$2
    python3 - "$port" "$value" <<'PY'
import socket
import sys

port = int(sys.argv[1])
value = sys.argv[2].lower() == "true"


def osc_string(text: str) -> bytes:
    data = text.encode("ascii") + b"\0"
    return data + b"\0" * ((4 - len(data) % 4) % 4)


address = osc_string("/avatar/parameters/VRCStreamCam_Record")
tags = osc_string(",T" if value else ",F")
message = address + tags
sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
try:
    sock.sendto(message, ("127.0.0.1", port))
finally:
    sock.close()
PY
}

write_config() {
    local dir=$1
    local fps=$2
    local cap=$3
    local tracks=$4
    local output_dir=$5
    local threshold_gb=${6:-1}
    local config_dir="$dir/.config/vrc-stream-recorder"
    mkdir -p "$config_dir" "$output_dir"
    cat > "$config_dir/config.toml" <<EOF
schema_version = 1

[output]
dir = "$output_dir"
fps = $fps
resolution_cap = $cap
encoder = "x264"
color_range = "limited"

[audio]
vrchat_enabled = true
mic_enabled = true
track_layout = $tracks

[osc]
enabled = true
listen_port = $osc_port

[system]
disk_threshold_gb = $threshold_gb
auto_update = false
language = "en"
EOF
}

latest_mp4() {
    local dir=$1
    find "$dir" -maxdepth 1 -type f -name '*.mp4' -printf '%T@ %p\n' 2>/dev/null \
        | sort -n \
        | tail -n 1 \
        | cut -d' ' -f2-
}

wait_for_mp4() {
    local dir=$1
    local timeout=${2:-20}
    local deadline=$((SECONDS + timeout))
    local file=""
    while ((SECONDS < deadline)); do
        file="$(latest_mp4 "$dir")"
        if [[ -n "$file" && -s "$file" ]]; then
            printf '%s\n' "$file"
            return 0
        fi
        sleep 0.5
    done
    return 1
}

wait_for_stop_log() {
    local log=$1
    local timeout=${2:-30}
    local deadline=$((SECONDS + timeout))
    local file=""
    while ((SECONDS < deadline)); do
        if [[ -f "$log" ]] && grep -q 'recording stopped:' "$log"; then
            return 0
        fi
        sleep 0.5
    done
    return 1
}

wait_for_stable_size() {
    local file=$1
    local timeout=${2:-20}
    local deadline=$((SECONDS + timeout))
    local previous=-1
    local size
    while ((SECONDS < deadline)); do
        if [[ -f "$file" ]]; then
            size="$(stat -c '%s' "$file" 2>/dev/null || echo 0)"
            if ((size > 0 && size == previous)); then
                return 0
            fi
            previous=$size
        fi
        sleep 0.5
    done
    return 1
}

stop_app() {
    local pid=$1
    if kill -0 "$pid" 2>/dev/null; then
        kill -TERM "$pid" 2>/dev/null || true
        for _ in $(seq 1 30); do
            if ! kill -0 "$pid" 2>/dev/null; then
                wait "$pid" 2>/dev/null || true
                return 0
            fi
            sleep 0.5
        done
        kill -KILL "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        return 1
    fi
    wait "$pid" 2>/dev/null || true
    return 0
}

probe_and_check() {
    local file=$1
    local fps=$2
    local cap=$3
    local tracks=$4
    local expected_seconds=$5
    local crash_mode=${6:-0}

    "$ffprobe_bin" -v error -show_streams -show_format -of json "$file" \
        | python3 - "$fps" "$cap" "$tracks" "$expected_seconds" "$crash_mode" <<'PY'
import json
import sys

fps = int(sys.argv[1])
cap = int(sys.argv[2])
tracks = int(sys.argv[3])
expected_seconds = float(sys.argv[4])
crash_mode = sys.argv[5] == "1"

probe = json.load(sys.stdin)
streams = probe.get("streams", [])
video = next((s for s in streams if s.get("codec_type") == "video"), None)
audio = [s for s in streams if s.get("codec_type") == "audio"]


def fail(message: str) -> None:
    print(f"ffprobe check failed: {message}", file=sys.stderr)
    raise SystemExit(1)


if not video:
    fail("no video stream")
if video.get("codec_name") != "h264":
    fail(f"video codec is {video.get('codec_name')!r}, expected h264")
if video.get("profile") != "High":
    fail(f"video profile is {video.get('profile')!r}, expected High")

expected_height = min(1080, cap)
expected_width = expected_height * 16 // 9
if int(video.get("width", 0)) != expected_width or int(video.get("height", 0)) != expected_height:
    fail(
        f"resolution is {video.get('width')}x{video.get('height')}, "
        f"expected {expected_width}x{expected_height}"
    )

if video.get("color_space") != "bt709":
    fail(f"color_space is {video.get('color_space')!r}, expected bt709")
if video.get("color_range") != "tv":
    fail(f"color_range is {video.get('color_range')!r}, expected tv (limited)")
if video.get("color_transfer") != "bt709":
    fail(f"color_transfer is {video.get('color_transfer')!r}, expected bt709")
if video.get("color_primaries") != "bt709":
    fail(f"color_primaries is {video.get('color_primaries')!r}, expected bt709")

rate = video.get("avg_frame_rate") or video.get("r_frame_rate") or "0/1"
try:
    numerator, denominator = (int(part) for part in rate.split("/", 1))
    actual_fps = numerator / denominator if denominator else 0
except ValueError:
    actual_fps = 0
if abs(actual_fps - fps) > 0.01:
    fail(f"frame rate is {rate!r}, expected {fps}/1")

if len(audio) != tracks:
    fail(f"audio stream count is {len(audio)}, expected {tracks}")
for index, stream in enumerate(audio):
    if stream.get("codec_name") != "aac":
        fail(f"audio stream {index} codec is {stream.get('codec_name')!r}, expected aac")
    if int(stream.get("sample_rate", 0)) != 48000:
        fail(f"audio stream {index} sample rate is {stream.get('sample_rate')!r}, expected 48000")
    if int(stream.get("channels", 0)) != 2:
        fail(f"audio stream {index} channels are {stream.get('channels')!r}, expected 2")

duration = 0.0
for candidate in (probe.get("format", {}).get("duration"), video.get("duration")):
    if candidate not in (None, "N/A"):
        try:
            duration = max(duration, float(candidate))
        except ValueError:
            pass
if crash_mode:
    if duration <= 0:
        fail("crashed recording has no positive duration")
else:
    if duration < expected_seconds - 3:
        fail(f"duration is {duration:.2f}s, expected at least {expected_seconds - 3:.2f}s")
PY
}

run_case() {
    local name=$1
    local fps=$2
    local cap=$3
    local tracks=$4
    local crash=${5:-0}
    local case_dir="$tmp_root/$name"
    local output_dir="$case_dir/VRChat"
    local log_out="$case_dir/app-out.log"
    local log_err="$case_dir/app-err.log"
    local pid=""
    local file=""

    mkdir -p "$case_dir" "$output_dir"
    write_config "$case_dir" "$fps" "$cap" "$tracks" "$output_dir"

    echo "==> case $name (${fps} fps, cap ${cap}, ${tracks} audio track(s), ${seconds}s)"

    env \
        HOME="$case_dir" \
        XDG_CONFIG_HOME="$case_dir/.config" \
        XDG_CACHE_HOME="$case_dir/.cache" \
        XDG_RUNTIME_DIR="$case_dir" \
        XDG_VIDEOS_DIR="$case_dir/Videos" \
        GST_REGISTRY_1_0="$case_dir/gst-registry.bin" \
        GST_REGISTRY="$case_dir/gst-registry.bin" \
        APPIMAGE_EXTRACT_AND_RUN=1 \
        NO_AT_BRIDGE=1 \
        "$app" --daemon --test-source --debug >"$log_out" 2>"$log_err" &
    pid=$!

    # Give GStreamer and the tray/IPC initialization time to start. A missing
    # display or tray host is logged as a warning and does not stop recording.
    sleep 3
    if ! kill -0 "$pid" 2>/dev/null; then
        fail "$name: application exited before recording (see $log_err)"
        if [[ "$keep" != 1 ]]; then rm -rf "$case_dir"; fi
        return 1
    fi

    # The OSC edge tracker has a two-second grace period. Seed false, wait
    # past the grace period, then send true.
    for _ in 1 2 3 4; do
        send_osc "$osc_port" false
        sleep 0.5
    done
    sleep 0.5
    send_osc "$osc_port" true

    if ! file="$(wait_for_mp4 "$output_dir" 20)"; then
        fail "$name: recording did not start (see $log_err)"
        stop_app "$pid" || true
        if [[ "$keep" != 1 ]]; then rm -rf "$case_dir"; fi
        return 1
    fi

    if [[ "$crash" == 1 ]]; then
        sleep 7
        kill -KILL "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        sleep 1
        if probe_and_check "$file" "$fps" "$cap" "$tracks" 7 1; then
            pass "$name (SIGKILL after 7s; fragmented MP4 probed)"
        else
            fail "$name: fragmented MP4 after SIGKILL did not probe"
        fi
        if [[ "$keep" != 1 ]]; then rm -rf "$case_dir"; fi
        return 0
    fi

    sleep "$seconds"
    send_osc "$osc_port" false

    if ! wait_for_stop_log "$log_err" 30 && ! wait_for_stop_log "$log_out" 30; then
        fail "$name: no 'recording stopped' log message"
        stop_app "$pid" || true
        if [[ "$keep" != 1 ]]; then rm -rf "$case_dir"; fi
        return 1
    fi
    wait_for_stable_size "$file" 20 || true

    if ! stop_app "$pid"; then
        fail "$name: application did not exit after SIGTERM"
    fi

    if probe_and_check "$file" "$fps" "$cap" "$tracks" "$seconds"; then
        pass "$name ($file)"
    else
        fail "$name: ffprobe checks failed (see $file)"
    fi

    if [[ "$keep" != 1 ]]; then
        rm -rf "$case_dir"
    fi
    return 0
}

run_disk_case() {
    local name="disk-threshold"
    local case_dir="$tmp_root/$name"
    local mount_dir="$case_dir/disk"
    local output_dir="$mount_dir/VRChat"
    local log_out="$case_dir/app-out.log"
    local log_err="$case_dir/app-err.log"
    local pid=""

    if [[ "$(id -u)" != 0 ]]; then
        skip "$name: requires root and mount (run with sudo --disk-test)"
        return 0
    fi
    if ! command -v mount >/dev/null 2>&1; then
        skip "$name: mount is not available"
        return 0
    fi

    mkdir -p "$mount_dir" "$case_dir"
    if ! mount -t tmpfs -o size=3G tmpfs "$mount_dir" 2>/dev/null; then
        skip "$name: tmpfs mount failed"
        return 0
    fi
    trap 'umount "$mount_dir" 2>/dev/null || true' RETURN

    mkdir -p "$output_dir"
    # 1 GiB threshold + 1 GiB start margin; 3 GiB tmpfs starts with enough
    # free space, then the fill file drops it below the threshold.
    write_config "$case_dir" 30 1080 1 "$output_dir" 1
    echo "==> case $name (tmpfs fill below threshold)"
    env \
        HOME="$case_dir" \
        XDG_CONFIG_HOME="$case_dir/.config" \
        XDG_CACHE_HOME="$case_dir/.cache" \
        XDG_RUNTIME_DIR="$case_dir" \
        XDG_VIDEOS_DIR="$case_dir/Videos" \
        GST_REGISTRY_1_0="$case_dir/gst-registry.bin" \
        GST_REGISTRY="$case_dir/gst-registry.bin" \
        APPIMAGE_EXTRACT_AND_RUN=1 \
        NO_AT_BRIDGE=1 \
        "$app" --daemon --test-source --debug >"$log_out" 2>"$log_err" &
    pid=$!
    sleep 3
    for _ in 1 2 3 4; do
        send_osc "$osc_port" false
        sleep 0.5
    done
    sleep 0.5
    send_osc "$osc_port" true

    local file=""
    if ! file="$(wait_for_mp4 "$output_dir" 20)"; then
        fail "$name: recording did not start"
        stop_app "$pid" || true
        return 1
    fi

    # Fill the tmpfs until less than the 1 GiB threshold remains.
    dd if=/dev/zero of="$mount_dir/fill" bs=1M count=2300 status=none || true
    if wait_for_stop_log "$log_err" 30 || wait_for_stop_log "$log_out" 30; then
        pass "$name (auto-stop after filling the tmpfs)"
    else
        fail "$name: recording did not stop below the disk threshold"
    fi
    stop_app "$pid" || true
    umount "$mount_dir" 2>/dev/null || true
    if [[ "$keep" != 1 ]]; then
        rm -rf "$case_dir"
    fi
    return 0
}

run_check() {
    echo "==> $app --check"
    if "$app" --check; then
        pass "--check"
    else
        fail "--check"
    fi
}

echo "Application: $app"
echo "ffprobe: $(command -v "$ffprobe_bin")"
run_check

if [[ "$check_only" == 1 ]]; then
    echo
    echo "Check-only run: $passes passed, $failures failed, $skips skipped."
    [[ "$failures" == 0 ]]
    exit
fi

if [[ "$mode" == "quick" ]]; then
    if [[ "$seconds" -gt 15 ]]; then
        seconds=15
    fi
    run_case quick-1080p30-1 30 1080 1 || true
else
    for cap in 720 1080 1440 2160; do
        for fps in 30 60; do
            for tracks in 1 2 3; do
                run_case "cap${cap}-fps${fps}-tracks${tracks}" "$fps" "$cap" "$tracks" || true
            done
        done
    done
fi

if [[ "$run_crash" == 1 || "$mode" == "full" ]]; then
    run_case "crash-fmp4" 30 1080 1 1 || true
fi
if [[ "$disk_test" == 1 ]]; then
    run_disk_case || true
fi

cat <<'EOF'

MANUAL CHECKS STILL REQUIRED (this script does not automate them):
  - real VRChat camera through Spout2PW + PipeWire, and real VRChat audio
  - tray left/right click, settings window, balloon notifications
  - closing the settings window while recording (daemon/tray/OSC keep running)
  - killing/hanging the settings GUI process while recording continues
  - tray Quit finalizes the MP4 and closes the settings window
  - second-launch focus and login autostart on a real desktop (--autostart
    starts the daemon only, never a settings window)
  - VAAPI / NVENC / Vulkan hardware encode (the matrix forces x264)
  - apt/dpkg/pacman install and auto-update apply
This script launches `--daemon --test-source` directly so the PID and debug
log belong to the recording daemon process.
Record the results in docs/acceptance.md; do not mark unrun items as passed.
EOF

echo
echo "Summary: $passes passed, $failures failed, $skips skipped."
if [[ "$failures" != 0 ]]; then
    exit 1
fi

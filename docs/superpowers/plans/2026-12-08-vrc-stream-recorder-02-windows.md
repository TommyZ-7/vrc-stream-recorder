# VRC Stream Recorder — Windows 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Windows 11 x86_64 で、Spout2 `VRCSender1` 映像と WASAPI プロセスループバック音声を D3D11 経由で fMP4 に録画し、Win32 トレイ・設定画面・OSC を備えた実用版を作る。

**Architecture:** Plan 1 の Rust workspace に `platform-windows` と `spout2src` を追加する。`spout2src` は Spout2 SDK と GStreamer D3D11 を使う C++ プラグイン。Windows 側の音声は GStreamer `wasapi2src` のプロセスツリーループバック。トレイは `windows` crate で Win32 を直接実装する。

**Tech Stack:** Rust 1.99 / GStreamer 1.28（API は 1.24）/ gstreamer-rs 0.25 / Spout2 SDK (SpoutDX) / D3D11 / WASAPI / Win32 / `windows` crate / Inno Setup（配布は Plan 3）。

**Spec:** `docs/superpowers/specs/2026-12-08-vrc-stream-recorder-design.md`
**Prerequisite:** `docs/superpowers/plans/2026-12-08-vrc-stream-recorder-01-foundation-linux.md` 完了。

## Global Constraints

- Windows 11 build 22000 以降のみ。Windows 10 は起動・インストールを拒否する。
- Windows 実機は **AMD GPU**。`amfh264enc` を主経路として受け入れる。NVIDIA / Intel は実装するが実機未検証。
- 実機確認は **受け入れ時の一度**。CI とテスト送信ツールで可能な限り自動検証する。
- 映像は H.264 High、GOP 2 秒、CFR 30/60 fps（既定 60）、解像度上限 2160p、BT.709 SDR（limited 既定）。
- HDR / 10-bit 以上の Spout フォーマットは開始失敗＋トレイ通知（SDR のみ対応）。
- Spout 送信元名は `VRCSender1` 固定。GPU アダプタは VRChat と一致必須。
- 音声は 48 kHz / stereo / AAC-LC 192 kbps。VRChat 音声はプロセスツリーループバック、マイクは OS 入力。既定は両方有効。
- fMP4 は 5 秒フラグメント。入力消失 5 秒で自動停止。空き容量閾値 5 GB。
- OSC はアプリが 9001 で受信、9000 へ送信。パラメータ名は Plan 1 と同じ。
- ログファイルなし。診断はメモリのみ。GPL-3.0-or-later。コード署名なし（CI フックのみ）。
- 実 VRChat / Spout2 は開発環境にないため、`spout2-test-sender` と CI の WARP テストを用意する。

## Review Focus

- Spout 送信元の解像度変更、アダプタ不一致、送信者消失で、落ちずに開始失敗または 5 秒停止する。
- VRChat プロセスは存在するが render stream がない場合、開始失敗する（無音で開始しない）。
- VRChat が再起動して PID が変わる場合、録画中の音声ソース異常として停止・確定する。
- D3D11 デバイス / エンコーダのアダプタが一致しない場合、手動モードはフォールバックせず失敗する。
- Windows 11 未満、トレイのメニュー状態、二重起動のフォーカスが仕様どおり動く。

---

### Task W1: Windows workspace, CI, and platform crate stubs

**Files:**
- Modify: `Cargo.toml`
- Create: `crates/platform-windows/Cargo.toml`
- Create: `crates/platform-windows/src/lib.rs`
- Create: `crates/spout2src/Cargo.toml`
- Create: `crates/spout2src/build.rs`
- Create: `crates/spout2src/src/lib.rs`
- Create: `.github/workflows/windows.yml`

**Interfaces:**
- Produces: workspace members `vrc-platform-windows`, `vrc-spout2src`.
- Produces: `vrc_platform_windows::WindowsPlatform` (empty shell until later tasks).
- Produces: CI that installs GStreamer 1.28 MSVC x86_64 to `C:\gstreamer` and sets `GSTREAMER_1_0_ROOT_MSVC_X86_64`.

- [ ] **Step 1: Add the crates and Windows CI**

`crates/platform-windows/Cargo.toml`:

```toml
[package]
name = "vrc-platform-windows"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true

[dependencies]
vrc-core = { path = "../core" }
vrc-gstpipe = { path = "../gstpipe" }
vrc-platform = { path = "../platform" }
gstreamer.workspace = true
sysinfo = "0.33"

[target.'cfg(windows)'.dependencies]
windows = { version = "0.61", features = ["Win32_Foundation", "Win32_System_Registry", "Win32_UI_Shell", "Win32_UI_WindowsAndMessaging", "Win32_System_Threading", "Win32_Media_Audio", "Win32_Graphics_Dxgi"] }
```

`crates/spout2src/Cargo.toml`:

```toml
[package]
name = "vrc-spout2src"
version.workspace = true
edition.workspace = true
license.workspace = true
build = "build.rs"

[lib]
crate-type = ["cdylib", "rlib"]
```

`crates/platform-windows/src/lib.rs`:

```rust
// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(windows)]
```

`crates/spout2src/src/lib.rs`:

```rust
// SPDX-License-Identifier: GPL-3.0-or-later
// The actual GStreamer element is implemented in C++ in Task W3.
```

`crates/spout2src/build.rs`: on non-Windows, return `Ok(())` without compiling (so Linux CI can `cargo check --workspace`). On Windows, compile `plugin.cpp` / `spout2src.cpp` with `cc` and link GStreamer libs from `GSTREAMER_1_0_ROOT_MSVC_X86_64`. In Task W1, the C++ files do not exist yet; gate the compile on their presence and add them in Task W3.

`.github/workflows/windows.yml`:

```yaml
name: windows

on:
  push:
  pull_request:

jobs:
  build:
    runs-on: windows-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - name: Install GStreamer 1.28
        shell: pwsh
        run: |
          $url = "https://gstreamer.freedesktop.org/data/pkg/windows/1.28.8/msvc/gstreamer-1.0-msvc-x86_64-1.28.8.exe"
          Invoke-WebRequest -Uri $url -OutFile gstreamer.exe
          Start-Process .\gstreamer.exe -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/DIR=C:\gstreamer' -Wait
          echo "GSTREAMER_1_0_ROOT_MSVC_X86_64=C:\gstreamer\1.0\msvc_x86_64" >> $env:GITHUB_ENV
          echo "C:\gstreamer\1.0\msvc_x86_64\bin" >> $env:GITHUB_PATH
      - run: cargo check --workspace
      - run: cargo test --workspace -- --test-threads=1
```

If the GStreamer installer layout differs, adjust the root to the directory containing `bin/gst-inspect-1.0.exe`; do not hardcode a different version without updating the spec.

- [ ] **Step 2: Run the Linux unaffected checks**

Run: `cargo check --workspace`
Expected: PASS on Linux (Windows crates compile as empty stubs).

- [ ] **Step 3: Commit**

```bash
git add Cargo.toml crates/platform-windows crates/spout2src .github/workflows/windows.yml
git commit -m "chore: add Windows workspace crates and CI"
```

---

### Task W2: `spout2-test-sender` (D3D11 test pattern)

**Files:**
- Create: `tools/spout2-test-sender/CMakeLists.txt`
- Create: `tools/spout2-test-sender/main.cpp`
- Create: `tools/spout2-test-sender/README.md`
- Create: `third_party/spout2/` (vendored SpoutDX SDK, BSD-2)
- Modify: `.github/workflows/windows.yml`

**Interfaces:**
- Produces: `spout2-test-sender.exe` that creates a D3D11 device, creates a `VRCSender1` Spout sender, and renders a moving SMPTE-like pattern at a configurable resolution/fps.
- CLI: `--sender VRCSender1 --width 1920 --height 1080 --fps 60 --seconds 0` (0 = forever).
- Produces: a `--check` mode that prints the selected adapter LUID and exits 0.

- [ ] **Step 1: Vendor Spout2 SDK**

Pin the Spout2 SDK commit in `third_party/spout2/README.md`; copy the `SPOUTSDK/SpoutDirectX/SpoutDX` sources and `SpoutGL` dependencies required by SpoutDX. Add the Spout2 BSD-2 license to `third_party/spout2/LICENSE`. Do not fetch at build time.

- [ ] **Step 2: Write the sender**

`main.cpp`:
- Parse args.
- Create `ID3D11Device` / `ID3D11DeviceContext` with `D3D11CreateDevice`.
- Create a `SpoutDX` sender; `SetSenderName("VRCSender1")`; `SetSenderFormat(DXGI_FORMAT_B8G8R8A8_UNORM)`; `OpenDirectX11(device)`.
- Each frame: update a simple gradient/moving bar in a staging texture; `SendTexture(texture)`.
- Print the adapter LUID (`GetAdapterLuid` or query DXGI adapter) for diagnostics.
- Exit after `--seconds` or on Ctrl+C.

- [ ] **Step 3: Build in CI**

Add a CMake step to `windows.yml`; run `spout2-test-sender --check` and assert exit 0. Run a 2-second sender and check `spout2-test-sender --sender VRCSender1` doesn't crash. WARP may not support shared textures; if `--check` fails on WARP, mark the step `continue-on-error` and rely on the manual acceptance.

- [ ] **Step 4: Commit**

```bash
git add tools/spout2-test-sender third_party/spout2 .github/workflows/windows.yml
git commit -m "test: add Spout2 test sender"
```

---

### Task W3: `spout2src` GStreamer plugin skeleton

**Files:**
- Create: `crates/spout2src/plugin.cpp`
- Create: `crates/spout2src/spout2src.cpp`
- Create: `crates/spout2src/spout2src.h`
- Modify: `crates/spout2src/build.rs`
- Test: `crates/spout2src/tests/inspect.rs` (Windows-only, `#[cfg(windows)]`)

**Interfaces:**
- Produces: element factory `spout2src` with properties:
  - `sender-name` (string, default `VRCSender1`)
  - `framerate` (guint, default 60)
  - `last-frame-time` (guint64, read-only; 0 = no frame yet)
  - `adapter-luid` (gint64, read-only)
- Produces: caps `video/x-raw(memory:D3D11Memory),format={BGRA,RGBA},width=[720,3840],height=[720,2160],framerate=[30/1,60/1]`.
- Produces: `gstspout2.dll` installable to `lib/gstreamer-1.0`.

- [ ] **Step 1: Write the failing inspect test**

```rust
#[test]
fn spout2src_is_registered_and_has_properties() {
    std::env::set_var("GST_PLUGIN_PATH", env!("CARGO_MANIFEST_DIR"));
    gst::init().unwrap();
    let el = gst::ElementFactory::make("spout2src").build().unwrap();
    assert!(el.has_property("sender-name"));
    assert!(el.has_property("framerate"));
    assert!(el.has_property("last-frame-time"));
}
```

- [ ] **Step 2: Implement the plugin**

- `GST_PLUGIN_DEFINE` with name `spout2`, description, version, license `LGPL` (the plugin code can be LGPL; the app is GPL-3.0), source.
- `GstSpout2Src` derives from `GstBaseSrc`; set `GST_BASE_SRC_FLAG_LIVE`; `gst_base_src_set_live(TRUE)`.
- `start`: create a SpoutDX receiver; check sender exists; create `GstD3D11Device` for the adapter LUID; open the shared texture; allocate a buffer pool.
- `create`: wait for the next frame tick; receive the latest texture; copy into a `GstD3D11Memory` buffer; set PTS/duration; update `last-frame-time` with `g_get_monotonic_time()`.
- `stop`: release receiver/device.
- `query`: report D3D11 caps, and propose a `GstD3D11BufferPool` downstream.
- Preflight: no sender -> `GST_FLOW_ERROR` with a clear message; `probe` helper in Rust reads `last-frame-time`.

- [ ] **Step 3: Build and inspect**

Run: `cargo build -p vrc-spout2src` on Windows.
Run: `gst-inspect-1.0 spout2src`.
Expected: element exists with properties and caps.

- [ ] **Step 4: Commit**

```bash
git add crates/spout2src
git commit -m "feat: add spout2src GStreamer element skeleton"
```

---

### Task W4: D3D11 zero-copy receive and CFR output

**Files:**
- Modify: `crates/spout2src/spout2src.cpp`
- Create: `crates/spout2src/tests/receive.rs` (Windows-only, ignored without a sender)
- Modify: `.github/workflows/windows.yml`

**Interfaces:**
- Produces: `spout2src` outputs real D3D11 textures; `last-frame-time` updates only on new sender frames.
- Produces: repeated output at `framerate` when the sender has no new frame.
- Produces: keyed-mutex synchronization: acquire before `CopyResource`, release after.

- [ ] **Step 1: Write the failing receive test**

```rust
#[test]
#[ignore = "requires spout2-test-sender"]
fn receives_1080p_bgra_frames() {
    // start spout2-test-sender in a child process
    // run: spout2src sender-name=VRCSender1 ! video/x-raw(memory:D3D11Memory) ! d3d11convert ! video/x-raw,format=NV12 ! fakesink num-buffers=30
    // assert exit status 0
}
```

- [ ] **Step 2: Implement the receive path**

- Use `SpoutDX::ReceiveTexture(&texture)` or `OpenSharedTexture` + `IDXGIKeyedMutex`.
- Create the GstD3D11 buffer pool in `decide_allocation`/`propose_allocation`; acquire a buffer; get the texture; `CopyResource`; release the keyed mutex; set `GstVideoMeta` (format BGRA, width/height).
- Tick with `gst_clock_id_wait`; if no new frame, copy the last received texture into a fresh buffer.
- `last-frame-time` = `g_get_monotonic_time()` on new sender frame only.
- On sender disappearance: keep outputting the last frame; do not update `last-frame-time`; after 5 seconds the Rust watchdog stops.

- [ ] **Step 3: Run**

Run: `cargo test -p vrc-spout2src --test receive -- --ignored` with `spout2-test-sender` running.
Expected: pipeline consumes 30 frames and exits 0.

- [ ] **Step 4: Commit**

```bash
git add crates/spout2src .github/workflows/windows.yml
git commit -m "feat: receive Spout2 D3D11 textures with CFR"
```

---

### Task W5: Adapter, HDR, and resolution preflight

**Files:**
- Create: `crates/platform-windows/src/spout.rs`
- Modify: `crates/platform-windows/src/lib.rs`
- Test: `crates/platform-windows/src/spout.rs`

**Interfaces:**
- Produces: `SpoutSenderInfo { name, width, height, format: SpoutFormat, adapter_luid: i64 }`, `SpoutFormat { Bgra, Rgba, Rgb10A2, Other(String) }` (BGRx was removed after the W4 final review; DXGI 88 cannot be copied into GStreamer's BGRx/DXGI 87 texture).
- Produces: `probe_spout_sender(name: &str) -> Result<SpoutSenderInfo, StartError>`.
- Produces: `WindowsVideoInput` implementing `VideoInput`; `probe` validates 720..=2160, SDR format, adapter; `build_src` creates `spout2src`; `last_new_frame()` reads the element's `last-frame-time` (monotonic microseconds) or a shared probe timestamp and returns `Option<Instant>`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn hdr_10bit_format_is_rejected() {
    let info = SpoutSenderInfo { name: "VRCSender1".into(), width: 1920, height: 1080, format: SpoutFormat::Rgb10A2, adapter_luid: 1 };
    assert!(matches!(validate_sender(&info), Err(StartError::VideoHdrUnsupported)));
}

#[test]
fn resolution_outside_720_to_2160_is_rejected() {
    let info = SpoutSenderInfo { name: "VRCSender1".into(), width: 640, height: 360, format: SpoutFormat::Bgra, adapter_luid: 1 };
    assert!(matches!(validate_sender(&info), Err(StartError::VideoResolutionUnsupported { .. })));
}

#[test]
fn valid_sender_passes() {
    let info = SpoutSenderInfo { name: "VRCSender1".into(), width: 1920, height: 1080, format: SpoutFormat::Bgra, adapter_luid: 1 };
    assert!(validate_sender(&info).is_ok());
}
```

- [ ] **Step 2: Implement**

- `probe_spout_sender`: build a short-lived `spout2src` + `fakesink` pipeline, set it to PAUSED, read `adapter-luid` and the concrete src caps; no separate pre-start C++ helper is needed.
- `validate_sender`: width/height 720..=2160; format must be 8-bit BGRA/RGBA; BGRx (DXGI 88) and 10-bit/float -> `VideoHdrUnsupported`.
- `WindowsVideoInput::probe`: missing sender -> `VideoUnavailable("VRCSender1")`; adapter LUID 0 -> `VideoUnavailable("adapter")`.
- `build_src`: `gst::ElementFactory::make("spout2src").property("sender-name", "VRCSender1").property("framerate", plan.fps.as_u32())`.

- [ ] **Step 3: Run tests**

Run: `cargo test -p vrc-platform-windows spout::tests`
Expected: PASS (unit tests; no sender required).

- [ ] **Step 4: Commit**

```bash
git add crates/platform-windows/src/spout.rs crates/platform-windows/src/lib.rs
git commit -m "feat: validate Spout sender adapter, format, and resolution"
```

---

### Task W6: Windows video pipeline with D3D11 conversion and AMF encoder

**Files:**
- Modify: `crates/gstpipe/src/video.rs`
- Create: `crates/gstpipe/tests/windows_video.rs` (`#[cfg(windows)]`)
- Modify: `crates/core/src/encoder.rs` (AMF/QSV/MF specs already present)

**Interfaces:**
- Produces: `build_video_chain` Windows path:
  `spout2src ! d3d11convert ! capsfilter(NV12, W,H,fps,bt709,range) ! amfh264enc|nvd3d11h264enc|qsvh264enc|mfh264enc ! h264parse ! capsfilter(high,avc,au)`.
- Produces: CPU fallback: `spout2src ! d3d11download ! videoconvert ! videoscale ! videorate ! x264enc ...`.
- Produces: `apply_encoder_properties` for Windows specs (bitrate kbps, gop-size/key-int-max, b-frames=0).

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn windows_amd_video_chain_records_1080p60() {
    vrc_gstpipe::init().unwrap();
    // Requires a real AMD GPU + spout2-test-sender; ignored in CI.
}
```

Use `#[ignore]` for hardware; add a CI-safe test with `videotestsrc ! d3d11upload ! d3d11convert ! mfh264enc` only if the runner supports Media Foundation encoding. If not, keep the software x264 test from Plan 1 for CI.

- [ ] **Step 2: Implement**

- Insert `d3d11convert` after `spout2src`; output caps `video/x-raw(memory:D3D11Memory),format=NV12,width=W,height=H,framerate=FPS,colorimetry=bt709,range=limited|full`.
- Encoder selection: `ResolvedEncoder` from `resolve_encoder`; for AMD choose `amfh264enc`; manual mode no fallback.
- Set `amfh264enc`:
  - `bitrate = plan.bitrate_kbps`
  - `gop-size = fps * 2`
  - `b-frames = 0`
  - `rate-control = 2` (vbr)
  - `usage = 0` (transcoding) or `2` (low-latency); choose `2` for live capture.
- Set `nvd3d11h264enc`: bitrate, `gop-size`, `bframes=0`, `rc-mode` if available.
- Set `qsvh264enc`: bitrate, `gop-size`, `b-frames=0`, `rate-control=2`.
- Set `mfh264enc`: bitrate, `gop-size`, `bframes=0`, `rc-mode=2` (uvbr).
- CPU fallback: `d3d11download ! videoconvert ! videoscale ! videorate ! x264enc`.
- Color VUI: hardware encoders should derive from caps; verify ffprobe; if not, set encoder color properties where available. Document any gap.

- [ ] **Step 3: Run**

Run: `cargo test -p vrc-gstpipe --test windows_video -- --ignored` on the AMD acceptance machine.
Expected: ffprobe High, 1920x1080, 60/1, bt709, tv; `amfh264enc` selected.

- [ ] **Step 4: Commit**

```bash
git add crates/gstpipe/src/video.rs crates/gstpipe/tests/windows_video.rs
git commit -m "feat: add Windows D3D11 video pipeline and AMF encoder"
```

---

### Task W7: WASAPI process loopback for VRChat audio

**Files:**
- Create: `crates/platform-windows/src/audio.rs`
- Modify: `crates/platform-windows/src/lib.rs`
- Test: `crates/platform-windows/src/audio.rs`

**Interfaces:**
- Produces: `VrchatProcess { pid: u32, name: String }`, `find_vrchat_processes() -> Vec<VrchatProcess>`.
- Produces: `has_active_render_stream(pid: u32) -> Result<bool, StartError>` using WASAPI session enumeration.
- Produces: `WindowsVrchatAudio` implementing `AudioInput`.
- Produces: `build_wasapi2_process_source(pid: u32) -> gst::Element`:
  `wasapi2src loopback=true loopback-mode=include-process-tree loopback-target-pid=<pid> low-latency=false`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn builds_process_loopback_element_with_pid() {
    let el = build_wasapi2_process_source(1234).unwrap();
    assert_eq!(el.factory().unwrap().name(), "wasapi2src");
    assert_eq!(el.property::<u32>("loopback-target-pid"), 1234);
    assert!(el.property::<bool>("loopback"));
}

#[test]
fn process_loopback_mode_property_exists() {
    let el = build_wasapi2_process_source(1234).unwrap();
    assert!(el.has_property("loopback-mode"));
}
```

The exact enum nick (`include-process-tree` = 1) is set in the builder; the manual acceptance test verifies that VRChat audio is captured without other apps.

- [ ] **Step 2: Implement**

- `find_vrchat_processes`: `sysinfo::System::processes()` filter `name` equals `VRChat.exe` (case-insensitive).
- `has_active_render_stream`: use WASAPI `IMMDeviceEnumerator` default render endpoint, `IAudioSessionManager2`, enumerate sessions, match `GetProcessId` to `pid` and state `Active`. Return false if none.
- `probe`: if no process -> `AudioUnavailable("VRChat process")`; if process found but no active render stream -> `AudioUnavailable("VRChat audio session")`.
- `build_src`: `wasapi2src` with properties; volume from `AudioSourceConfig`.
- Use `windows` crate features for `Win32_Media_Audio` and COM; initialize COM per thread.

- [ ] **Step 3: Run tests**

Run: `cargo test -p vrc-platform-windows audio::tests`
Expected: PASS (element property test); session test is `#[ignore]` on CI.

- [ ] **Step 4: Commit**

```bash
git add crates/platform-windows/src/audio.rs crates/platform-windows/src/lib.rs
git commit -m "feat: capture VRChat audio with WASAPI process loopback"
```

---

### Task W8: Windows microphone input

**Files:**
- Modify: `crates/platform-windows/src/audio.rs`
- Test: `crates/platform-windows/src/audio.rs`

**Interfaces:**
- Produces: `list_input_devices() -> Result<Vec<AudioDevice>, PlatformError>` via GStreamer `DeviceMonitor` `Audio/Source`.
- Produces: `WindowsMicInput` implementing `AudioInput`; `build_src` creates `wasapi2src device=<id>` or default.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn auto_mic_builds_default_wasapi2src() {
    let el = build_mic_source("auto").unwrap();
    assert_eq!(el.factory().unwrap().name(), "wasapi2src");
}

#[test]
fn named_mic_sets_device_property() {
    let el = build_mic_source("\\device\\...").unwrap();
    assert_eq!(el.property::<String>("device"), "\\device\\...");
}
```

- [ ] **Step 2: Implement**

- `build_mic_source`: `wasapi2src` with `device` only if not `"auto"`.
- `probe`: enumerate devices; if auto, verify at least one default input; if named, check present; else `AudioUnavailable`.
- `AudioSourceSpec` with `name: "mic"`, volume, enabled, `handle: None`.

- [ ] **Step 3: Run**

Run: `cargo test -p vrc-platform-windows audio::tests`
Expected: PASS; device enumeration may be skipped on headless CI.

- [ ] **Step 4: Commit**

```bash
git add crates/platform-windows/src/audio.rs
git commit -m "feat: add Windows microphone input"
```

---

### Task W9: Win32 tray, menu, and balloon notifications

**Files:**
- Create: `crates/platform-windows/src/tray.rs`
- Create: `crates/platform-windows/src/notify.rs`
- Modify: `crates/platform-windows/src/lib.rs`
- Test: `crates/platform-windows/src/tray.rs`

**Interfaces:**
- Produces: `WindowsTray::new(model: Arc<Mutex<TrayModel>>, tx: Sender<TrayCommand>) -> Result<WindowsTray, PlatformError>`.
- Produces: `WindowsTray` runs a dedicated thread with a Win32 message loop; `Shell_NotifyIconW` with `NIM_ADD`/`NIM_MODIFY`/`NIM_DELETE`.
- Produces: menu items: 録画開始 / 録画停止 / 設定を開く / 保存先フォルダを開く / アップデートを確認 / 終了.
- Produces: balloon notification via `NIF_INFO`; `WindowsNotifier` implements `Notifier`.
- Produces: `TrayCommand` same as Linux.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn tray_model_enables_correct_items() {
    let idle = TrayModel::idle("Idle");
    assert!(idle.can_start && !idle.can_stop);
    let rec = TrayModel::recording("Recording", "00:00:10");
    assert!(!rec.can_start && rec.can_stop);
}
```

- [ ] **Step 2: Implement**

- Create a hidden window class with `RegisterClassW` / `CreateWindowExW`; message loop `GetMessageW`.
- Use `NOTIFYICONDATAW` with `uID=1`, `hWnd`, `uFlags=NIF_ICON|NIF_MESSAGE|NIF_TIP`, `uCallbackMessage=WM_APP+1`.
- Left click (`WM_LBUTTONUP`) -> `TrayCommand::OpenSettings`; right click -> `CreatePopupMenu` + `TrackPopupMenu`.
- Update icon/tooltip on model changes via `NIM_MODIFY`.
- Balloon: `NIF_INFO`, `szInfo`, `szInfoTitle`, `dwInfoFlags=NIIF_INFO|NIIF_WARNING|NIIF_ERROR`.
- `WindowsNotifier` maps `Notification` to balloon text; since the tray owns the icon, `WindowsNotifier` holds a channel to the tray thread.
- Icons: embed `.ico` resources or load PNG and convert to HICON; use `LoadImageW` from embedded resource. For Plan 2, generate simple 16/32/48 px icons.

- [ ] **Step 3: Run tests**

Run: `cargo test -p vrc-platform-windows tray::tests`
Expected: PASS (model tests). Manual: tray appears, menu works, balloon appears.

- [ ] **Step 4: Commit**

```bash
git add crates/platform-windows/src/tray.rs crates/platform-windows/src/notify.rs crates/platform-windows/src/lib.rs
git commit -m "feat: add Win32 tray and balloon notifications"
```

---

### Task W10: Windows version check, autostart, and single instance

**Files:**
- Create: `crates/platform-windows/src/os.rs`
- Create: `crates/platform-windows/src/autostart.rs`
- Create: `crates/platform-windows/src/ipc.rs`
- Modify: `crates/ipc/src/lib.rs` (Windows implementation)
- Test: `crates/platform-windows/src/autostart.rs`

**Interfaces:**
- Produces: `windows_build_number() -> Result<u32, PlatformError>` via `RtlGetVersion`.
- Produces: `ensure_windows_11() -> Result<(), StartError>` (build >= 22000).
- Produces: `WindowsAutostart { exe: PathBuf }` with `is_enabled` / `set`.
- Produces: Windows `IpcListener` / `send_message` using named pipes; same JSON protocol as Plan 1.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn windows_build_22000_is_accepted() {
    assert!(is_supported_build(22_000));
    assert!(!is_supported_build(19_045));
}

#[test]
fn autostart_command_quotes_exe_with_spaces() {
    let cmd = autostart_command(Path::new("C:\\Program Files\\VRC Stream Recorder\\app.exe"));
    assert!(cmd.starts_with('"'));
    assert!(cmd.ends_with("--autostart"));
}
```

- [ ] **Step 2: Implement**

- `RtlGetVersion` via `ntdll`; compare `dwBuildNumber >= 22000`.
- Autostart: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value `VRCStreamRecorder`; `RegSetValueExW` / `RegDeleteValueW`.
- Windows IPC: `CreateNamedPipeW` / `ConnectNamedPipe` / `ReadFile` in a listener thread; client `CreateFileW` + `WriteFile`. Name `\\.\pipe\vrc-stream-recorder-session-<session-id>` (per-session; the earlier fixed `\\.\pipe\vrc-stream-recorder` name is superseded by the W10 review fix). Set `PIPE_ACCESS_INBOUND` and message mode; one message per connection.
- App startup: call `ensure_windows_11`; if unsupported, show a MessageBox and exit 3.

- [ ] **Step 3: Run**

Run: `cargo test -p vrc-platform-windows autostart::tests`
Expected: PASS; on Windows, manual registry check.

- [ ] **Step 4: Commit**

```bash
git add crates/platform-windows/src/os.rs crates/platform-windows/src/autostart.rs crates/platform-windows/src/ipc.rs crates/ipc/src/lib.rs
git commit -m "feat: add Windows 11 check, autostart, and named-pipe IPC"
```

---

### Task W11: Windows platform bundle and app wiring

**Files:**
- Create: `crates/app/src/platform_windows.rs`
- Modify: `crates/app/src/main.rs`
- Modify: `crates/platform-windows/src/lib.rs`
- Test: `crates/app/tests/windows_platform.rs` (`#[cfg(windows)]`)

**Interfaces:**
- Produces: `platform_windows::build_platform(paths, config) -> ControllerDeps` using `WindowsVideoInput`, `WindowsVrchatAudio`, `WindowsMicInput`, `WindowsNotifier`, `SystemClock`, `RealDiskSpace`, `WindowsTray`.
- Produces: Windows `--check` report including `spout2src`, `wasapi2src`, `amfh264enc`, `d3d11convert`, adapter LUID, sender presence, VRChat process/session.
- Produces: `--test-source` uses `TestVideoInput`/`TestAudioInput`.

- [ ] **Step 1: Write the failing check test**

```rust
#[test]
fn check_reports_windows_elements() {
    let report = vrc_gstpipe::check(vrc_core::encoder::Platform::Windows);
    assert!(report.gstreamer_version.starts_with("1."));
    assert!(!report.missing_required.contains(&"wasapi2src".to_string()));
    assert!(!report.missing_required.contains(&"d3d11convert".to_string()));
}
```

- [ ] **Step 2: Implement**

- Gate `platform_linux` / `platform_windows` with `#[cfg(target_os)]` in `main.rs`.
- `WindowsPlatform` holds `paths`, `config`, `tray`, `notifier`; implement traits.
- The app shell is shared with Plan 1; only the deps differ.
- Ensure `GST_PLUGIN_PATH` includes the app's `gst/plugins` directory and `GST_PLUGIN_SYSTEM_PATH` points to the bundled `gst/plugins` (set before `gst::init` in `main`).
- `--check` prints adapter LUID, sender info, process/session status; exit 1 if required elements missing.

- [ ] **Step 3: Run**

Run on Windows: `cargo test -p vrc-app --test windows_platform`; `cargo run -p vrc-app -- --check`.
Expected: PASS; report lists `spout2src`, `wasapi2src`, `amfh264enc`/`d3d11convert`.

- [ ] **Step 4: Commit**

```bash
git add crates/app/src/platform_windows.rs crates/app/src/main.rs crates/platform-windows/src/lib.rs crates/app/tests/windows_platform.rs
git commit -m "feat: wire Windows platform into the app"
```

---

### Task W12: Windows acceptance package and checklist

**Files:**
- Create: `docs/setup/windows.md`
- Modify: `docs/acceptance.md`
- Create: `scripts/acceptance-windows.ps1`

**Interfaces:**
- Produces: a `cargo build --release` Windows binary + `gstspout2.dll` + `spout2-test-sender.exe` staging directory.
- Produces: `docs/acceptance.md` Windows section with AMD GPU checks.
- Produces: PowerShell script that runs `--check`, starts the test sender, starts a 30-second test recording, and ffprobes the output.

- [ ] **Step 1: Write the acceptance script**

`scripts/acceptance-windows.ps1`:
- Set `GST_PLUGIN_PATH` to the build output `gst/plugins`.
- Run `vrc-stream-recorder.exe --check`.
- Start `spout2-test-sender.exe --sender VRCSender1 --width 1920 --height 1080 --fps 60 --seconds 35`.
- Start the app with `--test-source`? For Spout, use the real sender; trigger recording via OSC or tray; sleep 30; stop.
- Run `ffprobe` on the newest `VRChat_*.mp4`; assert H.264 High, 1920x1080, 60/1, AAC 48k stereo.
- Print PASS/FAIL.

- [ ] **Step 2: Write the Windows setup doc**

Include:
- Windows 11 requirement.
- VRChat Stream Camera / Spout2 `VRCSender1` setup.
- OSC enable and ports (app receives 9001, sends 9000).
- GPU adapter alignment (Windows Graphics Settings).
- GStreamer bundled; no separate install.
- Troubleshooting: SmartScreen (unsigned), no sender, adapter mismatch, WASAPI session missing.

- [ ] **Step 3: Run on the AMD acceptance machine**

Run: `powershell -ExecutionPolicy Bypass -File scripts/acceptance-windows.ps1`
Expected: PASS; ffprobe output matches; tray/OSC manual checks pass.

- [ ] **Step 4: Commit**

```bash
git add docs/setup/windows.md docs/acceptance.md scripts/acceptance-windows.ps1
git commit -m "docs: add Windows acceptance checklist and script"
```

---

## Plan Self-Review

**Spec coverage:** Spout2 receive, D3D11 zero-copy/GPU copy, adapter/HDR/resolution checks, Windows encoders, WASAPI process loopback, mic, Win32 tray/balloon, Windows 11 gate, autostart, named-pipe IPC, app wiring, and acceptance docs.

**Step scan:** Each task has a testable deliverable and a commit. Hardware-only tests are marked `#[ignore]` and tied to the AMD acceptance machine.

**Type consistency:** `SpoutSenderInfo`, `WindowsVideoInput`, `WindowsVrchatAudio`, `WindowsMicInput`, `WindowsTray`, `WindowsNotifier` implement the Plan 1 traits. `AudioSourceConfig`, `AudioSourceSpec`, `StartError`, `TrayModel`, `TrayCommand` are reused.

**Review focus:** Adapter mismatch, HDR rejection, sender disappearance, no render session, PID change, and Windows version/tray state each have a task or manual check.

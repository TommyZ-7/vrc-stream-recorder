# VRC Stream Recorder — 基盤 + Linux 実装計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Linux x86_64 で、PipeWire 映像・マイク・VRChat 音声を fMP4 に録画し、トレイ常駐・設定画面・OSC・自動停止・解像度分割を備えた実用版を作る。

**Architecture:** Rust workspace。`core` は GStreamer に依存しない設定・状態・命名・ビットレート計算。`gstpipe` が GStreamer パイプラインと録画エンジン。`platform-linux` が PipeWire / ksni / 通知 / 自動起動。`app` が controller とプロセス配線。`ui` が egui 設定画面。

**Tech Stack:** Rust 1.99 / GStreamer 1.24 API（実行時 1.24+）/ gstreamer-rs 0.25 / PipeWire / eframe 0.38 / ksni 0.3 / rosc 0.11 / TOML。

**Spec:** `docs/superpowers/specs/2026-12-08-vrc-stream-recorder-design.md`

## Global Constraints

- Linux x86_64 が対象。Windows は別計画。macOS / ARM は対象外。
- GStreamer は 1.24 API でビルドし、1.24 以降のランタイムで動く。`vulkanh264enc` は実行時に存在する場合だけ候補にする。
- 映像は H.264 High、GOP / 最大キーフレーム間隔 2 秒、CFR、30/60 fps（既定 60）。
- 出力解像度上限は 720/1080/1440/2160（既定 2160）。アスペクト比を維持し、偶数に丸める。
- 出力は BT.709 SDR。色レンジは limited / full（既定 limited）。HDR 入力は開始失敗。
- 自動ビットレート: 720p 30=4 Mbps / 60=6、1080p 30=6 / 60=10、1440p 30=12 / 60=20、2160p 30=22 / 60=40。手動は Mbps。
- 音声は 48 kHz / stereo / AAC-LC 192 kbps。既定は VRChat 音声・マイクの両方が有効。トラック構成は 1 系列ミックスが既定。
- 音声の既定音量は 0 dB。ピークリミッターは `audiodynamic`（hard-knee, ratio 20, threshold 0.891）。
- fMP4 は `mp4mux fragment-duration=5000 streamable=true`。異常終了時は最後の完全なフラグメントまで保証。
- ファイル名既定は `VRChat_%Y%m%d_%H%M%S.mp4`。同名は `_001`, `_002`。
- 保存先既定は `$XDG_VIDEOS_DIR/VRChat`、未設定なら `~/Videos/VRChat`。
- 映像が 5 秒間来なければ自動停止。空き容量が閾値（既定 5 GB、整数 GB）以下なら自動停止。自動再開しない。
- OSC はアプリが 9001 で受信し、9000 へ送信する。パラメータ名は `VRCStreamCam_Record` / `VRCStreamCam_Mic` / `VRCStreamCam_VRChatAudio`。
- ログファイルは作らない。診断はメモリ上のリングバッファのみ。プレビュー・配信は行わない。
- ライセンスは GPL-3.0-or-later。全ソースファイルの先頭に `// SPDX-License-Identifier: GPL-3.0-or-later` を置く。
- UI / トレイ / 通知 / チャットボックスは日本語・英語切替。既定は OS ロケール。
- コメント・テスト名は英語、ユーザー向け文字列は locale ファイルに置く。

## Review Focus

- 入力が 4.9 秒止まって復帰する場合は継続し、5.1 秒で停止する。境界の判定をテストする。
- 解像度が録画中に 2 回続けて変わる場合、両方のファイルが再生でき、OSC は true のまま、チャットボックスは出ない。
- 書き込み中に空き容量が閾値を割る、または出力先が書けなくなる場合、確定して通知し、空ファイルを残さない。
- OSC の起動時 true、同一値の連続、ポート競合で、録画が意図せず開始・二重開始しない。
- 有効な音声ソースが開始時にない場合は失敗し、無効なソースの 2/3 系列トラックは無音で保持する。

---

### Task 0: Workspace scaffold

**Files:**
- Create: `Cargo.toml`
- Create: `rust-toolchain.toml`
- Create: `.gitignore`
- Create: `LICENSE`
- Create: `README.md`
- Create: `crates/core/Cargo.toml`
- Create: `crates/core/src/lib.rs`
- Create: `.github/workflows/ci.yml`

**Interfaces:**
- Produces: workspace package `vrc-core`, workspace version `0.1.0`, edition 2024.
- Produces: CI command contract `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.

- [ ] **Step 1: Initialize the repository and license**

```bash
cd /home/tommyz7/work/vrc-stream-recorder
git init
git config user.name "VRC Stream Recorder" 2>/dev/null || true
git config user.email "dev@vrc-stream-recorder.local" 2>/dev/null || true
curl -fsSL https://www.gnu.org/licenses/gpl-3.0.txt -o LICENSE
```

- [ ] **Step 2: Write the workspace manifest**

`Cargo.toml`:

```toml
[workspace]
resolver = "2"
members = ["crates/*"]

[workspace.package]
version = "0.1.0"
edition = "2024"
rust-version = "1.85"
license = "GPL-3.0-or-later"
repository = "https://github.com/TommyZ-7/vrc-stream-recorder"

[workspace.dependencies]
gstreamer = { version = "0.25", features = ["v1_24"] }
gstreamer-base = "0.25"
gstreamer-app = "0.25"
gstreamer-audio = "0.25"
gstreamer-video = "0.25"
gstreamer-pbutils = "0.25"
glib = "0.21"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
toml = "0.9"
thiserror = "2"
anyhow = "1"
chrono = { version = "0.4", features = ["serde"] }
log = "0.4"
crossbeam-channel = "0.5"
tempfile = "3"
directories = "6"
sys-locale = "0.3"
```

- [ ] **Step 3: Write the toolchain, ignore, README, and core crate**

`rust-toolchain.toml`:

```toml
[toolchain]
channel = "stable"
components = ["rustfmt", "clippy"]
```

`.gitignore`:

```
/target
/dist
*.mp4
.env
.DS_Store
```

`README.md`:

```markdown
# VRC Stream Recorder

VRChat の Stream Camera (Spout2) と音声を H.264 / AAC の fragmented MP4 で録画するタスクトレイ常駐アプリ。

- 対応: Windows 11 x86_64 / Linux x86_64
- 設計: `docs/superpowers/specs/2026-12-08-vrc-stream-recorder-design.md`
- ライセンス: GPL-3.0-or-later
```

`crates/core/Cargo.toml`:

```toml
[package]
name = "vrc-core"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true
repository.workspace = true

[dependencies]
serde.workspace = true
toml.workspace = true
thiserror.workspace = true
chrono.workspace = true
log.workspace = true

[dev-dependencies]
tempfile.workspace = true
```

`crates/core/src/lib.rs`:

```rust
// SPDX-License-Identifier: GPL-3.0-or-later

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
```

- [ ] **Step 4: Write the Linux CI workflow**

`.github/workflows/ci.yml`:

```yaml
name: ci

on:
  push:
  pull_request:

jobs:
  linux:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
        with:
          components: rustfmt, clippy
      - run: |
          sudo apt-get update
          sudo apt-get install -y \
            libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
            gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
            gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly \
            gstreamer1.0-libav libpipewire-0.3-dev libdbus-1-dev \
            ffmpeg
      - run: cargo fmt --check
      - run: cargo clippy --workspace --all-targets -- -D warnings
      - run: cargo test --workspace
```

- [ ] **Step 5: Verify and commit**

Run: `cargo check --workspace && cargo fmt --check`
Expected: both succeed.

```bash
git add Cargo.toml rust-toolchain.toml .gitignore LICENSE README.md crates/core .github/workflows/ci.yml docs
git commit -m "chore: scaffold Rust workspace and CI"
```

---

### Task 1: Config model, validation, and atomic persistence

**Files:**
- Create: `crates/core/src/config.rs`
- Modify: `crates/core/src/lib.rs`
- Test: `crates/core/src/config.rs` (`#[cfg(test)]` module)

**Interfaces:**
- Produces: `Config`, `OutputConfig`, `AudioConfig`, `OscConfig`, `SystemConfig`, `Fps`, `ResolutionCap`, `ColorRange`, `BitrateMode`, `EncoderId`, `TrackLayout`, `Language`, `ConfigError`, `ConfigFieldError`.
- Produces: `Config::default()`, `Config::load(&Path) -> Result<Config, ConfigError>`, `Config::load_or_default(&Path) -> (Config, Option<ConfigError>)`, `Config::save_atomic(&self, &Path) -> Result<(), ConfigError>`, `Config::validate(&self) -> Result<(), Vec<ConfigFieldError>>`.
- Produces: `Config::to_toml(&self) -> Result<String, ConfigError>` for tests and diagnostics.

- [ ] **Step 1: Write the failing tests**

Add to `crates/core/src/config.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn defaults_match_spec() {
        let c = Config::default();
        assert_eq!(c.schema_version, 1);
        assert_eq!(c.output.fps, Fps::Fps60);
        assert_eq!(c.output.resolution_cap, ResolutionCap::P2160);
        assert_eq!(c.output.color_range, ColorRange::Limited);
        assert_eq!(c.output.bitrate_mode, BitrateMode::Auto);
        assert_eq!(c.output.encoder, EncoderId::Auto);
        assert!(c.audio.vrchat_enabled);
        assert!(c.audio.mic_enabled);
        assert_eq!(c.audio.track_layout, TrackLayout::One);
        assert_eq!(c.audio.vrchat_volume_db, 0.0);
        assert_eq!(c.osc.vrchat_input_port, 9000);
        assert_eq!(c.osc.listen_port, 9001);
        assert!(c.osc.enabled);
        assert_eq!(c.system.disk_threshold_gb, 5);
        assert!(!c.system.autostart);
        assert!(c.system.auto_update);
        assert_eq!(c.system.language, Language::Auto);
    }

    #[test]
    fn toml_roundtrip_preserves_values() {
        let mut c = Config::default();
        c.output.fps = Fps::Fps30;
        c.output.resolution_cap = ResolutionCap::P1080;
        c.audio.track_layout = TrackLayout::Three;
        c.osc.record_param = "MyRecord".into();
        let text = c.to_toml().unwrap();
        let loaded: Config = toml::from_str(&text).unwrap();
        assert_eq!(loaded, c);
    }

    #[test]
    fn invalid_values_are_rejected() {
        let mut c = Config::default();
        c.osc.listen_port = 9000;
        c.output.filename_template = "../escape.mp4".into();
        c.audio.vrchat_volume_db = 99.0;
        c.system.disk_threshold_gb = 0;
        let errors = c.validate().unwrap_err();
        assert!(errors.iter().any(|e| e.field == "osc.listen_port"));
        assert!(errors.iter().any(|e| e.field == "output.filename_template"));
        assert!(errors.iter().any(|e| e.field == "audio.vrchat_volume_db"));
        assert!(errors.iter().any(|e| e.field == "system.disk_threshold_gb"));
    }

    #[test]
    fn missing_file_returns_default() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, err) = Config::load_or_default(&dir.path().join("config.toml"));
        assert!(err.is_none());
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn save_creates_parent_and_is_reloadable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/config.toml");
        let c = Config::default();
        c.save_atomic(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), c);
        assert!(fs::read_to_string(&path).unwrap().contains("schema_version = 1"));
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-core config::tests`
Expected: FAIL with `Config` not defined.

- [ ] **Step 3: Implement the config types**

Implement in `crates/core/src/config.rs`:

```rust
pub const SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_FILENAME_TEMPLATE: &str = "VRChat_%Y%m%d_%H%M%S.mp4";

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Config {
    pub schema_version: u32,
    pub output: OutputConfig,
    pub audio: AudioConfig,
    pub osc: OscConfig,
    pub system: SystemConfig,
}
```

- `Config::default` sets every value from §11.1 of the design.
- `OutputConfig`: `dir: String` (empty = default), `filename_template: String`, `fps: Fps`, `resolution_cap: ResolutionCap`, `color_range: ColorRange`, `bitrate_mode: BitrateMode`, `bitrate_mbps: f32` (default 40.0), `encoder: EncoderId`.
- `AudioConfig`: `vrchat_enabled: bool`, `mic_enabled: bool`, `vrchat_source: String` (`"auto"`), `mic_source: String` (`"auto"`), `vrchat_volume_db: f32`, `mic_volume_db: f32`, `track_layout: TrackLayout`.
- `OscConfig`: `enabled: bool`, `vrchat_input_port: u16`, `listen_port: u16`, `record_param: String`, `mic_param: String`, `vrchat_audio_param: String`, `chatbox: bool`.
- `SystemConfig`: `disk_threshold_gb: u32`, `autostart: bool`, `auto_update: bool`, `language: Language`.
- Enums serialize as the exact strings in §11.1: `fps` values `"30"` / `"60"` via `#[serde(rename = "30")]`, resolution values `"720"` etc., color `"limited"` / `"full"`, bitrate `"auto"` / `"manual"`, encoder `"auto"` / `"x264"` / `"va"` / `"nv"` / `"vulkan"` / `"nvd3d11"` / `"amf"` / `"qsv"` / `"mf"`, track layout `"1"` / `"2"` / `"3"`, language `"auto"` / `"ja"` / `"en"`.
- `Fps::as_u32`, `Fps::gst_fraction -> (i32, i32)`, `ResolutionCap::bounds -> (u32, u32)`, `ResolutionCap::height -> u32`, `ColorRange::as_gst_str -> &'static str`.
- `EncoderId::factory() -> Option<&'static str>` and `EncoderId::is_auto()`.
- `validate`: schema version must be 1; manual bitrate must be 1.0..=200.0; both volume fields -60.0..=12.0; threshold 1..=1000; ports 1..=65535 and different; parameter names match `[A-Za-z0-9_]+`; filename template validated by `crate::filename::validate_template`; output dir must not contain `..`.
- `load`: read string, parse TOML, call `validate`; return `ConfigError::Invalid(errors)`.
- `load_or_default`: missing file returns default with `None`; parse/validation errors return default plus `Some(error)`.
- `save_atomic`: create parent dirs; write `config.toml.tmp`; `sync_all`; rename over the destination (remove destination first if rename fails on Windows; Plan 1 is Linux, but write the portable fallback now).

`ConfigError` (thiserror):
```rust
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("config io: {0}")] Io(#[from] std::io::Error),
    #[error("config parse: {0}")] Parse(#[from] toml::de::Error),
    #[error("config serialize: {0}")] Serialize(#[from] toml::ser::Error),
    #[error("invalid config: {0:?}")] Invalid(Vec<ConfigFieldError>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigFieldError { pub field: &'static str, pub message: String }
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p vrc-core config::tests`
Expected: PASS (5 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/config.rs crates/core/src/lib.rs
git commit -m "feat: add validated config model with atomic save"
```

---

### Task 2: Diagnostics ring buffer and logger

**Files:**
- Create: `crates/diagnostics/Cargo.toml`
- Create: `crates/diagnostics/src/lib.rs`
- Modify: `crates/core/Cargo.toml` (none)
- Modify: `Cargo.toml` workspace dependencies (add `vrc-diagnostics` path dependency in app later)

**Interfaces:**
- Produces: `Diagnostics::new(capacity: usize)`, `push(level: log::Level, target: &str, message: impl Into<String>)`, `snapshot() -> String`, `len() -> usize`, `clear()`.
- Produces: `init_logging(diag: Arc<Diagnostics>, debug: bool) -> Result<(), log::SetLoggerError>`.
- Produces: `DiagEntry { at: chrono::DateTime<Local>, level: log::Level, target: String, message: String }`.

- [ ] **Step 1: Write the failing tests**

`crates/diagnostics/src/lib.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use log::Log;

    #[test]
    fn ring_buffer_drops_oldest() {
        let d = Diagnostics::new(3);
        d.push(log::Level::Info, "t", "one");
        d.push(log::Level::Warn, "t", "two");
        d.push(log::Level::Error, "t", "three");
        d.push(log::Level::Info, "t", "four");
        let text = d.snapshot();
        assert!(!text.contains("one"));
        assert!(text.contains("two"));
        assert!(text.contains("four"));
        assert_eq!(d.len(), 3);
    }

    #[test]
    fn snapshot_has_level_and_target() {
        let d = Diagnostics::new(8);
        d.push(log::Level::Warn, "gst", "dropped frame");
        let text = d.snapshot();
        assert!(text.contains("WARN"));
        assert!(text.contains("gst"));
        assert!(text.contains("dropped frame"));
    }

    #[test]
    fn logger_writes_to_buffer() {
        let d = Arc::new(Diagnostics::new(8));
        init_logging_for_test(d.clone()).unwrap();
        log::info!(target: "test", "hello {}", 42);
        assert!(d.snapshot().contains("hello 42"));
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-diagnostics`
Expected: FAIL with `Diagnostics` not defined.

- [ ] **Step 3: Implement**

- `Diagnostics` uses `std::sync::Mutex<VecDeque<DiagEntry>>`, capacity, `push` removes front when full.
- `snapshot` formats each line as `YYYY-MM-DD HH:MM:SS LEVEL target: message`.
- `DiagnosticsLogger` implements `log::Log` with `enabled` true for `Info`/`Warn`/`Error`; `log`/`flush` write to the buffer. When `debug` is true, also `eprintln!`.
- `init_logging` uses `log::set_boxed_logger(Box::new(...))` and `log::set_max_level(LevelFilter::Info)`.
- `init_logging_for_test` is `#[cfg(test)]` and uses `log::set_boxed_logger` only if not already set; tests that need isolation use `Diagnostics` directly instead of the global logger. For the logger test, run it in a test binary with a single test or use `serial_test`; add `serial_test = "3"` to dev-deps. Simpler: omit the global logger test and test `DiagnosticsLogger::log` directly by constructing it. Do that to avoid global state:

```rust
#[test]
fn logger_writes_to_buffer() {
    let d = Arc::new(Diagnostics::new(8));
    let logger = DiagnosticsLogger { diag: d.clone(), debug: false };
    logger.log(&log::Record::builder()
        .args(format_args!("hello {}", 42))
        .level(log::Level::Info)
        .target("test")
        .build());
    assert!(d.snapshot().contains("hello 42"));
}
```

- `crates/diagnostics/Cargo.toml` deps: `log`, `chrono`, `thiserror` (if needed).

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-diagnostics`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/diagnostics Cargo.toml
git commit -m "feat: add in-memory diagnostics ring buffer"
```

---

### Task 3: i18n loader with Japanese and English locales

**Files:**
- Create: `crates/core/src/i18n.rs`
- Create: `crates/core/locales/ja.toml`
- Create: `crates/core/locales/en.toml`
- Modify: `crates/core/src/lib.rs`
- Modify: `crates/core/Cargo.toml` (add `toml`, `sys-locale` already workspace)

**Interfaces:**
- Produces: `Language`, `I18n::new(Language) -> I18n`, `I18n::set_language(&mut self, Language)`, `I18n::language() -> Language`, `I18n::t(&self, key: &str) -> &str`, `I18n::tf(&self, key: &str, args: &[(&str, &str)]) -> String`.
- Produces: `Language::resolve(setting: Language, os_locale: Option<&str>) -> Language`.
- Produces: locale key contract: at minimum `app.name`, `tray.idle`, `tray.recording`, `tray.error`, `tray.start`, `tray.stop`, `tray.settings`, `tray.open_folder`, `tray.quit`, `notify.start_failed`, `notify.input_lost`, `notify.disk_low`, `notify.finalize_failed`, `notify.other_error`, `chatbox.start`, `chatbox.stop`.

- [ ] **Step 1: Write the failing tests**

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn japanese_and_english_have_same_keys() {
        let ja = I18n::new(Language::Ja);
        let en = I18n::new(Language::En);
        assert_eq!(ja.keys().collect::<Vec<_>>(), en.keys().collect::<Vec<_>>());
    }

    #[test]
    fn language_resolution_uses_os_locale_for_auto() {
        assert_eq!(Language::resolve(Language::Auto, Some("ja_JP.UTF-8")), Language::Ja);
        assert_eq!(Language::resolve(Language::Auto, Some("en_US.UTF-8")), Language::En);
        assert_eq!(Language::resolve(Language::En, Some("ja_JP.UTF-8")), Language::En);
    }

    #[test]
    fn missing_key_returns_key() {
        let i = I18n::new(Language::En);
        assert_eq!(i.t("does.not.exist"), "does.not.exist");
    }

    #[test]
    fn format_replaces_placeholders() {
        let i = I18n::new(Language::En);
        assert_eq!(i.tf("notify.disk_low", &[("gb", "3.2")]), "Free space is low (3.2 GB). Recording stopped.");
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-core i18n::tests`
Expected: FAIL.

- [ ] **Step 3: Implement**

- Locale files are TOML maps: `[tray] idle = "待機中"` etc. or flat keys. Use flat dotted keys in TOML:
```toml
"tray.idle" = "待機中"
"notify.disk_low" = "空き容量が不足しています（{gb} GB）。録画を停止しました。"
```
- `I18n` stores `HashMap<String, String>` for ja/en and current `Language`. Load via `include_str!("../locales/ja.toml")`.
- `t` returns `&str` from the current map, falling back to the key. To return `&str` for a missing key, the key is stored in a leak-free way? `t` returns `&str`; if missing, returning the input `key` works because the input lifetime is tied to the call, not `self`. Signature `fn t<'a>(&'a self, key: &'a str) -> &'a str` allows returning `key`.
- `tf` replaces `{name}` placeholders; if a placeholder has no arg, leave it.
- `keys()` returns an iterator over sorted keys for tests.
- `Language` is already in `config.rs`; re-export it from `i18n` or use `crate::config::Language`. Keep one definition in `config.rs`, and `i18n` uses it.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-core i18n::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/i18n.rs crates/core/locales crates/core/src/lib.rs
git commit -m "feat: add Japanese and English locale loading"
```

---

### Task 4: Filename rendering, validation, and collision suffix

**Files:**
- Modify: `crates/core/src/filename.rs` (created with minimal `validate_template` in Task 1)
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Produces: `DEFAULT_TEMPLATE: &str`, `validate_template(&str) -> Result<(), FilenameError>`, `render_filename(&str, chrono::DateTime<Local>) -> Result<String, FilenameError>`, `unique_path(&Path, &str) -> PathBuf`.
- Produces: `FilenameError` with `Empty`, `PathSeparator`, `ParentTraversal`, `InvalidCharacter(char)`, `ReservedName(String)`, `UnsupportedSpecifier`.

- [ ] **Step 1: Write the failing tests**

Extend the existing `#[cfg(test)] mod tests` in `filename.rs` with the tests below. Do not add a second test module and do not duplicate the Task 1 validation tests.

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn dt() -> chrono::DateTime<Local> {
        Local.with_ymd_and_hms(2026, 12, 8, 15, 30, 0).unwrap()
    }

    #[test]
    fn default_template_renders_local_timestamp() {
        assert_eq!(render_filename(DEFAULT_TEMPLATE, dt()).unwrap(), "VRChat_20261208_153000.mp4");
    }

    #[test]
    fn missing_extension_gets_mp4() {
        assert_eq!(render_filename("clip_%Y%m%d", dt()).unwrap(), "clip_20261208.mp4");
    }

    #[test]
    fn collision_appends_three_digit_suffix() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("VRChat_20261208_153000.mp4"), b"x").unwrap();
        let p = unique_path(dir.path(), "VRChat_20261208_153000.mp4");
        assert_eq!(p.file_name().unwrap(), "VRChat_20261208_153000_001.mp4");
    }

    #[test]
    fn path_separators_and_parent_refs_are_rejected() {
        assert!(validate_template("../x.mp4").is_err());
        assert!(validate_template("a/b.mp4").is_err());
        assert!(validate_template("a\\b.mp4").is_err());
    }

    #[test]
    fn windows_reserved_names_are_rejected() {
        assert!(validate_template("CON.mp4").is_err());
        assert!(validate_template("aux.txt").is_err());
    }

    #[test]
    fn invalid_strftime_specifier_is_rejected() {
        assert!(validate_template("x_%Q.mp4").is_err());
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-core filename::tests`
Expected: FAIL.

- [ ] **Step 3: Implement**

- Validate: non-empty; no `/`, `\`, NUL, `..`; reject Windows forbidden chars `< > : " | ? *`; reject reserved basenames (case-insensitive) `CON`, `PRN`, `AUX`, `NUL`, `COM1..COM9`, `LPT1..LPT9`; ensure the stem is not `.` or empty.
- Strftime validation: `chrono` supports `%Y %m %d %H %M %S %f %z %Z %%` and others. Reject `%Q`, `%E`, `%O`? Simpler: allow only a whitelist of specifiers used by the template: `%Y %y %m %d %H %M %S %f %z %Z %%`. If any other `%X` appears, return `UnsupportedSpecifier`.
- `render_filename`: validate, format with `chrono`, append `.mp4` if the result lacks an extension (case-insensitive). Do not allow the final name to be empty.
- `unique_path`: if the path doesn't exist, return it; otherwise split the extension and append `_001`.. `_999`; if all exist, continue to `_1000` up to 9999; return the first free. Do not create files.
- Make `DEFAULT_TEMPLATE` equal `DEFAULT_FILENAME_TEMPLATE` from config or re-export.
- Fix the Task 1 `split('.').next().unwrap_or(...)` unreachable fallback by using `split_once('.')`.
- Update the module documentation to say numeric config enums are integers and the remaining enums are short strings.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-core filename::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/filename.rs crates/core/src/lib.rs
git commit -m "feat: add filename templates and collision handling"
```

---

### Task 5: Bitrate table and output dimension calculation

**Files:**
- Create: `crates/core/src/bitrate.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Produces: `auto_bitrate_kbps(height: u32, fps: u32) -> u32`, `output_dimensions(src_w: u32, src_h: u32, cap: ResolutionCap) -> (u32, u32)`, `even_floor(u32) -> u32`.

- [ ] **Step 1: Write the failing tests**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ResolutionCap;

    #[test]
    fn auto_bitrate_table_matches_requirements() {
        assert_eq!(auto_bitrate_kbps(720, 30), 4_000);
        assert_eq!(auto_bitrate_kbps(720, 60), 6_000);
        assert_eq!(auto_bitrate_kbps(1080, 30), 6_000);
        assert_eq!(auto_bitrate_kbps(1080, 60), 10_000);
        assert_eq!(auto_bitrate_kbps(1440, 30), 12_000);
        assert_eq!(auto_bitrate_kbps(1440, 60), 20_000);
        assert_eq!(auto_bitrate_kbps(2160, 30), 22_000);
        assert_eq!(auto_bitrate_kbps(2160, 60), 40_000);
    }

    #[test]
    fn output_dimensions_scale_down_and_keep_aspect() {
        assert_eq!(output_dimensions(1920, 1080, ResolutionCap::P720), (1280, 720));
        assert_eq!(output_dimensions(2560, 1080, ResolutionCap::P1080), (1920, 810));
        assert_eq!(output_dimensions(3840, 2160, ResolutionCap::P2160), (3840, 2160));
        assert_eq!(output_dimensions(1280, 720, ResolutionCap::P2160), (1280, 720));
    }

    #[test]
    fn output_dimensions_are_even() {
        let (w, h) = output_dimensions(1919, 1079, ResolutionCap::P1080);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-core bitrate::tests`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `auto_bitrate_kbps`: bucket by height (`<=720`, `<=1080`, `<=1440`, else 2160) and fps (`<=30` -> 30 row, else 60 row).
- `ResolutionCap::bounds`: 720 -> (1280,720), 1080 -> (1920,1080), 1440 -> (2560,1440), 2160 -> (3840,2160).
- `output_dimensions`: scale = min(1.0, cap_w/src_w, cap_h/src_h); out_w = even_floor(src_w * scale), out_h = even_floor(src_h * scale); ensure at least 2x2; use integer math to avoid float drift:
  - if src_w <= cap_w && src_h <= cap_h -> (even_floor(src_w), even_floor(src_h))
  - else compute ratio with `u64`: `scale_num/scale_den`; choose the smaller ratio; out = src * num / den; even_floor; if 0 -> 2.
- `even_floor(n) = n & !1`; min 2.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-core bitrate::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/bitrate.rs crates/core/src/lib.rs
git commit -m "feat: add bitrate table and aspect-preserving output sizing"
```

---

### Task 6: Encoder specification table and audio math

**Files:**
- Create: `crates/core/src/encoder.rs`
- Create: `crates/core/src/audio.rs`
- Modify: `crates/core/src/lib.rs`
- Modify: `crates/core/Cargo.toml` (none)

**Interfaces:**
- Produces: `Platform { Linux, Windows }`, `BitrateUnit { Kbps, Bps }`, `EncoderSpec { id, factory, bitrate_property, bitrate_unit, keyframe_property, gop_property, hardware, zero_copy, platform }`, `ENCODERS: &[EncoderSpec]`, `candidates(platform, available: impl Fn(&str) -> bool) -> Vec<&'static EncoderSpec>`.
- Produces: `db_to_linear(f32) -> f64`, `LIMITER_THRESHOLD: f64 = 0.891`, `LIMITER_RATIO: f64 = 20.0`.

- [ ] **Step 1: Write the failing tests**

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_candidate_order_is_va_nv_vulkan_x264() {
        let ids: Vec<_> = candidates(Platform::Linux, |_| true).iter().map(|s| s.id).collect();
        assert_eq!(ids, vec![EncoderId::Va, EncoderId::Nv, EncoderId::Vulkan, EncoderId::X264]);
    }

    #[test]
    fn windows_candidate_order_is_nvd3d11_amf_qsv_mf_x264() {
        let ids: Vec<_> = candidates(Platform::Windows, |_| true).iter().map(|s| s.id).collect();
        assert_eq!(ids, vec![EncoderId::NvD3d11, EncoderId::Amf, EncoderId::Qsv, EncoderId::Mf, EncoderId::X264]);
    }

    #[test]
    fn missing_factories_are_filtered() {
        let ids: Vec<_> = candidates(Platform::Linux, |f| f == "x264enc").iter().map(|s| s.id).collect();
        assert_eq!(ids, vec![EncoderId::X264]);
    }

    #[test]
    fn encoder_specs_have_kbps_units() {
        for spec in ENCODERS {
            assert_eq!(spec.bitrate_unit, BitrateUnit::Kbps, "{}", spec.factory);
            assert!(!spec.bitrate_property.is_empty());
        }
    }

    #[test]
    fn db_conversion_matches_reference_values() {
        assert!((db_to_linear(0.0) - 1.0).abs() < 1e-12);
        assert!((db_to_linear(-6.0) - 0.501187).abs() < 1e-3);
        assert!((db_to_linear(6.0) - 1.995262).abs() < 1e-3);
        assert_eq!(LIMITER_THRESHOLD, 0.891);
        assert_eq!(LIMITER_RATIO, 20.0);
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-core encoder::tests audio::tests`
Expected: FAIL.

- [ ] **Step 3: Implement**

`ENCODERS` table:

| id | factory | keyframe | gop | platform | hardware | zero_copy |
|---|---|---|---|---|---|---:|
| `NvD3d11` | `nvd3d11h264enc` | `None` | `gop-size` | Windows | true | true |
| `Amf` | `amfh264enc` | `None` | `gop-size` | Windows | true | true |
| `Qsv` | `qsvh264enc` | `None` | `gop-size` | Windows | true | true |
| `Mf` | `mfh264enc` | `None` | `gop-size` | Windows | true | true |
| `Va` | `vah264enc` | `key-int-max` | `None` | Linux | true | true |
| `Nv` | `nvh264enc` | `None` | `gop-size` | Linux | true | false |
| `Vulkan` | `vulkanh264enc` | `idr-period` | `None` | Linux | true | true |
| `X264` | `x264enc` | `key-int-max` | `None` | both | false | false |

All bitrate properties are `bitrate`, unit `Kbps`. `openh264enc` is not used in Plan 1: the CPU fallback is x264enc. `candidates` returns specs filtered by platform and `available(factory)`, in table order. `EncoderId` is defined in `config.rs`.

Audio math:
- `db_to_linear(db) = 10f64.powf(db as f64 / 20.0)`.
- Constants as above.
- Add `limiter_properties() -> [(&'static str, f64); 3]` returning `mode=compressor`, `characteristics=hard-knee`, `ratio`, `threshold`? `mode` is a string. Better provide `pub fn configure_limiter(element: &gst::Element)` in `gstpipe`, not core. In core, just constants and `db_to_linear`.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-core encoder::tests audio::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/encoder.rs crates/core/src/audio.rs crates/core/src/lib.rs
git commit -m "feat: add encoder spec table and audio math"
```

---

### Task 7: State, error, and recording plan types

**Files:**
- Create: `crates/core/src/state.rs`
- Create: `crates/core/src/error.rs`
- Create: `crates/core/src/plan.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Produces: `State`, `StartStep`, `StopReason`, `ErrorState`, `RecordingSession`, `ResolvedPath`, `AppSnapshot`.
- Produces: `StartError`, `FinalizeError`, `StartError::message_key() -> &'static str`, `StartError::detail() -> String`.
- Produces: `RecordingPlan { output_dir, filename_template, fps, resolution_cap, color_range, bitrate_kbps, encoder, audio, started_at, output_width, output_height }`.
- Produces: `RecordingPlan::from_config(&Config, chrono::DateTime<Local>, &Path) -> RecordingPlan`, `RecordingPlan::with_source_size(self, src_w: u32, src_h: u32) -> RecordingPlan`.

- [ ] **Step 1: Write the failing tests**

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Fps, ResolutionCap};

    #[test]
    fn plan_uses_cap_bitrate_before_source_size() {
        let plan = RecordingPlan::from_config(&Config::default(), chrono::Local::now(), std::path::Path::new("/tmp"));
        assert_eq!(plan.output_width, 0);
        assert_eq!(plan.output_height, 0);
        assert_eq!(plan.bitrate_kbps, 40_000);
    }

    #[test]
    fn plan_applies_actual_source_size_and_auto_bitrate() {
        let plan = RecordingPlan::from_config(&Config::default(), chrono::Local::now(), std::path::Path::new("/tmp"))
            .with_source_size(1920, 1080);
        assert_eq!((plan.output_width, plan.output_height), (1920, 1080));
        assert_eq!(plan.bitrate_kbps, 10_000);
    }

    #[test]
    fn manual_bitrate_overrides_auto() {
        let mut cfg = Config::default();
        cfg.output.bitrate_mode = crate::config::BitrateMode::Manual;
        cfg.output.bitrate_mbps = 25.0;
        let plan = RecordingPlan::from_config(&cfg, chrono::Local::now(), std::path::Path::new("/tmp"))
            .with_source_size(1280, 720);
        assert_eq!(plan.bitrate_kbps, 25_000);
    }

    #[test]
    fn start_error_has_message_key_and_detail() {
        let e = StartError::VideoUnavailable("VRCSender1".into());
        assert_eq!(e.message_key(), "error.video_unavailable");
        assert!(e.detail().contains("VRCSender1"));
    }

    #[test]
    fn non_recording_states_report_false() {
        assert!(!State::Idle.is_recording());
        assert!(!State::Starting(StartStep::CheckVideo).is_recording());
        assert!(!State::Stopping(StopReason::User).is_recording());
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-core plan::tests state::tests error::tests`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `State` and related enums as in the design §9.1.
- `StartStep` display keys: `start.check_video`, etc.
- `StopReason` values: `User`, `Osc`, `AppExit`, `InputLost`, `DiskLow`, `ResolutionSplit`, `AudioLost`, `PipelineError`, `FinalizeError`.
- `ErrorState { kind: ErrorKind, message_key: &'static str, detail: String }`; `ErrorKind` enum (`Start`, `Runtime`, `Finalize`, `Update`).
- `RecordingSession { path: PathBuf, started_at: DateTime<Local>, plan: RecordingPlan, resolved: ResolvedPath, split_index: u32 }`.
- `ResolvedPath { video: String, convert: String, encoder: String, zero_copy: bool, cpu_fallback: bool }`.
- `AppSnapshot { state, last_error, resolved, language, pending_update: Option<String> }`; implement `Default`.
- `StartError` variants:
```rust
pub enum StartError {
    VideoUnavailable(String),
    VideoHdrUnsupported,
    VideoResolutionUnsupported { width: u32, height: u32 },
    AudioUnavailable(String),
    DiskSpaceLow { available_gb: f64, required_gb: u32 },
    OutputDirUnavailable(String),
    EncoderUnavailable(String),
    EncoderInitFailed(String),
    PipelineError(String),
    Timeout(&'static str),
    GstInitFailed(String),
    Other(String),
}
```
`message_key` maps to locale keys (`error.video_unavailable`, etc.); `detail` returns the inner string/values.
- `FinalizeError` variants `EosTimeout`, `FileEmpty`, `Io(String)`, `PipelineError(String)`.
- `RecordingPlan::from_config`: resolve output dir (empty -> passed default), validate/choose filename (not yet render; the engine renders at start), fps, cap, color, bitrate (auto uses cap height and fps; manual = mbps*1000), encoder, audio snapshot, started_at, output 0x0. `with_source_size` computes output dims and auto bitrate based on output height/fps; manual unchanged.
- `AudioPlan` struct: enabled flags, sources, volumes, layout.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-core plan::tests state::tests error::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/state.rs crates/core/src/error.rs crates/core/src/plan.rs crates/core/src/lib.rs
git commit -m "feat: add recording state, errors, and plan types"
```

---

### Task 8: Single-instance IPC over Unix sockets

**Files:**
- Create: `crates/ipc/Cargo.toml`
- Create: `crates/ipc/src/lib.rs`
- Create: `crates/ipc/src/unix.rs`
- Test: `crates/ipc/src/unix.rs`

**Interfaces:**
- Produces: `IpcMessage { ShowSettings }` with `serde` JSON encoding.
- Produces: `IpcListener::bind(path: &Path) -> Result<IpcListener, IpcError>`, `IpcListener::try_recv(&self) -> Result<Option<IpcMessage>, IpcError>`, `IpcListener::path() -> &Path`.
- Produces: `send_message(path: &Path, msg: IpcMessage) -> Result<bool, IpcError>` (`Ok(true)` if delivered, `Ok(false)` if no listener).
- Produces: `default_socket_path(runtime_dir: &Path) -> PathBuf`.

- [ ] **Step 1: Write the failing tests**

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listener_receives_show_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sock");
        let listener = IpcListener::bind(&path).unwrap();
        assert!(send_message(&path, IpcMessage::ShowSettings).unwrap());
        let msg = listener.recv_blocking(std::time::Duration::from_secs(1)).unwrap();
        assert_eq!(msg, Some(IpcMessage::ShowSettings));
    }

    #[test]
    fn send_without_listener_returns_false() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.sock");
        assert!(!send_message(&path, IpcMessage::ShowSettings).unwrap());
    }

    #[test]
    fn stale_socket_file_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stale.sock");
        std::fs::write(&path, b"stale").unwrap();
        let listener = IpcListener::bind(&path).unwrap();
        assert!(send_message(&path, IpcMessage::ShowSettings).unwrap());
        assert_eq!(listener.recv_blocking(std::time::Duration::from_secs(1)).unwrap(), Some(IpcMessage::ShowSettings));
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-ipc`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `unix.rs` uses `std::os::unix::net::{UnixListener, UnixStream}`.
- `IpcListener` holds `UnixListener`, path, and sets nonblocking; `try_recv` accepts and reads one JSON line, parses, returns. `recv_blocking` polls with a deadline.
- `send_message`: connect with `UnixStream::connect`; if `NotFound`/`ConnectionRefused`, return `Ok(false)`; write JSON + newline; flush.
- `bind`: if the path exists, try `send_message`; if it succeeds, return `IpcError::AlreadyRunning`; if not, remove the file and bind. On bind, set permissions 0600.
- JSON: `serde_json::to_vec` / `from_slice`; accept a line without trailing newline.
- Add `cfg(windows)` in `lib.rs` returning `IpcError::Unsupported` for Plan 1; Plan 2 replaces it. Ensure the crate compiles on Windows CI in Plan 2.
- `IpcError` thiserror variants.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-ipc`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/ipc Cargo.toml
git commit -m "feat: add single-instance IPC over Unix sockets"
```

---

### Task 9: Linux paths, output folder, and autostart

**Files:**
- Create: `crates/platform/Cargo.toml`
- Create: `crates/platform/src/lib.rs`
- Create: `crates/platform-linux/Cargo.toml`
- Create: `crates/platform-linux/src/lib.rs`
- Create: `crates/platform-linux/src/paths.rs`
- Create: `crates/platform-linux/src/autostart.rs`
- Test: in each module

**Interfaces:**
- Produces in `vrc-platform`: `AppPaths` trait:
```rust
pub trait AppPaths: Send + Sync {
    fn config_dir(&self) -> PathBuf;
    fn cache_dir(&self) -> PathBuf;
    fn runtime_dir(&self) -> PathBuf;
    fn default_videos_dir(&self) -> PathBuf;
    fn open_folder(&self, path: &Path) -> Result<(), PlatformError>;
}
```
- Produces in `vrc-platform-linux`: `LinuxPaths` implementing `AppPaths`, `LinuxPaths::from_env()`, `LinuxPaths::for_test(root: &Path)`, `LinuxPaths::config_file()`, `LinuxPaths::autostart_file()`.
- `crates/platform-linux/src/lib.rs` starts with `#![cfg(target_os = "linux")]`; Linux-only dependencies (`ksni`, `notify-rust`, `pipewire`, `pulsesrc` via GStreamer) go under `[target.'cfg(target_os = "linux")'.dependencies]` so the crate does not pull them on Windows CI.
- Produces: `LinuxAutostart { paths: LinuxPaths, exe: PathBuf }`, `is_enabled() -> bool`, `set(bool) -> Result<(), PlatformError>`.
- Produces: `PlatformError` in `vrc-platform` with `Io`, `Command`, `Unsupported`.

- [ ] **Step 1: Write the failing tests**

`paths.rs`:

```rust
#[test]
fn default_videos_dir_is_videos_vrchat() {
    let dir = tempfile::tempdir().unwrap();
    let p = LinuxPaths::for_test(dir.path());
    assert_eq!(p.default_videos_dir(), dir.path().join("Videos/VRChat"));
}

#[test]
fn config_and_cache_dirs_are_under_test_root() {
    let dir = tempfile::tempdir().unwrap();
    let p = LinuxPaths::for_test(dir.path());
    assert_eq!(p.config_file(), dir.path().join(".config/vrc-stream-recorder/config.toml"));
    assert_eq!(p.cache_dir(), dir.path().join(".cache/vrc-stream-recorder"));
}
```

`autostart.rs`:

```rust
#[test]
fn enable_writes_exec_line_and_disable_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let paths = LinuxPaths::for_test(dir.path());
    let auto = LinuxAutostart { paths, exe: PathBuf::from("/opt/vrc-stream-recorder") };
    assert!(!auto.is_enabled());
    auto.set(true).unwrap();
    let text = std::fs::read_to_string(auto.desktop_path()).unwrap();
    assert!(text.contains("Exec=/opt/vrc-stream-recorder --autostart"));
    assert!(text.contains("X-GNOME-Autostart-enabled=true"));
    assert!(auto.is_enabled());
    auto.set(false).unwrap();
    assert!(!auto.is_enabled());
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-platform-linux`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `LinuxPaths::from_env`: use `directories::BaseDirs` / `ProjectDirs` or read env vars:
  - `home = $HOME`
  - `config = $XDG_CONFIG_HOME` or `$HOME/.config`
  - `cache = $XDG_CACHE_HOME` or `$HOME/.cache`
  - `videos = $XDG_VIDEOS_DIR` or `$HOME/Videos`
  - `runtime = $XDG_RUNTIME_DIR` or `/tmp`
  - config dir: `config/vrc-stream-recorder`
  - app config file: `config/vrc-stream-recorder/config.toml`
  - default videos: `videos/VRChat`
- `open_folder`: spawn `xdg-open <path>`; return `PlatformError::Command` if it fails.
- Autostart content:
```ini
[Desktop Entry]
Type=Application
Name=VRC Stream Recorder
Comment=Record VRChat stream camera
Exec=/path/to/exe --autostart
Icon=io.github.tommyz7.VRCStreamRecorder
Terminal=false
X-GNOME-Autostart-enabled=true
```
- Create parent dirs; set file mode 0644. Idempotent. Disable removes the file if it exists.
- Quote the executable path if it contains spaces using double quotes and escape `"` / `\` per desktop entry rules. Test with a path containing a space.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-platform-linux`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/platform crates/platform-linux Cargo.toml
git commit -m "feat: add Linux paths and XDG autostart"
```

---

### Task 10: Linux PipeWire video discovery and test video source

**Files:**
- Create: `crates/platform/src/video.rs`
- Create: `crates/platform-linux/src/video.rs`
- Create: `crates/platform-linux/tests/fixtures/pw_dump_video.json`
- Modify: `crates/platform-linux/src/lib.rs`
- Modify: `crates/platform/src/lib.rs`

**Interfaces:**
- Produces in `vrc-platform`:
```rust
pub struct VideoNode { pub id: u32, pub name: String, pub description: String }
pub struct VideoInputInfo { pub width: u32, pub height: u32, pub format: String, pub node_id: Option<u32>, pub zero_copy: bool }
pub trait VideoInput: Send + Sync {
    fn probe(&self) -> Result<VideoInputInfo, StartError>;
    fn build_src(&self, info: &VideoInputInfo) -> Result<gst::Element, StartError>;
}
pub trait CommandRunner { fn run(&self, program: &str, args: &[&str]) -> Result<String, PlatformError>; }
```
- Produces in `vrc-platform-linux`: `PipeWireVideoInput<R: CommandRunner> { last_frame: Arc<Mutex<Option<Instant>>> }` with `discover_nodes() -> Result<Vec<VideoNode>, StartError>`, `select_vrc_node(&[VideoNode]) -> Option<&VideoNode>`, `build_src`, and `last_new_frame()`.
- Produces: `TestVideoInput` (feature `test-source`) building `videotestsrc is-live=true pattern=smpte`.

- [ ] **Step 1: Write the failing tests**

`video.rs`:

```rust
#[test]
fn discovery_finds_vrc_sender_from_pw_dump() {
    let json = include_str!("../tests/fixtures/pw_dump_video.json");
    let nodes = parse_video_nodes(json).unwrap();
    assert!(nodes.iter().any(|n| n.name.contains("VRCSender1")));
}

#[test]
fn selection_prefers_vrc_sender_name() {
    let nodes = vec![
        VideoNode { id: 1, name: "other".into(), description: "Other".into() },
        VideoNode { id: 2, name: "spout2pw-VRCSender1".into(), description: "Spout2PW VRCSender1".into() },
    ];
    assert_eq!(select_vrc_node(&nodes).unwrap().id, 2);
}

#[test]
fn missing_vrc_sender_is_an_error() {
    let nodes = vec![VideoNode { id: 1, name: "camera".into(), description: "Camera".into() }];
    assert!(select_vrc_node(&nodes).is_none());
}
```

`fixtures/pw_dump_video.json`: a minimal `pw-dump` array with one object:
```json
[
  {
    "id": 42,
    "type": "PipeWire:Interface:Node",
    "info": {
      "props": {
        "media.class": "Video/Source",
        "node.name": "spout2pw-VRCSender1",
        "node.description": "Spout2PW VRCSender1"
      },
      "params": {}
    }
  },
  {
    "id": 43,
    "type": "PipeWire:Interface:Node",
    "info": { "props": { "media.class": "Audio/Source", "node.name": "mic" } }
  }
]
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-platform-linux video::tests`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `parse_video_nodes(json: &str) -> Result<Vec<VideoNode>, serde_json::Error>`: deserialize `serde_json::Value`, iterate array, select `type == "PipeWire:Interface:Node"`, `info.props["media.class"] == "Video/Source"`, read `node.name` and `node.description` (fallback name), id.
- `PipeWireVideoInput::discover_nodes`: run `pw-dump` via `CommandRunner` and parse.
- `select_vrc_node`: case-insensitive match on `node.name`/`description` containing `VRCSender1` or `Spout2PW`; prefer `VRCSender1`.
- `probe`: discover, select; if missing -> `StartError::VideoUnavailable("VRCSender1")`. To get width/height/format, run a short probe pipeline:
```rust
let src = gst::ElementFactory::make("pipewiresrc")
    .property("target-object", node.id as i64)
    .property("do-timestamp", true)
    .build()?;
let sink = gst::ElementFactory::make("fakesink").property("sync", false).build()?;
let pipeline = gst::Pipeline::new();
pipeline.add_many([&src, &sink])?;
gst::Element::link_many([&src, &sink])?;
pipeline.set_state(gst::State::Paused)?;
// wait for ASYNC_DONE or ERROR up to 5s, read src.current_caps()
```
Return width/height/format from `gst::VideoInfo::from_caps`. If the probe fails, return `StartError::VideoUnavailable`. If caps colorimetry uses BT.2020 primaries or PQ/HLG transfer, return `StartError::VideoHdrUnsupported` (SDR only). Set `zero_copy` to whether caps have `memory:DMABuf`.
- `build_src`: `pipewiresrc target-object=<id> do-timestamp=true`; set `always-copy=false`. Attach a pad probe to its src pad that stores `Instant::now()` in the input's `Arc<Mutex<Option<Instant>>>` on every buffer; `VideoInput::last_new_frame()` returns it. The probe must not block the stream.
- `TestVideoInput`: `probe` returns 1920x1080 BGRA; `build_src` returns `videotestsrc is-live=true pattern=smpte` with a caps filter `video/x-raw,format=I420,width=1920,height=1080,framerate=60/1`. Gate behind `#[cfg(feature = "test-source")]`; add the feature to `vrc-platform-linux` and propagate from app/dev-deps.
- Use `gst::ElementFactory::make(...).build()?`.
- Add `gstreamer` dependency and `signals`? gstreamer-rs 0.25 has builder API. Fine.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-platform-linux video::tests`
Expected: PASS (discovery/selection unit tests; probe is not run in unit tests).

- [ ] **Step 5: Commit**

```bash
git add crates/platform/src/video.rs crates/platform-linux/src/video.rs crates/platform-linux/tests crates/platform-linux/src/lib.rs
git commit -m "feat: discover Spout2PW PipeWire video streams"
```

---

### Task 11: GStreamer initialization and element check

**Files:**
- Create: `crates/gstpipe/Cargo.toml`
- Create: `crates/gstpipe/src/lib.rs`
- Create: `crates/gstpipe/src/check.rs`
- Test: `crates/gstpipe/src/check.rs`

**Interfaces:**
- Produces: `gstpipe::init() -> Result<(), StartError>` (calls `gst::init` and verifies core).
- Produces: `required_elements(platform: Platform) -> &'static [&'static str]` (core only; no hardware encoder).
- Produces: `optional_elements(platform: Platform) -> &'static [&'static str]` (hardware encoders and GPU converters).
- Produces: `CheckReport { gstreamer_version: String, missing_required: Vec<String>, missing_optional: Vec<String>, encoders: Vec<String>, aac: Option<String> }`, `check(platform: Platform) -> CheckReport`.
- Produces: `aac_factory() -> Option<&'static str>` (`aacenc` preferred, `fdkaacenc` fallback).

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn required_elements_are_listed_per_platform() {
    assert!(required_elements(Platform::Linux).contains(&"mp4mux"));
    assert!(required_elements(Platform::Linux).contains(&"pipewiresrc"));
    assert!(required_elements(Platform::Windows).contains(&"wasapi2src"));
}

#[test]
fn check_finds_core_elements_in_this_environment() {
    gstpipe::init().unwrap();
    let report = check(Platform::Linux);
    assert!(report.gstreamer_version.starts_with("1."));
    assert!(!report.missing_required.contains(&"mp4mux".to_string()));
    assert!(!report.missing_required.contains(&"x264enc".to_string()));
}
```

The second test requires GStreamer dev/plugins in CI and local. Local `aacenc` missing; `aac_factory()` returns `fdkaacenc` locally.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-gstpipe check::tests`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `init`: `gst::init().map_err(|e| StartError::GstInitFailed(e.to_string()))`; set `GST_DEBUG` only if `--debug` handled by app.
- `required_elements` Linux: `pipewiresrc`, `videoconvert`, `videoscale`, `videorate`, `x264enc`, `audioconvert`, `audioresample`, `audiomixer`, `volume`, `audiodynamic`, `audiotestsrc`, `h264parse`, `aacparse`, `mp4mux`, `filesink`, `appsrc`, `appsink`.
- `optional_elements` Linux: `vapostproc`, `vah264enc`, `nvh264enc`, `vulkanh264enc`.
- Windows required: `wasapi2src`, `d3d11convert`, `mfh264enc`, `x264enc`, audio/mux elements. Optional: `nvd3d11h264enc`, `amfh264enc`, `qsvh264enc`.
- `CheckReport.missing_required` / `missing_optional` = elements for which `gst::ElementFactory::find` returns None.
- `check` also lists encoder factory names available and `aac_factory()`.
- `aac_factory` tries `aacenc` then `fdkaacenc`.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-gstpipe check::tests`
Expected: PASS (on a machine with GStreamer plugins; local `x264enc`/`mp4mux` exist).

- [ ] **Step 5: Commit**

```bash
git add crates/gstpipe Cargo.toml
git commit -m "feat: initialize GStreamer and check required elements"
```

---

### Task 12: Video pipeline branch with fMP4 output

**Files:**
- Create: `crates/gstpipe/src/video.rs`
- Create: `crates/test-support/Cargo.toml`
- Create: `crates/test-support/src/lib.rs`
- Modify: `crates/gstpipe/src/lib.rs`
- Test: `crates/gstpipe/tests/video_pipeline.rs`

**Interfaces:**
- Produces: `VideoChain { bin: gst::Bin, last_frame: Arc<Mutex<Option<Instant>>> }` with a ghost `src` pad.
- Produces: `build_video_chain(src: gst::Element, plan: &RecordingPlan, encoder: &EncoderSpec, platform: Platform) -> Result<VideoChain, StartError>`.
- Produces: `PipelineHarness` in `vrc-test-support`: `element(name, props) -> gst::Element`, `ffprobe_json(&Path) -> serde_json::Value`.

- [ ] **Step 1: Write the failing test**

`crates/gstpipe/tests/video_pipeline.rs`:

```rust
use std::time::Duration;
use vrc_core::config::Config;
use vrc_core::plan::RecordingPlan;
use vrc_gstpipe::video::build_video_chain;
use vrc_test_support::{element, ffprobe_json};

#[test]
fn x264_video_chain_writes_high_profile_bt709_60fps() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.output.fps = vrc_core::config::Fps::Fps60;
    cfg.output.resolution_cap = vrc_core::config::ResolutionCap::P1080;
    let plan = RecordingPlan::from_config(&cfg, chrono::Local::now(), dir.path()).with_source_size(1280, 720);
    let encoder = vrc_core::encoder::ENCODERS.iter().find(|e| e.factory == "x264enc").unwrap();

    let src = element("videotestsrc", &[("num-buffers", 120i32.into()), ("is-live", false.into())]);
    let chain = build_video_chain(src, &plan, encoder, vrc_core::encoder::Platform::Linux).unwrap();
    let pipeline = gst::Pipeline::new();
    let sink = element("filesink", &[("location", gst::Value::from(dir.path().join("out.mp4").to_str().unwrap()))]);
    let mux = element("mp4mux", &[("fragment-duration", 5000u32.into()), ("streamable", true.into())]);
    pipeline.add(&chain.bin).unwrap();
    pipeline.add_many([&mux, &sink]).unwrap();
    gst::Element::link_many([chain.bin.upcast_ref(), &mux, &sink]).unwrap();
    pipeline.set_state(gst::State::Playing).unwrap();
    let bus = pipeline.bus().unwrap();
    let msg = bus.timed_pop_filtered(10 * gst::ClockTime::SECOND, &[gst::MessageType::Eos, gst::MessageType::Error]).unwrap();
    assert_eq!(msg.type_(), gst::MessageType::Eos);
    pipeline.set_state(gst::State::Null).unwrap();

    let json = ffprobe_json(&dir.path().join("out.mp4"));
    let v = &json["streams"][0];
    assert_eq!(v["codec_name"], "h264");
    assert_eq!(v["profile"], "High");
    assert_eq!(v["width"], 1280);
    assert_eq!(v["height"], 720);
    assert_eq!(v["r_frame_rate"], "60/1");
    assert_eq!(v["color_space"], "bt709");
    assert_eq!(v["color_range"], "tv");
}
```

`vrc-test-support::element(name, props)` builds a `gst::Element`; `ffprobe_json` runs `ffprobe -v error -show_streams -show_format -of json`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p vrc-gstpipe --test video_pipeline`
Expected: FAIL with `build_video_chain` not defined.

- [ ] **Step 3: Implement**

- `build_video_chain`:
  - Create `capsfilter` with caps:
    `video/x-raw(memory:D3D11Memory)` on Windows or `video/x-raw(memory:VAMemory)` / `video/x-raw(memory:DMABuf)` on Linux depending on encoder; but for the test source use system memory. To keep the API generic, the chain inserts a `capsfilter` after conversion:
      - encoder `X264`: `video/x-raw,format=I420,width=W,height=H,framerate=FPS,colorimetry=bt709,range=LIMITED`
      - encoder `Va`: `video/x-raw(memory:VAMemory),format=NV12,...`
      - encoder `Nv`: `video/x-raw,format=NV12,...`
  - Source -> `queue` -> (`d3d11convert` / `vapostproc` / `videoconvert` + `videoscale` + `videorate`) -> capsfilter -> encoder -> `h264parse` (if present) -> capsfilter `video/x-h264,profile=high,stream-format=avc,alignment=au`.
  - For x264: converter `videoconvert ! videoscale ! videorate`; for VA: `vapostproc` (does scale/convert); for NV: `videoconvert ! videoscale ! videorate`.
  - Insert `videorate` for all non-Windows; Windows source is CFR later.
  - Set encoder properties via `apply_encoder_properties`:
    - bitrate = plan.bitrate_kbps
    - keyframe: `key-int-max` = fps*2 for X264/VA; `gop-size` = fps*2 for Nv/Vulkan.
    - `x264enc`: `bframes=0`, `speed-preset=veryfast`, `tune=zerolatency`? Tune zerolatency can lower quality; use `speed-preset=veryfast`, `bframes=0`, `rc-lookahead=0`.
    - `vah264enc`: `rate-control=vbr`? The default cbr; requirement says average VBR. Set `rate-control=4` (vbr) for VA. For x264 default ABR. For hardware, set `rate-control` if property exists and enum contains `vbr`; use property introspection? Simpler: set `vah264enc rate-control=4`, `amfh264enc rate-control=2` (vbr), `qsvh264enc rate-control=2` (vbr), `nvh264enc rc-mode=2`? Need enum values; avoid setting hardware rate-control in Plan 1 except VA. Plan 2 handles Windows. For VA, set `rate-control=4` (VBR) and `target-percentage=100`? VBR target = bitrate; max = bitrate*100/66; okay.
  - Build everything inside a `gst::Bin` with a ghost `src` pad. The bin owns the source and the converter/encoder chain.
  - Add a pad probe on the source element's src pad that updates `last_frame` on every buffer. Task 19 adds the caps-change blocking probe.
  - Return `VideoChain { bin, last_frame }`.
  - The caller adds the bin to a pipeline and links its ghost src pad to `mp4mux`.

- [ ] **Step 4: Run test**

Run: `cargo test -p vrc-gstpipe --test video_pipeline`
Expected: PASS; ffprobe shows High, 1280x720, 60/1, bt709, tv.

- [ ] **Step 5: Commit**

```bash
git add crates/gstpipe crates/test-support Cargo.toml
git commit -m "feat: build H.264 video chain into fragmented MP4"
```

---

### Task 13: Audio chain for one mixed track with volume and limiter

**Files:**
- Create: `crates/gstpipe/src/audio.rs`
- Modify: `crates/gstpipe/src/lib.rs`
- Test: `crates/gstpipe/tests/audio_pipeline.rs`

**Interfaces:**
- Produces: `AudioSourceSpec { element: gst::Element, volume_db: f32, enabled: bool, name: &'static str, handle: Option<Box<dyn std::any::Any + Send>> }`. The handle keeps a PipeWire capture / appsrc producer alive; `None` for pulsesrc.
- Produces: `build_audio_chain(vrchat: Option<AudioSourceSpec>, mic: Option<AudioSourceSpec>, layout: TrackLayout) -> Result<AudioChain, StartError>`.
- Produces: `AudioChain { bin: gst::Bin, handles: Vec<Box<dyn std::any::Any + Send>> }` with a ghost `src` pad carrying AAC. The handles keep PipeWire producers alive for the lifetime of the chain.
- Produces: `silence_spec(name: &'static str) -> AudioSourceSpec` using `audiotestsrc is-live=true wave=silence`.
- Produces: `normalize_audio(element: gst::Element, volume_db: f32) -> gst::Element` helper.

- [ ] **Step 1: Write the failing test**

`crates/gstpipe/tests/audio_pipeline.rs`:

```rust
use gst::prelude::*;
use vrc_core::config::TrackLayout;
use vrc_gstpipe::audio::build_audio_chain;
use vrc_test_support::{element, ffprobe_json, link};

#[test]
fn one_track_mix_is_aac_lc_48k_stereo_192k() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let vrchat = vrc_gstpipe::audio::test_source("vrchat", 440.0);
    let mic = vrc_gstpipe::audio::test_source("mic", 880.0);
    let chain = build_audio_chain(Some(vrchat), Some(mic), TrackLayout::One).unwrap();
    let pipeline = gst::Pipeline::new();
    let sink = element("filesink", &[("location", gst::Value::from(dir.path().join("a.m4a").to_str().unwrap()))]);
    let mux = element("mp4mux", &[("fragment-duration", 5000u32.into()), ("streamable", true.into())]);
    pipeline.add_many([chain.bin.upcast_ref(), &mux, &sink]).unwrap();
    link(&chain.bin, &mux);
    gst::Element::link_many([&mux, &sink]).unwrap();
    pipeline.set_state(gst::State::Playing).unwrap();
    // run 2 seconds, send EOS, wait for EOS
    std::thread::sleep(std::time::Duration::from_secs(2));
    pipeline.send_event(gst::event::Eos::new());
    let bus = pipeline.bus().unwrap();
    let msg = bus.timed_pop_filtered(10 * gst::ClockTime::SECOND, &[gst::MessageType::Eos, gst::MessageType::Error]).unwrap();
    assert_eq!(msg.type_(), gst::MessageType::Eos);
    pipeline.set_state(gst::State::Null).unwrap();

    let json = ffprobe_json(&dir.path().join("a.m4a"));
    assert_eq!(json["streams"].as_array().unwrap().len(), 1);
    let a = &json["streams"][0];
    assert_eq!(a["codec_name"], "aac");
    assert_eq!(a["profile"], "LC");
    assert_eq!(a["sample_rate"], "48000");
    assert_eq!(a["channels"], 2);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p vrc-gstpipe --test audio_pipeline`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `normalize_audio`: `audioconvert`, `audioresample`, capsfilter `audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved`, `volume volume=<db_to_linear>`, `audiodynamic mode=compressor characteristics=hard-knee ratio=20 threshold=0.891`.
- `build_audio_chain`:
  - For layout 1: create a `gst::Bin` with `audiomixer name=mix` (or `audiomixer` direct). Add each enabled source (or silence if none). Link each normalized source to a mixer request pad. Mixer -> limiter -> `audioconvert` -> `aacenc`/`fdkaacenc` -> `aacparse` -> ghost src.
  - Use `audiomixer` request pads via `request_pad_simple("sink_%u")`.
  - `aacenc` properties: `bitrate=192000`, `profile=lc` if property exists. `fdkaacenc` properties: `bitrate=192000`, `rate-control=cbr`. Use `aac_factory()`.
  - Silence: `audiotestsrc is-live=true wave=silence samplesperbuffer=1024`; add `audioconvert`.
  - `test_source(name, freq)`: `audiotestsrc is-live=true wave=sine freq=...` + caps; test-only.
- The test muxing audio-only to `.m4a` with mp4mux works; fMP4 audio-only. ffprobe profile may be "LC". Good.
- `AudioChain` bin ghost pad; move each `AudioSourceSpec.handle` into `AudioChain.handles` so the producer lives as long as the chain. Add a link helper for the ghost pad.

- [ ] **Step 4: Run test**

Run: `cargo test -p vrc-gstpipe --test audio_pipeline`
Expected: PASS. Local uses `fdkaacenc`; ffprobe profile LC.

- [ ] **Step 5: Commit**

```bash
git add crates/gstpipe/src/audio.rs crates/gstpipe/tests/audio_pipeline.rs crates/gstpipe/src/lib.rs
git commit -m "feat: add mixed AAC audio chain with limiter"
```

---

### Task 14: Audio track layouts 1 / 2 / 3 with silent disabled tracks

**Files:**
- Modify: `crates/gstpipe/src/audio.rs`
- Test: `crates/gstpipe/tests/audio_tracks.rs`

**Interfaces:**
- Produces: `AudioTrackSet { bin: gst::Bin, src_pads: Vec<gst::Pad>, handles: Vec<Box<dyn std::any::Any + Send>> }` with ghost pads `src_0`, `src_1`, `src_2` in mux order.
- Produces: `build_audio_tracks(vrchat: Option<AudioSourceSpec>, mic: Option<AudioSourceSpec>, layout: TrackLayout) -> Result<AudioTrackSet, StartError>`.
- Each source is normalized once and shared with a `tee` between the mix and its dedicated track. Never add one `gst::Element` to two bins.
- `build_audio_chain` remains for the single-track test; it can be implemented in terms of `build_audio_tracks(layout=One)`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn layout_two_with_mic_disabled_keeps_two_tracks_one_silent() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let vrchat = vrc_gstpipe::audio::test_source("vrchat", 440.0);
    let set = build_audio_tracks(Some(vrchat), None, TrackLayout::Two).unwrap();
    assert_eq!(set.src_pads.len(), 2);
    let json = mux_track_set_to_file(set, dir.path().join("two.mp4"));
    assert_eq!(json["streams"].as_array().unwrap().len(), 2);
}

#[test]
fn layout_three_has_three_tracks_and_shares_sources() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let vrchat = vrc_gstpipe::audio::test_source("vrchat", 440.0);
    let mic = vrc_gstpipe::audio::test_source("mic", 880.0);
    let set = build_audio_tracks(Some(vrchat), Some(mic), TrackLayout::Three).unwrap();
    assert_eq!(set.src_pads.len(), 3);
    let json = mux_track_set_to_file(set, dir.path().join("three.mp4"));
    assert_eq!(json["streams"].as_array().unwrap().len(), 3);
}

#[test]
fn disabled_source_uses_silence_not_failure() {
    let set = build_audio_tracks(None, None, TrackLayout::Two).unwrap();
    assert_eq!(set.src_pads.len(), 2);
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-gstpipe --test audio_tracks`
Expected: FAIL.

- [ ] **Step 3: Implement**

- Build one `gst::Bin` containing all normalized sources, mixers, limiters, encoders, and ghost src pads.
- Layout One: mix enabled sources (or silence) -> limiter -> AAC -> ghost `src_0`.
- Layout Two: VRChat -> limiter -> AAC -> `src_0`; mic -> limiter -> AAC -> `src_1`. Disabled source -> `silence_spec` -> AAC.
- Layout Three: `src_0` = mix -> limiter -> AAC; `src_1` = VRChat -> limiter -> AAC; `src_2` = mic -> limiter -> AAC. For each enabled source, add a `tee` after normalization: one branch to the mixer, one to the dedicated encoder. Disabled source: dedicated track uses silence; the mix omits it.
- Move all source `handle`s into `AudioTrackSet.handles`.
- `mux_track_set_to_file` adds the bin to a pipeline, adds `mp4mux`+`filesink`, links each ghost pad to `request_pad_simple("audio_%u")`, runs 2s, EOS, ffprobe.
- Ensure the mux order is mix (if any), VRChat, mic.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-gstpipe --test audio_tracks`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/gstpipe/src/audio.rs crates/gstpipe/tests/audio_tracks.rs
git commit -m "feat: support 1/2/3 audio track layouts with silent tracks"
```

---

### Task 15: Encoder probing and VAAPI / x264 selection

**Files:**
- Create: `crates/gstpipe/src/encoder.rs`
- Modify: `crates/gstpipe/src/lib.rs`
- Test: `crates/gstpipe/tests/encoder_selection.rs`

**Interfaces:**
- Produces: `ResolvedEncoder { spec: &'static EncoderSpec, zero_copy: bool, detail: String }`.
- Produces: `resolve_encoders(cfg: &OutputConfig, source: &VideoInputInfo, platform: Platform) -> Vec<ResolvedEncoder>` (auto: probe order; manual: one candidate).
- Produces: `resolve_encoder(...) -> Result<ResolvedEncoder, StartError>` (manual exact, or the first auto candidate; kept for tests/tools).
- Produces: `probe_encoder(spec: &EncoderSpec, source: &VideoInputInfo) -> Result<ResolvedEncoder, StartError>`.
- Produces: `apply_encoder_properties(element: &gst::Element, spec: &EncoderSpec, plan: &RecordingPlan) -> Result<(), StartError>`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn manual_x264_is_selected_exactly() {
    let mut cfg = OutputConfig::default();
    cfg.encoder = EncoderId::X264;
    let info = VideoInputInfo { width: 1280, height: 720, format: "BGRA".into(), node_id: None, zero_copy: false };
    let r = resolve_encoder(&cfg, &info, Platform::Linux).unwrap();
    assert_eq!(r.spec.factory, "x264enc");
    assert!(!r.zero_copy);
}

#[test]
fn manual_unavailable_encoder_fails_without_fallback() {
    let mut cfg = OutputConfig::default();
    cfg.encoder = EncoderId::Amf; // Windows-only on Linux
    let info = VideoInputInfo { width: 1280, height: 720, format: "BGRA".into(), node_id: None, zero_copy: false };
    assert!(matches!(resolve_encoder(&cfg, &info, Platform::Linux), Err(StartError::EncoderUnavailable(_))));
}

#[test]
fn x264_properties_use_kbps_and_two_second_gop() {
    let spec = ENCODERS.iter().find(|e| e.factory == "x264enc").unwrap();
    let el = element("x264enc", &[]);
    let plan = plan_1080p60();
    apply_encoder_properties(&el, spec, &plan).unwrap();
    assert_eq!(el.property::<u32>("bitrate"), 10_000);
    assert_eq!(el.property::<u32>("key-int-max"), 120);
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-gstpipe --test encoder_selection`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `resolve_encoders`:
  - If manual: find the spec by id; check platform; `probe_encoder`; return one candidate or an empty vec if unavailable. `resolve_encoder` converts empty to `EncoderUnavailable` and returns the first otherwise.
  - If auto: iterate `candidates(platform, factory_exists)`; for each, `probe_encoder`; collect every success in order. Return the list. The engine will try them in order and fall back if a real pipeline fails (for example DMABuf import failure).
  - `probe_encoder`: factory exists; build a one-frame probe pipeline:
    `videotestsrc num-buffers=1 ! video/x-raw,format=NV12,width=320,height=240 ! <encoder> ! fakesink sync=false` plus color caps; set PAUSED, wait for ASYNC_DONE/ERROR with 5s timeout; if success, NULL and return. For VA, use `vah264enc`; the probe source system memory is accepted (`vah264enc` imports). For NV, `nvh264enc`; for Vulkan, `vulkanh264enc` needs `vulkanupload`? Its sink caps are `VulkanImage`; a system-memory probe fails. For Plan 1, skip Vulkan probing or add `vulkanupload`? To avoid false negatives, if spec is Vulkan, probe with `vulkanupload ! vulkanh264enc`; if `vulkanupload` missing, fail. That's fine.
  - `spec.factory` and platform checks.
  - Zero-copy: Linux Va true; Nv false (CPU copy); Vulkan true if input DMABuf? For now false unless source.zero_copy and encoder is Va/Vulkan. Set based on spec and source.
- `apply_encoder_properties`:
  - Set bitrate `plan.bitrate_kbps` as u32.
  - Keyframe: `key-int-max` or `gop-size` = `plan.fps.as_u32()*2`.
  - `x264enc`: `bframes=0`, `speed-preset=veryfast`, `rc-lookahead=0`, `tune=zerolatency`? Use `speed-preset=veryfast`, `bframes=0`, `rc-lookahead=0`; no tune.
  - `vah264enc`: `rate-control=4` (vbr), `key-int-max`, `bitrate`; `target-percentage=100`? The default 66 means target = 66% of max; set `target-percentage=100` so bitrate is the target/max. Good.
  - `nvh264enc`: `gop-size`, `bitrate`, `rc-mode=2`? Need enum; GstNvEncoderRCMode values: constqp=0, vbr=1, cbr=2? Check docs. Could leave default. Plan 2 handles. For Plan 1, set bitrate/gop only.
  - `vulkanh264enc`: `idr-period`, `bitrate`.
  - Use `element.has_property` before setting; if missing, return `EncoderInitFailed`? For required properties, fail.
- `element.property::<u32>("bitrate")` after setting.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-gstpipe --test encoder_selection`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/gstpipe/src/encoder.rs crates/gstpipe/tests/encoder_selection.rs
git commit -m "feat: probe hardware encoders and apply bitrate/GOP settings"
```

---

### Task 16: Recording engine start/stop with fMP4 finalization

**Files:**
- Create: `crates/gstpipe/src/engine.rs`
- Modify: `crates/gstpipe/src/lib.rs`
- Test: `crates/gstpipe/tests/engine.rs`

**Interfaces:**
- Produces: `StartRequest { plan: RecordingPlan, video: gst::Element, audio: AudioTrackSet, encoders: Vec<ResolvedEncoder>, platform: Platform }`. The engine tries `encoders` in order; a failed preroll cleans up and tries the next (auto mode). Manual mode has exactly one candidate.
- Produces: `EngineEvent { Error(String), Warning(String), Eos, StateChanged(gst::State), ResolutionChanged { width: u32, height: u32 } }`.
- Produces: `FinalizeResult { path: PathBuf, bytes: u64 }`.
- Produces: `trait RecordingEngine: Send` with `start`, `stop`, `split`, `poll_events`, `is_recording` exactly matching `GstEngine`'s methods.
- Produces: `GstEngine::new() -> Result<GstEngine, StartError>` and `impl RecordingEngine for GstEngine`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn start_and_stop_finalizes_playable_file() {
    vrc_gstpipe::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let req = test_request(dir.path(), std::time::Duration::from_secs(6));
    let mut engine = GstEngine::new().unwrap();
    let session = engine.start(req).unwrap();
    assert!(engine.is_recording());
    std::thread::sleep(std::time::Duration::from_secs(6));
    let result = engine.stop(StopReason::User).unwrap();
    assert!(result.bytes > 0);
    let json = ffprobe_json(&result.path);
    assert_eq!(json["streams"][0]["codec_name"], "h264");
}

#[test]
fn start_failure_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let req = test_request_with_bad_encoder(dir.path());
    let mut engine = GstEngine::new().unwrap();
    assert!(engine.start(req).is_err());
    assert!(!dir.path().join("out.mp4").exists());
}

#[test]
fn stop_without_recording_returns_error() {
    let mut engine = GstEngine::new().unwrap();
    assert!(engine.stop(StopReason::User).is_err());
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-gstpipe --test engine`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `GstEngine` holds `Option<ActivePipeline { pipeline, output_path, session }>`.
- `start`:
  1. If already recording, return `StartError::Other("already recording")`.
  2. Render filename from `plan` and `SystemTime` now; unique path.
  3. For each `encoder` in `req.encoders` (auto order; manual has one):
     - Build a fresh `gst::Pipeline`; add video chain from `build_video_chain(video.clone(), &plan, encoder.spec, platform)`; add the `AudioTrackSet.bin`; add `mp4mux` and `filesink`.
     - Link video chain to `mp4mux` request pad `video_%u`; link each `AudioTrackSet.src_pads` to an `audio_%u` request pad in order.
     - Set `pipeline` to PAUSED; wait for `ASYNC_DONE` or `ERROR` with 10s timeout. On error/timeout: set NULL, remove file, log the candidate failure, and try the next candidate.
     - Set PLAYING; wait for `STATE_CHANGED` to PLAYING or error with 5s timeout. On error: cleanup and try the next candidate.
     - On success, keep this pipeline and break.
  4. If every candidate fails, return the last `StartError::PipelineError` / `Timeout`; ensure no file remains.
  5. Return `RecordingSession` with path, started_at, plan, resolved path, split_index 0.
- `stop`:
  1. Take pipeline; if none -> `FinalizeError::PipelineError("not recording")`.
  2. Send EOS; wait for bus EOS with 10s timeout. On timeout: set NULL, return `FinalizeError::EosTimeout` but keep file.
  3. Set NULL; drop.
  4. Check file metadata; if 0 bytes -> `FinalizeError::FileEmpty`.
  5. Return path + bytes.
- `poll_events`: nonblocking `bus.pop_filtered(&[ERROR, WARNING, EOS, STATE_CHANGED])`; map errors/warnings to strings with source element names.
- Bus handling: store `gst::Bus`; `stop` and `poll_events` both use it. Use a `bus.set_flushing`? No.
- `ActivePipeline` should ensure `pipeline.set_state(NULL)` on Drop to avoid leaks.
- Test helper `test_request` builds `videotestsrc num-buffers=-1` + `audiotestsrc` and `encoders: vec![x264 ResolvedEncoder]`; `test_request_with_bad_encoder` uses an unavailable `amfh264enc` candidate to force failure.
- The test uses 2 seconds of live test sources; the output fMP4 with fragment 5s may not have a complete fragment at 2s? `mp4mux` writes an initial moov and samples; file should be playable but the last fragment may be incomplete. ffprobe can read. To ensure a complete fragment, run 6 seconds; test time acceptable. Use 6 seconds in the integration test. The plan can say 6s.
- `FinalizeResult` includes bytes.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-gstpipe --test engine -- --test-threads=1`
Expected: PASS (3 tests; serial due to GStreamer/global state).

- [ ] **Step 5: Commit**

```bash
git add crates/gstpipe/src/engine.rs crates/gstpipe/tests/engine.rs crates/gstpipe/src/lib.rs
git commit -m "feat: add recording engine with fMP4 finalization"
```

---

### Task 17: Preflight checks and controller start/stop

**Files:**
- Create: `crates/app/Cargo.toml`
- Create: `crates/app/src/lib.rs`
- Create: `crates/app/src/main.rs`
- Create: `crates/app/src/controller.rs`
- Create: `crates/app/src/snapshot.rs`
- Create: `crates/app/src/commands.rs`
- Create: `crates/test-support/src/fake.rs`
- Test: `crates/app/tests/controller_start_stop.rs`

**Interfaces:**
- Produces: `Command { Start { origin: StartOrigin }, Stop { origin: StopOrigin }, Quit, SaveConfig(Config), ShowSettings, OpenOutputFolder, CheckUpdate, ApplyUpdate, Tick }`. Task 25 adds `Osc(OscEvent)`; Plan 3 implements `CheckUpdate`/`ApplyUpdate`.
- Produces: `StartOrigin { Tray, Osc, Ui }`, `StopOrigin { Tray, Osc, Ui, AppExit, Auto(StopReason) }`.
- Produces: `Controller::new(deps: ControllerDeps) -> Controller`, `Controller::handle(&mut self, cmd: Command) -> Vec<SideEffect>`, `Controller::snapshot(&self) -> AppSnapshot`.
- Produces: `ControllerDeps { config, paths, video: Box<dyn VideoInput>, vrchat_audio: Box<dyn AudioInput>, mic_audio: Box<dyn AudioInput>, engine: Box<dyn vrc_gstpipe::engine::RecordingEngine>, notifier: Box<dyn Notifier>, osc: Box<dyn OscSink>, clock: Box<dyn Clock>, disk: Box<dyn DiskSpace> }`.
- Produces: `SideEffect { Notify(Notification), OscRecord(bool), Chatbox(String), SnapshotChanged, ShowSettings, OpenFolder(std::path::PathBuf), Quit }`.
- Produces in `vrc-platform`: `AudioSourceSpec` (moved from `vrc-gstpipe`), `AudioSourceConfig { enabled: bool, source: String, volume_db: f32 }`, `AudioProbe`, `AudioInput`, `Notifier`, `Notification`, `OscSink`, `Clock`, `DiskSpace`, `SystemClock`, `RealDiskSpace`.

The controller API will be used by the UI/tray tasks. Keep it synchronous for testability; the app shell runs it in a thread.

- [ ] **Step 1: Write the failing tests**

`crates/app/tests/controller_start_stop.rs`:

```rust
#[test]
fn start_success_enters_recording_and_writes_osc_true() {
    let mut h = TestHarness::new();
    let effects = h.controller.handle(Command::Start { origin: StartOrigin::Tray });
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
    assert!(effects.contains(&SideEffect::OscRecord(true)));
}

#[test]
fn start_with_missing_video_fails_cleanly() {
    let mut h = TestHarness::new();
    h.video.set_missing(true);
    let effects = h.controller.handle(Command::Start { origin: StartOrigin::Osc });
    assert!(matches!(h.controller.snapshot().state, State::Error(_)));
    assert!(effects.iter().any(|e| matches!(e, SideEffect::Notify(_))));
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    assert!(!h.output_dir_has_mp4());
}

#[test]
fn stop_after_start_finalizes_and_writes_osc_false() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start { origin: StartOrigin::Tray });
    let effects = h.controller.handle(Command::Stop { origin: StopOrigin::Tray });
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    assert_eq!(h.engine.stop_calls(), 1);
}

#[test]
fn double_start_is_rejected() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start { origin: StartOrigin::Tray });
    let effects = h.controller.handle(Command::Start { origin: StartOrigin::Tray });
    assert_eq!(h.engine.start_calls(), 1);
    assert!(effects.iter().any(|e| matches!(e, SideEffect::Notify(_))));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-app --test controller_start_stop`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `Controller::handle(Start)`:
  1. If state is not Idle/Error, notify "already starting/recording" and return.
  2. Set `Starting(CheckVideo)`.
  3. `video.probe()`; on error -> fail.
  4. Build `AudioSourceConfig` for VRChat and mic from `config.audio`; if enabled, call `vrchat_audio.probe()` / `mic_audio.probe()`; if unavailable -> fail. Disabled sources are skipped. If both disabled, proceed with silence.
  5. Resolve the output directory (`config.output.dir` or `paths.default_videos_dir()`), create it, then call `disk.available(&output_dir)`; require `threshold + 1 GiB`; else fail with `DiskSpaceLow`.
  6. Plan: `RecordingPlan::from_config(&config, now, output_dir).with_source_size(info.width, info.height)`.
  7. Encoder: `resolve_encoders(&config.output, &info, platform)`; if empty -> `EncoderUnavailable` (manual) / `Other` (auto).
  8. Build `StartRequest` with `video.build_src(&info)`, `audio = build_audio_tracks(vrchat_spec, mic_spec, layout)` (disabled sources are omitted and the track builder substitutes silence), and `encoders`.
  9. `engine.start(req)`; on error -> fail (engine cleans file).
  10. State Recording; effects `OscRecord(true)`, Chatbox(start) if enabled; Notify? no.
- `fail_start(err)`: set `State::Error { message_key, detail }`, `SideEffect::Notify(Notification::StartFailed(err.detail()))`, `OscRecord(false)`, no chatbox. Ensure no file remains (engine handles cleanup; the test asserts no mp4).
- `Controller::handle(Stop)`:
  - If not Recording -> ignore (or if Starting, set cancel flag; Plan 1 can reject stop during Starting with a notification "開始処理中").
  - State Stopping(reason); call `engine.stop`; on success State Idle, effects OscRecord(false), Chatbox(stop) only for user/OSC/UI origins (not AppExit/Auto), Notify finalize error if any.
  - On error: State Error, Notify finalize error, OscRecord(false).
- `Controller::handle(SaveConfig)`: validate; on invalid, return `Notify(Other(...))` and keep the old config. On valid, atomically persist to `<paths.config_dir()>/config.toml` with `Config::save_atomic`; on save failure, return `Notify(Other(...))` and keep the old config; on success, update `self.config` and return `SnapshotChanged`. This closes the design §11.1 persistence requirement. Add a test that saves a changed `Language::Ja` and loads it back from the fake config directory.
- `Controller::handle(ShowSettings)`: return `SideEffect::ShowSettings`; the app shell opens/focuses the window.
- `Controller::handle(OpenOutputFolder)`: return `SideEffect::OpenFolder(resolved output dir)`; the app shell calls `AppPaths::open_folder`.
- `Controller::handle(CheckUpdate)` / `handle(ApplyUpdate)`: no-op in Plan 1; Plan 3 replaces them with the updater.
- `Controller::handle(Quit)`: if recording, stop with AppExit; return `SideEffect::Quit`.
- `Controller::handle(Tick)`: do nothing unless `State::Recording`. Drain engine events. On `EngineEvent::Error(detail)`, emit `Notify(Other(detail))`, then auto-stop with `StopOrigin::Auto(StopReason::PipelineError)` and return those stop effects. On stop success the state is `Idle` with `OscRecord(false)` and no chatbox; on stop failure it is the normal finalize `Error`. Do not leave the real engine active behind `State::Error`. This moves engine-error auto-stop from Task 18 into Task 17; Task 18 still owns input-loss/disk watchdog and unexpected EOS handling.
- `Controller::snapshot` clones `AppSnapshot`.
- Resolve user-facing controller strings with `Language::resolve(config.system.language, sys_locale::get_locale().as_deref())` and `I18n`; add `sys-locale` to `crates/app/Cargo.toml`. Do not call `I18n::new(Auto)` directly: that normalizes to English.
- Add locale keys in both `crates/core/locales/en.toml` and `ja.toml`: `notify.already_recording`, `notify.busy`, `notify.invalid_config`. Use them for double-start, stop-while-starting/quit-busy, and invalid-config notifications. Chatbox start/stop and these notification bodies must follow the configured/OS language. Add a controller unit test for `localized_text(Language::Auto, Some("ja_JP.UTF-8"), "chatbox.start")` returning the Japanese string.
- `AudioSourceSpec` construction from platform `AudioInput::build_src`. **Dependency ruling:** `vrc-gstpipe` already depends on `vrc-platform` for `VideoInputInfo`, so `vrc-platform` must not depend on `vrc-gstpipe`. Move the `AudioSourceSpec` struct from `vrc-gstpipe::audio` into `vrc-platform::audio`; `vrc-gstpipe::audio` re-exports it with `pub use vrc_platform::audio::AudioSourceSpec;`. Define these traits in `vrc-platform`:
```rust
pub struct AudioSourceConfig { pub enabled: bool, pub source: String, pub volume_db: f32 }
pub struct AudioProbe { pub available: bool, pub description: String }
pub trait AudioInput: Send + Sync {
    fn probe(&self, cfg: &AudioSourceConfig) -> Result<AudioProbe, StartError>;
    fn build_src(&self, cfg: &AudioSourceConfig) -> Result<AudioSourceSpec, StartError>;
}

pub enum Notification { StartFailed(String), InputLost, DiskLow { available_gb: f64 }, FinalizeFailed(String), Other(String) }
pub trait Notifier: Send + Sync { fn notify(&self, n: &Notification); }

pub trait OscSink: Send + Sync {
    fn set_record(&self, on: bool);
    fn chatbox(&self, message: &str);
}

pub trait Clock: Send + Sync { fn now(&self) -> std::time::Instant; }
pub trait DiskSpace: Send + Sync {
    fn available(&self, path: &std::path::Path) -> Result<u64, PlatformError>;
}
```
`vrc-gstpipe` depends on `vrc-platform` for `AudioSourceSpec` and `VideoInputInfo`; `vrc-platform` must not depend on `vrc-gstpipe` (no cycle). `vrc-platform` also gains `fs2 = "0.4"` for `RealDiskSpace`.
- `Notification::summary_key()` maps to locale keys; `Notification::InputLost` -> `notify.input_lost`, etc.
- `SystemClock` and `RealDiskSpace` live in `vrc-platform`; `FakeClock` / `FakeDisk` live in `vrc-test-support`.
- `crates/test-support/src/fake.rs` exports:
  - `FakeVideoInput` (cloneable, shared state; `set_missing(bool)`; `probe` returns 1280x720 I420 or `VideoUnavailable`; `build_src` returns a live `videotestsrc`; `last_new_frame` returns `None`).
  - `FakeAudioInput` (cloneable, constructed with a `&'static str` label; `set_available(bool)`; `probe` returns `AudioProbe`; `build_src` returns an `audiotestsrc`-based `AudioSourceSpec` with the configured volume and label).
  - `FakePaths` (`new(PathBuf)`; implements `AppPaths` with config/cache/runtime/default-videos under the root; `open_folder` is a no-op).
  - `FakeNotifier` (records `Notification` values), `FakeOsc` (records `set_record` and `chatbox` calls), `FakeClock` (`new(Instant)`, returns that instant), `FakeDisk` (`with_gb(f64)`, `set_gb(f64)`; means GiB for the threshold math).
- `vrc-test-support` gains `vrc-core` and `vrc-platform` dependencies. Do not add `vrc-gstpipe`.
- `TestHarness`:
  - temp dir, `FakeVideoInput`, `FakeAudioInput` (both from `vrc-test-support::fake`), `FakeEngine` (implements `RecordingEngine`, increments `start_calls` / `stop_calls`, returns a `RecordingSession` with a temp path), `FakeNotifier`, `FakeOsc`, `FakeClock`, `FakeDisk`, `FakePaths`.
  - `FakeEngine` state is shared via `Arc<Mutex<FakeEngineState>>`; the harness keeps a handle to read counters. **Do not put `FakeEngine` in `vrc-test-support`**: that would require `vrc-gstpipe` and create a dev-dependency cycle (`vrc-gstpipe` dev-depends on `vrc-test-support`). Define it in the app test file.
  - `FakeVideoInput::set_missing(true)`.
  - `FakeAudioInput` returns an `audiotestsrc` `AudioSourceSpec`; use distinct source labels (`vrchat`, `mic`).
  - `FakePaths::new(temp_root)`; it implements `AppPaths` over the temp root.
  - The controller test uses `FakeEngine`, not a real pipeline. It asserts state/effects; Task 26 uses a real `GstEngine` for end-to-end playability.
  - `FakeDisk` reports at least 10 GiB; config sets `system.disk_threshold_gb = 1`.
  - Run the focused test with `cargo test -p vrc-app --test controller_start_stop -- --test-threads=1`.
- `host_platform()` is app-local: `Platform::Windows` on Windows, otherwise `Platform::Linux`; it is passed to `resolve_encoders`.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-app --test controller_start_stop -- --test-threads=1`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app crates/test-support crates/platform
git commit -m "feat: add controller preflight and start/stop flow"
```

---

### Task 18: 5-second input loss watchdog and disk auto-stop

**Files:**
- Modify: `crates/app/src/controller.rs`
- Modify: `crates/test-support/src/fake.rs`
- Test: `crates/app/tests/controller_start_stop.rs` (reuse the existing harness)

**Interfaces:**
- `Controller::handle(Command::Tick)` gains the input-loss and disk watchdogs; no new public command.
- Uses `Clock::now() -> Instant` and `video.last_new_frame() -> Option<Instant>`.
- Controller fields: `last_frame_at: Option<Instant>`, `last_disk_check: Option<Instant>`; `clock` is now read instead of stored as `_clock`.
- Uses `disk.available(&session.plan.output_dir)` every 2 seconds.
- `StopReason::InputLost` / `StopReason::DiskLow`; notifications `Notification::InputLost` / `Notification::DiskLow { available_gb }`.
- Test-support additions: `FakeVideoInput::set_last_frame(Instant)`, `FakeClock::now()` + `FakeClock::advance(Duration)` (shared, mutable), `FakeDisk::set_gb(f64)` already exists.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn input_loss_after_five_seconds_stops_and_writes_osc_false() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start { origin: StartOrigin::Tray });
    h.video.set_last_frame(h.clock.now());
    h.clock.advance(Duration::from_millis(4_900));
    h.controller.handle(Command::Tick);
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));

    h.clock.advance(Duration::from_millis(200));
    let effects = h.controller.handle(Command::Tick);
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert!(effects.contains(&SideEffect::Notify(Notification::InputLost)));
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    assert_eq!(h.engine.stop_calls(), 1);
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::InputLost));
    assert!(!effects.iter().any(|e| matches!(e, SideEffect::Chatbox(_))));
}

#[test]
fn input_recovery_within_five_seconds_does_not_stop() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start { origin: StartOrigin::Tray });
    h.video.set_last_frame(h.clock.now());
    h.clock.advance(Duration::from_millis(4_000));
    h.controller.handle(Command::Tick);

    h.video.set_last_frame(h.clock.now());
    h.clock.advance(Duration::from_millis(4_000));
    h.controller.handle(Command::Tick);
    assert!(matches!(h.controller.snapshot().state, State::Recording(_)));
}

#[test]
fn disk_below_threshold_stops_and_notifies() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start { origin: StartOrigin::Tray });
    h.disk.set_gb(0.5);
    h.clock.advance(Duration::from_secs(2));
    let effects = h.controller.handle(Command::Tick);
    assert!(matches!(h.controller.snapshot().state, State::Idle));
    assert!(effects
        .iter()
        .any(|e| matches!(e, SideEffect::Notify(Notification::DiskLow { .. }))));
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    assert_eq!(h.engine.last_stop_reason(), Some(StopReason::DiskLow));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-app --test controller_start_stop -- --test-threads=1`
Expected: FAIL.

- [ ] **Step 3: Implement**

- Add `last_frame_at: Option<Instant>` and `last_disk_check: Option<Instant>` to `Controller`; initialize both to `None` and rename `_clock` to `clock`.
- On a successful start (after `engine.start`), set both to `Some(self.clock.now())` and clear them on any stop/failed start.
- `tick` already returns early unless `State::Recording` and already auto-stops on `EngineEvent::Error`. Keep that order.
- On each tick, read `now = clock.now()`. If `video.last_new_frame()` is `Some(frame)` and newer than `last_frame_at`, update it. If `now.checked_duration_since(last_frame_at).unwrap_or_default() >= Duration::from_secs(5)`, auto-stop with `StopReason::InputLost` and `Notification::InputLost`.
- Every 2 seconds (`now - last_disk_check >= Duration::from_secs(2)`), call `disk.available(&session.plan.output_dir)`; update `last_disk_check`. If available bytes `< threshold_gb * GiB`, auto-stop with `StopReason::DiskLow` and `Notification::DiskLow { available_gb }`. If the probe itself fails, notify `Notification::Other` with a localized `notify.disk_check_failed` message carrying `{detail}`, and keep recording instead of guessing the free space. Use the same localized helper for the preflight disk-probe failure.
- Add `notify.disk_check_failed` to both locale files with a `{detail}` placeholder, and add a unit test for the Japanese resolution (Auto + `ja_JP.UTF-8`).
- Auto-stop helper: prepend the auto-stop `Notify` to `self.stop(StopOrigin::Auto(reason))`; the normal stop path supplies `OscRecord(false)`, `SnapshotChanged`, no chatbox for `Auto`, and converts a stop failure into the normal finalize `Error`. Do not set `last_error` for a successful auto-stop.
- Extend `FakeVideoInput` with a shared `last_frame: Arc<Mutex<Option<Instant>>>` and `set_last_frame(Instant)`. Change `FakeClock` to `Arc<Mutex<Instant>>` with inherent `now()` and `advance(Duration)`. Store a `FakeClock` handle in `TestHarness` and pass a clone into `ControllerDeps`.
- Extend `FakeDisk` with a shared failure flag and `set_failure(bool)`/`with_failure()`; when set, `available` returns a `PlatformError::Io`. Add a test that a disk-probe failure keeps recording, emits one localized `Notification::Other`, and does not call `engine.stop`.
- Add a second `Tick` after the input-loss auto-stop in the existing test: assert `Idle`, `stop_calls == 1`, and `last_error.is_none()`.
- Keep the tests in `crates/app/tests/controller_start_stop.rs`; avoid duplicating the private harness into a second integration test file.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-app --test controller_start_stop -- --test-threads=1`
Expected: PASS (15 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/controller.rs crates/app/tests/controller_start_stop.rs crates/test-support/src/fake.rs crates/core/locales
git commit -m "feat: auto-stop on input loss and low disk space"
```

---

### Task 19: Resolution-change split without leaving recording state

**Files:**
- Modify: `crates/gstpipe/src/video.rs`
- Modify: `crates/gstpipe/src/engine.rs`
- Modify: `crates/app/src/controller.rs`
- Modify: `crates/test-support/src/fake.rs`
- Test: `crates/app/tests/controller_split.rs`

**Interfaces:**
- `VideoChain` adds `resolution: Arc<Mutex<Option<(u32, u32)>>>` and `blocked: Arc<AtomicBool>`.
- `build_video_chain` keeps the existing frame probe but now parses the source pad's current caps on each buffer. The first width/height initializes `resolution`; a later change updates it, sets `blocked`, and drops that buffer. Every subsequent buffer while `blocked` is dropped; when the caps change again while blocked, update `resolution` to the latest value before dropping, so only the newest resolution is used.
- `last_frame` is updated only for accepted buffers (not dropped ones).
- `GstEngine::poll_events` seeds the first unblocked resolution silently. When the chain is blocked, it emits `EngineEvent::ResolutionChanged { width, height }` even if the observed resolution equals `last_resolution` or `last_resolution` is `None`; a `blocked_reported` flag prevents duplicate events for the same blocked state. A later caps change while blocked emits the newest value.
- `GstEngine::split` keeps its existing signature: stop with `StopReason::ResolutionSplit`, start the new request, and return the new session with `split_index = previous + 1`. The new pipeline gets a fresh video source and audio bin.
- `Controller` stores the start `VideoInputInfo` and the resolved encoder candidates. On `ResolutionChanged`, it builds a fresh `StartRequest`:
  - clone the active session's `RecordingPlan`, call `with_source_size(width, height)`, and set `started_at = chrono::Local::now()`;
  - build a new video source with `video.build_src(&info)` using the unchanged format/node/zero-copy fields and the new width/height;
  - build new audio tracks from the active session's `AudioPlan` (not the current config), using the platform audio inputs and `build_audio_tracks`;
  - reuse the stored encoder candidates.
- On split success: state stays `Recording` with the new session, `resolved` updates, `video_info` updates, both watchdog timestamps reset, and the only effect is `SnapshotChanged`. Do not emit `OscRecord`, `Chatbox`, or a `Start`/`Stop` notification.
- On split failure: stop the old pipeline if it is still active, then use the normal start-error path (`Error` kind `Start`, `Notify(StartFailed)`, `OscRecord(false)`, `SnapshotChanged`). No chatbox.
- `FakeVideoInput` becomes a real test source:
  - shared `resolution: Arc<Mutex<(u32, u32)>>` (default 1920x1080), `last_frame`, and a current-source `frame_count`;
  - `build_src` returns a bin with `videotestsrc is-live=true ! capsfilter` at the current resolution, installs a fresh frame counter for that source, and attaches a buffer probe that updates `last_frame` and increments the counter; `frame_count()` returns the current source's count;
  - `change_resolution(width, height)` updates the shared resolution and the currently built capsfilter, so the running source renegotiates;
  - `probe` returns the current resolution; `last_new_frame` remains available.
  Existing controller tests must still pass; their fake video source is not run through a real pipeline.
- `RealHarness` in `controller_split.rs` uses the real `GstEngine`, `FakeVideoInput`, two `FakeAudioInput`s, `FakePaths`, `FakeNotifier`, `FakeOsc`, `FakeClock`, and `FakeDisk`. Config: temp output dir, `filename_template = "split"`, `EncoderId::X264`, `disk_threshold_gb = 1`, `osc.chatbox = false`. Initial source resolution 1920x1080.

- [ ] **Step 1: Write the failing tests**

`crates/app/tests/controller_split.rs`:

```rust
#[test]
fn resolution_change_splits_files_and_keeps_recording_state() {
    let mut h = RealHarness::new();
    h.controller.handle(Command::Start { origin: StartOrigin::Tray });
    h.wait_for_frame();
    h.controller.handle(Command::Tick); // seed the engine's initial resolution
    assert_eq!(h.output_files().len(), 1);

    h.video.change_resolution(1280, 720);
    h.wait_for_files(2);
    h.wait_for_frame();

    let snapshot = h.controller.snapshot();
    let State::Recording(session) = &snapshot.state else {
        panic!("expected Recording, got {:?}", snapshot.state);
    };
    assert_eq!(session.split_index, 1);
    assert_eq!(h.osc.record_calls(), vec![true]);
    assert!(h.osc.chatbox_calls().is_empty());

    h.controller.handle(Command::Stop { origin: StopOrigin::Tray });
    let files = h.output_files();
    assert_eq!(files.len(), 2);
    assert!(ffprobe_json(&files[0])["streams"][0]["codec_name"] == "h264");
    assert!(ffprobe_json(&files[1])["streams"][0]["codec_name"] == "h264");
    assert_eq!(ffprobe_json(&files[0])["streams"][0]["width"], 1920);
    assert_eq!(ffprobe_json(&files[1])["streams"][0]["width"], 1280);
}

#[test]
fn two_resolution_changes_produce_three_playable_files() {
    let mut h = RealHarness::new();
    h.controller.handle(Command::Start { origin: StartOrigin::Tray });
    h.wait_for_frame();
    h.controller.handle(Command::Tick);

    h.video.change_resolution(1280, 720);
    h.wait_for_files(2);
    h.wait_for_frame();
    h.controller.handle(Command::Tick);

    h.video.change_resolution(960, 540);
    h.wait_for_files(3);
    h.wait_for_frame();

    let snapshot = h.controller.snapshot();
    let State::Recording(session) = &snapshot.state else {
        panic!("expected Recording, got {:?}", snapshot.state);
    };
    assert_eq!(session.split_index, 2);
    assert_eq!(h.osc.record_calls(), vec![true]);
    assert!(h.osc.chatbox_calls().is_empty());

    h.controller.handle(Command::Stop { origin: StopOrigin::Tray });
    let files = h.output_files();
    assert_eq!(files.len(), 3);
    for path in &files {
        assert_eq!(ffprobe_json(path)["streams"][0]["codec_name"], "h264");
    }
}

#[test]
fn blocked_change_before_first_tick_is_reported() {
    let mut h = RealHarness::new();
    h.controller.handle(Command::Start { origin: StartOrigin::Tray });
    h.wait_for_source_frame(); // deliberately do not Tick/seed yet
    let before = h.video.frame_count();

    h.video.change_resolution(1280, 720);
    h.wait_for_frame_count(before + 1); // chain observes B and blocks
    let before = h.video.frame_count();
    h.video.change_resolution(1920, 1080); // A -> B -> A before any poll
    h.wait_for_frame_count(before + 1);
    h.wait_for_files(2);
    h.wait_for_frame();

    let snapshot = h.controller.snapshot();
    let State::Recording(session) = &snapshot.state else {
        panic!("expected Recording, got {:?}", snapshot.state);
    };
    assert_eq!(session.split_index, 1);
    assert_eq!(h.osc.record_calls(), vec![true]);
    assert!(h.osc.chatbox_calls().is_empty());

    h.controller.handle(Command::Stop { origin: StopOrigin::Tray });
    let files = h.output_files();
    assert_eq!(files.len(), 2);
    assert_eq!(ffprobe_json(&files[0])["streams"][0]["width"], 1920);
    assert_eq!(ffprobe_json(&files[1])["streams"][0]["width"], 1920);
}

#[test]
fn clustered_changes_use_the_latest_resolution() {
    let mut h = RealHarness::new();
    h.controller.handle(Command::Start { origin: StartOrigin::Tray });
    h.wait_for_source_frame(); // no Tick before the clustered changes
    let before = h.video.frame_count();

    h.video.change_resolution(1280, 720);
    h.wait_for_frame_count(before + 1);
    let before = h.video.frame_count();
    h.video.change_resolution(960, 540);
    h.wait_for_frame_count(before + 1);
    h.wait_for_files(2);
    h.wait_for_frame();

    let snapshot = h.controller.snapshot();
    let State::Recording(session) = &snapshot.state else {
        panic!("expected Recording, got {:?}", snapshot.state);
    };
    assert_eq!(session.split_index, 1);
    assert_eq!(h.osc.record_calls(), vec![true]);
    assert!(h.osc.chatbox_calls().is_empty());

    h.controller.handle(Command::Stop { origin: StopOrigin::Tray });
    let files = h.output_files();
    assert_eq!(files.len(), 2);
    assert_eq!(ffprobe_json(&files[0])["streams"][0]["width"], 1920);
    assert_eq!(ffprobe_json(&files[1])["streams"][0]["width"], 960);
}
```

`RealHarness` helpers:
- `output_files()` scans the output directory for `.mp4` and sorts by filename.
- `wait_for_source_frame()` sleeps 50ms until `video.frame_count() > 0` or 5s, without calling `Tick`; used to test the blocked state before the first poll.
- `wait_for_frame_count(target)` sleeps 50ms until `video.frame_count() >= target` or 5s, without calling `Tick`; used to let the caps probe observe a change while the engine is still un-polled.
- `wait_for_frame()` loops `Tick` every 50ms until `video.frame_count() > 0` or 5s. `build_src` resets the current-source counter, so this also waits for the new source after a split.
- `wait_for_files(n)` loops `Tick` every 50ms until `output_files().len() >= n` or 15s; panic with the state and current files on timeout.
- `wait_for_frame` / `wait_for_files` call `controller.handle(Command::Tick)` so the controller processes `ResolutionChanged`.
- The harness calls `vrc_gstpipe::init()` before constructing the engine/sources.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-app --test controller_split -- --test-threads=1`
Expected: FAIL (no split / second file timeout).

- [ ] **Step 3: Implement**

- `video.rs`: add the `resolution`/`blocked` fields; update `attach_frame_probe` to parse `pad.current_caps()` width/height on `PadProbeType::BUFFER`. Return `GstPadProbeReturn::Drop` while blocked and on the first buffer of a changed resolution; update `resolution` to the latest caps even while blocked; update `last_frame` only when the buffer is accepted. Keep the existing h264 caps and conversion logic unchanged.
- `engine.rs`: `build_candidate`/`build_and_play` return the `VideoChain` resolution and blocked Arcs; store both on `ActivePipeline` with `last_resolution` and `blocked_reported`. On poll: seed the first unblocked resolution silently; if blocked and either the value changed or it has not been reported for this blocked state, emit `ResolutionChanged` and set `blocked_reported`; a later change while blocked emits the newest value. New pipelines start unblocked with `blocked_reported = false`. `split` captures the old `split_index`, calls `stop(StopReason::ResolutionSplit)`, calls `start(req)`, sets the new session's `split_index` and the active pipeline's session to old + 1.
- `controller.rs`: add `video_info: Option<VideoInputInfo>` and `encoders: Vec<ResolvedEncoder>`; set them on a successful start, clear them on start failure/stop. In `tick`, handle `ResolutionChanged` after `EngineEvent::Error`: call a `split_resolution(width, height)` helper. The helper builds the new request as described, calls `engine.split`, and on success updates the state without OSC/chatbox effects. On preparation failure, stop the old recording with `StopOrigin::Auto(StopReason::ResolutionSplit)` (discard those effects) and use `fail_start`; on `engine.split` failure, use `fail_start` directly because the engine has already stopped/finalized the old file.
- `fake.rs`: implement the resolution-changeable live source described in Interfaces. Keep the existing `set_missing` behavior and `build_src` signature. The fake's capsfilter must be stored behind `Arc<Mutex<Option<gst::Element>>>` so `change_resolution` can update a running source. `build_src` replaces the current frame counter with a fresh `Arc<AtomicU64>`; the probe holds that Arc, and `frame_count()` reads the current one. Also expose `change_resolution(width, height)` and `frame_count() -> u64`.
- Keep the split test's config `osc.chatbox = false`; the split path itself must not emit chatbox or OSC changes.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-app --test controller_split -- --test-threads=1`
Expected: PASS (4 tests: 2/3-file splits plus blocked-before-first-tick and latest-resolution clusters).

Run: `cargo test -p vrc-app --test controller_start_stop -- --test-threads=1`
Expected: PASS (15 existing tests).

Run: `cargo test -p vrc-gstpipe`
Expected: PASS (video/engine tests unchanged).

Run: `cargo fmt --check`
Expected: PASS.

Run: `cargo clippy -p vrc-gstpipe -p vrc-app -p vrc-test-support --all-targets -- -D warnings`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/gstpipe/src/video.rs crates/gstpipe/src/engine.rs crates/app/src/controller.rs crates/test-support/src/fake.rs crates/app/tests/controller_split.rs
git commit -m "feat: split recording on input resolution changes"
```

---
### Task 20: Linux microphone audio input

**Files:**
- Create: `crates/platform-linux/src/audio.rs`
- Modify: `crates/platform-linux/src/lib.rs`
- Test: `crates/platform-linux/src/audio.rs`

**Interfaces:**
- Produces: `AudioDevice { id: String, name: String, is_default: bool }`.
- Produces: `list_input_devices() -> Result<Vec<AudioDevice>, PlatformError>` using `gst::DeviceMonitor` with the `Audio/Source` class.
  - `id` is the device's `node.name` property (the value `pulsesrc device=` accepts through PipeWire-Pulse); fall back to `display_name()` when absent.
  - `name` is `display_name()`.
  - `is_default` is the boolean `is-default` property, false when absent.
  - Sort defaults first, then by name for stable UI output.
- Produces: `LinuxMicInput` (unit struct) implementing `vrc_platform::audio::AudioInput`.
- Produces: `build_mic_source(device: &str) -> Result<gst::Element, StartError>` using `pulsesrc`; set `device` only when `device != "auto"`; no property change for auto.
- `probe`:
  - For a named source, list devices and require an exact `id` match; otherwise return `StartError::AudioUnavailable` with the device id.
  - For `auto`, run a short live pipeline `pulsesrc num-buffers=1 ! fakesink sync=false` with a 5s timeout; EOS -> available, error/timeout -> `AudioUnavailable`. If `pulsesrc` is missing, return `AudioUnavailable`.
  - `AudioProbe { available: true, description }` on success; the description is the selected device name or "PulseAudio default microphone".
- `build_src` returns `AudioSourceSpec { element, volume_db: cfg.volume_db, enabled: cfg.enabled, name: "mic", handle: None }`.
- The controller still uses `FakeAudioInput` in its tests; Task 24 wires `LinuxMicInput` into the app.

- [ ] **Step 1: Write the failing tests**

`crates/platform-linux/src/audio.rs`:

```rust
#[test]
fn auto_device_builds_default_pulsesrc() {
    if gst::ElementFactory::find("pulsesrc").is_none() {
        return;
    }
    let el = build_mic_source("auto").unwrap();
    assert_eq!(el.factory().unwrap().name(), "pulsesrc");
    assert_eq!(el.property::<Option<String>>("device"), None);
}

#[test]
fn named_device_is_passed_through() {
    if gst::ElementFactory::find("pulsesrc").is_none() {
        return;
    }
    let el = build_mic_source("alsa_input.usb-mic").unwrap();
    assert_eq!(el.property::<String>("device"), "alsa_input.usb-mic");
}

#[test]
fn build_src_returns_mic_spec_with_volume_and_label() {
    if gst::ElementFactory::find("pulsesrc").is_none() {
        return;
    }
    let cfg = AudioSourceConfig {
        enabled: true,
        source: "auto".into(),
        volume_db: -6.0,
    };
    let spec = LinuxMicInput.build_src(&cfg).unwrap();
    assert_eq!(spec.element.factory().unwrap().name(), "pulsesrc");
    assert_eq!(spec.volume_db, -6.0);
    assert!(spec.enabled);
    assert_eq!(spec.name, "mic");
}

#[test]
fn probe_auto_never_panics_without_an_audio_server() {
    if gst::ElementFactory::find("pulsesrc").is_none() {
        return;
    }
    let cfg = AudioSourceConfig {
        enabled: true,
        source: "auto".into(),
        volume_db: 0.0,
    };
    let result = LinuxMicInput.probe(&cfg);
    assert!(result.is_ok() || matches!(result, Err(StartError::AudioUnavailable(_))));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-platform-linux audio::tests`
Expected: FAIL (module/functions do not exist).

- [ ] **Step 3: Implement**

- `list_input_devices`: create `gst::DeviceMonitor`, add an `Audio/Source` filter, `start()`, collect `monitor.devices()`, map properties, sort defaults first then name, `stop()`.
- `LinuxMicInput::probe` and `build_mic_source` as described. Map monitor/start errors to `PlatformError::Io(std::io::Error::other(...))`; map `pulsesrc` errors to `StartError::AudioUnavailable`.
- For `auto`, use a 5s `gst::ClockTime`; wait for `EOS` or `ERROR`; set the probe pipeline to NULL in all paths.
- `lib.rs`: add `pub mod audio;` and re-export `AudioDevice`, `LinuxMicInput`, `build_mic_source`, `list_input_devices`.
- Use the existing `vrc_platform::audio` types; do not change their contracts. SPDX header; comments and test names English.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-platform-linux audio::tests`
Expected: PASS (device tests; probe may be skipped or unavailable on a headless runner).

Run: `cargo test -p vrc-platform-linux`
Expected: PASS (existing tests unchanged).

Run: `cargo fmt --check`
Expected: PASS.

Run: `cargo clippy -p vrc-platform-linux --all-targets -- -D warnings`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/platform-linux/src/audio.rs crates/platform-linux/src/lib.rs
git commit -m "feat: add Linux microphone input"
```

---
### Task 21: Linux VRChat app audio capture via PipeWire virtual sink

**Files:**
- Create: `crates/platform-linux/src/vrchat_audio.rs`
- Modify: `crates/platform-linux/src/lib.rs`
- Test: `crates/platform-linux/src/vrchat_audio.rs` (unit tests for matching)
- Test: `crates/platform-linux/tests/vrchat_audio_pw.rs` (`#[ignore]` integration)

**Interfaces:**
- Produces: `VrchatAudioNode { node_id: u32, client_id: u32, name: String, app: String }`.
- Produces: `parse_playback_nodes(json: &str) -> Vec<VrchatAudioNode>`.
- Produces: `select_vrchat_node(&[VrchatAudioNode]) -> Option<&VrchatAudioNode>` (match `VRChat` / `VRChat.exe`, case-insensitive).
- Produces: `LinuxVrchatInput` implementing `AudioInput`; `probe` discovers nodes; `build_src` creates a `PipeWireAppCapture` handle and an `appsrc`.
- Produces: `PipeWireAppCapture::start(node: VrchatAudioNode, tx: appsrc) -> Result<PipeWireAppCapture, StartError>`; `Drop` destroys the virtual sink/links and stops the stream.

- [ ] **Step 1: Write the failing unit tests**

```rust
#[test]
fn parses_vrchat_playback_node() {
    let json = include_str!("../tests/fixtures/pw_dump_audio.json");
    let nodes = parse_playback_nodes(json);
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].node_id, 77);
    assert_eq!(nodes[0].app, "VRChat.exe");
}

#[test]
fn selects_vrchat_over_other_apps() {
    let nodes = vec![
        VrchatAudioNode { node_id: 1, client_id: 10, name: "Firefox".into(), app: "firefox".into() },
        VrchatAudioNode { node_id: 2, client_id: 11, name: "VRChat".into(), app: "VRChat.exe".into() },
    ];
    assert_eq!(select_vrchat_node(&nodes).unwrap().node_id, 2);
}

#[test]
fn no_vrchat_node_means_unavailable() {
    let nodes = vec![VrchatAudioNode { node_id: 1, client_id: 10, name: "Firefox".into(), app: "firefox".into() }];
    assert!(select_vrchat_node(&nodes).is_none());
}
```

`fixtures/pw_dump_audio.json`: a `pw-dump` array with a `PipeWire:Interface:Node` object:
```json
{
  "id": 77,
  "type": "PipeWire:Interface:Node",
  "info": {
    "props": {
      "media.class": "Stream/Output/Audio",
      "node.name": "VRChat",
      "application.name": "VRChat",
      "application.process.binary": "VRChat.exe"
    }
  }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-platform-linux vrchat_audio::tests`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `parse_playback_nodes`: same `pw-dump` JSON, select `media.class == "Stream/Output/Audio"`, read `application.name` / `application.process.binary`, `node.name`, `id`, `client.id` (if present). If `client.id` absent, 0.
- `select_vrchat_node`: match app/name containing `vrchat` (case-insensitive); prefer exact `VRChat.exe`.
- `LinuxVrchatInput::probe`: run `pw-dump`, select; if none -> `AudioUnavailable("VRChat")`. Return `AudioProbe { available: true, description }`.
- `build_src`:
  - Create an `appsrc` with caps `audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved`, `is-live=true`, `format=time`, `block=true`.
  - Start a `PipeWireAppCapture` that:
    1. Connects to PipeWire (`pipewire::init`, `MainLoop`, `Context`, `Core`).
    2. Enumerates nodes/clients (or uses the node id from probe; re-validate).
    3. Creates a virtual sink `Audio/Sink/Internal` with `audio.position=[FL,FR]`, `node.virtual=true`, `node.name=vrc-stream-recorder-capture`.
    4. Links the VRChat playback node's output ports to the virtual sink input ports via `pw_core_create_link`/`pw_link` proxy.
    5. Creates a capture `pw_stream` from the virtual sink monitor (`stream.capture.sink=true`, `target.object=<sink id>`), format F32LE 48k stereo.
    6. On process callback, copies the `spa_buffer` data into a `gst::Buffer` with PTS = sample count * 1e9 / 48000, pushes to appsrc.
  - Return `AudioSourceSpec { element: appsrc, volume_db: cfg.volume_db, enabled: cfg.enabled, name: "vrchat", handle: Some(Box::new(capture)) }`.
  - If the VRChat node disappears or the PipeWire stream errors, end the appsrc stream with EOS/error; the engine bus reports it and the controller auto-stops with `AudioLost`.
  - Because the `pipewire` crate API is low-level, isolate it behind a `PipeWireCapture` struct; the unit tests only cover parsing/selection. The integration test is `#[ignore]`.
- Integration test (`#[ignore]`):
  - Check `pw-play` and `pw-dump` exist; spawn `pw-play` on a generated 440 Hz WAV loop for 3s with `PIPEWIRE_PROPS`/`application.name=VRChat`? `pw-play` sets app name `pw-play`, not VRChat. For testing, the `LinuxVrchatInput` can accept a target app override (`VRChatApp::Name("pw-play")`) via a test-only constructor; or set `PW_KEY_APP_NAME=VRChat` env for `pw-play`. Add `LinuxVrchatInput::for_test_app(app: String)`.
  - Start capture, run 2s, check appsrc produced buffers (use a fakesink? The test can build an audio chain and mux a file, then ffprobe).
  - This test requires a running PipeWire session; skip on CI unless `PIPEWIRE_TEST=1`.
- Add `pipewire = "0.10"` and `pipewire-sys`? The `pipewire` crate re-exports sys. Use `pipewire = "0.10"`.
- `PipeWireAppCapture` must be `Send` and drop cleanly; it owns the main loop thread. Use a channel to stop; `Drop` sends quit and joins.

> **Controller correction (2026-12-09, validated locally with PipeWire 1.6.9 and pipewire 0.10.1):** create the virtual sink with `core.create_object::<pw::node::Node>("adapter", &properties!{ "factory.name" => "support.null-audio-sink", ... })`, not with the SPA factory name directly, and take the server node id from the proxy's `bound` callback. Links are `link-factory` objects using **global port ids** (`link.output.port` / `link.input.port`), matched by `audio.channel`; connect the capture stream with `stream.connect(Direction::Input, Some(sink_id), ...)` and `stream.capture.sink=true`. `appsrc` may still be in NULL/READY when the first PipeWire callbacks arrive; wait briefly for PAUSED or tolerate startup `Flushing` instead of failing. See `task-21-notes.md` in the SDD workspace for the validated sequence and appsrc details.

- [ ] **Step 4: Run unit tests**

Run: `cargo test -p vrc-platform-linux vrchat_audio::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/platform-linux/src/vrchat_audio.rs crates/platform-linux/tests crates/platform-linux/Cargo.toml crates/platform-linux/src/lib.rs
git commit -m "feat: capture VRChat app audio through a PipeWire virtual sink"
```

---

### Task 22: Linux tray and notifications

**Files:**
- Create: `crates/platform/src/tray.rs`
- Modify: `crates/platform/src/lib.rs`
- Create: `crates/platform-linux/src/tray.rs`
- Create: `crates/platform-linux/src/notify.rs`
- Modify: `crates/platform-linux/src/lib.rs`
- Modify: `crates/platform-linux/Cargo.toml`
- Modify: `crates/core/locales/ja.toml`, `crates/core/locales/en.toml`
- Test: `crates/platform/src/tray.rs` (model tests)
- Test: `crates/platform-linux/src/notify.rs` (text formatting tests)

**Interfaces:**
- Produces in `vrc-platform::tray`: `TrayState { Idle, Recording, Error }`, `TrayLabels`, `TrayModel`, `TrayCommand { Start, Stop, OpenSettings, OpenFolder, CheckUpdate, Quit }`, and `TrayBackend::set_model(&self, model: TrayModel)`.
- Produces: `LinuxTray::new(model: Arc<Mutex<TrayModel>>, tx: crossbeam_channel::Sender<TrayCommand>) -> Result<LinuxTray, PlatformError>`; `LinuxTray` implements `TrayBackend`.
- Produces: `LinuxNotifier::new(i18n: Arc<RwLock<I18n>>)` implementing `Notifier` using `notify-rust`.
- `vrc-platform-linux` re-exports the shared tray types for convenience.

- [ ] **Step 1: Write the failing model tests**

```rust
#[test]
fn menu_enables_start_when_idle_and_stop_when_recording() {
    let idle = TrayModel::idle("待機中");
    assert!(idle.can_start);
    assert!(!idle.can_stop);
    assert_eq!(idle.state, TrayState::Idle);
    let rec = TrayModel::recording("録画中", "00:01:23");
    assert!(!rec.can_start);
    assert!(rec.can_stop);
    assert_eq!(rec.state, TrayState::Recording);
    assert_eq!(rec.recording_time.as_deref(), Some("00:01:23"));
}

#[test]
fn error_and_update_states_are_representable() {
    let err = TrayModel::error("エラー");
    assert_eq!(err.state, TrayState::Error);
    assert!(err.can_start);
    assert!(!err.can_stop);
    let updated = TrayModel::idle("待機中").with_update_label("更新あり");
    assert_eq!(updated.update_label.as_deref(), Some("更新あり"));
}

#[test]
fn notification_summary_is_localized_and_short() {
    let n = Notification::InputLost;
    assert_eq!(n.summary_key(), "notify.input_lost");
    assert!(n.summary_key().starts_with("notify."));
}
```

Move the pure `TrayModel` tests to `crates/platform/src/tray.rs`; add the notification text test to `crates/platform-linux/src/notify.rs`. `TrayModel` gains a `TrayLabels` field with English defaults; menu labels come from `labels` and must follow the UI language.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-platform tray::tests` and `cargo test -p vrc-platform-linux notify::tests`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `TrayModel` pure struct in `vrc-platform::tray`; `idle`, `recording`, `error` constructors set `state`/flags and use `TrayLabels::default()`; `with_labels` and `with_update_label` cover localization/update. The extra `state` and `labels` fields are required for the three icon states and a localized menu.
- Add missing locale keys in both languages: `tray.check_update` and `tray.update_available` (keep the files tidy/sorted with the existing tray keys).
- `LinuxTray` uses `ksni`:
  - `impl ksni::Tray for LinuxTrayHandle` with `icon_name`, `title`, tooltip, menu, and `activate`.
  - Menu items: `StandardItem` for start/stop/settings/open folder/check update/quit; labels from `TrayModel.labels`, `enabled` from the model, `activate` sends `TrayCommand` over `crossbeam_channel` (non-blocking). Add separators where useful.
  - `ksni = { version = "0.3", default-features = false, features = ["blocking"] }` plus `crossbeam-channel.workspace = true`; spawn the service with `ksni::blocking::TrayMethods::spawn()`. Do not pull Tokio.
  - `LinuxTray` stores the shared model and `ksni::blocking::Handle<LinuxTrayHandle>`; `TrayBackend::set_model` replaces the model and calls `handle.update(|_| {})` so the tray redraws. Drop calls `handle.shutdown().wait()`.
  - Icon: generate 16x16 and 32x32 ARGB32 pixmaps from `TrayState` (gray idle, red recording, amber error); no image-decoding dependency. Keep `icon_name = "vrc-stream-recorder"` for packaged theme icons.
- `LinuxNotifier` in `crates/platform-linux/src/notify.rs`:
  - `new(i18n: Arc<RwLock<I18n>>)`.
  - Extract `notification_text(i18n, &Notification) -> (summary, body)` and test it. Use `t(summary_key())`; for `DiskLow { available_gb }` use `tf("notify.disk_low", &[("gb", ...)])` because the string contains `{gb}`. Body is the detail string for `StartFailed`/`FinalizeFailed`/`Other`, empty for `InputLost`/`DiskLow`.
  - `notify-rust::Notification::new().appname("VRC Stream Recorder").summary(...).body(...).show()`; ignore a missing notification daemon/D-Bus error. Never panic; no log file.
- Test `Notification::summary_key` and `notification_text` only; actual DBus/SNI is a manual check.
- `TrayBackend` trait in `vrc-platform::tray`: `fn set_model(&self, model: TrayModel)`. `LinuxTray` implements it.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-platform tray::tests` and `cargo test -p vrc-platform-linux notify::tests`
Expected: PASS. Then run `cargo test -p vrc-platform-linux` and `cargo fmt --check`.

- [ ] **Step 5: Commit**

```bash
git add crates/platform/src/tray.rs crates/platform/src/lib.rs \
  crates/platform-linux/src/tray.rs crates/platform-linux/src/notify.rs \
  crates/platform-linux/src/lib.rs crates/platform-linux/Cargo.toml \
  crates/core/locales/ja.toml crates/core/locales/en.toml Cargo.lock
git commit -m "feat: add ksni tray and desktop notifications"
```

---

### Task 23: egui settings window with i18n and recording-state controls

**Files:**
- Create: `crates/ui/Cargo.toml`
- Create: `crates/ui/src/lib.rs`
- Create: `crates/ui/src/app.rs`
- Create: `crates/ui/src/model.rs`
- Create: `crates/ui/src/theme.rs`
- Create: `crates/ui/assets/fonts/NotoSansJP-VF.ttf`
- Create: `crates/ui/assets/fonts/OFL.txt`
- Test: `crates/ui/src/model.rs`

**Interfaces:**
- Produces: `SettingsModel { draft: Config, errors: Vec<ConfigFieldError>, recording: bool, state_label: String, resolved_path: Option<ResolvedPath>, diagnostics: String, update: Option<String> }`.
- Produces: `SettingsModel::is_pipeline_field_enabled(&self, field: Field) -> bool`; `Field` enum: `OutputDir`, `FilenameTemplate`, `Fps`, `ResolutionCap`, `ColorRange`, `Bitrate`, `Encoder`, `AudioEnabled`, `AudioSources`, `Volumes`, `TrackLayout`, `OscEnabled`, `OscPorts`, `OscParams`, `Chatbox`, `DiskThreshold`, `Autostart`, `AutoUpdate`, `Language`.
- Produces: `SettingsApp::new(cc: &eframe::CreationContext, deps: UiDeps) -> SettingsApp` (default-config compatibility); `SettingsApp::new_with_config(cc, deps, config)` is the shell entry point; `impl eframe::App`.
- Produces: `UiAction { Start, Stop, SaveConfig(Config), CheckUpdate, ApplyUpdate, OpenFolder, Close }`.
- Produces: `UiDeps { snapshot: Arc<RwLock<AppSnapshot>>, actions: crossbeam_channel::Sender<UiAction>, i18n: Arc<RwLock<I18n>>, focus_requested: Arc<AtomicBool>, context: Arc<Mutex<Option<egui::Context>>>, diagnostics: Arc<vrc_diagnostics::Diagnostics> }`.
- Produces: `run_settings(deps: UiDeps) -> Result<(), eframe::Error>` (default-config compatibility) and `run_settings_with_config(deps, config)` (shell entry point).

> **Controller corrections (2026-12-09):** use `eframe = "0.32"` (0.32.3 is the latest version compatible with the Rust 1.85 workspace MSRV; 0.38 needs a newer compiler). The plan's Noto download URL is dead; use the Google Fonts variable TTF URL in the updated download block below. Native eframe needs X11/Wayland/OpenGL development packages in CI (`libxkbcommon-dev`, `libwayland-dev`, `libx11-dev`, `libxkbcommon-x11-dev`, `libgl1-mesa-dev`, `libegl1-mesa-dev`, `libxcursor-dev`, `libxrandr-dev`, `libxi-dev`). `UiDeps` carries a focus flag and the egui context so Task 24 can focus an already-open window. See `task-23-notes.md` for the exact egui 0.32 font API.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn pipeline_fields_are_disabled_while_recording() {
    let mut m = SettingsModel::new(Config::default(), false);
    assert!(m.is_pipeline_field_enabled(Field::Fps));
    m.set_recording(true);
    assert!(!m.is_pipeline_field_enabled(Field::Fps));
    assert!(!m.is_pipeline_field_enabled(Field::Encoder));
    assert!(m.is_pipeline_field_enabled(Field::DiskThreshold));
    assert!(m.is_pipeline_field_enabled(Field::Language));
}

#[test]
fn invalid_draft_cannot_be_saved() {
    let mut m = SettingsModel::new(Config::default(), false);
    m.draft.osc.listen_port = 9000;
    m.validate();
    assert!(!m.can_save());
    assert!(m.errors.iter().any(|e| e.field == "osc.listen_port"));
}

#[test]
fn language_switch_updates_i18n() {
    let i18n = Arc::new(RwLock::new(I18n::new(Language::En)));
    i18n.write().unwrap().set_language(Language::Ja);
    assert_eq!(i18n.read().unwrap().t("tray.idle"), "待機中");
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-ui model::tests`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `SettingsModel` holds draft config, last saved config, errors, recording flag, snapshot fields.
- UI labels are localized through `I18n`: add a `settings.*` block to both locale files for tabs, buttons, field labels, auto/manual choices, diagnostics, and language choices. Do not hardcode Japanese; use `i18n.t`/`tf` for every visible label.
- `crates/ui` dependencies: `eframe = "0.32"`, `vrc-core` (for `Config`, `AppSnapshot`, `ResolvedPath`, and `I18n`), `vrc-diagnostics`, `log`, `crossbeam-channel`, `sys-locale`, and `chrono` if needed. Do **not** depend on `vrc-app`; Task 24 adds `vrc-app -> vrc-ui`, so the reverse would be a cycle. Import `AppSnapshot` from `vrc_core::state`. Use `eframe::egui`; do not add a separate `egui` dependency. Resolve `Auto` language with `Language::resolve(..., sys_locale::get_locale().as_deref())`.
- `SettingsApp::new` installs the included Noto Sans JP font in both proportional and monospace families, as shown in `task-23-notes.md`. The shell must call `new_with_config` / `run_settings_with_config` with the loaded `Config`; the bare variants are default-config-only compatibility shims.
- `UiDeps.diagnostics` is the same `Arc<vrc_diagnostics::Diagnostics>` installed by `init_logging`; the diagnostics tab renders the ring-buffer text and copies the same string.
- `SettingsApp` stores the egui context in `UiDeps.context` and checks `UiDeps.focus_requested`, calling `ViewportCommand::Focus` when set.
- `validate` calls `draft.validate()` and stores errors.
- `can_save` = no errors && draft != last_saved.
- `save` sends `UiAction::SaveConfig(draft.clone())` and updates last_saved.
- `is_pipeline_field_enabled`: false for `Fps`, `ResolutionCap`, `ColorRange`, `Bitrate`, `Encoder`, `AudioSources`, `Volumes`, `TrackLayout` while recording; true for `OutputDir`, `FilenameTemplate`, `AudioEnabled`, `Osc`, `DiskThreshold`, `Autostart`, `AutoUpdate`, `Language`, `Chatbox`.
- UI:
  - `eframe::App::update` builds a central panel with a header (state badge, elapsed, start/stop), tabs (出力 / 音声 / OSC / システム / 診断), and a footer (保存 / 閉じる).
  - 出力タブ: 保存先、ファイル名テンプレート、fps、解像度上限、色レンジ、ビットレート自動/手動+Mbps、エンコーダ自動/手動。
  - 音声タブ: VRChat 音声有効/無効、マイク有効/無効、各ソース、各音量 dB、トラック構成 1/2/3。
  - OSC タブ: 有効/無効、VRChat 受信ポート (9000)、VRChat 送信ポート (9001)、3 パラメータ名、チャットボックス。
  - システムタブ: 空き容量閾値 GB、自動起動、自動更新、言語。
  - 診断タブ: 現在の状態、エンコード経路、CPU フォールバック、リングバッファ、コピー。
  - Use `egui::ComboBox` for enums, `DragValue` for numbers, `TextEdit` for paths/templates, `Slider` for volumes.
  - Disable fields with `ui.add_enabled(enabled, widget)`.
  - Diagnostics tab: read-only multiline + copy button (`ui.ctx().copy_text`).
  - Language selector: Auto/日本語/English; update `I18n`.
  - Theme: dark neutral, accent color teal/blue; compact spacing.
  - Font: `include_bytes!` Noto Sans JP, add to `FontDefinitions` proportional and monospace fallbacks.
  - Window: 900x700, min 760x560; title `VRC Stream Recorder`.
- Download the font:
```bash
mkdir -p crates/ui/assets/fonts
curl -L -o crates/ui/assets/fonts/NotoSansJP-VF.ttf \
  'https://github.com/google/fonts/raw/main/ofl/notosansjp/NotoSansJP%5Bwght%5D.ttf'
curl -L -o crates/ui/assets/fonts/OFL.txt \
  https://raw.githubusercontent.com/google/fonts/main/ofl/notosansjp/OFL.txt
```
The OFL URL and the variable TTF both resolve; the older Noto CJK OTF URL in the original plan returns 404. Commit the font and `OFL.txt`.
- `run_settings` uses `eframe::run_native` with `NativeOptions { viewport: ViewportBuilder::default().with_inner_size([900.0,700.0]).with_min_inner_size([760.0,560.0]), ..Default::default() }`.
- UI tests are model-level; no screenshot tests.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-ui model::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/ui Cargo.toml
git commit -m "feat: add egui settings window with Japanese/English UI"
```

---

### Task 24: App shell, main-thread event loop, single instance, and tray wiring

**Files:**
- Modify: `crates/app/src/main.rs`
- Create: `crates/app/src/shell.rs`
- Create: `crates/app/src/platform_linux.rs`
- Modify: `crates/app/Cargo.toml`
- Test: `crates/app/tests/app_shell.rs`

**Interfaces:**
- Produces: `Shell::new(config, paths, ipc, controller_tx, snapshot, tray_rx, effects_rx) -> Shell`; `Shell::run() -> ExitCode`.
- Produces: `AppArgs { autostart: bool, check: bool, test_source: bool, debug: bool }` parsed by `clap` or manual `std::env::args`.
- Produces: `spawn_controller(controller: Controller, commands: Receiver<Command>, effects: Sender<ShellEvent>, snapshot: Arc<RwLock<AppSnapshot>>) -> JoinHandle<()>`.
- Produces: `ShellEvent { Effects(Vec<SideEffect>), Snapshot(AppSnapshot) }`.
- Produces: `platform_linux::build_platform(paths, config) -> ControllerDeps` (uses `PipeWireVideoInput<SystemCommandRunner>`, `LinuxMicInput`, `LinuxVrchatInput`, `GstEngine`, `SystemClock`, `RealDiskSpace`).

> **Controller corrections (2026-12-09):** the controller runs on a worker thread and must send both its `SideEffect`s and updated `AppSnapshot` through the `ShellEvent` channel; the plan's bare `spawn_controller` could not deliver effects. Use `vrc_ui::run_settings_with_config(deps, config)` (never the default-config `run_settings`) and give `UiDeps` the shared `Arc<vrc_diagnostics::Diagnostics>`. `vrc-ui` carries the egui context/focus hook; `LinuxTray::new` failure is non-fatal. See `task-24-notes.md` for the UI-action bridge and queueing behavior while the window blocks the main thread.

- [ ] **Step 1: Write the failing tests**

`app_shell.rs` tests argument parsing and shell state transitions without opening a window:
```rust
#[test]
fn parses_autostart_flag() {
    let args = AppArgs::parse_from(["vrc-stream-recorder", "--autostart"]).unwrap();
    assert!(args.autostart);
}

#[test]
fn first_run_without_config_opens_settings() {
    let dir = tempfile::tempdir().unwrap();
    let shell = Shell::for_test(dir.path(), false);
    assert!(shell.should_open_settings_on_start());
}

#[test]
fn autostart_never_opens_settings_on_first_run() {
    let dir = tempfile::tempdir().unwrap();
    let shell = Shell::for_test(dir.path(), true);
    assert!(!shell.should_open_settings_on_start());
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-app --test app_shell`
Expected: FAIL.

- [ ] **Step 3: Implement**

- `main`:
  1. Parse args.
  2. Gate platform modules: `#[cfg(target_os = "linux")] mod platform_linux;` and `#[cfg(windows)] mod platform_windows;`. Plan 1 only builds `platform_linux`; Plan 2 adds the Windows module.
  4. `gstpipe::init()`.
  5. `Diagnostics::new(2000)`, `init_logging(diag.clone(), debug)`.
  6. `paths = LinuxPaths::from_env()`.
  7. `Config::load_or_default(paths.config_file())`; log errors.
  8. `i18n = I18n::new(Language::resolve(config.system.language, sys_locale::get_locale().as_deref()))`.
  9. Single instance: `IpcListener::bind(paths.runtime_dir().join("vrc-stream-recorder.sock"))`; if `AlreadyRunning`, `send_message(ShowSettings)` and exit; else spawn a listener thread that sets the focus flag and sends `Command::ShowSettings` to the controller.
  10. If `--check`: run `gstpipe::check(Platform::Linux)`, print report, exit.
  11. Build platform deps, notifier, tray, and controller; spawn the controller thread with both command and `ShellEvent` channels.
  12. Build shell; if first run and not autostart, open settings; otherwise wait for commands.
- `Shell::run` main thread:
  - Loop on `crossbeam_channel::select!` for `ShellEvent` and `TrayCommand`.
  - `ShellEvent::Effects` applies `Notify` -> shell notifier, `OscRecord`/`Chatbox` -> no-op until Task 25, `ShowSettings` -> `run_settings_with_config`, `OpenFolder` -> `paths.open_folder`, `Quit` -> exit loop; `SnapshotChanged` can be ignored because `Snapshot` follows.
  - `ShellEvent::Snapshot` updates the tray model (`TrayBackend::set_model`) in the shell/worker thread; build labels with `tray_labels(&i18n)` and state/elapsed from the snapshot.
  - While the settings window is open, `run_settings_with_config` blocks the shell; UI actions are handled by a small bridge thread that maps `UiAction` to controller `Command`s, so Start/Stop/Save work without the shell. Queued `ShellEvent`s are applied after the window closes; focus requests use `UiDeps.focus_requested`.
  - `TrayCommand` maps to `Command` with `Tray` origin; `OpenSettings` also sets the focus flag. `LinuxTray::new` failure is non-fatal.
  - Periodic `Command::Tick` every 250ms from a dedicated thread.
- `--check` prints the report and exits; no tray/window.
- `--test-source` uses the `test-source` feature (TestVideoInput and a test audio input); gate it.
- `--debug` sets diagnostics debug and preserves `GST_DEBUG`; log no file.
- `LinuxAutostart`: apply `config.system.autostart` at startup; after the settings window closes, reload the config and re-apply autostart so UI changes take effect.
- Build `UiDeps` with snapshot, crossbeam action sender, shared I18n, focus flag, context slot, and the same `Arc<Diagnostics>` installed by `init_logging`.
- `build_platform` uses `PipeWireVideoInput::new(SystemCommandRunner)`, `LinuxMicInput`, `LinuxVrchatInput::new`, `GstEngine::new`, `SystemClock`, `RealDiskSpace`; the controller's notifier/OSC dependencies may be no-ops because the shell applies effects. The shell owns the real `LinuxNotifier` and (Task 25) OSC service.
- `--check` prints:
```
GStreamer: 1.28.8
Missing: [...]
Encoders: [...]
AAC: aacenc
PipeWire video: <node or none>
PulseAudio mic: <device or none>
```
- Log no file.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-app --test app_shell`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app Cargo.toml Cargo.lock .github/workflows/ci.yml
git commit -m "feat: wire app shell, tray, IPC, and settings window"
```

---

### Task 25: OSC service with edge detection, initial grace, and chatbox

**Files:**
- Create: `crates/osc/Cargo.toml`
- Create: `crates/osc/src/lib.rs`
- Modify: `crates/app/src/controller.rs`
- Modify: `crates/app/src/commands.rs`
- Modify: `crates/app/src/shell.rs`
- Modify: `crates/app/src/main.rs`
- Modify: `crates/app/Cargo.toml`, `Cargo.toml`, `Cargo.lock`
- Test: `crates/osc/src/lib.rs`
- Test: `crates/app/tests/controller_osc.rs`

**Interfaces:**
- Produces: `vrc_osc::OscEvent { Record(bool), Mic(bool), VrchatAudio(bool) }`, `OscError`, `EdgeTracker`, and `OscService`.
- Produces: `OscService::start(cfg: OscConfig, tx: crossbeam_channel::Sender<OscEvent>) -> Result<OscService, OscError>`; `set_record(&self, on: bool)`; `chatbox(&self, message: &str)`; `shutdown()`; `OscService: Send + Sync`.
- Produces: `EdgeTracker::new(grace: Duration)` and `observe(name: &str, value: bool, now: Instant) -> Option<bool>` with a 2s initial grace measured from the first observed packet and same-value suppression; defaults record=false, mic/vrchat=true.
- Produces: `Command::Osc(OscEvent)` in `vrc-app`; controller handles Record/Mic/VrchatAudio.
- `OscConfig` (from core) is consumed by `OscService`; app receives on 9001 and sends to 9000.

- [ ] **Step 1: Write the failing tests**

`crates/osc/src/lib.rs`:
```rust
#[test]
fn initial_true_during_grace_does_not_trigger() {
    let mut t = EdgeTracker::new(Duration::from_secs(2));
    let start = Instant::now();
    assert_eq!(t.observe("record", true, start), None);
    assert_eq!(t.observe("record", true, start + Duration::from_millis(500)), None);
}

#[test]
fn edge_after_grace_triggers_once() {
    let mut t = EdgeTracker::new(Duration::from_secs(2));
    let start = Instant::now();
    t.observe("record", false, start);
    assert_eq!(t.observe("record", true, start + Duration::from_secs(3)), Some(true));
    assert_eq!(t.observe("record", true, start + Duration::from_secs(4)), None);
    assert_eq!(t.observe("record", false, start + Duration::from_secs(5)), Some(false));
}
```

`controller_osc.rs`:
- Start a fake OSC receiver on an ephemeral port and send `/avatar/parameters/VRCStreamCam_Record` true; assert start; send true again; assert one start; send false; assert stop; assert outgoing write-back messages.
- Test initial true within the grace window (measured from the first packet) does not start.
- Test port conflict: bind the port first; `OscService::start` returns `OscError::Bind`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p vrc-osc && cargo test -p vrc-app --test controller_osc`
Expected: FAIL.

- [ ] **Step 3: Implement**

- Use `rosc = "0.11"` for UDP. Receiver thread binds `127.0.0.1:<listen_port>` with a short read timeout; decode `Message` and recurse into `Bundle`; parse `/avatar/parameters/<name>`; accept bool (and int 0/1); ignore malformed/unknown messages.
- Sender: `UdpSocket::bind("127.0.0.1:0")`, send to `127.0.0.1:<vrchat_input_port>` via `rosc::encoder::encode`; guard the sender with a mutex.
- `EdgeTracker`:
  - Record initial false; Mic/VRChatAudio initial true.
  - During the 2s grace window measured from the first observed packet, update last values but return None; after grace, return Some(value) only on change.
  - Same value -> None; configured parameter names are mapped to tracker keys before calling.
- Write-back: `set_record(on)` sends the configured record parameter bool; the shell applies `SideEffect::OscRecord`. Do not send if OSC disabled.
- Chatbox: send `/chatbox/input` with `[message, true, false]`; only when `cfg.chatbox`.
- `OscError` at least `Bind`, `Io`, `Encode`; port conflict returns `Bind`.
- Controller integration:
  - Add `Command::Osc(OscEvent)`; on Record(true) start from Idle/Error with `StartOrigin::Osc`; Record(false) stop from Recording with `StopOrigin::Osc`.
  - On Mic/VrchatAudio update `self.config.audio.*` as the next-recording setting; do not mutate the active plan; emit SnapshotChanged. Do not duplicate existing `OscRecord`/chatbox effects.
- App shell:
  - Create `OscService` when enabled; map its `OscEvent` channel to `Command::Osc`; apply `OscRecord`/`Chatbox` effects via the service.
  - After the settings window closes and config reloads, stop/restart the service if OSC settings changed; if the new bind fails, keep/restore the old service and notify.
  - `shutdown()` on exit; if the service failed to bind, notify and continue without OSC.
- OSC disabled: no service; no write-back.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-osc && cargo test -p vrc-app --test controller_osc -- --test-threads=1`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/osc crates/app Cargo.toml Cargo.lock
git commit -m "feat: add OSC control, state write-back, and chatbox"
```

---

### Task 26: `--check`, test-source mode, docs, and final Linux integration

**Files:**
- Modify: `crates/app/src/main.rs`
- Create: `docs/setup/linux.md`
- Create: `docs/osc.md`
- Create: `docs/acceptance.md`
- Modify: `README.md`
- Test: `crates/app/tests/end_to_end_linux.rs`

**Interfaces:**
- Produces: `--check` output contract (GStreamer version, missing elements, encoders, AAC, video/mic discovery).
- Produces: `--test-source` runs the app with `TestVideoInput` + `TestAudioInput`.
- Produces: acceptance checklist mapping to requirements §15.

- [ ] **Step 1: Write the failing end-to-end test**

```rust
#[test]
fn test_source_records_six_seconds_and_reports_state() {
    let mut h = RealHarness::new();
    let effects = h.controller.handle(Command::Start { origin: StartOrigin::Tray });
    assert!(effects.contains(&SideEffect::OscRecord(true)));
    std::thread::sleep(Duration::from_secs(6));
    h.controller.handle(Command::Tick);
    let effects = h.controller.handle(Command::Stop { origin: StopOrigin::Tray });
    assert!(effects.contains(&SideEffect::OscRecord(false)));
    let files = h.output_files();
    assert_eq!(files.len(), 1);
    let json = ffprobe_json(&files[0]);
    let streams = json["streams"].as_array().unwrap();
    assert!(streams.iter().any(|s| s["codec_type"] == "video" && s["profile"] == "High"));
    assert!(streams.iter().any(|s| s["codec_type"] == "audio" && s["codec_name"] == "aac"));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p vrc-app --test end_to_end_linux -- --test-threads=1`
Expected: FAIL if the test harness or `--test-source` wiring is incomplete.

- [ ] **Step 3: Implement**

- `--check` prints the report and exits 0 if no required elements are missing; exit 1 otherwise. Add `--json` for machine-readable output (optional; skip if not needed).
- `--test-source` uses the `test-source` feature; if the binary wasn't built with it, print an error and exit 2.
- Docs:
  - `docs/setup/linux.md`: Ubuntu 24.04 / Arch install, PipeWire, GE-Proton 11 + Spout2PW setup, Proton-RTSP incompatibility, VRChat OSC enable, save folder, permissions, AppImage/deb notes.
  - `docs/osc.md`: corrected ports (app receives 9001, sends 9000), parameter names, initial grace, chatbox, examples with `oscsend`.
  - `docs/acceptance.md`: table with requirement §15 items and Linux test method/status; Windows items marked "Plan 2".
- `README.md`: features, quick start, limitations (SDR only, Linux 1.24 lacks Vulkan Video, no logs, no code signing).
- Add a `scripts/check-linux.sh` that runs fmt/clippy/tests and `--check`.
- Update `.github/workflows/ci.yml` to run `cargo test --workspace -- --test-threads=1`; the app's real-GStreamer `controller_split` tests have a pre-existing parallel flake. Keep `--locked` as a later hardening note.

- [ ] **Step 4: Run the full Linux test suite**

Run:
```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --test-threads=1
cargo run -p vrc-app -- --check
```
Expected: all pass; `--check` lists no missing required elements (except optional encoders).

- [ ] **Step 5: Commit**

```bash
git add crates/app docs README.md scripts .github/workflows/ci.yml
git commit -m "docs: add Linux setup, OSC, and acceptance documentation"
```

---

## Plan Self-Review

**Spec coverage:** The plan covers config, diagnostics, i18n, filenames, bitrate/resolution, encoders, state/errors, single instance, Linux paths/autostart, PipeWire video, video/audio pipelines, track layouts, encoder probing, engine, controller, watchdog/disk, resolution split, mic, VRChat app audio, tray/notifications, UI, app shell, OSC/chatbox, and Linux docs. Windows-specific items are in Plan 2; packaging/updater in Plan 3.

**Step scan:** Each task ends with a test command and a commit. Implementation steps list signatures and exact values. A few tasks (controller, PipeWire capture) are large but have concrete interfaces and test harnesses.

**Type consistency:** `Config`, `RecordingPlan`, `StartError`, `AudioSourceSpec`, `ResolvedEncoder`, `EngineEvent`, `Controller`, `SideEffect`, `TrayModel`, `Notification` names are used consistently across tasks. `EncoderId` lives in `core::config`; `Platform` lives in `core::encoder`; `VideoInputInfo` in `platform::video`.

**Review focus:** The five failure modes have tests in Tasks 18 (watchdog/disk), 19 (split), 25 (OSC), 17/20/21 (audio availability/track silence).

**Proportion:** The plan is long because the project is greenfield and the interfaces are shared across many crates; test assertions and signatures carry the decisions rather than full implementations.

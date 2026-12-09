# VRC Stream Recorder — 配布・自動更新・受け入れ計画

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Windows インストーラと Linux の deb / AppImage / tar.gz / Arch パッケージを生成し、Ed25519 署名付きの自動更新と、要件 §15 の受け入れチェックを完成させる。

**Architecture:** ビルド済みバイナリに GStreamer 1.28.8 ランタイムを同梱する（Windows と全 Linux パッケージ）。`latest.json` と `.sig` を GitHub Releases に置き、アプリが署名・SHA-256 を検証して適用する。Windows は Inno Setup、AppImage は自己置換、deb/Arch は `pkexec`、tar.gz はヘルパーで更新する。

**Tech Stack:** Inno Setup / dpkg-deb / AppImage / makepkg / GitHub Actions / Ed25519 (ed25519-dalek) / SHA-256 / ureq / semver。

**Spec:** `docs/superpowers/specs/2026-12-08-vrc-stream-recorder-design.md`
**Prerequisite:** Plan 1（Linux）と Plan 2（Windows）完了。

## Global Constraints

- Windows 11 build 22000 以降、Linux x86_64。
- Windows はユーザー単位インストーラ（`%LOCALAPPDATA%\Programs\VRCStreamRecorder`、管理者権限不要）。
- Linux は Ubuntu 24.04 LTS の deb、AppImage、tar.gz、Arch pkg。
- Windows と全 Linux パッケージ（deb / AppImage / tar.gz / Arch）は GStreamer 1.28.8 を必要プラグインだけ同梱する。Linux の GStreamer ランタイムパッケージへの依存は持たない。Ubuntu 24.04 portable prefix は Vulkan Video を無効化し、Arch はネイティブ GStreamer 1.28.8 を使う。PipeWire デーモン、GPU ドライバー、X11 / Wayland / GL はホスト提供。
- x264enc (GPL) を同梱する。アプリ本体は GPL-3.0-or-later。対応ソースをリリース資産とリポジトリタグで提供する。
- コード署名は実施しない。CI に証明書 Secret がある場合だけ `signtool` を実行するフックを残す。
- 自動更新は既定で有効。更新確認は 24 時間ごと＋起動 10 秒後。適用前にユーザー確認。録画中は適用しない。
- `latest.json` は Ed25519 で署名し、資産は SHA-256 で検証する。署名失敗・ハッシュ不一致は適用しない。
- ログファイルは作らない。パッケージのインストールログは OS / インストーラの管理下。
- 受け入れは `docs/acceptance.md` のチェックリストで記録する。Windows は AMD GPU 実機で受け入れ時のみ。

## Review Focus

- 更新マニフェストの改ざん、誤った資産、オフライン、署名鍵不一致で適用されない。
- 録画中に更新適用が始まらない。録画停止・確定後にだけ適用される。
- パッケージに必要な GStreamer 要素が入っており、`--check` が通る。
- deb / Arch の権限昇格が失敗した場合に、アプリが壊れず手動コマンドを案内する。
- GPL 対応ソース（アプリ、GStreamer、x264）がリリース資産に揃っている。

---

### Task D1: Windows GStreamer runtime staging

**Files:**
- Create: `packaging/windows/gstreamer-plugins.txt`
- Create: `packaging/windows/gstreamer-dlls.txt`
- Create: `scripts/stage-windows.ps1`
- Create: `packaging/windows/THIRD_PARTY_LICENSES.txt`
- Test: `scripts/check-windows-stage.ps1`

**Interfaces:**
- Produces: `dist/windows/gst/bin/` (GStreamer core DLLs + dependencies), `dist/windows/gst/plugins/` (selected plugin DLLs), `dist/windows/gst/plugins/gstspout2.dll`.
- Produces: staging layout:
```
dist/windows/
  vrc-stream-recorder.exe
  gst/
    bin/*.dll
    plugins/*.dll
    LICENSE-*.txt
```

- [ ] **Step 1: Define the plugin list**

`gstreamer-plugins.txt` (one DLL per line; verify exact filenames against the 1.28 runtime):
```
gstcoreelements.dll
gstapp.dll
gstaudio.dll
gstaudioconvert.dll
gstaudioresample.dll
gstaudiotestsrc.dll
gstvideotestsrc.dll
gstvolume.dll
gstaudiofx.dll
gstvideoconvertscale.dll
gstvideorate.dll
gstisomp4.dll
gstwasapi2.dll
gstmediafoundation.dll
gstd3d11.dll
gstamfcodec.dll
gstnvcodec.dll
gstqsv.dll
gstx264.dll
gstvideoparsersbad.dll
gstaudioparsers.dll
```
Do not ship the entire plugin set. Remove any DLL whose elements are not required by `--check`; add any missing dependency reported by `gst-inspect`/`--check`. `gstspout2.dll` is copied separately from the Rust build output.

`gstreamer-dlls.txt`: core runtime DLLs (`gstreamer-1.0-0.dll`, `gstbase-1.0-0.dll`, `gstapp-1.0-0.dll`, `gstaudio-1.0-0.dll`, `gstvideo-1.0-0.dll`, `gstpbutils-1.0-0.dll`, `glib-2.0-0.dll`, `gobject-2.0-0.dll`, `gio-2.0-0.dll`, `intl.dll`, etc.) as reported by `ldd`-equivalent (`dumpbin /dependents`). Include transitive DLLs.

- [ ] **Step 2: Write the staging script**

`scripts/stage-windows.ps1`:
- Input: `$GSTREAMER_1_0_ROOT_MSVC_X86_64`, `dist/windows`.
- Copy `gst/bin` DLLs from the list; copy plugin DLLs from `gst/lib/gstreamer-1.0`; copy `gstspout2.dll` from the build output.
- Copy `LICENSE` and `THIRD_PARTY_LICENSES.txt`; include GStreamer LGPL, x264 GPL, Spout2 BSD, Noto OFL.
- Set `GST_PLUGIN_SYSTEM_PATH` empty and `GST_PLUGIN_PATH` to the bundled plugins in the app launcher/`main`.
- Do not copy `gst-inspect`/`gst-launch` or docs; keep the package small.

`scripts/check-windows-stage.ps1`:
- Set `GST_PLUGIN_SYSTEM_PATH` to `dist/windows/gst/plugins`.
- Run `dist/windows/vrc-stream-recorder.exe --check`.
- Assert exit 0 and no missing required elements.

- [ ] **Step 3: Run on Windows**

Run:
```powershell
.\scripts\stage-windows.ps1
.\scripts\check-windows-stage.ps1
```
Expected: `--check` prints the plugin path, GStreamer 1.28, no missing required elements, `spout2src` and `wasapi2src` present.

- [ ] **Step 4: Commit**

```bash
git add packaging/windows scripts/stage-windows.ps1 scripts/check-windows-stage.ps1
git commit -m "build: stage trimmed GStreamer runtime for Windows"
```

---

### Task D2: Windows Inno Setup installer

**Files:**
- Create: `packaging/windows/installer.iss`
- Create: `scripts/build-installer.ps1`
- Create: `.github/workflows/windows-installer.yml`
- Test: `scripts/test-installer.ps1`

**Interfaces:**
- Produces: `VRCStreamRecorder-<version>-windows-x86_64-setup.exe`.
- Install dir: `{localappdata}\Programs\VRCStreamRecorder`.
- `PrivilegesRequired=lowest`, `MinVersion=10.0.22000`.
- Start menu shortcut; optional desktop shortcut (unchecked); optional autostart task (unchecked).
- Uninstall removes app files and the `HKCU` Run value; keeps `config.toml` and videos.

- [ ] **Step 1: Write the Inno Setup script**

```ini
[Setup]
AppId={{7E2F7C2A-...}}
AppName=VRC Stream Recorder
AppVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\VRCStreamRecorder
DefaultGroupName=VRC Stream Recorder
PrivilegesRequired=lowest
MinVersion=10.0.22000
OutputBaseFilename=VRCStreamRecorder-{#AppVersion}-windows-x86_64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\vrc-stream-recorder.exe
CloseApplications=no

[Files]
Source: "dist\windows\*"; DestDir: "{app}"; Flags: recursesubdirs ignoreversion

[Icons]
Name: "{group}\VRC Stream Recorder"; Filename: "{app}\vrc-stream-recorder.exe"
Name: "{group}\設定"; Filename: "{app}\vrc-stream-recorder.exe"; Parameters: "--show-settings"
Name: "{userdesktop}\VRC Stream Recorder"; Filename: "{app}\vrc-stream-recorder.exe"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "デスクトップにショートカットを作成"; Flags: unchecked
Name: "autostart"; Description: "Windows 起動時に自動起動"; Flags: unchecked

[Run]
Filename: "{app}\vrc-stream-recorder.exe"; Parameters: "--autostart"; Flags: nowait postinstall skipifsilent; Tasks: autostart

[UninstallRun]
Filename: "reg.exe"; Parameters: "delete ""HKCU\Software\Microsoft\Windows\CurrentVersion\Run"" /v VRCStreamRecorder /f"; Flags: runhidden

[Code]
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    // remove only app files; keep config and videos
end;
```

- [ ] **Step 2: Write the build script**

`scripts/build-installer.ps1`:
- Read version from `Cargo.toml` (or `cargo metadata`).
- Ensure `dist/windows` is staged.
- Locate `ISCC.exe` (Chocolatey `innosetup` or `C:\Program Files (x86)\Inno Setup 6\ISCC.exe`).
- Compile with `/DAppVersion=<version>`.
- Optional signing:
```powershell
if ($env:WINDOWS_CERT_PFX) {
  signtool sign /f $env:WINDOWS_CERT_PFX /p $env:WINDOWS_CERT_PASSWORD /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 $installer
}
```

- [ ] **Step 3: Test silent install/uninstall**

`scripts/test-installer.ps1`:
- Run installer `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART`.
- Assert exe exists in `%LOCALAPPDATA%\Programs\VRCStreamRecorder`.
- Run `vrc-stream-recorder.exe --check`.
- Run uninstaller `/VERYSILENT`; assert exe removed and Run key gone.
- Run in GitHub Actions `windows-latest` with a temporary `LOCALAPPDATA`? Inno uses the real user profile; use a test user or accept the runner's temp profile. Clean up after.

- [ ] **Step 4: Commit**

```bash
git add packaging/windows/installer.iss scripts/build-installer.ps1 scripts/test-installer.ps1 .github/workflows/windows-installer.yml
git commit -m "build: add per-user Windows installer"
```

---

### Task D3: Ubuntu 24.04 deb package

**Files:**
- Create: `packaging/linux/deb/DEBIAN/control`
- Create: `packaging/linux/deb/usr/share/applications/io.github.tommyz7.VRCStreamRecorder.desktop`
- Create: `packaging/linux/deb/usr/share/icons/hicolor/128x128/apps/io.github.tommyz7.VRCStreamRecorder.png`
- Create: `scripts/build-deb.sh`
- Test: `.github/workflows/linux-packages.yml`

**Interfaces:**
- Produces: `VRCStreamRecorder-<version>-linux-x86_64.deb`.
- Installs `/usr/bin/vrc-stream-recorder` (wrapper), desktop file, icon, license.
- Installs the app and the private GStreamer 1.28.8 runtime under
  `/opt/vrc-stream-recorder/`.
- Depends only on non-GStreamer desktop/OS libraries. No `gstreamer*`,
  `gst-plugins-*`, or `gst-plugin-*` runtime dependency.

- [ ] **Step 1: Write control and desktop files**

`control`:
```
Package: vrc-stream-recorder
Version: <version>
Section: video
Priority: optional
Architecture: amd64
Depends: libva2, libdrm2, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libwayland-cursor0, libwayland-egl1, libx11-6, libxcb1, libxcb-render0, libxcb-shape0, libxcb-xfixes0, libxcursor1, libxrandr2, libxi6, libgl1, libegl1, libnotify4
Recommends: pipewire, wireplumber
Maintainer: TommyZ-7
Description: VRChat Stream Camera recorder
 Records VRChat Stream Camera video and audio to fragmented MP4.
 .
 GStreamer 1.28.8 is bundled under /opt/vrc-stream-recorder.
```

Desktop file:
```ini
[Desktop Entry]
Type=Application
Name=VRC Stream Recorder
Comment=Record VRChat Stream Camera
Exec=vrc-stream-recorder --show-settings
Icon=io.github.tommyz7.VRCStreamRecorder
Terminal=false
Categories=AudioVideo;Recorder;
StartupNotify=false
```

- [ ] **Step 2: Write the build script**

`scripts/build-deb.sh`:
- Require `GSTREAMER_PREFIX` (release CI prefix). Development may set
  `VRC_DEV_ALLOW_SYSTEM_GSTREAMER=1` or an explicit `/usr` prefix.
- `cargo build --release -p vrc-app`.
- Create a staging tree `dist/deb/vrc-stream-recorder_<version>_amd64/`.
- Install the binary and private runtime to `opt/vrc-stream-recorder/`.
- Install the wrapper to `usr/bin/vrc-stream-recorder`, plus desktop/icon,
  `usr/share/doc/vrc-stream-recorder/LICENSE`, `copyright`.
- `dpkg-deb --build --root-owner-group`.
- Use `fakeroot` if needed.
- Strip the binary (`strip`).

- [ ] **Step 3: Test in a clean Ubuntu 24.04 container**

```bash
docker run --rm -v "$PWD/dist:/dist" ubuntu:24.04 bash -lc '
  apt-get update && apt-get install -y /dist/*.deb
  vrc-stream-recorder --check
  ldd /opt/vrc-stream-recorder/vrc-stream-recorder | grep -E "libgstreamer|libgst"
  apt-get remove -y vrc-stream-recorder
'
```
Expected: `--check` reports GStreamer 1.28.8 and `Missing: []` through the
wrapper; `ldd` resolves the GStreamer libraries under `/opt`; the deb metadata
contains no GStreamer runtime package dependency.

- [ ] **Step 4: Commit**

```bash
git add packaging/linux/deb scripts/build-deb.sh scripts/lib .github/workflows/linux-packages.yml
git commit -m "build: bundle GStreamer 1.28 in the deb"
```

---

### Task D4: AppImage and tar.gz packages

**Files:**
- Create: `packaging/linux/appimage/AppRun`
- Create: `scripts/build-appimage.sh`
- Create: `scripts/build-tarball.sh`
- Test: `.github/workflows/linux-packages.yml`

**Interfaces:**
- Produces: `VRCStreamRecorder-<version>-linux-x86_64.AppImage` and `...tar.gz`.
- Bundles the binary, the supplied GStreamer 1.28.8 prefix, desktop file, icon,
  licenses.
- `AppRun` sets the private `LD_LIBRARY_PATH`, `GST_PLUGIN_*`,
  `GST_PLUGIN_SCANNER`, `SPA_PLUGIN_DIR`, and a per-user `GST_REGISTRY`.

- [ ] **Step 1: Write AppRun and build script**

`AppRun`:
```bash
#!/bin/sh
HERE="$(CDPATH= cd -- "$(dirname -- "$(readlink -f "$0")")" && pwd)"
LIBDIR="$HERE/usr/lib/x86_64-linux-gnu"
PLUGINS="$LIBDIR/gstreamer-1.0"
export LD_LIBRARY_PATH="$LIBDIR${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export GST_PLUGIN_SYSTEM_PATH="$PLUGINS"
export GST_PLUGIN_SYSTEM_PATH_1_0="$PLUGINS"
export GST_PLUGIN_PATH="$PLUGINS"
export GST_PLUGIN_PATH_1_0="$PLUGINS"
export GST_PLUGIN_SCANNER="$PLUGINS/gst-plugin-scanner"
export SPA_PLUGIN_DIR="$HERE/usr/lib/spa-0.2"
# per-user GST_REGISTRY under XDG_CACHE_HOME
exec "$HERE/usr/bin/vrc-stream-recorder" "$@"
```

`build-appimage.sh`:
- Build release.
- Create AppDir; copy binary.
- Stage only the supplied `GSTREAMER_PREFIX`: GStreamer libs, required/optional
  plugins, `gst-plugin-scanner`, SPA client plugins. Do not fall back to the
  host GStreamer in release mode.
- Copy non-excluded ELF dependencies with `ldd`; keep the X11 / Wayland / GL /
  glibc exclusion list.
- `build-tarball.sh` creates the same tree and tars it.

- [ ] **Step 2: Test in a clean container**

```bash
docker run --rm -v "$PWD/dist:/dist" ubuntu:24.04 bash -lc '
  apt-get update && apt-get install -y libfuse2 libxkbcommon0 libwayland-client0 libx11-6 libgl1 libegl1
  /dist/VRCStreamRecorder-*-linux-x86_64.AppImage --check
  mkdir -p /tmp/tar && tar -xzf /dist/VRCStreamRecorder-*-linux-x86_64.tar.gz -C /tmp/tar
  /tmp/tar/VRCStreamRecorder/vrc-stream-recorder --check
'
```
Expected: both `--check` exit 0 with bundled GStreamer 1.28.8 and required
elements. The Ubuntu portable prefix does not include Vulkan Video; `vah264enc`
and `x264enc` are required.

- [ ] **Step 3: Commit**

```bash
git add packaging/linux/appimage scripts/build-appimage.sh scripts/build-tarball.sh .github/workflows/linux-packages.yml
git commit -m "build: bundle GStreamer 1.28 in AppImage and tar.gz"
```

---

### Task D5: Arch Linux package

**Files:**
- Create: `packaging/arch/PKGBUILD`
- Create: `packaging/arch/.SRCINFO` (generated, optional)
- Test: `.github/workflows/linux-packages.yml`

**Interfaces:**
- Produces: `vrc-stream-recorder-<version>-1-x86_64.pkg.tar.zst`.
- Runtime `depends` contains no GStreamer packages. It keeps PipeWire/desktop
  services and optional GPU drivers.
- `makedepends` may contain GStreamer development/plugin packages used to
  build and stage the private runtime.
- Installs the app and GStreamer 1.28.8 under `/opt/vrc-stream-recorder/` and
  the wrapper at `/usr/bin/vrc-stream-recorder`.
- The Arch package uses Arch's native GStreamer 1.28.8 (`GSTREAMER_PREFIX=/usr`),
  not the Ubuntu portable prefix. The build fails if the native version is not
  1.28.8. Vulkan Video is optional and depends on Arch's GStreamer build.

- [ ] **Step 1: Write PKGBUILD**

```bash
pkgname=vrc-stream-recorder
pkgver=0.1.0
pkgrel=1
pkgdesc="VRChat Stream Camera recorder"
arch=('x86_64')
depends=('pipewire' 'pipewire-pulse' 'libnotify' 'libva' 'vulkan-icd-loader' ...)
makedepends=('cargo' 'rust' 'pkgconf' 'clang' 'gstreamer' 'gst-plugins-base' ...)
source=("$pkgname-$pkgver.tar.gz")
sha256sums=('SKIP')

package() {
  install -Dm755 target/release/vrc-stream-recorder \
    "$pkgdir/opt/vrc-stream-recorder/vrc-stream-recorder"
  # stage Arch's native GSTREAMER_PREFIX=/usr under /opt, install the wrapper
  install -Dm755 packaging/linux/vrc-stream-recorder-private.sh \
    "$pkgdir/usr/bin/vrc-stream-recorder"
}
```

- [ ] **Step 2: Test with makepkg in an Arch container**

```bash
docker run --rm -v "$PWD:/src" archlinux:latest bash -lc '
  pacman -Syu --noconfirm base-devel rust gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly gst-plugin-pipewire pipewire libva vulkan-icd-loader
  test "$(gst-inspect-1.0 --version | sed -n "s/^GStreamer //p" | head -n 1)" = 1.28.8
  cd /src && GSTREAMER_PREFIX=/usr makepkg -f --nocheck
  pacman -U --noconfirm vrc-stream-recorder-*.pkg.tar.zst
  vrc-stream-recorder --check
  ldd /opt/vrc-stream-recorder/vrc-stream-recorder | grep -E "libgstreamer|libgst"
'
```
Expected: `--check` reports GStreamer 1.28.8 and `Missing: []` through the
wrapper; package metadata has no GStreamer runtime dependency; `ldd` resolves
GStreamer under `/opt`.

- [ ] **Step 3: Commit**

```bash
git add packaging/arch .github/workflows/linux-packages.yml
git commit -m "build: bundle GStreamer 1.28 in the Arch package"
```

---

### Task D6: Update manifest and Ed25519 signer

**Files:**
- Create: `crates/updater/Cargo.toml`
- Create: `crates/updater/src/lib.rs`
- Create: `crates/updater/src/manifest.rs`
- Create: `crates/updater/src/sign.rs`
- Create: `crates/xtask/Cargo.toml`
- Create: `crates/xtask/src/main.rs`
- Test: `crates/updater/tests/manifest_sign.rs`

**Interfaces:**
- Produces: `UpdateManifest { version: String, notes: BTreeMap<String, String>, assets: BTreeMap<String, UpdateAsset> }`, `UpdateAsset { url: String, sha256: String, size: u64 }`.
- Produces: `UpdateTarget` enum (`Windows`, `LinuxAppImage`, `LinuxDeb`, `LinuxTar`, `LinuxArch`) with asset keys `windows-x86_64`, `linux-x86_64-appimage`, `linux-x86_64-deb`, `linux-x86_64-tar`, `linux-x86_64-arch`.
- Produces: `manifest_bytes(manifest: &UpdateManifest) -> Vec<u8>` (pretty JSON, fixed key order), `sign_manifest(bytes, signing_key: &SigningKey) -> String` (base64 signature), `verify_manifest(bytes, signature: &str, public_key: &VerifyingKey) -> Result<(), UpdateError>`.
- Produces: `xtask keygen --out <path>`, `xtask sign-manifest --key <path> --in latest.json --out latest.json.sig`, `xtask verify-manifest`.
- Produces: embedded public key via `UPDATE_PUBLIC_KEY` build env; dev builds use a checked-in test key.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn manifest_roundtrip_and_signature() {
    let manifest = sample_manifest();
    let bytes = manifest_bytes(&manifest).unwrap();
    let signing = SigningKey::from_bytes(&[7u8; 32]);
    let sig = sign_manifest(&bytes, &signing);
    let verifying = signing.verifying_key();
    assert!(verify_manifest(&bytes, &sig, &verifying).is_ok());
    let mut tampered = bytes.clone();
    tampered.push(b' ');
    assert!(verify_manifest(&tampered, &sig, &verifying).is_err());
}

#[test]
fn target_asset_selection() {
    let manifest = sample_manifest();
    assert_eq!(manifest.asset_for(UpdateTarget::Windows).unwrap().url, "https://example/win.exe");
    assert_eq!(manifest.asset_for(UpdateTarget::LinuxAppImage).unwrap().url, "https://example/app.AppImage");
}
```

- [ ] **Step 2: Implement**

- `manifest_bytes` serializes with a stable field order; use `serde_json::to_vec_pretty`. The signer signs the exact bytes written to `latest.json`.
- `sign_manifest`: `signing.sign(bytes)` -> base64.
- `verify_manifest`: `VerifyingKey::verify_strict` -> base64 decode.
- `xtask` uses `ed25519-dalek` and `base64`; keygen writes a 32-byte seed as hex/base64 with mode 0600.
- Generate a dev test keypair and store the public key in `crates/updater/dev-public-key.txt`; private key is not committed. The release CI uses `UPDATE_SIGNING_KEY` base64.
- `option_env!("UPDATE_PUBLIC_KEY")` at compile time; fallback to dev key for local builds.

- [ ] **Step 3: Generate the update keypair**

```bash
cargo run -p xtask -- keygen --out "$HOME/.config/vrc-stream-recorder/update-signing-key.txt"
```

- Write the printed public key to `crates/updater/dev-public-key.txt` (committed; used for local builds).
- Add the base64 private key as the GitHub Actions secret `UPDATE_SIGNING_KEY`; never commit it.
- Document key rotation in `docs/release.md`: publish the new public key in the next release, keep the old key valid for one release.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vrc-updater --test manifest_sign`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/updater crates/xtask Cargo.toml
git commit -m "feat: add signed update manifest and signer"
```

---

### Task D7: Update check, download, and verification

**Files:**
- Create: `crates/updater/src/client.rs`
- Create: `crates/updater/src/download.rs`
- Modify: `crates/updater/src/lib.rs`
- Test: `crates/updater/tests/update_client.rs`

**Interfaces:**
- Produces: `UpdateClient { http: Box<dyn HttpGet>, repo: String, current_version: Version, target: UpdateTarget, public_key: VerifyingKey }`.
- Produces: `check(&self) -> Result<Option<UpdateInfo>, UpdateError>`.
- Produces: `download(&self, info: &UpdateInfo, dest: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<PathBuf, UpdateError>`.
- Produces: `UpdateInfo { version: Version, notes: BTreeMap<String,String>, asset: UpdateAsset, manifest_bytes: Vec<u8> }`.
- Produces: `HttpGet` trait for tests: `get(&self, url) -> Result<Vec<u8>, UpdateError>`.
- Produces: `checksum_file(path) -> Result<String, UpdateError>`.

- [ ] **Step 1: Write the failing tests**

Use a local `TcpListener` HTTP server:
```rust
#[test]
fn update_available_when_latest_is_newer() {
    let server = TestServer::new(manifest_json("0.2.0"), signature, asset_bytes);
    let client = client_for(&server, "0.1.0");
    let info = client.check().unwrap().unwrap();
    assert_eq!(info.version, Version::new(0, 2, 0));
}

#[test]
fn up_to_date_returns_none() {
    let server = TestServer::new(manifest_json("0.1.0"), signature, asset_bytes);
    let client = client_for(&server, "0.1.0");
    assert!(client.check().unwrap().is_none());
}

#[test]
fn bad_signature_is_rejected() {
    let server = TestServer::new(manifest_json("0.2.0"), "invalid".into(), asset_bytes);
    assert!(matches!(client_for(&server, "0.1.0").check(), Err(UpdateError::Signature)));
}

#[test]
fn checksum_mismatch_is_rejected() {
    // manifest sha256 does not match the served asset
    assert!(matches!(client.download(&info, &dest, &mut |_,_| {}), Err(UpdateError::Checksum)));
}
```

- [ ] **Step 2: Implement**

- `check`: GET `https://github.com/<repo>/releases/latest/download/latest.json` and `.sig`; verify signature over manifest bytes; parse; compare SemVer; select asset.
- `download`: stream to temp file; SHA-256; compare; return path; delete on mismatch.
- `HttpGet` implementation with `ureq` (rustls) and a timeout; tests use a local server.
- User-Agent `VRCStreamRecorder/<version>`.
- Do not log URLs with tokens; repo is public.

- [ ] **Step 3: Run tests**

Run: `cargo test -p vrc-updater --test update_client`
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add crates/updater/src/client.rs crates/updater/src/download.rs crates/updater/src/lib.rs crates/updater/tests
git commit -m "feat: check, download, and verify updates"
```

---

### Task D8: Update application per platform and recording guard

**Files:**
- Create: `crates/updater/src/apply.rs`
- Modify: `crates/app/src/controller.rs`
- Modify: `crates/app/src/main.rs`
- Modify: `crates/ui/src/app.rs`
- Test: `crates/updater/tests/apply.rs`
- Test: `crates/app/tests/update_guard.rs`

**Interfaces:**
- Produces: `UpdateApplier` trait: `apply(&self, info: &UpdateInfo, installer: &Path, runner: &mut dyn CommandRunner) -> Result<(), UpdateError>`.
- Produces: `WindowsInstallerApplier`, `AppImageApplier`, `DebApplier`, `ArchApplier`, `TarApplier`.
- Produces: `CommandRunner` trait for tests: `run(&mut self, program: &str, args: &[String]) -> Result<ExitStatus, UpdateError>`.
- Produces: Controller state `pending_update: Option<UpdateInfo>`; `Command::ApplyUpdate` only allowed when not recording; if recording, queue and apply after stop.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn windows_applier_uses_silent_installer_args() {
    let mut runner = FakeRunner::new();
    let applier = WindowsInstallerApplier;
    applier.apply(&info(), Path::new("C:\\temp\\setup.exe"), &mut runner).unwrap();
    assert_eq!(runner.calls[0].0, "C:\\temp\\setup.exe");
    assert!(runner.calls[0].1.contains(&"/VERYSILENT".to_string()));
    assert!(runner.calls[0].1.contains(&"/SUPPRESSMSGBOXES".to_string()));
    assert!(runner.calls[0].1.contains(&"/NORESTART".to_string()));
}

#[test]
fn update_is_not_applied_while_recording() {
    let mut h = TestHarness::new();
    h.controller.handle(Command::Start { origin: StartOrigin::Tray });
    let effects = h.controller.handle(Command::ApplyUpdate);
    assert!(effects.iter().any(|e| matches!(e, SideEffect::Notify(_))));
    assert!(h.updater.apply_calls() == 0);
    h.controller.handle(Command::Stop { origin: StopOrigin::Tray });
    // if the update was queued, it applies after stop
    assert_eq!(h.updater.apply_calls(), 1);
}
```

- [ ] **Step 2: Implement**

- Windows: run installer with `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS`; the app exits first (controller returns `SideEffect::Quit` after finalize); installer `[Run]` restarts. If `CloseApplications` is not used, ensure app has exited.
- AppImage: copy current executable to `.old`, write downloaded file to a temp in the same dir, `chmod 0755`, rename over current, spawn new process.
- deb: `pkexec apt-get install -y <file>`; on failure `pkexec dpkg -i <file>`; then restart.
- Arch: `pkexec pacman -U --noconfirm <file>`; restart.
- tar.gz: run downloaded binary with `--apply-update <archive> --target <install_dir> --wait-pid <pid>`; the app's CLI implements the helper: wait for PID to exit, extract to temp, replace files, restart. If install dir not writable, notify manual command.
- Recording guard: `Command::ApplyUpdate` if `State::Recording` -> store `pending_update`, notify "録画終了後に適用"; on stop success -> apply pending. If `State::Starting/Stopping` -> reject with notification.
- Update schedule: when `config.system.auto_update` is true, check 10 seconds after startup and every 24 hours. Store `last_update_check` in the config/state file to avoid duplicate checks across restarts. If a check finds an update, notify and add the tray menu item; do not download/apply automatically.
- Update UI: `SettingsApp` shows update info and [更新] button; sends `UiAction::ApplyUpdate`.
- Cleanup: delete installer/temp after apply or on failure.

- [ ] **Step 3: Run tests**

Run: `cargo test -p vrc-updater --test apply && cargo test -p vrc-app --test update_guard`
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add crates/updater/src/apply.rs crates/app/src/controller.rs crates/app/src/main.rs crates/ui/src/app.rs crates/updater/tests/apply.rs crates/app/tests/update_guard.rs
git commit -m "feat: apply updates per platform and guard recording"
```

---

### Task D9: GitHub Actions release workflow

**Files:**
- Create: `.github/workflows/release.yml`
- Create: `scripts/make-latest-json.sh`
- Create: `scripts/collect-third-party-source.sh`
- Create: `docs/release.md`

**Interfaces:**
- Produces: on tag `v*`, all release assets:
  - Windows setup exe
  - Linux AppImage, deb, tar.gz, Arch pkg (all bundling GStreamer 1.28.8)
  - `VRCStreamRecorder-<ver>-source.tar.gz`
  - `third-party-source.tar.gz` (GStreamer 1.28.8 + x264 sources, one set for all platforms)
  - `latest.json`, `latest.json.sig`, `SHA256SUMS`
- Produces: a `gstreamer-linux` job that builds the portable 1.28.8 prefix
  (`gstreamer-1.28.8-linux-x86_64.tar.xz`) on Ubuntu 24.04.
- Produces: signed manifest using `UPDATE_SIGNING_KEY` Secret.
- Produces: optional Windows code signing if `WINDOWS_CERT_PFX` is set.

- [ ] **Step 1: Write the release workflow**

```yaml
name: release
on:
  push:
    tags: ["v*"]
  workflow_dispatch:
    inputs:
      version:
        required: true

permissions:
  contents: write

jobs:
  gstreamer-linux:
    runs-on: ubuntu-24.04
    steps:
      - checkout
      - install GStreamer build deps (meson, ninja, libva, x264, fdk-aac, PipeWire, PulseAudio, FFmpeg)
      - ./scripts/build-gstreamer-linux.sh --prefix "$RUNNER_TEMP/gstreamer/gstreamer-1.28.8" --output "$RUNNER_TEMP"
      - upload gstreamer-1.28.8-linux-x86_64.tar.xz
  windows:
    runs-on: windows-latest
    steps:
      - checkout
      - rust toolchain
      - install GStreamer 1.28
      - cargo build --release
      - stage + installer + test-installer
      - upload artifact
  linux:
    needs: [version, gstreamer-linux]
    runs-on: ubuntu-24.04
    steps:
      - checkout
      - download and extract the gstreamer-linux prefix
      - install Rust/desktop build deps (no GStreamer runtime packages)
      - cargo build --release
      - build deb, AppImage, tar.gz with GSTREAMER_PREFIX
      - ./scripts/check-linux-packages.sh ...
      - upload artifact
  arch:
    needs: [version]
    runs-on: ubuntu-24.04
    container: archlinux:latest
    steps:
      - checkout
      - pacman native GStreamer 1.28.8 build deps
      - verify gst-inspect-1.0 reports 1.28.8
      - GSTREAMER_PREFIX=/usr makepkg
      - ./scripts/check-linux-packages.sh --arch ...
      - upload artifact
  publish:
    needs: [windows, linux, arch]
    runs-on: ubuntu-24.04
    steps:
      - download artifacts
      - generate latest.json
      - sign with UPDATE_SIGNING_KEY
      - collect GPL sources (GStreamer 1.28.8 + x264)
      - sha256sum
      - gh release create "$TAG" ... --notes-file
```

- [ ] **Step 2: Sign and verify**

- `make-latest-json.sh` computes SHA-256/size for each asset and writes `latest.json`.
- `cargo xtask sign-manifest --key "$UPDATE_SIGNING_KEY_FILE" --in latest.json --out latest.json.sig`.
- In CI, write the base64 secret to a temp file with mode 0600, sign, delete.
- Verify with `cargo xtask verify-manifest`.

- [ ] **Step 3: Test a dry run**

Run `workflow_dispatch` with version `0.1.1-test`; download assets; verify:
- `latest.json.sig` validates with the embedded public key.
- Install each package in a clean container/VM and run `--check` through the
  private wrapper; assert `Missing: []` and GStreamer 1.28.8.
- `deb` / Arch metadata contains no GStreamer runtime package dependency.
- Arch package installs with `pacman -U`.
- Windows installer silent install/uninstall works.

- [ ] **Step 4: Commit**

```bash
git add .github/workflows/release.yml scripts/build-gstreamer-linux.sh scripts/check-linux-packages.sh scripts/make-latest-json.sh scripts/collect-third-party-source.sh docs/release.md
git commit -m "ci: add signed multi-platform release workflow"
```

---

### Task D10: Final acceptance matrix and documentation

**Files:**
- Create: `docs/acceptance.md`
- Create: `scripts/acceptance-linux.sh`
- Modify: `README.md`
- Modify: `docs/setup/linux.md`
- Modify: `docs/setup/windows.md`

**Interfaces:**
- Produces: acceptance table mapping every requirement §15 item to method, expected result, status, and notes.
- Produces: Linux acceptance script using `--test-source` / `pw-play`; Windows script from Plan 2.
- Produces: known limitations section: SDR only, no code signing, Windows 11 only, Ubuntu portable prefix has no Vulkan Video (Arch native may provide it), real VRChat not available in dev.

- [ ] **Step 1: Write the acceptance checklist**

Include:
| Requirement | Method | Status |
|---|---|---|
| Windows / Linux 開始・停止・確定 | packaged app + test source / real VRChat | |
| HW encode | AMD AMF / VAAPI | |
| CPU fallback | x264enc forced | |
| Manual encoder failure | choose unavailable encoder | |
| 30/60 CFR | ffprobe | |
| 2160p60 level 5.2 | ffprobe | |
| resolution cap scaling | ffprobe | |
| BT.709 / range / VUI | ffprobe | |
| HDR | **not supported (accepted deviation)** | |
| 1/2/3 audio tracks | ffprobe | |
| enabled audio unavailable fails | test | |
| input loss 5s | test | |
| disk threshold | test | |
| crash fMP4 | SIGKILL test | |
| resolution split | test | |
| OSC | test | |
| second instance focus | test | |
| exit finalizes | test | |
| autostart | test | |
| packages install/run | CI | |
| bundled GStreamer 1.28.8 runtime | private wrapper `--check`, `ldd`, package metadata | |
| auto-update verify/apply | dry-run release | |
| code signing | **not implemented (accepted deviation)** | |

- [ ] **Step 2: Write the Linux acceptance script**

`scripts/acceptance-linux.sh`:
- Run `--check`.
- Run `--test-source` for 30 seconds via OSC (or a test CLI), stop, ffprobe.
- Repeat with 2/3 tracks, 30/60 fps, 720/1080/1440/2160 caps.
- Kill -9 after 7 seconds; ffprobe last complete fragment.
- Fill disk threshold simulation (or use a small tmpfs) and verify auto-stop.
- Verify tray/notification if a session is available; otherwise mark manual.

- [ ] **Step 3: Update README and setup docs**

- Quick start for Windows/Linux.
- VRChat OSC setup (app receives 9001, sends 9000; use `--osc=9000:127.0.0.1:9001`).
- Spout2PW / GE-Proton 11 setup; Proton-RTSP incompatibility.
- Save folder, encoder paths, diagnostics copy.
- All Linux packages bundle GStreamer 1.28.8; no system GStreamer runtime
  dependency. Host services: PipeWire daemon, GPU driver, X11/Wayland/GL.
- Limitations: SDR only, no code signing, Windows 11 only, Ubuntu portable
  prefix has no Vulkan Video (Arch native may provide it), no real VRChat in dev.

- [ ] **Step 4: Run final checks**

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --test-threads=1
cargo run -p vrc-app -- --check
```
Expected: all pass; acceptance table filled with "pass" or "manual/pending" and notes.

- [ ] **Step 5: Commit**

```bash
git add docs scripts README.md
git commit -m "docs: add release acceptance matrix and limitations"
```

---

### Task D11: Bundle GStreamer 1.28.8 in every Linux package

**Policy:** `.superpowers/sdd/2026-12-08-vrc-stream-recorder-03-distribution-update/task-D11-policy.md`
(user-approved 2026-12-09). This supersedes the earlier D3/D4/D5 mixed
system/bundled GStreamer matrix.

**Files:**
- Create: `scripts/build-gstreamer-linux.sh`
- Create: `scripts/lib/linux-runtime.sh`
- Create: `scripts/lib/linux-private-runtime.sh`
- Create: `packaging/linux/vrc-stream-recorder-private.sh`
- Create: `scripts/check-linux-packages.sh`
- Modify: `scripts/lib/linux-appdir.sh`
- Modify: `scripts/build-deb.sh`
- Modify: `scripts/build-appimage.sh`
- Modify: `scripts/build-tarball.sh`
- Modify: `packaging/linux/appimage/AppRun`
- Modify: `packaging/linux/deb/DEBIAN/control`
- Modify: `packaging/arch/PKGBUILD`
- Modify: `.github/workflows/release.yml`, `.github/workflows/linux-packages.yml`
- Modify: `scripts/collect-third-party-source.sh`, `packaging/linux/THIRD_PARTY_LICENSES.txt`
- Modify: `README.md`, `docs/release.md`, `docs/setup/linux.md`, `docs/acceptance.md`
- Test: `scripts/check-linux-packages.sh`

**Interfaces:**
- Produces: `gstreamer-1.28.8-linux-x86_64.tar.xz` from the Ubuntu 24.04
  `gstreamer-linux` CI job. Prefix layout:
  ```
  bin/gst-inspect-1.0
  lib/libgstreamer-1.0.so*
  lib/libgst*.so*
  lib/gstreamer-1.0/*.so
  libexec/gstreamer-1.0/gst-plugin-scanner
  lib/spa-0.2/*
  share/licenses/gstreamer-1.28.8/*
  ```
- Produces: `/opt/vrc-stream-recorder/` layout for deb and Arch:
  ```
  vrc-stream-recorder
  lib/*.so*
  lib/gstreamer-1.0/*
  libexec/gstreamer-1.0/gst-plugin-scanner
  spa-0.2/*
  ```
  with `/usr/bin/vrc-stream-recorder` wrapper.
- `stage_linux_appdir` and `stage_linux_private_runtime` fail unless
  `GSTREAMER_PREFIX` (or explicit `GSTREAMER_PLUGIN_DIR` / `GSTREAMER_LIB_DIR`)
  is set. `VRC_DEV_ALLOW_SYSTEM_GSTREAMER=1` or an explicit `/usr` prefix is a
  development-only override; those artifacts must be labelled dev.

- [ ] **Step 1: Add the portable build script and CI job**

- Build `gstreamer`, `gst-plugins-base`, `gst-plugins-good`,
  `gst-plugins-bad`, `gst-plugins-ugly`, `gst-libav` 1.28.8 from pinned upstream
  tarballs with SHA-256 checks. Disable docs/tests/examples/introspection;
  enable PulseAudio, x264, FDK-AAC, VA-API, and the required plugins. Disable
  Vulkan: Ubuntu 24.04's Vulkan-Headers cannot build GStreamer 1.28.8 Vulkan
  Video, and the portable prefix does not claim `vulkanh264enc`.
- Install Meson >= 1.7 in CI (Ubuntu 24.04 apt is 1.3.2); `--check-deps`
  asserts Meson >= 1.4 before building.
- Add the Ubuntu 24.04 `gstreamer1.0-pipewire` plugin and SPA client plugins to
  the prefix; upstream GStreamer 1.28 no longer ships `libgstpipewire.so`.
- Copy the non-excluded ELF dependencies of the prefix libs/plugins/scanner/SPA
  into the prefix so it is self-contained and package jobs need no runtime
  GStreamer/plugin packages.
- Verify `gst-inspect-1.0` for `x264enc`, `fdkaacenc`/`aacenc`,
  `pipewiresrc`, `pulsesrc`, `mp4mux`, `vah264enc`, `appsrc`,
  `appsink`; fail clearly with the missing element/package list.
- Add the `gstreamer-linux` job and make deb/AppImage/tar jobs download and
  extract the Ubuntu prefix, exporting `GSTREAMER_PREFIX`. The Arch job builds
  natively against Arch's GStreamer 1.28.8 and uses `GSTREAMER_PREFIX=/usr`.
  Windows stays on its existing 1.28.8 runtime.

- [ ] **Step 2: Stage the private runtime for AppImage/tar/deb/Arch**

- `linux-runtime.sh` resolves the prefix and copies only its libs/plugins/
  scanner/SPA; release mode never searches the host.
- `linux-appdir.sh` stages into the existing AppDir layout.
- `linux-private-runtime.sh` stages the same runtime under `/opt` and installs
  the wrapper. `AppRun` and the wrapper set:
  `LD_LIBRARY_PATH`, `GST_PLUGIN_SYSTEM_PATH(_1_0)`, `GST_PLUGIN_PATH(_1_0)`,
  `GST_PLUGIN_SCANNER`, `SPA_PLUGIN_DIR`, and a per-user `GST_REGISTRY`.

- [ ] **Step 3: Rebuild and verify dev packages**

- On the development host (Arch Linux, host GStreamer 1.28.8), build labelled
  dev artifacts with an explicit host prefix. These are dev-build checks, not
  Ubuntu 24.04 CI/acceptance proof.
- Run `--check` through the installed wrapper/AppRun and assert
  `GStreamer: 1.28.8`, `Missing: []`.
- Assert `ldd` resolves `libgstreamer`/`libgst*` under `/opt` or the AppDir.
- Assert deb/Arch metadata contains no `gstreamer*` / `gst-plugins-*` /
  `gst-plugin-*` runtime dependency.

- [ ] **Step 4: Update source/license and docs**

- One GStreamer 1.28.8 source set in `collect-third-party-source.sh` for all
  platforms; remove the old second source set.
- Add DEP-5 sections and license texts for bundled libx264, FDK AAC, glib,
  libpulse, libpipewire/libspa; add `BUNDLED_LIBRARIES.txt` with the complete
  distro ELF inventory (package/source names, licenses, URLs) and state distro
  source provenance for non-GStreamer binaries.
- Update third-party license text and release/setup/README/acceptance docs:
  bundled runtime, package sizes, host-only PipeWire daemon / GPU driver /
  X11 / Wayland / GL, and the fact that Ubuntu 24.04 CI acceptance is still
  required.

- [ ] **Step 5: Commit**

```bash
git add scripts packaging .github README.md docs
git commit -m "build: bundle GStreamer 1.28 in Linux packages"
git commit -m "docs: document bundled GStreamer 1.28 for Linux"
```

## Plan Self-Review

**Spec coverage:** Windows runtime staging, Inno Setup, deb/AppImage/tar.gz/Arch, signed manifest, update check/download/verify, per-platform apply, recording guard, release CI, GPL source assets, acceptance matrix.

**Step scan:** Each task ends with a build/test command and a commit. Packaging tasks include clean-container checks. Update tasks include tamper/offline/checksum tests.

**Type consistency:** `UpdateManifest`, `UpdateAsset`, `UpdateInfo`, `UpdateTarget`, `UpdateApplier`, `CommandRunner`, `Latest.json` schema are used consistently across tasks. The app's `Command::ApplyUpdate` and `pending_update` integrate with Plan 1's controller.

**Review focus:** Tampering, wrong asset, offline, recording guard, bundled GStreamer 1.28.8 completeness on every Linux package, no system GStreamer runtime dependency, elevation failure, and GPL source completeness each have a task or test.

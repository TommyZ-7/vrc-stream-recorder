# Linux セットアップ

VRC Stream Recorder を Linux で使うためのセットアップ手順です。対象は
Ubuntu 24.04 LTS (x86_64) と Arch Linux (x86_64) です。

Linux では VRChat を Steam / Proton で動かし、VRChat の Stream Camera を
**Spout2PW** 経由で PipeWire の映像ノードとして受け取ります。アプリ本体は
そのノードを `pipewiresrc` で録画します。

> 現時点の配布物はソースビルドが中心です。deb / AppImage / tar.gz / Arch pkg
> のパッケージ提供と自動更新は Plan 3 の対象で、このリポジトリの Plan 1 には
> 含まれません。以下の「配布形態」は提供時の前提を説明したものです。

## 1. 必要なもの

| 項目 | 内容 |
|---|---|
| OS | Ubuntu 24.04 LTS または Arch Linux (x86_64) |
| デスクトップ | PipeWire が動く X11 / Wayland セッション |
| トレイ | StatusNotifierItem に対応したトレイホスト |
| 通知 | libnotify 対応の通知デーモン |
| VRChat | Steam 版 VRChat、GE-Proton 11 系 |
| 映像ブリッジ | メンテナンス済みの Spout2PW |
| GStreamer | 1.24 以降（パッケージ版は同梱または依存として導入） |

アプリは GStreamer の次の要素を使います。

- 映像: `pipewiresrc`, `videoconvert`, `videoscale`, `videorate`, `x264enc`,
  `h264parse`, `mp4mux`, `filesink`
- 音声: `audioconvert`, `audioresample`, `audiomixer`, `volume`,
  `audiodynamic`, `appsrc`, AAC エンコーダ (`aacenc` または `fdkaacenc`)
- ハードウェア encode (任意): `vah264enc`, `qsvh264enc`, `nvh264enc`,
  `vulkanh264enc`

CPU フォールバックの `x264enc` は必須です。ハードウェア encoder がなくても
録画できます。

## 2. Ubuntu 24.04 LTS

### パッケージから導入する場合

deb パッケージが提供されている場合は、依存パッケージ（GStreamer、
PipeWire、libnotify など）も apt が自動で導入します。

```bash
sudo apt install ./vrc-stream-recorder_*_amd64.deb
```

GStreamer を別途手動でインストールする必要はありません。Ubuntu 24.04 の
GStreamer は 1.24 系です。

### ソースからビルドする場合

ビルドとテストに必要な開発パッケージを入れます。

```bash
sudo apt update
sudo apt install -y \
  build-essential pkg-config \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
  gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-libav \
  libpipewire-0.3-dev libdbus-1-dev \
  libxkbcommon-dev libwayland-dev libx11-dev libxkbcommon-x11-dev \
  libgl1-mesa-dev libegl1-mesa-dev libxcursor-dev libxrandr-dev \
  libxi-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  ffmpeg
```

`ffmpeg` / `ffprobe` はテストと録画ファイルの確認用です。通常の録画には
必要ありません。

```bash
git clone https://github.com/TommyZ-7/vrc-stream-recorder.git
cd vrc-stream-recorder
cargo build --release
./target/release/vrc-stream-recorder
```

### GNOME のトレイ

GNOME では StatusNotifierItem を表示する拡張が必要です。

```bash
sudo apt install gnome-shell-extension-appindicator
```

拡張を有効にしたうえで再ログインしてください。トレイが出ない場合でも録画
自体は動作しますが、開始・停止は OSC または設定画面から行います。

## 3. Arch Linux

Arch のシステム GStreamer は 1.28 系です。パッケージが提供されている場合は
依存関係として GStreamer と PipeWire が入ります。

```bash
sudo pacman -S --needed \
  gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad \
  gst-plugins-ugly pipewire libnotify

# 配布パッケージを使う場合
sudo pacman -U vrc-stream-recorder-*.pkg.tar.zst
```

ソースからビルドする場合は `base-devel`、`rust`、`pkgconf` と、Ubuntu と
同じ GStreamer / PipeWire / X11 / Wayland の開発パッケージを入れます。

Arch では GStreamer 1.28 の `vulkanh264enc` が利用できる場合があります。
ただし Vulkan Video はドライバと GPU の対応に依存し、自動選択された場合も
実際に録画できるとは限りません。動作しない場合は設定で `x264` または
`va` を明示してください。

## 4. PipeWire

Ubuntu 24.04 と Arch の既定デスクトップは PipeWire を使います。次のコマンドで
PipeWire と PulseAudio 互換層が動いていることを確認します。

```bash
pactl info
pw-dump >/dev/null
```

Arch で PipeWire をまだ入れていない場合:

```bash
sudo pacman -S --needed pipewire pipewire-pulse wireplumber
systemctl --user enable --now pipewire pipewire-pulse wireplumber
```

ログインし直すか、少なくともユーザーの PipeWire セッションを再起動して
ください。

## 5. GE-Proton 11 と Spout2PW

VRChat の Stream Camera は Windows の Spout2 を使って出力されます。Linux では
Spout2PW が Spout2 の映像を PipeWire の映像ノードに変換します。

1. Steam に GE-Proton 11 系を導入します。ProtonUp-Qt などを使う場合、GE-Proton
   は `~/.steam/root/compatibilitytools.d/` 配下に配置されます。
2. VRChat のプロパティ → 互換性で GE-Proton 11 系を選択します。
3. Spout2PW の最新リリースを取得し、上流の Wiki
   (<https://github.com/hoshinolina/spout2pw/wiki>) の手順に従って VRChat の
   Proton プレフィックスへ導入します。Spout2PW は Wine / Proton の拡張であり、
   単体のアプリではありません。
4. Spout2PW が指定する起動方法（ラッパースクリプトや Steam 起動オプション）で
   VRChat を起動します。
5. VRChat のカメラを開き、Stream Camera を Spout 出力で有効にします。Spout
   の送信名は `VRCSender1` です。
6. PipeWire にノードが見えることを確認します。

```bash
pw-dump | grep -i -E 'VRCSender1|Spout2PW'
```

アプリは `node.name` または `node.description` に `VRCSender1` または
`Spout2PW` を含む映像ノードを選びます。

> **Proton-RTSP は非対応です。** Proton-RTSP 経由の映像をこのアプリで録画する
> 構成はサポートしません。Spout2PW + PipeWire の構成を使ってください。

GE-Proton や Spout2PW の更新でノード名や起動方法が変わる場合があります。
うまくいかないときは、まず上流の Spout2PW Wiki と GE-Proton のリリースノートを
確認してください。

## 6. VRChat のカメラ設定

- VRChat のカメラを開き、Stream Camera を有効にします。
- 解像度と fps は VRChat 側で設定します。アプリの「出力解像度の上限」と
  「出力 fps」に合わせてください。
- アプリは SDR のみ対応です。HDR / 10-bit 入力は録画開始に失敗します。
  VRChat 側も SDR の通常出力にしてください。
- Spout の送信名が `VRCSender1` であることを確認します。別名の場合は
  Spout2PW の設定を見直してください。

## 7. VRChat の OSC を有効にする

VRChat の Action Menu → Options → **OSC → Enabled** を有効にします。起動
オプションで明示する場合は、VRChat の受信 9000 / 送信 9001 に合わせて次の
ように指定します。

```text
--osc=9000:127.0.0.1:9001
```

アプリは既定で **9001 で受信し、9000 へ送信**します。VRChat の既定と逆に
見える場合は、VRChat 側が 9000 で受信し 9001 へ送信するためです。詳細と
`oscsend` の例は [OSC 制御](../osc.md) を参照してください。

## 8. 保存先と権限

既定の保存先は次のとおりです。

```text
$XDG_VIDEOS_DIR/VRChat
# XDG_VIDEOS_DIR が未設定なら
~/Videos/VRChat
```

アプリがディレクトリを作成します。保存先を変更する場合は、実行ユーザーが
書き込み・実行できるディレクトリを指定してください。

```bash
mkdir -p /mnt/recordings/VRChat
sudo chown "$USER":"$USER" /mnt/recordings/VRChat
chmod 755 /mnt/recordings/VRChat
```

root でアプリを起動しないでください。設定ファイルは
`~/.config/vrc-stream-recorder/config.toml`、実行時ソケットは
`$XDG_RUNTIME_DIR/vrc-stream-recorder.sock` に作られます。

録画開始時には「空き容量の停止閾値 + 1 GB」以上の空きが必要です。既定の
閾値は 5 GB です。録画中も定期的に空き容量を確認し、閾値を下回ると自動停止
します。

## 9. 配布形態ごとの注意

| 形態 | 前提 |
|---|---|
| deb | Ubuntu 24.04 LTS 向け。システムの GStreamer 1.24 を使う。apt が依存を導入する。 |
| AppImage | GStreamer 1.24 と必要プラグインを同梱。`chmod +x` して実行。FUSE が使えない環境では `--appimage-extract-and-run` を使う。 |
| tar.gz | AppImage 相当の portable 構成。展開して実行ファイルを起動。 |
| Arch pkg | システムの GStreamer 1.28 を使う。`pacman -U` で導入。 |

AppImage が起動しない場合は `libfuse2` を入れるか、抽出実行を使ってください。

```bash
chmod +x VRCStreamRecorder-*.AppImage
./VRCStreamRecorder-*.AppImage
# FUSE が使えない場合
./VRCStreamRecorder-*.AppImage --appimage-extract-and-run
```

Ubuntu 24.04 の GStreamer 1.24 には **Vulkan Video (`vulkanh264enc`) が
ありません**。Ubuntu では VAAPI (`vah264enc`) か CPU (`x264enc`) を使います。
Vulkan Video は GStreamer 1.28 以降かつ対応ドライバの環境（Arch など）でのみ
自動選択の候補になります。

## 10. `--check` で環境を確認する

録画前に GStreamer と入力を確認できます。

```bash
vrc-stream-recorder --check
# ソースから実行する場合
cargo run -p vrc-app -- --check
```

出力例:

```text
GStreamer: 1.28.8
Missing: []
Optional: ["nvh264enc"]
Encoders: ["vah264enc", "vulkanh264enc", "x264enc"]
AAC: fdkaacenc
PipeWire video: spout2pw-VRCSender1 (Spout2PW VRCSender1)
PulseAudio mic: Ryzen HD Audio Controller Digital Microphone
```

- `Missing` が空なら必須要素は揃っています。空でない場合は不足要素を
  インストールしてください。
- `Optional` はハードウェア encoder など任意の要素です。空でなくても
  録画できます。
- `Encoders` に `x264enc` があれば CPU フォールバックできます。
- `AAC` が `none` の場合は AAC encoder がありません。
  `gstreamer1.0-plugins-bad` / `gstreamer1.0-plugins-ugly` などを確認して
  ください。
- `PipeWire video: none` は VRChat のカメラが起動していないか、Spout2PW が
  ノードを公開していません。
- `PulseAudio mic: none` は既定の入力デバイスが見つかっていません。

必須要素が欠けている場合は終了コード 1、揃っていれば 0 です。`--check` は
トレイや設定画面を開かず、単一インスタンスのソケットも使用しないため、
アプリの実行中でも使えます。

## 11. `--test-source` で録画を確認する

VRChat や Spout2PW なしで、合成映像・合成音声による録画を確認できます。
この機能は `test-source` Cargo feature を有効にしたビルドでのみ使えます。

```bash
cargo run -p vrc-app --features test-source -- --test-source
```

`test-source` なしのバイナリで実行すると、エラーを表示して終了コード 2 で
終了します。

`--test-source` は通常の設定・保存先・トレイを使い、1920x1080 の
`videotestsrc` と `audiotestsrc` で録画します。VRChat、Spout2PW、PipeWire の
アプリノードは不要です。トレイまたは OSC から開始・停止し、MP4 が確定する
ことを確認してください。

エンドツーエンドの自動テストは次で実行できます。

```bash
cargo test -p vrc-app --test end_to_end_linux -- --test-threads=1
```

## 12. 制限事項

- **SDR のみ**です。HDR 入力は録画開始に失敗し、トーンマッピングは行いません。
- Linux の GStreamer 1.24 (Ubuntu 24.04) では Vulkan Video を使えません。
- ハードウェア encoder の実録画は環境依存です。自動モードで失敗する場合は
  `x264` を明示してください。
- ログファイルは作成しません。診断情報はメモリ上のリングバッファに保持され、
  設定画面から確認・コピーできます。`--debug` を付けると stderr にも出力します。
- Proton-RTSP は非対応です。
- Windows 11 対応、配布パッケージ、自動更新は Plan 2 / Plan 3 の対象です。

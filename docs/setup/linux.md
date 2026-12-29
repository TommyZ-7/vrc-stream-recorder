# Linux セットアップ

VRC Stream Recorder を Linux で使うためのセットアップ手順です。対象は
Ubuntu 24.04 LTS (x86_64) と Arch Linux (x86_64) です。

Linux では VRChat を Steam / Proton で動かし、VRChat の Stream Camera を
**Spout2PW** 経由で PipeWire の映像ノードとして受け取ります。アプリ本体は
そのノードを `pipewiresrc` で録画します。

> 配布用の deb / AppImage / tar.gz / Arch pkg と Ed25519 署名付き自動更新は
> Plan 3 で実装・CI 定義済みです。実リリースからのインストールと自動更新は
> まだ検証していません。以下の「配布形態」は提供時の前提を含みます。状況は
> [受け入れ基準](../acceptance.md) と [リリース手順](../release.md) を参照して
> ください。

## 1. 必要なもの

| 項目 | 内容 |
|---|---|
| OS | Ubuntu 24.04 LTS または Arch Linux (x86_64) |
| デスクトップ | PipeWire が動く X11 / Wayland セッション |
| トレイ | StatusNotifierItem に対応したトレイホスト |
| 通知 | libnotify 対応の通知デーモン |
| VRChat | Steam 版 VRChat、GE-Proton 11 系 |
| 映像ブリッジ | メンテナンス済みの Spout2PW |
| GStreamer | 1.28.8（deb / AppImage / tar.gz）または Arch ネイティブ 1.28.x（すべて同梱。別途導入不要） |

アプリは GStreamer の次の要素を使います。

- 映像: `pipewiresrc`, `videoconvert`, `videoscale`, `videorate`, `x264enc`,
  `h264parse`, `mp4mux`, `filesink`
- 音声: `audioconvert`, `audioresample`, `audiomixer`, `volume`,
  `audiodynamic`, `audiotestsrc`, `aacparse`, `appsrc`, `appsink`,
  AAC エンコーダ (`aacenc` または `fdkaacenc`)
- ハードウェア encode (任意): `vah264enc`, `nvh264enc`
  (`vulkanh264enc` は Arch のネイティブ GStreamer が提供する場合のみ)

CPU フォールバックの `x264enc` は必須です。ハードウェア encoder がなくても
録画できます。QSV (`qsvh264enc`) は Windows 版の対象で、Linux 版では使いません。

この一覧は概要です。実際に必要な要素の判定は `vrc-stream-recorder --check` の
`Missing` が正となります。

## 2. Ubuntu 24.04 LTS

### パッケージから導入する場合

リリースワークフローは、Ubuntu 24.04 向け deb、AppImage、tar.gz、Arch pkg を
生成します。実リリースはまだ実行していないため、以下は提供時のコマンドです。

```bash
# deb（アプリと GStreamer 1.28.8 は /opt/vrc-stream-recorder/ に導入）
sudo apt install ./VRCStreamRecorder-<version>-linux-x86_64.deb

# AppImage（GStreamer 1.28.8 を同梱）
chmod +x VRCStreamRecorder-<version>-linux-x86_64.AppImage
./VRCStreamRecorder-<version>-linux-x86_64.AppImage

# tar.gz（AppImage 相当の portable 構成）
tar -xzf VRCStreamRecorder-<version>-linux-x86_64.tar.gz
./VRCStreamRecorder/vrc-stream-recorder

# Arch pkg（アプリと Arch ネイティブ GStreamer 1.28.x を /opt/vrc-stream-recorder/ に導入）
sudo pacman -U vrc-stream-recorder-<version>-1-x86_64.pkg.tar.zst
```

各リリースには `SHA256SUMS` が付きます。ダウンロード後に照合してください。

```bash
sha256sum -c SHA256SUMS
```

どの Linux パッケージも GStreamer 1.28.x と必要なプラグインを同梱し、
`gstreamer*` / `gst-plugins-*` / `gst-plugin-*` のシステムパッケージを
要求しません。Windows と Ubuntu portable は 1.28.8、Arch は Arch ネイティブの
1.28.x です。deb / Arch は `/opt/vrc-stream-recorder/` の private runtime を
`/usr/bin/vrc-stream-recorder` wrapper から起動します。PipeWire デーモン、
GPU ドライバー、X11 / Wayland / GL はホスト提供です。パッケージサイズの目安は
約 35〜38 MB です。

### ソースからビルドする場合

配布パッケージは GStreamer を同梱しますが、リポジトリからビルドする場合は
開発パッケージが必要です。アプリは GStreamer 1.24 API でビルドし、同梱の
GStreamer 1.28.x ランタイムでも動作します。

ビルドとテストに必要な開発パッケージを入れます。

```bash
sudo apt update
sudo apt install -y \
  build-essential pkg-config curl clang libclang-dev \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
  gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-libav \
  gstreamer1.0-pipewire gstreamer1.0-pulseaudio \
  libpipewire-0.3-dev libdbus-1-dev \
  libxkbcommon-dev libwayland-dev libx11-dev libxkbcommon-x11-dev \
  libgl1-mesa-dev libopengl-dev libegl1-mesa-dev libgraphene-1.0-dev \
  libx11-xcb-dev libxcursor-dev libxrandr-dev \
  libxi-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  ffmpeg
```

`gstreamer1.0-pipewire` は `pipewiresrc` を提供します。`libpipewire-0.3-dev`
だけでは GStreamer の PipeWire プラグインは入りません。`gstreamer1.0-pulseaudio`
はマイク入力に使う `pulsesrc` を提供します（`gstreamer1.0-plugins-good` には
含まれません）。`clang` / `libclang-dev` は `pipewire-sys` の bindgen に必要です。

Ubuntu 24.04 のパッケージ版 Rust は edition 2024 / Rust 1.85 に足りないため、
rustup でツールチェーンを導入します。

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"
rustup component add rustfmt clippy
```

`ffmpeg` / `ffprobe` はテストと録画ファイルの確認用です。通常の録画には
必要ありません。

```bash
git clone https://github.com/TommyZ-7/vrc-stream-recorder.git
cd vrc-stream-recorder
source "$HOME/.cargo/env"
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

配布パッケージは Arch ネイティブの GStreamer 1.28.x を
`/opt/vrc-stream-recorder/` に同梱し、GStreamer のシステムパッケージを
要求しません（実リリースは未実行）。

```bash
# 配布パッケージを使う場合
sudo pacman -U vrc-stream-recorder-*.pkg.tar.zst
```

ソースからビルドする場合:

```bash
sudo pacman -S --needed \
  base-devel rust pkgconf clang \
  gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad \
  gst-plugins-ugly gst-plugin-pipewire pipewire pipewire-pulse \
  wireplumber libnotify libxkbcommon wayland libx11 libxcursor libxrandr \
  libxi libxcb mesa libglvnd ffmpeg
```

`gst-plugin-pipewire` は `pipewiresrc` を提供します。VAAPI を使う場合は
`gst-plugin-va` も追加してください（任意）。配布 Arch パッケージは
Arch のネイティブ GStreamer 1.28.x（リリース時点は 1.28.9）を private runtime として同梱します
（`gst-plugin-va` の `libgstva.so`、`gst-plugin-pipewire` の
`libgstpipewire.so`、`gst-plugins-good` の `libgstpulseaudio.so`、
`gst-plugins-bad` の `libgstfdkaac.so` を含む）。Ubuntu portable prefix とは
別のネイティブビルドです。

Arch のネイティブ GStreamer 1.28.x が Vulkan 対応でビルドされている場合、
`vulkanh264enc` が利用できることがあります。ただし Vulkan Video はドライバと
GPU の対応に依存し、自動選択された場合も実際に録画できるとは限りません。
動作しない場合は設定で `x264` または `va` を明示してください。Ubuntu 24.04
portable prefix には Vulkan Video を含めません。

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

### VRChat 音声の取得先

設定画面の「VRChat 音声の取得先」で、次のどちらかを選べます。既定は
「アプリ単体（VRChat のみ）」です。

- **アプリ単体（VRChat のみ）**: `pw-dump` で VRChat の再生ノードを探し、
  専用の仮想シンク経由で VRChat の音声だけを録音します。
- **システム全体**: PulseAudio / PipeWire-Pulse の既定出力モニターを
  `pulsesrc device="@DEFAULT_MONITOR@"` でキャプチャします。デスクトップの
  すべての音声が VRChat 音声トラックに入ります。システム全体の音声ソースは
  VRChat の再生ノードや `pw-dump` を必要としません。映像の録画には VRChat
  と Spout2PW が必要です。

システム全体を使う場合も、PipeWire-Pulse（`pipewire-pulse`）と
`gst-plugins-good` の `pulsesrc` が必要です。既定の出力先がモニターを公開
していない環境では、録画開始時に音声ソースのエラーになります。設定画面の
取得先は録画中には変更できません。OSC の `VRCStreamCam_SystemAudio` を使うと、
録画を止めずに次の録画向けの取得先を切り替えられます。

## 5. GE-Proton 11 と Spout2PW

VRChat の Stream Camera は Windows の Spout2 を使って出力されます。Linux では
Spout2PW が Spout2 の映像を PipeWire の映像ノードに変換します。

1. Steam に GE-Proton 11 系を導入します。ProtonUp-Qt などを使う場合、GE-Proton
   は `~/.steam/root/compatibilitytools.d/` 配下に配置されます。
2. VRChat のプロパティ → 互換性で GE-Proton 11 系を選択します。
3. メンテナンスされている Spout2PW フォーク
   (<https://github.com/tasokait/spout2pw>) のリリースを取得し、README の
   手順に従います。Spout2PW は Wine / Proton 用のラッパーであり、単体の
   アプリではありません。
4. Steam の VRChat 起動オプションに、Spout2PW 同梱のラッパーを設定します。

   ```text
   /path/to/spout2pw.sh %command%
   ```

   `%command%` は Steam が VRChat の起動コマンドに置き換えます。ラッパーが
   Wine / Proton の環境を設定して VRChat を起動します。手動で Proton
   プレフィックスへ DLL をコピーするのではなく、フォークの README が指定する
   ラッパー方式を使ってください。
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
うまくいかないときは、まず Spout2PW フォークの README と GE-Proton の
リリースノートを確認してください。

## 6. VRChat のカメラ設定

- VRChat のカメラを開き、Stream Camera を有効にします。
- 解像度と fps は VRChat 側で設定します。アプリの「出力解像度の上限」と
  「出力 fps」に合わせてください。
- アプリは SDR のみ対応です。HDR / 10-bit 入力は録画開始に失敗します。
  VRChat 側も SDR の通常出力にしてください。
- Spout の送信名が `VRCSender1` であることを確認します。別名の場合は
  Spout2PW の設定を見直してください。

### 即時録画モード（Spout2 信号で自動録画）

設定画面の **システム** タブにある「即時録画モード」を ON にすると、
VRChat の Stream Camera (Spout2) 信号が現れたときに自動で録画を開始します。
既定は OFF です。OSC の `VRCStreamCam_ImmediateMode` でも切り替えられます
（設定キー `system.immediate_mode`）。

- 信号の有無は、Spout2PW が公開する `VRCSender1` 映像ノードを `pw-dump` で
  確認して判定します。録画パイプラインは開始するまで作りません。VRChat の
  カメラと Spout2PW が動作している必要があります。
- 信号が 1 秒間安定して存在すると自動で開始します。アプリ起動時から信号が
  ある場合も、1 秒安定した時点で開始します。
- ON の間は、トレイ / 設定画面の録画開始・停止と OSC の録画 Bool は無効
  です。停止する場合は、先に即時モードを OFF にしてから手動で停止します。
  アプリ終了や、入力消失・空き容量不足・パイプラインエラーによる自動停止は
  ON 中でも動作します。
- 録画中にモードを ON / OFF しても、現在のファイルは停止・分割されません。
- 信号が消えると、最後のフレームから 5 秒で自動停止して MP4 を確定します。
  ON のまま信号が戻ると、1 秒安定後に新しいファイルで再開します。
- 開始に失敗した場合は通知が 1 回だけ出て、同じ信号が存在する間は再試行
  しません。信号が 1 秒以上消えるか、モードを OFF → ON にすると再試行
  できます。

`--test-source` は信号ありとして扱われるため、VRChat と Spout2PW なしでも
即時モードの自動開始を確認できます（起動 1 秒後に録画が始まります）。詳しい
OSC の例は [OSC 制御](../osc.md) を参照してください。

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

| 形態 | 内容（実リリースは未検証） |
|---|---|
| deb | Ubuntu 24.04 LTS 向け。アプリと GStreamer 1.28.8 を `/opt/vrc-stream-recorder/` に同梱。`/usr/bin` wrapper から起動。GStreamer のシステム依存なし。 |
| AppImage | GStreamer 1.28.8 と必要プラグインを同梱する。`chmod +x` して実行。FUSE が使えない環境では `--appimage-extract-and-run` を使う。 |
| tar.gz | AppImage 相当の portable 構成。同じ GStreamer 1.28.8 runtime を同梱。展開して実行ファイルを起動する。 |
| Arch pkg | アプリと Arch ネイティブ GStreamer 1.28.x を `/opt/vrc-stream-recorder/` に同梱し、`/usr/bin` wrapper を置く。GStreamer のシステム依存なし。`pacman -U` で導入。 |

自動更新は既定で有効です。起動 10 秒後と 24 時間ごとに GitHub Releases の
`latest.json` を確認し、Ed25519 署名と資産の SHA-256 を検証します。適用前に
確認し、録画中は適用しません。実リリースからの適用は未検証です。

AppImage が起動しない場合は `libfuse2t64`（Ubuntu 24.04）を入れるか、抽出
実行を使ってください。

```bash
chmod +x VRCStreamRecorder-*.AppImage
./VRCStreamRecorder-*.AppImage
# FUSE が使えない場合
./VRCStreamRecorder-*.AppImage --appimage-extract-and-run
```

GStreamer 1.28.8 の Ubuntu 24.04 portable prefix には **Vulkan Video
(`vulkanh264enc`) を含めません**。Ubuntu 24.04 の Vulkan-Headers が
GStreamer 1.28.8 の Vulkan Video 要件を満たさないためです。VAAPI
(`vah264enc`) または CPU (`x264enc`) を使えます。Arch のネイティブ
GStreamer が Vulkan 対応の場合は `vulkanh264enc` が候補になります。

### プロセス分離と終了動作

通常起動（引数なし）は録画デーモンを切り離して起動し、設定ファイルがなければ
初回設定として設定 GUI を開きます。設定ファイルがあればトレイ常駐のみになります。
設定 GUI は別プロセスで、`--settings` または `--show-settings` で直接開けます。
デーモンが起動していなければ GUI が自動起動します。すでに起動済みの通常起動・
設定 GUI の二重起動は、既存の設定ウィンドウをフォーカスします。

- 設定ウィンドウの「閉じる」や OS の閉じるボタンは **設定 GUI プロセスだけ**を
  終了します。録画デーモン、録画、トレイ、OSC は継続します。
- トレイの「終了」や SIGTERM / SIGINT は、録画中なら停止して MP4 を確定してから
  デーモンを終了します。GUI が固まっていてもデーモンは GUI を待たずに終了します。
- 設定 GUI がフリーズ・クラッシュ・切断・起動失敗しても、録画・停止確定・OSC・
  トレイは影響を受けません。GUI は切断時に「未接続」バナーと「再接続」ボタンを
  表示し、録画や保存などの操作を無効化します。デーモンの自動再起動は行いません。
- `config.toml` を書き込むのはデーモンだけです。設定 GUI は保存要求の成功応答を
  受けるまで保存済みとせず、拒否・書き込み失敗時は入力を保持します。OSC からの
  設定変更はリビジョンとして GUI に通知され、未編集の下書きだけが追従します。
- 自動起動エントリは `--autostart` で**デーモンのみ**を起動し、設定画面は開きません。
- 自動更新の適用時はデーモンが録画を確定して GUI に終了通知を送り、Linux の更新
  ヘルパーがデーモンと接続中の GUI の終了を上限時間付きで待ってから再起動します。
  Windows ではインストーラーを非同期に起動し、デーモンは終了通知を送って終了します。

設定 GUI を閉じたまま録画を続けたい場合は、設定を保存してからウィンドウを閉じて
ください。保存要求はデーモンが `config.toml` にアトミック書き込みして応答します。

## 10. `--check` で環境を確認する

録画前に GStreamer と入力を確認できます。

```bash
vrc-stream-recorder --check
# ソースから実行する場合
cargo run -p vrc-app -- --check
```

出力例:

```text
GStreamer: 1.28.x
Missing: []
Optional: ["nvh264enc"]
Encoders: ["vah264enc", "x264enc"]
AAC: fdkaacenc
PipeWire video: spout2pw-VRCSender1 (Spout2PW VRCSender1)
PulseAudio mic: Ryzen HD Audio Controller Digital Microphone
```

- `Missing` が空なら必須要素は揃っています。パッケージ版は private
  GStreamer 1.28.x runtime を使うため、システムの GStreamer パッケージを
  追加する必要はありません。ソースから実行している場合だけ、不足要素に
  応じて開発パッケージを確認してください。
- `Optional` はハードウェア encoder など任意の要素です。空でなくても
  録画できます。
- `Encoders` に `x264enc` があれば CPU フォールバックできます。リリース
  パッケージでは `vah264enc` も必須です。Ubuntu portable prefix には
  `vulkanh264enc` がありません。
- `AAC` が `none` の場合は AAC encoder がありません。パッケージ版では
  同梱 runtime の破損を疑い、再インストールしてください。ソース実行では
  `gstreamer1.0-plugins-bad` などを確認してください。
- `PipeWire video: none` は VRChat のカメラが起動していないか、Spout2PW が
  ノードを公開していません。PipeWire デーモンはホスト提供です。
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

デーモンを直接実行してデバッグログを端末に出す場合は
`--daemon --test-source --debug` を指定します。設定ウィンドウを開いて確認する
場合は通常どおり引数なしで起動し、録画開始後にウィンドウを閉じても録画が継続する
ことを確認できます。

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
- deb / AppImage / tar.gz は GStreamer 1.28.8、Arch はネイティブ 1.28.x を同梱します。Ubuntu 24.04
  portable prefix では Vulkan Video を無効化しています。Arch のネイティブ
  GStreamer が Vulkan を提供する場合だけ候補になります。ハードウェア
  encoder の実録画は環境依存です。自動モードで失敗する場合は `x264` を
  明示してください。PipeWire デーモン、GPU ドライバー、
  X11 / Wayland / GL はホスト提供です。
- ログファイルは作成しません。診断情報はメモリ上のリングバッファに保持され、
  設定画面から確認・コピーできます。`--debug` を付けると stderr にも出力します。
- Proton-RTSP は非対応です。
- 配布パッケージ、署名付き自動更新、Windows 11 対応は Plan 3 / Plan 2 で
  実装・CI 定義済みですが、実リリース、Ubuntu 24.04 CI、実機でのインストール
  と更新適用は未検証です。

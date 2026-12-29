# VRC Stream Recorder

VRChat の Stream Camera (Spout2) と音声を、H.264 / AAC の fragmented MP4 として
録画するタスクトレイ常駐アプリです。OBS + Spout2 プラグイン構成の置き換えを
目的とし、配信・プレビュー表示は行いません。

- 対応: Linux x86_64（Plan 1）、Windows 11 x86_64（Plan 2、ソース実装済み・
  実機受け入れ待ち）
- 配布: deb / AppImage / tar.gz / Arch pkg / Windows インストーラーと、
  Ed25519 署名付き自動更新を Plan 3 で実装・CI 定義済み。実リリースと実機での
  適用は未検証
- ライセンス: GPL-3.0-or-later

## 主な機能

- VRChat Stream Camera を PipeWire 経由で録画（Linux は Spout2PW を使用）
- H.264 High / AAC-LC、48 kHz ステレオ、fragmented MP4（5 秒フラグメント）
- 30 / 60 fps の CFR 出力
- 出力解像度の上限（720p / 1080p / 1440p / 2160p）と BT.709 SDR
- ハードウェア encoder の自動選択と `x264enc` への CPU フォールバック
- 音声 1 / 2 / 3 トラック（ミックス、VRChat、マイク）
- VRChat 音声の取得先をアプリ単体 / システム全体から選択（既定はアプリ単体）
- 録画デーモンと設定 GUI の別プロセス構成（タスクトレイ常駐、デスクトップ通知、自動起動はデーモン側）
- 即時録画モード（Spout2 信号が 1 秒安定すると自動開始、既定はオフ）
- OSC による録画開始 / 停止、即時モードの切り替え、音声の取得先（アプリ単体 / システム全体）切り替え、状態の書き戻し
- 入力消失（5 秒）と空き容量不足による自動停止
- 解像度変更時のファイル分割と録画継続
- 日本語 / 英語 UI（既定は OS ロケール）
- メモリ上の診断リングバッファ（ログファイルは作成しない）

即時録画モードは設定画面の **システム** タブ、または OSC の
`VRCStreamCam_ImmediateMode` で切り替えます。ON 中は手動の開始 / 停止と
OSC の録画 Bool を無視し、信号消失から 5 秒で自動停止、信号の再出現で
再開します。詳しい動作と `oscsend` の例は [OSC 制御](docs/osc.md) を参照して
ください。

## プロセス構成と終了動作

録画デーモンと設定 GUI は同じ実行ファイルを別モードで起動する**別プロセス**です。
デーモンが録画・`config.toml`・OSC・タスクトレイ・通知・自動起動・更新・診断を所有し、
設定 GUI はウィンドウとローカルな状態キャッシュだけを持ちます。両者はローカルの
バージョン付き IPC（Linux は UNIX ソケット、Windows はユーザー / セッション単位の
名前付きパイプ）で通信します。

- **設定ウィンドウを閉じる:** GUI プロセスだけが終了します。録画、トレイ、OSC は
  継続します。閉じる操作はデーモンへ終了要求や保存待ちを送りません。
- **トレイの「終了」/ 明示的な終了:** 録画中なら停止して MP4 を確定してから
  デーモンが終了します。デーモンは GUI へ終了通知をベストエフォートで送りますが、
  GUI の応答や終了は待ちません。
- **GUI のフリーズ / クラッシュ / 起動失敗:** 録画・停止確定・OSC・トレイには
  影響しません。接続が切れた GUI は「未接続」表示になり、操作を無効化して
  「再接続」ボタンを出します（デーモンの自動再起動・録画の自動再開はしません）。
- **設定の保存:** 書き込み主体はデーモンだけです。GUI は保存成功の応答を受け取る
  まで保存済みとして扱わず、検証エラーや書き込み失敗時は未保存の編集を保持します。
- **起動:** 引数なしの通常起動は、デーモンが起動済みなら設定ウィンドウを開いて
  フォーカスします。未起動ならデーモンを切り離して起動し、初回（設定ファイルなし）
  のときだけ設定ウィンドウを開きます。設定 GUI を直接起動した場合も、デーモンが
  なければ自動起動して接続します（起動には最大約 10 秒の上限があります）。
- **自動起動:** OS の自動起動（`--autostart`）は**録画デーモンだけ**を起動し、設定
  ウィンドウは開きません。
- **更新:** 更新の確認・適用はデーモンが行います。適用時は録画を停止・確定し、
  GUI に終了通知を送ってデーモンも終了します。Linux の更新ヘルパーはデーモンと
  接続中の GUI の PID を上限時間付きで待ち、GUI が応答しない場合も無限には
  待ちません。Windows ではインストーラーを非同期に起動した直後にデーモンが終了
  通知を送って終了し、インストーラーが `/CLOSEAPPLICATIONS` で旧プロセスを閉じて
  置換・再起動します（Windows 実機での適用は未検証です）。再起動後の通常起動・
  自動起動は上記のランチャー / デーモン意味論に従います。

## クイックスタート（Linux）

### 1. 依存関係（ソースからビルドする場合）

配布パッケージ（deb / AppImage / tar.gz / Arch）は GStreamer 1.28.x と
必要なプラグインを同梱しているため、利用者が GStreamer を別途導入する必要は
ありません。Windows と Ubuntu portable は 1.28.8、Arch は Arch ネイティブの
1.28.x を使います。以下の開発パッケージは、リポジトリからソースをビルドする
場合に必要です。

Ubuntu 24.04 LTS:

```bash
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

Ubuntu 24.04 のパッケージ版 Rust は edition 2024 / Rust 1.85 に足りないため、
rustup でツールチェーンを導入します。

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"
rustup component add rustfmt clippy
```

Arch Linux:

```bash
sudo pacman -S --needed \
  base-devel rust pkgconf clang \
  gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad \
  gst-plugins-ugly gst-plugin-pipewire pipewire pipewire-pulse \
  wireplumber libnotify \
  libxkbcommon wayland libx11 libxcursor libxrandr libxi libxcb \
  mesa libglvnd ffmpeg
```

VAAPI を使う場合は `gst-plugin-va` も追加してください（任意）。

Plan 3 の Linux パッケージ（deb / AppImage / tar.gz / Arch）は、すべて
GStreamer 1.28.x の private runtime を同梱します。Windows と Ubuntu portable
は 1.28.8、Arch は Arch ネイティブの 1.28.x です。GStreamer のシステム
パッケージへの依存はありません。PipeWire デーモン、GPU ドライバー、
X11 / Wayland / GL はホスト提供です。詳細は
[Linux セットアップ](docs/setup/linux.md) を参照してください。

### 2. ビルドと起動

```bash
git clone https://github.com/TommyZ-7/vrc-stream-recorder.git
cd vrc-stream-recorder
source "$HOME/.cargo/env"
cargo build --release
./target/release/vrc-stream-recorder
```

初回起動時は設定画面が開きます。以降はタスクトレイに常駐します。設定画面を
閉じても録画デーモンとトレイは残り、録画中なら録画を継続します。終了はトレイの
「終了」から行い、録画中のファイルは停止・確定されます。

### 3. 環境チェック

```bash
cargo run -p vrc-app -- --check
```

GStreamer のバージョン、必須 / 任意要素、encoder、AAC、PipeWire の VRChat
カメラノード、マイクを表示します。必須要素が揃っていれば終了コード 0 です。
`Optional` に不足があっても録画できます。

### 4. VRChat なしで録画を確認

`test-source` feature を有効にすると、合成映像・合成音声で録画を確認できます。
デーモンを前面で動かしてログを確認する場合は
`cargo run -p vrc-app --features test-source -- --daemon --test-source --debug` を使います。

```bash
cargo run -p vrc-app --features test-source -- --test-source
```

VRChat、Spout2PW、PipeWire のアプリノードは不要です。トレイまたは OSC から
開始・停止してください。`test-source` なしのバイナリでは終了コード 2 で
終了します。

実際の VRChat 録画には、GE-Proton 11 + Spout2PW + PipeWire のセットアップが
必要です。[Linux セットアップ](docs/setup/linux.md) の手順に従ってください。

## クイックスタート（Windows 11）

Windows 11 x86_64（build 22000 以降）と AMD GPU を対象に、Spout2 の
`VRCSender1` 映像、WASAPI ループバック音声（既定は VRChat アプリのみ、
システム全体も選択可）、AMF / Media Foundation / x264 の H.264、AAC、Win32
トレイで録画します。Windows 10 と ARM64 は非対応です。

必要なもの:

- Windows 11 x86_64、最新の AMD Adrenalin ドライバー
- Steam 版 VRChat と Stream Camera / Spout2 の有効化
- GStreamer 1.28 MSVC x86_64（配布フォルダに同梱。利用者の別途導入は不要）

ビルドと配置の例:

```powershell
$env:GSTREAMER_1_0_ROOT_MSVC_X86_64 = "C:\gstreamer\1.0\msvc_x86_64"
$env:PKG_CONFIG_PATH = "C:\gstreamer\1.0\msvc_x86_64\lib\pkgconfig"

cargo build --release -p vrc-app -p vrc-spout2src
# vrc-stream-recorder.exe の隣に gst\plugins\gstspout2.dll と
# GStreamer のプラグイン / コア DLL を配置する
```

配置の詳細、AMD ドライバー、VRChat カメラ、OSC、GPU の割り当て、自動起動、
トラブルシューティングは [Windows セットアップ](docs/setup/windows.md) を
参照してください。

環境チェックと合成ソースでの確認:

```powershell
.\vrc-stream-recorder.exe --check
cargo run -p vrc-app --features test-source -- --test-source
```

`--check` は `spout2src`、`wasapi2src`、`d3d11convert`、`mfh264enc`、
`x264enc`、同梱プラグイン、Spout 送信元の LUID、VRChat の音声セッションを
表示します。`--test-source` は VRChat / Spout2 / WASAPI なしで 1920x1080 /
60 fps の合成映像・音声を録画します。

> **実機受け入れは未実施です。** ソースは Plan 2 で実装済みですが、AMD GPU の
> Windows 11 実機での Spout2 / AMF / WASAPI / トレイ / OSC / 自動起動 /
> 配置の確認はこれからです。CI はコンパイルと要素登録の証拠であり、実機の
> 成功を意味しません。詳細は [受け入れ基準](docs/acceptance.md) を参照して
> ください。

## 配布パッケージと自動更新

リリース資産は `v<version>` タグで GitHub Actions の `release` ワークフローが
生成する定義です。ファイル名と手順は [リリース手順](docs/release.md) を参照して
ください。v0.2.6 まで pre-release として公開済みです。

| 形態 | ファイル | 導入 |
|---|---|---|
| Ubuntu 24.04 deb | `VRCStreamRecorder-<version>-linux-x86_64.deb` | `sudo apt install ./VRCStreamRecorder-*.deb`。アプリと GStreamer 1.28.8 は `/opt/vrc-stream-recorder/`、起動は `/usr/bin/vrc-stream-recorder` wrapper |
| AppImage | `VRCStreamRecorder-<version>-linux-x86_64.AppImage` | `chmod +x` して実行。GStreamer 1.28.8 を同梱 |
| tar.gz | `VRCStreamRecorder-<version>-linux-x86_64.tar.gz` | 展開して `VRCStreamRecorder/vrc-stream-recorder`。GStreamer 1.28.8 を同梱 |
| Arch Linux | `vrc-stream-recorder-<version>-1-x86_64.pkg.tar.zst` | `sudo pacman -U vrc-stream-recorder-*.pkg.tar.zst`。アプリと Arch ネイティブ GStreamer 1.28.x は `/opt/vrc-stream-recorder/`、起動は wrapper |
| Windows 11 | `VRCStreamRecorder-<version>-windows-x86_64-setup.exe` | 実行（ユーザー単位、管理者不要） |

Linux パッケージの目安サイズは deb / AppImage / tar.gz / Arch で 約 35〜38 MB
程度です（GStreamer 1.28.x とプラグインを含む）。実際のサイズはリリース
資産で確認してください。どの Linux パッケージも GStreamer のシステム
パッケージを要求しません。PipeWire デーモン、GPU ドライバー、
X11 / Wayland / GL はホストに必要です。

リリースには次の 11 資産が含まれます: 5 つのバイナリ、GStreamer portable
prefix (`gstreamer-1.28.8-linux-x86_64.tar.xz`)、アプリと第三者の対応ソース、
`latest.json`、`latest.json.sig`、`SHA256SUMS`。ライセンス全文と
`SOURCE-OFFER.txt` は各パッケージと `third-party-source.tar.gz` の中にあり、
個別のテキスト資産としては添付しません。`update-public-key.txt` もありません。
信頼する更新公開鍵はリリースノートに base64 で記載されています。ダウンロード
後は `sha256sum -c SHA256SUMS`（Windows は `Get-FileHash`）で確認してください。

自動更新は既定で有効です。起動 10 秒後と 24 時間ごとに GitHub Releases の
`latest.json` を確認し、Ed25519 署名と資産の SHA-256 を検証します。適用前に
ユーザーへ確認し、録画中は適用しません。実リリースからの適用はまだ検証して
いません。詳細は [受け入れ基準](docs/acceptance.md) を参照してください。

## 制限事項

- **SDR のみ対応**です。HDR 入力は録画開始に失敗し、トーンマッピングは行い
  ません（要件 §15 からの逸脱）。
- すべての Linux パッケージが GStreamer 1.28.x を同梱します。Windows と
  Ubuntu portable は 1.28.8、Arch は Arch ネイティブの 1.28.x です。
  Ubuntu 24.04 portable prefix には Vulkan Video (`vulkanh264enc`) を
  含めません。Arch のネイティブ GStreamer が Vulkan を提供する場合だけ
  候補になります。VAAPI (`vah264enc`) または CPU (`x264enc`) を
  使ってください。
- ハードウェア encoder の実録画は GPU / ドライバ依存です。自動モードで
  失敗する場合は `x264` を明示してください。
- ログファイルは作成しません。診断情報はメモリ上に保持し、設定画面から
  確認・コピーできます。`--debug` で stderr にも出力できます。
- Proton-RTSP は非対応です。Spout2PW + PipeWire の構成を使ってください。
- **Windows 11 x86_64 のみ**対応です。Windows 10 と ARM64 は非対応です。
  Windows のソースは Plan 2 で実装済みですが、AMD GPU 実機での受け入れは
  未実施です。コード署名も行わないため SmartScreen の警告が出る可能性が
  あります。
- 配布ワークフロー、パッケージ、署名、自動更新は実装・CI 定義済みですが、
  GitHub Actions のリリース実行、Windows 実機、AMD GPU、インストーラーの
  実行、自動更新の実適用は未検証です。
- 配信、プレビュー、macOS / ARM は対象外です。

## ドキュメント

- [Linux セットアップ](docs/setup/linux.md)
- [Windows セットアップ](docs/setup/windows.md)
- [リリース手順](docs/release.md)
- [OSC 制御](docs/osc.md)
- [受け入れ基準と検証状況](docs/acceptance.md)
- [要件書](docs/vrc-stream-recorder-requirements.md)
- [設計書](docs/superpowers/specs/2026-12-08-vrc-stream-recorder-design.md)

## ライセンス

GPL-3.0-or-later。詳細は [LICENSE](LICENSE) を参照してください。

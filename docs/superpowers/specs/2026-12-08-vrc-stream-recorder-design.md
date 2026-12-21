# VRC Stream Recorder 設計書

- 日付: 2026-12-08
- 対象: アプリ本体のみ（Modular Avatar セットアップキットは対象外）
- 要件: `docs/vrc-stream-recorder-requirements.md`

## 1. 目的

VRChat の Stream Camera 映像（Spout2）と VRChat 音声・マイク音声を、Windows / Linux 上で H.264 / AAC の fragmented MP4 として録画するタスクトレイ常駐アプリを作る。OBS + Spout2 プラグイン構成を置き換え、配信・プレビューは行わない。

## 2. 今回の決定事項

| 項目 | 決定 |
|---|---|
| Windows 対応 | **Windows 11（build 22000 以降）のみ**。Windows 10 はインストール・起動を拒否する。 |
| OSC ポート | **VRChat の慣例に合わせる**。アプリは 9001 で受信し、9000 へ送信する。設定では送受信ポートを個別に変更できる。 |
| Windows 検証 | GitHub Actions の `windows-latest` でビルド・ソフトウェア経路を検証する。実機は **AMD GPU の Windows 11** で、**受け入れ時のみ**確認できる。Windows の実装は早期スパイク＋テスト送信ツールでリスクを下げる。 |
| Linux VRChat 環境 | 開発環境に実 VRChat / Spout2PW はない。テストソースと `pw-play` で検証し、実 VRChat 受け入れは別途必要。 |
| HDR | **SDR のみ対応**。HDR 入力を検出した場合は録画開始に失敗し、トレイ通知する。トーンマッピングは実装しない（要件 §15 の HDR 項目からの逸脱として扱う）。 |
| CPU エンコーダ | `x264enc` を同梱する。アプリ全体を GPL-3.0 とするため、GPL のソース提供とライセンス表示を配布物・リポジトリで行う。 |
| アプリのライセンス | **GPL-3.0**。アプリ本体のソースをリポジトリとリリースタグで提供する。 |
| アプリ名 / UI | 表示名は **VRC Stream Recorder**。設定画面・トレイ・通知は**日本語 / 英語切替**。既定は OS ロケール。 |
| リポジトリ | `TommyZ-7/vrc-stream-recorder` を CI・自動更新の更新元にする。 |
| 署名 | Ed25519 の自動更新署名キーを生成する。**Windows コード署名は未実装**（W11/W12）。Plan 3 の CI 署名フックは証明書 Secret が設定された場合のみ動き、未設定なら未署名のままにする。 |
| 音声の既定 | **VRChat 音声・マイクの両方を有効**。トラック構成は既定 1 系列ミックス。 |
| Modular Avatar | 対象外。 |

### 2.1 要件書からの逸脱・読み替え

1. **§2.1 Windows 10 build 20348**: 通常の Windows 10 クライアントに存在しないビルド番号であり、プロセス別ループバック API も Windows 11 以降でしか使えない。Windows 11 build 22000 以降に読み替える。
2. **§10.1 OSC ポート**: 要件書の「受信 9000 / 送信 9001」は VRChat の既定（VRChat が 9000 で受信、9001 へ送信）と逆。アプリは 9001 で受信し 9000 へ送信する。設定画面のラベルで方向を明示する。
3. **§5.3 / §15 HDR**: SDR のみ対応。HDR 入力は開始失敗＋通知。BT.709 SDR へのトーンマッピングは行わない。
4. **§14.1 / §15 コード署名**: 今回はコード署名を実施しない。Windows SmartScreen の警告が出る可能性がある。Plan 3 の CI 署名フックは証明書 Secret が設定された場合のみ動く。
5. **§6 音声の既定**: 要件書に明記漏れ。VRChat 音声・マイクの両方を既定で有効とする。
6. **GStreamer バージョン**: アプリは GStreamer 1.24 の API でビルドし、1.28 ランタイムで動作する。Windows と全 Linux パッケージ（deb / AppImage / tar.gz / Arch）は GStreamer 1.28.8 を必要プラグインだけ同梱し、Linux の GStreamer ランタイムパッケージには依存しない。Ubuntu 24.04 portable prefix は Vulkan-Headers の制約から Vulkan Video を無効化する。Arch はネイティブ GStreamer 1.28.8 を使うため、Arch のビルドが Vulkan 対応なら `vulkanh264enc` が候補になる。
7. **§2.3 Linux Intel QSV**: 要件書は Linux の Intel ゼロコピー経路として `qsvh264enc` を挙げるが、本設計では Linux の Intel / AMD ゼロコピー経路を VAAPI (`vah264enc`) とし、QSV は Windows 専用とする（§8.3 の表）。Linux 向け `qsvh264enc` は Plan 1 では実装しない。この相違は承認済みの設計判断として扱う。

### 2.2 検証上の制約

- 開発環境は Linux のみで、Windows の実機確認は**受け入れ時の一度**しかできない。Windows 実装は CI、ユニットテスト、`spout2-test-sender`、`--check`、`--test-source` を組み合わせ、実機依存の不具合を最小化する。
- Windows 実機の GPU は **AMD**。`amfh264enc` を主経路として検証する。NVIDIA / Intel 経路は実装するが、実機未検証として受け入れマトリクスに明記する。
- Linux に実 VRChat / Spout2PW はない。映像はテストソース、音声は `pw-play` の再生ストリームで検証する。実 VRChat での最終確認は別途必要。
- このため、Windows / VRChat 実機に依存する受け入れ項目は「実装完了」と「実機確認済み」を分けて記録する。

## 3. スコープ

### 3.1 ゴール

- Windows 11 / Linux x86_64 で、Spout2 映像と音声を fMP4 に録画できる。
- GPU ゼロコピー経路を優先し、利用できない場合は CPU 変換・CPU エンコードへフォールバックできる。
- タスクトレイ常駐、設定画面、OSC 制御、自動起動、自動更新、診断情報を提供する。
- 異常終了時も、最後まで完了したフラグメントまでは再生できる。

### 3.2 非ゴール

- ライブストリーミング、プレビュー表示、配信。
- macOS / ARM。
- Proton の自動検出・切り替え、Spout2PW の自動導入。
- ログファイル出力。
- 異常終了後の自動録画再開。
- 映像のみの録画への自動フォールバック。
- Modular Avatar セットアップキット。

### 3.3 アンチゴール

- 空のファイルや壊れた MP4 を残す。
- 音声ソースが利用できないのに、黙って無音トラックで録画を続ける（開始時）。
- 手動指定エンコーダが使えないのに、別のエンコーダへ黙って切り替える。
- 録画中の解像度変更で録画を止める、または OSC の録画状態を落とす。
- GPU 経路があるのに毎フレーム CPU へ読み戻す。

## 4. 全体アーキテクチャ

### 4.1 プロセス / スレッド

> **注記（2026-12-21）**: 以下の単一プロセス構成は歴史的経緯として残す。プロセス所有権は
> `docs/superpowers/specs/2026-12-21-daemon-gui-separation-design.md` により、
> 録画デーモンと設定 GUI の別プロセス構成へ置き換えられた。

```
main thread
  └─ app shell event loop
       ├─ tray: 設定を開く / 開始 / 停止 / 終了 を受信
       ├─ settings window (eframe::run_native) を必要時だけ生成
       └─ controller からの状態スナップショットを UI に渡す

controller thread
  ├─ 状態機械 (Idle / Starting / Recording / Stopping / Error)
  ├─ 録画パイプラインの構築・EOS・破棄
  ├─ 5 秒入力消失ウォッチドッグ
  ├─ 空き容量監視
  ├─ 解像度変更の分割処理
  └─ tray / OSC / UI からのコマンドを直列処理

worker threads
  ├─ GStreamer bus poll
  ├─ OSC UDP receive (127.0.0.1)
  ├─ single-instance local socket listener
  ├─ PipeWire app-audio capture (Linux)
  └─ update check / download (オンデマンド)
```

- **メインスレッド**は eframe のイベントループを必要時だけ動かす。設定画面を閉じたら eframe を破棄し、待機ループに戻る。Windows / Linux では eframe をメインスレッドで生成する。
- **controller** は録画に関する唯一の書き込み主体。UI / トレイ / OSC はコマンドを送るだけで、GStreamer を直接触らない。
- **状態スナップショット**は `Arc<RwLock<AppSnapshot>>` で共有し、UI とトレイが読む。録画経過時間は snapshot の開始時刻から計算する。
- GStreamer の bus は専用スレッドで `timed_pop_filtered` し、ERROR / EOS / WARNING を controller へ送る。GLib メインループは使わない。

### 4.2 クレート構成

```
Cargo.toml                 workspace
crates/
  app/                     bin: vrc-stream-recorder, 起動・配線・CLI
  core/                    config, state machine, RecordingPlan, errors, traits
  gstpipe/                 GStreamer パイプライン構築、probe、bus、caps 計算
  platform/                プラットフォーム共通型・trait 定義
  platform-windows/        spout probe, WASAPI, Win32 tray/notify, autostart, paths
  platform-linux/          PipeWire registry / app capture, ksni tray, notify, autostart, paths
  ui/                      egui 設定画面、i18n、フォント
  updater/                 GitHub Releases 確認、Ed25519 検証、適用
  diagnostics/             リングバッファ、log::Log 実装
  ipc/                     single instance / show-settings
  spout2src/               Windows 専用 C++ GStreamer プラグイン (gstspout2.dll)
  test-support/            fake clock, fake disk, テスト用 source
```

- `core` は GStreamer に依存しない（状態機械・設定・命名・ビットレート計算・OSC の純粋ロジック）。
- `gstpipe` は GStreamer に依存し、プラットフォームから渡された source element を組み立てる。
- `platform-*` は `cfg(target_os)` で選択。Windows 専用コードは Linux CI ではコンパイルされない。
- `spout2src` は Windows でのみビルドし、`gstspout2.dll` を `lib/gstreamer-1.0/` に配置する。

### 4.3 主要 trait

```rust
trait VideoInput {
    fn probe(&self) -> Result<VideoInputInfo, StartError>;
    fn build_src(&self, plan: &RecordingPlan) -> Result<gst::Element, StartError>;
    fn last_new_frame(&self) -> Option<Instant>;   // ウォッチドッグ用
}

trait AudioInput {
    fn probe(&self, cfg: &AudioConfig) -> Result<AudioProbe, StartError>;
    fn build_src(&self, cfg: &AudioConfig) -> Result<AudioSource, StartError>;
}

trait Tray { fn set_state(&self, snapshot: &AppSnapshot); }
trait Notifier { fn notify(&self, n: &Notification); }
trait Autostart { fn is_enabled(&self) -> bool; fn set(&self, on: bool) -> Result<(), Error>; }
trait Paths { fn config_dir(&self) -> PathBuf; fn default_videos_dir(&self) -> PathBuf; }
trait DiskSpace { fn available(&self, path: &Path) -> Result<u64, Error>; }
trait Clock { fn now(&self) -> Instant; }              // テスト用
```

`AudioSource` は GStreamer element と、必要なら PipeWire キャプチャのハンドル（停止時に drop する）を持つ。

## 5. 検討した方式

### 5.1 Windows 映像入力（Spout2）

| 方式 | 内容 | 評価 |
|---|---|---|
| **A. 独自 C++ `spout2src`（採用）** | Spout2 SDK (SpoutDX) で `VRCSender1` を受信し、D3D11 テクスチャを `GstD3D11Memory` のバッファへ GPU コピー。C++ の GStreamer プラグインとして `gstspout2.dll` をビルド。 | GStreamer の D3D11 API と Spout2 SDK を直接使える。キードミューテックス・アダプタ一致・CFR を要素内で制御できる。ビルドは MSVC + GStreamer SDK が必要。 |
| B. Rust プラグイン + 生 FFI | `spout2-rs` 等でテクスチャを取り、`GstD3D11Memory` を手書き FFI で扱う。 | Rust 単一言語だが、GstD3D11 の非公開 API バインディングが不安定。デバッグが難しい。 |
| C. CPU 読み戻し | `ReceiveImage` で CPU にコピーし `appsrc` へ。 | 実装は簡単だが「GPU ゼロコピー優先」に反する。フォールバック専用。 |

**採用: A**。C は採用しない（CPU フォールバックは D3D11 テクスチャを `d3d11download` で CPU へ落として行う）。ゼロコピーが交渉できない場合も同じ経路を使う。

### 5.2 Linux VRChat 音声

| 方式 | 内容 | 評価 |
|---|---|---|
| **A. PipeWire 仮想 sink + アプリポートリンク（採用）** | `pipewire` crate で VRChat の playback node を探し、`Audio/Sink/Internal` の仮想 sink を作成。VRChat の出力ポートを仮想 sink の入力ポートへ追加リンクする（既定 sink へのリンクは維持）。仮想 sink の monitor をキャプチャし `appsrc` へ。 | OBS の Application Audio Capture と同じ方式。VRChat だけを録音でき、スピーカー出力も維持される。PipeWire の低レベル API 実装が必要。 |
| B. 既定 sink の monitor | `pipewiresrc` でデスクトップ全体を録音。 | VRChat 以外の音が混ざる。要件違反。 |
| C. PulseAudio loopback | `pulsesrc` + module-loopback。 | VRChat のストリーム移動が必要で侵襲的。PipeWire ネイティブでない。 |

**採用: A**。

### 5.3 UI / トレイ

| 方式 | 内容 | 評価 |
|---|---|---|
| **A. egui/eframe + Win32 tray + ksni（採用）** | 設定画面は egui。Windows トレイは `windows` crate で Win32 を直接実装し、バルーン通知も制御。Linux は `ksni` (StatusNotifierItem)。 | 単一バイナリ、WebView 不要、日本語フォント同梱が容易。Win32 トレイ実装は自前だが要件が小さい。 |
| B. Slint | 宣言的 UI。 | 日本語フォント・動的リストは可能だが、egui よりビルド・配布の検証が増える。 |
| C. Tauri | Web UI。 | WebView2 / WebKitGTK 依存。常駐アプリには過剰で、Linux の WebKitGTK 互換性リスクが大きい。 |

**採用: A**。Windows の通知は `Shell_NotifyIconW` の `NIF_INFO` バルーン、Linux は `notify-rust`（freedesktop 通知）を使う。

### 5.4 GStreamer の配布

| 方式 | 内容 | 評価 |
|---|---|---|
| **A. 全 OS に GStreamer 1.28.8 を同梱（採用）** | Windows: 公式 1.28.8 ランタイムを必要プラグインだけ同梱。Linux: Ubuntu 24.04 CI で 1.28.8 の portable prefix をビルドし、deb / AppImage / tar.gz が同梱する。Arch は Arch のネイティブ GStreamer 1.28.8 を private runtime として同梱する。deb / Arch は `/opt/vrc-stream-recorder/` に置き、`/usr/bin` wrapper から起動する。 | 全 Linux で機能と挙動が揃い、利用者の GStreamer 導入が不要。Ubuntu portable prefix は Vulkan Video を含めない（Vulkan-Headers 制約）。Arch はネイティブビルドが Vulkan 対応なら利用可能。パッケージサイズと GPL/LGPL 対応ソースの管理は増える。 |
| B. OS ごとに最適化 | システム提供と同梱を混在させる。 | Ubuntu の標準と互換だが、利用者ごとに挙動が変わり、Vulkan Video の有無も環境で分かれる。2026-12-09 のユーザー判断で不採用。 |
| C. 全てシステム依存 | GStreamer を利用者に導入してもらう。 | 要件違反。 |

**採用: A**。Linux の GStreamer ランタイムパッケージへの依存は持たない。PipeWire デーモン、GPU ドライバー、X11 / Wayland / GL はホスト提供とする。

### 5.5 自動更新

| 方式 | 内容 | 評価 |
|---|---|---|
| **A. 独自の署名付き `latest.json` + 適用ヘルパー（採用）** | GitHub Releases に `latest.json` と `.sig` を置き、Ed25519 で検証。Windows は Inno Setup のサイレント実行、AppImage は自己置換、deb/Arch は `pkexec` でパッケージ適用、tar.gz はヘルパーで置換。 | 要件の「確認付き適用・検証」を満たす。実装量は多いが制御できる。 |
| B. `self_update` crate | GitHub Releases の資産をダウンロードして自己置換。 | Linux の deb/Arch を扱えず、署名検証の要件を満たしにくい。 |
| C. 通知のみ | 更新があると通知し、手動でインストール。 | 「適用」の受け入れ基準を満たさない。 |

**採用: A**。

## 6. Windows 実装

### 6.1 OS チェック

- 起動時に `RtlGetVersion` で build >= 22000 を確認する。満たさない場合は起動せず、エラーダイアログを出す。
- インストーラ (Inno Setup) でも `MinVersion=10.0.22000` を設定する。
- 要件書の「Windows 10 build 20348 以降」は Windows 11 に読み替える。

### 6.2 映像入力 `spout2src`

- 送信元名: `VRCSender1`（固定。設定画面の診断に表示）。
- 受信:
  - Spout2 SDK の `SpoutDX` を使い、`VRCSender1` の共有テクスチャを開く。
  - GStreamer の `GstD3D11Device` を作成し、Spout の共有テクスチャと同じアダプタ（LUID）に一致させる。一致しない場合は開始失敗とし、「VRChat と本アプリを同じ GPU に設定してください」と通知する。
  - `SpoutDX::ReceiveTexture` でキードミューテックスを取得し、Spout 内部の受信テクスチャへ GPU コピーする。さらに GStreamer のバッファプールから取得した `GstD3D11Memory` のテクスチャへ `CopyResource` する。CPU 読み戻しは行わない。
  - バッファには `GstVideoMeta`（幅・高さ・フォーマット）と PTS / duration を設定する。
- 出力 caps:
  - `video/x-raw(memory:D3D11Memory),format={BGRA,RGBA},width=[720..3840],height=[720..2160],framerate=[30/1,60/1]`
  - 送信側のネイティブフォーマットをそのまま広告し、`d3d11convert` でエンコーダ入力（NV12 など）へ変換する。
  - BGRx は非対応。GStreamer の BGRx は DXGI 87 に対応する一方、実送信の BGRx は DXGI 88 で、`CopyResource` が成立しないため開始失敗にする。
  - RGB10A2 / 16-bit float など 10-bit 以上のフォーマットは、HDR シグナルとして SDR 非対応の開始失敗にする（VRChat の通常出力は 8-bit BGRA）。
- CFR:
  - 要素は `framerate` プロパティ（30/60）で固定周期にフレームを出す。新しい送信フレームがない周期は、最後の受信テクスチャを新しいバッファへコピーして出力する（フレーム複製）。
  - 出力フレーム数ではなく、フレームの生存時刻を `last-frame-time` プロパティで公開する。Spout のフレームカウントが有効で送信側カウンタが進む場合は「新規送信フレームの時刻」、既定のフレームカウント無効時は「最後に受信処理が成功した時刻」であり、送信者が消えると更新が止まる。controller のウォッチドッグはこれを見る。
- 解像度変更:
  - 送信側の解像度が変わると `spout2src` が caps を再ネゴシエーションする。controller は src pad の CAPS イベントで変更を検知する。
  - 検知用の pad probe は、CAPS 変更後のバッファを `GST_PAD_PROBE_DROP` で止め、controller が現行ファイルを EOS で確定するまで下流へ流さない。これにより、固定 caps の下流でネゴシエーションエラーが起きるのを防ぐ。分割後は新しい解像度でパイプラインを作り直す。
- 送信者が消えた場合:
  - 要素は最後のフレームを出し続け、`last-frame-time` を更新しない。controller が 5 秒で自動停止する。
- 事前確認:
  - Spout の共有メモリ送信者リストに `VRCSender1` が存在すること。
  - 解像度が 720p〜2160p の範囲であること。
  - HDR / 10-bit 以上でないこと。
  - アダプタ LUID が取得できること。

### 6.3 音声入力

- VRChat 音声:
  - `sysinfo` で `VRChat.exe` の PID を探す。複数ある場合は、デフォルト出力デバイスにアクティブな render session を持つものを選ぶ。
  - `wasapi2src loopback=true loopback-mode=include-process-tree loopback-target-pid=<pid> low-latency=false` を使う。
  - 開始前に WASAPI の `IAudioSessionManager2` で対象 PID のアクティブな render session を確認する。PID は見つかるが render stream がない場合は開始失敗。
- マイク:
  - GStreamer の `DeviceMonitor` で `Audio/Source` を列挙し、設定で選択されたデバイスを `wasapi2src device=<id>` で開く。既定は OS の既定入力。
- 音声フォーマット:
  - `audioconvert ! audioresample ! audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved` に正規化。モノラルは `audioconvert` でステレオへ拡張。
- 音量:
  - `volume` 要素の線形値で適用。UI は dB（-60〜+12 dB、既定 0 dB）で表示し、`10^(dB/20)` に変換する。
- リミッター:
  - `audiodynamic mode=compressor characteristics=hard-knee ratio=20 threshold=0.891`（約 -1 dBFS）をピークリミッターとして使う。ルックアヘッドは持たない。将来、必要なら独自の `peaklimiter` 要素へ置き換える。

### 6.4 トレイ / 通知 / 自動起動

- トレイは Win32 の `Shell_NotifyIconW` を専用スレッドで実装する。
  - アイコン: 待機（灰）、録画中（赤）、エラー（黄）。
  - ツールチップ: 状態 + 録画経過時間。
  - メニュー: 録画開始 / 録画停止 / 設定を開く / 保存先フォルダを開く / アップデートを確認 / 終了。
  - 左クリック: 設定を開く。右クリック: メニュー。
  - バルーン通知: `NIF_INFO`。録画開始失敗、入力消失、容量不足、確定エラー、その他の異常停止。
- 自動起動:
  - `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` に `"<exe path>" --autostart` を登録。既定オフ。
  - アンインストール時に削除する。
- 二重起動:
  - `interprocess` のローカルソケット（名前付きパイプ）で `show-settings` を送り、新プロセスは終了。既存プロセスは設定画面を開いてフォーカスする。

### 6.5 インストーラ / 配布

- Inno Setup。`PrivilegesRequired=lowest`、`DefaultDirName={localappdata}\Programs\VRCStreamRecorder`。
- 管理者権限不要。ユーザー単位。
- スタートメニューのショートカット、任意のデスクトップショートカット、任意の自動起動タスク。
- アンインストーラは `HKCU` の Run キーとインストールファイルを削除。設定ファイルは残す（再インストール時に引き継ぐ）。
- コード署名は今回行わない。W11/W12 のアプリ配布物は未署名であり、Plan 3 の installer は `WINDOWS_CERT_PFX` / `WINDOWS_CERT_PASSWORD` が設定された場合のみ `signtool` を実行する。
- GStreamer 1.28 ランタイムを `gst/` に同梱し、必要プラグインだけ残す。`GST_PLUGIN_SYSTEM_PATH` を同梱パスに固定し、システムの GStreamer を読み込まない。
- `gstspout2.dll` を `gst/plugins/` に配置。
- ライセンスファイル（GStreamer LGPL、x264 GPL、Spout2 BSD、フォント OFL）と GPL 対応ソースの提供方法を同梱。

## 7. Linux 実装

### 7.1 映像入力

- Spout2PW が PipeWire に公開する映像ノードを探す。
  - `pipewire` crate の registry で `media.class = Video/Source` のノードを列挙し、`node.name` / `node.description` に `VRCSender1` または `Spout2PW` を含むものを選ぶ。
  - 見つからない場合は開始失敗＋トレイ通知。入力が現れるまで待機しない。
- パイプライン:
  - ゼロコピー: `pipewiresrc target-object=<node>` → `vapostproc` → `vah264enc`
  - NVIDIA: `pipewiresrc` → `videoconvert` → `videoscale` → `videorate` → `nvh264enc`（CPU コピー経由。GPU エンコードは維持）
  - CPU: `pipewiresrc` → `videoconvert` → `videoscale` → `videorate` → `x264enc`
- DMABuf:
  - `pipewiresrc` の caps が `video/x-raw(memory:DMABuf),format=DMA_DRM` のとき、`vapostproc` / `vah264enc` が受け付けられるか試す。
  - DRM fourcc / modifier が一致しない、または VAAPI デバイスが一致しない場合は CPU フォールバックへ切り替える。
- HDR:
  - caps の `colorimetry` が BT.2020 / SMPTE2084 (PQ) / ARIB-STD-B67 (HLG) の場合、SDR 非対応として開始失敗＋通知。
- 解像度変更:
  - `pipewiresrc` の src pad の CAPS イベントで検知し、ファイル分割。

### 7.2 VRChat 音声（アプリ単位キャプチャ）

- `pipewire` crate で以下を行う専用モジュール `pipewire-app-capture`:
  1. registry で playback node（`media.class = Stream/Output/Audio`）と client を列挙する。
  2. client の `application.process.binary` / `application.name` が `VRChat.exe` / `VRChat` を含む node を対象にする。見つからない場合は開始失敗。
  3. `Audio/Sink/Internal` の仮想 sink を作る。`node.name = vrc-stream-recorder-capture`、`audio.position = [FL, FR]`、`node.virtual = true`、`node.description = VRC Stream Recorder Capture`。
  4. VRChat の各出力ポートから仮想 sink の入力ポートへ `pw_core_create_link` でリンクする。VRChat と既定 sink の既存リンクは維持する。
  5. 仮想 sink の monitor を `stream.capture.sink = true` でキャプチャする `pw_stream` を作り、F32LE / 48 kHz / stereo のサンプルをリングバッファ経由で GStreamer の `appsrc` へ push する。
- `appsrc` の caps: `audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved`。`is-live=true`、`format=time`。PTS は録画開始からのサンプル数で計算し、映像のパイプラインクロックと揃える。
- 録画中に VRChat の音声 node が消えた場合:
  - 音声ソースの異常として録画を自動停止し、ファイルを確定して通知する（「その他の異常停止」）。無音で継続しない。
- 設定画面の「VRChat 音声ソース」:
  - `自動検出` または現在の playback node を選択。VRChat 起動中に更新できる。選択した node が消えた場合は開始失敗。

### 7.3 マイク

- `pulsesrc`（PipeWire の PulseAudio 互換）でデバイスを開く。`DeviceMonitor` で `Audio/Source` を列挙し、設定で選択されたデバイスを使う。既定は OS の既定入力。
- モノラルは `audioconvert` でステレオへ拡張。48 kHz / F32LE に正規化。

### 7.4 トレイ / 通知 / 自動起動

- トレイ: `ksni` の StatusNotifierItem。
  - アイコン: 待機 / 録画中 / エラー。
  - メニュー: Windows と同じ。
  - 左クリック (`activate`): 設定を開く。
- 通知: `notify-rust`。通知デーモンがない場合は診断に記録して続行する。
- 自動起動: `$XDG_CONFIG_HOME/autostart/io.github.tommyz7.VRCStreamRecorder.desktop` を書き込む。既定オフ。
  - AppImage の場合は `$APPIMAGE --autostart`、deb は `/usr/bin/vrc-stream-recorder --autostart`、tar.gz は実行ファイルの絶対パス。
- GNOME で SNI 拡張がない場合、トレイが表示されないことがある。README で案内する。

### 7.5 配布

| 形式 | 内容 |
|---|---|
| deb | Ubuntu 24.04 LTS。`/usr/bin/vrc-stream-recorder` wrapper、`/opt/vrc-stream-recorder/` の private GStreamer 1.28.8 runtime、`/usr/share/applications/...desktop`、アイコン。`Depends` は libva / libdrm / X11 / Wayland / GL / libnotify などホスト ABI のみ。`gstreamer*` / `gst-plugins-*` / `gst-plugin-*` への依存は持たない。PipeWire デーモンは `Recommends`。 |
| AppImage | Ubuntu 24.04 ビルド。CI でビルドした GStreamer 1.28.8 prefix（Vulkan Video なし）と必要プラグインを同梱。`GST_PLUGIN_SYSTEM_PATH` を同梱先に固定し、`GST_REGISTRY` はユーザーのキャッシュに置く。 |
| tar.gz | AppImage 相当のファイル構成を展開する portable 版。同じ GStreamer 1.28.8 runtime を同梱。 |
| Arch pkg | `PKGBUILD`。runtime `depends` から GStreamer を削除し、Arch のネイティブ GStreamer 1.28.8 を `/opt/vrc-stream-recorder/` に private runtime として置く。GStreamer の開発/プラグインパッケージは `makedepends` のみ。Vulkan Video は Arch のネイティブビルドが提供する場合だけ候補。 |

- 全 Linux パッケージが GStreamer 1.28.8 を同梱する。Ubuntu portable prefix は Vulkan Video を無効化し、`vulkanh264enc` は含めない。Arch はネイティブ GStreamer が Vulkan 対応なら候補になる。README に明記する。
- x264enc は GStreamer 1.28.8 のプラグインとして同梱。GPL 表示と対応ソース提供を同梱する。
- PipeWire デーモン、GPU ドライバー、X11 / Wayland / GL はホスト提供。private runtime は glibc / X11 / Wayland / GL を除く ELF 依存を同梱する。

## 8. 録画パイプライン

### 8.1 映像チェーン

```
Windows:
  spout2src ! d3d11convert ! capsfilter ! <hw encoder> ! h264parse ! queue ! mp4mux
  (CPU fallback: spout2src ! d3d11download ! videoconvert ! videoscale ! videorate ! x264enc ...)

Linux:
  pipewiresrc ! vapostproc ! videorate ! capsfilter ! vah264enc ! h264parse ! queue ! mp4mux
  (CPU/NVIDIA: pipewiresrc ! videoconvert ! videoscale ! videorate ! <encoder> ...)
```

- **CFR**: Windows は `spout2src` が出力 fps でフレームを生成する。Linux は `videorate` を使う。`videorate` が DMABuf を保持できない場合は、`vapostproc` の後に `videorate` を置き、必要なら CPU フォールバックする（実装時に検証）。
- **解像度上限**: 入力解像度と設定上限から、アスペクト比を維持した出力サイズを計算する。偶数に丸める。上限以下なら入力をそのまま使う。`capsfilter` で固定サイズを指定し、`d3d11convert` / `vapostproc` が GPU で縮小する。
- **色**: 出力は BT.709 SDR。`colorimetry=bt709`、`range=limited|full` を caps に設定し、エンコーダの VUI と一致させる。ffprobe で `color_range` / `color_space` / `color_primaries` / `color_transfer` を検証する。
- **プロファイル / レベル**: `video/x-h264,profile=high`。2160p60 は level 5.2 を目標にし、エンコーダが自動設定する。手動で level を指定できるプロパティがある場合は設定する。受け入れテストで ffprobe の `level` を確認する。
- **GOP**: 最大キーフレーム間隔 2 秒。`key-int-max = fps * 2`（x264enc）、`gop-size`（openh264enc）、`key-int-max` / `gop-size` をエンコーダ仕様に応じて設定する。
- **ビットレート**: 自動は要件 §5.4 の表を使う。手動は Mbps。エンコーダごとに単位（kbit/s / bit/s）が異なるため、`EncoderSpec` にプロパティ名と単位を持つ。
- **VUI**: ハードウェアエンコーダが caps から VUI を設定しない場合は、エンコーダの `range` / `colorprim` / `transfer` / `colormatrix` プロパティを設定する。実装時に各エンコーダで ffprobe 検証する。

### 8.2 音声チェーン

```
VRChat source ─┐
               ├─ audioconvert ! audioresample ! caps(F32LE/48k/stereo) ! volume ! limiter ─┬─ (mix) ─ audiomixer ─ limiter ─ aacenc ─ aacparse ─ queue ─ mux
Mic source ────┘                                                                          └─ (dedicated) ─ aacenc ─ aacparse ─ queue ─ mux
```

- 1 系列: `mix(VRChat, mic)` の 1 トラック。両方無効なら無音トラック。
- 2 系列: VRChat トラック、マイクトラック。無効なソースのトラックは `audiotestsrc wave=silence` で無音を生成して保持する。
- 3 系列: ミックストラック、VRChat トラック、マイクトラック。無効なソースの専用トラックは無音。
- 音声ソースが有効なのに利用できない場合は開始失敗。無効なソースはチェックしない。
- 両方無効の場合でも、設定されたトラック構成どおりに無音トラックを生成する（映像のみにはしない）。
- AAC: `aacenc profile=lc bitrate=192000`。`aacparse` を挟む。出力は 48 kHz / stereo。
- リミッター: 各ソーストラックとミックス後に適用。`audiodynamic` のコンプレッサーをピークリミッターとして使う。
- 音量: `volume` 要素。既定 0 dB。
- 同期: live source の PTS とパイプラインクロックを使う。`appsrc` は録画開始からのサンプル数で PTS を設定。`mp4mux` がインターリーブする。A/V ずれのテスト（拍手音）を受け入れに含める。必要なら `queue` の `max-size-time` を調整する。

### 8.3 エンコーダ選択

`EncoderSpec` の候補:

| OS | 優先 | 要素 | ゼロコピー | 備考 |
|---|---:|---|---|---|
| Windows | 1 | `nvd3d11h264enc` | D3D11 | NVIDIA アダプタ一致時 |
| Windows | 2 | `amfh264enc` | D3D11 | AMD アダプタ一致時 |
| Windows | 3 | `qsvh264enc` | D3D11 | Intel アダプタ一致時 |
| Windows | 4 | `mfh264enc` | D3D11 / MF | 汎用 |
| Windows | 5 | `x264enc` | CPU | フォールバック |
| Linux | 1 | `vah264enc` | DMABuf/VA | Intel / AMD |
| Linux | 2 | `nvh264enc` | CPU コピー | NVIDIA |
| Linux (Arch native only) | 3 | `vulkanh264enc` | Vulkan | Arch GStreamer が Vulkan 対応の場合のみ |
| Linux | 4 | `x264enc` | CPU | フォールバック |

- 自動モード:
  1. 入力のアダプタ / メモリ種別を確認。
  2. 候補の factory 存在、sink caps、デバイス初期化をテストパイプラインで確認。
  3. 最初に成功した候補を採用。
  4. 全て失敗したら開始失敗。
- 手動モード:
  - 指定エンコーダだけを試す。失敗したら開始失敗。別エンコーダへフォールバックしない。
- 診断に「映像入力 → 変換 → エンコーダ」「ゼロコピー / CPU フォールバック」を表示する。CPU フォールバックは録画開始ごとに通知しない。
- エンコーダのプロパティは `gst-inspect` のメタデータを実行時に調べ、存在するものだけ設定する。単位の違いは `EncoderSpec` で吸収する。`vulkanh264enc` は既定の CQP ではビットレートを守らないため `rate-control=vbr` を、`nvh264enc` は `rc-mode=vbr` を、それぞれ bitrate より先に設定する。`vah264enc` も `rate-control=vbr` と `target-percentage=100` を使う。
- Linux では QSV (`qsvh264enc`) を使わない。Intel / AMD の Linux ゼロコピー経路は VAAPI (`vah264enc`) とする（§2.1-7）。

### 8.4 ファイル出力

- `mp4mux fragment-duration=5000 streamable=true`。`fragment-mode` は既定。
- `filesink` で出力。`queue` を各トラックに入れる。
- 異常終了時に保証されるのは最後に完了したフラグメントまで。5 秒のフラグメントで最大約 5 秒を失う。
- ファイル名:
  - 既定 `VRChat_%Y%m%d_%H%M%S.mp4`（ローカル時刻）。
  - 同名が存在する場合は拡張子の前に `_001`, `_002` を付ける。
  - 設定でテンプレート変更可能。`strftime` 記法。`/`、`\`、`..`、Windows の禁止文字を拒否する。拡張子がなければ `.mp4` を付ける。
  - テンプレートに絶対パスやディレクトリ区切りを許可しない。
- 保存先:
  - Windows: `%USERPROFILE%\Videos\VRChat`
  - Linux: `$XDG_VIDEOS_DIR/VRChat`、未設定なら `~/Videos/VRChat`
  - 設定で変更可能。存在しなければ作成する。作成・書き込み不可なら開始失敗。
- 開始失敗時は作成したファイルを削除する。空ファイルを残さない。
- 解像度変更時:
  - 現在のファイルを EOS で確定し、新しいファイル名で録画を継続する。
  - OSC の録画状態は true のまま。チャットボックスの開始/停止メッセージは出さない。
  - 新しいファイルの開始に失敗した場合は、録画を終了し、通知して OSC を false にする。

## 9. 状態遷移・異常系

### 9.1 状態

```rust
enum State {
    Idle,
    Starting { step: StartStep },
    Recording { session: RecordingSession },
    Stopping { reason: StopReason },
    Error { message: String, detail: String },
}
```

- `Error` はトレイのエラーアイコン、ツールチップ、設定画面のステータスに表示する。次の開始操作で `Starting` に遷移できる。
- 録画経過時間は `RecordingSession.started_at` から計算する。

### 9.2 開始

1. 単一インスタンス確認（プロセス起動時に実施済み）。
2. 映像入力の存在確認（Spout sender / PipeWire node）。
3. 有効な音声ソースの存在確認（WASAPI session / PipeWire node / mic device）。
4. 出力先の空き容量確認（`available >= threshold + 1 GiB`）。
5. エンコーダと変換経路の確定（プローブ）。
6. パイプライン構築。
7. ファイルを開く（`filesink` の location 設定）。
8. `PAUSED` へ遷移し、ASYNC_DONE を待つ（タイムアウト 10 秒）。
9. `PLAYING` へ遷移。
10. `Recording` へ。OSC true、チャットボックス開始、トレイ更新。

- いずれかで失敗:
  - パイプラインを `NULL` にし、作成したファイルを削除する。
  - `Error` へ遷移し、トレイ通知（概要 + 診断に詳細）。
  - OSC の REC を false に戻す。
  - チャットボックスにはエラーを出さない。

### 9.3 停止

- トリガー: トレイ、OSC、アプリ終了、自動停止。
- `EOS` を送り、bus の EOS を待つ（タイムアウト 10 秒）。
- `NULL` へ遷移し、ファイルを閉じる。ファイルサイズ > 0 を確認する。
- `Idle` へ。OSC false。チャットボックス停止（明示的な停止のみ）。トレイ更新。
- EOS タイムアウト / 確定エラー:
  - `NULL` へ強制遷移し、通知「ファイル確定エラー」。
  - 可能ならファイルを残す（最後の完全なフラグメントまで再生可能）。
- 終了時:
  - 録画中なら停止・確定してからプロセスを終了する。30 秒でタイムアウトしたら通知して終了する。

### 9.4 入力消失

- `spout2src` / `pipewiresrc` の新規フレーム時刻を 250 ms 間隔で確認する。
- 5 秒連続で新規フレームがない場合:
  - 録画を自動停止し、EOS で確定する。
  - トレイ通知「映像入力が 5 秒間途切れたため録画を停止しました」。
  - OSC false。
  - 自動再開しない。
- 5 秒以内に復帰した場合は継続する。
- 音声ソースの消失は「その他の異常停止」として停止・確定・通知する（無音継続しない）。

### 9.5 空き容量不足

- 録画中 2 秒間隔で `available_space` を確認する。
- 閾値（既定 5 GB、設定は整数 GB）を下回ったら:
  - 自動停止・確定。
  - トレイ通知。
  - OSC false。
  - 自動再開しない。
- 開始時は `threshold + 1 GiB` 以上を要求する。

### 9.6 解像度変更

- 映像 src pad の CAPS イベントで幅・高さの変更を検知する。
- 検知用 pad probe は、CAPS 変更後のバッファを `GST_PAD_PROBE_DROP` で止める。controller は `StopReason::ResolutionSplit` で現在のファイルを EOS 確定し、新しいファイルで録画を継続する。
- 状態は `Recording` のまま。OSC は true のまま。チャットボックスは出さない。
- 短時間に連続して解像度が変わる場合は、停止処理中の最新の解像度だけを採用する。
- 分割後の開始に失敗した場合は、エラー停止として扱う。

### 9.7 アプリ終了 / 二重起動

- 終了コマンド: 録画中なら停止・確定してから終了。設定画面が開いていれば閉じる。
- 二重起動: 既存インスタンスに `show-settings` を送り、新プロセスは終了。既存インスタンスは設定画面を開いてフォーカスする。
- OS の終了 / ログオフ:
  - Windows は `WM_QUERYENDSESSION` / `WM_ENDSESSION` を処理し、可能な範囲で停止・確定する。
  - Linux は SIGTERM / SIGINT を処理し、停止・確定する。

## 10. OSC / チャットボックス

### 10.1 通信

- 受信: `127.0.0.1:<listen_port>`（既定 9001）。ループバックのみにバインド。
- 送信: `127.0.0.1:<vrchat_input_port>`（既定 9000）。
- 設定画面のラベル:
  - 「VRChat 受信ポート（アプリ → VRChat）」= 9000
  - 「VRChat 送信ポート（VRChat → アプリ）」= 9001
- OSC 有効 / 無効。既定は有効。
- ポート変更は保存時に再バインドする。バインド失敗時はエラーを表示し、以前の設定を維持する。
- 受信ソケットが他のアプリに使われている場合は、設定画面に警告を表示する（録画自体は継続可能）。

### 10.2 パラメータ

| 目的 | 既定名 | 型 |
|---|---|---|
| 録画 | `VRCStreamCam_Record` | Bool |
| マイク | `VRCStreamCam_Mic` | Bool |
| VRChat 音声 | `VRCStreamCam_VRChatAudio` | Bool |

- アドレス: `/avatar/parameters/<name>`。
- 名前は設定で変更可能。`/`、空白、制御文字を拒否する。
- 初期値の扱い:
  - 最初にパラメータを受信した時点から 2 秒間を「初期スナップショット待ち」とする（アプリ起動時刻からではない）。この間に受信した値は記録するだけで、録画開始や音声設定の変更には使わない。これにより、起動時に VRChat が true を送っても録画を開始せず、音声の既定（両方有効）も維持する。
  - 2 秒経過後は、アプリが保持する直前の値との変化（エッジ）だけをコマンドとして扱う。録画の初期値は false、マイク / VRChat 音声の初期値は true。
- 録画 Bool:
  - false → true: 開始要求。
  - true → false: 停止要求。
  - 同じ値の連続受信では動作しない。
  - 開始失敗・自動停止時は false を書き戻す。
  - 実際の録画状態を VRChat へ書き戻す。
- マイク / VRChat 音声 Bool:
  - 録画中の変更は現在の録画では無視し、次の録画から反映する。
  - 録画していないときの変更は、次回の録画設定に反映する。
- 書き戻しのエコー:
  - 書き戻した値と同じ値を受信してもエッジではないため、ループしない。
- OSC 無効時は送受信しない。録画状態の書き戻しも行わない。

### 10.3 チャットボックス

- 既定: 録画開始 / 停止のみ表示。
- メッセージ例（UI 言語に追従）:
  - 開始: 「録画を開始しました」
  - 停止: 「録画を停止しました」
- 自動停止、開始失敗、解像度分割、アプリ終了時は表示しない。エラーはトレイのみ。
- 設定でオン / オフ。オフの場合は一切送らない。
- `/chatbox/input` を使用する。

## 11. 設定 / 設定画面

### 11.1 設定項目

`config.toml`（スキーマバージョン付き）:

```toml
schema_version = 1

[output]
dir = ""                       # 空なら OS 既定
filename_template = "VRChat_%Y%m%d_%H%M%S.mp4"
fps = 60                       # 30 | 60
resolution_cap = 2160          # 720 | 1080 | 1440 | 2160
color_range = "limited"        # limited | full
bitrate_mode = "auto"          # auto | manual
bitrate_mbps = 40.0            # manual 時
encoder = "auto"               # auto | <encoder id>

[audio]
vrchat_enabled = true
mic_enabled = true
vrchat_source = "auto"         # auto | node id / device id
mic_source = "auto"
vrchat_volume_db = 0.0
mic_volume_db = 0.0
track_layout = 1               # 1 | 2 | 3

[osc]
enabled = true
vrchat_input_port = 9000       # アプリ -> VRChat
listen_port = 9001             # VRChat -> アプリ
record_param = "VRCStreamCam_Record"
mic_param = "VRCStreamCam_Mic"
vrchat_audio_param = "VRCStreamCam_VRChatAudio"
chatbox = true

[system]
disk_threshold_gb = 5
autostart = false
auto_update = true
language = "auto"              # auto | ja | en
```

- 保存先: Windows `%LOCALAPPDATA%\VRCStreamRecorder\config.toml`、Linux `$XDG_CONFIG_HOME/vrc-stream-recorder/config.toml`（未設定なら `~/.config/...`）。
- アトミック書き込み（一時ファイル + rename）。壊れた場合は既定値で起動し、診断に記録する。
- バリデーション:
  - fps 30/60、解像度上限 720/1080/1440/2160、色レンジ limited/full。
  - ビットレート 1〜200 Mbps。
  - 空き容量閾値 1〜1000 GB の整数。
  - ポート 1〜65535。送受信が同じポートならエラー。
  - パラメータ名は `[A-Za-z0-9_]+`。
  - ファイル名テンプレートは空でない、パス区切りなし、禁止文字なし。
- 設定変更の適用:
  - 録画中に変更できない項目: fps、解像度上限、色レンジ、ビットレート、エンコーダ、音声ソース、トラック構成、音量（現在の録画に影響）。
  - 録画中に変更できる項目: OSC 有効/無効・ポート・パラメータ名・チャットボックス、空き容量閾値、自動起動、自動更新、言語。
  - 録画中に変更できない項目は UI で無効化し、「次の録画から適用」と表示する。
  - OSC のマイク / VRChat 音声トグルは、録画中は次回の録画設定として保持する。

### 11.2 設定画面

- eframe/egui。ウィンドウは必要時だけ生成し、閉じたら破棄する。
- タブ / セクション:
  - 出力: 保存先、ファイル名、fps、解像度上限、色レンジ、ビットレート、エンコーダ。
  - 音声: 有効/無効、ソース、音量、トラック構成。
  - OSC: 有効/無効、ポート、パラメータ名、チャットボックス。
  - システム: 空き容量閾値、自動起動、自動更新、言語、アップデート確認。
  - 診断: 状態、現在のエンコード経路、CPU フォールバック、最近の診断情報、コピー。
- ヘッダー: 状態バッジ（待機 / 開始処理中 / 録画中 / 停止処理中 / エラー）、録画経過時間、開始 / 停止ボタン。
- 録画中は影響する設定を無効化する。
- 保存 / 閉じる。保存時にバリデーションエラーをインライン表示する。
- 初回起動（設定ファイルがない場合）は設定画面を開く。`--autostart` では開かない。
- ウィンドウアイコン、タスクトレイアイコンを同梱する。

### 11.3 多言語

- 日本語 / 英語。既定は OS ロケール（`sys-locale`）。
- `locales/ja.toml`、`locales/en.toml` をバイナリに埋め込む。
- 設定変更で即時切替。トレイメニュー、通知、チャットボックスも追従する。
- 日本語フォントは Noto Sans JP（OFL）を同梱し、egui のフォールバックフォントに設定する。
- 翻訳キーの欠落をテストで検出する。

## 12. 診断

- ログファイルは作成しない。
- `diagnostics` クレートがメモリ上のリングバッファ（最大 2000 件 / 約 1 MB）を保持する。
- `log` クレートのカスタム `Log` 実装で、`info` / `warn` / `error` を記録する。既定レベルは `info`。`--debug` のときだけ stderr にも出す。
- 記録内容:
  - 起動、設定読み込み、OS / GStreamer バージョン。
  - 状態遷移と開始ステップ。
  - 映像入力 / 音声入力 / エンコーダの解決結果。
  - GStreamer の ERROR / WARNING 概要。
  - OSC のパラメータ変更（値の連続は間引く）。
  - ファイル分割、自動停止、容量チェック、更新確認。
- 設定画面の「診断」タブで表示し、クリップボードへコピーできる。
- トレイ通知は概要のみ。詳細は診断に残す。
- CPU フォールバックは録画開始ごとの通知ではなく、設定画面の「現在のエンコード経路 / CPU フォールバック状態」に表示する。
- GStreamer のレジストリキャッシュ（`gst-registry.bin`）はログではなくキャッシュとして許可する。保存先はアプリのキャッシュディレクトリ。
- パニック時はリングバッファに記録し、ワーカースレッドのパニックは controller が捕捉して録画を停止・確定する。プロセス全体のパニックは OS に任せる（fMP4 の最後の完全なフラグメントまでは残る）。

## 13. 配布 / 自動更新

### 13.1 バージョン / リポジトリ

- バージョンは SemVer。`Cargo.toml` の workspace version。
- 更新元: `https://github.com/TommyZ-7/vrc-stream-recorder/releases/latest`。
- 公開リポジトリを前提とする。プライベートの場合は更新にトークンが必要になるため、対象外。

### 13.2 リリース資産

```
VRCStreamRecorder-<ver>-windows-x86_64-setup.exe
VRCStreamRecorder-<ver>-linux-x86_64.AppImage
VRCStreamRecorder-<ver>-linux-x86_64.deb
VRCStreamRecorder-<ver>-linux-x86_64.tar.gz
VRCStreamRecorder-<ver>-linux-x86_64.pkg.tar.zst
VRCStreamRecorder-<ver>-source.tar.gz          (アプリ本体の GPL-3.0 対応ソース)
latest.json
latest.json.sig
SHA256SUMS
third-party-source/                             (GStreamer, x264 などの対応ソース)
```

- アプリ本体は GPL-3.0。リポジトリのタグと `-source.tar.gz` の両方で対応ソースを提供する。
- x264enc を含む GStreamer の GPL コンポーネントは、GPL-3.0 のアプリと組み合わせて同梱できる。GStreamer の LGPL 部分についてはライセンス表示とソース提供を行う。
- 配布物に `LICENSE`、`THIRD_PARTY_LICENSES`、GPL 対応ソースの入手先を同梱する。

`latest.json`:

```json
{
  "version": "0.1.0",
  "notes": { "ja": "...", "en": "..." },
  "assets": {
    "windows-x86_64": { "url": "...", "sha256": "...", "size": 123 },
    "linux-x86_64-appimage": { "url": "...", "sha256": "...", "size": 123 },
    "linux-x86_64-deb": { "...": "..." },
    "linux-x86_64-tar": { "...": "..." },
    "linux-x86_64-arch": { "...": "..." }
  }
}
```

- `latest.json` のバイト列に対する Ed25519 署名を `latest.json.sig` に base64 で置く。
- 公開鍵はバイナリに埋め込む。秘密鍵は GitHub Secrets に置き、リリースワークフローで署名する。
- 資産の SHA-256 を検証してから適用する。

### 13.3 更新確認 / 適用

- 既定で有効。起動 10 秒後と 24 時間ごとに確認する。
- オフライン / 失敗時は診断に記録し、通知しない（手動確認時を除く）。
- 更新が見つかったら:
  - 設定画面または小さな更新ウィンドウでバージョン・リリースノート・サイズを表示し、[更新] / [後で] を選ばせる。
  - トレイにも通知し、メニューに「アップデート vX.Y.Z を適用」を出す。
- 適用:
  - 録画中は適用しない。ユーザーが録画中に承認した場合は「録画終了後に適用」としてキューし、停止・確定後に適用する。
  - ダウンロード → SHA-256 / Ed25519 検証 → 適用。
  - Windows: Inno Setup を `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART` で実行。アプリは先に終了する。インストーラの `[Run]` で新バージョンを起動する。
  - AppImage: 現在の AppImage を一時ファイルに置換し、`chmod +x`、新プロセスを起動。
  - deb: `pkexec` で `apt-get install -y <file>`（失敗時は `dpkg -i`）。再起動。
  - Arch: `pkexec pacman -U --noconfirm <file>`。再起動。
  - tar.gz: 展開したヘルパーが旧プロセスの終了を待ち、インストールディレクトリを置換して再起動。書き込み不可ならエラーを表示。
  - 適用に失敗した場合は通知し、元のバージョンで継続する。
- 署名検証に失敗した資産は削除し、通知する。

### 13.4 コード署名

- 今回のリリースでは Windows コード署名を実施しない。SmartScreen の警告が出る可能性を README に明記する。
- Plan 3 の installer は `WINDOWS_CERT_PFX` / `WINDOWS_CERT_PASSWORD` が設定された場合のみ `signtool` で署名し、未設定なら未署名のままにする。
- 更新署名（Ed25519）は必須で実施する。

## 14. テスト / 受け入れ

### 14.1 ユニットテスト

- 設定の既定値・バリデーション・スキーマ移行・アトミック保存。
- ファイル名テンプレート、禁止文字、同名サフィックス、ローカル時刻。
- ビットレート表、解像度上限のアスペクト比計算（偶数丸め）。
- 状態機械: 開始ステップ、失敗時のクリーンアップ、停止理由、分割、自動停止、終了。
- OSC: エッジ検出、初期値無視、書き戻し、録画中の音声トグル無視、ポート設定。
- i18n: ja/en のキー一致。
- 更新: SemVer 比較、署名検証、改ざん検出、資産選択。
- 診断リングバッファの上限。

### 14.2 統合テスト（Linux / CI、GPU 不要）

- テストソース（`videotestsrc` / `audiotestsrc` / `appsrc`）で 6 秒録画し、ffprobe で検証:
  - H.264 High、指定 fps の CFR、BT.709、limited/full、指定解像度。
  - AAC-LC、48 kHz、stereo、192 kbps。
  - 1 / 2 / 3 トラック構成。
- 入力消失: テストソース停止 → 5 秒で自動停止、ファイル確定、通知、OSC false。
- 空き容量: fake disk provider で閾値割れ → 自動停止、確定、通知、OSC false。
- 解像度変更: `appsrc` で caps 変更 → 2 ファイルに分割、両方再生可能、OSC true のまま、チャットボックスなし。
- 開始失敗: 映像なし / 音声なし / 出力先不可 / 手動エンコーダなし / HDR シグナル → ファイルなし、通知、OSC false。
- 異常終了: SIGKILL 後、最後の完全なフラグメントまで ffmpeg でデコードできる。
- OSC: UDP で開始/停止、初期 true 無視、同一値連続、書き戻し。
- 二重起動: 2 プロセス目が show-settings を送って終了。
- 設定画面: 言語切替、録画中の無効化、バリデーション。
- 自動起動: 一時 HOME で .desktop の作成/削除。
- 更新: ローカル HTTP サーバでマニフェスト/資産を配信し、署名検証・適用ドライラン。

### 14.3 ハードウェアテスト（Linux、任意）

- この環境の AMD GPU で VAAPI `vah264enc` の 1080p60 動作を確認済み。
- AMD VAAPI: `vah264enc` のゼロコピー / DMABuf 経路、BT.709 limited/full、4K60 level 5.2。
- x264enc CPU フォールバック。
- PipeWire アプリ音声キャプチャ（VRChat の代替として `pw-play` の再生ストリームを使用）。
- 実 VRChat / Spout2PW は開発環境にないため、最終受け入れ時に別途確認する。

### 14.4 Windows CI / 実機

- `windows-latest`:
  - Rust build、`gstspout2.dll` build、ユニットテスト。
  - GStreamer 1.28 をインストールし、`videotestsrc` + `x264enc` のソフトウェア経路で fMP4 を生成して ffprobe。
  - `--check` で必要要素の存在を確認。
  - `spout2-test-sender`（WARP / D3D11）と `spout2src` の受信テスト。WARP で共有テクスチャが動かない場合はスキップし、実機項目に回す。
  - インストーラのサイレントインストール / アンインストール（可能なら）。
- 利用者実機（Windows 11 / AMD GPU / VRChat）:
  - 受け入れ時に一度だけ実施する。`spout2-test-sender` と実 VRChat の両方で `VRCSender1` を受信する。
  - `amfh264enc` のゼロコピー、WASAPI プロセスループバック、マイク、トレイ、OSC、自動起動、更新を確認する。
  - 添付の受け入れチェックリスト（`docs/acceptance.md`）を実施する。
- NVIDIA / Intel のハードウェア経路は実装するが、この受け入れでは未検証として記録する。

### 14.5 受け入れ基準との対応

要件 §15 の各項目を `docs/acceptance.md` のチェックリストに落とす。HDR とコード署名は今回の逸脱として「未対応」と明記する。

## 15. リスクと緩和

| リスク | 影響 | 緩和 |
|---|---|---|
| Spout2 → GstD3D11 の実装が難しい | Windows 版の核が成立しない | 最初の Windows スパイクで `spout2src` 単体を検証。公式 GStreamer SDK + SpoutDX の最小サンプルを CI でビルド。 |
| GStreamer の D3D11 ヘッダ / ライブラリ名が想定と違う | ビルド不能 | CI で `gstd3d11` のヘッダ・lib を確認し、`build.rs` を調整。最悪は C++ プラグインを CMake プロジェクトに分離。 |
| PipeWire のアプリ単位キャプチャが複雑 | Linux 音声が要件を満たさない | 独立した `pw-app-capture` テストツールを作り、`pw-play` で検証。仮想 sink 方式は OBS の実績がある。 |
| エンコーダごとの VUI / level / bitrate 単位の違い | 受け入れテスト失敗 | `EncoderSpec` テーブルと ffprobe ベースのテスト。実機で各 GPU を確認。 |
| GStreamer 1.24 API と 1.28.8 ランタイムの差 | API 互換だが、ホスト提供のプラグインは使わない | 全パッケージで GStreamer 1.28.8 を同梱し、`GST_PLUGIN_PATH` を private runtime に固定する。アプリは 1.24 API でビルドする。 |
| Windows 実機確認が受け入れ時の一度だけ | 実機バグの検出遅れ | `spout2-test-sender`、`--check`、`--test-source`、CI の WARP テストを用意。Windows スパイクを最初のフェーズに置き、実機に渡す前に可能な限り自動検証する。 |
| Windows 実機が AMD のみ | NVIDIA / Intel 経路が未検証 | AMD `amfh264enc` を主経路として受け入れ。他ベンダは「実装済み・実機未検証」と明記。 |
| Linux に実 VRChat / Spout2PW がない | アプリ単位音声と実映像の受け入れ不可 | `pw-play` とテストソースで検証。実 VRChat 受け入れは利用者環境で別途実施する。 |
| 自動更新の deb/Arch 適用に権限が必要 | 更新失敗 | `pkexec` の有無を確認し、失敗時は手動コマンドを案内。AppImage / Windows を先に検証。 |
| コード署名なし | SmartScreen 警告 | README に明記。署名は行わない（配布時の扱いは Plan 3）。 |
| HDR 非対応 | 要件 §15 の一部未達 | 逸脱として明記。HDR 検出時は開始失敗＋通知。 |
| GPL-3.0 と x264 の配布 | ライセンス違反 | アプリ本体を GPL-3.0 とし、対応ソース・ライセンス表示をリポジトリとリリース資産に同梱。 |
| 日本語フォントのサイズ | 配布サイズ増 | Noto Sans JP を同梱（数 MB）。許容。 |

## 16. 実装フェーズ（概要）

0. **Windows Spout2 スパイク（最優先・並行）**: `spout2-test-sender`、`spout2src` の最小受信、`GstD3D11Memory` へのコピー、`d3d11convert` → `amfh264enc` の疎通を CI / 実機に渡せる形で先に作る。実機確認は受け入れ時のみなので、ここで設計上のリスクを潰す。
1. **基盤**: workspace、config、diagnostics、i18n、single instance、tray、設定画面シェル、autostart。
2. **Linux 録画縦切り**: PipeWire 映像（SDR）、マイク、fMP4、命名、開始/停止、ウォッチドッグ、容量監視、解像度分割、状態機械。
3. **Linux VRChat 音声**: PipeWire アプリキャプチャ、1/2/3 トラック、音量、リミッター。
4. **OSC / 通知 / 仕上げ**: OSC、チャットボックス、トレイ通知、設定の録画中制御。
5. **Windows 製品化**: WASAPI、D3D11 パイプライン、Win32 トレイ、通知、autostart、Windows 11 チェック。スパイクの成果を組み込む。
6. **配布**: Windows インストーラ、Linux deb/AppImage/tar.gz/Arch、GStreamer 同梱、GPL-3.0 対応ソース。
7. **自動更新**: `latest.json`、署名、適用、CI リリース。
8. **受け入れ**: テストマトリクス、ドキュメント、実機チェックリスト。Windows は受け入れ時に一度、Linux は `pw-play` / テストソースで実施。

詳細なタスク分割・検証手順は実装計画 (`docs/superpowers/plans/`) に記載する。

## 17. 承認が必要な事項

- 本設計書の内容（特に §2.1 の逸脱、GPL-3.0、SDR のみ、コード署名なし）。
- 更新署名の秘密鍵の保管方法（GitHub Secrets に追加する運用）。
- Windows 11 / AMD GPU 実機での受け入れテスト担当と実施時期（受け入れ時の一度）。
- Linux の実 VRChat / Spout2PW 受け入れを誰がいつ行うか。
- コード署名を将来追加する場合の証明書調達。

## 18. 未解決の技術検証項目（実装時に確認）

- `gstd3d11` の Windows 配布物におけるヘッダ / インポートライブラリ名。
- `spout2src` のバッファプール / `GstD3D11Memory` への書き込み API。
- `videorate` が DMABuf / D3D11Memory を保持できるか。
- 各ハードウェアエンコーダの VUI / level / bitrate プロパティと単位。
- `audiodynamic` リミッターの実際のピーク挙動。
- `pipewiresrc` の Spout2PW ノード名 / caps と DMABuf modifier。
- `ksni` のアイコン形式と GNOME での表示。
- eframe をメインスレッドで都度生成・破棄する際の Windows / Wayland の挙動。
- `wasapi2src` の `device` プロパティに渡す識別子の形式。
- Windows の WASAPI セッション列挙で VRChat の render stream を判定する方法。

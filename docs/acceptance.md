# 受け入れ基準と検証状況

要件書 §15 の受け入れ基準に対する、Plan 1（Linux）と Plan 2（Windows）の
検証状況です。配布パッケージと自動更新は Plan 3 の対象です。この文書は、
実装済みであることと実機で確認済みであることを区別して記録します。

- Plan 1（Linux）の受け入れ状況: [3. 要件 §15 対応表](#plan1-acceptance)
- Windows の CI / 実機の区別と実機受け入れ: [7. Windows 11 / AMD 実機](#windows-acceptance)

## 1. 状態の見方

| 記号 | 意味 |
|---|---|
| ✅ 検証済み | 自動テストまたは実機で、記載の経路を確認済み |
| ◐ 一部検証 | 一部の経路・コンポーネントのみ確認済み。未確認部分を明記 |
| ○ 実装済み・未検証 | コードはあるが、実行による確認ができていない |
| — 未実施 / 対象外 | この Plan では未実施、または逸脱として対象外 |

## 2. 検証環境

- Linux x86_64（開発環境）、GStreamer 1.28.8、ffprobe (FFmpeg n9.0.2)
- AMD GPU / RADV。`vah264enc` の probe は成功するが、GPU encode の実録画は
  未検証
- 実 VRChat / Spout2PW / PipeWire の VRChat 映像ノードは開発環境にない
- トレイ / 通知 / 設定ウィンドウの実デスクトップ確認は未実施（ヘッドレス環境）
- 実 VRChat の OSC 送受信は未確認。OSC はローカル UDP とコントローラの
  自動テストで確認

<a id="plan1-acceptance"></a>
## 3. 要件 §15 対応表

| # | 要件 | Linux 状態 | Linux の検証方法・根拠 | Windows |
|---:|---|---|---|---|
| 1 | Windows / Linux で録画開始、停止、ファイル確定ができる | ✅ | `crates/app/tests/end_to_end_linux.rs` が実 GStreamer + x264 + AAC で開始・6 秒録画・停止・MP4 確定を確認。`controller_start_stop` も確認 | Plan 2 |
| 2 | 対応 GPU でハードウェアエンコードできる | ◐ | `crates/gstpipe/tests/encoder_selection.rs` の VAAPI probe が AMD/RADV で成功。`vah264enc` の実録画・ffprobe は未実施 | Plan 2 |
| 3 | 非対応 GPU では CPU フォールバックで録画できる | ◐ | `end_to_end_linux` は `x264enc` を明示して録画する。`encoder_selection` は auto 選択で `x264enc` が候補に残ることを probe で確認するが、auto 選択から x264 録画までの実経路は未検証 | Plan 2 |
| 4 | 手動指定エンコーダが利用できない場合は開始失敗する | ◐ | `encoder_selection::manual_unavailable_encoder_fails_without_fallback` は `resolve_encoder` API の probe テスト。コントローラの開始経路で手動 encoder 不在を検証するテストは未実施 | Plan 2 |
| 5 | 30 / 60 fps の CFR 出力ができる | ✅（x264） | `end_to_end_linux` が 30/1、`video_pipeline` が 60/1 を ffprobe で確認。`videorate` で CFR 化 | Plan 2 |
| 6 | 2160p60 を H.264 level 5.2 で録画できる | — 未検証 | 2160p60 の入力・録画試験なし。level 5.2 の VUI も未確認 | Plan 2 |
| 7 | 出力解像度上限を超えた場合に GPU 縮小できる | ◐ | `end_to_end_linux` が 1920x1080 → 1280x720 の CPU 縮小を確認。VAAPI の GPU 縮小は未実施 | Plan 2 |
| 8 | BT.709 SDR と選択した色レンジが映像と VUI に一致する | ◐ | `video_pipeline` が x264 / limited で `bt709` / `tv` を確認。full range とハードウェア encoder の VUI は未確認 | Plan 2 |
| 9 | HDR 入力を BT.709 SDR へ変換できる | — 対象外（逸脱） | SDR のみ対応でトーンマッピングは実装しない。HDR caps の検出は `crates/platform-linux/src/video.rs` の単体テストのみ。実 HDR 入力に対する controller / トレイ通知は未検証であり、汎用の開始失敗経路は HDR の証明ではない | Plan 2 |
| 10 | 音声 1 / 2 / 3 系列を録画できる | ✅ | `crates/gstpipe/tests/audio_pipeline.rs`（1 系列、AAC-LC 48 kHz stereo）と `audio_tracks.rs`（2 / 3 系列）が実 mux + ffprobe で確認 | Plan 2 |
| 11 | 有効な音声ソースが利用できない場合は開始失敗する | ✅ | `controller_start_stop::start_with_unavailable_audio_fails_before_the_engine_starts` が VRChat / mic の `FakeAudioInput::set_available(false)` で `State::Error`、`Notify`、`OscRecord(false)`、engine start 0、MP4 なしを確認 | Plan 2 |
| 12 | 入力消失から 5 秒で自動停止し、MP4 を確定する | ◐ | `controller_start_stop::input_loss_after_five_seconds_stops_and_writes_osc_false` が FakeClock / FakeVideoInput で確認。実映像断の試験はなし | Plan 2 |
| 13 | 空き容量閾値で自動停止し、トレイ通知する | ◐ | `controller_start_stop::disk_below_threshold_stops_and_notifies` が FakeDisk で確認。実ファイルシステムを埋める試験はなし | Plan 2 |
| 14 | 異常終了後、最後まで完了したフラグメントまで再生できる | ○ 実装済み・未検証 | `mp4mux` の fragmented MP4（5 秒）として実装。プロセス強制終了・クラッシュ注入試験は未実施 | Plan 2 |
| 15 | 解像度変更時にファイルを分割し、録画を継続できる | ✅ | `crates/app/tests/controller_split.rs` の 4 テストが実 GStreamer / x264 / ffprobe で分割と継続を確認 | Plan 2 |
| 16 | OSC で録画開始 / 停止と状態返却ができる | ◐ | `crates/osc` のローカル UDP テストと `controller_osc` で開始・停止・書き戻しを確認。実 VRChat は未確認 | Plan 2 |
| 17 | OSC の音声切替は次の録画から反映される | ◐ | `controller_osc::osc_audio_toggles_apply_to_the_next_recording_only` で確認。実 VRChat は未確認 | Plan 2 |
| 18 | 第二インスタンス起動時に設定画面がフォーカスされる | ◐ | `crates/ipc` の `second_bind_reports_already_running` などと `app_shell` の IPC / フォーカスフラグテストで確認。実デスクトップのウィンドウフォーカスは未確認 | Plan 2 |
| 19 | 録画中の終了時にファイルが確定される | ◐ | `controller_start_stop::quit_while_recording_stops_with_app_exit_and_quits` で確認。実エンジンでのプロセス終了試験はなし（通常停止の確定は e2e で確認） | Plan 2 |
| 20 | 自動起動がユーザー単位で機能し、既定はオフ | ◐ | `crates/platform-linux/src/autostart.rs` のテストで desktop entry の作成・削除・既定オフ・権限を確認。実ログイン時の起動は未確認 | Plan 2 |
| 21 | Windows / Linux の各配布形態でインストールと起動ができる | — 未実施（Plan 3） | deb / AppImage / tar.gz / Arch pkg は未作成。Plan 1 の検証はソースビルド | Plan 2 / Plan 3 |
| 22 | 自動更新が確認・確認付き適用・検証まで動作する | — 未実施（Plan 3） | 更新機構は未実装。Ed25519 署名・適用は Plan 3 | Plan 3 |

## 4. 受け入れ済みの逸脱

次の項目は、設計時に受け入れた逸脱です。未達を「検証済み」として扱いません。

1. **SDR のみ**
   - HDR 入力は録画開始に失敗し、トレイ通知する。
   - BT.709 SDR へのトーンマッピングは実装しない（要件 §5.3 / §15 の HDR
     項目からの逸脱）。
   - HDR 検出は単体テストで確認済み。実 HDR 入力での開始失敗は未確認。

2. **Windows コード署名なし**
   - W11/W12 の Windows 実装にはコード署名を含めない。SmartScreen の警告が出る可能性がある。
   - Plan 3 の installer は証明書 Secret が設定された場合のみ署名し、未設定なら未署名のままにする。
   - 自動更新の Ed25519 署名は Plan 3 の必須要件。

3. **Linux GStreamer 1.24 に Vulkan Video なし**
   - Ubuntu 24.04 の GStreamer 1.24 には `vulkanh264enc` がない。
   - Vulkan Video は GStreamer 1.28 以降かつ対応ドライバの環境（Arch など）で
     のみ自動選択の候補になる。
   - Ubuntu では VAAPI (`vah264enc`) または CPU (`x264enc`) を使う。

4. **配布・更新は Plan 3**
   - deb / AppImage / tar.gz / Arch pkg、インストーラー、自動更新は Plan 1 の
     対象外。
   - 要件 §15 の配布・自動更新項目は未実施であり、検証済みとは記載しない。

## 5. 実機・環境依存で未確認の項目

以下は自動テストでは代替できないため、利用者環境での確認が必要です。

- 実 VRChat + Spout2PW の `VRCSender1` 映像入力
- PipeWire の VRChat アプリ音声キャプチャ（実 VRChat の再生ストリーム）
- AMD VAAPI / NVIDIA NVENC / Intel QSV (Windows) / Vulkan Video の実録画と画質
- 2160p60 / H.264 level 5.2 / full range の VUI
- HDR 入力の開始失敗と通知
- 実デスクトップでのトレイメニュー、通知、設定画面のフォーカス
- 実ログイン時の自動起動
- プロセス強制終了後の fragmented MP4 の再生範囲
- Windows 11 実機（AMD GPU）での受け入れ
- 各配布形態のインストールと自動更新

## 6. 判定

Linux の基本録画経路（PipeWire 入力の代替としてテストソース、x264 / AAC、
fMP4、開始・停止・確定、解像度分割、OSC のアプリ内動作）は、上記の自動テスト
で確認済みです。

一方、次の項目は未達または未検証のため、要件 §15 全体を「受け入れ完了」とは
しません。

- HDR → SDR 変換（逸脱）
- 2160p60 / level 5.2
- ハードウェア encode の実録画
- auto 選択から `x264enc` 録画へのフォールバック実経路
- コントローラ開始経路での手動 encoder 不在
- 実 VRChat / Spout2PW / 実デスクトップでの確認
- Windows 実機の受け入れ（Windows 実装は Plan 2、実機確認は未実施）
- 配布パッケージと自動更新

これらは Plan 2 / Plan 3 または利用者環境での最終受け入れで確認します。

<a id="windows-acceptance"></a>
## 7. Windows 11 / AMD 実機の受け入れ（Plan 2）

Windows 版はソース実装が完了した段階です。次の 3 種類を混同しないように
記録します。

| 区分 | 意味 |
|---|---|
| CI コンパイル | GitHub Actions の `windows-latest` で Rust のビルドとテストのコンパイルを確認する。実 GPU、Spout2 の共有テクスチャ、WASAPI の実音声は不要 |
| CI ランタイム | CI 上で GStreamer の要素登録や `gst-inspect-1.0 spout2src` を確認する。WARP では Spout2 の共有テクスチャが動かない場合がある |
| AMD 実機 | 利用者の AMD GPU / Windows 11 で、VRChat、Spout2、AMF、WASAPI、トレイ、OSC、自動起動、配置を手動確認する |

CI の `continue-on-error` は、WARP で共有テクスチャを保証できない手順にだけ
付けています。ハードウェア受け入れの成功としては扱いません。

### 7.1 検証状況

| 項目 | CI / 自動 | ローカル確認 | AMD 実機 | 根拠・手順 |
|---|---|---|---|---|
| Windows ワークスペースのコンパイル | ○ ワークフロー定義済み・未実行 | ◐ `x86_64-pc-windows-gnu` で check（GStreamer はホスト pkg-config の代替） | — | `.github/workflows/windows.yml` |
| Windows アプリ / 統合テストのコンパイル | ○ 定義済み・未実行 | ◐ 同上（`--all-targets`） | — | `cargo test -p vrc-app --no-run`、`--features test-source --no-run` |
| `--check` の必須要素 (`spout2src`, `wasapi2src`, `d3d11convert`, `mfh264enc`, `x264enc`) | ○ テスト定義済み | — 実行不可 | — 未検証 | `crates/app/tests/windows_platform.rs`。HDR / 非対応形式などの probe 失敗は終了コード 1 |
| 同梱 `gstspout2.dll` の登録と D3D11 caps | ○ CI 手順あり | — 実行不可 | — 未検証 | `gst-inspect-1.0 spout2src` |
| Spout2 `VRCSender1` の受信（テスト送信ツール） | — 実 GPU 待ち | — | — 未検証 | `scripts/acceptance-windows.ps1` |
| Spout2 実 VRChat カメラの受信 | — | — | — 未検証 | 手動 |
| adapter LUID の一致（VRChat と AMF） | — | — | — 未検証 | Windows グラフィックス設定、`--check` |
| AMF (`amfh264enc`) で H.264 High 1920x1080 60 fps | — | — | — 未検証 | ffprobe、`--debug` の encoder ログ |
| VRChat 音声の WASAPI プロセスループバック | — | — | — 未検証 | 実 VRChat で録画、ffprobe |
| マイク入力（WASAPI） | — | — | — 未検証 | 実機の入力デバイス |
| AAC 48 kHz ステレオ / fMP4 確定 | ○ `aac_factory` / 192 kbps property の単体テスト定義済み | — | — 未検証 | `crates/gstpipe/src/audio.rs` の tests、`scripts/acceptance-windows.ps1`。Windows は `mfaacenc` / `voaacenc` を候補に含む |
| トレイメニュー、バルーン通知、設定画面 | — | — | — 未検証 | 手動チェックリスト |
| OSC 開始 / 停止と状態書き戻し | — | — | — 未検証 | 手動 / `acceptance-windows.ps1`。手動停止のみチャットボックス、自動停止は `false` 書き戻しのみ |
| 自動起動（`HKCU\...\Run`）とログイン時起動 | ○ 単体テスト定義済み | — 実行不可 | — 未検証 | `crates/platform-windows/src/autostart.rs` |
| 名前付きパイプの単一インスタンスと設定画面フォーカス | ○ 単体テスト定義済み | — 実行不可 | — 未検証 | `crates/ipc/src/windows.rs` |
| 配置（`gst\plugins` 同梱）と起動 | — | — | — 未検証 | `docs/setup/windows.md` |
| コード署名なし / SmartScreen | — 対象外（逸脱） | — | — 未検証 | 手動 |
| インストーラー / 自動更新 | — Plan 3 | — | — 対象外 | Plan 3 |

凡例: ✅ 検証済み、◐ 一部検証、○ 実装済み・CI 定義済みだが未実行、
— 未実施 / 対象外。

### 7.2 AMD 実機の受け入れ手順

1. [Windows セットアップ](../setup/windows.md) に従って GStreamer 1.28、
   `gstspout2.dll`、実行ファイルを配置します。
2. 次を実行します。

   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\check-windows.ps1
   powershell -ExecutionPolicy Bypass -File scripts\acceptance-windows.ps1
   ```

3. `acceptance-windows.ps1` は `--check`、テスト送信ツール（または実 VRChat
   カメラ）、OSC による開始 / 30 秒録画 / 停止、最新 `VRChat_*.mp4` の
   ffprobe、AMF encoder ログを確認します。VRChat 音声を録る場合は VRChat を
   起動し、音声セッションを有効にしておきます。
4. 次の手動項目を確認します。スクリプトはトレイ操作を自動化しません。
   - トレイの左クリックで設定画面が開く
   - 右クリックメニューの開始 / 停止 / フォルダー / 終了
   - 録画開始・停止・失敗のバルーン通知
   - 2 つ目の起動で既存インスタンスの設定画面が前面に出る
   - 設定画面で自動起動をオンにし、ログイン後にトレイ常駐する
   - 配置フォルダから起動し、SmartScreen の警告を「詳細情報」→「実行」で
     通過できる
5. 結果をこの表の「AMD 実機」列に反映します。実機で確認するまでは
   「未検証」のままにします。

ハードウェア依存のテストは `#[ignore]` で定義されています。CI では
コンパイルのみを行い、実機の成功としては扱いません。

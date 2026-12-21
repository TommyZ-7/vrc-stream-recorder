# 受け入れ基準と検証状況

要件書 §15 の受け入れ基準と、即時録画モード、Plan 1（Linux）、Plan 2
（Windows）、Plan 3（配布・自動更新）の検証状況です。この文書は、実装済みで
あることと実機・実リリースで確認済みであることを区別して記録します。

- Plan 1（Linux）の受け入れ状況: [3. 要件 §15 対応表](#plan1-acceptance)
- 即時録画モードの検証状況: [3.1 即時録画モード](#immediate-acceptance)
- Plan 2（Windows）の CI / 実機の区別: [7. Windows 11 / AMD 実機](#windows-acceptance)
- Plan 3（配布・自動更新）の最終マトリクス: [8. 配布・自動更新](#plan3-acceptance)
- Windows 実機での配布・更新手順: [9. Windows 実機の配布・更新受け入れ](#windows-distribution-acceptance)

> **重要な区別:** リリースワークフロー、パッケージスクリプト、署名スクリプトは
> 定義済みです。しかし、この環境では GitHub Actions のリリース実行、Windows
> 実機、AMD GPU、インストーラーの実行、自動更新の実適用を確認していません。
> 未実行の項目を「検証済み」として扱いません。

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
- トレイ / 通知の実デスクトップ確認は未実施。設定ウィンドウは Linux の実 X11（`DISPLAY=:0`）で新構成の OS クローズ / kill / 初回起動を確認したが、UI ボタンの実クリックと Windows 実機は未確認
- 実 VRChat の OSC 送受信は未確認。OSC はローカル UDP とコントローラの
  自動テストで確認
- Plan 3 の Linux パッケージ（deb / AppImage / tar.gz / Arch）は開発ホスト
  (CachyOS / Arch Linux, GStreamer 1.28.8) の prefix を同梱してビルドし、
  private wrapper / AppRun の `--check` を確認した。Ubuntu 24.04 CI の
  GStreamer prefix ビルド、apt / pacman による実インストール、クリーンな
  Ubuntu 環境での録画は未実行
- GitHub Actions のリリースワークフローは定義済みだが、この環境では実行して
  いない。Windows / AMD 実機もない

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
| 15 | 解像度変更時にファイルを分割し、録画を継続できる | ✅ | `crates/app/tests/controller_split.rs` の 5 テストが実 GStreamer / x264 / ffprobe で分割と継続を確認 | Plan 2 |
| 16 | OSC で録画開始 / 停止と状態返却ができる | ◐ | `crates/osc` のローカル UDP テストと `controller_osc` で開始・停止・書き戻しを確認。実 VRChat は未確認 | Plan 2 |
| 17 | OSC の音声切替は次の録画から反映される | ◐ | `controller_osc::osc_audio_toggles_apply_to_the_next_recording_only` で確認。実 VRChat は未確認 | Plan 2 |
| 18 | 第二インスタンス起動時に設定画面がフォーカスされる | ◐ | `crates/ipc` の `second_bind_reports_already_running` などと `app_shell` の IPC / フォーカスフラグテストで確認。実デスクトップのウィンドウフォーカスは未確認 | Plan 2 |
| 19 | 録画中の終了時にファイルが確定される | ◐ | `controller_start_stop::quit_while_recording_stops_with_app_exit_and_quits` で確認。実エンジンでのプロセス終了試験はなし（通常停止の確定は e2e で確認） | Plan 2 |
| 20 | 自動起動がユーザー単位で機能し、既定はオフ | ◐ | `crates/platform-linux/src/autostart.rs` のテストで desktop entry の作成・削除・既定オフ・権限を確認。実ログイン時の起動は未確認 | Plan 2 |
| 21 | Windows / Linux の各配布形態でインストールと起動ができる | ◐ 一部検証 | deb / AppImage / tar.gz / Arch を開発ホストでビルドし、private wrapper / AppRun の `--check` が GStreamer 1.28.8・`Missing: []` で成功。パッケージメタデータに GStreamer ランタイム依存なし。Ubuntu 24.04 CI prefix、apt / dpkg / pacman による実インストール、クリーン Ubuntu での録画、Windows インストーラーは未実行。§8 | Plan 3 / 未検証 |
| 22 | 自動更新が確認・確認付き適用・検証まで動作する | ◐ 一部検証 | `crates/updater` の署名・改ざん・チェックサム不一致テストは pass。`latest.json` の実リリース署名、ダウンロード、適用、録画ガード、実 VRChat / Windows 実機は未実行。§8 | Plan 3 / 未検証 |
| 23 | VRChat 音声の取得先をアプリ単体 / システム全体から選択できる | ◐ 一部検証 | 設定の既定値・TOML 往復、UI の取得先によるソース欄ロック、コントローラと分割録画が `system_audio` を保持することを単体テストで確認。OSC の `VRCStreamCam_SystemAudio` が次の録画から取得先を切り替え、録画中のアクティブなファイルを変更しないことを `controller_osc` で確認。Linux は `pulsesrc device="@DEFAULT_MONITOR@"` の構築と `pw-dump` 非依存も確認。実システム音声の録音は未確認 | Plan 2 / ◐ Windows はエンドポイントループバックと既定出力の probe を単体テストで確認。実音声は未確認 |

<a id="immediate-acceptance"></a>
### 3.1 即時録画モード（Immediate Spout Recording）

設定画面の **システム** タブと OSC の `VRCStreamCam_ImmediateMode` で切り替える
即時録画モードの検証状況です。`system.immediate_mode` の既定は **OFF** で、
設定キー `osc.immediate_mode_param` で OSC パラメータ名を変更できます。

| 項目 | 状態 | 根拠・備考 |
|---|---|---|
| 既定 OFF、TOML 往復、旧設定の読み込み | ✅ | `vrc_core::config` の `immediate_mode_defaults_are_off`、`immediate_mode_fields_are_serialized`、`missing_immediate_mode_keys_keep_defaults` |
| OSC パラメータ名の既定値・検証・重複拒否 | ✅ | `immediate_mode_param_defaults_and_validates`、`duplicate_immediate_mode_param_is_rejected` |
| UI の System タブと OSC タブ、状態表示、手動ボタン無効化 | ✅ | `crates/ui` の `immediate_mode_*` テスト、`app_shell::tray_model_shows_immediate_mode_status_and_disables_manual_controls`。実デスクトップ表示は未確認 |
| 1 秒安定した信号で自動開始（開始済みなら再開始しない） | ✅ | `crates/app/src/immediate.rs` の安定性テストと `controller_start_stop::immediate_signal_starts_once` |
| 1 秒未満の flicker で開始しない | ✅ | `immediate.rs::a_flicker_before_one_second_does_not_emit`、`two_present_samples_half_a_second_apart_do_not_emit` |
| 起動時から信号がある場合と、モード ON 時の既存信号 | ✅ | `controller_start_stop::mode_off_on_rearms_latch`、`controller_osc::osc_immediate_mode_enable_starts_with_a_present_signal_and_saves` |
| ON 中の手動 Start / Stop と OSC 録画 Bool の無視 | ✅ | `immediate_mode_ignores_manual_start_and_osc_record`、`manual_stop_ignored_while_on_but_auto_stop_works` |
| 録画中のモード変更が停止・分割を起こさない | ✅ | `mode_off_while_recording_keeps_file_and_enables_manual_stop`、`mode_on_while_recording_does_not_split` |
| 開始失敗の 1 回通知と、信号消失 / OFF→ON による再アーム | ✅ | `immediate_signal_latches_failure_until_absence`、`mode_off_on_rearms_latch`、`latched_immediate_error_has_no_provisional_start` |
| 入力消失 5 秒で自動停止し、再出現で再開 | ✅ | `signal_loss_auto_stops_and_reappearance_restarts`（FakeClock / FakeEngine）、`end_to_end_linux::immediate_mode_auto_starts_records_and_auto_stops_after_signal_loss`（実 GStreamer） |
| 自動開始 / 自動停止の OSC 状態書き戻し | ✅ | 実エンジンの E2E が `OscRecord(true)` → `OscRecord(false)` と確定 MP4 を確認 |
| 実 Linux Spout2PW の `VRCSender1` 検出で自動開始 | ○ 実装済み・未検証 | `signal_present` は `pw-dump` のノード一覧だけを使う。実 VRChat / Spout2PW 環境がないため、実信号での開始・停止・再開は未確認 |
| 実 Windows Spout2 送信元の検出で自動開始 | ○ 実装済み・未検証 | SpoutDX の送信元列挙。Windows 11 / AMD GPU 実機がないため未確認 |

即時モードのロジック、OSC / UI、実 GStreamer での自動開始・5 秒停止・MP4
確定は自動テストで確認済みです。実 Spout2PW / Spout2 の信号検出は、実機で
VRChat カメラを開閉して確認するまで検証済みとしません。

<a id="recording-start-probe-fix"></a>
### 3.2 録画開始プローブ修正（2026-12-21）

Linux の実映像入力で開始が必ず失敗する原因として、`pipewiresrc` がライブソースで
あるにもかかわらず、プローブが `PAUSED` 状態で `ASYNC_DONE` を待っていた不具合を
修正した。ライブソースは `PAUSED` で `NO_PREROLL` となり `ASYNC_DONE` を投稿しない
ため、5 秒タイムアウトで `VideoUnavailable` になっていた。

- 修正: `crates/platform-linux/src/video.rs` の `run_probe` を `PLAYING` に遷移させ、
  ネゴシエート済み caps を上限時間付きでポーリングする方式に変更。
- 回帰テスト: `video::tests::live_source_negotiates_caps_in_probe`
  （ライブ `videotestsrc` で旧実装は 5 秒タイムアウトで失敗、修正後は成功）。
- 開発環境の実バイナリ `--test-source` で OSC 開始/停止を確認:
  - 手動 x264: `recording started` → `recording stopped ... reason=Osc`、MP4 2,240,553 bytes
  - 自動エンコーダ: `vah264enc` 選択で録画・確定、MP4 5,981,282 bytes
- 実 VRChat / Spout2PW の Linux 映像ノードは開発環境にないため、実入力での録画は
  **未検証**。Windows の実入力・`--test-source` 録画も Windows 環境がないため
  **未検証**。`--check` は Linux で `Missing: []`、PipeWire video はノード不在で
  `none` を確認した。

<a id="settings-close-verification"></a>
### 3.3 設定ウィンドウのクローズ確認（2026-12-21）

- Linux 実デスクトップ（X11/XWayland、`--test-source`）で、OS の閉じる操作を
  待機中・録画中の両方で実行し、ウィンドウが 0.25 秒以内に消えること、録画中は
  録画が継続し、その後の停止で MP4 が確定することを確認した。
- 設定ウィンドウ表示中の SIGTERM 終了要求でも、プロセスが 0.25 秒以内に終了し
  ウィンドウが消えることを確認した。
- 「閉じる」ボタンのクリック経路はヘッドレス egui テスト
  `close_button_emits_viewport_close_command` で、`ViewportCommand::Close` を
  発行しローカルの `UiAction::Close` のみを送ることを確認した。実デスクトップの
  セッションがロック中でネイティブのポインタ注入が届かなかったため、UI ボタンの
  実クリックと Windows 実機でのクローズは **未検証**。
- クローズ処理の停滞箇所を診断できるよう、`--debug` / 診断情報にステージログを追加した。

<a id="daemon-gui-separation-acceptance"></a>
### 3.4 録画デーモン / 設定 GUI プロセス分離（2026-12-21）

録画デーモンと設定 GUI を別プロセスに分離し、ローカル IPC（Linux: UNIX ソケット、
Windows: セッション / ユーザー単位の名前付きパイプ）で接続する構成の検証状況です。
Windows 実機・実デスクトップでの GUI ウィンドウ操作はこの環境では実行できないため、
自動テストで確認した範囲と未検証範囲を分けて記録します。

| 受け入れ項目 | 状態 | 自動テスト・確認した範囲 | 未確認・実機確認が必要な範囲 |
|---|---|---|---|
| IPC の版・フレーミング・バックプレッシャー | ✅ Linux / ○ Windows | `vrc-ipc` の単体・統合テスト（16 件）で、長い双方向フレーム、64 KiB 超ペイロード、0 長・上限超過フレーム拒否、プロトコル版不一致の拒否と他クライアント継続、不完全 / 無応答クライアントでサーバーが止まらないこと、低速クライアントの切断と状態合流、診断チャンク分割・再構築、重複 bind がフレームを送らないこと、古いソケットを巡る並行 bind で 1 件だけ成功すること、フォーカス要求 → Ack を確認 | Windows 用コードは `x86_64-pc-windows-gnu` 向けコンパイル確認（test-endpoint-scope フィーチャーを含む）のみ。Windows 上での実行テストは未実施（CI 手順に追加） |
| デーモン単一起動 / bind 失敗 | ✅ Linux 自動 / ○ Windows | `vrc-ipc` の並行 stale socket bind テスト、`process_split` の重複デーモン起動で録画継続・bind 失敗時に非ゼロ終了してヘッドレス常駐しないこと | Windows 実機の名前付きパイプ単一起動・bind 失敗は未確認 |
| GUI の kill / 切断 / 起動失敗が録画に影響しない | ◐ Linux 自動 + 実 X11 | `gui_client` 13 件、`process_split` の実プロセス試験（GUI スタブの kill・正常終了、実バイナリの GUI 起動失敗ヘッドレス、録画継続と MP4 確定）、`daemon_runtime` 13 件（停止・Quit・設定保存・診断・更新適用・GUI 接続登録）、および実 X11 で録画中に実 GUI を SIGKILL 後もデーモンが録画を継続し Stop で MP4 確定（720,598 bytes）することを確認 | Windows 実機、実 X11 以外のデスクトップ環境、実 VRChat 入力での録画継続は未確認 |
| 設定ウィンドウを閉じると GUI のみ終了 | ◐ 一部検証（Linux 実 X11 + 自動） | 新構成の実 X11 で録画中の OS クローズ（WM_DELETE_WINDOW）が 0.06 秒で GUI プロセスを終了し、デーモンは録画を継続して Stop で MP4 を確定（1,003,986 bytes）した。初回通常起動はデーモンを切り離して起動し既定設定 779 bytes を書き込み、二重起動はウィンドウ 1 枚のまま、閉じた後もデーモンが残り Quit でソケットが消えることを確認。ヘッドレス UI / プロセステストも確認 | 画面の「閉じる」ボタンの実クリック（ポインタ注入不可）、トレイの実操作、Windows 実機は未確認 |
| トレイ終了 / Quit が録画を確定し GUI を待たない | ◐ Linux 自動 | `daemon_runtime` の `quit_while_stalled_client_connected_finalizes_and_exits_within_bound`、`tray_quit_requests_controller_quit_once_and_no_window_close_is_needed`、`process_split` の stall クライアント接続中 Quit で MP4 確定・2 秒以内終了を確認 | 実デスクトップのトレイ「終了」操作、Windows 実機のセッション終了は未確認 |
| `--autostart` はデーモンのみ起動し画面を開かない | ◐ Linux 自動 / Windows スクリプト未実行 | `args` のモード解決テスト、ランチャーの初回判定テスト、`test-installer.ps1` の `--autostart` / ウィンドウなし検査（追加）、`acceptance-windows.ps1` はデーモンを直接起動 | Windows 実機でのインストーラー / ログイン自動起動、実デスクトップでのウィンドウ不在確認は未確認 |
| 二重起動時の設定 GUI フォーカス・重複ウィンドウ防止 | ◐ Linux 自動 | `focus_ipc` 2 件、`gui_client::focus_listener_acks_and_sets_focus_flag_once`、プロセスの無応答 GUI に対する上限時間付きエラー終了テスト | 実デスクトップでのフォーカス / 最小化復帰、Windows 実機は未確認 |
| 設定保存の成功 / 検証エラー / 書き込み失敗 / リビジョン | ✅ Linux 自動 | `daemon_runtime` の設定保存成功前の State 配信、検証拒否・書き込み失敗時の設定 / リビジョン不変、初回接続での既定設定 1 回書き込み、OSC 変更のリビジョン更新、`gui_client` の成功 / 拒否 / 失敗ステータス・デーモン再起動後の低いリビジョン採用・切断競合時の保存失敗確定、`vrc-ui` の編集保持・未編集下書き追従・初回 State 前の編集無効化 | Windows 実機、実デスクトップでの表示確認は未確認 |
| 更新適用時のデーモン・GUI 協調と複数 PID 待機 | ◐ Linux 自動 / Windows 未実行 | `vrc-updater` の複数 PID 待機・AppImage / deb / Arch / tar.gz 引数検査・Windows インストーラーの非同期起動と `/CLOSEAPPLICATIONS` 引数検査、`update_helper::wait_for_pids` の単一期限テスト、`daemon_runtime` の更新成功時 Shutdown 配信・デーモン終了、GUI の `Shutdown` 受信テスト | 実リリース署名付き更新の適用、固まった実 GUI を伴う更新ヘルパー、Windows インストーラー実適用（非同期起動後の旧プロセス終了・置換・再起動）は未確認 |
| Linux / Windows の録画開始・MP4 確定 | ◐ Linux 自動 / Windows 未検証 | Linux 実プロセス（`process_split`）で実 GStreamer + x264/AAC のテストソース録画を開始・停止・MP4 検証（ffprobe）。既存 `end_to_end_linux` も確認 | 実 VRChat / Spout2PW 入力での Linux 録画、Windows の実入力・テストソース録画は未確認 |

自動テストの主な実行結果（2026-12-21、Linux）:

- `cargo test -p vrc-ipc -- --test-threads=1`: 16 件 pass（Windows 向けはコンパイル確認のみ）
- `cargo test -p vrc-app --test daemon_runtime -- --test-threads=1`: 13 件 pass
- `cargo test -p vrc-app --test gui_client -- --test-threads=1`: 13 件 pass
- `cargo test -p vrc-ui`: 49 件 pass
- `cargo test -p vrc-app --features test-source --test process_split -- --test-threads=1`: 8 件 pass（Linux 実プロセス）
- `cargo test -p vrc-updater -- --test-threads=1`: apply 11 件、installer_script 3 件を含む全件 pass
- `cargo test -p vrc-app --lib -- --test-threads=1`: 76 件 pass（`wait_for_pids` の複数 PID・単一期限テストを含む）

追加の実 X11 確認（2026-12-21、Linux 開発環境 `DISPLAY=:0`、隔離 XDG ディレクトリ、x264 / 720p30 / test-source）:

- デーモンを `--daemon --test-source --debug` で起動し IPC で録画開始後、`--settings` で別プロセス GUI を起動。ウィンドウを OS の閉じる要求（`WM_DELETE_WINDOW`）で閉じると GUI は 0.06 秒で終了し、デーモンは録画中状態を維持した。その後 IPC で停止し、ffprobe 可能な MP4 1,003,986 bytes を確定、Quit で終了コード 0。
- 同じ条件で録画中に GUI プロセスへ SIGKILL を送っても、デーモンは生存して録画を継続し、Stop で MP4 720,598 bytes を確定、Quit で終了コード 0。
- 引数なしの初回通常起動（設定ファイルなし）は、デーモンを切り離して起動し設定 GUI を開き、初回接続で既定の `config.toml`（779 bytes）を書き込んだ。デーモン起動中の二重起動では GUI ウィンドウは 1 枚のままで、GUI を OS クローズした後もデーモンが応答し、Quit でソケットが消えることを確認した。

最終検証（2026-12-21）:

- `bash scripts/check-linux.sh` が成功: `cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace -- --test-threads=1`、`cargo test -p vrc-app --features test-source --test process_split -- --test-threads=1`（8 件）、`cargo run -p vrc-app -- --check`。`end_to_end_linux` 2 件、`vrc-ui` 49 件、`vrc-ipc` 16 件、`vrc-updater` 全件も同時に pass。
- `cargo check -p vrc-ipc --target x86_64-pc-windows-gnu --all-targets` は pass。ただしこの環境には Windows 向け GStreamer / glib sysroot がないため、vrc-app 全体の Windows クロスコンパイルと Windows CI 実行は未実施。`.github/workflows/windows.yml` に `process_split` 実行手順を追加したが、CI での結果は未確認。
- PowerShell スクリプトは `pwsh` がこの環境にないため未実行。Linux の `bash -n scripts/acceptance-linux.sh scripts/check-linux.sh` は pass。

未検証項目は §5 と §7 に記録し、実機で確認するまで「検証済み」とはしません。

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

3. **Ubuntu portable prefix は Vulkan Video なし**
   - Ubuntu 24.04 の Vulkan-Headers は GStreamer 1.28.8 の Vulkan Video
     要件を満たさないため、deb / AppImage / tar.gz の portable prefix では
     `vulkanh264enc` を無効化している。
   - Arch のネイティブ GStreamer 1.28.x が Vulkan 対応の場合は、Arch
     パッケージで `vulkanh264enc` が利用できることがある。
   - 利用できない場合は VAAPI (`vah264enc`) または CPU (`x264enc`) を使う。
   - パッケージ版は GStreamer のシステムランタイムに依存しない。PipeWire
     デーモン、GPU ドライバー、X11 / Wayland / GL はホスト提供。

4. **配布・更新は実装済み・CI 定義済み、実リリースは未実施**
   - deb / AppImage / tar.gz / Arch pkg、Windows インストーラー、Ed25519
     署名付き `latest.json`、自動更新の適用経路は Plan 3 で実装・定義した。
   - GitHub Actions のリリース実行、実リリースからの更新、Windows / AMD
     実機でのインストールと適用は未実行であり、検証済みとは記載しない。

5. **リリース資産の実在確認は未実施**
   - 開発ホストでビルドした Linux パッケージは `--check` のみ確認した。
   - Ubuntu 24.04 の CI ビルド、Arch pkg、Windows インストーラー、
     `SHA256SUMS` / `latest.json.sig` の実リリース検証は未実行。

## 5. 実機・環境依存で未確認の項目

以下は自動テストでは代替できないため、利用者環境での確認が必要です。

- 実 VRChat + Spout2PW の `VRCSender1` 映像入力（即時モードの信号検出と
  自動開始・再開を含む）
- 実 Windows Spout2 の `VRCSender1` 送信元検出による即時モードの自動開始・
  再開
- PipeWire の VRChat アプリ音声キャプチャ（実 VRChat の再生ストリーム）
- システム全体のデスクトップ音声キャプチャ（Linux の既定モニター /
  Windows のエンドポイントループバック）
- AMD VAAPI / NVIDIA NVENC / Intel QSV (Windows) / Vulkan Video の実録画と画質
- 2160p60 / H.264 level 5.2 / full range の VUI
- HDR 入力の開始失敗と通知
- 実デスクトップでのトレイメニュー、通知、設定画面のフォーカス
- 実ログイン時の自動起動
- プロセス強制終了後の fragmented MP4 の再生範囲
- Windows 11 実機（AMD GPU）での受け入れ
- 各配布形態の実インストールと起動（apt / dpkg / pacman / Inno Setup）
- GitHub Actions のリリース実行と `latest.json.sig` / `SHA256SUMS` の実検証
- 実リリースからの自動更新、確認付き適用、録画中の適用ガード
- Arch pkg、Windows インストーラー、Ubuntu 24.04 CI の GStreamer prefix を
  使った AppImage / tar.gz / deb

- 実デスクトップでの設定画面 UI ボタンのクリック、トレイ終了・フォーカス、Windows のウィンドウ操作
- Windows 実機でのデーモン / GUI プロセス分離、`process_split`、自動起動時のウィンドウ不在
- 実リリース署名付き更新の適用、固まった設定 GUI を伴う更新ヘルパーの実動作
- Linux / Windows の実 VRChat / Spout2PW 入力での録画開始・確定（Windows はテストソース含む）

## 6. 判定

Linux の基本録画経路（PipeWire 入力の代替としてテストソース、x264 / AAC、
fMP4、開始・停止・確定、解像度分割、OSC のアプリ内動作）は、上記の自動テスト
で確認済みです。即時録画モードも、設定・OSC・UI・状態機械・実 GStreamer での
自動開始 / 5 秒入力消失停止 / MP4 確定まで自動テストで確認済みです。

一方、次の項目は未達または未検証のため、要件 §15 全体を「受け入れ完了」とは
しません。

- HDR → SDR 変換（逸脱）
- 2160p60 / level 5.2
- ハードウェア encode の実録画
- auto 選択から `x264enc` 録画へのフォールバック実経路
- コントローラ開始経路での手動 encoder 不在
- 実 VRChat / Spout2PW / Spout2 送信元に対する即時モードの信号検出と自動再開
- 実 VRChat / Spout2PW / 実デスクトップでの確認
- Windows 実機の受け入れ（Windows 実装は Plan 2、実機確認は未実施）
- 配布パッケージの実インストール（Arch pkg / Windows installer / Ubuntu
  24.04 の deb 依存解決）
- 自動更新の実リリースからの確認・適用・録画ガード

これらは Plan 2 / Plan 3 または利用者環境での最終受け入れで確認します。
Plan 3 の項目は [8. 配布・自動更新](#plan3-acceptance) に整理しています。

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
| システム全体の WASAPI エンドポイントループバック | ○ 単体テスト定義済み | — | — 未検証 | `build_wasapi2_system_source` の `loopback=true` / `low-latency=false` / ターゲット PID なしと、probe の既定出力エンドポイント確認をテスト。実音声は実機で録画・ffprobe |
| マイク入力（WASAPI） | — | — | — 未検証 | 実機の入力デバイス |
| AAC 48 kHz ステレオ / fMP4 確定 | ○ `aac_factory` / 192 kbps property の単体テスト定義済み | — | — 未検証 | `crates/gstpipe/src/audio.rs` の tests、`scripts/acceptance-windows.ps1`。Windows は `mfaacenc` / `voaacenc` を候補に含む |
| トレイメニュー、バルーン通知、設定画面 | — | — | — 未検証 | 手動チェックリスト |
| OSC 開始 / 停止と状態書き戻し | — | — | — 未検証 | 手動 / `acceptance-windows.ps1`。開始で `true`、停止・自動停止で `false` を書き戻し |
| 即時録画モード（Spout2 送信元の監視、自動開始、5 秒停止、再出現で再開） | ○ 共通ロジックと Linux E2E はテスト定義済み。Windows の送信元 probe は実機待ち | — 実行不可 | — 未検証 | `controller_start_stop`、`controller_osc`、`end_to_end_linux`、`crates/platform-windows/src/spout.rs`。実 VRChat カメラで手動確認 |
| 自動起動（`HKCU\...\Run`）とログイン時起動 | ○ 単体テスト定義済み | — 実行不可 | — 未検証 | `crates/platform-windows/src/autostart.rs` |
| 名前付きパイプの単一インスタンスと設定画面フォーカス | ○ 単体テスト定義済み | — 実行不可 | — 未検証 | `crates/ipc/src/windows.rs` |
| 配置（`gst\plugins` 同梱）と起動 | — | — | — 未検証 | `docs/setup/windows.md` |
| コード署名なし / SmartScreen | — 対象外（逸脱） | — | — 未検証 | 手動 |
| インストーラー / 自動更新 | ○ ワークフロー定義済み・未実行 | — | — 未検証 | §8、`.github/workflows/release.yml` |

凡例: ✅ 検証済み、◐ 一部検証、○ 実装済み・CI 定義済みだが未実行、
— 未実施 / 対象外。

### 7.2 AMD 実機の受け入れ手順

1. [Windows セットアップ](setup/windows.md) に従って GStreamer 1.28、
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
   - 設定画面の **システム** タブで即時録画モードを ON にし、VRChat の
     Stream Camera を開くと 1 秒ほどで自動録画が始まる。カメラを閉じると
     5 秒ほどで自動停止し、再度開くと自動で再開する。ON 中はトレイ / 設定
     画面の開始・停止と OSC の録画 Bool が無効になる
   - 配置フォルダから起動し、SmartScreen の警告を「詳細情報」→「実行」で
     通過できる
5. 結果をこの表の「AMD 実機」列に反映します。実機で確認するまでは
   「未検証」のままにします。

ハードウェア依存のテストは `#[ignore]` で定義されています。CI では
コンパイルのみを行い、実機の成功としては扱いません。

<a id="plan3-acceptance"></a>
## 8. 配布・自動更新の最終マトリクス（Plan 3）

Plan 3 の成果物は、コードと CI 定義の有無、ローカルで実行した検証、実リリース
での検証を分けて記録します。この節の「状態」は、実リリースや Windows 実機で
確認するまで上げません。

| 項目 | 方法 | 状態 | 根拠・備考 |
|---|---|---|---|
| リリースワークフロー（タグ / 手動） | `release.yml` の構文・ジョブ定義をレビュー | ○ 定義済み・未実行 | `.github/workflows/release.yml`。GitHub Actions は未実行 |
| Linux パッケージのビルドと private runtime | deb / AppImage / tar.gz / Arch を開発ホストでビルドし、private wrapper / AppRun を実行 | ◐ 一部検証 | 4 形態の `--check` が GStreamer 1.28.8・`Missing: []` で成功。`ldd` は `/opt`/AppDir を指し、deb/Arch メタデータに GStreamer ランタイム依存なし。録画は未実行 |
| Ubuntu 24.04 CI の GStreamer 1.28.8 prefix | CI の `gstreamer-linux` ジョブ、Qt/ビルド依存、`gst-inspect` 検証 | ○ 定義済み・未実行 | CI は未実行。開発ホストの 1.28.8 prefix を同梱した dev build のみ |
| Arch Linux パッケージ | `makepkg`、`pacman -U`、private wrapper `--check` | ◐ 一部検証 | 開発ホストで makepkg し、展開したパッケージの private wrapper `--check` が成功。`pacman -U` は未実行 |
| Windows インストーラー | Inno Setup、サイレントインストール / アンインストール、`--check` | ○ 定義済み・未実行 | `packaging/windows/installer.iss`、`scripts/build-installer.ps1`、`scripts/test-installer.ps1`。Windows 実行なし |
| `latest.json` の生成 | 5 資産から SHA-256 / size を生成し、`--check` で照合 | ◐ 一部検証 | `scripts/make-latest-json.sh` をローカルのダミー資産で確認。実リリース資産では未実行 |
| Ed25519 署名 | `xtask sign-manifest` / `verify-manifest`、改ざん拒否 | ◐ 一部検証 | 単体テストとローカルの一時鍵で署名・検証・改ざん拒否を確認。実 Secret では未実行 |
| 資産の SHA-256 / size | ダウンロード後の検証、不一致時の拒否 | ◐ 一部検証 | `crates/updater` のテストと `make-latest-json.sh --check` で確認。実リリースでは未実行 |
| 更新確認（HTTP / オフライン） | ローカル HTTP サーバ、404 / 接続失敗 | ◐ 一部検証 | `crates/updater/tests/update_client.rs`。実 GitHub の redirect / TLS は未確認 |
| 更新のダウンロード | 一時ファイル、SHA-256、サイズ、失敗時の削除 | ◐ 一部検証 | `update_client` のテスト。実リリースの大容量資産は未確認 |
| 更新の適用（Windows / AppImage / deb / Arch / tar） | 各 `UpdateApplier` と実リリース | ◐ 一部検証（引数・起動方法） | Linux 系は更新ヘルパーがデーモン / GUI の終了を待って再起動する引数を単体テストで確認。Windows はインストーラーを非同期起動してデーモンが Shutdown を送って終了する実装と引数テストまで。実リリースからの適用は未実施 |
| 録画中の更新ガード | 録画開始 → 更新 → 停止後に適用 | — 未実施 | D8 の録画ガード。実機で未確認 |
| GPL 対応ソース | `scripts/collect-third-party-source.sh` で GStreamer 1.28.8（Windows / Ubuntu portable）と Arch ネイティブ版 / x264 を収集 | ◐ 一部検証 | `--list` で対象を確認。実上流ソースのダウンロードとアーカイブは未実行 |
| アプリの対応ソース | `git archive` で `VRCStreamRecorder-<version>-source.tar.gz` を生成 | ○ 定義済み・未実行 | `release.yml` の publish ジョブ。ローカルでは未生成 |
| ライセンス添付 | `LICENSE`、GStreamer LGPL、glib/libpulse LGPL、x264 GPL、PipeWire MIT、FDK AAC、`BUNDLED_LIBRARIES.txt`、Spout2 BSD、Noto OFL | ◐ 一部検証 | パッケージと dev 成果物に同梱。リリースでは個別テキスト資産を付けず、`third-party-source.tar.gz` 内に含める |
| コード署名 | `signtool` は証明書 Secret がある場合だけ | — 対象外（逸脱） | 既定は未署名。署名済みとは記載しない |
| ドライラン | `workflow_dispatch`、`publish=false`、成果物を取得 | — 未実施 | 実ワークフロー未実行 |
| 実リリースからの更新 | 旧版 → 新版、確認ダイアログ、再起動 | — 未実施 | Windows / Linux 実機で未確認 |
| Windows / AMD 実機 | インストーラー、Spout2、AMF、WASAPI、自動更新 | — 未実施 | §9 の手順で確認する |

### 8.1 この環境で確認したこと

- Linux 開発ホスト（CachyOS / Arch Linux、GStreamer 1.28.8）で、deb /
  AppImage / tar.gz / Arch の dev build を作成し、private wrapper / AppRun の
  `--check` が `GStreamer: 1.28.8`・`Missing: []` で終了コード 0 になることを
  確認しました。`ldd` は GStreamer への全非除外依存を private runtime に解決し、
  deb / Arch のメタデータに GStreamer ランタイム依存はありません。
  `scripts/check-linux-packages.sh --all dist` は 34 passed, 0 failed。
  dev 成果物サイズは deb 37,949,162 / AppImage 36,350,456 / tar.gz
  37,959,850 / Arch 34,616,097 bytes です。
- `scripts/acceptance-linux.sh --check-only` が `--check` を実行して成功する
  ことを確認しました。
- `scripts/make-latest-json.sh` の生成・照合と、`vrc-xtask` の一時鍵による
  署名・検証・改ざん拒否をローカルで確認しました。
- `scripts/collect-third-party-source.sh --list` で対象 URL とファイル名を
  確認しました。

### 8.2 この環境で確認していないこと

- GitHub Actions の `release` ワークフロー実行、下書きリリース、資産照合。
- Ubuntu 24.04 の `gstreamer-linux` CI ジョブによる GStreamer 1.28.8 prefix
  のビルドと、その prefix を使った deb / AppImage / tar.gz / Arch のビルド。
- クリーンな Ubuntu 24.04 への apt / dpkg インストール、`--check`、録画。
- Arch pkg の `pacman -U`、Windows インストーラーの実行。
- 実 `latest.json` の署名、`SHA256SUMS` の実資産照合、GitHub Releases からの
  更新確認。
- 自動更新の適用、録画中の適用ガード、Windows / AMD 実機のすべて。

<a id="windows-distribution-acceptance"></a>
## 9. Windows 実機での配布・更新受け入れ

Windows 11 x86_64（build 22000 以降）と AMD GPU の実機で、リリース済みの
資産を使って確認します。結果は §8 の表に反映し、実行するまでは「未検証」の
ままにします。

### 9.1 資産と署名の確認

1. リリースから資産をダウンロードします。

   ```powershell
   $tag = "v0.2.2"
   $dir = Join-Path $env:USERPROFILE "Downloads\vrc-$tag"
   New-Item -ItemType Directory -Force $dir | Out-Null
   gh release download $tag --dir $dir
   ```

2. `SHA256SUMS` と各ファイルの SHA-256 を照合します。

   ```powershell
   Get-Content (Join-Path $dir "SHA256SUMS") | ForEach-Object {
       if ($_ -match '^([0-9a-fA-F]{64})\s+(.+)$') {
           $expected = $Matches[1].ToLowerInvariant()
           $name = $Matches[2]
           $actual = (Get-FileHash -Algorithm SHA256 (Join-Path $dir $name)).Hash.ToLowerInvariant()
           if ($actual -ne $expected) { throw "SHA-256 mismatch: $name" }
       }
   }
   ```

3. Rust がある環境では `latest.json.sig` を検証します。公開鍵はリリース
   ノートの「Trusted Ed25519 update public key(s)」に記載されています。

   ```powershell
   cargo run -p vrc-xtask -- verify-manifest `
     --manifest (Join-Path $dir "latest.json") `
     --sig (Join-Path $dir "latest.json.sig") `
     --public-key "<リリースノートの base64 公開鍵>"
   ```

4. 署名が一致しない、SHA-256 が一致しない、または資産が欠けている場合は
   インストールしないでください。

### 9.2 インストールと起動

1. インストーラーを実行します。

   ```powershell
   $version = "0.2.2"
   $installer = Join-Path $dir "VRCStreamRecorder-$version-windows-x86_64-setup.exe"
   Start-Process -FilePath $installer -Wait
   ```

   SmartScreen が出る場合は「詳細情報」→「実行」で進みます。署名済みと
   記載できるのは、証明書 Secret を設定したリリースだけです。未署名の
   リリースでは警告を無効化しないでください。

2. インストール先と `--check` を確認します。

   ```powershell
   $app = Join-Path $env:LOCALAPPDATA "Programs\VRCStreamRecorder\vrc-stream-recorder.exe"
   & $app --check
   ```

   配置は `%LOCALAPPDATA%\Programs\VRCStreamRecorder`、設定は
   `%APPDATA%\VRCStreamRecorder\config.toml`、録画は
   `%USERPROFILE%\Videos\VRChat` です。管理者権限は不要です。

3. 実 VRChat を起動し、Stream Camera / Spout2 の `VRCSender1` と音声を
   使って録画します。§7.2 の手動項目（トレイ、通知、2 回目起動、
   自動起動）も確認します。

### 9.3 自動更新の確認

1. 1 つ前のバージョンをインストールした状態でアプリを起動し、起動 10 秒後の
   更新確認、またはトレイの「アップデートを確認」を実行します。
2. 更新が見つかった場合、通知と設定画面の更新情報を確認します。適用前に
   ユーザー確認があること、勝手にダウンロード・適用しないことを確認します。
3. 「更新」を実行し、ダウンロード、署名検証、SHA-256 検証、インストーラーの
   起動、再起動、新しいバージョンの起動を確認します。
4. オフライン（ネットワーク切断）で更新確認しても、クラッシュせず、適用も
   されないことを確認します。
5. 署名不一致・ハッシュ不一致は自動テストの範囲です。手動で悪意ある
   `latest.json` を用意する必要はありません。実リリースの資産で、正常系と
   オフライン系を確認してください。

### 9.4 録画中の更新ガード

1. 実 VRChat またはテストソースで録画を開始します。
2. 録画中に更新確認を実行し、更新が見つかった状態で「更新」を選びます。
3. 録画中に適用が始まらないこと、「録画終了後に適用」の通知が出ることを
   確認します。
4. 録画を停止し、MP4 が確定した後にだけ更新が適用されることを確認します。

### 9.5 アンインストール

```powershell
$uninstaller = Join-Path $env:LOCALAPPDATA "Programs\VRCStreamRecorder\unins000.exe"
Start-Process -FilePath $uninstaller -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART' -Wait
```

- アプリ本体、スタートメニュー、`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
  の `VRCStreamRecorder` が削除されることを確認します。
- `%APPDATA%\VRCStreamRecorder\config.toml` と `Videos\VRChat` の録画が
  残ることを確認します。

### 9.6 インストール済みアプリの受け入れスクリプト

インストール済みの実行ファイルに対して、録画と ffprobe の自動チェックを
実行できます。

```powershell
pwsh -File scripts\acceptance-windows.ps1 -Installed
```

`-Installed` は `%LOCALAPPDATA%\Programs\VRCStreamRecorder` の実行ファイルと
同梱 `gst\plugins` を使います。トレイ、通知、SmartScreen、自動更新の確認は
手動のままです。実行結果と手動確認の結果を §8 の表に記録してください。

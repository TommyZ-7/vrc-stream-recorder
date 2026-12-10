# Immediate Spout2 Recording — Design

## Intent

VRChat の Stream Camera (Spout2) 信号が現れたら、ユーザー操作なしで録画を開始する
「即時モード」を追加する。信号の安定検出、失敗時の再試行制御、録画中のモード変更を
既存の手動録画と矛盾なく扱う。同時に、要件から外すチャットボックス機能を完全に削除する。

## Goals

- 設定画面の System タブと OSC Bool で即時モードを切り替えられる。既定は OFF。
- ON の間、Spout2 信号が 1 秒安定して存在したら自動録画開始。
- 既に信号がある状態でアプリを起動した場合も、1 秒安定後に開始。
- 録画中の信号消失は既存の 5 秒入力消失自動停止を使い、再出現時は自動再開。
- 録画中の ON→OFF / OFF→ON は現在の録画を継続する。
- ON 中は手動 Start/Stop と OSC の Record Bool を無視する。停止はモード OFF 後に手動で行う。
- 自動開始の事前確認失敗は 1 回通知し、同じ信号存在の間は再試行しない。
- チャットボックス機能を設定・UI・OSC・SideEffect・通知・テスト・文書から削除する。
  旧設定の `chatbox` キーは読み捨てて読み込みを継続する。

## Non-goals

- 信号内容のプレビュー、Spout 受信パイプラインの常時起動。
- 失敗の周期リトライ、手動 Start/Stop を ON 中に許可する抜け道。
- 入力消失 5 秒の変更、既存の録画・分割・OSC 状態書き戻しの変更。
- チャットボックスの互換 UI や移行ツール。

## Detection approaches

1. **専用 watcher thread + lightweight presence probe（採用）**
   - Linux: `pw-dump` のノード一覧だけを見る。キャプチャ pipeline は作らない。
   - Windows: SpoutDX の送信者名列挙だけを行う小さな C++ probe。GStreamer の
     PLAYING/first-frame probe は使わない。
   - UI/OSC の設定変更から独立して動き、controller をブロックしない。
2. 既存 `VideoInput::probe` を定期実行する。
   - 実装は単純だが、Linux は caps 交渉 pipeline、Windows は PLAYING probe が走り、
     ユーザーの「軽量 watcher」要件に反する。
3. PipeWire/Spout のイベントを直接購読する。
   - 最も軽量だが、PipeWire の低レベル購読と Windows の Spout イベントを別実装する
     必要があり、今回のスコープを超える。採用は 1。

## Behavior/state machine

Controller が即時モードの権威を持つ。watcher は「1 秒安定した presence の遷移」だけを
`Command::ImmediateSignal { present }` として送る。controller は現在のモード、録画状態、
失敗ラッチを使って開始を決める。

| 状態 | 信号あり | 信号なし |
|---|---|---|
| OFF / Idle | 何もしない | 何もしない |
| OFF / Recording | 手動録画継続 | 既存 5 秒 watchdog |
| ON / Idle or Error, 未ラッチ | 自動開始 | 待機 |
| ON / Recording | 録画継続 | 既存 5 秒 watchdog。停止後、信号再出現で再アーム |
| ON / 開始失敗ラッチ | 再試行しない | ラッチ解除 |

- モード ON 時、信号が既に present なら 1 秒安定を待って開始する。watch は常時動かし、
  モード OFF 中も presence を保持する（ON にした瞬間の判断に使う）。
- watcher のサンプル周期は 500ms。同じ値が 1 秒（2 サンプル）続いたら遷移を送る。
  エラーは「不明」として扱い、presence を反転させない。連続エラーはログのみ。
- 自動開始の失敗（音声・ディスク・エンコーダ等）は `SignalPresent` ごとに 1 回だけ
  通知する。信号が 1 秒 absent になったらラッチ解除。モード OFF→ON でも解除。
- モード OFF→ON で信号 present かつ Idle/Error なら開始。ON→OFF は現在の録画を
  止めず、手動 Start/Stop を有効化する。録画中の ON→OFF/ OFF→ON は状態を変えない。
- ON 中の `Command::Start` / `Command::Stop` / OSC Record Bool は無視し、ログだけ残す。
  トレイ/UI は Start/Stop を無効化する。停止はモード OFF 後の手動 Stop。
- 自動開始 origin は `StartOrigin::Immediate`。既存の `OscRecord(true/false)` は
  自動開始/停止でも従来どおり出す。チャットボックスは一切送らない。
- 録画中の信号消失は既存の 5 秒 `StopReason::InputLost` を使う。信号再出現は
  `ImmediateSignal(true)` として controller に届き、ラッチがなければ再開する。
- 録画中のディスク不足・engine error 等による自動停止は、信号が残っていても
  ラッチして再試行しない（信号消失/再出現またはモード OFF→ON で解除）。

## Configuration / API

- `SystemConfig.immediate_mode: bool` default false、TOML
  `system.immediate_mode`。serde default で旧設定は OFF。
- `OscConfig.immediate_mode_param: String` default
  `VRCStreamCam_ImmediateMode`。既存の record/mic/vrchat/source と重複禁止、
  OSC 名の charset 検証対象。
- `OscConfig.chatbox` と `OscService::chatbox`、`OscSink::chatbox`、
  `SideEffect::Chatbox`、`/chatbox/input`、関連 locale/UI/テスト/文書を削除。
- `OscEvent::ImmediateMode(bool)`; `TrackedParameter::ImmediateMode`。
  `EdgeTracker` は 5 個の Bool を保持し、初期値は設定の immediate_mode と
  vrchat_audio_source を使う。OSC からの変更は config を atomic save し、
  `ConfigSaved` + `SnapshotChanged` を出す。設定画面 Save と同じ経路。
- `Command::ImmediateSignal { present: bool }` を追加。
- `AppSnapshot` に `immediate_mode: bool` と `immediate_signal: bool` を追加。
- `VideoInput` に `signal_present(&self) -> Result<bool, StartError>` を追加し、
  `ControllerDeps.video` を `Arc<dyn VideoInput>` にする（watcher と controller が
  同じ入力を共有する）。Fake/Test 実装も更新。
- `StartOrigin::Immediate` を追加。停止理由は既存の `InputLost`/`DiskLow`/
  `PipelineError` 等をそのまま使う。

## Platform watcher

- `crates/platform-linux`:
  - `PipeWireVideoInput::signal_present`: `discover_nodes()` + `select_vrc_node`。
    キャプチャ pipeline は作らない。node 不在は `Ok(false)`。`pw-dump` 失敗は
    `Err`（watcher は unknown 扱い）。
  - `TestVideoInput`: test-source では常に present（即時モードを test-source でも
    試せるようにする）。`FakeVideoInput`: `missing` を反映。
- `crates/platform-windows`:
  - SpoutDX の送信者列挙だけを行う小さな static C++ probe
    (`vrc_spout_sender_present(const char*)`) を `cc` でビルドし、Rust FFI で
    呼ぶ。GStreamer element の PLAYING probe は使わない。sender 名は
    `VRCSender1`。probe の初期化失敗は `Err`。
  - `WindowsVideoInput::signal_present` はこの probe を呼ぶ。既存の
    `probe_spout_sender`（caps/format/adapter 検証）は開始時の preflight に残す。
- App shell:
  - `Arc<dyn VideoInput>` を controller と watcher で共有。
  - `spawn_immediate_watcher(video, commands, poll_interval)` を起動。
    500ms 間隔、1 秒安定、遷移だけ `Command::ImmediateSignal` を送る。
    watcher は UI/eframe と独立し、設定画面表示中も動く。
  - app 終了時に watcher を停止/join する（bounded）。
  - 起動直後から watch。信号 present で mode ON なら 1 秒後に開始。

## UI / tray / docs

- System タブ: `即時モード` チェックボックス。録画中でも変更可能。
- Audio/OSC: チャットボックス項目を削除。OSC タブに即時モードの Bool パラメータ名。
- Start/Stop ボタンは `snapshot.immediate_mode` が true の間 disabled。モード OFF で
  再有効化。tray も同じ。
- tray/UI の状態:
  - ON・信号なし: 「即時モード待機中」
  - ON・録画中: 「即時モード録画中」
  - ON・開始失敗: 「即時モード: 開始失敗（信号待ち）」
  - OFF は既存 Idle/Recording/Error 表示。
  - `tray.immediate_waiting` / `tray.immediate_recording` / `tray.immediate_failed`
    を ja/en に追加。
- OSC タブのパラメータ一覧に `VRCStreamCam_ImmediateMode`。
- Docs: README features, setup (settings/OSC), OSC parameter table/grace examples,
  acceptance table/chatbox removal, design references.
- Chatbox removal includes `/chatbox/input` from OSC docs and acceptance §10.5.

## Testing

- Core: mode OFF no auto; ON present stable starts; 1 秒未満の flicker no start;
  already present at startup; auto-start failure latches and no retry; absent then
  present re-arms; ON→OFF leaves recording and manual Stop works; OFF→ON starts if
  idle/present; manual Start/Stop/OSC Record ignored while ON; OSC mode Bool updates
  config/snapshot and starts; chatbox removal/old config load.
- Watcher: pure stability sampler tests (500ms/1s), edge-only emission, unknown errors
  do not flip, bounded shutdown.
- Platform: Linux signal_present present/absent/error; Windows static/probe tests
  (Windows-only), fake signal tests.
- UI: immediate checkbox, start/stop disabled, labels, OSC field, chatbox absence;
  snapshot sync.
- E2E/OSC: automatic start/stop via watcher fake; no chatbox UDP.
- Full workspace serial, fmt, clippy; `--check` unaffected.

## Risks

- Polling `pw-dump` can be relatively heavy; 500ms is a deliberate trade-off. An
  event-driven PipeWire/Spout watcher can replace it later without changing the
  controller contract.
- Windows SpoutDX presence probe is new C++/FFI and remains MSVC/hardware-unverified.
- A frozen sender that still exists cannot be distinguished by a presence-only
  watcher; existing input-loss behavior only handles disappearance. This matches the
  user-approved scope.
- Removing chatbox is a breaking feature removal; old configs must still load.
- Immediate ON disables manual stop; user must know the OFF-then-Stop flow. UI/docs
  must make this explicit.

## Builder decisions

- 500ms polling / 1s stability.
- Watcher runs continuously (mode OFF too) to know presence at the moment of ON.
- Presence probe errors are "unknown", not absence.
- Test-source reports present so immediate mode is testable without VRChat.
- No version/tag in this design; release after implementation (likely 0.2.2).

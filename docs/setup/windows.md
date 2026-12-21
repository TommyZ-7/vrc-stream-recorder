# Windows セットアップ

VRC Stream Recorder を Windows 11 で使うためのセットアップ手順です。対象は
**Windows 11 x86_64 (build 22000 以降)** と AMD GPU です。Windows 10 と
ARM64 は起動時またはビルド時に対象外となります。

> **現在の状態:** Plan 2 の Windows 実装（Spout2 受信、D3D11 / AMF、WASAPI、
> Win32 トレイ、Windows 11 チェック、自動起動、名前付きパイプ）はソースとして
> 実装済みです。配布用インストーラーと Ed25519 署名付き自動更新は Plan 3 で
> 実装・CI 定義済みですが、AMD GPU の Windows 11 実機での受け入れ、実リリース
> からのインストール、自動更新の適用は未実行です。検証状況は
> [受け入れ基準](../acceptance.md) を参照してください。

## 1. 必要なもの

| 項目 | 内容 |
|---|---|
| OS | Windows 11 x86_64、build 22000 (21H2) 以降。Windows 10 は非対応 |
| GPU | AMD Radeon（AMF を利用）。実機受け入れは AMD GPU を対象とする |
| GPU ドライバー | AMD Software: Adrenalin Edition の最新版 |
| VRChat | Steam 版 VRChat（Windows ネイティブ） |
| 映像 | VRChat の Stream Camera を Spout2 で出力（送信名 `VRCSender1`） |
| GStreamer | 1.28 系 MSVC x86_64 をアプリに同梱（利用者の別途導入は不要） |
| 確認用 (任意) | `gst-inspect-1.0.exe`、`ffprobe.exe`（FFmpeg） |

このアプリは Windows 11 の API（WASAPI プロセスループバック、D3D11、Win32
トレイ、名前付きパイプ）を使います。Windows 10 では起動時にメッセージボックス
を表示し、終了コード 3 で終了します。

## 2. 配布フォルダと GStreamer の同梱

配布用インストーラーは、実行ファイルの隣に `gst\plugins` を置く構成です。
インストール先は `%LOCALAPPDATA%\Programs\VRCStreamRecorder` で、管理者権限は
不要です。Microsoft Visual C++ ランタイム (`vcruntime140.dll`,
`vcruntime140_1.dll`, `msvcp140.dll`) も app-local に同梱されるため、利用者が
VC++ Redistributable を別途導入する必要はありません。

```text
%LOCALAPPDATA%\Programs\VRCStreamRecorder\
  vrc-stream-recorder.exe
  vcruntime140.dll
  vcruntime140_1.dll
  msvcp140.dll
  gst\
    plugins\
      gstspout2.dll          # このアプリの Spout2 入力プラグイン
      gstwasapi2.dll         # 例: GStreamer 同梱プラグイン
      gstd3d11.dll
      ...
  gstreamer-1.0-0.dll        # GStreamer 本体と依存 DLL
  gstbase-1.0-0.dll
  ...
```

アプリは起動時に、実行ファイルと同じ場所の `gst\plugins` を検出すると、
`gst::init` より前に `GST_PLUGIN_PATH` と `GST_PLUGIN_SYSTEM_PATH` を設定
します。`GST_PLUGIN_SYSTEM_PATH` は同梱フォルダだけに限定しますが、
`GST_PLUGIN_PATH` は既存のエントリを残したまま同梱フォルダを先頭に追加
します。そのため、`GST_PLUGIN_PATH` に別のプラグインディレクトリが設定
されている開発環境では、それらのプラグインも読み込まれます。
`gst\plugins` が見つからない開発実行では環境変数を変更せず、インストール
済みの GStreamer を使います。

### ソースからビルドして配置する場合

GStreamer 1.28 の MSVC x86_64 版（devel）を
`C:\gstreamer\1.0\msvc_x86_64` に導入し、PowerShell で次を実行します。

```powershell
$env:GSTREAMER_1_0_ROOT_MSVC_X86_64 = "C:\gstreamer\1.0\msvc_x86_64"
$env:PKG_CONFIG_PATH = "C:\gstreamer\1.0\msvc_x86_64\lib\pkgconfig"

cargo build --release -p vrc-app -p vrc-spout2src
```

`vrc-spout2src` は MSVC 専用です。GNU ツールチェーンではビルドできません。
続いて配置用フォルダを作ります（例: `dist`）。

```powershell
$dist = "dist"
$gst = "C:\gstreamer\1.0\msvc_x86_64"
New-Item -ItemType Directory -Force "$dist\gst\plugins" | Out-Null
Copy-Item target\release\vrc-stream-recorder.exe $dist\
Copy-Item target\release\gstspout2.dll "$dist\gst\plugins\"
Copy-Item "$gst\lib\gstreamer-1.0\*.dll" "$dist\gst\plugins\"
Copy-Item "$gst\bin\*.dll" $dist\
```

`gstspout2.dll` は `cargo build` の出力先（`target\release`）にできます。
`gst\plugins` には GStreamer のプラグイン DLL をすべてコピーし、コア DLL は
実行ファイルと同じ階層に置きます。プラグインの依存 DLL が不足する場合は
`gst-inspect-1.0.exe` で確認してください。

> Plan 3 の `scripts/stage-windows.ps1` は GStreamer 1.28 の必要プラグインと
> コア DLL を `dist/windows` にステージし、Inno Setup がインストーラーを
> 作ります。上記の手動配置は開発時の例です。CI のステージングとインストーラー
> は定義済みですが、この環境では実行していません。

## 3. AMD ドライバーと AMF

1. AMD Software: Adrenalin Edition を最新版に更新します。
2. `gst-inspect-1.0.exe amfh264enc` が成功することを確認します。
3. アプリは自動選択で `amfh264enc` を優先します。AMF が利用できない場合は
   `mfh264enc`、`x264enc` の順にフォールバックします。
4. AMD GPU で録画するには、VRChat とこのアプリの両方を同じ AMD GPU で
   実行してください。

### GPU の割り当て（アダプターの一致）

ノート PC の内蔵 GPU と dGPU、デスクトップの複数 GPU 環境では、Spout2 の
送信元と録画側の D3D11 デバイスが別アダプターになると共有テクスチャを
受け取れません。

- Windows の **設定 → システム → ディスプレイ → グラフィックス** で
  `VRChat.exe` と `vrc-stream-recorder.exe` の両方を「高パフォーマンス」の
  AMD GPU に設定します。
- VRChat のカメラとアプリの両方を再起動します。
- `vrc-stream-recorder.exe --check` の `Spout sender` に表示される
  `adapter LUID` が 0 以外であることを確認します。LUID が 0 の場合は
  録画開始に失敗します。

`--check` の LUID は送信元とエンコーダーが同じアダプターであることまでは
証明しません。実機では AMF 録画の成功と ffprobe の結果を確認してください。

NVIDIA / Intel GPU の経路は実装されていますが、Plan 2 の実機受け入れ対象は
AMD GPU のみです。

## 4. VRChat の Stream Camera / Spout2

1. VRChat を起動し、カメラを開きます。
2. **Stream Camera** を有効にし、出力先を **Spout2** にします。
3. 送信名が `VRCSender1` であることを確認します。VRChat の既定の送信名です。
4. 解像度と fps を VRChat 側で設定します。受け入れは 1920x1080 / 60 fps を
   前提とします。
5. カメラを閉じると Spout2 送信が止まり、録画中の場合は入力消失として
   5 秒後に自動停止します。

アプリは Spout2 の送信名 `VRCSender1` を固定で探します。OBS の Spout2
プラグインは不要です。

### Spout2 テスト送信ツール

実機受け入れでは、VRChat のカメラの代わりにリポジトリの
`tools/spout2-test-sender` を CMake でビルドした
`spout2-test-sender.exe` を使えます。配布物には含まれないため、リポジトリ
からビルドしてください。

```powershell
cmake -S tools\spout2-test-sender -B build-spout2-sender -A x64
cmake --build build-spout2-sender --config Release

.\build-spout2-sender\Release\spout2-test-sender.exe `
  --sender VRCSender1 --width 1920 --height 1080 --fps 60 --seconds 35
```

CMake の既定の Visual Studio ジェネレーターを使い、`-A x64` でアーキテク
チャーだけを固定します。テスト送信ツールは映像だけを送ります。アプリ単体の
VRChat 音声を録音する受け入れでは、VRChat を起動して音声セッションを有効に
しておく必要があります。

### VRChat 音声の取得先

設定画面の「VRChat 音声の取得先」で、次のどちらかを選べます。既定は
「アプリ単体（VRChat のみ）」です。

- **アプリ単体（VRChat のみ）**: WASAPI のプロセスループバックで
  `VRChat.exe` とその子プロセスの音声だけを録音します。VRChat の起動と、
  既定の再生エンドポイントで有効な音声セッションが必要です。
- **システム全体**: 既定の再生エンドポイントに対する WASAPI のエンドポイント
  ループバックで、VRChat を含むすべてのアプリの音声を録音します。VRChat の
  プロセスや音声セッションは不要です。デスクトップのすべての音声が VRChat
  音声トラックに入ります。

システム全体では、Windows の既定の出力デバイスが再生可能である必要が
あります。出力デバイスがない場合や排他モードで使用中の場合は、録画開始時に
音声ソースのエラーになります。設定画面の取得先は録画中には変更できません。
OSC の `VRCStreamCam_SystemAudio` を使うと、録画を止めずに次の録画向けの
取得先を切り替えられます。

### 即時録画モード（Spout2 信号で自動録画）

設定画面の **システム** タブにある「即時録画モード」を ON にすると、
VRChat の Stream Camera (Spout2) 信号が現れたときに自動で録画を開始します。
既定は OFF です。OSC の `VRCStreamCam_ImmediateMode` でも切り替えられます
（設定キー `system.immediate_mode`）。

- 信号の有無は、Spout2 の送信元 `VRCSender1` を SpoutDX で列挙して判定
  します。GStreamer の録画パイプラインは開始するまで作りません。VRChat の
  Stream Camera を Spout2 出力で有効にしてください。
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

`--test-source` は信号ありとして扱われるため、VRChat と Spout2 なしでも
即時モードの自動開始を確認できます（起動 1 秒後に録画が始まります）。実機の
Spout2 送信元検出は Windows 11 / AMD GPU の受け入れで確認します。詳しい
OSC の例は [OSC 制御](../osc.md) を参照してください。

## 5. VRChat の OSC を有効にする

VRChat の Action Menu → Options → **OSC → Enabled** を有効にします。起動
オプションで指定する場合は、VRChat の受信 9000 / 送信 9001 に合わせます。

```text
--osc=9000:127.0.0.1:9001
```

アプリは既定で **9001 で受信し、9000 へ送信**します。VRChat の既定が
9000 受信 / 9001 送信のため、アプリ側と向きが逆に見えます。録画開始 /
停止のアドレスは `/avatar/parameters/VRCStreamCam_Record` です。

```powershell
# PowerShell から UDP で OSC Bool を送る例は scripts\acceptance-windows.ps1 を参照
```

詳細と `oscsend` の例は [OSC 制御](../osc.md) を参照してください。

## 6. 保存先と設定ファイル

| 種類 | 既定の場所 |
|---|---|
| 録画 | `%USERPROFILE%\Videos\VRChat` |
| 設定 | `%APPDATA%\VRCStreamRecorder\config.toml` |
| キャッシュ | `%LOCALAPPDATA%\VRCStreamRecorder\cache` |
| 実行時データ | `%LOCALAPPDATA%\VRCStreamRecorder\runtime` |
| 単一インスタンス | `\\.\pipe\vrc-stream-recorder-session-<session-id>` |

保存先は設定画面で変更できます。録画開始時には「空き容量の停止閾値 + 1 GB」
以上の空きが必要です。録画中も定期的に空き容量を確認し、閾値を下回ると
自動停止します。

## 7. トレイと通知

起動すると通知領域（タスクトレイ）にアイコンが常駐します。左クリックで設定
画面、右クリックでメニューを開きます。メニューは Linux 版と同じ
「録画開始 / 録画停止 / 設定 / 録画フォルダーを開く / アップデートを確認 /
終了」です。

録画の開始・停止・失敗・入力消失・空き容量不足は、トレイのバルーン通知で
表示します。Windows の通知設定でバルーンが無効になっている場合は表示され
ません。トレイの作成に失敗しても録画自体は継続でき、OSC または設定画面から
操作できます。

## 8. 自動起動とプロセス分離

録画デーモンと設定 GUI は別プロセスです。デーモンが録画・`config.toml`・OSC・
トレイ・通知・自動起動・更新・診断を所有し、設定 GUI はウィンドウとローカルな
状態キャッシュだけを持ちます。

- 設定ウィンドウを閉じる操作（画面の「閉じる」 / OS の閉じるボタン）は設定 GUI
  プロセスだけを終了します。録画中でもデーモン、トレイ、OSC、録画は継続します。
- トレイの「終了」は録画中なら停止して MP4 を確定してからデーモンを終了します。
  GUI がハングしていてもデーモンは GUI の応答を待ちません。
- 設定 GUI がフリーズ・クラッシュ・終了・起動失敗しても録画には影響しません。
  GUI はデーモンとの接続が切れると「未接続」バナーと「再接続」ボタンを表示し、
  録画・保存操作を無効化します。デーモンの自動再起動はしません。
- 設定の保存はデーモンだけが行います。GUI は保存成功の応答まで保存済みとせず、
  エラー時は未保存の編集を保持します。
- 自動更新の適用時はデーモンが録画を確定して GUI に終了通知を送り、インストーラーを
  非同期に起動してからデーモンが終了します。インストーラーは `/CLOSEAPPLICATIONS`
  で旧プロセスを閉じてファイルを置換し、新しいバージョンを起動します。Windows
  実機での自動更新の適用は未検証です。

設定画面の「自動起動」を有効にすると、ユーザー単位の
`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` に値
`VRCStreamRecorder` を書き込みます。管理者権限は不要です。既定はオフです。

自動起動で起動した場合は `--autostart` が付き、**録画デーモンのみ**が起動して
トレイに常駐します。初回でも設定画面は開きません。無効にするとレジストリ値は
削除されます。

## 9. 単一インスタンス（名前付きパイプ）

録画デーモンと設定 GUI は、それぞれセッション ID とユーザー SID でスコープした
別々の名前付きパイプを使います。2 つ目の `vrc-stream-recorder.exe` を起動すると、
まずデーモンの有無を確認し、起動済みなら設定 GUI のフォーカス用パイプへ
`ShowSettings` を送って既存の設定画面を前面に出します。設定 GUI がなければ
切り離して起動します。設定 GUI 自体の二重起動も、既存 GUI のフォーカス用
エンドポイントへ要求を送り、応答がある場合は新しいウィンドウを作らず終了します。
既存 GUI が応答しない場合は上限時間で諦めてエラー終了し、デーモンと録画は継続
します。

`<session-id>` は Windows のログオンセッション ID で、高速ユーザー切り替え時の
衝突を避けます。パイプは `PIPE_REJECT_REMOTE_CLIENTS` と既定の DACL により、
同じセッション（通常は現在のユーザー）だけが接続できる設定です。

## 10. `--check` で環境を確認する

```powershell
.\vrc-stream-recorder.exe --check
```

出力例（値は環境により異なります）:

```text
Platform: Windows
GStreamer: 1.28.8
Missing: []
Optional: ["qsvh264enc"]
Encoders: ["amfh264enc", "mfh264enc", "x264enc"]
AAC: mfaacenc
Bundled plugins: C:\VRCStreamRecorder\gst\plugins (gstspout2.dll: yes)
Plugin search paths:
  C:\VRCStreamRecorder\gst\plugins (exists: true, gstspout2.dll: yes)
Spout sender: VRCSender1 1920x1080 Bgra adapter LUID 0x1a2b3c
Spout sender validation: ok
VRChat: VRChat.exe (PID 1234) audio session active
```

- `Missing` が空なら必須要素（`spout2src`, `wasapi2src`, `d3d11convert`,
  `mfh264enc`, `x264enc`, 音声・mux 系）が揃っています。空でない場合は
  同梱プラグインまたは GStreamer の配置を確認してください。
- `Optional` は任意のハードウェア要素です。`amfh264enc` が `Encoders` に
  出ていれば AMF を利用できます。
- `AAC` は利用可能な AAC encoder を `aacenc` → `mfaacenc` → `fdkaacenc` →
  `voaacenc` の優先順で表示します。Windows の公式 GStreamer
  では通常 `mfaacenc` です。アプリは 192 kbps / 48 kHz ステレオ / AAC-LC を
  設定します。`mfaacenc` では `bitrate` (guint, bits/sec) に 192000 を設定し、
  AAC-LC は出力 caps の `base-profile=lc` で固定されます。`none` の場合は
  AAC encoder がありません。
- `Bundled plugins` は実行ファイル隣の `gst\plugins` の検出結果です。
- `Spout sender: unavailable` は `VRCSender1` がまだ存在しない既知の
  ケースだけに表示されます。VRChat のカメラが起動していない場合もこの
  状態ですが、`--check` は成功します。録画開始には送信元が必要です。
- HDR / 10-bit、BGRx などの非対応形式、非対応サイズ、probe のタイムアウト、
  デバイスエラーなど、送信元が見つかった後の失敗は
  `Spout sender validation: failed (...)` と表示し、終了コード 1 に
  なります。
- `VRChat: not running` はプロセスが見つからない状態です。VRChat 音声を
  使う録画では起動と音声セッションが必要です。

必須要素が欠けている場合、または送信元の probe / 検証に失敗した場合は
終了コード 1、送信元が存在しないだけの場合は 0 です。`--check` はトレイ、
設定画面、単一インスタンスのパイプを使いません。

## 11. `--test-source` で録画を確認する

VRChat、Spout2、WASAPI なしで、合成映像・合成音声による録画を確認できます。
`test-source` Cargo feature を有効にしたビルドでのみ使えます。

```powershell
cargo build -p vrc-app --features test-source --release
.\target\release\vrc-stream-recorder.exe --test-source
```

`--test-source` は 1920x1080 / 60 fps の `videotestsrc` と `audiotestsrc` を
使い、通常の設定・保存先・トレイ・OSC で録画します。VRChat、Spout2、
WASAPI の入力は不要です。トレイまたは OSC から開始・停止し、MP4 が確定する
ことを確認してください。`test-source` なしのバイナリで実行すると、エラーを
表示して終了コード 2 で終了します。

`--test-source` は Spout2 の受信、AMF、WASAPI の実機経路を検証しません。
それらは実機受け入れで確認します。

## 12. インストーラー、初回起動、SmartScreen

### 12.1 インストーラー

リリース資産の `VRCStreamRecorder-<version>-windows-x86_64-setup.exe` を実行
します。ユーザー単位のインストーラーで、管理者権限は不要です。

- インストール先: `%LOCALAPPDATA%\Programs\VRCStreamRecorder`
- スタートメニューのショートカットを作成
- デスクトップのショートカットと自動起動は既定でオフ（任意）
- アンインストールはアプリ本体、スタートメニュー、`HKCU\...\Run` の
  `VRCStreamRecorder` を削除し、設定と録画は残す

サイレントインストールの例:

```powershell
.\VRCStreamRecorder-<version>-windows-x86_64-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
```

インストーラーは CI でサイレントインストール / アンインストールを試験する
定義ですが、この環境では Windows 実行をしていません。

### 12.2 コード署名と SmartScreen

配布物は既定ではコード署名しません。初回起動時に Windows SmartScreen の
「Windows によって PC が保護されました」が表示される場合があります。

1. 「詳細情報」をクリックします。
2. 表示されたアプリ名と発行元を確認します。
3. 「実行」をクリックします。

SmartScreen をシステム全体で無効化しないでください。配布物のハッシュや
入手元を確認できない場合は実行しないでください。リリースの `SHA256SUMS` と
リリースノートに記載された更新公開鍵で資産と署名を確認できます。

証明書 Secret を設定した CI だけが `signtool` で署名します。未署名の
リリースを「署名済み」と記載しないでください。

### 12.3 自動更新

自動更新は既定で有効です。起動 10 秒後と 24 時間ごとに GitHub Releases の
`latest.json` を確認し、Ed25519 署名と資産の SHA-256 を検証します。適用前に
ユーザーへ確認し、録画中は適用しません。

- トレイの「アップデートを確認」から手動確認できます。
- 更新が見つかっても、確認するまでダウンロード・適用しません。
- 録画中に適用を選んだ場合は、録画停止と MP4 確定後に適用します。
- オフライン、署名不一致、ハッシュ不一致では適用しません。

実リリースからの適用は未検証です。手順は
[受け入れ基準 §9](../acceptance.md#windows-distribution-acceptance) を参照して
ください。

## 13. トラブルシューティング

| 症状 | 確認する内容 |
|---|---|
| SmartScreen が表示される | 署名なしのため想定どおり。「詳細情報」→「実行」。無効化はしない |
| `Spout sender: unavailable` | VRChat のカメラと Stream Camera / Spout2 が有効か、送信名が `VRCSender1` か確認 |
| `Spout sender validation: failed` | HDR / 10-bit、非対応形式・サイズ、GPU デバイス、probe タイムアウトを確認。エラー詳細を記録する |
| 録画開始時に adapter エラー | VRChat とアプリを同じ AMD GPU に割り当てる。`--check` の LUID を確認 |
| `VRChat audio session inactive` / 音声が無い | VRChat を起動し、実際に音声を再生しているか確認。既定の出力デバイスと音声セッションを見直す |
| マイクが見つからない | Windows の入力デバイスとプライバシー設定を確認。設定画面で既定以外のデバイスを選ぶ |
| HDR / 10-bit で開始失敗 | SDR のみ対応。VRChat のカメラ出力を SDR にする |
| `Missing` に要素がある | `gst\plugins` とコア DLL の配置、GStreamer 1.28 の同梱を確認 |
| `amfh264enc` が無い | AMD ドライバーと GStreamer の AMF プラグインを確認。`gst-inspect-1.0 amfh264enc` |
| トレイが出ない | Explorer の通知領域設定を確認。録画は OSC / 設定画面から操作できる |
| OSC が届かない | VRChat の OSC 有効化、受信 9001、送信 9000、ファイアウォールを確認 |
| 2 つ目が起動しない | 単一インスタンスの仕様。既存の設定画面が前面に出る。設定画面が固まっている場合は上限時間でエラー終了し、録画デーモンは継続する |
| 設定画面に「未接続」と出る | 録画デーモンが終了している。録画は自動再開されない。「再接続」でデーモンを起動・再接続する |
| 設定画面を閉じた | 録画デーモン・録画・トレイ・OSC は継続する。終了はトレイの「終了」から行う |
| 自動起動しない | 設定画面の自動起動、`HKCU\...\Run` の `VRCStreamRecorder` を確認 |

## 14. 制限事項

- **SDR のみ**です。HDR / 10-bit 入力は録画開始に失敗し、トーンマッピングは
  行いません。
- **Windows 11 x86_64 のみ**です。Windows 10 と ARM64 は非対応です。
- コード署名は行いません。SmartScreen の警告が出る可能性があります。
- ログファイルは作成しません。診断情報はメモリ上のリングバッファに保持され、
  設定画面から確認・コピーできます。`--debug` を付けると stderr にも出力します。
- AMD GPU の Windows 11 実機受け入れは未実施です。NVIDIA / Intel の実機
  経路も未検証です。
- 2160p60 / H.264 level 5.2 の実機確認は未実施です。
- インストーラー、配布パッケージ、自動更新は Plan 3 で実装・CI 定義済み
  ですが、実リリース、Windows 実機でのインストール、自動更新の適用は未検証
  です。コード署名は既定では行いません。

# OSC 制御

VRC Stream Recorder は VRChat の OSC を使って録画を開始・停止し、実際の録画
状態を VRChat へ書き戻します。

## 1. ポートの向き

VRChat の既定に合わせ、アプリは次の向きで通信します。

| 方向 | 既定ポート | 用途 |
|---|---:|---|
| VRChat → アプリ | **9001** | アプリが VRChat のパラメータ変更を受信 |
| アプリ → VRChat | **9000** | アプリが録画状態を送信 |

要件書 §10.1 には「受信 9000 / 送信 9001」とありますが、これは VRChat の
既定と逆です。本アプリは VRChat の実際の既定（VRChat が 9000 で受信し、
9001 へ送信する）に合わせています。

アプリはループバック (`127.0.0.1`) のみで受信します。ポートは設定画面または
`config.toml` で変更できます。

```toml
[osc]
enabled = true
listen_port = 9001        # VRChat -> アプリ
vrchat_input_port = 9000  # アプリ -> VRChat
record_param = "VRCStreamCam_Record"
mic_param = "VRCStreamCam_Mic"
vrchat_audio_param = "VRCStreamCam_VRChatAudio"
vrchat_audio_source_param = "VRCStreamCam_SystemAudio"
immediate_mode_param = "VRCStreamCam_ImmediateMode"
```

送受信ポートは同じ値にできません。変更後は設定を保存してください。アプリは
OSC サービスを再起動します。受信ポートを変更した場合は、VRChat 側の送信先も
合わせてください。

## 2. VRChat 側の設定

VRChat の Action Menu → Options → **OSC → Enabled** を有効にします。起動
オプションで指定する場合は、VRChat の受信 9000 / 送信 9001 に合わせます。

```text
--osc=9000:127.0.0.1:9001
```

形式は `--osc=<VRChatの受信ポート>:<送信先IP>:<VRChatの送信ポート>` です。
アプリのポートを変更した場合は、VRChat の送信先をアプリの `listen_port` に
合わせてください。

## 3. パラメータ

| 目的 | 既定のアドレス | 設定キー |
|---|---|---|
| 録画の開始 / 停止 | `/avatar/parameters/VRCStreamCam_Record` | `osc.record_param` |
| マイク音声 | `/avatar/parameters/VRCStreamCam_Mic` | `osc.mic_param` |
| VRChat 音声 | `/avatar/parameters/VRCStreamCam_VRChatAudio` | `osc.vrchat_audio_param` |
| VRChat 音声の取得先 | `/avatar/parameters/VRCStreamCam_SystemAudio` | `osc.vrchat_audio_source_param` |
| 即時録画モード | `/avatar/parameters/VRCStreamCam_ImmediateMode` | `osc.immediate_mode_param` |

パラメータ名は `[A-Za-z0-9_]` のみ使用できます。5 つのパラメータ名は重複
できません。アバターの Modular Avatar パラメータなどと合わせる場合は、
設定側の名前も同じにしてください。

## 4. 録画 Bool の動作

録画パラメータはコマンドと状態を兼ねます。

- `false` → `true`: 録画開始要求
- `true` → `false`: 録画停止要求
- 同じ値が連続して届いても動作しません（エッジトリガー）
- グレース期間中の初期値 `true` では録画を開始しません
- 即時録画モードが ON の間は、開始・停止要求を無視します
- アプリは実際の録画状態を VRChat へ書き戻します

### 初期グレース

**最初にパラメータを受信した時点から 2 秒間**は、値の更新だけを行い、録画の
開始・停止や音声の切り替えには反応しません。グレース中の `true` は開始要求に
なりません。VRChat が起動時に初期値を送るかどうかには依存せず、アプリ起動時刻
からではなく最初の受信パケットから計測します。音声取得先の初期値は、設定画面
の「VRChat 音声の取得先」と一致させています。

### 状態の書き戻し

アプリは次のタイミングで録画パラメータを書き戻します。

| タイミング | 書き戻す値 |
|---|---|
| 録画開始成功 | `true` |
| 通常停止（トレイ / UI / OSC / 終了） | `false` |
| 開始失敗 | `false` |
| 入力消失による自動停止 | `false` |
| 空き容量不足による自動停止 | `false` |
| パイプラインエラーなどその他の自動停止 | `false` |

UDP のため書き戻しはベストエフォートです。VRChat が起動していない、OSC が
無効、ポートが違うなどの場合、アプリはエラーにせず送信を諦めます。

### 即時録画モード

設定画面の **システム** タブにある「即時録画モード」、または OSC の
`VRCStreamCam_ImmediateMode` で切り替えます。既定は **OFF** です。設定は
`config.toml` の `system.immediate_mode` に保存されます。

ON の間は、Spout2 / Spout2PW の信号が **1 秒間安定して存在**すると、録画を
自動で開始します。アプリ起動時やモードを ON にした時点ですでに信号がある
場合も、1 秒安定した時点で開始します。信号の監視はプラットフォームの軽量な
presence 確認だけを使い、録画パイプラインは開始するまで作りません。

- **ON 中は手動操作が無効です。** トレイ / 設定画面の録画開始・停止は
  グレーアウトし、OSC の録画 Bool（`VRCStreamCam_Record`）も無視されます。
  停止するには、先に即時モードを OFF にしてから手動で停止してください。
  アプリ終了、入力消失、空き容量不足、パイプラインエラーによる停止は
  ON 中でも動作します。
- **録画中のモード変更は録画を止めません。** ON → OFF でも現在のファイルは
  継続し、手動停止が有効になります。OFF → ON でも現在の録画を分割したり、
  二重に開始したりしません。
- **信号消失は既存の 5 秒 watchdog で停止します。** 信号が消えてもすぐには
  止めず、最後のフレームから 5 秒で自動停止して MP4 を確定します。ON のまま
  信号が再出現すると、1 秒安定後に新しいファイルで自動再開します。
- **開始失敗はラッチします。** 音声・空き容量・エンコーダなどの事前確認に
  失敗した場合、通知は 1 回だけ表示し、同じ信号が存在し続ける間は再試行
  しません。信号が 1 秒以上消えるか、モードを OFF → ON にすると再試行
  できます。ディスク不足などを直したうえで再アームしてください。
- **状態は従来どおり書き戻します。** 自動開始で `true`、自動停止で `false`
  を `VRCStreamCam_Record` に送ります。

信号の検出方法はプラットフォームで異なります。

- **Linux**: Spout2PW が公開する `VRCSender1` 映像ノードの有無を `pw-dump`
  で確認します。VRChat のカメラと Spout2PW が動作している必要があります。
- **Windows**: Spout2 の送信元 `VRCSender1` を SpoutDX で列挙して確認します。
  VRChat の Stream Camera を Spout2 出力で有効にしてください。

## 5. マイク / VRChat 音声 / 音声取得先の切り替え

マイク、VRChat 音声、VRChat 音声の取得先の Bool は、**次の録画から**反映
されます。

- 録画中に切り替えても、現在のファイルのトラック構成・内容は変わりません。
- 現在の録画を停止し、次に開始した録画から新しい設定が使われます。
- 音声トラック構成（1 / 2 / 3 系列）自体は設定画面で変更します。OSC の
  切り替えではトラック数を変更しません。
- マイク / VRChat 音声の Bool は各トラックの有効 / 無効を切り替えます。
- VRChat 音声の取得先の Bool は、`false` でアプリ単体（VRChat のみ）、
  `true` でシステム全体を選びます。設定画面の「VRChat 音声の取得先」と同じ
  設定を変更し、録画中の切り替えは次の録画から反映されます。OSC からの変更は
  `config.toml` に保存され、設定画面にも反映されます。

## 6. `oscsend` の例

`oscsend` は liblo のツールです。Ubuntu では `liblo-tools`、Arch では `liblo`
を入れてください。

```bash
# Ubuntu
sudo apt install liblo-tools

# Arch
sudo pacman -S liblo
```

Bool は liblo の `T` / `F` で送れます。アプリは整数の `0` / `1` も Bool と
して受け付けます。

```bash
# 録画開始
oscsend 127.0.0.1 9001 /avatar/parameters/VRCStreamCam_Record T

# 録画停止
oscsend 127.0.0.1 9001 /avatar/parameters/VRCStreamCam_Record F

# マイクを次の録画からオフ
oscsend 127.0.0.1 9001 /avatar/parameters/VRCStreamCam_Mic F

# VRChat 音声を次の録画からオフ
oscsend 127.0.0.1 9001 /avatar/parameters/VRCStreamCam_VRChatAudio F

# VRChat 音声の取得先を次の録画からシステム全体に（T = system）
oscsend 127.0.0.1 9001 /avatar/parameters/VRCStreamCam_SystemAudio T

# アプリ単体（VRChat のみ）に戻す（F = app）
oscsend 127.0.0.1 9001 /avatar/parameters/VRCStreamCam_SystemAudio F

# 即時録画モードを ON（Spout2 信号が 1 秒安定すると自動開始）
oscsend 127.0.0.1 9001 /avatar/parameters/VRCStreamCam_ImmediateMode T

# 即時録画モードを OFF（録画中の場合は継続し、手動停止が有効になる）
oscsend 127.0.0.1 9001 /avatar/parameters/VRCStreamCam_ImmediateMode F

# 整数 0/1 でも可
oscsend 127.0.0.1 9001 /avatar/parameters/VRCStreamCam_Record i 1
```

`oscsend` の送信先はアプリの受信ポート（既定 9001）です。VRChat の受信
ポート 9000 ではありません。

## 7. トラブルシューティング

- **アプリに届かない**: アプリの `listen_port`（既定 9001）へ送っているか、
  OSC が有効かを確認します。`ss -lunp | grep 9001` で待受を確認できます。
- **VRChat に状態が返らない**: VRChat の OSC が有効で、アプリの
  `vrchat_input_port`（既定 9000）へ送っているかを確認します。
- **ポート競合**: 起動時に OSC のバインドに失敗すると、トレイ通知で
  「OSC を利用できません」と表示されます。他の OSC アプリを停止するか、
  設定でポートを変更してください。
- **初期値で録画が始まらない**: 仕様どおりです。最初のパラメータ受信から
  2 秒のグレース後、値が変化したときだけ反応します。
- **即時モードで録画が始まらない**: モードが ON か、Spout2 / Spout2PW の信号が
  1 秒以上安定して存在するかを確認します。Linux は
  `pw-dump | grep -i -E 'VRCSender1|Spout2PW'`、Windows は VRChat の Stream
  Camera が Spout2 出力になっているかを確認してください。開始失敗後は
  ラッチしているため、信号を消すかモードを OFF → ON にしてください。
- **即時モード中に OSC で録画を止められない**: 仕様どおりです。手動停止は
  モードを OFF にしてから行います。
- **設定変更が反映されない**: OSC の設定を保存するとサービスが再起動します。
  同じポートのまま変更した場合も再起動されます。失敗した場合は以前の設定で
  動作を続けます。

# OSC 制御

VRC Stream Recorder は VRChat の OSC を使って録画を開始・停止し、実際の録画
状態を VRChat へ書き戻します。

## 1. ポートの向き

VRChat の既定に合わせ、アプリは次の向きで通信します。

| 方向 | 既定ポート | 用途 |
|---|---:|---|
| VRChat → アプリ | **9001** | アプリが VRChat のパラメータ変更を受信 |
| アプリ → VRChat | **9000** | アプリが録画状態とチャットボックスを送信 |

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
chatbox = true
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

パラメータ名は `[A-Za-z0-9_]` のみ使用できます。4 つのパラメータ名は重複
できません。アバターの Modular Avatar パラメータなどと合わせる場合は、
設定側の名前も同じにしてください。

## 4. 録画 Bool の動作

録画パラメータはコマンドと状態を兼ねます。

- `false` → `true`: 録画開始要求
- `true` → `false`: 録画停止要求
- 同じ値が連続して届いても動作しません（エッジトリガー）
- グレース期間中の初期値 `true` では録画を開始しません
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

## 6. チャットボックス

`osc.chatbox = true`（既定）のとき、録画開始と、**トレイ / 設定画面 / OSC
からの手動停止**を VRChat のチャットボックスへ送信します。

- 送信先は `/chatbox/input`
- 引数は `[メッセージ, true, false]`（即時表示、通知音なし）
- メッセージは UI 言語（日本語 / 英語）に従います
- エラー通知はチャットボックスではなくトレイ通知です
- `osc.chatbox = false` で無効にできます

自動停止（入力消失・空き容量不足・パイプラインエラー・解像度分割）とアプリ
終了時は、チャットボックスへメッセージを送りません。録画状態の書き戻し
(`false`) だけを行います。

VRChat 側でチャットボックスが無効な場合、メッセージは表示されません。

## 7. `oscsend` の例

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

# 整数 0/1 でも可
oscsend 127.0.0.1 9001 /avatar/parameters/VRCStreamCam_Record i 1
```

`oscsend` の送信先はアプリの受信ポート（既定 9001）です。VRChat の受信
ポート 9000 ではありません。

## 8. トラブルシューティング

- **アプリに届かない**: アプリの `listen_port`（既定 9001）へ送っているか、
  OSC が有効かを確認します。`ss -lunp | grep 9001` で待受を確認できます。
- **VRChat に状態が返らない**: VRChat の OSC が有効で、アプリの
  `vrchat_input_port`（既定 9000）へ送っているかを確認します。
- **ポート競合**: 起動時に OSC のバインドに失敗すると、トレイ通知で
  「OSC を利用できません」と表示されます。他の OSC アプリを停止するか、
  設定でポートを変更してください。
- **初期値で録画が始まらない**: 仕様どおりです。最初のパラメータ受信から
  2 秒のグレース後、値が変化したときだけ反応します。
- **設定変更が反映されない**: OSC の設定を保存するとサービスが再起動します。
  同じポートのまま変更した場合も再起動されます。失敗した場合は以前の設定で
  動作を続けます。

# VRC Stream Recorder 実装計画インデックス

設計書: `docs/superpowers/specs/2026-12-08-vrc-stream-recorder-design.md`

実装は 3 つの計画に分割する。各計画は単独で「動作するソフトウェア」まで到達する。

| 順序 | 計画 | 内容 | 完了時に動くもの |
|---:|---|---|---|
| 1 | [`2026-12-08-vrc-stream-recorder-01-foundation-linux.md`](2026-12-08-vrc-stream-recorder-01-foundation-linux.md) | 基盤、設定、診断、i18n、PipeWire 映像、マイク、VRChat アプリ音声、1/2/3 トラック、fMP4、状態機械、入力消失、容量監視、解像度分割、OSC、トレイ、設定画面 | Linux x86_64 の実用版 |
| 2 | [`2026-12-08-vrc-stream-recorder-02-windows.md`](2026-12-08-vrc-stream-recorder-02-windows.md) | `spout2src` (Spout2 SDK + D3D11)、WASAPI プロセスループバック、AMF エンコーダ、Win32 トレイ/通知、Windows 11 チェック、自動起動、名前付きパイプ | Windows 11 x86_64 の実用版 |
| 3 | [`2026-12-08-vrc-stream-recorder-03-distribution-update.md`](2026-12-08-vrc-stream-recorder-03-distribution-update.md) | Windows インストーラ、Linux deb/AppImage/tar.gz/Arch、GStreamer 同梱、Ed25519 更新署名、自動更新、GPL ソース、受け入れ | 配布・更新可能なリリース |

## 実行順序

1. Plan 1 の Task 0〜26。
2. Plan 2 の Task W1〜W12。
3. Plan 3 の Task D1〜D10。
4. `docs/acceptance.md` の Windows 実機 / Linux 実機チェックを実施。

## 重要な制約

- Windows 11 build 22000 以降のみ。Windows 実機は AMD GPU、受け入れ時のみ確認可能。
- HDR は非対応（開始失敗＋通知）。コード署名は未実施（更新署名のみ）。
- Linux の実 VRChat / Spout2PW は開発環境にない。`pw-play` とテストソースで検証する。
- GPL-3.0-or-later。x264enc の GPL 対応ソースを配布物に含める。
- ログファイルは作らない。診断はメモリ上のリングバッファのみ。

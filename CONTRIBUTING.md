# Contributing

Issue / PR を歓迎します。English is welcome.

## 外部コントリビューター

1. 大きな変更は、着手前に Issue で相談する。
2. `main` を最新にして fork し、作業ブランチを切る（`feat/...`, `fix/...`, `docs/...`）。
3. 変更を実装し、ローカル検証を実行する。

   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets --locked -- -D warnings
   cargo test --workspace --locked -- --test-threads=1
   ```

   GStreamer の実パイプラインテストがあるため、テストは直列で実行します。

4. ドキュメントを更新する（下記）。
5. PR を作成し、テンプレートの項目を埋める。

- `main` への直接 push はできません。
- 初回の PR は、GitHub の仕様によりワークフロー実行にメンテナーの承認が必要です。
- レビューと返信は best-effort です。
- バグ修正は再現テストを同じ PR に含めてください。
- 脆弱性は公開 Issue ではなく [SECURITY.md](SECURITY.md) へ報告してください。

## メンテナー

1. `main` を最新にする。
2. `git worktree` で作業ブランチを切る。

   ```bash
   git worktree add ../vrc-stream-recorder-<topic> -b <type>/<topic>
   ```

3. 変更を実装し、ローカル検証を直列で実行する。
4. ドキュメントを更新する（下記）。
5. PR を作成し、CI が緑になってからマージする。

`main` への直接 push、force push、`main` の削除は禁止されています（branch protection）。
マージ後は作業ブランチを削除します。

## コミット

- `feat:`, `fix:`, `docs:`, `ci:`, `chore:`, `build:` の接頭辞を使う。
- 1コミット1目的。コードと無関係な整形を混ぜない。
- バグ修正は再現テストを同じ PR に含める。

## ドキュメント更新の目安

| 変更 | 更新先 |
|---|---|
| 機能・制約 | `README.md` |
| Windows / Linux セットアップ | `docs/setup/` |
| OSC | `docs/osc.md` |
| 受け入れ基準 | `docs/acceptance.md` |
| パッケージ・リリース・署名 | `docs/release.md` |
| 設計判断 | `docs/superpowers/specs/` |
| 優先度・残作業 | GitHub Issues / Milestones |

## パッケージ変更

deb / AppImage / tar.gz / Arch / Windows installer に影響する変更は、PR に `bundle-check` ラベルを付けてパッケージ CI を実行します。`packaging/`、`scripts/`、`Cargo.toml`、GStreamer の同梱方針を変えた場合は `docs/release.md` も更新してください。

## セキュリティ

- 認証情報、Cookie、署名秘密鍵、生ログをコミットしない。
- 個人情報を含むフィクスチャは匿名化する。
- ネットワーク通信や更新機構を追加する場合は、設計書とプライバシー文書を更新する。
- 脆弱性の報告は [SECURITY.md](SECURITY.md) を使う。

## ライセンス

- アプリ本体: GPL-3.0-or-later（`LICENSE`）
- 同梱 GStreamer / x264 / フォント / その他: `packaging/linux/THIRD_PARTY_LICENSES.txt`、`packaging/windows/THIRD_PARTY_LICENSES.txt`、`docs/release.md`
- 第三者アセットを追加・更新した場合は、同梱一覧とライセンス表示を更新する

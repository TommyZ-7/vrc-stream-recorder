## 目的

<!-- 何を解決するか。関連 Issue は「Closes #123」の形式でリンクする。English is welcome. -->

## 変更内容

-

## 検証

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings`
- [ ] `cargo test --workspace --locked -- --test-threads=1`
- [ ] 実機で動作確認（OS / GPU: ）

## 影響

- [ ] 録画パイプライン（映像 / 音声 / mux / エンコーダー）
- [ ] パッケージ（deb / AppImage / tar.gz / Arch / Windows installer）
- [ ] 自動更新・署名
- [ ] プライバシー・ネットワーク通信
- [ ] ドキュメント

## チェックリスト

- [ ] 個人情報（VRChat のユーザーID・表示名・ローカルパス・生ログ）を含まない
- [ ] 大きな変更は事前に Issue で合意済み
- [ ] バグ修正には再現テストを追加した
- [ ] リリースノート用ラベル（`enhancement` / `bug`）を付けた

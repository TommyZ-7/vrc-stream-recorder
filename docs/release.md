# リリース手順

この文書は配布物と更新マニフェストのリリース手順をまとめます。CI
ワークフローの詳細は Plan 3 の D9 で追加します。

## 更新マニフェスト

`latest.json` は `UpdateManifest` で、`version`、言語別の `notes`、資産の
`assets` を持ちます。資産キーは次の 5 つです。

- `windows-x86_64`
- `linux-x86_64-appimage`
- `linux-x86_64-deb`
- `linux-x86_64-tar`
- `linux-x86_64-arch`

各資産は `url`、SHA-256 (`sha256`)、バイト単位の `size` を持ちます。
クライアントは `latest.json` の**署名対象バイト列そのもの**を検証してから
JSON を解析します。資産は 512 MiB を上限に一時ファイルへストリームし、
転送中に進捗を報告しながら SHA-256 とサイズを検証します。検証に失敗した
一時ファイルは削除され、`dest` を置き換えません。

署名は `latest.json` を書き出した後に、そのファイルを再整形せず行います。
`latest.json.sig` は base64 の Ed25519 署名です。

## 署名鍵の生成

リポジトリには開発用の公開鍵
(`crates/updater/dev-public-key.txt`) だけをコミットします。開発用の秘密鍵は
コミットしません。本番の秘密鍵は GitHub Actions の
`UPDATE_SIGNING_KEY` Secret に base64 の 32 バイト seed として保存します。

```bash
cargo run -p vrc-xtask -- keygen \
  --out "$HOME/.config/vrc-stream-recorder/update-signing-key.txt"
```

`keygen` は seed を base64 で書き出し、Unix ではパーミッションを `0600` に
します。Windows ではファイル ACL を変更しないため、ACL で保護した
ディレクトリに置くか、Unix/CI 上で生成してください。標準出力に表示される
公開鍵を `crates/updater/dev-public-key.txt` に書くか、リリースビルドの
`UPDATE_PUBLIC_KEY` に渡します。秘密鍵ファイルをリポジトリへ追加しないで
ください。

### ビルド時の公開鍵

`vrc-updater` の `build.rs` は `UPDATE_PUBLIC_KEY` を読み、カンマ区切りの
base64 公開鍵セットとしてバイナリへ埋め込みます。

```bash
UPDATE_PUBLIC_KEY="$(cat production-public-key.txt)" \
  cargo build --release -p vrc-app
```

- **リリースビルドでは必須です。** 未設定のまま `--release` でビルドすると
  `build.rs` がコンパイルを失敗させます。開発用鍵へ暗黙にフォールバック
  しません。
- 開発用公開鍵へのフォールバックは debug ビルド、テスト、または明示的な
  `--features dev-key` のときだけ有効です。`dev-key` を本番リリースに使わないで
  ください。
- ローテーション中は `UPDATE_PUBLIC_KEY=<旧鍵>,<新鍵>` のように
  カンマ区切りで複数の鍵を埋め込み、どちらか一方の署名を受理します。
- D9 のリリース CI は Windows / Linux / Arch の**すべてのビルドジョブ**で
  `UPDATE_PUBLIC_KEY` を設定する必要があります。`latest.json` を生成・署名・
  検証する publish ジョブも同じ鍵セットを使います。

## 署名と検証

```bash
cargo run -p vrc-xtask -- sign-manifest \
  --key "$HOME/.config/vrc-stream-recorder/update-signing-key.txt" \
  --in latest.json --out latest.json.sig

cargo run -p vrc-xtask -- verify-manifest \
  --manifest latest.json --sig latest.json.sig
```

`verify-manifest` は既定でビルド時に埋め込まれた鍵セットを使います。別の鍵で
確認するときは `--public-key <base64>`（カンマ区切り可）または
`--public-key <公開鍵ファイル>` を指定します。`cargo xtask ...` の短縮形も
使えます (`.cargo/config.toml` の alias)。

## 鍵のローテーション

1. 新しい鍵を `keygen` で生成し、公開鍵を安全な場所に控えます。
2. 移行リリースは `UPDATE_PUBLIC_KEY=<旧公開鍵>,<新公開鍵>` でビルドし、
   **旧鍵と新鍵の両方を信頼**させます。このリリースの `latest.json` は
   **旧鍵で署名**します。旧バージョンのクライアントは旧鍵を信頼しているため
   自動更新でき、移行リリース以後のクライアントは両方の鍵を信頼します。
3. 移行リリースの公開後、次のリリースは `UPDATE_PUBLIC_KEY=<新公開鍵>` で
   ビルドし、`latest.json` を**新鍵で署名**します。移行リリースを経た
   クライアントは新鍵を信頼しています。
4. 旧鍵は移行リリースが公開され、更新が行き渡るまで保持します。その後は
   失効させ、`UPDATE_SIGNING_KEY` Secret とローカルの鍵ファイルを削除します。

移行リリースを経ていない旧クライアントが新鍵署名のマニフェストを取得すると、
署名検証エラーとして**拒否**されます（バージョンだけを見て更新をスキップ
することはありません）。その場合は移行リリースを手動でインストールして
ください。移行リリースの署名鍵と埋め込み公開鍵を混同しないでください。

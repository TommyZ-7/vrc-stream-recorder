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
JSON を解析し、ダウンロードした資産の SHA-256 とサイズを検証します。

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

`keygen` は seed を base64 で書き出し、パーミッションを `0600` にします。
標準出力に表示される公開鍵を `crates/updater/dev-public-key.txt` に書くか、
リリースビルドの `UPDATE_PUBLIC_KEY` に渡します。秘密鍵ファイルを
リポジトリへ追加しないでください。

### ビルド時の公開鍵

`vrc-updater` はコンパイル時に `UPDATE_PUBLIC_KEY` が設定されていればその
base64 公開鍵を埋め込み、未設定なら開発用公開鍵を使います。

```bash
UPDATE_PUBLIC_KEY="$(cat production-public-key.txt)" \
  cargo build --release -p vrc-app
```

リリースビルドでは必ず `UPDATE_PUBLIC_KEY` を設定してください。設定を忘れる
と開発用鍵を信頼するバイナリになります。

## 署名と検証

```bash
cargo run -p vrc-xtask -- sign-manifest \
  --key "$HOME/.config/vrc-stream-recorder/update-signing-key.txt" \
  --in latest.json --out latest.json.sig

cargo run -p vrc-xtask -- verify-manifest \
  --manifest latest.json --sig latest.json.sig
```

`verify-manifest` は既定でビルド時に埋め込まれた鍵を使います。別の鍵で確認
するときは `--public-key <base64>` または `--public-key <公開鍵ファイル>` を
指定します。`cargo xtask ...` の短縮形も使えます
(`.cargo/config.toml` の alias)。

## 鍵のローテーション

1. 新しい鍵を `keygen` で生成し、公開鍵を安全な場所に控えます。
2. 移行リリースでは、**新しい公開鍵を埋め込んでビルド**します
   (`UPDATE_PUBLIC_KEY=<新公開鍵>`)。ただし、そのリリースの `latest.json` は
   **旧鍵で署名**します。旧バージョンのクライアントは旧鍵を信頼しているため、
   この移行リリースへ自動更新できます。
3. 移行リリースの公開後、次のリリースから `latest.json` を新鍵で署名します。
   移行リリース以降のクライアントは新鍵を信頼しています。
4. 旧鍵は移行リリースが公開され、更新が行き渡るまで保持します。その後は
   失効させ、`UPDATE_SIGNING_KEY` Secret とローカルの鍵ファイルを削除します。

旧鍵のまま新鍵で署名したマニフェストを公開すると、既存クライアントは更新を
検証できず拒否します。移行リリースの署名鍵と埋め込み公開鍵を混同しないで
ください。

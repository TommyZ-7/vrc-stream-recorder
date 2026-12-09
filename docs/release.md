# リリース手順

この文書は VRC Stream Recorder の配布物、更新マニフェスト、署名鍵の
リリース手順をまとめます。GitHub Actions の定義は
[`.github/workflows/release.yml`](../.github/workflows/release.yml) です。

> **検証状況:** ワークフローとスクリプトは定義済みですが、このリポジトリの
> 開発環境では GitHub Actions のリリース実行、Windows 実機、AMD GPU、
> インストーラー、自動更新の実適用を確認していません。CI の成功やパッケージ
> の生成は、実機受け入れの証明ではありません。状況は
> [受け入れ基準](acceptance.md) に記録します。

## 1. リリース資産

`v<version>` タグ、または `workflow_dispatch` の `publish=true` で、次の
資産を 1 つの GitHub Release にまとめます。

| 資産 | ファイル名 |
|---|---|
| Windows インストーラー | `VRCStreamRecorder-<version>-windows-x86_64-setup.exe` |
| Linux AppImage | `VRCStreamRecorder-<version>-linux-x86_64.AppImage` |
| Ubuntu deb | `VRCStreamRecorder-<version>-linux-x86_64.deb` |
| Linux tar.gz | `VRCStreamRecorder-<version>-linux-x86_64.tar.gz` |
| Arch Linux パッケージ | `vrc-stream-recorder-<arch-version>-1-x86_64.pkg.tar.zst` |
| アプリの対応ソース | `VRCStreamRecorder-<version>-source.tar.gz` |
| 第三者の対応ソース | `third-party-source.tar.gz` |
| ソース提供の案内 | `SOURCE-OFFER.txt` |
| 更新マニフェスト | `latest.json` |
| マニフェスト署名 | `latest.json.sig` |
| 全資産の SHA-256 | `SHA256SUMS` |
| 更新署名の公開鍵 | `update-public-key.txt` |
| ライセンス | `LICENSE`, `THIRD_PARTY_LICENSES-linux.txt`, `BUNDLED_LIBRARIES-linux.txt`, `THIRD_PARTY_LICENSES-windows.txt`, `LICENSE-GStreamer-LGPL-2.1.txt`, `LICENSE-glib-LGPL-2.1.txt`, `LICENSE-libpulse-LGPL-2.1.txt`, `LICENSE-x264-GPL-2.0.txt`, `LICENSE-libx264-GPL-2.0.txt`, `LICENSE-PipeWire-MIT.txt`, `LICENSE-FDK-AAC.txt`, `LICENSE-Apache-2.0.txt`, `LICENSE-Spout2-BSD-2-Clause.txt`, `LICENSE-NotoSansJP-OFL-1.1.txt`, `OFL.txt` |

Arch の `pkgver` はハイフンを含められないため、`0.1.1-test` のような
プレリリース版はパッケージ名だけ `0.1.1_test` になります。`latest.json` の
`version` は元の SemVer のままです。

`latest.json` が更新対象として持つのは次の 5 つのバイナリだけです。ソース、
ライセンス、`SHA256SUMS` は更新マニフェストには含めません。

- `windows-x86_64`
- `linux-x86_64-appimage`
- `linux-x86_64-deb`
- `linux-x86_64-tar`
- `linux-x86_64-arch`

## 2. 事前に必要な設定

### 2.1 リポジトリ変数

| 名前 | 種類 | 内容 |
|---|---|---|
| `UPDATE_PUBLIC_KEY` | Repository variable | base64 の Ed25519 公開鍵。リリースバイナリに埋め込む |

公開鍵は秘密情報ではありません。リリースビルドでは必ず設定します。未設定の
場合、`release.yml` はビルドを開始せずに失敗します。開発用公開鍵
(`crates/updater/dev-public-key.txt`) を信頼するバイナリをリリースしないため
です。

### 2.2 リポジトリ Secret

| 名前 | 必須 | 内容 |
|---|---|---|
| `UPDATE_SIGNING_KEY` | 必須 | base64 の Ed25519 32 バイト seed。`latest.json` の署名に使う |
| `WINDOWS_CERT_PFX` | 任意 | コード署名用 PFX のパス。CI では通常使わない |
| `WINDOWS_CERT_PFX_BASE64` | 任意 | PFX を base64 にしたもの。CI 向け |
| `WINDOWS_CERT_PASSWORD` | 任意 | PFX のパスワード。PFX を設定した場合は必須 |
| `WINDOWS_TIMESTAMP_URL` | 任意 | `signtool` のタイムスタンプ URL。既定は `http://timestamp.digicert.com` |

`UPDATE_SIGNING_KEY` と `WINDOWS_CERT_PASSWORD` はログに出しません。
`release.yml` は署名鍵を `mktemp` の一時ファイル（`umask 077`）に書き、
署名後に削除します。シェルの `set -x` は署名ステップで使いません。

### 2.3 コード署名

コード署名は必須ではありません。`WINDOWS_CERT_PFX` と
`WINDOWS_CERT_PFX_BASE64` のどちらも未設定の場合、
`scripts/build-installer.ps1` は署名をスキップし、未署名のインストーラーを
残します。証明書 Secret を設定した場合だけ `signtool sign` と
`signtool verify` を実行し、失敗すればリリースを中止します。

未署名のインストーラーでは SmartScreen の警告が出る可能性があります。
「コード署名済み」と記載できるのは、証明書 Secret を設定して CI の
`signtool verify` が成功したリリースだけです。

## 3. 通常のリリース

1. `Cargo.toml` の `[workspace.package].version` を更新します。
   `Cargo.lock` も更新し、次のチェックを通します。

   ```bash
   cargo fmt --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace -- --test-threads=1
   cargo run -p vrc-app -- --check
   ```

2. 変更をコミットします。`v<version>` タグを打って push します。

   ```bash
   git tag v0.2.0
   git push origin v0.2.0
   ```

   タグの version は `Cargo.toml` の version と一致している必要があります。
   一致しない場合、`version` ジョブが失敗し、ビルドは始まりません。

3. GitHub Actions の `release` ワークフローが次を実行します。

   - `version`: タグ / 手動入力の検証、`UPDATE_PUBLIC_KEY` の存在確認
   - `gstreamer-linux`: Ubuntu 24.04 で GStreamer 1.28.8 の portable prefix
     (`gstreamer-1.28.8-linux-x86_64.tar.xz`) をビルドし、成果物にアップロード
   - `windows`: GStreamer 1.28.8 の導入、リリースビルド、ステージング、
     `--check`、Inno Setup、任意のコード署名、サイレントインストール試験
   - `linux`: prefix を展開して `GSTREAMER_PREFIX` を設定し、deb / AppImage /
     tar.gz をビルド。private wrapper の `--check`、`ldd`、パッケージ
     メタデータを検証
   - `arch`: Arch コンテナでネイティブ GStreamer 1.28.8 を検証し
     (`GSTREAMER_PREFIX=/usr`)、チェックアウトしたコミットから `makepkg`。
     private wrapper の `--check` とメタデータを検証
   - `publish`: 資産の検証、アプリ / 第三者ソースの収集、`latest.json` の
     生成、Ed25519 署名、SHA-256、下書きリリースへのアップロード、
     アップロード結果の照合、公開

4. `publish` は最初に **下書き** リリースを作り、全資産をアップロードして
   から公開します。署名検証、`latest.json` のハッシュ / サイズ検証、
   `sha256sum -c SHA256SUMS` のいずれかが失敗した場合、そのリリースは
   公開されません。

`gstreamer-linux` ジョブは Ubuntu 24.04 で
`scripts/build-gstreamer-linux.sh` を実行し、GStreamer 1.28.8 prefix を
`gstreamer-1.28.8-linux-x86_64.tar.xz` として保存します。Ubuntu 24.04 の
apt Meson は 1.3.2 で GStreamer 1.28.8 の要件 (>= 1.4) を満たさないため、
CI は venv に Meson >= 1.7 を導入して PATH に追加します。ローカルで
prefix をビルドする場合も `meson --version` が 1.4 以上であることを
`--check-deps` が確認します。deb / AppImage / tar.gz ジョブはこの artifact
を展開して `GSTREAMER_PREFIX` に設定します。Arch ジョブは artifact を使わず、
Arch コンテナのネイティブ GStreamer 1.28.x（リリース時点は 1.28.9）を検証して
`GSTREAMER_PREFIX=/usr VRC_NATIVE_GSTREAMER_PREFIX=1` でパッケージします
（Ubuntu の libx264/libfdk-aac とは ABI が異なるため）。Arch では
`gst-plugin-va` が `libgstva.so`、`gst-plugin-pipewire` が
`libgstpipewire.so`、`gst-plugins-good` が `libgstpulseaudio.so`、
`gst-plugins-bad` が `libgstfdkaac.so` を提供します。ローカル開発でホストの
1.28.x を使う場合は明示的に `GSTREAMER_PREFIX=/usr` を設定できますが、
それは dev build であり Ubuntu 24.04 の受け入れではありません。Ubuntu
portable prefix は Vulkan Video を無効化しています。

5. 公開後、リリースページで次を確認します。

   ```bash
   gh release download v0.2.0 --pattern SHA256SUMS
   sha256sum -c SHA256SUMS
   cargo run -p vrc-xtask -- verify-manifest \
     --manifest latest.json --sig latest.json.sig \
     --public-key "$(cat production-public-key.txt)"
   ```

   `latest.json` と `latest.json.sig` は
   `https://github.com/<repo>/releases/latest/download/` から取得できます。
   アプリはこの URL を更新確認に使います。

## 4. 手動実行（ドライラン / 再実行）

`workflow_dispatch` では `version` と `publish` を指定します。

- `publish=false`（既定）: 全資産をビルドし、署名・ハッシュ検証まで実行して
  `release-dry-run-<version>` ワークフロー成果物に保存します。GitHub Release
  は作りません。`DRY-RUN.txt` に、`latest.json` の URL が存在しない旨を
  記録します。
- `publish=true`: `Cargo.toml` と同じ version だけ許可します。タグがなければ
  作成し、下書きリリースにアップロードして検証後に公開します。

`publish=false` では `Cargo.toml` と異なる version も指定できます。これは
パッケージ名とマニフェストの生成を試すためのドライランであり、生成された
バイナリの内部 version は `Cargo.toml` のままです。公開には使えません。

## 5. `latest.json` の生成と署名

`scripts/make-latest-json.sh` は、実際にアップロードする 5 つの資産から
SHA-256 とサイズを計算し、次の形の JSON を書きます。

```json
{
  "version": "0.2.0",
  "notes": {
    "ja": "...",
    "en": "..."
  },
  "assets": {
    "windows-x86_64": {
      "url": "https://github.com/TommyZ-7/vrc-stream-recorder/releases/download/v0.2.0/VRCStreamRecorder-0.2.0-windows-x86_64-setup.exe",
      "sha256": "...",
      "size": 123
    }
  }
}
```

生成例:

```bash
scripts/make-latest-json.sh \
  --version 0.2.0 \
  --repo TommyZ-7/vrc-stream-recorder \
  --tag v0.2.0 \
  --assets-dir dist \
  --windows VRCStreamRecorder-0.2.0-windows-x86_64-setup.exe \
  --appimage VRCStreamRecorder-0.2.0-linux-x86_64.AppImage \
  --deb VRCStreamRecorder-0.2.0-linux-x86_64.deb \
  --tar VRCStreamRecorder-0.2.0-linux-x86_64.tar.gz \
  --arch vrc-stream-recorder-0.2.0-1-x86_64.pkg.tar.zst \
  --notes-ja "..." --notes-en "..." \
  --out dist/latest.json
```

検証例:

```bash
scripts/make-latest-json.sh \
  --check dist/latest.json \
  --assets-dir dist \
  --version 0.2.0
```

署名は `latest.json` を書いた後に、そのファイルの**バイト列そのもの**に
対して行います。署名後に JSON を再整形しないでください。

```bash
umask 077
key_file="$(mktemp)"
trap 'rm -f "$key_file"' EXIT
printf '%s' "$UPDATE_SIGNING_KEY" > "$key_file"

cargo run --locked -p vrc-xtask -- sign-manifest \
  --key "$key_file" \
  --in dist/latest.json \
  --out dist/latest.json.sig

cargo run --locked -p vrc-xtask -- verify-manifest \
  --manifest dist/latest.json \
  --sig dist/latest.json.sig \
  --public-key "$UPDATE_PUBLIC_KEY"
```

`latest.json.sig` は base64 の Ed25519 署名です。クライアントはダウンロード
した `latest.json` のバイト列を検証してから JSON を解析し、資産の SHA-256 と
サイズを検証します。署名が一致しない、またはハッシュ / サイズが一致しない
場合は適用しません。

### 5.1 手動でリリースする場合

GitHub Actions を使わない場合も、同じ順序で作れます。

```bash
# 1. パッケージをビルドする（各スクリプトは cargo build を含む）
#    GStreamer 1.28.8 prefix は CI の gstreamer-linux ジョブ、または
#    scripts/build-gstreamer-linux.sh で用意し、GSTREAMER_PREFIX を設定する。
export GSTREAMER_PREFIX=/path/to/gstreamer-1.28.8
./scripts/build-deb.sh
./scripts/build-appimage.sh
VRC_SKIP_BUILD=1 ./scripts/build-tarball.sh
./scripts/check-linux-packages.sh --all dist
# Windows は scripts/stage-windows.ps1 -> scripts/build-installer.ps1
# Arch は packaging/arch/PKGBUILD を release commit から makepkg

# 2. アプリと第三者のソースを集める
git archive --format=tar.gz \
  --prefix="VRCStreamRecorder-0.2.0/" \
  -o "dist/VRCStreamRecorder-0.2.0-source.tar.gz" HEAD
./scripts/collect-third-party-source.sh --output dist --app-version 0.2.0

# 3. マニフェスト、署名、チェックサム
./scripts/make-latest-json.sh ... --out dist/latest.json
cargo run -p vrc-xtask -- sign-manifest \
  --key "$HOME/.config/vrc-stream-recorder/update-signing-key.txt" \
  --in dist/latest.json --out dist/latest.json.sig
./scripts/make-latest-json.sh --check dist/latest.json --assets-dir dist
(cd dist && find . -maxdepth 1 -type f ! -name SHA256SUMS -printf '%f\n' \
  | sort | xargs sha256sum > SHA256SUMS && sha256sum -c SHA256SUMS)

# 4. 下書きでアップロードし、確認後に公開
gh release create v0.2.0 --draft --title "VRC Stream Recorder 0.2.0" \
  --notes-file release-notes.md
gh release upload v0.2.0 dist/*
gh release edit v0.2.0 --draft=false --latest
```

## 6. GPL 対応ソースとライセンス

アプリ本体は GPL-3.0-or-later です。Windows インストーラーとすべての Linux
deb / AppImage / tar.gz は GStreamer 1.28.8、Arch はネイティブ 1.28.x を同梱します。
x264 は `x264enc` として使います。Linux パッケージは GStreamer のシステム
ランタイムに依存しません。

`scripts/collect-third-party-source.sh` は次の 1 組を
`third-party-source.tar.gz` にまとめ、`SOURCE-OFFER.txt` を出力します。

- GStreamer 1.28.8 の `gstreamer`, `gst-plugins-base`, `gst-plugins-good`,
  `gst-plugins-bad`, `gst-plugins-ugly`, `gst-libav`
- x264 の stable ソース
- ライセンス全文（GStreamer LGPL、glib/libpulse LGPL、x264 GPL、PipeWire MIT、
  FDK AAC、libva など）
- `DISTRO-SOURCE-PROVENANCE.txt`（glib / libpulse / libpipewire / libfdk-aac
  など distro 提供バイナリの source provenance）

```bash
# ダウンロードせずに対象 URL を確認する
./scripts/collect-third-party-source.sh --list

# 実際に収集する（リリース publish ジョブと同じ）
./scripts/collect-third-party-source.sh --output dist --app-version 0.2.0
```

上流ソースの取得に失敗した場合、リリースは中止します。GPL / LGPL の対応
ソースを欠いたバイナリを公開しないためです。アプリの対応ソースは
`VRCStreamRecorder-<version>-source.tar.gz` として別に添付します。

## 7. 署名鍵の生成とローテーション

### 7.1 生成

リポジトリには開発用の公開鍵 (`crates/updater/dev-public-key.txt`) だけを
コミットします。開発用の秘密鍵はコミットしません。

```bash
cargo run -p vrc-xtask -- keygen \
  --out "$HOME/.config/vrc-stream-recorder/update-signing-key.txt"
```

`keygen` は seed を base64 で書き出し、パーミッションを `0600` にします。
標準出力に表示される公開鍵をリポジトリ変数 `UPDATE_PUBLIC_KEY` に設定し、
秘密鍵の内容を Secret `UPDATE_SIGNING_KEY` に設定します。秘密鍵ファイルを
リポジトリへ追加しないでください。

### 7.2 ビルド時の公開鍵

`vrc-updater` はコンパイル時に `UPDATE_PUBLIC_KEY` が設定されていればその
base64 公開鍵を埋め込み、未設定なら開発用公開鍵を使います。

```bash
UPDATE_PUBLIC_KEY="$(cat production-public-key.txt)" \
  cargo build --release -p vrc-app
```

リリースワークフローは `UPDATE_PUBLIC_KEY` が未設定なら失敗します。設定を
忘れると開発用鍵を信頼するバイナリになるためです。

### 7.3 ローテーション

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

## 8. 検証と失敗時の扱い

- `latest.json` は生成したファイルをそのまま署名し、署名後に再整形しない。
- `latest.json.sig` はリリース前に `xtask verify-manifest` で検証する。
- `make-latest-json.sh --check` で 5 資産の SHA-256 とサイズを照合する。
- `SHA256SUMS` は全リリース資産を含み、`sha256sum -c` で検証する。
- GitHub Release は下書きで作り、資産名の一致を確認してから公開する。
- 署名、ハッシュ、資産名、ソース収集のいずれかが失敗した場合、公開しない。
- ログに秘密鍵、PFX、パスワード、トークンを出さない。

## 9. 既知の制限

- この文書のワークフローは定義済みですが、実際の GitHub Actions リリースは
  この環境で実行していません。
- Windows 11 / AMD GPU 実機、インストーラーの実インストール、自動更新の
  実適用は未検証です。
- コード署名は既定では行いません。証明書 Secret を設定した場合だけ
  `signtool` を実行します。
- リリース資産の配布と自動更新の受け入れ状況は
  [受け入れ基準](acceptance.md) を参照してください。

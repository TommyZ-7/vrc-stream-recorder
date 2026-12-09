#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Generate or verify the signed-update manifest (`latest.json`).
#
# The manifest is generated from the exact release assets that will be
# uploaded. The signature is created afterwards over the exact bytes written by
# this script; do not re-format the file after signing.
#
# Usage:
#   scripts/make-latest-json.sh \
#     --version 0.1.0 --repo TommyZ-7/vrc-stream-recorder --tag v0.1.0 \
#     --assets-dir dist \
#     --windows VRCStreamRecorder-0.1.0-windows-x86_64-setup.exe \
#     --appimage VRCStreamRecorder-0.1.0-linux-x86_64.AppImage \
#     --deb VRCStreamRecorder-0.1.0-linux-x86_64.deb \
#     --tar VRCStreamRecorder-0.1.0-linux-x86_64.tar.gz \
#     --arch vrc-stream-recorder-0.1.0-1-x86_64.pkg.tar.zst \
#     --notes-ja "..." --notes-en "..." \
#     --out dist/latest.json
#
#   scripts/make-latest-json.sh --check dist/latest.json --assets-dir dist
#
# `python3` is required. The generated JSON uses UTF-8 and a trailing newline;
# `latest.json.sig` must cover those exact bytes.

set -euo pipefail

exec python3 - "$@" <<'PY'
import argparse
import hashlib
import json
import os
import re
import sys
from pathlib import Path
from urllib.parse import urlparse

ASSET_KEYS = (
    "windows-x86_64",
    "linux-x86_64-appimage",
    "linux-x86_64-deb",
    "linux-x86_64-tar",
    "linux-x86_64-arch",
)
VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")


def fail(message: str) -> None:
    print(f"make-latest-json: error: {message}", file=sys.stderr)
    raise SystemExit(1)


def read_json(path: Path) -> dict:
    try:
        with path.open("r", encoding="utf-8") as handle:
            data = json.load(handle)
    except FileNotFoundError:
        fail(f"manifest not found: {path}")
    except json.JSONDecodeError as err:
        fail(f"invalid JSON in {path}: {err}")
    if not isinstance(data, dict):
        fail(f"{path} does not contain a JSON object")
    return data


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def resolve_asset(assets_dir: Path, value: str) -> Path:
    candidate = Path(value)
    if not candidate.is_absolute():
        candidate = assets_dir / candidate
    if not candidate.is_file():
        fail(f"asset not found: {candidate}")
    if candidate.stat().st_size == 0:
        fail(f"asset is empty: {candidate}")
    return candidate


def default_notes(version: str) -> tuple[str, str]:
    return (
        f"VRC Stream Recorder {version} を公開しました。",
        f"VRC Stream Recorder {version} is available.",
    )


def write_manifest(args: argparse.Namespace) -> None:
    if not VERSION_RE.match(args.version):
        fail(f"invalid SemVer version: {args.version!r}")
    tag = args.tag or f"v{args.version}"
    if not tag.startswith("v"):
        fail(f"release tag must start with 'v': {tag!r}")
    output = Path(args.out)
    assets_dir = Path(args.assets_dir)

    requested = {
        "windows-x86_64": args.windows,
        "linux-x86_64-appimage": args.appimage,
        "linux-x86_64-deb": args.deb,
        "linux-x86_64-tar": args.tar,
        "linux-x86_64-arch": args.arch,
    }
    missing = [key for key, value in requested.items() if not value]
    if missing:
        fail(f"missing asset arguments: {', '.join(missing)}")

    notes_ja = args.notes_ja or default_notes(args.version)[0]
    notes_en = args.notes_en or default_notes(args.version)[1]

    assets = {}
    for key in ASSET_KEYS:
        path = resolve_asset(assets_dir, requested[key])
        assets[key] = {
            "url": f"https://github.com/{args.repo}/releases/download/{tag}/{path.name}",
            "sha256": sha256_file(path),
            "size": path.stat().st_size,
        }

    manifest = {
        "version": args.version,
        "notes": {"ja": notes_ja, "en": notes_en},
        "assets": assets,
    }

    output.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(manifest, ensure_ascii=False, indent=2) + "\n"
    output.write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {output} ({len(assets)} assets, version {args.version})")


def check_manifest(args: argparse.Namespace) -> None:
    manifest_path = Path(args.check)
    assets_dir = Path(args.assets_dir)
    data = read_json(manifest_path)

    version = data.get("version")
    if not isinstance(version, str) or not VERSION_RE.match(version):
        fail(f"manifest has an invalid version: {version!r}")
    if args.version and version != args.version:
        fail(f"manifest version {version!r} does not match expected {args.version!r}")

    notes = data.get("notes", {})
    if not isinstance(notes, dict) or not all(isinstance(v, str) for v in notes.values()):
        fail("manifest notes must be an object of strings")

    assets = data.get("assets")
    if not isinstance(assets, dict):
        fail("manifest assets must be an object")
    keys = set(assets)
    expected = set(ASSET_KEYS)
    if keys != expected:
        fail(
            "manifest asset keys do not match: "
            f"missing={sorted(expected - keys)} unexpected={sorted(keys - expected)}"
        )

    for key in ASSET_KEYS:
        asset = assets[key]
        if not isinstance(asset, dict):
            fail(f"asset {key} is not an object")
        url = asset.get("url")
        sha256 = asset.get("sha256")
        size = asset.get("size")
        if not isinstance(url, str) or not url.startswith("https://"):
            fail(f"asset {key} has an invalid url: {url!r}")
        if not isinstance(sha256, str) or not SHA256_RE.match(sha256.lower()):
            fail(f"asset {key} has an invalid sha256: {sha256!r}")
        if not isinstance(size, int) or size <= 0:
            fail(f"asset {key} has an invalid size: {size!r}")

        name = os.path.basename(urlparse(url).path)
        if not name:
            fail(f"asset {key} url has no file name: {url!r}")
        path = assets_dir / name
        if not path.is_file():
            fail(f"asset {key} file not found: {path}")
        actual_size = path.stat().st_size
        if actual_size != size:
            fail(f"asset {key} size mismatch: manifest={size} file={actual_size} ({path})")
        actual_sha = sha256_file(path)
        if actual_sha.lower() != sha256.lower():
            fail(f"asset {key} sha256 mismatch: manifest={sha256} file={actual_sha} ({path})")

    print(f"manifest ok: {manifest_path} ({len(assets)} assets, version {version})")


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Generate or verify the latest.json update manifest."
    )
    parser.add_argument("--version", help="SemVer version without the leading v")
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", "TommyZ-7/vrc-stream-recorder"))
    parser.add_argument("--tag", help="release tag (default: v<version>)")
    parser.add_argument("--assets-dir", default="dist", help="directory containing release assets")
    parser.add_argument("--windows")
    parser.add_argument("--appimage")
    parser.add_argument("--deb")
    parser.add_argument("--tar")
    parser.add_argument("--arch")
    parser.add_argument("--notes-ja")
    parser.add_argument("--notes-en")
    parser.add_argument("--out", help="output latest.json")
    parser.add_argument("--check", metavar="LATEST_JSON", help="verify an existing manifest")
    args = parser.parse_args()

    if args.check:
        if args.out:
            parser.error("--check cannot be combined with --out")
        check_manifest(args)
    else:
        if not args.out:
            parser.error("--out is required when generating a manifest")
        if not args.version:
            parser.error("--version is required when generating a manifest")
        write_manifest(args)


if __name__ == "__main__":
    main()
PY

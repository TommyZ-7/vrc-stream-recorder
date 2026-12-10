#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Guard `check-linux-packages.sh --all` against treating source archives as the
# portable application tarball. The test uses empty placeholder files because
# --list only exercises artifact classification, not package extraction.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/vrc-check-linux-all.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

app_tar="$tmp/VRCStreamRecorder-9.9.9-linux-x86_64.tar.gz"
app_source="$tmp/VRCStreamRecorder-9.9.9-source.tar.gz"
third_party="$tmp/third-party-source.tar.gz"
unrelated="$tmp/notes.tar.gz"
prefix="$tmp/gstreamer-1.28.8-linux-x86_64.tar.xz"

: >"$app_tar"
: >"$app_source"
: >"$third_party"
: >"$unrelated"
: >"$prefix"

output="$("$root/scripts/check-linux-packages.sh" --all "$tmp" --list 2>&1)"

expect_line() {
    local line=$1
    if ! grep -Fqx -- "$line" <<<"$output"; then
        echo "error: expected output line not found: $line" >&2
        echo "$output" >&2
        exit 1
    fi
}

expect_line "tar $app_tar"

if grep -Fq -- "tar $app_source" <<<"$output"; then
    echo "error: application source archive was classified as an app tarball" >&2
    exit 1
fi
if grep -Fq -- "tar $third_party" <<<"$output"; then
    echo "error: third-party source archive was classified as an app tarball" >&2
    exit 1
fi
if grep -Fq -- "tar $unrelated" <<<"$output"; then
    echo "error: unrelated tarball was classified as an app tarball" >&2
    exit 1
fi
if grep -Fq -- "$prefix" <<<"$output"; then
    echo "error: GStreamer prefix archive was classified as an app artifact" >&2
    exit 1
fi

grep -Fq -- "skipping source archive: $app_source" <<<"$output"
grep -Fq -- "skipping source archive: $third_party" <<<"$output"

echo "check-linux-packages --all classification passed"

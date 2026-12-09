#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Compatibility alias for the portable tar.gz builder. The canonical script is
# build-tarball.sh (the name used by the distribution plan and CI).

set -euo pipefail

exec "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/build-tarball.sh" "$@"

#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Shared helpers for the Linux package scripts. This file is sourced, not
# executed directly.

set -euo pipefail

package_repo_root() {
    local here
    here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
    (cd "$here/../.." && pwd)
}

# Workspace version from [workspace.package] in Cargo.toml.
workspace_version() {
    local root=$1
    local version
    version="$(awk '
        /^\[workspace\.package\]/ { in_section = 1; next }
        /^\[/ { in_section = 0 }
        in_section && $1 == "version" {
            gsub(/"/, "", $3)
            print $3
            exit
        }
    ' "$root/Cargo.toml")"
    if [[ -z "$version" ]]; then
        echo "failed to read [workspace.package] version from $root/Cargo.toml" >&2
        return 1
    fi
    printf '%s\n' "$version"
}

# Install the application and third-party license texts into a doc directory.
copy_linux_licenses() {
    local root=$1
    local dest=$2
    install -d "$dest"
    install -m 0644 "$root/LICENSE" "$dest/LICENSE"
    install -m 0644 "$root/packaging/linux/THIRD_PARTY_LICENSES.txt" "$dest/THIRD_PARTY_LICENSES.txt"
    install -m 0644 "$root/packaging/linux/BUNDLED_LIBRARIES.txt" "$dest/BUNDLED_LIBRARIES.txt"
    install -m 0644 "$root/packaging/licenses/LGPL-2.1.txt" "$dest/LICENSE-GStreamer-LGPL-2.1.txt"
    install -m 0644 "$root/packaging/licenses/LGPL-2.1-glib.txt" "$dest/LICENSE-glib-LGPL-2.1.txt"
    install -m 0644 "$root/packaging/licenses/LGPL-2.1-libpulse.txt" "$dest/LICENSE-libpulse-LGPL-2.1.txt"
    install -m 0644 "$root/packaging/licenses/GPL-2.0.txt" "$dest/LICENSE-x264-GPL-2.0.txt"
    install -m 0644 "$root/packaging/licenses/GPL-2.0-libx264.txt" "$dest/LICENSE-libx264-GPL-2.0.txt"
    install -m 0644 "$root/packaging/licenses/MIT-PipeWire.txt" "$dest/LICENSE-PipeWire-MIT.txt"
    install -m 0644 "$root/packaging/licenses/FDK-AAC.txt" "$dest/LICENSE-FDK-AAC.txt"
    install -m 0644 "$root/packaging/licenses/Apache-2.0.txt" "$dest/LICENSE-Apache-2.0.txt"
    install -m 0644 "$root/packaging/licenses/OFL-1.1-NotoSansJP.txt" "$dest/LICENSE-NotoSansJP-OFL-1.1.txt"
    install -m 0644 "$root/crates/ui/assets/fonts/OFL.txt" "$dest/OFL.txt"
}

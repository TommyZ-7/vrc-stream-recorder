#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Wrapper installed by the deb and Arch packages. It runs the application with
# the private GStreamer 1.28.8 runtime under /opt/vrc-stream-recorder and does
# not load system GStreamer plugins.
set -eu

PREFIX="${VRC_STREAM_RECORDER_PREFIX:-/opt/vrc-stream-recorder}"
BIN="$PREFIX/vrc-stream-recorder"
LIBDIR="$PREFIX/lib"
PLUGINS="$LIBDIR/gstreamer-1.0"
SCANNER="$PREFIX/libexec/gstreamer-1.0/gst-plugin-scanner"
SPA="$PREFIX/spa-0.2"

if [ ! -x "$BIN" ]; then
    echo "error: private application binary not found: $BIN" >&2
    exit 1
fi
if [ ! -d "$PLUGINS" ]; then
    echo "error: private GStreamer plugin directory not found: $PLUGINS" >&2
    exit 1
fi

export LD_LIBRARY_PATH="$LIBDIR${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export GST_PLUGIN_SYSTEM_PATH="$PLUGINS"
export GST_PLUGIN_SYSTEM_PATH_1_0="$PLUGINS"
export GST_PLUGIN_PATH="$PLUGINS"
export GST_PLUGIN_PATH_1_0="$PLUGINS"
if [ -x "$SCANNER" ]; then
    export GST_PLUGIN_SCANNER="$SCANNER"
fi
if [ -d "$SPA" ]; then
    export SPA_PLUGIN_DIR="$SPA"
fi

if [ -n "${XDG_CACHE_HOME:-}" ]; then
    CACHE_ROOT="$XDG_CACHE_HOME"
elif [ -n "${HOME:-}" ]; then
    CACHE_ROOT="$HOME/.cache"
else
    CACHE_ROOT="${TMPDIR:-/tmp}/vrc-stream-recorder-$(id -u)"
fi
REGISTRY_DIR="$CACHE_ROOT/vrc-stream-recorder"
mkdir -p "$REGISTRY_DIR" 2>/dev/null || {
    REGISTRY_DIR="${TMPDIR:-/tmp}/vrc-stream-recorder-$(id -u)"
    mkdir -p "$REGISTRY_DIR"
}
export GST_REGISTRY="$REGISTRY_DIR/gst-registry.bin"
export GST_REGISTRY_1_0="$GST_REGISTRY"

exec "$BIN" "$@"

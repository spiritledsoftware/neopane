#!/bin/sh
# Runs the golden tests: the renderer's output through Ghostty's emulator.
# Links the official libghostty-vt release pinned by ghostty-vt (prebuilt on
# macOS; built from source with Zig 0.17 on Linux). Extra arguments go to
# `cargo test`.
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
# ghostty-vt-sys downloads (and Zig when GHOSTTY_SOURCE_DIR is set) can get 400s through a proxy
unset http_proxy https_proxy HTTP_PROXY HTTPS_PROXY ALL_PROXY all_proxy
exec cargo test --features golden "$@"

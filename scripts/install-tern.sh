#!/bin/sh
# Installs tern, pinned and checksummed, into DIR (/tmp/tern by default),
# for CI: the built-in tern pane provider's live tests (tests/tern.rs)
# need a headless `tern daemon` and panic without it under CI.
#
# Fetches the pinned release archive directly from build.stencil.so,
# checks its SHA-256 against the release manifest sums below, unpacks
# Tern.app (macOS, keeping its code signature intact and linking
# $DIR/tern -> Tern.app/Contents/MacOS/tern) or tern/tern (Linux), and
# checks `$DIR/tern --version`.
#
#   scripts/install-tern.sh [DIR]
set -eu
VERSION=1.0.0
BUILD_ID=20261220-103148-02e75c1
case "$(uname -s)-$(uname -m)" in
Darwin-arm64)
  TARGET=macos-arm64
  EXT=zip
  SUM=9da61cfa21a2b9fc63f3c1d076470d155fbd7b1a702a7933023e516748ea9657
  ;;
Darwin-x86_64)
  TARGET=macos-x86_64
  EXT=zip
  SUM=057c1f6afb8d0d8210f86602aa184473ba51f6d823d1ef2ea7435881ceaa4ed2
  ;;
Linux-x86_64)
  TARGET=linux-x86_64
  EXT=tar.gz
  SUM=d939da715c2c45a9597a7b454c96576b98961cf389f4c9cb4d1540fcbaab9443
  ;;
Linux-aarch64)
  TARGET=linux-arm64
  EXT=tar.gz
  SUM=81bf51633034f19284b3eae9c17267587cb3b298f4f24699adccd76532c1824d
  ;;
*)
  echo "no pinned tern for $(uname -sm)" >&2
  exit 1
  ;;
esac

DIR=${1:-/tmp/tern}
mkdir -p "$DIR"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

archive="$tmp/tern.$EXT"
curl -fsSL --retry 3 --connect-timeout 15 \
  -o "$archive" \
  "https://dl.stencil.so/builds/tern/$BUILD_ID/Tern-$VERSION-$TARGET.$EXT"

if command -v sha256sum >/dev/null; then
  echo "$SUM  $archive" | sha256sum -c -
else
  echo "$SUM  $archive" | shasum -a 256 -c -
fi

if [ "$EXT" = "zip" ]; then
  rm -rf "$DIR/Tern.app" "$DIR/tern"
  if command -v ditto >/dev/null; then
    ditto -xk "$archive" "$DIR"
  else
    unzip -q "$archive" -d "$DIR"
  fi
  ln -s "Tern.app/Contents/MacOS/tern" "$DIR/tern"
else
  rm -rf "$DIR/tern"
  mkdir -p "$tmp/unpacked"
  tar -xzf "$archive" -C "$tmp/unpacked"
  mv "$tmp/unpacked/tern/tern" "$DIR/tern"
  chmod 755 "$DIR/tern"
fi

"$DIR/tern" --version

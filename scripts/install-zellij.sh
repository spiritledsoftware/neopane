#!/bin/sh
# Installs zellij's release binary, pinned and checksummed, into DIR
# ($HOME/zellij by default), for CI: the built-in zellij pane provider's
# live tests (tests/zellij.rs) need 0.46.0, and panic without it under CI.
#
#   scripts/install-zellij.sh [DIR]
set -eu
VERSION=v0.46.1
case "$(uname -s)-$(uname -m)" in
Darwin-arm64)
  ASSET=zellij-aarch64-apple-darwin.tar.gz
  SUM=97ace8e179b98576debd963870424cf208e1ef4fc9bd6180e3c73ff1d798087d
  ;;
Darwin-x86_64)
  ASSET=zellij-x86_64-apple-darwin.tar.gz
  SUM=39230d4f8306643c6051e76884bb5b1f038e0d41291862da62c9b1830c9a1504
  ;;
Linux-x86_64)
  ASSET=zellij-x86_64-unknown-linux-musl.tar.gz
  SUM=1633211357c236053b51d1ae6415c23f7ff71aaae8e087315e499ceca1b17fa4
  ;;
Linux-aarch64)
  ASSET=zellij-aarch64-unknown-linux-musl.tar.gz
  SUM=5371af1eae34a22da0fdc0a2d4c4bff648e3e75345adb341f14d93d678487c5c
  ;;
*)
  echo "no pinned zellij for $(uname -sm)" >&2
  exit 1
  ;;
esac
DIR=${1:-$HOME/zellij}
mkdir -p "$DIR"
curl -fsSL --retry 3 --connect-timeout 15 -o "$DIR/$ASSET" \
  "https://github.com/zellij-org/zellij/releases/download/$VERSION/$ASSET"
if command -v sha256sum >/dev/null; then
  echo "$SUM  $DIR/$ASSET" | sha256sum -c -
else
  echo "$SUM  $DIR/$ASSET" | shasum -a 256 -c -
fi
tar -xzf "$DIR/$ASSET" -C "$DIR" zellij
rm "$DIR/$ASSET"
"$DIR/zellij" --version

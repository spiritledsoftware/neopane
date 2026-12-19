#!/bin/sh
# Installs Neovim's release binary, pinned and checksummed, into DIR
# ($HOME/nvim by default), for CI: the tests need Neovim 0.12 or later,
# and panic without it under CI.
#
#   scripts/install-nvim.sh [DIR]
set -eu
VERSION=v0.13.0
case "$(uname -s)-$(uname -m)" in
Darwin-arm64)
  ASSET=nvim-macos-arm64.tar.gz
  SUM=e7370c530d093f0e3091fb49a0251f541bfa2dcadc09f39acc78521e0f011c47
  ;;
Darwin-x86_64)
  ASSET=nvim-macos-x86_64.tar.gz
  SUM=3762e9267659514fd361f3bed754be47ac28b416c4fa83098c88ff2a286eee79
  ;;
Linux-x86_64)
  ASSET=nvim-linux-x86_64.tar.gz
  SUM=c5729f72f4e1928b5a986237f6b9e0751471724734389c3d6110dab857a805a0
  ;;
Linux-aarch64)
  ASSET=nvim-linux-arm64.tar.gz
  SUM=2b7008f7f7dbf794b5d9e9a21422d629b4e46df98954b67eca1e0700c21f98b8
  ;;
*)
  echo "no pinned nvim for $(uname -sm)" >&2
  exit 1
  ;;
esac
DIR=${1:-$HOME/nvim}
mkdir -p "$DIR"
curl -fsSL --retry 3 --connect-timeout 15 -o "$DIR/$ASSET" \
  "https://github.com/neovim/neovim/releases/download/$VERSION/$ASSET"
if command -v sha256sum >/dev/null; then
  echo "$SUM  $DIR/$ASSET" | sha256sum -c -
else
  echo "$SUM  $DIR/$ASSET" | shasum -a 256 -c -
fi
tar -xzf "$DIR/$ASSET" -C "$DIR" --strip-components=1
rm "$DIR/$ASSET"
"$DIR/bin/nvim" --version
"$DIR/bin/nvim" --headless -u NONE '+lua if vim.fn.has("nvim-0.12") == 0 then vim.cmd("cquit 1") end' +qa || {
  echo "Neovim 0.12 or newer is required" >&2
  exit 1
}

#!/bin/sh
# Installs Neovim's release binary, pinned and checksummed, into DIR
# ($HOME/nvim by default), for CI: the tests need Neovim 0.12 or later,
# and panic without it under CI.
#
#   scripts/install-nvim.sh [DIR]
set -eu
VERSION=v0.12.6
case "$(uname -s)-$(uname -m)" in
Darwin-arm64)
  ASSET=nvim-macos-arm64.tar.gz
  SUM=1dbd148222b051ba6c307c4d17a318ed083df018a4f6a5a0ce46955ffc9ab87b
  ;;
Darwin-x86_64)
  ASSET=nvim-macos-x86_64.tar.gz
  SUM=481424f1dbc85f637d57e47d27d042aa9c883e5a4fe9ee64fc4ee9573b221998
  ;;
Linux-x86_64)
  ASSET=nvim-linux-x86_64.tar.gz
  SUM=474430d53e6264f6d6dd18db42d6dc9df3a1b56ca9e88a325bbf860e1a811d87
  ;;
Linux-aarch64)
  ASSET=nvim-linux-arm64.tar.gz
  SUM=8f1f64a0bdb97247034038c3823c6cbad5bdf9ecd5751b85494b71c3ee04c815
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

#!/usr/bin/env bash
# Exercise the release installer offline, with an isolated Bash home.
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/Wax user's home" SHELL=/bin/bash WAX_USE_RELEASE=1
export WAX_INSTALL_DIR="$HOME/custom bin" ASSETS="$tmp/assets"
WAX_VERSION="v$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
export WAX_VERSION
unset SUDO_USER
mkdir -p "$HOME" "$ASSETS"
printf 'export PRESERVED=yes' > "$HOME/.bashrc"
case $(uname -m) in
  aarch64) asset=wax-linux-arm64 ;;
  x86_64) asset=wax-linux-x64 ;;
  *) exit 1 ;;
esac
curl() { cp "$ASSETS/${2##*/}" "$4"; }
export -f curl
for file in "$asset" "$asset-musl"; do
  printf '#!/bin/sh\necho %s\n' "$file" > "$ASSETS/$file"
  sha256sum "$ASSETS/$file" | awk '{print $1}' > "$ASSETS/$file.sha256"
done
bash install.sh
bash install.sh
test "$(grep -c '# wax$' "$HOME/.bashrc")" = 3
bash --noprofile -ic '
  set -e
  test "$PRESERVED" = yes
  test "$(wax --version)" = "$1-musl"
  test "$(command -v wax)" = "$WAX_INSTALL_DIR/wax"
  before=$PATH
  source ~/.bashrc
  test "$PATH" = "$before"
  [[ ":$PATH:" == *":$HOME/.local/wax/bin:"* && ":$PATH:" == *":$HOME/.local/wax/sbin:"* ]]
' bash "$asset"
printf 'corrupt' >> "$ASSETS/$asset-musl"
if bash install.sh; then exit 1; fi
test "$("$WAX_INSTALL_DIR/wax")" = "$asset-musl"
rm "$ASSETS/$asset-musl"
bash install.sh
test "$("$WAX_INSTALL_DIR/wax")" = "$asset"

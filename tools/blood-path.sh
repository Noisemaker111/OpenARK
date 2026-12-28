#!/usr/bin/env bash
# Prints a PATH on which the Blood compiler and the linker it needs are found, putting this repo's version in ~/.blood first
# when there is none. A Rust crate that carries a library written in Blood builds with it (ark-render/crates/livemods/build.rs).
set -euo pipefail
version=0.0.19
export PATH="$HOME/.blood/bin:$PATH"
if ! command -v blood >/dev/null; then
  dir=$(mktemp -d)
  trap 'rm -rf "$dir"' EXIT
  curl -fsSL --retry 6 --retry-all-errors "https://raw.githubusercontent.com/anomalyco/blood/v$version/tools/install/install.sh" -o "$dir/install.sh"
  sh "$dir/install.sh" --version "$version" >&2
fi
if ! command -v ld.lld >/dev/null; then
  # Ubuntu names it by its version alone.
  found=$(ls /usr/bin/ld.lld-* 2>/dev/null | sort -V | tail -1)
  [ -n "$found" ] || { echo "there is no ld.lld on this machine" >&2; exit 1; }
  mkdir -p "$HOME/.blood/bin"
  ln -sf "$found" "$HOME/.blood/bin/ld.lld"
fi
echo "$PATH"

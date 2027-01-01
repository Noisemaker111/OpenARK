#!/usr/bin/env bash
# `bash tools/mod-check.sh`: every mod in this repo, and everything OpenARK's own can be asked to do, done in a small real
# world and compared with how it was before (docs/mod-check.md). Fails when a mod loses, changes or copies something it does
# not say, or when an action could not be checked. Run it on the repository's mods before landing one; packing a mod and
# `openark mod check` run it too.
# `--library <file>` checks our mods as one already built; `--mod <folder>` checks the mod in that folder, whatever it is made of.
set -euo pipefail
library= mods=()
case "${1:-}" in
  --library) library=$(realpath "$2") ;;
  --mod) mods=("$(realpath "$2")") ;;
esac
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$HOME/.cargo/bin:$PATH"
mkdir -p target
(blood pkg fetch && cd openark-mod-check && blood build --release -o ../target/openark-mod-check) >target/openark-mod-check.log 2>&1 ||
  { cat target/openark-mod-check.log; exit 1; }
crates=()
[ "${1:-}" = --mod ] || {
  mods=(ark-render/tools/mod/*/)
  crates=(ark-render/crates/livemods)
  # A mod in Blood that is only code has no folder of its own among the mods.
  for code in blood-mods/*/library.blood; do crates+=("$(dirname "$code")"); done
}
for mod in "${mods[@]}"; do
  # the crate it runs in, and its library in Blood; a mod nobody can vouch for ends the check here
  for code in $(target/openark-mod-check runs "$mod" || echo held); do
    [ "$code" != held ] || exit 1
    [[ " ${crates[*]} " == *" $code "* ]] || crates+=("$code")
  done
done
for code in "${crates[@]}"; do
  [ -f "$code/actions.json" ] || { echo "The code in $code has no actions.json: write down what it can be asked to do. Nothing was packed."; exit 1; }
  crate=$(basename "$code")
  built=$library
  if [ -f "$code/package.blood" ]; then
    built=$PWD/target/mod-check-$crate.so
    (cd "$code" && blood build --emit cdylib -o "$built") >"target/mod-check-$crate.log" 2>&1 || { cat "target/mod-check-$crate.log"; exit 1; }
  elif [ -z "$built" ]; then
    cargo build --quiet --manifest-path ark-render/Cargo.toml -p "$crate"
    built=${CARGO_TARGET_DIR:-target}/debug/lib${crate//-/_}.so
  fi
  target/openark-mod-check mod "$built" . "$code/actions.json" openark-mod-check
done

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
mod_check_key() {
  {
    blood --version
    printf 'profile=release cc=%s tc=%s\n' "${BLOOD_CC:-}" "${BLOOD_TOOLCHAIN:-}"
    {
      find openark-mod-check blood-ark-core blood-ark-bpvm blood-ark-frame \
        -name .blood -prune -o -type f \( -name '*.blood' -o -name '*.c' -o -name '*.h' -o -name 'package.lock' \) \
        ! -name '*_tests.blood' -print 2>/dev/null
      for f in workspace.blood package.lock; do [ -e "$f" ] && printf '%s\n' "$f"; done
    } | LC_ALL=C sort -u | xargs sha256sum
  } | sha256sum | cut -c1-16
}
mc_key=$(mod_check_key)
mc_shared=${OPENARK_TOOLS_CACHE:-/insta_volume/box-cache/openark-tools}/openark-mod-check-$mc_key
mc_stamp=target/openark-mod-check.key
if [ -x "$mc_shared" ]; then
  mc_bin=$mc_shared
elif [ -x target/openark-mod-check ] && [ -f "$mc_stamp" ] && [ "$(<"$mc_stamp")" = "$mc_key" ]; then
  mc_bin=target/openark-mod-check
else
  if ! (cd openark-mod-check && blood build --release -o ../target/openark-mod-check.part >../target/openark-mod-check.log 2>&1); then
    (blood pkg fetch && cd openark-mod-check && blood build --release -o ../target/openark-mod-check.part) >>target/openark-mod-check.log 2>&1 ||
      { rm -f target/openark-mod-check.part; cat target/openark-mod-check.log; exit 1; }
  fi
  mv -f target/openark-mod-check.part target/openark-mod-check
  printf '%s\n' "$mc_key" >"$mc_stamp"
  shared_dir=$(dirname "$mc_shared")
  if [ -d "$shared_dir" ] && [ -w "$shared_dir" ]; then
    ln -f target/openark-mod-check "$mc_shared.$$.part" 2>/dev/null || cp -f target/openark-mod-check "$mc_shared.$$.part" 2>/dev/null || true
    [ ! -e "$mc_shared.$$.part" ] || mv -f "$mc_shared.$$.part" "$mc_shared" 2>/dev/null || rm -f "$mc_shared.$$.part"
  fi
  mc_bin=target/openark-mod-check
fi
crates=()
[ "${1:-}" = --mod ] || {
  mods=(ark-render/tools/mod/*/)
  crates=(ark-render/crates/livemods)
  # A mod in Blood that is only code has no folder of its own among the mods.
  for code in blood-mods/*/library.blood; do crates+=("$(dirname "$code")"); done
}
for mod in "${mods[@]}"; do
  # the crate it runs in, and its library in Blood; a mod nobody can vouch for ends the check here
  for code in $("$mc_bin" runs "$mod" || echo held); do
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
  "$mc_bin" mod "$built" . "$code/actions.json" openark-mod-check
done

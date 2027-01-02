#!/usr/bin/env bash
# Mod Studio's local world, from a fresh checkout: `bash tools/world.sh "dino books" [step...]`.
# Builds Mod Studio when its source changed and brings ARK's files where this machine has no ARK; the rest is
# `openark-blood-studio world` (openark-blood-studio/local_world.blood).
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH"
studio=$HOME/.cache/openark/local-world/openark-blood-studio
mkdir -p "$(dirname "$studio")"
studio_key=$({
  blood --version
  printf 'profile=dev cc=%s tc=%s\n' "${BLOOD_CC:-}" "${BLOOD_TOOLCHAIN:-}"
  {
    find openark-blood-studio blood-ark-core blood-ark-bpvm blood-ark-frame \
      -name .blood -prune -o -type f \( -name '*.blood' -o -name '*.c' -o -name '*.h' -o -name 'package.lock' \) \
      ! -name '*_tests.blood' -print 2>/dev/null
    for f in workspace.blood package.lock; do [ -e "$f" ] && printf '%s\n' "$f"; done
  } | LC_ALL=C sort -u | xargs sha256sum
} | sha256sum | cut -c1-16)
shared_dir=${OPENARK_TOOLS_CACHE:-/insta_volume/box-cache/openark-tools}
shared_studio=$shared_dir/openark-blood-studio-$studio_key
studio_stamp=$studio.key
if [ -x "$shared_studio" ]; then
  studio=$shared_studio
elif [ ! -x "$studio" ] || [ ! -f "$studio_stamp" ] || [ "$(<"$studio_stamp")" != "$studio_key" ]; then
  if ! blood build openark-blood-studio --dev -o "$studio.part"; then
    blood pkg fetch
    blood build openark-blood-studio --dev -o "$studio.part"
  fi
  mv -f "$studio.part" "$studio"
  printf '%s\n' "$studio_key" >"$studio_stamp"
  if [ -d "$shared_dir" ] && [ -w "$shared_dir" ]; then
    ln -f "$studio" "$shared_studio.$$.part" 2>/dev/null || cp -f "$studio" "$shared_studio.$$.part" 2>/dev/null || true
    [ ! -e "$shared_studio.$$.part" ] || mv -f "$shared_studio.$$.part" "$shared_studio" 2>/dev/null || rm -f "$shared_studio.$$.part"
  fi
fi
case "${1:-}" in
  do | stop | "") exec "$studio" world "$@" ;;
esac
if [ -n "${ARK_DIR:-}" ] || [ "$(uname -s)" != Linux ]; then exec "$studio" world "$@"; fi
exec bash tools/world-files.sh "$studio" world "$@"

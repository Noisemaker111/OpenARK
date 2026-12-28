#!/usr/bin/env bash
# Mod Studio's local world, from a fresh checkout: `bash tools/world.sh "dino books" [step...]`.
# Builds Mod Studio when its source changed and brings ARK's files where this machine has no ARK; the rest is
# `openark-blood-studio world` (openark-blood-studio/local_world.blood).
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.blood/bin:$PATH"
studio=$HOME/.cache/openark/local-world/openark-blood-studio
mkdir -p "$(dirname "$studio")"
if [ ! -x "$studio" ] || [ -n "$(find openark-blood-studio blood-ark-core \( -name '*.blood' -o -name '*.c' -o -name '*.h' \) -newer "$studio" -not -path '*/.blood/*' -print -quit)" ]; then
  # Packages others share this machine's store with come and go.
  blood pkg fetch
  blood build openark-blood-studio --dev -o "$studio"
fi
case "${1:-}" in
  do | stop | "") exec "$studio" world "$@" ;;
esac
if [ -n "${ARK_DIR:-}" ] || [ "$(uname -s)" != Linux ]; then exec "$studio" world "$@"; fi
exec bash tools/world-files.sh "$studio" world "$@"

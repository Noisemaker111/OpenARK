#!/usr/bin/env bash
# Reads what every sound of ARK says into ~/.cache/openark/sounds, once: the cues and the attenuations, classes and mixes they
# name (all.jsonl), and each wave's own settings (waves.jsonl). From ARK's free server, a slice at a time, so that the four
# gigabytes of sound never lie on disk together. A run that is cut off goes on where it was. Nothing of ARK starts.
set -euo pipefail
cd "$(dirname "$0")/.."
to=${HOME:?}/.cache/openark/sounds
[ ! -s "$to/all.jsonl" ] || [ ! -s "$to/waves.jsonl" ] || exit 0
mkdir -p "$to/parts"
[ -w /opt/depotdownloader ] || { sudo mkdir -p /opt/depotdownloader && sudo chown "$USER" /opt/depotdownloader; }
files() { sed -e 's#^/Game/#ShooterGame/Content/#' -e 's#^/Engine/#Engine/Content/#' -e 's#$#.uasset#' | sort -u; }
read_part() { # <name>, its files listed in parts/<name>
  local at=$to/parts/${1:?}
  [ ! -e "$at.jsonl" ] || return 0
  rm -rf "${at:?}.files" "${at:?}.files.part"
  ARK_SERVER_DIR=$at.files ARK_FILES=$at ARK_MODS=" " bash tools/runner-content.sh
  find "$at.files" -name '*.uasset' -print0 | xargs -0 -n 300 openark asset dump --json >"$at.tmp"
  rm -rf "${at:?}.files"
  mv "$at.tmp" "$at.jsonl"
}
listed() { grep -P '^sound\t/' ark-client-list/stock.tsv | cut -f2 | grep -F "($1" | sed 's/ (.*//' | files; }
listed SoundCue >"$to/parts/cues"
read_part cues
named() { grep -hoE "Sound(Attenuation|Class|Mix)'[^'.]*" "$@" | sed "s/.*'//" | files; }
named "$to/parts/cues.jsonl" >"$to/parts/named"
read_part named
# A class names its children and mixes.
named "$to/parts/named.jsonl" | comm -23 - "$to/parts/named" >"$to/parts/named-by-those"
[ ! -s "$to/parts/named-by-those" ] || read_part named-by-those
[ -e "$to/parts/wave.00" ] || { listed SoundWave >"$to/parts/waves" && split -d -n l/24 "$to/parts/waves" "$to/parts/wave."; }
for part in "$to"/parts/wave.??; do read_part "$(basename "$part")"; done
cat "$to"/parts/wave.??.jsonl >"$to/waves.jsonl"
cat "$to"/parts/cues.jsonl "$to"/parts/named*.jsonl >"$to/all.jsonl"

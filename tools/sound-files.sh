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
# A class names its children and mixes, and those name more: until no file names one that was not read.
level=$(ls "$to"/parts/named-?.jsonl 2>/dev/null | wc -l)
while named "$to"/parts/cues.jsonl $(ls "$to"/parts/named-?.jsonl 2>/dev/null) | comm -23 - <(cat /dev/null $(ls "$to"/parts/named-? 2>/dev/null) | sort -u) >"$to/parts/more" && [ -s "$to/parts/more" ]; do
  mv "$to/parts/more" "$to/parts/named-$level"
  read_part "named-$level"
  level=$((level + 1))
done
[ -e "$to/parts/wave.00" ] || { listed SoundWave >"$to/parts/waves" && split -d -n l/24 "$to/parts/waves" "$to/parts/wave."; }
for part in "$to"/parts/wave.??; do read_part "$(basename "$part")"; done
cat "$to"/parts/wave.??.jsonl >"$to/waves.jsonl"
cat "$to"/parts/cues.jsonl "$to"/parts/named-?.jsonl >"$to/all.jsonl"

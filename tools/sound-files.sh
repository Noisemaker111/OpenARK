#!/usr/bin/env bash
# Reads what every sound of ARK says into ~/.cache/openark/sounds, once: the cues and the attenuations, classes and mixes they
# name (all.jsonl), and each wave's own settings (waves.jsonl). From ARK's free server, a slice at a time, so that the four
# gigabytes of sound never lie on disk together. A run that is cut off goes on where it was. Nothing of ARK starts.
set -euo pipefail
cd "$(dirname "$0")/.."
to=${HOME:?}/.cache/openark/sounds
[ ! -s "$to/all.jsonl" ] || [ ! -s "$to/waves.jsonl" ] || exit 0
. tools/content-slices.sh
listed sound SoundCue >"$to/parts/cues"
read_part cues
[ -e "$to/parts/wave.00" ] || { listed sound SoundWave >"$to/parts/waves" && split -d -n l/24 "$to/parts/waves" "$to/parts/wave."; }
for part in "$to"/parts/wave.??; do read_part "$(basename "$part")"; done
cat "$to"/parts/wave.??.jsonl >"$to/waves.jsonl"
named() { grep -hoE "Sound(Attenuation|Class|Mix)'[^'.]*" "$@" | sed "s/.*'//" | files; }
# Sounds name classes and attenuations, a class its children and mixes, and those name more: until no file names one that was not read.
level=$(ls "$to"/parts/named-?.jsonl 2>/dev/null | wc -l)
while named "$to"/parts/cues.jsonl "$to/waves.jsonl" $(ls "$to"/parts/named-?.jsonl 2>/dev/null) | comm -23 - <(cat /dev/null $(ls "$to"/parts/named-? 2>/dev/null) | sort -u) >"$to/parts/more" && [ -s "$to/parts/more" ]; do
  mv "$to/parts/more" "$to/parts/named-$level"
  read_part "named-$level"
  level=$((level + 1))
done
cat "$to"/parts/cues.jsonl "$to"/parts/named-?.jsonl >"$to/all.jsonl"

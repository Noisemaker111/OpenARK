#!/usr/bin/env bash
# Reads what every sequence, montage and blend space of ARK says into ~/.cache/openark/animations/all.jsonl, once: its length,
# its moments (what happens when), its sections and segments; not how the bones move. See content-slices.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
to=${HOME:?}/.cache/openark/animations
[ ! -s "$to/all.jsonl" ] || exit 0
keep() { jq -c '{path, exports: [.exports[] | {name, class, outer, props: [.props[] | select(.name | IN("TrackToSkeletonMapTable", "CompressedTrackOffsets", "RawCurveData", "AnimationTrackNames") | not) | {name, index, value}]}]}'; }
only=keep
. tools/content-slices.sh
[ -e "$to/parts/slice.00" ] || { for kind in AnimSequence AnimMontage AnimComposite BlendSpace BlendSpace1D AimOffsetBlendSpace AimOffsetBlendSpace1D; do listed "moving picture" "$kind"; done | sort -u >"$to/parts/names" && split -d -n l/24 "$to/parts/names" "$to/parts/slice."; }
for part in "$to"/parts/slice.??; do read_part "$(basename "$part")"; done
cat "$to"/parts/slice.??.jsonl >"$to/all.jsonl"

#!/usr/bin/env bash
# Stores a saddled, loaded dino in a book and places it again in Mod Studio's local world, as a survivor would, and fails
# when anything is lost: `bash blood-mods/dino-books/world_test.sh`.
set -euo pipefail
cd "$(dirname "$0")/../.."
items='server:each|items creature:{Raptor}|@class|@worn|ItemQuantity'
values='server:get|creature:{Raptor}|@class|TargetingTeam|TamerString|TribeName|bIsFemale|ColorSetIndices|MyCharacterStatusComponent.BaseCharacterLevel|MyCharacterStatusComponent.ExtraCharacterLevel|MyCharacterStatusComponent.NumberOfLevelUpPointsApplied|MyCharacterStatusComponent.NumberOfLevelUpPointsAppliedTamed|MyCharacterStatusComponent.MaxStatusValues'
out=$(bash tools/world.sh "dino books" \
  give:DinoBook_Metal "cheat:SummonTamed Raptor_Character_BP" give:RaptorSaddle give:PrimalItemResource_Wood=20 \
  "put:RaptorSaddle={Raptor}=on" "put:Wood={Raptor}" \
  "$items" 'want:RaptorSaddle_C" | true' want:Wood_C \
  "$values" \
  "say:spellbook take {Raptor}" "hear:spellbook res ok|" \
  "cheat:ask get|creature:{Raptor}|@class" "want:is not in the world" \
  'server:each|bags|@items|@lasts' 'want:"PrimalItemResource_Wood_C","ItemQuantity":20' lacks:Saddle \
  wait:300 get:structures want:DeathItemCache \
  "say:spellbook cast {Raptor}|{at 400,0}|0,0,1|0" "hear:spellbook res ok|" \
  "$items" 'want:RaptorSaddle_C" | true' lacks:Wood_C \
  "$values" 2>&1) || { printf '%s\n' "$out"; exit 1; }
printf '%s\n' "$out"
# What it is and what it can do is the same after as before.
dino=$(printf '%s\n' "$out" | grep '^"Raptor_Character_BP_C" |')
if [ "$(wc -l <<<"$dino")" != 2 ] || [ "$(sort -u <<<"$dino" | wc -l)" != 1 ]; then
  printf 'FAIL the dino came back different:\n%s\n' "$dino" >&2
  exit 1
fi
echo "OK the dino, its saddle and its bag are all there"

#!/usr/bin/env bash
# Takes a book in hand, takes in a saddled, loaded dino with a left click, reads its pages, turns them, and sets it down
# with a right click in Mod Studio's local world, as a survivor would, and fails when anything is lost: `bash blood-mods/dino-books/world_test.sh`.
set -euo pipefail
cd "$(dirname "$0")/../.."
items='server:each|items creature:{Raptor}|@class|@worn|ItemQuantity'
values='server:get|creature:{Raptor}|@class|TargetingTeam|TamerString|TribeName|bIsFemale|ColorSetIndices|MyCharacterStatusComponent.BaseCharacterLevel|MyCharacterStatusComponent.ExtraCharacterLevel|MyCharacterStatusComponent.NumberOfLevelUpPointsApplied|MyCharacterStatusComponent.NumberOfLevelUpPointsAppliedTamed|MyCharacterStatusComponent.MaxStatusValues'
out=$(bash tools/world.sh "dino books" \
  give:DinoBook_Metal "cheat:SummonTamed Raptor_Character_BP" give:RaptorSaddle give:PrimalItemResource_Wood=20 \
  "put:RaptorSaddle={Raptor}=on" "put:Wood={Raptor}" \
  "$items" 'want:RaptorSaddle_C" | true' want:Wood_C \
  "$values" \
  use:DinoBook_Metal wait:700 get:player.holding want:DinoBook_Metal get:mod.book "want:open 1" \
  look:Raptor click:left "hear:spellbook res ok|" \
  "cheat:ask get|creature:{Raptor}|@class" "want:is not in the world" \
  'server:each|bags|@items|@lasts' 'want:"PrimalItemResource_Wood_C","ItemQuantity":20' lacks:Saddle \
  wait:300 get:structures want:DeathItemCache \
  get:creatures lacks:Raptor_Character wait:300 get:mod.shows want:RAPTOR want:Health press:R \
  look:0,-20 click:right "hear:spellbook res ok|" \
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

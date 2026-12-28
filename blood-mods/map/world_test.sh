#!/usr/bin/env bash
# Plays the map in Mod Studio's local world, beside Dino Books: M raises it with the survivor where the server has them, it
# follows them as they walk, a book in hand stays readable under it, and M puts it away. `bash blood-mods/map/world_test.sh`.
set -euo pipefail
cd "$(dirname "$0")/../.."
bash tools/world.sh "dino books+map" \
  give:DinoBook_Metal use:DinoBook_Metal wait:1500 get:mod.shows lacks:ISLAND want:page \
  press:M wait:1200 get:mod.shows "want:THE ISLAND" want:pagesTopSnow_Drawn_MAP_BC "want:79.4 lat, 35.8 lon" "want:Nobody else is here" "want:Left Click a tame" \
  get:mod.sound want:Map_Equip_Cue "$@" \
  press:R press:M wait:1200 get:mod.shows "lacks:THE ISLAND" want:page get:mod.sound want:Map_Unequip_Cue \
  look:90,0 move:4000,0 wait:300 press:M wait:1200 get:mod.shows "want:THE ISLAND" "lacks:79.4 lat, 35.8 lon"

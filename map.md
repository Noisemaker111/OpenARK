# In-game map

The M map and minimap drawn by the client payload (`ark-render/crates/ark-render/src/map/`), with its server half in `ark-render/crates/livemods/src/map_social*`.

## The design

Jon, Dec 28, on the first pictures: "same with map, those tabs uptop i hate them, the map doesnt look native or old
either or the feel of it ... both things are bring ahdn up aniamtion things instead of full page ui, and i need to see
different resources better and ancient notes dimmer for waht you got and all things show a certain greyness when they
are under the ground/cave, also dont hsow them the scale for temp of the placements".

- **In the hand.** Opening the map raises an old paper map in the survivor's hands, animated, as the Dino Book is. It is
  never a full page of menus. Everything is drawn on the paper, and it stays quick to read, zoom and move.
- **Old and from ARK.** Aged paper and ink, from ARK's own map and note art. No row of buttons along the top, no blue
  glass panels. The few controls left belong to the paper.
- **Resources** are told apart at a glance: each has its own mark and colour, never colour alone.
- **Explorer notes** you already have are dimmed.
- **Under ground:** anything in a cave or below the surface is greyed, the same way for every kind of thing.
- **Heatmap:** the colours stay; its number scale is not shown.

## How the paper is made

- **Drawing and game are apart.** `ark-render/crates/ark-ui/src/paper_map/` only draws: the torn sheet, slips, the wax seal, ink lettering, and in `marks.rs` one mark and colour per resource. It knows neither the game nor the map's state. `map/ui/page.rs` lays the open map out with it.
- **The paper is ARK's:** the blank sheet and the seal of Rockwell's explorer notes (`T_RockwellNote_D`), read from the player's own game. ARK's drawn map is multiplied onto it, so it reads as ink. The photographed `terrain` picture is a choice in Settings.
- **The page never moves:** the key (resources, wild dinos) on the left, the map, then notes on the right: how to use it, or the pen, the chosen waypoint, or settings. A screen too narrow for the columns gets words under the map and slips over it.
- **Where the old top buttons went:** Close is Fold (or M), Walk is Tab, Dinos is the key, the skull is the wax seal; ESP, Terrain and Unlock are in Settings (3D Friend Tags, Map Picture, Unlock Minimap).
- **Marks never overlap** (`marks::settle`): the rarest kind keeps its true place, another steps just clear of it, and what has no room shows when zoomed in.
- **Under ground** is decided once for everything by `helpers/ark-contracts/src/map_ground.rs`: inside one of ARK's indoor zones (`BiomeZoneVolume` with `bIsOutside` off), or more than 8 m below the lowest of the four nearest ground points. The server traces the ground on a 256 by 256 grid when it scans the map, and sends it in `atlas.json` (version 3). Until a server has done that, nothing is greyed.
- **Notes you have** come from the game: `UPrimalGameData::LocalIsPerMapExplorerNoteUnlocked`, for the note numbers the server lists.

## How it is held

- **In first person** the survivor's own arms raise the sheet and lower it again. In third person, riding, or with a Dino Book in hand there are no arms to use, so the sheet comes up alone. Only the player sees it: other players see no map in their hands.
- **The motion** (`ark-render/crates/dino-motion/src/held_map.rs`, no game in it): the sheet is a real rectangle in front of the eye, raised by a damped spring, and it bows with its speed. The arms are solved onto its two edges each frame, thumbs in front. Every bone that is not an arm is shrunk away, so the weapon in hand is not seen. `dino_motion/hook.rs` writes the pose where the book's is written; the book wins.
- **The drawing** (`ark-ui/src/paper_map/held.rs`): the page is drawn flat, then laid onto the held sheet. A HUD draws over the world, so the paper is left out over each thumb. Clicks go back through the same mapping, so they work from the first frame of the raise.
- **The cost** is the cuts that make the sheet bend: only long sides and the outline of a thumb are cut, and what is off screen is dropped. A test holds the number of pieces.
- **Sounds** are ARK's own for its map: `Map_Equip_Cue` and `Map_Unequip_Cue`.

## In Blood

The map moves to one Blood package, `blood-mods/map`, run by our server and our client (`docs/blood-mods.md`) and tried with
`bash tools/world.sh "dino books+map"`. New map features go there. Both halves speak today's lines, so either works with
the other's. Players on stock ARK still have the map above until the package does all it does; only its own faults are fixed there.

| In `blood-mods/map` | |
|---|---|
| Works | M raises and folds it, the torn paper, ARK's drawn map, the survivor, everyone the server lets them see with today's rules and colours, the compass |
| Not yet | Zoom and moving the map, clicks, a short hold for a small map, the bend of the paper, hands and sounds, beds, tames, waypoints, drawing, pings, death bags, resources, notes, obelisks and caves, dino counts, settings, the minimap, any map but The Island, the friends' colour |

`bash blood-mods/map/world_test.sh` plays it beside Dino Books. ARK's drawn map is not among the files a box can read yet
(`tools/world-files.sh`), so a picture taken there shows the bare paper and says which file is missing.

## Dino heatmap

It shows the wild dinos alive on the server, counted by the server, never guessed spawn zones.

- While counts are on screen the client sends `arkmods mapheat <species|*>` every 10 s.
- The server walks its actors a slice per tick (wild only: no tame, dead or tribe-owned creature), caches the result for 10 s and answers in chunks: species totals (with each class path, for ARK's species icon) plus counts per 100 m cell (`helpers/ark-contracts/src/map_heat.rs`).
- The colour of a spot is the number of the selected dinos within about 250 m of it. Hovering gives the number; the key says only few to many.
- A server without this answer gets "This server sends no dino counts"; nothing else is drawn in its place.

## Checking it

The payload builds only on Windows. `cargo test -p ark-render map::` there runs the map tests, and `render_map_screens` writes the screens as PNGs to `OPENARK_MAP_PREVIEW_OUT` (ARK's UI textures from `OPENARK_UI_TEXTURES`, the map picture from `OPENARK_PREVIEW_MAP`, the server's list from `OPENARK_PREVIEW_ATLAS`). The counts, pins and known notes in those screens are test data. With `ARK_DIR` set the same screens show the hands: ARK's own arm mesh and skin, posed by the code that ships.

## The map picture

`ark-render/tools/gen-map-art-terrain.ts --map <name>` bakes a map from its own level files, framed by its world settings: landscape heights and ground layers, sea and water volumes, biome volumes and every placed tree and boulder.

- Ground colours come from the landscape's own cooked material graph (`ark-render/tools/landscape-layer-colours.ts`): each layer's textures and tints, and the mask that places rock and erosion on the distant mountains. There is no layer-to-texture table to keep.
- `extract` reads the client's `Content/` and `SeekFreeContent/` (only the landscape level must be the client's: the dedicated server's has no pixels) into one grid file; `shade` paints `<Map>_relief.png` (2048) and `<Map>_relief_detail.png` (4096) from the grid alone, so the look can be retuned without the game.
- With the `terrain` picture chosen, the client shows the overview, switches the full map to the sharp one from 2x zoom (`map/tiles.rs`), and falls back to the older `terrain` picture when `relief` is not served.
- The baked pictures are in `ark-render/maps-art/` as JPEG. A release puts them in the server's `maps-art/` folder with everything else; add a map's two files there and it ships.
- Only The Island is baked. The level reading also covers Ragnarok, Aberration_P, Extinction, Genesis and Gen2 (checked on the server's files, heights from the collision meshes), but their ground colours need the client's texture pixels, so they keep the older pictures until each is baked from a client install.

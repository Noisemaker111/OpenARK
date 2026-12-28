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

## Dino heatmap

It shows the wild dinos alive on the server, counted by the server, never guessed spawn zones.

- While counts are on screen the client sends `arkmods mapheat <species|*>` every 10 s.
- The server walks its actors a slice per tick (wild only: no tame, dead or tribe-owned creature), caches the result for 10 s and answers in chunks: species totals (with each class path, for ARK's species icon) plus counts per 100 m cell (`helpers/ark-contracts/src/map_heat.rs`).
- The colour of a spot is the number of the selected dinos within about 250 m of it. Hovering gives the number.
- A server without this answer gets "This server sends no dino counts"; nothing else is drawn in its place.

## Checking it

The payload builds only on Windows. `cargo test -p ark-render map::` there runs the map tests, and `render_map_screens` writes the screens as PNGs to `OPENARK_MAP_PREVIEW_OUT` (ARK's UI textures from `OPENARK_UI_TEXTURES`, the map picture from `OPENARK_PREVIEW_MAP`). The counts in those screens are test data.

## The map picture

`ark-render/tools/gen-map-art-terrain.ts --map <name>` bakes a map from its own level files, framed by its world settings: landscape heights and ground layers, sea and water volumes, biome volumes and every placed tree and boulder.

- Ground colours come from the landscape's own cooked material graph (`tools/landscape-layer-colours.ts`): each layer's textures and tints, and the mask that places rock and erosion on the distant mountains. There is no layer-to-texture table to keep.
- `extract` reads the client's `Content/` and `SeekFreeContent/` (only the landscape level must be the client's: the dedicated server's has no pixels) into one grid file; `shade` paints `<Map>_relief.png` (2048) and `<Map>_relief_detail.png` (4096) from the grid alone, so the look can be retuned without the game.
- The client shows the overview, switches the full map to the sharp one from 2x zoom (`map/tiles.rs`), and falls back to the older `terrain` picture when `relief` is not served.
- The baked pictures are in `ark-render/maps-art/` as JPEG. A release puts them in the server's `maps-art/` folder with everything else; add a map's two files there and it ships.
- Only The Island is baked. The level reading also covers Ragnarok, Aberration_P, Extinction, Genesis and Gen2 (checked on the server's files, heights from the collision meshes), but their ground colours need the client's texture pixels, so they keep the older pictures until each is baked from a client install.

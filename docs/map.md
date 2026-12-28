# In-game map

The M map and minimap drawn by the client payload (`ark-render/crates/ark-render/src/map/`), with its server half in `ark-render/crates/livemods/src/map_social*`.

## Dino heatmap

It shows the wild dinos alive on the server, counted by the server, never guessed spawn zones.

- While counts are on screen the client sends `arkmods mapheat <species|*>` every 10 s.
- The server walks its actors a slice per tick (wild only: no tame, dead or tribe-owned creature), caches the result for 10 s and answers in chunks: species totals (with each class path, for ARK's species icon) plus counts per 100 m cell (`helpers/ark-contracts/src/map_heat.rs`).
- The colour of a spot is the number of the selected dinos within about 250 m of it. The legend gives the range, and hovering gives the number.
- A server without this answer gets "This server sends no dino counts"; nothing else is drawn in its place.

## Checking it

The payload builds only on Windows. `cargo test -p ark-render map::` there runs the map tests, and `render_map_screens` writes the screens as PNGs to `OPENARK_MAP_PREVIEW_OUT` (ARK's UI textures from `OPENARK_UI_TEXTURES`, the map picture from `OPENARK_PREVIEW_MAP`). The counts in those screens are test data.

## The map picture

`ark-render/tools/gen-map-art-terrain.ts --map <name>` bakes a map from its own level files, framed by its world settings: landscape heights and ground layers, sea and water volumes, biome volumes and every placed tree and boulder.

- Ground colours come from the landscape's own cooked material graph (`tools/landscape-layer-colours.ts`): each layer's textures and tints, and the mask that places rock and erosion on the distant mountains. There is no layer-to-texture table to keep.
- `extract` reads the client's `Content/` (the dedicated server's textures have no pixels) into one grid file; `shade` paints `<Map>_relief.png` (2048) and `<Map>_relief_detail.png` (4096) from the grid alone, so the look can be retuned without the game.
- The client shows the overview, switches the full map to the sharp one from 2x zoom (`map/tiles.rs`), and falls back to the older `terrain` picture when `relief` is not served.
- Players see the new pictures only once both files are in the server's `maps-art/` folder, which is a publish.
- Only The Island is baked. The level reading also covers Ragnarok, Aberration_P, Extinction, Genesis and Gen2 (checked on the server's files, heights from the collision meshes), but their ground colours need the client's texture pixels, so they keep the older pictures until each is baked from a client install.

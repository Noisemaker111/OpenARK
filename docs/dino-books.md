# Dino Books

> **Scope:** Frozen live-mod shims (`ark-render` / `livemods`) for stock `ShooterGame.exe` / `ShooterGameServer`. Active Mod Studio preview/packing work lives in `openark-blood-studio/`.

A survivor carries tamed dinos in a book and deploys them onto a rune on the ground. Off by default
(`enabled` in `spell-book.json`); turning it on for a live server is Jon's call. Code still says
`spell_book` in names and wire verbs.

## Rules

- Three books (metal, fabricator/electronic, Tek) carry 3, 5 or 7 dinos at once.
- Only a tamed dino of the survivor's tribe, or their own, goes in (`own_dinos_only` narrows it).
- The first left click on a dino starts its discovery: 2 to 12 seconds, longer for a higher level
  and a bigger body. Walking away pauses it; a hit holds it for 0.6 seconds. Then it is remembered as
  discovered, and moves into a free slot, or shows plain text with no background:
  "Clear a slot in your dino book".
- A discovered dino is reclaimed with one click (760 ms cast sync with `dino_motion`). Deploying it
  (820 ms cast sync) frees the slot at once.
- Book in hand: left click discovers or reclaims the aimed tribe/own tame, right click deploys the
  active slot onto the aimed ground rune, hold right click (250 ms) opens the radial slot picker.
  F7 opens Layout B (searchable list) with separate `Slots` and `Discovered` tabs.
- The rune on the ground is cut into the real terrain and lit from inside: a seal ring of five stages by level
  (cut-offs 50/100/200/300), one of twelve sigils in its middle picked by species, coloured by the species'
  element (gold when Shiny), and a broken violet seal while a dino is being discovered. Nearby players see both
  active casts and the holder's throttled aim rune.
- When `spell-book.json` enables Dino Books, Ask 114's `dino_motion` (procedural hands, safe
  camera, stereo magic audio, real ARK species `USoundCue`s, and `fx_timeline` ground emitters)
  turns on automatically (Ask 124 set `DinoMotionSettings::default().enabled = true`). While
  `spell-book.json` is off or no show is active, both modules exit on a single atomic load.

## Nothing lost, nothing duplicated

A carried dino is one record per dino ID beside the engine's own save bytes (the cryopod's
`FARKDinoData`), in `spell-book-vault/` in the cluster directory. A record stays marked with the map
and process that changed the world until that map's world file is saved; a later process settles it
against the world it loaded.

- Offline crash rules: `livemods/src/spell_book/sim.rs`.
- Real server capture & deploy proof: `tools/sim/scenarios/dino-books.ts` ran on isolated
  `testmap:dinobooks` (`TheIsland`, `-NoDinos`), discovering and storing a tamed Rex (`BIN=3331`
  bytes of `FARKDinoData`, `REC=OK`, `KNOWN=OK`), deploying it back after `DEPLOY_APPEAR_MS` with
  `TamedName`, `TargetingTeam`, and `ColorSetIndices` intact, reclaiming in 1094 ms without
  re-discovery, and redeploying again.

### The saddle and the inventory

`FARKDinoData` (`APrimalDinoCharacter::GetDinoData`) is the dino actor and its own subobjects. It does
not hold inventory items, so destroying a dino after it destroys the saddle and everything carried.
The book did exactly that until this was fixed: **a dino stored before then came out of the world
without its saddle and items, and its record names what it wore but cannot recreate it.** Anything
else that takes a dino out of a world and puts it back needs the same calls
(`ark_server_abi::dino_items`, order in `spell_book/pack.rs`):

| Step | ARK's function | Notes |
|---|---|---|
| Read what it wears | `EquippedItems`, then `UPrimalItem::GetItemBytes` | The whole `FItemNetInfo`: quality, stats, durability, skin, colours. Stock's cryopod does this for the saddle. |
| Take it off | `UPrimalInventoryComponent::RemoveItem` | Must come before the bag. |
| Bag the rest | `UPrimalInventoryComponent::BPDropInventoryDeposit(DestroyAtTime, -1)` | With worn items still on, it removes them too. It returns nothing: check what left. `UPrimalItem::CanDrop` false items stay, so keep their bytes. |
| Bag lifetime | `DestroyAtTime` = world time + 1800 s × the game mode's `UseCorpseLifeSpanMultiplier` | What `ServerUploadDino` passes. |
| Give it back | `UPrimalItem::CreateFromBytes`, `UPrimalInventoryComponent::AddItemObjectEx(item, bEquipItem)` | A fresh spawn has the species' default items: remove those of a saved class first. |
| Platform saddle | every `APrimalStructure` on it names the dino in `SaddleDino` | `SaddledStructures` is not reflected. A dino with anything built on it is not taken. |

The book takes no dino with a rider, a passenger, a carried creature, or while it is carried. If the
bag cannot be made, or a saved saddle will not go back on, the dino stays where it was (world or book)
and the player is told. A store that fails leaves its record as `refused/<dino id>.json`.

## New files go live in place

New art, recipes, levels, weights or names in `dist/` reach a running map and the players on it with
no restart and no reconnect. Loading the package again would do nothing: the engine
(`ULinkerLoad::CreateExport`) finds the loaded object by name and keeps it. So
`helpers/game-toolkit/src/mod_reload.rs` loads the new files from a folder of their own and copies
each changed default onto the loaded classes and items, which keeps saves, learned engrams and
network IDs valid. The server runs it on `live-mod-reload.req` (`livemods/src/mod_reload.rs`) and
tells clients `modshown`; the client payload carries the same files (`modsync/builtin_reload.rs`).

A class whose shape changed (variables, functions, parent class, components) cannot be changed under
live objects: the whole update is refused, nothing is touched, and the answer names the class.

## Where it is

| Piece | Path |
|---|---|
| Rules, discovery clock | `ark-render/crates/livemods/src/spell_book/mod.rs` |
| Files and crash rules | `.../spell_book/vault.rs`, `sim.rs` |
| Saddle and inventory in and out | `.../spell_book/pack.rs`, `games/evolved/ark-server-abi/src/dino_items.rs` |
| Game calls, timed shows, aim relay | `.../spell_book/live.rs`, `games/evolved/ark-server-abi/src/dino_data.rs` |
| Settings, wire, Shiny/variant helpers | `helpers/ark-contracts/src/spell_book.rs` |
| Runes, Layout B (`Slots`/`Discovered`), slot wheel | `ark-render/crates/ark-ui/src/spell_book/` (`rune.rs`, `pages.rs`, `wheel.rs`) |
| Real creatures drawn offline | `ark-render/crates/ark-mesh-preview` |
| Three held book items + engrams + recipes | `ark-render/tools/mod/spell-book/mod.json` + deterministic bundle in `dist/` (id `999000095`, `WeapCompass_C`) |
| Held book models, textures, icons | `ark-render/tools/mod/spell-book/art/` (`books.py` builds, `cook.ts` cooks) |
| Auto-staged built-in mod (`999000095.mod`) | `ark-render/crates/ark-render/src/modsync/builtin_mods.rs` (Tiny + full-Steam `FSteamWorkshop` hooks), `installer/src/builtin_mods.rs` |
| New files shown in place, server and client | `helpers/game-toolkit/src/mod_reload.rs`, `ark-render/crates/livemods/src/mod_reload.rs`, `ark-render/crates/ark-render/src/modsync/builtin_reload.rs`, `ark-render/tools/vps/mod-reload.ts` |
| Client clicks, held book, aim rune, ground rune, `dino_motion` bridge | `ark-render/crates/ark-render/src/spell_book/` (`mod.rs`, `held_mesh.rs`, `seals.rs`, `world_fx.rs`) |
| Real-server proof scenario | `tools/sim/scenarios/dino-books.ts` |

`mod ui spellbook-index` (Discovered), `mod ui dinobook-slots` (Slots), `mod ui dinobook-slot-wheel`
(hold-RMB wheel), and `mod ui dinobook-runes` (the book pages' runes) render offline previews.

## Crafting and inventory art

| Book | Unlock | Craft at | Icon |
|---|---|---|---|
| Metal | Level 25, 12 points | Smithy | Brown leather tome, iron corners, amber runes |
| Fabricator | Level 55, 24 points | Fabricator | Steel codex with green circuitry |
| Tek | Level 85, 40 points | Tek Replicator | Obsidian grimoire, gold corners, blue Tek light |

The earlier bundle registered all three engrams in `AdditionalEngramBlueprintClasses` but supplied no
`AdditionalStructureEngrams`. Stock ARK looks up the owning structure class when it fills a station's
crafting inventory. The bundle now adds each item's class to its corresponding structure.
The Tek Replicator remains gated by its stock Tekgram. The book uses a level-and-points engram.

The three icons in `ark-render/tools/mod/spell-book/icons/` are renders of the books and cook into separate
Texture2D packages. Hygiene and panel preflight check the cooked recipe links, station entries, and icon pixels.

## The held book

Each tier is a real skinned book. `art/books.py` (Blender) models and bakes it; `art/cook.ts` writes the mesh,
material and textures into `dist/`. The book items use stock's compass weapon, and the client
(`spell_book/held_mesh.rs`) swaps its GPS body for the book and hides the compass and map. The first-person mesh
carries stock's arm bones with the book under the right wrist, so stock's animations move hand and book together.

While the holder learns, stores or places a dino, `dino-motion/src/spell_book/` takes over both arms and the
book: it opens and its pages turn while learning, claps shut when done, is offered to a dino being taken
back, and is drawn in and thrown open with the free hand casting when one is placed. The hands stay behind
the open pages; a test holds every finger joint and tip off them, and another keeps both hands in the
picture at every beat. The right hand grips the outer edge. The left is raised beside the pages drawing from
them, slaps down on the cover as it shuts, and is flung out palm first to cast, each with a turning seal of
script at the hand. These wrists may roll and bend further than the older cast scenes' (`max_roll`,
`max_bend`).

```bash
python art/books.py /tmp/books      # from ark-render/tools/mod/spell-book; needs bpy 4.5 and numpy
bun art/cook.ts /tmp/books && (cd .. && bun mod.ts build spell-book)
```

Not yet seen in the real game: the engine loading these meshes, their place on screen, and the third-person
book's angle. Others see a holder's book because the server says once a second who holds which tier.

## Motes, landing and weight

`ark-ui/src/spell_book/motes.rs` draws the wisps, embers and sparks in stages: a path of motes from the
book to the aimed seal; embers and wisps winding into a dino being learned; wisps gathering over a placing
seal; as the dino lands (820 ms), a shock front racing along the ground, sparks and stock's large
ground-impact dust, a flare from the seal, cracks broken into the terrain (the `Impact` decal) and a jolt of
the camera; on the holder's own book, script rising off the pages, what is being read drawn in from the dino,
light gathering in the casting hand and a burst as the covers clap shut; and sparks streaming into the book when one is taken back. They are drawn on
the HUD after the game's own bloom, so each light carries a halo of its own; a trace from the eye hides what
a wall, the ground or a creature stands in front of (the holder's own hands are not traced). Each cast also
throws its colour over the ground (the `Pool` decal), hardest at the instant of landing.

## The ground seals

`art/runes.ts` draws each ring and sigil as strokes and cooks three textures from them: the cut stone with its
coverage, normals from the groove's depth, and the light in the bottom of the cut. The client
(`spell_book/seals.rs`) puts them on the terrain as deferred decals, instances of stock's Tek-ruin rune decal
(stone) and hunt-track decal (light), so they follow slopes and steps.

```bash
bun art/runes.ts && (cd .. && bun mod.ts build spell-book)   # from ark-render/tools/mod/spell-book
```

Not yet seen in the real game: how strong the light reads by day and night, and what the decals do to a dino
standing on them.

## Verified in real Windows `ShooterGame.exe` (`rig-2` vs isolated `dinobooks` testmap)

- `999000095.mod` validates and mounts cleanly via `-ForceModLoading` on Tiny with zero Steam Workshop errors (`local_fill=true -> v2 9E8A16BF5E9D24B48B9BAD6221DD08B0`).
- All three item and engram classes loaded in the original stock test pass.
- Held viewmodels use `WeapCompass_C`; stock's `WeapMap_C` covered ~45% of the screen with a blank Island map.
- Ground `?` aim rune fixed upright facing the player (`WorldGlyphProjector::project` negated `ly` to match `FlatProjector`), snapped to real terrain slope via downward `ECC_WEAPON` trace (`BookAimHit::Dino` carries `normal` + `yaw_deg`), smoothed (`14→28` segs, `0.105→0.072` width to remove miter seams), and client requests `spellbook list` automatically when `cfg enabled=1` arrives.
- `dino_motion` hooks (`RefreshBoneTransforms`, `UpdateCamera`) install cleanly on `cfg enabled=1`.
- **F7 UI mouse clicks + dino portrait:** `ark-ui/src/spell_book/pages.rs` exposes pure `hit_test()` sharing exact design rects with `draw_book()` (tabs, scrolled list rows, `Summon`, `Spread`/`Big` arrows) plus `draw_cursor()` and a square centered medallion renderer for `TextureRef::ItemIcon`. `ark-render/crates/ark-render/src/spell_book/mod.rs` handles `WM_MOUSEMOVE`, `WM_LBUTTONDOWN`/`UP`, `WM_RBUTTONDOWN`/`UP`, `WM_MOUSEWHEEL`, and `WM_INPUT` swallow while open, resolves real cooked `APrimalDinoCharacter::GetDinoEntryIcon` textures via `map::species_icon::texture` (with `map::tames_snapshot()` full-path fallback), and adds an on-demand test-rig command file (`exe_dir()/spellbook-test.cmd`, deleted on read, zero cost when absent) so hidden-desktop playtests exercise the exact same `route_message` path.
- **Automatic `999000095.mod` distribution (full Steam + Tiny):** Built the deterministic `999000095` bundle (`ark-render/tools/mod/spell-book/dist/`, timestamp `0n`, pinned by `uasset.test.ts`), embedded it in both `ark-render` (`modsync/builtin_mods.rs`, staged once on a background thread at boot and marked ready before any Steam/SteamCMD/CDN lookup) and `OpenARK.exe` (`installer/src/builtin_mods.rs`, staged on Perf/Stream installs and `copy_mods_to_tiny`/`install_missing`). Full Steam installs keep `-ForceModLoading` OFF; two targeted hooks on `FSteamWorkshop::IsSubscribedInSteam` and `FSteamWorkshop::UGC_GetItemInstallInfo` (verified in `ShooterGame.exe`) answer only for built-in ID `999000095` so stock Steam Workshop mods stay untouched.
- **Release builds green:** `liblivemods.so --release` built cleanly off-box (`24 MB`, `GLIBC_2.35`), Windows `ark_payload.dll` (`9.4 MB`) + `d3d11.dll` (`463 KB`) built cleanly in release mode, `dev-check` passed all 7 checks (API, perf, hygiene, tsc, bun-test, win-client, linux-server), `ark-ui` `spell_book` (12 passed), `ark-render` `spell_book` (4 passed) + `builtin_mods` (1 passed), and `installer` `builtin_mods` (1 passed).

## Still needed before pushing live to the 6 maps

- **Live focused-window / `rig-2` screenshot pass:** `rig-1` was leased by another active session (`t3/38bc663a`) holding the RTX 3070 `gpu-broker` FIFO during this run, so the live `ShooterGame.exe` capture pass for the upright rune yaw, clickable F7 + live dino icon medallion, LMB/RMB/wheel, and `dino_motion` bones/audio/emitters was not executed yet (`exe_dir()/spellbook-test.cmd` is now wired for instant hidden-desktop replay once the GPU broker is free).
- **Live server rollout (approved by Jon, not finished).** All 6 maps run a `liblivemods.so` with Dino Books, and
  client payload v0.1.23 (which stages `999000095`) is published. Before `999000095` goes into the cluster mod list,
  the server needs the panel and `liblivemods.so` that keep `999000095` out of ARK's mod installer (which otherwise
  deletes `999000095.mod`) and read the world save from `SavedArks`. Then prove one handover keeps the `.mod`.
  A player without that client, including anyone on plain stock ARK, cannot join a map that lists the mod.
  Turn it on with `mods add 999000095` and `ark settings set DinoBooksEnabled on` (`ark settings undo` turns it
  off); the panel refuses both while the published client is older than v1023. Built-in mods are declared in
  `blood/panel/builtin_mods.blood`, and `openark hygiene-check` (`tools/mod-infra.ts`) fails on a Workshop path
  that does not leave them out, a guessed world save folder, or a feature switch `ark settings` cannot reach.

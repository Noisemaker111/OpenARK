---
name: mod-dev
description: How to build an ARK mod in OpenARK without launching ARK. New work is Blood (Mod Studio, blood-ark-server); the Rust shim loop (openark mod check / mod ui) is only for maintaining features already live in stock ARK. Use for any new mod, menu, popup, wheel, structure, engram or gameplay effect.
---

# Mod dev loop

## What Mod Studio is

Making an ARK mod works like web development: save a file and see the real result, on the machine you are on.

- **Local and whole.** One command starts a small local world: our Blood server and our Blood client, on ARK's real cooked files, with the mod loaded. It needs no ARK, no live server, no test map on the live machine and no GPU.
- **Headless first.** An agent drives it with commands (give an item, use it, look, read any value) and gets values, pictures and clips back. The window in the desktop app is the same thing with a screen.
- **1:1 because it is the same code.** The mod code that runs here is the code that ships. A second copy of a mod's drawing or rules made for the preview is a bug. Where the Blood client or server does not yet match ARK, Mod Studio says so by name; it never fakes it.
- **Light.** Its targets are a cold start under 10 s, a saved change on screen under 1 s, and under 1 GB of memory.
- **It is where a mod is proven.** A change works here before its pull request opens. Main holds only proven work, and a release only sends it. Nobody finds a mod's faults in the live game.

Start it with `bash tools/world.sh "dino books" [step...]` (a mod's name, folder or id, several with a + between, or `none`). With steps it does them and stops; without, it stays up, `bash tools/world.sh do <step>...` drives it and `bash tools/world.sh stop` ends it. Steps: `give:Campfire=1`, `use:Campfire`, `key:1`, `look:-35,0` or `look:Raptor`, `click:left` and `press:R` (what a mod does with them), `get:mod` (what it shows), `move:300,0`, `cheat:SummonTamed Raptor_Character_BP`, `put:RaptorSaddle={Raptor}=on`, `say:spellbook take {Raptor}` (what a mod's own keys send), `hear:res ok` (its answer), `server:get|creature:{Raptor}|TamedName` (any value the server has), `want:<text>` and `lacks:<text>` about the last answer, `get:creatures`, `shot:a.png`, `clip:a.png=4`; `do help` lists all. It ends by naming what is not ARK yet. The first run builds the programs and prepares the patch of map; later ones start from both.

Not there yet: a mod's item is given and held as its stock parent's weapon, but its recipe and engram are not checked here; pictures show the pages a mod holds up but leave out the heads-up display, menus and held things, and creatures stand still in plain colours; a clip has a picture every few seconds without a graphics card; the two programs together peak just over 1 GB; Dino Books runs here from its Blood source (`docs/blood-mods.md`): taken in hand, turned, clicked to store and place a dino, its pages readable by `get:mod.shows` but not drawn, and learning, pings and sounds not there; all of the map and what stock players get still are Rust inside stock ARK. Some creatures, the raptor among them, have only the dedicated server's file in a T3 box, which ARK ships without their shape: those are not in its pictures, and the output names them. Close these; do not work around them.

> **Blood era: the Rust trees are paused.** New menus, tools, client and server work are Blood. Everything under the "Rust shim loop" heading below is only for maintaining features already shipped inside stock `ShooterGame.exe` / `ShooterGameServer`.

## Blood (new work)

- **A mod's code:** one package in `blood-mods/`, built as a library that everything running the mod loads. How it asks the game, and how to add one: `docs/blood-mods.md`.
- **Assets and previews:** `openark-blood-studio` on real read-only cooked assets: `inspect-uasset <file>`, `render3d <out_dir> --asset <asset>`, `render-ui <uasset> --out <png>`, `validate-mod --mod-id <id>` (also says what the mod runs by itself and whether it may be packed). It is a generic engine for any cooked ARK or mod asset; don't add per-dino or per-mod scenes.
- **Client UI:** `blood-ark-client/`, built from the real cooked UMG widgets. **Server logic:** `blood-ark-server/`, proven by what ARK's own functions answer (`docs/stock-answers.md`); live maps stay on stock C++.
- **Loop:** `blood test` in the package (the studio is in the root `workspace.blood`, so run it from the repo root).

## Rust shim loop (maintenance only)

During work, verify offline only. Before building anything new, run `bun tools/openark.ts have <words>` (reusable crates, scripts, overlaps, unlanded branches). Start any engine research with `bun tools/openark.ts lookup <Class|Class::Method|field> [--match <re>] [--src]` (<350 ms unified client + server + linux + OpenARK bindings). After every edit, run `bun tools/openark.ts dev-check` (auto-detects touched files and checks the real game API, hygiene, Windows client, Linux server + tests, and TS in parallel off Jon's PC, reporting all errors at once) or `bun tools/openark.ts mod check [filter]` (also auto-checks dirty `ark-render`/`live.rs`/`arkfix` cross-platform). For UI, `bun tools/openark.ts mod ui [scene]` renders PNG screenshots over a real ARK in-game HUD backdrop in ~0.3 s cached (~0.2 s `--fast`, ~2–4 s after an edit; `--backdrop none` for flat gradient). Both take seconds warm and never start ARK. Never reload into Jon's game or The Island: players get a change only by release.

## Where the code goes

- **Its look.** Something a survivor holds (a book, a map) is an old object of the island: worn paper, ink and leather, held up in the hands. ARK's blue glass panels are only for what is truly a menu.
- **Client UI.** Put the menu in `ark-render/crates/ark-ui/src/` as plain data in, `DrawList` out: a `Model` struct with what it shows (names, levels, distances, hovered row) and `pub fn draw(m: &Model, list: &mut DrawList)`. Build it from `widgets` (ARK glass panel, 9-slice buttons, headers, stat rows, tooltip frame), `tex::ArkUiTex` (ARK's cooked UI textures) and `color::palette`. The payload (`ark-render/crates/ark-render`) reads the game into `Model` and calls `draw`. Nothing in `ark-ui` touches game memory.
- **Its scene.** Add one `Scene` to `ark-ui/src/preview/scenes.rs` with realistic sample data (long names, many rows, disabled entries). `openark mod ui <name>` then writes `target/ui-preview/<name>.png`. `--backdrop <png>` puts a real in-game frame behind it.
- **Server logic.** A `livemods` feature keeps its rules pure in `<feature>/mod.rs` (who may summon what, where it lands, what a gate scales and by how much) with unit tests, and its game calls in `<feature>/live.rs` (Linux only). Copy `stacking/` or `map_social/tames.rs`.
- **Cooked data.** New engrams, items and data-only subclasses of existing structures are built and packed via `openark mod pack <new|build|test|watch|cook|inspect>` (`ark-render/tools/mod/mod.ts` + `uasset.ts`, no Dev Kit). New meshes or Blueprint logic need the Dev Kit; otherwise hook an existing class from `livemods`.

## What the loop proves, and what it does not

- `mod ui`: layout, text placement, colours, ARK textures, 9-slices and blend modes, from the same lowering the game submits to `FCanvas`. Glyphs come from a system font (ARK's cooked bitmap fonts are not decoded), so text widths differ a little; item icons and map tiles are not drawn. If the command reports textures missing, Tiny has not streamed them to this PC yet.
- `mod check`, first its static pass against the real game API (the installed PDBs, no game): a UPROPERTY name the server reads (`reflect::get_bool(obj, "bIsOnSeatingStructure")`) must exist in ShooterGameServer and fit the Rust type, with did-you-mean on a typo; every engine symbol and `GAME_FIELDS` binding the client names must be in ShooterGame.pdb (minutes sooner than the payload build); an `arkmods <verb>` one side sends that the other never names is a warning. A Blueprint-only property is invisible to the PDB: mark its line `// bp-field`. `--api` runs this pass alone. A `SKIP` line means that PDB is not on this PC, not that the check passed.
- `mod check`, then: the pure rules and the draw code's own assertions.
- `mod check`, last: every action in the mod's `actions.json`, run in a small real world by the library that ships. Whatever vanished, changed or was copied without the mod saying so is listed, and the mod cannot be packed or merged. `bash tools/mod-check.sh --mod <folder>` does it for any mod folder, and every `openark mod pack` command does it first. A new command, hook or item gets its case there in the same change. `docs/mod-check.md`.
- **3D world preview.** For a mod that sits in the 3D world, never build flat grey mockups: render it on real cooked assets with `openark-blood-studio` (`render3d <out_dir> --asset <asset>`, see Assets and previews above) and look at every output.
- Neither proves a mod in play: replication to other players, collision and feel. That is what Mod Studio's local world is for. Until it runs the mod, name in the pull request what was not proven; Jon's game and the live maps are never the test.

---
name: mod-dev
description: How to build an ARK mod in OpenARK without launching ARK - where client UI, server logic and cooked data go, the seconds-long verify loop (openark mod check / mod ui), and what still needs the game. Use for any new mod, menu, popup, wheel, structure, engram or gameplay effect.
---

# Mod dev loop

During work, verify offline only. The loop after every edit is `bun tools/openark.ts mod check [filter]` (the mod against the real game API, then its tests) and `bun tools/openark.ts mod ui [scene]` (PNG screenshots of the UI). Both take seconds warm and never start ARK. Never reload into Jon's game or The Island mid-work: landing (`door`) queues the one end-of-work in-game reload that puts the change into his game and records whether it worked in play.

## Where the code goes

- **Client UI.** Put the menu in `ark-render/crates/ark-ui/src/` as plain data in, `DrawList` out: a `Model` struct with what it shows (names, levels, distances, hovered row) and `pub fn draw(m: &Model, list: &mut DrawList)`. Build it from `widgets` (ARK glass panel, 9-slice buttons, headers, stat rows, tooltip frame), `tex::ArkUiTex` (ARK's cooked UI textures) and `color::palette`. The payload (`ark-render/crates/ark-render`) reads the game into `Model` and calls `draw`. Nothing in `ark-ui` touches game memory.
- **Its scene.** Add one `Scene` to `ark-ui/src/preview/scenes.rs` with realistic sample data (long names, many rows, disabled entries). `openark mod ui <name>` then writes `target/ui-preview/<name>.png`. `--backdrop <png>` puts a real in-game frame behind it.
- **Server logic.** A `livemods` feature keeps its rules pure in `<feature>/mod.rs` (who may summon what, where it lands, what a gate scales and by how much) with unit tests, and its game calls in `<feature>/live.rs` (Linux only). Copy `stacking/` or `map_social/tames.rs`.
- **Cooked data.** New engrams, items and data-only subclasses of existing structures are written by `ark-render/tools/mod/uasset.ts` (no Dev Kit). New meshes or Blueprint logic need the Dev Kit; otherwise hook an existing class from `livemods`.

## What the loop proves, and what it does not

- `mod ui`: layout, text placement, colours, ARK textures, 9-slices and blend modes, from the same lowering the game submits to `FCanvas`. Glyphs come from a system font (ARK's cooked bitmap fonts are not decoded), so text widths differ a little; item icons and map tiles are not drawn. If the command reports textures missing, Tiny has not streamed them to this PC yet.
- `mod check`, first its static pass against the real game API (the installed PDBs, no game): a UPROPERTY name the server reads (`reflect::get_bool(obj, "bIsOnSeatingStructure")`) must exist in ShooterGameServer and fit the Rust type, with did-you-mean on a typo; every engine symbol and `GAME_FIELDS` binding the client names must be in ShooterGame.pdb (minutes sooner than the payload build); an `arkmods <verb>` one side sends that the other never names is a warning. A Blueprint-only property is invisible to the PDB: mark its line `// bp-field`. `--api` runs this pass alone. A `SKIP` line means that PDB is not on this PC, not that the check passed.
- `mod check`, then: the pure rules and the draw code's own assertions.
- Needs a server: real actors (scale, capsule, collision) on an isolated test server with `openark sim run <scenario> --testmap <map>` during work.
- Needs Jon's game: replication to other players and feel. That is the landing reload's job, not a mid-work step.

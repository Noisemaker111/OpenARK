---
name: mod-dev
description: How to build an ARK mod in OpenARK without launching ARK. New work is Blood (Mod Studio, blood-ark-server); the Rust shim loop (openark mod check / mod ui) is only for maintaining features already live in stock ARK. Use for any new mod, menu, popup, wheel, structure, engram or gameplay effect.
---

# Mod dev loop

> **Blood era: the Rust trees are paused.** New menus, tools, client and server work are Blood. Everything under the "Rust shim loop" heading below is only for maintaining features already shipped inside stock `ShooterGame.exe` / `ShooterGameServer`.

## Blood (new work)

- **Assets and previews:** `openark-blood-studio` on real read-only cooked assets: `inspect-uasset <file>`, `render3d <out_dir> --asset <asset>`, `render-ui <uasset> --out <png>`, `validate-mod --mod-id <id>`. It is a generic engine for any cooked ARK or mod asset; don't add per-dino or per-mod scenes.
- **Client UI:** `blood-ark-client/`, built from the real cooked UMG widgets. **Server logic:** `blood-ark-server/`, proven by replaying recordings; live maps stay on stock C++.
- **Loop:** `blood-t3 <pkg> -- test` (the studio is in the root `workspace.blood`, so run `blood-t3 -- test` from the repo root).

## Rust shim loop (maintenance only)

During work, verify offline only. Before building anything new, run `bun tools/openark.ts have <words>` (reusable crates, scripts, overlaps, unlanded branches). Start any engine research with `bun tools/openark.ts lookup <Class|Class::Method|field> [--match <re>] [--src]` (<350 ms unified client + server + linux + OpenARK bindings). After every edit, run `bun tools/openark.ts dev-check` (auto-detects touched files and checks the real game API, hygiene, Windows client, Linux server + tests, and TS in parallel off Jon's PC, reporting all errors at once) or `bun tools/openark.ts mod check [filter]` (also auto-checks dirty `ark-render`/`live.rs`/`arkfix` cross-platform). For UI, `bun tools/openark.ts mod ui [scene]` renders PNG screenshots over a real ARK in-game HUD backdrop in ~0.3 s cached (~0.2 s `--fast`, ~2–4 s after an edit; `--backdrop none` for flat gradient). Both take seconds warm and never start ARK. Never reload into Jon's game or The Island mid-work: landing (`door`) queues the one end-of-work in-game reload that puts the change into his game and records whether it worked in play.

## Where the code goes

- **Client UI.** Put the menu in `ark-render/crates/ark-ui/src/` as plain data in, `DrawList` out: a `Model` struct with what it shows (names, levels, distances, hovered row) and `pub fn draw(m: &Model, list: &mut DrawList)`. Build it from `widgets` (ARK glass panel, 9-slice buttons, headers, stat rows, tooltip frame), `tex::ArkUiTex` (ARK's cooked UI textures) and `color::palette`. The payload (`ark-render/crates/ark-render`) reads the game into `Model` and calls `draw`. Nothing in `ark-ui` touches game memory.
- **Its scene.** Add one `Scene` to `ark-ui/src/preview/scenes.rs` with realistic sample data (long names, many rows, disabled entries). `openark mod ui <name>` then writes `target/ui-preview/<name>.png`. `--backdrop <png>` puts a real in-game frame behind it.
- **Server logic.** A `livemods` feature keeps its rules pure in `<feature>/mod.rs` (who may summon what, where it lands, what a gate scales and by how much) with unit tests, and its game calls in `<feature>/live.rs` (Linux only). Copy `stacking/` or `map_social/tames.rs`.
- **Cooked data.** New engrams, items and data-only subclasses of existing structures are built and packed via `openark mod pack <new|build|test|watch|cook|inspect>` (`ark-render/tools/mod/mod.ts` + `uasset.ts`, no Dev Kit). New meshes or Blueprint logic need the Dev Kit; otherwise hook an existing class from `livemods`.

## What the loop proves, and what it does not

- `mod ui`: layout, text placement, colours, ARK textures, 9-slices and blend modes, from the same lowering the game submits to `FCanvas`. Glyphs come from a system font (ARK's cooked bitmap fonts are not decoded), so text widths differ a little; item icons and map tiles are not drawn. If the command reports textures missing, Tiny has not streamed them to this PC yet.
- `mod check`, first its static pass against the real game API (the installed PDBs, no game): a UPROPERTY name the server reads (`reflect::get_bool(obj, "bIsOnSeatingStructure")`) must exist in ShooterGameServer and fit the Rust type, with did-you-mean on a typo; every engine symbol and `GAME_FIELDS` binding the client names must be in ShooterGame.pdb (minutes sooner than the payload build); an `arkmods <verb>` one side sends that the other never names is a warning. A Blueprint-only property is invisible to the PDB: mark its line `// bp-field`. `--api` runs this pass alone. A `SKIP` line means that PDB is not on this PC, not that the check passed.
- `mod check`, then: the pure rules and the draw code's own assertions.
- **3D world & effect preview (`openark mod studio`).** For any mod that sits in the 3D world (creatures, runes, ground decals, ping beacons, props, animations, particles, audio), NEVER build flat grey mockups: preview it on real local ARK assets with `bun tools/openark.ts mod studio`:
  1. Check cheap reusable pieces and measured budgets first: `bun tools/openark.ts mod studio --library`.
  2. Copy a starter manifest from `tools/ark-studio/scenes/` (`dodo-discover.studio.json` for Dino Books / creature FX; `raptor-ping.studio.json` for world-projected `ark-ui` cards + beacons), change `actor`, `spot`, `fx`, `ui`, `audio_beats`, and `budgets`.
  3. Render still + real-screenshot side-by-side + audio clip in seconds (zero ARK launch): `bun tools/openark.ts mod studio --scene <file.studio.json> --still <out.png> --side-by-side <ref.png> <sbs.png> --clip <out.mp4>` (or `--window` to orbit/scrub live).
  4. Visually inspect every output PNG/MP4 and verify `budget PASS` (default caps: GPU <= 12 ms, CPU <= 8 ms, <= 64 draws, <= 250k tris, <= 320 MB VRAM).
- Needs a server: real actors (scale, capsule, collision) on an isolated test server with `openark sim run <scenario> --testmap <map>` during work.
- Needs Jon's game: replication to other players and feel. That is the landing reload's job, not a mid-work step.

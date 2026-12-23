# Dino Books

> **Scope:** Frozen live-mod shims (`ark-render` / `livemods`) for stock `ShooterGame.exe` / `ShooterGameServer`. Active Mod Studio preview/packing work lives in `openark-blood-studio/`.

A survivor carries tamed dinos in a book and deploys them onto a rune on the ground. Off by default
(`enabled` in `spell-book.json`); turning it on for a live server is Jon's call. Code still says
`spell_book` in names and wire verbs.

## Rules

- Three books (metal, fabricator/electronic, Tek) carry 3, 5 or 7 dinos at once.
- Only a tamed dino of the survivor's tribe, or their own, goes in (`own_dinos_only` narrows it).
- The first left click on a dino starts its discovery: 10 to 60 seconds, longer for a higher level
  and a bigger body. Walking away pauses it; a hit holds it for 3 seconds. Then it is remembered as
  discovered, and moves into a free slot, or shows plain text with no background:
  "Clear a slot in your dino book".
- A discovered dino is reclaimed with one click (760 ms cast sync with `dino_motion`). Deploying it
  (820 ms cast sync) frees the slot at once.
- Book in hand: left click discovers or reclaims the aimed tribe/own tame, right click deploys the
  active slot onto the aimed ground rune, hold right click (250 ms) opens the radial slot picker.
  F7 opens Layout B (searchable list) with separate `Slots` and `Discovered` tabs.
- The rune on the ground has five stages by level (cut-offs 50/100/200/300), a design of its own
  for shiny dinos (detected via `Buffs`, tags, or class name including Shiny! Dinos `2016338122`),
  a small twist per variant, and a black "?" while a dino is being discovered. Nearby players see
  both active casts and the holder's throttled aim rune.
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

## Where it is

| Piece | Path |
|---|---|
| Rules, discovery clock | `ark-render/crates/livemods/src/spell_book/mod.rs` |
| Files and crash rules | `.../spell_book/vault.rs`, `sim.rs` |
| Game calls, timed shows, aim relay | `.../spell_book/live.rs`, `games/evolved/ark-server-abi/src/dino_data.rs` |
| Settings, wire, Shiny/variant helpers | `helpers/ark-contracts/src/spell_book.rs` |
| Runes, Layout B (`Slots`/`Discovered`), slot wheel | `ark-render/crates/ark-ui/src/spell_book/` (`rune.rs`, `pages.rs`, `wheel.rs`) |
| Real creatures drawn offline | `ark-render/crates/ark-mesh-preview` |
| Three held book items + engrams + recipes | `ark-render/tools/mod/spell-book/mod.json` (id `999000095`, `WeapMap_C`) |
| Client clicks, aim rune, ground rune, `dino_motion` bridge | `ark-render/crates/ark-render/src/spell_book/` (`mod.rs`, `world_fx.rs`) |
| Real-server proof scenario | `tools/sim/scenarios/dino-books.ts` |

`mod ui spellbook-index` (Discovered), `mod ui dinobook-slots` (Slots), `mod ui dinobook-slot-wheel`
(hold-RMB wheel), and `mod ui dinobook-runes` (stages 1-5 + Shiny) render offline previews.

## Verified in real Windows `ShooterGame.exe` (`rig-2` vs isolated `dinobooks` testmap)

- `999000095.mod` validates and mounts cleanly via `-ForceModLoading` on Tiny with zero Steam Workshop errors (`local_fill=true -> v2 9E8A16BF5E9D24B48B9BAD6221DD08B0`).
- All three items (`PrimalItem_DinoBook_{Metal,Fab,Tek}_C`) and engrams (`EngramEntry_DinoBook_{Metal,Fab,Tek}_C`) load, appear in inventory/hotbar/engrams, and inherit from `PrimalItem_WeaponCompass_C` (no `ItemIconMaterialParent` override) with distinct `Texture2D` icons (`Note_Icon`, `Recipe_Icon`, `PortalBlue_Icon`). Note: `ark-render/tools/mod/mod.ts` now preserves `classPackage`/`className` on `object` refs so `Texture2D` imports work.
- Held viewmodels switched from `WeapMap_C` (covered ~45% of the screen with a blank Island map) to compact `WeapCompass_C` (Metal) and `WeapGPS_C` (Fabricator & Tek), keeping 92%+ of the screen clear.
- Ground `?` aim rune fixed upright facing the player (`WorldGlyphProjector::project` negated `ly` to match `FlatProjector`), snapped to real terrain slope via downward `ECC_WEAPON` trace (`BookAimHit::Dino` carries `normal` + `yaw_deg`), smoothed (`14→28` segs, `0.105→0.072` width to remove miter seams), and client requests `spellbook list` automatically when `cfg enabled=1` arrives.
- `dino_motion` hooks (`RefreshBoneTransforms`, `UpdateCamera`) install cleanly on `cfg enabled=1`.

## Still needed before pushing live to the 6 maps

- **Focused-window interactive playtest:** `rig-2` runs on hidden desktop `openark-accept-2` where `GetForegroundWindow()` returns `0`, so `ark_has_focus()` gated `F7`, LMB discover/reclaim, RMB quick-deploy, and hold-RMB slot wheel. Run one focused-window pass to verify live `dino_motion` hand bones/camera, `SpawnEmitterAtLocation` ground particles, `PlaySoundAtLocation` species cues, and F7/wheel UX (also note: F7 tabs/Summon are keyboard-only right now, and `model.portrait` is still `None` in-game so the right page draws the rune without the dino standing on it).
- **Mod distribution for full Steam / fresh players:** `999000095.mod` is not on Steam Workshop. Tiny loads it from `Content/Mods` via `-ForceModLoading`, while full Steam installs (or fresh Tiny players lacking it on disk) need it published to Workshop or mirrored by OpenARK's client updater before cluster-wide enable.
- **Live server rollout (only on Jon's go):** `/srv/ark/bin/liblivemods.so` predates commits `1ff92e822`, `e23010c20`, and `2b14c15c1`; pushing live requires a fresh `liblivemods.so` + `spell-book.json` (`enabled: true`) + adding `999000095` to `ActiveMods`/`GameModIds` (`spell-book.json` `enabled` stays `false` on trunk).

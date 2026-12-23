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

## Not verified in a live client yet

- Mounting `999000095.mod` on a testmap/server so `PrimalItem_DinoBook_{Metal,Fab,Tek}_C` craft and
  equip visually in 1P/3P (the sim proof used `PrimalItem_WeaponTransGPS_C` as the stand-in item).
- Live Windows client playtest: book-in-hand LMB/RMB/hold-RMB wheel, `dino_motion` hand bones &
  camera, `SpawnEmitterAtLocation` ground particles, and `PlaySoundAtLocation` species cues
  (ABI fixed to pass `FVector`/`FRotator` by pointer per Win64 MSVC).
- Going live in Jon's game or releasing to other players (`spell-book.json` `enabled` stays `false`
  on trunk until `999000095.mod` is mounted and playtested; Ask 124 turned `dino_motion` effects
  default `enabled = true`).

# Spell Book — Research, Architecture & Design Notes

## 1. Dino Storage v2 Audit (`ark.wiki.gg/wiki/Mod:Dino_Storage`)

Verified directly from the `Mod:Dino_Storage` wiki page.

### What Dino Storage v2 does
- **Core items**: Soul Trap (capture/release pod), Soul Terminal (300-slot storage hub + automation), Soul Gun (ranged trapping up to ~20 foundations), Soul Finder (area/inventory search), Debuff Gun.
- **Obby+ data retention**: Uses ARK's native obelisk serialization (`FARKDinoData`, ~3.5 KB per creature) plus extra QoL fields vanilla Cryopods drop:
  - Stats, wild/tamed levels, XP, colors (including paint), gender, neutered state, imprinting, baby age & next cuddle timer (frozen in storage), tribe ranks, torpor state.
  - Equipped saddle, helmet, costume, and weapon (including skins, paint, stats, quality).
  - Persistent buffs (including modded buffs like Shiny!/Rare Sightings).
  - Behavioral toggles vanilla Cryopods wipe: follow distance, target range, aggression, victim item collection, harvest resource, mating toggle, wandering, turret mode, ignore whistles, ally looking, AI special attacks, cuddle type.
  - Dynamic timers while stored: mating cooldowns count down in real time (even across server transfers), passive XP, passive HP/stamina/torpor recovery, Ovis wool growth, light pet charge; food is held static (no starving).
- **Safety & anti-exploit**:
  - No cryo-sickness by default (configurable soul sickness / PvP cryopod mirror).
  - Spatial checks scaled to creature/baby size; water check for aquatic adults and aquatic-only babies (e.g. Toads).
  - Blocks trapping ridden dinos, dinos with platform structures (configurable grace), enemy base releases, boss arena releases (configurable).
  - Anti-dupe ID check (`ReleasePreventDupeID`), anti-Pegomastax theft, Admin Soul Recovery local list + `.sav` export/import.
- **Search & management**: Custom UI with `AND` (`,`) and `NOT` (`!`) context search across name, species, gender, stats, colors, baby/adult, mating readiness.
- **Automation (Terminal, off by default on servers)**: Newborn Auto Trap (NAT), fertilized egg collection & incubation to 99%, unfertilized egg / wool / honey / poop / fertilizer / oil / paste passive generation, optional fuel/Tek power costs.
- **Configurability**: 194+ INI options under `[DinoStorage2]`.

### What makes people love it vs. what Spell Book needs on Day 1
| Feature | Why players love it | Day 1 in Spell Book? |
|---|---|---|
| Fast capture & release without cryo-sickness | Replaces clunky laggy dino barns and frustrating cryo timers | **Yes (Day 1)** |
| Complete lossless dino retention (stats, levels, imprint, colors, name, saddle/equipment, full inventory, age, cuddle, mating cooldown, behaviors, buffs) | Zero fear of losing stats, gear, paint, or breeding progress | **Yes (Day 1)** — keeps full inventory too, not just equipped gear! |
| Crash/restart/disconnect/drop/trade/transfer safety + anti-dupe + Admin Recovery | Players trust it with prized bred lines | **Yes (Day 1)** — atomic write-ahead `SpellVault` + single-use transfer tokens |
| Fast search & filter across hundreds of stored dinos | Late-game tribes store 200-500+ tames | **Yes (Day 1)** — chapter tabs (`ALL/LAND/SKY/SEA/FAV/BABY`), instant `,`/`!` search, hotbar quick-slots `1-9` |
| Modded dino support out of the box | Works with any creature mod without per-mod patches | **Yes (Day 1)** — native `GetDinoData`/`SpawnFromDinoDataEx` + automatic procedural glyph language |
| Plain live-reloadable settings | Tweaking rules, costs, cooldowns, visuals without server restarts | **Yes (Day 1)** — `spell-book.json` reloads live on edit |
| Iconic per-dino rising world glyphs & Spell Book feel | Our original magic identity — every tame feels special when summoned | **Yes (Day 1)** — core pillar of the mod |
| Terminal automation (passive eggs/poop/wool/NAT) | Base lag reduction for huge breeding farms | Optional Phase 2 (not needed for Day 1 portable Spell Book) |

---

## 2. Technical Route in OpenARK (Zero Dev Kit, Live-Reloadable)

### What OpenARK's code additions can do
1. **Ordinary Craftable Item & Engram** (`ark-render/tools/mod/uasset.ts` + `livemods`):
   - `uasset.ts` compiles a tiny data-only `.uasset` + `.mod` (`ark-render/tools/mod/spell-book/`) defining `EngramEntry_SpellBook_C` and `PrimalItem_SpellBook_C` (subclassed from `PrimalItem_Note_C`).
   - Because `EngramEntry_SpellBook_C` is registered in `PrimalGameData.AdditionalEngramBlueprintClasses`, it is a completely ordinary ARK engram — Ask 94's auto-engrams picks it up automatically, and players can craft, hold, drop, trade, and transfer the physical Spell Book across maps.
   - `livemods` also applies live level/point/name overrides from `spell-book.json` (`set_engram_override` + CDO rename), so changing `book_name` in one line updates the item everywhere.
2. **Server Logic & Lossless Storage** (`helpers/ark-contracts/src/spell_book.rs` + `ark-render/crates/livemods/src/spell_book/`):
   - Uses ARK's own `APrimalDinoCharacter::GetDinoData` (`FARKDinoData`) and `APrimalDinoCharacter::SpawnFromDinoDataEx` (both verified in Windows `ShooterGameServer.pdb` and Linux `ShooterGameServer`), supplemented by reflection reads/writes for full inventory items, equipped gear (saddle/helmet/costume/weapon + quality/armor/skins/colors), behavioral toggles, buffs, mating timestamps, sheep wool, and light pet charge.
   - Atomic write-ahead `SpellVault` (`spell-book-vault.json`) tracks `PendingCapture -> Stored -> Casting -> Released` and `InTransfer`. On boot after any crash/restart, `reconcile_after_restart` checks live `DinoID1/DinoID2` in the loaded world so a crash mid-capture or mid-cast can never lose or duplicate a dino.
   - Off by default (`enabled: false` in `SpellBookSettings::default()`).
3. **Client Spell Book UI & 3D World Glyphs** (`ark-render/crates/ark-ui/src/spell_book/` + `ark-render/crates/ark-render/src/spell_book/`):
   - **Spell Book UI**: Pure-Rust `DrawList` lowered to UE4 `FCanvas` — identical in-game and in offline PNG previews (`openark mod ui`).
   - **3D Ground-Rising Glyphs**: Uses `UWorld::LineTraceSingle` to sample the terrain point and surface normal (so glyphs tilt cleanly along hills/ramps, hover in mid-air for flyers, or float in water for swimmers), projects the exact same `ark-ui::spell_book::glyph_draw` 3D geometry through `ViewProjectionMatrix`, spawns/animates a real UE4 `UPointLightComponent` matching the dino's element color (lighting up dark caves, snow, and surroundings), and plays spatial 3D sound via `UGameplayStatics::PlaySoundAtLocation` with cooked vanilla cues.
   - **Live Tweaking Without Restarting**: `spell-book.json` reloads live via `DirWatch` on server and file-mtime check on client. Changing the name, visual direction, glyph colors/size/rise speed/brightness, light radius, sounds, costs, cooldowns, or rules takes effect immediately with zero restart.

### What this route cannot do (honest limits)
- Custom 3D first-person held meshes or custom cooked `.uasset` sound waves / Cascade particle systems require the ARK Dev Kit editor (`UE4Editor-Cmd.exe`). In this route, the held physical item uses the vanilla Note/Book mesh & icon, audio uses vanilla cooked `USoundCue` assets (configurable in `spell-book.json`), and the summoning visuals use our procedural 3D `FCanvas` vector geometry + real UE4 `UPointLightComponent` world lighting.

---

## 3. Visual Directions & Pick

Three separate full-size directions (same 5 dinos: Rex, Dodo, Argentavis, Megalodon, Giganotosaurus; same camera & terrain angles; distinct shape language, book layout, and animation motion):
- **Direction A — Runic Grimoire (OUR PICK)**: Bold carved heraldic emblems + dark scorch-stone underlay + habitat-shaped concentric rune rings (stone pillars, playful dots, wind arcs, tide waves, volcanic fissures) + ground-eruption pillars. Two-page stitched leather & vellum spell book. Best readability across bright snow, pitch-black caves, water, and sky.
- **Direction B — Astral Star-Map**: Full-body twinkling star-node constellations + thin starlight filaments + 3D gimbaled brass astrolabe orbits & compass needles; stars spiral inward and lock. Celestial 2-column card atlas.
- **Direction C — Primal Tek-Relic**: 100% hard-edged angular origami facets + ARK Specimen Implant diamond locks + horizontal rising laser scan-plane (zero curves/circles). Native ARK cyan-teal glass command slate with vertical category rail.

All 3 directions stay available live via `glyph.direction` in `spell-book.json` so Jon can switch or tweak at any time.

---

## 4. On-Page Dino Display, Modded Compatibility & Frame-Time Budget (Ask 96 Safe)

### Verified UE4 Engine Primitives (`ShooterGame.pdb`)
All three on-page creature display options work **automatically for every vanilla, DLC, variant, and modded dino** straight from ARK's own skeletal mesh, materials, color regions, and saddle — with **zero hand-drawn art per species**:
- **`FPreviewScene`** (`56 B`, `FPreviewScene::FPreviewScene`, `AddComponent`, `RemoveComponent`, `SetLightBrightness`): isolated private `PreviewWorld` with a single `UDirectionalLightComponent` — zero main-world terrain, foliage, weather, or multi-actor shadow passes.
- **`USceneCaptureComponent2D`** (`bCaptureEveryFrame = false`, `TextureTarget`, `DesiredTargetSize`, `UpdateContent()`): on-demand capture into a `UTextureRenderTarget2D` (`InitAutoFormat(512, 512, false)`).
- **`APrimalDinoCharacter::SetColorizationData` + `RefreshColorization`**: paints the dino's exact 6 `ColorSetIndices` onto its materials (including modded creatures).
- **`APrimalDinoCharacter::GetSaddleMeshComponents` / `GiveSaddle`**: attaches the dino's real equipped saddle mesh (including modded saddles).

### Modded Dino Compatibility & Honest Edge Cases
| Display Mode | Works for ALL vanilla + modded dinos automatically? | Honest edge case |
|---|---|---|
| **1. Living 3D Creature on Page** | **Yes** — spawns creature's own skeletal mesh + materials + color regions + saddle in `FPreviewScene` | Modded creatures using custom non-skeletal child actors or runtime particle FX need full `APrimalDinoCharacter` preview spawn (still supported via `FPreviewScene::PreviewWorld`) rather than mesh-only spawn; giant bosses/titans scale by bounding-sphere fit so they stay cleanly on the page. |
| **2. Naturalist's Ink & Watercolor Plate** | **Yes** — captures **1 frame** of that same `FPreviewScene`, runs our `stylize_naturalist_ink_plate` Sobel edge-ink + sepia cross-hatch + real-color watercolor wash ONCE per page turn and caches it | Transparent/emissive-only modded creatures (e.g. ghosts/wisps) produce softer ink contours unless boosted by depth/alpha edge detection (we threshold on alpha + luma so silhouettes stay crisp). |
| **3. Carved Hero Glyph that Awakens on Touch** | **Yes** — procedural + hand-tuned vector glyph works for any unknown class name instantly; awakens `FPreviewScene` 3D dino on hover/touch | None — fastest while flipping rapidly through hundreds of dinos. |

### Frame-Time Cost Budget (Closed vs. Open — Ask 96 Compatibility)
- **Book Closed (`0.000 ms`)**: Hard early-out (`PreviewCaptureBudget::decide_frame` returns `Skip` before touching `FPreviewScene`, render target, or UI `DrawList`). Zero GPU captures, zero allocations, zero FPS impact on gameplay.
- **Book Open — Living 3D (`~0.3–0.6 ms` GPU budget, 30 Hz throttled)**: Only 1 skeletal mesh + 1 light in a `512×512` offscreen RT, updated at 30 Hz (or immediately while rotating the turntable). *Note: exact GPU ms on Jon's hardware still needs one live ARK measurement since offline tests cannot run UE4's D3D11 scene renderer.*
- **Book Open — Naturalist's Ink Plate (`~2–4 ms` one-shot CPU on page turn, `0.00 ms/frame` while reading)**: Single capture + cached `512×512` stylized texture; best sustained FPS while reading/comparing stats.
- **Book Open — Hero Glyph Awaken (`~0.1 ms` vector UI while flipping; `~0.3–0.6 ms` only while touching glyph to awaken 3D)**: Best speed when flipping quickly across 500 stored spells.
- **Combat Fast-Cast**: Hotbar quick-cast (`[1]–[5]` or controller quick-wheel) skips opening the book and runs a shorter 0.8 s ground-break cast so combat summons feel immediate rather than waiting on a slow theatrical animation.

# Dino Books Motion (Ask 114)

> **Scope:** Frozen live-mod client shim (`ark-render`) for stock `ShooterGame.exe`. Active Mod Studio 3D/audio/FX preview lives in `openark-blood-studio/`.

Hands, body choreography, species-adaptive discover scenes, safe-in-world camera drift, and layered procedural + real-ARK audio for Dino Books. Built without the ARK Dev Kit; `DinoMotionSettings::default().enabled` is `true` (automatically gated on `spell-book.json`'s `enabled`, which stays `false` by default).

## Interface with Ask 95 (`spell_book`)

Lives in `helpers/ark-contracts/src/dino_motion.rs` so ask 95 and ask 114 stay decoupled:
- `CastShowEvent` (`show_id`, `seed`, `action`, `caster_id`, `caster_pos`, `caster_yaw_deg`, `is_local_player`, `dino_class`, `dino_id`, `dino_radius_uu`, `variant`, `level`, `rune_stage`, `is_shiny`, `book_tier`, `target_pos`, `target_normal`, `radius_uu`, `duration_ms`, `appear_ms`)
- Sync constants: `DEPLOY_APPEAR_MS = 820`, `RECLAIM_VANISH_MS = 760`
- Entry points in `ark-render/crates/ark-render/src/dino_motion/mod.rs`: `on_show(&CastShowEvent)`, `on_discover_progress(show_id, progress_01, paused)`
- Split: Ask 95 draws ground runes; Ask 114 owns hands, body, discover scenes, camera, and sound.

## How Bone Control Works (No Dev Kit Needed)

- Hooks `USkeletalMeshComponent::RefreshBoneTransforms` (`0x02c91bb0`, verified 19-byte zero-branch prologue) and `APlayerCameraManager::UpdateCamera` (`0x02bfa500`, verified 16-byte zero-branch prologue).
- Exits on ONE relaxed atomic load (`is_active()`) when disabled or idle (`0.00 ms` steady cost).
- Supports **both** real ARK survivor skeletons automatically by bone name:
  - Third-person (`human_male_tpv.uasset`, 92 bones: `Cnt_Spine_*`, `Lft_Arm_Clav000_JNT_SKL`, `Lft_Arm_001/002Tear*`, all 5×3 fingers) — armor/gloves/hair follow via `MasterPoseComponent`.
  - First-person (`human_male_fpv.uasset`, 76 bones: `l_shoulder`, `l_arm`, `l_elbow`, `l_wrist1/2`, `l_fingerA..E`, `camera`).
- Honest limits without the Dev Kit:
  - Players **without** OpenARK's client do not see the custom procedural hand bones (they see the world rune/dino spawn/vanish).
  - No custom cooked `.uasset` animations or sounds; instead we layer our 48 kHz stereo synthesized magic audio (`waveOut` sleeping thread, 0% CPU when idle) over ARK's real cooked species `USoundCue`s (`PlaySoundAtLocation`).

## Compositional Hand Grammar (`ark-render/crates/dino-motion/src/hand_grammar.rs`)

- 5 `HandMode` × 10 `GestureForm` × 6 `SpatialPath` × 6 `FingerStyle` × 6 `TimingStyle` × 5 `BodyAttitude` = 54,000 combinations.
- Curated 144-entry maximally spread catalog checked against pairwise 96-D trajectory L2 distance (`>= 1.40`): **TPV 127/144** accepted (`17` failed, accepted min `1.475`, all-144 min `0.576`, all-144 avg `7.627`), **FPV 114/144** accepted (`30` failed, accepted min `1.415`, all-144 min `0.365`, all-144 avg `5.587`), **114/144 passing BOTH TPV and FPV simultaneously**. Hard inter-hand wrist separation clamp (`TPV >= 24.0 cm`, `FPV >= 19.0 cm`), wrist bend `<= 24°`, axial twist `<= 52°` (62% distributed along forearm twist bones in component space).
- `Reclaim` reverses energy vector & polarity; `RuneStage` (`1..=5`), `is_shiny`, and `book_tier` (`1=Metal, 2=Fabricator, 3=Tek`) scale gesture arc, anticipation tremor, flourish, and chord richness.

## Species Discover Scenes & Safe Camera (`ark-render/crates/dino-motion/src/discover.rs`)

- Hand-tuned beats for Rex, Dodo, Argentavis, Giganotosaurus, Wyvern/Griffin/Phoenix, flyers, swimmers, climbers/raptors, and sauropods.
- Automatic trait-driven generator for every other vanilla & unseen modded creature (`size`, `locomotion`, `temperament`, `variant`).
- Hard-bounded camera offsets (`yaw <= 14°`, `pitch <= 8°`, `fov <= 6°`, `offset <= 110 uu`), player-heading-relative, instant breakout on pause/hit/walk.

## Ground-Up Rune-Driven Effects (`ark-render/crates/dino-motion/src/fx_timeline.rs` / `openark-blood-studio/`)

- `sample_species_fx(&CastShowEvent, progress_01) -> SpeciesFxFrame` emits pure data mirrored in `openark-blood-studio/timeline.blood` (never launching the game; verify against real read-only cooked ARK `.uasset` meshes/textures):
  - `rune_build`: the game takes its `pulse` and `spin_rad` for the ground seal's light and turn (`spell_book/seals.rs`); the piece-by-piece reveal weights drive the studio's preview only.
  - `ground_break`: crack radius/depth, uplift, glow RGB, point light intensity/radius/height (UE4 world-local relative to `target_pos`: `+X` forward toward dino, `+Y` right, `+Z` up).
  - `emitters` & `sounds`: verified cooked `/Game/PrimalEarth/...` `UParticleSystem` and `USoundCue` paths (`p_purlovia_groundburst`, `p_chalico_startledust`, `p_thrownseeds`, `eggglow`, `p_forgefire`, `ps_groundimpactlarge`, `p_griffin_land_shockwave`, `p_trope_airexplosion`, `p_argentavis_regen`, `p_tek_placement_beam`, `p_confetti`, etc.).
  - `dino_anim_cue`: species reaction animation hints (e.g. `dodo-startled`, `rex-roar`) paired with `survivor_pose` (survivor mesh-local: `+X` left, `+Y` forward, `+Z` up).

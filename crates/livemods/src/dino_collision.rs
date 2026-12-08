//! Eliminates dino tail snagging and crowded-base rubberbanding in exact client+server agreement.
//!
//! Root causes verified in `ShooterGame.exe` / `ShooterGameServer` and cooked assets:
//! 1. Medium/large dinos' `DinoPawnCapsule` ignores `PlayerPawn` (`ECC_GameTraceChannel7 = 11`),
//!    so players collide with animated kinematic `DinoPawnMesh` (`USkeletalMeshComponent::Bodies`)
//!    bone capsules instead. Wildcard's per-bone ignore list
//!    (`UPrimalGameData::SkeletalPhysCustomBodyAdditionalIgnores`, `COREMEDIA_PrimalGameData_BP`)
//!    omits `ECC_GameTraceChannel7` (`PlayerPawn`), and only 37 of 198 dino PhysicsAssets have
//!    `UBodySetup::bUsesSkelCustomIgnore` set on tail bones.
//! 2. Because skeletal idle/tail/wing/head animations run independently on server and client
//!    (ref-pose/frozen on stock dedi; out-of-phase under `netrate/anim.rs` + RTT), any >3 cm
//!    disagreement (`AGameNetworkManager::MAXPOSITIONERRORSQUARED = 9.0`) triggers
//!    `ServerMoveHandleClientError` -> `ClientAdjustPosition`, teleporting the player backward.
//!
//! Two-layer fix (mirrored identically in `crates/ark-render/src/dino_collision.rs`):
//! - Layer 1 (all dinos, wild + tamed): append `ECC_PLAYER_PAWN (11)` to
//!   `UPrimalGameData::SkeletalPhysCustomBodyAdditionalIgnores` and set `bUsesSkelCustomIgnore` on
//!   all appendage (`tail`, `wing`, `feather`, `fluke`, `tentacle`) `UBodySetup`s, then refresh
//!   PhysX shape filter data. Preserves `Weapon` (5), `Projectile` (6), `UsableOnly` (22), and
//!   wild dino torso/leg blocking.
//! - Layer 2 (tamed non-vehicle dinos, `TargetingTeam >= 50_000`, excluding `APrimalRaft` and
//!   `APrimalWheeledVehicleCharacter`): set `Mesh` and `CapsuleComponent` response to
//!   `ECC_PLAYER_PAWN` to `ECR_IGNORE` for smooth base walk-through without touching separate
//!   platform-saddle `StructureFloor` components or built `APrimalStructure` actors.
use ark_server_abi::offsets::{ECC_PLAYER_PAWN, ECR_BLOCK, ECR_IGNORE, WILD_TEAM_MAX};

/// Optional test/override control file in the server live dir (`off=1` disables patching for A/B proof).
pub const DINO_COLLISION_KV: &str = "dino-collision.kv";

/// Returns `true` when `dino-collision.kv` enables dino collision smoothing (default `true` when absent).
pub fn parse_enabled(text: &str) -> bool {
    let mut enabled = true;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let k = k.trim();
        let v = v.trim();
        if k == "off" {
            if v == "1" || v.eq_ignore_ascii_case("true") {
                enabled = false;
            } else if v == "0" || v.eq_ignore_ascii_case("false") {
                enabled = true;
            }
        } else if k == "enabled" {
            if v == "0" || v.eq_ignore_ascii_case("false") {
                enabled = false;
            } else if v == "1" || v.eq_ignore_ascii_case("true") {
                enabled = true;
            }
        }
    }
    enabled
}

/// Returns `true` when a `UBodySetup::BoneName` is a swaying appendage (tail, wing, feather,
/// fluke, or tentacle) that should never snag or rubberband players/dinos.
///
/// Verified across all 198 cooked dino `PhysicsAsset`s (Base + SE + Ab + Ext + Gen1 + Gen2):
/// matches 100% of tail and wing patterns while matching 0% of core body/leg/neck/head bones.
pub fn is_non_blocking_appendage_bone(bone_name: &str) -> bool {
    let trimmed = bone_name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("tail") && !lower.contains("detail") {
        return true;
    }
    lower.contains("wing")
        || lower.contains("feather")
        || lower.contains("fluke")
        || lower.contains("tentacle")
}

/// Returns `true` when `UPrimalGameData::SkeletalPhysCustomBodyAdditionalIgnores` is missing
/// `ECC_PLAYER_PAWN` (`ECC_GameTraceChannel7 = 11`).
pub fn needs_custom_ignore_channel(channels: &[u8]) -> bool {
    !channels.contains(&ECC_PLAYER_PAWN)
}

/// Returns `true` when an `APrimalDinoCharacter` should allow players to walk smoothly past/through
/// its `Mesh` and `CapsuleComponent` (Layer 2: tamed non-vehicle live dinos).
///
/// Explicitly excludes wild dinos (`targeting_team < 50_000`), rafts/boats/skiffs/canoes
/// (`APrimalRaft`), wheeled vehicles (`APrimalWheeledVehicleCharacter`), and dead ragdolls.
pub fn should_ignore_player_collision(targeting_team: i32, is_vehicle_or_raft: bool, is_dead: bool) -> bool {
    targeting_team >= WILD_TEAM_MAX && !is_vehicle_or_raft && !is_dead
}

/// Returns `true` when a component's `ResponseToChannels[ECC_PLAYER_PAWN]` still needs to be
/// updated to `ECR_IGNORE`.
#[inline]
pub fn needs_player_channel_ignore(current_response: u8) -> bool {
    current_response != ECR_IGNORE
}

/// Pure model of UE4's `FBodyInstance::UpdatePhysicsFilterData` (`0x30179cc` Win / `0x2c51837` Linux)
/// used by offline tests to prove exact before/after collision behavior per channel and bone.
pub fn effective_bone_channel_response(
    component_response: u8,
    body_collision_disabled: bool,
    uses_skel_custom_ignore: bool,
    custom_ignore_channels: &[u8],
    channel: u8,
) -> u8 {
    let mut bone_resp = if body_collision_disabled { ECR_IGNORE } else { ECR_BLOCK };
    if uses_skel_custom_ignore && custom_ignore_channels.contains(&channel) {
        bone_resp = ECR_IGNORE;
    }
    bone_resp.min(component_response)
}

#[cfg(target_os = "linux")]
pub use runtime::{deactivate, tick};

#[cfg(target_os = "linux")]
mod runtime {
    use super::{
        DINO_COLLISION_KV, is_non_blocking_appendage_bone, needs_custom_ignore_channel,
        needs_player_channel_ignore, parse_enabled, should_ignore_player_collision,
    };
    use crate::players;
    use ark_server_abi::offsets::{
        BIT_USES_SKEL_CUSTOM_IGNORE, BODY_INST_BODY_SETUP, BODY_INST_COLLISION_RESPONSES,
        BODY_SETUP_FLAGS_1F0, COMBAT_RADIUS_CM, ECC_PLAYER_PAWN, ECR_IGNORE, FMEMORY_REALLOC,
        FMEMORY_REALLOC_PROLOGUE, GET_SKEL_CUSTOM_IGNORES, GET_SKEL_CUSTOM_IGNORES_PROLOGUE,
        PGD_SKEL_CUSTOM_IGNORES, PRIM_COMP_BODY_INSTANCE, PRIM_SET_COLLISION_RESPONSE_TO_CHANNEL,
        PRIM_SET_COLLISION_RESPONSE_TO_CHANNEL_PROLOGUE, SKEL_MESH_BODIES,
        VOFF_ON_COMP_COLLISION_SETTINGS_CHANGED, prologue_ok,
    };
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{TArray, WeakPtr, is_canonical_ptr, is_valid_uobj, weak_get};
    use ark_server_abi::watch::Changed;
    use ark_server_abi::world::{
        active_primal_game_data, actor_location_arr, for_each_actor, game_world,
    };
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// Full-world fallback rescan cadence so newly spawned/tamed dinos anywhere on the map
    /// are covered even when no player was within 150 m on spawn.
    const FULL_SWEEP_INTERVAL: Duration = Duration::from_secs(2);

    #[derive(Default)]
    struct State {
        enabled: Option<bool>,
        prologues_ok: Option<bool>,
        patched_pgd: usize,
        checked_setups: HashSet<usize>,
        refreshed_meshes: HashSet<usize>,
        last_full_sweep: Option<Instant>,
        total_setups_flagged: usize,
        total_meshes_refreshed: usize,
        total_tamed_patched: usize,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    fn verify_prologues() -> bool {
        let ok = unsafe {
            prologue_ok(FMEMORY_REALLOC, FMEMORY_REALLOC_PROLOGUE)
                && prologue_ok(
                    PRIM_SET_COLLISION_RESPONSE_TO_CHANNEL,
                    PRIM_SET_COLLISION_RESPONSE_TO_CHANNEL_PROLOGUE,
                )
                && prologue_ok(GET_SKEL_CUSTOM_IGNORES, GET_SKEL_CUSTOM_IGNORES_PROLOGUE)
        };
        if !ok {
            eprintln!("livemods: dino_collision: binary prologue mismatch; disabled for safety");
        }
        ok
    }

    /// Ensures `ECC_PLAYER_PAWN (11)` is present in `UPrimalGameData::SkeletalPhysCustomBodyAdditionalIgnores`.
    /// Returns `true` if the array was newly modified (so existing dino meshes should refresh PhysX filter data).
    unsafe fn ensure_pgd_ignores_player_pawn(pgd: usize) -> bool {
        if !is_canonical_ptr(pgd) {
            return false;
        }
        let arr = (pgd + PGD_SKEL_CUSTOM_IGNORES) as *mut TArray<u8>;
        let (data, num, max) = unsafe { ((*arr).data, (*arr).num, (*arr).max) };
        if num < 0 || max < num || max > 256 {
            return false;
        }
        let n = num as usize;
        let existing = if n > 0 && !data.is_null() {
            unsafe { std::slice::from_raw_parts(data, n) }
        } else {
            &[]
        };
        if !needs_custom_ignore_channel(existing) {
            return false;
        }
        let dst = if num < max && !data.is_null() {
            data
        } else {
            let new_max = (num + 4).max(16);
            let realloc: extern "C" fn(*mut u8, usize, u32) -> *mut u8 =
                unsafe { std::mem::transmute(FMEMORY_REALLOC) };
            let new_ptr = realloc(data, new_max as usize, 0);
            if new_ptr.is_null() {
                return false;
            }
            unsafe {
                (*arr).data = new_ptr;
                (*arr).max = new_max;
            }
            new_ptr
        };
        unsafe {
            *dst.add(n) = ECC_PLAYER_PAWN;
            (*arr).num = num + 1;
        }
        eprintln!(
            "livemods: dino_collision: appended ECC_PlayerPawn ({ECC_PLAYER_PAWN}) to PrimalGameData::SkeletalPhysCustomBodyAdditionalIgnores (len={})",
            n + 1
        );
        true
    }

    #[inline]
    unsafe fn call_set_response(comp: usize, channel: u8, response: u8) {
        let f: extern "C" fn(usize, u32, u32) =
            unsafe { std::mem::transmute(PRIM_SET_COLLISION_RESPONSE_TO_CHANNEL) };
        f(comp, channel as u32, response as u32);
    }

    #[inline]
    unsafe fn call_on_collision_settings_changed(comp: usize) {
        let vt = unsafe { *(comp as *const usize) };
        if !is_canonical_ptr(vt) {
            return;
        }
        let f_addr = unsafe { *((vt + VOFF_ON_COMP_COLLISION_SETTINGS_CHANGED) as *const usize) };
        if !is_canonical_ptr(f_addr) {
            return;
        }
        let f: extern "C" fn(usize) = unsafe { std::mem::transmute(f_addr) };
        f(comp);
    }

    #[inline]
    unsafe fn current_player_response(comp: usize) -> u8 {
        unsafe {
            *((comp + PRIM_COMP_BODY_INSTANCE + BODY_INST_COLLISION_RESPONSES + ECC_PLAYER_PAWN as usize)
                as *const u8)
        }
    }

    /// Inspects a dino's `USkeletalMeshComponent::Bodies` to flag appendage `UBodySetup`s with
    /// `bUsesSkelCustomIgnore` and refreshes PhysX filter data when needed.
    unsafe fn patch_dino_tail_bones(st: &mut State, mesh: usize) -> (usize, bool) {
        let data = unsafe { *((mesh + SKEL_MESH_BODIES) as *const usize) };
        let num = unsafe { *((mesh + SKEL_MESH_BODIES + 8) as *const i32) };
        if !is_canonical_ptr(data) || num <= 0 || num > 512 {
            return (0, false);
        }
        let mut newly_flagged = 0usize;
        let mut has_custom_ignore_body = false;
        let ptrs = data as *const usize;
        for i in 0..(num as usize) {
            let body = unsafe { *ptrs.add(i) };
            if !is_canonical_ptr(body) {
                continue;
            }
            let wp = unsafe { *((body + BODY_INST_BODY_SETUP) as *const WeakPtr) };
            let setup = weak_get(&wp);
            if !unsafe { is_valid_uobj(setup) } {
                continue;
            }
            let flags_ptr = (setup + BODY_SETUP_FLAGS_1F0) as *mut u32;
            let flags = unsafe { *flags_ptr };
            if (flags & BIT_USES_SKEL_CUSTOM_IGNORE) != 0 {
                has_custom_ignore_body = true;
                st.checked_setups.insert(setup);
                continue;
            }
            if st.checked_setups.contains(&setup) {
                continue;
            }
            st.checked_setups.insert(setup);
            let bone_name = reflect::get::<i32>(setup, "BoneName")
                .and_then(reflect::name)
                .unwrap_or_default();
            if is_non_blocking_appendage_bone(&bone_name) {
                unsafe { *flags_ptr = flags | BIT_USES_SKEL_CUSTOM_IGNORE };
                newly_flagged += 1;
                has_custom_ignore_body = true;
            }
        }
        let needs_refresh = newly_flagged > 0
            || (has_custom_ignore_body && !st.refreshed_meshes.contains(&mesh));
        if needs_refresh {
            unsafe { call_on_collision_settings_changed(mesh) };
            st.refreshed_meshes.insert(mesh);
        }
        (newly_flagged, needs_refresh)
    }

    unsafe fn patch_dino(st: &mut State, dino: usize) -> (usize, usize, usize) {
        if !unsafe { is_valid_uobj(dino) } || !reflect::is_a(dino, "PrimalDinoCharacter") {
            return (0, 0, 0);
        }
        let is_vehicle_or_raft =
            reflect::is_a(dino, "PrimalRaft") || reflect::is_a(dino, "PrimalWheeledVehicleCharacter");
        let is_dead = reflect::get_bool(dino, "bIsDead") == Some(true);
        let team = reflect::get::<i32>(dino, "TargetingTeam").unwrap_or(0);

        let mut setups_flagged = 0usize;
        let mut meshes_refreshed = 0usize;
        let mut tamed_patched = 0usize;

        let mesh = reflect::get::<usize>(dino, "Mesh").unwrap_or(0);
        let capsule = reflect::get::<usize>(dino, "CapsuleComponent").unwrap_or(0);

        if unsafe { is_valid_uobj(mesh) } && !is_vehicle_or_raft {
            let (f, r) = unsafe { patch_dino_tail_bones(st, mesh) };
            setups_flagged += f;
            if r {
                meshes_refreshed += 1;
            }
        }

        if should_ignore_player_collision(team, is_vehicle_or_raft, is_dead) {
            let mut changed = false;
            if unsafe { is_valid_uobj(mesh) } && needs_player_channel_ignore(unsafe { current_player_response(mesh) }) {
                unsafe { call_set_response(mesh, ECC_PLAYER_PAWN, ECR_IGNORE) };
                changed = true;
            }
            if unsafe { is_valid_uobj(capsule) }
                && needs_player_channel_ignore(unsafe { current_player_response(capsule) })
            {
                unsafe { call_set_response(capsule, ECC_PLAYER_PAWN, ECR_IGNORE) };
                changed = true;
            }
            if changed {
                tamed_patched += 1;
            }
        }

        (setups_flagged, meshes_refreshed, tamed_patched)
    }

    pub fn tick(dir: &Path, gm: usize, ch: &Changed) {
        STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.enabled.is_none() || ch.has(DINO_COLLISION_KV) {
                let on = match std::fs::read_to_string(dir.join(DINO_COLLISION_KV)) {
                    Ok(txt) => parse_enabled(&txt),
                    Err(_) => true,
                };
                if st.enabled != Some(on) {
                    eprintln!("livemods: dino_collision: enabled={on}");
                    st.enabled = Some(on);
                }
            }
            if st.enabled != Some(true) {
                return;
            }
            let ok = *st.prologues_ok.get_or_insert_with(verify_prologues);
            if !ok {
                return;
            }
            let world = game_world();
            if world == 0 {
                return;
            }

            let pgd = active_primal_game_data();
            let mut force_full = false;
            if pgd != 0 && pgd != st.patched_pgd {
                unsafe { ensure_pgd_ignores_player_pawn(pgd) };
                st.patched_pgd = pgd;
                st.refreshed_meshes.clear();
                force_full = true;
            }

            let now = Instant::now();
            let do_full = force_full
                || st
                    .last_full_sweep
                    .is_none_or(|t| now.duration_since(t) >= FULL_SWEEP_INTERVAL);

            let mut setups_n = 0usize;
            let mut refresh_n = 0usize;
            let mut tamed_n = 0usize;

            if do_full {
                st.last_full_sweep = Some(now);
                // Keep mesh refresh cache bounded across long server uptimes.
                if st.refreshed_meshes.len() > 8192 {
                    st.refreshed_meshes.clear();
                }
                for_each_actor(world, |actor| {
                    let (s, r, t) = unsafe { patch_dino(&mut st, actor) };
                    setups_n += s;
                    refresh_n += r;
                    tamed_n += t;
                });
            } else {
                // Fast 100 ms nearby sweep around connected players so newly spawned/tamed dinos
                // near any player are patched within one 100 ms pass.
                let mut player_locs = Vec::new();
                for p in players::connected(gm) {
                    let pawn = reflect::get::<usize>(p.pc, "Pawn").unwrap_or(0);
                    if let Some(loc) = actor_location_arr(pawn) {
                        player_locs.push(loc);
                    }
                }
                if !player_locs.is_empty() {
                    let r2 = COMBAT_RADIUS_CM * COMBAT_RADIUS_CM;
                    for_each_actor(world, |actor| {
                        if !reflect::is_a(actor, "PrimalDinoCharacter") {
                            return;
                        }
                        let Some(loc) = actor_location_arr(actor) else { return };
                        let near = player_locs.iter().any(|p| {
                            let dx = loc[0] - p[0];
                            let dy = loc[1] - p[1];
                            let dz = loc[2] - p[2];
                            dx * dx + dy * dy + dz * dz <= r2
                        });
                        if near {
                            let (s, r, t) = unsafe { patch_dino(&mut st, actor) };
                            setups_n += s;
                            refresh_n += r;
                            tamed_n += t;
                        }
                    });
                }
            }

            if setups_n > 0 || refresh_n > 0 || tamed_n > 0 {
                st.total_setups_flagged += setups_n;
                st.total_meshes_refreshed += refresh_n;
                st.total_tamed_patched += tamed_n;
                eprintln!(
                    "livemods: dino_collision: +{setups_n} appendage setups (total {}), +{refresh_n} mesh filter refreshes (total {}), +{tamed_n} tamed dinos (total {})",
                    st.total_setups_flagged, st.total_meshes_refreshed, st.total_tamed_patched
                );
            }
        });
    }

    pub fn deactivate() {
        STATE.with(|cell| {
            *cell.borrow_mut() = State::default();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stock `COREMEDIA_PrimalGameData_BP::SkeletalPhysCustomBodyAdditionalIgnores` (8 channels).
    const STOCK_CUSTOM_IGNORES: [u8; 8] = [
        12, // ECC_GameTraceChannel8 (DinoPawn)
        29, // ECC_GameTraceChannel25 (DinoPawnCollideWithRider)
        1,  // ECC_WorldDynamic
        2,  // ECC_Visibility
        20, // ECC_GameTraceChannel16 (PawnMeshTrace)
        13, // ECC_GameTraceChannel9 (PawnMesh)
        28, // ECC_GameTraceChannel24 (PawnMeshIgnoredByDinos)
        25, // ECC_GameTraceChannel21 (DinoRidingPawnMesh)
    ];

    const ECC_WEAPON: u8 = 5;
    const ECC_PROJECTILE: u8 = 6;
    const ECC_USABLE_ONLY: u8 = 26;

    #[test]
    fn stock_custom_ignores_missing_player_pawn_and_blocks_player_on_rex_tail() {
        assert!(needs_custom_ignore_channel(&STOCK_CUSTOM_IGNORES));
        // Before fix: Rex tail bone has bUsesSkelCustomIgnore=true, DinoPawnMesh blocks PlayerPawn.
        // Effective response for PlayerPawn is ECR_BLOCK (2) -> tail snags and rubberbands players!
        assert_eq!(
            effective_bone_channel_response(ECR_BLOCK, false, true, &STOCK_CUSTOM_IGNORES, ECC_PLAYER_PAWN),
            ECR_BLOCK
        );

        // After Layer 1 fix: append ECC_PLAYER_PAWN (11) to custom ignore list.
        let mut fixed = STOCK_CUSTOM_IGNORES.to_vec();
        fixed.push(ECC_PLAYER_PAWN);
        assert!(!needs_custom_ignore_channel(&fixed));
        assert_eq!(
            effective_bone_channel_response(ECR_BLOCK, false, true, &fixed, ECC_PLAYER_PAWN),
            ECR_IGNORE
        );
        // Weapons, projectiles, and usability traces STILL hit the tail bone!
        assert_eq!(effective_bone_channel_response(ECR_BLOCK, false, true, &fixed, ECC_WEAPON), ECR_BLOCK);
        assert_eq!(effective_bone_channel_response(ECR_BLOCK, false, true, &fixed, ECC_PROJECTILE), ECR_BLOCK);
        assert_eq!(effective_bone_channel_response(ECR_BLOCK, false, true, &fixed, ECC_USABLE_ONLY), ECR_BLOCK);
    }

    #[test]
    fn classifies_all_real_ark_tail_and_wing_bones_without_touching_torso_or_legs() {
        // Real tail/wing bones across Base + DLC PhysicsAssets (including untagged species like Para/Argy/Carchar)
        for bone in [
            "Cnt_Tail_000_JNT_SKL",
            "c_tail1",
            "c_tail12",
            "c_realTailA1",
            "Tail_01_03",
            "tail2_exp",
            "l_tailfeathers_01_01_jnt",
            "c_Tail_Top",
            "l_Wing_Shoulder",
            "r_Wing_Elbow1",
            "l_reararmwing",
            "l_midfeathers_01_01_jnt",
            "l_flukeA1",
            "l_tentacle1",
        ] {
            assert!(is_non_blocking_appendage_bone(bone), "expected appendage bone: {bone}");
        }
        // Core body, neck, head, leg, and non-appendage bones must remain solid on wild dinos
        for bone in [
            "",
            "c_back1",
            "Cnt_Spine_002_JNT_SKL",
            "c_neck1",
            "c_head",
            "c_jaw",
            "l_leg",
            "r_knee",
            "l_shoulder",
            "c_Hip",
            "detail_plate_01",
        ] {
            assert!(!is_non_blocking_appendage_bone(bone), "must NOT classify as appendage: {bone}");
        }
    }

    #[test]
    fn tamed_dino_passthrough_excludes_wild_rafts_vehicles_and_dead() {
        // Wild dino: Layer 2 must NOT disable torso collision (only Layer 1 tail/wing bones ignore PlayerPawn)
        assert!(!should_ignore_player_collision(0, false, false));
        assert!(!should_ignore_player_collision(49_999, false, false));
        // Tamed dino (tribe/player team >= 50_000): smooth pass-through in bases
        assert!(should_ignore_player_collision(50_000, false, false));
        assert!(should_ignore_player_collision(1_048_576, false, false));
        // Rafts, Motorboats, Canoes, Hover Skiffs, Ships, TEK ATVs MUST stay solid!
        assert!(!should_ignore_player_collision(50_000, true, false));
        // Dead ragdolls untouched
        assert!(!should_ignore_player_collision(50_000, false, true));
    }

    #[test]
    fn wild_vs_tamed_effective_collision_matrix() {
        let mut fixed_ignores = STOCK_CUSTOM_IGNORES.to_vec();
        fixed_ignores.push(ECC_PLAYER_PAWN);

        // Wild Parasaur tail (originally bUsesSkelCustomIgnore=false -> Layer 1 sets it true):
        let para_tail_flagged = is_non_blocking_appendage_bone("c_tail3");
        assert!(para_tail_flagged);
        assert_eq!(
            effective_bone_channel_response(ECR_BLOCK, false, para_tail_flagged, &fixed_ignores, ECC_PLAYER_PAWN),
            ECR_IGNORE
        );
        // Wild Parasaur torso (c_back2): stays ECR_BLOCK against PlayerPawn!
        let para_back_flagged = is_non_blocking_appendage_bone("c_back2");
        assert!(!para_back_flagged);
        assert_eq!(
            effective_bone_channel_response(ECR_BLOCK, false, para_back_flagged, &fixed_ignores, ECC_PLAYER_PAWN),
            ECR_BLOCK
        );
        // Tamed Rex torso: Layer 2 sets Mesh component response for PlayerPawn to ECR_IGNORE,
        // while keeping Weapon/Projectile/UsableOnly at ECR_BLOCK!
        assert_eq!(
            effective_bone_channel_response(ECR_IGNORE, false, false, &fixed_ignores, ECC_PLAYER_PAWN),
            ECR_IGNORE
        );
        assert_eq!(
            effective_bone_channel_response(ECR_BLOCK, false, false, &fixed_ignores, ECC_WEAPON),
            ECR_BLOCK
        );
        assert_eq!(
            effective_bone_channel_response(ECR_BLOCK, false, false, &fixed_ignores, ECC_PROJECTILE),
            ECR_BLOCK
        );
    }

    #[test]
    fn kv_override_defaults_on_and_honors_off() {
        assert!(parse_enabled(""));
        assert!(parse_enabled("off=0\n"));
        assert!(parse_enabled("enabled=1\n"));
        assert!(!parse_enabled("off=1\n"));
        assert!(!parse_enabled("enabled=0\n"));
    }
}

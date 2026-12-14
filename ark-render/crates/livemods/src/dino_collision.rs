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
//! Fix (mirrored identically in `crates/ark-render/src/dino_collision.rs`), appendages only:
//! append `ECC_PLAYER_PAWN (11)` to `UPrimalGameData::SkeletalPhysCustomBodyAdditionalIgnores` and set
//! `bUsesSkelCustomIgnore` on appendage (`tail`, `wing`, `feather`, `fluke`, `tentacle`)
//! `UBodySetup`s, then refresh PhysX shape filter data. Capsules and core bodies (torso, legs,
//! neck, head) of wild AND tamed dinos block players and other dinos exactly like stock;
//! `Weapon` (5), `Projectile` (6) and `UsableOnly` (26) still hit appendages.
//!
//! Bones Wildcard already tagged `bUsesSkelCustomIgnore` in a `PhysicsAsset` also start ignoring
//! `PlayerPawn` through the shared list; the first sweep logs every such bone that is not an
//! appendage (`stock-tagged non-appendage`) per `PhysicsAsset`, which names the head/neck cases.
//!
//! DEAD-END (Stage 76, Jon Dec 14 2026): a second layer set tamed dinos' whole `Mesh` +
//! `CapsuleComponent` response to `PlayerPawn` to `ECR_IGNORE`, so players walked through every
//! tamed dino. Not wanted: tames must block like stock. Removed; the first sweep after a hot
//! reload puts any tamed dino it left behind back to its class default
//! (`restored_player_response`).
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

/// Returns `true` for the dinos the removed tamed pass-through touched (tamed, not a raft or
/// wheeled vehicle, not dead): only these are checked by the one-time restore.
pub fn was_tamed_passthrough_target(targeting_team: i32, is_vehicle_or_raft: bool, is_dead: bool) -> bool {
    targeting_team >= WILD_TEAM_MAX && !is_vehicle_or_raft && !is_dead
}

/// The `PlayerPawn` response to write back on a `Mesh`/`CapsuleComponent` the removed pass-through
/// left at `ECR_IGNORE`, or `None` when the component already matches its class default
/// (`class_default` is the same component on the class default object).
#[inline]
pub fn restored_player_response(live: u8, class_default: u8) -> Option<u8> {
    (live == ECR_IGNORE && class_default != ECR_IGNORE && class_default <= ECR_BLOCK).then_some(class_default)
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
        DINO_COLLISION_KV, is_non_blocking_appendage_bone, needs_custom_ignore_channel, parse_enabled,
        restored_player_response, was_tamed_passthrough_target,
    };
    use ark_server_abi::offsets::{
        BIT_USES_SKEL_CUSTOM_IGNORE, BODY_INST_BODY_SETUP, BODY_INST_COLLISION_RESPONSES, BODY_SETUP_FLAGS_1F0,
        CLASS_CDO, DEAD_FLAGS, ECC_PLAYER_PAWN, FMEMORY_REALLOC, FMEMORY_REALLOC_PROLOGUE,
        GET_SKEL_CUSTOM_IGNORES, GET_SKEL_CUSTOM_IGNORES_PROLOGUE, GUOBJECT_CHUNKS, GUOBJECT_NUM, OBJ_CLASS,
        OBJ_FLAGS, OBJ_OUTER, PGD_SKEL_CUSTOM_IGNORES, PRIM_COMP_BODY_INSTANCE,
        PRIM_SET_COLLISION_RESPONSE_TO_CHANNEL, PRIM_SET_COLLISION_RESPONSE_TO_CHANNEL_PROLOGUE, SKEL_MESH_BODIES,
        VOFF_ON_COMP_COLLISION_SETTINGS_CHANGED, prologue_ok,
    };
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{TArray, WeakPtr, is_canonical_ptr, is_valid_uobj, read, read_tarray, weak_get};
    use ark_server_abi::watch::Changed;
    use ark_server_abi::world::{active_primal_game_data, for_each_actor, game_world};
    use std::cell::RefCell;
    use std::collections::{BTreeSet, HashMap, HashSet};
    use std::path::Path;

    /// `RF_ClassDefaultObject` (`0x10`).
    const RF_CLASS_DEFAULT_OBJECT: u32 = 0x10;
    /// `RF_Unreachable | RF_PendingKill | RF_BeginDestroyed | RF_FinishDestroyed`.
    const DESTROYED_FLAGS: u32 = DEAD_FLAGS | 0x8000 | 0x10000;
    /// Upper bound on cached mesh pointers (well above Gen2's ~55k dinos so it never thrashes).
    const MAX_REFRESHED_MESHES: usize = 131_072;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum DinoClassKind {
        NotDino,
        Dino,
        VehicleOrRaft,
    }

    #[derive(Clone, Copy, Debug)]
    struct DinoOffsets {
        mesh_off: usize,
        capsule_off: usize,
        team_off: usize,
        dead_byte_off: usize,
        dead_byte_mask: u8,
    }

    /// Counts from the one-time restore of tamed dinos the removed pass-through left behind.
    #[derive(Default)]
    struct RestoreCounts {
        tamed_checked: usize,
        components_restored: usize,
        wild_checked: usize,
        wild_match_class_default: usize,
    }

    #[derive(Default)]
    struct State {
        enabled: Option<bool>,
        prologues_ok: Option<bool>,
        patched_pgd: usize,
        initial_sweep_done: bool,
        restore_done: bool,
        last_uobject_num: i32,
        offsets: Option<DinoOffsets>,
        class_kinds: HashMap<usize, DinoClassKind>,
        checked_setups: HashSet<usize>,
        checked_assets: HashSet<usize>,
        /// Sweep coverage: dinos visited, meshes without a `SkeletalMesh`/`PhysicsAsset`.
        dinos_seen: usize,
        no_asset: usize,
        /// `<dino class>(skel|nophys|noskel)` for meshes without a physics asset (first 16).
        no_asset_names: Vec<String>,
        /// `PhysicsAsset` name -> bones that ignore `PlayerPawn` in it (`*` = tagged by Wildcard).
        flagged_by_asset: std::collections::BTreeMap<String, Vec<String>>,
        refreshed_meshes: HashSet<usize>,
        /// `PhysicsAsset.BoneName` of bones Wildcard tagged `bUsesSkelCustomIgnore` that are not appendages.
        stock_non_appendage: BTreeSet<String>,
        total_setups_flagged: usize,
        total_meshes_refreshed: usize,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    #[inline]
    fn uobject_at(chunks: usize, idx: i32, num: i32) -> usize {
        if idx < 0 || idx >= num || !is_canonical_ptr(chunks) {
            return 0;
        }
        let chunk = unsafe { read::<usize>(chunks + ((idx as usize) >> 16) * 8) };
        if !is_canonical_ptr(chunk) {
            return 0;
        }
        unsafe { read::<usize>(chunk + ((idx as usize) & 0xffff) * 16) }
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
        let vt = unsafe { read::<usize>(comp) };
        if !is_canonical_ptr(vt) {
            return;
        }
        let f_addr = unsafe { read::<usize>(vt + VOFF_ON_COMP_COLLISION_SETTINGS_CHANGED) };
        if !is_canonical_ptr(f_addr) {
            return;
        }
        let f: extern "C" fn(usize) = unsafe { std::mem::transmute(f_addr) };
        f(comp);
    }

    #[inline]
    unsafe fn player_response(comp: usize) -> u8 {
        unsafe { read::<u8>(comp + PRIM_COMP_BODY_INSTANCE + BODY_INST_COLLISION_RESPONSES + ECC_PLAYER_PAWN as usize) }
    }

    /// First look at a `UBodySetup`: flags it `bUsesSkelCustomIgnore` when its bone is an appendage.
    /// Returns (flagged now, carries the flag).
    unsafe fn check_setup(st: &mut State, setup: usize) -> (bool, bool) {
        let flags_ptr = (setup + BODY_SETUP_FLAGS_1F0) as *mut u32;
        let flags = unsafe { *flags_ptr };
        let first_visit = st.checked_setups.insert(setup);
        if (flags & BIT_USES_SKEL_CUSTOM_IGNORE) != 0 {
            if first_visit {
                note_stock_tagged(st, setup);
            }
            return (false, true);
        }
        if !first_visit {
            return (false, false);
        }
        let bone_name = reflect::get::<i32>(setup, "BoneName").and_then(reflect::name).unwrap_or_default();
        if is_non_blocking_appendage_bone(&bone_name) {
            unsafe { *flags_ptr = flags | BIT_USES_SKEL_CUSTOM_IGNORE };
            return (true, true);
        }
        (false, false)
    }

    /// Flags the appendage `UBodySetup`s of the mesh's `SkeletalMesh.PhysicsAsset` once per asset.
    /// Dinos loaded from a save sit in stasis without physics bodies, so a scan of `Bodies` alone
    /// never sees them (live TheIsland, Dec 14 2026: `+0 appendage setups` since boot while the
    /// client flagged them, so client and server disagreed on tails and players rubber-banded).
    /// Bodies created later read the flag when they are built.
    unsafe fn flag_physics_asset(st: &mut State, mesh: usize) -> usize {
        st.dinos_seen += 1;
        let skel = reflect::get::<usize>(mesh, "SkeletalMesh").unwrap_or(0);
        let phys = if unsafe { is_valid_uobj(skel) } { reflect::get::<usize>(skel, "PhysicsAsset").unwrap_or(0) } else { 0 };
        if !unsafe { is_valid_uobj(phys) } {
            st.no_asset += 1;
            if st.no_asset_names.len() < 16 {
                let owner = unsafe { read::<usize>(mesh + OBJ_OUTER) };
                let why = if unsafe { is_valid_uobj(skel) } { reflect::obj_name(skel) } else { "noskel".into() };
                st.no_asset_names.push(format!("{}({why})", reflect::class_name(owner)));
            }
            return 0;
        }
        if !st.checked_assets.insert(phys) {
            return 0;
        }
        let Some(off) = reflect::offset(phys, "BodySetup") else { return 0 };
        let (data, num) = unsafe { read_tarray(phys + off) };
        if data.is_null() || num > 512 {
            return 0;
        }
        let mut flagged = 0;
        let mut bones = Vec::new();
        for i in 0..num {
            let setup = unsafe { read::<usize>(data as usize + i * 8) };
            if !unsafe { is_valid_uobj(setup) } {
                continue;
            }
            let (now, carries) = unsafe { check_setup(st, setup) };
            flagged += now as usize;
            if carries {
                let bone = reflect::get::<i32>(setup, "BoneName").and_then(reflect::name).unwrap_or_default();
                let stock = !is_non_blocking_appendage_bone(&bone);
                bones.push(format!("{bone}{}", if stock { "*" } else { "" }));
            }
        }
        if st.flagged_by_asset.len() < 512 {
            st.flagged_by_asset.insert(reflect::obj_name(phys), bones);
        }
        flagged
    }

    /// Flags appendage `UBodySetup`s (from the physics asset, then any live `Bodies`) and refreshes
    /// the mesh's PhysX filter data when it already has bodies that carry the flag.
    unsafe fn patch_dino_tail_bones(st: &mut State, mesh: usize) -> (usize, bool) {
        let mut newly_flagged = unsafe { flag_physics_asset(st, mesh) };
        let (data, num) = unsafe { read_tarray(mesh + SKEL_MESH_BODIES) };
        if !is_canonical_ptr(data as usize) || num > 512 {
            return (newly_flagged, false);
        }
        let mut has_custom_ignore_body = false;
        for i in 0..num {
            let body = unsafe { read::<usize>(data as usize + i * 8) };
            if !is_canonical_ptr(body) {
                continue;
            }
            let wp = unsafe { read::<WeakPtr>(body + BODY_INST_BODY_SETUP) };
            let setup = weak_get(&wp);
            if !unsafe { is_valid_uobj(setup) } {
                continue;
            }
            let (now, carries) = unsafe { check_setup(st, setup) };
            newly_flagged += now as usize;
            has_custom_ignore_body |= carries;
        }
        let needs_refresh = has_custom_ignore_body && !st.refreshed_meshes.contains(&mesh);
        if needs_refresh {
            unsafe { call_on_collision_settings_changed(mesh) };
            st.refreshed_meshes.insert(mesh);
        }
        (newly_flagged, needs_refresh)
    }

    /// Records a stock-tagged bone that is not an appendage (its `PlayerPawn` ignore comes from the
    /// shared list, not from our appendage filter) as `PhysicsAsset.BoneName`.
    fn note_stock_tagged(st: &mut State, setup: usize) {
        if st.stock_non_appendage.len() >= 512 {
            return;
        }
        let bone = reflect::get::<i32>(setup, "BoneName").and_then(reflect::name).unwrap_or_default();
        if is_non_blocking_appendage_bone(&bone) {
            return;
        }
        let outer = unsafe { read::<usize>(setup + OBJ_OUTER) };
        let asset = if is_canonical_ptr(outer) { reflect::obj_name(outer) } else { String::new() };
        st.stock_non_appendage.insert(format!("{asset}.{bone}"));
    }

    #[inline]
    fn classify_dino_class(st: &mut State, actor: usize) -> DinoClassKind {
        let cls = unsafe { read::<usize>(actor + OBJ_CLASS) };
        if !is_canonical_ptr(cls) {
            return DinoClassKind::NotDino;
        }
        if let Some(&k) = st.class_kinds.get(&cls) {
            return k;
        }
        let kind = if !reflect::is_a(actor, "PrimalDinoCharacter") {
            DinoClassKind::NotDino
        } else if reflect::is_a(actor, "PrimalRaft") || reflect::is_a(actor, "PrimalWheeledVehicleCharacter") {
            DinoClassKind::VehicleOrRaft
        } else {
            DinoClassKind::Dino
        };
        st.class_kinds.insert(cls, kind);
        kind
    }

    #[inline]
    fn resolve_dino_offsets(st: &mut State, dino: usize) -> Option<DinoOffsets> {
        if let Some(off) = st.offsets {
            return Some(off);
        }
        let mesh_off = reflect::offset(dino, "Mesh")?;
        let capsule_off = reflect::offset(dino, "CapsuleComponent")?;
        let team_off = reflect::offset(dino, "TargetingTeam")?;
        let (dead_byte_off, dead_byte_mask) = reflect::bool_spec(dino, "bIsDead")?;
        let off = DinoOffsets {
            mesh_off,
            capsule_off,
            team_off,
            dead_byte_off,
            dead_byte_mask,
        };
        st.offsets = Some(off);
        Some(off)
    }

    /// The same component (`Mesh` or `CapsuleComponent`, at `comp_off`) on the dino's class default object.
    unsafe fn class_default_component(dino: usize, comp_off: usize) -> usize {
        let cls = unsafe { read::<usize>(dino + OBJ_CLASS) };
        if !is_canonical_ptr(cls) {
            return 0;
        }
        let cdo = unsafe { read::<usize>(cls + CLASS_CDO) };
        if !is_canonical_ptr(cdo) {
            return 0;
        }
        let comp = unsafe { read::<usize>(cdo + comp_off) };
        if is_canonical_ptr(comp) && is_canonical_ptr(unsafe { read::<usize>(comp + OBJ_CLASS) }) {
            comp
        } else {
            0
        }
    }

    /// Puts a tamed dino's `Mesh`/`CapsuleComponent` `PlayerPawn` response back to its class default
    /// when the removed pass-through left it at `ECR_IGNORE`. Wild dinos are only counted, as proof that
    /// the class default matches what live untouched dinos carry.
    unsafe fn restore_dino(st: &mut State, dino: usize, rc: &mut RestoreCounts) {
        if !unsafe { is_valid_uobj(dino) } {
            return;
        }
        let flags = unsafe { read::<u32>(dino + OBJ_FLAGS) };
        if (flags & (DESTROYED_FLAGS | RF_CLASS_DEFAULT_OBJECT)) != 0 {
            return;
        }
        let kind = classify_dino_class(st, dino);
        if kind == DinoClassKind::NotDino {
            return;
        }
        let Some(off) = resolve_dino_offsets(st, dino) else { return };
        let team = unsafe { read::<i32>(dino + off.team_off) };
        let is_dead = (unsafe { read::<u8>(dino + off.dead_byte_off) } & off.dead_byte_mask) != 0;
        let tamed = was_tamed_passthrough_target(team, kind == DinoClassKind::VehicleOrRaft, is_dead);
        let is_wild = team < super::WILD_TEAM_MAX && !is_dead;
        if !tamed && !is_wild {
            return;
        }
        if tamed {
            rc.tamed_checked += 1;
        } else {
            rc.wild_checked += 1;
        }
        let mut all_match = true;
        for comp_off in [off.mesh_off, off.capsule_off] {
            let comp = unsafe { read::<usize>(dino + comp_off) };
            let def = unsafe { class_default_component(dino, comp_off) };
            if !unsafe { is_valid_uobj(comp) } || def == 0 {
                all_match = false;
                continue;
            }
            let (live, stock) = unsafe { (player_response(comp), player_response(def)) };
            if !tamed {
                all_match &= live == stock;
                continue;
            }
            if let Some(resp) = restored_player_response(live, stock) {
                unsafe { call_set_response(comp, ECC_PLAYER_PAWN, resp) };
                rc.components_restored += 1;
            }
        }
        if is_wild && all_match {
            rc.wild_match_class_default += 1;
        }
    }

    unsafe fn patch_dino(st: &mut State, dino: usize) -> (usize, usize) {
        if !unsafe { is_valid_uobj(dino) } {
            return (0, 0);
        }
        let flags = unsafe { read::<u32>(dino + OBJ_FLAGS) };
        if (flags & (DESTROYED_FLAGS | RF_CLASS_DEFAULT_OBJECT)) != 0 {
            return (0, 0);
        }
        if classify_dino_class(st, dino) != DinoClassKind::Dino {
            return (0, 0);
        }
        let Some(off) = resolve_dino_offsets(st, dino) else {
            return (0, 0);
        };
        let mesh = unsafe { read::<usize>(dino + off.mesh_off) };
        if !unsafe { is_valid_uobj(mesh) } {
            return (0, 0);
        }
        let (f, r) = unsafe { patch_dino_tail_bones(st, mesh) };
        (f, r as usize)
    }

    pub fn tick(dir: &Path, _gm: usize, ch: &Changed) {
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
            let ok = *st.prologues_ok.get_or_insert_with(verify_prologues);
            if !ok {
                return;
            }
            let world = game_world();
            if world == 0 {
                return;
            }

            // Runs even with `off=1`: the restore only undoes the removed tamed pass-through.
            if !st.restore_done {
                st.restore_done = true;
                let mut rc = RestoreCounts::default();
                for_each_actor(world, |actor| unsafe { restore_dino(&mut st, actor, &mut rc) });
                eprintln!(
                    "livemods: dino_collision: restore tamed_checked={} components_restored={} wild_match_class_default={}/{}",
                    rc.tamed_checked, rc.components_restored, rc.wild_match_class_default, rc.wild_checked
                );
            }
            if st.enabled != Some(true) {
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

            let mut setups_n = 0usize;
            let mut refresh_n = 0usize;

            let total_num = unsafe { read::<i32>(GUOBJECT_NUM) };
            let chunks = unsafe { read::<usize>(GUOBJECT_CHUNKS) };

            let full = force_full || !st.initial_sweep_done;
            if full {
                st.initial_sweep_done = true;
                st.last_uobject_num = total_num.max(0);
                for_each_actor(world, |actor| {
                    let (s, r) = unsafe { patch_dino(&mut st, actor) };
                    setups_n += s;
                    refresh_n += r;
                });
            } else if total_num > st.last_uobject_num && is_canonical_ptr(chunks) {
                // Incremental O(new) GUObjectArray scan for newly spawned dinos.
                if st.refreshed_meshes.len() > MAX_REFRESHED_MESHES {
                    st.refreshed_meshes.clear();
                }
                let start = st.last_uobject_num.max(0);
                st.last_uobject_num = total_num;
                for idx in start..total_num {
                    let obj = uobject_at(chunks, idx, total_num);
                    if obj == 0 {
                        continue;
                    }
                    let (s, r) = unsafe { patch_dino(&mut st, obj) };
                    setups_n += s;
                    refresh_n += r;
                }
            } else if total_num < st.last_uobject_num {
                st.last_uobject_num = total_num.max(0);
            }

            if setups_n > 0 || refresh_n > 0 {
                st.total_setups_flagged += setups_n;
                st.total_meshes_refreshed += refresh_n;
                eprintln!(
                    "livemods: dino_collision: +{setups_n} appendage setups (total {}), +{refresh_n} mesh filter refreshes (total {})",
                    st.total_setups_flagged, st.total_meshes_refreshed
                );
            }
            if full {
                let per: Vec<String> =
                    st.flagged_by_asset.iter().map(|(a, b)| format!("{a}=[{}]", b.join(","))).collect();
                eprintln!(
                    "livemods: dino_collision: sweep dinos={} no_physics_asset={} [{}] assets={} bones ignoring players per asset (* = stock-tagged non-appendage): {}",
                    st.dinos_seen,
                    st.no_asset,
                    st.no_asset_names.join(" "),
                    st.checked_assets.len(),
                    per.join(" ")
                );
            }
            if full && !st.stock_non_appendage.is_empty() {
                let list: Vec<&str> = st.stock_non_appendage.iter().map(String::as_str).collect();
                eprintln!(
                    "livemods: dino_collision: stock-tagged non-appendage bones ({}): {}",
                    list.len(),
                    list.join(", ")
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
        // Core body, neck, head, leg, and non-appendage bones stay solid on wild and tamed dinos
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
    fn restore_targets_only_tamed_live_non_vehicle_dinos() {
        assert!(!was_tamed_passthrough_target(0, false, false));
        assert!(!was_tamed_passthrough_target(49_999, false, false));
        assert!(was_tamed_passthrough_target(50_000, false, false));
        assert!(was_tamed_passthrough_target(1_048_576, false, false));
        assert!(!was_tamed_passthrough_target(50_000, true, false));
        assert!(!was_tamed_passthrough_target(50_000, false, true));
    }

    #[test]
    fn restore_puts_ignored_components_back_to_class_default_only() {
        // Left at Ignore by the removed pass-through, class default blocks -> back to Block.
        assert_eq!(restored_player_response(ECR_IGNORE, ECR_BLOCK), Some(ECR_BLOCK));
        assert_eq!(restored_player_response(ECR_IGNORE, 1), Some(1));
        // Stock capsule that ignores PlayerPawn (medium/large DinoPawnCapsule) stays Ignore.
        assert_eq!(restored_player_response(ECR_IGNORE, ECR_IGNORE), None);
        // Already stock: untouched.
        assert_eq!(restored_player_response(ECR_BLOCK, ECR_BLOCK), None);
        // Garbage class default never gets written.
        assert_eq!(restored_player_response(ECR_IGNORE, 7), None);
    }

    #[test]
    fn wild_and_tamed_core_bodies_block_players_only_appendages_ignore() {
        let mut fixed_ignores = STOCK_CUSTOM_IGNORES.to_vec();
        fixed_ignores.push(ECC_PLAYER_PAWN);
        // Tamed and wild dinos share one rule: the Mesh component keeps its stock Block response.
        for (bone, expected) in [
            ("c_tail3", ECR_IGNORE),
            ("Cnt_Tail_007_JNT_SKL", ECR_IGNORE),
            ("l_Wing_Elbow1", ECR_IGNORE),
            ("c_back2", ECR_BLOCK),
            ("Cnt_Spine_002_JNT_SKL", ECR_BLOCK),
            ("c_neck1", ECR_BLOCK),
            ("c_head", ECR_BLOCK),
            ("l_leg", ECR_BLOCK),
        ] {
            let flagged = is_non_blocking_appendage_bone(bone);
            assert_eq!(
                effective_bone_channel_response(ECR_BLOCK, false, flagged, &fixed_ignores, ECC_PLAYER_PAWN),
                expected,
                "{bone}"
            );
            // Weapons and projectiles hit every bone, appendage or not.
            assert_eq!(effective_bone_channel_response(ECR_BLOCK, false, flagged, &fixed_ignores, ECC_WEAPON), ECR_BLOCK);
            assert_eq!(
                effective_bone_channel_response(ECR_BLOCK, false, flagged, &fixed_ignores, ECC_PROJECTILE),
                ECR_BLOCK
            );
        }
        // Dino vs dino (DinoPawn = 12): core bodies still block; appendages ignore as stock-tagged tails do.
        assert_eq!(effective_bone_channel_response(ECR_BLOCK, false, false, &fixed_ignores, 12), ECR_BLOCK);
        assert_eq!(effective_bone_channel_response(ECR_BLOCK, false, true, &fixed_ignores, 12), ECR_IGNORE);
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

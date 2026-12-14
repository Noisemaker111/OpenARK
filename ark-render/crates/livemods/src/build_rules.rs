//! Server-side unrestricted structure placement: free-floating, underwater, and zero terrain/slope obstruction.
//!
//! Patches player-buildable `APrimalStructure` CDOs and live structures via UE4 UProperty reflection
//! (`ark_server_abi::reflect`, 100% offset-independent on Linux) plus `AShooterGameMode` /
//! `AShooterGameState` collision/float flags. Paired with `crates/ark-render/src/buildfix.rs` for
//! exact client placement-ghost parity.

/// Infinite horizontal foundation support distance (cm; 10 km).
pub const UNRESTRICTED_FOUNDATION_DIST: f32 = 999_999.0;

/// Maximum downward ground-trace distance (cm; 10 km) for `MaximumHeightAboveWorldGround`.
/// Verified in `APrimalStructure::IsAllowedToBuild`: ARK negates this value and traces straight down
/// from the placement location (so `0.0` would fail with `-9` "too high above ground", whereas
/// `999_999.0` always finds ground).
pub const UNRESTRICTED_MAX_HEIGHT_ABOVE_GROUND: f32 = 999_999.0;

/// Substrings (lowercase) identifying non-player/world/crate `APrimalStructure` classes that must
/// never be modified by placement patching.
pub const EXCLUDED_STRUCTURE_KEYWORDS: &[&str] = &[
    "supplycrate",
    "hordecrate",
    "artifactcrate",
    "lootcrate",
    "mission",
    "obelisk",
    "terminal",
    "bossteleporter",
    "rift",
    "explorernote",
    "deathcache",
    "itemcache",
];

/// Returns `true` when an `APrimalStructure` class is a player-buildable structure eligible for
/// unrestricted placement flags (explicitly excluding environment structures, crates, obelisks,
/// missions, explorer notes, and death/item caches).
pub fn should_patch_structure_class(class_name: &str, is_environment_structure: bool) -> bool {
    if is_environment_structure {
        return false;
    }
    let trimmed = class_name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    !EXCLUDED_STRUCTURE_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

/// Complete declarative table of reflected UProperty overrides applied on the server for
/// unrestricted free-float, underwater, and zero-obstruction building.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BuildFlagPlan {
    /// `APrimalStructure` `UBoolProperty` overrides.
    pub structure_bools: &'static [(&'static str, bool)],
    /// `APrimalStructure` `UFloatProperty` overrides.
    pub structure_floats: &'static [(&'static str, f32)],
    /// `AShooterGameMode` `UBoolProperty` overrides.
    pub game_mode_bools: &'static [(&'static str, bool)],
    /// `AShooterGameState` `UBoolProperty` overrides (replicated to clients).
    pub game_state_bools: &'static [(&'static str, bool)],
}

/// Canonical unrestricted building flag plan (kept in exact parity with `ark-render/src/buildfix.rs`).
///
/// Deliberately leaves `bOnlyAllowPlacementInWater` untouched (so ocean platforms/water pipes behave
/// normally) and leaves `bIsFloatingFoundation` untouched (verified in `IsAllowedToBuild`: setting it
/// on land structures enters the extra ocean-platform downward ground-height check).
pub fn unrestricted_build_flag_plan() -> BuildFlagPlan {
    BuildFlagPlan {
        structure_bools: &[
            // Water placement
            ("bPreventPlacementInWater", false),
            // Zero ground/slope obstruction & prevention zones
            ("bUsePlacementCollisionCheck", false),
            ("bPlacingOnGroundRequiresNoStructure", false),
            ("bAllowInRegularStructurePreventionZones", true),
            ("bForceAllowInPreventionVolumes", true),
            ("bForceAllowNearSupplyCrateSpawns", true),
            // Free-floating & infinite foundation support
            ("bRequiresGroundedPlacement", false),
            ("bForcePlacingOnGround", false),
            ("bSnapRequiresPlacementOnGround", false),
            ("bFoundationRequiresGroundTrace", false),
            ("bForceSnappedStructureToGround", false),
            ("bForceGroundForFoundation", false),
            ("bSnappingRequiresNearbyFoundation", false),
            ("bRequiresPlacementOnStructureFloors", false),
            ("bDestroyStructureIfFloorDestroyed", false),
            ("bOnlyFoundationIfSnappedToFoundation", false),
        ],
        structure_floats: &[
            ("MaximumFoundationSupport2DBuildDistance", UNRESTRICTED_FOUNDATION_DIST),
            ("OverrideAttachedMaximumFoundationSupport2DBuildDistance", UNRESTRICTED_FOUNDATION_DIST),
            ("MaximumHeightAboveWorldGround", UNRESTRICTED_MAX_HEIGHT_ABOVE_GROUND),
        ],
        game_mode_bools: &[
            ("bDisableStructurePlacementCollision", true),
            ("bPreventFloatingFoundationsInAir", false),
        ],
        game_state_bools: &[
            ("bDisableStructurePlacementCollision", true),
            ("bPreventFloatingFoundationsInAir", false),
        ],
    }
}

#[cfg(target_os = "linux")]
pub use runtime::tick;

#[cfg(target_os = "linux")]
mod runtime {
    use super::*;
    use ark_server_abi::offsets::{
        ACTOR_NET_DIRTY_BYTE, CLASS_CDO, DEAD_FLAGS, GUOBJECT_CHUNKS, GUOBJECT_NUM, OBJ_CLASS, OBJ_FLAGS,
        WORLD_GAME_STATE,
    };
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{is_canonical_ptr, is_valid_uobj};
    use ark_server_abi::world::{for_each_actor, game_world};
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    /// `RF_ClassDefaultObject` (`0x10`).
    const RF_CLASS_DEFAULT_OBJECT: u32 = 0x10;
    /// `RF_Unreachable | RF_PendingKill | RF_BeginDestroyed | RF_FinishDestroyed`.
    const DESTROYED_FLAGS: u32 = DEAD_FLAGS | 0x8000 | 0x10000;
    /// Interval between lightweight GameMode/GameState flag re-enforcement (newly spawned
    /// structures and CDOs are patched incrementally via `GUObjectArray` range scans in O(new)).
    const RULES_RECHECK_INTERVAL: Duration = Duration::from_secs(30);
    /// Upper cap on cached actor pointers before clearing so long-lived maps stay bounded.
    const MAX_TRACKED_ACTORS: usize = 100_000;

    #[derive(Default)]
    struct State {
        initialized: bool,
        last_uobject_num: i32,
        last_actor_scan: Option<Instant>,
        patched_cdos: HashSet<usize>,
        patched_actors: HashSet<usize>,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    #[inline]
    fn uobject_at(chunks: usize, idx: i32, num: i32) -> usize {
        if idx < 0 || idx >= num || !is_canonical_ptr(chunks) {
            return 0;
        }
        let chunk = unsafe { *((chunks + ((idx as usize) >> 16) * 8) as *const usize) };
        if !is_canonical_ptr(chunk) {
            return 0;
        }
        unsafe { *((chunk + ((idx as usize) & 0xffff) * 16) as *const usize) }
    }

    fn patch_structure_object(obj: usize, plan: &BuildFlagPlan) -> bool {
        let is_env = reflect::get_bool(obj, "bIsEnvironmentStructure").unwrap_or(false);
        let cls_name = reflect::class_name(obj);
        if !should_patch_structure_class(&cls_name, is_env) {
            return false;
        }
        for &(field, val) in plan.structure_bools {
            reflect::set_bool(obj, field, val);
        }
        for &(field, val) in plan.structure_floats {
            reflect::set::<f32>(obj, field, val);
        }
        true
    }

    fn apply_game_rules(world: usize, gm: usize, plan: &BuildFlagPlan) {
        if unsafe { is_valid_uobj(gm) } {
            for &(field, val) in plan.game_mode_bools {
                if reflect::get_bool(gm, field) != Some(val) {
                    reflect::set_bool(gm, field, val);
                }
            }
        }
        let gs = if unsafe { is_valid_uobj(gm) } {
            reflect::get::<usize>(gm, "GameState")
                .filter(|&p| is_canonical_ptr(p))
                .unwrap_or_else(|| unsafe { *((world + WORLD_GAME_STATE) as *const usize) })
        } else {
            unsafe { *((world + WORLD_GAME_STATE) as *const usize) }
        };
        if unsafe { is_valid_uobj(gs) } {
            let mut changed = false;
            for &(field, val) in plan.game_state_bools {
                if reflect::get_bool(gs, field) != Some(val) && reflect::set_bool(gs, field, val) {
                    changed = true;
                }
            }
            if changed {
                unsafe { *((gs + ACTOR_NET_DIRTY_BYTE) as *mut u8) |= 1 };
            }
        }
    }

    fn scan_uobject_range(st: &mut State, start_idx: i32, end_idx: i32, plan: &BuildFlagPlan, include_live: bool) -> (usize, usize) {
        let chunks = unsafe { *(GUOBJECT_CHUNKS as *const usize) };
        if !is_canonical_ptr(chunks) || end_idx <= start_idx {
            return (0, 0);
        }
        if st.patched_actors.len() >= MAX_TRACKED_ACTORS {
            st.patched_actors.clear();
        }
        let mut patched_cdos = 0usize;
        let mut patched_live = 0usize;
        for idx in start_idx..end_idx {
            let obj = uobject_at(chunks, idx, end_idx);
            if !is_canonical_ptr(obj) {
                continue;
            }
            let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
            if (flags & DESTROYED_FLAGS) != 0 {
                continue;
            }
            let is_cdo = (flags & RF_CLASS_DEFAULT_OBJECT) != 0;
            if is_cdo {
                if st.patched_cdos.contains(&obj) || !reflect::is_a(obj, "PrimalStructure") {
                    continue;
                }
                st.patched_cdos.insert(obj);
                if patch_structure_object(obj, plan) {
                    patched_cdos += 1;
                }
            } else if include_live {
                if st.patched_actors.contains(&obj) || !reflect::is_a(obj, "PrimalStructure") {
                    continue;
                }
                st.patched_actors.insert(obj);
                if patch_structure_object(obj, plan) {
                    patched_live += 1;
                }
            }
        }
        (patched_cdos, patched_live)
    }

    fn scan_live_structures(st: &mut State, world: usize, plan: &BuildFlagPlan) -> (usize, usize) {
        if st.patched_actors.len() >= MAX_TRACKED_ACTORS {
            st.patched_actors.clear();
        }
        let mut newly_patched_actors = 0usize;
        let mut newly_patched_cdos = 0usize;
        for_each_actor(world, |actor| {
            if st.patched_actors.contains(&actor) || !unsafe { is_valid_uobj(actor) } {
                return;
            }
            if !reflect::is_a(actor, "PrimalStructure") {
                return;
            }
            st.patched_actors.insert(actor);
            if patch_structure_object(actor, plan) {
                newly_patched_actors += 1;
            }
            let cls = unsafe { *((actor + OBJ_CLASS) as *const usize) };
            if is_canonical_ptr(cls) {
                let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
                if is_canonical_ptr(cdo) && !st.patched_cdos.contains(&cdo) {
                    let cdo_flags = unsafe { *((cdo + OBJ_FLAGS) as *const u32) };
                    if (cdo_flags & DESTROYED_FLAGS) == 0 {
                        st.patched_cdos.insert(cdo);
                        if patch_structure_object(cdo, plan) {
                            newly_patched_cdos += 1;
                        }
                    }
                }
            }
        });
        (newly_patched_cdos, newly_patched_actors)
    }

    /// Called on the 100 ms `livemods` game-thread pass. Applies unrestricted build rules on
    /// startup/hot-swap, incrementally patches newly loaded mod structure CDOs, and periodically
    /// enforces live placed/preview structures plus `AShooterGameMode`/`AShooterGameState` flags.
    pub fn tick(gm: usize, now: Instant) {
        let world = game_world();
        if !is_canonical_ptr(world) {
            return;
        }
        let cur_num = unsafe { *(GUOBJECT_NUM as *const i32) };
        if cur_num <= 0 {
            return;
        }
        let plan = unrestricted_build_flag_plan();

        STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if !st.initialized {
                st.initialized = true;
                let t0 = Instant::now();
                apply_game_rules(world, gm, &plan);
                let t1 = Instant::now();
                let (cdo_n, _) = scan_uobject_range(&mut st, 0, cur_num, &plan, false);
                st.last_uobject_num = cur_num;
                let t2 = Instant::now();
                let (extra_cdos, actor_n) = scan_live_structures(&mut st, world, &plan);
                st.last_actor_scan = Some(now);
                let ms = |a: Instant, b: Instant| b.duration_since(a).as_secs_f64() * 1000.0;
                eprintln!(
                    "livemods/build_rules: unrestricted placement active ({} structure CDOs, {} live structures patched) in {:.0} ms (rules {:.0}, {cur_num} objects {:.0}, actors {:.0})",
                    cdo_n + extra_cdos,
                    actor_n,
                    ms(t0, Instant::now()),
                    ms(t0, t1),
                    ms(t1, t2),
                    ms(t2, Instant::now()),
                );
                return;
            }

            if cur_num > st.last_uobject_num {
                let prev = st.last_uobject_num;
                let (cdo_n, live_n) = scan_uobject_range(&mut st, prev, cur_num, &plan, true);
                st.last_uobject_num = cur_num;
                if cdo_n > 0 {
                    eprintln!(
                        "livemods/build_rules: patched {cdo_n} newly loaded structure CDO(s) and {live_n} live structure(s)"
                    );
                }
            } else if cur_num < st.last_uobject_num {
                st.last_uobject_num = cur_num;
            }

            if st
                .last_actor_scan
                .is_none_or(|t| now.duration_since(t) >= RULES_RECHECK_INTERVAL)
            {
                st.last_actor_scan = Some(now);
                apply_game_rules(world, gm, &plan);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structure_class_filter_accepts_buildables_and_rejects_crates_and_env() {
        for buildable in [
            "Floor_Wood_SM_C",
            "Floor_Stone_C",
            "Wall_Metal_C",
            "Ceiling_Tek_C",
            "StandingTorch_C",
            "WallTorch_C",
            "BP_Foundation_Stone_SPlus_C",
            "StorageBox_Smithy_C",
            "Fabricator_C",
            "Bed_Simple_C",
            "Pillar_Wood_C",
        ] {
            assert!(
                should_patch_structure_class(buildable, false),
                "expected buildable '{buildable}' to be patched"
            );
            assert!(
                !should_patch_structure_class(buildable, true),
                "expected environment structure '{buildable}' to be skipped"
            );
        }

        for rejected in [
            "",
            "   ",
            "SupplyCrate_Level03_C",
            "HordeCrate_Base_C",
            "ArtifactCrate_1_C",
            "LootCrate_Dungeon_C",
            "MissionDispatcher_C",
            "Obelisk_Red_C",
            "TributeTerminal_Red_C",
            "BossTeleporter_Base_C",
            "RiftPortal_C",
            "ExplorerNote_Base_C",
            "DeathItemCache_PlayerDeath_C",
            "ItemCache_C",
        ] {
            assert!(
                !should_patch_structure_class(rejected, false),
                "expected non-buildable '{rejected}' to be skipped"
            );
        }
    }

    #[test]
    fn unrestricted_build_flag_plan_covers_water_float_collision_and_support() {
        let plan = unrestricted_build_flag_plan();

        let has_bool = |list: &[(&str, bool)], k: &str, v: bool| list.iter().any(|&(fk, fv)| fk == k && fv == v);
        let has_float = |list: &[(&str, f32)], k: &str, v: f32| {
            list.iter().any(|&(fk, fv)| fk == k && (fv - v).abs() < 1e-3)
        };

        // Water placement (must leave bOnlyAllowPlacementInWater untouched)
        assert!(has_bool(plan.structure_bools, "bPreventPlacementInWater", false));
        assert!(!plan.structure_bools.iter().any(|&(k, _)| k == "bOnlyAllowPlacementInWater"));
        assert!(!plan.structure_bools.iter().any(|&(k, _)| k == "bIsFloatingFoundation"));

        // Zero ground/slope obstruction & prevention zones
        assert!(has_bool(plan.structure_bools, "bUsePlacementCollisionCheck", false));
        assert!(has_bool(plan.structure_bools, "bPlacingOnGroundRequiresNoStructure", false));
        assert!(has_bool(plan.structure_bools, "bAllowInRegularStructurePreventionZones", true));
        assert!(has_bool(plan.structure_bools, "bForceAllowInPreventionVolumes", true));
        assert!(has_bool(plan.structure_bools, "bForceAllowNearSupplyCrateSpawns", true));

        // Free-floating & infinite foundation support
        for flag in [
            "bRequiresGroundedPlacement",
            "bForcePlacingOnGround",
            "bSnapRequiresPlacementOnGround",
            "bFoundationRequiresGroundTrace",
            "bForceSnappedStructureToGround",
            "bForceGroundForFoundation",
            "bSnappingRequiresNearbyFoundation",
            "bRequiresPlacementOnStructureFloors",
            "bDestroyStructureIfFloorDestroyed",
            "bOnlyFoundationIfSnappedToFoundation",
        ] {
            assert!(has_bool(plan.structure_bools, flag, false), "missing {flag}=false");
        }

        // Support distance & downward ground-height limit (positive 999_999.0, never 0.0!)
        assert!(has_float(plan.structure_floats, "MaximumFoundationSupport2DBuildDistance", 999_999.0));
        assert!(has_float(
            plan.structure_floats,
            "OverrideAttachedMaximumFoundationSupport2DBuildDistance",
            999_999.0
        ));
        assert!(has_float(plan.structure_floats, "MaximumHeightAboveWorldGround", 999_999.0));

        // GameMode & GameState flags
        assert!(has_bool(plan.game_mode_bools, "bDisableStructurePlacementCollision", true));
        assert!(has_bool(plan.game_mode_bools, "bPreventFloatingFoundationsInAir", false));
        assert!(has_bool(plan.game_state_bools, "bDisableStructurePlacementCollision", true));
        assert!(has_bool(plan.game_state_bools, "bPreventFloatingFoundationsInAir", false));
    }
}

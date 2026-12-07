//! Live hot-reload + retroactive world apply for ARK server settings (runs inside
//! hot-swappable `liblivemods.so`, so deploying changes needs zero map restart).
//!
//! Watches `<map_dir>/live-settings.kv`, expands aliases and `bUseSingleplayerSettings`,
//! writes matching UProperties onto `AShooterGameMode`, `APrimalWorldSettings`, and
//! replicated `AShooterGameState` (`ForceNetUpdate` to clients), and retroactively updates
//! existing players, tamed/wild dinos, babies, mating cooldowns, inventories, item stacks,
//! spoil timers, dropped items, corpses, burning fuel, XP caps, respec cooldowns, engrams,
//! and wild spawners in place.

use std::collections::BTreeMap;

pub fn parse_bool(s: &str) -> bool {
    s.eq_ignore_ascii_case("true") || s == "1"
}

pub fn format_bool(b: bool) -> String {
    if b { "True".into() } else { "False".into() }
}

pub fn f32_of(map: &BTreeMap<String, String>, key: &str, def: f32) -> f32 {
    map.get(key).and_then(|s| s.parse::<f32>().ok()).unwrap_or(def)
}

/// Expands ini key names that differ from internal UProperty names on `AShooterGameMode`,
/// `APrimalWorldSettings`, and `AShooterGameState`, plus Wildcard's exact
/// `AShooterGameMode::SingleplayerSetupValues` (`00cc46f0` in `ShooterGameServer.pdb`)
/// multipliers when `bUseSingleplayerSettings=True`. Because `live-settings.kv` always
/// carries clean base values, toggling singleplayer settings off cleanly reverts them.
///
/// Returns `(uprop_writes, effective_kv)` where `effective_kv` reflects the post-expansion
/// effective values used for ratio-based retroactive timer rescaling.
pub fn expand_kv_for_engine(
    raw: &BTreeMap<String, String>,
) -> (Vec<(String, Option<usize>, String)>, BTreeMap<String, String>) {
    let mut effective = raw.clone();

    let sp_on = effective
        .get("busesingleplayersettings")
        .map(|s| parse_bool(s))
        .unwrap_or(false);
    // Ensure every key touched by SingleplayerSetupValues has an explicit baseline so
    // toggling bUseSingleplayerSettings off cleanly reverts every stat and multiplier.
    for &(k, def) in &[
        ("perlevelstatsmultiplier_dinotamed[0]", "1.0"),
        ("perlevelstatsmultiplier_dinotamed[8]", "1.0"),
        ("perlevelstatsmultiplier_dinotamed_add[0]", "1.0"),
        ("perlevelstatsmultiplier_dinotamed_add[8]", "1.0"),
        ("perlevelstatsmultiplier_dinotamed_affinity[0]", "1.0"),
        ("perlevelstatsmultiplier_dinotamed_affinity[8]", "1.0"),
        ("usecorpselifespanmultiplier", "1.0"),
        ("allowraiddinofeeding", "False"),
    ] {
        effective.entry(k.into()).or_insert_with(|| def.into());
    }
    if sp_on {
        let mul = |map: &mut BTreeMap<String, String>, key: &str, def: f32, factor: f32| {
            let base = map.get(key).and_then(|v| v.parse::<f32>().ok()).unwrap_or(def);
            map.insert(key.into(), format!("{}", base * factor));
        };
        // Verified line-by-line from AShooterGameMode::SingleplayerSetupValues (00cc46f0).
        mul(&mut effective, "tamingspeedmultiplier", 1.0, 2.5);
        mul(&mut effective, "matingintervalmultiplier", 1.0, 0.15);
        mul(&mut effective, "egghatchspeedmultiplier", 1.0, 9.0);
        mul(&mut effective, "babymaturespeedmultiplier", 1.0, 35.0);
        mul(&mut effective, "babycuddleintervalmultiplier", 1.0, 0.17);
        mul(&mut effective, "cropgrowthspeedmultiplier", 1.0, 4.0);
        mul(&mut effective, "raiddinocharacterfooddrainmultiplier", 1.0, 0.4);
        mul(&mut effective, "hairgrowthspeedmultiplier", 1.0, 0.7);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed[0]", 1.0, 2.125);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed[8]", 1.0, 2.3529413);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed_add[0]", 1.0, 3.5714285);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed_add[8]", 1.0, 3.5714285);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed_affinity[0]", 1.0, 2.2727273);
        mul(&mut effective, "perlevelstatsmultiplier_dinotamed_affinity[8]", 1.0, 2.2727273);
        effective.insert("usecorpselifespanmultiplier".into(), "2.0".into());
        effective.insert("allowraiddinofeeding".into(), "True".into());
        effective.insert("ballowunlimitedrespecs".into(), "True".into());
    }

    let mut kv: Vec<(String, Option<usize>, String)> = Vec::with_capacity(effective.len() + 32);
    for (k, v) in &effective {
        if let Some((base, rest)) = k.split_once('[') {
            if let Some(idx_s) = rest.strip_suffix(']') {
                if let Ok(idx) = idx_s.parse::<usize>() {
                    kv.push((base.to_string(), Some(idx), v.clone()));
                    continue;
                }
            }
        }
        kv.push((k.clone(), None, v.clone()));
    }

    // Derive DifficultyValue / DifficultyValueMax / OverrideDifficultyMax.
    let diff_offset = effective.get("difficultyoffset").and_then(|v| v.parse::<f32>().ok());
    let override_diff = effective.get("overrideofficialdifficulty").and_then(|v| v.parse::<f32>().ok());
    if let Some(max_d) = override_diff.filter(|&x| x > 0.0) {
        let off = diff_offset.unwrap_or(1.0).clamp(0.01, 1.0);
        let val = (off * max_d).max(0.2);
        kv.push(("difficultyvaluemax".into(), None, format!("{max_d}")));
        kv.push(("difficultyvalue".into(), None, format!("{val}")));
        kv.push(("overridedifficultymax".into(), None, format!("{max_d}")));
    }

    // Aliases where GameMode / GameState / WorldSettings UProperty names differ from ini keys.
    let mut add_alias = |src: &str, dst: &str| {
        if let Some(v) = effective.get(src) {
            kv.push((dst.into(), None, v.clone()));
        }
    };
    add_alias("showmapplayerlocation", "bmapplayerlocation");
    add_alias("allowthirdpersonplayer", "bserverallowthirdpersonplayer");
    add_alias("allowthirdpersonplayer", "ballowthirdpersonplayer");
    add_alias("bautopvetimer", "bautopve");
    add_alias("overridestructureplatformprevention", "boveridestructureplatformprevention");
    add_alias("preventspawnanimations", "bdisablespawnanimations");
    add_alias("preventspawnanimations", "bpreventspawnanimations");
    add_alias("ballowunclaimdinos", "ballowunclaimdinosconfig");
    add_alias("dinocountmultiplier", "globaldinocountvalue");
    add_alias("maxstructuresinrange", "themaxstructuresinrange");
    add_alias("maxstructuresinrange", "maxstructuresinrange");
    add_alias("newmaxstructuresinrange", "themaxstructuresinrange");
    add_alias("newmaxstructuresinrange", "maxstructuresinrange");

    if let Some(v) = effective.get("globalvoicechat") {
        let inv = format_bool(!parse_bool(v));
        kv.push(("bproximityvoicechat".into(), None, inv.clone()));
        kv.push(("bserveruselocalizedchat".into(), None, inv));
    }
    if let Some(v) = effective.get("proximitychat") {
        let b = parse_bool(v);
        kv.push(("bproximitychat".into(), None, format_bool(b)));
        if b {
            kv.push(("bserveruselocalizedchat".into(), None, "True".into()));
        }
    }
    if let Some(v) = effective.get("dontalwaysnotifyplayerjoined") {
        kv.push(("balwaysnotifyplayerjoined".into(), None, format_bool(!parse_bool(v))));
    }
    if let Some(v) = effective.get("notributedownloads") {
        let block = parse_bool(v);
        kv.push(("bisarkdownloadsallowed".into(), None, format_bool(!block)));
        if block {
            kv.push(("bpreventdownloadsurvivors".into(), None, "True".into()));
            kv.push(("bpreventdownloaddinos".into(), None, "True".into()));
            kv.push(("bpreventdownloaditems".into(), None, "True".into()));
        }
    }
    if let Some(v) = effective.get("autosaveperiodminutes").and_then(|s| s.parse::<f32>().ok()) {
        if v > 0.0 {
            kv.push(("serversaveinterval".into(), None, format!("{}", v * 60.0)));
        }
    }

    (kv, effective)
}

#[cfg(target_os = "linux")]
mod runtime {
    use super::*;
    use crate::reflect;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::Path;
    use std::time::{Instant, UNIX_EPOCH};

    const GWARN_PTR_ADDR: usize = 0x59202c8;

    // Verified Linux ShooterGameServer (v361.7) addresses + prologues.
    const CALL_BY_NAME_ADDR: usize = 0x1d33bc0;
    const CALL_BY_NAME_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53];

    const RESCALE_ALL_STATS_ADDR: usize = 0xa5df10;
    const RESCALE_ALL_STATS_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x53, 0x50, 0x48, 0x89, 0xfb];

    const RECALC_SPOILING_TIME_ADDR: usize = 0xb82350;
    const RECALC_SPOILING_TIME_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x53, 0x48, 0x83, 0xec, 0x18];

    const GET_MAX_ITEM_QUANTITY_ADDR: usize = 0xb781c0;
    const GET_MAX_ITEM_QUANTITY_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53];

    const SERVER_SPLIT_ITEM_STACK_ADDR: usize = 0xb5e3b0;
    const SERVER_SPLIT_ITEM_STACK_PROLOGUE: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53];

    // Verified Linux UE4 object/world layout constants.
    const OBJ_FLAGS: usize = 0x08;
    const OBJ_CLASS: usize = 0x10;
    const FIELD_NAME: usize = 0x18;
    const STRUCT_SUPER: usize = 0x30;
    const STRUCT_PROPERTY_LINK: usize = 0x60;
    const CLASS_CDO: usize = 0xf8;
    const PROP_ARRAY_DIM: usize = 0x30;
    const PROP_ELEM_SIZE: usize = 0x34;
    const PROP_OFFSET: usize = 0x4c;
    const PROP_LINK_NEXT: usize = 0x50;
    const BOOL_BYTE_OFFSET: usize = 0x71;
    const BOOL_BYTE_MASK: usize = 0x72;
    const PROP_IMPORT_TEXT_VTABLE: usize = 0x278;

    const UWORLD_PERSISTENT_LEVEL: usize = 0xf8;
    const UWORLD_GAME_STATE: usize = 0x128;
    const UWORLD_AUTH_GAME_MODE: usize = 0x250;
    const UWORLD_LEVELS: usize = 0x270;
    const UWORLD_TIME_SECONDS: usize = 0xad0;
    const ULEVEL_ACTORS: usize = 0x88;
    // Verified from Linux ServerSplitItemStack_Implementation (0xb5e408: cmp %esi, 0x254(%rbx)).
    const PRIMAL_ITEM_ID_OFF: usize = 0x254;
    // Verified from Linux ANPCZoneManager::BeginPlay/UpdateZone (0x96e8e8..0x970fcd):
    // MinDesiredNumberOfNPC (+0x4d4) -> UseDesiredNumberOfNPC (+0x588), delta +0xb4.
    const ZONE_USE_DESIRED_DELTA: usize = 0xb4;

    // EObjectFlags: RF_ClassDefaultObject (0x10) | RF_Unreachable (0x100) |
    // RF_PendingKill (0x4000) | RF_BeginDestroyed (0x8000) | RF_FinishDestroyed (0x10000).
    const INVALID_OBJ_FLAGS: u32 = 0x1c110;

    #[inline]
    unsafe fn prologue_ok(addr: usize, expected: &[u8]) -> bool {
        unsafe { std::slice::from_raw_parts(addr as *const u8, expected.len()) == expected }
    }

    #[inline]
    unsafe fn is_valid_uobj(obj: usize) -> bool {
        if obj < 0x10000 {
            return false;
        }
        let flags = unsafe { *((obj + OBJ_FLAGS) as *const u32) };
        if (flags & INVALID_OBJ_FLAGS) != 0 {
            return false;
        }
        let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
        cls >= 0x10000
    }

    #[inline]
    fn fname_eq(index: i32, expected: &str) -> bool {
        reflect::name(index).as_deref() == Some(expected)
    }

    unsafe fn is_a(
        obj: usize,
        class_name: &'static str,
        cache: &mut HashMap<(usize, &'static str), bool>,
    ) -> bool {
        if !unsafe { is_valid_uobj(obj) } {
            return false;
        }
        let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
        if let Some(&hit) = cache.get(&(cls, class_name)) {
            return hit;
        }
        let mut cur = cls;
        let mut found = false;
        for _ in 0..32 {
            if cur < 0x10000 {
                break;
            }
            let name_idx = unsafe { *((cur + FIELD_NAME) as *const i32) };
            if fname_eq(name_idx, class_name) {
                found = true;
                break;
            }
            cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
        }
        cache.insert((cls, class_name), found);
        found
    }

    unsafe fn prop_offset(
        obj: usize,
        field: &'static str,
        cache: &mut HashMap<(usize, &'static str), Option<usize>>,
    ) -> Option<usize> {
        if !unsafe { is_valid_uobj(obj) } {
            return None;
        }
        let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
        if let Some(&cached) = cache.get(&(cls, field)) {
            return cached;
        }
        let mut prop = unsafe { *((cls + STRUCT_PROPERTY_LINK) as *const usize) };
        let mut found = None;
        for _ in 0..8192 {
            if prop < 0x10000 {
                break;
            }
            let name_idx = unsafe { *((prop + FIELD_NAME) as *const i32) };
            if fname_eq(name_idx, field) {
                let off = unsafe { *((prop + PROP_OFFSET) as *const i32) };
                if off >= 0 {
                    found = Some(off as usize);
                }
                break;
            }
            prop = unsafe { *((prop + PROP_LINK_NEXT) as *const usize) };
        }
        cache.insert((cls, field), found);
        found
    }

    /// Reads any `UBoolProperty` (both plain `bool` and packed `uint32 : 1` bitfields)
    /// using `Offset_Internal + ByteOffset` and `ByteMask`.
    unsafe fn prop_get_bool(
        obj: usize,
        field: &'static str,
        cache: &mut HashMap<(usize, &'static str), Option<(usize, u8)>>,
    ) -> Option<bool> {
        if !unsafe { is_valid_uobj(obj) } {
            return None;
        }
        let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
        let spec = if let Some(&cached) = cache.get(&(cls, field)) {
            cached
        } else {
            let mut prop = unsafe { *((cls + STRUCT_PROPERTY_LINK) as *const usize) };
            let mut found = None;
            for _ in 0..8192 {
                if prop < 0x10000 {
                    break;
                }
                let name_idx = unsafe { *((prop + FIELD_NAME) as *const i32) };
                if fname_eq(name_idx, field) {
                    let pcls = unsafe { *((prop + OBJ_CLASS) as *const usize) };
                    if pcls >= 0x10000 && fname_eq(unsafe { *((pcls + FIELD_NAME) as *const i32) }, "BoolProperty") {
                        let off = unsafe { *((prop + PROP_OFFSET) as *const i32) };
                        let byte_off = unsafe { *((prop + BOOL_BYTE_OFFSET) as *const u8) };
                        let byte_mask = unsafe { *((prop + BOOL_BYTE_MASK) as *const u8) };
                        if off >= 0 && byte_mask != 0 {
                            found = Some((off as usize + byte_off as usize, byte_mask));
                        }
                    }
                    break;
                }
                prop = unsafe { *((prop + PROP_LINK_NEXT) as *const usize) };
            }
            cache.insert((cls, field), found);
            found
        };
        let (byte_pos, mask) = spec?;
        let val = unsafe { *((obj + byte_pos) as *const u8) };
        Some((val & mask) != 0)
    }

    #[inline]
    unsafe fn prop_get<T: Copy>(
        obj: usize,
        field: &'static str,
        cache: &mut HashMap<(usize, &'static str), Option<usize>>,
    ) -> Option<T> {
        let off = unsafe { prop_offset(obj, field, cache) }?;
        Some(unsafe { *((obj + off) as *const T) })
    }

    #[inline]
    unsafe fn prop_set<T: Copy>(
        obj: usize,
        field: &'static str,
        val: T,
        cache: &mut HashMap<(usize, &'static str), Option<usize>>,
    ) -> bool {
        let Some(off) = (unsafe { prop_offset(obj, field, cache) }) else {
            return false;
        };
        unsafe { *((obj + off) as *mut T) = val };
        true
    }

    unsafe fn call_by_name(obj: usize, cmd: &str) -> bool {
        if !unsafe { is_valid_uobj(obj) } || !unsafe { prologue_ok(CALL_BY_NAME_ADDR, CALL_BY_NAME_PROLOGUE) } {
            return false;
        }
        let f: extern "C" fn(usize, *const u32, usize, usize, bool) -> bool =
            unsafe { std::mem::transmute(CALL_BY_NAME_ADDR) };
        let wide: Vec<u32> = cmd.chars().map(|c| c as u32).chain([0]).collect();
        let gwarn = unsafe { *(GWARN_PTR_ADDR as *const usize) };
        f(obj, wide.as_ptr(), gwarn, 0, true)
    }

    unsafe fn get_world_from_actor(actor: usize) -> usize {
        if !unsafe { is_valid_uobj(actor) } {
            return 0;
        }
        let vt = unsafe { *(actor as *const *const usize) };
        if vt.is_null() {
            return 0;
        }
        let f: extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(*vt.byte_add(0x110)) };
        f(actor)
    }

    unsafe fn get_persistent_world_settings(
        world: usize,
        isa_cache: &mut HashMap<(usize, &'static str), bool>,
    ) -> usize {
        if world < 0x10000 {
            return 0;
        }
        let plevel = unsafe { *((world + UWORLD_PERSISTENT_LEVEL) as *const usize) };
        if plevel < 0x10000 {
            return 0;
        }
        let actors = unsafe { *((plevel + ULEVEL_ACTORS) as *const *const usize) };
        let num = unsafe { *((plevel + ULEVEL_ACTORS + 8) as *const i32) };
        if actors.is_null() || num <= 0 {
            return 0;
        }
        let ws = unsafe { *actors };
        if unsafe { is_a(ws, "WorldSettings", isa_cache) } {
            ws
        } else {
            0
        }
    }

    unsafe fn force_net_update(actor: usize) {
        let _ = unsafe { call_by_name(actor, "ForceNetUpdate 0 0 0") };
    }

    unsafe fn rescale_all_stats(status_comp: usize) -> bool {
        if !unsafe { is_valid_uobj(status_comp) } || !unsafe { prologue_ok(RESCALE_ALL_STATS_ADDR, RESCALE_ALL_STATS_PROLOGUE) } {
            return false;
        }
        let f: extern "C" fn(usize) = unsafe { std::mem::transmute(RESCALE_ALL_STATS_ADDR) };
        f(status_comp);
        true
    }

    unsafe fn recalc_spoiling_time(item: usize, world_time: f64, remaining_frac: f32, owner_inv: usize) -> bool {
        if !unsafe { is_valid_uobj(item) } || !unsafe { prologue_ok(RECALC_SPOILING_TIME_ADDR, RECALC_SPOILING_TIME_PROLOGUE) } {
            return false;
        }
        let f: extern "C" fn(usize, f64, f32, usize) = unsafe { std::mem::transmute(RECALC_SPOILING_TIME_ADDR) };
        f(item, world_time, remaining_frac, owner_inv);
        true
    }

    unsafe fn get_max_item_quantity(item: usize) -> Option<i32> {
        if !unsafe { is_valid_uobj(item) } || !unsafe { prologue_ok(GET_MAX_ITEM_QUANTITY_ADDR, GET_MAX_ITEM_QUANTITY_PROLOGUE) } {
            return None;
        }
        let f: extern "C" fn(usize, usize) -> i32 = unsafe { std::mem::transmute(GET_MAX_ITEM_QUANTITY_ADDR) };
        Some(f(item, 0))
    }

    unsafe fn split_item_stack(inv: usize, item_id: u64, amount_to_split: i32) -> bool {
        if !unsafe { is_valid_uobj(inv) }
            || amount_to_split <= 0
            || !unsafe { prologue_ok(SERVER_SPLIT_ITEM_STACK_ADDR, SERVER_SPLIT_ITEM_STACK_PROLOGUE) }
        {
            return false;
        }
        let f: extern "C" fn(usize, u64, i32) = unsafe { std::mem::transmute(SERVER_SPLIT_ITEM_STACK_ADDR) };
        f(inv, item_id, amount_to_split);
        true
    }

    unsafe fn read_fstring(ptr: usize) -> String {
        if ptr < 0x10000 {
            return String::new();
        }
        let data = unsafe { *(ptr as *const *const u32) };
        let num = unsafe { *((ptr + 8) as *const i32) };
        if data.is_null() || num <= 1 || num > 1024 {
            return String::new();
        }
        (0..(num - 1) as usize)
            .filter_map(|i| char::from_u32(unsafe { *data.add(i) }))
            .collect()
    }

    unsafe fn collect_world_actors(world: usize) -> Vec<usize> {
        let mut out = Vec::with_capacity(4096);
        if world < 0x10000 {
            return out;
        }
        let levels_data = unsafe { *((world + UWORLD_LEVELS) as *const *const usize) };
        let levels_num = unsafe { *((world + UWORLD_LEVELS + 8) as *const i32) };
        if levels_data.is_null() || levels_num <= 0 || levels_num > 4096 {
            return out;
        }
        for li in 0..(levels_num as usize) {
            let lvl = unsafe { *levels_data.add(li) };
            if lvl < 0x10000 {
                continue;
            }
            let actors_data = unsafe { *((lvl + ULEVEL_ACTORS) as *const *const usize) };
            let actors_num = unsafe { *((lvl + ULEVEL_ACTORS + 8) as *const i32) };
            if actors_data.is_null() || actors_num <= 0 || actors_num > 200_000 {
                continue;
            }
            for ai in 0..(actors_num as usize) {
                let a = unsafe { *actors_data.add(ai) };
                if unsafe { is_valid_uobj(a) } {
                    out.push(a);
                }
            }
        }
        out
    }

    unsafe fn apply_uprops_on_object(obj: usize, kv: &[(String, Option<usize>, String)], applied: &mut Vec<String>) {
        if !unsafe { is_valid_uobj(obj) } {
            return;
        }
        let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
        if cls < 0x10000 {
            return;
        }
        let gwarn = unsafe { *(GWARN_PTR_ADDR as *const usize) };
        let mut prop = unsafe { *((cls + STRUCT_PROPERTY_LINK) as *const usize) };
        let mut steps = 0usize;
        while prop >= 0x10000 && steps < 8192 {
            steps += 1;
            let next = unsafe { *((prop + PROP_LINK_NEXT) as *const usize) };
            let pcls = unsafe { *((prop + OBJ_CLASS) as *const usize) };
            if pcls >= 0x10000 {
                let pcls_idx = unsafe { *((pcls + FIELD_NAME) as *const i32) };
                let pcls_name = reflect::name(pcls_idx);
                let is_int = pcls_name.as_deref() == Some("IntProperty") || pcls_name.as_deref() == Some("ByteProperty");
                let is_scalar = is_int
                    || matches!(
                        pcls_name.as_deref(),
                        Some("FloatProperty" | "BoolProperty" | "DoubleProperty")
                    );
                if is_scalar {
                    let pname_idx = unsafe { *((prop + FIELD_NAME) as *const i32) };
                    if let Some(pname) = reflect::name(pname_idx) {
                        let pname_l = pname.to_ascii_lowercase();
                        let pname_nob = pname_l.strip_prefix('b').unwrap_or(&pname_l);
                        let array_dim = unsafe { *((prop + PROP_ARRAY_DIM) as *const i32) }.max(1) as usize;
                        let elem_size = unsafe { *((prop + PROP_ELEM_SIZE) as *const i32) }.max(0) as usize;
                        let offset = unsafe { *((prop + PROP_OFFSET) as *const i32) };
                        if offset >= 0 && elem_size > 0 {
                            let vt = unsafe { *(prop as *const *const usize) };
                            let import_fn: extern "C" fn(usize, *const u32, usize, i32, usize, usize) -> *const u32 =
                                unsafe { std::mem::transmute(*vt.byte_add(PROP_IMPORT_TEXT_VTABLE)) };
                            for (k_lower, idx_opt, val) in kv {
                                let matched = k_lower == &pname_l
                                    || k_lower == pname_nob
                                    || (k_lower.starts_with('b') && &k_lower[1..] == pname_nob);
                                if !matched {
                                    continue;
                                }
                                let idx = idx_opt.unwrap_or(0);
                                if idx >= array_dim {
                                    continue;
                                }
                                let formatted: String;
                                let use_val = if is_int && val.contains('.') {
                                    if let Ok(fv) = val.parse::<f64>() {
                                        formatted = format!("{}", fv.round() as i64);
                                        formatted.as_str()
                                    } else {
                                        val.as_str()
                                    }
                                } else {
                                    val.as_str()
                                };
                                let data_ptr = obj + (offset as usize) + idx * elem_size;
                                let wide: Vec<u32> = use_val.chars().map(|c| c as u32).chain([0]).collect();
                                let res = import_fn(prop, wide.as_ptr(), data_ptr, 0, obj, gwarn);
                                if !res.is_null() {
                                    let label = match idx_opt {
                                        Some(i) => format!("{pname}[{i}]"),
                                        None => pname.clone(),
                                    };
                                    if !applied.contains(&label) {
                                        applied.push(label);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            prop = next;
        }
    }

    #[derive(Default)]
    struct RetroCounts {
        game_state_synced: bool,
        world_settings_synced: bool,
        players_rescaled: usize,
        tamed_dinos_rescaled: usize,
        wild_dinos_rescaled: usize,
        spoil_items_recalced: usize,
        stacks_updated: usize,
        stacks_split: usize,
        babies_rescaled: usize,
        mating_rescaled: usize,
        dropped_items_rescaled: usize,
        corpses_rescaled: usize,
        fuel_containers_rescaled: usize,
        spawners_scaled: usize,
        engrams_unlocked: usize,
        xp_caps_updated: usize,
    }

    struct State {
        last_check: Option<Instant>,
        last_mtime: (u64, u32),
        prev_raw: Option<BTreeMap<String, String>>,
        prev_eff: Option<BTreeMap<String, String>>,
        prop_cache: HashMap<(usize, &'static str), Option<usize>>,
        bool_cache: HashMap<(usize, &'static str), Option<(usize, u8)>>,
        isa_cache: HashMap<(usize, &'static str), bool>,
    }

    impl State {
        fn new() -> Self {
            Self {
                last_check: None,
                last_mtime: (0, 0),
                prev_raw: None,
                prev_eff: None,
                prop_cache: HashMap::with_capacity(256),
                bool_cache: HashMap::with_capacity(64),
                isa_cache: HashMap::with_capacity(256),
            }
        }
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::new());
    }

    fn value_changed(prev: Option<&BTreeMap<String, String>>, cur: &BTreeMap<String, String>, key: &str) -> bool {
        match prev {
            None => true,
            Some(p) => p.get(key) != cur.get(key),
        }
    }

    fn any_prefix_changed(prev: Option<&BTreeMap<String, String>>, cur: &BTreeMap<String, String>, prefix: &str) -> bool {
        let Some(p) = prev else { return true };
        for (k, v) in cur {
            if k.starts_with(prefix) && p.get(k) != Some(v) {
                return true;
            }
        }
        for (k, v) in p {
            if k.starts_with(prefix) && cur.get(k) != Some(v) {
                return true;
            }
        }
        false
    }

    fn eff_ratio(prev: Option<&BTreeMap<String, String>>, cur: &BTreeMap<String, String>, key: &str, def: f32) -> Option<(f32, f32)> {
        let p = prev?;
        let old_v = f32_of(p, key, def);
        let new_v = f32_of(cur, key, def);
        if old_v > 0.0 && new_v > 0.0 && (new_v - old_v).abs() > 1e-6 {
            Some((new_v / old_v, new_v))
        } else {
            None
        }
    }

    unsafe fn read_f32_12(
        obj: usize,
        field: &'static str,
        pc: &mut HashMap<(usize, &'static str), Option<usize>>,
    ) -> Option<[f32; 12]> {
        let off = unsafe { prop_offset(obj, field, pc) }?;
        let mut out = [0.0f32; 12];
        unsafe { std::ptr::copy_nonoverlapping((obj + off) as *const f32, out.as_mut_ptr(), 12) };
        Some(out)
    }

    unsafe fn read_u8_12(
        obj: usize,
        field: &'static str,
        pc: &mut HashMap<(usize, &'static str), Option<usize>>,
    ) -> Option<[u8; 12]> {
        let off = unsafe { prop_offset(obj, field, pc) }?;
        let mut out = [0u8; 12];
        unsafe { std::ptr::copy_nonoverlapping((obj + off) as *const u8, out.as_mut_ptr(), 12) };
        Some(out)
    }

    unsafe fn sync_replicated_status_arrays(
        sc: usize,
        pc: &mut HashMap<(usize, &'static str), Option<usize>>,
    ) {
        let _ = unsafe { call_by_name(sc, "ServerSyncReplicatedValues") };
        let copy12 = |src_name: &'static str, dst_name: &'static str, pc: &mut HashMap<(usize, &'static str), Option<usize>>| {
            if let (Some(so), Some(do_)) = (unsafe { prop_offset(sc, src_name, pc) }, unsafe { prop_offset(sc, dst_name, pc) }) {
                unsafe {
                    std::ptr::copy_nonoverlapping((sc + so) as *const f32, (sc + do_) as *mut f32, 12);
                }
            }
        };
        copy12("MaxStatusValues", "ReplicatedGlobalMaxStatusValues", pc);
        copy12("BaseLevelMaxStatusValues", "ReplicatedBaseLevelMaxStatusValues", pc);
        copy12("CurrentStatusValues", "ReplicatedCurrentStatusValues", pc);
        copy12("CurrentStatusValues", "ReplicatedGlobalCurrentStatusValues", pc);
    }

    unsafe fn rescale_character_stats(
        actor: usize,
        sc: usize,
        is_player: bool,
        pc: &mut HashMap<(usize, &'static str), Option<usize>>,
    ) -> bool {
        let old_max = unsafe { read_f32_12(sc, "MaxStatusValues", pc) };
        let old_cur = unsafe { read_f32_12(sc, "CurrentStatusValues", pc) };
        if !unsafe { rescale_all_stats(sc) } {
            return false;
        }
        // Preserve fill ratio for pool stats (Health=0, Stamina=1, Oxygen=3, Food=4, Water=5)
        // when max grows; never alter Torpidity(2) or carried Weight(7).
        if let (Some(om), Some(oc), Some(nm), Some(cur_off)) = (
            old_max,
            old_cur,
            unsafe { read_f32_12(sc, "MaxStatusValues", pc) },
            unsafe { prop_offset(sc, "CurrentStatusValues", pc) },
        ) {
            let cur_ptr = (sc + cur_off) as *mut f32;
            for idx in [0usize, 1, 3, 4, 5] {
                if om[idx] > 0.01 && nm[idx] > om[idx] + 0.001 {
                    let ratio = (oc[idx] / om[idx]).clamp(0.0, 1.0);
                    unsafe { *cur_ptr.add(idx) = nm[idx] * ratio };
                }
            }
            if is_player {
                unsafe { *cur_ptr.add(10) = nm[10] };
            }
        }
        unsafe { sync_replicated_status_arrays(sc, pc) };
        unsafe { force_net_update(actor) };
        true
    }

    /// Syncs `item->SpoilingTime` from its CDO base × `global_spoil_mult` before
    /// `RecalcSpoilingTime` so the new multiplier applies on this exact tick instead of
    /// waiting for the next `UpdatedItem` pass.
    unsafe fn sync_item_base_spoil_time(
        item: usize,
        global_spoil_mult: f32,
        pc: &mut HashMap<(usize, &'static str), Option<usize>>,
    ) {
        if global_spoil_mult <= 0.0 {
            return;
        }
        let Some(spoil_off) = (unsafe { prop_offset(item, "SpoilingTime", pc) }) else {
            return;
        };
        let cls = unsafe { *((item + OBJ_CLASS) as *const usize) };
        if cls < 0x10000 {
            return;
        }
        let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
        if cdo < 0x10000 {
            return;
        }
        let cdo_spoil = unsafe { *((cdo + spoil_off) as *const f32) };
        if cdo_spoil > 0.0 {
            unsafe { *((item + spoil_off) as *mut f32) = cdo_spoil * global_spoil_mult };
        }
    }

    unsafe fn fixup_inventory(
        inv: usize,
        world_time: f64,
        do_spoil: bool,
        global_spoil_mult: f32,
        do_stacks: bool,
        retro: &mut RetroCounts,
        pc: &mut HashMap<(usize, &'static str), Option<usize>>,
    ) {
        if !unsafe { is_valid_uobj(inv) } {
            return;
        }
        for arr_name in ["InventoryItems", "EquippedItems"] {
            let Some(arr_off) = (unsafe { prop_offset(inv, arr_name, pc) }) else {
                continue;
            };
            let data = unsafe { *((inv + arr_off) as *const *const usize) };
            let num = unsafe { *((inv + arr_off + 8) as *const i32) };
            if data.is_null() || num <= 0 || num > 10_000 {
                continue;
            }
            // Snapshot item pointers first because splitting stacks can reallocate InventoryItems.
            let items: Vec<usize> = (0..(num as usize))
                .map(|i| unsafe { *data.add(i) })
                .filter(|&it| unsafe { is_valid_uobj(it) })
                .collect();

            for item in items {
                let mut touched = false;
                if do_spoil {
                    if let (Some(next_spoil), Some(last_spoil)) = (
                        unsafe { prop_get::<f64>(item, "NextSpoilingTime", pc) },
                        unsafe { prop_get::<f64>(item, "LastSpoilingTime", pc) },
                    ) {
                        if next_spoil > world_time && last_spoil > 0.01 {
                            let frac = ((next_spoil - world_time) / last_spoil).clamp(0.0, 1.0) as f32;
                            unsafe { sync_item_base_spoil_time(item, global_spoil_mult, pc) };
                            if unsafe { recalc_spoiling_time(item, world_time, frac, inv) } {
                                retro.spoil_items_recalced += 1;
                                touched = true;
                            }
                        }
                    }
                }
                if do_stacks {
                    if let (Some(qty), Some(new_max)) = (
                        unsafe { prop_get::<i32>(item, "ItemQuantity", pc) },
                        unsafe { get_max_item_quantity(item) },
                    ) {
                        if new_max >= 1 {
                            if arr_name == "InventoryItems" && qty > new_max {
                                let item_id = unsafe { std::ptr::read_unaligned((item + PRIMAL_ITEM_ID_OFF) as *const u64) };
                                if item_id != 0 {
                                    let mut remaining = qty;
                                    let mut guards = 0;
                                    while remaining > new_max && guards < 64 {
                                        let chunk = (remaining - new_max).min(new_max);
                                        if !unsafe { split_item_stack(inv, item_id, chunk) } {
                                            break;
                                        }
                                        remaining -= chunk;
                                        retro.stacks_split += 1;
                                        guards += 1;
                                    }
                                }
                            }
                            retro.stacks_updated += 1;
                            touched = true;
                        }
                    }
                }
                if touched {
                    let _ = unsafe { call_by_name(item, "UpdatedItem 0") };
                }
            }
        }
    }

    unsafe fn write_diag_snapshot(
        dir: &Path,
        gm: usize,
        gs: usize,
        ws: usize,
        world_time: f64,
        actors: &[usize],
        st: &mut State,
    ) {
        let mut players_json = Vec::new();
        let mut tames_json = Vec::new();
        let mut wild_sample_json = Vec::new();
        let mut sample_items_json = Vec::new();
        let mut dropped_json = Vec::new();
        let mut fuel_json = Vec::new();
        let mut spawner_desired_sum: i64 = 0;
        let mut spawner_count: usize = 0;

        let fmt_f = |arr: Option<[f32; 12]>| -> String {
            match arr {
                Some(v) => format!("[{}]", v.iter().map(|x| format!("{x:.2}")).collect::<Vec<_>>().join(",")),
                None => "null".into(),
            }
        };
        let fmt_u = |arr: Option<[u8; 12]>| -> String {
            match arr {
                Some(v) => format!("[{}]", v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",")),
                None => "null".into(),
            }
        };

        for &a in actors {
            let is_player = unsafe { is_a(a, "ShooterCharacter", &mut st.isa_cache) };
            let is_dino = !is_player && unsafe { is_a(a, "PrimalDinoCharacter", &mut st.isa_cache) };
            if is_player {
                let pname = unsafe { prop_offset(a, "PlayerName", &mut st.prop_cache) }
                    .map(|o| unsafe { read_fstring(a + o) })
                    .unwrap_or_default();
                let sc = unsafe { prop_get::<usize>(a, "MyCharacterStatusComponent", &mut st.prop_cache) }.unwrap_or(0);
                let maxs = if sc != 0 { unsafe { read_f32_12(sc, "MaxStatusValues", &mut st.prop_cache) } } else { None };
                let curs = if sc != 0 { unsafe { read_f32_12(sc, "CurrentStatusValues", &mut st.prop_cache) } } else { None };
                let pts = if sc != 0 { unsafe { read_u8_12(sc, "NumberOfLevelUpPointsApplied", &mut st.prop_cache) } } else { None };
                let max_xp = if sc != 0 { unsafe { prop_get::<f32>(sc, "MaxExperiencePoints", &mut st.prop_cache) }.unwrap_or(0.0) } else { 0.0 };
                players_json.push(format!(
                    "{{\"name\":\"{}\",\"max\":{},\"cur\":{},\"pts\":{},\"max_xp\":{max_xp:.1}}}",
                    pname.replace('"', "\\\""),
                    fmt_f(maxs),
                    fmt_f(curs),
                    fmt_u(pts),
                ));
            } else if is_dino {
                let team = unsafe { prop_get::<i32>(a, "TargetingTeam", &mut st.prop_cache) }.unwrap_or(0);
                let cls = unsafe { *((a + OBJ_CLASS) as *const usize) };
                let cname = if cls >= 0x10000 {
                    reflect::name(unsafe { *((cls + FIELD_NAME) as *const i32) }).unwrap_or_else(|| "Unknown".into())
                } else {
                    "Unknown".into()
                };
                let sc = unsafe { prop_get::<usize>(a, "MyCharacterStatusComponent", &mut st.prop_cache) }.unwrap_or(0);
                if team >= 50_000 {
                    let maxs = if sc != 0 { unsafe { read_f32_12(sc, "MaxStatusValues", &mut st.prop_cache) } } else { None };
                    let pts_w = if sc != 0 { unsafe { read_u8_12(sc, "NumberOfLevelUpPointsApplied", &mut st.prop_cache) } } else { None };
                    let pts_t = if sc != 0 { unsafe { read_u8_12(sc, "NumberOfLevelUpPointsAppliedTamed", &mut st.prop_cache) } } else { None };
                    let imprint = if sc != 0 { unsafe { prop_get::<f32>(sc, "DinoImprintingQuality", &mut st.prop_cache) }.unwrap_or(0.0) } else { 0.0 };
                    let max_xp = if sc != 0 { unsafe { prop_get::<f32>(sc, "MaxExperiencePoints", &mut st.prop_cache) }.unwrap_or(0.0) } else { 0.0 };
                    let is_baby = unsafe { prop_get_bool(a, "bIsBaby", &mut st.bool_cache) }.unwrap_or(false);
                    let baby_age = unsafe { prop_get::<f32>(a, "BabyAge", &mut st.prop_cache) }.unwrap_or(1.0);
                    let next_cuddle = unsafe { prop_get::<f64>(a, "BabyNextCuddleTime", &mut st.prop_cache) }.unwrap_or(0.0);
                    let cuddle_rem = if next_cuddle > world_time { next_cuddle - world_time } else { 0.0 };
                    let next_mate = unsafe { prop_get::<f64>(a, "NextAllowedMatingTime", &mut st.prop_cache) }.unwrap_or(0.0);
                    let mate_rem = if next_mate > world_time { next_mate - world_time } else { 0.0 };
                    tames_json.push(format!(
                        "{{\"class\":\"{}\",\"max\":{},\"pts_wild\":{},\"pts_tamed\":{},\"imprint\":{imprint:.3},\"max_xp\":{max_xp:.1},\"is_baby\":{is_baby},\"baby_age\":{baby_age:.4},\"cuddle_rem_s\":{cuddle_rem:.1},\"mating_rem_s\":{mate_rem:.1}}}",
                        cname.replace('"', "\\\""),
                        fmt_f(maxs),
                        fmt_u(pts_w),
                        fmt_u(pts_t),
                    ));
                } else if wild_sample_json.len() < 8 {
                    let maxs = if sc != 0 { unsafe { read_f32_12(sc, "MaxStatusValues", &mut st.prop_cache) } } else { None };
                    let pts_w = if sc != 0 { unsafe { read_u8_12(sc, "NumberOfLevelUpPointsApplied", &mut st.prop_cache) } } else { None };
                    if let Some(p) = pts_w {
                        if p.iter().any(|&v| v > 0) {
                            wild_sample_json.push(format!(
                                "{{\"class\":\"{}\",\"max\":{},\"pts_wild\":{}}}",
                                cname.replace('"', "\\\""),
                                fmt_f(maxs),
                                fmt_u(pts_w),
                            ));
                        }
                    }
                }
            } else if unsafe { is_a(a, "NPCZoneManager", &mut st.isa_cache) } {
                if let Some(min_off) = unsafe { prop_offset(a, "MinDesiredNumberOfNPC", &mut st.prop_cache) } {
                    let cur_n = unsafe { *((a + min_off + ZONE_USE_DESIRED_DELTA) as *const i32) };
                    if cur_n > 0 {
                        spawner_desired_sum += cur_n as i64;
                        spawner_count += 1;
                    }
                }
            } else if unsafe { is_a(a, "DroppedItem", &mut st.isa_cache) } && dropped_json.len() < 8 {
                let dest = unsafe { prop_get::<f64>(a, "DroppedItemDestructionTime", &mut st.prop_cache) }.unwrap_or(0.0);
                let rem = if dest > world_time { dest - world_time } else { 0.0 };
                dropped_json.push(format!("{{\"decomp_rem_s\":{rem:.1}}}"));
            } else if unsafe { is_a(a, "PrimalStructureItemContainer", &mut st.isa_cache) } && fuel_json.len() < 8 {
                if unsafe { prop_get_bool(a, "bHasFuel", &mut st.bool_cache) }.unwrap_or(false) {
                    let cache_t = unsafe { prop_get::<f64>(a, "CurrentFuelTimeCache", &mut st.prop_cache) }.unwrap_or(0.0);
                    if cache_t > 0.0 {
                        fuel_json.push(format!("{{\"fuel_cache_s\":{cache_t:.1}}}"));
                    }
                }
            }

            if sample_items_json.len() < 24 && !(is_dino && unsafe { prop_get::<i32>(a, "TargetingTeam", &mut st.prop_cache) }.unwrap_or(0) < 50_000) {
                if let Some(inv) = unsafe { prop_get::<usize>(a, "MyInventoryComponent", &mut st.prop_cache) }.filter(|&p| unsafe { is_valid_uobj(p) }) {
                    if let Some(arr_off) = unsafe { prop_offset(inv, "InventoryItems", &mut st.prop_cache) } {
                        let data = unsafe { *((inv + arr_off) as *const *const usize) };
                        let num = unsafe { *((inv + arr_off + 8) as *const i32) };
                        if !data.is_null() && num > 0 && num < 5000 {
                            for i in 0..(num as usize) {
                                if sample_items_json.len() >= 24 {
                                    break;
                                }
                                let it = unsafe { *data.add(i) };
                                if !unsafe { is_valid_uobj(it) } {
                                    continue;
                                }
                                let icls = unsafe { *((it + OBJ_CLASS) as *const usize) };
                                let iname = reflect::name(unsafe { *((icls + FIELD_NAME) as *const i32) }).unwrap_or_default();
                                let qty = unsafe { prop_get::<i32>(it, "ItemQuantity", &mut st.prop_cache) }.unwrap_or(0);
                                let max_q = unsafe { get_max_item_quantity(it) }.unwrap_or(0);
                                let next_s = unsafe { prop_get::<f64>(it, "NextSpoilingTime", &mut st.prop_cache) }.unwrap_or(0.0);
                                let last_s = unsafe { prop_get::<f64>(it, "LastSpoilingTime", &mut st.prop_cache) }.unwrap_or(0.0);
                                if max_q > 1 || next_s > world_time {
                                    let rem = if next_s > world_time { next_s - world_time } else { 0.0 };
                                    sample_items_json.push(format!(
                                        "{{\"class\":\"{}\",\"qty\":{qty},\"max_qty\":{max_q},\"spoil_rem_s\":{rem:.1},\"spoil_dur_s\":{last_s:.1}}}",
                                        iname.replace('"', "\\\""),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }

        let gm_stack = unsafe { prop_get::<f32>(gm, "ItemStackSizeMultiplier", &mut st.prop_cache) }.unwrap_or(0.0);
        let gs_stack = if gs != 0 { unsafe { prop_get::<f32>(gs, "ItemStackSizeMultiplier", &mut st.prop_cache) }.unwrap_or(0.0) } else { 0.0 };
        let gs_crosshair = if gs != 0 { unsafe { prop_get_bool(gs, "bServerCrosshair", &mut st.bool_cache) }.unwrap_or(false) } else { false };
        let gs_flyer_spd = if gs != 0 { unsafe { prop_get_bool(gs, "bAllowFlyerSpeedLeveling", &mut st.bool_cache) }.unwrap_or(false) } else { false };
        let gs_spoil = if gs != 0 { unsafe { prop_get::<f32>(gs, "GlobalSpoilingTimeMultiplier", &mut st.prop_cache) }.unwrap_or(0.0) } else { 0.0 };
        let gs_hatch = if gs != 0 { unsafe { prop_get::<f32>(gs, "EggHatchSpeedMultiplier", &mut st.prop_cache) }.unwrap_or(0.0) } else { 0.0 };
        let gs_pickup = if gs != 0 { unsafe { prop_get_bool(gs, "bAlwaysAllowStructurePickup", &mut st.bool_cache) }.unwrap_or(false) } else { false };
        let gs_map_pin = if gs != 0 { unsafe { prop_get_bool(gs, "bMapPlayerLocation", &mut st.bool_cache) }.unwrap_or(false) } else { false };
        let gs_third = if gs != 0 { unsafe { prop_get_bool(gs, "bAllowThirdPersonPlayer", &mut st.bool_cache) }.unwrap_or(false) } else { false };
        let gs_cave = if gs != 0 { unsafe { prop_get_bool(gs, "bAllowCaveBuildingPvE", &mut st.bool_cache) }.unwrap_or(false) } else { false };
        let gs_nocoll = if gs != 0 { unsafe { prop_get_bool(gs, "bDisableStructurePlacementCollision", &mut st.bool_cache) }.unwrap_or(false) } else { false };
        let ws_day = if ws != 0 { unsafe { prop_get::<f32>(ws, "DayTimeSpeedScale", &mut st.prop_cache) }.unwrap_or(0.0) } else { 0.0 };
        let gs_day = if gs != 0 { unsafe { prop_get::<f32>(gs, "DayTimeSpeedScale", &mut st.prop_cache) }.unwrap_or(0.0) } else { 0.0 };

        let json = format!(
            "{{\"world_time\":{world_time:.1},\"gm_stack_mult\":{gm_stack:.2},\"gs_stack_mult\":{gs_stack:.2},\"gs_crosshair\":{gs_crosshair},\"gs_flyer_speed\":{gs_flyer_spd},\"gs_spoil_mult\":{gs_spoil:.2},\"gs_hatch_mult\":{gs_hatch:.2},\"gs_pickup\":{gs_pickup},\"gs_map_pin\":{gs_map_pin},\"gs_third_person\":{gs_third},\"gs_cave_pve\":{gs_cave},\"gs_no_collision\":{gs_nocoll},\"ws_day_scale\":{ws_day:.2},\"gs_day_scale\":{gs_day:.2},\"spawner_count\":{spawner_count},\"spawner_desired_sum\":{spawner_desired_sum},\"players\":[{}],\"tames\":[{}],\"wild_sample\":[{}],\"items\":[{}],\"dropped\":[{}],\"fuel\":[{}]}}\n",
            players_json.join(","),
            tames_json.join(","),
            wild_sample_json.join(","),
            sample_items_json.join(","),
            dropped_json.join(","),
            fuel_json.join(","),
        );
        let tmp = dir.join("live-diag.json.tmp");
        let dst = dir.join("live-diag.json");
        if std::fs::write(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, &dst);
        }
    }

    pub fn tick(dir: &Path, gm_hint: usize) {
        let now = Instant::now();
        let kv_path = dir.join("live-settings.kv");
        let diag_req = dir.join("live-diag.req");

        let (kv_changed, mtime, force_diag) = STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if let Some(t) = st.last_check {
                if now.duration_since(t).as_millis() < 150 {
                    return (false, (0, 0), false);
                }
            }
            st.last_check = Some(now);
            let want_req = diag_req.exists();
            let mt = std::fs::metadata(&kv_path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| (d.as_secs(), d.subsec_nanos()));
            let changed = match mt {
                Some(m) if m != st.last_mtime => {
                    st.last_mtime = m;
                    true
                }
                _ => false,
            };
            (changed, mt.unwrap_or((0, 0)), want_req)
        });

        if !kv_changed && !force_diag {
            return;
        }
        if force_diag {
            let _ = std::fs::remove_file(&diag_req);
        }

        let (world, gm) = if gm_hint != 0 {
            (unsafe { get_world_from_actor(gm_hint) }, gm_hint)
        } else {
            let w = reflect::game_world();
            let g = if w >= 0x10000 {
                unsafe { *((w + UWORLD_AUTH_GAME_MODE) as *const usize) }
            } else {
                0
            };
            (w, g)
        };
        if !unsafe { is_valid_uobj(gm) } || world < 0x10000 {
            return;
        }

        if !kv_changed && force_diag {
            STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                let gs = unsafe { *((world + UWORLD_GAME_STATE) as *const usize) };
                let ws = unsafe { get_persistent_world_settings(world, &mut st.isa_cache) };
                let world_time = unsafe { *((world + UWORLD_TIME_SECONDS) as *const f64) };
                let actors = unsafe { collect_world_actors(world) };
                unsafe { write_diag_snapshot(dir, gm, gs, ws, world_time, &actors, &mut st) };
            });
            return;
        }

        let Ok(text) = std::fs::read_to_string(&kv_path) else {
            return;
        };
        let mut raw: BTreeMap<String, String> = BTreeMap::new();
        let mut want_diag = force_diag;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('#') {
                if line.contains("dump-diag") {
                    want_diag = true;
                }
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let k = k.trim();
            let v = v.trim();
            if k.is_empty() || v.is_empty() {
                continue;
            }
            raw.insert(k.to_ascii_lowercase(), v.to_string());
        }

        let (kv, effective) = expand_kv_for_engine(&raw);
        let mut applied = Vec::new();
        let mut retro = RetroCounts::default();

        STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            let gs = unsafe { prop_get::<usize>(gm, "GameState", &mut st.prop_cache) }
                .filter(|&p| p >= 0x10000)
                .unwrap_or_else(|| unsafe { *((world + UWORLD_GAME_STATE) as *const usize) });
            let ws = unsafe { get_persistent_world_settings(world, &mut st.isa_cache) };

            // 1. Apply scalar UProperties to GameMode, WorldSettings, and replicated GameState.
            unsafe {
                apply_uprops_on_object(gm, &kv, &mut applied);
                if ws != 0 {
                    apply_uprops_on_object(ws, &kv, &mut applied);
                    force_net_update(ws);
                    retro.world_settings_synced = true;
                }
                if gs != 0 {
                    apply_uprops_on_object(gs, &kv, &mut applied);
                    force_net_update(gs);
                    retro.game_state_synced = true;
                }
            }

            // 2. Determine which retroactive passes to run.
            let gm_spoil_mult = unsafe { prop_get::<f32>(gm, "GlobalSpoilingTimeMultiplier", &mut st.prop_cache) };
            let prev_raw = st.prev_raw.as_ref();
            let prev_eff = st.prev_eff.as_ref();
            let is_first = prev_raw.is_none();

            let do_rescale_stats = is_first
                || any_prefix_changed(prev_eff, &effective, "perlevelstatsmultiplier_")
                || value_changed(prev_eff, &effective, "babyimprintingstatscalemultiplier")
                || value_changed(prev_eff, &effective, "disableimprintdinobuff")
                || value_changed(prev_raw, &raw, "busesingleplayersettings");

            let do_spoil = (is_first
                && (effective.contains_key("globalspoilingtimemultiplier")
                    || effective.contains_key("clampitemspoilingtimes")))
                || (!is_first
                    && (value_changed(prev_eff, &effective, "globalspoilingtimemultiplier")
                        || value_changed(prev_eff, &effective, "clampitemspoilingtimes")));
            let global_spoil_mult = effective
                .get("globalspoilingtimemultiplier")
                .and_then(|s| s.parse::<f32>().ok())
                .or(gm_spoil_mult)
                .unwrap_or(1.0)
                .max(0.01);
            let spoil_ratio = eff_ratio(prev_eff, &effective, "globalspoilingtimemultiplier", 1.0).map(|(r, _)| r);

            let do_stacks = (is_first && effective.contains_key("itemstacksizemultiplier"))
                || (!is_first && value_changed(prev_eff, &effective, "itemstacksizemultiplier"));

            let cuddle_ratio = eff_ratio(prev_eff, &effective, "babycuddleintervalmultiplier", 1.0);
            let mating_ratio = eff_ratio(prev_eff, &effective, "matingintervalmultiplier", 1.0).map(|(r, _)| r);
            let dino_count_ratio = eff_ratio(prev_eff, &effective, "dinocountmultiplier", 1.0).map(|(r, _)| r);
            let decomp_ratio = eff_ratio(prev_eff, &effective, "globalitemdecompositiontimemultiplier", 1.0).map(|(r, _)| r);
            let corpse_ratio = {
                let r1 = eff_ratio(prev_eff, &effective, "globalcorpsedecompositiontimemultiplier", 1.0).map(|(r, _)| r);
                let r2 = eff_ratio(prev_eff, &effective, "usecorpselifespanmultiplier", 1.0).map(|(r, _)| r);
                match (r1, r2) {
                    (Some(a), Some(b)) => Some(a * b),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                }
            };
            let fuel_ratio = eff_ratio(prev_eff, &effective, "fuelconsumptionintervalmultiplier", 1.0).map(|(r, _)| r);

            let unlock_engrams = !is_first
                && effective
                    .get("bautounlockallengrams")
                    .map(|s| parse_bool(s))
                    .unwrap_or(false)
                && value_changed(prev_eff, &effective, "bautounlockallengrams");

            let max_xp_player = if is_first || value_changed(prev_eff, &effective, "overridemaxexperiencepointsplayer") {
                effective
                    .get("overridemaxexperiencepointsplayer")
                    .and_then(|s| s.parse::<i32>().ok())
                    .filter(|&n| n > 0)
            } else {
                None
            };
            let max_xp_dino = if is_first || value_changed(prev_eff, &effective, "overridemaxexperiencepointsdino") {
                effective
                    .get("overridemaxexperiencepointsdino")
                    .and_then(|s| s.parse::<i32>().ok())
                    .filter(|&n| n > 0)
            } else {
                None
            };

            let need_actor_walk = do_rescale_stats
                || do_spoil
                || do_stacks
                || cuddle_ratio.is_some()
                || mating_ratio.is_some()
                || dino_count_ratio.is_some()
                || decomp_ratio.is_some()
                || corpse_ratio.is_some()
                || fuel_ratio.is_some()
                || max_xp_player.is_some()
                || max_xp_dino.is_some()
                || want_diag;

            let world_time = unsafe { *((world + UWORLD_TIME_SECONDS) as *const f64) };

            if need_actor_walk {
                let actors = unsafe { collect_world_actors(world) };
                for &a in &actors {
                    let is_player = unsafe { is_a(a, "ShooterCharacter", &mut st.isa_cache) };
                    let is_dino = !is_player && unsafe { is_a(a, "PrimalDinoCharacter", &mut st.isa_cache) };

                    if is_player || is_dino {
                        let team = if is_dino {
                            unsafe { prop_get::<i32>(a, "TargetingTeam", &mut st.prop_cache) }.unwrap_or(0)
                        } else {
                            50_000
                        };
                        let is_tamed = is_dino && team >= 50_000;

                        if let Some(ratio) = corpse_ratio {
                            if let Some(dest) = unsafe { prop_get::<f64>(a, "CorpseDestructionTime", &mut st.prop_cache) } {
                                if dest > world_time {
                                    let updated = world_time + ((dest - world_time) * (ratio as f64)).max(1.0);
                                    if unsafe { prop_set::<f64>(a, "CorpseDestructionTime", updated, &mut st.prop_cache) } {
                                        unsafe { force_net_update(a) };
                                        retro.corpses_rescaled += 1;
                                    }
                                }
                            }
                        }

                        let sc = unsafe { prop_get::<usize>(a, "MyCharacterStatusComponent", &mut st.prop_cache) }.unwrap_or(0);
                        if sc != 0 && unsafe { is_valid_uobj(sc) } {
                            if do_rescale_stats && (is_player || is_tamed || !is_first) {
                                if unsafe { rescale_character_stats(a, sc, is_player, &mut st.prop_cache) } {
                                    if is_player {
                                        retro.players_rescaled += 1;
                                    } else if is_tamed {
                                        retro.tamed_dinos_rescaled += 1;
                                    } else {
                                        retro.wild_dinos_rescaled += 1;
                                    }
                                }
                            }
                            if is_player {
                                if let Some(cap) = max_xp_player {
                                    if unsafe { prop_set::<f32>(sc, "MaxExperiencePoints", cap as f32, &mut st.prop_cache) } {
                                        unsafe { force_net_update(a) };
                                        retro.xp_caps_updated += 1;
                                    }
                                }
                            } else if is_tamed {
                                if let Some(cap) = max_xp_dino {
                                    if unsafe { prop_set::<f32>(sc, "MaxExperiencePoints", cap as f32, &mut st.prop_cache) } {
                                        unsafe { force_net_update(a) };
                                        retro.xp_caps_updated += 1;
                                    }
                                }
                            }
                        }

                        if is_tamed {
                            if let Some((ratio, new_mult)) = cuddle_ratio {
                                if unsafe { prop_get_bool(a, "bIsBaby", &mut st.bool_cache) }.unwrap_or(false) {
                                    if let Some(next_cuddle) = unsafe { prop_get::<f64>(a, "BabyNextCuddleTime", &mut st.prop_cache) } {
                                        if next_cuddle > world_time {
                                            let rem = (next_cuddle - world_time) * (ratio as f64);
                                            let max_rem = 28800.0 * (new_mult as f64);
                                            let updated = world_time + rem.min(max_rem).max(1.0);
                                            if unsafe { prop_set::<f64>(a, "BabyNextCuddleTime", updated, &mut st.prop_cache) } {
                                                unsafe { force_net_update(a) };
                                                retro.babies_rescaled += 1;
                                            }
                                        }
                                    }
                                }
                            }
                            if let Some(ratio) = mating_ratio {
                                if let Some(next_mate) = unsafe { prop_get::<f64>(a, "NextAllowedMatingTime", &mut st.prop_cache) } {
                                    if next_mate > world_time {
                                        let updated = world_time + ((next_mate - world_time) * (ratio as f64)).max(1.0);
                                        if unsafe { prop_set::<f64>(a, "NextAllowedMatingTime", updated, &mut st.prop_cache) } {
                                            unsafe { force_net_update(a) };
                                            retro.mating_rescaled += 1;
                                        }
                                    }
                                }
                            }
                        }
                    } else if unsafe { is_a(a, "DroppedItem", &mut st.isa_cache) } {
                        if let Some(ratio) = spoil_ratio {
                            if let Some(item) = unsafe { prop_get::<usize>(a, "MyItem", &mut st.prop_cache) }.filter(|&p| unsafe { is_valid_uobj(p) }) {
                                if let (Some(next_s), Some(last_s)) = (
                                    unsafe { prop_get::<f64>(item, "NextSpoilingTime", &mut st.prop_cache) },
                                    unsafe { prop_get::<f64>(item, "LastSpoilingTime", &mut st.prop_cache) },
                                ) {
                                    if next_s > world_time && last_s > 0.01 {
                                        let new_rem = ((next_s - world_time) * (ratio as f64)).max(1.0);
                                        let new_last = (last_s * (ratio as f64)).max(1.0);
                                        let _ = unsafe { prop_set::<f64>(item, "LastSpoilingTime", new_last, &mut st.prop_cache) };
                                        let _ = unsafe { prop_set::<f64>(item, "NextSpoilingTime", world_time + new_rem, &mut st.prop_cache) };
                                        let _ = unsafe { call_by_name(item, "UpdatedItem 0") };
                                        retro.spoil_items_recalced += 1;
                                    }
                                }
                            }
                        }
                        if let Some(ratio) = decomp_ratio {
                            if let Some(dest) = unsafe { prop_get::<f64>(a, "DroppedItemDestructionTime", &mut st.prop_cache) } {
                                if dest > world_time {
                                    let new_rem = ((dest - world_time) * (ratio as f64)).max(1.0);
                                    let updated = world_time + new_rem;
                                    if unsafe { prop_set::<f64>(a, "DroppedItemDestructionTime", updated, &mut st.prop_cache) } {
                                        let _ = unsafe { call_by_name(a, &format!("SetLifeSpan {new_rem:.2}")) };
                                        unsafe { force_net_update(a) };
                                        retro.dropped_items_rescaled += 1;
                                    }
                                }
                            }
                        }
                    } else if unsafe { is_a(a, "PrimalStructureItemContainer", &mut st.isa_cache) } {
                        if let Some(ratio) = fuel_ratio {
                            if unsafe { prop_get_bool(a, "bHasFuel", &mut st.bool_cache) }.unwrap_or(false) {
                                if let Some(fuel_t) = unsafe { prop_get::<f64>(a, "CurrentFuelTimeCache", &mut st.prop_cache) } {
                                    if fuel_t > 0.01 {
                                        let updated = (fuel_t * (ratio as f64)).max(1.0);
                                        if unsafe { prop_set::<f64>(a, "CurrentFuelTimeCache", updated, &mut st.prop_cache) } {
                                            unsafe { force_net_update(a) };
                                            retro.fuel_containers_rescaled += 1;
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(ratio) = corpse_ratio.or(decomp_ratio) {
                            let created = unsafe { prop_get::<f64>(a, "DeathCacheCreationTime", &mut st.prop_cache) }.unwrap_or(0.0);
                            if created > 0.0 {
                                if let Some(dest) = unsafe { prop_get::<f64>(a, "NetDestructionTime", &mut st.prop_cache) } {
                                    if dest > world_time {
                                        let updated = world_time + ((dest - world_time) * (ratio as f64)).max(1.0);
                                        if unsafe { prop_set::<f64>(a, "NetDestructionTime", updated, &mut st.prop_cache) } {
                                            unsafe { force_net_update(a) };
                                            retro.corpses_rescaled += 1;
                                        }
                                    }
                                }
                            }
                        }
                    } else if let Some(ratio) = dino_count_ratio {
                        if unsafe { is_a(a, "NPCZoneManager", &mut st.isa_cache) } {
                            if let Some(min_off) = unsafe { prop_offset(a, "MinDesiredNumberOfNPC", &mut st.prop_cache) } {
                                let ptr = (a + min_off + ZONE_USE_DESIRED_DELTA) as *mut i32;
                                let cur_n = unsafe { *ptr };
                                if cur_n > 0 {
                                    let next_n = ((cur_n as f32) * ratio).round().max(1.0) as i32;
                                    unsafe { *ptr = next_n };
                                    if let Some(max_n) = unsafe { prop_get::<i32>(a, "MaxNumberOfNPC", &mut st.prop_cache) } {
                                        if max_n > 0 {
                                            let next_max = ((max_n as f32) * ratio).round().max(1.0) as i32;
                                            let _ = unsafe { prop_set::<i32>(a, "MaxNumberOfNPC", next_max, &mut st.prop_cache) };
                                        }
                                    }
                                    retro.spawners_scaled += 1;
                                }
                            }
                        }
                    }

                    // Inventory fixups (spoil timers & stack sizes) on players, tamed dinos, and structures.
                    if (do_spoil || do_stacks)
                        && !(is_dino && unsafe { prop_get::<i32>(a, "TargetingTeam", &mut st.prop_cache) }.unwrap_or(0) < 50_000)
                    {
                        if let Some(inv) = unsafe { prop_get::<usize>(a, "MyInventoryComponent", &mut st.prop_cache) } {
                            if inv != 0 {
                                unsafe { fixup_inventory(inv, world_time, do_spoil, global_spoil_mult, do_stacks, &mut retro, &mut st.prop_cache) };
                            }
                        }
                    }
                }

                if want_diag {
                    unsafe { write_diag_snapshot(dir, gm, gs, ws, world_time, &actors, &mut st) };
                }
            }

            if unlock_engrams && gs != 0 {
                if let Some(pa_off) = unsafe { prop_offset(gs, "PlayerArray", &mut st.prop_cache) } {
                    let data = unsafe { *((gs + pa_off) as *const *const usize) };
                    let num = unsafe { *((gs + pa_off + 8) as *const i32) };
                    if !data.is_null() && num > 0 && num < 512 {
                        for i in 0..(num as usize) {
                            let ps = unsafe { *data.add(i) };
                            let pc = unsafe { prop_get::<usize>(ps, "Owner", &mut st.prop_cache) }.unwrap_or(0);
                            if pc != 0 && unsafe { call_by_name(pc, "GiveEngrams") } {
                                retro.engrams_unlocked += 1;
                            }
                        }
                    }
                }
            }

            st.prev_raw = Some(raw);
            st.prev_eff = Some(effective);
        });

        let list_json: Vec<String> = applied
            .iter()
            .map(|s| format!("\"{}\"", s.replace('"', "\\\"")))
            .collect();
        let receipt = format!(
            "{{\"mtime_s\":{},\"mtime_ns\":{},\"count\":{},\"applied\":[{}],\"retro\":{{\"game_state_synced\":{},\"world_settings_synced\":{},\"players_rescaled\":{},\"tamed_dinos_rescaled\":{},\"wild_dinos_rescaled\":{},\"spoil_items_recalced\":{},\"stacks_updated\":{},\"stacks_split\":{},\"babies_rescaled\":{},\"mating_rescaled\":{},\"dropped_items_rescaled\":{},\"corpses_rescaled\":{},\"fuel_containers_rescaled\":{},\"spawners_scaled\":{},\"engrams_unlocked\":{},\"xp_caps_updated\":{}}}}}\n",
            mtime.0,
            mtime.1,
            applied.len(),
            list_json.join(","),
            retro.game_state_synced,
            retro.world_settings_synced,
            retro.players_rescaled,
            retro.tamed_dinos_rescaled,
            retro.wild_dinos_rescaled,
            retro.spoil_items_recalced,
            retro.stacks_updated,
            retro.stacks_split,
            retro.babies_rescaled,
            retro.mating_rescaled,
            retro.dropped_items_rescaled,
            retro.corpses_rescaled,
            retro.fuel_containers_rescaled,
            retro.spawners_scaled,
            retro.engrams_unlocked,
            retro.xp_caps_updated,
        );
        for name in ["live-retro.json", "live-applied.json"] {
            let tmp = dir.join(format!("{name}.tmp"));
            let dst = dir.join(name);
            if std::fs::write(&tmp, &receipt).is_ok() {
                let _ = std::fs::rename(&tmp, &dst);
            }
        }
        eprintln!(
            "livemods: live-settings applied {} props (gs={} ws={} players={} tames={} wild={} spoil={} stacks={} split={} babies={} mating={} dropped={} corpses={} fuel={} spawners={} xp={} engrams={})",
            applied.len(),
            retro.game_state_synced,
            retro.world_settings_synced,
            retro.players_rescaled,
            retro.tamed_dinos_rescaled,
            retro.wild_dinos_rescaled,
            retro.spoil_items_recalced,
            retro.stacks_updated,
            retro.stacks_split,
            retro.babies_rescaled,
            retro.mating_rescaled,
            retro.dropped_items_rescaled,
            retro.corpses_rescaled,
            retro.fuel_containers_rescaled,
            retro.spawners_scaled,
            retro.xp_caps_updated,
            retro.engrams_unlocked,
        );
    }
}

#[cfg(target_os = "linux")]
pub use runtime::tick;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn singleplayer_expansion_is_exact_and_reversible() {
        let mut base = BTreeMap::new();
        base.insert("busesingleplayersettings".into(), "True".into());
        base.insert("tamingspeedmultiplier".into(), "2.0".into());
        base.insert("babymaturespeedmultiplier".into(), "2.0".into());
        base.insert("babycuddleintervalmultiplier".into(), "1.0".into());
        base.insert("cropgrowthspeedmultiplier".into(), "2.0".into());
        base.insert("perlevelstatsmultiplier_dinotamed[0]".into(), "1.0".into());

        let (_kv, eff) = expand_kv_for_engine(&base);
        assert!((f32_of(&eff, "tamingspeedmultiplier", 0.0) - 5.0).abs() < 1e-4);
        assert!((f32_of(&eff, "babymaturespeedmultiplier", 0.0) - 70.0).abs() < 1e-3);
        assert!((f32_of(&eff, "babycuddleintervalmultiplier", 0.0) - 0.17).abs() < 1e-4);
        assert!((f32_of(&eff, "cropgrowthspeedmultiplier", 0.0) - 8.0).abs() < 1e-4);
        assert!((f32_of(&eff, "perlevelstatsmultiplier_dinotamed[0]", 0.0) - 2.125).abs() < 1e-4);
        assert_eq!(eff.get("allowraiddinofeeding").map(String::as_str), Some("True"));
        assert_eq!(eff.get("ballowunlimitedrespecs").map(String::as_str), Some("True"));

        base.insert("busesingleplayersettings".into(), "False".into());
        let (_kv2, eff2) = expand_kv_for_engine(&base);
        assert!((f32_of(&eff2, "tamingspeedmultiplier", 0.0) - 2.0).abs() < 1e-4);
        assert!((f32_of(&eff2, "babymaturespeedmultiplier", 0.0) - 2.0).abs() < 1e-4);
        assert!((f32_of(&eff2, "perlevelstatsmultiplier_dinotamed_add[0]", 0.0) - 1.0).abs() < 1e-4);
        assert!((f32_of(&eff2, "perlevelstatsmultiplier_dinotamed_affinity[0]", 0.0) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn aliases_expand_to_internal_uproperty_names() {
        let mut raw = BTreeMap::new();
        raw.insert("showmapplayerlocation".into(), "True".into());
        raw.insert("allowthirdpersonplayer".into(), "False".into());
        raw.insert("overridestructureplatformprevention".into(), "True".into());
        raw.insert("globalvoicechat".into(), "True".into());
        raw.insert("dontalwaysnotifyplayerjoined".into(), "True".into());
        raw.insert("autosaveperiodminutes".into(), "10.0".into());
        raw.insert("overrideofficialdifficulty".into(), "5.0".into());
        raw.insert("difficultyoffset".into(), "1.0".into());

        let (kv, _) = expand_kv_for_engine(&raw);
        let has = |k: &str, v: &str| kv.iter().any(|(a, idx, b)| a == k && idx.is_none() && b == v);
        assert!(has("bmapplayerlocation", "True"));
        assert!(has("bserverallowthirdpersonplayer", "False"));
        assert!(has("ballowthirdpersonplayer", "False"));
        assert!(has("boveridestructureplatformprevention", "True"));
        assert!(has("bproximityvoicechat", "False"));
        assert!(has("bserveruselocalizedchat", "False"));
        assert!(has("balwaysnotifyplayerjoined", "False"));
        assert!(has("serversaveinterval", "600"));
        assert!(has("difficultyvaluemax", "5"));
        assert!(has("overridedifficultymax", "5"));
    }
}

//! Skeletal mesh tick/kinematics activation and octree nearby-character query for dedicated-server hitboxes.
use super::plan::AnimFlags;
use ark_server_abi::offsets::{
    CLASS_CDO, FMEMORY_FREE, MESH_FLAGS_874, MESH_FLAGS_A10, MESH_LAST_GAMEPLAY_RELEVANT_TIME_9A8,
    MESH_RELEVANT_LOAD_BYTES, MESH_RELEVANT_LOAD_SITE, OBJ_NAME, PROCESS_EVENT, PROP_LINK_NEXT, PROP_OFFSET,
    SET_COMP_TICK_ENABLED, SET_COMP_TICK_ENABLED_PROLOGUE, SLOT_PROCESS_EVENT, STRUCT_PROPERTY_LINK,
    TICK_BIT_CAN_EVER_TICK, WORLD_TIME_SINCE_BYTES, WORLD_TIME_SINCE_SITE, prologue_ok, read_tick_flags,
    write_tick_flags,
};
use ark_server_abi::reflect;
use ark_server_abi::world::{find_function, find_shooter_class};

pub fn check_tick_fn_prologue() -> bool {
    let ok = unsafe { prologue_ok(SET_COMP_TICK_ENABLED, &SET_COMP_TICK_ENABLED_PROLOGUE) };
    if !ok {
        eprintln!("livemods: netrate: SetComponentTickEnabled prologue mismatch; mesh tick enable skipped");
    }
    ok
}

pub fn check_rel_time_prologue() -> bool {
    let ok = unsafe {
        prologue_ok(WORLD_TIME_SINCE_SITE, &WORLD_TIME_SINCE_BYTES)
            && prologue_ok(MESH_RELEVANT_LOAD_SITE, &MESH_RELEVANT_LOAD_BYTES)
    };
    if !ok {
        eprintln!("livemods: netrate: TimeSince/IsMeshGameplayRelevant byte check failed; gameplay-relevant refresh skipped");
    }
    ok
}

pub fn read_anim_flags(c: usize) -> Option<AnimFlags> {
    let mesh = reflect::get::<usize>(c, "Mesh").filter(|&m| m != 0)?;
    let update_flag = reflect::get::<u8>(mesh, "MeshComponentUpdateFlag")?;
    let flags_874 = unsafe { *((mesh + MESH_FLAGS_874) as *const u32) };
    let flags_a10 = unsafe { *((mesh + MESH_FLAGS_A10) as *const u32) };
    let tick_flags_39 = unsafe { read_tick_flags(mesh) };
    Some(AnimFlags { update_flag, flags_874, flags_a10, tick_flags_39 })
}

pub fn apply_anim_enable(c: usize, cur: AnimFlags, tick_ok: bool) {
    let Some(mesh) = reflect::get::<usize>(c, "Mesh").filter(|&m| m != 0) else { return };
    let want = cur.enabled();
    if let Some(o) = reflect::offset(mesh, "MeshComponentUpdateFlag") {
        unsafe { *((mesh + o) as *mut u8) = want.update_flag };
    }
    unsafe {
        *((mesh + MESH_FLAGS_874) as *mut u32) = want.flags_874;
        *((mesh + MESH_FLAGS_A10) as *mut u32) = want.flags_a10;
        write_tick_flags(mesh, read_tick_flags(mesh) | TICK_BIT_CAN_EVER_TICK);
    }
    if tick_ok {
        let set_tick: extern "C" fn(usize, u8) = unsafe { std::mem::transmute(SET_COMP_TICK_ENABLED) };
        set_tick(mesh, 1);
    }
}

pub fn apply_anim_restore(c: usize, saved: AnimFlags, tick_ok: bool, clear_rel_time: bool) {
    let Some(mesh) = reflect::get::<usize>(c, "Mesh").filter(|&m| m != 0) else { return };
    let Some(cur) = read_anim_flags(c) else { return };
    let restored = AnimFlags::restore_from(cur, saved);
    if let Some(o) = reflect::offset(mesh, "MeshComponentUpdateFlag") {
        unsafe { *((mesh + o) as *mut u8) = restored.update_flag };
    }
    unsafe {
        *((mesh + MESH_FLAGS_874) as *mut u32) = restored.flags_874;
        *((mesh + MESH_FLAGS_A10) as *mut u32) = restored.flags_a10;
    }
    if tick_ok {
        let set_tick: extern "C" fn(usize, u8) = unsafe { std::mem::transmute(SET_COMP_TICK_ENABLED) };
        set_tick(mesh, if saved.was_tick_enabled() { 1 } else { 0 });
    }
    unsafe {
        let cur_tf = read_tick_flags(mesh);
        write_tick_flags(
            mesh,
            (cur_tf & !TICK_BIT_CAN_EVER_TICK) | (restored.tick_flags_39 & TICK_BIT_CAN_EVER_TICK),
        );
        if clear_rel_time {
            *((mesh + MESH_LAST_GAMEPLAY_RELEVANT_TIME_9A8) as *mut f64) = 0.0;
        }
    }
}

fn params_of(func: usize) -> Vec<(String, String, usize)> {
    let mut out = Vec::new();
    let mut p = unsafe { *((func + STRUCT_PROPERTY_LINK) as *const usize) };
    for _ in 0..64 {
        if p == 0 {
            break;
        }
        let name = reflect::name(unsafe { *((p + OBJ_NAME) as *const i32) }).unwrap_or_default();
        out.push((name, reflect::class_name(p), unsafe { *((p + PROP_OFFSET) as *const i32) } as usize));
        p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
    }
    out
}

/// Living characters (`APrimalCharacter`) within `radius` of `at`, via `UVictoryCore::FindNearbyCharactersOfClass`.
pub fn nearby_characters(world: usize, at: [f32; 3], radius: f32, logged_params: &mut bool) -> Vec<usize> {
    let vc = find_shooter_class("VictoryCore");
    let ch_cls = find_shooter_class("PrimalCharacter");
    if vc == 0 || ch_cls == 0 {
        return vec![];
    }
    let func = find_function(vc, "FindNearbyCharactersOfClass");
    let cdo = unsafe { *((vc + CLASS_CDO) as *const usize) };
    if func == 0 || cdo == 0 {
        return vec![];
    }
    let vt = unsafe { *(cdo as *const *const usize) };
    if unsafe { *vt.add(SLOT_PROCESS_EVENT) } != PROCESS_EVENT {
        return vec![];
    }
    let params = params_of(func);
    if !*logged_params {
        *logged_params = true;
        eprintln!("livemods: netrate: FindNearbyCharactersOfClass params {params:?}");
    }
    let mut buf = vec![0u64; 64];
    let base = buf.as_mut_ptr() as usize;
    let mut ret = None;
    let mut floats = 0;
    for (name, kind, off) in &params {
        if *off + 24 > 512 {
            return vec![];
        }
        let at_off = base + off;
        match kind.as_str() {
            "ObjectProperty" => unsafe { *(at_off as *mut usize) = world },
            "ClassProperty" => unsafe { *(at_off as *mut usize) = ch_cls },
            "StructProperty" => unsafe { *(at_off as *mut [f32; 3]) = at },
            "FloatProperty" if floats == 0 => {
                floats += 1;
                unsafe { *(at_off as *mut f32) = radius }
            }
            "ArrayProperty" if name == "ReturnValue" => ret = Some(*off),
            _ => {}
        }
    }
    let Some(ret) = ret else { return vec![] };
    let process: extern "C" fn(usize, usize, usize) = unsafe { std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT)) };
    process(cdo, func, base);
    let (data, n) = unsafe { (*((base + ret) as *const usize), *((base + ret + 8) as *const i32)) };
    let mut out = Vec::new();
    if data != 0 {
        for i in 0..n.clamp(0, 4096) as usize {
            let c = unsafe { *((data + i * 8) as *const usize) };
            if c != 0 && reflect::get_bool(c, "bIsDead") != Some(true) {
                out.push(c);
            }
        }
        let free: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
        free(data);
    }
    out
}

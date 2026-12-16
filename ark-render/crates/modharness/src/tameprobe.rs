//! Taming-speed probe (`tameprobe.req` -> `tameprobe.res`): spawn a wild dino, KO it,
//! and sample the fields that pace a tame (eat-check timestamps, affinity, torpor/food
//! status values) on a testmap with no player connected. Stage 69 measurement harness.
use ark_contracts::kv::{atomic_write_logged, json_escape};
use ark_contracts::paths::{TAMEPROBE_REQ, TAMEPROBE_RES};
use ark_server_abi::offsets::{ADD_NEW_ITEM, DESTROY_ACTOR, SPAWN_ACTOR, TICK_STASIS_FOR_CHARACTER, WORLD_TIME_SECONDS};
use ark_server_abi::reflect;
use ark_server_abi::ue::{FActorSpawnParameters, FRotator, FVector, is_valid_uobj};
use ark_server_abi::world::{actor_root_location, find_shooter_class, for_each_actor, game_world, load_class};
use std::path::Path;
use std::time::Instant;

/// `UPrimalCharacterStatusComponent` status indices (EStatusValue order).
const TORPOR_IDX: usize = 2;
const FOOD_IDX: usize = 4;

fn valid(p: usize) -> bool {
    p >= 0x10000 && unsafe { is_valid_uobj(p) }
}

fn status_comp(actor: usize) -> Option<usize> {
    reflect::get::<usize>(actor, "MyCharacterStatusComponent").filter(|&p| valid(p))
}

fn status_val(sc: usize, field: &'static str, idx: usize) -> Option<f32> {
    let off = reflect::offset(sc, field)?;
    Some(unsafe { *((sc + off + idx * 4) as *const f32) })
}

fn world_time(world: usize) -> f64 {
    if world < 0x10000 {
        return 0.0;
    }
    unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) }
}

/// Unstasis sweep around the actor so its tick runs on a playerless testmap (the caller
/// stands in for the taming player; real tames run unstasised next to the dino).
fn unstasis(world: usize, actor: usize) {
    if world < 0x10000 || actor < 0x10000 {
        return;
    }
    if let Some(at) = actor_root_location(actor) {
        let f: extern "C" fn(usize, usize, FVector) = unsafe { std::mem::transmute(TICK_STASIS_FOR_CHARACTER) };
        f(world, 0, at);
    }
}

fn find_dino(world: usize, substr: &str, probe_ptr: usize) -> Option<usize> {
    let want = substr.to_ascii_lowercase();
    if valid(probe_ptr)
        && reflect::is_a(probe_ptr, "PrimalDinoCharacter")
        && reflect::class_name(probe_ptr).to_ascii_lowercase().contains(&want)
    {
        return Some(probe_ptr);
    }
    let hits = |a: usize| {
        reflect::is_a(a, "PrimalDinoCharacter")
            && reflect::class_name(a).to_ascii_lowercase().contains(&want)
            && status_comp(a).is_some()
            && reflect::get::<usize>(a, "MyInventoryComponent").is_some_and(|p| valid(p))
    };
    let mut found = 0usize;
    for_each_actor(world, |a| {
        if found == 0 && hits(a) && !reflect::get_bool(a, "bIsDead").unwrap_or(false) {
            found = a;
        }
    });
    (found != 0).then_some(found)
}

fn call_tameable(actor: usize) -> String {
    // Reflective call: find_function (walking the class chain) + ProcessEvent.
    let mut func = ark_server_abi::world::find_function(actor, "SetCharacterStatusTameable");
    if func == 0 {
        use ark_server_abi::offsets::{OBJ_CLASS, STRUCT_SUPER};
        let mut cls = unsafe { *((actor + OBJ_CLASS) as *const usize) };
        for _ in 0..32 {
            if cls < 0x10000 {
                break;
            }
            func = ark_server_abi::world::find_function(cls, "SetCharacterStatusTameable");
            if func != 0 {
                break;
            }
            cls = unsafe { *((cls + STRUCT_SUPER) as *const usize) };
        }
    }
    if func == 0 {
        return "func=0".to_string();
    }
    // Param buffer sized/laid out from the function's own property offsets (capture_call pattern).
    use ark_server_abi::offsets::{
        PROP_ARRAY_DIM, PROP_ELEM_SIZE, PROP_LINK_NEXT, PROP_OFFSET, SLOT_PROCESS_EVENT, STRUCT_PROPERTY_LINK,
    };
    let mut size = 0usize;
    let mut offs: Vec<usize> = Vec::new();
    let mut p = unsafe { *((func + STRUCT_PROPERTY_LINK) as *const usize) };
    for _ in 0..16 {
        if p < 0x10000 {
            break;
        }
        let off = unsafe { *((p + PROP_OFFSET) as *const i32) } as usize;
        let elem = unsafe { *((p + PROP_ELEM_SIZE) as *const i32) } as usize;
        let dim = unsafe { *((p + PROP_ARRAY_DIM) as *const i32) }.max(1) as usize;
        if elem > 0 {
            offs.push(off);
            size = size.max(off + elem * dim);
        }
        p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
    }
    let mut buf = vec![0u64; size.div_ceil(8).max(1)];
    let base = buf.as_mut_ptr() as *mut u8;
    for (i, &off) in offs.iter().enumerate() {
        if i < 2 {
            unsafe { *base.add(off) = 1 }; // both bool params true (2nd gates inventory creation)
        }
    }
    unsafe {
        let vt = *(actor as *const *const usize);
        let process_event: extern "C" fn(usize, usize, usize) = std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT));
        process_event(actor, func, base as usize);
    }
    format!("func={func:x} size={size} offs={offs:?}")
}

fn sample_detail(world: usize, actor: usize) -> String {
    let sc = status_comp(actor);
    let f32v = |obj: usize, field: &'static str| {
        reflect::get::<f32>(obj, field)
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "?".into())
    };
    let mut s = format!(
        "name={} class={} team={} sleeping={} ctrl={} lvl={} aff={} req={} last_eat={} interval={} world_t={:.2}",
        reflect::obj_name(actor),
        reflect::class_name(actor),
        reflect::get::<i32>(actor, "TargetingTeam").unwrap_or(-1),
        reflect::get_bool(actor, "bIsSleeping").unwrap_or(false),
        reflect::read_prop_string(actor, "Controller").unwrap_or_else(|| "?".into()),
        sc.and_then(|c| reflect::get::<i32>(c, "BaseCharacterLevel"))
            .map(|v| v.to_string())
            .unwrap_or_else(|| "?".into()),
        f32v(actor, "CurrentTameAffinity"),
        f32v(actor, "RequiredTameAffinity"),
        reflect::get::<f64>(actor, "TamingLastFoodConsumptionTime")
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "?".into()),
        f32v(actor, "TamingFoodConsumeInterval"),
        world_time(world),
    );
    if let Some(c) = sc {
        for (label, idx) in [("torpor", TORPOR_IDX), ("food", FOOD_IDX)] {
            let cur = status_val(c, "CurrentStatusValues", idx)
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "?".into());
            let max = status_val(c, "MaxStatusValues", idx)
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "?".into());
            s.push_str(&format!(" {label}={cur}/{max}"));
        }
    }
    // Inventory contents (first 6 stacks): proves food presence/absence during a tame.
    if let Some(inv) = reflect::get::<usize>(actor, "MyInventoryComponent").filter(|&p| valid(p))
        && let Some(off) = reflect::offset(inv, "InventoryItems")
    {
        let data = unsafe { *((inv + off) as *const *const usize) };
        let num = unsafe { *((inv + off + 8) as *const i32) };
        let mut items = Vec::new();
        if !data.is_null() && num > 0 && num < 5000 {
            for i in 0..(num as usize).min(6) {
                let it = unsafe { *data.add(i) };
                if valid(it) {
                    items.push(format!(
                        "{}x{}",
                        reflect::get::<i32>(it, "ItemQuantity").unwrap_or(0),
                        reflect::class_name(it)
                    ));
                }
            }
        }
        s.push_str(&format!(" inv_num={num} inv=[{}]", items.join(",")));
    }
    s
}

pub fn handle(dir: &Path, probe_ptr: &mut usize, game_mode: usize) {
    let req_path = dir.join(TAMEPROBE_REQ);
    let Ok(raw) = std::fs::read_to_string(&req_path) else {
        return;
    };
    let _ = std::fs::remove_file(&req_path);

    let mut req_id = String::new();
    let mut steps_json = Vec::new();
    let mut all_ok = true;

    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (op, rest) = line.split_once(' ').unwrap_or((line, ""));
        if op == "id" {
            req_id = rest.trim().to_string();
            continue;
        }
        eprintln!("modharness: tameprobe {op} {rest}");
        let step_t0 = Instant::now();
        let world = game_world();
        let outcome: Result<String, String> = match op {
            "spawn" => {
                let mut parts = rest.split_whitespace();
                let path = parts.next().unwrap_or("");
                let level: i32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                let mut num = |def: f32| parts.next().and_then(|v| v.parse().ok()).unwrap_or(def);
                let (x, y, z) = (num(0.0), num(0.0), num(25000.0));
                if world == 0 {
                    Err("no UWorld".into())
                } else {
                    load_class(path).and_then(|cls| {
                        let loc = FVector { x, y, z };
                        let rot = FRotator::default();
                        let params = FActorSpawnParameters::no_fail(0x40);
                        let spawn_fn: extern "C" fn(
                            usize,
                            usize,
                            *const FVector,
                            *const FRotator,
                            *const FActorSpawnParameters,
                        ) -> usize = unsafe { std::mem::transmute(SPAWN_ACTOR) };
                        let actor = spawn_fn(world, cls, &loc, &rot, &params);
                        if actor == 0 {
                            return Err(format!("SpawnActor returned null for '{path}'"));
                        }
                        if level > 0
                            && let Some(off) = reflect::offset(actor, "AbsoluteBaseLevel")
                        {
                            unsafe { *((actor + off) as *mut i32) = level };
                        }
                        *probe_ptr = actor;
                        // Copy the inventory template class from the CDO (spawn skipped it).
                        if let Ok(cls2) = load_class(path) {
                            use ark_server_abi::offsets::CLASS_CDO;
                            let cdo = unsafe { *((cls2 + CLASS_CDO) as *const usize) };
                            let tmpl = unsafe { *((cdo + 0x1778) as *const usize) };
                            if tmpl != 0 {
                                unsafe { *((actor + 0x1778) as *mut usize) = tmpl };
                            }
                        }
                        // Run deferred BeginPlay now so status/inventory/controller exist
                        // before the KO/feed steps in the same request.
                        // BeginPlay by MAP EXACT Linux address (vtable[143]); SpawnDefaultController via vtable slot 361+1.
                        let begin_play: extern "C" fn(usize) = unsafe { std::mem::transmute(0xad73e0usize) };
                        begin_play(actor);
                        let bp_after = unsafe { *((actor + 0x14e4) as *const u32) };
                        let vt = unsafe { *(actor as *const usize) };
                        let bp_fn = unsafe { *((vt + (361 + 1) * 8) as *const usize) };
                        let spawn_ctrl: extern "C" fn(usize) = unsafe { std::mem::transmute(bp_fn) };
                        spawn_ctrl(actor);
                        // Creates the inventory component (deferred spawn left it null).
                        let tcall = call_tameable(actor);
                        unstasis(world, actor);
                        let bp = unsafe { *((actor + 0x14e4) as *const u32) };
                        let inv_ok = reflect::get::<usize>(actor, "MyInventoryComponent").is_some_and(|p| valid(p));
                        let role = reflect::offset(actor, "Role").map(|o| unsafe { *((actor + o) as *const u8) });
                        let dead = unsafe { *((actor + 0x8b8) as *const u8) } >> 5 & 1;
                        let tset = unsafe { *((actor + 0x1ef8) as *const u32) } >> 24 & 1;
                        // CanTame(0,false) gate bits (+0x14D6 0x10, +0x1F02 bit3), normally set by BeginPlay.
                        unsafe { *((actor + 0x14D6) as *mut u8) |= 0x10 };
                        unsafe { *((actor + 0x1F02) as *mut u8) |= 0x08 };
                        Ok(format!(
                            "actor={} class={} level_req={level} team={} bp={bp:#x} bp_after={bp_after:#x} bp_fn={bp_fn:x} inv={inv_ok} tcall={tcall} role={role:?} dead={dead} tset={tset} ctrl={}",
                            reflect::obj_name(actor),
                            reflect::class_name(actor),
                            reflect::get::<i32>(actor, "TargetingTeam").unwrap_or(-1),
                            reflect::read_prop_string(actor, "Controller").unwrap_or_else(|| "?".into())
                        ))
                    })
                }
            }
            "possess" => {
                // Link a fresh AI controller to the probe dino (direct field writes; the
                // playerless spawn path leaves Controller null, which stalls ServerSleepingTick).
                let substr = rest.trim();
                let dino = find_dino(world, substr, *probe_ptr);
                let cls = find_shooter_class("PrimalDinoAIController");
                match dino {
                    None => Err(format!("no dino matching '{substr}'")),
                    Some(actor) if cls == 0 => Err("no PrimalDinoAIController class".into()),
                    Some(actor) => {
                        let at = actor_root_location(actor).unwrap_or(FVector { x: -113100.0, y: 234913.0, z: -14000.0 });
                        let rot = FRotator::default();
                        let params = FActorSpawnParameters::no_fail(0x40);
                        let spawn_fn: extern "C" fn(usize, usize, *const FVector, *const FRotator, *const FActorSpawnParameters) -> usize =
                            unsafe { std::mem::transmute(SPAWN_ACTOR) };
                        let ctrl = spawn_fn(world, cls, &at, &rot, &params);
                        if ctrl == 0 {
                            Err("SpawnActor(controller) null".into())
                        } else {
                            let coff = reflect::offset(actor, "Controller");
                            let poff = reflect::offset(ctrl, "Pawn").or_else(|| reflect::offset(ctrl, "ControlledPawn"));
                            match (coff, poff) {
                                (Some(c), Some(p)) => {
                                    unsafe {
                                        *((actor + c) as *mut usize) = ctrl;
                                        *((ctrl + p) as *mut usize) = actor;
                                    }
                                    unstasis(world, actor);
                                    Ok(format!(
                                        "ctrl={} class={} :: {}",
                                        reflect::obj_name(ctrl),
                                        reflect::class_name(ctrl),
                                        sample_detail(world, actor)
                                    ))
                                }
                                _ => Err(format!("link offsets missing ctrl={coff:?} pawn={poff:?}")),
                            }
                        }
                    }
                }
            }
            "gate" => {
                // Call ServerSleepingTick's head gate: primary vtable slot at byte
                // 0x13F0 (Linux disasm ab5817), plus sleeping byte and words.
                let substr = rest.trim();
                match find_dino(world, substr, *probe_ptr) {
                    None => Err(format!("no dino matching '{substr}'")),
                    Some(actor) => {
                        let prim = unsafe { *(actor as *const usize) };
                        let fnptr = unsafe { *((prim + 0x13F0) as *const usize) };
                        let f: extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(fnptr) };
                        let r = f(actor);
                        let fn2 = unsafe { *((prim + 0x1B68) as *const usize) };
                        let f2: extern "C" fn(usize, usize, u8) -> u8 = unsafe { std::mem::transmute(fn2) };
                        let r2 = f2(actor, 0, 0);
                        let sleepb = unsafe { *((actor + 0x8A4) as *const u8) };
                        let word14e4 = unsafe { *((actor + 0x14E4) as *const u32) };
                        let word1500 = unsafe { *((actor + 0x1500) as *const u32) };
                        let word1f18 = unsafe { *((actor + 0x1F18) as *const u32) };
                        let b14d6 = unsafe { *((actor + 0x14D6) as *const u8) };
                        let b1f02 = unsafe { *((actor + 0x1F02) as *const u8) };
                        let teamid = unsafe { *((actor + 0x1808) as *const i32) };
                        let gsfn = {
                            let vt0 = unsafe { *(actor as *const usize) };
                            let getw: extern "C" fn(usize) -> usize =
                                unsafe { std::mem::transmute(*((vt0 + 0x110) as *const usize)) };
                            let w = getw(actor);
                            let gs = if w != 0 { unsafe { *((w + 0x128) as *const usize) } } else { 0 };
                            if gs == 0 {
                                -2
                            } else {
                                let vt2 = unsafe { *(gs as *const usize) };
                                let f3: extern "C" fn(usize, usize, usize) -> u8 =
                                    unsafe { std::mem::transmute(*((vt2 + 0xB60) as *const usize)) };
                                f3(gs, actor, 0) as i32
                            }
                        };
                        Ok(format!(
                            "gate={r} gate2={r2} fn={fnptr:x} fn2={fn2:x} gsfn={gsfn} b14d6={b14d6:#x} b1f02={b1f02:#x} teamid={teamid} sleepb={sleepb:#x} w14e4={word14e4:#x} w1500={word1500:#x} w1f18={word1f18:#x}"
                        ))
                    }
                }
            }
            "spawn2" => {
                // Engine spawner helper candidate (Linux 0xb025c0): deferred spawn +
                // level fields + FinishSpawning, mirroring APrimalDinoCharacter::SpawnDino.
                let mut parts = rest.split_whitespace();
                let path = parts.next().unwrap_or("");
                let level: i32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                if world == 0 {
                    Err("no UWorld".into())
                } else {
                    load_class(path).and_then(|cls| {
                        let loc = FVector { x: -113100.0, y: 234913.0, z: -14000.0 };
                        let rot = FRotator::default();
                        #[allow(clippy::too_many_arguments)]
                        type SpawnDino = unsafe extern "C" fn(
                            usize,
                            usize,
                            FVector,
                            FRotator,
                            f32,
                            i32,
                            bool,
                            bool,
                            i32,
                            bool,
                            f32,
                            i32,
                            bool,
                        ) -> usize;
                        let f: SpawnDino = unsafe { std::mem::transmute(0xb025c0usize) };
                        let actor = unsafe { f(world, cls, loc, rot, 1.0, 0, false, false, 0, false, 0.0, level, false) };
                        if actor == 0 {
                            Err("SpawnDino returned null".into())
                        } else {
                            *probe_ptr = actor;
                            unstasis(world, actor);
                            Ok(format!(
                                "actor={} class={} team={}",
                                reflect::obj_name(actor),
                                reflect::class_name(actor),
                                reflect::get::<i32>(actor, "TargetingTeam").unwrap_or(-1)
                            ))
                        }
                    })
                }
            }
            "foodtab" => {
                let substr = rest.trim();
                match find_dino(world, substr, *probe_ptr) {
                    None => Err(format!("no dino matching '{substr}'")),
                    Some(actor) => {
                        let fail = |m: &str| Err(m.to_string());
                        match reflect::get::<usize>(actor, "MyDinoSettingsCDO") {
                            None => fail("no settings cdo"),
                            Some(cdo) => {
                                let mut out = String::new();
                                for (label, off_name) in [("main", "FoodEffectivenessMultipliers"), ("extra", "ExtraFoodEffectivenessMultipliers")] {
                                    match reflect::offset(cdo, off_name) {
                                        None => out.push_str(&format!(" {label}=?")),
                                        Some(off) => {
                                            let data = unsafe { *((cdo + off) as *const usize) };
                                            let num = unsafe { *((cdo + off + 8) as *const i32) };
                                            out.push_str(&format!(" {label}[{num}]:"));
                                            if data != 0 && num > 0 && num < 64 {
                                                let parent = unsafe { *((data + 0x28) as *const usize) };
                                                let parent_cls = if parent != 0 { reflect::class_name(parent) } else { "?".into() };
                                                let aff = unsafe { *((data + 0x0C) as *const f32) };
                                                let ovr = unsafe { *((data + 0x10) as *const f32) };
                                                let cat = unsafe { *((data + 0x18) as *const i32) };
                                                let prio = unsafe { *((data + 0x28) as *const f32) };
                                                out.push_str(&format!(" aff={aff} ovr={ovr} cat={cat} prio={prio} parent={parent_cls}"));
                                            }
                                        }
                                    }
                                }
                                Ok(out)
                            }
                        }
                    }
                }
            }
            "bestfood" => {
                // Call GetBestInventoryFoodItem (Linux, verified via cluster + callees)
                // with the sleeping tick's argument shape; report result + out float.
                let substr = rest.trim();
                match find_dino(world, substr, *probe_ptr) {
                    None => Err(format!("no dino matching '{substr}'")),
                    Some(actor) => {
                        #[allow(clippy::too_many_arguments)]
                        type GetBest = unsafe extern "C" fn(usize, *mut f32, bool, bool, *mut usize, bool) -> usize;
                        let f: GetBest = unsafe { std::mem::transmute(0xab5ea0usize) };
                        let mut out_f: f32 = -1.0;
                        let mut out_item: usize = 0;
                        let r = unsafe { f(actor, &mut out_f, true, false, &mut out_item, false) };
                        Ok(format!(
                            "best={} class={} out_f={out_f}",
                            if r == 0 { "null".to_string() } else { reflect::obj_name(r) },
                            if r == 0 { "?".to_string() } else { reflect::class_name(r) }
                        ))
                    }
                }
            }
            "setmult" => {
                // Set AShooterGameMode::TamingSpeedMultiplier (+0x0CC4) on the testmap.
                let v: f32 = rest.trim().parse().unwrap_or(1.0);
                let gm2 = game_mode;
                if gm2 == 0 {
                    Err("no game mode".into())
                } else {
                    let before = unsafe { *((gm2 + 0x0CC4) as *const f32) };
                    unsafe { *((gm2 + 0x0CC4) as *mut f32) = v };
                    Ok(format!("mult {before}->{v} gm={gm2:x}"))
                }
            }
            "starve" => {
                let substr = rest.trim();
                match find_dino(world, substr, *probe_ptr) {
                    None => Err(format!("no dino matching '{substr}'")),
                    Some(actor) => match status_comp(actor) {
                        None => Err("no status component".into()),
                        Some(sc) => {
                            let (cur_off, max_off) = (
                                reflect::offset(sc, "CurrentStatusValues"),
                                reflect::offset(sc, "MaxStatusValues"),
                            );
                            match (cur_off, max_off) {
                                (Some(c), Some(m)) => {
                                    let fmax = unsafe { *((sc + m + FOOD_IDX * 4) as *const f32) };
                                    let target = (fmax - 400.0).max(0.0);
                                    unsafe { *((sc + c + FOOD_IDX * 4) as *mut f32) = target };
                                    Ok(format!("food->{target:.1}/{fmax:.1} :: {}", sample_detail(world, actor)))
                                }
                                _ => Err("status arrays missing".into()),
                            }
                        }
                    },
                }
            }
            "drive" => {
                // Call ServerSleepingTick N times then sample. N defaults to 1.
                let mut parts = rest.split_whitespace();
                let substr = parts.next().unwrap_or("");
                let n: i32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(1);
                match find_dino(world, substr, *probe_ptr) {
                    None => Err(format!("no dino matching '{substr}'")),
                    Some(actor) => {
                        let f: extern "C" fn(usize) = unsafe { std::mem::transmute(0xab5800usize) };
                        for _ in 0..n.max(0) {
                            unsafe { *((actor + 0x8A4) as *mut u8) |= 0x01 };
                            f(actor);
                        }
                        Ok(format!("drove {n} :: {}", sample_detail(world, actor)))
                    }
                }
            }
            "sleeptick" => {
                // Call ServerSleepingTick directly (Linux MAP EXACT 0xab5800): the eat
                // check the tame timer would run. Drives one eat step per call.
                let substr = rest.trim();
                match find_dino(world, substr, *probe_ptr) {
                    None => Err(format!("no dino matching '{substr}'")),
                    Some(actor) => {
                        let f: extern "C" fn(usize) = unsafe { std::mem::transmute(0xab5800usize) };
                        f(actor);
                        Ok(format!("slept :: {}", sample_detail(world, actor)))
                    }
                }
            }
            "feed" => {
                let mut parts = rest.split_whitespace();
                let substr = parts.next().unwrap_or("");
                let item_path = parts.next().unwrap_or("");
                let qty: f32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(1.0);
                match find_dino(world, substr, *probe_ptr) {
                    None => Err(format!("no dino matching '{substr}'")),
                    Some(actor) => match (
                        reflect::get::<usize>(actor, "MyInventoryComponent").filter(|&p| valid(p)),
                        load_class(item_path),
                    ) {
                        (Some(inv), Ok(item_cls)) => {
                            #[allow(clippy::too_many_arguments)]
                            type AddNewItem = unsafe extern "C" fn(
                                usize,
                                usize,
                                bool,
                                bool,
                                f32,
                                bool,
                                i32,
                                bool,
                                f32,
                                bool,
                                usize,
                                f32,
                                bool,
                                bool,
                            ) -> usize;
                            let add: AddNewItem = unsafe { std::mem::transmute(ADD_NEW_ITEM) };
                            // Mirrors the engine's own GiveItemToCharacter call site:
                            // arg7 (int) is ItemQuantity, arg11 class is null.
                            let item = unsafe {
                                add(
                                    item_cls,
                                    inv,
                                    false,
                                    false,
                                    0.0,
                                    false,
                                    qty.round() as i32,
                                    false,
                                    0.0,
                                    false,
                                    0,
                                    0.0,
                                    false,
                                    false,
                                )
                            };
                            Ok(format!(
                                "item={} class={} qty={} :: {}",
                                if item == 0 { "null".to_string() } else { reflect::obj_name(item) },
                                if item == 0 { "?".to_string() } else { reflect::class_name(item) },
                                if item == 0 { -1 } else { reflect::get::<i32>(item, "ItemQuantity").unwrap_or(-1) },
                                sample_detail(world, actor)
                            ))
                        }
                        (None, _) => Err("no inventory component".into()),
                        (_, Err(e)) => Err(e),
                    },
                }
            }
            "ko" | "sample" | "kill" => {
                let substr = rest.trim();
                match find_dino(world, substr, *probe_ptr) {
                    None => Err(format!("no dino matching '{substr}'")),
                    Some(actor) => {
                        unstasis(world, actor);
                        match op {
                            "ko" => match status_comp(actor) {
                                None => Err("no status component".into()),
                                Some(sc) => {
                                    let (cur_off, max_off) = (
                                        reflect::offset(sc, "CurrentStatusValues"),
                                        reflect::offset(sc, "MaxStatusValues"),
                                    );
                                    match (cur_off, max_off) {
                                        (Some(c), Some(m)) => {
                                            let before = unsafe { *((sc + c + TORPOR_IDX * 4) as *const f32) };
                                            let max = unsafe { *((sc + m + TORPOR_IDX * 4) as *const f32) };
                                            unsafe { *((sc + c + TORPOR_IDX * 4) as *mut f32) = max };
                                            // Back food off by 200 so the eat deficit gate passes.
                                            let fmax = unsafe { *((sc + m + FOOD_IDX * 4) as *const f32) };
                                            unsafe { *((sc + c + FOOD_IDX * 4) as *mut f32) = (fmax - 200.0).max(0.0) };
                                            // Force sleeping so ServerSleepingTick's IsSleeping gate passes.
                                            unsafe { *((actor + 0x8A4) as *mut u8) |= 0x01 };
                                            // CanTame's final check needs a non-zero TamingTeamID (Linux +0x1808);
                                            // a real player's first feed sets it.
                                            unsafe { *((actor + 0x1808) as *mut i32) = 50000 };
                                            unstasis(world, actor);
                                            Ok(format!(
                                                "torpor {before:.1}->{max:.1} team={} sleeping={}",
                                                reflect::get::<i32>(actor, "TargetingTeam").unwrap_or(-1),
                                                reflect::get_bool(actor, "bIsSleeping").unwrap_or(false)
                                            ))
                                        }
                                        _ => Err("status value arrays not found".into()),
                                    }
                                }
                            },
                            "sample" => Ok(sample_detail(world, actor)),
                            _ => {
                                let destroy_fn: extern "C" fn(usize, usize, bool, bool) -> bool =
                                    unsafe { std::mem::transmute(DESTROY_ACTOR) };
                                let destroyed = destroy_fn(world, actor, true, false);
                                if *probe_ptr == actor {
                                    *probe_ptr = 0;
                                }
                                Ok(format!("destroyed={destroyed}"))
                            }
                        }
                    }
                }
            }
            other => Err(format!("unknown tameprobe op '{other}'")),
        };
        let ms = step_t0.elapsed().as_secs_f64() * 1000.0;
        let (ok, detail) = match outcome {
            Ok(d) => (true, d),
            Err(e) => {
                all_ok = false;
                (false, e)
            }
        };
        steps_json.push(format!(
            "{{\"op\":\"{}\",\"ok\":{},\"ms\":{:.2},\"detail\":\"{}\"}}",
            json_escape(op),
            ok,
            ms,
            json_escape(&detail)
        ));
    }

    let body = format!(
        "{{\"id\":\"{}\",\"ok\":{},\"steps\":[{}]}}\n",
        json_escape(&req_id),
        all_ok,
        steps_json.join(",")
    );
    atomic_write_logged("modharness", &dir.join(TAMEPROBE_RES), &body);
}

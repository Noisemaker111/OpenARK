//! Scripted mod test runner (`modtest.req` -> `modtest.res`): mount, unload, gamedata, inspect, spawn, census.
use crate::rcon::{CachedClass, exec_command, get_ptr};
use ark_contracts::kv::{atomic_write_logged, json_escape};
use ark_contracts::paths::{MODTEST_REQ, MODTEST_RES};
use ark_server_abi::offsets::{CLASS_CDO, DESTROY_ACTOR, RESET_LOADERS, SPAWN_ACTOR, UOBJECT_RENAME};
use ark_server_abi::reflect;
use ark_server_abi::ue::{FActorSpawnParameters, FRotator, FVector, to_wide};
use ark_server_abi::world::{active_mod_ids, active_primal_game_data, find_object, game_world, load_class, mount_mods};
use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

fn unload_package_if_loaded(pkg_path: &str, seq: u64) -> bool {
    let pkg = find_object(pkg_path);
    if pkg == 0 {
        return false;
    }
    let reset: extern "C" fn(usize) = unsafe { std::mem::transmute(RESET_LOADERS) };
    reset(pkg);
    let rename: extern "C" fn(usize, *const u32, usize, u32) -> bool = unsafe { std::mem::transmute(UOBJECT_RENAME) };
    let new_name = to_wide(&format!("ModReloaded_{seq}"));
    // REN_DontCreateRedirectors (0x10) | REN_NonTransactional (0x08) | REN_ForceNoResetLoaders (0x04)
    rename(pkg, new_name.as_ptr(), 0, 0x1c)
}

pub fn handle_modtest(dir: &Path, reload_seq: &mut u64, cls_cache: &mut HashMap<usize, CachedClass>, game_mode: usize) {
    let req_path = dir.join(MODTEST_REQ);
    let Ok(raw) = std::fs::read_to_string(&req_path) else {
        return;
    };
    let _ = std::fs::remove_file(&req_path);

    let total_t0 = Instant::now();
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
        eprintln!("modharness: running {op} {rest}");
        let step_t0 = Instant::now();
        let outcome: Result<String, String> = match op {
            "mount" => {
                let ids: Vec<u64> = rest
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter_map(|s| s.trim().parse().ok())
                    .collect();
                mount_mods(&ids, true).map(|ms| {
                    format!(
                        "mounted [{}] in {:.1} ms",
                        ids.iter().map(u64::to_string).collect::<Vec<_>>().join(","),
                        ms
                    )
                })
            }
            "unload" => {
                let mut count = 0usize;
                for pkg in rest.split_whitespace() {
                    *reload_seq += 1;
                    if unload_package_if_loaded(pkg, *reload_seq) {
                        count += 1;
                    }
                }
                Ok(format!("unloaded {count} package(s)"))
            }
            "gamedata" => {
                let gd = active_primal_game_data();
                if gd == 0 {
                    Err("no active UPrimalGameData".into())
                } else {
                    let fields = [
                        "ModName",
                        "ModDescription",
                        "MasterItemList",
                        "EngramBlueprintClasses",
                        "AdditionalEngramBlueprintClasses",
                        "Remap_Items",
                        "Remap_NPC",
                        "Remap_NPCSpawnEntries",
                        "Remap_Engrams",
                        "AdditionalStructuresToPlace",
                        "AdditionalDefaultBuffs",
                        "DinoEntries",
                        "AdditionalDinoEntries",
                    ];
                    let mut kv = vec![
                        format!("class={}", reflect::class_name(gd)),
                        format!(
                            "active_mods=[{}]",
                            active_mod_ids()
                                .iter()
                                .map(u64::to_string)
                                .collect::<Vec<_>>()
                                .join(",")
                        ),
                    ];
                    for f in fields {
                        if let Some(v) = reflect::read_prop_string(gd, f) {
                            kv.push(format!("{f}={v}"));
                        }
                    }
                    Ok(kv.join("; "))
                }
            }
            "inspect" => {
                let mut parts = rest.split_whitespace();
                let path = parts.next().unwrap_or("");
                let props: Vec<&str> = parts.collect();
                load_class(path).map(|cls| {
                    let cdo = unsafe { *((cls + CLASS_CDO) as *const usize) };
                    let mut kv = vec![
                        format!("class={}", reflect::obj_name(cls)),
                        format!("cdo={}", reflect::obj_name(cdo)),
                    ];
                    for p in props {
                        let v = reflect::read_prop_string(cdo, p).unwrap_or_else(|| "<missing>".into());
                        kv.push(format!("{p}={v}"));
                    }
                    kv.join("; ")
                })
            }
            "spawn" => {
                let mut parts = rest.split_whitespace();
                let path = parts.next().unwrap_or("");
                let props: Vec<&str> = parts.collect();
                let world = game_world();
                if world == 0 {
                    Err("no UWorld".into())
                } else {
                    load_class(path).and_then(|cls| {
                        let loc = FVector {
                            x: 0.0,
                            y: 0.0,
                            z: 25000.0,
                        };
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
                        let mut kv = vec![
                            format!("actor={}", reflect::obj_name(actor)),
                            format!("class={}", reflect::class_name(actor)),
                        ];
                        for p in &props {
                            let val = reflect::read_prop_string(actor, p)
                                .or_else(|| {
                                    get_ptr(actor, "MyCharacterStatusComponent")
                                        .and_then(|sc| reflect::read_prop_string(sc, p))
                                })
                                .unwrap_or_else(|| "<missing>".into());
                            kv.push(format!("{p}={val}"));
                        }
                        if let Some(sc) = get_ptr(actor, "MyCharacterStatusComponent") {
                            if let Some(lvl) = reflect::read_prop_string(sc, "BaseCharacterLevel") {
                                kv.push(format!("status.BaseCharacterLevel={lvl}"));
                            }
                            if let Some(maxv) = reflect::read_prop_string(sc, "MaxStatusValues") {
                                kv.push(format!("status.MaxStatusValues={maxv}"));
                            }
                        }
                        let destroy_fn: extern "C" fn(usize, usize, bool, bool) -> bool =
                            unsafe { std::mem::transmute(DESTROY_ACTOR) };
                        let destroyed = destroy_fn(world, actor, true, false);
                        kv.push(format!("destroyed={destroyed}"));
                        Ok(kv.join("; "))
                    })
                }
            }
            "census" => Ok(exec_command(cls_cache, &format!("listdinos {rest}"), game_mode)),
            "exec" => Ok(exec_command(cls_cache, rest, game_mode)),
            other => Err(format!("unknown modtest op '{other}'")),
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

    let total_ms = total_t0.elapsed().as_secs_f64() * 1000.0;
    let body = format!(
        "{{\"id\":\"{}\",\"ok\":{},\"total_ms\":{:.2},\"steps\":[{}]}}\n",
        json_escape(&req_id),
        all_ok,
        total_ms,
        steps_json.join(",")
    );
    atomic_write_logged("modharness", &dir.join(MODTEST_RES), &body);
}

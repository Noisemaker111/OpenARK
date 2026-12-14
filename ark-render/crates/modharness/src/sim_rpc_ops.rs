//! UE4 game-thread JSON-RPC method implementations for `sim.sock`.
//! All raw pointer/reflection/ABI work lives in `ark-server-abi`; this module translates JSON
//! requests/responses and tags every error with its failing step.
use crate::rcon::{CachedClass, exec_command};
use ark_server_abi::offsets::WILD_TEAM_MAX;
use ark_server_abi::reflect;
use ark_server_abi::reflect_call::{self, ReflectValue};
use ark_server_abi::ue::{FRotator, FVector, gframe_counter, is_canonical_ptr, is_valid_uobj};
use ark_server_abi::world::{
    active_mod_ids, active_primal_game_data, actor_location_yaw, add_new_item_ex, bone_world, class_cdo,
    destroy_actor, find_object, for_each_actor, game_world, item_id_of, load_class, spawn_actor, teleport_actor,
    world_time_seconds,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

pub struct RpcErr {
    pub code: i32,
    pub step: String,
    pub message: String,
}

impl RpcErr {
    pub fn invalid_params(step: impl Into<String>, msg: impl Into<String>) -> Self {
        Self { code: -32602, step: step.into(), message: msg.into() }
    }

    pub fn runtime(step: impl Into<String>, msg: impl Into<String>) -> Self {
        Self { code: -32000, step: step.into(), message: msg.into() }
    }

    pub fn method_not_found(method: &str) -> Self {
        Self { code: -32601, step: "dispatch".into(), message: format!("unknown method '{method}'") }
    }
}

pub struct TickMeta<'a> {
    pub game_mode: usize,
    pub tick_count: u64,
    pub chain_path: Option<&'a str>,
    pub chain_error: Option<&'a str>,
}

pub fn fmt_ptr(ptr: usize) -> String {
    format!("{ptr:#x}")
}

pub fn parse_ptr_hex(s: &str) -> Option<usize> {
    let t = s.trim();
    let hex = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X"))?;
    usize::from_str_radix(hex, 16).ok()
}

pub fn reflect_to_json(val: &ReflectValue) -> Value {
    match val {
        ReflectValue::Null => Value::Null,
        ReflectValue::Bool(b) => Value::Bool(*b),
        ReflectValue::Int(i) => json!(*i),
        ReflectValue::UInt(u) => json!(*u),
        ReflectValue::Float(f) => {
            if f.is_finite() { json!(*f) } else { Value::Null }
        }
        ReflectValue::Str(s) => Value::String(s.clone()),
        ReflectValue::Object { ptr, name, class } => {
            json!({ "ptr": fmt_ptr(*ptr), "name": name, "class": class })
        }
        ReflectValue::Array(items) => Value::Array(items.iter().map(reflect_to_json).collect()),
        // tools/sim/rpc.ts refuses this shape as a whole list: read `<path>.length` and index past it.
        ReflectValue::Truncated { items, length } => json!({
            "$truncated": true,
            "length": length,
            "items": items.iter().map(reflect_to_json).collect::<Vec<_>>(),
        }),
        ReflectValue::Struct { type_name, fields } => {
            let mut m = Map::new();
            m.insert("$type".into(), Value::String(type_name.clone()));
            for (k, v) in fields {
                m.insert(k.clone(), reflect_to_json(v));
            }
            Value::Object(m)
        }
    }
}

pub fn json_to_reflect(val: &Value) -> ReflectValue {
    match val {
        Value::Null => ReflectValue::Null,
        Value::Bool(b) => ReflectValue::Bool(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                ReflectValue::Int(i)
            } else if let Some(u) = n.as_u64() {
                ReflectValue::UInt(u)
            } else {
                ReflectValue::Float(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => ReflectValue::Str(s.clone()),
        Value::Array(items) => ReflectValue::Array(items.iter().map(json_to_reflect).collect()),
        Value::Object(map) => {
            if let Some(ptr_val) = map.get("ptr").and_then(Value::as_str)
                && let Some(ptr) = parse_ptr_hex(ptr_val)
                && map.len() <= 3
            {
                return ReflectValue::Object {
                    ptr,
                    name: map.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                    class: map.get("class").and_then(Value::as_str).unwrap_or("").to_string(),
                };
            }
            let type_name = map.get("$type").and_then(Value::as_str).unwrap_or("").to_string();
            let fields = map
                .iter()
                .filter(|(k, _)| k.as_str() != "$type")
                .map(|(k, v)| (k.clone(), json_to_reflect(v)))
                .collect();
            ReflectValue::Struct { type_name, fields }
        }
    }
}

fn require_str<'a>(params: &'a Value, key: &str, step: &str) -> Result<&'a str, RpcErr> {
    params
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| RpcErr::invalid_params(step, format!("missing non-empty string param '{key}'")))
}

fn parse_vec3(v: &Value, key: &str, step: &str) -> Result<FVector, RpcErr> {
    if let Some(arr) = v.as_array()
        && arr.len() == 3
    {
        let x = arr[0].as_f64().ok_or_else(|| RpcErr::invalid_params(step, format!("{key}[0] must be number")))? as f32;
        let y = arr[1].as_f64().ok_or_else(|| RpcErr::invalid_params(step, format!("{key}[1] must be number")))? as f32;
        let z = arr[2].as_f64().ok_or_else(|| RpcErr::invalid_params(step, format!("{key}[2] must be number")))? as f32;
        return Ok(FVector { x, y, z });
    }
    if let Some(obj) = v.as_object() {
        let get = |a: &str, b: &str| obj.get(a).or_else(|| obj.get(b)).and_then(Value::as_f64);
        let x = get("x", "X").ok_or_else(|| RpcErr::invalid_params(step, format!("{key}.x missing")))? as f32;
        let y = get("y", "Y").ok_or_else(|| RpcErr::invalid_params(step, format!("{key}.y missing")))? as f32;
        let z = get("z", "Z").ok_or_else(|| RpcErr::invalid_params(step, format!("{key}.z missing")))? as f32;
        return Ok(FVector { x, y, z });
    }
    Err(RpcErr::invalid_params(step, format!("'{key}' must be [x,y,z] or {{x,y,z}}")))
}

fn parse_rot3(v: &Value, key: &str, step: &str) -> Result<FRotator, RpcErr> {
    if let Some(arr) = v.as_array()
        && arr.len() == 3
    {
        let pitch = arr[0].as_f64().ok_or_else(|| RpcErr::invalid_params(step, format!("{key}[0] must be number")))? as f32;
        let yaw = arr[1].as_f64().ok_or_else(|| RpcErr::invalid_params(step, format!("{key}[1] must be number")))? as f32;
        let roll = arr[2].as_f64().ok_or_else(|| RpcErr::invalid_params(step, format!("{key}[2] must be number")))? as f32;
        return Ok(FRotator { pitch, yaw, roll });
    }
    if let Some(obj) = v.as_object() {
        let get = |a: &str, b: &str| obj.get(a).or_else(|| obj.get(b)).and_then(Value::as_f64).unwrap_or(0.0) as f32;
        return Ok(FRotator { pitch: get("pitch", "Pitch"), yaw: get("yaw", "Yaw"), roll: get("roll", "Roll") });
    }
    Err(RpcErr::invalid_params(step, format!("'{key}' must be [pitch,yaw,roll] or {{pitch,yaw,roll}}")))
}

/// A class argument: a loaded class's `0x..` pointer (what `load_class` returns) or an asset path.
fn resolve_class(params: &Value, key: &str, step: &str) -> Result<usize, RpcErr> {
    let v = params.get(key).ok_or_else(|| RpcErr::invalid_params(step, format!("missing param '{key}'")))?;
    let raw = match v {
        Value::Object(o) => o.get("ptr").and_then(Value::as_str).unwrap_or(""),
        Value::String(s) => s.as_str(),
        _ => "",
    }
    .trim();
    if raw.is_empty() {
        return Err(RpcErr::invalid_params(step, format!("'{key}' must be a class path, a class 0x pointer, or {{ptr}}")));
    }
    if let Some(ptr) = parse_ptr_hex(raw) {
        return if unsafe { is_valid_uobj(ptr) } && reflect::is_a(ptr, "Class") {
            Ok(ptr)
        } else {
            Err(RpcErr::invalid_params(step, format!("'{raw}' is not a loaded class (pass load_class's ptr or the asset path)")))
        };
    }
    load_class(raw).map_err(|e| RpcErr::runtime(step, e))
}

/// Why `give_item` cannot make a blueprint of an item class, read from its defaults: sparkpowder
/// with `blueprint: true` came back a plain item and 11 minutes went into a craft-throttle ghost.
/// `UPrimalItem::AddNewItem` (server 0x7b2b46..0x7b2b87) sets `bIsBlueprint` on a forced blueprint
/// only when `bCanBeBlueprint` is on and `bPreventItemBlueprint` is off.
pub fn blueprint_refusal(class_name: &str, can_be_blueprint: Option<bool>, prevent_blueprint: Option<bool>) -> Option<String> {
    match (can_be_blueprint, prevent_blueprint) {
        (_, Some(true)) => Some(format!("{class_name} has bPreventItemBlueprint: ARK never makes a blueprint of it")),
        (Some(false), _) => Some(format!("{class_name} has bCanBeBlueprint off (resources and consumables): ARK makes a plain item instead")),
        _ => None,
    }
}

fn resolve_target(val: Option<&Value>, meta: &TickMeta, world: usize, step: &str) -> Result<usize, RpcErr> {
    let v = val.ok_or_else(|| RpcErr::invalid_params(step, "missing target object/actor"))?;
    if let Some(obj) = v.as_object()
        && let Some(p) = obj.get("ptr").or_else(|| obj.get("actor"))
    {
        return resolve_target(Some(p), meta, world, step);
    }
    if let Some(n) = v.as_u64() {
        let ptr = n as usize;
        return if is_canonical_ptr(ptr) {
            Ok(ptr)
        } else {
            Err(RpcErr::invalid_params(step, format!("non-canonical target pointer {ptr:#x}")))
        };
    }
    let Some(s) = v.as_str() else {
        return Err(RpcErr::invalid_params(step, "target must be hex pointer, keyword, path, or {ptr}"));
    };
    let t = s.trim();
    if let Some(ptr) = parse_ptr_hex(t) {
        return if is_canonical_ptr(ptr) {
            Ok(ptr)
        } else {
            Err(RpcErr::invalid_params(step, format!("non-canonical target pointer '{t}'")))
        };
    }
    match t.to_ascii_lowercase().as_str() {
        "world" => {
            if is_canonical_ptr(world) { Ok(world) } else { Err(RpcErr::runtime(step, "no active UWorld")) }
        }
        "gamemode" => {
            if is_canonical_ptr(meta.game_mode) { Ok(meta.game_mode) } else { Err(RpcErr::runtime(step, "no active GameMode")) }
        }
        "gamestate" => reflect::get::<usize>(meta.game_mode, "GameState")
            .filter(|&p| is_canonical_ptr(p))
            .ok_or_else(|| RpcErr::runtime(step, "GameMode->GameState is null")),
        "gamedata" => {
            let gd = active_primal_game_data();
            if is_canonical_ptr(gd) { Ok(gd) } else { Err(RpcErr::runtime(step, "no active PrimalGameData")) }
        }
        _ => {
            if let Some(cls_path) = t.strip_prefix("cdo:").or_else(|| t.strip_prefix("CDO:")) {
                let cls = load_class(cls_path.trim()).map_err(|e| RpcErr::runtime(step, e))?;
                let cdo = class_cdo(cls);
                return if is_canonical_ptr(cdo) {
                    Ok(cdo)
                } else {
                    Err(RpcErr::runtime(step, format!("class '{cls_path}' has null CDO")))
                };
            }
            if t.starts_with('/') {
                let obj = find_object(t);
                if is_canonical_ptr(obj) {
                    return Ok(obj);
                }
                let cls = load_class(t).map_err(|e| RpcErr::runtime(step, e))?;
                return Ok(cls);
            }
            let mut found = 0usize;
            for_each_actor(world, |a| {
                if found == 0 && unsafe { is_valid_uobj(a) } && reflect::obj_name(a).eq_ignore_ascii_case(t) {
                    found = a;
                }
            });
            if found != 0 {
                Ok(found)
            } else {
                Err(RpcErr::runtime(step, format!("target '{t}' not found")))
            }
        }
    }
}

pub const SUPPORTED_METHODS: &[&str] = &[
    "ping",
    "info",
    "load_class",
    "spawn",
    "destroy",
    "describe",
    "find_actors",
    "get_prop",
    "get_props",
    "set_prop",
    "list_props",
    "list_funcs",
    "call_ufunc",
    "give_item",
    "move_actor",
    "teleport",
    "bone_world",
    "step_ticks",
    "census",
    "exec",
];

pub fn dispatch(
    method: &str,
    params: &Value,
    meta: &TickMeta,
    cls_cache: &mut HashMap<usize, CachedClass>,
) -> Result<Value, RpcErr> {
    let world = game_world();
    match method {
        "ping" | "info" => Ok(json!({
            "pid": std::process::id(),
            "world": fmt_ptr(world),
            "world_name": if is_canonical_ptr(world) { reflect::obj_name(world) } else { String::new() },
            "game_mode": fmt_ptr(meta.game_mode),
            "game_mode_class": if is_canonical_ptr(meta.game_mode) { reflect::class_name(meta.game_mode) } else { String::new() },
            "tick": meta.tick_count,
            "gframe": gframe_counter(),
            "world_time_s": world_time_seconds(world),
            "active_mods": active_mod_ids(),
            "livemods_chain": meta.chain_path,
            "livemods_chain_error": meta.chain_error,
            "methods": SUPPORTED_METHODS,
        })),

        "load_class" => {
            let path = require_str(params, "path", "load_class.parse_params")?;
            let cls = load_class(path).map_err(|e| RpcErr::runtime("load_class.StaticLoadClass", e))?;
            let cdo = class_cdo(cls);
            Ok(json!({
                "ptr": fmt_ptr(cls),
                "name": reflect::obj_name(cls),
                "class": reflect::class_name(cls),
                "cdo": if is_canonical_ptr(cdo) { Value::String(fmt_ptr(cdo)) } else { Value::Null },
                "cdo_name": if is_canonical_ptr(cdo) { Value::String(reflect::obj_name(cdo)) } else { Value::Null },
            }))
        }

        "spawn" => {
            if !is_canonical_ptr(world) {
                return Err(RpcErr::runtime("spawn.world", "no active UWorld"));
            }
            let loc = match params.get("location") {
                Some(v) => parse_vec3(v, "location", "spawn.parse_location")?,
                None => FVector { x: 0.0, y: 0.0, z: 25_000.0 },
            };
            let rot = match params.get("rotation") {
                Some(v) => parse_rot3(v, "rotation", "spawn.parse_rotation")?,
                None => FRotator::default(),
            };
            let owner = match params.get("owner") {
                Some(v) if !v.is_null() => resolve_target(Some(v), meta, world, "spawn.resolve_owner")?,
                _ => 0,
            };
            let instigator = match params.get("instigator") {
                Some(v) if !v.is_null() => resolve_target(Some(v), meta, world, "spawn.resolve_instigator")?,
                _ => 0,
            };
            let no_fail = params.get("no_fail").and_then(Value::as_bool).unwrap_or(true);
            let cls = resolve_class(params, "class", "spawn.load_class")?;
            let actor = spawn_actor(world, cls, loc, rot, owner, instigator, no_fail)
                .map_err(|e| RpcErr::runtime("spawn.SpawnActor", e))?;
            let actual = actor_location_yaw(actor);
            Ok(json!({
                "actor": fmt_ptr(actor),
                "ptr": fmt_ptr(actor),
                "name": reflect::obj_name(actor),
                "class": reflect::class_name(actor),
                "location": actual.map(|(p, _)| json!(p)).unwrap_or_else(|| json!([loc.x, loc.y, loc.z])),
                "yaw": actual.map(|(_, y)| y).unwrap_or(rot.yaw),
            }))
        }

        "destroy" => {
            if !is_canonical_ptr(world) {
                return Err(RpcErr::runtime("destroy.world", "no active UWorld"));
            }
            let actor = resolve_target(params.get("actor").or_else(|| params.get("target")), meta, world, "destroy.resolve_actor")?;
            let name = reflect::obj_name(actor);
            let destroyed = destroy_actor(world, actor);
            Ok(json!({ "actor": fmt_ptr(actor), "name": name, "destroyed": destroyed }))
        }

        "describe" => {
            let actor = resolve_target(params.get("target").or_else(|| params.get("actor")), meta, world, "describe.resolve_target")?;
            let loc_yaw = actor_location_yaw(actor);
            Ok(json!({
                "actor": fmt_ptr(actor),
                "ptr": fmt_ptr(actor),
                "name": reflect::obj_name(actor),
                "class": reflect::class_name(actor),
                "valid": unsafe { is_valid_uobj(actor) },
                "location": loc_yaw.map(|(p, _)| json!(p)).unwrap_or(Value::Null),
                "yaw": loc_yaw.map(|(_, y)| json!(y)).unwrap_or(Value::Null),
            }))
        }

        "find_actors" => {
            if !is_canonical_ptr(world) {
                return Err(RpcErr::runtime("find_actors.world", "no active UWorld"));
            }
            let cls_flt = params.get("class").and_then(Value::as_str).map(str::to_ascii_lowercase);
            let name_flt = params.get("name").and_then(Value::as_str).map(str::to_ascii_lowercase);
            let isa_flt = params.get("is_a").and_then(Value::as_str).map(str::to_string);
            let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(100).min(1000) as usize;
            let include_pk = params.get("include_pending_kill").and_then(Value::as_bool).unwrap_or(false);
            let mut hits = Vec::new();
            for_each_actor(world, |a| {
                if hits.len() >= limit {
                    return;
                }
                if !include_pk && !unsafe { is_valid_uobj(a) } {
                    return;
                }
                let cname = reflect::class_name(a);
                if let Some(ref f) = cls_flt
                    && !cname.to_ascii_lowercase().contains(f)
                {
                    return;
                }
                let aname = reflect::obj_name(a);
                if let Some(ref f) = name_flt
                    && !aname.to_ascii_lowercase().contains(f)
                {
                    return;
                }
                if let Some(ref isa) = isa_flt {
                    let matched = reflect::class_chain(reflect::obj_class(a))
                        .into_iter()
                        .any(|c| reflect::obj_name(c).eq_ignore_ascii_case(isa));
                    if !matched {
                        return;
                    }
                }
                let loc_yaw = actor_location_yaw(a);
                hits.push(json!({
                    "actor": fmt_ptr(a),
                    "ptr": fmt_ptr(a),
                    "name": aname,
                    "class": cname,
                    "location": loc_yaw.map(|(p, _)| json!(p)).unwrap_or(Value::Null),
                    "yaw": loc_yaw.map(|(_, y)| json!(y)).unwrap_or(Value::Null),
                }));
            });
            Ok(json!({ "count": hits.len(), "actors": hits }))
        }

        "get_prop" => {
            let target = resolve_target(params.get("target").or_else(|| params.get("actor")), meta, world, "get_prop.resolve_target")?;
            let path = require_str(params, "path", "get_prop.parse_params")?;
            let val = reflect_call::get_prop_by_path(target, path)
                .map_err(|e| RpcErr::runtime("get_prop.read", e))?;
            Ok(json!({ "target": fmt_ptr(target), "path": path, "value": reflect_to_json(&val) }))
        }

        "get_props" => {
            let target = resolve_target(params.get("target").or_else(|| params.get("actor")), meta, world, "get_props.resolve_target")?;
            let paths = params
                .get("paths")
                .and_then(Value::as_array)
                .ok_or_else(|| RpcErr::invalid_params("get_props.parse_params", "missing array param 'paths'"))?;
            let mut out = Map::new();
            for p in paths {
                let ps = p
                    .as_str()
                    .ok_or_else(|| RpcErr::invalid_params("get_props.parse_params", "each path must be a string"))?;
                let val = reflect_call::get_prop_by_path(target, ps)
                    .map_err(|e| RpcErr::runtime(format!("get_props.read[{ps}]"), e))?;
                out.insert(ps.to_string(), reflect_to_json(&val));
            }
            Ok(json!({ "target": fmt_ptr(target), "values": Value::Object(out) }))
        }

        "set_prop" => {
            let target = resolve_target(params.get("target").or_else(|| params.get("actor")), meta, world, "set_prop.resolve_target")?;
            let path = require_str(params, "path", "set_prop.parse_params")?;
            let raw_val = params
                .get("value")
                .ok_or_else(|| RpcErr::invalid_params("set_prop.parse_params", "missing param 'value'"))?;
            let rval = json_to_reflect(raw_val);
            reflect_call::set_prop_by_path(target, path, &rval)
                .map_err(|e| RpcErr::runtime("set_prop.write", e))?;
            let readback = reflect_call::get_prop_by_path(target, path).ok().map(|v| reflect_to_json(&v));
            Ok(json!({ "target": fmt_ptr(target), "path": path, "value": readback.unwrap_or(Value::Null) }))
        }

        "list_props" => {
            let target = resolve_target(params.get("target").or_else(|| params.get("actor")), meta, world, "list_props.resolve_target")?;
            let filter = params.get("filter").and_then(Value::as_str).map(str::to_ascii_lowercase);
            let props = reflect_call::list_props(target).map_err(|e| RpcErr::runtime("list_props.scan", e))?;
            let rows: Vec<Value> = props
                .into_iter()
                .filter(|p| filter.as_ref().is_none_or(|f| p.name.to_ascii_lowercase().contains(f)))
                .map(|p| {
                    json!({
                        "name": p.name,
                        "type": p.prop_class,
                        "detail": p.detail,
                        "offset": p.offset,
                        "array_dim": p.array_dim,
                        "elem_size": p.elem_size,
                    })
                })
                .collect();
            Ok(json!({ "target": fmt_ptr(target), "count": rows.len(), "props": rows }))
        }

        "list_funcs" => {
            let target = resolve_target(params.get("target").or_else(|| params.get("actor")), meta, world, "list_funcs.resolve_target")?;
            let filter = params.get("filter").and_then(Value::as_str);
            let funcs = reflect_call::list_funcs(target, filter).map_err(|e| RpcErr::runtime("list_funcs.scan", e))?;
            let rows: Vec<Value> = funcs
                .into_iter()
                .map(|f| {
                    let ps: Vec<Value> = f
                        .params
                        .into_iter()
                        .map(|p| {
                            json!({
                                "name": p.name,
                                "type": p.prop_class,
                                "detail": p.detail,
                                "offset": p.offset,
                                "out": p.is_out,
                                "return": p.is_return,
                            })
                        })
                        .collect();
                    json!({
                        "name": f.name,
                        "owner": f.owner_class,
                        "parms_size": f.parms_size,
                        "flags": format!("{:#x}", f.flags),
                        "params": ps,
                    })
                })
                .collect();
            Ok(json!({ "target": fmt_ptr(target), "count": rows.len(), "funcs": rows }))
        }

        "call_ufunc" => {
            let target = resolve_target(params.get("target").or_else(|| params.get("actor")), meta, world, "call_ufunc.resolve_target")?;
            let func_name = require_str(params, "function", "call_ufunc.parse_params")?;
            let mut named = Vec::new();
            let mut positional = Vec::new();
            if let Some(args) = params.get("args") {
                match args {
                    Value::Object(m) => {
                        for (k, v) in m {
                            named.push((k.clone(), json_to_reflect(v)));
                        }
                    }
                    Value::Array(arr) => {
                        for v in arr {
                            positional.push(json_to_reflect(v));
                        }
                    }
                    Value::Null => {}
                    _ => {
                        return Err(RpcErr::invalid_params("call_ufunc.parse_args", "'args' must be an object or array"));
                    }
                }
            }
            let res = reflect_call::call_ufunc(target, func_name, &named, &positional)
                .map_err(|e| RpcErr::runtime("call_ufunc.ProcessEvent", e))?;
            let mut outs = Map::new();
            for (k, v) in &res.out_params {
                outs.insert(k.clone(), reflect_to_json(v));
            }
            Ok(json!({
                "target": fmt_ptr(target),
                "function": res.function,
                "return": reflect_to_json(&res.return_value),
                "out": Value::Object(outs),
            }))
        }

        "give_item" => {
            let target = resolve_target(params.get("target").or_else(|| params.get("actor")), meta, world, "give_item.resolve_target")?;
            let item_path = params.get("item_class").map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).unwrap_or_default();
            let quantity = params.get("quantity").and_then(Value::as_i64).unwrap_or(1).max(1) as i32;
            let equip = params.get("equip").and_then(Value::as_bool).unwrap_or(false);
            let quality = params.get("quality").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let blueprint = params.get("blueprint").and_then(Value::as_bool).unwrap_or(false);
            let inv = if reflect::is_a(target, "PrimalInventoryComponent") {
                target
            } else {
                reflect::get::<usize>(target, "MyInventoryComponent")
                    .filter(|&p| unsafe { is_valid_uobj(p) })
                    .ok_or_else(|| RpcErr::runtime("give_item.inventory", "target has no valid MyInventoryComponent"))?
            };
            let cls = resolve_class(params, "item_class", "give_item.load_class")?;
            if blueprint {
                let cdo = class_cdo(cls);
                let why = blueprint_refusal(
                    &reflect::obj_name(cls),
                    reflect::get_bool(cdo, "bCanBeBlueprint"),
                    reflect::get_bool(cdo, "bPreventItemBlueprint"),
                );
                if let Some(why) = why {
                    return Err(RpcErr::invalid_params("give_item.blueprint", why));
                }
            }
            let item = add_new_item_ex(cls, inv, quantity, equip, quality, !blueprint, blueprint, true);
            if item == 0 {
                return Err(RpcErr::runtime("give_item.AddNewItem", format!("AddNewItem returned null for '{item_path}'")));
            }
            if blueprint && reflect::get_bool(item, "bIsBlueprint") == Some(false) {
                return Err(RpcErr::runtime(
                    "give_item.blueprint",
                    format!("ARK made a plain {} ({}) instead of a blueprint; it is in the inventory", reflect::obj_name(cls), fmt_ptr(item)),
                ));
            }
            let id = item_id_of(item).unwrap_or([0, 0]);
            let qty = reflect::get::<i32>(item, "ItemQuantity").unwrap_or(quantity);
            Ok(json!({
                "item": fmt_ptr(item),
                "ptr": fmt_ptr(item),
                "inventory": fmt_ptr(inv),
                "name": reflect::obj_name(item),
                "class": reflect::class_name(item),
                "item_id": id,
                "quantity": qty,
                "equip_requested": equip,
            }))
        }

        "move_actor" | "teleport" => {
            let actor = resolve_target(params.get("actor").or_else(|| params.get("target")), meta, world, "move_actor.resolve_actor")?;
            let loc = parse_vec3(
                params.get("location").ok_or_else(|| RpcErr::invalid_params("move_actor.parse_params", "missing 'location'"))?,
                "location",
                "move_actor.parse_location",
            )?;
            let sweep = method == "move_actor" && params.get("sweep").and_then(Value::as_bool).unwrap_or(false);
            let no_check = params.get("no_check").and_then(Value::as_bool).unwrap_or(true);
            let before = actor_location_yaw(actor);
            let moved = if sweep {
                let args = vec![
                    ReflectValue::Array(vec![
                        ReflectValue::Float(loc.x as f64),
                        ReflectValue::Float(loc.y as f64),
                        ReflectValue::Float(loc.z as f64),
                    ]),
                    ReflectValue::Bool(true),
                ];
                let res = reflect_call::call_ufunc(actor, "K2_SetActorLocation", &[], &args)
                    .map_err(|e| RpcErr::runtime("move_actor.K2_SetActorLocation", e))?;
                matches!(res.return_value, ReflectValue::Bool(true))
            } else {
                let rot = match params.get("rotation") {
                    Some(v) => parse_rot3(v, "rotation", "move_actor.parse_rotation")?,
                    None => FRotator { pitch: 0.0, yaw: before.map(|(_, y)| y).unwrap_or(0.0), roll: 0.0 },
                };
                teleport_actor(actor, loc, rot, no_check)
            };
            let after = actor_location_yaw(actor);
            Ok(json!({
                "actor": fmt_ptr(actor),
                "moved": moved,
                "sweep": sweep,
                "before": before.map(|(p, _)| json!(p)).unwrap_or(Value::Null),
                "requested": [loc.x, loc.y, loc.z],
                "after": after.map(|(p, _)| json!(p)).unwrap_or(Value::Null),
                "yaw": after.map(|(_, y)| json!(y)).unwrap_or(Value::Null),
            }))
        }

        "bone_world" => {
            let actor = resolve_target(params.get("actor").or_else(|| params.get("target")), meta, world, "bone_world.resolve_actor")?;
            if let Some(bones) = params.get("bones").and_then(Value::as_array) {
                let mut map = Map::new();
                for b in bones {
                    let bname = b.as_str().ok_or_else(|| RpcErr::invalid_params("bone_world.parse_params", "bone names must be strings"))?;
                    map.insert(bname.to_string(), bone_world(actor, bname).map(|p| json!(p)).unwrap_or(Value::Null));
                }
                return Ok(json!({ "actor": fmt_ptr(actor), "bones": Value::Object(map) }));
            }
            let bone = require_str(params, "bone", "bone_world.parse_params")?;
            let pos = bone_world(actor, bone).ok_or_else(|| RpcErr::runtime("bone_world.GetSocketLocation", format!("bone '{bone}' not found or no Mesh")))?;
            Ok(json!({ "actor": fmt_ptr(actor), "bone": bone, "location": pos }))
        }

        "census" => {
            if !is_canonical_ptr(world) {
                return Err(RpcErr::runtime("census.world", "no active UWorld"));
            }
            let filter = params.get("filter").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
            let (mut wild, mut tamed, mut structures, mut actors) = (0u32, 0u32, 0u32, 0u32);
            let mut by_dino: HashMap<String, (u32, u32)> = HashMap::new();
            for_each_actor(world, |a| {
                actors += 1;
                if !unsafe { is_valid_uobj(a) } {
                    return;
                }
                if reflect::is_a(a, "PrimalDinoCharacter") {
                    if reflect::get_bool(a, "bIsDead").unwrap_or(false) {
                        return;
                    }
                    let cname = reflect::class_name(a);
                    let team = reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0);
                    let is_tamed = team >= WILD_TEAM_MAX;
                    if is_tamed {
                        tamed += 1;
                    } else {
                        wild += 1;
                    }
                    if filter.is_empty() || cname.to_ascii_lowercase().contains(&filter) {
                        let e = by_dino.entry(cname).or_insert((0, 0));
                        if is_tamed { e.1 += 1 } else { e.0 += 1 }
                    }
                } else if reflect::is_a(a, "PrimalStructure") {
                    structures += 1;
                }
            });
            let mut dinos = Map::new();
            let mut rows: Vec<_> = by_dino.into_iter().collect();
            rows.sort_by(|a, b| (b.1.0 + b.1.1).cmp(&(a.1.0 + a.1.1)));
            for (c, (w, t)) in rows.into_iter().take(100) {
                dinos.insert(c, json!({ "wild": w, "tamed": t }));
            }
            Ok(json!({
                "wild": wild,
                "tamed": tamed,
                "structures": structures,
                "actors": actors,
                "dinos": Value::Object(dinos),
            }))
        }

        "exec" => {
            let cmd = require_str(params, "cmd", "exec.parse_params")?;
            let output = exec_command(cls_cache, cmd, meta.game_mode);
            Ok(json!({ "cmd": cmd, "output": output }))
        }

        other => Err(RpcErr::method_not_found(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::blueprint_refusal;

    #[test]
    fn give_item_refuses_a_blueprint_ark_would_hand_out_as_a_plain_item() {
        assert!(blueprint_refusal("PrimalItemResource_Sparkpowder_C", Some(false), Some(false)).unwrap().contains("bCanBeBlueprint"));
        assert!(blueprint_refusal("PrimalItem_X_C", Some(true), Some(true)).unwrap().contains("bPreventItemBlueprint"));
        assert_eq!(blueprint_refusal("PrimalItem_WeaponStonePick_C", Some(true), Some(false)), None);
        // A class whose flags cannot be read is tried; the created item is checked after AddNewItem.
        assert_eq!(blueprint_refusal("PrimalItem_Unknown_C", None, None), None);
    }
}

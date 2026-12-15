//! World, timer, raycast/overlap, reflection, network mode, and `VictoryCore` / `KismetSystemLibrary`
//! native C++ thunks backed by `ark-world`, `ark-physics`, and `ark-mods-runtime`.

use crate::gameplay_statics::{empty_hit_result_value, make_hit_result_value};
use crate::host::ArkNativeHost;
use ark_bpvm::{FText, ObjectId, Value, Vec3, VmError, VmHost};
use ark_physics::{CollisionChannel, QueryFilter};

pub fn has(lower_name: &str) -> bool {
    matches!(
        lower_name,
        // Network / Server role & environment
        "isserver"
            | "isdedicatedserver"
            | "isrunningonserver"
            | "isclient"
            | "isstandalone"
            | "canruncosmeticevents"
            | "switchnetworkmode"
            | "isloadingsavegame"
            | "isshipping"
            | "bpgetprimarymapname"
            | "getshootergameusersettings"
            // Time & VictoryCore time helpers
            | "getgametimeinseconds"
            | "getnetworktimeinseconds"
            | "timeseconds"
            | "getworldsettings"
            | "istimesince"
            | "istimesince_network"
            | "timesince"
            | "timesince_network"
            | "staticgettimesince"
            // Timers & latent delays (backed by ark-world::TimerManager)
            | "k2_settimer"
            | "k2_settimerdelegate"
            | "k2_settimerfornexttick"
            | "k2_settimerfornexttickdelegate"
            | "k2_cleartimer"
            | "k2_cleartimerhandle"
            | "k2_istimeractive"
            | "k2_istimeractivehandle"
            | "k2_istimerpaused"
            | "k2_pausetimer"
            | "k2_unpausetimer"
            | "k2_gettimerremainingtime"
            | "k2_gettimerelapsedtime"
            | "k2_timerexists"
            | "delay"
            | "retriggerabledelay"
            // Physics traces & octree overlaps (backed by ark-physics::StaticScene & ark-world::SpatialGrid)
            | "linetracesingle_new"
            | "linetracemulti_new"
            | "linetracesingleforobjects"
            | "linetracemultiforobjects"
            | "spheretracesingle_new"
            | "spheretracemulti_new"
            | "sphereoverlapactors_new"
            | "boxoverlapactors_new"
            | "bpfasttrace"
            | "vtracesinglebp"
            | "serveroctreeoverlapactors"
            | "serveroctreeoverlapactorsclass"
            | "getcomponentbounds"
            // Reflection, CDOs, interfaces & dynamic property mutation
            | "getclassdefaultobject"
            | "getdefaultobject"
            | "ischildofclasses"
            | "doesimplementinterface"
            | "setobjectpropertybyname"
            | "setstructurepropertybyname"
            | "setboolpropertybyname"
            | "setintpropertybyname"
            | "setfloatpropertybyname"
            | "setstringpropertybyname"
            | "setnamepropertybyname"
            | "setbytepropertybyname"
            | "setvectorpropertybyname"
            | "setrotatorpropertybyname"
            | "constructobjectautonamebp"
            | "getcustomactorlist"
            | "getalllocalplayercharacters"
            | "getalllocalplayercontrollers"
            | "getshootercharacterfromcontroller"
            | "getplayercharacterbycontroller"
            | "stringtointascii"
            | "formatastime"
            | "bpgetweightedrandomindex"
            | "vectordistance"
            | "getanglebetweenvectorspure"
            | "sortactorsbydistance"
            | "multicastdrawdebugline"
            // Literals
            | "makeliteralint"
            | "makeliteralfloat"
            | "makeliteralbool"
            | "makeliteralbyte"
            | "makeliteralname"
            | "makeliteralstring"
            | "makeliteraltext"
            // Logging, debug & misc VictoryCore helpers
            | "printwarning"
            | "printmessageinshippingbuild"
            | "drawdebugline"
            | "drawdebugsphere"
            | "drawdebugbox"
            | "drawdebugpoint"
            | "drawdebugstring"
            | "flushpersistentdebuglines"
            | "maprangetocurveclamped"
            | "playcompanionreactiononsoleplayer"
            | "playcompanionreactiontoplayers"
            | "executeconsolecommand"
    )
}

fn a(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::None)
}

fn parse_ignore_actors(val: Option<&Value>) -> Vec<ObjectId> {
    match val {
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_object).collect(),
        _ => Vec::new(),
    }
}

fn trace_channel_from_u8(v: u8) -> CollisionChannel {
    CollisionChannel::from_u8(v).unwrap_or(CollisionChannel::Visibility)
}

fn perform_line_trace(
    host: &ArkNativeHost,
    start: Vec3,
    end: Vec3,
    channel: CollisionChannel,
    trace_complex: bool,
    ignore: &[ObjectId],
) -> Option<Value> {
    if let Some(scene) = &host.physics {
        let mut filter = QueryFilter::by_channel(channel);
        filter.trace_complex = trace_complex;
        for &ig in ignore {
            filter.ignore_user_ids.push(ig.0 as u32);
        }
        let s = ark_physics::Vec3::new(start.x, start.y, start.z);
        let e = ark_physics::Vec3::new(end.x, end.y, end.z);
        if let Some(hit) = scene.line_trace_single(s, e, &filter) {
            let hit_actor = (hit.user_id != 0).then_some(ObjectId(u64::from(hit.user_id)));
            return Some(make_hit_result_value(&hit, hit_actor));
        }
    }

    // Fallback: segment proximity test against live actors in `ark-world` spatial grid.
    let mid = Vec3::new((start.x + end.x) * 0.5, (start.y + end.y) * 0.5, (start.z + end.z) * 0.5);
    let seg = Vec3::new(end.x - start.x, end.y - start.y, end.z - start.z);
    let seg_len_sq = seg.len_sq();
    let seg_len = seg_len_sq.sqrt();
    let radius = seg_len * 0.5 + 100.0;
    let candidates = host.query_actors_in_radius(mid, radius);
    let mut best_t = f32::INFINITY;
    let mut best_actor: Option<ObjectId> = None;
    let mut best_point = Vec3::ZERO;
    for id in candidates {
        if ignore.contains(&id) {
            continue;
        }
        let loc = host.get_actor_location(id);
        let to_p = Vec3::new(loc.x - start.x, loc.y - start.y, loc.z - start.z);
        let t = if seg_len_sq > 1e-6 {
            (to_p.dot(seg) / seg_len_sq).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let closest = Vec3::new(start.x + seg.x * t, start.y + seg.y * t, start.z + seg.z * t);
        let dist_sq = Vec3::new(loc.x - closest.x, loc.y - closest.y, loc.z - closest.z).len_sq();
        if dist_sq <= 64.0 * 64.0 && t < best_t {
            best_t = t;
            best_actor = Some(id);
            best_point = closest;
        }
    }
    best_actor.map(|actor_id| {
        let hit = ark_physics::HitResult {
            blocking_hit: true,
            start_penetrating: false,
            time: best_t,
            distance: best_t * seg_len,
            location: ark_physics::Vec3::new(best_point.x, best_point.y, best_point.z),
            impact_point: ark_physics::Vec3::new(best_point.x, best_point.y, best_point.z),
            normal: ark_physics::Vec3::new(0.0, 0.0, 1.0),
            impact_normal: ark_physics::Vec3::new(0.0, 0.0, 1.0),
            penetration_depth: 0.0,
            body_index: 0,
            user_id: actor_id.0 as u32,
            face_index: 0,
            material_index: 0,
        };
        make_hit_result_value(&hit, Some(actor_id))
    })
}

pub fn call(
    host: &mut ArkNativeHost,
    target: Option<ObjectId>,
    lower_name: &str,
    args: &mut [Value],
) -> Result<Option<Option<Value>>, VmError> {
    let v: Option<Value> = match lower_name {
        // --- Network / Server environment ---
        "isserver" | "isrunningonserver" => Some(Value::Bool(host.is_server)),
        "isdedicatedserver" => Some(Value::Bool(host.is_dedicated_server)),
        "isclient" => Some(Value::Bool(!host.is_dedicated_server)),
        "isstandalone" => Some(Value::Bool(!host.is_dedicated_server && host.is_server)),
        "canruncosmeticevents" => Some(Value::Bool(!host.is_dedicated_server)),
        "switchnetworkmode" => {
            // SwitchNetworkMode(WorldContextObject, OutMode)
            let mode = if host.is_dedicated_server {
                1u8 // DedicatedServer
            } else if host.is_server {
                0u8 // Standalone / Listen
            } else {
                2u8 // Client
            };
            if args.len() > 1 {
                args[1] = Value::Byte(mode);
            }
            Some(Value::Byte(mode))
        }
        "isloadingsavegame" => Some(Value::Bool(host.is_loading_save)),
        "isshipping" => Some(Value::Bool(true)),
        "bpgetprimarymapname" => Some(Value::Str(host.map_name.clone())),
        "getshootergameusersettings" => Some(Value::Object(Some(host.singleton_user_settings))),

        // --- World & Network Time ---
        "getgametimeinseconds" | "timeseconds" => Some(Value::Float(host.world_time_seconds() as f32)),
        "getworldsettings" => Some(Value::Object(Some(host.singleton_world_settings))),
        "getnetworktimeinseconds" => Some(Value::Double(host.network_time_seconds())),
        "timesince" | "staticgettimesince" => {
            // (WorldContextObject, SinceTime) or (SinceTime)
            let since = if args.len() >= 2 { a(args, 1).as_f64() } else { a(args, 0).as_f64() };
            Some(Value::Float((host.world_time_seconds() - since) as f32))
        }
        "timesince_network" => {
            let since = if args.len() >= 2 { a(args, 1).as_f64() } else { a(args, 0).as_f64() };
            Some(Value::Double(host.network_time_seconds() - since))
        }
        "istimesince" => {
            // VictoryCore::IsTimeSince(WorldContext, TimeVar, CheckDuration, bRequireNonZero)
            let since = a(args, 1).as_f64();
            let dur = a(args, 2).as_f64();
            let req_nz = args.get(3).is_some_and(Value::as_bool);
            let ok = (!req_nz || since > 0.0) && (host.world_time_seconds() - since >= dur);
            Some(Value::Bool(ok))
        }
        "istimesince_network" => {
            let since = a(args, 1).as_f64();
            let dur = a(args, 2).as_f64();
            let req_nz = args.get(3).is_some_and(Value::as_bool);
            let ok = (!req_nz || since > 0.0) && (host.network_time_seconds() - since >= dur);
            Some(Value::Bool(ok))
        }

        // --- Timers (backed by ark-world::TimerManager) ---
        "k2_settimer" => {
            // K2_SetTimer(Object, FunctionName, Time, bLooping) -> float (handle / rate)
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let fn_name = a(args, 1).as_str_value();
            let rate = a(args, 2).as_f32();
            let looping = a(args, 3).as_bool();
            let h = host.set_named_timer(owner, &fn_name, rate, looping);
            Some(Value::Int(h.index as i32))
        }
        "k2_settimerdelegate" => {
            // K2_SetTimerDelegate(Delegate, Time, bLooping)
            let (owner, fn_name) = match a(args, 0) {
                Value::Delegate(d) => (d.object.or(target).unwrap_or(host.singleton_world), d.function),
                _ => (target.unwrap_or(host.singleton_world), String::new()),
            };
            let rate = a(args, 1).as_f32();
            let looping = a(args, 2).as_bool();
            let h = host.set_named_timer(owner, &fn_name, rate, looping);
            Some(Value::Int(h.index as i32))
        }
        "k2_settimerfornexttick" => {
            // (Object, FunctionName, ...) or (WorldContext, Object, FunctionName)
            let (owner, fn_name) = if args.len() >= 3 && matches!(args[1], Value::Object(_) | Value::WeakObject(_)) {
                (a(args, 1).as_object().or(target).unwrap_or(host.singleton_world), a(args, 2).as_str_value())
            } else {
                (a(args, 0).as_object().or(target).unwrap_or(host.singleton_world), a(args, 1).as_str_value())
            };
            let h = host.set_named_timer_next_tick(owner, &fn_name);
            Some(Value::Int(h.index as i32))
        }
        "k2_settimerfornexttickdelegate" => {
            let (owner, fn_name) = match a(args, 0) {
                Value::Delegate(d) => (d.object.or(target).unwrap_or(host.singleton_world), d.function),
                _ => (target.unwrap_or(host.singleton_world), String::new()),
            };
            let h = host.set_named_timer_next_tick(owner, &fn_name);
            Some(Value::Int(h.index as i32))
        }
        "k2_cleartimer" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let fn_name = a(args, 1).as_str_value();
            host.clear_named_timer(owner, &fn_name);
            None
        }
        "k2_cleartimerhandle" => {
            if let Some(owner) = target {
                host.clear_all_timers_for(owner);
            }
            None
        }
        "k2_istimeractive" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let fn_name = a(args, 1).as_str_value();
            Some(Value::Bool(host.is_named_timer_active(owner, &fn_name)))
        }
        "k2_istimeractivehandle" => Some(Value::Bool(false)),
        "k2_istimerpaused" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let fn_name = a(args, 1).as_str_value();
            Some(Value::Bool(host.is_named_timer_paused(owner, &fn_name)))
        }
        "k2_pausetimer" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let fn_name = a(args, 1).as_str_value();
            host.pause_named_timer(owner, &fn_name);
            None
        }
        "k2_unpausetimer" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let fn_name = a(args, 1).as_str_value();
            host.unpause_named_timer(owner, &fn_name);
            None
        }
        "k2_gettimerremainingtime" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let fn_name = a(args, 1).as_str_value();
            Some(Value::Float(host.named_timer_remaining(owner, &fn_name)))
        }
        "k2_gettimerelapsedtime" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let fn_name = a(args, 1).as_str_value();
            Some(Value::Float(host.named_timer_elapsed(owner, &fn_name)))
        }
        "k2_timerexists" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let fn_name = a(args, 1).as_str_value();
            Some(Value::Bool(host.named_timer_exists(owner, &fn_name)))
        }
        "delay" | "retriggerabledelay" => {
            // Latent action: Delay(WorldContextObject, Duration, LatentInfo)
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let duration = a(args, 1).as_f32().max(0.001);
            let exec_fn = a(args, 2).get_struct_field("ExecutionFunction").as_str_value();
            let cb_name = if exec_fn.is_empty() { format!("__delay_{}", owner.0) } else { exec_fn };
            if lower_name == "retriggerabledelay" {
                host.clear_named_timer(owner, &cb_name);
            }
            host.set_named_timer(owner, &cb_name, duration, false);
            None
        }

        // --- Physics Traces & Overlaps ---
        "linetracesingle_new" | "linetracesingleforobjects" => {
            // LineTraceSingle_NEW(WorldContext, Start, End, TraceChannel, bTraceComplex, ActorsToIgnore, DrawDebugType, OutHit, bIgnoreSelf) -> bool
            let start = a(args, 1).as_vector();
            let end = a(args, 2).as_vector();
            let chan = trace_channel_from_u8(a(args, 3).as_u8());
            let complex = a(args, 4).as_bool();
            let mut ignore = parse_ignore_actors(args.get(5));
            if args.get(8).is_some_and(Value::as_bool)
                && let Some(self_id) = a(args, 0).as_object().or(target)
            {
                ignore.push(self_id);
            }
            if let Some(hit_val) = perform_line_trace(host, start, end, chan, complex, &ignore) {
                if args.len() > 7 {
                    args[7] = hit_val;
                }
                Some(Value::Bool(true))
            } else {
                if args.len() > 7 {
                    args[7] = empty_hit_result_value();
                }
                Some(Value::Bool(false))
            }
        }
        "linetracemulti_new" | "linetracemultiforobjects" => {
            let start = a(args, 1).as_vector();
            let end = a(args, 2).as_vector();
            let chan = trace_channel_from_u8(a(args, 3).as_u8());
            let complex = a(args, 4).as_bool();
            let ignore = parse_ignore_actors(args.get(5));
            let hits: Vec<Value> = if let Some(scene) = &host.physics {
                let mut filter = QueryFilter::by_channel(chan);
                filter.trace_complex = complex;
                for &ig in &ignore {
                    filter.ignore_user_ids.push(ig.0 as u32);
                }
                scene
                    .line_trace_multi(
                        ark_physics::Vec3::new(start.x, start.y, start.z),
                        ark_physics::Vec3::new(end.x, end.y, end.z),
                        &filter,
                    )
                    .iter()
                    .map(|h| make_hit_result_value(h, (h.user_id != 0).then_some(ObjectId(u64::from(h.user_id)))))
                    .collect()
            } else {
                perform_line_trace(host, start, end, chan, complex, &ignore).into_iter().collect()
            };
            let any = !hits.is_empty();
            if args.len() > 7 {
                args[7] = Value::Array(hits);
            }
            Some(Value::Bool(any))
        }
        "spheretracesingle_new" | "spheretracemulti_new" => {
            // (WorldContext, Start, End, Radius, TraceChannel, bTraceComplex, ActorsToIgnore, DrawDebugType, OutHit(s), bIgnoreSelf)
            let start = a(args, 1).as_vector();
            let end = a(args, 2).as_vector();
            let radius = a(args, 3).as_f32().max(1.0);
            let chan = trace_channel_from_u8(a(args, 4).as_u8());
            let ignore = parse_ignore_actors(args.get(6));
            let hit_opt = if let Some(scene) = &host.physics {
                let mut filter = QueryFilter::by_channel(chan);
                for &ig in &ignore {
                    filter.ignore_user_ids.push(ig.0 as u32);
                }
                scene
                    .sweep_sphere(
                        ark_physics::Vec3::new(start.x, start.y, start.z),
                        ark_physics::Vec3::new(end.x, end.y, end.z),
                        radius,
                        &filter,
                    )
                    .map(|h| make_hit_result_value(&h, (h.user_id != 0).then_some(ObjectId(u64::from(h.user_id)))))
            } else {
                perform_line_trace(host, start, end, chan, false, &ignore)
            };
            let hit_any = hit_opt.is_some();
            if lower_name == "spheretracesingle_new" {
                if args.len() > 8 {
                    args[8] = hit_opt.unwrap_or_else(empty_hit_result_value);
                }
            } else if args.len() > 8 {
                args[8] = Value::Array(hit_opt.into_iter().collect());
            }
            Some(Value::Bool(hit_any))
        }
        "bpfasttrace" => {
            // VictoryCore::BPFastTrace(WorldContext, TraceEnd, TraceStart, bTraceComplex, ActorToIgnore) -> bool
            let end = a(args, 1).as_vector();
            let start = a(args, 2).as_vector();
            let complex = a(args, 3).as_bool();
            let ignore: Vec<ObjectId> = a(args, 4).as_object().into_iter().collect();
            let hit = perform_line_trace(host, start, end, CollisionChannel::Visibility, complex, &ignore).is_some();
            Some(Value::Bool(hit))
        }
        "vtracesinglebp" => {
            // VictoryCore::VTraceSingleBP(WorldContext, Start, End, Channel, bTraceComplex, ActorsToIgnore, OutHit, ...) -> bool
            let start = a(args, 1).as_vector();
            let end = a(args, 2).as_vector();
            let chan = trace_channel_from_u8(a(args, 3).as_u8());
            let complex = a(args, 4).as_bool();
            let ignore = parse_ignore_actors(args.get(5));
            let hit_opt = perform_line_trace(host, start, end, chan, complex, &ignore);
            let ok = hit_opt.is_some();
            // OutHit is typically at arg 6 or 7 depending on VictoryCore overload.
            if args.len() > 7 && matches!(args[7], Value::Struct { .. } | Value::None) {
                args[7] = hit_opt.unwrap_or_else(empty_hit_result_value);
            } else if args.len() > 6 {
                args[6] = hit_opt.unwrap_or_else(empty_hit_result_value);
            }
            Some(Value::Bool(ok))
        }
        "sphereoverlapactors_new" | "boxoverlapactors_new" => {
            // (WorldContext, SpherePos, Radius/Extent, ObjectTypes, ActorClassFilter, ActorsToIgnore, OutActors) -> bool
            let center = a(args, 1).as_vector();
            let radius = match a(args, 2) {
                Value::Vector(ext) => ext.len(),
                other => other.as_f32(),
            };
            let filter_cls = match a(args, 4) {
                Value::Class(Some(c)) => Some(c),
                _ => None,
            };
            let ignore = parse_ignore_actors(args.get(5));
            let found: Vec<Value> = host
                .query_actors_in_radius(center, radius)
                .into_iter()
                .filter(|id| !ignore.contains(id))
                .filter(|&id| filter_cls.as_deref().is_none_or(|c| host.is_a(id, c)))
                .map(|id| Value::Object(Some(id)))
                .collect();
            let any = !found.is_empty();
            if args.len() > 6 {
                args[6] = Value::Array(found);
            }
            Some(Value::Bool(any))
        }
        "serveroctreeoverlapactors" => {
            // VictoryCore::ServerOctreeOverlapActors(OutActors, WorldContext, Pos, Radius, [FilterMask])
            let (out_idx, center, radius) = if args.len() >= 4 && matches!(args[2], Value::Vector(_)) {
                (0usize, a(args, 2).as_vector(), a(args, 3).as_f32())
            } else {
                (args.len().saturating_sub(1), a(args, 1).as_vector(), a(args, 2).as_f32())
            };
            let found: Vec<Value> = host
                .query_actors_in_radius(center, radius)
                .into_iter()
                .map(|id| Value::Object(Some(id)))
                .collect();
            let any = !found.is_empty();
            if let Some(slot) = args.get_mut(out_idx) {
                *slot = Value::Array(found.clone());
            }
            Some(Value::Bool(any))
        }
        "serveroctreeoverlapactorsclass" => {
            // VictoryCore::ServerOctreeOverlapActorsClass(OutActors, WorldContext, Pos, Radius, Mask, ClassFilter)
            let center = if matches!(a(args, 2), Value::Vector(_)) { a(args, 2).as_vector() } else { a(args, 1).as_vector() };
            let radius = if matches!(a(args, 2), Value::Vector(_)) { a(args, 3).as_f32() } else { a(args, 2).as_f32() };
            let filter_cls = args.iter().rev().find_map(|v| match v {
                Value::Class(Some(c)) => Some(c.clone()),
                _ => None,
            });
            let found: Vec<Value> = host
                .query_actors_in_radius(center, radius)
                .into_iter()
                .filter(|&id| filter_cls.as_deref().is_none_or(|c| host.is_a(id, c)))
                .map(|id| Value::Object(Some(id)))
                .collect();
            let any = !found.is_empty();
            if let Some(slot) = args.first_mut() {
                *slot = Value::Array(found);
            }
            Some(Value::Bool(any))
        }
        "getcomponentbounds" => {
            // GetComponentBounds(Component, Origin out, BoxExtent out, SphereRadius out)
            let comp = a(args, 0).as_object();
            let origin = comp.map_or(Vec3::ZERO, |id| host.get_actor_location(id));
            let extent = Vec3::new(50.0, 50.0, 50.0);
            if args.len() > 1 {
                args[1] = Value::Vector(origin);
            }
            if args.len() > 2 {
                args[2] = Value::Vector(extent);
            }
            if args.len() > 3 {
                args[3] = Value::Float(extent.len());
            }
            None
        }

        // --- Reflection, CDOs, Interfaces & Dynamic Properties ---
        "getclassdefaultobject" | "getdefaultobject" => {
            let cls_name = match a(args, 0) {
                Value::Class(Some(c)) => Some(c),
                Value::Object(Some(id)) => host.get_class_name(id),
                Value::Str(s) if !s.is_empty() => Some(s),
                _ => None,
            };
            let cdo = cls_name.and_then(|c| host.resolve_object(&format!("Default__{c}")));
            Some(Value::Object(cdo))
        }
        "ischildofclasses" => {
            // VictoryCore::IsChildOfClasses(TestClass, ClassArray) -> bool
            let test_cls = match a(args, 0) {
                Value::Class(Some(c)) => Some(c),
                Value::Object(Some(id)) => host.get_class_name(id),
                _ => None,
            };
            let ok = match (test_cls, args.get(1)) {
                (Some(child), Some(Value::Array(parents))) => parents.iter().any(|p| match p {
                    Value::Class(Some(pc)) => host.class_is_child_of(&child, pc),
                    _ => false,
                }),
                _ => false,
            };
            Some(Value::Bool(ok))
        }
        "doesimplementinterface" => {
            let obj = a(args, 0).as_object();
            let iface = match a(args, 1) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let ok = obj.is_some_and(|id| host.implements_interface(id, &iface));
            Some(Value::Bool(ok))
        }
        "setobjectpropertybyname"
        | "setstructurepropertybyname"
        | "setboolpropertybyname"
        | "setintpropertybyname"
        | "setfloatpropertybyname"
        | "setstringpropertybyname"
        | "setnamepropertybyname"
        | "setbytepropertybyname"
        | "setvectorpropertybyname"
        | "setrotatorpropertybyname" => {
            if let Some(obj) = a(args, 0).as_object() {
                let prop = a(args, 1).as_str_value();
                let val = a(args, 2);
                let _ = host.set_property(obj, &prop, val);
            }
            None
        }
        "constructobjectautonamebp" => {
            // VictoryCore::ConstructObjectAutoNameBP(ObjectClass, Outer) -> Object
            let cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let outer = a(args, 1).as_object();
            let id = host.spawn_actor_at(if cls.is_empty() { "Object" } else { &cls }, Vec3::ZERO, outer);
            Some(Value::Object(Some(id)))
        }
        "getcustomactorlist" => {
            // VictoryCore::GetCustomActorList(WorldContext, Tag/Filter) -> Array<Actor>
            let tag = a(args, 1).as_str_value();
            let list: Vec<Value> = if tag.is_empty() {
                Vec::new()
            } else {
                host.find_actors_with_tag(&tag)
                    .into_iter()
                    .map(|id| Value::Object(Some(id)))
                    .collect()
            };
            Some(Value::Array(list))
        }
        "getalllocalplayercharacters" => {
            let chars: Vec<Value> = host
                .find_actors_by_class("ShooterCharacter")
                .into_iter()
                .map(|id| Value::Object(Some(id)))
                .collect();
            Some(Value::Array(chars))
        }
        "getalllocalplayercontrollers" => {
            let pcs: Vec<Value> = host
                .find_actors_by_class("PlayerController")
                .into_iter()
                .map(|id| Value::Object(Some(id)))
                .collect();
            Some(Value::Array(pcs))
        }
        "getshootercharacterfromcontroller" | "getplayercharacterbycontroller" => {
            let pc = a(args, 0).as_object();
            let pawn = pc.and_then(|id| host.get_controlled_pawn(id));
            Some(Value::Object(pawn))
        }
        "stringtointascii" => {
            let s = a(args, 0).as_str_value();
            Some(Value::Int(s.bytes().next().map_or(0, i32::from)))
        }
        "formatastime" => {
            let total = a(args, 0).as_f32().max(0.0) as u64;
            let h = total / 3600;
            let m = (total % 3600) / 60;
            let s = total % 60;
            Some(Value::Str(if h > 0 { format!("{h:02}:{m:02}:{s:02}") } else { format!("{m:02}:{s:02}") }))
        }
        "bpgetweightedrandomindex" => {
            let weights: Vec<f32> = match args.first() {
                Some(Value::Array(items)) => items.iter().map(Value::as_f32).collect(),
                _ => Vec::new(),
            };
            let sum: f32 = weights.iter().copied().filter(|w| *w > 0.0).sum();
            let mut idx = 0i32;
            if sum > 0.0 {
                let mut roll = host.rng.next_f32() * sum;
                for (i, w) in weights.iter().enumerate() {
                    roll -= w.max(0.0);
                    if roll <= 0.0 {
                        idx = i as i32;
                        break;
                    }
                }
            }
            Some(Value::Int(idx))
        }
        "vectordistance" => {
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            Some(Value::Float(Vec3::new(u.x - v.x, u.y - v.y, u.z - v.z).len()))
        }
        "getanglebetweenvectorspure" => {
            let u = a(args, 0).as_vector().normalized(1e-6);
            let v = a(args, 1).as_vector().normalized(1e-6);
            Some(Value::Float(u.dot(v).clamp(-1.0, 1.0).acos().to_degrees()))
        }
        "sortactorsbydistance" => {
            let origin = a(args, 1).as_vector();
            if let Some(Value::Array(list)) = args.first_mut() {
                list.sort_by(|x, y| {
                    let dx = x.as_object().map_or(f32::INFINITY, |id| {
                        let p = host.get_actor_location(id);
                        Vec3::new(p.x - origin.x, p.y - origin.y, p.z - origin.z).len_sq()
                    });
                    let dy = y.as_object().map_or(f32::INFINITY, |id| {
                        let p = host.get_actor_location(id);
                        Vec3::new(p.x - origin.x, p.y - origin.y, p.z - origin.z).len_sq()
                    });
                    dx.total_cmp(&dy)
                });
            }
            None
        }
        "multicastdrawdebugline" => {
            host.debug_draws += 1;
            None
        }

        // --- Literals ---
        "makeliteralint" => Some(Value::Int(a(args, 0).as_i32())),
        "makeliteralfloat" => Some(Value::Float(a(args, 0).as_f32())),
        "makeliteralbool" => Some(Value::Bool(a(args, 0).as_bool())),
        "makeliteralbyte" => Some(Value::Byte(a(args, 0).as_u8())),
        "makeliteralname" => Some(Value::Name(a(args, 0).as_str_value())),
        "makeliteralstring" => Some(Value::Str(a(args, 0).as_str_value())),
        "makeliteraltext" => Some(Value::Text(FText::from_string(a(args, 0).as_str_value()))),

        // --- Logging, debug & misc VictoryCore ---
        "printwarning" | "printmessageinshippingbuild" => {
            let msg = a(args, 0).as_str_value();
            host.memory.print_log.push(msg);
            None
        }
        "drawdebugline" | "drawdebugsphere" | "drawdebugbox" | "drawdebugpoint" | "drawdebugstring" | "flushpersistentdebuglines" => {
            host.debug_draws += 1;
            None
        }
        "maprangetocurveclamped" => {
            // VictoryCore::MapRangeToCurveClamped(Value, InRangeA, InRangeB, OutRangeA, OutRangeB, Curve)
            let (val, in_a, in_b, out_a, out_b) = (
                a(args, 0).as_f32(),
                a(args, 1).as_f32(),
                a(args, 2).as_f32(),
                a(args, 3).as_f32(),
                a(args, 4).as_f32(),
            );
            let span = in_b - in_a;
            let pct = if span == 0.0 { 0.0 } else { ((val - in_a) / span).clamp(0.0, 1.0) };
            let curved = args
                .get(5)
                .and_then(Value::as_object)
                .and_then(|cid| host.eval_float_curve(cid, pct))
                .unwrap_or(pct);
            Some(Value::Float(out_a + (out_b - out_a) * curved))
        }
        "playcompanionreactiononsoleplayer" | "playcompanionreactiontoplayers" | "executeconsolecommand" => None,
        _ => return Ok(None),
    };
    Ok(Some(v))
}

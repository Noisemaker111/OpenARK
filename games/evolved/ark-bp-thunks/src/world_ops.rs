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
            | "iseditor"
            | "ispveserver"
            | "getprimaryworld"
            | "bpgetprimarymapname"
            | "getshootergameusersettings"
            // Time & VictoryCore time helpers
            | "getgametimeinseconds"
            | "getnetworktimeinseconds"
            | "getrealworldutctimeinseconds"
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
            | "spheretracesingleforobjects"
            | "spheretracemultiforobjects"
            | "boxtracesingle"
            | "boxtracemultiforobjects"
            | "sphereoverlapactors_new"
            | "sphereoverlapactorssimple"
            | "boxoverlapactors_new"
            | "bpfasttrace"
            | "vtracesinglebp"
            | "vtracemultibp"
            | "capsuleoverlapfast"
            | "getgroundlocation"
            | "serveroctreeoverlapactors"
            | "serveroctreeoverlapactorsclass"
            | "getcomponentbounds"
            // Reflection, CDOs, interfaces & dynamic property mutation
            | "getclassdefaultobject"
            | "getdefaultobject"
            | "ischildofclasses"
            | "doesimplementinterface"
            | "stringreferencetoclass"
            | "classtostringreference"
            | "classreftoobjectref"
            | "bploadclass"
            | "getobjectpathname"
            | "getclasspathname"
            | "getclassstring"
            | "vnewobjectfromblueprint"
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
            | "getspecialactorlist"
            | "getalllocalplayercharacters"
            | "getalllocalplayercontrollers"
            | "getshootercharacterfromcontroller"
            | "getplayercharacterbycontroller"
            | "getshootercharacterfrompawn"
            | "stringtointascii"
            | "inttostringascii"
            | "getnewlinecharacter"
            | "formatastime"
            | "bpformatastimelong"
            | "bpgetweightedrandomindex"
            | "getweightedrandomindexfromarray"
            | "vectordistance"
            | "isdistancelessthan"
            | "getanglebetweenvectorspure"
            | "getanglebetweenvectors"
            | "sortactorsbydistance"
            | "changesaturation"
            | "multicastdrawdebugline"
            | "multicastdrawdebugsphere"
            | "callgloballevelevent"
            | "bpprojectworldtoscreenposition"
            | "getcurrentcameraexposure"
            | "steamoverlayopenurl"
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
            | "simplecurveeval"
            | "simplecurveinterpclamped"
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

/// Maps UE 4.5 `ETraceTypeQuery` (`UKismetSystemLibrary::LineTraceSingle_NEW` etc.) to
/// `ECollisionChannel` (`UEngineTypes::ConvertToCollisionChannel` `0x142529e20`).
fn trace_type_query_to_channel(v: u8) -> CollisionChannel {
    match v {
        0 | 1 => CollisionChannel::Visibility, // TraceTypeQuery1 = Visibility, TraceTypeQuery2 = Camera
        other => CollisionChannel::from_u8(other).unwrap_or(CollisionChannel::Visibility),
    }
}

/// Evaluates `UVictoryCore::SimpleCurveEval` (`0x14127cf70`) for all `ESimpleCurve::Type` (0..=34).
fn simple_curve_eval(x: f32, curve_type: u8) -> f32 {
    let clamped = x.clamp(-0.999_999_9, 0.999_999_9);
    let ax = clamped.abs();
    let half_pi_x = clamped * std::f32::consts::FRAC_PI_2;
    let exp_for = |idx: u8| -> f32 { 0.5 * f32::from(idx) };
    match curve_type {
        0 => 1.0 - ax,
        1..=7 => 1.0 - ax.powf(exp_for(curve_type)),
        8..=14 => half_pi_x.cos().max(0.0).powf(exp_for(curve_type - 7)),
        15..=21 => 1.0 - half_pi_x.sin().abs().powf(exp_for(curve_type - 14)),
        22..=28 => {
            let m = (1.0 - ax).min(half_pi_x.cos()).max(0.0);
            m.powf(exp_for(curve_type - 21))
        }
        29..=35 => {
            let m = (ax * 2.0 - 1.0).max(0.0);
            1.0 - m.powf(exp_for(curve_type - 28))
        }
        _ => 1.0 - ax,
    }
}

fn simple_curve_interp_clamped(out_a: f32, out_b: f32, alpha: f32, curve_type: u8) -> f32 {
    // UVictoryCore::SimpleCurveInterpClampedGeneric<float> @ 0x1402f3950
    let t = alpha.clamp(0.0, 1.0);
    let curved = simple_curve_eval(1.0 - t, curve_type);
    out_a + curved * (out_b - out_a)
}

fn has_valid_world_arg(args: &[Value]) -> bool {
    !matches!(args.first(), Some(Value::Object(None) | Value::None))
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
        "isserver" => {
            // UKismetSystemLibrary::execIsServer @ 0x1429e2790
            Some(Value::Bool(host.is_server && has_valid_world_arg(args)))
        }
        "isdedicatedserver" => {
            // UKismetSystemLibrary::execIsDedicatedServer @ 0x1429e2a10
            Some(Value::Bool(host.is_dedicated_server))
        }
        "isrunningonserver" => {
            // UKismetSystemLibrary::execIsRunningOnServer @ 0x1429e2890:
            // ExpandEnumAsExecs branch node: 0 = True (on server), 1 = False (not on server)
            let on_server = host.is_server && has_valid_world_arg(args);
            let branch = if on_server { 0u8 } else { 1u8 };
            if args.len() > 1 {
                args[1] = Value::Byte(branch);
                None
            } else {
                Some(Value::Bool(on_server))
            }
        }
        "isclient" => Some(Value::Bool(!host.is_dedicated_server)),
        "isstandalone" => Some(Value::Bool(!host.is_dedicated_server && host.is_server)),
        "canruncosmeticevents" => {
            // UKismetSystemLibrary::execCanRunCosmeticEvents @ 0x1429ed4c0:
            // ExpandEnumAsExecs branch node: 0 = CanRun, 1 = CannotRun (dedicated server = 1)
            let can_run = !host.is_dedicated_server;
            let branch = if can_run { 0u8 } else { 1u8 };
            if args.len() > 1 {
                args[1] = Value::Byte(branch);
                None
            } else {
                Some(Value::Bool(can_run))
            }
        }
        "switchnetworkmode" => {
            // UKismetSystemLibrary::execSwitchNetworkMode @ 0x1429d75b0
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
        "iseditor" => {
            // UVictoryCore::execIsEditor @ 0x141695960
            Some(Value::Bool(false))
        }
        "ispveserver" => {
            // UVictoryCore::IsPVEServer @ 0x141292480
            Some(Value::Bool(has_valid_world_arg(args) && host.is_pve_server()))
        }
        "getprimaryworld" => {
            // UVictoryCore::GetPrimaryWorld @ 0x1412948e0
            Some(Value::Object(Some(host.singleton_world)))
        }
        "bpgetprimarymapname" => Some(Value::Str(host.map_name.clone())),
        "getshootergameusersettings" => Some(Value::Object(Some(host.singleton_user_settings))),

        // --- World & Network Time ---
        "getgametimeinseconds" | "timeseconds" => Some(Value::Float(host.world_time_seconds() as f32)),
        "getworldsettings" => Some(Value::Object(Some(host.singleton_world_settings))),
        "getnetworktimeinseconds" => {
            // UVictoryCore::GetNetworkTimeInSeconds @ 0x14128c660
            let t = if has_valid_world_arg(args) { host.network_time_seconds() } else { 0.0 };
            Some(Value::Double(t))
        }
        "getrealworldutctimeinseconds" => {
            // UVictoryCore::GetRealWorldUtcTimeInSeconds @ 0x14128c720
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64());
            Some(Value::Double(secs))
        }
        "timesince" | "staticgettimesince" => {
            // UVictoryCore::StaticGetTimeSince @ 0x14128c610: (UWorld*, double Time) -> float
            if args.len() >= 2 {
                if !has_valid_world_arg(args) {
                    return Ok(Some(Some(Value::Float(0.0))));
                }
                let since = a(args, 1).as_f64();
                Some(Value::Float((host.world_time_seconds() - since) as f32))
            } else {
                let since = a(args, 0).as_f64();
                Some(Value::Float((host.world_time_seconds() - since) as f32))
            }
        }
        "timesince_network" => {
            // UVictoryCore::TimeSince_Network @ 0x141292750: (UWorld*, double Time) -> float
            if args.len() >= 2 {
                if !has_valid_world_arg(args) {
                    return Ok(Some(Some(Value::Float(0.0))));
                }
                let since = a(args, 1).as_f64();
                Some(Value::Float((host.network_time_seconds() - since) as f32))
            } else {
                let since = a(args, 0).as_f64();
                Some(Value::Float((host.network_time_seconds() - since) as f32))
            }
        }
        "istimesince" => {
            // UVictoryCore::IsTimeSince @ 0x1412927c0:
            // (UWorld* World, double Time, float Duration, bool bAllowZero) -> bool
            // True if (now - time) > duration OR (bAllowZero && time == 0.0).
            if !has_valid_world_arg(args) {
                return Ok(Some(Some(Value::Bool(false))));
            }
            let since = a(args, 1).as_f64();
            let dur = f64::from(a(args, 2).as_f32());
            let allow_zero = args.get(3).is_some_and(Value::as_bool);
            let elapsed = host.world_time_seconds() - since;
            let ok = elapsed > dur || (allow_zero && since == 0.0);
            Some(Value::Bool(ok))
        }
        "istimesince_network" => {
            // UVictoryCore::IsTimeSince_Network @ 0x141292660:
            // (UWorld* World, double Time, float Duration, bool bAllowZero) -> bool
            if !has_valid_world_arg(args) {
                return Ok(Some(Some(Value::Bool(false))));
            }
            let since = a(args, 1).as_f64();
            let dur = f64::from(a(args, 2).as_f32());
            let allow_zero = args.get(3).is_some_and(Value::as_bool);
            let elapsed = host.network_time_seconds() - since;
            let ok = elapsed > dur || (allow_zero && since == 0.0);
            Some(Value::Bool(ok))
        }

        // --- Timers (backed by ark-world::TimerManager) ---
        "k2_settimer" => {
            // UKismetSystemLibrary::K2_SetTimer @ 0x1425b5b60: (Object, FunctionName, Time, bLooping) -> void
            let owner = a(args, 0).as_object().or(target);
            let fn_name = a(args, 1).as_str_value();
            let rate = a(args, 2).as_f32();
            let looping = a(args, 3).as_bool();
            if let Some(o) = owner
                && !fn_name.is_empty()
            {
                let h = host.set_named_timer(o, &fn_name, rate, looping);
                Some(Value::Int(h.index as i32))
            } else {
                None
            }
        }
        "k2_settimerdelegate" => {
            // K2_SetTimerDelegate(Delegate, Time, bLooping)
            let (owner, fn_name) = match a(args, 0) {
                Value::Delegate(d) => (d.object.or(target), d.function),
                _ => (target, String::new()),
            };
            let rate = a(args, 1).as_f32();
            let looping = a(args, 2).as_bool();
            if let Some(o) = owner
                && !fn_name.is_empty()
            {
                let h = host.set_named_timer(o, &fn_name, rate, looping);
                Some(Value::Int(h.index as i32))
            } else {
                None
            }
        }
        "k2_settimerfornexttick" => {
            // UKismetSystemLibrary::K2_SetTimerForNextTick @ 0x1425b5c80:
            // (UObject* Object, FString FunctionName, bool bLooping)
            let (owner, fn_name) = if args.len() >= 3 && matches!(args[1], Value::Object(_) | Value::WeakObject(_)) {
                (a(args, 1).as_object().or(target), a(args, 2).as_str_value())
            } else {
                (a(args, 0).as_object().or(target), a(args, 1).as_str_value())
            };
            if let Some(o) = owner
                && !fn_name.is_empty()
            {
                let h = host.set_named_timer_next_tick(o, &fn_name);
                Some(Value::Int(h.index as i32))
            } else {
                None
            }
        }
        "k2_settimerfornexttickdelegate" => {
            let (owner, fn_name) = match a(args, 0) {
                Value::Delegate(d) => (d.object.or(target), d.function),
                _ => (target, String::new()),
            };
            if let Some(o) = owner
                && !fn_name.is_empty()
            {
                let h = host.set_named_timer_next_tick(o, &fn_name);
                Some(Value::Int(h.index as i32))
            } else {
                None
            }
        }
        "k2_cleartimer" => {
            // UKismetSystemLibrary::K2_ClearTimer @ 0x1425b5fc0
            if let Some(owner) = a(args, 0).as_object().or(target) {
                let fn_name = a(args, 1).as_str_value();
                host.clear_named_timer(owner, &fn_name);
            }
            None
        }
        "k2_cleartimerhandle" => {
            if let Some(owner) = target {
                host.clear_all_timers_for(owner);
            }
            None
        }
        "k2_istimeractive" => {
            // UKismetSystemLibrary::K2_IsTimerActive @ 0x1425b66a0
            let active = a(args, 0).as_object().or(target).is_some_and(|owner| {
                let fn_name = a(args, 1).as_str_value();
                host.is_named_timer_active(owner, &fn_name)
            });
            Some(Value::Bool(active))
        }
        "k2_istimeractivehandle" => Some(Value::Bool(false)),
        "k2_istimerpaused" => {
            let paused = a(args, 0).as_object().or(target).is_some_and(|owner| {
                let fn_name = a(args, 1).as_str_value();
                host.is_named_timer_paused(owner, &fn_name)
            });
            Some(Value::Bool(paused))
        }
        "k2_pausetimer" => {
            if let Some(owner) = a(args, 0).as_object().or(target) {
                let fn_name = a(args, 1).as_str_value();
                host.pause_named_timer(owner, &fn_name);
            }
            None
        }
        "k2_unpausetimer" => {
            if let Some(owner) = a(args, 0).as_object().or(target) {
                let fn_name = a(args, 1).as_str_value();
                host.unpause_named_timer(owner, &fn_name);
            }
            None
        }
        "k2_gettimerremainingtime" => {
            // UKismetSystemLibrary::K2_GetTimerRemainingTime @ 0x1425b70e0
            let rem = a(args, 0).as_object().or(target).map_or(-1.0, |owner| {
                let fn_name = a(args, 1).as_str_value();
                host.named_timer_remaining(owner, &fn_name)
            });
            Some(Value::Float(rem))
        }
        "k2_gettimerelapsedtime" => {
            let el = a(args, 0).as_object().or(target).map_or(-1.0, |owner| {
                let fn_name = a(args, 1).as_str_value();
                host.named_timer_elapsed(owner, &fn_name)
            });
            Some(Value::Float(el))
        }
        "k2_timerexists" => {
            let ex = a(args, 0).as_object().or(target).is_some_and(|owner| {
                let fn_name = a(args, 1).as_str_value();
                host.named_timer_exists(owner, &fn_name)
            });
            Some(Value::Bool(ex))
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
            // LineTraceSingle_NEW(WorldContext, Start, End, TraceChannel/ObjectTypes, bTraceComplex, ActorsToIgnore, DrawDebugType, OutHit, bIgnoreSelf) -> bool
            let start = a(args, 1).as_vector();
            let end = a(args, 2).as_vector();
            let chan = if lower_name == "linetracesingle_new" {
                trace_type_query_to_channel(a(args, 3).as_u8())
            } else {
                CollisionChannel::Visibility
            };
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
            let chan = if lower_name == "linetracemulti_new" {
                trace_type_query_to_channel(a(args, 3).as_u8())
            } else {
                CollisionChannel::Visibility
            };
            let complex = a(args, 4).as_bool();
            let mut ignore = parse_ignore_actors(args.get(5));
            if args.get(8).is_some_and(Value::as_bool)
                && let Some(self_id) = a(args, 0).as_object().or(target)
            {
                ignore.push(self_id);
            }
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
        "spheretracesingle_new" | "spheretracemulti_new" | "spheretracesingleforobjects"
        | "spheretracemultiforobjects" => {
            // (WorldContext, Start, End, Radius, TraceChannel/ObjectTypes, bTraceComplex, ActorsToIgnore, DrawDebugType, OutHit(s), bIgnoreSelf)
            let start = a(args, 1).as_vector();
            let end = a(args, 2).as_vector();
            let radius = a(args, 3).as_f32().max(1.0);
            let chan = if lower_name == "spheretracesingleforobjects" {
                CollisionChannel::Visibility
            } else {
                trace_type_query_to_channel(a(args, 4).as_u8())
            };
            let mut ignore = parse_ignore_actors(args.get(6));
            if args.get(9).is_some_and(Value::as_bool)
                && let Some(self_id) = a(args, 0).as_object().or(target)
            {
                ignore.push(self_id);
            }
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
            if lower_name == "spheretracemulti_new" || lower_name == "spheretracemultiforobjects" {
                if args.len() > 8 {
                    args[8] = Value::Array(hit_opt.into_iter().collect());
                }
            } else if args.len() > 8 {
                args[8] = hit_opt.unwrap_or_else(empty_hit_result_value);
            }
            Some(Value::Bool(hit_any))
        }
        "boxtracesingle" | "boxtracemultiforobjects" => {
            // UKismetSystemLibrary::BoxTraceSingle @ 0x1425bc110 / BoxTraceMultiForObjects @ 0x1425bf660:
            // (WorldContext, Start, End, HalfSize, Orientation, Channel/ObjectTypes, bTraceComplex, ActorsToIgnore, DrawDebugType, OutHit(s), bIgnoreSelf)
            let start = a(args, 1).as_vector();
            let end = a(args, 2).as_vector();
            let half_size = a(args, 3).as_vector();
            let radius = half_size.len().max(1.0);
            let chan = if lower_name == "boxtracesingle" {
                trace_type_query_to_channel(a(args, 5).as_u8())
            } else {
                CollisionChannel::Visibility
            };
            let mut ignore = parse_ignore_actors(args.get(7));
            if args.get(10).is_some_and(Value::as_bool)
                && let Some(self_id) = a(args, 0).as_object().or(target)
            {
                ignore.push(self_id);
            }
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
            if lower_name == "boxtracemultiforobjects" {
                if args.len() > 9 {
                    args[9] = Value::Array(hit_opt.into_iter().collect());
                }
            } else if args.len() > 9 {
                args[9] = hit_opt.unwrap_or_else(empty_hit_result_value);
            }
            Some(Value::Bool(hit_any))
        }
        "bpfasttrace" => {
            // UVictoryCore::BPFastTrace @ 0x1412812f0:
            // (UWorld* World, FVector TraceEnd, FVector TraceStart, AActor* ActorToIgnore, float DrawDebugTime) -> bool
            // Returns TRUE if line-of-sight is UNBLOCKED (no hit) on ECC_GameTraceChannel11 (StationaryObjects)!
            if !has_valid_world_arg(args) {
                return Ok(Some(Some(Value::Bool(true))));
            }
            let end = a(args, 1).as_vector();
            let start = a(args, 2).as_vector();
            let ignore: Vec<ObjectId> = a(args, 3).as_object().into_iter().collect();
            let hit = perform_line_trace(host, start, end, CollisionChannel::StationaryObjects, false, &ignore).is_some();
            Some(Value::Bool(!hit))
        }
        "vtracesinglebp" => {
            // UVictoryCore::VTraceSingleBP @ 0x14128cdd0:
            // (UWorld* World, FHitResult& OutHit, FVector Start, FVector End, ECollisionChannel Channel,
            //  int ObjectTypesMask, FName TraceTag, bool bTraceComplex, AActor* ActorToIgnore, float Radius) -> bool
            if args.len() > 1 {
                args[1] = empty_hit_result_value();
            }
            if !has_valid_world_arg(args) {
                return Ok(Some(Some(Value::Bool(false))));
            }
            let start = a(args, 2).as_vector();
            let end = a(args, 3).as_vector();
            let chan = trace_channel_from_u8(a(args, 4).as_u8());
            let complex = a(args, 7).as_bool();
            let ignore: Vec<ObjectId> = a(args, 8).as_object().into_iter().collect();
            let hit_opt = perform_line_trace(host, start, end, chan, complex, &ignore);
            let ok = hit_opt.is_some();
            if args.len() > 1 {
                args[1] = hit_opt.unwrap_or_else(empty_hit_result_value);
            }
            Some(Value::Bool(ok))
        }
        "vtracemultibp" => {
            // UVictoryCore::VTraceMultiBP @ 0x141290480:
            // (UWorld* World, TArray<FHitResult>& OutHits, FVector Start, FVector End, AActor* Ignore, ..., ECollisionChannel Channel [9], ...)
            if !has_valid_world_arg(args) {
                if args.len() > 1 {
                    args[1] = Value::Array(Vec::new());
                }
                return Ok(Some(Some(Value::Bool(false))));
            }
            let start = a(args, 2).as_vector();
            let end = a(args, 3).as_vector();
            let mut ignore: Vec<ObjectId> = a(args, 4).as_object().into_iter().collect();
            if let Some(ig2) = a(args, 14).as_object() {
                ignore.push(ig2);
            }
            if let Some(ig3) = a(args, 15).as_object() {
                ignore.push(ig3);
            }
            let chan = trace_channel_from_u8(a(args, 9).as_u8());
            let complex = a(args, 12).as_bool();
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
            if args.len() > 1 {
                args[1] = Value::Array(hits);
            }
            Some(Value::Bool(any))
        }
        "capsuleoverlapfast" => {
            // UVictoryCore::CapsuleOverlapFast @ 0x141273050:
            // (WorldContext, AActor*& OutHitActor, FVector Pos, FRotator Rot, float Radius, float HalfHeight, Channel, ..., AActor* Ignore [9], ...) -> bool
            let pos = a(args, 2).as_vector();
            let radius = a(args, 4).as_f32().max(a(args, 5).as_f32()).max(1.0);
            let ignore = a(args, 9).as_object();
            let found = host
                .query_actors_in_radius(pos, radius)
                .into_iter()
                .find(|&id| Some(id) != ignore);
            if args.len() > 1 {
                args[1] = Value::Object(found);
            }
            Some(Value::Bool(found.is_some()))
        }
        "getgroundlocation" => {
            // UVictoryCore::GetGroundLocation @ 0x141286130:
            // (UWorld* World, FVector& OutLocation, FVector Location, FVector StartOffset, FVector EndOffset) -> bool
            // Traces Location+StartOffset -> Location+EndOffset on ECC_GameTraceChannel17 (StationaryObjectsIk).
            if !has_valid_world_arg(args) {
                return Ok(Some(Some(Value::Bool(false))));
            }
            let base = a(args, 2).as_vector();
            let s_off = a(args, 3).as_vector();
            let e_off = a(args, 4).as_vector();
            let start = Vec3::new(base.x + s_off.x, base.y + s_off.y, base.z + s_off.z);
            let end = Vec3::new(base.x + e_off.x, base.y + e_off.y, base.z + e_off.z);
            if let Some(hit_val) = perform_line_trace(host, start, end, CollisionChannel::StationaryObjectsIk, false, &[])
                && hit_val.get_struct_field("bBlockingHit").as_bool()
            {
                if args.len() > 1 {
                    args[1] = Value::Vector(hit_val.get_struct_field("ImpactPoint").as_vector());
                }
                Some(Value::Bool(true))
            } else {
                Some(Value::Bool(false))
            }
        }
        "sphereoverlapactors_new" | "sphereoverlapactorssimple" | "boxoverlapactors_new" => {
            // UKismetSystemLibrary::SphereOverlapActorsSimple @ 0x1425b9370:
            // (WorldContext, SpherePos, Radius/Extent, ObjectTypes/ObjectType, ActorClassFilter, ActorsToIgnore, OutActors) -> bool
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
            // UVictoryCore::execServerOctreeOverlapActors @ 0x14168a890 / 0x1412871e0:
            // (UWorld* World, FVector Origin, float Radius, EServerOctreeGroup Group, bool bIncludeHibernated) -> TArray<AActor*>
            if !has_valid_world_arg(args) {
                return Ok(Some(Some(Value::Array(Vec::new()))));
            }
            let center = a(args, 1).as_vector();
            let radius = a(args, 2).as_f32();
            let found: Vec<Value> = host
                .query_actors_in_radius(center, radius)
                .into_iter()
                .map(|id| Value::Object(Some(id)))
                .collect();
            Some(Value::Array(found))
        }
        "serveroctreeoverlapactorsclass" => {
            // UVictoryCore::execServerOctreeOverlapActorsClass @ 0x14168a1d0 / 0x141288030:
            // (UWorld* World, FVector Origin, float Radius, EServerOctreeGroup Group, TSubclassOf<AActor> ClassFilter, bool bIncludeHibernated) -> TArray<AActor*>
            if !has_valid_world_arg(args) {
                return Ok(Some(Some(Value::Array(Vec::new()))));
            }
            let center = a(args, 1).as_vector();
            let radius = a(args, 2).as_f32();
            let filter_cls = match a(args, 4) {
                Value::Class(Some(c)) if !c.is_empty() => Some(c),
                Value::Str(s) if !s.is_empty() => Some(s),
                _ => None,
            };
            let found: Vec<Value> = host
                .query_actors_in_radius(center, radius)
                .into_iter()
                .filter(|&id| filter_cls.as_deref().is_none_or(|c| host.is_a(id, c)))
                .map(|id| Value::Object(Some(id)))
                .collect();
            Some(Value::Array(found))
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
            // UVictoryCore::GetClassDefaultObject @ 0x141270690 / GetDefaultObject @ 0x1412704c0
            let cls_name = match a(args, 0) {
                Value::Class(Some(c)) if !c.is_empty() => Some(c),
                Value::Object(Some(id)) => host.get_class_name(id),
                Value::Str(s) if !s.is_empty() => Some(s),
                _ => None,
            };
            let cdo = cls_name.and_then(|c| host.resolve_object(&format!("Default__{c}")));
            Some(Value::Object(cdo))
        }
        "ischildofclasses" => {
            // UVictoryCore::IsChildOfClasses @ 0x141292140:
            // (TSubclassOf<UObject> TestClass, TArray<TSubclassOf<UObject>> ClassArray) -> int (index or -1)
            let test_cls = match a(args, 0) {
                Value::Class(Some(c)) if !c.is_empty() => Some(c),
                Value::Object(Some(id)) => host.get_class_name(id),
                _ => None,
            };
            let idx = match (test_cls, args.get(1)) {
                (Some(child), Some(Value::Array(parents))) => parents
                    .iter()
                    .position(|p| match p {
                        Value::Class(Some(pc)) if !pc.is_empty() => host.class_is_child_of(&child, pc),
                        _ => false,
                    })
                    .map_or(-1, |i| i as i32),
                _ => -1,
            };
            Some(Value::Int(idx))
        }
        "doesimplementinterface" => {
            // UKismetSystemLibrary::DoesImplementInterface @ 0x1425b58c0
            let obj = a(args, 0).as_object();
            let iface = match a(args, 1) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let ok = !iface.is_empty() && obj.is_some_and(|id| host.is_valid_object(id) && host.implements_interface(id, &iface));
            Some(Value::Bool(ok))
        }
        "stringreferencetoclass" | "bploadclass" => {
            // UVictoryCore::StringReferenceToClass @ 0x1412a0ef0 / BPLoadClass @ 0x14129fc90
            let raw = a(args, 0).as_str_value();
            let cls = host.normalize_class_reference(&raw);
            Some(Value::Class(cls))
        }
        "classtostringreference" => {
            // UVictoryCore::ClassToStringReference @ 0x1412a0?? (inverse of StringReferenceToClass): class value -> object-path string
            let path = match a(args, 0) {
                Value::Class(Some(c)) if !c.is_empty() => format!("/Script/ShooterGame.{c}"),
                Value::Object(Some(id)) => host.get_object_path_name(id),
                other => other.as_str_value(),
            };
            Some(Value::Str(path))
        }
        "classreftoobjectref" => {
            // UVictoryCore::execClassRefToObjectRef @ 0x14169... (returns class UObject ref)
            let obj = match a(args, 0) {
                Value::Object(id) => id,
                Value::Class(Some(c)) if !c.is_empty() => host.resolve_object(&c),
                _ => None,
            };
            Some(Value::Object(obj))
        }
        "getobjectpathname" => {
            // UVictoryCore::GetObjectPathName @ 0x1412a0710
            let path = match a(args, 0) {
                Value::Object(Some(id)) => host.get_object_path_name(id),
                Value::Class(Some(c)) => format!("/Script/ShooterGame.{c}"),
                _ => String::new(),
            };
            Some(Value::Str(path))
        }
        "getclasspathname" => {
            // UVictoryCore::GetClassPathName @ 0x1412a04a0
            let path = match a(args, 0) {
                Value::Class(Some(c)) => format!("/Script/ShooterGame.{c}"),
                Value::Object(Some(id)) => host
                    .get_class_name(id)
                    .map_or_else(String::new, |c| format!("/Script/ShooterGame.{c}")),
                _ => String::new(),
            };
            Some(Value::Str(path))
        }
        "getclassstring" => {
            // UVictoryCore::GetClassString @ 0x1412a0980: returns class short name (empty if null)
            let s = match a(args, 0) {
                Value::Class(Some(c)) => c,
                Value::Object(Some(id)) => host.get_class_name(id).unwrap_or_default(),
                _ => String::new(),
            };
            Some(Value::Str(s))
        }
        "vnewobjectfromblueprint" => {
            // UVictoryCore::VNewObjectFromBlueprint @ 0x1412a16c0: (WorldContext, UClass* Class) -> UObject*
            let outer = a(args, 0).as_object();
            let cls = match a(args, 1) {
                Value::Class(Some(c)) if !c.is_empty() => Some(c),
                Value::Str(s) if !s.is_empty() => Some(s),
                _ => None,
            };
            let id = cls.map(|c| host.spawn_actor_at(&c, Vec3::ZERO, outer));
            Some(Value::Object(id))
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
                Value::Class(Some(c)) if !c.is_empty() => Some(c),
                Value::Str(s) if !s.is_empty() => Some(s),
                _ => None,
            };
            let outer = a(args, 1).as_object();
            let id = cls.map(|c| host.spawn_actor_at(&c, Vec3::ZERO, outer));
            Some(Value::Object(id))
        }
        "getcustomactorlist" => {
            // UVictoryCore::GetCustomActorList @ 0x14128be80: (UWorld* World, FName Tag) -> ACustomActorList*
            if !has_valid_world_arg(args) {
                return Ok(Some(Some(Value::Object(None))));
            }
            let tag = a(args, 1).as_str_value();
            let found = if tag.is_empty() || tag.eq_ignore_ascii_case("None") {
                None
            } else {
                host.find_actors_by_class("CustomActorList")
                    .into_iter()
                    .find(|&id| host.get_custom_tag(id).is_some_and(|t| t.eq_ignore_ascii_case(&tag)))
                    .or_else(|| host.find_actors_with_tag(&tag).into_iter().next())
            };
            Some(Value::Object(found))
        }
        "getspecialactorlist" => {
            // UVictoryCore::GetSpecialActorList @ 0x14128bdf0: (UWorld* World, EActorListsBP ListType, TArray<AActor*>& OutActors)
            let list_type = a(args, 1).as_u8();
            let found: Vec<Value> = if !has_valid_world_arg(args) {
                Vec::new()
            } else {
                let cls = match list_type {
                    0 => "PrimalDinoCharacter",
                    1 => "ShooterCharacter",
                    2 => "PrimalStructure",
                    8 => "PlayerController",
                    _ => "Actor",
                };
                host.find_actors_by_class(cls)
                    .into_iter()
                    .map(|id| Value::Object(Some(id)))
                    .collect()
            };
            if args.len() > 2 {
                args[2] = Value::Array(found.clone());
            }
            None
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
        "getshootercharacterfrompawn" => {
            // UVictoryCore::GetShooterCharacterFromPawn @ 0x14128cb80
            let pawn = a(args, 0).as_object();
            let ch = pawn.and_then(|id| {
                if host.is_a(id, "ShooterCharacter") {
                    Some(id)
                } else {
                    host.get_property(id, "Rider").ok().and_then(|v| v.as_object())
                }
            });
            Some(Value::Object(ch))
        }
        "stringtointascii" => {
            // UVictoryCore::StringToIntAscii @ 0x1412a15b0: (FString Str, int Index) -> int
            let s = a(args, 0).as_str_value();
            let idx = args.get(1).map_or(0, Value::as_i32);
            let code = if idx >= 0 {
                s.encode_utf16().nth(idx as usize).map_or(0, i32::from)
            } else {
                0
            };
            Some(Value::Int(code))
        }
        "inttostringascii" => {
            // UVictoryCore::IntToStringAscii @ 0x1412a13d0: (int Code) -> FString
            let code = (a(args, 0).as_i32() & 0xFFFF) as u16;
            let s = if code == 0 {
                String::new()
            } else {
                char::from_u32(u32::from(code)).map_or_else(String::new, |c| c.to_string())
            };
            Some(Value::Str(s))
        }
        "getnewlinecharacter" => Some(Value::Str("\n".to_string())),
        "formatastime" | "bpformatastimelong" => {
            // UVictoryCore::FormatAsTime @ 0x141284610 / BPFormatAsTimeLong @ 0x1412853b0
            let total = a(args, 0).as_i32().max(0) as u64;
            let d = total / 86_400;
            let h = (total % 86_400) / 3600;
            let m = (total % 3600) / 60;
            let s = total % 60;
            let out = if lower_name == "bpformatastimelong" && d > 0 {
                format!("{d}d:{h:02}h:{m:02}m:{s:02}s")
            } else if h > 0 || d > 0 {
                format!("{:02}:{m:02}:{s:02}", d * 24 + h)
            } else {
                format!("{m:02}:{s:02}")
            };
            Some(Value::Str(out))
        }
        "bpgetweightedrandomindex" => {
            // UVictoryCore::BPGetWeightedRandomIndex @ 0x141271980: (TArray<float> Weights, float ForceRandomVal) -> int
            let weights: Vec<f32> = match args.first() {
                Some(Value::Array(items)) => items.iter().map(Value::as_f32).collect(),
                _ => Vec::new(),
            };
            let force_val = args.get(1).map_or(0.0, Value::as_f32);
            let mut idx = -1234i32;
            if !weights.is_empty() {
                let sum: f32 = weights.iter().copied().sum();
                let r = if force_val <= 0.0 { host.rng.next_f32() } else { force_val };
                let target_w = r * sum;
                let mut acc = 0.0f32;
                for (i, w) in weights.iter().enumerate() {
                    acc += *w;
                    if target_w <= acc {
                        idx = i as i32;
                        break;
                    }
                }
            }
            Some(Value::Int(idx))
        }
        "getweightedrandomindexfromarray" => {
            // UVictoryCore::GetWeightedRandomIndexFromArray @ 0x14128b720: returns -1 on empty, len-1 fallback
            let weights: Vec<f32> = match args.first() {
                Some(Value::Array(items)) => items.iter().map(Value::as_f32).collect(),
                _ => Vec::new(),
            };
            let force_val = args.get(1).map_or(0.0, Value::as_f32);
            let mut idx = -1i32;
            if !weights.is_empty() {
                let sum: f32 = weights.iter().copied().sum();
                let r = if force_val <= 0.0 { host.rng.next_f32() } else { force_val };
                let target_w = r * sum;
                let mut acc = 0.0f32;
                for (i, w) in weights.iter().enumerate() {
                    acc += *w;
                    if target_w <= acc {
                        idx = i as i32;
                        break;
                    }
                }
                if idx < 0 {
                    idx = (weights.len() - 1) as i32;
                }
            }
            Some(Value::Int(idx))
        }
        "vectordistance" => {
            let (u, v) = (a(args, 0).as_vector(), a(args, 1).as_vector());
            Some(Value::Float(Vec3::new(u.x - v.x, u.y - v.y, u.z - v.z).len()))
        }
        "isdistancelessthan" => {
            // UVictoryCore::IsDistanceLessThan @ 0x141280df0
            let u = a(args, 0).as_vector();
            let v = a(args, 1).as_vector();
            let dist = a(args, 2).as_f32();
            let dx = v.x - u.x;
            let dy = v.y - u.y;
            let dz = v.z - u.z;
            Some(Value::Bool(dx * dx + dy * dy + dz * dz < dist * dist))
        }
        "getanglebetweenvectorspure" | "getanglebetweenvectors" => {
            // UVictoryCore::GetAngleBetweenVectorsPure @ 0x1412beb20 / GetAngleBetweenVectors @ 0x1412be910
            let u = a(args, 0).as_vector().normalized(1e-6);
            let v = a(args, 1).as_vector().normalized(1e-6);
            let mut deg = u.dot(v).clamp(-1.0, 1.0).acos().to_degrees();
            if args.len() > 2 {
                let up = a(args, 2).as_vector().normalized(1e-6);
                let cross = Vec3::new(
                    u.y * v.z - u.z * v.y,
                    u.z * v.x - u.x * v.z,
                    u.x * v.y - u.y * v.x,
                );
                if cross.dot(up) < 0.0 {
                    deg = -deg;
                }
            }
            Some(Value::Float(deg))
        }
        "sortactorsbydistance" => {
            // UVictoryCore::SortActorsByDistance @ 0x14129eb80:
            // (FVector ReferencePoint, TArray<AActor*>& Actors) -> TArray<AActor*>
            let origin = a(args, 0).as_vector();
            let mut sorted: Vec<Value> = match args.get(1) {
                Some(Value::Array(list)) => list
                    .iter()
                    .filter(|item| item.as_object().is_some_and(|id| host.is_valid_object(id)))
                    .cloned()
                    .collect(),
                _ => Vec::new(),
            };
            sorted.sort_by(|x, y| {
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
            if args.len() > 1 {
                args[1] = Value::Array(sorted.clone());
            }
            Some(Value::Array(sorted))
        }
        "changesaturation" => {
            // UVictoryCore::ChangeSaturation @ 0x14129f220 + adjustSaturation @ 0x14129f0f0
            let (r, g, b, alpha) = crate::math_ext::as_linear_color(&a(args, 0));
            let sat = a(args, 1).as_f32();
            let lum = (r * r * 0.299 + g * g * 0.587 + b * b * 0.114).max(0.0).sqrt();
            Some(crate::math_ext::make_linear_color(
                lum + (r - lum) * sat,
                lum + (g - lum) * sat,
                lum + (b - lum) * sat,
                alpha,
            ))
        }
        "multicastdrawdebugline" | "multicastdrawdebugsphere" => {
            host.debug_draws += 1;
            None
        }
        "callgloballevelevent" | "steamoverlayopenurl" => None,
        "bpprojectworldtoscreenposition" => Some(crate::math_ext::make_vector2d(0.0, 0.0)),
        "getcurrentcameraexposure" => Some(Value::Float(1.0)),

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
            // UVictoryCore::MapRangeToCurveClamped @ 0x14127f520:
            // (Value, InRangeA, InRangeB, OutRangeA, OutRangeB, ESimpleCurve::Type)
            let (val, in_a, in_b, out_a, out_b) = (
                a(args, 0).as_f32(),
                a(args, 1).as_f32(),
                a(args, 2).as_f32(),
                a(args, 3).as_f32(),
                a(args, 4).as_f32(),
            );
            let (lo, hi) = if in_b < in_a { (in_b, in_a) } else { (in_a, in_b) };
            let clamped = val.clamp(lo, hi);
            let pct = if in_a == in_b { 0.0 } else { ((clamped - lo) / (hi - lo)).clamp(0.0, 1.0) };
            let curve_ty = a(args, 5).as_u8();
            Some(Value::Float(simple_curve_interp_clamped(out_a, out_b, pct, curve_ty)))
        }
        "simplecurveeval" => {
            // UVictoryCore::SimpleCurveEval @ 0x14127cf70
            Some(Value::Float(simple_curve_eval(a(args, 0).as_f32(), a(args, 1).as_u8())))
        }
        "simplecurveinterpclamped" => {
            // UVictoryCore::SimpleCurveInterpClamped @ 0x14127dfc0
            Some(Value::Float(simple_curve_interp_clamped(
                a(args, 0).as_f32(),
                a(args, 1).as_f32(),
                a(args, 2).as_f32(),
                a(args, 3).as_u8(),
            )))
        }
        "playcompanionreactiononsoleplayer" | "playcompanionreactiontoplayers" | "executeconsolecommand" => None,
        _ => return Ok(None),
    };
    Ok(Some(v))
}

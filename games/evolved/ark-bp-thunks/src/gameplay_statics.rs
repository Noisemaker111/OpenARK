//! `UGameplayStatics` native C++ thunks backed by `ark-world`, `ark-gameplay`, and `ark-physics`.

use crate::host::ArkNativeHost;
use ark_bpvm::{ObjectId, Transform, Value, Vec3, VmError, VmHost};
use std::collections::BTreeMap;

pub fn has(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "breakhitresult"
            | "makehitresult"
            | "getworlddeltaseconds"
            | "getrealtimeseconds"
            | "gettimeseconds"
            | "getglobaltimedilation"
            | "setglobaltimedilation"
            | "isgamepaused"
            | "setgamepaused"
            | "getgamemode"
            | "getgamestate"
            | "getgameinstance"
            | "getplayercontroller"
            | "getplayercharacter"
            | "getplayerpawn"
            | "getplayercameramanager"
            | "beginspawningactorfromclass"
            | "begindeferredactorspawnfromclass"
            | "finishspawningactor"
            | "spawnactor"
            | "getallactorsofclass"
            | "getallactorswithtag"
            | "getallactorswithinterface"
            | "applydamage"
            | "applypointdamage"
            | "applyradialdamage"
            | "applyradialdamagewithfalloff"
            | "spawnemitteratlocation"
            | "spawnemitterattached"
            | "playsoundatlocation"
            | "playsoundattached"
            | "spawnsoundatlocation"
            | "spawnsoundattached"
            | "playsound2d"
            | "spawndecalatlocation"
            | "spawndecalattached"
            | "getcurrentlevelname"
            | "getsurfacetype"
            | "suggestprojectilevelocity"
            | "projectworldtoscreen"
            | "deprojectscreentoworld"
            | "getaccuraterealtime"
            | "getplatformname"
            | "doesgameexist"
            | "loadgamefromslot"
            | "savegametoslot"
            | "createsavegameobject"
            | "doessavegameexist"
    )
}

fn a(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::None)
}

/// Builds a UE 4.5 `FHitResult` struct `Value` from an `ark_physics::HitResult`.
pub fn make_hit_result_value(hit: &ark_physics::HitResult, hit_actor: Option<ObjectId>) -> Value {
    let mut fields = BTreeMap::new();
    fields.insert("bBlockingHit".into(), Value::Bool(hit.blocking_hit));
    fields.insert("bStartPenetrating".into(), Value::Bool(hit.start_penetrating));
    fields.insert("Time".into(), Value::Float(hit.time));
    fields.insert("Distance".into(), Value::Float(hit.distance));
    fields.insert("Location".into(), Value::Vector(Vec3::new(hit.location.x, hit.location.y, hit.location.z)));
    fields.insert("ImpactPoint".into(), Value::Vector(Vec3::new(hit.impact_point.x, hit.impact_point.y, hit.impact_point.z)));
    fields.insert("Normal".into(), Value::Vector(Vec3::new(hit.normal.x, hit.normal.y, hit.normal.z)));
    fields.insert("ImpactNormal".into(), Value::Vector(Vec3::new(hit.impact_normal.x, hit.impact_normal.y, hit.impact_normal.z)));
    fields.insert("PhysMaterial".into(), Value::Object(None));
    fields.insert("Actor".into(), Value::Object(hit_actor));
    fields.insert("Component".into(), Value::Object(None));
    fields.insert("BoneName".into(), Value::Name("None".into()));
    fields.insert("Item".into(), Value::Int(hit.face_index as i32));
    Value::Struct { type_name: "HitResult".into(), fields }
}

pub fn empty_hit_result_value() -> Value {
    let mut fields = BTreeMap::new();
    fields.insert("bBlockingHit".into(), Value::Bool(false));
    fields.insert("bStartPenetrating".into(), Value::Bool(false));
    fields.insert("Time".into(), Value::Float(1.0));
    fields.insert("Distance".into(), Value::Float(0.0));
    fields.insert("Location".into(), Value::Vector(Vec3::ZERO));
    fields.insert("ImpactPoint".into(), Value::Vector(Vec3::ZERO));
    fields.insert("Normal".into(), Value::Vector(Vec3::ZERO));
    fields.insert("ImpactNormal".into(), Value::Vector(Vec3::ZERO));
    fields.insert("PhysMaterial".into(), Value::Object(None));
    fields.insert("Actor".into(), Value::Object(None));
    fields.insert("Component".into(), Value::Object(None));
    fields.insert("BoneName".into(), Value::Name("None".into()));
    fields.insert("Item".into(), Value::Int(-1));
    Value::Struct { type_name: "HitResult".into(), fields }
}

pub fn call(
    host: &mut ArkNativeHost,
    _target: Option<ObjectId>,
    lower_name: &str,
    args: &mut [Value],
) -> Result<Option<Option<Value>>, VmError> {
    let v: Option<Value> = match lower_name {
        "breakhitresult" => {
            // UE 4.5 UGameplayStatics::BreakHitResult @ 0x142546800 (11 params):
            // (Hit, Location, Normal, ImpactPoint, ImpactNormal, PhysMat, HitActor, HitComponent, HitBoneName, HitItem, bBlockingHit)
            let hit = a(args, 0);
            if args.len() > 1 {
                args[1] = Value::Vector(hit.get_struct_field("Location").as_vector());
            }
            if args.len() > 2 {
                args[2] = Value::Vector(hit.get_struct_field("Normal").as_vector());
            }
            if args.len() > 3 {
                args[3] = Value::Vector(hit.get_struct_field("ImpactPoint").as_vector());
            }
            if args.len() > 4 {
                args[4] = Value::Vector(hit.get_struct_field("ImpactNormal").as_vector());
            }
            if args.len() > 5 {
                args[5] = Value::Object(hit.get_struct_field("PhysMaterial").as_object());
            }
            if args.len() > 6 {
                args[6] = Value::Object(hit.get_struct_field("Actor").as_object());
            }
            if args.len() > 7 {
                args[7] = Value::Object(hit.get_struct_field("Component").as_object());
            }
            if args.len() > 8 {
                let bn = hit.get_struct_field("BoneName").as_str_value();
                args[8] = Value::Name(if bn.is_empty() { "None".into() } else { bn });
            }
            if args.len() > 9 {
                args[9] = Value::Int(hit.get_struct_field("Item").as_i32());
            }
            if args.len() > 10 {
                args[10] = Value::Bool(hit.get_struct_field("bBlockingHit").as_bool());
            }
            None
        }
        "makehitresult" => {
            let mut fields = BTreeMap::new();
            fields.insert("bBlockingHit".into(), Value::Bool(a(args, 0).as_bool()));
            fields.insert("bStartPenetrating".into(), Value::Bool(a(args, 1).as_bool()));
            fields.insert("Time".into(), Value::Float(a(args, 2).as_f32()));
            fields.insert("Location".into(), Value::Vector(a(args, 3).as_vector()));
            fields.insert("ImpactPoint".into(), Value::Vector(a(args, 4).as_vector()));
            fields.insert("Normal".into(), Value::Vector(a(args, 5).as_vector()));
            fields.insert("ImpactNormal".into(), Value::Vector(a(args, 6).as_vector()));
            fields.insert("PhysMaterial".into(), Value::Object(a(args, 7).as_object()));
            fields.insert("Actor".into(), Value::Object(a(args, 8).as_object()));
            fields.insert("Component".into(), Value::Object(a(args, 9).as_object()));
            fields.insert("BoneName".into(), Value::Name(a(args, 10).as_str_value()));
            fields.insert("Item".into(), Value::Int(a(args, 11).as_i32()));
            Some(Value::Struct { type_name: "HitResult".into(), fields })
        }

        // --- Time & World State ---
        "getworlddeltaseconds" => Some(Value::Float(host.last_delta_seconds)),
        "getrealtimeseconds" | "gettimeseconds" => Some(Value::Float(host.world_time_seconds() as f32)),
        "getaccuraterealtime" => {
            let t = host.world_time_seconds();
            let secs = t.floor() as i32;
            let partial = (t - secs as f64) as f32;
            if args.len() > 1 {
                args[1] = Value::Int(secs);
            }
            if args.len() > 2 {
                args[2] = Value::Float(partial);
            }
            None
        }
        "getglobaltimedilation" => Some(Value::Float(host.time_dilation)),
        "setglobaltimedilation" => {
            let d = if args.len() >= 2 { a(args, 1).as_f32() } else { a(args, 0).as_f32() };
            host.time_dilation = d.clamp(0.0001, 20.0);
            None
        }
        "isgamepaused" => Some(Value::Bool(host.paused)),
        "setgamepaused" => {
            let p = if args.len() >= 2 { a(args, 1).as_bool() } else { a(args, 0).as_bool() };
            host.paused = p;
            host.world.clock_mut().set_paused(p);
            Some(Value::Bool(true))
        }
        "getcurrentlevelname" => Some(Value::Str(host.map_name.clone())),
        "getplatformname" => Some(Value::Str("Linux".into())),
        "doesgameexist" | "doessavegameexist" => Some(Value::Bool(false)),
        "createsavegameobject" => {
            // UGameplayStatics::CreateSaveGameObject(SaveGameClass) -> USaveGame* (fresh instance of the class CDO defaults)
            let class_name = match a(args, 0) {
                Value::Class(Some(c)) if !c.is_empty() => c,
                other => {
                    let s = other.as_str_value();
                    if s.is_empty() { "SaveGame".to_string() } else { s }
                }
            };
            let obj = host.spawn_actor_at(&class_name, Vec3::ZERO, _target);
            Some(Value::Object(Some(obj)))
        }
        "loadgamefromslot" => Some(Value::Object(None)),
        "savegametoslot" => Some(Value::Bool(true)),

        // --- Singletons & Players ---
        "getgamemode" => Some(Value::Object(Some(host.singleton_game_mode))),
        "getgamestate" => Some(Value::Object(Some(host.singleton_game_state))),
        "getgameinstance" => Some(Value::Object(Some(host.singleton_game_instance))),
        "getplayercontroller" => {
            let idx = args.get(1).map_or(0, Value::as_i32).max(0) as usize;
            let pcs = host.find_actors_by_class("PlayerController");
            Some(Value::Object(pcs.get(idx).copied()))
        }
        "getplayercharacter" | "getplayerpawn" => {
            let idx = args.get(1).map_or(0, Value::as_i32).max(0) as usize;
            let pcs = host.find_actors_by_class("PlayerController");
            let pawn = pcs
                .get(idx)
                .and_then(|&pc| host.get_controlled_pawn(pc))
                .or_else(|| host.find_actors_by_class("ShooterCharacter").get(idx).copied());
            Some(Value::Object(pawn))
        }
        "getplayercameramanager" => {
            let idx = args.get(1).map_or(0, Value::as_i32).max(0) as usize;
            let cams = host.find_actors_by_class("PlayerCameraManager");
            Some(Value::Object(cams.get(idx).copied()))
        }

        // --- Deferred & Immediate Spawning ---
        "beginspawningactorfromclass" | "begindeferredactorspawnfromclass" | "spawnactor" => {
            // UGameplayStatics::BeginSpawningActorFromClass @ 0x1425459a0:
            // (WorldContextObject, ActorClass, SpawnTransform, bNoCollisionFail, [Owner]) -> AActor*
            let class_name = match a(args, 1) {
                Value::Class(Some(c)) if !c.is_empty() => Some(c),
                Value::Str(s) if !s.is_empty() => Some(s),
                Value::Name(n) if !n.is_empty() && !n.eq_ignore_ascii_case("None") => Some(n),
                _ => None,
            };
            let Some(class_name) = class_name else {
                return Ok(Some(Some(Value::Object(None))));
            };
            let transform = a(args, 2).as_transform();
            let owner = args.get(4).and_then(Value::as_object);
            let spawned = host.spawn_actor_with_transform(&class_name, transform, owner);
            // Propagate Instigator from WorldContextObject (Pawn or Actor::Instigator) per 0x1425459a0.
            if let Some(ctx_id) = a(args, 0).as_object() {
                let instigator = if host.is_a(ctx_id, "Pawn") {
                    Some(ctx_id)
                } else {
                    host.get_property(ctx_id, "Instigator").ok().and_then(|v| v.as_object())
                };
                if let Some(inst) = instigator {
                    let _ = host.set_property(spawned, "Instigator", Value::Object(Some(inst)));
                }
            }
            host.pending_deferred_spawns.insert(spawned, transform);
            Some(Value::Object(Some(spawned)))
        }
        "finishspawningactor" => {
            // UGameplayStatics::FinishSpawningActor @ 0x142545b10: (Actor, SpawnTransform) -> Actor
            let actor = a(args, 0).as_object();
            let transform = if args.len() >= 2 { a(args, 1).as_transform() } else { Transform::IDENTITY };
            if let Some(id) = actor
                && host.is_valid_object(id)
            {
                host.pending_deferred_spawns.remove(&id);
                host.set_actor_transform(id, transform);
            }
            Some(Value::Object(actor))
        }

        // --- Actor Queries ---
        "getallactorsofclass" => {
            // UGameplayStatics::GetAllActorsOfClass @ 0x1425464d0: (WorldContext, ActorClass, OutActors)
            let class_name = match a(args, 1) {
                Value::Class(Some(c)) => c,
                Value::Str(s) => s,
                Value::Name(n) if !n.eq_ignore_ascii_case("None") => n,
                _ => String::new(),
            };
            let found: Vec<Value> = if class_name.is_empty() {
                Vec::new()
            } else {
                host.find_actors_by_class(&class_name)
                    .into_iter()
                    .map(|id| Value::Object(Some(id)))
                    .collect()
            };
            if args.len() > 2 {
                args[2] = Value::Array(found.clone());
            }
            Some(Value::Array(found))
        }
        "getallactorswithtag" => {
            // (WorldContextObject, Tag, OutActors)
            let tag = a(args, 1).as_str_value();
            let found: Vec<Value> = host
                .find_actors_with_tag(&tag)
                .into_iter()
                .map(|id| Value::Object(Some(id)))
                .collect();
            if args.len() > 2 {
                args[2] = Value::Array(found.clone());
            }
            Some(Value::Array(found))
        }
        "getallactorswithinterface" => {
            // UGameplayStatics::GetAllActorsWithInterface @ 0x142546600
            let iface = match a(args, 1) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let found: Vec<Value> = if iface.is_empty() {
                Vec::new()
            } else {
                let mut ids: Vec<ObjectId> = host
                    .memory
                    .objects
                    .keys()
                    .copied()
                    .filter(|&id| host.is_valid_object(id) && host.implements_interface(id, &iface))
                    .collect();
                ids.sort_by_key(|id| id.0);
                ids.into_iter().map(|id| Value::Object(Some(id))).collect()
            };
            if args.len() > 2 {
                args[2] = Value::Array(found.clone());
            }
            Some(Value::Array(found))
        }

        // --- Combat Damage (backed by ark-gameplay::combat) ---
        "applydamage" => {
            // ApplyDamage(DamagedActor, BaseDamage, EventInstigator, DamageCauser, DamageTypeClass) -> float
            let victim = a(args, 0).as_object();
            let base_dmg = a(args, 1).as_f32();
            let causer = a(args, 3).as_object().or_else(|| a(args, 2).as_object());
            let dealt = victim.map_or(0.0, |v| host.apply_gameplay_damage(v, base_dmg, causer));
            Some(Value::Float(dealt))
        }
        "applypointdamage" => {
            // ApplyPointDamage(DamagedActor, BaseDamage, HitFromDirection, HitInfo, EventInstigator, DamageCauser, DamageTypeClass) -> float
            let victim = a(args, 0).as_object();
            let base_dmg = a(args, 1).as_f32();
            let causer = a(args, 5).as_object().or_else(|| a(args, 4).as_object());
            let dealt = victim.map_or(0.0, |v| host.apply_gameplay_damage(v, base_dmg, causer));
            Some(Value::Float(dealt))
        }
        "applyradialdamage" => {
            // UGameplayStatics::ApplyRadialDamage @ 0x142543cd0:
            // (WorldContext, BaseDamage, Origin, DamageRadius, DamageTypeClass, IgnoreActors, DamageCauser, Instigator, bDoFullDamage, ...) -> bool
            let base_dmg = a(args, 1).as_f32();
            let origin = a(args, 2).as_vector();
            let radius = a(args, 3).as_f32().max(0.0);
            let ignore: Vec<ObjectId> = match args.get(5) {
                Some(Value::Array(list)) => list.iter().filter_map(Value::as_object).collect(),
                _ => Vec::new(),
            };
            let causer = args.get(6).and_then(Value::as_object);
            let full_damage = args.get(8).is_some_and(Value::as_bool);
            let victims = host.query_actors_in_radius(origin, radius);
            let mut hit_any = false;
            for v in victims {
                if ignore.contains(&v) {
                    continue;
                }
                let loc = host.get_actor_location(v);
                let dist = Vec3::new(loc.x - origin.x, loc.y - origin.y, loc.z - origin.z).len();
                let dmg = if full_damage || radius <= 1e-4 {
                    base_dmg
                } else {
                    base_dmg * (1.0 - (dist / radius).clamp(0.0, 1.0))
                };
                if dmg > 0.0 && host.apply_gameplay_damage(v, dmg, causer) > 0.0 {
                    hit_any = true;
                }
            }
            Some(Value::Bool(hit_any))
        }
        "applyradialdamagewithfalloff" => {
            // UGameplayStatics::ApplyRadialDamageWithFalloff @ 0x142543e70:
            // (WorldContext, BaseDamage, MinimumDamage, Origin, InnerRadius, OuterRadius, Falloff, DamageTypeClass, IgnoreActors, Causer, Instigator, ...) -> bool
            let base_dmg = a(args, 1).as_f32();
            let min_dmg = a(args, 2).as_f32().max(0.0);
            let origin = a(args, 3).as_vector();
            let inner_r = a(args, 4).as_f32().max(0.0);
            let outer_r = a(args, 5).as_f32().max(inner_r);
            let falloff = a(args, 6).as_f32();
            let ignore: Vec<ObjectId> = match args.get(8) {
                Some(Value::Array(list)) => list.iter().filter_map(Value::as_object).collect(),
                _ => Vec::new(),
            };
            let causer = args.get(9).and_then(Value::as_object);
            let victims = host.query_actors_in_radius(origin, outer_r);
            let mut hit_any = false;
            for v in victims {
                if ignore.contains(&v) {
                    continue;
                }
                let loc = host.get_actor_location(v);
                let dist = Vec3::new(loc.x - origin.x, loc.y - origin.y, loc.z - origin.z).len();
                let dmg = if dist <= inner_r || falloff <= 0.0 || (outer_r - inner_r) <= 1e-4 {
                    base_dmg
                } else {
                    let pct = (1.0 - ((dist - inner_r) / (outer_r - inner_r)).clamp(0.0, 1.0)).powf(falloff);
                    min_dmg + (base_dmg - min_dmg) * pct
                };
                if dmg > 0.0 && host.apply_gameplay_damage(v, dmg, causer) > 0.0 {
                    hit_any = true;
                }
            }
            Some(Value::Bool(hit_any))
        }

        // --- Headless server cosmetic/audio spawns (return lightweight component handles) ---
        "spawnemitteratlocation" | "spawnemitterattached" => {
            let loc = if lower_name == "spawnemitteratlocation" { a(args, 2).as_vector() } else { Vec3::ZERO };
            let comp = host.spawn_actor_at("ParticleSystemComponent", loc, None);
            Some(Value::Object(Some(comp)))
        }
        "playsoundatlocation" | "playsoundattached" | "playsound2d" => None,
        "spawnsoundatlocation" | "spawnsoundattached" => {
            let comp = host.spawn_actor_at("AudioComponent", Vec3::ZERO, None);
            Some(Value::Object(Some(comp)))
        }
        "spawndecalatlocation" | "spawndecalattached" => {
            let comp = host.spawn_actor_at("DecalComponent", Vec3::ZERO, None);
            Some(Value::Object(Some(comp)))
        }

        // --- Surface / Projection / Ballistics ---
        "getsurfacetype" => Some(Value::Byte(0)),
        "suggestprojectilevelocity" => {
            // (WorldContextObject, TossVelocity out, StartLocation, EndLocation, TossSpeed, ...) -> bool
            let start = a(args, 2).as_vector();
            let end = a(args, 3).as_vector();
            let speed = a(args, 4).as_f32().max(1.0);
            let dir = Vec3::new(end.x - start.x, end.y - start.y, end.z - start.z).normalized(1e-6);
            if args.len() > 1 {
                args[1] = Value::Vector(Vec3::new(dir.x * speed, dir.y * speed, dir.z * speed));
            }
            Some(Value::Bool(dir.len_sq() > 0.0))
        }
        "projectworldtoscreen" => {
            if args.len() > 2 {
                args[2] = crate::math_ext::make_vector2d(0.0, 0.0);
            }
            Some(Value::Bool(false))
        }
        "deprojectscreentoworld" => {
            if args.len() > 2 {
                args[2] = Value::Vector(Vec3::ZERO);
            }
            if args.len() > 3 {
                args[3] = Value::Vector(Vec3::new(1.0, 0.0, 0.0));
            }
            Some(Value::Bool(false))
        }
        _ => return Ok(None),
    };
    Ok(Some(v))
}

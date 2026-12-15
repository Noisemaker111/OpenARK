//! ARK ShooterGame & AI native C++ thunks (`PrimalCharacter`, `PrimalDinoCharacter`,
//! `ShooterCharacter`, `ShooterPlayerController`, `PrimalCharacterStatusComponent`, `PrimalBuff`,
//! `PrimalStructure`, `PrimalGameData`, `PrimalGlobals`, `ShooterWeapon`, `ShooterGameMode`,
//! `StructuresPlus`, `MissionType`, `BiomeZoneVolume`, `PrimalDinoAIController`,
//! `AIBlueprintHelperLibrary`, `BTFunctionLibrary`, `BTTask_BlueprintBase`, `BTDecorator_BlueprintBase`)
//! backed by `ark-gameplay`, `ark-movement`, `ark-ai`, and `ark-mods-runtime`.

use crate::host::ArkNativeHost;
use crate::math_ext::rotator_axes;
use ark_ai::bt::BlackboardValue;
use ark_bpvm::{ObjectId, Value, Vec3, VmError, VmHost};
use ark_gameplay::buffs::{BuffDef, BuffTargetKind};
use ark_gameplay::status::Stat;

pub fn has(lower_name: &str) -> bool {
    matches!(
        lower_name,
        // PrimalCharacter & PrimalDinoCharacter
        "bpistamed"
            | "istamed"
            | "bpisconscious"
            | "isconscious"
            | "isalive"
            | "isdead"
            | "iswildslow"
            | "isrunning"
            | "forceclearrider"
            | "getpassengers"
            | "playweaponanimation"
            | "getinstigatorplayercontroller"
            | "basegetallshootercharacters"
            | "getstructurecolor"
            | "getstringoption"
            | "spawndino"
            | "setvalueasbool"
            | "setvalueasint"
            | "setvalueasfloat"
            | "setvalueasobject"
            | "setvalueasvector"
            | "getvalueasbool"
            | "getvalueasint"
            | "getvalueasfloat"
            | "getvalueasobject"
            | "getvalueasvector"
            | "isshootercharacter"
            | "isowningclient"
            | "isalliedwithotherteam"
            | "getdinovelocity"
            | "getdefaultmovementspeed"
            | "bpnetsetcharactermovementvelocity"
            | "bpnetaddcharactermovementimpulse"
            | "ismontageplaying"
            | "getcharacterviewlocationanddirection"
            | "modifycurrentstatusvalue"
            | "getownercontroller"
            | "getplayercharacter"
            | "getshooterhud"
            | "getpawnowner"
            | "gettargetingteam"
            | "settargetingteam"
            | "getcharacterstatuscomponent"
            // PrimalCharacterStatusComponent
            | "bpgetcurrentstatusvalue"
            | "bpgetmaxstatusvalue"
            | "bpsetcurrentstatusvalue"
            | "bpmodifystatusvalue"
            | "getleveluppoints"
            | "getcharacterlevel"
            | "getexperiencepoints"
            | "addexperience"
            // PrimalBuff
            | "staticaddbuff"
            | "getbuff"
            | "getbuffs"
            | "getbuffwithcustomtag"
            | "hasbuff"
            | "bpdeactivate"
            | "deactivatebuffs"
            | "bpclienthandlenetexeccommand"
            | "bpserverhandlenetexeccommand"
            // ShooterPlayerController & StructuresPlus / UI notifications
            | "clientservernotification"
            | "clientservernotificationsingle"
            | "setmultiusewheelcategory"
            | "sp_messageclient"
            // ShooterGameMode INI options (backed by ark-mods-runtime::ModRuntime)
            | "getfloatoptionini"
            | "getbooloptionini"
            | "getintoptionini"
            | "getstringoptionini"
            // PrimalGameData / PrimalGlobals / MissionType / BiomeZoneVolume
            | "bpgetgamedata"
            | "getdaycyclemanager"
            | "ispointunderwater"
            | "getallplayersonmission"
            | "getallmissionserversidepointswithkey"
            // AIModule & PrimalDinoAIController (backed by ark-ai)
            | "finishexecute"
            | "finishconditioncheck"
            | "getblackboard"
            | "getblackboardvalueasactor"
            | "getblackboardvalueasobject"
            | "getblackboardvalueasvector"
            | "getblackboardvalueasbool"
            | "getblackboardvalueasint"
            | "getblackboardvalueasfloat"
            | "getblackboardvalueasstring"
            | "getblackboardvalueasname"
            | "setblackboardvalueasobject"
            | "setblackboardvalueasvector"
            | "setblackboardvalueasbool"
            | "setblackboardvalueasint"
            | "setblackboardvalueasfloat"
            | "setblackboardvalueasstring"
            | "setblackboardvalueasname"
            | "clearblackboardvalue"
            | "settarget"
            | "gettarget"
            | "getcontrolleddino"
            | "getcontrollerpawn"
    )
}

fn a(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::None)
}

fn stat_from_u8(idx: u8) -> Stat {
    Stat::from_index(usize::from(idx)).unwrap_or(Stat::Health)
}

fn bb_key_name(val: &Value) -> String {
    match val {
        Value::Struct { .. } => {
            let k = val.get_struct_field("SelectedKeyName");
            if matches!(k, Value::None) {
                val.as_str_value()
            } else {
                k.as_str_value()
            }
        }
        other => other.as_str_value(),
    }
}

fn lookup_ini_str<'a>(host: &'a ArkNativeHost, section: &str, option: &str) -> Option<&'a str> {
    host.mods
        .config
        .user_settings
        .raw
        .section(section)
        .and_then(|s| s.get_last(option))
        .or_else(|| {
            host.mods
                .config
                .game
                .raw
                .section(section)
                .and_then(|s| s.get_last(option))
        })
        .or_else(|| {
            host.mods
                .config
                .user_settings
                .raw
                .section("ServerSettings")
                .and_then(|s| s.get_last(option))
        })
}

pub fn call(
    host: &mut ArkNativeHost,
    target: Option<ObjectId>,
    lower_name: &str,
    args: &mut [Value],
) -> Result<Option<Option<Value>>, VmError> {
    let v: Option<Value> = match lower_name {
        // --- PrimalCharacter & PrimalDinoCharacter ---
        "bpistamed" | "istamed" => {
            let tamed = target.is_some_and(|id| {
                if let Some(st) = host.statuses.get(&id) {
                    st.is_tamed
                } else {
                    host.get_property(id, "TargetingTeam")
                        .ok()
                        .is_some_and(|v| v.as_i32() >= 50_000)
                }
            });
            Some(Value::Bool(tamed))
        }
        "bpisconscious" | "isconscious" => {
            let conscious = target.is_some_and(|id| {
                host.statuses
                    .get(&id)
                    .is_none_or(|st| !st.flags.unconscious)
            });
            Some(Value::Bool(conscious))
        }
        "isalive" => {
            let alive = target.is_some_and(|id| {
                host.memory.objects.contains_key(&id)
                    && host
                        .statuses
                        .get(&id)
                        .is_none_or(|st| st.current_values[Stat::Health.index()] > 0.0)
            });
            Some(Value::Bool(alive))
        }
        "isdead" => {
            let dead = target.is_none_or(|id| {
                !host.memory.objects.contains_key(&id)
                    || host
                        .statuses
                        .get(&id)
                        .is_some_and(|st| st.current_values[Stat::Health.index()] <= 0.0)
            });
            Some(Value::Bool(dead))
        }
        "iswildslow" => Some(Value::Bool(false)),
        "isrunning" => {
            let running = target.is_some_and(|id| host.get_actor_velocity(id).len_sq() > 100.0);
            Some(Value::Bool(running))
        }
        "forceclearrider" => None,
        "getpassengers" => Some(Value::Array(Vec::new())),
        "playweaponanimation" => Some(Value::Float(0.0)),
        "getinstigatorplayercontroller" => {
            let ctrl = target
                .and_then(|id| host.get_owner(id))
                .and_then(|o| host.get_controller_of(o).or(Some(o)));
            Some(Value::Object(ctrl))
        }
        "basegetallshootercharacters" => {
            let chars: Vec<Value> = host
                .find_actors_by_class("ShooterCharacter")
                .into_iter()
                .map(|id| Value::Object(Some(id)))
                .collect();
            Some(Value::Array(chars))
        }
        "getstructurecolor" => Some(crate::math_ext::make_linear_color(1.0, 1.0, 1.0, 1.0)),
        "getstringoption" => {
            let opt = a(args, 0).as_str_value();
            let val = lookup_ini_str(host, "ServerSettings", &opt)
                .map(str::to_string)
                .unwrap_or_default();
            Some(Value::Str(val))
        }
        "spawndino" => {
            let cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let loc = args.get(1).map_or(Vec3::ZERO, Value::as_vector);
            let dino = host.spawn_actor_at(if cls.is_empty() { "PrimalDinoCharacter" } else { &cls }, loc, None);
            Some(Value::Object(Some(dino)))
        }
        "setvalueasbool" => {
            let owner = target.unwrap_or(host.singleton_world);
            host.blackboards.entry(owner).or_default().set_bool(a(args, 0).as_str_value(), a(args, 1).as_bool());
            None
        }
        "setvalueasint" => {
            let owner = target.unwrap_or(host.singleton_world);
            host.blackboards.entry(owner).or_default().set_int(a(args, 0).as_str_value(), a(args, 1).as_i32());
            None
        }
        "setvalueasfloat" => {
            let owner = target.unwrap_or(host.singleton_world);
            host.blackboards.entry(owner).or_default().set_float(a(args, 0).as_str_value(), a(args, 1).as_f32());
            None
        }
        "setvalueasobject" => {
            let owner = target.unwrap_or(host.singleton_world);
            host.blackboards.entry(owner).or_default().set_object(a(args, 0).as_str_value(), a(args, 1).as_object().map_or(0, |o| o.0));
            None
        }
        "setvalueasvector" => {
            let owner = target.unwrap_or(host.singleton_world);
            let v = a(args, 1).as_vector();
            host.blackboards.entry(owner).or_default().set_vector(a(args, 0).as_str_value(), ark_ai::math::Vec3::new(v.x, v.y, v.z));
            None
        }
        "getvalueasbool" => {
            let owner = target.unwrap_or(host.singleton_world);
            Some(Value::Bool(host.blackboards.get(&owner).is_some_and(|bb| bb.get_bool(&a(args, 0).as_str_value()))))
        }
        "getvalueasint" => {
            let owner = target.unwrap_or(host.singleton_world);
            Some(Value::Int(host.blackboards.get(&owner).and_then(|bb| bb.get_int(&a(args, 0).as_str_value())).unwrap_or(0)))
        }
        "getvalueasfloat" => {
            let owner = target.unwrap_or(host.singleton_world);
            Some(Value::Float(host.blackboards.get(&owner).and_then(|bb| bb.get_float(&a(args, 0).as_str_value())).unwrap_or(0.0)))
        }
        "getvalueasobject" => {
            let owner = target.unwrap_or(host.singleton_world);
            Some(Value::Object(host.blackboards.get(&owner).and_then(|bb| bb.get_object(&a(args, 0).as_str_value())).map(ObjectId)))
        }
        "getvalueasvector" => {
            let owner = target.unwrap_or(host.singleton_world);
            let v = host.blackboards.get(&owner).and_then(|bb| bb.get_vector(&a(args, 0).as_str_value())).map_or(Vec3::ZERO, |p| Vec3::new(p.x, p.y, p.z));
            Some(Value::Vector(v))
        }
        "isshootercharacter" => {
            let ok = target.is_some_and(|id| host.is_a(id, "ShooterCharacter"));
            Some(Value::Bool(ok))
        }
        "isowningclient" => Some(Value::Bool(!host.is_dedicated_server)),
        "isalliedwithotherteam" => {
            // IsAlliedWithOtherTeam(OtherTeam) -> bool
            let other_team = a(args, 0).as_i32();
            let my_team = target
                .and_then(|id| host.get_property(id, "TargetingTeam").ok())
                .map_or(0, |v| v.as_i32());
            let allied = host.tribes.is_same_or_allied(my_team, other_team);
            Some(Value::Bool(allied))
        }
        "getdinovelocity" => {
            let vel = target.map_or(Vec3::ZERO, |id| host.get_actor_velocity(id));
            Some(Value::Vector(vel))
        }
        "getdefaultmovementspeed" => {
            let spd = target
                .and_then(|id| host.movement.get(&id))
                .map_or(600.0, |mv| mv.get_max_speed());
            Some(Value::Float(spd))
        }
        "bpnetsetcharactermovementvelocity" => {
            let vel = a(args, 0).as_vector();
            if let Some(id) = target {
                let mv = host.ensure_movement(id);
                mv.velocity = ark_movement::Vec3::new(vel.x, vel.y, vel.z);
            }
            None
        }
        "bpnetaddcharactermovementimpulse" => {
            let imp = a(args, 0).as_vector();
            if let Some(id) = target {
                let mv = host.ensure_movement(id);
                mv.pending_impulse_to_apply = ark_movement::Vec3::new(
                    mv.pending_impulse_to_apply.x + imp.x,
                    mv.pending_impulse_to_apply.y + imp.y,
                    mv.pending_impulse_to_apply.z + imp.z,
                );
                mv.velocity = ark_movement::Vec3::new(
                    mv.velocity.x + imp.x,
                    mv.velocity.y + imp.y,
                    mv.velocity.z + imp.z,
                );
            }
            None
        }
        "ismontageplaying" => Some(Value::Bool(false)),
        "getcharacterviewlocationanddirection" => {
            // GetCharacterViewLocationAndDirection(OutLoc, OutDir, ...)
            let loc = target.map_or(Vec3::ZERO, |id| host.get_actor_location(id));
            let rot = target.map_or(ark_bpvm::Rotator::ZERO, |id| host.get_actor_rotation(id));
            let dir = rotator_axes(rot).0;
            if !args.is_empty() {
                args[0] = Value::Vector(loc);
            }
            if args.len() > 1 {
                args[1] = Value::Vector(dir);
            }
            None
        }
        "modifycurrentstatusvalue" => {
            // ModifyCurrentStatusValue(ValueType, Amount, ...) -> float (new value)
            let stat = stat_from_u8(a(args, 0).as_u8());
            let amount = a(args, 1).as_f32();
            let new_val = if let Some(id) = target {
                let st = host.ensure_status(id);
                let i = stat.index();
                st.current_values[i] = (st.current_values[i] + amount).clamp(0.0, st.max_values[i].max(0.0));
                st.current_values[i]
            } else {
                0.0
            };
            Some(Value::Float(new_val))
        }
        "getownercontroller" => {
            let ctrl = target.and_then(|id| host.get_controller_of(id).or_else(|| host.get_owner(id)));
            Some(Value::Object(ctrl))
        }
        "getplayercharacter" => {
            let pawn = target.and_then(|id| host.get_controlled_pawn(id));
            Some(Value::Object(pawn))
        }
        "getshooterhud" => Some(Value::Object(None)),
        "getpawnowner" => Some(Value::Object(target.and_then(|id| host.get_owner(id)))),
        "gettargetingteam" => {
            let team = target
                .and_then(|id| host.get_property(id, "TargetingTeam").ok())
                .map_or(0, |v| v.as_i32());
            Some(Value::Int(team))
        }
        "settargetingteam" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "TargetingTeam", Value::Int(a(args, 0).as_i32()));
            }
            None
        }
        "getcharacterstatuscomponent" => Some(Value::Object(target)),

        // --- UPrimalCharacterStatusComponent (backed by ark-gameplay::status::CharacterStatus) ---
        "bpgetcurrentstatusvalue" => {
            let stat = stat_from_u8(a(args, 0).as_u8());
            let val = target
                .map(|id| host.ensure_status(id).current_values[stat.index()])
                .unwrap_or(0.0);
            Some(Value::Float(val))
        }
        "bpgetmaxstatusvalue" => {
            let stat = stat_from_u8(a(args, 0).as_u8());
            let val = target
                .map(|id| host.ensure_status(id).max_values[stat.index()])
                .unwrap_or(0.0);
            Some(Value::Float(val))
        }
        "bpsetcurrentstatusvalue" => {
            let stat = stat_from_u8(a(args, 0).as_u8());
            let val = a(args, 1).as_f32();
            if let Some(id) = target {
                let st = host.ensure_status(id);
                st.current_values[stat.index()] = val.clamp(0.0, st.max_values[stat.index()].max(val));
            }
            None
        }
        "bpmodifystatusvalue" => {
            let stat = stat_from_u8(a(args, 0).as_u8());
            let delta = a(args, 1).as_f32();
            let val = if let Some(id) = target {
                let st = host.ensure_status(id);
                let i = stat.index();
                st.current_values[i] = (st.current_values[i] + delta).clamp(0.0, st.max_values[i].max(0.0));
                st.current_values[i]
            } else {
                0.0
            };
            Some(Value::Float(val))
        }
        "getleveluppoints" => {
            // GetLevelUpPoints(StatType, bIsTamed) -> int
            let stat = stat_from_u8(a(args, 0).as_u8());
            let tamed_pts = a(args, 1).as_bool();
            let pts = target.map_or(0, |id| {
                let st = host.ensure_status(id);
                if tamed_pts {
                    i32::from(st.tamed_points[stat.index()])
                } else {
                    i32::from(st.wild_points[stat.index()])
                }
            });
            Some(Value::Int(pts))
        }
        "getcharacterlevel" => {
            let lvl = target.map_or(1, |id| host.ensure_status(id).character_level());
            Some(Value::Int(lvl))
        }
        "getexperiencepoints" => {
            let xp = target.map_or(0.0, |id| host.ensure_status(id).experience_points);
            Some(Value::Float(xp))
        }
        "addexperience" => {
            let xp = a(args, 0).as_f32().max(0.0);
            if let Some(id) = target {
                host.ensure_status(id).experience_points += xp * host.rules.xp_multiplier;
            }
            None
        }

        // --- APrimalBuff (backed by ark-gameplay::buffs::BuffContainer) ---
        "staticaddbuff" => {
            // PrimalBuff::StaticAddBuff(BuffClass, ForCharacter, DamageCauser, Instigator, ...) -> PrimalBuff*
            let buff_cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let for_char = a(args, 1).as_object().or(target);
            let causer = a(args, 2).as_object().map_or(0, |o| o.0);
            let out_buff = for_char.and_then(|char_id| {
                let is_dino = host.is_a(char_id, "PrimalDinoCharacter");
                let target_kind = BuffTargetKind {
                    is_player: !is_dino,
                    is_dino,
                    is_wild_dino: is_dino && !host.statuses.get(&char_id).is_some_and(|s| s.is_tamed),
                    is_boss_dino: false,
                };
                let cls_name = if buff_cls.is_empty() { "PrimalBuff".to_string() } else { buff_cls };
                let def = BuffDef::new(cls_name.clone(), 0.0);
                let added = host.buffs.entry(char_id).or_default().add_buff(def, target_kind, causer);
                if added {
                    let buff_obj = host.spawn_actor_at(&cls_name, host.get_actor_location(char_id), Some(char_id));
                    Some(buff_obj)
                } else {
                    None
                }
            });
            Some(Value::Object(out_buff))
        }
        "getbuff" => {
            // PrimalCharacter::GetBuff(BuffClass) -> PrimalBuff*
            let buff_cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let found = target.and_then(|char_id| {
                host.children_of(char_id)
                    .into_iter()
                    .find(|&c| {
                        host.is_a(c, "PrimalBuff")
                            && (buff_cls.is_empty() || host.is_a(c, &buff_cls))
                    })
            });
            Some(Value::Object(found))
        }
        "getbuffs" => {
            let buff_cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let found: Vec<Value> = target
                .map(|char_id| {
                    host.children_of(char_id)
                        .into_iter()
                        .filter(|&c| {
                            host.is_a(c, "PrimalBuff")
                                && (buff_cls.is_empty() || host.is_a(c, &buff_cls))
                        })
                        .map(|c| Value::Object(Some(c)))
                        .collect()
                })
                .unwrap_or_default();
            Some(Value::Array(found))
        }
        "getbuffwithcustomtag" => {
            let tag = a(args, 0).as_str_value();
            let found = target.and_then(|char_id| {
                host.children_of(char_id)
                    .into_iter()
                    .find(|&c| host.is_a(c, "PrimalBuff") && host.actor_has_tag(c, &tag))
            });
            Some(Value::Object(found))
        }
        "hasbuff" => {
            let buff_cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let has_it = target.is_some_and(|char_id| {
                host.buffs.get(&char_id).is_some_and(|bc| bc.has_buff(&buff_cls))
                    || host
                        .children_of(char_id)
                        .into_iter()
                        .any(|c| host.is_a(c, "PrimalBuff") && host.is_a(c, &buff_cls))
            });
            Some(Value::Bool(has_it))
        }
        "bpdeactivate" => {
            if let Some(buff_id) = target {
                if let (Some(owner), Some(cls)) = (host.get_owner(buff_id), host.get_class_name(buff_id))
                    && let Some(bc) = host.buffs.get_mut(&owner)
                {
                    bc.remove_buff(&cls);
                }
                host.destroy_actor(buff_id);
            }
            None
        }
        "deactivatebuffs" => {
            let buff_cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            if let Some(char_id) = target {
                if let Some(bc) = host.buffs.get_mut(&char_id) {
                    if buff_cls.is_empty() {
                        bc.active.clear();
                    } else {
                        bc.remove_buff(&buff_cls);
                    }
                }
                let to_destroy: Vec<ObjectId> = host
                    .children_of(char_id)
                    .into_iter()
                    .filter(|&c| host.is_a(c, "PrimalBuff") && (buff_cls.is_empty() || host.is_a(c, &buff_cls)))
                    .collect();
                for bid in to_destroy {
                    host.destroy_actor(bid);
                }
            }
            None
        }
        "bpclienthandlenetexeccommand" | "bpserverhandlenetexeccommand" => Some(Value::Bool(true)),

        // --- Notifications / S+ / MultiUse ---
        "clientservernotification" | "clientservernotificationsingle" | "sp_messageclient" => {
            let msg = args
                .iter()
                .find_map(|v| match v {
                    Value::Str(s) if !s.is_empty() => Some(s.clone()),
                    Value::Text(t) if !t.source.is_empty() => Some(t.source.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            host.notifications.push(msg);
            None
        }
        "setmultiusewheelcategory" => None,

        // --- ShooterGameMode INI option lookups (backed by ark-mods-runtime) ---
        "getfloatoptionini" => {
            // GetFloatOptionIni(SectionName, OptionName, [DefaultVal]) -> float
            let sec = a(args, 0).as_str_value();
            let opt = a(args, 1).as_str_value();
            let default_v = args.get(2).map_or(0.0, Value::as_f32);
            let val = lookup_ini_str(host, &sec, &opt)
                .and_then(|s| s.trim().parse::<f32>().ok())
                .unwrap_or(default_v);
            Some(Value::Float(val))
        }
        "getbooloptionini" => {
            let sec = a(args, 0).as_str_value();
            let opt = a(args, 1).as_str_value();
            let default_v = args.get(2).is_some_and(Value::as_bool);
            let val = lookup_ini_str(host, &sec, &opt)
                .map(|s| {
                    let t = s.trim();
                    t.eq_ignore_ascii_case("true") || t == "1"
                })
                .unwrap_or(default_v);
            Some(Value::Bool(val))
        }
        "getintoptionini" => {
            let sec = a(args, 0).as_str_value();
            let opt = a(args, 1).as_str_value();
            let default_v = args.get(2).map_or(0, Value::as_i32);
            let val = lookup_ini_str(host, &sec, &opt)
                .and_then(|s| s.trim().parse::<i32>().ok())
                .unwrap_or(default_v);
            Some(Value::Int(val))
        }
        "getstringoptionini" => {
            let sec = a(args, 0).as_str_value();
            let opt = a(args, 1).as_str_value();
            let default_v = args.get(2).map_or_else(String::new, Value::as_str_value);
            let val = lookup_ini_str(host, &sec, &opt)
                .map(str::to_string)
                .unwrap_or(default_v);
            Some(Value::Str(val))
        }

        // --- Singletons / Biome / Missions ---
        "bpgetgamedata" => Some(Value::Object(Some(host.singleton_game_data))),
        "getdaycyclemanager" => Some(Value::Object(Some(host.singleton_day_cycle))),
        "ispointunderwater" => {
            let pt = a(args, 0).as_vector();
            Some(Value::Bool(pt.z < host.water_level_z))
        }
        "getallplayersonmission" | "getallmissionserversidepointswithkey" => Some(Value::Array(Vec::new())),

        // --- AIModule & PrimalDinoAIController (backed by ark-ai) ---
        "finishexecute" | "finishconditioncheck" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "__BTReturn", Value::Bool(a(args, 0).as_bool()));
            }
            None
        }
        "getblackboard" => {
            let actor = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            host.blackboards.entry(actor).or_default();
            Some(Value::Object(Some(actor)))
        }
        "getblackboardvalueasactor" | "getblackboardvalueasobject" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            let obj = host
                .blackboards
                .get(&owner)
                .and_then(|bb| bb.get_object(&key))
                .map(ObjectId);
            Some(Value::Object(obj))
        }
        "getblackboardvalueasvector" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            let vec = host
                .blackboards
                .get(&owner)
                .and_then(|bb| bb.get_vector(&key))
                .map_or(Vec3::ZERO, |v| Vec3::new(v.x, v.y, v.z));
            Some(Value::Vector(vec))
        }
        "getblackboardvalueasbool" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            let b = host.blackboards.get(&owner).is_some_and(|bb| bb.get_bool(&key));
            Some(Value::Bool(b))
        }
        "getblackboardvalueasint" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            let v = host.blackboards.get(&owner).and_then(|bb| bb.get_int(&key)).unwrap_or(0);
            Some(Value::Int(v))
        }
        "getblackboardvalueasfloat" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            let v = host.blackboards.get(&owner).and_then(|bb| bb.get_float(&key)).unwrap_or(0.0);
            Some(Value::Float(v))
        }
        "getblackboardvalueasstring" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            let s = host
                .blackboards
                .get(&owner)
                .and_then(|bb| bb.get_string(&key))
                .unwrap_or("")
                .to_string();
            Some(Value::Str(s))
        }
        "getblackboardvalueasname" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            let s = host
                .blackboards
                .get(&owner)
                .and_then(|bb| bb.get_string(&key))
                .unwrap_or("None")
                .to_string();
            Some(Value::Name(s))
        }
        "setblackboardvalueasobject" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            let val = a(args, 2).as_object().map_or(0, |id| id.0);
            host.blackboards.entry(owner).or_default().set_object(key, val);
            None
        }
        "setblackboardvalueasvector" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            let vec = a(args, 2).as_vector();
            host.blackboards
                .entry(owner)
                .or_default()
                .set_vector(key, ark_ai::math::Vec3::new(vec.x, vec.y, vec.z));
            None
        }
        "setblackboardvalueasbool" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            host.blackboards.entry(owner).or_default().set_bool(key, a(args, 2).as_bool());
            None
        }
        "setblackboardvalueasint" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            host.blackboards.entry(owner).or_default().set_int(key, a(args, 2).as_i32());
            None
        }
        "setblackboardvalueasfloat" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            host.blackboards.entry(owner).or_default().set_float(key, a(args, 2).as_f32());
            None
        }
        "setblackboardvalueasstring" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            host.blackboards.entry(owner).or_default().set_string(key, a(args, 2).as_str_value());
            None
        }
        "setblackboardvalueasname" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            host.blackboards
                .entry(owner)
                .or_default()
                .set(key, BlackboardValue::Name(a(args, 2).as_str_value()));
            None
        }
        "clearblackboardvalue" => {
            let owner = a(args, 0).as_object().or(target).unwrap_or(host.singleton_world);
            let key = bb_key_name(&a(args, 1));
            if let Some(bb) = host.blackboards.get_mut(&owner) {
                bb.clear(&key);
            }
            None
        }
        "settarget" => {
            let tgt = a(args, 0).as_object();
            if let Some(ai_id) = target {
                host.ai_controllers.entry(ai_id).or_default().target = tgt;
                host.blackboards
                    .entry(ai_id)
                    .or_default()
                    .set_object("Target", tgt.map_or(0, |o| o.0));
            }
            None
        }
        "gettarget" => {
            let tgt = target.and_then(|ai_id| host.ai_controllers.get(&ai_id).and_then(|s| s.target));
            Some(Value::Object(tgt))
        }
        "getcontrolleddino" | "getcontrollerpawn" => {
            let pawn = target.and_then(|ai_id| host.get_controlled_pawn(ai_id));
            Some(Value::Object(pawn))
        }
        _ => return Ok(None),
    };
    Ok(Some(v))
}

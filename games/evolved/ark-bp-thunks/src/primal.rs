//! ARK ShooterGame & AI native C++ thunks (`PrimalCharacter`, `PrimalDinoCharacter`,
//! `ShooterCharacter`, `ShooterPlayerController`, `PrimalCharacterStatusComponent`, `PrimalBuff`,
//! `PrimalStructure`, `PrimalGameData`, `PrimalGlobals`, `ShooterWeapon`, `ShooterGameMode`,
//! `StructuresPlus`, `MissionType`, `BiomeZoneVolume`, `PrimalDinoAIController`,
//! `AIBlueprintHelperLibrary`, `BTFunctionLibrary`, `BTTask_BlueprintBase`, `BTDecorator_BlueprintBase`)
//! backed by `ark-gameplay`, `ark-movement`, `ark-ai`, and `ark-mods-runtime`.

use crate::host::ArkNativeHost;
use crate::math_ext::{rotator_axes, rotator_to_quat};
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
            | "getallbuffs"
            | "hasbuffwithcustomtag"
            | "bpdeactivated"
            | "reducebufftime"
            | "isprimalcharswimming"
            | "isprimalcharflying"
            | "isprimalcharfalling"
            | "isprimalcharwalking"
            | "getprimalcharmovementmode"
            | "getrole"
            | "immobilize"
            | "ismeshgameplayrelevant"
            | "getmybiomezonevolume"
            | "isunderwaterwalkingtoggledon"
            | "forceupdateaimedcharacters"
            | "applycustomfalldamage"
            | "getsnapshotcomponent"
            | "staticgetsnapshotposecount"
            | "getcolorizationdata"
            | "getdinocolor"
            | "forceupdatecolorsets"
            | "assertcolornames"
            | "refreshcolorization"
            | "spawnfromdinodata"
            | "tamedino"
            | "setbabyage"
            | "getpassengerperseat"
            | "clearcarriedcharacter"
            | "clearpassengers"
            | "bpgetcurrentattackindex"
            | "iscurrentlyplayingattackanimation"
            | "gettamedfollowtarget"
            | "getdragweight"
            | "hastarget"
            | "isfleeing"
            | "setstasiscomponentradius"
            | "bpisvalidunstasiscaster"
            | "bpresetclone"
            | "getaffinityincreaseforfooditem"
            | "getaimoffsets"
            | "linkedplayeridstring"
            | "getfacialhairindex"
            | "getheadhairindex"
            | "getpercentageoffacialhairgrowth"
            | "getpercentageofheadhairgrowth"
            | "netsetoverridefacialhaircolor"
            | "netsetoverrideheadhaircolor"
            | "getweapon"
            | "getweaponmesh"
            | "islocallycontrolledbyplayer"
            | "isfirstperson"
            | "isusingshield"
            | "islocallyowned"
            | "bpstartequippednotify"
            | "getweapondamagemultiplier"
            | "setammoinclip"
            | "stopanimex"
            | "stopweaponanimation"
            | "getviewdirection"
            | "isclimbinghanging"
            | "releaseclimbinganchor"
            | "bpattachedrootcomponent"
            | "levelupplayeraddedstat"
            | "setboundsscale"
            | "getviewlocation"
            | "playanimex"
            | "getpassengersandseatindexes"
            | "getdinodata"
            | "getdinodescriptivename"
            | "hidegrenade"
            // PrimalCharacterStatusComponent
            | "bpgetcurrentstatusvalue"
            | "bpgetmaxstatusvalue"
            | "bpgetpercentstatusvalue"
            | "bpsetcurrentstatusvalue"
            | "bpdirectsetcurrentstatusvalue"
            | "bpmodifystatusvalue"
            | "getleveluppoints"
            | "getcharacterlevel"
            | "getexperiencepoints"
            | "addexperience"
            | "serversyncreplicatedvalues"
            | "rescaleallstats"
            | "updateweightstat"
            | "setallstatstomaximum"
            | "setextracharacterlevel"
            | "getrawstatusvaluerecoveryrate"
            | "isatmaxlevel"
            | "updatedcurrentstatusvalue"
            | "bpdirectsetmaxstatusvalue"
            | "getextracharacterlevel"
            | "canlevelup"
            | "rescalemaxstat"
            | "clearallleveluppoints"
            | "setleveluppoints"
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
            | "getbuffpostprocessmaterial"
            | "extendbufftime"
            | "load server settings"
            | "refresh settings on client"
            // PrimalStructure & StructuresPlus
            | "getdoorstate"
            | "bpsetdoorstate"
            | "canpickupstructurefromrecentplacement"
            | "allowstructureaccess"
            | "bpallowpickupgiveitem"
            | "bpgetstructureid"
            | "disablestructurepickup"
            | "linkstructure"
            | "bpinventoryrefresh"
            | "trymultiuse"
            | "sp_getspecialmenucolor"
            | "sp_getcentralpointforflexibleconnection"
            | "sp_getnearbystructuresforflexibleconnection"
            | "bpunstasis"
            | "bptriggerstasisevent"
            | "bpstasis"
            | "bppreventstasis"
            | "bpplaydying"
            // ShooterPlayerController / PlayerState / GameState / UI notifications
            | "clientservernotification"
            | "clientservernotificationsingle"
            | "setmultiusewheelcategory"
            | "sp_messageclient"
            | "getinventoryuiselecteditemremote"
            | "clientplaylocalsound"
            | "allowtribegrouppermission"
            | "getlinkedplayerid"
            | "getuniqueidstring"
            | "bpnetspawnactoratlocation"
            | "netsetfacialhairpercent"
            | "netsetheadhairpercent"
            | "getbiomezonevolume"
            | "getoverlappingdinocharactersofteamandclass"
            | "getactivemission"
            | "isviewinginventoryui"
            | "forceunstasisatlocation"
            | "endcustomwheelradialselector"
            | "bpshowuiscene"
            | "getcamerastyle"
            | "hasengram"
            | "serverunlockengram"
            | "isalliedwith"
            | "dorespec"
            | "getnetworktimedelta"
            | "isengramclasshidden"
            | "allowdinoclasstame"
            // ShooterGameMode INI options & rules (backed by ark-mods-runtime::ModRuntime)
            | "getfloatoptionini"
            | "getbooloptionini"
            | "getintoptionini"
            | "getstringoptionini"
            | "trygetintoptionini"
            | "trygetbooloptionini"
            | "trygetfloatoptionini"
            | "trygetstringoptionini"
            | "initoptionbool"
            | "aretribesallied"
            | "isplayerallowedtocheat"
            | "allowtaming"
            | "allowdamage"
            // PrimalGameData / PrimalGlobals / DayCycleManager / MissionType / BiomeZoneVolume
            | "bpgetgamedata"
            | "getlevelexperienceramp"
            | "getdaycyclemanager"
            | "isdaytime"
            | "ispointunderwater"
            | "getallplayersonmission"
            | "getallmissionserversidepointswithkey"
            | "getcurrentmissionphasename"
            | "getcurrentmissionphaseindex"
            | "getmissionbuff"
            | "getmissiondataforcharacter"
            | "getremainingtime"
            | "updateworldindicators"
            | "updaterequirements"
            | "getallmissiontriggerswithkey"
            | "spawnmissiondino"
            | "addcompanionreaction"
            | "getabilityinfo"
            | "raceplayerdata_gettargetcheckpoint"
            | "raceplayerdata_indexofcontroller"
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
            | "addtoaggro"
            | "iswithinattackrange"
            | "movetoactor"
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

/// Looks up a key in `GameUserSettings.ini` (plus runtime overrides from `InitOptionBool`)
/// matching `AShooterGameMode::Get*OptionIni` (`0x140cdbab0`, `0x140cdb9b0`, `0x140cdbbb0`, `0x140cdc050`),
/// with fallback to exact section in `Game.ini` — never leaking unrelated `[ServerSettings]` keys.
fn lookup_ini_str<'a>(host: &'a ArkNativeHost, section: &str, option: &str) -> Option<&'a str> {
    let key = (section.to_ascii_lowercase(), option.to_ascii_lowercase());
    if let Some(ov) = host.runtime_ini_overrides.get(&key) {
        return Some(ov.as_str());
    }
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
}

/// Parses a UE4 INI boolean matching `FCString::ToBool` (`True`/`Yes`/`On`/`1` or nonzero numeric).
fn parse_ue_bool(raw: &str) -> bool {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("yes") || t.eq_ignore_ascii_case("on") {
        return true;
    }
    if t.eq_ignore_ascii_case("false") || t.eq_ignore_ascii_case("no") || t.eq_ignore_ascii_case("off") || t.is_empty() {
        return false;
    }
    t.parse::<i64>().is_ok_and(|n| n != 0)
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
        "iswildslow" => {
            // APrimalCharacter::IsWildSlow @ 0x1404fa6f0: TargetingTeam < 50000
            let wild = target.is_some_and(|id| {
                if let Some(st) = host.statuses.get(&id) {
                    !st.is_tamed
                } else {
                    host.get_property(id, "TargetingTeam")
                        .ok()
                        .is_none_or(|v| v.as_i32() < 50_000)
                }
            });
            Some(Value::Bool(wild))
        }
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
            // AShooterGameMode::GetStringOption @ 0x140cdc050: (FString Section, FString OptionName) -> FString
            let (sec, opt) = if args.len() >= 2 {
                (a(args, 0).as_str_value(), a(args, 1).as_str_value())
            } else {
                ("ServerSettings".to_string(), a(args, 0).as_str_value())
            };
            let val = lookup_ini_str(host, &sec, &opt)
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
            // APrimalCharacter::IsAlliedWithOtherTeam @ 0x140545030:
            // Same team always returns true, otherwise checks tribe alliances.
            let other_team = a(args, 0).as_i32();
            let my_team = target
                .and_then(|id| host.get_property(id, "TargetingTeam").ok())
                .map_or(0, |v| v.as_i32());
            let allied = my_team == other_team || host.tribes.is_same_or_allied(my_team, other_team);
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
            // APrimalCharacter::GetCharacterViewLocationAndDirection @ 0x1404ec9c0:
            // (OutLoc, OutDir, OutIsFirstPerson, OverrideOffset)
            let loc = target.map_or(Vec3::ZERO, |id| host.get_actor_location(id));
            let rot = target.map_or(ark_bpvm::Rotator::ZERO, |id| host.get_actor_rotation(id));
            let dir = rotator_axes(rot).0;
            if !args.is_empty() {
                args[0] = Value::Vector(loc);
            }
            if args.len() > 1 {
                args[1] = Value::Vector(dir);
            }
            if args.len() > 2 {
                args[2] = Value::Bool(false);
            }
            None
        }
        "modifycurrentstatusvalue" => {
            // UPrimalCharacterStatusComponent::ModifyCurrentStatusValue @ 0x14056be90:
            // (ValueType, Amount, ..., bSetValue [5], ...) -> float
            let stat = stat_from_u8(a(args, 0).as_u8());
            let amount = a(args, 1).as_f32();
            let set_value = args.get(5).is_some_and(Value::as_bool);
            let new_val = if let Some(id) = target {
                let frozen = host.get_property(id, "bFreezeStatusValues").ok().is_some_and(|v| v.as_bool());
                let st = host.ensure_status(id);
                let i = stat.index();
                if !frozen {
                    let max_v = st.max_values[i].max(0.0);
                    st.current_values[i] = if set_value {
                        amount.clamp(0.0, max_v.max(amount))
                    } else {
                        (st.current_values[i] + amount).clamp(0.0, max_v)
                    };
                }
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
        "bpgetpercentstatusvalue" => {
            // UPrimalCharacterStatusComponent::BPGetPercentStatusValue @ 0x140584010
            let stat = stat_from_u8(a(args, 0).as_u8());
            let pct = target.map_or(0.0, |id| {
                let st = host.ensure_status(id);
                let max_v = st.max_values[stat.index()];
                if max_v > 0.0 { st.current_values[stat.index()] / max_v } else { 0.0 }
            });
            Some(Value::Float(pct))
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
        "bpdirectsetcurrentstatusvalue" => {
            // UPrimalCharacterStatusComponent::BPDirectSetCurrentStatusValue @ 0x140583f50 (unclamped)
            let stat = stat_from_u8(a(args, 0).as_u8());
            let val = a(args, 1).as_f32();
            if let Some(id) = target {
                host.ensure_status(id).current_values[stat.index()] = val;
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
            // APrimalBuff::StaticAddBuff @ 0x14043c800:
            // (BuffClass, ForCharacter, FromItem, DamageCauser, bAllowOnClient) -> PrimalBuff*
            let buff_cls = match a(args, 0) {
                Value::Class(Some(c)) if !c.is_empty() => Some(c),
                Value::Str(s) if !s.is_empty() => Some(s),
                _ => None,
            };
            let for_char = a(args, 1).as_object();
            let causer = a(args, 3).as_object().or_else(|| a(args, 2).as_object()).map_or(0, |o| o.0);
            let out_buff = match (buff_cls, for_char) {
                (Some(cls_name), Some(char_id)) if host.is_valid_object(char_id) => {
                    let is_dino = host.is_a(char_id, "PrimalDinoCharacter");
                    let target_kind = BuffTargetKind {
                        is_player: !is_dino,
                        is_dino,
                        is_wild_dino: is_dino && !host.statuses.get(&char_id).is_some_and(|s| s.is_tamed),
                        is_boss_dino: false,
                    };
                    let def = BuffDef::new(cls_name.clone(), 0.0);
                    let added = host.buffs.entry(char_id).or_default().add_buff(def, target_kind, causer);
                    if added {
                        let buff_obj = host.spawn_actor_at(&cls_name, host.get_actor_location(char_id), Some(char_id));
                        host.buff_actors.entry(char_id).or_default().push(buff_obj);
                        Some(buff_obj)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            Some(Value::Object(out_buff))
        }
        "getbuff" => {
            // APrimalCharacter::GetBuff @ 0x14052e540: null class returns nullptr.
            let buff_cls = match a(args, 0) {
                Value::Class(Some(c)) if !c.is_empty() => Some(c),
                Value::Str(s) if !s.is_empty() => Some(s),
                _ => None,
            };
            let found = match (target, buff_cls) {
                (Some(char_id), Some(cls)) => host
                    .active_buff_actors(char_id)
                    .into_iter()
                    .find(|&c| host.is_a(c, &cls)),
                _ => None,
            };
            Some(Value::Object(found))
        }
        "getbuffs" | "getallbuffs" => {
            // APrimalCharacter::GetBuffs @ 0x14052e890 / GetAllBuffs @ 0x14052e780:
            // void GetBuffs(TArray<APrimalBuff*>& OutBuffs)
            let found: Vec<Value> = target
                .map(|char_id| {
                    host.active_buff_actors(char_id)
                        .into_iter()
                        .map(|c| Value::Object(Some(c)))
                        .collect()
                })
                .unwrap_or_default();
            if !args.is_empty() {
                args[0] = Value::Array(found.clone());
            }
            None
        }
        "getbuffwithcustomtag" => {
            // APrimalCharacter::GetBuffWithCustomTag @ 0x14052e620
            let tag = a(args, 0).as_str_value();
            let found = if tag.is_empty() || tag.eq_ignore_ascii_case("None") {
                None
            } else {
                target.and_then(|char_id| {
                    host.active_buff_actors(char_id).into_iter().find(|&c| {
                        host.get_custom_tag(c).is_some_and(|t| t.eq_ignore_ascii_case(&tag))
                            || host.actor_has_tag(c, &tag)
                    })
                })
            };
            Some(Value::Object(found))
        }
        "hasbuffwithcustomtag" => {
            // APrimalCharacter::HasBuffWithCustomTag @ 0x14052e1a0
            let tag = a(args, 0).as_str_value();
            let has_it = !tag.is_empty()
                && !tag.eq_ignore_ascii_case("None")
                && target.is_some_and(|char_id| {
                    host.active_buff_actors(char_id).into_iter().any(|c| {
                        host.get_custom_tag(c).is_some_and(|t| t.eq_ignore_ascii_case(&tag))
                            || host.actor_has_tag(c, &tag)
                    })
                });
            Some(Value::Bool(has_it))
        }
        "hasbuff" => {
            // APrimalCharacter::HasBuff @ 0x14052e010: (TSubclassOf<APrimalBuff> BuffClass, bool bExactClass) -> bool
            let buff_cls = match a(args, 0) {
                Value::Class(Some(c)) if !c.is_empty() => Some(c),
                Value::Str(s) if !s.is_empty() => Some(s),
                _ => None,
            };
            let exact = args.get(1).is_some_and(Value::as_bool);
            let has_it = match (target, buff_cls) {
                (Some(char_id), Some(cls)) => {
                    let in_container = !exact && host.buffs.get(&char_id).is_some_and(|bc| bc.has_buff(&cls));
                    let in_actors = host.active_buff_actors(char_id).into_iter().any(|c| {
                        if exact {
                            host.get_class_name(c).is_some_and(|cn| cn.eq_ignore_ascii_case(&cls))
                        } else {
                            host.is_a(c, &cls)
                        }
                    });
                    in_container || in_actors
                }
                _ => false,
            };
            Some(Value::Bool(has_it))
        }
        "bpdeactivate" => {
            if let Some(buff_id) = target {
                if let Some(owner) = host.get_owner(buff_id) {
                    if let Some(list) = host.buff_actors.get_mut(&owner) {
                        list.retain(|&id| id != buff_id);
                    }
                    if let Some(cls) = host.get_class_name(buff_id)
                        && let Some(bc) = host.buffs.get_mut(&owner)
                    {
                        bc.remove_buff(&cls);
                    }
                }
                host.destroy_actor(buff_id);
            }
            None
        }
        "deactivatebuffs" => {
            // APrimalCharacter::DeactivateBuffs @ 0x14053d740: (BuffClass, IgnoreItem, bExactClass)
            let buff_cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let exact = args.get(2).is_some_and(Value::as_bool);
            if let Some(char_id) = target {
                if let Some(bc) = host.buffs.get_mut(&char_id) {
                    if buff_cls.is_empty() {
                        bc.active.clear();
                    } else {
                        bc.remove_buff(&buff_cls);
                    }
                }
                let to_destroy: Vec<ObjectId> = host
                    .active_buff_actors(char_id)
                    .into_iter()
                    .filter(|&c| {
                        buff_cls.is_empty()
                            || if exact {
                                host.get_class_name(c).is_some_and(|cn| cn.eq_ignore_ascii_case(&buff_cls))
                            } else {
                                host.is_a(c, &buff_cls)
                            }
                    })
                    .collect();
                if let Some(list) = host.buff_actors.get_mut(&char_id) {
                    list.retain(|id| !to_destroy.contains(id));
                }
                for bid in to_destroy {
                    host.destroy_actor(bid);
                }
            }
            None
        }
        "bpdeactivated" | "reducebufftime" => None,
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

        // --- ShooterGameMode INI option lookups & rules (backed by ark-mods-runtime) ---
        "getfloatoptionini" => {
            // AShooterGameMode::GetFloatOptionIni @ 0x140cdbab0: (SectionName, OptionName) -> float (0.0 if absent)
            let sec = a(args, 0).as_str_value();
            let opt = a(args, 1).as_str_value();
            let default_v = args.get(2).map_or(0.0, Value::as_f32);
            let val = lookup_ini_str(host, &sec, &opt)
                .and_then(|s| s.trim().parse::<f32>().ok())
                .unwrap_or(default_v);
            Some(Value::Float(val))
        }
        "getbooloptionini" => {
            // AShooterGameMode::GetBoolOptionIni @ 0x140cdb9b0: (SectionName, OptionName, DefaultVal) -> bool
            let sec = a(args, 0).as_str_value();
            let opt = a(args, 1).as_str_value();
            let default_v = args.get(2).is_some_and(Value::as_bool);
            let val = lookup_ini_str(host, &sec, &opt)
                .map(parse_ue_bool)
                .unwrap_or(default_v);
            Some(Value::Bool(val))
        }
        "getintoptionini" => {
            // AShooterGameMode::GetIntOptionIni @ 0x140cdbbb0: (SectionName, OptionName) -> int (0 if absent)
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
        "trygetintoptionini" => {
            // AShooterGameMode::TryGetIntOptionIni @ 0x140cdbcb0: (Section, Option, OutInt&) -> bool
            let sec = a(args, 0).as_str_value();
            let opt = a(args, 1).as_str_value();
            if let Some(v) = lookup_ini_str(host, &sec, &opt).and_then(|s| s.trim().parse::<i32>().ok()) {
                if args.len() > 2 {
                    args[2] = Value::Int(v);
                }
                Some(Value::Bool(true))
            } else {
                Some(Value::Bool(false))
            }
        }
        "trygetbooloptionini" => {
            // AShooterGameMode::TryGetBoolOptionIni @ 0x140cdbda0: (Section, Option, OutBool&) -> bool
            let sec = a(args, 0).as_str_value();
            let opt = a(args, 1).as_str_value();
            if let Some(s) = lookup_ini_str(host, &sec, &opt) {
                if args.len() > 2 {
                    args[2] = Value::Bool(parse_ue_bool(s));
                }
                Some(Value::Bool(true))
            } else {
                Some(Value::Bool(false))
            }
        }
        "trygetfloatoptionini" => {
            let sec = a(args, 0).as_str_value();
            let opt = a(args, 1).as_str_value();
            if let Some(v) = lookup_ini_str(host, &sec, &opt).and_then(|s| s.trim().parse::<f32>().ok()) {
                if args.len() > 2 {
                    args[2] = Value::Float(v);
                }
                Some(Value::Bool(true))
            } else {
                Some(Value::Bool(false))
            }
        }
        "trygetstringoptionini" => {
            let sec = a(args, 0).as_str_value();
            let opt = a(args, 1).as_str_value();
            if let Some(s) = lookup_ini_str(host, &sec, &opt) {
                let owned = s.to_string();
                if args.len() > 2 {
                    args[2] = Value::Str(owned);
                }
                Some(Value::Bool(true))
            } else {
                Some(Value::Bool(false))
            }
        }
        "initoptionbool" => {
            // AShooterGameMode::InitOptionBool @ 0x140cc3fb0: (Options, SectionName, OptionName, DefaultVal)
            let sec = a(args, 1).as_str_value();
            let opt = a(args, 2).as_str_value();
            let default_v = a(args, 3).as_bool();
            if lookup_ini_str(host, &sec, &opt).is_none() {
                host.runtime_ini_overrides.insert(
                    (sec.to_ascii_lowercase(), opt.to_ascii_lowercase()),
                    if default_v { "True".into() } else { "False".into() },
                );
            }
            None
        }
        "aretribesallied" => {
            // AShooterGameMode::AreTribesAllied: returns false when Tribe1 == Tribe2 (checks distinct allied tribes).
            let t1 = a(args, 0).as_i32();
            let t2 = a(args, 1).as_i32();
            let allied = t1 != t2 && host.tribes.is_same_or_allied(t1, t2);
            Some(Value::Bool(allied))
        }
        "isplayerallowedtocheat" => {
            // AShooterGameMode::IsPlayerAllowedToCheat @ 0x140d2db30
            let pc = a(args, 0).as_object();
            let ok = pc.is_some_and(|id| {
                host.get_property(id, "bIsAdmin").ok().is_some_and(|v| v.as_bool())
            });
            Some(Value::Bool(ok))
        }
        "allowtaming" => {
            // AShooterGameMode::AllowTaming @ 0x140d302e0
            Some(Value::Bool(true))
        }
        "allowdamage" => {
            // AShooterGameMode::execAllowDamage @ 0x1416c5a70
            Some(Value::Bool(true))
        }

        // --- ShooterGameState / ShooterPlayerState / ShooterPlayerController ---
        "getnetworktimedelta" => {
            // AShooterGameState::GetNetworkTimeDelta @ 0x140d8e610:
            // (AShooterGameState* State, double TargetTime, bool bFromFuture) -> double (>= 0.0)
            let gs = a(args, 0).as_object();
            if gs.is_none() {
                return Ok(Some(Some(Value::Double(0.0))));
            }
            let target_time = a(args, 1).as_f64();
            let from_future = a(args, 2).as_bool();
            let now = host.network_time_seconds();
            let delta = if from_future { (target_time - now).max(0.0) } else { (now - target_time).max(0.0) };
            Some(Value::Double(delta))
        }
        "isengramclasshidden" => {
            // AShooterGameState::IsEngramClassHidden @ 0x140d96090
            let cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let hidden = !cls.is_empty()
                && host.mods.config.game.override_engram_entries.iter().any(|e| {
                    e.engram_hidden == Some(true)
                        && e.engram_class_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&cls))
                });
            Some(Value::Bool(hidden))
        }
        "allowdinoclasstame" => Some(Value::Bool(true)),
        "hasengram" => {
            // AShooterPlayerState::HasEngram @ 0x140f09be0
            let cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let has = !cls.is_empty()
                && target.is_some_and(|ps| {
                    host.unlocked_engrams
                        .get(&ps)
                        .is_some_and(|set| set.contains(&cls.to_ascii_lowercase()))
                });
            Some(Value::Bool(has))
        }
        "serverunlockengram" => {
            // AShooterPlayerState::ServerUnlockEngram @ 0x140f03b10
            let cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            if let Some(ps) = target
                && !cls.is_empty()
            {
                host.unlocked_engrams
                    .entry(ps)
                    .or_default()
                    .insert(cls.to_ascii_lowercase());
            }
            None
        }
        "isalliedwith" => {
            // AShooterPlayerState::IsAlliedWith @ 0x140f044b0
            let other_team = a(args, 0).as_i32();
            let my_team = target
                .and_then(|id| host.get_property(id, "TargetingTeam").ok())
                .map_or(0, |v| v.as_i32());
            Some(Value::Bool(my_team == other_team || host.tribes.is_same_or_allied(my_team, other_team)))
        }
        "dorespec" => {
            // AShooterPlayerState::DoRespec @ 0x140f0c920
            if let Some(ps) = target {
                host.unlocked_engrams.remove(&ps);
            }
            None
        }
        "getinventoryuiselecteditemremote" | "getactivemission" => Some(Value::Object(None)),
        "clientplaylocalsound" | "forceunstasisatlocation" | "endcustomwheelradialselector"
        | "bpshowuiscene" => None,
        "allowtribegrouppermission" => Some(Value::Bool(true)),
        "getlinkedplayerid" => {
            let pid = target
                .and_then(|id| host.get_property(id, "LinkedPlayerDataID").ok())
                .map_or(0, |v| v.as_i32());
            Some(Value::Int(pid))
        }
        "isviewinginventoryui" => Some(Value::Bool(false)),
        "getcamerastyle" => Some(Value::Name("Default".into())),

        // --- PrimalStructure / Door / StructuresPlus ---
        "getdoorstate" => {
            // APrimalStructureDoor::GetDoorState @ 0x140990bc0
            let state = target
                .and_then(|id| host.get_property(id, "DoorOpenState").ok())
                .map_or(0, |v| v.as_i32());
            Some(Value::Int(state))
        }
        "bpsetdoorstate" => {
            // APrimalStructureDoor::BPSetDoorState @ 0x140990be0
            if let Some(id) = target {
                let _ = host.set_property(id, "DoorOpenState", Value::Int(a(args, 0).as_i32()));
            }
            None
        }
        "canpickupstructurefromrecentplacement" => {
            // APrimalStructure::CanPickupStructureFromRecentPlacement @ 0x14095ec00
            let can = target.is_some_and(|id| {
                host.get_property(id, "bAllowPickingUpStructureAfterPlacement")
                    .ok()
                    .is_some_and(|v| v.as_bool())
            });
            Some(Value::Bool(can))
        }
        "allowstructureaccess" | "bpallowpickupgiveitem" | "trymultiuse" => Some(Value::Bool(true)),
        "bpgetstructureid" => {
            // APrimalStructure::BPGetStructureID @ 0x1408e9bc0
            let obj = a(args, 0).as_object().or(target);
            let sid = obj.map_or(0, |id| {
                host.get_property(id, "StructureID")
                    .ok()
                    .filter(|v| !matches!(v, Value::None))
                    .map_or(id.0 as i32, |v| v.as_i32())
            });
            Some(Value::Int(sid))
        }
        "disablestructurepickup" => {
            // APrimalStructure::DisableStructurePickup @ 0x14095ee80
            if let Some(id) = target {
                let _ = host.set_property(id, "bAllowPickingUpStructureAfterPlacement", Value::Bool(false));
                let _ = host.set_property(id, "PickupAllowedBeforeNetworkTime", Value::Double(-1.0));
                host.replication_events.push(format!("flush:{}", id.0));
            }
            None
        }
        "linkstructure" => {
            // APrimalStructure::LinkStructure @ 0x140907ec0
            if let (Some(a_id), Some(b_id)) = (target, a(args, 0).as_object()) {
                host.structure_links.entry(a_id).or_default().push(b_id);
                host.structure_links.entry(b_id).or_default().push(a_id);
            }
            None
        }
        "bpinventoryrefresh" | "bpunstasis" | "bptriggerstasisevent" | "bpstasis" | "bpplaydying" => None,
        "bppreventstasis" => {
            // APrimalCharacter::BPPreventStasis @ 0x141387660
            let prevent = target.is_some_and(|id| {
                host.get_property(id, "bPreventStasis").ok().is_some_and(|v| v.as_bool())
            });
            Some(Value::Bool(prevent))
        }
        "sp_getspecialmenucolor" => {
            // UStructuresPlus::SP_GetSpecialMenuColor @ 0x140fec100 -> (0.5, 1.0, 0.5, 1.0)
            Some(crate::math_ext::make_linear_color(0.5, 1.0, 0.5, 1.0))
        }
        "sp_getcentralpointforflexibleconnection" => {
            // UStructuresPlus::SP_GetCentralPointForFlexibleConnection @ 0x140fed200:
            // (Structures, SelfStruct, bIsPipe, OutPoints&, OutCenter&)
            let mut sum = Vec3::ZERO;
            let mut pts = Vec::new();
            if let Some(Value::Array(structs)) = args.first() {
                for s in structs {
                    if let Some(sid) = s.as_object() {
                        let p = host.get_actor_location(sid);
                        sum = Vec3::new(sum.x + p.x, sum.y + p.y, sum.z + p.z);
                        pts.push(Value::Vector(p));
                    }
                }
            }
            let center = if pts.is_empty() {
                a(args, 1).as_object().map_or(Vec3::ZERO, |id| host.get_actor_location(id))
            } else {
                let n = pts.len() as f32;
                Vec3::new(sum.x / n, sum.y / n, sum.z / n)
            };
            if args.len() > 3 {
                args[3] = Value::Array(pts);
            }
            if args.len() > 4 {
                args[4] = Value::Vector(center);
            }
            None
        }
        "sp_getnearbystructuresforflexibleconnection" => {
            // UStructuresPlus::SP_GetNearbyStructuresForFlexibleConnection @ 0x140fec410:
            // (SelfStruct, StructClass, Radius) -> TArray<APrimalStructure*>
            let origin = a(args, 0).as_object().map_or(Vec3::ZERO, |id| host.get_actor_location(id));
            let self_id = a(args, 0).as_object();
            let cls = match a(args, 1) {
                Value::Class(Some(c)) if !c.is_empty() => Some(c),
                _ => None,
            };
            let radius = a(args, 2).as_f32().max(0.0);
            let found: Vec<Value> = host
                .query_actors_in_radius(origin, radius)
                .into_iter()
                .filter(|&id| Some(id) != self_id)
                .filter(|&id| cls.as_deref().is_none_or(|c| host.is_a(id, c)))
                .map(|id| Value::Object(Some(id)))
                .collect();
            Some(Value::Array(found))
        }

        // --- Extended PrimalCharacterStatusComponent / Character / Dino / Weapon ---
        "serversyncreplicatedvalues" | "rescaleallstats" | "updateweightstat" => None,
        "setallstatstomaximum" => {
            // UPrimalCharacterStatusComponent::SetAllStatsToMaximum @ 0x140562130
            if let Some(id) = target {
                let st = host.ensure_status(id);
                st.current_values = st.max_values;
            }
            None
        }
        "setextracharacterlevel" => {
            // UPrimalCharacterStatusComponent::SetExtraCharacterLevel @ 0x14056be60
            if let Some(id) = target {
                let lvl = a(args, 0).as_i32().max(0);
                let _ = host.set_property(id, "ExtraCharacterLevel", Value::Int(lvl));
            }
            None
        }
        "getrawstatusvaluerecoveryrate" => Some(Value::Float(0.0)),
        "isatmaxlevel" => {
            // UPrimalCharacterStatusComponent::IsAtMaxLevel @ 0x1405829f0
            let at_max = target.is_some_and(|id| {
                host.get_property(id, "ExtraCharacterLevel")
                    .ok()
                    .is_some_and(|v| v.as_i32() >= 105)
            });
            Some(Value::Bool(at_max))
        }
        "isprimalcharswimming" => {
            // APrimalCharacter::IsPrimalCharSwimming @ 0x14054dc70
            let ok = target
                .and_then(|id| host.movement.get(&id))
                .is_some_and(|m| m.movement_mode == ark_movement::MovementMode::Swimming);
            Some(Value::Bool(ok))
        }
        "isprimalcharflying" => {
            // APrimalCharacter::IsPrimalCharFlying @ 0x14054dd00
            let ok = target
                .and_then(|id| host.movement.get(&id))
                .is_some_and(|m| m.movement_mode == ark_movement::MovementMode::Flying);
            Some(Value::Bool(ok))
        }
        "isprimalcharfalling" => {
            // APrimalCharacter::IsPrimalCharFalling @ 0x14054dbe0
            let ok = target
                .and_then(|id| host.movement.get(&id))
                .is_some_and(|m| m.movement_mode == ark_movement::MovementMode::Falling);
            Some(Value::Bool(ok))
        }
        "isprimalcharwalking" => {
            // APrimalCharacter::IsPrimalCharWalking @ 0x14054db60
            let ok = target.and_then(|id| host.movement.get(&id)).is_none_or(|m| {
                m.movement_mode == ark_movement::MovementMode::Walking
                    || m.movement_mode == ark_movement::MovementMode::NavWalking
            });
            Some(Value::Bool(ok))
        }
        "getprimalcharmovementmode" => {
            // APrimalCharacter::GetPrimalCharMovementMode @ 0x14054dae0
            let m = target
                .and_then(|id| host.movement.get(&id))
                .map_or(1u8, |mv| mv.movement_mode as u8);
            Some(Value::Byte(m))
        }
        "getrole" => {
            // APrimalCharacter::GetRole @ 0x140540330: 3 = ROLE_Authority on server
            Some(Value::Byte(if host.is_server { 3 } else { 2 }))
        }
        "immobilize" | "forceupdateaimedcharacters" | "applycustomfalldamage"
        | "forceupdatecolorsets" | "assertcolornames" | "refreshcolorization"
        | "clearcarriedcharacter" | "clearpassengers" | "setstasiscomponentradius"
        | "bpresetclone" | "netsetoverridefacialhaircolor" | "netsetoverrideheadhaircolor"
        | "bpstartequippednotify" | "stopanimex" | "stopweaponanimation"
        | "releaseclimbinganchor" | "bpattachedrootcomponent" => None,
        "ismeshgameplayrelevant" => Some(Value::Bool(true)),
        "getmybiomezonevolume" | "getsnapshotcomponent" | "getpassengerperseat"
        | "gettamedfollowtarget" | "getweapon" | "getweaponmesh" => Some(Value::Object(None)),
        "isunderwaterwalkingtoggledon" | "iscurrentlyplayingattackanimation"
        | "isfleeing" | "isfirstperson" | "isusingshield" | "isclimbinghanging" => {
            Some(Value::Bool(false))
        }
        "islocallycontrolledbyplayer" | "islocallyowned" => Some(Value::Bool(!host.is_dedicated_server)),
        "bpisvalidunstasiscaster" => {
            let valid = target.is_some_and(|id| host.is_a(id, "ShooterCharacter"));
            Some(Value::Bool(valid))
        }
        "staticgetsnapshotposecount" | "getfacialhairindex" | "getheadhairindex" => Some(Value::Int(0)),
        "bpgetcurrentattackindex" => Some(Value::Int(-1)),
        "getpercentageoffacialhairgrowth" | "getpercentageofheadhairgrowth"
        | "getaffinityincreaseforfooditem" => Some(Value::Float(0.0)),
        "getdragweight" => {
            let w = target
                .and_then(|id| host.get_property(id, "DragWeight").ok())
                .filter(|v| !matches!(v, Value::None))
                .map_or(100.0, |v| v.as_f32());
            Some(Value::Float(w))
        }
        "getweapondamagemultiplier" => {
            // AShooterWeapon::GetWeaponDamageMultiplier @ 0x140f5e050 (defaults to 1.0 when no AssociatedPrimalItem)
            let mult = target
                .and_then(|id| host.get_property(id, "AssociatedPrimalItem").ok())
                .and_then(|v| v.as_object())
                .and_then(|item_id| host.lookup_item(item_id))
                .map_or(1.0, |it| {
                    let m = it.stat_modifier(ark_gameplay::inventory::ItemStat::WeaponDamagePercent);
                    if m > 0.0 { m } else { 1.0 }
                });
            Some(Value::Float(mult))
        }
        "setammoinclip" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "CurrentAmmoInClip", Value::Int(a(args, 0).as_i32()));
            }
            None
        }
        "getviewdirection" => {
            let rot = target.map_or(ark_bpvm::Rotator::ZERO, |id| host.get_actor_rotation(id));
            Some(Value::Vector(rotator_axes(rot).0))
        }
        "getcolorizationdata" => {
            // APrimalDinoCharacter::GetColorizationData @ 0x140680dd0 -> TArray<u8> (6 regions)
            let cols = target
                .and_then(|id| host.dino_colors.get(&id).copied())
                .unwrap_or([0; 6]);
            Some(Value::Array(cols.into_iter().map(Value::Byte).collect()))
        }
        "getdinocolor" => {
            // APrimalDinoCharacter::GetDinoColor @ 0x1406d8290
            Some(crate::math_ext::make_linear_color(1.0, 1.0, 1.0, 1.0))
        }
        "spawnfromdinodata" => {
            // APrimalDinoCharacter::SpawnFromDinoData @ 0x1406d9620: (DinoData, World, Loc, Rot, ...) -> Dino*
            let loc = a(args, 2).as_vector();
            let rot = a(args, 3).as_rotator();
            let dino = host.spawn_actor_at("PrimalDinoCharacter", loc, None);
            host.set_actor_rotation(dino, rot);
            Some(Value::Object(Some(dino)))
        }
        "tamedino" => {
            // APrimalDinoCharacter::TameDino @ 0x14065ffd0: (TamingPC, bIgnoreMaxTamed, TeamOverride, ...)
            if let Some(dino_id) = target {
                let team_override = a(args, 2).as_i32();
                let team = if team_override >= 50_000 { team_override } else { 50_000 };
                let _ = host.set_property(dino_id, "TargetingTeam", Value::Int(team));
                host.ensure_status(dino_id).is_tamed = true;
            }
            None
        }
        "setbabyage" => {
            // APrimalDinoCharacter::SetBabyAge @ 0x1406c52c0
            if let Some(dino_id) = target {
                let age = a(args, 0).as_f32().clamp(0.0, 1.0);
                let _ = host.set_property(dino_id, "BabyAge", Value::Float(age));
            }
            None
        }
        "hastarget" => {
            let has = target.is_some_and(|id| {
                host.get_controller_of(id)
                    .and_then(|ai| host.ai_controllers.get(&ai))
                    .is_some_and(|s| s.target.is_some())
            });
            Some(Value::Bool(has))
        }
        "getaimoffsets" => {
            if args.len() > 4 {
                args[4] = Value::Vector(Vec3::ZERO);
            }
            None
        }
        "linkedplayeridstring" => {
            let s = target
                .and_then(|id| host.get_property(id, "LinkedPlayerIDString").ok())
                .filter(|v| !matches!(v, Value::None))
                .map_or_else(String::new, |v| v.as_str_value());
            Some(Value::Str(s))
        }

        // --- Singletons / DayCycle / Biome / Missions ---
        "bpgetgamedata" => Some(Value::Object(Some(host.singleton_game_data))),
        "getdaycyclemanager" => Some(Value::Object(Some(host.singleton_day_cycle))),
        "isdaytime" => {
            // ADayCycleManager::IsDaytime @ 0x140289d40
            let cur = target
                .and_then(|id| host.get_property(id, "CurrentTime").ok())
                .filter(|v| !matches!(v, Value::None))
                .map_or(12.0 * 3600.0, |v| v.as_f32());
            Some(Value::Bool((5.5 * 3600.0..21.5 * 3600.0).contains(&cur)))
        }
        "ispointunderwater" => {
            let pt = a(args, 0).as_vector();
            Some(Value::Bool(pt.z < host.water_level_z))
        }
        "getallplayersonmission" | "getallmissionserversidepointswithkey" | "getallmissiontriggerswithkey" => {
            Some(Value::Array(Vec::new()))
        }
        "getcurrentmissionphasename" => Some(Value::Name("None".into())),
        "getcurrentmissionphaseindex" | "raceplayerdata_indexofcontroller" => Some(Value::Int(-1)),
        "getmissionbuff" | "spawnmissiondino" | "raceplayerdata_gettargetcheckpoint" => Some(Value::Object(None)),
        "getremainingtime" => Some(Value::Float(0.0)),
        "getmissiondataforcharacter" | "updateworldindicators" | "updaterequirements"
        | "addcompanionreaction" | "getabilityinfo" => None,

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
        "addtoaggro" => {
            // APrimalDinoAIController::AddToAggro @ 0x1405b0bf0: (Actor* Target, float AggroValue, ...)
            let tgt = a(args, 0).as_object();
            if let (Some(ai_id), Some(t)) = (target, tgt) {
                let entry = host.ai_controllers.entry(ai_id).or_default();
                if entry.target.is_none() {
                    entry.target = Some(t);
                }
            }
            None
        }
        "iswithinattackrange" => {
            // APrimalDinoAIController::IsWithinAttackRange @ 0x1405b3980: (AActor* Target, bool bUseAttackRange) -> bool
            let tgt = a(args, 0).as_object();
            let in_range = match (target.and_then(|ai| host.get_controlled_pawn(ai)).or(target), tgt) {
                (Some(me), Some(other)) => {
                    let pa = host.get_actor_location(me);
                    let pb = host.get_actor_location(other);
                    Vec3::new(pa.x - pb.x, pa.y - pb.y, pa.z - pb.z).len() <= 350.0
                }
                _ => false,
            };
            Some(Value::Bool(in_range))
        }
        // --- Census additions from real mod bytecode (S+/AutoEngrams/Shiny/Lethal Reusables/Awesome SpyGlass) ---
        "updatedcurrentstatusvalue" => {
            // UPrimalCharacterStatusComponent::UpdatedCurrentStatusValue (same shape as ModifyCurrentStatusValue)
            let stat = stat_from_u8(a(args, 0).as_u8());
            let amount = a(args, 1).as_f32();
            let set_value = args.get(5).is_some_and(Value::as_bool);
            let new_val = if let Some(id) = target {
                let st = host.ensure_status(id);
                let i = stat.index();
                let max_v = st.max_values[i].max(0.0);
                st.current_values[i] = if set_value {
                    amount.clamp(0.0, max_v.max(amount))
                } else {
                    (st.current_values[i] + amount).clamp(0.0, max_v)
                };
                st.current_values[i]
            } else {
                0.0
            };
            Some(Value::Float(new_val))
        }
        "bpdirectsetmaxstatusvalue" => {
            let stat = stat_from_u8(a(args, 0).as_u8());
            let val = a(args, 1).as_f32().max(0.0);
            if let Some(id) = target {
                let st = host.ensure_status(id);
                let i = stat.index();
                st.max_values[i] = val;
                if st.current_values[i] > val {
                    st.current_values[i] = val;
                }
            }
            None
        }
        "getextracharacterlevel" => {
            let lvl = target.map_or(0, |id| i32::from(host.ensure_status(id).extra_character_level));
            Some(Value::Int(lvl))
        }
        "canlevelup" => {
            let tamed_pts = args.get(1).is_some_and(Value::as_bool);
            let ok = target.is_some_and(|id| {
                let st = host.ensure_status(id);
                if !st.allow_level_ups {
                    return false;
                }
                let stat = stat_from_u8(a(args, 0).as_u8());
                if tamed_pts { st.tamed_points[stat.index()] > 0 } else { st.wild_points[stat.index()] > 0 }
            });
            Some(Value::Bool(ok))
        }
        "rescalemaxstat" => {
            // RescaleMaxStat(StatType, NewMaxValue, Multiplier): explicit new max wins, else scale current max.
            let stat = stat_from_u8(a(args, 0).as_u8());
            if let Some(id) = target {
                let st = host.ensure_status(id);
                let i = stat.index();
                let new_max = a(args, 1).as_f32();
                st.max_values[i] = if new_max > 0.0 {
                    new_max
                } else {
                    st.max_values[i] * a(args, 2).as_f32().max(0.0)
                };
                if st.current_values[i] > st.max_values[i] {
                    st.current_values[i] = st.max_values[i];
                }
            }
            None
        }
        "clearallleveluppoints" => {
            if let Some(id) = target {
                let st = host.ensure_status(id);
                st.wild_points = [0; ark_gameplay::status::STAT_COUNT];
                st.tamed_points = [0; ark_gameplay::status::STAT_COUNT];
            }
            None
        }
        "setleveluppoints" => {
            // SetLevelUpPoints(StatType, Points, bTamed) — single-arg callers pass only the stat (points default 0).
            let stat = stat_from_u8(a(args, 0).as_u8());
            let pts = if args.len() > 1 { a(args, 1).as_i32().clamp(0, 255) as u8 } else { 0 };
            let tamed_pts = args.get(2).is_some_and(Value::as_bool);
            if let Some(id) = target {
                let st = host.ensure_status(id);
                if tamed_pts {
                    st.tamed_points[stat.index()] = pts;
                } else {
                    st.wild_points[stat.index()] = pts;
                }
            }
            None
        }
        "levelupplayeraddedstat" => {
            // APrimalCharacter::LevelUpPlayerAddedStat(StatType, PointsAdded, ...)
            let stat = stat_from_u8(a(args, 0).as_u8());
            let added = a(args, 1).as_i32().max(0);
            if let Some(id) = target {
                let st = host.ensure_status(id);
                let i = stat.index();
                if st.is_tamed {
                    st.tamed_points[i] = (i32::from(st.tamed_points[i]) + added).min(255) as u8;
                } else {
                    st.wild_points[i] = (i32::from(st.wild_points[i]) + added).min(255) as u8;
                }
            }
            None
        }
        "setboundsscale" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "BoundsScale", Value::Float(a(args, 0).as_f32()));
            }
            None
        }
        "getviewlocation" => {
            // AShooterWeapon_Climb::GetViewLocation — owner pawn location (host shares actor id for weapon/pawn links)
            let loc = target.map_or(Vec3::ZERO, |id| host.get_actor_location(id));
            Some(Value::Vector(loc))
        }
        "playanimex" => {
            // APrimalDinoCharacter::PlayAnimEx is presentation-only; on the dedicated server nothing plays.
            if let Some(id) = target {
                let _ = host.set_property(id, "__LastAnimEx", Value::Name(a(args, 0).as_str_value()));
            }
            Some(Value::Bool(false))
        }
        "getpassengersandseatindexes" => {
            let passengers: Vec<Value> = target
                .map(|id| {
                    host.children_of(id)
                        .into_iter()
                        .map(|c| Value::Object(Some(c)))
                        .collect()
                })
                .unwrap_or_default();
            let seats: Vec<Value> = (0..passengers.len()).map(|i| Value::Int(i as i32)).collect();
            if args.len() > 1 {
                args[1] = Value::Array(seats);
            }
            if !args.is_empty() {
                args[0] = Value::Array(passengers);
            }
            None
        }
        "getdinodata" => {
            // APrimalDinoCharacter::GetDinoData(OutData&) — filled from bridged status/team state.
            let mut fields = std::collections::BTreeMap::new();
            if let Some(id) = target {
                let st = host.ensure_status(id);
                fields.insert("Level".to_string(), Value::Int(st.character_level()));
                fields.insert("bIsTamed".to_string(), Value::Bool(st.is_tamed));
            }
            let team = target
                .and_then(|id| host.get_property(id, "TargetingTeam").ok())
                .map_or(0, |v| v.as_i32());
            fields.insert("TargetingTeam".to_string(), Value::Int(team));
            if !args.is_empty() {
                args[0] = Value::Struct { type_name: "DinoData".to_string(), fields };
            }
            None
        }
        "getdinodescriptivename" => {
            let name = target
                .and_then(|id| host.get_property(id, "DescriptiveName").ok())
                .filter(|v| !matches!(v, Value::None))
                .map_or_else(
                    || {
                        target
                            .and_then(|id| host.get_class_name(id))
                            .unwrap_or_else(|| "PrimalDinoCharacter".to_string())
                    },
                    |v| v.as_str_value(),
                );
            Some(Value::Str(name.trim_end_matches('_').to_string()))
        }
        "hidegrenade" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "bHidden", Value::Bool(true));
            }
            None
        }
        "getbuffpostprocessmaterial" => {
            let mat = target
                .and_then(|id| host.get_property(id, "PostprocessMaterial").ok())
                .and_then(|v| v.as_object());
            Some(Value::Object(mat))
        }
        "extendbufftime" => {
            // APrimalBuff::ExtendBuffTime(ExtraTimeSeconds)
            if let Some(id) = target {
                let cur = host
                    .get_property(id, "BuffTimeRemaining")
                    .ok()
                    .map_or(0.0, |v| v.as_f32());
                let _ = host.set_property(
                    id,
                    "BuffTimeRemaining",
                    Value::Float((cur + a(args, 0).as_f32()).max(0.0)),
                );
            }
            None
        }
        "load server settings" | "refresh settings on client" => {
            // Mod Blueprint events on PrimalBuff subclasses; with no BP override the native stub is a no-op
            // (Refresh* is client-only, Load* reads happen in the override when one exists).
            None
        }
        "getlevelexperienceramp" => {
            // UPrimalGameData::GetLevelExperienceRamp(Level) — no cooked XP ramp table is loaded in the host,
            // so return the zero default instead of fabricating a curve.
            Some(Value::Int(0))
        }
        "getuniqueidstring" => {
            let s = target
                .and_then(|id| host.get_property(id, "UniqueIdString").ok())
                .filter(|v| !matches!(v, Value::None))
                .map_or_else(
                    || {
                        target
                            .and_then(|id| host.get_property(id, "SteamId").ok())
                            .map_or_else(String::new, |v| v.as_str_value())
                    },
                    |v| v.as_str_value(),
                );
            Some(Value::Str(s))
        }
        "bpnetspawnactoratlocation" => {
            // AGameStateBase::BPNetSpawnActorAtLocation(Class, Location, Rotation, Scale3D, Owner, Instigator, ...) -> Actor*
            let class_name = match a(args, 0) {
                Value::Class(Some(c)) if !c.is_empty() => c,
                other => {
                    let s = other.as_str_value();
                    if s.is_empty() { "Actor".to_string() } else { s }
                }
            };
            let scale = a(args, 3).as_vector();
            let tf = ark_bpvm::Transform {
                rotation: rotator_to_quat(a(args, 2).as_rotator()),
                translation: a(args, 1).as_vector(),
                scale3d: if scale.len_sq() > 0.0 { scale } else { Vec3::ONE },
            };
            let owner = a(args, 4).as_object().or(target);
            let spawned = host.spawn_actor_with_transform(&class_name, tf, owner);
            if let Some(inst) = a(args, 5).as_object() {
                let _ = host.set_property(spawned, "Instigator", Value::Object(Some(inst)));
            }
            Some(Value::Object(Some(spawned)))
        }
        "netsetfacialhairpercent" | "netsetheadhairpercent" => {
            let prop = if lower_name == "netsetfacialhairpercent" {
                "FacialHairPercent"
            } else {
                "HeadHairPercent"
            };
            if let Some(id) = target {
                let _ = host.set_property(id, prop, Value::Float(a(args, 0).as_f32()));
            }
            None
        }
        "movetoactor" => {
            // AAIController::MoveToActor(Target, AcceptanceRadius, ...) — record the move target for ark-ai;
            // no navmesh path is computed here, so the request result reports Failed (0) honestly.
            let tgt = a(args, 0).as_object();
            if let Some(ai_id) = target {
                host.ai_controllers.entry(ai_id).or_default().target = tgt;
                let _ = host.set_property(ai_id, "MoveAcceptanceRadius", Value::Float(a(args, 1).as_f32()));
            }
            Some(Value::Byte(0))
        }
        "getbiomezonevolume" => {
            // ABiomeZoneVolume::GetBiomeZoneVolume(Location) — nearest live volume actor, if any.
            let loc = a(args, 1).as_vector();
            let origin = if loc.len_sq() > 0.0 { loc } else { a(args, 0).as_vector() };
            let vols = host.find_actors_by_class("BiomeZoneVolume");
            let best = vols.into_iter().min_by_key(|&id| {
                let d = host.get_actor_location(id);
                let dist_sq = (d.x - origin.x).powi(2) + (d.y - origin.y).powi(2) + (d.z - origin.z).powi(2);
                u64::try_from(dist_sq as i64).unwrap_or(u64::MAX)
            });
            Some(Value::Object(best.or(target)))
        }
        "getoverlappingdinocharactersofteamandclass" => {
            // AShooterGameMode::GetOverlappingDinoCharactersOfTeamAndClass(Team, DinoClass, Origin, Radius, bIncludeDead, OutDinos)
            let team = a(args, 0).as_i32();
            let class_name = match a(args, 1) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let origin = a(args, 2).as_vector();
            let radius = a(args, 3).as_f32().max(0.0);
            let found: Vec<Value> = host
                .query_actors_in_radius(origin, radius)
                .into_iter()
                .filter(|&id| host.is_a(id, "PrimalDinoCharacter"))
                .filter(|&id| class_name.is_empty() || host.is_a(id, &class_name))
                .filter(|&id| {
                    team == 0
                        || host.get_property(id, "TargetingTeam").ok().is_some_and(|v| v.as_i32() == team)
                })
                .map(|id| Value::Object(Some(id)))
                .collect();
            if let Some(last) = args.last_mut() {
                *last = Value::Array(found.clone());
            }
            Some(Value::Array(found))
        }
        _ => return Ok(None),
    };
    Ok(Some(v))
}

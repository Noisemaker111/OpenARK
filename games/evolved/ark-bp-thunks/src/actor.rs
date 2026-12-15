//! `AActor`, `USceneComponent`, `UActorComponent`, `APawn`, `AController`, `ACharacter`,
//! mesh/particle/audio/light/timeline/material/anim/matinee/canvas/UMG native C++ thunks
//! backed by `ark-world` and `ark-movement`.

use crate::host::ArkNativeHost;
use crate::math_ext::{quat_to_rotator, rotator_axes, rotator_to_quat};
use ark_bpvm::{FText, ObjectId, Rotator, Transform, Value, Vec3, VmError, VmHost};

pub fn has(lower_name: &str) -> bool {
    matches!(
        lower_name,
        // Actor transforms, lifecycle, authority, replication, ownership, tags
        "k2_getactorlocation"
            | "getactorlocation"
            | "k2_setactorlocation"
            | "setactorlocation"
            | "k2_getactorrotation"
            | "getactorrotation"
            | "setactorrotation"
            | "k2_setactorrotation"
            | "k2_setactorlocationandrotation"
            | "gettransform"
            | "getactortransform"
            | "k2_setactortransform"
            | "getactorscale3d"
            | "setactorscale3d"
            | "getactorforwardvector"
            | "getactorrightvector"
            | "getactorupvector"
            | "k2_teleportto"
            | "k2_getworld"
            | "k2_getrootcomponent"
            | "k2_destroyactor"
            | "destroyactor"
            | "hasauthority"
            | "flushnetdormancy"
            | "forcenetupdate"
            | "multicastproperty"
            | "getowner"
            | "setowner"
            | "getinstigator"
            | "getinstigatorcontroller"
            | "getdistanceto"
            | "gethorizontaldistanceto"
            | "actorhastag"
            | "bpisa"
            | "getcomponentsbyclass"
            | "getcomponentbyclass"
            | "addcomponent"
            | "setactorhiddeningame"
            | "setactorenablecollision"
            | "setactortickenabled"
            | "setlifespan"
            | "getvelocity"
            | "receivebeginplay"
            | "receivetick"
            | "receivedestroyed"
            | "userconstructionscript"
            | "enableinput"
            | "disableinput"
            // Pawn / Controller / Character
            | "getcontroller"
            | "k2_getpawn"
            | "casttoplayercontroller"
            | "islocalcontroller"
            | "islocallycontrolled"
            | "getviewportsize"
            | "getcamerarotation"
            | "getlastmovementinputvector"
            | "getcontrolrotation"
            | "setcontrolrotation"
            | "getsocketlocation"
            | "getsocketrotation"
            | "getsockettransform"
            | "getcurrentmontage"
            | "clientsendnetexeccommandtoserver"
            | "getmovementcomponent"
            | "launchcharacter"
            // SceneComponent & ActorComponent
            | "k2_getcomponentlocation"
            | "getworldlocation"
            | "k2_getcomponentrotation"
            | "getworldrotation"
            | "k2_getcomponenttoworld"
            | "getcomponenttoworld"
            | "getcomponentvelocity"
            | "setworldlocation"
            | "k2_setworldlocation"
            | "setworldrotation"
            | "k2_setworldrotation"
            | "setworldscale3d"
            | "k2_setworldscale3d"
            | "setrelativelocation"
            | "k2_setrelativelocation"
            | "setrelativerotation"
            | "k2_setrelativerotation"
            | "setrelativescale3d"
            | "k2_setrelativescale3d"
            | "setrelativetransform"
            | "getrelativetransform"
            | "reregistercomponent"
            | "getoverlappingactors"
            | "getscaledcapsulehalfheight"
            | "setsphereradius"
            | "getworldlocationatsplinepoint"
            | "k2_attachto"
            | "attachtocomponent"
            | "detachfromparent"
            | "getattachparent"
            | "getchildrencomponents"
            | "k2_destroycomponent"
            | "isactive"
            | "setactive"
            | "activate"
            | "deactivate"
            | "setvisibility"
            | "sethiddeningame"
            | "isvisible"
            | "setcollisionenabled"
            | "setcollisionresponsetochannel"
            | "setsimulatephysics"
            // Mesh / Material / Particle / Audio / Light / Timeline / Anim / Matinee / Canvas
            | "setmaterial"
            | "getmaterial"
            | "createdynamicmaterialinstance"
            | "setscalarparametervalue"
            | "getscalarparametervalue"
            | "k2_getscalarparametervalue"
            | "setvectorparametervalue"
            | "getvectorparametervalue"
            | "settextureparametervalue"
            | "setstaticmesh"
            | "setskeletalmesh"
            | "setmasterposecomponent"
            | "getaniminstance"
            | "getowningactor"
            | "montage_play"
            | "montage_stop"
            | "montage_isplaying"
            | "settemplate"
            | "setvectorparameter"
            | "setfloatparameter"
            | "setcolorparameter"
            | "play"
            | "stop"
            | "isplaying"
            | "fadein"
            | "fadeout"
            | "setvolumemultiplier"
            | "setpitchmultiplier"
            | "setsound"
            | "setlightcolor"
            | "setintensity"
            | "playfromstart"
            | "reverse"
            | "reversefromend"
            | "setplayrate"
            | "setnewtime"
            | "setposition"
            | "bpdrawtextcentered"
            | "setdrawcolor"
            // Headless UMG widget thunks (safe state/no-op on dedicated server)
            | "getowningplayer"
            | "construct"
            | "settext"
            | "gettext"
            | "setcolorandopacity"
            | "setbrushfromtexture"
            | "setbrushcolor"
            | "setischecked"
            | "setcheckedstate"
            | "ischecked"
            | "setvalue"
            | "getvalue"
            | "setisenabled"
            | "getchildat"
            | "getchildrencount"
            | "addchild"
            | "clearchildren"
            | "removefromparent"
            | "removefromviewport"
            | "addtoviewport"
            | "getowningplayerpawn"
            | "playanimation"
            | "setpercent"
            | "setselectedoption"
            | "setselectedindex"
            | "getselectedindex"
            | "getoptionatindex"
            | "addoption"
            | "setscrolloffset"
            | "create"
            | "slotascanvasslot"
            | "setposition_canvas"
    )
}

fn a(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::None)
}

pub fn call(
    host: &mut ArkNativeHost,
    target: Option<ObjectId>,
    lower_name: &str,
    args: &mut [Value],
) -> Result<Option<Option<Value>>, VmError> {
    let v: Option<Value> = match lower_name {
        // --- Actor location / rotation / transform (backed by ark-world::ObjectStore) ---
        "k2_getactorlocation" | "getactorlocation" | "k2_getcomponentlocation" | "getworldlocation" => {
            let loc = target.map_or(Vec3::ZERO, |id| host.get_actor_location(id));
            Some(Value::Vector(loc))
        }
        "k2_setactorlocation" | "setactorlocation" | "setworldlocation" | "k2_setworldlocation" => {
            let loc = a(args, 0).as_vector();
            if let Some(id) = target {
                host.set_actor_location(id, loc);
            }
            Some(Value::Bool(target.is_some()))
        }
        "k2_getactorrotation" | "getactorrotation" | "k2_getcomponentrotation" | "getworldrotation" => {
            let rot = target.map_or(Rotator::ZERO, |id| host.get_actor_rotation(id));
            Some(Value::Rotator(rot))
        }
        "setactorrotation" | "k2_setactorrotation" | "setworldrotation" | "k2_setworldrotation" => {
            let rot = a(args, 0).as_rotator();
            if let Some(id) = target {
                host.set_actor_rotation(id, rot);
            }
            Some(Value::Bool(target.is_some()))
        }
        "k2_setactorlocationandrotation" => {
            let loc = a(args, 0).as_vector();
            let rot = a(args, 1).as_rotator();
            if let Some(id) = target {
                host.set_actor_location(id, loc);
                host.set_actor_rotation(id, rot);
            }
            Some(Value::Bool(target.is_some()))
        }
        "gettransform" | "getactortransform" | "k2_getcomponenttoworld" | "getcomponenttoworld" => {
            let tf = target.map_or(Transform::IDENTITY, |id| host.get_actor_transform(id));
            Some(Value::Transform(tf))
        }
        "k2_setactortransform" => {
            let tf = a(args, 0).as_transform();
            if let Some(id) = target {
                host.set_actor_transform(id, tf);
            }
            Some(Value::Bool(target.is_some()))
        }
        "getactorscale3d" => {
            let sc = target.map_or(Vec3::ONE, |id| host.get_actor_transform(id).scale3d);
            Some(Value::Vector(sc))
        }
        "setactorscale3d" | "setworldscale3d" | "k2_setworldscale3d" | "setrelativescale3d" | "k2_setrelativescale3d" => {
            let sc = a(args, 0).as_vector();
            if let Some(id) = target {
                let mut tf = host.get_actor_transform(id);
                tf.scale3d = sc;
                host.set_actor_transform(id, tf);
            }
            None
        }
        "getactorforwardvector" => {
            let rot = target.map_or(Rotator::ZERO, |id| host.get_actor_rotation(id));
            Some(Value::Vector(rotator_axes(rot).0))
        }
        "getactorrightvector" => {
            let rot = target.map_or(Rotator::ZERO, |id| host.get_actor_rotation(id));
            Some(Value::Vector(rotator_axes(rot).1))
        }
        "getactorupvector" => {
            let rot = target.map_or(Rotator::ZERO, |id| host.get_actor_rotation(id));
            Some(Value::Vector(rotator_axes(rot).2))
        }
        "k2_teleportto" => {
            let loc = a(args, 0).as_vector();
            let rot = a(args, 1).as_rotator();
            if let Some(id) = target {
                host.set_actor_location(id, loc);
                host.set_actor_rotation(id, rot);
                if let Some(mv) = host.movement.get_mut(&id) {
                    mv.location = ark_movement::Vec3::new(loc.x, loc.y, loc.z);
                    mv.just_teleported = true;
                }
            }
            Some(Value::Bool(target.is_some()))
        }
        "setrelativelocation" | "k2_setrelativelocation" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "RelativeLocation", Value::Vector(a(args, 0).as_vector()));
            }
            None
        }
        "setrelativerotation" | "k2_setrelativerotation" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "RelativeRotation", Value::Rotator(a(args, 0).as_rotator()));
            }
            None
        }

        // --- World / Root / Ownership / Lifecycle ---
        "k2_getworld" => Some(Value::Object(Some(host.singleton_world))),
        "k2_getrootcomponent" => {
            let root = target.and_then(|id| {
                host.get_property(id, "RootComponent")
                    .ok()
                    .and_then(|v| v.as_object())
                    .or(Some(id))
            });
            Some(Value::Object(root))
        }
        "k2_destroyactor" | "destroyactor" | "k2_destroycomponent" => {
            let victim = if lower_name == "k2_destroycomponent" {
                a(args, 0).as_object().or(target)
            } else {
                target
            };
            if let Some(id) = victim {
                host.destroy_actor(id);
            }
            None
        }
        "hasauthority" => Some(Value::Bool(host.is_server)),
        "flushnetdormancy" | "forcenetupdate" => {
            if let Some(id) = target {
                host.replication_events.push(format!("flush:{}", id.0));
            }
            None
        }
        "multicastproperty" => {
            let prop = a(args, 0).as_str_value();
            if let Some(id) = target {
                host.replication_events.push(format!("multicast:{}:{prop}", id.0));
            }
            None
        }
        "getowner" => {
            let owner = target.and_then(|id| host.get_owner(id));
            Some(Value::Object(owner))
        }
        "setowner" => {
            if let (Some(child), Some(owner)) = (target, a(args, 0).as_object()) {
                host.set_owner(child, owner);
            }
            None
        }
        "getinstigator" => {
            let inst = target.and_then(|id| {
                host.get_property(id, "Instigator")
                    .ok()
                    .and_then(|v| v.as_object())
                    .or_else(|| host.get_owner(id))
            });
            Some(Value::Object(inst))
        }
        "getinstigatorcontroller" => {
            let ctrl = target
                .and_then(|id| host.get_controller_of(id))
                .or_else(|| target.and_then(|id| host.get_owner(id)));
            Some(Value::Object(ctrl))
        }
        "getdistanceto" => {
            let other = a(args, 0).as_object();
            let dist = match (target, other) {
                (Some(a_id), Some(b_id)) => {
                    let pa = host.get_actor_location(a_id);
                    let pb = host.get_actor_location(b_id);
                    Vec3::new(pa.x - pb.x, pa.y - pb.y, pa.z - pb.z).len()
                }
                _ => 0.0,
            };
            Some(Value::Float(dist))
        }
        "gethorizontaldistanceto" => {
            let other = a(args, 0).as_object();
            let dist = match (target, other) {
                (Some(a_id), Some(b_id)) => {
                    let pa = host.get_actor_location(a_id);
                    let pb = host.get_actor_location(b_id);
                    (pa.x - pb.x).hypot(pa.y - pb.y)
                }
                _ => 0.0,
            };
            Some(Value::Float(dist))
        }
        "actorhastag" => {
            let tag = a(args, 0).as_str_value();
            let has_tag = target.is_some_and(|id| host.actor_has_tag(id, &tag));
            Some(Value::Bool(has_tag))
        }
        "bpisa" => {
            let cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let ok = target.is_some_and(|id| host.is_a(id, &cls));
            Some(Value::Bool(ok))
        }
        "getcomponentsbyclass" => {
            let cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let comps: Vec<Value> = target
                .map(|id| {
                    host.children_of(id)
                        .into_iter()
                        .filter(|&c| cls.is_empty() || host.is_a(c, &cls))
                        .map(|c| Value::Object(Some(c)))
                        .collect()
                })
                .unwrap_or_default();
            Some(Value::Array(comps))
        }
        "getcomponentbyclass" => {
            let cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let comp = target.and_then(|id| {
                host.children_of(id)
                    .into_iter()
                    .find(|&c| cls.is_empty() || host.is_a(c, &cls))
            });
            Some(Value::Object(comp))
        }
        "addcomponent" => {
            // AddComponent(TemplateName, bManualAttachment, RelativeTransform, ComponentTemplateContext)
            let name = a(args, 0).as_str_value();
            let tf = a(args, 2).as_transform();
            let cls = if name.is_empty() { "ActorComponent".to_string() } else { name };
            let comp = host.spawn_actor_with_transform(&cls, tf, target);
            Some(Value::Object(Some(comp)))
        }
        "setactorhiddeningame" | "sethiddeningame" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "bHidden", Value::Bool(a(args, 0).as_bool()));
            }
            None
        }
        "setactorenablecollision" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "bActorEnableCollision", Value::Bool(a(args, 0).as_bool()));
            }
            None
        }
        "setactortickenabled" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "bCanEverTick", Value::Bool(a(args, 0).as_bool()));
            }
            None
        }
        "setlifespan" => {
            let secs = a(args, 0).as_f32();
            if let Some(id) = target {
                let _ = host.set_property(id, "InitialLifeSpan", Value::Float(secs));
                if secs > 0.0 {
                    host.set_named_timer(id, "__lifespan_destroy", secs, false);
                }
            }
            None
        }
        "getvelocity" | "getcomponentvelocity" => {
            let vel = target.map_or(Vec3::ZERO, |id| host.get_actor_velocity(id));
            Some(Value::Vector(vel))
        }
        "receivebeginplay" | "receivetick" | "receivedestroyed" | "userconstructionscript"
        | "enableinput" | "disableinput" | "reregistercomponent" | "setsphereradius"
        | "setrelativetransform" => None,
        "getrelativetransform" => Some(Value::Transform(target.map_or(Transform::IDENTITY, |id| host.get_actor_transform(id)))),
        "getoverlappingactors" => {
            let found: Vec<Value> = target
                .map(|id| {
                    let loc = host.get_actor_location(id);
                    host.query_actors_in_radius(loc, 100.0)
                        .into_iter()
                        .filter(|&other| other != id)
                        .map(|o| Value::Object(Some(o)))
                        .collect()
                })
                .unwrap_or_default();
            if !args.is_empty() {
                args[0] = Value::Array(found.clone());
            }
            Some(Value::Array(found))
        }
        "getscaledcapsulehalfheight" => Some(Value::Float(88.0)),
        "getworldlocationatsplinepoint" => Some(Value::Vector(target.map_or(Vec3::ZERO, |id| host.get_actor_location(id)))),
        "casttoplayercontroller" => {
            let ok = target.filter(|&id| host.is_a(id, "PlayerController"));
            Some(Value::Object(ok))
        }
        "islocalcontroller" | "islocallycontrolled" => Some(Value::Bool(!host.is_dedicated_server)),
        "getviewportsize" => {
            if !args.is_empty() {
                args[0] = Value::Int(1920);
            }
            if args.len() > 1 {
                args[1] = Value::Int(1080);
            }
            None
        }
        "getcamerarotation" => Some(Value::Rotator(target.map_or(Rotator::ZERO, |id| host.get_actor_rotation(id)))),
        "getlastmovementinputvector" => Some(Value::Vector(Vec3::ZERO)),
        "getscalarparametervalue" | "k2_getscalarparametervalue" => Some(Value::Float(0.0)),
        "getvectorparametervalue" => Some(crate::math_ext::make_linear_color(0.0, 0.0, 0.0, 1.0)),

        // --- Pawn / Controller / Character ---
        "getcontroller" => {
            let ctrl = target.and_then(|id| host.get_controller_of(id));
            Some(Value::Object(ctrl))
        }
        "k2_getpawn" => {
            let pawn = target.and_then(|id| host.get_controlled_pawn(id));
            Some(Value::Object(pawn))
        }
        "getcontrolrotation" => {
            let rot = target.map_or(Rotator::ZERO, |id| {
                host.get_property(id, "ControlRotation")
                    .ok()
                    .filter(|v| !matches!(v, Value::None))
                    .map_or_else(|| host.get_actor_rotation(id), |v| v.as_rotator())
            });
            Some(Value::Rotator(rot))
        }
        "setcontrolrotation" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "ControlRotation", Value::Rotator(a(args, 0).as_rotator()));
            }
            None
        }
        "getsocketlocation" => {
            let loc = target.map_or(Vec3::ZERO, |id| host.get_actor_location(id));
            Some(Value::Vector(loc))
        }
        "getsocketrotation" => {
            let rot = target.map_or(Rotator::ZERO, |id| host.get_actor_rotation(id));
            Some(Value::Rotator(rot))
        }
        "getsockettransform" => {
            let tf = target.map_or(Transform::IDENTITY, |id| host.get_actor_transform(id));
            Some(Value::Transform(tf))
        }
        "getcurrentmontage" => Some(Value::Object(None)),
        "clientsendnetexeccommandtoserver" => {
            let cmd = a(args, 0).as_str_value();
            host.replication_events.push(format!("net_exec:{cmd}"));
            None
        }
        "getmovementcomponent" => Some(Value::Object(target)),
        "launchcharacter" => {
            let vel = a(args, 0).as_vector();
            let xy_override = a(args, 1).as_bool();
            let z_override = a(args, 2).as_bool();
            if let Some(id) = target {
                let mv = host.ensure_movement(id);
                mv.velocity.x = if xy_override { vel.x } else { mv.velocity.x + vel.x };
                mv.velocity.y = if xy_override { vel.y } else { mv.velocity.y + vel.y };
                mv.velocity.z = if z_override { vel.z } else { mv.velocity.z + vel.z };
            }
            None
        }

        // --- SceneComponent attachment & state ---
        "k2_attachto" | "attachtocomponent" => {
            if let (Some(child), Some(parent)) = (target, a(args, 0).as_object()) {
                host.set_owner(child, parent);
            }
            Some(Value::Bool(target.is_some()))
        }
        "detachfromparent" => {
            if let Some(id) = target {
                host.owners.remove(&id);
            }
            None
        }
        "getattachparent" => Some(Value::Object(target.and_then(|id| host.get_owner(id)))),
        "getchildrencomponents" => {
            let children: Vec<Value> = target
                .map(|id| host.children_of(id).into_iter().map(|c| Value::Object(Some(c))).collect())
                .unwrap_or_default();
            if args.len() > 1 {
                args[1] = Value::Array(children.clone());
            }
            Some(Value::Array(children))
        }
        "isactive" => {
            let act = target.is_some_and(|id| {
                host.get_property(id, "bIsActive")
                    .ok()
                    .filter(|v| !matches!(v, Value::None))
                    .is_none_or(|v| v.as_bool())
            });
            Some(Value::Bool(act))
        }
        "setactive" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "bIsActive", Value::Bool(a(args, 0).as_bool()));
            }
            None
        }
        "activate" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "bIsActive", Value::Bool(true));
            }
            None
        }
        "deactivate" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "bIsActive", Value::Bool(false));
            }
            None
        }
        "setvisibility" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "bVisible", Value::Bool(a(args, 0).as_bool()));
            }
            None
        }
        "isvisible" => {
            let vis = target.is_some_and(|id| {
                host.get_property(id, "bVisible")
                    .ok()
                    .filter(|v| !matches!(v, Value::None))
                    .is_none_or(|v| v.as_bool())
            });
            Some(Value::Bool(vis))
        }
        "setcollisionenabled" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "CollisionEnabled", Value::Byte(a(args, 0).as_u8()));
            }
            None
        }
        "setcollisionresponsetochannel" => None,
        "setsimulatephysics" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "bSimulatePhysics", Value::Bool(a(args, 0).as_bool()));
            }
            None
        }

        // --- Mesh / Material / Particle / Audio / Light / Timeline / Anim / Matinee / Canvas ---
        "createdynamicmaterialinstance" => {
            let mid = host.spawn_actor_at("MaterialInstanceDynamic", Vec3::ZERO, target);
            Some(Value::Object(Some(mid)))
        }
        "setmaterial" | "setstaticmesh" | "setskeletalmesh" | "setmasterposecomponent"
        | "setscalarparametervalue" | "setvectorparametervalue" | "settextureparametervalue"
        | "settemplate" | "setvectorparameter" | "setfloatparameter" | "setcolorparameter"
        | "play" | "stop" | "fadein" | "fadeout" | "setvolumemultiplier" | "setpitchmultiplier"
        | "setsound" | "setlightcolor" | "setintensity" | "playfromstart" | "reverse"
        | "reversefromend" | "setplayrate" | "setnewtime" | "setposition"
        | "bpdrawtextcentered" | "setdrawcolor" | "montage_stop" => None,
        "getmaterial" => Some(Value::Object(None)),
        "getaniminstance" => {
            let anim = target.map(|id| {
                if let Ok(Value::Object(Some(existing))) = host.get_property(id, "__AnimInstance") {
                    existing
                } else {
                    let inst = host.spawn_actor_at("AnimInstance", Vec3::ZERO, Some(id));
                    let _ = host.set_property(id, "__AnimInstance", Value::Object(Some(inst)));
                    inst
                }
            });
            Some(Value::Object(anim))
        }
        "getowningactor" => Some(Value::Object(target.and_then(|id| host.get_owner(id)))),
        "montage_play" => Some(Value::Float(0.0)),
        "montage_isplaying" | "isplaying" => Some(Value::Bool(false)),

        // --- Headless UMG Widget thunks (server-safe stateful stubs) ---
        "getowningplayer" => {
            let pc = target
                .and_then(|id| host.get_owner(id))
                .or_else(|| host.find_actors_by_class("PlayerController").first().copied());
            Some(Value::Object(pc))
        }
        "construct" | "setcolorandopacity" | "setbrushfromtexture" | "setbrushcolor"
        | "removefromparent" | "removefromviewport" | "addtoviewport" | "setposition_canvas"
        | "playanimation" | "setpercent" | "setselectedoption" | "setselectedindex"
        | "addoption" | "setscrolloffset" => None,
        "getowningplayerpawn" => {
            let pawn = target
                .and_then(|id| host.get_owner(id))
                .and_then(|pc| host.get_controlled_pawn(pc));
            Some(Value::Object(pawn))
        }
        "getselectedindex" => Some(Value::Int(0)),
        "getoptionatindex" => Some(Value::Str(String::new())),
        "settext" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "Text", Value::Text(FText::from_string(a(args, 0).as_str_value())));
            }
            None
        }
        "gettext" => {
            let txt = target
                .and_then(|id| host.get_property(id, "Text").ok())
                .map_or_else(String::new, |v| v.as_str_value());
            Some(Value::Text(FText::from_string(txt)))
        }
        "setischecked" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "CheckedState", Value::Bool(a(args, 0).as_bool()));
            }
            None
        }
        "setcheckedstate" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "CheckedState", Value::Byte(a(args, 0).as_u8()));
            }
            None
        }
        "ischecked" => {
            let chk = target.is_some_and(|id| host.get_property(id, "CheckedState").ok().is_some_and(|v| v.as_bool()));
            Some(Value::Bool(chk))
        }
        "setvalue" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "Value", Value::Float(a(args, 0).as_f32()));
            }
            None
        }
        "getvalue" => {
            let val = target.and_then(|id| host.get_property(id, "Value").ok()).map_or(0.0, |v| v.as_f32());
            Some(Value::Float(val))
        }
        "setisenabled" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "bIsEnabled", Value::Bool(a(args, 0).as_bool()));
            }
            None
        }
        "getchildat" => {
            let idx = a(args, 0).as_i32().max(0) as usize;
            let child = target.and_then(|id| host.children_of(id).get(idx).copied());
            Some(Value::Object(child))
        }
        "getchildrencount" => {
            let count = target.map_or(0, |id| host.children_of(id).len() as i32);
            Some(Value::Int(count))
        }
        "addchild" => {
            if let (Some(panel), Some(child)) = (target, a(args, 0).as_object()) {
                host.set_owner(child, panel);
            }
            Some(Value::Object(target))
        }
        "clearchildren" => {
            if let Some(panel) = target {
                for child in host.children_of(panel) {
                    host.owners.remove(&child);
                }
            }
            None
        }
        "create" => {
            // WidgetBlueprintLibrary::Create(WorldContextObject, WidgetType, OwningPlayer)
            let cls = match a(args, 1) {
                Value::Class(Some(c)) => c,
                _ => "UserWidget".to_string(),
            };
            let owner = a(args, 2).as_object();
            let widget = host.spawn_actor_at(&cls, Vec3::ZERO, owner);
            Some(Value::Object(Some(widget)))
        }
        "slotascanvasslot" => {
            let w = a(args, 0).as_object();
            Some(Value::Object(w))
        }
        _ => {
            let _ = (quat_to_rotator, rotator_to_quat);
            return Ok(None);
        }
    };
    Ok(Some(v))
}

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
            | "setactortransform"
            | "setactorrelativelocation"
            | "k2_setactorrelativelocation"
            | "k2_attachrootcomponentto"
            | "addmovementinput"
            | "setcomponenttickenabled"
            | "bpgetmultiuseentries"
            | "isragdolled"
            | "addimpulse"
            | "k2_moveupdatedcomponent"
            | "setcollisionresponseset"
            | "setcustomdepthstencilvalue"
            | "setrendercustomdepth"
            | "getsocketbonename"
            | "setcapsulesize"
            | "setbeamsourcepoint"
            | "setbeamsourcestrength"
            | "setbeamsourcetangent"
            | "setbeamtargetstrength"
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
            | "getactorbounds"
            | "getactorviewdirection"
            | "actorhastag"
            | "bpisa"
            | "isprimalcharacter"
            | "isprimaldino"
            | "bptrymultiuse"
            | "getcharactercontroller"
            | "unstasis"
            | "getcomponentsbyclass"
            | "getcomponentbyclass"
            | "getcomponentbycustomtag"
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
            | "islocalplayercontroller"
            | "islocallycontrolled"
            | "getviewportsize"
            | "getcamerarotation"
            | "getlastmovementinputvector"
            | "getcontrolrotation"
            | "setcontrolrotation"
            | "getbaseaimrotation"
            | "setmovementtether"
            | "getplayerviewpoint"
            | "gethud"
            | "getplayerowner"
            | "deprojectscreenpositiontoworld"
            | "getmouseposition"
            | "isinputkeydown"
            | "clientplaycamerashake"
            | "drawtexture"
            | "getsocketlocation"
            | "getsocketrotation"
            | "getsockettransform"
            | "getcurrentmontage"
            | "clientsendnetexeccommandtoserver"
            | "getmovementcomponent"
            | "getmovementbase"
            | "setmovementmode"
            | "getphysicsvolume"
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
            | "setworldtransform"
            | "k2_setworldtransform"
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
            | "getscaledcapsuleradius"
            | "setsphereradius"
            | "setboxextent"
            | "setattenuationradius"
            | "setcollisionprofilename"
            | "ignoreactorwhenmoving"
            | "setxscale"
            | "setyscale"
            | "getnumsplinepoints"
            | "getsplinelength"
            | "getworldlocationatdistancealongspline"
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
            | "getbasematerial"
            | "createdynamicmaterialinstance"
            | "setscalarparametervalue"
            | "getscalarparametervalue"
            | "k2_getscalarparametervalue"
            | "setvectorparametervalue"
            | "getvectorparametervalue"
            | "k2_getvectorparametervalue"
            | "settextureparametervalue"
            | "setstaticmesh"
            | "setskeletalmesh"
            | "setmasterposecomponent"
            | "setaniminstanceclass"
            | "getaniminstance"
            | "getowningactor"
            | "getowningcomponent"
            | "getcurvevalue"
            | "getanimassetplayertimefromend"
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
            | "setoffsets"
            | "setposition_canvas"
            | "setsize"
            | "getsize"
            | "setanchors"
            | "getposition"
            | "setzorder"
            | "setalignment"
            | "handled"
            | "unhandled"
            | "getdynamicmaterial"
            | "setkeyboardfocus"
            | "setbrushfrommaterial"
            | "setverticalalignment"
            | "sethorizontalalignment"
            | "setstring"
            | "getparent"
            | "getvisibility"
            | "setinputmode_gameonly"
            | "setinputmode_uionly"
            | "setinputmode_gameandui"
            | "makebrushfromtexture"
            | "getactivewidgetindex"
            | "setactivewidgetindex"
            | "setsliderbarcolor"
            | "sethudelementprogress"
            | "sethudelementprogresscolor"
            | "sethudelementtitle"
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
        "k2_setactortransform" | "setactortransform" => {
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
        "setrelativelocation" | "k2_setrelativelocation" | "setactorrelativelocation"
        | "k2_setactorrelativelocation" => {
            if let Some(id) = target {
                let loc = a(args, 0).as_vector();
                let _ = host.set_property(id, "RelativeLocation", Value::Vector(loc));
                // No separate root component exists in the host model: the actor's own
                // transform is its root component transform.
                host.set_actor_location(id, loc);
            }
            None
        }
        "k2_attachrootcomponentto" => {
            // AActor::K2_AttachRootComponentTo (ParentComponent, SocketName, AttachmentRule, bWeldSimulatedBodies) -> bool
            if let (Some(child), Some(parent)) = (target, a(args, 0).as_object()) {
                host.set_owner(child, parent);
            }
            Some(Value::Bool(target.is_some()))
        }
        "addmovementinput" => {
            // APawn::AddMovementInput(WorldDirection, ScaleValue, bForce) accumulates pending input;
            // applied directly to the bridged movement velocity (dir * scale, clamped).
            if let Some(id) = target {
                let dir = a(args, 0).as_vector();
                let scale = a(args, 1).as_f32();
                let mv = host.ensure_movement(id);
                let add = Vec3::new(dir.x * scale, dir.y * scale, dir.z * scale);
                let len = add.len();
                let capped = if len > 2048.0 && len > 0.0 {
                    Vec3::new(add.x * 2048.0 / len, add.y * 2048.0 / len, add.z * 2048.0 / len)
                } else {
                    add
                };
                mv.velocity.x += capped.x;
                mv.velocity.y += capped.y;
                mv.velocity.z += capped.z;
            }
            None
        }
        "addimpulse" => {
            // UMovementComponent::AddImpulse(Impulse, bVelocityChange, bApplyImpulse...) (velocity-change form adds directly)
            if let Some(id) = target {
                let imp = a(args, 0).as_vector();
                let mv = host.ensure_movement(id);
                mv.velocity.x += imp.x;
                mv.velocity.y += imp.y;
                mv.velocity.z += imp.z;
            }
            None
        }
        "k2_moveupdatedcomponent" => {
            // UMovementComponent::K2_MoveUpdatedComponent(Delta, NewRotation, BlockingHits&, bSweep) -> bool
            let moved = target.is_some();
            if let Some(id) = target {
                let delta = a(args, 0).as_vector();
                let cur = host.get_actor_location(id);
                host.set_actor_location(id, Vec3::new(cur.x + delta.x, cur.y + delta.y, cur.z + delta.z));
                host.set_actor_rotation(id, a(args, 1).as_rotator());
            }
            if args.len() > 2 {
                args[2] = Value::Array(Vec::new());
            }
            Some(Value::Bool(moved))
        }
        "setcomponenttickenabled" => {
            let enabled = a(args, 0).as_bool();
            if let Some(id) = target {
                let _ = host.set_property(id, "bCanEverTick", Value::Bool(enabled));
            }
            None
        }
        "isragdolled" => {
            let rag = target.and_then(|id| host.get_property(id, "bIsRagdoll").ok()).is_some_and(|v| v.as_bool());
            Some(Value::Bool(rag))
        }
        "setcollisionresponseset" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "CollisionResponseSet", a(args, 0));
            }
            None
        }
        "setcustomdepthstencilvalue" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "CustomDepthStencilValue", Value::Int(a(args, 0).as_i32()));
            }
            None
        }
        "setrendercustomdepth" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "bRenderCustomDepth", Value::Bool(a(args, 0).as_bool()));
            }
            None
        }
        "getsocketbonename" => {
            // USkinnedMeshComponent::GetSocketBoneName(SocketName) -> oldest: identity name when given, else None
            let name = a(args, 0).as_str_value();
            Some(Value::Name(if name.is_empty() { "None".into() } else { name }))
        }
        "setcapsulesize" => {
            // UCapsuleComponent::SetCapsuleSize(Radius, HalfHeight, bUpdateOverlaps)
            if let Some(id) = target {
                let _ = host.set_property(id, "CapsuleRadius", Value::Float(a(args, 0).as_f32()));
                let _ = host.set_property(id, "CapsuleHalfHeight", Value::Float(a(args, 1).as_f32()));
            }
            None
        }
        "setbeamsourcepoint" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "BeamSourcePoint", a(args, 1));
            }
            None
        }
        "setbeamsourcestrength" | "setbeamsourcetangent" | "setbeamtargetstrength" => {
            if let Some(id) = target {
                let prop = match lower_name {
                    "setbeamsourcestrength" => "BeamSourceStrength",
                    "setbeamtargetstrength" => "BeamTargetStrength",
                    _ => "BeamSourceTangent",
                };
                let _ = host.set_property(id, prop, a(args, 1));
            }
            None
        }
        "bpgetmultiuseentries" => {
            // AActor native stub (no Blueprint override): echo the incoming ref array (stock zero-defaults keep it empty).
            let entries = match a(args, 1) {
                Value::Array(items) => items,
                _ => Vec::new(),
            };
            if args.len() > 1 {
                args[1] = Value::Array(entries.clone());
            }
            Some(Value::Array(entries))
        }
        "setoffsets" => {
            // UCanvasPanelSlot::SetOffsets(Offsets) — stored on the widget object.
            if let Some(id) = target {
                let _ = host.set_property(id, "Offsets", a(args, 0));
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
            // AActor::BPIsA @ 0x1424755d0: null class returns false.
            let cls = match a(args, 0) {
                Value::Class(Some(c)) => c,
                other => other.as_str_value(),
            };
            let ok = !cls.is_empty() && target.is_some_and(|id| host.is_a(id, &cls));
            Some(Value::Bool(ok))
        }
        "isprimalcharacter" => {
            let ok = target.is_some_and(|id| host.is_a(id, "PrimalCharacter"));
            Some(Value::Bool(ok))
        }
        "isprimaldino" => {
            let ok = target.is_some_and(|id| host.is_a(id, "PrimalDinoCharacter"));
            Some(Value::Bool(ok))
        }
        "getactorbounds" => {
            // AActor::GetActorBounds @ 0x142471180: (bool bOnlyColliding, FVector& Origin, FVector& BoxExtent)
            let origin = target.map_or(Vec3::ZERO, |id| host.get_actor_location(id));
            let extent = Vec3::new(50.0, 50.0, 50.0);
            if args.len() > 1 {
                args[1] = Value::Vector(origin);
            }
            if args.len() > 2 {
                args[2] = Value::Vector(extent);
            }
            None
        }
        "getactorviewdirection" => {
            // AActor::GetActorViewDirection @ 0x14246e920
            let rot = target.map_or(Rotator::ZERO, |id| {
                host.get_property(id, "ControlRotation")
                    .ok()
                    .filter(|v| !matches!(v, Value::None))
                    .map_or_else(|| host.get_actor_rotation(id), |v| v.as_rotator())
            });
            Some(Value::Vector(rotator_axes(rot).0))
        }
        "getcomponentbycustomtag" => {
            // AActor::GetComponentByCustomTag @ 0x14246edb0
            let tag = a(args, 0).as_str_value();
            let found = if tag.is_empty() || tag.eq_ignore_ascii_case("None") {
                None
            } else {
                target.and_then(|id| {
                    host.children_of(id)
                        .into_iter()
                        .find(|&c| host.get_custom_tag(c).is_some_and(|t| t.eq_ignore_ascii_case(&tag)))
                })
            };
            Some(Value::Object(found))
        }
        "bptrymultiuse" => {
            // AActor::execBPTryMultiUse @ 0x142d91ab0: (APlayerController*, int UseIndex) -> bool
            Some(Value::Bool(target.is_some()))
        }
        "getcharactercontroller" => {
            // AActor::execGetCharacterController @ 0x142d90890
            let ctrl = target.and_then(|id| host.get_controller_of(id));
            Some(Value::Object(ctrl))
        }
        "unstasis" => {
            // AActor::Unstasis @ 0x1424737b0
            if let Some(id) = target {
                let _ = host.set_property(id, "bPendingUnstasis", Value::Bool(false));
            }
            None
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
            // AActor::SetLifeSpan @ 0x142472b20: clears lifespan timer when <= 0.0.
            let secs = a(args, 0).as_f32();
            if let Some(id) = target {
                let _ = host.set_property(id, "InitialLifeSpan", Value::Float(secs));
                if secs > 0.0 {
                    host.set_named_timer(id, "__lifespan_destroy", secs, false);
                } else {
                    host.clear_named_timer(id, "__lifespan_destroy");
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
        | "setrelativetransform" | "setboxextent" | "setattenuationradius"
        | "setcollisionprofilename" | "ignoreactorwhenmoving" | "setxscale" | "setyscale"
        | "setaniminstanceclass" | "clientplaycamerashake" | "drawtexture" | "setmovementtether" => None,
        "setworldtransform" | "k2_setworldtransform" => {
            let tf = a(args, 0).as_transform();
            if let Some(id) = target {
                host.set_actor_transform(id, tf);
            }
            None
        }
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
        "getscaledcapsuleradius" => Some(Value::Float(42.0)),
        "getnumsplinepoints" => Some(Value::Int(0)),
        "getsplinelength" => Some(Value::Float(0.0)),
        "getworldlocationatsplinepoint" | "getworldlocationatdistancealongspline" => {
            Some(Value::Vector(target.map_or(Vec3::ZERO, |id| host.get_actor_location(id))))
        }
        "casttoplayercontroller" => {
            let ok = target.filter(|&id| host.is_a(id, "PlayerController"));
            Some(Value::Object(ok))
        }
        "islocalcontroller" | "islocalplayercontroller" | "islocallycontrolled" => {
            Some(Value::Bool(!host.is_dedicated_server))
        }
        "getbaseaimrotation" => {
            // APawn::GetBaseAimRotation @ 0x14261e450
            let rot = target.map_or(Rotator::ZERO, |id| {
                host.get_controller_of(id)
                    .and_then(|c| host.get_property(c, "ControlRotation").ok())
                    .filter(|v| !matches!(v, Value::None))
                    .map_or_else(|| host.get_actor_rotation(id), |v| v.as_rotator())
            });
            Some(Value::Rotator(rot))
        }
        "getplayerviewpoint" => {
            // AController::GetPlayerViewPoint @ 0x1424f0a10 / AShooterPlayerController::GetPlayerViewPoint @ 0x140e777a0
            let loc = target.map_or(Vec3::ZERO, |id| {
                host.get_controlled_pawn(id).map_or_else(|| host.get_actor_location(id), |p| host.get_actor_location(p))
            });
            let rot = target.map_or(Rotator::ZERO, |id| {
                host.get_property(id, "ControlRotation")
                    .ok()
                    .filter(|v| !matches!(v, Value::None))
                    .map_or_else(|| host.get_actor_rotation(id), |v| v.as_rotator())
            });
            if !args.is_empty() {
                args[0] = Value::Vector(loc);
            }
            if args.len() > 1 {
                args[1] = Value::Rotator(rot);
            }
            None
        }
        "gethud" => {
            // APlayerController::GetHUD @ 0x14262a590
            Some(Value::Object(None))
        }
        "getplayerowner" => {
            let owner = target.and_then(|id| host.get_owner(id));
            Some(Value::Object(owner))
        }
        "deprojectscreenpositiontoworld" => {
            // APlayerController::DeprojectScreenPositionToWorld @ 0x14262c620: (ScreenX, ScreenY, OutWorldLoc, OutWorldDir) -> bool
            if args.len() > 2 {
                args[2] = Value::Vector(Vec3::ZERO);
            }
            if args.len() > 3 {
                args[3] = Value::Vector(Vec3::new(1.0, 0.0, 0.0));
            }
            Some(Value::Bool(false))
        }
        "getmouseposition" => {
            // APlayerController::GetMousePosition @ 0x1426348d0: (OutX, OutY, ...) -> bool
            if !args.is_empty() {
                args[0] = Value::Float(0.0);
            }
            if args.len() > 1 {
                args[1] = Value::Float(0.0);
            }
            Some(Value::Bool(false))
        }
        "isinputkeydown" => Some(Value::Bool(false)),
        "getmovementbase" => {
            // UCharacterMovementComponent::GetMovementBase @ 0x1424b7e20
            Some(Value::Object(None))
        }
        "setmovementmode" => {
            // UCharacterMovementComponent::SetMovementMode(NewMode, NewCustomMode)
            if let Some(id) = target {
                let mode_u8 = a(args, 0).as_u8();
                let custom_u8 = a(args, 1).as_u8();
                let new_mode = match mode_u8 {
                    1 => ark_movement::MovementMode::Walking,
                    2 => ark_movement::MovementMode::Falling,
                    3 => ark_movement::MovementMode::Swimming,
                    4 => ark_movement::MovementMode::Flying,
                    5 => ark_movement::MovementMode::Custom,
                    6 => ark_movement::MovementMode::NavWalking,
                    _ => ark_movement::MovementMode::None,
                };
                host.ensure_movement(id).set_movement_mode(
                    new_mode,
                    custom_u8,
                    &ark_movement::AnalyticalWorld::default(),
                );
            }
            None
        }
        "getphysicsvolume" => Some(Value::Object(None)),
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
        "getvectorparametervalue" | "k2_getvectorparametervalue" => {
            Some(crate::math_ext::make_linear_color(0.0, 0.0, 0.0, 1.0))
        }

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
        "getmaterial" | "getbasematerial" => Some(Value::Object(target)),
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
        "getowningactor" | "getowningcomponent" => Some(Value::Object(target.and_then(|id| host.get_owner(id)))),
        "getcurvevalue" | "getanimassetplayertimefromend" | "montage_play" => Some(Value::Float(0.0)),
        "montage_isplaying" | "isplaying" => Some(Value::Bool(false)),

        // --- Headless UMG Widget thunks (server-safe stateful stubs) ---
        "getowningplayer" => {
            let pc = target
                .and_then(|id| host.get_owner(id))
                .or_else(|| host.find_actors_by_class("PlayerController").first().copied());
            Some(Value::Object(pc))
        }
        "construct" | "setcolorandopacity" | "setbrushfromtexture" | "setbrushfrommaterial"
        | "setbrushcolor" | "removefromparent" | "removefromviewport" | "addtoviewport"
        | "setposition_canvas" | "playanimation" | "setpercent" | "setselectedoption"
        | "setselectedindex" | "addoption" | "setscrolloffset" | "setanchors" | "setzorder"
        | "setalignment" | "setkeyboardfocus" | "setverticalalignment" | "sethorizontalalignment"
        | "setinputmode_gameonly" | "setinputmode_uionly" | "setinputmode_gameandui"
        | "setsliderbarcolor" | "sethudelementprogress" | "sethudelementprogresscolor"
        | "sethudelementtitle" => None,
        "setsize" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "Size", a(args, 0));
            }
            None
        }
        "getsize" => {
            let sz = target
                .and_then(|id| host.get_property(id, "Size").ok())
                .filter(|v| !matches!(v, Value::None))
                .unwrap_or_else(|| crate::math_ext::make_vector2d(0.0, 0.0));
            Some(sz)
        }
        "getposition" => {
            let pos = target
                .and_then(|id| host.get_property(id, "Position").ok())
                .filter(|v| !matches!(v, Value::None))
                .unwrap_or_else(|| crate::math_ext::make_vector2d(0.0, 0.0));
            Some(pos)
        }
        "handled" | "unhandled" => {
            let mut fields = std::collections::BTreeMap::new();
            fields.insert("bHandled".into(), Value::Bool(lower_name == "handled"));
            Some(Value::Struct { type_name: "EventReply".into(), fields })
        }
        "makebrushfromtexture" => {
            let mut fields = std::collections::BTreeMap::new();
            fields.insert("ResourceObject".into(), a(args, 0));
            Some(Value::Struct { type_name: "SlateBrush".into(), fields })
        }
        "getdynamicmaterial" => {
            let mid = host.spawn_actor_at("MaterialInstanceDynamic", Vec3::ZERO, target);
            Some(Value::Object(Some(mid)))
        }
        "setstring" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "Text", Value::Text(FText::from_string(a(args, 0).as_str_value())));
            }
            None
        }
        "getparent" => Some(Value::Object(target.and_then(|id| host.get_owner(id)))),
        "getvisibility" => {
            let vis = target.map_or(0u8, |id| {
                if host.get_property(id, "bVisible").ok().is_some_and(|v| !v.as_bool()) { 1 } else { 0 }
            });
            Some(Value::Byte(vis))
        }
        "setactivewidgetindex" => {
            if let Some(id) = target {
                let _ = host.set_property(id, "ActiveWidgetIndex", Value::Int(a(args, 0).as_i32()));
            }
            None
        }
        "getactivewidgetindex" => {
            let idx = target
                .and_then(|id| host.get_property(id, "ActiveWidgetIndex").ok())
                .map_or(0, |v| v.as_i32());
            Some(Value::Int(idx))
        }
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

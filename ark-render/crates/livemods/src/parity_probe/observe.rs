//! Optional per-frame native observations on a leased testmap. The normal
//! route drives the stand-in. This sampler never changes an observed actor.
use super::{ACTORS_JSONL, Request, stand_in::StandIn};
use ark_contracts::paths::{is_prod_map, is_testmap_env};
use ark_server_abi::{
    reflect::{self, get, get_bool},
    sim::{is_stasised, world_time_seconds},
    ue::{FVector, WeakPtr, gframe_counter, is_valid_uobj, weak_get, weak_of},
    world::{actor_location_arr, for_each_actor, game_world},
};
use serde_json::{Value, json};
use std::{fs::File, io::Write, path::Path};

struct Actor {
    handle: WeakPtr,
    dino: bool,
}

pub(super) struct Watch {
    file: File,
    actors: Vec<Actor>,
    frames: usize,
}

fn vec3(v: FVector) -> [f32; 3] {
    [v.x, v.y, v.z]
}

fn live(a: usize) -> bool {
    unsafe { is_valid_uobj(a) }
}

// Blueprint temporaries persist. A default zero draw on an unexecuted node
// is meaningless. Capture the actual owner, pawn and tree, and compare changes
// only within a single controller lifetime. Unknown layouts stay unknown.
fn object(obj: usize, field: &'static str) -> Option<usize> {
    let (_, kind, _, dim) = reflect::find_prop_ci(obj, field)?;
    if kind != "ObjectProperty" || dim != 1 {
        return None;
    }
    get(obj, field)
}

fn flight_nodes(controller: usize, pawn: usize) -> Option<Vec<Value>> {
    let brain = object(controller, "BrainComponent").filter(|&b| live(b))?;
    let nodes = reflect::object_array(brain, "NodeInstances", 1024)?;
    let mut out = Vec::new();
    for node in nodes.into_iter().filter(|&n| live(n)) {
        let class = reflect::class_name(node);
        if !matches!(class.as_str(), "DinoShouldFly_SRV_C" | "BeginFly_TK_C") {
            continue;
        }
        let owner = object(node, "K2Node_Event_OwnerActor").map(|p| p == controller);
        let cast = object(node, "K2Node_DynamicCast_AsPrimalDinoCharacter").map(|p| p == pawn);
        let tree = object(node, "TreeAsset").filter(|&p| live(p)).map(reflect::obj_name);
        let mut record = json!({"node":class, "tree":tree, "owner":owner, "pawn":cast,
            "key":weak_of(node).key().to_string()});
        if class == "DinoShouldFly_SRV_C" && owner == Some(true) && cast == Some(true) {
            record["draw"] = json!(get::<f32>(node, "CallFunc_RandomFloat_ReturnValue"));
            record["passed"] = json!(get_bool(node, "CallFunc_Less_FloatFloat_ReturnValue"));
        }
        out.push(record);
    }
    Some(out)
}

fn state(actor: &Actor) -> Value {
    let a = weak_get(&actor.handle);
    if !live(a) {
        return Value::Null;
    }
    let mut row = json!({"pos":actor_location_arr(a), "stasis":is_stasised(a)});
    row["ally"] = json!(get::<f64>(a, "LastInAllyRangeTime"));
    row["team"] = json!(get::<i32>(a, "TargetingTeam"));
    row["damageable"] = json!(get_bool(a, "bCanBeDamaged"));
    if actor.dino {
        row["affinity"] = json!(get::<f32>(a, "RequiredTameAffinity"));
        row["tameable"] = json!(get_bool(a, "bCanBeTamed"));
        row["health"] = json!(get::<f32>(a, "ReplicatedCurrentHealth"));
        row["status_health"] = json!(object(a, "MyCharacterStatusComponent")
            .filter(|&p| live(p)).and_then(|p| get::<f32>(p, "CurrentStatusValues")));
        let controller = get::<usize>(a, "Controller");
        let movement = get::<usize>(a, "CharacterMovement").filter(|&m| live(m));
        row["controller"] = json!(controller.map(live));
        row["controller_stasis"] = json!(controller.filter(|&p| live(p)).map(is_stasised));
        if let Some(c) = controller.filter(|&p| live(p)) {
            row["ai"] = json!({"key":weak_of(c).key().to_string(),
                "has_target":object(c,"Target").map(live),
                "chance":get::<f32>(c,"SeekingPercentChanceToFly"),"nodes":flight_nodes(c,a)});
        }
        row["flight"] = json!(get_bool(a, "bIsFlying"));
        row["mode"] = json!(movement.and_then(|m| get::<u8>(m, "MovementMode")));
        row["replicated_mode"] = json!(get::<u8>(a, "ReplicatedMovementMode"));
        row["velocity"] = json!(movement.and_then(|m| get::<FVector>(m, "Velocity")).map(vec3));
    } else {
        row["id"] = json!(get::<u32>(a, "StructureID"));
    }
    row
}

impl Watch {
    pub(super) fn start(dir: &Path, world: usize, req: &Request) -> Option<Self> {
        if req.watch_dinos.is_empty() && req.watch_sites.is_empty() {
            return None;
        }
        if !is_testmap_env() || is_prod_map(Some(dir)) || !dir.starts_with("/srv/ark/testmaps") {
            return None;
        }
        let mut actors = Vec::new();
        let mut index = Vec::new();
        for_each_actor(world, |a| {
            if !live(a) || actors.len() >= 128 {
                return;
            }
            let dino = reflect::is_a(a, "PrimalDinoCharacter");
            let Some(pos) = actor_location_arr(a) else { return };
            let mut row = if dino {
                let (Some(hi), Some(lo)) = (get::<u32>(a, "DinoID1"), get::<u32>(a, "DinoID2")) else {
                    return;
                };
                if !req.watch_dinos.contains(&[hi, lo]) {
                    return;
                }
                json!({"dino":[hi,lo],"team":get::<i32>(a,"TargetingTeam")})
            } else {
                // The selector only chooses what to log. Keep every match,
                // including duplicate sites, and the unrounded native position.
                if !req.watch_sites.iter().any(|site| super::dist(*site, pos) <= 1.0)
                    || !reflect::is_a(a, "PrimalStructure")
                {
                    return;
                }
                let refs = reflect::object_array(a, "LinkedStructures", 4096).map(|links| {
                    links
                        .into_iter()
                        .map(|target| {
                            if target == 0 {
                                return Value::Null;
                            }
                            if !live(target) || !reflect::is_a(target, "PrimalStructure") {
                                return json!({"invalid":true});
                            }
                            json!({"id":get::<u32>(target,"StructureID"),"pos":actor_location_arr(target),
                            "class":reflect::class_name(target),"key":weak_of(target).key().to_string()})
                        })
                        .collect::<Vec<_>>()
                });
                json!({"id":get::<u32>(a,"StructureID"),"links":reflect::u32_array(a,"LinkedStructuresID",4096),"refs":refs})
            };
            row["key"] = json!(weak_of(a).key().to_string());
            row["class"] = json!(reflect::class_name(a));
            row["pos"] = json!(pos);
            row["multiplier"] = json!(get::<f32>(a, "NetworkAndStasisRangeMultiplier"));
            row["radius_override"] = json!(get::<f32>(a, "OverrideStasisComponentRadius"));
            row["spatial"] = json!(get_bool(a, "bUseNetworkSpatialization"));
            index.push(row);
            actors.push(Actor {
                handle: weak_of(a),
                dino,
            });
        });
        let mut file = File::create(dir.join(ACTORS_JSONL)).ok()?;
        writeln!(
            file,
            "{}",
            json!({"kind":"actors","run":req.run,"actors":index,
            "dinos":req.watch_dinos,"sites":req.watch_sites,"viewer":"connectionless"})
        )
        .ok()?;
        Some(Self {
            file,
            actors,
            frames: 0,
        })
    }

    pub(super) fn sample(&mut self, viewer: Option<&StandIn>, elapsed: Option<f32>) {
        if self.frames >= 7200 {
            return;
        }
        let pawn = viewer.filter(|s| s.ok() && live(s.pawn)).map(|s| s.pawn);
        let rows: Vec<_> = self.actors.iter().map(state).collect();
        let frame = json!({"frame":gframe_counter(),"world":world_time_seconds(game_world()),
            "viewer":pawn.and_then(actor_location_arr),"route_s":elapsed,
            "viewer_team":pawn.and_then(|p|get::<i32>(p,"TargetingTeam")),
            "scale":pawn.and_then(|p|get::<f32>(p,"StasisConsumerRangeMultiplier")),"actors":rows});
        if writeln!(self.file, "{frame}").is_err() {
            self.frames = 7200;
        } else {
            self.frames += 1;
        }
    }
}

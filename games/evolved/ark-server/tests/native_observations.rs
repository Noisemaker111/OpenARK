//! Compare native actor observations with a separately hydrated copy of the
//! exact starting world. No load-local numeric ID crosses this boundary.
use ark_ai::{dino_ai::UnstasisCaster, math::Vec3, perception::ActorId};
use ark_gameplay::ServerRules;
use ark_server::{
    gameplay_world::GameplayWorld, live_world_sync::hydrate_live_dispatchers_from_world, net_bridge::LiveDispatchers,
};
use ark_world::World;
use std::path::PathBuf;

#[test]
#[ignore = "openark stock-observe verify <run-dir> <starting.ark>"]
fn native_actor_observations() {
    let path = PathBuf::from(std::env::var_os("OPENARK_OBS_SAVE").unwrap());
    let cases = std::fs::read_to_string(std::env::var_os("OPENARK_OBS_CASES").unwrap()).unwrap();
    let (mut world, _) = World::load_save_file(&path).unwrap();
    let mut live = LiveDispatchers::new();
    hydrate_live_dispatchers_from_world(
        &world,
        &Default::default(),
        &Default::default(),
        &Default::default(),
        &mut live,
    );
    let mut gp = GameplayWorld::new(ServerRules::default());
    gp.hydrate_from_world(&mut world, 15.);
    let mut links = 0;
    let mut wakes = 0;
    let mut timers = 0;
    let mut timer_writes = 0;
    for line in cases.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        let position = |v: &[&str]| [v[0], v[1], v[2]].map(|x| x.parse::<f32>().unwrap());
        match fields.as_slice() {
            ["link", class, x, y, z, slot, target, tx, ty, tz] => {
                // Only unique restored structures can be paired by exact class and site.
                let resolve = |name: &str, point: [f32; 3]| {
                    let objects = world.objects();
                    let matches: Vec<_> = live
                        .structure_world_ids
                        .iter()
                        .filter_map(|(&sid, &oid)| {
                            let loc = objects.location_of(oid)?;
                            (loc[..3] == point && world.names().resolve(objects.class_of(oid)?) == name).then_some(sid)
                        })
                        .collect();
                    assert_eq!(matches.len(), 1, "missing or ambiguous site {name} {point:?}");
                    matches[0]
                };
                let source = resolve(class, position(&[x, y, z]));
                let dest = resolve(target, position(&[tx, ty, tz]));
                let neighbors = &live.structure_world.structures[&source].linked_structures;
                assert_eq!(neighbors[slot.parse::<usize>().unwrap()], dest, "{line}");
                links += 1;
            }
            ["wake", hi, lo, x, y, z, expected] => {
                let (hi, lo) = (hi.parse::<u32>().unwrap(), lo.parse::<u32>().unwrap());
                let ids: Vec<_> = gp
                    .dino_stubs
                    .keys()
                    .copied()
                    .filter(|&id| {
                        let get = |k| world.objects().get_u32(id, world.names(), k);
                        get("DinoID1") == Some(hi) && get("DinoID2") == Some(lo)
                    })
                    .collect();
                assert_eq!(ids.len(), 1, "missing or ambiguous dino {hi}:{lo}");
                let caster =
                    UnstasisCaster::player_with_pawn(ActorId(1), ActorId(2), Vec3::from_array(position(&[x, y, z])));
                gp.update_stasis_bubble(&mut world, &[]);
                gp.update_stasis_bubble(&mut world, &[caster]);
                assert_eq!(
                    gp.active_dinos.contains_key(&ids[0]),
                    expected.parse::<bool>().unwrap(),
                    "{line}"
                );
                wakes += 1;
            }
            ["viewer", team, x, y, z] => {
                use ark_server_net::netguid::NetworkGuid;
                let pos = position(&[x, y, z]);
                if !gp.players.contains_key(&1) {
                    gp.spawn_player_for_connection(&mut world, 1, 1, "Clock test".into(), NetworkGuid(2), NetworkGuid(4), pos);
                }
                let viewer = gp.players.get_mut(&1).unwrap();
                viewer.targeting_team = team.parse().unwrap();
                viewer.movement.location = ark_movement::math::Vec3::new(pos[0], pos[1], pos[2]);
                world.clock_mut().advance(0.03125);
                gp.tick_friendly_range(&world);
            }
            ["timer", class, x, y, z, hi, lo, expected] => {
                assert!(gp.players.contains_key(&1));
                let ids = [hi.parse::<u32>().unwrap(), lo.parse().unwrap()];
                let objects = world.objects();
                let id = if ids == [0,0] {
                    let point = position(&[x,y,z]);
                    let found: Vec<_> = gp.structures.keys().copied().filter(|&id|
                        objects.location_of(id).is_some_and(|p| p[..3] == point)
                        && objects.class_of(id).is_some_and(|c| world.names().resolve(c) == *class)
                    ).collect();
                    assert_eq!(found.len(), 1, "ambiguous timer {line}");
                    found[0]
                } else {
                    let found: Vec<_> = gp.dino_stubs.keys().copied().filter(|&id|
                        objects.get_u32(id, world.names(), "DinoID1") == Some(ids[0])
                        && objects.get_u32(id, world.names(), "DinoID2") == Some(ids[1])
                    ).collect();
                    assert_eq!(found.len(), 1, "ambiguous tame timer {line}");
                    found[0]
                };
                let actual = gp.last_in_ally_range_time(id).expect("missing actor timer");
                let written = actual == world.clock().world_time_seconds();
                assert_eq!(written, expected.parse::<bool>().unwrap(), "{line}");
                timers += 1;
                timer_writes += usize::from(written);
            }
            _ => panic!("bad observation {line}"),
        }
    }
    assert!(links + wakes > 0);
    if timers > 0 {
        println!("{timers} actor timer checks matched native ASE, {timer_writes} writes");
    }
    println!("{links} ordered links, {wakes} initial controller checks matched native ASE");
}

// Execute the cooked service with only its native inputs. The trace's result
// is kept outside the VM. A successful roll requests flight on the blackboard,
// while a separate task decides when to call SetFlight.
fn service_tick(bytes: &[u8], chance: f32, draw: f32, flying: bool) -> (bool, bool) {
    use ark_bpvm::{MemoryHost, Value, Vm, VmHost};
    let mut host = MemoryHost::new();
    let pkg = ark_package::Package::read(bytes).unwrap();
    let classes = ark_bpvm::load_package(&pkg, bytes, &mut host).unwrap().classes;
    assert_eq!(classes, ["DinoShouldFly_SRV_C"]);
    let service = host.spawn_object("service", &classes[0]);
    let controller = host.spawn_object("controller", "PrimalDinoAIController");
    let pawn = host.spawn_object("pawn", "PrimalDinoCharacter");
    host.set_property(pawn, "bIsFlying", Value::Bool(flying)).unwrap();
    host.set_property(controller, "SeekingPercentChanceToFly", Value::Float(chance))
        .unwrap();
    host.set_property(service, "OnFlyKey", Value::Name("IsFlying".into()))
        .unwrap();
    host.set_property(service, "draw", Value::Float(draw)).unwrap();
    host.register_native("K2_GetPawn", |h, c, _| {
        assert_eq!(c, h.resolve_object("controller"));
        Ok(Some(Value::Object(h.resolve_object("pawn"))))
    });
    host.register_native("RandomFloat", |h, _, _| {
        let s = h.resolve_object("service").unwrap();
        Ok(Some(h.get_property(s, "draw")?))
    });
    host.register_native("SetBlackboardValueAsBool", |h, _, args| {
        let [Value::Object(Some(node)), Value::Name(key), Value::Bool(v)] = args else {
            panic!("invalid blackboard write {args:?}")
        };
        assert_eq!(key, "IsFlying");
        assert_eq!(Some(*node), h.resolve_object("service"));
        h.set_property(*node, "wrote", Value::Bool(*v))?;
        Ok(None)
    });
    let vm = Vm {
        step_limit: 4096,
        call_depth_limit: 32,
    };
    vm.call_by_name(
        &mut host,
        service,
        "ReceiveTick",
        &mut [Value::Object(Some(controller)), Value::Float(1. / 30.)],
    )
    .unwrap();
    let passed = host
        .get_property(service, "CallFunc_Less_FloatFloat_ReturnValue")
        .unwrap();
    // A flying pawn exits before drawing. A zeroed temporary is not a roll.
    if flying {
        assert_eq!(passed, Value::None);
        assert_eq!(
            host.get_property(service, "CallFunc_RandomFloat_ReturnValue").unwrap(),
            Value::None
        );
    } else {
        assert!(matches!(passed, Value::Bool(_)), "no comparison {passed:?}");
        assert_eq!(
            host.get_property(service, "CallFunc_RandomFloat_ReturnValue").unwrap(),
            Value::Float(draw)
        );
    }
    let wrote = host.get_property(service, "wrote").unwrap();
    (matches!(passed, Value::Bool(true)), matches!(wrote, Value::Bool(true)))
}

#[test]
#[ignore = "supply OPENARK_OBS_SERVICE and OPENARK_OBS_DRAWS"]
fn stock_flight_draws() {
    let bytes = std::fs::read(std::env::var_os("OPENARK_OBS_SERVICE").unwrap()).unwrap();
    let inputs = std::fs::read_to_string(std::env::var_os("OPENARK_OBS_DRAWS").unwrap()).unwrap();
    let mut seen = 0;
    for line in inputs.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        let [chance, draw, passed] = fields.as_slice() else {
            panic!("bad service inputs")
        };
        let passed = passed.parse::<bool>().unwrap();
        let chance = chance.parse::<f32>().unwrap();
        let draw = draw.parse::<f32>().unwrap();
        assert_eq!(service_tick(&bytes, chance, draw, false), (passed, passed));
        seen += 1;
    }
    assert!(seen > 0);
    assert_eq!(service_tick(&bytes, 0.5, 0.5, false), (false, false));
    assert_eq!(service_tick(&bytes, 0.5, 0.2, true), (false, false));
    println!("{seen} native flight service draws matched");
    if let Some(path) = std::env::var_os("OPENARK_OBS_TASK") {
        check_begin_fly_task(&std::fs::read(path).unwrap());
    }
}

// The trace identifies a freshly bound task and its pawn at the mode
// transition, but not which of the seek tree's two key selectors was used.
// Require both to issue the same native request. This checks the task's
// calls, not the physics of SetFlight or when the tree selected the task.
fn check_begin_fly_task(bytes: &[u8]) {
    use ark_bpvm::{MemoryHost, Value, Vm, VmHost};
    let pkg = ark_package::Package::read(bytes).unwrap();
    for key in ["IsFlying", "NavigationTargetPoint"] {
        let mut host = MemoryHost::new();
        let classes = ark_bpvm::load_package(&pkg, bytes, &mut host).unwrap().classes;
        assert_eq!(classes, ["BeginFly_TK_C"]);
        let task = host.spawn_object("task", &classes[0]);
        let controller = host.spawn_object("controller", "PrimalDinoAIController");
        host.spawn_object("pawn", "PrimalDinoCharacter");
        host.spawn_object("tree", "BehaviorTreeComponent");
        for name in ["Dino Should Fly Check", "Dino Should Land Check"] {
            host.spawn_object(name, "BTService_BlueprintBase");
        }
        host.set_property(task, "OnFlyKey", Value::Name(key.into())).unwrap();
        host.register_native("K2_GetPawn", |h, c, _| {
            assert_eq!(c, h.resolve_object("controller"));
            Ok(Some(Value::Object(h.resolve_object("pawn"))))
        });
        host.register_native("GetBehaviorTree", |h, _, _| {
            Ok(Some(Value::Object(h.resolve_object("tree"))))
        });
        host.register_native("FindService", |h, t, args| {
            assert_eq!(t, h.resolve_object("tree"));
            let [Value::Str(name)] = args else {
                panic!("invalid service lookup")
            };
            Ok(Some(Value::Object(h.resolve_object(name))))
        });
        host.register_native("ResetInterval", |h, t, args| {
            assert_eq!(args, [Value::Object(h.resolve_object("tree"))]);
            h.print_log.push(h.objects[&t.unwrap()].name.clone());
            Ok(None)
        });
        host.register_native("SetFlight", |h, t, args| {
            assert_eq!(t, h.resolve_object("pawn"));
            assert_eq!(args, [Value::Bool(true), Value::Bool(false), Value::Bool(false)]);
            h.print_log.push("takeoff".into());
            Ok(None)
        });
        host.register_native("SetBlackboardValueAsBool", |h, _, args| {
            let task = h.resolve_object("task").unwrap();
            assert_eq!(
                args,
                [
                    Value::Object(Some(task)),
                    h.get_property(task, "OnFlyKey")?,
                    Value::Bool(false)
                ]
            );
            h.print_log.push("clear".into());
            Ok(None)
        });
        host.register_native("FinishExecute", |h, t, args| {
            assert_eq!(t, h.resolve_object("task"));
            assert_eq!(args, [Value::Bool(true)]);
            h.print_log.push("success".into());
            Ok(None)
        });
        let vm = Vm {
            step_limit: 4096,
            call_depth_limit: 32,
        };
        vm.call_by_name(
            &mut host,
            task,
            "ReceiveExecute",
            &mut [Value::Object(Some(controller))],
        )
        .unwrap();
        assert_eq!(
            host.print_log,
            [
                "clear",
                "takeoff",
                "Dino Should Fly Check",
                "Dino Should Land Check",
                "success"
            ]
        );
    }
    println!("Both seek task keys requested takeoff and reset both service intervals");
}

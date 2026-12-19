use ark_server_net::actor_channel::{ActorChannel, ActorSpawnHeader};
use ark_server_net::bitstream::{Guid, RepMovement, Rotator, Vec3};
use ark_server_net::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use ark_server_net::replayout::{ClassNetCache, LifetimeCondition, PropType, PropValue, RepLayout};

#[test]
fn opening_transform_is_a_per_channel_baseline_but_motion_flags_still_travel() {
    let mut cache = NetGuidCache::new();
    let (_, _, arch) = cache.register_class_and_archetype("/Game/Test", "Test_C", Guid::ZERO);
    let guid = cache.assign_dynamic(NetworkGuid::INVALID, "Pawn");
    let mut builder = RepLayout::builder("Pawn");
    builder.add(
        "ReplicatedMovement",
        PropType::RepMovement,
        LifetimeCondition::None,
        None,
    );
    let layout = builder.build();
    let pos = Vec3::new(500.5, 900., -13.);
    let rot = Rotator::new(0., 30., 0.);
    let mut spawn = ActorSpawnHeader::dynamic(guid, arch, pos, rot);
    let vel = Vec3::new(20., 0., 0.);
    spawn.velocity = Some(vel);
    let motion = RepMovement {
        location: pos,
        rotation: rot,
        linear_velocity: vel,
        compressed_rotation: true,
        ..Default::default()
    };
    for (pitch, hq) in [(false, false), (true, false), (false, true)] {
        let mut ch = ActorChannel::new(3, guid, &layout);
        let mut pm = PackageMapClient::new();
        let mut send = |movement| {
            ch.replicate_properties(
                &spawn,
                &layout,
                &[PropValue::RepMovement(movement)],
                Default::default(),
                &mut pm,
                &cache,
            )
            .unwrap()
        };
        let mut live = RepMovement {
            compressed_rotation_pitch: pitch,
            linear_velocity_hq: hq,
            ..motion
        };
        let (first, _) = send(live).unwrap();
        let result = ActorChannel::process_bunch(
            &first,
            guid,
            &layout,
            &ClassNetCache::new("Pawn", 0, vec![]),
            &mut layout.default_values(),
            &mut PackageMapClient::new(),
            &mut NetGuidCache::new(),
        )
        .unwrap();
        assert_eq!(result.spawn.unwrap().velocity, Some(vel));
        assert_eq!(result.blocks.len(), usize::from(pitch || hq));
        assert!(send(live).is_none());
        live.location.x += 0.75;
        live.rotation.yaw += 1.25;
        assert!(send(live).is_none());
        live.location.x += 0.25;
        assert!(
            send(live).is_some(),
            "sub-centimeter moves accumulate against the last send"
        );
        live.rotation.yaw += 1.26;
        assert!(send(live).is_some());
        live.rotation.pitch += 2.0;
        assert_eq!(send(live).is_some(), pitch);
        live.linear_velocity.x += 1.0;
        assert!(send(live).is_some());
    }
}

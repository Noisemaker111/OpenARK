use super::cooked::{Definition, inherited};
use super::*;
use crate::gameplay_world::SavedEngram;
use ue_archive::Writer;
use ue_archive::tagged::{self, Property, Tag};

fn saved_item(world: &mut World, id: u32, floats: Option<&[f32]>) -> SavedEngram {
    let class = "Example_C";
    let oid = world.spawn_actor(class, [0.0; 6]);
    let names = world.names_mut();
    let mut bytes = Writer::default();
    tagged::write(
        &mut bytes,
        &[Property {
            name: names.intern("ItemID1"),
            ty: names.intern("UInt32Property"),
            size: 4,
            index: 0,
            tag: Tag::None,
            value: id.to_le_bytes().to_vec(),
        }],
        names.none_ref(),
    );
    let item_id = Property {
        name: names.intern("ItemId"),
        ty: names.intern("StructProperty"),
        size: bytes.as_slice().len() as i32,
        index: 0,
        tag: Tag::Struct(names.intern("ItemNetID")),
        value: bytes.into_vec(),
    };
    assert!(world.objects_mut().set_property(oid, item_id));
    if let Some(floats) = floats {
        let names = world.names_mut();
        let mut data = Writer::default();
        data.count(usize::from(!floats.is_empty()));
        if !floats.is_empty() {
            let mut numbers = Writer::default();
            numbers.count(floats.len());
            for value in floats {
                numbers.f32(*value);
            }
            tagged::write(
                &mut data,
                &[Property {
                    name: names.intern("CustomDataFloats"),
                    ty: names.intern("ArrayProperty"),
                    size: numbers.as_slice().len() as i32,
                    index: 0,
                    tag: Tag::Array(names.intern("FloatProperty")),
                    value: numbers.into_vec(),
                }],
                names.none_ref(),
            );
        }
        let prop = Property {
            name: names.intern("CustomItemDatas"),
            ty: names.intern("ArrayProperty"),
            size: data.as_slice().len() as i32,
            index: 0,
            tag: Tag::Array(names.intern("StructProperty")),
            value: data.into_vec(),
        };
        assert!(world.objects_mut().set_property(oid, prop));
    }
    SavedEngram {
        class: class.into(),
        id: combine_item_id(id, 0),
        quantity: 1,
        ..Default::default()
    }
}

#[test]
fn only_omission_inherits_the_nearest_cooked_array() {
    let mut net = NetworkRuntime::bind(
        "127.0.0.1",
        0,
        0,
        0,
        false,
        String::new(),
        "Custom data".into(),
        "TheIsland".into(),
        "/Game/Maps/TheIslandSubMaps/TheIsland".into(),
        None,
        10,
        true,
        false,
        &[],
    )
    .unwrap();
    let child = "/Game/Example";
    net.set_class_vpaths(HashMap::from([("example".into(), child.into())]));
    let mut world = World::new();
    let omitted = saved_item(&mut world, 1, None);
    let empty = saved_item(&mut world, 2, Some(&[]));
    let changed = saved_item(&mut world, 3, Some(&[2.5]));
    net.restore_item_fields(&world);
    let defaults = vec![CustomItemData {
        name: Some(name(("ExampleSetting".into(), 3))),
        floats: vec![7.25, 0.0],
        ..Default::default()
    }];
    inherited(&mut net, child.into(), |_, path| match path {
        "/Game/Example" => Some(Definition::Parent("/Game/Base".into())),
        "/Game/Base" => Some(Definition::Set(defaults.clone())),
        _ => panic!("unexpected lookup {path}"),
    });
    let mut records = |recipe| {
        net.build_engram_item_net_info(recipe, None)
            .unwrap()
            .custom_item_data
            .records
    };
    assert_eq!(records(&omitted), defaults);
    assert!(records(&empty).is_empty());
    assert_eq!(
        records(&changed),
        [CustomItemData {
            floats: vec![2.5],
            ..Default::default()
        }]
    );
    let item = ark_gameplay::inventory::PrimalItem::resource(omitted.id, &omitted.class, 1, 1, 1.0);
    assert_eq!(
        net.build_item_net_info(&item, None, 0.0)
            .unwrap()
            .custom_item_data
            .records,
        defaults
    );
    net.a2s.stop();
}

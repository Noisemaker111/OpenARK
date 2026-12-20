use super::summary::{ChunkIds, EngineVersion, Summary};
use super::*;

/// A package shaped like ASE's cooked content (`PrimalGameData_BP.uasset`'s layout), built from parts
/// so the tests need no game files: summary, names, imports, exports, depends, string asset
/// references, an empty asset registry block, export data, and the trailing tag.
fn build(bodies: &[&[u8]], gap: usize) -> Vec<u8> {
    let names: Vec<ArkStr> = ["/Script/CoreUObject", "Class", "Package", "PrimalGameData_BP", "Default__PrimalGameData_BP", "None"].map(ArkStr::new).to_vec();
    let n = |index| NameRef { index, instance: 0 };
    let imports = vec![
        Import { class_package: n(0), class_name: n(2), outer: 0, object_name: n(0) },
        Import { class_package: n(0), class_name: n(1), outer: -1, object_name: n(3) },
    ];
    let exports: Vec<Export> = (0..bodies.len())
        .map(|i| Export {
            class: -2,
            super_index: 0,
            outer: 0,
            object_name: NameRef { index: 4, instance: i as i32 },
            object_flags: 0x0000_0008,
            serial_size: bodies[i].len() as i64,
            serial_offset: 0,
            forced_export: 0,
            not_for_client: 0,
            not_for_server: 0,
            package_guid: [0; 16],
            package_flags: 0,
            not_for_editor_game: 0,
        })
        .collect();
    let summary = Summary {
        legacy_file_version: -3,
        legacy_ue3_version: Some(864),
        file_version_ue4: 405,
        file_version_licensee_ue4: 10,
        custom_versions: vec![],
        total_header_size: 0,
        folder_name: ArkStr::new("None"),
        package_flags: 0x8000_0000,
        name_count: names.len() as i32,
        name_offset: 0,
        export_count: exports.len() as i32,
        export_offset: 0,
        import_count: imports.len() as i32,
        import_offset: 0,
        depends_offset: 0,
        string_asset_refs: Some((1, 0)),
        thumbnail_table_offset: 0,
        guid: [7; 16],
        generations: vec![(exports.len() as i32, names.len() as i32)],
        engine_version: EngineVersion { major: 0, minor: 0, patch: 0, changelist: 0, branch: ArkStr::Empty },
        compression_flags: 0,
        compressed_chunks: vec![],
        package_source: 0x1221,
        package_id: Some(0x1234),
        additional_packages_to_cook: vec![],
        texture_allocations: Some(0),
        asset_registry_data_offset: Some(0),
        bulk_data_start_offset: Some(0),
        world_tile_info_data_offset: Some(0),
        chunk_ids: ChunkIds::Array(vec![]),
    };
    let regions = [Region::Summary, Region::Names, Region::Imports, Region::Exports, Region::Depends, Region::StringAssetRefs, Region::AssetRegistry];
    let p = Package {
        summary,
        names,
        imports,
        exports,
        depends: vec![vec![-1]; bodies.len()],
        string_asset_refs: vec![ArkStr::new("/Game/PrimalEarth/UI/Icons/HUD")],
        asset_registry: vec![],
        world_tile: None,
        regions: regions.iter().map(|r| (0, 0, r.clone())).collect(),
    };
    write_fixture(p, bodies, gap)
}

fn write_fixture(mut p: Package, bodies: &[&[u8]], gap: usize) -> Vec<u8> {
    p.summary.name_count = p.names.len() as i32;
    p.summary.import_count = p.imports.len() as i32;
    p.summary.export_count = p.exports.len() as i32;
    // Region sizes do not depend on the offsets' values, so one sizing pass sets every offset.
    let size = |p: &Package, i: usize| {
        let one = Package { regions: vec![(0, 0, p.regions[i].2.clone())], ..p.clone() };
        one.write_header().len()
    };
    let mut at = 0;
    let mut starts = vec![];
    for i in 0..p.regions.len() {
        starts.push(at);
        at += size(&p, i);
    }
    let header = at + gap;
    let summary = &mut p.summary;
    summary.name_offset = starts[1] as i32;
    summary.import_offset = starts[2] as i32;
    summary.export_offset = starts[3] as i32;
    summary.depends_offset = starts[4] as i32;
    summary.string_asset_refs = Some((1, starts[5] as i32));
    summary.asset_registry_data_offset = Some(starts[6] as i32);
    summary.total_header_size = header as i32;
    let mut data_at = header as i64;
    for (e, body) in p.exports.iter_mut().zip(bodies) {
        e.serial_offset = data_at;
        e.serial_size = body.len() as i64;
        data_at += body.len() as i64;
    }
    summary.bulk_data_start_offset = Some(data_at);
    let mut b = p.write_header();
    b.extend(std::iter::repeat_n(0xAB, gap));
    for body in bodies {
        b.extend_from_slice(body);
    }
    b.extend_from_slice(&summary::PACKAGE_FILE_TAG.to_le_bytes());
    b
}

#[test]
fn world_settings_and_level_classes_require_the_cooked_outer_chain() {
    const MAP_PACKAGE: &str = "/Game/Maps/TestMap";
    const ACTOR: &str = "/Game/Maps/TestMap.TestMap:PersistentLevel.SettingsFromActorArray";
    let mut p = Package::read(&build(&[&[][..]; 5], 0)).unwrap();
    let mut name = |s| {
        let index = p.names.len() as i32;
        p.names.push(ArkStr::new(s));
        NameRef { index, instance: 0 }
    };
    let script = name("/Script/Engine");
    let core = NameRef { index: 0, instance: 0 };
    let class = NameRef { index: 1, instance: 0 };
    let package = NameRef { index: 2, instance: 0 };
    p.imports = vec![Import { class_package: core, class_name: package, outer: 0, object_name: script }];
    for s in ["World", "Level", "WorldSettings"] {
        p.imports.push(Import { class_package: core, class_name: class, outer: -1, object_name: name(s) });
    }
    for (e, (class, outer, s)) in p.exports.iter_mut().zip([
        (-2, 0, "TestMap"), (-3, 1, "PersistentLevel"), (-4, 2, "OtherSettings"),
        (-4, 2, "SettingsFromActorArray"), (-4, 3, "SettingsFromActorArray"),
    ]) {
        e.object_flags = 0;
        (e.class, e.outer, e.object_name) = (class, outer, name(s));
    }
    let mut object = ue_archive::Writer::default();
    object.name(NameRef { index: 5, instance: 0 }); // None
    object.i32(0); // No object GUID.
    let object = object.into_vec();
    let mut level = ue_archive::Writer::default();
    level.bytes(&object);
    for word in [0, 2, 4, 3] { // Model, actor count, actors in level order.
        level.i32(word);
    }
    let level = level.into_vec();
    let bytes = write_fixture(p, &[&object, &level, &object, &object, &object], 0);
    let actor = crate::level::world_settings_export(&mut std::io::Cursor::new(&bytes), MAP_PACKAGE).unwrap();
    assert_eq!(actor.path, ACTOR);
    assert_eq!(actor.class_path, "/Script/Engine.WorldSettings");
    assert_eq!(actor.package_guid, [7; 16]);

    let dir = std::env::temp_dir().join(format!("arkpkg-level-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("maps")).unwrap();
    std::fs::write(dir.join("maps/testmap.umap"), bytes).unwrap();
    let mut resolver = crate::level::LevelClasses::new(&dir, None);
    let wrong_guid = resolver.class_for(ACTOR, [8; 16]).map(str::to_owned);
    let nested = resolver.class_for("/Game/Maps/TestMap.TestMap.PersistentLevel.OtherSettings.SettingsFromActorArray", [7; 16]).map(str::to_owned);
    let wrong_world = resolver.class_for("/Game/Maps/TestMap.OtherWorld.PersistentLevel.SettingsFromActorArray", [7; 16]).map(str::to_owned);
    let exact = resolver.class_for(ACTOR, [7; 16]).map(str::to_owned);
    std::fs::remove_file(dir.join("maps/testmap.umap")).unwrap();
    std::fs::remove_dir(dir.join("maps")).unwrap();
    std::fs::remove_dir(dir).unwrap();
    assert_eq!(wrong_guid, None);
    assert_eq!(nested, None);
    assert_eq!(wrong_world, None);
    assert_eq!(exact.as_deref(), Some("WorldSettings"));
}

#[test]
fn header_round_trips_byte_for_byte() {
    let b = build(&[b"\x05\0\0\0\0\0\0\0props", b"\x05\0\0\0\0\0\0\0cdo"], 0);
    let p = Package::read(&b).unwrap();
    assert_eq!(p.names.len(), 6);
    assert_eq!(p.exports.len(), 2);
    assert_eq!(p.summary.package_id, Some(0x1234));
    assert_eq!(p.name(p.exports[1].object_name), "Default__PrimalGameData_BP_0");
    assert_eq!(p.class_of(&p.exports[0]), "PrimalGameData_BP");
    let c = p.check(&b);
    assert!(c.ok(), "{c:?}");
    assert_eq!(p.write_header(), b[..p.summary.total_header_size as usize]);
    assert_eq!(p.regions.iter().map(|r| &r.2).collect::<Vec<_>>().len(), 7, "no gaps");
}

#[test]
fn unaccounted_header_bytes_fail_the_check() {
    let b = build(&[b"body"], 3);
    let p = Package::read(&b).unwrap();
    let c = p.check(&b);
    assert_eq!(c.gap_bytes, 3);
    assert!(!c.ok());
    // The gap is kept, so the header still writes back identically: the failure is the gap itself.
    assert_eq!(c.first_diff, None);
}

#[test]
fn exports_must_tile_the_data_region() {
    let mut b = build(&[b"aaaa", b"bbbb"], 0);
    let mut p = Package::read(&b).unwrap();
    p.exports[1].serial_offset += 1;
    // SerialOffset sits 32 bytes into an export entry (3 indices, name, flags, SerialSize).
    let at = p.summary.export_offset as usize + 76 + 32;
    b[at..at + 8].copy_from_slice(&p.exports[1].serial_offset.to_le_bytes());
    let p = Package::read(&b).unwrap();
    let c = p.check(&b);
    assert!(c.tiling.as_deref().unwrap_or("").contains("starts at"), "{c:?}");
    assert!(!c.ok());
}

#[test]
fn refuses_what_it_does_not_decode() {
    assert!(Package::read(b"not a package at all").is_err());
    let mut b = build(&[b"x"], 0);
    b[4..8].copy_from_slice(&(-1i32).to_le_bytes());
    assert!(Package::read(&b).unwrap_err().contains("legacy file version"));
}

/// The stock content itself, when samples were pulled into target/pkg-samples (never in git):
/// `openark vps pull <Content/...uasset> target/pkg-samples/<name>`.
#[test]
fn stock_samples_round_trip_when_present() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/pkg-samples");
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    for f in rd.flatten() {
        let b = std::fs::read(f.path()).unwrap();
        let p = Package::read(&b).unwrap_or_else(|e| panic!("{}: {e}", f.path().display()));
        let c = p.check(&b);
        assert!(c.ok(), "{}: {c:?}", f.path().display());
    }
}

mod props {
    use super::*;
    use crate::props::{raw_len, Tag, Value, RF_CLASS_DEFAULT_OBJECT};
    use ue_archive::{tagged, Writer};

    const NAMES: &[&str] = &[
        "Health", "IntProperty", "FloatProperty", "bAlive", "BoolProperty", "Kind", "ByteProperty", "EKind", "EKind::Big", "Tag", "NameProperty",
        "Title", "StrProperty", "Owner", "ObjectProperty", "Lazy", "LazyObjectProperty", "Icon", "AssetObjectProperty", "OnHit", "DelegateProperty",
        "OnDied", "MulticastDelegateProperty", "Loc", "StructProperty", "Vector", "Stats", "DinoStats", "Ints", "ArrayProperty", "Flags", "Kinds",
        "Entries", "Points", "Label", "TextProperty", "Mask", "UInt32Property", "Mass", "DoubleProperty", "Handler",
    ];

    fn pkg() -> Package {
        let mut p = Package::read(&build(&[b"x"], 0)).unwrap();
        p.names.extend(NAMES.iter().map(|s| ArkStr::new(s)));
        p
    }

    fn n(p: &Package, s: &str) -> NameRef {
        NameRef { index: p.names.iter().position(|x| x.is_ascii(s)).unwrap_or_else(|| panic!("{s}")) as i32, instance: 0 }
    }

    fn prop(w: &mut Writer, p: &Package, name: &str, ty: &str, tag: Tag, value: &[u8]) {
        tagged::write_tag(w, n(p, name), n(p, ty), value.len() as i32, 0, tag);
        w.bytes(value);
    }

    fn le(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    /// One object with a property of every kind 4.5 tags, then the GUID and the class's own data.
    #[test]
    fn every_value_kind_decodes_and_writes_back_byte_for_byte() {
        let p = pkg();
        let none = n(&p, "None");
        let mut nested = Writer::default();
        prop(&mut nested, &p, "Health", "IntProperty", Tag::None, &7i32.to_le_bytes());
        nested.name(none);
        let nested = nested.into_vec();
        let name = |s: &str| [n(&p, s).index.to_le_bytes(), 0i32.to_le_bytes()].concat();
        let mut w = Writer::default();
        prop(&mut w, &p, "Health", "IntProperty", Tag::None, &(-3i32).to_le_bytes());
        prop(&mut w, &p, "Health", "FloatProperty", Tag::None, &f32::NAN.to_bits().to_le_bytes());
        prop(&mut w, &p, "bAlive", "BoolProperty", Tag::Bool(1), &[]);
        prop(&mut w, &p, "Kind", "ByteProperty", Tag::Byte(none), &[9]);
        prop(&mut w, &p, "Kind", "ByteProperty", Tag::Byte(n(&p, "EKind")), &name("EKind::Big"));
        prop(&mut w, &p, "Tag", "NameProperty", Tag::None, &name("Vector"));
        prop(&mut w, &p, "Title", "StrProperty", Tag::None, &le(&[&4i32.to_le_bytes(), b"Rex\0"]));
        prop(&mut w, &p, "Owner", "ObjectProperty", Tag::None, &(-1i32).to_le_bytes());
        prop(&mut w, &p, "Lazy", "LazyObjectProperty", Tag::None, &[5; 16]);
        prop(&mut w, &p, "Icon", "AssetObjectProperty", Tag::None, &le(&[&3i32.to_le_bytes(), b"/G\0"]));
        prop(&mut w, &p, "OnHit", "DelegateProperty", Tag::None, &le(&[&1i32.to_le_bytes(), &name("Handler")]));
        prop(&mut w, &p, "OnDied", "MulticastDelegateProperty", Tag::None, &le(&[&1i32.to_le_bytes(), &2i32.to_le_bytes(), &name("Handler")]));
        prop(&mut w, &p, "Loc", "StructProperty", Tag::Struct(n(&p, "Vector")), &[1; 12]);
        prop(&mut w, &p, "Stats", "StructProperty", Tag::Struct(n(&p, "DinoStats")), &nested);
        prop(&mut w, &p, "Ints", "ArrayProperty", Tag::Array(n(&p, "IntProperty")), &le(&[&2i32.to_le_bytes(), &1i32.to_le_bytes(), &2i32.to_le_bytes()]));
        prop(&mut w, &p, "Flags", "ArrayProperty", Tag::Array(n(&p, "BoolProperty")), &le(&[&3i32.to_le_bytes(), &[1, 0, 1]]));
        prop(&mut w, &p, "Kinds", "ArrayProperty", Tag::Array(n(&p, "ByteProperty")), &le(&[&1i32.to_le_bytes(), &name("EKind::Big")]));
        prop(&mut w, &p, "Entries", "ArrayProperty", Tag::Array(n(&p, "StructProperty")), &le(&[&2i32.to_le_bytes(), &nested, &nested]));
        prop(&mut w, &p, "Points", "ArrayProperty", Tag::Array(n(&p, "StructProperty")), &le(&[&2i32.to_le_bytes(), &[3; 24]]));
        prop(&mut w, &p, "Label", "TextProperty", Tag::None, &[0, 0, 0, 0, 0xff, 0, 0, 0, 0]);
        prop(&mut w, &p, "Mask", "UInt32Property", Tag::None, &u32::MAX.to_le_bytes());
        prop(&mut w, &p, "Mass", "DoubleProperty", Tag::None, &2.5f64.to_le_bytes());
        w.name(none);
        w.u32(1);
        w.bytes(&[0xee; 16]);
        w.bytes(b"TAIL");
        let data = w.into_vec();

        let body = p.read_body(&data, -2, 0).unwrap();
        assert_eq!(body.guid, Some((1, Some([0xee; 16]))));
        assert_eq!(body.native, b"TAIL");
        let v: Vec<&Value> = body.props.as_ref().unwrap().props.iter().map(|x| &x.value).collect();
        assert_eq!(v.len(), 22);
        assert_eq!(*v[0], Value::I32(-3));
        assert_eq!(*v[1], Value::F32(f32::NAN.to_bits()));
        assert_eq!(*v[2], Value::Bool);
        assert_eq!(*v[3], Value::Byte(9));
        assert_eq!(*v[4], Value::Enum(n(&p, "EKind::Big")));
        assert_eq!(*v[5], Value::Name(n(&p, "Vector")));
        assert_eq!(*v[6], Value::Str(ArkStr::new("Rex")));
        assert_eq!(*v[7], Value::Object(-1));
        assert_eq!(*v[8], Value::Lazy([5; 16]));
        assert_eq!(*v[9], Value::Asset(ArkStr::new("/G")));
        assert_eq!(*v[10], Value::Delegate(1, n(&p, "Handler")));
        assert_eq!(*v[11], Value::Multicast(vec![(2, n(&p, "Handler"))]));
        assert_eq!(*v[12], Value::Binary(vec![1; 12]));
        assert!(matches!(v[13], Value::Struct(s) if s.props.len() == 1 && s.props[0].value == Value::I32(7)));
        assert_eq!(*v[14], Value::Array(vec![Value::I32(1), Value::I32(2)]));
        assert_eq!(*v[15], Value::Array(vec![Value::BoolItem(1), Value::BoolItem(0), Value::BoolItem(1)]));
        assert_eq!(*v[16], Value::Array(vec![Value::Enum(n(&p, "EKind::Big"))]));
        assert!(matches!(v[17], Value::Array(items) if items.len() == 2 && matches!(items[0], Value::Struct(_))));
        // 4.5 tags do not name a struct array's element type: equal-size elements stay raw, one each.
        assert_eq!(*v[18], Value::Array(vec![Value::Raw(vec![3; 12]), Value::Raw(vec![3; 12])]));
        assert_eq!(*v[19], Value::Raw(vec![0, 0, 0, 0, 0xff, 0, 0, 0, 0]));
        assert_eq!(*v[20], Value::U32(u32::MAX));
        assert_eq!(*v[21], Value::F64(2.5f64.to_bits()));
        let raw: usize = v.iter().map(|x| raw_len(x)).sum();
        assert_eq!(raw, 24 + 9);
        assert_eq!(p.write_body(&body), data);
    }

    #[test]
    fn class_default_objects_hold_properties_only_and_uclass_exports_none() {
        let p = pkg();
        let mut w = Writer::default();
        prop(&mut w, &p, "Health", "FloatProperty", Tag::None, &1f32.to_le_bytes());
        w.name(n(&p, "None"));
        let cdo = w.into_vec();
        let body = p.read_body(&cdo, -2, RF_CLASS_DEFAULT_OBJECT | 0x1).unwrap();
        assert_eq!((body.guid, body.native.len()), (None, 0));
        assert_eq!(p.write_body(&body), cdo);
        // Read as an ordinary object, the same bytes have no room for the GUID flag.
        assert!(p.read_body(&cdo, -2, 0).unwrap_err().contains("GUID flag"));
        let class = [0u32.to_le_bytes().as_slice(), b"class data"].concat();
        let body = p.read_body(&class, 0, 0).unwrap();
        assert_eq!((body.props.is_none(), body.guid, body.native), (true, Some((0, None)), b"class data".as_slice()));
    }

    #[test]
    fn values_that_do_not_fit_their_type_stay_raw_and_none_ends_at_any_number() {
        let p = pkg();
        let mut w = Writer::default();
        prop(&mut w, &p, "Health", "IntProperty", Tag::None, &[1, 2, 3, 4, 5]);
        prop(&mut w, &p, "Loc", "StructProperty", Tag::Struct(n(&p, "Vector")), &[0; 11]);
        // `FLinkerLoad` loads any name whose text is None as NAME_None, dropping the number.
        w.name(NameRef { index: n(&p, "None").index, instance: 7 });
        w.u32(0);
        let data = w.into_vec();
        let body = p.read_body(&data, -2, 0).unwrap();
        let s = body.props.as_ref().unwrap();
        assert_eq!(s.props[0].value, Value::Raw(vec![1, 2, 3, 4, 5]));
        assert_eq!(s.props[1].value, Value::Raw(vec![0; 11]));
        assert_eq!(s.end.instance, 7);
        assert_eq!(p.write_body(&body), data);
    }

    /// Every export of the pulled stock samples written back from its decoded properties.
    #[test]
    fn stock_sample_exports_write_back_from_decoded_properties_when_present() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/pkg-samples");
        let Ok(rd) = std::fs::read_dir(&dir) else { return };
        for f in rd.flatten() {
            let b = std::fs::read(f.path()).unwrap();
            let p = Package::read(&b).unwrap();
            for e in &p.exports {
                let (_, c) = p.check_body(&b, e).unwrap_or_else(|err| panic!("{} {}: {err}", f.path().display(), p.name(e.object_name)));
                assert_eq!(c.first_diff, None, "{} {}", f.path().display(), p.name(e.object_name));
            }
        }
    }
}

mod fields {
    use super::*;
    use crate::fields::{read_field, write_field, Extra, Field, Layout, PropertyExtra, FUNC_NET};
    use crate::script::count_tokens;
    use ue_archive::Writer;

    /// Bytecode written with each operand's on-disk and in-memory size spelled out (objects 4 and
    /// 8, names 8 and 12, everything else the same), independent of the reader's token table.
    #[derive(Default)]
    struct Code {
        disk: Vec<u8>,
        mem: usize,
    }

    impl Code {
        fn tok(&mut self, t: u8) -> &mut Self {
            self.raw(&[t])
        }
        fn obj(&mut self, i: i32) -> &mut Self {
            self.disk.extend(i.to_le_bytes());
            self.mem += 8;
            self
        }
        fn name(&mut self, n: NameRef) -> &mut Self {
            self.disk.extend(n.index.to_le_bytes());
            self.disk.extend(n.instance.to_le_bytes());
            self.mem += 12;
            self
        }
        fn raw(&mut self, b: &[u8]) -> &mut Self {
            self.disk.extend_from_slice(b);
            self.mem += b.len();
            self
        }
        /// `UStruct`'s part: next, super, children, then both sizes and the tokens.
        fn as_struct(&self, w: &mut Writer, mem: usize) {
            for v in [0, -1, 3] {
                w.i32(v);
            }
            w.i32(mem as i32);
            w.count(self.disk.len());
            w.bytes(&self.disk);
        }
    }

    const NAME: NameRef = NameRef { index: 5, instance: 2 };

    /// Every operand kind the table has, nested the way the compiler nests them.
    fn every_operand_kind() -> Code {
        let mut c = Code::default();
        c.tok(0x0f).tok(0x00).obj(-3).tok(0x1d).raw(&7i32.to_le_bytes()); // Let(local, IntConst)
        c.tok(0x1b).name(NAME).tok(0x1f).raw(b"hi\0").tok(0x34).raw(&[0xe9, 0, 0, 0]).tok(0x23).raw(&[0; 12]).tok(0x16); // VirtualFunction(..)
        c.tok(0x19).tok(0x17).raw(&9u32.to_le_bytes()).obj(0).raw(&[1]).tok(0x1c).obj(-2).tok(0x26).tok(0x16); // Context(Self, .., FinalFunction(IntOne))
        c.tok(0x07).raw(&40u32.to_le_bytes()).tok(0x27).tok(0x09).raw(&12u16.to_le_bytes()).raw(&[0]).tok(0x28); // JumpIfNot(True), Assert(False)
        c.tok(0x2f).obj(-1).raw(&4u32.to_le_bytes()).tok(0x1e).raw(&1f32.to_le_bytes()).tok(0x30); // StructConst(FloatConst)
        c.tok(0x31).tok(0x00).obj(1).tok(0x25).tok(0x32); // SetArray(local, IntZero)
        c.tok(0x2b).raw(&[0; 40]).tok(0x38).raw(&[0x46]).tok(0x2a).tok(0x61).name(NAME).tok(0x17).tok(0x2a); // TransformConst, PrimitiveCast, BindDelegate
        c.tok(0x29).tok(0x1f).raw(b"a\0").tok(0x1f).raw(b"\0").tok(0x1f).raw(b"\0"); // TextConst
        c.tok(0x64).raw(&[7; 8]).tok(0x65).tok(0x17).tok(0x17).tok(0x50).tok(0x04).tok(0x0b).tok(0x53); // ARK 0x64, 0x65, Breakpoint, Return(Nothing), EndOfScript
        c
    }

    fn round_trip(data: &[u8], layout: Layout) -> Field {
        let f = read_field(data, layout).unwrap_or_else(|e| panic!("{layout:?}: {e}"));
        let mut w = Writer::default();
        write_field(&mut w, &f);
        assert_eq!(w.as_slice(), data, "{layout:?} written back");
        f
    }

    #[test]
    fn a_function_script_decodes_to_tokens_with_both_stored_sizes_and_writes_back() {
        let c = every_operand_kind();
        let mut w = Writer::default();
        c.as_struct(&mut w, c.mem);
        w.u32(FUNC_NET | 0x1);
        w.u16(0x30);
        let data = w.into_vec();
        let f = round_trip(&data, Layout::Function);
        let Field::Function { st, flags, rep_offset } = &f else { panic!("{f:?}") };
        assert_eq!((st.next, st.super_struct, st.children, *flags, *rep_offset), (0, -1, 3, FUNC_NET | 0x1, Some(0x30)));
        assert_eq!((st.script.memory_size as usize, st.script.exprs.len()), (c.mem, 16));
        let mut counts = [0u64; 256];
        count_tokens(&st.script.exprs, &mut counts);
        assert_eq!((counts[0x17], counts[0x1f], counts[0x16], counts[0x00]), (4, 4, 2, 2));
        assert_eq!(counts.iter().sum::<u64>(), 42);
    }

    #[test]
    fn scripts_whose_tokens_do_not_add_up_to_both_stored_sizes_are_refused() {
        let c = every_operand_kind();
        for (mem, disk_delta) in [(c.mem - 1, 0), (c.mem + 1, 0), (c.mem, 1)] {
            let mut w = Writer::default();
            for v in [0, -1, 3] {
                w.i32(v);
            }
            w.i32(mem as i32);
            w.count(c.disk.len() + disk_delta);
            w.bytes(&c.disk);
            w.u32(0);
            let err = read_field(w.as_slice(), Layout::Function).unwrap_err();
            assert!(err.contains("add up to") || err.contains("past the end") || err.contains("bytecode"), "{mem} {disk_delta}: {err}");
        }
    }

    #[test]
    fn class_struct_enum_and_property_layouts_round_trip_and_use_every_byte() {
        let empty = Code::default();
        let mut w = Writer::default();
        empty.as_struct(&mut w, 0);
        w.count(2);
        for (n, f) in [(NAME, 4), (NameRef { index: 1, instance: 0 }, 5)] {
            w.name(n);
            w.i32(f);
        }
        for v in [0x0020_0000u32, 0xffff_fffe] {
            w.u32(v); // ClassFlags, then ClassWithin (an import)
        }
        w.name(NAME); // ClassConfigName
        w.i32(0); // ClassGeneratedBy
        w.count(1);
        for v in [-7i32, 0x40, 1] {
            w.i32(v); // interface class, pointer offset, implemented by K2
        }
        w.u32(0);
        w.name(NameRef { index: 0, instance: 0 });
        w.u32(1); // bCooked
        w.i32(9); // the class default object
        let class = w.into_vec();
        let Field::Class(c) = round_trip(&class, Layout::Class) else { panic!() };
        assert_eq!((c.func_map.len(), c.interfaces[0].pointer_offset, c.cooked, c.default_object), (2, 0x40, 1, 9));

        let mut w = Writer::default();
        empty.as_struct(&mut w, 0);
        w.u32(0x201);
        assert!(matches!(round_trip(w.as_slice(), Layout::ScriptStruct), Field::ScriptStruct { flags: 0x201, .. }));

        let mut w = Writer::default();
        w.i32(0);
        w.count(2);
        w.name(NAME);
        w.name(NameRef { index: 1, instance: 0 });
        w.u8(1);
        assert!(matches!(round_trip(w.as_slice(), Layout::Enum), Field::Enum { ref names, cpp_form: 1, .. } if names.len() == 2));

        for (extra, tail, want) in [
            (Extra::None, vec![], PropertyExtra::None),
            (Extra::Bool, vec![1, 1], PropertyExtra::Bool { size: 1, native: 1 }),
            (Extra::Object, (-4i32).to_le_bytes().to_vec(), PropertyExtra::Object(-4)),
            (Extra::Class, [(-4i32).to_le_bytes(), (-5i32).to_le_bytes()].concat(), PropertyExtra::Class(-4, -5)),
        ] {
            let mut w = Writer::default();
            w.i32(6);
            w.i32(1);
            w.u64(0x0018_0000_0000_0005);
            w.name(NAME);
            w.bytes(&tail);
            let f = round_trip(w.as_slice(), Layout::Property(extra));
            assert!(matches!(f, Field::Property { next: 6, array_dim: 1, extra, .. } if extra == want), "{f:?}");
            w.u8(0);
            assert!(read_field(w.as_slice(), Layout::Property(extra)).unwrap_err().contains("1 bytes after"));
        }
    }

    /// Layouts come from native classes only: an import named `Function` from a content package
    /// is someone's Blueprint, not `UFunction`.
    #[test]
    fn the_layout_follows_native_class_imports_and_old_packages_are_refused() {
        let mut p = Package::read(&build(&[b"x"], 0)).unwrap();
        let base = p.names.len() as i32;
        p.names.extend(["Function", "IntProperty", "/Game/Mods/Thing"].map(ArkStr::new));
        let n = |i: i32| NameRef { index: base + i, instance: 0 };
        let class = NameRef { index: 1, instance: 0 };
        p.imports.push(Import { class_package: n(0), class_name: class, outer: -1, object_name: n(0) }); // -3
        p.imports.push(Import { class_package: n(0), class_name: class, outer: -1, object_name: n(1) }); // -4
        p.imports.push(Import { class_package: n(0), class_name: NameRef { index: 2, instance: 0 }, outer: 0, object_name: n(2) }); // -5
        p.imports.push(Import { class_package: n(0), class_name: class, outer: -5, object_name: n(0) }); // -6
        let with = |class| Export { class, ..p.exports[0].clone() };
        let got: Vec<_> = [-3, -4, -6, -2, 0, 1].iter().map(|&c| p.layout(&with(c))).collect();
        assert_eq!(got, [Some(Layout::Function), Some(Layout::Property(Extra::None)), None, None, Some(Layout::Class), None]);
        p.summary.file_version_ue4 = 399;
        assert!(p.check_field(&[], Layout::Enum).unwrap_err().contains("not decoded"));
    }

    /// Every class-definition export of the pulled stock samples, when present.
    #[test]
    fn stock_sample_fields_write_back_when_present() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/pkg-samples");
        let Ok(rd) = std::fs::read_dir(&dir) else { return };
        for f in rd.flatten() {
            let b = std::fs::read(f.path()).unwrap();
            let p = Package::read(&b).unwrap();
            for e in &p.exports {
                let Some(layout) = p.layout(e) else { continue };
                let (body, _) = p.check_body(&b, e).unwrap();
                let (_, diff) = p.check_field(body.native, layout).unwrap_or_else(|err| panic!("{} {}: {err}", f.path().display(), p.name(e.object_name)));
                assert_eq!(diff, None, "{} {}", f.path().display(), p.name(e.object_name));
            }
        }
    }
}

mod defaults {
    use super::*;
    use crate::defaults::{check, Diff, Unloaded};
    use crate::props::{Tag, RF_CLASS_DEFAULT_OBJECT};
    use ark_contracts::class_defaults::{Object, Value as SV, CPF_ZERO_ON_DEDICATED_LOAD};
    use ue_archive::{tagged, Writer};

    /// A default object of every value kind the dump compares, flattened into the dump's form and
    /// checked against a server's values: equal ones count, a different float, a missing array
    /// element and an object path in another case are told apart.
    #[test]
    fn default_object_values_check_against_the_server_dump() {
        let mut p = Package::read(&build(&[b"x"], 0)).unwrap();
        let base = p.names.len() as i32;
        let words = ["Health", "IntProperty", "Speed", "FloatProperty", "bAlive", "BoolProperty", "Kind", "ByteProperty", "EKind", "EKind::Big", "Owner", "ObjectProperty", "Loc", "StructProperty", "Vector", "Ints", "ArrayProperty", "Label", "TextProperty", "Title", "StrProperty"];
        p.names.extend(words.map(ArkStr::new));
        let n = |s: &str| NameRef { index: base + words.iter().position(|w| *w == s).unwrap() as i32, instance: 0 };
        let none = NameRef { index: 5, instance: 0 };
        let mut w = Writer::default();
        let mut prop = |name: &str, ty: &str, tag: Tag, v: &[u8]| {
            tagged::write_tag(&mut w, n(name), n(ty), v.len() as i32, 0, tag);
            w.bytes(v);
        };
        prop("Health", "IntProperty", Tag::None, &7i32.to_le_bytes());
        prop("Speed", "FloatProperty", Tag::None, &2.5f32.to_le_bytes());
        prop("bAlive", "BoolProperty", Tag::Bool(1), &[]);
        prop("Kind", "ByteProperty", Tag::Byte(n("EKind")), &[n("EKind::Big").index.to_le_bytes(), 0i32.to_le_bytes()].concat());
        prop("Owner", "ObjectProperty", Tag::None, &(-2i32).to_le_bytes());
        prop("Loc", "StructProperty", Tag::Struct(n("Vector")), &[1f32.to_le_bytes(), 2f32.to_le_bytes(), 3f32.to_le_bytes()].concat());
        prop("Ints", "ArrayProperty", Tag::Array(n("IntProperty")), &[2i32.to_le_bytes(), 5i32.to_le_bytes(), (-1i32).to_le_bytes()].concat());
        prop("Label", "TextProperty", Tag::None, &[0, 0, 0, 0, 0xff]);
        prop("Title", "StrProperty", Tag::None, &[&4i32.to_le_bytes()[..], b"R\"x\0"].concat());
        w.name(none);
        let data = w.into_vec();
        let body = p.read_body(&data, -2, RF_CLASS_DEFAULT_OBJECT).unwrap();
        let mut flat = Vec::new();
        p.flatten(body.props.as_ref().unwrap(), "/Game/Dinos/Rex", "", &mut flat);
        let s = |k: &str, v: &str| (k.to_string(), v.to_string());
        assert_eq!(
            flat,
            [
                s("Health", "7"),
                s("Speed", "0x40200000"),
                s("bAlive", "true"),
                s("Kind", "EKind::Big"),
                s("Owner", "/Script/CoreUObject.PrimalGameData_BP"),
                s("Loc", "bin=0000803f0000004000004040"),
                s("Ints", "n=2"),
                s("Ints[0]", "5"),
                s("Ints[1]", "-1"),
                s("Label", "?"),
                s("Title", "\"R\\\"x\""),
            ]
        );
        assert_eq!(p.path_of(1, "/Game/Dinos/Rex"), "/Game/Dinos/Rex.Default__PrimalGameData_BP");
        assert_eq!(p.path_of(0, "/Game/Dinos/Rex"), "None");

        let v = |key: &str, kind: &str, value: &str| SV { key: key.into(), kind: kind.into(), flags: 0, value: value.into() };
        let server = Object {
            path: "/Game/Dinos/Rex.Default__PrimalGameData_BP".into(),
            values: vec![
                v("Speed", "FloatProperty", "0x40400000"),
                v("bAlive", "BoolProperty", "true"),
                v("Kind", "ByteProperty", "ekind::big"),
                v("Owner", "ObjectProperty", "/script/coreuobject.PrimalGameData_BP"),
                v("Loc", "StructProperty", "struct Vector bin=0000803f0000004000004040"),
                v("Loc.X", "FloatProperty", "0x3f800000"),
                v("Ints", "ArrayProperty", "n=1"),
                v("Ints[0]", "IntProperty", "5"),
                v("Label", "TextProperty", "?"),
                v("Title", "StrProperty", "\"R\\\"x\""),
                v("Mass", "FloatProperty", "0x3f800000"),
            ],
        };
        let c = check(&flat, &server, &mut |_| None);
        assert_eq!((c.identical, c.skipped, c.zeroed), (6, 1, 0)); // bAlive, Kind, Owner, Loc, Ints[0], Title; Label not compared
        let d = |key: &str, package: &str, server: &str, kind: &str| Diff { key: key.into(), package: package.into(), server: server.into(), kind: kind.into(), flags: 0 };
        assert_eq!(
            c.differ,
            vec![
                d("Speed", "0x40200000", "0x40400000", "FloatProperty"),
                d("Ints", "n=2", "n=1", "ArrayProperty"),
                d("Ints[1]", "-1", "<none>", ""),
            ]
        );
        // The server writes every property the request names, so Health is one its class lacks.
        assert_eq!(c.not_on_server, vec!["Health".to_string()]);
        assert_eq!(c.server_only, vec![("Mass".to_string(), "FloatProperty".to_string(), 0)]);
    }

    /// Strings the dedicated server empties on load count apart from differences; a struct member
    /// the server's struct lacks is one its loader skips; keys match without case; the elements of
    /// a static array the package sets one element of are not server-only.
    #[test]
    fn emptied_strings_and_missing_struct_members_are_told_apart() {
        let s = |k: &str, v: &str| (k.to_string(), v.to_string());
        let flat = vec![s("Desc", "struct"), s("desc.Name", "\"Rex\""), s("Desc.Hud", "\"Bitten!\""), s("Desc.Gone", "1"), s("Desc.Align", "None"), s("Note", "\"\""), s("Tag", "\"x\""), s("Max#1", "5")];
        let v = |key: &str, kind: &str, flags: u64, value: &str| SV { key: key.into(), kind: kind.into(), flags, value: value.into() };
        let zero = CPF_ZERO_ON_DEDICATED_LOAD;
        let server = Object {
            path: "/Game/Buffs/Bite.Default__Bite_C".into(),
            values: vec![
                v("Desc", "StructProperty", 0, "struct BuffDescription"),
                v("Desc.Name", "StrProperty", 0, "\"Rex\""),
                v("Desc.Hud", "StrProperty", zero, "\"\""),
                v("Desc.Align", "ByteProperty", 0, "EAlign::EAlign_MAX"),
                v("Note", "StrProperty", zero, "\"\""),
                v("Tag", "StrProperty", 0, "\"\""),
                v("Max", "IntProperty", 0, "0"),
                v("Max#1", "IntProperty", 0, "5"),
                v("Max#2", "IntProperty", 0, "0"),
            ],
        };
        let c = check(&flat, &server, &mut |_| None);
        assert_eq!((c.identical, c.zeroed, c.enum_max), (3, 1, 1)); // desc.Name, Note, Max#1; Desc.Hud emptied; Desc.Align None -> _MAX
        assert_eq!(c.not_on_server, vec!["Desc.Gone".to_string()]);
        assert_eq!(c.differ, vec![Diff { key: "Tag".into(), package: "\"x\"".into(), server: "\"\"".into(), kind: "StrProperty".into(), flags: 0 }]);
        assert!(c.server_only.is_empty());
    }

    /// A structure the server makes start dormant, and references the server holds as `None`:
    /// counted with the reason the resolver gives, a reference it says should load still differs.
    #[test]
    fn dormant_actors_and_unloaded_references_count_apart() {
        let s = |k: &str, v: &str| (k.to_string(), v.to_string());
        let flat = vec![s("NetDormancy", "DORM_Awake"), s("ItemIcon", "/Game/UI/ICon/Pumpkin.Pumpkin"), s("Mesh", "/Game/Meshes/Rex.Rex")];
        let v = |key: &str, kind: &str, value: &str| SV { key: key.into(), kind: kind.into(), flags: 0, value: value.into() };
        let server = Object {
            path: "/Game/Structures/Switch.Default__Switch_C".into(),
            values: vec![v("NetDormancy", "ByteProperty", "DORM_DormantAll"), v("ItemIcon", "ObjectProperty", "None"), v("Mesh", "ObjectProperty", "None")],
        };
        let mut asked = Vec::new();
        let c = check(&flat, &server, &mut |p| {
            asked.push(p.to_string());
            p.contains("ICon").then_some(Unloaded::CASE_DIFFERS)
        });
        assert_eq!(c.dormant, 1);
        assert_eq!(c.unloaded, vec![("ItemIcon".to_string(), Unloaded::CASE_DIFFERS)]);
        assert_eq!(c.differ.len(), 1);
        assert_eq!(c.differ[0].key, "Mesh");
        assert_eq!(asked, ["/Game/UI/ICon/Pumpkin.Pumpkin", "/Game/Meshes/Rex.Rex"]);
    }

    /// Why a referenced object does not load: its package file's case, no package, no export, an
    /// export marked not for server; script objects and loadable exports load.
    #[test]
    fn unloaded_says_why_from_the_files() {
        let dir = std::env::temp_dir().join(format!("arkpkg-unloaded-{}", std::process::id()));
        let icons = dir.join("PrimalEarth").join("Icon");
        std::fs::create_dir_all(&icons).unwrap();
        let b = build(&[b"x", b"y"], 0);
        let mut p = Package::read(&b).unwrap();
        p.exports[1].not_for_server = 1;
        let head = p.write_header();
        std::fs::write(icons.join("HUD.uasset"), [&head[..], &b[head.len()..]].concat()).unwrap();
        // The exports' class is /Script/CoreUObject.PrimalGameData_BP.
        assert_eq!(p.path_of(p.exports[0].class, ""), "/Script/CoreUObject.PrimalGameData_BP");
        let mut u = Unloaded::new(&dir, &["/Script/CoreUObject.PrimalGameData_BP".into()]);
        assert_eq!(u.why("/Game/PrimalEarth/Icon/HUD.Default__PrimalGameData_BP"), None);
        assert_eq!(u.why("/Game/PrimalEarth/Icon/HUD.Default__PrimalGameData_BP_0"), Some(Unloaded::NOT_FOR_SERVER));
        assert_eq!(u.why("/Game/PrimalEarth/Icon/HUD.Gone"), Some(Unloaded::NO_EXPORT));
        assert_eq!(u.why("/Game/PrimalEarth/ICon/HUD.Default__PrimalGameData_BP"), Some(Unloaded::CASE_DIFFERS));
        assert_eq!(u.why("/Game/PrimalEarth/Icon/Missing.Missing"), Some(Unloaded::NO_PACKAGE));
        assert_eq!(u.why("/Script/Engine.Actor"), None);
        // A server without the class cannot create the object, even with other classes of its package.
        let mut u = Unloaded::new(&dir, &["/Script/CoreUObject.Object".into(), "/Script/Engine.Actor".into()]);
        assert_eq!(u.why("/Game/PrimalEarth/Icon/HUD.Default__PrimalGameData_BP"), Some(Unloaded::NO_CLASS));
        std::fs::remove_dir_all(&dir).ok();
    }
}

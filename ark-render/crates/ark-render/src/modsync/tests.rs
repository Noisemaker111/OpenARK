#[test]
fn reads_mod_ids_in_load_order_from_a_real_reply() {
    // The Island on the VPS, 2026-12-07, with one map mod, plus a second mod spliced
    // ahead of it in the reply to check ordering.
    let mut r = vec![0xFF, 0xFF, 0xFF, 0xFF, b'E', 4, 0];
    for (k, v) in [("HASACTIVEMODS_i", "1"), ("MOD1_s", "1404697612:87CB9E1D490C5FA6D4F255B2952F8302"), ("MOD0_s", "731604991:00"), ("ARKPAYLOAD_i", "2"), ("ModId_l", "0")] {
        r.extend_from_slice(k.as_bytes());
        r.push(0);
        r.extend_from_slice(v.as_bytes());
        r.push(0);
    }
    assert_eq!(super::parse_rules(&r), vec![731604991, 1404697612]);
    assert_eq!(super::parse_rules_ext(&r).wanted_payload, Some(2));
    assert!(super::parse_rules(b"\xFF\xFF\xFF\xFFI").is_empty());
}

#[test]
fn a_split_rules_reply_with_seven_mods_lists_all_seven() {
    // The Island after the live add of S+, once livemods advertises MOD4_s..MOD6_s, split
    // across two packets as Steam does when the rules outgrow one.
    let ids = [1404697612u64, 1967741708, 1428596566, 569786012, 761535755, 562231559, 731604991];
    let mut whole = vec![0xFF, 0xFF, 0xFF, 0xFF, b'E', 7, 0];
    for (n, id) in ids.iter().enumerate() {
        whole.extend_from_slice(format!("MOD{n}_s\0{id}:87CB9E1D490C5FA6D4F255B2952F8302\0").as_bytes());
    }
    let mut split = steam_content::a2s::Split::default();
    let mut got = None;
    for (n, chunk) in whole.chunks(whole.len() / 2 + 1).enumerate() {
        let mut p = steam_content::a2s::SPLIT_HEADER.to_vec();
        p.extend_from_slice(&9i32.to_le_bytes());
        p.extend_from_slice(&[2, n as u8, 0xE0, 0x04]);
        p.extend_from_slice(chunk);
        if let steam_content::a2s::Feed::Complete(full) = split.feed(&p) {
            got = Some(full);
        }
    }
    assert_eq!(super::parse_rules(&got.expect("two parts complete")), ids);
}

/// Stage 59: the GUID half of `MOD<n>_s` survives parsing, and a complete
/// on-disk pair at the advertised GUID needs no fetch on a repeat join; a
/// different GUID (a server-side mod update) does.
#[test]
fn rules_keep_advertised_hashes_and_repeat_join_needs_no_fetch() {
    let mut r = vec![0xFF, 0xFF, 0xFF, 0xFF, b'E', 2, 0];
    for (k, v) in [
        ("MOD0_s", "1428596566:3B9811E442673A835CFFB4ABA96D186D"),
        ("MOD1_s", "731604991:E3E2E41644CFFFCC8E42AA8B8D748948"),
    ] {
        r.extend_from_slice(k.as_bytes());
        r.push(0);
        r.extend_from_slice(v.as_bytes());
        r.push(0);
    }
    let ext = super::parse_rules_ext(&r);
    assert_eq!(
        ext.advertised,
        vec![
            super::AdvertisedMod::new(1428596566, "3B9811E442673A835CFFB4ABA96D186D"),
            super::AdvertisedMod::new(731604991, "E3E2E41644CFFFCC8E42AA8B8D748948"),
        ]
    );
    // A real pair for 1428596566 at the advertised GUID (its golden .mod from
    // the unpack test below, name trimmed to the parse): ready at once.
    let root = std::env::temp_dir().join(format!("openark-modsync-ready59-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    let mods = root.join("Mods");
    std::fs::create_dir_all(mods.join("1428596566")).unwrap();
    std::fs::write(mods.join("1428596566").join("mod.info"), b"info").unwrap();
    let mut desc = 1428596566u64.to_le_bytes().to_vec();
    let fs = |b: &mut Vec<u8>, s: &str| {
        b.extend(((s.len() + 1) as u32).to_le_bytes());
        b.extend(s.as_bytes());
        b.push(0);
    };
    fs(&mut desc, "");
    fs(&mut desc, "../../../ShooterGame/Content/Mods/1428596566");
    desc.extend(0u32.to_le_bytes());
    desc.extend_from_slice(&[0x33, 0xff, 0x22, 0xff, 0x02, 0x00, 0x00, 0x00]);
    desc.push(1);
    desc.extend(1u32.to_le_bytes());
    fs(&mut desc, "GUID");
    fs(&mut desc, "3B9811E442673A835CFFB4ABA96D186D");
    std::fs::write(mods.join("1428596566.mod"), &desc).unwrap();
    assert!(super::mod_ready_in(&mods, &ext.advertised[0]), "same GUID: no fetch");
    assert!(!super::mod_ready_in(&mods, &super::AdvertisedMod::new(1428596566, "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")), "new server version: fetch");
    assert!(super::mod_ready_in(&mods, &super::AdvertisedMod::bare(1428596566)), "no hash advertised: presence decides");
    assert!(!super::mod_ready_in(&mods, &ext.advertised[1]), "absent mod: fetch");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn wanted_mods_adds_what_the_engine_asked_for_after_the_advertised_list() {
    let advertised = [1404697612u64, 1967741708, 1428596566, 569786012];
    assert_eq!(super::wanted_mods(&advertised, &[]), advertised);
    assert_eq!(
        super::wanted_mods(&advertised, &[731604991, 569786012]),
        [1404697612, 1967741708, 1428596566, 569786012, 731604991],
        "S+ fetched; an advertised mod isn't listed twice"
    );
}

#[test]
fn parses_game_port_and_owning_id_from_a2s_info() {
    let mut r = vec![0xFF, 0xFF, 0xFF, 0xFF, b'I', 17];
    for s in ["Noisemakerjon - The Island - (v361.7)", "TheIsland", "ark_survival_evolved", "ARK: Survival Evolved"] {
        r.extend_from_slice(s.as_bytes());
        r.push(0);
    }
    r.extend_from_slice(&0u16.to_le_bytes()); // appid
    r.extend_from_slice(&[2, 10, 0, b'd', b'l', 1, 1]); // players..vac
    r.extend_from_slice(b"1.0.0.0\0"); // version
    r.push(0xB1); // EDF: port (0x80) | keywords (0x20) | steamid (0x10) | gameid (0x01)
    r.extend_from_slice(&7777u16.to_le_bytes());
    r.extend_from_slice(&90299072616937475u64.to_le_bytes());
    r.extend_from_slice(b",OWNINGID:90299072616937475,P2PPORT:7777\0");
    r.extend_from_slice(&346110u64.to_le_bytes());

    let parsed = super::parse_a2s_info(&r).expect("valid a2s info");
    assert_eq!(parsed.game_port, Some(7777));
    assert_eq!(parsed.owning_id, Some(90299072616937475));
    assert_eq!(super::parse_a2s_info(b"\xFF\xFF\xFF\xFFE"), None);
}

fn encode_z(plain: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut z = super::Z_SIGNATURE.to_le_bytes().to_vec();
    z.extend_from_slice(&131072u64.to_le_bytes());
    let chunks: Vec<Vec<u8>> = plain
        .chunks(131072)
        .map(|c| {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(c).unwrap();
            e.finish().unwrap()
        })
        .collect();
    z.extend_from_slice(&(chunks.iter().map(Vec::len).sum::<usize>() as u64).to_le_bytes());
    z.extend_from_slice(&(plain.len() as u64).to_le_bytes());
    for (c, p) in chunks.iter().zip(plain.chunks(131072)) {
        z.extend_from_slice(&(c.len() as u64).to_le_bytes());
        z.extend_from_slice(&(p.len() as u64).to_le_bytes());
    }
    for c in &chunks {
        z.extend_from_slice(c);
    }
    z
}

#[test]
fn decompresses_multi_chunk_ark_z_payload() {
    let plain: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let z = encode_z(&plain);
    assert_eq!(super::decompress_z(&z).unwrap(), plain);
    assert!(super::decompress_z(b"not-a-z-file").is_err());
}

#[test]
fn mod_file_matches_1404697612_golden_bytes() {
    let mut info = Vec::new();
    super::fstring(&mut info, "AwesomeSpyglass");
    info.extend_from_slice(&1u32.to_le_bytes());
    super::fstring(&mut info, "AwesomeSpyglass");
    info.extend_from_slice(&[0x30, 0x7c, 0x47, 0x96, 0x1c, 0x1e, 0xd8, 0x08]);
    let meta = b"\x05\x00\x00\x00\x08\x00\x00\x00ModType\x00".to_vec();
    let mut expected = vec![0x0c, 0xfc, 0xb9, 0x53, 0, 0, 0, 0, 0, 0, 0, 0, 0x2d, 0, 0, 0];
    expected.extend_from_slice(b"../../../ShooterGame/Content/Mods/1404697612\0");
    expected.extend_from_slice(&[1, 0, 0, 0, 0x10, 0, 0, 0]);
    expected.extend_from_slice(b"AwesomeSpyglass\0");
    expected.extend_from_slice(&[0x33, 0xff, 0x22, 0xff, 0x02, 0, 0, 0, 0x01]);
    expected.extend_from_slice(&meta);
    assert_eq!(super::mod_file(1404697612, &info, Some(&meta)).unwrap(), expected);
}

#[test]
fn unpack_workshop_mod_unpacks_z_tree_and_marks_local_mod_installed() {
    let ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("ark-modsync-unpack-{}-{ns}", std::process::id()));
    let workshop = root.join("workshop").join("761535755");
    let win = workshop.join("WindowsNoEditor");
    let sub = win.join("SubDir");
    let mods_dir = root.join("Content").join("Mods");
    std::fs::create_dir_all(&sub).unwrap();

    let mut info = Vec::new();
    super::fstring(&mut info, "UltraStacks");
    info.extend_from_slice(&1u32.to_le_bytes());
    super::fstring(&mut info, "UltraStacks");
    let meta = b"\x01\x00\x00\x00\x08\x00\x00\x00ModType\x00";
    let asset_plain: Vec<u8> = (0..150_000u32).map(|i| ((i * 7) % 251) as u8).collect();

    std::fs::write(win.join("mod.info"), &info).unwrap();
    std::fs::write(win.join("modmeta.info"), meta).unwrap();
    std::fs::write(sub.join("TestAsset.uasset.z"), encode_z(&asset_plain)).unwrap();
    std::fs::write(sub.join("TestAsset.uasset.z.uncompressed_size"), b"150000").unwrap();

    assert!(!super::local_mod_installed_in(&mods_dir, 761535755));
    let count = super::unpack_workshop_mod(&workshop, &mods_dir, 761535755).unwrap();
    assert_eq!(count, 3, "mod.info + modmeta.info + TestAsset.uasset (skipping .uncompressed_size)");
    assert!(super::local_mod_installed_in(&mods_dir, 761535755));
    assert_eq!(
        std::fs::read(mods_dir.join("761535755").join("SubDir").join("TestAsset.uasset")).unwrap(),
        asset_plain
    );
    assert!(!mods_dir.join("761535755").join("SubDir").join("TestAsset.uasset.z.uncompressed_size").exists());
    assert_eq!(
        std::fs::read(mods_dir.join("761535755.mod")).unwrap(),
        super::mod_file(761535755, &info, Some(meta)).unwrap()
    );

    // Second unpack over existing install also succeeds cleanly (Windows replace path).
    let count2 = super::unpack_workshop_mod(&workshop, &mods_dir, 761535755).unwrap();
    assert_eq!(count2, 3);
    assert!(super::local_mod_installed_in(&mods_dir, 761535755));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn workshop_steamapps_dirs_walks_five_ancestors_with_primary_fallback() {
    let exe = std::path::Path::new(r"D:\SteamLibrary\steamapps\common\ARK\ShooterGame\Binaries\Win64");
    let dirs = super::workshop_steamapps_dirs(exe);
    assert_eq!(dirs.len(), 2);
    assert_eq!(dirs[0], std::path::Path::new(r"D:\SteamLibrary\steamapps"));
    assert_eq!(dirs[1], std::path::Path::new(r"C:\Program Files (x86)\Steam\steamapps"));
}

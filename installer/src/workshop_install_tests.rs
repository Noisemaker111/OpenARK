use super::*;
use std::collections::BTreeMap;
use std::path::Path;
use steam_content::SteamRoot;

    fn z_file(plain: &[u8]) -> Vec<u8> {
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(plain, 6);
        let total = plain.len() as u64;
        let mut out = Vec::new();
        out.extend_from_slice(&Z_SIGNATURE.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u64).to_le_bytes());
        out.extend_from_slice(&(plain.len() as u64).to_le_bytes());
        out.extend_from_slice(&compressed);
        out
    }

    fn fstring_bytes(s: &str) -> Vec<u8> {
        let mut out = Vec::new();
        fstring(&mut out, s);
        out
    }

    fn mod_info(name: &str, maps: &[&str]) -> Vec<u8> {
        let mut out = fstring_bytes(name);
        out.extend_from_slice(&(maps.len() as u32).to_le_bytes());
        for m in maps {
            out.extend_from_slice(&fstring_bytes(m));
        }
        out
    }

    #[test]
    fn z_files_round_trip_and_reject_garbage() {
        let plain: Vec<u8> = (0..50_000u32).map(|i| (i * 13 + (i >> 7)) as u8).collect();
        assert_eq!(decompress_z(&z_file(&plain)).unwrap(), plain);
        assert!(decompress_z(b"not a z file").is_err());
        let mut bad = z_file(&plain);
        bad.truncate(bad.len() - 3);
        assert!(decompress_z(&bad).is_err());
    }

    #[test]
    fn descriptor_matches_the_payload_layout() {
        // Pins the format the payload's modsync::mod_file writes: id, empty title,
        // relative install path, map names, marker, optional meta.
        let info = mod_info("MyMod", &["TheIsland", "Ragnarok"]);
        let mut expected = 42u64.to_le_bytes().to_vec();
        expected.extend_from_slice(&0i32.to_le_bytes()); // empty title
        let path = "../../../ShooterGame/Content/Mods/42";
        expected.extend_from_slice(&((path.len() + 1) as i32).to_le_bytes());
        expected.extend_from_slice(path.as_bytes());
        expected.push(0);
        expected.extend_from_slice(&2u32.to_le_bytes());
        for m in ["TheIsland", "Ragnarok"] {
            expected.extend_from_slice(&((m.len() + 1) as i32).to_le_bytes());
            expected.extend_from_slice(m.as_bytes());
            expected.push(0);
        }
        expected.extend_from_slice(&[0x33, 0xff, 0x22, 0xff, 0x02, 0x00, 0x00, 0x00]);
        expected.push(0);
        assert_eq!(descriptor(42, &info, None).unwrap(), expected);
        let mut with_meta = expected.clone();
        with_meta.pop();
        with_meta.push(1);
        with_meta.extend_from_slice(b"meta");
        assert_eq!(descriptor(42, &info, Some(b"meta")).unwrap(), with_meta);
        assert!(descriptor(42, &info[..3], None).is_err());
    }

    #[test]
    fn unpacks_a_steam_tree_and_writes_the_descriptor_last() {
        let root = std::env::temp_dir().join(format!("workshop-install-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src = root.join("steam/562231559/WindowsNoEditor");
        std::fs::create_dir_all(src.join("Maps")).unwrap();
        let info = mod_info("TorchMod", &["TheIsland"]);
        std::fs::write(src.join("mod.info"), &info).unwrap();
        let plain: Vec<u8> = (0..20_000u32).map(|i| (i * 7) as u8).collect();
        std::fs::write(src.join("Maps/Torch.uasset.z"), z_file(&plain)).unwrap();
        std::fs::write(src.join("Maps/Torch.uasset.uncompressed_size"), b"20000").unwrap();
        std::fs::write(src.join("modmeta.info"), b"meta-bytes").unwrap();
        let mods = root.join("Mods");
        let files = unpack_tree(&root.join("steam/562231559"), &mods, 562_231_559).unwrap();
        assert_eq!(files, 3);
        assert_eq!(std::fs::read(mods.join("562231559/Maps/Torch.uasset")).unwrap(), plain);
        assert!(!mods.join("562231559/Maps/Torch.uasset.z").exists());
        assert!(!mods.join("562231559/Maps/Torch.uasset.uncompressed_size").exists());
        assert!(mods.join("562231559.mod").is_file());
        assert!(local_mod_installed(&mods, 562_231_559));
        // Descriptor-only or tree-only never counts as installed.
        std::fs::remove_dir_all(mods.join("562231559")).unwrap();
        assert!(!local_mod_installed(&mods, 562_231_559));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn copy_unpacked_installs_a_verified_tree() {
        let root = std::env::temp_dir().join(format!("workshop-copy-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_mods = root.join("src/ShooterGame/Content/Mods");
        std::fs::create_dir_all(src_mods.join("7")).unwrap();
        std::fs::write(src_mods.join("7/mod.info"), mod_info("M", &[])).unwrap();
        std::fs::write(src_mods.join("7/a.bin"), b"abc").unwrap();
        std::fs::write(src_mods.join("7.mod"), b"descriptor").unwrap();
        let dst = root.join("dst/ShooterGame/Content/Mods");
        let bytes = copy_unpacked(&src_mods.join("7"), &src_mods, &dst, 7).unwrap();
        assert_eq!(std::fs::read(dst.join("7/a.bin")).unwrap(), b"abc");
        assert_eq!(std::fs::read(dst.join("7.mod")).unwrap(), b"descriptor");
        assert!(bytes > 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn copy_mods_to_tiny_copies_complete_mods_keeping_timestamps() {
        let root = std::env::temp_dir().join(format!("openark-copy-mods-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = root.join("ARK");
        let tiny = root.join("ARK (Stream)");
        let src_mods = game.join("ShooterGame/Content/Mods");
        // Complete mod 42 (old timestamps), incomplete 43 (tree only), 44 (descriptor only).
        std::fs::create_dir_all(src_mods.join("42/Sub")).unwrap();
        std::fs::create_dir_all(src_mods.join("43")).unwrap();
        std::fs::write(src_mods.join("42/mod.info"), b"info").unwrap();
        std::fs::write(src_mods.join("42/Sub/data.bin"), b"payload").unwrap();
        std::fs::write(src_mods.join("42.mod"), b"descriptor").unwrap();
        std::fs::write(src_mods.join("43/mod.info"), b"info").unwrap();
        std::fs::write(src_mods.join("44.mod"), b"descriptor").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_234_567_890);
        for p in [src_mods.join("42/Sub/data.bin"), src_mods.join("42.mod")] {
            std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_modified(old).unwrap();
        }
        // Tiny already has mod 42 with different bytes: it must be kept, not overwritten.
        let dst_mods = tiny.join("ShooterGame/Content/Mods");
        std::fs::create_dir_all(dst_mods.join("42/Sub")).unwrap();
        std::fs::write(dst_mods.join("42/mod.info"), b"tiny-info").unwrap();
        std::fs::write(dst_mods.join("42/Sub/data.bin"), b"tiny").unwrap();
        std::fs::write(dst_mods.join("42.mod"), b"tiny-descriptor").unwrap();

        assert_eq!(crate::workshop::copy_mods_to_tiny(&game, &tiny).unwrap(), 0, "existing Tiny mod kept, incomplete skipped");
        // Remove Tiny's copy: now the full install's mod 42 lands intact.
        std::fs::remove_dir_all(dst_mods.join("42")).unwrap();
        std::fs::remove_file(dst_mods.join("42.mod")).unwrap();
        assert_eq!(crate::workshop::copy_mods_to_tiny(&game, &tiny).unwrap(), 1);
        assert_eq!(std::fs::read(dst_mods.join("42/Sub/data.bin")).unwrap(), b"payload");
        assert_eq!(std::fs::read(dst_mods.join("42.mod")).unwrap(), b"descriptor");
        assert!(!dst_mods.join("43").exists() && !dst_mods.join("44.mod").exists());
        let got = std::fs::metadata(dst_mods.join("42/Sub/data.bin")).unwrap().modified().unwrap();
        assert_eq!(got, old, "timestamps kept");
        // Re-running is a no-op (already installed), and a missing Mods folder copies nothing.
        assert_eq!(copy_mods_to_tiny(&game, &tiny).unwrap(), 0);
        assert_eq!(copy_mods_to_tiny(&root.join("NoGame"), &tiny).unwrap(), 0);
        assert_eq!(copy_mods_to_tiny(&game, &game).unwrap(), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Stage 59 join rule at the plan level: the on-disk copy counts only when
    /// its descriptor GUID matches the advertised hash; the cache serves the
    /// right version with no SteamCMD; a subscribed-but-unrelated mod is no
    /// part of a join (`include_subscribed = false`).
    #[test]
    fn plan_is_version_aware_and_cache_backed() {
        use steam_content::modcache::AdvertisedMod;
        let root = std::env::temp_dir().join(format!("workshop-plan-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = std::fs::remove_dir_all(&root);
        let fs_str = |b: &mut Vec<u8>, s: &str| {
            b.extend(((s.len() + 1) as u32).to_le_bytes());
            b.extend(s.as_bytes());
            b.push(0);
        };
        let descriptor = |id: u64, guid: &str| {
            let mut b = id.to_le_bytes().to_vec();
            fs_str(&mut b, "");
            fs_str(&mut b, &format!("../../../ShooterGame/Content/Mods/{id}"));
            b.extend(0u32.to_le_bytes());
            b.extend_from_slice(&[0x33, 0xff, 0x22, 0xff, 0x02, 0x00, 0x00, 0x00]);
            b.push(1);
            b.extend(1u32.to_le_bytes());
            fs_str(&mut b, "GUID");
            fs_str(&mut b, guid);
            b
        };
        let pair = |dir: &Path, id: u64, guid: &str| {
            std::fs::create_dir_all(dir.join(id.to_string())).unwrap();
            std::fs::write(dir.join(id.to_string()).join("mod.info"), format!("info-{guid}")).unwrap();
            std::fs::write(dir.join(format!("{id}.mod")), descriptor(id, guid)).unwrap();
        };
        let mods = root.join("Mods");
        let other_guid = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let wanted_guid = "3B9811E442673A835CFFB4ABA96D186D";
        pair(&mods, 1428596566, other_guid);
        // Seed the mod cache with the advertised version from another pair.
        let cache_root = root.join("cache");
        let cache_pair = steam_content::modcache::cache_pair_dir(&cache_root, 1428596566, wanted_guid);
        std::fs::create_dir_all(cache_pair.join("1428596566")).unwrap();
        std::fs::write(cache_pair.join("1428596566").join("mod.info"), b"info").unwrap();
        std::fs::write(cache_pair.join("1428596566.mod"), descriptor(1428596566, wanted_guid)).unwrap();
        // An unrelated subscribed mod exists only in a Steam content dir.
        let steam_dir = root.join("steamapps/workshop/content/346110/2863707757/WindowsNoEditor");
        std::fs::create_dir_all(&steam_dir).unwrap();
        std::fs::write(steam_dir.join("mod.info"), b"info").unwrap();
        std::fs::write(root.join("steamapps/workshop/appworkshop_346110.acf"), b"\"AppWorkshop\"\n{\n\"appid\"\t\t\"346110\"\n\"WorkshopItemsInstalled\"\n{\n}\n\"WorkshopItemDetails\"\n{\n\"2863707757\"\n{\n\"manifest\"\t\t\"5976860394001611684\"\n\"timeupdated\"\t\t\"1676474458\"\n\"subscribedby\"\t\t\"130483399\"\n\"latest_timeupdated\"\t\t\"1676474458\"\n\"latest_manifest\"\t\t\"5976860394001611684\"\n}\n}\n}\n").unwrap();
        let steam = SteamRoot::at(&root);
        // SAFETY: only this test touches OPENARK_MOD_CACHE_DIR.
        unsafe { std::env::set_var("OPENARK_MOD_CACHE_DIR", &cache_root) };
        let join = plan(&steam, &mods, &[], &BTreeMap::new(), &[AdvertisedMod::new(1428596566, wanted_guid)], false);
        unsafe { std::env::remove_var("OPENARK_MOD_CACHE_DIR") };
        assert_eq!(join.len(), 1, "a join plans only the server's mods");
        assert!(matches!(&join[0].source, PlanSource::CopyFrom(d) if *d == cache_pair), "right version from cache, zero network: {:?}", join[0].source);
        // Without the cache, the stale local GUID falls through to SteamCMD.
        let bare = plan(&steam, &mods, &[], &BTreeMap::new(), &[AdvertisedMod::new(1428596566, wanted_guid)], false);
        assert!(matches!(bare[0].source, PlanSource::SteamCmd(_)), "stale GUID refetches: {:?}", bare[0].source);
        // And `mods install` (subscribed-wide) still sees the unrelated mod.
        let all = plan(&steam, &mods, &[], &BTreeMap::new(), &[AdvertisedMod::new(1428596566, wanted_guid)], true);
        assert!(all.iter().any(|p| p.id == 2863707757), "mods install keeps subscribed-wide planning");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn statuses_report_nothing_when_steam_has_nothing() {
        let root = std::env::temp_dir().join(format!("workshop-status-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("steamapps/workshop/content/346110")).unwrap();
        let steam = SteamRoot::at(&root);
        let out = statuses(&steam, &root.join("Mods"), None, &BTreeMap::new());
        assert!(out.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

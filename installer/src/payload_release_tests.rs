use super::*;
use crate::releases::{candidates_from_list, pick_newest};
use ed25519_dalek::{Signer, SigningKey};

const SHA: &str = "1111111111111111111111111111111111111111111111111111111111111111";

fn asset(tag: &str, name: &str) -> Asset {
    Asset {
        name: name.into(),
        browser_download_url: format!("{ORIGIN}/{tag}/{name}"),
        size: 1000,
        digest: Some(format!("sha256:{SHA}")),
    }
}

fn payload_release(app_tag: &str, min_app: &str) -> Release {
    let tag = format!("payload-{app_tag}");
    let code = ark_contracts::release::version_code(app_tag).unwrap();
    Release {
        tag_name: tag.clone(),
        draft: false,
        prerelease: true,
        body: Some(format!("Pre-signed client bundle.\n{CHANNEL_LINE}\nmin_app: {min_app}\ninputs: abcd\n")),
        assets: vec![
            asset(&tag, &format!("openark-bundle-v{code}.zip")),
            asset(&tag, &format!("payload-v{code}.dll")),
            asset(&tag, &format!("payload-v{code}.manifest.json")),
            asset(&tag, "ark_symbols.bin"),
        ],
    }
}

fn exe_release(tag: &str) -> Release {
    Release { tag_name: tag.into(), draft: false, prerelease: false, body: None, assets: vec![asset(tag, "OpenARK.exe")] }
}

#[test]
fn payload_tags_decode_to_app_tag_and_code() {
    assert_eq!(payload_tag_code("payload-v0.1.13"), Some(("v0.1.13".into(), 1013)));
    assert_eq!(payload_tag_code("payload-v17"), None, "legacy bundle tags are never payload-only releases");
    assert_eq!(payload_tag_code("v0.1.13"), None);
    assert_eq!(payload_tag_code("payload-v0.1.x"), None);
}

#[test]
fn selects_newest_payload_above_floor_that_this_app_may_run() {
    let list = vec![payload_release("v0.1.13", "v0.1.12"), payload_release("v0.1.14", "v0.1.12")];
    let c = select_payload(&list, 1012, "v0.1.12").unwrap();
    assert_eq!((c.tag.as_str(), c.payload.as_ref().unwrap().code), ("v0.1.14", 1014));
    assert_eq!(c.url, format!("{ORIGIN}/payload-v0.1.14/payload-v1014.dll"));
    assert_eq!(c.payload.as_ref().unwrap().min_app, "v0.1.12");
    // No downgrade or reinstall: nothing above the floor.
    assert!(select_payload(&list, 1014, "v0.1.12").is_none());
    // A dev build of the exe runs at its base tag.
    assert!(select_payload(&list, 1012, "v0.1.12+dev.3.gabc1234").is_some());
}

#[test]
fn refuses_payloads_for_a_newer_app_or_without_markers_or_pinned_assets() {
    // Built against installer v0.1.14: an older exe must take the exe update first.
    assert!(select_payload(&[payload_release("v0.1.15", "v0.1.14")], 1012, "v0.1.12").is_none());
    // Bundle of a full exe release (no channel line) is never offered alone.
    let mut r = payload_release("v0.1.13", "v0.1.12");
    r.body = Some("inputs: abcd\nsha256: 00".into());
    assert!(select_payload(&[r], 1012, "v0.1.12").is_none());
    // Zip-only bundles (before this change), off-origin URLs, missing digests, drafts.
    let mut r = payload_release("v0.1.13", "v0.1.12");
    r.assets.retain(|a| a.name.ends_with(".zip"));
    assert!(select_payload(&[r], 1012, "v0.1.12").is_none());
    let mut r = payload_release("v0.1.13", "v0.1.12");
    r.assets[1].browser_download_url = "https://example.com/payload-v1013.dll".into();
    assert!(select_payload(&[r], 1012, "v0.1.12").is_none());
    let mut r = payload_release("v0.1.13", "v0.1.12");
    r.assets[3].digest = None;
    assert!(select_payload(&[r], 1012, "v0.1.12").is_none());
    let mut r = payload_release("v0.1.13", "v0.1.12");
    r.draft = true;
    assert!(select_payload(&[r], 1012, "v0.1.12").is_none());
}

#[test]
fn exe_release_wins_a_tie_and_a_newer_payload_wins_otherwise() {
    let list = vec![payload_release("v0.1.13", "v0.1.12"), exe_release("v0.1.13"), exe_release("v0.1.12")];
    let picked = pick_newest(candidates_from_list(&list, "v0.1.12", 1012)).unwrap();
    assert_eq!(picked.tag, "v0.1.13");
    assert!(picked.payload.is_none(), "same tag: the exe carries that payload too");

    let list = vec![payload_release("v0.1.14", "v0.1.13"), exe_release("v0.1.13")];
    let picked = pick_newest(candidates_from_list(&list, "v0.1.13", 1013)).unwrap();
    assert_eq!((picked.tag.as_str(), picked.payload.is_some()), ("v0.1.14", true));
    // Same list seen from v0.1.12: the exe first (the payload needs app v0.1.13).
    let picked = pick_newest(candidates_from_list(&list, "v0.1.12", 1012)).unwrap();
    assert_eq!((picked.tag.as_str(), picked.payload.is_some()), ("v0.1.13", false));
}

fn signed_manifest(sk: &SigningKey, version: u64, dll: &[u8], min_loader: u32) -> Vec<u8> {
    let sha = format!("{:x}", Sha256::digest(dll));
    let msg = format!(
        "ark-render-payload-v1\nversion={version}\nsha256={sha}\nsize={}\nabi=1\nmin_loader={min_loader}\nbuilt_at=1797190925\nnote=test fix\n",
        dll.len()
    );
    let sig: String = sk.sign(msg.as_bytes()).to_bytes().iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{{\"version\":{version},\"sha256\":\"{sha}\",\"size\":{},\"abi\":1,\"min_loader\":{min_loader},\"built_at\":1797190925,\"note\":\"test fix\",\"sig\":\"{sig}\",\"url\":\"\"}}",
        dll.len()
    )
    .into_bytes()
}

#[test]
fn verifies_like_the_loader_and_refuses_tampering() {
    let sk = SigningKey::from_bytes(&[7u8; 32]);
    let pk = sk.verifying_key().to_bytes();
    let dll = b"MZ payload bytes";
    let m = signed_manifest(&sk, 1013, dll, 1);
    verify_signed_pair(&m, dll, 1013, &pk).unwrap();
    assert!(verify_signed_pair(&m, b"MZ payload bytez", 1013, &pk).is_err(), "tampered DLL");
    assert!(verify_signed_pair(&m, dll, 1014, &pk).is_err(), "version != code(tag)");
    let other = SigningKey::from_bytes(&[9u8; 32]).verifying_key().to_bytes();
    assert!(verify_signed_pair(&m, dll, 1013, &other).is_err(), "foreign key");
    let newer_loader = signed_manifest(&sk, 1013, dll, SHIPPED_LOADER_VERSION + 1);
    assert!(verify_signed_pair(&newer_loader, dll, 1013, &pk).is_err(), "needs a newer d3d11.dll");
}

/// The real v0.1.13 bundle manifest (signed on the build PC with the owner key): proves the
/// canonical message here is byte-identical to `ark-loader`/`publish-client-dll.ts`.
#[test]
fn real_owner_signed_manifest_verifies() {
    let real = br#"{"version":1013,"sha256":"289fea4d72cc115478a89023ed690376684ed4a52df3e10c60dc364297820943","size":6708736,"abi":1,"min_loader":1,"built_at":1797190925,"note":"Stage 25: openark dev live payload hot-swap into the running Tiny ARK (#50)","sig":"7d78451345362348974abccd809436c892173c0b7f09f145d80a0bd75746c389f96514a8e198db2bfa651f9d711c85a3f61288b49929706f6ade0fa748681c0b","url":"/api/client/payload/v/1013/dll"}"#;
    let (sha, size) = verify_manifest(real, 1013, &owner_pubkey()).unwrap();
    assert_eq!((sha.as_str(), size), ("289fea4d72cc115478a89023ed690376684ed4a52df3e10c60dc364297820943", 6708736));
    let forged = String::from_utf8_lossy(real).replace("(#50)", "(#51)");
    assert!(verify_manifest(forged.as_bytes(), 1013, &owner_pubkey()).is_err());
}

#[test]
fn constants_match_the_loader_sources() {
    let abi = include_str!("../../ark-render/crates/ark-loader-abi/src/lib.rs");
    assert!(abi.contains(&format!("pub const LOADER_VERSION: u32 = {SHIPPED_LOADER_VERSION};")));
    let swap = include_str!("../../ark-render/crates/ark-loader/src/local_swap.rs");
    assert!(swap.contains(&format!("TRIGGER: &str = \"{SWAP_TRIGGER}\";")));
    let key = include_str!("../../ark-render/crates/ark-loader/signing-pubkey.txt");
    assert_eq!(key.trim(), ark_contracts::release::DEFAULT_SIGNING_PUBKEY_HEX);
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("openark-payload-release-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn cache_keeps_one_payload_and_live_drop_writes_the_trigger_last() {
    let root = scratch("cache");
    let cache = root.join("cache");
    store_in_cache(&cache, 1012, b"m12", b"d12", b"s12").unwrap();
    store_in_cache(&cache, 1013, b"m13", b"d13", b"s13").unwrap();
    let mut names: Vec<String> =
        fs::read_dir(cache.join("ark-payload")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
    names.sort();
    assert_eq!(names, ["payload-v1013.dll", "payload-v1013.manifest.json"]);
    assert_eq!(fs::read(cache.join("ark_symbols.bin")).unwrap(), b"s13");

    let win64 = root.join("Win64");
    fs::create_dir_all(win64.join("ark-payload")).unwrap();
    fs::write(win64.join("ark-payload/state.json"), r#"{"highest_version":1012,"active_version":1012}"#).unwrap();
    stage_live(&cache, &win64, 1013).unwrap();
    assert_eq!(fs::read(win64.join("ark-payload/payload-v1013.dll")).unwrap(), b"d13");
    assert_eq!(fs::read_to_string(win64.join("ark-payload").join(SWAP_TRIGGER)).unwrap(), "1013");
    assert!(!win64.join("ark-payload/payload-v1013.partial").exists());

    // An install that already ran something newer is never downgraded.
    fs::write(win64.join("ark-payload/state.json"), r#"{"highest_version":1014,"active_version":1014}"#).unwrap();
    assert!(stage_live(&cache, &win64, 1013).is_err());
    let _ = fs::remove_dir_all(&root);
}

/// A Tiny install laid out like the real one: receipt at the Tiny root, Win64 three levels down.
fn tiny_with(root: &Path, active: u64, state_extra: &str) -> PathBuf {
    let win64 = root.join("Tiny/ShooterGame/Binaries/Win64");
    fs::create_dir_all(win64.join("ark-payload")).unwrap();
    fs::write(win64.join("ark_symbols.bin"), b"old-symbols").unwrap();
    fs::write(
        win64.join("ark-payload/state.json"),
        format!(r#"{{"highest_version":{active},"active_version":{active}{state_extra}}}"#),
    )
    .unwrap();
    fs::write(
        win64.join(format!("ark-payload/payload-v{active}.manifest.json")),
        format!(r#"{{"version":{active},"sha256":"aaaa"}}"#),
    )
    .unwrap();
    fs::write(
        root.join("Tiny").join(crate::manifest::STREAM_RECEIPT_FILENAME),
        r#"{"future_field":7,"files":{"shootergame/binaries/win64/ark_symbols.bin":{"rel_path":"ShooterGame/Binaries/Win64/ark_symbols.bin","sha256":"old","bytes":11},"shootergame/binaries/win64/d3d11.dll":{"sha256":"keep","bytes":1}}}"#,
    )
    .unwrap();
    win64
}

#[test]
fn running_install_takes_newer_or_rebuilt_payload_but_never_a_rolled_back_or_older_one() {
    let root = scratch("wants");
    let w = tiny_with(&root, 1013, "");
    assert!(wants_live(&w, 1014, "bbbb"), "newer code");
    assert!(wants_live(&w, 1013, "BBBB"), "same code, other bytes (dev build N replaced by release N)");
    assert!(!wants_live(&w, 1013, "AAAA"), "same code, same bytes");
    assert!(!wants_live(&w, 1012, "cccc"), "older code");
    let w = tiny_with(&root, 1013, r#","failed_versions":[1014]"#);
    assert!(!wants_live(&w, 1014, "bbbb"), "the loader rolled 1014 back: never resent on its own");
    fs::write(w.join("ark-payload/state.json"), r#"{"highest_version":1015,"active_version":1013}"#).unwrap();
    assert!(!wants_live(&w, 1014, "bbbb"), "already ran 1015");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn live_drop_sends_symbols_first_records_them_in_the_receipt_then_the_trigger() {
    let root = scratch("drop");
    let src = root.join("bundle/ase");
    fs::create_dir_all(src.join("ark-payload")).unwrap();
    fs::write(src.join("ark-payload/payload-v1014.dll"), b"d14").unwrap();
    fs::write(src.join("ark-payload/payload-v1014.manifest.json"), br#"{"version":1014,"sha256":"bbbb"}"#).unwrap();
    fs::write(src.join("ark_symbols.bin"), b"new-symbols").unwrap();
    let w = tiny_with(&root, 1013, "");

    let out = live_drop(&src, 1014, "bbbb", std::slice::from_ref(&w));
    assert_eq!(out.len(), 1);
    assert!(out[0].sent && out[0].line.ends_with("v0.1.14 sent for a live swap"), "{out:?}");
    assert_eq!(fs::read(w.join("ark_symbols.bin")).unwrap(), b"new-symbols");
    assert_eq!(fs::read(w.join("ark-payload/payload-v1014.dll")).unwrap(), b"d14");
    assert_eq!(fs::read_to_string(w.join("ark-payload").join(SWAP_TRIGGER)).unwrap(), "1014");
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("Tiny").join(crate::manifest::STREAM_RECEIPT_FILENAME)).unwrap()).unwrap();
    let sym = &receipt["files"]["shootergame/binaries/win64/ark_symbols.bin"];
    assert_eq!(sym["sha256"], format!("{:x}", Sha256::digest(b"new-symbols")));
    assert_eq!(sym["bytes"], 11);
    assert_eq!(receipt["files"]["shootergame/binaries/win64/d3d11.dll"]["sha256"], "keep");
    assert_eq!(receipt["future_field"], 7, "fields this build does not know survive");

    // The loader swapped it (state says 1014 active with those bytes): a second drop sends nothing.
    fs::write(w.join("ark-payload/state.json"), r#"{"highest_version":1014,"active_version":1014}"#).unwrap();
    fs::remove_file(w.join("ark-payload").join(SWAP_TRIGGER)).unwrap();
    let again = live_drop(&src, 1014, "bbbb", std::slice::from_ref(&w));
    assert!(!again[0].sent && again[0].line.ends_with("already on v0.1.14 or newer"), "{again:?}");
    assert!(!w.join("ark-payload").join(SWAP_TRIGGER).exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn full_install_receipt_keys_are_relative_to_win64() {
    let root = scratch("full-receipt");
    let w = root.join("ARK/ShooterGame/Binaries/Win64");
    fs::create_dir_all(&w).unwrap();
    fs::write(w.join(crate::manifest::RECEIPT_FILENAME), r#"{"files":{"ark_symbols.bin":{"sha256":"old","bytes":1}}}"#).unwrap();
    assert!(record_in_receipt(&w, "ark_symbols.bin", b"abc").unwrap());
    let r: serde_json::Value = serde_json::from_slice(&fs::read(w.join(crate::manifest::RECEIPT_FILENAME)).unwrap()).unwrap();
    assert_eq!(r["files"]["ark_symbols.bin"]["sha256"], "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert!(!record_in_receipt(&w, "unlisted.bin", b"x").unwrap(), "a file no receipt lists is left alone");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn bundled_for_live_finds_the_exe_bundle_root_with_its_symbols() {
    let root = scratch("bundled");
    let ase = root.join("ase");
    fs::create_dir_all(ase.join("ark-payload")).unwrap();
    let sk = SigningKey::from_bytes(&[3u8; 32]);
    let dll = b"payload-bytes";
    fs::write(ase.join("ark-payload/payload-v1014.dll"), dll).unwrap();
    fs::write(ase.join("ark-payload/payload-v1014.manifest.json"), signed_manifest(&sk, 1014, dll, 1)).unwrap();
    // Stage 130: bundled payloads now get full Ed25519 verification against the baked owner
    // key, so a foreign-signed bundle is rejected before staging (the test key is not the owner).
    let err = bundled_for_live(Some(&root)).unwrap_err();
    assert!(err.contains("Ed25519"), "foreign-signed bundle rejected: {err}");
    // A tampered DLL fails closed too (the loader would refuse it too).
    fs::write(ase.join("ark-payload/payload-v1014.dll"), b"tampered-byte").unwrap();
    assert!(bundled_for_live(Some(&root)).is_err());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn newer_download_goes_first_in_the_payload_roots() {
    let root = scratch("roots");
    let (cache, bundle) = (root.join("cache"), root.join("bundle"));
    store_in_cache(&cache, 1013, b"m", b"d", b"s").unwrap();
    fs::create_dir_all(bundle.join("ase/ark-payload")).unwrap();
    for n in ["payload-v1012.dll", "payload-v1012.manifest.json"] {
        fs::write(bundle.join("ase/ark-payload").join(n), b"x").unwrap();
    }
    let mut roots = vec![bundle.clone()];
    crate::payloads::prefer_downloaded_payload(&mut roots, cache.clone());
    assert_eq!(roots, [cache.clone(), bundle.clone()]);

    // The exe update that follows ships 1014: its bundle wins again.
    for n in ["payload-v1014.dll", "payload-v1014.manifest.json"] {
        fs::write(bundle.join("ase/ark-payload").join(n), b"x").unwrap();
    }
    let mut roots = vec![bundle.clone()];
    crate::payloads::prefer_downloaded_payload(&mut roots, cache);
    assert_eq!(roots, [bundle]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn receipt_payload_version_reads_full_and_tiny_keys() {
    let keys: Vec<String> = vec![
        "d3d11.dll".into(),
        "ark-payload/payload-v1012.dll".into(),
        "ark-payload/payload-v1012.manifest.json".into(),
        "shootergame/binaries/win64/ark-payload/payload-v1011.dll".into(),
        "ark-payload/state.json".into(),
    ];
    assert_eq!(crate::payloads::receipt_payload_version(&keys), Some(1012));
    assert_eq!(crate::payloads::receipt_payload_version(&keys[..1]), None);
}

/// Real-bundle proof on this PC (owner-signed files from `app-release`):
/// `ARK_PAYLOAD_BUNDLE_DIR=<target/release-bundle-vN> ARK_SCRATCH_WIN64=<scratch Win64>
///  cargo test --lib payload_release -- --ignored real_bundle`.
/// Verifies with the baked owner key, caches, live-drops into the scratch Win64 and leaves it
/// for `ark-loader`'s `real_staged_folder_verifies_with_baked_key` to consume.
#[test]
#[ignore]
fn real_bundle_verifies_caches_and_stages() {
    let bundle = PathBuf::from(std::env::var("ARK_PAYLOAD_BUNDLE_DIR").expect("set ARK_PAYLOAD_BUNDLE_DIR"));
    let win64 = PathBuf::from(std::env::var("ARK_SCRATCH_WIN64").expect("set ARK_SCRATCH_WIN64"));
    let code = crate::payloads::highest_pair_in(&bundle).expect("signed pair in bundle dir");
    let manifest = fs::read(bundle.join(format!("payload-v{code}.manifest.json"))).unwrap();
    let dll = fs::read(bundle.join(format!("payload-v{code}.dll"))).unwrap();
    let symbols = fs::read(bundle.join("ark_symbols.bin")).unwrap();
    let t = std::time::Instant::now();
    verify_signed_pair(&manifest, &dll, code, &owner_pubkey()).unwrap();
    let cache = win64.join("../payload-cache");
    store_in_cache(&cache, code, &manifest, &dll, &symbols).unwrap();
    stage_live(&cache, &win64, code).unwrap();
    println!("verified + cached + staged v{code} ({} B) in {:?}", dll.len(), t.elapsed());
}

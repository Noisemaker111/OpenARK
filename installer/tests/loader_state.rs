// loader_state.rs — `ark-payload/state.json` is legitimately rewritten by `ark-loader`
// (HTTPS payload update / probe confirm / rollback), so its install-time receipt hash is
// NOT immutable. `inspect_status` must accept a changed state.json only when the state is
// valid and its active signed bundle verifies (manifest version, sig field, DLL size/SHA-256,
// expected ABI), while ordinary static files keep their strict receipt-hash warnings.

mod common;

use ark_patcher::payloads::{find_signed_ase_payload_bundle, is_loader_state_rel_path, validate_installed_loader_state};
use common::*;

fn write_loader_state(dir: &Path, highest: u64, active: u64, prev: u64, pending_probe: u64, failed: &[u64]) {
    let failed = failed.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
    fs::write(
        dir.join("state.json"),
        format!(
            "{{\"highest_version\":{highest},\"active_version\":{active},\"prev_version\":{prev},\"pending_probe\":{pending_probe},\"failed_versions\":[{failed}]}}\n"
        ),
    )
    .unwrap();
}

/// Simulate `ark-loader` fetching payload v{version} over HTTPS: new signed pair lands in
/// `ark-payload/` and `state.json` is rewritten to point at it (receipt hash now stale).
fn simulate_loader_update(payload_dir: &Path, version: u64, dll_bytes: &[u8]) {
    write_test_signed_ase_payload(payload_dir, version, dll_bytes, false);
    write_loader_state(payload_dir, version, version, 1, version, &[]);
}

fn assert_invalid_loader_state_warning(st: &ark_patcher::patcher::GameStatus) {
    assert!(
        st.integrity_warnings
            .iter()
            .any(|w| w.contains("Invalid loader state") && w.contains("ark-payload/state.json")),
        "expected Invalid loader state warning, got: {:?}",
        st.integrity_warnings
    );
}

#[test]
fn loader_state_rel_path_matching_is_scoped() {
    assert!(is_loader_state_rel_path("ark-payload/state.json"));
    assert!(is_loader_state_rel_path("ShooterGame/Binaries/Win64/ark-payload/state.json"));
    assert!(is_loader_state_rel_path(r"ShooterGame\Binaries\Win64\ark-payload\state.json"));
    assert!(is_loader_state_rel_path("ARK-PAYLOAD/STATE.JSON"));
    assert!(!is_loader_state_rel_path("state.json"));
    assert!(!is_loader_state_rel_path("ark-payload/other.json"));
    assert!(!is_loader_state_rel_path("xark-payload/state.json"));
    assert!(!is_loader_state_rel_path("ark-payload/state.json.bak"));
}

#[test]
fn perf_loader_update_state_rewrite_does_not_block_launch_but_static_tamper_still_warns() {
    let fx = TempFixture::new("loader-state-perf", None);
    let cfg = fx.cfg();
    let win64 = Game::Ase.win64_dir(&fx.ase_dir);
    let payload_dir = win64.join("ark-payload");

    install_modules(&cfg, Game::Ase, &[PatchModule::Perf]).unwrap();
    assert!(inspect_status(&cfg, Game::Ase).integrity_warnings.is_empty());

    // ark-loader updates to payload v2: state.json + new signed pair change on disk.
    simulate_loader_update(&payload_dir, 2, b"ASE-SIGNED-PAYLOAD-V2");
    assert_eq!(validate_installed_loader_state(&payload_dir).unwrap(), 2);
    let st = inspect_status(&cfg, Game::Ase);
    assert!(
        st.integrity_warnings.is_empty(),
        "legitimate loader update must not warn, got: {:?}",
        st.integrity_warnings
    );

    // Ordinary immutable files keep strict receipt-hash warnings.
    fs::write(win64.join("d3d11.dll"), b"CORRUPTED").unwrap();
    let st_bad = inspect_status(&cfg, Game::Ase);
    assert!(st_bad
        .integrity_warnings
        .iter()
        .any(|w| w.contains("Modified on disk") && w.contains("d3d11.dll")));
}

#[test]
fn stream_loader_update_state_rewrite_does_not_warn() {
    let fx = TempFixture::new("loader-state-stream", None);
    let cfg = fx.cfg();
    let swin64 = Game::Ase.win64_dir(&fx.ase_stream_dir);
    let payload_dir = swin64.join("ark-payload");

    install_modules(&cfg, Game::Ase, &[PatchModule::Stream]).unwrap();
    assert!(inspect_status(&cfg, Game::Ase).integrity_warnings.is_empty());

    simulate_loader_update(&payload_dir, 2, b"ASE-SIGNED-PAYLOAD-V2");
    let st = inspect_status(&cfg, Game::Ase);
    assert!(
        st.integrity_warnings.is_empty(),
        "legitimate stream loader update must not warn, got: {:?}",
        st.integrity_warnings
    );
}

#[test]
fn loader_rollback_state_to_previous_bundle_is_accepted() {
    let fx = TempFixture::new("loader-state-rollback", None);
    let cfg = fx.cfg();
    let payload_dir = Game::Ase.win64_dir(&fx.ase_dir).join("ark-payload");

    install_modules(&cfg, Game::Ase, &[PatchModule::Perf]).unwrap();
    simulate_loader_update(&payload_dir, 2, b"ASE-SIGNED-PAYLOAD-V2");

    // v2 probe fails: loader marks v2 failed and rolls active back to v1 (still on disk).
    write_loader_state(&payload_dir, 2, 1, 0, 0, &[2]);
    let st = inspect_status(&cfg, Game::Ase);
    assert!(
        st.integrity_warnings.is_empty(),
        "legitimate rollback state must not warn, got: {:?}",
        st.integrity_warnings
    );
}

#[test]
fn corrupt_or_missing_active_bundle_loader_states_still_warn() {
    // Corrupt JSON.
    let fx = TempFixture::new("loader-state-corrupt", None);
    let cfg = fx.cfg();
    let dir = Game::Ase.win64_dir(&fx.ase_dir).join("ark-payload");
    install_modules(&cfg, Game::Ase, &[PatchModule::Perf]).unwrap();
    fs::write(dir.join("state.json"), "{not valid json").unwrap();
    assert_invalid_loader_state_warning(&inspect_status(&cfg, Game::Ase));

    // active_version 0 / highest < active.
    let fx = TempFixture::new("loader-state-bad-versions", None);
    let cfg = fx.cfg();
    let dir = Game::Ase.win64_dir(&fx.ase_dir).join("ark-payload");
    install_modules(&cfg, Game::Ase, &[PatchModule::Perf]).unwrap();
    write_loader_state(&dir, 0, 0, 0, 0, &[]);
    assert_invalid_loader_state_warning(&inspect_status(&cfg, Game::Ase));
    write_loader_state(&dir, 1, 2, 0, 0, &[]);
    assert_invalid_loader_state_warning(&inspect_status(&cfg, Game::Ase));

    // Active bundle missing on disk.
    let fx = TempFixture::new("loader-state-missing-bundle", None);
    let cfg = fx.cfg();
    let dir = Game::Ase.win64_dir(&fx.ase_dir).join("ark-payload");
    install_modules(&cfg, Game::Ase, &[PatchModule::Perf]).unwrap();
    write_loader_state(&dir, 99, 99, 1, 0, &[]);
    assert_invalid_loader_state_warning(&inspect_status(&cfg, Game::Ase));

    // Active bundle DLL tampered after the loader update (size/hash no longer match manifest).
    let fx = TempFixture::new("loader-state-tampered-bundle", None);
    let cfg = fx.cfg();
    let dir = Game::Ase.win64_dir(&fx.ase_dir).join("ark-payload");
    install_modules(&cfg, Game::Ase, &[PatchModule::Perf]).unwrap();
    simulate_loader_update(&dir, 2, b"ASE-SIGNED-PAYLOAD-V2");
    fs::write(dir.join("payload-v2.dll"), b"TAMPERED-PAYLOAD-BYTES!").unwrap();
    assert_invalid_loader_state_warning(&inspect_status(&cfg, Game::Ase));

    // Active bundle manifest with wrong ABI (hash/size otherwise correct).
    let fx = TempFixture::new("loader-state-wrong-abi", None);
    let cfg = fx.cfg();
    let dir = Game::Ase.win64_dir(&fx.ase_dir).join("ark-payload");
    install_modules(&cfg, Game::Ase, &[PatchModule::Perf]).unwrap();
    let dll = b"ASE-SIGNED-PAYLOAD-V2";
    write_test_signed_ase_payload(&dir, 2, dll, false);
    let manifest = serde_json::json!({
        "version": 2,
        "sha256": sha256_bytes(dll),
        "size": dll.len() as u64,
        "abi": 2,
        "min_loader": 1,
        "sig": "ab".repeat(64),
    });
    fs::write(dir.join("payload-v2.manifest.json"), format!("{}\n", serde_json::to_string(&manifest).unwrap())).unwrap();
    write_loader_state(&dir, 2, 2, 1, 2, &[]);
    assert_invalid_loader_state_warning(&inspect_status(&cfg, Game::Ase));

    // state.json deleted outright: ordinary missing-managed-file warning is preserved.
    let fx = TempFixture::new("loader-state-missing", None);
    let cfg = fx.cfg();
    let dir = Game::Ase.win64_dir(&fx.ase_dir).join("ark-payload");
    install_modules(&cfg, Game::Ase, &[PatchModule::Perf]).unwrap();
    fs::remove_file(dir.join("state.json")).unwrap();
    let st = inspect_status(&cfg, Game::Ase);
    assert!(st
        .integrity_warnings
        .iter()
        .any(|w| w.contains("Missing managed file") && w.contains("ark-payload/state.json")));
}

#[test]
fn source_bundle_requires_valid_loader_state_and_expected_abi() {
    let fx = TempFixture::new("loader-state-source", None);
    let roots = vec![fx.payload_dir.clone()];
    let bundle = find_signed_ase_payload_bundle(&roots).unwrap().expect("valid test bundle");
    assert_eq!(bundle.version, 1);

    // The fixture's installed-source bundle also passes installed-state validation directly.
    let src_dir = fx.payload_dir.join("ase").join("ark-payload");
    assert_eq!(validate_installed_loader_state(&src_dir).unwrap(), 1);

    // Invalid source state.json fails closed before staging.
    fs::write(src_dir.join("state.json"), "{nope").unwrap();
    let err = find_signed_ase_payload_bundle(&roots).unwrap_err();
    assert!(err.contains("loader state"), "expected loader-state error, got: {err}");

    // Wrong-ABI manifest fails closed even with matching size/hash.
    let fx = TempFixture::new("loader-state-source-abi", None);
    let roots = vec![fx.payload_dir.clone()];
    let src_dir = fx.payload_dir.join("ase").join("ark-payload");
    let dll = b"ASE-SIGNED-PAYLOAD-V1";
    let manifest = serde_json::json!({
        "version": 1,
        "sha256": sha256_bytes(dll),
        "size": dll.len() as u64,
        "abi": 7,
        "min_loader": 1,
        "sig": "ab".repeat(64),
    });
    fs::write(src_dir.join("payload-v1.manifest.json"), format!("{}\n", serde_json::to_string(&manifest).unwrap())).unwrap();
    let err = find_signed_ase_payload_bundle(&roots).unwrap_err();
    assert!(err.contains("ABI"), "expected ABI error, got: {err}");
}

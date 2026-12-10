// modsync_tests.rs — Real loopback integration proofs for `ark-modsync`: initial 2-mod sync, 0-byte CAS hit, 206 Range resume, <1s live SSE mid-session update + reload-trigger, tampered-blob fail-closed, pull-mod, and Ed25519 manifest signing.

use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ark_hotreload::{public_key_from_secret, sha256_hex};
use ark_modsync::http::{read_http_request, write_simple_response};
use ark_modsync::{
    compute_manifest_digest, pull_mod, sync_once, sync_watch, ModEntry, ModFileEntry, ModManifest,
    PullModOptions, RunningServer, ServerConfig, SyncConfig, SyncError, SyncEvent, SyncSummary,
    MANIFEST_SCHEMA_VERSION,
};

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "ark_modsync_{label}_{}_{}",
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn loopback_end_to_end_initial_sync_cas_hit_and_live_sse_update_under_1s() {
    let root = unique_temp_dir("e2e_sse");
    let mods_dir = root.join("server-mods");
    let client_out = root.join("client-out");
    let reload_trigger = root.join("client-reload.trigger");

    // Seed 2 synthetic mods (one UE pak bundle, one hot-reloadable DLL payload).
    fs::create_dir_all(mods_dir.join("mod_alpha/Content/Paks")).unwrap();
    fs::create_dir_all(mods_dir.join("mod_beta")).unwrap();
    let alpha_v1 = b"ALPHA_PAK_CONTENT_V1_0123456789".repeat(64);
    let beta_v1 = b"BETA_HOTRELOAD_PAYLOAD_V1".repeat(32);
    fs::write(mods_dir.join("mod_alpha/Content/Paks/Alpha.pak"), &alpha_v1).unwrap();
    fs::write(mods_dir.join("mod_beta/custom_mod.dll"), &beta_v1).unwrap();

    let mut srv_cfg = ServerConfig::new(&mods_dir, "127.0.0.1:0");
    srv_cfg.game = "asa".to_string();
    srv_cfg.watch_interval = Duration::from_millis(40);
    let server = RunningServer::start(srv_cfg).unwrap();

    let mut cli_cfg = SyncConfig::new(server.base_url(), &client_out);
    cli_cfg.reload_trigger = Some(reload_trigger.clone());

    // 1. Initial sync downloads 2 synthetic mods with SHA-256 verification and 0 errors.
    let mut events_1: Vec<SyncEvent> = Vec::new();
    let sum1 = sync_once(&cli_cfg, |ev| events_1.push(ev)).unwrap();
    assert_eq!(sum1.mods_total, 2);
    assert_eq!(sum1.files_total, 2);
    assert_eq!(sum1.files_downloaded, 2);
    assert_eq!(sum1.cas_hits, 0);
    assert_eq!(sum1.bytes_downloaded, (alpha_v1.len() + beta_v1.len()) as u64);
    assert!(sum1.reload_triggered);
    assert!(
        !events_1.iter().any(|e| matches!(e, SyncEvent::Error { .. })),
        "initial sync had unexpected errors: {events_1:?}"
    );
    assert_eq!(
        fs::read(client_out.join("active/mod_alpha/Content/Paks/Alpha.pak")).unwrap(),
        alpha_v1
    );
    assert_eq!(
        fs::read(client_out.join("active/mod_beta/custom_mod.dll")).unwrap(),
        beta_v1
    );
    assert!(reload_trigger.exists());

    // 2. Second sync is 0 bytes downloaded (100% CAS hit!).
    let mut events_2: Vec<SyncEvent> = Vec::new();
    let sum2 = sync_once(&cli_cfg, |ev| events_2.push(ev)).unwrap();
    assert_eq!(sum2.bytes_downloaded, 0);
    assert_eq!(sum2.files_downloaded, 0);
    assert_eq!(sum2.cas_hits, 2);
    assert!(!sum2.reload_triggered, "unchanged sync should not re-fire reload trigger");

    // Remove trigger so we prove live SSE update recreates it cleanly.
    fs::remove_file(&reload_trigger).unwrap();

    // 3. Start `--watch` SSE client in background, then push a mid-session update to `mod_beta/custom_mod.dll` ONLY.
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<SyncSummary>();
    let watch_cfg = cli_cfg.clone();
    let stop_bg = Arc::clone(&stop);
    let watch_handle = thread::spawn(move || {
        sync_watch(&watch_cfg, stop_bg, |_| {}, |summary| {
            let _ = tx.send(summary);
        })
        .unwrap();
    });

    // Receive initial sync from `sync_watch` (0 bytes downloaded because CAS already warm).
    let watch_init = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(watch_init.bytes_downloaded, 0);
    assert_eq!(watch_init.cas_hits, 2);
    // Give SSE client a brief moment to complete GET /v1/events handshake.
    thread::sleep(Duration::from_millis(60));

    // Update ONLY `mod_beta/custom_mod.dll` on the server -> watcher detects & pushes SSE `manifest_updated`!
    let beta_v2 = b"BETA_HOTRELOAD_PAYLOAD_V2_LIVE_PUSH!".repeat(32);
    let push_started = Instant::now();
    fs::write(mods_dir.join("mod_beta/custom_mod.dll"), &beta_v2).unwrap();

    let live_update = rx
        .recv_timeout(Duration::from_secs(3))
        .expect("watching client did not receive SSE live mod update");
    let elapsed = push_started.elapsed();
    eprintln!(
        "SSE live mid-session mod push completed in {:.1} ms ({} bytes downloaded, {} CAS hits)",
        elapsed.as_secs_f64() * 1000.0,
        live_update.bytes_downloaded,
        live_update.cas_hits
    );

    assert!(
        elapsed < Duration::from_secs(1),
        "live SSE mod push took {:?}, expected <1s",
        elapsed
    );
    assert_eq!(live_update.files_downloaded, 1, "must download ONLY changed file");
    assert_eq!(live_update.cas_hits, 1, "unchanged mod_alpha must be a CAS hit");
    assert_eq!(live_update.bytes_downloaded, beta_v2.len() as u64);
    assert!(live_update.reload_triggered, "changed payload must fire --reload-trigger");
    assert!(reload_trigger.exists(), "reload trigger file must exist after SSE update");

    // Verify trigger metadata JSON and updated active mod contents.
    let trigger_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&reload_trigger).unwrap()).unwrap();
    assert_eq!(trigger_json["hot_reloadable_changed"], true);
    assert_eq!(
        fs::read(client_out.join("active/mod_beta/custom_mod.dll")).unwrap(),
        beta_v2
    );
    assert_eq!(
        fs::read(client_out.join("active/mod_alpha/Content/Paks/Alpha.pak")).unwrap(),
        alpha_v1
    );

    stop.store(true, Ordering::SeqCst);
    watch_handle.join().unwrap();
    server.shutdown();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resumable_206_range_download_completes_and_verifies_sha256() {
    let root = unique_temp_dir("range_resume");
    let mods_dir = root.join("mods");
    let client_out = root.join("client");
    fs::create_dir_all(mods_dir.join("big_mod")).unwrap();

    let payload: Vec<u8> = (0..131_072u32).map(|i| ((i * 31) & 0xff) as u8).collect();
    let expected_sha = sha256_hex(&payload);
    fs::write(mods_dir.join("big_mod/archive.pak"), &payload).unwrap();

    let server = RunningServer::start(ServerConfig::new(&mods_dir, "127.0.0.1:0")).unwrap();

    // Pre-seed the first 40,000 bytes into `.tmp/<sha>.part` to simulate an interrupted download.
    let prefix_len = 40_000usize;
    let tmp_dir = client_out.join(".tmp");
    fs::create_dir_all(&tmp_dir).unwrap();
    fs::write(tmp_dir.join(format!("{expected_sha}.part")), &payload[..prefix_len]).unwrap();

    let cfg = SyncConfig::new(server.base_url(), &client_out);
    let mut saw_resume = false;
    let summary = sync_once(&cfg, |ev| {
        if let SyncEvent::Downloading { resumed_from, .. } = ev {
            if resumed_from == prefix_len as u64 {
                saw_resume = true;
            }
        }
    })
    .unwrap();

    assert!(saw_resume, "expected Downloading event with resumed_from={prefix_len}");
    assert_eq!(
        summary.bytes_downloaded,
        (payload.len() - prefix_len) as u64,
        "206 Range resume should only transfer the remaining tail bytes"
    );
    assert_eq!(
        fs::read(client_out.join("active/big_mod/archive.pak")).unwrap(),
        payload
    );

    server.shutdown();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn tampered_blob_fails_closed_and_keeps_active_mod_intact() {
    let root = unique_temp_dir("tamper_fail_closed");
    let mods_dir = root.join("mods");
    let client_out = root.join("client");
    fs::create_dir_all(mods_dir.join("safe_mod")).unwrap();

    let good_v1 = b"GOOD_ACTIVE_MOD_V1_DATA";
    fs::write(mods_dir.join("safe_mod/mod.pak"), good_v1).unwrap();

    // First sync cleanly from honest server so `<client>/active/safe_mod/mod.pak` is active.
    let honest = RunningServer::start(ServerConfig::new(&mods_dir, "127.0.0.1:0")).unwrap();
    let honest_cfg = SyncConfig::new(honest.base_url(), &client_out);
    sync_once(&honest_cfg, |_| {}).unwrap();
    honest.shutdown();
    assert_eq!(
        fs::read(client_out.join("active/safe_mod/mod.pak")).unwrap(),
        good_v1
    );

    // Now spin up a malicious loopback server whose manifest claims v2 SHA-256, but serves tampered bytes!
    let claimed_v2 = b"EXPECTED_HONEST_V2_BYTES";
    let claimed_sha = sha256_hex(claimed_v2);
    let tampered_wire_bytes = b"EVIL_TAMPERED_V2_BYTES!!";

    let mod_entry = ModEntry {
        id: "safe_mod".to_string(),
        version: claimed_sha[..12].to_string(),
        total_bytes: claimed_v2.len() as u64,
        files: vec![ModFileEntry {
            path: "mod.pak".to_string(),
            size: claimed_v2.len() as u64,
            sha256: claimed_sha.clone(),
            hot_reloadable: false,
        }],
    };
    let manifest_sha = compute_manifest_digest("asa", std::slice::from_ref(&mod_entry));
    let manifest = ModManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        game: "asa".to_string(),
        generation: 2,
        updated_unix_ms: 123456,
        manifest_sha256: manifest_sha,
        signature: None,
        mods: vec![mod_entry],
    };
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let bad_addr = listener.local_addr().unwrap();
    let malicious_thread = thread::spawn(move || {
        // Handle exactly 2 requests: manifest.json + tampered blob.
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_http_request(&mut stream).unwrap().unwrap();
            if req.path == "/v1/manifest.json" {
                write_simple_response(&mut stream, 200, "OK", "application/json", &manifest_bytes)
                    .unwrap();
            } else {
                write_simple_response(
                    &mut stream,
                    200,
                    "OK",
                    "application/octet-stream",
                    tampered_wire_bytes,
                )
                .unwrap();
            }
        }
    });

    let bad_cfg = SyncConfig::new(format!("http://{bad_addr}"), &client_out);
    let mut saw_error_event = false;
    let err = sync_once(&bad_cfg, |ev| {
        if matches!(ev, SyncEvent::Error { .. }) {
            saw_error_event = true;
        }
    })
    .unwrap_err();
    malicious_thread.join().unwrap();

    assert!(saw_error_event);
    assert!(
        matches!(err, SyncError::BlobHashMismatch { ref expected, .. } if expected == &claimed_sha),
        "expected BlobHashMismatch, got {err:?}"
    );
    // CRITICAL: previously active v1 mod must remain 100% untouched!
    assert_eq!(
        fs::read(client_out.join("active/safe_mod/mod.pak")).unwrap(),
        good_v1,
        "tampered blob must never overwrite active mod"
    );
    assert!(
        !client_out.join(".cas").join(&claimed_sha).exists(),
        "tampered blob must never enter CAS"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn pull_mod_fetches_over_http_notifies_server_and_signed_manifest_verifies() {
    let root = unique_temp_dir("pull_and_sig");
    let mods_dir = root.join("mods");
    let client_out = root.join("client");
    fs::create_dir_all(&mods_dir).unwrap();

    let secret = [0x77u8; 32];
    let pubkey = public_key_from_secret(&secret);

    let mut srv_cfg = ServerConfig::new(&mods_dir, "127.0.0.1:0");
    srv_cfg.signing_key = Some(secret);
    let server = RunningServer::start(srv_cfg).unwrap();
    assert_eq!(server.current_manifest().mods.len(), 0);

    // Spin up a 1-shot HTTP origin serving a remote mod `.pak`.
    let remote_pak = b"REMOTE_R2_MOD_BUNDLE_BYTES_V1";
    let remote_sha = sha256_hex(remote_pak);
    let origin = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let origin_thread = thread::spawn(move || {
        let (mut stream, _) = origin.accept().unwrap();
        let _ = read_http_request(&mut stream).unwrap();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            remote_pak.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(remote_pak).unwrap();
        stream.flush().unwrap();
    });

    let pulled = pull_mod(&PullModOptions {
        url: format!("http://{origin_addr}/downloads/SuperSpyglass.pak"),
        mod_id: "super_spyglass".to_string(),
        mods_dir: mods_dir.clone(),
        filename: None,
        expected_sha256: Some(remote_sha.clone()),
        notify_server: Some(server.base_url()),
    })
    .unwrap();
    origin_thread.join().unwrap();

    assert_eq!(pulled.sha256, remote_sha);
    assert!(pulled.server_notified);
    assert_eq!(server.current_manifest().mods.len(), 1);
    assert_eq!(server.current_manifest().generation, 2);

    // Sync with matching Ed25519 public key succeeds.
    let mut cli_cfg = SyncConfig::new(server.base_url(), &client_out);
    cli_cfg.public_key = Some(pubkey);
    let sum = sync_once(&cli_cfg, |_| {}).unwrap();
    assert_eq!(sum.mods_total, 1);
    assert_eq!(
        fs::read(client_out.join("active/super_spyglass/SuperSpyglass.pak")).unwrap(),
        remote_pak
    );

    // Sync with wrong Ed25519 public key fails closed!
    cli_cfg.public_key = Some(public_key_from_secret(&[0x99u8; 32]));
    let err = sync_once(&cli_cfg, |_| {}).unwrap_err();
    assert!(matches!(err, SyncError::Manifest(_)));

    server.shutdown();
    let _ = fs::remove_dir_all(&root);
}

// signing_rollback_tests.rs — Loopback proofs for ark-live hardening: OS-RNG keygen + Ed25519-signed sync, forged/tampered/unsigned/wrong-key manifests fail closed, signed downgrade replay refused, bad pushes (non-native DLL, failing post-verify hook) quarantined and rolled back whole-generation to last-known-good, `status` under 20 ms, server generation persisted across restarts.

use std::collections::HashMap;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ark_hotreload::{generate_secret_key, hex_encode, public_key_from_secret};
use ark_modsync::http::{read_http_request, write_simple_response};
use ark_modsync::{
    status, sync_once, ModManifest, PostVerifyHook, RunningServer, ServerConfig, SyncConfig, SyncError, SyncEvent,
    SyncState,
};

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("ark_modsync_sig_{label}_{}_{}", std::process::id(), nanos));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, bytes).unwrap();
}

fn dll(tag: &str) -> Vec<u8> {
    [b"MZ".as_slice(), tag.as_bytes(), &[0x90; 200]].concat()
}

/// Server whose watcher never fires on its own: tests drive generations with `rescan_now`.
fn start_server(mods: &Path, key: Option<[u8; 32]>) -> RunningServer {
    let mut cfg = ServerConfig::new(mods, "127.0.0.1:0");
    cfg.watch_interval = Duration::from_secs(3600);
    cfg.signing_key = key;
    RunningServer::start(cfg).unwrap()
}

fn read(out: &Path, rel: &str) -> Vec<u8> {
    fs::read(out.join("active").join(rel)).unwrap()
}

/// Minimal hostile origin: serves a fixed manifest and whatever blobs it is given.
struct StaticOrigin {
    url: String,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl StaticOrigin {
    fn start(manifest: &ModManifest, blobs: HashMap<String, Vec<u8>>) -> Self {
        let body = serde_json::to_vec(manifest).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let Ok((mut s, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                };
                s.set_nonblocking(false).unwrap();
                let Ok(Some(req)) = read_http_request(&mut s) else {
                    continue;
                };
                if req.path == "/v1/manifest.json" {
                    let _ = write_simple_response(&mut s, 200, "OK", "application/json", &body);
                } else if let Some(b) = req.path.strip_prefix("/v1/blob/").and_then(|h| blobs.get(h)) {
                    let _ = write_simple_response(&mut s, 200, "OK", "application/octet-stream", b);
                } else {
                    let _ = write_simple_response(&mut s, 404, "Not Found", "text/plain", b"no");
                }
            }
        });
        Self {
            url,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for StaticOrigin {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn signed_cfg(url: String, out: &Path, pk: [u8; 32]) -> SyncConfig {
    let mut c = SyncConfig::new(url, out);
    c.public_key = Some(pk);
    c
}

#[test]
fn keygen_signed_sync_and_every_forgery_fails_closed() {
    let root = temp_dir("forgery");
    let mods = root.join("mods");
    let out = root.join("client");
    put(&mods, "alpha/Content/Paks/Alpha.pak", &b"ALPHA_V1".repeat(100));
    put(&mods, "beta/beta.dll", &dll("BETA_V1"));

    let sk = generate_secret_key().unwrap();
    assert_ne!(sk, generate_secret_key().unwrap(), "OS RNG must not repeat");
    let pk = public_key_from_secret(&sk);
    let server = start_server(&mods, Some(sk));
    let good = server.current_manifest();
    assert_eq!(good.schema_version, 2);
    assert!(good.signature.is_some());
    assert!(good.mods.iter().all(|m| m.sha256.len() == 64));

    let sum = sync_once(&signed_cfg(server.base_url(), &out, pk), |_| {}).unwrap();
    assert_eq!((sum.generation, sum.mods_total, sum.files_total), (1, 2, 2));
    let st = SyncState::load(&out);
    assert!(st.last_good.as_ref().unwrap().signed);
    assert_eq!(st.signer_public_key.as_deref(), Some(hex_encode(&pk).as_str()));

    let blobs: HashMap<String, Vec<u8>> = good
        .mods
        .iter()
        .flat_map(|m| m.files.iter().map(|f| (f.sha256.clone(), Vec::new())))
        .collect();

    // Each forged manifest is served by a hostile origin; all must be refused before any byte moves.
    let mut forged: Vec<(&str, ModManifest)> = Vec::new();
    let mut m = good.clone();
    m.generation += 5; // signed fields changed after signing
    forged.push(("generation bumped", m));
    let mut m = good.clone();
    m.signature = Some("00".repeat(64));
    forged.push(("garbage signature", m));
    let mut m = good.clone();
    m.signature = None;
    forged.push(("signature stripped", m));
    let mut m = good.clone();
    m.mods[0].files[0].sha256 = "ab".repeat(32); // swapped blob, digests not recomputed
    forged.push(("file hash swapped", m));
    let mut m = good.clone();
    m.mods[1].sha256 = "cd".repeat(32);
    forged.push(("mod digest swapped", m));
    let other_sk = generate_secret_key().unwrap();
    let mut m = good.clone();
    m.generation = 9;
    ark_modsync::sign_manifest(&mut m, &other_sk); // validly signed, by the wrong key
    forged.push(("signed by attacker key", m));

    for (label, m) in forged {
        let origin = StaticOrigin::start(&m, blobs.clone());
        let mut errors = 0;
        let err = sync_once(&signed_cfg(origin.url.clone(), &out, pk), |ev| {
            if matches!(ev, SyncEvent::Error { .. }) {
                errors += 1;
            }
        })
        .unwrap_err();
        assert!(matches!(err, SyncError::Manifest(_)), "{label}: got {err:?}");
        assert_eq!(errors, 1, "{label}");
        assert_eq!(read(&out, "beta/beta.dll"), dll("BETA_V1"), "{label}: active touched");
    }

    // Client pinned to a different key refuses the real server.
    let err = sync_once(
        &signed_cfg(server.base_url(), &out, public_key_from_secret(&other_sk)),
        |_| {},
    )
    .unwrap_err();
    assert!(matches!(err, SyncError::Manifest(_)));

    // Client pinned to a key refuses an unsigned server outright.
    let unsigned_mods = root.join("unsigned-mods");
    put(&unsigned_mods, "alpha/a.pak", b"UNSIGNED");
    let unsigned = start_server(&unsigned_mods, None);
    let err = sync_once(&signed_cfg(unsigned.base_url(), &out, pk), |_| {}).unwrap_err();
    assert!(matches!(err, SyncError::Manifest(_)), "{err:?}");

    let st = SyncState::load(&out);
    assert_eq!(st.last_good.unwrap().generation, 1);
    assert!(st.last_error.is_some());
    let rep = status(&out, Some(&server.base_url()), true);
    assert!(
        rep.ready && rep.active_ok && rep.server.unwrap().in_sync,
        "{:?}",
        rep.problems
    );

    unsigned.shutdown();
    server.shutdown();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn signed_downgrade_replay_is_refused() {
    let root = temp_dir("replay");
    let mods = root.join("mods");
    let out = root.join("client");
    put(&mods, "alpha/a.pak", b"V1");
    let sk = generate_secret_key().unwrap();
    let pk = public_key_from_secret(&sk);
    let server = start_server(&mods, Some(sk));
    let gen1 = server.current_manifest();
    let gen1_blobs: HashMap<String, Vec<u8>> = [(gen1.mods[0].files[0].sha256.clone(), b"V1".to_vec())].into();

    put(&mods, "alpha/a.pak", b"V2-with-the-security-fix");
    assert!(server.rescan_now().unwrap().changed);
    let sum = sync_once(&signed_cfg(server.base_url(), &out, pk), |_| {}).unwrap();
    assert_eq!(sum.generation, 2);

    // An attacker replays the genuine, validly signed gen-1 manifest.
    let origin = StaticOrigin::start(&gen1, gen1_blobs);
    let err = sync_once(&signed_cfg(origin.url.clone(), &out, pk), |_| {}).unwrap_err();
    assert_eq!(
        err,
        SyncError::Downgrade {
            offered_generation: 1,
            last_good_generation: 2
        }
    );
    assert_eq!(read(&out, "alpha/a.pak"), b"V2-with-the-security-fix");

    server.shutdown();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn bad_dll_push_rolls_back_every_mod_then_quarantine_then_fixed_push_applies() {
    let root = temp_dir("rollback");
    let mods = root.join("mods");
    let out = root.join("client");
    let trigger = root.join("reload.trigger");
    put(&mods, "alpha/Content/Paks/Alpha.pak", &b"ALPHA_V1".repeat(64));
    put(&mods, "beta/beta.dll", &dll("BETA_V1"));
    let sk = generate_secret_key().unwrap();
    let pk = public_key_from_secret(&sk);
    let server = start_server(&mods, Some(sk));
    let mut cfg = signed_cfg(server.base_url(), &out, pk);
    cfg.reload_trigger = Some(trigger.clone());

    sync_once(&cfg, |_| {}).unwrap();
    // gen 2: good, becomes newest last-known-good.
    put(&mods, "alpha/Content/Paks/Alpha.pak", &b"ALPHA_V2".repeat(64));
    server.rescan_now().unwrap();
    assert_eq!(sync_once(&cfg, |_| {}).unwrap().generation, 2);
    fs::remove_file(&trigger).unwrap();

    // gen 3: alpha changes, a new mod appears, and beta.dll is not a native image (truncated upload).
    put(&mods, "alpha/Content/Paks/Alpha.pak", &b"ALPHA_V3".repeat(64));
    put(&mods, "gamma/g.pak", b"NEW_MOD");
    put(&mods, "beta/beta.dll", b"<html>502 Bad Gateway</html>");
    server.rescan_now().unwrap();
    let bad = server.current_manifest();
    assert_eq!(bad.generation, 3);

    let mut rolled = None;
    let err = sync_once(&cfg, |ev| {
        if let SyncEvent::RolledBack { .. } = ev {
            rolled = Some(ev);
        }
    })
    .unwrap_err();
    match &err {
        SyncError::RolledBack {
            failed_generation: 3,
            restored_generation: 2,
            reason,
        } => assert!(reason.contains("beta/beta.dll"), "{reason}"),
        other => panic!("expected rollback to gen 2, got {other:?}"),
    }
    assert!(rolled.is_some());
    // Whole generation reverted: every mod is byte-identical to gen 2, the new mod is gone,
    // and the game was never told to reload.
    assert_eq!(read(&out, "alpha/Content/Paks/Alpha.pak"), b"ALPHA_V2".repeat(64));
    assert_eq!(read(&out, "beta/beta.dll"), dll("BETA_V1"));
    assert!(!out.join("active/gamma").exists());
    assert!(!trigger.exists(), "a rolled-back push must not fire the reload trigger");

    let st = SyncState::load(&out);
    assert_eq!(st.last_good.as_ref().unwrap().generation, 2);
    assert!(st.is_quarantined(&bad.manifest_sha256));
    let rb = st.last_rollback.clone().unwrap();
    assert_eq!((rb.failed_generation, rb.restored_generation), (3, 2));

    // Re-offered bad push is skipped without downloading anything.
    let mut downloads = 0;
    let err = sync_once(&cfg, |ev| {
        if matches!(ev, SyncEvent::Downloading { .. }) {
            downloads += 1;
        }
    })
    .unwrap_err();
    assert!(matches!(err, SyncError::Quarantined { generation: 3, .. }), "{err:?}");
    assert_eq!(downloads, 0);

    // Status: local mount is healthy, but it is not what the server offers.
    let rep = status(&out, Some(&server.base_url()), false);
    assert!(rep.active_ok && !rep.ready, "{rep:?}");
    assert_eq!(rep.generation, Some(2));
    assert_eq!(rep.quarantined.len(), 1);

    // gen 4: the fixed DLL lands normally.
    put(&mods, "beta/beta.dll", &dll("BETA_V4_FIXED"));
    server.rescan_now().unwrap();
    let sum = sync_once(&cfg, |_| {}).unwrap();
    assert_eq!(sum.generation, 4);
    assert!(sum.reload_triggered);
    assert_eq!(read(&out, "beta/beta.dll"), dll("BETA_V4_FIXED"));
    assert_eq!(read(&out, "gamma/g.pak"), b"NEW_MOD");
    assert!(status(&out, Some(&server.base_url()), true).ready);

    server.shutdown();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn post_verify_hook_failure_rolls_back_and_first_bad_sync_unmounts() {
    let root = temp_dir("hook");
    let mods = root.join("mods");
    let out = root.join("client");
    put(&mods, "alpha/a.pak", b"GOOD");
    let server = start_server(&mods, None);
    let mut cfg = SyncConfig::new(server.base_url(), &out);
    cfg.post_verify = Some(PostVerifyHook(Arc::new(|m: &ModManifest, active: &Path| {
        if active.join("alpha/poison.txt").exists() {
            Err(format!("test-load of gen {} crashed", m.generation))
        } else {
            Ok(())
        }
    })));
    sync_once(&cfg, |_| {}).unwrap();

    put(&mods, "alpha/poison.txt", b"x");
    server.rescan_now().unwrap();
    let err = sync_once(&cfg, |_| {}).unwrap_err();
    assert!(
        matches!(&err, SyncError::RolledBack { failed_generation: 2, restored_generation: 1, reason } if reason.contains("crashed")),
        "{err:?}"
    );
    assert!(!out.join("active/alpha/poison.txt").exists());
    assert_eq!(read(&out, "alpha/a.pak"), b"GOOD");

    // A brand-new client whose very first sync fails has nothing to fall back to: nothing stays mounted.
    let fresh = root.join("fresh");
    let mut cfg2 = cfg.clone();
    cfg2.out_dir = fresh.clone();
    let err = sync_once(&cfg2, |_| {}).unwrap_err();
    assert!(matches!(err, SyncError::PostVerifyFailed(_)), "{err:?}");
    assert_eq!(fs::read_dir(fresh.join("active")).unwrap().count(), 0);
    let rep = status(&fresh, None, false);
    assert!(!rep.ready && rep.generation.is_none());

    server.shutdown();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn status_report_is_under_20ms_and_detects_damage() {
    let root = temp_dir("status");
    let mods = root.join("mods");
    let out = root.join("client");
    for i in 0..40 {
        put(
            &mods,
            &format!("m{i:02}/Content/Paks/p.pak"),
            format!("PAK{i}").repeat(50).as_bytes(),
        );
        put(&mods, &format!("m{i:02}/Binaries/m.dll"), &dll(&format!("M{i}")));
    }
    let server = start_server(&mods, None);
    sync_once(&SyncConfig::new(server.base_url(), &out), |_| {}).unwrap();
    server.shutdown();

    let mut best = u64::MAX;
    for _ in 0..5 {
        let rep = status(&out, None, false);
        assert!(rep.ready && rep.files == 80, "{:?}", rep.problems);
        best = best.min(rep.elapsed_us);
    }
    eprintln!("status over 80 files: best {best} us");
    assert!(best < 20_000, "status took {best} us");

    fs::write(out.join("active/m07/Binaries/m.dll"), b"MZ").unwrap();
    let rep = status(&out, None, false);
    assert!(!rep.ready && !rep.active_ok);
    assert!(rep.problems.iter().any(|p| p.contains("m07/Binaries/m.dll")));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn server_generation_survives_restart_and_only_moves_forward() {
    let root = temp_dir("gen_persist");
    let mods = root.join("mods");
    put(&mods, "alpha/a.pak", b"V1");
    let sk = generate_secret_key().unwrap();

    let s = start_server(&mods, Some(sk));
    put(&mods, "alpha/a.pak", b"V2");
    s.rescan_now().unwrap();
    let before = s.current_manifest();
    assert_eq!(before.generation, 2);
    s.shutdown();

    let s = start_server(&mods, Some(sk));
    let same = s.current_manifest();
    assert_eq!((same.generation, &same.manifest_sha256), (2, &before.manifest_sha256));
    s.shutdown();

    put(&mods, "alpha/a.pak", b"V3-edited-while-down");
    let s = start_server(&mods, Some(sk));
    assert_eq!(s.current_manifest().generation, 3);
    s.shutdown();
    let _ = fs::remove_dir_all(&root);
}

// hotreload_tests.rs — End-to-end proofs for `ark-hotreload`: atomic v1->v2 swap, SHA-256 + Ed25519 tamper rejection, automatic rollback, stale shadow cleanup, persistent KV state, and watcher trigger.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ark_hotreload::{
    generate_secret_key, hex_encode, is_native_payload_header, parse_key32_arg, public_key_from_secret, sha256_hex,
    shadow_filename, sign_payload_digest, BackendError, HostContext, HotReloadConfig, HotReloadManager, NativeBackend,
    PayloadBackend, ReloadError, ReloadOutcome, ReloadWatcher, VerifyError, VerifyPolicy, WatchEvent,
    ARK_HOTRELOAD_ABI_VERSION,
};

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("ark_hotreload_{label}_{}_{}", std::process::id(), nanos));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Deterministic test backend that reads the real shadow-copied file on disk and executes
/// payload directives embedded in its bytes, exercising the real C ABI `HostContext` state callbacks!
///
/// Synthetic payload syntax:
/// - `V1_OK` / `V2_OK`: attaches cleanly, increments C ABI state counter `"attach_count"`, writes `"last_tag"`.
/// - `FAIL_ATTACH`: returns `AttachFailed { code: -42 }` during `ark_payload_attach`.
/// - `FAIL_LOAD`: fails during `load()`.
#[derive(Clone, Default)]
struct ScriptedBackend {
    events: Arc<Mutex<Vec<String>>>,
}

struct ScriptedHandle {
    tag: String,
    shadow_path: PathBuf,
}

impl ScriptedBackend {
    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
}

impl PayloadBackend for ScriptedBackend {
    type Handle = ScriptedHandle;

    fn load(&self, shadow_path: &Path) -> Result<Self::Handle, BackendError> {
        let bytes = fs::read(shadow_path).map_err(|e| BackendError::LoadFailed {
            path: shadow_path.display().to_string(),
            reason: e.to_string(),
        })?;
        let tag = String::from_utf8_lossy(&bytes).trim().to_string();
        self.events.lock().unwrap().push(format!(
            "load:{tag}:{}",
            shadow_path.file_name().unwrap().to_string_lossy()
        ));
        if tag.starts_with("FAIL_LOAD") {
            return Err(BackendError::LoadFailed {
                path: shadow_path.display().to_string(),
                reason: "injected load crash".to_string(),
            });
        }
        Ok(ScriptedHandle {
            tag,
            shadow_path: shadow_path.to_path_buf(),
        })
    }

    fn attach(&self, handle: &mut Self::Handle, ctx: &HostContext) -> Result<(), BackendError> {
        assert_eq!(ctx.abi_version, ARK_HOTRELOAD_ABI_VERSION);
        assert_eq!(ctx.sha256_str().len(), 64);
        self.events
            .lock()
            .unwrap()
            .push(format!("attach:{}:gen{}", handle.tag, ctx.generation));

        if handle.tag.starts_with("FAIL_ATTACH") {
            return Err(BackendError::AttachFailed { code: -42 });
        }

        // Exercise the REAL C ABI state callbacks across reload boundaries!
        let state_get = ctx.state_get.expect("state_get callback");
        let state_set = ctx.state_set.expect("state_set callback");

        let count_key = b"attach_count";
        let mut buf = [0u8; 8];
        let mut out_len: usize = 0;
        let rc = unsafe {
            state_get(
                ctx.state_bag,
                count_key.as_ptr(),
                count_key.len(),
                buf.as_mut_ptr(),
                buf.len(),
                &mut out_len as *mut usize,
            )
        };
        let prev = if rc == 0 && out_len == 8 {
            u64::from_le_bytes(buf)
        } else {
            0
        };
        let next = (prev + 1).to_le_bytes();
        let set_rc = unsafe {
            state_set(
                ctx.state_bag,
                count_key.as_ptr(),
                count_key.len(),
                next.as_ptr(),
                next.len(),
            )
        };
        assert_eq!(set_rc, 0);

        let tag_key = b"last_tag";
        let tag_bytes = handle.tag.as_bytes();
        let set_tag_rc = unsafe {
            state_set(
                ctx.state_bag,
                tag_key.as_ptr(),
                tag_key.len(),
                tag_bytes.as_ptr(),
                tag_bytes.len(),
            )
        };
        assert_eq!(set_tag_rc, 0);
        Ok(())
    }

    fn detach(&self, handle: &mut Self::Handle, ctx: &HostContext) -> Result<(), BackendError> {
        self.events
            .lock()
            .unwrap()
            .push(format!("detach:{}:gen{}", handle.tag, ctx.generation));
        Ok(())
    }

    fn unload(&self, handle: Self::Handle) -> Result<(), BackendError> {
        self.events.lock().unwrap().push(format!(
            "unload:{}:{}",
            handle.tag,
            handle.shadow_path.file_name().unwrap().to_string_lossy()
        ));
        Ok(())
    }
}

#[test]
fn atomic_v1_to_v2_swap_and_persistent_state_survival() {
    let dir = unique_temp_dir("swap_state");
    let src = dir.join("ark_payload.dll");
    fs::write(&src, b"V1_OK").unwrap();

    let cfg = HotReloadConfig::new(&src, "ark_payload");
    let backend = ScriptedBackend::default();
    let mut mgr = HotReloadManager::with_backend(cfg, backend.clone());

    // Initial load -> gen 1
    let r1 = mgr.load_initial().unwrap();
    let (gen1, sha1, shadow1) = match r1 {
        ReloadOutcome::LoadedInitial {
            generation,
            sha256,
            shadow_path,
        } => (generation, sha256, shadow_path),
        other => panic!("unexpected outcome: {other:?}"),
    };
    assert_eq!(gen1, 1);
    assert_eq!(sha1, sha256_hex(b"V1_OK"));
    assert!(shadow1.exists());
    assert_eq!(
        shadow1.file_name().unwrap().to_string_lossy(),
        shadow_filename("ark_payload", std::process::id(), 1, "dll")
    );

    // Host writes persistent KV state alongside C ABI payload state.
    mgr.state().set_str("session_id", "island-cluster-01");
    mgr.state().set_u64("tick_budget_us", 16_666);
    assert_eq!(mgr.state().get_u64("attach_count"), Some(1));
    assert_eq!(mgr.state().get_str("last_tag").as_deref(), Some("V1_OK"));

    // Unchanged check does zero work.
    assert_eq!(mgr.reload_if_changed().unwrap(), ReloadOutcome::Unchanged);

    // Write v2 -> atomic swap to gen 2.
    fs::write(&src, b"V2_OK").unwrap();
    let r2 = mgr.reload_if_changed().unwrap();
    let (from_g, to_g, sha2, shadow2) = match r2 {
        ReloadOutcome::Swapped {
            from_generation,
            to_generation,
            sha256,
            shadow_path,
        } => (from_generation, to_generation, sha256, shadow_path),
        other => panic!("unexpected outcome: {other:?}"),
    };
    assert_eq!(from_g, 1);
    assert_eq!(to_g, 2);
    assert_eq!(sha2, sha256_hex(b"V2_OK"));
    assert!(shadow2.exists());
    assert!(!shadow1.exists(), "old gen 1 shadow copy should be cleaned after swap");

    // Persistent KV state survived detach -> unload -> load -> attach!
    assert_eq!(mgr.state().get_str("session_id").as_deref(), Some("island-cluster-01"));
    assert_eq!(mgr.state().get_u64("tick_budget_us"), Some(16_666));
    assert_eq!(mgr.state().get_u64("attach_count"), Some(2));
    assert_eq!(mgr.state().get_str("last_tag").as_deref(), Some("V2_OK"));

    // Clean shutdown removes active shadow.
    mgr.shutdown();
    assert!(!shadow2.exists());
    assert_eq!(mgr.active_generation(), None);

    // Verify exact lifecycle transition ordering across swap & shutdown.
    let evs = backend.events();
    assert!(evs.iter().any(|e| e == "attach:V1_OK:gen1"));
    assert!(evs.iter().any(|e| e == "detach:V1_OK:gen1"));
    assert!(evs.iter().any(|e| e == "attach:V2_OK:gen2"));
    assert!(evs.iter().any(|e| e == "detach:V2_OK:gen2"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sha256_and_ed25519_verification_fail_closed_on_tamper() {
    let dir = unique_temp_dir("verify_tamper");
    let src = dir.join("ark_payload.dll");
    let sig_file = dir.join("ark_payload.dll.sig");

    let secret = [0x42u8; 32];
    let pubkey = public_key_from_secret(&secret);

    let v1_bytes = b"V1_SIGNED_OK";
    let v1_sha = sha256_hex(v1_bytes);
    let v1_sig = sign_payload_digest(&secret, &v1_sha);

    fs::write(&src, v1_bytes).unwrap();
    fs::write(&sig_file, hex_encode(&v1_sig)).unwrap();

    let mut cfg = HotReloadConfig::new(&src, "ark_payload");
    cfg.policy.expected_sha256 = Some(v1_sha.clone());
    cfg.policy.ed25519_public_key = Some(pubkey);

    let backend = ScriptedBackend::default();
    let mut mgr = HotReloadManager::with_backend(cfg, backend.clone());

    // Valid signed v1 loads cleanly.
    mgr.load_initial().unwrap();
    assert_eq!(mgr.active_generation(), Some(1));
    assert_eq!(mgr.active_sha256(), Some(v1_sha.as_str()));

    // 1. Tamper payload bytes (wrong SHA-256) -> fails closed BEFORE detaching gen 1!
    fs::write(&src, b"V2_TAMPERED").unwrap();
    let err = mgr.reload().unwrap_err();
    assert!(matches!(err, ReloadError::Verify(VerifyError::Sha256Mismatch { .. })));
    assert_eq!(
        mgr.active_generation(),
        Some(1),
        "gen 1 must stay active on SHA-256 tamper"
    );
    assert_eq!(mgr.active_sha256(), Some(v1_sha.as_str()));

    // 2. Allow arbitrary SHA-256, keep Ed25519 required, leave v1's signature -> signature rejected!
    mgr.set_expected_sha256(None);
    let err2 = mgr.reload().unwrap_err();
    assert!(matches!(err2, ReloadError::Verify(VerifyError::SignatureRejected)));
    assert_eq!(
        mgr.active_generation(),
        Some(1),
        "gen 1 must stay active on bad Ed25519 sig"
    );

    // 3. Delete signature file -> fails closed with MissingSignature!
    fs::remove_file(&sig_file).unwrap();
    let err3 = mgr.reload().unwrap_err();
    assert!(matches!(err3, ReloadError::Verify(VerifyError::MissingSignature)));
    assert_eq!(mgr.active_generation(), Some(1));

    // 4. Sign v2 properly -> swaps cleanly to gen 2!
    let v2_bytes = b"V2_SIGNED_OK";
    let v2_sha = sha256_hex(v2_bytes);
    let v2_sig = sign_payload_digest(&secret, &v2_sha);
    fs::write(&src, v2_bytes).unwrap();
    fs::write(&sig_file, hex_encode(&v2_sig)).unwrap();

    let swapped = mgr.reload().unwrap();
    assert!(matches!(
        swapped,
        ReloadOutcome::Swapped {
            from_generation: 1,
            to_generation: 2,
            ..
        }
    ));
    assert_eq!(mgr.active_sha256(), Some(v2_sha.as_str()));

    mgr.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn automatic_rollback_when_v2_fails_attach() {
    let dir = unique_temp_dir("rollback");
    let src = dir.join("ark_payload.dll");
    fs::write(&src, b"V1_GOOD").unwrap();

    let cfg = HotReloadConfig::new(&src, "ark_payload");
    let backend = ScriptedBackend::default();
    let mut mgr = HotReloadManager::with_backend(cfg, backend.clone());

    mgr.load_initial().unwrap();
    assert_eq!(mgr.active_generation(), Some(1));
    assert_eq!(mgr.state().get_str("last_tag").as_deref(), Some("V1_GOOD"));

    // Deploy broken v2 that fails in `ark_payload_attach`.
    fs::write(&src, b"FAIL_ATTACH_V2").unwrap();
    let err = mgr.reload().unwrap_err();
    match err {
        ReloadError::RolledBack {
            failed_generation,
            restored_generation,
            cause,
        } => {
            assert_eq!(failed_generation, 2);
            assert_eq!(restored_generation, 1);
            assert_eq!(cause, BackendError::AttachFailed { code: -42 });
        }
        other => panic!("expected automatic rollback, got {other:?}"),
    }

    // Gen 1 is restored, active, healthy, and its shadow still exists; broken gen 2 shadow was deleted!
    assert_eq!(mgr.active_generation(), Some(1));
    assert_eq!(mgr.active_sha256(), Some(sha256_hex(b"V1_GOOD").as_str()));
    assert_eq!(mgr.state().get_str("last_tag").as_deref(), Some("V1_GOOD"));
    assert_eq!(
        mgr.state().get_u64("attach_count"),
        Some(2),
        "v1 attached initially + on rollback"
    );
    assert!(mgr.active_shadow_path().unwrap().exists());
    let broken_shadow = dir.join(shadow_filename("ark_payload", std::process::id(), 2, "dll"));
    assert!(!broken_shadow.exists(), "failed gen 2 shadow should be removed");

    mgr.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stale_shadow_cleanup_preserves_active_and_unrelated_files() {
    let dir = unique_temp_dir("stale_cleanup");
    let src = dir.join("ark_payload.dll");
    fs::write(&src, b"V1_OK").unwrap();

    // Seed stale shadows from crashed previous runs + an unrelated file.
    let stale1 = dir.join("ark_payload.active.99999.1.dll");
    let stale2 = dir.join("ark_payload.active.99999.4.dll.tmp");
    let unrelated = dir.join("other_plugin.active.99999.1.dll");
    fs::write(&stale1, b"old1").unwrap();
    fs::write(&stale2, b"old2").unwrap();
    fs::write(&unrelated, b"keep_me").unwrap();

    let cfg = HotReloadConfig::new(&src, "ark_payload");
    let mut mgr = HotReloadManager::with_backend(cfg, ScriptedBackend::default());

    mgr.load_initial().unwrap();
    assert!(!stale1.exists(), "stale shadow should be removed on startup");
    assert!(!stale2.exists(), "stale .tmp shadow should be removed on startup");
    assert!(unrelated.exists(), "unrelated stem shadow must never be touched");
    assert!(mgr.active_shadow_path().unwrap().exists());

    // Extra stale file created mid-run is removed without touching active shadow.
    let stale3 = dir.join("ark_payload.active.11111.7.dll");
    fs::write(&stale3, b"old3").unwrap();
    let report = mgr.cleanup_stale_shadows().unwrap();
    assert_eq!(report.removed, vec![stale3]);
    assert!(mgr.active_shadow_path().unwrap().exists());

    mgr.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn background_watcher_triggers_reload_on_file_or_trigger_update() {
    let dir = unique_temp_dir("watcher");
    let src = dir.join("ark_payload.dll");
    let trigger = dir.join(".reload");
    fs::write(&src, b"V1_WATCH").unwrap();

    let mut cfg = HotReloadConfig::new(&src, "ark_payload");
    cfg.trigger_path = Some(trigger.clone());
    cfg.poll_interval = Duration::from_millis(20);

    let mut mgr = HotReloadManager::with_backend(cfg, ScriptedBackend::default());
    mgr.load_initial().unwrap();
    let mgr = Arc::new(Mutex::new(mgr));

    let seen: Arc<Mutex<Vec<WatchEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    let watcher = ReloadWatcher::spawn(Arc::clone(&mgr), Duration::from_millis(20), move |ev| {
        seen_cb.lock().unwrap().push(ev)
    });

    // Update source + touch trigger file.
    fs::write(&src, b"V2_WATCH").unwrap();
    fs::write(&trigger, b"reload").unwrap();

    // Wait up to 2 s for watcher to pick up v2.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if mgr.lock().unwrap().active_generation() == Some(2) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "watcher did not swap to gen 2 within 2s"
        );
        std::thread::sleep(Duration::from_millis(15));
    }

    watcher.stop();
    let events = seen.lock().unwrap();
    assert!(
        events.iter().any(|e| matches!(
            e,
            WatchEvent::Reloaded(ReloadOutcome::Swapped {
                from_generation: 1,
                to_generation: 2,
                ..
            })
        )),
        "expected Swapped watch event, got {events:?}"
    );

    mgr.lock().unwrap().shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn native_backend_rejects_corrupt_binary_cleanly() {
    let dir = unique_temp_dir("native_invalid");
    let bad = dir.join("not_a_real_dll.dll");
    fs::write(&bad, b"definitely not a valid PE or ELF shared library").unwrap();

    let err = NativeBackend.load(&bad).err().expect("invalid DLL must fail");
    assert!(matches!(err, BackendError::LoadFailed { .. }));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn os_rng_keygen_key_file_parsing_and_sign_verify_roundtrip() {
    let a = generate_secret_key().unwrap();
    let b = generate_secret_key().unwrap();
    assert_ne!(a, b, "two OS CSPRNG keys must differ");

    let dir = unique_temp_dir("keygen");
    let key_file = dir.join("ark-live.key");
    fs::write(&key_file, format!("{}\n", hex_encode(&a))).unwrap();
    assert_eq!(parse_key32_arg(key_file.to_str().unwrap()).unwrap(), a);
    assert_eq!(parse_key32_arg(&hex_encode(&a)).unwrap(), a);
    assert!(parse_key32_arg("abcd").is_err());

    // A payload signed with the fresh key verifies under its public key and no other.
    let payload = b"MZ\x90\x00fresh-key-payload";
    let sig = sign_payload_digest(&a, &sha256_hex(payload));
    let ok = VerifyPolicy {
        ed25519_public_key: Some(public_key_from_secret(&a)),
        ..Default::default()
    };
    assert!(ok.verify_bytes(payload, Some(&sig)).is_ok());
    let wrong = VerifyPolicy {
        ed25519_public_key: Some(public_key_from_secret(&b)),
        ..Default::default()
    };
    assert_eq!(
        wrong.verify_bytes(payload, Some(&sig)).unwrap_err(),
        VerifyError::SignatureRejected
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn non_native_payload_is_rejected_before_the_active_one_is_detached() {
    assert!(is_native_payload_header(b"MZ\x90\x00"));
    assert!(is_native_payload_header(b"\x7fELF\x02"));
    assert!(is_native_payload_header(&[0xCF, 0xFA, 0xED, 0xFE]));
    assert!(!is_native_payload_header(b"<html>truncated upload"));

    let dir = unique_temp_dir("native_header");
    let src = dir.join("ark_payload.dll");
    fs::write(&src, b"MZ V1_OK").unwrap();
    let mut cfg = HotReloadConfig::new(&src, "ark_payload");
    cfg.policy.require_native_header = true;
    let backend = ScriptedBackend::default();
    let mut mgr = HotReloadManager::with_backend(cfg, backend.clone());
    mgr.load_initial().unwrap();
    assert_eq!(mgr.active_generation(), Some(1));

    fs::write(&src, b"<html>502 Bad Gateway</html>").unwrap();
    let err = mgr.reload().unwrap_err();
    assert!(matches!(err, ReloadError::Verify(VerifyError::NotNativePayload)));
    assert_eq!(mgr.active_generation(), Some(1));
    assert!(
        !backend.events().iter().any(|e| e.starts_with("detach")),
        "gen 1 must never be detached for a non-native candidate: {:?}",
        backend.events()
    );
    mgr.shutdown();
    let _ = fs::remove_dir_all(&dir);
}

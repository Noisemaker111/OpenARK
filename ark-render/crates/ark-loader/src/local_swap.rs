//! Local hot-swap: `openark dev` drops a signed `payload-v<N>.dll` + manifest into
//! `Win64/ark-payload/`, then writes `swap-now.txt` (the version, written last). This
//! watcher wakes on that directory change, verifies the payload exactly like a boot
//! candidate (Ed25519 manifest + sha256 of the bytes), and stages it for the existing
//! between-frames swap. Same version with different bytes swaps too (a dev rebuild).
//! Unsigned or tampered files are refused and logged; nothing loads without the key.
//! `tools/dev.ts` matches the `local swap ...` log lines below; keep them in step.
use std::path::Path;
use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FindFirstChangeNotificationW,
    FindNextChangeNotification,
};
use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};

use ark_loader_abi::shared::wide;
use ark_loader_abi::{LOADER_ABI_V1, LOADER_VERSION, UPDATE_SWAPPING};

use crate::host_abi::{HAS_PENDING_SWAP, UPDATE_STATE};
use crate::{diag_event, lifecycle, log, updater, verify};

pub(crate) const TRIGGER: &str = "swap-now.txt";

/// What to do with a verified candidate, given the active payload.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Swap,
    Same,
    Older,
}

/// A version marked failed is retried: the trigger is an explicit request, and a fixed
/// dev rebuild keeps the same version code as the build that crashed.
pub(crate) fn decide(cand_ver: u64, cand_sha: &str, active_ver: u64, active_sha: Option<&str>) -> Decision {
    if cand_ver < active_ver {
        Decision::Older
    } else if cand_ver == active_ver && active_sha == Some(cand_sha) {
        Decision::Same
    } else {
        Decision::Swap
    }
}

/// Result of one trigger check (returned for tests; the log lines are the live signal).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    NoTrigger,
    BadTrigger,
    Refused,
    Staged,
    Skipped(Decision),
}

pub(crate) fn start(pdir: &Path) {
    let pdir = pdir.to_path_buf();
    let _ = std::thread::Builder::new().name("ark-loader-local-swap".into()).spawn(move || watch(&pdir));
}

fn watch(pdir: &Path) {
    let dir_w = wide(&pdir.to_string_lossy());
    let h = unsafe {
        FindFirstChangeNotificationW(dir_w.as_ptr(), 0, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE)
    };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        log("loader: local swap watcher unavailable (FindFirstChangeNotificationW failed)");
        return;
    }
    log(&format!("loader: local swap watcher on {}", pdir.display()));
    check(pdir);
    loop {
        if unsafe { WaitForSingleObject(h, INFINITE) } != 0 {
            break;
        }
        check(pdir);
        if unsafe { FindNextChangeNotification(h) } == 0 {
            log("loader: local swap watcher stopped (FindNextChangeNotification failed)");
            break;
        }
    }
}

fn check(pdir: &Path) {
    match verify::baked_pubkey() {
        Ok(k) => {
            check_with(pdir, &k);
        }
        Err(e) => {
            if pdir.join(TRIGGER).is_file() {
                let _ = std::fs::remove_file(pdir.join(TRIGGER));
                log(&format!("loader: local swap REFUSED: baked key invalid ({e})"));
            }
        }
    }
}

pub(crate) fn check_with(pdir: &Path, pubkey: &[u8; 32]) -> Outcome {
    let trigger = pdir.join(TRIGGER);
    let Ok(raw) = std::fs::read_to_string(&trigger) else { return Outcome::NoTrigger };
    let _ = std::fs::remove_file(&trigger);
    let Ok(ver) = raw.trim().parse::<u64>() else {
        log(&format!("loader: local swap ignored: {TRIGGER} holds {:?}, not a version", raw.trim()));
        return Outcome::BadTrigger;
    };
    let cand = match updater::load_local_verified(pdir, ver, pubkey, LOADER_VERSION, LOADER_ABI_V1) {
        Ok(c) => c,
        Err(why) => {
            log(&format!("loader: local swap REFUSED v{ver}: {why}"));
            diag_event("payload_refused", &format!("local swap v{ver}: {why}"), &format!("\"version\":{ver}"));
            return Outcome::Refused;
        }
    };
    let mut rt = lifecycle::runtime().lock().unwrap();
    let active_ver = rt.state.active_version;
    let active_sha = rt.active_payload.as_ref().map(|p| p.manifest.sha256.clone());
    let decision = decide(ver, &cand.manifest.sha256, active_ver, active_sha.as_deref());
    match decision {
        Decision::Swap => {
            let retry = if rt.state.is_failed(ver) { " (was marked failed; explicit retry)" } else { "" };
            rt.state.failed_versions.retain(|&v| v != ver);
            log(&format!(
                "loader: local swap staged v{ver} (sha256 {}) replacing v{active_ver}{retry}; swaps between frames",
                &cand.manifest.sha256[..12]
            ));
            diag_event("payload_local_swap", &format!("v{active_ver} -> v{ver}"), &format!("\"version\":{ver}"));
            rt.staged_swap = Some(cand);
            UPDATE_STATE.store(UPDATE_SWAPPING, Ordering::Release);
            HAS_PENDING_SWAP.store(true, Ordering::Release);
            return Outcome::Staged;
        }
        Decision::Same => log(&format!("loader: local swap skipped: v{ver} with the same bytes is already active")),
        Decision::Older => log(&format!("loader: local swap skipped: v{ver} is older than active v{active_ver}")),
    }
    Outcome::Skipped(decision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::{payload_dll_path, payload_manifest_path};
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn swaps_newer_and_same_version_rebuilds_only() {
        assert_eq!(decide(1012, "b", 1011, Some("a")), Decision::Swap);
        assert_eq!(decide(1012, "b", 1012, Some("a")), Decision::Swap);
        assert_eq!(decide(1012, "a", 1012, Some("a")), Decision::Same);
        assert_eq!(decide(1010, "b", 1011, Some("a")), Decision::Older);
        assert_eq!(decide(1012, "b", 0, None), Decision::Swap);
    }

    fn write_signed(dir: &Path, sk: &SigningKey, ver: u64, dll: &[u8]) {
        let mut m = verify::Manifest {
            version: ver,
            sha256: verify::sha256_hex(dll),
            size: dll.len() as u64,
            abi: 1,
            min_loader: 1,
            built_at: 1796670000,
            note: "dev test".into(),
            sig: String::new(),
            url: String::new(),
        };
        let msg = verify::canonical_message(&m).unwrap();
        m.sig = sk.sign(msg.as_bytes()).to_bytes().iter().map(|b| format!("{b:02x}")).collect();
        std::fs::write(payload_dll_path(dir, ver), dll).unwrap();
        std::fs::write(payload_manifest_path(dir, ver), verify::serialize_manifest_json(&m)).unwrap();
    }

    /// Proof for a real `openark dev` staging folder, signed with the PC-only key:
    /// `ARK_LOCAL_SWAP_DIR=<Win64>/ark-payload cargo test -p ark-loader -- --ignored real_staged`.
    /// Consumes that folder's `swap-now.txt` exactly like the in-game watcher would.
    #[test]
    #[ignore]
    fn real_staged_folder_verifies_with_baked_key() {
        let dir = std::path::PathBuf::from(std::env::var("ARK_LOCAL_SWAP_DIR").expect("set ARK_LOCAL_SWAP_DIR"));
        let pk = verify::baked_pubkey().unwrap();
        assert_eq!(check_with(&dir, &pk), Outcome::Staged);
        let mut rt = lifecycle::runtime().lock().unwrap();
        let staged = rt.staged_swap.take().unwrap();
        println!("staged v{} sha256 {}", staged.manifest.version, &staged.manifest.sha256[..12]);
        HAS_PENDING_SWAP.store(false, Ordering::Release);
    }

    /// One test owns the process-wide runtime: trigger handling end to end on a temp dir.
    #[test]
    fn trigger_stages_signed_payload_and_refuses_tampered_or_foreign_key() {
        let dir = std::env::temp_dir().join(format!("ark-loader-local-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pk = sk.verifying_key().to_bytes();
        let trigger = dir.join(TRIGGER);

        assert_eq!(check_with(&dir, &pk), Outcome::NoTrigger);

        std::fs::write(&trigger, "not-a-version").unwrap();
        assert_eq!(check_with(&dir, &pk), Outcome::BadTrigger);
        assert!(!trigger.exists(), "trigger is consumed even when malformed");

        // Signed by another key -> refused, nothing staged.
        write_signed(&dir, &SigningKey::from_bytes(&[9u8; 32]), 1012, b"dev-build-a");
        std::fs::write(&trigger, "1012\n").unwrap();
        assert_eq!(check_with(&dir, &pk), Outcome::Refused);
        assert!(lifecycle::runtime().lock().unwrap().staged_swap.is_none());

        // Tampered bytes after signing -> refused.
        write_signed(&dir, &sk, 1012, b"dev-build-a");
        std::fs::write(payload_dll_path(&dir, 1012), b"dev-build-X").unwrap();
        std::fs::write(&trigger, "1012").unwrap();
        assert_eq!(check_with(&dir, &pk), Outcome::Refused);

        // Correctly signed -> staged for the between-frames swap; failed mark cleared.
        write_signed(&dir, &sk, 1012, b"dev-build-a");
        lifecycle::runtime().lock().unwrap().state.mark_failed(1012);
        std::fs::write(&trigger, "1012").unwrap();
        assert_eq!(check_with(&dir, &pk), Outcome::Staged);
        assert!(!trigger.exists());
        {
            let mut rt = lifecycle::runtime().lock().unwrap();
            let staged = rt.staged_swap.take().expect("staged");
            assert_eq!(staged.manifest.version, 1012);
            assert!(!rt.state.is_failed(1012));
            // Pretend it went live, then a same-bytes trigger is a no-op.
            rt.state.active_version = 1012;
            rt.active_payload = Some(staged);
        }
        assert!(HAS_PENDING_SWAP.swap(false, Ordering::AcqRel));
        std::fs::write(&trigger, "1012").unwrap();
        assert_eq!(check_with(&dir, &pk), Outcome::Skipped(Decision::Same));

        // Rebuild with the same version code but new bytes -> staged again.
        write_signed(&dir, &sk, 1012, b"dev-build-b");
        std::fs::write(&trigger, "1012").unwrap();
        assert_eq!(check_with(&dir, &pk), Outcome::Staged);

        // Older than active -> skipped.
        write_signed(&dir, &sk, 1005, b"old-release");
        std::fs::write(&trigger, "1005").unwrap();
        assert_eq!(check_with(&dir, &pk), Outcome::Skipped(Decision::Older));

        {
            let mut rt = lifecycle::runtime().lock().unwrap();
            rt.staged_swap = None;
            rt.active_payload = None;
            rt.state = Default::default();
        }
        HAS_PENDING_SWAP.store(false, Ordering::Release);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

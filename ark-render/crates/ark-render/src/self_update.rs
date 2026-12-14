//! The payload brings itself up to the server's version (Stage 93). When a server says it wants
//! payload v<N> (`arkmods ping v<N>` / `payload v<N>`, livemods `sync.rs`) and this is older, the
//! loader is asked first (`host::request_update`); OpenARK's `d3d11.dll` only fetches with
//! `-arkupdates`, which no launcher passes, so unless the loader starts a fetch this downloads the
//! server's signed payload from the panel feed (`/api/client/payload/v/<N>/{manifest,dll}`, kept
//! on the latest release by `panel/src/client_feed.rs`) into `Win64/ark-payload/` and writes
//! `swap-now.txt` last. The loader's local-swap watcher (`ark-loader/src/local_swap.rs`) verifies
//! the owner's Ed25519 signature and the bytes, then swaps between frames, as `openark dev` and
//! the app's `update live` do. Nothing unsigned can load: this only moves files.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The highest version this process already went to fetch (one try per version).
static FETCHING: AtomicU64 = AtomicU64::new(0);
const MAX_MANIFEST: usize = 64 * 1024;
const MAX_DLL: usize = 64 * 1024 * 1024;

/// `version` and `sha256` of a signed payload manifest.
fn manifest_fields(json: &str) -> Option<(u64, String)> {
    let num = |key: &str| -> Option<u64> {
        let rest = &json[json.find(&format!("\"{key}\""))? + key.len() + 2..];
        let rest = rest[rest.find(':')? + 1..].trim_start();
        rest[..rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len())].parse().ok()
    };
    let sha = {
        let rest = &json[json.find("\"sha256\"")? + 8..];
        let rest = &rest[rest.find('"')? + 1..];
        rest[..rest.find('"')?].to_ascii_lowercase()
    };
    (sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit())).then_some((num("version")?, sha))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// The three files the loader's watcher reads, in the order they must land.
fn files(pdir: &Path, ver: u64) -> [PathBuf; 3] {
    [pdir.join(format!("payload-v{ver}.dll")), pdir.join(format!("payload-v{ver}.manifest.json")), pdir.join("swap-now.txt")]
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rename {}: {e}", path.display())
    })
}

/// Checks the fetched pair and stages it for the loader: DLL, manifest, then the trigger.
fn stage(pdir: &Path, ver: u64, manifest: &str, dll: &[u8]) -> Result<(), String> {
    let (mver, sha) = manifest_fields(manifest).ok_or("manifest has no version/sha256")?;
    if mver != ver {
        return Err(format!("manifest is v{mver}, wanted v{ver}"));
    }
    if sha256_hex(dll) != sha {
        return Err("DLL bytes do not match the manifest's sha256".into());
    }
    std::fs::create_dir_all(pdir).map_err(|e| format!("mkdir {}: {e}", pdir.display()))?;
    let [d, m, t] = files(pdir, ver);
    write_atomic(&d, dll)?;
    write_atomic(&m, manifest.as_bytes())?;
    write_atomic(&t, ver.to_string().as_bytes())
}

/// The server wants payload `wanted` and this one runs `have`: ask the loader, and fetch it
/// ourselves once when the loader does not start a fetch.
pub fn on_server_wants(wanted: u64, have: u64) {
    if wanted <= have {
        return;
    }
    let st = crate::host::request_update(wanted);
    if st == crate::host::UPDATE_CHECKING || st == crate::host::UPDATE_SWAPPING || FETCHING.fetch_max(wanted, Ordering::AcqRel) >= wanted {
        return;
    }
    // Without ShooterGame.pdb (Tiny) symbols come from `ark_symbols.bin`, which must match the
    // payload; the app's Update brings both, so this leaves it to the server's notice.
    if !crate::pdb_path().is_some_and(|p| p.is_file()) {
        crate::log(&format!("self-update: no ShooterGame.pdb here; payload v{wanted} comes with the app's Update (it carries the matching ark_symbols.bin)"));
        return;
    }
    crate::hud::activity::push_local(
        crate::hud::activity::ActivityKind::Payload,
        crate::hud::activity::ActivityState::Active,
        30_000,
        &format!("Updating OpenARK to {}...", ark_contracts::release::version_label(wanted)),
    );
    let pdir = crate::exe_dir().join("ark-payload");
    let _ = std::thread::Builder::new().name("openark-self-update".into()).spawn(move || {
        let base = format!("/api/client/payload/v/{wanted}");
        let r = crate::map::tiles::https_get(&format!("{base}/manifest"), MAX_MANIFEST)
            .and_then(|m| String::from_utf8(m).map_err(|_| "manifest is not UTF-8".to_string()))
            .and_then(|m| crate::map::tiles::https_get(&format!("{base}/dll"), MAX_DLL).map(|d| (m, d)))
            .and_then(|(m, d)| stage(&pdir, wanted, &m, &d));
        match r {
            Ok(()) => crate::log(&format!("self-update: staged signed payload v{wanted} for the loader's live swap")),
            Err(e) => {
                crate::log(&format!("self-update: payload v{wanted} not staged: {e}"));
                crate::diag::event("self_update_failed", &e, &format!("\"wanted\":{wanted}"));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_dll_then_manifest_then_trigger_only_when_the_bytes_match() {
        let dir = std::env::temp_dir().join(format!("self-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dll = b"MZ payload bytes";
        let sha = sha256_hex(dll);
        let manifest = format!("{{\n  \"version\": 1014,\n  \"sha256\": \"{sha}\",\n  \"size\": 16,\n  \"sig\": \"00\"\n}}\n");
        assert_eq!(manifest_fields(&manifest), Some((1014, sha.clone())));

        assert!(stage(&dir, 1015, &manifest, dll).unwrap_err().contains("wanted v1015"));
        assert!(stage(&dir, 1014, &manifest, b"other bytes").unwrap_err().contains("sha256"));
        assert!(!dir.join("swap-now.txt").exists(), "nothing staged for a bad pair");

        stage(&dir, 1014, &manifest, dll).unwrap();
        let [d, m, t] = files(&dir, 1014);
        assert_eq!(std::fs::read(d).unwrap(), dll);
        assert_eq!(std::fs::read_to_string(m).unwrap(), manifest);
        assert_eq!(std::fs::read_to_string(t).unwrap(), "1014");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

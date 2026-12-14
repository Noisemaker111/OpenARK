//! Anonymous SteamCMD downloads of ASE Workshop items (Path B).
//!
//! Steam's own client skips Workshop downloads while ARK is uninstalled, and
//! the cached-manifest CDN path needs Steam to have cached the item first.
//! SteamCMD needs neither: `+login anonymous +workshop_download_item 346110
//! <id> ...` fetches any public Workshop item with no account at all
//! (measured 2026-12-12: two mods "Success" in 5.1 s). Valve's
//! `steamcmd.zip` is bootstrapped into `%LOCALAPPDATA%\OpenARK\steamcmd`
//! (`OPENARK_STEAMCMD_DIR` overrides the folder) on first need, one SteamCMD
//! process serves a whole batch, and each `Success. Downloaded item` line is
//! progress for one mod.
//!
//! Shared by the installer (join-time `mods install`) and the in-game payload
//! (`modsync`'s live-add fallback when Steam itself will not download).

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const STEAMCMD_ZIP_URL: &str = "https://steamcdn-a.akamaihd.net/client/installer/steamcmd.zip";
#[cfg(windows)]
const MAX_ZIP_BYTES: u64 = 64 * 1024 * 1024;
/// Every SteamCMD run's full output, in the SteamCMD folder (overwritten per run).
pub const LAST_RUN_LOG: &str = "openark-last-run.log";

/// SteamCMD install folder: `OPENARK_STEAMCMD_DIR`, else
/// `%LOCALAPPDATA%\OpenARK\steamcmd`, else a temp folder.
pub fn steamcmd_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OPENARK_STEAMCMD_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(base).join("OpenARK").join("steamcmd");
    }
    std::env::temp_dir().join("openark-steamcmd")
}

pub fn steamcmd_exe(dir: &Path) -> PathBuf {
    dir.join("steamcmd.exe")
}

/// Workshop content tree for one item inside a SteamCMD folder:
/// `<dir>/steamapps/workshop/content/346110/<id>`.
pub fn content_dir(dir: &Path, id: u64) -> PathBuf {
    dir.join("steamapps/workshop/content/346110").join(id.to_string())
}

/// True when the SteamCMD tree holds a real mod (`mod.info` present).
pub fn tree_ready(dir: &Path, id: u64) -> bool {
    let tree = content_dir(dir, id);
    ["WindowsNoEditor", "LinuxNoEditor"]
        .iter()
        .any(|d| tree.join(d).join("mod.info").is_file())
}

/// The mod id from one `Success. Downloaded item <id> ...` output line.
pub fn parse_success_id(line: &str) -> Option<u64> {
    let rest = line.split("Success. Downloaded item").nth(1)?;
    let digits: String = rest.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok().filter(|&id| id > 0)
}

/// Every downloaded item id in a full SteamCMD transcript, in order, de-duplicated.
pub fn parse_downloaded_items(output: &str) -> Vec<u64> {
    let mut seen: Vec<u64> = Vec::new();
    for line in output.lines() {
        if let Some(id) = parse_success_id(line) {
            if !seen.contains(&id) {
                seen.push(id);
            }
        }
    }
    seen
}

/// Download Valve's `steamcmd.zip` into `dir` and unpack it there (first need only).
pub fn ensure_steamcmd(dir: &Path) -> Result<PathBuf, String> {
    let exe = steamcmd_exe(dir);
    if exe.is_file() {
        return Ok(exe);
    }
    let zip = download_zip().map_err(|e| format!("Could not download SteamCMD from Steam ({e})."))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    extract_zip(&zip, dir).map_err(|e| format!("Could not unpack SteamCMD: {e}"))?;
    if exe.is_file() {
        Ok(exe)
    } else {
        Err(format!("SteamCMD download did not contain steamcmd.exe ({}).", dir.display()))
    }
}

#[cfg(windows)]
fn download_zip() -> Result<Vec<u8>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(true)
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .build()
        .into();
    agent
        .get(STEAMCMD_ZIP_URL)
        .header("User-Agent", "OpenARK-launcher")
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .with_config()
        .limit(MAX_ZIP_BYTES)
        .read_to_vec()
        .map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn download_zip() -> Result<Vec<u8>, String> {
    Err("SteamCMD downloads are only available on Windows.".into())
}

/// Minimal ZIP reader for Valve's bundle: stored/deflated entries from the
/// central directory, names kept inside `dest` (no absolute or `..` paths).
pub fn extract_zip(zip: &[u8], dest: &Path) -> Result<(), String> {
    let u16_at = |o: usize| zip.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]])).ok_or_else(|| "truncated zip".to_string());
    let u32_at = |o: usize| zip.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).ok_or_else(|| "truncated zip".to_string());
    // End of central directory: last 22 bytes plus an optional comment.
    let eocd = zip
        .windows(4)
        .rposition(|w| w == [0x50, 0x4b, 0x05, 0x06])
        .ok_or("not a zip file")?;
    let count = u16_at(eocd + 10)? as usize;
    let mut at = u32_at(eocd + 16)? as usize;
    for _ in 0..count {
        if u32_at(at)? != 0x0201_4b50 {
            return Err("bad zip directory".into());
        }
        let method = u16_at(at + 10)?;
        let stored = u32_at(at + 20)? as usize;
        let name_len = u16_at(at + 28)? as usize;
        let extra_len = u16_at(at + 30)? as usize;
        let comment_len = u16_at(at + 32)? as usize;
        let local = u32_at(at + 42)? as usize;
        let name = String::from_utf8_lossy(zip.get(at + 46..at + 46 + name_len).ok_or("truncated zip entry")?).into_owned();
        at += 46 + name_len + extra_len + comment_len;
        let rel = safe_rel(&name);
        let Some(rel) = rel else { continue };
        if name.ends_with('/') || name.ends_with('\\') {
            std::fs::create_dir_all(dest.join(&rel)).map_err(|e| e.to_string())?;
            continue;
        }
        if u32_at(local)? != 0x0403_4b50 {
            return Err("bad zip entry".into());
        }
        let data_at = local + 30 + u16_at(local + 26)? as usize + u16_at(local + 28)? as usize;
        let raw = zip.get(data_at..data_at + stored).ok_or("truncated zip entry")?;
        let data = match method {
            0 => raw.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec(raw).map_err(|e| format!("zip inflate: {e:?}"))?,
            m => return Err(format!("zip entry uses unsupported compression {m}")),
        };
        let to = dest.join(&rel);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&to, data).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn safe_rel(name: &str) -> Option<PathBuf> {
    let norm = name.replace('\\', "/");
    if norm.starts_with('/') || norm.contains(':') || norm.split('/').any(|p| p == "..") {
        return None;
    }
    let rel = PathBuf::from(norm);
    rel.components().count().gt(&0).then_some(rel)
}

/// Which wanted items SteamCMD must actually fetch: the tree is absent, or a
/// non-empty advertised GUID hash does not match the tree's `modmeta.info`
/// GUID (Stage 59: a stale cached tree must not satisfy a join, and a matching
/// tree must never cost a process spawn or a byte).
pub fn batch_missing(dir: &Path, wanted: &[(u64, String)]) -> Vec<u64> {
    wanted
        .iter()
        .filter(|(id, hash)| {
            !tree_ready(dir, *id)
                || !crate::modcache::version_ok(hash, crate::modcache::steamcmd_tree_guid(dir, *id).as_deref())
        })
        .map(|(id, _)| *id)
        .collect()
}

/// Download every missing item in one anonymous SteamCMD run. `on_progress`
/// fires with each mod id as its `Success.` line lands. Returns the content
/// tree per downloaded (or already-present) item; ids SteamCMD failed on are
/// simply absent. `Err` only when SteamCMD itself could not run.
pub fn download_batch(dir: &Path, ids: &[u64], on_progress: &dyn Fn(u64)) -> Result<BTreeMap<u64, PathBuf>, String> {
    let wanted: Vec<(u64, String)> = ids.iter().map(|&id| (id, String::new())).collect();
    download_batch_versions(dir, &wanted, on_progress)
}

/// [`download_batch`] with advertised GUID hashes: an item whose cached tree
/// already carries the wanted GUID is returned without starting SteamCMD at
/// all (zero network), and a stale tree re-downloads to the current version.
pub fn download_batch_versions(
    dir: &Path,
    wanted: &[(u64, String)],
    on_progress: &dyn Fn(u64),
) -> Result<BTreeMap<u64, PathBuf>, String> {
    let ids: Vec<u64> = wanted.iter().map(|(id, _)| *id).collect();
    let mut done: BTreeMap<u64, PathBuf> = BTreeMap::new();
    let missing: Vec<u64> = batch_missing(dir, wanted);
    for id in &ids {
        if tree_ready(dir, *id) {
            done.insert(*id, content_dir(dir, *id));
        }
    }
    if missing.is_empty() {
        return Ok(done);
    }
    let exe = ensure_steamcmd(dir)?;
    // A fresh SteamCMD folder updates itself on its first run and that process can exit
    // without running the batch ("Update complete, launching...", exit 7; Dec 14 2026).
    // One more run then downloads.
    let mut runs = 1;
    let mut last = run_once(&exe, dir, &missing, on_progress)?;
    if !missing.iter().any(|&id| tree_ready(dir, id)) && should_retry(&last) {
        runs += 1;
        last = run_once(&exe, dir, &missing, on_progress)?;
    }
    for id in &ids {
        if tree_ready(dir, *id) {
            done.insert(*id, content_dir(dir, *id));
        }
    }
    if done.is_empty() {
        let hint = last
            .stderr
            .lines()
            .chain(last.stdout_tail.lines())
            .rev()
            .find(|l| l.contains("ERROR") || l.contains("error"))
            .unwrap_or("no mod was downloaded");
        let tail = |t: &str| t.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
        return Err(format!(
            "SteamCMD (anonymous) failed: {hint} (exit {}; {} run(s); last output {:?}; stderr {:?}).",
            last.status,
            runs,
            tail(&last.stdout_tail),
            tail(&last.stderr)
        ));
    }
    Ok(done)
}

/// What one SteamCMD process did.
struct RunOutcome {
    status: String,
    success: bool,
    downloaded: usize,
    stderr: String,
    /// Last stdout lines, for the error hint and the self-update check.
    stdout_tail: String,
}

/// Retry once when a run delivered nothing and either failed or only updated SteamCMD.
fn should_retry(r: &RunOutcome) -> bool {
    r.downloaded == 0 && (!r.success || r.stdout_tail.contains("Update complete"))
}

fn run_once(exe: &Path, dir: &Path, missing: &[u64], on_progress: &dyn Fn(u64)) -> Result<RunOutcome, String> {
    let mut cmd = Command::new(exe);
    cmd.current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // SteamCMD is a console program: without this, a run from the game or the GUI app
    // opens a console window over it.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.arg("+login").arg("anonymous");
    for id in missing {
        cmd.arg("+workshop_download_item").arg(crate::ASE_APP_ID.to_string()).arg(id.to_string());
    }
    cmd.arg("+quit");
    let mut child = cmd.spawn().map_err(|e| format!("Could not start SteamCMD ({}): {e}", exe.display()))?;
    // Drain stderr beside stdout so a chatty SteamCMD can never deadlock on a full pipe.
    let mut stderr = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(s) = stderr.as_mut() {
            let mut line = String::new();
            let mut reader = BufReader::new(s);
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                text.push_str(&line);
                line.clear();
            }
        }
        text
    });
    let mut seen: Vec<u64> = Vec::new();
    let mut all = String::new();
    let mut tail: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Some(id) = parse_success_id(&line) {
                if !seen.contains(&id) {
                    seen.push(id);
                    on_progress(id);
                }
            }
            all.push_str(&line);
            all.push('\n');
            if tail.len() == 20 {
                tail.pop_front();
            }
            tail.push_back(line);
        }
    }
    let status = child.wait().map_err(|e| format!("SteamCMD failed to finish: {e}"))?;
    let stderr = err_thread.join().unwrap_or_default();
    // The whole run beside SteamCMD, for "why did my mod not download" on a player's PC.
    let _ = std::fs::write(dir.join(LAST_RUN_LOG), format!("exit {status}\n--- stdout\n{all}--- stderr\n{stderr}"));
    Ok(RunOutcome {
        status: status.to_string(),
        success: status.success(),
        downloaded: seen.len(),
        stderr,
        stdout_tail: tail.into_iter().collect::<Vec<_>>().join("\n"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_success_lines_into_per_mod_progress() {
        let out = "\
Connecting anonymously to Steam Public...OK\r\n\
Success. Downloaded item 562231559 : /x/steamapps/workshop/content/346110/562231559 (12345 bytes)\r\n\
ERROR! Failed to download item 999: No connection\r\n\
Success. Downloaded item 1404697612\r\n\
Success. Downloaded item 562231559 again\r\n\
Downloaded item 42 without the success prefix\r\n";
        assert_eq!(parse_downloaded_items(out), vec![562_231_559, 1_404_697_612]);
        assert_eq!(parse_success_id("  Success. Downloaded item 2863707757"), Some(2_863_707_757));
        assert_eq!(parse_success_id("Success. Downloaded item"), None);
        assert_eq!(parse_success_id("ERROR! Downloaded item 5"), None);
    }

    #[test]
    fn dir_override_and_content_layout_match_steamcmd() {
        let dir = Path::new("C:/sc");
        assert_eq!(content_dir(dir, 42), PathBuf::from("C:/sc/steamapps/workshop/content/346110/42"));
        // SAFETY: only this test touches OPENARK_STEAMCMD_DIR.
        unsafe { std::env::set_var("OPENARK_STEAMCMD_DIR", "C:/sc-env") };
        assert_eq!(steamcmd_dir(), PathBuf::from("C:/sc-env"));
        unsafe { std::env::remove_var("OPENARK_STEAMCMD_DIR") };
    }

    fn fstring(b: &mut Vec<u8>, s: &str) {
        b.extend(((s.len() + 1) as u32).to_le_bytes());
        b.extend(s.as_bytes());
        b.push(0);
    }

    /// Stage 59: a cached tree with the advertised GUID is not re-downloaded;
    /// a stale or absent tree is, and an empty hash keeps the legacy
    /// presence-only behaviour.
    #[test]
    fn batch_missing_skips_only_version_matching_trees() {
        let guid = "3B9811E442673A835CFFB4ABA96D186D";
        let root = std::env::temp_dir().join(format!("openark-steamcmd-batch-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _ = std::fs::remove_dir_all(&root);
        let tree = content_dir(&root, 1428596566).join("WindowsNoEditor");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join("mod.info"), b"info").unwrap();
        let mut meta = Vec::new();
        fstring(&mut meta, "GUID");
        fstring(&mut meta, guid);
        std::fs::write(tree.join("modmeta.info"), &meta).unwrap();
        let wanted = |hash: &str| vec![(1428596566u64, hash.to_string())];
        assert!(batch_missing(&root, &wanted(guid)).is_empty(), "matching GUID: no fetch");
        assert!(batch_missing(&root, &wanted("")).is_empty(), "no hash advertised: presence suffices");
        assert_eq!(batch_missing(&root, &wanted("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")), vec![1428596566], "stale GUID: fetch latest");
        assert_eq!(batch_missing(&root, &[(999u64, guid.to_string())]), vec![999], "absent tree: fetch");
        // A matching batch returns the tree without ever starting SteamCMD
        // (no steamcmd.exe exists under `root`, so a spawn would fail).
        let done = download_batch_versions(&root, &wanted(guid), &|_| {}).unwrap();
        assert_eq!(done.keys().copied().collect::<Vec<_>>(), vec![1428596566]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Hand-built stored-entry zip: extraction keeps names inside the folder.
    #[test]
    fn extracts_a_zip_and_rejects_traversal() {
        fn entry(name: &str, data: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes()); // version
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&0u16.to_le_bytes()); // stored
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes()); // crc
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);
            out
        }
        fn central(name: &str, len: usize, local: u32) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(len as u32).to_le_bytes());
            out.extend_from_slice(&(len as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&local.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out
        }
        let first = entry("steamcmd.exe", b"MZ-fake");
        let second_at = first.len() as u32;
        let second = entry("../evil.txt", b"nope");
        let cd_at = (first.len() + second.len()) as u32;
        let mut zip = first;
        zip.extend_from_slice(&second);
        zip.extend_from_slice(&central("steamcmd.exe", 7, 0));
        zip.extend_from_slice(&central("../evil.txt", 4, second_at));
        zip.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&2u16.to_le_bytes());
        zip.extend_from_slice(&2u16.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&cd_at.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());

        let root = std::env::temp_dir().join(format!("openark-steamcmd-zip-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        extract_zip(&zip, &root).unwrap();
        assert_eq!(std::fs::read(root.join("steamcmd.exe")).unwrap(), b"MZ-fake");
        assert!(!root.parent().unwrap().join("evil.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_run_that_only_updated_steamcmd_or_failed_empty_is_retried_once() {
        let r = |success: bool, downloaded: usize, tail: &str| RunOutcome {
            status: String::new(),
            success,
            downloaded,
            stderr: String::new(),
            stdout_tail: tail.into(),
        };
        assert!(should_retry(&r(false, 0, "[----] Extracting package...")));
        assert!(should_retry(&r(true, 0, "[----] Update complete, launching...")));
        assert!(!should_retry(&r(true, 0, "Connecting anonymously to Steam Public...OK")), "a clean run that found nothing is final");
        assert!(!should_retry(&r(false, 1, "")), "a run that delivered a mod is never repeated");
    }
}

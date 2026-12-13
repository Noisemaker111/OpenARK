//! Before a join, gets the client the exact mods the server runs, through the game's own
//! Workshop code, so `open <ip>` never lands on a server whose mods the client lacks.
//!
//! The server lists its mods in its Steam rules (`MOD0_s = <id>:<hash>`, `MOD1_s`, ...,
//! answered on the Query Port). For each one the client calls the online subsystem's
//! `SubscribeAndInstall` (what the in-game server browser uses: Steam subscribes,
//! downloads, and `FSteamWorkshop` copies it into `Content\Mods`) and waits on
//! `GetModInstallStatus` until every mod reads `IS_Ready`. Both are virtual methods of
//! `IOnlineSubsystem`; their slots are found by matching the PDB's function addresses
//! in the live object's vtable, so a patch that moves them changes nothing here.
//!
//! Everything that touches the network (DNS, the rules and info queries) runs on a background thread through [`lookup`]; the game thread only reads its result.
pub mod modinfo;
pub mod ready;
use core::ffi::c_void;
use std::collections::HashMap;
use std::io::Read;
use std::net::{SocketAddrV4, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type GetSubsystem = unsafe extern "system" fn(*const u64) -> *mut c_void;
type Subscribe = unsafe extern "system" fn(*mut c_void, u64) -> bool;
type Status = unsafe extern "system" fn(*mut c_void, u64, *mut i32, *mut u64, *mut u64);

const IS_READY: i32 = 1;
const IS_FAILED: i32 = 7;
/// Without any download progress for this long, Steam isn't going to deliver; the join
/// goes ahead and the server's own mod check says what is missing.
const STALL: Duration = Duration::from_secs(180);
/// `.z` chunked-zlib header signature used by ARK's Steam Workshop uploads.
const Z_SIGNATURE: u64 = 0x9E2A83C1;
/// How long Workshop files must stay unchanged (when Steam doesn't report `got >= total`)
/// before our in-game unpacker reads them.
const UNPACK_STABLE_DELAY: Duration = Duration::from_millis(1500);
/// Throttle for probing Steam's Workshop directory from the game thread.
const UNPACK_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Maximum retries if an in-game unpack hits a transient I/O error (e.g. Steam finishing a write).
const UNPACK_MAX_RETRIES: u8 = 3;
const UNPACK_RETRY_BACKOFF: Duration = Duration::from_secs(2);

const SUBSCRIBE_IMPLS: [&str; 3] = [
    "?SubscribeAndInstall@FSteamEOSCompositeSubsystem@@UEAA_N_K@Z",
    "?SubscribeAndInstall@FOnlineSubsystemSteam@@UEAA_N_K@Z",
    "?SubscribeAndInstall@FOnlineSubsystemEOS@@UEAA_N_K@Z",
];
const STATUS_IMPLS: [&str; 3] = [
    "?GetModInstallStatus@FSteamEOSCompositeSubsystem@@UEAAX_KAEAW4ModItemStatus@@AEA_K2@Z",
    "?GetModInstallStatus@FOnlineSubsystemSteam@@UEAAX_KAEAW4ModItemStatus@@AEA_K2@Z",
    "?GetModInstallStatus@FOnlineSubsystemEOS@@UEAAX_KAEAW4ModItemStatus@@AEA_K2@Z",
];
pub const SYM_GET_SUBSYSTEM: &str = "?Get@IOnlineSubsystem@@SAPEAV1@AEBVFName@@@Z";

enum UnpackState {
    Pending,
    Done(usize),
    Err(String),
}

#[derive(Default)]
struct UnpackTracker {
    job: Option<Arc<Mutex<UnpackState>>>,
    retries: u8,
    retry_after: Option<Instant>,
    last_probe: Option<Instant>,
    /// Last observed `(file_count, total_bytes, mod_info_len)` and when it first stabilized.
    stable_sig: Option<((usize, u64, u64), Instant)>,
}

/// Steam downloading and installing a set of mods through the game's own Workshop code,
/// polled from the game thread, with an in-game pure-Rust `.z` fallback unpacker because
/// ARK's built-in `FSteamWorkshop` only unpacks downloaded Workshop mods on the Main Menu.
pub struct Install {
    pub mods: Vec<u64>,
    subsystem: *mut c_void,
    status: Status,
    started: Instant,
    progress: (Instant, u64, usize),
    unpacks: HashMap<u64, UnpackTracker>,
    did_unpack: bool,
}
unsafe impl Send for Install {}

pub enum Progress {
    Waiting { ready: usize, bytes: u64 },
    Ready { seconds: f64 },
    Failed(String),
}

/// Decompresses an ARK `.z` chunked-zlib file (byte-for-byte compatible with
/// `crates/panel/src/modinstall.rs::decompress_z`).
pub fn decompress_z(data: &[u8]) -> Result<Vec<u8>, String> {
    let u64_at = |o: usize| {
        data.get(o..o + 8)
            .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
            .ok_or("truncated .z header")
    };
    if u64_at(0)? != Z_SIGNATURE {
        return Err("not an ARK .z file".into());
    }
    let total = u64_at(24)? as usize;
    let mut chunks = Vec::new();
    let (mut at, mut sum) = (32usize, 0usize);
    while sum < total {
        let (c, u) = (u64_at(at)? as usize, u64_at(at + 8)? as usize);
        if u == 0 {
            return Err("empty .z chunk".into());
        }
        chunks.push(c);
        sum += u;
        at += 16;
    }
    let mut out = Vec::with_capacity(total);
    for c in chunks {
        let src = data.get(at..at + c).ok_or("truncated .z chunk")?;
        flate2::read::ZlibDecoder::new(src)
            .read_to_end(&mut out)
            .map_err(|e| e.to_string())?;
        at += c;
    }
    if out.len() != total {
        return Err(format!(".z unpacked to {} bytes, header says {total}", out.len()));
    }
    Ok(out)
}

fn fstring(out: &mut Vec<u8>, s: &str) {
    if s.is_empty() {
        out.extend_from_slice(&0u32.to_le_bytes());
    } else {
        out.extend_from_slice(&(s.len() as u32 + 1).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }
}

/// Parses the map names from `mod.info`: an FString (the mod's folder name), a count, then
/// that many FStrings.
pub fn mod_info_maps(info: &[u8]) -> Result<Vec<String>, String> {
    let mut at = 0usize;
    let read_u32 = |at: &mut usize| -> Result<u32, String> {
        let v = info
            .get(*at..*at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .ok_or("truncated mod.info")?;
        *at += 4;
        Ok(v)
    };
    let read_str = |at: &mut usize| -> Result<String, String> {
        let n = read_u32(at)? as usize;
        let s = info.get(*at..*at + n).ok_or("truncated mod.info")?;
        *at += n;
        Ok(String::from_utf8_lossy(s.strip_suffix(&[0]).unwrap_or(s)).into_owned())
    };
    let _name = read_str(&mut at)?;
    let n = read_u32(&mut at)?;
    (0..n).map(|_| read_str(&mut at)).collect()
}

/// Builds `<id>.mod` matching ARK's own Workshop installer byte-for-byte: id, empty title,
/// relative install path, map names, marker, then optional `modmeta.info`.
pub fn mod_file(id: u64, info: &[u8], meta: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let mut out = id.to_le_bytes().to_vec();
    fstring(&mut out, "");
    fstring(&mut out, &format!("../../../ShooterGame/Content/Mods/{id}"));
    let maps = mod_info_maps(info)?;
    out.extend_from_slice(&(maps.len() as u32).to_le_bytes());
    for m in &maps {
        fstring(&mut out, m);
    }
    out.extend_from_slice(&[0x33, 0xff, 0x22, 0xff, 0x02, 0x00, 0x00, 0x00]);
    match meta {
        Some(m) => {
            out.push(1);
            out.extend_from_slice(m);
        }
        None => out.push(0),
    }
    Ok(out)
}

/// Unpacks a Steam Workshop mod folder (`<steamapps>/workshop/content/346110/<id>`) into
/// `mods_dir/<id>/` and writes `mods_dir/<id>.mod` last via Windows-safe staging + replace.
pub fn unpack_workshop_mod(workshop_mod_dir: &Path, mods_dir: &Path, id: u64) -> Result<usize, String> {
    let src = ["WindowsNoEditor", "LinuxNoEditor"]
        .iter()
        .map(|d| workshop_mod_dir.join(d))
        .find(|p| p.join("mod.info").is_file())
        .ok_or("the download has no mod.info")?;
    let e = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(mods_dir).map_err(e)?;
    let staging = mods_dir.join(format!(".{id}.unpacking"));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(e)?;

    let write_tree = || -> Result<usize, String> {
        let mut files = 0usize;
        let mut stack = vec![PathBuf::new()];
        while let Some(rel) = stack.pop() {
            for entry in std::fs::read_dir(src.join(&rel)).map_err(e)? {
                let entry = entry.map_err(e)?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let path = rel.join(&name);
                if entry.file_type().map_err(e)?.is_dir() {
                    stack.push(path);
                    continue;
                }
                if name.ends_with(".uncompressed_size") {
                    continue;
                }
                let data = std::fs::read(entry.path()).map_err(e)?;
                let (path, data) = match name.strip_suffix(".z") {
                    Some(plain) => (
                        rel.join(plain),
                        decompress_z(&data).map_err(|m| format!("{}: {m}", path.display()))?,
                    ),
                    None => (path, data),
                };
                let to = staging.join(&path);
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent).map_err(e)?;
                }
                std::fs::write(to, data).map_err(e)?;
                files += 1;
            }
        }
        Ok(files)
    };

    let files = match write_tree() {
        Ok(n) => n,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(err);
        }
    };

    let info = match std::fs::read(src.join("mod.info")) {
        Ok(b) => b,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(err.to_string());
        }
    };
    let meta = std::fs::read(src.join("modmeta.info")).ok();
    let dot_mod = match mod_file(id, &info, meta.as_deref()) {
        Ok(b) => b,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(err);
        }
    };

    let dest = mods_dir.join(id.to_string());
    if dest.exists() {
        if let Err(err) = std::fs::remove_dir_all(&dest) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(err.to_string());
        }
    }
    if let Err(err) = std::fs::rename(&staging, &dest) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err.to_string());
    }

    let dot_mod_path = mods_dir.join(format!("{id}.mod"));
    let tmp = mods_dir.join(format!(".{id}.mod.tmp"));
    std::fs::write(&tmp, dot_mod).map_err(e)?;
    if dot_mod_path.exists() {
        let _ = std::fs::remove_file(&dot_mod_path);
    }
    if let Err(err) = std::fs::rename(&tmp, &dot_mod_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.to_string());
    }
    Ok(files)
}

/// Candidate Steam `steamapps` folders derived from `ShooterGame\Binaries\Win64` (5 ancestors
/// up -> `<SteamLib>\steamapps`) plus the default primary Steam install fallback.
pub fn workshop_steamapps_dirs(exe_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(steamapps) = exe_dir.ancestors().nth(5) {
        out.push(steamapps.to_path_buf());
    }
    let fallback = PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps");
    if !out
        .iter()
        .any(|p| p.to_string_lossy().eq_ignore_ascii_case(&fallback.to_string_lossy()))
    {
        out.push(fallback);
    }
    out
}

fn find_workshop_mod_dir(exe_dir: &Path, id: u64) -> Option<(PathBuf, PathBuf)> {
    let id_s = id.to_string();
    for steamapps in workshop_steamapps_dirs(exe_dir) {
        let mod_dir = steamapps.join("workshop").join("content").join("346110").join(&id_s);
        if mod_dir.join("WindowsNoEditor").join("mod.info").is_file()
            || mod_dir.join("LinuxNoEditor").join("mod.info").is_file()
        {
            return Some((steamapps, mod_dir));
        }
    }
    None
}

fn has_active_steam_download(steamapps: &Path, id: u64) -> bool {
    let dl_dir = steamapps
        .join("workshop")
        .join("downloads")
        .join("346110")
        .join(id.to_string());
    std::fs::read_dir(dl_dir).is_ok_and(|mut it| it.next().is_some())
}

fn workshop_tree_fingerprint(mod_dir: &Path) -> Option<(usize, u64, u64)> {
    let src = ["WindowsNoEditor", "LinuxNoEditor"]
        .iter()
        .map(|d| mod_dir.join(d))
        .find(|p| p.join("mod.info").is_file())?;
    let info_len = std::fs::metadata(src.join("mod.info")).ok()?.len();
    let mut files = 0usize;
    let mut total_bytes = 0u64;
    let mut stack = vec![src];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".tmp") || name.ends_with(".part") {
                return None;
            }
            let ft = entry.file_type().ok()?;
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                files += 1;
                total_bytes = total_bytes.saturating_add(entry.metadata().ok()?.len());
            }
        }
    }
    Some((files, total_bytes, info_len))
}

fn mods_dir() -> Option<PathBuf> {
    let dir = crate::exe_dir();
    let sg = dir.parent().and_then(|p| p.parent())?;
    Some(sg.join("Content").join("Mods"))
}

pub fn local_mod_installed_in(mods_dir: &Path, id: u64) -> bool {
    mods_dir.join(format!("{id}.mod")).is_file()
        && mods_dir.join(id.to_string()).join("mod.info").is_file()
}

fn local_mod_installed(id: u64) -> bool {
    mods_dir().is_some_and(|d| local_mod_installed_in(&d, id))
}

impl Install {
    /// Asks Steam for every mod in `mods` (already installed ones come back ready).
    pub fn start(mods: Vec<u64>) -> Result<Install, String> {
        let subsystem = subsystem().ok_or("no online subsystem")?;
        let syms = crate::symbols().ok_or("no symbols")?;
        let base = crate::exe_base();
        let addrs = |names: &[&str]| names.iter().filter_map(|n| syms.rva(n)).map(|r| base + r as usize).collect::<Vec<_>>();
        let (Some(sub), Some(stat)) = (vtable_fn(subsystem, &addrs(&SUBSCRIBE_IMPLS)), vtable_fn(subsystem, &addrs(&STATUS_IMPLS))) else {
            return Err("SubscribeAndInstall/GetModInstallStatus not in the subsystem's vtable".into());
        };
        let (subscribe, status): (Subscribe, Status) = unsafe { (std::mem::transmute(sub), std::mem::transmute(stat)) };
        for &id in &mods {
            if local_mod_installed(id) {
                continue;
            }
            if !unsafe { subscribe(subsystem, id) } {
                crate::log(&format!("modsync: SubscribeAndInstall({id}) refused"));
            }
        }
        crate::mod_panel::offer_ids(&mods); let now = Instant::now();
        Ok(Install {
            mods,
            subsystem,
            status,
            started: now,
            progress: (now, 0, 0),
            unpacks: HashMap::new(),
            did_unpack: false,
        })
    }

    pub fn poll(&mut self) -> Progress {
        let now = Instant::now();
        let (mut ready, mut bytes, mut any_unpacking) = (0usize, 0u64, false);
        for &id in &self.mods {
            if local_mod_installed(id) {
                if self.unpacks.remove(&id).is_some_and(|t| t.job.is_some()) {
                    self.did_unpack = true;
                }
                ready += 1;
                continue;
            }
            let (mut st, mut got, mut total) = (0i32, 0u64, 0u64);
            unsafe { (self.status)(self.subsystem, id, &mut st, &mut got, &mut total) };
            bytes += got;
            if st == IS_READY {
                ready += 1;
                continue;
            }
            if st == IS_FAILED {
                return Progress::Failed(format!("Steam failed to install mod {id}"));
            }

            let tracker = self.unpacks.entry(id).or_default();
            if let Some(job) = tracker.job.clone() {
                let state = job.lock().ok().map(|g| match &*g {
                    UnpackState::Pending => Ok(None),
                    UnpackState::Done(n) => Ok(Some(*n)),
                    UnpackState::Err(e) => Err(e.clone()),
                });
                match state {
                    Some(Ok(None)) => {
                        any_unpacking = true;
                        continue;
                    }
                    Some(Ok(Some(_files))) => {
                        tracker.job = None;
                        self.did_unpack = true;
                        if local_mod_installed(id) {
                            ready += 1;
                            continue;
                        }
                        // Unexpected: unpack returned Ok but files aren't visible yet; retry below.
                        tracker.retries += 1;
                        if tracker.retries >= UNPACK_MAX_RETRIES {
                            return Progress::Failed(format!(
                                "unpacked Workshop mod {id} but Content/Mods/{id}.mod is missing"
                            ));
                        }
                        tracker.retry_after = Some(now + UNPACK_RETRY_BACKOFF);
                        tracker.stable_sig = None;
                        any_unpacking = true;
                        continue;
                    }
                    Some(Err(msg)) => {
                        tracker.job = None;
                        tracker.retries += 1;
                        if tracker.retries >= UNPACK_MAX_RETRIES {
                            return Progress::Failed(format!(
                                "failed to unpack Workshop mod {id} after {} attempts: {msg}",
                                tracker.retries
                            ));
                        }
                        crate::log(&format!(
                            "modsync: unpack of mod {id} failed (attempt {}/{}): {msg}; retrying in {} s",
                            tracker.retries,
                            UNPACK_MAX_RETRIES,
                            UNPACK_RETRY_BACKOFF.as_secs()
                        ));
                        tracker.retry_after = Some(now + UNPACK_RETRY_BACKOFF);
                        tracker.stable_sig = None;
                        any_unpacking = true;
                        continue;
                    }
                    None => {
                        any_unpacking = true;
                        continue;
                    }
                }
            }

            if tracker.retry_after.is_some_and(|until| now < until) {
                any_unpacking = true;
                continue;
            }
            if tracker.last_probe.is_some_and(|t| now.duration_since(t) < UNPACK_POLL_INTERVAL) {
                continue;
            }
            tracker.last_probe = Some(now);

            let exe_dir = crate::exe_dir();
            let Some((steamapps, mod_dir)) = find_workshop_mod_dir(&exe_dir, id) else {
                tracker.stable_sig = None;
                continue;
            };
            if has_active_steam_download(&steamapps, id) {
                tracker.stable_sig = None;
                continue;
            }
            let Some(sig) = workshop_tree_fingerprint(&mod_dir) else {
                tracker.stable_sig = None;
                continue;
            };
            let stable_since = match tracker.stable_sig {
                Some((prev, since)) if prev == sig => since,
                _ => {
                    tracker.stable_sig = Some((sig, now));
                    now
                }
            };
            let steam_done = total > 0 && got >= total;
            let stable_ready = now.duration_since(stable_since) >= UNPACK_STABLE_DELAY;
            if !(steam_done || stable_ready) {
                continue;
            }
            let Some(dst_mods_dir) = mods_dir() else {
                continue;
            };
            let state = Arc::new(Mutex::new(UnpackState::Pending));
            tracker.job = Some(Arc::clone(&state));
            tracker.retry_after = None;
            any_unpacking = true;
            crate::hud::activity::push_local(
                crate::hud::activity::ActivityKind::Mod,
                crate::hud::activity::ActivityState::Active,
                30_000,
                &format!("Unpacking mod {id}..."),
            );
            std::thread::spawn(move || {
                let t0 = Instant::now();
                let res = unpack_workshop_mod(&mod_dir, &dst_mods_dir, id);
                let ms = t0.elapsed().as_millis();
                if let Ok(mut g) = state.lock() {
                    match res {
                        Ok(files) => {
                            crate::log(&format!(
                                "modsync: unpacked Workshop mod {id} ({files} files) in-game in {ms} ms"
                            ));
                            *g = UnpackState::Done(files);
                        }
                        Err(err) => {
                            *g = UnpackState::Err(err);
                        }
                    }
                }
            });
        }
        if ready == self.mods.len() {
            return Progress::Ready { seconds: self.started.elapsed().as_secs_f64() };
        }
        if any_unpacking || bytes != self.progress.1 || ready != self.progress.2 {
            self.progress = (now, bytes, ready);
        } else if self.progress.0.elapsed() >= STALL {
            return Progress::Failed(format!(
                "no download progress for {} s ({ready}/{} ready)",
                STALL.as_secs(),
                self.mods.len()
            ));
        }
        Progress::Waiting { ready, bytes }
    }
}

pub fn join(ids: &[u64]) -> String {
    ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",")
}

/// The default online subsystem (Steam, or Steam+EOS).
pub fn subsystem() -> Option<*mut c_void> {
    let syms = crate::symbols()?;
    let get: GetSubsystem = unsafe { std::mem::transmute(crate::exe_base() + syms.rva(SYM_GET_SUBSYSTEM)? as usize) };
    let none = 0u64; // NAME_None: the default subsystem.
    let s = unsafe { get(&none) };
    (!s.is_null()).then_some(s)
}

struct Sync {
    server: SocketAddrV4,
    install: Option<Install>,
    last_logged: (u64, usize),
}

static STATE: Mutex<Option<Sync>> = Mutex::new(None);

/// What a background lookup found out about a server before joining it.
#[derive(Clone)]
pub enum Lookup {
    Pending,
    /// The server answered on its Query Port.
    Ready(Server),
    /// No answer: join with the address as given and let the server say what's wrong.
    Unreachable,
}

#[derive(Clone)]
pub struct Server {
    /// The join address with the host name resolved, query options kept.
    pub resolved: String,
    pub game: SocketAddrV4,
    pub mods: Vec<u64>,
    pub owning_id: Option<u64>,
    /// Payload version advertised by our server in A2S_RULES (`ARKPAYLOAD_i`), if any.
    pub wanted_payload: Option<u64>,
}

type Slot = Arc<Mutex<Lookup>>;
static LOOKUPS: Mutex<Vec<((String, u16), Slot)>> = Mutex::new(Vec::new());

/// Drops any cached answer for `addr` (e.g. server handover: a new server process gets a
/// new Steam ID, so the old server's answer must never be reused).
pub fn forget(addr: &str, qport: u16) {
    let resolved = resolve(addr);
    let ip = resolved.split('?').next().and_then(|hp| hp.parse::<SocketAddrV4>().ok());
    if let Ok(mut all) = LOOKUPS.lock() {
        all.retain(|(k, _)| *k != (addr.to_string(), qport));
    }
    if let Ok(mut good) = LAST_GOOD.lock() {
        good.retain(|(k, s)| *k != (addr.to_string(), qport) && ip.map_or(true, |g| s.game != g));
    }
}

/// Asks `addr` again: a website click or a reconnect reads the server's current Steam ID
/// and mods instead of an earlier lookup's (the ID changes when the server restarts).
pub fn refresh(addr: &str, qport: u16) {
    if let Ok(mut all) = LOOKUPS.lock() {
        all.retain(|(k, _)| *k != (addr.to_string(), qport));
    }
    let _ = lookup(addr, qport);
}

/// The last answer each server gave. A rejoin whose fresh query gets no reply (seen while
/// the server list floods the network) uses it: the Steam ID only changes on a server restart.
static LAST_GOOD: Mutex<Vec<((String, u16), Server)>> = Mutex::new(Vec::new());

/// What `addr` answered last time, for a rejoin that shouldn't wait on a new answer.
pub fn last_good(addr: &str, qport: u16) -> Option<Server> {
    let key = (addr.to_string(), qport);
    LAST_GOOD.lock().ok()?.iter().find(|(k, _)| *k == key).map(|(_, s)| s.clone())
}

/// The newest Steam ID the server at `game` gave, read when the engine asks for the join
/// ticket (a round trip after `open`), so a join that started on an earlier answer signs
/// for the ID the refresh just brought back.
pub fn owner_of(game: SocketAddrV4) -> Option<u64> {
    LAST_GOOD.lock().ok()?.iter().rev().find(|(_, s)| s.game == game).and_then(|(_, s)| s.owning_id)
}

/// The server at `addr` (`host:port[?options]`, or `host:0` to resolve the game port
/// from A2S_INFO on `qport`), looked up once per address on a background thread;
/// `Pending` until it answers or gives up (a few seconds).
pub fn lookup(addr: &str, qport: u16) -> Lookup {
    let key = (addr.to_string(), qport);
    let Ok(mut all) = LOOKUPS.lock() else { return Lookup::Unreachable };
    if let Some(i) = all.iter().position(|(k, _)| *k == key) {
        let found = all[i].1.lock().map(|l| l.clone()).unwrap_or(Lookup::Unreachable);
        // A lost UDP reply must not stick: the next join attempt asks again.
        if matches!(found, Lookup::Unreachable) {
            all.remove(i);
        }
        return found;
    }
    let slot: Slot = Arc::new(Mutex::new(Lookup::Pending));
    all.push((key, slot.clone()));
    let addr = addr.to_string();
    std::thread::spawn(move || {
        let mut found = query(&addr, qport);
        if let Ok(mut good) = LAST_GOOD.lock() {
            let key = (addr.clone(), qport);
            match &found {
                Lookup::Ready(s) => {
                    good.retain(|(k, _)| *k != key);
                    good.push((key, s.clone()));
                }
                Lookup::Unreachable => {
                    if let Some((_, s)) = good.iter().find(|(k, _)| *k == key) {
                        crate::log(&format!("modsync: {addr} gave no answer; using its last answer (Steam ID {:?})", s.owning_id));
                        found = Lookup::Ready(s.clone());
                    }
                }
                Lookup::Pending => {}
            }
        }
        if let Ok(mut l) = slot.lock() {
            *l = found;
        }
    });
    Lookup::Pending
}

fn query(addr: &str, qport: u16) -> Lookup {
    let resolved = resolve(addr);
    let Some(mut game) = resolved.split('?').next().and_then(|hp| hp.parse::<SocketAddrV4>().ok()) else {
        crate::log(&format!("modsync: can't resolve {}", addr.split('?').next().unwrap_or("")));
        return Lookup::Unreachable;
    };
    let q = SocketAddrV4::new(*game.ip(), qport);
    let (info, rules) = ask(q);
    // No A2S_INFO or no Steam ID yet (e.g. a server right after handover): retry instead of
    // opening with a missing/stale login ticket that the server refuses.
    let Some(info) = info.filter(|i| i.owning_id.is_some()) else {
        crate::log(&format!("modsync: {q} has no OWNINGID yet; retrying"));
        return Lookup::Unreachable;
    };
    let resolved = if game.port() == 0 {
        let Some(port) = info.game_port else {
            crate::log(&format!("modsync: {q} A2S_INFO gave no game port"));
            return Lookup::Unreachable;
        };
        game.set_port(port);
        match resolved.split_once('?') {
            Some((_, rest)) => format!("{game}?{rest}"),
            None => game.to_string(),
        }
    } else {
        resolved
    };
    // Rules lost but the server answered: its mods from the last answer, if any.
    let (mods, wanted_payload) = match rules {
        Some(r) => (r.mods, r.wanted_payload),
        None => {
            let prev = last_good(addr, qport);
            let m = prev.as_ref().map(|s| s.mods.clone()).unwrap_or_else(|| {
                crate::log(&format!("modsync: {q} sent no rules; joining without a mod check"));
                vec![]
            });
            (m, prev.and_then(|s| s.wanted_payload))
        }
    };
    let owning_id = info.owning_id;
    if let Some(wanted) = wanted_payload {
        let cur = crate::host::payload_version();
        if cur > 0 && wanted > cur {
            crate::hud::activity::push_local(
                crate::hud::activity::ActivityKind::Payload,
                crate::hud::activity::ActivityState::Active,
                15_000,
                &format!("Updating client patch to v{wanted}..."),
            );
        }
    }
    Lookup::Ready(Server { resolved, game, mods, owning_id, wanted_payload })
}

/// `addr` with its host name replaced by the IPv4 address, query options kept.
fn resolve(addr: &str) -> String {
    use std::net::{SocketAddr, ToSocketAddrs};
    let (host_port, rest) = match addr.split_once('?') {
        Some((hp, q)) => (hp, Some(q)),
        None => (addr, None),
    };
    let ip = host_port.to_socket_addrs().ok().and_then(|mut it| it.find(|a| matches!(a, SocketAddr::V4(_)))).map(|a| a.to_string());
    match (ip, rest) {
        (Some(ip), Some(q)) => format!("{ip}?{q}"),
        (Some(ip), None) => ip,
        (None, _) => addr.to_string(),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct A2sInfo {
    pub owning_id: Option<u64>,
    pub game_port: Option<u16>,
}

/// Parses an A2S_INFO reply (`FF FF FF FF 'I' ...`) for the server's Steam ID
/// (`OWNINGID:` in EDF keywords) and game port (binary EDF `0x80` port, or `P2PPORT:` fallback).
pub fn parse_a2s_info(reply: &[u8]) -> Option<A2sInfo> {
    if reply.len() < 7 || reply[0..4] != [0xFF, 0xFF, 0xFF, 0xFF] || reply[4] != b'I' {
        return None;
    }
    // Skip header (5), protocol (1), 4 NUL-terminated strings (name, map, folder, game),
    // u16 appid (2), 7 fixed bytes (players, max, bots, type, env, vis, vac),
    // and 1 NUL-terminated version string.
    let mut i = 6usize;
    for _ in 0..4 {
        let nul = reply.get(i..)?.iter().position(|&b| b == 0)?;
        i += nul + 1;
    }
    i = i.checked_add(2 + 7)?;
    let nul = reply.get(i..)?.iter().position(|&b| b == 0)?;
    i += nul + 1;

    let mut game_port = None;
    if let Some(&edf) = reply.get(i) {
        i += 1;
        if (edf & 0x80) != 0 && i + 2 <= reply.len() {
            let p = u16::from_le_bytes([reply[i], reply[i + 1]]);
            if p != 0 {
                game_port = Some(p);
            }
        }
    }

    let text = String::from_utf8_lossy(reply);
    let owning_id = text.find("OWNINGID:").and_then(|pos| {
        text[pos + "OWNINGID:".len()..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse()
            .ok()
    });
    if game_port.is_none() {
        game_port = text.find("P2PPORT:").and_then(|pos| {
            text[pos + "P2PPORT:".len()..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .ok()
        });
    }
    Some(A2sInfo { owning_id, game_port })
}

/// A2S_INFO (Steam ID, game port) and A2S_RULES (mods) from `q`, asked together over one
/// socket and resent every `RESEND` until both answer or `GIVE_UP`. UDP replies get dropped
/// while the server list floods the network; one socket keeps one route open, and asking
/// both at once costs one round trip instead of two in a row.
fn ask(q: SocketAddrV4) -> (Option<A2sInfo>, Option<A2sRules>) {
    let t0 = Instant::now();
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else { return (None, None) };
    let mut info_req: Vec<u8> = vec![0xFF, 0xFF, 0xFF, 0xFF, 0x54];
    info_req.extend_from_slice(b"Source Engine Query\0");
    let mut rules_req = [0xFF, 0xFF, 0xFF, 0xFF, b'V', 0xFF, 0xFF, 0xFF, 0xFF];
    let (mut info, mut rules, mut sends) = (None::<A2sInfo>, None::<A2sRules>, 0);
    let mut buf = [0u8; 8192];
    let info_ready = |i: &Option<A2sInfo>| i.as_ref().is_some_and(|x| x.owning_id.is_some());
    while (!info_ready(&info) || rules.is_none()) && t0.elapsed() < GIVE_UP {
        if !info_ready(&info) {
            let _ = sock.send_to(&info_req, q);
        }
        if rules.is_none() {
            let _ = sock.send_to(&rules_req, q);
        }
        sends += 1;
        let resend_at = Instant::now() + RESEND;
        while !info_ready(&info) || rules.is_none() {
            let left = resend_at.saturating_duration_since(Instant::now());
            if left.is_zero() || sock.set_read_timeout(Some(left)).is_err() {
                break;
            }
            let Ok((n, from)) = sock.recv_from(&mut buf) else { break };
            if from != std::net::SocketAddr::V4(q) || n < 5 {
                continue;
            }
            match buf[4] {
                // A challenge: both requests go again with it, now.
                0x41 if n >= 9 => {
                    info_req.truncate(25);
                    info_req.extend_from_slice(&buf[5..9]);
                    rules_req[5..9].copy_from_slice(&buf[5..9]);
                    if !info_ready(&info) {
                        let _ = sock.send_to(&info_req, q);
                    }
                    if rules.is_none() {
                        let _ = sock.send_to(&rules_req, q);
                    }
                }
                b'I' => info = parse_a2s_info(&buf[..n]),
                b'E' => rules = Some(parse_rules_ext(&buf[..n])),
                _ => {}
            }
        }
    }
    let took = t0.elapsed().as_secs_f32();
    if !info_ready(&info) || rules.is_none() || sends > 1 {
        crate::log(&format!(
            "modsync: {q} answered info={} owner={} rules={} after {sends} sends ({took:.1} s)",
            info.is_some(),
            info.as_ref().and_then(|i| i.owning_id).is_some(),
            rules.is_some()
        ));
    }
    (info, rules)
}

const RESEND: Duration = Duration::from_millis(300);
const GIVE_UP: Duration = Duration::from_secs(5);

#[derive(Debug, Default, PartialEq, Eq)]
pub struct A2sRules {
    pub mods: Vec<u64>,
    pub wanted_payload: Option<u64>,
}

/// Parses mod ids (in load order, `MOD0_s` first) and optional advertised client payload
/// version (`ARKPAYLOAD_i`) from an A2S_RULES reply.
pub fn parse_rules_ext(reply: &[u8]) -> A2sRules {
    if reply.len() < 7 || reply[4] != b'E' {
        return A2sRules::default();
    }
    let parts: Vec<&[u8]> = reply[7..].split(|&b| b == 0).collect();
    let mut mods: Vec<(usize, u64)> = Vec::new();
    let mut wanted_payload = None;
    for kv in parts.chunks_exact(2) {
        let Ok(k) = std::str::from_utf8(kv[0]) else { continue };
        let Ok(v) = std::str::from_utf8(kv[1]) else { continue };
        if k.eq_ignore_ascii_case(crate::ue::win::ARKPAYLOAD_I_KEY)
            || k.eq_ignore_ascii_case(crate::ue::win::ARKPAYLOAD_S_KEY)
        {
            if let Ok(ver) = v.trim().trim_start_matches('v').parse::<u64>() {
                if ver > 0 {
                    wanted_payload = Some(ver);
                }
            }
            continue;
        }
        if let Some(n) = k.strip_prefix("MOD").and_then(|s| s.strip_suffix("_s")).and_then(|s| s.parse::<usize>().ok()) {
            if let Some(id) = v.split(':').next().and_then(|s| s.parse::<u64>().ok()) {
                mods.push((n, id));
            }
        }
    }
    mods.sort();
    A2sRules {
        mods: mods.into_iter().map(|(_, id)| id).collect(),
        wanted_payload,
    }
}

/// The mod ids in an A2S_RULES reply, in load order (`MOD0_s` first).
#[cfg(test)]
pub fn parse_rules(reply: &[u8]) -> Vec<u64> {
    parse_rules_ext(reply).mods
}

fn vtable_fn(obj: *mut c_void, impls: &[usize]) -> Option<usize> {
    let vt = unsafe { *(obj as *const *const usize) };
    (0..64).map(|i| unsafe { *vt.add(i) }).position(|f| impls.contains(&f)).map(|i| unsafe { *vt.add(i) })
}

/// True once the client has every mod `server` runs, or when Steam stopped delivering
/// (then the join goes ahead anyway). Called each game tick from the join until it says
/// true; the first call starts the downloads.
pub fn ready(server: &Server) -> bool {
    let Ok(mut g) = STATE.lock() else { return true };
    if g.as_ref().is_none_or(|s| s.server != server.game) {
        *g = Some(Sync { server: server.game, install: start(server), last_logged: (u64::MAX, 0) });
    }
    let s = g.as_mut().unwrap();
    let Some(install) = s.install.as_mut() else { return true };
    match install.poll() {
        Progress::Ready { seconds } => {
            let n = install.mods.len();
            if install.did_unpack {
                if let Some(sub) = subsystem() {
                    crate::livemods::refresh_steam_workshop(sub);
                }
            }
            crate::log(&format!("modsync: all {n} server mods ready ({seconds:.1} s)"));
            crate::loadfix::invalidate_file_index();
            crate::diag::event("modsync_ready", &format!("all {n} server mods ready in {seconds:.1} s"), &format!("\"seconds\":{seconds:.1}"));
            crate::hud::activity::push_local(
                crate::hud::activity::ActivityKind::Mod,
                crate::hud::activity::ActivityState::Done,
                4_000,
                &format!("All {n} server mods ready"),
            );
            s.install = None;
            true
        }
        Progress::Failed(why) => {
            crate::log(&format!("modsync: {why}; joining anyway"));
            crate::diag::event("modsync_failed", &why, "");
            crate::hud::activity::push_local(
                crate::hud::activity::ActivityKind::Mod,
                crate::hud::activity::ActivityState::Warn,
                6_000,
                "Mod download incomplete",
            );
            s.install = None;
            true
        }
        Progress::Waiting { ready, bytes } => {
            let mb = bytes / 1_048_576;
            crate::join_overlay::on_downloading_mods(ready, install.mods.len(), mb);
            if (mb, ready) != s.last_logged {
                crate::log(&format!("modsync: {ready}/{} mods ready, {mb} MB downloaded", install.mods.len()));
                crate::diag::event("modsync_progress", &format!("{ready}/{} ready, {mb} MB", install.mods.len()), &format!("\"ready\":{ready},\"mb\":{mb}"));
                crate::hud::activity::push_local(
                    crate::hud::activity::ActivityKind::Mod,
                    crate::hud::activity::ActivityState::Active,
                    30_000,
                    &format!("Installing mods ({ready}/{})...", install.mods.len()),
                );
                s.last_logged = (mb, ready);
            }
            false
        }
    }
}

fn start(server: &Server) -> Option<Install> {
    if server.mods.is_empty() {
        crate::log(&format!("modsync: {} runs no mods", server.game));
        return None;
    }
    let list = join(&server.mods);
    crate::log(&format!("modsync: {} runs {} mods [{list}]; making sure they are installed", server.game, server.mods.len()));
    crate::diag::event("modsync_start", &list, "");
    Install::start(server.mods.clone()).map_err(|e| crate::log(&format!("modsync: {e}; joining without a mod check"))).ok()
}

#[cfg(test)]
mod tests {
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
}

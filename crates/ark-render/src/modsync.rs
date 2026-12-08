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
//! Everything that touches the network (DNS, the rules and info queries) runs on a
//! background thread through [`lookup`]; the game thread only reads its result.
use core::ffi::c_void;
use std::net::{SocketAddrV4, UdpSocket};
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

/// Steam downloading and installing a set of mods through the game's own Workshop code,
/// polled from the game thread.
pub struct Install {
    pub mods: Vec<u64>,
    subsystem: *mut c_void,
    status: Status,
    started: Instant,
    progress: (Instant, u64, usize),
}
unsafe impl Send for Install {}

pub enum Progress {
    Waiting { ready: usize, bytes: u64 },
    Ready { seconds: f64 },
    Failed(String),
}

fn local_mod_installed(id: u64) -> bool {
    let dir = crate::exe_dir();
    let Some(sg) = dir.parent().and_then(|p| p.parent()) else { return false };
    let mods = sg.join("Content").join("Mods");
    mods.join(format!("{id}.mod")).is_file() && mods.join(id.to_string()).join("mod.info").is_file()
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
        let now = Instant::now();
        Ok(Install { mods, subsystem, status, started: now, progress: (now, 0, 0) })
    }

    pub fn poll(&mut self) -> Progress {
        let (mut ready, mut bytes) = (0, 0u64);
        for &id in &self.mods {
            if local_mod_installed(id) {
                ready += 1;
                continue;
            }
            let (mut st, mut got, mut total) = (0i32, 0u64, 0u64);
            unsafe { (self.status)(self.subsystem, id, &mut st, &mut got, &mut total) };
            ready += (st == IS_READY) as usize;
            bytes += got;
            if st == IS_FAILED {
                return Progress::Failed(format!("Steam failed to install mod {id}"));
            }
        }
        if ready == self.mods.len() {
            return Progress::Ready { seconds: self.started.elapsed().as_secs_f64() };
        }
        if bytes != self.progress.1 || ready != self.progress.2 {
            self.progress = (Instant::now(), bytes, ready);
        } else if self.progress.0.elapsed() >= STALL {
            return Progress::Failed(format!("no download progress for {} s ({ready}/{} ready)", STALL.as_secs(), self.mods.len()));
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
}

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
use core::ffi::c_void;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::Mutex;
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

struct Sync {
    server: SocketAddrV4,
    mods: Vec<u64>,
    subsystem: *mut c_void,
    status: Status,
    started: Instant,
    progress: (Instant, u64, usize),
    done: bool,
}
unsafe impl Send for Sync {}

static STATE: Mutex<Option<Sync>> = Mutex::new(None);

/// The mod ids in an A2S_RULES reply, in load order (`MOD0_s` first).
pub fn parse_rules(reply: &[u8]) -> Vec<u64> {
    // FF FF FF FF 'E' <u16 count> then NUL-terminated key/value pairs.
    if reply.len() < 7 || reply[4] != b'E' {
        return vec![];
    }
    let parts: Vec<&[u8]> = reply[7..].split(|&b| b == 0).collect();
    let mut mods: Vec<(usize, u64)> = parts
        .chunks_exact(2)
        .filter_map(|kv| {
            let k = std::str::from_utf8(kv[0]).ok()?;
            let n: usize = k.strip_prefix("MOD")?.strip_suffix("_s")?.parse().ok()?;
            let v = std::str::from_utf8(kv[1]).ok()?;
            Some((n, v.split(':').next()?.parse().ok()?))
        })
        .collect();
    mods.sort();
    mods.into_iter().map(|(_, id)| id).collect()
}

/// The server's mods, from its Query Port (`None` when it doesn't answer).
pub fn server_mods(server: SocketAddrV4) -> Option<Vec<u64>> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.set_read_timeout(Some(Duration::from_millis(2500))).ok()?;
    let mut buf = [0u8; 8192];
    // The first request asks for a challenge; the reply to the second is the rules.
    let mut req = [0xFF, 0xFF, 0xFF, 0xFF, b'V', 0xFF, 0xFF, 0xFF, 0xFF];
    for _ in 0..3 {
        sock.send_to(&req, server).ok()?;
        let n = sock.recv_from(&mut buf).ok()?.0;
        match buf.get(4) {
            Some(0x41) if n >= 9 => req[5..9].copy_from_slice(&buf[5..9]),
            Some(b'E') => return Some(parse_rules(&buf[..n])),
            _ => return None,
        }
    }
    None
}

fn vtable_fn(obj: *mut c_void, impls: &[usize]) -> Option<usize> {
    let vt = unsafe { *(obj as *const *const usize) };
    (0..64).map(|i| unsafe { *vt.add(i) }).position(|f| impls.contains(&f)).map(|i| unsafe { *vt.add(i) })
}

/// True once the client has every mod the server at `ip:qport` runs, or when that can't
/// be known or Steam stopped delivering (then the join goes ahead anyway). Called each
/// game tick from the join until it says true; the first call starts the downloads.
pub fn ready(ip: Ipv4Addr, qport: u16) -> bool {
    let server = SocketAddrV4::new(ip, qport);
    let Ok(mut g) = STATE.lock() else { return true };
    if g.as_ref().is_none_or(|s| s.server != server) {
        *g = start(server);
    }
    let Some(s) = g.as_mut() else { return true };
    if s.done {
        return true;
    }
    let (mut ready, mut bytes) = (0, 0u64);
    for &id in &s.mods {
        let (mut st, mut got, mut total) = (0i32, 0u64, 0u64);
        unsafe { (s.status)(s.subsystem, id, &mut st, &mut got, &mut total) };
        ready += (st == IS_READY) as usize;
        bytes += got;
        if st == IS_FAILED {
            crate::log(&format!("modsync: Steam failed to install mod {id}; joining anyway"));
            crate::diag::event("modsync_failed", &format!("mod {id}"), "");
            s.done = true;
            return true;
        }
    }
    if ready == s.mods.len() {
        crate::log(&format!("modsync: all {} server mods ready ({:.1} s)", ready, s.started.elapsed().as_secs_f64()));
        crate::diag::event("modsync_ready", &format!("all {ready} server mods ready in {:.1} s", s.started.elapsed().as_secs_f64()), &format!("\"seconds\":{:.1}", s.started.elapsed().as_secs_f64()));
        s.done = true;
        return true;
    }
    if bytes / 1_048_576 != s.progress.1 / 1_048_576 || ready != s.progress.2 {
        crate::log(&format!("modsync: {ready}/{} mods ready, {} MB downloaded", s.mods.len(), bytes / 1_048_576));
        crate::diag::event("modsync_progress", &format!("{ready}/{} ready, {} MB", s.mods.len(), bytes / 1_048_576), &format!("\"ready\":{ready},\"mb\":{}", bytes / 1_048_576));
        s.progress = (Instant::now(), bytes, ready);
    } else if s.progress.0.elapsed() >= STALL {
        crate::log(&format!("modsync: no progress for {} s ({ready}/{} ready); joining anyway", STALL.as_secs(), s.mods.len()));
        crate::diag::event("modsync_stalled", &format!("{ready}/{}", s.mods.len()), "");
        s.done = true;
        return true;
    }
    false
}

fn start(server: SocketAddrV4) -> Option<Sync> {
    let Some(mods) = server_mods(server) else {
        crate::log(&format!("modsync: {server} sent no rules; joining without a mod check"));
        return None;
    };
    let done = |subsystem, status| Some(Sync { server, mods: mods.clone(), subsystem, status, started: Instant::now(), progress: (Instant::now(), 0, 0), done: true });
    if mods.is_empty() {
        crate::log(&format!("modsync: {server} runs no mods"));
        return done(core::ptr::null_mut(), noop_status);
    }
    let syms = crate::symbols()?;
    let base = crate::exe_base();
    let addrs = |names: &[&str]| names.iter().filter_map(|n| syms.rva(n)).map(|r| base + r as usize).collect::<Vec<_>>();
    let get: GetSubsystem = unsafe { std::mem::transmute(base + syms.rva(SYM_GET_SUBSYSTEM)? as usize) };
    let none = 0u64; // NAME_None: the default subsystem.
    let subsystem = unsafe { get(&none) };
    if subsystem.is_null() {
        crate::log("modsync: no online subsystem; joining without a mod check");
        return None;
    }
    let (Some(sub), Some(stat)) = (vtable_fn(subsystem, &addrs(&SUBSCRIBE_IMPLS)), vtable_fn(subsystem, &addrs(&STATUS_IMPLS))) else {
        crate::log("modsync: SubscribeAndInstall/GetModInstallStatus not in the subsystem's vtable");
        return None;
    };
    let (subscribe, status): (Subscribe, Status) = unsafe { (std::mem::transmute(sub), std::mem::transmute(stat)) };
    let list: Vec<String> = mods.iter().map(u64::to_string).collect();
    crate::log(&format!("modsync: {server} runs {} mods [{}]; making sure they are installed", mods.len(), list.join(",")));
    crate::diag::event("modsync_start", &list.join(","), "");
    for &id in &mods {
        let ok = unsafe { subscribe(subsystem, id) };
        if !ok {
            crate::log(&format!("modsync: SubscribeAndInstall({id}) refused"));
        }
    }
    let mut s = done(subsystem, status)?;
    s.done = false;
    Some(s)
}

unsafe extern "system" fn noop_status(_: *mut c_void, _: u64, st: *mut i32, _: *mut u64, _: *mut u64) {
    unsafe { *st = IS_READY };
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_mod_ids_in_load_order_from_a_real_reply() {
        // The Island on the VPS, 2026-12-07, with one map mod, plus a second mod spliced
        // ahead of it in the reply to check ordering.
        let mut r = vec![0xFF, 0xFF, 0xFF, 0xFF, b'E', 4, 0];
        for (k, v) in [("HASACTIVEMODS_i", "1"), ("MOD1_s", "1404697612:87CB9E1D490C5FA6D4F255B2952F8302"), ("MOD0_s", "731604991:00"), ("ModId_l", "0")] {
            r.extend_from_slice(k.as_bytes());
            r.push(0);
            r.extend_from_slice(v.as_bytes());
            r.push(0);
        }
        assert_eq!(super::parse_rules(&r), vec![731604991, 1404697612]);
        assert!(super::parse_rules(b"\xFF\xFF\xFF\xFFI").is_empty());
    }
}

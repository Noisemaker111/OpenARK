// idle_tick.rs — Wave 10 empty-server idle ticking with instant wake-on-packet (`ASA_WAVE10`, default ON).
//
// With 0 connections and 0 active (unstasised) NPCs, a stock dedicated server still runs the whole
// `UWorld::Tick` 30 times a second for nobody. Wave 10 drops that to ~3 Hz, ASE's proven
// `GAllowDedicatedServerToLowerMaxFPSWhenNoneConnected` design, but without its join/RCON lag:
//
//   1. `UGameEngine::GetMaxTickRate` (`0x02A4A860`) is hooked through its two vtable slots
//      (`UGameEngine` / `UShooterGameEngine` `+0x338`). Only the call from
//      `UEngine::UpdateTimeAndHandleMaxTickRate` passes `bAllowFrameRateSmoothing == true` (`0x0329E022`).
//   2. On that call, when the server is empty, we wait inside the hook in `WSAPoll` on every socket the
//      GameThread reads (game UDP port, RCON listen/clients, captured through the exe's own `WS2_32` IAT)
//      plus a private loopback wake socket. A packet ends the wait in microseconds; otherwise it times out
//      at the idle period. We return the stock rate, so the engine then sleeps its normal
//      `max(1/30 - DeltaTime, 0)` and re-reads the clock (`0x0329E18A`), so `DeltaSeconds` covers the
//      whole idle frame and the world clock advances at exactly 1.0x wall time.
//   3. Idle never engages before boot has settled (`StartupAdvertiseDelayFrames == 0`), with any client
//      connection (plus a 10 s grace after the last one leaves), with any active wild or tamed NPC,
//      within 1 s of a game packet, when the frame itself ran long, or with Wildcard's
//      `DynamicTargetFPS=` / fixed-timestep modes, whose logic depends on frame counts.
//   4. A per-frame world-clock audit (`UWorld::RealTimeSeconds` vs QPC wall time, and
//      `RealTimeSeconds - TimeSeconds` over idle frames) disables idle for the rest of the process if
//      the world ever runs off 1.0x by more than 0.2% or an idle frame is ever clamped.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use asa_abi::{funcs, layout, vtables, HostApi};
use asa_sdk::classes::{ShooterGameMode, WorldSettings};

use crate::{host, log};

// ---------------------------------------------------------------------------
// Pure policy (offline unit-tested)
// ---------------------------------------------------------------------------

/// ASE-proven empty-server tick rate (`UGameEngine::GetMaxTickRate` returns 3 Hz when none connected).
pub const DEFAULT_IDLE_HZ: f32 = 3.0;
/// Full-rate grace after the last client connection leaves (logout, save, replication teardown).
pub const PLAYER_GRACE_S: f64 = 10.0;
/// Full-rate grace after any game-port packet (handshake bursts run at stock 30 Hz).
pub const PACKET_GRACE_S: f64 = 1.0;
/// Full-rate grace after an active NPC was last seen.
pub const ACTIVE_NPC_GRACE_S: f64 = 1.0;
/// Full-rate grace after boot settles (post-advertise hibernation/streaming warm-up).
pub const SETTLE_GRACE_S: f64 = 10.0;
/// Engine `WaitTime` must stay > 0 so `UpdateTimeAndHandleMaxTickRate` re-reads the clock after our wait.
pub const ENGINE_WAIT_MARGIN_S: f64 = 0.002;
/// Idle period never exceeds this fraction of `AWorldSettings::MaxUndilatedFrameTime` (no DeltaSeconds clamp).
pub const UNDILATED_SAFETY: f64 = 0.9;
/// Clock self-check tolerance and minimum window.
pub const CLOCK_TOLERANCE: f64 = 0.002;
pub const CLOCK_MIN_WINDOW_S: f64 = 20.0;
/// Idle frames must never be clamped by `FixupDeltaSeconds`; any loss above float noise trips the check.
pub const IDLE_CLAMP_LOSS_TRIP_S: f64 = 0.001;

/// What the GameThread saw this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldObs {
    pub startup_settled: bool,
    /// `UNetDriver::ClientConnections.Num()`, `-1` if unreadable.
    pub client_connections: i32,
    /// `AShooterGameMode::NPCActiveCount`, `-1` if unreadable.
    pub active_npcs: i32,
    /// `AShooterGameMode::NPCActiveCountTamed`, `-1` if unreadable.
    pub active_tamed_npcs: i32,
    /// `AWorldSettings::MaxUndilatedFrameTime`, `<= 0` if unreadable.
    pub max_undilated_frame_time: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FullReason {
    Disabled,
    NotSettled,
    SettleGrace,
    Unknown,
    Players,
    PlayerGrace,
    ActiveNpcs,
    NpcGrace,
    PacketGrace,
    NoWakeSocket,
    EngineBusy,
}

impl FullReason {
    pub const ALL: [FullReason; 11] = [
        FullReason::Disabled,
        FullReason::NotSettled,
        FullReason::SettleGrace,
        FullReason::Unknown,
        FullReason::Players,
        FullReason::PlayerGrace,
        FullReason::ActiveNpcs,
        FullReason::NpcGrace,
        FullReason::PacketGrace,
        FullReason::NoWakeSocket,
        FullReason::EngineBusy,
    ];
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|r| *r == self).unwrap_or(0)
    }
    pub fn name(self) -> &'static str {
        match self {
            FullReason::Disabled => "disabled",
            FullReason::NotSettled => "not_settled",
            FullReason::SettleGrace => "settle_grace",
            FullReason::Unknown => "unknown",
            FullReason::Players => "players",
            FullReason::PlayerGrace => "player_grace",
            FullReason::ActiveNpcs => "active_npcs",
            FullReason::NpcGrace => "npc_grace",
            FullReason::PacketGrace => "packet_grace",
            FullReason::NoWakeSocket => "no_wake_socket",
            FullReason::EngineBusy => "engine_busy",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FrameDecision {
    /// Run this frame at the stock rate.
    Full(FullReason),
    /// Wait up to `wait_s` for socket activity before letting the engine run its stock wait.
    Idle { wait_s: f64 },
}

/// Idle frame period: `1 / idle_hz`, kept under `MaxUndilatedFrameTime` so `FixupDeltaSeconds` never clamps.
pub fn idle_period_s(idle_hz: f32, max_undilated_frame_time: f32) -> f64 {
    let hz = if idle_hz.is_finite() && idle_hz > 0.0 {
        idle_hz as f64
    } else {
        DEFAULT_IDLE_HZ as f64
    };
    let mut period = 1.0 / hz;
    if max_undilated_frame_time.is_finite() && max_undilated_frame_time > 0.0 {
        period = period.min(max_undilated_frame_time as f64 * UNDILATED_SAFETY);
    }
    period
}

/// Extra time to wait inside `GetMaxTickRate` so the whole frame lasts `period`, given that the engine
/// will still wait `1/engine_rate - delta_pre` afterwards. `None` when the engine would not wait (frame ran
/// long: it would then skip its clock re-read) or when there is nothing to gain.
pub fn idle_wait_s(period: f64, engine_rate: f32, delta_pre: f32) -> Option<f64> {
    if !engine_rate.is_finite() || engine_rate <= 0.0 || !delta_pre.is_finite() || delta_pre < 0.0 {
        return None;
    }
    let engine_period = 1.0 / engine_rate as f64;
    if delta_pre as f64 >= engine_period - ENGINE_WAIT_MARGIN_S {
        return None;
    }
    let wait = period - engine_period;
    if wait < 0.001 {
        return None;
    }
    Some(wait)
}

/// Empty-server idle state machine.
#[derive(Debug, Clone)]
pub struct IdleGovernor {
    pub enabled: bool,
    pub idle_hz: f32,
    settled_at: Option<f64>,
    hot_until: f64,
    hot_reason: FullReason,
}

impl IdleGovernor {
    pub fn new(enabled: bool, idle_hz: f32) -> Self {
        Self {
            enabled,
            idle_hz,
            settled_at: None,
            hot_until: 0.0,
            hot_reason: FullReason::PacketGrace,
        }
    }

    fn extend_hot(&mut self, until: f64, reason: FullReason) {
        if until >= self.hot_until {
            self.hot_until = until;
            self.hot_reason = reason;
        }
    }

    /// A packet arrived on the game port: run the next `PACKET_GRACE_S` at the stock rate.
    pub fn on_game_packet(&mut self, now: f64) {
        self.extend_hot(now + PACKET_GRACE_S, FullReason::PacketGrace);
    }

    pub fn disable(&mut self) {
        self.enabled = false;
    }

    pub fn decide(
        &mut self,
        now: f64,
        obs: &WorldObs,
        engine_rate: f32,
        delta_pre: f32,
        have_wake_socket: bool,
    ) -> FrameDecision {
        if !self.enabled {
            return FrameDecision::Full(FullReason::Disabled);
        }
        if !obs.startup_settled {
            self.settled_at = None;
            return FrameDecision::Full(FullReason::NotSettled);
        }
        let settled_at = *self.settled_at.get_or_insert(now);
        if now - settled_at < SETTLE_GRACE_S {
            return FrameDecision::Full(FullReason::SettleGrace);
        }
        if obs.client_connections < 0 || obs.active_npcs < 0 || obs.active_tamed_npcs < 0 {
            return FrameDecision::Full(FullReason::Unknown);
        }
        if obs.client_connections > 0 {
            self.extend_hot(now + PLAYER_GRACE_S, FullReason::PlayerGrace);
            return FrameDecision::Full(FullReason::Players);
        }
        if obs.active_npcs > 0 || obs.active_tamed_npcs > 0 {
            self.extend_hot(now + ACTIVE_NPC_GRACE_S, FullReason::NpcGrace);
            return FrameDecision::Full(FullReason::ActiveNpcs);
        }
        if now < self.hot_until {
            return FrameDecision::Full(self.hot_reason);
        }
        if !have_wake_socket {
            return FrameDecision::Full(FullReason::NoWakeSocket);
        }
        let period = idle_period_s(self.idle_hz, obs.max_undilated_frame_time);
        match idle_wait_s(period, engine_rate, delta_pre) {
            Some(wait_s) => FrameDecision::Idle { wait_s },
            None => FrameDecision::Full(FullReason::EngineBusy),
        }
    }
}

/// Idle is unsafe with Wildcard's frame-count-driven dynamic tunables or fixed-timestep modes.
pub fn cmdline_allows_idle(cmdline: &str) -> bool {
    let l = cmdline.to_ascii_lowercase();
    !(l.contains("dynamictargetfps=")
        || l.contains("-benchmark")
        || l.contains("-usefixedtimestep")
        || l.contains("-fixedtimestep"))
}

/// Game UDP port from the map URL (`?Port=N`), default 7777.
pub fn parse_game_port(cmdline: &str) -> u16 {
    let l = cmdline.to_ascii_lowercase();
    let mut search = 0;
    while let Some(pos) = l[search..].find("port=") {
        let at = search + pos;
        let prev = if at == 0 { b'?' } else { l.as_bytes()[at - 1] };
        // `?Port=` / ` -Port=` only; not `QueryPort=` / `RCONPort=`.
        if prev == b'?' || prev == b'-' || prev == b' ' {
            let digits: String = l[at + 5..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(p) = digits.parse::<u16>() {
                if p != 0 {
                    return p;
                }
            }
        }
        search = at + 5;
    }
    7777
}

/// Per-frame world-clock audit from `UWorld::TimeSeconds` (`+0xB38`, clamped/dilated gameplay clock) and
/// `UWorld::RealTimeSeconds` (`+0xB48`, raw `DeltaSeconds`), both advanced inside the same `UWorld::Tick`
/// (offsets from `UGameplayStatics::GetTimeSeconds` / `GetRealTimeSeconds`, `0x02A71853` / `0x02A71393`).
///
/// - `real_rate = ΣΔRealTimeSeconds / ΣΔwall` telescopes over the whole window: `1.0` proves every frame
///   delta, idle waits included, reaches the world (the engine re-read its clock after our wait).
/// - `idle_clamp_loss = Σ(ΔReal - ΔTime)` over frames whose delta was produced by an idle wait: `0` proves
///   `FixupDeltaSeconds` never clamped an idle frame. Stock hitch clamps are counted separately.
#[derive(Debug, Clone, Default)]
pub struct ClockRateTracker {
    prev: Option<(f64, f64, f64)>,
    prev_idle: bool,
    sum_wall: f64,
    sum_real: f64,
    sum_time: f64,
    idle_real: f64,
    idle_time: f64,
    idle_frames: u64,
    stock_clamp_loss: f64,
}

impl ClockRateTracker {
    /// One engine frame: wall clock, `TimeSeconds`, `RealTimeSeconds`, and whether *this* frame's
    /// upcoming delta includes an idle wait (its world deltas are observed at the next call).
    pub fn observe(&mut self, wall: f64, time: f64, real: f64, idle_now: bool) {
        if !(time.is_finite() && real.is_finite()) || time <= 0.0 || real <= 0.0 {
            self.prev = None;
            return;
        }
        if let Some((pw, pt, pr)) = self.prev {
            let (dw, dt, dr) = (wall - pw, time - pt, real - pr);
            if dt < 0.0 || dr < 0.0 || dw < 0.0 {
                // World travel / reset: start over from this frame.
                self.prev = Some((wall, time, real));
                self.prev_idle = idle_now;
                return;
            }
            self.sum_wall += dw;
            self.sum_real += dr;
            self.sum_time += dt;
            if self.prev_idle {
                self.idle_real += dr;
                self.idle_time += dt;
                self.idle_frames += 1;
            } else {
                self.stock_clamp_loss += (dr - dt).max(0.0);
            }
        }
        self.prev = Some((wall, time, real));
        self.prev_idle = idle_now;
    }

    pub fn window_s(&self) -> f64 {
        self.sum_wall
    }

    /// `ΣΔRealTimeSeconds / ΣΔwall` once the window spans `min_window_s`.
    pub fn rate(&self, min_window_s: f64) -> Option<f64> {
        if self.sum_wall < min_window_s || self.sum_wall <= 0.0 {
            return None;
        }
        Some(self.sum_real / self.sum_wall)
    }

    /// World seconds lost to `FixupDeltaSeconds` clamps on idle frames (must be `0`).
    pub fn idle_clamp_loss(&self) -> f64 {
        (self.idle_real - self.idle_time).max(0.0)
    }

    /// `ΣΔTimeSeconds / ΣΔRealTimeSeconds` over idle frames (gameplay clock rate while idling).
    pub fn idle_world_rate(&self) -> Option<f64> {
        (self.idle_real > 0.0).then(|| self.idle_time / self.idle_real)
    }

    pub fn idle_frames(&self) -> u64 {
        self.idle_frames
    }

    /// World seconds lost to stock hitch clamps (> `MaxUndilatedFrameTime` frames), for reference.
    pub fn stock_clamp_loss(&self) -> f64 {
        self.stock_clamp_loss
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SockKind {
    /// UDP bound to the game port.
    Game,
    /// Any other UDP socket the GameThread reads.
    Udp,
    /// TCP (RCON listen socket and RCON clients).
    Tcp,
    /// Hung-up / errored socket the engine still holds (e.g. a failed outbound HTTP connect it keeps
    /// `select`ing): known, so never recaptured, but never polled (it would end every wait at once).
    Muted,
}

/// Small set of sockets the GameThread reads; polled during idle waits.
#[derive(Debug, Default, Clone)]
pub struct SocketSet {
    pub entries: Vec<(usize, SockKind)>,
}

impl SocketSet {
    pub const MAX: usize = 32;

    pub fn contains(&self, s: usize) -> bool {
        self.entries.iter().any(|&(x, _)| x == s)
    }

    pub fn insert(&mut self, s: usize, kind: SockKind) -> bool {
        if s == 0 || s == usize::MAX || self.contains(s) || self.entries.len() >= Self::MAX {
            return false;
        }
        self.entries.push((s, kind));
        true
    }

    pub fn remove(&mut self, s: usize) -> bool {
        let n = self.entries.len();
        self.entries.retain(|&(x, _)| x != s);
        self.entries.len() != n
    }

    pub fn has_game(&self) -> bool {
        self.entries.iter().any(|&(_, k)| k == SockKind::Game)
    }

    /// Stop polling `s` but keep it known (see `SockKind::Muted`).
    pub fn mute(&mut self, s: usize) -> bool {
        match self.entries.iter_mut().find(|(x, _)| *x == s) {
            Some(e) if e.1 != SockKind::Muted => {
                e.1 = SockKind::Muted;
                true
            }
            _ => false,
        }
    }
}

// ---------------------------------------------------------------------------
// PE import walker (runtime IAT lookup by name; offline-tested on synthetic + real images)
// ---------------------------------------------------------------------------

/// One resolved import: `iat_rva` is the RVA of the `FirstThunk` array, `index` the slot within it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportSlot {
    pub name: String,
    pub iat_rva: u32,
    pub index: usize,
}

fn rd_u16(b: &[u8]) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(0..2)?.try_into().ok()?))
}
fn rd_u32(b: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(0..4)?.try_into().ok()?))
}
fn rd_u64(b: &[u8]) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(0..8)?.try_into().ok()?))
}

/// `WS2_32.dll` socket reads the GameThread uses, with their fixed Winsock 1.1 export ordinals.
/// `ArkAscendedServer.exe` imports these classic calls by ordinal (MSVC `ws2_32.lib`), newer ones by name.
pub const WS2_READS: [(&str, u16); 4] = [("accept", 1), ("recv", 16), ("recvfrom", 17), ("select", 18)];

/// Find imports of `dll` in a PE64 image addressed by RVA through `read(rva, len)`, matching each
/// `(name, ordinal)` in `wanted` by name or by ordinal (`ordinal == 0` means name-only).
pub fn find_named_imports<'a>(
    read: &dyn Fn(u32, usize) -> Option<&'a [u8]>,
    dll: &str,
    wanted: &[(&str, u16)],
) -> Vec<ImportSlot> {
    let mut out = Vec::new();
    let Some(e_lfanew) = read(0x3C, 4).and_then(rd_u32) else {
        return out;
    };
    let Some(sig) = read(e_lfanew, 4).and_then(rd_u32) else {
        return out;
    };
    if sig != 0x0000_4550 {
        return out;
    }
    let opt = e_lfanew + 24;
    if read(opt, 2).and_then(rd_u16) != Some(0x20B) {
        return out;
    }
    // PE32+ DataDirectory[1] (imports) at OptionalHeader + 112 + 8.
    let Some(imp_rva) = read(opt + 120, 4).and_then(rd_u32) else {
        return out;
    };
    if imp_rva == 0 {
        return out;
    }
    let read_cstr = |rva: u32| -> Option<String> {
        let mut s = Vec::new();
        for i in 0..256u32 {
            let b = *read(rva + i, 1)?.first()?;
            if b == 0 {
                return String::from_utf8(s).ok();
            }
            s.push(b);
        }
        None
    };
    for d in 0..4096u32 {
        let desc = imp_rva + d * 20;
        let Some(raw) = read(desc, 20) else { break };
        let oft = rd_u32(&raw[0..]).unwrap_or(0);
        let name_rva = rd_u32(&raw[12..]).unwrap_or(0);
        let ft = rd_u32(&raw[16..]).unwrap_or(0);
        if name_rva == 0 && ft == 0 {
            break;
        }
        let Some(name) = read_cstr(name_rva) else { continue };
        if !name.eq_ignore_ascii_case(dll) {
            continue;
        }
        let lookup = if oft != 0 { oft } else { ft };
        for i in 0..4096usize {
            let Some(thunk) = read(lookup + (i as u32) * 8, 8).and_then(rd_u64) else {
                break;
            };
            if thunk == 0 {
                break;
            }
            if thunk & (1u64 << 63) != 0 {
                let ord = (thunk & 0xFFFF) as u16;
                if let Some(&(n, _)) = wanted.iter().find(|&&(_, o)| o != 0 && o == ord) {
                    out.push(ImportSlot {
                        name: n.to_string(),
                        iat_rva: ft,
                        index: i,
                    });
                }
                continue;
            }
            let Some(fname) = read_cstr(thunk as u32 + 2) else {
                continue;
            };
            if wanted.iter().any(|&(w, _)| w == fname) {
                out.push(ImportSlot {
                    name: fname,
                    iat_rva: ft,
                    index: i,
                });
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Winsock FFI (payload's own imports, never routed through the exe IAT hooks)
// ---------------------------------------------------------------------------

#[allow(non_snake_case, non_camel_case_types)]
pub mod ws {
    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    pub struct WSAPOLLFD {
        pub fd: usize,
        pub events: i16,
        pub revents: i16,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default)]
    pub struct SOCKADDR_IN {
        pub sin_family: u16,
        pub sin_port: u16,
        pub sin_addr: u32,
        pub sin_zero: [u8; 8],
    }

    pub const AF_INET: i32 = 2;
    pub const SOCK_STREAM: i32 = 1;
    pub const SOCK_DGRAM: i32 = 2;
    pub const IPPROTO_UDP: i32 = 17;
    pub const SOL_SOCKET: i32 = 0xFFFF;
    pub const SO_TYPE: i32 = 0x1008;
    pub const FIONBIO: i32 = 0x8004_667Eu32 as i32;
    pub const POLLRDNORM: i16 = 0x0100;
    pub const POLLERR: i16 = 0x0001;
    pub const POLLHUP: i16 = 0x0002;
    pub const POLLNVAL: i16 = 0x0004;
    pub const INVALID_SOCKET: usize = usize::MAX;

    #[link(name = "ws2_32")]
    extern "system" {
        pub fn WSAStartup(ver: u16, data: *mut u8) -> i32;
        pub fn WSAPoll(fds: *mut WSAPOLLFD, n: u32, timeout_ms: i32) -> i32;
        pub fn getsockopt(s: usize, level: i32, opt: i32, val: *mut u8, len: *mut i32) -> i32;
        pub fn getsockname(s: usize, name: *mut u8, len: *mut i32) -> i32;
        pub fn socket(af: i32, ty: i32, proto: i32) -> usize;
        pub fn bind(s: usize, name: *const u8, len: i32) -> i32;
        pub fn sendto(s: usize, buf: *const u8, len: i32, flags: i32, to: *const u8, tolen: i32) -> i32;
        pub fn recvfrom(s: usize, buf: *mut u8, len: i32, flags: i32, from: *mut u8, fromlen: *mut i32) -> i32;
        pub fn ioctlsocket(s: usize, cmd: i32, arg: *mut u32) -> i32;
        pub fn closesocket(s: usize) -> i32;
        pub fn listen(s: usize, backlog: i32) -> i32;
        pub fn accept(s: usize, addr: *mut u8, len: *mut i32) -> usize;
        pub fn connect(s: usize, name: *const u8, len: i32) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetCurrentThreadId() -> u32;
    }

    pub fn startup() {
        let mut data = [0u8; 512];
        unsafe { WSAStartup(0x0202, data.as_mut_ptr()) };
    }

    /// `SO_TYPE` (`SOCK_STREAM` / `SOCK_DGRAM`), `None` if `s` is not a live socket.
    pub fn sock_type(s: usize) -> Option<i32> {
        let mut v: i32 = 0;
        let mut len: i32 = 4;
        let rc = unsafe { getsockopt(s, SOL_SOCKET, SO_TYPE, (&mut v as *mut i32).cast(), &mut len) };
        (rc == 0).then_some(v)
    }

    /// Bound local port (IPv4 or IPv6), host byte order.
    pub fn local_port(s: usize) -> Option<u16> {
        let mut buf = [0u8; 128];
        let mut len: i32 = buf.len() as i32;
        let rc = unsafe { getsockname(s, buf.as_mut_ptr(), &mut len) };
        if rc != 0 || len < 4 {
            return None;
        }
        Some(u16::from_be_bytes([buf[2], buf[3]]))
    }

    /// Non-blocking UDP socket bound to `127.0.0.1:0`; returns `(socket, port)`.
    pub fn loopback_udp() -> Option<(usize, u16)> {
        let s = unsafe { socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP) };
        if s == INVALID_SOCKET || s == 0 {
            return None;
        }
        let addr = SOCKADDR_IN {
            sin_family: AF_INET as u16,
            sin_port: 0,
            sin_addr: u32::from_ne_bytes([127, 0, 0, 1]),
            sin_zero: [0; 8],
        };
        let ok = unsafe { bind(s, (&addr as *const SOCKADDR_IN).cast(), 16) } == 0;
        let mut nb: u32 = 1;
        let ok = ok && unsafe { ioctlsocket(s, FIONBIO, &mut nb) } == 0;
        let port = if ok { local_port(s) } else { None };
        match port {
            Some(p) => Some((s, p)),
            None => {
                unsafe { closesocket(s) };
                None
            }
        }
    }

    pub fn send_loopback(s: usize, port: u16, payload: &[u8]) -> bool {
        let addr = SOCKADDR_IN {
            sin_family: AF_INET as u16,
            sin_port: port.to_be(),
            sin_addr: u32::from_ne_bytes([127, 0, 0, 1]),
            sin_zero: [0; 8],
        };
        let n = unsafe {
            sendto(
                s,
                payload.as_ptr(),
                payload.len() as i32,
                0,
                (&addr as *const SOCKADDR_IN).cast(),
                16,
            )
        };
        n == payload.len() as i32
    }

    /// Drain all pending datagrams from a non-blocking socket.
    pub fn drain(s: usize) -> u32 {
        let mut buf = [0u8; 64];
        let mut n = 0;
        while n < 1024 {
            let rc = unsafe {
                recvfrom(
                    s,
                    buf.as_mut_ptr(),
                    buf.len() as i32,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if rc < 0 {
                break;
            }
            n += 1;
        }
        n
    }
}

/// Drop handles that are no longer sockets (Windows `WSAPoll` silently times out on a closed handle
/// instead of flagging it). Returns the removed handles.
pub fn purge_dead(set: &mut SocketSet) -> Vec<usize> {
    let dead: Vec<usize> = set
        .entries
        .iter()
        .map(|&(s, _)| s)
        .filter(|&s| ws::sock_type(s).is_none())
        .collect();
    for s in &dead {
        set.remove(*s);
    }
    dead
}

/// Outcome of one idle wait.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WaitOutcome {
    pub game: bool,
    pub other: bool,
    pub wake: bool,
    pub timed_out: bool,
    pub dead: Vec<usize>,
    /// Sockets that were readable (diagnostics: which socket ended the wait).
    pub readable: Vec<usize>,
}

/// Wait until any socket in `set` (or `wake_sock`) is readable, or `timeout_ms` elapses.
/// Readiness is only observed (`WSAPoll`), never consumed: the engine still reads its own packets.
/// `dead` lists hung-up/errored/closed handles: the caller mutes those that are still sockets
/// (`SockKind::Muted`) and forgets the rest.
pub fn wait_for_activity(set: &SocketSet, wake_sock: usize, timeout_ms: i32) -> WaitOutcome {
    let polled: Vec<(usize, SockKind)> = set
        .entries
        .iter()
        .copied()
        .filter(|&(_, k)| k != SockKind::Muted)
        .collect();
    let mut fds: Vec<ws::WSAPOLLFD> = Vec::with_capacity(polled.len() + 1);
    for &(s, _) in &polled {
        fds.push(ws::WSAPOLLFD {
            fd: s,
            events: ws::POLLRDNORM,
            revents: 0,
        });
    }
    if wake_sock != 0 {
        fds.push(ws::WSAPOLLFD {
            fd: wake_sock,
            events: ws::POLLRDNORM,
            revents: 0,
        });
    }
    let mut out = WaitOutcome::default();
    if fds.is_empty() {
        // Nothing can wake us (production always polls the wake socket); keep the frame period.
        std::thread::sleep(std::time::Duration::from_millis(timeout_ms.max(0) as u64));
        out.timed_out = true;
        return out;
    }
    let rc = unsafe { ws::WSAPoll(fds.as_mut_ptr(), fds.len() as u32, timeout_ms.max(0)) };
    if rc == 0 {
        out.timed_out = true;
        return out;
    }
    if rc < 0 {
        // `WSAPoll` fails the whole call when one handle was closed by the engine (e.g. an RCON client):
        // run a stock frame and report every handle that is no longer a socket so the caller drops it.
        out.other = true;
        for &(s, _) in &polled {
            if ws::sock_type(s).is_none() {
                out.dead.push(s);
            }
        }
        return out;
    }
    for (i, fd) in fds.iter().enumerate() {
        if fd.revents == 0 {
            continue;
        }
        if i == polled.len() {
            out.wake = true;
            continue;
        }
        let (s, kind) = polled[i];
        if fd.revents & (ws::POLLNVAL | ws::POLLHUP | ws::POLLERR) != 0 {
            out.dead.push(s);
            out.other = true;
            continue;
        }
        out.readable.push(s);
        if kind == SockKind::Game {
            out.game = true;
        } else {
            out.other = true;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Runtime hooks
// ---------------------------------------------------------------------------

static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_MAX_TICK_RATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_RECVFROM: AtomicUsize = AtomicUsize::new(0);
static ORIG_RECV: AtomicUsize = AtomicUsize::new(0);
static ORIG_ACCEPT: AtomicUsize = AtomicUsize::new(0);
static ORIG_SELECT: AtomicUsize = AtomicUsize::new(0);

static GT_TID: AtomicU32 = AtomicU32::new(0);
static GAME_PORT: AtomicU32 = AtomicU32::new(7777);
static WAKE_SOCK: AtomicUsize = AtomicUsize::new(0);
static WAKE_PORT: AtomicU32 = AtomicU32::new(0);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static IN_HOOK: AtomicU32 = AtomicU32::new(0);

/// Lock-free membership cache for the IAT fast path (mirrors `SOCKETS`).
static KNOWN: [AtomicUsize; SocketSet::MAX] = [const { AtomicUsize::new(0) }; SocketSet::MAX];
static SOCKETS: Mutex<SocketSet> = Mutex::new(SocketSet { entries: Vec::new() });
static GOVERNOR: Mutex<Option<IdleGovernor>> = Mutex::new(None);
static CLOCK: Mutex<ClockRateTracker> = Mutex::new(ClockRateTracker {
    prev: None,
    prev_idle: false,
    sum_wall: 0.0,
    sum_real: 0.0,
    sum_time: 0.0,
    idle_real: 0.0,
    idle_time: 0.0,
    idle_frames: 0,
    stock_clamp_loss: 0.0,
});
/// QPC microseconds when boot settled (0 = not yet).
static SETTLED_AT_US: AtomicU64 = AtomicU64::new(0);
static T0: OnceLock<Instant> = OnceLock::new();

static STAT_FRAMES: AtomicU64 = AtomicU64::new(0);
static STAT_IDLE_FRAMES: AtomicU64 = AtomicU64::new(0);
static STAT_IDLE_WAIT_US: AtomicU64 = AtomicU64::new(0);
static STAT_WAKE_GAME: AtomicU64 = AtomicU64::new(0);
static STAT_WAKE_OTHER: AtomicU64 = AtomicU64::new(0);
static STAT_WAKE_TIMEOUT: AtomicU64 = AtomicU64::new(0);
static STAT_MAX_OVERSHOOT_US: AtomicU64 = AtomicU64::new(0);
static STAT_REASONS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
static STAT_CLOCK_PPM: AtomicI64 = AtomicI64::new(i64::MIN);
static STAT_CLOCK_WINDOW_MS: AtomicU64 = AtomicU64::new(0);
static STAT_CLOCK_TRIPPED: AtomicBool = AtomicBool::new(false);
static STAT_HOOKS: AtomicU32 = AtomicU32::new(0);
static STAT_MUTED: AtomicU64 = AtomicU64::new(0);
/// Per-socket count of idle waits it ended (diagnostics).
static WAKE_BY_SOCKET: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());
static LAST_STATS_LOG_US: AtomicU64 = AtomicU64::new(0);

fn now_s() -> f64 {
    T0.get_or_init(Instant::now).elapsed().as_secs_f64()
}

#[inline]
fn valid_ptr(p: usize) -> bool {
    p > 0x10000 && p < 0x0000_7FFF_FFFF_0000 && (p & 7) == 0
}

/// Per-role cache of the last pointer proven readable (`VirtualQuery` only when a pointer changes).
/// Roles: 0 = UWorld, 1 = UNetDriver, 2 = AShooterGameMode, 3 = AGameState, 4 = ULevel,
/// 5 = AWorldSettings, 6 = UGameEngine, 7 = WorldList data, 8 = FWorldContext.
static OK_PTRS: [AtomicUsize; 9] = [const { AtomicUsize::new(0) }; 9];
const OK_SPANS: [usize; 9] = [0xB50, 0x120, 0x39E0, 0x4D0, 0x3A0, 0x1A08, 0x12A8, 0x80, 0x2C8];
static LOGGED_WORLD: AtomicUsize = AtomicUsize::new(0);

/// The `EWorldType::Game` world, found exactly like `UGameEngine::GetMaxTickRate` does (`0x02A4A89F..0x02A4A8C8`).
fn engine_game_world(engine: usize) -> usize {
    let engine = checked(6, engine);
    if engine == 0 {
        return 0;
    }
    let n = unsafe { *((engine + layout::ENGINE_WORLD_LIST_NUM) as *const i32) };
    let data = checked(7, unsafe {
        *((engine + layout::ENGINE_WORLD_LIST_DATA) as *const usize)
    });
    if data == 0 || !(1..=16).contains(&n) {
        return 0;
    }
    for i in 0..n as usize {
        let ctx = unsafe { *((data + i * 8) as *const usize) };
        let ctx = checked(8, ctx);
        if ctx == 0 {
            continue;
        }
        if unsafe { *((ctx + layout::WORLD_CONTEXT_WORLD_TYPE) as *const u8) } == layout::WORLD_TYPE_GAME {
            return unsafe { *((ctx + layout::WORLD_CONTEXT_CURRENT_WORLD) as *const usize) };
        }
    }
    0
}

/// `p` if it is a plausible, readable object pointer for `role` (0 when null / unreadable).
fn checked(role: usize, p: usize) -> usize {
    if !valid_ptr(p) {
        return 0;
    }
    if OK_PTRS[role].load(Ordering::Relaxed) == p {
        return p;
    }
    if crate::mem_fixes::is_range_readable(p, OK_SPANS[role]) {
        OK_PTRS[role].store(p, Ordering::Relaxed);
        p
    } else {
        0
    }
}

/// Read this frame's world observation from the engine's Game world. Returns `(obs, replicated_world_time)`.
fn observe_world(engine: usize) -> (WorldObs, f64, f64) {
    let mut obs = WorldObs {
        startup_settled: crate::boot_fixes::startup_settled(),
        client_connections: -1,
        active_npcs: -1,
        active_tamed_npcs: -1,
        max_undilated_frame_time: 0.0,
    };
    let world = checked(0, engine_game_world(engine));
    if world == 0 {
        return (obs, 0.0, 0.0);
    }
    let rd = |p: usize, off: usize| -> usize { unsafe { *((p + off) as *const usize) } };
    let net = checked(1, rd(world, layout::WORLD_NET_DRIVER));
    let gm = checked(2, rd(world, layout::WORLD_AUTHORITY_GAME_MODE));
    let gs = checked(3, rd(world, layout::WORLD_GAME_STATE));
    let lvl = checked(4, rd(world, layout::WORLD_PERSISTENT_LEVEL));
    let ws_ptr = if lvl != 0 {
        checked(5, rd(lvl, layout::LEVEL_WORLD_SETTINGS))
    } else {
        0
    };
    if LOGGED_WORLD.swap(world, Ordering::Relaxed) != world {
        log(&format!(
            "IDLE_TICK world=0x{world:X} net=0x{net:X} gm=0x{gm:X} gs=0x{gs:X} level=0x{lvl:X} ws=0x{ws_ptr:X}"
        ));
    }
    if net != 0 {
        obs.client_connections = unsafe { *((net + layout::NET_DRIVER_CLIENT_CONNECTIONS + 8) as *const i32) };
    }
    if gm != 0 {
        let p = gm as *const u8;
        obs.active_npcs = unsafe { ShooterGameMode::npc_active_count(p) }.unwrap_or(-1);
        obs.active_tamed_npcs = unsafe { ShooterGameMode::npc_active_count_tamed(p) }.unwrap_or(-1);
    }
    if ws_ptr != 0 {
        obs.max_undilated_frame_time =
            unsafe { WorldSettings::max_undilated_frame_time(ws_ptr as *const u8) }.unwrap_or(0.0);
    }
    let time = unsafe { *((world + layout::WORLD_TIME_SECONDS) as *const f64) };
    let real = unsafe { *((world + layout::WORLD_REAL_TIME_SECONDS) as *const f64) };
    (obs, time, real)
}

fn note_socket(s: usize) {
    let gt = GT_TID.load(Ordering::Relaxed);
    if gt == 0 || s == 0 || s == usize::MAX || SHUTTING_DOWN.load(Ordering::Relaxed) {
        return;
    }
    if unsafe { ws::GetCurrentThreadId() } != gt {
        return;
    }
    if KNOWN.iter().any(|k| k.load(Ordering::Relaxed) == s) {
        return;
    }
    let kind = match ws::sock_type(s) {
        Some(ws::SOCK_DGRAM) => {
            if ws::local_port(s).map(u32::from) == Some(GAME_PORT.load(Ordering::Relaxed)) {
                SockKind::Game
            } else {
                SockKind::Udp
            }
        }
        Some(ws::SOCK_STREAM) => SockKind::Tcp,
        _ => return,
    };
    if let Ok(mut set) = SOCKETS.lock() {
        if set.insert(s, kind) {
            if let Some(slot) = KNOWN.iter().find(|k| k.load(Ordering::Relaxed) == 0) {
                slot.store(s, Ordering::Relaxed);
            }
            log(&format!("IDLE_TICK captured GameThread socket 0x{s:X} kind={kind:?}"));
        }
    }
}

fn forget_socket(s: usize) {
    if let Ok(mut set) = SOCKETS.lock() {
        set.remove(s);
    }
    for k in KNOWN.iter() {
        if k.load(Ordering::Relaxed) == s {
            k.store(0, Ordering::Relaxed);
        }
    }
}

type FnGetMaxTickRate = unsafe extern "C" fn(this: usize, delta: f32, allow_smoothing: u8) -> f32;
type FnRecvFrom = unsafe extern "system" fn(usize, *mut u8, i32, i32, *mut u8, *mut i32) -> i32;
type FnRecv = unsafe extern "system" fn(usize, *mut u8, i32, i32) -> i32;
type FnAccept = unsafe extern "system" fn(usize, *mut u8, *mut i32) -> usize;
type FnSelect = unsafe extern "system" fn(i32, *mut u8, *mut u8, *mut u8, *const u8) -> i32;

unsafe extern "system" fn hook_recvfrom(
    s: usize,
    buf: *mut u8,
    len: i32,
    flags: i32,
    from: *mut u8,
    fromlen: *mut i32,
) -> i32 {
    note_socket(s);
    let f: FnRecvFrom = unsafe { std::mem::transmute(ORIG_RECVFROM.load(Ordering::Acquire)) };
    unsafe { f(s, buf, len, flags, from, fromlen) }
}

unsafe extern "system" fn hook_recv(s: usize, buf: *mut u8, len: i32, flags: i32) -> i32 {
    note_socket(s);
    let f: FnRecv = unsafe { std::mem::transmute(ORIG_RECV.load(Ordering::Acquire)) };
    unsafe { f(s, buf, len, flags) }
}

unsafe extern "system" fn hook_accept(s: usize, addr: *mut u8, addrlen: *mut i32) -> usize {
    note_socket(s);
    let f: FnAccept = unsafe { std::mem::transmute(ORIG_ACCEPT.load(Ordering::Acquire)) };
    unsafe { f(s, addr, addrlen) }
}

unsafe extern "system" fn hook_select(
    nfds: i32,
    readfds: *mut u8,
    writefds: *mut u8,
    exceptfds: *mut u8,
    timeout: *const u8,
) -> i32 {
    if !readfds.is_null() {
        // `fd_set { u_int fd_count; SOCKET fd_array[64]; }` (array at +8 on x64).
        let count = unsafe { *(readfds as *const u32) } as usize;
        for i in 0..count.min(4) {
            note_socket(unsafe { *((readfds as usize + 8 + i * 8) as *const usize) });
        }
    }
    let f: FnSelect = unsafe { std::mem::transmute(ORIG_SELECT.load(Ordering::Acquire)) };
    unsafe { f(nfds, readfds, writefds, exceptfds, timeout) }
}

static LAST_IDLE_END_US: AtomicU64 = AtomicU64::new(0);

fn idle_frame(engine: usize, engine_rate: f32, delta_pre: f32) {
    let base = EXE_BASE.load(Ordering::Acquire);
    if base == 0 || SHUTTING_DOWN.load(Ordering::Relaxed) {
        return;
    }
    let now = now_s();
    STAT_FRAMES.fetch_add(1, Ordering::Relaxed);
    let (obs, world_time, world_real) = observe_world(engine);

    // World-clock audit, measured identically with Wave 10 on or off, only once boot has settled.
    let now_us = (now * 1e6) as u64;
    let steady = if obs.startup_settled {
        let at = match SETTLED_AT_US.load(Ordering::Relaxed) {
            0 => {
                SETTLED_AT_US.store(now_us.max(1), Ordering::Relaxed);
                now_us
            }
            at => at,
        };
        now_us.saturating_sub(at) as f64 / 1e6 >= SETTLE_GRACE_S
    } else {
        SETTLED_AT_US.store(0, Ordering::Relaxed);
        false
    };
    let (have_wake, set_snapshot) = match SOCKETS.lock() {
        Ok(s) => (s.has_game(), s.clone()),
        Err(_) => (false, SocketSet::default()),
    };

    let decision = match GOVERNOR.lock() {
        Ok(mut g) => {
            let Some(gov) = g.as_mut() else { return };
            // One idle wait per engine frame at most.
            let last_end = LAST_IDLE_END_US.load(Ordering::Relaxed) as f64 / 1e6;
            if engine_rate > 0.0 && now - last_end < 0.5 / engine_rate as f64 {
                FrameDecision::Full(FullReason::EngineBusy)
            } else {
                gov.decide(now, &obs, engine_rate, delta_pre, have_wake)
            }
        }
        Err(_) => return,
    };

    // Audit this frame, then trip idle off for good if the world clock ever disagrees with wall time.
    let is_idle = matches!(decision, FrameDecision::Idle { .. });
    let audit = match CLOCK.lock() {
        Ok(mut c) if steady => {
            c.observe(now, world_time, world_real, is_idle);
            STAT_CLOCK_WINDOW_MS.store((c.window_s() * 1000.0) as u64, Ordering::Relaxed);
            Some((c.rate(CLOCK_MIN_WINDOW_S), c.idle_clamp_loss()))
        }
        _ => None,
    };
    if let Some((rate, idle_loss)) = audit {
        if let Some(r) = rate {
            STAT_CLOCK_PPM.store(((r - 1.0) * 1e6).round() as i64, Ordering::Relaxed);
        }
        let bad_rate = rate.is_some_and(|r| (r - 1.0).abs() > CLOCK_TOLERANCE);
        let bad_clamp = idle_loss > IDLE_CLAMP_LOSS_TRIP_S;
        if bad_rate || bad_clamp {
            if let Ok(mut g) = GOVERNOR.lock() {
                if let Some(gov) = g.as_mut().filter(|g| g.enabled) {
                    gov.disable();
                    STAT_CLOCK_TRIPPED.store(true, Ordering::Relaxed);
                    log(&format!(
                        "IDLE_TICK disabled: real_rate={rate:?} idle_clamp_loss_s={idle_loss:.4} (tolerance {CLOCK_TOLERANCE}, {IDLE_CLAMP_LOSS_TRIP_S} s)"
                    ));
                }
            }
        }
    }

    match decision {
        FrameDecision::Full(reason) => {
            STAT_REASONS[reason.index()].fetch_add(1, Ordering::Relaxed);
        }
        FrameDecision::Idle { wait_s } => {
            let timeout_ms = (wait_s * 1000.0).floor() as i32;
            let t0 = now_s();
            let out = wait_for_activity(&set_snapshot, WAKE_SOCK.load(Ordering::Relaxed), timeout_ms);
            let t1 = now_s();
            LAST_IDLE_END_US.store((t1 * 1e6) as u64, Ordering::Relaxed);
            STAT_IDLE_FRAMES.fetch_add(1, Ordering::Relaxed);
            STAT_IDLE_WAIT_US.fetch_add(((t1 - t0) * 1e6) as u64, Ordering::Relaxed);
            let overshoot_us = (((t1 - t0) - timeout_ms as f64 / 1000.0) * 1e6).max(0.0) as u64;
            STAT_MAX_OVERSHOOT_US.fetch_max(overshoot_us, Ordering::Relaxed);
            if let Ok(mut w) = WAKE_BY_SOCKET.lock() {
                for s in &out.readable {
                    if let Some(i) = w.iter().position(|(x, _)| x == s) {
                        w[i].1 += 1;
                    } else if w.len() < 64 {
                        w.push((*s, 1));
                    }
                }
            }
            for s in &out.dead {
                if ws::sock_type(*s).is_some() {
                    if SOCKETS.lock().map(|mut set| set.mute(*s)).unwrap_or(false) {
                        STAT_MUTED.fetch_add(1, Ordering::Relaxed);
                    }
                } else {
                    forget_socket(*s);
                }
            }
            if out.wake {
                ws::drain(WAKE_SOCK.load(Ordering::Relaxed));
            }
            if out.game {
                STAT_WAKE_GAME.fetch_add(1, Ordering::Relaxed);
                if let Ok(mut g) = GOVERNOR.lock() {
                    if let Some(gov) = g.as_mut() {
                        gov.on_game_packet(t1);
                    }
                }
            } else if out.other || out.wake {
                STAT_WAKE_OTHER.fetch_add(1, Ordering::Relaxed);
            } else {
                STAT_WAKE_TIMEOUT.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    // Periodic stats line (bench logs survive abrupt exits).
    let last = LAST_STATS_LOG_US.load(Ordering::Relaxed);
    if now_us.saturating_sub(last) >= 15_000_000
        && LAST_STATS_LOG_US
            .compare_exchange(last, now_us, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        let dead = SOCKETS.lock().map(|mut s| purge_dead(&mut s)).unwrap_or_default();
        for s in dead {
            forget_socket(s);
        }
        log_stats(&obs);
    }
}

unsafe extern "C" fn hook_get_max_tick_rate(this: usize, delta: f32, allow_smoothing: u8) -> f32 {
    let orig: FnGetMaxTickRate = unsafe { std::mem::transmute(ORIG_GET_MAX_TICK_RATE.load(Ordering::Acquire)) };
    let rate = unsafe { orig(this, delta, allow_smoothing) };
    // Only `UEngine::UpdateTimeAndHandleMaxTickRate` passes `bAllowFrameRateSmoothing == true` (0x0329E022).
    if allow_smoothing == 0 {
        return rate;
    }
    IN_HOOK.fetch_add(1, Ordering::AcqRel);
    if GT_TID.load(Ordering::Relaxed) == 0 {
        GT_TID.store(unsafe { ws::GetCurrentThreadId() }, Ordering::Relaxed);
    }
    idle_frame(this, rate, delta);
    IN_HOOK.fetch_sub(1, Ordering::AcqRel);
    rate
}

fn log_stats(obs: &WorldObs) {
    let frames = STAT_FRAMES.load(Ordering::Relaxed);
    let idle = STAT_IDLE_FRAMES.load(Ordering::Relaxed);
    let mut reasons = String::new();
    for r in FullReason::ALL {
        let n = STAT_REASONS[r.index()].load(Ordering::Relaxed);
        if n > 0 {
            reasons.push_str(&format!(" {}={n}", r.name()));
        }
    }
    let ppm = STAT_CLOCK_PPM.load(Ordering::Relaxed);
    let clock = if ppm == i64::MIN {
        "n/a".to_string()
    } else {
        format!("{:.6}", 1.0 + ppm as f64 / 1e6)
    };
    let wakes_by = WAKE_BY_SOCKET.lock().map(|w| w.clone()).unwrap_or_default();
    let socks = SOCKETS
        .lock()
        .map(|s| {
            s.entries
                .iter()
                .map(|(x, k)| {
                    let n = wakes_by.iter().find(|(y, _)| y == x).map_or(0, |e| e.1);
                    format!("{x:X}:{k:?}:{n}")
                })
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    let enabled = GOVERNOR
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|g| g.enabled))
        .unwrap_or(false);
    let (idle_rate, idle_loss, stock_loss, audited_idle) = CLOCK
        .lock()
        .map(|c| {
            (
                c.idle_world_rate(),
                c.idle_clamp_loss(),
                c.stock_clamp_loss(),
                c.idle_frames(),
            )
        })
        .unwrap_or((None, 0.0, 0.0, 0));
    let idle_rate = idle_rate.map_or("n/a".to_string(), |r| format!("{r:.6}"));
    log(&format!(
        "IDLE_STATS enabled={enabled} frames={frames} idle_frames={idle} idle_wait_s={:.2} wakes game={} other={} timeout={} muted_sockets={} max_overshoot_ms={:.2} real_clock_rate={clock} clock_window_s={:.1} idle_world_rate={idle_rate} idle_clamp_loss_s={idle_loss:.4} audited_idle_frames={audited_idle} stock_clamp_loss_s={stock_loss:.3} clock_tripped={} conns={} active_npcs={} tamed_active={} max_undilated={:.3} sockets=[{socks}] full:{reasons}",
        STAT_IDLE_WAIT_US.load(Ordering::Relaxed) as f64 / 1e6,
        STAT_WAKE_GAME.load(Ordering::Relaxed),
        STAT_WAKE_OTHER.load(Ordering::Relaxed),
        STAT_WAKE_TIMEOUT.load(Ordering::Relaxed),
        STAT_MUTED.load(Ordering::Relaxed),
        STAT_MAX_OVERSHOOT_US.load(Ordering::Relaxed) as f64 / 1000.0,
        STAT_CLOCK_WINDOW_MS.load(Ordering::Relaxed) as f64 / 1000.0,
        STAT_CLOCK_TRIPPED.load(Ordering::Relaxed),
        obs.client_connections,
        obs.active_npcs,
        obs.active_tamed_npcs,
        obs.max_undilated_frame_time,
    ));
}

fn install_iat_hooks(h: &HostApi) -> u32 {
    let base = h.exe_base;
    let size = h.exe_size as usize;
    let read = |rva: u32, len: usize| -> Option<&'static [u8]> {
        let end = (rva as usize).checked_add(len)?;
        if end > size {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts((base + rva as usize) as *const u8, len) })
    };
    let slots = find_named_imports(&read, "WS2_32.dll", &WS2_READS);
    let mut n = 0;
    for slot in slots {
        let (repl, orig): (usize, &AtomicUsize) = match slot.name.as_str() {
            "recvfrom" => (hook_recvfrom as *const () as usize, &ORIG_RECVFROM),
            "recv" => (hook_recv as *const () as usize, &ORIG_RECV),
            "accept" => (hook_accept as *const () as usize, &ORIG_ACCEPT),
            "select" => (hook_select as *const () as usize, &ORIG_SELECT),
            _ => continue,
        };
        let rc = unsafe { (h.hook_vtable_slot)(base + slot.iat_rva as usize, slot.index, repl, orig) };
        if rc == 0 {
            n += 1;
        }
        log(&format!(
            "IDLE_TICK IAT WS2_32!{} slot=0x{:X}[{}] rc={rc}",
            slot.name, slot.iat_rva, slot.index
        ));
    }
    n
}

pub fn install(h: &HostApi) {
    EXE_BASE.store(h.exe_base, Ordering::Release);
    SHUTTING_DOWN.store(false, Ordering::Release);
    let _ = now_s();

    let cmdline: String = std::env::args().collect::<Vec<_>>().join(" ");
    let env_on = std::env::var("ASA_WAVE10").ok().as_deref() != Some("0");
    let enabled = env_on && cmdline_allows_idle(&cmdline);
    let idle_hz = std::env::var("ASA_IDLE_HZ")
        .ok()
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 1.0 && *v <= 30.0)
        .unwrap_or(DEFAULT_IDLE_HZ);
    GAME_PORT.store(parse_game_port(&cmdline) as u32, Ordering::Relaxed);
    if let Ok(mut g) = GOVERNOR.lock() {
        *g = Some(IdleGovernor::new(enabled, idle_hz));
    }

    // GetMaxTickRate vtable slots (observer-only when disabled, so W9 vs W10 report the same clock metric).
    let expected = h.exe_base + funcs::GAME_ENGINE_GET_MAX_TICK_RATE as usize;
    let slot = (vtables::GET_MAX_TICK_RATE_SLOT_OFFSET / 8) as usize;
    let mut vt_ok = 0;
    for entry in [
        vtables::GAME_ENGINE_GET_MAX_TICK_RATE_ENTRY,
        vtables::SHOOTER_ENGINE_GET_MAX_TICK_RATE_ENTRY,
    ] {
        let entry_addr = h.exe_base + entry as usize;
        let cur = unsafe { *(entry_addr as *const usize) };
        let vt_base = entry_addr - vtables::GET_MAX_TICK_RATE_SLOT_OFFSET as usize;
        // `cur` may already be a loader stub after a hot-reload; the registry keeps the original.
        let rc = unsafe {
            (h.hook_vtable_slot)(
                vt_base,
                slot,
                hook_get_max_tick_rate as *const () as usize,
                &ORIG_GET_MAX_TICK_RATE,
            )
        };
        let orig = ORIG_GET_MAX_TICK_RATE.load(Ordering::Acquire);
        if rc == 0 && orig == expected {
            vt_ok += 1;
        } else {
            log(&format!(
                "IDLE_TICK vtable entry 0x{entry:X} rc={rc} cur=0x{cur:X} orig=0x{orig:X} expected=0x{expected:X}"
            ));
        }
    }
    let iat = if vt_ok == 2 { install_iat_hooks(h) } else { 0 };
    STAT_HOOKS.store(vt_ok * 100 + iat, Ordering::Relaxed);

    ws::startup();
    if WAKE_SOCK.load(Ordering::Relaxed) == 0 {
        if let Some((s, p)) = ws::loopback_udp() {
            WAKE_SOCK.store(s, Ordering::Relaxed);
            WAKE_PORT.store(p as u32, Ordering::Relaxed);
        }
    }

    if vt_ok != 2 {
        if let Ok(mut g) = GOVERNOR.lock() {
            if let Some(gov) = g.as_mut() {
                gov.disable();
            }
        }
    }
    log(&format!(
        "IDLE_TICK installed: enabled={} (ASA_WAVE10={}, cmdline_ok={}) idle_hz={idle_hz} game_port={} vtables={vt_ok}/2 iat_hooks={iat} wake_port={}",
        enabled && vt_ok == 2,
        if env_on { 1 } else { 0 },
        cmdline_allows_idle(&cmdline),
        GAME_PORT.load(Ordering::Relaxed),
        WAKE_PORT.load(Ordering::Relaxed),
    ));
}

/// Called from `asa_payload_shutdown` after the loader has detached every hook: wake any in-flight idle
/// wait and let it return before `FreeLibrary` unmaps this code.
pub fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::Release);
    let s = WAKE_SOCK.load(Ordering::Relaxed);
    let p = WAKE_PORT.load(Ordering::Relaxed) as u16;
    if s != 0 && p != 0 {
        ws::send_loopback(s, p, b"w");
    }
    let t0 = Instant::now();
    while IN_HOOK.load(Ordering::Acquire) != 0 && t0.elapsed().as_millis() < 2000 {
        std::thread::yield_now();
    }
    let s = WAKE_SOCK.swap(0, Ordering::AcqRel);
    if s != 0 {
        unsafe { ws::closesocket(s) };
    }
}

pub fn flush_stats() {
    if host().is_none() {
        return;
    }
    let obs = WorldObs {
        startup_settled: crate::boot_fixes::startup_settled(),
        client_connections: -1,
        active_npcs: -1,
        active_tamed_npcs: -1,
        max_undilated_frame_time: 0.0,
    };
    log_stats(&obs);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_obs() -> WorldObs {
        WorldObs {
            startup_settled: true,
            client_connections: 0,
            active_npcs: 0,
            active_tamed_npcs: 0,
            max_undilated_frame_time: 0.4,
        }
    }

    fn settled_gov() -> (IdleGovernor, f64) {
        let mut g = IdleGovernor::new(true, DEFAULT_IDLE_HZ);
        assert_eq!(
            g.decide(0.0, &empty_obs(), 30.0, 0.001, true),
            FrameDecision::Full(FullReason::SettleGrace)
        );
        (g, SETTLE_GRACE_S + 0.01)
    }

    #[test]
    fn idle_period_respects_max_undilated_frame_time() {
        assert!((idle_period_s(3.0, 0.4) - 1.0 / 3.0).abs() < 1e-12);
        // MaxUndilatedFrameTime 0.25 s -> period capped to 0.225 s so FixupDeltaSeconds never clamps.
        assert!((idle_period_s(3.0, 0.25) - 0.225).abs() < 1e-9);
        assert!((idle_period_s(3.0, 0.0) - 1.0 / 3.0).abs() < 1e-12);
        assert!((idle_period_s(f32::NAN, 0.4) - 1.0 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn idle_wait_keeps_engine_wait_positive_and_frame_at_period() {
        let period = 1.0 / 3.0;
        let w = idle_wait_s(period, 30.0, 0.001).unwrap();
        // Our wait + the engine's full 1/30 period = idle period exactly.
        assert!((w + 1.0 / 30.0 - period).abs() < 1e-9);
        // Frame ran long: engine would skip its clock re-read -> never idle.
        assert_eq!(idle_wait_s(period, 30.0, 1.0 / 30.0 - 0.001), None);
        assert_eq!(idle_wait_s(period, 30.0, 0.05), None);
        // Nothing to gain when the engine rate is already at or below the idle rate.
        assert_eq!(idle_wait_s(period, 3.0, 0.001), None);
        assert_eq!(idle_wait_s(period, 0.0, 0.001), None);
        assert_eq!(idle_wait_s(period, f32::INFINITY, 0.001), None);
    }

    #[test]
    fn governor_waits_for_boot_settle_and_grace() {
        let mut g = IdleGovernor::new(true, DEFAULT_IDLE_HZ);
        let mut o = empty_obs();
        o.startup_settled = false;
        assert_eq!(
            g.decide(0.0, &o, 30.0, 0.001, true),
            FrameDecision::Full(FullReason::NotSettled)
        );
        o.startup_settled = true;
        assert_eq!(
            g.decide(1.0, &o, 30.0, 0.001, true),
            FrameDecision::Full(FullReason::SettleGrace)
        );
        assert_eq!(
            g.decide(1.0 + SETTLE_GRACE_S - 0.1, &o, 30.0, 0.001, true),
            FrameDecision::Full(FullReason::SettleGrace)
        );
        assert!(matches!(
            g.decide(1.0 + SETTLE_GRACE_S + 0.1, &o, 30.0, 0.001, true),
            FrameDecision::Idle { .. }
        ));
    }

    #[test]
    fn governor_never_idles_with_players_active_npcs_or_unknown_state() {
        let (mut g, t) = settled_gov();
        let mut o = empty_obs();
        assert!(matches!(g.decide(t, &o, 30.0, 0.001, true), FrameDecision::Idle { .. }));

        o.client_connections = 1;
        assert_eq!(
            g.decide(t + 1.0, &o, 30.0, 0.001, true),
            FrameDecision::Full(FullReason::Players)
        );
        o.client_connections = 0;
        // Last player left: full rate for PLAYER_GRACE_S.
        assert_eq!(
            g.decide(t + 2.0, &o, 30.0, 0.001, true),
            FrameDecision::Full(FullReason::PlayerGrace)
        );
        assert_eq!(
            g.decide(t + 1.0 + PLAYER_GRACE_S - 0.01, &o, 30.0, 0.001, true),
            FrameDecision::Full(FullReason::PlayerGrace)
        );
        assert!(matches!(
            g.decide(t + 1.0 + PLAYER_GRACE_S + 0.01, &o, 30.0, 0.001, true),
            FrameDecision::Idle { .. }
        ));

        let t2 = t + 100.0;
        o.active_npcs = 120; // `server:heavy` admin-spawned active dinos with 0 players.
        assert_eq!(
            g.decide(t2, &o, 30.0, 0.001, true),
            FrameDecision::Full(FullReason::ActiveNpcs)
        );
        o.active_npcs = 0;
        o.active_tamed_npcs = 3;
        assert_eq!(
            g.decide(t2 + 0.1, &o, 30.0, 0.001, true),
            FrameDecision::Full(FullReason::ActiveNpcs)
        );
        o.active_tamed_npcs = 0;
        assert_eq!(
            g.decide(t2 + 0.2, &o, 30.0, 0.001, true),
            FrameDecision::Full(FullReason::NpcGrace)
        );
        assert!(matches!(
            g.decide(t2 + 0.1 + ACTIVE_NPC_GRACE_S + 0.01, &o, 30.0, 0.001, true),
            FrameDecision::Idle { .. }
        ));

        for bad in [
            WorldObs {
                client_connections: -1,
                ..empty_obs()
            },
            WorldObs {
                active_npcs: -1,
                ..empty_obs()
            },
            WorldObs {
                active_tamed_npcs: -1,
                ..empty_obs()
            },
        ] {
            assert_eq!(
                g.decide(t2 + 50.0, &bad, 30.0, 0.001, true),
                FrameDecision::Full(FullReason::Unknown)
            );
        }
        // No captured game socket -> no wake-on-packet -> never idle.
        assert_eq!(
            g.decide(t2 + 50.0, &o, 30.0, 0.001, false),
            FrameDecision::Full(FullReason::NoWakeSocket)
        );
        // Long frame -> engine would not re-read its clock -> never idle.
        assert_eq!(
            g.decide(t2 + 50.0, &o, 30.0, 0.04, true),
            FrameDecision::Full(FullReason::EngineBusy)
        );
    }

    #[test]
    fn game_packet_forces_stock_rate_for_grace() {
        let (mut g, t) = settled_gov();
        let o = empty_obs();
        g.on_game_packet(t);
        assert_eq!(
            g.decide(t + 0.01, &o, 30.0, 0.001, true),
            FrameDecision::Full(FullReason::PacketGrace)
        );
        assert_eq!(
            g.decide(t + PACKET_GRACE_S - 0.01, &o, 30.0, 0.001, true),
            FrameDecision::Full(FullReason::PacketGrace)
        );
        assert!(matches!(
            g.decide(t + PACKET_GRACE_S + 0.01, &o, 30.0, 0.001, true),
            FrameDecision::Idle { .. }
        ));
    }

    #[test]
    fn disabled_governor_is_pure_stock() {
        let mut g = IdleGovernor::new(false, DEFAULT_IDLE_HZ);
        for i in 0..100 {
            assert_eq!(
                g.decide(i as f64, &empty_obs(), 30.0, 0.001, true),
                FrameDecision::Full(FullReason::Disabled)
            );
        }
    }

    /// Model of `UEngine::UpdateTimeAndHandleMaxTickRate` (0x0329DF05..0x0329E2B9) with the Wave 10 hook:
    /// DeltaTime_pre = now - LastRealTime; Rate = GetMaxTickRate(...) [hook waits here];
    /// WaitTime = max(1/Rate - DeltaTime_pre, 0); if WaitTime > 0 { sleep; now = clock() };
    /// DeltaSeconds = now - LastRealTime. World time must equal wall time exactly, every frame.
    #[test]
    fn engine_loop_model_preserves_world_clock_exactly() {
        let mut g = IdleGovernor::new(true, DEFAULT_IDLE_HZ);
        let o = empty_obs();
        let engine_rate = 30.0f32;
        let mut wall = 100.0f64;
        let mut last_real = wall;
        let mut world = 0.0f64;
        let start_wall = wall;
        let mut idle_frames = 0;
        let mut frames = 0;
        let work = [0.0008, 0.0012, 0.0009, 0.0030, 0.0011];
        while wall - start_wall < 120.0 {
            // Game work for this frame.
            wall += work[frames % work.len()];
            let delta_pre = (wall - last_real) as f32;
            if let FrameDecision::Idle { wait_s } = g.decide(wall, &o, engine_rate, delta_pre, true) {
                // Packet arrives early in 1 of 7 idle frames.
                let w = if idle_frames % 7 == 3 { wait_s * 0.25 } else { wait_s };
                wall += w;
                idle_frames += 1;
            }
            let wait_time = (1.0 / engine_rate as f64 - delta_pre as f64).max(0.0);
            assert!(
                wait_time > 0.0,
                "engine must always re-read the clock after an idle wait"
            );
            wall += wait_time;
            let delta_seconds = wall - last_real;
            assert!(
                delta_seconds <= 0.4 * UNDILATED_SAFETY + 1e-9,
                "frame {frames} dt {delta_seconds}"
            );
            world += delta_seconds;
            last_real = wall;
            frames += 1;
        }
        assert!(
            (world - (wall - start_wall)).abs() < 1e-9,
            "world clock drifted: {world} vs {}",
            wall - start_wall
        );
        assert!(
            idle_frames > 300,
            "expected ~3 Hz idle after settle grace, got {idle_frames} in {frames}"
        );
        // 10 s settle grace at 30 Hz (~300 frames) + ~110 s at ~3 Hz (~365 frames incl. early wakes).
        let fps = frames as f64 / (wall - start_wall);
        assert!(fps < 6.0, "idle fps {fps}");
    }

    /// Simulates `UWorld::Tick`: `RealTimeSeconds += raw dt`, `TimeSeconds += min(dt, MaxUndilatedFrameTime)`.
    fn run_world(frames: &[(f64, bool)], max_undilated: f64) -> ClockRateTracker {
        let mut c = ClockRateTracker::default();
        let (mut wall, mut time, mut real) = (100.0, 5.0, 5.0);
        for &(dt, idle) in frames {
            c.observe(wall, time, real, idle);
            wall += dt;
            real += dt;
            time += dt.min(max_undilated);
        }
        c.observe(wall, time, real, false);
        c
    }

    #[test]
    fn clock_audit_exact_for_idle_frames() {
        // 10 s at 30 Hz, then 100 s at 3 Hz idle.
        let mut frames = vec![(1.0 / 30.0, false); 300];
        frames.extend(vec![(1.0 / 3.0, true); 300]);
        let c = run_world(&frames, 0.5);
        assert!((c.rate(CLOCK_MIN_WINDOW_S).unwrap() - 1.0).abs() < 1e-9);
        assert_eq!(c.idle_frames(), 300);
        assert!(c.idle_clamp_loss() < 1e-9);
        assert!((c.idle_world_rate().unwrap() - 1.0).abs() < 1e-9);
        assert_eq!(c.rate(1e9), None);
    }

    /// Live run `2026-12-10T04-55-05`: a stock boot hitch clamped by `MaxUndilatedFrameTime` lost world time
    /// once and a replicated-time ruler misread it as idle drift. Stock clamps stay out of the idle numbers.
    #[test]
    fn clock_audit_separates_stock_hitch_clamps_from_idle() {
        let mut frames = vec![(1.0 / 30.0, false); 100];
        frames.push((8.0, false)); // stock hitch: 7.5 s clamped away
        frames.extend(vec![(1.0 / 3.0, true); 100]);
        let c = run_world(&frames, 0.5);
        assert!((c.stock_clamp_loss() - 7.5).abs() < 1e-9);
        assert!(c.idle_clamp_loss() < 1e-9);
        assert!((c.idle_world_rate().unwrap() - 1.0).abs() < 1e-9);
        // RealTimeSeconds still tracks wall time exactly through the hitch.
        assert!((c.rate(1.0).unwrap() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn clock_audit_catches_clamped_idle_frames_and_lost_waits() {
        // Idle period longer than MaxUndilatedFrameTime would be clamped -> detected.
        let frames = vec![(0.6, true); 60];
        let c = run_world(&frames, 0.5);
        assert!(c.idle_clamp_loss() > IDLE_CLAMP_LOSS_TRIP_S);
        assert!(c.idle_world_rate().unwrap() < 0.9);
        // If the engine had not re-read its clock after our wait, RealTimeSeconds would lag wall time.
        let mut c = ClockRateTracker::default();
        let (mut wall, mut real) = (0.0, 1.0);
        for _ in 0..200 {
            c.observe(wall, real, real, true);
            wall += 1.0 / 3.0;
            real += 1.0 / 30.0; // world only saw the engine's own 1/30 wait
        }
        assert!((c.rate(CLOCK_MIN_WINDOW_S).unwrap() - 0.1).abs() < 1e-6);
    }

    #[test]
    fn cmdline_gates_and_port_parse() {
        assert!(cmdline_allows_idle(
            "ArkAscendedServer.exe TheIsland_WP?listen?Port=7777 -log"
        ));
        assert!(!cmdline_allows_idle(
            "ArkAscendedServer.exe TheIsland_WP?listen -DynamicTargetFPS=30"
        ));
        assert!(!cmdline_allows_idle("ArkAscendedServer.exe TheIsland_WP -benchmark"));
        assert_eq!(
            parse_game_port("TheIsland_WP?listen?Port=17777?QueryPort=37015?RCONPort=32330"),
            17777
        );
        assert_eq!(
            parse_game_port("TheIsland_WP?listen?QueryPort=27015?RCONPort=27020?Port=7877"),
            7877
        );
        assert_eq!(parse_game_port("TheIsland_WP?listen?RCONPort=27020"), 7777);
        assert_eq!(parse_game_port("TheIsland_WP?listen -Port=7790"), 7790);
    }

    #[test]
    fn socket_set_dedups_caps_and_removes() {
        let mut s = SocketSet::default();
        assert!(s.insert(0x100, SockKind::Game));
        assert!(!s.insert(0x100, SockKind::Game));
        assert!(!s.insert(0, SockKind::Tcp));
        assert!(!s.insert(usize::MAX, SockKind::Tcp));
        assert!(s.has_game());
        for i in 0..100 {
            s.insert(0x200 + i * 4, SockKind::Tcp);
        }
        assert_eq!(s.entries.len(), SocketSet::MAX);
        assert!(s.remove(0x100));
        assert!(!s.has_game());
    }

    /// Real Winsock: an idle wait on the game socket ends within milliseconds of a packet, reports it as a
    /// game wake without consuming it (the engine still reads it), times out when quiet, and the loopback
    /// wake socket interrupts it for hot-reload.
    #[test]
    fn wait_for_activity_wakes_on_packet_without_consuming_it() {
        ws::startup();
        let (game, game_port) = ws::loopback_udp().expect("game sock");
        let (rcon_like, _) = ws::loopback_udp().expect("other sock");
        let (wake, wake_port) = ws::loopback_udp().expect("wake sock");
        let (client, _) = ws::loopback_udp().expect("client sock");
        let mut set = SocketSet::default();
        set.insert(game, SockKind::Game);
        set.insert(rcon_like, SockKind::Udp);

        // Quiet: times out at ~the requested timeout.
        let t0 = Instant::now();
        let out = wait_for_activity(&set, wake, 60);
        let quiet_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(out.timed_out && !out.game && !out.wake, "{out:?}");
        assert!(quiet_ms >= 50.0, "returned early after {quiet_ms} ms");

        // Packet sent 40 ms into a 300 ms idle wait: wakes immediately.
        let sender = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(40));
            let sent_at = Instant::now();
            assert!(ws::send_loopback(client, game_port, b"hello"));
            sent_at
        });
        let out = wait_for_activity(&set, wake, 300);
        let woke_at = Instant::now();
        let sent_at = sender.join().unwrap();
        let latency_ms = woke_at.duration_since(sent_at).as_secs_f64() * 1000.0;
        assert!(out.game && !out.timed_out, "{out:?}");
        assert!(latency_ms < 15.0, "wake latency {latency_ms} ms");
        // Not consumed: the datagram is still there for the engine.
        assert_eq!(ws::drain(game), 1);

        // Hot-reload wake: loopback ping ends the wait and is not a game wake.
        assert!(ws::send_loopback(client, wake_port, b"w"));
        let out = wait_for_activity(&set, wake, 300);
        assert!(out.wake && !out.game, "{out:?}");
        assert_eq!(ws::drain(wake), 1);

        // Closed socket: never a false game wake or a busy loop, and `purge_dead` drops it.
        unsafe { ws::closesocket(rcon_like) };
        let t0 = Instant::now();
        let out = wait_for_activity(&set, wake, 30);
        assert!(!out.game, "{out:?}");
        assert!(out.timed_out || out.dead.contains(&rcon_like), "{out:?}");
        assert!(out.timed_out == (t0.elapsed().as_millis() >= 25), "{out:?}");
        assert_eq!(purge_dead(&mut set), vec![rcon_like]);
        assert!(set.contains(game) && !set.contains(rcon_like));

        assert_eq!(ws::sock_type(game), Some(ws::SOCK_DGRAM));
        assert_eq!(ws::local_port(game), Some(game_port));
        for s in [game, wake, client] {
            unsafe { ws::closesocket(s) };
        }
    }

    /// Live run `2026-12-10T05-07-17`: a hung-up TCP socket the engine kept `select`ing ended ~320 idle
    /// waits instantly. A hung-up socket that is still a socket is muted: known, never polled again.
    #[test]
    fn hung_up_tcp_socket_is_muted_not_polled() {
        ws::startup();
        let any = ws::SOCKADDR_IN {
            sin_family: ws::AF_INET as u16,
            sin_port: 0,
            sin_addr: u32::from_ne_bytes([127, 0, 0, 1]),
            sin_zero: [0; 8],
        };
        let l = unsafe { ws::socket(ws::AF_INET, ws::SOCK_STREAM, 6) };
        assert_eq!(unsafe { ws::bind(l, (&any as *const ws::SOCKADDR_IN).cast(), 16) }, 0);
        assert_eq!(unsafe { ws::listen(l, 4) }, 0);
        let port = ws::local_port(l).unwrap();
        let c = unsafe { ws::socket(ws::AF_INET, ws::SOCK_STREAM, 6) };
        let to = ws::SOCKADDR_IN {
            sin_port: port.to_be(),
            ..any
        };
        assert_eq!(unsafe { ws::connect(c, (&to as *const ws::SOCKADDR_IN).cast(), 16) }, 0);
        let a = unsafe { ws::accept(l, std::ptr::null_mut(), std::ptr::null_mut()) };
        assert_ne!(a, ws::INVALID_SOCKET);
        unsafe { ws::closesocket(a) }; // peer hangs up

        let mut set = SocketSet::default();
        set.insert(c, SockKind::Tcp);
        let out = wait_for_activity(&set, 0, 200);
        assert!(!out.timed_out && !out.game, "hang-up must be visible: {out:?}");
        assert_eq!(
            ws::sock_type(c),
            Some(ws::SOCK_STREAM),
            "still a socket -> mute, not forget"
        );
        assert!(set.mute(c));
        assert!(!set.mute(c), "mute is idempotent");
        assert!(set.contains(c), "muted socket stays known so it is not recaptured");
        let t0 = Instant::now();
        let out = wait_for_activity(&set, 0, 60);
        assert!(out.timed_out, "muted socket must not end waits: {out:?}");
        assert!(t0.elapsed().as_millis() >= 50);
        for s in [c, l] {
            unsafe { ws::closesocket(s) };
        }
        assert_eq!(purge_dead(&mut set), vec![c], "closed handle is finally forgotten");
    }

    fn put(buf: &mut [u8], at: usize, bytes: &[u8]) {
        buf[at..at + bytes.len()].copy_from_slice(bytes);
    }

    #[test]
    fn import_walker_finds_ws2_slots_in_synthetic_pe() {
        let mut img = vec![0u8; 0x3000];
        put(&mut img, 0x3C, &0x80u32.to_le_bytes());
        put(&mut img, 0x80, &0x0000_4550u32.to_le_bytes());
        let opt = 0x80 + 24;
        put(&mut img, opt, &0x20Bu16.to_le_bytes());
        put(&mut img, opt + 120, &0x1000u32.to_le_bytes());
        // Descriptor 0: KERNEL32 (ignored), descriptor 1: WS2_32, then terminator.
        let names = 0x1100;
        put(&mut img, names, b"KERNEL32.dll\0");
        put(&mut img, names + 0x20, b"WS2_32.dll\0");
        let ws_oft = 0x1200u32;
        let ws_ft = 0x1300u32;
        put(&mut img, 0x1000 + 20 + 0, &ws_oft.to_le_bytes());
        put(&mut img, 0x1000 + 20 + 12, &((names + 0x20) as u32).to_le_bytes());
        put(&mut img, 0x1000 + 20 + 16, &ws_ft.to_le_bytes());
        put(&mut img, 0x1000 + 12, &(names as u32).to_le_bytes());
        put(&mut img, 0x1000 + 16, &0x1400u32.to_le_bytes());
        // WS2_32 thunks: ordinal #3, select, recvfrom, inet_pton, 0.
        let hn = 0x1800usize;
        put(&mut img, hn, b"\0\0select\0");
        put(&mut img, hn + 0x10, b"\0\0recvfrom\0");
        put(&mut img, hn + 0x20, b"\0\0inet_pton\0");
        let thunks: [u64; 5] = [(1u64 << 63) | 3, hn as u64, hn as u64 + 0x10, hn as u64 + 0x20, 0];
        for (i, t) in thunks.iter().enumerate() {
            put(&mut img, ws_oft as usize + i * 8, &t.to_le_bytes());
        }
        let read = |rva: u32, len: usize| -> Option<&[u8]> { img.get(rva as usize..rva as usize + len) };
        let got = find_named_imports(&read, "ws2_32.DLL", &[("recvfrom", 0), ("recv", 0), ("select", 0)]);
        assert_eq!(
            got,
            vec![
                ImportSlot {
                    name: "select".into(),
                    iat_rva: ws_ft,
                    index: 1
                },
                ImportSlot {
                    name: "recvfrom".into(),
                    iat_rva: ws_ft,
                    index: 2
                },
            ]
        );
        // Ordinal imports (`#3` = closesocket) resolve through the ordinal table.
        let got = find_named_imports(&read, "WS2_32.dll", &[("closesocket", 3), ("recvfrom", 17)]);
        assert_eq!(
            got,
            vec![
                ImportSlot {
                    name: "closesocket".into(),
                    iat_rva: ws_ft,
                    index: 0
                },
                ImportSlot {
                    name: "recvfrom".into(),
                    iat_rva: ws_ft,
                    index: 2
                },
            ]
        );
        // Matching the real WS2_32 ordinal table.
        assert_eq!(WS2_READS.iter().find(|w| w.0 == "recvfrom").map(|w| w.1), Some(17));
    }

    /// When the real server exe is installed, its `WS2_32` imports must include the socket reads we hook.
    #[test]
    fn import_walker_resolves_real_server_ws2_imports_when_installed() {
        let root = std::env::var("ASA_SERVER_DIR").unwrap_or_else(|_| r"C:\Users\Jk101\asa-server".into());
        let exe = std::path::Path::new(&root).join(r"server\ShooterGame\Binaries\Win64\ArkAscendedServer.exe");
        let Ok(file) = std::fs::read(&exe) else {
            eprintln!("skip: {} not present", exe.display());
            return;
        };
        // Map sections to RVAs.
        let e_lfanew = u32::from_le_bytes(file[0x3C..0x40].try_into().unwrap()) as usize;
        let nsec = u16::from_le_bytes(file[e_lfanew + 6..e_lfanew + 8].try_into().unwrap()) as usize;
        let opt_size = u16::from_le_bytes(file[e_lfanew + 20..e_lfanew + 22].try_into().unwrap()) as usize;
        let sec0 = e_lfanew + 24 + opt_size;
        let mut secs = Vec::new();
        for i in 0..nsec {
            let s = sec0 + i * 40;
            let vsize = u32::from_le_bytes(file[s + 8..s + 12].try_into().unwrap());
            let va = u32::from_le_bytes(file[s + 12..s + 16].try_into().unwrap());
            let rsize = u32::from_le_bytes(file[s + 16..s + 20].try_into().unwrap());
            let raw = u32::from_le_bytes(file[s + 20..s + 24].try_into().unwrap());
            secs.push((va, vsize.max(rsize), raw));
        }
        let read = |rva: u32, len: usize| -> Option<&[u8]> {
            if (rva as usize) + len <= 0x1000 {
                return file.get(rva as usize..rva as usize + len);
            }
            for &(va, size, raw) in &secs {
                if rva >= va && rva + len as u32 <= va + size {
                    let off = (raw + (rva - va)) as usize;
                    return file.get(off..off + len);
                }
            }
            None
        };
        let got = find_named_imports(&read, "WS2_32.dll", &WS2_READS);
        let names: Vec<&str> = got.iter().map(|s| s.name.as_str()).collect();
        eprintln!("ArkAscendedServer.exe WS2_32 reads: {got:?}");
        assert!(names.contains(&"recvfrom"), "WS2_32 imports found: {names:?}");
        assert!(got.iter().all(|s| s.iat_rva == got[0].iat_rva), "one WS2_32 IAT block");
    }

    #[test]
    fn verified_wave10_targets_are_registered() {
        let names: Vec<&str> = asa_abi::VERIFIED_TARGETS.iter().map(|t| t.name).collect();
        for n in [
            "UGameEngine::GetMaxTickRate",
            "UEngine::UpdateTimeAndHandleMaxTickRate_GetMaxTickRateCall",
            "UEngine::UpdateTimeAndHandleMaxTickRate_WaitReread",
        ] {
            assert!(names.contains(&n), "{n} missing from VERIFIED_TARGETS");
        }
        assert_eq!(vtables::GET_MAX_TICK_RATE_SLOT_OFFSET % 8, 0);
        // The call site encodes the same slot the hook patches (`FF 90 38 03 00 00`).
        let call = asa_abi::hooks::UPDATE_TIME_GET_MAX_TICK_RATE_CALL.expected_bytes;
        assert_eq!(&call[13..19], &[0xFF, 0x90, 0x38, 0x03, 0x00, 0x00]);
        // bAllowFrameRateSmoothing = true at the UpdateTime call site (`mov r8b, 1`).
        assert_eq!(&call[3..6], &[0x41, 0xB0, 0x01]);
    }
}

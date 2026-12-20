//! Server-side connection drop diagnostics (`UNetConnection::Close` tap).
//!
//! Stock Linux `ShooterGameServer` logs `UNetConnection::Tick` timeouts and `UNetConnection::Close`
//! only to suppressed `LogNet` / `FConnection::Logf` channels, leaving `<map>.log` and the systemd
//! journal silent on drops. Tapping `UNetConnection::Close` captures which timeout or caller fired,
//! elapsed time since last packet, client login/connection state, and live net stats, emitting both
//! a readable stderr log line and a structured JSONL record (`net-drops.jsonl`).
use ark_contracts::kv::json_escape;

/// Snapshot on the game thread after input dispatch. The packet counter
/// belongs to UE, unlike the SNS sequence observed on the socket thread.
/// Do not select a connection by array order on a multi-client map.
///
/// # Safety
/// Only call from the game thread on the matching live Linux ASE build.
#[cfg(target_os = "linux")]
pub unsafe fn single_client_frame() -> Option<(u64, f64, u64, i32, i32, i32, i32)> {
    use crate::ue::{gframe_counter, is_valid_uobj, read_tarray, weak_of};
    let world = crate::world::game_world();
    // SAFETY: called by GameMode::Tick on a live isolated server. Read only
    // the same world driver and client array used by netlayout::dump_server.
    unsafe {
        if !is_valid_uobj(world) { return None; }
        let driver = *((world + crate::offsets::WORLD_NET_DRIVER) as *const usize);
        if !is_valid_uobj(driver) { return None; }
        let (clients, count) = read_tarray(driver + crate::netlayout::DRIVER_CLIENTS);
        if count != 1 { return None; }
        let conn = *clients.cast::<usize>();
        if !is_valid_uobj(conn) || *((conn + CONN_DRIVER) as *const usize) != driver { return None; }
        let field = |offset: usize| *((conn + offset) as *const i32);
        Some((gframe_counter(), crate::sim::world_time_seconds(world), weak_of(conn).key(),
            field(CONN_IN_PACKET_ID), field(CONN_OUT_PACKET_ID), field(CONN_TICK_COUNT), field(CONN_QUEUED_BYTES)))
    }
}

/// `UNetConnection::Close()` on Linux `ShooterGameServer` v361.7 (size 0x140, MAP EXACT).
pub const NET_CONNECTION_CLOSE: usize = 0x272_e460;
/// `push rbp; mov rbp,rsp; push r15; push r14; push rbx; sub rsp,0x18; mov rbx,rdi` (16 bytes).
pub const NET_CONNECTION_CLOSE_PROLOGUE: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x48, 0x83, 0xec, 0x18, 0x48, 0x89, 0xfb,
];

/// Verified Linux function ranges for callers that invoke `UNetConnection::Close`.
pub const NET_CONNECTION_TICK_START: usize = 0x273_0f20;
pub const NET_CONNECTION_TICK_END: usize = 0x273_1900;
pub const NET_CONNECTION_TIMEOUT_LOGIN_START: usize = 0x273_2b10;
pub const NET_CONNECTION_TIMEOUT_LOGIN_END: usize = 0x273_30c0;
pub const WORLD_NOTIFY_CONTROL_MSG_START: usize = 0x298_7f40;
pub const WORLD_NOTIFY_CONTROL_MSG_END: usize = 0x298_b030;

/// Verified Linux `UNetConnection` field offsets (v361.7, `UNetConnection::Tick` 0x2730f20,
/// `FlushNet` 0x27301f0, `Close` 0x272e460, `TimeoutLoginMessage` 0x2732b10).
pub const CONN_PLAYER_CONTROLLER: usize = 0x0030;
pub const CONN_DRIVER: usize = 0x0060;
pub const CONN_OPEN_CHANNELS_NUM: usize = 0x0088;
pub const CONN_OWNING_ACTOR: usize = 0x00d0;
pub const CONN_FLAGS_DC: usize = 0x00dc;
pub const CONN_STATE: usize = 0x0140;
pub const CONN_PENDING_DESTROY: usize = 0x0148;
pub const CONN_REQUEST_URL: usize = 0x0190;
pub const CONN_CLIENT_LOGIN_STATE: usize = 0x01a0;
pub const CONN_LAST_RECEIVE_TIME: usize = 0x01c8;
pub const CONN_LAST_SEND_TIME: usize = 0x01d0;
pub const CONN_QUEUED_BYTES: usize = 0x01e0;
pub const CONN_TICK_COUNT: usize = 0x01e4;
pub const CONN_ACK_DEFICIT: usize = 0x01f0;
pub const CONN_AVG_LAG: usize = 0x0320;
pub const CONN_IN_BYTES: usize = 0x0354;
pub const CONN_OUT_BYTES: usize = 0x0358;
pub const CONN_IN_PACKETS_LOST: usize = 0x035c;
pub const CONN_OUT_PACKETS_LOST: usize = 0x0360;
pub const CONN_IN_PACKET_ID: usize = 0x1000;
pub const CONN_OUT_PACKET_ID: usize = 0x1004;
pub const CONN_OUT_ACK_PACKET_ID: usize = 0x1008;
pub const CONN_CLIENT_GIVEN_IP: usize = 0x34208;

/// `APlayerController::bShortConnectTimeOut` bit 0 (`UNetConnection::Tick` 0x273119f).
pub const PC_SHORT_CONNECT_TIMEOUT: usize = 0x04d0;
/// `UNetDriver::ServerConnection` (`0x2731136`) and `UNetDriver::Time` (`0x273100e`, `f64`).
pub const DRIVER_SERVER_CONNECTION: usize = 0x0078;
pub const DRIVER_TIME: usize = 0x0128;

/// `UNetConnection::Tick` (`0x27311f2`: `cmp dword ptr [r12+1F0h], 2711h`) hard timeout on unacked packets.
pub const ACK_DEFICIT_LIMIT: i32 = 10_001;
/// Hard-coded 2.0 s timeout in `UNetConnection::Tick` (`0x273118b`) when `bPendingDestroy` is set.
pub const CLOSING_TIMEOUT_SECS: f32 = 2.0;

/// `EConnectionState` values.
pub const STATE_INVALID: u32 = 0;
pub const STATE_CLOSED: u32 = 1;
pub const STATE_PENDING: u32 = 2;
pub const STATE_OPEN: u32 = 3;

/// Per-map JSONL file where every server-side connection drop is appended.
pub const NET_DROPS_JSONL: &str = "net-drops.jsonl";

/// Names `EConnectionState`.
pub fn conn_state_name(state: u32) -> &'static str {
    match state {
        STATE_INVALID => "Invalid",
        STATE_CLOSED => "Closed",
        STATE_PENDING => "Pending",
        STATE_OPEN => "Open",
        _ => "Unknown",
    }
}

/// Names `EClientLoginState::Type`.
pub fn login_state_name(state: u32) -> &'static str {
    match state {
        0 => "Invalid",
        1 => "LoggingIn",
        2 => "Welcomed",
        3 => "ReceivedJoin",
        4 => "CleanedUp",
        _ => "Unknown",
    }
}

/// Extracts only the `Name=<player>` query parameter from a `RequestURL`, stripping passwords and other options.
pub fn extract_url_player_name(url: &str) -> Option<String> {
    for part in url.split('?').skip(1) {
        if let Some((k, v)) = part.split_once('=')
            && k.eq_ignore_ascii_case("Name")
        {
            let clean = v.trim();
            if !clean.is_empty() {
                return Some(clean.chars().take(64).collect());
            }
        }
    }
    None
}

/// Captured state of a `UNetConnection` at the moment `UNetConnection::Close` is entered.
#[derive(Clone, Debug, PartialEq)]
pub struct DropSnapshot {
    pub unix_ms: u64,
    pub conn: usize,
    pub caller_addr: usize,
    pub caller_symbol: String,
    pub callers: Vec<String>,
    pub driver_class: String,
    pub driver_time_s: f64,
    pub driver_initial_timeout_s: f32,
    pub driver_connection_timeout_s: f32,
    pub state: u32,
    pub login_state: u32,
    pub welcomed: bool,
    pub first_actor_sent: bool,
    pub has_login_lock: bool,
    pub pending_destroy: bool,
    pub has_pc: bool,
    pub pc_short_timeout: bool,
    pub open_channels: i32,
    pub since_recv_s: f64,
    pub since_send_s: f64,
    pub in_packet_id: i32,
    pub out_packet_id: i32,
    pub out_ack_packet_id: i32,
    pub ack_deficit: i32,
    pub queued_bytes: i32,
    pub in_bytes: i32,
    pub out_bytes: i32,
    pub in_packets_lost: i32,
    pub out_packets_lost: i32,
    pub avg_lag_ms: f32,
    pub tick_count: i32,
    pub remote_ip: String,
    pub player_name: String,
}

/// Classification of what closed the connection.
#[derive(Clone, Debug, PartialEq)]
pub struct DropClassification {
    pub kind: &'static str,
    pub threshold_s: Option<f32>,
    pub detail: String,
}

/// Classifies a `UNetConnection::Close` event by exact caller address and UE4 timeout rules
/// (`UNetConnection::Tick` `0x2731160..0x2731204`, `TimeoutLoginMessage` `0x2732b10`).
pub fn classify_drop(s: &DropSnapshot) -> DropClassification {
    if (NET_CONNECTION_TICK_START..NET_CONNECTION_TICK_END).contains(&s.caller_addr) {
        let (kind, threshold) = if s.state == STATE_PENDING {
            ("InitialConnectTimeout", s.driver_initial_timeout_s)
        } else if s.pending_destroy {
            ("ClosingTimeout", CLOSING_TIMEOUT_SECS)
        } else if s.has_pc && s.pc_short_timeout {
            ("ConnectionTimeout", s.driver_connection_timeout_s)
        } else {
            ("InitialConnectTimeout", s.driver_initial_timeout_s)
        };
        if s.since_recv_s > f64::from(threshold) {
            return DropClassification {
                kind,
                threshold_s: Some(threshold),
                detail: format!("{kind} ({:.1}s > {:.1}s)", s.since_recv_s, threshold),
            };
        }
        if s.ack_deficit >= ACK_DEFICIT_LIMIT {
            return DropClassification {
                kind: "AckDeficitTimeout",
                threshold_s: Some(threshold),
                detail: format!("AckDeficitTimeout (deficit={} >= {})", s.ack_deficit, ACK_DEFICIT_LIMIT),
            };
        }
        return DropClassification {
            kind: "TickTimeout",
            threshold_s: Some(threshold),
            detail: format!("TickTimeout ({kind} threshold={threshold:.1}s, since_recv={:.1}s, ack_deficit={})", s.since_recv_s, s.ack_deficit),
        };
    }
    if (NET_CONNECTION_TIMEOUT_LOGIN_START..NET_CONNECTION_TIMEOUT_LOGIN_END).contains(&s.caller_addr) {
        return DropClassification {
            kind: "LoginTimeout",
            threshold_s: None,
            detail: "LoginTimeout (UNetConnection::TimeoutLoginMessage)".into(),
        };
    }
    if (WORLD_NOTIFY_CONTROL_MSG_START..WORLD_NOTIFY_CONTROL_MSG_END).contains(&s.caller_addr) {
        return DropClassification {
            kind: "ControlMessageClose",
            threshold_s: None,
            detail: format!("ControlMessageClose ({})", s.caller_symbol),
        };
    }
    DropClassification {
        kind: "CallerClose",
        threshold_s: None,
        detail: format!("CallerClose ({})", s.caller_symbol),
    }
}

/// Human-readable single-line stderr log emitted into `Saved/Logs/<map>.log` and systemd journal.
pub fn format_drop_line(s: &DropSnapshot) -> String {
    let c = classify_drop(s);
    let ip = if s.remote_ip.is_empty() { "?" } else { &s.remote_ip };
    let who = if s.player_name.is_empty() { "?" } else { &s.player_name };
    let via = if s.callers.is_empty() { s.caller_symbol.clone() } else { s.callers.join(" < ") };
    format!(
        "arkfix: NET_DROP reason={} | elapsed since_recv={:.1}s since_send={:.1}s driver_t={:.1}s timeouts={:.0}/{:.0}s | client ip={} name={} state={} login={} welcomed={} first_actor={} lock={} pc={} short_to={} pending_destroy={} chans={} | net in_pkt={} out_pkt={} out_ack={} ack_def={} q_bytes={} in_b={} out_b={} loss={}/{} lag={:.1}ms ticks={} | via {}",
        c.detail,
        s.since_recv_s,
        s.since_send_s,
        s.driver_time_s,
        s.driver_initial_timeout_s,
        s.driver_connection_timeout_s,
        ip,
        who,
        conn_state_name(s.state),
        login_state_name(s.login_state),
        s.welcomed,
        s.first_actor_sent,
        s.has_login_lock,
        s.has_pc,
        s.pc_short_timeout,
        s.pending_destroy,
        s.open_channels,
        s.in_packet_id,
        s.out_packet_id,
        s.out_ack_packet_id,
        s.ack_deficit,
        s.queued_bytes,
        s.in_bytes,
        s.out_bytes,
        s.in_packets_lost,
        s.out_packets_lost,
        s.avg_lag_ms,
        s.tick_count,
        via,
    )
}

/// Structured JSONL record written to `<state_dir>/net-drops.jsonl`.
pub fn format_drop_json(s: &DropSnapshot) -> String {
    let c = classify_drop(s);
    let threshold_json = c.threshold_s.map_or_else(|| "null".into(), |v| format!("{v:.1}"));
    let callers_json: Vec<String> = s.callers.iter().map(|x| format!("\"{}\"", json_escape(x))).collect();
    format!(
        "{{\"unix_ms\":{},\"reason\":\"{}\",\"detail\":\"{}\",\"threshold_s\":{},\"since_recv_s\":{:.2},\"since_send_s\":{:.2},\"driver_time_s\":{:.2},\"driver_class\":\"{}\",\"driver_initial_timeout_s\":{:.1},\"driver_connection_timeout_s\":{:.1},\"remote_ip\":\"{}\",\"player_name\":\"{}\",\"state\":\"{}\",\"login_state\":\"{}\",\"welcomed\":{},\"first_actor_sent\":{},\"has_login_lock\":{},\"has_pc\":{},\"pc_short_timeout\":{},\"pending_destroy\":{},\"open_channels\":{},\"in_packet_id\":{},\"out_packet_id\":{},\"out_ack_packet_id\":{},\"ack_deficit\":{},\"queued_bytes\":{},\"in_bytes\":{},\"out_bytes\":{},\"in_packets_lost\":{},\"out_packets_lost\":{},\"avg_lag_ms\":{:.2},\"tick_count\":{},\"caller\":\"{}\",\"callers\":[{}]}}\n",
        s.unix_ms,
        json_escape(c.kind),
        json_escape(&c.detail),
        threshold_json,
        s.since_recv_s,
        s.since_send_s,
        s.driver_time_s,
        json_escape(&s.driver_class),
        s.driver_initial_timeout_s,
        s.driver_connection_timeout_s,
        json_escape(&s.remote_ip),
        json_escape(&s.player_name),
        conn_state_name(s.state),
        login_state_name(s.login_state),
        s.welcomed,
        s.first_actor_sent,
        s.has_login_lock,
        s.has_pc,
        s.pc_short_timeout,
        s.pending_destroy,
        s.open_channels,
        s.in_packet_id,
        s.out_packet_id,
        s.out_ack_packet_id,
        s.ack_deficit,
        s.queued_bytes,
        s.in_bytes,
        s.out_bytes,
        s.in_packets_lost,
        s.out_packets_lost,
        s.avg_lag_ms,
        s.tick_count,
        json_escape(&s.caller_symbol),
        callers_json.join(","),
    )
}

/// Snapshots a live `UNetConnection*` at `UNetConnection::Close` entry. Returns `None` if `conn` is
/// invalid or already `USOCK_Closed` (a repeat no-op close call).
#[cfg(target_os = "linux")]
pub fn snapshot_connection(conn: usize, regs: &crate::abi::Regs) -> Option<DropSnapshot> {
    use crate::offsets::{NET_DRIVER_CONNECTION_TIMEOUT, NET_DRIVER_INITIAL_CONNECT_TIMEOUT};
    use crate::ue::{is_canonical_ptr, is_valid_uobj, read_fstring_max};
    use crate::{reflect, removal, symbols};

    if !is_canonical_ptr(conn) || !unsafe { is_valid_uobj(conn) } {
        return None;
    }
    let state = unsafe { *((conn + CONN_STATE) as *const u32) };
    if state == STATE_CLOSED {
        return None;
    }
    let driver = unsafe { *((conn + CONN_DRIVER) as *const usize) };
    let (driver_class, driver_time_s, driver_initial_timeout_s, driver_connection_timeout_s) =
        if is_canonical_ptr(driver) && unsafe { is_valid_uobj(driver) } {
            let t = unsafe { *((driver + DRIVER_TIME) as *const f64) };
            let init_to = reflect::get::<f32>(driver, crate::offsets::PROP_INITIAL_CONNECT_TIMEOUT)
                .unwrap_or_else(|| unsafe { *((driver + NET_DRIVER_INITIAL_CONNECT_TIMEOUT) as *const f32) });
            let conn_to = reflect::get::<f32>(driver, crate::offsets::PROP_CONNECTION_TIMEOUT)
                .unwrap_or_else(|| unsafe { *((driver + NET_DRIVER_CONNECTION_TIMEOUT) as *const f32) });
            (reflect::class_name(driver), t, init_to, conn_to)
        } else {
            (String::new(), 0.0, 0.0, 0.0)
        };

    let flags = unsafe { *((conn + CONN_FLAGS_DC) as *const u32) };
    let pending_destroy = (unsafe { *((conn + CONN_PENDING_DESTROY) as *const u8) } & 1) != 0;
    let pc = unsafe { *((conn + CONN_PLAYER_CONTROLLER) as *const usize) };
    let has_pc = is_canonical_ptr(pc) && unsafe { is_valid_uobj(pc) };
    let pc_short_timeout = has_pc && (unsafe { *((pc + PC_SHORT_CONNECT_TIMEOUT) as *const u8) } & 1) != 0;

    let last_recv = unsafe { *((conn + CONN_LAST_RECEIVE_TIME) as *const f64) };
    let last_send = unsafe { *((conn + CONN_LAST_SEND_TIME) as *const f64) };
    let since_recv_s = if driver_time_s.is_finite() && last_recv.is_finite() {
        (driver_time_s - last_recv).max(0.0)
    } else {
        0.0
    };
    let since_send_s = if driver_time_s.is_finite() && last_send.is_finite() {
        (driver_time_s - last_send).max(0.0)
    } else {
        0.0
    };

    let remote_ip = unsafe { read_fstring_max(conn + CONN_CLIENT_GIVEN_IP, 128) };
    let req_url = unsafe { read_fstring_max(conn + CONN_REQUEST_URL, 512) };
    let mut player_name = extract_url_player_name(&req_url).unwrap_or_default();
    if player_name.is_empty() && has_pc {
        player_name = reflect::get_fstring(pc, "PlayerName")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| reflect::obj_name(pc));
    }

    let caller_addr = regs.ret;
    let caller_symbol = symbols::name(caller_addr.saturating_sub(1));
    let callers: Vec<String> = removal::tap_callers(regs, 5)
        .into_iter()
        .map(|a| symbols::name(a.saturating_sub(1)))
        .collect();

    let avg_lag_s = unsafe { *((conn + CONN_AVG_LAG) as *const f32) };
    let avg_lag_ms = if avg_lag_s.is_finite() { avg_lag_s * 1000.0 } else { 0.0 };

    Some(DropSnapshot {
        unix_ms: ark_contracts::kv::now_unix_ms(),
        conn,
        caller_addr,
        caller_symbol,
        callers,
        driver_class,
        driver_time_s,
        driver_initial_timeout_s,
        driver_connection_timeout_s,
        state,
        login_state: unsafe { *((conn + CONN_CLIENT_LOGIN_STATE) as *const u32) },
        welcomed: (flags & (1 << 1)) != 0,
        first_actor_sent: (flags & (1 << 2)) != 0,
        has_login_lock: (flags & (1 << 3)) != 0,
        pending_destroy,
        has_pc,
        pc_short_timeout,
        open_channels: unsafe { *((conn + CONN_OPEN_CHANNELS_NUM) as *const i32) },
        since_recv_s,
        since_send_s,
        in_packet_id: unsafe { *((conn + CONN_IN_PACKET_ID) as *const i32) },
        out_packet_id: unsafe { *((conn + CONN_OUT_PACKET_ID) as *const i32) },
        out_ack_packet_id: unsafe { *((conn + CONN_OUT_ACK_PACKET_ID) as *const i32) },
        ack_deficit: unsafe { *((conn + CONN_ACK_DEFICIT) as *const i32) },
        queued_bytes: unsafe { *((conn + CONN_QUEUED_BYTES) as *const i32) },
        in_bytes: unsafe { *((conn + CONN_IN_BYTES) as *const i32) },
        out_bytes: unsafe { *((conn + CONN_OUT_BYTES) as *const i32) },
        in_packets_lost: unsafe { *((conn + CONN_IN_PACKETS_LOST) as *const i32) },
        out_packets_lost: unsafe { *((conn + CONN_OUT_PACKETS_LOST) as *const i32) },
        avg_lag_ms,
        tick_count: unsafe { *((conn + CONN_TICK_COUNT) as *const i32) },
        remote_ip,
        player_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> DropSnapshot {
        DropSnapshot {
            unix_ms: 1_797_300_000_000,
            conn: 0x7f00_1234,
            caller_addr: NET_CONNECTION_TICK_START + 0x683,
            caller_symbol: "UNetConnection::Tick+0x682".into(),
            callers: vec!["UNetConnection::Tick+0x682".into()],
            driver_class: "SteamNetDriver".into(),
            driver_time_s: 900.0,
            driver_initial_timeout_s: 300.0,
            driver_connection_timeout_s: 300.0,
            state: STATE_PENDING,
            login_state: 2,
            welcomed: true,
            first_actor_sent: false,
            has_login_lock: true,
            pending_destroy: false,
            has_pc: false,
            pc_short_timeout: false,
            open_channels: 1,
            since_recv_s: 300.4,
            since_send_s: 0.9,
            in_packet_id: 14,
            out_packet_id: 420,
            out_ack_packet_id: 12,
            ack_deficit: 0,
            queued_bytes: 0,
            in_bytes: 1280,
            out_bytes: 24576,
            in_packets_lost: 0,
            out_packets_lost: 2,
            avg_lag_ms: 34.5,
            tick_count: 18000,
            remote_ip: "1.2.3.4".into(),
            player_name: "Jon".into(),
        }
    }

    #[test]
    fn classifies_all_timeout_and_caller_branches() {
        let pending = sample();
        let c = classify_drop(&pending);
        assert_eq!(c.kind, "InitialConnectTimeout");
        assert_eq!(c.threshold_s, Some(300.0));

        let mut active = sample();
        active.state = STATE_OPEN;
        active.has_pc = true;
        active.pc_short_timeout = true;
        active.driver_connection_timeout_s = 1800.0;
        active.since_recv_s = 1801.2;
        assert_eq!(classify_drop(&active).kind, "ConnectionTimeout");

        let mut ack = sample();
        ack.since_recv_s = 5.0;
        ack.ack_deficit = ACK_DEFICIT_LIMIT;
        assert_eq!(classify_drop(&ack).kind, "AckDeficitTimeout");

        let mut closing = sample();
        closing.state = STATE_OPEN;
        closing.pending_destroy = true;
        closing.since_recv_s = 2.5;
        assert_eq!(classify_drop(&closing).kind, "ClosingTimeout");

        let mut login = sample();
        login.caller_addr = NET_CONNECTION_TIMEOUT_LOGIN_START + 0x36a;
        assert_eq!(classify_drop(&login).kind, "LoginTimeout");

        let mut ctrl = sample();
        ctrl.caller_addr = WORLD_NOTIFY_CONTROL_MSG_START + 0x4b9;
        assert_eq!(classify_drop(&ctrl).kind, "ControlMessageClose");

        let mut other = sample();
        other.caller_addr = 0x1000_0000;
        other.caller_symbol = "AShooterGameMode::PostLogin+0x40".into();
        assert_eq!(classify_drop(&other).kind, "CallerClose");
    }

    #[test]
    fn extracts_player_name_without_leaking_passwords() {
        let url = "TheIsland?ServerPassword=secret123?Name=TestPlayer?SplitscreenCount=1";
        assert_eq!(extract_url_player_name(url).as_deref(), Some("TestPlayer"));
        assert_eq!(extract_url_player_name("TheIsland?ServerPassword=secret123"), None);
    }

    #[test]
    fn formats_drop_line_and_jsonl_with_timeout_elapsed_state_and_net_stats() {
        let s = sample();
        let line = format_drop_line(&s);
        assert!(line.contains("arkfix: NET_DROP reason=InitialConnectTimeout (300.4s > 300.0s)"), "{line}");
        assert!(line.contains("since_recv=300.4s"), "{line}");
        assert!(line.contains("state=Pending login=Welcomed welcomed=true"), "{line}");
        assert!(line.contains("in_pkt=14 out_pkt=420 out_ack=12 ack_def=0"), "{line}");

        let json = format_drop_json(&s);
        assert!(json.contains("\"reason\":\"InitialConnectTimeout\""), "{json}");
        assert!(json.contains("\"since_recv_s\":300.40"), "{json}");
        assert!(json.contains("\"state\":\"Pending\""), "{json}");
        assert!(json.contains("\"login_state\":\"Welcomed\""), "{json}");
        assert!(json.contains("\"out_packet_id\":420"), "{json}");
    }
}

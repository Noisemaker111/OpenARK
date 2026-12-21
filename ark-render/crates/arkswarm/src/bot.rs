//! Per-bot real-protocol ARK:SE UDP client state machine with ACK RTT, loss, and replication telemetry.
use crate::bitstream::BitWriter;
use crate::protocol::{
    ARK_MIN_NET_VERSION, ARK_NET_VERSION, ARK_PROJECT_ID, ControlMessage, DEFAULT_MAX_PACKET,
    MAX_CH_SEQUENCE, MAX_PACKET_ID, PacketEntry, WireBunch, build_init_packet, decode_packet,
    encode_packet, unwrap_sequence,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

/// Lifecycle stages of one ARK UDP client session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotStage {
    Init,
    HelloSent,
    ChallengeReceived,
    LoginSent,
    WelcomeReceived,
    JoinSent,
    InWorld,
    Failed,
    Closed,
}

impl BotStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Init => "init",
            Self::HelloSent => "hello",
            Self::ChallengeReceived => "challenge",
            Self::LoginSent => "login",
            Self::WelcomeReceived => "welcome",
            Self::JoinSent => "join",
            Self::InWorld => "in_world",
            Self::Failed => "failed",
            Self::Closed => "closed",
        }
    }
}

/// Configuration for a single bot session.
#[derive(Clone, Debug)]
pub struct BotConfig {
    pub bot_id: u32,
    pub server_addr: SocketAddr,
    pub player_name: String,
    pub steam_id: String,
    pub map_path: String,
    pub password: Option<String>,
    pub netspeed: i32,
    pub build_id: u32,
    pub keepalive_interval: Duration,
    pub handshake_timeout: Duration,
    pub verbose: bool,
}

/// Final telemetry snapshot returned by a bot when its run finishes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BotResult {
    pub bot_id: u32,
    pub final_stage: BotStage,
    pub reached_in_world: bool,
    pub failure_reason: Option<String>,
    pub level_name: Option<String>,
    pub challenge_ms: Option<f64>,
    pub welcome_ms: Option<f64>,
    pub in_world_ms: Option<f64>,
    pub packets_in: u64,
    pub packets_out: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub packets_lost_in: u64,
    pub packets_lost_out: u64,
    pub replication_bunches: u64,
    pub control_bunches: u64,
    pub max_open_actor_channels: u32,
    pub active_actor_channels: u32,
    pub rtt_samples_ms: Vec<f64>,
    pub active_duration_s: f64,
    #[serde(default)]
    pub gaps_in: GapLog,
}

/// How long the server went quiet for this client once it was in the world: every inbound gap of
/// at least [`GapLog::LOG_MS`], with the wall-clock time it ended, so a check can line the gaps
/// up against what the server did (e.g. `ark reload-check` around a hot swap).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GapLog {
    pub in_world_at_unix_ms: Option<u64>,
    pub ended_at_unix_ms: u64,
    pub max_gap_ms: f64,
    /// `(unix ms the gap ended, gap ms)`, oldest first, at most [`GapLog::CAP`].
    pub gaps: Vec<(u64, f64)>,
}

impl GapLog {
    pub const LOG_MS: f64 = 50.0;
    const CAP: usize = 4096;

    /// A gap of `gap_ms` that ended at `end_unix_ms`.
    pub fn record(&mut self, end_unix_ms: u64, gap_ms: f64) {
        self.max_gap_ms = self.max_gap_ms.max(gap_ms);
        if gap_ms >= Self::LOG_MS && self.gaps.len() < Self::CAP {
            self.gaps.push((end_unix_ms, gap_ms));
        }
    }
}

pub fn unix_ms_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Live atomic-free snapshot published periodically to the runner for 1 Hz time-series sampling.
#[derive(Clone, Debug, Default)]
pub struct BotLiveMetrics {
    pub stage: Option<BotStage>,
    pub packets_in: u64,
    pub packets_out: u64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub packets_lost_in: u64,
    pub replication_bunches: u64,
    pub open_actor_channels: u32,
}

struct PendingReliable {
    bunch: WireBunch,
    sent_packet_id: i32,
    last_sent: Instant,
    retries: u32,
}

/// Reassembles multi-part UE4 control bunches (`bPartial = true`).
struct PartialReassembler {
    writer: BitWriter,
    active: bool,
    expected_seq: i32,
}

impl PartialReassembler {
    fn new() -> Self {
        Self {
            writer: BitWriter::new(),
            active: false,
            expected_seq: 0,
        }
    }

    fn feed(&mut self, b: &WireBunch, seq: i32) -> Option<(Vec<u8>, usize)> {
        if !b.b_partial {
            return Some((b.data.clone(), b.num_bits));
        }
        if b.b_partial_initial {
            self.writer = BitWriter::with_capacity_bits(b.num_bits * 2);
            self.writer.write_bits(&b.data, b.num_bits);
            self.active = true;
            self.expected_seq = seq + 1;
            if b.b_partial_final {
                self.active = false;
                let bits = self.writer.num_bits();
                let bytes = std::mem::take(&mut self.writer).into_bytes();
                return Some((bytes, bits));
            }
            return None;
        }
        if self.active && seq == self.expected_seq {
            self.writer.write_bits(&b.data, b.num_bits);
            self.expected_seq += 1;
            if b.b_partial_final {
                self.active = false;
                let bits = self.writer.num_bits();
                let bytes = std::mem::take(&mut self.writer).into_bytes();
                return Some((bytes, bits));
            }
        } else {
            self.active = false;
        }
        None
    }
}

/// Runs a single real-protocol ARK UDP bot until `stop_flag` is raised or fatal failure occurs.
pub async fn run_bot(
    cfg: BotConfig,
    stop_flag: Arc<AtomicBool>,
    live_slot: Arc<tokio::sync::RwLock<BotLiveMetrics>>,
) -> BotResult {
    let t_start = Instant::now();
    let mut failure_reason: Option<String> = None;
    let mut level_name: Option<String> = None;
    let mut challenge_ms: Option<f64> = None;
    let mut welcome_ms: Option<f64> = None;
    let mut in_world_ms: Option<f64> = None;
    let mut reached_in_world = false;

    let mut packets_in: u64 = 0;
    let mut packets_out: u64 = 0;
    let mut bytes_in: u64 = 0;
    let mut bytes_out: u64 = 0;
    let mut packets_lost_in: u64 = 0;
    let mut packets_lost_out: u64 = 0;
    let mut replication_bunches: u64 = 0;
    let mut control_bunches: u64 = 0;
    let mut open_actor_channels: HashSet<u32> = HashSet::new();
    let mut max_open_actor_channels: u32 = 0;
    let mut rtt_samples_ms: Vec<f64> = Vec::with_capacity(256);
    let mut gaps_in = GapLog::default();

    let bind_addr: SocketAddr = if cfg.server_addr.is_ipv6() {
        "[::]:0".parse().expect("valid v6 bind addr")
    } else {
        "0.0.0.0:0".parse().expect("valid v4 bind addr")
    };
    let sock = match UdpSocket::bind(bind_addr).await {
        Ok(s) => s,
        Err(e) => {
            return BotResult {
                bot_id: cfg.bot_id,
                final_stage: BotStage::Failed,
                reached_in_world: false,
                failure_reason: Some(format!("udp bind failed: {e}")),
                level_name: None,
                challenge_ms: None,
                welcome_ms: None,
                in_world_ms: None,
                packets_in: 0,
                packets_out: 0,
                bytes_in: 0,
                bytes_out: 0,
                packets_lost_in: 0,
                packets_lost_out: 0,
                replication_bunches: 0,
                control_bunches: 0,
                max_open_actor_channels: 0,
                active_actor_channels: 0,
                rtt_samples_ms,
                active_duration_s: t_start.elapsed().as_secs_f64(),
                gaps_in: GapLog::default(),
            };
        }
    };
    if let Err(e) = sock.connect(cfg.server_addr).await {
        return BotResult {
            bot_id: cfg.bot_id,
            final_stage: BotStage::Failed,
            reached_in_world: false,
            failure_reason: Some(format!("udp connect failed: {e}")),
            level_name: None,
            challenge_ms: None,
            welcome_ms: None,
            in_world_ms: None,
            packets_in: 0,
            packets_out: 0,
            bytes_in: 0,
            bytes_out: 0,
            packets_lost_in: 0,
            packets_lost_out: 0,
            replication_bunches: 0,
            control_bunches: 0,
            max_open_actor_channels: 0,
            active_actor_channels: 0,
            rtt_samples_ms,
            active_duration_s: t_start.elapsed().as_secs_f64(),
            gaps_in: GapLog::default(),
        };
    }

    // Connection sequence state matching `UNetConnection::UNetConnection`.
    let mut out_packet_id: i32 = 0;
    let mut in_packet_id: i32 = -1;
    let mut out_ack_packet_id: i32 = -1;
    let mut out_reliable_ctrl: u32 = 0;
    let mut in_reliable_ctrl: i32 = 0;
    let mut out_lag_packet_id = [-1i32; 256];
    let mut out_lag_time: [Option<Instant>; 256] = [None; 256];
    let mut pending_acks: VecDeque<u32> = VecDeque::with_capacity(64);
    let mut reliable_queue: BTreeMap<u32, PendingReliable> = BTreeMap::new();
    let mut ctrl_reassembler = PartialReassembler::new();
    let mut ctrl_reorder_buf: BTreeMap<i32, WireBunch> = BTreeMap::new();
    let mut last_send = Instant::now();
    let mut last_recv = Instant::now();
    let mut last_live_publish = Instant::now();
    let mut init_retries: u32 = 0;

    // 1. Send ARK's 156-byte initial anti-spoof packet so `UIpNetDriver::TickDispatch` creates
    //    our `UNetConnection`.
    let init_pkt = build_init_packet(cfg.build_id);
    if let Err(e) = send_raw_pkt(&sock, &init_pkt, &mut packets_out, &mut bytes_out, &mut last_send).await {
        return BotResult {
            bot_id: cfg.bot_id,
            final_stage: BotStage::Failed,
            reached_in_world: false,
            failure_reason: Some(format!("init send failed: {e}")),
            level_name: None,
            challenge_ms: None,
            welcome_ms: None,
            in_world_ms: None,
            packets_in,
            packets_out,
            bytes_in,
            bytes_out,
            packets_lost_in,
            packets_lost_out,
            replication_bunches,
            control_bunches,
            max_open_actor_channels: 0,
            active_actor_channels: 0,
            rtt_samples_ms,
            active_duration_s: t_start.elapsed().as_secs_f64(),
            gaps_in: GapLog::default(),
        };
    }

    // Small pause (2 ms) so server creates the connection before Packet 0 (`NMT_Hello`) arrives
    // cleanly in order even on loaded loopback.
    tokio::time::sleep(Duration::from_millis(2)).await;

    // 2. Send `NMT_Hello` (ChIndex 0, ChType Control, bOpen = true, bReliable = true, ChSeq = 1).
    let hello_payload = ControlMessage::Hello {
        is_little_endian: 1,
        client_given_ip: String::new(),
        min_net_version: ARK_MIN_NET_VERSION,
        net_version: ARK_NET_VERSION,
        project_id: ARK_PROJECT_ID,
        build_id: cfg.build_id,
    }
    .encode();
    out_reliable_ctrl += 1;
    let hello_bunch = WireBunch::control(out_reliable_ctrl, true, hello_payload);
    let mut stage = match send_ue4_pkt(
        &sock,
        &[PacketEntry::Bunch(hello_bunch.clone())],
        &mut out_packet_id,
        &mut out_lag_packet_id,
        &mut out_lag_time,
        &mut packets_out,
        &mut bytes_out,
        &mut last_send,
    )
    .await
    {
        Ok(pid) => {
            reliable_queue.insert(
                hello_bunch.ch_sequence,
                PendingReliable {
                    bunch: hello_bunch,
                    sent_packet_id: pid,
                    last_sent: Instant::now(),
                    retries: 0,
                },
            );
            BotStage::HelloSent
        }
        Err(e) => {
            failure_reason = Some(e);
            BotStage::Failed
        }
    };

    let mut recv_buf = [0u8; 2048];
    let mut tick = tokio::time::interval(Duration::from_millis(25));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    while stage != BotStage::Failed && stage != BotStage::Closed && !stop_flag.load(Ordering::Relaxed) {
        tokio::select! {
            res = sock.recv(&mut recv_buf) => {
                match res {
                    Ok(n) if n > 0 => {
                        let now = Instant::now();
                        packets_in += 1;
                        bytes_in += n as u64;
                        if reached_in_world {
                            if gaps_in.in_world_at_unix_ms.is_none() {
                                gaps_in.in_world_at_unix_ms = Some(unix_ms_now());
                            } else {
                                gaps_in.record(unix_ms_now(), now.duration_since(last_recv).as_secs_f64() * 1000.0);
                            }
                        }
                        last_recv = now;

                        match decode_packet(&recv_buf[..n], false, DEFAULT_MAX_PACKET) {
                            Ok(pkt) => {
                                let seq = unwrap_sequence(pkt.raw_packet_id, in_packet_id, MAX_PACKET_ID);
                                if seq > in_packet_id {
                                    if in_packet_id >= 0 {
                                        let gap = (seq - in_packet_id - 1) as u64;
                                        packets_lost_in += gap;
                                    }
                                    in_packet_id = seq;
                                    pending_acks.push_back(pkt.raw_packet_id);

                                    for entry in pkt.entries {
                                        match entry {
                                            PacketEntry::Ack { packet_id: raw_ack, .. } => {
                                                let ack_id = unwrap_sequence(raw_ack, out_ack_packet_id, MAX_PACKET_ID);
                                                if ack_id > out_ack_packet_id {
                                                    if out_ack_packet_id >= 0 {
                                                        packets_lost_out += (ack_id - out_ack_packet_id - 1) as u64;
                                                    }
                                                    out_ack_packet_id = ack_id;
                                                }
                                                let slot = (ack_id & 0xFF) as usize;
                                                if out_lag_packet_id[slot] == ack_id {
                                                    if let Some(t0) = out_lag_time[slot].take() {
                                                        let rtt = now.duration_since(t0).as_secs_f64() * 1000.0;
                                                        if rtt_samples_ms.len() < 4096 {
                                                            rtt_samples_ms.push(rtt);
                                                        }
                                                    }
                                                }
                                                reliable_queue.retain(|_, pending| pending.sent_packet_id != ack_id);
                                            }
                                            PacketEntry::Bunch(b) => {
                                                if b.ch_index == 0 {
                                                    control_bunches += 1;
                                                    if b.b_close {
                                                        stage = BotStage::Closed;
                                                        break;
                                                    }
                                                    if b.b_reliable {
                                                        let bseq = unwrap_sequence(b.ch_sequence, in_reliable_ctrl, MAX_CH_SEQUENCE);
                                                        if bseq <= in_reliable_ctrl {
                                                            continue;
                                                        }
                                                        ctrl_reorder_buf.insert(bseq, b);
                                                        while let Some(next_b) = ctrl_reorder_buf.remove(&(in_reliable_ctrl + 1)) {
                                                            in_reliable_ctrl += 1;
                                                            if let Some((payload, num_bits)) = ctrl_reassembler.feed(&next_b, in_reliable_ctrl) {
                                                                for msg_res in ControlMessage::decode_all(&payload, num_bits) {
                                                                    match msg_res {
                                                                        Ok(ControlMessage::Challenge { .. }) => {
                                                                            if cfg.verbose {
                                                                                eprintln!("[bot {}] <- NMT_Challenge", cfg.bot_id);
                                                                            }
                                                                            if stage == BotStage::HelloSent {
                                                                                challenge_ms = Some(t_start.elapsed().as_secs_f64() * 1000.0);
                                                                                let mut url = format!("{}?Name={}", cfg.map_path, cfg.player_name);
                                                                                if let Some(ref pw) = cfg.password {
                                                                                    if !pw.is_empty() {
                                                                                        url.push_str(&format!("?Password={pw}"));
                                                                                    }
                                                                                }
                                                                                // Server prepends "<SteamID>|" before ApproveLogin splits on "||" / "|||" into
                                                                                // TokenStr ("<SteamID>|<hex>") and PasswordStr ("<pw>"). Providing a 16-byte hex
                                                                                // token + "|||<pw>" satisfies both dedicated ("|||") and listen ("||") splits.
                                                                                let hex_ticket = "0102030405060708090A0B0C0D0E0F10";
                                                                                let client_response = match cfg.password.as_deref().filter(|p| !p.is_empty()) {
                                                                                    Some(pw) => format!("{hex_ticket}|||{pw}"),
                                                                                    None => hex_ticket.to_string(),
                                                                                };
                                                                                let login_payload = ControlMessage::Login {
                                                                                    client_response,
                                                                                    request_url: url,
                                                                                    unique_id: cfg.steam_id.clone(),
                                                                                    flags: 0,
                                                                                }
                                                                                .encode();
                                                                                out_reliable_ctrl += 1;
                                                                                let login_bunch = WireBunch::control(out_reliable_ctrl, false, login_payload);

                                                                                let speed_payload = ControlMessage::Netspeed {
                                                                                    netspeed: cfg.netspeed,
                                                                                }
                                                                                .encode();
                                                                                out_reliable_ctrl += 1;
                                                                                let speed_bunch = WireBunch::control(out_reliable_ctrl, false, speed_payload);

                                                                                let mut entries = drain_acks(&mut pending_acks, 16);
                                                                                entries.push(PacketEntry::Bunch(login_bunch.clone()));
                                                                                entries.push(PacketEntry::Bunch(speed_bunch.clone()));
                                                                                match send_ue4_pkt(
                                                                                    &sock,
                                                                                    &entries,
                                                                                    &mut out_packet_id,
                                                                                    &mut out_lag_packet_id,
                                                                                    &mut out_lag_time,
                                                                                    &mut packets_out,
                                                                                    &mut bytes_out,
                                                                                    &mut last_send,
                                                                                )
                                                                                .await
                                                                                {
                                                                                    Ok(pid) => {
                                                                                        reliable_queue.insert(login_bunch.ch_sequence, PendingReliable {
                                                                                            bunch: login_bunch,
                                                                                            sent_packet_id: pid,
                                                                                            last_sent: Instant::now(),
                                                                                            retries: 0,
                                                                                        });
                                                                                        reliable_queue.insert(speed_bunch.ch_sequence, PendingReliable {
                                                                                            bunch: speed_bunch,
                                                                                            sent_packet_id: pid,
                                                                                            last_sent: Instant::now(),
                                                                                            retries: 0,
                                                                                        });
                                                                                        stage = BotStage::LoginSent;
                                                                                    }
                                                                                    Err(e) => {
                                                                                        failure_reason = Some(e);
                                                                                        stage = BotStage::Failed;
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                        Ok(ControlMessage::Welcome { level_name: lvl, .. }) => {
                                                                            if cfg.verbose {
                                                                                eprintln!("[bot {}] <- NMT_Welcome level={lvl}", cfg.bot_id);
                                                                            }
                                                                            if stage == BotStage::LoginSent || stage == BotStage::ChallengeReceived {
                                                                                welcome_ms = Some(t_start.elapsed().as_secs_f64() * 1000.0);
                                                                                level_name = Some(lvl);

                                                                                let join_payload = ControlMessage::Join { user_token: 0 }.encode();
                                                                                out_reliable_ctrl += 1;
                                                                                let join_bunch = WireBunch::control(out_reliable_ctrl, false, join_payload);
                                                                                let mut entries = drain_acks(&mut pending_acks, 16);
                                                                                entries.push(PacketEntry::Bunch(join_bunch.clone()));
                                                                                match send_ue4_pkt(
                                                                                    &sock,
                                                                                    &entries,
                                                                                    &mut out_packet_id,
                                                                                    &mut out_lag_packet_id,
                                                                                    &mut out_lag_time,
                                                                                    &mut packets_out,
                                                                                    &mut bytes_out,
                                                                                    &mut last_send,
                                                                                )
                                                                                .await
                                                                                {
                                                                                    Ok(pid) => {
                                                                                        reliable_queue.insert(join_bunch.ch_sequence, PendingReliable {
                                                                                            bunch: join_bunch,
                                                                                            sent_packet_id: pid,
                                                                                            last_sent: Instant::now(),
                                                                                            retries: 0,
                                                                                        });
                                                                                        stage = BotStage::JoinSent;
                                                                                    }
                                                                                    Err(e) => {
                                                                                        failure_reason = Some(e);
                                                                                        stage = BotStage::Failed;
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                        Ok(ControlMessage::Failure { reason }) => {
                                                                            failure_reason = Some(format!("NMT_Failure: {reason}"));
                                                                            stage = BotStage::Failed;
                                                                            break;
                                                                        }
                                                                        Ok(ControlMessage::Upgrade { min_net_version, net_version }) => {
                                                                            failure_reason = Some(format!(
                                                                                "NMT_Upgrade: server requires min_net_version={min_net_version}, net_version={net_version}"
                                                                            ));
                                                                            stage = BotStage::Failed;
                                                                            break;
                                                                        }
                                                                        Ok(ControlMessage::BuildIdMismatch { server_build_id }) => {
                                                                            failure_reason = Some(format!(
                                                                                "NMT_BuildIdMismatch: server build_id={server_build_id}, sent={}",
                                                                                cfg.build_id
                                                                            ));
                                                                            stage = BotStage::Failed;
                                                                            break;
                                                                        }
                                                                        Ok(other) => {
                                                                            if cfg.verbose {
                                                                                eprintln!("[bot {}] <- ctrl {other:?}", cfg.bot_id);
                                                                            }
                                                                        }
                                                                        Err(e) => {
                                                                            if cfg.verbose {
                                                                                eprintln!("[bot {}] control decode warning: {e}", cfg.bot_id);
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                } else {
                                                    // Actor / File / Voice replication channel (`ChIndex >= 1`).
                                                    replication_bunches += 1;
                                                    if cfg.verbose && replication_bunches <= 20 {
                                                        eprintln!(
                                                            "[bot {}] <- bunch ch={} type={} open={} close={} rel={} partial={}({}/{}) seq={} bits={}",
                                                            cfg.bot_id,
                                                            b.ch_index,
                                                            b.ch_type,
                                                            b.b_open,
                                                            b.b_close,
                                                            b.b_reliable,
                                                            b.b_partial,
                                                            b.b_partial_initial,
                                                            b.b_partial_final,
                                                            b.ch_sequence,
                                                            b.num_bits
                                                        );
                                                    }
                                                    if b.b_open {
                                                        open_actor_channels.insert(b.ch_index);
                                                        let n = open_actor_channels.len() as u32;
                                                        if n > max_open_actor_channels {
                                                            max_open_actor_channels = n;
                                                        }
                                                    }
                                                    if b.b_close {
                                                        open_actor_channels.remove(&b.ch_index);
                                                    }
                                                    if stage == BotStage::JoinSent {
                                                        stage = BotStage::InWorld;
                                                        reached_in_world = true;
                                                        in_world_ms = Some(t_start.elapsed().as_secs_f64() * 1000.0);
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Flush ACKs immediately when we have accumulated enough or during handshake.
                                    if pending_acks.len() >= 8 || (!pending_acks.is_empty() && stage != BotStage::InWorld) {
                                        let acks = drain_acks(&mut pending_acks, 32);
                                        let _ = send_ue4_pkt(
                                            &sock,
                                            &acks,
                                            &mut out_packet_id,
                                            &mut out_lag_packet_id,
                                            &mut out_lag_time,
                                            &mut packets_out,
                                            &mut bytes_out,
                                            &mut last_send,
                                        )
                                        .await;
                                    }
                                }
                            }
                            Err(e) => {
                                if cfg.verbose {
                                    eprintln!("[bot {}] packet decode warning ({n}B): {e}", cfg.bot_id);
                                }
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        failure_reason = Some(format!("udp recv error: {e}"));
                        stage = BotStage::Failed;
                    }
                }
            }
            _ = tick.tick() => {
                let now = Instant::now();

                // Handshake timeout check.
                if !reached_in_world && now.duration_since(t_start) > cfg.handshake_timeout {
                    failure_reason = Some(format!(
                        "handshake timeout after {:.1}s at stage {}",
                        cfg.handshake_timeout.as_secs_f64(),
                        stage.as_str()
                    ));
                    stage = BotStage::Failed;
                    break;
                }

                // Retransmit unacked reliable control bunches (every 1.0 s).
                if stage == BotStage::HelloSent && packets_in == 0 && now.duration_since(last_send) >= Duration::from_secs(1) && init_retries < 3 {
                    // Re-send initial anti-spoof packet in case first datagram was dropped.
                    let _ = send_raw_pkt(&sock, &init_pkt, &mut packets_out, &mut bytes_out, &mut last_send).await;
                    init_retries += 1;
                }

                let mut resend_keys = Vec::new();
                for (&seq_key, pending) in &reliable_queue {
                    if now.duration_since(pending.last_sent) >= Duration::from_millis(1200) && pending.retries < 5 {
                        resend_keys.push(seq_key);
                    }
                }
                for key in resend_keys {
                    if let Some(pending) = reliable_queue.get_mut(&key) {
                        let mut entries = drain_acks(&mut pending_acks, 16);
                        entries.push(PacketEntry::Bunch(pending.bunch.clone()));
                        if let Ok(pid) = send_ue4_pkt(
                            &sock,
                            &entries,
                            &mut out_packet_id,
                            &mut out_lag_packet_id,
                            &mut out_lag_time,
                            &mut packets_out,
                            &mut bytes_out,
                            &mut last_send,
                        )
                        .await
                        {
                            pending.sent_packet_id = pid;
                            pending.last_sent = now;
                            pending.retries += 1;
                        }
                    }
                }

                // Promote JoinSent -> InWorld if Join bunch was ACKed by server even if world has 0 nearby actors.
                if stage == BotStage::JoinSent && reliable_queue.is_empty() && now.duration_since(t_start).as_millis() > 100 {
                    stage = BotStage::InWorld;
                    reached_in_world = true;
                    in_world_ms = Some(t_start.elapsed().as_secs_f64() * 1000.0);
                }

                // Flush pending ACKs or periodic UE4 keepalive packet so server never drops us and
                // we continuously measure live ACK RTT.
                if !pending_acks.is_empty() {
                    let acks = drain_acks(&mut pending_acks, 32);
                    let _ = send_ue4_pkt(
                        &sock,
                        &acks,
                        &mut out_packet_id,
                        &mut out_lag_packet_id,
                        &mut out_lag_time,
                        &mut packets_out,
                        &mut bytes_out,
                        &mut last_send,
                    )
                    .await;
                } else if now.duration_since(last_send) >= cfg.keepalive_interval {
                    // Empty packet with just PacketId + terminator bit (identical to `UNetConnection::FlushNet` keepalive).
                    let _ = send_ue4_pkt(
                        &sock,
                        &[],
                        &mut out_packet_id,
                        &mut out_lag_packet_id,
                        &mut out_lag_time,
                        &mut packets_out,
                        &mut bytes_out,
                        &mut last_send,
                    )
                    .await;
                }

                // Detect silent server disconnect after 15 s of total silence once in-world.
                if reached_in_world && now.duration_since(last_recv) > Duration::from_secs(15) {
                    failure_reason = Some("server silent timeout (>15s no packets)".into());
                    stage = BotStage::Closed;
                    break;
                }

                if now.duration_since(last_live_publish) >= Duration::from_millis(250) {
                    last_live_publish = now;
                    if let Ok(mut slot) = live_slot.try_write() {
                        slot.stage = Some(stage);
                        slot.packets_in = packets_in;
                        slot.packets_out = packets_out;
                        slot.bytes_in = bytes_in;
                        slot.bytes_out = bytes_out;
                        slot.packets_lost_in = packets_lost_in;
                        slot.replication_bunches = replication_bunches;
                        slot.open_actor_channels = open_actor_channels.len() as u32;
                    }
                }
            }
        }
    }

    // Send a graceful control channel close bunch so the server releases the UNetConnection promptly.
    if stage != BotStage::Failed && stage != BotStage::Closed && stage != BotStage::Init {
        out_reliable_ctrl += 1;
        let close_bunch = WireBunch::control_close(out_reliable_ctrl);
        let mut entries = drain_acks(&mut pending_acks, 8);
        entries.push(PacketEntry::Bunch(close_bunch));
        let _ = send_ue4_pkt(
            &sock,
            &entries,
            &mut out_packet_id,
            &mut out_lag_packet_id,
            &mut out_lag_time,
            &mut packets_out,
            &mut bytes_out,
            &mut last_send,
        )
        .await;
    }

    if let Ok(mut slot) = live_slot.try_write() {
        slot.stage = Some(stage);
        slot.packets_in = packets_in;
        slot.packets_out = packets_out;
        slot.bytes_in = bytes_in;
        slot.bytes_out = bytes_out;
        slot.packets_lost_in = packets_lost_in;
        slot.replication_bunches = replication_bunches;
        slot.open_actor_channels = open_actor_channels.len() as u32;
    }

    // Silence that was still going when the run stopped counts too.
    if gaps_in.in_world_at_unix_ms.is_some() {
        gaps_in.record(unix_ms_now(), last_recv.elapsed().as_secs_f64() * 1000.0);
    }
    gaps_in.ended_at_unix_ms = unix_ms_now();
    BotResult {
        bot_id: cfg.bot_id,
        final_stage: stage,
        reached_in_world,
        failure_reason,
        level_name,
        challenge_ms,
        welcome_ms,
        in_world_ms,
        packets_in,
        packets_out,
        bytes_in,
        bytes_out,
        packets_lost_in,
        packets_lost_out,
        replication_bunches,
        control_bunches,
        max_open_actor_channels,
        active_actor_channels: open_actor_channels.len() as u32,
        rtt_samples_ms,
        active_duration_s: t_start.elapsed().as_secs_f64(),
        gaps_in,
    }
}

async fn send_raw_pkt(
    sock: &UdpSocket,
    pkt: &[u8],
    packets_out: &mut u64,
    bytes_out: &mut u64,
    last_send: &mut Instant,
) -> std::io::Result<usize> {
    let n = sock.send(pkt).await?;
    *packets_out += 1;
    *bytes_out += n as u64;
    *last_send = Instant::now();
    Ok(n)
}

#[allow(clippy::too_many_arguments)]
async fn send_ue4_pkt(
    sock: &UdpSocket,
    entries: &[PacketEntry],
    out_packet_id: &mut i32,
    out_lag_packet_id: &mut [i32; 256],
    out_lag_time: &mut [Option<Instant>; 256],
    packets_out: &mut u64,
    bytes_out: &mut u64,
    last_send: &mut Instant,
) -> Result<i32, String> {
    let pid = *out_packet_id;
    let encoded = encode_packet(pid as u32, entries, true, DEFAULT_MAX_PACKET);
    let slot = (pid & 0xFF) as usize;
    out_lag_packet_id[slot] = pid;
    out_lag_time[slot] = Some(Instant::now());
    *out_packet_id += 1;
    let n = sock
        .send(&encoded)
        .await
        .map_err(|e| format!("udp send error: {e}"))?;
    *packets_out += 1;
    *bytes_out += n as u64;
    *last_send = Instant::now();
    Ok(pid)
}

fn drain_acks(queue: &mut VecDeque<u32>, max_count: usize) -> Vec<PacketEntry> {
    let mut out = Vec::with_capacity(queue.len().min(max_count));
    while out.len() < max_count {
        let Some(ack_id) = queue.pop_front() else {
            break;
        };
        out.push(PacketEntry::Ack {
            packet_id: ack_id,
            has_hash: false,
            hash: None,
        });
    }
    out
}

#[cfg(test)]
mod gap_tests {
    use super::GapLog;

    #[test]
    fn gap_log_keeps_the_max_and_lists_only_long_gaps() {
        let mut g = GapLog::default();
        g.record(1_000, 33.0);
        g.record(1_100, 120.5);
        g.record(1_150, 49.9);
        g.record(1_200, 50.0);
        assert_eq!(g.max_gap_ms, 120.5);
        assert_eq!(g.gaps, vec![(1_100, 120.5), (1_200, 50.0)]);
    }
}

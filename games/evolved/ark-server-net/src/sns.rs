//! Valve GameNetworkingSockets (`STEAMOPENSOURCE`, protocol v5) UDP transport layer for ASE.
//!
//! Unmodified `ShooterGame.exe` v361.7 clients connect via `USteamNetDriver` ->
//! `FSocketSteamOpenSource` (`GameNetworkingSockets.dll`), which wraps every UE 4.5 UDP datagram
//! inside plaintext GameNetworkingSockets v5 SNP (Steam Networking Protocol) unreliable messages:
//! 1. `0x20` (`CMsgSteamSockets_UDP_ChallengeRequest`, 2-byte LE length prefix + protobuf, padded to 512 B)
//!    -> server replies `0x21` (`CMsgSteamSockets_UDP_ChallengeReply`, `protocol_version = 5`).
//! 2. `0x22` (`CMsgSteamSockets_UDP_ConnectRequest`, protobuf)
//!    -> server replies `0x23` (`CMsgSteamSockets_UDP_ConnectOK`, `protocol_version = 5`).
//! 3. `0x80` / `0x81` (`UDPDataMsgHdr`: `flags: u8`, `to_conn_id: u32 LE`, `seq_num: u16 LE`,
//!    optional varint-prefixed `CMsgSteamSockets_UDP_Stats` if `flags & 0x01`, followed by SNP
//!    frames: unreliable segments `0x00..0x3F`, reliable segments `0x40..0x5F`, stop-waiting
//!    `0x80..0x83`, and ACKs `0x90..0x9F`).
//!
//! Raw-UDP peers (such as `--smoke-client` or `-nosteam` clients) never send `0x20`/`0x22` and
//! pass straight through untouched.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;

/// Protocol version spoken by ARK: Survival Evolved's bundled `GameNetworkingSockets.dll`.
pub const SNS_PROTOCOL_VERSION: u32 = 5;
/// ARK: Survival Evolved Steam AppID.
pub const SNS_ARK_APP_ID: u32 = 346_110;

/// Valve GameNetworkingSockets UDP control message lead bytes (`ESteamNetworkingUDPMsgID`).
pub mod msg_id {
    pub const CHALLENGE_REQUEST: u8 = 0x20;
    pub const CHALLENGE_REPLY: u8 = 0x21;
    pub const CONNECT_REQUEST: u8 = 0x22;
    pub const CONNECT_OK: u8 = 0x23;
    pub const CONNECTION_CLOSED: u8 = 0x24;
    pub const NO_CONNECTION: u8 = 0x25;
}

/// Parses a `0x21` (`CMsgSteamSockets_UDP_ChallengeReply`): `(conn_id, challenge)`.
pub fn parse_challenge_reply(raw: &[u8]) -> Option<(u32, u64)> {
    if raw.first() != Some(&msg_id::CHALLENGE_REPLY) || raw.len() < 2 {
        return None;
    }
    let fields = pb_parse(&raw[1..]).ok()?;
    if pb_get_varint(&fields, 4) != Some(u64::from(SNS_PROTOCOL_VERSION)) {
        return None;
    }
    Some((pb_get_fixed32(&fields, 1)?, pb_get_fixed64(&fields, 2)?))
}

/// Parses a `0x23` (`CMsgSteamSockets_UDP_ConnectOK`): `(client_conn_id, server_conn_id)`.
pub fn parse_connect_ok(raw: &[u8]) -> Option<(u32, u32)> {
    if raw.first() != Some(&msg_id::CONNECT_OK) || raw.len() < 2 {
        return None;
    }
    let fields = pb_parse(&raw[1..]).ok()?;
    if pb_get_varint(&fields, 9) != Some(u64::from(SNS_PROTOCOL_VERSION)) {
        return None;
    }
    Some((pb_get_fixed32(&fields, 1)?, pb_get_fixed32(&fields, 5)?))
}

/// Flag bit in `UDPDataMsgHdr::m_unMsgFlags` indicating an inline `CMsgSteamSockets_UDP_Stats` blob.
const DATA_FLAG_PROTOBUF_BLOB: u8 = 0x01;
/// Data packet lead byte marker (`m_unMsgFlags & 0x80 != 0`).
const DATA_FLAG_MARKER: u8 = 0x80;
/// `CMsgSteamSockets_UDP_Stats::Flags::ACK_REQUEST_IMMEDIATE`.
const STATS_FLAG_ACK_IMMEDIATE: u32 = 4;

/// Result of feeding one incoming UDP datagram into [`SnsTransport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnsInbound {
    /// Not a GameNetworkingSockets packet (raw UE4 UDP or A2S); caller should process raw bytes.
    PassThroughRaw,
    /// Handled an SNS control packet (`ChallengeRequest`, `ConnectRequest`, `ConnectionClosed`, etc.).
    Control {
        kind: &'static str,
        reply: Option<Vec<u8>>,
        detail: String,
        closed: bool,
    },
    /// Decoded an SNS `0x80`/`0x81` data frame containing zero or more unwrapped UE4 UDP datagrams.
    Data {
        wire_seq: u64,
        payloads: Vec<Vec<u8>>,
        immediate_ack: Option<Vec<u8>>,
        warning: Option<String>,
    },
}

#[derive(Clone, Debug, Default)]
struct PendingUnreliable {
    chunks: BTreeMap<u32, Vec<u8>>,
    total_len: Option<usize>,
    created_at: f64,
}

impl PendingUnreliable {
    fn insert(&mut self, offset: u32, data: &[u8], is_last: bool) {
        if is_last {
            self.total_len = Some(offset as usize + data.len());
        }
        self.chunks.insert(offset, data.to_vec());
    }

    fn try_assemble(&self) -> Option<Vec<u8>> {
        let total = self.total_len?;
        let mut out = Vec::with_capacity(total);
        let mut cursor = 0usize;
        for (&off, chunk) in &self.chunks {
            if off as usize != cursor {
                return None;
            }
            out.extend_from_slice(chunk);
            cursor += chunk.len();
        }
        if cursor == total { Some(out) } else { None }
    }
}

/// Active GameNetworkingSockets v5 UDP session for one connected peer.
#[derive(Clone, Debug)]
pub struct SnsSession {
    pub peer: SocketAddr,
    pub client_conn_id: u32,
    pub server_conn_id: u32,
    pub client_steam_id: u64,
    pub next_send_seq: u64,
    pub next_msg_num: u32,
    pub highest_recv_seq: u64,
    pub highest_seen_msg_num: i64,
    pub last_recv_time: f64,
    pub last_send_time: f64,
    pub needs_ack: bool,
    pending_unreliable: HashMap<i64, PendingUnreliable>,
}

impl SnsSession {
    fn new(
        peer: SocketAddr,
        client_conn_id: u32,
        server_conn_id: u32,
        client_steam_id: u64,
        now_secs: f64,
    ) -> Self {
        Self {
            peer,
            client_conn_id,
            server_conn_id,
            client_steam_id,
            next_send_seq: 1,
            next_msg_num: 1,
            highest_recv_seq: 0,
            highest_seen_msg_num: 0,
            last_recv_time: now_secs,
            last_send_time: now_secs,
            needs_ack: false,
            pending_unreliable: HashMap::new(),
        }
    }

    /// Wraps one UE4 UDP datagram in a plaintext SNP v5 `0x80` unreliable data packet.
    pub fn wrap_ue_datagram(&mut self, ue_payload: &[u8], now_secs: f64) -> Vec<u8> {
        let seq = self.next_send_seq;
        self.next_send_seq += 1;
        let msg_num = self.next_msg_num;
        self.next_msg_num = self.next_msg_num.wrapping_add(1).max(1);

        let mut pkt = Vec::with_capacity(ue_payload.len() + 24);
        // 7-byte UDPDataMsgHdr
        pkt.push(DATA_FLAG_MARKER);
        pkt.extend_from_slice(&self.client_conn_id.to_le_bytes());
        pkt.extend_from_slice(&(seq as u16).to_le_bytes());

        // SNP StopWaiting frame: offset 0 (no reliable packets waiting on ACK)
        pkt.push(0x80);
        pkt.push(0x00);

        // SNP Ack frame (piggyback latest received sequence number with 0 NACK blocks)
        if self.highest_recv_seq > 0 {
            pkt.push(0x90);
            pkt.extend_from_slice(&(self.highest_recv_seq as u16).to_le_bytes());
            pkt.extend_from_slice(&0u16.to_le_bytes()); // delay = 0
            self.needs_ack = false;
        }

        // SNP Unreliable segment: 0x20 (last segment) | 0x10 (32-bit msg_num) | 0x07 (rest of packet)
        pkt.push(0x37);
        pkt.extend_from_slice(&msg_num.to_le_bytes());
        pkt.extend_from_slice(ue_payload);

        self.last_send_time = now_secs;
        pkt
    }

    /// Emits an SNS ACK-only keepalive frame so `GameNetworkingSockets.dll` keeps the link alive
    /// across long map loads or idle periods.
    pub fn build_ack_keepalive(&mut self, now_secs: f64) -> Vec<u8> {
        let seq = self.next_send_seq;
        self.next_send_seq += 1;

        let mut pkt = Vec::with_capacity(16);
        pkt.push(DATA_FLAG_MARKER);
        pkt.extend_from_slice(&self.client_conn_id.to_le_bytes());
        pkt.extend_from_slice(&(seq as u16).to_le_bytes());
        pkt.push(0x80);
        pkt.push(0x00);
        if self.highest_recv_seq > 0 {
            pkt.push(0x90);
            pkt.extend_from_slice(&(self.highest_recv_seq as u16).to_le_bytes());
            pkt.extend_from_slice(&0u16.to_le_bytes());
        }
        self.needs_ack = false;
        self.last_send_time = now_secs;
        pkt
    }
}

/// Server-side Valve GameNetworkingSockets v5 UDP transport multiplexer.
pub struct SnsTransport {
    pub server_steam_id: u64,
    sessions: HashMap<SocketAddr, SnsSession>,
    next_server_conn_id: u32,
}

impl SnsTransport {
    pub fn new(server_steam_id: u64) -> Self {
        Self {
            server_steam_id,
            sessions: HashMap::new(),
            next_server_conn_id: 0x5100_0001,
        }
    }

    pub fn is_sns_peer(&self, peer: &SocketAddr) -> bool {
        self.sessions.contains_key(peer)
    }

    pub fn session(&self, peer: &SocketAddr) -> Option<&SnsSession> {
        self.sessions.get(peer)
    }

    pub fn remove_peer(&mut self, peer: &SocketAddr) {
        self.sessions.remove(peer);
    }

    /// Removes sessions idle (no inbound packet) for longer than `max_idle_secs`,
    /// returning how many were removed.
    pub fn prune_stale(&mut self, now_secs: f64, max_idle_secs: f64) -> usize {
        self.prune_stale_inner(now_secs, max_idle_secs, None)
    }

    /// Removes *orphan* sessions — peers with no live client connection — idle for
    /// longer than `max_idle_secs`, returning how many were removed. Sessions still
    /// backing a live client are left alone (the client timeout path owns those).
    pub fn prune_stale_orphans(
        &mut self,
        now_secs: f64,
        max_idle_secs: f64,
        live_peers: &std::collections::HashSet<SocketAddr>,
    ) -> usize {
        self.prune_stale_inner(now_secs, max_idle_secs, Some(live_peers))
    }

    fn prune_stale_inner(
        &mut self,
        now_secs: f64,
        max_idle_secs: f64,
        live_peers: Option<&std::collections::HashSet<SocketAddr>>,
    ) -> usize {
        let before = self.sessions.len();
        self.sessions.retain(|peer, sess| {
            let orphan = live_peers.is_none_or(|live| !live.contains(peer));
            !(orphan && (now_secs - sess.last_recv_time) > max_idle_secs)
        });
        before - self.sessions.len()
    }

    /// Test-only helper: registers a session for `peer` as if the SNS handshake
    /// had completed at `now_secs`.
    #[cfg(test)]
    pub(crate) fn insert_test_session(&mut self, peer: SocketAddr, now_secs: f64) {
        let server_conn_id = self.next_server_conn_id;
        self.next_server_conn_id = self.next_server_conn_id.wrapping_add(1).max(1);
        self.sessions
            .insert(peer, SnsSession::new(peer, 0x1234_5678, server_conn_id, 76561198000000000, now_secs));
    }

    /// Wraps an outbound UE4 UDP datagram in SNS framing if `peer` is an SNS session, or returns
    /// it untouched for raw-UDP peers.
    pub fn wrap_outbound(&mut self, peer: SocketAddr, ue_payload: Vec<u8>, now_secs: f64) -> Vec<u8> {
        if let Some(sess) = self.sessions.get_mut(&peer) {
            sess.wrap_ue_datagram(&ue_payload, now_secs)
        } else {
            ue_payload
        }
    }

    /// Generates periodic SNS ACK / keepalive packets for any connected SNS peers so the client's
    /// `GameNetworkingSockets.dll` never times out while loading a map or waiting for gameplay.
    pub fn tick_keepalives(&mut self, now_secs: f64) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut out = Vec::new();
        for sess in self.sessions.values_mut() {
            let since_send = now_secs - sess.last_send_time;
            if (sess.needs_ack && since_send >= 0.05) || since_send >= 0.5 {
                let pkt = sess.build_ack_keepalive(now_secs);
                out.push((sess.peer, pkt));
            }
        }
        out
    }

    /// Classifies and processes one raw incoming UDP datagram from `peer`.
    pub fn handle_inbound(&mut self, peer: SocketAddr, raw: &[u8], now_secs: f64) -> SnsInbound {
        if raw.is_empty() {
            return SnsInbound::PassThroughRaw;
        }
        // Source query / OOB datagrams (`FF FF FF FF`) are never SNS.
        if raw.len() >= 4 && raw[..4] == [0xFF, 0xFF, 0xFF, 0xFF] {
            return SnsInbound::PassThroughRaw;
        }

        let lead = raw[0];

        // 1. `0x20` ChallengeRequest (2-byte LE length prefix + protobuf, padded to 512 bytes).
        if lead == msg_id::CHALLENGE_REQUEST && raw.len() >= 3 {
            let pb_len = u16::from_le_bytes([raw[1], raw[2]]) as usize;
            if 3 + pb_len <= raw.len()
                && let Ok(fields) = pb_parse(&raw[3..3 + pb_len])
            {
                let conn_id = pb_get_fixed32(&fields, 1).unwrap_or(0);
                let client_ts = pb_get_fixed64(&fields, 3).unwrap_or(0);
                let proto_ver = pb_get_varint(&fields, 4).unwrap_or(0) as u32;
                if conn_id != 0 {
                    let challenge = compute_challenge(peer, conn_id, now_secs);
                    let reply = encode_challenge_reply(conn_id, challenge, client_ts);
                    return SnsInbound::Control {
                        kind: "sns_challenge_request",
                        reply: Some(reply),
                        detail: format!(
                            "client_conn=0x{conn_id:08x} proto_ver={proto_ver} challenge=0x{challenge:016x}"
                        ),
                        closed: false,
                    };
                }
            }
        }

        // 2. `0x22` ConnectRequest (protobuf immediately after lead byte).
        if lead == msg_id::CONNECT_REQUEST
            && raw.len() >= 5
            && let Ok(fields) = pb_parse(&raw[1..])
        {
            let client_conn_id = pb_get_fixed32(&fields, 1).unwrap_or(0);
            let challenge = pb_get_fixed64(&fields, 2).unwrap_or(0);
            let client_steam_id = pb_get_fixed64(&fields, 3).unwrap_or(0);
            let client_ts = pb_get_fixed64(&fields, 5).unwrap_or(0);
            let proto_ver = pb_get_varint(&fields, 8).unwrap_or(0) as u32;
            if client_conn_id != 0 {
                let server_conn_id = if let Some(existing) = self.sessions.get_mut(&peer)
                    && existing.client_conn_id == client_conn_id
                {
                    existing.last_recv_time = now_secs;
                    existing.server_conn_id
                } else {
                    let sid = self.next_server_conn_id;
                    self.next_server_conn_id = self.next_server_conn_id.wrapping_add(1).max(1);
                    self.sessions.insert(
                        peer,
                        SnsSession::new(peer, client_conn_id, sid, client_steam_id, now_secs),
                    );
                    sid
                };
                let reply = encode_connect_ok(
                    client_conn_id,
                    server_conn_id,
                    self.server_steam_id,
                    client_ts,
                );
                return SnsInbound::Control {
                    kind: "sns_connect_request",
                    reply: Some(reply),
                    detail: format!(
                        "client_conn=0x{client_conn_id:08x} server_conn=0x{server_conn_id:08x} steam_id={client_steam_id} proto_ver={proto_ver} challenge=0x{challenge:016x}"
                    ),
                    closed: false,
                };
            }
        }

        // 3. `0x24` ConnectionClosed / `0x25` NoConnection (only if this peer has an SNS session).
        if (lead == msg_id::CONNECTION_CLOSED || lead == msg_id::NO_CONNECTION)
            && self.sessions.contains_key(&peer)
        {
            self.sessions.remove(&peer);
            let kind = if lead == msg_id::CONNECTION_CLOSED {
                "sns_connection_closed"
            } else {
                "sns_no_connection"
            };
            let detail = if lead == msg_id::CONNECTION_CLOSED && raw.len() > 1 {
                if let Ok(fields) = pb_parse(&raw[1..]) {
                    let code = pb_get_varint(&fields, 4).unwrap_or(0);
                    let debug = pb_get_bytes(&fields, 5)
                        .and_then(|b| std::str::from_utf8(b).ok())
                        .unwrap_or("");
                    format!("peer={peer} code={code} debug={debug:?}")
                } else {
                    format!("peer={peer} raw_len={}", raw.len())
                }
            } else {
                format!("peer={peer}")
            };
            return SnsInbound::Control {
                kind,
                reply: None,
                detail,
                closed: true,
            };
        }

        // 4. `0x80`/`0x81` Data frame for an established SNS session.
        if (lead & DATA_FLAG_MARKER) != 0 && self.sessions.contains_key(&peer) {
            if raw.len() < 7 {
                return SnsInbound::Data {
                    wire_seq: 0,
                    payloads: Vec::new(),
                    immediate_ack: None,
                    warning: Some(format!("short SNS data packet ({} B)", raw.len())),
                };
            }
            let to_conn_id = u32::from_le_bytes(raw[1..5].try_into().unwrap());
            let wire_seq_u16 = u16::from_le_bytes([raw[5], raw[6]]);
            let sess = self.sessions.get_mut(&peer).unwrap();
            if to_conn_id != sess.server_conn_id {
                return SnsInbound::Control {
                    kind: "sns_wrong_conn_id",
                    reply: None,
                    detail: format!(
                        "got=0x{to_conn_id:08x} expected=0x{:08x}",
                        sess.server_conn_id
                    ),
                    closed: false,
                };
            }

            let full_seq = expand_seq_16(wire_seq_u16, sess.highest_recv_seq);
            if full_seq > sess.highest_recv_seq {
                sess.highest_recv_seq = full_seq;
            }
            sess.last_recv_time = now_secs;
            sess.needs_ack = true;

            let mut pos = 7usize;
            let mut want_immediate_ack = false;
            if (lead & DATA_FLAG_PROTOBUF_BLOB) != 0 {
                match pb_read_varint(raw, pos) {
                    Ok((stats_len, next_pos)) => {
                        let stats_end = next_pos.saturating_add(stats_len as usize);
                        if stats_end > raw.len() {
                            return SnsInbound::Data {
                                wire_seq: full_seq,
                                payloads: Vec::new(),
                                immediate_ack: None,
                                warning: Some(format!(
                                    "SNS inline stats overrun ({stats_len} B > {} B left)",
                                    raw.len().saturating_sub(next_pos)
                                )),
                            };
                        }
                        if let Ok(stats_fields) = pb_parse(&raw[next_pos..stats_end]) {
                            let sflags = pb_get_varint(&stats_fields, 3).unwrap_or(0) as u32;
                            if (sflags & STATS_FLAG_ACK_IMMEDIATE) != 0 {
                                want_immediate_ack = true;
                            }
                        }
                        pos = stats_end;
                    }
                    Err(e) => {
                        return SnsInbound::Data {
                            wire_seq: full_seq,
                            payloads: Vec::new(),
                            immediate_ack: None,
                            warning: Some(format!("SNS inline stats varint error: {e}")),
                        };
                    }
                }
            }

            let mut payloads = Vec::new();
            let warning = decode_snp_frames(sess, &raw[pos..], now_secs, &mut payloads).err();
            let immediate_ack = if want_immediate_ack && payloads.is_empty() {
                Some(sess.build_ack_keepalive(now_secs))
            } else {
                None
            };
            return SnsInbound::Data {
                wire_seq: full_seq,
                payloads,
                immediate_ack,
                warning,
            };
        }

        SnsInbound::PassThroughRaw
    }
}

fn compute_challenge(peer: SocketAddr, conn_id: u32, now_secs: f64) -> u64 {
    let port = u64::from(peer.port());
    let secs = (now_secs.max(0.0) as u64) & 0xFFFF;
    ((u64::from(conn_id) ^ 0xA5A5_5A5A) << 32) ^ (port << 16) ^ secs ^ 0x534E_5335_0000_0000
}

fn expand_seq_16(wire: u16, highest: u64) -> u64 {
    if highest == 0 {
        return u64::from(wire);
    }
    let diff = (wire.wrapping_sub(highest as u16)) as i16 as i64;
    highest.saturating_add_signed(diff)
}

fn nearest_lower_bits(lower: u64, mask: u64, reference: i64) -> i64 {
    let half = ((mask + 1) >> 1) as i64;
    let delta = ((lower as i64).wrapping_sub(reference).wrapping_sub(half) & (mask as i64)) + half;
    let cand = reference.wrapping_add(delta).wrapping_sub((mask + 1) as i64);
    if (cand - reference).abs() <= half {
        cand
    } else {
        reference.wrapping_add(((lower as i64).wrapping_sub(reference)) & (mask as i64))
    }
}

/// Decodes Valve SNP (Steam Networking Protocol) plaintext frames (`SNP_RecvDataChunk`).
fn decode_snp_frames(
    sess: &mut SnsSession,
    buf: &[u8],
    now_secs: f64,
    out_payloads: &mut Vec<Vec<u8>>,
) -> Result<(), String> {
    let mut pos = 0usize;
    let mut cur_msg_num: i64 = 0;
    let mut has_reliable_pos = false;

    while pos < buf.len() {
        let ft = buf[pos];
        pos += 1;

        if (ft & 0xC0) == 0x00 {
            // Unreliable segment
            if cur_msg_num == 0 {
                let (lower, mask) = if (ft & 0x10) != 0 {
                    if pos + 4 > buf.len() {
                        return Err("SNP unreliable 32-bit msgnum overrun".into());
                    }
                    let v = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
                    pos += 4;
                    (u64::from(v), 0xFFFF_FFFFu64)
                } else {
                    if pos + 2 > buf.len() {
                        return Err("SNP unreliable 16-bit msgnum overrun".into());
                    }
                    let v = u16::from_le_bytes(buf[pos..pos + 2].try_into().unwrap());
                    pos += 2;
                    (u64::from(v), 0xFFFFu64)
                };
                cur_msg_num = if sess.highest_seen_msg_num == 0 {
                    lower as i64
                } else {
                    nearest_lower_bits(lower, mask, sess.highest_seen_msg_num)
                };
            } else if (ft & 0x10) != 0 {
                let (off, np) = pb_read_varint(buf, pos)?;
                pos = np;
                cur_msg_num += off as i64;
            } else {
                cur_msg_num += 1;
            }
            if cur_msg_num > sess.highest_seen_msg_num {
                sess.highest_seen_msg_num = cur_msg_num;
            }

            let offset = if (ft & 0x08) != 0 {
                let (o, np) = pb_read_varint(buf, pos)?;
                pos = np;
                o as u32
            } else {
                0
            };

            let seg_len = read_snp_segment_len(ft, buf, &mut pos)?;
            if pos + seg_len > buf.len() {
                return Err(format!(
                    "SNP unreliable segment overrun ({seg_len} B > {} B)",
                    buf.len() - pos
                ));
            }
            let seg = &buf[pos..pos + seg_len];
            pos += seg_len;
            let is_last = (ft & 0x20) != 0;

            if offset == 0 && is_last {
                out_payloads.push(seg.to_vec());
            } else {
                let entry = sess
                    .pending_unreliable
                    .entry(cur_msg_num)
                    .or_insert_with(|| PendingUnreliable {
                        chunks: BTreeMap::new(),
                        total_len: None,
                        created_at: now_secs,
                    });
                entry.insert(offset, seg, is_last);
                if let Some(assembled) = entry.try_assemble() {
                    sess.pending_unreliable.remove(&cur_msg_num);
                    out_payloads.push(assembled);
                }
            }
        } else if (ft & 0xE0) == 0x40 {
            // Reliable segment (UE4/FSocketSteamOpenSource uses unreliable, but skip cleanly if sent)
            if !has_reliable_pos {
                has_reliable_pos = true;
                let skip = match (ft >> 3) & 3 {
                    0 => 3,
                    1 => 4,
                    2 => 6,
                    _ => return Err(format!("SNP reserved reliable pos size in 0x{ft:02x}")),
                };
                if pos + skip > buf.len() {
                    return Err("SNP reliable first stream pos overrun".into());
                }
                pos += skip;
            } else {
                let skip = match (ft >> 3) & 3 {
                    0 => 0,
                    1 => 1,
                    2 => 2,
                    _ => 4,
                };
                if pos + skip > buf.len() {
                    return Err("SNP reliable stream offset overrun".into());
                }
                pos += skip;
            }
            let seg_len = read_snp_segment_len(ft, buf, &mut pos)?;
            if pos + seg_len > buf.len() {
                return Err("SNP reliable segment overrun".into());
            }
            pos += seg_len;
            if cur_msg_num > 0 {
                cur_msg_num += 1;
            }
        } else if (ft & 0xFC) == 0x80 {
            // StopWaiting
            let skip = match ft & 3 {
                0 => 1,
                1 => 2,
                2 => 3,
                _ => 8,
            };
            if pos + skip > buf.len() {
                return Err("SNP stop_waiting overrun".into());
            }
            pos += skip;
        } else if (ft & 0xF0) == 0x90 {
            // Ack frame (`145199aee1` layout: 16-bit latest seq, 16-bit delay, nBlocks, block headers)
            let seq_bytes = if (ft & 0x40) != 0 { 4 } else { 2 };
            if pos + seq_bytes + 2 > buf.len() {
                return Err("SNP ack header overrun".into());
            }
            pos += seq_bytes + 2;
            let mut n_blocks = usize::from(ft & 7);
            if n_blocks == 7 {
                if pos >= buf.len() {
                    return Err("SNP ack block count overrun".into());
                }
                n_blocks = usize::from(buf[pos]);
                pos += 1;
            }
            for _ in 0..n_blocks {
                if pos >= buf.len() {
                    return Err("SNP ack block header overrun".into());
                }
                let bh = buf[pos];
                pos += 1;
                if (bh & 0x80) != 0 {
                    let (_, np) = pb_read_varint(buf, pos)?;
                    pos = np;
                }
                if (bh & 0x08) != 0 {
                    let (_, np) = pb_read_varint(buf, pos)?;
                    pos = np;
                }
            }
        } else {
            return Err(format!("unknown SNP frame lead byte 0x{ft:02x}"));
        }
    }

    // Expire stale partial unreliable messages older than 5 seconds.
    if !sess.pending_unreliable.is_empty() {
        sess.pending_unreliable
            .retain(|_, v| now_secs - v.created_at < 5.0);
    }
    Ok(())
}

fn read_snp_segment_len(ft: u8, buf: &[u8], pos: &mut usize) -> Result<usize, String> {
    let size_flags = ft & 7;
    if size_flags <= 4 {
        if *pos >= buf.len() {
            return Err("SNP segment size byte overrun".into());
        }
        let low = usize::from(buf[*pos]);
        *pos += 1;
        Ok((usize::from(size_flags) << 8) | low)
    } else if size_flags == 7 {
        Ok(buf.len().saturating_sub(*pos))
    } else {
        Err(format!("invalid SNP size flags in 0x{ft:02x}"))
    }
}

/// Encodes `0x21` (`CMsgSteamSockets_UDP_ChallengeReply`).
fn encode_challenge_reply(conn_id: u32, challenge: u64, your_timestamp: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    out.push(msg_id::CHALLENGE_REPLY);
    pb_write_fixed32(&mut out, 1, conn_id);
    pb_write_fixed64(&mut out, 2, challenge);
    pb_write_fixed64(&mut out, 3, your_timestamp);
    pb_write_varint_field(&mut out, 4, u64::from(SNS_PROTOCOL_VERSION));
    out
}

/// Encodes `0x23` (`CMsgSteamSockets_UDP_ConnectOK`) with unsigned self-describing cert and
/// `is_snp = true` crypt info (matching ARK's `GameNetworkingSockets.dll` v5).
fn encode_connect_ok(
    client_conn_id: u32,
    server_conn_id: u32,
    server_steam_id: u64,
    your_timestamp: u64,
) -> Vec<u8> {
    let mut cert_inner = Vec::with_capacity(64);
    pb_write_varint_field(&mut cert_inner, 1, 1); // EKeyType::ED25519
    pb_write_bytes_field(&mut cert_inner, 2, &[0x01; 32]);
    pb_write_fixed64(&mut cert_inner, 4, server_steam_id);
    pb_write_varint_field(&mut cert_inner, 10, u64::from(SNS_ARK_APP_ID));

    let mut cert_signed = Vec::with_capacity(cert_inner.len() + 8);
    pb_write_bytes_field(&mut cert_signed, 4, &cert_inner);

    let mut crypt_inner = Vec::with_capacity(64);
    pb_write_varint_field(&mut crypt_inner, 1, 1); // EKeyType::CURVE25519
    pb_write_bytes_field(&mut crypt_inner, 2, &[0x02; 32]);
    pb_write_fixed64(&mut crypt_inner, 3, 0x4F50_454E_4152_4B05);
    pb_write_varint_field(&mut crypt_inner, 4, 1); // is_snp = true

    let mut crypt_signed = Vec::with_capacity(crypt_inner.len() + 8);
    pb_write_bytes_field(&mut crypt_signed, 1, &crypt_inner);

    let mut out = Vec::with_capacity(160);
    out.push(msg_id::CONNECT_OK);
    pb_write_fixed32(&mut out, 1, client_conn_id);
    pb_write_fixed64(&mut out, 2, server_steam_id);
    pb_write_fixed64(&mut out, 3, your_timestamp);
    pb_write_varint_field(&mut out, 4, 100); // delay_time_usec
    pb_write_fixed32(&mut out, 5, server_conn_id);
    pb_write_bytes_field(&mut out, 7, &crypt_signed);
    pb_write_bytes_field(&mut out, 8, &cert_signed);
    pb_write_varint_field(&mut out, 9, u64::from(SNS_PROTOCOL_VERSION));
    out
}

// --- Minimal zero-dependency Protobuf wire codec ---

#[derive(Clone, Debug)]
enum PbVal {
    Varint(u64),
    Fixed64(u64),
    Fixed32(u32),
    Bytes(Vec<u8>),
}

fn pb_read_varint(buf: &[u8], mut pos: usize) -> Result<(u64, usize), String> {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        if pos >= buf.len() {
            return Err("varint truncated".into());
        }
        let b = buf[pos];
        pos += 1;
        if shift >= 64 {
            return Err("varint overflow".into());
        }
        val |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Ok((val, pos));
        }
        shift += 7;
    }
}

fn pb_parse(buf: &[u8]) -> Result<Vec<(u32, PbVal)>, String> {
    let mut pos = 0usize;
    let mut out = Vec::new();
    while pos < buf.len() {
        let (tag, np) = pb_read_varint(buf, pos)?;
        pos = np;
        let field_num = (tag >> 3) as u32;
        let wire_type = (tag & 7) as u8;
        if field_num == 0 {
            return Err("protobuf field 0".into());
        }
        match wire_type {
            0 => {
                let (v, np) = pb_read_varint(buf, pos)?;
                pos = np;
                out.push((field_num, PbVal::Varint(v)));
            }
            1 => {
                if pos + 8 > buf.len() {
                    return Err("protobuf fixed64 truncated".into());
                }
                let v = u64::from_le_bytes(buf[pos..pos + 8].try_into().unwrap());
                pos += 8;
                out.push((field_num, PbVal::Fixed64(v)));
            }
            2 => {
                let (len, np) = pb_read_varint(buf, pos)?;
                pos = np;
                let end = pos.saturating_add(len as usize);
                if end > buf.len() {
                    return Err("protobuf bytes truncated".into());
                }
                out.push((field_num, PbVal::Bytes(buf[pos..end].to_vec())));
                pos = end;
            }
            5 => {
                if pos + 4 > buf.len() {
                    return Err("protobuf fixed32 truncated".into());
                }
                let v = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
                pos += 4;
                out.push((field_num, PbVal::Fixed32(v)));
            }
            other => return Err(format!("unsupported protobuf wire type {other}")),
        }
    }
    Ok(out)
}

fn pb_get_varint(fields: &[(u32, PbVal)], num: u32) -> Option<u64> {
    fields.iter().rev().find_map(|(n, v)| match (*n == num, v) {
        (true, PbVal::Varint(x)) => Some(*x),
        _ => None,
    })
}

fn pb_get_fixed32(fields: &[(u32, PbVal)], num: u32) -> Option<u32> {
    fields.iter().rev().find_map(|(n, v)| match (*n == num, v) {
        (true, PbVal::Fixed32(x)) => Some(*x),
        _ => None,
    })
}

fn pb_get_fixed64(fields: &[(u32, PbVal)], num: u32) -> Option<u64> {
    fields.iter().rev().find_map(|(n, v)| match (*n == num, v) {
        (true, PbVal::Fixed64(x)) => Some(*x),
        _ => None,
    })
}

fn pb_get_bytes(fields: &[(u32, PbVal)], num: u32) -> Option<&[u8]> {
    fields.iter().rev().find_map(|(n, v)| match (*n == num, v) {
        (true, PbVal::Bytes(x)) => Some(x.as_slice()),
        _ => None,
    })
}

fn pb_write_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
            out.push(b);
        } else {
            out.push(b);
            break;
        }
    }
}

fn pb_write_varint_field(out: &mut Vec<u8>, field_num: u32, v: u64) {
    pb_write_varint(out, u64::from(field_num) << 3);
    pb_write_varint(out, v);
}

fn pb_write_fixed32(out: &mut Vec<u8>, field_num: u32, v: u32) {
    pb_write_varint(out, (u64::from(field_num) << 3) | 5);
    out.extend_from_slice(&v.to_le_bytes());
}

fn pb_write_fixed64(out: &mut Vec<u8>, field_num: u32, v: u64) {
    pb_write_varint(out, (u64::from(field_num) << 3) | 1);
    out.extend_from_slice(&v.to_le_bytes());
}

fn pb_write_bytes_field(out: &mut Vec<u8>, field_num: u32, data: &[u8]) {
    pb_write_varint(out, (u64::from(field_num) << 3) | 2);
    pb_write_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sns_v5_handshake_and_real_client_data_frame_decode() {
        let peer: SocketAddr = "127.0.0.1:59552".parse().unwrap();
        let mut sns = SnsTransport::new(90100000000000001);

        // Exact 512-byte ChallengeRequest captured from live ShooterGame.exe v361.7.
        let mut chal_req = vec![0u8; 512];
        let prefix = [
            0x20, 0x10, 0x00, 0x0d, 0xc2, 0x6a, 0xeb, 0x63, 0x19, 0x00, 0xa1, 0x63, 0x9f, 0x5b,
            0x02, 0x00, 0x00, 0x20, 0x05,
        ];
        chal_req[..prefix.len()].copy_from_slice(&prefix);

        let r1 = sns.handle_inbound(peer, &chal_req, 1.0);
        let challenge = match r1 {
            SnsInbound::Control { kind, reply: Some(rep), closed: false, .. } => {
                assert_eq!(kind, "sns_challenge_request");
                assert_eq!(rep[0], msg_id::CHALLENGE_REPLY);
                let fields = pb_parse(&rep[1..]).unwrap();
                assert_eq!(pb_get_fixed32(&fields, 1), Some(0x63eb_6ac2));
                assert_eq!(pb_get_varint(&fields, 4), Some(5));
                pb_get_fixed64(&fields, 2).unwrap()
            }
            other => panic!("unexpected ChallengeRequest result: {other:?}"),
        };

        // ConnectRequest matching ShooterGame.exe v361.7.
        let mut conn_req = vec![msg_id::CONNECT_REQUEST];
        pb_write_fixed32(&mut conn_req, 1, 0x63eb_6ac2);
        pb_write_fixed64(&mut conn_req, 2, challenge);
        pb_write_fixed64(&mut conn_req, 3, 0);
        pb_write_bytes_field(&mut conn_req, 4, &[]);
        pb_write_fixed64(&mut conn_req, 5, 2592539386566);
        pb_write_varint_field(&mut conn_req, 6, 0);
        pb_write_bytes_field(&mut conn_req, 7, &[]);
        pb_write_varint_field(&mut conn_req, 8, 5);

        let server_conn_id = match sns.handle_inbound(peer, &conn_req, 1.01) {
            SnsInbound::Control { kind, reply: Some(rep), closed: false, .. } => {
                assert_eq!(kind, "sns_connect_request");
                assert_eq!(rep[0], msg_id::CONNECT_OK);
                let fields = pb_parse(&rep[1..]).unwrap();
                assert_eq!(pb_get_fixed32(&fields, 1), Some(0x63eb_6ac2));
                assert_eq!(pb_get_varint(&fields, 9), Some(5));
                pb_get_fixed32(&fields, 5).unwrap()
            }
            other => panic!("unexpected ConnectRequest result: {other:?}"),
        };
        assert!(sns.is_sns_peer(&peer));

        // Inbound 0x80 data frame carrying StopWaiting(0x80, 0x01) + Unreliable(0x37, msgnum=2, payload).
        let ue_payload = [0x49u8, 0xe7, 0x99, 0x19, 0x01, 0x00, 0x01, 0x00, 0x08, 0x80, 0xa0, 0x00, 0x01, 0xa8, 0x61, 0x00, 0x40];
        let mut data_pkt = Vec::new();
        data_pkt.push(0x80);
        data_pkt.extend_from_slice(&server_conn_id.to_le_bytes());
        data_pkt.extend_from_slice(&2u16.to_le_bytes());
        data_pkt.extend_from_slice(&[0x80, 0x01, 0x37]);
        data_pkt.extend_from_slice(&2u32.to_le_bytes());
        data_pkt.extend_from_slice(&ue_payload);

        match sns.handle_inbound(peer, &data_pkt, 1.02) {
            SnsInbound::Data { wire_seq, payloads, warning, .. } => {
                assert_eq!(wire_seq, 2);
                assert_eq!(warning, None);
                assert_eq!(payloads, vec![ue_payload.to_vec()]);
            }
            other => panic!("unexpected Data result: {other:?}"),
        }

        // Outbound wrapping adds UDPDataMsgHdr + StopWaiting + Ack(2) + Unreliable(0x37).
        let wrapped = sns.wrap_outbound(peer, vec![0xDE, 0xAD, 0xBE, 0xEF], 1.03);
        assert_eq!(wrapped[0], 0x80);
        assert_eq!(u32::from_le_bytes(wrapped[1..5].try_into().unwrap()), 0x63eb_6ac2);
        assert_eq!(u16::from_le_bytes([wrapped[5], wrapped[6]]), 1);
        assert!(wrapped.ends_with(&[0xDE, 0xAD, 0xBE, 0xEF]));
    }

    #[test]
    fn sns_passes_through_raw_ue_and_a2s_datagrams() {
        let peer: SocketAddr = "127.0.0.1:44444".parse().unwrap();
        let mut sns = SnsTransport::new(90100000000000001);
        assert_eq!(
            sns.handle_inbound(peer, &[0xFF, 0xFF, 0xFF, 0xFF, b'T'], 0.0),
            SnsInbound::PassThroughRaw
        );
        assert_eq!(
            sns.handle_inbound(peer, &[0x00, 0x40], 0.0),
            SnsInbound::PassThroughRaw
        );
        assert_eq!(sns.wrap_outbound(peer, vec![0x00, 0x40], 0.0), vec![0x00, 0x40]);
    }
}

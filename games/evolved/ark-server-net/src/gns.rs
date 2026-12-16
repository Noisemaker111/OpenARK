//! Valve GameNetworkingSockets v5 (`FSocketSteamOpenSource`, `STEAMOPENSOURCE`) UDP transport.
//!
//! Stock unmodified ARK: Survival Evolved v361.7 clients (`USteamNetDriver::InitConnect` when
//! `bForceSteamSockets == false`) wrap every UE 4.5 UDP datagram inside Valve's open-source
//! GameNetworkingSockets protocol version 5:
//! - Handshake: `ChallengeRequest` (`0x20`, padded to 512 B) -> `ChallengeReply` (`0x21`) ->
//!   `ConnectRequest` (`0x22`) -> `ConnectOK` (`0x23`), using unsigned Ed25519 certs +
//!   X25519 ECDH + SHA-256 + HKDF-SHA256 (`"Steam datagram"`).
//! - Data frames (`0x80`/`0x81`): 7-byte `UDPDataMsgHdr`, optional inline `CMsgSteamSockets_UDP_Stats`,
//!   and AES-256-CBC (PKCS#7) encrypted SNP frames carrying unreliable/reliable UE 4.5 datagrams
//!   and SNP ACKs.

use crate::gns_crypto::{Aes256Key, aes256_cbc_decrypt, aes256_cbc_encrypt, hmac_sha256, sha256, x25519, x25519_public};
use crate::trace::{NetTraceRecord, NetTraceWriter, TraceDir};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

pub const GNS_PROTOCOL_VERSION: u32 = 5;
pub const GNS_MIN_PADDED_PACKET_SIZE: usize = 512;
pub const ARK_STEAM_APP_ID: u32 = 346_110;

pub const MSG_CHALLENGE_REQUEST: u8 = 32; // 0x20
pub const MSG_CHALLENGE_REPLY: u8 = 33; // 0x21
pub const MSG_CONNECT_REQUEST: u8 = 34; // 0x22
pub const MSG_CONNECT_OK: u8 = 35; // 0x23
pub const MSG_CONNECTION_CLOSED: u8 = 36; // 0x24
pub const MSG_NO_CONNECTION: u8 = 37; // 0x25

const DATA_FLAG_BIT: u8 = 0x80;
const DATA_FLAG_PROTOBUF_BLOB: u8 = 0x01;
const STATS_ACK_REQUEST_E2E: u32 = 2;
const STATS_ACK_REQUEST_IMMEDIATE: u32 = 4;

/// Valid RFC 8032 Ed25519 public key used in unsigned server certs for direct-IP connections.
const SERVER_UNSIGNED_ED25519_PUB: [u8; 32] = [
    0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7, 0xd5, 0x4b, 0xfe, 0xd3, 0xc9, 0x64, 0x07, 0x3a,
    0x0e, 0xe1, 0x72, 0xf3, 0xda, 0xa6, 0x23, 0x25, 0xaf, 0x02, 0x1a, 0x68, 0xf7, 0x07, 0x51, 0x1a,
];

/// Result of feeding one incoming UDP datagram into [`GnsServer`].
#[derive(Debug, Default)]
pub struct GnsDatagramOutcome {
    /// Immediate wire UDP packets to transmit back to the peer (handshake replies / ACKs / close).
    pub wire_replies: Vec<(SocketAddr, Vec<u8>)>,
    /// Decrypted plaintext UE 4.5 datagrams extracted from SNP segments.
    pub payloads: Vec<Vec<u8>>,
    /// True if the peer explicitly closed the GNS session.
    pub closed: bool,
}

#[derive(Default)]
struct UnreliableReassembly {
    chunks: BTreeMap<u32, Vec<u8>>,
    total_len: Option<usize>,
}

struct GnsPeerSession {
    client_conn_id: u32,
    server_conn_id: u32,
    client_steam_id: u64,
    /// Wildcard's ARK v361.7 `GameNetworkingSockets.dll` strips crypto (`cert=""`, `crypt=""`)
    /// and transmits raw plaintext SNP frames directly inside `0x80`/`0x81` UDP data packets.
    plaintext_mode: bool,
    recv_key: Aes256Key,
    send_key: Aes256Key,
    recv_iv: [u8; 16],
    send_iv: [u8; 16],
    last_recv_seq: i64,
    next_send_seq: u64,
    next_msg_num: u64,
    highest_seen_msg_num: i64,
    unreliable_in_progress: HashMap<i64, UnreliableReassembly>,
    ack_dirty: bool,
    last_ack_sent_secs: f64,
    connect_ok_pkt: Vec<u8>,
}

impl GnsPeerSession {
    fn make_iv(base: &[u8; 16], full_seq: u64) -> [u8; 16] {
        let mut iv = *base;
        iv[..8].copy_from_slice(&full_seq.to_le_bytes());
        iv
    }

    fn encrypt_snp_frame(&mut self, plaintext: &[u8], now_secs: f64) -> Vec<u8> {
        self.next_send_seq += 1;
        let seq = self.next_send_seq;
        let mut pkt = Vec::with_capacity(7 + plaintext.len() + 16);
        pkt.push(DATA_FLAG_BIT);
        pkt.extend_from_slice(&self.client_conn_id.to_le_bytes());
        pkt.extend_from_slice(&(seq as u16).to_le_bytes());
        if self.plaintext_mode {
            pkt.extend_from_slice(plaintext);
        } else {
            let iv = Self::make_iv(&self.send_iv, seq);
            let encrypted = aes256_cbc_encrypt(&self.send_key, &iv, plaintext);
            pkt.extend_from_slice(&encrypted);
        }
        self.ack_dirty = false;
        self.last_ack_sent_secs = now_secs;
        pkt
    }

    fn build_ack_only_packet(&mut self, now_secs: f64) -> Option<Vec<u8>> {
        if self.last_recv_seq <= 0 {
            return None;
        }
        let mut plain = Vec::with_capacity(5);
        push_snp_ack(&mut plain, self.last_recv_seq as u16);
        Some(self.encrypt_snp_frame(&plain, now_secs))
    }

    /// Wraps one plaintext UE 4.5 datagram into one or more encrypted GNS v5 UDP packets.
    fn wrap_ue_payload(&mut self, payload: &[u8], now_secs: f64) -> Vec<Vec<u8>> {
        // Keep plaintext well below GNS v5 k_cbSteamNetworkingSocketsMaxPlaintextPayloadSend (~1180B).
        const MAX_SEG: usize = 1050;
        self.next_msg_num += 1;
        let msg_num = self.next_msg_num as u16;
        let mut out = Vec::new();
        let mut offset = 0usize;

        if payload.is_empty() {
            let mut plain = Vec::with_capacity(16);
            if self.last_recv_seq > 0 {
                push_snp_ack(&mut plain, self.last_recv_seq as u16);
            }
            plain.push(0x20 | 0x07);
            plain.extend_from_slice(&msg_num.to_le_bytes());
            out.push(self.encrypt_snp_frame(&plain, now_secs));
            return out;
        }

        while offset < payload.len() {
            let remaining = payload.len() - offset;
            let take = remaining.min(MAX_SEG);
            let is_last = offset + take == payload.len();
            let mut plain = Vec::with_capacity(16 + take);
            if self.last_recv_seq > 0 && offset == 0 {
                push_snp_ack(&mut plain, self.last_recv_seq as u16);
            }
            let mut lead = 0x07u8; // extends to end of packet
            if is_last {
                lead |= 0x20;
            }
            if offset > 0 {
                lead |= 0x08;
            }
            plain.push(lead);
            plain.extend_from_slice(&msg_num.to_le_bytes());
            if offset > 0 {
                pb_write_varint(&mut plain, offset as u64);
            }
            plain.extend_from_slice(&payload[offset..offset + take]);
            out.push(self.encrypt_snp_frame(&plain, now_secs));
            offset += take;
        }
        out
    }

    fn receive_data_packet(
        &mut self,
        raw: &[u8],
        now_secs: f64,
    ) -> Result<(Vec<Vec<u8>>, bool), String> {
        if raw.len() < 7 {
            return Err(format!("GNS data packet too short ({} B)", raw.len()));
        }
        let flags = raw[0];
        let to_conn = u32::from_le_bytes([raw[1], raw[2], raw[3], raw[4]]);
        if to_conn != self.server_conn_id {
            return Err(format!(
                "GNS data packet wrong server_conn_id 0x{to_conn:08x} != 0x{:08x}",
                self.server_conn_id
            ));
        }
        let wire_seq = u16::from_le_bytes([raw[5], raw[6]]);
        let mut idx = 7usize;
        let mut need_immediate_ack = false;

        if (flags & DATA_FLAG_PROTOBUF_BLOB) != 0 {
            let (stats_len, next) = pb_read_varint(raw, idx)?;
            let stats_len = stats_len as usize;
            if next + stats_len > raw.len() {
                return Err("GNS inline stats blob truncated".into());
            }
            let stats_slice = &raw[next..next + stats_len];
            let stats_flags = parse_udp_stats_flags(stats_slice);
            if (stats_flags & (STATS_ACK_REQUEST_E2E | STATS_ACK_REQUEST_IMMEDIATE)) != 0 {
                need_immediate_ack = true;
            }
            idx = next + stats_len;
        }

        let gap = wire_seq.wrapping_sub(self.last_recv_seq as u16) as i16;
        let full_seq = self.last_recv_seq + i64::from(gap);
        if gap < -16 || full_seq <= 0 {
            return Ok((Vec::new(), need_immediate_ack));
        }

        let plain_owned: Vec<u8>;
        let plain: &[u8] = if self.plaintext_mode {
            &raw[idx..]
        } else {
            let iv = Self::make_iv(&self.recv_iv, full_seq as u64);
            plain_owned = aes256_cbc_decrypt(&self.recv_key, &iv, &raw[idx..])?;
            &plain_owned
        };
        if full_seq > self.last_recv_seq {
            self.last_recv_seq = full_seq;
        }
        self.ack_dirty = true;

        let payloads = self.decode_snp_frames(plain, now_secs)?;
        Ok((payloads, need_immediate_ack))
    }

    fn decode_snp_frames(&mut self, plain: &[u8], _now_secs: f64) -> Result<Vec<Vec<u8>>, String> {
        let mut pos = 0usize;
        let mut cur_msg_num: i64 = 0;
        let mut decoded = Vec::new();

        while pos < plain.len() {
            let frame_type = plain[pos];
            pos += 1;

            if (frame_type & 0xc0) == 0x00 {
                // Unreliable segment.
                if cur_msg_num == 0 {
                    if (frame_type & 0x10) != 0 {
                        let lower = read_u32_le(plain, &mut pos)? as i32;
                        cur_msg_num = nearest_i32(lower, self.highest_seen_msg_num);
                    } else {
                        let lower = read_u16_le(plain, &mut pos)? as i16;
                        cur_msg_num = nearest_i16(lower, self.highest_seen_msg_num);
                    }
                } else if (frame_type & 0x10) != 0 {
                    let (off, next) = pb_read_varint(plain, pos)?;
                    pos = next;
                    cur_msg_num += off as i64;
                } else {
                    cur_msg_num += 1;
                }
                if cur_msg_num > self.highest_seen_msg_num {
                    self.highest_seen_msg_num = cur_msg_num;
                }

                let seg_offset = if (frame_type & 0x08) != 0 {
                    let (off, next) = pb_read_varint(plain, pos)?;
                    pos = next;
                    off as u32
                } else {
                    0
                };

                let seg_len = read_snp_segment_size(frame_type, plain, &mut pos)?;
                let seg_data = &plain[pos..pos + seg_len];
                pos += seg_len;
                let is_last = (frame_type & 0x20) != 0;

                if seg_offset == 0 && is_last {
                    decoded.push(seg_data.to_vec());
                } else {
                    let entry = self.unreliable_in_progress.entry(cur_msg_num).or_default();
                    entry.chunks.insert(seg_offset, seg_data.to_vec());
                    if is_last {
                        entry.total_len = Some(seg_offset as usize + seg_len);
                    }
                    if let Some(total) = entry.total_len {
                        let mut assembled = Vec::with_capacity(total);
                        let mut expected = 0usize;
                        let mut complete = true;
                        for (&off, chunk) in &entry.chunks {
                            if off as usize != expected {
                                complete = false;
                                break;
                            }
                            assembled.extend_from_slice(chunk);
                            expected += chunk.len();
                        }
                        if complete && expected == total {
                            self.unreliable_in_progress.remove(&cur_msg_num);
                            decoded.push(assembled);
                        }
                    }
                }
            } else if (frame_type & 0xe0) == 0x40 {
                // Reliable segment (UE4 FSocketSteamOpenSource sends unreliable, but parse cleanly).
                match (frame_type >> 3) & 3 {
                    0 => {
                        if pos + 3 > plain.len() {
                            return Err("SNP reliable streampos overrun".into());
                        }
                        pos += 3;
                    }
                    1 => {
                        let _ = read_u32_le(plain, &mut pos)?;
                    }
                    2 => {
                        if pos + 6 > plain.len() {
                            return Err("SNP reliable 48-bit streampos overrun".into());
                        }
                        pos += 6;
                    }
                    _ => return Err("SNP reserved reliable streampos size".into()),
                }
                let seg_len = read_snp_segment_size(frame_type, plain, &mut pos)?;
                pos += seg_len;
                if cur_msg_num > 0 {
                    cur_msg_num += 1;
                }
            } else if (frame_type & 0xfc) == 0x80 {
                // Stop waiting frame.
                let skip = match frame_type & 3 {
                    0 => 1,
                    1 => 2,
                    2 => 3,
                    _ => 8,
                };
                if pos + skip > plain.len() {
                    return Err("SNP stop_waiting overrun".into());
                }
                pos += skip;
            } else if (frame_type & 0xb0) == 0x90 {
                // ACK frame (`0x90..0x9F` = 16-bit latest seq, `0xD0..0xDF` = 32-bit latest seq).
                if (frame_type & 0x40) != 0 {
                    let _ = read_u32_le(plain, &mut pos)?;
                } else {
                    let _ = read_u16_le(plain, &mut pos)?;
                }
                let _delay = read_u16_le(plain, &mut pos)?;
                let mut n_blocks = (frame_type & 7) as usize;
                if n_blocks == 7 {
                    if pos >= plain.len() {
                        return Err("SNP ack block count overrun".into());
                    }
                    n_blocks = plain[pos] as usize;
                    pos += 1;
                }
                for _ in 0..n_blocks {
                    if pos >= plain.len() {
                        return Err("SNP ack block header overrun".into());
                    }
                    let hdr = plain[pos];
                    pos += 1;
                    if (hdr & 0x80) != 0 {
                        let (_, next) = pb_read_varint(plain, pos)?;
                        pos = next;
                    }
                    if (hdr & 0x08) != 0 {
                        let (_, next) = pb_read_varint(plain, pos)?;
                        pos = next;
                    }
                }
            } else {
                return Err(format!("unknown SNP frame lead byte 0x{frame_type:02x}"));
            }
        }

        // Prevent unbounded growth of incomplete fragmented messages.
        if self.unreliable_in_progress.len() > 64 {
            let cutoff = self.highest_seen_msg_num - 32;
            self.unreliable_in_progress.retain(|&k, _| k >= cutoff);
        }

        Ok(decoded)
    }
}

/// Multi-peer Valve GameNetworkingSockets v5 UDP session manager.
pub struct GnsServer {
    pub server_steam_id: u64,
    challenge_secret: u64,
    next_server_conn_id: u32,
    sessions: HashMap<SocketAddr, GnsPeerSession>,
}

impl GnsServer {
    pub fn new(server_steam_id: u64) -> Self {
        let valid_sid = if server_steam_id != 0 {
            server_steam_id
        } else {
            // Valid anonymous gameserver SteamID (Universe=1, Type=4 AnonGameServer, Instance=0).
            0x0140_0000_0000_8827
        };
        Self {
            server_steam_id: valid_sid,
            challenge_secret: 0x517c_c1b7_2722_0a95,
            next_server_conn_id: 0x0001_1001,
            sessions: HashMap::new(),
        }
    }

    pub fn has_peer(&self, peer: SocketAddr) -> bool {
        self.sessions.contains_key(&peer)
    }

    pub fn remove_peer(&mut self, peer: SocketAddr) {
        self.sessions.remove(&peer);
    }

    pub fn peer_steam_id(&self, peer: SocketAddr) -> Option<u64> {
        self.sessions.get(&peer).map(|s| s.client_steam_id)
    }

    /// Returns true if `raw` should be routed through GNS v5 rather than raw UE 4.5 UDP.
    pub fn is_gns_packet(&self, peer: SocketAddr, raw: &[u8]) -> bool {
        if raw.is_empty() {
            return false;
        }
        let b0 = raw[0];
        if self.sessions.contains_key(&peer) {
            return (b0 & DATA_FLAG_BIT) != 0
                || matches!(
                    b0,
                    MSG_CHALLENGE_REQUEST
                        | MSG_CONNECT_REQUEST
                        | MSG_CONNECTION_CLOSED
                        | MSG_NO_CONNECTION
                );
        }
        // Unconnected peer: sniff GNS handshake lead bytes.
        if b0 == MSG_CHALLENGE_REQUEST && raw.len() >= GNS_MIN_PADDED_PACKET_SIZE {
            let msg_len = u16::from_le_bytes([raw[1], raw[2]]) as usize;
            return msg_len > 0 && msg_len + 3 <= raw.len();
        }
        if b0 == MSG_CONNECT_REQUEST && raw.len() >= 16 {
            return true;
        }
        if matches!(b0, MSG_CONNECTION_CLOSED | MSG_NO_CONNECTION) && raw.len() >= 6 {
            return true;
        }
        false
    }

    /// Processes one incoming GNS v5 UDP datagram from `peer`.
    pub fn on_datagram(
        &mut self,
        peer: SocketAddr,
        raw: &[u8],
        now_secs: f64,
        trace: &Option<Arc<NetTraceWriter>>,
    ) -> Result<GnsDatagramOutcome, String> {
        let mut out = GnsDatagramOutcome::default();
        if raw.is_empty() {
            return Ok(out);
        }
        let lead = raw[0];
        if (lead & DATA_FLAG_BIT) != 0 {
            let Some(sess) = self.sessions.get_mut(&peer) else {
                return Ok(out);
            };
            match sess.receive_data_packet(raw, now_secs) {
                Ok((payloads, need_ack)) => {
                    if let Some(tr) = trace {
                        tr.record(
                            &NetTraceRecord::new(now_secs, TraceDir::In, "gns_data")
                                .with_peer(peer)
                                .with_bytes(raw.len())
                                .with_detail(format!(
                                    "seq={} payloads={} need_ack={need_ack}",
                                    sess.last_recv_seq,
                                    payloads.len()
                                )),
                        );
                    }
                    out.payloads = payloads;
                    if need_ack && let Some(ack_pkt) = sess.build_ack_only_packet(now_secs) {
                        out.wire_replies.push((peer, ack_pkt));
                    }
                }
                Err(e) => {
                    if let Some(tr) = trace {
                        tr.record(
                            &NetTraceRecord::new(now_secs, TraceDir::In, "gns_error")
                                .with_peer(peer)
                                .with_bytes(raw.len())
                                .with_error(e.clone()),
                        );
                    }
                }
            }
            return Ok(out);
        }

        match lead {
            MSG_CHALLENGE_REQUEST => {
                if raw.len() < GNS_MIN_PADDED_PACKET_SIZE {
                    return Err("GNS ChallengeRequest under 512 bytes".into());
                }
                let msg_len = u16::from_le_bytes([raw[1], raw[2]]) as usize;
                if msg_len == 0 || 3 + msg_len > raw.len() {
                    return Err(format!("GNS ChallengeRequest bad length {msg_len}"));
                }
                let req = parse_challenge_request(&raw[3..3 + msg_len])?;
                if req.connection_id == 0 {
                    return Err("GNS ChallengeRequest missing connection_id".into());
                }
                // If already connected with the same client_connection_id, re-send ConnectOK.
                if let Some(sess) = self.sessions.get(&peer)
                    && sess.client_conn_id == req.connection_id
                {
                    out.wire_replies.push((peer, sess.connect_ok_pkt.clone()));
                    return Ok(out);
                }
                let challenge = self.generate_challenge(peer, now_secs);
                let reply = encode_challenge_reply(
                    req.connection_id,
                    challenge,
                    req.my_timestamp,
                    GNS_PROTOCOL_VERSION,
                );
                if let Some(tr) = trace {
                    tr.record(
                        &NetTraceRecord::new(now_secs, TraceDir::In, "gns_handshake")
                            .with_peer(peer)
                            .with_name("ChallengeRequest")
                            .with_bytes(raw.len())
                            .with_detail(format!(
                                "conn_id=0x{:08x} proto={} ts={}",
                                req.connection_id, req.protocol_version, req.my_timestamp
                            )),
                    );
                    tr.record(
                        &NetTraceRecord::new(now_secs, TraceDir::Out, "gns_handshake")
                            .with_peer(peer)
                            .with_name("ChallengeReply")
                            .with_bytes(reply.len())
                            .with_detail(format!(
                                "conn_id=0x{:08x} challenge=0x{challenge:016x} proto={GNS_PROTOCOL_VERSION}",
                                req.connection_id
                            )),
                    );
                }
                out.wire_replies.push((peer, reply));
            }
            MSG_CONNECT_REQUEST => {
                let req = parse_connect_request(&raw[1..])?;
                if req.client_connection_id == 0 {
                    return Err("GNS ConnectRequest missing client_connection_id".into());
                }
                // Re-send ConnectOK if already established for this connection ID.
                if let Some(sess) = self.sessions.get(&peer)
                    && sess.client_conn_id == req.client_connection_id
                {
                    out.wire_replies.push((peer, sess.connect_ok_pkt.clone()));
                    return Ok(out);
                }

                let server_conn_id = self.alloc_server_conn_id();
                let plaintext_mode = req.crypt_info_bytes.is_empty();
                let (recv_key_bytes, send_key_bytes, recv_iv, send_iv, connect_ok, app_id, is_snp) =
                    if plaintext_mode {
                        // Wildcard's ARK v361.7 `GameNetworkingSockets.dll` strips crypto and
                        // sends empty `cert` and `crypt` fields in `ConnectRequest`.
                        let ok = encode_connect_ok_plaintext(
                            req.client_connection_id,
                            server_conn_id,
                            self.server_steam_id,
                            req.my_timestamp,
                            0,
                            GNS_PROTOCOL_VERSION,
                        );
                        ([0u8; 32], [0u8; 32], [0u8; 16], [0u8; 16], ok, ARK_STEAM_APP_ID, true)
                    } else {
                        let client_cert_info = parse_cert_fields(&req.cert_bytes)?;
                        let client_crypt = parse_crypt_info(&req.crypt_info_bytes)?;
                        if client_crypt.key_data.len() != 32 {
                            return Err(format!(
                                "GNS client X25519 key len {} != 32",
                                client_crypt.key_data.len()
                            ));
                        }
                        let app_id = if client_cert_info.app_id != 0 {
                            client_cert_info.app_id
                        } else {
                            ARK_STEAM_APP_ID
                        };
                        let server_cert_bytes = encode_server_cert(
                            self.server_steam_id,
                            app_id,
                            &SERVER_UNSIGNED_ED25519_PUB,
                        );
                        let seed_input = [
                            &self.challenge_secret.to_le_bytes()[..],
                            &server_conn_id.to_le_bytes()[..],
                            &req.client_connection_id.to_le_bytes()[..],
                            &now_secs.to_bits().to_le_bytes()[..],
                        ]
                        .concat();
                        let server_priv = sha256(&seed_input);
                        let server_pub = x25519_public(server_priv);
                        let nonce_hash = sha256(&[&server_priv[..], b"gns-nonce"].concat());
                        let server_nonce = u64::from_le_bytes(nonce_hash[..8].try_into().unwrap());
                        let server_crypt_info_bytes =
                            encode_session_crypt_info(&server_pub, server_nonce, true);
                        let mut client_pub = [0u8; 32];
                        client_pub.copy_from_slice(&client_crypt.key_data);

                        let (rk, sk, riv, siv) = derive_gns_v5_server_keys(
                            server_priv,
                            client_pub,
                            server_nonce,
                            client_crypt.nonce,
                            req.client_connection_id,
                            server_conn_id,
                            &server_cert_bytes,
                            &req.cert_bytes,
                            &server_crypt_info_bytes,
                            &req.crypt_info_bytes,
                        );
                        let ok = encode_connect_ok(
                            req.client_connection_id,
                            server_conn_id,
                            self.server_steam_id,
                            req.my_timestamp,
                            0,
                            &server_cert_bytes,
                            &server_crypt_info_bytes,
                            GNS_PROTOCOL_VERSION,
                        );
                        (rk, sk, riv, siv, ok, app_id, client_crypt.is_snp)
                    };

                if let Some(tr) = trace {
                    tr.record(
                        &NetTraceRecord::new(now_secs, TraceDir::In, "gns_handshake")
                            .with_peer(peer)
                            .with_name("ConnectRequest")
                            .with_bytes(raw.len())
                            .with_detail(format!(
                                "client_conn=0x{:08x} steam_id={} app_id={} proto={} is_snp={} plaintext={plaintext_mode}",
                                req.client_connection_id,
                                req.client_steam_id,
                                app_id,
                                req.protocol_version,
                                is_snp
                            )),
                    );
                    tr.record(
                        &NetTraceRecord::new(now_secs, TraceDir::Out, "gns_handshake")
                            .with_peer(peer)
                            .with_name("ConnectOK")
                            .with_bytes(connect_ok.len())
                            .with_detail(format!(
                                "client_conn=0x{:08x} server_conn=0x{server_conn_id:08x} server_sid={} plaintext={plaintext_mode}",
                                req.client_connection_id, self.server_steam_id
                            )),
                    );
                }

                let sess = GnsPeerSession {
                    client_conn_id: req.client_connection_id,
                    server_conn_id,
                    client_steam_id: req.client_steam_id,
                    plaintext_mode,
                    recv_key: Aes256Key::new(&recv_key_bytes),
                    send_key: Aes256Key::new(&send_key_bytes),
                    recv_iv,
                    send_iv,
                    last_recv_seq: 0,
                    next_send_seq: 0,
                    next_msg_num: 0,
                    highest_seen_msg_num: 0,
                    unreliable_in_progress: HashMap::new(),
                    ack_dirty: false,
                    last_ack_sent_secs: now_secs,
                    connect_ok_pkt: connect_ok.clone(),
                };
                self.sessions.insert(peer, sess);
                out.wire_replies.push((peer, connect_ok));
            }
            MSG_CONNECTION_CLOSED => {
                let body = if raw.len() >= GNS_MIN_PADDED_PACKET_SIZE {
                    let l = u16::from_le_bytes([raw[1], raw[2]]) as usize;
                    &raw[3..(3 + l).min(raw.len())]
                } else {
                    &raw[1..]
                };
                let (to_id, from_id, reason, debug) = parse_connection_closed(body);
                if let Some(tr) = trace {
                    tr.record(
                        &NetTraceRecord::new(now_secs, TraceDir::In, "gns_handshake")
                            .with_peer(peer)
                            .with_name("ConnectionClosed")
                            .with_bytes(raw.len())
                            .with_detail(format!(
                                "to=0x{to_id:08x} from=0x{from_id:08x} reason={reason} debug={debug:?}"
                            )),
                    );
                }
                if to_id != 0 || from_id != 0 {
                    out.wire_replies
                        .push((peer, encode_no_connection(to_id, from_id)));
                }
                self.sessions.remove(&peer);
                out.closed = true;
            }
            MSG_NO_CONNECTION => {
                if let Some(tr) = trace {
                    tr.record(
                        &NetTraceRecord::new(now_secs, TraceDir::In, "gns_handshake")
                            .with_peer(peer)
                            .with_name("NoConnection")
                            .with_bytes(raw.len()),
                    );
                }
                self.sessions.remove(&peer);
                out.closed = true;
            }
            _ => {}
        }
        Ok(out)
    }

    /// Wraps one outgoing plaintext UE 4.5 packet for `peer` if `peer` is a GNS session;
    /// otherwise returns the raw packet unchanged.
    pub fn wrap_outgoing(&mut self, peer: SocketAddr, ue_pkt: Vec<u8>, now_secs: f64) -> Vec<Vec<u8>> {
        if let Some(sess) = self.sessions.get_mut(&peer) {
            sess.wrap_ue_payload(&ue_pkt, now_secs)
        } else {
            vec![ue_pkt]
        }
    }

    /// Flushes standalone SNP ACK packets for GNS peers that have received packets recently
    /// without any outbound UE 4.5 traffic.
    pub fn flush_pending_acks(&mut self, now_secs: f64) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut out = Vec::new();
        for (&peer, sess) in &mut self.sessions {
            if sess.ack_dirty
                && (now_secs - sess.last_ack_sent_secs) >= 0.05
                && let Some(pkt) = sess.build_ack_only_packet(now_secs)
            {
                out.push((peer, pkt));
            }
        }
        out
    }

    fn alloc_server_conn_id(&mut self) -> u32 {
        let mut id = self.next_server_conn_id;
        if (id & 0xffff) == 0 {
            id |= 1;
        }
        self.next_server_conn_id = id.wrapping_add(1);
        id
    }

    fn generate_challenge(&self, peer: SocketAddr, now_secs: f64) -> u64 {
        let t = ((now_secs * 1_000_000.0) as u64 >> 20) as u16;
        let ip_u32 = match peer.ip() {
            IpAddr::V4(v4) => u32::from(v4),
            IpAddr::V6(_) => 0x7f00_0001,
        };
        let mut buf = [0u8; 16];
        buf[..8].copy_from_slice(&self.challenge_secret.to_le_bytes());
        buf[8..12].copy_from_slice(&u32::from(t).to_le_bytes());
        buf[12..16].copy_from_slice(&ip_u32.to_le_bytes());
        let h = sha256(&buf);
        let hi = u64::from_le_bytes(h[..8].try_into().unwrap());
        (hi & 0xffff_ffff_ffff_0000) | u64::from(t)
    }
}

/// Exact Valve GameNetworkingSockets v5 HKDF-SHA256 key derivation (`BRecvCryptoHandshake`, server side).
#[allow(clippy::too_many_arguments)]
pub fn derive_gns_v5_server_keys(
    server_priv: [u8; 32],
    client_pub: [u8; 32],
    server_nonce: u64,
    client_nonce: u64,
    client_conn_id: u32,
    server_conn_id: u32,
    server_cert_bytes: &[u8],
    client_cert_bytes: &[u8],
    server_crypt_info_bytes: &[u8],
    client_crypt_info_bytes: &[u8],
) -> ([u8; 32], [u8; 32], [u8; 16], [u8; 16]) {
    let raw_shared = x25519(server_priv, client_pub);
    let premaster = sha256(&raw_shared);

    // salt = [server_nonce, client_nonce] (both sides after bServer swap).
    let mut salt = [0u8; 16];
    salt[..8].copy_from_slice(&server_nonce.to_le_bytes());
    salt[8..16].copy_from_slice(&client_nonce.to_le_bytes());
    let prk = hmac_sha256(&premaster, &salt);

    // Context = [client_conn_id, server_conn_id] || "Steam datagram" ||
    //           server_cert || client_cert || server_info || client_info
    let mut ctx = Vec::with_capacity(
        8 + 14
            + server_cert_bytes.len()
            + client_cert_bytes.len()
            + server_crypt_info_bytes.len()
            + client_crypt_info_bytes.len(),
    );
    ctx.extend_from_slice(&client_conn_id.to_le_bytes());
    ctx.extend_from_slice(&server_conn_id.to_le_bytes());
    ctx.extend_from_slice(b"Steam datagram");
    ctx.extend_from_slice(server_cert_bytes);
    ctx.extend_from_slice(client_cert_bytes);
    ctx.extend_from_slice(server_crypt_info_bytes);
    ctx.extend_from_slice(client_crypt_info_bytes);

    let mut expand_buf = Vec::with_capacity(32 + ctx.len() + 1);
    let mut blocks = [[0u8; 32]; 4];
    for idx in 0..4 {
        expand_buf.clear();
        if idx > 0 {
            expand_buf.extend_from_slice(&blocks[idx - 1]);
        }
        expand_buf.extend_from_slice(&ctx);
        expand_buf.push((idx + 1) as u8);
        blocks[idx] = hmac_sha256(&prk, &expand_buf);
    }

    // Server expand order (swapped vs client):
    // 0 -> recv_key (client's send_key), 1 -> send_key (client's recv_key),
    // 2 -> recv_iv  (client's send_iv),  3 -> send_iv  (client's recv_iv).
    let mut recv_iv = [0u8; 16];
    let mut send_iv = [0u8; 16];
    recv_iv.copy_from_slice(&blocks[2][..16]);
    send_iv.copy_from_slice(&blocks[3][..16]);
    (blocks[0], blocks[1], recv_iv, send_iv)
}

// ---------------------------------------------------------------------------
// SNP frame helpers
// ---------------------------------------------------------------------------

fn push_snp_ack(out: &mut Vec<u8>, latest_recv_seq: u16) {
    out.push(0x90); // ACK, 16-bit seqnum, 0 explicit blocks
    out.extend_from_slice(&latest_recv_seq.to_le_bytes());
    out.extend_from_slice(&0xffffu16.to_le_bytes()); // delay unknown
}

fn read_u16_le(buf: &[u8], pos: &mut usize) -> Result<u16, String> {
    if *pos + 2 > buf.len() {
        return Err("SNP u16 overrun".into());
    }
    let v = u16::from_le_bytes([buf[*pos], buf[*pos + 1]]);
    *pos += 2;
    Ok(v)
}

fn read_u32_le(buf: &[u8], pos: &mut usize) -> Result<u32, String> {
    if *pos + 4 > buf.len() {
        return Err("SNP u32 overrun".into());
    }
    let v = u32::from_le_bytes([buf[*pos], buf[*pos + 1], buf[*pos + 2], buf[*pos + 3]]);
    *pos += 4;
    Ok(v)
}

fn read_snp_segment_size(frame_type: u8, buf: &[u8], pos: &mut usize) -> Result<usize, String> {
    let size_flags = (frame_type & 7) as usize;
    if size_flags <= 4 {
        if *pos >= buf.len() {
            return Err("SNP segment size lower byte overrun".into());
        }
        let lower = buf[*pos] as usize;
        *pos += 1;
        let len = (size_flags << 8) + lower;
        if *pos + len > buf.len() {
            return Err(format!("SNP segment data overrun ({len} bytes)"));
        }
        Ok(len)
    } else if size_flags == 7 {
        Ok(buf.len() - *pos)
    } else {
        Err(format!("invalid SNP frame lead byte 0x{frame_type:02x} (size bits)"))
    }
}

fn nearest_i16(lower: i16, reference: i64) -> i64 {
    let diff = lower.wrapping_sub(reference as i16);
    reference + i64::from(diff)
}

fn nearest_i32(lower: i32, reference: i64) -> i64 {
    let diff = lower.wrapping_sub(reference as i32);
    reference + i64::from(diff)
}

// ---------------------------------------------------------------------------
// Minimal Protobuf Encoder / Decoder for GNS v5 UDP Handshake Messages
// ---------------------------------------------------------------------------

fn pb_write_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut b = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn pb_read_varint(buf: &[u8], mut pos: usize) -> Result<(u64, usize), String> {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        if pos >= buf.len() || shift >= 64 {
            return Err("protobuf varint overrun".into());
        }
        let b = buf[pos];
        pos += 1;
        val |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            return Ok((val, pos));
        }
        shift += 7;
    }
}

fn pb_write_fixed32(out: &mut Vec<u8>, field: u32, v: u32) {
    pb_write_varint(out, u64::from((field << 3) | 5));
    out.extend_from_slice(&v.to_le_bytes());
}

fn pb_write_fixed64(out: &mut Vec<u8>, field: u32, v: u64) {
    pb_write_varint(out, u64::from((field << 3) | 1));
    out.extend_from_slice(&v.to_le_bytes());
}

fn pb_write_uint(out: &mut Vec<u8>, field: u32, v: u64) {
    pb_write_varint(out, u64::from(field << 3));
    pb_write_varint(out, v);
}

fn pb_write_bytes(out: &mut Vec<u8>, field: u32, data: &[u8]) {
    pb_write_varint(out, u64::from((field << 3) | 2));
    pb_write_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

enum PbVal<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32(u32),
}

fn pb_iter<'a>(buf: &'a [u8]) -> Result<Vec<(u32, PbVal<'a>)>, String> {
    let mut pos = 0usize;
    let mut fields = Vec::new();
    while pos < buf.len() {
        let (tag, next) = pb_read_varint(buf, pos)?;
        pos = next;
        let field = (tag >> 3) as u32;
        let wire = (tag & 7) as u8;
        let val = match wire {
            0 => {
                let (v, n) = pb_read_varint(buf, pos)?;
                pos = n;
                PbVal::Varint(v)
            }
            1 => {
                if pos + 8 > buf.len() {
                    return Err("protobuf fixed64 overrun".into());
                }
                let v = u64::from_le_bytes(buf[pos..pos + 8].try_into().unwrap());
                pos += 8;
                PbVal::Fixed64(v)
            }
            2 => {
                let (l, n) = pb_read_varint(buf, pos)?;
                let l = l as usize;
                if n + l > buf.len() {
                    return Err("protobuf bytes overrun".into());
                }
                pos = n + l;
                PbVal::Bytes(&buf[n..n + l])
            }
            5 => {
                if pos + 4 > buf.len() {
                    return Err("protobuf fixed32 overrun".into());
                }
                let v = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
                pos += 4;
                PbVal::Fixed32(v)
            }
            other => return Err(format!("unsupported protobuf wire type {other}")),
        };
        fields.push((field, val));
    }
    Ok(fields)
}

struct ChallengeRequestMsg {
    connection_id: u32,
    my_timestamp: u64,
    protocol_version: u32,
}

fn parse_challenge_request(buf: &[u8]) -> Result<ChallengeRequestMsg, String> {
    let mut msg = ChallengeRequestMsg {
        connection_id: 0,
        my_timestamp: 0,
        protocol_version: 0,
    };
    for (f, v) in pb_iter(buf)? {
        match (f, v) {
            (1, PbVal::Fixed32(x)) => msg.connection_id = x,
            (3, PbVal::Fixed64(x)) => msg.my_timestamp = x,
            (4, PbVal::Varint(x)) => msg.protocol_version = x as u32,
            _ => {}
        }
    }
    Ok(msg)
}

fn encode_challenge_reply(
    connection_id: u32,
    challenge: u64,
    your_timestamp: u64,
    protocol_version: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    out.push(MSG_CHALLENGE_REPLY);
    pb_write_fixed32(&mut out, 1, connection_id);
    pb_write_fixed64(&mut out, 2, challenge);
    pb_write_fixed64(&mut out, 3, your_timestamp);
    pb_write_uint(&mut out, 4, u64::from(protocol_version));
    out
}

struct ConnectRequestMsg {
    client_connection_id: u32,
    client_steam_id: u64,
    my_timestamp: u64,
    protocol_version: u32,
    cert_bytes: Vec<u8>,
    crypt_info_bytes: Vec<u8>,
}

fn parse_connect_request(buf: &[u8]) -> Result<ConnectRequestMsg, String> {
    let mut msg = ConnectRequestMsg {
        client_connection_id: 0,
        client_steam_id: 0,
        my_timestamp: 0,
        protocol_version: 0,
        cert_bytes: Vec::new(),
        crypt_info_bytes: Vec::new(),
    };
    for (f, v) in pb_iter(buf)? {
        match (f, v) {
            (1, PbVal::Fixed32(x)) => msg.client_connection_id = x,
            (3, PbVal::Fixed64(x)) => msg.client_steam_id = x,
            (4, PbVal::Bytes(signed_cert)) => {
                for (cf, cv) in pb_iter(signed_cert)? {
                    if let (4, PbVal::Bytes(c)) = (cf, cv) {
                        msg.cert_bytes = c.to_vec();
                    }
                }
            }
            (5, PbVal::Fixed64(x)) => msg.my_timestamp = x,
            (7, PbVal::Bytes(signed_crypt)) => {
                for (cf, cv) in pb_iter(signed_crypt)? {
                    if let (1, PbVal::Bytes(info)) = (cf, cv) {
                        msg.crypt_info_bytes = info.to_vec();
                    }
                }
            }
            (8, PbVal::Varint(x)) => msg.protocol_version = x as u32,
            _ => {}
        }
    }
    Ok(msg)
}

struct CertFields {
    app_id: u32,
}

fn parse_cert_fields(buf: &[u8]) -> Result<CertFields, String> {
    let mut out = CertFields { app_id: 0 };
    for (f, v) in pb_iter(buf)? {
        if let (10, PbVal::Varint(x)) = (f, v) {
            out.app_id = x as u32;
        }
    }
    Ok(out)
}

struct SessionCryptInfo {
    key_data: Vec<u8>,
    nonce: u64,
    is_snp: bool,
}

fn parse_crypt_info(buf: &[u8]) -> Result<SessionCryptInfo, String> {
    let mut out = SessionCryptInfo {
        key_data: Vec::new(),
        nonce: 0,
        is_snp: false,
    };
    for (f, v) in pb_iter(buf)? {
        match (f, v) {
            (2, PbVal::Bytes(b)) => out.key_data = b.to_vec(),
            (3, PbVal::Fixed64(x)) => out.nonce = x,
            (4, PbVal::Varint(x)) => out.is_snp = x != 0,
            _ => {}
        }
    }
    Ok(out)
}

fn encode_server_cert(steam_id: u64, app_id: u32, ed25519_pub: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    pb_write_uint(&mut out, 1, 1); // EKeyType::ED25519
    pb_write_bytes(&mut out, 2, ed25519_pub);
    pb_write_fixed64(&mut out, 4, steam_id);
    pb_write_uint(&mut out, 10, u64::from(app_id));
    out
}

fn encode_session_crypt_info(x25519_pub: &[u8; 32], nonce: u64, is_snp: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(52);
    pb_write_uint(&mut out, 1, 1); // EKeyType::CURVE25519
    pb_write_bytes(&mut out, 2, x25519_pub);
    pb_write_fixed64(&mut out, 3, nonce);
    pb_write_uint(&mut out, 4, u64::from(is_snp));
    out
}

fn encode_connect_ok_plaintext(
    client_conn_id: u32,
    server_conn_id: u32,
    server_steam_id: u64,
    your_timestamp: u64,
    delay_time_usec: u32,
    protocol_version: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.push(MSG_CONNECT_OK);
    pb_write_fixed32(&mut out, 1, client_conn_id);
    pb_write_fixed64(&mut out, 2, server_steam_id);
    pb_write_fixed64(&mut out, 3, your_timestamp);
    pb_write_uint(&mut out, 4, u64::from(delay_time_usec));
    pb_write_fixed32(&mut out, 5, server_conn_id);
    pb_write_bytes(&mut out, 7, &[]);
    pb_write_bytes(&mut out, 8, &[]);
    pb_write_uint(&mut out, 9, u64::from(protocol_version));
    out
}

#[allow(clippy::too_many_arguments)]
fn encode_connect_ok(
    client_conn_id: u32,
    server_conn_id: u32,
    server_steam_id: u64,
    your_timestamp: u64,
    delay_time_usec: u32,
    server_cert_bytes: &[u8],
    server_crypt_info_bytes: &[u8],
    protocol_version: u32,
) -> Vec<u8> {
    let mut signed_cert = Vec::with_capacity(server_cert_bytes.len() + 4);
    pb_write_bytes(&mut signed_cert, 4, server_cert_bytes);

    let mut signed_crypt = Vec::with_capacity(server_crypt_info_bytes.len() + 70);
    pb_write_bytes(&mut signed_crypt, 1, server_crypt_info_bytes);
    pb_write_bytes(&mut signed_crypt, 2, &[0u8; 64]);

    let mut out = Vec::with_capacity(256);
    out.push(MSG_CONNECT_OK);
    pb_write_fixed32(&mut out, 1, client_conn_id);
    pb_write_fixed64(&mut out, 2, server_steam_id);
    pb_write_fixed64(&mut out, 3, your_timestamp);
    pb_write_uint(&mut out, 4, u64::from(delay_time_usec));
    pb_write_fixed32(&mut out, 5, server_conn_id);
    pb_write_bytes(&mut out, 7, &signed_crypt);
    pb_write_bytes(&mut out, 8, &signed_cert);
    pb_write_uint(&mut out, 9, u64::from(protocol_version));
    out
}

fn parse_connection_closed(buf: &[u8]) -> (u32, u32, u32, String) {
    let mut to_id = 0u32;
    let mut from_id = 0u32;
    let mut reason = 0u32;
    let mut debug = String::new();
    if let Ok(fields) = pb_iter(buf) {
        for (f, v) in fields {
            match (f, v) {
                (2, PbVal::Bytes(b)) => debug = String::from_utf8_lossy(b).into_owned(),
                (3, PbVal::Varint(x)) => reason = x as u32,
                (4, PbVal::Fixed32(x)) => to_id = x,
                (5, PbVal::Fixed32(x)) => from_id = x,
                _ => {}
            }
        }
    }
    (to_id, from_id, reason, debug)
}

fn encode_no_connection(from_conn_id: u32, to_conn_id: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.push(MSG_NO_CONNECTION);
    if from_conn_id != 0 {
        pb_write_fixed32(&mut out, 2, from_conn_id);
    }
    if to_conn_id != 0 {
        pb_write_fixed32(&mut out, 3, to_conn_id);
    }
    out
}

fn parse_udp_stats_flags(buf: &[u8]) -> u32 {
    if let Ok(fields) = pb_iter(buf) {
        for (f, v) in fields {
            if let (3, PbVal::Varint(x)) = (f, v) {
                return x as u32;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_shootergame_v361_challenge_request_and_completes_encrypted_roundtrip() {
        // Exact prefix captured from live ShooterGame.exe rig-2 on 2026-12-15.
        let mut req_pkt = vec![0u8; 512];
        let captured = [
            0x20u8, 0x10, 0x00, 0x0d, 0x10, 0x2f, 0xd0, 0xc9, 0x19, 0x14, 0xfe, 0x63, 0x80, 0x5b,
            0x02, 0x00, 0x00, 0x20, 0x05,
        ];
        req_pkt[..captured.len()].copy_from_slice(&captured);

        let peer: SocketAddr = "127.0.0.1:44386".parse().unwrap();
        let mut gns = GnsServer::new(90_299_072_616_937_475);
        assert!(gns.is_gns_packet(peer, &req_pkt));

        let r1 = gns.on_datagram(peer, &req_pkt, 1.0, &None).unwrap();
        assert_eq!(r1.wire_replies.len(), 1);
        let reply = &r1.wire_replies[0].1;
        assert_eq!(reply[0], MSG_CHALLENGE_REPLY);
        let fields = pb_iter(&reply[1..]).unwrap();
        let mut got_conn = 0u32;
        let mut got_challenge = 0u64;
        for (f, v) in fields {
            match (f, v) {
                (1, PbVal::Fixed32(x)) => got_conn = x,
                (2, PbVal::Fixed64(x)) => got_challenge = x,
                _ => {}
            }
        }
        assert_eq!(got_conn, 0xc9d0_2f10);
        assert_ne!(got_challenge, 0);

        // Simulate client ConnectRequest using its own X25519 keypair + unsigned cert.
        let client_priv = [0x42u8; 32];
        let client_pub = x25519_public(client_priv);
        let client_nonce = 0x1122_3344_5566_7788u64;
        let client_cert = encode_server_cert(76561198999000002, ARK_STEAM_APP_ID, &SERVER_UNSIGNED_ED25519_PUB);
        let client_crypt_info = encode_session_crypt_info(&client_pub, client_nonce, true);

        let mut signed_cert = Vec::new();
        pb_write_bytes(&mut signed_cert, 4, &client_cert);
        let mut signed_crypt = Vec::new();
        pb_write_bytes(&mut signed_crypt, 1, &client_crypt_info);
        pb_write_bytes(&mut signed_crypt, 2, &[0u8; 64]);

        let mut conn_req = vec![MSG_CONNECT_REQUEST];
        pb_write_fixed32(&mut conn_req, 1, got_conn);
        pb_write_fixed64(&mut conn_req, 2, got_challenge);
        pb_write_fixed64(&mut conn_req, 3, 76561198999000002);
        pb_write_bytes(&mut conn_req, 4, &signed_cert);
        pb_write_fixed64(&mut conn_req, 5, 123456);
        pb_write_bytes(&mut conn_req, 7, &signed_crypt);
        pb_write_uint(&mut conn_req, 8, u64::from(GNS_PROTOCOL_VERSION));

        let r2 = gns.on_datagram(peer, &conn_req, 1.1, &None).unwrap();
        assert_eq!(r2.wire_replies.len(), 1);
        let ok_pkt = &r2.wire_replies[0].1;
        assert_eq!(ok_pkt[0], MSG_CONNECT_OK);
        assert!(gns.has_peer(peer));

        // Parse ConnectOK on client side and verify client & server derive identical symmetric keys.
        let mut srv_conn = 0u32;
        let mut srv_cert = Vec::new();
        let mut srv_crypt_info = Vec::new();
        for (f, v) in pb_iter(&ok_pkt[1..]).unwrap() {
            match (f, v) {
                (5, PbVal::Fixed32(x)) => srv_conn = x,
                (7, PbVal::Bytes(sc)) => {
                    for (cf, cv) in pb_iter(sc).unwrap() {
                        if let (1, PbVal::Bytes(info)) = (cf, cv) {
                            srv_crypt_info = info.to_vec();
                        }
                    }
                }
                (8, PbVal::Bytes(sc)) => {
                    for (cf, cv) in pb_iter(sc).unwrap() {
                        if let (4, PbVal::Bytes(c)) = (cf, cv) {
                            srv_cert = c.to_vec();
                        }
                    }
                }
                _ => {}
            }
        }
        let srv_crypt = parse_crypt_info(&srv_crypt_info).unwrap();
        let mut srv_pub = [0u8; 32];
        srv_pub.copy_from_slice(&srv_crypt.key_data);

        // Client derives keys with exact same formula (client_send == server_recv, client_recv == server_send).
        let (cli_send_k, cli_recv_k, cli_send_iv, cli_recv_iv) = derive_gns_v5_server_keys(
            client_priv,
            srv_pub,
            srv_crypt.nonce,
            client_nonce,
            got_conn,
            srv_conn,
            &srv_cert,
            &client_cert,
            &srv_crypt_info,
            &client_crypt_info,
        );

        // Client encrypts an unreliable SNP message carrying a UE4 packet and sends to server.
        let ue_payload = b"HELLO_UE45_FROM_GNS_V5_CLIENT";
        let mut snp_plain = vec![0x27, 0x01, 0x00];
        snp_plain.extend_from_slice(ue_payload);
        let mut iv = cli_send_iv;
        iv[..8].copy_from_slice(&1u64.to_le_bytes());
        let enc = aes256_cbc_encrypt(&Aes256Key::new(&cli_send_k), &iv, &snp_plain);
        let mut wire_in = vec![DATA_FLAG_BIT];
        wire_in.extend_from_slice(&srv_conn.to_le_bytes());
        wire_in.extend_from_slice(&1u16.to_le_bytes());
        wire_in.extend_from_slice(&enc);

        let r3 = gns.on_datagram(peer, &wire_in, 1.2, &None).unwrap();
        assert_eq!(r3.payloads.len(), 1);
        assert_eq!(r3.payloads[0].as_slice(), ue_payload);

        // Server wraps an outgoing UE4 reply and client decrypts it.
        let ue_reply = b"WELCOME_FROM_RUST_ARK_SERVER";
        let wire_out = gns.wrap_outgoing(peer, ue_reply.to_vec(), 1.3);
        assert_eq!(wire_out.len(), 1);
        let pkt = &wire_out[0];
        assert_eq!(pkt[0], DATA_FLAG_BIT);
        assert_eq!(u32::from_le_bytes(pkt[1..5].try_into().unwrap()), got_conn);
        let seq = u16::from_le_bytes(pkt[5..7].try_into().unwrap());
        let mut riv = cli_recv_iv;
        riv[..8].copy_from_slice(&u64::from(seq).to_le_bytes());
        let dec = aes256_cbc_decrypt(&Aes256Key::new(&cli_recv_k), &riv, &pkt[7..]).unwrap();
        assert!(dec.ends_with(ue_reply));
    }

    #[test]
    fn wildcard_plaintext_gns_v5_handshake_and_snp_roundtrip_matches_live_shootergame() {
        // Exact 41-byte ConnectRequest captured from live ShooterGame.exe v361.7 (empty cert/crypt).
        let peer: SocketAddr = "38.81.233.222:44462".parse().unwrap();
        let mut gns = GnsServer::new(90100000000000001);

        let connect_req: [u8; 41] = [
            0x22, 0x0d, 0x8b, 0x7d, 0xf3, 0x17, 0x11, 0x0c, 0x00, 0xc8, 0xe7, 0x1e, 0x76, 0x1e,
            0x3a, 0x19, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x22, 0x00, 0x29, 0xbe,
            0x00, 0x54, 0xa7, 0x5b, 0x02, 0x00, 0x00, 0x30, 0x2f, 0x3a, 0x00, 0x40, 0x05,
        ];
        assert!(gns.is_gns_packet(peer, &connect_req));
        let r1 = gns.on_datagram(peer, &connect_req, 1.0, &None).unwrap();
        assert_eq!(r1.wire_replies.len(), 1);
        let ok = &r1.wire_replies[0].1;
        assert_eq!(ok[0], MSG_CONNECT_OK);
        assert!(gns.has_peer(peer));

        // Extract server_conn_id from ConnectOK and send a plaintext SNP unreliable frame.
        let mut srv_conn = 0u32;
        for (f, v) in pb_iter(&ok[1..]).unwrap() {
            if let (5, PbVal::Fixed32(x)) = (f, v) {
                srv_conn = x;
            }
        }
        assert_ne!(srv_conn, 0);

        let ue_pkt = b"ARK_PRECONNECT_OR_HELLO";
        let mut data_in = vec![DATA_FLAG_BIT];
        data_in.extend_from_slice(&srv_conn.to_le_bytes());
        data_in.extend_from_slice(&1u16.to_le_bytes());
        data_in.extend_from_slice(&[0x27, 0x01, 0x00]); // unreliable single segment
        data_in.extend_from_slice(ue_pkt);

        let r2 = gns.on_datagram(peer, &data_in, 1.1, &None).unwrap();
        assert_eq!(r2.payloads.len(), 1);
        assert_eq!(r2.payloads[0].as_slice(), ue_pkt);

        // Outgoing UE4 reply must be plaintext SNP wrapped with client_conn_id=0x17f37d8b.
        let out = gns.wrap_outgoing(peer, b"NMT_CHALLENGE".to_vec(), 1.2);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0][0], DATA_FLAG_BIT);
        assert_eq!(u32::from_le_bytes(out[0][1..5].try_into().unwrap()), 0x17f3_7d8b);
        assert!(out[0].ends_with(b"NMT_CHALLENGE"));
    }
}

//! Valve open-source `GameNetworkingSockets` (GNS) UDP protocol v5 transport server.
//!
//! ARK: Survival Evolved (`USteamNetDriver` -> `FSocketSteamOpenSource` -> `GameNetworkingSockets.dll`)
//! wraps UE 4.5 `UNetConnection` datagrams inside Valve's open-source GNS v5 UDP transport by
//! default (`k_nCurrentProtocolVersion = 5`, circa 2018-2019). Implementing this transport
//! natively on the game UDP socket (auto-detected alongside raw UE4 UDP) allows unmodified
//! `ShooterGame.exe` clients to connect directly with `open <ip>:<port>` without `-nosteam`.
//!
//! Wire protocol summary (verified against `GameNetworkingSockets.dll` embedded descriptors and
//! Valve's open-source GNS v5):
//! - `0x20` `CMsgSteamSockets_UDP_ChallengeRequest` (padded to >=512B) -> `0x21` `ChallengeReply`
//! - `0x22` `CMsgSteamSockets_UDP_ConnectRequest` (X25519 pubkey + nonce + cert) -> `0x23` `ConnectOK`
//! - Key derivation: X25519 shared secret -> HKDF-SHA256 (`salt = [client_nonce, server_nonce]`,
//!   `info = [client_cid, server_cid, "Steam datagram", server_cert, client_cert, server_crypt, client_crypt]`)
//!   -> 32B AES-256-CBC keys + 16B base IVs (`iv[0..8] = pkt_seq_num.to_le_bytes()`).
//! - Data packets (`flags & 0x80 != 0`): 7B `UDPDataMsgHdr`, optional inline `UDP_Stats` blob
//!   (`flags & 0x01`), then AES-256-CBC (PKCS#7) ciphertext carrying SNP frames (unreliable,
//!   reliable stream, stop-waiting, ack).

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;

pub const GNS_PROTOCOL_VERSION: u32 = 5;
pub const GNS_MSG_CHALLENGE_REQUEST: u8 = 32; // 0x20
pub const GNS_MSG_CHALLENGE_REPLY: u8 = 33; // 0x21
pub const GNS_MSG_CONNECT_REQUEST: u8 = 34; // 0x22
pub const GNS_MSG_CONNECT_OK: u8 = 35; // 0x23
pub const GNS_MSG_CONNECTION_CLOSED: u8 = 36; // 0x24
pub const GNS_MSG_NO_CONNECTION: u8 = 37; // 0x25
pub const GNS_MSG_STATS: u8 = 38; // 0x26

/// Valid Ed25519 public key (basepoint encoding) used for ephemeral unsigned server certs.
const UNSIGNED_ED25519_PUBKEY: [u8; 32] = [
    0x58, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66,
    0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66,
];

/// Default anonymous Steam game server SteamID (`Universe=1, Type=AnonGameServer(4), Account=1`).
const DEFAULT_SERVER_STEAM_ID: u64 = 0x0140_0000_0000_0001;
const ARK_APP_ID: u32 = 346_110;
const MAX_SNP_UNRELIABLE_SEGMENT: usize = 1150;

/// Diagnostic event emitted by [`GnsServer`] for `--net-trace`.
#[derive(Clone, Debug)]
pub struct GnsTraceEvent {
    pub kind: &'static str,
    pub peer: SocketAddr,
    pub detail: String,
}

/// Output of processing one incoming GNS UDP datagram.
#[derive(Default, Debug)]
pub struct GnsPacketOutput {
    /// Raw UDP datagrams to send back to `peer` immediately (handshake replies, acks, etc.).
    pub wire_replies: Vec<Vec<u8>>,
    /// Decrypted inner application messages (UE 4.5 `UNetConnection` packets) delivered to the server.
    pub payloads: Vec<Vec<u8>>,
    /// Trace records for diagnostics.
    pub traces: Vec<GnsTraceEvent>,
}

/// Server-side GNS v5 session manager multiplexed over the game UDP socket.
pub struct GnsServer {
    peers: HashMap<SocketAddr, GnsPeer>,
    next_server_cid: u32,
    nonce_counter: u64,
    server_steam_id: u64,
}

struct GnsPeer {
    client_cid: u32,
    server_cid: u32,
    challenge: u64,
    connected: bool,
    /// `false` for ARK's stock `GameNetworkingSockets.dll` build (empty `cert`/`crypt` ->
    /// plaintext SNP frames); `true` for standard encrypted Valve GNS v5 (AES-256-CBC).
    encrypted: bool,
    send_key: [u8; 32],
    recv_key: [u8; 32],
    send_iv: [u8; 16],
    recv_iv: [u8; 16],
    tx_seq: u64,
    tx_msg_num: u32,
    rx_max_seq: u64,
    last_rx_time: f64,
    needs_ack: bool,
    pending_e2e_ack: Option<u16>,
    /// Reassembly for fragmented unreliable messages: `msg_num -> (fragments, total_len_if_known)`.
    unreliable_reasm: HashMap<u64, UnreliableReasm>,
    rx_highest_msg_num: i64,
    /// Contiguous reliable byte stream starting at 1-based `reliable_stream_pos`.
    reliable_stream_pos: i64,
    reliable_buf: BTreeMap<i64, u8>,
}

#[derive(Default)]
struct UnreliableReasm {
    chunks: BTreeMap<usize, Vec<u8>>,
    total_len: Option<usize>,
}

impl Default for GnsServer {
    fn default() -> Self {
        Self::new()
    }
}

impl GnsServer {
    pub fn new() -> Self {
        Self {
            peers: HashMap::new(),
            next_server_cid: 0x51A0_0001,
            nonce_counter: 0x4F50_454E_4152_4B01,
            server_steam_id: DEFAULT_SERVER_STEAM_ID,
        }
    }

    /// Returns `true` if `peer` already has an active GNS session or `raw` starts a GNS handshake.
    pub fn should_handle(&self, peer: SocketAddr, raw: &[u8]) -> bool {
        if raw.is_empty() {
            return false;
        }
        if self.peers.contains_key(&peer) {
            // Once a peer speaks GNS on this tuple, all traffic from that tuple is GNS unless
            // a fresh 156-byte ARK raw preconnect arrives.
            if crate::packet::parse_ark_preconnect(raw).is_some() {
                return false;
            }
            return true;
        }
        // Unregistered peer: detect Valve GNS UDP ChallengeRequest (0x20, padded to >=512B)
        // or ConnectRequest (0x22) / ConnectionClosed (0x24) / NoConnection (0x25).
        match raw[0] {
            GNS_MSG_CHALLENGE_REQUEST => raw.len() >= 512,
            GNS_MSG_CONNECT_REQUEST => raw.len() >= 16,
            _ => false,
        }
    }

    /// Returns `true` when `peer` has completed the GNS crypto handshake and requires encryption.
    pub fn is_connected(&self, peer: SocketAddr) -> bool {
        self.peers.get(&peer).is_some_and(|p| p.connected)
    }

    /// Removes any GNS session state for `peer`.
    pub fn remove_peer(&mut self, peer: SocketAddr) {
        self.peers.remove(&peer);
    }

    /// Processes one incoming GNS UDP datagram from `peer`.
    pub fn on_udp_packet(&mut self, peer: SocketAddr, raw: &[u8], now_secs: f64) -> GnsPacketOutput {
        let mut out = GnsPacketOutput::default();
        if raw.is_empty() {
            return out;
        }
        let lead = raw[0];
        if (lead & 0x80) != 0 {
            self.handle_data(peer, raw, now_secs, &mut out);
            return out;
        }
        match lead {
            GNS_MSG_CHALLENGE_REQUEST => self.handle_challenge_request(peer, &raw[1..], now_secs, &mut out),
            GNS_MSG_CONNECT_REQUEST => self.handle_connect_request(peer, &raw[1..], now_secs, &mut out),
            GNS_MSG_CONNECTION_CLOSED => {
                out.traces.push(GnsTraceEvent {
                    kind: "gns_closed",
                    peer,
                    detail: format!("len={}", raw.len()),
                });
                if let Some(p) = self.peers.remove(&peer) {
                    out.wire_replies.push(build_no_connection(p.server_cid, p.client_cid));
                }
            }
            GNS_MSG_NO_CONNECTION => {
                out.traces.push(GnsTraceEvent {
                    kind: "gns_no_conn",
                    peer,
                    detail: format!("len={}", raw.len()),
                });
                self.peers.remove(&peer);
            }
            GNS_MSG_STATS => {
                self.handle_standalone_stats(peer, &raw[1..], now_secs, &mut out);
            }
            other => {
                out.traces.push(GnsTraceEvent {
                    kind: "gns_unknown",
                    peer,
                    detail: format!("lead=0x{other:02x} len={}", raw.len()),
                });
            }
        }
        out
    }

    /// Wraps an outbound UE 4.5 `UNetConnection` packet into one or more encrypted GNS v5 data
    /// datagrams ready for `UdpSocket::send_to`.
    pub fn wrap_outgoing(&mut self, peer: SocketAddr, ue4_payload: &[u8], _now_secs: f64) -> Vec<Vec<u8>> {
        let Some(p) = self.peers.get_mut(&peer) else {
            return Vec::new();
        };
        if !p.connected {
            return Vec::new();
        }
        p.tx_msg_num = p.tx_msg_num.wrapping_add(1).max(1);
        let msg_num = p.tx_msg_num;

        let mut datagrams = Vec::new();
        let mut offset = 0usize;
        let total = ue4_payload.len();
        loop {
            let chunk_len = (total - offset).min(MAX_SNP_UNRELIABLE_SEGMENT);
            let is_last = offset + chunk_len >= total;
            let mut snp = Vec::with_capacity(chunk_len + 24);
            // Piggyback an SNP Ack frame so client's SNP window advances cleanly.
            if p.rx_max_seq > 0 {
                write_snp_ack(&mut snp, p.rx_max_seq as u16);
                p.needs_ack = false;
            }
            // Unreliable segment frame:
            //   top 2 bits = 00 (unreliable)
            //   bit 5 (0x20) = is_last_segment
            //   bit 4 (0x10) = 32-bit absolute msg_num
            //   bit 3 (0x08) = has offset varint (when offset > 0)
            //   bits 0..2 = 0x07 (segment extends to end of decrypted payload)
            let mut lead = 0x10u8 | 0x07u8;
            if is_last {
                lead |= 0x20;
            }
            if offset > 0 {
                lead |= 0x08;
            }
            snp.push(lead);
            snp.extend_from_slice(&msg_num.to_le_bytes());
            if offset > 0 {
                pb_write_varint(&mut snp, offset as u64);
            }
            snp.extend_from_slice(&ue4_payload[offset..offset + chunk_len]);

            let pkt = p.encrypt_snp_packet(&snp);
            datagrams.push(pkt);

            offset += chunk_len;
            if is_last {
                break;
            }
        }
        datagrams
    }

    /// Flushes pending SNP/E2E ACKs for quiet connections so the client never stalls waiting for
    /// transport-level acknowledgments.
    pub fn tick(&mut self, now_secs: f64) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut out = Vec::new();
        for (&addr, p) in &mut self.peers {
            if !p.connected {
                continue;
            }
            let due_ack = p.needs_ack && (now_secs - p.last_rx_time) >= 0.015;
            if due_ack || p.pending_e2e_ack.is_some() {
                let mut snp = Vec::with_capacity(8);
                if p.rx_max_seq > 0 {
                    write_snp_ack(&mut snp, p.rx_max_seq as u16);
                }
                p.needs_ack = false;
                if !snp.is_empty() || p.pending_e2e_ack.is_some() {
                    if snp.is_empty() {
                        // Stop-waiting no-op is invalid when seq==1, send stats standalone instead.
                        if let Some(ack_seq) = p.pending_e2e_ack.take() {
                            out.push((addr, build_standalone_stats_ack(p.client_cid, p.server_cid, ack_seq)));
                        }
                    } else {
                        out.push((addr, p.encrypt_snp_packet(&snp)));
                    }
                }
            }
        }
        out
    }

    fn alloc_server_cid(&mut self) -> u32 {
        let cid = self.next_server_cid;
        self.next_server_cid = self.next_server_cid.wrapping_add(1).max(1);
        cid
    }

    fn next_nonce(&mut self, salt: u64) -> u64 {
        self.nonce_counter = self.nonce_counter.wrapping_add(0x9E37_79B9_7F4A_7C15);
        self.nonce_counter ^ salt.rotate_left(17)
    }

    fn handle_challenge_request(
        &mut self,
        peer: SocketAddr,
        body: &[u8],
        now_secs: f64,
        out: &mut GnsPacketOutput,
    ) {
        // Valve `ParsePaddedPacket`: padded UDP handshake packets (0x20) prefix the protobuf
        // payload with a 2-byte little-endian length (`body[0..2]`).
        let pb_slice = if body.len() >= 2 {
            let n = usize::from(u16::from_le_bytes([body[0], body[1]]));
            if n > 0 && 2 + n <= body.len() {
                &body[2..2 + n]
            } else {
                body
            }
        } else {
            body
        };
        let mut client_cid = 0u32;
        let mut client_ts = 0u64;
        let mut proto_ver = 0u32;
        for (fn_num, val) in pb_parse_padded(pb_slice) {
            match (fn_num, val) {
                (1, PbVal::Fixed32(v)) => client_cid = v,
                (3, PbVal::Fixed64(v)) => client_ts = v,
                (4, PbVal::Varint(v)) => proto_ver = v as u32,
                _ => {}
            }
        }
        if client_cid == 0 {
            out.traces.push(GnsTraceEvent {
                kind: "gns_error",
                peer,
                detail: "ChallengeRequest missing connection_id".into(),
            });
            return;
        }
        let challenge = self.next_nonce(u64::from(client_cid) ^ now_secs.to_bits());
        let server_cid = self
            .peers
            .get(&peer)
            .filter(|p| p.client_cid == client_cid && (p.challenge == 0 || p.challenge == challenge))
            .map(|p| p.server_cid)
            .unwrap_or_else(|| self.alloc_server_cid());
        self.peers.insert(
            peer,
            GnsPeer::new_pending(client_cid, server_cid, challenge, now_secs),
        );

        let mut pb = Vec::with_capacity(48);
        pb_write_fixed32(&mut pb, 1, client_cid);
        pb_write_fixed64(&mut pb, 2, challenge);
        pb_write_fixed64(&mut pb, 3, client_ts);
        pb_write_varint_field(&mut pb, 4, u64::from(GNS_PROTOCOL_VERSION));

        let mut reply = Vec::with_capacity(1 + pb.len());
        reply.push(GNS_MSG_CHALLENGE_REPLY);
        reply.extend_from_slice(&pb);
        out.wire_replies.push(reply);
        out.traces.push(GnsTraceEvent {
            kind: "gns_challenge",
            peer,
            detail: format!("client_cid=0x{client_cid:08x} proto={proto_ver} challenge=0x{challenge:016x}"),
        });
    }

    fn handle_connect_request(
        &mut self,
        peer: SocketAddr,
        body: &[u8],
        now_secs: f64,
        out: &mut GnsPacketOutput,
    ) {
        let mut client_cid = 0u32;
        let mut challenge = 0u64;
        let mut client_steam_id = 0u64;
        let mut client_ts = 0u64;
        let mut proto_ver = 0u32;
        let mut cert_signed_bytes: Option<&[u8]> = None;
        let mut crypt_signed_bytes: Option<&[u8]> = None;

        for (fn_num, val) in pb_parse_exact(body) {
            match (fn_num, val) {
                (1, PbVal::Fixed32(v)) => client_cid = v,
                (2, PbVal::Fixed64(v)) => challenge = v,
                (3, PbVal::Fixed64(v)) => client_steam_id = v,
                (4, PbVal::Bytes(b)) => cert_signed_bytes = Some(b),
                (5, PbVal::Fixed64(v)) => client_ts = v,
                (7, PbVal::Bytes(b)) => crypt_signed_bytes = Some(b),
                (8, PbVal::Varint(v)) => proto_ver = v as u32,
                _ => {}
            }
        }

        if client_cid == 0 {
            out.traces.push(GnsTraceEvent {
                kind: "gns_error",
                peer,
                detail: "ConnectRequest missing client_connection_id".into(),
            });
            return;
        }

        // Extract inner `cert` bytes (`CMsgSteamDatagramCertificateSigned.cert` = field 4)
        // and inner `crypt.info` bytes (`CMsgSteamDatagramSessionCryptInfoSigned.info` = field 1).
        // ARK's stock `GameNetworkingSockets.dll` sends empty `cert` and `crypt` messages
        // (plaintext SNP transport); standard encrypted Valve GNS v5 populates both.
        let client_cert_bytes = cert_signed_bytes.and_then(|b| {
            pb_parse_exact(b)
                .into_iter()
                .find_map(|(k, v)| match (k, v) {
                    (4, PbVal::Bytes(inner)) if !inner.is_empty() => Some(inner),
                    _ => None,
                })
        });
        let client_crypt_info_bytes = crypt_signed_bytes.and_then(|b| {
            pb_parse_exact(b)
                .into_iter()
                .find_map(|(k, v)| match (k, v) {
                    (1, PbVal::Bytes(inner)) if !inner.is_empty() => Some(inner),
                    _ => None,
                })
        });

        let server_cid = self
            .peers
            .get(&peer)
            .filter(|p| p.client_cid == client_cid && (p.challenge == 0 || p.challenge == challenge))
            .map(|p| p.server_cid)
            .unwrap_or_else(|| self.alloc_server_cid());

        let (mut peer_state, server_crypt_signed, server_cert_signed, mode_desc) =
            if let (Some(client_cert_bytes), Some(client_crypt_info_bytes)) =
                (client_cert_bytes, client_crypt_info_bytes)
            {
                let mut client_app_id: Option<u32> = None;
                for (k, v) in pb_parse_exact(client_cert_bytes) {
                    if let (10, PbVal::Varint(app)) = (k, v) {
                        client_app_id = Some(app as u32);
                    }
                }
                let mut client_pub_slice: Option<&[u8]> = None;
                let mut client_nonce = 0u64;
                let mut client_is_snp = false;
                for (k, v) in pb_parse_exact(client_crypt_info_bytes) {
                    match (k, v) {
                        (2, PbVal::Bytes(b)) => client_pub_slice = Some(b),
                        (3, PbVal::Fixed64(n)) => client_nonce = n,
                        (4, PbVal::Varint(b)) => client_is_snp = b != 0,
                        _ => {}
                    }
                }
                let Some(client_pub_bytes) = client_pub_slice.filter(|b| b.len() == 32) else {
                    out.traces.push(GnsTraceEvent {
                        kind: "gns_error",
                        peer,
                        detail: "ConnectRequest invalid Curve25519 key length".into(),
                    });
                    return;
                };
                let mut client_pub = [0u8; 32];
                client_pub.copy_from_slice(client_pub_bytes);

                let seed_a = self.next_nonce(u64::from(server_cid) ^ client_nonce);
                let seed_b = self.next_nonce(seed_a ^ now_secs.to_bits());
                let seed_c = self.next_nonce(seed_b ^ client_steam_id);
                let seed_d = self.next_nonce(seed_c ^ challenge);
                let mut server_priv = [0u8; 32];
                server_priv[0..8].copy_from_slice(&seed_a.to_le_bytes());
                server_priv[8..16].copy_from_slice(&seed_b.to_le_bytes());
                server_priv[16..24].copy_from_slice(&seed_c.to_le_bytes());
                server_priv[24..32].copy_from_slice(&seed_d.to_le_bytes());
                let server_pub = x25519_public_key(&server_priv);
                let server_nonce = self.next_nonce(seed_d ^ 0xA5A5_5A5A_1234_5678);

                let mut server_cert_bytes = Vec::with_capacity(64);
                pb_write_varint_field(&mut server_cert_bytes, 1, 1);
                pb_write_bytes_field(&mut server_cert_bytes, 2, &UNSIGNED_ED25519_PUBKEY);
                pb_write_fixed64(&mut server_cert_bytes, 4, self.server_steam_id);
                pb_write_varint_field(
                    &mut server_cert_bytes,
                    10,
                    u64::from(client_app_id.unwrap_or(ARK_APP_ID)),
                );
                let mut server_cert_signed = Vec::with_capacity(server_cert_bytes.len() + 8);
                pb_write_bytes_field(&mut server_cert_signed, 4, &server_cert_bytes);

                let mut server_crypt_info_bytes = Vec::with_capacity(56);
                pb_write_varint_field(&mut server_crypt_info_bytes, 1, 1);
                pb_write_bytes_field(&mut server_crypt_info_bytes, 2, &server_pub);
                pb_write_fixed64(&mut server_crypt_info_bytes, 3, server_nonce);
                pb_write_varint_field(&mut server_crypt_info_bytes, 4, 1);
                let mut server_crypt_signed = Vec::with_capacity(server_crypt_info_bytes.len() + 72);
                pb_write_bytes_field(&mut server_crypt_signed, 1, &server_crypt_info_bytes);
                pb_write_bytes_field(&mut server_crypt_signed, 2, &[0u8; 64]);

                let keys = derive_gns_v5_keys(
                    &server_priv,
                    &client_pub,
                    client_nonce,
                    server_nonce,
                    client_cid,
                    server_cid,
                    &server_cert_bytes,
                    client_cert_bytes,
                    &server_crypt_info_bytes,
                    client_crypt_info_bytes,
                    true,
                );
                let mut st = GnsPeer::new_pending(client_cid, server_cid, challenge, now_secs);
                st.connected = true;
                st.encrypted = true;
                st.send_key = keys.send_key;
                st.recv_key = keys.recv_key;
                st.send_iv = keys.send_iv;
                st.recv_iv = keys.recv_iv;
                (
                    st,
                    server_crypt_signed,
                    server_cert_signed,
                    format!("encrypted app_id={client_app_id:?} is_snp={client_is_snp}"),
                )
            } else {
                // Stock ARK `GameNetworkingSockets.dll` (no crypto / plaintext SNP mode).
                let mut st = GnsPeer::new_pending(client_cid, server_cid, challenge, now_secs);
                st.connected = true;
                st.encrypted = false;
                (st, Vec::new(), Vec::new(), "plaintext_snp".to_string())
            };

        let is_encrypted = peer_state.encrypted;
        let _ = &mut peer_state;
        self.peers.insert(peer, peer_state);

        // Build `CMsgSteamSockets_UDP_ConnectOK`.
        let mut pb = Vec::with_capacity(256);
        pb_write_fixed32(&mut pb, 1, client_cid);
        pb_write_fixed64(&mut pb, 2, if is_encrypted { self.server_steam_id } else { 0 });
        if client_ts != 0 {
            pb_write_fixed64(&mut pb, 3, client_ts);
            pb_write_varint_field(&mut pb, 4, 100); // delay_time_usec
        }
        pb_write_fixed32(&mut pb, 5, server_cid);
        pb_write_bytes_field(&mut pb, 7, &server_crypt_signed);
        pb_write_bytes_field(&mut pb, 8, &server_cert_signed);
        pb_write_varint_field(&mut pb, 9, u64::from(GNS_PROTOCOL_VERSION));

        let mut reply = Vec::with_capacity(1 + pb.len());
        reply.push(GNS_MSG_CONNECT_OK);
        reply.extend_from_slice(&pb);
        out.wire_replies.push(reply);
        out.traces.push(GnsTraceEvent {
            kind: "gns_connect_ok",
            peer,
            detail: format!(
                "client_cid=0x{client_cid:08x} server_cid=0x{server_cid:08x} steam_id={client_steam_id} proto={proto_ver} mode={mode_desc}"
            ),
        });
    }

    fn handle_standalone_stats(
        &mut self,
        peer: SocketAddr,
        body: &[u8],
        now_secs: f64,
        out: &mut GnsPacketOutput,
    ) {
        let mut flags = 0u32;
        let mut seq_num = 0u32;
        for (k, v) in pb_parse_exact(body) {
            match (k, v) {
                (3, PbVal::Varint(f)) => flags = f as u32,
                (4, PbVal::Varint(s)) => seq_num = s as u32,
                _ => {}
            }
        }
        if let Some(p) = self.peers.get_mut(&peer) {
            p.last_rx_time = now_secs;
            if (flags & 0x06) != 0 && seq_num != 0 {
                out.wire_replies.push(build_standalone_stats_ack(
                    p.client_cid,
                    p.server_cid,
                    seq_num as u16,
                ));
            }
        }
        out.traces.push(GnsTraceEvent {
            kind: "gns_stats",
            peer,
            detail: format!("flags=0x{flags:x} seq={seq_num}"),
        });
    }

    fn handle_data(
        &mut self,
        peer: SocketAddr,
        raw: &[u8],
        now_secs: f64,
        out: &mut GnsPacketOutput,
    ) {
        if raw.len() < 7 {
            out.traces.push(GnsTraceEvent {
                kind: "gns_error",
                peer,
                detail: format!("data packet too short ({} bytes)", raw.len()),
            });
            return;
        }
        let flags = raw[0];
        let to_cid = u32::from_le_bytes([raw[1], raw[2], raw[3], raw[4]]);
        let wire_seq = u16::from_le_bytes([raw[5], raw[6]]);

        let Some(p) = self.peers.get_mut(&peer) else {
            out.wire_replies.push(build_no_connection(to_cid, 0));
            return;
        };
        if !p.connected || to_cid != p.server_cid {
            out.traces.push(GnsTraceEvent {
                kind: "gns_error",
                peer,
                detail: format!("cid mismatch got=0x{to_cid:08x} expected=0x{:08x}", p.server_cid),
            });
            return;
        }

        let mut pos = 7usize;
        if (flags & 0x01) != 0 {
            let Some((stats_len, next)) = pb_read_varint(raw, pos) else {
                out.traces.push(GnsTraceEvent {
                    kind: "gns_error",
                    peer,
                    detail: "truncated inline stats varint".into(),
                });
                return;
            };
            let end = next.saturating_add(stats_len as usize);
            if end > raw.len() {
                out.traces.push(GnsTraceEvent {
                    kind: "gns_error",
                    peer,
                    detail: "truncated inline stats blob".into(),
                });
                return;
            }
            for (k, v) in pb_parse_exact(&raw[next..end]) {
                if let (3, PbVal::Varint(f)) = (k, v)
                    && (f & 0x06) != 0
                {
                    p.pending_e2e_ack = Some(wire_seq);
                }
            }
            pos = end;
        }

        let payload_slice = &raw[pos..];
        let full_seq = expand_wire_seq(wire_seq, p.rx_max_seq);
        if full_seq == 0 {
            return;
        }
        let plaintext: Vec<u8> = if p.encrypted {
            let mut iv = p.recv_iv;
            iv[0..8].copy_from_slice(&full_seq.to_le_bytes());
            let Some(pt) = aes256_cbc_decrypt(&p.recv_key, &iv, payload_slice) else {
                out.traces.push(GnsTraceEvent {
                    kind: "gns_error",
                    peer,
                    detail: format!(
                        "AES-256-CBC decrypt failed seq={full_seq} cipher_len={}",
                        payload_slice.len()
                    ),
                });
                return;
            };
            pt
        } else {
            payload_slice.to_vec()
        };

        if full_seq > p.rx_max_seq {
            p.rx_max_seq = full_seq;
        }
        p.last_rx_time = now_secs;
        p.needs_ack = true;

        match p.decode_snp_frames(&plaintext) {
            Ok(msgs) => {
                out.traces.push(GnsTraceEvent {
                    kind: "gns_data_in",
                    peer,
                    detail: format!(
                        "seq={full_seq} plain={}B msgs={}",
                        plaintext.len(),
                        msgs.len()
                    ),
                });
                out.payloads.extend(msgs);
            }
            Err(e) => {
                out.traces.push(GnsTraceEvent {
                    kind: "gns_error",
                    peer,
                    detail: format!("SNP decode failed seq={full_seq}: {e}"),
                });
            }
        }
    }
}

impl GnsPeer {
    fn new_pending(client_cid: u32, server_cid: u32, challenge: u64, now_secs: f64) -> Self {
        Self {
            client_cid,
            server_cid,
            challenge,
            connected: false,
            encrypted: false,
            send_key: [0u8; 32],
            recv_key: [0u8; 32],
            send_iv: [0u8; 16],
            recv_iv: [0u8; 16],
            tx_seq: 0,
            tx_msg_num: 0,
            rx_max_seq: 0,
            last_rx_time: now_secs,
            needs_ack: false,
            pending_e2e_ack: None,
            unreliable_reasm: HashMap::new(),
            rx_highest_msg_num: 0,
            reliable_stream_pos: 1,
            reliable_buf: BTreeMap::new(),
        }
    }

    fn encrypt_snp_packet(&mut self, snp_plaintext: &[u8]) -> Vec<u8> {
        self.tx_seq += 1;
        let seq = self.tx_seq;
        let wire_body: Vec<u8> = if self.encrypted {
            let mut iv = self.send_iv;
            iv[0..8].copy_from_slice(&seq.to_le_bytes());
            aes256_cbc_encrypt(&self.send_key, &iv, snp_plaintext)
        } else {
            snp_plaintext.to_vec()
        };

        let mut flags = 0x80u8;
        let mut inline_stats = Vec::new();
        if let Some(ack_seq) = self.pending_e2e_ack.take() {
            // Inline `CMsgSteamSockets_UDP_Stats { ack_e2e = [(ack_seq << 16) | 0] }`
            let mut stats_pb = Vec::with_capacity(8);
            pb_write_fixed32(&mut stats_pb, 2, u32::from(ack_seq) << 16);
            pb_write_varint(&mut inline_stats, stats_pb.len() as u64);
            inline_stats.extend_from_slice(&stats_pb);
            flags |= 0x01;
        }

        let mut pkt = Vec::with_capacity(7 + inline_stats.len() + wire_body.len());
        pkt.push(flags);
        pkt.extend_from_slice(&self.client_cid.to_le_bytes());
        pkt.extend_from_slice(&(seq as u16).to_le_bytes());
        pkt.extend_from_slice(&inline_stats);
        pkt.extend_from_slice(&wire_body);
        pkt
    }

    fn decode_snp_frames(&mut self, buf: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        let mut msgs = Vec::new();
        let mut pos = 0usize;
        let mut cur_msg_num: i64 = 0;
        let mut decode_reliable_pos: i64 = 0;

        while pos < buf.len() {
            let lead = buf[pos];
            pos += 1;
            if (lead & 0xc0) == 0x00 {
                // Unreliable segment.
                if cur_msg_num == 0 {
                    if (lead & 0x10) != 0 {
                        let lower = read_u32_le(buf, &mut pos)?;
                        cur_msg_num = nearest_with_lower_bits(
                            i64::from(lower),
                            self.rx_highest_msg_num,
                            0xffff_ffff,
                        );
                    } else {
                        let lower = read_u16_le(buf, &mut pos)?;
                        cur_msg_num = nearest_with_lower_bits(
                            i64::from(lower),
                            self.rx_highest_msg_num,
                            0xffff,
                        );
                    }
                } else if (lead & 0x10) != 0 {
                    let (delta, next) = pb_read_varint(buf, pos)
                        .ok_or_else(|| "unreliable msgnum delta varint truncated".to_string())?;
                    pos = next;
                    cur_msg_num += delta as i64;
                } else {
                    cur_msg_num += 1;
                }
                if cur_msg_num > self.rx_highest_msg_num {
                    self.rx_highest_msg_num = cur_msg_num;
                }

                let seg_offset = if (lead & 0x08) != 0 {
                    let (off, next) = pb_read_varint(buf, pos)
                        .ok_or_else(|| "unreliable offset varint truncated".to_string())?;
                    pos = next;
                    off as usize
                } else {
                    0usize
                };

                let seg_len = read_snp_segment_len(lead, buf, &mut pos)?;
                if pos + seg_len > buf.len() {
                    return Err(format!("unreliable segment overrun ({seg_len}B)"));
                }
                let seg_data = &buf[pos..pos + seg_len];
                pos += seg_len;
                let is_last = (lead & 0x20) != 0;

                if seg_offset == 0 && is_last {
                    msgs.push(seg_data.to_vec());
                } else {
                    let key = cur_msg_num as u64;
                    let entry = self.unreliable_reasm.entry(key).or_default();
                    entry.chunks.insert(seg_offset, seg_data.to_vec());
                    if is_last {
                        entry.total_len = Some(seg_offset + seg_len);
                    }
                    if let Some(total) = entry.total_len {
                        let mut cursor = 0usize;
                        let mut complete = true;
                        for (&off, chunk) in &entry.chunks {
                            if off != cursor {
                                complete = false;
                                break;
                            }
                            cursor += chunk.len();
                        }
                        if complete && cursor == total {
                            let mut assembled = Vec::with_capacity(total);
                            for chunk in entry.chunks.values() {
                                assembled.extend_from_slice(chunk);
                            }
                            self.unreliable_reasm.remove(&key);
                            msgs.push(assembled);
                        }
                    }
                    if self.unreliable_reasm.len() > 64 {
                        self.unreliable_reasm.clear();
                    }
                }
            } else if (lead & 0xe0) == 0x40 {
                // Reliable segment.
                if decode_reliable_pos == 0 {
                    let (raw_off, mask): (i64, i64) = match lead & (3 << 3) {
                        0 => (i64::from(read_u24_le(buf, &mut pos)?), (1i64 << 24) - 1),
                        8 => (i64::from(read_u32_le(buf, &mut pos)?), (1i64 << 32) - 1),
                        16 => (read_u48_le(buf, &mut pos)? as i64, (1i64 << 48) - 1),
                        _ => return Err(format!("reserved reliable pos bits in 0x{lead:02x}")),
                    };
                    let expect = self.reliable_stream_pos;
                    let mut p = (expect & !mask) + raw_off;
                    if p + (mask >> 1) < expect {
                        p += mask + 1;
                    }
                    decode_reliable_pos = p;
                } else {
                    let off: i64 = match lead & (3 << 3) {
                        0 => 0,
                        8 => i64::from(read_u8(buf, &mut pos)?),
                        16 => i64::from(read_u16_le(buf, &mut pos)?),
                        _ => i64::from(read_u32_le(buf, &mut pos)?),
                    };
                    decode_reliable_pos += off;
                }

                let seg_len = read_snp_segment_len(lead, buf, &mut pos)?;
                if pos + seg_len > buf.len() {
                    return Err(format!("reliable segment overrun ({seg_len}B)"));
                }
                let seg_data = &buf[pos..pos + seg_len];
                pos += seg_len;

                for (i, &b) in seg_data.iter().enumerate() {
                    let sp = decode_reliable_pos + i as i64;
                    if sp >= self.reliable_stream_pos {
                        self.reliable_buf.insert(sp, b);
                    }
                }
                decode_reliable_pos += seg_len as i64;
                if cur_msg_num > 0 {
                    cur_msg_num += 1;
                }
                self.drain_reliable_messages(&mut msgs);
            } else if (lead & 0xfc) == 0x80 {
                // Stop waiting frame.
                let skip = match lead & 3 {
                    0 => 1,
                    1 => 2,
                    2 => 3,
                    _ => 8,
                };
                if pos + skip > buf.len() {
                    return Err("stop_waiting frame truncated".into());
                }
                pos += skip;
            } else if (lead & 0xf0) == 0x90 {
                // Ack frame.
                let latest_bytes = if (lead & 0x40) != 0 { 4 } else { 2 };
                if pos + latest_bytes + 2 > buf.len() {
                    return Err("ack header truncated".into());
                }
                pos += latest_bytes + 2; // latest_pkt_num + packed delay
                let mut n_blocks = (lead & 7) as usize;
                if n_blocks == 7 {
                    n_blocks = usize::from(read_u8(buf, &mut pos)?);
                }
                for _ in 0..n_blocks {
                    let bh = read_u8(buf, &mut pos)?;
                    if (bh & 0x80) != 0 {
                        let (_, next) = pb_read_varint(buf, pos)
                            .ok_or_else(|| "ack count varint truncated".to_string())?;
                        pos = next;
                    }
                    if (bh & 0x08) != 0 {
                        let (_, next) = pb_read_varint(buf, pos)
                            .ok_or_else(|| "nack count varint truncated".to_string())?;
                        pos = next;
                    }
                }
            } else {
                return Err(format!("invalid SNP lead byte 0x{lead:02x}"));
            }
        }

        Ok(msgs)
    }

    fn drain_reliable_messages(&mut self, out: &mut Vec<Vec<u8>>) {
        loop {
            // Gather contiguous prefix starting at `self.reliable_stream_pos`.
            let mut contig = Vec::new();
            let mut cursor = self.reliable_stream_pos;
            while let Some(&b) = self.reliable_buf.get(&cursor) {
                contig.push(b);
                cursor += 1;
            }
            if contig.is_empty() {
                break;
            }
            let hdr0 = contig[0];
            let mut idx = 1usize;
            if (hdr0 & 0x40) != 0 {
                let Some((_, next)) = pb_read_varint(&contig, idx) else {
                    break;
                };
                idx = next;
            }
            let msg_len = if (hdr0 & 0x20) != 0 {
                let Some((upper, next)) = pb_read_varint(&contig, idx) else {
                    break;
                };
                idx = next;
                usize::from(hdr0 & 0x1f) | ((upper as usize) << 5)
            } else {
                usize::from(hdr0 & 0x1f)
            };
            if idx + msg_len > contig.len() {
                break;
            }
            out.push(contig[idx..idx + msg_len].to_vec());
            let consumed = (idx + msg_len) as i64;
            for sp in self.reliable_stream_pos..self.reliable_stream_pos + consumed {
                self.reliable_buf.remove(&sp);
            }
            self.reliable_stream_pos += consumed;
        }
    }
}

fn write_snp_ack(out: &mut Vec<u8>, latest_rx_seq: u16) {
    // 0x90 = Ack frame, 16-bit latest pktnum, 0 explicit blocks (all prior packets implicitly acked).
    out.push(0x90);
    out.extend_from_slice(&latest_rx_seq.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // delay = 0
}

fn build_no_connection(from_cid: u32, to_cid: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.push(GNS_MSG_NO_CONNECTION);
    if from_cid != 0 {
        pb_write_fixed32(&mut out, 2, from_cid);
    }
    if to_cid != 0 {
        pb_write_fixed32(&mut out, 3, to_cid);
    }
    out
}

fn build_standalone_stats_ack(to_cid: u32, from_cid: u32, ack_seq: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.push(GNS_MSG_STATS);
    pb_write_fixed32(&mut out, 2, u32::from(ack_seq) << 16);
    pb_write_fixed32(&mut out, 9, to_cid);
    pb_write_fixed32(&mut out, 10, from_cid);
    out
}

fn expand_wire_seq(wire_seq: u16, last_recv: u64) -> u64 {
    let gap = wire_seq.wrapping_sub(last_recv as u16) as i16;
    let full = (last_recv as i64) + i64::from(gap);
    if full <= 0 { 0 } else { full as u64 }
}

fn nearest_with_lower_bits(lower: i64, reference: i64, mask: i64) -> i64 {
    let half = (mask + 1) >> 1;
    let mut v = (reference & !mask) | (lower & mask);
    if v - reference > half {
        v -= mask + 1;
    } else if reference - v > half {
        v += mask + 1;
    }
    v
}

fn read_snp_segment_len(lead: u8, buf: &[u8], pos: &mut usize) -> Result<usize, String> {
    let size_bits = lead & 7;
    if size_bits <= 4 {
        let low = read_u8(buf, pos)?;
        Ok((usize::from(size_bits) << 8) | usize::from(low))
    } else if size_bits == 7 {
        Ok(buf.len().saturating_sub(*pos))
    } else {
        Err(format!("invalid SNP segment size bits in lead 0x{lead:02x}"))
    }
}

fn read_u8(buf: &[u8], pos: &mut usize) -> Result<u8, String> {
    if *pos >= buf.len() {
        return Err("unexpected EOF reading u8".into());
    }
    let v = buf[*pos];
    *pos += 1;
    Ok(v)
}

fn read_u16_le(buf: &[u8], pos: &mut usize) -> Result<u16, String> {
    if *pos + 2 > buf.len() {
        return Err("unexpected EOF reading u16".into());
    }
    let v = u16::from_le_bytes([buf[*pos], buf[*pos + 1]]);
    *pos += 2;
    Ok(v)
}

fn read_u24_le(buf: &[u8], pos: &mut usize) -> Result<u32, String> {
    if *pos + 3 > buf.len() {
        return Err("unexpected EOF reading u24".into());
    }
    let v = u32::from(buf[*pos]) | (u32::from(buf[*pos + 1]) << 8) | (u32::from(buf[*pos + 2]) << 16);
    *pos += 3;
    Ok(v)
}

fn read_u32_le(buf: &[u8], pos: &mut usize) -> Result<u32, String> {
    if *pos + 4 > buf.len() {
        return Err("unexpected EOF reading u32".into());
    }
    let v = u32::from_le_bytes([buf[*pos], buf[*pos + 1], buf[*pos + 2], buf[*pos + 3]]);
    *pos += 4;
    Ok(v)
}

fn read_u48_le(buf: &[u8], pos: &mut usize) -> Result<u64, String> {
    if *pos + 6 > buf.len() {
        return Err("unexpected EOF reading u48".into());
    }
    let lo = u64::from(u16::from_le_bytes([buf[*pos], buf[*pos + 1]]));
    let hi = u64::from(u32::from_le_bytes([
        buf[*pos + 2],
        buf[*pos + 3],
        buf[*pos + 4],
        buf[*pos + 5],
    ]));
    *pos += 6;
    Ok(lo | (hi << 16))
}

// ============================================================================
// Minimal zero-dep Protobuf wire codec (varint, fixed32, fixed64, length-delim)
// ============================================================================

enum PbVal<'a> {
    Varint(u64),
    Fixed32(u32),
    Fixed64(u64),
    Bytes(&'a [u8]),
}

fn pb_read_varint(buf: &[u8], mut pos: usize) -> Option<(u64, usize)> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while pos < buf.len() && shift < 64 {
        let b = buf[pos];
        pos += 1;
        val |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            return Some((val, pos));
        }
        shift += 7;
    }
    None
}

fn pb_parse_inner<'a>(buf: &'a [u8], stop_on_zero_tag: bool) -> Vec<(u32, PbVal<'a>)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        if stop_on_zero_tag && buf[pos] == 0 {
            break;
        }
        let Some((tag, next)) = pb_read_varint(buf, pos) else {
            break;
        };
        pos = next;
        let field_num = (tag >> 3) as u32;
        let wire_type = (tag & 7) as u8;
        if field_num == 0 {
            break;
        }
        match wire_type {
            0 => {
                let Some((v, n)) = pb_read_varint(buf, pos) else {
                    break;
                };
                pos = n;
                out.push((field_num, PbVal::Varint(v)));
            }
            1 => {
                if pos + 8 > buf.len() {
                    break;
                }
                let v = u64::from_le_bytes(buf[pos..pos + 8].try_into().unwrap());
                pos += 8;
                out.push((field_num, PbVal::Fixed64(v)));
            }
            2 => {
                let Some((len, n)) = pb_read_varint(buf, pos) else {
                    break;
                };
                let end = n.saturating_add(len as usize);
                if end > buf.len() {
                    break;
                }
                out.push((field_num, PbVal::Bytes(&buf[n..end])));
                pos = end;
            }
            5 => {
                if pos + 4 > buf.len() {
                    break;
                }
                let v = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
                pos += 4;
                out.push((field_num, PbVal::Fixed32(v)));
            }
            _ => break,
        }
    }
    out
}

fn pb_parse_padded<'a>(buf: &'a [u8]) -> Vec<(u32, PbVal<'a>)> {
    pb_parse_inner(buf, true)
}

fn pb_parse_exact<'a>(buf: &'a [u8]) -> Vec<(u32, PbVal<'a>)> {
    pb_parse_inner(buf, false)
}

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

fn pb_write_varint_field(out: &mut Vec<u8>, field_num: u32, v: u64) {
    pb_write_varint(out, u64::from(field_num << 3));
    pb_write_varint(out, v);
}

fn pb_write_fixed32(out: &mut Vec<u8>, field_num: u32, v: u32) {
    pb_write_varint(out, u64::from((field_num << 3) | 5));
    out.extend_from_slice(&v.to_le_bytes());
}

fn pb_write_fixed64(out: &mut Vec<u8>, field_num: u32, v: u64) {
    pb_write_varint(out, u64::from((field_num << 3) | 1));
    out.extend_from_slice(&v.to_le_bytes());
}

fn pb_write_bytes_field(out: &mut Vec<u8>, field_num: u32, data: &[u8]) {
    pb_write_varint(out, u64::from((field_num << 3) | 2));
    pb_write_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

// ============================================================================
// GNS v5 HKDF-SHA256 Key Schedule
// ============================================================================

struct DerivedSessionKeys {
    send_key: [u8; 32],
    recv_key: [u8; 32],
    send_iv: [u8; 16],
    recv_iv: [u8; 16],
}

#[allow(clippy::too_many_arguments)]
fn derive_gns_v5_keys(
    local_priv: &[u8; 32],
    remote_pub: &[u8; 32],
    client_nonce: u64,
    server_nonce: u64,
    client_cid: u32,
    server_cid: u32,
    server_cert: &[u8],
    client_cert: &[u8],
    server_crypt_info: &[u8],
    client_crypt_info: &[u8],
    is_server: bool,
) -> DerivedSessionKeys {
    let premaster = x25519(local_priv, remote_pub);

    // Valve GNS v5 Extract:
    //   salt = [client_nonce_le64, server_nonce_le64]
    //   prk = HMAC-SHA256(key = premaster, data = salt)
    let mut salt = [0u8; 16];
    salt[0..8].copy_from_slice(&client_nonce.to_le_bytes());
    salt[8..16].copy_from_slice(&server_nonce.to_le_bytes());
    let prk = hmac_sha256(&premaster, &salt);

    // Valve GNS v5 Expand context (always canonicalized to client-perspective order):
    //   client_cid_le32 || server_cid_le32 || "Steam datagram" ||
    //   server_cert || client_cert || server_crypt_info || client_crypt_info
    let mut ctx = Vec::with_capacity(
        8 + 14
            + server_cert.len()
            + client_cert.len()
            + server_crypt_info.len()
            + client_crypt_info.len(),
    );
    ctx.extend_from_slice(&client_cid.to_le_bytes());
    ctx.extend_from_slice(&server_cid.to_le_bytes());
    ctx.extend_from_slice(b"Steam datagram");
    ctx.extend_from_slice(server_cert);
    ctx.extend_from_slice(client_cert);
    ctx.extend_from_slice(server_crypt_info);
    ctx.extend_from_slice(client_crypt_info);

    let mut t = [[0u8; 32]; 4];
    for idx in 0..4usize {
        let mut msg = Vec::with_capacity(32 + ctx.len() + 1);
        if idx > 0 {
            msg.extend_from_slice(&t[idx - 1]);
        }
        msg.extend_from_slice(&ctx);
        msg.push((idx + 1) as u8);
        t[idx] = hmac_sha256(&prk, &msg);
    }

    // Order in GNS v5:
    //   t[0] = client->server key  (server recv_key)
    //   t[1] = server->client key  (server send_key)
    //   t[2] = client->server IV   (server recv_iv, first 16 bytes)
    //   t[3] = server->client IV   (server send_iv, first 16 bytes)
    let mut iv0 = [0u8; 16];
    let mut iv1 = [0u8; 16];
    iv0.copy_from_slice(&t[2][..16]);
    iv1.copy_from_slice(&t[3][..16]);

    if is_server {
        DerivedSessionKeys {
            send_key: t[1],
            recv_key: t[0],
            send_iv: iv1,
            recv_iv: iv0,
        }
    } else {
        DerivedSessionKeys {
            send_key: t[0],
            recv_key: t[1],
            send_iv: iv0,
            recv_iv: iv1,
        }
    }
}

// ============================================================================
// Pure-Rust SHA-256 & HMAC-SHA256 (FIPS 180-4 / RFC 2104)
// ============================================================================

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut padded = Vec::with_capacity((data.len() + 9 + 63) & !63);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(SHA256_K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let kh = sha256(key);
        k_block[..32].copy_from_slice(&kh);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + data.len());
    for &b in &k_block {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(data);
    let inner_hash = sha256(&inner);

    let mut outer = [0u8; 96];
    for (i, &b) in k_block.iter().enumerate() {
        outer[i] = b ^ 0x5c;
    }
    outer[64..96].copy_from_slice(&inner_hash);
    sha256(&outer)
}

// ============================================================================
// Pure-Rust X25519 (RFC 7748 Montgomery Ladder over GF(2^255 - 19))
// ============================================================================

type Fe = [i64; 16];

fn fe_zero() -> Fe {
    [0i64; 16]
}

fn fe_one() -> Fe {
    let mut r = [0i64; 16];
    r[0] = 1;
    r
}

fn fe_from_bytes(s: &[u8; 32]) -> Fe {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = i64::from(s[2 * i]) + (i64::from(s[2 * i + 1]) << 8);
    }
    o[15] &= 0x7fff;
    o
}

fn fe_carry(o: &mut Fe) {
    for i in 0..16 {
        o[i] += 1 << 16;
        let c = o[i] >> 16;
        if i < 15 {
            o[i + 1] += c - 1;
        } else {
            o[0] += (c - 1) * 38;
        }
        o[i] -= c << 16;
    }
}

fn fe_add(a: &Fe, b: &Fe) -> Fe {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = a[i] + b[i];
    }
    o
}

fn fe_sub(a: &Fe, b: &Fe) -> Fe {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = a[i] - b[i];
    }
    o
}

fn fe_mul(a: &Fe, b: &Fe) -> Fe {
    let mut t = [0i64; 31];
    for i in 0..16 {
        for j in 0..16 {
            t[i + j] += a[i] * b[j];
        }
    }
    for i in 0..15 {
        t[i] += 38 * t[i + 16];
    }
    let mut o = [0i64; 16];
    o.copy_from_slice(&t[..16]);
    fe_carry(&mut o);
    fe_carry(&mut o);
    o
}

fn fe_sq(a: &Fe) -> Fe {
    fe_mul(a, a)
}

fn fe_inv(i: &Fe) -> Fe {
    let mut c = *i;
    for a in (0..=253).rev() {
        c = fe_sq(&c);
        if a != 2 && a != 4 {
            c = fe_mul(&c, i);
        }
    }
    c
}

fn fe_cswap(p: &mut Fe, q: &mut Fe, b: i64) {
    let c = !b.wrapping_sub(1);
    for i in 0..16 {
        let t = c & (p[i] ^ q[i]);
        p[i] ^= t;
        q[i] ^= t;
    }
}

fn fe_to_bytes(i: &Fe) -> [u8; 32] {
    let mut t = *i;
    fe_carry(&mut t);
    fe_carry(&mut t);
    fe_carry(&mut t);
    let mut m = [0i64; 16];
    for _ in 0..2 {
        m[0] = t[0] - 0xffed;
        for j in 1..15 {
            m[j] = t[j] - 0xffff - ((m[j - 1] >> 16) & 1);
            m[j - 1] &= 0xffff;
        }
        m[15] = t[15] - 0x7fff - ((m[14] >> 16) & 1);
        let b = (m[15] >> 16) & 1;
        m[14] &= 0xffff;
        fe_cswap(&mut t, &mut m, 1 - b);
    }
    let mut o = [0u8; 32];
    for j in 0..16 {
        o[2 * j] = (t[j] & 0xff) as u8;
        o[2 * j + 1] = ((t[j] >> 8) & 0xff) as u8;
    }
    o
}

fn x25519(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    let mut z = *scalar;
    z[0] &= 248;
    z[31] &= 127;
    z[31] |= 64;

    let x = fe_from_bytes(point);
    let mut a = fe_one();
    let mut b = x;
    let mut c = fe_zero();
    let mut d = fe_one();
    let mut a24 = fe_zero();
    a24[0] = 0xdb41;
    a24[1] = 1;

    for i in (0..=254).rev() {
        let r = i64::from((z[i >> 3] >> (i & 7)) & 1);
        fe_cswap(&mut a, &mut b, r);
        fe_cswap(&mut c, &mut d, r);
        let e = fe_add(&a, &c);
        a = fe_sub(&a, &c);
        c = fe_add(&b, &d);
        b = fe_sub(&b, &d);
        d = fe_sq(&e);
        let f = fe_sq(&a);
        a = fe_mul(&c, &a);
        c = fe_mul(&b, &e);
        let e2 = fe_add(&a, &c);
        a = fe_sub(&a, &c);
        b = fe_sq(&a);
        c = fe_sub(&d, &f);
        a = fe_mul(&c, &a24);
        a = fe_add(&a, &d);
        c = fe_mul(&c, &a);
        a = fe_mul(&d, &f);
        d = fe_mul(&b, &x);
        b = fe_sq(&e2);
        fe_cswap(&mut a, &mut b, r);
        fe_cswap(&mut c, &mut d, r);
    }

    let c_inv = fe_inv(&c);
    let res = fe_mul(&a, &c_inv);
    fe_to_bytes(&res)
}

fn x25519_public_key(private_key: &[u8; 32]) -> [u8; 32] {
    let mut base = [0u8; 32];
    base[0] = 9;
    x25519(private_key, &base)
}

// ============================================================================
// Pure-Rust AES-256-CBC with PKCS#7 Padding (FIPS 197)
// ============================================================================

#[rustfmt::skip]
const AES_SBOX: [u8; 256] = [
    0x63,0x7c,0x77,0x7b,0xf2,0x6b,0x6f,0xc5,0x30,0x01,0x67,0x2b,0xfe,0xd7,0xab,0x76,
    0xca,0x82,0xc9,0x7d,0xfa,0x59,0x47,0xf0,0xad,0xd4,0xa2,0xaf,0x9c,0xa4,0x72,0xc0,
    0xb7,0xfd,0x93,0x26,0x36,0x3f,0xf7,0xcc,0x34,0xa5,0xe5,0xf1,0x71,0xd8,0x31,0x15,
    0x04,0xc7,0x23,0xc3,0x18,0x96,0x05,0x9a,0x07,0x12,0x80,0xe2,0xeb,0x27,0xb2,0x75,
    0x09,0x83,0x2c,0x1a,0x1b,0x6e,0x5a,0xa0,0x52,0x3b,0xd6,0xb3,0x29,0xe3,0x2f,0x84,
    0x53,0xd1,0x00,0xed,0x20,0xfc,0xb1,0x5b,0x6a,0xcb,0xbe,0x39,0x4a,0x4c,0x58,0xcf,
    0xd0,0xef,0xaa,0xfb,0x43,0x4d,0x33,0x85,0x45,0xf9,0x02,0x7f,0x50,0x3c,0x9f,0xa8,
    0x51,0xa3,0x40,0x8f,0x92,0x9d,0x38,0xf5,0xbc,0xb6,0xda,0x21,0x10,0xff,0xf3,0xd2,
    0xcd,0x0c,0x13,0xec,0x5f,0x97,0x44,0x17,0xc4,0xa7,0x7e,0x3d,0x64,0x5d,0x19,0x73,
    0x60,0x81,0x4f,0xdc,0x22,0x2a,0x90,0x88,0x46,0xee,0xb8,0x14,0xde,0x5e,0x0b,0xdb,
    0xe0,0x32,0x3a,0x0a,0x49,0x06,0x24,0x5c,0xc2,0xd3,0xac,0x62,0x91,0x95,0xe4,0x79,
    0xe7,0xc8,0x37,0x6d,0x8d,0xd5,0x4e,0xa9,0x6c,0x56,0xf4,0xea,0x65,0x7a,0xae,0x08,
    0xba,0x78,0x25,0x2e,0x1c,0xa6,0xb4,0xc6,0xe8,0xdd,0x74,0x1f,0x4b,0xbd,0x8b,0x8a,
    0x70,0x3e,0xb5,0x66,0x48,0x03,0xf6,0x0e,0x61,0x35,0x57,0xb9,0x86,0xc1,0x1d,0x9e,
    0xe1,0xf8,0x98,0x11,0x69,0xd9,0x8e,0x94,0x9b,0x1e,0x87,0xe9,0xce,0x55,0x28,0xdf,
    0x8c,0xa1,0x89,0x0d,0xbf,0xe6,0x42,0x68,0x41,0x99,0x2d,0x0f,0xb0,0x54,0xbb,0x16,
];

#[rustfmt::skip]
const AES_INV_SBOX: [u8; 256] = [
    0x52,0x09,0x6a,0xd5,0x30,0x36,0xa5,0x38,0xbf,0x40,0xa3,0x9e,0x81,0xf3,0xd7,0xfb,
    0x7c,0xe3,0x39,0x82,0x9b,0x2f,0xff,0x87,0x34,0x8e,0x43,0x44,0xc4,0xde,0xe9,0xcb,
    0x54,0x7b,0x94,0x32,0xa6,0xc2,0x23,0x3d,0xee,0x4c,0x95,0x0b,0x42,0xfa,0xc3,0x4e,
    0x08,0x2e,0xa1,0x66,0x28,0xd9,0x24,0xb2,0x76,0x5b,0xa2,0x49,0x6d,0x8b,0xd1,0x25,
    0x72,0xf8,0xf6,0x64,0x86,0x68,0x98,0x16,0xd4,0xa4,0x5c,0xcc,0x5d,0x65,0xb6,0x92,
    0x6c,0x70,0x48,0x50,0xfd,0xed,0xb9,0xda,0x5e,0x15,0x46,0x57,0xa7,0x8d,0x9d,0x84,
    0x90,0xd8,0xab,0x00,0x8c,0xbc,0xd3,0x0a,0xf7,0xe4,0x58,0x05,0xb8,0xb3,0x45,0x06,
    0xd0,0x2c,0x1e,0x8f,0xca,0x3f,0x0f,0x02,0xc1,0xaf,0xbd,0x03,0x01,0x13,0x8a,0x6b,
    0x3a,0x91,0x11,0x41,0x4f,0x67,0xdc,0xea,0x97,0xf2,0xcf,0xce,0xf0,0xb4,0xe6,0x73,
    0x96,0xac,0x74,0x22,0xe7,0xad,0x35,0x85,0xe2,0xf9,0x37,0xe8,0x1c,0x75,0xdf,0x6e,
    0x47,0xf1,0x1a,0x71,0x1d,0x29,0xc5,0x89,0x6f,0xb7,0x62,0x0e,0xaa,0x18,0xbe,0x1b,
    0xfc,0x56,0x3e,0x4b,0xc6,0xd2,0x79,0x20,0x9a,0xdb,0xc0,0xfe,0x78,0xcd,0x5a,0xf4,
    0x1f,0xdd,0xa8,0x33,0x88,0x07,0xc7,0x31,0xb1,0x12,0x10,0x59,0x27,0x80,0xec,0x5f,
    0x60,0x51,0x7f,0xa9,0x19,0xb5,0x4a,0x0d,0x2d,0xe5,0x7a,0x9f,0x93,0xc9,0x9c,0xef,
    0xa0,0xe0,0x3b,0x4d,0xae,0x2a,0xf5,0xb0,0xc8,0xeb,0xbb,0x3c,0x83,0x53,0x99,0x61,
    0x17,0x2b,0x04,0x7e,0xba,0x77,0xd6,0x26,0xe1,0x69,0x14,0x63,0x55,0x21,0x0c,0x7d,
];

const AES_RCON: [u8; 8] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80];

fn aes256_expand_key(key: &[u8; 32]) -> [[u8; 16]; 15] {
    let mut w = [[0u8; 4]; 60];
    for i in 0..8 {
        w[i].copy_from_slice(&key[i * 4..i * 4 + 4]);
    }
    for i in 8..60 {
        let mut temp = w[i - 1];
        if i % 8 == 0 {
            temp = [
                AES_SBOX[usize::from(temp[1])] ^ AES_RCON[(i / 8) - 1],
                AES_SBOX[usize::from(temp[2])],
                AES_SBOX[usize::from(temp[3])],
                AES_SBOX[usize::from(temp[0])],
            ];
        } else if i % 8 == 4 {
            for b in &mut temp {
                *b = AES_SBOX[usize::from(*b)];
            }
        }
        for j in 0..4 {
            w[i][j] = w[i - 8][j] ^ temp[j];
        }
    }
    let mut rk = [[0u8; 16]; 15];
    for r in 0..15 {
        for c in 0..4 {
            rk[r][c * 4..c * 4 + 4].copy_from_slice(&w[r * 4 + c]);
        }
    }
    rk
}

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ (((x >> 7) & 1) * 0x1b)
}

#[inline]
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

fn aes256_encrypt_block(rk: &[[u8; 16]; 15], block: &[u8; 16]) -> [u8; 16] {
    let mut s = *block;
    for i in 0..16 {
        s[i] ^= rk[0][i];
    }
    for (round_idx, round_key) in rk[1..=14].iter().enumerate() {
        let round = round_idx + 1;
        for b in &mut s {
            *b = AES_SBOX[usize::from(*b)];
        }
        // ShiftRows
        let t = s;
        s[1] = t[5]; s[5] = t[9]; s[9] = t[13]; s[13] = t[1];
        s[2] = t[10]; s[6] = t[14]; s[10] = t[2]; s[14] = t[6];
        s[3] = t[15]; s[7] = t[3]; s[11] = t[7]; s[15] = t[11];

        if round < 14 {
            for c in 0..4 {
                let i = c * 4;
                let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
                let x = a0 ^ a1 ^ a2 ^ a3;
                s[i] = a0 ^ x ^ xtime(a0 ^ a1);
                s[i + 1] = a1 ^ x ^ xtime(a1 ^ a2);
                s[i + 2] = a2 ^ x ^ xtime(a2 ^ a3);
                s[i + 3] = a3 ^ x ^ xtime(a3 ^ a0);
            }
        }
        for i in 0..16 {
            s[i] ^= round_key[i];
        }
    }
    s
}

fn aes256_decrypt_block(rk: &[[u8; 16]; 15], block: &[u8; 16]) -> [u8; 16] {
    let mut s = *block;
    for i in 0..16 {
        s[i] ^= rk[14][i];
    }
    for round in (0..14).rev() {
        // InvShiftRows
        let t = s;
        s[1] = t[13]; s[5] = t[1]; s[9] = t[5]; s[13] = t[9];
        s[2] = t[10]; s[6] = t[14]; s[10] = t[2]; s[14] = t[6];
        s[3] = t[7]; s[7] = t[11]; s[11] = t[15]; s[15] = t[3];

        for b in &mut s {
            *b = AES_INV_SBOX[usize::from(*b)];
        }
        for i in 0..16 {
            s[i] ^= rk[round][i];
        }
        if round > 0 {
            for c in 0..4 {
                let i = c * 4;
                let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
                s[i] = gf_mul(a0, 14) ^ gf_mul(a1, 11) ^ gf_mul(a2, 13) ^ gf_mul(a3, 9);
                s[i + 1] = gf_mul(a0, 9) ^ gf_mul(a1, 14) ^ gf_mul(a2, 11) ^ gf_mul(a3, 13);
                s[i + 2] = gf_mul(a0, 13) ^ gf_mul(a1, 9) ^ gf_mul(a2, 14) ^ gf_mul(a3, 11);
                s[i + 3] = gf_mul(a0, 11) ^ gf_mul(a1, 13) ^ gf_mul(a2, 9) ^ gf_mul(a3, 14);
            }
        }
    }
    s
}

fn aes256_cbc_encrypt(key: &[u8; 32], iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    let rk = aes256_expand_key(key);
    let pad_len = 16 - (plaintext.len() % 16);
    let total = plaintext.len() + pad_len;
    let mut out = Vec::with_capacity(total);
    let mut prev = *iv;
    let mut off = 0usize;
    while off < total {
        let mut blk = [pad_len as u8; 16];
        for (i, slot) in blk.iter_mut().enumerate() {
            if off + i < plaintext.len() {
                *slot = plaintext[off + i];
            }
            *slot ^= prev[i];
        }
        let enc = aes256_encrypt_block(&rk, &blk);
        out.extend_from_slice(&enc);
        prev = enc;
        off += 16;
    }
    out
}

fn aes256_cbc_decrypt(key: &[u8; 32], iv: &[u8; 16], ciphertext: &[u8]) -> Option<Vec<u8>> {
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return None;
    }
    let rk = aes256_expand_key(key);
    let mut out = Vec::with_capacity(ciphertext.len());
    let mut prev = *iv;
    for chunk in ciphertext.as_chunks::<16>().0 {
        let mut dec = aes256_decrypt_block(&rk, chunk);
        for i in 0..16 {
            dec[i] ^= prev[i];
        }
        out.extend_from_slice(&dec);
        prev = *chunk;
    }
    let pad_len = usize::from(*out.last()?);
    if pad_len == 0 || pad_len > 16 || pad_len > out.len() {
        return None;
    }
    for &b in &out[out.len() - pad_len..] {
        if usize::from(b) != pad_len {
            return None;
        }
    }
    out.truncate(out.len() - pad_len);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_decode(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn rfc7748_x25519_test_vector() {
        let scalar: [u8; 32] = hex_decode("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4")
            .try_into()
            .unwrap();
        let point: [u8; 32] = hex_decode("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c")
            .try_into()
            .unwrap();
        let expected = hex_decode("c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552");
        assert_eq!(x25519(&scalar, &point).as_slice(), expected.as_slice());
    }

    #[test]
    fn rfc4231_hmac_sha256_test_vector() {
        let key = [0x0bu8; 20];
        let expected = hex_decode("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
        assert_eq!(hmac_sha256(&key, b"Hi There").as_slice(), expected.as_slice());
    }

    #[test]
    fn fips197_aes256_block_and_cbc_roundtrip() {
        let key: [u8; 32] = hex_decode("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f")
            .try_into()
            .unwrap();
        let pt: [u8; 16] = hex_decode("00112233445566778899aabbccddeeff").try_into().unwrap();
        let expected_ct = hex_decode("8ea2b7ca516745bfeafc49904b496089");
        let rk = aes256_expand_key(&key);
        let ct = aes256_encrypt_block(&rk, &pt);
        assert_eq!(ct.as_slice(), expected_ct.as_slice());
        assert_eq!(aes256_decrypt_block(&rk, &ct), pt);

        let iv = [0x42u8; 16];
        for len in [1usize, 15, 16, 17, 100] {
            let msg: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let enc = aes256_cbc_encrypt(&key, &iv, &msg);
            let dec = aes256_cbc_decrypt(&key, &iv, &enc).unwrap();
            assert_eq!(dec, msg);
        }
    }

    #[test]
    fn gns_v5_handshake_and_encrypted_snp_roundtrip() {
        let mut srv = GnsServer::new();
        let peer: SocketAddr = "127.0.0.1:41234".parse().unwrap();
        let client_cid = 0x3D35_AEE8u32;

        // 1. Client -> Server: padded 512-byte ChallengeRequest (0x20)
        let mut req = vec![GNS_MSG_CHALLENGE_REQUEST];
        pb_write_fixed32(&mut req, 1, client_cid);
        pb_write_fixed64(&mut req, 3, 123_456_789);
        pb_write_varint_field(&mut req, 4, u64::from(GNS_PROTOCOL_VERSION));
        req.resize(512, 0);
        assert!(srv.should_handle(peer, &req));

        let r1 = srv.on_udp_packet(peer, &req, 1.0);
        assert_eq!(r1.wire_replies.len(), 1);
        assert_eq!(r1.wire_replies[0][0], GNS_MSG_CHALLENGE_REPLY);
        let mut challenge = 0u64;
        for (k, v) in pb_parse_exact(&r1.wire_replies[0][1..]) {
            if let (2, PbVal::Fixed64(c)) = (k, v) {
                challenge = c;
            }
        }
        assert_ne!(challenge, 0);

        // 2. Client -> Server: ConnectRequest (0x22)
        let client_priv = [0x77u8; 32];
        let client_pub = x25519_public_key(&client_priv);
        let client_nonce = 0xDEAD_BEEF_CAFE_0001u64;
        let mut client_cert = Vec::new();
        pb_write_varint_field(&mut client_cert, 1, 1);
        pb_write_bytes_field(&mut client_cert, 2, &UNSIGNED_ED25519_PUBKEY);
        pb_write_fixed64(&mut client_cert, 4, 76561198000000123);
        pb_write_varint_field(&mut client_cert, 10, u64::from(ARK_APP_ID));
        let mut client_cert_signed = Vec::new();
        pb_write_bytes_field(&mut client_cert_signed, 4, &client_cert);

        let mut client_crypt_info = Vec::new();
        pb_write_varint_field(&mut client_crypt_info, 1, 1);
        pb_write_bytes_field(&mut client_crypt_info, 2, &client_pub);
        pb_write_fixed64(&mut client_crypt_info, 3, client_nonce);
        pb_write_varint_field(&mut client_crypt_info, 4, 1);
        let mut client_crypt_signed = Vec::new();
        pb_write_bytes_field(&mut client_crypt_signed, 1, &client_crypt_info);
        pb_write_bytes_field(&mut client_crypt_signed, 2, &[0u8; 64]);

        let mut conn_req = vec![GNS_MSG_CONNECT_REQUEST];
        pb_write_fixed32(&mut conn_req, 1, client_cid);
        pb_write_fixed64(&mut conn_req, 2, challenge);
        pb_write_fixed64(&mut conn_req, 3, 76561198000000123);
        pb_write_bytes_field(&mut conn_req, 4, &client_cert_signed);
        pb_write_fixed64(&mut conn_req, 5, 123_500_000);
        pb_write_bytes_field(&mut conn_req, 7, &client_crypt_signed);
        pb_write_varint_field(&mut conn_req, 8, u64::from(GNS_PROTOCOL_VERSION));

        let r2 = srv.on_udp_packet(peer, &conn_req, 1.05);
        assert!(srv.is_connected(peer));
        assert_eq!(r2.wire_replies.len(), 1);
        assert_eq!(r2.wire_replies[0][0], GNS_MSG_CONNECT_OK);

        // Parse ConnectOK on client side and derive matching client keys.
        let mut server_cid = 0u32;
        let mut server_cert_signed = &[][..];
        let mut server_crypt_signed = &[][..];
        for (k, v) in pb_parse_exact(&r2.wire_replies[0][1..]) {
            match (k, v) {
                (5, PbVal::Fixed32(c)) => server_cid = c,
                (7, PbVal::Bytes(b)) => server_crypt_signed = b,
                (8, PbVal::Bytes(b)) => server_cert_signed = b,
                _ => {}
            }
        }
        let server_cert = pb_parse_exact(server_cert_signed)
            .into_iter()
            .find_map(|(k, v)| match (k, v) { (4, PbVal::Bytes(b)) => Some(b), _ => None })
            .unwrap();
        let server_crypt_info = pb_parse_exact(server_crypt_signed)
            .into_iter()
            .find_map(|(k, v)| match (k, v) { (1, PbVal::Bytes(b)) => Some(b), _ => None })
            .unwrap();
        let mut server_pub = [0u8; 32];
        let mut server_nonce = 0u64;
        for (k, v) in pb_parse_exact(server_crypt_info) {
            match (k, v) {
                (2, PbVal::Bytes(b)) => server_pub.copy_from_slice(b),
                (3, PbVal::Fixed64(n)) => server_nonce = n,
                _ => {}
            }
        }
        let client_keys = derive_gns_v5_keys(
            &client_priv,
            &server_pub,
            client_nonce,
            server_nonce,
            client_cid,
            server_cid,
            server_cert,
            &client_cert,
            server_crypt_info,
            &client_crypt_info,
            false,
        );

        // 3. Client -> Server: encrypted SNP unreliable + reliable UE4 payloads
        let inner_ue4 = b"UE4_HELLO_PAYLOAD_TEST_1234";
        let mut snp = Vec::new();
        snp.push(0x37); // unreliable, last, 32-bit msgnum, size to end
        snp.extend_from_slice(&1u32.to_le_bytes());
        snp.extend_from_slice(inner_ue4);
        let mut iv = client_keys.send_iv;
        iv[0..8].copy_from_slice(&1u64.to_le_bytes());
        let ct = aes256_cbc_encrypt(&client_keys.send_key, &iv, &snp);
        let mut data_pkt = vec![0x80];
        data_pkt.extend_from_slice(&server_cid.to_le_bytes());
        data_pkt.extend_from_slice(&1u16.to_le_bytes());
        data_pkt.extend_from_slice(&ct);

        let r3 = srv.on_udp_packet(peer, &data_pkt, 1.10);
        assert_eq!(r3.payloads.len(), 1);
        assert_eq!(r3.payloads[0], inner_ue4);

        // 4. Server -> Client: wrap UE4 reply and decrypt on client side
        let reply_ue4 = b"UE4_CHALLENGE_REPLY_5678";
        let out_pkts = srv.wrap_outgoing(peer, reply_ue4, 1.11);
        assert_eq!(out_pkts.len(), 1);
        let wire = &out_pkts[0];
        assert_eq!(wire[0] & 0x80, 0x80);
        assert_eq!(u32::from_le_bytes(wire[1..5].try_into().unwrap()), client_cid);
        let seq = u16::from_le_bytes(wire[5..7].try_into().unwrap());
        assert_eq!(seq, 1);
        let mut recv_iv = client_keys.recv_iv;
        recv_iv[0..8].copy_from_slice(&u64::from(seq).to_le_bytes());
        let dec = aes256_cbc_decrypt(&client_keys.recv_key, &recv_iv, &wire[7..]).unwrap();
        // Skip 5-byte Ack frame (`0x90`, latest_rx=1, delay=0) + 5-byte unreliable header (`0x37`, msg_num=1)
        assert_eq!(dec[0], 0x90);
        assert_eq!(dec[5], 0x37);
        assert_eq!(&dec[10..], reply_ue4);
    }

    #[test]
    fn gns_v5_ark_plaintext_handshake_and_snp_roundtrip() {
        // Exact wire format emitted by ARK's stock `GameNetworkingSockets.dll`:
        // 0x20 + 2-byte LE pb_len + ChallengeRequest (padded to 512B),
        // 0x22 + ConnectRequest with empty `cert` (field 4) and `crypt` (field 7),
        // followed by plaintext SNP frames.
        let mut srv = GnsServer::new();
        let peer: SocketAddr = "127.0.0.1:41235".parse().unwrap();
        let client_cid = 0x4DF9_3D4Cu32;

        let mut pb = Vec::new();
        pb_write_fixed32(&mut pb, 1, client_cid);
        pb_write_fixed64(&mut pb, 3, 2_591_627_863_353);
        pb_write_varint_field(&mut pb, 4, 5);
        let mut req = vec![GNS_MSG_CHALLENGE_REQUEST];
        req.extend_from_slice(&(pb.len() as u16).to_le_bytes());
        req.extend_from_slice(&pb);
        req.resize(512, 0);

        let r1 = srv.on_udp_packet(peer, &req, 1.0);
        assert_eq!(r1.wire_replies.len(), 1);
        assert_eq!(r1.wire_replies[0][0], GNS_MSG_CHALLENGE_REPLY);
        let mut challenge = 0u64;
        for (k, v) in pb_parse_exact(&r1.wire_replies[0][1..]) {
            if let (2, PbVal::Fixed64(c)) = (k, v) {
                challenge = c;
            }
        }

        let mut conn_req = vec![GNS_MSG_CONNECT_REQUEST];
        pb_write_fixed32(&mut conn_req, 1, client_cid);
        pb_write_fixed64(&mut conn_req, 2, challenge);
        pb_write_fixed64(&mut conn_req, 3, 0);
        pb_write_bytes_field(&mut conn_req, 4, &[]); // empty cert
        pb_write_fixed64(&mut conn_req, 5, 2_591_627_863_500);
        pb_write_varint_field(&mut conn_req, 6, 0);
        pb_write_bytes_field(&mut conn_req, 7, &[]); // empty crypt
        pb_write_varint_field(&mut conn_req, 8, 5);

        let r2 = srv.on_udp_packet(peer, &conn_req, 1.05);
        assert!(srv.is_connected(peer));
        assert_eq!(r2.wire_replies.len(), 1);
        assert_eq!(r2.wire_replies[0][0], GNS_MSG_CONNECT_OK);
        let server_cid = pb_parse_exact(&r2.wire_replies[0][1..])
            .into_iter()
            .find_map(|(k, v)| match (k, v) { (5, PbVal::Fixed32(c)) => Some(c), _ => None })
            .unwrap();

        // Client -> Server: real `GameNetworkingSockets.dll` plaintext SNP packet:
        //   80 <server_cid:4> <seq=1:2> <stop_waiting 80 00> <unreliable 37 msg_num=1> <payload>
        let mut data_pkt = vec![0x80];
        data_pkt.extend_from_slice(&server_cid.to_le_bytes());
        data_pkt.extend_from_slice(&1u16.to_le_bytes());
        data_pkt.extend_from_slice(&[0x80, 0x00, 0x37]);
        data_pkt.extend_from_slice(&1u32.to_le_bytes());
        data_pkt.extend_from_slice(b"HELLO_ARK_UE4");

        let r3 = srv.on_udp_packet(peer, &data_pkt, 1.10);
        assert_eq!(r3.payloads, vec![b"HELLO_ARK_UE4".to_vec()]);

        let out = srv.wrap_outgoing(peer, b"WELCOME_ARK_UE4", 1.11);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0][0], 0x80);
        assert_eq!(&out[0][7..12], &[0x90, 0x01, 0x00, 0x00, 0x00]); // SNP ack frame
        assert_eq!(out[0][12], 0x37);
        assert_eq!(&out[0][17..], b"WELCOME_ARK_UE4");
    }
}

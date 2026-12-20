//! Built-in real loopback protocol smoke client for `ark-server`.
//!
//! Speaks real OS socket traffic against a live running `ark-server`:
//! 1. UDP UE 4.5 / ARK control handshake: `NMT_Hello` -> `NMT_Challenge` -> `NMT_Login`
//!    -> `NMT_ArkModInfo`* + `NMT_Welcome` -> `NMT_Netspeed` + `NMT_Join`.
//! 2. Receives real replicated `ChannelType::Actor` spawn/property bunches (`ShooterGameState`,
//!    `ShooterPlayerController`, `PlayerPawnTest_Male_C`, world dinos).
//! 3. Sends a real `ServerMove` RPC bunch on the player pawn actor channel and verifies the
//!    server's `ClientAckGoodMove` / `ClientAdjustPosition` RPC response.
//! 4. Queries real UDP Steam `A2S_INFO`, `A2S_PLAYER`, and `A2S_RULES` (with challenge tokens
//!    and Valve `FF FF FF FE` split-packet reassembly).
//! 5. Executes real TCP Source RCON commands (`ListPlayers`, `SaveWorld`, `ServerChat`, `GetChat`).

use ark_server_net::a2s::{SINGLE_HEADER, SPLIT_HEADER, parse_a2s_info};
use ark_server_net::actor_channel::{ActorChannel, ActorSpawnHeader, ContentBlockHeader};
use ark_server_net::bitstream::{BitReader, Guid, NetName, UniqueNetIdRepl, Vec3 as NetVec3};
use ark_server_net::control::{ControlMessage, HandshakeConfig};
use ark_server_net::netguid::{NetGuidCache, NetworkGuid, PackageMapClient};
use ark_server_net::packet::{CONTROL_CHANNEL_INDEX, ChannelType, NetConnection};
use ark_server_net::rcon::rcon_client_command;
use ark_server_net::replayout::PropValue;
use ark_server_net::stock_layouts::{CHARACTER_MOVEMENT_COMPONENT, SHOOTER_CHARACTER};
use std::collections::BTreeMap;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

/// Detailed results returned by [`run_smoke_client`].
#[derive(Clone, Debug)]
pub struct SmokeReport {
    pub welcome_map: String,
    pub mod_infos_received: usize,
    pub replicated_actor_bunches: usize,
    pub player_pawn_guid: Option<NetworkGuid>,
    pub server_move_ack_received: bool,
    pub a2s_server_name: String,
    pub a2s_map_name: String,
    pub a2s_player_count: usize,
    pub a2s_rules_count: usize,
    pub rcon_list_players: String,
    pub rcon_save_world: String,
    pub rcon_chat_echo: String,
}

/// Executes the full live UDP + A2S + RCON end-to-end smoke verification against a bound server.
pub fn run_smoke_client(
    game_addr: SocketAddr,
    query_addr: SocketAddr,
    rcon_addr: Option<SocketAddr>,
    rcon_password: &str,
    server_password: Option<&str>,
    expected_map: &str,
    expected_mods: &[u64],
) -> Result<SmokeReport, String> {
    let sock = UdpSocket::bind("127.0.0.1:0").map_err(|e| format!("bind client UDP: {e}"))?;
    sock.connect(game_addr)
        .map_err(|e| format!("connect client UDP to {game_addr}: {e}"))?;
    sock.set_read_timeout(Some(Duration::from_millis(25)))
        .map_err(|e| format!("set UDP read timeout: {e}"))?;

    let mut conn = NetConnection::new();
    let mut pm = PackageMapClient::new();
    let mut guid_cache = NetGuidCache::new();
    let char_layout = SHOOTER_CHARACTER.build_rep_layout();
    let move_cache = CHARACTER_MOVEMENT_COMPONENT.build_class_net_cache();
    let default_cfg = HandshakeConfig::default();
    let started = Instant::now();
    let deadline = started + Duration::from_secs(10);

    let mod_csv: String = expected_mods
        .iter()
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let client_info = if mod_csv.is_empty() {
        "OpenARKSmokeClient".to_string()
    } else {
        format!("Mods={mod_csv}")
    };

    // 1. Send `NMT_Hello`
    conn.send_bunch(
        ControlMessage::Hello {
            is_little_endian: 1,
            client_info,
            remote_network_version: default_cfg.network_version,
            remote_network_features: default_cfg.network_features,
            checksum_guid: Guid::ZERO,
            client_checksum: 0,
        }
        .to_bunch(true),
    )?;
    flush_to_socket(&sock, &mut conn, started)?;

    let mut got_challenge = false;
    let mut welcome_map = String::new();
    let mut mod_infos_received = 0usize;
    let mut sent_join = false;
    let mut replicated_actor_bunches = 0usize;
    let mut pawn_channel_idx: Option<u32> = None;
    let mut pawn_guid: Option<NetworkGuid> = None;
    let mut move_comp_guid: Option<NetworkGuid> = None;
    let mut move_comp_class_guid: Option<NetworkGuid> = None;
    let mut move_timestamps = Vec::new();
    let mut next_move = started;
    let mut server_move_ack_received = false;

    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        match sock.recv(&mut buf) {
            Ok(n) => {
                let now = started.elapsed().as_secs_f64();
                let res = conn.received_packet(&buf[..n], now)?;
                for bunch in res.delivered_bunches {
                    if bunch.ch_index == CONTROL_CHANNEL_INDEX
                        && bunch.ch_type == ChannelType::Control
                    {
                        for msg in ControlMessage::decode_bunch(&bunch)? {
                            match msg {
                                ControlMessage::Challenge { .. } if !got_challenge => {
                                    got_challenge = true;
                                    let mut url = format!("/{expected_map}?Name=SmokeSurvivor");
                                    if let Some(pw) = server_password
                                        && !pw.is_empty()
                                    {
                                        url.push_str(&format!("?Password={pw}"));
                                    }
                                    conn.send_bunch(
                                        ControlMessage::Login {
                                            client_response: "OK".into(),
                                            request_url: url,
                                            unique_id: UniqueNetIdRepl::steam(76561198000000042),
                                            flags: 0,
                                        }
                                        .to_bunch(false),
                                    )?;
                                    flush_to_socket(&sock, &mut conn, started)?;
                                }
                                ControlMessage::ArkModInfo { .. } => {
                                    mod_infos_received += 1;
                                }
                                ControlMessage::Welcome { level_name, .. } if !sent_join => {
                                    welcome_map = level_name;
                                    sent_join = true;
                                    conn.send_bunch(
                                        ControlMessage::Netspeed { net_speed: 65_536 }
                                            .to_bunch(false),
                                    )?;
                                    conn.send_bunch(
                                        ControlMessage::Join { join_token: 42 }.to_bunch(false),
                                    )?;
                                    flush_to_socket(&sock, &mut conn, started)?;
                                }
                                ControlMessage::Failure { error_msg } => {
                                    return Err(format!("server rejected handshake: {error_msg}"));
                                }
                                _ => {}
                            }
                        }
                    } else if bunch.ch_type == ChannelType::Actor {
                        replicated_actor_bunches += 1;
                        if let Ok(mut r) = bunch.reader() {
                            if bunch.has_guids {
                                let _ = pm.read_export_block(&mut r, &mut guid_cache);
                            }
                            if bunch.has_must_be_mapped_guids
                                && let Ok(cnt) = r.read_u16()
                            {
                                for _ in 0..cnt {
                                    let _ = r.read_u32();
                                }
                            }
                            let mut cur_actor = pawn_guid.unwrap_or(NetworkGuid::INVALID);
                            if bunch.open
                                && let Ok(spawn) =
                                    ActorSpawnHeader::read_from(&mut r, &mut pm, &mut guid_cache)
                            {
                                cur_actor = spawn.actor_guid;
                                let path = guid_cache.full_path(spawn.actor_guid);
                                if pawn_guid.is_none()
                                    && path.as_deref().is_some_and(|p| {
                                        crate::cdo_compiler::name_has_any_token(
                                            p,
                                            &["ShooterCharacter_", "PlayerPawn_"],
                                        )
                                    })
                                {
                                    pawn_guid = Some(spawn.actor_guid);
                                    pawn_channel_idx = Some(bunch.ch_index);
                                }
                            }
                            if pawn_channel_idx == Some(bunch.ch_index) {
                                while r.bits_left() >= 2 {
                                    let Ok(hdr) = ContentBlockHeader::read_from(
                                        &mut r,
                                        cur_actor,
                                        &mut pm,
                                        &mut guid_cache,
                                    ) else {
                                        break;
                                    };
                                    if hdr.is_deleted_subobject() {
                                        continue;
                                    }
                                    let Ok(payload_bits) = r.read_int_packed() else {
                                        break;
                                    };
                                    let Ok(payload_bytes) = r.read_bits(payload_bits as usize) else {
                                        break;
                                    };
                                    if !hdr.is_actor {
                                        let sub_path = guid_cache.full_path(hdr.target_guid);
                                        if move_comp_guid.is_none()
                                            && sub_path.as_deref().is_some_and(|p| {
                                                crate::cdo_compiler::name_has_token(p, "CharMoveComp")
                                            })
                                        {
                                            move_comp_guid = Some(hdr.target_guid);
                                            move_comp_class_guid = Some(hdr.subobject_class_guid);
                                        }
                                        if !hdr.has_rep_layout
                                            && move_comp_guid == Some(hdr.target_guid)
                                            && let Ok(mut pr) =
                                                BitReader::new(&payload_bytes, payload_bits as usize)
                                            && let Ok(rpc) =
                                                move_cache.decode_rpc(&mut pr, &mut pm, &mut guid_cache)
                                            && (rpc.function_name == "ClientAckGoodMove"
                                                || rpc.function_name == "ClientAdjustPosition"
                                                || rpc.function_name
                                                    == "ClientVeryShortAdjustPosition")
                                            && matches!(rpc.args.first(), Some(PropValue::Float(ts)) if move_timestamps.contains(ts))
                                        {
                                            server_move_ack_received = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                // Flush ACKs back to server.
                flush_to_socket(&sock, &mut conn, started)?;
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => return Err(format!("client UDP recv: {e}")),
        }

        // Join traffic can saturate the first pass and legitimately drop
        // ClientAckGoodMove. Continue sending distinct moves like a client
        // and require a reply for an actual timestamp on this component.
        if !server_move_ack_received && Instant::now() >= next_move
            && let (Some(ch_idx), Some(pg), Some(mg), Some(_mcls)) =
                (pawn_channel_idx, pawn_guid, move_comp_guid, move_comp_class_guid)
        {
            let timestamp = (move_timestamps.len() + 1) as f32 / 30.0;
            move_timestamps.push(timestamp);
            next_move = Instant::now() + Duration::from_secs_f64(1.0 / 30.0);
            let ch = ActorChannel::new(ch_idx, pg, &char_layout);
            let args = vec![
                PropValue::Float(timestamp),
                PropValue::Vector(NetVec3::new(100.0, 0.0, 0.0)),
                PropValue::Vector(NetVec3::new(10.0, 0.0, 96.0)),
                PropValue::Byte(0),
                PropValue::Byte(0),
                PropValue::UInt32(0),
                PropValue::Object(NetworkGuid::INVALID),
                PropValue::Name(NetName::Hardcoded(0)),
                PropValue::Byte(1),
            ];
            let (bunch, _) = ch.build_client_subobject_rpc_bunch(
                &move_cache,
                mg,
                "ServerMove",
                &args,
                &mut pm,
                &guid_cache,
            )?;
            conn.send_bunch(bunch)?;
            flush_to_socket(&sock, &mut conn, started)?;
        }

        if sent_join && replicated_actor_bunches >= 2 && server_move_ack_received {
            break;
        }
    }

    if welcome_map.is_empty() {
        return Err("UDP handshake timed out before NMT_Welcome".into());
    }
    if !welcome_map
        .to_ascii_lowercase()
        .contains(&expected_map.to_ascii_lowercase())
    {
        return Err(format!(
            "NMT_Welcome map '{welcome_map}' did not contain expected map '{expected_map}'"
        ));
    }
    if mod_infos_received < expected_mods.len() {
        return Err(format!(
            "expected >= {} NMT_ArkModInfo messages, got {mod_infos_received}",
            expected_mods.len()
        ));
    }
    if replicated_actor_bunches == 0 {
        return Err("received 0 replicated actor bunches after NMT_Join".into());
    }
    if !server_move_ack_received {
        return Err("did not receive ServerMove reconciliation RPC from server".into());
    }

    // 2. Query real UDP A2S_INFO, A2S_PLAYER, and A2S_RULES
    let (a2s_info, a2s_players, a2s_rules) = query_a2s_all(query_addr)?;
    if !a2s_info.map_name.eq_ignore_ascii_case(expected_map) {
        return Err(format!(
            "A2S_INFO map '{}' != expected '{expected_map}'",
            a2s_info.map_name
        ));
    }
    if a2s_players.is_empty() {
        return Err("A2S_PLAYER returned 0 players after SmokeSurvivor joined".into());
    }
    for (idx, mod_id) in expected_mods.iter().enumerate() {
        let key = format!("MOD{idx}_s");
        let val = a2s_rules
            .get(&key)
            .ok_or_else(|| format!("A2S_RULES missing {key}"))?;
        if !val.starts_with(&mod_id.to_string()) {
            return Err(format!("A2S_RULES {key}='{val}' did not start with {mod_id}"));
        }
    }

    // 3. Execute real TCP Source RCON (`ListPlayers`, `SaveWorld`, `ServerChat`, `GetChat`)
    let (rcon_list_players, rcon_save_world, rcon_chat_echo) = if let Some(addr) = rcon_addr {
        let timeout = Duration::from_secs(4);
        let lp = rcon_client_command(addr, rcon_password, "ListPlayers", timeout)?;
        if !crate::cdo_compiler::name_has_any_token(&lp, &["SmokeSurvivor", "76561198000000042"]) {
            return Err(format!("RCON ListPlayers missing SmokeSurvivor: '{lp}'"));
        }
        let sw = rcon_client_command(addr, rcon_password, "SaveWorld", timeout)?;
        if !crate::cdo_compiler::name_has_token(&sw, "World Saved") {
            return Err(format!("RCON SaveWorld unexpected reply: '{sw}'"));
        }
        let _ = rcon_client_command(addr, rcon_password, "ServerChat SmokePing", timeout)?;
        let gc = rcon_client_command(addr, rcon_password, "GetChat", timeout)?;
        if !crate::cdo_compiler::name_has_token(&gc, "SmokePing") {
            return Err(format!("RCON GetChat missing SmokePing: '{gc}'"));
        }
        (lp, sw, gc)
    } else {
        (String::new(), String::new(), String::new())
    };

    Ok(SmokeReport {
        welcome_map,
        mod_infos_received,
        replicated_actor_bunches,
        player_pawn_guid: pawn_guid,
        server_move_ack_received,
        a2s_server_name: a2s_info.server_name,
        a2s_map_name: a2s_info.map_name,
        a2s_player_count: a2s_players.len(),
        a2s_rules_count: a2s_rules.len(),
        rcon_list_players,
        rcon_save_world,
        rcon_chat_echo,
    })
}

fn flush_to_socket(
    sock: &UdpSocket,
    conn: &mut NetConnection,
    started: Instant,
) -> Result<(), String> {
    let now = started.elapsed().as_secs_f64();
    for (_pid, pkt) in conn.flush_net(now) {
        sock.send(&pkt)
            .map_err(|e| format!("client UDP send: {e}"))?;
    }
    Ok(())
}

type A2sQueryBundle = (
    ark_server_net::a2s::ParsedA2sInfo,
    Vec<String>,
    BTreeMap<String, String>,
);

fn query_a2s_all(query_addr: SocketAddr) -> Result<A2sQueryBundle, String> {
    let raw = a2s_query(query_addr, b'T')?;
    let info = parse_a2s_info(&raw).ok_or_else(|| "failed to parse A2S_INFO reply".to_string())?;

    // A2S_PLAYER (challenge -> response)
    let player_payload = a2s_query(query_addr, b'U')?;
    let players = parse_a2s_players(&player_payload)?;

    // A2S_RULES (challenge -> response, supports Valve split packets)
    let rules_payload = a2s_query(query_addr, b'V')?;
    let rules = parse_a2s_rules(&rules_payload)?;

    Ok((info, players, rules))
}

// Discovery is UDP. Retry only a lost datagram, never a malformed reply.
// Each attempt has its own port so a late split packet or challenge from
// another transaction cannot be mistaken for the current response.
fn a2s_query(query_addr: SocketAddr, kind: u8) -> Result<Vec<u8>, String> {
    for attempt in 1..=3 {
        match a2s_attempt(query_addr, kind) {
            Ok(reply) => return Ok(reply),
            Err(e) if attempt < 3 && matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                eprintln!("smoke: A2S {} attempt {attempt} timed out", char::from(kind));
            }
            Err(e) => return Err(format!("A2S {} attempt {attempt}: {e}", char::from(kind))),
        }
    }
    unreachable!()
}

fn a2s_attempt(query_addr: SocketAddr, kind: u8) -> std::io::Result<Vec<u8>> {
    let sock = UdpSocket::bind("127.0.0.1:0")?;
    sock.connect(query_addr)?;
    sock.set_read_timeout(Some(Duration::from_secs(1)))?;
    let mut req = if kind == b'T' {
        b"\xff\xff\xff\xffTSource Engine Query\0".to_vec()
    } else {
        vec![0xFF, 0xFF, 0xFF, 0xFF, kind, 0xFF, 0xFF, 0xFF, 0xFF]
    };
    sock.send(&req)?;
    let first = recv_a2s_response(&sock)?;
    if first.len() >= 9 && first[..4] == SINGLE_HEADER && first[4] == b'A' {
        if kind == b'T' {
            req.extend_from_slice(&first[5..9]);
        } else {
            req[5..9].copy_from_slice(&first[5..9]);
        }
        sock.send(&req)?;
        recv_a2s_response(&sock)
    } else {
        Ok(first)
    }
}

fn recv_a2s_response(sock: &UdpSocket) -> std::io::Result<Vec<u8>> {
    let mut buf = [0u8; 4096];
    let n = sock.recv(&mut buf)?;
    let first = &buf[..n];
    if first.len() >= 12 && first[..4] == SPLIT_HEADER {
        let total = first[8] as usize;
        let part_idx = first[9] as usize;
        let mut parts: Vec<Option<Vec<u8>>> = vec![None; total.max(1)];
        if part_idx < parts.len() {
            parts[part_idx] = Some(first[12..].to_vec());
        }
        let mut received = 1usize;
        while received < total {
            let m = sock.recv(&mut buf)?;
            let pkt = &buf[..m];
            if pkt.len() >= 12 && pkt[..4] == SPLIT_HEADER {
                let idx = pkt[9] as usize;
                if idx < parts.len() && parts[idx].is_none() {
                    parts[idx] = Some(pkt[12..].to_vec());
                    received += 1;
                }
            }
        }
        let mut full = Vec::new();
        for p in parts.into_iter().flatten() {
            full.extend_from_slice(&p);
        }
        Ok(full)
    } else {
        Ok(first.to_vec())
    }
}

fn parse_a2s_players(pkt: &[u8]) -> Result<Vec<String>, String> {
    let mut d = pkt
        .strip_prefix(b"\xff\xff\xff\xffD")
        .ok_or("invalid A2S_PLAYER header")?;
    let count = *d.first().ok_or("A2S_PLAYER missing count")? as usize;
    d = &d[1..];
    let mut names = Vec::with_capacity(count);
    for _ in 0..count {
        if d.is_empty() {
            break;
        }
        d = &d[1..]; // index
        let nul = d.iter().position(|&b| b == 0).ok_or("unterminated player name")?;
        let name = String::from_utf8_lossy(&d[..nul]).into_owned();
        d = &d[nul + 1..];
        if d.len() < 8 {
            return Err("truncated A2S_PLAYER score/duration".into());
        }
        d = &d[8..];
        names.push(name);
    }
    Ok(names)
}

fn parse_a2s_rules(pkt: &[u8]) -> Result<BTreeMap<String, String>, String> {
    let mut d = pkt
        .strip_prefix(b"\xff\xff\xff\xffE")
        .ok_or("invalid A2S_RULES header")?;
    if d.len() < 2 {
        return Err("A2S_RULES missing count".into());
    }
    let count = u16::from_le_bytes([d[0], d[1]]) as usize;
    d = &d[2..];
    let mut out = BTreeMap::new();
    for _ in 0..count {
        let k_nul = d.iter().position(|&b| b == 0).ok_or("unterminated rule key")?;
        let k = String::from_utf8_lossy(&d[..k_nul]).into_owned();
        d = &d[k_nul + 1..];
        let v_nul = d.iter().position(|&b| b == 0).ok_or("unterminated rule val")?;
        let v = String::from_utf8_lossy(&d[..v_nul]).into_owned();
        d = &d[v_nul + 1..];
        out.insert(k, v);
    }
    Ok(out)
}

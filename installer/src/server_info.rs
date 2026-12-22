//! Steam A2S_INFO from a server selected from ARK history or the configured cluster,
//! plus the optional stream origin a server advertises in A2S_RULES (`ARKSTREAM_s`).
use crate::launcher::Server;
use ark_contracts::friends::{ARKWL_A2S_KEY, FriendsAdvertise};
use ark_contracts::stream_origin::{STEAM_A2S_STREAM_ORIGIN_KEY, StreamOriginAdvertisement};
use std::{
    net::UdpSocket,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
/// Bounded wait for the A2S_RULES reply after A2S_INFO has already succeeded.
const RULES_TIMEOUT: Duration = Duration::from_millis(1600);
/// At most this many challenge (`A`) round trips while asking for A2S_RULES.
const MAX_CHALLENGE_ROUNDS: usize = 2;
/// Bounds on split-reply reassembly mirroring Steam's query protocol.
const MAX_SPLIT_PARTS: usize = 16;
const MAX_RULES_REPLY_LEN: usize = 64 * 1024;
#[derive(Debug, Clone)]
pub struct Info {
    /// The server's own name.
    pub name: String,
    pub map: String,
    pub players: u8,
    pub max: u8,
    pub ping: u128,
    pub locked: bool,
    /// Stream origin advertised via A2S_RULES `ARKSTREAM_s`, when the server sends one.
    pub origin: Option<ark_contracts::stream_origin::StreamOriginAdvertisement>,
    /// Workshop mods advertised via A2S_RULES `MOD<n>_s` in the same reply
    /// (seeded from the on-disk cache so repeat views paint at once).
    pub mods: Vec<steam_content::modcache::AdvertisedMod>,
    /// Cluster friends-list salt advertised via A2S_RULES `ARKWL_s` (`v1|<salt>`), when active.
    pub friends_list: Option<FriendsAdvertise>,
}

fn take_string<'a>(data: &mut &'a [u8]) -> Option<&'a str> {
    let end = data.iter().position(|&b| b == 0)?;
    let name = std::str::from_utf8(&data[..end]).ok()?;
    *data = &data[end + 1..];
    Some(name)
}
fn parse(packet: &[u8], ping: u128) -> Option<Info> {
    let mut data = packet.strip_prefix(b"\xff\xff\xff\xffI")?.get(1..)?;
    let name: String = take_string(&mut data)?.chars().filter(|c| !c.is_control()).take(120).collect();
    let map = take_string(&mut data)?;
    take_string(&mut data)?;
    take_string(&mut data)?;
    let fixed = data.get(..8)?;
    Some(Info {
        name,
        map: match map {
            "TheIsland" => "The Island",
            "Aberration_P" => "Aberration",
            "Genesis" => "Genesis",
            "Gen2" => "Genesis 2",
            "ScorchedEarth_P" => "Scorched Earth",
            "TheCenter" => "The Center",
            other => other,
        }
        .chars()
        .filter(|c| !c.is_control())
        .take(48)
        .collect(),
        players: fixed[2],
        max: fixed[3],
        locked: fixed[7] != 0,
        ping,
        origin: None,
        mods: Vec::new(),
        friends_list: None,
    })
}
/// Extracts the validated `ARKSTREAM_s` advertisement from a single A2S_RULES reply:
/// `\xff\xff\xff\xffE`, a little-endian rule count, then that many null-terminated
/// key/value string pairs. Truncated replies simply yield `None`.
/// Single pass over one A2S_RULES reply extracting BOTH the stream origin
/// (`ARKSTREAM_s`) and the advertised workshop mods (`MOD<n>_s`), so the
/// Servers tab never throws away the mod list it already downloaded.
/// Truncation yields whatever was fully parsed before it.
pub(crate) fn parse_rules_all(
    packet: &[u8],
) -> (
    Option<StreamOriginAdvertisement>,
    Vec<steam_content::modcache::AdvertisedMod>,
    Option<FriendsAdvertise>,
) {
    use steam_content::modcache::AdvertisedMod;
    let Some(mut data) = packet.strip_prefix(b"\xff\xff\xff\xffE").and_then(|d| d.get(2..)) else {
        return (None, Vec::new(), None);
    };
    let mut origin = None;
    let mut mods: Vec<AdvertisedMod> = Vec::new();
    let mut friends_list = None;
    while let (Some(key), Some(value)) = (take_string(&mut data), take_string(&mut data)) {
        if origin.is_none() && key.eq_ignore_ascii_case(STEAM_A2S_STREAM_ORIGIN_KEY) {
            origin = StreamOriginAdvertisement::decode_payload(value);
            continue;
        }
        if friends_list.is_none() && key.eq_ignore_ascii_case(ARKWL_A2S_KEY) {
            friends_list = FriendsAdvertise::decode_a2s(value);
            continue;
        }
        let k = key.to_ascii_uppercase();
        if k.starts_with("MOD") && k.ends_with("_S") && k[3..k.len() - 2].chars().all(|c| c.is_ascii_digit()) {
            let (id_s, hash) = value.split_once(':').unwrap_or((value, ""));
            if let Some(id) = id_s.parse::<u64>().ok().filter(|&id| id > 0) {
                if !mods.iter().any(|m| m.id == id) {
                    mods.push(AdvertisedMod::new(id, hash));
                }
            }
        }
    }
    (origin, mods, friends_list)
}

pub(crate) fn parse_rules(
    packet: &[u8],
) -> (Option<StreamOriginAdvertisement>, Vec<steam_content::modcache::AdvertisedMod>) {
    let (origin, mods, _) = parse_rules_all(packet);
    (origin, mods)
}

pub fn parse_rules_friends_list(packet: &[u8]) -> Option<FriendsAdvertise> {
    parse_rules_all(packet).2
}

/// What an ASE server says about its world in A2S_RULES.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub pve: Option<bool>,
    /// In-game day.
    pub day: Option<u32>,
    pub battleye: Option<bool>,
    pub official: bool,
    /// The server runs OpenARK (`ARKPAYLOAD_i`).
    pub openark: bool,
}

pub fn parse_facts(packet: &[u8]) -> Facts {
    let mut facts = Facts::default();
    let Some(mut data) = packet.strip_prefix(b"\xff\xff\xff\xffE").and_then(|d| d.get(2..)) else {
        return facts;
    };
    let flag = |v: &str| v == "1" || v.eq_ignore_ascii_case("true");
    while let (Some(key), Some(value)) = (take_string(&mut data), take_string(&mut data)) {
        match key {
            "SESSIONISPVE_i" => facts.pve = Some(flag(value)),
            "DayTime_s" => facts.day = value.parse().ok(),
            "SERVERUSESBATTLEYE_b" => facts.battleye = Some(flag(value)),
            "OFFICIALSERVER_i" => facts.official = flag(value),
            "ARKPAYLOAD_i" => facts.openark = true,
            _ => {}
        }
    }
    facts
}

/// One A2S_RULES reply: stream origin, required mods, friends list and world facts.
pub struct World {
    pub origin: Option<StreamOriginAdvertisement>,
    pub mods: Vec<steam_content::modcache::AdvertisedMod>,
    pub friends_list: Option<FriendsAdvertise>,
    pub facts: Facts,
}

pub fn query_world(server: &Server) -> Option<World> {
    let packet = query_rules(&connect(server)?, RULES_TIMEOUT)?;
    let (origin, mods, friends_list) = parse_rules_all(&packet);
    Some(World { origin, mods, friends_list, facts: parse_facts(&packet) })
}

fn parse_rules_origin(packet: &[u8]) -> Option<StreamOriginAdvertisement> {
    parse_rules(packet).0
}

#[derive(Debug, PartialEq, Eq)]
enum SplitFeed {
    Pending,
    Complete(Vec<u8>),
    Invalid,
}

/// Reassembles a Steam split reply (`\xff\xff\xff\xfe`, message id, part count,
/// part number, part size, payload). Compressed replies (message id with its high
/// bit set), inconsistent or duplicate parts, and oversized replies are rejected
/// rather than guessed at; the caller treats any of those as "no origin".
struct SplitReply {
    id: i32,
    parts: Vec<Option<Vec<u8>>>,
    have: usize,
    len: usize,
}

fn feed_split(state: &mut Option<SplitReply>, packet: &[u8]) -> SplitFeed {
    let Some(payload) = packet.get(12..) else {
        return SplitFeed::Invalid;
    };
    let id = i32::from_le_bytes(packet[4..8].try_into().unwrap());
    let total = usize::from(packet[8]);
    let number = usize::from(packet[9]);
    if id < 0 || total == 0 || total > MAX_SPLIT_PARTS || number >= total || payload.is_empty() {
        return SplitFeed::Invalid;
    }
    let reply = match state {
        Some(reply) if reply.id == id && reply.parts.len() == total => reply,
        Some(_) => return SplitFeed::Invalid,
        None => {
            *state = Some(SplitReply {
                id,
                parts: vec![None; total],
                have: 0,
                len: 0,
            });
            state.as_mut().unwrap()
        }
    };
    if reply.parts[number].is_some() {
        return SplitFeed::Invalid;
    }
    reply.len += payload.len();
    if reply.len > MAX_RULES_REPLY_LEN {
        return SplitFeed::Invalid;
    }
    reply.parts[number] = Some(payload.to_vec());
    reply.have += 1;
    if reply.have < reply.parts.len() {
        return SplitFeed::Pending;
    }
    let mut full = Vec::with_capacity(reply.len);
    for part in reply.parts.iter_mut() {
        full.extend_from_slice(&part.take().unwrap());
    }
    *state = None;
    SplitFeed::Complete(full)
}

/// Asks A2S_RULES on the already-connected socket and returns the advertised origin,
/// if any. Every failure path returns `None` so a successful A2S_INFO is kept.
fn query_origin(sock: &UdpSocket, timeout: Duration) -> Option<StreamOriginAdvertisement> {
    parse_rules_origin(&query_rules(sock, timeout)?)
}

/// One A2S_RULES round trip returning origin, mods, and optional friends-list advertisement;
/// the mods half is `None` when no reply arrived at all (so callers keep any cached seed).
fn query_rules_details(
    sock: &UdpSocket,
    timeout: Duration,
) -> (
    Option<StreamOriginAdvertisement>,
    Option<Vec<steam_content::modcache::AdvertisedMod>>,
    Option<FriendsAdvertise>,
) {
    match query_rules(sock, timeout) {
        Some(packet) => {
            let (origin, mods, friends) = parse_rules_all(&packet);
            (origin, Some(mods), friends)
        }
        None => (None, None, None),
    }
}

fn query_rules_both(
    sock: &UdpSocket,
    timeout: Duration,
) -> (Option<StreamOriginAdvertisement>, Option<Vec<steam_content::modcache::AdvertisedMod>>) {
    let (origin, mods, _) = query_rules_details(sock, timeout);
    (origin, mods)
}

/// Queries A2S_RULES on its own socket and returns the advertised cluster friends-list salt, if any.
pub fn query_friends_list(server: &Server) -> Option<FriendsAdvertise> {
    let sock = connect(server)?;
    query_rules_details(&sock, RULES_TIMEOUT).2
}

/// Workshop mod ids an ASE server requires, from its `MOD<n>_s` rules (`"<id>:<hash>"`).
/// Empty when the server has no mods or does not answer.
pub fn query_server_mods(server: &Server) -> Vec<u64> {
    query_server_advertised(server).into_iter().map(|m| m.id).collect()
}

/// The server's required mods with their advertised GUID hashes (Stage 59):
/// the hash is what a join version-checks the on-disk copy against, so it is
/// kept instead of being split away.
pub fn query_server_advertised(server: &Server) -> Vec<steam_content::modcache::AdvertisedMod> {
    connect(server)
        .and_then(|sock| query_rules(&sock, RULES_TIMEOUT))
        .map(|p| parse_rules_advertised(&p))
        .unwrap_or_default()
}

#[cfg(test)]
fn parse_rules_mods(packet: &[u8]) -> Vec<u64> {
    parse_rules_advertised(packet).into_iter().map(|m| m.id).collect()
}

fn parse_rules_advertised(packet: &[u8]) -> Vec<steam_content::modcache::AdvertisedMod> {
    parse_rules(packet).1
}

/// `%LOCALAPPDATA%\OpenARK\server-mods-cache.json`: the last advertised mod
/// list per server, so a repeat join starts its mod check at once instead of
/// waiting on A2S_RULES (the payload re-checks in-game either way).
fn server_mods_cache_path() -> Option<std::path::PathBuf> {
    Some(crate::app_data_dir()?.join("server-mods-cache.json"))
}

fn read_server_mods_cache() -> std::collections::BTreeMap<String, Vec<steam_content::modcache::AdvertisedMod>> {
    let Some(path) = server_mods_cache_path() else { return Default::default() };
    let Ok(bytes) = std::fs::read(path) else { return Default::default() };
    let Ok(serde_json::Value::Object(rows)) = serde_json::from_slice(&bytes) else {
        return Default::default();
    };
    let mut out: std::collections::BTreeMap<String, Vec<steam_content::modcache::AdvertisedMod>> = Default::default();
    for (key, row) in rows {
        let Some(list) = row.get("mods").and_then(|m| m.as_array()) else { continue };
        let mods: Vec<steam_content::modcache::AdvertisedMod> = list
            .iter()
            .filter_map(|m| {
                let id = m.get("id")?.as_u64()?;
                let hash = m.get("hash")?.as_str().unwrap_or("");
                Some(steam_content::modcache::AdvertisedMod::new(id, hash))
            })
            .collect();
        if !mods.is_empty() {
            out.insert(key, mods);
        }
    }
    out
}

/// The mod list `server` advertised last time (empty when never recorded).
pub fn cached_server_mods(server: &Server) -> Vec<steam_content::modcache::AdvertisedMod> {
    read_server_mods_cache().get(&server.key()).cloned().unwrap_or_default()
}

pub fn remember_server_mods(server: &Server, mods: &[steam_content::modcache::AdvertisedMod]) {
    if mods.is_empty() {
        return;
    }
    let Some(path) = server_mods_cache_path() else { return };
    let mut rows = read_server_mods_cache();
    rows.insert(server.key(), mods.to_vec());
    let at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let json: std::collections::BTreeMap<&str, serde_json::Value> = rows
        .iter()
        .map(|(k, v)| {
            (
                k.as_str(),
                serde_json::json!({"at": at, "mods": v.iter().map(|m| serde_json::json!({"id": m.id, "hash": m.hash})).collect::<Vec<_>>()}),
            )
        })
        .collect();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, serde_json::to_vec(&json).unwrap_or_default());
}

/// Advertised mods for a join: the cached list at once (a background query
/// refreshes it for next time), or a fresh query on the first join to a
/// server. A dead/slow A2S_RULES reply then costs a repeat join nothing.
pub fn query_server_advertised_cached(server: &Server) -> Vec<steam_content::modcache::AdvertisedMod> {
    let cached = cached_server_mods(server);
    if !cached.is_empty() {
        let server = server.clone();
        std::thread::spawn(move || {
            let fresh = query_server_advertised(&server);
            remember_server_mods(&server, &fresh);
        });
        return cached;
    }
    let fresh = query_server_advertised(server);
    remember_server_mods(server, &fresh);
    fresh
}

/// One complete A2S_RULES reply (split replies reassembled). Bounded by `timeout`
/// overall and by `MAX_CHALLENGE_ROUNDS` challenge round trips.
fn query_rules(sock: &UdpSocket, timeout: Duration) -> Option<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut request = b"\xff\xff\xff\xffV\xff\xff\xff\xff".to_vec();
    let mut challenges = 0;
    let mut split: Option<SplitReply> = None;
    let mut buf = [0u8; 8192];
    sock.send(&request).ok()?;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        sock.set_read_timeout(Some(remaining)).ok()?;
        let n = sock.recv(&mut buf).ok()?;
        let packet = &buf[..n];
        if packet.starts_with(b"\xff\xff\xff\xffA") {
            // Challenge: resend with the server's bytes, but only a bounded number of times.
            if n < 9 {
                return None;
            }
            challenges += 1;
            if challenges > MAX_CHALLENGE_ROUNDS {
                return None;
            }
            request[5..9].copy_from_slice(&packet[5..9]);
            split = None;
            sock.send(&request).ok()?;
            continue;
        }
        if packet.starts_with(b"\xff\xff\xff\xfe") {
            match feed_split(&mut split, packet) {
                SplitFeed::Complete(full) => return Some(full),
                SplitFeed::Pending => continue,
                SplitFeed::Invalid => return None,
            }
        }
        if packet.starts_with(b"\xff\xff\xff\xffE") {
            return Some(packet.to_vec());
        }
        // Unrelated reply on this socket: keep waiting within the same deadline.
    }
}

fn connect(server: &Server) -> Option<UdpSocket> {
    let (host, _) = server.address.rsplit_once(':')?;
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.set_read_timeout(Some(Duration::from_millis(1600))).ok()?;
    sock.connect((host, server.query)).ok()?;
    Some(sock)
}

/// A2S_INFO only. Returns as soon as map/players/ping are known, without
/// waiting for the slower A2S_RULES round trip, so a row can be drawn at once.
fn info_on(sock: &UdpSocket) -> Option<Info> {
    let mut request = b"\xff\xff\xff\xffTSource Engine Query\0".to_vec();
    let mut buf = [0u8; 4096];
    for round in 0..2 {
        let start = Instant::now();
        sock.send(&request).ok()?;
        let n = sock.recv(&mut buf).ok()?;
        if round == 0 && n == 9 && buf[..5] == *b"\xff\xff\xff\xffA" {
            request.extend_from_slice(&buf[5..9]);
            continue;
        }
        return parse(&buf[..n], start.elapsed().as_millis());
    }
    None
}

/// A2S_INFO only (see `info_on`); `origin` is always `None` in the result.
pub fn query_info(server: &Server) -> Option<Info> {
    let mut info = info_on(&connect(server)?)?;
    seed_cached_mods(server, &mut info);
    Some(info)
}

/// A2S_RULES on its own socket, for running beside `query_info` in parallel
/// instead of after it. `None` when the server advertises no origin.
pub fn query_stream_origin(server: &Server) -> Option<StreamOriginAdvertisement> {
    query_origin(&connect(server)?, RULES_TIMEOUT)
}

/// A2S_RULES on its own socket returning BOTH the advertised origin and the
/// advertised mods from that single reply. The mods half is `None` when the
/// server never answered A2S_RULES (keep any cached seed then).
pub fn query_origin_and_mods(
    server: &Server,
) -> (Option<StreamOriginAdvertisement>, Option<Vec<steam_content::modcache::AdvertisedMod>>) {
    let Some(sock) = connect(server) else {
        return (None, None);
    };
    query_rules_both(&sock, RULES_TIMEOUT)
}

/// Seed `info.mods` from the on-disk cache when nothing fresher is known, so
/// repeat views paint the mod-count badge instantly.
pub fn seed_cached_mods(server: &Server, info: &mut Info) {
    if info.mods.is_empty() {
        info.mods = cached_server_mods(server);
    }
}

pub fn query(server: &Server) -> Option<Info> {
    let sock = connect(server)?;
    let mut info = info_on(&sock)?;
    seed_cached_mods(server, &mut info);
    // Best-effort origin+mods+friends discovery from a single A2S_RULES reply: a
    // rules timeout leaves the successful info (and its cached seed) intact.
    let (origin, mods, friends_list) = query_rules_details(&sock, RULES_TIMEOUT);
    info.origin = origin;
    info.friends_list = friends_list;
    if let Some(mods) = mods {
        info.mods = mods;
    }
    Some(info)
}
pub fn age(when: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if when == 0 || when > now + 60 {
        return "Unknown".into();
    }
    let t = now.saturating_sub(when);
    match t {
        0..=59 => "Just now".into(),
        60..=3599 => format!("{}m ago", t / 60),
        3600..=86399 => format!("{}h ago", t / 3600),
        _ => format!("{}d ago", t / 86400),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_facts_come_from_rules() {
        let mut packet = b"\xff\xff\xff\xffE\x05\x00".to_vec();
        for (k, v) in [("SESSIONISPVE_i", "1"), ("DayTime_s", "305"), ("SERVERUSESBATTLEYE_b", "true"), ("ARKPAYLOAD_i", "1020"), ("OFFICIALSERVER_i", "0")] {
            packet.extend_from_slice(k.as_bytes());
            packet.push(0);
            packet.extend_from_slice(v.as_bytes());
            packet.push(0);
        }
        let facts = parse_facts(&packet);
        assert_eq!(facts, Facts { pve: Some(true), day: Some(305), battleye: Some(true), official: false, openark: true });
        assert_eq!(parse_facts(b"junk"), Facts::default());
    }
    use std::thread;
    #[test]
    fn extracts_map_counts_and_password() {
        let p = b"\xff\xff\xff\xffI\x11Test\0TheIsland\0dir\0ARK\0\0\0\x03\x32\0dw\x01";
        for end in 0..p.len() {
            assert!(parse(&p[..end], 30).is_none());
        }
        let info = parse(p, 30).unwrap();
        assert_eq!(
            (info.players, info.max, info.map.as_str(), info.locked),
            (3, 50, "The Island", true)
        );
        assert_eq!(info.origin, None);
        assert_eq!(age(0), "Unknown");
    }

    fn sample_origin() -> StreamOriginAdvertisement {
        StreamOriginAdvertisement::new(
            "https://origin.example.test",
            0x0123_4567_89ab_cdef,
            &["texwire", "zstd"],
            true,
        )
        .unwrap()
    }

    fn info_packet() -> Vec<u8> {
        b"\xff\xff\xff\xffI\x11Test\0TheIsland\0dir\0ARK\0\0\0\x03\x32\0dw\x01".to_vec()
    }

    fn rules_packet(origin: Option<&StreamOriginAdvertisement>) -> Vec<u8> {
        let mut pairs = vec![("HASACTIVEMODS_i".to_string(), "0".to_string())];
        if let Some(origin) = origin {
            pairs.push((STEAM_A2S_STREAM_ORIGIN_KEY.into(), origin.encode_payload()));
        }
        let mut p = b"\xff\xff\xff\xffE".to_vec();
        p.extend_from_slice(&(pairs.len() as u16).to_le_bytes());
        for (k, v) in pairs {
            p.extend_from_slice(k.as_bytes());
            p.push(0);
            p.extend_from_slice(v.as_bytes());
            p.push(0);
        }
        p
    }

    fn split_packets(full: &[u8]) -> Vec<Vec<u8>> {
        let mid = full.len() / 2;
        [&full[..mid], &full[mid..]]
            .into_iter()
            .enumerate()
            .map(|(i, chunk)| {
                let mut p = b"\xff\xff\xff\xfe".to_vec();
                p.extend_from_slice(&7i32.to_le_bytes());
                p.push(2);
                p.push(i as u8);
                p.extend_from_slice(&1240u16.to_le_bytes());
                p.extend_from_slice(chunk);
                p
            })
            .collect()
    }

    #[derive(Clone, Copy, PartialEq)]
    enum MockRules {
        Single,
        SplitOutOfOrder,
        NoOrigin,
    }

    /// Loopback UDP double: answers A2S_INFO directly, challenges the first
    /// A2S_RULES request, then replies per `mode` to the challenged resend.
    fn run_mock(mode: MockRules) -> Server {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = sock.local_addr().unwrap().port();
        sock.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                let Ok((n, from)) = sock.recv_from(&mut buf) else {
                    return;
                };
                if n < 5 {
                    continue;
                }
                match buf[4] {
                    b'T' => {
                        let _ = sock.send_to(&info_packet(), from);
                    }
                    b'V' if buf.get(5..9) == Some(&[0xff, 0xff, 0xff, 0xff][..]) => {
                        let _ = sock.send_to(b"\xff\xff\xff\xffA\x01\x02\x03\x04", from);
                    }
                    b'V' if buf.get(5..9) == Some(&[1, 2, 3, 4][..]) => match mode {
                        MockRules::Single => {
                            let _ = sock.send_to(&rules_packet(Some(&sample_origin())), from);
                        }
                        MockRules::SplitOutOfOrder => {
                            let mut parts = split_packets(&rules_packet(Some(&sample_origin())));
                            for part in parts.iter_mut().rev() {
                                let _ = sock.send_to(part, from);
                            }
                        }
                        MockRules::NoOrigin => {
                            let _ = sock.send_to(&rules_packet(None), from);
                        }
                    },
                    _ => {}
                }
            }
        });
        Server {
            name: "loopback".into(),
            address: "127.0.0.1:0".into(),
            query: port,
            map: String::new(),
            last_played: 0,
        }
    }

    #[test]
    fn parses_arkstream_s_and_rejects_truncations() {
        let p = rules_packet(Some(&sample_origin()));
        assert_eq!(parse_rules_origin(&p), Some(sample_origin()));
        for end in 0..p.len() {
            assert!(parse_rules_origin(&p[..end]).is_none(), "prefix {end}");
        }
        assert_eq!(parse_rules_origin(&rules_packet(None)), None);
    }

    #[test]
    fn reassembles_split_replies_out_of_order_and_rejects_unsafe_ones() {
        let full = rules_packet(Some(&sample_origin()));
        let parts = split_packets(&full);
        let mut state = None;
        assert_eq!(feed_split(&mut state, &parts[1]), SplitFeed::Pending);
        assert_eq!(feed_split(&mut state, &parts[0]), SplitFeed::Complete(full.clone()));

        // Compressed reply: message id with its high bit set.
        let mut compressed = split_packets(&full).remove(0);
        compressed[7] = 0x80;
        assert_eq!(feed_split(&mut state, &compressed), SplitFeed::Invalid);

        // A part from a different message must not be mixed into this reply.
        let mut other = split_packets(&full);
        other[0][4] = 8;
        assert_eq!(feed_split(&mut state, &parts[1]), SplitFeed::Pending);
        assert_eq!(feed_split(&mut state, &other[0]), SplitFeed::Invalid);
    }

    #[test]
    fn query_discovers_origin_after_challenge() {
        let info = query(&run_mock(MockRules::Single)).unwrap();
        assert_eq!(info.map, "The Island");
        assert_eq!(info.origin, Some(sample_origin()));
    }

    #[test]
    fn query_discovers_origin_from_split_rules_reply() {
        let info = query(&run_mock(MockRules::SplitOutOfOrder)).unwrap();
        assert_eq!(info.origin, Some(sample_origin()));
    }

    #[test]
    fn query_preserves_info_when_rules_have_no_origin() {
        let info = query(&run_mock(MockRules::NoOrigin)).unwrap();
        assert_eq!((info.players, info.max), (3, 50));
        assert_eq!(info.origin, None);
    }

    #[test]
    fn query_info_returns_without_waiting_for_rules() {
        // The mock still answers RULES, but query_info must not need that
        // round trip: it returns A2S_INFO with origin left for the
        // parallel query_stream_origin call.
        let server = run_mock(MockRules::Single);
        let info = query_info(&server).unwrap();
        assert_eq!((info.map.as_str(), info.players, info.origin), ("The Island", 3, None));
        assert_eq!(query_stream_origin(&server), Some(sample_origin()));
    }

    #[test]
    fn rules_list_the_servers_workshop_mods() {
        // Shape of the live Island reply (2026-12-12): MOD<n>_s = "<id>:<hash>", plus decoys.
        let pairs = [
            ("HASACTIVEMODS_i", "1"),
            ("MOD0_s", "1404697612:87CB9E1D490C5FA6D4F255B2952F8302"),
            ("MOD1_s", "1967741708:F29891664D0537B7ADDA19BEC378A1BC"),
            ("ModId_l", "0"),
            ("MODE_s", "123"),
            ("MOD2_s", "1404697612:DUP"),
        ];
        let mut p = b"\xff\xff\xff\xffE".to_vec();
        p.extend_from_slice(&(pairs.len() as u16).to_le_bytes());
        for (k, v) in pairs {
            p.extend_from_slice(k.as_bytes());
            p.push(0);
            p.extend_from_slice(v.as_bytes());
            p.push(0);
        }
        assert_eq!(parse_rules_mods(&p), vec![1404697612, 1967741708]);
        assert!(parse_rules_mods(b"junk").is_empty());
        // Stage 59: the hash half of "<id>:<hash>" survives for version checks.
        assert_eq!(
            parse_rules_advertised(&p),
            vec![
                steam_content::modcache::AdvertisedMod::new(1404697612, "87CB9E1D490C5FA6D4F255B2952F8302"),
                steam_content::modcache::AdvertisedMod::new(1967741708, "F29891664D0537B7ADDA19BEC378A1BC"),
            ]
        );
    }

    #[test]
    fn single_pass_rules_parse_returns_both_origin_and_mods() {
        // One reply carrying origin + two mods + decoys: both halves survive.
        let origin = sample_origin();
        let mut pairs = vec![
            ("HASACTIVEMODS_i".to_string(), "1".to_string()),
            ("MOD0_s".to_string(), "1404697612:AAAA1111".to_string()),
            (STEAM_A2S_STREAM_ORIGIN_KEY.to_string(), origin.encode_payload()),
            (ARKWL_A2S_KEY.to_string(), "v1|0123456789abcdef".to_string()),
            ("MOD1_s".to_string(), "1967741708:BBBB2222".to_string()),
            ("MOD2_s".to_string(), "1404697612:DUP".to_string()),
        ];
        let mut packet = b"\xff\xff\xff\xffE".to_vec();
        packet.extend_from_slice(&(pairs.len() as u16).to_le_bytes());
        for (k, v) in pairs.drain(..) {
            packet.extend_from_slice(k.as_bytes());
            packet.push(0);
            packet.extend_from_slice(v.as_bytes());
            packet.push(0);
        }
        let (found_origin, mods, friends) = parse_rules_all(&packet);
        assert_eq!(found_origin, Some(origin));
        assert_eq!(friends, Some(FriendsAdvertise { salt: "0123456789abcdef".into() }));
        assert_eq!(parse_rules_friends_list(&packet), friends);
        assert_eq!(
            mods,
            vec![
                steam_content::modcache::AdvertisedMod::new(1404697612, "AAAA1111"),
                steam_content::modcache::AdvertisedMod::new(1967741708, "BBBB2222"),
            ]
        );
        // The wrappers agree with the single pass, and junk yields nothing.
        assert_eq!(parse_rules_origin(&packet), Some(sample_origin()));
        assert_eq!(parse_rules_advertised(&packet), mods);
        assert_eq!(parse_rules(b"junk"), (None, Vec::new()));
    }

    #[test]
    fn query_preserves_info_when_rules_never_answer() {
        // Direct short-bounded probe of the same helper query() calls, so this
        // timeout case does not spend the full production wait.
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.connect(("127.0.0.1", port)).unwrap();
        let start = Instant::now();
        assert_eq!(query_origin(&sock, Duration::from_millis(150)), None);
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}

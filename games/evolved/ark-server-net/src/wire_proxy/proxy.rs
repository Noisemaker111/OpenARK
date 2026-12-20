use super::*;

/// Rewrites **only** the 2-byte EDF `gamePort` field of a single-packet `A2S_INFO` reply
/// (`FF FF FF FF 'I' … <edf:u8> <gamePort:u16 LE> …`) to `new_port`. Any packet that does not
/// parse as a single-packet `A2S_INFO` with the port EDF bit set is returned unmodified.
pub fn rewrite_a2s_game_port(packet: &[u8], new_port: u16) -> Vec<u8> {
    let mut out = packet.to_vec();
    if packet.len() < 6 || packet[..4] != [0xFF, 0xFF, 0xFF, 0xFF] || packet[4] != b'I' {
        return out;
    }
    let mut pos = 6usize;
    // name, map, folder, game (4 cstrings), u16 appid, u8 players/max/bots, 3 flag bytes,
    // then the version cstring; the next byte is the Extra Data Flag.
    for _ in 0..4 {
        match packet[pos..].iter().position(|&b| b == 0) {
            Some(off) => pos += off + 1,
            None => return out,
        }
    }
    pos += 2 + 3 + 3;
    match packet[pos..].iter().position(|&b| b == 0) {
        Some(off) => pos += off + 1,
        None => return out,
    }
    let Some(&edf) = packet.get(pos) else {
        return out;
    };
    if edf & 0x80 == 0 {
        return out;
    }
    let port_at = pos + 1;
    if port_at + 2 <= out.len() {
        out[port_at..port_at + 2].copy_from_slice(&new_port.to_le_bytes());
    }
    out
}

/// Configuration for [`WireProxy`].
pub struct WireProxyConfig {
    /// Local game-port listen address (clients connect here).
    pub listen: SocketAddr,
    /// Upstream game server address (packets are forwarded here verbatim).
    pub upstream: SocketAddr,
    /// Optional A2S query listen address (single-packet `A2S_INFO` replies get their game
    /// port rewritten to `listen.port()`).
    pub a2s_listen: Option<SocketAddr>,
    /// Optional A2S query upstream address.
    pub a2s_upstream: Option<SocketAddr>,
    pub sink: Arc<dyn WireEventSink>,
    /// Record verbatim datagram events (enables [`replay_trace`]).
    pub record_datagrams: bool,
}

/// Running transparent MITM proxy. Dropping (or [`WireProxy::stop`]) ends all relay threads.
pub struct WireProxy {
    listen_addr: SocketAddr,
    a2s_listen_addr: Option<SocketAddr>,
    stats: Arc<Mutex<DecodeStats>>,
    stop: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

pub(super) struct PeerSession {
    decoder: PassiveDecoder,
    upstream_sock: UdpSocket,
}

#[derive(Clone)]
pub(super) struct ProxyCtx {
    upstream: SocketAddr,
    a2s_upstream: Option<SocketAddr>,
    sink: Arc<dyn WireEventSink>,
    record_datagrams: bool,
    stats: Arc<Mutex<DecodeStats>>,
    stop: Arc<AtomicBool>,
    game_port: u16,
}

impl WireProxy {
    /// Binds the listen socket(s) and starts relaying immediately.
    pub fn start(config: WireProxyConfig) -> std::io::Result<Self> {
        let listen_sock = UdpSocket::bind(config.listen)?;
        listen_sock.set_nonblocking(true)?;
        let listen_addr = listen_sock.local_addr()?;
        let a2s_sock = match config.a2s_listen {
            Some(addr) => {
                let s = UdpSocket::bind(addr)?;
                s.set_nonblocking(true)?;
                Some(s)
            }
            None => None,
        };
        let a2s_listen_addr = a2s_sock.as_ref().and_then(|s| s.local_addr().ok());
        let stats = Arc::new(Mutex::new(DecodeStats::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let ctx = ProxyCtx {
            upstream: config.upstream,
            a2s_upstream: config.a2s_upstream,
            sink: config.sink,
            record_datagrams: config.record_datagrams,
            stats: Arc::clone(&stats),
            stop: Arc::clone(&stop),
            game_port: listen_addr.port(),
        };
        let mut threads = Vec::new();
        let game_ctx = ctx.clone();
        threads.push(std::thread::spawn(move || {
            game_relay_loop(listen_sock, game_ctx);
        }));
        if let Some(sock) = a2s_sock {
            let a2s_ctx = ctx.clone();
            threads.push(std::thread::spawn(move || a2s_relay_loop(sock, a2s_ctx)));
        }
        Ok(Self {
            listen_addr,
            a2s_listen_addr,
            stats,
            stop,
            threads: Mutex::new(threads),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    pub fn a2s_local_addr(&self) -> Option<SocketAddr> {
        self.a2s_listen_addr
    }

    pub fn stats(&self) -> DecodeStats {
        self.stats.lock().map(|g| *g).unwrap_or_default()
    }

    /// Signals all relay threads to exit (they interleave non-blocking polls, so this is prompt).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// Stops the relay and joins its threads.
    pub fn join(self) {
        self.stop();
        let handles: Vec<JoinHandle<()>> = self
            .threads
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        for h in handles {
            let _ = h.join();
        }
    }
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(super) fn observe_and_record(
    decoder: &mut PassiveDecoder,
    dir: WireDir,
    raw: &[u8],
    sns_peer: SocketAddr,
    ctx: &ProxyCtx,
) {
    let mut stats = DecodeStats::default();
    let mut events = Vec::new();
    decoder.observe(dir, raw, sns_peer, now_ms(), &mut stats, &mut events);
    if let Ok(mut guard) = ctx.stats.lock() {
        guard.add(&stats);
    }
    for ev in &events {
        ctx.sink.record(ev);
    }
}

pub(super) fn would_block(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::ConnectionReset
}

pub(super) fn any_addr() -> SocketAddr {
    "0.0.0.0:0".parse().expect("static addr")
}

pub(super) fn game_relay_loop(listen_sock: UdpSocket, ctx: ProxyCtx) {
    let mut peers: HashMap<SocketAddr, PeerSession> = HashMap::new();
    let mut buf = [0u8; 65_536];
    while !ctx.stop.load(Ordering::SeqCst) {
        match listen_sock.recv_from(&mut buf) {
            Ok((n, client)) => {
                let raw = buf[..n].to_vec();
                let session = peers.entry(client).or_insert_with(|| {
                    let upstream_sock = UdpSocket::bind(any_addr()).expect("bind upstream relay socket");
                    let _ = upstream_sock.connect(ctx.upstream);
                    let _ = upstream_sock.set_nonblocking(true);
                    let mut decoder = PassiveDecoder::new();
                    decoder.record_datagrams = ctx.record_datagrams;
                    PeerSession {
                        decoder,
                        upstream_sock,
                    }
                });
                observe_and_record(&mut session.decoder, WireDir::C2S, &raw, client, &ctx);
                // Forward verbatim — decoding above never alters `raw`.
                let _ = session.upstream_sock.send(&raw);
            }
            Err(ref e) if would_block(e) => {
                // Drain server replies for every known peer, then idle briefly.
                let clients: Vec<SocketAddr> = peers.keys().copied().collect();
                for client in clients {
                    let Some(session) = peers.get_mut(&client) else {
                        continue;
                    };
                    let mut rbuf = [0u8; 65_536];
                    let mut replies = Vec::new();
                    while let Ok(n) = session.upstream_sock.recv(&mut rbuf) {
                        replies.push(rbuf[..n].to_vec());
                    }
                    for raw in &replies {
                        observe_and_record(&mut session.decoder, WireDir::S2C, raw, ctx.upstream, &ctx);
                        let _ = listen_sock.send_to(raw, client);
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

pub(super) fn a2s_relay_loop(listen_sock: UdpSocket, ctx: ProxyCtx) {
    let Some(upstream) = ctx.a2s_upstream else {
        return;
    };
    let mut peers: HashMap<SocketAddr, UdpSocket> = HashMap::new();
    let mut buf = [0u8; 65_536];
    while !ctx.stop.load(Ordering::SeqCst) {
        match listen_sock.recv_from(&mut buf) {
            Ok((n, client)) => {
                let raw = buf[..n].to_vec();
                let sock = peers.entry(client).or_insert_with(|| {
                    let s = UdpSocket::bind(any_addr()).expect("bind a2s relay socket");
                    let _ = s.connect(upstream);
                    let _ = s.set_nonblocking(true);
                    s
                });
                let _ = sock.send(&raw);
            }
            Err(ref e) if would_block(e) => {
                let clients: Vec<SocketAddr> = peers.keys().copied().collect();
                for client in clients {
                    let Some(sock) = peers.get_mut(&client) else {
                        continue;
                    };
                    let mut rbuf = [0u8; 65_536];
                    while let Ok(n) = sock.recv(&mut rbuf) {
                        let reply = rewrite_a2s_game_port(&rbuf[..n], ctx.game_port);
                        let _ = listen_sock.send_to(&reply, client);
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

/// Offline re-decode of a recorded `.wire.jsonl` trace: every `"kind":"datagram"` line is fed
/// (in file order) through a fresh [`PassiveDecoder`] and the decoded events are returned.
/// Datagram echo events are suppressed so the output is a clean decoded stream.
pub fn redecode_trace(trace_text: &str) -> Result<(DecodeStats, Vec<WireEvent>), String> {
    redecode_trace_with_packets(trace_text, false)
}

/// Include UE packet boundaries and peer receipt evidence for offline diagnostics.
pub fn redecode_trace_with_packets(trace_text: &str, packets: bool) -> Result<(DecodeStats, Vec<WireEvent>), String> {
    redecode_with_layout(trace_text, packets, None)
}

/// Use only a class dump collected from this connection during recording.
pub fn redecode_with_layout(trace_text: &str, packets: bool, layout: Option<&str>) -> Result<(DecodeStats, Vec<WireEvent>), String> {
    let mut decoder = PassiveDecoder::new();
    if let Some(content) = std::env::var_os("OPENARK_CONTENT_DIR").filter(|path| !path.is_empty()) {
        let supplement = std::env::var_os("OPENARK_CONTENT_SUPPLEMENT").filter(|path| !path.is_empty());
        decoder.set_level_content(Path::new(&content), supplement.as_deref().map(Path::new));
    }
    if let Some(text) = layout {
        decoder.recorded_rpcs = recorded_rpc::caches(&ark_contracts::net_layout::parse(text)?)?;
    }
    decoder.record_datagrams = false;
    decoder.record_packets = packets;
    let mut stats = DecodeStats::default();
    let mut events = Vec::new();
    let mut parsed = 0usize;
    for line in trace_text.lines() {
        let line = line.trim();
        if line.is_empty() || !line.contains("\"kind\":\"datagram\"") {
            continue;
        }
        let dir_tag = extract_json_string_field(line, "dir").ok_or("datagram line missing dir")?;
        let dir = WireDir::from_str_tag(&dir_tag)
            .ok_or_else(|| format!("unknown datagram dir {dir_tag:?}"))?;
        let hex = extract_json_string_field(line, "hex").ok_or("datagram line missing hex")?;
        let bytes = decode_hex(&hex).ok_or("corrupt datagram hex in trace")?;
        let t_ms = parse_json_u64(line, "t_ms").unwrap_or(0);
        let peer = extract_json_string_field(line, "peer")
            .and_then(|p| p.parse::<SocketAddr>().ok())
            .unwrap_or(match dir {
                WireDir::C2S => "127.0.0.1:64298".parse().expect("static addr"),
                WireDir::S2C => "127.0.0.1:7777".parse().expect("static addr"),
            });
        decoder.observe(dir, &bytes, peer, t_ms, &mut stats, &mut events);
        parsed += 1;
    }
    if parsed == 0 {
        return Err("trace contains no recorded datagrams to redecode".to_string());
    }
    Ok((stats, events))
}

/// Extracts a top-level unsigned integer field `"key":123` from one JSONL line.
pub(super) fn parse_json_u64(line: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\":");
    let start = line.find(&needle)? + needle.len();
    let digits: String = line[start..].chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Replay one captured connection on loopback, preserving inter-packet timing. Receive
/// during the input stream too: waiting until the end overflows the UDP receive queue.
/// Session-specific challenges can still differ. A sent packet is not proof of a join.
pub fn replay_trace(
    trace_text: &str,
    server: SocketAddr,
    out: &dyn WireEventSink,
) -> Result<DecodeStats, String> {
    if !server.ip().is_loopback() {
        return Err("wire replay requires an isolated loopback server".into());
    }
    let mut packets = Vec::new();
    let mut first = None;
    let mut end_ms = 0;
    let mut client = None;
    let mut original = PassiveDecoder::new();
    original.record_datagrams = false;
    let mut original_events = Vec::new();
    let mut original_stats = DecodeStats::default();
    for line in trace_text.lines().filter(|s| s.contains("\"kind\":\"datagram\"")) {
        let t = parse_json_u64(line, "t_ms").ok_or("missing datagram time")?;
        let offset = t.saturating_sub(*first.get_or_insert(t));
        end_ms = end_ms.max(offset);
        let dir = extract_json_string_field(line, "dir")
            .and_then(|s| WireDir::from_str_tag(&s)).ok_or("invalid datagram direction")?;
        let peer = extract_json_string_field(line, "peer");
        let hex = extract_json_string_field(line, "hex").ok_or("missing datagram hex")?;
        let bytes = decode_hex(&hex).ok_or("corrupt datagram hex in trace")?;
        original_events.clear();
        let addr = peer.as_ref().and_then(|s| s.parse().ok()).unwrap_or(server);
        original.observe(dir, &bytes, addr, t, &mut original_stats, &mut original_events);
        if dir == WireDir::S2C {
            continue;
        }
        if client.get_or_insert(peer.clone()) != &peer {
            return Err("replay requires one client per recording".into());
        }
        packets.push((offset, bytes, original_events.clone()));
    }
    if packets.is_empty() {
        return Err("trace contains no recorded C2S datagrams".into());
    }
    let sock = UdpSocket::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    sock.connect(server).map_err(|e| e.to_string())?;
    let peer = sock.local_addr().map_err(|e| e.to_string())?;
    let mut decoder = PassiveDecoder::new();
    decoder.record_datagrams = true;
    let mut stats = DecodeStats::default();
    let mut events = Vec::new();
    let mut buf = [0u8; 65_536];
    let start = std::time::Instant::now();
    let mut pending = packets.into_iter().peekable();
    let mut replies = 0;
    loop {
        let due = Duration::from_millis(pending.peek().map_or(end_ms.saturating_add(500), |p| p.0));
        let (dir, data, addr) = if let Some(wait) = due.checked_sub(start.elapsed()).filter(|w| !w.is_zero()) {
            sock.set_read_timeout(Some(wait)).map_err(|e| e.to_string())?;
            match sock.recv(&mut buf) {
                Ok(n) => {
                    replies += 1;
                    (WireDir::S2C, buf[..n].to_vec(), server)
                }
                Err(e) if would_block(&e) || e.kind() == std::io::ErrorKind::TimedOut => continue,
                Err(e) => return Err(format!("receive replay response: {e}")),
            }
        } else if let Some((offset, bytes, expected)) = pending.next() {
            // A fresh connection can assign a different class to the recorded actor channel.
            // Decode against *both* channel maps before sending an action into the clone.
            decoder.observe(WireDir::C2S, &bytes, peer, now_ms(), &mut stats, &mut events);
            if !same_requests(&expected, &events) {
                return Err(format!("input mismatch at {offset}ms: unresolved or changed RPC target; stopped before send"));
            }
            sock.send(&bytes).map_err(|e| format!("send replay input: {e}"))?;
            for event in events.drain(..) {
                out.record(&event);
            }
            continue;
        } else {
            break;
        };
        decoder.observe(dir, &data, addr, now_ms(), &mut stats, &mut events);
        for event in events.drain(..) {
            out.record(&event);
        }
    }
    if replies == 0 {
        return Err("no server replies to recorded input".into());
    }
    Ok(stats)
}

pub(super) fn same_requests(expected: &[WireEvent], actual: &[WireEvent]) -> bool {
    if expected.iter().chain(actual).any(|e| e.kind == "raw_undecoded") {
        return false;
    }
    fn rpcs(events: &[WireEvent]) -> impl Iterator<Item = &WireEvent> {
        events.iter().filter(|e| e.kind == "rpc")
    }
    rpcs(expected).count() == rpcs(actual).count()
        && rpcs(expected).zip(rpcs(actual)).all(|(a, b)| {
            a.name == b.name && a.target == b.target && a.guid == b.guid && a.args == b.args
        })
}

/// Extracts a top-level string field `"key":"…"` from one JSONL line (replay input parsing;
/// the semantic diff uses the full parser in `wire_diff`).
pub(super) fn extract_json_string_field(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = line.find(&needle)? + needle.len();
    let mut out = String::new();
    let mut chars = line[start..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    let cp = u32::from_str_radix(&hex, 16).ok()?;
                    out.push(char::from_u32(cp)?);
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

pub(super) fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let bytes = hex.as_bytes();
    let val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    for pair in bytes.as_chunks::<2>().0 {
        out.push((val(pair[0])? << 4) | val(pair[1])?);
    }
    Some(out)
}


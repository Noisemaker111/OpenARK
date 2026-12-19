//! Stage 148-B integration proof: real loopback `UdpGameServer` handshake + actor spawn +
//! subobject attach + property replication + `Client*` RPC routed through the passive
//! [`WireProxy`], asserting >= 99% bunch decode, then proving the canonical semantic diff
//! pinpoints a missing subobject, a hardcoded `0.0` weight property, and a missing `Client*`
//! RPC — plus headless C2S replay of the recorded trace against a fresh server.

use ark_server_net::a2s::{A2sState, A2sUdpServer, parse_a2s_info};
use ark_server_net::bitstream::{Guid, Rotator, UniqueNetIdRepl, Vec3};
use ark_server_net::control::{ControlMessage, HandshakeConfig};
use ark_server_net::packet::{Bunch, NetConnection};
use ark_server_net::replayout::PropValue;
use ark_server_net::server::{ServerEvent, UdpGameServer};
use ark_server_net::wire_diff::{DivergenceKind, WireDiffOptions, diff_traces};
use ark_server_net::wire_proxy::{
    VecWireSink, WireDir, WireEvent, WireEventSink, WireProxy, WireProxyConfig, WireValue,
    replay_trace,
};
use std::net::UdpSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn flush_client(client: &mut NetConnection, sock: &UdpSocket) {
    for (_, pkt) in client.flush_net(now_secs()) {
        let _ = sock.send(&pkt);
    }
}

fn drain_client(client: &mut NetConnection, sock: &UdpSocket) -> Vec<Bunch> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    while let Ok(n) = sock.recv(&mut buf) {
        if let Ok(res) = client.received_packet(&buf[..n], now_secs()) {
            out.extend(res.delivered_bunches);
        }
    }
    out
}

fn has_control(bunches: &[Bunch], pred: impl Fn(&ControlMessage) -> bool) -> bool {
    bunches.iter().any(|b| {
        ControlMessage::decode_bunch(b)
            .map(|msgs| msgs.iter().any(&pred))
            .unwrap_or(false)
    })
}

fn pump_until(
    srv: &mut UdpGameServer,
    client: &mut NetConnection,
    sock: &UdpSocket,
    deadline: Instant,
    done: impl Fn(&[ServerEvent], &[Bunch], &[WireEvent]) -> bool,
    sink: &VecWireSink,
) -> (Vec<ServerEvent>, Vec<Bunch>) {
    let mut events = Vec::new();
    let mut bunches = Vec::new();
    loop {
        flush_client(client, sock);
        if let Ok(evs) = srv.poll_and_tick(0.05, now_secs()) {
            events.extend(evs);
        }
        bunches.extend(drain_client(client, sock));
        if done(&events, &bunches, &sink.snapshot()) {
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    (events, bunches)
}

#[test]
fn wire_proxy_loopback_relay_decode_and_semantic_diff() {
    // 1. Real loopback game server + A2S upstream + passive MITM proxy between them.
    let mut srv = UdpGameServer::bind("127.0.0.1:0", HandshakeConfig::default()).unwrap();
    let srv_addr = srv.local_addr().unwrap();
    let reg = srv.net.register_stock_ark_classes();

    let a2s_state = A2sState {
        server_name: "WireProxy Server".into(),
        game_port: srv_addr.port(),
        ..Default::default()
    };
    let mut a2s = A2sUdpServer::bind("127.0.0.1:0", a2s_state).unwrap();
    let a2s_addr = a2s.local_addr();

    let sink = VecWireSink::new();
    let sink_dyn: Arc<dyn WireEventSink> = sink.clone();
    let proxy = WireProxy::start(WireProxyConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        upstream: srv_addr,
        a2s_listen: Some("127.0.0.1:0".parse().unwrap()),
        a2s_upstream: Some(a2s_addr),
        sink: sink_dyn,
        record_datagrams: true,
    })
    .unwrap();
    let proxy_addr = proxy.local_addr();

    // A2S_INFO through the proxy advertises the proxy's game port, not the upstream's.
    {
        let qsock = UdpSocket::bind("127.0.0.1:0").unwrap();
        qsock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        qsock.connect(proxy.a2s_local_addr().unwrap()).unwrap();
        qsock.send(b"\xff\xff\xff\xffTSource Engine Query\0").unwrap();
        let mut buf = [0u8; 2048];
        let n = qsock.recv(&mut buf).unwrap();
        let info = parse_a2s_info(&buf[..n]).expect("valid A2S_INFO via proxy");
        assert_eq!(info.game_port, Some(proxy_addr.port()), "A2S gamePort must be rewritten to the proxy listen port");
        assert_ne!(info.game_port, Some(srv_addr.port()));
    }

    // 2. Real NetConnection handshake through the proxy (Hello -> Challenge, Login+Join).
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(30))).unwrap();
    sock.connect(proxy_addr).unwrap();
    let mut client_conn = NetConnection::new_ark_client();

    client_conn
        .send_bunch(
            ControlMessage::Hello {
                is_little_endian: 1,
                client_info: String::new(),
                remote_network_version: srv.net.config.network_version,
                remote_network_features: 0,
                checksum_guid: Guid::ZERO,
                client_checksum: 0,
            }
            .to_bunch(true),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let (_, bunches) = pump_until(&mut srv, &mut client_conn, &sock, deadline, |_, bunches, _| {
        has_control(bunches, |m| matches!(m, ControlMessage::Challenge { .. }))
    }, &sink);
    assert!(
        has_control(&bunches, |m| matches!(m, ControlMessage::Challenge { .. })),
        "client must receive NMT_Challenge through the proxy"
    );

    client_conn
        .send_bunch(
            ControlMessage::Login {
                client_response: "ok".into(),
                request_url: "TheIsland?Name=WireTester".into(),
                unique_id: UniqueNetIdRepl::steam(76561198077777788),
                flags: 0,
            }
            .to_bunch(false),
        )
        .unwrap();
    client_conn.send_bunch(ControlMessage::Join { join_token: 99 }.to_bunch(false)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let (events, _) = pump_until(&mut srv, &mut client_conn, &sock, deadline, |events, _, _| {
        events.iter().any(|e| matches!(e, ServerEvent::PlayerJoined { join_token: 99, .. }))
    }, &sink);
    let cid = events
        .iter()
        .find_map(|e| match e {
            ServerEvent::PlayerJoined { connection_id, join_token: 99, .. } => Some(*connection_id),
            _ => None,
        })
        .expect("PlayerJoined with connection_id through the proxy");

    // 3. Spawn ShooterCharacter + status & inventory subobjects; replicate; send a Client* RPC.
    let actor_guid = srv
        .net
        .spawn_actor(
            "ShooterCharacter",
            reg.shooter_character_archetype,
            "ShooterCharacter_0",
            Vec3::new(100.0, 200.0, 300.0),
            Rotator::ZERO,
        )
        .unwrap();
    // The test compares private stats received by the autonomous player.
    srv.net.actors.get_mut(&actor_guid).unwrap().meta.owner_connection = Some(cid);
    let status_guid = srv
        .net
        .attach_subobject(
            actor_guid,
            "PrimalCharacterStatusComponent",
            reg.status_component_class,
            "MyCharacterStatusComponent",
            true,
        )
        .unwrap();
    assert!(srv.net.set_subobject_property(
        actor_guid,
        status_guid,
        "ReplicatedCurrentStatusValues[7]",
        PropValue::Float(27.4)
    ));
    assert!(srv.net.set_subobject_property(
        actor_guid,
        status_guid,
        "MaxStatusValues",
        PropValue::Float(640.0)
    ));
    let inv_guid = srv
        .net
        .attach_subobject(
            actor_guid,
            "PrimalInventoryComponent",
            reg.inventory_component_class,
            "MyInventoryComponent",
            true,
        )
        .unwrap();
    assert!(srv.net.set_subobject_property(
        actor_guid,
        inv_guid,
        "MaxInventoryWeight",
        PropValue::Float(520.0)
    ));
    srv.net.replicate_actor_for_client(cid, actor_guid, now_secs()).unwrap();
    srv.net
        .send_client_rpc(
            cid,
            actor_guid,
            "ClientPlayHarvestAnim",
            &[],
        )
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let _ = pump_until(&mut srv, &mut client_conn, &sock, deadline, |_, _, events| {
        events.iter().any(|e| e.kind == "rpc" && e.name.as_deref() == Some("ClientPlayHarvestAnim"))
    }, &sink);
    // A few extra pumps so trailing keepalive/ack packets land in the trace too.
    for _ in 0..5 {
        flush_client(&mut client_conn, &sock);
        let _ = srv.poll_and_tick(0.05, now_secs());
        let _ = drain_client(&mut client_conn, &sock);
        std::thread::sleep(Duration::from_millis(10));
    }

    // 4. Decode coverage + semantic content assertions.
    let stats = proxy.stats();
    assert!(stats.total_bunches >= 5, "expected several bunches through the proxy: {stats:?}");
    assert!(
        stats.decode_pct() >= 99.0,
        "proxy must decode >=99% of bunches (decoded={} total={} pct={:.2})",
        stats.decoded_bunches,
        stats.total_bunches,
        stats.decode_pct()
    );
    let events = sink.snapshot();
    assert!(
        events.iter().any(|e| e.kind == "spawn" && e.actor.as_deref() == Some("ShooterCharacter")),
        "missing spawn event"
    );
    assert!(
        events.iter().any(|e| e.kind == "subobject"
            && e.target.as_deref().is_some_and(|t| t.ends_with("/MyCharacterStatusComponent"))),
        "missing status subobject event"
    );
    assert!(
        events.iter().any(|e| e.kind == "subobject"
            && e.target.as_deref().is_some_and(|t| t.ends_with("/MyInventoryComponent"))),
        "missing inventory subobject event"
    );
    assert!(
        events.iter().any(|e| {
            e.kind == "props"
                && e.target.as_deref().is_some_and(|t| t.ends_with("/MyCharacterStatusComponent"))
                && e.props.iter().any(|(n, v)| n == "ReplicatedCurrentStatusValues[7]"
                    && matches!(v, WireValue::Float(f) if (*f - 27.4).abs() < 1e-3))
        }),
        "missing/incorrect weight property event"
    );
    assert!(
        events.iter().any(|e| e.dir == WireDir::S2C && e.name.as_deref() == Some("NMT_Challenge")),
        "missing C2S/S2C control decode of the handshake"
    );

    // 5. Canonical semantic diff: rust trace drops the inventory subobject, hardcodes the
    //    weight to 0.0, and omits the Client* RPC. All three must be pinpointed.
    let stock_text = sink.to_jsonl();
    let mut rust_events: Vec<WireEvent> = Vec::new();
    for ev in &events {
        if ev.kind == "subobject"
            && ev.target.as_deref().is_some_and(|t| t.ends_with("/MyInventoryComponent"))
        {
            continue;
        }
        if ev.kind == "props"
            && ev.target.as_deref().is_some_and(|t| t.ends_with("/MyInventoryComponent"))
        {
            continue;
        }
        if ev.kind == "rpc" && ev.name.as_deref() == Some("ClientPlayHarvestAnim") {
            continue;
        }
        let mut ev = ev.clone();
        if ev.kind == "props"
            && ev.target.as_deref().is_some_and(|t| t.ends_with("/MyCharacterStatusComponent"))
        {
            for (name, value) in &mut ev.props {
                if name == "ReplicatedCurrentStatusValues[7]" {
                    *value = WireValue::Float(0.0);
                }
            }
        }
        rust_events.push(ev);
    }
    let rust_text: String = rust_events
        .iter()
        .map(|e| format!("{}\n", e.to_json_line()))
        .collect();

    let started = Instant::now();
    let report = diff_traces(&stock_text, &rust_text, &WireDiffOptions::default()).unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_millis(50), "semantic diff must run in <50ms (took {elapsed:?})");
    assert_eq!(report.divergences.len(), 3, "expected exactly the 3 injected divergences:\n{}", report.to_text());
    assert!(
        report.divergences.iter().any(|d| d.kind == DivergenceKind::MissingSubobject
            && d.identity.ends_with("/MyInventoryComponent")),
        "{}",
        report.to_text()
    );
    assert!(
        report.divergences.iter().any(|d| d.kind == DivergenceKind::DivergentProperty
            && d.name == "ReplicatedCurrentStatusValues[7]"
            && d.stock.as_deref() == Some("27.4")
            && d.rust.as_deref() == Some("0")),
        "{}",
        report.to_text()
    );
    assert!(
        report.divergences.iter().any(|d| d.kind == DivergenceKind::MissingRpc
            && d.name == "ClientPlayHarvestAnim"),
        "{}",
        report.to_text()
    );
    // Identical traces must diff clean.
    let clean = diff_traces(&stock_text, &stock_text, &WireDiffOptions::default()).unwrap();
    assert!(clean.is_identical(), "{}", clean.to_text());

    // 6. Headless replay: re-send the recorded C2S stream against a fresh server (<5s) and
    //    confirm it completes the handshake purely from the golden trace.
    let mut srv2 = UdpGameServer::bind("127.0.0.1:0", HandshakeConfig::default()).unwrap();
    let srv2_addr = srv2.local_addr().unwrap();
    let stop2 = Arc::new(AtomicBool::new(false));
    let stop2_thread = Arc::clone(&stop2);
    let pump_thread = std::thread::spawn(move || {
        while !stop2_thread.load(Ordering::SeqCst) {
            let _ = srv2.poll_and_tick(0.02, now_secs());
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    let replay_sink = VecWireSink::new();
    let replay_started = Instant::now();
    let replay_stats = replay_trace(&stock_text, srv2_addr, &*replay_sink).unwrap();
    assert!(
        replay_started.elapsed() < Duration::from_secs(5),
        "replay must finish in <5s (took {:?})",
        replay_started.elapsed()
    );
    stop2.store(true, Ordering::SeqCst);
    let _ = pump_thread.join();
    let replay_events = replay_sink.snapshot();
    assert!(
        replay_events.iter().any(|e| e.kind == "control"
            && matches!(e.name.as_deref(), Some("NMT_Challenge") | Some("NMT_Welcome"))),
        "replayed server must answer the handshake; stats={replay_stats:?} events={replay_events:?}"
    );

    proxy.stop();
    a2s.stop();
}

/// Stage 150-C: `--core-only` semantic diff over synthetic traces — wild-dino
/// spawn noise collapses away while the pawn/controller divergences remain,
/// and the report banner carries the monotonic `core_divergences` count.
#[test]
fn core_only_diff_keeps_player_protocol_and_drops_population_noise() {
    fn ev(dir: &str, kind: &str, extra: &str) -> String {
        format!("{{\"t_ms\":1,\"dir\":\"{dir}\",\"kind\":\"{kind}\"{extra}}}\n")
    }
    let stock = format!(
        "{}{}{}{}",
        ev("S2C", "spawn", ",\"guid\":10,\"actor_guid\":10,\"actor\":\"ShooterPlayerController\",\"class\":\"ShooterPlayerController\""),
        ev("S2C", "spawn", ",\"guid\":20,\"actor_guid\":20,\"actor\":\"Coel_Character_BP_Ocean_C\",\"class\":\"Coel_Character_BP_Ocean_C\""),
        ev("S2C", "spawn", ",\"guid\":21,\"actor_guid\":21,\"actor\":\"Coel_Character_BP_Ocean_C\",\"class\":\"Coel_Character_BP_Ocean_C\""),
        ev("S2C", "props", ",\"guid\":10,\"actor_guid\":10,\"target\":\"ShooterPlayerController\",\"props\":{\"TargetViewRotation\":1.0}")
    );
    let rust = format!(
        "{}{}",
        ev("S2C", "spawn", ",\"guid\":90,\"actor_guid\":90,\"actor\":\"ShooterPlayerController\",\"class\":\"ShooterPlayerController\""),
        ev("S2C", "props", ",\"guid\":90,\"actor_guid\":90,\"target\":\"ShooterPlayerController\",\"props\":{\"TargetViewRotation\":2.0}")
    );
    let full = diff_traces(&stock, &rust, &WireDiffOptions::default()).unwrap();
    assert_eq!(full.divergences.len(), 3, "{}", full.to_text());

    let opts = WireDiffOptions {
        core_only: true,
        ..WireDiffOptions::default()
    };
    let core = diff_traces(&stock, &rust, &opts).unwrap();
    assert!(core.core_only);
    assert_eq!(core.unfiltered_divergences, 3);
    assert_eq!(core.divergences.len(), 1, "{}", core.to_text());
    assert_eq!(core.divergences[0].kind, DivergenceKind::DivergentProperty);
    assert!(core.to_text().contains("core_divergences=1"), "{}", core.to_text());
    assert!(core.to_json().contains("\"core_divergences\":1"));
}

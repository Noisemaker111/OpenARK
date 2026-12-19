//! Salvage client input diagnostics from a truncated stock session. The dump
//! must be the same connection's in-world layout. No replay file is produced:
//! input alone cannot establish possession, accepted movement or replies.
use super::*;
use crate::netguid::NetGuidEntry;
use ark_contracts::{net_layout, net_record};
use std::collections::HashSet;

#[test]
#[ignore = "requires OPENARK_NET_SESSION pointing to a private stock recording directory"]
fn stock_movement_inputs() {
    let dir = std::path::PathBuf::from(std::env::var_os("OPENARK_NET_SESSION").unwrap());
    let layout = net_layout::parse(&std::fs::read_to_string(dir.join("net-layout.txt")).unwrap()).unwrap();
    let recording = net_record::parse(&std::fs::read(dir.join("net-record.bin")).unwrap()).unwrap();
    let class = "/Script/ShooterGame.ShooterCharacterMovement";
    let base = "/Script/Engine.CharacterMovementComponent";
    assert!(
        layout
            .classes
            .iter()
            .any(|c| c.class == class && c.super_class == base && c.max_index() == 16)
    );
    let cache = layout.classes.iter().find(|c| c.class == base).unwrap();
    for (index, name) in [(8, "ServerMove"), (9, "ServerMoveDual")] {
        assert!(cache.fields.iter().any(|f| f.rpc && f.index == index && f.name == name));
    }
    let mut decoder = PassiveDecoder::new();
    let mut ids = HashSet::new();
    for g in &layout.guids {
        if g.class == class && g.path.ends_with(".CharMoveComp") {
            assert!(ids.insert(g.guid));
            decoder.state.cache.register_imported(NetGuidEntry {
                guid: NetworkGuid(g.guid),
                outer: NetworkGuid(g.outer),
                path_name: "CharMoveComp".into(),
                package_guid: None,
                no_load: false,
            });
        }
    }
    assert!(!ids.is_empty());
    let mut stats = DecodeStats::default();
    let mut events = Vec::new();
    let mut source = None;
    for d in recording.datagrams.iter().filter(|d| d.dir == net_record::IN) {
        let peer = SocketAddr::from((d.peer_ip, d.peer_port));
        assert_eq!(*source.get_or_insert(peer), peer, "multiple clients");
        decoder.observe(WireDir::C2S, &d.data, peer, d.t_ns / 1_000_000, &mut stats, &mut events);
    }
    let mut locs = HashSet::new();
    let mut accelerated = 0;
    let mut moves = 0;
    let mut unknown = 0;
    let mut start = None;
    let mut max_cm = 0.0_f64;
    let mut targets = HashSet::new();
    for e in events.iter().filter(|e| e.guid.is_some_and(|id| ids.contains(&id))) {
        if e.kind == "raw_undecoded" {
            unknown += 1;
        }
        if e.kind != "rpc" || !matches!(e.name.as_deref(), Some("ServerMove" | "ServerMoveDual")) {
            continue;
        }
        moves += 1;
        targets.insert(e.guid);
        for (name, value) in &e.args {
            if name == "ClientLoc" || name.contains("Accel") {
                let WireValue::Array(v) = value else {
                    panic!("missing vector")
                };
                let xyz = [0, 1, 2].map(|i| {
                    let WireValue::Float(x) = v[i] else {
                        panic!("not a coordinate")
                    };
                    assert!(x.is_finite());
                    x
                });
                if name == "ClientLoc" {
                    let origin = *start.get_or_insert(xyz);
                    let distance = xyz
                        .into_iter()
                        .zip(origin)
                        .map(|(x, y)| (x - y).powi(2))
                        .sum::<f64>()
                        .sqrt();
                    max_cm = max_cm.max(distance);
                    locs.insert(xyz.map(f64::to_bits));
                } else if xyz != [0.; 3] {
                    accelerated += 1;
                }
            }
        }
    }
    println!(
        "Input only: {moves} requests, {} client positions, {max_cm:.1} cm from start at most, {accelerated} accelerated samples, {unknown} undecoded movement blocks",
        locs.len()
    );
    assert_eq!(unknown, 0);
    assert_eq!(targets.len(), 1);
    assert!(
        moves > 0 && locs.len() > 1 && accelerated > 0,
        "no client motion observed"
    );
}

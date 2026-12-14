//! The old and new server's side of a seamless handover (contract: `ark_contracts::handover`).
//!
//! Old server: snapshot every player, stop answering the Steam query port, tell clients to
//! reconnect, then one pass later (reconnect RPCs flushed) stop taking game input and report
//! `live-reconnect.done`, so the panel's save holds everything players did. New server: write the
//! `after` snapshot on request. If no swap comes within `FREEZE_LIMIT_SECS`, the old server resumes.
use crate::players::{self, Player};
use ark_contracts::handover::{
    FREEZE_LIMIT_SECS, HANDOVER_PLAYERS_REQ, HANDOVER_THAW_REQ, PlayerSnap, inventory_fingerprint, parse_reconnect,
    players_file,
};
use ark_contracts::kv::atomic_write_logged;
use ark_contracts::paths::{LIVE_RECONNECT_DONE, LIVE_RECONNECT_TXT};
use ark_server_abi::reflect;
use ark_server_abi::sockets::{pause_inbound_udp, resume_inbound_udp};
use ark_server_abi::ue::{WeakPtr, weak_get};
use ark_server_abi::watch::Changed;
use ark_server_abi::inventory;
use ark_server_abi::world::actor_location_arr;
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

enum Phase {
    Idle,
    /// Reconnect sent and the query port paused; the game port pauses on the next pass.
    Told { game_port: u16, qport: u16, query_paused: usize, sent: usize, players: usize, at: Instant },
    /// No input reaches this world; the panel saves and swaps, or we resume at the limit.
    Paused { ports: [u16; 2], at: Instant },
}

thread_local! {
    static PHASE: RefCell<Phase> = const { RefCell::new(Phase::Idle) };
}

fn riding(pawn: usize) -> usize {
    reflect::get::<WeakPtr>(pawn, "RidingDino").map_or(0, |w| weak_get(&w))
}

fn level(character: usize) -> i32 {
    let Some(status) = reflect::get::<usize>(character, "MyCharacterStatusComponent").filter(|&s| s != 0) else { return 0 };
    reflect::get::<i32>(status, "BaseCharacterLevel").unwrap_or(0) + i32::from(reflect::get::<u16>(status, "ExtraCharacterLevel").unwrap_or(0))
}

/// Items in `actor`'s own inventory (a survivor or a creature).
fn inventory_items(actor: usize) -> Vec<usize> {
    reflect::get::<usize>(actor, "MyInventoryComponent").filter(|&i| inventory::valid(i)).map(inventory::items).unwrap_or_default()
}

fn snap(gm: usize, p: Player) -> PlayerSnap {
    let pawn = reflect::get::<usize>(p.pc, "Pawn").unwrap_or(0);
    let alive = pawn != 0 && reflect::is_a(pawn, "ShooterCharacter");
    let mut s = PlayerSnap { id: players::steam_id_with_gm(gm, p), name: players::name(p), alive, ..Default::default() };
    if !alive {
        return s;
    }
    s.at = actor_location_arr(pawn).unwrap_or_default();
    s.level = level(pawn);
    let dino = riding(pawn);
    if dino != 0 {
        s.riding = reflect::class_name(dino);
        s.ride_items = inventory_items(dino).len() as u32;
    }
    // Engram entries share InventoryItems but are the player's known recipes, re-added after login.
    let mut entries: Vec<(String, i32)> = inventory_items(pawn)
        .into_iter()
        .filter(|&it| reflect::get_bool(it, "bIsEngram") != Some(true))
        .map(|it| (reflect::class_name(it), inventory::quantity(it)))
        .collect();
    s.items = entries.len() as u32;
    s.quantity = entries.iter().map(|(_, q)| u64::from((*q).max(0) as u32)).sum();
    s.fingerprint = inventory_fingerprint(&mut entries);
    s
}

fn write_snapshot(dir: &Path, gm: usize, tag: &str, on: &[Player]) {
    let body: String = on.iter().map(|&p| snap(gm, p).to_line()).collect();
    atomic_write_logged("livemods", &dir.join(players_file(tag)), &body);
}

fn resume(ports: &[u16]) -> usize {
    ports.iter().map(|&p| resume_inbound_udp(p)).sum()
}

/// One livemods pass (game thread, every 100 ms).
pub(crate) fn tick(dir: &Path, gm: usize, on: &[Player], capable: &HashSet<Player>, ch: &Changed) {
    if ch.has(HANDOVER_PLAYERS_REQ) {
        let req = dir.join(HANDOVER_PLAYERS_REQ);
        if let Ok(tag) = std::fs::read_to_string(&req) {
            let _ = std::fs::remove_file(&req);
            let tag: String = tag.trim().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
            write_snapshot(dir, gm, if tag.is_empty() { "after" } else { &tag }, on);
        }
    }
    PHASE.with(|ph| {
        let mut ph = ph.borrow_mut();
        let next = match &*ph {
            Phase::Told { game_port, qport, query_paused, sent, players, at } => {
                let game = pause_inbound_udp(*game_port);
                let body = format!(
                    "sent={sent}\nplayers={players}\nquery_paused={query_paused}\ngame_paused={}\nreconnect_to_pause_ms={}\n",
                    game.as_ref().map_or(0, |n| *n),
                    at.elapsed().as_millis()
                );
                if let Err(e) = &game {
                    eprintln!("livemods: handover could not pause game input ({e}); the save still runs, input after it may be lost");
                }
                atomic_write_logged("livemods", &dir.join(LIVE_RECONNECT_DONE), &body);
                Some(Phase::Paused { ports: [*qport, *game_port], at: Instant::now() })
            }
            Phase::Paused { ports, at } => {
                let thaw = ch.has(HANDOVER_THAW_REQ) && std::fs::remove_file(dir.join(HANDOVER_THAW_REQ)).is_ok();
                if thaw || at.elapsed() > Duration::from_secs(FREEZE_LIMIT_SECS) {
                    let n = resume(ports);
                    eprintln!("livemods: handover cancelled ({}); resumed {n} socket(s), players rejoin this server", if thaw { "panel" } else { "no swap in time" });
                    crate::broadcast_activity_to(capable, "server", "warn", 6_000, "Server switch cancelled; reconnecting here");
                    Some(Phase::Idle)
                } else {
                    None
                }
            }
            Phase::Idle => None,
        };
        if let Some(n) = next {
            *ph = n;
        }
        if matches!(*ph, Phase::Idle) && ch.has(LIVE_RECONNECT_TXT) {
            if let Some(n) = start(dir, gm, on, capable) {
                *ph = n;
            }
        }
    });
}

fn start(dir: &Path, gm: usize, on: &[Player], capable: &HashSet<Player>) -> Option<Phase> {
    let req = dir.join(LIVE_RECONNECT_TXT);
    let raw = std::fs::read_to_string(&req).ok()?;
    let _ = std::fs::remove_file(&req);
    let Some((addr, game_port, qport, pw)) = parse_reconnect(&raw) else {
        eprintln!("livemods: ignoring malformed {LIVE_RECONNECT_TXT}: {raw:?}");
        return None;
    };
    write_snapshot(dir, gm, "before", on);
    let query_paused = pause_inbound_udp(qport).unwrap_or_else(|e| {
        eprintln!("livemods: handover could not pause the query port ({e})");
        0
    });
    crate::broadcast_activity_to(capable, "server", "active", 15_000, "Moving you to the updated server (nothing lost)...");
    let line = raw.trim_end_matches(['\r', '\n']);
    let travel_url = if pw.is_empty() { addr.clone() } else { format!("{addr}?Password={pw}") };
    let mut sent = 0usize;
    for &p in on {
        let dll = capable.contains(&p);
        let ok = if dll { players::send(p, &format!("reconnect {line}")) } else { players::client_travel(p, &travel_url) };
        sent += usize::from(ok);
        eprintln!("livemods: handover reconnect -> {} (dll={dll}, ok={ok})", players::name(p));
    }
    Some(Phase::Told { game_port, qport, query_paused, sent, players: on.len(), at: Instant::now() })
}

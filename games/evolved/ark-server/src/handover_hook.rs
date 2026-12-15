//! `ark_contracts::handover` hook for the native Rust `ark-server` (contract:
//! `helpers/ark-contracts/src/handover.rs`, mirrored from
//! `ark-render/crates/livemods/src/handover.rs` used by stock C++ servers).
//!
//! The panel writes `handover-players.req` / `live-reconnect.txt` / `handover-thaw.req`
//! into the map's state dir and this hook, polled from the runtime loop, answers with
//! `handover-players-<tag>.tsv` snapshots, tells every connected client to reconnect
//! (OpenARK-capable clients get `arkmods reconnect <line>` via
//! `ClientRunLocalConsoleCommand`, vanilla clients get `ClientTravelInternal`), then —
//! one poll later, after the reconnect RPCs have had a tick to flush — reports
//! `live-reconnect.done` and pauses inbound game input until the panel swaps ports or
//! thaws the handover (`FREEZE_LIMIT_SECS` timeout also resumes).
use ark_contracts::handover::{
    FREEZE_LIMIT_SECS, HANDOVER_PLAYERS_REQ, HANDOVER_THAW_REQ, PlayerSnap, format_reconnect,
    inventory_fingerprint, parse_reconnect, players_file,
};
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::{LIVE_RECONNECT_DONE, LIVE_RECONNECT_TXT};
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

/// Phase of the seamless-handover state machine (mirrors the livemods phases:
/// tell clients first, pause game input one pass later).
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Phase {
    #[default]
    Idle,
    /// Reconnect sent; game input pauses on the next poll so the RPCs flush first.
    Told { sent: usize, players: usize, query_paused: usize, at: Instant },
    /// No inbound game input reaches this world; the panel saves and swaps, or we resume.
    Paused { at: Instant },
}

/// How one connected player must be told to reconnect to the new server.
#[derive(Debug, Clone, PartialEq)]
pub enum ReconnectTarget<'a> {
    /// OpenARK payload client: run `arkmods reconnect <line>` locally.
    Console { line: &'a str },
    /// Vanilla client: `ClientTravelInternal` to this URL.
    Travel { url: &'a str },
}

/// Outcome of one hook poll, consumed by the runtime loop.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PollOutcome {
    /// Inbound game packets/RPCs must be discarded (not dispatched) this tick.
    pub game_paused: bool,
    /// The query port must hide this server (cleared A2S players/Steam ID).
    pub query_hidden: bool,
    /// A thaw/timeout resumed input on this poll.
    pub resumed: bool,
}

/// Polls the panel handover files in `state_dir` and drives the reconnect state machine.
#[derive(Debug, Default)]
pub struct HandoverHook {
    phase: Phase,
}

impl HandoverHook {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    pub fn game_paused(&self) -> bool {
        matches!(self.phase, Phase::Paused { .. })
    }

    /// One pass (runtime calls this every ~100 ms). `snaps` are the currently connected
    /// players, `capable` holds SteamIDs of OpenARK-capable clients, and `tell` sends a
    /// reconnect instruction to one player, returning whether it was sent.
    pub fn poll<F>(
        &mut self,
        state_dir: &Path,
        snaps: &[PlayerSnap],
        capable: &HashSet<u64>,
        mut tell: F,
    ) -> PollOutcome
    where
        F: FnMut(&PlayerSnap, ReconnectTarget<'_>) -> bool,
    {
        self.poll_players_req(state_dir, snaps);

        let mut resumed = false;
        match &self.phase {
            Phase::Told { sent, players, query_paused, at } => {
                let body = format!(
                    "sent={sent}\nplayers={players}\nquery_paused={query_paused}\ngame_paused=1\nreconnect_to_pause_ms={}\n",
                    at.elapsed().as_millis()
                );
                let _ = atomic_write(&state_dir.join(LIVE_RECONNECT_DONE), &body);
                self.phase = Phase::Paused { at: Instant::now() };
            }
            Phase::Paused { at } => {
                let thaw_path = state_dir.join(HANDOVER_THAW_REQ);
                let thaw = thaw_path.exists() && std::fs::remove_file(&thaw_path).is_ok();
                if thaw || at.elapsed() > Duration::from_secs(FREEZE_LIMIT_SECS) {
                    self.phase = Phase::Idle;
                    resumed = true;
                }
            }
            Phase::Idle => {
                if let Some(next) = self.start(state_dir, snaps, capable, &mut tell) {
                    self.phase = next;
                }
            }
        }

        PollOutcome {
            game_paused: self.game_paused(),
            query_hidden: matches!(self.phase, Phase::Told { .. } | Phase::Paused { .. }),
            resumed,
        }
    }

    fn poll_players_req(&self, state_dir: &Path, snaps: &[PlayerSnap]) {
        let req = state_dir.join(HANDOVER_PLAYERS_REQ);
        if let Ok(tag) = std::fs::read_to_string(&req) {
            let _ = std::fs::remove_file(&req);
            let tag: String = tag.trim().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
            write_snapshot(state_dir, snaps, if tag.is_empty() { "after" } else { &tag });
        }
    }

    fn start<F>(
        &self,
        state_dir: &Path,
        snaps: &[PlayerSnap],
        capable: &HashSet<u64>,
        tell: &mut F,
    ) -> Option<Phase>
    where
        F: FnMut(&PlayerSnap, ReconnectTarget<'_>) -> bool,
    {
        let req = state_dir.join(LIVE_RECONNECT_TXT);
        let raw = std::fs::read_to_string(&req).ok()?;
        let _ = std::fs::remove_file(&req);
        let (addr, _game_port, _qport, pw) = parse_reconnect(&raw)?;
        write_snapshot(state_dir, snaps, "before");
        let line = raw.trim_end_matches(['\r', '\n']);
        let travel_url = if pw.is_empty() {
            addr.clone()
        } else {
            format!("{addr}?Password={pw}")
        };
        let mut sent = 0usize;
        for snap in snaps {
            let ok = if capable.contains(&snap.id) {
                tell(snap, ReconnectTarget::Console { line })
            } else {
                tell(snap, ReconnectTarget::Travel { url: &travel_url })
            };
            sent += usize::from(ok);
        }
        // The runtime hides the query identity while Told/Paused (see `query_hidden`).
        Some(Phase::Told { sent, players: snaps.len(), query_paused: 1, at: Instant::now() })
    }
}

fn write_snapshot(state_dir: &Path, snaps: &[PlayerSnap], tag: &str) {
    let body: String = snaps.iter().map(PlayerSnap::to_line).collect();
    let _ = atomic_write(&state_dir.join(players_file(tag)), &body);
}

/// Builds the `PlayerSnap` for one live player from its movement/status/inventory state.
#[allow(clippy::too_many_arguments)]
pub fn player_snap(
    steam_id: u64,
    name: &str,
    at: [f32; 3],
    level: i32,
    alive: bool,
    riding_class: &str,
    ride_item_count: u32,
    items: &[(String, i32)],
) -> PlayerSnap {
    let mut entries: Vec<(String, i32)> = items.to_vec();
    let fingerprint = inventory_fingerprint(&mut entries);
    let quantity = entries
        .iter()
        .map(|(_, q)| u64::from((*q).max(0) as u32))
        .sum();
    PlayerSnap {
        id: steam_id,
        name: name.to_string(),
        alive,
        at,
        level,
        riding: riding_class.to_string(),
        items: entries.len() as u32,
        quantity,
        fingerprint,
        ride_items: ride_item_count,
    }
}

/// Re-exported for callers building reconnect lines in tests/tools.
pub fn reconnect_line(game_addr: &str, qport: u16, password: &str) -> String {
    format_reconnect(game_addr, qport, password)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::handover::{compare_snapshots, parse_snapshot};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "openark-handover-hook-test-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn snap(id: u64) -> PlayerSnap {
        player_snap(
            id,
            &format!("p{id}"),
            [1000.0, -2000.0, 300.0],
            12,
            true,
            "Raptor_Character_BP_C",
            2,
            &[("PrimalItem_WeaponStoneHatchet_C".into(), 1), ("PrimalItemResource_Wood_C".into(), 7)],
        )
    }

    #[test]
    fn players_req_writes_snapshot_that_contract_accepts_with_zero_diffs() {
        let dir = temp_dir("players-req");
        let snaps = vec![snap(76561198000000001), snap(76561198000000002)];
        std::fs::write(dir.join(HANDOVER_PLAYERS_REQ), "after\n").unwrap();

        let mut hook = HandoverHook::new();
        let capable = HashSet::new();
        let out = hook.poll(&dir, &snaps, &capable, |_, _| true);
        assert!(!out.game_paused && !out.resumed);
        assert!(!dir.join(HANDOVER_PLAYERS_REQ).exists(), "request consumed");

        let raw = std::fs::read_to_string(dir.join("handover-players-after.tsv")).unwrap();
        let parsed = parse_snapshot(&raw);
        assert_eq!(parsed.len(), 2);
        assert!(compare_snapshots(&snaps, &parsed).is_empty(), "0 diffs expected: {parsed:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_reconnect_then_done_then_thaw_transitions_and_targets() {
        let dir = temp_dir("reconnect");
        let s1 = snap(1);
        let s2 = snap(2);
        let snaps = vec![s1.clone(), s2.clone()];
        let capable: HashSet<u64> = HashSet::from([1]);
        std::fs::write(
            dir.join(LIVE_RECONNECT_TXT),
            format_reconnect("203.0.113.7:7777", 27015, "joinpw"),
        )
        .unwrap();

        let mut told: Vec<(u64, String)> = Vec::new();
        let mut hook = HandoverHook::new();
        let out = hook.poll(&dir, &snaps, &capable, |snap, target| {
            told.push((
                snap.id,
                match target {
                    ReconnectTarget::Console { line } => format!("console:{line}"),
                    ReconnectTarget::Travel { url } => format!("travel:{url}"),
                },
            ));
            true
        });
        assert!(!out.game_paused, "game input pauses one pass after telling clients");
        assert!(out.query_hidden);
        assert_eq!(
            told,
            vec![
                (1, "console:203.0.113.7:7777|27015|joinpw".to_string()),
                (2, "travel:203.0.113.7:7777?Password=joinpw".to_string()),
            ]
        );
        let before = parse_snapshot(
            &std::fs::read_to_string(dir.join("handover-players-before.tsv")).unwrap(),
        );
        assert!(compare_snapshots(&snaps, &before).is_empty());
        assert!(!dir.join(LIVE_RECONNECT_DONE).exists(), "done only on the next pass");

        // Next pass: reconnect RPCs flushed, game input pauses and done is reported.
        let out = hook.poll(&dir, &snaps, &capable, |_, _| true);
        assert!(out.game_paused && out.query_hidden && !out.resumed);
        let done = std::fs::read_to_string(dir.join(LIVE_RECONNECT_DONE)).unwrap();
        assert!(done.contains("sent=2\n"), "{done}");
        assert!(done.contains("players=2\n"), "{done}");
        assert!(done.contains("query_paused=1\n"), "{done}");
        assert!(done.contains("game_paused=1\n"), "{done}");
        assert!(done.contains("reconnect_to_pause_ms="), "{done}");

        // Thaw resumes cleanly back to Idle.
        std::fs::write(dir.join(HANDOVER_THAW_REQ), "thaw\n").unwrap();
        let out = hook.poll(&dir, &snaps, &capable, |_, _| true);
        assert!(out.resumed && !out.game_paused && !out.query_hidden);
        assert_eq!(hook.phase(), &Phase::Idle);
        assert!(!dir.join(HANDOVER_THAW_REQ).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vanilla_travel_url_omits_password_when_empty() {
        let dir = temp_dir("nopw");
        let snaps = vec![snap(9)];
        std::fs::write(
            dir.join(LIVE_RECONNECT_TXT),
            format_reconnect("203.0.113.7:7777", 27015, ""),
        )
        .unwrap();
        let mut urls = Vec::new();
        let mut hook = HandoverHook::new();
        let _ = hook.poll(&dir, &snaps, &HashSet::new(), |_, target| {
            if let ReconnectTarget::Travel { url } = target {
                urls.push(url.to_string());
            }
            true
        });
        assert_eq!(urls, vec!["203.0.113.7:7777".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

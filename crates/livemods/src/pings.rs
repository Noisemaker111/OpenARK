//! Middle-mouse pings shared between players with the DLL (the client half is
//! crates/ark-render/src/pings.rs). A DLL sends `arkmods ping <x> <y> <z>` (where its
//! player looked); the server gives it an id and sends every DLL player
//! `arkmods pinged <id>|x|y|z|by`, then `arkmods unping <id>` after 30 s or when the same
//! player pings again. A player who joins gets the pings still showing.
//! Waypoints are not ours: the map mod (ReworkedMinimap, Workshop 2863707757) has them.

pub const PING_MS: u64 = 30_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Ping {
    pub id: u32,
    pub pos: [f32; 3],
    pub by: String,
    pub born_ms: u64,
}

/// A DLL's `arkmods ping <x> <y> <z>`.
pub fn parse_client(text: &str) -> Option<[f32; 3]> {
    let rest = text.trim().strip_prefix("arkmods ping ")?;
    let mut it = rest.split(' ');
    let mut pos = [0f32; 3];
    for v in &mut pos {
        *v = it.next()?.parse().ok().filter(|f: &f32| f.is_finite())?;
    }
    Some(pos)
}

/// Text that goes inside a quoted console argument and after a `|`.
pub fn clean(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, '"' | '|' | '\\' | '\t' | '\n' | '\r')).collect::<String>().trim().chars().take(40).collect()
}

pub fn encode(p: &Ping) -> String {
    format!("pinged {}|{:.0}|{:.0}|{:.0}|{}", p.id, p.pos[0], p.pos[1], p.pos[2], p.by)
}

#[derive(Default)]
pub struct Board {
    pub pings: Vec<Ping>,
    next: u32,
}

impl Board {
    /// Adds a ping; returns its id and the same player's previous ping it replaced.
    pub fn add(&mut self, pos: [f32; 3], by: &str, now_ms: u64) -> (u32, Vec<u32>) {
        let replaced: Vec<u32> = self.pings.iter().filter(|p| p.by == by).map(|p| p.id).collect();
        self.pings.retain(|p| p.by != by);
        self.next += 1;
        self.pings.push(Ping { id: self.next, pos, by: by.to_string(), born_ms: now_ms });
        (self.next, replaced)
    }

    pub fn expire(&mut self, now_ms: u64) -> Vec<u32> {
        let gone: Vec<u32> = self.pings.iter().filter(|p| now_ms.saturating_sub(p.born_ms) >= PING_MS).map(|p| p.id).collect();
        self.pings.retain(|p| !gone.contains(&p.id));
        gone
    }
}

#[cfg(target_os = "linux")]
pub use live::{client_command, tick};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::players::{self, Player};
    use std::collections::HashSet;
    use std::sync::Mutex;

    struct Live {
        board: Board,
        /// DLL players who have been sent the pings showing when they joined.
        synced: HashSet<Player>,
    }

    static LIVE: Mutex<Option<Live>> = Mutex::new(None);

    fn now_ms() -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
    }

    fn broadcast(l: &Live, msgs: &[String]) {
        for p in &l.synced {
            for m in msgs {
                players::send(*p, m);
            }
        }
    }

    /// A DLL player's `arkmods ping ...`.
    pub fn client_command(p: Player, text: &str) {
        let Some(pos) = parse_client(text) else { return };
        let Ok(mut g) = LIVE.lock() else { return };
        let Some(l) = g.as_mut() else { return };
        let (id, replaced) = l.board.add(pos, &clean(&players::name(p)), now_ms());
        let mut msgs: Vec<String> = replaced.iter().map(|r| format!("unping {r}")).collect();
        let ping = l.board.pings.iter().find(|q| q.id == id).unwrap();
        eprintln!("livemods: pings: {}", encode(ping));
        msgs.push(encode(ping));
        broadcast(l, &msgs);
    }

    /// Game thread, every 100 ms pass: expires pings and catches up DLL players who just joined.
    pub fn tick(capable: &HashSet<Player>) {
        let Ok(mut g) = LIVE.lock() else { return };
        let l = g.get_or_insert_with(|| Live { board: Board::default(), synced: HashSet::new() });
        l.synced.retain(|p| capable.contains(p));
        for &p in capable {
            if l.synced.insert(p) {
                for q in &l.board.pings {
                    players::send(p, &encode(q));
                }
            }
        }
        let gone = l.board.expire(now_ms());
        if !gone.is_empty() {
            let msgs: Vec<String> = gone.iter().map(|id| format!("unping {id}")).collect();
            broadcast(l, &msgs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_dll_ping() {
        assert_eq!(parse_client("arkmods ping 1.5 -2 300"), Some([1.5, -2.0, 300.0]));
        assert_eq!(parse_client("arkmods ping 1 2"), None);
        assert_eq!(parse_client("arkmods ping 1 2 NaN"), None);
        assert_eq!(parse_client("arkmods mounted 5"), None);
    }

    #[test]
    fn a_new_ping_replaces_the_same_players_and_all_expire() {
        let mut b = Board::default();
        let (p1, _) = b.add([1.0; 3], "Jon", 1000);
        let (p2, r) = b.add([2.0; 3], "Jon", 2000);
        assert_eq!(r, vec![p1]);
        b.add([3.0; 3], "Sam", 2000);
        assert!(b.expire(2000 + PING_MS - 1).is_empty());
        assert_eq!(b.expire(2000 + PING_MS).len(), 2);
        assert!(b.pings.is_empty());
        assert_eq!(encode(&Ping { id: p2, pos: [80000.0, -40000.0, 100.0], by: "Jon".into(), born_ms: 0 }), "pinged 2|80000|-40000|100|Jon");
    }
}

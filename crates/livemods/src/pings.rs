//! World ping relay shared between DLL clients (`arkmods ping <x> <y> <z> [color] [dur_s|style]`).
//! Sends `arkmods pinged <id>|x|y|z|by[|color|dur_s|steam64|style]`, then `arkmods unping <id>` on expiry or replace.

pub const PING_MS: u64 = 30_000;
pub const MIN_PING_SECS: u32 = 5;
pub const MAX_PING_SECS: u32 = 60;
pub const DEFAULT_PING_COLOR: &str = "ffb020";
pub const DEFAULT_PING_STYLE: &str = "default";

#[derive(Clone, Debug, PartialEq)]
pub struct ClientPing {
    pub pos: [f32; 3],
    pub color: Option<String>,
    pub style: Option<String>,
    pub dur_s: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ping {
    pub id: u32,
    pub pos: [f32; 3],
    pub by: String,
    pub born_ms: u64,
    pub duration_ms: u64,
    pub steam64: u64,
    pub color: Option<String>,
    pub style: Option<String>,
}

/// Validates and normalizes a 6-digit hex color (with or without leading `#`).
pub fn parse_hex_color(raw: &str) -> Option<String> {
    let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

/// Validates an optional ping style token (e.g. `arrow`, `chevron`, `danger`, `loot`).
pub fn parse_style(raw: &str) -> Option<String> {
    let s = raw.trim();
    if !s.is_empty() && s.len() <= 24 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        Some(s.to_ascii_lowercase())
    } else {
        None
    }
}

/// Parses `arkmods ping <x> <y> <z> [color] [dur_s|style] [style|dur_s]`.
pub fn parse_client_full(text: &str) -> Option<ClientPing> {
    let rest = text.trim().strip_prefix("arkmods ping ")?;
    let mut it = rest.split_whitespace();
    let mut pos = [0f32; 3];
    for v in &mut pos {
        *v = it.next()?.parse().ok().filter(|f: &f32| f.is_finite() && f.abs() < 1e7)?;
    }
    let mut color = None;
    let mut style = None;
    let mut dur_s = None;
    for tok in it.take(3) {
        if color.is_none()
            && let Some(c) = parse_hex_color(tok)
        {
            color = Some(c);
        } else if dur_s.is_none()
            && let Ok(secs) = tok.parse::<u32>()
        {
            dur_s = Some(secs.clamp(MIN_PING_SECS, MAX_PING_SECS));
        } else if style.is_none()
            && let Some(st) = parse_style(tok)
        {
            style = Some(st);
        } else {
            return None;
        }
    }
    Some(ClientPing { pos, color, style, dur_s })
}

/// Backward-compatible coordinate parser for `arkmods ping <x> <y> <z> [...]`.
pub fn parse_client(text: &str) -> Option<[f32; 3]> {
    parse_client_full(text).map(|p| p.pos)
}

/// Text that goes inside a quoted console argument and after a `|`.
pub fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '"' | '|' | '\\' | '\t' | '\n' | '\r'))
        .collect::<String>()
        .trim()
        .chars()
        .take(40)
        .collect()
}

pub fn encode(p: &Ping) -> String {
    let base = format!("pinged {}|{:.0}|{:.0}|{:.0}|{}", p.id, p.pos[0], p.pos[1], p.pos[2], p.by);
    let has_ext = p.color.is_some() || p.style.is_some() || p.steam64 != 0 || p.duration_ms != PING_MS;
    if !has_ext {
        return base;
    }
    let color = p.color.as_deref().unwrap_or(DEFAULT_PING_COLOR);
    let dur_s = (p.duration_ms / 1000).clamp(MIN_PING_SECS as u64, MAX_PING_SECS as u64);
    let style = p.style.as_deref().unwrap_or(DEFAULT_PING_STYLE);
    format!("{base}|{color}|{dur_s}|{}|{style}", p.steam64)
}

#[derive(Default)]
pub struct Board {
    pub pings: Vec<Ping>,
    next: u32,
}

impl Board {
    /// Adds a ping with default style/duration; returns its id and any replaced ping ids from the same player.
    pub fn add(&mut self, pos: [f32; 3], by: &str, now_ms: u64) -> (u32, Vec<u32>) {
        self.add_with_meta(pos, by, 0, None, None, None, now_ms)
    }

    /// Adds a ping with sender Steam64 ID and optional color, style, and duration.
    #[allow(clippy::too_many_arguments)]
    pub fn add_with_meta(
        &mut self,
        pos: [f32; 3],
        by: &str,
        steam64: u64,
        color: Option<String>,
        style: Option<String>,
        dur_s: Option<u32>,
        now_ms: u64,
    ) -> (u32, Vec<u32>) {
        let same_owner = |p: &Ping| (steam64 != 0 && p.steam64 == steam64) || p.by == by;
        let replaced: Vec<u32> = self.pings.iter().filter(|p| same_owner(p)).map(|p| p.id).collect();
        self.pings.retain(|p| !same_owner(p));
        self.next += 1;
        let duration_ms = dur_s
            .map(|s| u64::from(s.clamp(MIN_PING_SECS, MAX_PING_SECS)) * 1000)
            .unwrap_or(PING_MS);
        self.pings.push(Ping {
            id: self.next,
            pos,
            by: by.to_string(),
            born_ms: now_ms,
            duration_ms,
            steam64,
            color,
            style,
        });
        (self.next, replaced)
    }

    pub fn expire(&mut self, now_ms: u64) -> Vec<u32> {
        let gone: Vec<u32> = self
            .pings
            .iter()
            .filter(|p| now_ms.saturating_sub(p.born_ms) >= p.duration_ms)
            .map(|p| p.id)
            .collect();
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
        let Some(cp) = parse_client_full(text) else { return };
        let Ok(mut g) = LIVE.lock() else { return };
        let Some(l) = g.as_mut() else { return };
        let by = clean(&players::name(p));
        let steam64 = players::steam_id(p);
        let (id, replaced) = l.board.add_with_meta(cp.pos, &by, steam64, cp.color, cp.style, cp.dur_s, now_ms());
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
    fn parses_optional_color_style_and_duration() {
        let p = parse_client_full("arkmods ping 100 -200 50 #38BDF8 20 danger").unwrap();
        assert_eq!(p.pos, [100.0, -200.0, 50.0]);
        assert_eq!(p.color.as_deref(), Some("38bdf8"));
        assert_eq!(p.dur_s, Some(20));
        assert_eq!(p.style.as_deref(), Some("danger"));

        let p2 = parse_client_full("arkmods ping 1 2 3 ff00aa chevron 999").unwrap();
        assert_eq!(p2.color.as_deref(), Some("ff00aa"));
        assert_eq!(p2.style.as_deref(), Some("chevron"));
        assert_eq!(p2.dur_s, Some(MAX_PING_SECS));

        assert!(parse_client_full("arkmods ping 1 2 3 bad|style").is_none());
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
        assert_eq!(
            encode(&Ping {
                id: p2,
                pos: [80000.0, -40000.0, 100.0],
                by: "Jon".into(),
                born_ms: 0,
                duration_ms: PING_MS,
                steam64: 0,
                color: None,
                style: None,
            }),
            "pinged 2|80000|-40000|100|Jon"
        );
    }

    #[test]
    fn extended_ping_encodes_steam64_color_style_and_custom_duration() {
        let mut b = Board::default();
        let (id, _) = b.add_with_meta(
            [1234.0, -5678.0, 90.0],
            "Jon",
            76561198000000042,
            Some("38bdf8".into()),
            Some("danger".into()),
            Some(15),
            5_000,
        );
        let p = b.pings.iter().find(|q| q.id == id).unwrap();
        assert_eq!(encode(p), "pinged 1|1234|-5678|90|Jon|38bdf8|15|76561198000000042|danger");
        assert!(b.expire(19_999).is_empty());
        assert_eq!(b.expire(20_000), vec![id]);
    }
}

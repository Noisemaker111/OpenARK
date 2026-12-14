//! Seamless server handover contract between the panel (`ark gate handover`) and `liblivemods.so`.
//!
//! Order on a map with players (each step a file in the map's state dir):
//! 1. panel writes `live-reconnect.txt` (`host:port|qport|password`) once the background server is ready;
//! 2. livemods snapshots every player (`handover-players-before.tsv`), stops answering the Steam
//!    query port (so clients can't read the old server's Steam ID), and tells every client to reconnect;
//! 3. one pass later (the reconnect RPCs are flushed) livemods stops taking game-port input and writes
//!    `live-reconnect.done`: from here nothing a player does reaches the old world;
//! 4. panel saves, diffs, swaps; clients rejoin the new process; panel writes `handover-players.req`
//!    (`after`) to the new server and compares `handover-players-after.tsv` with the first snapshot.
//!
//! A handover that fails before the swap writes `handover-thaw.req` (livemods also resumes on its own
//! after [`FREEZE_LIMIT_SECS`]), and clients still waiting on the query port rejoin the old server.

/// Panel -> livemods: tag (`before`/`after`) of a player snapshot to write now.
pub const HANDOVER_PLAYERS_REQ: &str = "handover-players.req";
/// Panel -> livemods: resume input on the old server (handover cancelled before the swap).
pub const HANDOVER_THAW_REQ: &str = "handover-thaw.req";
/// Seconds the old server stays paused before it resumes by itself (the panel never swapped).
pub const FREEZE_LIMIT_SECS: u64 = 30;

/// `handover-players-<tag>.tsv`.
pub fn players_file(tag: &str) -> String {
    format!("handover-players-{tag}.tsv")
}

/// `host:port|qport|password` (the password may contain `|`; nothing follows it).
pub fn format_reconnect(game_addr: &str, qport: u16, password: &str) -> String {
    format!("{game_addr}|{qport}|{password}\n")
}

/// `(game_addr, game_port, qport, password)` from a reconnect line.
pub fn parse_reconnect(raw: &str) -> Option<(String, u16, u16, String)> {
    let line = raw.trim_end_matches(['\r', '\n']);
    let mut p = line.splitn(3, '|');
    let addr = p.next()?.trim();
    let game_port = addr.rsplit_once(':')?.1.parse::<u16>().ok().filter(|&g| g > 0)?;
    let qport = p.next()?.trim().parse::<u16>().ok().filter(|&q| q > 0)?;
    Some((addr.to_string(), game_port, qport, p.next().unwrap_or("").to_string()))
}

/// What a player has at one moment: where they are, what they ride, and what they carry.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlayerSnap {
    pub id: u64,
    pub name: String,
    pub alive: bool,
    pub at: [f32; 3],
    pub level: i32,
    /// Class of the creature ridden, empty on foot.
    pub riding: String,
    pub items: u32,
    pub quantity: u64,
    /// FNV-1a of the sorted `class:quantity` list of the player's own inventory.
    pub fingerprint: u64,
    /// Items in the ridden creature's inventory.
    pub ride_items: u32,
}

const FIELDS: usize = 12;

impl PlayerSnap {
    pub fn to_line(&self) -> String {
        let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
        format!(
            "{}\t{}\t{}\t{:.0}\t{:.0}\t{:.0}\t{}\t{}\t{}\t{}\t{:016x}\t{}\n",
            self.id,
            clean(&self.name),
            u8::from(self.alive),
            self.at[0],
            self.at[1],
            self.at[2],
            self.level,
            clean(&self.riding),
            self.items,
            self.quantity,
            self.fingerprint,
            self.ride_items
        )
    }

    pub fn parse_line(line: &str) -> Option<Self> {
        let f: Vec<&str> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
        if f.len() != FIELDS {
            return None;
        }
        Some(Self {
            id: f[0].parse().ok()?,
            name: f[1].to_string(),
            alive: f[2] == "1",
            at: [f[3].parse().ok()?, f[4].parse().ok()?, f[5].parse().ok()?],
            level: f[6].parse().ok()?,
            riding: f[7].to_string(),
            items: f[8].parse().ok()?,
            quantity: f[9].parse().ok()?,
            fingerprint: u64::from_str_radix(f[10], 16).ok()?,
            ride_items: f[11].parse().ok()?,
        })
    }
}

pub fn parse_snapshot(raw: &str) -> Vec<PlayerSnap> {
    raw.lines().filter_map(PlayerSnap::parse_line).collect()
}

/// FNV-1a over the sorted `class:quantity` entries, so slot order never matters.
pub fn inventory_fingerprint(entries: &mut [(String, i32)]) -> u64 {
    entries.sort();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (class, qty) in entries.iter() {
        for b in format!("{class}:{qty};").bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// Farther than this (UE units, ~5 m) from where they were saved counts as moved.
pub const MOVED_UU: f32 = 500.0;

/// Every difference between a player's state before the switch and after it ("" = nothing lost).
pub fn compare_player(before: &PlayerSnap, after: Option<&PlayerSnap>) -> Vec<String> {
    let Some(a) = after else { return vec!["not back on the new server".into()] };
    let mut out = Vec::new();
    if before.alive != a.alive {
        out.push(format!("alive {} -> {}", before.alive, a.alive));
    }
    if !before.alive {
        return out;
    }
    let d = ((before.at[0] - a.at[0]).powi(2) + (before.at[1] - a.at[1]).powi(2) + (before.at[2] - a.at[2]).powi(2)).sqrt();
    if d > MOVED_UU {
        out.push(format!("moved {d:.0} uu"));
    }
    if before.level != a.level {
        out.push(format!("level {} -> {}", before.level, a.level));
    }
    if before.riding != a.riding {
        out.push(format!("riding '{}' -> '{}'", before.riding, a.riding));
    }
    if (before.items, before.quantity, before.fingerprint) != (a.items, a.quantity, a.fingerprint) {
        out.push(format!("inventory {} items/{} qty -> {} items/{} qty", before.items, before.quantity, a.items, a.quantity));
    }
    if before.ride_items != a.ride_items {
        out.push(format!("mount inventory {} -> {} items", before.ride_items, a.ride_items));
    }
    out
}

/// `(player name, differences)` for every player in `before` whose state changed or who is missing.
pub fn compare_snapshots(before: &[PlayerSnap], after: &[PlayerSnap]) -> Vec<(String, Vec<String>)> {
    before
        .iter()
        .filter_map(|b| {
            let diffs = compare_player(b, after.iter().find(|a| a.id == b.id));
            (!diffs.is_empty()).then(|| (b.name.clone(), diffs))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(id: u64) -> PlayerSnap {
        PlayerSnap {
            id,
            name: format!("p{id}"),
            alive: true,
            at: [1000.0, -2000.0, 300.0],
            level: 12,
            riding: "Raptor_Character_BP_C".into(),
            items: 3,
            quantity: 57,
            fingerprint: 0xdead_beef,
            ride_items: 2,
        }
    }

    #[test]
    fn reconnect_line_round_trips_and_keeps_pipes_in_the_password() {
        let l = format_reconnect("1.2.3.4:7777", 27015, "a|b");
        assert_eq!(l, "1.2.3.4:7777|27015|a|b\n");
        assert_eq!(parse_reconnect(&l), Some(("1.2.3.4:7777".into(), 7777, 27015, "a|b".into())));
        assert_eq!(parse_reconnect("h:7777|27015|"), Some(("h:7777".into(), 7777, 27015, String::new())));
        assert_eq!(parse_reconnect("h:0|27015|"), None);
        assert_eq!(parse_reconnect("h:7777|x|"), None);
    }

    #[test]
    fn snapshot_lines_round_trip_and_tabs_in_names_cannot_break_them() {
        let mut s = snap(76561198000000001);
        s.name = "tab\tname".into();
        let back = PlayerSnap::parse_line(&s.to_line()).unwrap();
        assert_eq!(back.name, "tab name");
        assert_eq!(back.fingerprint, s.fingerprint);
        assert_eq!(parse_snapshot(&format!("{}garbage\n{}", s.to_line(), snap(2).to_line())).len(), 2);
    }

    #[test]
    fn fingerprint_ignores_slot_order_but_not_quantities() {
        let a = inventory_fingerprint(&mut vec![("Stone".into(), 50), ("Wood".into(), 7)]);
        let b = inventory_fingerprint(&mut vec![("Wood".into(), 7), ("Stone".into(), 50)]);
        let c = inventory_fingerprint(&mut vec![("Wood".into(), 6), ("Stone".into(), 50)]);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn same_state_is_nothing_lost_and_each_loss_is_named() {
        let b = snap(1);
        assert!(compare_player(&b, Some(&b)).is_empty());
        let mut moved = b.clone();
        moved.at[0] += 400.0;
        assert!(compare_player(&b, Some(&moved)).is_empty(), "within 5 m is the same spot");
        moved.at[0] += 200.0;
        assert_eq!(compare_player(&b, Some(&moved)), vec!["moved 600 uu"]);
        let mut lost = b.clone();
        lost.items = 2;
        lost.riding.clear();
        let d = compare_player(&b, Some(&lost));
        assert!(d.iter().any(|x| x.starts_with("riding")) && d.iter().any(|x| x.starts_with("inventory")), "{d:?}");
        assert_eq!(compare_player(&b, None), vec!["not back on the new server"]);
        let mut dead = b.clone();
        dead.alive = false;
        assert!(compare_player(&dead, Some(&dead)).is_empty(), "a dead player's body state is not compared");
    }

    #[test]
    fn compares_by_steam_id_not_by_order() {
        let before = vec![snap(1), snap(2)];
        let after = vec![snap(2), snap(1)];
        assert!(compare_snapshots(&before, &after).is_empty());
        let r = compare_snapshots(&before, &[snap(2)]);
        assert_eq!(r, vec![("p1".to_string(), vec!["not back on the new server".to_string()])]);
    }
}

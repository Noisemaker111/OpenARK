//! World & live creature ping relay shared between DLL clients
//! (`arkmods ping <x> <y> <z> [color] [dur_s|style] [dino=<id1>:<id2>:<status>:<level>:<name>]`).
//! Sends `arkmods pinged <id>|x|y|z|by[|color|dur_s|steam64|style[|dino=id1:id2|label|status]]`,
//! streams 5 Hz position updates while a pinged creature moves, and sends `arkmods unping <id>`
//! immediately on creature death, expiry, or replace.

pub const PING_MS: u64 = 30_000;
pub const MIN_PING_SECS: u32 = 5;
pub const MAX_PING_SECS: u32 = 60;
pub const DEFAULT_PING_COLOR: &str = "ffb020";
pub const DEFAULT_PING_STYLE: &str = "default";
/// Server creature position refresh cadence (2 Hz) for out-of-range clients / minimap markers.
/// Clients inside replication range follow the dino locally at 60–144 Hz via `FWeakObjectPtr`.
pub const CREATURE_UPDATE_INTERVAL_MS: u64 = 500;
/// Minimum creature movement (150 uu = 1.5 m) required to emit a live position refresh.
pub const CREATURE_MOVE_EPSILON_UU: f32 = 150.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatureMeta {
    pub dino_id1: u32,
    pub dino_id2: u32,
    pub label: String,
    pub kind: String,
    /// Optional trailing taming metadata (`M` | `F` | `-`), preserved verbatim over the wire.
    pub sex: Option<String>,
    /// Optional max torpor (rounded integer), preserved verbatim over the wire.
    pub max_torpor: Option<u32>,
    /// Optional tame method code (`0`=untameable, `1`=knockout, `2`=passive, `3`=special),
    /// preserved verbatim over the wire.
    pub tame_mode: Option<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClientPing {
    pub pos: [f32; 3],
    pub color: Option<String>,
    pub style: Option<String>,
    pub dur_s: Option<u32>,
    pub creature: Option<CreatureMeta>,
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
    pub creature: Option<CreatureMeta>,
    /// Server-side `WeakPtr::key()` for live creature tracking (`0` for ground pings).
    pub actor_key: u64,
    pub last_broadcast_pos: [f32; 3],
    pub last_broadcast_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CreatureStep {
    Unchanged,
    BroadcastUpdate(String),
    Unping(u32),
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

/// Normalizes a creature status tag (`tamed|ally|enemy|unconscious|alpha|hostile|passive`,
/// with optional `status=` prefix and legacy `wild` alias).
pub fn normalize_creature_status(raw: &str) -> &'static str {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("status=")
        .or_else(|| trimmed.strip_prefix("STATUS="))
        .unwrap_or(trimmed);
    match stripped.trim().to_ascii_lowercase().as_str() {
        "tamed" | "tribe" => "tamed",
        "ally" | "allied" => "ally",
        "enemy" => "enemy",
        "unconscious" | "ko" | "sleeping" | "knocked_out" => "unconscious",
        "alpha" | "boss" => "alpha",
        "hostile" | "carnivore" | "aggro" => "hostile",
        _ => "passive",
    }
}

fn parse_creature_sex(raw: &str) -> String {
    match raw.trim().to_ascii_uppercase().as_str() {
        "M" | "MALE" => "M".to_string(),
        "F" | "FEMALE" => "F".to_string(),
        _ => "-".to_string(),
    }
}

fn parse_creature_suffix(raw: &str) -> Option<CreatureMeta> {
    let mut parts = raw.trim().splitn(8, ':');
    let dino_id1 = parts.next()?.trim().parse::<u32>().ok()?;
    let dino_id2 = parts.next()?.trim().parse::<u32>().ok()?;
    let kind = normalize_creature_status(parts.next()?).to_string();
    let level = parts.next()?.trim().parse::<u32>().ok()?;
    let name_raw = clean(parts.next().unwrap_or("Creature"));
    let name = if name_raw.is_empty() { "Creature".to_string() } else { name_raw };
    let label = if level > 0 && !name.starts_with("Lv ") {
        clean(&format!("Lv {level} {name}"))
    } else {
        name
    };
    let sex = parts.next().map(parse_creature_sex);
    let max_torpor = parts.next().and_then(|s| s.trim().parse::<u32>().ok());
    let tame_mode = parts.next().and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "t" | "yes" | "ko" | "knockout" => Some(1),
        "2" | "passive" | "waking" => Some(2),
        "3" | "special" => Some(3),
        "0" | "false" | "f" | "no" | "none" => Some(0),
        _ => None,
    });
    Some(CreatureMeta { dino_id1, dino_id2, label, kind, sex, max_torpor, tame_mode })
}

/// Parses `arkmods ping <x> <y> <z> [color] [dur_s|style] [style|dur_s] [dino=<id1>:<id2>:<kind>:<level>:<name>]`.
pub fn parse_client_full(text: &str) -> Option<ClientPing> {
    let rest = text.trim().strip_prefix("arkmods ping ")?;
    let (head, creature) = if let Some((h, dino_raw)) = rest.split_once(" dino=") {
        (h, Some(parse_creature_suffix(dino_raw)?))
    } else {
        (rest, None)
    };
    let mut it = head.split_whitespace();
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
    if creature.is_some() && style.is_none() {
        style = Some("creature".to_string());
    }
    Some(ClientPing { pos, color, style, dur_s, creature })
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
    let has_ext = p.color.is_some()
        || p.style.is_some()
        || p.steam64 != 0
        || p.duration_ms != PING_MS
        || p.creature.is_some();
    if !has_ext {
        return base;
    }
    let color = p.color.as_deref().unwrap_or(DEFAULT_PING_COLOR);
    let dur_s = (p.duration_ms / 1000).clamp(MIN_PING_SECS as u64, MAX_PING_SECS as u64);
    let style = p.style.as_deref().unwrap_or(DEFAULT_PING_STYLE);
    let ext = format!("{base}|{color}|{dur_s}|{}|{style}", p.steam64);
    if let Some(c) = &p.creature {
        let base_c = format!("{ext}|dino={}:{}|{}|{}", c.dino_id1, c.dino_id2, c.label, c.kind);
        if c.sex.is_some() || c.max_torpor.is_some() || c.tame_mode.is_some() {
            let sex = c.sex.as_deref().unwrap_or("-");
            let torp = c.max_torpor.unwrap_or(0);
            let tame = c.tame_mode.unwrap_or(0);
            format!("{base_c}|{sex}|{torp}|{tame}")
        } else {
            base_c
        }
    } else {
        ext
    }
}

/// Encodes live server taming multipliers for the client ping tame card (`ping_rates <tame>|<food>|<wild_food>|<wild_torpor>`).
pub fn encode_rates(taming_speed: f32, dino_food_drain: f32, wild_food_drain: f32, wild_torpor_drain: f32) -> String {
    let clean_f = |v: f32| if v.is_finite() && v > 0.0 { v } else { 1.0 };
    format!(
        "ping_rates {:.3}|{:.3}|{:.3}|{:.3}",
        clean_f(taming_speed),
        clean_f(dino_food_drain),
        clean_f(wild_food_drain),
        clean_f(wild_torpor_drain),
    )
}

#[derive(Default)]
pub struct Board {
    pub pings: Vec<Ping>,
    next: u32,
}

impl Board {
    /// Adds a ping with default style/duration; returns its id and any replaced ping ids from the same player.
    pub fn add(&mut self, pos: [f32; 3], by: &str, now_ms: u64) -> (u32, Vec<u32>) {
        self.add_with_creature(pos, by, 0, None, None, None, None, 0, now_ms)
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
        self.add_with_creature(pos, by, steam64, color, style, dur_s, None, 0, now_ms)
    }

    /// Adds a ground or live creature ping; replaces any prior ping from the same player.
    #[allow(clippy::too_many_arguments)]
    pub fn add_with_creature(
        &mut self,
        pos: [f32; 3],
        by: &str,
        steam64: u64,
        color: Option<String>,
        style: Option<String>,
        dur_s: Option<u32>,
        creature: Option<CreatureMeta>,
        actor_key: u64,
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
            creature,
            actor_key,
            last_broadcast_pos: pos,
            last_broadcast_ms: now_ms,
        });
        (self.next, replaced)
    }

    /// Steps a server-tracked creature ping: auto-unpings if the creature died or despawned, or
    /// emits a throttled (5 Hz) position refresh when it moved > `CREATURE_MOVE_EPSILON_UU`.
    pub fn step_creature(
        &mut self,
        id: u32,
        alive: bool,
        live_pos: Option<[f32; 3]>,
        now_ms: u64,
    ) -> CreatureStep {
        let Some(idx) = self.pings.iter().position(|p| p.id == id) else {
            return CreatureStep::Unchanged;
        };
        if !alive {
            self.pings.remove(idx);
            return CreatureStep::Unping(id);
        }
        if let Some(pos) = live_pos.filter(|v| v.iter().all(|c| c.is_finite())) {
            let p = &mut self.pings[idx];
            p.pos = pos;
            let dx = pos[0] - p.last_broadcast_pos[0];
            let dy = pos[1] - p.last_broadcast_pos[1];
            let dz = pos[2] - p.last_broadcast_pos[2];
            let moved_sq = dx * dx + dy * dy + dz * dz;
            if moved_sq > CREATURE_MOVE_EPSILON_UU * CREATURE_MOVE_EPSILON_UU
                && now_ms.saturating_sub(p.last_broadcast_ms) >= CREATURE_UPDATE_INTERVAL_MS
            {
                p.last_broadcast_pos = pos;
                p.last_broadcast_ms = now_ms;
                return CreatureStep::BroadcastUpdate(encode(p));
            }
        }
        CreatureStep::Unchanged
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
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{WeakPtr, is_valid_uobj, weak_get, weak_of};
    use ark_server_abi::world::{
        actor_location_arr, actor_root_location, for_each_actor_while, game_world, get_world_from_actor,
    };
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

    fn read_live_rates_msg() -> Option<String> {
        let world = game_world();
        if !unsafe { is_valid_uobj(world) } {
            return None;
        }
        let gm = unsafe { ark_server_abi::ue::read::<usize>(world + ark_server_abi::offsets::WORLD_AUTH_GAME_MODE) };
        if !unsafe { is_valid_uobj(gm) } {
            return None;
        }
        let f = |name: &'static str| reflect::get::<f32>(gm, name).filter(|v| v.is_finite() && *v > 0.0).unwrap_or(1.0);
        Some(encode_rates(
            f("TamingSpeedMultiplier"),
            f("DinoCharacterFoodDrainMultiplier"),
            f("WildDinoCharacterFoodDrainMultiplier"),
            f("WildDinoTorporDrainMultiplier"),
        ))
    }

    fn broadcast(l: &Live, msgs: &[String]) {
        for p in &l.synced {
            for m in msgs {
                players::send(*p, m);
            }
        }
    }

    fn creature_world_pos(actor: usize) -> Option<[f32; 3]> {
        if let Some(v) = actor_root_location(actor) {
            let arr = [v.x, v.y, v.z];
            if arr.iter().all(|c| c.is_finite()) && (arr[0] != 0.0 || arr[1] != 0.0 || arr[2] != 0.0) {
                return Some(arr);
            }
        }
        actor_location_arr(actor).filter(|p| p.iter().all(|c| c.is_finite()))
    }

    /// Resolves the live `APrimalDinoCharacter` actor in `UWorld` once on ping creation
    /// (by exact `DinoID1`/`DinoID2`, or nearest alive creature within 6.5 m if IDs are 0).
    fn resolve_creature_actor(
        world: usize,
        dino_id1: u32,
        dino_id2: u32,
        hint_pos: [f32; 3],
    ) -> Option<(u64, u32, u32, [f32; 3])> {
        if world < 0x10000 {
            return None;
        }
        let want_ids = dino_id1 != 0 || dino_id2 != 0;
        let mut best: Option<(f32, usize, u32, u32, [f32; 3])> = None;
        for_each_actor_while(world, |a| {
            if !unsafe { is_valid_uobj(a) }
                || !reflect::is_a(a, "PrimalDinoCharacter")
                || reflect::get_bool(a, "bIsDead") == Some(true)
            {
                return true;
            }
            let id1 = reflect::get::<i32>(a, "DinoID1").unwrap_or(0) as u32;
            let id2 = reflect::get::<i32>(a, "DinoID2").unwrap_or(0) as u32;
            if want_ids {
                if id1 == dino_id1 && id2 == dino_id2 {
                    if let Some(pos) = creature_world_pos(a) {
                        best = Some((0.0, a, id1, id2, pos));
                        return false;
                    }
                }
            } else if let Some(pos) = creature_world_pos(a) {
                let d2 = (pos[0] - hint_pos[0]).powi(2)
                    + (pos[1] - hint_pos[1]).powi(2)
                    + (pos[2] - hint_pos[2]).powi(2);
                if d2 <= 650.0 * 650.0 && best.is_none_or(|(bd, ..)| d2 < bd) {
                    best = Some((d2, a, id1, id2, pos));
                }
            }
            true
        });
        best.map(|(_, a, id1, id2, pos)| (weak_of(a).key(), id1, id2, pos))
    }

    /// A DLL player's `arkmods ping ...`.
    pub fn client_command(p: Player, text: &str) {
        let Some(mut cp) = parse_client_full(text) else { return };
        let mut actor_key = 0u64;
        if let Some(c) = cp.creature.as_mut() {
            let world = {
                let w = unsafe { get_world_from_actor(p.pc) };
                if w >= 0x10000 { w } else { game_world() }
            };
            if let Some((key, id1, id2, live_pos)) = resolve_creature_actor(world, c.dino_id1, c.dino_id2, cp.pos) {
                actor_key = key;
                if c.dino_id1 == 0 && c.dino_id2 == 0 {
                    c.dino_id1 = id1;
                    c.dino_id2 = id2;
                }
                cp.pos = live_pos;
            }
        }
        let Ok(mut g) = LIVE.lock() else { return };
        let Some(l) = g.as_mut() else { return };
        let by = clean(&players::name(p));
        let steam64 = players::steam_id(p);
        let (id, replaced) = l.board.add_with_creature(
            cp.pos,
            &by,
            steam64,
            cp.color,
            cp.style,
            cp.dur_s,
            cp.creature,
            actor_key,
            now_ms(),
        );
        let mut msgs: Vec<String> = replaced.iter().map(|r| format!("unping {r}")).collect();
        let ping = l.board.pings.iter().find(|q| q.id == id).unwrap();
        eprintln!("livemods: pings: {}", encode(ping));
        msgs.push(encode(ping));
        broadcast(l, &msgs);
    }

    /// Game thread, every 100 ms pass: tracks active creature pings (0 work when none active),
    /// auto-unpings dead/despawned creatures, expires pings, and catches up newly joined DLL players.
    pub fn tick(capable: &HashSet<Player>) {
        let Ok(mut g) = LIVE.lock() else { return };
        let l = g.get_or_insert_with(|| Live { board: Board::default(), synced: HashSet::new() });
        l.synced.retain(|p| capable.contains(p));
        let now = now_ms();

        // Stream live position updates (5 Hz) and auto-unping on death ONLY while creature pings exist.
        let tracked: Vec<(u32, u64)> = l
            .board
            .pings
            .iter()
            .filter(|q| q.actor_key != 0)
            .map(|q| (q.id, q.actor_key))
            .collect();
        if !tracked.is_empty() {
            let mut msgs = Vec::new();
            for (id, key) in tracked {
                let actor = weak_get(&WeakPtr::from_key(key));
                let alive = actor != 0
                    && unsafe { is_valid_uobj(actor) }
                    && reflect::get_bool(actor, "bIsDead") != Some(true);
                let live_pos = if alive { creature_world_pos(actor) } else { None };
                match l.board.step_creature(id, alive, live_pos, now) {
                    CreatureStep::Unchanged => {}
                    CreatureStep::BroadcastUpdate(line) => msgs.push(line),
                    CreatureStep::Unping(uid) => msgs.push(format!("unping {uid}")),
                }
            }
            if !msgs.is_empty() {
                broadcast(l, &msgs);
            }
        }

        for &p in capable {
            if l.synced.insert(p) {
                if let Some(rates_msg) = read_live_rates_msg() {
                    players::send(p, &rates_msg);
                }
                for q in &l.board.pings {
                    players::send(p, &encode(q));
                }
            }
        }
        let gone = l.board.expire(now);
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
                creature: None,
                actor_key: 0,
                last_broadcast_pos: [80000.0, -40000.0, 100.0],
                last_broadcast_ms: 0,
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

    #[test]
    fn creature_ping_parses_encodes_streams_movement_and_auto_unpings_on_death() {
        let cp = parse_client_full(
            "arkmods ping 12000 -4000 350 f2b84b 25 dino=111222:333444:passive:145:Dire Bear",
        )
        .unwrap();
        assert_eq!(cp.pos, [12000.0, -4000.0, 350.0]);
        assert_eq!(cp.color.as_deref(), Some("f2b84b"));
        assert_eq!(cp.dur_s, Some(25));
        assert_eq!(cp.style.as_deref(), Some("creature"));
        assert_eq!(
            cp.creature,
            Some(CreatureMeta {
                dino_id1: 111222,
                dino_id2: 333444,
                label: "Lv 145 Dire Bear".into(),
                kind: "passive".into(),
                sex: None,
                max_torpor: None,
                tame_mode: None,
            })
        );

        let mut b = Board::default();
        let (id, _) = b.add_with_creature(
            cp.pos,
            "Jon",
            76561198000000001,
            cp.color,
            cp.style,
            cp.dur_s,
            cp.creature,
            0xABCD_0001,
            10_000,
        );
        let p = b.pings.iter().find(|q| q.id == id).unwrap();
        assert_eq!(
            encode(p),
            "pinged 1|12000|-4000|350|Jon|f2b84b|25|76561198000000001|creature|dino=111222:333444|Lv 145 Dire Bear|passive"
        );

        // Small jitter (< 150 uu) or too soon (< 500 ms) emits NO wire spam.
        assert_eq!(b.step_creature(id, true, Some([12080.0, -4000.0, 350.0]), 10_600), CreatureStep::Unchanged);
        assert_eq!(b.step_creature(id, true, Some([12500.0, -4000.0, 350.0]), 10_300), CreatureStep::Unchanged);

        // Real movement (> 150 uu) after >= 500 ms broadcasts updated position with same ID & creature tag!
        assert_eq!(
            b.step_creature(id, true, Some([12600.0, -3900.0, 360.0]), 10_550),
            CreatureStep::BroadcastUpdate(
                "pinged 1|12600|-3900|360|Jon|f2b84b|25|76561198000000001|creature|dino=111222:333444|Lv 145 Dire Bear|passive".into()
            )
        );

        // Creature dies -> immediately removed from Board and emits Unping(id)!
        assert_eq!(b.step_creature(id, false, None, 10_700), CreatureStep::Unping(id));
        assert!(b.pings.is_empty());
    }

    #[test]
    fn all_seven_dino_statuses_roundtrip_without_collapsing() {
        let cases = [
            ("tamed", "48d67c", "tamed"),
            ("ally", "46c8f5", "ally"),
            ("enemy", "f04e5a", "enemy"),
            ("unconscious", "b56bff", "unconscious"),
            ("alpha", "ff7a26", "alpha"),
            ("hostile", "e84d4d", "hostile"),
            ("passive", "f2b84b", "passive"),
            ("status=unconscious", "b56bff", "unconscious"),
            ("wild", "f2b84b", "passive"),
        ];
        for (idx, (wire_in, hex, expected_status)) in cases.iter().enumerate() {
            let cmd = format!(
                "arkmods ping 100 200 300 {hex} 20 dino=10:{}:{wire_in}:150:Rex",
                idx + 1
            );
            let cp = parse_client_full(&cmd).expect("valid status ping");
            let meta = cp.creature.as_ref().expect("creature meta");
            assert_eq!(meta.kind, *expected_status, "input={wire_in}");
            let mut b = Board::default();
            let (id, _) = b.add_with_creature(
                cp.pos,
                "Jon",
                76561198000000001,
                cp.color,
                cp.style,
                cp.dur_s,
                cp.creature,
                0,
                1000,
            );
            let encoded = encode(b.pings.iter().find(|p| p.id == id).unwrap());
            assert!(
                encoded.ends_with(&format!("|Lv 150 Rex|{expected_status}")),
                "encoded={encoded}"
            );
        }
    }

    #[test]
    fn preserves_optional_trailing_sex_max_torpor_and_tameable_wire_fields() {
        let cmd = "arkmods ping 500 -600 120 e84d4d 20 dino=444:555:hostile:145:Rex:F:14560:1";
        let cp = parse_client_full(cmd).expect("parse extended creature ping");
        let meta = cp.creature.clone().expect("creature meta");
        assert_eq!(meta.dino_id1, 444);
        assert_eq!(meta.dino_id2, 555);
        assert_eq!(meta.label, "Lv 145 Rex");
        assert_eq!(meta.kind, "hostile");
        assert_eq!(meta.sex.as_deref(), Some("F"));
        assert_eq!(meta.max_torpor, Some(14560));
        assert_eq!(meta.tame_mode, Some(1));

        let mut b = Board::default();
        let (id, _) = b.add_with_creature(
            cp.pos,
            "Shane",
            76561198000000002,
            cp.color,
            cp.style,
            cp.dur_s,
            cp.creature,
            0,
            5_000,
        );
        let p = b.pings.iter().find(|q| q.id == id).unwrap();
        assert_eq!(
            encode(p),
            "pinged 1|500|-600|120|Shane|e84d4d|20|76561198000000002|creature|dino=444:555|Lv 145 Rex|hostile|F|14560|1"
        );

        // Genderless untameable creature (`-`, `0`, `0`) also preserves verbatim.
        let alpha_cmd = "arkmods ping 10 20 30 ff7a26 20 dino=777:888:alpha:120:Alpha Rex:-:0:0";
        let cp2 = parse_client_full(alpha_cmd).expect("parse untameable alpha ping");
        let (id2, _) = b.add_with_creature(
            cp2.pos,
            "Jon",
            76561198000000001,
            cp2.color,
            cp2.style,
            cp2.dur_s,
            cp2.creature,
            0,
            6_000,
        );
        let p2 = b.pings.iter().find(|q| q.id == id2).unwrap();
        assert_eq!(
            encode(p2),
            "pinged 2|10|20|30|Jon|ff7a26|20|76561198000000001|creature|dino=777:888|Lv 120 Alpha Rex|alpha|-|0|0"
        );

        // Passive-tame mode (`2`) and special-tame mode (`3`) also preserve verbatim over the wire.
        let passive_cmd = "arkmods ping 50 60 70 f2b84b 20 dino=901:902:passive:150:Basilosaurus:F:0:2";
        let cp3 = parse_client_full(passive_cmd).expect("parse passive creature ping");
        assert_eq!(cp3.creature.as_ref().and_then(|c| c.tame_mode), Some(2));
        let (id3, _) = b.add_with_creature(cp3.pos, "Sam", 76561198000000003, cp3.color, cp3.style, cp3.dur_s, cp3.creature, 0, 7_000);
        assert_eq!(
            encode(b.pings.iter().find(|q| q.id == id3).unwrap()),
            "pinged 3|50|60|70|Sam|f2b84b|20|76561198000000003|creature|dino=901:902|Lv 150 Basilosaurus|passive|F|0|2"
        );
        assert_eq!(encode_rates(15.0, 1.0, 1.3, 0.8), "ping_rates 15.000|1.000|1.300|0.800");
    }

    #[test]
    fn quick_click_dino_and_ground_pings_broadcast_full_taming_metadata_to_tribe() {
        let mut b = Board::default();
        // Quick-click wild dino ping from Jon -> full wire broadcast delivered to every connected tribe member.
        let dino_cmd = "arkmods ping 8000 200 100 e84d4d 25 dino=10:20:hostile:145:Rex:F:14560:1";
        let cp = parse_client_full(dino_cmd).expect("parse quick-click dino ping");
        let (id1, replaced1) = b.add_with_creature(
            cp.pos,
            "Jon",
            76561198000000001,
            cp.color,
            cp.style,
            cp.dur_s,
            cp.creature,
            0,
            1_000,
        );
        assert!(replaced1.is_empty());
        assert_eq!(
            encode(b.pings.iter().find(|p| p.id == id1).unwrap()),
            "pinged 1|8000|200|100|Jon|e84d4d|25|76561198000000001|creature|dino=10:20|Lv 145 Rex|hostile|F|14560|1"
        );

        // Follow-up quick-click ground ping from Jon replaces only Jon's prior ping and broadcasts plain ground ping.
        let ground_cmd = "arkmods ping 1200 -3400 50 ffb020 20";
        let gp = parse_client_full(ground_cmd).expect("parse quick-click ground ping");
        let (id2, replaced2) = b.add_with_creature(
            gp.pos,
            "Jon",
            76561198000000001,
            gp.color,
            gp.style,
            gp.dur_s,
            gp.creature,
            0,
            2_000,
        );
        assert_eq!(replaced2, vec![id1]);
        assert_eq!(
            encode(b.pings.iter().find(|p| p.id == id2).unwrap()),
            "pinged 2|1200|-3400|50|Jon|ffb020|20|76561198000000001|default"
        );
    }
}

//! Compiler-checked wire contract for `livemods` <-> `ark-render` map social messages
//! (`mapplayers <seq>/<total> ...` and `mapmeta <policy>|<is_admin>|<bed_remote_wake>`).
//! Both the Linux server and Windows client import this module so column order, flags, and
//! chunk framing can never drift apart again.

pub const MAX_WIRE_LEN: usize = 840;
pub const WILD_TEAM_MAX: i32 = 50_000;

pub const FLAG_ALIVE: u8 = 1 << 0;
pub const FLAG_RIDING: u8 = 1 << 1;
pub const FLAG_SHOULDER_PET: u8 = 1 << 2;
pub const FLAG_CARRIED: u8 = 1 << 3;
pub const FLAG_ALLY: u8 = 1 << 4;

/// Authoritative server player visibility policy (`mapmeta` / `map_policy`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PlayersVisible {
    Off,
    Tribe,
    #[default]
    All,
}

impl PlayersVisible {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "false" | "0" => Some(Self::Off),
            "tribe" | "allies" | "team" | "1" => Some(Self::Tribe),
            "all" | "everyone" | "true" | "2" => Some(Self::All),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Tribe => "tribe",
            Self::All => "all",
        }
    }
}

/// Server-pushed session metadata (`mapmeta <policy>|<is_admin>|<bed_remote_wake>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapMeta {
    pub players_visible: PlayersVisible,
    pub is_admin: bool,
    pub bed_remote_wake: bool,
}

impl Default for MapMeta {
    fn default() -> Self {
        Self {
            players_visible: PlayersVisible::All,
            is_admin: false,
            bed_remote_wake: false,
        }
    }
}

/// Canonical player state record carried inside `mapplayers` chunks.
#[derive(Clone, Debug, PartialEq)]
pub struct WirePlayer {
    pub steam64: u64,
    pub player_id: i64,
    pub tribe_id: i32,
    pub pos: [f32; 3],
    pub yaw: f32,
    pub hp_pct: u8,
    pub flags: u8,
    pub name: String,
    pub tribe: String,
}

impl WirePlayer {
    #[inline]
    pub fn is_alive(&self) -> bool {
        (self.flags & FLAG_ALIVE) != 0
    }

    #[inline]
    pub fn is_riding(&self) -> bool {
        (self.flags & FLAG_RIDING) != 0
    }

    #[inline]
    pub fn has_shoulder_pet(&self) -> bool {
        (self.flags & FLAG_SHOULDER_PET) != 0
    }

    #[inline]
    pub fn is_ally(&self) -> bool {
        (self.flags & FLAG_ALLY) != 0
    }
}

/// Decoded single chunk of a `mapplayers <seq>/<total> <entries>` stream.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedPlayersChunk {
    pub seq: usize,
    pub total: usize,
    pub players: Vec<WirePlayer>,
}

/// Strips wire-breaking characters (`"`, `|`, `;`, `\`, control chars) and caps length.
pub fn clean_wire_name(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !matches!(c, '"' | '|' | ';' | '\\' | '\t' | '\n' | '\r') && !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(max_chars)
        .collect()
}

/// Encodes one player into canonical 10-column pipe format:
/// `steam64|player_id|tribe_id|x|y|z|yaw|hp_pct|flags|name`
pub fn encode_player_entry(p: &WirePlayer) -> String {
    format!(
        "{}|{}|{}|{:.0}|{:.0}|{:.0}|{:.0}|{}|{}|{}",
        p.steam64,
        p.player_id,
        p.tribe_id,
        p.pos[0].round(),
        p.pos[1].round(),
        p.pos[2].round(),
        p.yaw.rem_euclid(360.0).round(),
        p.hp_pct.min(100),
        p.flags,
        clean_wire_name(&p.name, 32),
    )
}

/// Encodes visible players into one or more `mapplayers <seq>/<total> <entries>` messages,
/// keeping each message safely under UE4's reliable console-command string limit.
pub fn encode_mapplayers_chunks(entries: &[WirePlayer], max_len: usize) -> Vec<String> {
    if entries.is_empty() {
        return vec!["mapplayers 1/1 ".to_string()];
    }
    let budget = max_len.saturating_sub(24).max(120);
    let mut groups: Vec<String> = Vec::new();
    let mut cur = String::new();
    for e in entries {
        let encoded = encode_player_entry(e);
        if !cur.is_empty() && cur.len() + 1 + encoded.len() > budget {
            groups.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(';');
        }
        cur.push_str(&encoded);
    }
    if !cur.is_empty() {
        groups.push(cur);
    }
    let total = groups.len();
    groups
        .into_iter()
        .enumerate()
        .map(|(i, body)| format!("mapplayers {}/{total} {body}", i + 1))
        .collect()
}

/// Encodes `mapmeta <policy>|<is_admin>|<bed_remote_wake>`.
pub fn encode_mapmeta(meta: MapMeta) -> String {
    format!(
        "mapmeta {}|{}|{}",
        meta.players_visible.as_str(),
        u8::from(meta.is_admin),
        u8::from(meta.bed_remote_wake),
    )
}

fn parse_bool_flag(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

/// Decodes `mapmeta <policy>|<is_admin>|<bed_remote_wake>` (with or without leading `"mapmeta "`),
/// as well as single-token legacy `map_policy <policy>` strings.
pub fn decode_mapmeta(raw: &str) -> Option<MapMeta> {
    let trimmed = raw.trim();
    let body = trimmed
        .strip_prefix("mapmeta ")
        .or_else(|| trimmed.strip_prefix("map_policy "))
        .unwrap_or(trimmed)
        .trim();
    if body.is_empty() {
        return None;
    }
    let mut parts = body.split('|');
    let players_visible = PlayersVisible::parse(parts.next()?)?;
    let is_admin = parts.next().is_some_and(parse_bool_flag);
    let bed_remote_wake = parts.next().is_some_and(parse_bool_flag);
    Some(MapMeta {
        players_visible,
        is_admin,
        bed_remote_wake,
    })
}

fn parse_chunk_header(tok: &str) -> Option<(usize, usize)> {
    let (seq_s, total_s) = tok.split_once('/')?;
    let seq = seq_s.parse::<usize>().ok()?;
    let total = total_s.parse::<usize>().ok()?;
    if seq >= 1 && total >= seq && total <= 64 {
        Some((seq, total))
    } else {
        None
    }
}

fn parse_canonical_entry(cols: &[&str]) -> Option<WirePlayer> {
    if cols.len() < 10 {
        return None;
    }
    let steam64 = cols[0].trim().parse::<u64>().ok()?;
    let player_id = cols[1].trim().parse::<i64>().ok()?;
    let tribe_id = cols[2].trim().parse::<i32>().ok()?;
    let x = cols[3].trim().parse::<f32>().ok()?;
    let y = cols[4].trim().parse::<f32>().ok()?;
    let z = cols[5].trim().parse::<f32>().ok()?;
    let yaw = cols[6].trim().parse::<f32>().ok()?;
    let hp_pct = cols[7].trim().parse::<u8>().ok()?.min(100);
    let flags = cols[8].trim().parse::<u8>().ok()?;
    if !x.is_finite() || !y.is_finite() || !z.is_finite() || !yaw.is_finite() {
        return None;
    }
    Some(WirePlayer {
        steam64,
        player_id,
        tribe_id,
        pos: [x, y, z],
        yaw,
        hp_pct,
        flags,
        name: cols[9].trim().to_string(),
        tribe: String::new(),
    })
}

fn parse_legacy_plist_entry(cols: &[&str]) -> Option<WirePlayer> {
    // Legacy `plist`: pid|team|x|y|z|yaw|hp_pct|flags|name[|tribe]
    if cols.len() < 9 {
        return None;
    }
    let pid = cols[0].trim().parse::<i64>().ok()?;
    let tribe_id = cols[1].trim().parse::<i32>().ok()?;
    let x = cols[2].trim().parse::<f32>().ok()?;
    let y = cols[3].trim().parse::<f32>().ok()?;
    let z = cols[4].trim().parse::<f32>().ok()?;
    let yaw = cols[5].trim().parse::<f32>().ok()?;
    let hp_pct = cols[6].trim().parse::<f32>().ok()?.round().clamp(0.0, 100.0) as u8;
    let flags = cols[7].trim().parse::<u8>().ok()?;
    if !x.is_finite() || !y.is_finite() || !z.is_finite() || !yaw.is_finite() {
        return None;
    }
    let steam64 = if pid > 76_561_190_000_000_000 { pid as u64 } else { 0 };
    let name = cols[8].trim().to_string();
    let tribe = cols.get(9).map(|s| s.trim().to_string()).unwrap_or_default();
    Some(WirePlayer {
        steam64,
        player_id: pid,
        tribe_id,
        pos: [x, y, z],
        yaw,
        hp_pct,
        flags,
        name,
        tribe,
    })
}

fn parse_legacy_named_entry(cols: &[&str]) -> Option<WirePlayer> {
    // Legacy pre-contract client test format: steam64|name|tribe|tribe_id|x|y|z|yaw|hp_pct|flags
    if cols.len() < 10 {
        return None;
    }
    let steam64 = cols[0].trim().parse::<u64>().ok()?;
    let name = cols[1].trim().to_string();
    let tribe = cols[2].trim().to_string();
    let tribe_id = cols[3].trim().parse::<i32>().ok()?;
    let x = cols[4].trim().parse::<f32>().ok()?;
    let y = cols[5].trim().parse::<f32>().ok()?;
    let z = cols[6].trim().parse::<f32>().ok()?;
    let yaw = cols[7].trim().parse::<f32>().ok()?;
    let hp_pct = cols[8].trim().parse::<f32>().ok()?.round().clamp(0.0, 100.0) as u8;
    let flags = cols[9].trim().parse::<u8>().ok()?;
    if !x.is_finite() || !y.is_finite() || !z.is_finite() || !yaw.is_finite() {
        return None;
    }
    Some(WirePlayer {
        steam64,
        player_id: steam64 as i64,
        tribe_id,
        pos: [x, y, z],
        yaw,
        hp_pct,
        flags,
        name,
        tribe,
    })
}

/// Decodes one `mapplayers` (with or without leading `"mapplayers "` and `<seq>/<total> `) or
/// legacy `plist` message into a `DecodedPlayersChunk`.
pub fn decode_mapplayers_chunk(raw: &str) -> DecodedPlayersChunk {
    let trimmed = raw.trim_start();
    let stripped = trimmed
        .strip_prefix("mapplayers ")
        .or_else(|| trimmed.strip_prefix("plist "))
        .unwrap_or(trimmed)
        .trim_start();

    let (seq, total, body) = match stripped.split_once(char::is_whitespace) {
        Some((head, rest)) => {
            if let Some((s, t)) = parse_chunk_header(head) {
                (s, t, rest.trim())
            } else {
                (1, 1, stripped.trim())
            }
        }
        None => {
            if let Some((s, t)) = parse_chunk_header(stripped) {
                (s, t, "")
            } else {
                (1, 1, stripped.trim())
            }
        }
    };

    let mut players = Vec::new();
    for entry in body.split(';') {
        let e = entry.trim();
        if e.is_empty() {
            continue;
        }
        let cols: Vec<&str> = e.split('|').collect();
        let parsed = parse_canonical_entry(&cols)
            .or_else(|| parse_legacy_plist_entry(&cols))
            .or_else(|| parse_legacy_named_entry(&cols));
        if let Some(p) = parsed {
            players.push(p);
        }
    }

    DecodedPlayersChunk { seq, total, players }
}

/// Stateful multi-chunk reassembler for `mapplayers <seq>/<total> ...` so multi-chunk updates
/// commit atomically without flickering or dropping players mid-frame.
#[derive(Clone, Debug, Default)]
pub struct MapPlayersAssembler {
    expected_total: usize,
    received: Vec<bool>,
    chunks: Vec<Vec<WirePlayer>>,
}

impl MapPlayersAssembler {
    pub fn reset(&mut self) {
        self.expected_total = 0;
        self.received.clear();
        self.chunks.clear();
    }

    /// Feeds one `mapplayers` (or legacy `plist`) payload; returns `Some(all_players)` only once
    /// all `total` chunks of the current snapshot have arrived.
    pub fn push(&mut self, raw: &str) -> Option<Vec<WirePlayer>> {
        let chunk = decode_mapplayers_chunk(raw);
        if chunk.total <= 1 {
            self.reset();
            return Some(chunk.players);
        }
        if chunk.seq == 0 || chunk.seq > chunk.total || chunk.total > 64 {
            return None;
        }
        if chunk.seq == 1 || chunk.total != self.expected_total {
            self.expected_total = chunk.total;
            self.received = vec![false; chunk.total];
            self.chunks = vec![Vec::new(); chunk.total];
        }
        let idx = chunk.seq - 1;
        self.chunks[idx] = chunk.players;
        self.received[idx] = true;

        if self.received.iter().all(|&ok| ok) {
            let total_players: usize = self.chunks.iter().map(Vec::len).sum();
            let mut merged = Vec::with_capacity(total_players);
            for mut part in self.chunks.drain(..) {
                merged.append(&mut part);
            }
            self.reset();
            Some(merged)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_player(i: u64, name: &str, flags: u8) -> WirePlayer {
        WirePlayer {
            steam64: 76561198000000000 + i,
            player_id: 100 + i as i64,
            tribe_id: 100_001,
            pos: [i as f32 * 1250.0 - 4000.0, i as f32 * -730.0, 240.0 + i as f32 * 10.0],
            yaw: (i as f32 * 37.0) % 360.0,
            hp_pct: (80 + (i % 21)) as u8,
            flags,
            name: name.to_string(),
            tribe: String::new(),
        }
    }

    #[test]
    fn mapplayers_multi_chunk_encode_reassemble_roundtrips_every_field() {
        let roster: Vec<WirePlayer> = (1..=18)
            .map(|i| {
                let flags = if i % 2 == 0 {
                    FLAG_ALIVE | FLAG_RIDING
                } else {
                    FLAG_ALIVE | FLAG_SHOULDER_PET
                };
                sample_player(i, &format!("Sismeel_{i}"), flags)
            })
            .collect();

        let chunks = encode_mapplayers_chunks(&roster, 280);
        assert!(chunks.len() >= 3, "expected multiple chunks, got {}", chunks.len());

        let mut asm = MapPlayersAssembler::default();
        let mut completed = None;
        for (idx, msg) in chunks.iter().enumerate() {
            let arg = msg.strip_prefix("mapplayers ").expect("mapplayers prefix");
            let res = asm.push(arg);
            if idx + 1 < chunks.len() {
                assert!(res.is_none(), "chunk {} must not commit prematurely", idx + 1);
            } else {
                completed = res;
            }
        }

        let got = completed.expect("final chunk commits full roster");
        assert_eq!(got.len(), roster.len());
        for (a, b) in roster.iter().zip(got.iter()) {
            assert_eq!(a.steam64, b.steam64);
            assert_eq!(a.player_id, b.player_id);
            assert_eq!(a.tribe_id, b.tribe_id);
            assert_eq!(a.pos[0].round(), b.pos[0]);
            assert_eq!(a.pos[1].round(), b.pos[1]);
            assert_eq!(a.pos[2].round(), b.pos[2]);
            assert_eq!(a.yaw.rem_euclid(360.0).round(), b.yaw);
            assert_eq!(a.hp_pct, b.hp_pct);
            assert_eq!(a.flags, b.flags);
            assert_eq!(a.name, b.name);
        }
    }

    #[test]
    fn empty_clearing_frame_and_mapmeta_roundtrip() {
        let empty = encode_mapplayers_chunks(&[], MAX_WIRE_LEN);
        assert_eq!(empty, vec!["mapplayers 1/1 "]);
        let mut asm = MapPlayersAssembler::default();
        assert_eq!(asm.push("1/1 "), Some(Vec::new()));
        assert_eq!(asm.push("1/1"), Some(Vec::new()));

        let meta = MapMeta {
            players_visible: PlayersVisible::All,
            is_admin: true,
            bed_remote_wake: false,
        };
        let wire = encode_mapmeta(meta);
        assert_eq!(wire, "mapmeta all|1|0");
        assert_eq!(decode_mapmeta(&wire), Some(meta));
        assert_eq!(decode_mapmeta("all|1|0"), Some(meta));
        assert_eq!(
            decode_mapmeta("tribe|0|1"),
            Some(MapMeta {
                players_visible: PlayersVisible::Tribe,
                is_admin: false,
                bed_remote_wake: true,
            })
        );
        // Legacy single-token map_policy fallback
        assert_eq!(
            decode_mapmeta("all"),
            Some(MapMeta {
                players_visible: PlayersVisible::All,
                is_admin: false,
                bed_remote_wake: false,
            })
        );
    }

    #[test]
    fn decodes_legacy_plist_and_named_formats_without_confusing_canonical() {
        // Canonical with chunk header (exact live server output)
        let canon = decode_mapplayers_chunk("1/1 76561198000000002|102|100001|1250|-3400|210|45|95|3|Sismeel");
        assert_eq!(canon.seq, 1);
        assert_eq!(canon.total, 1);
        assert_eq!(canon.players.len(), 1);
        let p = &canon.players[0];
        assert_eq!(p.steam64, 76561198000000002);
        assert_eq!(p.player_id, 102);
        assert_eq!(p.tribe_id, 100_001);
        assert_eq!(p.pos, [1250.0, -3400.0, 210.0]);
        assert_eq!(p.yaw, 45.0);
        assert_eq!(p.hp_pct, 95);
        assert_eq!(p.flags, 3);
        assert_eq!(p.name, "Sismeel");

        // Legacy `plist`: pid|team|x|y|z|yaw|hp_pct|flags|name|tribe
        let plist = decode_mapplayers_chunk("42|50001|500|600|120|-30|80|1|Kira|Apex");
        assert_eq!(plist.players.len(), 1);
        assert_eq!(plist.players[0].player_id, 42);
        assert_eq!(plist.players[0].tribe_id, 50_001);
        assert_eq!(plist.players[0].pos, [500.0, 600.0, 120.0]);
        assert_eq!(plist.players[0].name, "Kira");
        assert_eq!(plist.players[0].tribe, "Apex");

        // Legacy named client test format: steam64|name|tribe|tribe_id|x|y|z|yaw|hp_pct|flags
        let legacy = decode_mapplayers_chunk("76561198000000002|Sam|Apex|50001|1000|-2000|300|45|92|7");
        assert_eq!(legacy.players.len(), 1);
        assert_eq!(legacy.players[0].name, "Sam");
        assert_eq!(legacy.players[0].tribe, "Apex");
        assert_eq!(legacy.players[0].tribe_id, 50_001);
        assert_eq!(legacy.players[0].pos, [1000.0, -2000.0, 300.0]);
        assert_eq!(legacy.players[0].flags, 7);
    }
}

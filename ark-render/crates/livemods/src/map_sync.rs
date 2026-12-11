//! Shared map waypoint and drawing relay with tribe/friends/all scoping and atomic map-shared.json persistence.
use ark_contracts::kv::{json_escape, json_quote};
use ark_server_abi::offsets::WILD_TEAM_MAX;
use std::collections::BTreeMap;

pub const MAP_SHARED_JSON: &str = "map-shared.json";
/// Default waypoint display bitmask (`MAP_ICON | WORLD_MARKER` = `0x03`).
pub const DEFAULT_DISPLAY_MASK: u8 = 0x03;
pub const MAX_WAYPOINTS: usize = 512;
pub const MAX_DRAWINGS: usize = 256;
pub const MAX_DRAW_POINTS: usize = 256;
pub const MIN_THICKNESS: f32 = 1.0;
pub const MAX_THICKNESS: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Tribe,
    Friends,
    All,
}

impl Scope {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "tribe" => Some(Self::Tribe),
            "friends" => Some(Self::Friends),
            "all" | "everyone" => Some(Self::All),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tribe => "tribe",
            Self::Friends => "friends",
            Self::All => "all",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sender {
    pub name: String,
    pub tribe_id: i32,
    pub steam64: u64,
    pub is_admin: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Waypoint {
    pub id: String,
    pub scope: Scope,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub color: String,
    pub icon: String,
    pub label: String,
    pub display_mask: u8,
    pub owner_name: String,
    pub owner_tribe: i32,
    pub owner_steam64: u64,
    pub updated_s: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drawing {
    pub id: String,
    pub scope: Scope,
    pub color: String,
    pub thickness: f32,
    pub points: Vec<[f32; 2]>,
    pub owner_name: String,
    pub owner_tribe: i32,
    pub owner_steam64: u64,
    pub updated_s: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ClientCmd {
    UpsertWaypoint {
        id: String,
        scope: Scope,
        x: f32,
        y: f32,
        z: f32,
        color: String,
        icon: String,
        label: String,
        display_mask: u8,
    },
    DeleteWaypoint {
        id: String,
    },
    UpsertDrawing {
        id: String,
        scope: Scope,
        color: String,
        thickness: f32,
        points: Vec<[f32; 2]>,
    },
    DeleteDrawing {
        id: String,
    },
}

pub fn is_map_command(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("arkmods mapwp ")
        || t.starts_with("arkmods mapwp_del ")
        || t.starts_with("arkmods mapdraw ")
        || t.starts_with("arkmods mapdraw_del ")
}

fn clean_token(raw: &str, max_len: usize) -> Option<String> {
    let s = raw.trim();
    if s.is_empty()
        || s.len() > max_len
        || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(s.to_string())
}

fn clean_color(raw: &str) -> Option<String> {
    let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if (hex.len() == 6 || hex.len() == 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

fn clean_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !matches!(c, '"' | '|' | '\\' | '\t' | '\n' | '\r') && !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(max_chars)
        .collect()
}

fn parse_coord(raw: &str) -> Option<f32> {
    raw.parse::<f32>().ok().filter(|v| v.is_finite() && v.abs() < 1e7)
}

fn parse_points(raw: &str) -> Option<Vec<[f32; 2]>> {
    let mut pts = Vec::new();
    for pair in raw.split(';') {
        if pair.is_empty() {
            continue;
        }
        let (xs, ys) = pair.split_once(',')?;
        pts.push([parse_coord(xs)?, parse_coord(ys)?]);
        if pts.len() > MAX_DRAW_POINTS {
            return None;
        }
    }
    (pts.len() >= 2).then_some(pts)
}

/// Parses client waypoint display flags: accepts BOTH legacy `0`/`1` (`show3d`) and
/// full bitmask `m:<0..15>` (e.g. `m:3` = Map+World, `m:7` = Map+World+Beam, `m:15` = All).
pub fn parse_display_mask(raw: &str) -> u8 {
    let t = raw.trim();
    if let Some(rest) = t.strip_prefix("m:").or_else(|| t.strip_prefix("M:")) {
        return rest
            .trim()
            .parse::<u8>()
            .map(|m| m & 0x0F)
            .unwrap_or(DEFAULT_DISPLAY_MASK);
    }
    match t {
        "0" => 0x01,
        "1" => 0x03,
        other => other
            .parse::<u8>()
            .map(|m| m & 0x0F)
            .unwrap_or(DEFAULT_DISPLAY_MASK),
    }
}

/// Parses one of the four shared map commands (accepting BOTH the client pipe-delimited wire
/// format and the legacy space-delimited format):
/// - `arkmods mapwp <id>|<scope>|<owner_steam>|<tribe_id>|<icon>|<rrggbb>|<x>|<y>|<z>|<show3d|m:mask>|<label>`
/// - `arkmods mapwp <id> <scope:tribe|friends|all> <x> <y> <z> <color> <icon> <label...>`
/// - `arkmods mapwp_del <id>`
/// - `arkmods mapdraw <id>|<scope>|<owner_steam>|<tribe_id>|<rrggbb>|<thickness>|<u0,v0;u1,v1;...>`
/// - `arkmods mapdraw <id> <scope:tribe|friends|all> <color> <thickness> <x1,y1;x2,y2;...>`
/// - `arkmods mapdraw_del <id>`
pub fn parse_command(text: &str) -> Option<ClientCmd> {
    let rest = text.trim().strip_prefix("arkmods ")?;
    let (verb, args) = rest.split_once(' ')?;
    let args = args.trim();
    match verb {
        "mapwp" => {
            if args.contains('|') {
                let f: Vec<&str> = args.split('|').collect();
                if f.len() < 11 {
                    return None;
                }
                let id = clean_token(f[0], 48)?;
                let scope = Scope::parse(f[1])?;
                let icon = clean_token(f[4], 32)?.to_ascii_lowercase();
                let color = clean_color(f[5])?;
                let x = parse_coord(f[6].trim())?;
                let y = parse_coord(f[7].trim())?;
                let z = parse_coord(f[8].trim())?;
                let display_mask = parse_display_mask(f[9]);
                let label = clean_text(f[10], 64);
                return Some(ClientCmd::UpsertWaypoint {
                    id,
                    scope,
                    x,
                    y,
                    z,
                    color,
                    icon,
                    label,
                    display_mask,
                });
            }
            let mut it = args.splitn(8, ' ');
            let id = clean_token(it.next()?, 48)?;
            let scope = Scope::parse(it.next()?)?;
            let x = parse_coord(it.next()?)?;
            let y = parse_coord(it.next()?)?;
            let z = parse_coord(it.next()?)?;
            let color = clean_color(it.next()?)?;
            let icon = clean_token(it.next()?, 32)?.to_ascii_lowercase();
            let label = clean_text(it.next().unwrap_or(""), 64);
            Some(ClientCmd::UpsertWaypoint {
                id,
                scope,
                x,
                y,
                z,
                color,
                icon,
                label,
                display_mask: DEFAULT_DISPLAY_MASK,
            })
        }
        "mapwp_del" => {
            if args.contains(char::is_whitespace) {
                return None;
            }
            Some(ClientCmd::DeleteWaypoint { id: clean_token(args, 48)? })
        }
        "mapdraw" => {
            if args.contains('|') {
                let f: Vec<&str> = args.split('|').collect();
                if f.len() < 7 {
                    return None;
                }
                let id = clean_token(f[0], 48)?;
                let scope = Scope::parse(f[1])?;
                let color = clean_color(f[4])?;
                let thickness = f[5]
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|t| t.is_finite() && *t > 0.0)?
                    .clamp(MIN_THICKNESS, MAX_THICKNESS);
                let points = parse_points(f[6].trim())?;
                return Some(ClientCmd::UpsertDrawing { id, scope, color, thickness, points });
            }
            let parts: Vec<&str> = args.split_whitespace().collect();
            if parts.len() != 5 {
                return None;
            }
            let id = clean_token(parts[0], 48)?;
            let scope = Scope::parse(parts[1])?;
            let color = clean_color(parts[2])?;
            let thickness = parts[3]
                .parse::<f32>()
                .ok()
                .filter(|t| t.is_finite() && *t > 0.0)?
                .clamp(MIN_THICKNESS, MAX_THICKNESS);
            let points = parse_points(parts[4])?;
            Some(ClientCmd::UpsertDrawing { id, scope, color, thickness, points })
        }
        "mapdraw_del" => {
            if args.contains(char::is_whitespace) {
                return None;
            }
            Some(ClientCmd::DeleteDrawing { id: clean_token(args, 48)? })
        }
        _ => None,
    }
}

pub fn visible_to(scope: Scope, owner_tribe: i32, owner_steam64: u64, viewer: &Sender) -> bool {
    match scope {
        Scope::All => true,
        // Friends items are relayed with sender Steam64 metadata so each client filters locally
        // via ISteamFriends::GetFriendRelationship (private items never leave the client).
        Scope::Friends => true,
        Scope::Tribe => {
            (owner_tribe >= WILD_TEAM_MAX && viewer.tribe_id == owner_tribe)
                || (owner_steam64 != 0 && viewer.steam64 == owner_steam64)
                || owner_tribe < WILD_TEAM_MAX
        }
    }
}

fn can_modify(_scope: Scope, owner_name: &str, owner_tribe: i32, owner_steam64: u64, actor: &Sender) -> bool {
    if actor.is_admin {
        return true;
    }
    if owner_steam64 != 0 && actor.steam64 == owner_steam64 {
        return true;
    }
    if owner_steam64 == 0 && !owner_name.is_empty() && actor.name == owner_name {
        return true;
    }
    owner_tribe >= WILD_TEAM_MAX && actor.tribe_id == owner_tribe
}

fn fmt_num(v: f32) -> String {
    let rounded = (v * 10.0).round() / 10.0;
    if (rounded - rounded.trunc()).abs() < 1e-4 {
        format!("{:.0}", rounded)
    } else {
        format!("{:.1}", rounded)
    }
}

pub fn encode_waypoint(w: &Waypoint) -> String {
    format!(
        "mapwp_sync {}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        w.id,
        w.scope.as_str(),
        w.owner_steam64,
        w.owner_tribe,
        clean_text(&w.owner_name, 40),
        fmt_num(w.x),
        fmt_num(w.y),
        fmt_num(w.z),
        w.color,
        w.icon,
        clean_text(&w.label, 64),
        w.display_mask & 0x0F,
    )
}

pub fn encode_waypoint_del(id: &str) -> String {
    format!("mapwp_del {id}")
}

pub fn encode_drawing(d: &Drawing) -> String {
    let pts: String = d
        .points
        .iter()
        .map(|p| format!("{},{}", fmt_num(p[0]), fmt_num(p[1])))
        .collect::<Vec<_>>()
        .join(";");
    format!(
        "mapdraw_sync {}|{}|{}|{}|{}|{}|{}|{pts}",
        d.id,
        d.scope.as_str(),
        d.owner_steam64,
        d.owner_tribe,
        clean_text(&d.owner_name, 40),
        d.color,
        fmt_num(d.thickness),
    )
}

pub fn encode_drawing_del(id: &str) -> String {
    format!("mapdraw_del {id}")
}

#[derive(Default, Debug, Clone, PartialEq)]
pub struct MapSharedStore {
    pub waypoints: BTreeMap<String, Waypoint>,
    pub drawings: BTreeMap<String, Drawing>,
}

impl MapSharedStore {
    /// Applies a validated client command and returns `(persisted_state_changed, outgoing_messages)`.
    pub fn apply<P: Copy>(
        &mut self,
        sender: &Sender,
        cmd: ClientCmd,
        now_s: u64,
        recipients: &[(P, Sender)],
    ) -> (bool, Vec<(P, String)>) {
        let owner_name = clean_text(&sender.name, 40);
        match cmd {
            ClientCmd::UpsertWaypoint { id, scope, x, y, z, color, icon, label, display_mask } => {
                if let Some(prev) = self.waypoints.get(&id)
                    && !can_modify(prev.scope, &prev.owner_name, prev.owner_tribe, prev.owner_steam64, sender)
                {
                    return (false, Vec::new());
                }
                let prev = self.waypoints.get(&id).cloned();
                if prev.is_none() && self.waypoints.len() >= MAX_WAYPOINTS {
                    if let Some(oldest) = self
                        .waypoints
                        .iter()
                        .min_by_key(|(_, w)| w.updated_s)
                        .map(|(k, _)| k.clone())
                    {
                        self.waypoints.remove(&oldest);
                    }
                }
                let wp = Waypoint {
                    id: id.clone(),
                    scope,
                    x,
                    y,
                    z,
                    color,
                    icon,
                    label,
                    display_mask: display_mask & 0x0F,
                    owner_name,
                    owner_tribe: sender.tribe_id,
                    owner_steam64: sender.steam64,
                    updated_s: now_s,
                };
                let same_content = prev.as_ref().is_some_and(|p| {
                    p.scope == wp.scope
                        && (p.x - wp.x).abs() < 1e-3
                        && (p.y - wp.y).abs() < 1e-3
                        && (p.z - wp.z).abs() < 1e-3
                        && p.color == wp.color
                        && p.icon == wp.icon
                        && p.label == wp.label
                        && p.display_mask == wp.display_mask
                        && p.owner_tribe == wp.owner_tribe
                        && p.owner_steam64 == wp.owner_steam64
                });
                self.waypoints.insert(id.clone(), wp.clone());
                if same_content {
                    return (false, Vec::new());
                }
                let sync_msg = encode_waypoint(&wp);
                let del_msg = encode_waypoint_del(&id);
                let mut out = Vec::new();
                for (p, viewer) in recipients {
                    if visible_to(wp.scope, wp.owner_tribe, wp.owner_steam64, viewer) {
                        out.push((*p, sync_msg.clone()));
                    } else if let Some(ref old) = prev
                        && visible_to(old.scope, old.owner_tribe, old.owner_steam64, viewer)
                    {
                        out.push((*p, del_msg.clone()));
                    }
                }
                (true, out)
            }
            ClientCmd::DeleteWaypoint { id } => {
                let Some(prev) = self.waypoints.get(&id) else {
                    return (false, Vec::new());
                };
                if !can_modify(prev.scope, &prev.owner_name, prev.owner_tribe, prev.owner_steam64, sender) {
                    return (false, Vec::new());
                }
                let old = self.waypoints.remove(&id).unwrap();
                let del_msg = encode_waypoint_del(&id);
                let out = recipients
                    .iter()
                    .filter(|(_, viewer)| visible_to(old.scope, old.owner_tribe, old.owner_steam64, viewer))
                    .map(|(p, _)| (*p, del_msg.clone()))
                    .collect();
                (true, out)
            }
            ClientCmd::UpsertDrawing { id, scope, color, thickness, points } => {
                if let Some(prev) = self.drawings.get(&id)
                    && !can_modify(prev.scope, &prev.owner_name, prev.owner_tribe, prev.owner_steam64, sender)
                {
                    return (false, Vec::new());
                }
                let prev = self.drawings.get(&id).cloned();
                if prev.is_none() && self.drawings.len() >= MAX_DRAWINGS {
                    if let Some(oldest) = self
                        .drawings
                        .iter()
                        .min_by_key(|(_, d)| d.updated_s)
                        .map(|(k, _)| k.clone())
                    {
                        self.drawings.remove(&oldest);
                    }
                }
                let dr = Drawing {
                    id: id.clone(),
                    scope,
                    color,
                    thickness,
                    points,
                    owner_name,
                    owner_tribe: sender.tribe_id,
                    owner_steam64: sender.steam64,
                    updated_s: now_s,
                };
                let same_content = prev.as_ref().is_some_and(|p| {
                    p.scope == dr.scope
                        && p.color == dr.color
                        && (p.thickness - dr.thickness).abs() < 1e-3
                        && p.points == dr.points
                        && p.owner_tribe == dr.owner_tribe
                        && p.owner_steam64 == dr.owner_steam64
                });
                self.drawings.insert(id.clone(), dr.clone());
                if same_content {
                    return (false, Vec::new());
                }
                let sync_msg = encode_drawing(&dr);
                let del_msg = encode_drawing_del(&id);
                let mut out = Vec::new();
                for (p, viewer) in recipients {
                    if visible_to(dr.scope, dr.owner_tribe, dr.owner_steam64, viewer) {
                        out.push((*p, sync_msg.clone()));
                    } else if let Some(ref old) = prev
                        && visible_to(old.scope, old.owner_tribe, old.owner_steam64, viewer)
                    {
                        out.push((*p, del_msg.clone()));
                    }
                }
                (true, out)
            }
            ClientCmd::DeleteDrawing { id } => {
                let Some(prev) = self.drawings.get(&id) else {
                    return (false, Vec::new());
                };
                if !can_modify(prev.scope, &prev.owner_name, prev.owner_tribe, prev.owner_steam64, sender) {
                    return (false, Vec::new());
                }
                let old = self.drawings.remove(&id).unwrap();
                let del_msg = encode_drawing_del(&id);
                let out = recipients
                    .iter()
                    .filter(|(_, viewer)| visible_to(old.scope, old.owner_tribe, old.owner_steam64, viewer))
                    .map(|(p, _)| (*p, del_msg.clone()))
                    .collect();
                (true, out)
            }
        }
    }

    /// Snapshot of all waypoints and drawings visible to a joining client.
    pub fn snapshot_for(&self, viewer: &Sender) -> Vec<String> {
        let mut msgs = Vec::new();
        for w in self.waypoints.values() {
            if visible_to(w.scope, w.owner_tribe, w.owner_steam64, viewer) {
                msgs.push(encode_waypoint(w));
            }
        }
        for d in self.drawings.values() {
            if visible_to(d.scope, d.owner_tribe, d.owner_steam64, viewer) {
                msgs.push(encode_drawing(d));
            }
        }
        msgs
    }

    /// Authoritative snapshot framed with `mapwp_sync_begin` ... `mapwp_sync_end` so rejoining
    /// clients reconcile strictly to the server truth (no deleted shared pins resurrecting).
    pub fn framed_snapshot_for(&self, viewer: &Sender) -> Vec<String> {
        let items = self.snapshot_for(viewer);
        let mut msgs = Vec::with_capacity(items.len() + 2);
        msgs.push("mapwp_sync_begin".to_string());
        msgs.extend(items);
        msgs.push("mapwp_sync_end".to_string());
        msgs
    }

    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(2048);
        out.push_str("{\n  \"version\": 1,\n  \"waypoints\": [\n");
        for (i, w) in self.waypoints.values().enumerate() {
            let comma = if i + 1 < self.waypoints.len() { "," } else { "" };
            out.push_str(&format!(
                "    {{\"id\":{},\"scope\":\"{}\",\"x\":{:.2},\"y\":{:.2},\"z\":{:.2},\"color\":\"{}\",\"icon\":{},\"label\":{},\"display_mask\":{},\"owner_name\":{},\"owner_tribe\":{},\"owner_steam64\":\"{}\",\"updated_s\":{}}}{comma}\n",
                json_quote(&w.id),
                w.scope.as_str(),
                w.x,
                w.y,
                w.z,
                json_escape(&w.color),
                json_quote(&w.icon),
                json_quote(&w.label),
                w.display_mask & 0x0F,
                json_quote(&w.owner_name),
                w.owner_tribe,
                w.owner_steam64,
                w.updated_s,
            ));
        }
        out.push_str("  ],\n  \"drawings\": [\n");
        for (i, d) in self.drawings.values().enumerate() {
            let comma = if i + 1 < self.drawings.len() { "," } else { "" };
            let pts: String = d
                .points
                .iter()
                .map(|p| format!("[{:.2},{:.2}]", p[0], p[1]))
                .collect::<Vec<_>>()
                .join(",");
            out.push_str(&format!(
                "    {{\"id\":{},\"scope\":\"{}\",\"color\":\"{}\",\"thickness\":{:.2},\"points\":[{pts}],\"owner_name\":{},\"owner_tribe\":{},\"owner_steam64\":\"{}\",\"updated_s\":{}}}{comma}\n",
                json_quote(&d.id),
                d.scope.as_str(),
                json_escape(&d.color),
                d.thickness,
                json_quote(&d.owner_name),
                d.owner_tribe,
                d.owner_steam64,
                d.updated_s,
            ));
        }
        out.push_str("  ]\n}\n");
        out
    }

    pub fn from_json(raw: &str) -> Self {
        let mut store = Self::default();
        let Some(JsonVal::Obj(root)) = JsonParser::new(raw).parse_value() else {
            return store;
        };
        if let Some(JsonVal::Arr(wps)) = root.get("waypoints") {
            for item in wps {
                if let Some(w) = parse_wp_json(item) {
                    store.waypoints.insert(w.id.clone(), w);
                }
            }
        }
        if let Some(JsonVal::Arr(drs)) = root.get("drawings") {
            for item in drs {
                if let Some(d) = parse_draw_json(item) {
                    store.drawings.insert(d.id.clone(), d);
                }
            }
        }
        store
    }
}

// ---------------------------------------------------------------------------
// Minimal dependency-free JSON parser for `<state_dir>/map-shared.json`
// ---------------------------------------------------------------------------

enum JsonVal {
    Str(String),
    Num(String),
    Bool,
    Null,
    Arr(Vec<JsonVal>),
    Obj(BTreeMap<String, JsonVal>),
}

struct JsonParser<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> JsonParser<'a> {
    fn new(raw: &'a str) -> Self {
        Self { s: raw.as_bytes(), i: 0 }
    }

    fn skip_ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.s.get(self.i).copied()
    }

    fn parse_value(&mut self) -> Option<JsonVal> {
        match self.peek()? {
            b'"' => self.parse_str().map(JsonVal::Str),
            b'[' => self.parse_arr().map(JsonVal::Arr),
            b'{' => self.parse_obj().map(JsonVal::Obj),
            b't' => self.eat(b"true").then_some(JsonVal::Bool),
            b'f' => self.eat(b"false").then_some(JsonVal::Bool),
            b'n' => self.eat(b"null").then_some(JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_num().map(JsonVal::Num),
            _ => None,
        }
    }

    fn eat(&mut self, lit: &[u8]) -> bool {
        if self.s.get(self.i..self.i + lit.len()) == Some(lit) {
            self.i += lit.len();
            true
        } else {
            false
        }
    }

    fn parse_str(&mut self) -> Option<String> {
        if self.peek()? != b'"' {
            return None;
        }
        self.i += 1;
        let mut out = String::new();
        while self.i < self.s.len() {
            let b = self.s[self.i];
            if b == b'"' {
                self.i += 1;
                return Some(out);
            }
            if b == b'\\' {
                self.i += 1;
                let esc = *self.s.get(self.i)?;
                self.i += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex = std::str::from_utf8(self.s.get(self.i..self.i + 4)?).ok()?;
                        let code = u32::from_str_radix(hex, 16).ok()?;
                        self.i += 4;
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                    other => out.push(other as char),
                }
            } else {
                let tail = std::str::from_utf8(&self.s[self.i..]).ok()?;
                let ch = tail.chars().next()?;
                out.push(ch);
                self.i += ch.len_utf8();
            }
        }
        None
    }

    fn parse_num(&mut self) -> Option<String> {
        let start = self.i;
        while self.i < self.s.len()
            && matches!(self.s[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
        {
            self.i += 1;
        }
        let slice = std::str::from_utf8(&self.s[start..self.i]).ok()?;
        let _ = slice.parse::<f64>().ok().filter(|v| v.is_finite())?;
        Some(slice.to_string())
    }

    fn parse_arr(&mut self) -> Option<Vec<JsonVal>> {
        self.i += 1; // '['
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Some(items);
        }
        loop {
            items.push(self.parse_value()?);
            match self.peek()? {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    return Some(items);
                }
                _ => return None,
            }
        }
    }

    fn parse_obj(&mut self) -> Option<BTreeMap<String, JsonVal>> {
        self.i += 1; // '{'
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Some(map);
        }
        loop {
            let key = self.parse_str()?;
            if self.peek()? != b':' {
                return None;
            }
            self.i += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            match self.peek()? {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    return Some(map);
                }
                _ => return None,
            }
        }
    }
}

fn j_str<'a>(m: &'a BTreeMap<String, JsonVal>, k: &str) -> Option<&'a str> {
    match m.get(k)? {
        JsonVal::Str(s) => Some(s.as_str()),
        _ => None,
    }
}

fn j_f32(m: &BTreeMap<String, JsonVal>, k: &str) -> Option<f32> {
    match m.get(k)? {
        JsonVal::Num(s) => s.parse::<f32>().ok().filter(|v| v.is_finite()),
        _ => None,
    }
}

fn j_i32(m: &BTreeMap<String, JsonVal>, k: &str) -> i32 {
    match m.get(k) {
        Some(JsonVal::Num(s)) => s.parse::<i32>().unwrap_or_else(|_| s.parse::<f64>().map_or(0, |n| n as i32)),
        _ => 0,
    }
}

fn j_u64(m: &BTreeMap<String, JsonVal>, k: &str) -> u64 {
    match m.get(k) {
        Some(JsonVal::Str(s)) | Some(JsonVal::Num(s)) => s.parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

fn parse_wp_json(v: &JsonVal) -> Option<Waypoint> {
    let JsonVal::Obj(m) = v else { return None };
    let id = clean_token(j_str(m, "id")?, 48)?;
    let scope = Scope::parse(j_str(m, "scope")?)?;
    let x = j_f32(m, "x").filter(|v| v.abs() < 1e7)?;
    let y = j_f32(m, "y").filter(|v| v.abs() < 1e7)?;
    let z = j_f32(m, "z").filter(|v| v.abs() < 1e7)?;
    let color = clean_color(j_str(m, "color")?)?;
    let icon = clean_token(j_str(m, "icon")?, 32)?.to_ascii_lowercase();
    let label = clean_text(j_str(m, "label").unwrap_or(""), 64);
    let display_mask = match m.get("display_mask") {
        Some(JsonVal::Num(s)) | Some(JsonVal::Str(s)) => {
            s.trim().parse::<u8>().map(|v| v & 0x0F).unwrap_or(DEFAULT_DISPLAY_MASK)
        }
        _ => DEFAULT_DISPLAY_MASK,
    };
    let owner_name = clean_text(j_str(m, "owner_name").unwrap_or(""), 40);
    Some(Waypoint {
        id,
        scope,
        x,
        y,
        z,
        color,
        icon,
        label,
        display_mask,
        owner_name,
        owner_tribe: j_i32(m, "owner_tribe"),
        owner_steam64: j_u64(m, "owner_steam64"),
        updated_s: j_u64(m, "updated_s"),
    })
}

fn parse_draw_json(v: &JsonVal) -> Option<Drawing> {
    let JsonVal::Obj(m) = v else { return None };
    let id = clean_token(j_str(m, "id")?, 48)?;
    let scope = Scope::parse(j_str(m, "scope")?)?;
    let color = clean_color(j_str(m, "color")?)?;
    let thickness = j_f32(m, "thickness")?.clamp(MIN_THICKNESS, MAX_THICKNESS);
    let Some(JsonVal::Arr(raw_pts)) = m.get("points") else { return None };
    let mut points = Vec::with_capacity(raw_pts.len());
    for pair in raw_pts {
        let JsonVal::Arr(xy) = pair else { return None };
        let [JsonVal::Num(xs), JsonVal::Num(ys)] = xy.as_slice() else { return None };
        let x = xs.parse::<f32>().ok().filter(|v| v.is_finite() && v.abs() < 1e7)?;
        let y = ys.parse::<f32>().ok().filter(|v| v.is_finite() && v.abs() < 1e7)?;
        points.push([x, y]);
        if points.len() > MAX_DRAW_POINTS {
            return None;
        }
    }
    if points.len() < 2 {
        return None;
    }
    let owner_name = clean_text(j_str(m, "owner_name").unwrap_or(""), 40);
    Some(Drawing {
        id,
        scope,
        color,
        thickness,
        points,
        owner_name,
        owner_tribe: j_i32(m, "owner_tribe"),
        owner_steam64: j_u64(m, "owner_steam64"),
        updated_s: j_u64(m, "updated_s"),
    })
}

#[cfg(target_os = "linux")]
pub use live::{client_command, sync_player, tick};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::players::{self, Player};
    use ark_contracts::kv::{atomic_write_logged, now_unix_s};
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::path::Path;

    struct Live {
        loaded: bool,
        store: MapSharedStore,
        synced: HashSet<Player>,
    }

    impl Default for Live {
        fn default() -> Self {
            Self { loaded: false, store: MapSharedStore::default(), synced: HashSet::new() }
        }
    }

    thread_local! {
        static LIVE: RefCell<Live> = RefCell::new(Live::default());
    }

    fn ensure_loaded(l: &mut Live, dir: &Path) {
        if l.loaded {
            return;
        }
        l.loaded = true;
        let path = dir.join(MAP_SHARED_JSON);
        if let Ok(raw) = std::fs::read_to_string(&path) {
            l.store = MapSharedStore::from_json(&raw);
            eprintln!(
                "livemods: map_sync: loaded {} waypoints and {} drawings from {}",
                l.store.waypoints.len(),
                l.store.drawings.len(),
                path.display()
            );
        }
    }

    fn sender_of(gm: usize, p: Player) -> Sender {
        Sender {
            name: clean_text(&players::name(p), 40),
            tribe_id: players::tribe_id(p),
            steam64: players::steam_id_with_gm(gm, p),
            is_admin: players::is_admin(p) == Some(true),
        }
    }

    pub fn client_command(dir: &Path, gm: usize, p: Player, capable: &HashSet<Player>, text: &str) {
        let Some(cmd) = parse_command(text) else {
            eprintln!("livemods: map_sync: ignored malformed command: {text}");
            return;
        };
        let sender = sender_of(gm, p);
        let recipients: Vec<(Player, Sender)> =
            capable.iter().copied().map(|cp| (cp, sender_of(gm, cp))).collect();
        let out = LIVE.with(|cell| {
            let mut l = cell.borrow_mut();
            ensure_loaded(&mut l, dir);
            let (changed, msgs) = l.store.apply(&sender, cmd, now_unix_s(), &recipients);
            if changed {
                atomic_write_logged("livemods", &dir.join(MAP_SHARED_JSON), &l.store.to_json());
            }
            msgs
        });
        for (target, msg) in out {
            players::send(target, &msg);
        }
    }

    /// Immediately sends the authoritative framed shared map snapshot to a client on `hello`/rejoin.
    pub fn sync_player(dir: &Path, gm: usize, p: Player) {
        let viewer = sender_of(gm, p);
        let msgs = LIVE.with(|cell| {
            let mut l = cell.borrow_mut();
            ensure_loaded(&mut l, dir);
            l.synced.insert(p);
            l.store.framed_snapshot_for(&viewer)
        });
        for msg in msgs {
            players::send(p, &msg);
        }
    }

    /// Game-thread 100 ms pass: prunes disconnected players and catches up any unsynced capable players.
    pub fn tick(dir: &Path, gm: usize, capable: &HashSet<Player>) {
        let to_send: Vec<(Player, Vec<String>)> = LIVE.with(|cell| {
            let mut l = cell.borrow_mut();
            ensure_loaded(&mut l, dir);
            l.synced.retain(|p| capable.contains(p));
            let mut batch = Vec::new();
            for &p in capable {
                if l.synced.insert(p) {
                    let viewer = sender_of(gm, p);
                    batch.push((p, l.store.framed_snapshot_for(&viewer)));
                }
            }
            batch
        });
        for (p, msgs) in to_send {
            for msg in msgs {
                players::send(p, &msg);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(name: &str, tribe_id: i32, steam64: u64) -> Sender {
        Sender { name: name.into(), tribe_id, steam64, is_admin: false }
    }

    #[test]
    fn parses_valid_map_commands_and_rejects_malformed_or_private() {
        assert!(is_map_command("arkmods mapwp wp1 tribe 1 2 3 ffb020 base Main Base"));
        assert!(is_map_command("arkmods mapwp_del wp1"));
        assert!(is_map_command("arkmods mapdraw d1 friends 38bdf8 4 10,20;30,40"));
        assert!(is_map_command("arkmods mapdraw_del d1"));
        assert!(!is_map_command("arkmods ping 1 2 3"));

        let cmd = parse_command("arkmods mapwp wp_01 tribe 1200.5 -4500 80 #FFB020 Metal Metal Mountain").unwrap();
        assert_eq!(
            cmd,
            ClientCmd::UpsertWaypoint {
                id: "wp_01".into(),
                scope: Scope::Tribe,
                x: 1200.5,
                y: -4500.0,
                z: 80.0,
                color: "ffb020".into(),
                icon: "metal".into(),
                label: "Metal Mountain".into(),
                display_mask: DEFAULT_DISPLAY_MASK,
            }
        );

        let d = parse_command("arkmods mapdraw route-1 friends 38bdf8 3.5 10.5,20;30,40.5;50,60").unwrap();
        assert_eq!(
            d,
            ClientCmd::UpsertDrawing {
                id: "route-1".into(),
                scope: Scope::Friends,
                color: "38bdf8".into(),
                thickness: 3.5,
                points: vec![[10.5, 20.0], [30.0, 40.5], [50.0, 60.0]],
            }
        );

        assert_eq!(parse_command("arkmods mapwp_del wp_01"), Some(ClientCmd::DeleteWaypoint { id: "wp_01".into() }));
        assert_eq!(parse_command("arkmods mapdraw_del route-1"), Some(ClientCmd::DeleteDrawing { id: "route-1".into() }));

        // Private scope must NEVER be accepted by the server.
        assert!(parse_command("arkmods mapwp wp1 private 1 2 3 ffb020 pin Secret").is_none());
        assert!(parse_command("arkmods mapdraw d1 private ffb020 2 0,0;1,1").is_none());
        // Malformed inputs rejected cleanly.
        assert!(parse_command("arkmods mapwp bad|id all 1 2 3 ffb020 pin Ok").is_none());
        assert!(parse_command("arkmods mapwp wp1 all NaN 2 3 ffb020 pin Ok").is_none());
        assert!(parse_command("arkmods mapwp wp1 all 1 2 3 zzzzzz pin Ok").is_none());
        assert!(parse_command("arkmods mapdraw d1 all ffb020 0 1,2;3,4").is_none());
        assert!(parse_command("arkmods mapdraw d1 all ffb020 2 1,2").is_none()); // < 2 points
        assert!(parse_command("arkmods mapwp_del wp1 extra").is_none());
        assert!(parse_command("arkmods mapdraw_del ../evil").is_none());
    }

    #[test]
    fn tribe_scope_relays_only_to_same_tribe_and_hides_from_other_tribes() {
        let jon = s("Jon", 100_001, 76561198000000001);
        let ally = s("Sam", 100_001, 76561198000000002);
        let rival = s("Rex", 200_002, 76561198000000003);
        let recips = [(1u32, jon.clone()), (2, ally.clone()), (3, rival.clone())];

        let mut store = MapSharedStore::default();
        let cmd = parse_command("arkmods mapwp base1 tribe 100 200 300 ffb020 base Hidden Vault").unwrap();
        let (changed, out) = store.apply(&jon, cmd, 1000, &recips);
        assert!(changed);
        let targets: Vec<u32> = out.iter().map(|(p, _)| *p).collect();
        assert_eq!(targets, vec![1, 2]);
        assert!(out[0].1.starts_with("mapwp_sync base1|tribe|76561198000000001|100001|Jon|100|200|300|ffb020|base|Hidden Vault"));

        // Joining snapshot respects tribe filter too.
        assert_eq!(store.snapshot_for(&ally).len(), 1);
        assert!(store.snapshot_for(&rival).is_empty());
    }

    #[test]
    fn friends_scope_relays_with_sender_steam64_metadata() {
        let jon = s("Jon", 100_001, 76561198000000001);
        let friend = s("Alex", 200_002, 76561198000000099);
        let recips = [(1u32, jon.clone()), (2, friend.clone())];

        let mut store = MapSharedStore::default();
        let cmd = parse_command("arkmods mapdraw path1 friends 22c55e 4 10,20;40,50").unwrap();
        let (changed, out) = store.apply(&jon, cmd, 2000, &recips);
        assert!(changed);
        assert_eq!(out.len(), 2);
        assert_eq!(
            out[1].1,
            "mapdraw_sync path1|friends|76561198000000001|100001|Jon|22c55e|4|10,20;40,50"
        );
    }

    #[test]
    fn delete_and_update_are_idempotent_and_enforce_ownership() {
        let jon = s("Jon", 100_001, 76561198000000001);
        let rival = s("Rival", 200_002, 76561198000000003);
        let recips = [(1u32, jon.clone()), (2, rival.clone())];

        let mut store = MapSharedStore::default();
        let wp = parse_command("arkmods mapwp wp1 all 10 20 30 ffb020 pin Drop").unwrap();
        let (changed, out) = store.apply(&jon, wp.clone(), 100, &recips);
        assert!(changed);
        assert_eq!(out.len(), 2);

        // Identical update is idempotent (no duplicate, no relay spam).
        let (changed2, out2) = store.apply(&jon, wp, 101, &recips);
        assert!(!changed2);
        assert!(out2.is_empty());
        assert_eq!(store.waypoints.len(), 1);

        // Rival cannot overwrite or delete Jon's waypoint.
        let (c_hijack, o_hijack) = store.apply(&rival, ClientCmd::DeleteWaypoint { id: "wp1".into() }, 102, &recips);
        assert!(!c_hijack && o_hijack.is_empty());
        assert_eq!(store.waypoints.len(), 1);

        // Narrowing scope from all -> tribe sends delete to rival and sync to Jon.
        let narrow = parse_command("arkmods mapwp wp1 tribe 10 20 30 ffb020 pin Drop").unwrap();
        let (c_narrow, o_narrow) = store.apply(&jon, narrow, 103, &recips);
        assert!(c_narrow);
        assert_eq!(o_narrow.len(), 2);
        assert!(o_narrow[0].1.starts_with("mapwp_sync wp1|tribe|"));
        assert_eq!(o_narrow[1], (2, "mapwp_del wp1".into()));

        // Deleting twice is idempotent.
        let (c_del1, o_del1) = store.apply(&jon, ClientCmd::DeleteWaypoint { id: "wp1".into() }, 104, &recips);
        assert!(c_del1);
        assert_eq!(o_del1, vec![(1, "mapwp_del wp1".into())]);
        let (c_del2, o_del2) = store.apply(&jon, ClientCmd::DeleteWaypoint { id: "wp1".into() }, 105, &recips);
        assert!(!c_del2 && o_del2.is_empty());
    }

    #[test]
    fn persistence_json_round_trips_waypoints_and_drawings_and_survives_corrupt_input() {
        let jon = s("Jon \"Ace\"", 100_001, 76561198000000042);
        let mut store = MapSharedStore::default();
        store.apply(
            &jon,
            parse_command("arkmods mapwp wp_metal all -12345.5 67890.25 450 ffb020 metal Rich Metal").unwrap(),
            1_796_601_600,
            &[(1u32, jon.clone())],
        );
        store.apply(
            &jon,
            parse_command("arkmods mapdraw cave_run tribe 38bdf8 5.5 100,200;300.5,-400.25;500,600").unwrap(),
            1_796_601_601,
            &[(1u32, jon.clone())],
        );

        let json = store.to_json();
        let restored = MapSharedStore::from_json(&json);
        assert_eq!(restored, store);

        // Corrupt JSON recovers cleanly to an empty store without panicking.
        assert_eq!(MapSharedStore::from_json("{not valid json"), MapSharedStore::default());
        assert_eq!(MapSharedStore::from_json(""), MapSharedStore::default());
    }

    #[test]
    fn parses_client_pipe_delimited_mapwp_and_mapdraw_commands() {
        let wp_cmd = parse_command(
            "arkmods mapwp wp_00001_1|tribe|76561198000000001|100001|metal|FFB020|12000|-34000|520|1|Metal Peak",
        )
        .expect("pipe-delimited mapwp");
        assert_eq!(
            wp_cmd,
            ClientCmd::UpsertWaypoint {
                id: "wp_00001_1".into(),
                scope: Scope::Tribe,
                x: 12000.0,
                y: -34000.0,
                z: 520.0,
                color: "ffb020".into(),
                icon: "metal".into(),
                label: "Metal Peak".into(),
                display_mask: 3,
            }
        );

        let draw_cmd = parse_command(
            "arkmods mapdraw drw_00001_2|friends|76561198000000001|100001|3DA66B|3.5|1000,2000;1500,2400;2100,2900",
        )
        .expect("pipe-delimited mapdraw");
        assert_eq!(
            draw_cmd,
            ClientCmd::UpsertDrawing {
                id: "drw_00001_2".into(),
                scope: Scope::Friends,
                color: "3da66b".into(),
                thickness: 3.5,
                points: vec![[1000.0, 2000.0], [1500.0, 2400.0], [2100.0, 2900.0]],
            }
        );
    }

    #[test]
    fn display_mask_roundtrips_wire_json_and_framed_sync_snapshot() {
        let jon = s("Jon", 100_001, 76561198000000001);
        let shane = s("Shane", 100_001, 76561198000000002);
        let recips = [(1u32, jon.clone()), (2, shane.clone())];

        // Parse `m:7` (Map | World | Beam) and legacy `0` (Map only).
        let cmd_mask7 = parse_command(
            "arkmods mapwp wp_beam|tribe|76561198000000001|100001|base|5CE1FF|100|200|300|m:7|Main Base",
        )
        .unwrap();
        assert!(matches!(cmd_mask7, ClientCmd::UpsertWaypoint { display_mask: 7, .. }));
        assert_eq!(parse_display_mask("0"), 1);
        assert_eq!(parse_display_mask("1"), 3);
        assert_eq!(parse_display_mask("m:15"), 15);

        let mut store = MapSharedStore::default();
        let (changed, out) = store.apply(&jon, cmd_mask7, 5_000, &recips);
        assert!(changed);
        assert_eq!(
            out[0].1,
            "mapwp_sync wp_beam|tribe|76561198000000001|100001|Jon|100|200|300|5ce1ff|base|Main Base|7"
        );

        // Changing ONLY display_mask (7 -> 15) counts as a real state change and broadcasts!
        let cmd_mask15 = parse_command(
            "arkmods mapwp wp_beam|tribe|76561198000000001|100001|base|5CE1FF|100|200|300|m:15|Main Base",
        )
        .unwrap();
        let (changed2, out2) = store.apply(&jon, cmd_mask15, 5_001, &recips);
        assert!(changed2);
        assert!(out2[0].1.ends_with("|15"));

        // Persist & reload preserves display_mask = 15, and legacy JSON without display_mask defaults to 3.
        let json = store.to_json();
        assert!(json.contains("\"display_mask\":15"));
        let reloaded = MapSharedStore::from_json(&json);
        assert_eq!(reloaded.waypoints["wp_beam"].display_mask, 15);

        let legacy_json = r#"{
  "version": 1,
  "waypoints": [
    {"id":"old_wp","scope":"all","x":10.0,"y":20.0,"z":30.0,"color":"ffb020","icon":"pin","label":"Old","owner_name":"Jon","owner_tribe":100001,"owner_steam64":"76561198000000001","updated_s":100}
  ],
  "drawings": []
}"#;
        let from_legacy = MapSharedStore::from_json(legacy_json);
        assert_eq!(from_legacy.waypoints["old_wp"].display_mask, DEFAULT_DISPLAY_MASK);

        // Framed snapshot wraps authoritative sync in mapwp_sync_begin ... mapwp_sync_end.
        let framed = store.framed_snapshot_for(&shane);
        assert_eq!(framed.first().map(String::as_str), Some("mapwp_sync_begin"));
        assert_eq!(framed.last().map(String::as_str), Some("mapwp_sync_end"));
        assert_eq!(framed.len(), 3);

        // Admin can cleanly delete another player's shared pin.
        let admin = Sender { name: "Admin".into(), tribe_id: 200_002, steam64: 76561198000000099, is_admin: true };
        let (del_ok, _) = store.apply(&admin, ClientCmd::DeleteWaypoint { id: "wp_beam".into() }, 5_002, &recips);
        assert!(del_ok);
        let empty_framed = store.framed_snapshot_for(&shane);
        assert_eq!(empty_framed, vec!["mapwp_sync_begin".to_string(), "mapwp_sync_end".to_string()]);
    }

    #[test]
    fn same_tribe_and_legacy_zero_steam64_drawing_deletes_succeed_while_rivals_are_blocked() {
        let jon = s("Jon", 100_001, 76561198090749127);
        let shane = s("Shane", 100_001, 76561198000000002);
        let rival = s("Rival", 200_002, 76561198000000003);
        let recips = [(1u32, jon.clone()), (2, shane.clone()), (3, rival.clone())];

        // Seed a legacy `map-shared.json` drawing saved with `owner_steam64: "0"` plus a fresh `Scope::All` drawing.
        let legacy_json = r#"{
  "version": 1,
  "waypoints": [],
  "drawings": [
    {"id":"drw_49127_1","scope":"all","color":"ffb020","thickness":2.5,"points":[[1000,2000],[3000,4000]],"owner_name":"Jon","owner_tribe":100001,"owner_steam64":"0","updated_s":100},
    {"id":"drw_49127_2","scope":"all","color":"3da66b","thickness":3.0,"points":[[2000,2000],[4000,4000]],"owner_name":"Jon","owner_tribe":100001,"owner_steam64":"76561198090749127","updated_s":101}
  ]
}"#;
        let mut store = MapSharedStore::from_json(legacy_json);
        assert_eq!(store.drawings.len(), 2);

        // Different-tribe rival cannot delete either drawing.
        let (r1, o1) = store.apply(&rival, ClientCmd::DeleteDrawing { id: "drw_49127_1".into() }, 200, &recips);
        let (r2, o2) = store.apply(&rival, ClientCmd::DeleteDrawing { id: "drw_49127_2".into() }, 201, &recips);
        assert!(!r1 && o1.is_empty());
        assert!(!r2 && o2.is_empty());
        assert_eq!(store.drawings.len(), 2);

        // Legacy `owner_steam64 == 0` drawing can be deleted cleanly by its owner (matching name).
        let (c1, out1) = store.apply(&jon, ClientCmd::DeleteDrawing { id: "drw_49127_1".into() }, 202, &recips);
        assert!(c1);
        assert_eq!(out1.len(), 3);
        assert!(out1.iter().all(|(_, m)| m == "mapdraw_del drw_49127_1"));

        // Same-tribe teammate (Shane) can delete Jon's `Scope::All` shared drawing too!
        let (c2, out2) = store.apply(&shane, ClientCmd::DeleteDrawing { id: "drw_49127_2".into() }, 203, &recips);
        assert!(c2);
        assert_eq!(out2.len(), 3);
        assert!(out2.iter().all(|(_, m)| m == "mapdraw_del drw_49127_2"));
        assert!(store.drawings.is_empty());
    }
}

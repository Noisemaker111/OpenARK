//! Waypoints, RDP-compressed freehand map drawings, 4-tier sharing (`Private` / `Tribe` /
//! `Friends` / `Everyone`), `livemods` wire serialization, local JSON storage, and
//! `ISteamFriends::GetFriendRelationship` verification.

use crate::hud::beacons::WaypointDisplay;
use crate::hud::canvas::MarkerShape;
use core::ffi::c_void;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareScope {
    Private,
    Tribe,
    Friends,
    Everyone,
}

impl ShareScope {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Tribe => "tribe",
            Self::Friends => "friends",
            Self::Everyone => "all",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Private => "Private",
            Self::Tribe => "Tribe",
            Self::Friends => "Friends",
            Self::Everyone => "Everyone",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Private => Self::Tribe,
            Self::Tribe => Self::Friends,
            Self::Friends => Self::Everyone,
            Self::Everyone => Self::Private,
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "tribe" => Self::Tribe,
            "friends" | "friend" => Self::Friends,
            "all" | "everyone" | "public" => Self::Everyone,
            _ => Self::Private,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaypointIcon {
    Pin,
    Base,
    Metal,
    Crystal,
    Cave,
    Boss,
    Tame,
    Danger,
    Skull,
}

impl WaypointIcon {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Pin => "pin",
            Self::Base => "base",
            Self::Metal => "metal",
            Self::Crystal => "crystal",
            Self::Cave => "cave",
            Self::Boss => "boss",
            Self::Tame => "tame",
            Self::Danger => "danger",
            Self::Skull => "skull",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "base" => Self::Base,
            "metal" => Self::Metal,
            "crystal" => Self::Crystal,
            "cave" => Self::Cave,
            "boss" => Self::Boss,
            "tame" => Self::Tame,
            "danger" => Self::Danger,
            "skull" | "death" => Self::Skull,
            _ => Self::Pin,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Pin => Self::Base,
            Self::Base => Self::Metal,
            Self::Metal => Self::Crystal,
            Self::Crystal => Self::Cave,
            Self::Cave => Self::Boss,
            Self::Boss => Self::Tame,
            Self::Tame => Self::Danger,
            Self::Danger => Self::Skull,
            Self::Skull => Self::Pin,
        }
    }

    pub fn shape(self) -> MarkerShape {
        match self {
            Self::Pin => MarkerShape::Pin,
            Self::Base => MarkerShape::Base,
            Self::Metal => MarkerShape::Metal,
            Self::Crystal => MarkerShape::Crystal,
            Self::Cave => MarkerShape::Cave,
            Self::Boss => MarkerShape::Boss,
            Self::Tame => MarkerShape::Tame,
            Self::Danger => MarkerShape::Danger,
            Self::Skull => MarkerShape::Skull,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Waypoint {
    pub id: String,
    pub owner_steam_id: u64,
    pub owner_name: String,
    pub tribe_id: i32,
    pub scope: ShareScope,
    pub name: String,
    pub icon: WaypointIcon,
    pub color_hex: String,
    pub world: [f32; 3],
    pub show_3d: bool,
    pub show_minimap: bool,
    pub display: WaypointDisplay,
    pub is_death: bool,
}

/// Freehand drawing stroke stored in fixed-point map UV space `[0..10000]`.
#[derive(Clone, Debug, PartialEq)]
pub struct DrawStroke {
    pub id: String,
    pub owner_steam_id: u64,
    pub owner_name: String,
    pub tribe_id: i32,
    pub scope: ShareScope,
    pub color_hex: String,
    pub width_px: f32,
    /// Map UV coordinates scaled by `10_000` (`0..=10000`).
    pub points: Vec<[u16; 2]>,
}

/// Live teammate / ally / tame / bed map pin synced from the server.
#[derive(Clone, Debug, PartialEq)]
pub struct MapEntityPin {
    pub kind: EntityPinKind,
    pub name: String,
    pub world: [f32; 3],
    pub yaw_deg: f32,
    pub is_tribe: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntityPinKind {
    Player,
    TribeMember,
    Tame,
    Bed,
}

/// Pure share-scope visibility rule verified offline and enforced locally in addition to server filtering.
pub fn should_display_shared(
    scope: ShareScope,
    owner_steam_id: u64,
    owner_tribe_id: i32,
    local_steam_id: u64,
    local_tribe_id: i32,
    is_steam_friend: impl Fn(u64) -> bool,
) -> bool {
    if owner_steam_id != 0 && local_steam_id != 0 && owner_steam_id == local_steam_id {
        return true;
    }
    match scope {
        ShareScope::Private => owner_steam_id == 0 || owner_steam_id == local_steam_id,
        ShareScope::Everyone => true,
        ShareScope::Tribe => {
            owner_tribe_id >= 50_000 && local_tribe_id >= 50_000 && owner_tribe_id == local_tribe_id
        }
        ShareScope::Friends => owner_steam_id != 0 && is_steam_friend(owner_steam_id),
    }
}

/// Ramer–Douglas–Peucker simplification in `[0..10000]` UV space so freehand routes fit cleanly in one RPC.
pub fn simplify_stroke(pts: &[[u16; 2]], epsilon: f32) -> Vec<[u16; 2]> {
    if pts.len() <= 2 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;
    let mut stack = vec![(0usize, pts.len() - 1)];
    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        let a = [pts[start][0] as f32, pts[start][1] as f32];
        let b = [pts[end][0] as f32, pts[end][1] as f32];
        let mut best_i = start;
        let mut best_d = -1.0f32;
        for i in (start + 1)..end {
            let d = point_segment_dist([pts[i][0] as f32, pts[i][1] as f32], a, b);
            if d > best_d {
                best_d = d;
                best_i = i;
            }
        }
        if best_d > epsilon {
            keep[best_i] = true;
            stack.push((start, best_i));
            stack.push((best_i, end));
        }
    }
    pts.iter()
        .enumerate()
        .filter_map(|(i, &p)| keep[i].then_some(p))
        .collect()
}

fn point_segment_dist(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let l2 = dx * dx + dy * dy;
    if l2 < 1e-4 {
        return ((p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2)).sqrt();
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0);
    let px = a[0] + t * dx;
    let py = a[1] + t * dy;
    ((p[0] - px).powi(2) + (p[1] - py).powi(2)).sqrt()
}

fn sanitize_field(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '|' | '\n' | '\r' | ';'))
        .take(48)
        .collect()
}

/// Encodes a waypoint for `ServerGlobalCommand("arkmods mapwp ...")`.
/// Wire format: `mapwp <id>|<scope>|<owner_steam>|<tribe_id>|<icon>|<rrggbb>|<x>|<y>|<z>|<show3d>|<name>`
pub fn encode_waypoint_cmd(wp: &Waypoint) -> String {
    format!(
        "mapwp {}|{}|{}|{}|{}|{}|{:.0}|{:.0}|{:.0}|{}|{}",
        sanitize_field(&wp.id),
        wp.scope.wire(),
        wp.owner_steam_id,
        wp.tribe_id,
        wp.icon.wire(),
        wp.color_hex.trim_start_matches('#').to_ascii_uppercase(),
        wp.world[0],
        wp.world[1],
        wp.world[2],
        if wp.show_3d { 1 } else { 0 },
        sanitize_field(&wp.name),
    )
}

pub fn encode_waypoint_del_cmd(id: &str) -> String {
    format!("mapwp_del {}", sanitize_field(id))
}

/// Decodes a shared waypoint received from the server (`mapwp` or `wp_set`).
/// Accepts both:
/// - `id|scope|owner_steam|tribe_id|icon|rrggbb|x|y|z|show3d|name|owner_name` (11-12 fields)
/// - `id|owner_steam|owner_name|scope|icon|rrggbb|x|y|z|show3d|name` (blueprint `wp_set`, 11 fields)
pub fn decode_waypoint_msg(arg: &str) -> Option<Waypoint> {
    let f: Vec<&str> = arg.split('|').collect();
    if f.len() < 10 {
        return None;
    }
    // Distinguish by checking whether f[1] is a scope keyword ("tribe"/"friends"/"all"/"private")
    // or a numeric Steam64 ID.
    let f1_is_scope = matches!(
        f[1].trim().to_ascii_lowercase().as_str(),
        "private" | "tribe" | "friends" | "friend" | "all" | "everyone" | "public"
    );
    if f1_is_scope && f.len() >= 11 {
        let id = f[0].trim().to_string();
        let scope = ShareScope::parse(f[1]);
        let owner_steam_id = f[2].trim().parse::<u64>().unwrap_or(0);
        let tribe_id = f[3].trim().parse::<i32>().unwrap_or(0);
        let icon = WaypointIcon::parse(f[4]);
        let color_hex = normalize_hex(f[5]);
        let world = [f[6].trim().parse().ok()?, f[7].trim().parse().ok()?, f[8].trim().parse().ok()?];
        let show_3d = f[9].trim() != "0";
        let name = f[10].trim().to_string();
        let owner_name = f.get(11).map(|s| s.trim().to_string()).unwrap_or_default();
        let mut display = WaypointDisplay::CUSTOM_DEFAULT;
        if show_3d {
            display.set(WaypointDisplay::WORLD_MARKER, true);
        }
        return Some(Waypoint {
            id,
            owner_steam_id,
            owner_name,
            tribe_id,
            scope,
            name,
            icon,
            color_hex,
            world,
            show_3d,
            show_minimap: true,
            display,
            is_death: icon == WaypointIcon::Skull,
        });
    }
    // Blueprint `wp_set` layout: id|owner_steam|owner_name|scope|icon|rrggbb|x|y|z|show3d|name[|tribe_id]
    if f.len() >= 11 {
        let id = f[0].trim().to_string();
        let owner_steam_id = f[1].trim().parse::<u64>().unwrap_or(0);
        let owner_name = f[2].trim().to_string();
        let scope = ShareScope::parse(f[3]);
        let icon = WaypointIcon::parse(f[4]);
        let color_hex = normalize_hex(f[5]);
        let world = [f[6].trim().parse().ok()?, f[7].trim().parse().ok()?, f[8].trim().parse().ok()?];
        let show_3d = f[9].trim() != "0";
        let name = f[10].trim().to_string();
        let tribe_id = f.get(11).and_then(|s| s.trim().parse().ok()).unwrap_or(0);
        let mut display = WaypointDisplay::CUSTOM_DEFAULT;
        if show_3d {
            display.set(WaypointDisplay::WORLD_MARKER, true);
        }
        return Some(Waypoint {
            id,
            owner_steam_id,
            owner_name,
            tribe_id,
            scope,
            name,
            icon,
            color_hex,
            world,
            show_3d,
            show_minimap: true,
            display,
            is_death: icon == WaypointIcon::Skull,
        });
    }
    None
}

/// Encodes a freehand stroke into `arkmods mapdraw ...`.
/// Format: `mapdraw <id>|<scope>|<owner_steam>|<tribe_id>|<rrggbb>|<width>|<u0,v0;u1,v1;...>`
pub fn encode_draw_cmd(stroke: &DrawStroke) -> String {
    let pts = stroke
        .points
        .iter()
        .take(64)
        .map(|[u, v]| format!("{u},{v}"))
        .collect::<Vec<_>>()
        .join(";");
    format!(
        "mapdraw {}|{}|{}|{}|{}|{:.1}|{pts}",
        sanitize_field(&stroke.id),
        stroke.scope.wire(),
        stroke.owner_steam_id,
        stroke.tribe_id,
        stroke.color_hex.trim_start_matches('#').to_ascii_uppercase(),
        stroke.width_px.clamp(1.0, 12.0),
    )
}

pub fn encode_draw_del_cmd(id: &str) -> String {
    format!("mapdraw_del {}", sanitize_field(id))
}

/// Decodes a shared drawing stroke from `mapdraw` or `draw_add`.
pub fn decode_draw_msg(arg: &str) -> Option<DrawStroke> {
    let f: Vec<&str> = arg.split('|').collect();
    if f.len() < 7 {
        return None;
    }
    let f1_is_scope = matches!(
        f[1].trim().to_ascii_lowercase().as_str(),
        "private" | "tribe" | "friends" | "friend" | "all" | "everyone" | "public"
    );
    let (id, scope, owner_steam_id, tribe_id, owner_name, color_hex, width_px, pts_raw) = if f1_is_scope {
        (
            f[0].trim().to_string(),
            ShareScope::parse(f[1]),
            f[2].trim().parse::<u64>().unwrap_or(0),
            f[3].trim().parse::<i32>().unwrap_or(0),
            f.get(7).map(|s| s.trim().to_string()).unwrap_or_default(),
            normalize_hex(f[4]),
            f[5].trim().parse::<f32>().ok()?.clamp(1.0, 12.0),
            f[6],
        )
    } else {
        // Blueprint `draw_add`: id|owner_steam|owner_name|scope|rrggbb|width|pts[|tribe_id]
        (
            f[0].trim().to_string(),
            ShareScope::parse(f[3]),
            f[1].trim().parse::<u64>().unwrap_or(0),
            f.get(7).and_then(|s| s.trim().parse().ok()).unwrap_or(0),
            f[2].trim().to_string(),
            normalize_hex(f[4]),
            f[5].trim().parse::<f32>().ok()?.clamp(1.0, 12.0),
            f[6],
        )
    };
    let mut points = Vec::new();
    for pair in pts_raw.split(';') {
        let Some((us, vs)) = pair.split_once(',') else {
            continue;
        };
        if let (Ok(u), Ok(v)) = (us.trim().parse::<u16>(), vs.trim().parse::<u16>()) {
            points.push([u.min(10_000), v.min(10_000)]);
        }
    }
    if points.len() < 2 {
        return None;
    }
    Some(DrawStroke {
        id,
        owner_steam_id,
        owner_name,
        tribe_id,
        scope,
        color_hex,
        width_px,
        points,
    })
}

/// Decodes server ally/tribe/tame/bed position update:
/// `kind:name:x:y:z:yaw:tribe;...` (or legacy `name|x|y|yaw|riding;...`).
pub fn decode_entities_msg(arg: &str) -> Vec<MapEntityPin> {
    let mut out = Vec::new();
    for entry in arg.split(';') {
        let e = entry.trim();
        if e.is_empty() {
            continue;
        }
        let cols: Vec<&str> = e.split('|').collect();
        if cols.len() >= 5 {
            if let (Ok(x), Ok(y), Ok(yaw)) = (
                cols[1].parse::<f32>(),
                cols[2].parse::<f32>(),
                cols[3].parse::<f32>(),
            ) {
                let kind = match cols.get(5).copied().unwrap_or("tribe") {
                    "tame" => EntityPinKind::Tame,
                    "bed" => EntityPinKind::Bed,
                    "player" => EntityPinKind::Player,
                    _ => EntityPinKind::TribeMember,
                };
                out.push(MapEntityPin {
                    kind,
                    name: cols[0].to_string(),
                    world: [x, y, 0.0],
                    yaw_deg: yaw,
                    is_tribe: kind != EntityPinKind::Player,
                });
            }
        }
    }
    out
}

fn normalize_hex(s: &str) -> String {
    let clean = s.trim().trim_start_matches('#');
    if clean.len() == 6 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        clean.to_ascii_uppercase()
    } else {
        "FFB020".into()
    }
}

/// Local per-map JSON persistence for private & own waypoints/drawings (zero external serde deps).
pub fn save_local_map_data(path: &Path, waypoints: &[Waypoint], strokes: &[DrawStroke]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut out = String::from("{\n  \"waypoints\": [\n");
    for (i, w) in waypoints.iter().enumerate() {
        let comma = if i + 1 < waypoints.len() { "," } else { "" };
        out.push_str(&format!(
            "    \"{}\"{comma}\n",
            ark_loader_abi::shared::json_escape(&encode_waypoint_cmd(w))
        ));
    }
    out.push_str("  ],\n  \"strokes\": [\n");
    for (i, s) in strokes.iter().enumerate() {
        let comma = if i + 1 < strokes.len() { "," } else { "" };
        out.push_str(&format!(
            "    \"{}\"{comma}\n",
            ark_loader_abi::shared::json_escape(&encode_draw_cmd(s))
        ));
    }
    out.push_str("  ]\n}\n");
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, path)
}

pub fn load_local_map_data(path: &Path) -> (Vec<Waypoint>, Vec<DrawStroke>) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (Vec::new(), Vec::new());
    };
    let mut wps = Vec::new();
    let mut strokes = Vec::new();
    for line in raw.lines() {
        let t = line.trim().trim_end_matches(',');
        if let Some(inner) = t.strip_prefix('"').and_then(|x| x.strip_suffix('"')) {
            let unesc = inner.replace("\\\"", "\"").replace("\\\\", "\\");
            if let Some(arg) = unesc.strip_prefix("mapwp ") {
                if let Some(w) = decode_waypoint_msg(arg) {
                    wps.push(w);
                }
            } else if let Some(arg) = unesc.strip_prefix("mapdraw ") {
                if let Some(s) = decode_draw_msg(arg) {
                    strokes.push(s);
                }
            }
        }
    }
    (wps, strokes)
}

// ---------------------------------------------------------------------------
// Live Steam Friends verification via `ISteamFriends::GetFriendRelationship`
// ---------------------------------------------------------------------------

/// `ISteamFriends::GetFriendRelationship(CSteamID)` = vtable slot 5 (`+0x28`),
/// verified from `FOnlineFriendsSteam::IsFriend` (`ShooterGame+0x03a6b04e`).
/// Returns `3` (`k_EFriendRelationshipFriend`) when confirmed Steam friend.
const SLOT_GET_FRIEND_RELATIONSHIP: usize = 5;
const K_EFRIEND_RELATIONSHIP_FRIEND: i32 = 3;

static FRIEND_CACHE: Mutex<Option<(Instant, HashMap<u64, bool>)>> = Mutex::new(None);

pub fn is_steam_friend(steam_id: u64) -> bool {
    if steam_id == 0 {
        return false;
    }
    if let Ok(mut g) = FRIEND_CACHE.lock() {
        let fresh = g.as_ref().is_some_and(|(t, _)| t.elapsed() < Duration::from_secs(30));
        if !fresh {
            *g = Some((Instant::now(), HashMap::new()));
        }
        if let Some((_, map)) = g.as_mut() {
            if let Some(&cached) = map.get(&steam_id) {
                return cached;
            }
            let res = query_steam_friend_live(steam_id);
            map.insert(steam_id, res);
            return res;
        }
    }
    query_steam_friend_live(steam_id)
}

fn query_steam_friend_live(steam_id: u64) -> bool {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    type SteamFriendsFn = unsafe extern "C" fn() -> *mut c_void;
    type GetRelFn = unsafe extern "system" fn(*mut c_void, u64) -> i32;

    let hmod = unsafe { GetModuleHandleA(b"steam_api64.dll\0".as_ptr()) };
    if hmod.is_null() {
        return false;
    }
    let Some(export) = (unsafe { GetProcAddress(hmod, b"SteamFriends\0".as_ptr()) }) else {
        return false;
    };
    let get_friends: SteamFriendsFn = unsafe { std::mem::transmute(export) };
    let iface = unsafe { get_friends() };
    if (iface as usize) < 0x10000 {
        return false;
    }
    let vtbl = unsafe { *(iface as *const *const usize) };
    if (vtbl as usize) < 0x10000 {
        return false;
    }
    let get_rel: GetRelFn = unsafe { std::mem::transmute(*vtbl.add(SLOT_GET_FRIEND_RELATIONSHIP)) };
    unsafe { get_rel(iface, steam_id) == K_EFRIEND_RELATIONSHIP_FRIEND }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waypoint_and_stroke_wire_protocol_roundtrips() {
        let wp = Waypoint {
            id: "wp1".into(),
            owner_steam_id: 76561198000000001,
            owner_name: "Jon".into(),
            tribe_id: 123456789,
            scope: ShareScope::Tribe,
            name: "Metal Peak".into(),
            icon: WaypointIcon::Metal,
            color_hex: "FFB020".into(),
            world: [12000.0, -34000.0, 520.0],
            show_3d: true,
            show_minimap: true,
            display: WaypointDisplay::CUSTOM_DEFAULT,
            is_death: false,
        };
        let wire = encode_waypoint_cmd(&wp);
        assert!(wire.starts_with("mapwp "));
        let decoded = decode_waypoint_msg(wire.strip_prefix("mapwp ").unwrap()).unwrap();
        assert_eq!(decoded.id, "wp1");
        assert_eq!(decoded.scope, ShareScope::Tribe);
        assert_eq!(decoded.owner_steam_id, 76561198000000001);
        assert_eq!(decoded.tribe_id, 123456789);
        assert_eq!(decoded.icon, WaypointIcon::Metal);
        assert_eq!(decoded.name, "Metal Peak");
        assert_eq!(decoded.world, [12000.0, -34000.0, 520.0]);

        // Also accepts blueprint `wp_set` format: id|steam|owner|scope|icon|color|x|y|z|show3d|name
        let bp = decode_waypoint_msg("wp2|76561198000000002|Sam|friends|cave|4C94D6|100|200|300|0|Swamp Cave").unwrap();
        assert_eq!(bp.scope, ShareScope::Friends);
        assert_eq!(bp.owner_name, "Sam");
        assert_eq!(bp.icon, WaypointIcon::Cave);
        assert!(!bp.show_3d);

        // Stroke round-trip + RDP simplification
        let raw_pts: Vec<[u16; 2]> = (0..20).map(|i| [1000 + i * 100, 2000]).collect();
        let simp = simplify_stroke(&raw_pts, 8.0);
        assert_eq!(simp, vec![[1000, 2000], [2900, 2000]]);

        let stroke = DrawStroke {
            id: "dr1".into(),
            owner_steam_id: 76561198000000001,
            owner_name: "Jon".into(),
            tribe_id: 123456789,
            scope: ShareScope::Friends,
            color_hex: "3DA66B".into(),
            width_px: 3.5,
            points: vec![[1000, 2000], [1500, 2400], [2100, 2900]],
        };
        let dw = encode_draw_cmd(&stroke);
        let d2 = decode_draw_msg(dw.strip_prefix("mapdraw ").unwrap()).unwrap();
        assert_eq!(d2.id, "dr1");
        assert_eq!(d2.scope, ShareScope::Friends);
        assert_eq!(d2.points, stroke.points);
    }

    #[test]
    fn share_scope_filtering_enforces_private_tribe_friends_and_everyone() {
        let me = 76561198000000001u64;
        let friend = 76561198000000002u64;
        let stranger = 76561198000000003u64;
        let is_friend = |id: u64| id == friend;

        // Private: only self
        assert!(should_display_shared(ShareScope::Private, me, 50001, me, 50001, is_friend));
        assert!(!should_display_shared(ShareScope::Private, friend, 50001, me, 50001, is_friend));

        // Tribe: matching tribe >= 50_000 only
        assert!(should_display_shared(ShareScope::Tribe, stranger, 50001, me, 50001, is_friend));
        assert!(!should_display_shared(ShareScope::Tribe, stranger, 50002, me, 50001, is_friend));
        assert!(!should_display_shared(ShareScope::Tribe, stranger, 0, me, 0, is_friend));

        // Friends: confirmed Steam friends only
        assert!(should_display_shared(ShareScope::Friends, friend, 99999, me, 50001, is_friend));
        assert!(!should_display_shared(ShareScope::Friends, stranger, 50001, me, 50001, is_friend));

        // Everyone: always visible
        assert!(should_display_shared(ShareScope::Everyone, stranger, 0, me, 50001, is_friend));
    }

    #[test]
    fn local_map_data_persists_and_reloads() {
        let dir = std::env::temp_dir().join(format!("ark-map-data-test-{}", std::process::id()));
        let path = dir.join("TheIsland.json");
        let wps = vec![Waypoint {
            id: "w1".into(),
            owner_steam_id: 42,
            owner_name: "Jon".into(),
            tribe_id: 50001,
            scope: ShareScope::Private,
            name: "Home Base".into(),
            icon: WaypointIcon::Base,
            color_hex: "FFB020".into(),
            world: [1.0, 2.0, 3.0],
            show_3d: true,
            show_minimap: true,
            display: WaypointDisplay::CUSTOM_DEFAULT,
            is_death: false,
        }];
        let strokes = vec![DrawStroke {
            id: "s1".into(),
            owner_steam_id: 42,
            owner_name: "Jon".into(),
            tribe_id: 50001,
            scope: ShareScope::Private,
            color_hex: "4C94D6".into(),
            width_px: 3.0,
            points: vec![[100, 200], [500, 600]],
        }];
        save_local_map_data(&path, &wps, &strokes).unwrap();
        let (lw, ls) = load_local_map_data(&path);
        assert_eq!(lw.len(), 1);
        assert_eq!(ls.len(), 1);
        assert_eq!(lw[0].name, "Home Base");
        assert_eq!(ls[0].points, vec![[100, 200], [500, 600]]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

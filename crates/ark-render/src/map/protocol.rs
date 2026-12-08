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

/// Maximum number of vertices emitted per stroke over `ServerGlobalCommand` (well within
/// `livemods::map_sync::MAX_DRAW_POINTS = 256` and UE4 `FString` RPC payload limits).
pub const MAX_WIRE_DRAW_POINTS: usize = 120;

/// Smoothly subsamples a polyline along Euclidean arc-length so long strokes fit within `max_pts`
/// while preserving exact start and end points (never chopping off the tail of a stroke).
pub fn resample_stroke_capped(pts: &[[u16; 2]], max_pts: usize) -> Vec<[u16; 2]> {
    if max_pts == 0 {
        return Vec::new();
    }
    if pts.len() <= max_pts {
        return pts.to_vec();
    }
    if max_pts == 1 {
        return vec![pts[0]];
    }
    if max_pts == 2 {
        return vec![pts[0], pts[pts.len() - 1]];
    }

    let mut cum = Vec::with_capacity(pts.len());
    cum.push(0.0f32);
    for w in pts.windows(2) {
        let dx = w[1][0] as f32 - w[0][0] as f32;
        let dy = w[1][1] as f32 - w[0][1] as f32;
        cum.push(cum[cum.len() - 1] + dx.hypot(dy));
    }
    let total = *cum.last().unwrap_or(&0.0);
    if total <= 1e-4 {
        return vec![pts[0], pts[pts.len() - 1]];
    }

    let mut out = Vec::with_capacity(max_pts);
    out.push(pts[0]);
    let mut seg = 0usize;
    let last_seg = pts.len() - 2;
    let denom = (max_pts - 1) as f32;
    for k in 1..(max_pts - 1) {
        let target = total * (k as f32) / denom;
        while seg < last_seg && cum[seg + 1] < target {
            seg += 1;
        }
        let seg_len = (cum[seg + 1] - cum[seg]).max(1e-6);
        let t = ((target - cum[seg]) / seg_len).clamp(0.0, 1.0);
        let a = pts[seg];
        let b = pts[seg + 1];
        let u = (a[0] as f32 + (b[0] as f32 - a[0] as f32) * t).round().clamp(0.0, 10_000.0) as u16;
        let v = (a[1] as f32 + (b[1] as f32 - a[1] as f32) * t).round().clamp(0.0, 10_000.0) as u16;
        out.push([u, v]);
    }
    out.push(pts[pts.len() - 1]);
    out
}

/// Minimum Euclidean distance in screen pixels from `cursor` to any segment of `screen_pts`.
pub fn point_to_stroke_dist_px(cursor: [f32; 2], screen_pts: &[[f32; 2]]) -> f32 {
    if screen_pts.is_empty() {
        return f32::INFINITY;
    }
    if screen_pts.len() == 1 {
        return (cursor[0] - screen_pts[0][0]).hypot(cursor[1] - screen_pts[0][1]);
    }
    let mut best = f32::INFINITY;
    for w in screen_pts.windows(2) {
        let d = point_segment_dist(cursor, w[0], w[1]);
        if d < best {
            best = d;
        }
    }
    best
}

/// Liang-Barsky line segment clipping against an axis-aligned rectangle `[min_x..=max_x, min_y..=max_y]`.
pub fn clip_segment_to_rect(
    a: [f32; 2],
    b: [f32; 2],
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
) -> Option<([f32; 2], [f32; 2])> {
    if min_x > max_x || min_y > max_y {
        return None;
    }
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let mut t0 = 0.0f32;
    let mut t1 = 1.0f32;
    let checks = [
        (-dx, a[0] - min_x),
        (dx, max_x - a[0]),
        (-dy, a[1] - min_y),
        (dy, max_y - a[1]),
    ];
    for (p, q) in checks {
        if p.abs() < 1e-12 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    if t0 > t1 {
        return None;
    }
    Some(([a[0] + t0 * dx, a[1] + t0 * dy], [a[0] + t1 * dx, a[1] + t1 * dy]))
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

/// Parses a waypoint display mask field (`m:<0..15>`, numeric `0..15`, or legacy `show3d` `0`/`1`).
pub fn parse_display_mask_field(raw: &str, default_mask: u8) -> WaypointDisplay {
    let t = raw.trim();
    if let Some(rest) = t.strip_prefix("m:").or_else(|| t.strip_prefix("M:")) {
        if let Ok(m) = rest.trim().parse::<u8>() {
            return WaypointDisplay::from_bits(m);
        }
        return WaypointDisplay::from_bits(default_mask);
    }
    match t {
        "0" => WaypointDisplay(WaypointDisplay::MAP_ICON),
        "1" => WaypointDisplay(WaypointDisplay::MAP_ICON | WaypointDisplay::WORLD_MARKER),
        other => other
            .parse::<u8>()
            .map(WaypointDisplay::from_bits)
            .unwrap_or_else(|_| WaypointDisplay::from_bits(default_mask)),
    }
}

/// Encodes a waypoint for `ServerGlobalCommand("arkmods mapwp ...")`.
/// Wire format: `mapwp <id>|<scope>|<owner_steam>|<tribe_id>|<icon>|<rrggbb>|<x>|<y>|<z>|m:<mask>|<name>`
pub fn encode_waypoint_cmd(wp: &Waypoint) -> String {
    format!(
        "mapwp {}|{}|{}|{}|{}|{}|{:.0}|{:.0}|{:.0}|m:{}|{}",
        sanitize_field(&wp.id),
        wp.scope.wire(),
        wp.owner_steam_id,
        wp.tribe_id,
        wp.icon.wire(),
        wp.color_hex.trim_start_matches('#').to_ascii_uppercase(),
        wp.world[0],
        wp.world[1],
        wp.world[2],
        wp.display.bits() & 0x0F,
        sanitize_field(&wp.name),
    )
}

pub fn encode_waypoint_del_cmd(id: &str) -> String {
    format!("mapwp_del {}", sanitize_field(id))
}

/// Decodes a shared waypoint received from the server (`mapwp_sync`, `mapwp`, or `wp_set`).
/// Accepts all three wire layouts:
/// - Server `mapwp_sync`: `id|scope|owner_steam|tribe_id|owner_name|x|y|z|rrggbb|icon|label` (11 fields)
/// - Client `mapwp`: `id|scope|owner_steam|tribe_id|icon|rrggbb|x|y|z|show3d|name[|owner_name]` (11-12 fields)
/// - Blueprint `wp_set`: `id|owner_steam|owner_name|scope|icon|rrggbb|x|y|z|show3d|name[|tribe_id]` (11-12 fields)
pub fn decode_waypoint_msg(arg: &str) -> Option<Waypoint> {
    let f: Vec<&str> = arg.split('|').collect();
    if f.len() < 11 {
        return None;
    }
    let f1_is_scope = matches!(
        f[1].trim().to_ascii_lowercase().as_str(),
        "private" | "tribe" | "friends" | "friend" | "all" | "everyone" | "public"
    );
    if f1_is_scope {
        let id = f[0].trim().to_string();
        let scope = ShareScope::parse(f[1]);
        let owner_steam_id = f[2].trim().parse::<u64>().unwrap_or(0);
        let tribe_id = f[3].trim().parse::<i32>().unwrap_or(0);
        // Distinguish server `mapwp_sync` (`f[5..8]` = x|y|z, `f[8]` = hex color, `f[9]` = icon)
        // from client `mapwp` (`f[4]` = icon, `f[5]` = hex color, `f[6..9]` = x|y|z).
        let is_server_sync = is_hex_color(f[8])
            && f[5].trim().parse::<f32>().is_ok()
            && f[6].trim().parse::<f32>().is_ok()
            && f[7].trim().parse::<f32>().is_ok();
        if is_server_sync {
            let owner_name = f[4].trim().to_string();
            let world = [f[5].trim().parse().ok()?, f[6].trim().parse().ok()?, f[7].trim().parse().ok()?];
            let color_hex = normalize_hex(f[8]);
            let icon = WaypointIcon::parse(f[9]);
            let name = f[10].trim().to_string();
            let display = f
                .get(11)
                .map(|s| parse_display_mask_field(s, WaypointDisplay::CUSTOM_DEFAULT.bits()))
                .unwrap_or(WaypointDisplay::CUSTOM_DEFAULT);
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
                show_3d: display.contains(WaypointDisplay::WORLD_MARKER),
                show_minimap: display.contains(WaypointDisplay::MAP_ICON),
                display,
                is_death: icon == WaypointIcon::Skull,
            });
        }
        let icon = WaypointIcon::parse(f[4]);
        let color_hex = normalize_hex(f[5]);
        let world = [f[6].trim().parse().ok()?, f[7].trim().parse().ok()?, f[8].trim().parse().ok()?];
        let display = parse_display_mask_field(f[9], WaypointDisplay::CUSTOM_DEFAULT.bits());
        let name = f[10].trim().to_string();
        let owner_name = f.get(11).map(|s| s.trim().to_string()).unwrap_or_default();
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
            show_3d: display.contains(WaypointDisplay::WORLD_MARKER),
            show_minimap: display.contains(WaypointDisplay::MAP_ICON),
            display,
            is_death: icon == WaypointIcon::Skull,
        });
    }
    // Blueprint `wp_set` layout: id|owner_steam|owner_name|scope|icon|rrggbb|x|y|z|show3d|name[|tribe_id]
    let id = f[0].trim().to_string();
    let owner_steam_id = f[1].trim().parse::<u64>().unwrap_or(0);
    let owner_name = f[2].trim().to_string();
    let scope = ShareScope::parse(f[3]);
    let icon = WaypointIcon::parse(f[4]);
    let color_hex = normalize_hex(f[5]);
    let world = [f[6].trim().parse().ok()?, f[7].trim().parse().ok()?, f[8].trim().parse().ok()?];
    let display = parse_display_mask_field(f[9], WaypointDisplay::CUSTOM_DEFAULT.bits());
    let name = f[10].trim().to_string();
    let tribe_id = f.get(11).and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    Some(Waypoint {
        id,
        owner_steam_id,
        owner_name,
        tribe_id,
        scope,
        name,
        icon,
        color_hex,
        world,
        show_3d: display.contains(WaypointDisplay::WORLD_MARKER),
        show_minimap: display.contains(WaypointDisplay::MAP_ICON),
        display,
        is_death: icon == WaypointIcon::Skull,
    })
}

/// Encodes a freehand stroke into `arkmods mapdraw ...`.
/// Format: `mapdraw <id>|<scope>|<owner_steam>|<tribe_id>|<rrggbb>|<width>|<u0,v0;u1,v1;...>`
pub fn encode_draw_cmd(stroke: &DrawStroke) -> String {
    let resampled;
    let pts_slice: &[[u16; 2]] = if stroke.points.len() > MAX_WIRE_DRAW_POINTS {
        resampled = resample_stroke_capped(&stroke.points, MAX_WIRE_DRAW_POINTS);
        &resampled
    } else {
        &stroke.points
    };
    let pts = pts_slice
        .iter()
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

/// Decodes a shared drawing stroke from `mapdraw_sync`, `mapdraw`, or `draw_add`.
/// Accepts:
/// - Server `mapdraw_sync`: `id|scope|owner_steam|tribe_id|owner_name|rrggbb|width|u0,v0;...` (8 fields)
/// - Client `mapdraw`: `id|scope|owner_steam|tribe_id|rrggbb|width|u0,v0;...[|owner_name]` (7-8 fields)
/// - Blueprint `draw_add`: `id|owner_steam|owner_name|scope|rrggbb|width|u0,v0;...[|tribe_id]` (7-8 fields)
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
        // Server `mapdraw_sync` has 8+ fields with `f[5]` = hex color, `f[6]` = width, `f[7]` = points (`u,v;...`).
        let is_server_sync = f.len() >= 8 && is_hex_color(f[5]) && f[7].contains(',');
        if is_server_sync {
            (
                f[0].trim().to_string(),
                ShareScope::parse(f[1]),
                f[2].trim().parse::<u64>().unwrap_or(0),
                f[3].trim().parse::<i32>().unwrap_or(0),
                f[4].trim().to_string(),
                normalize_hex(f[5]),
                f[6].trim().parse::<f32>().ok()?.clamp(1.0, 24.0),
                f[7],
            )
        } else {
            (
                f[0].trim().to_string(),
                ShareScope::parse(f[1]),
                f[2].trim().parse::<u64>().unwrap_or(0),
                f[3].trim().parse::<i32>().unwrap_or(0),
                f.get(7).map(|s| s.trim().to_string()).unwrap_or_default(),
                normalize_hex(f[4]),
                f[5].trim().parse::<f32>().ok()?.clamp(1.0, 24.0),
                f[6],
            )
        }
    } else {
        // Blueprint `draw_add`: id|owner_steam|owner_name|scope|rrggbb|width|pts[|tribe_id]
        (
            f[0].trim().to_string(),
            ShareScope::parse(f[3]),
            f[1].trim().parse::<u64>().unwrap_or(0),
            f.get(7).and_then(|s| s.trim().parse().ok()).unwrap_or(0),
            f[2].trim().to_string(),
            normalize_hex(f[4]),
            f[5].trim().parse::<f32>().ok()?.clamp(1.0, 24.0),
            f[6],
        )
    };
    let mut points = Vec::new();
    for pair in pts_raw.split(';') {
        let Some((us, vs)) = pair.split_once(',') else {
            continue;
        };
        if let (Ok(u), Ok(v)) = (us.trim().parse::<f32>(), vs.trim().parse::<f32>()) {
            if u.is_finite() && v.is_finite() {
                points.push([u.round().clamp(0.0, 10_000.0) as u16, v.round().clamp(0.0, 10_000.0) as u16]);
            }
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

fn is_hex_color(s: &str) -> bool {
    let clean = s.trim().trim_start_matches('#');
    (clean.len() == 6 || clean.len() == 8) && clean.bytes().all(|b| b.is_ascii_hexdigit())
}

fn normalize_hex(s: &str) -> String {
    let clean = s.trim().trim_start_matches('#');
    if clean.len() >= 6 && clean.bytes().take(6).all(|b| b.is_ascii_hexdigit()) {
        clean[..6].to_ascii_uppercase()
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

struct FriendCache {
    refreshed_at: Instant,
    retry_after: Option<Instant>,
    entries: HashMap<u64, bool>,
}

impl FriendCache {
    fn new(now: Instant) -> Self {
        Self { refreshed_at: now, retry_after: None, entries: HashMap::new() }
    }

    /// Queries with a 30 s cache for resolved results, NEVER poisoning the cache with `false`
    /// when `SteamFriends()` isn't initialized yet (uses a short 1 s retry backoff instead).
    fn lookup_with(&mut self, steam_id: u64, now: Instant, query: impl FnOnce(u64) -> Option<bool>) -> bool {
        if steam_id == 0 {
            return false;
        }
        if now.duration_since(self.refreshed_at) >= Duration::from_secs(30) {
            self.entries.clear();
            self.refreshed_at = now;
        }
        if let Some(&cached) = self.entries.get(&steam_id) {
            return cached;
        }
        if self.retry_after.is_some_and(|until| now < until) {
            return false;
        }
        match query(steam_id) {
            Some(is_fr) => {
                self.retry_after = None;
                self.entries.insert(steam_id, is_fr);
                is_fr
            }
            None => {
                // SteamFriends interface not ready yet: do NOT cache false for 30 s!
                self.retry_after = Some(now + Duration::from_secs(1));
                false
            }
        }
    }
}

static FRIEND_CACHE: Mutex<Option<FriendCache>> = Mutex::new(None);

pub fn is_steam_friend(steam_id: u64) -> bool {
    if steam_id == 0 {
        return false;
    }
    let now = Instant::now();
    if let Ok(mut g) = FRIEND_CACHE.lock() {
        let cache = g.get_or_insert_with(|| FriendCache::new(now));
        return cache.lookup_with(steam_id, now, query_steam_friend_live);
    }
    query_steam_friend_live(steam_id).unwrap_or(false)
}

/// Queries `ISteamFriends::GetFriendRelationship` via `SteamFriends()` vtable slot 5, with
/// flat-C `steam_api64.dll` export fallback (`SteamAPI_SteamFriends_v017/v016/v015` +
/// `SteamAPI_ISteamFriends_GetFriendRelationship`). Returns `None` when Steam isn't initialized yet.
fn query_steam_friend_live(steam_id: u64) -> Option<bool> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    type SteamFriendsFn = unsafe extern "C" fn() -> *mut c_void;
    type GetRelFn = unsafe extern "system" fn(*mut c_void, u64) -> i32;
    type FlatGetRelFn = unsafe extern "C" fn(*mut c_void, u64) -> i32;

    let hmod = unsafe { GetModuleHandleA(b"steam_api64.dll\0".as_ptr()) };
    if hmod.is_null() {
        return None;
    }

    // Resolve ISteamFriends* via classic `SteamFriends` or versioned flat-C accessor.
    let mut iface: *mut c_void = std::ptr::null_mut();
    for sym_name in [
        b"SteamFriends\0".as_slice(),
        b"SteamAPI_SteamFriends_v017\0".as_slice(),
        b"SteamAPI_SteamFriends_v016\0".as_slice(),
        b"SteamAPI_SteamFriends_v015\0".as_slice(),
    ] {
        if let Some(export) = unsafe { GetProcAddress(hmod, sym_name.as_ptr()) } {
            let get_friends: SteamFriendsFn = unsafe { std::mem::transmute(export) };
            let ptr = unsafe { get_friends() };
            if (ptr as usize) >= 0x10000 {
                iface = ptr;
                break;
            }
        }
    }
    if (iface as usize) < 0x10000 {
        return None;
    }

    // Prefer flat-C SteamAPI export if present, else verified vtable slot 5 (+0x28).
    if let Some(flat) = unsafe { GetProcAddress(hmod, b"SteamAPI_ISteamFriends_GetFriendRelationship\0".as_ptr()) } {
        let get_rel: FlatGetRelFn = unsafe { std::mem::transmute(flat) };
        return Some(unsafe { get_rel(iface, steam_id) == K_EFRIEND_RELATIONSHIP_FRIEND });
    }
    let vtbl = unsafe { *(iface as *const *const usize) };
    if (vtbl as usize) < 0x10000 {
        return None;
    }
    let get_rel: GetRelFn = unsafe { std::mem::transmute(*vtbl.add(SLOT_GET_FRIEND_RELATIONSHIP)) };
    Some(unsafe { get_rel(iface, steam_id) == K_EFRIEND_RELATIONSHIP_FRIEND })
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

        // Server `mapwp_sync` & `mapdraw_sync` exact wire formats round-trip cleanly!
        let srv_wp = decode_waypoint_msg(
            "base1|tribe|76561198000000001|100001|Jon|100.5|-200|300|ffb020|base|Hidden Vault",
        )
        .expect("decode server mapwp_sync");
        assert_eq!(srv_wp.id, "base1");
        assert_eq!(srv_wp.scope, ShareScope::Tribe);
        assert_eq!(srv_wp.owner_steam_id, 76561198000000001);
        assert_eq!(srv_wp.tribe_id, 100_001);
        assert_eq!(srv_wp.owner_name, "Jon");
        assert_eq!(srv_wp.world, [100.5, -200.0, 300.0]);
        assert_eq!(srv_wp.color_hex, "FFB020");
        assert_eq!(srv_wp.icon, WaypointIcon::Base);
        assert_eq!(srv_wp.name, "Hidden Vault");

        let srv_dr = decode_draw_msg(
            "path1|friends|76561198000000001|100001|Jon|22c55e|4.0|1000.0,2000.4;4000,5000",
        )
        .expect("decode server mapdraw_sync");
        assert_eq!(srv_dr.id, "path1");
        assert_eq!(srv_dr.scope, ShareScope::Friends);
        assert_eq!(srv_dr.owner_name, "Jon");
        assert_eq!(srv_dr.color_hex, "22C55E");
        assert!((srv_dr.width_px - 4.0).abs() < 1e-3);
        assert_eq!(srv_dr.points, vec![[1000, 2000], [4000, 5000]]);
    }

    #[test]
    fn steam_friend_cache_does_not_poison_when_steam_uninitialized() {
        let t0 = Instant::now();
        let mut cache = FriendCache::new(t0);
        let shane = 76561198000000099u64;

        // Early startup: SteamFriends() returns None -> returns false, does NOT cache for 30 s.
        assert!(!cache.lookup_with(shane, t0, |_| None));
        assert!(!cache.entries.contains_key(&shane));

        // Within 1 s backoff: avoids hammering GetProcAddress.
        assert!(!cache.lookup_with(shane, t0 + Duration::from_millis(200), |_| Some(true)));

        // After 1 s backoff: retries and immediately learns Shane IS a Steam friend!
        assert!(cache.lookup_with(shane, t0 + Duration::from_millis(1_100), |_| Some(true)));
        assert_eq!(cache.entries.get(&shane), Some(&true));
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

    #[test]
    fn display_mask_survives_client_encode_and_server_echo_without_resetting_world_beam_arrow() {
        let all_flags = WaypointDisplay(
            WaypointDisplay::MAP_ICON
                | WaypointDisplay::WORLD_MARKER
                | WaypointDisplay::LIGHT_BEAM
                | WaypointDisplay::GUIDING_ARROW,
        );
        let wp = Waypoint {
            id: "wp_full".into(),
            owner_steam_id: 76561198000000001,
            owner_name: "Jon".into(),
            tribe_id: 100_001,
            scope: ShareScope::Everyone,
            name: "Obsidian Peak".into(),
            icon: WaypointIcon::Crystal,
            color_hex: "5CE1FF".into(),
            world: [1000.0, -2000.0, 300.0],
            show_3d: true,
            show_minimap: true,
            display: all_flags,
            is_death: false,
        };
        let wire = encode_waypoint_cmd(&wp);
        assert!(wire.contains("|m:15|"), "wire={wire}");
        let round = decode_waypoint_msg(wire.strip_prefix("mapwp ").unwrap()).unwrap();
        assert_eq!(round.display, all_flags);
        assert!(round.show_3d && round.show_minimap);

        // Server `mapwp_sync` echo with 12th field `display_mask = 7` preserves Map+World+Beam!
        let srv_echo = decode_waypoint_msg(
            "wp_full|all|76561198000000001|100001|Jon|1000|-2000|300|5ce1ff|crystal|Obsidian Peak|7",
        )
        .unwrap();
        assert_eq!(
            srv_echo.display,
            WaypointDisplay(
                WaypointDisplay::MAP_ICON | WaypointDisplay::WORLD_MARKER | WaypointDisplay::LIGHT_BEAM
            )
        );
        assert!(srv_echo.show_3d);
        assert!(srv_echo.show_minimap);

        // Legacy 11-field `mapwp_sync` without display_mask defaults to MAP_ICON | WORLD_MARKER (3).
        let legacy_echo = decode_waypoint_msg(
            "wp_legacy|tribe|76561198000000001|100001|Jon|100|-200|300|ffb020|base|Old Base",
        )
        .unwrap();
        assert_eq!(legacy_echo.display, WaypointDisplay::CUSTOM_DEFAULT);
        assert!(legacy_echo.show_3d);
        assert!(legacy_echo.show_minimap);
    }

    #[test]
    fn resample_stroke_capped_preserves_full_path_without_truncating_tail() {
        let long_pts: Vec<[u16; 2]> = (0..200).map(|i| [100 + i * 40, 2000 + (i % 10) * 50]).collect();
        let capped = resample_stroke_capped(&long_pts, MAX_WIRE_DRAW_POINTS);
        assert_eq!(capped.len(), MAX_WIRE_DRAW_POINTS);
        assert_eq!(capped.first(), long_pts.first());
        assert_eq!(capped.last(), long_pts.last());

        // Short stroke passes through untouched.
        let short = vec![[100, 200], [500, 600], [900, 300]];
        assert_eq!(resample_stroke_capped(&short, MAX_WIRE_DRAW_POINTS), short);

        // `encode_draw_cmd` resamples >120-pt strokes cleanly instead of chopping off the end!
        let stroke = DrawStroke {
            id: "drw_long".into(),
            owner_steam_id: 76561198000000001,
            owner_name: "Jon".into(),
            tribe_id: 50001,
            scope: ShareScope::Everyone,
            color_hex: "FFB020".into(),
            width_px: 3.0,
            points: long_pts.clone(),
        };
        let wire = encode_draw_cmd(&stroke);
        let decoded = decode_draw_msg(wire.strip_prefix("mapdraw ").unwrap()).unwrap();
        assert_eq!(decoded.points.len(), MAX_WIRE_DRAW_POINTS);
        assert_eq!(decoded.points.first(), long_pts.first());
        assert_eq!(decoded.points.last(), long_pts.last());
    }

    #[test]
    fn point_to_stroke_dist_px_measures_segments_accurately() {
        assert!(point_to_stroke_dist_px([0.0, 0.0], &[]).is_infinite());
        assert!((point_to_stroke_dist_px([3.0, 4.0], &[[0.0, 0.0]]) - 5.0).abs() < 1e-4);

        let poly = [[10.0, 20.0], [110.0, 20.0], [110.0, 120.0]];
        // Perpendicular distance to first segment = 6 px.
        assert!((point_to_stroke_dist_px([60.0, 26.0], &poly) - 6.0).abs() < 1e-4);
        // Closest to second vertical segment = 4 px.
        assert!((point_to_stroke_dist_px([114.0, 70.0], &poly) - 4.0).abs() < 1e-4);
        // Past start endpoint: Euclidean distance to [10, 20] = 5 px.
        assert!((point_to_stroke_dist_px([7.0, 16.0], &poly) - 5.0).abs() < 1e-4);
    }

    #[test]
    fn clip_segment_to_rect_handles_inside_outside_partial_and_diagonal_crossings() {
        // Fully inside
        let inside = clip_segment_to_rect([20.0, 30.0], [80.0, 70.0], 0.0, 0.0, 100.0, 100.0).unwrap();
        assert_eq!(inside, ([20.0, 30.0], [80.0, 70.0]));

        // Fully outside
        assert!(clip_segment_to_rect([-50.0, 10.0], [-10.0, 90.0], 0.0, 0.0, 100.0, 100.0).is_none());
        assert!(clip_segment_to_rect([10.0, 110.0], [90.0, 120.0], 0.0, 0.0, 100.0, 100.0).is_none());

        // One endpoint inside, one outside right border
        let (a, b) = clip_segment_to_rect([50.0, 50.0], [150.0, 50.0], 0.0, 0.0, 100.0, 100.0).unwrap();
        assert!((a[0] - 50.0).abs() < 1e-4 && (a[1] - 50.0).abs() < 1e-4);
        assert!((b[0] - 100.0).abs() < 1e-4 && (b[1] - 50.0).abs() < 1e-4);

        // Both endpoints outside, diagonal crossing through [0..100, 0..100] along y = x
        let (da, db) = clip_segment_to_rect([-50.0, -50.0], [150.0, 150.0], 0.0, 0.0, 100.0, 100.0).unwrap();
        assert!((da[0] - 0.0).abs() < 1e-4 && (da[1] - 0.0).abs() < 1e-4);
        assert!((db[0] - 100.0).abs() < 1e-4 && (db[1] - 100.0).abs() < 1e-4);
    }
}

//! Live players map tracking (server policy + client toggle) and distance-scaled through-walls
//! friendly overhead ESP (prominent at 200–500 m, smoothly shrinking up close inside 0–15 m).

use crate::hud::canvas::{FontKind, palette};
use crate::hud::draw_cmd::DrawList;
use crate::pings::format_distance;

/// Authoritative server player visibility policy (`map_policy <off|tribe|all>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerPlayerVisibility {
    Off,
    Tribe,
    All,
}

impl ServerPlayerVisibility {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "none" => Self::Off,
            "all" | "2" | "everyone" => Self::All,
            _ => Self::Tribe,
        }
    }
}

/// Client-side display preference (can narrow server policy, never expand it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientPlayerMode {
    Off,
    MapOnly,
    MapAndEsp,
}

impl ClientPlayerMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::MapOnly,
            Self::MapOnly => Self::MapAndEsp,
            Self::MapAndEsp => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::MapOnly => "Map",
            Self::MapAndEsp => "Map + ESP",
        }
    }

    pub fn wire(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::MapOnly => "map",
            Self::MapAndEsp => "esp",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "none" => Self::Off,
            "map" | "map_only" | "1" => Self::MapOnly,
            _ => Self::MapAndEsp,
        }
    }
}

/// Live connected player entry streamed by `livemods` (`mapplayers` / `plist`) and refined by local pawns.
#[derive(Clone, Debug, PartialEq)]
pub struct LivePlayerEntry {
    pub steam_id: u64,
    pub pid: i64,
    pub name: String,
    pub tribe: String,
    pub tribe_id: i32,
    pub world: [f32; 3],
    pub yaw_deg: f32,
    pub hp_pct: f32,
    pub alive: bool,
    pub riding: bool,
    pub has_shoulder_pet: bool,
    pub is_tribe: bool,
    pub is_ally: bool,
    pub from_local_pawn: bool,
}

impl LivePlayerEntry {
    pub fn is_friendly(&self, local_tribe_id: i32) -> bool {
        self.is_tribe
            || self.is_ally
            || (local_tribe_id >= 50_000 && self.tribe_id == local_tribe_id)
    }

    pub fn query_id(&self) -> String {
        if self.steam_id != 0 {
            self.steam_id.to_string()
        } else {
            self.pid.to_string()
        }
    }
}

/// Computed visual style for one friendly overhead ESP marker at `dist_m` metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EspStyle {
    pub dot_radius_px: f32,
    pub font_scale: f32,
    pub alpha: f32,
    pub show_name: bool,
    pub show_distance: bool,
    pub vertical_offset_uu: f32,
}

/// Smoothstep distance-scaling curve from Jon's blueprint:
/// large & crystal-clear from afar (200–500 m), smoothly shrinking as you walk closer
/// (0–15 m: tiny subtle dot; name fades out below 3.5 m so close-up combat & building stay clean).
pub fn friendly_esp_style(dist_m: f32) -> EspStyle {
    let d = dist_m.max(0.0);
    let smooth = |a: f32, b: f32, x: f32| -> f32 {
        let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let near_t = smooth(2.0, 18.0, d);
    let far_t = smooth(40.0, 250.0, d);
    let ultra_t = smooth(600.0, 1800.0, d);

    let dot_radius_px = 2.2 + 2.3 * near_t + 3.0 * far_t - 2.0 * ultra_t;
    let font_scale = 0.58 + 0.24 * near_t + 0.26 * far_t - 0.18 * ultra_t;
    let alpha = 0.42 + 0.54 * near_t - 0.18 * ultra_t;

    EspStyle {
        dot_radius_px,
        font_scale,
        alpha,
        show_name: d >= 3.5,
        show_distance: d >= 15.0,
        vertical_offset_uu: 38.0 + 18.0 * far_t,
    }
}

/// Authoritative policy gate for map pins.
#[inline]
pub fn show_players_on_map(server: ServerPlayerVisibility, client: ClientPlayerMode) -> bool {
    server != ServerPlayerVisibility::Off && client != ClientPlayerMode::Off
}

/// Authoritative policy gate for through-walls overhead ESP.
#[inline]
pub fn show_friendly_esp(server: ServerPlayerVisibility, client: ClientPlayerMode) -> bool {
    server != ServerPlayerVisibility::Off && client == ClientPlayerMode::MapAndEsp
}

/// Decodes `mapplayers` or `plist` server wire payloads into `Vec<LivePlayerEntry>`.
/// Accepts both:
/// - `mapplayers`: `steam64|name|tribe|tribe_id|x|y|z|yaw|hp_pct|flags;...`
/// - `plist` (blueprint): `pid|team|x|y|z|yaw|hp_pct|flags|name|tribe;...`
pub fn decode_players_msg(arg: &str, local_tribe_id: i32) -> Vec<LivePlayerEntry> {
    let mut out = Vec::new();
    for entry in arg.split(';') {
        let e = entry.trim();
        if e.is_empty() {
            continue;
        }
        let cols: Vec<&str> = e.split('|').collect();
        if cols.len() < 9 {
            continue;
        }
        // Distinguish `plist` (cols[1] is numeric team ID, cols[2..=4] are x/y/z) vs
        // `mapplayers` (cols[1] is player name, cols[4..=6] are x/y/z).
        let is_plist = cols[1].trim().parse::<i32>().is_ok()
            && cols[2].trim().parse::<f32>().is_ok()
            && cols[3].trim().parse::<f32>().is_ok()
            && cols[4].trim().parse::<f32>().is_ok();

        let parsed = if is_plist {
            let pid = cols[0].trim().parse::<i64>().unwrap_or(0);
            let steam_id = if pid > 76561190000000000 { pid as u64 } else { 0 };
            let tribe_id = cols[1].trim().parse::<i32>().unwrap_or(0);
            let (Ok(x), Ok(y), Ok(z), Ok(yaw)) = (
                cols[2].trim().parse::<f32>(),
                cols[3].trim().parse::<f32>(),
                cols[4].trim().parse::<f32>(),
                cols[5].trim().parse::<f32>(),
            ) else {
                continue;
            };
            let hp_pct = cols[6].trim().parse::<f32>().unwrap_or(100.0).clamp(0.0, 100.0);
            let flags = cols[7].trim().parse::<u32>().unwrap_or(1);
            let name = cols[8].trim().to_string();
            let tribe = cols.get(9).map(|s| s.trim().to_string()).unwrap_or_default();
            (steam_id, pid, name, tribe, tribe_id, [x, y, z], yaw, hp_pct, flags)
        } else if cols.len() >= 10 {
            let steam_id = cols[0].trim().parse::<u64>().unwrap_or(0);
            let name = cols[1].trim().to_string();
            let tribe = cols[2].trim().to_string();
            let tribe_id = cols[3].trim().parse::<i32>().unwrap_or(0);
            let (Ok(x), Ok(y), Ok(z), Ok(yaw)) = (
                cols[4].trim().parse::<f32>(),
                cols[5].trim().parse::<f32>(),
                cols[6].trim().parse::<f32>(),
                cols[7].trim().parse::<f32>(),
            ) else {
                continue;
            };
            let hp_pct = cols[8].trim().parse::<f32>().unwrap_or(100.0).clamp(0.0, 100.0);
            let flags = cols[9].trim().parse::<u32>().unwrap_or(1);
            (steam_id, steam_id as i64, name, tribe, tribe_id, [x, y, z], yaw, hp_pct, flags)
        } else {
            continue;
        };

        let (steam_id, pid, name, tribe, tribe_id, world, yaw_deg, hp_pct, flags) = parsed;
        if !world.iter().all(|v| v.is_finite()) {
            continue;
        }
        let alive = (flags & 1) != 0;
        let riding = (flags & 2) != 0;
        let has_shoulder_pet = (flags & 4) != 0;
        let is_ally = (flags & 16) != 0;
        let is_tribe = local_tribe_id >= 50_000 && tribe_id == local_tribe_id;
        out.push(LivePlayerEntry {
            steam_id,
            pid,
            name,
            tribe,
            tribe_id,
            world,
            yaw_deg,
            hp_pct,
            alive,
            riding,
            has_shoulder_pet,
            is_tribe,
            is_ally,
            from_local_pawn: false,
        });
    }
    out
}

/// Blends smooth 60/144 Hz local replicated pawn coordinates over server-streamed positions when in range.
#[allow(dead_code)]
pub fn merge_local_pawn_position(
    players: &mut [LivePlayerEntry],
    steam_or_pid: u64,
    world: [f32; 3],
    yaw_deg: f32,
) {
    if !world.iter().all(|v| v.is_finite()) {
        return;
    }
    if let Some(p) = players
        .iter_mut()
        .find(|p| (p.steam_id != 0 && p.steam_id == steam_or_pid) || (p.pid > 0 && p.pid as u64 == steam_or_pid))
    {
        p.world = world;
        p.yaw_deg = yaw_deg;
        p.from_local_pawn = true;
    }
}

/// Projects and draws distance-scaled through-walls friendly overhead ESP into `DrawList`.
#[allow(clippy::too_many_arguments)]
pub fn draw_friendly_esp(
    list: &mut DrawList,
    players: &[LivePlayerEntry],
    local_steam_id: u64,
    local_tribe_id: i32,
    cam_loc: [f32; 3],
    vp: &[[f32; 4]; 4],
    server_policy: ServerPlayerVisibility,
    client_mode: ClientPlayerMode,
) {
    if !show_friendly_esp(server_policy, client_mode) {
        return;
    }
    for p in players {
        if !p.alive {
            continue;
        }
        if local_steam_id != 0 && p.steam_id == local_steam_id {
            continue;
        }
        if server_policy == ServerPlayerVisibility::Tribe && !p.is_friendly(local_tribe_id) {
            continue;
        }
        let dist_m = ((cam_loc[0] - p.world[0]).powi(2)
            + (cam_loc[1] - p.world[1]).powi(2)
            + (cam_loc[2] - p.world[2]).powi(2))
        .sqrt()
            / 100.0;
        let style = friendly_esp_style(dist_m);
        let head = [p.world[0], p.world[1], p.world[2] + 110.0 + style.vertical_offset_uu];

        let cx = head[0] * vp[0][0] + head[1] * vp[1][0] + head[2] * vp[2][0] + vp[3][0];
        let cy = head[0] * vp[0][1] + head[1] * vp[1][1] + head[2] * vp[2][1] + vp[3][1];
        let cw = head[0] * vp[0][3] + head[1] * vp[1][3] + head[2] * vp[2][3] + vp[3][3];
        if !cw.is_finite() || cw <= 1.0 {
            continue;
        }
        let sx = ((cx / cw) * 0.5 + 0.5) * list.clip_x;
        let sy = (0.5 - (cy / cw) * 0.5) * list.clip_y;
        if sx < -40.0 || sx > list.clip_x + 40.0 || sy < -40.0 || sy > list.clip_y + 40.0 {
            continue;
        }

        let base_col = if p.is_tribe { palette::TRIBE } else { palette::ALLY };
        let dot_col = base_col.with_alpha(style.alpha);
        let out_col = palette::OUTLINE_DARK.with_alpha(style.alpha * 0.92);

        // Crisp dot with subtle dark outline
        list.fill_circle(sx, sy, style.dot_radius_px + 1.5, 16, out_col);
        list.fill_circle(sx, sy, style.dot_radius_px, 16, dot_col);

        if style.show_name && !p.name.is_empty() {
            let label = if style.show_distance {
                format!("{}  {}", p.name, format_distance(dist_m))
            } else {
                p.name.clone()
            };
            let text_y = sy - style.dot_radius_px - 9.0 * style.font_scale;
            let (tw, th) = list.measure_text(&label, FontKind::Small, style.font_scale);
            let pad_x = 5.0 * style.font_scale;
            let pad_y = 2.0 * style.font_scale;
            if dist_m >= 25.0 {
                list.fill_rect(
                    sx - tw * 0.5 - pad_x,
                    text_y - th * 0.5 - pad_y,
                    tw + pad_x * 2.0,
                    th + pad_y * 2.0,
                    palette::BG_SURFACE.with_alpha(0.62 * style.alpha),
                );
            }
            list.draw_text_centered(
                sx,
                text_y,
                &label,
                FontKind::Small,
                style.font_scale,
                palette::TEXT_PRIMARY.with_alpha(style.alpha),
                true,
                true,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoothstep_friendly_esp_scales_large_afar_and_tiny_up_close() {
        let s3 = friendly_esp_style(3.0);
        let s15 = friendly_esp_style(15.0);
        let s100 = friendly_esp_style(100.0);
        let s350 = friendly_esp_style(350.0);

        // Up close (< 3.5 m): tiny subtle dot, name hidden, low alpha.
        assert!(!s3.show_name);
        assert!(!s3.show_distance);
        assert!(s3.dot_radius_px < 2.6);
        assert!(s3.alpha < 0.5);

        // 15 m: name + distance appear, still compact.
        assert!(s15.show_name);
        assert!(s15.show_distance);
        assert!(s15.dot_radius_px > s3.dot_radius_px);
        assert!(s15.font_scale > s3.font_scale);

        // 100 m -> 350 m: grows steadily to peak clarity far away!
        assert!(s100.dot_radius_px > s15.dot_radius_px);
        assert!(s350.dot_radius_px > s100.dot_radius_px);
        assert!((s350.dot_radius_px - 7.5).abs() < 0.05);
        assert!((s350.font_scale - 1.08).abs() < 0.02);
        assert!((s350.alpha - 0.96).abs() < 0.02);
    }

    #[test]
    fn server_policy_gates_client_visibility_and_decodes_both_wire_formats() {
        assert!(!show_players_on_map(ServerPlayerVisibility::Off, ClientPlayerMode::MapAndEsp));
        assert!(!show_friendly_esp(ServerPlayerVisibility::Off, ClientPlayerMode::MapAndEsp));
        assert!(show_players_on_map(ServerPlayerVisibility::Tribe, ClientPlayerMode::MapOnly));
        assert!(!show_friendly_esp(ServerPlayerVisibility::Tribe, ClientPlayerMode::MapOnly));
        assert!(show_friendly_esp(ServerPlayerVisibility::Tribe, ClientPlayerMode::MapAndEsp));

        // Decode `mapplayers` format
        let p1 = decode_players_msg(
            "76561198000000002|Sam|Apex|50001|1000|-2000|300|45|92|7",
            50001,
        );
        assert_eq!(p1.len(), 1);
        assert_eq!(p1[0].name, "Sam");
        assert!(p1[0].is_tribe && p1[0].alive && p1[0].riding && p1[0].has_shoulder_pet);

        // Decode blueprint `plist` format
        let p2 = decode_players_msg("42|50001|500|600|120|-30|80|1|Kira|Apex", 50001);
        assert_eq!(p2.len(), 1);
        assert_eq!(p2[0].name, "Kira");
        assert_eq!(p2[0].tribe, "Apex");
        assert!(p2[0].is_tribe && p2[0].alive && !p2[0].riding);
    }
}

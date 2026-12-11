//! Exact ARK `World <-> Lat/Lon <-> Map UV <-> Screen` coordinate transforms verified against
//! `UVictoryCore::CalculateGPSCoordinates` (`APrimalWorldSettings` origins & scales).

/// Per-map GPS coordinate bounds read from `APrimalWorldSettings` (defaults to The Island).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpsConfig {
    pub lon_origin: f32,
    pub lat_origin: f32,
    pub lon_scale: f32,
    pub lat_scale: f32,
    /// Optional tile UV bounds in GPS degrees `(lat_min, lon_min)` -> `(lat_max, lon_max)`.
    pub uv_min: [f32; 2],
    pub uv_max: [f32; 2],
}

impl Default for GpsConfig {
    fn default() -> Self {
        Self {
            lon_origin: -400_000.0,
            lat_origin: -400_000.0,
            lon_scale: 800.0,
            lat_scale: 800.0,
            uv_min: [0.0, 0.0],
            uv_max: [100.0, 100.0],
        }
    }
}

impl GpsConfig {
    /// Converts UE4 world `(X, Y)` to continuous ARK GPS `(lat, lon)` (`0.0..100.0`).
    #[inline]
    pub fn world_to_lat_lon(&self, world_x: f32, world_y: f32) -> (f32, f32) {
        let lon = (world_x - self.lon_origin) / (self.lon_scale * 10.0);
        let lat = (world_y - self.lat_origin) / (self.lat_scale * 10.0);
        (lat, lon)
    }

    /// Inverse conversion from ARK GPS `(lat, lon)` to UE4 world `(X, Y)`.
    #[inline]
    pub fn lat_lon_to_world(&self, lat: f32, lon: f32) -> (f32, f32) {
        let world_x = self.lon_origin + lon * self.lon_scale * 10.0;
        let world_y = self.lat_origin + lat * self.lat_scale * 10.0;
        (world_x, world_y)
    }

    /// Converts GPS `(lat, lon)` to normalized map texture UV `(u, v)` in `[0..1]`.
    #[inline]
    pub fn lat_lon_to_uv(&self, lat: f32, lon: f32) -> [f32; 2] {
        let lon_span = (self.uv_max[1] - self.uv_min[1]).max(1.0);
        let lat_span = (self.uv_max[0] - self.uv_min[0]).max(1.0);
        let u = (lon - self.uv_min[1]) / lon_span;
        let v = (lat - self.uv_min[0]) / lat_span;
        [u, v]
    }

    /// Converts normalized map UV `(u, v)` back to GPS `(lat, lon)`.
    #[inline]
    pub fn uv_to_lat_lon(&self, u: f32, v: f32) -> (f32, f32) {
        let lon = self.uv_min[1] + u * (self.uv_max[1] - self.uv_min[1]);
        let lat = self.uv_min[0] + v * (self.uv_max[0] - self.uv_min[0]);
        (lat, lon)
    }

    #[inline]
    pub fn world_to_uv(&self, world_x: f32, world_y: f32) -> [f32; 2] {
        let (lat, lon) = self.world_to_lat_lon(world_x, world_y);
        self.lat_lon_to_uv(lat, lon)
    }

    #[inline]
    pub fn uv_to_world(&self, u: f32, v: f32) -> (f32, f32) {
        let (lat, lon) = self.uv_to_lat_lon(u, v);
        self.lat_lon_to_world(lat, lon)
    }
}

/// Clamps a screen-space minimap marker position inside the circular bezel
/// (`r <= radius - margin`) so icons never spill outside the circular minimap.
#[inline]
pub fn clamp_marker_to_circle(
    sx: f32,
    sy: f32,
    cx: f32,
    cy: f32,
    radius: f32,
    margin: f32,
) -> [f32; 2] {
    let max_r = (radius - margin).max(0.0);
    let dx = sx - cx;
    let dy = sy - cy;
    let d2 = dx * dx + dy * dy;
    if d2 <= max_r * max_r || d2 <= 1e-6 {
        [sx, sy]
    } else {
        let scale = max_r / d2.sqrt();
        [cx + dx * scale, cy + dy * scale]
    }
}

/// Projects a map UV point onto a minimap viewport centered at `(cx, cy)` with half-size `half_r`.
/// Always returns `Some(([sx, sy], bearing_rad, is_clamped_to_edge))` when `uv_half_span > 1e-5`
/// and `half_r > 1.0`:
/// - Inside the minimap crop: returns `(pos, bearing_rad, false)`, clamped to `margin` inside the
///   border so icons never spill outside the frame.
/// - Outside the minimap crop: projects the ray `(rx, ry)` smoothly onto the circular rim
///   (`half_r - margin`) or square border (`[cx ± (half_r - margin), cy ± (half_r - margin)]`)
///   and returns `(rim_pos, bearing_rad, true)`.
/// `bearing_rad` is the screen-space angle from minimap center toward the target (`0` = right `+X`,
/// `+PI/2` = down `+Y`, `-PI/2` = up `-Y`).
#[allow(clippy::too_many_arguments)]
pub fn project_to_minimap_edge(
    uv: [f32; 2],
    center_uv: [f32; 2],
    uv_half_span: f32,
    cx: f32,
    cy: f32,
    half_r: f32,
    rot_rad: f32,
    circular: bool,
    margin: f32,
) -> Option<([f32; 2], f32, bool)> {
    if uv_half_span <= 1e-5 || half_r <= 1.0 {
        return None;
    }
    let du = (uv[0] - center_uv[0]) / uv_half_span;
    let dv = (uv[1] - center_uv[1]) / uv_half_span;
    let (s, c) = (-rot_rad).sin_cos();
    let rx = du * c - dv * s;
    let ry = du * s + dv * c;
    let bearing_rad = ry.atan2(rx);
    let max_r = (half_r - margin).max(0.0);

    if circular {
        let r2 = rx * rx + ry * ry;
        if r2 <= 1.0 {
            let pos = clamp_marker_to_circle(cx + rx * half_r, cy + ry * half_r, cx, cy, half_r, margin);
            Some((pos, bearing_rad, false))
        } else {
            let inv = max_r / r2.sqrt();
            Some(([cx + rx * inv, cy + ry * inv], bearing_rad, true))
        }
    } else if rx.abs() <= 1.0 && ry.abs() <= 1.0 {
        let pos = [
            (cx + rx * half_r).clamp(cx - max_r, cx + max_r),
            (cy + ry * half_r).clamp(cy - max_r, cy + max_r),
        ];
        Some((pos, bearing_rad, false))
    } else {
        let dom = rx.abs().max(ry.abs()).max(1e-6);
        let scale = max_r / dom;
        Some(([cx + rx * scale, cy + ry * scale], bearing_rad, true))
    }
}

/// Projects a map UV point onto a minimap viewport centered at `(cx, cy)` with half-size `half_r`.
/// `rot_rad` is the map rotation in radians (`0.0` for North-Up; `(yaw_deg + 90).to_radians()`
/// for Heading-Up so player forward points straight up `-Y`).
/// Returns `Some([sx, sy])` when inside the circular or square clip region, clamping markers near
/// the edge to `r <= half_r - margin` (circle) or `[cx ± (half_r - margin)]` (square) so icons
/// never spill outside the frame.
#[allow(clippy::too_many_arguments)]
pub fn project_to_minimap_clamped(
    uv: [f32; 2],
    center_uv: [f32; 2],
    uv_half_span: f32,
    cx: f32,
    cy: f32,
    half_r: f32,
    rot_rad: f32,
    circular: bool,
    margin: f32,
) -> Option<[f32; 2]> {
    if uv_half_span <= 1e-5 || half_r <= 1.0 {
        return None;
    }
    let du = (uv[0] - center_uv[0]) / uv_half_span;
    let dv = (uv[1] - center_uv[1]) / uv_half_span;
    // Rotate map space into screen space (inverse of texture UV rotation).
    let (s, c) = (-rot_rad).sin_cos();
    let rx = du * c - dv * s;
    let ry = du * s + dv * c;
    if circular {
        if rx * rx + ry * ry > 1.0 {
            return None;
        }
        Some(clamp_marker_to_circle(cx + rx * half_r, cy + ry * half_r, cx, cy, half_r, margin))
    } else {
        if rx.abs() > 1.0 || ry.abs() > 1.0 {
            return None;
        }
        let max_r = (half_r - margin).max(0.0);
        Some([
            (cx + rx * half_r).clamp(cx - max_r, cx + max_r),
            (cy + ry * half_r).clamp(cy - max_r, cy + max_r),
        ])
    }
}

/// Projects a map UV point onto a minimap viewport centered at `(cx, cy)` with half-size `half_r`.
/// `rot_rad` is the map rotation in radians (`0.0` for North-Up; `-(yaw_deg + 90).to_radians()`
/// for Heading-Up so player forward points straight up `-Y`).
/// Returns `Some([sx, sy])` when inside the circular or square clip region.
pub fn project_to_minimap(
    uv: [f32; 2],
    center_uv: [f32; 2],
    uv_half_span: f32,
    cx: f32,
    cy: f32,
    half_r: f32,
    rot_rad: f32,
    circular: bool,
) -> Option<[f32; 2]> {
    if uv_half_span <= 1e-5 || half_r <= 1.0 {
        return None;
    }
    let du = (uv[0] - center_uv[0]) / uv_half_span;
    let dv = (uv[1] - center_uv[1]) / uv_half_span;
    // Rotate map space into screen space (inverse of texture UV rotation).
    let (s, c) = (-rot_rad).sin_cos();
    let rx = du * c - dv * s;
    let ry = du * s + dv * c;
    if circular {
        if rx * rx + ry * ry > 0.94 * 0.94 {
            return None;
        }
    } else if rx.abs() > 0.98 || ry.abs() > 0.98 {
        return None;
    }
    Some([cx + rx * half_r, cy + ry * half_r])
}

/// Converts UE4 actor yaw (degrees, where 0 = +X East, +90 = +Y South in ARK world)
/// into a screen-space arrow angle (radians, where 0 = +X right, +PI/2 = +Y down).
/// In North-Up mode UE4 world (+X East, +Y South) matches screen (+X right, +Y down) directly!
#[inline]
pub fn yaw_to_screen_angle_rad(yaw_deg: f32, map_rot_rad: f32) -> f32 {
    yaw_deg.to_radians() - map_rot_rad
}

/// Computes the UV rotation angle (radians) for Heading-Up mode so the player's facing direction
/// always points straight up (`-PI/2` on screen).
#[inline]
pub fn heading_up_rot_rad(yaw_deg: f32) -> f32 {
    (yaw_deg + 90.0).to_radians()
}

/// Projects a map UV point onto a rectangular full-map viewport (`x, y, w, h`) centered on
/// `center_uv` with half-span `uv_half_w` / `uv_half_h`.
#[inline]
pub fn uv_to_fullmap_screen(
    uv: [f32; 2],
    center_uv: [f32; 2],
    uv_half_w: f32,
    uv_half_h: f32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> [f32; 2] {
    let sx = x + ((uv[0] - center_uv[0]) / (uv_half_w * 2.0) + 0.5) * w;
    let sy = y + ((uv[1] - center_uv[1]) / (uv_half_h * 2.0) + 0.5) * h;
    [sx, sy]
}

/// Inverse of `uv_to_fullmap_screen`: converts a screen click `(mx, my)` inside the full-map
/// viewport to normalized map UV `(u, v)`.
#[inline]
pub fn fullmap_screen_to_uv(
    mx: f32,
    my: f32,
    center_uv: [f32; 2],
    uv_half_w: f32,
    uv_half_h: f32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> [f32; 2] {
    let u = center_uv[0] + ((mx - x) / w.max(1.0) - 0.5) * (uv_half_w * 2.0);
    let v = center_uv[1] + ((my - y) / h.max(1.0) - 0.5) * (uv_half_h * 2.0);
    [u, v]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::FRAC_PI_2;

    #[test]
    fn island_gps_roundtrip_matches_ue4_calculate_gps_coordinates() {
        let gps = GpsConfig::default();
        // World origin (0, 0) on The Island is exact center (Lat 50.0, Lon 50.0) -> UV (0.5, 0.5)
        let (lat, lon) = gps.world_to_lat_lon(0.0, 0.0);
        assert!((lat - 50.0).abs() < 1e-4 && (lon - 50.0).abs() < 1e-4);
        assert_eq!(gps.world_to_uv(0.0, 0.0), [0.5, 0.5]);

        // Arbitrary point round-trip
        let (wx, wy) = gps.lat_lon_to_world(72.4, 18.6);
        let (lat2, lon2) = gps.world_to_lat_lon(wx, wy);
        assert!((lat2 - 72.4).abs() < 1e-3 && (lon2 - 18.6).abs() < 1e-3);
        let uv = gps.world_to_uv(wx, wy);
        let (wx2, wy2) = gps.uv_to_world(uv[0], uv[1]);
        assert!((wx2 - wx).abs() < 1.0 && (wy2 - wy).abs() < 1.0);
    }

    #[test]
    fn custom_map_bounds_and_uv_crop_roundtrip() {
        let rag = GpsConfig {
            lon_origin: -655_000.0,
            lat_origin: -655_000.0,
            lon_scale: 1310.0,
            lat_scale: 1310.0,
            uv_min: [5.0, 2.0],
            uv_max: [95.0, 98.0],
        };
        let uv = rag.world_to_uv(12345.0, -67890.0);
        let (wx, wy) = rag.uv_to_world(uv[0], uv[1]);
        assert!((wx - 12345.0).abs() < 2.0 && (wy - (-67890.0)).abs() < 2.0);
    }

    #[test]
    fn minimap_projection_handles_north_up_heading_up_and_circular_clip() {
        // North-Up: point directly East of center (+du) maps to +X on screen.
        let p = project_to_minimap([0.6, 0.5], [0.5, 0.5], 0.2, 100.0, 100.0, 100.0, 0.0, true).unwrap();
        assert!((p[0] - 150.0).abs() < 1e-2 && (p[1] - 100.0).abs() < 1e-2);

        // Point outside circular radius is clipped.
        assert!(project_to_minimap([0.8, 0.8], [0.5, 0.5], 0.2, 100.0, 100.0, 100.0, 0.0, true).is_none());

        // Heading-Up facing East (yaw = 0 deg): point directly East of player appears straight UP (-Y)!
        let rot = heading_up_rot_rad(0.0);
        let ahead = project_to_minimap([0.6, 0.5], [0.5, 0.5], 0.2, 100.0, 100.0, 100.0, rot, true).unwrap();
        assert!((ahead[0] - 100.0).abs() < 1e-2 && (ahead[1] - 50.0).abs() < 1e-2);
        // Player arrow itself points straight up (-PI/2) in Heading-Up mode.
        assert!((yaw_to_screen_angle_rad(0.0, rot) - (-FRAC_PI_2)).abs() < 1e-4);
    }

    #[test]
    fn fullmap_screen_uv_roundtrip() {
        let uv = [0.37, 0.64];
        let s = uv_to_fullmap_screen(uv, [0.5, 0.5], 0.25, 0.25, 300.0, 150.0, 800.0, 800.0);
        let uv2 = fullmap_screen_to_uv(s[0], s[1], [0.5, 0.5], 0.25, 0.25, 300.0, 150.0, 800.0, 800.0);
        assert!((uv2[0] - uv[0]).abs() < 1e-4 && (uv2[1] - uv[1]).abs() < 1e-4);
    }

    #[test]
    fn circular_marker_clamping_keeps_icons_inside_radius_minus_margin() {
        let cx = 500.0;
        let cy = 300.0;
        let radius = 105.0;
        let margin = 10.0;

        // Direct clamp pulls rim-hugging marker strictly inside `r <= radius - margin`.
        let clamped = clamp_marker_to_circle(cx + 104.0, cy, cx, cy, radius, margin);
        let dist = (clamped[0] - cx).hypot(clamped[1] - cy);
        assert!((dist - (radius - margin)).abs() < 1e-3);

        // Diagonal point near circle edge is projected & clamped to `r <= radius - margin`.
        let uv_near_edge = [0.5 + 0.135, 0.5 + 0.135]; // r_norm ~ 0.955 inside unit circle
        let pt = project_to_minimap_clamped(uv_near_edge, [0.5, 0.5], 0.2, cx, cy, radius, 0.0, true, margin)
            .expect("point inside unit circle should project");
        let pt_dist = (pt[0] - cx).hypot(pt[1] - cy);
        assert!(pt_dist <= radius - margin + 1e-3, "marker spilled outside circle: {pt_dist} > {}", radius - margin);

        // Point strictly outside circle is rejected cleanly.
        assert!(project_to_minimap_clamped([0.75, 0.75], [0.5, 0.5], 0.2, cx, cy, radius, 0.0, true, margin).is_none());
    }

    #[test]
    fn minimap_edge_projection_handles_inside_circular_square_and_heading_up() {
        let cx = 400.0;
        let cy = 200.0;
        let half_r = 100.0;
        let margin = 10.0;
        let max_r = half_r - margin;

        // 1. Inside minimap crop -> is_edge = false, exact position and bearing.
        let (pos_in, ang_in, edge_in) =
            project_to_minimap_edge([0.6, 0.5], [0.5, 0.5], 0.2, cx, cy, half_r, 0.0, true, margin).unwrap();
        assert!(!edge_in);
        assert!((pos_in[0] - (cx + 50.0)).abs() < 1e-2 && (pos_in[1] - cy).abs() < 1e-2);
        assert!(ang_in.abs() < 1e-4);

        // 2. Far off-map target on circular minimap -> clamped smoothly onto rim (r = half_r - margin).
        let (pos_c, ang_c, edge_c) =
            project_to_minimap_edge([0.9, 0.8], [0.5, 0.5], 0.16, cx, cy, half_r, 0.0, true, margin).unwrap();
        assert!(edge_c);
        let dist_c = (pos_c[0] - cx).hypot(pos_c[1] - cy);
        assert!((dist_c - max_r).abs() < 1e-2, "expected rim radius {max_r}, got {dist_c}");
        let expected_ang = (0.3f32).atan2(0.4);
        assert!((ang_c - expected_ang).abs() < 1e-4);
        assert!((pos_c[0] - (cx + expected_ang.cos() * max_r)).abs() < 1e-2);
        assert!((pos_c[1] - (cy + expected_ang.sin() * max_r)).abs() < 1e-2);

        // 3. Far off-map target on square minimap -> ray-intersected onto border (not corner-piled).
        // Ray (du=0.4, dv=0.2) hits right edge at x = cx + max_r, y = cy + 0.5 * max_r.
        let (pos_s, ang_s, edge_s) =
            project_to_minimap_edge([0.9, 0.7], [0.5, 0.5], 0.16, cx, cy, half_r, 0.0, false, margin).unwrap();
        assert!(edge_s);
        assert!((pos_s[0] - (cx + max_r)).abs() < 1e-2);
        assert!((pos_s[1] - (cy + 0.5 * max_r)).abs() < 1e-2);
        assert!((ang_s - (0.2f32).atan2(0.4)).abs() < 1e-4);

        // 4. Heading-Up facing East (yaw = 0 deg): far East target pins straight UP on the top rim (-PI/2).
        let rot = heading_up_rot_rad(0.0);
        let (pos_h, ang_h, edge_h) =
            project_to_minimap_edge([0.95, 0.5], [0.5, 0.5], 0.16, cx, cy, half_r, rot, true, margin).unwrap();
        assert!(edge_h);
        assert!((pos_h[0] - cx).abs() < 1e-2);
        assert!((pos_h[1] - (cy - max_r)).abs() < 1e-2);
        assert!((ang_h - (-FRAC_PI_2)).abs() < 1e-4);

        // 5. Degenerate viewport returns None.
        assert!(project_to_minimap_edge([0.6, 0.5], [0.5, 0.5], 0.0, cx, cy, half_r, 0.0, true, margin).is_none());
    }
}

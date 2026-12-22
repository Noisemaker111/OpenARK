//! Pure triangle geometry for the HUD: the UE4 `FCanvasUVTri` vertex layout and the builders
//! every `DrawList` command lowers to. The game submits these triangles to `FCanvas`; the
//! offline preview rasterizes the same triangles to a PNG.

use crate::color::Color;
use std::f32::consts::{PI, TAU};

/// Exact 96-byte UE4 `FCanvasUVTri` layout verified in `ShooterGame.pdb`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FCanvasUVTri {
    pub v0_pos: [f32; 2],
    pub v0_uv: [f32; 2],
    pub v0_color: [f32; 4],
    pub v1_pos: [f32; 2],
    pub v1_uv: [f32; 2],
    pub v1_color: [f32; 4],
    pub v2_pos: [f32; 2],
    pub v2_uv: [f32; 2],
    pub v2_color: [f32; 4],
}

// ---------------------------------------------------------------------------
// Pure-Rust triangle geometry builders (offline unit-testable)
// ---------------------------------------------------------------------------

#[inline]
pub fn solid_tri(p0: [f32; 2], p1: [f32; 2], p2: [f32; 2], color: Color) -> FCanvasUVTri {
    let c = color.to_linear();
    FCanvasUVTri {
        v0_pos: p0,
        v0_uv: [0.0, 0.0],
        v0_color: c,
        v1_pos: p1,
        v1_uv: [0.0, 0.0],
        v1_color: c,
        v2_pos: p2,
        v2_uv: [0.0, 0.0],
        v2_color: c,
    }
}

pub fn quad_tris(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
    color: Color,
) -> [FCanvasUVTri; 2] {
    let c = color.to_linear();
    [
        FCanvasUVTri {
            v0_pos: [x, y],
            v0_uv: [u0, v0],
            v0_color: c,
            v1_pos: [x + w, y],
            v1_uv: [u1, v0],
            v1_color: c,
            v2_pos: [x + w, y + h],
            v2_uv: [u1, v1],
            v2_color: c,
        },
        FCanvasUVTri {
            v0_pos: [x, y],
            v0_uv: [u0, v0],
            v0_color: c,
            v1_pos: [x + w, y + h],
            v1_uv: [u1, v1],
            v1_color: c,
            v2_pos: [x, y + h],
            v2_uv: [u0, v1],
            v2_color: c,
        },
    ]
}

pub fn rotated_textured_quad_tris(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    u_center: f32,
    v_center: f32,
    uv_half_w: f32,
    uv_half_h: f32,
    rot_rad: f32,
    color: Color,
) -> [FCanvasUVTri; 2] {
    let (s, c) = rot_rad.sin_cos();
    let uv = |du: f32, dv: f32| -> [f32; 2] { [u_center + du * c - dv * s, v_center + du * s + dv * c] };
    let tl = uv(-uv_half_w, -uv_half_h);
    let tr = uv(uv_half_w, -uv_half_h);
    let br = uv(uv_half_w, uv_half_h);
    let bl = uv(-uv_half_w, uv_half_h);
    let col = color.to_linear();
    [
        FCanvasUVTri {
            v0_pos: [x, y],
            v0_uv: tl,
            v0_color: col,
            v1_pos: [x + w, y],
            v1_uv: tr,
            v1_color: col,
            v2_pos: [x + w, y + h],
            v2_uv: br,
            v2_color: col,
        },
        FCanvasUVTri {
            v0_pos: [x, y],
            v0_uv: tl,
            v0_color: col,
            v1_pos: [x + w, y + h],
            v1_uv: br,
            v1_color: col,
            v2_pos: [x, y + h],
            v2_uv: bl,
            v2_color: col,
        },
    ]
}

pub fn circle_fan_tris(cx: f32, cy: f32, r: f32, segments: usize, color: Color) -> Vec<FCanvasUVTri> {
    let segs = segments.max(6);
    let mut out = Vec::with_capacity(segs);
    for i in 0..segs {
        let a0 = (i as f32 / segs as f32) * TAU;
        let a1 = ((i + 1) as f32 / segs as f32) * TAU;
        out.push(solid_tri(
            [cx, cy],
            [cx + a0.cos() * r, cy + a0.sin() * r],
            [cx + a1.cos() * r, cy + a1.sin() * r],
            color,
        ));
    }
    out
}

pub fn circle_ring_tris(
    cx: f32,
    cy: f32,
    r_inner: f32,
    r_outer: f32,
    segments: usize,
    color: Color,
) -> Vec<FCanvasUVTri> {
    let segs = segments.max(8);
    let mut out = Vec::with_capacity(segs * 2);
    for i in 0..segs {
        let a0 = (i as f32 / segs as f32) * TAU;
        let a1 = ((i + 1) as f32 / segs as f32) * TAU;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();
        let i0 = [cx + c0 * r_inner, cy + s0 * r_inner];
        let o0 = [cx + c0 * r_outer, cy + s0 * r_outer];
        let i1 = [cx + c1 * r_inner, cy + s1 * r_inner];
        let o1 = [cx + c1 * r_outer, cy + s1 * r_outer];
        out.push(solid_tri(i0, o0, o1, color));
        out.push(solid_tri(i0, o1, i1, color));
    }
    out
}

pub fn textured_circle_tris(
    cx: f32,
    cy: f32,
    r: f32,
    u_center: f32,
    v_center: f32,
    uv_radius: f32,
    rot_rad: f32,
    segments: usize,
    color: Color,
) -> Vec<FCanvasUVTri> {
    let segs = segments.max(12);
    let col = color.to_linear();
    let mut out = Vec::with_capacity(segs);
    for i in 0..segs {
        let a0 = (i as f32 / segs as f32) * TAU;
        let a1 = ((i + 1) as f32 / segs as f32) * TAU;
        let ua0 = a0 + rot_rad;
        let ua1 = a1 + rot_rad;
        out.push(FCanvasUVTri {
            v0_pos: [cx, cy],
            v0_uv: [u_center, v_center],
            v0_color: col,
            v1_pos: [cx + a0.cos() * r, cy + a0.sin() * r],
            v1_uv: [u_center + ua0.cos() * uv_radius, v_center + ua0.sin() * uv_radius],
            v1_color: col,
            v2_pos: [cx + a1.cos() * r, cy + a1.sin() * r],
            v2_uv: [u_center + ua1.cos() * uv_radius, v_center + ua1.sin() * uv_radius],
            v2_color: col,
        });
    }
    out
}

pub fn segment_tris(a: [f32; 2], b: [f32; 2], width: f32, color: Color) -> [FCanvasUVTri; 2] {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = (dx * dx + dy * dy).sqrt().max(1e-4);
    let half = width.max(1.0) * 0.5;
    let nx = -dy / len * half;
    let ny = dx / len * half;
    let p0 = [a[0] + nx, a[1] + ny];
    let p1 = [a[0] - nx, a[1] - ny];
    let p2 = [b[0] - nx, b[1] - ny];
    let p3 = [b[0] + nx, b[1] + ny];
    [solid_tri(p0, p1, p2, color), solid_tri(p0, p2, p3, color)]
}

pub fn polyline_tris(pts: &[[f32; 2]], width: f32, color: Color) -> Vec<FCanvasUVTri> {
    if pts.len() < 2 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(pts.len() * 4);
    let r = (width * 0.5).max(1.0);
    for w in pts.windows(2) {
        out.extend_from_slice(&segment_tris(w[0], w[1], width, color));
    }
    // Clean bevel/round cap at interior joints so sharp corners never split.
    for p in &pts[1..pts.len() - 1] {
        out.extend(circle_fan_tris(p[0], p[1], r, 6, color));
    }
    out
}

/// A smooth curve as one mitred strip: two triangles a segment, meeting edge to edge. For circles
/// and arcs, where `polyline_tris`'s round joints cost four times as much and show as beads when
/// drawn additively.
pub fn strip_tris(pts: &[[f32; 2]], width: f32, color: Color) -> Vec<FCanvasUVTri> {
    if pts.len() < 2 {
        return Vec::new();
    }
    let half = width.max(1.0) * 0.5;
    let normal = |a: [f32; 2], b: [f32; 2]| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = (dx * dx + dy * dy).sqrt().max(1e-4);
        [-dy / len, dx / len]
    };
    let last = pts.len() - 1;
    let closed = last > 2 && (pts[0][0] - pts[last][0]).abs() < 0.5 && (pts[0][1] - pts[last][1]).abs() < 0.5;
    let sides: Vec<[[f32; 2]; 2]> = (0..=last)
        .map(|i| {
            let before = if i > 0 { normal(pts[i - 1], pts[i]) } else if closed { normal(pts[last - 1], pts[0]) } else { normal(pts[0], pts[1]) };
            let after = if i < last { normal(pts[i], pts[i + 1]) } else if closed { normal(pts[0], pts[1]) } else { before };
            let sum = [before[0] + after[0], before[1] + after[1]];
            let len = (sum[0] * sum[0] + sum[1] * sum[1]).sqrt();
            let mid = if len > 1e-3 { [sum[0] / len, sum[1] / len] } else { before };
            // A sharp turn would throw the mitre far out, so it stops at twice the width.
            let reach = half / (mid[0] * before[0] + mid[1] * before[1]).max(0.5);
            let p = pts[i];
            [[p[0] + mid[0] * reach, p[1] + mid[1] * reach], [p[0] - mid[0] * reach, p[1] - mid[1] * reach]]
        })
        .collect();
    let mut out = Vec::with_capacity(last * 2);
    for w in sides.windows(2) {
        out.push(solid_tri(w[0][0], w[0][1], w[1][1], color));
        out.push(solid_tri(w[0][0], w[1][1], w[1][0], color));
    }
    out
}

/// Crisp downward-pointing chevron/arrow with dark outline anchored at `(tip_x, tip_y)`.
pub fn ping_arrow_tris(
    tip_x: f32,
    tip_y: f32,
    scale: f32,
    fill: Color,
    outline: Color,
) -> Vec<FCanvasUVTri> {
    let s = scale.clamp(0.5, 2.5);
    let mut out = Vec::with_capacity(14);
    // Anchor dot at the exact projected world point.
    out.extend(circle_fan_tris(tip_x, tip_y, 3.6 * s, 8, outline));
    out.extend(circle_fan_tris(tip_x, tip_y, 2.3 * s, 8, fill));

    // Downward chevron arrow sitting just above the anchor dot.
    let base_y = tip_y - 5.0 * s;
    let half_w = 10.5 * s;
    let h = 15.0 * s;
    let notch = 4.5 * s;
    let pad = 2.0 * s;

    let o_tip = [tip_x, base_y + pad];
    let o_left = [tip_x - half_w - pad, base_y - h - pad];
    let o_right = [tip_x + half_w + pad, base_y - h - pad];
    let o_notch = [tip_x, base_y - h + notch - pad * 0.5];
    out.push(solid_tri(o_tip, o_left, o_notch, outline));
    out.push(solid_tri(o_tip, o_notch, o_right, outline));

    let f_tip = [tip_x, base_y];
    let f_left = [tip_x - half_w, base_y - h];
    let f_right = [tip_x + half_w, base_y - h];
    let f_notch = [tip_x, base_y - h + notch];
    out.push(solid_tri(f_tip, f_left, f_notch, fill));
    out.push(solid_tri(f_tip, f_notch, f_right, fill));
    out
}

/// Directional chevron centered at `(cx, cy)` pointing along `angle_rad` (0 = +X right, PI/2 = +Y down).
pub fn chevron_tris(
    cx: f32,
    cy: f32,
    angle_rad: f32,
    size: f32,
    fill: Color,
    outline: Color,
) -> Vec<FCanvasUVTri> {
    let (s, c) = angle_rad.sin_cos();
    let rot = |lx: f32, ly: f32| -> [f32; 2] { [cx + lx * c - ly * s, cy + lx * s + ly * c] };
    let mut out = Vec::with_capacity(4);
    let op = 1.8;
    let otip = rot(size + op, 0.0);
    let oleft = rot(-size * 0.7 - op, -size * 0.72 - op);
    let oright = rot(-size * 0.7 - op, size * 0.72 + op);
    let onotch = rot(-size * 0.28, 0.0);
    out.push(solid_tri(otip, oleft, onotch, outline));
    out.push(solid_tri(otip, onotch, oright, outline));

    let tip = rot(size, 0.0);
    let left = rot(-size * 0.7, -size * 0.72);
    let right = rot(-size * 0.7, size * 0.72);
    let notch = rot(-size * 0.28, 0.0);
    out.push(solid_tri(tip, left, notch, fill));
    out.push(solid_tri(tip, notch, right, fill));
    out
}

pub fn marker_shape_tris(
    cx: f32,
    cy: f32,
    size: f32,
    shape: MarkerShape,
    fill: Color,
    outline: Color,
) -> Vec<FCanvasUVTri> {
    let mut out = Vec::with_capacity(16);
    let s = size.max(3.0);
    let o = s + 1.5;
    match shape {
        MarkerShape::Metal | MarkerShape::Crystal => {
            // Crisp diamond / shard
            let w_scale = if shape == MarkerShape::Crystal { 0.65 } else { 1.0 };
            let diamond = |r: f32, col: Color, dst: &mut Vec<FCanvasUVTri>| {
                let top = [cx, cy - r];
                let right = [cx + r * w_scale, cy];
                let bot = [cx, cy + r];
                let left = [cx - r * w_scale, cy];
                dst.push(solid_tri(top, right, bot, col));
                dst.push(solid_tri(top, bot, left, col));
            };
            diamond(o, outline, &mut out);
            diamond(s, fill, &mut out);
        }
        MarkerShape::Danger | MarkerShape::Cave => {
            // Upward warning / cave triangle
            let tri = |r: f32, col: Color, dst: &mut Vec<FCanvasUVTri>| {
                let a = [cx, cy - r];
                let b = [cx + r * 0.95, cy + r * 0.8];
                let c = [cx - r * 0.95, cy + r * 0.8];
                dst.push(solid_tri(a, b, c, col));
            };
            tri(o, outline, &mut out);
            tri(s, fill, &mut out);
        }
        MarkerShape::Base => {
            // Clean house pentagon
            let house = |r: f32, col: Color, dst: &mut Vec<FCanvasUVTri>| {
                let roof = [cx, cy - r];
                let rl = [cx - r * 0.9, cy - r * 0.1];
                let rr = [cx + r * 0.9, cy - r * 0.1];
                let bl = [cx - r * 0.72, cy + r * 0.85];
                let br = [cx + r * 0.72, cy + r * 0.85];
                dst.push(solid_tri(roof, rr, rl, col));
                dst.push(solid_tri(rl, rr, br, col));
                dst.push(solid_tri(rl, br, bl, col));
            };
            house(o, outline, &mut out);
            house(s, fill, &mut out);
        }
        MarkerShape::Boss => {
            // 4-point star
            let star = |r: f32, col: Color, dst: &mut Vec<FCanvasUVTri>| {
                let ir = r * 0.36;
                for i in 0..4 {
                    let a = (i as f32) * (PI * 0.5);
                    let a_next = a + PI * 0.25;
                    let a_prev = a - PI * 0.25;
                    dst.push(solid_tri(
                        [cx, cy],
                        [cx + a_prev.cos() * ir, cy + a_prev.sin() * ir],
                        [cx + a.cos() * r, cy + a.sin() * r],
                        col,
                    ));
                    dst.push(solid_tri(
                        [cx, cy],
                        [cx + a.cos() * r, cy + a.sin() * r],
                        [cx + a_next.cos() * ir, cy + a_next.sin() * ir],
                        col,
                    ));
                }
            };
            star(o, outline, &mut out);
            star(s, fill, &mut out);
        }
        MarkerShape::Pin | MarkerShape::Tame => {
            out.extend(circle_fan_tris(cx, cy, o, 10, outline));
            out.extend(circle_fan_tris(cx, cy, s, 10, fill));
        }
        MarkerShape::Skull => {
            // Clean minimal vector skull: cranium + jaw + two eye sockets.
            let cranium_y = cy - s * 0.16;
            out.extend(circle_fan_tris(cx, cranium_y, o * 0.88, 12, outline));
            out.extend_from_slice(&quad_tris(
                cx - o * 0.52,
                cy + s * 0.15,
                o * 1.04,
                o * 0.72,
                0.0,
                0.0,
                1.0,
                1.0,
                outline,
            ));
            out.extend(circle_fan_tris(cx, cranium_y, s * 0.86, 12, fill));
            out.extend_from_slice(&quad_tris(
                cx - s * 0.46,
                cy + s * 0.16,
                s * 0.92,
                s * 0.64,
                0.0,
                0.0,
                1.0,
                1.0,
                fill,
            ));
            // Eye sockets in outline color
            out.extend(circle_fan_tris(cx - s * 0.30, cranium_y + s * 0.04, s * 0.22, 8, outline));
            out.extend(circle_fan_tris(cx + s * 0.30, cranium_y + s * 0.04, s * 0.22, 8, outline));
            // Subtle jaw teeth notch
            out.extend_from_slice(&quad_tris(
                cx - s * 0.08,
                cy + s * 0.48,
                s * 0.16,
                s * 0.32,
                0.0,
                0.0,
                1.0,
                1.0,
                outline,
            ));
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FontKind {
    Small,
    Normal,
    #[allow(dead_code)]
    Big,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkerShape {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{palette, parse_hex_color};

    #[test]
    fn uv_tri_keeps_the_96_byte_fcanvas_layout() {
        assert_eq!(std::mem::size_of::<FCanvasUVTri>(), 96);
    }

    #[test]
    fn color_packing_and_hex_parsing() {
        let c = parse_hex_color("#FFB020", 1.0).unwrap();
        assert_eq!(c.to_fcolor_u32(), 0xFF_FF_B0_20);
        assert_eq!(parse_hex_color("ffb020", 0.5).unwrap().to_fcolor_u32() & 0x00FF_FFFF, 0x00FF_B020);
        assert!(parse_hex_color("nothex", 1.0).is_none());
    }

    #[test]
    fn geometry_builders_produce_finite_triangles() {
        let arrow = ping_arrow_tris(500.0, 300.0, 1.0, palette::ACCENT_AMBER, palette::OUTLINE_DARK);
        assert!(arrow.len() >= 10);
        for t in &arrow {
            assert!(t.v0_pos[0].is_finite() && t.v1_pos[1].is_finite() && t.v2_pos[0].is_finite());
        }
        let circ = textured_circle_tris(100.0, 100.0, 90.0, 0.5, 0.5, 0.25, 0.0, 64, palette::TEXT_PRIMARY);
        assert_eq!(circ.len(), 64);
    }
}

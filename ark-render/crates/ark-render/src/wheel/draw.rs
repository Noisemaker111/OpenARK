//! Draws an open wheel into a `DrawList`: ARK's cyan glass ring split into slices, the hovered
//! slice lit, labels (and item icons for ammo) around it, the title and the hovered choice in the
//! middle. Sizes follow the screen height (1080p reference), so it looks the same at any resolution.

use crate::hud::ark_ui::draw_ark_header_centered;
use crate::hud::canvas::{Color, FCanvasUVTri, FontKind, palette, solid_tri};
use crate::hud::draw_cmd::{BlendMode, DrawList, TextAlign, TextStyle, TextureRef};

use super::hold::slice_angle;

/// One slice as shown.
#[derive(Clone, Debug, PartialEq)]
pub struct SliceView {
    pub label: String,
    /// Second line (ammo count, order hint).
    pub sub: String,
    /// `FTexture*` of an item icon, 0 for none.
    pub icon_res: usize,
    /// Highlighted as current (the loaded ammo).
    pub marked: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WheelView {
    pub title: &'static str,
    pub slices: Vec<SliceView>,
    pub hovered: Option<usize>,
    /// Virtual cursor offset from the centre, in pixels.
    pub cursor: [f32; 2],
    /// 0..1 open animation.
    pub alpha: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelLayout {
    pub cx: f32,
    pub cy: f32,
    pub r_inner: f32,
    pub r_outer: f32,
    pub scale: f32,
}

impl WheelLayout {
    /// Centred on screen; 1.0 scale at 1080p, never bigger than the screen allows.
    pub fn for_screen(clip_x: f32, clip_y: f32) -> Self {
        let scale = (clip_y / 1080.0).min(clip_x / 1920.0 * 1.4).clamp(0.45, 3.0);
        Self { cx: clip_x * 0.5, cy: clip_y * 0.5, r_inner: 92.0 * scale, r_outer: 250.0 * scale, scale }
    }

    /// Inside this radius nothing is picked.
    pub fn dead_zone(&self) -> f32 {
        self.r_inner * 0.45
    }

    /// Screen point at `angle` (clockwise from up) and radius `r`.
    pub fn point(&self, angle: f32, r: f32) -> [f32; 2] {
        [self.cx + r * angle.sin(), self.cy - r * angle.cos()]
    }
}

/// Triangles filling the ring between radii `r0..r1` and angles `a0..a1`.
pub fn sector_tris(l: &WheelLayout, a0: f32, a1: f32, r0: f32, r1: f32, color: Color) -> Vec<FCanvasUVTri> {
    let steps = (((a1 - a0).abs() / 0.08).ceil() as usize).clamp(1, 96);
    let mut out = Vec::with_capacity(steps * 2);
    for i in 0..steps {
        let t0 = a0 + (a1 - a0) * i as f32 / steps as f32;
        let t1 = a0 + (a1 - a0) * (i + 1) as f32 / steps as f32;
        let (i0, o0, i1, o1) = (l.point(t0, r0), l.point(t0, r1), l.point(t1, r0), l.point(t1, r1));
        out.push(solid_tri(i0, o0, o1, color));
        out.push(solid_tri(i0, o1, i1, color));
    }
    out
}

pub fn draw_wheel(list: &mut DrawList, v: &WheelView, l: &WheelLayout) {
    let n = v.slices.len();
    if n == 0 {
        return;
    }
    let a = v.alpha.clamp(0.0, 1.0);
    let s = l.scale;
    let tau = std::f32::consts::TAU;
    let span = tau / n as f32;
    let gap = (2.0 * s / l.r_outer).max(0.004);

    // Soft dark halo behind the ring so it reads over bright snow and sky.
    list.draw_fcanvas_tris(
        sector_tris(l, 0.0, tau, l.r_inner - 8.0 * s, l.r_outer + 14.0 * s, Color::hex(0x000D14, 0.42 * a)),
        TextureRef::White,
        BlendMode::Translucent,
    );

    for i in 0..n {
        let mid = slice_angle(i, n);
        let (a0, a1) = (mid - span * 0.5 + gap, mid + span * 0.5 - gap);
        let hovered = v.hovered == Some(i);
        let fill = if hovered {
            palette::ARK_STAT_FILL.with_alpha(0.86 * a)
        } else if v.slices[i].marked {
            palette::ARK_PANEL_GLASS.with_alpha(0.92 * a)
        } else {
            palette::ARK_PANEL_GLASS.with_alpha(0.78 * a)
        };
        list.draw_fcanvas_tris(sector_tris(l, a0, a1, l.r_inner, l.r_outer, fill), TextureRef::White, BlendMode::Translucent);
        // Bevel on the outer edge; the hovered slice gets ARK's ice-cyan highlight rim.
        let (rim, rim_w) = if hovered {
            (palette::ARK_HIGHLIGHT.with_alpha(0.95 * a), 4.0 * s)
        } else if v.slices[i].marked {
            (palette::ARK_HUD_FILL.with_alpha(0.9 * a), 3.0 * s)
        } else {
            (palette::ARK_BEVEL.with_alpha(0.8 * a), 1.5 * s)
        };
        list.draw_fcanvas_tris(sector_tris(l, a0, a1, l.r_outer - rim_w, l.r_outer, rim), TextureRef::White, BlendMode::Translucent);
        list.draw_fcanvas_tris(
            sector_tris(l, a0, a1, l.r_inner, l.r_inner + 1.5 * s, palette::ARK_BEVEL.with_alpha(0.6 * a)),
            TextureRef::White,
            BlendMode::Translucent,
        );
        draw_slice_content(list, &v.slices[i], l, mid, hovered, a);
    }

    // Centre: dark glass disc, title, and the hovered choice in full.
    list.fill_circle(l.cx, l.cy, l.r_inner - 6.0 * s, 48, palette::ARK_INNER_DARK.with_alpha(0.75 * a));
    list.stroke_circle(l.cx, l.cy, l.r_inner - 6.0 * s, 1.5 * s, 48, palette::ARK_RIM.with_alpha(0.9 * a));
    draw_ark_header_centered(list, l.cx, l.cy - 22.0 * s, v.title, 0.62 * s);
    let centre_text = v.hovered.and_then(|i| v.slices.get(i)).map(|sl| sl.label.as_str()).unwrap_or("Move to pick");
    list.draw_styled_text(
        l.cx,
        l.cy + 14.0 * s,
        centre_text,
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.78 * s,
        if v.hovered.is_some() { palette::ARK_UI_TEXT.with_alpha(a) } else { palette::ARK_MUTED_TEXT.with_alpha(a) },
        TextAlign::Center,
        true,
    );

    // Virtual cursor: a small lit dot that shows where the mouse points.
    let [dx, dy] = v.cursor;
    list.fill_circle(l.cx + dx, l.cy + dy, 5.0 * s, 16, palette::ARK_HIGHLIGHT.with_alpha(0.95 * a));
    list.stroke_circle(l.cx + dx, l.cy + dy, 5.0 * s, 1.5 * s, 16, Color::hex(0x000D14, 0.8 * a));
}

fn draw_slice_content(list: &mut DrawList, sl: &SliceView, l: &WheelLayout, mid: f32, hovered: bool, a: f32) {
    let s = l.scale;
    let r_mid = (l.r_inner + l.r_outer) * 0.5;
    let [px, py] = l.point(mid, r_mid);
    let text_col = if hovered { Color::rgba(1.0, 1.0, 1.0, a) } else { palette::ARK_UI_TEXT.with_alpha(0.92 * a) };
    let mut label_y = py;
    if sl.icon_res != 0 {
        let icon = 54.0 * s;
        list.draw_textured_rect(
            px - icon * 0.5,
            py - icon * 0.78,
            icon,
            icon,
            0.5,
            0.5,
            0.5,
            0.5,
            0.0,
            Color::rgba(1.0, 1.0, 1.0, a),
            TextureRef::ItemIcon { key: "wheel_ammo", native_res: sl.icon_res },
        );
        label_y = py + icon * 0.38;
    }
    list.draw_styled_text(px, label_y, &sl.label, TextStyle::UiSemiBold, FontKind::Small, 0.74 * s, text_col, TextAlign::Center, true);
    if !sl.sub.is_empty() {
        let col = if sl.marked { palette::ARK_HIGHLIGHT.with_alpha(a) } else { palette::ARK_MUTED_TEXT.with_alpha(a) };
        list.draw_styled_text(px, label_y + 18.0 * s, &sl.sub, TextStyle::StatValue, FontKind::Small, 0.64 * s, col, TextAlign::Center, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud::draw_cmd::DrawCmd;

    fn view(n: usize, hovered: Option<usize>) -> WheelView {
        WheelView {
            title: "DINO ORDERS",
            slices: (0..n)
                .map(|i| SliceView { label: format!("S{i}"), sub: String::new(), icon_res: 0, marked: false })
                .collect(),
            hovered,
            cursor: [0.0, -120.0],
            alpha: 1.0,
        }
    }

    #[test]
    fn layout_scales_with_resolution_and_stays_centred() {
        let hd = WheelLayout::for_screen(1920.0, 1080.0);
        let uhd = WheelLayout::for_screen(3840.0, 2160.0);
        assert_eq!((hd.cx, hd.cy, hd.scale), (960.0, 540.0, 1.0));
        assert!((uhd.r_outer / hd.r_outer - 2.0).abs() < 1e-4);
        // Ultrawide keeps the 1080p size; a narrow 4:3 window shrinks so the ring fits.
        assert_eq!(WheelLayout::for_screen(2560.0, 1080.0).scale, 1.0);
        let narrow = WheelLayout::for_screen(1024.0, 768.0);
        assert!(narrow.r_outer * 2.0 < 768.0 && narrow.r_outer * 2.0 < 1024.0);
        assert!(hd.dead_zone() > 0.0 && hd.dead_zone() < hd.r_inner);
    }

    #[test]
    fn points_follow_the_clockwise_from_top_convention() {
        let l = WheelLayout::for_screen(1920.0, 1080.0);
        let up = l.point(0.0, 100.0);
        assert!((up[0] - 960.0).abs() < 1e-3 && (up[1] - 440.0).abs() < 1e-3);
        let right = l.point(std::f32::consts::FRAC_PI_2, 100.0);
        assert!((right[0] - 1060.0).abs() < 1e-3 && (right[1] - 540.0).abs() < 1e-3);
    }

    #[test]
    fn every_slice_draws_its_label_and_the_hovered_one_is_lit() {
        let l = WheelLayout::for_screen(1920.0, 1080.0);
        for n in [2, 5, 8] {
            let mut list = DrawList::new(1920.0, 1080.0);
            draw_wheel(&mut list, &view(n, Some(1)), &l);
            let texts: Vec<&str> = list
                .cmds
                .iter()
                .filter_map(|c| match c {
                    DrawCmd::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            for i in 0..n {
                assert!(texts.contains(&format!("S{i}").as_str()), "slice {i} of {n} labelled");
            }
            assert!(texts.contains(&"DINO ORDERS"));
            assert_eq!(texts.iter().filter(|t| **t == "S1").count(), 2, "hovered label repeated in the centre");
        }
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_wheel(&mut list, &view(0, None), &l);
        assert!(list.cmds.is_empty(), "no slices, nothing drawn");
    }

    #[test]
    fn ammo_icons_bind_the_item_texture() {
        let l = WheelLayout::for_screen(1920.0, 1080.0);
        let mut v = view(2, None);
        v.slices[0].icon_res = 0x2000_0000;
        v.slices[0].marked = true;
        v.slices[0].sub = "x40".into();
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_wheel(&mut list, &v, &l);
        let icons = list
            .cmds
            .iter()
            .filter(|c| matches!(c, DrawCmd::TexturedQuad { tex: TextureRef::ItemIcon { native_res: 0x2000_0000, .. }, .. }))
            .count();
        assert_eq!(icons, 1);
    }

    #[test]
    fn sectors_stay_inside_the_ring() {
        let l = WheelLayout::for_screen(1920.0, 1080.0);
        for t in sector_tris(&l, 0.3, 1.1, l.r_inner, l.r_outer, Color::hex(0xFFFFFF, 1.0)) {
            for p in [t.v0_pos, t.v1_pos, t.v2_pos] {
                let r = (p[0] - l.cx).hypot(p[1] - l.cy);
                assert!(r >= l.r_inner - 0.01 && r <= l.r_outer + 0.01);
            }
        }
    }
}

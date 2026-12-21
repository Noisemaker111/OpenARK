//! Draws an open wheel into a `DrawList`: ARK's cyan glass ring split into slices, the hovered
//! slice lit, an ARK icon with a short label on every slice, the title (and the tame's species
//! icon) and the hovered choice in the middle. A two-sided wheel draws a divider and a header per
//! side, and tints the dino side. Sizes follow the screen height (1080p reference), so it looks
//! the same at any resolution.

use crate::color::{Color, palette};
use crate::draw_cmd::{BlendMode, DrawList, TextAlign, TextStyle, TextureRef};
use crate::geom::{FCanvasUVTri, FontKind, solid_tri};
use crate::widgets::draw_ark_header_centered;

use super::hold::Ring;

/// One slice as shown.
#[derive(Clone, Debug, PartialEq)]
pub struct SliceView {
    pub label: String,
    /// Second line (ammo count), empty for none.
    pub sub: String,
    /// The slice's icon: an ARK UI texture (tinted like text) or an item icon (drawn as is).
    pub icon: TextureRef,
    /// Highlighted as current (the loaded ammo).
    pub marked: bool,
    /// Drawn greyed out (ARK reports the command as not usable right now).
    pub disabled: bool,
}

/// Header and tint of a two-sided wheel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sides {
    pub right: &'static str,
    pub left: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WheelView {
    pub title: String,
    pub ring: Ring,
    pub sides: Option<Sides>,
    /// Icon over the title (the aimed tame's species head), `White` for none.
    pub centre_icon: TextureRef,
    pub slices: Vec<SliceView>,
    pub hovered: Option<usize>,
    /// Virtual cursor offset from the centre, in pixels.
    pub cursor: [f32; 2],
    /// 0..1 open animation.
    pub alpha: f32,
}

/// Dino-side slices carry a green cast so the two halves read apart at a glance.
const DINO_SIDE_GLASS: Color = Color::hex(0x0B3A2A, 0.80);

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
    let n = v.slices.len().min(v.ring.count());
    if n == 0 {
        return;
    }
    let a = v.alpha.clamp(0.0, 1.0);
    let s = l.scale;
    let tau = std::f32::consts::TAU;
    let gap = (2.0 * s / l.r_outer).max(0.004);

    // Soft dark halo behind the ring so it reads over bright snow and sky.
    list.draw_fcanvas_tris(
        sector_tris(l, 0.0, tau, l.r_inner - 8.0 * s, l.r_outer + 14.0 * s, Color::hex(0x000D14, 0.42 * a)),
        TextureRef::White,
        BlendMode::Translucent,
    );

    for i in 0..n {
        let (mid, span) = v.ring.slice(i);
        let (a0, a1) = (mid - span * 0.5 + gap, mid + span * 0.5 - gap);
        let hovered = v.hovered == Some(i);
        let sl = &v.slices[i];
        let dino_side = v.sides.is_some() && mid < std::f32::consts::PI;
        let glass = if dino_side { DINO_SIDE_GLASS } else { palette::ARK_PANEL_GLASS };
        let fill = if hovered {
            palette::ARK_STAT_FILL.with_alpha(0.86 * a)
        } else if sl.marked {
            glass.with_alpha(0.92 * a)
        } else {
            glass.with_alpha(0.78 * a)
        };
        list.draw_fcanvas_tris(sector_tris(l, a0, a1, l.r_inner, l.r_outer, fill), TextureRef::White, BlendMode::Translucent);
        // Bevel on the outer edge; the hovered slice gets ARK's ice-cyan highlight rim.
        let (rim, rim_w) = if hovered {
            (palette::ARK_HIGHLIGHT.with_alpha(0.95 * a), 4.0 * s)
        } else if sl.marked {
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
    }

    if let Some(sides) = v.sides {
        draw_sides(list, l, sides, a);
    }

    // Centre: dark glass disc, the tame's icon or the title, and the hovered choice in full.
    list.fill_circle(l.cx, l.cy, l.r_inner - 6.0 * s, 48, palette::ARK_INNER_DARK.with_alpha(0.75 * a));
    list.stroke_circle(l.cx, l.cy, l.r_inner - 6.0 * s, 1.5 * s, 48, palette::ARK_RIM.with_alpha(0.9 * a));
    let title_y = if v.centre_icon != TextureRef::White {
        let icon = 46.0 * s;
        list.draw_textured_rect(
            l.cx - icon * 0.5,
            l.cy - 56.0 * s,
            icon,
            icon,
            0.5,
            0.5,
            0.5,
            0.5,
            0.0,
            palette::ARK_UI_TEXT.with_alpha(a),
            v.centre_icon,
        );
        l.cy - 4.0 * s
    } else {
        l.cy - 22.0 * s
    };
    draw_ark_header_centered(list, l.cx, title_y, &v.title, 0.62 * s);
    let centre_text = v.hovered.and_then(|i| v.slices.get(i)).map(|sl| sl.label.as_str()).unwrap_or("Move to pick");
    list.draw_styled_text(
        l.cx,
        title_y + 36.0 * s,
        centre_text,
        TextStyle::UiSemiBold,
        FontKind::Small,
        0.78 * s,
        if v.hovered.is_some() { palette::ARK_UI_TEXT.with_alpha(a) } else { palette::ARK_MUTED_TEXT.with_alpha(a) },
        TextAlign::Center,
        true,
    );

    // Virtual cursor: a small lit dot that shows where the mouse points. Drawn under the slice
    // icons and labels: a flick rests mid-slice, right where the label is.
    let [dx, dy] = v.cursor;
    list.fill_circle(l.cx + dx, l.cy + dy, 5.0 * s, 16, palette::ARK_HIGHLIGHT.with_alpha(0.95 * a));
    list.stroke_circle(l.cx + dx, l.cy + dy, 5.0 * s, 1.5 * s, 16, Color::hex(0x000D14, 0.8 * a));
    for i in 0..n {
        draw_slice_content(list, &v.slices[i], l, v.ring.slice(i).0, v.hovered == Some(i), a);
    }
}

/// The vertical divider through the ring and a header over each half.
fn draw_sides(list: &mut DrawList, l: &WheelLayout, sides: Sides, a: f32) {
    let s = l.scale;
    for angle in [0.0, std::f32::consts::PI] {
        let [x0, y0] = l.point(angle, l.r_inner - 4.0 * s);
        let [x1, y1] = l.point(angle, l.r_outer + 12.0 * s);
        list.draw_line(x0, y0, x1, y1, 3.0 * s, palette::ARK_HIGHLIGHT.with_alpha(0.85 * a));
    }
    let y = l.cy - l.r_outer - 30.0 * s;
    let dx = l.r_outer * 0.55;
    draw_ark_header_centered(list, l.cx + dx, y, sides.right, 0.58 * s);
    draw_ark_header_centered(list, l.cx - dx, y, sides.left, 0.58 * s);
}

fn draw_slice_content(list: &mut DrawList, sl: &SliceView, l: &WheelLayout, mid: f32, hovered: bool, a: f32) {
    let s = l.scale;
    let r_mid = (l.r_inner + l.r_outer) * 0.5;
    let [px, py] = l.point(mid, r_mid);
    let dim = if sl.disabled { 0.45 } else { 1.0 };
    let text_col = if hovered { Color::rgba(1.0, 1.0, 1.0, a * dim) } else { palette::ARK_UI_TEXT.with_alpha(0.92 * a * dim) };
    let mut label_y = py;
    if sl.icon != TextureRef::White {
        // ARK UI icons are white masks tinted like the text; item icons keep their colours.
        let (icon, tint) = match sl.icon {
            TextureRef::ItemIcon { .. } => (54.0 * s, Color::rgba(1.0, 1.0, 1.0, a * dim)),
            _ => (40.0 * s, text_col),
        };
        list.draw_textured_rect(px - icon * 0.5, py - icon * 0.78, icon, icon, 0.5, 0.5, 0.5, 0.5, 0.0, tint, sl.icon);
        label_y = py + icon * 0.38;
    }
    list.draw_styled_text(px, label_y, &sl.label, TextStyle::UiSemiBold, FontKind::Small, 0.66 * s, text_col, TextAlign::Center, true);
    if !sl.sub.is_empty() {
        let col = if sl.marked { palette::ARK_HIGHLIGHT.with_alpha(a) } else { palette::ARK_MUTED_TEXT.with_alpha(a) };
        list.draw_styled_text(px, label_y + 18.0 * s, &sl.sub, TextStyle::StatValue, FontKind::Small, 0.64 * s, col, TextAlign::Center, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw_cmd::DrawCmd;

    fn view(n: usize, hovered: Option<usize>) -> WheelView {
        WheelView {
            title: "DINO ORDERS".into(),
            ring: Ring::Full(n),
            sides: None,
            centre_icon: TextureRef::White,
            slices: (0..n)
                .map(|i| SliceView {
                    label: format!("S{i}"),
                    sub: String::new(),
                    icon: TextureRef::White,
                    marked: false,
                    disabled: false,
                })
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
        assert!(narrow.r_outer * 2.0 < 768.0, "the ring fits the 768 px height (and so the 1024 px width)");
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
    fn slice_labels_draw_over_the_cursor_dot() {
        let l = WheelLayout::for_screen(1920.0, 1080.0);
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_wheel(&mut list, &view(6, Some(0)), &l);
        // The dot is the last pair of circles before the slice contents; every label follows it.
        let dot = list.cmds.iter().rposition(|c| matches!(c, DrawCmd::Triangle { tris, .. } if tris.len() == 16)).expect("cursor dot");
        let labels: Vec<usize> = list.cmds.iter().enumerate().filter(|(_, c)| matches!(c, DrawCmd::Text { text, .. } if text.starts_with('S'))).map(|(i, _)| i).collect();
        assert_eq!(labels.len(), 7, "6 slice labels + the hovered one repeated in the centre");
        // The centre repeat of the hovered label sits under the dot; the six slice labels over it.
        assert_eq!(labels.iter().filter(|&&i| i > dot).count(), 6, "a slice label is drawn under the cursor dot");
    }

    #[test]
    fn ammo_icons_bind_the_item_texture() {
        let l = WheelLayout::for_screen(1920.0, 1080.0);
        let mut v = view(2, None);
        v.slices[0].icon = TextureRef::ItemIcon { key: "wheel_ammo", native_res: 0x2000_0000 };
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
    fn two_sided_wheel_draws_both_headers_a_divider_and_every_icon() {
        use crate::tex::ArkUiTex;
        let l = WheelLayout::for_screen(1920.0, 1080.0);
        let mut v = view(6, Some(4));
        v.ring = Ring::Halves { right: 4, left: 2 };
        v.sides = Some(Sides { right: "DINOS", left: "YOU" });
        for sl in &mut v.slices {
            sl.icon = TextureRef::ArkUi { tex: ArkUiTex::HubTame, native_res: 0x3000_0000 };
        }
        v.slices[1].disabled = true;
        let mut list = DrawList::new(1920.0, 1080.0);
        draw_wheel(&mut list, &v, &l);
        let texts: Vec<&str> = list
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(texts.contains(&"DINOS") && texts.contains(&"YOU"), "both side headers: {texts:?}");
        let icons = list
            .cmds
            .iter()
            .filter(|c| matches!(c, DrawCmd::TexturedQuad { tex: TextureRef::ArkUi { tex: ArkUiTex::HubTame, .. }, .. }))
            .count();
        assert_eq!(icons, 6, "an icon on every slice");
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

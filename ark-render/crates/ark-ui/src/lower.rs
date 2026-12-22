//! Lowers a `DrawList` into what actually reaches the screen: runs of textured triangles batched
//! by (texture, blend), and text draws in between. The game hands each `Tris` run to
//! `FCanvasTriangleItem::Draw` and each `Text` to `UCanvas::DrawText`; the preview rasterizes the
//! same runs. One function, so a preview PNG shows the triangles the game submits.

use crate::color::Color;
use crate::draw_cmd::{BlendMode, DrawCmd, DrawList, TextAlign, TextStyle, TextureRef, beam_to_fcanvas_tris, nine_slice_tris};
use crate::geom::{FCanvasUVTri, FontKind, quad_tris, rotated_textured_quad_tris, segment_tris, textured_circle_tris};
use crate::tex::ArkUiTex;

/// One draw the renderer issues, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Lowered<'a> {
    /// Consecutive triangles sharing a texture and blend mode (one `FCanvasTriangleItem`).
    Tris { tex: TextureRef, blend: BlendMode, tris: Vec<FCanvasUVTri> },
    /// One text draw (`UCanvas::DrawText` / `DrawTextCentered`).
    Text {
        x: f32,
        y: f32,
        text: &'a str,
        font: FontKind,
        style: TextStyle,
        scale: f32,
        color: Color,
        align: TextAlign,
        center_y: bool,
        /// Off for dark ink on parchment, where a drop shadow turns to mud.
        shadow: bool,
    },
}

/// Lowers `list` in order. `bound(tex)` says whether a texture can be drawn: the game passes
/// "has a live `FTexture*`", the preview "has its decoded PNG". Unbound textured quads are
/// skipped and unbound panel frames fall back to their flat ARK colours, as in the game.
pub fn lower<'a>(list: &'a DrawList, bound: impl Fn(TextureRef) -> bool) -> Vec<Lowered<'a>> {
    let mut out: Vec<Lowered<'a>> = Vec::new();
    let push = |out: &mut Vec<Lowered<'a>>, tex: TextureRef, blend: BlendMode, src: &[FCanvasUVTri]| {
        if src.is_empty() {
            return;
        }
        if let Some(Lowered::Tris { tex: t, blend: b, tris }) = out.last_mut()
            && *t == tex
            && *b == blend
        {
            tris.extend_from_slice(src);
            return;
        }
        out.push(Lowered::Tris { tex, blend, tris: src.to_vec() });
    };

    for cmd in &list.cmds {
        match cmd {
            DrawCmd::Rect { x, y, w, h, color, blend } => {
                let q = quad_tris(*x, *y, *w, *h, 0.0, 0.0, 1.0, 1.0, *color);
                push(&mut out, TextureRef::White, *blend, &q);
            }
            DrawCmd::Line { x0, y0, x1, y1, thickness, color, blend } => {
                let s = segment_tris([*x0, *y0], [*x1, *y1], *thickness, *color);
                push(&mut out, TextureRef::White, *blend, &s);
            }
            DrawCmd::Triangle { tex, blend, tris } => {
                // A missing icon must vanish here too, not fill its shape with solid tint.
                if tex.ark_tex().is_some() && !bound(*tex) {
                    continue;
                }
                let tmp: Vec<FCanvasUVTri> = tris
                    .iter()
                    .map(|t| FCanvasUVTri {
                        v0_pos: [t[0].x, t[0].y],
                        v0_uv: [t[0].u, t[0].v],
                        v0_color: t[0].color.to_linear(),
                        v1_pos: [t[1].x, t[1].y],
                        v1_uv: [t[1].u, t[1].v],
                        v1_color: t[1].color.to_linear(),
                        v2_pos: [t[2].x, t[2].y],
                        v2_uv: [t[2].u, t[2].v],
                        v2_color: t[2].color.to_linear(),
                    })
                    .collect();
                push(&mut out, *tex, *blend, &tmp);
            }
            DrawCmd::TexturedQuad { x, y, w, h, u_center, v_center, uv_half_w, uv_half_h, rot_rad, circular, tint, tex, blend } => {
                if !bound(*tex) {
                    continue;
                }
                if *circular {
                    let r = (*w).min(*h) * 0.5;
                    let tris = textured_circle_tris(
                        *x + *w * 0.5,
                        *y + *h * 0.5,
                        r,
                        *u_center,
                        *v_center,
                        (*uv_half_w).min(*uv_half_h),
                        *rot_rad,
                        64,
                        *tint,
                    );
                    push(&mut out, *tex, *blend, &tris);
                } else {
                    let q = rotated_textured_quad_tris(*x, *y, *w, *h, *u_center, *v_center, *uv_half_w, *uv_half_h, *rot_rad, *tint);
                    push(&mut out, *tex, *blend, &q);
                }
            }
            DrawCmd::Beam { base_x, base_y, top_x, top_y, base_half_w, top_half_w, color, core_alpha, glow_alpha, blend } => {
                let tris = beam_to_fcanvas_tris(*base_x, *base_y, *top_x, *top_y, *base_half_w, *top_half_w, *color, *core_alpha, *glow_alpha);
                push(&mut out, TextureRef::White, *blend, &tris);
            }
            DrawCmd::NineSlice { x, y, w, h, border_px, tint, tex, blend } => {
                if bound(*tex) {
                    let uv_b = tex.ark_tex().map_or(0.25, ArkUiTex::uv_border);
                    let tris = nine_slice_tris(*x, *y, *w, *h, *border_px, uv_b, *tint);
                    push(&mut out, *tex, *blend, &tris);
                } else if let Some(ark_tex) = tex.ark_tex().filter(|t| t.is_panel_frame()) {
                    // Exact decoded ARK color fallback ONLY for panel/button/slot frames —
                    // non-panel icons NEVER draw a solid blue/teal square box!
                    let (fill, border) = ark_tex.fallback_colors();
                    let fcol = fill.with_alpha((fill.a * tint.a).clamp(0.0, 1.0));
                    if fcol.a > 0.005 {
                        let q = quad_tris(*x, *y, *w, *h, 0.0, 0.0, 1.0, 1.0, fcol);
                        push(&mut out, TextureRef::White, *blend, &q);
                    }
                    let bcol = border.with_alpha((border.a * tint.a).clamp(0.0, 1.0));
                    if bcol.a > 0.005 {
                        let t = 1.5f32;
                        let ih = (*h - 2.0 * t).max(0.0);
                        for (qx, qy, qw, qh) in [(*x, *y, *w, t), (*x, *y + *h - t, *w, t), (*x, *y + t, t, ih), (*x + *w - t, *y + t, t, ih)] {
                            let q = quad_tris(qx, qy, qw, qh, 0.0, 0.0, 1.0, 1.0, bcol);
                            push(&mut out, TextureRef::White, *blend, &q);
                        }
                    }
                }
            }
            DrawCmd::Text { x, y, text, font, style, scale, color, align, center_y, shadow } => {
                out.push(Lowered::Text {
                    x: *x,
                    y: *y,
                    text,
                    font: *font,
                    style: *style,
                    scale: *scale,
                    color: *color,
                    align: *align,
                    center_y: *center_y,
                    shadow: *shadow,
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::palette;

    #[test]
    fn batches_by_texture_and_blend_and_splits_on_text() {
        let mut list = DrawList::new(1920.0, 1080.0);
        list.fill_rect(0.0, 0.0, 10.0, 10.0, palette::BG_PANEL);
        list.fill_rect(20.0, 0.0, 10.0, 10.0, palette::BG_PANEL);
        list.draw_text(0.0, 0.0, "hi", FontKind::Small, 1.0, palette::TEXT_PRIMARY);
        list.fill_rect(40.0, 0.0, 10.0, 10.0, palette::BG_PANEL);
        list.fill_rect_blend(60.0, 0.0, 10.0, 10.0, palette::BG_PANEL, BlendMode::Additive);
        let out = lower(&list, |_| false);
        assert_eq!(out.len(), 4);
        assert!(matches!(&out[0], Lowered::Tris { tris, .. } if tris.len() == 4));
        assert!(matches!(&out[1], Lowered::Text { text: "hi", .. }));
        assert!(matches!(&out[3], Lowered::Tris { blend: BlendMode::Additive, .. }));
    }

    #[test]
    fn unbound_panel_frame_falls_back_to_flat_colours_and_unbound_icons_vanish() {
        let mut list = DrawList::new(1920.0, 1080.0);
        list.draw_nine_slice(0.0, 0.0, 100.0, 50.0, 4.0, Color::rgba(1.0, 1.0, 1.0, 1.0), crate::tex::tex_ref(ArkUiTex::BorderBg));
        list.draw_ui_icon(0.0, 0.0, 16.0, 16.0, palette::ACCENT, ArkUiTex::StatHealth);
        let v = |x, y| crate::draw_cmd::TriVert::new(x, y, 0.0, 0.0, palette::ACCENT);
        list.cmds.push(DrawCmd::Triangle {
            tex: crate::tex::tex_ref(ArkUiTex::StatHealth),
            blend: BlendMode::Translucent,
            tris: vec![[v(0.0, 0.0), v(8.0, 0.0), v(0.0, 8.0)]],
        });
        let unbound = lower(&list, |_| false);
        assert!(matches!(&unbound[..], [Lowered::Tris { tex: TextureRef::White, tris, .. }] if tris.len() == 10));
        let bound = lower(&list, |_| true);
        assert_eq!(bound.iter().map(|l| matches!(l, Lowered::Tris { tex: TextureRef::ArkUi { .. }, .. }) as usize).sum::<usize>(), 2);
    }
}

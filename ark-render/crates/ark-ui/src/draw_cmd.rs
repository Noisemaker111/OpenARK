//! Pure platform-independent `DrawCmd` intermediate representation and `DrawList` builder,
//! lowered identically by the game's UE4 `FCanvas` and the offline PNG preview (`lower`).

use crate::color::Color;
use crate::geom::{
    FCanvasUVTri, FontKind, MarkerShape, chevron_tris, circle_fan_tris, circle_ring_tris,
    marker_shape_tris, ping_arrow_tris, polyline_tris, quad_tris,
};
use crate::tex::{ArkUiTex, tex_ref};
use serde::{Deserialize, Deserializer, Serialize};

/// Explicit blend state matching UE4 `ESimpleElementBlendMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BlendMode {
    /// `SE_BLEND_Opaque` (0)
    #[allow(dead_code)]
    Opaque,
    /// `SE_BLEND_Translucent` (2)
    Translucent,
    /// `SE_BLEND_Additive` (3)
    Additive,
    /// `SE_BLEND_Modulate` (4): multiplies what is under it, as ink and wash do on paper.
    /// @derived ShooterGame.pdb SetBlendState (0x029dbee0) case 4, `TStaticBlendState<7,0,8,0,...>`
    /// (`DestColor`, `Zero`); vertex alpha is ignored.
    Multiply,
}

impl BlendMode {
    #[inline]
    pub const fn to_ue4(self) -> u32 {
        match self {
            Self::Opaque => 0,
            Self::Translucent => 2,
            Self::Additive => 3,
            Self::Multiply => 4,
        }
    }

}

/// Semantic ARK typography role mapping to official cooked `UFont` assets
/// (`GoBoldRegular30`, `OpenSansSemiBold30-em34`, `OpenSansRegular30-em34`) with clean fallback to `AShooterHUD`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TextStyle {
    /// Condensed uppercase panel & dialog headers (`GoBoldRegular30`).
    HeaderGoBold,
    /// Buttons, tab headers, item names, stat labels (`OpenSansSemiBold30-em34`).
    UiSemiBold,
    /// Borderless shadowed HUD telemetry, world labels, body copy (`OpenSansRegular30-em34`).
    HudShadowed,
    /// Crisp numeric stat readouts (`OpenSansSemiBold30-em34` tabular numerals).
    StatValue,
}

impl TextStyle {
    #[inline]
    pub const fn cache_idx(self) -> u8 {
        match self {
            Self::HeaderGoBold => 0,
            Self::UiSemiBold => 1,
            Self::HudShadowed => 2,
            Self::StatValue => 3,
        }
    }

    /// Relative font scale adjustment when drawing 30pt cooked ARK `UFont`s vs `AShooterHUD` fonts.
    #[inline]
    pub const fn ue4_font_scalar(self) -> f32 {
        match self {
            Self::HeaderGoBold => 0.78,
            Self::UiSemiBold => 0.56,
            Self::HudShadowed => 0.54,
            Self::StatValue => 0.55,
        }
    }
}

/// Logical texture binding carried by `DrawCmd` so UE4 binds real `FTexture*` while the preview binds decoded ARK PNGs.
/// `native_res` is the game's handle (0 offline); a dump keeps it, so non-zero means the game had it loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TextureRef {
    White,
    MapTile { native_res: usize },
    InspectRenderTarget { native_res: usize },
    ArkUi { tex: ArkUiTex, native_res: usize },
    #[allow(dead_code)]
    DeathSkull { native_res: usize },
    ItemIcon {
        #[serde(deserialize_with = "leaked_str")]
        key: StaticStr,
        native_res: usize,
    },
}

/// Spelled so serde's derive does not borrow it from the input (it would for a literal `&str`,
/// tying every `DrawCmd` to `'de: 'static`); `leaked_str` gives it its own copy.
type StaticStr = &'static str;

/// An item icon's cache key read back from a dump (`openark mod ui --dump`, a short-lived process).
fn leaked_str<'de, D: Deserializer<'de>>(d: D) -> Result<StaticStr, D::Error> {
    Ok(Box::leak(String::deserialize(d)?.into_boxed_str()))
}

impl TextureRef {
    /// The game's `FTexture*` handle as a plain number (0 for `White`, offline, or not loaded).
    /// The payload validates it before drawing (`hud::canvas::texture_ptr`).
    #[inline]
    pub const fn native_res(self) -> usize {
        match self {
            Self::White => 0,
            Self::MapTile { native_res }
            | Self::InspectRenderTarget { native_res }
            | Self::ArkUi { native_res, .. }
            | Self::DeathSkull { native_res }
            | Self::ItemIcon { native_res, .. } => native_res,
        }
    }

    #[inline]
    pub const fn ark_tex(self) -> Option<ArkUiTex> {
        match self {
            Self::ArkUi { tex, .. } => Some(tex),
            Self::DeathSkull { .. } => Some(ArkUiTex::SkullIcon),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TriVert {
    pub x: f32,
    pub y: f32,
    pub u: f32,
    pub v: f32,
    pub color: Color,
}

impl TriVert {
    #[inline]
    pub const fn new(x: f32, y: f32, u: f32, v: f32, color: Color) -> Self {
        Self { x, y, u, v, color }
    }
}

/// Single render primitive emitted by every HUD, map, ping, ESP, modal, and inspect renderer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DrawCmd {
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: Color,
        blend: BlendMode,
    },
    Line {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        color: Color,
        blend: BlendMode,
    },
    Triangle {
        tex: TextureRef,
        blend: BlendMode,
        tris: Vec<[TriVert; 3]>,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        font: FontKind,
        style: TextStyle,
        scale: f32,
        color: Color,
        align: TextAlign,
        center_y: bool,
        shadow: bool,
    },
    NineSlice {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        border_px: f32,
        tint: Color,
        tex: TextureRef,
        blend: BlendMode,
    },
    TexturedQuad {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        u_center: f32,
        v_center: f32,
        uv_half_w: f32,
        uv_half_h: f32,
        rot_rad: f32,
        circular: bool,
        tint: Color,
        tex: TextureRef,
        blend: BlendMode,
    },
    Beam {
        base_x: f32,
        base_y: f32,
        top_x: f32,
        top_y: f32,
        base_half_w: f32,
        top_half_w: f32,
        color: Color,
        core_alpha: f32,
        glow_alpha: f32,
        blend: BlendMode,
    },
}

/// Ordered command buffer lowered (`crate::lower`) to UE4 `FCanvasTriangleItem` + `FCanvas::DrawItem` or a preview PNG.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DrawList {
    pub clip_x: f32,
    pub clip_y: f32,
    pub cmds: Vec<DrawCmd>,
}

impl DrawList {
    pub fn new(clip_x: f32, clip_y: f32) -> Self {
        Self { clip_x, clip_y, cmds: Vec::with_capacity(256) }
    }

    /// Multiplies the opacity of every command from index `start` on by `alpha` (a whole widget fading in or out).
    pub fn fade_from(&mut self, start: usize, alpha: f32) {
        let a = alpha.clamp(0.0, 1.0);
        let fade = |c: &mut Color| c.a *= a;
        for cmd in self.cmds.iter_mut().skip(start) {
            match cmd {
                DrawCmd::Rect { color, .. } | DrawCmd::Line { color, .. } | DrawCmd::Text { color, .. } => fade(color),
                DrawCmd::NineSlice { tint, .. } | DrawCmd::TexturedQuad { tint, .. } => fade(tint),
                DrawCmd::Triangle { tris, .. } => tris.iter_mut().flatten().for_each(|v| fade(&mut v.color)),
                DrawCmd::Beam { color, .. } => fade(color),
            }
        }
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color) {
        self.fill_rect_blend(x, y, w, h, color, BlendMode::Translucent);
    }

    pub fn fill_rect_blend(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color, blend: BlendMode) {
        if w <= 0.0 || h <= 0.0 || color.a <= 0.001 {
            return;
        }
        self.cmds.push(DrawCmd::Rect { x, y, w, h, color, blend });
    }

    pub fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32, thickness: f32, color: Color) {
        let t = thickness.max(1.0);
        if w <= 0.0 || h <= 0.0 || color.a <= 0.001 {
            return;
        }
        self.fill_rect(x, y, w, t, color);
        self.fill_rect(x, y + h - t, w, t, color);
        let ih = (h - 2.0 * t).max(0.0);
        if ih > 0.0 {
            self.fill_rect(x, y + t, t, ih, color);
            self.fill_rect(x + w - t, y + t, t, ih, color);
        }
    }

    pub fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, color: Color) {
        self.draw_line_blend(x0, y0, x1, y1, thickness, color, BlendMode::Translucent);
    }

    pub fn draw_line_blend(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        color: Color,
        blend: BlendMode,
    ) {
        if color.a <= 0.001 {
            return;
        }
        self.cmds.push(DrawCmd::Line { x0, y0, x1, y1, thickness: thickness.max(1.0), color, blend });
    }

    pub fn draw_fcanvas_tris(&mut self, tris: Vec<FCanvasUVTri>, tex: TextureRef, blend: BlendMode) {
        if tris.is_empty() {
            return;
        }
        let converted = tris
            .into_iter()
            .map(|t| {
                [
                    TriVert::new(
                        t.v0_pos[0],
                        t.v0_pos[1],
                        t.v0_uv[0],
                        t.v0_uv[1],
                        Color::rgba(t.v0_color[0], t.v0_color[1], t.v0_color[2], t.v0_color[3]),
                    ),
                    TriVert::new(
                        t.v1_pos[0],
                        t.v1_pos[1],
                        t.v1_uv[0],
                        t.v1_uv[1],
                        Color::rgba(t.v1_color[0], t.v1_color[1], t.v1_color[2], t.v1_color[3]),
                    ),
                    TriVert::new(
                        t.v2_pos[0],
                        t.v2_pos[1],
                        t.v2_uv[0],
                        t.v2_uv[1],
                        Color::rgba(t.v2_color[0], t.v2_color[1], t.v2_color[2], t.v2_color[3]),
                    ),
                ]
            })
            .collect();
        self.cmds.push(DrawCmd::Triangle { tex, blend, tris: converted });
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, segments: usize, color: Color) {
        if r <= 0.0 || color.a <= 0.001 {
            return;
        }
        let tris = circle_fan_tris(cx, cy, r, segments, color);
        self.draw_fcanvas_tris(tris, TextureRef::White, BlendMode::Translucent);
    }

    pub fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, thickness: f32, segments: usize, color: Color) {
        if r <= 0.0 || color.a <= 0.001 {
            return;
        }
        let tris = circle_ring_tris(cx, cy, (r - thickness * 0.5).max(0.5), r + thickness * 0.5, segments, color);
        self.draw_fcanvas_tris(tris, TextureRef::White, BlendMode::Translucent);
    }

    pub fn draw_polyline(&mut self, pts: &[[f32; 2]], width: f32, color: Color) {
        if pts.len() < 2 || color.a <= 0.001 {
            return;
        }
        let tris = polyline_tris(pts, width, color);
        self.draw_fcanvas_tris(tris, TextureRef::White, BlendMode::Translucent);
    }

    pub fn draw_ping_arrow(&mut self, tip_x: f32, tip_y: f32, scale: f32, fill: Color, outline: Color) {
        let tris = ping_arrow_tris(tip_x, tip_y, scale, fill, outline);
        self.draw_fcanvas_tris(tris, TextureRef::White, BlendMode::Translucent);
    }

    pub fn draw_chevron(&mut self, cx: f32, cy: f32, angle_rad: f32, size: f32, fill: Color, outline: Color) {
        let tris = chevron_tris(cx, cy, angle_rad, size, fill, outline);
        self.draw_fcanvas_tris(tris, TextureRef::White, BlendMode::Translucent);
    }

    pub fn draw_marker_shape(&mut self, cx: f32, cy: f32, size: f32, shape: MarkerShape, fill: Color, outline: Color) {
        let tris = marker_shape_tris(cx, cy, size, shape, fill, outline);
        self.draw_fcanvas_tris(tris, TextureRef::White, BlendMode::Translucent);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_beam(
        &mut self,
        base_x: f32,
        base_y: f32,
        top_x: f32,
        top_y: f32,
        base_half_w: f32,
        top_half_w: f32,
        color: Color,
        core_alpha: f32,
        glow_alpha: f32,
    ) {
        if glow_alpha <= 0.001 && core_alpha <= 0.001 {
            return;
        }
        self.cmds.push(DrawCmd::Beam {
            base_x,
            base_y,
            top_x,
            top_y,
            base_half_w,
            top_half_w,
            color,
            core_alpha,
            glow_alpha,
            blend: BlendMode::Additive,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_textured_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        u_center: f32,
        v_center: f32,
        uv_half_w: f32,
        uv_half_h: f32,
        rot_rad: f32,
        tint: Color,
        tex: TextureRef,
    ) {
        self.cmds.push(DrawCmd::TexturedQuad {
            x,
            y,
            w,
            h,
            u_center,
            v_center,
            uv_half_w,
            uv_half_h,
            rot_rad,
            circular: false,
            tint,
            tex,
            blend: BlendMode::Translucent,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_textured_circle(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        u_center: f32,
        v_center: f32,
        uv_radius: f32,
        rot_rad: f32,
        tint: Color,
        tex: TextureRef,
    ) {
        self.cmds.push(DrawCmd::TexturedQuad {
            x: cx - r,
            y: cy - r,
            w: r * 2.0,
            h: r * 2.0,
            u_center,
            v_center,
            uv_half_w: uv_radius,
            uv_half_h: uv_radius,
            rot_rad,
            circular: true,
            tint,
            tex,
            blend: BlendMode::Translucent,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_nine_slice(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        border_px: f32,
        tint: Color,
        tex: TextureRef,
    ) {
        self.draw_nine_slice_blend(x, y, w, h, border_px, tint, tex, BlendMode::Translucent);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_nine_slice_blend(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        border_px: f32,
        tint: Color,
        tex: TextureRef,
        blend: BlendMode,
    ) {
        if w <= 0.0 || h <= 0.0 || tint.a <= 0.001 {
            return;
        }
        self.cmds.push(DrawCmd::NineSlice {
            x,
            y,
            w,
            h,
            border_px: border_px.max(1.0),
            tint,
            tex,
            blend,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_ui_icon(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        tint: Color,
        tex: ArkUiTex,
    ) {
        self.draw_ui_icon_blend(x, y, w, h, tint, tex, BlendMode::Translucent);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_ui_icon_blend(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        tint: Color,
        tex: ArkUiTex,
        blend: BlendMode,
    ) {
        if w <= 0.0 || h <= 0.0 || tint.a <= 0.001 {
            return;
        }
        self.cmds.push(DrawCmd::TexturedQuad {
            x,
            y,
            w,
            h,
            u_center: 0.5,
            v_center: 0.5,
            uv_half_w: 0.5,
            uv_half_h: 0.5,
            rot_rad: 0.0,
            circular: false,
            tint,
            tex: tex_ref(tex),
            blend,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_styled_text(
        &mut self,
        x: f32,
        y: f32,
        text: &str,
        style: TextStyle,
        font: FontKind,
        scale: f32,
        color: Color,
        align: TextAlign,
        center_y: bool,
    ) {
        if text.is_empty() || color.a <= 0.001 {
            return;
        }
        self.cmds.push(DrawCmd::Text {
            x,
            y,
            text: text.to_string(),
            font,
            style,
            scale,
            color,
            align,
            center_y,
            shadow: true,
        });
    }

    pub fn draw_text(&mut self, x: f32, y: f32, text: &str, font: FontKind, scale: f32, color: Color) {
        if text.is_empty() || color.a <= 0.001 {
            return;
        }
        self.cmds.push(DrawCmd::Text {
            x,
            y,
            text: text.to_string(),
            font,
            style: TextStyle::HudShadowed,
            scale,
            color,
            align: TextAlign::Left,
            center_y: false,
            shadow: true,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_centered(
        &mut self,
        cx: f32,
        cy: f32,
        text: &str,
        font: FontKind,
        scale: f32,
        color: Color,
        center_x: bool,
        center_y: bool,
    ) {
        if text.is_empty() || color.a <= 0.001 {
            return;
        }
        self.cmds.push(DrawCmd::Text {
            x: cx,
            y: cy,
            text: text.to_string(),
            font,
            style: TextStyle::UiSemiBold,
            scale,
            color,
            align: if center_x { TextAlign::Center } else { TextAlign::Left },
            center_y,
            shadow: true,
        });
    }

    #[allow(dead_code)]
    pub fn draw_text_right(&mut self, right_x: f32, y: f32, text: &str, font: FontKind, scale: f32, color: Color) {
        if text.is_empty() || color.a <= 0.001 {
            return;
        }
        self.cmds.push(DrawCmd::Text {
            x: right_x,
            y,
            text: text.to_string(),
            font,
            style: TextStyle::StatValue,
            scale,
            color,
            align: TextAlign::Right,
            center_y: false,
            shadow: true,
        });
    }

    /// Deterministic offline text bounds estimate matching UE4 Small/Normal/Big HUD fonts.
    pub fn measure_text(&self, text: &str, font: FontKind, scale: f32) -> (f32, f32) {
        estimate_text_size(text, font, scale)
    }
}

/// Pure text dimension estimate used when laying out backgrounds in `DrawList` (game and preview identical).
pub fn estimate_text_size(text: &str, font: FontKind, scale: f32) -> (f32, f32) {
    if text.is_empty() {
        return (0.0, 0.0);
    }
    let (char_w, line_h) = match font {
        FontKind::Small => (7.2, 14.0),
        FontKind::Normal => (8.4, 17.0),
        FontKind::Big => (11.2, 22.0),
    };
    (text.chars().count() as f32 * char_w * scale, line_h * scale)
}

/// Lowers a `DrawCmd::NineSlice` into 9 textured quads (18 triangles) with unstretched corners
/// so ARK's 9x9 / 16x16 bevel textures (`BorderBg`, `BaseBorderNormal`, `StatsButtonNormal`) stay razor sharp at any size.
pub fn nine_slice_tris(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    border_px: f32,
    uv_border: f32,
    tint: Color,
) -> Vec<FCanvasUVTri> {
    if w <= 0.0 || h <= 0.0 {
        return Vec::new();
    }
    let bx = border_px.clamp(0.0, w * 0.45);
    let by = border_px.clamp(0.0, h * 0.45);
    let ub = uv_border.clamp(0.02, 0.48);

    let xs = [x, x + bx, x + w - bx, x + w];
    let ys = [y, y + by, y + h - by, y + h];
    let us = [0.0, ub, 1.0 - ub, 1.0];
    let vs = [0.0, ub, 1.0 - ub, 1.0];

    let mut out = Vec::with_capacity(18);
    for row in 0..3 {
        let qh = ys[row + 1] - ys[row];
        if qh <= 0.001 {
            continue;
        }
        for col in 0..3 {
            let qw = xs[col + 1] - xs[col];
            if qw <= 0.001 {
                continue;
            }
            out.extend_from_slice(&quad_tris(
                xs[col],
                ys[row],
                qw,
                qh,
                us[col],
                vs[row],
                us[col + 1],
                vs[row + 1],
                tint,
            ));
        }
    }
    out
}

/// Number of vertical fade segments for `beam_to_fcanvas_tris` so the spire dissolves cleanly to 0 alpha.
pub const BEAM_VERTICAL_BANDS: usize = 8;
/// Outer aura width multiplier applied to `base_half_w`/`top_half_w` (keeps wisp hairline & restrained).
pub const BEAM_OUTER_WIDTH_MULT: f32 = 1.15;
/// Inner filament core width multiplier applied to `base_half_w`/`top_half_w`.
pub const BEAM_CORE_WIDTH_MULT: f32 = 0.30;

/// Lowers a `DrawCmd::Beam` into a restrained, multi-segment 2-pass atmospheric light wisp
/// (narrow soft outer aura + razor-thin tapered filament core) dissolving cleanly to 0 alpha at the top.
#[allow(clippy::too_many_arguments)]
pub fn beam_to_fcanvas_tris(
    base_x: f32,
    base_y: f32,
    top_x: f32,
    top_y: f32,
    base_half_w: f32,
    top_half_w: f32,
    color: Color,
    core_alpha: f32,
    glow_alpha: f32,
) -> Vec<FCanvasUVTri> {
    let dx = top_x - base_x;
    let dy = top_y - base_y;
    let len = (dx * dx + dy * dy).sqrt();
    if !len.is_finite() || len < 2.0 {
        return Vec::new();
    }
    // Perpendicular unit vector across the beam width.
    let nx = -dy / len;
    let ny = dx / len;

    let bands = BEAM_VERTICAL_BANDS;
    let mut out = Vec::with_capacity(bands * 8);
    let make_tri = |p0: [f32; 2], c0: Color, p1: [f32; 2], c1: Color, p2: [f32; 2], c2: Color| FCanvasUVTri {
        v0_pos: p0,
        v0_uv: [0.0, 0.0],
        v0_color: c0.to_linear(),
        v1_pos: p1,
        v1_uv: [0.0, 0.0],
        v1_color: c1.to_linear(),
        v2_pos: p2,
        v2_uv: [0.0, 0.0],
        v2_color: c2.to_linear(),
    };

    let mut push_ribbon = |width_mult: f32, peak_alpha: f32, falloff_pow: f32, base_col: Color| {
        if peak_alpha <= 0.001 {
            return;
        }
        let edge_col = base_col.with_alpha(0.0);
        for i in 0..bands {
            let t0 = i as f32 / bands as f32;
            let t1 = (i + 1) as f32 / bands as f32;
            // Smooth atmospheric vertical dissolve reaching exact 0 alpha at the spire tip (t = 1).
            let a0 = peak_alpha * (1.0 - t0).powf(falloff_pow);
            let a1 = if i + 1 == bands { 0.0 } else { peak_alpha * (1.0 - t1).powf(falloff_pow) };
            let hw0 = (base_half_w + (top_half_w - base_half_w) * t0) * width_mult;
            let hw1 = (base_half_w + (top_half_w - base_half_w) * t1) * width_mult;

            let c0 = [base_x + dx * t0, base_y + dy * t0];
            let c1 = [base_x + dx * t1, base_y + dy * t1];
            let l0 = [c0[0] - nx * hw0, c0[1] - ny * hw0];
            let r0 = [c0[0] + nx * hw0, c0[1] + ny * hw0];
            let l1 = [c1[0] - nx * hw1, c1[1] - ny * hw1];
            let r1 = [c1[0] + nx * hw1, c1[1] + ny * hw1];

            let col0 = base_col.with_alpha(a0);
            let col1 = base_col.with_alpha(a1);

            // Left half: edge (0 alpha) -> center spine (peak alpha)
            out.push(make_tri(l0, edge_col, c0, col0, c1, col1));
            out.push(make_tri(l0, edge_col, c1, col1, l1, edge_col));
            // Right half: center spine (peak alpha) -> edge (0 alpha)
            out.push(make_tri(c0, col0, r0, edge_col, r1, edge_col));
            out.push(make_tri(c0, col0, r1, edge_col, c1, col1));
        }
    };

    // Pass 1: Narrow, low-opacity atmospheric outer aura.
    push_ribbon(BEAM_OUTER_WIDTH_MULT, glow_alpha, 2.15, color);
    // Pass 2: Subtle warm-tinted hairline filament core.
    let core_col = Color::rgba(
        (color.r * 0.68 + 0.28).min(1.0),
        (color.g * 0.68 + 0.28).min(1.0),
        (color.b * 0.68 + 0.26).min(1.0),
        1.0,
    );
    push_ribbon(BEAM_CORE_WIDTH_MULT, core_alpha, 1.85, core_col);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::palette;

    #[test]
    fn blend_mode_matches_ue4_simple_element_enum() {
        assert_eq!(BlendMode::Opaque.to_ue4(), 0);
        assert_eq!(BlendMode::Translucent.to_ue4(), 2);
        assert_eq!(BlendMode::Additive.to_ue4(), 3);
    }

    #[test]
    fn draw_list_records_commands_and_beam_lowers_to_restrained_atmospheric_tris() {
        let mut list = DrawList::new(1920.0, 1080.0);
        list.fill_rect(10.0, 20.0, 100.0, 40.0, palette::BG_SURFACE);
        list.draw_beam(960.0, 720.0, 960.0, 320.0, 2.6, 0.55, Color::hex(0xD88A7E, 1.0), 0.38, 0.17);
        list.draw_text_centered(60.0, 40.0, "Hello", FontKind::Normal, 1.0, palette::TEXT_PRIMARY, true, true);
        assert_eq!(list.cmds.len(), 3);

        let tris = beam_to_fcanvas_tris(
            960.0,
            720.0,
            960.0,
            320.0,
            2.6,
            0.55,
            Color::hex(0xD88A7E, 1.0),
            0.38,
            0.17,
        );
        // 2 passes * 8 bands * 4 triangles = 64 triangles
        assert_eq!(tris.len(), BEAM_VERTICAL_BANDS * 8);
        assert!(tris.iter().all(|t| t.v0_pos[0].is_finite() && t.v1_pos[1].is_finite() && t.v2_color[3].is_finite()));
        // Outer edge vertices fade to exact 0 alpha, spine starts at low atmospheric alpha.
        assert!(tris[0].v0_color[3].abs() < 1e-6);
        assert!((tris[0].v1_color[3] - 0.17).abs() < 1e-4);
        // Outer ribbon full width stays <= 8 px (restrained wisp, never a fat neon laser).
        let min_x = tris.iter().flat_map(|t| [t.v0_pos[0], t.v1_pos[0], t.v2_pos[0]]).fold(f32::INFINITY, f32::min);
        let max_x = tris.iter().flat_map(|t| [t.v0_pos[0], t.v1_pos[0], t.v2_pos[0]]).fold(f32::NEG_INFINITY, f32::max);
        assert!(max_x - min_x <= 8.0, "outer beam width {} exceeded 8 px", max_x - min_x);
        // Top band fades cleanly to exact 0 alpha at the top of the spire (no hard cutoff).
        let outer_top_tri = &tris[(BEAM_VERTICAL_BANDS - 1) * 4];
        assert!(outer_top_tri.v2_color[3].abs() < 1e-6, "outer top tip must reach 0 alpha");
        let core_top_tri = &tris[BEAM_VERTICAL_BANDS * 4 + (BEAM_VERTICAL_BANDS - 1) * 4];
        assert!(core_top_tri.v2_color[3].abs() < 1e-6, "core top tip must reach 0 alpha");

        // 9-slice produces 18 finite triangles covering the full bounds with unstretched corners.
        let ns = nine_slice_tris(100.0, 50.0, 240.0, 80.0, 6.0, 0.333, Color::rgba(1.0, 1.0, 1.0, 0.95));
        assert_eq!(ns.len(), 18);
        assert!(ns.iter().all(|t| t.v0_pos[0].is_finite() && t.v2_uv[1].is_finite()));
    }

    /// A `ui-dump` is a DrawList through serde_json and back: every command and texture kind,
    /// and floats the shortest-repr writer must not round (thirds, tiny alphas, game handles).
    #[test]
    fn draw_list_round_trips_through_json_exactly() {
        let mut list = DrawList::new(1920.0, 1080.0);
        let tint = Color::rgba(1.0 / 3.0, 0.1, 0.7, 0.0123);
        list.fill_rect_blend(1.5, 2.25, 100.0 / 3.0, 40.0, palette::BG_SURFACE, BlendMode::Opaque);
        list.draw_line(0.0, 0.0, 10.0, 7.0, 2.0, tint);
        list.fill_circle(50.0, 60.0, 9.0, 12, tint);
        list.draw_styled_text(5.0, 6.0, "EQUIPPED  x100 «ü»", TextStyle::HeaderGoBold, FontKind::Big, 1.25, tint, TextAlign::Right, true);
        list.draw_text_centered(60.0, 40.0, "Hello", FontKind::Small, 1.0, palette::TEXT_PRIMARY, true, false);
        list.draw_nine_slice(10.0, 10.0, 200.0, 80.0, 6.0, tint, TextureRef::ArkUi { tex: ArkUiTex::BorderBg, native_res: 0x7ff6_1234_5678 });
        list.draw_textured_rect(1.0, 2.0, 3.0, 4.0, 0.5, 0.5, 0.25, 0.25, 0.3, tint, TextureRef::MapTile { native_res: 7 });
        list.draw_textured_circle(9.0, 9.0, 4.0, 0.5, 0.5, 0.5, 0.0, tint, TextureRef::InspectRenderTarget { native_res: 0 });
        list.draw_textured_rect(1.0, 2.0, 3.0, 4.0, 0.5, 0.5, 0.5, 0.5, 0.0, tint, TextureRef::DeathSkull { native_res: 1 });
        list.draw_textured_rect(1.0, 2.0, 3.0, 4.0, 0.5, 0.5, 0.5, 0.5, 0.0, tint, TextureRef::ItemIcon { key: "wheel_ammo", native_res: 2 });
        list.draw_ui_icon(0.0, 0.0, 16.0, 16.0, tint, ArkUiTex::IconCrosshair);
        list.draw_beam(960.0, 720.0, 960.0, 320.0, 2.6, 0.55, tint, 0.38, 0.17);
        let kinds: std::collections::HashSet<_> = list.cmds.iter().map(std::mem::discriminant).collect();
        assert_eq!(kinds.len(), 7, "every DrawCmd variant is in the list");

        let json = serde_json::to_string(&list).unwrap();
        let back: DrawList = serde_json::from_str(&json).unwrap();
        assert_eq!(back, list);
    }
}

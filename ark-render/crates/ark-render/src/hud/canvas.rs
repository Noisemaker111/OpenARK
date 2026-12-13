//! Safe UE4 `FCanvas` drawing primitives (`FCanvasTriangleItem::Draw`, shadowed text, textured rects/circles, ribbons, arrows, and waypoint shapes).
//!
//! Uses stack-allocated `FCanvasTriangleItem` + `FCanvasTriangleItem::Draw` instead of
//! `UCanvas::K2_DrawTriangle` (which frees its by-value `TArray` via `FMemory::Free`).

use crate::game::field::*;
use crate::hud::ark_ui;
use crate::hud::draw_cmd::{
    BlendMode, DrawCmd, DrawList, TextAlign, TextStyle, TextureRef, beam_to_fcanvas_tris,
    nine_slice_tris,
};
use crate::ue::{FString, read, sym, wide};
use core::ffi::c_void;
use std::f32::consts::{PI, TAU};
use std::sync::OnceLock;

const SYM_TRI_DRAW: &str = "?Draw@FCanvasTriangleItem@@UEAAXPEAVFCanvas@@@Z";
const SYM_FCANVAS_DRAW_ITEM: &str = "?DrawItem@FCanvas@@QEAAXAEAVFCanvasItem@@@Z";
const SYM_TRI_VTABLE: &str = "??_7FCanvasTriangleItem@@6B@";
const SYM_WHITE_TEX: &str = "?GWhiteTexture@@3PEAVFTexture@@EA";
const SYM_DRAW_TEXT_CENTERED: &str =
    "?DrawTextCentered@UCanvas@@QEAAMPEAVUFont@@AEBVFString@@MMMM_N2AEBUFFontRenderInfo@@@Z";
const SYM_DRAW_TEXT: &str =
    "?DrawText@UCanvas@@QEAAMPEAVUFont@@AEBVFString@@MMMMAEBUFFontRenderInfo@@@Z";
const SYM_TEXT_SIZE: &str = "?TextSize@UCanvas@@QEAAXPEAVUFont@@AEBVFString@@AEAM2MM@Z";
const SYM_FONT_INFO: &str = "??0FFontRenderInfo@@QEAA@XZ";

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

/// Exact 96-byte UE4 `FCanvasTriangleItem` layout verified in `ShooterGame.pdb`.
#[repr(C)]
pub struct FCanvasTriangleItem {
    pub vtable: usize,
    pub position: [f32; 2],
    pub stereo_depth: u32,
    pub blend_mode: u32,
    pub b_freeze_time: u8,
    pub _pad19: [u8; 7],
    pub base_batched_params: *mut c_void,
    pub color: [f32; 4],
    pub texture: *const c_void,
    pub material_proxy: *const c_void,
    pub tri_batched_params: *mut c_void,
    pub tri_data: *mut FCanvasUVTri,
    pub tri_num: i32,
    pub tri_max: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub const fn hex(rgb: u32, a: f32) -> Self {
        Self {
            r: ((rgb >> 16) & 0xFF) as f32 / 255.0,
            g: ((rgb >> 8) & 0xFF) as f32 / 255.0,
            b: (rgb & 0xFF) as f32 / 255.0,
            a,
        }
    }

    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    pub fn from_hex(s: &str, a: f32) -> Self {
        let clean = s.trim().trim_start_matches('#');
        if clean.len() == 6 {
            if let Ok(rgb) = u32::from_str_radix(clean, 16) {
                return Self::hex(rgb, a);
            }
        }
        palette::ACCENT_AMBER.with_alpha(a)
    }

    #[inline]
    pub const fn to_linear(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }

    /// Packs into UE4 `FColor` memory order (B, G, R, A -> little-endian `0xAARRGGBB`).
    #[inline]
    pub fn to_fcolor_u32(self) -> u32 {
        let clamp = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        (clamp(self.a) << 24) | (clamp(self.r) << 16) | (clamp(self.g) << 8) | clamp(self.b)
    }
}

/// Authentic ARK: Survival Evolved cyan-teal glass, bevel, HUD, and 6-tier quality palette
/// extracted directly from cooked `/Game/PrimalEarth/UI/` `.uasset` textures and `COREMEDIA_PrimalGameData_BP`.
#[allow(dead_code)]
pub mod palette {
    use super::Color;

    // --- Core ARK UI Glass, Borders & Typography (verified from decoded .uasset pixels) ---
    pub const ARK_PANEL_GLASS: Color = Color::hex(0x002A3A, 0.81);
    pub const ARK_INNER_DARK: Color = Color::hex(0x000D14, 0.55);
    pub const ARK_BEVEL: Color = Color::hex(0x368596, 0.65);
    pub const ARK_RIM: Color = Color::hex(0x117F9A, 1.00);
    pub const ARK_HIGHLIGHT: Color = Color::hex(0x80E7FF, 1.00);
    pub const ARK_HEADER_TEXT: Color = Color::hex(0x88E9FF, 1.00);
    pub const ARK_UI_TEXT: Color = Color::hex(0xBCF4FF, 1.00);
    pub const ARK_MUTED_TEXT: Color = Color::hex(0x71C8D6, 0.72);
    pub const ARK_HUD_LIGHT: Color = Color::hex(0xAFCAD5, 1.00);
    pub const ARK_STAT_FILL: Color = Color::hex(0x008CAB, 0.60);
    pub const ARK_HUD_FILL: Color = Color::hex(0x00A3CE, 1.00);
    pub const ARK_DURA_FG: Color = Color::hex(0x80E7FF, 0.88);
    pub const ARK_DURA_BG: Color = Color::hex(0x164353, 0.88);
    pub const ARK_BTN_NORMAL: Color = Color::hex(0x08617B, 0.96);
    pub const ARK_BTN_RIM: Color = Color::hex(0x00394A, 0.78);
    pub const ARK_BTN_HOVER_RIM: Color = Color::hex(0x7BE7FF, 1.00);
    pub const ARK_BTN_PRESSED: Color = Color::hex(0x21829C, 0.98);
    pub const ARK_DANGER_NORMAL: Color = Color::hex(0x7B2D0B, 0.97);
    pub const ARK_DANGER_RIM: Color = Color::hex(0x4A2400, 0.75);
    pub const ARK_DANGER_HOVER_RIM: Color = Color::hex(0xFF7984, 1.00);
    pub const ARK_DANGER_PRESSED: Color = Color::hex(0x9C2821, 0.98);
    pub const ARK_SLOT_BG: Color = Color::hex(0x082E3A, 0.64);
    pub const ARK_SLOT_RIM: Color = Color::hex(0x002029, 0.62);
    pub const ARK_SLOT_SEL_BG: Color = Color::hex(0x008CAB, 0.42);
    pub const ARK_SLOT_SEL_RIM: Color = Color::hex(0xC4F3FF, 1.00);
    pub const ARK_STATUS_GOOD: Color = Color::hex(0x00AE00, 1.00);

    // --- Semantic UI Aliases (mapped cleanly onto ARK's real cyan-teal visual language) ---
    pub const BG_SURFACE: Color = ARK_INNER_DARK;
    pub const BG_PANEL: Color = ARK_PANEL_GLASS;
    pub const BG_HOVER: Color = Color::hex(0x0B4B5F, 0.90);
    pub const BG_ACTIVE: Color = Color::hex(0x106882, 0.94);
    pub const BORDER: Color = ARK_RIM;
    pub const TEXT_PRIMARY: Color = ARK_UI_TEXT;
    pub const TEXT_MUTED: Color = ARK_MUTED_TEXT;
    pub const ACCENT: Color = ARK_HIGHLIGHT;
    pub const ACCENT_AMBER: Color = Color::hex(0x80E7FF, 0.98);
    pub const ACCENT_BLUE: Color = Color::hex(0x5CE1FF, 0.96);
    pub const OUTLINE: Color = Color::hex(0x00080D, 0.88);
    pub const OUTLINE_DARK: Color = Color::hex(0x00080D, 0.88);
    pub const TRIBE: Color = Color::hex(0x52E06B, 0.98);
    pub const ALLY: Color = Color::hex(0x5CE1FF, 0.98);
    pub const TAME: Color = Color::hex(0x6BFF9B, 0.96);
    pub const BED: Color = Color::hex(0x84F7FF, 0.98);
    pub const RARITY_COMMON: Color = Color::hex(0x52E06B, 0.92);
    pub const RARITY_UNCOMMON: Color = Color::hex(0x80E7FF, 0.92);
    pub const RARITY_RARE: Color = Color::hex(0xFFAA33, 0.92);
    pub const RARITY_VERY_RARE: Color = Color::hex(0xFF5C5C, 0.92);
    pub const GRID_LINE: Color = Color::hex(0x80E7FF, 0.20);
    pub const MAP_FALLBACK_BG: Color = Color::hex(0x002A3A, 0.92);
    pub const DANGER: Color = Color::hex(0xFF7984, 0.98);
    pub const DANGER_BG: Color = ARK_DANGER_NORMAL;
    pub const DANGER_HOVER: Color = ARK_DANGER_PRESSED;
    pub const DEATH_SKULL: Color = Color::hex(0xFF7979, 0.98);

    // --- Exact 6 `ItemQualityDefinitions` rarity colors (`COREMEDIA_PrimalGameData_BP`) ---
    pub const QUALITY_PRIMITIVE: Color = Color::hex(0xBCBCBC, 1.00);
    pub const QUALITY_RAMSHACKLE: Color = Color::hex(0x00FF00, 1.00);
    pub const QUALITY_APPRENTICE: Color = Color::hex(0x0059FF, 1.00);
    pub const QUALITY_JOURNEYMAN: Color = Color::hex(0xFF00FF, 1.00);
    pub const QUALITY_MASTERCRAFT: Color = Color::hex(0xFFFF00, 1.00);
    pub const QUALITY_ASCENDANT: Color = Color::hex(0x00FFFF, 1.00);
}

/// Parses `"#RRGGBB"` or `"RRGGBB"` into a `Color` with the given alpha.
pub fn parse_hex_color(s: &str, alpha: f32) -> Option<Color> {
    let hex = s.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let rgb = u32::from_str_radix(hex, 16).ok()?;
    Some(Color::hex(rgb, alpha))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    Bed,
}

pub(crate) type DrawTextCenteredFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *const FString,
    f32,
    f32,
    f32,
    f32,
    bool,
    bool,
    *const u8,
) -> f32;
type DrawTextFn = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *const FString,
    f32,
    f32,
    f32,
    f32,
    *const u8,
) -> f32;
type TextSizeFn =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *const FString, *mut f32, *mut f32, f32, f32);
pub(crate) type FontInfoCtorFn = unsafe extern "system" fn(*mut u8) -> *mut u8;
type TriDrawFn = unsafe extern "system" fn(*mut FCanvasTriangleItem, *mut c_void);
type FCanvasDrawItemFn = unsafe extern "system" fn(*mut c_void, *mut c_void);

pub(crate) struct CanvasFns {
    pub tri_draw: TriDrawFn,
    pub fcanvas_draw_item: Option<FCanvasDrawItemFn>,
    pub tri_vtable: usize,
    pub white_tex_global: usize,
    pub draw_text_centered: DrawTextCenteredFn,
    pub draw_text: DrawTextFn,
    pub text_size: TextSizeFn,
    pub font_info: FontInfoCtorFn,
}

static FNS: OnceLock<CanvasFns> = OnceLock::new();

pub(crate) fn init() -> Option<&'static CanvasFns> {
    if let Some(f) = FNS.get() {
        return Some(f);
    }
    let need = [
        SYM_TRI_DRAW,
        SYM_TRI_VTABLE,
        SYM_WHITE_TEX,
        SYM_DRAW_TEXT_CENTERED,
        SYM_DRAW_TEXT,
        SYM_TEXT_SIZE,
        SYM_FONT_INFO,
    ];
    let got: Vec<Option<usize>> = need.iter().map(|n| sym(n)).collect();
    if let Some(i) = got.iter().position(Option::is_none) {
        crate::log(&format!("hud::canvas: symbol missing: {}", need[i]));
        return None;
    }
    let a: Vec<usize> = got.into_iter().map(Option::unwrap).collect();
    let fcanvas_draw_item = sym(SYM_FCANVAS_DRAW_ITEM).map(|addr| unsafe {
        std::mem::transmute::<usize, FCanvasDrawItemFn>(addr)
    });
    let _ = FNS.set(unsafe {
        CanvasFns {
            tri_draw: std::mem::transmute::<usize, TriDrawFn>(a[0]),
            fcanvas_draw_item,
            tri_vtable: a[1],
            white_tex_global: a[2],
            draw_text_centered: std::mem::transmute::<usize, DrawTextCenteredFn>(a[3]),
            draw_text: std::mem::transmute::<usize, DrawTextFn>(a[4]),
            text_size: std::mem::transmute::<usize, TextSizeFn>(a[5]),
            font_info: std::mem::transmute::<usize, FontInfoCtorFn>(a[6]),
        }
    });
    FNS.get()
}

pub(crate) fn fns() -> Option<&'static CanvasFns> {
    FNS.get()
}

/// Active per-frame HUD canvas wrapper constructed inside `AShooterHUD::DrawHUD`.
pub struct CanvasCtx {
    pub hud: *mut c_void,
    pub ucanvas: *mut c_void,
    pub fcanvas: *mut c_void,
    pub clip_x: f32,
    pub clip_y: f32,
    font_small: *mut c_void,
    font_normal: *mut c_void,
    font_big: *mut c_void,
    shadow_info_ptr: *const u8,
    fns: &'static CanvasFns,
    white_tex: *const c_void,
}

impl CanvasCtx {
    /// Captures the active `UCanvas` and `FCanvas` from `AShooterHUD`.
    ///
    /// # Safety
    /// Must only be called on the game thread inside `AShooterHUD::DrawHUD`.
    pub unsafe fn from_hud(hud: *mut c_void) -> Option<Self> {
        if (hud as usize) < 0x10000 {
            return None;
        }
        let fns = FNS.get()?;
        let ucanvas: *mut c_void = unsafe { read(hud, AHUD_Canvas) };
        if (ucanvas as usize) < 0x10000 {
            return None;
        }
        let fcanvas: *mut c_void = unsafe { read(ucanvas, UCanvas_Canvas) };
        if (fcanvas as usize) < 0x10000 {
            return None;
        }
        let clip_x: f32 = unsafe { read(ucanvas, UCanvas_ClipX) };
        let clip_y: f32 = unsafe { read(ucanvas, UCanvas_ClipY) };
        if !clip_x.is_finite() || !clip_y.is_finite() || clip_x < 64.0 || clip_y < 64.0 {
            return None;
        }
        let white_tex = unsafe { *(fns.white_tex_global as *const *const c_void) };
        if white_tex.is_null() {
            return None;
        }
        let font_normal: *mut c_void = unsafe { read(hud, AShooterHUD_NormalFont) };
        let font_small: *mut c_void = unsafe { read(hud, AShooterHUD_SmallFont) };
        let font_big: *mut c_void = unsafe { read(hud, AShooterHUD_BigFont) };
        let shadow_info_ptr = unsafe { (hud as *const u8).add(AShooterHUD_ShadowedFont) };
        Some(Self {
            hud,
            ucanvas,
            fcanvas,
            clip_x,
            clip_y,
            font_small: if font_small.is_null() { font_normal } else { font_small },
            font_normal,
            font_big: if font_big.is_null() { font_normal } else { font_big },
            shadow_info_ptr,
            fns,
            white_tex,
        })
    }

    fn font_ptr(&self, kind: FontKind) -> *mut c_void {
        match kind {
            FontKind::Small => self.font_small,
            FontKind::Normal => self.font_normal,
            FontKind::Big => self.font_big,
        }
    }

    pub(crate) fn resolve_styled_font(&self, style: TextStyle, fallback: FontKind, scale: f32) -> (*mut c_void, f32) {
        let ark_font = ark_ui::resolve_font(style);
        if (ark_font as usize) >= 0x10000 {
            (ark_font, scale * style.ue4_font_scalar())
        } else {
            (self.font_ptr(fallback), scale)
        }
    }

    /// Reads the current frame's `ViewProjectionMatrix` from `UCanvas::SceneView + 0x5A0`
    /// (falling back to `UCanvas::ViewProjectionMatrix`).
    pub fn view_projection_matrix(&self) -> Option<[[f32; 4]; 4]> {
        let scene_view: *const c_void = unsafe { read(self.ucanvas, UCanvas_SceneView) };
        let m: [[f32; 4]; 4] = if (scene_view as usize) >= 0x10000 {
            unsafe { read(scene_view, 0x05a0) }
        } else {
            unsafe { read(self.ucanvas, UCanvas_ViewProjectionMatrix) }
        };
        if m.iter().flatten().all(|v| v.is_finite()) && m[0][0].abs() + m[1][1].abs() + m[2][2].abs() > 1e-8 {
            Some(m)
        } else {
            None
        }
    }

    /// Submits a slice of triangles via `FCanvas::DrawItem` (falling back to `FCanvasTriangleItem::Draw`)
    /// with an explicit `ESimpleElementBlendMode` (`Opaque`, `Translucent`, `Additive`).
    pub fn draw_tris_blend(
        &self,
        tris: &mut [FCanvasUVTri],
        texture: Option<*const c_void>,
        blend: BlendMode,
    ) {
        if tris.is_empty() {
            return;
        }
        let tex = texture.filter(|p| !p.is_null()).unwrap_or(self.white_tex);
        let mut item = FCanvasTriangleItem {
            vtable: self.fns.tri_vtable,
            position: [0.0, 0.0],
            stereo_depth: 0,
            blend_mode: blend.to_ue4(),
            b_freeze_time: 0,
            _pad19: [0; 7],
            base_batched_params: std::ptr::null_mut(),
            color: [1.0, 1.0, 1.0, 1.0],
            texture: tex,
            material_proxy: std::ptr::null(),
            tri_batched_params: std::ptr::null_mut(),
            tri_data: tris.as_mut_ptr(),
            tri_num: tris.len() as i32,
            tri_max: tris.len() as i32,
        };
        if let Some(draw_item) = self.fns.fcanvas_draw_item {
            unsafe { draw_item(self.fcanvas, (&mut item as *mut FCanvasTriangleItem).cast()) };
        } else {
            unsafe { (self.fns.tri_draw)(&mut item, self.fcanvas) };
        }
    }

    /// Executes an entire pure-Rust `DrawList`, batching contiguous triangle primitives sharing
    /// the same `(TextureRef, BlendMode)` into minimal `FCanvas::DrawItem` calls.
    pub fn submit_draw_list(&self, list: &DrawList) {
        let mut batch: Vec<FCanvasUVTri> = Vec::with_capacity(64);
        let mut batch_key: Option<(TextureRef, BlendMode)> = None;

        let flush = |batch: &mut Vec<FCanvasUVTri>, key: &mut Option<(TextureRef, BlendMode)>| {
            if let Some((tex, blend)) = key.take() {
                if !batch.is_empty() {
                    self.draw_tris_blend(batch, tex.native_ptr(), blend);
                    batch.clear();
                }
            }
        };

        let push_tris = |batch: &mut Vec<FCanvasUVTri>,
                         key: &mut Option<(TextureRef, BlendMode)>,
                         tex: TextureRef,
                         blend: BlendMode,
                         src: &[FCanvasUVTri]| {
            if src.is_empty() {
                return;
            }
            if *key != Some((tex, blend)) {
                flush(batch, key);
                *key = Some((tex, blend));
            }
            batch.extend_from_slice(src);
        };

        for cmd in &list.cmds {
            match cmd {
                DrawCmd::Rect { x, y, w, h, color, blend } => {
                    let q = quad_tris(*x, *y, *w, *h, 0.0, 0.0, 1.0, 1.0, *color);
                    push_tris(&mut batch, &mut batch_key, TextureRef::White, *blend, &q);
                }
                DrawCmd::Line { x0, y0, x1, y1, thickness, color, blend } => {
                    let s = segment_tris([*x0, *y0], [*x1, *y1], *thickness, *color);
                    push_tris(&mut batch, &mut batch_key, TextureRef::White, *blend, &s);
                }
                DrawCmd::Triangle { tex, blend, tris } => {
                    let mut tmp = Vec::with_capacity(tris.len());
                    for t in tris {
                        tmp.push(FCanvasUVTri {
                            v0_pos: [t[0].x, t[0].y],
                            v0_uv: [t[0].u, t[0].v],
                            v0_color: t[0].color.to_linear(),
                            v1_pos: [t[1].x, t[1].y],
                            v1_uv: [t[1].u, t[1].v],
                            v1_color: t[1].color.to_linear(),
                            v2_pos: [t[2].x, t[2].y],
                            v2_uv: [t[2].u, t[2].v],
                            v2_color: t[2].color.to_linear(),
                        });
                    }
                    push_tris(&mut batch, &mut batch_key, *tex, *blend, &tmp);
                }
                DrawCmd::TexturedQuad {
                    x,
                    y,
                    w,
                    h,
                    u_center,
                    v_center,
                    uv_half_w,
                    uv_half_h,
                    rot_rad,
                    circular,
                    tint,
                    tex,
                    blend,
                } => {
                    if tex.native_ptr().is_none() {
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
                        push_tris(&mut batch, &mut batch_key, *tex, *blend, &tris);
                    } else {
                        let q = rotated_textured_quad_tris(
                            *x,
                            *y,
                            *w,
                            *h,
                            *u_center,
                            *v_center,
                            *uv_half_w,
                            *uv_half_h,
                            *rot_rad,
                            *tint,
                        );
                        push_tris(&mut batch, &mut batch_key, *tex, *blend, &q);
                    }
                }
                DrawCmd::Beam {
                    base_x,
                    base_y,
                    top_x,
                    top_y,
                    base_half_w,
                    top_half_w,
                    color,
                    core_alpha,
                    glow_alpha,
                    blend,
                } => {
                    let tris = beam_to_fcanvas_tris(
                        *base_x,
                        *base_y,
                        *top_x,
                        *top_y,
                        *base_half_w,
                        *top_half_w,
                        *color,
                        *core_alpha,
                        *glow_alpha,
                    );
                    push_tris(&mut batch, &mut batch_key, TextureRef::White, *blend, &tris);
                }
                DrawCmd::NineSlice { x, y, w, h, border_px, tint, tex, blend } => {
                    if tex.native_ptr().is_some() {
                        let uv_b = tex.ark_tex().map_or(0.25, ark_ui::ArkUiTex::uv_border);
                        let tris = nine_slice_tris(*x, *y, *w, *h, *border_px, uv_b, *tint);
                        push_tris(&mut batch, &mut batch_key, *tex, *blend, &tris);
                    } else if let Some(ark_tex) = tex.ark_tex().filter(|t| t.is_panel_frame()) {
                        // Exact decoded ARK color fallback ONLY for panel/button/slot frames —
                        // non-panel icons NEVER draw a solid blue/teal square box!
                        let (fill, border) = ark_tex.fallback_colors();
                        let fcol = fill.with_alpha((fill.a * tint.a).clamp(0.0, 1.0));
                        if fcol.a > 0.005 {
                            let q = quad_tris(*x, *y, *w, *h, 0.0, 0.0, 1.0, 1.0, fcol);
                            push_tris(&mut batch, &mut batch_key, TextureRef::White, *blend, &q);
                        }
                        let bcol = border.with_alpha((border.a * tint.a).clamp(0.0, 1.0));
                        if bcol.a > 0.005 {
                            let t = 1.5f32;
                            let top = quad_tris(*x, *y, *w, t, 0.0, 0.0, 1.0, 1.0, bcol);
                            let bot = quad_tris(*x, *y + *h - t, *w, t, 0.0, 0.0, 1.0, 1.0, bcol);
                            let lft = quad_tris(*x, *y + t, t, (*h - 2.0 * t).max(0.0), 0.0, 0.0, 1.0, 1.0, bcol);
                            let rgt = quad_tris(*x + *w - t, *y + t, t, (*h - 2.0 * t).max(0.0), 0.0, 0.0, 1.0, 1.0, bcol);
                            push_tris(&mut batch, &mut batch_key, TextureRef::White, *blend, &top);
                            push_tris(&mut batch, &mut batch_key, TextureRef::White, *blend, &bot);
                            push_tris(&mut batch, &mut batch_key, TextureRef::White, *blend, &lft);
                            push_tris(&mut batch, &mut batch_key, TextureRef::White, *blend, &rgt);
                        }
                    }
                }
                DrawCmd::Text { x, y, text, font, style, scale, color, align, center_y, .. } => {
                    flush(&mut batch, &mut batch_key);
                    let (fp, eff_scale) = self.resolve_styled_font(*style, *font, *scale);
                    match align {
                        TextAlign::Left => {
                            if *center_y {
                                self.draw_text_centered_with_font(fp, *x, *y, text, eff_scale, *color, false, true);
                            } else {
                                self.draw_text_with_font(fp, *x, *y, text, eff_scale, *color);
                            }
                        }
                        TextAlign::Center => {
                            self.draw_text_centered_with_font(fp, *x, *y, text, eff_scale, *color, true, *center_y);
                        }
                        TextAlign::Right => {
                            let (tw, _) = self.measure_text_with_font(fp, text, eff_scale);
                            if *center_y {
                                self.draw_text_centered_with_font(fp, *x - tw, *y, text, eff_scale, *color, false, true);
                            } else {
                                self.draw_text_with_font(fp, *x - tw, *y, text, eff_scale, *color);
                            }
                        }
                    }
                }
            }
        }
        flush(&mut batch, &mut batch_key);
    }

    pub(crate) fn measure_text_with_font(&self, fp: *mut c_void, text: &str, scale: f32) -> (f32, f32) {
        if fp.is_null() || text.is_empty() {
            return (0.0, 0.0);
        }
        let w = wide(text);
        let fstr = FString::borrowed(&w);
        let (mut xl, mut yl) = (0.0f32, 0.0f32);
        unsafe { (self.fns.text_size)(self.ucanvas, fp, &fstr, &mut xl, &mut yl, scale, scale) };
        (xl.max(0.0), yl.max(0.0))
    }

    fn draw_text_with_font(&self, fp: *mut c_void, x: f32, y: f32, text: &str, scale: f32, color: Color) {
        if fp.is_null() || text.is_empty() {
            return;
        }
        let w = wide(text);
        let fstr = FString::borrowed(&w);
        let color_at = unsafe { (self.ucanvas as *mut u8).add(UCanvas_DrawColor) as *mut u32 };
        let before = unsafe { *color_at };
        unsafe {
            *color_at = color.to_fcolor_u32();
            (self.fns.draw_text)(self.ucanvas, fp, &fstr, x, y, scale, scale, self.shadow_info_ptr);
            *color_at = before;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_centered_with_font(
        &self,
        fp: *mut c_void,
        cx: f32,
        cy: f32,
        text: &str,
        scale: f32,
        color: Color,
        center_x: bool,
        center_y: bool,
    ) {
        if fp.is_null() || text.is_empty() {
            return;
        }
        let w = wide(text);
        let fstr = FString::borrowed(&w);
        let color_at = unsafe { (self.ucanvas as *mut u8).add(UCanvas_DrawColor) as *mut u32 };
        let before = unsafe { *color_at };
        unsafe {
            *color_at = color.to_fcolor_u32();
            (self.fns.draw_text_centered)(
                self.ucanvas,
                fp,
                &fstr,
                cx,
                cy,
                scale,
                scale,
                center_x,
                center_y,
                self.shadow_info_ptr,
            );
            *color_at = before;
        }
    }

    #[allow(dead_code)]
    pub fn measure_text(&self, text: &str, font: FontKind, scale: f32) -> (f32, f32) {
        self.measure_text_with_font(self.font_ptr(font), text, scale)
    }

    /// Draws left-aligned text with UE4 shadowed font info.
    #[allow(dead_code)]
    pub fn draw_text(&self, x: f32, y: f32, text: &str, font: FontKind, scale: f32, color: Color) {
        self.draw_text_with_font(self.font_ptr(font), x, y, text, scale, color);
    }

    /// Draws centered text with UE4 shadowed font info.
    #[allow(dead_code)]
    pub fn draw_text_centered(
        &self,
        cx: f32,
        cy: f32,
        text: &str,
        font: FontKind,
        scale: f32,
        color: Color,
        center_x: bool,
        center_y: bool,
    ) {
        self.draw_text_centered_with_font(self.font_ptr(font), cx, cy, text, scale, color, center_x, center_y);
    }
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
        MarkerShape::Bed => {
            // Crisp side-profile bed: headboard + mattress + pillow + legs.
            let bw = s * 1.75;
            let bh = s * 1.1;
            let bx = cx - bw * 0.5;
            let by = cy - bh * 0.45;
            // Outline backdrop
            out.extend_from_slice(&quad_tris(bx - 1.2, by - 1.2, bw + 2.4, bh + 2.4, 0.0, 0.0, 1.0, 1.0, outline));
            // Mattress bar
            out.extend_from_slice(&quad_tris(bx, by + bh * 0.42, bw, bh * 0.42, 0.0, 0.0, 1.0, 1.0, fill));
            // Headboard (left)
            out.extend_from_slice(&quad_tris(bx, by, bw * 0.18, bh, 0.0, 0.0, 1.0, 1.0, fill));
            // Footboard leg (right)
            out.extend_from_slice(&quad_tris(bx + bw * 0.86, by + bh * 0.42, bw * 0.14, bh * 0.58, 0.0, 0.0, 1.0, 1.0, fill));
            // Pillow highlight
            let pillow = Color::rgba(
                (fill.r * 0.5 + 0.5).min(1.0),
                (fill.g * 0.5 + 0.5).min(1.0),
                (fill.b * 0.5 + 0.5).min(1.0),
                fill.a,
            );
            out.extend_from_slice(&quad_tris(bx + bw * 0.22, by + bh * 0.16, bw * 0.28, bh * 0.24, 0.0, 0.0, 1.0, 1.0, pillow));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn fcanvas_structs_match_pdb_abi_exact_sizes_and_offsets() {
        assert_eq!(size_of::<FCanvasUVTri>(), 96);
        assert_eq!(size_of::<FCanvasTriangleItem>(), 96);
        assert_eq!(offset_of!(FCanvasTriangleItem, position), 0x08);
        assert_eq!(offset_of!(FCanvasTriangleItem, blend_mode), 0x14);
        assert_eq!(offset_of!(FCanvasTriangleItem, color), 0x28);
        assert_eq!(offset_of!(FCanvasTriangleItem, texture), 0x38);
        assert_eq!(offset_of!(FCanvasTriangleItem, material_proxy), 0x40);
        assert_eq!(offset_of!(FCanvasTriangleItem, tri_batched_params), 0x48);
        assert_eq!(offset_of!(FCanvasTriangleItem, tri_data), 0x50);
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

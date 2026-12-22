//! Safe UE4 `FCanvas` drawing primitives (`FCanvasTriangleItem::Draw`, shadowed text, textured rects/circles, ribbons, arrows, and waypoint shapes).
//!
//! Uses stack-allocated `FCanvasTriangleItem` + `FCanvasTriangleItem::Draw` instead of
//! `UCanvas::K2_DrawTriangle` (which frees its by-value `TArray` via `FMemory::Free`).

pub use ::ark_ui::color::{Color, palette, parse_hex_color};
pub use ::ark_ui::geom::*;
use crate::game::field::*;
use crate::hud::draw_cmd::{BlendMode, DrawList, TextAlign, TextStyle};
use crate::ue::{FString, read, sym, wide};
use ::ark_ui::draw_cmd::TextureRef;
use ::ark_ui::lower::{Lowered, lower};
use game_toolkit::ptr::GamePtr;
use core::ffi::c_void;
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

/// The live `FTexture*` behind `tex`, when it is loaded (a valid user-space address).
pub fn texture_ptr(tex: TextureRef) -> Option<*const c_void> {
    GamePtr::<c_void>::new(tex.native_res()).map(|p| p.as_ptr())
}

/// Room for an `FFontRenderInfo` (40 bytes).
#[repr(C, align(8))]
struct FontInfo([u8; 128]);

/// The engine's default `FFontRenderInfo` (no shadow, no glow), built once by its own constructor.
fn plain_font_info(fns: &CanvasFns) -> *const u8 {
    static PLAIN: OnceLock<FontInfo> = OnceLock::new();
    PLAIN
        .get_or_init(|| {
            let mut info = FontInfo([0; 128]);
            unsafe { (fns.font_info)(info.0.as_mut_ptr()) };
            info
        })
        .0
        .as_ptr()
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
        let ark_font = crate::hud::ark_ui::resolve_font(style);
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

    /// Executes an entire pure-Rust `DrawList`: `ark_ui::lower` batches contiguous triangles
    /// sharing a `(TextureRef, BlendMode)` into one `FCanvas::DrawItem` each, text goes to `UCanvas`.
    pub fn submit_draw_list(&self, list: &DrawList) {
        super::capture::record(list);
        for item in lower(list, |tex| texture_ptr(tex).is_some()) {
            match item {
                Lowered::Tris { tex, blend, mut tris } => self.draw_tris_blend(&mut tris, texture_ptr(tex), blend),
                Lowered::Text { x, y, text, font, style, scale, color, align, center_y, shadow } => {
                    let (fp, eff_scale) = self.resolve_styled_font(style, font, scale);
                    let ctx = CanvasCtx { shadow_info_ptr: if shadow { self.shadow_info_ptr } else { plain_font_info(self.fns) }, ..*self };
                    match align {
                        TextAlign::Left if center_y => ctx.draw_text_centered_with_font(fp, x, y, text, eff_scale, color, false, true),
                        TextAlign::Left => ctx.draw_text_with_font(fp, x, y, text, eff_scale, color),
                        TextAlign::Center => ctx.draw_text_centered_with_font(fp, x, y, text, eff_scale, color, true, center_y),
                        TextAlign::Right => {
                            let (tw, _) = ctx.measure_text_with_font(fp, text, eff_scale);
                            if center_y {
                                ctx.draw_text_centered_with_font(fp, x - tw, y, text, eff_scale, color, false, true);
                            } else {
                                ctx.draw_text_with_font(fp, x - tw, y, text, eff_scale, color);
                            }
                        }
                    }
                }
            }
        }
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
}

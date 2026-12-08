//! Unified `AShooterHUD::DrawHUD` owner rendering update toasts, 3D pings, compact minimap, HUD widgets, and transparent full map.

pub mod beacons;
pub mod canvas;
pub mod draw_cmd;
pub mod esp;
pub mod inspect;
pub mod modals;
#[cfg(test)]
pub mod preview_html;
pub mod widgets;

use crate::ue::sym;
use core::ffi::c_void;
use std::sync::OnceLock;

const SYM_HUD_VTABLE: &str = "??_7AShooterHUD@@6B@";
const SYM_DRAW_HUD: &str = "?DrawHUD@AShooterHUD@@UEAAXXZ";

type DrawHudFn = unsafe extern "system" fn(*mut c_void);

static ORIG_DRAW_HUD: OnceLock<DrawHudFn> = OnceLock::new();

/// Hooks `AShooterHUD::DrawHUD` once through `LoaderHostV1` so toast, pings, minimap,
/// and full map share a single hot-swap-safe Game Thread render pass.
pub fn install() {
    let _ = canvas::init();
    widgets::init();
    beacons::install();
    let (Some(vt), Some(draw_hud)) = (sym(SYM_HUD_VTABLE), sym(SYM_DRAW_HUD)) else {
        crate::log("hud: AShooterHUD vtable or DrawHUD symbol missing");
        return;
    };
    let _ = ORIG_DRAW_HUD.set(unsafe { std::mem::transmute::<usize, DrawHudFn>(draw_hud) });
    if unsafe {
        crate::host::hook_vtable_cached(
            vt,
            1200,
            draw_hud,
            draw_hud_hook as DrawHudFn as usize,
        )
    }
    .is_ok()
    {
        crate::log("hud: drawing pings, minimap, map, and toasts after AShooterHUD::DrawHUD");
    } else {
        crate::log("hud: AShooterHUD::DrawHUD not found in vtable");
    }
}

unsafe extern "system" fn draw_hud_hook(hud: *mut c_void) {
    if let Some(orig) = ORIG_DRAW_HUD.get() {
        unsafe { orig(hud) };
    }
    if crate::host::is_deactivated() {
        return;
    }
    if let Some(cf) = canvas::fns() {
        unsafe { crate::hud_toast::draw(hud, cf.draw_text_centered, cf.font_info) };
    }
    let Some(ctx) = (unsafe { canvas::CanvasCtx::from_hud(hud) }) else {
        return;
    };
    unsafe {
        let pc: *mut c_void = crate::ue::read(hud, crate::game::field::AHUD_PlayerOwner);
        crate::pings::draw_on_hud(&ctx);
        crate::map::draw_on_hud(&ctx, pc);
    }
}

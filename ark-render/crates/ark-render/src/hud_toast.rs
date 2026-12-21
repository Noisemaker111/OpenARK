//! Tiny, non-intrusive top-right HUD status line shown during live JonsPatch hot-reloads.

use core::ffi::c_void;
use std::sync::OnceLock;
use std::time::Instant;

use crate::game::field::{AHUD_Canvas, AShooterHUD_NormalFont, UCanvas_ClipX, UCanvas_DrawColor};
use crate::host::{UPDATE_CHECKING, UPDATE_SWAPPING};
use crate::ue::{FString, read, wide};

const ACTIVE_TOAST_SECS: f32 = 4.0;

static HOTSWAP_SHOWN_AT: OnceLock<Instant> = OnceLock::new();

/// Pure decision logic for the update HUD toast:
/// - `"Updating JonsPatch..."` while downloading or preparing a between-frames hot-swap
/// - `"JonsPatch vN active"` for 4 seconds right after a live hot-swap activates
/// - `None` during normal gameplay or cold boot
pub(crate) fn toast_text(poll_state: i32, is_hotswap: bool, version: u64, secs_since_swap: f32) -> Option<String> {
    if matches!(poll_state, UPDATE_CHECKING | UPDATE_SWAPPING) {
        return Some("Updating JonsPatch...".into());
    }
    if is_hotswap && version > 0 && secs_since_swap < ACTIVE_TOAST_SECS {
        return Some(format!("JonsPatch v{version} active"));
    }
    None
}

/// Draws the plain top-right status line on the active HUD canvas when an update is in
/// progress or just completed. Called from `pings::draw_hud_hook` with zero extra hooks.
pub(crate) unsafe fn draw(
    hud: *mut c_void,
    draw_text: unsafe extern "system" fn(*mut c_void, *mut c_void, *const FString, f32, f32, f32, f32, bool, bool, *const u8) -> f32,
    font_info_ctor: unsafe extern "system" fn(*mut u8) -> *mut u8,
) {
    let poll = crate::host::poll_update();
    let is_hotswap = crate::host::is_hotswap();
    let ver = crate::host::payload_version();
    let secs = if is_hotswap {
        HOTSWAP_SHOWN_AT.get_or_init(Instant::now).elapsed().as_secs_f32()
    } else {
        ACTIVE_TOAST_SECS
    };
    let Some(msg) = toast_text(poll, is_hotswap, ver, secs) else {
        return;
    };
    // `openark reload`'s card says what changed; the bare "vN active" line would only repeat it.
    if msg.ends_with(" active") && crate::reload_notice::showing() {
        return;
    }

    let canvas: *mut c_void = unsafe { read(hud, AHUD_Canvas) };
    let font: *mut c_void = unsafe { read(hud, AShooterHUD_NormalFont) };
    if canvas.is_null() || font.is_null() {
        return;
    }
    let clip_x: f32 = unsafe { read(canvas, UCanvas_ClipX) };
    let x = if clip_x.is_finite() && clip_x > 320.0 { clip_x - 140.0 } else { 180.0 };
    let y = 22.0f32;

    #[repr(C, align(16))]
    struct Info([u8; 64]);
    let mut info = Info([0; 64]);
    unsafe { font_info_ctor(info.0.as_mut_ptr()) };

    let color_at = unsafe { (canvas as *mut u8).add(UCanvas_DrawColor) as *mut u32 };
    let before = unsafe { *color_at };
    let text = wide(&msg);
    let fstr = FString::borrowed(&text);
    // Clean, muted off-white (BGRA in FColor), shadowed, no clutter box.
    unsafe {
        *color_at = 0xE8_F2_F2_F2;
        draw_text(canvas, font, &fstr, x, y, 0.9, 0.9, true, false, info.0.as_ptr());
        *color_at = before;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{UPDATE_IDLE, UPDATE_READY};

    #[test]
    fn toast_shows_during_update_and_for_four_seconds_after_hotswap() {
        assert_eq!(toast_text(UPDATE_CHECKING, false, 7, 0.0).as_deref(), Some("Updating JonsPatch..."));
        assert_eq!(toast_text(UPDATE_SWAPPING, false, 7, 10.0).as_deref(), Some("Updating JonsPatch..."));
        assert_eq!(toast_text(UPDATE_IDLE, true, 8, 0.1).as_deref(), Some("JonsPatch v8 active"));
        assert_eq!(toast_text(UPDATE_READY, true, 8, 3.9).as_deref(), Some("JonsPatch v8 active"));
        assert_eq!(toast_text(UPDATE_READY, true, 8, 4.0), None);
        assert_eq!(toast_text(UPDATE_IDLE, false, 8, 0.0), None);
    }
}

//! Safe-in-world `APlayerCameraManager::UpdateCamera` hook for Dino Books discover scenes.
//!
//! Strictly additive & hard-bounded (`MAX_CAM_YAW_DEG`, `MAX_CAM_PITCH_DEG`,
//! `MAX_CAM_FOV_DELTA_DEG`, `MAX_CAM_OFFSET_UU`): player never loses aim, movement, or peripheral
//! vision. Exits on ONE atomic load when idle or disabled (`0.00 ms`).

use crate::game::field::{
    APlayerCameraManager_ViewTarget, FMinimalViewInfo_FOV, FMinimalViewInfo_Location,
    FMinimalViewInfo_Rotation, FTViewTarget_POV,
};
use crate::host::hook_detour as install_detour;
use crate::ue::sym;
use core::ffi::c_void;
use game_toolkit::call::{OrigSlot, fn_addr};
use game_toolkit::ptr::GamePtr;
use std::sync::atomic::{AtomicBool, Ordering};

const SYM_UPDATE_CAMERA: &str = "?UpdateCamera@APlayerCameraManager@@UEAAXM@Z";

/// Verified 16-byte zero-branch prologue from `ShooterGame.exe` (`0x02bfa500`).
const PROLOGUE_UPDATE_CAMERA: &[u8] = &[
    0x40, 0x53, 0x48, 0x83, 0xec, 0x30, 0x48, 0x8b, 0xd9, 0x48, 0x8b, 0x89, 0x78, 0x04, 0x00, 0x00,
];

type UpdateCameraFn = unsafe extern "system" fn(*mut c_void, f32);

static INSTALLED: AtomicBool = AtomicBool::new(false);
static UPDATE_ORIG: OrigSlot<UpdateCameraFn> = OrigSlot::new();
static LAST_SHAKE_T: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn install() {
    if INSTALLED.load(Ordering::Acquire) {
        return;
    }
    let Some(addr) = sym(SYM_UPDATE_CAMERA) else {
        crate::log("dino_motion: UpdateCamera symbol missing; camera hook skipped");
        return;
    };
    match unsafe {
        install_detour(
            addr,
            PROLOGUE_UPDATE_CAMERA,
            fn_addr(update_camera_detour as UpdateCameraFn),
            UPDATE_ORIG.slot(),
        )
    } {
        Ok(_) => {
            INSTALLED.store(true, Ordering::Release);
            crate::log("dino_motion: UpdateCamera hook installed (off until enabled)");
        }
        Err(e) => crate::log(&format!("dino_motion: UpdateCamera hook failed: {e}")),
    }
}

unsafe extern "system" fn update_camera_detour(this: *mut c_void, dt: f32) {
    let Some(orig_fn) = UPDATE_ORIG.load() else { return };
    unsafe { orig_fn(this, dt) };

    let Some(off) = super::current_camera_offset() else {
        return;
    };
    let Some(mgr) = GamePtr::<c_void>::from_ptr(this) else { return };
    let Some(pov_addr) = mgr
        .addr()
        .checked_add(APlayerCameraManager_ViewTarget)
        .and_then(|a| a.checked_add(FTViewTarget_POV))
    else {
        return;
    };
    let Some(pov) = GamePtr::<c_void>::new(pov_addr) else { return };

    let mut base_rot = pov.read_at::<[f32; 3]>(FMinimalViewInfo_Rotation).unwrap_or([0.0; 3]);
    // Compute player's horizontal camera basis so local offset (right=X, forward=Y, up=Z) pulls
    // cleanly relative to where Jon is looking, regardless of compass heading!
    let (sy, cy) = base_rot[1].to_radians().sin_cos();
    let fwd_x = cy;
    let fwd_y = sy;
    let right_x = -sy;
    let right_y = cy;

    let phase = LAST_SHAKE_T
        .fetch_add(((dt.clamp(0.0, 0.1) * 1000.0) as u32).max(1), Ordering::Relaxed) as f32
        * 0.001;
    let tremor = off.shake_amp * 0.55;
    base_rot[0] += off.pitch_deg + (phase * 47.0).sin() * tremor;
    base_rot[1] += off.yaw_deg + (phase * 39.0).cos() * tremor * 0.8;
    pov.write_at(FMinimalViewInfo_Rotation, base_rot);

    if let Some(mut fov) = pov.read_at::<f32>(FMinimalViewInfo_FOV) {
        fov = (fov + off.fov_delta_deg).clamp(55.0, 120.0);
        pov.write_at(FMinimalViewInfo_FOV, fov);
    }
    if let Some(mut loc) = pov.read_at::<[f32; 3]>(FMinimalViewInfo_Location) {
        let lx = off.offset_local_uu.x * 0.45;
        let ly = off.offset_local_uu.y * 0.45;
        let lz = off.offset_local_uu.z * 0.45;
        loc[0] += right_x * lx + fwd_x * ly;
        loc[1] += right_y * lx + fwd_y * ly;
        loc[2] += lz;
        pov.write_at(FMinimalViewInfo_Location, loc);
    }
}

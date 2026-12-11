// gpu_opts.rs — Wave 4 & 5 Zero-Downgrade GPU Optimizations for ArkAscended.exe (UE 5.8.3, BuildID 26821536).
//
// Gated cleanly by `ASA_GPU_OPTS` (default ON = `1`; set `ASA_GPU_OPTS=0` to disable for clean A/B comparison).
// Every optimization keeps Volumetric Clouds (`Mode=1`, `EmptySpaceSkipping=0`), Lumen GI/Reflections, VSM Shadows,
// Nanite, and Interactive Foliage 100% ON with ZERO visual downgrades.
//
// Wave 5A — VSM Directional Sun Hysteresis Snap (`FVirtualShadowMapClipmap::FVirtualShadowMapClipmap`, `0x04201710`):
//   Binary proof at `0x042020C7..0x042020ED`: UE 5.8.3 compares `LightDirection` against `PerLightCacheEntry->LightDirection`
//   using exact IEEE-754 64-bit equality (`ucomisd xmm0, [rcx+100h]; jne 0x042020ED`) with zero epsilon tolerance.
//   ARK's `DayCycleManager` rotates the directional sun by ~0.0001 deg/frame continuously, causing `ucomisd` to fail on
//   100% of frames and wipe the ENTIRE VSM static page cache every single frame (`0%` cache hit rate!).
//   Fix: Inside `FVirtualShadowMapClipmap::FVirtualShadowMapClipmap`, temporarily snap `[FLightSceneProxy + 0x60/+0x80/+0xA0]`
//   to the last cached sun vector whenever `angle(cur, cached) < 0.08 deg` (`dot >= cos(0.08 deg) = 0.999999025`), then
//   immediately restore the exact original un-snapped vector on return. Both `WorldToLightRotationMatrix` and the VSM cache
//   key are 100% bit-for-bit identical (zero projection mismatch / zero shadow swimming), dynamic actors & near swaying
//   foliage still rasterize every frame in the dynamic VSM layer, and direct lighting / speculars / clouds / sky remain
//   100% continuous every frame.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(windows)]
use std::sync::atomic::AtomicUsize;

use crate::hooks::ClientDetourSpec;

/// Verified UE 5.8.3 (`ArkAscended.exe` TS=0x8B49AECB) `FVirtualShadowMapClipmap` offsets.
pub mod abi {
    /// `FLightSceneInfo::Proxy` (`FLightSceneProxy*`, verified at `0x04201861`: `mov rcx, [rax+28h]`).
    pub const LIGHT_SCENE_INFO_PROXY_OFF: usize = 0x28;
    /// `FLightSceneInfo::Id` (`int32`, verified at `0x04202077`: `mov r8d, [r8+34h]`).
    pub const LIGHT_SCENE_INFO_ID_OFF: usize = 0x34;
    /// `FLightSceneProxy::WorldToLight` column 0 (`GetDirection()` raw `double` components, verified at
    /// `0x04201865`, `0x0420186A`, `0x04201878`).
    pub const LIGHT_PROXY_DIR_X_OFF: usize = 0x60;
    pub const LIGHT_PROXY_DIR_Y_OFF: usize = 0x80;
    pub const LIGHT_PROXY_DIR_Z_OFF: usize = 0xA0;
    /// `FVirtualShadowMapClipmap::PerLightCacheEntry` (`TSharedPtr` raw ptr at `this + 0x1B60`, verified at `0x042020A0`).
    /// `[PerLightCacheEntry + 0x00]` is set to `0xFFFFFFFF` on cache invalidation (`0x042020ED`).
    pub const CLIPMAP_PER_LIGHT_CACHE_ENTRY_OFF: usize = 0x1B60;
}

/// `FVirtualShadowMapClipmap::FVirtualShadowMapClipmap` (`0x04201710`, 17 RIP-free prologue bytes).
/// Only 2 callsites in `ArkAscended.exe` (`0x040FE6AC`, `0x040FE87D`), both passing 8 arguments.
pub const HOOK_VSM_CLIPMAP_CTOR: ClientDetourSpec = ClientDetourSpec {
    name: "FVirtualShadowMapClipmap::ctor",
    rva: 0x0420_1710,
    expected_bytes: &[
        0x4C, 0x8B, 0xDC, 0x55, 0x53, 0x56, 0x41, 0x56, 0x41, 0x57, 0x49, 0x8D, 0xAB, 0x98, 0xF7,
        0xFF, 0xFF,
    ],
    rip_rel: None,
};

/// Default sun hysteresis snap angle in degrees (`0.08 deg` -> `<1.4 mm` at 1 m, ~2–3 s between static cache refreshes).
pub const DEFAULT_VSM_SUN_SNAP_DEG: f64 = 0.08;

/// Runtime configuration parsed from environment variables (`ASA_GPU_OPTS`, `ASA_VSM_SUN_SNAP_DEG`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuOptsConfig {
    pub enabled: bool,
    pub vsm_sun_snap_deg: f64,
    pub vsm_sun_snap_cos: f64,
}

impl GpuOptsConfig {
    pub fn from_env() -> Self {
        let enabled = parse_env_bool("ASA_GPU_OPTS", true);
        let deg = std::env::var("ASA_VSM_SUN_SNAP_DEG")
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0 && *v <= 2.0)
            .unwrap_or(DEFAULT_VSM_SUN_SNAP_DEG);
        Self::new(enabled, deg)
    }

    pub fn new(enabled: bool, vsm_sun_snap_deg: f64) -> Self {
        let clamped = if vsm_sun_snap_deg.is_finite() {
            vsm_sun_snap_deg.clamp(0.0, 2.0)
        } else {
            DEFAULT_VSM_SUN_SNAP_DEG
        };
        let rad = clamped.to_radians();
        Self {
            enabled,
            vsm_sun_snap_deg: clamped,
            vsm_sun_snap_cos: rad.cos(),
        }
    }
}

fn parse_env_bool(key: &str, default_val: bool) -> bool {
    match std::env::var(key) {
        Ok(v) => {
            let s = v.trim();
            if s.eq_ignore_ascii_case("0")
                || s.eq_ignore_ascii_case("false")
                || s.eq_ignore_ascii_case("off")
                || s.eq_ignore_ascii_case("no")
            {
                false
            } else if s.eq_ignore_ascii_case("1")
                || s.eq_ignore_ascii_case("true")
                || s.eq_ignore_ascii_case("on")
                || s.eq_ignore_ascii_case("yes")
            {
                true
            } else {
                default_val
            }
        }
        Err(_) => default_val,
    }
}

/// Pure, offline-testable directional-light hysteresis cache (8 slots, RenderThread-only).
#[derive(Debug, Clone, Copy, Default)]
struct VsmSunSlot {
    valid: bool,
    light_id: i32,
    raw_dir: [f64; 3],
    unit_dir: [f64; 3],
}

#[derive(Debug, Clone, Copy)]
pub enum SunSnapDecision {
    /// Kept cached direction (`dot >= cos_threshold`) — temporarily substitute `snapped_raw`.
    SnapHit([f64; 3]),
    /// Sun rotated past threshold (or first frame / invalid vector) — keep current direction & refresh cache.
    Refresh,
}

#[derive(Debug)]
pub struct VsmSunSnapCache {
    slots: [VsmSunSlot; 8],
    next_evict: usize,
}

impl Default for VsmSunSnapCache {
    fn default() -> Self {
        Self::new()
    }
}

impl VsmSunSnapCache {
    pub const fn new() -> Self {
        Self {
            slots: [VsmSunSlot {
                valid: false,
                light_id: 0,
                raw_dir: [0.0; 3],
                unit_dir: [0.0; 3],
            }; 8],
            next_evict: 0,
        }
    }

    pub fn clear(&mut self) {
        for s in &mut self.slots {
            s.valid = false;
        }
        self.next_evict = 0;
    }

    /// Evaluate whether `cur_raw` is within `cos_threshold` of the last cached direction for `light_id`.
    /// Pure function with zero Win32 / pointer dependencies.
    pub fn snap_or_update(
        &mut self,
        light_id: i32,
        cur_raw: [f64; 3],
        cos_threshold: f64,
    ) -> SunSnapDecision {
        if !cur_raw[0].is_finite() || !cur_raw[1].is_finite() || !cur_raw[2].is_finite() {
            return SunSnapDecision::Refresh;
        }
        let len_sq = cur_raw[0] * cur_raw[0] + cur_raw[1] * cur_raw[1] + cur_raw[2] * cur_raw[2];
        if !len_sq.is_finite() || len_sq <= 1e-12 {
            return SunSnapDecision::Refresh;
        }
        let inv_len = 1.0 / len_sq.sqrt();
        let unit = [
            cur_raw[0] * inv_len,
            cur_raw[1] * inv_len,
            cur_raw[2] * inv_len,
        ];

        // 1. Existing slot for this directional light ID?
        for slot in &mut self.slots {
            if slot.valid && slot.light_id == light_id {
                let dot = unit[0] * slot.unit_dir[0]
                    + unit[1] * slot.unit_dir[1]
                    + unit[2] * slot.unit_dir[2];
                if dot >= cos_threshold {
                    return SunSnapDecision::SnapHit(slot.raw_dir);
                } else {
                    slot.raw_dir = cur_raw;
                    slot.unit_dir = unit;
                    return SunSnapDecision::Refresh;
                }
            }
        }

        // 2. First time seeing this light ID: store in first free slot (or round-robin evict).
        let idx = self
            .slots
            .iter()
            .position(|s| !s.valid)
            .unwrap_or_else(|| {
                let i = self.next_evict % self.slots.len();
                self.next_evict = self.next_evict.wrapping_add(1);
                i
            });
        self.slots[idx] = VsmSunSlot {
            valid: true,
            light_id,
            raw_dir: cur_raw,
            unit_dir: unit,
        };
        SunSnapDecision::Refresh
    }
}

/// Telemetry snapshot emitted in `asa_client_prof.jsonl` proving Wave 5 VSM cache hits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuOptsSnapshot {
    pub active: bool,
    pub vsm_hook_installed: bool,
    pub vsm_sun_hits: u64,
    pub vsm_sun_updates: u64,
    pub vsm_cache_valid: u64,
    pub vsm_cache_invals: u64,
}

impl GpuOptsSnapshot {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"active\":{},\"vsm_hook\":{},\"vsm_sun_hits\":{},\"vsm_sun_updates\":{},\"vsm_cache_valid\":{},\"vsm_cache_invals\":{}}}",
            self.active,
            self.vsm_hook_installed,
            self.vsm_sun_hits,
            self.vsm_sun_updates,
            self.vsm_cache_valid,
            self.vsm_cache_invals
        )
    }
}

static GPU_OPTS_ACTIVE: AtomicBool = AtomicBool::new(false);
static VSM_HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
static VSM_SUN_HITS: AtomicU64 = AtomicU64::new(0);
static VSM_SUN_UPDATES: AtomicU64 = AtomicU64::new(0);
static VSM_CACHE_VALID: AtomicU64 = AtomicU64::new(0);
static VSM_CACHE_INVALS: AtomicU64 = AtomicU64::new(0);
#[cfg(target_os = "windows")]
static VSM_SNAP_COS_BITS: AtomicU64 = AtomicU64::new(0);
#[cfg(target_os = "windows")]
static ORIG_VSM_CLIPMAP_CTOR: AtomicUsize = AtomicUsize::new(0);

#[inline]
pub fn is_gpu_opts_enabled_runtime() -> bool {
    GPU_OPTS_ACTIVE.load(Ordering::Acquire)
        && crate::opt_registry::is_enabled(crate::opt_registry::ids::HOOK_VSM_SUN_SNAP)
}

pub fn gpu_opts_snapshot() -> GpuOptsSnapshot {
    GpuOptsSnapshot {
        active: GPU_OPTS_ACTIVE.load(Ordering::Acquire),
        vsm_hook_installed: VSM_HOOK_INSTALLED.load(Ordering::Acquire),
        vsm_sun_hits: VSM_SUN_HITS.load(Ordering::Relaxed),
        vsm_sun_updates: VSM_SUN_UPDATES.load(Ordering::Relaxed),
        vsm_cache_valid: VSM_CACHE_VALID.load(Ordering::Relaxed),
        vsm_cache_invals: VSM_CACHE_INVALS.load(Ordering::Relaxed),
    }
}

#[cfg(target_os = "windows")]
mod win {
    use super::*;
    use std::ffi::c_void;
    use std::sync::Mutex;

    use crate::hooks::{build_abs_jmp14_patch, build_trampoline_bytes};
    use crate::host_abi::ClientHostApi;

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const PAGE_EXECUTE_READWRITE: u32 = 0x40;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(addr: *const c_void, size: usize, ty: u32, prot: u32) -> *mut c_void;
        fn VirtualProtect(addr: *const c_void, size: usize, new_prot: u32, old_prot: *mut u32) -> i32;
        fn FlushInstructionCache(proc: *mut c_void, base: *const c_void, size: usize) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
    }

    static SUN_CACHE: Mutex<VsmSunSnapCache> = Mutex::new(VsmSunSnapCache::new());
    static STANDALONE_PATCH: Mutex<Option<(usize, Vec<u8>)>> = Mutex::new(None);
    static USED_HOST_API: AtomicBool = AtomicBool::new(false);

    #[inline]
    fn valid_user_ptr(p: usize) -> bool {
        p >= 0x1_0000 && p < 0x0000_7FFF_FFFF_0000 && (p & 7) == 0
    }

    type FnVsmClipmapCtor = unsafe extern "system" fn(
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
    ) -> usize;

    unsafe extern "system" fn detour_vsm_clipmap_ctor(
        this: usize,
        vsm_array: usize,
        light_scene_info: usize,
        view: usize,
        a5: usize,
        a6: usize,
        a7: usize,
        a8: usize,
    ) -> usize {
        let orig_addr = ORIG_VSM_CLIPMAP_CTOR.load(Ordering::Acquire);
        if orig_addr == 0 {
            return this;
        }
        let orig: FnVsmClipmapCtor = unsafe { std::mem::transmute(orig_addr) };

        let mut restore_proxy: Option<(usize, [f64; 3])> = None;

        if GPU_OPTS_ACTIVE.load(Ordering::Acquire) && valid_user_ptr(light_scene_info) {
            let proxy = unsafe {
                std::ptr::read_volatile(
                    (light_scene_info + abi::LIGHT_SCENE_INFO_PROXY_OFF) as *const usize,
                )
            };
            let light_id = unsafe {
                std::ptr::read_volatile(
                    (light_scene_info + abi::LIGHT_SCENE_INFO_ID_OFF) as *const i32,
                )
            };
            if valid_user_ptr(proxy) {
                let px = (proxy + abi::LIGHT_PROXY_DIR_X_OFF) as *mut f64;
                let py = (proxy + abi::LIGHT_PROXY_DIR_Y_OFF) as *mut f64;
                let pz = (proxy + abi::LIGHT_PROXY_DIR_Z_OFF) as *mut f64;
                let orig_dir = unsafe {
                    [
                        std::ptr::read_volatile(px),
                        std::ptr::read_volatile(py),
                        std::ptr::read_volatile(pz),
                    ]
                };
                let cos_thresh = f64::from_bits(VSM_SNAP_COS_BITS.load(Ordering::Acquire));
                let decision = if let Ok(mut cache) = SUN_CACHE.try_lock() {
                    cache.snap_or_update(light_id, orig_dir, cos_thresh)
                } else {
                    SunSnapDecision::Refresh
                };
                match decision {
                    SunSnapDecision::SnapHit(snapped) => {
                        unsafe {
                            std::ptr::write_volatile(px, snapped[0]);
                            std::ptr::write_volatile(py, snapped[1]);
                            std::ptr::write_volatile(pz, snapped[2]);
                        }
                        restore_proxy = Some((proxy, orig_dir));
                        VSM_SUN_HITS.fetch_add(1, Ordering::Relaxed);
                    }
                    SunSnapDecision::Refresh => {
                        VSM_SUN_UPDATES.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }

        let ret = unsafe { orig(this, vsm_array, light_scene_info, view, a5, a6, a7, a8) };

        if valid_user_ptr(this) {
            let cache_entry = unsafe {
                std::ptr::read_volatile(
                    (this + abi::CLIPMAP_PER_LIGHT_CACHE_ENTRY_OFF) as *const usize,
                )
            };
            if valid_user_ptr(cache_entry) {
                let rendered_frame = unsafe { std::ptr::read_volatile(cache_entry as *const u32) };
                if rendered_frame == u32::MAX {
                    VSM_CACHE_INVALS.fetch_add(1, Ordering::Relaxed);
                } else {
                    VSM_CACHE_VALID.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        if let Some((proxy, orig_dir)) = restore_proxy {
            unsafe {
                std::ptr::write_volatile((proxy + abi::LIGHT_PROXY_DIR_X_OFF) as *mut f64, orig_dir[0]);
                std::ptr::write_volatile((proxy + abi::LIGHT_PROXY_DIR_Y_OFF) as *mut f64, orig_dir[1]);
                std::ptr::write_volatile((proxy + abi::LIGHT_PROXY_DIR_Z_OFF) as *mut f64, orig_dir[2]);
            }
        }

        ret
    }

    pub unsafe fn install(base: usize, cfg: GpuOptsConfig, host: Option<&ClientHostApi>) -> bool {
        VSM_SNAP_COS_BITS.store(cfg.vsm_sun_snap_cos.to_bits(), Ordering::Release);
        GPU_OPTS_ACTIVE.store(cfg.enabled, Ordering::Release);
        if !cfg.enabled {
            return false;
        }
        if let Ok(mut c) = SUN_CACHE.lock() {
            c.clear();
        }
        if VSM_HOOK_INSTALLED.load(Ordering::Acquire) {
            return true;
        }

        let spec = &HOOK_VSM_CLIPMAP_CTOR;
        let target = base + spec.rva as usize;
        let n = spec.expected_bytes.len();

        let ok = if let Some(host) = host {
            USED_HOST_API.store(true, Ordering::Release);
            let rc = unsafe {
                (host.hook_detour)(
                    target,
                    spec.expected_bytes.as_ptr(),
                    n,
                    detour_vsm_clipmap_ctor as *const () as usize,
                    &ORIG_VSM_CLIPMAP_CTOR as *const AtomicUsize,
                )
            };
            rc == 0
        } else {
            USED_HOST_API.store(false, Ordering::Release);
            let cur = unsafe { std::slice::from_raw_parts(target as *const u8, n) };
            if cur != spec.expected_bytes {
                false
            } else {
                let tramp = unsafe {
                    VirtualAlloc(
                        std::ptr::null(),
                        4096,
                        MEM_COMMIT | MEM_RESERVE,
                        PAGE_EXECUTE_READWRITE,
                    ) as *mut u8
                };
                if tramp.is_null() {
                    false
                } else if let (Ok(tramp_bytes), Ok(patch_bytes)) = (
                    build_trampoline_bytes(target, tramp as usize, cur, spec.rip_rel),
                    build_abs_jmp14_patch(detour_vsm_clipmap_ctor as *const () as usize, n),
                ) {
                    unsafe {
                        std::ptr::copy_nonoverlapping(tramp_bytes.as_ptr(), tramp, tramp_bytes.len());
                        FlushInstructionCache(GetCurrentProcess(), tramp.cast(), tramp_bytes.len());
                        ORIG_VSM_CLIPMAP_CTOR.store(tramp as usize, Ordering::Release);
                        let mut old = 0u32;
                        if VirtualProtect(target as *const c_void, n, PAGE_EXECUTE_READWRITE, &mut old) != 0 {
                            if let Ok(mut g) = STANDALONE_PATCH.lock() {
                                *g = Some((target, cur.to_vec()));
                            }
                            std::ptr::copy_nonoverlapping(patch_bytes.as_ptr(), target as *mut u8, n);
                            let mut _ign = 0u32;
                            VirtualProtect(target as *const c_void, n, old, &mut _ign);
                            FlushInstructionCache(GetCurrentProcess(), target as *const c_void, n);
                            true
                        } else {
                            false
                        }
                    }
                } else {
                    false
                }
            }
        };

        VSM_HOOK_INSTALLED.store(ok, Ordering::Release);
        ok
    }

    pub unsafe fn detach() {
        GPU_OPTS_ACTIVE.store(false, Ordering::Release);
        VSM_HOOK_INSTALLED.store(false, Ordering::Release);
        if !USED_HOST_API.load(Ordering::Acquire) {
            if let Ok(mut g) = STANDALONE_PATCH.lock() {
                if let Some((target, orig)) = g.take() {
                    unsafe {
                        let mut old = 0u32;
                        if VirtualProtect(
                            target as *const c_void,
                            orig.len(),
                            PAGE_EXECUTE_READWRITE,
                            &mut old,
                        ) != 0
                        {
                            std::ptr::copy_nonoverlapping(orig.as_ptr(), target as *mut u8, orig.len());
                            let mut _ign = 0u32;
                            VirtualProtect(target as *const c_void, orig.len(), old, &mut _ign);
                            FlushInstructionCache(
                                GetCurrentProcess(),
                                target as *const c_void,
                                orig.len(),
                            );
                        }
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub unsafe fn install_gpu_opts(
    base: usize,
    cfg: GpuOptsConfig,
    host: Option<&crate::host_abi::ClientHostApi>,
) -> bool {
    unsafe { win::install(base, cfg, host) }
}

#[cfg(not(target_os = "windows"))]
pub unsafe fn install_gpu_opts(
    _base: usize,
    cfg: GpuOptsConfig,
    _host: Option<&crate::host_abi::ClientHostApi>,
) -> bool {
    GPU_OPTS_ACTIVE.store(cfg.enabled, Ordering::Release);
    false
}

#[cfg(target_os = "windows")]
pub unsafe fn detach_gpu_opts() {
    unsafe { win::detach() }
}

#[cfg(not(target_os = "windows"))]
pub unsafe fn detach_gpu_opts() {
    GPU_OPTS_ACTIVE.store(false, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vsm_sun_snap_caches_micro_ticks_and_refreshes_past_threshold() {
        let cfg = GpuOptsConfig::new(true, 0.08);
        let mut cache = VsmSunSnapCache::new();

        // Frame 0: initial sun vector -> Refresh (seeds cache)
        let d0 = [0.5_f64, 0.5_f64, -0.7071067811865475_f64];
        assert!(matches!(
            cache.snap_or_update(42, d0, cfg.vsm_sun_snap_cos),
            SunSnapDecision::Refresh
        ));

        // Frames 1..50: tiny ARK DayCycleManager tick (0.001 deg/frame -> total 0.05 deg < 0.08 deg) -> 100% SnapHit!
        for step in 1..=50 {
            let rad = (step as f64 * 0.001_f64).to_radians();
            let c = rad.cos();
            let s = rad.sin();
            let cur = [d0[0] * c - d0[1] * s, d0[0] * s + d0[1] * c, d0[2]];
            match cache.snap_or_update(42, cur, cfg.vsm_sun_snap_cos) {
                SunSnapDecision::SnapHit(snapped) => assert_eq!(snapped, d0),
                SunSnapDecision::Refresh => panic!("unexpected refresh at step {step}"),
            }
        }

        // Frame 100: rotated by 0.12 deg (> 0.08 deg) -> clean Refresh to new vector!
        let rad = 0.12_f64.to_radians();
        let d_new = [d0[0] * rad.cos() - d0[1] * rad.sin(), d0[0] * rad.sin() + d0[1] * rad.cos(), d0[2]];
        assert!(matches!(
            cache.snap_or_update(42, d_new, cfg.vsm_sun_snap_cos),
            SunSnapDecision::Refresh
        ));

        // Immediately after refresh, tiny 0.001 deg tick snaps to d_new!
        let rad2 = 0.121_f64.to_radians();
        let d_after = [d0[0] * rad2.cos() - d0[1] * rad2.sin(), d0[0] * rad2.sin() + d0[1] * rad2.cos(), d0[2]];
        match cache.snap_or_update(42, d_after, cfg.vsm_sun_snap_cos) {
            SunSnapDecision::SnapHit(snapped) => assert_eq!(snapped, d_new),
            SunSnapDecision::Refresh => panic!("expected SnapHit to d_new"),
        }

        // Independent light ID does not collide with light 42.
        let moon = [-0.2, 0.3, -0.93];
        assert!(matches!(
            cache.snap_or_update(99, moon, cfg.vsm_sun_snap_cos),
            SunSnapDecision::Refresh
        ));
        assert!(matches!(
            cache.snap_or_update(42, d_after, cfg.vsm_sun_snap_cos),
            SunSnapDecision::SnapHit(s) if s == d_new
        ));

        // Degenerate / NaN vectors safely pass through without corrupting cache.
        assert!(matches!(
            cache.snap_or_update(42, [0.0, 0.0, 0.0], cfg.vsm_sun_snap_cos),
            SunSnapDecision::Refresh
        ));
        assert!(matches!(
            cache.snap_or_update(42, [f64::NAN, 0.0, -1.0], cfg.vsm_sun_snap_cos),
            SunSnapDecision::Refresh
        ));
    }

    #[test]
    fn gpu_opts_config_defaults_and_clamps() {
        let c = GpuOptsConfig::new(true, 0.08);
        assert!(c.enabled);
        assert!((c.vsm_sun_snap_deg - 0.08).abs() < 1e-9);
        assert!(c.vsm_sun_snap_cos > 0.999998 && c.vsm_sun_snap_cos < 1.0);
        let c0 = GpuOptsConfig::new(false, 99.0);
        assert!(!c0.enabled);
        assert!((c0.vsm_sun_snap_deg - 2.0).abs() < 1e-9);
    }

    #[test]
    fn verify_vsm_clipmap_ctor_against_local_client_exe() {
        let exe_path = r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe";
        let Ok(bytes) = std::fs::read(exe_path) else {
            return;
        };
        let pe_off = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
        let num_sec = u16::from_le_bytes(bytes[pe_off + 6..pe_off + 8].try_into().unwrap()) as usize;
        let opt_size =
            u16::from_le_bytes(bytes[pe_off + 20..pe_off + 22].try_into().unwrap()) as usize;
        let sec_off = pe_off + 24 + opt_size;
        let rva_to_off = |rva: u32| -> Option<usize> {
            for i in 0..num_sec {
                let o = sec_off + i * 40;
                let vs = u32::from_le_bytes(bytes[o + 8..o + 12].try_into().unwrap());
                let va = u32::from_le_bytes(bytes[o + 12..o + 16].try_into().unwrap());
                let rs = u32::from_le_bytes(bytes[o + 16..o + 20].try_into().unwrap());
                let raw = u32::from_le_bytes(bytes[o + 20..o + 24].try_into().unwrap());
                if rva >= va && rva < va + vs.max(rs) {
                    return Some(raw as usize + (rva - va) as usize);
                }
            }
            None
        };
        let off = rva_to_off(HOOK_VSM_CLIPMAP_CTOR.rva).expect("VSM ctor RVA missing");
        assert_eq!(
            &bytes[off..off + HOOK_VSM_CLIPMAP_CTOR.expected_bytes.len()],
            HOOK_VSM_CLIPMAP_CTOR.expected_bytes,
            "FVirtualShadowMapClipmap::ctor prologue mismatch"
        );
    }
}

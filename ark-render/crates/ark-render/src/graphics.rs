//! Fixes broken ARK graphics settings & live CVar application:
//! 1. Fixes `UUI_OptionsMenu::OnGraphicsQualityComboBoxChanged` Epic preset loading `0.94`
//!    blurry sub-native ResolutionScale instead of crisp `1.00` native resolution.
//! 2. Fixes `UShooterGameUserSettings::ApplySettings` checking `r.ScreenSpaceReflections == 1`
//!    (which disabled SSR for values `>= 2`) -> `>= 1`.
//! 3. Hooks `UShooterGameUserSettings::ApplySettings` (hot-swap safe) so:
//!    - Checking "High Quality Anisotropic Filtering" (`bHighQualityAnisotropicFiltering`)
//!      actually lifts `r.MaxAnisotropy` to `16` and refreshes live sampler states immediately
//!      (stock `BaseScalability.ini` silently capped it at `4` on High Textures!).
//!    - High/Epic texture quality (`sg.TextureQuality >= 2`) sizes `r.Streaming.PoolSize` to
//!      match the GPU's real dedicated VRAM (e.g. `4500–5000 MB` on an 8 GB RTX 3070 instead of
//!      starving at `2500 MB`, eliminating texture pop-in and `RHIAsyncCreateTexture2D` stalls).
//!    - Opt-in low-RAM profile: `ARK_TEXTURE_POOL_MB=low|balanced|<MB>` hard-caps
//!      `r.Streaming.PoolSize` (512/1024 MB tiers, clamped 128..=2048) and wins over the
//!      VRAM-aware raise. Unset/`off` preserves the raise behaviour byte-identically.
//!    - Durable in-game Frame Rate Cap (`ark-map-settings.json` -> `fps_cap`) is enforced live
//!      via `t.MaxFPS` on startup, payload hot-reload, slider/preset changes, `ApplySettings`,
//!      and map transitions (`GWorld` change), without touching `GameUserSettings.ini`.
//!      (PDB-verified: ARK's 4.5-era `UGameUserSettings` has no `FrameRateLimit` field and
//!      `UEngine::GetMaxTickRate` reads solely `t.MaxFPS`.)
//! Never overwrites `GameUserSettings.ini` or silently changes user-chosen presets.

use crate::map::settings;
use crate::ue::{sym, wide};
use core::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};

const SYM_GUS_VTABLE: &str = "??_7UShooterGameUserSettings@@6B@";
const SYM_GUS_APPLY: &str = "?ApplySettings@UShooterGameUserSettings@@UEAAX_N@Z";
const SYM_GUS_GET: &str = "?GetUserSettings@UShooterGameUserSettings@@SAPEAV1@XZ";
const SYM_OPT_QUALITY_CHANGED: &str =
    "?OnGraphicsQualityComboBoxChanged@UUI_OptionsMenu@@QEAAXAEBVFString@@@Z";
const SYM_SETUP_SINGLETON: &str = "?SetupSingleton@IConsoleManager@@CAXXZ";
const SYM_CVAR_SET_INT: &str = "?Set@IConsoleVariable@@QEAAXHW4EConsoleVariableFlags@@@Z";
const SYM_CVAR_SET_FLOAT: &str = "?Set@IConsoleVariable@@QEAAXMW4EConsoleVariableFlags@@@Z";
const SYM_REFRESH_SAMPLERS: &str = "?RefreshSamplerStatesCallback@@YAXXZ";
const SYM_GWORLD: &str = "?GWorld@@3VUWorldProxy@@A";

/// `EConsoleVariableFlags::ECVF_SetByCode` (`0x0800_0000`, matches stock `ApplySettings`).
const ECVF_SET_BY_CODE: u32 = 0x0800_0000;

/// PDB-verified offsets inside `UShooterGameUserSettings` (build 21291776):
/// - `ScalabilityQuality` (`+0x002c`) + `TextureQuality` (`+0x0014`) = `+0x0040`
/// - `bHighQualityAnisotropicFiltering` = `+0x01b2`
const GUS_TEXTURE_QUALITY_OFF: usize = 0x0040;
const GUS_HIGH_QUALITY_AF_OFF: usize = 0x01b2;

/// `IConsoleManager` vtable slot for `FindConsoleVariable(const TCHAR* Name)` (`+0x80` = slot 16,
/// verified in `UShooterGameUserSettings::ApplySettings` at `0106afad`).
const CM_FIND_CVAR_VTABLE_OFF: usize = 0x80;
/// `IConsoleVariable` vtable slot for `GetFloat()` (`+0x68` = slot 13, verified in
/// `pdbscan client class IConsoleVariable` and `UShooterGameUserSettings::ApplySettings` at `0106b090`).
const CVAR_GET_FLOAT_VTABLE_OFF: usize = 0x68;

type ApplySettingsFn = unsafe extern "system" fn(*mut c_void, bool);
type GetUserSettingsFn = unsafe extern "system" fn() -> *mut c_void;
type FindCvarFn = unsafe extern "system" fn(*mut c_void, *const u16) -> *mut c_void;
type SetIntCvarFn = unsafe extern "system" fn(*mut c_void, i32, u32);
type SetFloatCvarFn = unsafe extern "system" fn(*mut c_void, f32, u32);
type GetFloatCvarFn = unsafe extern "system" fn(*mut c_void) -> f32;
type RefreshSamplersFn = unsafe extern "system" fn();

struct GraphicsFns {
    orig_apply: ApplySettingsFn,
    get_user_settings: Option<GetUserSettingsFn>,
    cm_singleton_ptr: Option<usize>,
    cvar_set_int: Option<SetIntCvarFn>,
    cvar_set_float: Option<SetFloatCvarFn>,
    gworld_ptr: Option<usize>,
    refresh_samplers: Option<RefreshSamplersFn>,
}

static FNS: OnceLock<GraphicsFns> = OnceLock::new();
static APPLIED_ONCE: AtomicBool = AtomicBool::new(false);
static FPS_CAP_APPLIED_ONCE: AtomicBool = AtomicBool::new(false);
/// `0` = clean, `1` = changed during live slider drag (apply silently), `2` = saved/persisted (apply + log).
static FPS_CAP_DIRTY: AtomicU8 = AtomicU8::new(0);
/// Tracks the last logged explicit FPS cap (`u32::MAX` = none logged yet) so unrelated settings saves don't spam logs.
static LAST_LOGGED_FPS_CAP: AtomicU32 = AtomicU32::new(u32::MAX);
/// Tracks `*GWorld` so every map transition (`LoadMap` / `Browse` / return to menu) re-asserts `t.MaxFPS`.
static LAST_GWORLD: AtomicUsize = AtomicUsize::new(0);

/// Converts the durable `fps_cap` setting (`None` = untouched default, `Some(0)` = explicit Unlimited,
/// `Some(30..=360)` = explicit FPS cap) into the `t.MaxFPS` float value to apply, or `None` to leave
/// ARK's current `t.MaxFPS` untouched.
#[inline]
pub fn fps_cap_to_cvar_value(cap: Option<u32>) -> Option<f32> {
    cap.map(|v| settings::sanitize_fps_cap(v) as f32)
}

/// Signals `graphics::on_game_tick()` to apply the updated `fps_cap` on the very next Game Thread tick.
/// Uses `persisted = false` while dragging the slider (zero log spam) and `persisted = true` on release/preset click.
pub fn notify_fps_cap_changed(persisted: bool) {
    let want: u8 = if persisted { 2 } else { 1 };
    let _ = FPS_CAP_DIRTY.fetch_max(want, Ordering::AcqRel);
}

/// Named low-RAM texture-pool tiers for `ARK_TEXTURE_POOL_MB`.
/// `512` matches the Tiny stream RAM-cache cap already accepted as a client budget;
/// `1024` is the balanced tier (2x headroom, still 4-5x below the VRAM-aware raise).
pub const TEXTURE_POOL_LOW_MB: i32 = 512;
pub const TEXTURE_POOL_BALANCED_MB: i32 = 1024;
/// Accepted range for an explicit numeric cap. Below `128` MB UE4.5 texture streaming
/// thrashes (constant re-upload); above `2048` MB the setting stops being a low-RAM
/// profile, so larger values clamp instead of silently disabling the cap and letting
/// the VRAM-aware raise (up to 6144 MB) take over.
pub const TEXTURE_POOL_MIN_MB: i32 = 128;
pub const TEXTURE_POOL_MAX_MB: i32 = 2048;

/// Parses `ARK_TEXTURE_POOL_MB` into a hard `r.Streaming.PoolSize` cap (MB), or `None`
/// (profile off, stock/VRAM-aware behaviour preserved exactly).
/// Accepts `low` (=512), `balanced` (=1024), decimals (`512`), `512mb`/`512mib`, and
/// `1gb`/`1gib` (=1024). `0`/`off`/`default`/`none`, empty, unset, and unparseable
/// values are all off — a typo can never raise the pool or disable an unrelated fix.
/// Numeric values clamp to `TEXTURE_POOL_MIN_MB..=TEXTURE_POOL_MAX_MB`.
pub fn parse_texture_pool_cap_mb(raw: Option<&str>) -> Option<i32> {
    let s = raw?.trim().to_ascii_lowercase();
    let s = s.split_whitespace().next().unwrap_or("");
    match s {
        "" | "0" | "off" | "default" | "none" => None,
        "low" => Some(TEXTURE_POOL_LOW_MB),
        "balanced" => Some(TEXTURE_POOL_BALANCED_MB),
        _ => {
            let (digits, mult) = if let Some(d) = s.strip_suffix("gib").or_else(|| s.strip_suffix("gb")) {
                (d, 1024)
            } else if let Some(d) = s.strip_suffix("mib").or_else(|| s.strip_suffix("mb")) {
                (d, 1)
            } else {
                (s, 1)
            };
            let parsed: i64 = digits.parse().ok()?;
            let mb = parsed.saturating_mul(mult);
            if mb <= 0 {
                None
            } else {
                Some(mb.clamp(TEXTURE_POOL_MIN_MB as i64, TEXTURE_POOL_MAX_MB as i64) as i32)
            }
        }
    }
}

/// The process's explicit low-RAM cap from `ARK_TEXTURE_POOL_MB`, read once (cached).
pub fn texture_pool_cap_mb() -> Option<i32> {
    static CAP: OnceLock<Option<i32>> = OnceLock::new();
    *CAP.get_or_init(|| parse_texture_pool_cap_mb(std::env::var("ARK_TEXTURE_POOL_MB").ok().as_deref()))
}

/// Effective `r.Streaming.PoolSize` (MB): an explicit low-RAM cap wins over everything
/// (even on small-VRAM GPUs / low texture quality, where the raise path returns `None`),
/// otherwise the existing VRAM-aware behaviour applies unchanged.
pub fn compute_effective_texture_pool_mb(
    dedicated_vram_mb: u64,
    texture_quality: i32,
    cap_mb: Option<i32>,
) -> Option<i32> {
    if let Some(cap) = cap_mb {
        return Some(cap.clamp(TEXTURE_POOL_MIN_MB, TEXTURE_POOL_MAX_MB));
    }
    compute_vram_texture_pool_mb(dedicated_vram_mb, texture_quality)
}

/// Computes a safe VRAM-aware `r.Streaming.PoolSize` (MB) for `sg.TextureQuality` (`0..=3`).
/// Returns `None` on low-VRAM GPUs (`< 6 GB`) or Low/Medium textures (`< 2`) so we never risk
/// VRAM pressure on smaller cards and only fix the 2500 MB starvation cap on 8 GB+ GPUs.
pub fn compute_vram_texture_pool_mb(dedicated_vram_mb: u64, texture_quality: i32) -> Option<i32> {
    if texture_quality < 2 || dedicated_vram_mb < 6_000 {
        return None;
    }
    // Keep >= 2.5–3.0 GB headroom for render targets, shadow maps, TrueSky, and DWM.
    let safe_budget = dedicated_vram_mb.saturating_mul(62) / 100;
    let target = if texture_quality >= 3 {
        // Epic textures: stock is 5000 MB; allow up to 6144 MB on 10+ GB cards.
        safe_budget.clamp(4_800, 6_144)
    } else {
        // High textures (sg.TextureQuality=2): stock starves 8 GB GPUs at 2500 MB -> lift to 4500–5120 MB.
        safe_budget.clamp(4_200, 5_120)
    };
    Some(target as i32)
}

/// Decodes `IConsoleManager::Singleton` address from `IConsoleManager::SetupSingleton` prologue:
/// `+0x00`: `48 83 ec 28` (`sub rsp, 28h`)
/// `+0x04`: `48 83 3d <disp32> 00` (`cmp qword ptr [rip+disp32], 0`)
pub fn decode_console_manager_singleton(setup_addr: usize, bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 12 || bytes[0..4] != [0x48, 0x83, 0xec, 0x28] || bytes[4..7] != [0x48, 0x83, 0x3d] || bytes[11] != 0x00 {
        return None;
    }
    let disp = i32::from_le_bytes(bytes[7..11].try_into().ok()?) as isize;
    Some(setup_addr.wrapping_add(12).wrapping_add_signed(disp))
}

/// Queries the primary GPU's dedicated VRAM in MB via DXGI (`CreateDXGIFactory1`), cached once.
fn dedicated_vram_mb() -> u64 {
    static VRAM_MB: OnceLock<u64> = OnceLock::new();
    *VRAM_MB.get_or_init(|| {
        #[repr(C)]
        struct Guid {
            d1: u32,
            d2: u16,
            d3: u16,
            d4: [u8; 8],
        }
        #[repr(C)]
        struct DxgiAdapterDesc1 {
            description: [u16; 128],
            vendor_id: u32,
            device_id: u32,
            sub_sys_id: u32,
            revision: u32,
            dedicated_video_memory: usize,
            dedicated_system_memory: usize,
            shared_system_memory: usize,
            adapter_luid: [u32; 2],
            flags: u32,
        }
        // IID_IDXGIFactory1 = {770aae78-f26f-4dba-a829-253c83d1b387}
        const IID_DXGI_FACTORY1: Guid = Guid {
            d1: 0x770a_ae78,
            d2: 0xf26f,
            d3: 0x4dba,
            d4: [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
        };
        const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;

        type CreateFactory1Fn = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> i32;
        type EnumAdapters1Fn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
        type GetDesc1Fn = unsafe extern "system" fn(*mut c_void, *mut DxgiAdapterDesc1) -> i32;
        type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;

        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
        let dll_name = wide("dxgi.dll");
        let hmod = unsafe {
            let h = GetModuleHandleW(dll_name.as_ptr());
            if h.is_null() { LoadLibraryW(dll_name.as_ptr()) } else { h }
        };
        if hmod.is_null() {
            return 0;
        }
        let Some(p) = (unsafe { GetProcAddress(hmod, b"CreateDXGIFactory1\0".as_ptr()) }) else {
            return 0;
        };
        let create_factory: CreateFactory1Fn = unsafe { std::mem::transmute(p) };
        let mut factory: *mut c_void = std::ptr::null_mut();
        if unsafe { create_factory(&IID_DXGI_FACTORY1, &mut factory) } < 0 || factory.is_null() {
            return 0;
        }
        let mut best_mb = 0u64;
        let vt = unsafe { *(factory as *const *const usize) };
        // IDXGIFactory1::EnumAdapters1 is vtable slot 12; IUnknown::Release is slot 2.
        let enum_adapters1: EnumAdapters1Fn = unsafe { std::mem::transmute(*vt.add(12)) };
        let factory_release: ReleaseFn = unsafe { std::mem::transmute(*vt.add(2)) };
        for idx in 0..8u32 {
            let mut adapter: *mut c_void = std::ptr::null_mut();
            if unsafe { enum_adapters1(factory, idx, &mut adapter) } < 0 || adapter.is_null() {
                break;
            }
            let avt = unsafe { *(adapter as *const *const usize) };
            // IDXGIAdapter1::GetDesc1 is vtable slot 10; IUnknown::Release is slot 2.
            let get_desc1: GetDesc1Fn = unsafe { std::mem::transmute(*avt.add(10)) };
            let adapter_release: ReleaseFn = unsafe { std::mem::transmute(*avt.add(2)) };
            let mut desc: DxgiAdapterDesc1 = unsafe { std::mem::zeroed() };
            if unsafe { get_desc1(adapter, &mut desc) } >= 0 && (desc.flags & DXGI_ADAPTER_FLAG_SOFTWARE) == 0 {
                let mb = (desc.dedicated_video_memory as u64) / (1024 * 1024);
                best_mb = best_mb.max(mb);
            }
            unsafe { adapter_release(adapter) };
        }
        unsafe { factory_release(factory) };
        best_mb
    })
}

unsafe fn find_cvar(f: &GraphicsFns, name: &str) -> *mut c_void {
    let Some(singleton_addr) = f.cm_singleton_ptr else {
        return std::ptr::null_mut();
    };
    let cm = unsafe { *(singleton_addr as *const *mut c_void) };
    if (cm as usize) < 0x10000 {
        return std::ptr::null_mut();
    }
    let vt = unsafe { *(cm as *const *const usize) };
    if (vt as usize) < 0x10000 {
        return std::ptr::null_mut();
    }
    let find_cvar: FindCvarFn = unsafe { std::mem::transmute(*vt.add(CM_FIND_CVAR_VTABLE_OFF / 8)) };
    let wname = wide(name);
    let cvar = unsafe { find_cvar(cm, wname.as_ptr()) };
    if (cvar as usize) < 0x10000 {
        std::ptr::null_mut()
    } else {
        cvar
    }
}

unsafe fn set_int_cvar(f: &GraphicsFns, name: &str, value: i32) -> bool {
    let Some(set_int) = f.cvar_set_int else {
        return false;
    };
    let cvar = unsafe { find_cvar(f, name) };
    if cvar.is_null() {
        return false;
    }
    unsafe { set_int(cvar, value, ECVF_SET_BY_CODE) };
    true
}

unsafe fn get_float_cvar(f: &GraphicsFns, name: &str) -> Option<f32> {
    let cvar = unsafe { find_cvar(f, name) };
    if cvar.is_null() {
        return None;
    }
    let vt = unsafe { *(cvar as *const *const usize) };
    if (vt as usize) < 0x10000 {
        return None;
    }
    let get_float: GetFloatCvarFn = unsafe { std::mem::transmute(*vt.add(CVAR_GET_FLOAT_VTABLE_OFF / 8)) };
    Some(unsafe { get_float(cvar) })
}

unsafe fn set_float_cvar(f: &GraphicsFns, name: &str, value: f32) -> bool {
    let Some(set_float) = f.cvar_set_float else {
        return false;
    };
    let cvar = unsafe { find_cvar(f, name) };
    if cvar.is_null() {
        return false;
    }
    unsafe { set_float(cvar, value, ECVF_SET_BY_CODE) };
    true
}

/// Applies the user's durable `fps_cap` to `t.MaxFPS` on the Game Thread.
/// Returns `true` when no cap is set (`None`) or when `t.MaxFPS` was written successfully;
/// returns `false` if `IConsoleManager` is not yet initialized (caller retries on the next tick).
unsafe fn apply_fps_cap(f: &GraphicsFns, reason: &str, log_if_set: bool) -> bool {
    let cap = settings::snapshot().fps_cap;
    let Some(target) = fps_cap_to_cvar_value(cap) else {
        return true;
    };
    if !unsafe { set_float_cvar(f, "t.MaxFPS", target) } {
        return false;
    }
    let readback = unsafe { get_float_cvar(f, "t.MaxFPS") }.unwrap_or(target);
    let sanitized = cap.map(settings::sanitize_fps_cap).unwrap_or(0);
    let prev_logged = LAST_LOGGED_FPS_CAP.load(Ordering::Relaxed);
    let should_log = log_if_set && (reason != "settings_saved" || prev_logged != sanitized);
    if should_log {
        LAST_LOGGED_FPS_CAP.store(sanitized, Ordering::Relaxed);
        crate::log(&format!(
            "graphics: applied durable t.MaxFPS={target:.0} (readback={readback:.1}, reason={reason})"
        ));
        crate::diag::event(
            "graphics",
            &format!("t.MaxFPS={target:.0}"),
            &format!("\"fps_cap\":{sanitized},\"readback\":{readback:.1},\"reason\":\"{reason}\""),
        );
    }
    true
}

unsafe fn apply_live_fixes_for(gus: *mut c_void, f: &GraphicsFns) {
    if (gus as usize) < 0x10000 {
        return;
    }
    let tex_quality = unsafe { *((gus as *const u8).add(GUS_TEXTURE_QUALITY_OFF) as *const i32) };
    let hq_af = unsafe { *((gus as *const u8).add(GUS_HIGH_QUALITY_AF_OFF)) } != 0;

    let mut applied_parts = Vec::new();
    if hq_af && unsafe { set_int_cvar(f, "r.MaxAnisotropy", 16) } {
        if let Some(refresh) = f.refresh_samplers {
            unsafe { refresh() };
        }
        applied_parts.push("r.MaxAnisotropy=16".to_string());
    }

    let vram_mb = dedicated_vram_mb();
    let cap_mb = texture_pool_cap_mb();
    if let Some(pool_mb) = compute_effective_texture_pool_mb(vram_mb, tex_quality, cap_mb) {
        if unsafe { set_int_cvar(f, "r.Streaming.PoolSize", pool_mb) } {
            if cap_mb.is_some() {
                applied_parts.push(format!(
                    "r.Streaming.PoolSize={pool_mb}MB (low-RAM cap ARK_TEXTURE_POOL_MB, VRAM {vram_mb}MB, texQ={tex_quality})"
                ));
            } else {
                applied_parts.push(format!("r.Streaming.PoolSize={pool_mb}MB (VRAM {vram_mb}MB, texQ={tex_quality})"));
            }
        }
    }

    if !applied_parts.is_empty() {
        crate::log(&format!("graphics: live settings applied ({})", applied_parts.join(", ")));
    }
}

unsafe extern "system" fn apply_settings_hook(gus: *mut c_void, check_cmd_overrides: bool) {
    if let Some(f) = FNS.get() {
        unsafe { (f.orig_apply)(gus, check_cmd_overrides) };
        if !crate::host::is_deactivated() {
            APPLIED_ONCE.store(true, Ordering::Relaxed);
            unsafe { apply_live_fixes_for(gus, f) };
            if unsafe { apply_fps_cap(f, "ApplySettings", true) } {
                FPS_CAP_APPLIED_ONCE.store(true, Ordering::Relaxed);
            }
        }
    }
}

/// Runs on the Game Thread each tick:
/// 1. Ensures 16x AF / VRAM texture pool apply once even after mid-game payload hot-swap.
/// 2. Enforces durable `fps_cap` -> `t.MaxFPS` on first tick (boot / hot-swap), immediately on
///    slider/preset changes, and after every map travel (`GWorld` change).
pub fn on_game_tick() {
    if crate::host::is_deactivated() {
        return;
    }
    let Some(f) = FNS.get() else {
        return;
    };

    if !APPLIED_ONCE.load(Ordering::Relaxed) {
        if let Some(get_gus) = f.get_user_settings {
            let gus = unsafe { get_gus() };
            if (gus as usize) >= 0x10000 && !APPLIED_ONCE.swap(true, Ordering::Relaxed) {
                unsafe { apply_live_fixes_for(gus, f) };
            }
        } else {
            APPLIED_ONCE.store(true, Ordering::Relaxed);
        }
    }

    // Track `GWorld` pointer transitions so every `LoadMap` / `Browse` / return-to-menu re-asserts `t.MaxFPS`.
    let mut world_changed = false;
    if let Some(gw_addr) = f.gworld_ptr {
        let cur_world = unsafe { *(gw_addr as *const usize) };
        if cur_world >= 0x10000 {
            let prev = LAST_GWORLD.swap(cur_world, Ordering::Relaxed);
            if prev != 0 && prev != cur_world {
                world_changed = true;
            }
        }
    }

    let dirty = FPS_CAP_DIRTY.swap(0, Ordering::AcqRel);
    if dirty != 0 {
        let persisted = dirty >= 2;
        let reason = if persisted { "settings_saved" } else { "drag" };
        if unsafe { apply_fps_cap(f, reason, persisted) } {
            FPS_CAP_APPLIED_ONCE.store(true, Ordering::Relaxed);
        } else {
            let _ = FPS_CAP_DIRTY.fetch_max(dirty, Ordering::AcqRel);
        }
    } else if !FPS_CAP_APPLIED_ONCE.load(Ordering::Relaxed) {
        if unsafe { apply_fps_cap(f, "startup", true) } {
            FPS_CAP_APPLIED_ONCE.store(true, Ordering::Relaxed);
        }
    } else if world_changed {
        if !unsafe { apply_fps_cap(f, "world_change", true) } {
            let _ = FPS_CAP_DIRTY.fetch_max(2, Ordering::AcqRel);
        }
    }
}

pub fn install() {
    if crate::has_switch("-noarkgraphicsfix") {
        return;
    }
    let mut byte_fixes = 0usize;

    // 1. Fix Epic preset setting 94% blurry ResolutionScale (`0.94f` -> `1.00f` native).
    if let Some(opt_addr) = sym(SYM_OPT_QUALITY_CHANGED) {
        const EXPECTED_94: [u8; 8] = [0xf3, 0x0f, 0x10, 0x0d, 0x22, 0xbe, 0x3e, 0x03];
        const PATCHED_100: [u8; 8] = [0xf3, 0x0f, 0x10, 0x0d, 0xf2, 0xa8, 0x1c, 0x03];
        if unsafe { crate::host::patch_bytes_once(opt_addr + 0x766, &EXPECTED_94, &PATCHED_100) }.is_ok() {
            byte_fixes += 1;
        }
    }

    // 2. Fix `UShooterGameUserSettings::ApplySettings` `r.ScreenSpaceReflections == 1` -> `>= 1`.
    if let Some(apply_addr) = sym(SYM_GUS_APPLY) {
        const EXPECTED_SSR: [u8; 10] = [0x83, 0xbc, 0x24, 0x90, 0x00, 0x00, 0x00, 0x01, 0x75, 0x07];
        const PATCHED_SSR: [u8; 10] = [0x83, 0xbc, 0x24, 0x90, 0x00, 0x00, 0x00, 0x01, 0x7c, 0x07];
        if unsafe { crate::host::patch_bytes_once(apply_addr + 0xe7d, &EXPECTED_SSR, &PATCHED_SSR) }.is_ok() {
            byte_fixes += 1;
        }
    }

    // 3. Hook `UShooterGameUserSettings::ApplySettings` for live 16x AF & VRAM-aware texture pool.
    let cm_singleton_ptr = sym(SYM_SETUP_SINGLETON).and_then(|addr| {
        let bytes = unsafe { std::slice::from_raw_parts(addr as *const u8, 16) };
        decode_console_manager_singleton(addr, bytes)
    });
    let mut hooked = false;
    if let (Some(vt), Some(apply_addr)) = (sym(SYM_GUS_VTABLE), sym(SYM_GUS_APPLY)) {
        let _ = FNS.set(GraphicsFns {
            orig_apply: unsafe { std::mem::transmute::<usize, ApplySettingsFn>(apply_addr) },
            get_user_settings: sym(SYM_GUS_GET).map(|a| unsafe { std::mem::transmute(a) }),
            cm_singleton_ptr,
            cvar_set_int: sym(SYM_CVAR_SET_INT).map(|a| unsafe { std::mem::transmute(a) }),
            cvar_set_float: sym(SYM_CVAR_SET_FLOAT).map(|a| unsafe { std::mem::transmute(a) }),
            gworld_ptr: sym(SYM_GWORLD),
            refresh_samplers: sym(SYM_REFRESH_SAMPLERS).map(|a| unsafe { std::mem::transmute(a) }),
        });
        if unsafe {
            crate::host::hook_vtable_cached(
                vt,
                100,
                apply_addr,
                apply_settings_hook as ApplySettingsFn as usize,
            )
        }
        .is_ok()
        {
            hooked = true;
        }
    }

    if byte_fixes > 0 || hooked {
        crate::log(&format!(
            "graphics: live settings fixes installed (byte_patches={byte_fixes}/2, apply_hook={hooked})"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vram_texture_pool_lifts_starved_high_textures_on_8gb_plus_and_spares_small_gpus() {
        // 4 GB card: never override stock.
        assert_eq!(compute_vram_texture_pool_mb(4_096, 2), None);
        assert_eq!(compute_vram_texture_pool_mb(4_096, 3), None);
        // Low/Medium textures: respect user's low-VRAM choice.
        assert_eq!(compute_vram_texture_pool_mb(8_192, 0), None);
        assert_eq!(compute_vram_texture_pool_mb(8_192, 1), None);
        // 8 GB RTX 3070 on High textures (sg.TextureQuality=2): lifts 2500 MB -> ~5079 MB (clamped <= 5120).
        let pool_high = compute_vram_texture_pool_mb(8_192, 2).unwrap();
        assert!((4_500..=5_120).contains(&pool_high), "got {pool_high}");
        // 8 GB RTX 3070 on Epic textures: ~5079 MB.
        let pool_epic = compute_vram_texture_pool_mb(8_192, 3).unwrap();
        assert!((4_800..=5_200).contains(&pool_epic), "got {pool_epic}");
        // 16 GB GPU on Epic: clamped at 6144 MB.
        assert_eq!(compute_vram_texture_pool_mb(16_384, 3), Some(6_144));
    }

    #[test]
    fn low_ram_texture_pool_cap_parses_tiers_suffixes_and_clamps() {
        // Off: unset/empty/explicit-off/garbage never changes stock behaviour.
        for raw in [None, Some(""), Some("  "), Some("0"), Some("off"), Some("OFF"), Some("default"), Some("none"), Some("banana"), Some("-5")] {
            assert_eq!(parse_texture_pool_cap_mb(raw), None, "{raw:?}");
        }
        // Named tiers and suffixed/decimals forms.
        assert_eq!(parse_texture_pool_cap_mb(Some("low")), Some(512));
        assert_eq!(parse_texture_pool_cap_mb(Some(" LOW ")), Some(512));
        assert_eq!(parse_texture_pool_cap_mb(Some("balanced")), Some(1024));
        assert_eq!(parse_texture_pool_cap_mb(Some("512")), Some(512));
        assert_eq!(parse_texture_pool_cap_mb(Some("512mb")), Some(512));
        assert_eq!(parse_texture_pool_cap_mb(Some("512MiB")), Some(512));
        assert_eq!(parse_texture_pool_cap_mb(Some("1gb")), Some(1024));
        assert_eq!(parse_texture_pool_cap_mb(Some("1GiB")), Some(1024));
        assert_eq!(parse_texture_pool_cap_mb(Some("768")), Some(768));
        // Clamps: below the thrash floor up to 128, above the low-RAM ceiling down to 2048
        // (never silently off, which would let the raise path restore a ~5 GB pool).
        assert_eq!(parse_texture_pool_cap_mb(Some("64")), Some(128));
        assert_eq!(parse_texture_pool_cap_mb(Some("4096")), Some(2048));
        assert_eq!(parse_texture_pool_cap_mb(Some("999999999gib")), Some(2048));
    }

    #[test]
    fn low_ram_cap_wins_over_vram_raise_and_default_is_byte_identical() {
        // Default (no cap): the existing sparing/raise behaviour, unchanged.
        for (vram, tq) in [(4_096, 2), (4_096, 3), (8_192, 0), (8_192, 1)] {
            assert_eq!(compute_effective_texture_pool_mb(vram, tq, None), None, "{vram}/{tq}");
        }
        assert_eq!(
            compute_effective_texture_pool_mb(8_192, 2, None),
            compute_vram_texture_pool_mb(8_192, 2)
        );
        assert_eq!(
            compute_effective_texture_pool_mb(16_384, 3, None),
            compute_vram_texture_pool_mb(16_384, 3)
        );
        // Explicit cap wins everywhere the raise would fire...
        assert_eq!(compute_effective_texture_pool_mb(8_192, 2, Some(512)), Some(512));
        assert_eq!(compute_effective_texture_pool_mb(8_192, 3, Some(1024)), Some(1024));
        assert_eq!(compute_effective_texture_pool_mb(16_384, 3, Some(512)), Some(512));
        // ...and also where the raise spares small GPUs / low quality (hard cap = hard cap).
        assert_eq!(compute_effective_texture_pool_mb(4_096, 2, Some(512)), Some(512));
        assert_eq!(compute_effective_texture_pool_mb(8_192, 0, Some(1024)), Some(1024));
        assert_eq!(compute_effective_texture_pool_mb(0, 0, Some(512)), Some(512));
        // A cap constructed programmatically is clamped to the same rails.
        assert_eq!(compute_effective_texture_pool_mb(8_192, 3, Some(1)), Some(128));
        assert_eq!(compute_effective_texture_pool_mb(8_192, 3, Some(99_999)), Some(2048));
    }

    #[test]
    fn decodes_console_manager_singleton_rip_disp() {
        // Matches ShooterGame.exe SetupSingleton at 0x021f0600 -> 0x04b68558 (disp = +0x02977f4c).
        let base = 0x1_4000_0000usize;
        let setup = base + 0x021f_0600;
        let disp: i32 = 0x0297_7f4c;
        let mut bytes = [0u8; 12];
        bytes[0..4].copy_from_slice(&[0x48, 0x83, 0xec, 0x28]);
        bytes[4..7].copy_from_slice(&[0x48, 0x83, 0x3d]);
        bytes[7..11].copy_from_slice(&disp.to_le_bytes());
        bytes[11] = 0x00;
        assert_eq!(
            decode_console_manager_singleton(setup, &bytes),
            Some(base + 0x04b6_8558)
        );
    }

    #[test]
    fn fps_cap_to_cvar_value_preserves_default_unlimited_and_clamped_caps() {
        // Untouched default leaves ARK's `t.MaxFPS` alone.
        assert_eq!(fps_cap_to_cvar_value(None), None);
        // Explicit Unlimited maps to `0.0` (`UEngine::GetMaxTickRate` treats `<= 0` as uncapped).
        assert_eq!(fps_cap_to_cvar_value(Some(0)), Some(0.0));
        // Explicit caps clamp safely to `30..=360`.
        assert_eq!(fps_cap_to_cvar_value(Some(10)), Some(30.0));
        assert_eq!(fps_cap_to_cvar_value(Some(90)), Some(90.0));
        assert_eq!(fps_cap_to_cvar_value(Some(144)), Some(144.0));
        assert_eq!(fps_cap_to_cvar_value(Some(360)), Some(360.0));
        assert_eq!(fps_cap_to_cvar_value(Some(999)), Some(360.0));
    }

    #[test]
    fn notify_fps_cap_changed_upgrades_drag_to_persisted_without_downgrading() {
        FPS_CAP_DIRTY.store(0, Ordering::SeqCst);
        notify_fps_cap_changed(false);
        assert_eq!(FPS_CAP_DIRTY.load(Ordering::SeqCst), 1);
        notify_fps_cap_changed(true);
        assert_eq!(FPS_CAP_DIRTY.load(Ordering::SeqCst), 2);
        // A late drag notification must not downgrade a pending persisted save.
        notify_fps_cap_changed(false);
        assert_eq!(FPS_CAP_DIRTY.load(Ordering::SeqCst), 2);
        FPS_CAP_DIRTY.store(0, Ordering::SeqCst);
    }
}

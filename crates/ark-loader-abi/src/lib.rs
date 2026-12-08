//! Stable C ABI shared between `d3d11.dll` (`ark-loader`, installed once) and
//! `ark_payload.dll` (`ark-render`, signed and hot-swapped between frames).
//!
//! Never reorder or change existing fields in `LoaderHostV1` without bumping
//! `LOADER_ABI_V1`.

use core::ffi::c_void;
use core::sync::atomic::AtomicUsize;

pub mod shared;

pub const LOADER_ABI_V1: u32 = 1;
pub const LOADER_VERSION: u32 = 1;

/// Update poll state returned by `LoaderHostV1::poll_update_fn`.
pub const UPDATE_IDLE: i32 = 0;
pub const UPDATE_CHECKING: i32 = 1;
pub const UPDATE_SWAPPING: i32 = 2;
pub const UPDATE_READY: i32 = 3;
pub const UPDATE_FAILED: i32 = -1;

/// Info filled by `ark_payload_activate_v1` so the loader can log, verify, and report
/// what just activated.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PayloadInfoV1 {
    pub abi_version: u32,
    pub hooks_installed: u32,
    pub startup_only_skipped: u32,
    pub _pad: u32,
    /// Optional NUL-terminated UTF-8 tag (e.g. build/feature marker shown in logs & tests).
    pub tag: [u8; 64],
}

impl Default for PayloadInfoV1 {
    fn default() -> Self {
        Self {
            abi_version: LOADER_ABI_V1,
            hooks_installed: 0,
            startup_only_skipped: 0,
            _pad: 0,
            tag: [0; 64],
        }
    }
}

/// Process-wide host table owned by `d3d11.dll` (`ark-loader`) and passed to every
/// payload generation's `ark_payload_activate_v1`.
#[repr(C)]
pub struct LoaderHostV1 {
    pub abi_version: u32,
    pub loader_version: u32,
    /// Verified signed version of the payload currently being activated (0 if unknown).
    pub payload_version: u64,
    /// 64-byte ASCII hex SHA-256 of the active payload DLL (NUL-terminated).
    pub payload_sha256: [u8; 65],
    pub _pad: [u8; 7],

    /// Detour a function at `addr` with `expected[..expected_len]` (>= 14 RIP-independent bytes).
    /// On first call, builds a trampoline and patches `addr` to a loader-owned indirect jump stub.
    /// On hot-swap, reuses the trampoline and atomically switches the stub target.
    /// Publishes trampoline into `orig_slot` (Release) BEFORE switching the stub target.
    /// Returns 0 on success, non-zero on error.
    pub hook_detour_fn: unsafe extern "C" fn(
        addr: usize,
        expected: *const u8,
        expected_len: usize,
        replacement: usize,
        orig_slot: *const AtomicUsize,
    ) -> i32,

    /// Like `hook_detour_fn`, relocating one RIP-relative `disp32` operand at
    /// `rip_disp_off..rip_disp_off+4` (instruction ending at `rip_insn_end`) in a
    /// near-allocated trampoline.
    pub hook_detour_rip_fn: unsafe extern "C" fn(
        addr: usize,
        expected: *const u8,
        expected_len: usize,
        rip_disp_off: usize,
        rip_insn_end: usize,
        replacement: usize,
        orig_slot: *const AtomicUsize,
    ) -> i32,

    /// Replace a function that never calls the original (e.g. `TCString::Stristr`).
    /// Patches `addr` -> loader indirect stub; on detach restores original bytes.
    pub hook_replace_fn: unsafe extern "C" fn(
        addr: usize,
        expected: *const u8,
        expected_len: usize,
        replacement: usize,
    ) -> i32,

    /// Hook a vtable slot matching `orig_fn` within `vt_addr[0..max_slots]`.
    /// First call replaces the vtable entry with a loader-owned indirect stub pointing to
    /// `replacement`; hot-swap reuses the registry entry and swaps the stub target atomically.
    /// Stores `orig_fn` into `orig_slot` (Release) BEFORE switching the stub target.
    pub hook_vtable_fn: unsafe extern "C" fn(
        vt_addr: usize,
        max_slots: usize,
        orig_fn: usize,
        replacement: usize,
        orig_slot: *const AtomicUsize,
    ) -> i32,

    /// Hook an explicit vtable slot `vt_addr[slot]`, recording its original target once.
    pub hook_vtable_slot_fn: unsafe extern "C" fn(
        vt_addr: usize,
        slot: usize,
        replacement: usize,
        orig_slot: *const AtomicUsize,
    ) -> i32,

    /// Idempotent static byte patch (e.g. inline `call rel32` or leaf CVar getter).
    /// First call verifies `expected` and writes `replacement`; re-runs on hot-swap succeed
    /// immediately when the address already holds `replacement` (or update it cleanly).
    pub patch_bytes_once_fn: unsafe extern "C" fn(
        addr: usize,
        expected: *const u8,
        expected_len: usize,
        replacement: *const u8,
        replacement_len: usize,
    ) -> i32,

    /// Register `UGameEngine::Tick` with the loader so `d3d11.dll` owns the vtable entry
    /// and runs between-frame hot-swaps strictly after `Tick` returns.
    /// `vts` is an array of `vts_len` engine vtable addresses (`UShooterEngine`, `UGameEngine`).
    pub register_engine_tick_fn: unsafe extern "C" fn(
        vts: *const usize,
        vts_len: usize,
        orig_tick: usize,
        payload_tick: unsafe extern "system" fn(*mut c_void, f32, bool),
        orig_slot: *const AtomicUsize,
    ) -> i32,

    /// Register an optional `on_device` callback invoked from `D3D11CreateDevice*`.
    pub register_on_device_fn: unsafe extern "C" fn(cb: Option<unsafe extern "C" fn()>),

    /// Ask the loader to check for a newer signed payload in the background.
    /// `wanted_version == 0` checks `/api/client/payload/latest`; `> 0` requests that exact
    /// version (still enforcing Ed25519 signature + no-downgrade).
    /// Returns current update state (`UPDATE_*`).
    pub request_update_fn: unsafe extern "C" fn(wanted_version: u64) -> i32,

    /// Poll whether a previously requested update check/download is still in progress.
    /// Returns `UPDATE_*`.
    pub poll_update_fn: unsafe extern "C" fn() -> i32,

    /// Notify the loader of the local player's in-game name so status reports include it.
    pub report_player_name_fn: unsafe extern "C" fn(name_utf8: *const u8, name_len: usize),

    /// Preserve an in-flight join target (`addr|qport|pw`) in loader RAM across a hot-swap
    /// so the newly activated payload completes the join without losing the click or
    /// touching disk.
    pub set_carryover_join_fn: unsafe extern "C" fn(data: *const u8, len: usize),

    /// Take any preserved in-flight join target after hot-swap. Writes up to `cap` bytes
    /// into `buf` and returns the byte length (0 if none).
    pub take_carryover_join_fn: unsafe extern "C" fn(buf: *mut u8, cap: usize) -> usize,

    /// Write a line to the loader's log file (`ark-render.log` / `ark-render-server.log`).
    pub log_fn: unsafe extern "C" fn(msg_utf8: *const u8, msg_len: usize),

    /// Milliseconds since loader `DllMain` attach (monotonic process boot clock).
    pub elapsed_ms_fn: unsafe extern "C" fn() -> u64,
}

unsafe impl Sync for LoaderHostV1 {}
unsafe impl Send for LoaderHostV1 {}

/// Exported by `ark_payload.dll`.
pub type PayloadActivateFn = unsafe extern "C" fn(
    host: *const LoaderHostV1,
    is_hotswap: u32,
    out_info: *mut PayloadInfoV1,
) -> i32;

/// Exported by `ark_payload.dll`. Returns 0 if healthy, non-zero to trigger automatic rollback.
pub type PayloadSelfCheckFn = unsafe extern "C" fn(host: *const LoaderHostV1) -> i32;

/// Exported by `ark_payload.dll`. Called between frames before `detach_all()` on hot-swap.
pub type PayloadDeactivateFn = unsafe extern "C" fn();

pub const SYM_PAYLOAD_ACTIVATE: &[u8] = b"ark_payload_activate_v1\0";
pub const SYM_PAYLOAD_SELF_CHECK: &[u8] = b"ark_payload_self_check_v1\0";
pub const SYM_PAYLOAD_DEACTIVATE: &[u8] = b"ark_payload_deactivate_v1\0";

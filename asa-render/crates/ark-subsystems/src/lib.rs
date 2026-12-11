//! `ark-subsystems`: Zero-bloat, shared ASA (UE 5.8.3) + ASE (UE 4.5) Rust UE-replacement
//! subsystems designed to link directly into our single-file drop-in DLL (`VERSION.dll` / `d3d11.dll`
//! hot-reload payloads) with zero external crate dependencies.
//!
//! ## Subsystems
//! 1. [`anim`]: Cache-friendly SoA parallel skeletal animation evaluator with `[!CanSee] -> Zero Work`
//!    visibility-gated LOD and 0-frame instant wake-on-visible (zero T-pose frames).
//! 2. [`spatial`]: Full-3D flat cache-aligned SAH BVH & broadphase with zero 2D heightfield assumptions
//!    (Island, Aberration multi-layer caves, deep ocean Z-columns, Zero-G Space) and O(log N) incremental refit.
//! 3. [`net_interp`]: Lock-free SPSC snapshot ring + adaptive jitter buffer + cubic Hermite / SLERP
//!    interpolation for 500+ moving entities at 120 Hz with 0 heap allocations per tick.
//! 4. [`arena`]: Wait-free per-frame bump arena (`FrameArena`) and typed generational `SlabPool<T>`
//!    (`Handle<T>`) eliminating raw UE pointer dangling across hot-reloads and GC cycles.

pub mod anim;
pub mod arena;
pub mod math;
pub mod net_interp;
pub mod spatial;

/// ABI version stamped into the drop-in DLL subsystem registry header so hot-reload payloads
/// validate binary compatibility across ASA (UE 5.8.3) and ASE (UE 4.5) without UB.
pub const SUBSYSTEM_ABI_VERSION: u32 = 1;

/// Feature enable bitmask for selective runtime wiring inside the drop-in DLL.
pub const FEATURE_ANIM: u32 = 1 << 0;
pub const FEATURE_SPATIAL: u32 = 1 << 1;
pub const FEATURE_NET_INTERP: u32 = 1 << 2;
pub const FEATURE_ARENA_SLAB: u32 = 1 << 3;

/// `#[repr(C)]` descriptor shared across the ASA/ASE loader -> payload hot-reload boundary.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubsystemAbiHeader {
    pub abi_version: u32,
    pub feature_mask: u32,
    pub frame_arena_bytes: u32,
    pub max_net_entities: u32,
    pub anim_worker_threads: u32,
}

impl Default for SubsystemAbiHeader {
    fn default() -> Self {
        Self {
            abi_version: SUBSYSTEM_ABI_VERSION,
            feature_mask: FEATURE_ANIM | FEATURE_SPATIAL | FEATURE_NET_INTERP | FEATURE_ARENA_SLAB,
            frame_arena_bytes: 8 * 1024 * 1024,
            max_net_entities: 2048,
            anim_worker_threads: 0, // Auto-detect
        }
    }
}

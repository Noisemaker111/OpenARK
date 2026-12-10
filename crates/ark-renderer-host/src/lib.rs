//! `ark-renderer-host` — Unified drop-in embedded Rust 3D renderer host (`cdylib` + Rust API)
//! fusing all 4 standalone building blocks into one tight zero-allocation frame pipeline for
//! both **ASA (`asa_client_payload.dll` / `VERSION.dll`)** and **ASE (`ark_payload.dll` / `d3d11.dll`)**:
//!
//! 1. [`ark_ue_bridge`]: Binary-verified `ArkAscended.exe` (`36/36`) hook registry, lock-free
//!    Exact-Parity Layer-4 [`HotToggleRegistry`], and LWC `f64` POD world snapshots.
//! 2. [`ark_simd`]: Explicit 8-wide `AVX2 + FMA` frustum culling and 3×4 affine bone-hierarchy math.
//! 3. [`ark_subsystems`]: `[!CanSee] -> Zero Work` skeletal visibility-LOD with 0-frame instant wake,
//!    full-3D Island/Cave/Space SAH BVH (`SpatialBvh`), and wait-free per-frame `FrameArena`.
//! 4. [`ark_vk_renderer`]: Zero-copy `ScenePacketAbi` and 6-pass `wgpu` (Vulkan / DX12) 1080p HDR
//!    renderer with native UE Slate UI/HUD alpha compositing.
//!
//! ## Modules
//! - [`pipeline`]: Core [`RendererHost`] executing `Extract -> AVX2 Cull & 3D BVH -> AVX2 Bones & [!CanSee] Wake -> Zero-Copy ScenePacketAbi -> 6-Pass Vulkan/DX12 Render + Slate Composite`.
//! - [`cabi`]: Panic-safe, ABI-versioned `#[no_mangle] pub extern "C"` surface (`ark_host_create`,
//!   `ark_host_submit_world`, `ark_host_render_frame`, `ark_host_toggle_subsystem`,
//!   `ark_host_get_telemetry`, `ark_host_destroy`) for drop-in DLL integration.
//! - [`synthetic`]: Realistic deterministic Island + Multi-Layer Cave + Zero-G Space scene generator
//!   (`25,000` static/foliage instances + `200 × 60`-bone dinos = `12,000` bones + `32` lights + Slate HUD).

pub mod cabi;
pub mod pipeline;
pub mod synthetic;

/// FourCC magic `'ARKH'` validating `ArkHostConfigC` across the C-ABI boundary.
pub const HOST_ABI_MAGIC: u32 = u32::from_le_bytes(*b"ARKH");

/// Monotonic C-ABI version bumped on any layout or contract change.
pub const HOST_ABI_VERSION: u32 = 1;

pub use ark_ue_bridge::SubsystemId;
pub use ark_vk_renderer::scene_abi::{EngineFlavor, ScenePacketAbi, ScenePacketView};
pub use pipeline::{
    HostConfig, HostError, HostTelemetry, RendererHost, WorldSubmission,
};

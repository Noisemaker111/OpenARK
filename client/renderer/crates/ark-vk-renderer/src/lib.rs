//! `ark-vk-renderer` — Standalone embedded native Rust Vulkan/DX12 3D renderer for
//! ARK: Survival Ascended (UE 5.8.3 `VERSION.dll`) and ARK: Survival Evolved (UE 4.5 `d3d11.dll`).
//!
//! Architecture:
//! - [`scene_abi`]: Zero-copy `#[repr(C)]` POD scene packet shared across ASA and ASE hooks.
//! - [`culler`]: Branchless frustum + Hi-Z occlusion culler and zero-alloc `DrawIndexedIndirectCommand` batcher.
//! - [`render_graph`]: 6-pass 200+ FPS frame graph with barrier synthesis and transient VRAM aliasing.
//! - [`shaders`]: WGSL shaders (shadows, depth/Hi-Z, DDGI probes, instanced PBR, 3x4 skeletal skinning,
//!   terrain PBR, HZB-gated atmosphere/clouds, and ACES post + native UE Slate UI alpha composite).
//! - [`backend`]: Headless `wgpu` (DX12 / Vulkan) 6-pass execution engine.

pub mod backend;
pub mod combine_lut;
pub mod culler;
pub mod live;
pub mod math;
pub mod parity;
pub mod render_graph;
pub mod scene_abi;
pub mod shaders;
pub mod sky_atmosphere;
pub mod snapshot;
pub(crate) mod wgpu_helpers;

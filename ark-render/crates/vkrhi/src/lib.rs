//! The Vulkan core of the renderer. It keeps D3D11's binding model (per-stage b#, t#,
//! s#, u# slots), which is what the game's renderer calls speak and what the DXBC ->
//! SPIR-V translator's bindings name, so the methods that replace the game's D3D11
//! renderer stay thin. Layout follows DXVK's split: a device that owns memory and
//! submission, resources that free themselves when the last user (including in-flight
//! GPU work) lets go, and a context that tracks bound state and records commands.
//!
//! Synchronisation is deliberately simple for now: every image lives in the GENERAL
//! layout and a full memory barrier separates render passes, dispatches and copies.

pub mod context;
pub mod device;
pub mod pipeline;
pub mod resource;

pub use ash::vk;
pub use context::{Context, Stage, Target};
pub use device::Device;
pub use pipeline::{ComputePipeline, GraphicsDesc, GraphicsPipeline, Shader, VertexAttribute, VertexBinding};
pub use resource::{Buffer, Memory, Sampler, Texture, TextureDesc, View};

pub type Result<T> = std::result::Result<T, String>;

pub(crate) fn err(e: impl std::fmt::Debug) -> String {
    format!("{e:?}")
}

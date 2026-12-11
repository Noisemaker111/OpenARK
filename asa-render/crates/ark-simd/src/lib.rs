//! `ark-simd` — Explicit `AVX2 + FMA` (`std::arch::x86_64`) C-ABI SIMD kernels for ASA & ASE
//! client and server subsystems (`ark-vk-renderer`, `ark-subsystems`, `asa-payload`, `arkfix`).
//!
//! Every kernel provides:
//! - Runtime CPUID dispatch (`is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")`)
//! - Safe scalar fallback (zero crashes on pre-AVX2 CPUs or non-`x86_64` targets)
//! - C-ABI (`extern "C"`) exports for zero-overhead FFI across DLL/SO boundaries
//! - 32-byte aligned SoA buffer primitives ([`aligned::AlignedBuf`])

pub mod aligned;
pub mod bones;
pub mod frustum;
pub mod ray_aabb;
pub mod relevancy;

pub use aligned::{ark_simd_has_avx2_fma, has_avx2_fma, is_aligned_32, AlignedBuf, AVX2_ALIGN};
pub use bones::{
    ark_simd_bones_mul_mat3x4_soa, bones_eval_hierarchy_soa, bones_eval_hierarchy_soa_scalar,
    bones_mul_mat3x4_soa, bones_mul_mat3x4_soa_scalar, BoneMatricesSoa, SoaMat3x4MutPtrs,
    SoaMat3x4Ptrs, MAT3X4_LANES,
};
pub use frustum::{
    ark_simd_frustum_cull_soa, frustum_cull_aabb_soa, frustum_cull_soa, frustum_cull_soa_scalar,
    mask_word_count, AabbSoa, FrustumPlanes6,
};
pub use ray_aabb::{
    ark_simd_ray_vs_aabb8, ark_simd_ray_vs_aabb8_batch, ark_simd_ray_vs_aabb8_hits, ray_vs_aabb8,
    ray_vs_aabb8_batch, ray_vs_aabb8_batch_scalar, ray_vs_aabb8_hits, ray_vs_aabb8_scalar,
    ray_vs_aabb_scalar_one, Aabb8Soa, Ray,
};
pub use relevancy::{
    ark_simd_relevancy_sweep_any, ark_simd_relevancy_sweep_per_player, relevancy_sweep_any,
    relevancy_sweep_any_scalar, relevancy_sweep_per_player, relevancy_sweep_single_scalar,
    PositionsSoa,
};

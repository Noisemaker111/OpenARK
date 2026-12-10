//! Shared zero-copy `#[repr(C)]` in-process Scene ABI for both ASA (UE 5.8.3 `VERSION.dll`)
//! and ASE (UE 4.5 `d3d11.dll`).
//!
//! Every struct is `bytemuck::Pod + Zeroable`, 16-byte aligned for direct GPU SSBO/UBO upload
//! without repacking or per-frame heap copies.

use bytemuck::{Pod, Zeroable};

use crate::math::{mat3x4_identity, mat4_identity, Mat3x4, Mat4};

/// FourCC magic `'ARKR'` identifying a valid `SceneFrameHeader`.
pub const SCENE_ABI_MAGIC: u32 = u32::from_le_bytes(*b"ARKR");

/// Monotonic ABI version bumped on any layout change.
pub const SCENE_ABI_VERSION: u32 = 1;

/// Host Unreal Engine build feeding this renderer.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineFlavor {
    /// ARK: Survival Ascended (UE 5.8.3 via `VERSION.dll`).
    AsaUe58 = 1,
    /// ARK: Survival Evolved (UE 4.5 via `d3d11.dll`).
    AseUe45 = 2,
}

impl From<EngineFlavor> for u32 {
    fn from(flavor: EngineFlavor) -> Self {
        flavor as Self
    }
}

/// Bitflags for `SceneFrameHeader::flags`.
pub mod scene_flags {
    pub const ATMOSPHERE: u32 = 1 << 0;
    pub const VOLUMETRIC_CLOUDS: u32 = 1 << 1;
    pub const VOLUMETRIC_FOG: u32 = 1 << 2;
    pub const WATER_SURFACE: u32 = 1 << 3;
    pub const SPACE_ZERO_G: u32 = 1 << 4;
    pub const HARDWARE_RT_GI: u32 = 1 << 5;
    pub const DLSS_UPSCALING: u32 = 1 << 6;
    pub const SLATE_COMPOSITE_ACTIVE: u32 = 1 << 7;
    pub const REVERSED_Z: u32 = 1 << 8;
}

/// Bitflags for `VisMask` (`[!CanSee] -> Zero Work`).
/// Any instance with `vis_mask == 0` is skipped before frustum/Hi-Z projection.
pub mod vis_mask {
    pub const MAIN_VIEW: u32 = 1 << 0;
    pub const SHADOW_CASTER: u32 = 1 << 1;
    pub const REFLECTION_PROBE: u32 = 1 << 2;
    pub const GI_SURFACE_CACHE: u32 = 1 << 3;
    pub const DYNAMIC_MOVER: u32 = 1 << 4;
    pub const ALL_VISIBLE: u32 = MAIN_VIEW | SHADOW_CASTER | REFLECTION_PROBE | GI_SURFACE_CACHE;
}

/// Draw pipeline bucket encoded in the low 4 bits of `lod_flags` and `MaterialDesc::pipeline_bucket`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PipelineBucket {
    Opaque = 0,
    AlphaMasked = 1,
    Foliage = 2,
    Terrain = 3,
    Skeletal = 4,
    Translucent = 5,
}

impl PipelineBucket {
    pub const COUNT: usize = 6;

    #[inline]
    pub const fn from_u32(v: u32) -> Self {
        match v & 0x7 {
            0 => Self::Opaque,
            1 => Self::AlphaMasked,
            2 => Self::Foliage,
            3 => Self::Terrain,
            4 => Self::Skeletal,
            _ => Self::Translucent,
        }
    }

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Encodes `(bucket, min_lod, max_lod, force_lod)` into a compact `u32`.
#[inline]
pub const fn pack_lod_flags(
    bucket: PipelineBucket,
    lod_level: u8,
    casts_shadow: bool,
    wind_wpo: bool,
) -> u32 {
    (bucket as u32 & 0x7)
        | (((lod_level as u32) & 0xF) << 4)
        | ((casts_shadow as u32) << 8)
        | ((wind_wpo as u32) << 9)
}

#[inline]
pub const fn unpack_bucket(lod_flags: u32) -> PipelineBucket {
    PipelineBucket::from_u32(lod_flags & 0x7)
}

/// Per-frame global uniforms shared across all 6 render graph passes.
/// Layout is strictly 16-byte aligned and matches WGSL `SceneFrameUniform`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct SceneFrameHeader {
    pub magic: u32,
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub flags: u32,

    pub frame_index: u64,
    pub timestamp_sec: f64,

    pub delta_time_sec: f32,
    pub exposure: f32,
    pub viewport_width: u32,
    pub viewport_height: u32,

    pub render_width: u32,
    pub render_height: u32,
    pub point_light_count: u32,
    pub terrain_chunk_count: u32,

    /// Camera world position (`xyz`) + near plane (`w`).
    pub camera_pos_near: [f32; 4],
    /// Camera forward direction (`xyz`) + far plane (`w`).
    pub camera_forward_far: [f32; 4],

    pub view_matrix: Mat4,
    pub proj_matrix: Mat4,
    pub view_proj_matrix: Mat4,
    pub prev_view_proj_matrix: Mat4,
    /// Directional light view-projection matrix for the primary shadow cascade.
    pub sun_view_proj_matrix: Mat4,

    /// Normalized direction *towards* the sun (`xyz`) + angular radius (`w`).
    pub sun_direction: [f32; 4],
    /// Linear RGB sun radiance (`xyz`) + intensity scale (`w`).
    pub sun_color_intensity: [f32; 4],
    /// Sky zenith RGB (`xyz`) + atmospheric turbidity (`w`).
    pub sky_zenith_color: [f32; 4],
    /// Sky horizon RGB (`xyz`) + Rayleigh scale (`w`).
    pub sky_horizon_color: [f32; 4],
    /// Exponential height fog: `(density, height_falloff, start_distance, max_opacity)`.
    pub fog_params: [f32; 4],
    /// Fog inscatter RGB (`xyz`) + Mie phase anisotropy `g` (`w`).
    pub fog_color: [f32; 4],
    /// Ocean/river plane: `(water_plane_y, wave_amplitude, clarity, caustic_strength)`.
    pub water_params: [f32; 4],
    /// World gravity vector (`xyz`) + `zero_g_blend` in `[0, 1]` (`w`) for Genesis/space biomes.
    pub gravity_zero_g: [f32; 4],
    /// Current + previous sub-pixel jitter offsets `(jx, jy, prev_jx, prev_jy)` for TAA/DLSS.
    pub jitter_prev_jitter: [f32; 4],
}

impl SceneFrameHeader {
    pub fn new(flavor: EngineFlavor, viewport_width: u32, viewport_height: u32) -> Self {
        Self {
            magic: SCENE_ABI_MAGIC,
            abi_version: SCENE_ABI_VERSION,
            engine_flavor: flavor as u32,
            flags: scene_flags::ATMOSPHERE
                | scene_flags::VOLUMETRIC_CLOUDS
                | scene_flags::VOLUMETRIC_FOG
                | scene_flags::SLATE_COMPOSITE_ACTIVE,
            frame_index: 0,
            timestamp_sec: 0.0,
            delta_time_sec: 1.0 / 200.0,
            exposure: 1.0,
            viewport_width,
            viewport_height,
            render_width: viewport_width,
            render_height: viewport_height,
            point_light_count: 0,
            terrain_chunk_count: 0,
            camera_pos_near: [0.0, 2.0, 10.0, 0.1],
            camera_forward_far: [0.0, 0.0, -1.0, 2000.0],
            view_matrix: mat4_identity(),
            proj_matrix: mat4_identity(),
            view_proj_matrix: mat4_identity(),
            prev_view_proj_matrix: mat4_identity(),
            sun_view_proj_matrix: mat4_identity(),
            sun_direction: [0.45, 0.72, 0.52, 0.0093],
            sun_color_intensity: [1.0, 0.94, 0.84, 3.2],
            sky_zenith_color: [0.10, 0.30, 0.74, 2.0],
            sky_horizon_color: [0.64, 0.80, 0.96, 1.0],
            fog_params: [0.0032, 0.04, 18.0, 0.78],
            fog_color: [0.62, 0.76, 0.90, 0.72],
            water_params: [-1.5, 0.18, 0.65, 0.4],
            gravity_zero_g: [0.0, -9.81, 0.0, 0.0],
            jitter_prev_jitter: [0.0; 4],
        }
    }

    #[inline]
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.magic != SCENE_ABI_MAGIC {
            return Err("invalid SceneFrameHeader magic");
        }
        if self.abi_version != SCENE_ABI_VERSION {
            return Err("unsupported SceneFrameHeader ABI version");
        }
        if self.viewport_width == 0 || self.viewport_height == 0 {
            return Err("viewport dimensions must be non-zero");
        }
        if self.render_width == 0 || self.render_height == 0 {
            return Err("render dimensions must be non-zero");
        }
        Ok(())
    }

    #[inline]
    pub fn is_space_zero_g(&self) -> bool {
        (self.flags & scene_flags::SPACE_ZERO_G) != 0 || self.gravity_zero_g[3] > 0.5
    }
}

/// Geometry descriptor for a static, foliage, terrain, or skeletal mesh asset in the global mega-buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct MeshAssetDesc {
    pub mesh_handle: u32,
    pub first_meshlet: u32,
    pub meshlet_count: u32,
    pub index_offset: u32,

    pub index_count: u32,
    pub vertex_offset: i32,
    pub lod_count: u32,
    pub flags: u32,

    pub local_bounds_min: [f32; 4],
    pub local_bounds_max: [f32; 4],
    /// Projected screen-height thresholds `(lod0, lod1, lod2, lod3)` for automatic LOD selection.
    pub lod_screen_thresholds: [f32; 4],
}

/// GPU cluster / meshlet descriptor (`<= 64` verts, `<= 124` tris) for hardware/compute culling.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct MeshletDesc {
    pub vertex_offset: u32,
    pub triangle_offset: u32,
    pub vertex_count: u32,
    pub triangle_count: u32,
    /// Bounding sphere `(cx, cy, cz, radius)` in mesh local space.
    pub bound_sphere: [f32; 4],
    /// Normal cone axis `(nx, ny, nz)` + `cos(half_angle + pi/2)` cutoff (`w`) for backface culling.
    pub cone_axis_cutoff: [f32; 4],
}

/// Per-instance descriptor for opaque structures, props, rocks, and instanced foliage.
/// 144 bytes, 16-byte aligned; contains current + previous 3x4 affine transforms for motion vectors.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct MeshInstance {
    pub transform: Mat3x4,
    pub prev_transform: Mat3x4,
    /// World-space AABB minimum (`xyz`) + bounding sphere radius (`w`).
    pub aabb_min: [f32; 4],
    /// World-space AABB maximum (`xyz`) + LOD bias (`w`).
    pub aabb_max: [f32; 4],
    pub mesh_handle: u32,
    pub material_handle: u32,
    pub vis_mask: u32,
    pub lod_flags: u32,
}

impl MeshInstance {
    #[inline]
    pub fn new(
        transform: Mat3x4,
        aabb_min: [f32; 3],
        aabb_max: [f32; 3],
        mesh_handle: u32,
        material_handle: u32,
        vis_mask: u32,
        bucket: PipelineBucket,
    ) -> Self {
        let ex = 0.5 * (aabb_max[0] - aabb_min[0]);
        let ey = 0.5 * (aabb_max[1] - aabb_min[1]);
        let ez = 0.5 * (aabb_max[2] - aabb_min[2]);
        let radius = (ex * ex + ey * ey + ez * ez).sqrt();
        Self {
            transform,
            prev_transform: transform,
            aabb_min: [aabb_min[0], aabb_min[1], aabb_min[2], radius],
            aabb_max: [aabb_max[0], aabb_max[1], aabb_max[2], 0.0],
            mesh_handle,
            material_handle,
            vis_mask,
            lod_flags: pack_lod_flags(bucket, 0, true, bucket == PipelineBucket::Foliage),
        }
    }

    #[inline]
    pub fn bucket(&self) -> PipelineBucket {
        unpack_bucket(self.lod_flags)
    }
}

/// Compact 3x4 affine bone matrix (`[f32; 12]`, 48 bytes) for zero-bloat GPU skinning.
/// 25% smaller than `mat4x4<f32>` — saves 64 KB/frame on 500 dinos x 64 bones.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct BoneMatrix3x4 {
    pub rows: Mat3x4,
}

impl BoneMatrix3x4 {
    #[inline]
    pub const fn identity() -> Self {
        Self {
            rows: mat3x4_identity(),
        }
    }

    #[inline]
    pub const fn from_flat(m: [f32; 12]) -> Self {
        Self {
            rows: [
                [m[0], m[1], m[2], m[3]],
                [m[4], m[5], m[6], m[7]],
                [m[8], m[9], m[10], m[11]],
            ],
        }
    }
}

/// Animated skeletal creature / dino / character instance referencing a contiguous slice of `BoneMatrix3x4`.
/// 160 bytes, 16-byte aligned.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct SkeletalInstance {
    pub transform: Mat3x4,
    pub prev_transform: Mat3x4,
    pub aabb_min: [f32; 4],
    pub aabb_max: [f32; 4],
    pub mesh_handle: u32,
    pub material_handle: u32,
    pub vis_mask: u32,
    pub lod_flags: u32,
    /// First index into the flat `BoneMatrix3x4` palette for the current frame.
    pub bone_offset: u32,
    /// Number of bones for this skeleton (typically 32–128 for ARK dinos).
    pub bone_count: u32,
    /// First index into the previous-frame bone palette for skinned motion vectors.
    pub prev_bone_offset: u32,
    pub anim_state_flags: u32,
}

impl SkeletalInstance {
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        transform: Mat3x4,
        aabb_min: [f32; 3],
        aabb_max: [f32; 3],
        mesh_handle: u32,
        material_handle: u32,
        vis_mask: u32,
        bone_offset: u32,
        bone_count: u32,
    ) -> Self {
        let ex = 0.5 * (aabb_max[0] - aabb_min[0]);
        let ey = 0.5 * (aabb_max[1] - aabb_min[1]);
        let ez = 0.5 * (aabb_max[2] - aabb_min[2]);
        let radius = (ex * ex + ey * ey + ez * ez).sqrt();
        Self {
            transform,
            prev_transform: transform,
            aabb_min: [aabb_min[0], aabb_min[1], aabb_min[2], radius],
            aabb_max: [aabb_max[0], aabb_max[1], aabb_max[2], 0.0],
            mesh_handle,
            material_handle,
            vis_mask,
            lod_flags: pack_lod_flags(PipelineBucket::Skeletal, 0, true, false),
            bone_offset,
            bone_count,
            prev_bone_offset: bone_offset,
            anim_state_flags: 0,
        }
    }
}

/// Point or spot light descriptor (64 bytes, 16-byte aligned).
/// When `direction_cos_outer[3] <= -1.0`, the light is evaluated as an omnidirectional point light.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct PointSpotLight {
    /// World position (`xyz`) + attenuation radius (`w`).
    pub position_radius: [f32; 4],
    /// Linear RGB color (`xyz`) + luminous intensity (`w`).
    pub color_intensity: [f32; 4],
    /// Spot direction (`xyz`) + `cos(outer_half_angle)` (`w`; `<= -1.0` for point light).
    pub direction_cos_outer: [f32; 4],
    /// `(cos_inner_angle, shadow_atlas_slot, falloff_exponent, flags)`.
    pub spot_inner_shadow_flags: [f32; 4],
}

impl PointSpotLight {
    #[inline]
    pub fn point(position: [f32; 3], radius: f32, color: [f32; 3], intensity: f32) -> Self {
        Self {
            position_radius: [position[0], position[1], position[2], radius],
            color_intensity: [color[0], color[1], color[2], intensity],
            direction_cos_outer: [0.0, -1.0, 0.0, -2.0],
            spot_inner_shadow_flags: [-2.0, -1.0, 2.0, 0.0],
        }
    }
}

/// Terrain / Landscape chunk descriptor (80 bytes, 16-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct LandscapeChunkDesc {
    /// Chunk world origin (`xyz`) + vertex grid spacing (`w`).
    pub world_origin_scale: [f32; 4],
    pub bounds_min: [f32; 4],
    pub bounds_max: [f32; 4],
    pub chunk_coords: [i32; 2],
    pub grid_verts_per_side: u32,
    pub lod_level: u32,
    pub heightmap_handle: u32,
    pub splatmap_handle: u32,
    pub mesh_handle: u32,
    pub vis_mask: u32,
}

/// PBR material descriptor uploaded to the GPU material table (64 bytes, 16-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct MaterialDesc {
    /// Base color albedo RGBA (`a` used for alpha-masked foliage cutoff).
    pub base_color: [f32; 4],
    /// Emissive RGB (`xyz`) + emissive strength (`w`).
    pub emissive: [f32; 4],
    /// `(roughness, metallic, alpha_cutoff, wind_amplitude)`.
    pub pbr_params: [f32; 4],
    pub albedo_tex: u32,
    pub normal_tex: u32,
    pub orm_tex: u32,
    pub pipeline_bucket: u32,
}

impl Default for MaterialDesc {
    fn default() -> Self {
        Self {
            base_color: [0.75, 0.75, 0.75, 1.0],
            emissive: [0.0, 0.0, 0.0, 0.0],
            pbr_params: [0.55, 0.0, 0.5, 0.0],
            albedo_tex: 0,
            normal_tex: 0,
            orm_tex: 0,
            pipeline_bucket: PipelineBucket::Opaque as u32,
        }
    }
}

/// Shared DX12/Vulkan texture handoff contract so native UE Slate UI/HUD/mods composite cleanly
/// on top of the Rust 3D render target without re-rendering Unreal's 3D scene.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct SlateCompositeDesc {
    /// Win32 NT `HANDLE` from `ID3D12Device::CreateSharedHandle` (or `0` for CPU/offscreen texture).
    pub shared_handle_raw: u64,
    pub width: u32,
    pub height: u32,
    /// `DXGI_FORMAT` (e.g. `28` = `R8G8B8A8_UNORM`, `87` = `B8G8R8A8_UNORM`).
    pub dxgi_format: u32,
    /// `0` = straight alpha (`src.rgb * src.a + dst * (1 - src.a)`), `1` = premultiplied alpha.
    pub blend_mode: u32,
    /// Active UI scissor `(x, y, width, height)`.
    pub scissor_rect: [u32; 4],
    pub ui_opacity: f32,
    pub hdr_paper_white_nits: f32,
    pub flags: u32,
    pub reserved: u32,
}

impl SlateCompositeDesc {
    pub fn full_screen(width: u32, height: u32, shared_handle_raw: u64) -> Self {
        Self {
            shared_handle_raw,
            width,
            height,
            dxgi_format: 28, // DXGI_FORMAT_R8G8B8A8_UNORM
            blend_mode: 0,
            scissor_rect: [0, 0, width, height],
            ui_opacity: 1.0,
            hdr_paper_white_nits: 200.0,
            flags: 1,
            reserved: 0,
        }
    }
}

/// C-ABI frame packet passed across the DLL boundary (`VERSION.dll` / `d3d11.dll`) with zero copies.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ScenePacketAbi {
    pub header: *const SceneFrameHeader,
    pub meshes: *const MeshAssetDesc,
    pub mesh_count: u32,
    pub meshlets: *const MeshletDesc,
    pub meshlet_count: u32,
    pub materials: *const MaterialDesc,
    pub material_count: u32,
    pub instances: *const MeshInstance,
    pub instance_count: u32,
    pub skeletal_instances: *const SkeletalInstance,
    pub skeletal_count: u32,
    pub bone_matrices: *const BoneMatrix3x4,
    pub bone_matrix_count: u32,
    pub lights: *const PointSpotLight,
    pub light_count: u32,
    pub landscape_chunks: *const LandscapeChunkDesc,
    pub landscape_chunk_count: u32,
    pub slate_composite: *const SlateCompositeDesc,
}

/// Safe borrowed Rust view over a frame's zero-copy scene slices.
#[derive(Clone, Copy, Debug)]
pub struct ScenePacketView<'a> {
    pub header: &'a SceneFrameHeader,
    pub meshes: &'a [MeshAssetDesc],
    pub meshlets: &'a [MeshletDesc],
    pub materials: &'a [MaterialDesc],
    pub instances: &'a [MeshInstance],
    pub skeletal_instances: &'a [SkeletalInstance],
    pub bone_matrices: &'a [BoneMatrix3x4],
    pub lights: &'a [PointSpotLight],
    pub landscape_chunks: &'a [LandscapeChunkDesc],
    pub slate_composite: &'a SlateCompositeDesc,
}

impl<'a> ScenePacketView<'a> {
    /// Converts this borrowed Rust view into the raw C-ABI descriptor (zero copies).
    pub fn as_abi(&self) -> ScenePacketAbi {
        ScenePacketAbi {
            header: self.header as *const _,
            meshes: self.meshes.as_ptr(),
            mesh_count: self.meshes.len() as u32,
            meshlets: self.meshlets.as_ptr(),
            meshlet_count: self.meshlets.len() as u32,
            materials: self.materials.as_ptr(),
            material_count: self.materials.len() as u32,
            instances: self.instances.as_ptr(),
            instance_count: self.instances.len() as u32,
            skeletal_instances: self.skeletal_instances.as_ptr(),
            skeletal_count: self.skeletal_instances.len() as u32,
            bone_matrices: self.bone_matrices.as_ptr(),
            bone_matrix_count: self.bone_matrices.len() as u32,
            lights: self.lights.as_ptr(),
            light_count: self.lights.len() as u32,
            landscape_chunks: self.landscape_chunks.as_ptr(),
            landscape_chunk_count: self.landscape_chunks.len() as u32,
            slate_composite: self.slate_composite as *const _,
        }
    }
}

// Compile-time layout assertions to guarantee binary compatibility between ASA/ASE hooks and WGSL.
const _: () = {
    assert!(core::mem::size_of::<SceneFrameHeader>() % 16 == 0);
    assert!(core::mem::size_of::<MeshAssetDesc>() == 80);
    assert!(core::mem::size_of::<MeshletDesc>() == 48);
    assert!(core::mem::size_of::<MeshInstance>() == 144);
    assert!(core::mem::size_of::<BoneMatrix3x4>() == 48);
    assert!(core::mem::size_of::<SkeletalInstance>() == 160);
    assert!(core::mem::size_of::<PointSpotLight>() == 64);
    assert!(core::mem::size_of::<LandscapeChunkDesc>() == 80);
    assert!(core::mem::size_of::<MaterialDesc>() == 64);
    assert!(core::mem::size_of::<SlateCompositeDesc>() == 56);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_pod_roundtrip_and_flavors() {
        let asa = SceneFrameHeader::new(EngineFlavor::AsaUe58, 1920, 1080);
        let ase = SceneFrameHeader::new(EngineFlavor::AseUe45, 1920, 1080);
        assert!(asa.validate().is_ok());
        assert!(ase.validate().is_ok());
        assert_eq!(asa.engine_flavor, 1);
        assert_eq!(ase.engine_flavor, 2);

        let bytes = bytemuck::bytes_of(&asa);
        let decoded: &SceneFrameHeader = bytemuck::from_bytes(bytes);
        assert_eq!(decoded.magic, SCENE_ABI_MAGIC);
        assert_eq!(decoded.viewport_width, 1920);
        assert_eq!(decoded.viewport_height, 1080);

        let bone = BoneMatrix3x4::from_flat([
            1.0, 0.0, 0.0, 2.5, 0.0, 1.0, 0.0, 3.0, 0.0, 0.0, 1.0, -4.0,
        ]);
        assert_eq!(core::mem::size_of_val(&bone), 48);
        assert_eq!(bone.rows[0][3], 2.5);
        assert_eq!(bone.rows[2][3], -4.0);
    }

    #[test]
    fn abi_rejects_corrupt_header() {
        let mut bad = SceneFrameHeader::new(EngineFlavor::AsaUe58, 1920, 1080);
        bad.magic = 0xDEAD_BEEF;
        assert!(bad.validate().is_err());

        let mut bad_vp = SceneFrameHeader::new(EngineFlavor::AseUe45, 0, 1080);
        bad_vp.viewport_width = 0;
        assert!(bad_vp.validate().is_err());
    }
}

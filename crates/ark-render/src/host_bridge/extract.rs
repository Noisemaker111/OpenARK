//! Guarded memory reader and PDB-driven UE 4.5 scene extraction & incremental cache.
//!
//! Every UE 4.5 class size, field offset, bitfield mask, and `StaticClass()` RVA is read from
//! `crate::renderer_bridge` (generated at build time from `ShooterGame.pdb`).

use core::ffi::c_void;
use std::collections::{HashMap, HashSet};

use crate::renderer_bridge::{field as rf, rva as rr, size as rs};

use super::abi::{
    CameraSnapshot, HOST_ABI_VERSION, InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod,
    LiveSceneLightingPod, LiveWorldSubmission, SCENE_LIGHTING_HAS_HEIGHT_FOG,
    SCENE_LIGHTING_HAS_SKY_LIGHT, SCENE_LIGHTING_HAS_SUN, SCENE_LIGHTING_HAS_WATER_LEVEL,
    SkeletalMeshPod, StaticMeshInstancePod, TArrayHeader, TransformPod, WorldSnapshotHeader,
};

/// Minimum valid Windows x64 user-mode virtual address (64 KiB null-guard).
const MIN_USER_ADDR: u64 = 0x0000_0000_0001_0000;
/// Maximum canonical Windows x64 user-mode virtual address (128 TiB boundary).
const MAX_USER_ADDR: u64 = 0x0000_7FFF_FFFF_0000;
/// Hard safety cap on any single extracted UE `TArray` element count.
pub const MAX_SAFE_ARRAY_ELEMENTS: usize = 1 << 20;

#[inline]
pub fn is_valid_user_range(addr: u64, len: usize) -> bool {
    if addr < MIN_USER_ADDR || addr >= MAX_USER_ADDR {
        return false;
    }
    match addr.checked_add(len as u64) {
        Some(end) => end <= MAX_USER_ADDR,
        None => false,
    }
}

/// Abstract memory reader enabling identical PDB-driven extraction across both live
/// `ShooterGame.exe` memory (`ProcessMemory`) and offline byte-slice tests (`SliceMemory`).
pub trait MemoryReader {
    fn read_bytes(&self, addr: u64, dst: &mut [u8]) -> bool;

    #[inline]
    fn read_u8(&self, addr: u64) -> Option<u8> {
        let mut b = [0u8; 1];
        self.read_bytes(addr, &mut b).then_some(b[0])
    }

    #[inline]
    fn read_i32(&self, addr: u64) -> Option<i32> {
        let mut b = [0u8; 4];
        self.read_bytes(addr, &mut b).then(|| i32::from_le_bytes(b))
    }

    #[inline]
    fn read_u32(&self, addr: u64) -> Option<u32> {
        let mut b = [0u8; 4];
        self.read_bytes(addr, &mut b).then(|| u32::from_le_bytes(b))
    }

    #[inline]
    fn read_f32(&self, addr: u64) -> Option<f32> {
        let mut b = [0u8; 4];
        self.read_bytes(addr, &mut b).then(|| f32::from_le_bytes(b))
    }

    #[inline]
    fn read_u64(&self, addr: u64) -> Option<u64> {
        let mut b = [0u8; 8];
        self.read_bytes(addr, &mut b).then(|| u64::from_le_bytes(b))
    }

    #[inline]
    fn read_f64(&self, addr: u64) -> Option<f64> {
        let mut b = [0u8; 8];
        self.read_bytes(addr, &mut b).then(|| f64::from_le_bytes(b))
    }

    #[inline]
    fn read_bitfield_u32(&self, base: u64, off: usize, mask: u32) -> Option<bool> {
        let word = self.read_u32(base.checked_add(off as u64)?)?;
        Some((word & mask) != 0)
    }

    #[inline]
    fn read_tarray_header(&self, addr: u64) -> Option<TArrayHeader> {
        let mut raw = [0u8; 16];
        if !self.read_bytes(addr, &mut raw) {
            return None;
        }
        let data = u64::from_le_bytes(raw[0..8].try_into().ok()?);
        let num = i32::from_le_bytes(raw[8..12].try_into().ok()?);
        let max = i32::from_le_bytes(raw[12..16].try_into().ok()?);
        if num < 0 || max < 0 || num > max || (num as usize) > MAX_SAFE_ARRAY_ELEMENTS {
            return None;
        }
        if num > 0 && data == 0 {
            return None;
        }
        Some(TArrayHeader {
            data,
            num: num as u32,
            max: max as u32,
        })
    }
}

/// Offline bounds-checked byte-slice memory reader for deterministic unit tests.
#[derive(Debug, Clone, Copy)]
pub struct SliceMemory<'a> {
    pub base_addr: u64,
    pub bytes: &'a [u8],
}

impl<'a> SliceMemory<'a> {
    #[inline]
    pub const fn new(base_addr: u64, bytes: &'a [u8]) -> Self {
        Self { base_addr, bytes }
    }
}

impl MemoryReader for SliceMemory<'_> {
    #[inline]
    fn read_bytes(&self, addr: u64, dst: &mut [u8]) -> bool {
        if addr < self.base_addr {
            return false;
        }
        let off = (addr - self.base_addr) as usize;
        let Some(end) = off.checked_add(dst.len()) else {
            return false;
        };
        if end > self.bytes.len() {
            return false;
        }
        dst.copy_from_slice(&self.bytes[off..end]);
        true
    }
}

/// Guarded live in-process memory reader backed by `ReadProcessMemory` so unmapped or
/// stale UE4 pointers fail closed without raising an access violation.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessMemory;

impl MemoryReader for ProcessMemory {
    #[inline]
    fn read_bytes(&self, addr: u64, dst: &mut [u8]) -> bool {
        if dst.is_empty() {
            return true;
        }
        if !is_valid_user_range(addr, dst.len()) {
            return false;
        }
        let mut read = 0usize;
        let ok = unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                addr as *const c_void,
                dst.as_mut_ptr().cast(),
                dst.len(),
                &mut read,
            )
        };
        ok != 0 && read == dst.len()
    }
}

/// sRGB byte channel (`0..=255`) converted to linear light for `LightPod::color_linear`.
#[inline]
fn srgb_u8_to_linear(c: u8) -> f32 {
    let s = (c as f32) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// Computes the unit vector pointing *toward* a directional light from its `ComponentToWorld`
/// quaternion (UE4/UE5 directional lights emit along local `+X`, so toward-sun is `-X`).
fn quat_neg_x_axis_unit(q: [f64; 4]) -> Option<[f32; 3]> {
    if !q.iter().all(|v| v.is_finite()) {
        return None;
    }
    let [x, y, z, w] = q;
    let qlen2 = x * x + y * y + z * z + w * w;
    if qlen2 <= 1e-12 {
        return None;
    }
    let inv = qlen2.sqrt().recip();
    let (x, y, z, w) = (x * inv, y * inv, z * inv, w * inv);
    let fx = 1.0 - 2.0 * (y * y + z * z);
    let fy = 2.0 * (x * y + z * w);
    let fz = 2.0 * (x * z - y * w);
    let to_sun = [-fx as f32, -fy as f32, -fz as f32];
    let len = (to_sun[0] * to_sun[0] + to_sun[1] * to_sun[1] + to_sun[2] * to_sun[2]).sqrt();
    if len <= 1e-5 || !len.is_finite() {
        return None;
    }
    Some([to_sun[0] / len, to_sun[1] / len, to_sun[2] / len])
}

/// Extracted live UE 4.5 `UDirectionalLightComponent` lighting ground truth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AseDirectionalLightTruth {
    pub sun_dir: [f32; 3],
    pub sun_intensity: f32,
    pub sun_color: [f32; 3],
    pub source_angle_deg: f32,
    pub is_atmosphere_sun: bool,
    pub affects_world: bool,
}

/// Extracted live UE 4.5 `USkyLightComponent` lighting ground truth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AseSkyLightTruth {
    pub intensity: f32,
    pub color: [f32; 3],
    pub lower_hemisphere_is_black: bool,
    pub affects_world: bool,
}

/// Extracted live UE 4.5 `UExponentialHeightFogComponent` fog ground truth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AseHeightFogTruth {
    pub fog_density: f32,
    pub fog_height_falloff: f32,
    pub fog_max_opacity: f32,
    pub start_distance: f32,
    pub fog_color: [f32; 3],
    pub priority: f32,
}

/// Descriptor for an ASE UE 4.5 static-mesh LOD0 geometry slice extracted via PDB offsets.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AseStaticMeshLodDesc {
    pub static_mesh_ptr: u64,
    pub lod0_ptr: u64,
    pub position_data_ptr: u64,
    pub position_stride: u32,
    pub position_num_vertices: u32,
    pub vertex_data_ptr: u64,
    pub vertex_stride: u32,
    pub vertex_num_vertices: u32,
    pub num_tex_coords: u32,
    pub full_precision_uvs: bool,
    pub index_data_ptr: u64,
    pub index_byte_len: u32,
    pub index_is_32bit: bool,
    pub sections_data_ptr: u64,
    pub section_count: u32,
    pub materials_data_ptr: u64,
    pub material_count: u32,
}

/// Descriptor for an ASE UE 4.5 `UTexture2D` platform-data mip0 extracted via PDB offsets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AseTexture2DDesc {
    pub texture_ptr: u64,
    pub size_x: i32,
    pub size_y: i32,
    pub pixel_format: i32,
    pub mip_count: u32,
    pub mip0_size_x: i32,
    pub mip0_size_y: i32,
    pub mip0_bulk_data_ptr: u64,
    pub mip0_element_count: i32,
    pub srgb: bool,
}

/// PDB-driven ASE UE 4.5 scene extractor parameterized over any [`MemoryReader`].
#[derive(Debug, Clone, Copy)]
pub struct AseSceneExtractor<'a, R: MemoryReader> {
    reader: &'a R,
}

impl<'a, R: MemoryReader> AseSceneExtractor<'a, R> {
    #[inline]
    pub const fn new(reader: &'a R) -> Self {
        Self { reader }
    }

    /// Reads a UE 4.5 48-byte `FTransform` (`Rotation`, `Translation`, `Scale3D` as `__m128` `f32`)
    /// using PDB-generated field offsets and promotes it into an ABI 2 `TransformPod`.
    pub fn read_ftransform(&self, addr: u64) -> Option<TransformPod> {
        let mut buf = [0u8; rs::FTransform];
        if !self.reader.read_bytes(addr, &mut buf) {
            return None;
        }
        let f32_at = |off: usize| -> f32 {
            f32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
        };
        let r = rf::FTransform_Rotation;
        let t = rf::FTransform_Translation;
        let s = rf::FTransform_Scale3D;
        let rot = [f32_at(r), f32_at(r + 4), f32_at(r + 8), f32_at(r + 12)];
        let trans = [f32_at(t), f32_at(t + 4), f32_at(t + 8)];
        let scale = [f32_at(s), f32_at(s + 4), f32_at(s + 8)];
        if !rot.iter().chain(&trans).chain(&scale).all(|v| v.is_finite()) {
            return None;
        }
        Some(TransformPod::from_ue45_f32(rot, trans, scale))
    }

    fn read_fvector4_as_f64(&self, addr: u64) -> Option<[f64; 4]> {
        let mut buf = [0u8; rs::FVector4];
        if !self.reader.read_bytes(addr, &mut buf) {
            return None;
        }
        let f32_at = |off: usize| -> f32 {
            f32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
        };
        let out = [
            f32_at(rf::FVector4_X) as f64,
            f32_at(rf::FVector4_Y) as f64,
            f32_at(rf::FVector4_Z) as f64,
            f32_at(rf::FVector4_W) as f64,
        ];
        out.iter().all(|v| v.is_finite()).then_some(out)
    }

    fn read_fmatrix_as_f64(&self, addr: u64) -> Option<[f64; 16]> {
        let mut buf = [0u8; rs::FMatrix];
        if !self.reader.read_bytes(addr.checked_add(rf::FMatrix_M as u64)?, &mut buf) {
            return None;
        }
        let mut out = [0.0f64; 16];
        for (i, slot) in out.iter_mut().enumerate() {
            let o = i * 4;
            let v = f32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]) as f64;
            if !v.is_finite() {
                return None;
            }
            *slot = v;
        }
        Some(out)
    }

    fn read_fvector3_as_f64(&self, addr: u64) -> Option<[f64; 3]> {
        let mut buf = [0u8; 12];
        if !self.reader.read_bytes(addr, &mut buf) {
            return None;
        }
        let out = [
            f32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as f64,
            f32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as f64,
            f32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]) as f64,
        ];
        out.iter().all(|v| v.is_finite()).then_some(out)
    }

    /// Reads `UWorld` header fields using PDB-generated offsets.
    pub fn read_world(&self, world_ptr: u64) -> Option<WorldSnapshotHeader> {
        if world_ptr == 0 {
            return None;
        }
        let persistent_level_ptr = self
            .reader
            .read_u64(world_ptr.checked_add(rf::UWorld_PersistentLevel as u64)?)?;
        let levels = self
            .reader
            .read_tarray_header(world_ptr.checked_add(rf::UWorld_Levels as u64)?)?;
        let scene_ptr = self
            .reader
            .read_u64(world_ptr.checked_add(rf::UWorld_Scene as u64)?)?;
        let physics_scene_ptr = self
            .reader
            .read_u64(world_ptr.checked_add(rf::UWorld_PhysicsScene as u64)?)?;
        let net_driver_ptr = self
            .reader
            .read_u64(world_ptr.checked_add(rf::UWorld_NetDriver as u64)?)?;
        let time_seconds = self
            .reader
            .read_f64(world_ptr.checked_add(rf::UWorld_TimeSeconds as u64)?)?;
        if !time_seconds.is_finite() {
            return None;
        }
        Some(WorldSnapshotHeader {
            world_ptr,
            persistent_level_ptr,
            levels_data_ptr: levels.data,
            level_count: levels.num,
            _pad0: 0,
            scene_ptr,
            physics_scene_ptr,
            net_driver_ptr,
            time_seconds,
        })
    }

    /// Extracts an ABI 2 `CameraSnapshot` (`f64`) from a UE 4.5 `FSceneViewFamily*` (`f32`)
    /// verifying that `Family->Scene == expected_scene` and the projection/view matrices are valid.
    pub fn read_camera_from_view_family(&self, family_ptr: u64, expected_scene: u64) -> Option<CameraSnapshot> {
        if family_ptr == 0 || expected_scene == 0 {
            return None;
        }
        let fam_scene = self
            .reader
            .read_u64(family_ptr.checked_add(rf::FSceneViewFamily_Scene as u64)?)?;
        if fam_scene != expected_scene {
            return None;
        }
        let views = self
            .reader
            .read_tarray_header(family_ptr.checked_add(rf::FSceneViewFamily_Views as u64)?)?;
        if views.num != 1 || views.data == 0 {
            return None;
        }
        let view_ptr = self.reader.read_u64(views.data)?;
        if view_ptr == 0 {
            return None;
        }
        let vm_ptr = view_ptr.checked_add(rf::FSceneView_ViewMatrices as u64)?;
        let origin = self.read_fvector3_as_f64(vm_ptr.checked_add(rf::FViewMatrices_ViewOrigin as u64)?)?;
        let projection = self.read_fmatrix_as_f64(vm_ptr.checked_add(rf::FViewMatrices_ProjMatrix as u64)?)?;
        let view = self.read_fmatrix_as_f64(vm_ptr.checked_add(rf::FViewMatrices_ViewMatrix as u64)?)?;
        if projection[0] <= 0.0 || projection[5] <= 0.0 || (view[15] - 1.0).abs() > 1e-4 {
            return None;
        }
        Some(CameraSnapshot {
            origin,
            projection,
            view,
        })
    }

    /// Extracts a `StaticMeshInstancePod` from a UE 4.5 `UStaticMeshComponent*`.
    pub fn read_static_mesh_component(&self, comp_ptr: u64) -> Option<StaticMeshInstancePod> {
        if comp_ptr == 0 {
            return None;
        }
        let transform =
            self.read_ftransform(comp_ptr.checked_add(rf::USceneComponent_ComponentToWorld as u64)?)?;
        let static_mesh_ptr = self
            .reader
            .read_u64(comp_ptr.checked_add(rf::UStaticMeshComponent_StaticMesh as u64)?)?;
        let bounds_scale = self
            .reader
            .read_f32(comp_ptr.checked_add(rf::UPrimitiveComponent_BoundsScale as u64)?)?;
        let visibility_id = self
            .reader
            .read_i32(comp_ptr.checked_add(rf::UPrimitiveComponent_VisibilityId as u64)?)?;
        let visible = self.reader.read_bitfield_u32(
            comp_ptr,
            rf::USceneComponent_bVisible,
            rf::USceneComponent_bVisible_MASK,
        )?;
        let hidden_in_game = self.reader.read_bitfield_u32(
            comp_ptr,
            rf::USceneComponent_bHiddenInGame,
            rf::USceneComponent_bHiddenInGame_MASK,
        )?;
        Some(StaticMeshInstancePod {
            component_ptr: comp_ptr,
            static_mesh_ptr,
            transform,
            bounds_scale,
            visibility_id,
            visible: u8::from(visible),
            hidden_in_game: u8::from(hidden_in_game),
            _pad: [0; 6],
        })
    }

    /// Extracts an `InstancedStaticMeshBatchPod` from a UE 4.5 `UInstancedStaticMeshComponent*`.
    pub fn read_ism_component(&self, comp_ptr: u64) -> Option<InstancedStaticMeshBatchPod> {
        if comp_ptr == 0 {
            return None;
        }
        let transform =
            self.read_ftransform(comp_ptr.checked_add(rf::USceneComponent_ComponentToWorld as u64)?)?;
        let static_mesh_ptr = self
            .reader
            .read_u64(comp_ptr.checked_add(rf::UStaticMeshComponent_StaticMesh as u64)?)?;
        let inst_hdr = self
            .reader
            .read_tarray_header(comp_ptr.checked_add(rf::UInstancedStaticMeshComponent_PerInstanceSMData as u64)?)?;
        let visible = self.reader.read_bitfield_u32(
            comp_ptr,
            rf::USceneComponent_bVisible,
            rf::USceneComponent_bVisible_MASK,
        )?;
        let hidden_in_game = self.reader.read_bitfield_u32(
            comp_ptr,
            rf::USceneComponent_bHiddenInGame,
            rf::USceneComponent_bHiddenInGame_MASK,
        )?;
        Some(InstancedStaticMeshBatchPod {
            component_ptr: comp_ptr,
            static_mesh_ptr,
            transform,
            instance_data_ptr: inst_hdr.data,
            instance_count: inst_hdr.num,
            custom_data_floats: 0,
            custom_data_ptr: 0,
            custom_data_len: 0,
            visible: u8::from(visible),
            hidden_in_game: u8::from(hidden_in_game),
            _pad: [0; 2],
        })
    }

    /// Extracts a `SkeletalMeshPod` from a UE 4.5 `USkeletalMeshComponent*`.
    pub fn read_skeletal_mesh_component(&self, comp_ptr: u64) -> Option<SkeletalMeshPod> {
        if comp_ptr == 0 {
            return None;
        }
        let transform =
            self.read_ftransform(comp_ptr.checked_add(rf::USceneComponent_ComponentToWorld as u64)?)?;
        let skinned_asset_ptr = self
            .reader
            .read_u64(comp_ptr.checked_add(rf::USkinnedMeshComponent_SkeletalMesh as u64)?)?;
        let space_bases = self
            .reader
            .read_tarray_header(comp_ptr.checked_add(rf::USkinnedMeshComponent_SpaceBases as u64)?)?;
        let anim_instance_ptr = self
            .reader
            .read_u64(comp_ptr.checked_add(rf::USkeletalMeshComponent_AnimScriptInstance as u64)?)?;
        let global_anim_rate_scale = self
            .reader
            .read_f32(comp_ptr.checked_add(rf::USkeletalMeshComponent_GlobalAnimRateScale as u64)?)?;
        let vis_based_anim_tick_opt = self
            .reader
            .read_u8(comp_ptr.checked_add(rf::USkinnedMeshComponent_MeshComponentUpdateFlag as u64)?)?;
        let visible = self.reader.read_bitfield_u32(
            comp_ptr,
            rf::USceneComponent_bVisible,
            rf::USceneComponent_bVisible_MASK,
        )?;
        let hidden_in_game = self.reader.read_bitfield_u32(
            comp_ptr,
            rf::USceneComponent_bHiddenInGame,
            rf::USceneComponent_bHiddenInGame_MASK,
        )?;
        Some(SkeletalMeshPod {
            component_ptr: comp_ptr,
            skinned_asset_ptr,
            anim_instance_ptr,
            transform,
            bone_buffer_ptr: space_bases.data,
            bone_count: space_bases.num,
            read_buffer_index: 0,
            global_anim_rate_scale,
            vis_based_anim_tick_opt,
            visible: u8::from(visible),
            hidden_in_game: u8::from(hidden_in_game),
            _pad: 0,
        })
    }

    /// Extracts a `LightPod` from a UE 4.5 `ULightComponent*`.
    pub fn read_light_component(&self, comp_ptr: u64, kind: ComponentKind) -> Option<LightPod> {
        if comp_ptr == 0 {
            return None;
        }
        let transform =
            self.read_ftransform(comp_ptr.checked_add(rf::USceneComponent_ComponentToWorld as u64)?)?;
        let intensity = self
            .reader
            .read_f32(comp_ptr.checked_add(rf::ULightComponentBase_Intensity as u64)?)?;
        let mut color_bgra = [0u8; rs::FColor];
        if !self.reader.read_bytes(
            comp_ptr.checked_add(rf::ULightComponentBase_LightColor as u64)?,
            &mut color_bgra,
        ) {
            return None;
        }
        let color_linear = [
            srgb_u8_to_linear(color_bgra[rf::FColor_R]),
            srgb_u8_to_linear(color_bgra[rf::FColor_G]),
            srgb_u8_to_linear(color_bgra[rf::FColor_B]),
            (color_bgra[rf::FColor_A] as f32) / 255.0,
        ];
        let cast_shadows = self.reader.read_bitfield_u32(
            comp_ptr,
            rf::ULightComponentBase_CastShadows,
            rf::ULightComponentBase_CastShadows_MASK,
        )?;
        let visible = self.reader.read_bitfield_u32(
            comp_ptr,
            rf::USceneComponent_bVisible,
            rf::USceneComponent_bVisible_MASK,
        )?;
        let attenuation_radius = match kind {
            ComponentKind::PointLight | ComponentKind::SpotLight => self
                .reader
                .read_f32(comp_ptr.checked_add(rf::UPointLightComponent_AttenuationRadius as u64)?)
                .unwrap_or(0.0),
            _ => 0.0,
        };
        let (inner_cone_angle, outer_cone_angle) = if kind == ComponentKind::SpotLight {
            (
                self.reader
                    .read_f32(comp_ptr.checked_add(rf::USpotLightComponent_InnerConeAngle as u64)?)
                    .unwrap_or(0.0),
                self.reader
                    .read_f32(comp_ptr.checked_add(rf::USpotLightComponent_OuterConeAngle as u64)?)
                    .unwrap_or(0.0),
            )
        } else {
            (0.0, 0.0)
        };
        let light_source_angle = if kind == ComponentKind::DirectionalLight {
            self.reader
                .read_f32(comp_ptr.checked_add(rf::UDirectionalLightComponent_LightSourceAngle as u64)?)
                .unwrap_or(0.0)
        } else {
            0.0
        };
        Some(LightPod {
            component_ptr: comp_ptr,
            transform,
            intensity,
            color_bgra,
            color_linear,
            temperature: 6500.0,
            attenuation_radius,
            inner_cone_angle,
            outer_cone_angle,
            light_source_angle,
            cast_shadows: u8::from(cast_shadows),
            use_temperature: 0,
            visible: u8::from(visible),
            _pad: 0,
        })
    }

    /// Extracts a `LandscapeTilePod` from a UE 4.5 `ULandscapeComponent*`.
    pub fn read_landscape_component(&self, comp_ptr: u64) -> Option<LandscapeTilePod> {
        if comp_ptr == 0 {
            return None;
        }
        let transform =
            self.read_ftransform(comp_ptr.checked_add(rf::USceneComponent_ComponentToWorld as u64)?)?;
        let section_base_x = self
            .reader
            .read_i32(comp_ptr.checked_add(rf::ULandscapeComponent_SectionBaseX as u64)?)?;
        let section_base_y = self
            .reader
            .read_i32(comp_ptr.checked_add(rf::ULandscapeComponent_SectionBaseY as u64)?)?;
        let component_size_quads = self
            .reader
            .read_i32(comp_ptr.checked_add(rf::ULandscapeComponent_ComponentSizeQuads as u64)?)?;
        let subsection_size_quads = self
            .reader
            .read_i32(comp_ptr.checked_add(rf::ULandscapeComponent_SubsectionSizeQuads as u64)?)?;
        let num_subsections = self
            .reader
            .read_i32(comp_ptr.checked_add(rf::ULandscapeComponent_NumSubsections as u64)?)?;
        let heightmap_scale_bias =
            self.read_fvector4_as_f64(comp_ptr.checked_add(rf::ULandscapeComponent_HeightmapScaleBias as u64)?)?;
        let weightmap_scale_bias =
            self.read_fvector4_as_f64(comp_ptr.checked_add(rf::ULandscapeComponent_WeightmapScaleBias as u64)?)?;
        let heightmap_texture_ptr = self
            .reader
            .read_u64(comp_ptr.checked_add(rf::ULandscapeComponent_HeightmapTexture as u64)?)?;
        Some(LandscapeTilePod {
            component_ptr: comp_ptr,
            heightmap_texture_ptr,
            transform,
            section_base_x,
            section_base_y,
            component_size_quads,
            subsection_size_quads,
            num_subsections,
            _pad0: 0,
            heightmap_scale_bias,
            weightmap_scale_bias,
        })
    }

    fn read_fcolor_linear_rgb(&self, addr: u64) -> Option<[f32; 3]> {
        let mut bgra = [0u8; rs::FColor];
        if !self.reader.read_bytes(addr, &mut bgra) {
            return None;
        }
        Some([
            srgb_u8_to_linear(bgra[rf::FColor_R]),
            srgb_u8_to_linear(bgra[rf::FColor_G]),
            srgb_u8_to_linear(bgra[rf::FColor_B]),
        ])
    }

    fn read_flinear_color_rgb(&self, addr: u64) -> Option<[f32; 3]> {
        let mut buf = [0u8; rs::FLinearColor];
        if !self.reader.read_bytes(addr, &mut buf) {
            return None;
        }
        let f32_at = |off: usize| -> f32 {
            f32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
        };
        let out = [
            f32_at(rf::FLinearColor_R),
            f32_at(rf::FLinearColor_G),
            f32_at(rf::FLinearColor_B),
        ];
        out.iter().all(|v| v.is_finite()).then_some(out)
    }

    /// Reads live UE 4.5 `UDirectionalLightComponent` sun parameters strictly from PDB-generated offsets.
    pub fn read_directional_light_truth(&self, comp_ptr: u64) -> Option<AseDirectionalLightTruth> {
        if comp_ptr == 0 {
            return None;
        }
        let visible = self
            .reader
            .read_bitfield_u32(comp_ptr, rf::USceneComponent_bVisible, rf::USceneComponent_bVisible_MASK)
            .unwrap_or(true);
        let hidden = self
            .reader
            .read_bitfield_u32(
                comp_ptr,
                rf::USceneComponent_bHiddenInGame,
                rf::USceneComponent_bHiddenInGame_MASK,
            )
            .unwrap_or(false);
        if !visible || hidden {
            return None;
        }
        let affects_world = self
            .reader
            .read_bitfield_u32(
                comp_ptr,
                rf::UDirectionalLightComponent_bAffectsWorld,
                rf::UDirectionalLightComponent_bAffectsWorld_MASK,
            )
            .unwrap_or(true);
        let transform = self.read_ftransform(
            comp_ptr.checked_add(rf::UDirectionalLightComponent_ComponentToWorld as u64)?,
        )?;
        let sun_dir = quat_neg_x_axis_unit(transform.rotation_xyzw)?;
        let sun_intensity = self
            .reader
            .read_f32(comp_ptr.checked_add(rf::UDirectionalLightComponent_Intensity as u64)?)
            .filter(|v| v.is_finite() && *v >= 0.0)?;
        let mut sun_color = self
            .read_fcolor_linear_rgb(comp_ptr.checked_add(rf::UDirectionalLightComponent_LightColor as u64)?)
            .unwrap_or([1.0, 1.0, 1.0]);
        if sun_color[0] + sun_color[1] + sun_color[2] <= 1e-4 {
            sun_color = [1.0, 1.0, 1.0];
        }
        let source_angle_deg = self
            .reader
            .read_f32(comp_ptr.checked_add(rf::UDirectionalLightComponent_LightSourceAngle as u64)?)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.5357);
        let is_atmosphere_sun = self
            .reader
            .read_bitfield_u32(
                comp_ptr,
                rf::UDirectionalLightComponent_bUsedAsAtmosphereSunLight,
                rf::UDirectionalLightComponent_bUsedAsAtmosphereSunLight_MASK,
            )
            .unwrap_or(false);
        Some(AseDirectionalLightTruth {
            sun_dir,
            sun_intensity,
            sun_color,
            source_angle_deg,
            is_atmosphere_sun,
            affects_world,
        })
    }

    /// Reads live UE 4.5 `USkyLightComponent` sky lighting strictly from PDB-generated offsets.
    pub fn read_sky_light_truth(&self, comp_ptr: u64) -> Option<AseSkyLightTruth> {
        if comp_ptr == 0 {
            return None;
        }
        let visible = self
            .reader
            .read_bitfield_u32(comp_ptr, rf::USceneComponent_bVisible, rf::USceneComponent_bVisible_MASK)
            .unwrap_or(true);
        let hidden = self
            .reader
            .read_bitfield_u32(
                comp_ptr,
                rf::USceneComponent_bHiddenInGame,
                rf::USceneComponent_bHiddenInGame_MASK,
            )
            .unwrap_or(false);
        if !visible || hidden {
            return None;
        }
        let affects_world = self
            .reader
            .read_bitfield_u32(
                comp_ptr,
                rf::USkyLightComponent_bAffectsWorld,
                rf::USkyLightComponent_bAffectsWorld_MASK,
            )
            .unwrap_or(true);
        let intensity = self
            .reader
            .read_f32(comp_ptr.checked_add(rf::USkyLightComponent_Intensity as u64)?)
            .filter(|v| v.is_finite() && *v >= 0.0)?;
        let mut color = self
            .read_fcolor_linear_rgb(comp_ptr.checked_add(rf::USkyLightComponent_LightColor as u64)?)
            .unwrap_or([1.0, 1.0, 1.0]);
        if color[0] + color[1] + color[2] <= 1e-4 {
            color = [1.0, 1.0, 1.0];
        }
        let lower_hemisphere_is_black = self
            .reader
            .read_u8(comp_ptr.checked_add(rf::USkyLightComponent_bLowerHemisphereIsBlack as u64)?)
            .unwrap_or(1)
            != 0;
        Some(AseSkyLightTruth {
            intensity,
            color,
            lower_hemisphere_is_black,
            affects_world,
        })
    }

    /// Reads live UE 4.5 `UExponentialHeightFogComponent` parameters strictly from PDB-generated offsets.
    pub fn read_exponential_height_fog_truth(&self, comp_ptr: u64) -> Option<AseHeightFogTruth> {
        if comp_ptr == 0 {
            return None;
        }
        let visible = self
            .reader
            .read_bitfield_u32(comp_ptr, rf::USceneComponent_bVisible, rf::USceneComponent_bVisible_MASK)
            .unwrap_or(true);
        let hidden = self
            .reader
            .read_bitfield_u32(
                comp_ptr,
                rf::USceneComponent_bHiddenInGame,
                rf::USceneComponent_bHiddenInGame_MASK,
            )
            .unwrap_or(false);
        if !visible || hidden {
            return None;
        }
        let fog_density = self
            .reader
            .read_f32(comp_ptr.checked_add(rf::UExponentialHeightFogComponent_FogDensity as u64)?)
            .filter(|v| v.is_finite() && *v >= 0.0)?;
        let fog_height_falloff = self
            .reader
            .read_f32(comp_ptr.checked_add(rf::UExponentialHeightFogComponent_FogHeightFalloff as u64)?)
            .filter(|v| v.is_finite() && *v >= 0.0)?;
        let fog_color = self
            .read_flinear_color_rgb(
                comp_ptr.checked_add(rf::UExponentialHeightFogComponent_FogInscatteringColor as u64)?,
            )
            .unwrap_or([0.447, 0.638, 1.0]);
        let fog_max_opacity = self
            .reader
            .read_f32(comp_ptr.checked_add(rf::UExponentialHeightFogComponent_FogMaxOpacity as u64)?)
            .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
            .unwrap_or(1.0);
        let start_distance = self
            .reader
            .read_f32(comp_ptr.checked_add(rf::UExponentialHeightFogComponent_StartDistance as u64)?)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0);
        let priority = self
            .reader
            .read_f32(comp_ptr.checked_add(rf::UExponentialHeightFogComponent_Priority as u64)?)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        Some(AseHeightFogTruth {
            fog_density,
            fog_height_falloff,
            fog_max_opacity,
            start_distance,
            fog_color,
            priority,
        })
    }

    /// Reads UE 4.5 `UStaticMesh` LOD0 geometry & material descriptors purely from PDB offsets.
    pub fn read_static_mesh_lod0(&self, mesh_ptr: u64) -> Option<AseStaticMeshLodDesc> {
        if mesh_ptr == 0 {
            return None;
        }
        let render_data_ptr = self
            .reader
            .read_u64(mesh_ptr.checked_add(rf::UStaticMesh_RenderData as u64)?)?;
        if render_data_ptr == 0 {
            return None;
        }
        let lod_arr = self
            .reader
            .read_tarray_header(render_data_ptr.checked_add(rf::FStaticMeshRenderData_LODResources as u64)?)?;
        if lod_arr.num == 0 || lod_arr.data == 0 {
            return None;
        }
        let lod0_ptr = self.reader.read_u64(lod_arr.data)?;
        if lod0_ptr == 0 {
            return None;
        }
        let pos_vb = lod0_ptr.checked_add(rf::FStaticMeshLODResources_PositionVertexBuffer as u64)?;
        let sm_vb = lod0_ptr.checked_add(rf::FStaticMeshLODResources_VertexBuffer as u64)?;
        let ib = lod0_ptr.checked_add(rf::FStaticMeshLODResources_IndexBuffer as u64)?;

        let position_data_ptr = self
            .reader
            .read_u64(pos_vb.checked_add(rf::FPositionVertexBuffer_Data as u64)?)?;
        let position_stride = self
            .reader
            .read_u32(pos_vb.checked_add(rf::FPositionVertexBuffer_Stride as u64)?)?;
        let position_num_vertices = self
            .reader
            .read_u32(pos_vb.checked_add(rf::FPositionVertexBuffer_NumVertices as u64)?)?;

        let vertex_data_ptr = self
            .reader
            .read_u64(sm_vb.checked_add(rf::FStaticMeshVertexBuffer_Data as u64)?)?;
        let vertex_stride = self
            .reader
            .read_u32(sm_vb.checked_add(rf::FStaticMeshVertexBuffer_Stride as u64)?)?;
        let vertex_num_vertices = self
            .reader
            .read_u32(sm_vb.checked_add(rf::FStaticMeshVertexBuffer_NumVertices as u64)?)?;
        let num_tex_coords = self
            .reader
            .read_u32(sm_vb.checked_add(rf::FStaticMeshVertexBuffer_NumTexCoords as u64)?)?;
        let full_precision_uvs = self
            .reader
            .read_u8(sm_vb.checked_add(rf::FStaticMeshVertexBuffer_bUseFullPrecisionUVs as u64)?)?
            != 0;

        let idx_tarray_addr = ib
            .checked_add(rf::FRawStaticIndexBuffer_IndexStorage as u64)?
            .checked_add(rs::FResourceArrayInterface as u64)?;
        let idx_hdr = self.reader.read_tarray_header(idx_tarray_addr)?;
        let index_is_32bit = self
            .reader
            .read_u8(ib.checked_add(rf::FRawStaticIndexBuffer_b32Bit as u64)?)?
            != 0;

        let sections = self
            .reader
            .read_tarray_header(lod0_ptr.checked_add(rf::FStaticMeshLODResources_Sections as u64)?)?;
        let materials = self
            .reader
            .read_tarray_header(mesh_ptr.checked_add(rf::UStaticMesh_Materials as u64)?)?;

        Some(AseStaticMeshLodDesc {
            static_mesh_ptr: mesh_ptr,
            lod0_ptr,
            position_data_ptr,
            position_stride,
            position_num_vertices,
            vertex_data_ptr,
            vertex_stride,
            vertex_num_vertices,
            num_tex_coords,
            full_precision_uvs,
            index_data_ptr: idx_hdr.data,
            index_byte_len: idx_hdr.num,
            index_is_32bit,
            sections_data_ptr: sections.data,
            section_count: sections.num,
            materials_data_ptr: materials.data,
            material_count: materials.num,
        })
    }

    /// Reads UE 4.5 `UTexture2D` platform-data and mip0 bulk-data descriptors from PDB offsets.
    pub fn read_texture2d_desc(&self, tex_ptr: u64) -> Option<AseTexture2DDesc> {
        if tex_ptr == 0 {
            return None;
        }
        let srgb = self
            .reader
            .read_bitfield_u32(tex_ptr, rf::UTexture_SRGB, rf::UTexture_SRGB_MASK)?;
        let plat_ptr = self
            .reader
            .read_u64(tex_ptr.checked_add(rf::UTexture2D_PlatformData as u64)?)?;
        if plat_ptr == 0 {
            return None;
        }
        let size_x = self
            .reader
            .read_i32(plat_ptr.checked_add(rf::FTexturePlatformData_SizeX as u64)?)?;
        let size_y = self
            .reader
            .read_i32(plat_ptr.checked_add(rf::FTexturePlatformData_SizeY as u64)?)?;
        let pixel_format = self
            .reader
            .read_i32(plat_ptr.checked_add(rf::FTexturePlatformData_PixelFormat as u64)?)?;
        let mips = self
            .reader
            .read_tarray_header(plat_ptr.checked_add(rf::FTexturePlatformData_Mips as u64)?)?;
        let (mip0_size_x, mip0_size_y, mip0_bulk_data_ptr, mip0_element_count) =
            if mips.num > 0 && mips.data != 0 {
                let mip0_ptr = self.reader.read_u64(mips.data)?;
                if mip0_ptr != 0 {
                    let mx = self
                        .reader
                        .read_i32(mip0_ptr.checked_add(rf::FTexture2DMipMap_SizeX as u64)?)?;
                    let my = self
                        .reader
                        .read_i32(mip0_ptr.checked_add(rf::FTexture2DMipMap_SizeY as u64)?)?;
                    let bulk = mip0_ptr.checked_add(rf::FTexture2DMipMap_BulkData as u64)?;
                    let data_ptr = self
                        .reader
                        .read_u64(bulk.checked_add(rf::FUntypedBulkData_BulkData as u64)?)?;
                    let elem_count = self
                        .reader
                        .read_i32(bulk.checked_add(rf::FUntypedBulkData_ElementCount as u64)?)?;
                    (mx, my, data_ptr, elem_count)
                } else {
                    (0, 0, 0, 0)
                }
            } else {
                (0, 0, 0, 0)
            };
        Some(AseTexture2DDesc {
            texture_ptr: tex_ptr,
            size_x,
            size_y,
            pixel_format,
            mip_count: mips.num,
            mip0_size_x,
            mip0_size_y,
            mip0_bulk_data_ptr,
            mip0_element_count,
            srgb,
        })
    }
}

// ---------------------------------------------------------------------------
// Component RTTI classification & Incremental `UWorld` Scene Cache
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentKind {
    Scene,
    StaticMesh,
    InstancedStaticMesh,
    SkeletalMesh,
    Light,
    PointLight,
    SpotLight,
    DirectionalLight,
    SkyLight,
    ExponentialHeightFog,
    Landscape,
}

/// Registered UE 4.5 `UClass*` pointers for zero-guesswork component RTTI classification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AseComponentClasses {
    pub scene: u64,
    pub static_mesh: u64,
    pub ism: u64,
    pub skeletal_mesh: u64,
    pub light: u64,
    pub point_light: u64,
    pub spot_light: u64,
    pub directional_light: u64,
    pub sky_light: u64,
    pub height_fog: u64,
    pub landscape: u64,
}

impl AseComponentClasses {
    /// Resolves every `UClass*` pointer at runtime by calling the PDB-generated
    /// `StaticClass()` / `Z_Construct_UClass_*()` getters inside `ShooterGame.exe`.
    ///
    /// # Safety
    /// Must be called on the GameThread after UE4 UObject class registration has completed.
    pub unsafe fn resolve_live(exe_base: usize) -> Option<Self> {
        type StaticClassFn = unsafe extern "C" fn() -> *mut c_void;
        let call = |rva: u32| -> u64 {
            if exe_base == 0 || rva == 0 {
                return 0;
            }
            let f: StaticClassFn = unsafe { core::mem::transmute(exe_base + rva as usize) };
            unsafe { f() as u64 }
        };
        let scene = call(rr::USceneComponent_StaticClass);
        let static_mesh = call(rr::UStaticMeshComponent_StaticClass);
        let ism = call(rr::UInstancedStaticMeshComponent_StaticClass);
        let skeletal_mesh = call(rr::USkeletalMeshComponent_StaticClass);
        let light = call(rr::ULightComponent_StaticClass);
        if scene == 0 || static_mesh == 0 {
            return None;
        }
        Some(Self {
            scene,
            static_mesh,
            ism,
            skeletal_mesh,
            light,
            point_light: call(rr::UPointLightComponent_ZConstructClass),
            spot_light: call(rr::USpotLightComponent_StaticClass),
            directional_light: call(rr::UDirectionalLightComponent_StaticClass),
            sky_light: call(rr::USkyLightComponent_StaticClass),
            height_fog: call(rr::UExponentialHeightFogComponent_StaticClass),
            landscape: call(rr::ULandscapeComponent_ZConstructClass),
        })
    }

    /// Walks `UStruct::SuperStruct` (PDB offset `rf::UStruct_SuperStruct`) to classify a component `UClass*`.
    pub fn classify(&self, reader: &impl MemoryReader, mut class_ptr: u64) -> Option<ComponentKind> {
        for _ in 0..64 {
            match class_ptr {
                0 => break,
                c if self.ism != 0 && c == self.ism => return Some(ComponentKind::InstancedStaticMesh),
                c if self.static_mesh != 0 && c == self.static_mesh => return Some(ComponentKind::StaticMesh),
                c if self.skeletal_mesh != 0 && c == self.skeletal_mesh => return Some(ComponentKind::SkeletalMesh),
                c if self.spot_light != 0 && c == self.spot_light => return Some(ComponentKind::SpotLight),
                c if self.point_light != 0 && c == self.point_light => return Some(ComponentKind::PointLight),
                c if self.directional_light != 0 && c == self.directional_light => {
                    return Some(ComponentKind::DirectionalLight);
                }
                c if self.sky_light != 0 && c == self.sky_light => return Some(ComponentKind::SkyLight),
                c if self.height_fog != 0 && c == self.height_fog => {
                    return Some(ComponentKind::ExponentialHeightFog);
                }
                c if self.light != 0 && c == self.light => return Some(ComponentKind::Light),
                c if self.landscape != 0 && c == self.landscape => return Some(ComponentKind::Landscape),
                c if self.scene != 0 && c == self.scene => return Some(ComponentKind::Scene),
                c => {
                    class_ptr = reader.read_u64(c.checked_add(rf::UStruct_SuperStruct as u64)?)?;
                }
            }
        }
        None
    }
}

#[derive(Default)]
struct CachedLevel {
    actors_header: TArrayHeader,
    next_actor_index: u32,
    scan_complete: bool,
    seen_components: HashSet<u64>,
    pending_components: Vec<u64>,
    statics: Vec<StaticMeshInstancePod>,
    ism: Vec<InstancedStaticMeshBatchPod>,
    skeletal: Vec<SkeletalMeshPod>,
    lights: Vec<LightPod>,
    landscapes: Vec<LandscapeTilePod>,
    dir_light_ptrs: Vec<u64>,
    sky_light_ptrs: Vec<u64>,
    height_fog_ptrs: Vec<u64>,
}

#[derive(Clone, Copy, Debug)]
enum SlotRef {
    Static(usize),
    Ism(usize),
    Skeletal(usize),
    Light(usize, ComponentKind),
    Landscape(usize),
}

/// Incremental UE 4.5 `UWorld` scene extractor & cache.
pub struct AseLiveSceneCache {
    world_ptr: u64,
    scene_ptr: u64,
    active_levels: Vec<u64>,
    levels: HashMap<u64, CachedLevel>,
    class_cache: HashMap<u64, Option<ComponentKind>>,
    slots: HashMap<u64, SlotRef>,
    pub statics: Vec<StaticMeshInstancePod>,
    pub ism: Vec<InstancedStaticMeshBatchPod>,
    pub skeletal: Vec<SkeletalMeshPod>,
    pub lights: Vec<LightPod>,
    pub landscapes: Vec<LandscapeTilePod>,
    pub scene_lighting: LiveSceneLightingPod,
    dir_light_ptrs: Vec<u64>,
    sky_light_ptrs: Vec<u64>,
    height_fog_ptrs: Vec<u64>,
    pub actors_per_frame_budget: u32,
    pub discovery_passes: u64,
    pub incremental_refreshes: u64,
    needs_publish: bool,
}

impl Default for AseLiveSceneCache {
    fn default() -> Self {
        Self::new(512)
    }
}

impl AseLiveSceneCache {
    pub fn new(actors_per_frame_budget: u32) -> Self {
        Self {
            world_ptr: 0,
            scene_ptr: 0,
            active_levels: Vec::new(),
            levels: HashMap::new(),
            class_cache: HashMap::new(),
            slots: HashMap::new(),
            statics: Vec::new(),
            ism: Vec::new(),
            skeletal: Vec::new(),
            lights: Vec::new(),
            landscapes: Vec::new(),
            scene_lighting: LiveSceneLightingPod::default(),
            dir_light_ptrs: Vec::new(),
            sky_light_ptrs: Vec::new(),
            height_fog_ptrs: Vec::new(),
            actors_per_frame_budget: actors_per_frame_budget.max(1),
            discovery_passes: 0,
            incremental_refreshes: 0,
            needs_publish: false,
        }
    }

    pub fn clear(&mut self) {
        self.world_ptr = 0;
        self.scene_ptr = 0;
        self.active_levels.clear();
        self.levels.clear();
        self.class_cache.clear();
        self.slots.clear();
        self.statics.clear();
        self.ism.clear();
        self.skeletal.clear();
        self.lights.clear();
        self.landscapes.clear();
        self.scene_lighting = LiveSceneLightingPod::default();
        self.dir_light_ptrs.clear();
        self.sky_light_ptrs.clear();
        self.height_fog_ptrs.clear();
        self.needs_publish = false;
    }

    pub fn is_discovery_complete(&self) -> bool {
        !self.active_levels.is_empty()
            && self
                .active_levels
                .iter()
                .all(|lvl| self.levels.get(lvl).is_some_and(|c| c.scan_complete))
    }

    pub fn extract_incremental(
        &mut self,
        reader: &impl MemoryReader,
        classes: &AseComponentClasses,
        world_ptr: u64,
    ) -> Option<WorldSnapshotHeader> {
        let ex = AseSceneExtractor::new(reader);
        let world = ex.read_world(world_ptr)?;
        if self.world_ptr != world.world_ptr || self.scene_ptr != world.scene_ptr {
            self.clear();
            self.world_ptr = world.world_ptr;
            self.scene_ptr = world.scene_ptr;
        }

        let mut next_levels = Vec::with_capacity(world.level_count.min(256) as usize);
        if world.levels_data_ptr != 0 && world.level_count > 0 {
            for i in 0..(world.level_count as usize).min(256) {
                let Some(addr) = world.levels_data_ptr.checked_add((i * 8) as u64) else {
                    break;
                };
                if let Some(lvl_ptr) = reader.read_u64(addr) {
                    if lvl_ptr != 0 && !next_levels.contains(&lvl_ptr) {
                        next_levels.push(lvl_ptr);
                    }
                }
            }
        }
        if next_levels.is_empty() && world.persistent_level_ptr != 0 {
            next_levels.push(world.persistent_level_ptr);
        }

        if next_levels != self.active_levels {
            let keep: HashSet<u64> = next_levels.iter().copied().collect();
            self.levels.retain(|k, _| keep.contains(k));
            self.active_levels = next_levels;
            self.needs_publish = true;
        }

        let mut budget = self.actors_per_frame_budget;
        let mut did_discover = false;
        for &lvl_ptr in &self.active_levels {
            if budget == 0 {
                break;
            }
            let Some(actors_hdr) =
                reader.read_tarray_header(lvl_ptr.checked_add(rf::ULevel_Actors as u64)?)
            else {
                continue;
            };
            let entry = self.levels.entry(lvl_ptr).or_default();
            if entry.actors_header != actors_hdr {
                if entry.actors_header.data != actors_hdr.data || actors_hdr.num < entry.next_actor_index {
                    *entry = CachedLevel {
                        actors_header: actors_hdr,
                        ..Default::default()
                    };
                } else {
                    entry.actors_header = actors_hdr;
                    entry.scan_complete = false;
                }
            }
            if entry.scan_complete {
                continue;
            }
            did_discover = true;
            while entry.next_actor_index < entry.actors_header.num && budget > 0 {
                let idx = entry.next_actor_index;
                entry.next_actor_index += 1;
                budget -= 1;
                let Some(ptr_addr) = entry.actors_header.data.checked_add((idx as u64) * 8) else {
                    break;
                };
                let Some(actor_ptr) = reader.read_u64(ptr_addr) else {
                    continue;
                };
                if actor_ptr == 0 {
                    continue;
                }
                Self::collect_actor_components(reader, classes, &mut self.class_cache, entry, actor_ptr);
            }
            if entry.next_actor_index >= entry.actors_header.num {
                entry.scan_complete = true;
                self.needs_publish = true;
            }
        }
        if did_discover {
            self.discovery_passes += 1;
        }

        if self.needs_publish {
            self.rebuild_flat_buffers();
            self.refresh_scene_lighting(reader);
            self.needs_publish = false;
        } else {
            self.refresh_dynamic_components(reader);
            self.refresh_scene_lighting(reader);
        }

        Some(world)
    }

    fn collect_actor_components(
        reader: &impl MemoryReader,
        classes: &AseComponentClasses,
        class_cache: &mut HashMap<u64, Option<ComponentKind>>,
        level: &mut CachedLevel,
        actor_ptr: u64,
    ) {
        if let Some(root_addr) = actor_ptr.checked_add(rf::AActor_RootComponent as u64) {
            if let Some(root) = reader.read_u64(root_addr) {
                if root != 0 {
                    level.pending_components.push(root);
                }
            }
        }
        if let Some(owned_addr) = actor_ptr.checked_add(rf::AActor_OwnedComponents as u64) {
            if let Some(owned) = reader.read_tarray_header(owned_addr) {
                for i in 0..(owned.num as usize).min(256) {
                    let Some(addr) = owned.data.checked_add((i * 8) as u64) else {
                        break;
                    };
                    if let Some(comp) = reader.read_u64(addr) {
                        if comp != 0 {
                            level.pending_components.push(comp);
                        }
                    }
                }
            }
        }

        let ex = AseSceneExtractor::new(reader);
        while let Some(comp_ptr) = level.pending_components.pop() {
            if !level.seen_components.insert(comp_ptr) {
                continue;
            }
            let Some(class_addr) = comp_ptr.checked_add(rf::UObjectBase_Class as u64) else {
                continue;
            };
            let Some(class_ptr) = reader.read_u64(class_addr) else {
                continue;
            };
            let Some(kind) = *class_cache
                .entry(class_ptr)
                .or_insert_with(|| classes.classify(reader, class_ptr))
            else {
                continue;
            };
            if let Some(children_addr) = comp_ptr.checked_add(rf::USceneComponent_AttachChildren as u64) {
                if let Some(children) = reader.read_tarray_header(children_addr) {
                    for i in 0..(children.num as usize).min(128) {
                        let Some(c_addr) = children.data.checked_add((i * 8) as u64) else {
                            break;
                        };
                        if let Some(child) = reader.read_u64(c_addr) {
                            if child != 0 {
                                level.pending_components.push(child);
                            }
                        }
                    }
                }
            }

            match kind {
                ComponentKind::Scene => {}
                ComponentKind::StaticMesh => {
                    if let Some(pod) = ex.read_static_mesh_component(comp_ptr) {
                        if pod.static_mesh_ptr != 0 {
                            level.statics.push(pod);
                        }
                    }
                }
                ComponentKind::InstancedStaticMesh => {
                    if let Some(pod) = ex.read_ism_component(comp_ptr) {
                        if pod.static_mesh_ptr != 0 && pod.instance_count > 0 {
                            level.ism.push(pod);
                        }
                    }
                }
                ComponentKind::SkeletalMesh => {
                    if let Some(pod) = ex.read_skeletal_mesh_component(comp_ptr) {
                        if pod.skinned_asset_ptr != 0 {
                            level.skeletal.push(pod);
                        }
                    }
                }
                ComponentKind::Light
                | ComponentKind::PointLight
                | ComponentKind::SpotLight
                | ComponentKind::DirectionalLight => {
                    if kind == ComponentKind::DirectionalLight {
                        level.dir_light_ptrs.push(comp_ptr);
                    }
                    if let Some(pod) = ex.read_light_component(comp_ptr, kind) {
                        level.lights.push(pod);
                    }
                }
                ComponentKind::SkyLight => {
                    level.sky_light_ptrs.push(comp_ptr);
                }
                ComponentKind::ExponentialHeightFog => {
                    level.height_fog_ptrs.push(comp_ptr);
                }
                ComponentKind::Landscape => {
                    if let Some(pod) = ex.read_landscape_component(comp_ptr) {
                        level.landscapes.push(pod);
                    }
                }
            }
        }
    }

    fn rebuild_flat_buffers(&mut self) {
        self.statics.clear();
        self.ism.clear();
        self.skeletal.clear();
        self.lights.clear();
        self.landscapes.clear();
        self.dir_light_ptrs.clear();
        self.sky_light_ptrs.clear();
        self.height_fog_ptrs.clear();
        self.slots.clear();

        for &lvl_ptr in &self.active_levels {
            let Some(lvl) = self.levels.get(&lvl_ptr) else {
                continue;
            };
            for &p in &lvl.statics {
                let idx = self.statics.len();
                self.statics.push(p);
                self.slots.insert(p.component_ptr, SlotRef::Static(idx));
            }
            for &p in &lvl.ism {
                let idx = self.ism.len();
                self.ism.push(p);
                self.slots.insert(p.component_ptr, SlotRef::Ism(idx));
            }
            for &p in &lvl.skeletal {
                let idx = self.skeletal.len();
                self.skeletal.push(p);
                self.slots.insert(p.component_ptr, SlotRef::Skeletal(idx));
            }
            for &p in &lvl.lights {
                let idx = self.lights.len();
                self.lights.push(p);
                let kind = if p.light_source_angle > 0.0 {
                    ComponentKind::DirectionalLight
                } else if p.outer_cone_angle > 0.0 {
                    ComponentKind::SpotLight
                } else if p.attenuation_radius > 0.0 {
                    ComponentKind::PointLight
                } else {
                    ComponentKind::Light
                };
                self.slots.insert(p.component_ptr, SlotRef::Light(idx, kind));
            }
            for &p in &lvl.landscapes {
                let idx = self.landscapes.len();
                self.landscapes.push(p);
                self.slots.insert(p.component_ptr, SlotRef::Landscape(idx));
            }
            for &ptr in &lvl.dir_light_ptrs {
                if !self.dir_light_ptrs.contains(&ptr) {
                    self.dir_light_ptrs.push(ptr);
                }
            }
            for &ptr in &lvl.sky_light_ptrs {
                if !self.sky_light_ptrs.contains(&ptr) {
                    self.sky_light_ptrs.push(ptr);
                }
            }
            for &ptr in &lvl.height_fog_ptrs {
                if !self.height_fog_ptrs.contains(&ptr) {
                    self.height_fog_ptrs.push(ptr);
                }
            }
        }
    }

    /// Re-extracts live UE 4.5 directional sun, sky light, and exponential height fog parameters
    /// from discovered world components into ABI-3 [`LiveSceneLightingPod`] (`<1 us` per frame).
    pub fn refresh_scene_lighting(&mut self, reader: &impl MemoryReader) {
        let ex = AseSceneExtractor::new(reader);
        let mut out = LiveSceneLightingPod::default();

        // 1. UDirectionalLightComponent: prefer active atmosphere sun above horizon with highest intensity.
        let mut best_sun: Option<(u8, f32, AseDirectionalLightTruth)> = None;
        for &ptr in &self.dir_light_ptrs {
            let Some(truth) = ex.read_directional_light_truth(ptr) else {
                continue;
            };
            if !truth.affects_world {
                continue;
            }
            let tier = if truth.is_atmosphere_sun && truth.sun_dir[2] > 0.0 {
                3
            } else if truth.is_atmosphere_sun {
                2
            } else if truth.sun_dir[2] > 0.0 {
                1
            } else {
                0
            };
            let take = match best_sun {
                None => true,
                Some((best_tier, best_int, _)) => {
                    tier > best_tier || (tier == best_tier && truth.sun_intensity > best_int)
                }
            };
            if take {
                best_sun = Some((tier, truth.sun_intensity, truth));
            }
        }
        if let Some((_, _, sun)) = best_sun {
            out.present_flags |= SCENE_LIGHTING_HAS_SUN;
            out.sun_atmosphere_index = 0;
            out.sun_dir = sun.sun_dir;
            out.sun_intensity = sun.sun_intensity;
            out.sun_color = sun.sun_color;
            out.sun_source_angle_deg = sun.source_angle_deg;
        }

        // 2. USkyLightComponent: pick active sky light with highest intensity.
        let mut best_sky: Option<AseSkyLightTruth> = None;
        for &ptr in &self.sky_light_ptrs {
            let Some(sky) = ex.read_sky_light_truth(ptr) else {
                continue;
            };
            if !sky.affects_world {
                continue;
            }
            if best_sky.is_none_or(|prev| sky.intensity > prev.intensity) {
                best_sky = Some(sky);
            }
        }
        if let Some(sky) = best_sky {
            out.present_flags |= SCENE_LIGHTING_HAS_SKY_LIGHT;
            out.sky_intensity = sky.intensity;
            out.sky_color = sky.color;
            out.sky_lower_hemisphere_color = if sky.lower_hemisphere_is_black {
                [0.0, 0.0, 0.0]
            } else {
                [sky.color[0] * 0.25, sky.color[1] * 0.25, sky.color[2] * 0.25]
            };
        }

        // 3. UExponentialHeightFogComponent: prefer highest priority, tiebreak by density.
        let mut best_fog: Option<AseHeightFogTruth> = None;
        for &ptr in &self.height_fog_ptrs {
            let Some(fog) = ex.read_exponential_height_fog_truth(ptr) else {
                continue;
            };
            let take = match best_fog {
                None => true,
                Some(prev) => {
                    fog.priority > prev.priority
                        || (fog.priority == prev.priority && fog.fog_density > prev.fog_density)
                }
            };
            if take {
                best_fog = Some(fog);
            }
        }
        if let Some(fog) = best_fog {
            out.present_flags |= SCENE_LIGHTING_HAS_HEIGHT_FOG;
            out.fog_density = fog.fog_density;
            out.fog_height_falloff = fog.fog_height_falloff;
            out.fog_max_opacity = fog.fog_max_opacity;
            out.fog_start_distance = fog.start_distance;
            out.fog_color = fog.fog_color;
            out.volumetric_fog_enabled = 0;
        }

        self.scene_lighting = out;
    }

    fn refresh_dynamic_components(&mut self, reader: &impl MemoryReader) {
        if self.slots.is_empty() {
            return;
        }
        let ex = AseSceneExtractor::new(reader);
        self.incremental_refreshes += 1;

        for skel in &mut self.skeletal {
            match ex.read_skeletal_mesh_component(skel.component_ptr) {
                Some(updated) => *skel = updated,
                None => skel.visible = 0,
            }
        }
        for stat in &mut self.statics {
            let dirty = reader
                .read_bitfield_u32(
                    stat.component_ptr,
                    rf::UActorComponent_bRenderTransformDirty,
                    rf::UActorComponent_bRenderTransformDirty_MASK,
                )
                .unwrap_or(false);
            if dirty {
                if let Some(updated) = ex.read_static_mesh_component(stat.component_ptr) {
                    *stat = updated;
                }
            }
        }
    }

    pub fn refresh_component(&mut self, reader: &impl MemoryReader, comp_ptr: u64) -> bool {
        let Some(&slot) = self.slots.get(&comp_ptr) else {
            return false;
        };
        let ex = AseSceneExtractor::new(reader);
        match slot {
            SlotRef::Static(idx) => match ex.read_static_mesh_component(comp_ptr) {
                Some(pod) => self.statics[idx] = pod,
                None => self.statics[idx].visible = 0,
            },
            SlotRef::Ism(idx) => match ex.read_ism_component(comp_ptr) {
                Some(pod) => self.ism[idx] = pod,
                None => self.ism[idx].visible = 0,
            },
            SlotRef::Skeletal(idx) => match ex.read_skeletal_mesh_component(comp_ptr) {
                Some(pod) => self.skeletal[idx] = pod,
                None => self.skeletal[idx].visible = 0,
            },
            SlotRef::Light(idx, kind) => match ex.read_light_component(comp_ptr, kind) {
                Some(pod) => self.lights[idx] = pod,
                None => self.lights[idx].visible = 0,
            },
            SlotRef::Landscape(idx) => {
                if let Some(pod) = ex.read_landscape_component(comp_ptr) {
                    self.landscapes[idx] = pod;
                }
            }
        }
        true
    }

    /// Builds a zero-copy borrowed ABI 3 [`LiveWorldSubmission`] pointing directly into this
    /// cache's contiguous POD slices and live-extracted [`LiveSceneLightingPod`].
    pub fn build_submission(
        &self,
        world: WorldSnapshotHeader,
        camera: CameraSnapshot,
        exe_base: u64,
        water_level_z: Option<f64>,
    ) -> LiveWorldSubmission {
        let mut scene_lighting = self.scene_lighting;
        if let Some(wz) = water_level_z {
            if wz.is_finite() {
                scene_lighting.present_flags |= SCENE_LIGHTING_HAS_WATER_LEVEL;
                scene_lighting.water_level_z = wz as f32;
            }
        }
        LiveWorldSubmission {
            abi_version: HOST_ABI_VERSION,
            _pad: 0,
            world,
            camera,
            statics: self.statics.as_slice().into(),
            ism: self.ism.as_slice().into(),
            skeletal: self.skeletal.as_slice().into(),
            lights: self.lights.as_slice().into(),
            landscapes: self.landscapes.as_slice().into(),
            exe_base,
            water_level_z: water_level_z.unwrap_or(0.0),
            has_water_level: u32::from(water_level_z.is_some()),
            _pad2: 0,
            scene_lighting,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u8(buf: &mut [u8], off: usize, v: u8) {
        buf[off] = v;
    }
    fn put_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_i32(buf: &mut [u8], off: usize, v: i32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_f32(buf: &mut [u8], off: usize, v: f32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_u64(buf: &mut [u8], off: usize, v: u64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
    fn put_f64(buf: &mut [u8], off: usize, v: f64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
    fn put_tarray(buf: &mut [u8], off: usize, data: u64, num: i32, max: i32) {
        put_u64(buf, off, data);
        put_i32(buf, off + 8, num);
        put_i32(buf, off + 12, max);
    }
    fn put_ue45_transform(buf: &mut [u8], off: usize, rot: [f32; 4], trans: [f32; 3], scale: [f32; 3]) {
        for (i, &v) in rot.iter().enumerate() {
            put_f32(buf, off + rf::FTransform_Rotation + i * 4, v);
        }
        for (i, &v) in trans.iter().enumerate() {
            put_f32(buf, off + rf::FTransform_Translation + i * 4, v);
        }
        for (i, &v) in scale.iter().enumerate() {
            put_f32(buf, off + rf::FTransform_Scale3D + i * 4, v);
        }
    }

    #[test]
    fn incremental_ue45_world_extraction_traverses_all_component_kinds_using_pdb_offsets() {
        const BASE: u64 = 0x0000_0001_0000_0000;
        let mut mem = vec![0u8; 0x20000];

        let cls_scene = BASE + 0x0100;
        let cls_static = BASE + 0x0200;
        let cls_ism = BASE + 0x0300;
        let cls_skel = BASE + 0x0400;
        let cls_light = BASE + 0x0500;
        let cls_point = BASE + 0x0600;
        let cls_spot = BASE + 0x0700;
        let cls_dir = BASE + 0x0800;
        let cls_land = BASE + 0x0900;
        let cls_custom_static_sub = BASE + 0x0A00;
        let cls_sky = BASE + 0x0B00;
        let cls_fog = BASE + 0x0C00;

        put_u64(&mut mem, 0x0200 + rf::UStruct_SuperStruct, cls_scene);
        put_u64(&mut mem, 0x0300 + rf::UStruct_SuperStruct, cls_static);
        put_u64(&mut mem, 0x0400 + rf::UStruct_SuperStruct, cls_scene);
        put_u64(&mut mem, 0x0500 + rf::UStruct_SuperStruct, cls_scene);
        put_u64(&mut mem, 0x0600 + rf::UStruct_SuperStruct, cls_light);
        put_u64(&mut mem, 0x0700 + rf::UStruct_SuperStruct, cls_point);
        put_u64(&mut mem, 0x0800 + rf::UStruct_SuperStruct, cls_light);
        put_u64(&mut mem, 0x0900 + rf::UStruct_SuperStruct, cls_scene);
        put_u64(&mut mem, 0x0A00 + rf::UStruct_SuperStruct, cls_static);
        put_u64(&mut mem, 0x0B00 + rf::UStruct_SuperStruct, cls_scene);
        put_u64(&mut mem, 0x0C00 + rf::UStruct_SuperStruct, cls_scene);

        let classes = AseComponentClasses {
            scene: cls_scene,
            static_mesh: cls_static,
            ism: cls_ism,
            skeletal_mesh: cls_skel,
            light: cls_light,
            point_light: cls_point,
            spot_light: cls_spot,
            directional_light: cls_dir,
            sky_light: cls_sky,
            height_fog: cls_fog,
            landscape: cls_land,
        };

        let world_off = 0x1000;
        let level_off = 0x2000;
        let levels_arr_off = 0x1F00;
        let actors_arr_off = 0x2F00;
        put_u64(&mut mem, world_off + rf::UWorld_PersistentLevel, BASE + level_off as u64);
        put_tarray(&mut mem, world_off + rf::UWorld_Levels, BASE + levels_arr_off as u64, 1, 1);
        put_u64(&mut mem, levels_arr_off, BASE + level_off as u64);
        put_u64(&mut mem, world_off + rf::UWorld_Scene, BASE + 0x1E00);
        put_u64(&mut mem, world_off + rf::UWorld_PhysicsScene, BASE + 0x1E80);
        put_u64(&mut mem, world_off + rf::UWorld_NetDriver, BASE + 0x1EC0);
        put_f64(&mut mem, world_off + rf::UWorld_TimeSeconds, 420.25);

        let actor_offs = [0x3000usize, 0x3800, 0x4000, 0x4800, 0x5000, 0x5800];
        put_tarray(&mut mem, level_off + rf::ULevel_Actors, BASE + actors_arr_off as u64, 6, 6);
        for (i, &a_off) in actor_offs.iter().enumerate() {
            put_u64(&mut mem, actors_arr_off + i * 8, BASE + a_off as u64);
        }

        let sm_off = 0x6000;
        put_u64(&mut mem, actor_offs[0] + rf::AActor_RootComponent, BASE + sm_off as u64);
        put_u64(&mut mem, sm_off + rf::UObjectBase_Class, cls_custom_static_sub);
        put_ue45_transform(
            &mut mem,
            sm_off + rf::USceneComponent_ComponentToWorld,
            [0.0, 0.0, 0.0, 1.0],
            [1250.5, -3400.25, 88.0],
            [1.0, 1.0, 1.0],
        );
        put_u32(&mut mem, sm_off + rf::USceneComponent_bVisible, rf::USceneComponent_bVisible_MASK);
        put_u64(&mut mem, sm_off + rf::UStaticMeshComponent_StaticMesh, BASE + 0x18000);
        put_f32(&mut mem, sm_off + rf::UPrimitiveComponent_BoundsScale, 1.25);
        put_i32(&mut mem, sm_off + rf::UPrimitiveComponent_VisibilityId, 77);

        let ism_off = 0x7000;
        put_u64(&mut mem, actor_offs[1] + rf::AActor_RootComponent, BASE + ism_off as u64);
        put_u64(&mut mem, ism_off + rf::UObjectBase_Class, cls_ism);
        put_ue45_transform(
            &mut mem,
            ism_off + rf::USceneComponent_ComponentToWorld,
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
        );
        put_u32(&mut mem, ism_off + rf::USceneComponent_bVisible, rf::USceneComponent_bVisible_MASK);
        put_u64(&mut mem, ism_off + rf::UStaticMeshComponent_StaticMesh, BASE + 0x18200);
        put_tarray(&mut mem, ism_off + rf::UInstancedStaticMeshComponent_PerInstanceSMData, BASE + 0x19000, 140, 160);

        let skel_off = 0x8000;
        let spot_off = 0x9000;
        let children_arr_off = 0x8F00;
        put_u64(&mut mem, actor_offs[2] + rf::AActor_RootComponent, BASE + skel_off as u64);
        put_u64(&mut mem, skel_off + rf::UObjectBase_Class, cls_skel);
        put_ue45_transform(
            &mut mem,
            skel_off + rf::USceneComponent_ComponentToWorld,
            [0.0, 0.0, 0.70710677, 0.70710677],
            [500.0, 600.0, 120.0],
            [2.0, 2.0, 2.0],
        );
        put_u32(&mut mem, skel_off + rf::USceneComponent_bVisible, rf::USceneComponent_bVisible_MASK);
        put_u64(&mut mem, skel_off + rf::USkinnedMeshComponent_SkeletalMesh, BASE + 0x18400);
        put_tarray(&mut mem, skel_off + rf::USkinnedMeshComponent_SpaceBases, BASE + 0x1A000, 64, 64);
        put_u64(&mut mem, skel_off + rf::USkeletalMeshComponent_AnimScriptInstance, BASE + 0x18600);
        put_f32(&mut mem, skel_off + rf::USkeletalMeshComponent_GlobalAnimRateScale, 1.5);
        put_u8(&mut mem, skel_off + rf::USkinnedMeshComponent_MeshComponentUpdateFlag, 2);
        put_tarray(&mut mem, skel_off + rf::USceneComponent_AttachChildren, BASE + children_arr_off as u64, 1, 1);
        put_u64(&mut mem, children_arr_off, BASE + spot_off as u64);

        put_u64(&mut mem, spot_off + rf::UObjectBase_Class, cls_spot);
        put_ue45_transform(
            &mut mem,
            spot_off + rf::USceneComponent_ComponentToWorld,
            [0.0, 0.0, 0.0, 1.0],
            [510.0, 610.0, 200.0],
            [1.0, 1.0, 1.0],
        );
        put_u32(&mut mem, spot_off + rf::USceneComponent_bVisible, rf::USceneComponent_bVisible_MASK);
        put_f32(&mut mem, spot_off + rf::ULightComponentBase_Intensity, 5000.0);
        mem[spot_off + rf::ULightComponentBase_LightColor..spot_off + rf::ULightComponentBase_LightColor + 4]
            .copy_from_slice(&[128, 200, 255, 255]);
        put_u32(
            &mut mem,
            spot_off + rf::ULightComponentBase_CastShadows,
            rf::ULightComponentBase_CastShadows_MASK,
        );
        put_f32(&mut mem, spot_off + rf::UPointLightComponent_AttenuationRadius, 1200.0);
        put_f32(&mut mem, spot_off + rf::USpotLightComponent_InnerConeAngle, 22.0);
        put_f32(&mut mem, spot_off + rf::USpotLightComponent_OuterConeAngle, 44.0);

        let dir_off = 0xA000;
        put_u64(&mut mem, actor_offs[3] + rf::AActor_RootComponent, BASE + dir_off as u64);
        put_u64(&mut mem, dir_off + rf::UObjectBase_Class, cls_dir);
        // Pitch -45 deg around Y axis: light shines along +X rotated down -> toward-sun (-X) has +Z > 0.
        put_ue45_transform(
            &mut mem,
            dir_off + rf::UDirectionalLightComponent_ComponentToWorld,
            [0.0, 0.38268343, 0.0, 0.9238795],
            [0.0, 0.0, 10000.0],
            [1.0, 1.0, 1.0],
        );
        put_u32(&mut mem, dir_off + rf::USceneComponent_bVisible, rf::USceneComponent_bVisible_MASK);
        put_u32(
            &mut mem,
            dir_off + rf::UDirectionalLightComponent_bAffectsWorld,
            rf::UDirectionalLightComponent_bAffectsWorld_MASK,
        );
        put_u32(
            &mut mem,
            dir_off + rf::UDirectionalLightComponent_bUsedAsAtmosphereSunLight,
            rf::UDirectionalLightComponent_bUsedAsAtmosphereSunLight_MASK,
        );
        put_f32(&mut mem, dir_off + rf::UDirectionalLightComponent_Intensity, 3.14);
        mem[dir_off + rf::UDirectionalLightComponent_LightColor
            ..dir_off + rf::UDirectionalLightComponent_LightColor + 4]
            .copy_from_slice(&[200, 235, 255, 255]);
        put_f32(&mut mem, dir_off + rf::UDirectionalLightComponent_LightSourceAngle, 0.53);

        // SkyLight + ExponentialHeightFog components attached to actor 5
        let sky_off = 0xC000;
        let fog_off = 0xD000;
        let env_owned_arr_off = 0x5E00;
        put_u64(&mut mem, actor_offs[5] + rf::AActor_RootComponent, BASE + sky_off as u64);
        put_tarray(
            &mut mem,
            actor_offs[5] + rf::AActor_OwnedComponents,
            BASE + env_owned_arr_off as u64,
            2,
            2,
        );
        put_u64(&mut mem, env_owned_arr_off, BASE + sky_off as u64);
        put_u64(&mut mem, env_owned_arr_off + 8, BASE + fog_off as u64);

        put_u64(&mut mem, sky_off + rf::UObjectBase_Class, cls_sky);
        put_u32(&mut mem, sky_off + rf::USceneComponent_bVisible, rf::USceneComponent_bVisible_MASK);
        put_u32(
            &mut mem,
            sky_off + rf::USkyLightComponent_bAffectsWorld,
            rf::USkyLightComponent_bAffectsWorld_MASK,
        );
        put_f32(&mut mem, sky_off + rf::USkyLightComponent_Intensity, 1.75);
        mem[sky_off + rf::USkyLightComponent_LightColor..sky_off + rf::USkyLightComponent_LightColor + 4]
            .copy_from_slice(&[255, 210, 180, 255]);
        put_u8(&mut mem, sky_off + rf::USkyLightComponent_bLowerHemisphereIsBlack, 1);

        put_u64(&mut mem, fog_off + rf::UObjectBase_Class, cls_fog);
        put_u32(&mut mem, fog_off + rf::USceneComponent_bVisible, rf::USceneComponent_bVisible_MASK);
        put_f32(&mut mem, fog_off + rf::UExponentialHeightFogComponent_Priority, 2.0);
        put_f32(&mut mem, fog_off + rf::UExponentialHeightFogComponent_FogDensity, 0.025);
        put_f32(&mut mem, fog_off + rf::UExponentialHeightFogComponent_FogHeightFalloff, 0.22);
        put_f32(&mut mem, fog_off + rf::UExponentialHeightFogComponent_FogMaxOpacity, 0.85);
        put_f32(&mut mem, fog_off + rf::UExponentialHeightFogComponent_StartDistance, 300.0);
        put_f32(
            &mut mem,
            fog_off + rf::UExponentialHeightFogComponent_FogInscatteringColor + rf::FLinearColor_R,
            0.42,
        );
        put_f32(
            &mut mem,
            fog_off + rf::UExponentialHeightFogComponent_FogInscatteringColor + rf::FLinearColor_G,
            0.64,
        );
        put_f32(
            &mut mem,
            fog_off + rf::UExponentialHeightFogComponent_FogInscatteringColor + rf::FLinearColor_B,
            0.91,
        );
        put_f32(
            &mut mem,
            fog_off + rf::UExponentialHeightFogComponent_FogInscatteringColor + rf::FLinearColor_A,
            1.0,
        );

        let land_off = 0xB000;
        put_u64(&mut mem, actor_offs[4] + rf::AActor_RootComponent, BASE + land_off as u64);
        put_u64(&mut mem, land_off + rf::UObjectBase_Class, cls_land);
        put_ue45_transform(
            &mut mem,
            land_off + rf::USceneComponent_ComponentToWorld,
            [0.0, 0.0, 0.0, 1.0],
            [-80000.0, -80000.0, 0.0],
            [100.0, 100.0, 100.0],
        );
        put_i32(&mut mem, land_off + rf::ULandscapeComponent_SectionBaseX, 126);
        put_i32(&mut mem, land_off + rf::ULandscapeComponent_SectionBaseY, 252);
        put_i32(&mut mem, land_off + rf::ULandscapeComponent_ComponentSizeQuads, 126);
        put_i32(&mut mem, land_off + rf::ULandscapeComponent_SubsectionSizeQuads, 63);
        put_i32(&mut mem, land_off + rf::ULandscapeComponent_NumSubsections, 2);
        for (i, v) in [0.25f32, 0.25, 0.5, 0.0].iter().enumerate() {
            put_f32(&mut mem, land_off + rf::ULandscapeComponent_HeightmapScaleBias + i * 4, *v);
        }
        for (i, v) in [0.5f32, 0.5, 0.0, 0.25].iter().enumerate() {
            put_f32(&mut mem, land_off + rf::ULandscapeComponent_WeightmapScaleBias + i * 4, *v);
        }
        put_u64(&mut mem, land_off + rf::ULandscapeComponent_HeightmapTexture, BASE + 0x18800);

        let mut cache = AseLiveSceneCache::new(2);
        let reader = SliceMemory::new(BASE, &mem);

        let w1 = cache
            .extract_incremental(&reader, &classes, BASE + world_off as u64)
            .expect("frame 1");
        assert_eq!(w1.level_count, 1);
        assert_eq!(w1.time_seconds, 420.25);
        assert!(!cache.is_discovery_complete());

        cache
            .extract_incremental(&reader, &classes, BASE + world_off as u64)
            .expect("frame 2");
        assert!(!cache.is_discovery_complete());

        let w3 = cache
            .extract_incremental(&reader, &classes, BASE + world_off as u64)
            .expect("frame 3");
        assert!(cache.is_discovery_complete());
        assert_eq!(cache.discovery_passes, 3);
        assert_eq!(cache.statics.len(), 1);
        assert_eq!(cache.ism.len(), 1);
        assert_eq!(cache.skeletal.len(), 1);
        assert_eq!(cache.lights.len(), 2);
        assert_eq!(cache.landscapes.len(), 1);

        assert_eq!(cache.statics[0].transform.translation_xyz, [1250.5, -3400.25, 88.0]);
        assert_eq!(cache.statics[0].bounds_scale, 1.25);
        assert_eq!(cache.statics[0].visibility_id, 77);
        assert_eq!(cache.statics[0].visible, 1);
        assert_eq!(cache.ism[0].instance_count, 140);
        assert_eq!(cache.skeletal[0].bone_count, 64);
        assert_eq!(cache.skeletal[0].global_anim_rate_scale, 1.5);
        assert_eq!(cache.skeletal[0].vis_based_anim_tick_opt, 2);
        assert_eq!(cache.lights[0].attenuation_radius, 1200.0);
        assert_eq!(cache.lights[0].inner_cone_angle, 22.0);
        assert_eq!(cache.lights[0].outer_cone_angle, 44.0);
        assert_eq!(cache.lights[0].cast_shadows, 1);
        assert_eq!(cache.lights[1].light_source_angle, 0.53);
        assert_eq!(cache.landscapes[0].component_size_quads, 126);
        assert_eq!(cache.landscapes[0].heightmap_scale_bias, [0.25, 0.25, 0.5, 0.0]);
        assert_eq!(cache.landscapes[0].weightmap_scale_bias, [0.5, 0.5, 0.0, 0.25]);

        put_ue45_transform(
            &mut mem,
            skel_off + rf::USceneComponent_ComponentToWorld,
            [0.0, 0.0, 0.0, 1.0],
            [999.0, 888.0, 777.0],
            [2.0, 2.0, 2.0],
        );
        put_u32(
            &mut mem,
            sm_off + rf::UActorComponent_bRenderTransformDirty,
            rf::UActorComponent_bRenderTransformDirty_MASK,
        );
        put_ue45_transform(
            &mut mem,
            sm_off + rf::USceneComponent_ComponentToWorld,
            [0.0, 0.0, 0.0, 1.0],
            [2000.0, -4000.0, 100.0],
            [1.0, 1.0, 1.0],
        );
        let refreshes_before = cache.incremental_refreshes;
        let reader4 = SliceMemory::new(BASE, &mem);
        cache
            .extract_incremental(&reader4, &classes, BASE + world_off as u64)
            .expect("frame 4");
        assert_eq!(cache.discovery_passes, 3);
        assert_eq!(cache.incremental_refreshes, refreshes_before + 1);
        assert_eq!(cache.skeletal[0].transform.translation_xyz, [999.0, 888.0, 777.0]);
        assert_eq!(cache.statics[0].transform.translation_xyz, [2000.0, -4000.0, 100.0]);

        put_f32(&mut mem, dir_off + rf::UDirectionalLightComponent_Intensity, 7.5);
        put_f32(&mut mem, fog_off + rf::UExponentialHeightFogComponent_FogDensity, 0.045);
        let reader5 = SliceMemory::new(BASE, &mem);
        assert!(cache.refresh_component(&reader5, BASE + dir_off as u64));
        assert!(!cache.refresh_component(&reader5, BASE + 0x1FFF0));
        assert_eq!(cache.lights[1].intensity, 7.5);
        cache.refresh_scene_lighting(&reader5);

        let sub = cache.build_submission(w3, CameraSnapshot::default(), BASE, Some(-145.0));
        assert_eq!(sub.abi_version, HOST_ABI_VERSION);
        assert_eq!(sub.statics.len, 1);
        assert_eq!(sub.ism.len, 1);
        assert_eq!(sub.skeletal.len, 1);
        assert_eq!(sub.lights.len, 2);
        assert_eq!(sub.landscapes.len, 1);
        assert_eq!(sub.has_water_level, 1);

        let sl = sub.scene_lighting;
        assert!(sl.has_flag(SCENE_LIGHTING_HAS_SUN));
        assert!(sl.has_flag(SCENE_LIGHTING_HAS_SKY_LIGHT));
        assert!(sl.has_flag(SCENE_LIGHTING_HAS_HEIGHT_FOG));
        assert!(sl.has_flag(SCENE_LIGHTING_HAS_WATER_LEVEL));
        assert!((sl.sun_intensity - 7.5).abs() < 1e-4);
        assert!((sl.sun_source_angle_deg - 0.53).abs() < 1e-4);
        assert!(sl.sun_dir[2] > 0.65 && sl.sun_dir[2] < 0.75, "sun_dir={:?}", sl.sun_dir);
        assert!((sl.sky_intensity - 1.75).abs() < 1e-4);
        assert_eq!(sl.sky_lower_hemisphere_color, [0.0, 0.0, 0.0]);
        assert!((sl.fog_density - 0.045).abs() < 1e-5);
        assert!((sl.fog_height_falloff - 0.22).abs() < 1e-5);
        assert!((sl.fog_max_opacity - 0.85).abs() < 1e-5);
        assert!((sl.fog_start_distance - 300.0).abs() < 1e-3);
        assert!((sl.fog_color[0] - 0.42).abs() < 1e-5);
        assert!((sl.fog_color[1] - 0.64).abs() < 1e-5);
        assert!((sl.fog_color[2] - 0.91).abs() < 1e-5);
        assert!((sl.water_level_z - (-145.0)).abs() < 1e-3);
    }

    #[test]
    fn camera_static_mesh_and_texture_extract_from_pdb_offsets() {
        const BASE: u64 = 0x0000_0002_0000_0000;
        let mut mem = vec![0u8; 0x10000];

        let fam_off = 0x0100;
        let view_ptr_arr = 0x0300;
        let view_off = 0x1000;
        let scene_ptr = BASE + 0x0080;
        put_u64(&mut mem, fam_off + rf::FSceneViewFamily_Scene, scene_ptr);
        put_tarray(&mut mem, fam_off + rf::FSceneViewFamily_Views, BASE + view_ptr_arr as u64, 1, 1);
        put_u64(&mut mem, view_ptr_arr, BASE + view_off as u64);

        let vm_off = view_off + rf::FSceneView_ViewMatrices;
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ViewOrigin, 1024.0);
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ViewOrigin + 4, -2048.0);
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ViewOrigin + 8, 512.5);
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ProjMatrix + rf::FMatrix_M, 1.2);
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ProjMatrix + rf::FMatrix_M + 5 * 4, 2.13);
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ViewMatrix + rf::FMatrix_M, 1.0);
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ViewMatrix + rf::FMatrix_M + 5 * 4, 1.0);
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ViewMatrix + rf::FMatrix_M + 10 * 4, 1.0);
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ViewMatrix + rf::FMatrix_M + 15 * 4, 1.0);

        let mesh_off = 0x3000;
        let rd_off = 0x3400;
        let lod_ptr_arr = 0x3600;
        let lod0_off = 0x4000;
        put_u64(&mut mem, mesh_off + rf::UStaticMesh_RenderData, BASE + rd_off as u64);
        put_tarray(&mut mem, mesh_off + rf::UStaticMesh_Materials, BASE + 0x3800, 3, 3);
        put_tarray(&mut mem, rd_off + rf::FStaticMeshRenderData_LODResources, BASE + lod_ptr_arr as u64, 1, 1);
        put_u64(&mut mem, lod_ptr_arr, BASE + lod0_off as u64);

        let pos_vb = lod0_off + rf::FStaticMeshLODResources_PositionVertexBuffer;
        put_u64(&mut mem, pos_vb + rf::FPositionVertexBuffer_Data, BASE + 0x9000);
        put_u32(&mut mem, pos_vb + rf::FPositionVertexBuffer_Stride, rs::FPositionVertex as u32);
        put_u32(&mut mem, pos_vb + rf::FPositionVertexBuffer_NumVertices, 4096);

        let sm_vb = lod0_off + rf::FStaticMeshLODResources_VertexBuffer;
        put_u64(&mut mem, sm_vb + rf::FStaticMeshVertexBuffer_Data, BASE + 0xA000);
        put_u32(&mut mem, sm_vb + rf::FStaticMeshVertexBuffer_Stride, 20);
        put_u32(&mut mem, sm_vb + rf::FStaticMeshVertexBuffer_NumVertices, 4096);
        put_u32(&mut mem, sm_vb + rf::FStaticMeshVertexBuffer_NumTexCoords, 2);
        put_u8(&mut mem, sm_vb + rf::FStaticMeshVertexBuffer_bUseFullPrecisionUVs, 1);

        let ib = lod0_off + rf::FStaticMeshLODResources_IndexBuffer;
        put_tarray(
            &mut mem,
            ib + rf::FRawStaticIndexBuffer_IndexStorage + rs::FResourceArrayInterface,
            BASE + 0xB000,
            24576,
            24576,
        );
        put_u8(&mut mem, ib + rf::FRawStaticIndexBuffer_b32Bit, 1);
        put_tarray(&mut mem, lod0_off + rf::FStaticMeshLODResources_Sections, BASE + 0xC000, 2, 2);

        let tex_off = 0x5000;
        let plat_off = 0x5400;
        let mip_ptr_arr = 0x5500;
        let mip0_off = 0x5600;
        put_u32(&mut mem, tex_off + rf::UTexture_SRGB, rf::UTexture_SRGB_MASK);
        put_u64(&mut mem, tex_off + rf::UTexture2D_PlatformData, BASE + plat_off as u64);
        put_i32(&mut mem, plat_off + rf::FTexturePlatformData_SizeX, 1024);
        put_i32(&mut mem, plat_off + rf::FTexturePlatformData_SizeY, 1024);
        put_i32(&mut mem, plat_off + rf::FTexturePlatformData_PixelFormat, 6);
        put_tarray(&mut mem, plat_off + rf::FTexturePlatformData_Mips, BASE + mip_ptr_arr as u64, 1, 1);
        put_u64(&mut mem, mip_ptr_arr, BASE + mip0_off as u64);
        put_i32(&mut mem, mip0_off + rf::FTexture2DMipMap_SizeX, 1024);
        put_i32(&mut mem, mip0_off + rf::FTexture2DMipMap_SizeY, 1024);
        put_u64(&mut mem, mip0_off + rf::FTexture2DMipMap_BulkData + rf::FUntypedBulkData_BulkData, BASE + 0xD000);
        put_i32(&mut mem, mip0_off + rf::FTexture2DMipMap_BulkData + rf::FUntypedBulkData_ElementCount, 524_288);

        let reader = SliceMemory::new(BASE, &mem);
        let ex = AseSceneExtractor::new(&reader);

        let cam = ex
            .read_camera_from_view_family(BASE + fam_off as u64, scene_ptr)
            .expect("valid camera");
        assert_eq!(cam.origin, [1024.0, -2048.0, 512.5]);
        assert!((cam.projection[0] - 1.2).abs() < 1e-5);
        assert!((cam.projection[5] - 2.13).abs() < 1e-5);
        assert_eq!(cam.view[15], 1.0);
        assert!(ex.read_camera_from_view_family(BASE + fam_off as u64, scene_ptr + 8).is_none());

        let lod0 = ex.read_static_mesh_lod0(BASE + mesh_off as u64).expect("valid lod0");
        assert_eq!(lod0.position_num_vertices, 4096);
        assert_eq!(lod0.position_stride, 12);
        assert_eq!(lod0.num_tex_coords, 2);
        assert!(lod0.full_precision_uvs);
        assert_eq!(lod0.index_byte_len, 24576);
        assert!(lod0.index_is_32bit);
        assert_eq!(lod0.section_count, 2);
        assert_eq!(lod0.material_count, 3);

        let tex = ex.read_texture2d_desc(BASE + tex_off as u64).expect("valid tex");
        assert_eq!((tex.size_x, tex.size_y, tex.mip_count), (1024, 1024, 1));
        assert_eq!(tex.mip0_bulk_data_ptr, BASE + 0xD000);
        assert_eq!(tex.mip0_element_count, 524_288);
        assert!(tex.srgb);
    }
}

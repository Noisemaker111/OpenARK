//! Guarded memory reader and PDB-driven UE 4.5 scene extraction & incremental cache.
//!
//! Every UE 4.5 class size, field offset, bitfield mask, and `StaticClass()` RVA is read from
//! `crate::renderer_bridge` (generated at build time from `ShooterGame.pdb`).

use core::ffi::c_void;
use std::collections::{HashMap, HashSet};

use crate::renderer_bridge::{field as rf, rva as rr, size as rs};

use super::abi::{
    ASE_MAT_HAS_BASE_COLOR_TINT, ASE_MAT_HAS_EMISSIVE_COLOR, ASE_MAT_HAS_EMISSIVE_INTENSITY,
    ASE_MAT_HAS_METALLIC_SCALAR, ASE_MAT_HAS_NORMAL_STRENGTH, ASE_MAT_HAS_ROUGHNESS_SCALAR,
    ASE_MAT_HAS_SUBSURFACE_COLOR, ASE_MAT_IS_INSTANCE, ASE_MAT_OVERRIDES_BASE_PROPERTIES,
    ASE_PARITY_MAGIC, ASE_PARITY_VERSION, ASE_SKEL_BONE_SRC_CACHED_SPACE_BASES,
    ASE_SKEL_BONE_SRC_GPU_SKIN_REF_TO_LOCAL, ASE_SKEL_BONE_SRC_MASTER_POSE,
    ASE_SKEL_BONE_SRC_NONE, ASE_SKEL_BONE_SRC_SPACE_BASES, AseBoneMatrixPod,
    AseLandscapeLayerPod, AseLandscapeSurfacePod, AseMaterialPbrPod, AseSkeletalLod0Pod,
    AseSkeletalSkinningPod, AseTextureMipPod, CameraSnapshot, HOST_ABI_VERSION,
    InstancedStaticMeshBatchPod, LandscapeTilePod, LightPod, LiveSceneLightingPod,
    LiveWorldParitySubmission, LiveWorldSubmission, SCENE_LIGHTING_HAS_HEIGHT_FOG,
    SCENE_LIGHTING_HAS_SKY_LIGHT, SCENE_LIGHTING_HAS_SUN, SCENE_LIGHTING_HAS_WATER_LEVEL,
    SKEL_FLAG_ONLY_OWNER_SEE, SKEL_FLAG_OWNER_NO_SEE, SkeletalMeshPod, StaticMeshInstancePod,
    TArrayHeader, TransformPod, WorldSnapshotHeader,
};

/// Maximum bytes copied for any single resident `UTexture2D` mip snapshot (`4 MiB`).
pub const MAX_RESIDENT_MIP_BYTES: usize = 4 * 1024 * 1024;
/// Total byte budget across all resident texture mips retained in `AseLiveSceneCache` (`64 MiB`).
pub const MAX_TOTAL_TEXTURE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum bones extracted per skeletal mesh component.
pub const MAX_BONES_PER_SKELETON: usize = 512;
/// UE 4.5 `FName` chunk size (`TStaticIndirectArrayThreadSafeRead<FNameEntry, 4194304, 16384>`).
const FNAME_ELEMENTS_PER_CHUNK: usize = 16_384;
const FNAME_MAX_CHUNKS: usize = 256;
/// UE 4.5 `FChunkedFixedUObjectArray` chunk size (`65536`, verified in `FWeakObjectPtr::Get`).
const UOBJECT_ELEMENTS_PER_CHUNK: usize = 65_536;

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
    fn read_u16(&self, addr: u64) -> Option<u16> {
        let mut b = [0u8; 2];
        self.read_bytes(addr, &mut b).then(|| u16::from_le_bytes(b))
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

type Affine3x4 = [[f32; 4]; 3];

/// Converts a UE 4.5 single-precision `FTransform` (`Rotation` xyzw, `Translation` xyz, `Scale3D` xyz)
/// into a 3x4 column-vector affine matrix `[[f32; 4]; 3]` matching `ark_vk_renderer::live::LiveBoneMatrix`.
fn transform_to_affine3x4(rot_xyzw: [f32; 4], trans_xyz: [f32; 3], scale_xyz: [f32; 3]) -> Option<Affine3x4> {
    if !rot_xyzw
        .iter()
        .chain(&trans_xyz)
        .chain(&scale_xyz)
        .all(|v| v.is_finite())
    {
        return None;
    }
    let [qx, qy, qz, qw] = rot_xyzw;
    let qlen2 = qx * qx + qy * qy + qz * qz + qw * qw;
    let (x, y, z, w) = if qlen2 > 1e-12 {
        let inv = qlen2.sqrt().recip();
        (qx * inv, qy * inv, qz * inv, qw * inv)
    } else {
        (0.0, 0.0, 0.0, 1.0)
    };
    let xx = x * x;
    let yy = y * y;
    let zz = z * z;
    let xy = x * y;
    let xz = x * z;
    let yz = y * z;
    let wx = w * x;
    let wy = w * y;
    let wz = w * z;

    let [sx, sy, sz] = scale_xyz;
    let m = [
        [
            (1.0 - 2.0 * (yy + zz)) * sx,
            2.0 * (xy - wz) * sy,
            2.0 * (xz + wy) * sz,
            trans_xyz[0],
        ],
        [
            2.0 * (xy + wz) * sx,
            (1.0 - 2.0 * (xx + zz)) * sy,
            2.0 * (yz - wx) * sz,
            trans_xyz[1],
        ],
        [
            2.0 * (xz - wy) * sx,
            2.0 * (yz + wx) * sy,
            (1.0 - 2.0 * (xx + yy)) * sz,
            trans_xyz[2],
        ],
    ];
    m.iter().flatten().all(|v| v.is_finite()).then_some(m)
}

/// Multiplies two 3x4 column-vector affine matrices (`a * b`), matching `ark-renderer-host/src/live/skinning.rs`.
#[inline]
pub fn mul_affine3x4(a: Affine3x4, b: Affine3x4) -> Affine3x4 {
    [
        [
            a[0][0] * b[0][0] + a[0][1] * b[1][0] + a[0][2] * b[2][0],
            a[0][0] * b[0][1] + a[0][1] * b[1][1] + a[0][2] * b[2][1],
            a[0][0] * b[0][2] + a[0][1] * b[1][2] + a[0][2] * b[2][2],
            a[0][0] * b[0][3] + a[0][1] * b[1][3] + a[0][2] * b[2][3] + a[0][3],
        ],
        [
            a[1][0] * b[0][0] + a[1][1] * b[1][0] + a[1][2] * b[2][0],
            a[1][0] * b[0][1] + a[1][1] * b[1][1] + a[1][2] * b[2][1],
            a[1][0] * b[0][2] + a[1][1] * b[1][2] + a[1][2] * b[2][2],
            a[1][0] * b[0][3] + a[1][1] * b[1][3] + a[1][2] * b[2][3] + a[1][3],
        ],
        [
            a[2][0] * b[0][0] + a[2][1] * b[1][0] + a[2][2] * b[2][0],
            a[2][0] * b[0][1] + a[2][1] * b[1][1] + a[2][2] * b[2][1],
            a[2][0] * b[0][2] + a[2][1] * b[1][2] + a[2][2] * b[2][2],
            a[2][0] * b[0][3] + a[2][1] * b[1][3] + a[2][2] * b[2][3] + a[2][3],
        ],
    ]
}

/// FNV-1a 64-bit hash used for deterministic layer/parameter name hashing.
#[inline]
fn fnv1a_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in s.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

/// Estimates mip byte length for UE 4.5 `EPixelFormat` when reading `FTexture2DResource::MipData`
/// fallback (where `FUntypedBulkData::ElementCount` is absent).
fn estimate_ue45_mip_bytes(pixel_format: u32, width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    let blocks_x = w.div_ceil(4);
    let blocks_y = h.div_ceil(4);
    match pixel_format {
        2 | 13 | 14 | 15 | 16 | 18 | 28 | 29 | 37 | 38 => w.checked_mul(h)?.checked_mul(4), // BGRA8/RGBA8/R32F/G16R16/etc.
        3 | 27 => w.checked_mul(h),                                                         // PF_G8 / PF_A8
        4 | 21 | 22 | 24 | 32 | 33 | 36 | 40 => w.checked_mul(h)?.checked_mul(2),           // PF_G16 / PF_R16F / PF_R8G8
        5 | 39 => blocks_x.checked_mul(blocks_y)?.checked_mul(8),                           // PF_DXT1 / PF_BC4
        6 | 7 | 23 => blocks_x.checked_mul(blocks_y)?.checked_mul(16),                      // PF_DXT3 / PF_DXT5 / PF_BC5
        10 | 17 | 19 | 34 | 35 => w.checked_mul(h)?.checked_mul(8),                         // PF_FloatRGBA / PF_G32R32F
        1 | 48 => w.checked_mul(h)?.checked_mul(16),                                        // PF_A32B32G32R32F
        _ => None,
    }
}

/// Runtime UE 4.5 engine global addresses (`FName::GetNames()`, `GUObjectArray`) resolved via PDB RVAs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AseRuntimeGlobals {
    pub gnames_ptr: u64,
    pub guobject_array_ptr: u64,
}

impl AseRuntimeGlobals {
    /// Resolves live UE 4.5 `FName::GetNames()` and `GUObjectArray` addresses on the GameThread.
    ///
    /// # Safety
    /// Must be called on the GameThread inside `ShooterGame.exe` after `FName` initialization.
    pub unsafe fn resolve_live(exe_base: usize) -> Self {
        if exe_base == 0 {
            return Self::default();
        }
        let gnames_ptr = if rr::FName_GetNames != 0 {
            type GetNamesFn = unsafe extern "C" fn() -> *mut c_void;
            let f: GetNamesFn = unsafe { core::mem::transmute(exe_base + rr::FName_GetNames as usize) };
            unsafe { f() as u64 }
        } else {
            0
        };
        let guobject_array_ptr = if rr::GUObjectArray != 0 {
            (exe_base as u64).wrapping_add(rr::GUObjectArray as u64)
        } else {
            0
        };
        Self {
            gnames_ptr,
            guobject_array_ptr,
        }
    }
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
        let mut space_bases = self
            .reader
            .read_tarray_header(comp_ptr.checked_add(rf::USkinnedMeshComponent_SpaceBases as u64)?)?;
        let mut read_buffer_index = 0u32;
        if space_bases.num == 0 || space_bases.data == 0 {
            if let Some(cached) = self
                .reader
                .read_tarray_header(comp_ptr.checked_add(rf::USkeletalMeshComponent_CachedSpaceBases as u64)?)
            {
                if cached.num > 0 && cached.data != 0 {
                    space_bases = cached;
                    read_buffer_index = 1;
                }
            }
        }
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
        let owner_no_see = self
            .reader
            .read_bitfield_u32(
                comp_ptr,
                rf::UPrimitiveComponent_bOwnerNoSee,
                rf::UPrimitiveComponent_bOwnerNoSee_MASK,
            )
            .unwrap_or(false);
        let only_owner_see = self
            .reader
            .read_bitfield_u32(
                comp_ptr,
                rf::UPrimitiveComponent_bOnlyOwnerSee,
                rf::UPrimitiveComponent_bOnlyOwnerSee_MASK,
            )
            .unwrap_or(false);
        let mut vis_flags = 0u8;
        if owner_no_see {
            vis_flags |= SKEL_FLAG_OWNER_NO_SEE;
        }
        if only_owner_see {
            vis_flags |= SKEL_FLAG_ONLY_OWNER_SEE;
        }
        Some(SkeletalMeshPod {
            component_ptr: comp_ptr,
            skinned_asset_ptr,
            anim_instance_ptr,
            transform,
            bone_buffer_ptr: space_bases.data,
            bone_count: space_bases.num,
            read_buffer_index,
            global_anim_rate_scale,
            vis_based_anim_tick_opt,
            visible: u8::from(visible),
            hidden_in_game: u8::from(hidden_in_game),
            _pad: vis_flags,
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

    /// Reads an `FLinearColor` (`[R, G, B, A]`) using PDB-generated offsets.
    fn read_flinear_color_rgba(&self, addr: u64) -> Option<[f32; 4]> {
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
            f32_at(rf::FLinearColor_A),
        ];
        out.iter().all(|v| v.is_finite()).then_some(out)
    }

    /// Reads a UE 4.5 `FName` string from `TStaticIndirectArrayThreadSafeRead<FNameEntry,4194304,16384>`
    /// using strictly PDB-generated field offsets.
    pub fn read_fname(&self, gnames_ptr: u64, fname_addr: u64) -> Option<String> {
        if gnames_ptr == 0 || fname_addr == 0 {
            return None;
        }
        let comp_idx = self
            .reader
            .read_i32(fname_addr.checked_add(rf::FName_ComparisonIndex as u64)?)?;
        let number = self
            .reader
            .read_u32(fname_addr.checked_add(rf::FName_Number as u64)?)?;
        if comp_idx < 0 {
            return None;
        }
        let num_elems = self.reader.read_i32(
            gnames_ptr.checked_add(rf::TStaticIndirectArrayThreadSafeRead_FNameEntry_4194304_16384__NumElements as u64)?,
        )?;
        let num_chunks = self.reader.read_i32(
            gnames_ptr.checked_add(rf::TStaticIndirectArrayThreadSafeRead_FNameEntry_4194304_16384__NumChunks as u64)?,
        )?;
        if comp_idx >= num_elems || num_chunks <= 0 {
            return None;
        }
        let idx = comp_idx as usize;
        let chunk_idx = idx / FNAME_ELEMENTS_PER_CHUNK;
        let within = idx % FNAME_ELEMENTS_PER_CHUNK;
        if chunk_idx >= (num_chunks as usize).min(FNAME_MAX_CHUNKS) {
            return None;
        }
        let chunks_base = gnames_ptr
            .checked_add(rf::TStaticIndirectArrayThreadSafeRead_FNameEntry_4194304_16384__Chunks as u64)?;
        let chunk_ptr = self.reader.read_u64(chunks_base.checked_add((chunk_idx * 8) as u64)?)?;
        if chunk_ptr == 0 {
            return None;
        }
        let entry_ptr = self.reader.read_u64(chunk_ptr.checked_add((within * 8) as u64)?)?;
        if entry_ptr == 0 {
            return None;
        }
        let raw_index = self
            .reader
            .read_i32(entry_ptr.checked_add(rf::FNameEntry_Index as u64)?)?;
        let is_wide = (raw_index & 1) != 0;
        let mut s = if is_wide {
            let text_addr = entry_ptr.checked_add(rf::FNameEntry_WideName as u64)?;
            let mut u16s = Vec::with_capacity(64);
            for i in 0..256usize {
                let ch = self.reader.read_u16(text_addr.checked_add((i * 2) as u64)?)?;
                if ch == 0 {
                    break;
                }
                u16s.push(ch);
            }
            String::from_utf16_lossy(&u16s)
        } else {
            let text_addr = entry_ptr.checked_add(rf::FNameEntry_AnsiName as u64)?;
            let mut bytes = Vec::with_capacity(64);
            for i in 0..256usize {
                let b = self.reader.read_u8(text_addr.checked_add(i as u64)?)?;
                if b == 0 {
                    break;
                }
                bytes.push(b);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        };
        if s.is_empty() {
            return None;
        }
        if number > 0 {
            s.push('_');
            s.push_str(&(number - 1).to_string());
        }
        Some(s)
    }

    /// Reads `UObjectBase::Name` for any `UObject*` when `gnames_ptr != 0`.
    pub fn read_object_name(&self, gnames_ptr: u64, obj_ptr: u64) -> Option<String> {
        if obj_ptr == 0 {
            return None;
        }
        self.read_fname(gnames_ptr, obj_ptr.checked_add(rf::UObjectBase_Name as u64)?)
    }

    /// Resolves a UE 4.5 `FWeakObjectPtr` against `GUObjectArray.ObjObjects` purely via PDB offsets.
    pub fn resolve_weak_object(&self, guobject_array_ptr: u64, weak_addr: u64) -> Option<u64> {
        if guobject_array_ptr == 0 || weak_addr == 0 {
            return None;
        }
        let idx = self
            .reader
            .read_i32(weak_addr.checked_add(rf::FWeakObjectPtr_ObjectIndex as u64)?)?;
        let serial = self
            .reader
            .read_i32(weak_addr.checked_add(rf::FWeakObjectPtr_ObjectSerialNumber as u64)?)?;
        if idx < 0 || serial == 0 {
            return None;
        }
        let obj_arr = guobject_array_ptr.checked_add(rf::FUObjectArray_ObjObjects as u64)?;
        let num_elems = self
            .reader
            .read_i32(obj_arr.checked_add(rf::FChunkedFixedUObjectArray_NumElements as u64)?)?;
        let num_chunks = self
            .reader
            .read_i32(obj_arr.checked_add(rf::FChunkedFixedUObjectArray_NumChunks as u64)?)?;
        if idx >= num_elems || num_chunks <= 0 {
            return None;
        }
        let chunk_idx = (idx as usize) / UOBJECT_ELEMENTS_PER_CHUNK;
        let within = (idx as usize) % UOBJECT_ELEMENTS_PER_CHUNK;
        if chunk_idx >= num_chunks as usize {
            return None;
        }
        let chunks_ptr = self
            .reader
            .read_u64(obj_arr.checked_add(rf::FChunkedFixedUObjectArray_Objects as u64)?)?;
        if chunks_ptr == 0 {
            return None;
        }
        let chunk_ptr = self.reader.read_u64(chunks_ptr.checked_add((chunk_idx * 8) as u64)?)?;
        if chunk_ptr == 0 {
            return None;
        }
        let item_addr = chunk_ptr.checked_add((within * rs::FUObjectItem) as u64)?;
        let item_serial = self
            .reader
            .read_i32(item_addr.checked_add(rf::FUObjectItem_SerialNumber as u64)?)?;
        if item_serial != serial {
            return None;
        }
        let obj = self
            .reader
            .read_u64(item_addr.checked_add(rf::FUObjectItem_Object as u64)?)?;
        (obj != 0).then_some(obj)
    }

    /// Walks a UE 4.5 `UMaterialInstance` -> `Parent` -> root `UMaterial` chain and extracts
    /// full PBR parameter snapshots (`ScalarParameterValues`, `VectorParameterValues`,
    /// `TextureParameterValues`, `BasePropertyOverrides`, `UMaterial` shading/blend/two-sided,
    /// and `ExpressionTextureReferences`) purely via PDB-generated offsets.
    pub fn read_material_pbr(
        &self,
        classes: &AseComponentClasses,
        gnames_ptr: u64,
        mat_ptr: u64,
    ) -> Option<(AseMaterialPbrPod, Vec<u64>)> {
        if mat_ptr == 0 {
            return None;
        }
        let mut pod = AseMaterialPbrPod {
            material_ptr: mat_ptr,
            ..Default::default()
        };
        let mut visited = HashSet::new();
        let mut seen_scalars = HashSet::new();
        let mut seen_vectors = HashSet::new();
        let mut seen_textures = HashSet::new();
        let mut referenced_textures: Vec<u64> = Vec::new();
        let mut push_tex = |ptr: u64| {
            if ptr != 0 && !referenced_textures.contains(&ptr) {
                referenced_textures.push(ptr);
            }
        };

        let mut best_albedo: (i32, u64) = (i32::MIN, 0);
        let mut best_normal: (i32, u64) = (i32::MIN, 0);
        let mut best_orm: (i32, u64) = (i32::MIN, 0);
        let mut best_emissive: (i32, u64) = (i32::MIN, 0);
        let mut best_subsurface: (i32, u64) = (i32::MIN, 0);

        let mut override_blend: Option<u8> = None;
        let mut override_shading: Option<u8> = None;
        let mut override_two_sided: Option<u8> = None;
        let mut override_clip: Option<f32> = None;

        let mut cur = mat_ptr;
        for hop in 0..16 {
            if cur == 0 || !visited.insert(cur) {
                break;
            }
            let is_instance = if classes.material_instance != 0 {
                classes.is_subclass_of(self.reader, cur, classes.material_instance)
            } else if classes.material != 0 {
                !classes.is_subclass_of(self.reader, cur, classes.material)
            } else {
                false
            };

            if is_instance {
                if hop == 0 {
                    pod.param_flags |= ASE_MAT_IS_INSTANCE;
                }
                let parent = self
                    .reader
                    .read_u64(cur.checked_add(rf::UMaterialInstance_Parent as u64)?)
                    .unwrap_or(0);
                if hop == 0 {
                    pod.parent_material_ptr = parent;
                }

                // Child-wins base property overrides (`FMaterialInstanceBasePropertyOverrides`).
                let b_override = self
                    .reader
                    .read_u8(cur.checked_add(rf::UMaterialInstance_bOverrideBaseProperties as u64)?)
                    .unwrap_or(0)
                    != 0;
                if b_override {
                    pod.param_flags |= ASE_MAT_OVERRIDES_BASE_PROPERTIES;
                    let ov = cur.checked_add(rf::UMaterialInstance_BasePropertyOverrides as u64)?;
                    if override_blend.is_none()
                        && self
                            .reader
                            .read_u8(ov.checked_add(rf::FMaterialInstanceBasePropertyOverrides_bOverride_BlendMode as u64)?)
                            .unwrap_or(0)
                            != 0
                    {
                        override_blend = self
                            .reader
                            .read_u8(ov.checked_add(rf::FMaterialInstanceBasePropertyOverrides_BlendMode as u64)?);
                    }
                    if override_shading.is_none()
                        && self
                            .reader
                            .read_u8(ov.checked_add(rf::FMaterialInstanceBasePropertyOverrides_bOverride_ShadingModel as u64)?)
                            .unwrap_or(0)
                            != 0
                    {
                        override_shading = self
                            .reader
                            .read_u8(ov.checked_add(rf::FMaterialInstanceBasePropertyOverrides_ShadingModel as u64)?);
                    }
                    if override_two_sided.is_none()
                        && self
                            .reader
                            .read_u8(ov.checked_add(rf::FMaterialInstanceBasePropertyOverrides_bOverride_TwoSided as u64)?)
                            .unwrap_or(0)
                            != 0
                    {
                        override_two_sided = self
                            .reader
                            .read_bitfield_u32(
                                ov,
                                rf::FMaterialInstanceBasePropertyOverrides_TwoSided,
                                rf::FMaterialInstanceBasePropertyOverrides_TwoSided_MASK,
                            )
                            .map(u8::from);
                    }
                    if override_clip.is_none()
                        && self
                            .reader
                            .read_u8(ov.checked_add(rf::FMaterialInstanceBasePropertyOverrides_bOverride_OpacityMaskClipValue as u64)?)
                            .unwrap_or(0)
                            != 0
                    {
                        override_clip = self
                            .reader
                            .read_f32(ov.checked_add(rf::FMaterialInstanceBasePropertyOverrides_OpacityMaskClipValue as u64)?)
                            .filter(|v| v.is_finite());
                    }
                }

                // ScalarParameterValues (`TArray<FScalarParameterValue>`)
                if let Some(hdr) = self
                    .reader
                    .read_tarray_header(cur.checked_add(rf::UMaterialInstance_ScalarParameterValues as u64)?)
                {
                    let count = (hdr.num as usize).min(256);
                    for i in 0..count {
                        let Some(elem) = hdr.data.checked_add((i * rs::FScalarParameterValue) as u64) else {
                            break;
                        };
                        let Some(val) = self
                            .reader
                            .read_f32(elem.checked_add(rf::FScalarParameterValue_ParameterValue as u64)?)
                            .filter(|v| v.is_finite())
                        else {
                            continue;
                        };
                        let name_addr = elem.checked_add(rf::FScalarParameterValue_ParameterName as u64)?;
                        let pname = self
                            .read_fname(gnames_ptr, name_addr)
                            .unwrap_or_else(|| format!("scalar_{i}"));
                        let pkey = pname.to_ascii_lowercase();
                        if !seen_scalars.insert(pkey.clone()) {
                            continue;
                        }
                        pod.scalar_param_count = pod.scalar_param_count.saturating_add(1);
                        classify_scalar_param(&pkey, val, &mut pod);
                    }
                }

                // VectorParameterValues (`TArray<FVectorParameterValue>`)
                if let Some(hdr) = self
                    .reader
                    .read_tarray_header(cur.checked_add(rf::UMaterialInstance_VectorParameterValues as u64)?)
                {
                    let count = (hdr.num as usize).min(256);
                    for i in 0..count {
                        let Some(elem) = hdr.data.checked_add((i * rs::FVectorParameterValue) as u64) else {
                            break;
                        };
                        let Some(rgba) = self
                            .read_flinear_color_rgba(elem.checked_add(rf::FVectorParameterValue_ParameterValue as u64)?)
                        else {
                            continue;
                        };
                        let name_addr = elem.checked_add(rf::FVectorParameterValue_ParameterName as u64)?;
                        let pname = self
                            .read_fname(gnames_ptr, name_addr)
                            .unwrap_or_else(|| format!("vector_{i}"));
                        let pkey = pname.to_ascii_lowercase();
                        if !seen_vectors.insert(pkey.clone()) {
                            continue;
                        }
                        pod.vector_param_count = pod.vector_param_count.saturating_add(1);
                        classify_vector_param(&pkey, rgba, &mut pod);
                    }
                }

                // TextureParameterValues (`TArray<FTextureParameterValue>`)
                if let Some(hdr) = self
                    .reader
                    .read_tarray_header(cur.checked_add(rf::UMaterialInstance_TextureParameterValues as u64)?)
                {
                    let count = (hdr.num as usize).min(256);
                    for i in 0..count {
                        let Some(elem) = hdr.data.checked_add((i * rs::FTextureParameterValue) as u64) else {
                            break;
                        };
                        let Some(tex_ptr) = self
                            .reader
                            .read_u64(elem.checked_add(rf::FTextureParameterValue_ParameterValue as u64)?)
                        else {
                            continue;
                        };
                        if tex_ptr == 0 {
                            continue;
                        }
                        let name_addr = elem.checked_add(rf::FTextureParameterValue_ParameterName as u64)?;
                        let pname = self
                            .read_fname(gnames_ptr, name_addr)
                            .unwrap_or_else(|| format!("tex_{i}"));
                        let pkey = pname.to_ascii_lowercase();
                        if !seen_textures.insert(pkey.clone()) {
                            continue;
                        }
                        pod.texture_param_count = pod.texture_param_count.saturating_add(1);
                        push_tex(tex_ptr);
                        let tname = self
                            .read_object_name(gnames_ptr, tex_ptr)
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        let srgb = self
                            .reader
                            .read_bitfield_u32(tex_ptr, rf::UTexture2D_SRGB, rf::UTexture2D_SRGB_MASK);
                        let comp = self
                            .reader
                            .read_u8(tex_ptr.wrapping_add(rf::UTexture2D_CompressionSettings as u64))
                            .unwrap_or(0);
                        score_and_assign_texture_slots(
                            &pkey,
                            &tname,
                            tex_ptr,
                            comp,
                            srgb,
                            &mut best_albedo,
                            &mut best_normal,
                            &mut best_orm,
                            &mut best_emissive,
                            &mut best_subsurface,
                        );
                    }
                }

                cur = parent;
            } else {
                // Root `UMaterial` base properties + `ExpressionTextureReferences` fallback.
                pod.root_material_ptr = cur;
                if let Some(d) = self
                    .reader
                    .read_u8(cur.checked_add(rf::UMaterial_MaterialDomain as u64)?)
                {
                    pod.material_domain = d;
                }
                if let Some(bm) = self
                    .reader
                    .read_u8(cur.checked_add(rf::UMaterial_BlendMode as u64)?)
                {
                    pod.blend_mode = bm;
                }
                if let Some(sm) = self
                    .reader
                    .read_u8(cur.checked_add(rf::UMaterial_ShadingModel as u64)?)
                {
                    pod.shading_model = sm;
                }
                if let Some(clip) = self
                    .reader
                    .read_f32(cur.checked_add(rf::UMaterial_OpacityMaskClipValue as u64)?)
                    .filter(|v| v.is_finite())
                {
                    pod.opacity_mask_clip_value = clip;
                }
                if let Some(ts) = self.reader.read_bitfield_u32(
                    cur,
                    rf::UMaterial_TwoSided,
                    rf::UMaterial_TwoSided_MASK,
                ) {
                    pod.two_sided = u8::from(ts);
                }
                if let Some(expr_tex) = self
                    .reader
                    .read_tarray_header(cur.checked_add(rf::UMaterial_ExpressionTextureReferences as u64)?)
                {
                    for i in 0..(expr_tex.num as usize).min(64) {
                        let Some(addr) = expr_tex.data.checked_add((i * 8) as u64) else {
                            break;
                        };
                        let Some(tex_ptr) = self.reader.read_u64(addr) else {
                            continue;
                        };
                        if tex_ptr == 0 {
                            continue;
                        }
                        push_tex(tex_ptr);
                        let tname = self
                            .read_object_name(gnames_ptr, tex_ptr)
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        let srgb = self
                            .reader
                            .read_bitfield_u32(tex_ptr, rf::UTexture2D_SRGB, rf::UTexture2D_SRGB_MASK);
                        let comp = self
                            .reader
                            .read_u8(tex_ptr.wrapping_add(rf::UTexture2D_CompressionSettings as u64))
                            .unwrap_or(0);
                        score_and_assign_texture_slots(
                            "",
                            &tname,
                            tex_ptr,
                            comp,
                            srgb,
                            &mut best_albedo,
                            &mut best_normal,
                            &mut best_orm,
                            &mut best_emissive,
                            &mut best_subsurface,
                        );
                    }
                }
                break;
            }
        }

        if let Some(bm) = override_blend {
            pod.blend_mode = bm;
        }
        if let Some(sm) = override_shading {
            pod.shading_model = sm;
        }
        if let Some(ts) = override_two_sided {
            pod.two_sided = ts;
        }
        if let Some(clip) = override_clip {
            pod.opacity_mask_clip_value = clip;
        }

        if best_albedo.0 > 0 {
            pod.albedo_texture_ptr = best_albedo.1;
        } else if best_albedo.1 == 0 && !referenced_textures.is_empty() {
            // Fallback to first referenced texture if no FName table was available to score.
            if gnames_ptr == 0 {
                pod.albedo_texture_ptr = referenced_textures[0];
            }
        }
        if best_normal.0 > 0 {
            pod.normal_texture_ptr = best_normal.1;
        }
        if best_orm.0 > 0 {
            pod.orm_texture_ptr = best_orm.1;
        }
        if best_emissive.0 > 0 {
            pod.emissive_texture_ptr = best_emissive.1;
        }
        if best_subsurface.0 > 0 {
            pod.subsurface_texture_ptr = best_subsurface.1;
        }

        Some((pod, referenced_textures))
    }

    /// Reads the highest-resolution resident CPU mip of a UE 4.5 `UTexture2D*` via PDB offsets
    /// (`PlatformData -> Mips -> BulkData`, with `UTexture::Resource` `FTexture2DResource::MipData`
    /// fallback) into a bounded byte buffer.
    pub fn read_texture2d_resident_mip(
        &self,
        tex_ptr: u64,
        max_bytes: usize,
    ) -> Option<(AseTextureMipPod, Vec<u8>)> {
        if tex_ptr == 0 {
            return None;
        }
        let srgb = self
            .reader
            .read_bitfield_u32(tex_ptr, rf::UTexture2D_SRGB, rf::UTexture2D_SRGB_MASK)?;
        let compression_settings = self
            .reader
            .read_u8(tex_ptr.checked_add(rf::UTexture2D_CompressionSettings as u64)?)
            .unwrap_or(0);
        let filter = self
            .reader
            .read_u8(tex_ptr.checked_add(rf::UTexture2D_Filter as u64)?)
            .unwrap_or(0);
        let lod_group = self
            .reader
            .read_u8(tex_ptr.checked_add(rf::UTexture2D_LODGroup as u64)?)
            .unwrap_or(0);
        let resident_mips = self
            .reader
            .read_i32(tex_ptr.checked_add(rf::UTexture2D_ResidentMips as u64)?)
            .unwrap_or(0)
            .max(0) as u32;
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
        if size_x <= 0 || size_y <= 0 || size_x > 16384 || size_y > 16384 {
            return None;
        }
        let pixel_format = self
            .reader
            .read_i32(plat_ptr.checked_add(rf::FTexturePlatformData_PixelFormat as u64)?)?;
        if pixel_format < 0 {
            return None;
        }
        let mips = self
            .reader
            .read_tarray_header(plat_ptr.checked_add(rf::FTexturePlatformData_Mips as u64)?)?;
        let mip_scan = (mips.num as usize).min(16);

        let mut chosen: Option<(u32, u32, u32, u64, u32, Vec<u8>)> = None;
        if mips.data != 0 {
            for mip_idx in 0..mip_scan {
                let Some(mip_ptr_addr) = mips.data.checked_add((mip_idx * 8) as u64) else {
                    break;
                };
                let Some(mip_ptr) = self.reader.read_u64(mip_ptr_addr) else {
                    continue;
                };
                if mip_ptr == 0 {
                    continue;
                }
                let Some(mx) = self
                    .reader
                    .read_i32(mip_ptr.checked_add(rf::FTexture2DMipMap_SizeX as u64)?)
                    .filter(|&v| v > 0 && v <= 16384)
                else {
                    continue;
                };
                let Some(my) = self
                    .reader
                    .read_i32(mip_ptr.checked_add(rf::FTexture2DMipMap_SizeY as u64)?)
                    .filter(|&v| v > 0 && v <= 16384)
                else {
                    continue;
                };
                let bulk = mip_ptr.checked_add(rf::FTexture2DMipMap_BulkData as u64)?;
                let bulk_ptr = self
                    .reader
                    .read_u64(bulk.checked_add(rf::FUntypedBulkData_BulkData as u64)?)
                    .unwrap_or(0);
                let elem_count = self
                    .reader
                    .read_i32(bulk.checked_add(rf::FUntypedBulkData_ElementCount as u64)?)
                    .unwrap_or(0);
                let bulk_flags = self
                    .reader
                    .read_u32(bulk.checked_add(rf::FUntypedBulkData_BulkDataFlags as u64)?)
                    .unwrap_or(0);
                if bulk_ptr != 0 && elem_count > 0 && (elem_count as usize) <= max_bytes {
                    let mut bytes = vec![0u8; elem_count as usize];
                    if self.reader.read_bytes(bulk_ptr, &mut bytes) {
                        chosen = Some((mip_idx as u32, mx as u32, my as u32, bulk_ptr, bulk_flags, bytes));
                        break;
                    }
                }
            }
        }

        // Fallback: inspect `UTexture2D::Resource` (`FTexture2DResource::MipData[CurrentFirstMip]`).
        if chosen.is_none() {
            if let Some(res_ptr) = self
                .reader
                .read_u64(tex_ptr.checked_add(rf::UTexture2D_Resource as u64)?)
                .filter(|&p| p != 0)
            {
                let first_mip = self
                    .reader
                    .read_i32(res_ptr.checked_add(rf::FTexture2DResource_CurrentFirstMip as u64)?)
                    .unwrap_or(0);
                if (0..14).contains(&first_mip) {
                    let mip_data_slot = res_ptr
                        .checked_add(rf::FTexture2DResource_MipData as u64)?
                        .checked_add((first_mip as usize * 8) as u64)?;
                    if let Some(mip_ptr) = self.reader.read_u64(mip_data_slot).filter(|&p| p != 0) {
                        let mx = ((size_x as u32) >> (first_mip as u32)).max(1);
                        let my = ((size_y as u32) >> (first_mip as u32)).max(1);
                        if let Some(byte_len) =
                            estimate_ue45_mip_bytes(pixel_format as u32, mx, my).filter(|&n| n > 0 && n <= max_bytes)
                        {
                            let mut bytes = vec![0u8; byte_len];
                            if self.reader.read_bytes(mip_ptr, &mut bytes) {
                                chosen = Some((first_mip as u32, mx, my, mip_ptr, 0, bytes));
                            }
                        }
                    }
                }
            }
        }

        let (mip_index, mip_size_x, mip_size_y, mip_bulk_data_ptr, bulk_data_flags, bytes) =
            chosen.unwrap_or((0, size_x as u32, size_y as u32, 0, 0, Vec::new()));

        let pod = AseTextureMipPod {
            texture_ptr: tex_ptr,
            mip_bulk_data_ptr,
            byte_offset: 0,
            byte_len: bytes.len() as u32,
            size_x: size_x as u32,
            size_y: size_y as u32,
            mip_size_x,
            mip_size_y,
            pixel_format: pixel_format as u32,
            mip_index,
            mip_count: mips.num,
            resident_mips,
            bulk_data_flags,
            srgb: u8::from(srgb),
            compression_settings,
            filter,
            lod_group,
            _pad: 0,
        };
        Some((pod, bytes))
    }

    /// Reads full UE 4.5 landscape surface descriptors (`ULandscapeComponent` + owning
    /// `ALandscapeProxy` fallback + `WeightmapTextures` + `WeightmapLayerAllocations` +
    /// `ULandscapeLayerInfoObject`) purely via PDB offsets.
    pub fn read_landscape_surface(
        &self,
        classes: &AseComponentClasses,
        gnames_ptr: u64,
        comp_ptr: u64,
    ) -> Option<(AseLandscapeSurfacePod, Vec<AseLandscapeLayerPod>, Vec<u64>)> {
        if comp_ptr == 0 {
            return None;
        }
        let section_base_x = self
            .reader
            .read_i32(comp_ptr.checked_add(rf::ULandscapeComponent_SectionBaseX as u64)?)?;
        let section_base_y = self
            .reader
            .read_i32(comp_ptr.checked_add(rf::ULandscapeComponent_SectionBaseY as u64)?)?;
        let mut component_size_quads = self
            .reader
            .read_i32(comp_ptr.checked_add(rf::ULandscapeComponent_ComponentSizeQuads as u64)?)?;
        let mut subsection_size_quads = self
            .reader
            .read_i32(comp_ptr.checked_add(rf::ULandscapeComponent_SubsectionSizeQuads as u64)?)?;
        let mut num_subsections = self
            .reader
            .read_i32(comp_ptr.checked_add(rf::ULandscapeComponent_NumSubsections as u64)?)?;
        let forced_lod = self
            .reader
            .read_i32(comp_ptr.checked_add(rf::ULandscapeComponent_ForcedLOD as u64)?)
            .unwrap_or(-1);
        let weightmap_subsection_offset = self
            .reader
            .read_f32(comp_ptr.checked_add(rf::ULandscapeComponent_WeightmapSubsectionOffset as u64)?)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let heightmap_scale_bias = self
            .read_fvector4_as_f64(comp_ptr.checked_add(rf::ULandscapeComponent_HeightmapScaleBias as u64)?)?;
        let weightmap_scale_bias = self
            .read_fvector4_as_f64(comp_ptr.checked_add(rf::ULandscapeComponent_WeightmapScaleBias as u64)?)?;
        let heightmap_texture_ptr = self
            .reader
            .read_u64(comp_ptr.checked_add(rf::ULandscapeComponent_HeightmapTexture as u64)?)?;
        let xy_offsetmap_texture_ptr = self
            .reader
            .read_u64(comp_ptr.checked_add(rf::ULandscapeComponent_XYOffsetmapTexture as u64)?)
            .unwrap_or(0);
        let override_mat = self
            .reader
            .read_u64(comp_ptr.checked_add(rf::ULandscapeComponent_OverrideMaterial as u64)?)
            .unwrap_or(0);
        let mat_inst = self
            .reader
            .read_u64(comp_ptr.checked_add(rf::ULandscapeComponent_MaterialInstance as u64)?)
            .unwrap_or(0);

        // Resolve owning `ALandscapeProxy*` via `UObjectBase::Outer`.
        let outer = self
            .reader
            .read_u64(comp_ptr.checked_add(rf::UObjectBase_Outer as u64)?)
            .unwrap_or(0);
        let proxy_ptr = if outer != 0
            && (classes.landscape_proxy == 0
                || classes.is_subclass_of(self.reader, outer, classes.landscape_proxy))
        {
            outer
        } else {
            0
        };
        let mut proxy_mat = 0u64;
        if proxy_ptr != 0 {
            proxy_mat = self
                .reader
                .read_u64(proxy_ptr.checked_add(rf::ALandscapeProxy_LandscapeMaterial as u64)?)
                .unwrap_or(0);
            if component_size_quads <= 0 {
                component_size_quads = self
                    .reader
                    .read_i32(proxy_ptr.checked_add(rf::ALandscapeProxy_ComponentSizeQuads as u64)?)
                    .unwrap_or(0);
            }
            if subsection_size_quads <= 0 {
                subsection_size_quads = self
                    .reader
                    .read_i32(proxy_ptr.checked_add(rf::ALandscapeProxy_SubsectionSizeQuads as u64)?)
                    .unwrap_or(0);
            }
            if num_subsections <= 0 {
                num_subsections = self
                    .reader
                    .read_i32(proxy_ptr.checked_add(rf::ALandscapeProxy_NumSubsections as u64)?)
                    .unwrap_or(0);
            }
        }
        let material_ptr = if override_mat != 0 {
            override_mat
        } else if mat_inst != 0 {
            mat_inst
        } else {
            proxy_mat
        };

        let mut ref_textures = Vec::new();
        if heightmap_texture_ptr != 0 {
            ref_textures.push(heightmap_texture_ptr);
        }
        if xy_offsetmap_texture_ptr != 0 && !ref_textures.contains(&xy_offsetmap_texture_ptr) {
            ref_textures.push(xy_offsetmap_texture_ptr);
        }

        let mut weightmap_texture_ptrs = [0u64; 8];
        let mut weightmap_texture_count = 0u32;
        if let Some(wt_hdr) = self
            .reader
            .read_tarray_header(comp_ptr.checked_add(rf::ULandscapeComponent_WeightmapTextures as u64)?)
        {
            let cnt = (wt_hdr.num as usize).min(weightmap_texture_ptrs.len());
            for i in 0..cnt {
                let Some(addr) = wt_hdr.data.checked_add((i * 8) as u64) else {
                    break;
                };
                let ptr = self.reader.read_u64(addr).unwrap_or(0);
                weightmap_texture_ptrs[i] = ptr;
                if ptr != 0 && !ref_textures.contains(&ptr) {
                    ref_textures.push(ptr);
                }
            }
            weightmap_texture_count = cnt as u32;
        }

        let mut layers = Vec::new();
        if let Some(alloc_hdr) = self
            .reader
            .read_tarray_header(comp_ptr.checked_add(rf::ULandscapeComponent_WeightmapLayerAllocations as u64)?)
        {
            let cnt = (alloc_hdr.num as usize).min(16);
            for i in 0..cnt {
                let Some(elem) = alloc_hdr
                    .data
                    .checked_add((i * rs::FWeightmapLayerAllocationInfo) as u64)
                else {
                    break;
                };
                let layer_info_ptr = self
                    .reader
                    .read_u64(elem.checked_add(rf::FWeightmapLayerAllocationInfo_LayerInfo as u64)?)
                    .unwrap_or(0);
                let texture_index = self
                    .reader
                    .read_u8(elem.checked_add(rf::FWeightmapLayerAllocationInfo_WeightmapTextureIndex as u64)?)
                    .unwrap_or(0);
                let texture_channel = self
                    .reader
                    .read_u8(elem.checked_add(rf::FWeightmapLayerAllocationInfo_WeightmapTextureChannel as u64)?)
                    .unwrap_or(0);
                let weightmap_texture_ptr = weightmap_texture_ptrs
                    .get(texture_index as usize)
                    .copied()
                    .unwrap_or(0);
                let mut hardness = 0.5f32;
                let mut no_weight_blend = 0u8;
                let mut debug_color = [1.0f32; 4];
                let mut layer_name_hash = 0u64;
                if layer_info_ptr != 0 {
                    if let Some(name) = self.read_fname(
                        gnames_ptr,
                        layer_info_ptr.checked_add(rf::ULandscapeLayerInfoObject_LayerName as u64)?,
                    ) {
                        layer_name_hash = fnv1a_str(&name);
                    } else if let Some(ci) = self.reader.read_i32(
                        layer_info_ptr
                            .checked_add(rf::ULandscapeLayerInfoObject_LayerName as u64)?
                            .checked_add(rf::FName_ComparisonIndex as u64)?,
                    ) {
                        layer_name_hash = ci as u64;
                    }
                    hardness = self
                        .reader
                        .read_f32(layer_info_ptr.checked_add(rf::ULandscapeLayerInfoObject_Hardness as u64)?)
                        .filter(|v| v.is_finite())
                        .unwrap_or(0.5);
                    no_weight_blend = self
                        .reader
                        .read_bitfield_u32(
                            layer_info_ptr,
                            rf::ULandscapeLayerInfoObject_bNoWeightBlend,
                            rf::ULandscapeLayerInfoObject_bNoWeightBlend_MASK,
                        )
                        .map(u8::from)
                        .unwrap_or(0);
                    if let Some(c) = self.read_flinear_color_rgba(
                        layer_info_ptr.checked_add(rf::ULandscapeLayerInfoObject_LayerUsageDebugColor as u64)?,
                    ) {
                        debug_color = c;
                    }
                } else if let Some(name) = self.read_fname(
                    gnames_ptr,
                    elem.checked_add(rf::FWeightmapLayerAllocationInfo_LayerName_DEPRECATED as u64)?,
                ) {
                    layer_name_hash = fnv1a_str(&name);
                }
                layers.push(AseLandscapeLayerPod {
                    layer_info_ptr,
                    weightmap_texture_ptr,
                    layer_name_hash,
                    debug_color,
                    hardness,
                    texture_index,
                    texture_channel,
                    no_weight_blend,
                    _pad: 0,
                });
            }
        }

        let surface = AseLandscapeSurfacePod {
            component_ptr: comp_ptr,
            proxy_ptr,
            material_ptr,
            heightmap_texture_ptr,
            xy_offsetmap_texture_ptr,
            section_base_x,
            section_base_y,
            component_size_quads,
            subsection_size_quads,
            num_subsections,
            forced_lod,
            weightmap_subsection_offset,
            layer_offset: 0,
            layer_count: layers.len() as u32,
            weightmap_texture_count,
            weightmap_texture_ptrs,
            heightmap_scale_bias,
            weightmap_scale_bias,
        };
        Some((surface, layers, ref_textures))
    }

    /// Reads UE 4.5 `USkeletalMesh` -> `FSkeletalMeshResource` -> `FStaticLODModel` LOD0 vertex,
    /// skin-weight, index, section, chunk, `RefBasesInvMatrix`, and `Materials` descriptors purely
    /// via PDB-generated offsets.
    pub fn read_skeletal_mesh_lod0(
        &self,
        skel_mesh_ptr: u64,
    ) -> Option<(AseSkeletalLod0Pod, Vec<Affine3x4>, Vec<u64>)> {
        if skel_mesh_ptr == 0 {
            return None;
        }
        let resource_ptr = self.reader.read_u64(
            skel_mesh_ptr
                .checked_add(rf::USkeletalMesh_ImportedResource as u64)?
                .checked_add(rf::TSharedPtr_FSkeletalMeshResource_0__Object as u64)?,
        )?;
        if resource_ptr == 0 {
            return None;
        }
        let lod_models = self
            .reader
            .read_tarray_header(resource_ptr.checked_add(rf::FSkeletalMeshResource_LODModels as u64)?)?;
        if lod_models.num == 0 || lod_models.data == 0 {
            return None;
        }
        let lod0_ptr = self.reader.read_u64(lod_models.data)?;
        if lod0_ptr == 0 {
            return None;
        }

        let vb = lod0_ptr.checked_add(rf::FStaticLODModel_VertexBufferGPUSkin as u64)?;
        let vertex_data_ptr = self
            .reader
            .read_u64(vb.checked_add(rf::FSkeletalMeshVertexBuffer_Data as u64)?)
            .unwrap_or(0);
        let vertex_stride = self
            .reader
            .read_u32(vb.checked_add(rf::FSkeletalMeshVertexBuffer_Stride as u64)?)
            .unwrap_or(0);
        let num_vertices = self
            .reader
            .read_u32(vb.checked_add(rf::FSkeletalMeshVertexBuffer_NumVertices as u64)?)
            .or_else(|| {
                self.reader
                    .read_u32(lod0_ptr.checked_add(rf::FStaticLODModel_NumVertices as u64)?)
            })
            .unwrap_or(0);
        let num_tex_coords = self
            .reader
            .read_u32(vb.checked_add(rf::FSkeletalMeshVertexBuffer_NumTexCoords as u64)?)
            .or_else(|| {
                self.reader
                    .read_u32(lod0_ptr.checked_add(rf::FStaticLODModel_NumTexCoords as u64)?)
            })
            .unwrap_or(0);
        let extra_bone_influences = self
            .reader
            .read_u8(vb.checked_add(rf::FSkeletalMeshVertexBuffer_bExtraBoneInfluences as u64)?)
            .unwrap_or(0);
        let full_precision_uvs = self
            .reader
            .read_u8(vb.checked_add(rf::FSkeletalMeshVertexBuffer_bUseFullPrecisionUVs as u64)?)
            .unwrap_or(0);
        let needs_cpu_access = self
            .reader
            .read_u8(vb.checked_add(rf::FSkeletalMeshVertexBuffer_bNeedsCPUAccess as u64)?)
            .unwrap_or(0);
        let mesh_origin = self
            .read_fvector3_as_f64(vb.checked_add(rf::FSkeletalMeshVertexBuffer_MeshOrigin as u64)?)
            .map(|v| [v[0] as f32, v[1] as f32, v[2] as f32])
            .unwrap_or([0.0; 3]);
        let mesh_extension = self
            .read_fvector3_as_f64(vb.checked_add(rf::FSkeletalMeshVertexBuffer_MeshExtension as u64)?)
            .map(|v| [v[0] as f32, v[1] as f32, v[2] as f32])
            .unwrap_or([1.0; 3]);

        // Index buffer (`FMultiSizeIndexContainer` -> `FRawStaticIndexBuffer16or32<u16|u32>::Indices`)
        let msi = lod0_ptr.checked_add(rf::FStaticLODModel_MultiSizeIndexContainer as u64)?;
        let index_stride = u32::from(
            self.reader
                .read_u8(msi.checked_add(rf::FMultiSizeIndexContainer_DataTypeSize as u64)?)
                .unwrap_or(2),
        );
        let ib_ptr = self
            .reader
            .read_u64(msi.checked_add(rf::FMultiSizeIndexContainer_IndexBuffer as u64)?)
            .unwrap_or(0);
        let (index_data_ptr, index_count) = if ib_ptr != 0 && matches!(index_stride, 2 | 4) {
            let indices_off = if index_stride == 4 {
                rf::FRawStaticIndexBuffer16or32_unsigned_int__Indices
            } else {
                rf::FRawStaticIndexBuffer16or32_unsigned_short__Indices
            };
            let tarray_addr = ib_ptr
                .checked_add(indices_off as u64)?
                .checked_add(rs::FResourceArrayInterface as u64)?;
            self.reader
                .read_tarray_header(tarray_addr)
                .map(|h| (h.data, h.num))
                .unwrap_or((0, 0))
        } else {
            (0, 0)
        };

        let sections = self
            .reader
            .read_tarray_header(lod0_ptr.checked_add(rf::FStaticLODModel_Sections as u64)?)
            .unwrap_or_default();
        let chunks = self
            .reader
            .read_tarray_header(lod0_ptr.checked_add(rf::FStaticLODModel_Chunks as u64)?)
            .unwrap_or_default();
        let active_bones = self
            .reader
            .read_tarray_header(lod0_ptr.checked_add(rf::FStaticLODModel_ActiveBoneIndices as u64)?)
            .unwrap_or_default();

        let mut max_bone_influences = if extra_bone_influences != 0 { 8u32 } else { 4u32 };
        if chunks.num > 0 && chunks.data != 0 {
            for i in 0..(chunks.num as usize).min(64) {
                let Some(c_addr) = chunks.data.checked_add((i * rs::FSkelMeshChunk) as u64) else {
                    break;
                };
                if let Some(mbi) = self
                    .reader
                    .read_i32(c_addr.checked_add(rf::FSkelMeshChunk_MaxBoneInfluences as u64)?)
                    .filter(|&v| (1..=8).contains(&v))
                {
                    max_bone_influences = max_bone_influences.max(mbi as u32);
                }
            }
        }

        let ref_bone_count = self
            .reader
            .read_tarray_header(
                skel_mesh_ptr
                    .checked_add(rf::USkeletalMesh_RefSkeleton as u64)?
                    .checked_add(rf::FReferenceSkeleton_RefBoneInfo as u64)?,
            )
            .map(|h| h.num)
            .unwrap_or(0);

        // `USkeletalMesh::RefBasesInvMatrix` (`TArray<FMatrix>`, transposed to 3x4 column-vector affine).
        let mut inv_binds = Vec::new();
        if let Some(inv_hdr) = self
            .reader
            .read_tarray_header(skel_mesh_ptr.checked_add(rf::USkeletalMesh_RefBasesInvMatrix as u64)?)
        {
            let count = (inv_hdr.num as usize).min(MAX_BONES_PER_SKELETON);
            inv_binds.reserve(count);
            for i in 0..count {
                let Some(m_addr) = inv_hdr.data.checked_add((i * rs::FMatrix) as u64) else {
                    break;
                };
                if let Some(m) = self.read_fmatrix_as_affine3x4(m_addr) {
                    inv_binds.push(m);
                } else {
                    inv_binds.push(AseBoneMatrixPod::IDENTITY.rows);
                }
            }
        }

        // `USkeletalMesh::Materials` (`TArray<FSkeletalMaterial>`).
        let mut mat_ptrs = Vec::new();
        if let Some(mat_hdr) = self
            .reader
            .read_tarray_header(skel_mesh_ptr.checked_add(rf::USkeletalMesh_Materials as u64)?)
        {
            let count = (mat_hdr.num as usize).min(64);
            for i in 0..count {
                let Some(elem) = mat_hdr.data.checked_add((i * rs::FSkeletalMaterial) as u64) else {
                    break;
                };
                if let Some(mp) = self
                    .reader
                    .read_u64(elem.checked_add(rf::FSkeletalMaterial_MaterialInterface as u64)?)
                    .filter(|&p| p != 0)
                {
                    mat_ptrs.push(mp);
                }
            }
        }

        let pod = AseSkeletalLod0Pod {
            skeletal_mesh_ptr: skel_mesh_ptr,
            resource_ptr,
            lod0_ptr,
            vertex_data_ptr,
            index_data_ptr,
            vertex_stride,
            num_vertices,
            num_tex_coords,
            index_count,
            index_stride,
            section_count: sections.num,
            chunk_count: chunks.num,
            ref_bone_count,
            inv_bind_count: inv_binds.len() as u32,
            material_count: mat_ptrs.len() as u32,
            active_bone_count: active_bones.num,
            max_bone_influences,
            extra_bone_influences,
            full_precision_uvs,
            needs_cpu_access,
            _pad: 0,
            mesh_origin,
            mesh_extension,
            _pad2: 0,
        };
        Some((pod, inv_binds, mat_ptrs))
    }

    /// Reads a UE 4.5 row-vector `FMatrix` (64 B) and transposes it into a column-vector 3x4 affine.
    fn read_fmatrix_as_affine3x4(&self, addr: u64) -> Option<Affine3x4> {
        let mut buf = [0u8; rs::FMatrix];
        if !self.reader.read_bytes(addr.checked_add(rf::FMatrix_M as u64)?, &mut buf) {
            return None;
        }
        let f = |idx: usize| -> f32 {
            let o = idx * 4;
            f32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]])
        };
        let m = [
            [f(0), f(4), f(8), f(12)],
            [f(1), f(5), f(9), f(13)],
            [f(2), f(6), f(10), f(14)],
        ];
        m.iter().flatten().all(|v| v.is_finite()).then_some(m)
    }

    /// Reads a UE 4.5 48-byte `FTransform` directly into a 3x4 column-vector affine matrix.
    fn read_ftransform_as_affine3x4(&self, addr: u64) -> Option<Affine3x4> {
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
        transform_to_affine3x4(rot, trans, scale)
    }

    /// Extracts live animated skeletal skinning matrices (`skin[b] = ComponentSpace[b] * RefBasesInvMatrix[b]`)
    /// for a `USkeletalMeshComponent*` using PDB-generated offsets with automatic fallback across:
    /// `SpaceBases` -> `CachedSpaceBases` -> `MasterPoseComponent` (+ `MasterBoneMap`) ->
    /// `MeshObject->DynamicData->ReferenceToLocal`.
    pub fn extract_skeletal_skinning(
        &self,
        guobject_array_ptr: u64,
        skel_pod: &mut SkeletalMeshPod,
        inv_binds: &[Affine3x4],
        out_bones: &mut Vec<AseBoneMatrixPod>,
    ) -> AseSkeletalSkinningPod {
        let comp_ptr = skel_pod.component_ptr;
        let bone_matrix_offset = out_bones.len() as u32;
        let mut master_pose_component_ptr = 0u64;
        let mut source_kind = ASE_SKEL_BONE_SRC_NONE;

        let mut emit_from_transforms = |buf_ptr: u64, count: u32, map: Option<&[i32]>, src: u8| -> u32 {
            let n_src = (count as usize).min(MAX_BONES_PER_SKELETON);
            let n_out = if !inv_binds.is_empty() {
                if map.is_some() {
                    inv_binds.len().min(MAX_BONES_PER_SKELETON)
                } else {
                    n_src.min(inv_binds.len())
                }
            } else if let Some(m) = map {
                m.len().min(MAX_BONES_PER_SKELETON)
            } else {
                n_src
            };
            if n_out == 0 || buf_ptr == 0 {
                return 0;
            }
            out_bones.reserve(n_out);
            for b in 0..n_out {
                let src_idx = match map {
                    Some(m) => {
                        let mapped = m.get(b).copied().unwrap_or(-1);
                        if mapped < 0 || (mapped as usize) >= n_src {
                            out_bones.push(AseBoneMatrixPod::IDENTITY);
                            continue;
                        }
                        mapped as usize
                    }
                    None => b,
                };
                let Some(t_addr) = buf_ptr.checked_add((src_idx * rs::FTransform) as u64) else {
                    out_bones.push(AseBoneMatrixPod::IDENTITY);
                    continue;
                };
                let Some(comp) = self.read_ftransform_as_affine3x4(t_addr) else {
                    out_bones.push(AseBoneMatrixPod::IDENTITY);
                    continue;
                };
                let skin = if let Some(&inv) = inv_binds.get(b) {
                    mul_affine3x4(comp, inv)
                } else {
                    comp
                };
                if skin.iter().flatten().all(|v| v.is_finite()) {
                    out_bones.push(AseBoneMatrixPod { rows: skin });
                } else {
                    out_bones.push(AseBoneMatrixPod::IDENTITY);
                }
            }
            source_kind = src;
            n_out as u32
        };

        let mut emitted = 0u32;
        if skel_pod.bone_buffer_ptr != 0 && skel_pod.bone_count > 0 {
            let src = if skel_pod.read_buffer_index == 0 {
                ASE_SKEL_BONE_SRC_SPACE_BASES
            } else {
                ASE_SKEL_BONE_SRC_CACHED_SPACE_BASES
            };
            emitted = emit_from_transforms(skel_pod.bone_buffer_ptr, skel_pod.bone_count, None, src);
        }

        // Fallback 3: `MasterPoseComponent` (+ `MasterBoneMap`) for attached armor / 1P arms.
        if emitted == 0 && comp_ptr != 0 {
            if let Some(master_addr) = comp_ptr.checked_add(rf::USkinnedMeshComponent_MasterPoseComponent as u64) {
                if let Some(master_ptr) = self.resolve_weak_object(guobject_array_ptr, master_addr) {
                    master_pose_component_ptr = master_ptr;
                    let mut m_hdr = master_ptr
                        .checked_add(rf::USkinnedMeshComponent_SpaceBases as u64)
                        .and_then(|a| self.reader.read_tarray_header(a))
                        .unwrap_or_default();
                    if m_hdr.num == 0 || m_hdr.data == 0 {
                        if let Some(cached) = master_ptr
                            .checked_add(rf::USkeletalMeshComponent_CachedSpaceBases as u64)
                            .and_then(|a| self.reader.read_tarray_header(a))
                        {
                            if cached.num > 0 && cached.data != 0 {
                                m_hdr = cached;
                            }
                        }
                    }
                    if m_hdr.num > 0 && m_hdr.data != 0 {
                        let mut bone_map = Vec::new();
                        if let Some(bm_hdr) = comp_ptr
                            .checked_add(rf::USkinnedMeshComponent_MasterBoneMap as u64)
                            .and_then(|a| self.reader.read_tarray_header(a))
                        {
                            let cnt = (bm_hdr.num as usize).min(MAX_BONES_PER_SKELETON);
                            bone_map.reserve(cnt);
                            for i in 0..cnt {
                                if let Some(v) = bm_hdr
                                    .data
                                    .checked_add((i * 4) as u64)
                                    .and_then(|a| self.reader.read_i32(a))
                                {
                                    bone_map.push(v);
                                }
                            }
                        }
                        let map_ref = (!bone_map.is_empty()).then_some(bone_map.as_slice());
                        emitted = emit_from_transforms(
                            m_hdr.data,
                            m_hdr.num,
                            map_ref,
                            ASE_SKEL_BONE_SRC_MASTER_POSE,
                        );
                        if emitted > 0 {
                            skel_pod.bone_buffer_ptr = m_hdr.data;
                            skel_pod.bone_count = m_hdr.num;
                            skel_pod.read_buffer_index = 2;
                        }
                    }
                }
            }
        }

        // Fallback 4: `MeshObject` (`FSkeletalMeshObjectGPUSkin::DynamicData` -> `ReferenceToLocal`).
        if emitted == 0 && comp_ptr != 0 {
            if let Some(mesh_obj) = comp_ptr
                .checked_add(rf::USkinnedMeshComponent_MeshObject as u64)
                .and_then(|a| self.reader.read_u64(a))
                .filter(|&p| p != 0)
            {
                if let Some(dyn_data) = mesh_obj
                    .checked_add(rf::FSkeletalMeshObjectGPUSkin_DynamicData as u64)
                    .and_then(|a| self.reader.read_u64(a))
                    .filter(|&p| p != 0)
                {
                    if let Some(r2l) = dyn_data
                        .checked_add(rf::FDynamicSkelMeshObjectDataGPUSkin_ReferenceToLocal as u64)
                        .and_then(|a| self.reader.read_tarray_header(a))
                    {
                        let n = (r2l.num as usize).min(MAX_BONES_PER_SKELETON);
                        if n > 0 && r2l.data != 0 {
                            out_bones.reserve(n);
                            for i in 0..n {
                                let m = r2l
                                    .data
                                    .checked_add((i * rs::FMatrix) as u64)
                                    .and_then(|a| self.read_fmatrix_as_affine3x4(a))
                                    .unwrap_or(AseBoneMatrixPod::IDENTITY.rows);
                                out_bones.push(AseBoneMatrixPod { rows: m });
                            }
                            emitted = n as u32;
                            source_kind = ASE_SKEL_BONE_SRC_GPU_SKIN_REF_TO_LOCAL;
                        }
                    }
                }
            }
        }

        AseSkeletalSkinningPod {
            component_ptr: comp_ptr,
            skeletal_mesh_ptr: skel_pod.skinned_asset_ptr,
            master_pose_component_ptr,
            bone_matrix_offset,
            bone_matrix_count: emitted,
            source_kind,
            has_inv_bind_matrices: u8::from(!inv_binds.is_empty()),
            visible: skel_pod.visible,
            hidden_in_game: skel_pod.hidden_in_game,
            _pad: 0,
        }
    }

    /// Reads `UMeshComponent::Materials` override array (`TArray<UMaterialInterface*>`).
    pub fn read_mesh_component_materials(&self, comp_ptr: u64) -> Vec<u64> {
        let mut out = Vec::new();
        let Some(addr) = comp_ptr.checked_add(rf::UMeshComponent_Materials as u64) else {
            return out;
        };
        let Some(hdr) = self.reader.read_tarray_header(addr) else {
            return out;
        };
        for i in 0..(hdr.num as usize).min(32) {
            let Some(p_addr) = hdr.data.checked_add((i * 8) as u64) else {
                break;
            };
            if let Some(m) = self.reader.read_u64(p_addr).filter(|&p| p != 0) {
                out.push(m);
            }
        }
        out
    }

    /// Reads `UStaticMesh::Materials` array (`TArray<UMaterialInterface*>`).
    pub fn read_static_mesh_materials(&self, mesh_ptr: u64) -> Vec<u64> {
        let mut out = Vec::new();
        let Some(addr) = mesh_ptr.checked_add(rf::UStaticMesh_Materials as u64) else {
            return out;
        };
        let Some(hdr) = self.reader.read_tarray_header(addr) else {
            return out;
        };
        for i in 0..(hdr.num as usize).min(32) {
            let Some(p_addr) = hdr.data.checked_add((i * 8) as u64) else {
                break;
            };
            if let Some(m) = self.reader.read_u64(p_addr).filter(|&p| p != 0) {
                out.push(m);
            }
        }
        out
    }
}

fn classify_scalar_param(pkey: &str, val: f32, pod: &mut AseMaterialPbrPod) {
    if (pod.param_flags & ASE_MAT_HAS_ROUGHNESS_SCALAR) == 0
        && (pkey.contains("roughness") || pkey == "rough")
        && !pkey.contains("min")
        && !pkey.contains("max")
    {
        pod.roughness_scalar = val.clamp(0.0, 1.0);
        pod.param_flags |= ASE_MAT_HAS_ROUGHNESS_SCALAR;
    } else if (pod.param_flags & ASE_MAT_HAS_METALLIC_SCALAR) == 0
        && (pkey.contains("metallic") || pkey == "metal")
    {
        pod.metallic_scalar = val.clamp(0.0, 1.0);
        pod.param_flags |= ASE_MAT_HAS_METALLIC_SCALAR;
    } else if (pod.param_flags & ASE_MAT_HAS_EMISSIVE_INTENSITY) == 0
        && pkey.contains("emissive")
        && (pkey.contains("intensity")
            || pkey.contains("power")
            || pkey.contains("mult")
            || pkey.contains("scale")
            || pkey.contains("boost"))
    {
        pod.emissive_intensity = val.max(0.0);
        pod.param_flags |= ASE_MAT_HAS_EMISSIVE_INTENSITY;
    } else if (pod.param_flags & ASE_MAT_HAS_NORMAL_STRENGTH) == 0
        && (pkey.contains("normal") || pkey.contains("bump"))
        && (pkey.contains("strength")
            || pkey.contains("intensity")
            || pkey.contains("flat")
            || pkey.contains("scale"))
    {
        pod.normal_strength = val.clamp(0.0, 4.0);
        pod.param_flags |= ASE_MAT_HAS_NORMAL_STRENGTH;
    }
}

fn classify_vector_param(pkey: &str, rgba: [f32; 4], pod: &mut AseMaterialPbrPod) {
    if (pod.param_flags & ASE_MAT_HAS_EMISSIVE_COLOR) == 0 && pkey.contains("emissive") {
        pod.emissive_color = rgba;
        pod.param_flags |= ASE_MAT_HAS_EMISSIVE_COLOR;
    } else if (pod.param_flags & ASE_MAT_HAS_SUBSURFACE_COLOR) == 0
        && (pkey.contains("subsurface") || pkey.contains("sss"))
    {
        pod.subsurface_color = rgba;
        pod.param_flags |= ASE_MAT_HAS_SUBSURFACE_COLOR;
    } else if (pod.param_flags & ASE_MAT_HAS_BASE_COLOR_TINT) == 0
        && (pkey.contains("basecolor")
            || pkey.contains("base_color")
            || pkey.contains("albedo")
            || pkey.contains("diffuse")
            || pkey.contains("tint")
            || pkey.contains("color"))
    {
        pod.base_color_tint = rgba;
        pod.param_flags |= ASE_MAT_HAS_BASE_COLOR_TINT;
    }
}

#[allow(clippy::too_many_arguments)]
fn score_and_assign_texture_slots(
    pkey: &str,
    tname: &str,
    tex_ptr: u64,
    compression_settings: u8,
    srgb: Option<bool>,
    best_albedo: &mut (i32, u64),
    best_normal: &mut (i32, u64),
    best_orm: &mut (i32, u64),
    best_emissive: &mut (i32, u64),
    best_subsurface: &mut (i32, u64),
) {
    // Normal map (`TC_Normalmap = 1` or normal param/texture suffix)
    let mut n_score = if compression_settings == 1 { 90 } else { 0 };
    if pkey.contains("normal") || pkey.contains("_nrm") || pkey.contains("bump") || pkey == "n" {
        n_score += 80;
    }
    if tname.contains("normal") || tname.ends_with("_n") || tname.contains("_n_") || tname.ends_with("_nrm") {
        n_score += 60;
    }
    if n_score > best_normal.0 && n_score >= 60 {
        *best_normal = (n_score, tex_ptr);
        return;
    }

    // Emissive map
    let mut e_score = 0;
    if pkey.contains("emissive") || pkey.contains("glow") {
        e_score += 90;
    }
    if tname.contains("emissive") || tname.ends_with("_e") || tname.contains("_e_") {
        e_score += 60;
    }
    if e_score > best_emissive.0 && e_score >= 60 {
        *best_emissive = (e_score, tex_ptr);
        return;
    }

    // Subsurface map
    let mut s_score = 0;
    if pkey.contains("subsurface") || pkey.contains("sss") {
        s_score += 90;
    }
    if tname.contains("subsurface") || tname.ends_with("_sss") {
        s_score += 60;
    }
    if s_score > best_subsurface.0 && s_score >= 60 {
        *best_subsurface = (s_score, tex_ptr);
        return;
    }

    // ORM / Roughness / Metallic / AO mask map (`TC_Masks = 2`)
    let mut o_score = if compression_settings == 2 { 60 } else { 0 };
    if srgb == Some(false) {
        o_score += 10;
    }
    for kw in ["orm", "mra", "rma", "rough", "metal", "spec", "mask", "_ao", "occlusion"] {
        if pkey.contains(kw) {
            o_score += 75;
        }
        if tname.contains(kw) {
            o_score += 45;
        }
    }
    if o_score > best_orm.0 && o_score >= 70 {
        *best_orm = (o_score, tex_ptr);
        return;
    }

    // Albedo / Diffuse / BaseColor map
    let mut a_score = if srgb == Some(true) { 20 } else { 5 };
    for kw in ["basecolor", "base_color", "albedo", "diffuse", "color", "maintex"] {
        if pkey.contains(kw) {
            a_score += 80;
        }
        if tname.contains(kw) {
            a_score += 35;
        }
    }
    if pkey == "d" || pkey == "bc" || pkey == "c" || tname.ends_with("_d") || tname.ends_with("_bc") {
        a_score += 70;
    }
    if a_score > best_albedo.0 {
        *best_albedo = (a_score, tex_ptr);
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

/// Registered UE 4.5 `UClass*` pointers for zero-guesswork component & asset RTTI classification.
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
    pub landscape_proxy: u64,
    pub material: u64,
    pub material_instance: u64,
    pub texture2d: u64,
    pub skeletal_mesh_asset: u64,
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
            landscape_proxy: call(rr::ALandscapeProxy_ZConstructClass),
            material: call(rr::UMaterial_StaticClass),
            material_instance: call(rr::UMaterialInstance_ZConstructClass),
            texture2d: call(rr::UTexture2D_StaticClass),
            skeletal_mesh_asset: call(rr::USkeletalMesh_StaticClass),
        })
    }

    /// Walks `UObjectBase::Class` -> `UStruct::SuperStruct` to test whether `obj_ptr` is an
    /// instance of `target_class` (or any subclass thereof).
    pub fn is_subclass_of(&self, reader: &impl MemoryReader, obj_ptr: u64, target_class: u64) -> bool {
        if obj_ptr == 0 || target_class == 0 {
            return false;
        }
        let Some(mut cls) = obj_ptr
            .checked_add(rf::UObjectBase_Class as u64)
            .and_then(|a| reader.read_u64(a))
        else {
            return false;
        };
        for _ in 0..64 {
            if cls == 0 {
                return false;
            }
            if cls == target_class {
                return true;
            }
            cls = match cls
                .checked_add(rf::UStruct_SuperStruct as u64)
                .and_then(|a| reader.read_u64(a))
            {
                Some(next) => next,
                None => return false,
            };
        }
        false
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
    material_ptrs: Vec<u64>,
    landscape_surfaces: Vec<AseLandscapeSurfacePod>,
    landscape_layers: Vec<AseLandscapeLayerPod>,
    texture_ptrs: Vec<u64>,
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
    pub globals: AseRuntimeGlobals,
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
    pub materials: Vec<AseMaterialPbrPod>,
    pub textures: Vec<AseTextureMipPod>,
    pub texture_bytes: Vec<u8>,
    pub landscape_surfaces: Vec<AseLandscapeSurfacePod>,
    pub landscape_layers: Vec<AseLandscapeLayerPod>,
    pub skeletal_skins: Vec<AseSkeletalSkinningPod>,
    pub skeletal_bones: Vec<AseBoneMatrixPod>,
    pub skeletal_lods: Vec<AseSkeletalLod0Pod>,
    material_seen: HashSet<u64>,
    texture_seen: HashSet<u64>,
    skeletal_lod_seen: HashSet<u64>,
    skeletal_inv_binds: HashMap<u64, Vec<Affine3x4>>,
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
            globals: AseRuntimeGlobals::default(),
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
            materials: Vec::new(),
            textures: Vec::new(),
            texture_bytes: Vec::new(),
            landscape_surfaces: Vec::new(),
            landscape_layers: Vec::new(),
            skeletal_skins: Vec::new(),
            skeletal_bones: Vec::new(),
            skeletal_lods: Vec::new(),
            material_seen: HashSet::new(),
            texture_seen: HashSet::new(),
            skeletal_lod_seen: HashSet::new(),
            skeletal_inv_binds: HashMap::new(),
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
        self.materials.clear();
        self.textures.clear();
        self.texture_bytes.clear();
        self.landscape_surfaces.clear();
        self.landscape_layers.clear();
        self.skeletal_skins.clear();
        self.skeletal_bones.clear();
        self.skeletal_lods.clear();
        self.material_seen.clear();
        self.texture_seen.clear();
        self.skeletal_lod_seen.clear();
        self.skeletal_inv_binds.clear();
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
                Self::collect_actor_components(
                    reader,
                    classes,
                    self.globals.gnames_ptr,
                    &mut self.class_cache,
                    entry,
                    actor_ptr,
                );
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
            self.rebuild_flat_buffers(reader, classes);
            self.refresh_skeletal_skinning(reader);
            self.refresh_scene_lighting(reader);
            self.needs_publish = false;
        } else {
            self.refresh_dynamic_components(reader);
            self.refresh_skeletal_skinning(reader);
            self.refresh_scene_lighting(reader);
        }

        Some(world)
    }

    fn collect_actor_components(
        reader: &impl MemoryReader,
        classes: &AseComponentClasses,
        gnames_ptr: u64,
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
        // `ALandscapeProxy` actors hold their `ULandscapeComponent` tiles in `LandscapeComponents`.
        if classes.landscape_proxy != 0 && classes.is_subclass_of(reader, actor_ptr, classes.landscape_proxy) {
            if let Some(lc_addr) = actor_ptr.checked_add(rf::ALandscapeProxy_LandscapeComponents as u64) {
                if let Some(lc_hdr) = reader.read_tarray_header(lc_addr) {
                    for i in 0..(lc_hdr.num as usize).min(512) {
                        let Some(addr) = lc_hdr.data.checked_add((i * 8) as u64) else {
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
            if let Some(pm_addr) = actor_ptr.checked_add(rf::ALandscapeProxy_LandscapeMaterial as u64) {
                if let Some(pm) = reader.read_u64(pm_addr).filter(|&p| p != 0) {
                    level.material_ptrs.push(pm);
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
                            level.material_ptrs.extend(ex.read_mesh_component_materials(comp_ptr));
                            level
                                .material_ptrs
                                .extend(ex.read_static_mesh_materials(pod.static_mesh_ptr));
                        }
                    }
                }
                ComponentKind::InstancedStaticMesh => {
                    if let Some(pod) = ex.read_ism_component(comp_ptr) {
                        if pod.static_mesh_ptr != 0 && pod.instance_count > 0 {
                            level.ism.push(pod);
                            level.material_ptrs.extend(ex.read_mesh_component_materials(comp_ptr));
                            level
                                .material_ptrs
                                .extend(ex.read_static_mesh_materials(pod.static_mesh_ptr));
                        }
                    }
                }
                ComponentKind::SkeletalMesh => {
                    if let Some(pod) = ex.read_skeletal_mesh_component(comp_ptr) {
                        if pod.skinned_asset_ptr != 0 {
                            level.skeletal.push(pod);
                            level.material_ptrs.extend(ex.read_mesh_component_materials(comp_ptr));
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
                    if let Some(mut pod) = ex.read_landscape_component(comp_ptr) {
                        if let Some((mut surf, layers, texs)) =
                            ex.read_landscape_surface(classes, gnames_ptr, comp_ptr)
                        {
                            if pod.component_size_quads <= 0 {
                                pod.component_size_quads = surf.component_size_quads;
                            }
                            if pod.subsection_size_quads <= 0 {
                                pod.subsection_size_quads = surf.subsection_size_quads;
                            }
                            if pod.num_subsections <= 0 {
                                pod.num_subsections = surf.num_subsections;
                            }
                            if surf.material_ptr != 0 {
                                level.material_ptrs.push(surf.material_ptr);
                            }
                            surf.layer_offset = level.landscape_layers.len() as u32;
                            surf.layer_count = layers.len() as u32;
                            level.landscape_layers.extend(layers);
                            level.landscape_surfaces.push(surf);
                            level.texture_ptrs.extend(texs);
                        }
                        level.landscapes.push(pod);
                    }
                }
            }
        }
    }

    fn ensure_material_and_textures(
        &mut self,
        ex: &AseSceneExtractor<'_, impl MemoryReader>,
        classes: &AseComponentClasses,
        mat_ptr: u64,
    ) {
        if mat_ptr == 0 || !self.material_seen.insert(mat_ptr) {
            return;
        }
        if let Some((pod, ref_textures)) = ex.read_material_pbr(classes, self.globals.gnames_ptr, mat_ptr) {
            self.materials.push(pod);
            for tex_ptr in ref_textures {
                self.ensure_texture_mip(ex, tex_ptr);
            }
        }
    }

    fn ensure_texture_mip(&mut self, ex: &AseSceneExtractor<'_, impl MemoryReader>, tex_ptr: u64) {
        if tex_ptr == 0 || !self.texture_seen.insert(tex_ptr) {
            return;
        }
        let remaining_budget = MAX_TOTAL_TEXTURE_BYTES.saturating_sub(self.texture_bytes.len());
        let max_bytes = remaining_budget.min(MAX_RESIDENT_MIP_BYTES);
        if let Some((mut pod, bytes)) = ex.read_texture2d_resident_mip(tex_ptr, max_bytes) {
            if !bytes.is_empty() && bytes.len() <= remaining_budget {
                pod.byte_offset = self.texture_bytes.len() as u64;
                pod.byte_len = bytes.len() as u32;
                self.texture_bytes.extend_from_slice(&bytes);
            } else {
                pod.byte_offset = 0;
                pod.byte_len = 0;
            }
            self.textures.push(pod);
        }
    }

    fn ensure_skeletal_lod0(
        &mut self,
        ex: &AseSceneExtractor<'_, impl MemoryReader>,
        classes: &AseComponentClasses,
        skel_mesh_ptr: u64,
    ) {
        if skel_mesh_ptr == 0 || !self.skeletal_lod_seen.insert(skel_mesh_ptr) {
            return;
        }
        if let Some((lod_pod, inv_binds, mat_ptrs)) = ex.read_skeletal_mesh_lod0(skel_mesh_ptr) {
            if !inv_binds.is_empty() {
                self.skeletal_inv_binds.insert(skel_mesh_ptr, inv_binds);
            }
            self.skeletal_lods.push(lod_pod);
            for mp in mat_ptrs {
                self.ensure_material_and_textures(ex, classes, mp);
            }
        }
    }

    fn rebuild_flat_buffers(&mut self, reader: &impl MemoryReader, classes: &AseComponentClasses) {
        self.statics.clear();
        self.ism.clear();
        self.skeletal.clear();
        self.lights.clear();
        self.landscapes.clear();
        self.landscape_surfaces.clear();
        self.landscape_layers.clear();
        self.dir_light_ptrs.clear();
        self.sky_light_ptrs.clear();
        self.height_fog_ptrs.clear();
        self.slots.clear();

        let mut pending_materials = Vec::new();
        let mut pending_textures = Vec::new();
        let mut pending_skel_meshes = Vec::new();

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
                if p.skinned_asset_ptr != 0 {
                    pending_skel_meshes.push(p.skinned_asset_ptr);
                }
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
            let base_layer_off = self.landscape_layers.len() as u32;
            self.landscape_layers.extend_from_slice(&lvl.landscape_layers);
            for &(mut surf) in &lvl.landscape_surfaces {
                surf.layer_offset = surf.layer_offset.saturating_add(base_layer_off);
                self.landscape_surfaces.push(surf);
            }
            pending_materials.extend_from_slice(&lvl.material_ptrs);
            pending_textures.extend_from_slice(&lvl.texture_ptrs);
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

        let ex = AseSceneExtractor::new(reader);
        for skel_mesh_ptr in pending_skel_meshes {
            self.ensure_skeletal_lod0(&ex, classes, skel_mesh_ptr);
        }
        for mat_ptr in pending_materials {
            self.ensure_material_and_textures(&ex, classes, mat_ptr);
        }
        for tex_ptr in pending_textures {
            self.ensure_texture_mip(&ex, tex_ptr);
        }
    }

    /// Re-extracts live animated skeletal bone skinning matrices (`ComponentSpace * RefBasesInvMatrix`
    /// or `MasterPoseComponent` / `GPUSkin::ReferenceToLocal`) into contiguous `skeletal_bones` &
    /// `skeletal_skins` streams each frame.
    pub fn refresh_skeletal_skinning(&mut self, reader: &impl MemoryReader) {
        self.skeletal_skins.clear();
        self.skeletal_bones.clear();
        if self.skeletal.is_empty() {
            return;
        }
        let ex = AseSceneExtractor::new(reader);
        let guobj = self.globals.guobject_array_ptr;
        self.skeletal_skins.reserve(self.skeletal.len());
        for skel in &mut self.skeletal {
            let inv_binds = self
                .skeletal_inv_binds
                .get(&skel.skinned_asset_ptr)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let skin_pod = ex.extract_skeletal_skinning(guobj, skel, inv_binds, &mut self.skeletal_bones);
            self.skeletal_skins.push(skin_pod);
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

    /// Builds a zero-copy [`LiveWorldParitySubmission`] embedding the byte-exact 648-byte ABI-3
    /// [`LiveWorldSubmission`] at offset `0` along with all UE 4.5 PBR material, resident texture
    /// mip, landscape heightmap/weightmap surface, skeletal LOD0, and live animated bone matrix streams.
    pub fn build_parity_submission(
        &self,
        world: WorldSnapshotHeader,
        camera: CameraSnapshot,
        exe_base: u64,
        water_level_z: Option<f64>,
    ) -> LiveWorldParitySubmission {
        LiveWorldParitySubmission {
            base: self.build_submission(world, camera, exe_base, water_level_z),
            parity_magic: ASE_PARITY_MAGIC,
            parity_version: ASE_PARITY_VERSION,
            materials: self.materials.as_slice().into(),
            textures: self.textures.as_slice().into(),
            texture_bytes: self.texture_bytes.as_slice().into(),
            landscape_surfaces: self.landscape_surfaces.as_slice().into(),
            landscape_layers: self.landscape_layers.as_slice().into(),
            skeletal_skins: self.skeletal_skins.as_slice().into(),
            skeletal_bones: self.skeletal_bones.as_slice().into(),
            skeletal_lods: self.skeletal_lods.as_slice().into(),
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
            ..Default::default()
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

    fn put_fmatrix_row_vec(buf: &mut [u8], off: usize, cols_or_rows: [f32; 16]) {
        for (i, &v) in cols_or_rows.iter().enumerate() {
            put_f32(buf, off + rf::FMatrix_M + i * 4, v);
        }
    }

    #[test]
    fn full_visual_parity_extracts_pbr_materials_mips_landscape_and_skeletal_skinning() {
        const BASE: u64 = 0x0000_0003_0000_0000;
        let mut mem = vec![0u8; 0x80000];

        // --- 1. Synthetic UE 4.5 FName table (`TStaticIndirectArrayThreadSafeRead<FNameEntry,4194304,16384>`) ---
        let gnames_off = 0x01000usize;
        let gnames_chunk0_off = 0x02000usize;
        let names: &[(&str, bool)] = &[
            ("None", false),            // 0
            ("BaseColor", false),       // 1
            ("NormalMap", false),       // 2
            ("Roughness", false),       // 3
            ("Metallic", false),        // 4
            ("BaseColorTint", false),   // 5
            ("EmissiveColor", false),   // 6
            ("T_Rex_D", false),         // 7
            ("T_Rex_N", false),         // 8
            ("Grass_Layer", true),      // 9 (UTF-16LE wide entry test!)
            ("Rock_Layer", false),      // 10
        ];
        put_u64(
            &mut mem,
            gnames_off + rf::TStaticIndirectArrayThreadSafeRead_FNameEntry_4194304_16384__Chunks,
            BASE + gnames_chunk0_off as u64,
        );
        put_i32(
            &mut mem,
            gnames_off + rf::TStaticIndirectArrayThreadSafeRead_FNameEntry_4194304_16384__NumElements,
            names.len() as i32,
        );
        put_i32(
            &mut mem,
            gnames_off + rf::TStaticIndirectArrayThreadSafeRead_FNameEntry_4194304_16384__NumChunks,
            1,
        );
        for (idx, &(text, is_wide)) in names.iter().enumerate() {
            let entry_off = 0x03000 + idx * 0x100;
            put_u64(&mut mem, gnames_chunk0_off + idx * 8, BASE + entry_off as u64);
            let raw_idx = ((idx as i32) << 1) | i32::from(is_wide);
            put_i32(&mut mem, entry_off + rf::FNameEntry_Index, raw_idx);
            if is_wide {
                for (ci, u) in text.encode_utf16().enumerate() {
                    let pos = entry_off + rf::FNameEntry_WideName + ci * 2;
                    mem[pos..pos + 2].copy_from_slice(&u.to_le_bytes());
                }
            } else {
                let pos = entry_off + rf::FNameEntry_AnsiName;
                mem[pos..pos + text.len()].copy_from_slice(text.as_bytes());
            }
        }
        let put_fname = |buf: &mut [u8], off: usize, idx: i32| {
            put_i32(buf, off + rf::FName_ComparisonIndex, idx);
            put_u32(buf, off + rf::FName_Number, 0);
        };

        // --- 2. Synthetic UClass hierarchy ---
        let cls_scene = BASE + 0x00100;
        let cls_static = BASE + 0x00180;
        let cls_skel = BASE + 0x00200;
        let cls_land = BASE + 0x00280;
        let cls_land_proxy = BASE + 0x00300;
        let cls_mat = BASE + 0x00380;
        let cls_mat_inst = BASE + 0x00400;
        let cls_tex2d = BASE + 0x00480;
        put_u64(&mut mem, 0x00180 + rf::UStruct_SuperStruct, cls_scene);
        put_u64(&mut mem, 0x00200 + rf::UStruct_SuperStruct, cls_scene);
        put_u64(&mut mem, 0x00280 + rf::UStruct_SuperStruct, cls_scene);

        let classes = AseComponentClasses {
            scene: cls_scene,
            static_mesh: cls_static,
            skeletal_mesh: cls_skel,
            landscape: cls_land,
            landscape_proxy: cls_land_proxy,
            material: cls_mat,
            material_instance: cls_mat_inst,
            texture2d: cls_tex2d,
            ..Default::default()
        };

        // --- 3. Synthetic GUObjectArray for MasterPoseComponent FWeakObjectPtr resolution ---
        let guobj_off = 0x05000usize;
        let obj_chunks_off = 0x05200usize;
        let obj_chunk0_off = 0x05400usize;
        let master_skel_off = 0x20000usize;
        let follower_skel_off = 0x22000usize;
        put_u64(
            &mut mem,
            guobj_off + rf::FUObjectArray_ObjObjects + rf::FChunkedFixedUObjectArray_Objects,
            BASE + obj_chunks_off as u64,
        );
        put_i32(
            &mut mem,
            guobj_off + rf::FUObjectArray_ObjObjects + rf::FChunkedFixedUObjectArray_NumElements,
            16,
        );
        put_i32(
            &mut mem,
            guobj_off + rf::FUObjectArray_ObjObjects + rf::FChunkedFixedUObjectArray_NumChunks,
            1,
        );
        put_u64(&mut mem, obj_chunks_off, BASE + obj_chunk0_off as u64);
        // ObjectIndex 5 -> master_skel_off, SerialNumber 77
        let item5 = obj_chunk0_off + 5 * rs::FUObjectItem;
        put_u64(&mut mem, item5 + rf::FUObjectItem_Object, BASE + master_skel_off as u64);
        put_i32(&mut mem, item5 + rf::FUObjectItem_SerialNumber, 77);

        // --- 4. Resident UTexture2D assets (albedo, normal, heightmap, weightmap) ---
        let build_tex = |buf: &mut [u8],
                         tex_off: usize,
                         plat_off: usize,
                         mips_arr_off: usize,
                         mip0_off: usize,
                         mip1_off: usize,
                         pixel_off: usize,
                         name_idx: i32,
                         srgb: bool,
                         comp: u8,
                         pf: i32,
                         pixels: &[u8]| {
            put_u64(buf, tex_off + rf::UObjectBase_Class, cls_tex2d);
            put_fname(buf, tex_off + rf::UObjectBase_Name, name_idx);
            if srgb {
                put_u32(buf, tex_off + rf::UTexture2D_SRGB, rf::UTexture2D_SRGB_MASK);
            }
            put_u8(buf, tex_off + rf::UTexture2D_CompressionSettings, comp);
            put_i32(buf, tex_off + rf::UTexture2D_ResidentMips, 1);
            put_u64(buf, tex_off + rf::UTexture2D_PlatformData, BASE + plat_off as u64);
            put_i32(buf, plat_off + rf::FTexturePlatformData_SizeX, 16);
            put_i32(buf, plat_off + rf::FTexturePlatformData_SizeY, 16);
            put_i32(buf, plat_off + rf::FTexturePlatformData_PixelFormat, pf);
            put_tarray(buf, plat_off + rf::FTexturePlatformData_Mips, BASE + mips_arr_off as u64, 2, 2);
            // Mip0 non-resident (BulkData = 0), Mip1 resident!
            put_u64(buf, mips_arr_off, BASE + mip0_off as u64);
            put_u64(buf, mips_arr_off + 8, BASE + mip1_off as u64);
            put_i32(buf, mip0_off + rf::FTexture2DMipMap_SizeX, 16);
            put_i32(buf, mip0_off + rf::FTexture2DMipMap_SizeY, 16);
            put_u64(buf, mip0_off + rf::FTexture2DMipMap_BulkData + rf::FUntypedBulkData_BulkData, 0);
            put_i32(buf, mip1_off + rf::FTexture2DMipMap_SizeX, 8);
            put_i32(buf, mip1_off + rf::FTexture2DMipMap_SizeY, 8);
            put_u64(
                buf,
                mip1_off + rf::FTexture2DMipMap_BulkData + rf::FUntypedBulkData_BulkData,
                BASE + pixel_off as u64,
            );
            put_i32(
                buf,
                mip1_off + rf::FTexture2DMipMap_BulkData + rf::FUntypedBulkData_ElementCount,
                pixels.len() as i32,
            );
            buf[pixel_off..pixel_off + pixels.len()].copy_from_slice(pixels);
        };

        let tex_albedo_off = 0x06000usize;
        let tex_normal_off = 0x07000usize;
        let tex_height_off = 0x08000usize;
        let tex_weight_off = 0x09000usize;
        build_tex(&mut mem, tex_albedo_off, 0x06400, 0x06500, 0x06600, 0x06700, 0x06800, 7, true, 0, 5, &[0xAA; 32]);
        build_tex(&mut mem, tex_normal_off, 0x07400, 0x07500, 0x07600, 0x07700, 0x07800, 8, false, 1, 23, &[0xBB; 64]);
        build_tex(&mut mem, tex_height_off, 0x08400, 0x08500, 0x08600, 0x08700, 0x08800, 0, false, 0, 2, &[0xCC; 128]);
        build_tex(&mut mem, tex_weight_off, 0x09400, 0x09500, 0x09600, 0x09700, 0x09800, 0, false, 0, 2, &[0xDD; 128]);

        // --- 5. UMaterialInstance -> Parent UMaterial ---
        let root_mat_off = 0x0A000usize;
        let inst_mat_off = 0x0B000usize;
        put_u64(&mut mem, root_mat_off + rf::UObjectBase_Class, cls_mat);
        put_u8(&mut mem, root_mat_off + rf::UMaterial_MaterialDomain, 0);
        put_u8(&mut mem, root_mat_off + rf::UMaterial_BlendMode, 0); // Opaque
        put_u8(&mut mem, root_mat_off + rf::UMaterial_ShadingModel, 1); // DefaultLit
        put_f32(&mut mem, root_mat_off + rf::UMaterial_OpacityMaskClipValue, 0.3333);

        put_u64(&mut mem, inst_mat_off + rf::UObjectBase_Class, cls_mat_inst);
        put_u64(&mut mem, inst_mat_off + rf::UMaterialInstance_Parent, BASE + root_mat_off as u64);
        put_u8(&mut mem, inst_mat_off + rf::UMaterialInstance_bOverrideBaseProperties, 1);
        let ov = inst_mat_off + rf::UMaterialInstance_BasePropertyOverrides;
        put_u8(&mut mem, ov + rf::FMaterialInstanceBasePropertyOverrides_bOverride_BlendMode, 1);
        put_u8(&mut mem, ov + rf::FMaterialInstanceBasePropertyOverrides_BlendMode, 1); // Masked
        put_u8(&mut mem, ov + rf::FMaterialInstanceBasePropertyOverrides_bOverride_TwoSided, 1);
        put_u32(
            &mut mem,
            ov + rf::FMaterialInstanceBasePropertyOverrides_TwoSided,
            rf::FMaterialInstanceBasePropertyOverrides_TwoSided_MASK,
        );
        put_u8(&mut mem, ov + rf::FMaterialInstanceBasePropertyOverrides_bOverride_OpacityMaskClipValue, 1);
        put_f32(&mut mem, ov + rf::FMaterialInstanceBasePropertyOverrides_OpacityMaskClipValue, 0.45);

        let sc_arr = 0x0B400usize;
        put_tarray(&mut mem, inst_mat_off + rf::UMaterialInstance_ScalarParameterValues, BASE + sc_arr as u64, 2, 2);
        put_fname(&mut mem, sc_arr + rf::FScalarParameterValue_ParameterName, 3); // Roughness
        put_f32(&mut mem, sc_arr + rf::FScalarParameterValue_ParameterValue, 0.62);
        put_fname(&mut mem, sc_arr + rs::FScalarParameterValue + rf::FScalarParameterValue_ParameterName, 4); // Metallic
        put_f32(&mut mem, sc_arr + rs::FScalarParameterValue + rf::FScalarParameterValue_ParameterValue, 0.15);

        let vec_arr = 0x0B600usize;
        put_tarray(&mut mem, inst_mat_off + rf::UMaterialInstance_VectorParameterValues, BASE + vec_arr as u64, 2, 2);
        put_fname(&mut mem, vec_arr + rf::FVectorParameterValue_ParameterName, 5); // BaseColorTint
        put_f32(&mut mem, vec_arr + rf::FVectorParameterValue_ParameterValue + rf::FLinearColor_R, 0.8);
        put_f32(&mut mem, vec_arr + rf::FVectorParameterValue_ParameterValue + rf::FLinearColor_G, 0.9);
        put_f32(&mut mem, vec_arr + rf::FVectorParameterValue_ParameterValue + rf::FLinearColor_B, 0.7);
        put_f32(&mut mem, vec_arr + rf::FVectorParameterValue_ParameterValue + rf::FLinearColor_A, 1.0);
        put_fname(&mut mem, vec_arr + rs::FVectorParameterValue + rf::FVectorParameterValue_ParameterName, 6); // EmissiveColor
        put_f32(&mut mem, vec_arr + rs::FVectorParameterValue + rf::FVectorParameterValue_ParameterValue + rf::FLinearColor_R, 0.2);

        let tex_arr = 0x0B800usize;
        put_tarray(&mut mem, inst_mat_off + rf::UMaterialInstance_TextureParameterValues, BASE + tex_arr as u64, 2, 2);
        put_fname(&mut mem, tex_arr + rf::FTextureParameterValue_ParameterName, 1); // BaseColor
        put_u64(&mut mem, tex_arr + rf::FTextureParameterValue_ParameterValue, BASE + tex_albedo_off as u64);
        put_fname(&mut mem, tex_arr + rs::FTextureParameterValue + rf::FTextureParameterValue_ParameterName, 2); // NormalMap
        put_u64(&mut mem, tex_arr + rs::FTextureParameterValue + rf::FTextureParameterValue_ParameterValue, BASE + tex_normal_off as u64);

        // --- 6. USkeletalMesh + FSkeletalMeshResource LOD0 + RefBasesInvMatrix + SpaceBases + MasterPoseComponent ---
        let skel_mesh_off = 0x10000usize;
        let skel_res_off = 0x11000usize;
        let skel_lod_arr = 0x11200usize;
        let skel_lod0_off = 0x12000usize;
        let skel_ib_off = 0x13000usize;
        let skel_chunks_off = 0x13400usize;
        let skel_inv_off = 0x14000usize;
        let skel_mats_off = 0x14800usize;
        put_u64(
            &mut mem,
            skel_mesh_off + rf::USkeletalMesh_ImportedResource + rf::TSharedPtr_FSkeletalMeshResource_0__Object,
            BASE + skel_res_off as u64,
        );
        put_tarray(&mut mem, skel_res_off + rf::FSkeletalMeshResource_LODModels, BASE + skel_lod_arr as u64, 1, 1);
        put_u64(&mut mem, skel_lod_arr, BASE + skel_lod0_off as u64);
        let svb = skel_lod0_off + rf::FStaticLODModel_VertexBufferGPUSkin;
        put_u64(&mut mem, svb + rf::FSkeletalMeshVertexBuffer_Data, BASE + 0x50000);
        put_u32(&mut mem, svb + rf::FSkeletalMeshVertexBuffer_Stride, rs::TGPUSkinVertexFloat16Uvs_1_0_ as u32);
        put_u32(&mut mem, svb + rf::FSkeletalMeshVertexBuffer_NumVertices, 2048);
        put_u32(&mut mem, svb + rf::FSkeletalMeshVertexBuffer_NumTexCoords, 1);
        put_u8(&mut mem, svb + rf::FSkeletalMeshVertexBuffer_bExtraBoneInfluences, 0);
        put_u8(&mut mem, svb + rf::FSkeletalMeshVertexBuffer_bNeedsCPUAccess, 1);
        let smsi = skel_lod0_off + rf::FStaticLODModel_MultiSizeIndexContainer;
        put_u8(&mut mem, smsi + rf::FMultiSizeIndexContainer_DataTypeSize, 2);
        put_u64(&mut mem, smsi + rf::FMultiSizeIndexContainer_IndexBuffer, BASE + skel_ib_off as u64);
        put_tarray(
            &mut mem,
            skel_ib_off + rf::FRawStaticIndexBuffer16or32_unsigned_short__Indices + rs::FResourceArrayInterface,
            BASE + 0x58000,
            6144,
            6144,
        );
        put_tarray(&mut mem, skel_lod0_off + rf::FStaticLODModel_Sections, BASE + 0x5A000, 1, 1);
        put_tarray(&mut mem, skel_lod0_off + rf::FStaticLODModel_Chunks, BASE + skel_chunks_off as u64, 1, 1);
        put_i32(&mut mem, skel_chunks_off + rf::FSkelMeshChunk_MaxBoneInfluences, 4);
        put_tarray(&mut mem, skel_lod0_off + rf::FStaticLODModel_ActiveBoneIndices, BASE + 0x5B000, 2, 2);
        put_tarray(
            &mut mem,
            skel_mesh_off + rf::USkeletalMesh_RefSkeleton + rf::FReferenceSkeleton_RefBoneInfo,
            BASE + 0x5C000,
            2,
            2,
        );
        // 2 inverse bind matrices: Bone 0 = translate(-10, 0, 0), Bone 1 = translate(0, -20, 0) (UE row-vector FMatrix)
        put_tarray(&mut mem, skel_mesh_off + rf::USkeletalMesh_RefBasesInvMatrix, BASE + skel_inv_off as u64, 2, 2);
        put_fmatrix_row_vec(&mut mem, skel_inv_off, [
            1.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            -10.0, 0.0, 0.0, 1.0,
        ]);
        put_fmatrix_row_vec(&mut mem, skel_inv_off + rs::FMatrix, [
            1.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            0.0, -20.0, 0.0, 1.0,
        ]);
        put_tarray(&mut mem, skel_mesh_off + rf::USkeletalMesh_Materials, BASE + skel_mats_off as u64, 1, 1);
        put_u64(&mut mem, skel_mats_off + rf::FSkeletalMaterial_MaterialInterface, BASE + inst_mat_off as u64);

        // Master skeletal component with 2 live SpaceBases bones:
        // Bone 0 at translate(+15, 0, 0) -> skin = (+15) + (-10) = +5
        // Bone 1 at translate(0, +35, 0) -> skin = (+35) + (-20) = +15
        let master_bones_off = 0x21000usize;
        put_u64(&mut mem, master_skel_off + rf::UObjectBase_Class, cls_skel);
        put_ue45_transform(&mut mem, master_skel_off + rf::USceneComponent_ComponentToWorld, [0.0, 0.0, 0.0, 1.0], [100.0, 200.0, 300.0], [1.0, 1.0, 1.0]);
        put_u32(&mut mem, master_skel_off + rf::USceneComponent_bVisible, rf::USceneComponent_bVisible_MASK);
        put_u64(&mut mem, master_skel_off + rf::USkinnedMeshComponent_SkeletalMesh, BASE + skel_mesh_off as u64);
        put_tarray(&mut mem, master_skel_off + rf::USkinnedMeshComponent_SpaceBases, BASE + master_bones_off as u64, 2, 2);
        put_ue45_transform(&mut mem, master_bones_off, [0.0, 0.0, 0.0, 1.0], [15.0, 0.0, 0.0], [1.0, 1.0, 1.0]);
        put_ue45_transform(&mut mem, master_bones_off + rs::FTransform, [0.0, 0.0, 0.0, 1.0], [0.0, 35.0, 0.0], [1.0, 1.0, 1.0]);

        // Follower skeletal component (empty SpaceBases, uses MasterPoseComponent -> GUObjectArray[5] + MasterBoneMap [1, 0])
        let master_bmap_off = 0x23000usize;
        put_u64(&mut mem, follower_skel_off + rf::UObjectBase_Class, cls_skel);
        put_ue45_transform(&mut mem, follower_skel_off + rf::USceneComponent_ComponentToWorld, [0.0, 0.0, 0.0, 1.0], [100.0, 200.0, 300.0], [1.0, 1.0, 1.0]);
        put_u32(&mut mem, follower_skel_off + rf::USceneComponent_bVisible, rf::USceneComponent_bVisible_MASK);
        put_u32(&mut mem, follower_skel_off + rf::UPrimitiveComponent_bOnlyOwnerSee, rf::UPrimitiveComponent_bOnlyOwnerSee_MASK);
        put_u64(&mut mem, follower_skel_off + rf::USkinnedMeshComponent_SkeletalMesh, BASE + skel_mesh_off as u64);
        put_i32(&mut mem, follower_skel_off + rf::USkinnedMeshComponent_MasterPoseComponent + rf::FWeakObjectPtr_ObjectIndex, 5);
        put_i32(&mut mem, follower_skel_off + rf::USkinnedMeshComponent_MasterPoseComponent + rf::FWeakObjectPtr_ObjectSerialNumber, 77);
        put_tarray(&mut mem, follower_skel_off + rf::USkinnedMeshComponent_MasterBoneMap, BASE + master_bmap_off as u64, 2, 2);
        put_i32(&mut mem, master_bmap_off, 1); // follower bone 0 -> master bone 1 (0, +35, 0) * inv0(-10, 0, 0) = (-10, +35, 0)
        put_i32(&mut mem, master_bmap_off + 4, 0);

        // --- 7. ALandscapeProxy -> ULandscapeComponent + WeightmapTextures + WeightmapLayerAllocations ---
        let proxy_off = 0x30000usize;
        let proxy_lc_arr = 0x30A00usize;
        let land_comp_off = 0x31000usize;
        let wt_arr_off = 0x32000usize;
        let wla_arr_off = 0x32200usize;
        let layer0_info_off = 0x32400usize;
        let layer1_info_off = 0x32500usize;

        put_u64(&mut mem, proxy_off + rf::UObjectBase_Class, cls_land_proxy);
        put_u64(&mut mem, proxy_off + rf::ALandscapeProxy_LandscapeMaterial, BASE + inst_mat_off as u64);
        put_i32(&mut mem, proxy_off + rf::ALandscapeProxy_ComponentSizeQuads, 126);
        put_i32(&mut mem, proxy_off + rf::ALandscapeProxy_SubsectionSizeQuads, 63);
        put_i32(&mut mem, proxy_off + rf::ALandscapeProxy_NumSubsections, 2);
        put_tarray(&mut mem, proxy_off + rf::ALandscapeProxy_LandscapeComponents, BASE + proxy_lc_arr as u64, 1, 1);
        put_u64(&mut mem, proxy_lc_arr, BASE + land_comp_off as u64);

        put_u64(&mut mem, land_comp_off + rf::UObjectBase_Class, cls_land);
        put_u64(&mut mem, land_comp_off + rf::UObjectBase_Outer, BASE + proxy_off as u64);
        put_ue45_transform(&mut mem, land_comp_off + rf::USceneComponent_ComponentToWorld, [0.0, 0.0, 0.0, 1.0], [-50000.0, -50000.0, 0.0], [100.0, 100.0, 100.0]);
        put_i32(&mut mem, land_comp_off + rf::ULandscapeComponent_SectionBaseX, 63);
        put_i32(&mut mem, land_comp_off + rf::ULandscapeComponent_SectionBaseY, 126);
        // Leave ComponentSizeQuads = 0 on component to verify ALandscapeProxy fallback!
        put_f32(&mut mem, land_comp_off + rf::ULandscapeComponent_WeightmapSubsectionOffset, 0.5);
        for (i, v) in [0.25f32, 0.25, 0.0, 0.0].iter().enumerate() {
            put_f32(&mut mem, land_comp_off + rf::ULandscapeComponent_HeightmapScaleBias + i * 4, *v);
            put_f32(&mut mem, land_comp_off + rf::ULandscapeComponent_WeightmapScaleBias + i * 4, *v);
        }
        put_u64(&mut mem, land_comp_off + rf::ULandscapeComponent_HeightmapTexture, BASE + tex_height_off as u64);
        put_tarray(&mut mem, land_comp_off + rf::ULandscapeComponent_WeightmapTextures, BASE + wt_arr_off as u64, 1, 1);
        put_u64(&mut mem, wt_arr_off, BASE + tex_weight_off as u64);
        put_tarray(&mut mem, land_comp_off + rf::ULandscapeComponent_WeightmapLayerAllocations, BASE + wla_arr_off as u64, 2, 2);

        put_u64(&mut mem, wla_arr_off + rf::FWeightmapLayerAllocationInfo_LayerInfo, BASE + layer0_info_off as u64);
        put_u8(&mut mem, wla_arr_off + rf::FWeightmapLayerAllocationInfo_WeightmapTextureIndex, 0);
        put_u8(&mut mem, wla_arr_off + rf::FWeightmapLayerAllocationInfo_WeightmapTextureChannel, 0);
        put_fname(&mut mem, layer0_info_off + rf::ULandscapeLayerInfoObject_LayerName, 9); // wide "Grass_Layer"
        put_f32(&mut mem, layer0_info_off + rf::ULandscapeLayerInfoObject_Hardness, 0.75);

        let wla1 = wla_arr_off + rs::FWeightmapLayerAllocationInfo;
        put_u64(&mut mem, wla1 + rf::FWeightmapLayerAllocationInfo_LayerInfo, BASE + layer1_info_off as u64);
        put_u8(&mut mem, wla1 + rf::FWeightmapLayerAllocationInfo_WeightmapTextureIndex, 0);
        put_u8(&mut mem, wla1 + rf::FWeightmapLayerAllocationInfo_WeightmapTextureChannel, 1);
        put_fname(&mut mem, layer1_info_off + rf::ULandscapeLayerInfoObject_LayerName, 10); // "Rock_Layer"
        put_f32(&mut mem, layer1_info_off + rf::ULandscapeLayerInfoObject_Hardness, 0.25);

        // --- 8. Wire UWorld -> ULevel -> 2 actors (ALandscapeProxy + Actor owning Master & Follower Skeletal) ---
        let world_off = 0x40000usize;
        let level_off = 0x41000usize;
        let levels_arr = 0x41800usize;
        let actors_arr = 0x41900usize;
        let skel_actor_off = 0x42000usize;
        let owned_arr_off = 0x42800usize;

        put_u64(&mut mem, world_off + rf::UWorld_PersistentLevel, BASE + level_off as u64);
        put_tarray(&mut mem, world_off + rf::UWorld_Levels, BASE + levels_arr as u64, 1, 1);
        put_u64(&mut mem, levels_arr, BASE + level_off as u64);
        put_u64(&mut mem, world_off + rf::UWorld_Scene, BASE + 0x40F00);
        put_f64(&mut mem, world_off + rf::UWorld_TimeSeconds, 99.5);
        put_tarray(&mut mem, level_off + rf::ULevel_Actors, BASE + actors_arr as u64, 2, 2);
        put_u64(&mut mem, actors_arr, BASE + proxy_off as u64);
        put_u64(&mut mem, actors_arr + 8, BASE + skel_actor_off as u64);
        put_u64(&mut mem, skel_actor_off + rf::AActor_RootComponent, BASE + master_skel_off as u64);
        put_tarray(&mut mem, skel_actor_off + rf::AActor_OwnedComponents, BASE + owned_arr_off as u64, 2, 2);
        put_u64(&mut mem, owned_arr_off, BASE + master_skel_off as u64);
        put_u64(&mut mem, owned_arr_off + 8, BASE + follower_skel_off as u64);

        let reader = SliceMemory::new(BASE, &mem);
        let mut cache = AseLiveSceneCache::new(64);
        cache.globals = AseRuntimeGlobals {
            gnames_ptr: BASE + gnames_off as u64,
            guobject_array_ptr: BASE + guobj_off as u64,
        };
        let wh = cache
            .extract_incremental(&reader, &classes, BASE + world_off as u64)
            .expect("extract full parity world");
        assert!(cache.is_discovery_complete());

        // Verify PBR material snapshot
        assert_eq!(cache.materials.len(), 1);
        let mat = cache.materials[0];
        assert_eq!(mat.material_ptr, BASE + inst_mat_off as u64);
        assert_eq!(mat.parent_material_ptr, BASE + root_mat_off as u64);
        assert_eq!(mat.root_material_ptr, BASE + root_mat_off as u64);
        assert_eq!(mat.albedo_texture_ptr, BASE + tex_albedo_off as u64);
        assert_eq!(mat.normal_texture_ptr, BASE + tex_normal_off as u64);
        assert_eq!(mat.blend_mode, 1); // overridden Masked
        assert_eq!(mat.two_sided, 1);
        assert!((mat.opacity_mask_clip_value - 0.45).abs() < 1e-4);
        assert!((mat.roughness_scalar - 0.62).abs() < 1e-4);
        assert!((mat.metallic_scalar - 0.15).abs() < 1e-4);
        assert_eq!(mat.base_color_tint, [0.8, 0.9, 0.7, 1.0]);
        assert!((mat.emissive_color[0] - 0.2).abs() < 1e-4);
        assert_eq!((mat.scalar_param_count, mat.vector_param_count, mat.texture_param_count), (2, 2, 2));

        // Verify resident texture mips (albedo 32B + normal 64B + heightmap 128B + weightmap 128B = 352B)
        assert_eq!(cache.textures.len(), 4);
        assert_eq!(cache.texture_bytes.len(), 32 + 64 + 128 + 128);
        let albedo_tex = cache.textures.iter().find(|t| t.texture_ptr == BASE + tex_albedo_off as u64).unwrap();
        assert_eq!((albedo_tex.mip_index, albedo_tex.mip_size_x, albedo_tex.byte_len, albedo_tex.srgb), (1, 8, 32, 1));
        assert!(cache.texture_bytes[albedo_tex.byte_offset as usize..(albedo_tex.byte_offset as usize + 32)].iter().all(|&b| b == 0xAA));

        // Verify landscape heightmap/weightmap tile + ALandscapeProxy fallback + wide FName layer hash
        assert_eq!(cache.landscapes.len(), 1);
        assert_eq!(cache.landscapes[0].component_size_quads, 126);
        assert_eq!(cache.landscape_surfaces.len(), 1);
        let surf = cache.landscape_surfaces[0];
        assert_eq!(surf.proxy_ptr, BASE + proxy_off as u64);
        assert_eq!(surf.material_ptr, BASE + inst_mat_off as u64);
        assert_eq!(surf.heightmap_texture_ptr, BASE + tex_height_off as u64);
        assert_eq!(surf.weightmap_texture_count, 1);
        assert_eq!(surf.weightmap_texture_ptrs[0], BASE + tex_weight_off as u64);
        assert_eq!(surf.layer_count, 2);
        assert_eq!(cache.landscape_layers.len(), 2);
        assert_eq!(cache.landscape_layers[0].layer_name_hash, fnv1a_str("Grass_Layer"));
        assert_eq!(cache.landscape_layers[0].texture_channel, 0);
        assert_eq!(cache.landscape_layers[1].layer_name_hash, fnv1a_str("Rock_Layer"));
        assert_eq!(cache.landscape_layers[1].texture_channel, 1);

        // Verify skeletal LOD0 vertex/weight buffers + live skinning matrices (Master + MasterPoseComponent Follower)
        assert_eq!(cache.skeletal_lods.len(), 1);
        let lod0 = cache.skeletal_lods[0];
        assert_eq!(lod0.num_vertices, 2048);
        assert_eq!(lod0.vertex_stride, rs::TGPUSkinVertexFloat16Uvs_1_0_ as u32);
        assert_eq!(lod0.index_count, 6144);
        assert_eq!(lod0.index_stride, 2);
        assert_eq!(lod0.max_bone_influences, 4);
        assert_eq!(lod0.inv_bind_count, 2);

        assert_eq!(cache.skeletal.len(), 2);
        assert_eq!(cache.skeletal_skins.len(), 2);
        assert_eq!(cache.skeletal_bones.len(), 4);
        let master_skin = cache.skeletal_skins.iter().find(|s| s.component_ptr == BASE + master_skel_off as u64).unwrap();
        assert_eq!(master_skin.source_kind, ASE_SKEL_BONE_SRC_SPACE_BASES);
        assert_eq!(master_skin.bone_matrix_count, 2);
        let mb0 = cache.skeletal_bones[master_skin.bone_matrix_offset as usize];
        let mb1 = cache.skeletal_bones[master_skin.bone_matrix_offset as usize + 1];
        assert!((mb0.rows[0][3] - 5.0).abs() < 1e-4, "master bone0 tx={}", mb0.rows[0][3]);
        assert!((mb1.rows[1][3] - 15.0).abs() < 1e-4, "master bone1 ty={}", mb1.rows[1][3]);

        let follower_skin = cache.skeletal_skins.iter().find(|s| s.component_ptr == BASE + follower_skel_off as u64).unwrap();
        assert_eq!(follower_skin.source_kind, ASE_SKEL_BONE_SRC_MASTER_POSE);
        assert_eq!(follower_skin.master_pose_component_ptr, BASE + master_skel_off as u64);
        assert_eq!(follower_skin.bone_matrix_count, 2);
        let fb0 = cache.skeletal_bones[follower_skin.bone_matrix_offset as usize];
        assert!((fb0.rows[0][3] - (-10.0)).abs() < 1e-4 && (fb0.rows[1][3] - 35.0).abs() < 1e-4);

        // LiveWorldSubmission ABI-3 + LiveWorldParitySubmission borrow verification
        let parity = cache.build_parity_submission(wh, CameraSnapshot::default(), BASE, None);
        assert_eq!(parity.base.abi_version, HOST_ABI_VERSION);
        assert_eq!(parity.parity_magic, ASE_PARITY_MAGIC);
        assert_eq!(parity.materials.len, 1);
        assert_eq!(parity.textures.len, 4);
        assert_eq!(parity.texture_bytes.len, 352);
        assert_eq!(parity.landscape_surfaces.len, 1);
        assert_eq!(parity.landscape_layers.len, 2);
        assert_eq!(parity.skeletal_skins.len, 2);
        assert_eq!(parity.skeletal_bones.len, 4);
        assert_eq!(parity.skeletal_lods.len, 1);

        // Live animation update on next frame: move master bone 0 from +15 -> +40 -> skin tx = +30!
        put_ue45_transform(&mut mem, master_bones_off, [0.0, 0.0, 0.0, 1.0], [40.0, 0.0, 0.0], [1.0, 1.0, 1.0]);
        let reader2 = SliceMemory::new(BASE, &mem);
        cache.extract_incremental(&reader2, &classes, BASE + world_off as u64).expect("frame 2");
        let master_skin2 = cache.skeletal_skins.iter().find(|s| s.component_ptr == BASE + master_skel_off as u64).unwrap();
        let mb0_frame2 = cache.skeletal_bones[master_skin2.bone_matrix_offset as usize];
        assert!((mb0_frame2.rows[0][3] - 30.0).abs() < 1e-4, "animated frame2 tx={}", mb0_frame2.rows[0][3]);
    }
}

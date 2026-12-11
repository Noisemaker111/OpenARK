// extract.rs — Zero-allocation, null-safe, bounds-checked UE 5.8.3 scene-extraction readers producing flat POD descriptors for ark-vk-renderer and ark-subsystems.

use crate::layout::{BoolBitfield, CLIENT_98_15_LAYOUT, SceneExtractorLayout};

/// Minimum valid Windows x64 user-mode virtual address (`64 KiB` null-guard region).
const MIN_USER_ADDR: u64 = 0x0000_0000_0001_0000;
/// Maximum canonical Windows x64 user-mode virtual address (`128 TiB` boundary).
const MAX_USER_ADDR: u64 = 0x0000_7FFF_FFFF_0000;
/// Hard safety cap on any single extracted array count (prevents corrupted memory from causing runaway loops).
pub const MAX_SAFE_ARRAY_ELEMENTS: usize = 1 << 20;

/// Checks whether a Win64 virtual address is non-null, canonical user-space, and does not wrap over `len` bytes.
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

/// Abstract memory reader enabling identical extraction logic for both live in-process memory and offline byte-slice unit tests.
pub trait MemoryReader {
    /// Copies `dst.len()` bytes starting at virtual address `addr` into `dst`, returning `false` on null/out-of-bounds.
    fn read_bytes(&self, addr: u64, dst: &mut [u8]) -> bool;

    #[inline]
    fn read_u8(&self, addr: u64) -> Option<u8> {
        let mut b = [0u8; 1];
        self.read_bytes(addr, &mut b).then_some(b[0])
    }

    #[inline]
    fn read_i32(&self, addr: u64) -> Option<i32> {
        let mut b = [0u8; 4];
        self.read_bytes(addr, &mut b)
            .then(|| i32::from_le_bytes(b))
    }

    #[inline]
    fn read_f32(&self, addr: u64) -> Option<f32> {
        let mut b = [0u8; 4];
        self.read_bytes(addr, &mut b)
            .then(|| f32::from_le_bytes(b))
    }

    #[inline]
    fn read_u64(&self, addr: u64) -> Option<u64> {
        let mut b = [0u8; 8];
        self.read_bytes(addr, &mut b)
            .then(|| u64::from_le_bytes(b))
    }

    #[inline]
    fn read_f64(&self, addr: u64) -> Option<f64> {
        let mut b = [0u8; 8];
        self.read_bytes(addr, &mut b)
            .then(|| f64::from_le_bytes(b))
    }

    #[inline]
    fn read_bool_bitfield(&self, base: u64, bf: BoolBitfield) -> Option<bool> {
        let addr = base.checked_add(bf.byte_offset as u64)?;
        Some((self.read_u8(addr)? & bf.mask) != 0)
    }

    /// Reads an Unreal `TArray<T>` header (`Data: u64`, `Num: i32`, `Max: i32`), rejecting negative/corrupted counts.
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

/// Offline bounds-checked slice memory adapter for zero-allocation unit tests.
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

/// Read live engine memory through Windows so inaccessible and partially mapped ranges fail closed.
/// Use a GameThread hook to keep the inspected world and its components coherent.
#[derive(Debug, Clone, Copy, Default)]
pub struct RawProcessMemory;

impl MemoryReader for RawProcessMemory {
    #[inline]
    fn read_bytes(&self, addr: u64, dst: &mut [u8]) -> bool {
        if dst.is_empty() {
            return true;
        }
        if !is_valid_user_range(addr, dst.len()) {
            return false;
        }
        #[cfg(windows)]
        {
            use core::ffi::c_void;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetCurrentProcess() -> *mut c_void;
                fn ReadProcessMemory(
                    process: *mut c_void,
                    address: *const c_void,
                    buffer: *mut c_void,
                    len: usize,
                    read: *mut usize,
                ) -> i32;
            }
            let mut read = 0;
            let ok = unsafe {
                ReadProcessMemory(
                    GetCurrentProcess(), addr as *const c_void,
                    dst.as_mut_ptr().cast(), dst.len(), &mut read,
                )
            };
            ok != 0 && read == dst.len()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

/// Decoded UE5 `TArray<T>` header.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TArrayHeader {
    pub data: u64,
    pub num: u32,
    pub max: u32,
}

/// Flat POD representation of UE 5.8.3 LWC double-precision `FTransform` (96 bytes in engine memory).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TransformPod {
    pub rotation_xyzw: [f64; 4],
    pub translation_xyz: [f64; 3],
    pub scale_xyz: [f64; 3],
}

impl TransformPod {
    /// Converts LWC `f64` world translation into camera-relative `f32` coordinates for GPU instance buffers (zero jitter at 8 km+ ARK map extents).
    #[inline]
    pub fn to_camera_relative_f32(self, camera_origin: [f64; 3]) -> ([f32; 4], [f32; 3], [f32; 3]) {
        let q = [
            self.rotation_xyzw[0] as f32,
            self.rotation_xyzw[1] as f32,
            self.rotation_xyzw[2] as f32,
            self.rotation_xyzw[3] as f32,
        ];
        let t = [
            (self.translation_xyz[0] - camera_origin[0]) as f32,
            (self.translation_xyz[1] - camera_origin[1]) as f32,
            (self.translation_xyz[2] - camera_origin[2]) as f32,
        ];
        let s = [
            self.scale_xyz[0] as f32,
            self.scale_xyz[1] as f32,
            self.scale_xyz[2] as f32,
        ];
        (q, t, s)
    }
}

/// Flat POD header extracted from `UWorld`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WorldSnapshotHeader {
    pub world_ptr: u64,
    pub persistent_level_ptr: u64,
    pub levels_data_ptr: u64,
    pub level_count: u32,
    pub _pad0: u32,
    pub scene_ptr: u64,
    pub physics_scene_ptr: u64,
    pub net_driver_ptr: u64,
    pub time_seconds: f64,
}

/// Flat POD descriptor extracted from `UStaticMeshComponent`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StaticMeshInstancePod {
    pub component_ptr: u64,
    pub static_mesh_ptr: u64,
    pub transform: TransformPod,
    pub bounds_scale: f32,
    pub visibility_id: i32,
    pub visible: u8,
    pub hidden_in_game: u8,
    pub _pad: [u8; 6],
}

/// `SkeletalMeshPod::_pad` flag bits packed from `UPrimitiveComponent` (`+0x2E4`).
pub const SKEL_FLAG_OWNER_NO_SEE: u8 = 0x01;
pub const SKEL_FLAG_ONLY_OWNER_SEE: u8 = 0x02;

/// Flat POD descriptor extracted from `USkeletalMeshComponent` (including double-buffered bone transform pointer).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SkeletalMeshPod {
    pub component_ptr: u64,
    pub skinned_asset_ptr: u64,
    pub anim_instance_ptr: u64,
    pub transform: TransformPod,
    pub bone_buffer_ptr: u64,
    pub bone_count: u32,
    pub read_buffer_index: u32,
    pub global_anim_rate_scale: f32,
    pub vis_based_anim_tick_opt: u8,
    pub visible: u8,
    pub hidden_in_game: u8,
    pub _pad: u8,
}

/// Flat POD batch header extracted from `UInstancedStaticMeshComponent`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct InstancedStaticMeshBatchPod {
    pub component_ptr: u64,
    pub static_mesh_ptr: u64,
    pub transform: TransformPod,
    pub instance_data_ptr: u64,
    pub instance_count: u32,
    pub custom_data_floats: u32,
    pub custom_data_ptr: u64,
    pub custom_data_len: u32,
    pub visible: u8,
    pub hidden_in_game: u8,
    pub _pad: [u8; 2],
}

/// Flat POD descriptor extracted from `ULightComponent` / `ULocalLightComponent` / `UDirectionalLightComponent` / `USpotLightComponent`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LightPod {
    pub component_ptr: u64,
    pub transform: TransformPod,
    pub intensity: f32,
    pub color_bgra: [u8; 4],
    pub color_linear: [f32; 4],
    pub temperature: f32,
    pub attenuation_radius: f32,
    pub inner_cone_angle: f32,
    pub outer_cone_angle: f32,
    pub light_source_angle: f32,
    pub cast_shadows: u8,
    pub use_temperature: u8,
    pub visible: u8,
    pub _pad: u8,
}

/// Flat POD descriptor extracted from `ULandscapeComponent`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LandscapeTilePod {
    pub component_ptr: u64,
    pub heightmap_texture_ptr: u64,
    pub transform: TransformPod,
    pub section_base_x: i32,
    pub section_base_y: i32,
    pub component_size_quads: i32,
    pub subsection_size_quads: i32,
    pub num_subsections: i32,
    pub _pad0: i32,
    pub heightmap_scale_bias: [f64; 4],
    pub weightmap_scale_bias: [f64; 4],
}

/// Zero-allocation, bounds-checked scene extractor parameterized over any `MemoryReader`.
#[derive(Debug, Clone, Copy)]
pub struct SceneExtractor<'a, R: MemoryReader> {
    reader: &'a R,
    layout: &'a SceneExtractorLayout,
}

impl<'a, R: MemoryReader> SceneExtractor<'a, R> {
    #[inline]
    pub const fn new(reader: &'a R, layout: &'a SceneExtractorLayout) -> Self {
        Self { reader, layout }
    }

    #[inline]
    pub const fn client_98_15(reader: &'a R) -> Self {
        Self::new(reader, &CLIENT_98_15_LAYOUT)
    }

    /// Reads an LWC 96-byte `FTransform` at `addr` without heap allocation.
    pub fn read_ftransform(&self, addr: u64) -> Option<TransformPod> {
        let mut buf = [0u8; 96];
        if !self.reader.read_bytes(addr, &mut buf) {
            return None;
        }
        let f64_at = |off: usize| -> f64 {
            f64::from_le_bytes([
                buf[off],
                buf[off + 1],
                buf[off + 2],
                buf[off + 3],
                buf[off + 4],
                buf[off + 5],
                buf[off + 6],
                buf[off + 7],
            ])
        };
        Some(TransformPod {
            rotation_xyzw: [f64_at(0), f64_at(8), f64_at(16), f64_at(24)],
            translation_xyz: [f64_at(32), f64_at(40), f64_at(48)],
            scale_xyz: [f64_at(64), f64_at(72), f64_at(80)],
        })
    }

    /// Reads a 32-byte `FVector4d` at `addr`.
    fn read_fvector4d(&self, addr: u64) -> Option<[f64; 4]> {
        let mut buf = [0u8; 32];
        if !self.reader.read_bytes(addr, &mut buf) {
            return None;
        }
        let f64_at = |off: usize| -> f64 {
            f64::from_le_bytes([
                buf[off],
                buf[off + 1],
                buf[off + 2],
                buf[off + 3],
                buf[off + 4],
                buf[off + 5],
                buf[off + 6],
                buf[off + 7],
            ])
        };
        Some([f64_at(0), f64_at(8), f64_at(16), f64_at(24)])
    }

    /// Reads `UWorld` header fields (`PersistentLevel`, `Levels`, `Scene`, `PhysicsScene`, `NetDriver`, `TimeSeconds`).
    pub fn read_world(&self, world_ptr: u64) -> Option<WorldSnapshotHeader> {
        if world_ptr == 0 {
            return None;
        }
        let l = self.layout;
        let persistent_level_ptr = self
            .reader
            .read_u64(world_ptr.checked_add(l.world_persistent_level as u64)?)?;
        let levels = self
            .reader
            .read_tarray_header(world_ptr.checked_add(l.world_levels as u64)?)?;
        let scene_ptr = self
            .reader
            .read_u64(world_ptr.checked_add(l.world_scene as u64)?)?;
        let physics_scene_ptr = self
            .reader
            .read_u64(world_ptr.checked_add(l.world_physics_scene as u64)?)?;
        let net_driver_ptr = self
            .reader
            .read_u64(world_ptr.checked_add(l.world_net_driver as u64)?)?;
        let time_seconds = self
            .reader
            .read_f64(world_ptr.checked_add(l.world_time_seconds as u64)?)?;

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

    /// Copies up to `out.len()` non-null `ULevel*` pointers from `UWorld::Levels` into `out` (zero allocations).
    pub fn read_world_levels_into(&self, world: &WorldSnapshotHeader, out: &mut [u64]) -> usize {
        if world.levels_data_ptr == 0 || world.level_count == 0 || out.is_empty() {
            return 0;
        }
        let count = (world.level_count as usize).min(out.len());
        let mut written = 0usize;
        for i in 0..count {
            let Some(addr) = world.levels_data_ptr.checked_add((i * 8) as u64) else {
                break;
            };
            if let Some(ptr) = self.reader.read_u64(addr) {
                if ptr != 0 {
                    out[written] = ptr;
                    written += 1;
                }
            } else {
                break;
            }
        }
        written
    }

    /// Copies up to `out.len()` non-null `AActor*` pointers from `ULevel::Actors` into `out` (zero allocations).
    pub fn read_level_actors_into(&self, level_ptr: u64, out: &mut [u64]) -> usize {
        if level_ptr == 0 || out.is_empty() {
            return 0;
        }
        let Some(arr_addr) = level_ptr.checked_add(self.layout.level_actors as u64) else {
            return 0;
        };
        let Some(hdr) = self.reader.read_tarray_header(arr_addr) else {
            return 0;
        };
        if hdr.data == 0 || hdr.num == 0 {
            return 0;
        }
        let count = (hdr.num as usize).min(out.len());
        let mut written = 0usize;
        for i in 0..count {
            let Some(addr) = hdr.data.checked_add((i * 8) as u64) else {
                break;
            };
            if let Some(actor_ptr) = self.reader.read_u64(addr) {
                if actor_ptr != 0 {
                    out[written] = actor_ptr;
                    written += 1;
                }
            } else {
                break;
            }
        }
        written
    }

    /// Extracts a `StaticMeshInstancePod` from a `UStaticMeshComponent*`.
    pub fn read_static_mesh_component(&self, comp_ptr: u64) -> Option<StaticMeshInstancePod> {
        if comp_ptr == 0 {
            return None;
        }
        let l = self.layout;
        let transform =
            self.read_ftransform(comp_ptr.checked_add(l.scene_component_to_world as u64)?)?;
        let static_mesh_ptr = self
            .reader
            .read_u64(comp_ptr.checked_add(l.static_mesh_asset as u64)?)?;
        let bounds_scale = self
            .reader
            .read_f32(comp_ptr.checked_add(l.prim_bounds_scale as u64)?)?;
        let visibility_id = self
            .reader
            .read_i32(comp_ptr.checked_add(l.prim_visibility_id as u64)?)?;
        let visible = self.reader.read_bool_bitfield(comp_ptr, l.scene_b_visible)?;
        let hidden_in_game = self
            .reader
            .read_bool_bitfield(comp_ptr, l.scene_b_hidden_in_game)?;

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

    /// Extracts a `SkeletalMeshPod` (including active double-buffered component-space bone array) from `USkeletalMeshComponent*`.
    pub fn read_skeletal_mesh_component(&self, comp_ptr: u64) -> Option<SkeletalMeshPod> {
        if comp_ptr == 0 {
            return None;
        }
        let l = self.layout;
        let transform =
            self.read_ftransform(comp_ptr.checked_add(l.scene_component_to_world as u64)?)?;
        let skel_mesh = self
            .reader
            .read_u64(comp_ptr.checked_add(l.skinned_skeletal_mesh as u64)?)?;
        let skinned_asset = self
            .reader
            .read_u64(comp_ptr.checked_add(l.skinned_asset as u64)?)?;
        let resolved_asset = if skel_mesh != 0 {
            skel_mesh
        } else {
            skinned_asset
        };

        let read_idx = self
            .reader
            .read_i32(comp_ptr.checked_add(l.skinned_current_read_transforms as u64)?)?;
        if !(0..=1).contains(&read_idx) {
            return None;
        }
        let buf_hdr_off = l.skinned_bone_transforms_array + (read_idx as usize) * 16;
        let mut bone_hdr = self
            .reader
            .read_tarray_header(comp_ptr.checked_add(buf_hdr_off as u64)?)?;
        if bone_hdr.num == 0 || bone_hdr.data == 0 {
            let alt_off = l.skinned_bone_transforms_array + ((read_idx ^ 1) as usize) * 16;
            if let Some(alt_hdr) = self
                .reader
                .read_tarray_header(comp_ptr.checked_add(alt_off as u64)?)
            {
                if alt_hdr.num > 0 && alt_hdr.data != 0 {
                    bone_hdr = alt_hdr;
                }
            }
        }
        // Fallback to TempComponentSpaceTransforms (+0x1040, verified at client 0x02D23487) if swapped mid-eval.
        if bone_hdr.num == 0 || bone_hdr.data == 0 {
            if let Some(tmp_hdr) = self
                .reader
                .read_tarray_header(comp_ptr.checked_add(0x1040)?)
            {
                if tmp_hdr.num > 0 && tmp_hdr.num <= 1024 && tmp_hdr.data != 0 {
                    bone_hdr = tmp_hdr;
                }
            }
        }
        let anim_instance_ptr = self
            .reader
            .read_u64(comp_ptr.checked_add(l.skel_anim_script_instance as u64)?)?;
        let global_anim_rate_scale = self
            .reader
            .read_f32(comp_ptr.checked_add(l.skel_global_anim_rate_scale as u64)?)?;
        let vis_based_anim_tick_opt = self
            .reader
            .read_u8(comp_ptr.checked_add(l.skinned_vis_based_anim_tick_opt as u64)?)?;
        let visible = self.reader.read_bool_bitfield(comp_ptr, l.scene_b_visible)?;
        let hidden_in_game = self
            .reader
            .read_bool_bitfield(comp_ptr, l.scene_b_hidden_in_game)?;
        let owner_no_see = self
            .reader
            .read_bool_bitfield(comp_ptr, l.prim_b_owner_no_see)
            .unwrap_or(false);
        let only_owner_see = self
            .reader
            .read_bool_bitfield(comp_ptr, l.prim_b_only_owner_see)
            .unwrap_or(false);
        let mut flags = 0u8;
        if owner_no_see {
            flags |= SKEL_FLAG_OWNER_NO_SEE;
        }
        if only_owner_see {
            flags |= SKEL_FLAG_ONLY_OWNER_SEE;
        }

        Some(SkeletalMeshPod {
            component_ptr: comp_ptr,
            skinned_asset_ptr: resolved_asset,
            anim_instance_ptr,
            transform,
            bone_buffer_ptr: bone_hdr.data,
            bone_count: bone_hdr.num,
            read_buffer_index: read_idx as u32,
            global_anim_rate_scale,
            vis_based_anim_tick_opt,
            visible: u8::from(visible),
            hidden_in_game: u8::from(hidden_in_game),
            _pad: flags,
        })
    }

    /// Copies up to `out.len()` component-space bone `TransformPod`s from an extracted `SkeletalMeshPod` without allocation.
    pub fn read_bone_transforms_into(
        &self,
        skel: &SkeletalMeshPod,
        out: &mut [TransformPod],
    ) -> usize {
        if skel.bone_buffer_ptr == 0 || skel.bone_count == 0 || out.is_empty() {
            return 0;
        }
        let count = (skel.bone_count as usize).min(out.len());
        let mut written = 0usize;
        for i in 0..count {
            let Some(addr) = skel.bone_buffer_ptr.checked_add((i * 96) as u64) else {
                break;
            };
            if let Some(t) = self.read_ftransform(addr) {
                out[written] = t;
                written += 1;
            } else {
                break;
            }
        }
        written
    }

    /// Extracts an `InstancedStaticMeshBatchPod` from `UInstancedStaticMeshComponent*`.
    pub fn read_ism_component(&self, comp_ptr: u64) -> Option<InstancedStaticMeshBatchPod> {
        if comp_ptr == 0 {
            return None;
        }
        let l = self.layout;
        let transform =
            self.read_ftransform(comp_ptr.checked_add(l.scene_component_to_world as u64)?)?;
        let static_mesh_ptr = self
            .reader
            .read_u64(comp_ptr.checked_add(l.static_mesh_asset as u64)?)?;
        let inst_hdr = self
            .reader
            .read_tarray_header(comp_ptr.checked_add(l.ism_per_instance_data as u64)?)?;
        let custom_floats = self
            .reader
            .read_i32(comp_ptr.checked_add(l.ism_num_custom_data_floats as u64)?)?;
        if custom_floats < 0 {
            return None;
        }
        let custom_hdr = self
            .reader
            .read_tarray_header(comp_ptr.checked_add(l.ism_per_instance_custom_data as u64)?)?;
        let visible = self.reader.read_bool_bitfield(comp_ptr, l.scene_b_visible)?;
        let hidden_in_game = self
            .reader
            .read_bool_bitfield(comp_ptr, l.scene_b_hidden_in_game)?;

        Some(InstancedStaticMeshBatchPod {
            component_ptr: comp_ptr,
            static_mesh_ptr,
            transform,
            instance_data_ptr: inst_hdr.data,
            instance_count: inst_hdr.num,
            custom_data_floats: custom_floats as u32,
            custom_data_ptr: custom_hdr.data,
            custom_data_len: custom_hdr.num,
            visible: u8::from(visible),
            hidden_in_game: u8::from(hidden_in_game),
            _pad: [0; 2],
        })
    }

    /// Copies up to `out.len()` 4x4 `f32` instance matrices from `PerInstanceSMData` without allocation.
    pub fn read_ism_matrices_into(
        &self,
        batch: &InstancedStaticMeshBatchPod,
        out: &mut [[f32; 16]],
    ) -> usize {
        if batch.instance_data_ptr == 0 || batch.instance_count == 0 || out.is_empty() {
            return 0;
        }
        let stride = self.layout.ism_instance_stride;
        let count = (batch.instance_count as usize).min(out.len());
        let mut raw = [0u8; 64];
        let mut written = 0usize;
        for i in 0..count {
            let Some(addr) = batch.instance_data_ptr.checked_add((i * stride) as u64) else {
                break;
            };
            if !self.reader.read_bytes(addr, &mut raw) {
                break;
            }
            let mut m = [0.0f32; 16];
            for (k, slot) in m.iter_mut().enumerate() {
                let o = k * 4;
                *slot = f32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
            }
            out[written] = m;
            written += 1;
        }
        written
    }

    /// Extracts a `LightPod` from `ULightComponent*` (optional derived local/spot/directional parameters read cleanly when in range).
    pub fn read_light_component(&self, comp_ptr: u64) -> Option<LightPod> {
        if comp_ptr == 0 {
            return None;
        }
        let l = self.layout;
        let transform =
            self.read_ftransform(comp_ptr.checked_add(l.scene_component_to_world as u64)?)?;
        let intensity = self
            .reader
            .read_f32(comp_ptr.checked_add(l.light_intensity as u64)?)?;
        let mut color_bgra = [0u8; 4];
        if !self
            .reader
            .read_bytes(comp_ptr.checked_add(l.light_color as u64)?, &mut color_bgra)
        {
            return None;
        }
        let mut lin_raw = [0u8; 16];
        if !self.reader.read_bytes(
            comp_ptr.checked_add(l.light_color_intensity as u64)?,
            &mut lin_raw,
        ) {
            return None;
        }
        let f32_at = |o: usize| {
            f32::from_le_bytes([lin_raw[o], lin_raw[o + 1], lin_raw[o + 2], lin_raw[o + 3]])
        };
        let color_linear = [f32_at(0), f32_at(4), f32_at(8), f32_at(12)];
        let cast_shadows = self
            .reader
            .read_bool_bitfield(comp_ptr, l.light_cast_shadows)?;
        let temperature = self
            .reader
            .read_f32(comp_ptr.checked_add(l.light_temperature as u64)?)?;
        let use_temperature = self
            .reader
            .read_bool_bitfield(comp_ptr, l.light_b_use_temperature)?;
        let visible = self.reader.read_bool_bitfield(comp_ptr, l.scene_b_visible)?;

        let attenuation_radius = comp_ptr
            .checked_add(l.local_light_attenuation_radius as u64)
            .and_then(|a| self.reader.read_f32(a))
            .unwrap_or(0.0);
        let inner_cone_angle = comp_ptr
            .checked_add(l.spot_light_inner_cone as u64)
            .and_then(|a| self.reader.read_f32(a))
            .unwrap_or(0.0);
        let outer_cone_angle = comp_ptr
            .checked_add(l.spot_light_outer_cone as u64)
            .and_then(|a| self.reader.read_f32(a))
            .unwrap_or(0.0);
        let light_source_angle = comp_ptr
            .checked_add(l.dir_light_source_angle as u64)
            .and_then(|a| self.reader.read_f32(a))
            .unwrap_or(0.0);

        Some(LightPod {
            component_ptr: comp_ptr,
            transform,
            intensity,
            color_bgra,
            color_linear,
            temperature,
            attenuation_radius,
            inner_cone_angle,
            outer_cone_angle,
            light_source_angle,
            cast_shadows: u8::from(cast_shadows),
            use_temperature: u8::from(use_temperature),
            visible: u8::from(visible),
            _pad: 0,
        })
    }

    /// Extracts a `LandscapeTilePod` from `ULandscapeComponent*`.
    pub fn read_landscape_component(&self, comp_ptr: u64) -> Option<LandscapeTilePod> {
        if comp_ptr == 0 {
            return None;
        }
        let l = self.layout;
        let transform =
            self.read_ftransform(comp_ptr.checked_add(l.scene_component_to_world as u64)?)?;
        let section_base_x = self
            .reader
            .read_i32(comp_ptr.checked_add(l.landscape_comp_section_base_x as u64)?)?;
        let section_base_y = self
            .reader
            .read_i32(comp_ptr.checked_add(l.landscape_comp_section_base_y as u64)?)?;
        let component_size_quads = self
            .reader
            .read_i32(comp_ptr.checked_add(l.landscape_comp_size_quads as u64)?)?;
        let subsection_size_quads = self
            .reader
            .read_i32(comp_ptr.checked_add(l.landscape_comp_subsection_size_quads as u64)?)?;
        let num_subsections = self
            .reader
            .read_i32(comp_ptr.checked_add(l.landscape_comp_num_subsections as u64)?)?;
        let weightmap_scale_bias = self
            .read_fvector4d(comp_ptr.checked_add(l.landscape_comp_weightmap_scale_bias as u64)?)?;
        let heightmap_scale_bias = self
            .read_fvector4d(comp_ptr.checked_add(l.landscape_comp_heightmap_scale_bias as u64)?)?;
        let heightmap_texture_ptr = self
            .reader
            .read_u64(comp_ptr.checked_add(l.landscape_comp_heightmap_texture as u64)?)?;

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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u64(buf: &mut [u8], off: usize, v: u64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
    fn put_i32(buf: &mut [u8], off: usize, v: i32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_f32(buf: &mut [u8], off: usize, v: f32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_f64(buf: &mut [u8], off: usize, v: f64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
    fn put_transform(buf: &mut [u8], off: usize, t: TransformPod) {
        for i in 0..4 {
            put_f64(buf, off + i * 8, t.rotation_xyzw[i]);
        }
        for i in 0..3 {
            put_f64(buf, off + 32 + i * 8, t.translation_xyz[i]);
        }
        for i in 0..3 {
            put_f64(buf, off + 64 + i * 8, t.scale_xyz[i]);
        }
    }

    #[test]
    fn extract_world_static_skeletal_ism_light_landscape_zero_alloc() {
        const BASE: u64 = 0x0000_0001_0000_0000;
        let mut mem = vec![0u8; 0x8000];
        let l = CLIENT_98_15_LAYOUT;

        // 1. World at BASE + 0x0000
        let world_ptr = BASE;
        let level_ptr = BASE + 0x1000;
        let levels_arr_ptr = BASE + 0x0E00;
        put_u64(&mut mem, l.world_persistent_level, level_ptr);
        put_u64(&mut mem, l.world_net_driver, BASE + 0x1800);
        put_u64(&mut mem, l.world_levels, levels_arr_ptr);
        put_i32(&mut mem, l.world_levels + 8, 1);
        put_i32(&mut mem, l.world_levels + 12, 4);
        put_u64(&mut mem, 0x0E00, level_ptr);
        put_u64(&mut mem, l.world_scene, BASE + 0x1900);
        put_u64(&mut mem, l.world_physics_scene, BASE + 0x1A00);
        put_f64(&mut mem, l.world_time_seconds, 1234.5);

        // Level actors array
        let actors_arr_ptr = BASE + 0x1400;
        put_u64(&mut mem, 0x1000 + l.level_actors, actors_arr_ptr);
        put_i32(&mut mem, 0x1000 + l.level_actors + 8, 2);
        put_i32(&mut mem, 0x1000 + l.level_actors + 12, 2);
        put_u64(&mut mem, 0x1400, BASE + 0x2000);
        put_u64(&mut mem, 0x1408, BASE + 0x3000);

        // 2. SkeletalMeshComponent at BASE + 0x2000 (double-buffered index = 1)
        let skel_off = 0x2000;
        let skel_xform = TransformPod {
            rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
            translation_xyz: [100000.0, -50000.0, 250.5],
            scale_xyz: [1.0, 1.0, 1.0],
        };
        put_transform(&mut mem, skel_off + l.scene_component_to_world, skel_xform);
        mem[skel_off + l.scene_b_visible.byte_offset] |= l.scene_b_visible.mask;
        put_u64(&mut mem, skel_off + l.skinned_skeletal_mesh, BASE + 0x2F00);
        put_i32(&mut mem, skel_off + l.skinned_current_read_transforms, 1);
        // Active bone buffer at index 1 (+0x7B0) pointing to BASE + 0x3800 with 2 bones
        let bone_buf_ptr = BASE + 0x3800;
        put_u64(&mut mem, skel_off + l.skinned_bone_transforms_array + 16, bone_buf_ptr);
        put_i32(&mut mem, skel_off + l.skinned_bone_transforms_array + 24, 2);
        put_i32(&mut mem, skel_off + l.skinned_bone_transforms_array + 28, 2);
        put_u64(&mut mem, skel_off + l.skel_anim_script_instance, BASE + 0x2F80);
        put_f32(&mut mem, skel_off + l.skel_global_anim_rate_scale, 1.25);
        mem[skel_off + l.skinned_vis_based_anim_tick_opt] = 3;
        put_transform(&mut mem, 0x3800, skel_xform);
        put_transform(
            &mut mem,
            0x3800 + 96,
            TransformPod {
                rotation_xyzw: [0.0, 0.0, 0.7071, 0.7071],
                translation_xyz: [0.0, 0.0, 90.0],
                scale_xyz: [1.0, 1.0, 1.0],
            },
        );

        // 3. InstancedStaticMeshComponent at BASE + 0x4000
        let ism_off = 0x4000;
        put_transform(&mut mem, ism_off + l.scene_component_to_world, skel_xform);
        mem[ism_off + l.scene_b_visible.byte_offset] |= l.scene_b_visible.mask;
        put_u64(&mut mem, ism_off + l.static_mesh_asset, BASE + 0x4F00);
        let ism_data_ptr = BASE + 0x4C00;
        put_u64(&mut mem, ism_off + l.ism_per_instance_data, ism_data_ptr);
        put_i32(&mut mem, ism_off + l.ism_per_instance_data + 8, 1);
        put_i32(&mut mem, ism_off + l.ism_per_instance_data + 12, 1);
        put_f32(&mut mem, 0x4C00, 1.0);
        put_f32(&mut mem, 0x4C00 + 20, 1.0);
        put_f32(&mut mem, 0x4C00 + 40, 1.0);
        put_f32(&mut mem, 0x4C00 + 60, 1.0);

        // 4. LightComponent at BASE + 0x5000
        let light_off = 0x5000;
        put_transform(&mut mem, light_off + l.scene_component_to_world, skel_xform);
        mem[light_off + l.scene_b_visible.byte_offset] |= l.scene_b_visible.mask;
        put_f32(&mut mem, light_off + l.light_intensity, 10.0);
        put_f32(&mut mem, light_off + l.light_color_intensity, 1.0);
        put_f32(&mut mem, light_off + l.light_color_intensity + 4, 0.9);
        put_f32(&mut mem, light_off + l.light_color_intensity + 8, 0.8);
        put_f32(&mut mem, light_off + l.light_color_intensity + 12, 1.0);
        mem[light_off + l.light_color..light_off + l.light_color + 4]
            .copy_from_slice(&[200, 220, 255, 255]);
        mem[light_off + l.light_cast_shadows.byte_offset] |= l.light_cast_shadows.mask;
        put_f32(&mut mem, light_off + l.light_temperature, 6500.0);
        put_f32(&mut mem, light_off + l.local_light_attenuation_radius, 2500.0);

        // 5. LandscapeComponent at BASE + 0x6000
        let land_off = 0x6000;
        put_transform(&mut mem, land_off + l.scene_component_to_world, skel_xform);
        put_i32(&mut mem, land_off + l.landscape_comp_section_base_x, 126);
        put_i32(&mut mem, land_off + l.landscape_comp_section_base_y, 252);
        put_i32(&mut mem, land_off + l.landscape_comp_size_quads, 126);
        put_i32(&mut mem, land_off + l.landscape_comp_subsection_size_quads, 63);
        put_i32(&mut mem, land_off + l.landscape_comp_num_subsections, 2);
        put_f64(&mut mem, land_off + l.landscape_comp_heightmap_scale_bias, 0.5);
        put_u64(&mut mem, land_off + l.landscape_comp_heightmap_texture, BASE + 0x6F00);

        let reader = SliceMemory::new(BASE, &mem);
        let ex = SceneExtractor::client_98_15(&reader);

        // Null-safety checks
        assert!(ex.read_world(0).is_none());
        assert!(ex.read_static_mesh_component(0).is_none());
        assert!(ex.read_skeletal_mesh_component(0).is_none());
        assert!(ex.read_ism_component(0).is_none());
        assert!(ex.read_light_component(0).is_none());
        assert!(ex.read_landscape_component(0).is_none());

        // World + levels + actors
        let w = ex.read_world(world_ptr).expect("world");
        assert_eq!(w.persistent_level_ptr, level_ptr);
        assert_eq!(w.scene_ptr, BASE + 0x1900);
        assert_eq!(w.physics_scene_ptr, BASE + 0x1A00);
        assert_eq!(w.level_count, 1);
        assert!((w.time_seconds - 1234.5).abs() < 1e-9);

        let mut levels_out = [0u64; 4];
        assert_eq!(ex.read_world_levels_into(&w, &mut levels_out), 1);
        assert_eq!(levels_out[0], level_ptr);

        let mut actors_out = [0u64; 4];
        assert_eq!(ex.read_level_actors_into(level_ptr, &mut actors_out), 2);
        assert_eq!(actors_out[0], BASE + 0x2000);

        // Skeletal + bone transforms
        let skel = ex.read_skeletal_mesh_component(BASE + skel_off as u64).expect("skel");
        assert_eq!(skel.bone_count, 2);
        assert_eq!(skel.read_buffer_index, 1);
        assert_eq!(skel.skinned_asset_ptr, BASE + 0x2F00);
        assert_eq!(skel.global_anim_rate_scale, 1.25);
        let mut bones = [TransformPod::default(); 4];
        assert_eq!(ex.read_bone_transforms_into(&skel, &mut bones), 2);
        assert_eq!(bones[1].translation_xyz[2], 90.0);

        // ISM + matrix batch
        let ism = ex.read_ism_component(BASE + ism_off as u64).expect("ism");
        assert_eq!(ism.instance_count, 1);
        let mut mats = [[0.0f32; 16]; 2];
        assert_eq!(ex.read_ism_matrices_into(&ism, &mut mats), 1);
        assert_eq!(mats[0][0], 1.0);
        assert_eq!(mats[0][15], 1.0);

        // Light
        let light = ex.read_light_component(BASE + light_off as u64).expect("light");
        assert_eq!(light.intensity, 10.0);
        assert_eq!(light.cast_shadows, 1);
        assert_eq!(light.attenuation_radius, 2500.0);

        // Landscape
        let tile = ex.read_landscape_component(BASE + land_off as u64).expect("landscape");
        assert_eq!(tile.section_base_x, 126);
        assert_eq!(tile.section_base_y, 252);
        assert_eq!(tile.num_subsections, 2);
        assert_eq!(tile.heightmap_texture_ptr, BASE + 0x6F00);

        // LWC camera-relative precision check
        let (_, rel_t, _) = skel_xform.to_camera_relative_f32([100000.0, -50000.0, 250.0]);
        assert!((rel_t[2] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn canonical_user_range_rejects_null_kernel_and_wrap() {
        assert!(!is_valid_user_range(0, 8));
        assert!(!is_valid_user_range(0x1000, 8));
        assert!(!is_valid_user_range(0xFFFF_8000_0000_0000, 8));
        assert!(!is_valid_user_range(MAX_USER_ADDR - 4, 8));
        assert!(is_valid_user_range(0x0000_0001_4000_0000, 64));
    }
}

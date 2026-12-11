// lib.rs — Auto-generated, zero-dependency, compile-checked UE 5.8.3 Client SDK for ArkAscended.exe.
// Unifies:
// 1. Reflected UClass/FProperty/UFunction/CVar accessors (`generated::*`, produced by `ark-sdk-gen --target client`).
// 2. Non-reflected C++ render-struct byte offsets (`render_structs::*`, verified & emitted by `asatool verify client-render --emit-rust`).

use core::marker::PhantomData;

pub mod generated;
pub mod render_structs;

pub use generated::{
    classes, cvars, ufuncs, CLIENT_EXE_SIZE, CLIENT_EXE_TIMESTAMP, GENERATED_CLASS_COUNT, GENERATED_CLIENT_CVAR_COUNT,
    GENERATED_FIELD_COUNT, GENERATED_SERVER_CVAR_COUNT, GENERATED_TYPED_ACCESSOR_COUNT, GENERATED_UFUNC_COUNT,
    SDK_CLASS_COUNT, SDK_PROP_COUNT, SDK_STRUCT_COUNT, SDK_UFUNC_COUNT, SERVER_EXE_SIZE, SERVER_EXE_TIMESTAMP,
    UE_VERSION,
};

/// UE 5.8.3 `FName` (8 bytes: `ComparisonIndex` + `Number`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FName {
    pub comparison_index: u32,
    pub number: u32,
}

/// UE 5.8.3 `FVector` (24 bytes: double-precision Large World Coordinates `x, y, z`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FVector {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

/// UE 5.8.3 `FRotator` (24 bytes: double-precision `pitch, yaw, roll`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FRotator {
    pub pitch: f64,
    pub yaw: f64,
    pub roll: f64,
}

/// UE 5.8.3 `FQuat` (32 bytes: double-precision `x, y, z, w`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FQuat {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

/// UE 5.8.3 `TArray<T>` raw header (16 bytes: `data`, `count`, `max`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TArrayRaw {
    pub data: *mut u8,
    pub count: i32,
    pub max: i32,
}

impl Default for TArrayRaw {
    fn default() -> Self {
        Self {
            data: core::ptr::null_mut(),
            count: 0,
            max: 0,
        }
    }
}

/// Read a `Copy` field at `base + offset` with null-pointer guard (`read_unaligned` for safety).
///
/// # Safety
/// Caller must ensure `base` points to a valid live UE object of at least `offset + size_of::<T>()` bytes.
#[inline]
pub unsafe fn read_field<T: Copy>(base: *const u8, offset: usize) -> Option<T> {
    if base.is_null() {
        return None;
    }
    Some(core::ptr::read_unaligned(base.add(offset) as *const T))
}

/// Write a `Copy` field at `base + offset` with null-pointer guard (`write_unaligned` for safety).
///
/// # Safety
/// Caller must ensure `base` points to a valid writable UE object of at least `offset + size_of::<T>()` bytes.
#[inline]
pub unsafe fn write_field<T: Copy>(base: *mut u8, offset: usize, value: T) -> bool {
    if base.is_null() {
        return false;
    }
    core::ptr::write_unaligned(base.add(offset) as *mut T, value);
    true
}

/// Return a pointer to an opaque/compound field at `base + offset` with null-pointer guard.
///
/// # Safety
/// Caller must ensure `base` points to a valid live UE object of at least `offset` bytes.
#[inline]
pub unsafe fn field_ptr(base: *const u8, offset: usize) -> Option<*const u8> {
    if base.is_null() {
        return None;
    }
    Some(base.add(offset))
}

/// Read a UE `BoolProperty` (supports both native C++ `bool` with `mask == 0xFF` and packed bitfields).
///
/// # Safety
/// Caller must ensure `base` points to a valid live UE object of at least `byte_offset + 1` bytes.
#[inline]
pub unsafe fn read_bool_bit(base: *const u8, byte_offset: usize, mask: u8) -> Option<bool> {
    if base.is_null() || mask == 0 {
        return None;
    }
    let byte = *base.add(byte_offset);
    Some(if mask == 0xFF { byte != 0 } else { (byte & mask) != 0 })
}

/// Write a UE `BoolProperty` (preserving neighboring bits for packed bitfields).
///
/// # Safety
/// Caller must ensure `base` points to a valid writable UE object of at least `byte_offset + 1` bytes.
#[inline]
pub unsafe fn write_bool_bit(base: *mut u8, byte_offset: usize, mask: u8, value: bool) -> bool {
    if base.is_null() || mask == 0 {
        return false;
    }
    let slot = base.add(byte_offset);
    if mask == 0xFF {
        *slot = if value { 1 } else { 0 };
    } else {
        let cur = *slot;
        *slot = if value { cur | mask } else { cur & !mask };
    }
    true
}

/// Verified UE 5.8.3 native `UFunction` descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UFuncSpec {
    pub class_name: &'static str,
    pub name: &'static str,
    pub rva: u32,
    pub flags: u32,
    pub parms_size: u16,
}

impl UFuncSpec {
    #[inline]
    pub const fn is_native(&self) -> bool {
        (self.flags & 0x0000_0400) != 0
    }

    #[inline]
    pub const fn resolve(&self, module_base: usize) -> Option<usize> {
        if module_base == 0 || self.rva == 0 {
            None
        } else {
            Some(module_base + self.rva as usize)
        }
    }
}

/// Target binary that owns a `CvarSpec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CvarTarget {
    Client,
    Server,
}

/// Runtime value type tag for erased CVar tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CvarKind {
    I32,
    F32,
    Bool,
}

/// Auto-derived Layer 1A provenance class for a UE 5.8.3 CVar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CvarProvenanceClass {
    SchedulingOrCache,
    QualityOrScalability,
    PoolBudget,
    WorldTopology,
    Experimental,
    WildcardControlled,
}

impl CvarProvenanceClass {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SchedulingOrCache => "SchedulingOrCache",
            Self::QualityOrScalability => "QualityOrScalability",
            Self::PoolBudget => "PoolBudget",
            Self::WorldTopology => "WorldTopology",
            Self::Experimental => "Experimental",
            Self::WildcardControlled => "WildcardControlled",
        }
    }

    #[inline]
    pub const fn is_tier0_safe(self) -> bool {
        matches!(self, Self::SchedulingOrCache)
    }
}

pub trait CvarProvenance: Copy + 'static {
    const CLASS: CvarProvenanceClass;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SchedulingOrCache;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct QualityOrScalability;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PoolBudget;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WorldTopology;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Experimental;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WildcardControlled;

impl CvarProvenance for SchedulingOrCache {
    const CLASS: CvarProvenanceClass = CvarProvenanceClass::SchedulingOrCache;
}
impl CvarProvenance for QualityOrScalability {
    const CLASS: CvarProvenanceClass = CvarProvenanceClass::QualityOrScalability;
}
impl CvarProvenance for PoolBudget {
    const CLASS: CvarProvenanceClass = CvarProvenanceClass::PoolBudget;
}
impl CvarProvenance for WorldTopology {
    const CLASS: CvarProvenanceClass = CvarProvenanceClass::WorldTopology;
}
impl CvarProvenance for Experimental {
    const CLASS: CvarProvenanceClass = CvarProvenanceClass::Experimental;
}
impl CvarProvenance for WildcardControlled {
    const CLASS: CvarProvenanceClass = CvarProvenanceClass::WildcardControlled;
}

#[derive(Debug, PartialEq, Eq)]
pub struct CvarSpec<T, Class: CvarProvenance> {
    pub name: &'static str,
    pub target: CvarTarget,
    pub wrapper_rva: u32,
    pub ctor_rva: u32,
    pub str_rva: u32,
    pub ref_global_rva: u32,
    pub ecvf_flags: u32,
    pub provenance_reason: &'static str,
    _marker: PhantomData<(T, Class)>,
}

impl<T, Class: CvarProvenance> Clone for CvarSpec<T, Class> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T, Class: CvarProvenance> Copy for CvarSpec<T, Class> {}

impl<T, Class: CvarProvenance> CvarSpec<T, Class> {
    pub const ICVAR_PTR_OFFSET: usize = 0x08;

    #[inline]
    pub const fn new(
        name: &'static str,
        target: CvarTarget,
        wrapper_rva: u32,
        ctor_rva: u32,
        str_rva: u32,
        ref_global_rva: u32,
        ecvf_flags: u32,
        provenance_reason: &'static str,
    ) -> Self {
        Self {
            name,
            target,
            wrapper_rva,
            ctor_rva,
            str_rva,
            ref_global_rva,
            ecvf_flags,
            provenance_reason,
            _marker: PhantomData,
        }
    }

    #[inline]
    pub const fn provenance_class(&self) -> CvarProvenanceClass {
        Class::CLASS
    }

    #[inline]
    pub const fn erased(&self, kind: CvarKind) -> AnyCvarSpec {
        AnyCvarSpec {
            name: self.name,
            target: self.target,
            kind,
            provenance: Class::CLASS,
            wrapper_rva: self.wrapper_rva,
            ctor_rva: self.ctor_rva,
            str_rva: self.str_rva,
            ref_global_rva: self.ref_global_rva,
            ecvf_flags: self.ecvf_flags,
            provenance_reason: self.provenance_reason,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnyCvarSpec {
    pub name: &'static str,
    pub target: CvarTarget,
    pub kind: CvarKind,
    pub provenance: CvarProvenanceClass,
    pub wrapper_rva: u32,
    pub ctor_rva: u32,
    pub str_rva: u32,
    pub ref_global_rva: u32,
    pub ecvf_flags: u32,
    pub provenance_reason: &'static str,
}

impl AnyCvarSpec {
    #[inline]
    pub const fn is_tier0_safe(&self) -> bool {
        self.provenance.is_tier0_safe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_sdk_identity_cvars_and_render_structs_are_locked() {
        assert_eq!(UE_VERSION, "5.8.3");
        assert_eq!(CLIENT_EXE_TIMESTAMP, 0x8B49_AECB);
        assert_eq!(CLIENT_EXE_SIZE, 0x0EE8_1000);
        assert_eq!(render_structs::CLIENT_EXE_TIMESTAMP, 0x8B49_AECB);
        assert_eq!(render_structs::CLIENT_EXE_SIZE, 0x0EE8_1000);

        // Verified client globals & non-reflected C++ render struct constants
        assert_eq!(render_structs::globals::GUOBJECT_ARRAY, 0x0DA3_F740);
        assert_eq!(render_structs::globals::FNAME_POOL, 0x0DE0_01C0);
        assert_eq!(render_structs::globals::FNAME_POOL_INITIALIZED, 0x0DDD_B92D);
        assert_eq!(render_structs::globals::GENGINE, 0x0DEF_5260);
        assert_eq!(render_structs::globals::GPIXEL_FORMATS, 0x0D9E_3980);

        assert_eq!(
            render_structs::fstatic_mesh_lod_resources::STATIC_MESH_VERTEX_BUFFER,
            0x00D0
        );
        assert_eq!(
            render_structs::fstatic_mesh_lod_resources::POSITION_VERTEX_BUFFER,
            0x0158
        );
        assert_eq!(render_structs::fstatic_mesh_lod_resources::INDEX_BUFFER, 0x01D8);
        assert_eq!(render_structs::fposition_vertex_buffer::DATA, 0x0028);
        assert_eq!(render_structs::fposition_vertex_buffer::STRIDE, 0x0030);
        assert_eq!(render_structs::fposition_vertex_buffer::NUM_VERTICES, 0x0034);
        assert_eq!(render_structs::fstatic_mesh_vertex_buffer::NUM_TEXCOORDS, 0x0078);
        assert_eq!(render_structs::fstatic_mesh_vertex_buffer::NUM_VERTICES, 0x007C);
        assert_eq!(render_structs::ftexture_platform_data::PIXEL_FORMAT, 0x000C);
        assert_eq!(render_structs::ftexture_platform_data::MIPS, 0x0018);
        assert_eq!(render_structs::ftexture2d_mip_map::SIZE_X, 0x0048);
        assert_eq!(render_structs::ftexture2d_mip_map::SIZE_Y, 0x004A);
        assert_eq!(render_structs::fscene_view::VIEW_MATRICES, 0x03C0);
        assert_eq!(render_structs::fview_matrices::VIEW_ORIGIN, 0x0898);

        // Verified client CVars from .asaindex
        let hzb: CvarSpec<i32, SchedulingOrCache> = cvars::r_hzb_occlusion();
        assert_eq!(hzb.name, "r.HZBOcclusion");
        assert_eq!(hzb.target, CvarTarget::Client);
    }
}

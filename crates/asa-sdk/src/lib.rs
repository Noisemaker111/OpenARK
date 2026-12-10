// lib.rs — Auto-generated, zero-dependency, compile-checked UE 5.8.3 Rust SDK for ARK: Survival Ascended.
// Eliminates manual hex offsets: write `PrimalDinoCharacter::targeting_team(ptr)` and `cvars::r_streaming_pool_size()`.

use core::marker::PhantomData;

pub mod generated;

pub use generated::{
    classes, cvars, ufuncs, CLIENT_EXE_SIZE, CLIENT_EXE_TIMESTAMP, GENERATED_CLASS_COUNT,
    GENERATED_CLIENT_CVAR_COUNT, GENERATED_FIELD_COUNT, GENERATED_SERVER_CVAR_COUNT,
    GENERATED_TYPED_ACCESSOR_COUNT, GENERATED_UFUNC_COUNT, SDK_CLASS_COUNT, SDK_PROP_COUNT,
    SDK_STRUCT_COUNT, SDK_UFUNC_COUNT, SERVER_EXE_SIZE, SERVER_EXE_TIMESTAMP, UE_VERSION,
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
    Some(if mask == 0xFF {
        byte != 0
    } else {
        (byte & mask) != 0
    })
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
    pub const fn is_net_server(&self) -> bool {
        (self.flags & 0x0020_0000) != 0
    }

    #[inline]
    pub const fn is_net_client(&self) -> bool {
        (self.flags & 0x0100_0000) != 0
    }

    #[inline]
    pub const fn is_blueprint_callable(&self) -> bool {
        (self.flags & 0x0400_0000) != 0
    }

    /// Resolve runtime function address given the loaded module `ImageBase`.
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

/// Type-safe UE 5.8.3 Console Variable descriptor (`CvarSpec<i32>`, `CvarSpec<f32>`, `CvarSpec<bool>`).
/// Generated directly from `.asaindex` + PE64 static constructors (zero hand-typed wrapper RVAs).
#[derive(Debug, PartialEq, Eq)]
pub struct CvarSpec<T> {
    pub name: &'static str,
    pub target: CvarTarget,
    /// RVA of `TAutoConsoleVariable<T>` or `FAutoConsoleVariableRef` wrapper in `.data`/`.bss`.
    /// Its `IConsoleVariable*` lives at `wrapper_rva + 0x08`.
    pub wrapper_rva: u32,
    /// RVA of the static initializer constructor in `.text`.
    pub ctor_rva: u32,
    /// RVA of the UTF-16LE/ASCII CVar name string in `.rdata`.
    pub str_rva: u32,
    /// Optional backing global RVA for `FAutoConsoleVariableRef` (`0` for `TAutoConsoleVariable<T>`).
    pub ref_global_rva: u32,
    _marker: PhantomData<T>,
}

impl<T> Clone for CvarSpec<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for CvarSpec<T> {}

impl<T> CvarSpec<T> {
    pub const ICVAR_PTR_OFFSET: usize = 0x08;

    #[inline]
    pub const fn new(
        name: &'static str,
        target: CvarTarget,
        wrapper_rva: u32,
        ctor_rva: u32,
        str_rva: u32,
        ref_global_rva: u32,
    ) -> Self {
        Self {
            name,
            target,
            wrapper_rva,
            ctor_rva,
            str_rva,
            ref_global_rva,
            _marker: PhantomData,
        }
    }

    /// Address of the wrapper struct (`module_base + wrapper_rva`).
    #[inline]
    pub const fn wrapper_addr(&self, module_base: usize) -> Option<usize> {
        if module_base == 0 || self.wrapper_rva == 0 {
            None
        } else {
            Some(module_base + self.wrapper_rva as usize)
        }
    }

    /// Address of the `IConsoleVariable*` pointer slot (`module_base + wrapper_rva + 0x08`).
    #[inline]
    pub const fn icvar_slot_addr(&self, module_base: usize) -> Option<usize> {
        if module_base == 0 || self.wrapper_rva == 0 {
            None
        } else {
            Some(module_base + self.wrapper_rva as usize + Self::ICVAR_PTR_OFFSET)
        }
    }

    /// Erase the phantom type parameter for homogeneous slice tables (`cvars::client::ALL`).
    #[inline]
    pub const fn erased(&self, kind: CvarKind) -> AnyCvarSpec {
        AnyCvarSpec {
            name: self.name,
            target: self.target,
            kind,
            wrapper_rva: self.wrapper_rva,
            ctor_rva: self.ctor_rva,
            str_rva: self.str_rva,
            ref_global_rva: self.ref_global_rva,
        }
    }
}

/// Type-erased CVar descriptor for table iteration and telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnyCvarSpec {
    pub name: &'static str,
    pub target: CvarTarget,
    pub kind: CvarKind,
    pub wrapper_rva: u32,
    pub ctor_rva: u32,
    pub str_rva: u32,
    pub ref_global_rva: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classes::{PrimalDinoCharacter, ShooterGameUserSettings, WorldSettings};

    #[test]
    fn verified_ue583_offsets_and_ufuncs_match_live_binary() {
        // Build fingerprint matches live UE 5.8.3 server & client builds
        assert_eq!(UE_VERSION, "5.8.3");
        assert_eq!(SERVER_EXE_TIMESTAMP, 0x374B_DDC8);
        assert_eq!(CLIENT_EXE_TIMESTAMP, 0x8B49_AECB);
        assert_eq!(SDK_CLASS_COUNT, 12_345);
        assert_eq!(SDK_STRUCT_COUNT, 9_173);
        assert_eq!(SDK_PROP_COUNT, 170_886);
        assert_eq!(SDK_UFUNC_COUNT, 36_455);

        // Verified field offsets (including inherited PrimalActor::TargetingTeam on PrimalDinoCharacter!)
        assert_eq!(PrimalDinoCharacter::TARGETING_TEAM, 0x01A8);
        assert_eq!(ShooterGameUserSettings::ENABLE_DLSS, 0x0834);
        assert_eq!(ShooterGameUserSettings::SUPER_RESOLUTION_QUALITY_LEVEL, 0x0844);

        // Verified UFunction RVAs
        assert_eq!(ufuncs::PrimalDinoCharacter::ABORT_CURRENT_MOVE_TO, 0x04F3_E450);
        assert!(ufuncs::PrimalDinoCharacter::ABORT_CURRENT_MOVE_TO_SPEC.is_native());
        assert_eq!(ufuncs::ShooterGameUserSettings::SET_ENABLE_DLSS, 0x050D_F470);

        // Verified CVars extracted directly from .asaindex + PE ctors (zero manual hex RVAs!)
        let pool: CvarSpec<i32> = cvars::r_streaming_pool_size();
        assert_eq!(pool.name, "r.Streaming.PoolSize");
        assert_eq!(pool.wrapper_rva, 0x0DDB_2008);
        assert_eq!(pool.ctor_rva, 0x0115_5EE0);

        let d3d12_adj: CvarSpec<i32> = cvars::d3d12_adjust_texture_pool_size_based_on_budget();
        assert_eq!(d3d12_adj.name, "D3D12.AdjustTexturePoolSizeBasedOnBudget");
        assert_eq!(d3d12_adj.wrapper_rva, 0x0DDD_76F0);
        assert_eq!(d3d12_adj.ctor_rva, 0x0122_5FC0);

        let screen_pct: CvarSpec<f32> = cvars::r_screen_percentage();
        assert_eq!(screen_pct.name, "r.ScreenPercentage");
        assert_eq!(screen_pct.wrapper_rva, 0x0DDA_8A98);

        let srv_io: CvarSpec<i32> = cvars::server::s_io_dispatcher_cache_size_mb();
        assert_eq!(srv_io.target, CvarTarget::Server);
        assert_eq!(srv_io.ctor_rva, 0x0101_B910);
        assert_ne!(srv_io.wrapper_rva, 0);
    }

    #[test]
    fn typed_read_write_roundtrip_and_null_safety() {
        // Null pointers always fail safely without dereferencing
        unsafe {
            assert_eq!(PrimalDinoCharacter::targeting_team(core::ptr::null()), None);
            assert!(!PrimalDinoCharacter::set_targeting_team(
                core::ptr::null_mut(),
                42
            ));
            assert_eq!(
                ShooterGameUserSettings::enable_dlss(core::ptr::null()),
                None
            );
            assert!(PrimalDinoCharacter::from_ptr(core::ptr::null_mut()).is_none());
        }

        // Synthetic 16-byte aligned buffer for PrimalDinoCharacter
        let mut dino_buf = vec![0u64; (PrimalDinoCharacter::SIZE + 7) / 8];
        let dino_ptr = dino_buf.as_mut_ptr() as *mut u8;
        unsafe {
            assert!(PrimalDinoCharacter::from_ptr(dino_ptr).is_some());
            assert_eq!(PrimalDinoCharacter::targeting_team(dino_ptr), Some(0));
            assert!(PrimalDinoCharacter::set_targeting_team(dino_ptr, 50_001));
            assert_eq!(PrimalDinoCharacter::targeting_team(dino_ptr), Some(50_001));
        }

        // Synthetic 8-byte aligned buffer for ShooterGameUserSettings
        let mut gus_buf = vec![0u64; (ShooterGameUserSettings::SIZE + 7) / 8];
        let gus_ptr = gus_buf.as_mut_ptr() as *mut u8;
        unsafe {
            assert!(ShooterGameUserSettings::set_enable_dlss(gus_ptr, 1));
            assert!(ShooterGameUserSettings::set_super_resolution_quality_level(
                gus_ptr, 2
            ));
            assert_eq!(ShooterGameUserSettings::enable_dlss(gus_ptr), Some(1));
            assert_eq!(
                ShooterGameUserSettings::super_resolution_quality_level(gus_ptr),
                Some(2)
            );
        }

        // Bitfield bools sharing the exact same byte do not clobber each other!
        let mut ws_buf = vec![0u64; (WorldSettings::SIZE + 7) / 8];
        let ws_ptr = ws_buf.as_mut_ptr() as *mut u8;
        assert_eq!(
            WorldSettings::B_PRECOMPUTE_VISIBILITY,
            WorldSettings::B_PLACE_CELLS_ONLY_ALONG_CAMERA_TRACKS
        );
        assert_ne!(
            WorldSettings::B_PRECOMPUTE_VISIBILITY_MASK,
            WorldSettings::B_PLACE_CELLS_ONLY_ALONG_CAMERA_TRACKS_MASK
        );
        unsafe {
            assert!(WorldSettings::set_b_precompute_visibility(ws_ptr, true));
            assert!(WorldSettings::set_b_place_cells_only_along_camera_tracks(
                ws_ptr, false
            ));
            assert_eq!(WorldSettings::b_precompute_visibility(ws_ptr), Some(true));
            assert_eq!(
                WorldSettings::b_place_cells_only_along_camera_tracks(ws_ptr),
                Some(false)
            );

            assert!(WorldSettings::set_b_place_cells_only_along_camera_tracks(
                ws_ptr, true
            ));
            assert_eq!(WorldSettings::b_precompute_visibility(ws_ptr), Some(true));
            assert_eq!(
                WorldSettings::b_place_cells_only_along_camera_tracks(ws_ptr),
                Some(true)
            );

            assert!(WorldSettings::set_b_precompute_visibility(ws_ptr, false));
            assert_eq!(WorldSettings::b_precompute_visibility(ws_ptr), Some(false));
            assert_eq!(
                WorldSettings::b_place_cells_only_along_camera_tracks(ws_ptr),
                Some(true)
            );
        }
    }
}

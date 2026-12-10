//! C-ABI wire contracts and dynamic loaders for `ark_renderer_host.dll` (`'ARKH'` ABI 2)
//! and `ark_swapchain_interop.dll` (`'ARKI'` ABI 1).
//!
//! Every struct layout, alignment, constant, and status code maintains byte-for-byte parity
//! with `asa-render/crates/ark-ue-bridge` and `asa-render/crates/ark-swapchain-interop`.

use core::ffi::{CStr, c_void};
use std::fmt;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

// ---------------------------------------------------------------------------
// 1. `'ARKH'` ABI-2 wire constants & POD structs (ark_renderer_host.dll)
// ---------------------------------------------------------------------------

pub const HOST_ABI_MAGIC: u32 = u32::from_le_bytes(*b"ARKH");
pub const HOST_ABI_VERSION: u32 = 2;
pub const HOST_LIVE_INGRESS: u32 = 1;
pub const ASA_ENGINE_FLAVOR: u32 = 1;
pub const ASE_ENGINE_FLAVOR: u32 = 2;

pub const ARK_HOST_OK: i32 = 0;
pub const ARK_HOST_ERR_NULL_PTR: i32 = -1;
pub const ARK_HOST_ERR_ABI_MISMATCH: i32 = -2;
pub const ARK_HOST_ERR_INVALID_ARG: i32 = -3;
pub const ARK_HOST_ERR_GPU_INIT: i32 = -4;
pub const ARK_HOST_ERR_GPU_RENDER: i32 = -5;
pub const HOST_ERR_PRESENT_UNAVAILABLE: i32 = -6;
pub const ARK_HOST_ERR_PANIC: i32 = -99;

/// Engine flavor discriminant matching `ark_vk_renderer::scene_abi::EngineFlavor`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineFlavor {
    AsaUe58 = ASA_ENGINE_FLAVOR,
    AseUe45 = ASE_ENGINE_FLAVOR,
}

impl From<EngineFlavor> for u32 {
    #[inline]
    fn from(flavor: EngineFlavor) -> Self {
        flavor as Self
    }
}

/// Exact-Parity Layer 4 subsystem identifiers matching `ark_ue_bridge::SubsystemId`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubsystemId {
    Renderer3D = 0,
    SlateUi = 1,
    SceneExtraction = 2,
    AnimationRigVm = 3,
    PhysicsMovement = 4,
    NetworkReplication = 5,
    NiagaraFoliageAudio = 6,
}

impl SubsystemId {
    #[inline]
    pub const fn bit(self) -> u32 {
        1u32 << (self as u32)
    }
}

/// Opaque host handle owned across the `ark_renderer_host.dll` C-ABI boundary.
#[repr(C)]
pub struct ArkHostHandle {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArkHostConfigC {
    pub magic: u32,
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub width: u32,
    pub height: u32,
    pub max_static_instances: u32,
    pub max_skeletal_instances: u32,
    pub bones_per_skeleton: u32,
    pub max_lights: u32,
    pub enable_gpu: u32,
    pub initial_subsystem_mask: u32,
    pub mode: u32,
}

impl ArkHostConfigC {
    pub const fn new_ase_live(width: u32, height: u32, enable_gpu: bool, subsystem_mask: u32) -> Self {
        Self {
            magic: HOST_ABI_MAGIC,
            abi_version: HOST_ABI_VERSION,
            engine_flavor: ASE_ENGINE_FLAVOR,
            width,
            height,
            max_static_instances: 0,
            max_skeletal_instances: 0,
            bones_per_skeleton: 0,
            max_lights: 0,
            enable_gpu: if enable_gpu { 1 } else { 0 },
            initial_subsystem_mask: subsystem_mask,
            mode: HOST_LIVE_INGRESS,
        }
    }
}

/// Decoded UE4 `TArray<T>` header (`Data: u64`, `Num: i32`, `Max: i32`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TArrayHeader {
    pub data: u64,
    pub num: u32,
    pub max: u32,
}

/// Flat POD representation of an LWC double-precision transform (`80` bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TransformPod {
    pub rotation_xyzw: [f64; 4],
    pub translation_xyz: [f64; 3],
    pub scale_xyz: [f64; 3],
}

impl TransformPod {
    /// Promotes UE 4.5 single-precision `FTransform` (`Rotation`, `Translation`, `Scale3D`)
    /// into ABI 2 double-precision `TransformPod`.
    #[inline]
    pub const fn from_ue45_f32(rot_xyzw: [f32; 4], trans_xyz: [f32; 3], scale_xyz: [f32; 3]) -> Self {
        Self {
            rotation_xyzw: [
                rot_xyzw[0] as f64,
                rot_xyzw[1] as f64,
                rot_xyzw[2] as f64,
                rot_xyzw[3] as f64,
            ],
            translation_xyz: [trans_xyz[0] as f64, trans_xyz[1] as f64, trans_xyz[2] as f64],
            scale_xyz: [scale_xyz[0] as f64, scale_xyz[1] as f64, scale_xyz[2] as f64],
        }
    }
}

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

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CameraSnapshot {
    pub origin: [f64; 3],
    pub projection: [f64; 16],
    pub view: [f64; 16],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LiveSlice<T> {
    pub data: *const T,
    pub len: usize,
}

impl<T> From<&[T]> for LiveSlice<T> {
    #[inline]
    fn from(slice: &[T]) -> Self {
        Self {
            data: slice.as_ptr(),
            len: slice.len(),
        }
    }
}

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

#[repr(C)]
pub struct LiveWorldSubmission {
    pub abi_version: u32,
    pub _pad: u32,
    pub world: WorldSnapshotHeader,
    pub camera: CameraSnapshot,
    pub statics: LiveSlice<StaticMeshInstancePod>,
    pub ism: LiveSlice<InstancedStaticMeshBatchPod>,
    pub skeletal: LiveSlice<SkeletalMeshPod>,
    pub lights: LiveSlice<LightPod>,
    pub landscapes: LiveSlice<LandscapeTilePod>,
    pub exe_base: u64,
    pub water_level_z: f64,
    pub has_water_level: u32,
    pub _pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HostTelemetry {
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub frame_index: u64,
    pub active_subsystem_mask: u32,
    pub avx2_fma_active: u32,
    pub gpu_enabled: u32,
    pub gpu_discrete: u32,
    pub input_static_instances: u32,
    pub visible_static_instances: u32,
    pub bvh_visible_actors: u32,
    pub input_skeletal_instances: u32,
    pub visible_skeletal_instances: u32,
    pub evaluated_skeletal_instances: u32,
    pub skipped_hidden_skeletal: u32,
    pub woke_instant_skeletal: u32,
    pub evaluated_bones: u32,
    pub active_lights: u32,
    pub indirect_draws: u32,
    pub verified_bridge_hooks: u32,
    pub extract_us: f64,
    pub avx2_cull_and_bvh_us: f64,
    pub avx2_bones_us: f64,
    pub packet_build_us: f64,
    pub cpu_prep_total_us: f64,
    pub gpu_render_ms: f64,
    pub total_frame_ms: f64,
    pub equivalent_fps: f64,
    pub pixel_hash_fnv1a: u64,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub input_ism_batches: u32,
    pub input_ism_instances: u32,
    pub upload_ms: f64,
    pub cached_meshes: u32,
    pub cached_textures: u32,
    pub landscape_components: u32,
    pub drawn_landscape_components: u32,
    pub total_input_instances: u32,
    pub total_drawn_instances: u32,
}

// ---------------------------------------------------------------------------
// 2. Dynamic loader for `ark_renderer_host.dll` (fail-closed ABI 2 handshake)
// ---------------------------------------------------------------------------

pub type FnAbiVersion = unsafe extern "C" fn() -> u32;
pub type FnCreate = unsafe extern "C" fn(*const ArkHostConfigC, *mut *mut ArkHostHandle) -> i32;
pub type FnSubmitWorld = unsafe extern "C" fn(*mut ArkHostHandle, *const c_void) -> i32;
pub type FnRenderFrame = unsafe extern "C" fn(*mut ArkHostHandle, *mut HostTelemetry) -> i32;
pub type FnToggleSubsystem = unsafe extern "C" fn(*mut ArkHostHandle, u8, u8) -> i32;
pub type FnGetTelemetry = unsafe extern "C" fn(*const ArkHostHandle, *mut HostTelemetry) -> i32;
pub type FnDestroy = unsafe extern "C" fn(*mut ArkHostHandle) -> i32;

/// Function-pointer dispatch table for `ark_renderer_host.dll`.
#[derive(Clone, Copy)]
pub struct HostVtable {
    pub abi_version: FnAbiVersion,
    pub create: FnCreate,
    pub submit_world: FnSubmitWorld,
    pub render_frame: FnRenderFrame,
    pub toggle_subsystem: FnToggleSubsystem,
    pub get_telemetry: FnGetTelemetry,
    pub destroy: FnDestroy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostLoadError {
    DllNotFound(PathBuf),
    LoadFailed { path: PathBuf, os_error: u32 },
    MissingSymbol(&'static str),
    AbiMismatch { expected: u32, found: u32 },
    CreateFailed(i32),
}

impl fmt::Display for HostLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DllNotFound(p) => write!(f, "ark_renderer_host.dll not found at {}", p.display()),
            Self::LoadFailed { path, os_error } => {
                write!(f, "LoadLibraryW({}) failed (win32 error {os_error})", path.display())
            }
            Self::MissingSymbol(sym) => write!(f, "ark_renderer_host.dll missing required export {sym}"),
            Self::AbiMismatch { expected, found } => {
                write!(f, "ark_renderer_host.dll ABI mismatch: expected {expected}, found {found}")
            }
            Self::CreateFailed(rc) => write!(f, "ark_host_create failed with status {rc}"),
        }
    }
}

/// Owns a dynamically loaded `ark_renderer_host.dll` module (`LoadLibraryW` / `FreeLibrary`).
pub struct HostLibrary {
    module: HMODULE,
    vtable: HostVtable,
    path: PathBuf,
}

// SAFETY: `HMODULE` and C-ABI function pointers are immutable process-wide handles.
unsafe impl Send for HostLibrary {}
unsafe impl Sync for HostLibrary {}

impl HostLibrary {
    /// Dynamically loads `ark_renderer_host.dll`, resolves all 7 C-ABI exports, and enforces
    /// `ark_host_abi_version() == HOST_ABI_VERSION` (fail-closed).
    pub fn load(path: &Path) -> Result<Self, HostLoadError> {
        if !path.is_file() {
            return Err(HostLoadError::DllNotFound(path.to_path_buf()));
        }
        let wide_path = crate::ue::wide(&path.to_string_lossy());
        let module = unsafe { LoadLibraryW(wide_path.as_ptr()) };
        if module.is_null() {
            let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
            return Err(HostLoadError::LoadFailed {
                path: path.to_path_buf(),
                os_error: err,
            });
        }
        let vtable = match unsafe { Self::resolve_exports(module) } {
            Ok(vt) => vt,
            Err(e) => {
                unsafe { FreeLibrary(module) };
                return Err(e);
            }
        };
        let found = unsafe { (vtable.abi_version)() };
        if found != HOST_ABI_VERSION {
            unsafe { FreeLibrary(module) };
            return Err(HostLoadError::AbiMismatch {
                expected: HOST_ABI_VERSION,
                found,
            });
        }
        Ok(Self {
            module,
            vtable,
            path: path.to_path_buf(),
        })
    }

    unsafe fn resolve_exports(module: HMODULE) -> Result<HostVtable, HostLoadError> {
        unsafe fn proc_addr(module: HMODULE, name: &'static CStr, label: &'static str) -> Result<usize, HostLoadError> {
            let p = unsafe { GetProcAddress(module, name.as_ptr().cast::<u8>()) };
            match p {
                Some(f) => Ok(f as usize),
                None => Err(HostLoadError::MissingSymbol(label)),
            }
        }
        unsafe {
            Ok(HostVtable {
                abi_version: core::mem::transmute::<usize, FnAbiVersion>(proc_addr(
                    module,
                    c"ark_host_abi_version",
                    "ark_host_abi_version",
                )?),
                create: core::mem::transmute::<usize, FnCreate>(proc_addr(
                    module,
                    c"ark_host_create",
                    "ark_host_create",
                )?),
                submit_world: core::mem::transmute::<usize, FnSubmitWorld>(proc_addr(
                    module,
                    c"ark_host_submit_world",
                    "ark_host_submit_world",
                )?),
                render_frame: core::mem::transmute::<usize, FnRenderFrame>(proc_addr(
                    module,
                    c"ark_host_render_frame",
                    "ark_host_render_frame",
                )?),
                toggle_subsystem: core::mem::transmute::<usize, FnToggleSubsystem>(proc_addr(
                    module,
                    c"ark_host_toggle_subsystem",
                    "ark_host_toggle_subsystem",
                )?),
                get_telemetry: core::mem::transmute::<usize, FnGetTelemetry>(proc_addr(
                    module,
                    c"ark_host_get_telemetry",
                    "ark_host_get_telemetry",
                )?),
                destroy: core::mem::transmute::<usize, FnDestroy>(proc_addr(
                    module,
                    c"ark_host_destroy",
                    "ark_host_destroy",
                )?),
            })
        }
    }

    #[inline]
    pub fn vtable(&self) -> HostVtable {
        self.vtable
    }

    #[inline]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for HostLibrary {
    fn drop(&mut self) {
        if !self.module.is_null() {
            unsafe { FreeLibrary(self.module) };
            self.module = core::ptr::null_mut();
        }
    }
}

/// Live C-ABI session backed either by a dynamically loaded [`HostLibrary`] or an injected
/// [`HostVtable`] (for deterministic offline unit tests).
pub struct HostSession {
    _library: Option<HostLibrary>,
    vtable: HostVtable,
    handle: *mut ArkHostHandle,
}

// SAFETY: `HostSession` is always synchronized behind a `Mutex` when shared across threads.
unsafe impl Send for HostSession {}

impl HostSession {
    /// Creates a session from a verified [`HostVtable`] with an explicit ABI-2 handshake check.
    pub fn from_vtable(
        vtable: HostVtable,
        library: Option<HostLibrary>,
        config: ArkHostConfigC,
    ) -> Result<Self, HostLoadError> {
        let found = unsafe { (vtable.abi_version)() };
        if found != HOST_ABI_VERSION {
            return Err(HostLoadError::AbiMismatch {
                expected: HOST_ABI_VERSION,
                found,
            });
        }
        let mut handle: *mut ArkHostHandle = core::ptr::null_mut();
        let rc = unsafe { (vtable.create)(&config, &mut handle) };
        if rc != ARK_HOST_OK || handle.is_null() {
            return Err(HostLoadError::CreateFailed(rc));
        }
        Ok(Self {
            _library: library,
            vtable,
            handle,
        })
    }

    /// Loads `ark_renderer_host.dll` from `path` and creates an ASE (`EngineFlavor::AseUe45 = 2`) session.
    pub fn load_and_create(path: &Path, config: ArkHostConfigC) -> Result<Self, HostLoadError> {
        let lib = HostLibrary::load(path)?;
        let vt = lib.vtable();
        Self::from_vtable(vt, Some(lib), config)
    }

    pub fn submit_live_world(&mut self, submission: &LiveWorldSubmission) -> i32 {
        unsafe { (self.vtable.submit_world)(self.handle, core::ptr::from_ref(submission).cast()) }
    }

    pub fn render_frame(&mut self) -> (i32, HostTelemetry) {
        let mut tel = HostTelemetry::default();
        let rc = unsafe { (self.vtable.render_frame)(self.handle, &mut tel) };
        (rc, tel)
    }

    pub fn toggle_subsystem(&mut self, id: SubsystemId, enabled: bool) -> i32 {
        unsafe { (self.vtable.toggle_subsystem)(self.handle, id as u8, u8::from(enabled)) }
    }

    pub fn telemetry(&self) -> (i32, HostTelemetry) {
        let mut tel = HostTelemetry::default();
        let rc = unsafe { (self.vtable.get_telemetry)(self.handle, &mut tel) };
        (rc, tel)
    }
}

impl Drop for HostSession {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let _ = (self.vtable.destroy)(self.handle);
            }
            self.handle = core::ptr::null_mut();
        }
    }
}

// ---------------------------------------------------------------------------
// 3. `'ARKI'` Swapchain Interop C-ABI 1 wire contract (`ark-swapchain-interop`)
// ---------------------------------------------------------------------------

/// FourCC magic `'ARKI'` for `ark-swapchain-interop` C-ABI handshakes.
pub const INTEROP_ABI_MAGIC: u32 = u32::from_le_bytes(*b"ARKI");
/// Monotonic C-ABI version matching `ark_swapchain_interop::INTEROP_ABI_VERSION`.
pub const INTEROP_ABI_VERSION: u32 = 1;

/// C-ABI status codes matching `ark_swapchain_interop::cabi::ARK_INTEROP_*`.
pub const ARK_INTEROP_OK: i32 = 0;
pub const ARK_INTEROP_ERR_NULL_PTR: i32 = -1;
pub const ARK_INTEROP_ERR_ABI_MISMATCH: i32 = -2;
pub const ARK_INTEROP_ERR_INVALID_ARG: i32 = -3;
pub const ARK_INTEROP_ERR_LUID_MISMATCH: i32 = -4;
pub const ARK_INTEROP_ERR_STALE_EPOCH: i32 = -5;
pub const ARK_INTEROP_ERR_DEVICE_REMOVED: i32 = -6;
pub const ARK_INTEROP_ERR_PANIC: i32 = -99;

/// `PresentOutcome` codes passed into `ark_interop_complete_present`.
pub const ARK_PRESENT_OUTCOME_OK: i32 = 0;
pub const ARK_PRESENT_OUTCOME_IMPORT_FAILED: i32 = -1;
pub const ARK_PRESENT_OUTCOME_HOST_RENDER_ERROR: i32 = -2;
pub const ARK_PRESENT_OUTCOME_DEVICE_REMOVED: i32 = -3;

/// DXGI format constants matching `ark_swapchain_interop::dxgi_format`.
pub mod dxgi_format {
    pub const UNKNOWN: u32 = 0;
    pub const R16G16B16A16_FLOAT: u32 = 10;
    pub const R10G10B10A2_UNORM: u32 = 24;
    pub const R8G8B8A8_UNORM: u32 = 28;
    pub const R8G8B8A8_UNORM_SRGB: u32 = 29;
    pub const B8G8R8A8_UNORM: u32 = 87;
    pub const B8G8R8A8_UNORM_SRGB: u32 = 91;
}

/// 64-bit Windows adapter LUID (`LUID { LowPart: u32, HighPart: i32 }`) in canonical
/// little-endian 8-byte form matching `VkPhysicalDeviceIDProperties::deviceLUID` and
/// `ark_swapchain_interop::AdapterLuid`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AdapterLuid(pub [u8; 8]);

impl AdapterLuid {
    pub const ZERO: Self = Self([0; 8]);

    #[inline]
    pub const fn from_parts(low_part: u32, high_part: i32) -> Self {
        let lo = low_part.to_le_bytes();
        let hi = high_part.to_le_bytes();
        Self([lo[0], lo[1], lo[2], lo[3], hi[0], hi[1], hi[2], hi[3]])
    }

    #[inline]
    pub const fn from_u64(raw: u64) -> Self {
        Self(raw.to_le_bytes())
    }

    #[inline]
    pub const fn to_parts(self) -> (u32, i32) {
        let lo = u32::from_le_bytes([self.0[0], self.0[1], self.0[2], self.0[3]]);
        let hi = i32::from_le_bytes([self.0[4], self.0[5], self.0[6], self.0[7]]);
        (lo, hi)
    }

    #[inline]
    pub const fn to_u64(self) -> u64 {
        u64::from_le_bytes(self.0)
    }

    #[inline]
    pub const fn is_zero(self) -> bool {
        self.to_u64() == 0
    }

    #[inline]
    pub const fn matches_strict(self, other: Self) -> bool {
        !self.is_zero() && !other.is_zero() && self.to_u64() == other.to_u64()
    }
}

impl fmt::Display for AdapterLuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (lo, hi) = self.to_parts();
        write!(f, "LUID({hi:#010x}:{lo:#010x})")
    }
}

/// Supported pixel formats for shared Slate overlays and swapchain backbuffers.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InteropFormat {
    R8G8B8A8Unorm = dxgi_format::R8G8B8A8_UNORM,
    R8G8B8A8UnormSrgb = dxgi_format::R8G8B8A8_UNORM_SRGB,
    B8G8R8A8Unorm = dxgi_format::B8G8R8A8_UNORM,
    B8G8R8A8UnormSrgb = dxgi_format::B8G8R8A8_UNORM_SRGB,
    R10G10B10A2Unorm = dxgi_format::R10G10B10A2_UNORM,
    R16G16B16A16Float = dxgi_format::R16G16B16A16_FLOAT,
}

impl InteropFormat {
    #[inline]
    pub const fn from_dxgi(raw: u32) -> Option<Self> {
        match raw {
            dxgi_format::R8G8B8A8_UNORM => Some(Self::R8G8B8A8Unorm),
            dxgi_format::R8G8B8A8_UNORM_SRGB => Some(Self::R8G8B8A8UnormSrgb),
            dxgi_format::B8G8R8A8_UNORM => Some(Self::B8G8R8A8Unorm),
            dxgi_format::B8G8R8A8_UNORM_SRGB => Some(Self::B8G8R8A8UnormSrgb),
            dxgi_format::R10G10B10A2_UNORM => Some(Self::R10G10B10A2Unorm),
            dxgi_format::R16G16B16A16_FLOAT => Some(Self::R16G16B16A16Float),
            _ => None,
        }
    }

    /// Maps UE 4.5 `EPixelFormat` (`FD3D11Viewport::PixelFormat`) to a matching `InteropFormat`.
    #[inline]
    pub const fn from_ue45_pixel_format(epf: u32) -> Option<Self> {
        match epf {
            2 => Some(Self::B8G8R8A8Unorm),     // PF_B8G8R8A8
            10 => Some(Self::R16G16B16A16Float), // PF_FloatRGBA
            18 => Some(Self::R10G10B10A2Unorm),  // PF_A2B10G10R10
            37 => Some(Self::R8G8B8A8Unorm),     // PF_R8G8B8A8
            _ => None,
        }
    }

    #[inline]
    pub const fn as_dxgi(self) -> u32 {
        self as u32
    }

    #[inline]
    pub const fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::R16G16B16A16Float => 8,
            Self::R8G8B8A8Unorm
            | Self::R8G8B8A8UnormSrgb
            | Self::B8G8R8A8Unorm
            | Self::B8G8R8A8UnormSrgb
            | Self::R10G10B10A2Unorm => 4,
        }
    }
}

/// Originating Win32 NT handle type matching `ark_swapchain_interop::SharedHandleKind`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SharedHandleKind {
    D3d12Resource = 1,
    D3d11Texture = 2,
    D3d12Fence = 3,
}

/// Exact 56-byte binary-compatible mirror of `ark_swapchain_interop::SlateCompositeHandoff`
/// and `ark_vk_renderer::scene_abi::SlateCompositeDesc`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SlateCompositeHandoff {
    pub shared_handle_raw: u64,
    pub width: u32,
    pub height: u32,
    pub dxgi_format: u32,
    pub blend_mode: u32,
    pub scissor_rect: [u32; 4],
    pub ui_opacity: f32,
    pub hdr_paper_white_nits: f32,
    pub flags: u32,
    pub reserved: u32,
}

impl SlateCompositeHandoff {
    pub const FLAG_ACTIVE: u32 = 1 << 0;
    pub const FLAG_D3D12_RESOURCE: u32 = 1 << 1;
    pub const FLAG_D3D11_KEYED_MUTEX: u32 = 1 << 2;

    pub const fn full_screen(
        width: u32,
        height: u32,
        format: InteropFormat,
        shared_handle_raw: u64,
        flags: u32,
    ) -> Self {
        Self {
            shared_handle_raw,
            width,
            height,
            dxgi_format: format.as_dxgi(),
            blend_mode: 0,
            scissor_rect: [0, 0, width, height],
            ui_opacity: 1.0,
            hdr_paper_white_nits: 200.0,
            flags: Self::FLAG_ACTIVE | flags,
            reserved: 0,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.width <= 16_384
            && self.height <= 16_384
            && InteropFormat::from_dxgi(self.dxgi_format).is_some()
            && self.shared_handle_raw != 0
            && self.ui_opacity.is_finite()
            && (0.0..=1.0).contains(&self.ui_opacity)
    }
}

/// Configuration struct matching `ark_swapchain_interop::cabi::ArkInteropConfigC` (48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArkInteropConfigC {
    pub magic: u32,
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub width: u32,
    pub height: u32,
    pub buffer_count: u32,
    pub dxgi_format: u32,
    pub initial_mode: u32,
    pub d3d_adapter_luid: u64,
    pub vk_adapter_luid: u64,
}

impl ArkInteropConfigC {
    pub const fn new_ase_d3d11(
        width: u32,
        height: u32,
        buffer_count: u32,
        dxgi_format: u32,
    ) -> Self {
        Self {
            magic: INTEROP_ABI_MAGIC,
            abi_version: INTEROP_ABI_VERSION,
            engine_flavor: ASE_ENGINE_FLAVOR,
            width,
            height,
            buffer_count,
            dxgi_format,
            initial_mode: 0,
            d3d_adapter_luid: 0,
            vk_adapter_luid: 0,
        }
    }
}

/// Present decision struct matching `ark_swapchain_interop::cabi::ArkPresentDecisionC` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArkPresentDecisionC {
    pub action: u32,
    pub fallback_reason: u32,
    pub backbuffer_index: u32,
    pub skip_renderer_cleanup_armed: u32,
    pub resize_epoch: u64,
}

/// Telemetry struct matching `ark_swapchain_interop::cabi::ArkInteropStatsC` (96 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArkInteropStatsC {
    pub abi_version: u32,
    pub engine_flavor: u32,
    pub active_mode: u32,
    pub desired_mode: u32,
    pub last_fallback_reason: u32,
    pub width: u32,
    pub height: u32,
    pub buffer_count: u32,
    pub dxgi_format: u32,
    pub flags: u32,
    pub resize_epoch: u64,
    pub total_presents: u64,
    pub stock_bypasses: u64,
    pub shadow_frames: u64,
    pub cutover_frames: u64,
    pub fallback_events: u64,
    pub skip_cleanup_acks: u64,
}

impl ArkInteropStatsC {
    pub const FLAG_LUID_VERIFIED: u32 = 1 << 0;
    pub const FLAG_DEVICE_REMOVED: u32 = 1 << 1;
    pub const FLAG_RESIZE_IN_PROGRESS: u32 = 1 << 2;
    pub const FLAG_SKIP_CLEANUP_PENDING: u32 = 1 << 3;
}

/// Opaque interop handle owned across the `ark_swapchain_interop.dll` C-ABI boundary.
#[repr(C)]
pub struct ArkInteropHandle {
    _private: [u8; 0],
}

pub type FnInteropAbiVersion = unsafe extern "C" fn() -> u32;
pub type FnInteropCreate = unsafe extern "C" fn(*const ArkInteropConfigC, *mut *mut ArkInteropHandle) -> i32;
pub type FnInteropDestroy = unsafe extern "C" fn(*mut ArkInteropHandle) -> i32;
pub type FnInteropVerifyLuid = unsafe extern "C" fn(*mut ArkInteropHandle, u64, u64) -> i32;
pub type FnInteropSetMode = unsafe extern "C" fn(*mut ArkInteropHandle, u32) -> i32;
pub type FnInteropGetMode = unsafe extern "C" fn(*const ArkInteropHandle) -> u32;
pub type FnInteropBeginPresent = unsafe extern "C" fn(*mut ArkInteropHandle, u32, *mut ArkPresentDecisionC) -> i32;
pub type FnInteropCompletePresent = unsafe extern "C" fn(*mut ArkInteropHandle, i32) -> i32;
pub type FnInteropBeginResize =
    unsafe extern "C" fn(*mut ArkInteropHandle, u32, u32, u32, u32, *mut u64) -> i32;
pub type FnInteropCompleteResize = unsafe extern "C" fn(*mut ArkInteropHandle, u64, u32, u32) -> i32;
pub type FnInteropSetSlateHandoff = unsafe extern "C" fn(*mut ArkInteropHandle, *const SlateCompositeHandoff) -> i32;
pub type FnInteropGetSlateHandoff = unsafe extern "C" fn(*const ArkInteropHandle, *mut SlateCompositeHandoff) -> i32;
pub type FnInteropTryArmSkipCleanup = unsafe extern "C" fn(*mut ArkInteropHandle) -> i32;
pub type FnInteropAckSkipCleanup = unsafe extern "C" fn(*mut ArkInteropHandle) -> i32;
pub type FnInteropReportDeviceRemoved = unsafe extern "C" fn(*mut ArkInteropHandle) -> i32;
pub type FnInteropGetStats = unsafe extern "C" fn(*const ArkInteropHandle, *mut ArkInteropStatsC) -> i32;

/// Complete 16-symbol C-ABI vtable for `ark_swapchain_interop.dll` (`'ARKI'`).
#[derive(Clone, Copy)]
pub struct InteropVtable {
    pub abi_version: FnInteropAbiVersion,
    pub create: FnInteropCreate,
    pub destroy: FnInteropDestroy,
    pub verify_luid: FnInteropVerifyLuid,
    pub set_mode: FnInteropSetMode,
    pub get_mode: FnInteropGetMode,
    pub begin_present: FnInteropBeginPresent,
    pub complete_present: FnInteropCompletePresent,
    pub begin_resize: FnInteropBeginResize,
    pub complete_resize: FnInteropCompleteResize,
    pub set_slate_handoff: FnInteropSetSlateHandoff,
    pub get_slate_handoff: FnInteropGetSlateHandoff,
    pub try_arm_skip_cleanup: FnInteropTryArmSkipCleanup,
    pub ack_skip_cleanup: FnInteropAckSkipCleanup,
    pub report_device_removed: FnInteropReportDeviceRemoved,
    pub get_stats: FnInteropGetStats,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InteropLoadError {
    DllNotFound(PathBuf),
    LoadFailed { path: PathBuf, os_error: u32 },
    MissingSymbol(&'static str),
    AbiMismatch { expected: u32, found: u32 },
    CreateFailed(i32),
}

impl fmt::Display for InteropLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DllNotFound(p) => write!(f, "ark_swapchain_interop.dll not found at {}", p.display()),
            Self::LoadFailed { path, os_error } => {
                write!(f, "LoadLibraryW({}) failed (win32 error {os_error})", path.display())
            }
            Self::MissingSymbol(sym) => write!(f, "ark_swapchain_interop.dll missing required export {sym}"),
            Self::AbiMismatch { expected, found } => {
                write!(f, "ark_swapchain_interop.dll ABI mismatch: expected {expected}, found {found}")
            }
            Self::CreateFailed(rc) => write!(f, "ark_interop_create failed with status {rc}"),
        }
    }
}

/// Owns a dynamically loaded `ark_swapchain_interop.dll` module (`LoadLibraryW` / `FreeLibrary`).
pub struct InteropLibrary {
    module: HMODULE,
    vtable: InteropVtable,
    path: PathBuf,
}

unsafe impl Send for InteropLibrary {}
unsafe impl Sync for InteropLibrary {}

impl InteropLibrary {
    pub fn load(path: &Path) -> Result<Self, InteropLoadError> {
        if !path.is_file() {
            return Err(InteropLoadError::DllNotFound(path.to_path_buf()));
        }
        let wide_path = crate::ue::wide(&path.to_string_lossy());
        let module = unsafe { LoadLibraryW(wide_path.as_ptr()) };
        if module.is_null() {
            let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
            return Err(InteropLoadError::LoadFailed {
                path: path.to_path_buf(),
                os_error: err,
            });
        }
        let vtable = match unsafe { Self::resolve_exports(module) } {
            Ok(vt) => vt,
            Err(e) => {
                unsafe { FreeLibrary(module) };
                return Err(e);
            }
        };
        let found = unsafe { (vtable.abi_version)() };
        if found != INTEROP_ABI_VERSION {
            unsafe { FreeLibrary(module) };
            return Err(InteropLoadError::AbiMismatch {
                expected: INTEROP_ABI_VERSION,
                found,
            });
        }
        Ok(Self {
            module,
            vtable,
            path: path.to_path_buf(),
        })
    }

    unsafe fn resolve_exports(module: HMODULE) -> Result<InteropVtable, InteropLoadError> {
        unsafe fn proc_addr(module: HMODULE, name: &'static CStr, label: &'static str) -> Result<usize, InteropLoadError> {
            let p = unsafe { GetProcAddress(module, name.as_ptr().cast::<u8>()) };
            match p {
                Some(f) => Ok(f as usize),
                None => Err(InteropLoadError::MissingSymbol(label)),
            }
        }
        unsafe {
            Ok(InteropVtable {
                abi_version: core::mem::transmute::<usize, FnInteropAbiVersion>(proc_addr(
                    module,
                    c"ark_interop_abi_version",
                    "ark_interop_abi_version",
                )?),
                create: core::mem::transmute::<usize, FnInteropCreate>(proc_addr(
                    module,
                    c"ark_interop_create",
                    "ark_interop_create",
                )?),
                destroy: core::mem::transmute::<usize, FnInteropDestroy>(proc_addr(
                    module,
                    c"ark_interop_destroy",
                    "ark_interop_destroy",
                )?),
                verify_luid: core::mem::transmute::<usize, FnInteropVerifyLuid>(proc_addr(
                    module,
                    c"ark_interop_verify_luid",
                    "ark_interop_verify_luid",
                )?),
                set_mode: core::mem::transmute::<usize, FnInteropSetMode>(proc_addr(
                    module,
                    c"ark_interop_set_mode",
                    "ark_interop_set_mode",
                )?),
                get_mode: core::mem::transmute::<usize, FnInteropGetMode>(proc_addr(
                    module,
                    c"ark_interop_get_mode",
                    "ark_interop_get_mode",
                )?),
                begin_present: core::mem::transmute::<usize, FnInteropBeginPresent>(proc_addr(
                    module,
                    c"ark_interop_begin_present",
                    "ark_interop_begin_present",
                )?),
                complete_present: core::mem::transmute::<usize, FnInteropCompletePresent>(proc_addr(
                    module,
                    c"ark_interop_complete_present",
                    "ark_interop_complete_present",
                )?),
                begin_resize: core::mem::transmute::<usize, FnInteropBeginResize>(proc_addr(
                    module,
                    c"ark_interop_begin_resize",
                    "ark_interop_begin_resize",
                )?),
                complete_resize: core::mem::transmute::<usize, FnInteropCompleteResize>(proc_addr(
                    module,
                    c"ark_interop_complete_resize",
                    "ark_interop_complete_resize",
                )?),
                set_slate_handoff: core::mem::transmute::<usize, FnInteropSetSlateHandoff>(proc_addr(
                    module,
                    c"ark_interop_set_slate_handoff",
                    "ark_interop_set_slate_handoff",
                )?),
                get_slate_handoff: core::mem::transmute::<usize, FnInteropGetSlateHandoff>(proc_addr(
                    module,
                    c"ark_interop_get_slate_handoff",
                    "ark_interop_get_slate_handoff",
                )?),
                try_arm_skip_cleanup: core::mem::transmute::<usize, FnInteropTryArmSkipCleanup>(proc_addr(
                    module,
                    c"ark_interop_try_arm_skip_cleanup",
                    "ark_interop_try_arm_skip_cleanup",
                )?),
                ack_skip_cleanup: core::mem::transmute::<usize, FnInteropAckSkipCleanup>(proc_addr(
                    module,
                    c"ark_interop_ack_skip_cleanup",
                    "ark_interop_ack_skip_cleanup",
                )?),
                report_device_removed: core::mem::transmute::<usize, FnInteropReportDeviceRemoved>(proc_addr(
                    module,
                    c"ark_interop_report_device_removed",
                    "ark_interop_report_device_removed",
                )?),
                get_stats: core::mem::transmute::<usize, FnInteropGetStats>(proc_addr(
                    module,
                    c"ark_interop_get_stats",
                    "ark_interop_get_stats",
                )?),
            })
        }
    }

    #[inline]
    pub fn vtable(&self) -> InteropVtable {
        self.vtable
    }

    #[inline]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for InteropLibrary {
    fn drop(&mut self) {
        if !self.module.is_null() {
            unsafe { FreeLibrary(self.module) };
            self.module = core::ptr::null_mut();
        }
    }
}

/// Live C-ABI session wrapping `ark_swapchain_interop.dll` (`'ARKI'`).
pub struct InteropSession {
    _library: Option<InteropLibrary>,
    vtable: InteropVtable,
    handle: *mut ArkInteropHandle,
}

unsafe impl Send for InteropSession {}

impl InteropSession {
    pub fn from_vtable(
        vtable: InteropVtable,
        library: Option<InteropLibrary>,
        config: ArkInteropConfigC,
    ) -> Result<Self, InteropLoadError> {
        let found = unsafe { (vtable.abi_version)() };
        if found != INTEROP_ABI_VERSION {
            return Err(InteropLoadError::AbiMismatch {
                expected: INTEROP_ABI_VERSION,
                found,
            });
        }
        let mut handle: *mut ArkInteropHandle = core::ptr::null_mut();
        let rc = unsafe { (vtable.create)(&config, &mut handle) };
        if rc != ARK_INTEROP_OK || handle.is_null() {
            return Err(InteropLoadError::CreateFailed(rc));
        }
        Ok(Self {
            _library: library,
            vtable,
            handle,
        })
    }

    pub fn load_and_create(path: &Path, config: ArkInteropConfigC) -> Result<Self, InteropLoadError> {
        let lib = InteropLibrary::load(path)?;
        let vt = lib.vtable();
        Self::from_vtable(vt, Some(lib), config)
    }

    pub fn verify_luid(&mut self, d3d_luid: AdapterLuid, vk_luid: AdapterLuid) -> i32 {
        unsafe { (self.vtable.verify_luid)(self.handle, d3d_luid.to_u64(), vk_luid.to_u64()) }
    }

    pub fn set_mode(&mut self, mode: u32) -> i32 {
        unsafe { (self.vtable.set_mode)(self.handle, mode) }
    }

    pub fn get_mode(&self) -> u32 {
        unsafe { (self.vtable.get_mode)(self.handle) }
    }

    pub fn begin_present(&mut self, backbuffer_index: u32) -> (i32, ArkPresentDecisionC) {
        let mut dec = ArkPresentDecisionC::default();
        let rc = unsafe { (self.vtable.begin_present)(self.handle, backbuffer_index, &mut dec) };
        (rc, dec)
    }

    pub fn complete_present(&mut self, outcome_code: i32) -> i32 {
        unsafe { (self.vtable.complete_present)(self.handle, outcome_code) }
    }

    pub fn begin_resize(
        &mut self,
        width: u32,
        height: u32,
        buffer_count: u32,
        dxgi_format: u32,
    ) -> (i32, u64) {
        let mut epoch = 0u64;
        let rc = unsafe {
            (self.vtable.begin_resize)(self.handle, width, height, buffer_count, dxgi_format, &mut epoch)
        };
        (rc, epoch)
    }

    pub fn complete_resize(&mut self, epoch: u64, succeeded: bool, luid_ok: bool) -> i32 {
        unsafe { (self.vtable.complete_resize)(self.handle, epoch, u32::from(succeeded), u32::from(luid_ok)) }
    }

    pub fn set_slate_handoff(&mut self, desc: &SlateCompositeHandoff) -> i32 {
        unsafe { (self.vtable.set_slate_handoff)(self.handle, desc) }
    }

    pub fn get_slate_handoff(&self) -> (i32, SlateCompositeHandoff) {
        let mut desc = SlateCompositeHandoff::default();
        let rc = unsafe { (self.vtable.get_slate_handoff)(self.handle, &mut desc) };
        (rc, desc)
    }

    pub fn try_arm_skip_cleanup(&mut self) -> i32 {
        unsafe { (self.vtable.try_arm_skip_cleanup)(self.handle) }
    }

    pub fn ack_skip_cleanup(&mut self) -> i32 {
        unsafe { (self.vtable.ack_skip_cleanup)(self.handle) }
    }

    pub fn report_device_removed(&mut self) -> i32 {
        unsafe { (self.vtable.report_device_removed)(self.handle) }
    }

    pub fn stats(&self) -> (i32, ArkInteropStatsC) {
        let mut st = ArkInteropStatsC::default();
        let rc = unsafe { (self.vtable.get_stats)(self.handle, &mut st) };
        (rc, st)
    }
}

impl Drop for InteropSession {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let _ = (self.vtable.destroy)(self.handle);
            }
            self.handle = core::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};
    use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

    #[test]
    fn abi2_struct_sizes_alignments_and_field_offsets_match_asa_host_byte_for_byte() {
        assert_eq!(HOST_ABI_MAGIC, u32::from_le_bytes(*b"ARKH"));
        assert_eq!(HOST_ABI_VERSION, 2);
        assert_eq!(HOST_LIVE_INGRESS, 1);
        assert_eq!(EngineFlavor::AsaUe58 as u32, 1);
        assert_eq!(EngineFlavor::AseUe45 as u32, 2);

        assert_eq!((size_of::<ArkHostConfigC>(), align_of::<ArkHostConfigC>()), (48, 4));
        assert_eq!(offset_of!(ArkHostConfigC, magic), 0);
        assert_eq!(offset_of!(ArkHostConfigC, abi_version), 4);
        assert_eq!(offset_of!(ArkHostConfigC, engine_flavor), 8);
        assert_eq!(offset_of!(ArkHostConfigC, width), 12);
        assert_eq!(offset_of!(ArkHostConfigC, height), 16);
        assert_eq!(offset_of!(ArkHostConfigC, enable_gpu), 36);
        assert_eq!(offset_of!(ArkHostConfigC, initial_subsystem_mask), 40);
        assert_eq!(offset_of!(ArkHostConfigC, mode), 44);

        assert_eq!((size_of::<TransformPod>(), align_of::<TransformPod>()), (80, 8));
        assert_eq!(offset_of!(TransformPod, rotation_xyzw), 0);
        assert_eq!(offset_of!(TransformPod, translation_xyz), 32);
        assert_eq!(offset_of!(TransformPod, scale_xyz), 56);

        assert_eq!((size_of::<WorldSnapshotHeader>(), align_of::<WorldSnapshotHeader>()), (64, 8));
        assert_eq!(offset_of!(WorldSnapshotHeader, world_ptr), 0);
        assert_eq!(offset_of!(WorldSnapshotHeader, persistent_level_ptr), 8);
        assert_eq!(offset_of!(WorldSnapshotHeader, levels_data_ptr), 16);
        assert_eq!(offset_of!(WorldSnapshotHeader, level_count), 24);
        assert_eq!(offset_of!(WorldSnapshotHeader, scene_ptr), 32);
        assert_eq!(offset_of!(WorldSnapshotHeader, physics_scene_ptr), 40);
        assert_eq!(offset_of!(WorldSnapshotHeader, net_driver_ptr), 48);
        assert_eq!(offset_of!(WorldSnapshotHeader, time_seconds), 56);

        assert_eq!((size_of::<CameraSnapshot>(), align_of::<CameraSnapshot>()), (280, 8));
        assert_eq!(offset_of!(CameraSnapshot, origin), 0);
        assert_eq!(offset_of!(CameraSnapshot, projection), 24);
        assert_eq!(offset_of!(CameraSnapshot, view), 152);

        assert_eq!((size_of::<LiveSlice<u8>>(), align_of::<LiveSlice<u8>>()), (16, 8));
        assert_eq!(offset_of!(LiveSlice<u8>, data), 0);
        assert_eq!(offset_of!(LiveSlice<u8>, len), 8);

        assert_eq!((size_of::<StaticMeshInstancePod>(), align_of::<StaticMeshInstancePod>()), (112, 8));
        assert_eq!(offset_of!(StaticMeshInstancePod, component_ptr), 0);
        assert_eq!(offset_of!(StaticMeshInstancePod, static_mesh_ptr), 8);
        assert_eq!(offset_of!(StaticMeshInstancePod, transform), 16);
        assert_eq!(offset_of!(StaticMeshInstancePod, bounds_scale), 96);
        assert_eq!(offset_of!(StaticMeshInstancePod, visibility_id), 100);
        assert_eq!(offset_of!(StaticMeshInstancePod, visible), 104);
        assert_eq!(offset_of!(StaticMeshInstancePod, hidden_in_game), 105);

        assert_eq!((size_of::<SkeletalMeshPod>(), align_of::<SkeletalMeshPod>()), (128, 8));
        assert_eq!(offset_of!(SkeletalMeshPod, component_ptr), 0);
        assert_eq!(offset_of!(SkeletalMeshPod, skinned_asset_ptr), 8);
        assert_eq!(offset_of!(SkeletalMeshPod, anim_instance_ptr), 16);
        assert_eq!(offset_of!(SkeletalMeshPod, transform), 24);
        assert_eq!(offset_of!(SkeletalMeshPod, bone_buffer_ptr), 104);
        assert_eq!(offset_of!(SkeletalMeshPod, bone_count), 112);
        assert_eq!(offset_of!(SkeletalMeshPod, read_buffer_index), 116);
        assert_eq!(offset_of!(SkeletalMeshPod, global_anim_rate_scale), 120);
        assert_eq!(offset_of!(SkeletalMeshPod, vis_based_anim_tick_opt), 124);
        assert_eq!(offset_of!(SkeletalMeshPod, visible), 125);
        assert_eq!(offset_of!(SkeletalMeshPod, hidden_in_game), 126);

        assert_eq!(
            (size_of::<InstancedStaticMeshBatchPod>(), align_of::<InstancedStaticMeshBatchPod>()),
            (128, 8)
        );
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, component_ptr), 0);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, static_mesh_ptr), 8);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, transform), 16);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, instance_data_ptr), 96);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, instance_count), 104);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, custom_data_floats), 108);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, custom_data_ptr), 112);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, custom_data_len), 120);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, visible), 124);
        assert_eq!(offset_of!(InstancedStaticMeshBatchPod, hidden_in_game), 125);

        assert_eq!((size_of::<LightPod>(), align_of::<LightPod>()), (136, 8));
        assert_eq!(offset_of!(LightPod, component_ptr), 0);
        assert_eq!(offset_of!(LightPod, transform), 8);
        assert_eq!(offset_of!(LightPod, intensity), 88);
        assert_eq!(offset_of!(LightPod, color_bgra), 92);
        assert_eq!(offset_of!(LightPod, color_linear), 96);
        assert_eq!(offset_of!(LightPod, temperature), 112);
        assert_eq!(offset_of!(LightPod, attenuation_radius), 116);
        assert_eq!(offset_of!(LightPod, inner_cone_angle), 120);
        assert_eq!(offset_of!(LightPod, outer_cone_angle), 124);
        assert_eq!(offset_of!(LightPod, light_source_angle), 128);
        assert_eq!(offset_of!(LightPod, cast_shadows), 132);
        assert_eq!(offset_of!(LightPod, use_temperature), 133);
        assert_eq!(offset_of!(LightPod, visible), 134);

        assert_eq!((size_of::<LandscapeTilePod>(), align_of::<LandscapeTilePod>()), (184, 8));
        assert_eq!(offset_of!(LandscapeTilePod, component_ptr), 0);
        assert_eq!(offset_of!(LandscapeTilePod, heightmap_texture_ptr), 8);
        assert_eq!(offset_of!(LandscapeTilePod, transform), 16);
        assert_eq!(offset_of!(LandscapeTilePod, section_base_x), 96);
        assert_eq!(offset_of!(LandscapeTilePod, section_base_y), 100);
        assert_eq!(offset_of!(LandscapeTilePod, component_size_quads), 104);
        assert_eq!(offset_of!(LandscapeTilePod, subsection_size_quads), 108);
        assert_eq!(offset_of!(LandscapeTilePod, num_subsections), 112);
        assert_eq!(offset_of!(LandscapeTilePod, heightmap_scale_bias), 120);
        assert_eq!(offset_of!(LandscapeTilePod, weightmap_scale_bias), 152);

        assert_eq!((size_of::<LiveWorldSubmission>(), align_of::<LiveWorldSubmission>()), (456, 8));
        assert_eq!(offset_of!(LiveWorldSubmission, abi_version), 0);
        assert_eq!(offset_of!(LiveWorldSubmission, world), 8);
        assert_eq!(offset_of!(LiveWorldSubmission, camera), 72);
        assert_eq!(offset_of!(LiveWorldSubmission, statics), 352);
        assert_eq!(offset_of!(LiveWorldSubmission, ism), 368);
        assert_eq!(offset_of!(LiveWorldSubmission, skeletal), 384);
        assert_eq!(offset_of!(LiveWorldSubmission, lights), 400);
        assert_eq!(offset_of!(LiveWorldSubmission, landscapes), 416);
        assert_eq!(offset_of!(LiveWorldSubmission, exe_base), 432);
        assert_eq!(offset_of!(LiveWorldSubmission, water_level_z), 440);
        assert_eq!(offset_of!(LiveWorldSubmission, has_water_level), 448);

        assert_eq!((size_of::<HostTelemetry>(), align_of::<HostTelemetry>()), (200, 8));
        assert_eq!(offset_of!(HostTelemetry, abi_version), 0);
        assert_eq!(offset_of!(HostTelemetry, engine_flavor), 4);
        assert_eq!(offset_of!(HostTelemetry, frame_index), 8);
        assert_eq!(offset_of!(HostTelemetry, active_subsystem_mask), 16);
        assert_eq!(offset_of!(HostTelemetry, verified_bridge_hooks), 76);
        assert_eq!(offset_of!(HostTelemetry, extract_us), 80);
        assert_eq!(offset_of!(HostTelemetry, pixel_hash_fnv1a), 144);
        assert_eq!(offset_of!(HostTelemetry, viewport_width), 152);
        assert_eq!(offset_of!(HostTelemetry, input_ism_batches), 160);
        assert_eq!(offset_of!(HostTelemetry, upload_ms), 168);
        assert_eq!(offset_of!(HostTelemetry, cached_meshes), 176);
        assert_eq!(offset_of!(HostTelemetry, total_drawn_instances), 196);
    }

    #[test]
    fn arki_swapchain_interop_wire_contract_matches_asa_crate_byte_for_byte() {
        assert_eq!(INTEROP_ABI_MAGIC, u32::from_le_bytes(*b"ARKI"));
        assert_eq!(INTEROP_ABI_VERSION, 1);

        // Exact 56-byte SlateCompositeHandoff parity with ark-swapchain-interop & ark-vk-renderer.
        assert_eq!((size_of::<SlateCompositeHandoff>(), align_of::<SlateCompositeHandoff>()), (56, 8));
        assert_eq!(offset_of!(SlateCompositeHandoff, shared_handle_raw), 0);
        assert_eq!(offset_of!(SlateCompositeHandoff, width), 8);
        assert_eq!(offset_of!(SlateCompositeHandoff, height), 12);
        assert_eq!(offset_of!(SlateCompositeHandoff, dxgi_format), 16);
        assert_eq!(offset_of!(SlateCompositeHandoff, blend_mode), 20);
        assert_eq!(offset_of!(SlateCompositeHandoff, scissor_rect), 24);
        assert_eq!(offset_of!(SlateCompositeHandoff, ui_opacity), 40);
        assert_eq!(offset_of!(SlateCompositeHandoff, hdr_paper_white_nits), 44);
        assert_eq!(offset_of!(SlateCompositeHandoff, flags), 48);
        assert_eq!(offset_of!(SlateCompositeHandoff, reserved), 52);

        // ArkInteropConfigC (48 bytes, align 8)
        assert_eq!((size_of::<ArkInteropConfigC>(), align_of::<ArkInteropConfigC>()), (48, 8));
        assert_eq!(offset_of!(ArkInteropConfigC, magic), 0);
        assert_eq!(offset_of!(ArkInteropConfigC, abi_version), 4);
        assert_eq!(offset_of!(ArkInteropConfigC, engine_flavor), 8);
        assert_eq!(offset_of!(ArkInteropConfigC, width), 12);
        assert_eq!(offset_of!(ArkInteropConfigC, height), 16);
        assert_eq!(offset_of!(ArkInteropConfigC, buffer_count), 20);
        assert_eq!(offset_of!(ArkInteropConfigC, dxgi_format), 24);
        assert_eq!(offset_of!(ArkInteropConfigC, initial_mode), 28);
        assert_eq!(offset_of!(ArkInteropConfigC, d3d_adapter_luid), 32);
        assert_eq!(offset_of!(ArkInteropConfigC, vk_adapter_luid), 40);

        // ArkPresentDecisionC (24 bytes, align 8)
        assert_eq!((size_of::<ArkPresentDecisionC>(), align_of::<ArkPresentDecisionC>()), (24, 8));
        assert_eq!(offset_of!(ArkPresentDecisionC, action), 0);
        assert_eq!(offset_of!(ArkPresentDecisionC, fallback_reason), 4);
        assert_eq!(offset_of!(ArkPresentDecisionC, backbuffer_index), 8);
        assert_eq!(offset_of!(ArkPresentDecisionC, skip_renderer_cleanup_armed), 12);
        assert_eq!(offset_of!(ArkPresentDecisionC, resize_epoch), 16);

        // ArkInteropStatsC (96 bytes: 10*u32 = 40 + 7*u64 = 56 -> 96 bytes, align 8)
        assert_eq!((size_of::<ArkInteropStatsC>(), align_of::<ArkInteropStatsC>()), (96, 8));
        assert_eq!(offset_of!(ArkInteropStatsC, abi_version), 0);
        assert_eq!(offset_of!(ArkInteropStatsC, engine_flavor), 4);
        assert_eq!(offset_of!(ArkInteropStatsC, active_mode), 8);
        assert_eq!(offset_of!(ArkInteropStatsC, desired_mode), 12);
        assert_eq!(offset_of!(ArkInteropStatsC, last_fallback_reason), 16);
        assert_eq!(offset_of!(ArkInteropStatsC, width), 20);
        assert_eq!(offset_of!(ArkInteropStatsC, height), 24);
        assert_eq!(offset_of!(ArkInteropStatsC, buffer_count), 28);
        assert_eq!(offset_of!(ArkInteropStatsC, dxgi_format), 32);
        assert_eq!(offset_of!(ArkInteropStatsC, flags), 36);
        assert_eq!(offset_of!(ArkInteropStatsC, resize_epoch), 40);
        assert_eq!(offset_of!(ArkInteropStatsC, total_presents), 48);
        assert_eq!(offset_of!(ArkInteropStatsC, stock_bypasses), 56);
        assert_eq!(offset_of!(ArkInteropStatsC, shadow_frames), 64);
        assert_eq!(offset_of!(ArkInteropStatsC, cutover_frames), 72);
        assert_eq!(offset_of!(ArkInteropStatsC, fallback_events), 80);
        assert_eq!(offset_of!(ArkInteropStatsC, skip_cleanup_acks), 88);

        assert_eq!((size_of::<AdapterLuid>(), align_of::<AdapterLuid>()), (8, 1));
        let luid = AdapterLuid::from_parts(0x0001_2A4F, -3);
        assert_eq!(luid.to_parts(), (0x0001_2A4F, -3));
        assert_eq!(AdapterLuid::from_u64(luid.to_u64()), luid);
        assert!(luid.matches_strict(luid));
        assert!(!AdapterLuid::ZERO.matches_strict(AdapterLuid::ZERO));
    }

    #[test]
    fn loader_fails_closed_when_dll_absent_or_abi_mismatches() {
        let missing = PathBuf::from(r"Z:\nonexistent_dir_ark_bridge\ark_renderer_host.dll");
        let err = HostLibrary::load(&missing).err().expect("missing DLL must fail closed");
        assert_eq!(err, HostLoadError::DllNotFound(missing));

        let missing_interop = PathBuf::from(r"Z:\nonexistent_dir_ark_bridge\ark_swapchain_interop.dll");
        let ierr = InteropLibrary::load(&missing_interop)
            .err()
            .expect("missing interop DLL must fail closed");
        assert_eq!(ierr, InteropLoadError::DllNotFound(missing_interop));

        unsafe extern "C" fn bad_abi_version() -> u32 {
            1
        }
        unsafe extern "C" fn dummy_create(_: *const ArkHostConfigC, _: *mut *mut ArkHostHandle) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn dummy_submit(_: *mut ArkHostHandle, _: *const c_void) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn dummy_render(_: *mut ArkHostHandle, _: *mut HostTelemetry) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn dummy_toggle(_: *mut ArkHostHandle, _: u8, _: u8) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn dummy_tel(_: *const ArkHostHandle, _: *mut HostTelemetry) -> i32 {
            ARK_HOST_OK
        }
        unsafe extern "C" fn dummy_destroy(_: *mut ArkHostHandle) -> i32 {
            ARK_HOST_OK
        }
        let bad_vt = HostVtable {
            abi_version: bad_abi_version,
            create: dummy_create,
            submit_world: dummy_submit,
            render_frame: dummy_render,
            toggle_subsystem: dummy_toggle,
            get_telemetry: dummy_tel,
            destroy: dummy_destroy,
        };
        let cfg = ArkHostConfigC::new_ase_live(1920, 1080, true, SubsystemId::Renderer3D.bit());
        let err = HostSession::from_vtable(bad_vt, None, cfg)
            .err()
            .expect("ABI mismatch must fail closed");
        assert_eq!(err, HostLoadError::AbiMismatch { expected: 2, found: 1 });
    }

    #[test]
    fn mock_host_session_roundtrips_ase_flavor_and_destroys_cleanly() {
        static CREATED_FLAVOR: AtomicU32 = AtomicU32::new(0);
        static SUBMITTED_STATICS: AtomicU32 = AtomicU32::new(0);
        static SUBMITTED_ISM: AtomicU32 = AtomicU32::new(0);
        static DESTROY_COUNT: AtomicI32 = AtomicI32::new(0);

        struct MockHandle {
            mask: u32,
            frames: u64,
        }

        unsafe extern "C" fn mock_abi() -> u32 {
            HOST_ABI_VERSION
        }
        unsafe extern "C" fn mock_create(cfg: *const ArkHostConfigC, out: *mut *mut ArkHostHandle) -> i32 {
            let c = unsafe { &*cfg };
            if c.magic != HOST_ABI_MAGIC || c.abi_version != HOST_ABI_VERSION {
                return ARK_HOST_ERR_ABI_MISMATCH;
            }
            CREATED_FLAVOR.store(c.engine_flavor, Ordering::SeqCst);
            let boxed = Box::new(MockHandle {
                mask: c.initial_subsystem_mask,
                frames: 0,
            });
            unsafe { *out = Box::into_raw(boxed).cast() };
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_submit(h: *mut ArkHostHandle, raw: *const c_void) -> i32 {
            let mh = unsafe { &mut *h.cast::<MockHandle>() };
            let sub = unsafe { &*raw.cast::<LiveWorldSubmission>() };
            if sub.abi_version != HOST_ABI_VERSION {
                return ARK_HOST_ERR_ABI_MISMATCH;
            }
            mh.frames += 1;
            SUBMITTED_STATICS.store(sub.statics.len as u32, Ordering::SeqCst);
            SUBMITTED_ISM.store(sub.ism.len as u32, Ordering::SeqCst);
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_render(h: *mut ArkHostHandle, out: *mut HostTelemetry) -> i32 {
            let mh = unsafe { &*h.cast::<MockHandle>() };
            if !out.is_null() {
                unsafe {
                    *out = HostTelemetry {
                        abi_version: HOST_ABI_VERSION,
                        engine_flavor: ASE_ENGINE_FLAVOR,
                        frame_index: mh.frames,
                        active_subsystem_mask: mh.mask,
                        input_static_instances: SUBMITTED_STATICS.load(Ordering::SeqCst),
                        input_ism_batches: SUBMITTED_ISM.load(Ordering::SeqCst),
                        ..Default::default()
                    };
                }
            }
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_toggle(h: *mut ArkHostHandle, id: u8, on: u8) -> i32 {
            let mh = unsafe { &mut *h.cast::<MockHandle>() };
            let bit = 1u32 << (id as u32);
            if on != 0 {
                mh.mask |= bit;
            } else {
                mh.mask &= !bit;
            }
            ARK_HOST_OK
        }
        unsafe extern "C" fn mock_tel(h: *const ArkHostHandle, out: *mut HostTelemetry) -> i32 {
            unsafe { mock_render(h.cast_mut(), out) }
        }
        unsafe extern "C" fn mock_destroy(h: *mut ArkHostHandle) -> i32 {
            if !h.is_null() {
                drop(unsafe { Box::from_raw(h.cast::<MockHandle>()) });
                DESTROY_COUNT.fetch_add(1, Ordering::SeqCst);
            }
            ARK_HOST_OK
        }

        let vt = HostVtable {
            abi_version: mock_abi,
            create: mock_create,
            submit_world: mock_submit,
            render_frame: mock_render,
            toggle_subsystem: mock_toggle,
            get_telemetry: mock_tel,
            destroy: mock_destroy,
        };
        let before_destroys = DESTROY_COUNT.load(Ordering::SeqCst);
        {
            let cfg = ArkHostConfigC::new_ase_live(1920, 1080, false, SubsystemId::SceneExtraction.bit());
            let mut session = HostSession::from_vtable(vt, None, cfg).expect("create session");
            assert_eq!(CREATED_FLAVOR.load(Ordering::SeqCst), ASE_ENGINE_FLAVOR);
            assert_eq!(session.toggle_subsystem(SubsystemId::Renderer3D, true), ARK_HOST_OK);
            let statics = [StaticMeshInstancePod {
                component_ptr: 0x1111_0000,
                static_mesh_ptr: 0x2222_0000,
                visible: 1,
                ..Default::default()
            }];
            let sub = LiveWorldSubmission {
                abi_version: HOST_ABI_VERSION,
                _pad: 0,
                world: WorldSnapshotHeader {
                    world_ptr: 0x3333_0000,
                    scene_ptr: 0x4444_0000,
                    ..Default::default()
                },
                camera: CameraSnapshot::default(),
                statics: statics.as_slice().into(),
                ism: (&[][..]).into(),
                skeletal: (&[][..]).into(),
                lights: (&[][..]).into(),
                landscapes: (&[][..]).into(),
                exe_base: 0x14000_0000,
                water_level_z: -145.0,
                has_water_level: 1,
                _pad2: 0,
            };
            assert_eq!(session.submit_live_world(&sub), ARK_HOST_OK);
            let (rc, tel) = session.render_frame();
            assert_eq!(rc, ARK_HOST_OK);
            assert_eq!(tel.engine_flavor, ASE_ENGINE_FLAVOR);
            assert_eq!(tel.frame_index, 1);
            assert_eq!(tel.input_static_instances, 1);
            assert_eq!(
                tel.active_subsystem_mask,
                SubsystemId::SceneExtraction.bit() | SubsystemId::Renderer3D.bit()
            );
            let (trc, tel2) = session.telemetry();
            assert_eq!(trc, ARK_HOST_OK);
            assert_eq!(tel2, tel);
        }
        assert_eq!(DESTROY_COUNT.load(Ordering::SeqCst), before_destroys + 1);
    }
}

//! Opt-in ASE (UE 4.5) bridge to `ark_renderer_host.dll` (ABI 2, `EngineFlavor::AseUe45 = 2`).
//!
//! Default OFF (`0` overhead when neither `-arkrustrenderer` nor `ARK_RUST_RENDERER=1` is set).
//! Every UE 4.5 class size, field offset, bitfield mask, virtual slot, and hook RVA comes
//! directly from `ShooterGame.pdb` via `crate::renderer_bridge` (generated at build time by
//! `arkpdb::bindings::generate_renderer_bridge`) — zero hand-coded hex offsets anywhere.

use core::ffi::{CStr, c_void};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::renderer_bridge::{field as rf, rva as rr, size as rs, sym as rsym};

// ---------------------------------------------------------------------------
// 1. C-ABI 2 wire constants & structs (byte-for-byte parity with ark_renderer_host.dll)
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

/// Minimum valid Windows x64 user-mode virtual address (64 KiB null-guard).
const MIN_USER_ADDR: u64 = 0x0000_0000_0001_0000;
/// Maximum canonical Windows x64 user-mode virtual address (128 TiB boundary).
const MAX_USER_ADDR: u64 = 0x0000_7FFF_FFFF_0000;
/// Hard safety cap on any single extracted UE `TArray` element count.
pub const MAX_SAFE_ARRAY_ELEMENTS: usize = 1 << 20;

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
// 2. Opt-in switch gating (default OFF = 0 overhead)
// ---------------------------------------------------------------------------

pub const RUST_RENDERER_SWITCH: &str = "-arkrustrenderer";
pub const RUST_RENDERER_ENV: &str = "ARK_RUST_RENDERER";
pub const RUST_RENDERER_DLL_ENV: &str = "ARK_RENDERER_HOST_DLL";
pub const DEFAULT_HOST_DLL_NAME: &str = "ark_renderer_host.dll";

/// Pure switch + environment check so default-off gating is unit-testable without mutating
/// process environment or command line.
pub fn requested_in(cmdline: &str, env_val: Option<&str>) -> bool {
    if ark_loader_abi::shared::has_switch_in(cmdline, RUST_RENDERER_SWITCH) {
        return true;
    }
    match env_val.map(str::trim) {
        Some(v) => v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("on"),
        None => false,
    }
}

/// Returns `true` ONLY when `-arkrustrenderer` or `ARK_RUST_RENDERER=1` was explicitly requested.
/// When `false`, zero hooks are installed, zero DLLs are loaded, and zero memory is allocated.
pub fn requested() -> bool {
    let env_val = std::env::var(RUST_RENDERER_ENV).ok();
    requested_in(&crate::command_line(), env_val.as_deref())
}

/// Resolves the `ark_renderer_host.dll` path (`ARK_RENDERER_HOST_DLL` override or `<exe_dir>/ark_renderer_host.dll`).
pub fn resolve_host_dll_path(exe_dir: &Path, env_override: Option<&str>) -> PathBuf {
    if let Some(p) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    exe_dir.join(DEFAULT_HOST_DLL_NAME)
}

// ---------------------------------------------------------------------------
// 3. Dynamic loader for `ark_renderer_host.dll` (fail-closed ABI 2 handshake)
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

impl std::fmt::Display for HostLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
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
// 4. PDB-generated ASE hook registry (zero hand-coded RVAs)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AseBridgeHookSpec {
    pub name: &'static str,
    pub subsystem: SubsystemId,
    pub rva: u32,
    pub mangled: &'static str,
}

/// Complete table of PDB-generated ASE render, Slate, and D3D11 handoff hook points.
pub const ASE_BRIDGE_HOOKS: &[AseBridgeHookSpec] = &[
    AseBridgeHookSpec {
        name: "FRendererModule::BeginRenderingViewFamily",
        subsystem: SubsystemId::SceneExtraction,
        rva: rr::FRendererModule_BeginRenderingViewFamily,
        mangled: rsym::FRendererModule_BeginRenderingViewFamily,
    },
    AseBridgeHookSpec {
        name: "FDeferredShadingSceneRenderer::Render",
        subsystem: SubsystemId::Renderer3D,
        rva: rr::FDeferredShadingSceneRenderer_Render,
        mangled: rsym::FDeferredShadingSceneRenderer_Render,
    },
    AseBridgeHookSpec {
        name: "FSlateRHIRenderer::DrawWindows_Private",
        subsystem: SubsystemId::SlateUi,
        rva: rr::FSlateRHIRenderer_DrawWindows_Private,
        mangled: rsym::FSlateRHIRenderer_DrawWindows_Private,
    },
    AseBridgeHookSpec {
        name: "FSlateRHIRenderer::DrawWindows",
        subsystem: SubsystemId::SlateUi,
        rva: rr::FSlateRHIRenderer_DrawWindows,
        mangled: rsym::FSlateRHIRenderer_DrawWindows,
    },
    AseBridgeHookSpec {
        name: "FD3D11Viewport::Present",
        subsystem: SubsystemId::SlateUi,
        rva: rr::FD3D11Viewport_Present,
        mangled: rsym::FD3D11Viewport_Present,
    },
    AseBridgeHookSpec {
        name: "FD3D11DynamicRHI::RHIEndDrawingViewport",
        subsystem: SubsystemId::SlateUi,
        rva: rr::FD3D11DynamicRHI_RHIEndDrawingViewport,
        mangled: rsym::FD3D11DynamicRHI_RHIEndDrawingViewport,
    },
];

// ---------------------------------------------------------------------------
// 5. Guarded MemoryReader & PDB-driven UE 4.5 Scene Extractor
// ---------------------------------------------------------------------------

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

    /// Reads `UWorld` header fields using PDB-generated offsets (`PersistentLevel`, `Levels`,
    /// `Scene`, `PhysicsScene`, `NetDriver`, `TimeSeconds`).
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
    /// Note: UE 4.5 ISM has no per-instance custom float array (`custom_data_floats = 0`); each
    /// element of `PerInstanceSMData` has PDB-verified stride `size::FInstancedStaticMeshInstanceData` (80 B).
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
    /// UE 4.5 uses a single `SpaceBases` `TArray<FTransform>` (`read_buffer_index = 0`).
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

    /// Extracts a `LightPod` from a UE 4.5 `ULightComponent*` (plus subclass-specific fields when
    /// `kind` identifies a point, spot, or directional light).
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
            temperature: 6500.0, // UE 4.5 predates ULightComponent::Temperature (added UE 4.6)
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

    /// Extracts a `LandscapeTilePod` from a UE 4.5 `ULandscapeComponent*`, promoting `FVector4`
    /// (`f32`) heightmap/weightmap scale-bias vectors to ABI 2 `[f64; 4]`.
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

    /// Reads UE 4.5 `UStaticMesh` LOD0 vertex, position, index, section, and material descriptors
    /// purely from PDB-generated offsets.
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
        // `TIndirectArray<FStaticMeshLODResources>` stores an array of `FStaticMeshLODResources*`.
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

        // `FRawStaticIndexBuffer::IndexStorage` is a `TResourceArray<u8, 0>` whose base
        // `TArray<u8>` immediately follows `FResourceArrayInterface` (size from PDB).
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
// 6. Component RTTI classification & Incremental `UWorld` Scene Cache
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
            landscape: call(rr::ULandscapeComponent_ZConstructClass),
        })
    }

    /// Walks `UStruct::SuperStruct` (PDB offset `rf::UStruct_SuperStruct`) to classify a component `UClass*`.
    /// Checks most-derived classes before bases (ISM before StaticMesh, Spot before Point before Light).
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
///
/// Discovers actors incrementally across frames using a bounded per-frame actor budget so
/// opening large ARK maps never hitches the GameThread; once a level finishes initial discovery,
/// subsequent frames refresh only dynamic skeletal/dirty components and rebuild merged POD slices
/// only when level topology changes.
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
        self.needs_publish = false;
    }

    /// Returns `true` when every currently active `ULevel` has finished actor discovery.
    pub fn is_discovery_complete(&self) -> bool {
        !self.active_levels.is_empty()
            && self
                .active_levels
                .iter()
                .all(|lvl| self.levels.get(lvl).is_some_and(|c| c.scan_complete))
    }

    /// Advances incremental world extraction for one frame and returns the extracted
    /// `WorldSnapshotHeader` when `world_ptr` is valid.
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

        // Sync active levels from `UWorld::Levels` (or `PersistentLevel` fallback).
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

        // Incremental discovery pass bounded by `actors_per_frame_budget`.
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
            self.needs_publish = false;
        } else {
            self.refresh_dynamic_components(reader);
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
            // Enqueue `USceneComponent::AttachChildren` for hierarchical component traversal.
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
                    if let Some(pod) = ex.read_light_component(comp_ptr, kind) {
                        level.lights.push(pod);
                    }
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
        }
    }

    /// Steady-state incremental update: refreshes dynamic skeletal meshes and any component
    /// whose `bRenderTransformDirty` / `bRenderDynamicDataDirty` flag is set without re-scanning
    /// static level actors.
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

    /// O(1) targeted refresh of a single cached component by pointer (e.g., when draining
    /// `UWorld::ComponentsThatNeedEndOfFrameUpdate`). Returns `true` if the component is tracked.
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

    /// Builds a zero-copy borrowed ABI 2 [`LiveWorldSubmission`] pointing directly into this
    /// cache's contiguous POD slices.
    pub fn build_submission(
        &self,
        world: WorldSnapshotHeader,
        camera: CameraSnapshot,
        exe_base: u64,
        water_level_z: Option<f64>,
    ) -> LiveWorldSubmission {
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
        }
    }
}

// ---------------------------------------------------------------------------
// 7. D3D11 Shared-Handle Slate Export Scaffold (`IDXGIResource1::CreateSharedHandle`)
// ---------------------------------------------------------------------------

/// `IDXGIResource1` COM IID: `{30961379-4609-4A41-998E-54FE567EE0C1}`.
pub const IID_IDXGI_RESOURCE1: [u8; 16] = [
    0x79, 0x13, 0x96, 0x30, 0x09, 0x46, 0x41, 0x4A, 0x99, 0x8E, 0x54, 0xFE, 0x56, 0x7E, 0xE0, 0xC1,
];

/// DXGI 1.2 shared NT handle access flag (`DXGI_SHARED_RESOURCE_READ`).
pub const DXGI_SHARED_RESOURCE_READ: u32 = 0x8000_0000;

/// Snapshot of an ASE `FD3D11Viewport` backbuffer chain read purely via PDB offsets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct D3D11ViewportSnapshot {
    pub viewport_ptr: u64,
    pub d3d_rhi_ptr: u64,
    pub window_handle: u64,
    pub width: u32,
    pub height: u32,
    pub pixel_format: u32,
    pub fullscreen: bool,
    pub swap_chain_ptr: u64,
    pub backbuffer_rhi_ptr: u64,
    pub d3d11_texture_ptr: u64,
}

/// RAII wrapper for a Win32 NT handle exported from `IDXGIResource1::CreateSharedHandle`
/// ready for zero-copy Vulkan `VK_KHR_external_memory_win32` Slate compositing.
pub struct SharedTextureHandle {
    handle: HANDLE,
    pub source_texture_ptr: u64,
    pub width: u32,
    pub height: u32,
    pub pixel_format: u32,
}

// SAFETY: Win32 NT kernel handles are process-wide and transferable across threads.
unsafe impl Send for SharedTextureHandle {}

impl SharedTextureHandle {
    #[inline]
    pub fn raw(&self) -> HANDLE {
        self.handle
    }
}

impl Drop for SharedTextureHandle {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { CloseHandle(self.handle) };
            self.handle = core::ptr::null_mut();
        }
    }
}

/// Reads `FD3D11Viewport` + `FD3D11TextureBase::Resource` using PDB-generated offsets.
pub fn read_d3d11_viewport_snapshot(
    reader: &impl MemoryReader,
    viewport_ptr: u64,
) -> Option<D3D11ViewportSnapshot> {
    if viewport_ptr == 0 {
        return None;
    }
    let d3d_rhi_ptr = reader.read_u64(viewport_ptr.checked_add(rf::FD3D11Viewport_D3DRHI as u64)?)?;
    let window_handle = reader.read_u64(viewport_ptr.checked_add(rf::FD3D11Viewport_WindowHandle as u64)?)?;
    let width = reader.read_u32(viewport_ptr.checked_add(rf::FD3D11Viewport_SizeX as u64)?)?;
    let height = reader.read_u32(viewport_ptr.checked_add(rf::FD3D11Viewport_SizeY as u64)?)?;
    let fullscreen =
        reader.read_u8(viewport_ptr.checked_add(rf::FD3D11Viewport_bIsFullscreen as u64)?)? != 0;
    let pixel_format = reader.read_u32(viewport_ptr.checked_add(rf::FD3D11Viewport_PixelFormat as u64)?)?;
    let swap_chain_ptr = reader.read_u64(viewport_ptr.checked_add(rf::FD3D11Viewport_SwapChain as u64)?)?;
    let backbuffer_rhi_ptr = reader.read_u64(viewport_ptr.checked_add(rf::FD3D11Viewport_BackBuffer as u64)?)?;
    let d3d11_texture_ptr = if backbuffer_rhi_ptr != 0 {
        reader
            .read_u64(backbuffer_rhi_ptr.checked_add(rf::FD3D11TextureBase_Resource as u64)?)
            .unwrap_or(0)
    } else {
        0
    };
    Some(D3D11ViewportSnapshot {
        viewport_ptr,
        d3d_rhi_ptr,
        window_handle,
        width,
        height,
        pixel_format,
        fullscreen,
        swap_chain_ptr,
        backbuffer_rhi_ptr,
        d3d11_texture_ptr,
    })
}

/// Scaffold managing the shared NT handle exported from ASE's D3D11 Slate backbuffer.
#[derive(Default)]
pub struct D3D11SlateExportScaffold {
    cached: Option<SharedTextureHandle>,
}

impl D3D11SlateExportScaffold {
    pub const fn new() -> Self {
        Self { cached: None }
    }

    /// Exports an `IDXGIResource1` NT shared handle from a live `ID3D11Texture2D*` (created with
    /// `D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX`).
    ///
    /// # Safety
    /// `snapshot.d3d11_texture_ptr` must point to a live COM `ID3D11Resource` on the active D3D11 device.
    pub unsafe fn export_from_snapshot(
        &mut self,
        snapshot: D3D11ViewportSnapshot,
    ) -> Result<&SharedTextureHandle, i32> {
        if let Some(ref existing) = self.cached {
            if existing.source_texture_ptr == snapshot.d3d11_texture_ptr
                && existing.width == snapshot.width
                && existing.height == snapshot.height
            {
                return Ok(self.cached.as_ref().unwrap());
            }
        }
        self.cached = None;
        if snapshot.d3d11_texture_ptr == 0 {
            return Err(ARK_HOST_ERR_NULL_PTR);
        }
        // COM vtable slots:
        // IUnknown: 0 = QueryInterface, 1 = AddRef, 2 = Release
        // IDXGIResource1 inherits IUnknown(3) + IDXGIObject(4) + IDXGIDeviceSubObject(1) + IDXGIResource(4)
        //   slot 12 = CreateSubresourceSurface, slot 13 = CreateSharedHandle
        type QueryInterfaceFn = unsafe extern "system" fn(*mut c_void, *const u8, *mut *mut c_void) -> i32;
        type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
        type CreateSharedHandleFn = unsafe extern "system" fn(
            *mut c_void,
            *const c_void,
            u32,
            *const u16,
            *mut HANDLE,
        ) -> i32;

        let unk = snapshot.d3d11_texture_ptr as *mut c_void;
        let vt = unsafe { *(unk as *const *const usize) };
        let qi: QueryInterfaceFn = unsafe { core::mem::transmute(*vt.add(0)) };
        let mut dxgi_res1: *mut c_void = core::ptr::null_mut();
        let hr = unsafe { qi(unk, IID_IDXGI_RESOURCE1.as_ptr(), &mut dxgi_res1) };
        if hr < 0 || dxgi_res1.is_null() {
            return Err(hr);
        }
        let res1_vt = unsafe { *(dxgi_res1 as *const *const usize) };
        let create_shared: CreateSharedHandleFn = unsafe { core::mem::transmute(*res1_vt.add(13)) };
        let release: ReleaseFn = unsafe { core::mem::transmute(*res1_vt.add(2)) };
        let mut nt_handle: HANDLE = core::ptr::null_mut();
        let hr2 = unsafe {
            create_shared(
                dxgi_res1,
                core::ptr::null(),
                DXGI_SHARED_RESOURCE_READ,
                core::ptr::null(),
                &mut nt_handle,
            )
        };
        unsafe { release(dxgi_res1) };
        if hr2 < 0 || nt_handle.is_null() {
            return Err(hr2);
        }
        self.cached = Some(SharedTextureHandle {
            handle: nt_handle,
            source_texture_ptr: snapshot.d3d11_texture_ptr,
            width: snapshot.width,
            height: snapshot.height,
            pixel_format: snapshot.pixel_format,
        });
        Ok(self.cached.as_ref().unwrap())
    }

    pub fn clear(&mut self) {
        self.cached = None;
    }

    pub fn cached(&self) -> Option<&SharedTextureHandle> {
        self.cached.as_ref()
    }
}

// ---------------------------------------------------------------------------
// 8. Live runtime state & `FRendererModule::BeginRenderingViewFamily` hook
// ---------------------------------------------------------------------------

struct LiveBridgeRuntime {
    session: HostSession,
    cache: AseLiveSceneCache,
    classes: Option<AseComponentClasses>,
    slate_export: D3D11SlateExportScaffold,
    exe_base: u64,
    frames_submitted: u64,
}

static RUNTIME: Mutex<Option<LiveBridgeRuntime>> = Mutex::new(None);
static INSTALLED: AtomicBool = AtomicBool::new(false);
static ORIG_BEGIN_RENDERING: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn hook_begin_rendering_view_family(
    this: *mut c_void,
    canvas: *mut c_void,
    view_family: *const c_void,
) {
    if !crate::host::is_deactivated() && !view_family.is_null() {
        if let Ok(mut guard) = RUNTIME.try_lock() {
            if let Some(rt) = guard.as_mut() {
                let mem = ProcessMemory;
                let gworld_proxy = rt.exe_base.wrapping_add(rr::GWorld as u64);
                if let Some(world_ptr) = mem.read_u64(gworld_proxy.wrapping_add(rf::UWorldProxy_World as u64)) {
                    if world_ptr != 0 {
                        if rt.classes.is_none() {
                            rt.classes = unsafe { AseComponentClasses::resolve_live(rt.exe_base as usize) };
                        }
                        if let Some(classes) = rt.classes {
                            let ex = AseSceneExtractor::new(&mem);
                            if let Some(world_hdr) = rt.cache.extract_incremental(&mem, &classes, world_ptr) {
                                if let Some(camera) =
                                    ex.read_camera_from_view_family(view_family as u64, world_hdr.scene_ptr)
                                {
                                    let sub = rt.cache.build_submission(world_hdr, camera, rt.exe_base, None);
                                    let rc = rt.session.submit_live_world(&sub);
                                    if rc == ARK_HOST_OK {
                                        rt.frames_submitted += 1;
                                        let _ = rt.session.render_frame();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let orig = ORIG_BEGIN_RENDERING.load(Ordering::Acquire);
    if orig != 0 {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void) =
            unsafe { core::mem::transmute(orig) };
        unsafe { f(this, canvas, view_family) };
    }
}

/// Installs the opt-in ASE -> `ark_renderer_host.dll` bridge (`EngineFlavor::AseUe45 = 2`).
///
/// Fails closed (leaves stock D3D11 rendering untouched with 0 hooks installed) if:
/// - `-arkrustrenderer` / `ARK_RUST_RENDERER=1` was not requested,
/// - `ark_renderer_host.dll` is missing, unreadable, missing any export, or mismatches ABI 2, or
/// - `FRendererModule` vtable symbol cannot be resolved.
pub fn install() {
    if !requested() || INSTALLED.load(Ordering::Acquire) {
        return;
    }
    let env_override = std::env::var(RUST_RENDERER_DLL_ENV).ok();
    let dll_path = resolve_host_dll_path(&crate::exe_dir(), env_override.as_deref());
    let cfg = ArkHostConfigC::new_ase_live(
        1920,
        1080,
        true,
        SubsystemId::SceneExtraction.bit() | SubsystemId::Renderer3D.bit(),
    );
    let session = match HostSession::load_and_create(&dll_path, cfg) {
        Ok(s) => s,
        Err(e) => {
            crate::log(&format!("host_bridge: fail-closed (stock D3D11 preserved): {e}"));
            return;
        }
    };

    let base = crate::exe_base();
    let vt_addr = base + rr::FRendererModule_VTable as usize;
    let orig_fn = base + rr::FRendererModule_BeginRenderingViewFamily as usize;
    if let Err(e) = unsafe {
        crate::host::hook_vtable(
            vt_addr,
            64,
            orig_fn,
            hook_begin_rendering_view_family as *const () as usize,
            &ORIG_BEGIN_RENDERING,
        )
    } {
        crate::log(&format!(
            "host_bridge: failed to hook FRendererModule::BeginRenderingViewFamily ({e}); tearing down host"
        ));
        drop(session);
        return;
    }

    if let Ok(mut guard) = RUNTIME.lock() {
        *guard = Some(LiveBridgeRuntime {
            session,
            cache: AseLiveSceneCache::default(),
            classes: None,
            slate_export: D3D11SlateExportScaffold::new(),
            exe_base: base as u64,
            frames_submitted: 0,
        });
    }
    INSTALLED.store(true, Ordering::Release);
    crate::log(&format!(
        "host_bridge: active (EngineFlavor::AseUe45={}, ABI={}, dll={}, hooks={})",
        ASE_ENGINE_FLAVOR,
        HOST_ABI_VERSION,
        dll_path.display(),
        ASE_BRIDGE_HOOKS.len()
    ));
}

/// Drains GPU work, closes exported Slate shared handles, and tears down `ark_renderer_host.dll`
/// cleanly on payload hot-swap or shutdown (`0` leaks).
pub fn on_deactivate() {
    if !INSTALLED.swap(false, Ordering::AcqRel) {
        return;
    }
    if let Ok(mut guard) = RUNTIME.lock() {
        if let Some(mut rt) = guard.take() {
            rt.slate_export.clear();
            let submitted = rt.frames_submitted;
            drop(rt);
            crate::log(&format!("host_bridge: cleanly destroyed after {submitted} submitted frame(s)"));
        }
    }
}

// ---------------------------------------------------------------------------
// 9. Comprehensive Offline Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};
    use std::sync::atomic::{AtomicI32, AtomicU32};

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
    fn abi2_struct_sizes_alignments_and_field_offsets_match_asa_host_byte_for_byte() {
        // Exact byte-for-byte parity with `asa-render/crates/ark-ue-bridge/src/{host_abi.rs,extract.rs}`.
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
    fn default_off_zero_overhead_and_opt_in_gating() {
        assert!(!requested_in("ShooterGame.exe -NoBattlEye", None));
        assert!(!requested_in("ShooterGame.exe -NoBattlEye", Some("0")));
        assert!(!requested_in("ShooterGame.exe -NoBattlEye", Some("false")));
        assert!(!requested_in("ShooterGame.exe -arkrustrendererx", None));

        assert!(requested_in("ShooterGame.exe -arkrustrenderer", None));
        assert!(requested_in("ShooterGame.exe -ArkRustRenderer -nosplash", None));
        assert!(requested_in("ShooterGame.exe", Some("1")));
        assert!(requested_in("ShooterGame.exe", Some("true")));
        assert!(requested_in("ShooterGame.exe", Some("YES")));
        assert!(requested_in("ShooterGame.exe", Some(" on ")));

        let exe_dir = PathBuf::from(r"C:\ARK\Win64");
        assert_eq!(
            resolve_host_dll_path(&exe_dir, None),
            PathBuf::from(r"C:\ARK\Win64\ark_renderer_host.dll")
        );
        assert_eq!(
            resolve_host_dll_path(&exe_dir, Some(r"D:\custom\host.dll")),
            PathBuf::from(r"D:\custom\host.dll")
        );
    }

    #[test]
    fn pdb_generated_hooks_and_sizes_are_nonzero() {
        assert_eq!(crate::renderer_bridge::GENERATED_CLASS_COUNT, arkpdb::bindings::RENDERER_SIZES.len());
        assert_eq!(crate::renderer_bridge::GENERATED_FIELD_COUNT, arkpdb::bindings::RENDERER_FIELDS.len());
        assert_eq!(crate::renderer_bridge::GENERATED_VIRTUAL_COUNT, arkpdb::bindings::RENDERER_VIRTUALS.len());
        assert_eq!(
            crate::renderer_bridge::GENERATED_SYMBOL_RVA_COUNT,
            arkpdb::bindings::RENDERER_SYMBOLS.len()
        );
        assert_eq!(rs::FTransform, 48);
        assert_eq!(rs::FInstancedStaticMeshInstanceData, 80);
        assert!(rs::UWorld > 0x400);
        assert!(rs::FSceneView > 0x200);
        assert!(rs::FD3D11Viewport >= 0xC0);
        for hook in ASE_BRIDGE_HOOKS {
            assert_ne!(hook.rva, 0, "PDB-generated RVA for {} must be non-zero", hook.name);
            assert!(hook.mangled.starts_with('?'));
        }
    }

    #[test]
    fn loader_fails_closed_when_dll_absent_or_abi_mismatches() {
        let missing = PathBuf::from(r"Z:\nonexistent_dir_ark_bridge\ark_renderer_host.dll");
        let err = HostLibrary::load(&missing).err().expect("missing DLL must fail closed");
        assert_eq!(err, HostLoadError::DllNotFound(missing));

        unsafe extern "C" fn bad_abi_version() -> u32 {
            1 // old ABI 1 instead of ABI 2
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

    #[test]
    fn incremental_ue45_world_extraction_traverses_all_component_kinds_using_pdb_offsets() {
        const BASE: u64 = 0x0000_0001_0000_0000;
        let mut mem = vec![0u8; 0x20000];

        // Synthetic UClass hierarchy (all SuperStruct links use PDB offset `rf::UStruct_SuperStruct`).
        let cls_scene = BASE + 0x0100;
        let cls_static = BASE + 0x0200;
        let cls_ism = BASE + 0x0300;
        let cls_skel = BASE + 0x0400;
        let cls_light = BASE + 0x0500;
        let cls_point = BASE + 0x0600;
        let cls_spot = BASE + 0x0700;
        let cls_dir = BASE + 0x0800;
        let cls_land = BASE + 0x0900;
        let cls_custom_static_sub = BASE + 0x0A00; // derived BP static mesh component

        put_u64(&mut mem, 0x0200 + rf::UStruct_SuperStruct, cls_scene);
        put_u64(&mut mem, 0x0300 + rf::UStruct_SuperStruct, cls_static);
        put_u64(&mut mem, 0x0400 + rf::UStruct_SuperStruct, cls_scene);
        put_u64(&mut mem, 0x0500 + rf::UStruct_SuperStruct, cls_scene);
        put_u64(&mut mem, 0x0600 + rf::UStruct_SuperStruct, cls_light);
        put_u64(&mut mem, 0x0700 + rf::UStruct_SuperStruct, cls_point);
        put_u64(&mut mem, 0x0800 + rf::UStruct_SuperStruct, cls_light);
        put_u64(&mut mem, 0x0900 + rf::UStruct_SuperStruct, cls_scene);
        put_u64(&mut mem, 0x0A00 + rf::UStruct_SuperStruct, cls_static);

        let classes = AseComponentClasses {
            scene: cls_scene,
            static_mesh: cls_static,
            ism: cls_ism,
            skeletal_mesh: cls_skel,
            light: cls_light,
            point_light: cls_point,
            spot_light: cls_spot,
            directional_light: cls_dir,
            landscape: cls_land,
        };

        // UWorld at +0x1000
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

        // 5 actors in ULevel::Actors
        let actor_offs = [0x3000usize, 0x3800, 0x4000, 0x4800, 0x5000];
        put_tarray(&mut mem, level_off + rf::ULevel_Actors, BASE + actors_arr_off as u64, 5, 5);
        for (i, &a_off) in actor_offs.iter().enumerate() {
            put_u64(&mut mem, actors_arr_off + i * 8, BASE + a_off as u64);
        }

        // Actor 0 -> derived StaticMeshComponent at +0x6000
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

        // Actor 1 -> InstancedStaticMeshComponent at +0x7000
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

        // Actor 2 -> SkeletalMeshComponent at +0x8000 (also attach a SpotLight child to verify AttachChildren walk!)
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
            .copy_from_slice(&[128, 200, 255, 255]); // BGRA
        put_u32(
            &mut mem,
            spot_off + rf::ULightComponentBase_CastShadows,
            rf::ULightComponentBase_CastShadows_MASK,
        );
        put_f32(&mut mem, spot_off + rf::UPointLightComponent_AttenuationRadius, 1200.0);
        put_f32(&mut mem, spot_off + rf::USpotLightComponent_InnerConeAngle, 22.0);
        put_f32(&mut mem, spot_off + rf::USpotLightComponent_OuterConeAngle, 44.0);

        // Actor 3 -> DirectionalLightComponent at +0xA000
        let dir_off = 0xA000;
        put_u64(&mut mem, actor_offs[3] + rf::AActor_RootComponent, BASE + dir_off as u64);
        put_u64(&mut mem, dir_off + rf::UObjectBase_Class, cls_dir);
        put_ue45_transform(
            &mut mem,
            dir_off + rf::USceneComponent_ComponentToWorld,
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 10000.0],
            [1.0, 1.0, 1.0],
        );
        put_u32(&mut mem, dir_off + rf::USceneComponent_bVisible, rf::USceneComponent_bVisible_MASK);
        put_f32(&mut mem, dir_off + rf::ULightComponentBase_Intensity, 3.14);
        mem[dir_off + rf::ULightComponentBase_LightColor..dir_off + rf::ULightComponentBase_LightColor + 4]
            .copy_from_slice(&[255, 255, 255, 255]);
        put_f32(&mut mem, dir_off + rf::UDirectionalLightComponent_LightSourceAngle, 0.53);

        // Actor 4 -> LandscapeComponent at +0xB000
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

        // Budget = 2 actors/frame -> requires 3 frames to finish all 5 actors incrementally.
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

        // Frame 4: steady-state incremental refresh (dino moved + static mesh marked dirty).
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
        assert_eq!(cache.discovery_passes, 3); // zero re-discovery
        assert_eq!(cache.incremental_refreshes, refreshes_before + 1);
        assert_eq!(cache.skeletal[0].transform.translation_xyz, [999.0, 888.0, 777.0]);
        assert_eq!(cache.statics[0].transform.translation_xyz, [2000.0, -4000.0, 100.0]);

        // O(1) targeted refresh of a light component via `slots` index.
        put_f32(&mut mem, dir_off + rf::ULightComponentBase_Intensity, 7.5);
        let reader5 = SliceMemory::new(BASE, &mem);
        assert!(cache.refresh_component(&reader5, BASE + dir_off as u64));
        assert!(!cache.refresh_component(&reader5, BASE + 0x1FFF0));
        assert_eq!(cache.lights[1].intensity, 7.5);

        let sub = cache.build_submission(w3, CameraSnapshot::default(), BASE, Some(-145.0));
        assert_eq!(sub.abi_version, HOST_ABI_VERSION);
        assert_eq!(sub.statics.len, 1);
        assert_eq!(sub.ism.len, 1);
        assert_eq!(sub.skeletal.len, 1);
        assert_eq!(sub.lights.len, 2);
        assert_eq!(sub.landscapes.len, 1);
        assert_eq!(sub.has_water_level, 1);
    }

    #[test]
    fn camera_static_mesh_texture_and_d3d11_viewport_extract_from_pdb_offsets() {
        const BASE: u64 = 0x0000_0002_0000_0000;
        let mut mem = vec![0u8; 0x10000];

        // 1. FSceneViewFamily -> FSceneView -> FViewMatrices (f32 -> f64 CameraSnapshot)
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
        // Valid reversed-Z projection (proj[0] > 0, proj[5] > 0) and identity view (view[15] == 1.0)
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ProjMatrix + rf::FMatrix_M, 1.2);
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ProjMatrix + rf::FMatrix_M + 5 * 4, 2.13);
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ViewMatrix + rf::FMatrix_M, 1.0);
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ViewMatrix + rf::FMatrix_M + 5 * 4, 1.0);
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ViewMatrix + rf::FMatrix_M + 10 * 4, 1.0);
        put_f32(&mut mem, vm_off + rf::FViewMatrices_ViewMatrix + rf::FMatrix_M + 15 * 4, 1.0);

        // 2. UStaticMesh -> FStaticMeshRenderData -> FStaticMeshLODResources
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

        // 3. UTexture2D -> FTexturePlatformData -> FTexture2DMipMap -> FUntypedBulkData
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

        // 4. FD3D11Viewport -> FD3D11TextureBase::Resource
        let vp_off = 0x6000;
        let bb_off = 0x6400;
        put_u64(&mut mem, vp_off + rf::FD3D11Viewport_D3DRHI, BASE + 0x7000);
        put_u64(&mut mem, vp_off + rf::FD3D11Viewport_WindowHandle, 0x0012_3456);
        put_u32(&mut mem, vp_off + rf::FD3D11Viewport_SizeX, 1920);
        put_u32(&mut mem, vp_off + rf::FD3D11Viewport_SizeY, 1080);
        put_u8(&mut mem, vp_off + rf::FD3D11Viewport_bIsFullscreen, 0);
        put_u32(&mut mem, vp_off + rf::FD3D11Viewport_PixelFormat, 2);
        put_u64(&mut mem, vp_off + rf::FD3D11Viewport_SwapChain, BASE + 0x7100);
        put_u64(&mut mem, vp_off + rf::FD3D11Viewport_BackBuffer, BASE + bb_off as u64);
        put_u64(&mut mem, bb_off + rf::FD3D11TextureBase_Resource, BASE + 0x7200);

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

        let vp = read_d3d11_viewport_snapshot(&reader, BASE + vp_off as u64).expect("valid viewport");
        assert_eq!((vp.width, vp.height), (1920, 1080));
        assert_eq!(vp.swap_chain_ptr, BASE + 0x7100);
        assert_eq!(vp.d3d11_texture_ptr, BASE + 0x7200);
        let mut scaffold = D3D11SlateExportScaffold::new();
        assert!(scaffold.cached().is_none());
        let null_vp = D3D11ViewportSnapshot {
            d3d11_texture_ptr: 0,
            ..vp
        };
        assert_eq!(unsafe { scaffold.export_from_snapshot(null_vp) }.err(), Some(ARK_HOST_ERR_NULL_PTR));
    }
}

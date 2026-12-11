//! Opt-in ASA 98.15 world submission to ark_renderer_host.dll with stock Slate and present.

use std::ffi::{CStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use ark_ue_bridge::hooks::{
    ENGINE_GET_CURRENT_PLAY_WORLD, RENDERER_BEGIN_VIEW_FAMILY, RENDERER_PER_FRAME_CLEANUP_IF_SKIP,
};
use ark_ue_bridge::host_abi::{
    ASA_ENGINE_FLAVOR, ArkHostConfigC, CameraSnapshot, HOST_ABI_VERSION, HOST_LIVE_INGRESS,
    HostTelemetry, LiveWorldSubmission,
};
use ark_ue_bridge::live_scene::{ComponentClasses, LiveSceneScratch};
use ark_ue_bridge::{
    ALL_HOOKS, ARK_CLIENT_98_15, CLIENT_98_15_LAYOUT, MemoryReader, RawProcessMemory, SubsystemId,
    globals, verify_pe64_file,
};

use crate::cutover::{self, ArkHostInteropDescC};
use crate::host_abi::{
    ClientHostApi, LiveCutoverAuditPod, RENDERER_HOST_ABI_VERSION, parity_audit_out_path,
};
use crate::opt_registry::{self, ids::RENDERER_3D};

const _: () = {
    assert!(HOST_ABI_VERSION == 3);
    assert!(RENDERER_HOST_ABI_VERSION == HOST_ABI_VERSION);
};

const RENDERER_FLAG: &str = "ASA_RUST_RENDERER";
const GGAME_THREAD_ID: u64 = 0x0DEA_910C;
// The hidden proof can retain native mesh vertex/index arrays and inline texture mips as UE
// serializes them. Each edit supplies bNeedsCPUAccess=true (or bDiscardInternalCopy=false for
// UTexture2D inline mips) at verified ArkAscended.exe 98.15 sites.
const RETAIN_MESH_CPU: &[(u32, &[u8], &[u8])] = &[
    // Inline static LOD: FPositionVertexBuffer::Serialize (bNeedsCPUAccess = 1)
    (
        0x0364_331A,
        &[0x45, 0x0F, 0xB6, 0xC6],
        &[0x41, 0xB0, 0x01, 0x90],
    ),
    // Inline static LOD: FStaticMeshVertexBuffer::Serialize (normals + UVs, bNeedsCPUAccess = 1)
    (
        0x0364_3326,
        &[0x45, 0x0F, 0xB6, 0xC6],
        &[0x41, 0xB0, 0x01, 0x90],
    ),
    // Inline static LOD: FRawStaticIndexBuffer::Serialize (bNeedsCPUAccess = 1)
    (
        0x0364_3353,
        &[0x45, 0x0F, 0xB6, 0xC6],
        &[0x41, 0xB0, 0x01, 0x90],
    ),
    // Streamed static LOD: FPositionVertexBuffer::AllocateData (bNeedsCPUAccess = 1)
    (0x0364_743F, &[0x33, 0xD2], &[0xB2, 0x01]),
    // Streamed static LOD: FStaticMeshVertexBuffer::AllocateData (normals + UVs, bNeedsCPUAccess = 1)
    (0x0364_75D3, &[0x33, 0xD2], &[0xB2, 0x01]),
    // Streamed static LOD: FRawStaticIndexBuffer::Serialize (bNeedsCPUAccess = 1)
    (0x0364_766A, &[0x45, 0x33, 0xC0], &[0x41, 0xB0, 0x01]),
    // Skeletal LOD (inline): bNeedsCPUAccess = 1
    (0x0357_9CF1, &[0x45, 0x32, 0xED], &[0x41, 0xB5, 0x01]),
    (
        0x0357_9CFB,
        &[0x44, 0x0F, 0xB6, 0xE8],
        &[0x41, 0xB5, 0x01, 0x90],
    ),
    // Skeletal LOD (streamed): SerializeStreamedData bNeedsCPUAccess = 1 (xor cl,cl -> mov cl,1)
    (0x029F_69FE, &[0x32, 0xC9], &[0xB1, 0x01]),
    // UTexture2D inline mips (HeightmapTexture + albedo tail mips): FBulkData::GetCopy bDiscardInternalCopy = 0
    (0x036C_5C89, &[0x41, 0xB0, 0x01], &[0x41, 0xB0, 0x00]),
    // Nanite::FStreamingManager::Add (`0x0349DEAA`): retain CPU `RootData` (`[r12+0x00]`) &
    // `HierarchyNodes` (`[r12+0x38]`) after GPU upload so our live Nanite decoder reads high-poly clusters.
    // Verified @ `ArkAscended.exe` 98.15 (TS `0x8B49AECB`):
    //   `0x0349E6C0`: `mov [r12+8], r13d` -> 5x NOP (preserve RootData.ArrayNum)
    //   `0x0349E6C8`: `je +0x17`          -> `jmp +0x17` (skip FMemory::Free(RootData))
    //   `0x0349E6E6`: `mov [r12+40h], r13d` -> 5x NOP (preserve HierarchyNodes.ArrayNum)
    //   `0x0349E6EE`: `je +0x1C`          -> `jmp +0x1C` (skip FMemory::Free(HierarchyNodes))
    (
        0x0349_E6C0,
        &[0x45, 0x89, 0x6C, 0x24, 0x08],
        &[0x90, 0x90, 0x90, 0x90, 0x90],
    ),
    (0x0349_E6C8, &[0x74, 0x17], &[0xEB, 0x17]),
    (
        0x0349_E6E6,
        &[0x45, 0x89, 0x6C, 0x24, 0x40],
        &[0x90, 0x90, 0x90, 0x90, 0x90],
    ),
    (0x0349_E6EE, &[0x74, 0x1C], &[0xEB, 0x1C]),
];

type Handle = *mut c_void;
type Observe = unsafe extern "system" fn(*mut c_void);
type CutoverDecide = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> u8;
type PerFrameCleanup = unsafe extern "system" fn(*mut c_void);
type SetObserver = unsafe extern "C" fn(*const AtomicUsize, usize, Option<Observe>) -> i32;
type SetCutover =
    unsafe extern "C" fn(*const AtomicUsize, usize, usize, Option<CutoverDecide>) -> i32;
type Create = unsafe extern "C" fn(*const ArkHostConfigC, *mut Handle) -> i32;
type Toggle = unsafe extern "C" fn(Handle, u8, u8) -> i32;
type Submit = unsafe extern "C" fn(Handle, *const LiveWorldSubmission) -> i32;
type Render = unsafe extern "C" fn(Handle, *mut HostTelemetry) -> i32;
type Destroy = unsafe extern "C" fn(Handle) -> i32;
type ConfigureInterop = unsafe extern "C" fn(Handle, *const ArkHostInteropDescC) -> i32;
type TeardownInterop = unsafe extern "C" fn(Handle) -> i32;
type QueryVkLuid = unsafe extern "C" fn(Handle, *mut u64) -> i32;
type RenderInteropFrame =
    unsafe extern "C" fn(Handle, u32, u64, u64, *mut HostTelemetry) -> i32;
type UpdateCamera = unsafe extern "C" fn(Handle, *const CameraSnapshot, f64) -> i32;
type SetCutoverAudit = unsafe extern "C" fn(Handle, *const LiveCutoverAuditPod) -> i32;
type DumpParityAudit = unsafe extern "C" fn(Handle, *const u8, usize) -> i32;
type LastPassGpuMs = crate::host_abi::ArkHostLastPassGpuMsFn;
type GetWorld = unsafe extern "system" fn(u64) -> u64;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(path: *const u16, file: Handle, flags: u32) -> Handle;
    fn FreeLibrary(module: Handle) -> i32;
    fn GetProcAddress(module: Handle, name: *const u8) -> *const c_void;
    fn GetModuleHandleExW(flags: u32, address: *const u16, out: *mut Handle) -> i32;
    fn GetCurrentThreadId() -> u32;
}

struct Library(Handle);

impl Library {
    fn open(path: &Path) -> Result<Self, String> {
        if !path.is_absolute() {
            return Err("renderer DLL path must be absolute".into());
        }
        let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // Resolve the named file and its dependencies in its own directory and System32.
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), 0x0100 | 0x0800) };
        if module.is_null() {
            return Err(format!(
                "LoadLibraryExW failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self(module))
    }

    fn symbol(&self, name: &CStr) -> Result<*const c_void, String> {
        let ptr = unsafe { GetProcAddress(self.0, name.as_ptr().cast()) };
        if ptr.is_null() {
            Err(format!(
                "missing renderer export {}",
                name.to_string_lossy()
            ))
        } else {
            Ok(ptr)
        }
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

pub(crate) struct RendererHost {
    _module: Library,
    handle: Handle,
    toggle: Toggle,
    submit: Submit,
    render: Render,
    destroy: Destroy,
    configure_interop_fn: Option<ConfigureInterop>,
    teardown_interop_fn: Option<TeardownInterop>,
    query_vk_luid_fn: Option<QueryVkLuid>,
    render_interop_frame_fn: Option<RenderInteropFrame>,
    update_camera_fn: Option<UpdateCamera>,
    set_cutover_audit_fn: Option<SetCutoverAudit>,
    dump_parity_audit_fn: Option<DumpParityAudit>,
    last_pass_gpu_ms_fn: Option<LastPassGpuMs>,
}

// `ArkHostHandle` internally synchronizes ingress (`pending_live`) and render (`state`) with
// lock-decoupled mutexes so GameThread and RHIThread never block each other.
unsafe impl Send for RendererHost {}
unsafe impl Sync for RendererHost {}

impl RendererHost {
    fn open(path: &Path) -> Result<Self, String> {
        let library = Library::open(path)?;
        // The version export is the stable handshake. Other symbols are used only after a match.
        let version: unsafe extern "C" fn() -> u32 =
            unsafe { std::mem::transmute(library.symbol(c"ark_host_abi_version")?) };
        let actual = unsafe { version() };
        if actual != HOST_ABI_VERSION {
            return Err(format!(
                "renderer ABI {actual}, expected {HOST_ABI_VERSION}"
            ));
        }
        let create: Create = unsafe { std::mem::transmute(library.symbol(c"ark_host_create")?) };
        let toggle: Toggle =
            unsafe { std::mem::transmute(library.symbol(c"ark_host_toggle_subsystem")?) };
        let submit: Submit =
            unsafe { std::mem::transmute(library.symbol(c"ark_host_submit_world")?) };
        let render: Render =
            unsafe { std::mem::transmute(library.symbol(c"ark_host_render_frame")?) };
        let destroy: Destroy = unsafe { std::mem::transmute(library.symbol(c"ark_host_destroy")?) };
        library.symbol(c"ark_host_get_telemetry")?;

        let configure_interop_fn: Option<ConfigureInterop> = library
            .symbol(c"ark_host_configure_interop")
            .ok()
            .map(|p| unsafe { std::mem::transmute(p) });
        let teardown_interop_fn: Option<TeardownInterop> = library
            .symbol(c"ark_host_teardown_interop")
            .ok()
            .map(|p| unsafe { std::mem::transmute(p) });
        let query_vk_luid_fn: Option<QueryVkLuid> = library
            .symbol(c"ark_host_query_vk_luid")
            .ok()
            .map(|p| unsafe { std::mem::transmute(p) });
        let render_interop_frame_fn: Option<RenderInteropFrame> = library
            .symbol(c"ark_host_render_interop_frame")
            .ok()
            .map(|p| unsafe { std::mem::transmute(p) });
        let update_camera_fn: Option<UpdateCamera> = library
            .symbol(c"ark_host_update_camera")
            .ok()
            .map(|p| unsafe { std::mem::transmute(p) });
        let set_cutover_audit_fn: Option<SetCutoverAudit> = library
            .symbol(c"ark_host_set_cutover_audit")
            .ok()
            .map(|p| unsafe { std::mem::transmute(p) });
        let dump_parity_audit_fn: Option<DumpParityAudit> = library
            .symbol(c"ark_host_dump_parity_audit")
            .ok()
            .map(|p| unsafe { std::mem::transmute(p) });
        let last_pass_gpu_ms_fn: Option<LastPassGpuMs> = library
            .symbol(c"ark_host_last_pass_gpu_ms")
            .ok()
            .map(|p| unsafe { std::mem::transmute(p) });

        let mut config = ArkHostConfigC::new(ASA_ENGINE_FLAVOR, 1920, 1080, true);
        config.mode = HOST_LIVE_INGRESS;
        let mut handle = null_mut();
        let rc = unsafe { create(&config, &mut handle) };
        if rc != 0 || handle.is_null() {
            return Err(format!("ark_host_create returned {rc}"));
        }
        Ok(Self {
            _module: library,
            handle,
            toggle,
            submit,
            render,
            destroy,
            configure_interop_fn,
            teardown_interop_fn,
            query_vk_luid_fn,
            render_interop_frame_fn,
            update_camera_fn,
            set_cutover_audit_fn,
            dump_parity_audit_fn,
            last_pass_gpu_ms_fn,
        })
    }

    pub(crate) fn has_interop_exports(&self) -> bool {
        self.configure_interop_fn.is_some()
            && self.teardown_interop_fn.is_some()
            && self.query_vk_luid_fn.is_some()
            && self.render_interop_frame_fn.is_some()
    }

    pub(crate) fn configure_interop(&self, desc: &ArkHostInteropDescC) -> i32 {
        let Some(f) = self.configure_interop_fn else {
            return -6;
        };
        unsafe { f(self.handle, desc) }
    }

    pub(crate) fn teardown_interop(&self) {
        if let Some(f) = self.teardown_interop_fn {
            unsafe {
                let _ = f(self.handle);
            }
        }
    }

    pub(crate) fn query_vk_luid(&self) -> Result<u64, String> {
        let Some(f) = self.query_vk_luid_fn else {
            return Err("missing ark_host_query_vk_luid export".into());
        };
        let mut luid = 0u64;
        let rc = unsafe { f(self.handle, &mut luid) };
        if rc != 0 || luid == 0 {
            Err(format!("ark_host_query_vk_luid failed rc={rc}"))
        } else {
            Ok(luid)
        }
    }

    pub(crate) fn render_interop_frame(
        &self,
        backbuffer_index: u32,
        wait_fence_value: u64,
        signal_fence_value: u64,
        out_telemetry: &mut HostTelemetry,
    ) -> i32 {
        let Some(f) = self.render_interop_frame_fn else {
            return -6;
        };
        unsafe {
            f(
                self.handle,
                backbuffer_index,
                wait_fence_value,
                signal_fence_value,
                out_telemetry,
            )
        }
    }

    pub(crate) fn update_camera(&self, camera: &CameraSnapshot, time_seconds: f64) -> i32 {
        let Some(f) = self.update_camera_fn else {
            return -6;
        };
        unsafe { f(self.handle, camera, time_seconds) }
    }

    pub(crate) fn set_cutover_audit(&self, audit: &LiveCutoverAuditPod) -> i32 {
        let Some(f) = self.set_cutover_audit_fn else {
            return -6;
        };
        unsafe { f(self.handle, audit) }
    }

    pub(crate) fn dump_parity_audit(&self, out_path: Option<&str>) -> i32 {
        let Some(f) = self.dump_parity_audit_fn else {
            return -6;
        };
        match out_path {
            Some(p) if !p.is_empty() => unsafe { f(self.handle, p.as_ptr(), p.len()) },
            _ => unsafe { f(self.handle, null(), 0) },
        }
    }

    /// Reads the most recent per-pass GPU ms (`PASS_GPU_MS_LABELS` order) via the additive
    /// `ark_host_last_pass_gpu_ms` export; all-zero when the host predates it or the call fails.
    pub(crate) fn last_pass_gpu_ms(&self) -> [f32; crate::host_abi::PASS_GPU_MS_COUNT] {
        let Some(f) = self.last_pass_gpu_ms_fn else {
            return [0.0; crate::host_abi::PASS_GPU_MS_COUNT];
        };
        let mut out = [0.0f32; crate::host_abi::PASS_GPU_MS_COUNT];
        let rc = unsafe { f(self.handle, out.as_mut_ptr()) };
        if rc != 0 {
            return [0.0; crate::host_abi::PASS_GPU_MS_COUNT];
        }
        crate::host_abi::sanitize_pass_gpu_ms(out)
    }

    /// Invokes optional `ark_host_dump_parity_audit` cleanly when `ARK_PARITY_AUDIT_OUT` is set.
    pub(crate) fn dump_parity_audit_if_configured(&self) -> Option<i32> {
        let path = parity_audit_out_path()?;
        Some(self.dump_parity_audit(Some(&path)))
    }
}

impl Drop for RendererHost {
    fn drop(&mut self) {
        unsafe { (self.destroy)(self.handle) };
    }
}

struct Installed {
    base: u64,
    register: SetObserver,
    cutover_register: Option<SetCutover>,
    skip_cleanup_addr: usize,
    host: Arc<RendererHost>,
    worker: RenderWorker,
    classes: Option<ComponentClasses>,
    scratch: LiveSceneScratch,
    last_world: u64,
    last: Observation,
    extraction: ExtractionWindow,
    host_enabled: bool,
}

struct RenderWorker {
    requests: Option<SyncSender<Observation>>,
    results: Receiver<Observation>,
    thread: Option<JoinHandle<()>>,
    in_flight: bool,
}

impl RenderWorker {
    fn start(host: Arc<RendererHost>) -> Result<Self, String> {
        let (send_request, requests) = mpsc::sync_channel::<Observation>(1);
        let (results, receive_result) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("asa-live-renderer".into())
            .spawn(move || {
                while let Ok(mut observation) = requests.recv() {
                    observation.render_rc =
                        unsafe { (host.render)(host.handle, &mut observation.telemetry) };
                    observation.pass_gpu_ms = host.last_pass_gpu_ms();
                    if results.try_send(observation).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            requests: Some(send_request),
            results: receive_result,
            thread: Some(thread),
            in_flight: false,
        })
    }

    fn request(&mut self, observation: Observation) -> bool {
        if self.in_flight
            || self
                .requests
                .as_ref()
                .unwrap()
                .try_send(observation)
                .is_err()
        {
            return false;
        }
        self.in_flight = true;
        true
    }

    fn take_result(&mut self) -> Option<Observation> {
        let result = self.results.try_recv().ok()?;
        self.in_flight = false;
        Some(result)
    }
}

impl Drop for RenderWorker {
    fn drop(&mut self) {
        drop(self.requests.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
struct ExtractionWindow {
    steady_frames: u32,
    steady_sum_ms: f64,
    steady_max_ms: f64,
    discovery_frames: u32,
    discovery_max_ms: f64,
}

#[derive(Default)]
struct Observation {
    stage: &'static str,
    telemetry: HostTelemetry,
    extract_ms: f64,
    submit_ms: f64,
    render_rc: i32,
    pass_gpu_ms: [f32; crate::host_abi::PASS_GPU_MS_COUNT],
}

enum State {
    Disabled,
    Rejected(String),
    Installed(Box<Installed>),
}

static STATE: Mutex<State> = Mutex::new(State::Disabled);
static OPTED_IN: AtomicBool = AtomicBool::new(false);
static SAMPLE_PENDING: AtomicBool = AtomicBool::new(false);

fn configure_renderer() -> bool {
    opt_registry::override_var(RENDERER_FLAG).as_deref() == Some("1")
}

/// Retains UE5 CPU-side static/Nanite mesh buffers (`RETAIN_MESH_CPU`) whenever explicitly
/// requested (`ASA_RENDERER_RETAIN_MESH_CPU=1`) OR by default during Vulkan cutover
/// (`ASA_RUST_RENDERER_CUTOVER=1`), unless explicitly opted out via `ASA_RENDERER_RETAIN_MESH_CPU=0`.
fn should_retain_mesh_cpu(env_val: Option<&std::ffi::OsStr>, cutover_opted_in: bool) -> bool {
    match env_val {
        Some(v) if v == std::ffi::OsStr::new("1") => true,
        Some(v) if v == std::ffi::OsStr::new("0") => false,
        _ => cutover_opted_in,
    }
}

fn install(host: &ClientHostApi) -> Result<Box<Installed>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    verify_pe64_file(&exe, &ARK_CLIENT_98_15, ALL_HOOKS).map_err(|e| e.to_string())?;
    let reader = RawProcessMemory;
    let base = host.exe_base as u64;
    for spec in [RENDERER_BEGIN_VIEW_FAMILY, ENGINE_GET_CURRENT_PLAY_WORLD] {
        let mut bytes = [0; 16];
        let length = spec.expected_prologue.len();
        if !reader.read_bytes(base + u64::from(spec.rva), &mut bytes[..length])
            || bytes[..length] != *spec.expected_prologue
        {
            return Err(format!("loaded prologue mismatch: {}", spec.symbol));
        }
    }
    let mut loader = null_mut();
    // FROM_ADDRESS | UNCHANGED_REFCOUNT. The function in ClientHostApi belongs to the
    // process-lifetime loader, even when System32\version.dll is also mapped.
    if unsafe { GetModuleHandleExW(0x4 | 0x2, host.log as *const u16, &mut loader) } == 0 {
        return Err("client loader module unavailable".into());
    }
    let entry = unsafe {
        GetProcAddress(
            loader,
            c"asa_client_set_view_family_observer".as_ptr().cast(),
        )
    };
    if entry.is_null() {
        return Err("client loader lacks the view-family observer export".into());
    }
    let register: SetObserver = unsafe { std::mem::transmute(entry) };
    let path = std::env::var_os("ASA_RENDERER_HOST_PATH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| exe.with_file_name("ark_renderer_host.dll"));
    let renderer = Arc::new(RendererHost::open(&path)?);
    let worker = RenderWorker::start(Arc::clone(&renderer))?;
    let retain_env = std::env::var_os("ASA_RENDERER_RETAIN_MESH_CPU");
    if should_retain_mesh_cpu(retain_env.as_deref(), cutover::is_process_opted_in()) {
        for &(rva, expected, replacement) in RETAIN_MESH_CPU {
            let mut bytes = [0u8; 16];
            if expected.len() > bytes.len() || expected.len() != replacement.len() {
                return Err(format!("mesh CPU retention patch length invalid at {rva:#x}"));
            }
            if !reader.read_bytes(base + u64::from(rva), &mut bytes[..expected.len()])
                || &bytes[..expected.len()] != expected
            {
                return Err(format!("mesh CPU retention byte mismatch at {rva:#x}"));
            }
        }
        for &(rva, expected, replacement) in RETAIN_MESH_CPU {
            let rc = unsafe {
                (host.patch_bytes_once)(
                    (base + u64::from(rva)) as usize,
                    expected.as_ptr(),
                    expected.len(),
                    replacement.as_ptr(),
                    replacement.len(),
                )
            };
            if rc != 0 {
                return Err(format!(
                    "mesh CPU retention patch at {rva:#x} returned {rc}"
                ));
            }
        }
    }
    let slot = base + u64::from(RENDERER_BEGIN_VIEW_FAMILY.vtable_entry_rva.unwrap());
    let original = base + u64::from(RENDERER_BEGIN_VIEW_FAMILY.rva);
    let skip_cleanup_addr = (base + u64::from(RENDERER_PER_FRAME_CLEANUP_IF_SKIP.rva)) as usize;
    if unsafe { register(slot as *const AtomicUsize, original as usize, Some(observe)) } != 0 {
        return Err("renderer vtable slot failed verification or could not be written".into());
    }
    let mut cutover_register: Option<SetCutover> = None;
    if cutover::is_process_opted_in() {
        let cutover_entry = unsafe {
            GetProcAddress(
                loader,
                c"asa_client_set_view_family_cutover".as_ptr().cast(),
            )
        };
        if cutover_entry.is_null() {
            return Err("client loader lacks asa_client_set_view_family_cutover export".into());
        }
        let reg_cutover: SetCutover = unsafe { std::mem::transmute(cutover_entry) };
        cutover::attach(host, base, Arc::clone(&renderer))?;
        if unsafe {
            reg_cutover(
                slot as *const AtomicUsize,
                original as usize,
                skip_cleanup_addr,
                Some(decide_cutover),
            )
        } != 0
        {
            cutover::detach();
            return Err("renderer cutover vtable lease failed".into());
        }
        cutover_register = Some(reg_cutover);
    }
    Ok(Box::new(Installed {
        base,
        register,
        cutover_register,
        skip_cleanup_addr,
        host: renderer,
        worker,
        classes: None,
        scratch: LiveSceneScratch::default(),
        last_world: 0,
        last: Observation {
            stage: "waiting_for_view_family",
            ..Observation::default()
        },
        extraction: ExtractionWindow::default(),
        host_enabled: false,
    }))
}

pub fn attach(host: Option<&ClientHostApi>) {
    // The process opt-in is required even for sidecar and registry overrides.
    if std::env::var(RENDERER_FLAG).ok().as_deref() != Some("1") {
        return;
    }
    OPTED_IN.store(true, Ordering::Release);
    opt_registry::set_enabled_live(RENDERER_3D, configure_renderer());
    let result = host
        .ok_or_else(|| "live renderer requires asa-client-loader".into())
        .and_then(install);
    let mut state = STATE.lock().unwrap();
    *state = match result {
        Ok(installed) => State::Installed(installed),
        Err(message) => State::Rejected(message),
    };
    SAMPLE_PENDING.store(true, Ordering::Release);
}

pub fn detach() {
    OPTED_IN.store(false, Ordering::Release);
    opt_registry::set_enabled_live(RENDERER_3D, false);
    SAMPLE_PENDING.store(false, Ordering::Release);
    let cutover_was_opted_in = cutover::is_process_opted_in();
    let old = std::mem::replace(&mut *STATE.lock().unwrap(), State::Disabled);
    if let State::Installed(installed) = old {
        if let Some(reg_cutover) = installed.cutover_register {
            unsafe { reg_cutover(null(), 0, 0, None) };
        }
        unsafe { (installed.register)(null(), 0, None) };
        if !cutover_was_opted_in {
            let _ = installed.host.dump_parity_audit_if_configured();
        }
    }
    cutover::detach();
}

fn sync_toggle(installed: &mut Installed, enabled: bool) -> bool {
    if installed.host_enabled == enabled {
        return true;
    }
    let rc = unsafe {
        (installed.host.toggle)(
            installed.host.handle,
            SubsystemId::Renderer3D as u8,
            u8::from(enabled),
        )
    };
    if rc == 0 {
        installed.host_enabled = enabled;
        if !enabled {
            installed.scratch = LiveSceneScratch::default();
            installed.last_world = 0;
            cutover::mark_snapshot_available(false);
        }
        true
    } else {
        installed.last = Observation {
            stage: "host_toggle_failed",
            ..Observation::default()
        };
        false
    }
}

/// Fast (<2 us) camera extraction directly from `FSceneViewFamily` using ASA 98.15 verified offsets
/// (`live_scene.rs`) so incremental World Partition discovery frames keep UE5 3D 100% skipped!
fn read_family_camera_fast(
    reader: &RawProcessMemory,
    family: u64,
    world: u64,
) -> Option<(CameraSnapshot, f64)> {
    const FAMILY_VIEWS: u64 = 0x08;
    const FAMILY_SCENE: u64 = 0x40;
    const VIEW_MATRICES: u64 = 0x3C0;
    const PROJECTION_MATRIX: u64 = 0;
    const VIEW_MATRIX: u64 = 0x180;
    const VIEW_ORIGIN: u64 = 0x898;

    let scene = reader.read_u64(world + CLIENT_98_15_LAYOUT.world_scene as u64)?;
    if scene == 0 || reader.read_u64(family.checked_add(FAMILY_SCENE)?)? != scene {
        return None;
    }
    let views = reader.read_tarray_header(family.checked_add(FAMILY_VIEWS)?)?;
    if views.num != 1 {
        return None;
    }
    let view = reader.read_u64(views.data)?.checked_add(VIEW_MATRICES)?;
    let read_f64s = |addr: u64, out: &mut [f64]| -> bool {
        let mut bytes = [0u8; 128];
        let byte_len = out.len() * 8;
        if !reader.read_bytes(addr, &mut bytes[..byte_len]) {
            return false;
        }
        for (i, slot) in out.iter_mut().enumerate() {
            let v = f64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap());
            if !v.is_finite() {
                return false;
            }
            *slot = v;
        }
        true
    };
    let mut origin = [0.0f64; 3];
    let mut projection = [0.0f64; 16];
    let mut view_mat = [0.0f64; 16];
    if !read_f64s(view.checked_add(VIEW_ORIGIN)?, &mut origin)
        || !read_f64s(view.checked_add(PROJECTION_MATRIX)?, &mut projection)
        || !read_f64s(view.checked_add(VIEW_MATRIX)?, &mut view_mat)
    {
        return None;
    }
    if projection[0] <= 0.0 || projection[5] <= 0.0 || view_mat[15] != 1.0 {
        return None;
    }
    let time_seconds = reader
        .read_f64(world + CLIENT_98_15_LAYOUT.world_time_seconds as u64)
        .filter(|t| t.is_finite())
        .unwrap_or(0.0);
    Some((
        CameraSnapshot {
            origin,
            projection,
            view: view_mat,
        },
        time_seconds,
    ))
}

/// Phase 2E cutover intercept invoked inside `FRendererModule::BeginRenderingViewFamily`.
/// Returns `2` when UE5's 3D pass was skipped and `PerFrameCleanupIfSkipRenderer(this)` +
/// `ark_interop_ack_skip_cleanup` already completed, or `0` to fall through to Stock UE5 / observer.
unsafe extern "system" fn decide_cutover(
    renderer_module: *mut c_void,
    _canvas: *mut c_void,
    family: *mut c_void,
) -> u8 {
    if !opt_registry::is_enabled(RENDERER_3D) || !cutover::is_cutover_desired() {
        return 0;
    }
    let Ok(mut state) = STATE.try_lock() else {
        return 0;
    };
    let State::Installed(installed) = &mut *state else {
        return 0;
    };
    let reader = RawProcessMemory;
    if reader
        .read_i32(installed.base + GGAME_THREAD_ID)
        .map(|tid| tid as u32)
        != Some(unsafe { GetCurrentThreadId() })
    {
        return 0;
    }
    if !sync_toggle(installed, true) {
        return 0;
    }

    let skip_addr = installed.skip_cleanup_addr;
    let should_skip = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        capture_for_cutover(installed, &reader, family as u64)
    }))
    .unwrap_or(false);
    drop(state);

    if should_skip && skip_addr != 0 && !renderer_module.is_null() {
        let cleanup: PerFrameCleanup = unsafe { std::mem::transmute(skip_addr) };
        unsafe { cleanup(renderer_module) };
        cutover::ack_skip_ue_3d();
        return 2;
    }
    0
}

fn capture_for_cutover(
    installed: &mut Installed,
    reader: &RawProcessMemory,
    family: u64,
) -> bool {
    let start = Instant::now();
    let Some(engine) = reader
        .read_u64(installed.base + u64::from(globals::GENGINE_RVA))
        .filter(|addr| *addr != 0)
    else {
        return false;
    };
    let get_world: GetWorld = unsafe {
        std::mem::transmute(
            (installed.base + u64::from(ENGINE_GET_CURRENT_PLAY_WORLD.rva)) as usize,
        )
    };
    let world = unsafe { get_world(engine) };
    if world == 0 {
        installed.last_world = 0;
        cutover::mark_snapshot_available(false);
        return false;
    }
    if installed.last_world != 0 && installed.last_world != world {
        cutover::mark_snapshot_available(false);
    }
    if installed.classes.is_none() {
        installed.classes = ComponentClasses::read(reader, installed.base);
    }
    let Some(classes) = installed.classes.as_ref() else {
        return false;
    };
    let snapshot = installed.scratch.capture(reader, classes, world, family);
    let extract_ms = start.elapsed().as_secs_f64() * 1000.0;
    if installed.scratch.topology_rebuilt || matches!(snapshot, Err("discovering_scene")) {
        installed.extraction.discovery_frames += 1;
        installed.extraction.discovery_max_ms =
            installed.extraction.discovery_max_ms.max(extract_ms);
    } else if snapshot.is_ok() {
        installed.extraction.steady_frames += 1;
        installed.extraction.steady_sum_ms += extract_ms;
        installed.extraction.steady_max_ms = installed.extraction.steady_max_ms.max(extract_ms);
    }
    let Ok(snapshot) = snapshot else {
        // World Partition incremental discovery in progress: if we already submitted a valid
        // snapshot for this exact `UWorld`, push ONLY the fresh camera (<2 us) and keep UE5's
        // 20.6 ms 3D renderer 100% skipped instead of falling back to stock UE5!
        if matches!(snapshot, Err("discovering_scene"))
            && cutover::has_snapshot()
            && installed.last_world == world
        {
            if let Some((cam, time_sec)) = read_family_camera_fast(reader, family, world) {
                let submit_start = Instant::now();
                let rc = installed.host.update_camera(&cam, time_sec);
                let submit_ms = submit_start.elapsed().as_secs_f64() * 1000.0;
                if rc == 0 {
                    let armed = cutover::try_arm_skip_ue_3d();
                    installed.last = Observation {
                        stage: if armed {
                            "cutover_active"
                        } else {
                            "world_submitted"
                        },
                        extract_ms,
                        submit_ms,
                        ..Observation::default()
                    };
                    return armed;
                }
            }
        }
        return false;
    };

    // Per-frame lock-decoupled submission (never blocks on RHIThread Vulkan rendering!).
    let submit_start = Instant::now();
    let submit_rc = unsafe { (installed.host.submit)(installed.host.handle, &snapshot) };
    let submit_ms = submit_start.elapsed().as_secs_f64() * 1000.0;
    if submit_rc != 0 {
        installed.last = Observation {
            stage: "host_submission_failed",
            extract_ms,
            submit_ms,
            ..Observation::default()
        };
        return false;
    }
    installed.last_world = world;
    cutover::mark_snapshot_available(true);
    let armed = cutover::try_arm_skip_ue_3d();
    installed.last = Observation {
        stage: if armed {
            "cutover_active"
        } else {
            "world_submitted"
        },
        extract_ms,
        submit_ms,
        ..Observation::default()
    };
    armed
}

unsafe extern "system" fn observe(family: *mut c_void) {
    if !opt_registry::is_enabled(RENDERER_3D) || cutover::is_cutover_desired() {
        return;
    }
    let Ok(mut state) = STATE.try_lock() else {
        return;
    };
    let State::Installed(installed) = &mut *state else {
        return;
    };
    let reader = RawProcessMemory;
    if reader
        .read_i32(installed.base + GGAME_THREAD_ID)
        .map(|tid| tid as u32)
        != Some(unsafe { GetCurrentThreadId() })
    {
        return;
    }
    if !sync_toggle(installed, true) {
        return;
    }
    // The engine owns the view for this callback. Cached component addresses are refreshed
    // only on the GameThread, and the host consumes the submission before we return.
    let observation = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        capture(installed, &reader, family as u64)
    }))
    .unwrap_or(Some(Observation {
        stage: "capture_panicked",
        ..Observation::default()
    }));
    if let Some(observation) = observation {
        installed.last = observation;
    }
}

fn capture(
    installed: &mut Installed,
    reader: &RawProcessMemory,
    family: u64,
) -> Option<Observation> {
    let result = (|| {
        let start = Instant::now();
        let engine = reader
            .read_u64(installed.base + u64::from(globals::GENGINE_RVA))
            .filter(|addr| *addr != 0)
            .ok_or("no_engine")?;
        let get_world: GetWorld = unsafe {
            std::mem::transmute(
                (installed.base + u64::from(ENGINE_GET_CURRENT_PLAY_WORLD.rva)) as usize,
            )
        };
        let world = unsafe { get_world(engine) };
        if world == 0 {
            return Err("no_play_world");
        }
        if installed.classes.is_none() {
            installed.classes = ComponentClasses::read(reader, installed.base);
        }
        let classes = installed
            .classes
            .as_ref()
            .ok_or("component_classes_unavailable")?;
        let snapshot = installed.scratch.capture(reader, classes, world, family);
        let extract_ms = start.elapsed().as_secs_f64() * 1000.0;
        if installed.scratch.topology_rebuilt || matches!(snapshot, Err("discovering_scene")) {
            installed.extraction.discovery_frames += 1;
            installed.extraction.discovery_max_ms =
                installed.extraction.discovery_max_ms.max(extract_ms);
        } else if snapshot.is_ok() {
            installed.extraction.steady_frames += 1;
            installed.extraction.steady_sum_ms += extract_ms;
            installed.extraction.steady_max_ms = installed.extraction.steady_max_ms.max(extract_ms);
        }
        let snapshot = snapshot?;
        if !SAMPLE_PENDING.load(Ordering::Acquire) {
            return Ok(None);
        }
        let start = Instant::now();
        if unsafe { (installed.host.submit)(installed.host.handle, &snapshot) } != 0 {
            return Err("host_submission_failed");
        }
        let submit_ms = start.elapsed().as_secs_f64() * 1000.0;
        let queued = installed.worker.request(Observation {
            stage: "world_submitted",
            extract_ms,
            submit_ms,
            ..Observation::default()
        });
        SAMPLE_PENDING.store(false, Ordering::Release);
        if !queued {
            return Err("host_render_worker_unavailable");
        }
        Ok(None)
    })();
    result.unwrap_or_else(|stage| {
        Some(Observation {
            stage,
            ..Observation::default()
        })
    })
}

pub fn window_json() -> Option<String> {
    if !OPTED_IN.load(Ordering::Acquire) {
        return None;
    }
    let enabled = opt_registry::is_enabled(RENDERER_3D);
    let next_enabled = configure_renderer();
    let next_cutover = cutover::configure_cutover_desired();
    opt_registry::set_enabled_live(RENDERER_3D, next_enabled);
    cutover::set_cutover_desired(next_cutover);
    let cutover_tel = cutover::window_telemetry();
    let mut state = STATE.lock().unwrap();
    match &mut *state {
        State::Disabled => None,
        State::Rejected(reason) => Some(format!(
            r#"{{"stage":"rejected","reason":"{}","stock_present":true}}"#,
            crate::metrics::json_escape(reason)
        )),
        State::Installed(installed) => {
            let mut last = std::mem::replace(
                &mut installed.last,
                Observation {
                    stage: "waiting_for_view_family",
                    ..Observation::default()
                },
            );
            if let Some(rendered) = installed.worker.take_result() {
                last = rendered;
            } else if installed.worker.in_flight {
                last.stage = "rendering";
            }
            if !enabled {
                last = Observation {
                    stage: "hot_toggle_off",
                    ..Observation::default()
                };
            }
            let timings = std::mem::take(&mut installed.extraction);
            let host_pass_gpu_ms = installed.host.last_pass_gpu_ms();
            let warmup_ms = installed.scratch.warmup_ms;
            let discovery_ms = installed.scratch.discovery_ms;
            if !next_enabled {
                sync_toggle(installed, false);
            }
            SAMPLE_PENDING.store(
                next_enabled && !next_cutover && !installed.worker.in_flight,
                Ordering::Release,
            );
            drop(state);
            let stock_present = !(cutover_tel.opted_in && cutover_tel.active_mode == 2 && cutover_tel.cutover_frames > 0);
            let t = if !stock_present && cutover_tel.last_telemetry.total_drawn_instances > 0 {
                cutover_tel.last_telemetry
            } else {
                last.telemetry
            };
            let published_unix_us = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros();
            let render_rc = if last.stage == "world_submitted" || last.stage == "cutover_active" {
                last.render_rc.to_string()
            } else {
                "null".to_owned()
            };
            let eff_gpu_ms = if !stock_present && cutover_tel.gpu_ms > 0.0 {
                cutover_tel.gpu_ms
            } else {
                t.gpu_render_ms
            };
            let eff_cull_ms = if !stock_present && cutover_tel.cull_ms > 0.0 {
                cutover_tel.cull_ms
            } else {
                t.avx2_cull_and_bvh_us / 1000.0
            };
            let render_ms = if eff_gpu_ms > 0.0 && last.render_rc == 0 {
                format!("{eff_gpu_ms:.3}")
            } else {
                "null".to_owned()
            };
            let pass_gpu_ms = if !stock_present && cutover_tel.pass_gpu_ms.iter().any(|v| *v > 0.0) {
                cutover_tel.pass_gpu_ms
            } else if last.pass_gpu_ms.iter().any(|v| *v > 0.0) {
                last.pass_gpu_ms
            } else {
                host_pass_gpu_ms
            };
            let pass_gpu_ms_json = crate::host_abi::pass_gpu_ms_json(pass_gpu_ms);
            let pass_gpu_ms_array_json = crate::host_abi::pass_gpu_ms_array_json(pass_gpu_ms);
            let cutover_json = if cutover_tel.opted_in {
                let err_json = match &cutover_tel.last_error {
                    Some(e) => format!(r#""{}""#, crate::metrics::json_escape(e)),
                    None => "null".to_owned(),
                };
                format!(
                    r#","cutover":{{"desired":{},"bound":{},"active_mode":{},"cutover_frames":{},"skip_cleanup_acks":{},"fallback_events":{},"last_fallback_reason":{},"resize_epoch":{},"slate_draws":{},"slate_rgba8_redirect":{},"slate_redirect_hits":{},"slate_dxgi_format":{},"direct_swapchain_share":{},"gpu_ms":{:.3},"pass_gpu_ms":{},"cull_ms":{:.3},"max_cull_ms":{:.3},"submit_ms":{:.3},"total_presents":{},"stock_bypasses":{},"last_error":{}}}"#,
                    cutover_tel.desired,
                    cutover_tel.bound,
                    cutover_tel.active_mode,
                    cutover_tel.cutover_frames,
                    cutover_tel.skip_cleanup_acks,
                    cutover_tel.fallback_events,
                    cutover_tel.last_fallback_reason,
                    cutover_tel.resize_epoch,
                    cutover_tel.slate_draws,
                    cutover_tel.slate_rgba8_redirect,
                    cutover_tel.slate_redirect_hits,
                    cutover_tel.slate_dxgi_format,
                    cutover_tel.direct_swapchain_share,
                    cutover_tel.gpu_ms,
                    crate::host_abi::pass_gpu_ms_json(cutover_tel.pass_gpu_ms),
                    cutover_tel.cull_ms,
                    cutover_tel.max_cull_ms,
                    cutover_tel.submit_ms,
                    cutover_tel.total_presents,
                    cutover_tel.stock_bypasses,
                    err_json,
                )
            } else {
                String::new()
            };
            Some(format!(
                r#"{{"stage":"{}","enabled":{},"stock_present":{},"static":{},"ism":{},"ism_instances":{},"skeletal":{},"lights":{},"landscapes":{},"drawn_landscapes":{},"extract_ms":{:.3},"cull_ms":{:.3},"upload_ms":{:.3},"steady_frames":{},"steady_mean_ms":{:.3},"steady_max_ms":{:.3},"discovery_frames":{},"discovery_max_ms":{:.3},"warmup_ms":{:.3},"discovery_cpu_ms":{:.3},"submit_ms":{:.3},"render_ms":{},"render_readback_ms":{:.3},"render_rc":{},"render_frame":{},"drawn_static":{},"drawn_ism":{},"drawn_skeletal":{},"skinned_skeletal_draws":{},"total_instances":{},"drawn_instances":{},"cached_meshes":{},"cached_textures":{},"vt_textures_decoded":{},"draws":{},"published_unix_us":{},"pass_gpu_ms":{},"pass_gpu_ms_array":{}{}}}"#,
                last.stage,
                enabled,
                stock_present,
                t.input_static_instances,
                t.input_ism_batches,
                t.input_ism_instances,
                t.input_skeletal_instances,
                t.active_lights,
                t.landscape_components,
                t.drawn_landscape_components,
                last.extract_ms,
                eff_cull_ms,
                t.upload_ms,
                timings.steady_frames,
                timings.steady_sum_ms / f64::from(timings.steady_frames.max(1)),
                timings.steady_max_ms,
                timings.discovery_frames,
                timings.discovery_max_ms,
                warmup_ms,
                discovery_ms,
                last.submit_ms,
                render_ms,
                t.total_frame_ms,
                render_rc,
                t.frame_index,
                t.visible_static_instances,
                t.bvh_visible_actors,
                t.visible_skeletal_instances,
                t.skinned_skeletal_draws,
                t.total_input_instances,
                t.total_drawn_instances,
                t.cached_meshes,
                t.cached_textures,
                t.vt_textures_decoded,
                t.indirect_draws,
                published_unix_us,
                pass_gpu_ms_json,
                pass_gpu_ms_array_json,
                cutover_json,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_loader_rejects_a_dll_without_the_version_export() {
        let system = std::env::var_os("SystemRoot").unwrap();
        let path = std::path::PathBuf::from(system).join("System32/version.dll");
        let reason = RendererHost::open(&path)
            .err()
            .expect("non-host DLL must be rejected");
        assert_eq!(reason, "missing renderer export ark_host_abi_version");
    }

    #[test]
    fn retain_mesh_cpu_defaults_on_for_cutover_unless_explicitly_disabled() {
        use std::ffi::OsStr;
        assert!(should_retain_mesh_cpu(None, true));
        assert!(should_retain_mesh_cpu(Some(OsStr::new("1")), true));
        assert!(!should_retain_mesh_cpu(Some(OsStr::new("0")), true));
        assert!(should_retain_mesh_cpu(Some(OsStr::new("1")), false));
        assert!(!should_retain_mesh_cpu(None, false));
        assert!(!should_retain_mesh_cpu(Some(OsStr::new("0")), false));
    }

    #[test]
    fn retain_mesh_cpu_patch_lengths_fit_verify_buffer() {
        for &(rva, expected, replacement) in RETAIN_MESH_CPU {
            assert!(
                !expected.is_empty() && expected.len() <= 16,
                "RETAIN_MESH_CPU length {} out of bounds at {rva:#x}",
                expected.len()
            );
            assert_eq!(
                expected.len(),
                replacement.len(),
                "RETAIN_MESH_CPU expected/replacement length mismatch at {rva:#x}"
            );
        }
    }

    #[test]
    fn retain_mesh_cpu_patches_including_nanite_match_installed_arkascended_exe() {
        let exe = std::path::Path::new(
            r"C:\Program Files (x86)\Steam\steamapps\common\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe",
        );
        if !exe.exists() {
            return;
        }
        let pe = std::fs::read(exe).expect("read ArkAscended.exe");
        let e_lfanew = u32::from_le_bytes(pe[0x3C..0x40].try_into().unwrap()) as usize;
        let num_sections =
            u16::from_le_bytes(pe[e_lfanew + 6..e_lfanew + 8].try_into().unwrap()) as usize;
        let opt_size =
            u16::from_le_bytes(pe[e_lfanew + 20..e_lfanew + 22].try_into().unwrap()) as usize;
        let sec_start = e_lfanew + 24 + opt_size;
        let rva_to_off = |rva: u32| -> Option<usize> {
            for i in 0..num_sections {
                let s = sec_start + i * 40;
                let vsize = u32::from_le_bytes(pe[s + 8..s + 12].try_into().unwrap());
                let vaddr = u32::from_le_bytes(pe[s + 12..s + 16].try_into().unwrap());
                let raw_size = u32::from_le_bytes(pe[s + 16..s + 20].try_into().unwrap());
                let raw_ptr = u32::from_le_bytes(pe[s + 20..s + 24].try_into().unwrap());
                let span = vsize.max(raw_size);
                if rva >= vaddr && rva < vaddr.saturating_add(span) {
                    return Some((raw_ptr + (rva - vaddr)) as usize);
                }
            }
            None
        };
        for &(rva, expected, replacement) in RETAIN_MESH_CPU {
            assert_eq!(expected.len(), replacement.len(), "patch length mismatch at {rva:#x}");
            let off = rva_to_off(rva).unwrap_or_else(|| panic!("RVA {rva:#x} unmapped"));
            assert_eq!(
                &pe[off..off + expected.len()],
                expected,
                "RETAIN_MESH_CPU mismatch at RVA {rva:#x}"
            );
        }
    }

    #[test]
    #[ignore = "requires the standalone release DLL; set ASA_RENDERER_HOST_PATH"]
    fn dynamic_loader_uses_the_shipped_export_table_and_live_mode() {
        let path = std::path::PathBuf::from(std::env::var_os("ASA_RENDERER_HOST_PATH").unwrap());
        let host = RendererHost::open(&path).expect("built ark_renderer_host.dll");
        let mut receipt = HostTelemetry::default();
        assert_eq!(unsafe { (host.render)(host.handle, &mut receipt) }, 0);
        assert_eq!(receipt.abi_version, HOST_ABI_VERSION);
        assert_eq!(receipt.gpu_enabled, 0); // Device creation waits for the first render.
        assert_eq!(receipt.active_subsystem_mask, 0);
    }
}

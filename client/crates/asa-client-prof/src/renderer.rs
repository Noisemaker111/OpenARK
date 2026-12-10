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

use ark_ue_bridge::hooks::{ENGINE_GET_CURRENT_PLAY_WORLD, RENDERER_BEGIN_VIEW_FAMILY};
use ark_ue_bridge::host_abi::{
    ASA_ENGINE_FLAVOR, ArkHostConfigC, HOST_ABI_VERSION, HOST_LIVE_INGRESS, HostTelemetry,
    LiveWorldSubmission,
};
use ark_ue_bridge::live_scene::{ComponentClasses, LiveSceneScratch};
use ark_ue_bridge::{
    ALL_HOOKS, ARK_CLIENT_98_15, MemoryReader, RawProcessMemory, SubsystemId, globals,
    verify_pe64_file,
};

use crate::host_abi::ClientHostApi;
use crate::opt_registry::{self, ids::RENDERER_3D};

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
];

type Handle = *mut c_void;
type Observe = unsafe extern "system" fn(*mut c_void);
type SetObserver = unsafe extern "C" fn(*const AtomicUsize, usize, Option<Observe>) -> i32;
type Create = unsafe extern "C" fn(*const ArkHostConfigC, *mut Handle) -> i32;
type Toggle = unsafe extern "C" fn(Handle, u8, u8) -> i32;
type Submit = unsafe extern "C" fn(Handle, *const LiveWorldSubmission) -> i32;
type Render = unsafe extern "C" fn(Handle, *mut HostTelemetry) -> i32;
type Destroy = unsafe extern "C" fn(Handle) -> i32;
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

struct RendererHost {
    _module: Library,
    handle: Handle,
    toggle: Toggle,
    submit: Submit,
    render: Render,
    destroy: Destroy,
}

// Calls and destruction of this host handle are serialized by its mutex.
unsafe impl Send for RendererHost {}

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
        })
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
    host: Arc<Mutex<RendererHost>>,
    worker: RenderWorker,
    classes: Option<ComponentClasses>,
    scratch: LiveSceneScratch,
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
    fn start(host: Arc<Mutex<RendererHost>>) -> Result<Self, String> {
        let (send_request, requests) = mpsc::sync_channel::<Observation>(1);
        let (results, receive_result) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("asa-live-renderer".into())
            .spawn(move || {
                while let Ok(mut observation) = requests.recv() {
                    {
                        let host = host.lock().unwrap();
                        observation.render_rc =
                            unsafe { (host.render)(host.handle, &mut observation.telemetry) };
                    }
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
    let renderer = Arc::new(Mutex::new(RendererHost::open(&path)?));
    let worker = RenderWorker::start(Arc::clone(&renderer))?;
    if std::env::var_os("ASA_RENDERER_RETAIN_MESH_CPU").as_deref()
        == Some(std::ffi::OsStr::new("1"))
    {
        for &(rva, expected, _) in RETAIN_MESH_CPU {
            let mut bytes = [0; 4];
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
    if unsafe { register(slot as *const AtomicUsize, original as usize, Some(observe)) } != 0 {
        return Err("renderer vtable slot failed verification or could not be written".into());
    }
    Ok(Box::new(Installed {
        base,
        register,
        host: renderer,
        worker,
        classes: None,
        scratch: LiveSceneScratch::default(),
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
    let old = std::mem::replace(&mut *STATE.lock().unwrap(), State::Disabled);
    if let State::Installed(installed) = old {
        unsafe { (installed.register)(null(), 0, None) };
    }
}

fn sync_toggle(installed: &mut Installed, enabled: bool) -> bool {
    if installed.host_enabled == enabled {
        return true;
    }
    let Ok(host) = installed.host.try_lock() else {
        return false;
    };
    let rc = unsafe {
        (host.toggle)(
            host.handle,
            SubsystemId::Renderer3D as u8,
            u8::from(enabled),
        )
    };
    if rc == 0 {
        installed.host_enabled = enabled;
        if !enabled {
            installed.scratch = LiveSceneScratch::default();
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

unsafe extern "system" fn observe(family: *mut c_void) {
    if !opt_registry::is_enabled(RENDERER_3D) {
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
        let Ok(host) = installed.host.try_lock() else {
            return Ok(None);
        };
        let start = Instant::now();
        if unsafe { (host.submit)(host.handle, &snapshot) } != 0 {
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
    opt_registry::set_enabled_live(RENDERER_3D, next_enabled);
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
            let warmup_ms = installed.scratch.warmup_ms;
            let discovery_ms = installed.scratch.discovery_ms;
            if !next_enabled {
                sync_toggle(installed, false);
            }
            SAMPLE_PENDING.store(
                next_enabled && !installed.worker.in_flight,
                Ordering::Release,
            );
            drop(state);
            let t = last.telemetry;
            let published_unix_us = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros();
            let render_rc = if last.stage == "world_submitted" {
                last.render_rc.to_string()
            } else {
                "null".to_owned()
            };
            let render_ms = if t.gpu_enabled != 0 && last.render_rc == 0 && t.gpu_render_ms > 0.0 {
                format!("{:.3}", t.gpu_render_ms)
            } else {
                "null".to_owned()
            };
            Some(format!(
                r#"{{"stage":"{}","enabled":{},"stock_present":true,"static":{},"ism":{},"ism_instances":{},"skeletal":{},"lights":{},"landscapes":{},"drawn_landscapes":{},"extract_ms":{:.3},"cull_ms":{:.3},"upload_ms":{:.3},"steady_frames":{},"steady_mean_ms":{:.3},"steady_max_ms":{:.3},"discovery_frames":{},"discovery_max_ms":{:.3},"warmup_ms":{:.3},"discovery_cpu_ms":{:.3},"submit_ms":{:.3},"render_ms":{},"render_readback_ms":{:.3},"render_rc":{},"render_frame":{},"drawn_static":{},"drawn_ism":{},"drawn_skeletal":{},"skinned_skeletal_draws":{},"total_instances":{},"drawn_instances":{},"cached_meshes":{},"cached_textures":{},"vt_textures_decoded":{},"draws":{},"published_unix_us":{}}}"#,
                last.stage,
                enabled,
                t.input_static_instances,
                t.input_ism_batches,
                t.input_ism_instances,
                t.input_skeletal_instances,
                t.active_lights,
                t.landscape_components,
                t.drawn_landscape_components,
                last.extract_ms,
                t.avx2_cull_and_bvh_us / 1000.0,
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

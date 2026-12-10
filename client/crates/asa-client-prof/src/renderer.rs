//! Opt-in ASA 98.15 world submission to ark_renderer_host.dll with stock Slate and present.

use std::ffi::{CStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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

// The state mutex serializes all host calls and the DLL owns no live GPU context in ingress mode.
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

        let mut config = ArkHostConfigC::new(ASA_ENGINE_FLAVOR, 0, 0, false);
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
    host: RendererHost,
    scratch: LiveSceneScratch,
    last: Observation,
    host_enabled: bool,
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
    let renderer = RendererHost::open(&path)?;
    let slot = base + u64::from(RENDERER_BEGIN_VIEW_FAMILY.vtable_entry_rva.unwrap());
    let original = base + u64::from(RENDERER_BEGIN_VIEW_FAMILY.rva);
    if unsafe { register(slot as *const AtomicUsize, original as usize, Some(observe)) } != 0 {
        return Err("renderer vtable slot failed verification or could not be written".into());
    }
    Ok(Box::new(Installed {
        base,
        register,
        host: renderer,
        scratch: LiveSceneScratch::default(),
        last: Observation {
            stage: "waiting_for_view_family",
            ..Observation::default()
        },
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
    let rc = unsafe {
        (installed.host.toggle)(
            installed.host.handle,
            SubsystemId::Renderer3D as u8,
            u8::from(enabled),
        )
    };
    if rc == 0 {
        installed.host_enabled = enabled;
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
    if !opt_registry::is_enabled(RENDERER_3D) || !SAMPLE_PENDING.load(Ordering::Acquire) {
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
    if !SAMPLE_PENDING.swap(false, Ordering::AcqRel) || !sync_toggle(installed, true) {
        return;
    }
    // The engine owns the view and world during this callback. No pointers survive capture.
    installed.last = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        capture(installed, &reader, family as u64)
    }))
    .unwrap_or(Observation {
        stage: "capture_panicked",
        ..Observation::default()
    });
}

fn capture(installed: &mut Installed, reader: &RawProcessMemory, family: u64) -> Observation {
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
        let classes = ComponentClasses::read(reader, installed.base)
            .ok_or("component_classes_unavailable")?;
        let snapshot = installed.scratch.capture(reader, &classes, world, family)?;
        let extract_ms = start.elapsed().as_secs_f64() * 1000.0;
        let start = Instant::now();
        if unsafe { (installed.host.submit)(installed.host.handle, &snapshot) } != 0 {
            return Err("host_submission_failed");
        }
        let submit_ms = start.elapsed().as_secs_f64() * 1000.0;
        let mut telemetry = HostTelemetry::default();
        let render_rc = unsafe { (installed.host.render)(installed.host.handle, &mut telemetry) };
        Ok(Observation {
            stage: "world_submitted",
            telemetry,
            extract_ms,
            submit_ms,
            render_rc,
        })
    })();
    result.unwrap_or_else(|stage| Observation {
        stage,
        ..Observation::default()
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
            if !next_enabled {
                sync_toggle(installed, false);
            }
            let mut last = std::mem::replace(
                &mut installed.last,
                Observation {
                    stage: "waiting_for_view_family",
                    ..Observation::default()
                },
            );
            if !enabled {
                last = Observation {
                    stage: "hot_toggle_off",
                    ..Observation::default()
                };
            }
            SAMPLE_PENDING.store(next_enabled, Ordering::Release);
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
            Some(format!(
                r#"{{"stage":"{}","enabled":{},"stock_present":true,"static":{},"ism":{},"ism_instances":{},"skeletal":{},"lights":{},"extract_ms":{:.3},"submit_ms":{:.3},"render_ms":null,"render_rc":{},"published_unix_us":{}}}"#,
                last.stage,
                enabled,
                t.input_static_instances,
                t.input_ism_batches,
                t.input_ism_instances,
                t.input_skeletal_instances,
                t.active_lights,
                last.extract_ms,
                last.submit_ms,
                render_rc,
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
        assert_eq!(receipt.gpu_enabled, 0);
        assert_eq!(receipt.active_subsystem_mask, 0);
    }
}

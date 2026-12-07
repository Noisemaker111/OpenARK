//! d3d11.dll stand-in that loads inside ShooterGame.exe.
//!
//! The game draws through `GDynamicRHI`, one object with two vtables (FDynamicRHI, 171
//! slots, and IRHICommandContext, 266 slots). The Rust renderer replaces those tables.
//! Addresses come from ShooterGame.pdb at startup, not hard-coded offsets, so a game
//! patch moves nothing we depend on.
use std::ffi::c_void;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW, GetProcAddress, LoadLibraryW};

mod bench;
mod call_sites;
mod bench_script;
pub mod chunkmerge;
mod cpufix;
mod diag;
#[allow(dead_code, non_snake_case)]
mod game {
    include!(concat!(env!("OUT_DIR"), "/game.rs"));
}
mod headless;
mod hooks;
mod loadfix;
mod modsync;
mod mallocfix;
mod report;
mod rhi_init;
mod rhi_table;
mod sampler;
#[allow(dead_code, non_snake_case, clippy::all)]
mod rhi {
    include!(concat!(env!("OUT_DIR"), "/rhi.rs"));
}
mod symbols;
mod tickfix;
pub(crate) mod ue;
pub mod visfix;
mod vulkan;

fn system_d3d11() -> HMODULE {
    static H: OnceLock<usize> = OnceLock::new();
    *H.get_or_init(|| {
        let path: Vec<u16> = "C:\\Windows\\System32\\d3d11.dll\0".encode_utf16().collect();
        unsafe { LoadLibraryW(path.as_ptr()) as usize }
    }) as HMODULE
}

fn real<T: Copy>(name: &str) -> T {
    let c = std::ffi::CString::new(name).unwrap();
    let p = unsafe { GetProcAddress(system_d3d11(), c.as_ptr() as *const u8) }.expect(name);
    unsafe { std::mem::transmute_copy(&p) }
}

pub(crate) fn exe_dir() -> PathBuf {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
    PathBuf::from(String::from_utf16_lossy(&buf[..n as usize])).parent().unwrap().to_path_buf()
}

/// Each exe logs to its own file: a client and a local server can run from one folder.
pub(crate) fn log(line: &str) {
    let name = if exe() == Some(Exe::Server) { "ark-render-server.log" } else { "ark-render.log" };
    let ms = diag::elapsed_ms();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(exe_dir().join(name)) {
        let _ = writeln!(f, "[+{ms:>7}ms] {line}");
    }
}

fn exe_base() -> usize {
    unsafe { GetModuleHandleW(std::ptr::null()) as usize }
}

pub(crate) fn command_line() -> String {
    let cmd = unsafe { windows_sys::Win32::System::Environment::GetCommandLineW() };
    if cmd.is_null() {
        return String::new();
    }
    let len = (0..).take_while(|&i| unsafe { *cmd.add(i) } != 0).count();
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(cmd, len) })
}

/// Whether the game was started with this launch option (case-insensitive, exact word).
pub(crate) fn has_switch(name: &str) -> bool {
    command_line().to_ascii_lowercase().split_whitespace().any(|a| a == name)
}

/// Which of the game's two exes this DLL loaded into. Both import d3d11.dll from their
/// own folder; each ships its own PDB, and addresses only mean anything with that one.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Exe {
    Client,
    Server,
}

pub(crate) fn exe() -> Option<Exe> {
    static E: std::sync::OnceLock<Option<Exe>> = std::sync::OnceLock::new();
    *E.get_or_init(exe_uncached)
}

fn exe_uncached() -> Option<Exe> {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
    let path = String::from_utf16_lossy(&buf[..n as usize]).to_ascii_lowercase();
    if path.ends_with("\\shootergame.exe") {
        Some(Exe::Client)
    } else if path.ends_with("\\shootergameserver.exe") {
        Some(Exe::Server)
    } else {
        None
    }
}

/// The renderer side is generated from ShooterGame.pdb, so it only goes into the client.
pub(crate) fn in_shootergame() -> bool {
    exe() == Some(Exe::Client)
}

/// The PDB that belongs to the exe we are in.
pub(crate) fn pdb_path() -> Option<PathBuf> {
    Some(exe_dir().join(match exe()? {
        Exe::Client => "ShooterGame.pdb",
        Exe::Server => "ShooterGameServer.pdb",
    }))
}

fn symbols() -> Option<&'static symbols::Symbols> {
    static S: OnceLock<Option<symbols::Symbols>> = OnceLock::new();
    S.get_or_init(|| {
        let t = std::time::Instant::now();
        match symbols::Symbols::load(&pdb_path()?) {
            Ok(s) => {
                log(&format!("pdb read in {:?}, {} publics", t.elapsed(), s.len()));
                Some(s)
            }
            Err(e) => {
                log(&format!("pdb read failed: {e}"));
                None
            }
        }
    })
    .as_ref()
}

/// The engine creates a throwaway device to test D3D11 support before it sets
/// `GDynamicRHI`, then the real one from inside `FD3D11DynamicRHI::Init`. So this runs
/// on every device call and swaps the tables the first time the RHI exists.
fn on_device() {
    static SWAPPED: OnceLock<()> = OnceLock::new();
    if SWAPPED.get().is_some() || VULKAN.get().is_some() || !in_shootergame() {
        return;
    }
    let Some(s) = symbols() else { return };
    let base = exe_base();
    let at = |name: &str| s.rva(name).map(|r| base + r as usize);
    let (Some(g), Some(dyn_vt), Some(ctx_vt)) = (
        at("?GDynamicRHI@@3PEAVFDynamicRHI@@EA"),
        at("??_7FD3D11DynamicRHI@@6BFDynamicRHI@@@"),
        at("??_7FD3D11DynamicRHI@@6BIRHICommandContext@@@"),
    ) else {
        log("RHI symbols missing");
        return;
    };
    let rhi = unsafe { *(g as *const usize) };
    if rhi == 0 {
        log("device created before GDynamicRHI was set (support check)");
        return;
    }
    let fields = rhi as *mut usize;
    if unsafe { *fields } != dyn_vt {
        log(&format!("GDynamicRHI is not the D3D11 RHI (vtable {:#x})", unsafe { *fields }));
        SWAPPED.set(()).ok();
        return;
    }
    let ctx_field = unsafe { fields.byte_add(rhi::command_context::VPTR_OFFSET) };
    if unsafe { *ctx_field } != ctx_vt {
        log("IRHICommandContext vptr not where the PDB puts it; leaving the game's tables alone");
        SWAPPED.set(()).ok();
        return;
    }
    let d = unsafe { rhi_table::swap(fields.byte_add(rhi::dynamic_rhi::VPTR_OFFSET), rhi::dynamic_rhi::SLOTS) };
    let c = unsafe { rhi_table::swap(ctx_field, rhi::command_context::SLOTS) };
    hooks::install(d, c);
    log(&format!(
        "swapped RHI tables: FDynamicRHI {} slots, IRHICommandContext {} slots",
        rhi::dynamic_rhi::SLOTS,
        rhi::command_context::SLOTS
    ));
    SWAPPED.set(()).ok();
}

type CreateDevice = unsafe extern "system" fn(
    *mut c_void, i32, HMODULE, u32, *const i32, u32, u32, *mut *mut c_void, *mut i32, *mut *mut c_void,
) -> i32;
type CreateDeviceAndSwapChain = unsafe extern "system" fn(
    *mut c_void, i32, HMODULE, u32, *const i32, u32, u32, *const c_void, *mut *mut c_void,
    *mut *mut c_void, *mut i32, *mut *mut c_void,
) -> i32;

#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D11CreateDevice(
    adapter: *mut c_void, driver: i32, sw: HMODULE, flags: u32, levels: *const i32, n: u32, sdk: u32,
    dev: *mut *mut c_void, got: *mut i32, ctx: *mut *mut c_void,
) -> i32 {
    on_device();
    unsafe { real::<CreateDevice>("D3D11CreateDevice")(adapter, driver, sw, flags, levels, n, sdk, dev, got, ctx) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D11CreateDeviceAndSwapChain(
    adapter: *mut c_void, driver: i32, sw: HMODULE, flags: u32, levels: *const i32, n: u32, sdk: u32,
    desc: *const c_void, chain: *mut *mut c_void, dev: *mut *mut c_void, got: *mut i32, ctx: *mut *mut c_void,
) -> i32 {
    on_device();
    unsafe {
        real::<CreateDeviceAndSwapChain>("D3D11CreateDeviceAndSwapChain")(
            adapter, driver, sw, flags, levels, n, sdk, desc, chain, dev, got, ctx,
        )
    }
}

static VULKAN: OnceLock<()> = OnceLock::new();

/// With `-vulkan` the engine never creates a D3D11 device, so the Vulkan renderer's
/// methods are patched as soon as the game loads this DLL, before the engine starts.
#[unsafe(no_mangle)]
pub extern "system" fn DllMain(_module: HMODULE, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH {
        diag::install();
        // The allocator swap, tick-manager rewrite and chunk merger failed the 2026-12-07
        // stability audit (target/audit, PR #1): races, stale tick lists, engine calls at
        // forbidden times. They only run with -arkriskyfixes until rebuilt.
        let risky = has_switch("-arkriskyfixes");
        if in_shootergame() && risky {
            mallocfix::install();
        }
        if headless::requested() {
            headless::install();
        } else if vulkan::requested() && in_shootergame() {
            VULKAN.set(()).ok();
            vulkan::install();
        }
        if in_shootergame() {
            cpufix::install();
            if risky {
                tickfix::install();
                chunkmerge::install();
            }
            visfix::install();
        }
        if exe().is_some() {
            loadfix::install();
        }
        if bench::requested() || in_shootergame() {
            bench::install();
        }
    }
    1
}

// The other two entry points DXVK also exports. Overlays (Steam, Discord) look them up
// on whatever "d3d11.dll" is loaded, which in the game is this one.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D11CoreCreateDevice(
    factory: *mut c_void, adapter: *mut c_void, flags: u32, levels: *const i32, n: u32, dev: *mut *mut c_void,
) -> i32 {
    type F = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const i32, u32, *mut *mut c_void) -> i32;
    unsafe { real::<F>("D3D11CoreCreateDevice")(factory, adapter, flags, levels, n, dev) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn D3D11On12CreateDevice(
    d3d12: *mut c_void, flags: u32, levels: *const i32, n: u32, queues: *const *mut c_void, nq: u32, node: u32,
    dev: *mut *mut c_void, ctx: *mut *mut c_void, got: *mut i32,
) -> i32 {
    type F = unsafe extern "system" fn(
        *mut c_void, u32, *const i32, u32, *const *mut c_void, u32, u32, *mut *mut c_void, *mut *mut c_void, *mut i32,
    ) -> i32;
    unsafe { real::<F>("D3D11On12CreateDevice")(d3d12, flags, levels, n, queues, nq, node, dev, ctx, got) }
}

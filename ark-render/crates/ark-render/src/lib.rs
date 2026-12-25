//! Signed, hot-swappable client payload (`ark_payload.dll`) loaded by `d3d11.dll` (`ark-loader`).
//!
//! All detours, vtable hooks, and `UGameEngine::Tick` register through `LoaderHostV1` so
//! newer signed payloads swap in between frames without restarting ARK. Public function
//! addresses are resolved from `ShooterGame.pdb` at load time.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use ark_loader_abi::shared::{classify_exe_path, has_switch_in};
pub(crate) use ark_loader_abi::shared::Exe;
use ark_loader_abi::{LOADER_ABI_V1, LoaderHostV1, PayloadInfoV1};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};

use opt_registry::{ids, is_enabled as opt_on};

mod agent;
mod bench;
mod bench_script;
mod browserfix;
mod buildfix;
mod call_sites;
mod chat;
mod crafting;
pub mod chunkmerge;
mod cpufix;
mod diag;
mod dino_collision;
pub mod dino_motion;
mod focusfix;
#[allow(dead_code, non_snake_case)]
mod game {
    include!(concat!(env!("OUT_DIR"), "/game.rs"));
}
mod graphics;
mod headless;
mod hitreg;
mod hooks;
pub(crate) mod host;
mod hud;
mod hud_toast;
pub mod invariants;
mod join;
mod join_overlay;
mod livemods;
mod loadfix;
mod mallocfix;
mod map;
mod mod_disable;
mod mod_panel;
mod modsync;
pub mod opt_registry;
mod phone;
mod pings;
mod quietwindow;
pub(crate) use diag::report;
#[allow(dead_code, non_snake_case, clippy::all)]
mod rhi {
    include!(concat!(env!("OUT_DIR"), "/rhi.rs"));
}
mod rhi_init;
mod rhi_table;
mod sampler;
mod shrink_gate;
mod self_update;
mod spell_book;
pub mod stream_config;
mod symbols;
mod tickfix;
mod timeline;
mod tiny_overlay;
pub(crate) mod ue;
pub mod vis_oracle;
mod shaderfix;
mod cullfix;
pub mod visfix;
mod vulkan;
mod weapons;
mod wheel;

/// Build-time tag embedded in this payload (defaults to `"standard"`, overridable via
/// `ARK_PAYLOAD_TAG` at compile time for visible hot-swap proof).
pub const PAYLOAD_TAG: &str = match option_env!("ARK_PAYLOAD_TAG") {
    Some(t) => t,
    None => "standard",
};

/// Whether D3D11 RHI vtable wrappers are requested on this launch. Normal play and
/// `-arkjoin` leave `GDynamicRHI` untouched so zero per-draw wrapper overhead or table
/// swaps sit in the D3D11 path.
fn rhi_hooks_requested() -> bool {
    !has_switch("-noarkrhihooks") && (bench::is_bench_mode() || has_switch("-arkdumpshaders") || has_switch("-arkprofile"))
}

pub(crate) fn exe_dir() -> PathBuf {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
    PathBuf::from(String::from_utf16_lossy(&buf[..n as usize])).parent().unwrap().to_path_buf()
}

/// Each exe logs to its own file: routes through the loader's single writer when hosted.
pub(crate) fn log(line: &str) {
    if host::log(line) {
        return;
    }
    let name = if exe() == Some(Exe::Server) { "ark-render-server.log" } else { "ark-render.log" };
    let ms = diag::elapsed_ms();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(exe_dir().join(name)) {
        let _ = writeln!(f, "[+{ms:>7}ms] {line}");
    }
}

pub(crate) fn exe_base() -> usize {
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
    has_switch_in(&command_line(), name)
}

pub(crate) fn exe() -> Option<Exe> {
    static E: std::sync::OnceLock<Option<Exe>> = std::sync::OnceLock::new();
    *E.get_or_init(|| {
        let mut buf = [0u16; 1024];
        let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
        classify_exe_path(&String::from_utf16_lossy(&buf[..n as usize]))
    })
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

/// Compact pre-extracted symbol table (`ark_symbols.bin`, ~20–50 KB) used when the
/// 336 MB `ShooterGame.pdb` is absent in thin-client installs. A client payload prefers its own
/// table, `ark-payload/ark_symbols-<sha12>.bin` (written by a live update, or kept by
/// [`keep_own_symbols`]), so a swap or a rollback never runs against another payload's names.
pub(crate) fn compact_symbols_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("ARK_SYMBOLS_PATH") {
        let t = p.trim();
        if !t.is_empty() {
            return Some(PathBuf::from(t));
        }
    }
    if exe()? == Exe::Client {
        if let Some(own) = host::payload_sha12().map(|s| self_update::symbols_for(&exe_dir().join("ark-payload"), &s)) {
            if own.is_file() {
                return Some(own);
            }
        }
    }
    Some(exe_dir().join(match exe()? {
        Exe::Client => "ark_symbols.bin",
        Exe::Server => "ark_symbols_server.bin",
    }))
}

/// After a client payload loaded the shared `Win64/ark_symbols.bin`, keep a copy as its own
/// table so a later live update (which rewrites the shared file) can still roll back to it.
fn keep_own_symbols(loaded: &std::path::Path) {
    let (Some(sha12), Some(Exe::Client)) = (host::payload_sha12(), exe()) else { return };
    let own = self_update::symbols_for(&exe_dir().join("ark-payload"), &sha12);
    if own == loaded || own.is_file() {
        return;
    }
    if let Err(e) = std::fs::create_dir_all(exe_dir().join("ark-payload")).and_then(|_| std::fs::copy(loaded, &own)) {
        log(&format!("symbols: could not keep {}: {e}", own.display()));
    }
}

fn symbols() -> Option<&'static symbols::Symbols> {
    static S: OnceLock<Option<symbols::Symbols>> = OnceLock::new();
    S.get_or_init(|| {
        let t = std::time::Instant::now();
        let pdb = pdb_path();
        let compact = compact_symbols_path();
        let pe_id = unsafe { symbols::PeIdentity::from_module_base(exe_base()) };
        match symbols::Symbols::load_with_fallback(pdb.as_deref(), compact.as_deref(), pe_id) {
            Ok((s, symbols::SymbolSource::Pdb)) => {
                log(&format!("pdb read in {:?}, {} publics", t.elapsed(), s.len()));
                Some(s)
            }
            Ok((s, symbols::SymbolSource::CompactTable(pe))) => {
                if let Some(c) = compact.as_deref() {
                    keep_own_symbols(c);
                }
                log(&format!(
                    "compact ark_symbols.bin loaded in {:?}, {} publics (PE ts={:#010x} img={:#010x})",
                    t.elapsed(),
                    s.len(),
                    pe.time_date_stamp,
                    pe.size_of_image,
                ));
                Some(s)
            }
            Err(e) => {
                log(&format!("symbols load failed: {e}"));
                None
            }
        }
    })
    .as_ref()
}

static VULKAN: OnceLock<()> = OnceLock::new();
static SELF_CHECK_NEEDS_HOOKS: AtomicBool = AtomicBool::new(true);

/// Invoked by `d3d11.dll` inside `D3D11CreateDevice` / `D3D11CreateDeviceAndSwapChain`.
/// Only swaps D3D11 RHI vtables when profiling, benchmarking, or shader dumping asked for them.
unsafe extern "C" fn on_device() {
    static SWAPPED: OnceLock<()> = OnceLock::new();
    static DEVICE_LOCK: Mutex<()> = Mutex::new(());
    if SWAPPED.get().is_some() || VULKAN.get().is_some() || !in_shootergame() || !rhi_hooks_requested() {
        return;
    }
    let Ok(_guard) = DEVICE_LOCK.lock() else { return };
    if SWAPPED.get().is_some() {
        return;
    }
    let (Some(g), Some(dyn_vt), Some(ctx_vt)) = (
        ue::sym("?GDynamicRHI@@3PEAVFDynamicRHI@@EA"),
        ue::sym("??_7FD3D11DynamicRHI@@6BFDynamicRHI@@@"),
        ue::sym("??_7FD3D11DynamicRHI@@6BIRHICommandContext@@@"),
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
    let (d, d_pub) = unsafe { rhi_table::prepare(fields.byte_add(rhi::dynamic_rhi::VPTR_OFFSET), rhi::dynamic_rhi::SLOTS) };
    let (c, c_pub) = unsafe { rhi_table::prepare(ctx_field, rhi::command_context::SLOTS) };
    hooks::install(d, c);
    unsafe {
        d_pub.publish();
        c_pub.publish();
    }
    log(&format!(
        "swapped RHI tables: FDynamicRHI {} slots, IRHICommandContext {} slots",
        rhi::dynamic_rhi::SLOTS,
        rhi::command_context::SLOTS
    ));
    SWAPPED.set(()).ok();
}

/// Logs every Rust panic (location + message) to ark-render.log before the default hook:
/// a GUI process has no stderr consumer, and the default hook alone left three join crashes
/// (Dec 13 2026, BEX64 in `panic_with_hook`) with no recorded cause.
fn install_panic_hook() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let loc = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_else(|| "?".into());
            let msg = info.payload().downcast_ref::<&str>().map(|s| s.to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown payload".into());
            log(&format!("panic at {loc}: {msg}"));
            prev(info);
        }));
    });
}

/// Entry point called by `d3d11.dll` (`ark-loader`) both at launch (before `WinMain`)
/// and during a between-frames hot-swap (`is_hotswap == 1`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ark_payload_activate_v1(
    host_ptr: *const LoaderHostV1,
    is_hotswap: u32,
    out_info: *mut PayloadInfoV1,
) -> i32 {
    if host_ptr.is_null() {
        return -1;
    }
    install_panic_hook();
    let abi = unsafe { (*host_ptr).abi_version };
    if abi != LOADER_ABI_V1 {
        return -2;
    }
    let hotswap = is_hotswap != 0;
    let res = std::panic::catch_unwind(|| {
        let t_activate = std::time::Instant::now();
        let mut loadfix_ms = 0.0f64;
        host::set_host(host_ptr, hotswap);
        let dir = exe_dir();
        let cmd = command_line();
        let runtime_cfg = stream_config::resolve_live(&dir, &cmd);
        stream_config::set_active(&runtime_cfg);
        if let Some(ref err) = runtime_cfg.config_error {
            log(&format!("ark-stream: malformed ark-stream.json ({err}); failing closed -> stock mode"));
        }
        log(&runtime_cfg.summary_line());

        let risky = has_switch("-arkriskyfixes");
        let mut startup_skipped = 0u32;
        // Layer 4: every activation (launch and hot-swap) re-reads env + `ark_opt_override.env`,
        // then a watcher applies live-capable opts when the file changes.
        let override_path = opt_registry::override_file_path(&dir);
        let override_sig = opt_registry::override_signature(&override_path);
        opt_registry::init(Some(&override_path), runtime_cfg.streaming_enabled);
        log(&opt_registry::summary_line());
        if in_shootergame() {
            start_opt_watch(override_path, override_sig, runtime_cfg.streaming_enabled);
        }
        invariants::on_activate();

        let plan = stream_config::ActivationPlan::compute(
            &runtime_cfg,
            in_shootergame(),
            exe().is_some(),
            bench::requested(),
            opt_on(ids::LOADFIX),
            opt_on(ids::LOADFIX_STREAM_FILE),
        );
        SELF_CHECK_NEEDS_HOOKS.store(plan.require_nonzero_hooks_on_self_check, Ordering::Release);

        if !hotswap {
            if plan.install_rhi_device_hook {
                host::register_on_device(Some(on_device));
            }
            if plan.install_boot_perf_hooks {
                if in_shootergame() && opt_on(ids::BOOT_MALLOCFIX) {
                    mallocfix::install();
                }
                if headless::requested() {
                    headless::install();
                } else if vulkan::requested() && in_shootergame() {
                    VULKAN.set(()).ok();
                    vulkan::install();
                }
                if in_shootergame() {
                    quietwindow::install_screen();
                }
                if in_shootergame() && quietwindow::requested() {
                    quietwindow::install();
                }
            }
        } else if plan.install_boot_perf_hooks
            && (headless::requested() || vulkan::requested() || quietwindow::requested() || risky)
        {
            startup_skipped += 1;
            log("payload: hot-swap skipped process-start-only renderer/allocator init (applies on next launch)");
        }

        if in_shootergame() && !hotswap && opt_on(ids::LOADFIX_MISSING_MOVIE) {
            loadfix::missing_movie::install();
        }
        if plan.install_diag {
            diag::install();
        }
        if plan.install_perf_hooks {
            focusfix::record_game_thread();
            if opt_on(ids::CPUFIX) {
                cpufix::install();
            }
            if !hotswap {
                if opt_on(ids::BOOT_TICKFIX) {
                    tickfix::install();
                }
                if opt_on(ids::BOOT_CHUNKMERGE) {
                    chunkmerge::install();
                }
            }
            if opt_on(ids::VISFIX) {
                visfix::install();
            }
            // Both hand real Direct3D objects to the GPU, and the `-arkheadless` null renderer has none:
            // the shader swap crashed the client as soon as The Island's sun shadows rendered.
            if !headless::requested() {
                shaderfix::install();
                cullfix::install();
            }
            if opt_on(ids::VIS_ORACLE) {
                vis_oracle::install();
            }
            if opt_on(ids::GRAPHICS) {
                graphics::install();
            }
            if opt_on(ids::BROWSERFIX) {
                browserfix::install();
            }
            livemods::install();
            hud::install();
            pings::install();
            crafting::install();
            wheel::install();
            map::install();
            if opt_on(ids::CHAT) {
                chat::install();
            }
            if opt_on(ids::HITREG) {
                hitreg::install();
            }
            weapons::install();
            if opt_on(ids::BUILDFIX) {
                buildfix::install();
            }
            if opt_on(ids::DINO_COLLISION) {
                dino_collision::install();
            }
        }
        if plan.install_perf_hooks || plan.install_stream_vfs {
            join::install();
        }
        if plan.install_loadfix_perf_hooks || plan.install_stream_vfs {
            let t = std::time::Instant::now();
            loadfix::install(&plan, runtime_cfg.stream.as_ref());
            loadfix_ms = t.elapsed().as_secs_f64() * 1000.0;
        }
        if plan.install_perf_hooks || plan.install_stream_vfs {
            join::start(runtime_cfg.stream.as_ref().map(|c| c.cache_dir.as_path()));
        }
        // Outside Own (Stage 24.4 wiring): startup sync must finish for complete local mods.
        modsync::ready::install();
        // Joining a modded server from Tiny: local .mod answers ConvertIdToModInfo (ModMisMatch fix).
        modsync::modinfo::install();
        if plan.install_bench_tick {
            bench::install(plan.install_bench_steam_join_hooks);
        }
        if in_shootergame() {
            agent::start();
            self_update::start();
        }

        if !out_info.is_null() {
            let mut info = PayloadInfoV1 {
                abi_version: LOADER_ABI_V1,
                hooks_installed: host::hooks_installed(),
                startup_only_skipped: startup_skipped,
                _pad: 0,
                tag: [0; 64],
            };
            let tb = PAYLOAD_TAG.as_bytes();
            let n = tb.len().min(info.tag.len() - 1);
            info.tag[..n].copy_from_slice(&tb[..n]);
            unsafe { *out_info = info };
        }
        log(&format!(
            "payload: v{} (tag={PAYLOAD_TAG}, mode={}, hotswap={hotswap}) activated with {} hooks",
            host::payload_version(),
            runtime_cfg.mode.as_str(),
            host::hooks_installed()
        ));
        if hotswap {
            let deact = std::env::var(SWAP_DEACTIVATE_ENV).ok();
            // SAFETY: as in `ark_payload_deactivate_v1`.
            unsafe { std::env::remove_var(SWAP_DEACTIVATE_ENV) };
            let activate_ms = t_activate.elapsed().as_secs_f64() * 1000.0;
            log(&swap_cost_line(deact.as_deref(), activate_ms, loadfix_ms));
        }
        0
    });
    res.unwrap_or(-3)
}

/// Watches `ark_opt_override.env` twice a second and applies `opt_registry::LIVE_APPLY` opts when
/// it changes (edit or delete), so toggling chat needs no swap or restart. One thread per payload;
/// it exits after this payload deactivates (old payloads stay loaded, like the agent pipe).
fn start_opt_watch(path: std::path::PathBuf, mut last: Option<(u64, std::time::SystemTime)>, streaming: bool) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("ark-opt-watch".into()).spawn(move || {
        while !host::is_deactivated() {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let sig = opt_registry::override_signature(&path);
            if sig == last || host::is_deactivated() {
                continue;
            }
            last = sig;
            let states = opt_registry::evaluate(Some(&path), streaming);
            log(&opt_registry::apply_live(&opt_registry::OPT_REGISTRY, &states).summary_line());
        }
    });
    if spawned.is_err() {
        log("opt_registry: watcher thread failed to start; opts change on the next swap");
    }
}

/// Self-check called by `d3d11.dll` immediately after `ark_payload_activate_v1`.
/// Returning non-zero triggers automatic rollback to the previous good payload.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ark_payload_self_check_v1(_host: *const LoaderHostV1) -> i32 {
    let res = std::panic::catch_unwind(|| {
        if has_switch("-arkfailpayloadselfcheck") {
            log("payload: self-check forced failure via -arkfailpayloadselfcheck");
            return -99;
        }
        if SELF_CHECK_NEEDS_HOOKS.load(Ordering::Acquire) && in_shootergame() && host::hooks_installed() == 0 {
            log("payload: self-check failed (0 hooks installed in ShooterGame)");
            return -10;
        }
        0
    });
    res.unwrap_or(-4)
}

/// Called by `d3d11.dll` strictly between frames before `detach_all()` and activating
/// the replacement payload generation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ark_payload_deactivate_v1() {
    let _ = std::panic::catch_unwind(|| {
        let t0 = std::time::Instant::now();
        host::mark_deactivated();
        join::on_deactivate();
        modsync::ready::on_deactivate();
        let t_loadfix = std::time::Instant::now();
        loadfix::on_deactivate();
        let loadfix_ms = t_loadfix.elapsed().as_secs_f64() * 1000.0;
        browserfix::on_deactivate();
        mod_disable::forget();
        timeline::on_deactivate();
        map::on_deactivate();
        chat::on_deactivate();
        pings::forget();
        wheel::on_deactivate();
        buildfix::forget();
        dino_collision::on_deactivate();
        vis_oracle::on_deactivate();
        invariants::on_deactivate();
        diag::on_deactivate();
        bench::on_deactivate();
        agent::on_deactivate();
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
        // The next generation (another DLL, own statics) reports the whole swap's game-thread
        // cost in one line; the process environment is the one place both can see.
        // SAFETY: Windows-only payload; SetEnvironmentVariableW is process-wide and thread-safe.
        unsafe { std::env::set_var(SWAP_DEACTIVATE_ENV, format!("{total_ms:.1},{loadfix_ms:.1}")) };
        log(&format!(
            "payload: v{} deactivated for hot-swap in {total_ms:.1} ms (loadfix/stream {loadfix_ms:.1} ms)",
            host::payload_version()
        ));
    });
}

/// `"<deactivate ms>,<loadfix ms>"` from the outgoing generation, read once by the next one.
const SWAP_DEACTIVATE_ENV: &str = "OPENARK_SWAP_DEACTIVATE_MS";

/// `payload: hot-swap game-thread cost: ...`: the payload's share of one swap (the loader's
/// DLL copy + `LoadLibraryW` are the rest of its "hot-swapped ... in X ms").
fn swap_cost_line(deactivate: Option<&str>, activate_ms: f64, loadfix_ms: f64) -> String {
    let (deact, deact_lf) = deactivate
        .and_then(|s| s.split_once(','))
        .and_then(|(a, b)| Some((a.trim().parse::<f64>().ok()?, b.trim().parse::<f64>().ok()?)))
        .map_or(("?".to_string(), "?".to_string()), |(a, b)| (format!("{a:.1}"), format!("{b:.1}")));
    format!(
        "payload: hot-swap game-thread cost: deactivate {deact} ms (loadfix/stream {deact_lf} ms), activate {activate_ms:.1} ms (loadfix/stream {loadfix_ms:.1} ms; stream connect runs in the background)"
    )
}

#[cfg(test)]
mod swap_cost_tests {
    #[test]
    fn swap_cost_line_reads_the_outgoing_generations_numbers() {
        assert_eq!(
            super::swap_cost_line(Some("12.34,3.0"), 20.06, 1.26),
            "payload: hot-swap game-thread cost: deactivate 12.3 ms (loadfix/stream 3.0 ms), activate 20.1 ms (loadfix/stream 1.3 ms; stream connect runs in the background)"
        );
        assert!(super::swap_cost_line(None, 1.0, 0.0).contains("deactivate ? ms (loadfix/stream ? ms)"));
        assert!(super::swap_cost_line(Some("junk"), 1.0, 0.0).contains("deactivate ? ms"));
    }
}

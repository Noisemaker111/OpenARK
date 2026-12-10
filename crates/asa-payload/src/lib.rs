// lib.rs — asa_payload.dll entry points (`asa_payload_init` / `asa_payload_shutdown`), HostApi wrapper, and profiler/patches.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use asa_abi::{HostApi, ABI_VERSION, EXPECTED_IMAGE_SIZE, EXPECTED_TIMESTAMP};

// Compile-time check that `asa-abi` and generated `asa-sdk` target the exact same server binary.
const _: () = assert!(EXPECTED_TIMESTAMP == asa_sdk::SERVER_EXE_TIMESTAMP);
const _: () = assert!(EXPECTED_IMAGE_SIZE == asa_sdk::SERVER_EXE_SIZE);

pub mod boot_fixes;
pub mod idle_tick;
pub mod local_mp;
pub mod mem_audit;
pub mod mem_fixes;
pub mod perf_fixes;
pub mod persist;
pub mod profiler;
pub mod save_fixes;
pub mod sdk_dump;
pub mod telemetry;
pub mod uobject_census;
pub mod visibility;
pub mod wave11_ram;
mod win32;
pub mod world_pop;

static HOST_PTR: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn host() -> Option<&'static HostApi> {
    let p = HOST_PTR.load(Ordering::Acquire);
    if p == 0 {
        None
    } else {
        Some(unsafe { &*(p as *const HostApi) })
    }
}

pub(crate) fn log(msg: &str) {
    if let Some(h) = host() {
        (h.log)(msg.as_ptr(), msg.len());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn asa_payload_init(host_ptr: *const HostApi) -> i32 {
    if host_ptr.is_null() {
        return -1;
    }
    let h = unsafe { &*host_ptr };
    if h.abi_version != ABI_VERSION {
        return -2;
    }
    HOST_PTR.store(host_ptr as usize, Ordering::Release);

    let build_match = h.exe_timestamp == EXPECTED_TIMESTAMP && h.exe_size == EXPECTED_IMAGE_SIZE;
    log(&format!(
        "asa_payload_init: base=0x{:X} size=0x{:X} ts=0x{:08X} build_match={build_match} main_tid={} build_tag={}",
        h.exe_base,
        h.exe_size,
        h.exe_timestamp,
        h.main_tid,
        // `ASA_PAYLOAD_BUILD_TAG=<tag> cargo build` stamps a build so hot-reload proofs can tell generations apart.
        option_env!("ASA_PAYLOAD_BUILD_TAG").unwrap_or("-")
    ));

    let restored_pc = local_mp::restore_persistent_state();
    if restored_pc != 0 {
        log(&format!(
            "asa_payload_init: restored active player controller 0x{restored_pc:X} across hot-reload"
        ));
    }

    if build_match && std::env::var("ASA_MEM_AUDIT").ok().as_deref() == Some("1") {
        mem_audit::install(h);
    }

    let enable_fixes = build_match && std::env::var("ASA_NO_FIXES").ok().as_deref() != Some("1");
    if enable_fixes {
        boot_fixes::install(h);
        save_fixes::install(h);
        world_pop::install(h);
        perf_fixes::install(h);
        visibility::install(h);
        mem_fixes::install(h);
        wave11_ram::install(h);
        local_mp::install(h);
        idle_tick::install(h);
    }

    if build_match && std::env::var("ASA_TELEMETRY").ok().as_deref() == Some("1") {
        telemetry::install(h, !enable_fixes);
    }

    if build_match && std::env::var("ASA_DUMP_SDK").ok().as_deref() == Some("1") {
        sdk_dump::install(h);
    }

    // Start GameThread stack & stall profiler when ASA_PROFILE_OUT is set.
    if let Ok(out_str) = std::env::var("ASA_PROFILE_OUT") {
        if !out_str.is_empty() {
            let period_ms = std::env::var("ASA_PROFILE_MS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(1);
            let stall_threshold_ms = std::env::var("ASA_STALL_MS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(40);
            let phase_file = std::env::var("ASA_PHASE_FILE").ok().map(PathBuf::from);
            log(&format!(
                "starting GameThread stack sampler: out={out_str} period={period_ms}ms stall>={stall_threshold_ms}ms"
            ));
            profiler::start_profiler(profiler::ProfilerConfig {
                exe_base: h.exe_base,
                exe_size: h.exe_size,
                main_tid: h.main_tid,
                out_path: PathBuf::from(out_str),
                phase_file,
                period_ms,
                stall_threshold_ms,
            });
        }
    }

    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn asa_payload_shutdown() -> i32 {
    log("asa_payload_shutdown");
    // First: wake any in-flight Wave 10 idle wait so the GameThread leaves payload code before FreeLibrary.
    idle_tick::shutdown();
    // Close Wave 11's spawn gate while its accounting detours are detached (next gen re-opens it).
    wave11_ram::shutdown();
    world_pop::save_persistent_state();
    local_mp::save_persistent_state();
    boot_fixes::flush_stats();
    save_fixes::flush_stats(true);
    perf_fixes::flush_stats();
    world_pop::flush_stats();
    visibility::flush_stats();
    mem_fixes::flush_stats(false);
    wave11_ram::flush_stats();
    local_mp::flush_stats();
    idle_tick::flush_stats();
    telemetry::flush();
    profiler::stop_profiler();
    sdk_dump::shutdown();
    mem_audit::shutdown();
    0
}

/// Alias export matching `asa_payload_attach` naming for unified client/server hot-reload tooling.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asa_payload_attach(host_ptr: *const HostApi) -> i32 {
    unsafe { asa_payload_init(host_ptr) }
}

/// Alias export matching `asa_payload_detach` naming for unified client/server hot-reload tooling.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asa_payload_detach() -> i32 {
    unsafe { asa_payload_shutdown() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_null_host() {
        assert_eq!(unsafe { asa_payload_init(std::ptr::null()) }, -1);
    }
}

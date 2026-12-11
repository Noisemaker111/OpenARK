// sdk_dump.rs — Thin server wrapper over shared `asa-sdk-dump` crate (zero code duplication).
// Opt-in (`ASA_DUMP_SDK=1`) probe-guarded UE 5.8.3 runtime reflection SDK dumper writing
// `target/asatool-index/sdk-server.json`. Zero runtime overhead when `ASA_DUMP_SDK` is unset.

use asa_abi::{globals, HostApi, EXPECTED_IMAGE_SIZE, EXPECTED_TIMESTAMP};

pub use asa_sdk_dump::{
    dump_if_requested, dump_now, offsets, resolve_output_path, walk_sdk, write_atomic_sdk,
    write_sdk_json, DumpSummary, DumpedField, DumpedFunc, DumpedSdk, DumpedType, MemoryReader,
    TargetDumpConfig, WalkConfig, Win32SafeReader, CLIENT_98_15_CONFIG, SERVER_98_28_CONFIG,
};

// Compile-time guard: `asa-sdk-dump::SERVER_98_28_CONFIG` must stay locked to `asa-abi`.
const _: () = {
    assert!(SERVER_98_28_CONFIG.expected_timestamp == EXPECTED_TIMESTAMP);
    assert!(SERVER_98_28_CONFIG.expected_image_size == EXPECTED_IMAGE_SIZE);
    assert!(SERVER_98_28_CONFIG.guobject_array_rva == globals::GUOBJECT_ARRAY);
    assert!(SERVER_98_28_CONFIG.fname_pool_rva == globals::FNAME_POOL);
    assert!(SERVER_98_28_CONFIG.fname_pool_init_rva == globals::FNAME_POOL_INITIALIZED);
    assert!(SERVER_98_28_CONFIG.readiness_ptr_rva == globals::GWORLD);
};

/// Spawn opt-in watcher thread when `ASA_DUMP_SDK=1`. Waits until `GEngine`/`GWorld` + `GUObjectArray`
/// are populated, then dumps `target/asatool-index/sdk-server.json` once.
pub fn install(h: &HostApi) {
    asa_sdk_dump::install_watcher(
        h.exe_base,
        h.exe_size,
        h.exe_timestamp,
        SERVER_98_28_CONFIG,
        None,
        Some(crate::log),
    );
}

/// Called from `asa_payload_shutdown`: stops watcher and dumps immediately if not yet dumped.
pub fn shutdown() {
    asa_sdk_dump::shutdown_watcher(Some(crate::log));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_config_matches_asa_abi_globals() {
        assert_eq!(SERVER_98_28_CONFIG.guobject_array_rva, globals::GUOBJECT_ARRAY);
        assert_eq!(SERVER_98_28_CONFIG.fname_pool_rva, globals::FNAME_POOL);
        assert_eq!(
            SERVER_98_28_CONFIG.fname_pool_init_rva,
            globals::FNAME_POOL_INITIALIZED
        );
        assert_eq!(SERVER_98_28_CONFIG.readiness_ptr_rva, globals::GWORLD);
    }
}

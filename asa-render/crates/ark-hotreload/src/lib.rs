// lib.rs — Standalone, game-agnostic atomic DLL/.so hot-reload engine (`ark-hotreload`) for ASE & ASA client and server.

pub mod abi;
pub mod manager;
pub mod platform;
pub mod shadow;
pub mod state;
pub mod verify;
pub mod watcher;

/// Alias for explicit C ABI contract consumers (`ark_hotreload::ark_hotreload_abi::*`).
pub use abi as ark_hotreload_abi;

pub use abi::{
    FnPayloadApiVersion, FnPayloadAttach, FnPayloadDetach, HostContext, ARK_HOTRELOAD_ABI_VERSION,
    ARK_HOTRELOAD_OK, SYM_PAYLOAD_API_VERSION, SYM_PAYLOAD_ATTACH, SYM_PAYLOAD_DETACH,
};
pub use manager::{HotReloadConfig, HotReloadManager, ReloadError, ReloadOutcome};
pub use platform::{BackendError, NativeBackend, NativeHandle, PayloadBackend};
pub use shadow::{cleanup_stale_shadows, default_lib_ext, shadow_filename, CleanupReport};
pub use state::StateBag;
pub use verify::{
    generate_secret_key, hex_decode, hex_encode, is_native_payload_header, os_random,
    parse_key32_arg, public_key_from_secret, sha256_bytes, sha256_file, sha256_hex,
    sign_payload_digest, VerifyError, VerifyPolicy,
};
pub use watcher::{ReloadWatcher, WatchEvent};

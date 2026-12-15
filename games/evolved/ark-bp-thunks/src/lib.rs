//! Stage 88.14: Full-game UE 4.5 / ASE Blueprint native C++ thunk bridge (`ark-bp-thunks`).
//!
//! Provides [`ArkNativeHost`] implementing `ark_bpvm::VmHost` backed by the landed standalone
//! native server crates (`ark-world`, `ark-physics`, `ark-movement`, `ark-ai`, `ark-gameplay`,
//! `ark-mods-runtime`) plus structured `missing_thunk` telemetry compatible with
//! `ark-native-diag`'s `ark-server-diag/v1` schema.

pub mod actor;
pub mod gameplay_statics;
pub mod host;
pub mod inventory;
pub mod math_ext;
pub mod primal;
pub mod telemetry;
pub mod world_ops;

pub use host::{AiControllerState, ArkNativeHost};
pub use telemetry::{CensusCoverage, MissingThunkRecord, MissingThunkTracker, evaluate_census_coverage};

/// Returns `true` if `func_name` is implemented by `ark-bp-thunks` (in addition to `ark-bpvm`'s
/// built-in Kismet libraries).
pub fn has_native_thunk(_class_hint: Option<&str>, func_name: &str) -> bool {
    let lower = func_name.to_ascii_lowercase();
    math_ext::has(&lower)
        || gameplay_statics::has(&lower)
        || world_ops::has(&lower)
        || actor::has(&lower)
        || primal::has(&lower)
        || inventory::has(&lower)
}

/// Returns `true` if `func_name` is implemented by either `ark-bpvm`'s built-in Kismet libraries
/// OR `ark-bp-thunks`.
pub fn is_supported_thunk(class_hint: Option<&str>, func_name: &str) -> bool {
    ark_bpvm::natives::has_builtin(class_hint, func_name) || has_native_thunk(class_hint, func_name)
}

#[cfg(test)]
mod tests;

//! Core UE 4.5 Kismet library native thunks (`KismetMathLibrary`, `KismetStringLibrary`,
//! `KismetArrayLibrary`, `KismetSystemLibrary`, `KismetTextLibrary`).

pub mod array;
pub mod math;
pub mod string;
pub mod system;

use crate::host::{MemoryHost, VmError};
use crate::value::{ObjectId, Value};

/// Returns true if a built-in UE 4.5 Kismet native thunk exists for `func_name`.
pub fn has_builtin(_class_hint: Option<&str>, func_name: &str) -> bool {
    let f = func_name.to_ascii_lowercase();
    math::has(&f) || string::has(&f) || array::has(&f) || system::has(&f)
}

/// Dispatches a built-in UE 4.5 Kismet native thunk, mutating `args` in place for `out`/`ref` parameters.
pub fn dispatch_builtin(
    host: &mut MemoryHost,
    target: Option<ObjectId>,
    _class_hint: Option<&str>,
    func_name: &str,
    args: &mut [Value],
) -> Result<Option<Value>, VmError> {
    let f = func_name.to_ascii_lowercase();
    if let Some(res) = math::call(&f, args)? {
        return Ok(Some(res));
    }
    if let Some(res) = string::call(&f, args)? {
        return Ok(Some(res));
    }
    if let Some(res) = array::call(&f, args)? {
        return Ok(res);
    }
    if let Some(res) = system::call(host, target, &f, args)? {
        return Ok(res);
    }
    Err(VmError::FunctionNotFound { target, name: func_name.to_string() })
}

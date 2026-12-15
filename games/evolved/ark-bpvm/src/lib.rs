//! Standalone UE 4.5 / ASE Kismet Blueprint Bytecode VM (native server Module 7).
//!
//! Executes cooked ARK: Survival Evolved and Workshop mod Blueprint bytecode decoded by
//! [`ark_package::script`] with exact UE 4.5 `UObject::ProcessInternal` / `FFrame::Step`
//! semantics, exact in-memory jump offsets, lvalue mutation, delegates, casts, and core
//! Kismet library native thunks.

pub mod exec;
pub mod frame;
pub mod host;
pub mod loader;
pub mod natives;
pub mod opcode;
pub mod program;
pub mod value;

pub use exec::{CallResult, DEFAULT_CALL_DEPTH_LIMIT, DEFAULT_STEP_LIMIT, Vm};
pub use frame::{Frame, LValue};
pub use host::{ClassDef, FunctionTarget, MemoryHost, NativeThunk, ObjectInstance, StructFieldDef, VmError, VmHost};
pub use loader::{LoadedPackage, load_package, load_package_bytes};
pub use opcode::{CastToken, Opcode, TokenCensus, is_supported_token};
pub use program::{CPF_OUT_PARM, CPF_PARM, CPF_REFERENCE_PARM, CPF_RETURN_PARM, CompiledArg, CompiledExpr, CompiledFunction, ParamDesc, SymbolRef};
pub use value::{DelegateRef, FText, ObjectId, Quat, Rotator, Transform, Value, Vec3};

#[cfg(test)]
mod tests;

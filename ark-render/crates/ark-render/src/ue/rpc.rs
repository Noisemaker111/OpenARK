//! Calling a UE4 RPC stub only on an object whose class has the RPC.
//!
//! A generated stub such as `AShooterPlayerController::ServerGlobalCommand` runs
//! `ProcessEvent(FindFunction(NAME_ServerGlobalCommand), &Parms)` with no null check. On an
//! object whose class lacks the function (the main menu's controller, or a joining
//! client's first controller before the server's ShooterPlayerController arrives),
//! `FindFunction` returns null and `UObject::ProcessEvent+0x1df` reads 0x90 from it
//! (Stage 86, Dump-991477520: a payload hot swap at the main menu sent its `hello`).
//! [`Rpc::stub_for`] hands out the stub only after that same lookup succeeds.
use core::ffi::c_void;
use std::sync::OnceLock;

use game_toolkit::call::GameFn;
use game_toolkit::ptr::GamePtr;

use super::sym;

const SYM_FIND_FUNCTION: &str = "?FindFunction@UObject@@QEBAPEAVUFunction@@VFName@@@Z";
type FindFunction = unsafe extern "system" fn(*const c_void, u64) -> *mut c_void;

/// One RPC stub plus the `FName` global its body looks the `UFunction` up by
/// (`SHOOTERGAME_<Rpc>`, read off the stub's `mov rdx,[FName]` before `FindFunction`).
pub struct Rpc<F: Copy> {
    stub: GameFn<F>,
    name: usize,
}

impl<F: Copy> Rpc<F> {
    /// Resolves the stub and its name global; `None` when either symbol is missing.
    pub fn resolve(stub_sym: &str, name_sym: &str) -> Option<Self> {
        Some(Self { stub: sym(stub_sym).and_then(GameFn::from_addr)?, name: sym(name_sym)? })
    }

    /// The stub, when `obj`'s class has this RPC; `None` for a null object, a class
    /// without it, or a build without `UObject::FindFunction`.
    pub fn stub_for(&self, obj: *const c_void) -> Option<F> {
        static FIND: OnceLock<Option<GameFn<FindFunction>>> = OnceLock::new();
        let find = (*FIND.get_or_init(|| sym(SYM_FIND_FUNCTION).and_then(GameFn::from_addr)))?;
        let fname = GamePtr::<u8>::new(self.name)?.read_at::<u64>(0)?;
        has_function(obj, fname, |o, n| unsafe { find.as_fn()(o, n) }).then(|| self.stub.as_fn())
    }
}

/// Pure rule behind [`Rpc::stub_for`]: a live object whose class lookup finds the function.
fn has_function(obj: *const c_void, fname: u64, find: impl Fn(*const c_void, u64) -> *mut c_void) -> bool {
    GamePtr::<c_void>::from_ptr(obj.cast_mut()).is_some() && !find(obj, fname).is_null()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_class_without_the_rpc_gets_no_stub() {
        let pc = std::ptr::without_provenance::<c_void>(0x1b6_3729_9b20);
        let ufunction = std::ptr::without_provenance_mut::<c_void>(0x1b8_0000_1000);
        // The menu controller from Dump-991477520: FindFunction found nothing.
        assert!(!has_function(pc, 7, |_, _| std::ptr::null_mut()));
        // A ShooterPlayerController in a joined or hosted game.
        assert!(has_function(pc, 7, |_, _| ufunction));
        // No controller at all: never asks the class.
        assert!(!has_function(std::ptr::null(), 7, |_, _| panic!("looked up on a null object")));
    }
}

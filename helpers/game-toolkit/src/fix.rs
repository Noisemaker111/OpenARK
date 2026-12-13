//! Fix-module scaffolding: atomic counters and per-fix hook bundles.
//!
//! [`counters!`] generates a `#[repr(C)]` block of relaxed `AtomicU64`
//! counters with a plain-value snapshot. [`fixes!`] (alias
//! [`fix_registry!`]) declares one fix module's kill switch, original
//! slots, counters, hook specs, and an `install_all` that rejects
//! duplicate targets; see the macro docs for the exact DSL.

/// Generates a counter block: a `#[repr(C)]` struct of `AtomicU64`
/// fields with `const fn new()`, per-field `inc_<field>()` /
/// `add_<field>(n)` / `get_<field>()` (all `Relaxed`), `snapshot()`,
/// and `reset()`, plus a `Copy` plain-`u64` snapshot struct.
///
/// ```ignore
/// counters!(MyCounters, MyCountersSnapshot, hits, misses);
/// pub static COUNTERS: MyCounters = MyCounters::new();
/// ```
#[macro_export]
macro_rules! counters {
    ($struct_name:ident, $snapshot_name:ident $(, $field:ident)* $(,)?) => {
        #[repr(C)]
        pub struct $struct_name {
            $(pub $field: ::std::sync::atomic::AtomicU64),*
        }

        #[allow(dead_code)]
        impl $struct_name {
            /// All counters at zero.
            pub const fn new() -> Self {
                Self {
                    $($field: ::std::sync::atomic::AtomicU64::new(0)),*
                }
            }

            $(
                $crate::paste! {
                    #[doc = concat!("Increments the `", stringify!($field), "` counter.")]
                    pub fn [<inc_ $field>](&self) {
                        self.$field.fetch_add(1, ::std::sync::atomic::Ordering::Relaxed);
                    }

                    #[doc = concat!("Adds `n` to the `", stringify!($field), "` counter.")]
                    pub fn [<add_ $field>](&self, n: u64) {
                        self.$field.fetch_add(n, ::std::sync::atomic::Ordering::Relaxed);
                    }

                    #[doc = concat!("Reads the `", stringify!($field), "` counter.")]
                    pub fn [<get_ $field>](&self) -> u64 {
                        self.$field.load(::std::sync::atomic::Ordering::Relaxed)
                    }
                }
            )*

            /// Plain-value copy of every counter.
            pub fn snapshot(&self) -> $snapshot_name {
                $snapshot_name {
                    $($field: self.$field.load(::std::sync::atomic::Ordering::Relaxed)),*
                }
            }

            /// Zeroes every counter.
            pub fn reset(&self) {
                $(self.$field.store(0, ::std::sync::atomic::Ordering::Relaxed);)*
            }
        }

        impl ::core::default::Default for $struct_name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl ::core::fmt::Debug for $struct_name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.debug_struct(stringify!($struct_name))
                    $(.field(stringify!($field), &self.$field.load(::std::sync::atomic::Ordering::Relaxed)))*
                    .finish()
            }
        }

        /// Plain-value snapshot of [`$struct_name`](struct@$struct_name).
        #[repr(C)]
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
        pub struct $snapshot_name {
            $(pub $field: u64),*
        }
    };
}

/// Declares one fix module: kill switch, counters, original slots, hook
/// specs, and `install_all(backend)`.
///
/// ```ignore
/// fixes! {
///     counters: hits, misses;
///     hooks: [
///         "my_hook" @ target_addr => my_detour, MY_ORIG: unsafe extern "system" fn(*mut u8) -> bool, prologue: b"\x48\x89", rip_rel: false,
///     ]
/// }
/// ```
///
/// Generates `KILLED` + `is_enabled()`/`set_killed()`/`kill_switch()`
/// (enabled unless killed), `Counters`/`CountersSnapshot`/`COUNTERS`,
/// one `OrigSlot` static per hook (named as written — use UPPER_SNAKE),
/// `HOOK_SPECS`/`HOOK_COUNT`, and `install_all`, which delegates
/// duplicate/zero-target rejection and reporting to
/// [`hook::install_hooks`](crate::hook::install_hooks). Every hook entry
/// needs all of: name literal, `@ target`, `=> detour_fn`, `ORIG: FnTy`,
/// `prologue: <bytes>`, `rip_rel: <bool>`; empty `prologue` is `b""`.
#[macro_export]
macro_rules! fixes {
    (
        counters: $($counter:ident),* $(,)? ;
        hooks: [ $( $hname:literal @ $target:expr => $detour:ident, $orig:ident : $fn_ty:ty, prologue: $prologue:expr, rip_rel: $rip_rel:expr ),* $(,)? ]
    ) => {
        /// Kill switch for this fix: hooks check `is_enabled()` first.
        pub static KILLED: ::std::sync::atomic::AtomicBool =
            ::std::sync::atomic::AtomicBool::new(false);

        /// The kill-switch flag itself.
        pub fn kill_switch() -> &'static ::std::sync::atomic::AtomicBool {
            &KILLED
        }

        /// Whether this fix is enabled (`true` unless killed).
        pub fn is_enabled() -> bool {
            !KILLED.load(::std::sync::atomic::Ordering::Relaxed)
        }

        /// Enables or kills this fix at runtime.
        pub fn set_killed(killed: bool) {
            KILLED.store(killed, ::std::sync::atomic::Ordering::Relaxed);
        }

        $crate::counters!(Counters, CountersSnapshot, $($counter),*);

        /// This fix's counters.
        pub static COUNTERS: Counters = Counters::new();

        $(
            pub static $orig: $crate::call::OrigSlot<$fn_ty> = $crate::call::OrigSlot::new();
        )*

        /// Every hook this fix installs, in declaration order.
        pub static HOOK_SPECS: &[$crate::hook::HookSpec] = &[
            $(
                $crate::hook::HookSpec {
                    name: $hname,
                    target: $target,
                    prologue: $prologue,
                    rip_rel: $rip_rel,
                }
            ),*
        ];

        /// Number of hooks this fix installs.
        pub const HOOK_COUNT: usize = HOOK_SPECS.len();

        /// Installs every hook through `backend`; duplicate and zero
        /// targets are skipped and counted, backend errors counted as
        /// failed (see `hook::install_hooks`).
        pub fn install_all<B: $crate::hook::HookBackend>(
            backend: &B,
        ) -> $crate::hook::HookInstallReport {
            let detours: &[usize] = &[$($crate::call::fn_addr($detour as $fn_ty)),*];
            let slots: &[&::std::sync::atomic::AtomicUsize] = &[$($orig.slot()),*];
            $crate::hook::install_hooks(backend, HOOK_SPECS, detours, slots)
        }
    };
}

/// Alias for [`fixes!`] with the registry-oriented name.
#[macro_export]
macro_rules! fix_registry {
    ($($t:tt)*) => {
        $crate::fixes! { $($t)* }
    };
}

#[cfg(test)]
mod tests {
    use crate::hook::{HookBackend, HookInstallReport};
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    counters!(TestCounters, TestCountersSnapshot, hits, misses);

    #[test]
    fn counters_increment_snapshot_reset() {
        let counters = TestCounters::new();
        counters.inc_hits();
        counters.inc_hits();
        counters.add_misses(5);
        assert_eq!(counters.get_hits(), 2);
        assert_eq!(counters.get_misses(), 5);
        let snap = counters.snapshot();
        assert_eq!(snap.hits, 2);
        assert_eq!(snap.misses, 5);
        counters.reset();
        assert_eq!(counters.snapshot(), TestCountersSnapshot::default());
    }

    type DetourFn = unsafe extern "system" fn(*mut u8) -> i32;

    unsafe extern "system" fn detour_a(_: *mut u8) -> i32 {
        1
    }
    unsafe extern "system" fn detour_b(_: *mut u8) -> i32 {
        2
    }
    unsafe extern "system" fn detour_dup(_: *mut u8) -> i32 {
        3
    }
    unsafe extern "system" fn detour_zero(_: *mut u8) -> i32 {
        4
    }

    const TA: usize = 0x1_0000_0000;
    const TB: usize = 0x1_0000_1000;

    #[derive(Default)]
    struct MockBackend {
        attached: Mutex<Vec<usize>>,
        fail_target: usize,
    }

    impl MockBackend {
        fn new(fail_target: usize) -> Self {
            Self {
                attached: Mutex::new(Vec::new()),
                fail_target,
            }
        }
        fn targets(&self) -> Vec<usize> {
            self.attached.lock().unwrap().clone()
        }
    }

    impl HookBackend for MockBackend {
        type Error = String;

        unsafe fn attach(
            &self,
            spec: &crate::hook::HookSpec,
            _detour: usize,
            orig_slot: &AtomicUsize,
        ) -> Result<(), String> {
            if spec.target == self.fail_target {
                return Err("mock refusal".to_string());
            }
            orig_slot.store(spec.target + 0x10, std::sync::atomic::Ordering::Relaxed);
            self.attached.lock().unwrap().push(spec.target);
            Ok(())
        }
    }

    mod sample_fix {
        use super::{TA, TB, detour_a, detour_b, detour_dup, detour_zero};

        crate::fixes! {
            counters: hits, misses;
            hooks: [
                "detour_a" @ TA => detour_a, ORIG_A: unsafe extern "system" fn(*mut u8) -> i32, prologue: b"\x48\x89", rip_rel: false,
                "detour_b" @ TB => detour_b, ORIG_B: unsafe extern "system" fn(*mut u8) -> i32, prologue: b"", rip_rel: true,
                "detour_dup" @ TA => detour_dup, ORIG_DUP: unsafe extern "system" fn(*mut u8) -> i32, prologue: b"", rip_rel: false,
                "detour_zero" @ 0usize => detour_zero, ORIG_ZERO: unsafe extern "system" fn(*mut u8) -> i32, prologue: b"", rip_rel: false,
            ]
        }
    }

    #[test]
    fn fixes_installs_and_rejects_duplicate_and_zero() {
        assert_eq!(sample_fix::HOOK_COUNT, 4);
        assert_eq!(sample_fix::HOOK_SPECS[0].name, "detour_a");
        assert_eq!(sample_fix::HOOK_SPECS[1].prologue, b"");
        assert!(sample_fix::HOOK_SPECS[1].rip_rel);
        assert!(sample_fix::is_enabled());
        sample_fix::set_killed(true);
        assert!(!sample_fix::is_enabled());
        assert!(sample_fix::kill_switch().load(std::sync::atomic::Ordering::Relaxed));
        sample_fix::set_killed(false);
        assert!(sample_fix::is_enabled());

        sample_fix::COUNTERS.inc_hits();
        sample_fix::COUNTERS.add_misses(3);
        assert_eq!(sample_fix::COUNTERS.snapshot().hits, 1);
        assert_eq!(sample_fix::COUNTERS.snapshot().misses, 3);

        let backend = MockBackend::default();
        let report: HookInstallReport = sample_fix::install_all(&backend);
        assert_eq!(report.installed, 2);
        assert_eq!(report.skipped, 2, "duplicate + zero target");
        assert_eq!(report.failed, 0);
        assert_eq!(backend.targets(), vec![TA, TB]);
        assert_eq!(sample_fix::ORIG_A.addr(), TA + 0x10);
        assert_eq!(sample_fix::ORIG_DUP.addr(), 0);
        assert_eq!(sample_fix::ORIG_ZERO.addr(), 0);
    }

    #[test]
    fn fixes_reports_backend_failures() {
        let backend = MockBackend::new(TB);
        let report = sample_fix::install_all(&backend);
        assert_eq!(report.installed, 1);
        assert_eq!(report.failed, 1);
        assert_eq!(report.skipped, 2);
        assert_eq!(backend.targets(), vec![TA]);
        // Detour fn type is usable through the generated orig slot type.
        let _: Option<DetourFn> = sample_fix::ORIG_A.load().map(|_| detour_a as DetourFn);
    }
}

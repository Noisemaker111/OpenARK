//! Hook installation over a game-supplied backend.
//!
//! The toolkit owns the spec, duplicate-target detection, and install
//! reporting; each game supplies a [`HookBackend`] (inline jmp/trampoline
//! here, engine hot-swap there) that does the actual byte patching and
//! stores the original address into the slot it is handed.

use std::fmt;
use std::sync::atomic::AtomicUsize;

/// One hook to install: where, what the target prologue looks like, and
/// whether its first instructions are RIP-relative.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookSpec {
    /// Human-readable hook name (diagnostics and tracing).
    pub name: &'static str,
    /// Absolute target address in the game process.
    pub target: usize,
    /// Expected/stolen prologue bytes (`b""` when unknown).
    pub prologue: &'static [u8],
    /// Whether the stolen prologue contains RIP-relative operands that
    /// the backend must relocate.
    pub rip_rel: bool,
}

impl HookSpec {
    /// Builds a spec; see the field docs for each argument.
    pub const fn new(name: &'static str, target: usize, prologue: &'static [u8], rip_rel: bool) -> Self {
        Self {
            name,
            target,
            prologue,
            rip_rel,
        }
    }
}

/// A game-specific hook installer (trampoline builder, hot-swap engine…).
pub trait HookBackend {
    /// Backend-specific error, shown in diagnostics.
    type Error: fmt::Display;

    /// Installs one hook: patch `spec.target` to jump to `detour` and
    /// store the original-function address into `orig_slot` for calls
    /// through to the unhooked implementation.
    ///
    /// # Safety
    /// `spec.target` and `detour` must be executable addresses in this
    /// process, and `orig_slot` must outlive the hook (no code may call
    /// through it after the slot is gone).
    unsafe fn attach(&self, spec: &HookSpec, detour: usize, orig_slot: &AtomicUsize) -> Result<(), Self::Error>;
}

/// Outcome counts for a batch install.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HookInstallReport {
    /// Hooks successfully attached.
    pub installed: usize,
    /// Hooks deliberately not attached (duplicate/zero target).
    pub skipped: usize,
    /// Hooks whose backend returned an error.
    pub failed: usize,
}

impl HookInstallReport {
    /// Total hooks considered (`installed + skipped + failed`).
    #[inline]
    pub fn total(self) -> usize {
        self.installed + self.skipped + self.failed
    }

    /// Whether every considered hook attached (`failed == 0`).
    #[inline]
    pub fn is_clean(self) -> bool {
        self.failed == 0
    }

    /// Folds `other`'s counts into this report.
    pub fn merge(&mut self, other: Self) {
        self.installed += other.installed;
        self.skipped += other.skipped;
        self.failed += other.failed;
    }
}

/// Installs `specs` in order through `backend`.
///
/// Fail-closed rules, applied before any backend call for that entry:
/// a zero target is skipped, and a target already seen in this batch is
/// skipped (double-hooking one address would corrupt the first hook's
/// trampoline). Mismatched slice lengths fail the whole batch (every
/// spec counted failed) without touching the backend. Backend errors
/// count as failed and installation continues with the next hook.
pub fn install_hooks<B: HookBackend>(
    backend: &B,
    specs: &[HookSpec],
    detours: &[usize],
    slots: &[&AtomicUsize],
) -> HookInstallReport {
    let mut report = HookInstallReport::default();
    if specs.len() != detours.len() || specs.len() != slots.len() {
        report.failed = specs.len();
        return report;
    }
    let mut seen: Vec<usize> = Vec::with_capacity(specs.len());
    for (spec, (detour, slot)) in specs.iter().zip(detours.iter().zip(slots.iter())) {
        if spec.target == 0 || seen.contains(&spec.target) {
            report.skipped += 1;
            continue;
        }
        seen.push(spec.target);
        // SAFETY: the backend owns target/detour validation under the
        // HookBackend contract; this batch layer guarantees only the
        // duplicate/zero rules documented above.
        match unsafe { backend.attach(spec, *detour, slot) } {
            Ok(()) => report.installed += 1,
            Err(_) => report.failed += 1,
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call::OrigSlot;
    use std::sync::Mutex;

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

        unsafe fn attach(&self, spec: &HookSpec, detour: usize, orig_slot: &AtomicUsize) -> Result<(), String> {
            let _ = detour;
            if spec.target == self.fail_target {
                return Err(format!("refusing {}", spec.name));
            }
            orig_slot.store(spec.target + 0x10, std::sync::atomic::Ordering::Relaxed);
            self.attached.lock().unwrap().push(spec.target);
            Ok(())
        }
    }

    const T1: usize = 0x1_0000_0000;
    const T2: usize = 0x1_0000_1000;

    fn spec(name: &'static str, target: usize) -> HookSpec {
        HookSpec::new(name, target, b"", false)
    }

    #[test]
    fn installs_all_and_wires_orig_slots() {
        static ORIG_A: OrigSlot<usize> = OrigSlot::new();
        static ORIG_B: OrigSlot<usize> = OrigSlot::new();
        let backend = MockBackend::default();
        let specs = [spec("a", T1), spec("b", T2)];
        let report = install_hooks(&backend, &specs, &[0xAA, 0xBB], &[ORIG_A.slot(), ORIG_B.slot()]);
        assert_eq!(
            report,
            HookInstallReport {
                installed: 2,
                skipped: 0,
                failed: 0
            }
        );
        assert!(report.is_clean());
        assert_eq!(report.total(), 2);
        assert_eq!(backend.targets(), vec![T1, T2]);
        assert_eq!(ORIG_A.addr(), T1 + 0x10);
        assert_eq!(ORIG_B.addr(), T2 + 0x10);
    }

    #[test]
    fn duplicate_and_zero_targets_are_skipped() {
        static ORIG_A: OrigSlot<usize> = OrigSlot::new();
        static ORIG_B: OrigSlot<usize> = OrigSlot::new();
        static ORIG_C: OrigSlot<usize> = OrigSlot::new();
        let backend = MockBackend::default();
        let specs = [spec("a", T1), spec("dup", T1), spec("zero", 0)];
        let report = install_hooks(
            &backend,
            &specs,
            &[1, 2, 3],
            &[ORIG_A.slot(), ORIG_B.slot(), ORIG_C.slot()],
        );
        assert_eq!(report.installed, 1);
        assert_eq!(report.skipped, 2);
        assert_eq!(report.failed, 0);
        assert_eq!(backend.targets(), vec![T1]);
        assert_eq!(ORIG_B.addr(), 0, "duplicate must not reach backend");
    }

    #[test]
    fn backend_errors_count_failed_and_continue() {
        static ORIG_A: OrigSlot<usize> = OrigSlot::new();
        static ORIG_B: OrigSlot<usize> = OrigSlot::new();
        let backend = MockBackend::new(T1);
        let specs = [spec("a", T1), spec("b", T2)];
        let report = install_hooks(&backend, &specs, &[1, 2], &[ORIG_A.slot(), ORIG_B.slot()]);
        assert_eq!(report.failed, 1);
        assert_eq!(report.installed, 1);
        assert!(!report.is_clean());
        assert_eq!(backend.targets(), vec![T2]);
    }

    #[test]
    fn mismatched_lengths_fail_closed() {
        let backend = MockBackend::default();
        let specs = [spec("a", T1)];
        let report = install_hooks(&backend, &specs, &[1, 2], &[&AtomicUsize::new(0)]);
        assert_eq!(report.failed, 1);
        assert_eq!(report.installed, 0);
        assert!(backend.targets().is_empty());
    }

    #[test]
    fn report_merge_sums_counts() {
        let mut report = HookInstallReport {
            installed: 1,
            skipped: 2,
            failed: 0,
        };
        report.merge(HookInstallReport {
            installed: 3,
            skipped: 0,
            failed: 1,
        });
        assert_eq!(report.total(), 7);
        assert_eq!(report.installed, 4);
        assert_eq!(report.failed, 1);
    }
}

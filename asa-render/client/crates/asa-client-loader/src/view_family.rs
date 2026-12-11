//! Stable BeginRenderingViewFamily observer & Phase 2E cutover skip-renderer lease across payload reloads.

use std::ffi::c_void;
use std::sync::RwLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::win32::{PAGE_READWRITE, VirtualProtect};

type BeginViewFamily = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void);
type PerFrameCleanup = unsafe extern "system" fn(*mut c_void);
type Observer = unsafe extern "system" fn(*mut c_void);
/// Returns `1` when Phase 2E cutover handled the frame and UE5's 3D pass must be skipped via
/// `FRendererModule::PerFrameCleanupIfSkipRenderer(this)`, or `0` to run stock UE5 3D.
type CutoverDecide = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> u8;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static SKIP_CLEANUP: AtomicUsize = AtomicUsize::new(0);
static OBSERVER: RwLock<Option<Observer>> = RwLock::new(None);
static CUTOVER: RwLock<Option<CutoverDecide>> = RwLock::new(None);

unsafe extern "system" fn begin_view_family(
    this: *mut c_void,
    canvas: *mut c_void,
    family: *mut c_void,
) {
    if let Ok(cutover) = CUTOVER.read() {
        if let Some(decide) = *cutover {
            let skip = unsafe { decide(this, canvas, family) };
            if skip == 2 {
                return;
            }
            if skip == 1 {
                let cleanup_addr = SKIP_CLEANUP.load(Ordering::Acquire);
                if cleanup_addr != 0 {
                    let cleanup: PerFrameCleanup = unsafe { std::mem::transmute(cleanup_addr) };
                    unsafe { cleanup(this) };
                    return;
                }
            }
        }
    }
    if let Ok(observer) = OBSERVER.read() {
        if let Some(observe) = *observer {
            unsafe { observe(family) };
        }
    }
    let original: BeginViewFamily =
        unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    unsafe { original(this, canvas, family) };
}

fn ensure_trampoline_installed(slot: *const AtomicUsize, expected: usize) -> bool {
    if slot.is_null() || !slot.is_aligned() || expected == 0 {
        return false;
    }
    let slot_atomic = unsafe { &*slot };
    let trampoline = begin_view_family as *const () as usize;
    let current = slot_atomic.load(Ordering::Acquire);
    let original = ORIGINAL.load(Ordering::Acquire);
    if current == trampoline && original == expected {
        return true;
    }
    if current != expected || original != 0 {
        return false;
    }
    let mut old = 0;
    if unsafe { VirtualProtect(slot.cast(), size_of::<usize>(), PAGE_READWRITE, &mut old) } == 0 {
        return false;
    }
    ORIGINAL.store(expected, Ordering::Release);
    let changed = slot_atomic
        .compare_exchange(expected, trampoline, Ordering::AcqRel, Ordering::Acquire)
        .is_ok();
    let mut ignored = 0;
    unsafe { VirtualProtect(slot.cast(), size_of::<usize>(), old, &mut ignored) };
    if !changed {
        ORIGINAL.store(0, Ordering::Release);
        return false;
    }
    true
}

/// Registration takes the write lease, so clearing a callback joins its last invocation
/// before the payload or renderer host is released. The loader trampoline lives for the process.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asa_client_set_view_family_observer(
    slot: *const AtomicUsize,
    expected: usize,
    observe: Option<Observer>,
) -> i32 {
    let Ok(mut observer) = OBSERVER.write() else {
        return -1;
    };
    if observe.is_none() {
        *observer = None;
        return 0;
    }
    if !ensure_trampoline_installed(slot, expected) {
        return -1;
    }
    *observer = observe;
    0
}

/// Registers (or clears) the Phase 2E cutover skip-renderer callback & verified
/// `FRendererModule::PerFrameCleanupIfSkipRenderer` address under the write lease.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asa_client_set_view_family_cutover(
    slot: *const AtomicUsize,
    expected: usize,
    skip_cleanup: usize,
    decide: Option<CutoverDecide>,
) -> i32 {
    let Ok(mut cutover) = CUTOVER.write() else {
        return -1;
    };
    if decide.is_none() {
        *cutover = None;
        return 0;
    }
    if skip_cleanup == 0 || !ensure_trampoline_installed(slot, expected) {
        return -1;
    }
    SKIP_CLEANUP.store(skip_cleanup, Ordering::Release);
    *cutover = decide;
    0
}

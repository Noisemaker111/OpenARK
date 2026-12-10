//! Stable BeginRenderingViewFamily observer with a callback lease across payload reloads.

use std::ffi::c_void;
use std::sync::RwLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::win32::{PAGE_READWRITE, VirtualProtect};

type BeginViewFamily = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void);
type Observer = unsafe extern "system" fn(*mut c_void);

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static OBSERVER: RwLock<Option<Observer>> = RwLock::new(None);

unsafe extern "system" fn begin_view_family(
    this: *mut c_void,
    canvas: *mut c_void,
    family: *mut c_void,
) {
    if let Ok(observer) = OBSERVER.read() {
        if let Some(observe) = *observer {
            unsafe { observe(family) };
        }
    }
    let original: BeginViewFamily =
        unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    unsafe { original(this, canvas, family) };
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
    if slot.is_null() || !slot.is_aligned() || expected == 0 {
        return -1;
    }
    let slot_atomic = unsafe { &*slot };
    let trampoline = begin_view_family as *const () as usize;
    let current = slot_atomic.load(Ordering::Acquire);
    let original = ORIGINAL.load(Ordering::Acquire);
    if current == trampoline && original == expected {
        *observer = observe;
        return 0;
    }
    if current != expected || original != 0 {
        return -1;
    }
    let mut old = 0;
    if unsafe { VirtualProtect(slot.cast(), size_of::<usize>(), PAGE_READWRITE, &mut old) } == 0 {
        return -1;
    }
    ORIGINAL.store(expected, Ordering::Release);
    let changed = slot_atomic
        .compare_exchange(expected, trampoline, Ordering::AcqRel, Ordering::Acquire)
        .is_ok();
    let mut ignored = 0;
    unsafe { VirtualProtect(slot.cast(), size_of::<usize>(), old, &mut ignored) };
    if !changed {
        ORIGINAL.store(0, Ordering::Release);
        return -1;
    }
    *observer = observe;
    0
}

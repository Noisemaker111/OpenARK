//! Zero-assert leaf replacements for FWeakObjectPtr::IsValid and Get.
use super::*;

// Verified exact FUObjectItem layout from 02361a0a/02361a1e:
// +0x00: Object (*mut u8), +0x08: SerialNumber (i32), stride = `shl rcx, 4` = 16 bytes.
#[repr(C)]
pub(super) struct FUObjectItem16 {
    pub(super) object: *mut u8,     // +0x00
    pub(super) serial_number: i32,  // +0x08
    pub(super) _pad: i32,           // +0x0C
}
const _: () = assert!(core::mem::size_of::<FUObjectItem16>() == 16);

#[inline]
pub(super) unsafe fn weak_ptr_lookup_item(
    guobj_base: usize,
    weak_ptr: *const i32,
) -> Option<*const FUObjectItem16> {
    if weak_ptr.is_null() || guobj_base == 0 {
        return None;
    }
    let serial = unsafe { *weak_ptr.add(1) };
    if serial == 0 {
        return None;
    }
    let idx = unsafe { *weak_ptr };
    if idx < 0 {
        return None;
    }
    // GUObjectArray (+0x00): +0x10 Objects (**FUObjectItem16), +0x24 NumElements (i32), +0x2C NumChunks (i32)
    let num_elements = unsafe { *((guobj_base + 0x24) as *const i32) };
    if idx >= num_elements {
        return None;
    }
    let chunk_idx = (idx >> 16) as usize;
    let num_chunks = unsafe { *((guobj_base + 0x2C) as *const i32) };
    if (chunk_idx as i32) >= num_chunks {
        return None;
    }
    let objects = unsafe { *((guobj_base + 0x10) as *const *const *const FUObjectItem16) };
    if objects.is_null() {
        return None;
    }
    let chunk = unsafe { *objects.add(chunk_idx) };
    if chunk.is_null() {
        return None;
    }
    let item = unsafe { chunk.add((idx & 0xFFFF) as usize) };
    if unsafe { (*item).serial_number } != serial {
        return None;
    }
    Some(item)
}

#[inline]
pub(super) unsafe fn weak_ptr_is_valid_impl(
    guobj_base: usize,
    weak_ptr: *const i32,
    even_if_pending_kill: u8,
    threadsafe_test: u8,
) -> u8 {
    let Some(item) = (unsafe { weak_ptr_lookup_item(guobj_base, weak_ptr) }) else {
        return 0;
    };
    if threadsafe_test != 0 {
        return 1;
    }
    let obj = unsafe { (*item).object };
    if obj.is_null() {
        return 1;
    }
    let flags = unsafe { *(obj.add(0x08) as *const u32) };
    let reject_mask = if even_if_pending_kill != 0 { 0x100u32 } else { 0x4100u32 };
    u8::from((flags & reject_mask) == 0)
}

#[inline]
pub(super) unsafe fn weak_ptr_get_impl(guobj_base: usize, weak_ptr: *const i32) -> *mut u8 {
    let Some(item) = (unsafe { weak_ptr_lookup_item(guobj_base, weak_ptr) }) else {
        return core::ptr::null_mut();
    };
    let obj = unsafe { (*item).object };
    if obj.is_null() {
        return core::ptr::null_mut();
    }
    let flags = unsafe { *(obj.add(0x08) as *const u32) };
    if (flags & 0x4100u32) != 0 {
        return core::ptr::null_mut();
    }
    obj
}

pub(super) unsafe extern "system" fn fast_weak_ptr_is_valid(
    weak_ptr: *const i32,
    even_if_pending_kill: u8,
    threadsafe_test: u8,
) -> u8 {
    let base = GUOBJECT_ARRAY_ADDR.load(Ordering::Relaxed);
    unsafe { weak_ptr_is_valid_impl(base, weak_ptr, even_if_pending_kill, threadsafe_test) }
}

pub(super) unsafe extern "system" fn fast_weak_ptr_get(weak_ptr: *const i32) -> *mut u8 {
    let base = GUOBJECT_ARRAY_ADDR.load(Ordering::Relaxed);
    unsafe { weak_ptr_get_impl(base, weak_ptr) }
}

// ---------------------------------------------------------------------------
// 18. Direct-mapped O(1) `UObjectBaseUtility::GetInterfaceAddress` cache
// `FSlateElementBatcher::AddTextElement` (1.4-2.4% GT self) calls `GetInterfaceAddress`
// TWICE PER CHARACTER of every HUD text string on every frame. The byte offset from any

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weak_ptr_leaf_matches_ue4_flags_and_serial_rules() {
        // Synthetic FUObjectArray with 1 chunk of 4 items.
        #[repr(C)]
        struct FakeUObject {
            _vt: usize,
            flags: u32,
            _pad: u32,
        }
        let mut obj_alive = FakeUObject { _vt: 0, flags: 0, _pad: 0 };
        let mut obj_pending = FakeUObject { _vt: 0, flags: 0x4000, _pad: 0 };
        let mut obj_unreach = FakeUObject { _vt: 0, flags: 0x100, _pad: 0 };

        let chunk = [
            FUObjectItem16 { object: &mut obj_alive as *mut FakeUObject as *mut u8, serial_number: 77, _pad: 0 },
            FUObjectItem16 { object: &mut obj_pending as *mut FakeUObject as *mut u8, serial_number: 88, _pad: 0 },
            FUObjectItem16 { object: &mut obj_unreach as *mut FakeUObject as *mut u8, serial_number: 99, _pad: 0 },
            FUObjectItem16 { object: core::ptr::null_mut(), serial_number: 55, _pad: 0 },
        ];
        let chunks = [chunk.as_ptr()];
        let mut guobj = [0u64; 8];
        let guobj_ptr = guobj.as_mut_ptr() as *mut u8;
        unsafe {
            *(guobj_ptr.add(0x10) as *mut usize) = chunks.as_ptr() as usize;
            *(guobj_ptr.add(0x24) as *mut i32) = 4;
            *(guobj_ptr.add(0x2C) as *mut i32) = 1;
        }
        let base = guobj_ptr as usize;

        unsafe {
            // Alive object: valid + Get returns ptr.
            let wp_alive = [0i32, 77];
            assert_eq!(weak_ptr_is_valid_impl(base, wp_alive.as_ptr(), 0, 0), 1);
            assert_eq!(weak_ptr_get_impl(base, wp_alive.as_ptr()), &mut obj_alive as *mut FakeUObject as *mut u8);
            // Wrong serial: invalid + Get returns null.
            let wp_stale = [0i32, 78];
            assert_eq!(weak_ptr_is_valid_impl(base, wp_stale.as_ptr(), 0, 0), 0);
            assert!(weak_ptr_get_impl(base, wp_stale.as_ptr()).is_null());
            // PendingKill (0x4000): invalid normally, valid with even_if_pending_kill=1 or threadsafe=1.
            let wp_pending = [1i32, 88];
            assert_eq!(weak_ptr_is_valid_impl(base, wp_pending.as_ptr(), 0, 0), 0);
            assert_eq!(weak_ptr_is_valid_impl(base, wp_pending.as_ptr(), 1, 0), 1);
            assert_eq!(weak_ptr_is_valid_impl(base, wp_pending.as_ptr(), 0, 1), 1);
            assert!(weak_ptr_get_impl(base, wp_pending.as_ptr()).is_null());
            // Unreachable (0x100): invalid even with even_if_pending_kill=1, valid only with threadsafe=1.
            let wp_unreach = [2i32, 99];
            assert_eq!(weak_ptr_is_valid_impl(base, wp_unreach.as_ptr(), 1, 0), 0);
            assert_eq!(weak_ptr_is_valid_impl(base, wp_unreach.as_ptr(), 0, 1), 1);
            // Out of bounds / zero serial: invalid.
            assert_eq!(weak_ptr_is_valid_impl(base, [4i32, 77].as_ptr(), 0, 0), 0);
            assert_eq!(weak_ptr_is_valid_impl(base, [-1i32, 77].as_ptr(), 0, 0), 0);
            assert_eq!(weak_ptr_is_valid_impl(base, [0i32, 0].as_ptr(), 0, 0), 0);
        }
    }

}

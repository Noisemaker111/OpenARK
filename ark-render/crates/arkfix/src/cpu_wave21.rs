//! Wave 21 active-CPU wins (`BIT_WAVE21_OPT = 1 << 42`):
//! - Reverse-scan `UWorld::RemoveActor(AActor*, bool)` (`0x2980d30`): eliminates O(45k-90k)
//!   forward linear DRAM scans of `Level->Actors` and `World->NetworkActors` on every actor
//!   destroy (AIControllers on dino stasis, projectiles, dropped bags, harvested actors).
use crate::{BIT_WAVE21_OPT, active_gt_fast};
use ark_server_abi::offsets::{
    ACTOR_FLAGS_78, ACTOR_FLAGS_8A, ACTOR_GET_LEVEL, GUNDO_PTR, LEVEL_ACTORS, TARRAY_REMOVE_AT_SWAP,
    WORLD_NETWORK_ACTORS,
};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) static WORLD_REMOVE_ACTOR_ORIG: AtomicUsize = AtomicUsize::new(0);

/// Reverse 4-wide unrolled pointer search in a `TArray<AActor*>` slice. Newly spawned actors
/// (`AIController`s, projectiles, temporary actors) are appended to the tail, so reverse search
/// finds them in <5 ns instead of streaming 360-720 KB of `Level->Actors` from index 0.
#[inline]
pub fn find_ptr_reverse(slice: &[usize], needle: usize) -> Option<usize> {
    let mut i = slice.len();
    while i >= 4 {
        let p = unsafe { slice.as_ptr().add(i - 4) };
        let a3 = unsafe { *p.add(3) };
        if a3 == needle {
            return Some(i - 1);
        }
        let a2 = unsafe { *p.add(2) };
        if a2 == needle {
            return Some(i - 2);
        }
        let a1 = unsafe { *p.add(1) };
        if a1 == needle {
            return Some(i - 3);
        }
        let a0 = unsafe { *p };
        if a0 == needle {
            return Some(i - 4);
        }
        i -= 4;
    }
    while i > 0 {
        i -= 1;
        if slice[i] == needle {
            return Some(i);
        }
    }
    None
}

/// Pure check matching `UWorld::RemoveActor` (`0x2980e68..0x2980e7d`) for whether an actor
/// can be present in `World->NetworkActors` (`(actor[0x8a] & 0x80) == 0 && (actor[0x78] & 0x80) == 0`).
#[inline]
pub fn actor_in_network_list_eligible(flags_78: u8, flags_8a: u8) -> bool {
    (flags_8a & 0x80) == 0 && (flags_78 & 0x80) == 0
}

/// Hook for `UWorld::RemoveActor(AActor* Actor, bool bShouldModifyLevel)` (`0x2980d30`).
/// Exact semantics when `GUndo == 0` (always true on dedicated servers); falls back to original
/// if `GUndo != 0` or `BIT_WAVE21_OPT` is disabled.
pub(crate) extern "C" fn fast_world_remove_actor(world: usize, actor: usize, b_should_modify: u8) {
    let original: extern "C" fn(usize, usize, u8) =
        unsafe { std::mem::transmute(WORLD_REMOVE_ACTOR_ORIG.load(Ordering::Relaxed)) };
    if !active_gt_fast(BIT_WAVE21_OPT) || world < 0x10000 || actor < 0x10000 {
        crate::cpu_wave23::note_actor_removed(actor);
        original(world, actor, b_should_modify);
        return;
    }
    crate::cpu_wave23::note_actor_removed(actor);
    unsafe {
        if *(GUNDO_PTR as *const usize) != 0 {
            original(world, actor, b_should_modify);
            return;
        }
        let get_level: extern "C" fn(usize) -> usize = std::mem::transmute(ACTOR_GET_LEVEL);
        let level = get_level(actor);
        if level >= 0x10000 {
            let num = *((level + LEVEL_ACTORS + 8) as *const i32);
            let data = *((level + LEVEL_ACTORS) as *const *mut usize);
            if num > 0 && !data.is_null() {
                let slice = std::slice::from_raw_parts(data, num as usize);
                if let Some(idx) = find_ptr_reverse(slice, actor) {
                    *data.add(idx) = 0;
                }
            }
        }
        let f78 = *((actor + ACTOR_FLAGS_78) as *const u8);
        let f8a = *((actor + ACTOR_FLAGS_8A) as *const u8);
        if actor_in_network_list_eligible(f78, f8a) {
            let net_num = *((world + WORLD_NETWORK_ACTORS + 8) as *const i32);
            let net_data = *((world + WORLD_NETWORK_ACTORS) as *const *const usize);
            if net_num > 0 && !net_data.is_null() {
                let slice = std::slice::from_raw_parts(net_data, net_num as usize);
                if let Some(idx) = find_ptr_reverse(slice, actor) {
                    let remove_at_swap: extern "C" fn(usize, i32, i32, u8) = std::mem::transmute(TARRAY_REMOVE_AT_SWAP);
                    remove_at_swap(world + WORLD_NETWORK_ACTORS, idx as i32, 1, 1);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_ptr_reverse_matches_all_positions_and_absent() {
        let mut arr: Vec<usize> = (1..=103).map(|i| i * 0x100).collect();
        // Tail element (newly spawned AIController case)
        assert_eq!(find_ptr_reverse(&arr, 103 * 0x100), Some(102));
        // Head element
        assert_eq!(find_ptr_reverse(&arr, 0x100), Some(0));
        // Middle elements across all mod-4 lanes
        for idx in [1usize, 2, 3, 4, 50, 51, 52, 53, 99, 100, 101] {
            assert_eq!(find_ptr_reverse(&arr, (idx + 1) * 0x100), Some(idx));
        }
        // Absent element
        assert_eq!(find_ptr_reverse(&arr, 0xdead_beef), None);
        // Empty & tiny arrays
        assert_eq!(find_ptr_reverse(&[], 0x100), None);
        assert_eq!(find_ptr_reverse(&[0x42], 0x42), Some(0));
        assert_eq!(find_ptr_reverse(&[0x42], 0x43), None);
        // Duplicate prefers last occurrence (consistent with tail-appended actors)
        arr[10] = 0x9999;
        arr[90] = 0x9999;
        assert_eq!(find_ptr_reverse(&arr, 0x9999), Some(90));
    }

    #[test]
    fn network_actor_eligibility_matches_engine_bit_tests() {
        assert!(actor_in_network_list_eligible(0x00, 0x00));
        assert!(actor_in_network_list_eligible(0x7f, 0x7f));
        assert!(!actor_in_network_list_eligible(0x80, 0x00));
        assert!(!actor_in_network_list_eligible(0x00, 0x80));
        assert!(!actor_in_network_list_eligible(0xff, 0xff));
    }
}

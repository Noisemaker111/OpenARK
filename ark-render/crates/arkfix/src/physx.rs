//! PhysX scene tuning: skips empty PST_Async ticks and sets dynamic AABB rebuildHint=100.
use crate::{BIT_SKIP_EMPTY_ASYNC_PHYSX, active_gt_fast, tick_exec::release_graph_event};
use ark_server_abi::offsets::{
    GPHYSX_SCENE_MAP_DATA, GPHYSX_SCENE_MAP_HASH_SIZE, GPHYSX_SCENE_MAP_INLINE_HASH, GPHYSX_SCENE_MAP_SEC_HASH,
};
use std::sync::atomic::{AtomicUsize, Ordering};

const PX_SCENE_GET_NB_ACTORS_ADDR: usize = 0x3ade7c0;

pub(crate) static PHYS_START_ASYNC_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PX_CREATE_SCENE_ORIG: AtomicUsize = AtomicUsize::new(0);

#[inline]
pub(crate) unsafe fn lookup_px_scene(scene_idx: u32) -> usize {
    let hash_size = unsafe { *(GPHYSX_SCENE_MAP_HASH_SIZE as *const i32) };
    if hash_size <= 0 {
        return 0;
    }
    let bucket = (scene_idx & (hash_size as u32 - 1)) as usize;
    let sec = unsafe { *(GPHYSX_SCENE_MAP_SEC_HASH as *const *const i32) };
    let hash_arr = if sec.is_null() { GPHYSX_SCENE_MAP_INLINE_HASH as *const i32 } else { sec };
    let mut idx = unsafe { *hash_arr.add(bucket) };
    if idx < 0 {
        return 0;
    }
    let pairs = unsafe { *(GPHYSX_SCENE_MAP_DATA as *const *const u8) };
    if pairs.is_null() {
        return 0;
    }
    let mut steps = 0usize;
    while idx >= 0 && steps < 64 {
        let entry = unsafe { pairs.add((idx as usize) * 24) };
        let key = unsafe { *(entry as *const u32) };
        if key == scene_idx {
            return unsafe { *(entry.add(8) as *const usize) };
        }
        idx = unsafe { *(entry.add(16) as *const i32) };
        steps += 1;
    }
    0
}

/// Skips `FPhysScene::StartAsync` (0x2c76c20) when `PST_Async` has 0 actors and clears
/// `PhysicsSceneCompletion[1]` (+0x78) so `EndAsyncPhysics` returns immediately.
pub(crate) extern "C" fn phys_scene_start_async(phys_scene: usize) {
    let original: extern "C" fn(usize) = unsafe { std::mem::transmute(PHYS_START_ASYNC_ORIG.load(Ordering::Relaxed)) };
    if active_gt_fast(BIT_SKIP_EMPTY_ASYNC_PHYSX) && phys_scene != 0 {
        unsafe {
            // bSceneRunning[1] (+0x2d) must be 0 so we never skip while a prior step is in flight.
            if *((phys_scene + 0x2d) as *const u8) == 0 {
                let scene_idx = *((phys_scene + 0x24) as *const u32);
                let px_scene = lookup_px_scene(scene_idx);
                if px_scene != 0 {
                    let get_nb_actors: extern "C" fn(usize, *const u16) -> u32 =
                        std::mem::transmute(PX_SCENE_GET_NB_ACTORS_ADDR);
                    let all_types: u16 = 0x1f;
                    if get_nb_actors(px_scene, &all_types) == 0 {
                        let ev_ptr = (phys_scene + 0x78) as *mut usize;
                        let ev = *ev_ptr;
                        if ev != 0 {
                            *ev_ptr = 0;
                            release_graph_event(ev);
                        }
                        return;
                    }
                }
            }
        }
    }
    original(phys_scene);
}

/// Raises PhysX `dynamicTreeRebuildRateHint` from 25 to 100 (eSAP kept; perf A/B showed
/// eSAP's incremental updates beat eMBP when <1% of static bodies move per tick).
pub(crate) extern "C" fn px_create_scene(physics: usize, desc: *mut u8) -> usize {
    let original: extern "C" fn(usize, *mut u8) -> usize =
        unsafe { std::mem::transmute(PX_CREATE_SCENE_ORIG.load(Ordering::Relaxed)) };
    if !desc.is_null() {
        unsafe {
            let rebuild_ptr = desc.add(0xa8) as *mut u32;
            if *rebuild_ptr == 25 {
                *rebuild_ptr = 100;
            }
        }
    }
    original(physics, desc)
}

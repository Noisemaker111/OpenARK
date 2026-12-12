//! Hardware-level zero-allocation proof using a counting `#[global_allocator]`.
//!
//! Verifies that steady-state hot loops in all 4 subsystems perform **literally 0 heap allocations**
//! (0 `malloc`/`VirtualAlloc` calls, 0 bytes allocated) per frame/tick.

use ark_subsystems::anim::{evaluate_batch_serial, AnimInstance, BlendMode, SkeletonDef, SoaPose, VisibilityLod};
use ark_subsystems::arena::{FrameArena, SlabPool};
use ark_subsystems::math::{Aabb, FastRng, Frustum, Quat, Ray, Transform, Vec3};
use ark_subsystems::net_interp::{InterpConfig, NetEntityDelta, NetInterpolator, SnapshotRing};
use ark_subsystems::spatial::SpatialBvh;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

struct CountingAlloc;

static ALLOC_CALLS: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(new_size, Ordering::Relaxed);
        System.realloc(ptr, layout, new_size)
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

#[inline]
fn reset_alloc_counters() {
    ALLOC_CALLS.store(0, Ordering::SeqCst);
    ALLOC_BYTES.store(0, Ordering::SeqCst);
}

#[inline]
fn read_alloc_counters() -> (usize, usize) {
    (ALLOC_CALLS.load(Ordering::SeqCst), ALLOC_BYTES.load(Ordering::SeqCst))
}

/// Runs all steady-state zero-alloc proofs sequentially in a single test so the global
/// allocator counters cannot be perturbed by concurrent test threads.
#[test]
fn prove_zero_heap_allocations_across_all_4_subsystems() {
    // ------------------------------------------------------------------
    // 1) NetInterpolator: 500 entities @ 120 Hz -> 0 allocs per tick & ingest
    // ------------------------------------------------------------------
    const ENTITIES: usize = 500;
    let ring = SnapshotRing::<NetEntityDelta, 4096>::new();
    let mut interp = NetInterpolator::new(ENTITIES, InterpConfig::default());
    for snap in 0..4u32 {
        let t = snap as f64 / 30.0;
        for e in 0..ENTITIES as u32 {
            assert!(ring.try_push(NetEntityDelta::full(
                e,
                snap,
                t,
                Vec3::new(e as f32 + t as f32 * 100.0, 0.0, 0.0),
                Vec3::new(100.0, 0.0, 0.0),
                Quat::IDENTITY,
            )));
        }
        interp.ingest_ring(&ring, t + 0.005);
    }

    reset_alloc_counters();
    for frame in 0..240u32 {
        let render_t = 0.08 + frame as f64 * (1.0 / 120.0);
        if frame % 4 == 0 {
            let seq = 4 + frame / 4;
            let st = seq as f64 / 30.0;
            for e in 0..ENTITIES as u32 {
                let _ = ring.try_push(NetEntityDelta::full(
                    e,
                    seq,
                    st,
                    Vec3::new(e as f32 + st as f32 * 100.0, 0.0, 0.0),
                    Vec3::new(100.0, 0.0, 0.0),
                    Quat::IDENTITY,
                ));
            }
            interp.ingest_ring(&ring, render_t);
        }
        let out = interp.tick(render_t);
        assert!(out[0].active);
    }
    let (calls, bytes) = read_alloc_counters();
    assert_eq!(
        (calls, bytes),
        (0, 0),
        "NetInterpolator allocated during steady 120Hz ticks!"
    );

    // ------------------------------------------------------------------
    // 2) FrameArena & SlabPool: steady-state alloc/reset/insert/get/remove -> 0 OS allocs
    // ------------------------------------------------------------------
    let mut arena = FrameArena::new(2 * 1024 * 1024);
    let mut slab = SlabPool::<[u64; 4]>::with_capacity(1_024);
    let mut live_handles = Vec::with_capacity(512);
    for i in 0..512u64 {
        live_handles.push(slab.try_insert_no_alloc([i, i + 1, i + 2, i + 3]).unwrap());
    }

    reset_alloc_counters();
    for f in 0..200u64 {
        arena.reset();
        for k in 0..200u64 {
            let slice = arena.alloc_slice(8, f + k).unwrap();
            assert_eq!(slice[0], f + k);
        }
        let idx = (f as usize) % 512;
        let old = live_handles[idx];
        let v = slab.remove(old).unwrap();
        assert_eq!(slab.get(old), None);
        live_handles[idx] = slab.try_insert_no_alloc([v[0] + 1, v[1], v[2], v[3]]).unwrap();
        assert!(slab.get(live_handles[idx]).is_some());
    }
    let (calls, bytes) = read_alloc_counters();
    assert_eq!(
        (calls, bytes),
        (0, 0),
        "FrameArena/SlabPool triggered OS heap allocation!"
    );

    // ------------------------------------------------------------------
    // 3) Skeletal Anim: steady-state frame evaluation -> 0 allocs
    // ------------------------------------------------------------------
    let skel = SkeletonDef::dino_hierarchy(60);
    let mut rng = FastRng::new(0x00A1_0000);
    let mut instances = Vec::with_capacity(64);
    for id in 0..64u32 {
        let pa: Vec<Transform> = (0..60)
            .map(|_| Transform {
                translation: Vec3::new(1.0, 2.0, 3.0),
                rotation: rng.unit_quat(),
                scale: Vec3::ONE,
            })
            .collect();
        let pb: Vec<Transform> = (0..60)
            .map(|_| Transform {
                translation: Vec3::new(2.0, 1.0, 4.0),
                rotation: rng.unit_quat(),
                scale: Vec3::ONE,
            })
            .collect();
        instances.push(AnimInstance::new(
            id,
            60,
            SoaPose::from_transforms(&pa),
            SoaPose::from_transforms(&pb),
            BlendMode::Nlerp,
            VisibilityLod::Full,
        ));
    }

    reset_alloc_counters();
    for f in 0..30u64 {
        let stats = evaluate_batch_serial(&skel, &mut instances, f, 1.0 / 60.0);
        assert_eq!(stats.evaluated_bones, 64 * 60);
    }
    let (calls, bytes) = read_alloc_counters();
    assert_eq!(
        (calls, bytes),
        (0, 0),
        "Anim evaluation allocated during steady frames!"
    );

    // ------------------------------------------------------------------
    // 4) SpatialBvh: frustum, raycast, sphere, incremental batch moves -> 0 allocs
    // ------------------------------------------------------------------
    let mut aabbs = Vec::with_capacity(2_000);
    for _ in 0..2_000 {
        let c = Vec3::new(
            rng.range_f32(-5000.0, 5000.0),
            rng.range_f32(-5000.0, 5000.0),
            rng.range_f32(-5000.0, 5000.0),
        );
        aabbs.push(Aabb::from_center_extents(c, Vec3::new(50.0, 50.0, 50.0)));
    }
    let mut bvh = SpatialBvh::build(&aabbs, 40.0);
    let mut out_buf = Vec::with_capacity(2_000);
    let mut moves = Vec::with_capacity(128);
    for i in 0..128u32 {
        let b = aabbs[i as usize];
        moves.push((
            i,
            Aabb::new(
                b.min.add(Vec3::new(60.0, -30.0, 45.0)),
                b.max.add(Vec3::new(60.0, -30.0, 45.0)),
            ),
        ));
    }
    let frustum = Frustum::from_camera(
        Vec3::ZERO,
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 1.0),
        70.0f32.to_radians(),
        16.0 / 9.0,
        10.0,
        8000.0,
    );
    let ray = Ray::new(Vec3::ZERO, Vec3::new(0.5, 0.5, 0.707).normalize(), 10_000.0);

    reset_alloc_counters();
    bvh.batch_update_actors(&moves);
    bvh.query_frustum(&frustum, &mut out_buf);
    let _ = bvh.raycast_closest(&ray);
    bvh.query_sphere(Vec3::ZERO, 1500.0, &mut out_buf);
    let (calls, bytes) = read_alloc_counters();
    assert_eq!(
        (calls, bytes),
        (0, 0),
        "SpatialBvh allocated during steady queries/updates!"
    );
}

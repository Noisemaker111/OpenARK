//! Hardware-level zero-allocation proof for `RendererHost::prepare_frame_cpu` using a
//! counting `#[global_allocator]`.
//!
//! Runs in its own test binary (no GPU driver threads) so the global allocator counters prove
//! with 100% determinism that the ENTIRE CPU prep loop (`Extract -> AVX2 Cull & 3D BVH ->
//! AVX2 60-Bone Hierarchy & [!CanSee] Wake -> Zero-Copy ScenePacketAbi`) executes with
//! **literally 0 heap allocations (`0` calls, `0` bytes)** across steady-state frames!

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use ark_renderer_host::synthetic::SyntheticArkWorld;
use ark_renderer_host::{EngineFlavor, HostConfig, RendererHost};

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
    (
        ALLOC_CALLS.load(Ordering::SeqCst),
        ALLOC_BYTES.load(Ordering::SeqCst),
    )
}

#[test]
fn cpu_prep_loop_has_zero_heap_allocations_25k_static_12k_bones() {
    let mut cfg = HostConfig::default();
    cfg.enable_gpu = false; // Isolate pure CPU prep loop from OS/GPU driver threads
    let mut host = RendererHost::new(cfg).expect("host init failed");

    let mut world = SyntheticArkWorld::generate_island_cave_space(1920, 1080, EngineFlavor::AsaUe58);
    assert_eq!(world.static_instances.len(), 25_000);
    assert_eq!(world.skeletal_instances.len(), 200);
    assert_eq!(world.lights.len(), 32);

    // Build full-3D Island + 4-deck Cave + Zero-G Space BVH once at level load
    host.build_spatial_bvh(&world.bvh_aabbs, 2.5);

    // Warm-up frame (populates initial visibility/wake state)
    {
        let sub = world.as_submission(1.0 / 200.0, Some(0.5), true);
        let pkt = host.prepare_frame_cpu(&sub).expect("warm-up frame failed");
        assert!(pkt.instance_count > 100);
        assert!(pkt.skeletal_count >= 8);
        assert_eq!(pkt.light_count, 32);
    }

    // 1) Steady-state 30-frame zero-allocation proof on Island/Cave/Space scene (live clock + LOD cadence)
    reset_alloc_counters();
    let mut sum_extract = 0.0;
    let mut sum_cull = 0.0;
    let mut sum_bones = 0.0;
    let mut sum_pack = 0.0;
    let mut sum_total = 0.0;
    const STEADY_FRAMES: usize = 30;
    for _ in 0..STEADY_FRAMES {
        let sub = world.as_submission(1.0 / 200.0, None, false);
        let pkt = host
            .prepare_frame_cpu(&sub)
            .expect("steady-state prepare_frame_cpu failed");
        assert!(!pkt.header.is_null());
        assert!(pkt.instance_count > 100);
        assert_eq!(pkt.light_count, 32);
        let t = host.telemetry();
        sum_extract += t.extract_us;
        sum_cull += t.avx2_cull_and_bvh_us;
        sum_bones += t.avx2_bones_us;
        sum_pack += t.packet_build_us;
        sum_total += t.cpu_prep_total_us;
    }
    let (calls, bytes) = read_alloc_counters();
    assert_eq!(
        (calls, bytes),
        (0, 0),
        "steady-state CPU prep loop allocated {calls} times ({bytes} bytes)!"
    );

    // 2) 0-frame instant wake proof (move 20 hidden dinos into frustum -> 0 allocs!)
    let woken = world.wake_hidden_dinos_into_view(20);
    assert_eq!(woken, 20);
    reset_alloc_counters();
    {
        let sub = world.as_submission(1.0 / 200.0, Some(1.5), false);
        let _ = host.prepare_frame_cpu(&sub).expect("wake frame failed");
    }
    let (wake_calls, wake_bytes) = read_alloc_counters();
    assert_eq!(
        (wake_calls, wake_bytes),
        (0, 0),
        "0-frame wake CPU prep allocated!"
    );
    let t_wake = host.telemetry();
    assert_eq!(
        t_wake.woke_instant_skeletal, 20,
        "expected exactly 20 hidden dinos to wake immediately on frame 0"
    );
    let woken_bones = host.dino_world_bones(140).expect("missing woken dino bones");
    assert_eq!(woken_bones.len(), 60);
    assert!(
        woken_bones[0].rows[1][3].abs() > 1e-4,
        "woken dino root bone must have immediate animated translation (no T-pose frame)"
    );

    // 3) Full 100%-visible 200 x 60 = 12,000-bone AVX2+FMA stress proof (still 0 allocs!)
    world.place_all_dinos_in_frustum();
    // First frame wakes all remaining hidden dinos; second frame measures steady 12k bones
    {
        let sub = world.as_submission(1.0 / 200.0, Some(2.0), false);
        let _ = host.prepare_frame_cpu(&sub).expect("all-visible wake failed");
    }
    reset_alloc_counters();
    let mut full_12k_bones_us = f64::INFINITY;
    for f in 0..10 {
        let sub = world.as_submission(1.0 / 200.0, Some(2.5 + f as f32 * 0.02), false);
        let _ = host.prepare_frame_cpu(&sub).expect("12k-bone frame failed");
        let t = host.telemetry();
        if t.evaluated_bones == 12_000 {
            full_12k_bones_us = full_12k_bones_us.min(t.avx2_bones_us);
        }
    }
    let (full_calls, full_bytes) = read_alloc_counters();
    assert_eq!(
        (full_calls, full_bytes),
        (0, 0),
        "100%-visible 12,000-bone AVX2 prep allocated!"
    );
    assert!(
        full_12k_bones_us.is_finite(),
        "expected at least one frame evaluating all 12,000 bones"
    );

    let n = STEADY_FRAMES as f64;
    eprintln!(
        "[ZERO-ALLOC CPU PROOF] 0 calls / 0 bytes across 41 frames | avg: extract={:.1} us | avx2_cull+bvh={:.1} us | avx2_bones(gated)={:.1} us | avx2_bones(12k_full_min)={:.1} us | packet_build={:.1} us | cpu_prep_total={:.1} us",
        sum_extract / n,
        sum_cull / n,
        sum_bones / n,
        full_12k_bones_us,
        sum_pack / n,
        sum_total / n,
    );

    host.shutdown();
}

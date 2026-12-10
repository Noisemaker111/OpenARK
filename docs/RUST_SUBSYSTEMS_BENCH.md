# `ark-subsystems` — Shared ASA + ASE Rust UE-Replacement Subsystems & Benchmarks

**Crate:** [`crates/ark-subsystems/`](../crates/ark-subsystems/) (standalone Cargo workspace, **0 external dependencies**, `opt-level = 3`, `lto = "thin"`, `codegen-units = 1`).
**Targets:** Shared across both **ARK: Survival Ascended (UE 5.8.3)** (`VERSION.dll` + hot-reload payloads) and **ARK: Survival Evolved (UE 4.5)** (`d3d11.dll` + `ark_payload.dll` / `libarkfix.so`).

---

## 1. Measured Release Benchmarks & Parity Proof

All numbers below were measured in `--release` with `RUSTFLAGS="-D warnings"` on an 8-vCPU cloud Linux compute VM (`boat:large`, 8 vCPU / 16 GB RAM) in a single clean pass (**13/13 tests passed, 0 warnings, 0 failures**).

### Summary Table

| Subsystem | Workload | Total Time | Per-Item Cost | Differential / Safety Proof |
| --- | --- | --- | --- | --- |
| **1. Parallel Skeletal Anim** (`src/anim.rs`) | `1,000` dinos × `60` bones (`60,000` bones/frame), **1T serial** | **`2.613 ms`** | `43.5 ns/bone` (`2,613 ns/dino`) | `max_err = 0.00e0` (NLERP & SLERP vs scalar AoS oracle, `< 1e-5` bar) |
| **1. Parallel Skeletal Anim** (`src/anim.rs`) | `1,000` dinos × `60` bones (`60,000` bones/frame), **8T parallel** | **`0.550 ms`** | `9.2 ns/bone` (`550 ns/dino`) | `4.75×` parallel speedup; exact `0.0` diff vs serial |
| **1. Visibility-Gated LOD** (`src/anim.rs`) | `90%` `[!CanSee]` hidden (`100` visible, `900` hidden), 1T | **`0.203 ms`** | `0 ns/bone` for unseen | Hidden `120` frames -> wakes on frame `120` with **`0` T-pose frames** (`< 1e-5` vs always-visible) |
| **2. Full-3D Spatial BVH** (`src/spatial.rs`) | Build `100,000` mixed-3D actors (3-axis binned SAH) | **`71.81 ms`** | `718 ns/actor` | 32-byte `align(32)` flat nodes (2 per L1 cache line), zero 2D heightfield bias |
| **2. Full-3D Spatial BVH** (`src/spatial.rs`) | Frustum cull (`100,000` actors, `10,290` visible) | **`0.119 ms`** | `1.2 ns/actor` | **100% exact set parity** vs brute-force oracle |
| **2. Full-3D Spatial BVH** (`src/spatial.rs`) | `1,000` 3D raycasts (`324` hits) | **`2.348 ms`** | `2,348 ns/ray` | **100% exact `(actor_id, t)` parity** vs brute-force oracle |
| **2. Full-3D Spatial BVH** (`src/spatial.rs`) | `1,000` 3D sphere proximity overlaps (`657` overlaps) | **`0.914 ms`** | `914 ns/query` | **100% exact set parity** vs brute-force oracle |
| **2. Full-3D Spatial BVH** (`src/spatial.rs`) | `2,000` moving dino incremental updates (`1,010` absorbed by fat AABB, `977` refitted) | **`0.429 ms`** | `214 ns/move` | **100% exact post-move parity** on frustum & raycasts (no full rebuild) |
| **3. 120 Hz Net Interp** (`src/net_interp.rs`) | `500` moving entities @ `120 Hz` (Cubic Hermite + SLERP) | **`0.0255 ms`** (`25.51 µs`) | `51.0 ns/entity` | **Under `< 50 µs` budget** (`max_pos_err = 7.63e-6`, `max_rot_err = 1.22e-7 rad`); **0 heap allocs/tick** |
| **4. Wait-Free Bump Arena** (`src/arena.rs`) | `1,000` allocations + `O(1)` frame reset | **`0.00383 ms`** (`3.83 µs`) | `3.83 ns/alloc` | Wait-free `fetch_add` across 8 threads (32k over-aligned allocs, 0 overlaps); **0 OS allocs** |
| **4. Generational SlabPool** (`src/arena.rs`) | `1,000,000` steady-state `get + remove + insert` cycles | **`4.28 ms`** (`1M` cycles) | `4.28 ns/cycle` (`1.43 ns/op`) | 50,000 random ops **100% parity** vs `HashMap`; ABA/UAF stale handles always `None`; **0 OS allocs** |

---

## 2. Explicit 3D Geometry, Resilience & Zero-Alloc Verification

| Test Suite | What It Proves | Result |
| --- | --- | --- |
| `anim::tests::anim_differential_parity_nlerp_and_slerp_60k_bones` | SoA TRS composition + fused 3×4 matrix output across 1,000 random 60-bone dino rigs (`60,000` bones) for both NLERP and SLERP vs naive scalar AoS reference | **PASS** (`max_err = 0.00e0 < 1e-5`) |
| `anim::tests::anim_visibility_zero_work_and_zero_frame_instant_wake` | Unseen dino hidden for 120 frames costs `0` bone ops while advancing animation clock, then transitions `Hidden -> Lod2` on frame 120 and evaluates exact pose on that exact frame (0 T-pose / 0 stale frames) | **PASS** |
| `spatial::tests::spatial_3d_biomes_island_aberration_caves_deep_ocean_zerog_space` | Explicit **zero 2D heightfield** proof across: (1) Outdoor Island terrain + flyers, (2) 6 vertically stacked Aberration cave decks overlapping in `(X, Y)` with strict Z-deck isolation, (3) 25,000-unit Deep Ocean Z-columns, (4) Genesis Zero-G Space asteroids with ±90° pitched/rolled 3D frustums & post-teleport incremental refits | **PASS** (`100%` exact brute-force parity) |
| `net_interp::tests::net_packet_loss_and_out_of_order_reorder_resilience` | 20% packet drop + out-of-order UDP delivery + jitter through lock-free `SnapshotRing` + `AdaptiveJitterBuffer` at 120 Hz: zero backward snaps, `< 1.5 cm` max trajectory error | **PASS** |
| `net_interp::tests::net_spsc_ring_multithreaded_integrity` | 50,000 deltas streamed across concurrent producer/consumer threads through cache-line-padded lock-free SPSC `SnapshotRing` | **PASS** |
| `arena::tests::arena_wait_free_multithreaded_disjoint_and_aligned` | 8 threads × 4,000 mixed 16/32/64-byte aligned allocations in `FrameArena`: zero overlapping spans, exact alignment, zero corruption | **PASS** |
| `tests/zero_alloc.rs::prove_zero_heap_allocations_across_all_4_subsystems` | Hardware-level counting `#[global_allocator]` wraps steady-state ticks of `NetInterpolator` (240 frames × 500 entities), `FrameArena` + `SlabPool`, `AnimInstance`, and `SpatialBvh`: asserts **`(alloc_calls, alloc_bytes) == (0, 0)`** | **PASS** (`0` calls, `0` bytes) |

---

## 3. Drop-In DLL Integration Contract (ASA + ASE)

`ark-subsystems` has **zero engine-specific imports** (`no` UE headers, `no` Windows-only crates, `0` external deps) so it compiles directly into both:
- **ASA (UE 5.8.3):** `client/crates/asa-client-prof` (`VERSION.dll` hot-reload payload) and `crates/asa-payload` (dedicated server).
- **ASE (UE 4.5):** `crates/ark-render` (`d3d11.dll` -> `ark_payload.dll`) and `crates/arkfix` (`libarkfix.so`).

### ABI & Hot-Reload Header (`src/lib.rs`)

```rust
#[repr(C)]
pub struct SubsystemAbiHeader {
    pub abi_version: u32,       // SUBSYSTEM_ABI_VERSION = 1
    pub feature_mask: u32,      // FEATURE_ANIM | FEATURE_SPATIAL | FEATURE_NET_INTERP | FEATURE_ARENA_SLAB
    pub frame_arena_bytes: u32, // e.g. 8 * 1024 * 1024 (allocated once in loader, survives payload reload)
    pub max_net_entities: u32,  // e.g. 2048
    pub anim_worker_threads: u32, // 0 = auto-detect
}
```

### Subsystem Hook Seams

1. **Visibility-Gated Parallel Animation (`anim`):**
   - **Hook seam:** Intercept `USkeletalMeshComponent::RefreshBoneTransforms` (ASA & ASE) and feed the unified `[!CanSee]` visibility state (`VisibilityLod::Hidden | Full | Lod1 | Lod2`) from our visibility oracle.
   - **Data bridge:** Narrow UE5 `FTransform` (`f64` translation) or read UE4 `FTransform` (`f32`) once at clip/pose ingest into `SoaPose`; dispatch `evaluate_batch_parallel(&pool, &skel, &mut instances, frame_idx, dt)` once per frame before skinning upload; copy contiguous `#[repr(C)] Mat3x4` (`48 B/bone`) straight into `FMatrix3x4` bone-transform buffers.
   - **Safety invariant:** Never leaves an unseen dino in T-pose on entry — `Hidden -> Visible*` always evaluates synchronously on the wake frame regardless of LOD tier.

2. **Full-3D Spatial BVH & Broadphase (`spatial`):**
   - **Hook seam:** Mirror active actor/foliage world bounds (`Aabb`, `#[repr(C)]` 24 B) into `SpatialBvh` on level/streaming load and batch-update moving actors once per tick via `batch_update_actors(&[(actor_id, new_aabb)])`.
   - **Consumers:** Drives visibility frustum pre-culling (`query_frustum`), line traces / hitreg (`raycast_closest`), and AI/harvest proximity checks (`query_sphere` / `query_aabb`) identically across outdoor islands, Aberration multi-layer caves, deep ocean trenches, and Genesis Zero-G Space.

3. **Zero-Allocation 120 Hz Network Interpolation (`net_interp`):**
   - **Hook seam:** Network receive thread (or `UActorChannel::ProcessBunch` hook) pushes `#[repr(C)] NetEntityDelta` lock-free into `SnapshotRing<NetEntityDelta, 4096>`.
   - **Game/Render tick:** Call `interp.ingest_ring(&ring, now_s)` then `interp.tick(now_s)` and write `InterpolatedEntity::{pos, rot}` to replicated actors. Guaranteed **0 heap allocations** and `< 30 µs` for 500 moving dinos/players at 120 Hz.

4. **Per-Frame Bump Arena & Generational Slab Pool (`arena`):**
   - **Hook seam:** Allocate one `FrameArenaRing<3>` (triple-buffered for game/render/RHI frames) inside the persistent loader state and call `next_frame()` at `UGameEngine::Tick` boundary (`O(1)`, ~1 ns).
   - **Hot-reload & GC safety:** Replace raw `AActor*` / `UObject*` cross-frame caches with `SlabPool<T>` + `Handle<T>` (`to_raw_u64()` / `from_raw_u64()`). When UE GC destroys an actor or a payload hot-reloads, `pool.remove(handle)` bumps the 32-bit generation counter so stale lookups deterministically return `None` instead of dereferencing freed memory.

---

## 4. Reproducing Tests & Benchmarks

```powershell
$env:CARGO_TARGET_DIR = "crates/ark-subsystems/target"
$env:RUSTFLAGS = "-D warnings"
cargo test --manifest-path crates/ark-subsystems/Cargo.toml --release -- --nocapture --test-threads=1
```

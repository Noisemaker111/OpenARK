# `ark-simd` — Explicit AVX2+FMA Kernels & `$speed` Physical Floor Benchmark

Standalone zero-dependency crate (`crates/ark-simd`) providing **4 C-ABI-callable `AVX2 + FMA` (`std::arch::x86_64`) kernels** with runtime CPUID dispatch (`is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")`) and safe scalar fallback for shared ASA + ASE client and dedicated-server subsystems (`ark-vk-renderer`, `ark-subsystems`, `asa-payload`, `arkfix`).

## 1. Target Hardware Profiles & Measured Bandwidth Ceilings

| Host | Microarchitecture | SIMD / FMA Units (1 Core) | Cache Hierarchy | Peak DRAM BW (Published) |
|---|---|---|---|---|
| **Local PC (measured)** | AMD Ryzen 9 3900X (Zen 2, 12C/24T, ~4.2–4.5 GHz boost) | 2× 256-bit FMA/cycle (`32 SP FLOPs/cycle`, ~134.4 GFLOP/s @ 4.2 GHz) | 32 KB L1D, 512 KB L2/core, 16 MB L3/CCX (64 MB total) | 51.2 GB/s (2× DDR4-3200) |
| **Dedicated Server VPS (`147.135.6.166`)** | Intel Xeon E3-1270 v6 (Kaby Lake, 4C/8T, ~4.0–4.2 GHz boost) | 2× 256-bit FMA/cycle (`32 SP FLOPs/cycle`, ~128.0 GFLOP/s @ 4.0 GHz) | 32 KB L1D, 256 KB L2/core, 8 MB shared L3 | 38.4 GB/s (2× DDR4-2400) |

Measured single-core AVX2 streaming read ceilings on the local Ryzen 9 3900X (`ark-simd-bench`, 4-accumulator unrolled `_mm256_add_ps`):

- **L2 (256 KB):** `132.7 GB/s`
- **L3 (2.4 MB — matches 100k frustum & ray-AABB working sets):** `95.5 GB/s`
- **L3-edge (9.0 MB — matches 60k bone working set):** `94.5 GB/s`
- **DRAM (64 MB — exceeds 16 MB CCX L3):** `19.0 GB/s` single-core (51.2 GB/s aggregate dual-channel peak)

---

## 2. `$speed` Physical Floor Table (Release Mode, `opt-level = 3`, `lto = "thin"`)

Reproduce at any time with:

```powershell
$env:CARGO_TARGET_DIR = "crates/ark-simd/target"
cargo test --manifest-path crates/ark-simd/Cargo.toml --release -- --nocapture
cargo run --manifest-path crates/ark-simd/Cargo.toml --release --bin ark-simd-bench
```

| Kernel | Workload (Bytes Touched) | Scalar (µs) | AVX2+FMA (µs) | Speedup | Physical Floor (µs) | Gap × | Achieved BW | Extra Metric / Parity |
|---|---|---:|---:|---:|---:|---:|---:|---|
| **1. Frustum Cull SoA** (`frustum.rs`) | 100,000 AABBs (`2.41 MB`: 6×400 KB read + 12.5 KB `u64` bitmask write) | `506.22` | **`82.65`** | **`6.12×`** | `53.57` (FMA floor) / `25.27` (L3 BW) / `47.12` (51.2 GB/s DRAM) | **`1.54×`** | `29.2 GB/s` | `0.83 ns/inst` · 100% bit-exact mask (`26,902` vis) |
| **2. Relevancy Sweep Any** (`relevancy.rs`) | 50,000 dinos × 64 players (`3.20M` pairs, `0.63 MB`) | `3,126.97` | **`335.75`** | **`9.31×`** | `238.10` (2-port FMA/add floor @ 4.2 GHz) | **`1.41×`** | `1.9 GB/s` (compute-bound) | **`9.53 B pairs/s`** · 100% exact `u32` list (`7,496` active), branchless `vpermd` |
| **3a. Bones Mat3×4 Flat** (`bones.rs`) | 60,000 bones (`8.64 MB`: read parent + read local + write world) | `591.60` | **`82.64`** | **`7.16×`** | `91.42` (9 MB L3 read probe) / `32.14` (FMA floor) / `168.75` (51.2 GB/s DRAM) | **`0.90×`** (L3 R+W saturated) | **`104.5 GB/s`** | `max_abs_err = 5.72e-6 < 1e-5` |
| **3b. Bones Hierarchy** (`bones.rs`) | 1,000 dinos × 60 bones (`8.64 MB`, bone-major SoA with L2 parent reuse) | `548.52` | **`82.07`** | **`6.68×`** | `91.42` (9 MB L3 read probe) | **`0.90×`** | **`105.3 GB/s`** | `max_abs_err = 1.91e-5` across 60-bone depth |
| **4. Ray vs 8-AABB Batch** (`ray_aabb.rs`) | 100,000 AABBs (`12,500` `Aabb8Soa` packets, `2.41 MB`) | `1,441.41` | **`36.19`** | **`39.83×`** | `25.27` (L3 BW) / `47.12` (51.2 GB/s DRAM) | **`1.43×`** | **`66.7 GB/s`** | **`2,763.3 M tests/s`** (scalar `69.4 M/s`) · **100% bit-exact** mask + `t_enter` |

### Xeon E3-1270 v6 (`147.135.6.166`) Floor Notes
- **Kernels 1, 2, and 4** (`2.41 MB`, `0.63 MB`, `2.41 MB`) all fit completely inside the Xeon E3-1270 v6's **8 MB shared L3 cache** and execute at the same 2× 256-bit FMA/cycle rate (~4.0 GHz -> within ~5% of the local timings above).
- **Kernel 3** (`8.64 MB` flat) slightly exceeds 8 MB L3 on the Xeon (DRAM-limited at `38.4 GB/s` peak -> `~225 µs` cold DRAM floor), while `bones_eval_hierarchy_soa` processes `1,000 dinos × 48 B = 48 KB` per bone slice so the parent slice remains **100% L2-resident** (`256 KB` L2) on the Xeon.

---

## 3. `$speed` Assumptions & Microarchitectural Experiment Ledger

### Laws vs Choices
| Assumption | Classification | Implication |
|---|---|---|
| 6-plane branchless AABB culling needs 36 FMAs / 8 AABBs | **Law (for unsorted instances)** | Floor = `18 cycles / 8 AABBs = 53.57 µs` @ 4.2 GHz; only spatial chunk/BVH ordering (skipping whole 64-instance blocks) can beat 53.6 µs. |
| `50k × 64` pairwise distance² needs 3.2M evaluations | **Choice (flat sweep)** | Flat AVX2 hits `335 µs` (`9.53 B pairs/s`, 1.41× of silicon floor); coarse cell/grid pre-filtering in `ark-subsystems` shrinks `N` further by skipping distant cells. |
| 60k 3×4 bone multiply touches `8.64 MB` (`parent + local + world`) | **Law (for full 60k evaluation)** | Already saturating L2/L3 bandwidth at `104.5–105.3 GB/s` (`82 µs`); `[!CanSee] -> Zero Work` visibility gating removes off-screen dinos before calling `bones.rs`. |
| NaN-safe ray-AABB requires handling `0.0 * inf = NaN` and x86 `vminps`/`vmaxps` NaN swallowing | **Law (IEEE-754)** | Hoisting `inv_dir.is_infinite()` and `inv_dir == 0.0` once per ray + per-axis `_CMP_LE_OQ` validity mask gives **0 extra branches** in the hot batch loop and **100% bit-exact** parity (including `-0.0` vs `+0.0`). |

### Tuning Experiments Kept / Reverted
| Kernel | Experiment | Measured Before -> After | Outcome |
|---|---|---|---|
| `frustum.rs` | Synthesize `-|n| = n | -0.0` via `vorps` to drop 18 plane loads | `84.8 µs` -> `89.1 µs` | **Reverted** (`18 vorps` competed on ALU ports & raised register pressure) |
| `frustum.rs` | Plane-major tiling over 64-AABB L1 tiles | `84.8 µs` -> `98.4 µs` | **Reverted** (6× re-reading 6 separate 400 KB streams thrashed L1 prefetchers) |
| `frustum.rs` | Direct `vbroadcastss` from 168 B `FrustumPlanes6` | `84.8 µs` -> `123.0 µs` | **Reverted** (`vbroadcastss` cannot micro-fuse into `vfmadd231ps` on Zen 2) |
| `frustum.rs` | Single 32-byte aligned `PlanesVec` struct (`[rsp + const]` micro-fused `vfmadd231ps`) | `84.8 µs` -> **`82.65 µs`** (`6.12×`, `1.54×` floor) | **Kept** |
| `relevancy.rs` | 2×8 dino register blocking (amortize 1 player broadcast across 16 dinos + branchless `vpermd` LUT compaction) | `393.9 µs` -> **`335.75 µs`** (`9.31×`, `9.53 B pairs/s`) | **Kept** |
| `bones.rs` | Exact 16-YMM allocation (12 `local` + 3 `parent` row + 1 renamed acc, zero spills) | `591.6 µs` -> **`82.64 µs`** (`7.16×`, `104.5 GB/s`) | **Kept** |
| `ray_aabb.rs` | Ray-level sign-swapped slab offsets + 4-way min/max tree + `_CMP_LE_OQ` NaN guard + `vmaxps(t_near, t_enter)` sign-bit parity | `1,441.4 µs` -> **`36.19 µs`** (`39.83×`, `2.76 B/s`) | **Kept** |

---

## 4. Integration Hooks (Rust & C-ABI)

All C-ABI symbols are exported with `#[no_mangle] pub unsafe extern "C"` and perform automatic runtime CPUID dispatch (`ark_simd_has_avx2_fma() -> u32`).

### A. `ark-vk-renderer` (`crates/ark-vk-renderer/src/culler.rs`)
- `ark_simd::frustum::FrustumPlanes6` is **field-for-field layout-identical** to `ark_vk_renderer::culler::FrustumPlanes` (`nx, ny, nz, d, ax, ay, az: [f32; 6]`).
- Replace the per-instance `intersects_aabb_ce` loop over `MeshInstance` bounds with a single SoA call (`0.083 ms` for `100,000` instances):
  ```rust
  extern "C" {
      fn ark_simd_frustum_cull_soa(
          planes: *const FrustumPlanes6,
          cx: *const f32, cy: *const f32, cz: *const f32,
          ex: *const f32, ey: *const f32, ez: *const f32,
          count: usize,
          out_masks: *mut u64,
      ) -> usize;
  }
  ```
- Downstream `DrawIndexedIndirectCommand` emission iterates only set bits (`while word != 0 { let bit = word.trailing_zeros(); ... word &= word - 1; }`), turning 85%+ culled scenes into pure bit-scan compaction.

### B. `ark-subsystems` (`crates/ark-subsystems/src/spatial.rs` & `src/anim.rs`)
- **BVH / Broadphase Raycasts (`spatial.rs`):** Pack 8-child BVH8 / leaf AABBs into 192-byte `Aabb8Soa` (`#[repr(C, align(32))]`) and call `ark_simd_ray_vs_aabb8_hits` to obtain BOTH the 8-bit hit mask and exact `t_enter[8]` for front-to-back traversal:
  ```rust
  extern "C" {
      fn ark_simd_ray_vs_aabb8(ray: *const Ray, boxes: *const Aabb8Soa) -> u8;
      fn ark_simd_ray_vs_aabb8_hits(ray: *const Ray, boxes: *const Aabb8Soa, out_t_enter: *mut [f32; 8]) -> u8;
      fn ark_simd_ray_vs_aabb8_batch(ray: *const Ray, packets: *const Aabb8Soa, count: usize, out_masks: *mut u8) -> usize;
  }
  ```
- **Skeletal FK Evaluation (`anim.rs`):** After converting `SoaPose` TRS into 12-channel row-major `BoneMatricesSoa` (matching `ark_subsystems::math::Mat3x4` row layout), evaluate visible dinos in one zero-gather pass (`0.082 ms` for `1,000 dinos × 60 bones`):
  ```rust
  extern "C" {
      fn ark_simd_bones_mul_mat3x4_soa(
          parent: *const SoaMat3x4Ptrs,
          local: *const SoaMat3x4Ptrs,
          world: *const SoaMat3x4MutPtrs,
          count: usize,
      );
  }
  ```
  (Or call `ark_simd::bones::bones_eval_hierarchy_soa(&skeleton.parents, &local, &mut world, visible_dinos)` directly in Rust.)

### C. `asa-payload` (`crates/asa-payload/src/visibility.rs`) & `arkfix` (`../ark-render/crates/arkfix/src/stasis.rs`, `unstasis.rs`)
- **Server Relevancy / Unstasis Gating (`[!CanSee] -> Zero Work`):** Maintain 32-byte aligned SoA dino coordinates `(x, y, z)` and invoke `ark_simd_relevancy_sweep_any` once per tick (`0.336 ms` for `50,000 dinos × 64 players`!) to emit the exact compact `u32` list of dinos relevant to any connected player, or `ark_simd_relevancy_sweep_per_player` for per-connection `UNetDriver::ServerReplicateActors` lists:
  ```rust
  extern "C" {
      fn ark_simd_relevancy_sweep_any(
          dino_x: *const f32, dino_y: *const f32, dino_z: *const f32, num_dinos: usize,
          player_x: *const f32, player_y: *const f32, player_z: *const f32, player_r2: *const f32,
          num_players: usize,
          out_indices: *mut u32, out_cap: usize,
      ) -> usize;

      fn ark_simd_relevancy_sweep_per_player(
          dino_x: *const f32, dino_y: *const f32, dino_z: *const f32, num_dinos: usize,
          player_x: *const f32, player_y: *const f32, player_z: *const f32, player_r2: *const f32,
          num_players: usize,
          out_indices: *mut u32, out_cap: usize,
          out_offsets: *mut u32, out_counts: *mut u32,
      ) -> usize;
  }
  ```

---

## 5. Verification Coverage (`tests/parity_and_bench.rs`)

`cargo test --manifest-path crates/ark-simd/Cargo.toml --release` passes **10/10 tests (0 warnings, 0 failures)**:
1. `test_alignment_and_cpuid_probe` — verifies 32-byte `AlignedBuf` alignment across odd/tail sizes and `ark_simd_has_avx2_fma()`.
2. `test_c_abi_null_and_empty_safety` — verifies all 7 C-ABI exports gracefully handle null pointers and zero lengths.
3. `test_frustum_cull_exact_geometry_and_nans` — boundary touches on all 6 planes, zero-extent points, enclosing boxes, NaN centers/extents.
4. `test_frustum_cull_parity_3d_cave_space_tails_and_unaligned` — 100,000 instances across Island (`±50k`), Aberration caves (`±80k`), and Genesis Zero-G Space (`±400k`), non-multiple-of-64/8 tails, unaligned slice offsets, and C-ABI parity.
5. `test_relevancy_sweep_edges_and_capacity_guard` — exact 3-4-5 boundary, `r2 = 0`, NaNs, and truncated output buffer canary guard (zero OOB writes).
6. `test_relevancy_sweep_50k_parity_and_per_player` — `50,005` dinos across `1..64` players, union + per-player + C-ABI parity.
7. `test_bones_mat3x4_algebra_and_60k_parity` — exact 90° rotation + scale + translation composition, `60,003` random bones (`max_abs_err < 1e-5`), unaligned offsets, C-ABI parity, and full `1,000 × 60` branching dino hierarchy parity.
8. `test_ray_aabb8_adversarial_edge_cases_bit_exact` — 27 adversarial rays (`dir == ±0.0`, on-face/on-edge/on-corner `0.0 * inf`, `t_max = +inf`, negative octants, `NaN` in every ray/box lane, inverted boxes, `inv_dir == 0.0`, Genesis Space `±400k`) asserting **100% bit-exact** hit mask AND `t_enter.to_bits()` parity.
9. `test_ray_aabb8_200k_random_3d_bit_exact_parity` — `200,000` random 3D AABBs × 4 rays across Island/Cave/Space asserting 100% bit-exact mask parity.
10. `test_release_benchmark_speedups_and_floor_report` — verifies AVX2+FMA beats scalar on every kernel in release mode.

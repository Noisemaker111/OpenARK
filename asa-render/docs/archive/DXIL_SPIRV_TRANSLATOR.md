# DXIL -> Vulkan 1.3 SPIR-V Translator & GPU Difftest (`ark-dxil-vk`)

Standalone crate `crates/ark-dxil-vk/` implementing production SM 6.0–6.6 DXIL (and SM 5.x DXBC) translation to Vulkan 1.3 SPIR-V, pure-Rust DXIL container reflection, content-addressed on-disk SPIR-V caching, `spirv-val` validation, and live Vulkan 1.3 compute + graphics `difftest` verification.

Built to eliminate P0 #1 in `docs/HACK_AUDIT_SOL.md`: replacing `ark-material-bridge`'s name-guessing shader substitute with compiled UE5 shader execution backed by real shader bytecode, bindings, and value-by-value GPU verification.

---

## 1. Backend Selection, Version & Licenses

- **Backend:** VKD3D-Proton [`dxil-spirv`](https://github.com/HansKristian-Work/dxil-spirv) linked statically via its C89 API (`dxil_spirv_c.h`, **`dxil-spirv-c-static`**).
- **API Version:** `2.80.0` (verified at runtime by `dxil_spv_get_version`).
- **Pinned Commits (in `crates/ark-dxil-vk/build.rs`):**
  - `HansKristian-Work/dxil-spirv`: `7ce4a2d2aae92fd4a078c10a59178bafa0668af0` (**MIT**, Valve Corporation)
  - `doitsujin/dxbc-spirv`: `ffb2ce3d07acbeebcc0599a6de97c6972a5cea4e` (**Zlib**, SM 5.x DXBC IR frontend)
  - `KhronosGroup/SPIRV-Headers`: `f6f78c717057ac7f5f3ea021f3f962aaf9d4da7e` (**MIT**, Khronos Group)
  - Bundled inside `dxil-spirv`: `third_party/bc-decoder` (**MIT**), `third_party/glslang-spirv` (`SpvBuilder`, **BSD-3-Clause**).
- **Zero Heavy External Compiler Dependencies:** Built with `-DDXIL_SPIRV_CLI=OFF -DDXIL_SPIRV_NATIVE_LLVM=OFF`, so it requires **no LLVM**, **no SPIRV-Cross**, and **no SPIRV-Tools** to build or link. Only 97 C++ objects (~43 s cold build on 8 cores, cached in `OUT_DIR` or `ARK_DXIL_SPIRV_LIB_DIR`).
- **Why `dxil-spirv`:** Proven across Unreal Engine 5.x (Nanite, Lumen, Virtual Shadow Maps, mod materials), SM 6.0–6.6, bindless `ResourceDescriptorHeap` / `SamplerDescriptorHeap`, mesh/amplification shaders, raytracing, wave/subgroup ops, structured/raw buffers, and root signatures.

---

## 2. Crate Architecture (`crates/ark-dxil-vk/`)

Isolated standalone Cargo workspace (`[workspace]` in `crates/ark-dxil-vk/Cargo.toml`, `CARGO_TARGET_DIR=crates/ark-dxil-vk/target`; root `Cargo.toml` and `Cargo.lock` are untouched).

| File | Role |
| --- | --- |
| `build.rs` | Resolves `ARK_DXIL_SPIRV_LIB_DIR` -> `ARK_DXIL_SPIRV_SRC_DIR` -> automatic pinned shallow clone under `<target>/dxil-spirv-src-*`, builds `dxil-spirv-c-static` via CMake + Ninja (Linux GCC/Clang, native Windows MSVC, and Linux -> Windows `cargo-xwin` `clang-cl`), and links all 9 static libraries in topological order. |
| `src/dxil_container.rs` | Pure-Rust DXBC/DXIL container parser & static reflection (zero C++ dependency): validates `"DXBC"` header & chunk table, computes SHA-256, parses `DXIL`/`ILDB`/`SHEX`/`SHDR` stage + SM + LLVM bitcode magic (`BC\xc0\xde`), `ISGN`/`ISG1`/`OSGN`/`OSG1`/`PCSG`/`PSG1` I/O signatures, `RTS0` v1.0/v1.1 root signatures (root constants, root descriptors, descriptor tables/ranges, static samplers, direct-heap flags), `SFI0` 64-bit feature flags, and `PSV0` resource bindings + threadgroup dims. |
| `src/ffi.rs` | Exact `#[repr(C)]` FFI bindings to `dxil_spirv_c.h` v2.80.0. |
| `src/translator.rs` | Thread-safe RAII Rust translator (`translate_dxil`, `TranslateOptions`, `BindingModel`, `TranslatedShader`). Supports `Direct` and `BindlessVkd3d` descriptor layouts, stage `descriptor_set_offset`, automatic `RTS0` root-constant -> Vulkan push-constant promotion, SSBO `scalar_block_layout` (`ssbo_alignment = 1`), Vulkan 1.3 subgroup/demote/DCE options, and deterministic sorted binding reflection. |
| `src/cache.rs` | Content-addressed on-disk SPIR-V cache (`sha256(blob_sha256 : options_fingerprint) -> .spv + .meta.json`), atomic temp+rename writes, automatic corruption recovery, hit/miss stats. |
| `src/validate.rs` | Pure-Rust SPIR-V word-stream structural validator + `spirv-val --target-env vulkan1.3 --scalar-block-layout`. |
| `src/difftest.rs` | Real Vulkan 1.3 (`ash`) compute & graphics execution suite (Lavapipe 1.4 or hardware GPU) verifying all 8 real DXC-compiled SM 6.x fixtures value-by-value against analytical CPU references. |
| `src/main.rs` | `ark-dxil-vk` CLI (`translate` & `difftest`). |
| `fixtures/hlsl/*.hlsl` + `fixtures/dxil/*.dxil` | 8 original HLSL shaders compiled by official Microsoft `dxc 1.10(5607-b6a4228f)` across `cs_6_0`, `cs_6_2`, `vs_6_0`, `ps_6_0`, `cs_6_6`, and `ms_6_5`. |

---

## 3. Descriptor Mapping Contract

### `BindingModel::Direct` (default)
- Each D3D register space maps to Vulkan descriptor set `register_space + descriptor_set_offset` (allowing graphics pipelines to place VS `space0` in `set 0` and PS `space0` in `set 1` without collisions).
- Within a set, bindings are partitioned by D3D resource class so `b0`/`t0`/`u0`/`s0` never collide:
  - CBV (`b#`): `0 + register_index` (`UNIFORM_BUFFER`, or promoted to Vulkan **Push Constants** if declared as `Constants32Bit` in `RTS0`)
  - SRV (`t#`): `64 + register_index` (`STORAGE_BUFFER` for Structured/Raw buffers with `scalar_block_layout`, `SAMPLED_IMAGE` for textures, `UNIFORM_TEXEL_BUFFER` for typed buffers)
  - UAV (`u#`): `128 + register_index` (`STORAGE_BUFFER` for RWStructured/RWRaw buffers, `STORAGE_IMAGE` for RWTextures)
  - Sampler (`s#`): `192 + register_index` (`SAMPLER`)
- **SM 6.6 Global Descriptor Heaps (`ResourceDescriptorHeap[]` / `SamplerDescriptorHeap[]`)** automatically route to VKD3D-Proton bindless sets `0..5` even when `BindingModel::Direct` is selected.

### `BindingModel::BindlessVkd3d`
Matches VKD3D-Proton's 6-set bindless heap layout (fits within Vulkan's `maxBoundDescriptorSets = 8`):
- `Set 0, binding 0`: `SAMPLED_IMAGE[]` (textures)
- `Set 1, binding 0`: `STORAGE_BUFFER[]` (SRV structured/raw buffers)
- `Set 2, binding 0`: `STORAGE_BUFFER[]` (UAV structured/raw buffers; counter at `binding 1`)
- `Set 3, binding 0`: `STORAGE_IMAGE[]` (RW textures)
- `Set 4, binding 0`: `UNIFORM_BUFFER[]` (CBVs)
- `Set 5, binding 0`: `SAMPLER[]` (samplers)

---

## 4. Reproducible Build Steps

### Linux (GCC / Clang + Lavapipe 1.4)
Prerequisites: `cmake`, `ninja`, `g++` (or `clang++`), `git`, `libvulkan1`, `mesa-vulkan-drivers` (Lavapipe), and `spirv-tools` (`spirv-val`).

```bash
cd asa-render
RUSTFLAGS="-Dwarnings" \
CARGO_TARGET_DIR=crates/ark-dxil-vk/target \
cargo test --manifest-path crates/ark-dxil-vk/Cargo.toml

# Run GPU difftest on Lavapipe 1.4
crates/ark-dxil-vk/target/debug/ark-dxil-vk difftest \
  --icd /usr/share/vulkan/icd.d/lvp_icd.json

# Batch-translate a Track 26 capture directory (or built-in fixtures) with spirv-val + cache
crates/ark-dxil-vk/target/debug/ark-dxil-vk translate \
  crates/ark-dxil-vk/fixtures/dxil \
  --out /tmp/ark-spv-out \
  --cache-dir /tmp/ark-spv-cache \
  --validate
```

Fast rebuild environment overrides:
- `ARK_DXIL_SPIRV_SRC_DIR=/path/to/dxil-spirv`: skip git clone; build from existing checkout.
- `ARK_DXIL_SPIRV_LIB_DIR=/path/to/libs`: skip CMake entirely; link pre-built static libs (`<0.5 s` Rust rebuilds).

### Windows MSVC & `ark_renderer_host.dll` Integration

Both native Windows MSVC (`Visual Studio 2022` / `cl.exe` + `cmake` + `ninja`) and Linux -> Windows MSVC cross-compilation (`cargo-xwin` + `clang-cl` + `lld-link`) are supported by `build.rs`:

```bash
# Native Windows x86_64-pc-windows-msvc (VS Developer Prompt or cmake + ninja on PATH)
set CARGO_TARGET_DIR=crates\ark-dxil-vk\target
cargo build --manifest-path crates\ark-dxil-vk\Cargo.toml --release

# Linux -> Windows x86_64-pc-windows-msvc cross-compile via cargo-xwin
CARGO_TARGET_DIR=crates/ark-dxil-vk/target \
cargo xwin build --manifest-path crates/ark-dxil-vk/Cargo.toml \
  --target x86_64-pc-windows-msvc --bin ark-dxil-vk
```

**MSVC Link Requirements for `ark_renderer_host.dll`:**
1. CRT alignment: `build.rs` sets `-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL` (`/MD`), matching Rust's default `x86_64-pc-windows-msvc` dynamic CRT (`msvcrt.lib` / `ucrt.lib`). If `ark_renderer_host.dll` switches to `+crt-static`, pass `-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded`.
2. Static library set (9 `.lib` archives, linked automatically by `ark-dxil-vk/build.rs`):
   `dxil-spirv-c-static.lib`, `dxil-converter.lib`, `spirv-module.lib`, `glslang-spirv-builder.lib`, `llvm-bc.lib`, `bc-decoder.lib`, `dxbc-spirv.lib`, `dxil-utils.lib`, `dxil-debug.lib`.
3. No external runtime DLLs are required on Windows (all translation code is statically linked; `vulkan-1.dll` is loaded dynamically by `ash` only when executing `difftest`).
4. When compiling with `clang-cl 18` against VS 2022 17.14+ STL headers (as under `cargo-xwin` on Ubuntu 24.04), `build.rs` automatically passes `/D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH` alongside `cargo-xwin`'s generated `CMAKE_TOOLCHAIN_FILE_x86_64_pc_windows_msvc`.

---

## 5. Verification Results (dev-box, Lavapipe 1.4.318 + `spirv-val` v2025.1)

- **Unit & Integration Tests (`RUSTFLAGS="-Dwarnings" cargo test`):** `6/6 passed, 0 failed` (including clean-room auto-fetch + CMake build in `53.59 s` cold, `0.07 s` test execution).
- **Batch Translate (`ark-dxil-vk translate fixtures/dxil --validate --cache-dir ...`):**
  - Cold run: `8/8 translated`, `0 failed`, `8/8 validated` (`spirv-val --target-env vulkan1.3 --scalar-block-layout`), `0 cache_hits / 8 cache_misses`.
  - Warm run: `8/8 translated`, `8/8 validated`, **`8 cache_hits / 0 cache_misses`**.
  - Stage breakdown: `compute: 5`, `vertex: 1`, `pixel: 1`, `mesh: 1`.
  - Shader model breakdown: `6.0: 5`, `6.2: 1`, `6.5: 1`, `6.6: 1`.
- **Vulkan 1.3 GPU Difftest (`ark-dxil-vk difftest --icd /usr/share/vulkan/icd.d/lvp_icd.json`):**
  - Device: `llvmpipe (LLVM 20.1.2, 256 bits)`, Vulkan `1.4.318`, `subgroup_size=8`, `mesh_shader=true`.
  - **`7/7 passed, 0 failed` (`1,555` total value-by-value assertions):**
    1. `cs_6_0_alu_cbv_sbuf` (`cs_6_0`): `128` assertions, `max_abs_err=4.77e-7`
    2. `cs_6_2_raw_rootconst` (`cs_6_2`): `64` assertions, bit-exact (`RTS0` root constants -> push constants + `ByteAddressBuffer`)
    3. `cs_6_0_wave_ops` (`cs_6_0`): `256` assertions, bit-exact (32 lanes across 4 waves, `wave_size=8`)
    4. `cs_6_0_textures_2d_array_3d` (`cs_6_0`): `64` assertions, `max_abs_err=0.00e0` (`Texture2D` + `Texture2DArray` + `Texture3D`, linear + point samplers)
    5. `gfx_6_0_material_vs_ps` (`vs_6_0+ps_6_0`): `1024` assertions, `max_abs_err=0.00e0` (16×16 RGBA32F render pass with vertex buffer, CBVs, albedo + packed `ColorizationMask` textures)
    6. `cs_6_6_bindless_heap` (`cs_6_6`): `16` assertions, `max_abs_err=0.00e0` (`ResourceDescriptorHeap[2,3,5]` + `SamplerDescriptorHeap[1]` dynamic indexing via `VK_EXT_descriptor_indexing`)
    7. `ms_6_5_mesh_cluster` (`ms_6_5`): `3` assertions, `498` SPIR-V words, `spirv-val` PASS, `VkShaderModule` created (`VK_EXT_mesh_shader=true`)
- **Windows MSVC Cross-Build & Native Execution Proof (`cargo xwin build --target x86_64-pc-windows-msvc --bin ark-dxil-vk`):**
  - Built in `34.78 s` with `RUSTFLAGS="-Dwarnings"` -> `5.2 MiB` PE32+ x86-64 `ark-dxil-vk.exe` statically linked with all 9 `dxil-spirv-c-static.lib` archives.
  - Smoke-executed natively on Windows (`ark-dxil-vk.exe translate fixtures/dxil --out ...`): `8/8 translated`, `0 failed` (`dxil-spirv 2.80.0`, zero external runtime DLLs).

## 6. Verified SPIR-V Optimization (Phase 3 · Track 3)

Opt-in via `TranslateOptions::optimize_spirv` (`--optimize[=size|perf]`, default off for raw parity), `src/spirv_opt.rs`, metrics on `TranslatedShader::opt_metrics` and per-shader `opt_metrics` in batch summaries. Pipeline is fail-closed: system `spirv-opt` (`-Os`/`-O`, `vulkan1.3`, `--scalar-block-layout`) when available, else a pure-Rust debug/`OpNop` strip fallback; the candidate is reused only after `spirv-val` validation passes, otherwise the raw SPIR-V is returned unchanged.

Measured 2026-12-11 (cloud, SPIR-V Tools `v2025.1`, `--optimize --validate`):

- **Fixtures (8):** `5,271 → 4,649` words (**−11.8%**), `1,229 → 1,084` instructions; fallback-only (no `spirv-opt`): `5,271 → 5,078` words (−3.7%). Optimized difftest (`difftest --optimize`): **7/7 value-exact** on Lavapipe (same 1,555 assertions, integer cases bit-exact).
- **Real captured UE 5.8.3 shaders (250):** `250/250` translated, `250/250` validated, `0` validation failures; `1,890,898 → 1,726,077` words (`7,563,592 → 6,904,308` bytes, **−8.7%**), all via `spirv-opt`. Note: `spirv-opt` requires `--scalar-block-layout` for scalar SSBO (stride-12 array) modules — without it 97/250 were rejected and correctly fell back.

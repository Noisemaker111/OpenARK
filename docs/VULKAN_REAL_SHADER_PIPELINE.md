# Vulkan 1.3 Real-Shader PSO Translator & Pass Executor (`ark-vk-pipeline`)

Standalone Cargo workspace `crates/ark-vk-pipeline/` taking Track 26 D3D12 PSO capture manifests (`manifest.json` + `.dxil` + `.rts0`) and Track 27 `ark-dxil-vk` translated Vulkan 1.3 SPIR-V shaders and executing real UE5 graphics and compute passes on Vulkan 1.3 (`VK_KHR_dynamic_rendering`, `VK_EXT_descriptor_indexing`, push constants, `VK_EXT_scalar_block_layout`) with persistent `VkPipelineCache`, per-pass GPU timestamps, RGBA8 PNG / RGBA32F readback, and `ark-render-lint E010` pixel-exact verification.

---

## 1. Architecture & Modular Layout

Isolated standalone Cargo workspace (`[workspace]` in `crates/ark-vk-pipeline/Cargo.toml`, `crate-type = ["cdylib", "rlib"]`, `CARGO_TARGET_DIR=crates/ark-vk-pipeline/target`, path-depending on `../ark-dxil-vk` and `../ark-render-lint` without modifying root `Cargo.toml`, `Cargo.lock`, `crates/ark-dxil-vk/`, or `STATE.md`):

| Module | Role |
| --- | --- |
| `src/manifest.rs` | Track 26 `schema_version: 1` `manifest.json` serde loader + bounds-checked `RTS0` v1.0/v1.1/v1.2 root-signature binary decoder (raw or DXBC-wrapped). |
| `src/pso_map.rs` | D3D12 -> Vulkan 1.3 PSO state translator: `DXGI_FORMAT` -> `VkFormat`, blend factors/ops/write masks, rasterizer fill/cull/winding/depth-bias/depth-clip, depth-stencil compare/stencil ops/bounds, primitive topology, MSAA sample count & mask, vertex-input reflection (`ISG1`/`ISGN`), root-signature + shader binding -> `VkDescriptorSetLayout` (with `PARTIALLY_BOUND` bindless arrays) + `VkPushConstantRange`, and `VkPipelineRenderingCreateInfo` chained onto `VkGraphicsPipelineCreateInfo` (`renderPass = VK_NULL_HANDLE`) + `VkComputePipelineCreateInfo`. |
| `src/device.rs` | Headless Vulkan 1.3 `VkDeviceContext` (Lavapipe/hardware auto-selection, feature-probed optional core features, required `dynamicRendering` / `scalarBlockLayout` / `descriptorIndexing`), RAII `GpuBuffer`, multi-mip `GpuImage` uploader (2D / 2DArray / 3D), real per-slot `SamplerSpec` -> `VkSampler`, and timestamp `VkQueryPool`. |
| `src/cache.rs` | Persistent `VkPipelineCache` + `VkShaderModule` + `VkPipeline` cache keyed by `(pso_hash, driver_uuid)` (plus `vendor_id`/`device_id`/`driver_version`), atomic temp+`sync_all`+rename disk persistence, `VkPipelineCacheHeaderVersionOne` validation with automatic corruption/driver-mismatch recovery, and integrated `ark_dxil_vk::cache::SpirvDiskCache`. |
| `src/executor.rs` | Vulkan 1.3 pass executor (`PassExecutor`): dynamic rendering (`vkCmdBeginRendering` -> dynamic viewport/scissor -> `vkCmdDrawIndexed` / `vkCmdDraw` -> `vkCmdEndRendering`), compute (`vkCmdDispatch`), direct & bindless `VK_EXT_descriptor_indexing` bindings, `vkCmdPushConstants`, `vkCmdWriteTimestamp` GPU timing, and RGBA8/BGRA8/RGBA32F GPU->CPU readback. |
| `src/pass_router.rs` | Fail-closed pass-by-pass cutover router (`PassCutoverRouter`): tracks per-RDG-pass eligibility (`PassEligibility::{NativeOnly, ShadowVerify, PixelExactCutover}`) keyed by canonical pass signature + PSO/shader SHA-256 + bound `E010` pixel-exact receipt hash, routes any unknown PSO / unsupported feature / failed `spirv-val` / missing or mismatched `E010` receipt back to `NativeOnly` with an explicit typed `NativeFallbackReason`, and emits JSON-serializable `PassExecutionReceipt` / `FrameReceiptBatch` records for `ark-render-lint`. |
| `src/live_bridge.rs` | Versioned `'ARKV'` v1 C-ABI live execution bridge (`ark_vk_pipeline_abi_version`, `ark_vk_pipeline_create`, `ark_vk_pipeline_register_pso`, `ark_vk_pipeline_submit_pass`, `ark_vk_pipeline_last_receipt`, `ark_vk_pipeline_last_receipt_json`, `ark_vk_pipeline_destroy`) with compile-time `size_of`/`offset_of!` ABI layout assertions, `catch_unwind` FFI panic boundaries, and poisoned-mutex recovery (`lock_recover`) for `asa-client-prof`. |
| `src/readback.rs` | RGBA8 PNG writer, raw `.rgba32f` + `.rgba32f.json` metadata sidecar writer, and `ark-render-lint E010` deterministic whole-frame + 8×8 tile pixel-exact verification bridge. |
| `src/replay.rs` | `replay_manifest`: end-to-end Track 26 `manifest.json` -> `ark-dxil-vk` + `spirv-val` -> `pso_map` -> `PipelineCacheManager` -> `PassExecutor` -> readback PNG/RGBA32F + `replay_report.json`. |
| `src/selftest.rs` & `src/selftest_compute.rs` | End-to-end verification suite exercising real DXC-compiled SM 6.0–6.6 fixtures (`vs_6_0_material`, `ps_6_0_material`, `cs_6_0_alu_cbv_sbuf`, `cs_6_2_raw_rootconst`, `cs_6_0_textures_2d_array_3d`, `cs_6_6_bindless_heap`), E010 pixel-exact graphics gate, multi-pass RDG chain (`CS -> VS+PS -> CS` + `NativeOnly` fallback with `PassCutoverRouter` JSON receipts), cross-session warm `VkPipelineCache` restart, and full Track 26 `manifest.json` replay. |
| `src/main.rs` | `ark-vk-pipeline` CLI binary (`replay-manifest <manifest.json> --out <dir>` and `selftest`). |

---

## 2. D3D12 -> Vulkan 1.3 Mapping Highlights

- **Dynamic Rendering (`VK_KHR_dynamic_rendering` / Vulkan 1.3 core):** Graphics PSOs translate `rt_formats` and `dsv_format` directly into `VkPipelineRenderingCreateInfo` (`pNext` on `VkGraphicsPipelineCreateInfo`, `renderPass = VK_NULL_HANDLE`), eliminating legacy `VkRenderPass` / `VkFramebuffer` combinatorial explosion across UE5 RDG passes.
- **Stage Descriptor Set Partitioning & Bindless Heaps:**
  - Direct mode: VS `spaceN` -> `set N`, PS `spaceN` -> `set (N + 1)`, CS `spaceN` -> `set N`; bindings partitioned cleanly (`CBV = 0+reg`, `SRV = 64+reg`, `UAV = 128+reg`, `Sampler = 192+reg`).
  - SM 6.6 `ResourceDescriptorHeap[]` / `SamplerDescriptorHeap[]` automatically emit `VK_DESCRIPTOR_BINDING_PARTIALLY_BOUND_BIT` arrays across VKD3D-Proton sets `0..5`.
  - Embedded `RTS0` 32-bit root constants promote directly to Vulkan `vkCmdPushConstants`.
- **Persistent Pipeline Cache Keying:**
  - Every compiled PSO is cached under `<cache_dir>/pso/<pso_hash_prefix>_<pipeline_cache_uuid>.vkpc` and merged via `vkMergePipelineCaches` into `<cache_dir>/vk_pipeline_cache_<vendor>_<device>_<driver_ver>_<uuid>.vkpc`.
  - On load, `validate_vk_pipeline_cache_header` checks the 32-byte `VkPipelineCacheHeaderVersionOne` header (`header_size`, `header_version`, `vendor_id`, `device_id`, `pipeline_cache_uuid`) and automatically recovers from corrupt or driver-mismatched blobs.
- **Pass-by-Pass Cutover Router (`pass_router.rs`) & `'ARKV'` C-ABI Bridge (`live_bridge.rs`):**
  - Enforces fail-closed pass-by-pass promotion (`NativeOnly` -> `ShadowVerify` -> `PixelExactCutover`) bound to `(pass_signature, pso_hash, shader_sha256, e010_receipt_hash)`.
  - Unknown PSOs, unsupported shader stages/features (e.g. Mesh/RayTracing/WorkGraphs), failed `spirv-val`, missing/non-exact/tampered `E010` receipts, shader hash mismatches, and runtime Vulkan failures all route cleanly back to `NativeOnly` with an explicit typed `NativeFallbackReason` — never substituting a fake shader.
  - Exposes versioned `'ARKV'` v1 C-ABI entry points (`ark_vk_pipeline_create`, `ark_vk_pipeline_register_pso`, `ark_vk_pipeline_submit_pass`, `ark_vk_pipeline_last_receipt`, `ark_vk_pipeline_last_receipt_json`, `ark_vk_pipeline_destroy`) with compile-time layout assertions (`48 B`, `192 B`, `144 B`, `312 B`), `catch_unwind` boundaries, and poisoned-mutex recovery.

---

## 3. Reproducible Build & Verification Commands

```bash
cd asa-render

# 1. Zero-warning Rust unit + live Vulkan 1.3 Lavapipe integration tests
RUSTFLAGS="-Dwarnings" \
CARGO_TARGET_DIR=crates/ark-vk-pipeline/target \
cargo test --manifest-path crates/ark-vk-pipeline/Cargo.toml

# 2. Build & run end-to-end selftest on Linux Lavapipe Vulkan 1.4
RUSTFLAGS="-Dwarnings" \
CARGO_TARGET_DIR=crates/ark-vk-pipeline/target \
cargo build --manifest-path crates/ark-vk-pipeline/Cargo.toml --bin ark-vk-pipeline

crates/ark-vk-pipeline/target/debug/ark-vk-pipeline selftest \
  --icd /usr/share/vulkan/icd.d/lvp_icd.json \
  --out /tmp/ark-vk-pipeline-selftest

# 3. Replay a Track 26 manifest.json capture
crates/ark-vk-pipeline/target/debug/ark-vk-pipeline replay-manifest \
  /tmp/ark-vk-pipeline-selftest/synthetic-track26-capture/manifest.json \
  --out /tmp/ark-vk-pipeline-cli-replay \
  --icd /usr/share/vulkan/icd.d/lvp_icd.json

# 4. Standalone ark-render-lint E010 pixel-diff verification on readback PNG
CARGO_TARGET_DIR=crates/ark-vk-pipeline/target \
cargo run --manifest-path crates/ark-render-lint/Cargo.toml --quiet -- \
  check \
  --native-png /tmp/ark-vk-pipeline-selftest/gfx_material_reference.png \
  --vulkan-png /tmp/ark-vk-pipeline-selftest/gfx_material_vulkan.png

# 5. Windows MSVC cross-build compatibility check (cargo-xwin)
RUSTFLAGS="-Dwarnings" \
CARGO_TARGET_DIR=crates/ark-vk-pipeline/target \
cargo xwin build --manifest-path crates/ark-vk-pipeline/Cargo.toml \
  --target x86_64-pc-windows-msvc --bin ark-vk-pipeline
```

---

## 4. Measured Verification Results (build-box, Lavapipe 1.4.318 + `spirv-val` v2025.1)

- **`RUSTFLAGS="-D warnings" cargo test`:** `10/10 passed, 0 failed, 0 warnings` (`0.74 s`), including `PassCutoverRouter` fail-closed & JSON receipt tests, `'ARKV'` C-ABI live Vulkan execution & poisoned-mutex recovery tests, and the 8-case end-to-end Lavapipe selftest.
- **`ark-vk-pipeline selftest --icd /usr/share/vulkan/icd.d/lvp_icd.json`:**
  - Device: `llvmpipe (LLVM 20.1.2, 256 bits)`, Vulkan `1.4.318`, UUID `32352e322e382d307562756e7475302e`.
  - **`8/8 passed, 0 failed` (`41,682` total assertions, `max_abs_err = 0.00e0`):**
    1. `gfx_6_0_material_vs_ps_e010` (`vs_6_0+ps_6_0`): `16,448` assertions, `64×64` dynamic-rendering indexed draw (`RGBA32F` + `RGBA8_UNORM`), `RGBA32F max_err=0.00e0`, `E010 deltaE_mean=0.000000`, `deltaE_max=0.000000`, `ssim=1.000000`, `failing_tiles=0/64`, `gpu=12.548 ms`.
    2. `cs_6_0_alu_cbv_sbuf` (`cs_6_0`): `128` assertions, `max_err=0.00e0`, `gpu=0.531 ms`.
    3. `cs_6_2_raw_rootconst_push_constants` (`cs_6_2`): `64` assertions, bit-exact (`RTS0` root constants -> Vulkan push constants + raw SSBO), `gpu=1.169 ms`.
    4. `cs_6_0_textures_mip2d_array_3d` (`cs_6_0`): `64` assertions, `max_err=0.00e0` (3-mip `Texture2D` + 2-layer `Texture2DArray` + 2×2×2 `Texture3D` + distinct linear & point samplers), `gpu=2.282 ms`.
    5. `cs_6_6_bindless_descriptor_indexing` (`cs_6_6`): `16` assertions, `max_err=0.00e0` (`VK_EXT_descriptor_indexing` `ResourceDescriptorHeap[2,3,5]` + `SamplerDescriptorHeap[1]`), `gpu=1.026 ms`.
    6. `multipass_rdg_chain_router_e010` (`rdg_chain(cs+gfx+cs)`): `8,376` assertions, chained `cs_6_0_alu_cbv_sbuf` -> `vs_6_0_material+ps_6_0_material` -> `cs_6_2_raw_rootconst` + 1 unregistered `NativeOnly(UnknownPso)` fallback across Frame 1 (`ShadowVerify`) -> `E010`/exact promotion -> Frame 2 (`PixelExactCutover`, monotonic fences `[4, 5, 6, 0]`, `E010 deltaE_mean=0.0000`, `deltaE_max=0.0000`, `ssim=1.000000`, Frame 2 GPU `0.683 ms`, total `gpu=3.311 ms`, JSON receipts verified via `rdg_chain_receipts.json`).
    7. `persistent_vk_pipeline_cache_warm_restart`: `16,580` assertions, fresh `VkDeviceContext` + `PassExecutor` loaded `master VkPipelineCache = 32 B`, `pso_disk_warm_hits = 3`, `spirv_hits = 3`, `E010 pixel_exact = true`, `gpu=14.657 ms`.
    8. `track26_manifest_replay_roundtrip`: `6` assertions, replayed `3` PSOs / `3` passes (`1` graphics + `2` compute) from generated Track 26 `manifest.json`, `gpu=6.390 ms`.
- **Windows MSVC Cross-Check (`RUSTFLAGS="-D warnings" cargo xwin check --manifest-path crates/ark-vk-pipeline/Cargo.toml --target x86_64-pc-windows-msvc`):**
  - Compiled cleanly with `crate-type = ["cdylib", "rlib"]` (`0` errors, `0` warnings), validating all `'ARKV'` C-ABI layout assertions on Windows x86_64 MSVC.

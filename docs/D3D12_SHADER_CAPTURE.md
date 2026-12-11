# Opt-In D3D12 Shader, PSO, Root-Signature, Resource & Pass RT Frame Capture

`client/crates/asa-client-prof/src/d3d12_capture/` captures `ArkAscended.exe`'s actual compiled DXBC/DXIL shader bytecode, serialized `RTS0` root signatures, graphics/compute/mesh Pipeline State Objects (PSOs), committed/placed resource & descriptor bindings, PIX/RDG pass hierarchy, and opt-in pass-boundary color render-target readbacks from a live frame so the Vulkan renderer (`ark-dxil-vk` + `ark-vk-pipeline`) and `ark-render-lint E010` can consume real engine shaders, real pass inputs, and native RT outputs (see `docs/HACK_AUDIT_SOL.md` P0 #1–#6).

## Module Layout (Every Submodule Strictly `<1,200` Lines)

| File | Responsibility |
| --- | --- |
| `d3d12_capture/mod.rs` | Opt-in config (`CaptureConfig`), `FrameTriggerMachine`, `CaptureStore`, `CapturedFrame`, `PassRecord`, `dxgi_format_name`, top-level `attach`/`detach`, and `<1,200`-line guard test. |
| `d3d12_capture/container.rs` | Pure FIPS 180-4 SHA-256, bounds-checked DXBC/DXIL container parser, `RTS0` root-signature parser, and PIX/RDG event name decoder (ANSI / UTF-16LE / PIX3 binary blob). |
| `d3d12_capture/pso_stream.rs` | Pure bounds-checked `D3D12_PIPELINE_STATE_STREAM_DESC` subobject decoder + Win64 compile-time `d3d12.h` size/alignment/discriminant proofs. |
| `d3d12_capture/resources.rs` | Committed/placed texture & buffer registry (`ResourceRegistry` with O(log N) GPU VA resolution), sampler & view tracking (RTV/DSV/SRV/UAV/CBV), command-list root/IA bindings, and `PassFilter`. |
| `d3d12_capture/dump.rs` | Row-pitch RT unpacking & RGBA8 normalization, pure-Rust RGBA8 PNG encoder, atomic `manifest.json` + `shaders/` + `rootsigs/` + `passes/` flush, and bounded GPU RT readback (`D3D12_HEAP_TYPE_READBACK` + fence wait). |
| `d3d12_capture/hooks.rs` | `#[cfg(windows)]` `FD3D12Viewport::PresentChecked` detour and COM vtable hooks with atomic reverse-order restore and zero-leak cleanup on `detach()`. |

## Activation & Zero-Overhead Default

Capture is **OFF by default**. When `ASA_CAPTURE_D3D12_FRAME` is unset or anything other than `"1"`, `d3d12_capture::attach` performs a single environment lookup and installs zero inline detours and zero COM vtable patches.

| Environment Variable | Default | Description |
| --- | --- | --- |
| `ASA_CAPTURE_D3D12_FRAME` | unset (`0`) | Set to `1` to arm D3D12 COM capture hooks at `asa_payload_attach`. |
| `ASA_CAPTURE_D3D12_FRAME_INDEX` | unset (world-active) | Explicit 0-based `PresentChecked` frame index to capture. When unset, waits until `UEngine::GetCurrentPlayWorld(*GEngine) != 0`, captures the next complete frame from Present-to-Present, and flushes once. |
| `ASA_CAPTURE_D3D12_OUT` | `.runs/d3d12-capture/frame` | Destination directory for `manifest.json`, `shaders/`, `rootsigs/`, and `passes/`. |
| `ASA_CAPTURE_PASS_FILTER` | unset (all passes) | Optional case-insensitive substring or comma-separated list (e.g. `BasePass,Tonemap`). Pass metadata is always captured for every RDG pass; RT readback runs only for matching passes to keep VRAM and disk bounded. |
| `ASA_CAPTURE_RT_READBACK` | unset (`0`) | Set to `1` to copy bound color RTV0 at the end of matching RDG passes via a bounded `D3D12_HEAP_TYPE_READBACK` buffer and write normalized RGBA8 PNGs + sidecar metadata under `passes/`. |

## Architecture & Hook Lifecycle

1. **Bootstrap (`FD3D12Viewport::PresentChecked`, RVA `0x0499A9A0`)**:
   - Verified against `ArkAscended.exe` (`98.15`, BuildID `26821536`, TS `0x8B49AECB`) 14-byte RIP-free prologue before patching (fail-closed if prologue differs or `cutover.rs` already hooked it).
   - On the first `PresentChecked` call, walks `FD3D12Viewport` (`+0x70`) -> `FD3D12Adapter` (`+0x7E8`) -> `FD3D12Device0` (`+0xB50`) -> `ID3D12CommandQueue::GetDevice` to obtain the live `ID3D12Device` / `ID3D12Device2`, and creates transient Direct & Compute probe command lists (`ID3D12GraphicsCommandList` / `ID3D12GraphicsCommandList6`) to patch exact runtime COM vtables via `VirtualProtect` + `AtomicUsize::swap`.
2. **Device Creation & Descriptor View Hooks (active for session lifetime while opted in)**:
   - `ID3D12Device::{CreateRootSignature, CreateGraphicsPipelineState, CreateComputePipelineState}` and `ID3D12Device2::CreatePipelineState`.
   - `ID3D12Device::{CreateCommittedResource, CreatePlacedResource}` — records resource dimensions, `DXGI_FORMAT`, mip counts, sample count, flags, heap type, and buffer GPU virtual address ranges.
   - `ID3D12Device::{CreateRenderTargetView, CreateDepthStencilView, CreateConstantBufferView, CreateShaderResourceView, CreateUnorderedAccessView, CreateSampler}` — tracks sampler descriptors and links CPU descriptor handles to live `ID3D12Resource*` pointers (lazily querying `GetDesc()` for resources allocated prior to attach).
   - All vtable slot indices and Win64 inner subobject struct sizes/alignments are compile-time verified via `core::mem::offset_of!`, `size_of`, and `align_of` against `windows::Win32::Graphics::Direct3D12`.
3. **Command-List Hooks (1 atomic-load fast path when not in the trigger frame)**:
   - Pass & draw lifecycle: `Reset`, `BeginEvent`, `EndEvent`, `SetPipelineState`, `SetComputeRootSignature`, `SetGraphicsRootSignature`, `OMSetRenderTargets`, `DrawInstanced`, `DrawIndexedInstanced`, `Dispatch`, `ExecuteIndirect`, and `ID3D12GraphicsCommandList6::DispatchMesh`.
   - Resource & descriptor bindings: `SetGraphicsRoot{ConstantBufferView, ShaderResourceView, UnorderedAccessView, DescriptorTable, 32BitConstant, 32BitConstants}`, `SetComputeRoot{ConstantBufferView, ShaderResourceView, UnorderedAccessView, DescriptorTable, 32BitConstant, 32BitConstants}`, `IASetVertexBuffers`, and `IASetIndexBuffer`.
   - Buffer GPU virtual addresses bound via root CBV/SRV/UAV or IA VB/IB are resolved back to tracked `resource_id` + byte offset via `ResourceRegistry::lookup_by_gpu_va`.
4. **Opt-In Pass-Boundary RT Readback (`ASA_CAPTURE_RT_READBACK=1`)**:
   - At `EndEvent` of a pass that matches `ASA_CAPTURE_PASS_FILTER`, executed at least one graphics draw, and has a bound color RTV0 on a Direct command list, validates `TEXTURE2D`, `SampleDesc.Count == 1`, supported color `DXGI_FORMAT`, per-RT ceiling (`64 MiB`), per-frame staging budget (`256 MiB`), and max readbacks per frame (`32`).
   - Fails closed cleanly on MSAA (`skipped:msaa_unsupported`), depth/compressed/unsupported formats (`skipped:format_unsupported`), or budget caps (`skipped:budget_exceeded`) with zero leaks.
   - Allocates a `D3D12_HEAP_TYPE_READBACK` buffer via `GetCopyableFootprints`, records `RENDER_TARGET -> COPY_SOURCE` -> `CopyTextureRegion` -> `COPY_SOURCE -> RENDER_TARGET` inline on the active command list, and releases all transient `ManuallyDrop` transition/copy refs immediately.
   - At the closing `PresentChecked` of the captured frame, signals a one-shot `ID3D12Fence` on the direct queue (bounded `5 s` wait), maps/unpacks each staged buffer with exact D3D12 `RowPitch` stride handling into RGBA8, encodes standards-compliant PNGs in pure Rust, and drops every readback buffer immediately before flushing.
5. **Clean Detach (`asa_payload_detach`)**:
   - Disarms `CAPTURING_ACTIVE`, drops any pending staging buffers and device/queue COM refs, restores every patched COM vtable slot in reverse installation order, and zeros all saved function pointers before `FreeLibrary`.

## Atomic Output Layout

On the closing `PresentChecked` of the captured frame, `flush_capture_atomic` writes:

```text
<ASA_CAPTURE_D3D12_OUT>/
├── shaders/
│   └── <sha256>.dxil              # Exact raw DXBC/DXIL container bytes (content-addressed)
├── rootsigs/
│   └── <sha256>.rts0              # Exact serialized D3D12 root signature bytes
├── passes/                        # Created when ASA_CAPTURE_RT_READBACK=1 captures >=1 pass
│   ├── <idx>_<pass>.png           # Normalized RGBA8 PNG read back from bound color RTV0
│   └── <idx>_<pass>.meta.json     # Raw dimensions, DXGI format, row_pitch, RGBA8 SHA-256, status
└── manifest.json                  # Written LAST via temp-file + sync_all + atomic rename
```

Because `manifest.json` is renamed into place strictly after every referenced `.dxil`, `.rts0`, `.png`, and `.meta.json` file is synced, downstream consumers (`ark-dxil-vk`, `ark-vk-pipeline`, `ark-render-lint E010`) never observe partial artifacts.

### `manifest.json` Schema (`schema_version: 1`)

- `frame_index`, `world_active`, `summary` (pass/draw/dispatch/mesh/indirect totals, unique shader/rootsig/PSO counts, dedup hits, `unresolved_pso_binds`, `tracked_resources`, `tracked_samplers`, `rt_readbacks_captured`, `rt_readbacks_skipped`, `pass_filter`).
- `shaders[]`: `sha256`, `path`, `format`, `stage`, `shader_model`, `dxil_version`, `byte_size`, `container_size`, `has_bitcode`, `bitcode_size`, `has_embedded_root_signature`, `feature_flags`, `parts`.
- `root_signatures[]`: `sha256`, `path`, `byte_size`, `wrapped_in_dxbc`, `version`, `num_parameters`, `num_static_samplers`, `flags`.
- `psos[]`: `pso_hash`, `kind` (`graphics`|`compute`|`mesh`), `root_signature_sha256`, `shaders` map, `rt_formats`, `dsv_format`, `sample_desc`, `blend`, `rasterizer`, `depth_stencil`.
- `resources[]`: tracked committed/placed/observed resources (`id`, `origin`, `dimension`, `width`, `height`, `depth_or_array`, `mip_levels`, `dxgi_format`, `sample_count`, `flags`, `gpu_va`).
- `samplers[]`: tracked sampler descriptors (`id`, `filter`, `address_u/v/w`, `mip_lod_bias`, `max_anisotropy`, `comparison_func`, `min_lod`, `max_lod`).
- `rt_readbacks[]`: captured and skipped RT readback entries (`pass_index`, `pass_name`, `png_path`, `meta_path`, `width`, `height`, `dxgi_format`, `sample_count`, `rgba8_sha256`, `status`).
- `passes[]`: ordered RDG/PIX pass timeline with `pass_index`, `name`, `path`, `depth`, `matched_filter`, per-op draw/dispatch counts, `pso_hashes`, `root_signature_hashes`, `rt_formats`, `dsv_format`, `rt_readback_png`, `bound_resource_ids`, `root_bindings`, `vertex_buffers`, `index_buffer`, and ordered `events[]`.

## Verification

Offline verification runs on Windows MSVC (`RUSTFLAGS=-Dwarnings`) and Wine unit tests covering:
- FIPS 180-4 SHA-256 NIST vectors,
- opt-in env config (`ASA_CAPTURE_PASS_FILTER`, `ASA_CAPTURE_RT_READBACK`) & frame trigger state machine,
- DXIL (`VS`/`PS`/`CS`/`MS`/`AS`), legacy DXBC (`SHEX`), and corrupt/out-of-bounds container rejection,
- DXBC-wrapped & raw `RTS0` root signature decoding,
- mixed-alignment D3D12 pipeline state stream subobject decoding & truncation/unknown handling,
- PIX ANSI / UTF-16LE / PIX3 binary event decoding,
- resource/descriptor/sampler/GPU-VA/IA/root-binding tracking and pass-filter gating,
- RT row-pitch unpacking (BGRA8, R16G16B16A16F, R10G10B10A2, R11G11B10F, MSAA & unsupported-format fail-closed) and multi-block RGBA8 PNG encoding roundtrips,
- SHA-256 deduplication and idempotent atomic `manifest.json` + `.dxil` + `.rts0` + `passes/*.{png,meta.json}` flush,
- automated `<1,200`-line check across all 6 `d3d12_capture` submodules.

# Opt-In D3D12 Shader, PSO, Root-Signature & RDG Pass Frame Capture

`client/crates/asa-client-prof/src/d3d12_capture.rs` captures `ArkAscended.exe`'s actual compiled DXBC/DXIL shader bytecode, serialized `RTS0` root signatures, graphics/compute/mesh Pipeline State Objects (PSOs), and per-pass PIX/RDG draw & dispatch bindings from a live frame so the Vulkan renderer can translate real engine shaders rather than guessing materials from game-thread UObjects (see `docs/HACK_AUDIT_SOL.md` P0 #1–#6).

## Activation & Zero-Overhead Default

Capture is **OFF by default**. When `ASA_CAPTURE_D3D12_FRAME` is unset or anything other than `"1"`, `d3d12_capture::attach` performs a single environment lookup and installs zero inline detours and zero COM vtable patches.

| Environment Variable | Default | Description |
| --- | --- | --- |
| `ASA_CAPTURE_D3D12_FRAME` | unset (`0`) | Set to `1` to arm D3D12 COM capture hooks at `asa_payload_attach`. |
| `ASA_CAPTURE_D3D12_FRAME_INDEX` | unset (world-active) | Explicit 0-based `PresentChecked` frame index to capture. When unset, waits until `UEngine::GetCurrentPlayWorld(*GEngine) != 0`, captures the next complete frame from Present-to-Present, and flushes once. |
| `ASA_CAPTURE_D3D12_OUT` | `.runs/d3d12-capture/frame` | Destination directory for `manifest.json`, `shaders/<sha256>.dxil`, and `rootsigs/<sha256>.rts0`. |

## Architecture & Hook Lifecycle

1. **Bootstrap (`FD3D12Viewport::PresentChecked`, RVA `0x0499A9A0`)**:
   - Verified against `ArkAscended.exe` (`98.15`, BuildID `26821536`, TS `0x8B49AECB`) 14-byte RIP-free prologue before patching (fail-closed if prologue differs or `cutover.rs` already hooked it).
   - On the first `PresentChecked` call, walks `FD3D12Viewport` (`+0x70`) -> `FD3D12Adapter` (`+0x7E8`) -> `FD3D12Device0` (`+0xB50`) -> `ID3D12CommandQueue::GetDevice` to obtain the exact live `ID3D12Device` / `ID3D12Device2`, and creates transient Direct & Compute probe command lists (`ID3D12GraphicsCommandList` / `ID3D12GraphicsCommandList6`) to patch the exact runtime COM vtables via `VirtualProtect` + `AtomicUsize::swap` (matching `cutover.rs`).
2. **Device Creation Hooks (active for session lifetime while opted in)**:
   - `ID3D12Device::CreateRootSignature`
   - `ID3D12Device::CreateGraphicsPipelineState`
   - `ID3D12Device::CreateComputePipelineState`
   - `ID3D12Device2::CreatePipelineState` (decodes full D3D12 pipeline state subobject streams including `AS`/`MS` mesh shaders, `Blend`, `Rasterizer`/`Rasterizer1`/`Rasterizer2`, `DepthStencil`/`DepthStencil1`/`DepthStencil2`, `RTFormats`, `DSVFormat`, and `SampleDesc`)
   - `ID3D12Device::CreateRenderTargetView` / `CreateDepthStencilView` (tracks descriptor-handle -> `DXGI_FORMAT` as secondary metadata alongside PSO formats)
   - All vtable slot indices and Win64 inner subobject struct sizes/alignments are compile-time verified via `core::mem::offset_of!`, `size_of`, and `align_of` against `windows::Win32::Graphics::Direct3D12`.
3. **Command-List Hooks (1 atomic-load fast path when not in the trigger frame)**:
   - `ID3D12GraphicsCommandList::{Reset, BeginEvent, EndEvent, SetPipelineState, SetComputeRootSignature, SetGraphicsRootSignature, OMSetRenderTargets, DrawInstanced, DrawIndexedInstanced, Dispatch, ExecuteIndirect}`
   - `ID3D12GraphicsCommandList6::DispatchMesh`
   - Decodes ANSI (`metadata=1`), UTF-16LE (`metadata=0`), and WinPixEventRuntime v3 binary blobs (`metadata=2`) into nested RDG/PIX pass paths (`Scene/BasePass`, `Scene/LumenGI`, etc.).
4. **Clean Detach (`asa_payload_detach`)**:
   - Disarms `CAPTURING_ACTIVE`, restores every patched COM vtable slot in reverse installation order, and clears global state before `FreeLibrary`.

## Pure Rust Parsers & Deduplication

- **DXBC / DXIL Container Parser (`parse_shader_container`)**: bounds-checked parser validating the 32-byte `DXBC` header, part offset table, and part payloads; extracts format (`dxil` vs `dxbc`), shader stage (`VS`, `PS`, `CS`, `MS`, `AS`, `GS`, `HS`, `DS`, `LIB`, raytracing stages), shader model (`major_minor`, e.g. `ps_6_6`), DXIL version, LLVM bitcode magic (`BC\xC0\xDE`), `SFI0` feature flags, embedded `RTS0` presence, and FIPS 180-4 SHA-256 content hash.
- **Root Signature Parser (`parse_root_signature_blob`)**: parses both `DXBC`-wrapped (`RTS0` part) and raw `RTS0` headers (`version`, `num_parameters`, `num_static_samplers`, `flags`, SHA-256).
- **Pipeline State Stream Decoder (`decode_pipeline_state_stream`)**: decodes Win64 `alignas(void*)` subobject streams honoring exact per-subobject inner struct alignments (`+4` for 4-byte aligned state structs, `+8` for 8-byte aligned pointer structs) and fails closed cleanly on truncated or unknown subobjects.
- **Deduplication (`CaptureStore`)**: content-addresses every shader blob by SHA-256, every serialized root signature by SHA-256, and every PSO by deterministic SHA-256 across its shaders + fixed-function state.

## Atomic Output Layout

On the closing `PresentChecked` of the captured frame, `flush_capture_atomic` writes:

```text
<ASA_CAPTURE_D3D12_OUT>/
├── shaders/
│   └── <sha256>.dxil      # Exact raw DXBC/DXIL container bytes (content-addressed)
├── rootsigs/
│   └── <sha256>.rts0      # Exact serialized D3D12 root signature bytes
└── manifest.json          # Written LAST via temp-file + sync_all + atomic rename
```

Because `manifest.json` is renamed into place strictly after every referenced `.dxil` and `.rts0` file is synced, downstream consumers (such as `ark-dxil-vk` and pass replay harnesses) never observe partial artifacts.

### `manifest.json` Schema (`schema_version: 1`)

- `frame_index`, `world_active`, `summary` (pass/draw/dispatch/mesh/indirect totals, unique shader/rootsig/PSO counts, dedup hit counts, `unresolved_pso_binds`).
- `shaders[]`: `sha256`, `path`, `format`, `stage`, `shader_model`, `dxil_version`, `byte_size`, `container_size`, `has_bitcode`, `bitcode_size`, `has_embedded_root_signature`, `feature_flags`, `parts`.
- `root_signatures[]`: `sha256`, `path`, `byte_size`, `wrapped_in_dxbc`, `version`, `num_parameters`, `num_static_samplers`, `flags`.
- `psos[]`: `pso_hash`, `kind` (`graphics`|`compute`|`mesh`), `root_signature_sha256`, `shaders` map, `rt_formats`, `dsv_format`, `sample_desc`, `blend`, `rasterizer`, `depth_stencil`.
- `passes[]`: ordered RDG/PIX pass timeline with `pass_index`, `name`, `path`, `depth`, per-op draw/dispatch counts, `pso_hashes`, `root_signature_hashes`, `rt_formats`, `dsv_format`, and ordered `events[]`.

## Verification

Offline verification runs on Windows MSVC (`-Dwarnings`) and Wine unit tests covering:
- FIPS 180-4 SHA-256 NIST vectors,
- opt-in env config & frame trigger state machine (`world_active` + explicit `ASA_CAPTURE_D3D12_FRAME_INDEX`),
- DXIL (`VS`/`PS`/`CS`/`MS`/`AS`), legacy DXBC (`SHEX`), and corrupt/out-of-bounds container rejection,
- DXBC-wrapped & raw `RTS0` root signature decoding,
- mixed-alignment D3D12 pipeline state stream subobject decoding & truncation/unknown handling,
- PIX ANSI / UTF-16LE / PIX3 binary event decoding,
- SHA-256 deduplication and idempotent atomic `manifest.json` + `.dxil` + `.rts0` disk flush.

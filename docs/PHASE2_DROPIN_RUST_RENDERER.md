# ASA Phase 2 live renderer

Set `ASA_RUST_RENDERER=1` when starting the hosted ASA client to observe and submit live world snapshots to `ark_renderer_host.dll`. Set `ASA_RENDERER_HOST_PATH` to the absolute path of the built DLL, or put it beside the executable. A process launched without the flag skips renderer setup.

The profiler verifies the executable on disk with `ark_ue_bridge::verify_pe64_file` and checks the in-memory prologues before requesting the loader's `BeginRenderingViewFamily` vtable observer. The loader owns the callback lease across payload reloads. The callback checks the GameThread ID, gets the current play world through UE, and accepts the single-view family only when it belongs to that world's render scene. It reads the LWC view origin and matrices, loaded levels, actor components and mesh, foliage, skeletal and light descriptors. Counts cover the components discovered through actor roots, child attachments and instance components. Skeletal counts include every recognized skeletal component, including player meshes.

The Layer-4 registry entry is `bridge.subsystem.renderer_3d`. With the process opt-in, change `ASA_RUST_RENDERER=0` or `1` in the file named by `ASA_OPT_OVERRIDE_FILE` to switch capture and Rust rendering during a session. The profiler applies the sidecar at a telemetry window boundary. Each eligible ON frame updates the camera, skeletal component descriptors, and cached mesh/light descriptors referenced by UE's end-of-frame dirty component arrays. Level actor-array headers determine which levels need discovery. Cold and changed-level discovery resumes across GameThread callbacks. The window requests one host submission. A dedicated render worker runs the Vulkan pass and readback while the profiler continues sampling game frames.

The JSONL reports scene counts, steady capture sample count, mean and maximum, discovery slice count and maximum, initial discovery CPU and elapsed times, submit time, GPU raster time, upload/readback wall time, and the render return code. Each complete record is written, synced and closed on its own handle so NTFS publishes the new file size.

## Cutover status

Live ABI 2 drives a persistent-cache 5-pass HDR Vulkan live renderer (`Pass 1` 2048×2048 directional PCF shadow map, `Pass 2` Cook-Torrance GGX PBR with live `ALandscape` early-Z terrain + resident `UTexture2D` BC1/BC2/BC3/BC7/BGRA8/RGBA8 albedo & alpha-tested foliage cutout, `Pass 3` depth-gated atmospheric sky & smooth C2 Perlin cumulus clouds, `Pass 4` depth-aware Beer-Lambert/Fresnel water surface with shoreline surf foam, `Pass 5` ACES filmic tonemapping). The host caches GPU vertex/index buffers (with dual near/far LODs, including one-time spatial vertex-clustered far LODs for single-LOD Nanite fallbacks) and resident textures across frames, runs `ark-simd` 8-wide AVX2+FMA frustum culling over persistent SoA ISM AABBs, and extracts 100% CPU-resident 16-bit terrain heightfields from `ULandscapeHeightfieldCollisionComponent` (`HeightfieldRef` `+0x768` -> `Chaos::FHeightField` `+0x30`). `ASA_RENDERER_RETAIN_MESH_CPU=1` retains `FStaticMeshVertexBuffer` normals/UVs and non-VT `UTexture2D` bulk mips alongside vertex positions/indices on the isolated test install.

UE still runs its original view family, native Slate draw and DXGI present. Remaining work for full swapchain cutover: Virtual Texture (`FVirtualTextureBuiltData` at `FTexturePlatformData + 0x28`, where cooked ASA rock/leaf atlases store `mips=0, vt != 0`) page/mip-tail decoding, GPU skinning (`BoneTransforms` + inverse bind matrices) and first-person arms, shadow-only behind-camera canopy casters for foreground beach shadows, native Slate alpha-preserving D3D12/Vulkan interop on the same adapter, resize-safe swapchain present, and per-frame vsync-paced submission instead of per-window sampling.

## Reproduce

```powershell
compute run --need local -- 'CARGO_TARGET_DIR=client/target cargo test --locked --manifest-path client/Cargo.toml --workspace'
compute run --need local -- 'CARGO_TARGET_DIR=client/target cargo build --locked --manifest-path client/Cargo.toml --release -p asa-client-loader -p asa-client-prof'
compute run --need local -- 'export CARGO_TARGET_DIR=crates/ark-renderer-host/target; cargo test --manifest-path crates/ark-ue-bridge/Cargo.toml --release; cargo build --manifest-path crates/ark-renderer-host/Cargo.toml --release'
compute status --fast
compute run --need rtx3070 -- 'bun client/crates/asa-client-prof/prove-renderer.ts'
```

The proof command stages its own test executable tree and save, starts the slim-install loopback proxy when required, and uses `ArkHiddenBench` for gameplay, window input and screenshot capture. It writes the JSONL, native screenshots, completed Vulkan readbacks and the paired window report under `.runs/renderer`. The same command accepts `--smoke` for one OFF and ON sample plus rollback, and `--plan` to check only the isolated tree. Its read-only `--inspect-layout <pid> <profile-jsonl>` mode verifies the live world, owning level and actor array on a hidden test client. `--close-run <pid>` closes an owned hidden test client.

## Phase 2A baseline on the RTX 3070

One `TheIsland_WP` session in `.runs/renderer/island-8Zg3fo`, 1920×1080, with Wave 10 tuning in both conditions. The capture toggled off, on, then back off while UE rendered the same beach. Across 14 checks the game had zero windows on the visible desktop. The session exited with code 0 and had zero crash reports, leftover client processes and test `VERSION.dll` files.

| Capture state | Windows | Mean FPS | Mean of window 1% lows | Mean local VRAM |
| --- | ---: | ---: | ---: | ---: |
| OFF | 3 | 39.13 | 22.39 | 6,437.8 MiB |
| ON | 4 | 42.47 | 21.39 | 6,241.7 MiB |
| OFF after rollback | 1 | 45.34 | 39.10 | 6,218.3 MiB |

World streaming and frame pacing were still settling over these short windows. These measurements verify the live observer and rollback. Both conditions use UE presentation.

ON windows submitted 2,159–2,160 static mesh components, 17,268 instanced batches with 611,101 instances, 90 skeletal components and 7 lights. Capture took 50.822–69.407 ms and `ark_host_submit_world` took 0.078–0.137 ms. The GameThread capture can still cause a hitch. In-game Rust render time is unavailable because the host returned `-6` for every ON window. The two PNGs show the native Slate hotbar and status HUD over the 3D scene.

The NTFS test signaled on all four records in 0.79–2.72 ms from write start through sync and notification. In the live session the watcher saw 14 window events with a 0.37 ms median and a 37.37 ms maximum from the writer timestamp. The separate-handle test verified both the bytes and length immediately after every write returned.

The Windows client workspace passed 90 tests, plus the explicit shipped-DLL loader test. The bridge passed 11 tests, including 36 hook prologues and 20 vtable slots on the installed executable. The host passed all 4 tests, including the separately run headless Vulkan fixture and the 41-frame zero-allocation proof. The fixture averaged 0.247 ms for CPU preparation with zero heap allocations.

## Phase 2B proof on the RTX 3070

The run in `.runs/renderer/island-fJiHbE` used the hidden `TheIsland_WP` save at 1920×1080. All 15 checks found zero windows on the visible desktop. The client exited with code 0 and left zero game processes and zero test `VERSION.dll` files.

The Phase 2A full capture took 50.822–69.407 ms. Phase 2B initial discovery took 6.623 s elapsed and 105.355 ms across its discovery slices. The longest callback in the cold window was 2.390 ms. A later level rebuild peaked at 3.764 ms. Across 796 steady capture frames the window means were 0.327–0.353 ms, with a 0.815 ms maximum. Submission took 0.256–0.405 ms.

Four live frames returned 0 on the NVIDIA GeForce RTX 3070 Vulkan adapter. GPU timestamps measured 52.144–58.109 ms for the pass. Upload and readback took 69.866–78.140 ms wall time. Each snapshot counted 2,159 static components, 17,268 ISM batches with 611,101 instances, 95 skeletal components and 7 lights. The diagnostic pass issued 187–188 draws containing 658 static instances, 96,650 ISM instances, and 17–18 skeletal bind poses per frame. Compare `renderer-rust-3.png` and `renderer-on.png` in that run directory. The rocks, trees and obelisk line up with the native camera. The Vulkan preview has diagnostic shading and visible gaps where UE renders terrain, water, materials and the first-person pose.

| Capture and Vulkan preview | Windows | Mean FPS | Mean of window 1% lows | Mean local VRAM | Mean GameThread time |
| --- | ---: | ---: | ---: | ---: | ---: |
| OFF | 3 | 46.91 | 34.47 | 6,479.7 MiB | 10.08 ms |
| ON | 4 | 45.16 | 28.71 | 6,444.9 MiB | 10.13 ms |
| OFF after rollback | 1 | 46.34 | 39.37 | 6,167.1 MiB | 10.46 ms |

Both conditions presented through UE. The combined application still recorded frames over 25 ms, with 82 OFF and 34 ON across the windows in the table. The per-callback measurements establish the extraction bound for this run. The FPS and VRAM measurements cover concurrent UE presentation and the sampled Vulkan preview.

Offline checks passed for the Windows client workspace (90 tests plus the shipped-DLL load), UE bridge (13), renderer host (5), and Vulkan renderer (8). The bridge test covers dirty transform refresh and streamed-level removal. The host CPU preparation and Vulkan culler retained their zero-allocation test coverage.

## Phase 2C proof on the RTX 3070

The run in `.runs/renderer/island-ZXNLe7` (`TheIsland_WP`, 1920×1080, hidden `ArkHiddenBench`, 0 visible desktop windows, exit code 0, 0 leftover `ArkAscended.exe` or `VERSION.dll`) proved `<6 ms` steady-state GPU raster on all steady frames while rendering real terrain, water, shadows, clouds, UVs/normals, and resident UE5 textures.

| Metric | Phase 2B (`island-fJiHbE`) | Phase 2C (`island-ZXNLe7`, steady frames 2–4) |
| --- | ---: | ---: |
| GPU raster (`render_ms`) | 52.144–58.109 ms | **5.643–5.697 ms** (8.831 ms cold frame 1) |
| Upload (`upload_ms`) | re-uploaded every frame | **0.576–1.213 ms** (237.7 ms cold cache fill; 0 static mesh/tex uploads steady) |
| AVX2 frustum cull (`cull_ms`) | unculled (all 96,650 ISM) | **5.993–10.842 ms** (119.3 ms cold ISM SoA build) |
| GameThread extract (`steady_mean_ms`) | 0.327–0.353 ms | **0.329–0.361 ms** (`0.326–0.485 ms` latest sample) |
| Drawn / total instances | 97,326 / 613,355 | **12,409–12,412 / 607,218–607,222** (98.0% culled) |
| Triangles submitted (`main` / `shadow`) | ~120M / 0 | **4.39M / 0.46M** across 285–286 draws |
| Live `ALandscape` tiles drawn / total | 0 / 0 | **52 / 108** (`ULandscapeHeightfieldCollisionComponent` Chaos 16-bit heightfields) |
| Persistent GPU mesh / texture cache | 0 / 0 | **793–795 meshes** (near+far LODs + terrain) / **16 unique `UTexture2D`s** (44 materials bound; 410/416 resolved albedo ptrs, remaining misses are cooked Virtual Textures `mips=0, vt != 0`) |
| Live water plane | none | `UWaterBodyComponent` / `UWaterMeshComponent` (`z = -14455.2 cm`, `cam_z = -14293.6 cm`) |
| Concurrent UE5 FPS / VRAM (ON windows) | 45.16 FPS / 6,444.9 MiB | **44.53 FPS / 6,609 MiB** (44.26 FPS / 6,159.8 MiB after rollback) |

Visual inspection comparing `.runs/renderer/island-ZXNLe7/renderer-rust-3.png` against `renderer-on.png` confirms pixel-aligned beach geometry, real `ALandscape` foreground sand and far grassy hills occluding buried rock undersides, rippling turquoise lagoon with shoreline surf foam, smooth C2 Perlin cumulus clouds framing the Red Obelisk, crisp alpha-cutout foreground palm fronds, PCF shadows, and live coastal wildlife.

Offline checks passed across all crates (126 total): Windows client workspace (90 tests + 1 shipped-DLL dynamic loader test), `ark-ue-bridge` (17 tests, including live PE64 verify, `FStaticMeshVertexBuffer` normals/UVs/sections, `u8` `EPixelFormat`, Chaos `FHeightField` 16-bit terrain extraction, and far-LOD decimation), `ark-vk-renderer` (11 tests, including headless RTX 3070 5-pass Vulkan render & C2-smooth sky regression), and `ark-renderer-host` (7 tests, including AVX2 reversed-Z frustum parity, e2e C-ABI pipeline, and zero-alloc CPU prep).

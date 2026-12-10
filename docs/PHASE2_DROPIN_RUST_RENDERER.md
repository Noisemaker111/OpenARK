# ASA Phase 2 live renderer

Set `ASA_RUST_RENDERER=1` when starting the hosted ASA client to observe and submit live world snapshots to `ark_renderer_host.dll`. Set `ASA_RENDERER_HOST_PATH` to the absolute path of the built DLL, or put it beside the executable. A process launched without the flag skips renderer setup.

The profiler verifies the executable on disk with `ark_ue_bridge::verify_pe64_file` and checks the in-memory prologues before requesting the loader's `BeginRenderingViewFamily` vtable observer. The loader owns the callback lease across payload reloads. The callback checks the GameThread ID, gets the current play world through UE, and accepts the single-view family only when it belongs to that world's render scene. It reads the LWC view origin and matrices, loaded levels, actor components and mesh, foliage, skeletal and light descriptors. Counts cover the components discovered through actor roots, child attachments and instance components. Skeletal counts include every recognized skeletal component, including player meshes.

The Layer-4 registry entry is `bridge.subsystem.renderer_3d`. With the process opt-in, change `ASA_RUST_RENDERER=0` or `1` in the file named by `ASA_OPT_OVERRIDE_FILE` to switch capture and Rust rendering during a session. The profiler applies the sidecar at a telemetry window boundary. Each eligible ON frame updates the camera, skeletal component descriptors, and cached mesh/light descriptors referenced by UE's end-of-frame dirty component arrays. Level actor-array headers determine which levels need discovery. Cold and changed-level discovery resumes across GameThread callbacks. The window requests one host submission. A dedicated render worker runs the Vulkan pass and readback while the profiler continues sampling game frames.

The JSONL reports scene counts, steady capture sample count, mean and maximum, discovery slice count and maximum, initial discovery CPU and elapsed times, submit time, GPU raster time, upload/readback wall time, and the render return code. Each complete record is written, synced and closed on its own handle so NTFS publishes the new file size.

## Cutover status

Live ABI 2 supports an optional offscreen Vulkan device. The host copies real resident position and index buffers from the static and skeletal render data, uses the captured LWC camera and world transforms, and draws real ISM batches from their native matrices. The pass shades the triangles using diagnostic colors and captured light descriptors. Skeletal meshes use bind-pose vertices, with camera-enclosing bind poses omitted from the preview. Assets with unavailable CPU buffers are skipped, and a frame with no usable geometry or a clear-only readback returns a GPU render error. The proof runner sets `ASA_RENDERER_RETAIN_MESH_CPU=1` to retain CPU buffers at the verified inline and streaming serializers on the isolated test install. That retention applies in both A/B conditions for the session. `ASA_RENDERER_FRAME_DIR` saves completed Rust frames as `renderer-rust-<frame>.png`.

UE still runs its original view family, native Slate draw and DXGI present. Full cutover needs renderer-owned asset lifetimes, a path for GPU-only geometry, Nanite and Landscape, material and lighting parity, and skin weights with the current pose and inverse bind matrices. Native Slate needs an alpha-preserving target and synchronized D3D12/Vulkan sharing on the same adapter, followed by resize-safe swapchain output. The offscreen pass currently runs once per telemetry window and uses the coarsest available CPU-resident LOD. Runtime component replacements inside an unchanged actor-array header and registration changes outside the observed dirty lists need dedicated lifecycle notifications.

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

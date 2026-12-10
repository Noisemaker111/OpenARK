# ASA Phase 2 live renderer

Set `ASA_RUST_RENDERER=1` when starting the hosted ASA client to observe and submit live world snapshots to `ark_renderer_host.dll`. Set `ASA_RENDERER_HOST_PATH` to the absolute path of the built DLL, or put it beside the executable. A process launched without the flag skips renderer setup.

The profiler verifies the executable on disk with `ark_ue_bridge::verify_pe64_file` and checks the in-memory prologues before requesting the loader's `BeginRenderingViewFamily` vtable observer. The loader owns the callback lease across payload reloads. The callback checks the GameThread ID, gets the current play world through UE, and accepts the single-view family only when it belongs to that world's render scene. It reads the LWC view origin and matrices, loaded levels, actor components and mesh, foliage, skeletal and light descriptors. Counts cover the components discovered through actor roots, child attachments and instance components. Skeletal counts include every recognized skeletal component, including player meshes.

The Layer-4 registry entry is `bridge.subsystem.renderer_3d`. With the process opt-in, change `ASA_RUST_RENDERER=0` or `1` in the file named by `ASA_OPT_OVERRIDE_FILE` to switch capture and Rust rendering during a session. The worker applies the sidecar at a telemetry window boundary. Each eligible ON frame updates the camera, skeletal component descriptors, and cached mesh/light descriptors referenced by UE's end-of-frame dirty component arrays. Level actor-array headers determine which levels need discovery. Cold and changed-level discovery resumes across GameThread callbacks. The window requests one host submission, and the profiler worker runs the Vulkan pass and readback outside the GameThread callback.

The JSONL reports scene counts, steady capture sample count, mean and maximum, discovery slice count and maximum, initial discovery CPU and elapsed times, submit time, GPU raster time, upload/readback wall time, and the render return code. Each complete record is written, synced and closed on its own handle so NTFS publishes the new file size.

## Cutover status

Live ABI 2 supports an optional offscreen Vulkan device. The host copies real resident position and index buffers from the static and skeletal render data, uses the captured LWC camera and world transforms, and draws real ISM batches from their native matrices. The pass shades the triangles using diagnostic colors and captured light descriptors. Skeletal meshes use their bind-pose vertices. Assets with unavailable CPU buffers are skipped, and a frame with no usable geometry or a clear-only readback returns a GPU render error. The proof runner can retain CPU buffers at the verified inline and streaming serializers on the isolated test install. That retention applies in both A/B conditions for the session. `ASA_RENDERER_FRAME_DIR` saves completed Rust frames as `renderer-rust-<frame>.png`.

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

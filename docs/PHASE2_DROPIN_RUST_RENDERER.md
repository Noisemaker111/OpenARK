# ASA Phase 2 renderer ingress

Set `ASA_RUST_RENDERER=1` when starting the hosted ASA client to observe and submit live world snapshots to `ark_renderer_host.dll`. Set `ASA_RENDERER_HOST_PATH` to the absolute path of the built DLL, or put it beside the executable. A process launched without the flag skips renderer setup.

The profiler verifies the executable on disk with `ark_ue_bridge::verify_pe64_file` and checks the in-memory prologues before requesting the loader's `BeginRenderingViewFamily` vtable observer. The loader owns the callback lease across payload reloads. The callback checks the GameThread ID, gets the current play world through UE, and accepts the single-view family only when it belongs to that world's render scene. It reads the LWC view origin and matrices, loaded levels, actor components and mesh, foliage, skeletal and light descriptors. Counts cover the components discovered through actor roots, child attachments and instance components. Skeletal counts include every recognized skeletal component, including player meshes.

The Layer-4 registry entry is `bridge.subsystem.renderer_3d`. With the process opt-in, change `ASA_RUST_RENDERER=0` or `1` in the file named by `ASA_OPT_OVERRIDE_FILE` to switch the ingress probe during a session. The worker applies the sidecar at a telemetry window boundary, and the next eligible callback honors the registry state. Each ON window requests one snapshot. The JSONL reports the capture stage, counts, extract and submit times, and the host's render return code. Each complete JSONL record is written, synced and closed on its own handle so NTFS publishes the new file size.

## Cutover status

The host DLL accepts the live descriptors at `ark_host_submit_world` using ABI 2. This mode creates no GPU device. `ark_host_render_frame` returns `HOST_ERR_PRESENT_UNAVAILABLE` and telemetry reports `render_ms: null`. UE runs its original view family, native Slate draw and DXGI present on every frame. The screenshots show native UE 3D and HUD while the Rust host receives the live snapshot.

The standalone renderer currently initializes procedural mesh, terrain and animation inputs and renders to an owned offscreen wgpu texture with synchronous readback. The ABI's Slate shared handle has no backend importer. Full cutover needs actual UE geometry, materials, skeletal poses and terrain input, plus an alpha-preserving native Slate target, a synchronized D3D12/Vulkan resource handoff on the same adapter, and a resize-safe swapchain output. This code therefore leaves the verified cleanup and Slate hooks available for the cutover stage. The blocker is missing engine/backend interop, with no driver import failure established.

## Reproduce

```powershell
compute run --need local -- 'CARGO_TARGET_DIR=client/target cargo test --locked --manifest-path client/Cargo.toml --workspace'
compute run --need local -- 'CARGO_TARGET_DIR=client/target cargo build --locked --manifest-path client/Cargo.toml --release -p asa-client-loader -p asa-client-prof'
compute run --need local -- 'export CARGO_TARGET_DIR=crates/ark-renderer-host/target; cargo test --manifest-path crates/ark-ue-bridge/Cargo.toml --release; cargo build --manifest-path crates/ark-renderer-host/Cargo.toml --release'
compute status --fast
compute run --need rtx3070 -- 'bun client/crates/asa-client-prof/prove-renderer.ts'
```

The proof command stages its own test executable tree and save, starts the slim-install loopback proxy when required, and uses `ArkHiddenBench` for gameplay, window input and screenshot capture. It writes the JSONL, two PNGs and the paired window report under `.runs/renderer`. The same command accepts `--plan` for the isolated tree smoke check. Its read-only `--inspect-layout <pid> <profile-jsonl>` mode verifies the live world, owning level and actor array on a hidden test client. `--close-run <pid>` closes an owned hidden test client.

## Proof on the RTX 3070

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

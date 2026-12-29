# OpenARK Client Offscreen GPU Benchmark

`blood-ark-client/gpu_bench.blood` measures reproducible end-to-end CPU+GPU frame time (`WgpuFfi.poll_wait()` per frame, monotonic `std.sys.Clock.now()`) on a fixed 1920x1080 offscreen HDR scene (`RGBA16Float` colour + `R32Float` depth) using real cooked ARK assets:

- **Cooked static mesh:** `Engine/Content/EngineMeshes/Sphere.uasset` (528 triangles, decoded by `ue4_mesh.blood`)
- **Stock TrueSKY volumetric clouds, sky & atmosphere:** all 13 passes of `gpu_truesky_encode` (`truesky_frame.blood` / `truesky_view_frame.blood`) driven by cooked `theisland.umap` weather (`TheIsland_LessFog_Manual`) and `Engine/Binaries/ThirdParty/Simul/Win64/shaderbin/*.fxo`
- **Camera & time of day:** fixed pose `(0, 0, 500)`, pitch `12°`, yaw `35°`, FOV `90°`, midday `12.0` hours
- **Cache state:** warm (`10` unmeasured warmup frames before `60` measured frames)

## How to run

```pwsh
cd blood-ark-client
blood test gpu_bench_tests.blood --show-output
```

## Baseline (2026-12-29, NVIDIA GeForce RTX 3070, Windows)

| Metric | Value |
|---|---|
| Adapter | NVIDIA GeForce RTX 3070 |
| Resolution | 1920 x 1080 (`RGBA16Float` + `R32Float`) |
| Warmup / Measured | 10 / 60 frames (`WgpuFfi.poll_wait()` per frame) |
| Mean frame time | 2.00 ms (499.5 FPS) |
| p50 frame time | 1.96 ms (511.5 FPS) |
| p95 frame time | 2.22 ms |
| p99 frame time | 2.39 ms |
| Min / Max | 1.71 ms / 2.45 ms |

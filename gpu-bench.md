# OpenARK Client Offscreen GPU Benchmark

`blood-ark-client/gpu_bench.blood` measures reproducible end-to-end CPU+GPU frame time (`WgpuFfi.poll_wait()` per frame, monotonic `std.sys.Clock.now()`) on a fixed 1920x1080 offscreen full cooked ARK Island HDR scene (`RGBA16Float` colour + `R32Float` clip-space depth + `Depth32Float` hardware Z-buffer) using real cooked ARK assets:

- **Cooked Island terrain:** `ShooterGame/Content/Maps/TheIslandSubMaps/LandscapeSublevel.umap` (131,072 triangles, 257x257 heightfield patch decoded by `load_island_landscape_patch` in `umap_world.blood`)
- **Cooked dino skeletal mesh:** `ShooterGame/Content/PrimalEarth/Dinos/Raptor/Raptor.uasset` (21,959 triangles, decoded by `decode_skeletal_mesh` in `ue4_skel.blood`, grounded on the Island heightfield)
- **Cooked environment static meshes:** `ShooterGame/Content/PrimalEarth/Environment/Caves/Meshes/SM_Rock_03_Cheaper.uasset` and `SM_Rock_04_Cheaper.uasset` (8,928 triangles, decoded by `decode_static_mesh` in `ue4_mesh.blood`)
- **Stock TrueSKY volumetric clouds, sky & atmosphere:** all 13 passes of `gpu_truesky_encode` (`truesky_frame.blood` / `truesky_view_frame.blood`) driven by cooked `theisland.umap` weather (`TheIsland_LessFog_Manual`) and `Engine/Binaries/ThirdParty/Simul/Win64/shaderbin/*.fxo`, reading the real rasterized `R32Float` scene depth for pixel-exact cloud/sky occlusion
- **Camera & time of day:** fixed pose 3.5 m above real Island terrain at `(0, 200000)` UE coordinates, yaw `0°`, pitch `+4°`, FOV `90°`, midday `12.0` hours
- **Cache state:** warm (`10` unmeasured warmup frames before `60` measured frames)
- **Pixel readback proof:** reads back the final 1920x1080 `RGBA16Float` frame and verifies non-blank blue midday sky/clouds (`RGB = 0.512, 0.646, 0.882`), lit Island terrain/foreground (`RGB = 0.082, 0.115, 0.093`), lit hero/dino region (`5,238` non-zero samples), and `0` NaN/Inf pixels

## How to run

```pwsh
cd blood-ark-client
blood test gpu_bench_tests.blood --show-output
```

## Full-Scene Cooked Island Baseline (2026-12-29, NVIDIA GeForce RTX 3070, Windows)

| Metric | Value |
|---|---|
| Adapter | NVIDIA GeForce RTX 3070 |
| Resolution | 1920 x 1080 (`RGBA16Float` + `R32Float` + `Depth32Float`) |
| Scene geometry | 161,959 triangles (131,072 terrain + 21,959 Raptor + 8,928 rocks) + 13-pass TrueSKY |
| Warmup / Measured | 10 / 60 frames (`WgpuFfi.poll_wait()` per frame) |
| Mean frame time | 1.86 ms (538.4 FPS) |
| p50 frame time | 1.83 ms (546.1 FPS) |
| p95 frame time | 2.22 ms |
| p99 frame time | 2.24 ms |
| Min / Max | 1.49 ms / 2.28 ms |
| Pixel readback (`RGBA16Float`) | Sky `(0.512, 0.646, 0.882)`, Terrain/FG `(0.082, 0.115, 0.093)`, `0` NaN/Inf |

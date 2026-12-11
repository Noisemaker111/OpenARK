# Architectural Hack & Fake-PASS Audit (GPT-6.2 Sol)

Read-only source audit of ASA `9cc3cf1` (`asa-render`) and ASE `9f1e311` (`ark-render`) by `gpt-6.2-sol` (`xhigh`) on 2026-12-10.

> **Core Diagnosis:** The release blockers are the **material execution boundary**, the **scene capture boundary**, and the **proof boundary**. The host can render a plausible substitute and then use its own substitute as evidence of native parity. For each replacement below, a pass should become eligible for cutover only after it has the engine data it needs and a same-frame differential against native output.

## P0 Architectural Hacks (8)

1. **The material bridge guesses what a shader does from what its inputs are called.**
   - ASA scores names and formats, deduplicates parameters by lowercase name, and collapses the result into a fixed PBR descriptor. The live backend binds four texture roles. The fragment shader supplies white for the subsurface sample and base-color alpha for the separate opacity input. Custom UVs, material layers with repeated parameter names, vertex-color blends, independently packed masks (e.g., dino `ColorizationMask`), and arbitrary graph expressions look wrong even with every texture resident. The live path also drops translucent materials at classification.
   - **Replacement:** Capture each draw's resolved shader permutation, vertex factory, uniform-expression buffers, SRVs, samplers, and render state. Translate supported shader bytecode (`DXIL`/`DXBC` -> SPIR-V) into the Vulkan pipeline from those bindings. Keep the native pass when a permutation or resource is unsupported. Prove coverage, depth, G-buffer channels, and emissive against the native draw.
   - **Citations:** `crates/ark-material-bridge/src/classifier.rs:1123`, `classifier.rs:1219`, `crates/ark-renderer-host/src/live/cache_tex.rs:2152`, `crates/ark-vk-renderer/src/live/resources.rs:1277`, `crates/ark-vk-renderer/src/live.wgsl:724`.

2. **Landscape is rebuilt as a collision or heightmap mesh wearing an Island material.**
   - ASA truncates weightmap allocations at 8, normalizes weights, assigns all-zero texels to layer 0, and folds into 4 semantic channels painted by procedural sand, pebbles, tropical grass, and ochre cliff (snow and unknown layers share rock's channel). ASE uses layer-name hashes, editor debug colors, and `layer_index % 4`.
   - **Replacement:** Consume the visible landscape draw or Nanite landscape primitive with per-view LOD, height/XY offsets, visibility holes, original weightmap bindings, layer graph, and RVT resources. Compare tile coverage, depth, and evaluated material outputs per view.
   - **Citations:** `crates/ark-ue-bridge/src/live_mesh/landscape.rs:296`, `686`, `1127`, `1352`, `crates/ark-vk-renderer/src/live.wgsl:1053`, `crates/ark-renderer-host/src/live/ase_parity.rs:1102`.

3. **Landscape clutter is a second, synthetic population.**
   - Selects masks by grass-type name, seeds scatter with a component address, merges varieties, caps at 16 rules / 1,536 instances per tile, clamps cull distances to 65 m, and scans a capped grid in row order with Halton/SplitMix.
   - **Replacement:** Ingest the published Landscape Grass/HISM instance buffers (transforms, random/custom data, per-view cull/fade state, instance generations). Verify instance IDs, transforms, and draw coverage across cell reloads.
   - **Citations:** `crates/ark-renderer-host/src/live/mod.rs:1907`, `2914`, `crates/ark-ue-bridge/src/live_mesh/landscape.rs:2394`.

4. **Nanite decodes real clusters and then substitutes its own visibility and LOD policy.**
   - Host chooses CPU hierarchy cuts against per-mesh triangle limits, an error ladder, and a process-wide VRAM budget; switches near/far at fixed distances; vertex-cluster decimates classic meshes with name exemptions.
   - **Replacement:** Consume native per-view cluster visibility, hierarchy, streaming residency, material ranges, and instance data (or translate native GPU selection/raster). For classic meshes, use actual selected LOD and section draws.
   - **Citations:** `crates/ark-renderer-host/src/live/cache_mesh.rs:45`, `611`, `755`, `900`, `cull_static.rs:444`.

5. **Textures cross the bridge as one mip with a generic sampler.**
   - Live texture uploads only one mip and all slots share a generic repeat/linear/4x-aniso sampler; CPU VT fills partial high mips with coarse data or leaves holes; compression format guesses VT layer meaning.
   - **Replacement:** Transfer actual texture view and sampler descriptors, authored mip chains and resident ranges, and VT/RVT page tables, physical layers, producer generations, and feedback.
   - **Citations:** `crates/ark-renderer-host/src/live/cache_tex.rs:2395`, `crates/ark-ue-bridge/src/live_mesh/material_vt.rs:2046`, `crates/ark-vk-renderer/src/live/resources.rs:570`, `1724`.

6. **Game-thread discovery substitutes for the render scene and can keep presenting stale state.**
   - Unchanged actor-array header treated as unchanged membership; ignores dirty components without slots; ASE scans only appended tail; ASA skips UE 3D during discovery by submitting fresh camera over stale scene; interop reuses `last_camera`.
   - **Replacement:** Subscribe at render-proxy registration/update/removal with stable IDs and generations. Submit an immutable per-view-family packet tying camera, visibility, scene epoch, and resource generations to the same frame before skipping native work.
   - **Citations:** `crates/ark-ue-bridge/src/live_scene.rs:1194`, `1682`, `ark-render/crates/ark-render/src/host_bridge/extract.rs:3090`, `client/crates/asa-client-prof/src/renderer.rs:810`, `crates/ark-renderer-host/src/live/mod.rs:1296`.

7. **Slate is intercepted at D3D12 render-target binding and reconstructed from one color/alpha image.**
   - Tracked RTV handle match supplies no Slate pass identity, PSO format, blend/write-mask contract, or frame ownership; modes 2/3 infer coverage from RGB/alpha thresholds.
   - **Replacement:** Give Vulkan ownership of producing the scene image, then return the completed image to UE at its native scene-to-Slate boundary so unmodified Slate/UMG draws blend natively over the swapchain target. *(In flight in Track 25.)*
   - **Citations:** `client/crates/asa-client-prof/src/cutover.rs:325`, `1373`, `2103`, `crates/ark-vk-renderer/src/live.wgsl:1748`.

8. **ASE currently has a parallel render and a present observer.**
   - Backbuffer index increments a counter, discards `on_present_begin` decision, calls native `Present`, view-family hook runs host render AND original UE rendering, absent `ARKP` silently downgrades.
   - **Replacement:** Generate both clients and host from one versioned, capability-negotiated schema. Synchronize the actual acquired D3D11 image with Vulkan before native Slate/Present with a frame receipt.
   - **Citations:** `ark-render/crates/ark-render/src/host_bridge/mod.rs:178`, `484`, `570`, `abi.rs:648`, `asa-render/crates/ark-renderer-host/src/live/ase_parity.rs:304`.

## P1 Biome/Mod-Breaking Heuristics (7)

1. **Name-dependent rock, bark, foliage, and obelisk treatments** (`WARM_ISLAND_SANDSTONE_TINT`, shared-rock triplanar trigger, bark sibling borrowing, `obelisk` base-tex suppression & fake emissive, sandstone fallback on smooth/untextured surfaces). `cache_tex.rs:632,667,2320,2800`, `live.wgsl:754,863`.
2. **Three competing name-scoring material classifiers** (`material_vt.rs:199`, `cache_tex.rs:147,781`, `classifier.rs:1273`, `ark-render/extract.rs:1724,2618`) with hardcoded `Ripple_Sheet`/`TipPos`/`Heightmap`/suffix rules.
3. **Name- and fixed-distance culling** (`proxy`/`decal`/`spline`/`hlod`/`impostor`/`coral`/`kelp`, guessed ISM cull distances, fixed shadow/landscape LOD). `cache_mesh.rs:1312`, `cache_tex.rs:3038`, `cull_static.rs:426`, `cull_ism.rs:40`, `live/mod.rs:74`.
4. **Per-component material & skeletal shortcuts** (slot-0-only override, `FPV`/`arms`/`hands` naming, 120 m palette drop, 4-joint cap, `cam_dist < 130 cm` = 1P skin). `cull_static.rs:192`, `skinning.rs:101,131`, `cache_mesh.rs:1153`, `ase_parity.rs:2245`, `live.wgsl:738`.
5. **Single global water plane synthesized from terrain** (`landscape_min_z + 250 cm`, downward rays only, fixed lagoon color/waves/foam — breaks rivers, lakes, caves, underwater). `live_scene.rs:1160`, `live/mod.rs:1005,1565,1739`, `live.wgsl:1482,1533`.
6. **Outdoor-beach lighting & volume selection** (sun index 0 positive elevation, brightest skylight, fog density clipped at 0.5, single unbound non-water PP volume, daylight defaults on zero/black). `live_scene.rs:1466,1545,1620`, `live/mod.rs:3170`, `ark-vk-renderer/src/live/mod.rs:231`.
7. **Permanent synthetic 36 km cloud weather system** (generated Perlin-Worley + repeating map starting at camera `[0,0]` with Island-calibrated sun energy regardless of real cloud material/weather). `live_scene.rs:645`, `ark-vk-renderer/src/live/mod.rs:714`, `passes.rs:73,562`, `volumetric_clouds.wgsl:195,320`.

## P2 Fudge Factors & Fake-PASS Loopholes (9)

1. **Shader mutates lighting AFTER `E006` compares it** (`effective_sun_intensity` compresses >4.0 -> 4.91, warm RGB multipliers, asymmetric `sun_adapt_ev`, fog density compression + 2.2/0.74 caps, single falloff for spot lights). `live.wgsl:467,738,829,1729`, `ark-vk-renderer/src/live/mod.rs:451`.
2. **Visually tuned substitutes for GI, sky, shadows, wind, AO, AA, bloom, tonemap.** `live.wgsl:449,536,581,1571,1610`, `passes.rs:48`.
3. **`E002`/`E003` certify wrong textures or neutral fallback binds** (`Mapped` means upload/tint/obelisk exemption; normal/ORM dims inferred from albedo with 256 px floor; non-VT source dims copied from decoded dims; bind-group inserts neutral views while keeping flags; `E003` severe mip check only runs if producer declared degradation — **exact `MI_Shared_Rocks` false-PASS bug**). `live/mod.rs:2269,2284,2430,2852`, `resources.rs:1277`, `rules.rs:465`.
4. **`E004`/`E005` circular references** (`RealUeWeightmap` ignores `used_fallback_weights`; `ue_foliage_instances` reads host's own capped scatter output). `live/mod.rs:1801,1857,1965,2494`, `ase_parity.rs:1756`, `rules.rs:653`.
5. **`E001`/`E008` measure struct/comment metadata instead of draws** (1 streamable page = `NaniteLeafPages` unconditional PASS; tangents inferred from `size_of::<LiveVertex>()`; `detect_wgsl_normal_y_convention` accepts comments; host hardcodes both sRGB audit flags `true`). `cache_mesh.rs:371`, `rules.rs:254`, `live/mod.rs:2077,2142,2637,2755`.
6. **`E006` rewrites ground truth & omits environment** (overwrites UE cloud bottom with Vulkan fallback; 10 scalars with no presence flags; export drains newer staged scene). `live/mod.rs:2066,2529`, `host_abi.rs:190`, `rules.rs:751`, `cabi.rs:1150`.
7. **`E007` accepts one historical counter** (invents `DedicatedRgba8Redirect` without client telemetry; cumulative counter passes any positive value). `live/mod.rs:2585`, `cutover.rs:1415,2145`, `rules.rs:931`.
8. **Proof runner succeeds with missing evidence or lint errors** (missing arrays deserialize empty -> `PASS`; `prove-renderer.ts` invokes `ark-render-lint check` without `--strict`; default map `TheIsland_WP`; synthetic mod archetypes; zero same-frame pixel/pass differential). `audit.rs:16`, `rules.rs:202`, `main.rs:89`, `prove-renderer.ts:113,538`, `parity.rs:20`, `mod_compat.rs:522`, `ark-render/snapshot.rs:553`.
9. **Offset & timing proofs narrower than labels** (`verify-offsets` counts private fields as documented; render-graph sub-5 ms test sums assigned budgets instead of matched GPU timestamps). `ue5_scene_truth.rs:2341`, `renderer.rs:658`, `cutover.rs:106`, `render_graph.rs:564,656`.

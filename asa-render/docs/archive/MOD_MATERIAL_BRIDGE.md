# Universal "Black-Box" UE5 Material & Workshop Mod Bridge (`ark-material-bridge`)

`crates/ark-material-bridge` is a standalone, `#![forbid(unsafe_code)]`, deterministic Rust crate that translates **any** Unreal Engine 5 `UMaterialInterface` / `UMaterialInstance` / `FMaterialResource` snapshot — whether base ASA, DLC biomes, or unseen Steam Workshop mods — into:

1. A standardized **7-channel bindless PBR texture binding set**:
   - `Albedo`, `Normal`, `ORM`, `Emissive`, `Subsurface`, `DetailNormal`, `AlphaMask`
2. A compact, GPU-aligned **144-byte** (`align(16)`, zero implicit padding) `#[repr(C)]` [`UniversalMaterialGpu`](../crates/ark-material-bridge/src/descriptor.rs) descriptor for WGSL `var<storage, read>` buffers
3. A drop-in WGSL evaluation library ([`universal_pbr.wgsl`](../crates/ark-material-bridge/src/universal_pbr.wgsl)) verified offline by `naga 30.0.2` for syntax, types, strict derivative/sampling uniformity, and exact Rust↔WGSL byte-offset parity

Zero hardcoded map/mod allowlists. Zero shader permutations for ORM packing or missing tangents.

---

## 1. Universal Black-Box Pipeline

```
UMaterialInterface / UMaterialInstance chain (Track A `material_vt.rs`)
        │
        ▼
RawUeMaterialSnapshot (src/schema.rs)
  • blend_mode, shading_model, two_sided, opacity_mask_clip
  • parent_chain names + depth-tagged static switches, scalars, vectors, double-vectors, texture slots
        │
        ▼
translate_material() — Multi-Signal Semantic Inference Engine (src/classifier.rs)
  1. Canonical CamelCase / Acronym / UE-path tokenization (`RoughMetalAO_Map` -> `["rough","metal","ao","map"]`)
  2. Child-shadows-parent resolution (`chain_depth` ascending, order-independent deterministic tie-breaking)
  3. StaticSwitchParameter gating (`UseNormal`, `UseEmissive`, `UseORM`, `UseWorldAligned`, `UseWind`, ...)
  4. Multi-signal 7-channel texture scoring (parameter semantics + asset suffix + pixel format + sRGB/linear + BC5/BC4/BC6H + placeholder rejection + multi-layer VT auto-routing)
  5. Automatic `OrmChannelSwizzle` deduction (`ORM`, `ORD`, `MRAO`, `RMO`/`RMA`, `SRM`, single-channel `BC4`/`G8`)
  6. Strict `sanitize_f32` clamping (zero NaN, zero ±Inf, canonical `+0.0`)
        │
        ▼
TranslatedMaterial + MaterialTableBuilder (src/descriptor.rs)
  • Deterministic 64-bit FNV-1a deduplication with collision-safe bit-equality check
  • O(1) `material_key -> MaterialSlot(u32)` lookup
  • Zero-unsafe `to_gpu_bytes()` -> `wgpu::Queue::write_buffer`
        │
        ▼
WGSL Universal PBR Evaluator (src/universal_pbr.wgsl)
```

### Multi-Signal Rules (Why Unseen Workshop Mods Just Work)

| Signal | Example Unseen Mod Input | Inferred Meaning |
| --- | --- | --- |
| Boundary-safe tokenization | `T_WarmBorder_Cliff_D` | `"warm"` ≠ `_arm`, `"border"` ≠ `_ord` → routes cleanly to `Albedo` |
| Ordered word swizzle | `RoughMetalAO_Map` | `rough < metal < ao` → `OrmChannelSwizzle::Rmo` (R=Rough, G=Metal, B=AO) |
| Format-first normal detection | `TexSlot_B` (`PF_BC5`, linear) | Automatically routed to `Normal` with `NORMAL_IS_BC5` even with opaque param name |
| Single-channel linear maps | `RoughnessMap` (`PF_BC4`) | `OrmChannelSwizzle::SingleChannelRoughness` (R=Rough, AO=1, Metal=Fallback) |
| World-aligned cm units | `WorldScale_CM = 250.0` | `TRIPLANAR_WORLD_ALIGNED` + `triplanar_world_scale = 100.0 / 250.0 = 0.4` repeats/m |
| Mod semantic synonyms | `Custom_Diff_Tex`, `ModNormMap`, `GlowTint`, `LeafBacklight`, `SwayAmount`, `Crystal_Opacity` | Routed to Albedo, Normal, Emissive RGB, Subsurface RGB, Wind WPO, AlphaMask/Clip |
| Engine placeholder rejection | `T_Default_BC`, `FlatNormal`, `T_Default_Emissive` | Ignored so master-material placeholders never steal real channels |
| Multi-layer Virtual Textures | `VT_IslandRock_BC` (`[Bc7, Bc5, Bc1]`) | Layer 0 → Albedo, Layer 1 → Normal (`NORMAL_IS_BC5`), Layer 2 → ORM |

---

## 2. `UniversalMaterialGpu` Struct Layout (`144` Bytes, `align(16)`)

Every field is a 16-byte `vec4` lane with **0 bytes of implicit padding**. Verified both at compile time in Rust (`const _: () = assert!(...)`) and offline against `naga`'s WGSL IR (`wgsl_universal_material_gpu_matches_rust_layout_byte_for_byte`).

| Byte Offset | Rust Field (`#[repr(C, align(16))]`) | WGSL Field | Lanes (`x, y, z, w`) |
| --- | --- | --- | --- |
| `0..16` | `tex_primary: [u32; 4]` | `vec4<u32>` | `[albedo_idx, normal_idx, orm_idx, emissive_idx]` (`0xFFFFFFFF` = unbound) |
| `16..32` | `tex_secondary: [u32; 4]` | `vec4<u32>` | `[subsurface_idx, detail_normal_idx, alpha_mask_idx, blend_u8 \| (shading_u8 << 8)]` |
| `32..48` | `flags_and_swizzle: [u32; 4]` | `vec4<u32>` | `[feature_flags, orm_swizzle_packed, vt_layers_u8x4, content_hash_lo]` |
| `48..64` | `base_color_alpha_clip: [f32; 4]` | `vec4<f32>` | `[tint_r, tint_g, tint_b, opacity_mask_clip]` |
| `64..80` | `pbr_scalars: [f32; 4]` | `vec4<f32>` | `[roughness, metallic, ao, normal_strength]` |
| `80..96` | `emissive_color_intensity: [f32; 4]` | `vec4<f32>` | `[emissive_r, emissive_g, emissive_b, emissive_intensity]` |
| `96..112` | `subsurface_color_strength: [f32; 4]` | `vec4<f32>` | `[sss_r, sss_g, sss_b, subsurface_strength]` |
| `112..128` | `detail_triplanar_wind: [f32; 4]` | `vec4<f32>` | `[detail_uv_scale, detail_normal_strength, triplanar_world_scale, wind_wpo_strength]` |
| `128..144` | `coat_wetness_uv: [f32; 4]` | `vec4<f32>` | `[clear_coat, clear_coat_roughness, wetness_response, uv_tiling_scale]` |

### `MaterialFeatureFlags` Bit Positions (`flags_and_swizzle.x`)

| Bit | Constant | Purpose |
| --- | --- | --- |
| `0` | `HAS_ALBEDO_TEX` | Sample bindless albedo channel |
| `1` | `HAS_NORMAL_TEX` | Perturb geometric normal with tangent/triplanar normal map |
| `2` | `HAS_ORM_TEX` | Unpack AO/Roughness/Metallic via `flags_and_swizzle.y` |
| `3` | `HAS_EMISSIVE_TEX` | Modulate emissive tint & HDR boost by emissive texture |
| `4` | `HAS_SUBSURFACE` | Enable wrap lighting + backlit subsurface transmission |
| `5` | `TWO_SIDED_FOLIAGE` | Two-sided foliage normal flip + backlit canopy transmission |
| `6` | `ALPHA_MASKED` | Clip/discard against `opacity_mask_clip` |
| `7` | `TRIPLANAR_WORLD_ALIGNED` | World-space triplanar UV & UDN normal projection |
| `8` | `WIND_WPO` | Vertex-stage wind gust + leaf flutter offset |
| `9` | `DETAIL_NORMAL` | Secondary micro-detail normal blended via UDN |
| `10` | `CLEAR_COAT` | Dual-lobe clear-coat specular (`obsidian`, wet chitin, lacquer) |
| `11` | `UNLIT` | Bypass direct/ambient lighting (`albedo + emissive`) |
| `12` | `WETNESS_RESPONSE` | Dynamic rain/shore darkening & roughness smoothing |
| `13` | `HAS_SUBSURFACE_TEX` | Modulate subsurface color by dedicated SSS texture |
| `14` | `HAS_ALPHA_MASK_TEX` | Read alpha mask from dedicated `alpha_mask` channel (`R`) |
| `15` | `TWO_SIDED` | Flip back-facing normals toward view vector |
| `16` | `NORMAL_IS_BC5` | Reconstruct unit tangent-space `Z` from 2-channel BC5 `RG` |
| `17` | `ALPHA_TO_COVERAGE` | Mip-sharpened `fwidth` + interleaved-gradient-noise alpha coverage |
| `18` | `TRANSLUCENT` | Route draw call to translucent/additive/modulate pass |
| `19` | `DETAIL_NORMAL_IS_BC5` | Reconstruct unit `Z` on detail normal map |

### `OrmChannelSwizzle` Encoding (`flags_and_swizzle.y`)

Packed as `ao_nibble | (rough_nibble << 4) | (metal_nibble << 8) | (tag << 12)` where each 4-bit source nibble is:
`0=R`, `1=G`, `2=B`, `3=A`, `4=Const0`, `5=Const1`, `6=FallbackScalar`.

Supported out of the box with zero shader permutations: `Orm`, `Ord`, `Mrao`, `Rmo` (`RMA`/`RoughMetalAO`), `Srm`, `SingleChannelRoughness` (`BC4`), `SingleChannelMetallic`, `SingleChannelAo`.

---

## 3. WGSL Entry Points & Functions (`src/universal_pbr.wgsl`)

All functions maintain strict WGSL uniformity (evaluating `dpdx`/`dpdy`/`fwidth` and planar samples unconditionally before non-uniform branches):

- **Vertex stage:**
  - `eval_wind_wpo(world_pos, vertex_height_weight, wind_strength, time_sec, wind_dir) -> vec3<f32>`
- **Normal & Detail & Triplanar:**
  - `decode_tangent_normal(tex_sample, is_bc5, strength) -> vec3<f32>`
  - `blend_detail_normal_udn(base_n, detail_n, weight) -> vec3<f32>`
  - `apply_tangent_normal(n_world, tangent_world, p_world, uv, ts_normal) -> vec3<f32>` (auto-switches to MikkTSpace screen-space cotangent frame when `length(tangent_world.xyz) <= 0.5`)
  - `triplanar_blend_weights(n_world, sharpness) -> vec3<f32>`
  - `sample_triplanar_rgba(tex, smp, world_pos, n_world, world_scale) -> vec4<f32>`
  - `sample_triplanar_normal_world(tex, smp, world_pos, n_world, world_scale, is_bc5, strength) -> vec3<f32>`
- **ORM / Alpha / Surface / PBR Lighting:**
  - `unpack_orm_swizzle(orm_sample, packed_swizzle, fallback_ao, fallback_rough, fallback_metal) -> vec3<f32>`
  - `eval_alpha_mask(alpha, clip_threshold, flags, pixel_pos) -> vec2<f32>`
  - `assemble_universal_surface(...) -> UniversalPbrSurface`
  - `eval_universal_pbr_lighting(surf, flags, view_dir, light_dir, light_color, ambient_color, global_wetness) -> vec3<f32>`

---

## 4. Wiring into Track A (`material_vt.rs` / `cache_tex.rs`) & `ark-vk-renderer`

### Step A — Build `RawUeMaterialSnapshot` from `ark-ue-bridge` (`material_vt.rs`)
During the cold-load parent-chain walk in `resolve_material_pbr`:
1. Map `BlendModeKind` → `UeBlendMode` (`from_ue_raw`) and `ShadingModelKind` → `UeShadingModel` (`from_ue_raw`).
2. Push each `StaticSwitchParameter` (`chain_depth = depth`), `ScalarParameterValue`, `VectorParameterValue`, `DoubleVectorParameterValue`, and `TextureParameterValue` (`TextureSlot` with `pixel_format`, `TextureCompression::from_ue_raw(comp)`, `srgb`, `width`, `height`, and `vt_layers` from `read_texture2d_vt_info`) into a `RawUeMaterialSnapshot`.
3. Push `ReferencedDefaultTextures` entries with `param_name = ""` and `chain_depth = u8::MAX`.
4. Call `ark_material_bridge::translate_material(&snapshot)`.

### Step B — Populate `PbrChannelCache` (`ark-renderer-host/src/live/cache_tex.rs`)
1. Upload each `Some(ch)` in `translated.channels` (`albedo`, `normal`, `orm`, `emissive`, `subsurface`, `detail_normal`, `alpha_mask`) using `ch.texture_id` and `ch.vt_layer` to obtain its `BindlessTextureIndices`.
2. Patch the indices into `let gpu = translated.gpu_with_bindless(indices);` and deduplicate via `material_table.insert(mat_ptr, gpu) -> MaterialSlot`.
3. Upload `material_table.to_gpu_bytes()` into the GPU storage buffer (`@binding(N) var<storage, read> materials: array<UniversalMaterialGpu>`) whenever `material_table.table_hash()` changes.

### Step C — Evaluate in `ark-vk-renderer/src/live.wgsl`
1. Prepend `ark_material_bridge::UNIVERSAL_PBR_WGSL` when compiling the renderer shader module.
2. Pass `mat_slot: u32` per instance/draw, fetch `let mat = materials[mat_slot];`, invoke `eval_wind_wpo` in the vertex shader when `MAT_FLAG_WIND_WPO` is set, and call `assemble_universal_surface` + `eval_universal_pbr_lighting` in the fragment shader.

---

## 5. Offline Verification Command

```powershell
$env:CARGO_TARGET_DIR = "crates/ark-material-bridge/target"
$env:RUSTFLAGS = "-D warnings"
cargo test --manifest-path crates/ark-material-bridge/Cargo.toml
```

Verifies:
- `#![forbid(unsafe_code)]` + `-D warnings` clean build
- `naga 30.0.2` full WGSL parse + `ValidationFlags::all()` + `Capabilities::all()`
- Automated Rust↔WGSL byte-offset & 144-byte span parity across all 9 `vec4` fields, 20 feature flags, and 7 swizzle source codes
- 26-archetype Black-Box Mod Compatibility Suite (18 base/DLC UE5 archetypes + 8 synthetic unseen Workshop mod materials), order-independence, zero NaN/Inf, and `MaterialTableBuilder` deduplication

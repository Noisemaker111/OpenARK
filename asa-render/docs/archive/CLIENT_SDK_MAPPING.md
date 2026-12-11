# Client SDK Mapping & Automated Render-Struct Verification (`ArkAscended.exe`, UE 5.8.3)

This document maps how `asa-render` eliminates manual hex-offset hunting for **both** reflected UE 5.8.3 `UObject` classes and non-reflected C++ rendering structs on `ArkAscended.exe` (`ARK 98.15`, `TS=0x8B49AECB`, `SizeOfImage=0x0EE8_1000`, `EntryRVA=0x0A6E_388C`).

---

## 1. Unified Reflection Dumper (`crates/asa-sdk-dump`)

Server (`crates/asa-payload`) and client (`client/crates/asa-client-prof`) share one probe-guarded (`ReadProcessMemory(GetCurrentProcess(), ...)`) UE 5.8.3 reflection walker in `crates/asa-sdk-dump/`.

### Verified `ArkAscended.exe` (`0x8B49AECB`) Global RVAs

Locked in `asa_sdk_dump::CLIENT_98_15_CONFIG` and machine-verified offline by `asatool verify client`:

| Global | RVA | Instruction Anchor (`ArkAscended.exe`) | Verified Value |
| --- | --- | --- | --- |
| `GUObjectArray` (`ObjObjects.Objects`) | `0x0DA3_F740` | `0x053D_1132` (`mov rax, [rip+...]`) | `FUObjectItem**` |
| `GUObjectArray.NumElements` | `0x0DA3_F748` | `0x053D_1119` (`cmp eax, [rip+...]`) | `i32` (`+0x08`) |
| `GUObjectArray.MaxElements` | `0x0DA3_F74C` | `0x0195_87C7` (`mov r12d, [rip+...]`) | `i32` (`+0x0C`) |
| `GUObjectArray.NumChunks` | `0x0DA3_F750` | `0x0195_92B6` (`mov ecx, [rip+...]`) | `i32` (`+0x10`) |
| `FNamePool` (`GNamePool`) | `0x0DE0_01C0` | `0x0172_8E19` (`lea rdi, [rip+...]`) | `Blocks` at `+0x10` (`0x0172_3E14`) |
| `FNamePoolInitialized` | `0x0DDD_B92D` | `0x0172_8E08` (`cmp byte ptr [rip+...], 0`) | `bool` |
| `GEngine` | `0x0DEF_5260` | `0x0433_A152` (`mov rax, [rip+...]`) | `UEngine*` |
| `GPixelFormats` | `0x0D9E_3980` | `0x036B_EF04` (`lea rbp, [rip+...]`) | `FPixelFormatInfo[PF_MAX]`, stride `0x30` |

CoreUObject reflection struct layouts (`FUObjectItem` stride `0x18` / `Object` `+0x08`, `UObjectBase::ClassPrivate` `+0x10`, `UStruct::PropertiesSize` `+0x58`, `UStruct::MinAlignment` `+0x5C`, `FField::{ClassPrivate,Next,NamePrivate}` `+0x08/+0x18/+0x20`, `FProperty::ElementSize` `+0x34`, `FObjectProperty::PropertyClass` `+0x70`) are **100% identical** between `ArkAscendedServer.exe` and `ArkAscended.exe`, verified by `asatool verify client` (19/19 specs).

### One-Line Hook for `asa-client-prof`

Add `asa-sdk-dump = { path = "../../../crates/asa-sdk-dump" }` to `client/crates/asa-client-prof/Cargo.toml` and call once in init (zero overhead when `ASA_DUMP_SDK` is unset):

```rust
asa_sdk_dump::dump_if_requested(asa_sdk_dump::CLIENT_98_15_CONFIG);
```

And on detach/shutdown:

```rust
asa_sdk_dump::shutdown_watcher(None);
```

---

## 2. Multi-Target Codegen (`crates/ark-sdk-gen` -> `crates/asa-sdk` & `crates/asa-client-sdk`)

`ark-sdk-gen` supports both targets deterministically (`<0.4 s`):

- **Server SDK (`crates/asa-sdk`):**
  ```powershell
  cargo run --release -p ark-sdk-gen -- --target server --check
  ```
- **Client SDK (`crates/asa-client-sdk`):**
  ```powershell
  # Once sdk-client.json is dumped:
  cargo run --release -p ark-sdk-gen -- --target client
  # Or emit every single reflected client UClass (~12,000+ classes):
  cargo run --release -p ark-sdk-gen -- --target client --all-classes
  ```
- **Presets:**
  - `--preset core` (default for `--target server`): 17 core gameplay/server classes.
  - `--preset renderer` (default for `--target client`): 45 rendering/world/streaming/animation/networking UE5 classes (`World`, `Level`, `Actor`, `SceneComponent`, `PrimitiveComponent`, `MeshComponent`, `StaticMeshComponent`, `InstancedStaticMeshComponent`, `HierarchicalInstancedStaticMeshComponent`, `SkinnedMeshComponent`, `SkeletalMeshComponent`, `LandscapeProxy`, `LandscapeComponent`, `LandscapeHeightfieldCollisionComponent`, `WaterMeshComponent`, `LightComponentBase`, `LightComponent`, `LocalLightComponent`, `DirectionalLightComponent`, `PointLightComponent`, `SpotLightComponent`, `SkyLightComponent`, `MaterialInterface`, `Material`, `MaterialInstance`, `Texture`, `Texture2D`, `StaticMesh`, `SkeletalMesh`, `AnimInstance`, `GameUserSettings`, `ShooterGameUserSettings`, `CharacterMovementComponent`, `NetDriver`, `ActorChannel`, etc.).
  - `--preset all` / `--all-classes`: emits every reflected `UClass` in the SDK dump.
  - `--classes UStaticMeshComponent,ALandscapeProxy,...`: custom class subset (automatically normalizes `U`/`A` C++ prefixes).
  - `--bootstrap-stub`: generates verified client CVars from `ArkAscended-*.asaindex` alongside empty `classes`/`ufuncs` stubs before the first live client dump so `asa-client-sdk` compiles and ships verified CVars + `render_structs` immediately without ever substituting server offsets for client offsets.

---

## 3. Machine-Verified Non-Reflected C++ Render Structs (`asatool verify client-render`)

UE5 reflection does not cover pure C++ render resource structs. `asatool verify client-render` decodes **83** x86-64 instruction anchors directly inside `ArkAscended.exe` via `iced_x86` in **<5 ms** and emits `crates/asa-client-sdk/src/render_structs.rs`:

| C++ Struct / Module | Verified Fields | Key Anchors |
| --- | --- | --- |
| `globals` | `GUOBJECT_ARRAY`, `FNAME_POOL`, `FNAME_POOL_INITIALIZED`, `GENGINE`, `GPIXEL_FORMATS` | `0x053D1132`, `0x01728E19`, `0x01728E08`, `0x0433A152`, `0x036BEF04` |
| `UStaticMesh` | `RENDER_DATA` (`+0xF0`) | `0x056B7A4E` |
| `FStaticMeshLODResources` | `SECTIONS_{INLINE,DATA,NUM}`, `SECTION_{STRIDE,FIRST_INDEX,NUM_TRIANGLES}`, `STATIC_MESH_VERTEX_BUFFER` (`+0xD0`), `POSITION_VERTEX_BUFFER` (`+0x158`), `COLOR_VERTEX_BUFFER` (`+0x198`), `INDEX_BUFFER` (`+0x1D8`), `SMVB_*`, `POS_{DATA,STRIDE}`, `INDEX_{DATA,B32BIT}` | `0x03643313..0x03643360`, `0x056B7A81..0x056B7D7E` |
| `FStaticMeshVertexBuffer` | `TANGENTS_DATA`, `TEXCOORD_DATA`, `TANGENTS_DATA_PTR`, `TEXCOORD_DATA_PTR`, `NUM_TEXCOORDS`, `NUM_VERTICES`, `USE_FULL_PRECISION_UVS`, `USE_HIGH_PRECISION_TANGENT_BASIS`, `NEEDS_CPU_ACCESS` | `0x034ACFCF..0x034AD105` |
| `FPositionVertexBuffer` & `TStaticMeshVertexData` | `VERTEX_DATA`, `DATA`, `STRIDE`, `NUM_VERTICES`, `NEEDS_CPU_ACCESS`, `STORAGE_ARRAY_{DATA,NUM}` | `0x03430803..0x03430C54` |
| `FRawStaticIndexBuffer` | `INDEX_STORAGE` (`+0x18`), `B32BIT` (`+0x3C`) | `0x0347BFCA`, `0x0347C01D` |
| `USkeletalMesh` / `FSkeletalMeshLODRenderData` / `FRawStaticIndexBuffer16or32` | `MESH_RENDER_DATA` (`+0x180`), `MULTI_SIZE_INDEX_CONTAINER` (`+0x48`), `INDEX_BUFFER_REL` (`+0x08`), `STATIC_MESH_VERTEX_BUFFER` (`+0x58`), `POSITION_VERTEX_BUFFER` (`+0xE0`), `COLOR_VERTEX_BUFFER` (`+0x120`), `INDEX_STORAGE` (`+0x20`), `INDEX_COUNT` (`+0x30`), `CACHED_NUM_INDICES` (`+0x40`) | `0x0356043B`, `0x0357A028..0x0357A1B5`, `0x03486E8D`, `0x0348EF09..0x0348EF2C` |
| `UTexture2D` / `FTexturePlatformData` | `TEXTURE_PLATFORM_DATA` (`+0x160`), `SIZEOF` (`0x38`), `SIZE_X`, `SIZE_Y`, `PACKED_DATA`, `PIXEL_FORMAT` (`+0x0C`), `MIPS` (`+0x18`) | `0x036BD003..0x036BD06F`, `0x036BF010..0x036BF086`, `0x036C5B74` |
| `FTexture2DMipMap` | `SIZEOF` (`0x50`), `BULK_DATA` (`+0x20`), `BULK_DATA_FLAGS` (`+0x34`), `SIZE_X` (`+0x48`), `SIZE_Y` (`+0x4A`), `SIZE_Z` (`+0x4C`) | `0x036BF07A`, `0x036C5B7E..0x036C5B91`, `0x03699009..0x03699012` |
| `FPixelFormatInfo` | `STRIDE` (`0x30`), `BLOCK_SIZE_X` (`+0x0C`), `BLOCK_SIZE_Y` (`+0x10`) | `0x036BEEFA..0x036BEF1F` |
| `FSceneViewFamily` / `FSceneView` / `FViewMatrices` | `VIEWS` (`+0x08`), `SCENE` (`+0x40`), `VIEW_MATRICES` (`+0x3C0`), `PROJECTION_MATRIX` (`+0x00`), `VIEW_MATRIX` (`+0x180`), `VIEW_ORIGIN` (`+0x898`) | `0x02F2C0A3`, `0x04027029`, `0x0350315F`, `0x03501BDC..0x035021B0` |
| Non-reflected engine bridge fields | `UEngine::{AUDIO_DEVICE_MANAGER,WORLD_LIST}`, `FWorldContext::{WORLD_TYPE,THIS_CURRENT_WORLD}`, `UWorld::{SCENE,PHYSICS_SCENE}`, `USceneComponent::COMPONENT_TO_WORLD`, `USkinnedMeshComponent::{COMPONENT_SPACE_TRANSFORMS_ARRAY,CURRENT_READ_COMPONENT_TRANSFORMS}` | `0x0433A162`, `0x0386FA40..0x0386FA6D`, `0x02F2B3F9`, `0x033DFB14`, `0x02CF3005`, `0x02D2292D..0x02D22938` |

Commands:

```powershell
# Human-readable table
asatool verify client-render

# Machine-readable JSON report
asatool verify client-render --json

# Regenerate crates/asa-client-sdk/src/render_structs.rs
asatool verify client-render --emit-rust crates/asa-client-sdk/src/render_structs.rs
```

---

## 4. Dumping `sdk-client.json` Once RTX 3070 Is Free

After Phase 2C finishes and releases the RTX 3070 (with `asa_sdk_dump::dump_if_requested(CLIENT_98_15_CONFIG)` wired into `asa-client-prof`), run one command to dump all client UE 5.8.3 classes (`~1.6 s` in-process) and regenerate `crates/asa-client-sdk`:

```powershell
$env:ASA_DUMP_SDK="1"; bun tools/launch-client.ts --duration 25; cargo run --release -p ark-sdk-gen -- --target client
```

Every renderer crate can then import typed client UClass accessors from `asa_client_sdk::classes::*`, UFunction RVAs from `asa_client_sdk::ufuncs::*`, provenance-typed CVars from `asa_client_sdk::cvars::*`, and machine-verified non-reflected C++ render-struct constants from `asa_client_sdk::render_structs::*`.

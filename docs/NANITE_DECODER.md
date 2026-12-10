# UE 5.8.3 Nanite Cluster Decoder (`ArkAscended.exe`, `TS=0x8B49AECB`)

Pure-Rust, `#![forbid(unsafe_code)]` Nanite resource reader and cluster transcoder in [`crates/ark-ue-bridge/src/live_mesh/nanite.rs`](../crates/ark-ue-bridge/src/live_mesh/nanite.rs).

Purpose: replace ASA's ultra-low-poly fallback `FStaticMeshLODResources` meshes (chunky rocks, faceted cliffs, jagged palm trunks) with high-detail decoded UE 5.8.3 Nanite clusters read directly from resident `Nanite::FResources::RootData` (and streamable page buffers).

---

## 1. Binary-Verified UE 5.8.3 Struct Layouts (`ArkAscended.exe`, `TS=0x8B49AECB`)

All offsets, strides, magic numbers, and page sizes below were verified directly against `ArkAscended.exe` (ARK `98.15`, Steam BuildID `26821536`, UE `5.8.3`, PE Timestamp `0x8B49AECB`, `SizeOfImage=0x0EE81000`) via `target/release/asatool.exe` x86-64 disassembly and are regression-checked in `live_mesh::nanite::tests::binary_verifies_ue583_nanite_instruction_anchors_in_steam_exe_when_present`.

### 1.1 Entry Chain: `UStaticMesh` -> `Nanite::FResources`

| Struct / Field | Offset | Type | Disassembly Anchor (`ArkAscended.exe`) |
| --- | --- | --- | --- |
| `UStaticMesh::RenderData` | `+0x00F0` | `TUniquePtr<FStaticMeshRenderData>` | `0x056B7A4E`, `0x03648A60`, `0x03488D9D`: `mov reg, [mesh+0F0h]` |
| `FStaticMeshRenderData::NaniteResourcesPtr` | `+0x0040` | `TPimplPtr<Nanite::FResources>` | `0x03648160` (`InitResources`: `mov rcx, [r15+40h]; call 0x03487680`), `0x0364A905` (`Serialize`), `0x03648A73` (`GetAssetRegistryTags`) |
| `FSkeletalMeshRenderData::NaniteResourcesPtr` | `+0x0010` | `TPimplPtr<Nanite::FResources>` | `0x03562718` (`USkeletalMesh::GetAssetRegistryTags`) |

### 1.2 `Nanite::FResources` (`sizeof = 0x128` bytes)

Verified across:
- `Nanite::FResources::FResources()` (`0x03487910` — zeroes through `+0x120`, sets `INDEX_NONE` at `+0x100..+0x10F`)
- `Nanite::FResources::~FResources()` (`0x03487A10` — frees all 9 `TArray`s + `FByteBulkData` in reverse order)
- `Nanite::FResources::Serialize` (`0x03487830`) -> `SerializeInternal` (`0x03487AD0..0x0348855F`, 2,703 B)
- `Nanite::FResources::InitResources` (`0x03487680..0x0348777E`)
- `Nanite::FStreamingManager::Add` (`0x03492C69..0x03493203`)
- `Nanite::FStreamingManager::ProcessNewResources` (`0x0349DEAA..0x0349E807`)
- `Nanite::FStreamingManager::InstallReadyPages` (`0x0349F250..0x034A11FB`)
- `UStaticMesh::GetAssetRegistryTags` (`0x03648843..0x036495C8`)

| Offset | Size | Type | Field | Binary Evidence |
| --- | --- | --- | --- | --- |
| `+0x0000` | `0x10` | `TArray<uint8>` | `RootData` | `0x03487BCF`, `0x03648A7C`, `0x0349E21F`, dtor `0x03487AB8` |
| `+0x0010` | `0x28` | `FByteBulkData` | `StreamablePages` (`Flags` at `+0x24`, bit `0x40000000` = MemoryMapped) | `0x03487BB5`, dtor `0x03487A92` |
| `+0x0038` | `0x10` | `TArray<FPackedHierarchyNode>` | `HierarchyNodes` (stride **`0xF0` = 240 B** = 60 dwords) | `0x03487DAE` (`imul r8, rax, 0F0h`), `0x03492CB8` (`imul r15d, r13d, 3Ch`) |
| `+0x0048` | `0x10` | `TArray<uint32>` | `HierarchyRootOffsets` | `0x03487F70` |
| `+0x0058` | `0x10` | `TArray<FPageStreamingState>` | `PageStreamingStates` (stride **`0x14` = 20 B**) | `0x03487CAE`, `0x034876B6` (`[rbx+60h]`), `0x03648A77`, `0x0349E212` |
| `+0x0068` | `0x10` | `TArray<uint16>` | `PageDependencies` (2 B/entry — replaces older `ImposterAtlas` slot) | `0x03487F7C`, `0x0349FAB5` (`mov rax, [r15+68h]; movzx r8d, word ptr [rax+rdx*2]`) |
| `+0x0078` | `0x10` | `TArray<FMatrix3x4>` | `AssemblyTransforms` (stride **`0x30` = 48 B** = 12 dwords) | `0x03487F8B`, `0x03492CA9` |
| `+0x0088` | `0x10` | `TArray<uint32>` | `AssemblyBoneAttachmentData` | `0x03488160`, `0x03492C80` |
| `+0x0098` | `0x10` | `TArray<uint32>` | `HierarchyExtraData` | `0x0348816F`, `0x03492C8E` |
| `+0x00A8` | `0x10` | `TArray<FPageRangeKey>` (`u32`) | `PageRangeLookup` | `0x03488181`, `0x034ADAC0` (`mov rdx, [rbp+0A8h]`) |
| `+0x00B8` | `0x1C` | `FBoxSphereBounds3f` | `MeshBounds` (`Origin +0xB8`, `BoxExtent +0xC4`, `SphereRadius +0xD0`) | `0x03488380` |
| `+0x00D4` | `0x04` | `uint32` | `NumRootPages` | `0x034883D1`, `0x03492D32`, `0x0349C63B`, `0x0349E1DA`, `0x034ADA6B` |
| `+0x00D8` | `0x04` | `int32` | `PositionPrecision` | `0x03488400` |
| `+0x00DC` | `0x04` | `int32` | `NormalPrecision` | `0x0348842F` |
| `+0x00E0` | `0x04` | `int32` | `TangentPrecision` (zero-init in ctor) | `0x034879C0` |
| `+0x00E4` | `0x04` | `uint32` | `NumInputTriangles` | `0x0348845E`, `0x03648A81`, `0x03562721` |
| `+0x00E8` | `0x04` | `uint32` | `NumClusters` | `0x0348851B` |
| `+0x00EC` | `0x04` | `uint32` | `NumInputVertices` | `0x0348848D`, `0x03648A92`, `0x03562758` |
| `+0x00F0` | `0x02` | `uint16` | `NumInputMeshes` | `0x034884BC` (4 B packed with `+0xF2`) |
| `+0x00F2` | `0x02` | `uint16` | `NumInputTexCoords` | `0x034884BC` |
| `+0x00F4` | `0x04` | `uint32` | `ResourceFlags` (bit 0 = `STREAMING_DATA_IN_DDC`) | `0x03487B02`, `0x03487B85` |
| `+0x00F8` | `0x08` | `uint64` | `VoxelMaterialsMask` | `0x034884EB` |
| `+0x0100` | `0x04` | `uint32` | `RuntimeResourceID` (`0xFFFFFFFF` if unregistered) | `0x034879DC`, `0x0349C5BA` |
| `+0x0104` | `0x04` | `int32` | `HierarchyOffset` (`-1` if unregistered) | `0x03492CD2`, `0x0349C53B` |
| `+0x0108` | `0x04` | `int32` | `AssemblyTransformOffset` (`-1` if none) | `0x03492CE6` |
| `+0x010C` | `0x04` | `int32` | `RootPageIndex` (`-1` if unregistered) | `0x03492D3D`, `0x0349E200` |
| `+0x0110` | `0x04` | `uint32` | `NumHierarchyNodes` (runtime copy) | `0x03492CF3` |
| `+0x0114` | `0x04` | `uint32` | `NumHierarchyDwords` (runtime copy) | `0x03492CFA` |
| `+0x0118` | `0x04` | `uint32` | `NumResidentClusters` | `0x0349E1F0`, `0x0349F9B0`, `0x0349CD39` |
| `+0x011C` | `0x04` | `uint32` | `NumAssemblyTransforms` (runtime copy) | `0x03492CEC` |
| `+0x0120` | `0x04` | `uint32` | `PersistentHash` (`StrCrc32` of owner name) | `0x034876FE` |

**`HasValidData()` predicate** (verified @ `0x03648A77..0x03648A7F` & `0x034876B6`):
`PageStreamingStates.Num() > 0 && RootData.Num() > 0 && NumRootPages > 0`.

### 1.3 `FPageStreamingState` (`sizeof = 0x14` = 20 bytes)

Verified @ `operator<<(FArchive&, FPageStreamingState&)` (`0x03487510..0x0348767E`):

| Offset | Size | Type | Field |
| --- | --- | --- | --- |
| `+0x00` | 4 | `u32` | `BulkOffset` (byte offset into `RootData` for root pages `< NumRootPages`, else `StreamablePages`) |
| `+0x04` | 4 | `u32` | `BulkSize` (`FixupChunkSize + PageSize`) |
| `+0x08` | 4 | `u32` | `PageSize` (length of `PageDiskData` after `FFixupChunk`) |
| `+0x0C` | 4 | `u32` | `DependenciesStart` (start index into `PageDependencies: TArray<u16>`) |
| `+0x10` | 2 | `u16` | `DependenciesNum` (note: `u16` in UE 5.4+, not `u32`) |
| `+0x12` | 1 | `u8` | `MaxHierarchyDepth` |
| `+0x13` | 1 | `u8` | `Flags` (bit 0 = `NANITE_PAGE_FLAG_RELATIVE_ENCODING`, verified @ `0x0349FA87`) |

### 1.4 `FPackedHierarchyNode` (`sizeof = 0xF0` = 240 bytes = 60 dwords)

Verified @ `operator<<(FArchive&, FPackedHierarchyNode&)` (`0x034871E0..0x034874F3`), `FStreamingManager::Add` (`0x03492CB8`), and `ApplyFixups` (`0x0349C682..0x0349C6F5`):

- **Fanout:** `4` children (`cmp r14, 4` @ `0x034874E9`).
- `+0x00..+0x3F`: `LODBounds[4]` (`4 x [f32; 4]`)
- `+0x40..+0x7F`: `Misc0[4]` (`BoxBoundsCenter: [f32; 3]` + `MinLODError_MaxParentLODError: u32` packed as two IEEE-754 `f16`s at `+0x4C + i*0x10`)
- `+0x80..+0xBF`: `Misc1[4]` (`BoxBoundsExtent: [f32; 3]` + `ChildStartReference: u32` at `+0x8C + i*0x10`; patched by `ApplyFixups` to `(GPUPageIndex << 8) | FirstClusterInPage` for leaves, or child node index for internal nodes; `0xFFFFFFFF` = not resident)
- `+0xC0..+0xEF`: `Misc2[4]` (`4 x [u32; 3]` = `48` bytes: `ResourcePageRangeKey`, group/leaf metadata, assembly part index)

### 1.5 `FFixupChunk` (`Magic = 0x464E` = `"NF"`) & Page Sizing

Verified @ `FStreamingManager::ApplyFixups` (`0x0349C4E0..0x0349CC7B`) and `ProcessNewResources` (`0x0349E217..0x0349E2E9`):

- **Header (`24` bytes = `0x18`):**
  - `+0x00`: `Magic: u16` (`0x464E`, verified @ `0x0349C511`: `cmp eax, 464Eh`)
  - `+0x02`: `NumGroupFixups: u16` (`16` B each)
  - `+0x04`: `NumPartFixups: u16` (`12` B each)
  - `+0x06`: `NumClusters: u16` (cluster count in page; verified @ `0x0349D930`, `0x0349E27F`, `0x0349F9C5`, `0x0349CD47`)
  - `+0x08`: `NumReconsiderPages: u16` (`2` B each)
  - `+0x0A`: `Padding: u16`
  - `+0x0C`: `NumParentFixups: u32` (`10` B each)
  - `+0x10`: `NumHierarchyLocations: u32` (`4` B each)
  - `+0x14`: `NumClusterIndices: u32` (`1` B each)
- **Exact total byte size formula (`0x0349E230..0x0349E267`):**
  ```text
  FixupChunkSize = 24
      + 16 * NumGroupFixups
      + 12 * NumPartFixups
      + 10 * NumParentFixups
      +  4 * NumHierarchyLocations
      +  2 * NumReconsiderPages
      +      NumClusterIndices
  ```
- Immediately after `FixupChunkSize` bytes (`r14 + FixupChunkSize` @ `0x0349E2E2`) begins `PageDiskData` of length `PageStreamingState::PageSize`.
- **GPU Page Constants:**
  - `NANITE_ROOT_PAGE_GPU_SIZE_BITS = 15` (`32 KiB`, verified @ `0x0349E2C7`: `shl r9d, 0Fh`)
  - `NANITE_STREAMING_PAGE_GPU_SIZE_BITS = 17` (`128 KiB`, verified @ `0x0349DC76`: `shl r12d, 11h`)
  - `NANITE_MAX_CLUSTERS_PER_PAGE_BITS = 8` (`256`, verified @ `0x0349C6D7`: `shl eax, 8`)

---

## 2. Page Disk & Cluster Bitstream Format

Inside `PageDiskData` (uploaded verbatim to `FTranscodePageToGPU_CS`, `/Engine/Private/Nanite/NaniteTranscode.usf`, registered at `0x031D5870`):

1. **`FPageDiskHeader` (`28` B = 7 x `u32`):** `NumClusters`, `NumRawFloat4s`, `NumTexCoords`, `NumVertexRefs`, `DecodeInfoOffset`, `StripBitmaskOffset`, `VertexRefBitmaskOffset`.
2. **`FClusterDiskHeader[NumClusters]` (`44` B each = 11 x `u32`):** `IndexDataOffset`, `PageClusterMapOffset`, `VertexRefDataOffset`, `LowBytesDataOffset`, `MidBytesDataOffset`, `HighBytesDataOffset`, `PositionDataOffset`, `AttributeDataOffset`, `NumVertexRefs`, plus alignment counters.
3. **SOA `FPackedCluster[NumClusters]` (`64` B/cluster = 4 x `uint4` stripes):**
   - Stripe 0: `NumVerts` (9b) | `PositionOffset` (23b), `NumTris` (8b) | `IndexOffset` (24b), `ColorMin`, `ColorBits` (16b) | `GroupIndex` (16b)
   - Stripe 1: `PosStart.xyz` (`3 x i32`), packed `BitsPerIndex | PosPrecision | PosBitsXYZ | NormalPrecision | TangentPrecision`
   - Stripe 2: `BoundsCenter.xyz` + `BoundsRadius` (`4 x f32`)
   - Stripe 3: `LODError | EdgeLength` (`2 x f16`), `Flags | StripMode | HasTangents | NumUVs`, `BitsPerAttribute | AttributeOffset`, `MaterialEncoding`
4. **Dequantization & Decoding:**
   - **Positions:** `(PosStart + q) * 2^(-PosPrecision)` where `q` is read via `BitReader::read_bits(PosBitsX/Y/Z)`.
   - **Normals:** Octahedral decode (`OctahedronToUnitVector`) from `2 x NormalPrecision`-bit unsigned pair; falls back to `compute_smooth_normals` when `NormalPrecision == 0` or attribute stream is absent.
   - **Tangents:** Decoded from `1`-bit binormal sign + `TangentPrecision`-bit angle around decoded normal (or stable orthonormal tangent when absent).
   - **UV0 / UV1:** Per-cluster `FUVRange` (`32` B at `DecodeInfoOffset`) with UE5 `GapStart` / `GapLength` island-gap decoding and `2^(-Precision)` scaling.
   - **Indices:** Supports both UE5 disk strip-compressed (`StripBitmask` 3 bits/tri + ZigZag ref deltas) and packed ref-delta (`v0`, `ZigZag(v1-v0)`, `ZigZag(v2-v0)`) streams, strictly bounds-checked against `NumVerts`.
   - **Materials:** Handles both fast-path inline encoding (`MaterialEncoding < 0xFC00_0000`, 1–3 contiguous material slots) and slow-path page material tables (`MaterialEncoding >= 0xFC00_0000`).

---

## 3. Integration Hook Point (`ark-renderer-host/src/live/cache_mesh.rs`)

When integrating into `LiveState::ensure_static_mesh`:

```rust
use ark_ue_bridge::live_mesh::nanite::{
    decode_static_mesh_nanite, read_static_mesh_nanite_header,
};

// Inside ensure_static_mesh(mem, exe_base, mesh_ptr):
// 1. Probe Nanite resources cleanly (returns None or has_nanite_data()==false for classic meshes):
let near_mesh = if let Some(nanite_near) = decode_static_mesh_nanite(mem, mesh_ptr, 0.0) {
    let render_data_ptr = read_static_mesh_nanite_header(mem, mesh_ptr)
        .map(|m| m.render_data_ptr)
        .unwrap_or(0);
    nanite_near.into_mesh_triangles(render_data_ptr, 0)
} else {
    fallback_near_mesh
};
// 2. Optionally decode a coarser Nanite LOD for distant instances (no PS2 silhouette collapse):
let far_mesh = decode_static_mesh_nanite(mem, mesh_ptr, 3.0)
    .map(|m| m.into_mesh_triangles(near_mesh.render_data_ptr, 1))
    .or(ue_far_mesh)
    .or_else(|| decimate_mesh_far_lod(&near_mesh));
```

---

## 4. Capabilities & Current Limitations

- **Capabilities:**
  - Zero-`unsafe`, bounds-checked `MemoryReader` inspection of `UStaticMesh` -> `FStaticMeshRenderData` -> `Nanite::FResources` -> `FPageStreamingState[]` -> `FPackedHierarchyNode[]` -> `RootData`.
  - Complete `FFixupChunk` + `FPageDiskHeader` + `FClusterDiskHeader` + SOA `FPackedCluster` decoder for positions, octahedral normals, tangents, gap-encoded UV0/UV1, strip/ref-delta triangle indices, fast/slow material ranges, and LOD error selection.
  - Merges clusters by `material_slot` into minimal `MeshSection` draw spans and converts directly to `live_mesh::MeshTriangles`.
  - Fail-closed on every truncated/corrupt/out-of-bounds input with zero panics.
- **Limitations / Next Integration Steps:**
  - **Root pages vs. streaming `.ubulk` pages:** `decode_static_mesh_nanite` currently decodes resident `RootData` pages (`0..NumRootPages`). Ultra-close hero rocks/cliffs whose finest leaf clusters reside in `StreamablePages` (`FByteBulkData`) will additionally need either CPU-locked `StreamablePages` bulk reads (when resident) or GPU readback from `Nanite.StreamingManager.ClusterPageData` (`0x0349B2FB`).
  - **Cross-page vertex references (`PageClusterMap` / `VertexRefData`):** Single-page root clusters decode self-contained vertices directly; cross-page delta vertex references (when `FPageStreamingState::Flags & 1` references parent clusters on a dependency page) require passing resolved parent pages alongside `PageDependencies` (`TArray<u16>` at `+0x68`).
  - **UE 5.8.3 GPU-transcoded live-capture parity:** While all CPU-side `Nanite::FResources`, `FPageStreamingState`, `FPackedHierarchyNode`, and `FFixupChunk` layouts are 100% binary-verified against `ArkAscended.exe`, cooked `.ubulk`/`.uasset` payloads in `pakchunk0-Windows.ucas` are Oodle-compressed; live validation against a captured resident `RootData` dump in `cache_mesh.rs` is the next step once Track 2 is wired into `ark-renderer-host`.

---

## 5. Track 7: Leaf-Cluster Streaming (`StreamablePages` + `FStreamingManager`), `cache_mesh.rs` Wiring & Beach Clutter Retention

### 5.1 Binary-Verified `FByteBulkData` (`Nanite::FResources + 0x0010`, `sizeof = 0x28`)

Verified directly against `ArkAscended.exe` (`TS=0x8B49AECB`) in `FBulkData::Copy` (`0x017EC050`), `FBulkData::Unlock` (`0x017EC460`), `FBulkData::RemoveBulkData` (`0x017EC4B0`), `FOwnedBulkDataPtr::~FOwnedBulkDataPtr` (`0x017EBC00`), and `Nanite::FResources::~FResources` (`0x03487A92`):

| Offset (rel. to `FByteBulkData`) | Size | Type | Field | Binary Evidence |
| --- | --- | --- | --- | --- |
| `+0x00` (`FResources + 0x10`) | `8` | `void*` / `FOwnedBulkDataPtr*` | `Data` | `0x017EC084`, `0x03487A99` |
| `+0x08..+0x0C` (`FResources + 0x18`) | `5` | `uint8[5]` (40-bit LE) | `BulkDataSize` | `0x017EC06F..0x017EC0AC` |
| `+0x0D..+0x11` (`FResources + 0x1D`) | `5` | `uint8[5]` (40-bit LE) | `BulkDataOffset` | `0x017EBD28..0x017EBD6F` |
| `+0x13` (`FResources + 0x23`) | `1` | `uint8` | `LockStatus` | `0x017EC466` (`mov byte ptr [rcx+13h], 0`) |
| `+0x14` (`FResources + 0x24`) | `4` | `uint32` | `BulkDataFlags` (`0x40000000` = `FOwnedBulkDataPtr` indirection) | `0x017EC0BD`, `0x03487A92` |

Pointer resolution rule (`resolve_byte_bulk_data`, matching `0x017EC0BD..0x017EC0DF`):
- When `(BulkDataFlags & 0x4000_0000) == 0`: `[+0x00]` is a direct CPU `uint8*` pointer.
- When `(BulkDataFlags & 0x4000_0000) != 0`: `[+0x00]` is a `FOwnedBulkDataPtr*` (`sizeof = 0x18`, verified @ `0x017EBC46`):
  - `[owned + 0x00]` = `AllocatedData` (`void*`) — used immediately when non-null (`0x017EC0C6`).
  - `[owned + 0x08]` = `MappedHandle` (`IMappedFileHandle*`, `0x017EBC33`).
  - `[owned + 0x10]` = `MappedRegion` (`IMappedFileRegion*`, `0x017EC0D3`) -> `[region + 0x08]` = `MappedPtr` (`const uint8*`, `0x017EC0DC`).

### 5.2 Binary-Verified `Nanite::GStreamingManager` (`exe_base + 0x0DAB3490`)

Verified in `InstallReadyPages` (`0x0349F250..0x034A11FB`), its caller (`0x0349EF22`: `lea rcx, [14DAB3490h]`), and `0x0349CC80`:

| Offset | Size | Type | Field | Binary Evidence |
| --- | --- | --- | --- | --- |
| `+0x0010` | `0x10` | `TArray` (stride `0x30` = 48 B) | `RegisteredResources` (`+0x10 FResources*`, `+0x18 RuntimeResourceID`, `+0x1C VirtualPageRangeStart`, `+0x28 Flags` bit 0 = evicted) | `0x0349F886..0x0349F8E6` |
| `+0x028C` | `4` | `uint32` | `MaxStreamingPages` | `0x0349F808`, `0x0349E223` |
| `+0x029C` | `4` | `uint32` | `MaxPendingPages` | `0x0349F2A9`, `0x0349F815` |
| `+0x02A8` | `4` | `uint32` | `NextPendingPageIndex` | `0x0349F2B7` |
| `+0x02AC` | `4` | `uint32` | `NumPendingPages` | `0x0349F2B1` |
| `+0x0560` | `0x10` | `TArray<FRegisteredPage>` (stride `0x0C`) | `RegisteredPages` (`RuntimeResourceID`, `PageIndex`, `MaxHierarchyDepth`) | `0x0349CC8C`, `0x0349F836` |
| `+0x0570` | `0x10` | `TArray<FFixupChunk*>` | `RegisteredPageFixupChunks` | `0x0349F936` |
| `+0x0580` | `0x10` | `TArray<uint16>` | `RegisteredVirtualPages` (`0xFFFF` = not installed) | `0x0349F8FD`, `0x0349FAE9` |
| `+0x05B0` | `0x10` | `TArray<FPendingPage>` (stride `0x28` = 40 B) | `PendingPages` (`+0x00 MemoryHandle* -> [0x00]` raw `0x464E` page buffer, `+0x10 GPUPageIndex`, `+0x14 RuntimeResourceID`, `+0x18 PageIndex`) | `0x0349F822..0x0349F8DF` |
| `+0x062C` | `4` | `uint32` | `NumPendingPagesReady` | `0x0349F27D` |

### 5.3 Multi-Page Non-Overlapping Selection & `cache_mesh.rs` Integration

- `decode_static_mesh_nanite_ex(reader, exe_base, mesh_ptr, target_lod_error)` decodes resident `RootData` pages (`0..NumRootPages`), CPU-resident `StreamablePages` bulk pages (`NumRootPages..PageStreamingStates.Num`), and any CPU-staged leaf pages in `GStreamingManager::PendingPages`.
- `select_multipage_cluster_keys` traverses `HierarchyNodes` (when local/root-offset page indices resolve) and enforces strict parent/child non-duplication: when streaming leaf pages are loaded at `target_lod_error <= 0.0`, `FULL_LEAF` and `STREAMING_LEAF` clusters supersede coarse `ROOT_LEAF`-only parent clusters; when streaming pages are absent, `ROOT_LEAF | FULL_LEAF` root clusters cover the surface with zero holes; when `target_lod_error > 0.0`, a single coarsest LOD-error tier `<= threshold` is chosen.
- `crates/ark-renderer-host/src/live/cache_mesh.rs` wires `resolve_static_mesh_lods` into `LiveState::ensure_static_mesh`:
  - Probes `read_static_mesh_nanite_header` first and runs `decode_static_mesh_nanite_ex` when `has_nanite_data()` is true (unless `ASA_NANITE_DECODE=0` disables it, or `ASA_NANITE_DECODE=1`/`force` forces Nanite).
  - Prefers decoded Nanite geometry whenever valid and richer (`tri_count > fallback_tri_count`, no fallback LOD exists, or streaming leaf pages decoded), preserving exact per-slot `MeshSection`s and local bounds.
  - Decodes a clean coarser Nanite cut (`target_lod_error = 3.0`) for distant `> 95 m` instances and skips destructive spatial vertex-clustering (`decimate_mesh_far_lod`) on Nanite meshes, palm crowns, trees, foliage, rocks, and cliffs.
  - Records lock-free atomic counters (`nanite_decode_stats()` -> `nanite_meshes_decoded`, `nanite_clusters_decoded`, `nanite_tris_decoded`, `nanite_fallback_count`).
  - Exposes `LiveState::ensure_landscape_weightmap_and_clutter` (backed by `extract_landscape_weightmap_and_clutter`) ready for `live/mod.rs` post-Track-6.
- `crates/ark-renderer-host/src/live/cull_ism.rs` & `cull_static.rs` apply Track 3's `recommended_clutter_proj_ratio_sq` and enforce a `45 m` (`4_500 cm`) near-field protection radius so beach pebbles, twigs, driftwood, grass tufts, and shoreline stones are never culled prematurely at `11 m` while keeping far-field AVX2+FMA culling zero-alloc.

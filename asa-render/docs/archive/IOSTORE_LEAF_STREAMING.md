# UE 5.8.3 IoStore Leaf-Cluster & High-Res VT Bulk Streaming

Pure-Rust, `#![forbid(unsafe_code)]` offline-verified `.utoc`/`.ucas` bulk reader in [`crates/ark-ue-bridge/src/live_mesh/iostore_bulk.rs`](../crates/ark-ue-bridge/src/live_mesh/iostore_bulk.rs).

Purpose: close render-parity errors **`E001`** (`NaniteRootOnly` / `Lod0Fallback` geometry) and **`E003`** (`<256px` mip-tail / `GpuOnlyUnreadable` Virtual Textures) by fetching full leaf-detail `Nanite::FResources::StreamablePages` and `512px`–`2048px` `FVirtualTextureBuiltData` chunks directly from UE 5.8.3 IoStore `.utoc`/`.ucas` containers whenever UE5 keeps bulk payloads out of CPU RAM.

---

## 1. Binary-Verified Lookup Pipeline (`ArkAscended.exe`, `TS=0x8B49AECB`)

### 1.1 `FByteBulkData` (`FBulkDataBase`, `sizeof = 0x28`)

Shared verbatim by `Nanite::FResources::StreamablePages` (`FResources + 0x10`), `FVirtualTextureDataChunk::BulkData` (`chunk + 0x20`), and `FTexture2DMipMap::BulkData` (`mip + 0x20`). Verified directly against `ArkAscended.exe` in `FBulkDataBase::GetCopy` (`0x017EC050`), `0x017EBD28`, and `FBulkDataBase::LoadDataDirectly` (`0x017ECEF0`):

| Offset | Size | Type | Field | Binary Evidence (`ArkAscended.exe`) |
| --- | --- | --- | --- | --- |
| `+0x00` | `8` | `void*` / `FOwnedBulkDataPtr*` | `Data` (`0` when GPU-only / unmapped) | `0x017EC084`, `0x017EC0BD` |
| `+0x08..+0x0C` | `5` | `uint8[5]` (40-bit LE) | `BulkDataSize` | `0x017EC06F..0x017EC0AC`, `0x017ECF34..0x017ECFA2` |
| `+0x0D..+0x11` | `5` | `uint8[5]` (40-bit LE) | `BulkDataOffset` (`0xFF_FFFF_FFFF` = `INDEX_NONE`) | `0x017EBD28..0x017EBD83`, `0x017ECF22..0x017ECF79` |
| `+0x13` | `1` | `uint8` | `LockStatus` | `0x017EC466` |
| `+0x14` | `4` | `uint32` | `BulkDataFlags` (`0x0100` separate file, `0x0800` optional `.uptnl`, `0x20000` unused, `0x40000000` memory-mapped) | `0x017EC0BD`, `0x017EC1D4` |
| `+0x18..+0x23` | `12` | `FIoChunkId` | `BulkChunkId` (`[0..8]` `ChunkId` LE, `[8..10]` `ChunkIndex` LE, `[11]` `EIoChunkType`: `2=BulkData`, `3=OptionalBulkData`, `4=MemoryMappedBulkData`) | `0x017EC100..0x017EC116`, `0x017ECFAB..0x017ECFBC` |

### 1.2 End-to-End `.utoc` -> `.ucas` Range Resolution

```text
Live UObject (UStaticMesh / UTexture2D)
  │
  ├─► BulkDataDescriptor::read_from_memory(reader, bulk_addr)
  │     ├─ Reuses nanite::resolve_byte_bulk_data for CPU/FOwnedBulkDataPtr fast path
  │     └─ Extracts (BulkChunkId: FIoChunkId, BulkDataOffset: 40b LE, BulkDataSize: 40b LE, Flags)
  │
  ├─► IoStoreBulkReader::read_chunk_slice(chunk_id, abs_offset, length)
  │     ├─ 1. BoundedSliceLru::get((chunk_id, abs_offset, length)) ──► RAM hit (0 disk reads)
  │     ├─ 2. Reverse-mount search (patch containers override base containers)
  │     ├─ 3. UtocIndex::lookup_chunk_index(chunk_id)
  │     │       Exact UE 5.8.3 FIoStoreTocResource::HashChunkIdWithSeed (FNV-1a 64b)
  │     │       bucket = hash(id, 0) % seeds.len()
  │     │       seed < 0 => slot = -seed - 1 ; seed > 0 => hash(id, seed) % entry_count
  │     │       fallback => OverflowIndices (matching client/crates/asa-iostore/src/utoc.rs)
  │     ├─ 4. Compute overlapping compression block range ONLY:
  │     │       abs_start = OffsetAndLength.offset + slice_offset
  │     │       first_block = abs_start / compression_block_size
  │     │       last_block  = (abs_start + length - 1) / compression_block_size
  │     ├─ 5. Read read-only .ucas partition (<stem>.ucas or <stem>_s{k}.ucas)
  │     ├─ 6. Decompress block:
  │     │       method_idx == 0 ("None") => zero-dependency raw copy
  │     │       method_idx >= 1 ("Oodle"/"Zstd"/...) => pluggable BlockDecompressor callback
  │     └─ 7. Insert slice into BoundedSliceLru (exact LRU eviction enforcing cached_bytes <= max_cache_bytes)
  │
  ├─► Nanite leaf page path:
  │     chunk_offset = StreamablePages.BulkDataOffset + FPageStreamingState.bulk_offset
  │     length       = FPageStreamingState.bulk_size
  │     ──► nanite::decode_nanite_page() ──► nanite::merge_clusters_to_mesh()
  │
  └─► Virtual Texture high-res path (512px–2048px):
        chunk_offset = VTChunk.BulkData.BulkDataOffset
        length       = VTChunk.BulkData.BulkDataSize (or SizeInBytes)
        ──► stitch_vt_mip_from_chunk_bytes() (Morton Z-order + border-gutter crop)
        ──► material_vt::{decode_mip_to_rgba8, decode_normal_mip_to_rgba8} (BC1/BC3/BC4/BC5/BC7)
```

### 1.3 Fail-Closed Guarantees & Bounded RAM

- `#![forbid(unsafe_code)]`, zero external compression dependencies inside `ark-ue-bridge`.
- Every `.utoc` section offset, `40`-bit `FIoOffsetAndLength`, block index, decompressor output length, `FPageStreamingState` range, and VT tile offset is checked with saturating/checked arithmetic; truncated, encrypted, or corrupt inputs return `Err(IoStoreBulkError::...)` with zero panics.
- `BoundedSliceLru` pairs a `HashMap<BulkSliceKey, (u64, Vec<u8>)>` with a `BTreeMap<u64, BulkSliceKey>` so `cached_bytes <= max_cache_bytes` holds at every point in time (default `128 MiB`). Oversized slices (`> max_cache_bytes`) return directly without evicting or breaching the memory ceiling.

---

## 2. Closing `E001` & `E003` Render Parity Errors

### 2.1 Closing `E001` (`nanite-fallback` / `NaniteRootOnly` -> `NaniteLeafPages`)

- **Root cause:** UE5 drops CPU copies of `Nanite::FResources::StreamablePages` once pages upload to the GPU (leaving `FByteBulkData::Data == 0`), so a RAM-only reader (`decode_static_mesh_nanite_ex`) can only decode coarse `RootData` (`0..NumRootPages`) or fall back to low-poly `FStaticMeshLODResources`, triggering `ark-render-lint` **`E001`**.
- **Closure:** `IoStoreBulkReader::decode_static_mesh_nanite_with_iostore` resolves `StreamablePages` via its `BulkChunkId` + `BulkDataOffset` + `PageStreamingState::{bulk_offset, bulk_size}` from `.utoc`/`.ucas` whenever CPU RAM and `GStreamingManager::PendingPages` do not hold the leaf page. Decoded `FULL_LEAF` / `STREAMING_LEAF` clusters supersede coarse `ROOT_LEAF` parents without double-drawing overlapping shells, advancing audit status from `NaniteRootOnly` to `NaniteLeafPages`.

### 2.2 Closing `E003` (`texture-degradation` / `<256px` mip-tails -> `512px–2048px` VT Mips)

- **Root cause:** UE5 keeps high-resolution `FVirtualTextureDataChunk` mips (`512px`, `1024px`, `2048px`) in IoStore `.ubulk`/`.uptnl` (`BulkData` / `OptionalBulkData`) chunks with `Data == 0` in CPU RAM; without calling into UE's internal `FBulkDataBase::GetCopy`, readers only see resident `64px`–`128px` mip-tails or mark textures `GpuOnlyUnreadable`, triggering **`E003`**.
- **Closure:** `IoStoreBulkReader::read_texture2d_vt_mip_with_iostore` (and offline `decode_vt_chunk_mip` / `decode_vt_chunk_mip_rgba8`) walks `v_level = 0..num_mips` up to `max_dim` (`1024` or `2048`), fetches each `RawGPU` (`codec == 4`) chunk directly from `.utoc`/`.ucas` (with `OptionalBulkData` fallback when `BULKDATA_OptionalPayload` is set), strips tile borders via `material_vt::morton_encode_2d` + `vt_get_tile_offset`, and feeds directly into `material_vt`'s `BC1`/`BC3`/`BC4`/`BC5`/`BC7` decoders (keeping `BC5` / normal layers linear `UNORM` so `is_srgb_gpu == false`).

---

## 3. `ark-renderer-host` Wiring Guide

### 3.1 Host Initialization (Once on `LiveState` startup)

Mount the game's `ShooterGame/Content/Paks/` directory read-only and attach an Oodle Kraken (e.g. `oozextract` / `oo2core_9_win64.dll`) or Zstd block decompressor callback:

```rust
use ark_ue_bridge::live_mesh::iostore_bulk::{format, IoStoreBulkReader};

let mut iostore = IoStoreBulkReader::with_decompressor(
    format::DEFAULT_CACHE_CAPACITY_BYTES, // 128 MiB bounded LRU
    Box::new(|method, compressed, expected_uncomp| {
        // Dispatch "Oodle" -> oozextract / oo2core, "Zlib"/"LZ4"/"Zstd" -> host codec
        decode_host_iostore_block(method, compressed, expected_uncomp)
    }),
);
let _report = iostore.mount_paks_dir(paks_dir)?;
```

### 3.2 `crates/ark-renderer-host/src/live/cache_mesh.rs` Hookup

Inside `resolve_static_mesh_lods` (replacing the RAM-only `decode_static_mesh_nanite_ex` call when `iostore` is mounted):

```rust
let nanite_near = iostore
    .decode_static_mesh_nanite_with_iostore(mem, exe_base, mesh_ptr, 0.0)
    .ok()
    .or_else(|| decode_static_mesh_nanite_ex(mem, exe_base, mesh_ptr, 0.0));
```

- Preserves the exact `DecodedNaniteMesh::into_mesh_triangles(render_data_ptr, 0)` upload path and `NaniteDecodeCounters` (`nanite_streamable_pages_decoded` now reflects IoStore leaf pages).
- For distant instances (`> 95 m`), pass `NANITE_FAR_LOD_TARGET_ERROR` (`3.0`) to `decode_static_mesh_nanite_with_iostore` — repeated loads hit `IoStoreBulkReader`'s bounded LRU cache with zero extra disk reads.

### 3.3 `crates/ark-renderer-host/src/live/cache_tex.rs` Hookup

Inside `PbrChannelCache::ensure_material` (and `ensure_texture` GPU upload):

```rust
// Try IoStore-backed high-res VT extraction (up to 1024px–2048px) before RAM/GetCopy fallback:
let vt_mip = iostore
    .read_texture2d_vt_mip_with_iostore(reader, exe_base, tex_ptr, layer_index, PBR_MAX_TEXTURE_DIM)
    .ok();

let resolved_mip = vt_mip
    .map(|mip| (mip, true))
    .or_else(|| read_texture2d_mip_layer_ex(reader, exe_base, tex_ptr, layer_index, PBR_MAX_TEXTURE_DIM));
```

- Upload `TextureMipData` natively as `BC1`/`BC3`/`BC4`/`BC5`/`BC7` (`is_srgb = false` for Normal/BC5 and ORM layers) or decode to `RGBA8` via `material_vt::{decode_mip_to_rgba8, decode_normal_mip_to_rgba8}` when needed for CPU summaries (`summarize_orm_mip`, `summarize_emissive_mip`).
- Monitor cache health in host telemetry with `iostore.stats()` (`hits`, `misses`, `evictions`, `disk_block_reads`, `cached_bytes`, `max_cache_bytes`).

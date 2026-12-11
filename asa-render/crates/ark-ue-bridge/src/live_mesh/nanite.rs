//! Pure-Rust, zero-`unsafe` UE 5.8.3 (`ArkAscended.exe`, `TS=0x8B49AECB`) Nanite cluster decoder.
//!
//! Replaces ASA's ultra-low-poly fallback static meshes with decoded high-detail Nanite clusters
//! directly from resident `Nanite::FResources::RootData` (and streamable page buffers).
//!
//! Every struct offset, array stride, `FFixupChunk` header layout, and page constant in
//! [`offsets`] is binary-verified directly against `ArkAscended.exe` (`TS=0x8B49AECB`, UE 5.8.3)
//! via x86-64 disassembly (documented in `docs/NANITE_DECODER.md`).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::extract::{is_valid_user_range, MemoryReader, MAX_SAFE_ARRAY_ELEMENTS};

use super::{compute_mikkt_tangents, compute_smooth_normals, f16_to_f32, MeshSection, MeshTriangles};

/// Binary-verified UE 5.8.3 (`ArkAscended.exe`, `TS=0x8B49AECB`) Nanite struct offsets & constants.
pub mod offsets {
    /// `UStaticMesh::RenderData` (`TUniquePtr<FStaticMeshRenderData>`).
    /// Verified @ `0x056B7A4E`, `0x03648A60`, `0x03488D9D`: `mov reg, [mesh + 0xF0]`.
    pub const USTATIC_MESH_RENDER_DATA: u64 = 0x00F0;

    /// `FStaticMeshRenderData::NaniteResourcesPtr` (`TPimplPtr<Nanite::FResources>`).
    /// Verified @ `0x03648160` (`InitResources`), `0x0364A905` (`Serialize`), `0x03648A73` (`GetAssetRegistryTags`).
    pub const FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR: u64 = 0x0040;

    /// `FSkeletalMeshRenderData::NaniteResourcesPtr` (`TPimplPtr<Nanite::FResources>`).
    /// Verified @ `0x03562718` (`USkeletalMesh::GetAssetRegistryTags`).
    pub const FSKELETAL_MESH_RENDER_DATA_NANITE_RESOURCES_PTR: u64 = 0x0010;

    /// `sizeof(Nanite::FResources)` in UE 5.8.3 (ctor `0x03487910` zeroes through `+0x120..+0x124`, padded to 8B).
    pub const FRESOURCES_SIZEOF: usize = 0x0128;

    /// `Nanite::FResources::RootData` (`TArray<uint8>`). Verified @ `0x03487BCF`, `0x03648A7C`, `0x0349E21F`.
    pub const FRESOURCES_ROOT_DATA: u64 = 0x0000;
    /// `Nanite::FResources::StreamablePages` (`FByteBulkData`, `0x28` bytes). Verified @ `0x03487BB5`, dtor `0x03487A92`.
    pub const FRESOURCES_STREAMABLE_PAGES: u64 = 0x0010;
    /// `Nanite::FResources::StreamablePages.BulkDataFlags` (`u32`, `0x40000000` = MemoryMapped). Verified @ `0x03487A92`.
    pub const FRESOURCES_STREAMABLE_PAGES_FLAGS: u64 = 0x0024;
    /// `Nanite::FResources::HierarchyNodes` (`TArray<FPackedHierarchyNode>`, stride `0xF0`). Verified @ `0x03487DA0`, `0x03492C9D`.
    pub const FRESOURCES_HIERARCHY_NODES: u64 = 0x0038;
    /// `Nanite::FResources::HierarchyRootOffsets` (`TArray<uint32>`). Verified @ `0x03487F70`.
    pub const FRESOURCES_HIERARCHY_ROOT_OFFSETS: u64 = 0x0048;
    /// `Nanite::FResources::PageStreamingStates` (`TArray<FPageStreamingState>`, stride `0x14`). Verified @ `0x03487BDA`, `0x034876B6`, `0x03648A77`.
    pub const FRESOURCES_PAGE_STREAMING_STATES: u64 = 0x0058;
    /// `Nanite::FResources::PageDependencies` (`TArray<uint16>`). Verified @ `0x03487F7C`, `0x0349FAB5`.
    pub const FRESOURCES_PAGE_DEPENDENCIES: u64 = 0x0068;
    /// `Nanite::FResources::AssemblyTransforms` (`TArray<FMatrix3x4>`, stride `0x30`). Verified @ `0x03487F8B`, `0x03492CA9`.
    pub const FRESOURCES_ASSEMBLY_TRANSFORMS: u64 = 0x0078;
    /// `Nanite::FResources::AssemblyBoneAttachmentData` (`TArray<uint32>`). Verified @ `0x03488160`, `0x03492C80`.
    pub const FRESOURCES_ASSEMBLY_BONE_ATTACHMENTS: u64 = 0x0088;
    /// `Nanite::FResources::HierarchyExtraData` (`TArray<uint32>`). Verified @ `0x0348816F`, `0x03492C8E`.
    pub const FRESOURCES_HIERARCHY_EXTRA_DATA: u64 = 0x0098;
    /// `Nanite::FResources::PageRangeLookup` (`TArray<FPageRangeKey>` / `uint32`). Verified @ `0x03488181`, `0x034ADAC0`.
    pub const FRESOURCES_PAGE_RANGE_LOOKUP: u64 = 0x00A8;
    /// `Nanite::FResources::MeshBounds` (`FBoxSphereBounds3f`, `0x1C` bytes: Origin + BoxExtent + SphereRadius). Verified @ `0x03488380`.
    pub const FRESOURCES_MESH_BOUNDS: u64 = 0x00B8;
    /// `Nanite::FResources::NumRootPages` (`uint32`). Verified @ `0x034883D1`, `0x03492D32`, `0x0349E1DA`, `0x034ADA6B`.
    pub const FRESOURCES_NUM_ROOT_PAGES: u64 = 0x00D4;
    /// `Nanite::FResources::PositionPrecision` (`int32`). Verified @ `0x03488400`.
    pub const FRESOURCES_POSITION_PRECISION: u64 = 0x00D8;
    /// `Nanite::FResources::NormalPrecision` (`int32`). Verified @ `0x0348842F`.
    pub const FRESOURCES_NORMAL_PRECISION: u64 = 0x00DC;
    /// `Nanite::FResources::TangentPrecision` (`int32`, zero-initialized in ctor `0x034879C0`).
    pub const FRESOURCES_TANGENT_PRECISION: u64 = 0x00E0;
    /// `Nanite::FResources::NumInputTriangles` (`uint32`). Verified @ `0x0348845E`, `0x03648A81`, `0x03562721`.
    pub const FRESOURCES_NUM_INPUT_TRIANGLES: u64 = 0x00E4;
    /// `Nanite::FResources::NumClusters` (`uint32`). Verified @ `0x0348851B`.
    pub const FRESOURCES_NUM_CLUSTERS: u64 = 0x00E8;
    /// `Nanite::FResources::NumInputVertices` (`uint32`). Verified @ `0x0348848D`, `0x03648A92`, `0x03562758`.
    pub const FRESOURCES_NUM_INPUT_VERTICES: u64 = 0x00EC;
    /// `Nanite::FResources::NumInputMeshes` (`uint16`) & `NumInputTexCoords` (`uint16` at `+0xF2`). Verified @ `0x034884BC`.
    pub const FRESOURCES_NUM_INPUT_MESHES: u64 = 0x00F0;
    pub const FRESOURCES_NUM_INPUT_TEXCOORDS: u64 = 0x00F2;
    /// `Nanite::FResources::ResourceFlags` (`uint32`). Verified @ `0x03487B02`, `0x03487B85`.
    pub const FRESOURCES_RESOURCE_FLAGS: u64 = 0x00F4;
    /// `Nanite::FResources::VoxelMaterialsMask` (`uint64`). Verified @ `0x034884EB`.
    pub const FRESOURCES_VOXEL_MATERIALS_MASK: u64 = 0x00F8;
    /// `Nanite::FResources::RuntimeResourceID` (`uint32`, `0xFFFFFFFF` if unregistered). Verified @ `0x034879DC`, `0x0349C5BA`.
    pub const FRESOURCES_RUNTIME_RESOURCE_ID: u64 = 0x0100;
    /// `Nanite::FResources::HierarchyOffset` (`int32`, `-1` if unregistered). Verified @ `0x03492CD2`, `0x0349C53B`.
    pub const FRESOURCES_HIERARCHY_OFFSET: u64 = 0x0104;
    /// `Nanite::FResources::AssemblyTransformOffset` (`int32`, `-1` if none). Verified @ `0x03492CE6`.
    pub const FRESOURCES_ASSEMBLY_TRANSFORM_OFFSET: u64 = 0x0108;
    /// `Nanite::FResources::RootPageIndex` (`int32`, `-1` if unregistered). Verified @ `0x03492D3D`, `0x0349E200`.
    pub const FRESOURCES_ROOT_PAGE_INDEX: u64 = 0x010C;
    /// `Nanite::FResources::NumHierarchyNodes` (runtime copy). Verified @ `0x03492CF3`.
    pub const FRESOURCES_NUM_HIERARCHY_NODES: u64 = 0x0110;
    /// `Nanite::FResources::NumHierarchyDwords` (runtime copy). Verified @ `0x03492CFA`.
    pub const FRESOURCES_NUM_HIERARCHY_DWORDS: u64 = 0x0114;
    /// `Nanite::FResources::NumResidentClusters` (runtime count). Verified @ `0x0349E1F0`, `0x0349F9B0`.
    pub const FRESOURCES_NUM_RESIDENT_CLUSTERS: u64 = 0x0118;
    /// `Nanite::FResources::NumAssemblyTransforms` (runtime copy). Verified @ `0x03492CEC`.
    pub const FRESOURCES_NUM_ASSEMBLY_TRANSFORMS: u64 = 0x011C;
    /// `Nanite::FResources::PersistentHash` (`StrCrc32` of owner name). Verified @ `0x034876FE`.
    pub const FRESOURCES_PERSISTENT_HASH: u64 = 0x0120;

    /// `sizeof(FPageStreamingState)` = `0x14` (20 bytes). Verified @ `0x03487510..0x0348767E`, `0x03487CAE`.
    pub const FPAGE_STREAMING_STATE_STRIDE: usize = 0x0014;

    /// `sizeof(FPackedHierarchyNode)` = `0xF0` (240 bytes = 60 dwords). Verified @ `0x034871E0..0x034874F3`, `0x03487DAE`, `0x03492CB8`.
    pub const FPACKED_HIERARCHY_NODE_STRIDE: usize = 0x00F0;
    /// Number of children per `FPackedHierarchyNode` (`NANITE_MAX_BVH_NODE_FANOUT`). Verified @ `0x034874E9`.
    pub const FPACKED_HIERARCHY_NODE_FANOUT: usize = 4;

    /// `NANITE_FIXUP_MAGIC` (`0x464E` = `"NF"` little-endian). Verified @ `0x0349C511` (`cmp eax, 464Eh`).
    pub const NANITE_FIXUP_MAGIC: u16 = 0x464E;
    /// `sizeof(FFixupChunk::FHeader)` = 24 bytes (`0x18`). Verified @ `0x0349E230..0x0349E267`.
    pub const FFIXUP_CHUNK_HEADER_SIZE: usize = 24;

    /// `NANITE_ROOT_PAGE_GPU_SIZE_BITS` = 15 (`32 KiB`). Verified @ `0x0349E2C7` (`shl r9d, 0Fh`).
    pub const NANITE_ROOT_PAGE_GPU_SIZE_BITS: u32 = 15;
    /// `NANITE_STREAMING_PAGE_GPU_SIZE_BITS` = 17 (`128 KiB`). Verified @ `0x0349DC76` (`shl r12d, 11h`).
    pub const NANITE_STREAMING_PAGE_GPU_SIZE_BITS: u32 = 17;
    /// `NANITE_MAX_CLUSTERS_PER_PAGE_BITS` = 8 (`256`). Verified @ `0x0349C6D7` (`shl eax, 8`).
    pub const NANITE_MAX_CLUSTERS_PER_PAGE_BITS: u32 = 8;
    pub const NANITE_MAX_CLUSTERS_PER_PAGE: usize = 1 << NANITE_MAX_CLUSTERS_PER_PAGE_BITS;

    /// Standard UE5 cluster limits (`NaniteDefinitions.h`).
    pub const NANITE_MAX_CLUSTER_TRIANGLES: usize = 128;
    pub const NANITE_MAX_CLUSTER_VERTICES: usize = 256;
    /// UE static-mesh texcoord ceiling (`MAX_TEX_COORDS = 8`): foliage/tree source meshes legitimately
    /// carry VT + lightmap + wind-pivot (`UV2`) + auxiliary sets beyond the old 4-set cap, and cluster
    /// `NumUVs` is a 3-bit field (max 7 encoded). Rejecting pages above 4 sets dropped whole foliage
    /// meshes to `Lod0Fallback` while single-UV rocks decoded fine.
    pub const NANITE_MAX_TEXCOORDS: usize = 8;
    pub const NANITE_MIN_POSITION_PRECISION: i32 = -20;
    pub const NANITE_MAX_POSITION_PRECISION: i32 = 20;
    pub const NANITE_MAX_NORMAL_QUANTIZATION_BITS: u32 = 15;
    pub const NANITE_MAX_TANGENT_QUANTIZATION_BITS: u32 = 12;

    /// `FResources::ResourceFlags` bit 0: streaming pages live in DDC rather than inline bulk data. Verified @ `0x03487BAF`.
    pub const NANITE_RESOURCE_FLAG_STREAMING_DATA_IN_DDC: u32 = 1 << 0;
    /// `FPageStreamingState::Flags` bit 0: page uses relative page-dependency encoding. Verified @ `0x0349FA87`.
    pub const NANITE_PAGE_FLAG_RELATIVE_ENCODING: u8 = 1 << 0;

    /// Cluster flags in `FPackedCluster` (`NaniteDefinitions.h`).
    pub const NANITE_CLUSTER_FLAG_ROOT_LEAF: u32 = 1 << 0;
    pub const NANITE_CLUSTER_FLAG_STREAMING_LEAF: u32 = 1 << 1;
    pub const NANITE_CLUSTER_FLAG_FULL_LEAF: u32 = 1 << 2;
    pub const NANITE_CLUSTER_FLAG_ROOT_GROUP: u32 = 1 << 3;

    /// Material encoding slow-path sentinel (`MaterialEncoding >= 0xFC00_0000` in legacy synthetic;
    /// `>= 0xFE00_0000` in UE 5.8.3 `NaniteDataDecode.ush`).
    pub const NANITE_MATERIAL_TABLE_SENTINEL: u32 = 0xFC00_0000;
    pub const UE58_MATERIAL_TABLE_SENTINEL: u32 = 0xFE00_0000;

    /// Legacy synthetic `sizeof(FPageDiskHeader)` (7 x `u32` = 28 bytes).
    pub const FPAGE_DISK_HEADER_SIZE: usize = 28;
    /// Legacy synthetic `sizeof(FClusterDiskHeader)` (11 x `u32` = 44 bytes).
    pub const FCLUSTER_DISK_HEADER_SIZE: usize = 44;
    /// Legacy synthetic `sizeof(FPackedCluster)` (4 x `uint4` = 64 bytes).
    pub const FPACKED_CLUSTER_SIZE: usize = 64;
    /// Legacy synthetic `sizeof(FUVRange)` (8 x `u32` = 32 bytes).
    pub const FUV_RANGE_SIZE: usize = 32;

    /// Binary-verified UE 5.8.3 (`NaniteTranscode.usf`) `sizeof(FPageDiskHeader)` (`5 x u32 = 20` B).
    pub const UE58_PAGE_DISK_HEADER_SIZE: usize = 20;
    /// Binary-verified UE 5.8.3 (`NaniteTranscode.usf`) `sizeof(FClusterDiskHeader)` (`10 x u32 = 40` B).
    pub const UE58_CLUSTER_DISK_HEADER_SIZE: usize = 40;
    /// Binary-verified UE 5.8.3 `sizeof(FPageHeader)` (`1 x uint4 = 16` B) preceding SOA `FPackedCluster`.
    pub const UE58_PAGE_GPU_HEADER_SIZE: usize = 16;
    /// Binary-verified UE 5.8.3 (`NaniteDataDecode.ush`) `sizeof(FPackedCluster)` (`8 x uint4 = 128` B).
    pub const UE58_PACKED_CLUSTER_SIZE: usize = 128;
    /// Binary-verified UE 5.8.3 `sizeof(FUVHeader)` (`2 x u32 = 8` B) in `DecodeInfo`.
    pub const UE58_UV_HEADER_SIZE: usize = 8;
    /// Binary-verified UE 5.8.3 strip bitmask stride per cluster (`4 groups x 3 dwords = 48` B).
    pub const UE58_STRIP_BITMASK_STRIDE: usize = 48;
    /// Binary-verified UE 5.8.3 vertex-ref bitmask stride per cluster (`256 bits = 32` B).
    pub const UE58_VERTEX_REF_BITMASK_STRIDE: usize = 32;
    /// UE 5.5+ `sizeof(FBrick)` (`20` bytes) in the page brick-data blob referenced by
    /// `FPackedCluster::BrickDataOffset/BrickDataNum` (CUE4Parse `FBrick`, UE 5.8 layout).
    pub const UE58_FBRICK_SIZE: usize = 20;
    /// UE 5.5+ voxel brick grid is `4 x 4 x 4 = 64` cells (`ReverseBrickBits` is a `u64` occupancy mask).
    pub const UE58_VOXEL_BRICK_DIM: u32 = 4;
    pub const UE58_VOXEL_BRICK_CELLS: u32 = UE58_VOXEL_BRICK_DIM * UE58_VOXEL_BRICK_DIM * UE58_VOXEL_BRICK_DIM;
    /// UE 5.8.3 `NANITE_UV_FLOAT_NUM_EXPONENT_BITS` & `NANITE_UV_FLOAT_NUM_MANTISSA_BITS`.
    pub const UE58_UV_FLOAT_EXPONENT_BITS: u32 = 5;
    pub const UE58_UV_FLOAT_MANTISSA_BITS: u32 = 14;

    /// Safety cap on a single root/streamable Nanite page read (16 MiB).
    pub const MAX_SAFE_PAGE_BYTES: usize = 16 * 1024 * 1024;
    /// Safety cap on `RootData` total buffer size (128 MiB).
    pub const MAX_SAFE_ROOT_DATA_BYTES: usize = 128 * 1024 * 1024;
    /// Safety cap on `StreamablePages` total bulk buffer size (512 MiB).
    pub const MAX_SAFE_STREAMABLE_BULK_BYTES: u64 = 512 * 1024 * 1024;

    // --- FByteBulkData (FBulkDataBase, sizeof = 0x28 at Nanite::FResources + 0x10) ---
    // Verified against ArkAscended.exe (TS=0x8B49AECB) in FBulkData::Copy (0x017EC050),
    // FBulkData::Unlock (0x017EC460), FBulkData::RemoveBulkData (0x017EC4B0),
    // FOwnedBulkDataPtr::~FOwnedBulkDataPtr (0x017EBC00), and FResources::~FResources (0x03487A92).

    /// `FByteBulkData::Data` (`void*` direct when `(Flags & 0x4000_0000) == 0`, else `FOwnedBulkDataPtr*`).
    pub const FBULKDATA_DATA_PTR: u64 = 0x0000;
    /// `FByteBulkData::BulkDataSize` (5-byte little-endian 40-bit unsigned byte count).
    /// Verified @ `0x017EC06F..0x017EC0AC`.
    pub const FBULKDATA_SIZE_5B: u64 = 0x0008;
    /// `FByteBulkData::BulkDataOffset` (5-byte little-endian 40-bit offset in `.ubulk`).
    /// Verified @ `0x017EBD28..0x017EBD6F`.
    pub const FBULKDATA_OFFSET_5B: u64 = 0x000D;
    /// `FByteBulkData::LockStatus` (`u8`). Verified @ `0x017EC466`.
    pub const FBULKDATA_LOCK_STATUS: u64 = 0x0013;
    /// `FByteBulkData::BulkDataFlags` (`u32`). Verified @ `0x017EC0BD`, `0x03487A92`.
    pub const FBULKDATA_FLAGS: u64 = 0x0014;
    /// `BULKDATA_MemoryMapped` / `FOwnedBulkDataPtr` indirection bit (`bit 30` = `0x4000_0000`).
    /// Verified @ `0x017EC0BD`, `0x017EC477`, `0x017EC4C7`, `0x03487A92`.
    pub const FBULKDATA_FLAG_OWNED_PTR: u32 = 0x4000_0000;

    /// `sizeof(FOwnedBulkDataPtr)` = `0x18` (24 bytes). Verified @ `0x017EBC46` (`mov edx, 18h`).
    pub const FOWNED_BULK_DATA_SIZEOF: usize = 0x0018;
    /// `FOwnedBulkDataPtr::AllocatedData` (`void*`). Verified @ `0x017EC0C6`, `0x017EBC09`.
    pub const FOWNED_BULK_DATA_ALLOCATED_PTR: u64 = 0x0000;
    /// `FOwnedBulkDataPtr::MappedHandle` (`IMappedFileHandle*`). Verified @ `0x017EBC33`.
    pub const FOWNED_BULK_DATA_MAPPED_HANDLE: u64 = 0x0008;
    /// `FOwnedBulkDataPtr::MappedRegion` (`IMappedFileRegion*`). Verified @ `0x017EC0D3`, `0x017EBC18`.
    pub const FOWNED_BULK_DATA_MAPPED_REGION: u64 = 0x0010;
    /// `IMappedFileRegion::MappedPtr` (`const uint8*`). Verified @ `0x017EC0DC` (`mov rbx, [rbx+8]`).
    pub const IMAPPED_FILE_REGION_MAPPED_PTR: u64 = 0x0008;

    // --- Nanite::FStreamingManager (GStreamingManager singleton @ exe_base + 0x0DAB3490) ---
    // Verified in InstallReadyPages (0x0349F250..0x034A11FB), caller 0x0349EF22, and 0x0349CC80.

    /// Global singleton `Nanite::GStreamingManager` RVA in `ArkAscended.exe` (`TS=0x8B49AECB`).
    /// Verified @ `0x0349EF22`: `lea rcx, [14DAB3490h]; call InstallReadyPages`.
    pub const GSTREAMING_MANAGER_RVA: u64 = 0x0DAB_3490;
    /// `FStreamingManager::RegisteredResources.Data` (`TArray` slot stride `0x30` = 48 B).
    /// Verified @ `0x0349F894..0x0349F8D5`.
    pub const FSM_REGISTERED_RESOURCES_DATA: u64 = 0x0010;
    /// `FStreamingManager::RegisteredResources.Num` (`u32`). Verified @ `0x0349F88B`.
    pub const FSM_REGISTERED_RESOURCES_NUM: u64 = 0x0018;
    /// Stride of each `RegisteredResources` entry (`6 * 8 = 0x30` bytes). Verified @ `0x0349F898..0x0349F89C`.
    pub const FSM_REGISTERED_RESOURCE_STRIDE: usize = 0x0030;
    /// `RegisteredResources[slot] + 0x10`: `Nanite::FResources*`. Verified @ `0x0349F8D5`.
    pub const FSM_REGISTERED_RESOURCE_PTR: u64 = 0x0010;
    /// `RegisteredResources[slot] + 0x18`: `RuntimeResourceID` (`u32`). Verified @ `0x0349F89F`.
    pub const FSM_REGISTERED_RESOURCE_ID: u64 = 0x0018;
    /// `RegisteredResources[slot] + 0x1C`: `VirtualPageRangeStart` (`u32`). Verified @ `0x0349F8E6`.
    pub const FSM_REGISTERED_RESOURCE_VPAGE_START: u64 = 0x001C;
    /// `RegisteredResources[slot] + 0x28`: `Flags` (`u32`, bit 0 = invalid/evicted). Verified @ `0x0349F8AA..0x0349F8AF`.
    pub const FSM_REGISTERED_RESOURCE_FLAGS: u64 = 0x0028;
    /// Slot index mask for `RuntimeResourceID` (`0x1FFFF`). Verified @ `0x0349F886`.
    pub const FSM_RESOURCE_ID_INDEX_MASK: u32 = 0x0001_FFFF;
    /// `FStreamingManager::MaxStreamingPages` (`u32`). Verified @ `0x0349F808`, `0x0349E223`.
    pub const FSM_MAX_STREAMING_PAGES: u64 = 0x028C;
    /// `FStreamingManager::MaxPendingPages` (`u32`). Verified @ `0x0349F2A9`, `0x0349F815`.
    pub const FSM_MAX_PENDING_PAGES: u64 = 0x029C;
    /// `FStreamingManager::NextPendingPageIndex` (`u32`). Verified @ `0x0349F2B7`.
    pub const FSM_NEXT_PENDING_PAGE_INDEX: u64 = 0x02A8;
    /// `FStreamingManager::NumPendingPages` (`u32`). Verified @ `0x0349F2B1`.
    pub const FSM_NUM_PENDING_PAGES: u64 = 0x02AC;
    /// `FStreamingManager::RegisteredPages` (`TArray<FRegisteredPage>`, stride `0x0C`). Verified @ `0x0349CC8C`, `0x0349F836`.
    pub const FSM_REGISTERED_PAGES: u64 = 0x0560;
    /// `sizeof(FRegisteredPage)` = `12` bytes (`RuntimeResourceID`, `PageIndex`, `MaxHierarchyDepth`). Verified @ `0x0349CC99..0x0349CCA1`.
    pub const FSM_REGISTERED_PAGE_STRIDE: usize = 0x000C;
    /// `FStreamingManager::RegisteredPageFixupChunks` (`TArray<FFixupChunk*>`). Verified @ `0x0349F936`.
    pub const FSM_REGISTERED_PAGE_FIXUPS: u64 = 0x0570;
    /// `FStreamingManager::RegisteredVirtualPages` (`TArray<uint16>`, `0xFFFF` = not installed). Verified @ `0x0349F8FD`, `0x0349FAE9`.
    pub const FSM_REGISTERED_VIRTUAL_PAGES: u64 = 0x0580;
    /// `FStreamingManager::PendingPages` (`TArray<FPendingPage>`, stride `0x28` = 40 B). Verified @ `0x0349F826`.
    pub const FSM_PENDING_PAGES: u64 = 0x05B0;
    /// `sizeof(FPendingPage)` = `0x28` (40 bytes). Verified @ `0x0349F822..0x0349F832` (`[rax + (idx*5)*8]`).
    pub const FSM_PENDING_PAGE_STRIDE: usize = 0x0028;
    /// `FPendingPage::Memory` handle (`uint8**` -> raw page buffer starting with `0x464E`). Verified @ `0x0349F8B8..0x0349F8CF`.
    pub const FSM_PENDING_PAGE_MEM_HANDLE: u64 = 0x0000;
    /// `FPendingPage::GPUPageIndex` (`u32`). Verified @ `0x0349F82D`.
    pub const FSM_PENDING_PAGE_GPU_INDEX: u64 = 0x0010;
    /// `FPendingPage::InstallKey.RuntimeResourceID` (`u32`). Verified @ `0x0349F870`.
    pub const FSM_PENDING_PAGE_RESOURCE_ID: u64 = 0x0014;
    /// `FPendingPage::InstallKey.PageIndex` (`u32`). Verified @ `0x0349F8DE`.
    pub const FSM_PENDING_PAGE_INDEX: u64 = 0x0018;
    /// `FStreamingManager::NumPendingPagesReady` (`u32`). Verified @ `0x0349F27D`.
    pub const FSM_NUM_PENDING_PAGES_READY: u64 = 0x062C;
    /// Minimum readable span of `Nanite::FStreamingManager`.
    pub const FSM_MIN_SIZEOF: usize = 0x0640;
}

/// Fail-closed error type returned by Nanite header and bitstream decoders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NaniteDecodeError {
    TruncatedHeader(&'static str),
    InvalidFixupMagic {
        expected: u16,
        actual: u16,
    },
    InvalidFixupSize {
        computed: usize,
        available: usize,
    },
    InvalidClusterCount(u32),
    InvalidTexCoordCount(u32),
    InvalidClusterGeometry {
        cluster_index: usize,
        num_verts: u32,
        num_tris: u32,
    },
    InvalidOffset {
        field: &'static str,
        offset: usize,
        limit: usize,
    },
    InvalidBitWidth(u32),
    BitStreamEof {
        bit_pos: usize,
        requested: u32,
        total_bits: usize,
    },
    InvalidVertexIndex {
        cluster_index: usize,
        vertex: u32,
        num_verts: u32,
    },
    InvalidMaterialTable {
        cluster_index: usize,
        offset: usize,
        count: usize,
    },
    NonFiniteGeometry {
        cluster_index: usize,
    },
}

impl fmt::Display for NaniteDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader(what) => write!(f, "truncated Nanite {what}"),
            Self::InvalidFixupMagic { expected, actual } => {
                write!(
                    f,
                    "invalid FFixupChunk magic: expected 0x{expected:04X}, got 0x{actual:04X}"
                )
            }
            Self::InvalidFixupSize { computed, available } => {
                write!(f, "FFixupChunk size {computed} exceeds available {available} bytes")
            }
            Self::InvalidClusterCount(n) => write!(f, "invalid Nanite cluster count: {n}"),
            Self::InvalidTexCoordCount(n) => write!(f, "invalid Nanite texcoord count: {n}"),
            Self::InvalidClusterGeometry {
                cluster_index,
                num_verts,
                num_tris,
            } => write!(
                f,
                "cluster {cluster_index} has invalid geometry (verts={num_verts}, tris={num_tris})"
            ),
            Self::InvalidOffset { field, offset, limit } => {
                write!(f, "Nanite {field} offset {offset} out of bounds (limit {limit})")
            }
            Self::InvalidBitWidth(w) => write!(f, "invalid Nanite bitstream read width: {w}"),
            Self::BitStreamEof {
                bit_pos,
                requested,
                total_bits,
            } => write!(
                f,
                "Nanite bitstream EOF at bit {bit_pos} requesting {requested} bits (total {total_bits})"
            ),
            Self::InvalidVertexIndex {
                cluster_index,
                vertex,
                num_verts,
            } => write!(
                f,
                "cluster {cluster_index} references vertex {vertex} >= num_verts {num_verts}"
            ),
            Self::InvalidMaterialTable {
                cluster_index,
                offset,
                count,
            } => write!(
                f,
                "cluster {cluster_index} has out-of-bounds material table (offset={offset}, count={count})"
            ),
            Self::NonFiniteGeometry { cluster_index } => {
                write!(f, "cluster {cluster_index} produced non-finite position/normal/UV")
            }
        }
    }
}

impl std::error::Error for NaniteDecodeError {}

/// Exact reason a `UStaticMesh` decode fell back to classic `LODResources` instead of returning
/// Nanite clusters. Every early `None`/`Err`/`continue` exit in the budgeted/ex decoders maps to
/// one variant here so parity audits never see a blind "unspecified fallback" again (Stage 3B.3:
/// 75 foliage meshes incl. `BigPalm_SM`/`Kapok_SM` all reported the same generic string).
/// `Display` emits a stable `snake_case_code:detail` token suitable for `fallback_reason`.
#[derive(Debug, Clone, PartialEq)]
pub enum NaniteFallbackReason {
    /// `static_mesh_ptr` sits outside a valid user range (`UStaticMesh::RenderData` unreadable).
    StaticMeshPtrOutOfRange { addr: u64 },
    /// `[static_mesh + 0xF0]` (`FStaticMeshRenderData*`) could not be read.
    RenderDataUnreadable { static_mesh_ptr: u64 },
    /// `FStaticMeshRenderData*` is null/unmapped/non-canonical.
    RenderDataPtrInvalid { render_data_ptr: u64 },
    /// `[render_data + 0x40]` (`NaniteResourcesPtr`) could not be read.
    NaniteResourcesPtrUnreadable { render_data_ptr: u64 },
    /// `NaniteResourcesPtr == 0`.
    NaniteResourcesPtrNull,
    /// `Nanite::FResources*` is unmapped or smaller than `sizeof(FResources)` (`0x128`).
    NaniteResourcesPtrInvalid { resources_ptr: u64 },
    /// Pointer chain was readable but an inner `Nanite::FResources` field failed:
    /// a `TArray`/`FByteBulkData` header read, bounds/scalar reads, or the precision sanity
    /// guard in [`read_nanite_resources_at`].
    ResourcesHeaderUnreadable,
    /// `NaniteResourcesMeta::has_nanite_data()` is false: no page streaming states, no root
    /// pages, and no resident/streamable/registered payload (classic mesh or never-streamed asset).
    NoNaniteData {
        page_streaming_states_num: u32,
        num_root_pages: u32,
        root_data_len: u32,
        streamable_pages_size: u64,
        num_resident_clusters: u32,
        runtime_resource_id: u32,
        resource_flags: u32,
    },
    /// `has_nanite_data()` is true but neither `RootData` nor `StreamablePages` is CPU-resident
    /// and the resource is not registered with `GStreamingManager` (DDC/`.ucas`-only payload;
    /// `StreamablePages` flags/size preserved verbatim for the audit).
    NoResidentPages {
        root_data_len: u32,
        streamable_pages_data_ptr: u64,
        streamable_pages_size: u64,
        streamable_pages_flags: u32,
        page_streaming_states_num: u32,
        num_root_pages: u32,
        runtime_resource_id: u32,
        root_page_index: i32,
        resource_flags: u32,
    },
    /// `read_nanite_page_streaming_states` returned `None` (state array ptr unmapped/read failed).
    PageStreamingStatesUnreadable {
        page_streaming_states_ptr: u64,
        page_streaming_states_num: u32,
    },
    /// Page streaming states resolved to zero entries (including the `> MAX_SAFE_ARRAY_ELEMENTS` cap).
    PageStreamingStatesEmpty { page_streaming_states_num: u32 },
    /// A root page slice could not be cut from `RootData` (evicted, zero/oversized `bulk_size`,
    /// or `bulk_offset + bulk_size` past `root_data_len`).
    RootPageBytesUnavailable {
        page_index: u32,
        bulk_offset: u32,
        bulk_size: u32,
        root_data_len: u32,
        root_data_ptr: u64,
    },
    /// A streaming page slice was unavailable from resident `StreamablePages`, staged
    /// `GStreamingManager::PendingPages`, and the caller loader (bulk flags preserved verbatim).
    StreamablePageBytesUnavailable {
        page_index: u32,
        bulk_offset: u32,
        bulk_size: u32,
        streamable_pages_size: u64,
        streamable_pages_data_ptr: u64,
        streamable_pages_flags: u32,
    },
    /// All metadata checks passed but the underlying `read_bytes` failed.
    PageReadFailed { page_index: u32 },
    /// Page bytes were obtained but header parsing failed closed (`FFixupChunk` magic,
    /// cluster count, truncated disk headers, ...).
    PageHeaderParseFailed { page_index: u32, source: NaniteDecodeError },
    /// Every root and streaming page attempt failed; wraps the first exact page error.
    NoPagesParsed {
        root_pages_attempted: u32,
        streamable_pages_attempted: u32,
        first_error: Box<NaniteFallbackReason>,
    },
    /// Pages parsed but hierarchy/fixup/LOD selection yielded zero clusters.
    NoClustersSelected { parsed_pages: usize },
    /// Clusters were selected but every one failed cluster decode; wraps the first exact error.
    AllClustersFailedDecode {
        selected_clusters: usize,
        first_error: String,
    },
    /// Clusters decoded but merged output had zero positions/indices.
    ZeroOutputTriangles { decoded_clusters: usize },
}

impl NaniteFallbackReason {
    /// Stable machine-readable code prefix (also the leading token of `Display`).
    pub fn code(&self) -> &'static str {
        match self {
            Self::StaticMeshPtrOutOfRange { .. } => "static_mesh_ptr_out_of_range",
            Self::RenderDataUnreadable { .. } => "render_data_unreadable",
            Self::RenderDataPtrInvalid { .. } => "render_data_ptr_invalid",
            Self::NaniteResourcesPtrUnreadable { .. } => "nanite_resources_ptr_unreadable",
            Self::NaniteResourcesPtrNull => "nanite_resources_ptr_null",
            Self::NaniteResourcesPtrInvalid { .. } => "nanite_resources_ptr_invalid",
            Self::ResourcesHeaderUnreadable => "nanite_resources_header_unreadable",
            Self::NoNaniteData { .. } => "no_nanite_data",
            Self::NoResidentPages { .. } => "no_root_data_or_streamable_pages",
            Self::PageStreamingStatesUnreadable { .. } => "page_streaming_states_unreadable",
            Self::PageStreamingStatesEmpty { .. } => "page_streaming_states_empty",
            Self::RootPageBytesUnavailable { .. } => "root_page_bytes_unavailable",
            Self::StreamablePageBytesUnavailable { .. } => "streamable_page_bytes_unavailable",
            Self::PageReadFailed { .. } => "page_read_failed",
            Self::PageHeaderParseFailed { .. } => "invalid_page_header",
            Self::NoPagesParsed { .. } => "no_pages_parsed",
            Self::NoClustersSelected { .. } => "no_clusters_selected",
            Self::AllClustersFailedDecode { .. } => "cluster_decode_err",
            Self::ZeroOutputTriangles { .. } => "zero_output_tris",
        }
    }
}

impl fmt::Display for NaniteFallbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaticMeshPtrOutOfRange { addr } => {
                write!(f, "static_mesh_ptr_out_of_range:addr=0x{addr:X}")
            }
            Self::RenderDataUnreadable { static_mesh_ptr } => write!(
                f,
                "render_data_unreadable:static_mesh_ptr=0x{static_mesh_ptr:X}"
            ),
            Self::RenderDataPtrInvalid { render_data_ptr } => {
                write!(f, "render_data_ptr_invalid:ptr=0x{render_data_ptr:X}")
            }
            Self::NaniteResourcesPtrUnreadable { render_data_ptr } => write!(
                f,
                "nanite_resources_ptr_unreadable:render_data_ptr=0x{render_data_ptr:X}"
            ),
            Self::NaniteResourcesPtrNull => write!(f, "nanite_resources_ptr_null"),
            Self::NaniteResourcesPtrInvalid { resources_ptr } => {
                write!(f, "nanite_resources_ptr_invalid:ptr=0x{resources_ptr:X}")
            }
            Self::ResourcesHeaderUnreadable => write!(
                f,
                "nanite_resources_header_unreadable:inner FResources TArray/bulk/scalar read or precision sanity failed"
            ),
            Self::NoNaniteData {
                page_streaming_states_num,
                num_root_pages,
                root_data_len,
                streamable_pages_size,
                num_resident_clusters,
                runtime_resource_id,
                resource_flags,
            } => write!(
                f,
                "no_nanite_data:page_streaming_states={page_streaming_states_num} num_root_pages={num_root_pages} root_data_len={root_data_len} streamable_pages_size={streamable_pages_size} num_resident_clusters={num_resident_clusters} runtime_resource_id=0x{runtime_resource_id:08X} resource_flags=0x{resource_flags:08X}"
            ),
            Self::NoResidentPages {
                root_data_len,
                streamable_pages_data_ptr,
                streamable_pages_size,
                streamable_pages_flags,
                page_streaming_states_num,
                num_root_pages,
                runtime_resource_id,
                root_page_index,
                resource_flags,
            } => write!(
                f,
                "no_root_data_or_streamable_pages:root_data_len={root_data_len} streamable_pages_data_ptr=0x{streamable_pages_data_ptr:X} streamable_pages_size={streamable_pages_size} bulk_data_flags_0x{streamable_pages_flags:08X} page_streaming_states={page_streaming_states_num} num_root_pages={num_root_pages} runtime_resource_id=0x{runtime_resource_id:08X} root_page_index={root_page_index} resource_flags=0x{resource_flags:08X}"
            ),
            Self::PageStreamingStatesUnreadable { page_streaming_states_ptr, page_streaming_states_num } => write!(
                f,
                "page_streaming_states_unreadable:ptr=0x{page_streaming_states_ptr:X} num={page_streaming_states_num}"
            ),
            Self::PageStreamingStatesEmpty { page_streaming_states_num } => write!(
                f,
                "page_streaming_states_empty:declared_num={page_streaming_states_num}"
            ),
            Self::RootPageBytesUnavailable { page_index, bulk_offset, bulk_size, root_data_len, root_data_ptr } => write!(
                f,
                "root_page_bytes_unavailable:page={page_index} bulk_offset={bulk_offset} bulk_size={bulk_size} root_data_len={root_data_len} root_data_ptr=0x{root_data_ptr:X}"
            ),
            Self::StreamablePageBytesUnavailable {
                page_index,
                bulk_offset,
                bulk_size,
                streamable_pages_size,
                streamable_pages_data_ptr,
                streamable_pages_flags,
            } => write!(
                f,
                "streamable_page_bytes_unavailable:page={page_index} bulk_offset={bulk_offset} bulk_size={bulk_size} streamable_pages_size={streamable_pages_size} streamable_pages_data_ptr=0x{streamable_pages_data_ptr:X} bulk_data_flags_0x{streamable_pages_flags:08X}"
            ),
            Self::PageReadFailed { page_index } => write!(f, "page_read_failed:page={page_index}"),
            Self::PageHeaderParseFailed { page_index, source } => {
                write!(f, "invalid_page_header:page={page_index}: {source}")
            }
            Self::NoPagesParsed { root_pages_attempted, streamable_pages_attempted, first_error } => write!(
                f,
                "no_pages_parsed:root_attempted={root_pages_attempted} streamable_attempted={streamable_pages_attempted} first_error={first_error}"
            ),
            Self::NoClustersSelected { parsed_pages } => {
                write!(f, "no_clusters_selected:parsed_pages={parsed_pages}")
            }
            Self::AllClustersFailedDecode { selected_clusters, first_error } => write!(
                f,
                "cluster_decode_err:selected={selected_clusters} first={first_error}"
            ),
            Self::ZeroOutputTriangles { decoded_clusters } => {
                write!(f, "zero_output_tris:decoded_clusters={decoded_clusters}")
            }
        }
    }
}

impl std::error::Error for NaniteFallbackReason {}

fn no_nanite_data_reason(m: &NaniteResourcesMeta) -> NaniteFallbackReason {
    NaniteFallbackReason::NoNaniteData {
        page_streaming_states_num: m.page_streaming_states_num,
        num_root_pages: m.num_root_pages,
        root_data_len: m.root_data_len,
        streamable_pages_size: m.streamable_pages_size,
        num_resident_clusters: m.num_resident_clusters,
        runtime_resource_id: m.runtime_resource_id,
        resource_flags: m.resource_flags,
    }
}

fn no_resident_pages_reason(m: &NaniteResourcesMeta) -> NaniteFallbackReason {
    NaniteFallbackReason::NoResidentPages {
        root_data_len: m.root_data_len,
        streamable_pages_data_ptr: m.streamable_pages_data_ptr,
        streamable_pages_size: m.streamable_pages_size,
        streamable_pages_flags: m.streamable_pages_flags,
        page_streaming_states_num: m.page_streaming_states_num,
        num_root_pages: m.num_root_pages,
        runtime_resource_id: m.runtime_resource_id,
        root_page_index: m.root_page_index,
        resource_flags: m.resource_flags,
    }
}

// ---------------------------------------------------------------------------
// Local LE byte helpers (zero unsafe)
// ---------------------------------------------------------------------------

#[inline]
fn rd_u16(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

#[inline]
fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn rd_i32(b: &[u8], off: usize) -> Option<i32> {
    rd_u32(b, off).map(|v| v as i32)
}

#[inline]
fn rd_f32(b: &[u8], off: usize) -> Option<f32> {
    rd_u32(b, off).map(f32::from_bits)
}

#[inline]
fn mem_read_u16(reader: &impl MemoryReader, addr: u64) -> Option<u16> {
    let mut b = [0u8; 2];
    reader.read_bytes(addr, &mut b).then(|| u16::from_le_bytes(b))
}

#[inline]
fn mem_read_u32(reader: &impl MemoryReader, addr: u64) -> Option<u32> {
    let mut b = [0u8; 4];
    reader.read_bytes(addr, &mut b).then(|| u32::from_le_bytes(b))
}

// ---------------------------------------------------------------------------
// Safe memory-reader structures (UE 5.8.3 Nanite::FResources & Hierarchy)
// ---------------------------------------------------------------------------

/// `FBoxSphereBounds3f` (`28` bytes at `Nanite::FResources + 0xB8`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NaniteBounds {
    pub origin: [f32; 3],
    pub box_extent: [f32; 3],
    pub sphere_radius: f32,
}

/// Safe, probe-guarded snapshot of UE 5.8.3 `Nanite::FResources` header metadata.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NaniteResourcesMeta {
    pub render_data_ptr: u64,
    pub resources_ptr: u64,
    pub root_data_ptr: u64,
    pub root_data_len: u32,
    pub streamable_pages_ptr: u64,
    pub streamable_pages_data_ptr: u64,
    pub streamable_pages_size: u64,
    pub streamable_pages_flags: u32,
    pub hierarchy_nodes_ptr: u64,
    pub hierarchy_nodes_num: u32,
    pub hierarchy_root_offsets_ptr: u64,
    pub hierarchy_root_offsets_num: u32,
    pub page_streaming_states_ptr: u64,
    pub page_streaming_states_num: u32,
    pub page_dependencies_ptr: u64,
    pub page_dependencies_num: u32,
    pub page_range_lookup_ptr: u64,
    pub page_range_lookup_num: u32,
    pub mesh_bounds: NaniteBounds,
    pub num_root_pages: u32,
    pub position_precision: i32,
    pub normal_precision: i32,
    pub tangent_precision: i32,
    pub num_input_triangles: u32,
    pub num_clusters: u32,
    pub num_input_vertices: u32,
    pub num_input_meshes: u16,
    pub num_input_texcoords: u16,
    pub resource_flags: u32,
    pub voxel_materials_mask: u64,
    pub runtime_resource_id: u32,
    pub hierarchy_offset: i32,
    pub root_page_index: i32,
    pub num_resident_clusters: u32,
    pub persistent_hash: u32,
}

impl NaniteResourcesMeta {
    /// Mirrors UE 5.8.3 `Nanite::FResources::HasValidData()` (verified @ `0x03648A77..0x03648A7F`
    /// & `0x034876B6`): non-empty `PageStreamingStates`, `NumRootPages > 0`, and either CPU-resident
    /// `RootData` or registered/streamable Nanite pages (UE5 frees `RootData` after GPU upload unless retained).
    #[inline]
    pub const fn has_nanite_data(&self) -> bool {
        self.resources_ptr != 0
            && self.page_streaming_states_num > 0
            && self.num_root_pages > 0
            && (self.root_data_len > 0
                || self.streamable_pages_size > 0
                || self.num_resident_clusters > 0
                || self.runtime_resource_id != u32::MAX)
    }

    /// True if CPU-resident `RootData` bytes can be read directly from `root_data_ptr`.
    #[inline]
    pub fn has_resident_root_data(&self) -> bool {
        self.has_nanite_data()
            && self.root_data_len > 0
            && (self.root_data_len as usize) <= offsets::MAX_SAFE_ROOT_DATA_BYTES
            && is_valid_user_range(self.root_data_ptr, self.root_data_len as usize)
    }

    /// True if CPU-resident `StreamablePages` (`FByteBulkData` direct or `FOwnedBulkDataPtr`)
    /// holds readable streaming pages (`page_streaming_states_num > num_root_pages`).
    #[inline]
    pub fn has_resident_streamable_pages(&self) -> bool {
        self.has_nanite_data()
            && self.page_streaming_states_num > self.num_root_pages
            && self.streamable_pages_data_ptr != 0
            && self.streamable_pages_size > 0
            && self.streamable_pages_size <= offsets::MAX_SAFE_STREAMABLE_BULK_BYTES
            && is_valid_user_range(
                self.streamable_pages_data_ptr,
                (self.streamable_pages_size as usize).min(offsets::MAX_SAFE_PAGE_BYTES),
            )
    }

    /// True if `NANITE_RESOURCE_FLAG_STREAMING_DATA_IN_DDC` (bit 0) is set.
    #[inline]
    pub const fn is_streaming_data_in_ddc(&self) -> bool {
        (self.resource_flags & offsets::NANITE_RESOURCE_FLAG_STREAMING_DATA_IN_DDC) != 0
    }

    /// True if `FStreamingManager::Add` has registered this resource (`RuntimeResourceID != 0xFFFFFFFF`).
    #[inline]
    pub const fn is_registered_in_streaming_manager(&self) -> bool {
        self.runtime_resource_id != u32::MAX && self.root_page_index >= 0
    }

    /// Exact first reason this header cannot yield CPU-resident Nanite geometry, or `None` when
    /// resident root or streamable pages exist. Pure metadata check (no memory reads): distinguishes
    /// classic/never-streamed meshes (`NoNaniteData`) from DDC/`.ucas`-only payloads whose
    /// `RootData` was released after GPU upload (`NoResidentPages`, incl. verbatim bulk flags).
    pub fn diagnose_missing_data(&self) -> Option<NaniteFallbackReason> {
        if self.resources_ptr == 0 {
            return Some(NaniteFallbackReason::NaniteResourcesPtrNull);
        }
        if !self.has_nanite_data() {
            return Some(no_nanite_data_reason(self));
        }
        if !self.has_resident_root_data() && !self.has_resident_streamable_pages() {
            return Some(no_resident_pages_reason(self));
        }
        None
    }
}

/// Binary-verified UE 5.8.3 `FPageStreamingState` (`20` bytes = `0x14`, `0x03487510`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageStreamingState {
    pub bulk_offset: u32,
    pub bulk_size: u32,
    pub page_size: u32,
    pub dependencies_start: u32,
    pub dependencies_num: u16,
    pub max_hierarchy_depth: u8,
    pub flags: u8,
}

impl PageStreamingState {
    /// Parse a single 20-byte `FPageStreamingState` from little-endian bytes.
    pub fn parse(raw: &[u8]) -> Option<Self> {
        if raw.len() < offsets::FPAGE_STREAMING_STATE_STRIDE {
            return None;
        }
        Some(Self {
            bulk_offset: rd_u32(raw, 0x00)?,
            bulk_size: rd_u32(raw, 0x04)?,
            page_size: rd_u32(raw, 0x08)?,
            dependencies_start: rd_u32(raw, 0x0C)?,
            dependencies_num: rd_u16(raw, 0x10)?,
            max_hierarchy_depth: raw[0x12],
            flags: raw[0x13],
        })
    }

    /// True if `NANITE_PAGE_FLAG_RELATIVE_ENCODING` is set (`0x0349FA87`).
    #[inline]
    pub const fn is_relative_encoding(&self) -> bool {
        (self.flags & offsets::NANITE_PAGE_FLAG_RELATIVE_ENCODING) != 0
    }
}

/// One of 4 child slices inside a UE 5.8.3 `FPackedHierarchyNode` (`240` bytes, `0x034871E0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HierarchyNodeSlice {
    pub lod_bounds: [f32; 4],
    pub box_bounds_center: [f32; 3],
    pub box_bounds_extent: [f32; 3],
    pub min_lod_error: f32,
    pub max_parent_lod_error: f32,
    pub child_start_reference: u32,
    pub resource_page_range_key: u32,
    pub misc2_word1: u32,
    pub misc2_word2: u32,
}

impl HierarchyNodeSlice {
    /// True if this slice points to a resident leaf cluster group rather than an internal BVH node.
    /// In UE 5.8.3 (`ApplyFixups` `0x0349C6BC..0x0349C6DA`), a leaf slice encodes
    /// `child_start_reference = (page_index << 8) | first_cluster_in_page` and has `is_leaf` bit set in `misc2`.
    #[inline]
    pub const fn is_enabled(&self) -> bool {
        self.child_start_reference != u32::MAX && self.box_bounds_extent[0] >= 0.0
    }

    /// Decodes leaf `(page_index, first_cluster_in_page)` using `NANITE_MAX_CLUSTERS_PER_PAGE_BITS = 8`
    /// (verified @ `0x0349C6D7`).
    #[inline]
    pub const fn leaf_page_and_cluster(&self) -> (u32, u32) {
        let page = self.child_start_reference >> offsets::NANITE_MAX_CLUSTERS_PER_PAGE_BITS;
        let cluster = self.child_start_reference & ((1 << offsets::NANITE_MAX_CLUSTERS_PER_PAGE_BITS) - 1);
        (page, cluster)
    }

    /// Leaf cluster count (when bit 0 of `misc2_word1` indicates leaf group part, low bits store count).
    #[inline]
    pub const fn is_leaf(&self) -> bool {
        (self.misc2_word1 & 1) != 0
    }

    /// Number of clusters in a leaf group part (`(misc2_word1 >> 1) & 0x7F`, clamped to `>= 1`).
    #[inline]
    pub const fn leaf_cluster_count(&self) -> u32 {
        let count = (self.misc2_word1 >> 1) & 0x7F;
        if count == 0 {
            1
        } else {
            count
        }
    }
}

/// Binary-verified UE 5.8.3 `FPackedHierarchyNode` (`240` bytes = `0xF0`, 4 child slices).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PackedHierarchyNode {
    pub children: [HierarchyNodeSlice; offsets::FPACKED_HIERARCHY_NODE_FANOUT],
}

impl PackedHierarchyNode {
    /// Parse a 240-byte `FPackedHierarchyNode` matching `0x034871E0..0x034874F3`.
    pub fn parse(raw: &[u8]) -> Option<Self> {
        if raw.len() < offsets::FPACKED_HIERARCHY_NODE_STRIDE {
            return None;
        }
        let mut children = [HierarchyNodeSlice {
            lod_bounds: [0.0; 4],
            box_bounds_center: [0.0; 3],
            box_bounds_extent: [0.0; 3],
            min_lod_error: 0.0,
            max_parent_lod_error: 0.0,
            child_start_reference: u32::MAX,
            resource_page_range_key: 0,
            misc2_word1: 0,
            misc2_word2: 0,
        }; offsets::FPACKED_HIERARCHY_NODE_FANOUT];

        for (i, child) in children.iter_mut().enumerate() {
            let b0 = i * 16;
            let m0 = 0x40 + i * 16;
            let m1 = 0x80 + i * 16;
            let m2 = 0xC0 + i * 12;

            let lod_bounds = [
                rd_f32(raw, b0)?,
                rd_f32(raw, b0 + 4)?,
                rd_f32(raw, b0 + 8)?,
                rd_f32(raw, b0 + 12)?,
            ];
            let box_bounds_center = [rd_f32(raw, m0)?, rd_f32(raw, m0 + 4)?, rd_f32(raw, m0 + 8)?];
            let err_packed = rd_u32(raw, m0 + 12)?;
            let min_lod_error = f16_to_f32((err_packed & 0xFFFF) as u16);
            let max_parent_lod_error = f16_to_f32(((err_packed >> 16) & 0xFFFF) as u16);

            let box_bounds_extent = [rd_f32(raw, m1)?, rd_f32(raw, m1 + 4)?, rd_f32(raw, m1 + 8)?];
            let child_start_reference = rd_u32(raw, m1 + 12)?;

            let resource_page_range_key = rd_u32(raw, m2)?;
            let misc2_word1 = rd_u32(raw, m2 + 4)?;
            let misc2_word2 = rd_u32(raw, m2 + 8)?;

            *child = HierarchyNodeSlice {
                lod_bounds,
                box_bounds_center,
                box_bounds_extent,
                min_lod_error,
                max_parent_lod_error,
                child_start_reference,
                resource_page_range_key,
                misc2_word1,
                misc2_word2,
            };
        }

        Some(Self { children })
    }
}

/// Cluster selection target produced by traversing `FPackedHierarchyNode` for a LOD error budget.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HierarchyClusterRef {
    pub page_index: u32,
    pub first_cluster: u32,
    pub num_clusters: u32,
    pub min_lod_error: f32,
    pub max_parent_lod_error: f32,
}

/// Traverse `FPackedHierarchyNode` BVH starting at `root_node_index` to collect leaf cluster
/// groups satisfying `target_lod_error` without double-selecting parent & child levels.
pub fn select_hierarchy_clusters(
    nodes: &[PackedHierarchyNode],
    root_node_index: usize,
    target_lod_error: f32,
) -> Vec<HierarchyClusterRef> {
    let mut out = Vec::new();
    if root_node_index >= nodes.len() {
        return out;
    }
    let threshold = target_lod_error.max(0.0);
    let mut stack = Vec::with_capacity(64);
    stack.push(root_node_index);
    // Hard visited guard against cyclic/corrupted hierarchy indices in live memory.
    let mut visited = 0usize;
    let max_visits = nodes.len().min(65_536);

    while let Some(node_idx) = stack.pop() {
        if visited >= max_visits {
            break;
        }
        visited += 1;
        let Some(node) = nodes.get(node_idx) else {
            continue;
        };
        for child in &node.children {
            if !child.is_enabled() {
                continue;
            }
            if child.is_leaf() {
                // Accept leaf if its parent error exceeds our budget (or budget is 0 = full detail).
                let parent_too_coarse =
                    threshold <= 0.0 || child.max_parent_lod_error > threshold || child.max_parent_lod_error <= 0.0;
                if parent_too_coarse {
                    let (page_index, first_cluster) = child.leaf_page_and_cluster();
                    out.push(HierarchyClusterRef {
                        page_index,
                        first_cluster,
                        num_clusters: child.leaf_cluster_count(),
                        min_lod_error: child.min_lod_error,
                        max_parent_lod_error: child.max_parent_lod_error,
                    });
                }
            } else {
                // Descend into internal node if its finest child can still improve on `threshold`.
                let next_idx = child.child_start_reference as usize;
                if next_idx < nodes.len() && (threshold <= 0.0 || child.max_parent_lod_error > threshold) {
                    stack.push(next_idx);
                }
            }
        }
    }
    out
}

/// Safely reads UE 5.8.3 `Nanite::FResources` header metadata from a `FStaticMeshRenderData*`.
///
/// Returns `None` if `render_data_ptr` is invalid, `NaniteResourcesPtr` (`+0x40`) is null/unmapped,
/// or the `Nanite::FResources` struct cannot be safely read. For classic non-Nanite static meshes
/// whose `NaniteResourcesPtr` points to an empty `Nanite::FResources`, returns `Some(meta)` with
/// `meta.has_nanite_data() == false` so callers can distinguish classic meshes cleanly.
pub fn read_nanite_resources_header(reader: &impl MemoryReader, render_data_ptr: u64) -> Option<NaniteResourcesMeta> {
    if !is_valid_user_range(render_data_ptr, 0x48) {
        return None;
    }
    let res_ptr =
        reader.read_u64(render_data_ptr.checked_add(offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR)?)?;
    if !is_valid_user_range(res_ptr, offsets::FRESOURCES_SIZEOF) {
        return None;
    }
    read_nanite_resources_at(reader, render_data_ptr, res_ptr)
}

/// Convenience wrapper reading `UStaticMesh::RenderData` (`+0xF0`) -> `NaniteResourcesPtr` (`+0x40`).
pub fn read_static_mesh_nanite_header(reader: &impl MemoryReader, static_mesh_ptr: u64) -> Option<NaniteResourcesMeta> {
    if !is_valid_user_range(static_mesh_ptr, (offsets::USTATIC_MESH_RENDER_DATA + 8) as usize) {
        return None;
    }
    let render_data_ptr = reader.read_u64(static_mesh_ptr.checked_add(offsets::USTATIC_MESH_RENDER_DATA)?)?;
    read_nanite_resources_header(reader, render_data_ptr)
}

/// Stepwise diagnosis for when [`read_static_mesh_nanite_header`] returned `None`: re-walks the
/// `UStaticMesh -> RenderData (+0xF0) -> NaniteResourcesPtr (+0x40) -> FResources` chain and
/// reports the first unreadable link. If every link is readable, the failure is inside
/// [`read_nanite_resources_at`] field reads and collapses to `ResourcesHeaderUnreadable`.
pub fn diagnose_static_mesh_nanite_header(reader: &impl MemoryReader, static_mesh_ptr: u64) -> NaniteFallbackReason {
    if !is_valid_user_range(static_mesh_ptr, (offsets::USTATIC_MESH_RENDER_DATA + 8) as usize) {
        return NaniteFallbackReason::StaticMeshPtrOutOfRange { addr: static_mesh_ptr };
    }
    let Some(render_data_ptr) = static_mesh_ptr
        .checked_add(offsets::USTATIC_MESH_RENDER_DATA)
        .and_then(|a| reader.read_u64(a))
    else {
        return NaniteFallbackReason::RenderDataUnreadable { static_mesh_ptr };
    };
    if !is_valid_user_range(render_data_ptr, 0x48) {
        return NaniteFallbackReason::RenderDataPtrInvalid { render_data_ptr };
    }
    let Some(resources_ptr) = render_data_ptr
        .checked_add(offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR)
        .and_then(|a| reader.read_u64(a))
    else {
        return NaniteFallbackReason::NaniteResourcesPtrUnreadable { render_data_ptr };
    };
    if resources_ptr == 0 {
        return NaniteFallbackReason::NaniteResourcesPtrNull;
    }
    if !is_valid_user_range(resources_ptr, offsets::FRESOURCES_SIZEOF) {
        return NaniteFallbackReason::NaniteResourcesPtrInvalid { resources_ptr };
    }
    NaniteFallbackReason::ResourcesHeaderUnreadable
}

/// Pure-metadata diagnosis mirroring [`read_nanite_root_page_bytes`] guards (no memory reads).
fn diagnose_root_page_bytes(
    meta: &NaniteResourcesMeta,
    states: &[PageStreamingState],
    root_page_index: u32,
) -> NaniteFallbackReason {
    let st = states.get(root_page_index as usize);
    let (bulk_offset, bulk_size) = st.map(|s| (s.bulk_offset, s.bulk_size)).unwrap_or((0, 0));
    if !meta.has_resident_root_data()
        || st.is_none()
        || bulk_size == 0
        || (bulk_size as usize) > offsets::MAX_SAFE_PAGE_BYTES
        || (bulk_offset as usize).saturating_add(bulk_size as usize) > meta.root_data_len as usize
        || meta
            .root_data_ptr
            .checked_add(u64::from(bulk_offset))
            .is_none_or(|a| !is_valid_user_range(a, bulk_size as usize))
    {
        return NaniteFallbackReason::RootPageBytesUnavailable {
            page_index: root_page_index,
            bulk_offset,
            bulk_size,
            root_data_len: meta.root_data_len,
            root_data_ptr: meta.root_data_ptr,
        };
    }
    NaniteFallbackReason::PageReadFailed {
        page_index: root_page_index,
    }
}

/// Pure-metadata diagnosis mirroring [`read_nanite_streamable_page_bytes`] guards (no memory reads);
/// preserves `StreamablePages` bulk flags verbatim for the audit trail.
fn diagnose_streamable_page_bytes(
    meta: &NaniteResourcesMeta,
    states: &[PageStreamingState],
    page_index: u32,
) -> NaniteFallbackReason {
    let st = states.get(page_index as usize);
    let (bulk_offset, bulk_size) = st.map(|s| (s.bulk_offset, s.bulk_size)).unwrap_or((0, 0));
    if !meta.has_resident_streamable_pages()
        || page_index < meta.num_root_pages
        || st.is_none()
        || bulk_size == 0
        || (bulk_size as usize) > offsets::MAX_SAFE_PAGE_BYTES
        || u64::from(bulk_offset).saturating_add(u64::from(bulk_size)) > meta.streamable_pages_size
        || meta
            .streamable_pages_data_ptr
            .checked_add(u64::from(bulk_offset))
            .is_none_or(|a| !is_valid_user_range(a, bulk_size as usize))
    {
        return NaniteFallbackReason::StreamablePageBytesUnavailable {
            page_index,
            bulk_offset,
            bulk_size,
            streamable_pages_size: meta.streamable_pages_size,
            streamable_pages_data_ptr: meta.streamable_pages_data_ptr,
            streamable_pages_flags: meta.streamable_pages_flags,
        };
    }
    NaniteFallbackReason::PageReadFailed { page_index }
}

/// Reads `Nanite::FResources` directly from a verified `resources_ptr` (shared by StaticMesh and SkeletalMesh).
pub fn read_nanite_resources_at(
    reader: &impl MemoryReader,
    render_data_ptr: u64,
    res_ptr: u64,
) -> Option<NaniteResourcesMeta> {
    if !is_valid_user_range(res_ptr, offsets::FRESOURCES_SIZEOF) {
        return None;
    }
    let root_data = read_byte_tarray_header(reader, res_ptr + offsets::FRESOURCES_ROOT_DATA)?;
    let (streamable_pages_ptr, streamable_pages_data_ptr, streamable_pages_size, streamable_pages_flags) =
        resolve_byte_bulk_data(reader, res_ptr + offsets::FRESOURCES_STREAMABLE_PAGES)?;
    let hierarchy_nodes = reader.read_tarray_header(res_ptr + offsets::FRESOURCES_HIERARCHY_NODES)?;
    let hierarchy_roots = reader.read_tarray_header(res_ptr + offsets::FRESOURCES_HIERARCHY_ROOT_OFFSETS)?;
    let page_states = reader.read_tarray_header(res_ptr + offsets::FRESOURCES_PAGE_STREAMING_STATES)?;
    let page_deps = reader.read_tarray_header(res_ptr + offsets::FRESOURCES_PAGE_DEPENDENCIES)?;
    let page_ranges = reader.read_tarray_header(res_ptr + offsets::FRESOURCES_PAGE_RANGE_LOOKUP)?;

    let bounds_base = res_ptr + offsets::FRESOURCES_MESH_BOUNDS;
    let origin = [
        reader.read_f32(bounds_base)?,
        reader.read_f32(bounds_base + 4)?,
        reader.read_f32(bounds_base + 8)?,
    ];
    let box_extent = [
        reader.read_f32(bounds_base + 12)?,
        reader.read_f32(bounds_base + 16)?,
        reader.read_f32(bounds_base + 20)?,
    ];
    let sphere_radius = reader.read_f32(bounds_base + 24)?;

    let num_root_pages = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_ROOT_PAGES)?;
    let position_precision = reader.read_i32(res_ptr + offsets::FRESOURCES_POSITION_PRECISION)?;
    let normal_precision = reader.read_i32(res_ptr + offsets::FRESOURCES_NORMAL_PRECISION)?;
    let tangent_precision = reader.read_i32(res_ptr + offsets::FRESOURCES_TANGENT_PRECISION)?;
    let num_input_triangles = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_INPUT_TRIANGLES)?;
    let num_clusters = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_CLUSTERS)?;
    let num_input_vertices = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_INPUT_VERTICES)?;
    let num_input_meshes = mem_read_u16(reader, res_ptr + offsets::FRESOURCES_NUM_INPUT_MESHES)?;
    let num_input_texcoords = mem_read_u16(reader, res_ptr + offsets::FRESOURCES_NUM_INPUT_TEXCOORDS)?;
    let resource_flags = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_RESOURCE_FLAGS)?;
    let voxel_materials_mask = reader.read_u64(res_ptr + offsets::FRESOURCES_VOXEL_MATERIALS_MASK)?;
    let runtime_resource_id = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_RUNTIME_RESOURCE_ID)?;
    let hierarchy_offset = reader.read_i32(res_ptr + offsets::FRESOURCES_HIERARCHY_OFFSET)?;
    let root_page_index = reader.read_i32(res_ptr + offsets::FRESOURCES_ROOT_PAGE_INDEX)?;
    let num_resident_clusters = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_RESIDENT_CLUSTERS)?;
    let persistent_hash = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_PERSISTENT_HASH)?;

    // Sanity-check precision ranges when Nanite data claims to be valid.
    if page_states.num > 0
        && num_root_pages > 0
        && (num_root_pages > page_states.num
            || position_precision < offsets::NANITE_MIN_POSITION_PRECISION * 2
            || position_precision > offsets::NANITE_MAX_POSITION_PRECISION * 2)
    {
        return None;
    }

    Some(NaniteResourcesMeta {
        render_data_ptr,
        resources_ptr: res_ptr,
        root_data_ptr: root_data.0,
        root_data_len: root_data.1,
        streamable_pages_ptr,
        streamable_pages_data_ptr,
        streamable_pages_size,
        streamable_pages_flags,
        hierarchy_nodes_ptr: hierarchy_nodes.data,
        hierarchy_nodes_num: hierarchy_nodes.num,
        hierarchy_root_offsets_ptr: hierarchy_roots.data,
        hierarchy_root_offsets_num: hierarchy_roots.num,
        page_streaming_states_ptr: page_states.data,
        page_streaming_states_num: page_states.num,
        page_dependencies_ptr: page_deps.data,
        page_dependencies_num: page_deps.num,
        page_range_lookup_ptr: page_ranges.data,
        page_range_lookup_num: page_ranges.num,
        mesh_bounds: NaniteBounds {
            origin,
            box_extent,
            sphere_radius,
        },
        num_root_pages,
        position_precision,
        normal_precision,
        tangent_precision,
        num_input_triangles,
        num_clusters,
        num_input_vertices,
        num_input_meshes,
        num_input_texcoords,
        resource_flags,
        voxel_materials_mask,
        runtime_resource_id,
        hierarchy_offset,
        root_page_index,
        num_resident_clusters,
        persistent_hash,
    })
}

/// Reads and resolves UE 5.8.3 `FByteBulkData` (`FBulkDataBase`, `0x28` bytes),
/// returning `(raw_ptr_field, resolved_cpu_data_ptr, bulk_size_bytes, bulk_flags)`.
///
/// Mirrors `FBulkData::Copy` (`0x017EC050..0x017EC0E0`):
/// - `BulkDataSize` is a 5-byte little-endian 40-bit unsigned integer at `+0x08..+0x0D`.
/// - When `(BulkDataFlags & 0x4000_0000) == 0`, `[+0x00]` is a direct `uint8*` pointer.
/// - When `(BulkDataFlags & 0x4000_0000) != 0`, `[+0x00]` is a `FOwnedBulkDataPtr*`:
///   use `[owned + 0x00]` (`AllocatedData`) if non-null, else `[owned + 0x10]` (`MappedRegion`) -> `[region + 0x08]` (`MappedPtr`).
pub fn resolve_byte_bulk_data(reader: &impl MemoryReader, bulk_addr: u64) -> Option<(u64, u64, u64, u32)> {
    if !is_valid_user_range(bulk_addr, 0x28) {
        return None;
    }
    let raw_ptr = reader.read_u64(bulk_addr + offsets::FBULKDATA_DATA_PTR)?;
    let mut size_bytes = [0u8; 5];
    if !reader.read_bytes(bulk_addr + offsets::FBULKDATA_SIZE_5B, &mut size_bytes) {
        return None;
    }
    let bulk_size = u64::from(size_bytes[0])
        | (u64::from(size_bytes[1]) << 8)
        | (u64::from(size_bytes[2]) << 16)
        | (u64::from(size_bytes[3]) << 24)
        | (u64::from(size_bytes[4]) << 32);
    let flags = mem_read_u32(reader, bulk_addr + offsets::FBULKDATA_FLAGS)?;

    let resolved_data_ptr = if raw_ptr == 0 {
        0
    } else if (flags & offsets::FBULKDATA_FLAG_OWNED_PTR) == 0 {
        raw_ptr
    } else if is_valid_user_range(raw_ptr, offsets::FOWNED_BULK_DATA_SIZEOF) {
        let alloc_ptr = reader
            .read_u64(raw_ptr + offsets::FOWNED_BULK_DATA_ALLOCATED_PTR)
            .unwrap_or(0);
        if alloc_ptr != 0 {
            alloc_ptr
        } else {
            let mapped_region = reader
                .read_u64(raw_ptr + offsets::FOWNED_BULK_DATA_MAPPED_REGION)
                .unwrap_or(0);
            if mapped_region != 0 && is_valid_user_range(mapped_region, 0x10) {
                reader
                    .read_u64(mapped_region + offsets::IMAPPED_FILE_REGION_MAPPED_PTR)
                    .unwrap_or(0)
            } else {
                0
            }
        }
    } else {
        0
    };

    Some((raw_ptr, resolved_data_ptr, bulk_size, flags))
}

/// Reads a `TArray<u8>` header allowing up to `MAX_SAFE_ROOT_DATA_BYTES` (larger than
/// `MAX_SAFE_ARRAY_ELEMENTS` because multi-root-page meshes can exceed 1 MiB of byte data).
fn read_byte_tarray_header(reader: &impl MemoryReader, addr: u64) -> Option<(u64, u32)> {
    let mut raw = [0u8; 16];
    if !reader.read_bytes(addr, &mut raw) {
        return None;
    }
    let data = u64::from_le_bytes(raw[0..8].try_into().ok()?);
    let num = i32::from_le_bytes(raw[8..12].try_into().ok()?);
    let max = i32::from_le_bytes(raw[12..16].try_into().ok()?);
    if num < 0 || max < 0 || num > max || (num as usize) > offsets::MAX_SAFE_ROOT_DATA_BYTES {
        return None;
    }
    if num > 0 && !is_valid_user_range(data, num as usize) {
        return None;
    }
    Some((data, num as u32))
}

/// Safely reads `Nanite::FResources::PageStreamingStates` (`20` bytes per entry).
pub fn read_nanite_page_streaming_states(
    reader: &impl MemoryReader,
    meta: &NaniteResourcesMeta,
) -> Option<Vec<PageStreamingState>> {
    let count = meta.page_streaming_states_num as usize;
    if count == 0 || count > MAX_SAFE_ARRAY_ELEMENTS {
        return Some(Vec::new());
    }
    let byte_len = count.checked_mul(offsets::FPAGE_STREAMING_STATE_STRIDE)?;
    if !is_valid_user_range(meta.page_streaming_states_ptr, byte_len) {
        return None;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(meta.page_streaming_states_ptr, &mut raw) {
        return None;
    }
    let mut states = Vec::with_capacity(count);
    for chunk in raw.chunks_exact(offsets::FPAGE_STREAMING_STATE_STRIDE) {
        states.push(PageStreamingState::parse(chunk)?);
    }
    Some(states)
}

/// Safely reads `Nanite::FResources::HierarchyNodes` (`240` bytes per `FPackedHierarchyNode`).
pub fn read_nanite_hierarchy_nodes(
    reader: &impl MemoryReader,
    meta: &NaniteResourcesMeta,
) -> Option<Vec<PackedHierarchyNode>> {
    let count = meta.hierarchy_nodes_num as usize;
    if count == 0 || count > MAX_SAFE_ARRAY_ELEMENTS {
        return Some(Vec::new());
    }
    let byte_len = count.checked_mul(offsets::FPACKED_HIERARCHY_NODE_STRIDE)?;
    if !is_valid_user_range(meta.hierarchy_nodes_ptr, byte_len) {
        return None;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(meta.hierarchy_nodes_ptr, &mut raw) {
        return None;
    }
    let mut nodes = Vec::with_capacity(count);
    for chunk in raw.chunks_exact(offsets::FPACKED_HIERARCHY_NODE_STRIDE) {
        nodes.push(PackedHierarchyNode::parse(chunk)?);
    }
    Some(nodes)
}

/// Safely copies one resident root page (`root_page_index < meta.num_root_pages`) from
/// `Nanite::FResources::RootData` using `PageStreamingStates[root_page_index]`.
///
/// The returned bytes start at `FFixupChunk` (`Magic == 0x464E`) followed immediately by
/// `PageDiskData` (`PageSize` bytes), matching `ProcessNewResources` (`0x0349E200..0x0349E2E9`).
pub fn read_nanite_root_page_bytes(
    reader: &impl MemoryReader,
    meta: &NaniteResourcesMeta,
    states: &[PageStreamingState],
    root_page_index: u32,
) -> Option<Vec<u8>> {
    if !meta.has_resident_root_data() || root_page_index >= meta.num_root_pages {
        return None;
    }
    let st = states.get(root_page_index as usize)?;
    let bulk_off = st.bulk_offset as usize;
    let bulk_size = st.bulk_size as usize;
    if bulk_size == 0 || bulk_size > offsets::MAX_SAFE_PAGE_BYTES {
        return None;
    }
    let end = bulk_off.checked_add(bulk_size)?;
    if end > meta.root_data_len as usize {
        return None;
    }
    let addr = meta.root_data_ptr.checked_add(bulk_off as u64)?;
    if !is_valid_user_range(addr, bulk_size) {
        return None;
    }
    let mut buf = vec![0u8; bulk_size];
    reader.read_bytes(addr, &mut buf).then_some(buf)
}

/// Safely reads `Nanite::FResources::HierarchyRootOffsets` (`TArray<uint32>` at `+0x48`).
pub fn read_nanite_hierarchy_root_offsets(reader: &impl MemoryReader, meta: &NaniteResourcesMeta) -> Option<Vec<u32>> {
    let count = meta.hierarchy_root_offsets_num as usize;
    if count == 0 || count > MAX_SAFE_ARRAY_ELEMENTS {
        return Some(Vec::new());
    }
    let byte_len = count.checked_mul(4)?;
    if !is_valid_user_range(meta.hierarchy_root_offsets_ptr, byte_len) {
        return None;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(meta.hierarchy_root_offsets_ptr, &mut raw) {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for chunk in raw.chunks_exact(4) {
        out.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(out)
}

/// Safely reads `Nanite::FResources::PageDependencies` (`TArray<uint16>` at `+0x68`).
pub fn read_nanite_page_dependencies(reader: &impl MemoryReader, meta: &NaniteResourcesMeta) -> Option<Vec<u16>> {
    let count = meta.page_dependencies_num as usize;
    if count == 0 || count > MAX_SAFE_ARRAY_ELEMENTS {
        return Some(Vec::new());
    }
    let byte_len = count.checked_mul(2)?;
    if !is_valid_user_range(meta.page_dependencies_ptr, byte_len) {
        return None;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(meta.page_dependencies_ptr, &mut raw) {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for chunk in raw.chunks_exact(2) {
        out.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    Some(out)
}

/// Safely reads `Nanite::FResources::PageRangeLookup` (`TArray<FPageRangeKey>` / `u32` at `+0xA8`).
/// Binary-verified @ `0x03488181`, `0x034ADAC0`.
pub fn read_nanite_page_range_lookup(reader: &impl MemoryReader, meta: &NaniteResourcesMeta) -> Option<Vec<u32>> {
    let count = meta.page_range_lookup_num as usize;
    if count == 0 || count > MAX_SAFE_ARRAY_ELEMENTS {
        return Some(Vec::new());
    }
    let byte_len = count.checked_mul(4)?;
    if !is_valid_user_range(meta.page_range_lookup_ptr, byte_len) {
        return None;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(meta.page_range_lookup_ptr, &mut raw) {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for chunk in raw.chunks_exact(4) {
        out.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(out)
}

/// Safely copies one CPU-resident streaming page (`page_index >= meta.num_root_pages`) from
/// `Nanite::FResources::StreamablePages` (`FByteBulkData` at `+0x10`, supporting both direct
/// bulk pointers and `FOwnedBulkDataPtr` -> `AllocatedData` / `MappedRegion->MappedPtr`).
pub fn read_nanite_streamable_page_bytes(
    reader: &impl MemoryReader,
    meta: &NaniteResourcesMeta,
    states: &[PageStreamingState],
    page_index: u32,
) -> Option<Vec<u8>> {
    if !meta.has_resident_streamable_pages() || page_index < meta.num_root_pages {
        return None;
    }
    let st = states.get(page_index as usize)?;
    let bulk_off = u64::from(st.bulk_offset);
    let bulk_size = st.bulk_size as usize;
    if bulk_size == 0 || bulk_size > offsets::MAX_SAFE_PAGE_BYTES {
        return None;
    }
    let end = bulk_off.checked_add(bulk_size as u64)?;
    if end > meta.streamable_pages_size {
        return None;
    }
    let addr = meta.streamable_pages_data_ptr.checked_add(bulk_off)?;
    if !is_valid_user_range(addr, bulk_size) {
        return None;
    }
    let mut buf = vec![0u8; bulk_size];
    reader.read_bytes(addr, &mut buf).then_some(buf)
}

/// Scans `Nanite::GStreamingManager::PendingPages` (`exe_base + 0x0DAB3490 + 0x5B0`, stride `0x28`)
/// for CPU-staged leaf pages matching `meta.runtime_resource_id` whose staging buffer begins with
/// `NANITE_FIXUP_MAGIC` (`0x464E`), verified against `InstallReadyPages` (`0x0349F826..0x0349F8DF`).
pub fn read_streaming_manager_staged_pages(
    reader: &impl MemoryReader,
    exe_base: u64,
    meta: &NaniteResourcesMeta,
    states: &[PageStreamingState],
) -> BTreeMap<u32, Vec<u8>> {
    let mut out = BTreeMap::new();
    if exe_base == 0 || !meta.is_registered_in_streaming_manager() || states.len() <= meta.num_root_pages as usize {
        return out;
    }
    let Some(sm_ptr) = exe_base.checked_add(offsets::GSTREAMING_MANAGER_RVA) else {
        return out;
    };
    if !is_valid_user_range(sm_ptr, offsets::FSM_MIN_SIZEOF) {
        return out;
    }
    let Some(pending_hdr) = reader.read_tarray_header(sm_ptr + offsets::FSM_PENDING_PAGES) else {
        return out;
    };
    let count = (pending_hdr.num as usize).min(4_096);
    if count == 0 {
        return out;
    }
    let Some(byte_len) = count.checked_mul(offsets::FSM_PENDING_PAGE_STRIDE) else {
        return out;
    };
    if !is_valid_user_range(pending_hdr.data, byte_len) {
        return out;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(pending_hdr.data, &mut raw) {
        return out;
    }

    for entry in raw.chunks_exact(offsets::FSM_PENDING_PAGE_STRIDE) {
        let Some(res_id) = rd_u32(entry, offsets::FSM_PENDING_PAGE_RESOURCE_ID as usize) else {
            continue;
        };
        if res_id != meta.runtime_resource_id {
            continue;
        }
        let Some(page_idx) = rd_u32(entry, offsets::FSM_PENDING_PAGE_INDEX as usize) else {
            continue;
        };
        if page_idx < meta.num_root_pages || (page_idx as usize) >= states.len() {
            continue;
        }
        if out.contains_key(&page_idx) {
            continue;
        }
        let mem_handle = u64::from_le_bytes(entry[0..8].try_into().unwrap());
        if !is_valid_user_range(mem_handle, 8) {
            continue;
        }
        let Some(page_buf_ptr) = reader.read_u64(mem_handle) else {
            continue;
        };
        let st = &states[page_idx as usize];
        let bulk_size = st.bulk_size as usize;
        if bulk_size < offsets::FFIXUP_CHUNK_HEADER_SIZE
            || bulk_size > offsets::MAX_SAFE_PAGE_BYTES
            || !is_valid_user_range(page_buf_ptr, bulk_size)
        {
            continue;
        }
        if mem_read_u16(reader, page_buf_ptr) != Some(offsets::NANITE_FIXUP_MAGIC) {
            continue;
        }
        let mut buf = vec![0u8; bulk_size];
        if reader.read_bytes(page_buf_ptr, &mut buf) {
            out.insert(page_idx, buf);
        }
    }
    out
}

/// Inspects `Nanite::GStreamingManager::RegisteredResources` (`+0x10`) and
/// `RegisteredVirtualPages` (`+0x580`, `TArray<uint16>`) to list all streaming page indices
/// (`>= num_root_pages`) currently installed on the GPU (`GPUPageIndex != 0xFFFF`).
pub fn read_streaming_manager_resident_virtual_pages(
    reader: &impl MemoryReader,
    exe_base: u64,
    meta: &NaniteResourcesMeta,
    states: &[PageStreamingState],
) -> Vec<u32> {
    let mut resident = Vec::new();
    if exe_base == 0 || !meta.is_registered_in_streaming_manager() || states.len() <= meta.num_root_pages as usize {
        return resident;
    }
    let Some(sm_ptr) = exe_base.checked_add(offsets::GSTREAMING_MANAGER_RVA) else {
        return resident;
    };
    if !is_valid_user_range(sm_ptr, offsets::FSM_MIN_SIZEOF) {
        return resident;
    }
    let Some(res_data) = reader.read_u64(sm_ptr + offsets::FSM_REGISTERED_RESOURCES_DATA) else {
        return resident;
    };
    let Some(res_num) = mem_read_u32(reader, sm_ptr + offsets::FSM_REGISTERED_RESOURCES_NUM) else {
        return resident;
    };
    let slot_idx = meta.runtime_resource_id & offsets::FSM_RESOURCE_ID_INDEX_MASK;
    if slot_idx >= res_num {
        return resident;
    }
    let Some(slot_addr) =
        res_data.checked_add(u64::from(slot_idx).saturating_mul(offsets::FSM_REGISTERED_RESOURCE_STRIDE as u64))
    else {
        return resident;
    };
    if !is_valid_user_range(slot_addr, offsets::FSM_REGISTERED_RESOURCE_STRIDE) {
        return resident;
    }
    if mem_read_u32(reader, slot_addr + offsets::FSM_REGISTERED_RESOURCE_ID) != Some(meta.runtime_resource_id) {
        return resident;
    }
    if mem_read_u32(reader, slot_addr + offsets::FSM_REGISTERED_RESOURCE_FLAGS).unwrap_or(1) & 1 != 0 {
        return resident;
    }
    let Some(vpage_start) = mem_read_u32(reader, slot_addr + offsets::FSM_REGISTERED_RESOURCE_VPAGE_START) else {
        return resident;
    };
    let Some(vpages_hdr) = reader.read_tarray_header(sm_ptr + offsets::FSM_REGISTERED_VIRTUAL_PAGES) else {
        return resident;
    };
    let num_vpages = vpages_hdr.num as usize;
    let first_idx = vpage_start as usize + meta.num_root_pages as usize;
    let count = states.len() - meta.num_root_pages as usize;
    if first_idx.saturating_add(count) > num_vpages {
        return resident;
    }
    let Some(read_addr) = vpages_hdr.data.checked_add((first_idx as u64).saturating_mul(2)) else {
        return resident;
    };
    let byte_len = count * 2;
    if !is_valid_user_range(read_addr, byte_len) {
        return resident;
    }
    let mut raw = vec![0u8; byte_len];
    if !reader.read_bytes(read_addr, &mut raw) {
        return resident;
    }
    for (i, chunk) in raw.chunks_exact(2).enumerate() {
        let gpu_page = u16::from_le_bytes([chunk[0], chunk[1]]);
        if gpu_page != u16::MAX {
            resident.push(meta.num_root_pages + i as u32);
        }
    }
    resident
}

// ---------------------------------------------------------------------------
// FFixupChunk, FPageDiskHeader, FClusterDiskHeader, FPackedCluster, BitReader
// ---------------------------------------------------------------------------

/// Binary-verified UE 5.8.3 `FFixupChunk::FHeader` (`24` bytes = `0x18`, `0x0349C502` & `0x0349E230`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixupChunkHeader {
    pub magic: u16,
    pub num_group_fixups: u16,
    pub num_part_fixups: u16,
    pub num_clusters: u16,
    pub num_reconsider_pages: u16,
    pub padding: u16,
    pub num_parent_fixups: u32,
    pub num_hierarchy_locations: u32,
    pub num_cluster_indices: u32,
}

impl FixupChunkHeader {
    /// Parse and validate `FFixupChunk::FHeader` (`Magic == 0x464E`).
    pub fn parse(bytes: &[u8]) -> Result<Self, NaniteDecodeError> {
        if bytes.len() < offsets::FFIXUP_CHUNK_HEADER_SIZE {
            return Err(NaniteDecodeError::TruncatedHeader("FFixupChunk"));
        }
        let magic = rd_u16(bytes, 0x00).ok_or(NaniteDecodeError::TruncatedHeader("FFixupChunk"))?;
        if magic != offsets::NANITE_FIXUP_MAGIC {
            return Err(NaniteDecodeError::InvalidFixupMagic {
                expected: offsets::NANITE_FIXUP_MAGIC,
                actual: magic,
            });
        }
        Ok(Self {
            magic,
            num_group_fixups: rd_u16(bytes, 0x02).unwrap_or(0),
            num_part_fixups: rd_u16(bytes, 0x04).unwrap_or(0),
            num_clusters: rd_u16(bytes, 0x06).unwrap_or(0),
            num_reconsider_pages: rd_u16(bytes, 0x08).unwrap_or(0),
            padding: rd_u16(bytes, 0x0A).unwrap_or(0),
            num_parent_fixups: rd_u32(bytes, 0x0C).unwrap_or(0),
            num_hierarchy_locations: rd_u32(bytes, 0x10).unwrap_or(0),
            num_cluster_indices: rd_u32(bytes, 0x14).unwrap_or(0),
        })
    }

    /// Exact UE 5.8.3 `FFixupChunk::GetSize()` verified against `0x0349E230..0x0349E267`:
    /// `24 + 16*NumGroupFixups + 12*NumPartFixups + 10*NumParentFixups + 4*NumHierarchyLocations + 2*NumReconsiderPages + NumClusterIndices`.
    pub fn total_byte_size(&self) -> Option<usize> {
        let mut sz: usize = offsets::FFIXUP_CHUNK_HEADER_SIZE;
        sz = sz.checked_add((self.num_group_fixups as usize).checked_mul(16)?)?;
        sz = sz.checked_add((self.num_part_fixups as usize).checked_mul(12)?)?;
        sz = sz.checked_add((self.num_parent_fixups as usize).checked_mul(10)?)?;
        sz = sz.checked_add((self.num_hierarchy_locations as usize).checked_mul(4)?)?;
        sz = sz.checked_add((self.num_reconsider_pages as usize).checked_mul(2)?)?;
        sz = sz.checked_add(self.num_cluster_indices as usize)?;
        Some(sz)
    }
}

/// Binary-verified UE 5.8.3 `FGroupFixup` (`16` bytes, `ApplyFixups` @ `0x0349C570..0x0349C7A7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupFixup {
    pub page_dependencies: u32,
    pub flags: u32,
    pub first_part_fixup: u16,
    pub num_part_fixups: u16,
    pub first_parent_fixup: u16,
    pub num_parent_fixups: u16,
}

/// Binary-verified UE 5.8.3 `FPartFixup` (`12` bytes, `ApplyFixups` @ `0x0349C636..0x0349C6CE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartFixup {
    pub page_index: u16,
    pub start_cluster_index: u8,
    pub leaf_counter: u8,
    pub first_hierarchy_location: u32,
    pub num_hierarchy_locations: u32,
}

/// Binary-verified UE 5.8.3 `FParentFixup` (`10` bytes, `ApplyFixups` @ `0x0349C7ED..0x0349CAAA`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParentFixup {
    pub page_index: u16,
    pub part_fixup_page_index: u16,
    pub part_fixup_index: u16,
    pub num_cluster_indices: u16,
    pub first_cluster_index: u16,
}

/// Complete parsed UE 5.8.3 `FFixupChunk` tables enabling exact, hole-free, non-overlapping
/// coarse-to-fine streaming cuts under strict per-mesh triangle budgets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFixupChunk {
    pub header: FixupChunkHeader,
    pub group_fixups: Vec<GroupFixup>,
    pub part_fixups: Vec<PartFixup>,
    pub parent_fixups: Vec<ParentFixup>,
    pub hierarchy_locations: Vec<u32>,
    pub cluster_indices: Vec<u8>,
}

impl ParsedFixupChunk {
    /// Parses all binary-verified `FFixupChunk` tables from `page_bytes` starting with `0x464E`.
    pub fn parse(page_bytes: &[u8]) -> Result<Self, NaniteDecodeError> {
        let header = FixupChunkHeader::parse(page_bytes)?;
        let total = header.total_byte_size().ok_or(NaniteDecodeError::InvalidFixupSize {
            computed: usize::MAX,
            available: page_bytes.len(),
        })?;
        if total > page_bytes.len() {
            return Err(NaniteDecodeError::InvalidFixupSize {
                computed: total,
                available: page_bytes.len(),
            });
        }

        let mut off = offsets::FFIXUP_CHUNK_HEADER_SIZE;
        let ng = header.num_group_fixups as usize;
        let mut group_fixups = Vec::with_capacity(ng);
        for _ in 0..ng {
            group_fixups.push(GroupFixup {
                page_dependencies: rd_u32(page_bytes, off).unwrap_or(0),
                flags: rd_u32(page_bytes, off + 4).unwrap_or(0),
                first_part_fixup: rd_u16(page_bytes, off + 8).unwrap_or(0),
                num_part_fixups: rd_u16(page_bytes, off + 10).unwrap_or(0),
                first_parent_fixup: rd_u16(page_bytes, off + 12).unwrap_or(0),
                num_parent_fixups: rd_u16(page_bytes, off + 14).unwrap_or(0),
            });
            off += 16;
        }

        let np = header.num_part_fixups as usize;
        let mut part_fixups = Vec::with_capacity(np);
        for _ in 0..np {
            part_fixups.push(PartFixup {
                page_index: rd_u16(page_bytes, off).unwrap_or(0),
                start_cluster_index: page_bytes[off + 2],
                leaf_counter: page_bytes[off + 3],
                first_hierarchy_location: rd_u32(page_bytes, off + 4).unwrap_or(0),
                num_hierarchy_locations: rd_u32(page_bytes, off + 8).unwrap_or(0),
            });
            off += 12;
        }

        let npar = header.num_parent_fixups as usize;
        let mut parent_fixups = Vec::with_capacity(npar);
        for _ in 0..npar {
            parent_fixups.push(ParentFixup {
                page_index: rd_u16(page_bytes, off).unwrap_or(0),
                part_fixup_page_index: rd_u16(page_bytes, off + 2).unwrap_or(0),
                part_fixup_index: rd_u16(page_bytes, off + 4).unwrap_or(0),
                num_cluster_indices: rd_u16(page_bytes, off + 6).unwrap_or(0),
                first_cluster_index: rd_u16(page_bytes, off + 8).unwrap_or(0),
            });
            off += 10;
        }

        let nh = header.num_hierarchy_locations as usize;
        let mut hierarchy_locations = Vec::with_capacity(nh);
        for _ in 0..nh {
            hierarchy_locations.push(rd_u32(page_bytes, off).unwrap_or(0));
            off += 4;
        }

        // Skip ReconsiderPages (`2 * NumReconsiderPages`).
        off += (header.num_reconsider_pages as usize) * 2;

        let nci = header.num_cluster_indices as usize;
        let cluster_indices = page_bytes[off..off + nci].to_vec();

        Ok(Self {
            header,
            group_fixups,
            part_fixups,
            parent_fixups,
            hierarchy_locations,
            cluster_indices,
        })
    }

    #[inline]
    pub fn has_hierarchy_fixups(&self) -> bool {
        !self.part_fixups.is_empty()
            && !self.parent_fixups.is_empty()
            && !self.cluster_indices.is_empty()
            && self
                .group_fixups
                .iter()
                .any(|g| g.num_part_fixups > 0 && g.num_parent_fixups > 0)
    }
}

/// Evaluates UE 5.8.3 `FPageRangeKey` residency (binary-verified @ `0x034ADA40..0x034ADB55`).
///
/// - Bit 30 (`0x4000_0000`): `HasStreamingPages` (when clear, all dependencies are root pages -> true).
/// - Bit 31 (`0x8000_0000`): `IsMultiRange` (recursively checks `PageRangeLookup[start..start+count]`).
/// - Bits 0..5: `count`, Bits 5..30: `start`.
pub fn page_range_key_is_resident(
    key: u32,
    page_range_lookup: &[u32],
    num_root_pages: u32,
    is_page_loaded: &impl Fn(u32) -> bool,
) -> bool {
    fn check_inner(
        key: u32,
        lookup: &[u32],
        num_root_pages: u32,
        is_page_loaded: &impl Fn(u32) -> bool,
        depth: u32,
    ) -> bool {
        if depth > 8 {
            return false;
        }
        // Bit 30 clear => no streaming page dependencies (root-only).
        if (key & (1u32 << 30)) == 0 {
            return true;
        }
        let count = key & 0x1F;
        if count == 0 {
            return true;
        }
        let is_multi = (key & (1u32 << 31)) != 0;
        let start = (key >> 5) & 0x01FF_FFFF;
        if is_multi {
            for i in 0..count {
                let Some(&sub_key) = lookup.get((start as usize).saturating_add(i as usize)) else {
                    return false;
                };
                if !check_inner(sub_key, lookup, num_root_pages, is_page_loaded, depth + 1) {
                    return false;
                }
            }
            true
        } else {
            for i in 0..count {
                let p = start.saturating_add(i);
                if p >= num_root_pages && !is_page_loaded(p) {
                    return false;
                }
            }
            true
        }
    }
    check_inner(key, page_range_lookup, num_root_pages, is_page_loaded, 0)
}

/// Strips an optional leading `FFixupChunk` (`0x464E`) and returns `(Option<FixupChunkHeader>, page_disk_bytes)`.
pub fn strip_fixup_chunk(page_bytes: &[u8]) -> Result<(Option<FixupChunkHeader>, &[u8]), NaniteDecodeError> {
    if page_bytes.len() >= offsets::FFIXUP_CHUNK_HEADER_SIZE
        && rd_u16(page_bytes, 0) == Some(offsets::NANITE_FIXUP_MAGIC)
    {
        let fixup = FixupChunkHeader::parse(page_bytes)?;
        let fixup_size = fixup.total_byte_size().ok_or(NaniteDecodeError::InvalidFixupSize {
            computed: usize::MAX,
            available: page_bytes.len(),
        })?;
        if fixup_size > page_bytes.len() {
            return Err(NaniteDecodeError::InvalidFixupSize {
                computed: fixup_size,
                available: page_bytes.len(),
            });
        }
        Ok((Some(fixup), &page_bytes[fixup_size..]))
    } else {
        Ok((None, page_bytes))
    }
}

/// `FPageDiskHeader` at offset `0` of `PageDiskData` (`28` bytes = 7 x `u32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageDiskHeader {
    pub num_clusters: u32,
    pub num_raw_float4s: u32,
    pub num_tex_coords: u32,
    pub num_vertex_refs: u32,
    pub decode_info_offset: u32,
    pub strip_bitmask_offset: u32,
    pub vertex_ref_bitmask_offset: u32,
}

impl PageDiskHeader {
    pub fn parse(bytes: &[u8]) -> Result<Self, NaniteDecodeError> {
        if bytes.len() < offsets::FPAGE_DISK_HEADER_SIZE {
            return Err(NaniteDecodeError::TruncatedHeader("FPageDiskHeader"));
        }
        let num_clusters = rd_u32(bytes, 0x00).unwrap_or(0);
        if num_clusters == 0 || (num_clusters as usize) > offsets::NANITE_MAX_CLUSTERS_PER_PAGE {
            return Err(NaniteDecodeError::InvalidClusterCount(num_clusters));
        }
        // Never reject a whole page over its texcoord-set count: multi-UV foliage/tree meshes
        // carry more sets than rocks (VT + lightmap + wind UV2 + ...). We only *consume* UV0/UV1
        // and skip extras, and per-cluster range bounds are still checked in `decode_single_cluster`.
        // Clamp the stored count to the UE 8-set ceiling so a corrupt/misdetected header cannot
        // produce an absurd DecodeInfo stride; genuine counts (<= 8) pass through untouched.
        let num_tex_coords = rd_u32(bytes, 0x08)
            .unwrap_or(0)
            .min(offsets::NANITE_MAX_TEXCOORDS as u32);
        Ok(Self {
            num_clusters,
            num_raw_float4s: rd_u32(bytes, 0x04).unwrap_or(0),
            num_tex_coords,
            num_vertex_refs: rd_u32(bytes, 0x0C).unwrap_or(0),
            decode_info_offset: rd_u32(bytes, 0x10).unwrap_or(0),
            strip_bitmask_offset: rd_u32(bytes, 0x14).unwrap_or(0),
            vertex_ref_bitmask_offset: rd_u32(bytes, 0x18).unwrap_or(0),
        })
    }
}

/// Per-cluster disk stream offsets (`FClusterDiskHeader`, `44` bytes = 11 x `u32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClusterDiskHeader {
    pub index_data_offset: u32,
    pub page_cluster_map_offset: u32,
    pub vertex_ref_data_offset: u32,
    pub low_bytes_data_offset: u32,
    pub mid_bytes_data_offset: u32,
    pub high_bytes_data_offset: u32,
    pub position_data_offset: u32,
    pub attribute_data_offset: u32,
    pub num_vertex_refs: u32,
    pub num_prev_ref_vertices_before_dwords_not_aligned: u32,
    pub num_prev_new_vertices_before_dwords_not_aligned: u32,
}

impl ClusterDiskHeader {
    pub fn parse(bytes: &[u8]) -> Result<Self, NaniteDecodeError> {
        if bytes.len() < offsets::FCLUSTER_DISK_HEADER_SIZE {
            return Err(NaniteDecodeError::TruncatedHeader("FClusterDiskHeader"));
        }
        Ok(Self {
            index_data_offset: rd_u32(bytes, 0x00).unwrap_or(0),
            page_cluster_map_offset: rd_u32(bytes, 0x04).unwrap_or(0),
            vertex_ref_data_offset: rd_u32(bytes, 0x08).unwrap_or(0),
            low_bytes_data_offset: rd_u32(bytes, 0x0C).unwrap_or(0),
            mid_bytes_data_offset: rd_u32(bytes, 0x10).unwrap_or(0),
            high_bytes_data_offset: rd_u32(bytes, 0x14).unwrap_or(0),
            position_data_offset: rd_u32(bytes, 0x18).unwrap_or(0),
            attribute_data_offset: rd_u32(bytes, 0x1C).unwrap_or(0),
            num_vertex_refs: rd_u32(bytes, 0x20).unwrap_or(0),
            num_prev_ref_vertices_before_dwords_not_aligned: rd_u32(bytes, 0x24).unwrap_or(0),
            num_prev_new_vertices_before_dwords_not_aligned: rd_u32(bytes, 0x28).unwrap_or(0),
        })
    }
}

/// Unpacked `FPackedCluster` (`4 x uint4` = `64` bytes SOA in `PageDiskData`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PackedClusterHeader {
    pub num_verts: u32,
    pub position_offset: u32,
    pub num_tris: u32,
    pub index_offset: u32,
    pub color_min: [u8; 4],
    pub color_bits: [u8; 4],
    pub group_index: u32,
    pub pos_start: [i32; 3],
    pub bits_per_index: u32,
    pub pos_precision: i32,
    pub pos_bits: [u32; 3],
    pub normal_precision: u32,
    pub tangent_precision: u32,
    pub bounds_center: [f32; 3],
    pub bounds_radius: f32,
    pub lod_error: f32,
    pub edge_length: f32,
    pub flags: u32,
    pub attribute_offset: u32,
    pub bits_per_attribute: u32,
    pub num_uvs: u32,
    pub has_tangents: bool,
    pub use_strip_indices: bool,
    pub material_encoding: u32,
}

impl PackedClusterHeader {
    /// Unpacks one cluster from the 4 SOA `uint4` stripes (`[w0..w3]`, `[w4..w7]`, `[w8..w11]`, `[w12..w15]`).
    pub fn unpack_from_words(w: [u32; 16], default_pos_prec: i32, default_norm_prec: i32) -> Self {
        let num_verts = w[0] & 0x1FF;
        let position_offset = w[0] >> 9;
        let num_tris = w[1] & 0xFF;
        let index_offset = w[1] >> 8;

        let color_min = w[2].to_le_bytes();
        let color_bits = [
            (w[3] & 0xF) as u8,
            ((w[3] >> 4) & 0xF) as u8,
            ((w[3] >> 8) & 0xF) as u8,
            ((w[3] >> 12) & 0xF) as u8,
        ];
        let group_index = w[3] >> 16;

        let pos_start = [w[4] as i32, w[5] as i32, w[6] as i32];

        // Word 7: BitsPerIndex(3) | PosPrecEncoded(6) | PosBitsX(5) | PosBitsY(5) | PosBitsZ(5) | NormPrec(4) | TanPrec(4)
        let bits_per_index_raw = w[7] & 0x7;
        let bits_per_index = if bits_per_index_raw == 0 {
            8
        } else {
            bits_per_index_raw + 1
        };
        let pos_prec_raw = ((w[7] >> 3) & 0x3F) as i32;
        let pos_precision = if pos_prec_raw == 0 {
            default_pos_prec
        } else {
            pos_prec_raw + offsets::NANITE_MIN_POSITION_PRECISION - 1
        };
        let pos_bits = [(w[7] >> 9) & 0x1F, (w[7] >> 14) & 0x1F, (w[7] >> 19) & 0x1F];
        let norm_raw = (w[7] >> 24) & 0xF;
        let normal_precision = if norm_raw == 0 {
            default_norm_prec.clamp(0, offsets::NANITE_MAX_NORMAL_QUANTIZATION_BITS as i32) as u32
        } else {
            norm_raw.min(offsets::NANITE_MAX_NORMAL_QUANTIZATION_BITS)
        };
        let tangent_precision = ((w[7] >> 28) & 0xF).min(offsets::NANITE_MAX_TANGENT_QUANTIZATION_BITS);

        let bounds_center = [f32::from_bits(w[8]), f32::from_bits(w[9]), f32::from_bits(w[10])];
        let bounds_radius = f32::from_bits(w[11]);

        let lod_error = f16_to_f32((w[12] & 0xFFFF) as u16);
        let edge_length = f16_to_f32(((w[12] >> 16) & 0xFFFF) as u16);

        let flags = w[13] & 0xFFFF;
        let use_strip_indices = ((w[13] >> 16) & 1) != 0;
        let has_tangents = ((w[13] >> 17) & 1) != 0;
        let num_uvs = ((w[13] >> 18) & 0x7).min(offsets::NANITE_MAX_TEXCOORDS as u32);

        let bits_per_attribute = w[14] & 0x3FF;
        let attribute_offset = w[14] >> 10;

        let material_encoding = w[15];

        Self {
            num_verts,
            position_offset,
            num_tris,
            index_offset,
            color_min,
            color_bits,
            group_index,
            pos_start,
            bits_per_index,
            pos_precision,
            pos_bits,
            normal_precision,
            tangent_precision,
            bounds_center,
            bounds_radius,
            lod_error,
            edge_length,
            flags,
            attribute_offset,
            bits_per_attribute,
            num_uvs,
            has_tangents,
            use_strip_indices,
            material_encoding,
        }
    }
}

/// Per-cluster, per-channel UV dequantization range (`FUVRange`, `32` bytes in `DecodeInfo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UvRange {
    pub min: [i32; 2],
    pub gap_start: [u32; 2],
    pub gap_length: [u32; 2],
    pub precision: i32,
    pub num_bits: [u8; 2],
}

impl UvRange {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < offsets::FUV_RANGE_SIZE {
            return None;
        }
        let packed_bits = rd_u32(bytes, 0x1C)?;
        Some(Self {
            min: [rd_i32(bytes, 0x00)?, rd_i32(bytes, 0x04)?],
            gap_start: [rd_u32(bytes, 0x08)?, rd_u32(bytes, 0x0C)?],
            gap_length: [rd_u32(bytes, 0x10)?, rd_u32(bytes, 0x14)?],
            precision: rd_i32(bytes, 0x18)?,
            num_bits: [(packed_bits & 0xFF) as u8, ((packed_bits >> 8) & 0xFF) as u8],
        })
    }
}

/// Contiguous triangle range assigned to a single material slot inside a Nanite cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NaniteMaterialRange {
    pub tri_start: u32,
    pub tri_length: u32,
    pub material_slot: u32,
}

/// Zero-`unsafe`, bounds-checked LSB-first bitstream reader supporting unaligned cross-word reads.
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    bytes: &'a [u8],
    bit_pos: usize,
    total_bits: usize,
}

impl<'a> BitReader<'a> {
    #[inline]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            bit_pos: 0,
            total_bits: bytes.len().saturating_mul(8),
        }
    }

    #[inline]
    pub const fn new_at_bit(bytes: &'a [u8], bit_pos: usize) -> Self {
        Self {
            bytes,
            bit_pos,
            total_bits: bytes.len().saturating_mul(8),
        }
    }

    #[inline]
    pub const fn bit_pos(&self) -> usize {
        self.bit_pos
    }

    #[inline]
    pub const fn bits_remaining(&self) -> usize {
        self.total_bits.saturating_sub(self.bit_pos)
    }

    #[inline]
    pub fn seek_bit(&mut self, bit_pos: usize) -> Result<(), NaniteDecodeError> {
        if bit_pos > self.total_bits {
            return Err(NaniteDecodeError::BitStreamEof {
                bit_pos,
                requested: 0,
                total_bits: self.total_bits,
            });
        }
        self.bit_pos = bit_pos;
        Ok(())
    }

    /// Reads `count` unsigned LSB-first bits (`0..=32`) across arbitrary byte/word boundaries.
    #[inline]
    pub fn read_bits(&mut self, count: u32) -> Result<u32, NaniteDecodeError> {
        if count == 0 {
            return Ok(0);
        }
        if count > 32 {
            return Err(NaniteDecodeError::InvalidBitWidth(count));
        }
        let end_bit = self
            .bit_pos
            .checked_add(count as usize)
            .ok_or(NaniteDecodeError::BitStreamEof {
                bit_pos: self.bit_pos,
                requested: count,
                total_bits: self.total_bits,
            })?;
        if end_bit > self.total_bits {
            return Err(NaniteDecodeError::BitStreamEof {
                bit_pos: self.bit_pos,
                requested: count,
                total_bits: self.total_bits,
            });
        }

        let byte_idx = self.bit_pos >> 3;
        let bit_shift = (self.bit_pos & 7) as u32;
        let needed_bytes = ((bit_shift + count + 7) >> 3) as usize;

        let mut accum = 0u64;
        for i in 0..needed_bytes {
            accum |= u64::from(self.bytes[byte_idx + i]) << (i * 8);
        }
        let shifted = accum >> bit_shift;
        let mask = if count == 32 {
            u64::from(u32::MAX)
        } else {
            (1u64 << count) - 1
        };
        self.bit_pos = end_bit;
        Ok((shifted & mask) as u32)
    }

    /// Reads a single bit as `bool`.
    #[inline]
    pub fn read_bit(&mut self) -> Result<bool, NaniteDecodeError> {
        Ok(self.read_bits(1)? != 0)
    }

    /// Reads a two's-complement signed `count`-bit integer (`1..=32`).
    #[inline]
    pub fn read_signed_bits(&mut self, count: u32) -> Result<i32, NaniteDecodeError> {
        if count == 0 {
            return Ok(0);
        }
        let raw = self.read_bits(count)?;
        if count == 32 {
            Ok(raw as i32)
        } else {
            let sign_bit = 1u32 << (count - 1);
            if (raw & sign_bit) != 0 {
                Ok((raw | !((1u32 << count) - 1)) as i32)
            } else {
                Ok(raw as i32)
            }
        }
    }

    /// Reads a ZigZag-encoded signed integer (`0 -> 0, 1 -> -1, 2 -> 1, 3 -> -2, ...`).
    #[inline]
    pub fn read_zigzag(&mut self, count: u32) -> Result<i32, NaniteDecodeError> {
        let raw = self.read_bits(count)?;
        Ok(zigzag_decode(raw))
    }

    /// Aligns the cursor forward to the next 32-bit dword boundary.
    #[inline]
    pub fn align_to_dword(&mut self) {
        let rem = self.bit_pos & 31;
        if rem != 0 {
            self.bit_pos = (self.bit_pos + (32 - rem)).min(self.total_bits);
        }
    }
}

/// Decodes an unsigned ZigZag value (`(v >> 1) ^ -(v & 1)`).
#[inline]
pub const fn zigzag_decode(raw: u32) -> i32 {
    ((raw >> 1) as i32) ^ (-((raw & 1) as i32))
}

/// Encodes a signed integer into ZigZag representation (useful for delta codecs and tests).
#[inline]
pub const fn zigzag_encode(val: i32) -> u32 {
    ((val << 1) ^ (val >> 31)) as u32
}

// ---------------------------------------------------------------------------
// Quantized geometry / normal / tangent / UV / material decoders
// ---------------------------------------------------------------------------

/// Dequantizes a Nanite cluster vertex position: `(PosStart + q) * 2^(-PositionPrecision)`.
#[inline]
pub fn dequantize_position(pos_start: [i32; 3], q: [u32; 3], pos_precision: i32) -> [f32; 3] {
    let clamped_prec = pos_precision.clamp(-30, 30);
    let scale = 2.0_f32.powi(-clamped_prec);
    [
        (pos_start[0] as f64 + q[0] as f64) as f32 * scale,
        (pos_start[1] as f64 + q[1] as f64) as f32 * scale,
        (pos_start[2] as f64 + q[2] as f64) as f32 * scale,
    ]
}

/// Decodes a UE5 octahedral-encoded unit normal (`oct_x`, `oct_y` in `0..(1 << bits)`).
///
/// Matches UE5 `NaniteAttributeDecode.ush` (`UnpackNormal` / `OctahedronToUnitVector`).
#[inline]
pub fn decode_octahedral_normal(oct_x: u32, oct_y: u32, bits: u32) -> [f32; 3] {
    if bits == 0 || bits > offsets::NANITE_MAX_NORMAL_QUANTIZATION_BITS {
        return [0.0, 0.0, 1.0];
    }
    let max_val = ((1u32 << bits) - 1) as f32;
    let inv = 2.0 / max_val;
    let u = (oct_x as f32) * inv - 1.0;
    let v = (oct_y as f32) * inv - 1.0;
    let z = 1.0 - u.abs() - v.abs();
    let (x, y) = if z < 0.0 {
        let t = -z;
        (u + if u >= 0.0 { -t } else { t }, v + if v >= 0.0 { -t } else { t })
    } else {
        (u, v)
    };
    let len_sq = x * x + y * y + z * z;
    if len_sq > 1e-12 && len_sq.is_finite() {
        let rcp = len_sq.sqrt().recip();
        [x * rcp, y * rcp, z * rcp]
    } else {
        [0.0, 0.0, 1.0]
    }
}

/// Constructs an arbitrary stable orthonormal tangent `[tx, ty, tz, +1.0]` for a unit normal.
#[inline]
pub fn orthonormal_tangent(normal: [f32; 3]) -> [f32; 4] {
    let up = if normal[2].abs() < 0.999 {
        [0.0f32, 0.0, 1.0]
    } else {
        [1.0f32, 0.0, 0.0]
    };
    // t = normalize(cross(up, normal))
    let tx = up[1] * normal[2] - up[2] * normal[1];
    let ty = up[2] * normal[0] - up[0] * normal[2];
    let tz = up[0] * normal[1] - up[1] * normal[0];
    let len_sq = tx * tx + ty * ty + tz * tz;
    if len_sq > 1e-12 && len_sq.is_finite() {
        let rcp = len_sq.sqrt().recip();
        [tx * rcp, ty * rcp, tz * rcp, 1.0]
    } else {
        [1.0, 0.0, 0.0, 1.0]
    }
}

/// Decodes a UE5 quantized tangent angle + binormal sign around a decoded unit normal.
#[inline]
pub fn decode_tangent_from_normal(
    normal: [f32; 3],
    angle_quantized: u32,
    tangent_bits: u32,
    binormal_sign_negative: bool,
) -> [f32; 4] {
    let base = orthonormal_tangent(normal);
    let sign = if binormal_sign_negative { -1.0 } else { 1.0 };
    if tangent_bits == 0 || tangent_bits > offsets::NANITE_MAX_TANGENT_QUANTIZATION_BITS {
        return [base[0], base[1], base[2], sign];
    }
    // Bitangent = cross(normal, base)
    let bx = normal[1] * base[2] - normal[2] * base[1];
    let by = normal[2] * base[0] - normal[0] * base[2];
    let bz = normal[0] * base[1] - normal[1] * base[0];

    let max_val = (1u32 << tangent_bits) as f32;
    let angle = (angle_quantized as f32 / max_val) * std::f32::consts::TAU;
    let (s, c) = angle.sin_cos();
    let tx = base[0] * c + bx * s;
    let ty = base[1] * c + by * s;
    let tz = base[2] * c + bz * s;
    let len_sq = tx * tx + ty * ty + tz * tz;
    if len_sq > 1e-12 && len_sq.is_finite() {
        let rcp = len_sq.sqrt().recip();
        [tx * rcp, ty * rcp, tz * rcp, sign]
    } else {
        [base[0], base[1], base[2], sign]
    }
}

/// Dequantizes a UE5 gap-encoded `FUVRange` texcoord pair `(qu, qv)`.
#[inline]
pub fn dequantize_uv(range: &UvRange, qu: u32, qv: u32) -> [f32; 2] {
    let adj_u = if qu >= range.gap_start[0] {
        qu.saturating_add(range.gap_length[0])
    } else {
        qu
    };
    let adj_v = if qv >= range.gap_start[1] {
        qv.saturating_add(range.gap_length[1])
    } else {
        qv
    };
    let clamped_prec = range.precision.clamp(-24, 24);
    let scale = 2.0_f32.powi(-clamped_prec);
    let u = (range.min[0] as f64 + adj_u as f64) as f32 * scale;
    let v = (range.min[1] as f64 + adj_v as f64) as f32 * scale;
    [if u.is_finite() { u } else { 0.0 }, if v.is_finite() { v } else { 0.0 }]
}

/// Decodes UE5 cluster material ranges (both fast-path <=3 inline ranges and slow-path table).
pub fn decode_material_ranges(
    cluster_index: usize,
    material_encoding: u32,
    num_tris: u32,
    page_disk_bytes: &[u8],
) -> Result<Vec<NaniteMaterialRange>, NaniteDecodeError> {
    if num_tris == 0 {
        return Ok(Vec::new());
    }
    if material_encoding < offsets::NANITE_MATERIAL_TABLE_SENTINEL {
        // Fast path: up to 3 contiguous ranges packed directly inside MaterialEncoding:
        // bits 0..6: Mat0, 6..12: Mat1, 12..18: Mat2, 18..25: Mat0Len (0 => all tris), 25..32: Mat1Len.
        let mat0 = material_encoding & 0x3F;
        let mat1 = (material_encoding >> 6) & 0x3F;
        let mat2 = (material_encoding >> 12) & 0x3F;
        let len0_raw = (material_encoding >> 18) & 0x7F;
        let len1_raw = (material_encoding >> 25) & 0x7F;

        if len0_raw == 0 || len0_raw >= num_tris {
            return Ok(vec![NaniteMaterialRange {
                tri_start: 0,
                tri_length: num_tris,
                material_slot: mat0,
            }]);
        }

        let mut ranges = Vec::with_capacity(3);
        ranges.push(NaniteMaterialRange {
            tri_start: 0,
            tri_length: len0_raw,
            material_slot: mat0,
        });
        let rem_after_0 = num_tris - len0_raw;
        let len1 = if len1_raw == 0 {
            rem_after_0
        } else {
            len1_raw.min(rem_after_0)
        };
        if len1 > 0 {
            ranges.push(NaniteMaterialRange {
                tri_start: len0_raw,
                tri_length: len1,
                material_slot: mat1,
            });
        }
        let used = len0_raw + len1;
        if used < num_tris {
            ranges.push(NaniteMaterialRange {
                tri_start: used,
                tri_length: num_tris - used,
                material_slot: mat2,
            });
        }
        Ok(ranges)
    } else {
        // Slow path: material table of `FMaterialRange` dwords inside `page_disk_bytes`.
        // bits 0..19: dword offset from page start; bits 19..25: (table_len - 1).
        // Multi-material foliage/tree clusters (trunk + fronds + cut surface, >3 ranges) take
        // this path while single-material rocks use the fast path above. A table offset/length
        // misread must never drop the cluster's real geometry (the old `InvalidMaterialTable`
        // error propagated out of `decode_single_cluster`, losing every such cluster and
        // collapsing the mesh to `Lod0Fallback`); degrade to slot 0 like the UE 5.8.3 path.
        let _ = cluster_index;
        let dword_offset = (material_encoding & 0x0007_FFFF) as usize;
        let table_len = (((material_encoding >> 19) & 0x3F) as usize) + 1;
        let byte_offset = dword_offset.saturating_mul(4);
        let byte_end = byte_offset.saturating_add(table_len.saturating_mul(4));
        let mut ranges = Vec::with_capacity(table_len);
        if byte_end <= page_disk_bytes.len() {
            for i in 0..table_len {
                let entry = rd_u32(page_disk_bytes, byte_offset + i * 4).unwrap_or(0);
                let tri_start = entry & 0xFF;
                let tri_length = (entry >> 8) & 0xFF;
                let material_slot = (entry >> 16) & 0x3F;
                // Clamp (don't drop) entries that overrun the cluster so no triangles vanish.
                if tri_length > 0 && tri_start < num_tris {
                    ranges.push(NaniteMaterialRange {
                        tri_start,
                        tri_length: tri_length.min(num_tris - tri_start),
                        material_slot,
                    });
                }
            }
        }
        if ranges.is_empty() {
            ranges.push(NaniteMaterialRange {
                tri_start: 0,
                tri_length: num_tris,
                material_slot: 0,
            });
        }
        Ok(ranges)
    }
}

/// Decodes strip-compressed + delta-referenced triangle indices (UE5 disk strip format).
///
/// Each triangle consumes 3 control bits from `strip_reader` (`is_start`, `is_left`, `is_prev`):
/// - `is_start == true`: reads 3 vertex indices (`v0`, `v1`, `v2`) from `index_reader` using
///   `bits_per_index` for `v0` and ZigZag deltas from `v0` for `v1` and `v2`.
/// - `is_start == false`: reuses 2 vertices of the previous triangle according to `(is_left, is_prev)`
///   and reads 1 ZigZag delta relative to the previous triangle's anchor vertex.
pub fn decode_strip_indices(
    cluster_index: usize,
    strip_bytes: &[u8],
    index_bytes: &[u8],
    num_tris: u32,
    num_verts: u32,
    bits_per_index: u32,
) -> Result<Vec<u32>, NaniteDecodeError> {
    let mut strip_r = BitReader::new(strip_bytes);
    let mut idx_r = BitReader::new(index_bytes);
    let mut indices = Vec::with_capacity((num_tris as usize) * 3);
    let mut prev = [0u32; 3];
    let mut have_prev = false;

    for t in 0..num_tris {
        let is_start = strip_r.read_bit()?;
        let is_left = strip_r.read_bit()?;
        let is_prev = strip_r.read_bit()?;

        let tri = if is_start || !have_prev {
            let v0 = idx_r.read_bits(bits_per_index)?;
            let d1 = idx_r.read_zigzag(bits_per_index)?;
            let d2 = idx_r.read_zigzag(bits_per_index)?;
            let v1 = apply_delta_checked(cluster_index, v0, d1, num_verts)?;
            let v2 = apply_delta_checked(cluster_index, v0, d2, num_verts)?;
            [v0, v1, v2]
        } else {
            let (e0, e1) = if is_left {
                (prev[0], prev[2])
            } else if is_prev {
                (prev[1], prev[2])
            } else {
                (prev[2], prev[1])
            };
            let delta = idx_r.read_zigzag(bits_per_index)?;
            let v_new = apply_delta_checked(cluster_index, e1, delta, num_verts)?;
            [e0, e1, v_new]
        };

        for &v in &tri {
            if v >= num_verts {
                return Err(NaniteDecodeError::InvalidVertexIndex {
                    cluster_index,
                    vertex: v,
                    num_verts,
                });
            }
        }
        prev = tri;
        have_prev = true;
        indices.extend_from_slice(&tri);
        let _ = t;
    }

    Ok(indices)
}

/// Decodes packed ref-delta triangle indices (`v0`, `ZigZag(v1 - v0)`, `ZigZag(v2 - v0)` per triangle).
pub fn decode_packed_indices(
    cluster_index: usize,
    index_bytes: &[u8],
    num_tris: u32,
    num_verts: u32,
    bits_per_index: u32,
) -> Result<Vec<u32>, NaniteDecodeError> {
    let mut r = BitReader::new(index_bytes);
    let mut indices = Vec::with_capacity((num_tris as usize) * 3);

    for _ in 0..num_tris {
        let v0 = r.read_bits(bits_per_index)?;
        if v0 >= num_verts {
            return Err(NaniteDecodeError::InvalidVertexIndex {
                cluster_index,
                vertex: v0,
                num_verts,
            });
        }
        let d1 = r.read_zigzag(bits_per_index)?;
        let d2 = r.read_zigzag(bits_per_index)?;
        let v1 = apply_delta_checked(cluster_index, v0, d1, num_verts)?;
        let v2 = apply_delta_checked(cluster_index, v0, d2, num_verts)?;
        indices.push(v0);
        indices.push(v1);
        indices.push(v2);
    }

    Ok(indices)
}

#[inline]
fn apply_delta_checked(cluster_index: usize, base: u32, delta: i32, num_verts: u32) -> Result<u32, NaniteDecodeError> {
    let signed = i64::from(base) + i64::from(delta);
    if signed < 0 || signed >= i64::from(num_verts) {
        return Err(NaniteDecodeError::InvalidVertexIndex {
            cluster_index,
            vertex: signed.max(0) as u32,
            num_verts,
        });
    }
    Ok(signed as u32)
}

// ---------------------------------------------------------------------------
// Public Decoded Cluster & Merged Mesh API
// ---------------------------------------------------------------------------

/// One fully decoded high-detail UE 5.8.3 Nanite cluster.
#[derive(Debug, Clone)]
pub struct DecodedNaniteCluster {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 4]>,
    pub uv0: Vec<[f32; 2]>,
    pub uv1: Option<Vec<[f32; 2]>>,
    pub indices: Vec<u32>,
    pub material_ranges: Vec<NaniteMaterialRange>,
    pub lod_error: f32,
    pub edge_length: f32,
    pub bounds_center: [f32; 3],
    pub bounds_radius: f32,
    pub flags: u32,
    pub group_index: u32,
}

/// Merged render-ready static mesh built from selected Nanite clusters, grouped by `material_slot`.
#[derive(Debug, Clone)]
pub struct DecodedNaniteMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 4]>,
    pub uv0: Vec<[f32; 2]>,
    pub uv1: Option<Vec<[f32; 2]>>,
    pub indices: Vec<u32>,
    pub sections: Vec<MeshSection>,
    pub source_cluster_count: usize,
    pub selected_cluster_count: usize,
    pub root_pages_decoded: usize,
    pub streamable_pages_decoded: usize,
    pub min_lod_error: f32,
    pub max_lod_error: f32,
}

impl DecodedNaniteMesh {
    /// Converts directly into `live_mesh::MeshTriangles` so `ark-renderer-host/src/live/cache_mesh.rs`
    /// can upload decoded Nanite geometry through the exact same Vulkan mesh upload path.
    pub fn into_mesh_triangles(self, render_data_ptr: u64, lod_index: u32) -> MeshTriangles {
        let tangents = if self.tangents.len() == self.positions.len() {
            self.tangents
        } else {
            compute_mikkt_tangents(&self.positions, &self.normals, &self.uv0, &self.indices)
        };
        MeshTriangles {
            positions: self.positions,
            normals: self.normals,
            tangents,
            uvs: self.uv0,
            indices: self.indices,
            sections: self.sections,
            render_data_ptr,
            lod_index,
        }
    }
}

/// Binary-verified UE 5.8.3 `FPageDiskHeader` (`20` bytes = `5 x u32`, `NaniteTranscode.usf`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ue58PageDiskHeader {
    num_clusters: u32,
    num_raw_float4s: u32,
    num_vertex_refs: u32,
    strip_bitmask_offset: u32,
    vertex_ref_bitmask_offset: u32,
}

impl Ue58PageDiskHeader {
    fn parse(bytes: &[u8]) -> Result<Self, NaniteDecodeError> {
        if bytes.len() < offsets::UE58_PAGE_DISK_HEADER_SIZE {
            return Err(NaniteDecodeError::TruncatedHeader("UE58 FPageDiskHeader"));
        }
        let num_clusters = rd_u32(bytes, 0x00).unwrap_or(0);
        if num_clusters == 0 || (num_clusters as usize) > offsets::NANITE_MAX_CLUSTERS_PER_PAGE {
            return Err(NaniteDecodeError::InvalidClusterCount(num_clusters));
        }
        Ok(Self {
            num_clusters,
            num_raw_float4s: rd_u32(bytes, 0x04).unwrap_or(0),
            num_vertex_refs: rd_u32(bytes, 0x08).unwrap_or(0),
            strip_bitmask_offset: rd_u32(bytes, 0x0C).unwrap_or(0),
            vertex_ref_bitmask_offset: rd_u32(bytes, 0x10).unwrap_or(0),
        })
    }
}

/// Binary-verified UE 5.8.3 `FClusterDiskHeader` (`40` bytes = `10 x u32`, `NaniteTranscode.usf`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ue58ClusterDiskHeader {
    decode_info_offset: u32,
    index_data_offset: u32,
    page_cluster_map_offset: u32,
    vertex_ref_data_offset: u32,
    low_bytes_data_offset: u32,
    mid_bytes_data_offset: u32,
    high_bytes_data_offset: u32,
    num_vertex_refs: u32,
    num_prev_ref_vertices_before_dwords: u32,
    num_prev_new_vertices_before_dwords: u32,
}

impl Ue58ClusterDiskHeader {
    fn parse(bytes: &[u8]) -> Result<Self, NaniteDecodeError> {
        if bytes.len() < offsets::UE58_CLUSTER_DISK_HEADER_SIZE {
            return Err(NaniteDecodeError::TruncatedHeader("UE58 FClusterDiskHeader"));
        }
        Ok(Self {
            decode_info_offset: rd_u32(bytes, 0x00).unwrap_or(0),
            index_data_offset: rd_u32(bytes, 0x04).unwrap_or(0),
            page_cluster_map_offset: rd_u32(bytes, 0x08).unwrap_or(0),
            vertex_ref_data_offset: rd_u32(bytes, 0x0C).unwrap_or(0),
            low_bytes_data_offset: rd_u32(bytes, 0x10).unwrap_or(0),
            mid_bytes_data_offset: rd_u32(bytes, 0x14).unwrap_or(0),
            high_bytes_data_offset: rd_u32(bytes, 0x18).unwrap_or(0),
            num_vertex_refs: rd_u32(bytes, 0x1C).unwrap_or(0),
            num_prev_ref_vertices_before_dwords: rd_u32(bytes, 0x20).unwrap_or(0),
            num_prev_new_vertices_before_dwords: rd_u32(bytes, 0x24).unwrap_or(0),
        })
    }
}

/// Extra UE 5.8.3 `FPackedCluster` fields not stored in [`PackedClusterHeader`].
///
/// Stripe 6 (`w[24..28]`, UE 5.5+; curve word UE 5.8+) is verified against CUE4Parse
/// `FCluster` (FabianFG/CUE4Parse `master`, UE 5.8 branch), which mirrors
/// `NaniteDefinitions.h`/`NaniteDataDecode.ush`:
/// - `w[24]`: `ExtendedDataOffset` (22b @0) | `ExtendedDataNum` (10b @22)
/// - `w[25]`: `BrickDataOffset` (22b @0) | `BrickDataNum` (10b @22); for curve clusters
///   aliased as `CurveSkinningIndex` (low 16b) / `CurveFadingIndex` (`BrickDataNum`),
///   since curve and voxel clusters are mutually exclusive.
/// - `w[26]` (UE 5.8): `NumCurves` (8b @0) | `NumPointsPerCurve` (8b @8) |
///   `CurveRadiusScale = Unpack10F` (10b @16) | `CurveRadiusBits` (4b @26) |
///   `bHasCurveRadius` (1b @30, only when `NumCurves > 0`).
/// - `w[27]`: `ParentLODError` (f16 low) | `ParentSphereBoundRadius` (f16 high).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Ue58ClusterExtras {
    color_mode: u32,
    has_curve_radius: bool,
    curve_radius_bits: u32,
    num_curves: u32,
    num_points_per_curve: u32,
    curve_radius_scale: f32,
    extended_data_offset: u32,
    extended_data_num: u32,
    brick_data_offset: u32,
    brick_data_num: u32,
    parent_lod_error: f32,
    parent_sphere_bound_radius: f32,
}

/// UE 5.8.3 `FPackedCluster` kind (CUE4Parse `FCluster`, UE 5.8: `bCurve = NumCurves > 0`,
/// `bVoxel = NumTris == 0 && NumCurves == 0`; curve and voxel are mutually exclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ue58ClusterKind {
    /// Ordinary strip-triangle cluster (`NumTris > 0`, `NumCurves == 0`).
    Triangle,
    /// Nanite curve cluster (`NumCurves > 0`): vertices are curve control points,
    /// tessellated into ribbons by UE's vertex shader — no strip triangles.
    Curve,
    /// Nanite foliage voxel cluster (`NumTris == 0 && NumCurves == 0`, UE 5.5+):
    /// vertices are occupied cells of `4x4x4` [`Ue58Brick`]s, `PosBits == 0`.
    Voxel,
}

/// Classifies a UE 5.8.3 cluster from its packed `NumTris` / `NumCurves` fields
/// (CUE4Parse `FCluster` UE 5.8 semantics, see [`Ue58ClusterKind`]).
#[inline]
pub const fn ue58_cluster_kind(num_tris: u32, num_curves: u32) -> Ue58ClusterKind {
    if num_curves > 0 {
        Ue58ClusterKind::Curve
    } else if num_tris == 0 {
        Ue58ClusterKind::Voxel
    } else {
        Ue58ClusterKind::Triangle
    }
}

/// UE `Unpack10F`: reinterprets a 10-bit value as the low bits of an `f16`
/// (`(v << 5) & 0x7FE0`, CUE4Parse `NaniteUtils::Unpack10F`).
#[inline]
fn unpack10f(v: u32) -> f32 {
    f16_to_f32(((v << 5) & 0x7FE0) as u16)
}

/// One UE 5.5+ Nanite voxel brick (`20` bytes, CUE4Parse `FBrick` layout):
/// a `4x4x4` cell block whose occupied cells map to consecutive cluster vertices
/// starting at `vert_offset`. `start_pos` components are raw unsigned 19-bit
/// quantized coordinates (mirroring CUE4Parse, which does not sign-extend);
/// UE's shader-side cell size/orientation is not yet verified against
/// `NaniteDataDecode.ush`, so voxel tessellation stays fail-closed (vertex-only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ue58Brick {
    /// `u64` occupancy mask over the `4x4x4` grid (bit-reversed cell order).
    pub reverse_brick_bits: u64,
    /// Cells per axis (`1..=4` each): 2-bit fields at `z` bits 0/2/4, plus 1.
    pub brick_max: [u32; 3],
    /// Raw 19-bit quantized brick origin: x = `z` bits 6..25, y = `zw` bits 25..44,
    /// z = `w` bits 12..31.
    pub start_pos: [u32; 3],
    /// First cluster vertex occupied by this brick (low 16b of last word).
    pub vert_offset: u32,
    /// Bone index for skinned voxel meshes (high 16b of last word).
    pub bone_index: u32,
}

impl Ue58Brick {
    /// Parses one `20`-byte `FBrick` (CUE4Parse `FBrick` field-for-field).
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < offsets::UE58_FBRICK_SIZE {
            return None;
        }
        let lo = rd_u32(bytes, 0x08)?;
        let hi = rd_u32(bytes, 0x0C)?;
        let zw = (u64::from(hi) << 32) | u64::from(lo);
        let offset_index = rd_u32(bytes, 0x10)?;
        Some(Self {
            reverse_brick_bits: (u64::from(rd_u32(bytes, 0x04)?) << 32) | u64::from(rd_u32(bytes, 0x00)?),
            brick_max: [bfe_u32(lo, 2, 0) + 1, bfe_u32(lo, 2, 2) + 1, bfe_u32(lo, 2, 4) + 1],
            start_pos: [bfe_u32(lo, 19, 6), ((zw >> 25) & 0x7_FFFF) as u32, bfe_u32(hi, 19, 12)],
            vert_offset: offset_index & 0xFFFF,
            bone_index: offset_index >> 16,
        })
    }

    /// Number of occupied voxels in this brick (`popcount(ReverseBrickBits)`).
    #[inline]
    pub const fn occupied_count(&self) -> u32 {
        self.reverse_brick_bits.count_ones()
    }
}

/// Parses `brick_data_num` [`Ue58Brick`]s from a UE 5.8.3 disk page. `brick_data_offset`
/// is a dword offset from the GPU page header (`FPageHeader` at
/// `gpu_page_header_offset`), matching `MaterialTableOffset` semantics; each brick is
/// [`offsets::UE58_FBRICK_SIZE`] bytes. Fail-closed: stops at the first out-of-bounds
/// brick and caps the count to bytes actually present (never panics, never fabricates).
pub fn parse_ue58_bricks(
    disk: &[u8],
    gpu_page_header_offset: usize,
    brick_data_offset: u32,
    brick_data_num: u32,
) -> Vec<Ue58Brick> {
    let base = gpu_page_header_offset.saturating_add((brick_data_offset as usize).saturating_mul(4));
    let available = disk.len().saturating_sub(base) / offsets::UE58_FBRICK_SIZE;
    let count = (brick_data_num as usize).min(available);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = base + i * offsets::UE58_FBRICK_SIZE;
        match Ue58Brick::parse(&disk[off..off + offsets::UE58_FBRICK_SIZE]) {
            Some(brick) => out.push(brick),
            None => break,
        }
    }
    out
}

/// Detects whether `disk` (the payload immediately following `FFixupChunk`) uses the live
/// UE 5.8.3 disk page format (`20 B FPageDiskHeader + N*40 B FClusterDiskHeader + 16 B FPageHeader
/// + N*128 B SOA FPackedCluster`) vs the legacy 28 B / 44 B / 64 B synthetic test layout.
fn is_ue58_disk_page(disk: &[u8]) -> bool {
    if disk.len() < offsets::UE58_PAGE_DISK_HEADER_SIZE {
        return false;
    }
    let Some(n_u32) = rd_u32(disk, 0) else {
        return false;
    };
    let n = n_u32 as usize;
    if n == 0 || n > offsets::NANITE_MAX_CLUSTERS_PER_PAGE {
        return false;
    }
    let num_raw_f4 = rd_u32(disk, 4).unwrap_or(0) as usize;
    if num_raw_f4 < 1 + 8 * n {
        return false;
    }
    let Some(raw_f4_off) =
        offsets::UE58_PAGE_DISK_HEADER_SIZE.checked_add(n.saturating_mul(offsets::UE58_CLUSTER_DISK_HEADER_SIZE))
    else {
        return false;
    };
    let Some(raw_f4_end) = raw_f4_off
        .checked_add(offsets::UE58_PAGE_GPU_HEADER_SIZE)
        .and_then(|v| v.checked_add(n.saturating_mul(offsets::UE58_PACKED_CLUSTER_SIZE)))
    else {
        return false;
    };
    if raw_f4_end > disk.len() {
        return false;
    }
    if rd_u32(disk, raw_f4_off) != Some(n_u32) {
        return false;
    }
    let strip_off = rd_u32(disk, 12).unwrap_or(0) as usize;
    let vref_bm_off = rd_u32(disk, 16).unwrap_or(0) as usize;
    strip_off.saturating_add(n * offsets::UE58_STRIP_BITMASK_STRIDE) <= disk.len()
        && vref_bm_off.saturating_add(n * offsets::UE58_VERTEX_REF_BITMASK_STRIDE) <= disk.len()
}

#[inline]
fn bfe_u32(data: u32, size: u32, offset: u32) -> u32 {
    let s = size & 31;
    let o = offset & 31;
    (data >> o) & ((1u32 << s) - 1)
}

#[inline]
fn bfe_i32(data: u32, size: u32, offset: u32) -> i32 {
    let s = size & 31;
    let o = offset & 31;
    let shift = (32 - s) & 31;
    let val = ((data >> o) & ((1u32 << s) - 1)) as i32;
    (val << shift) >> shift
}

/// Unpacks one UE 5.8.3 `FPackedCluster` (`8 x uint4` = 32 dwords) matching `NaniteDataDecode.ush`.
fn unpack_ue58_cluster(
    w: [u32; 32],
    default_pos_prec: i32,
    default_norm_prec: i32,
) -> (PackedClusterHeader, Ue58ClusterExtras) {
    let num_verts = bfe_u32(w[0], 14, 0);
    let position_offset = bfe_u32(w[0], 18, 14);
    let num_tris = bfe_u32(w[1], 8, 0);
    let index_offset = bfe_u32(w[1], 24, 8);

    let color_min = w[2].to_le_bytes();
    let color_bits = [
        (w[3] & 0xF) as u8,
        ((w[3] >> 4) & 0xF) as u8,
        ((w[3] >> 8) & 0xF) as u8,
        ((w[3] >> 12) & 0xF) as u8,
    ];
    let group_index = w[3] >> 16;

    let pos_start = [w[4] as i32, w[5] as i32, w[6] as i32];
    let bits_per_index = bfe_u32(w[7], 3, 0) + 1;
    let pos_prec_encoded = bfe_u32(w[7], 6, 3) as i32;
    let pos_precision = if w[7] == 0 {
        default_pos_prec
    } else {
        pos_prec_encoded + offsets::NANITE_MIN_POSITION_PRECISION
    };
    let pos_bits = [bfe_u32(w[7], 5, 9), bfe_u32(w[7], 5, 14), bfe_u32(w[7], 5, 19)];
    let norm_raw = bfe_u32(w[7], 4, 24);
    let normal_precision = if norm_raw == 0 {
        default_norm_prec.clamp(0, offsets::NANITE_MAX_NORMAL_QUANTIZATION_BITS as i32) as u32
    } else {
        norm_raw.min(offsets::NANITE_MAX_NORMAL_QUANTIZATION_BITS)
    };
    let tangent_precision = bfe_u32(w[7], 4, 28).min(offsets::NANITE_MAX_TANGENT_QUANTIZATION_BITS);

    let lod_bounds = [
        f32::from_bits(w[8]),
        f32::from_bits(w[9]),
        f32::from_bits(w[10]),
        f32::from_bits(w[11]),
    ];
    let box_center = [f32::from_bits(w[12]), f32::from_bits(w[13]), f32::from_bits(w[14])];
    let lod_error = f16_to_f32((w[15] & 0xFFFF) as u16);
    let edge_length = f16_to_f32(((w[15] >> 16) & 0xFFFF) as u16);
    let box_extent = [f32::from_bits(w[16]), f32::from_bits(w[17]), f32::from_bits(w[18])];
    let bounds_radius = if lod_bounds[3].is_finite() && lod_bounds[3] > 0.0 {
        lod_bounds[3]
    } else {
        (box_extent[0] * box_extent[0] + box_extent[1] * box_extent[1] + box_extent[2] * box_extent[2]).sqrt()
    };
    let flags = bfe_u32(w[19], 4, 0);

    let attribute_offset = bfe_u32(w[20], 22, 0);
    let bits_per_attribute = bfe_u32(w[20], 10, 22);
    let has_tangents = bfe_u32(w[21], 1, 22) != 0;
    let num_uvs = bfe_u32(w[21], 3, 24).min(offsets::NANITE_MAX_TEXCOORDS as u32);
    let color_mode = bfe_u32(w[21], 1, 27);
    let material_encoding = w[23];

    // Stripe 6 (UE 5.5+ voxel/extended data; UE 5.8 curve word) — see `Ue58ClusterExtras`.
    let extended_data_offset = bfe_u32(w[24], 22, 0);
    let extended_data_num = bfe_u32(w[24], 10, 22);
    let brick_data_offset = bfe_u32(w[25], 22, 0);
    let brick_data_num = bfe_u32(w[25], 10, 22);
    let num_curves = bfe_u32(w[26], 8, 0);
    let num_points_per_curve = bfe_u32(w[26], 8, 8);
    let curve_radius_scale = unpack10f(bfe_u32(w[26], 10, 16));
    let curve_radius_bits = bfe_u32(w[26], 4, 26);
    let has_curve_radius = bfe_u32(w[26], 1, 30) != 0 && num_curves > 0;
    let parent_lod_error = f16_to_f32((w[27] & 0xFFFF) as u16);
    let parent_sphere_bound_radius = f16_to_f32(((w[27] >> 16) & 0xFFFF) as u16);

    let hdr = PackedClusterHeader {
        num_verts,
        position_offset,
        num_tris,
        index_offset,
        color_min,
        color_bits,
        group_index,
        pos_start,
        bits_per_index,
        pos_precision,
        pos_bits,
        normal_precision,
        tangent_precision,
        bounds_center: box_center,
        bounds_radius,
        lod_error,
        edge_length,
        flags,
        attribute_offset,
        bits_per_attribute,
        num_uvs,
        has_tangents,
        use_strip_indices: true,
        material_encoding,
    };
    let extras = Ue58ClusterExtras {
        color_mode,
        has_curve_radius,
        curve_radius_bits,
        num_curves,
        num_points_per_curve,
        curve_radius_scale,
        extended_data_offset,
        extended_data_num,
        brick_data_offset,
        brick_data_num,
        parent_lod_error,
        parent_sphere_bound_radius,
    };
    (hdr, extras)
}

/// Decodes a UE 5.8.3 custom-float UV component (`NaniteAttributeDecode.ush::DecodeUVFloat`).
#[inline]
pub fn decode_ue58_uv_float(encoded: u32, mantissa_bits: u32) -> f32 {
    let total_bits = offsets::UE58_UV_FLOAT_EXPONENT_BITS.saturating_add(mantissa_bits);
    let mask = if total_bits >= 32 {
        u32::MAX
    } else {
        (1u32 << total_bits) - 1
    };
    let neg = encoded <= mask;
    let exp_mant = (if neg { !encoded } else { encoded }) & mask;
    let shift = 23u32.saturating_sub(mantissa_bits);
    let mut result = f32::from_bits(0x3F00_0000u32.wrapping_add(exp_mant << shift));
    result = (result * 2.0 - 1.0).min(result);
    let val = if neg { -result } else { result };
    if val.is_finite() {
        val
    } else {
        0.0
    }
}

/// Reads an unaligned 32-bit word from `bytes` at `base + bit_offset` (supporting negative
/// `bit_offset`, matching `NaniteTranscode.usf::ReadUnalignedDword`).
#[inline]
fn read_unaligned_dword_signed(bytes: &[u8], base: usize, bit_offset: i32) -> u32 {
    let byte_addr = base as isize + ((bit_offset >> 3) as isize);
    let aligned = byte_addr & !3isize;
    let shift = ((((byte_addr & 3) as u32) << 3) | ((bit_offset & 7) as u32)) & 31;
    let rd = |off: isize| -> u32 {
        let mut tmp = [0u8; 4];
        for i in 0..4isize {
            let p = off + i;
            if p >= 0 && (p as usize) < bytes.len() {
                tmp[i as usize] = bytes[p as usize];
            }
        }
        u32::from_le_bytes(tmp)
    };
    let lo = rd(aligned);
    let hi = rd(aligned + 4);
    if shift == 0 {
        lo
    } else {
        (lo >> shift) | (hi << (32 - shift))
    }
}

/// Exact UE 5.8.3 strip index decoder matching `NaniteTranscode.usf::UnpackStripIndices`.
fn unpack_ue58_strip_indices(
    disk: &[u8],
    strip_bitmask_offset: usize,
    index_data_offset: usize,
    num_prev_ref_before: u32,
    num_prev_new_before: u32,
    cluster_idx: usize,
    tri_idx: u32,
) -> Result<[u32; 3], NaniteDecodeError> {
    let dword_idx = tri_idx >> 5;
    let bit_idx = tri_idx & 31;
    let bm_off = strip_bitmask_offset.saturating_add((cluster_idx * 4 + dword_idx as usize) * 12);
    let s_mask = rd_u32(disk, bm_off).ok_or(NaniteDecodeError::InvalidOffset {
        field: "StripBitmaskOffset",
        offset: bm_off,
        limit: disk.len(),
    })?;
    let l_mask = rd_u32(disk, bm_off + 4).unwrap_or(0);
    let w_mask = rd_u32(disk, bm_off + 8).unwrap_or(0);
    let sl_mask = s_mask & l_mask;
    let head_ref_mask = (sl_mask | !s_mask) & w_mask;

    let prev_bits_mask = (1u32 << bit_idx).wrapping_sub(1);
    let prev_ref_before = if dword_idx != 0 {
        bfe_u32(num_prev_ref_before, 10, dword_idx * 10 - 10)
    } else {
        0
    };
    let prev_new_before = if dword_idx != 0 {
        bfe_u32(num_prev_new_before, 10, dword_idx * 10 - 10)
    } else {
        0
    };

    let cur_prev_ref = (((sl_mask & prev_bits_mask).count_ones() << 1) + (w_mask & prev_bits_mask).count_ones()) as i32;
    let cur_prev_new = (((s_mask & prev_bits_mask).count_ones() << 1) + bit_idx) as i32 - cur_prev_ref;

    let num_prev_ref = prev_ref_before as i32 + cur_prev_ref;
    let num_prev_new = prev_new_before as i32 + cur_prev_new;

    let is_start = bfe_i32(s_mask, 1, bit_idx); // -1 or 0
    let is_left = bfe_i32(l_mask, 1, bit_idx);
    let is_ref = bfe_i32(w_mask, 1, bit_idx);

    let base_vertex = (num_prev_new as u32).wrapping_sub(1);
    let mut index_data = read_unaligned_dword_signed(disk, index_data_offset, (num_prev_ref + !is_start) * 5);

    if is_start != 0 || bit_idx == 0 {
        let minus_num_refs = (is_left << 1) + is_ref;
        let mut next_v = num_prev_new as u32;
        let mut out = [0u32; 3];
        if minus_num_refs <= -1 {
            out[0] = base_vertex.wrapping_sub(index_data & 31);
            index_data >>= 5;
        } else {
            out[0] = next_v;
            next_v = next_v.wrapping_add(1);
        }
        if minus_num_refs <= -2 {
            out[1] = base_vertex.wrapping_sub(index_data & 31);
            index_data >>= 5;
        } else {
            out[1] = next_v;
            next_v = next_v.wrapping_add(1);
        }
        if minus_num_refs <= -3 {
            out[2] = base_vertex.wrapping_sub(index_data & 31);
        } else {
            out[2] = next_v;
        }
        Ok(out)
    } else {
        let prev_bit_idx = bit_idx - 1;
        let is_prev_start = bfe_i32(s_mask, 1, prev_bit_idx);
        let is_prev_head_ref = bfe_i32(head_ref_mask, 1, prev_bit_idx);
        let num_prev_new_in_tri = is_prev_start
            & (3i32 - (((bfe_u32(l_mask, 1, prev_bit_idx) << 1) | bfe_u32(w_mask, 1, prev_bit_idx)) as i32));

        let mut out = [0u32; 3];
        out[1] = (base_vertex as i32 + (is_prev_head_ref & (num_prev_new_in_tri - (index_data & 31) as i32))) as u32;
        out[2] = (num_prev_new + (is_ref & (-1 - bfe_u32(index_data, 5, 5) as i32))) as u32;

        let search_mask = s_mask | (l_mask ^ (is_left as u32));
        let found_bits = search_mask & prev_bits_mask;
        let found_bit_idx = if found_bits != 0 {
            31 - found_bits.leading_zeros()
        } else {
            0
        };
        let is_found_s = bfe_i32(s_mask, 1, found_bit_idx);

        let found_prev_mask = (1u32 << found_bit_idx).wrapping_sub(1);
        let found_cur_ref =
            (((sl_mask & found_prev_mask).count_ones() << 1) + (w_mask & found_prev_mask).count_ones()) as i32;
        let found_cur_new = (((s_mask & found_prev_mask).count_ones() << 1) + found_bit_idx) as i32 - found_cur_ref;

        let found_num_prev_new = prev_new_before as i32 + found_cur_new;
        let found_num_prev_ref = prev_ref_before as i32 + found_cur_ref;

        let found_num_refs = (bfe_u32(l_mask, 1, found_bit_idx) << 1) + bfe_u32(w_mask, 1, found_bit_idx);
        let is_before_found_ref = if found_bit_idx > 0 {
            bfe_u32(head_ref_mask, 1, found_bit_idx - 1)
        } else {
            0
        };

        let read_offset = if is_found_s != 0 { is_left } else { 1 };
        let found_idx_data =
            read_unaligned_dword_signed(disk, index_data_offset, (found_num_prev_ref - read_offset) * 5);
        let found_index = ((found_num_prev_new - 1) as u32).wrapping_sub(bfe_u32(found_idx_data, 5, 0));

        let cond = if is_found_s != 0 {
            (found_num_refs as i32) >= 1 - is_left
        } else {
            is_before_found_ref != 0
        };
        let found_new_v = found_num_prev_new
            + if is_found_s != 0 {
                is_left & i32::from(found_num_refs == 0)
            } else {
                -1
            };
        out[0] = if cond { found_index } else { found_new_v as u32 };

        if is_left != 0 {
            out.swap(1, 2);
        }
        Ok(out)
    }
}

/// Decodes UE 5.8.3 material ranges (`MaterialEncoding < 0xFE00_0000` fast path with `len0 + 1`,
/// or slow-path table relative to `src_packed_cluster_offset`).
fn decode_ue58_material_ranges(
    material_encoding: u32,
    num_tris: u32,
    disk: &[u8],
    src_packed_cluster_offset: usize,
) -> Vec<NaniteMaterialRange> {
    if num_tris == 0 {
        return Vec::new();
    }
    if material_encoding < offsets::UE58_MATERIAL_TABLE_SENTINEL {
        let mat0 = material_encoding & 0x3F;
        let mat1 = (material_encoding >> 6) & 0x3F;
        let mat2 = (material_encoding >> 12) & 0x3F;
        let len0 = (((material_encoding >> 18) & 0x7F) + 1).min(num_tris);
        let len1_raw = (material_encoding >> 25) & 0x7F;
        let mut ranges = Vec::with_capacity(3);
        ranges.push(NaniteMaterialRange {
            tri_start: 0,
            tri_length: len0,
            material_slot: mat0,
        });
        let rem = num_tris.saturating_sub(len0);
        if rem > 0 {
            let len1 = if len1_raw == 0 { rem } else { len1_raw.min(rem) };
            if len1 > 0 {
                ranges.push(NaniteMaterialRange {
                    tri_start: len0,
                    tri_length: len1,
                    material_slot: mat1,
                });
            }
            let used = len0.saturating_add(len1);
            if used < num_tris {
                ranges.push(NaniteMaterialRange {
                    tri_start: used,
                    tri_length: num_tris - used,
                    material_slot: mat2,
                });
            }
        }
        ranges
    } else {
        let dword_offset = (material_encoding & 0x0007_FFFF) as usize;
        let table_len = (((material_encoding >> 19) & 0x3F) as usize) + 1;
        let byte_offset = src_packed_cluster_offset.saturating_add(dword_offset.saturating_mul(4));
        let mut ranges = Vec::with_capacity(table_len);
        if byte_offset.saturating_add(table_len.saturating_mul(4)) <= disk.len() {
            for i in 0..table_len {
                let entry = rd_u32(disk, byte_offset + i * 4).unwrap_or(0);
                let tri_start = entry & 0xFF;
                let tri_length = (entry >> 8) & 0xFF;
                let material_slot = (entry >> 16) & 0x3F;
                // Clamp (don't drop) entries that overrun the cluster so no triangles vanish.
                if tri_length > 0 && tri_start < num_tris {
                    ranges.push(NaniteMaterialRange {
                        tri_start,
                        tri_length: tri_length.min(num_tris - tri_start),
                        material_slot,
                    });
                }
            }
        }
        if ranges.is_empty() {
            ranges.push(NaniteMaterialRange {
                tri_start: 0,
                tri_length: num_tris,
                material_slot: 0,
            });
        }
        ranges
    }
}

/// Decodes all clusters of a live UE 5.8.3 disk page (pass 1: non-ref vertices + strip indices;
/// pass 2: same-page & optional parent-page vertex refs), returning one `Option<DecodedNaniteCluster>`
/// per cluster index in `0..num_clusters`.
fn decode_ue58_page_all_clusters(
    disk: &[u8],
    page_hdr: &Ue58PageDiskHeader,
    disk_headers: &[Ue58ClusterDiskHeader],
    packed_clusters: &[PackedClusterHeader],
    extras: &[Ue58ClusterExtras],
    parent_resolver: Option<
        &dyn Fn(u32, usize, usize) -> Option<([f32; 3], [f32; 3], [f32; 4], [f32; 2], Option<[f32; 2]>)>,
    >,
) -> Vec<Option<DecodedNaniteCluster>> {
    let n = packed_clusters.len();
    let src_packed_cluster_offset = offsets::UE58_PAGE_DISK_HEADER_SIZE + n * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
    let strip_off = page_hdr.strip_bitmask_offset as usize;
    let vref_bm_off = page_hdr.vertex_ref_bitmask_offset as usize;
    let page_vrefs = page_hdr.num_vertex_refs as usize;

    let mut decoded: Vec<Option<DecodedNaniteCluster>> = Vec::with_capacity(n);

    // Pass 1: decode non-ref vertices, attributes, strip indices, and material ranges.
    for c in 0..n {
        let dh = &disk_headers[c];
        let hdr = &packed_clusters[c];
        let ex = &extras[c];
        let num_verts = hdr.num_verts as usize;
        let num_tris = hdr.num_tris as usize;
        // UE 5.8.3 non-triangle clusters (ASA foliage: palm fronds, kapok canopy, seaweed)
        // carry `NumTris == 0` and `NumVerts` legitimately exceeds
        // `NANITE_MAX_CLUSTER_VERTICES` (256; the vertex-ref bitmask only covers the first
        // 256 verts, `min(NumVerts, 256)` in transcode's `BuildRefTable`). The old gate
        // rejected every such cluster (`None`), and because foliage root pages contain
        // *only* non-triangle clusters, whole meshes (BigPalm_SM, Kapok_SM,
        // UmbrellaTree_SM, ...) collapsed to `Lod0Fallback`. Per CUE4Parse `FCluster`
        // (UE 5.8) these split into *curve* clusters (`NumCurves > 0`, vertices are curve
        // control points) and *voxel* clusters (`NumTris == 0 && NumCurves == 0`, UE 5.5+
        // Nanite foliage: vertices are occupied `4x4x4` brick cells, `PosBits == 0` — the
        // BigPalm/Kapok root-page shape). Both decode their attributes below and emit
        // empty indices (`merge_clusters_to_mesh` skips index-less clusters), so they
        // never poison triangle siblings in the page. Voxel/curve *tessellation* (UE
        // vertex-shader ribbon/quad generation) is not yet verified against
        // `NaniteDataDecode.ush`, so it stays fail-closed: no fabricated geometry, and a
        // voxel cluster whose brick blob is out of bounds is skipped outright below.
        // Triangle clusters keep the strict 256-vert / 128-tri bounds.
        let kind = ue58_cluster_kind(hdr.num_tris, ex.num_curves);
        let non_triangle = kind != Ue58ClusterKind::Triangle;
        if kind == Ue58ClusterKind::Voxel && ex.brick_data_num > 0 {
            let bricks = parse_ue58_bricks(disk, src_packed_cluster_offset, ex.brick_data_offset, ex.brick_data_num);
            if bricks.len() != ex.brick_data_num as usize {
                decoded.push(None);
                continue;
            }
        }
        if num_verts == 0
            || num_verts > offsets::NANITE_MAX_CLUSTER_VERTICES * 32
            || (!non_triangle
                && (num_verts > offsets::NANITE_MAX_CLUSTER_VERTICES
                    || num_tris > offsets::NANITE_MAX_CLUSTER_TRIANGLES))
        {
            decoded.push(None);
            continue;
        }
        let num_vrefs = (dh.num_vertex_refs as usize).min(num_verts);
        let num_non_ref = num_verts - num_vrefs;

        let bm_base = vref_bm_off + c * offsets::UE58_VERTEX_REF_BITMASK_STRIDE;
        if bm_base + offsets::UE58_VERTEX_REF_BITMASK_STRIDE > disk.len() {
            decoded.push(None);
            continue;
        }
        // Vertex-ref bitmask covers only the first `NANITE_MAX_CLUSTER_VERTICES` verts;
        // verts beyond that (curve-cluster control points) are treated as non-ref.
        let bitmask_verts = num_verts.min(offsets::NANITE_MAX_CLUSTER_VERTICES);
        let mut non_ref_to_v = Vec::with_capacity(num_non_ref);
        for v in 0..num_verts {
            let is_ref = v < bitmask_verts && {
                let word = rd_u32(disk, bm_base + (v >> 5) * 4).unwrap_or(0);
                ((word >> (v & 31)) & 1) != 0
            };
            if !is_ref {
                non_ref_to_v.push(v);
            }
        }
        if num_verts <= offsets::NANITE_MAX_CLUSTER_VERTICES && non_ref_to_v.len() != num_non_ref {
            decoded.push(None);
            continue;
        }

        let mut positions = vec![hdr.bounds_center; num_verts];
        let mut normals = vec![[0.0f32, 0.0, 1.0]; num_verts];
        let mut tangents = vec![[1.0f32, 0.0, 0.0, 1.0]; num_verts];
        let mut uv0 = vec![[0.0f32; 2]; num_verts];
        let mut uv1 = (hdr.num_uvs >= 2).then(|| vec![[0.0f32; 2]; num_verts]);

        let mut lmh = [
            dh.low_bytes_data_offset as usize,
            dh.mid_bytes_data_offset as usize,
            dh.high_bytes_data_offset as usize,
        ];
        let inc_lmh = |lmh: &mut [usize; 3], bpv: usize, count: usize| {
            if bpv >= 1 {
                lmh[0] = lmh[0].saturating_add(count);
            }
            if bpv >= 2 {
                lmh[1] = lmh[1].saturating_add(count);
            }
            if bpv >= 3 {
                lmh[2] = lmh[2].saturating_add(count);
            }
        };
        let byte_at = |off: usize| -> u32 { disk.get(off).copied().map(u32::from).unwrap_or(0) };

        // 1. Positions (`PrevPassPosition = (1 << PosBits) >> 1`, ZigZag + prefix sum)
        let pos_bpv = ((hdr.pos_bits[0].max(hdr.pos_bits[1]).max(hdr.pos_bits[2]) + 7) / 8) as usize;
        let mut acc_pos = [
            if hdr.pos_bits[0] > 0 && hdr.pos_bits[0] < 31 {
                (1i32 << hdr.pos_bits[0]) >> 1
            } else {
                0
            },
            if hdr.pos_bits[1] > 0 && hdr.pos_bits[1] < 31 {
                (1i32 << hdr.pos_bits[1]) >> 1
            } else {
                0
            },
            if hdr.pos_bits[2] > 0 && hdr.pos_bits[2] < 31 {
                (1i32 << hdr.pos_bits[2]) >> 1
            } else {
                0
            },
        ];
        let pos_mask = [
            if hdr.pos_bits[0] >= 31 {
                i32::MAX
            } else {
                ((1u32 << hdr.pos_bits[0]) - 1) as i32
            },
            if hdr.pos_bits[1] >= 31 {
                i32::MAX
            } else {
                ((1u32 << hdr.pos_bits[1]) - 1) as i32
            },
            if hdr.pos_bits[2] >= 31 {
                i32::MAX
            } else {
                ((1u32 << hdr.pos_bits[2]) - 1) as i32
            },
        ];
        for (idx, &v) in non_ref_to_v.iter().enumerate() {
            let mut q = [0u32; 3];
            for k in 0..3 {
                let mut packed = 0u32;
                if pos_bpv >= 1 {
                    packed |= byte_at(lmh[0] + idx * 3 + k);
                }
                if pos_bpv >= 2 {
                    packed |= byte_at(lmh[1] + idx * 3 + k) << 8;
                }
                if pos_bpv >= 3 {
                    packed |= byte_at(lmh[2] + idx * 3 + k) << 16;
                }
                acc_pos[k] = acc_pos[k].wrapping_add(zigzag_decode(packed));
                q[k] = (acc_pos[k] & pos_mask[k]) as u32;
            }
            let p = dequantize_position(hdr.pos_start, q, hdr.pos_precision);
            if p[0].is_finite() && p[1].is_finite() && p[2].is_finite() {
                positions[v] = p;
            }
        }
        inc_lmh(&mut lmh, pos_bpv, 3 * num_non_ref);

        // 2. Normals (`NormalBytesPerValue = (NormalPrecision + 7) / 8`, 2 components)
        let norm_bpv = ((hdr.normal_precision + 7) / 8) as usize;
        let norm_mask = if hdr.normal_precision > 0 && hdr.normal_precision < 31 {
            ((1u32 << hdr.normal_precision) - 1) as i32
        } else {
            0
        };
        let mut acc_nrm = [0i32; 2];
        for (idx, &v) in non_ref_to_v.iter().enumerate() {
            for k in 0..2 {
                let mut packed = 0u32;
                if norm_bpv >= 1 {
                    packed |= byte_at(lmh[0] + idx * 2 + k);
                }
                if norm_bpv >= 2 {
                    packed |= byte_at(lmh[1] + idx * 2 + k) << 8;
                }
                acc_nrm[k] = acc_nrm[k].wrapping_add(zigzag_decode(packed));
            }
            let nrm = decode_octahedral_normal(
                (acc_nrm[0] & norm_mask) as u32,
                (acc_nrm[1] & norm_mask) as u32,
                hdr.normal_precision,
            );
            normals[v] = nrm;
            tangents[v] = orthonormal_tangent(nrm);
        }
        inc_lmh(&mut lmh, norm_bpv, 2 * num_non_ref);

        // 3. Optional tangents
        if hdr.has_tangents {
            let num_tan_bits = hdr.tangent_precision + 1;
            let tan_bpv = ((num_tan_bits + 7) / 8) as usize;
            let tan_mask = if num_tan_bits < 31 {
                ((1u32 << num_tan_bits) - 1) as i32
            } else {
                i32::MAX
            };
            let mut acc_tan = 0i32;
            for (idx, &v) in non_ref_to_v.iter().enumerate() {
                let mut packed = 0u32;
                if tan_bpv >= 1 {
                    packed |= byte_at(lmh[0] + idx);
                }
                if tan_bpv >= 2 {
                    packed |= byte_at(lmh[1] + idx) << 8;
                }
                acc_tan = acc_tan.wrapping_add(zigzag_decode(packed));
                let raw = (acc_tan & tan_mask) as u32;
                let sign_neg = (raw & 1) != 0;
                let angle_q = raw >> 1;
                tangents[v] = decode_tangent_from_normal(normals[v], angle_q, hdr.tangent_precision, sign_neg);
            }
            inc_lmh(&mut lmh, tan_bpv, num_non_ref);
        }

        // 4. Optional curve radius
        if ex.has_curve_radius {
            let cr_bpv = ((ex.curve_radius_bits + 7) / 8) as usize;
            inc_lmh(&mut lmh, cr_bpv, num_non_ref);
        }

        // 5. Optional variable vertex color (`NANITE_VERTEX_COLOR_MODE_VARIABLE == 1`)
        if ex.color_mode == 1 {
            inc_lmh(&mut lmh, 1, 4 * num_non_ref);
        }

        // 6. UVs (`0..hdr.num_uvs`, 8-byte `FUVHeader` per channel at `dh.decode_info_offset`)
        let decode_info_off = dh.decode_info_offset as usize;
        for uv_i in 0..(hdr.num_uvs as usize) {
            let hdr_off = decode_info_off.saturating_add(uv_i * offsets::UE58_UV_HEADER_SIZE);
            let d0 = rd_u32(disk, hdr_off).unwrap_or(0);
            let d1 = rd_u32(disk, hdr_off + 4).unwrap_or(0);
            let bits_x = d0 & 0x1F;
            let min_x = d0 >> 5;
            let bits_y = d1 & 0x1F;
            let min_y = d1 >> 5;
            let uv_bpv = ((bits_x.max(bits_y) + 7) / 8) as usize;
            let mask_x = if bits_x >= 31 {
                i32::MAX
            } else {
                ((1u32 << bits_x) - 1) as i32
            };
            let mask_y = if bits_y >= 31 {
                i32::MAX
            } else {
                ((1u32 << bits_y) - 1) as i32
            };
            let mut acc_uv = [0i32; 2];
            for (idx, &v) in non_ref_to_v.iter().enumerate() {
                for k in 0..2 {
                    let mut packed = 0u32;
                    if uv_bpv >= 1 {
                        packed |= byte_at(lmh[0] + idx * 2 + k);
                    }
                    if uv_bpv >= 2 {
                        packed |= byte_at(lmh[1] + idx * 2 + k) << 8;
                    }
                    if uv_bpv >= 3 {
                        packed |= byte_at(lmh[2] + idx * 2 + k) << 16;
                    }
                    acc_uv[k] = acc_uv[k].wrapping_add(zigzag_decode(packed));
                }
                if uv_i == 0 || uv_i == 1 {
                    let u = decode_ue58_uv_float(
                        min_x.wrapping_add((acc_uv[0] & mask_x) as u32),
                        offsets::UE58_UV_FLOAT_MANTISSA_BITS,
                    );
                    let vv = decode_ue58_uv_float(
                        min_y.wrapping_add((acc_uv[1] & mask_y) as u32),
                        offsets::UE58_UV_FLOAT_MANTISSA_BITS,
                    );
                    if uv_i == 0 {
                        uv0[v] = [u, vv];
                    } else if let Some(ref mut uv1_vec) = uv1 {
                        uv1_vec[v] = [u, vv];
                    }
                }
            }
            inc_lmh(&mut lmh, uv_bpv, 2 * num_non_ref);
        }

        // 7. Strip triangle indices
        let idx_off = dh.index_data_offset as usize;
        let mut indices = Vec::with_capacity(num_tris * 3);
        let mut tri_ok = true;
        for t in 0..num_tris as u32 {
            match unpack_ue58_strip_indices(
                disk,
                strip_off,
                idx_off,
                dh.num_prev_ref_vertices_before_dwords,
                dh.num_prev_new_vertices_before_dwords,
                c,
                t,
            ) {
                Ok(tri)
                    if (tri[0] as usize) < num_verts
                        && (tri[1] as usize) < num_verts
                        && (tri[2] as usize) < num_verts =>
                {
                    indices.extend_from_slice(&tri);
                }
                _ => {
                    tri_ok = false;
                    break;
                }
            }
        }
        // Curve/non-triangle clusters legitimately have zero indices; only triangle
        // clusters must produce geometry.
        if !tri_ok || (num_tris > 0 && indices.is_empty()) {
            decoded.push(None);
            continue;
        }

        let material_ranges =
            decode_ue58_material_ranges(hdr.material_encoding, num_tris as u32, disk, src_packed_cluster_offset);

        decoded.push(Some(DecodedNaniteCluster {
            positions,
            normals,
            tangents,
            uv0,
            uv1,
            indices,
            material_ranges,
            lod_error: hdr.lod_error,
            edge_length: hdr.edge_length,
            bounds_center: hdr.bounds_center,
            bounds_radius: hdr.bounds_radius,
            flags: hdr.flags,
            group_index: hdr.group_index,
        }));
    }

    // Pass 2: resolve same-page (RefPageIndex == 0) and parent-page (RefPageIndex > 0) vertex refs.
    // Clusters are ordered coarse -> fine in page order, so resolving 0..n handles chained same-page refs.
    for c in 0..n {
        let dh = &disk_headers[c];
        let num_vrefs = dh.num_vertex_refs as usize;
        if num_vrefs == 0 || decoded[c].is_none() {
            continue;
        }
        let num_verts = decoded[c].as_ref().map(|cl| cl.positions.len()).unwrap_or(0);
        let bm_base = vref_bm_off + c * offsets::UE58_VERTEX_REF_BITMASK_STRIDE;
        let mut ref_to_v = Vec::with_capacity(num_vrefs);
        // Bitmask only covers the first `NANITE_MAX_CLUSTER_VERTICES` verts (see pass 1).
        for v in 0..num_verts.min(offsets::NANITE_MAX_CLUSTER_VERTICES) {
            let word = rd_u32(disk, bm_base + (v >> 5) * 4).unwrap_or(0);
            if ((word >> (v & 31)) & 1) != 0 {
                ref_to_v.push(v);
            }
        }
        let pcm_off = dh.page_cluster_map_offset as usize;
        let vref_off = dh.vertex_ref_data_offset as usize;
        let mut acc_rv = 0i32;
        let mut updates: Vec<(usize, [f32; 3], [f32; 3], [f32; 4], [f32; 2], Option<[f32; 2]>)> =
            Vec::with_capacity(ref_to_v.len());

        for (r, &dst_v) in ref_to_v.iter().enumerate() {
            let pci = disk.get(vref_off.saturating_add(r)).copied().unwrap_or(0) as usize;
            let pcd = rd_u32(disk, pcm_off.saturating_add(pci * 4)).unwrap_or(0);
            let ref_page = pcd >> offsets::NANITE_MAX_CLUSTERS_PER_PAGE_BITS;
            let ref_cl = (pcd & ((1u32 << offsets::NANITE_MAX_CLUSTERS_PER_PAGE_BITS) - 1)) as usize;
            let rv_byte = disk
                .get(vref_off.saturating_add(page_vrefs).saturating_add(r))
                .copied()
                .unwrap_or(0);
            acc_rv = acc_rv.wrapping_add(zigzag_decode(u32::from(rv_byte)));
            let ref_v = (acc_rv & 0xFF) as usize;

            if ref_page == 0 {
                if let Some(Some(src_cl)) = decoded.get(ref_cl) {
                    if ref_v < src_cl.positions.len() {
                        updates.push((
                            dst_v,
                            src_cl.positions[ref_v],
                            src_cl.normals[ref_v],
                            src_cl.tangents[ref_v],
                            src_cl.uv0[ref_v],
                            src_cl.uv1.as_ref().and_then(|u| u.get(ref_v).copied()),
                        ));
                    }
                }
            } else if let Some(resolver) = parent_resolver {
                if let Some((p, nm, t, u0, u1)) = resolver(ref_page, ref_cl, ref_v) {
                    updates.push((dst_v, p, nm, t, u0, u1));
                }
            }
        }

        if let Some(ref mut dst_cl) = decoded[c] {
            for (dst_v, p, nm, t, u0, u1) in updates {
                if dst_v < dst_cl.positions.len() {
                    dst_cl.positions[dst_v] = p;
                    dst_cl.normals[dst_v] = nm;
                    dst_cl.tangents[dst_v] = t;
                    dst_cl.uv0[dst_v] = u0;
                    if let (Some(ref mut dst_uv1), Some(src_u1)) = (&mut dst_cl.uv1, u1) {
                        if dst_v < dst_uv1.len() {
                            dst_uv1[dst_v] = src_u1;
                        }
                    }
                }
            }
        }
    }

    // Pass 3: for clusters without an explicit Nanite tangent stream, generate deterministic
    // UV-aligned MikkTSpace tangents (rather than arbitrary UV-unaligned orthonormal tangents).
    for (c, cl_opt) in decoded.iter_mut().enumerate() {
        let has_explicit = packed_clusters
            .get(c)
            .is_some_and(|h| h.has_tangents && h.tangent_precision > 0);
        if !has_explicit {
            if let Some(cl) = cl_opt.as_mut() {
                cl.tangents = compute_mikkt_tangents(&cl.positions, &cl.normals, &cl.uv0, &cl.indices);
            }
        }
    }

    decoded
}

/// Decodes a UE 5.8.3 Nanite page (with or without leading `FFixupChunk`) into high-detail
/// [`DecodedNaniteCluster`] geometry, selecting clusters cleanly according to `target_lod_error`.
///
/// Automatically detects live UE 5.8.3 disk pages (`20 B FPageDiskHeader`, `40 B FClusterDiskHeader`,
/// `16 B FPageHeader`, `128 B` 8-stripe `FPackedCluster`, ZigZag-delta `Low/Mid/High` vertex streams,
/// and 48 B strip bitmasks) as well as legacy 28 B / 44 B / 64 B synthetic test pages.
///
/// - `target_lod_error <= 0.0`: near-camera full detail (prefers leaf / finest-error clusters,
///   avoiding overlapping parent + child LOD shells).
/// - `target_lod_error > 0.0`: selects clusters whose `lod_error <= target_lod_error` (preferring
///   the coarsest valid cut within budget while never collapsing to 0 clusters).
pub fn decode_nanite_page(
    page_bytes: &[u8],
    position_precision: i32,
    normal_precision: i32,
    target_lod_error: f32,
) -> Result<Vec<DecodedNaniteCluster>, NaniteDecodeError> {
    let (fixup_opt, disk) = strip_fixup_chunk(page_bytes)?;

    if is_ue58_disk_page(disk) {
        let page_hdr = Ue58PageDiskHeader::parse(disk)?;
        if let Some(fixup) = fixup_opt {
            if fixup.num_clusters != 0 && u32::from(fixup.num_clusters) != page_hdr.num_clusters {
                return Err(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters));
            }
        }
        let n = page_hdr.num_clusters as usize;
        let mut disk_headers = Vec::with_capacity(n);
        for c in 0..n {
            let off = offsets::UE58_PAGE_DISK_HEADER_SIZE + c * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
            disk_headers.push(Ue58ClusterDiskHeader::parse(&disk[off..])?);
        }
        let cl_base = offsets::UE58_PAGE_DISK_HEADER_SIZE
            + n * offsets::UE58_CLUSTER_DISK_HEADER_SIZE
            + offsets::UE58_PAGE_GPU_HEADER_SIZE;
        let mut packed_clusters = Vec::with_capacity(n);
        let mut extras = Vec::with_capacity(n);
        for c in 0..n {
            let mut words = [0u32; 32];
            for stripe in 0..8 {
                let base = cl_base + (stripe * n + c) * 16;
                for lane in 0..4 {
                    words[stripe * 4 + lane] = rd_u32(disk, base + lane * 4)
                        .ok_or(NaniteDecodeError::TruncatedHeader("UE58 FPackedCluster"))?;
                }
            }
            let (hdr, ex) = unpack_ue58_cluster(words, position_precision, normal_precision);
            packed_clusters.push(hdr);
            extras.push(ex);
        }
        let selected_indices = select_page_clusters(&packed_clusters, target_lod_error);
        let mut all_decoded =
            decode_ue58_page_all_clusters(disk, &page_hdr, &disk_headers, &packed_clusters, &extras, None);
        let mut out = Vec::with_capacity(selected_indices.len());
        for c in selected_indices {
            if let Some(cl) = all_decoded.get_mut(c).and_then(Option::take) {
                out.push(cl);
            }
        }
        return Ok(out);
    }

    let page_hdr = PageDiskHeader::parse(disk)?;

    if let Some(fixup) = fixup_opt {
        if fixup.num_clusters != 0 && u32::from(fixup.num_clusters) != page_hdr.num_clusters {
            return Err(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters));
        }
    }

    let num_clusters = page_hdr.num_clusters as usize;
    let cluster_hdrs_off = offsets::FPAGE_DISK_HEADER_SIZE;
    let cluster_hdrs_end = cluster_hdrs_off
        .checked_add(
            num_clusters
                .checked_mul(offsets::FCLUSTER_DISK_HEADER_SIZE)
                .ok_or(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters))?,
        )
        .ok_or(NaniteDecodeError::TruncatedHeader("FClusterDiskHeader[]"))?;
    if cluster_hdrs_end > disk.len() {
        return Err(NaniteDecodeError::TruncatedHeader("FClusterDiskHeader[]"));
    }

    let mut disk_headers = Vec::with_capacity(num_clusters);
    for c in 0..num_clusters {
        let off = cluster_hdrs_off + c * offsets::FCLUSTER_DISK_HEADER_SIZE;
        disk_headers.push(ClusterDiskHeader::parse(&disk[off..])?);
    }

    // SOA FPackedCluster stripes: 4 float4 stripes * num_clusters * 16 bytes.
    let raw_float4_base = cluster_hdrs_end;
    let required_cluster_bytes = num_clusters.saturating_mul(offsets::FPACKED_CLUSTER_SIZE);
    let raw_float4_end = raw_float4_base
        .checked_add(required_cluster_bytes)
        .ok_or(NaniteDecodeError::TruncatedHeader("FPackedCluster[]"))?;
    if raw_float4_end > disk.len() {
        return Err(NaniteDecodeError::TruncatedHeader("FPackedCluster[]"));
    }

    let mut packed_clusters = Vec::with_capacity(num_clusters);
    for c in 0..num_clusters {
        let mut words = [0u32; 16];
        for stripe in 0..4 {
            let base = raw_float4_base + (stripe * num_clusters + c) * 16;
            for lane in 0..4 {
                words[stripe * 4 + lane] =
                    rd_u32(disk, base + lane * 4).ok_or(NaniteDecodeError::TruncatedHeader("FPackedCluster"))?;
            }
        }
        packed_clusters.push(PackedClusterHeader::unpack_from_words(
            words,
            position_precision,
            normal_precision,
        ));
    }

    // Determine which cluster indices satisfy `target_lod_error` before decoding streams.
    let selected_indices = select_page_clusters(&packed_clusters, target_lod_error);

    let mut decoded = Vec::with_capacity(selected_indices.len());
    for c in selected_indices {
        let cluster = decode_single_cluster(c, disk, &page_hdr, &disk_headers[c], &packed_clusters[c])?;
        decoded.push(cluster);
    }

    Ok(decoded)
}

/// Selects a non-overlapping set of clusters within a single page for `target_lod_error`.
fn select_page_clusters(clusters: &[PackedClusterHeader], target_lod_error: f32) -> Vec<usize> {
    if clusters.is_empty() {
        return Vec::new();
    }
    let threshold = target_lod_error.max(0.0);

    if threshold <= 0.0 {
        // Near camera: prefer leaf clusters (FULL_LEAF or ROOT_LEAF) if the page mixes LODs.
        let leaves: Vec<usize> = clusters
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                (c.flags & (offsets::NANITE_CLUSTER_FLAG_FULL_LEAF | offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF)) != 0
            })
            .map(|(i, _)| i)
            .collect();
        if !leaves.is_empty() {
            return leaves;
        }
        // Otherwise pick the minimum LOD-error tier present in the page.
        let min_err = clusters
            .iter()
            .map(|c| c.lod_error.max(0.0))
            .fold(f32::INFINITY, f32::min);
        let tol = (min_err * 0.05).max(1e-4);
        let finest: Vec<usize> = clusters
            .iter()
            .enumerate()
            .filter(|(_, c)| c.lod_error <= min_err + tol)
            .map(|(i, _)| i)
            .collect();
        return if finest.is_empty() {
            (0..clusters.len()).collect()
        } else {
            finest
        };
    }

    // Distance/budget selection: group clusters by distinct quantized LOD error tiers and pick
    // the coarsest tier whose error <= threshold (never collapsing below the minimum-error tier).
    let mut best_tier_err: Option<f32> = None;
    for c in clusters {
        let e = c.lod_error.max(0.0);
        if e <= threshold {
            best_tier_err = Some(match best_tier_err {
                Some(prev) => prev.max(e),
                None => e,
            });
        }
    }
    let chosen_err = best_tier_err.unwrap_or_else(|| {
        clusters
            .iter()
            .map(|c| c.lod_error.max(0.0))
            .fold(f32::INFINITY, f32::min)
    });
    let tol = (chosen_err * 0.05).max(1e-4);
    let selected: Vec<usize> = clusters
        .iter()
        .enumerate()
        .filter(|(_, c)| (c.lod_error.max(0.0) - chosen_err).abs() <= tol)
        .map(|(i, _)| i)
        .collect();
    if selected.is_empty() {
        (0..clusters.len()).collect()
    } else {
        selected
    }
}

/// Decodes a single cluster's positions, normals, tangents, UV0/UV1, indices, and material ranges.
fn decode_single_cluster(
    cluster_index: usize,
    disk: &[u8],
    page_hdr: &PageDiskHeader,
    disk_hdr: &ClusterDiskHeader,
    hdr: &PackedClusterHeader,
) -> Result<DecodedNaniteCluster, NaniteDecodeError> {
    let num_verts = hdr.num_verts;
    let num_tris = hdr.num_tris;
    if num_verts == 0
        || (num_verts as usize) > offsets::NANITE_MAX_CLUSTER_VERTICES
        || num_tris == 0
        || (num_tris as usize) > offsets::NANITE_MAX_CLUSTER_TRIANGLES
    {
        return Err(NaniteDecodeError::InvalidClusterGeometry {
            cluster_index,
            num_verts,
            num_tris,
        });
    }

    // 1. Decode quantized positions from PositionDataOffset.
    let pos_off = disk_hdr.position_data_offset as usize;
    if pos_off >= disk.len() {
        return Err(NaniteDecodeError::InvalidOffset {
            field: "PositionDataOffset",
            offset: pos_off,
            limit: disk.len(),
        });
    }
    let mut pos_r = BitReader::new(&disk[pos_off..]);
    let mut positions = Vec::with_capacity(num_verts as usize);
    for _ in 0..num_verts {
        let qx = pos_r.read_bits(hdr.pos_bits[0])?;
        let qy = pos_r.read_bits(hdr.pos_bits[1])?;
        let qz = pos_r.read_bits(hdr.pos_bits[2])?;
        let p = dequantize_position(hdr.pos_start, [qx, qy, qz], hdr.pos_precision);
        if !p[0].is_finite() || !p[1].is_finite() || !p[2].is_finite() {
            return Err(NaniteDecodeError::NonFiniteGeometry { cluster_index });
        }
        positions.push(p);
    }

    // 2. Decode triangle indices (strip-compressed or packed ref-delta).
    let idx_off = disk_hdr.index_data_offset as usize;
    if idx_off >= disk.len() {
        return Err(NaniteDecodeError::InvalidOffset {
            field: "IndexDataOffset",
            offset: idx_off,
            limit: disk.len(),
        });
    }
    let indices = if hdr.use_strip_indices {
        // Each cluster gets ceil(num_tris * 3 / 32) dwords (4 dwords = 16 bytes max for 128 tris).
        let strip_base = page_hdr.strip_bitmask_offset as usize;
        let strip_off = strip_base.saturating_add(cluster_index.saturating_mul(16));
        if strip_off >= disk.len() {
            return Err(NaniteDecodeError::InvalidOffset {
                field: "StripBitmaskOffset",
                offset: strip_off,
                limit: disk.len(),
            });
        }
        decode_strip_indices(
            cluster_index,
            &disk[strip_off..],
            &disk[idx_off..],
            num_tris,
            num_verts,
            hdr.bits_per_index,
        )?
    } else {
        decode_packed_indices(cluster_index, &disk[idx_off..], num_tris, num_verts, hdr.bits_per_index)?
    };

    // 3. Parse optional per-cluster FUVRange headers from DecodeInfoOffset.
    let num_uvs = hdr.num_uvs.min(page_hdr.num_tex_coords) as usize;
    let mut uv_ranges = Vec::with_capacity(num_uvs);
    if num_uvs > 0 {
        let decode_base = page_hdr.decode_info_offset as usize;
        let cluster_uv_base = decode_base.saturating_add(
            cluster_index
                .saturating_mul(page_hdr.num_tex_coords as usize)
                .saturating_mul(offsets::FUV_RANGE_SIZE),
        );
        for tc in 0..num_uvs {
            let off = cluster_uv_base.saturating_add(tc * offsets::FUV_RANGE_SIZE);
            // UV-range metadata must never drop real geometry: multi-UV foliage clusters whose
            // later channels fall outside the resident page slice previously hard-errored here,
            // losing the whole cluster. Keep the ranges parsed so far; missing UV0 falls back to
            // the synthetic position-derived UVs below and bad normals to smooth normals.
            let Some(range) = disk.get(off..off + offsets::FUV_RANGE_SIZE).and_then(UvRange::parse) else {
                break;
            };
            uv_ranges.push(range);
        }
    }

    // 4. Decode per-vertex attributes (octahedral normal, optional tangent, optional color, UV0..UVn).
    let attr_off = disk_hdr.attribute_data_offset as usize;
    let mut normals = Vec::with_capacity(num_verts as usize);
    let mut tangents = Vec::with_capacity(num_verts as usize);
    let mut uv0 = Vec::with_capacity(num_verts as usize);
    let mut uv1 = (num_uvs >= 2).then(|| Vec::with_capacity(num_verts as usize));

    if attr_off > 0 && attr_off < disk.len() && (hdr.normal_precision > 0 || num_uvs > 0) {
        let mut attr_r = BitReader::new(&disk[attr_off..]);
        let has_color_bits = hdr.color_bits.iter().any(|&b| b > 0);

        // Stage 3B.3: tolerance instead of `?`. Foliage clusters carry extra attribute fields
        // (wind UVs, color, curve radius) that can legitimately run past the resident page
        // slice; hard-erroring on the *attribute* stream dropped whole clusters (and, when
        // every selected cluster did this, whole meshes) to Lod0Fallback. Truncation now
        // stops attribute decoding and falls through to the smooth-normal / synthetic-UV /
        // MikkT-tangent fallbacks below — real position/index geometry is never discarded.
        let mut attr_truncated = false;
        for vi in 0..(num_verts as usize) {
            let vert_start_bit = attr_r.bit_pos();

            let n = if hdr.normal_precision > 0 {
                let (Ok(oct_x), Ok(oct_y)) = (
                    attr_r.read_bits(hdr.normal_precision),
                    attr_r.read_bits(hdr.normal_precision),
                ) else {
                    attr_truncated = true;
                    break;
                };
                decode_octahedral_normal(oct_x, oct_y, hdr.normal_precision)
            } else {
                [0.0, 0.0, 1.0]
            };
            normals.push(n);

            let t = if hdr.has_tangents && hdr.tangent_precision > 0 {
                let (Ok(binormal_neg), Ok(angle_q)) = (attr_r.read_bit(), attr_r.read_bits(hdr.tangent_precision))
                else {
                    tangents.truncate(vi);
                    attr_truncated = true;
                    break;
                };
                decode_tangent_from_normal(n, angle_q, hdr.tangent_precision, binormal_neg)
            } else {
                orthonormal_tangent(n)
            };
            tangents.push(t);

            if has_color_bits {
                let mut color_ok = true;
                for &cb in &hdr.color_bits {
                    if attr_r.read_bits(u32::from(cb)).is_err() {
                        color_ok = false;
                        break;
                    }
                }
                if !color_ok {
                    tangents.truncate(vi + 1);
                    attr_truncated = true;
                    break;
                }
            }

            if let Some(r0) = uv_ranges.first() {
                // `Ok` short-circuits: on EOF we never push a partial UV0 for this vertex.
                let uv_bits = (
                    attr_r.read_bits(u32::from(r0.num_bits[0])),
                    attr_r.read_bits(u32::from(r0.num_bits[1])),
                );
                match uv_bits {
                    (Ok(qu), Ok(qv)) => uv0.push(dequantize_uv(r0, qu, qv)),
                    _ => {
                        tangents.truncate(vi + 1);
                        attr_truncated = true;
                        break;
                    }
                }
            } else {
                let p = positions[vi];
                uv0.push([p[0] * 0.005, p[1] * 0.005]);
            }

            if let (Some(r1), Some(ref mut uv1_vec)) = (uv_ranges.get(1), &mut uv1) {
                match (
                    attr_r.read_bits(u32::from(r1.num_bits[0])),
                    attr_r.read_bits(u32::from(r1.num_bits[1])),
                ) {
                    (Ok(qu), Ok(qv)) => uv1_vec.push(dequantize_uv(r1, qu, qv)),
                    _ => {
                        tangents.truncate(vi + 1);
                        // Roll back the partial UV1 row so uv1 length stays consistent (resize below).
                        attr_truncated = true;
                        break;
                    }
                }
            }

            // Skip any extra UV2/UV3 channels present in the stream to keep vertex alignment intact.
            let mut extra_ok = true;
            for extra in uv_ranges.iter().skip(2) {
                if attr_r.read_bits(u32::from(extra.num_bits[0])).is_err()
                    || attr_r.read_bits(u32::from(extra.num_bits[1])).is_err()
                {
                    extra_ok = false;
                    break;
                }
            }
            if !extra_ok {
                tangents.truncate(vi + 1);
                attr_truncated = true;
                break;
            }

            // If BitsPerAttribute specifies a fixed per-vertex stride wider than what we read, advance.
            if hdr.bits_per_attribute > 0 {
                let target_bit = vert_start_bit.saturating_add(hdr.bits_per_attribute as usize);
                if target_bit > attr_r.bit_pos() && target_bit <= attr_r.total_bits {
                    if attr_r.seek_bit(target_bit).is_err() {
                        attr_truncated = true;
                        break;
                    }
                }
            }
        }
        if attr_truncated {
            // Restore the strict `len == positions.len()` invariants the fallbacks check:
            // partial attribute arrays are discarded wholesale (smooth normals regenerate,
            // uv0 synth + MikkT tangents below). Geometry/index data is unaffected.
            normals.clear();
            tangents.clear();
            uv0.clear();
            if let Some(ref mut v) = uv1 {
                v.clear();
            }
        }
    }

    // Fallback to smooth face-weighted normals when attribute normals were omitted, zero-precision,
    // or any decoded normal was degenerate/non-finite.
    let normals_valid = normals.len() == positions.len()
        && hdr.normal_precision > 0
        && normals.iter().all(|n| {
            let len_sq = n[0] * n[0] + n[1] * n[1] + n[2] * n[2];
            len_sq.is_finite() && len_sq > 0.25
        });
    if !normals_valid {
        normals = compute_smooth_normals(&positions, &indices);
    }
    if uv0.len() != positions.len() {
        uv0 = positions.iter().map(|p| [p[0] * 0.005, p[1] * 0.005]).collect();
    } else {
        for uv in &mut uv0 {
            if !uv[0].is_finite() {
                uv[0] = 0.0;
            }
            if !uv[1].is_finite() {
                uv[1] = 0.0;
            }
        }
    }
    if !normals_valid || !(hdr.has_tangents && hdr.tangent_precision > 0) || tangents.len() != positions.len() {
        tangents = compute_mikkt_tangents(&positions, &normals, &uv0, &indices);
    }

    // 5. Decode material ranges (fast-path inline or slow-path table).
    let material_ranges = decode_material_ranges(cluster_index, hdr.material_encoding, num_tris, disk)?;

    Ok(DecodedNaniteCluster {
        positions,
        normals,
        tangents,
        uv0,
        uv1,
        indices,
        material_ranges,
        lod_error: hdr.lod_error,
        edge_length: hdr.edge_length,
        bounds_center: hdr.bounds_center,
        bounds_radius: hdr.bounds_radius,
        flags: hdr.flags,
        group_index: hdr.group_index,
    })
}

/// Merges decoded Nanite clusters into a single render-ready [`DecodedNaniteMesh`], grouping
/// triangles cleanly by `material_slot` into minimal contiguous [`MeshSection`] spans.
pub fn merge_clusters_to_mesh(clusters: &[DecodedNaniteCluster]) -> DecodedNaniteMesh {
    let total_verts: usize = clusters.iter().map(|c| c.positions.len()).sum();
    let total_indices: usize = clusters.iter().map(|c| c.indices.len()).sum();
    let has_uv1 = !clusters.is_empty() && clusters.iter().any(|c| c.uv1.is_some());

    let mut positions = Vec::with_capacity(total_verts);
    let mut normals = Vec::with_capacity(total_verts);
    let mut tangents = Vec::with_capacity(total_verts);
    let mut uv0 = Vec::with_capacity(total_verts);
    let mut uv1 = has_uv1.then(|| Vec::with_capacity(total_verts));

    // Bucket triangles by material_slot so every material slot becomes one contiguous MeshSection.
    let mut by_material: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut min_lod_error = f32::INFINITY;
    let mut max_lod_error = 0.0f32;

    for cluster in clusters {
        if cluster.positions.is_empty() || cluster.indices.len() < 3 {
            continue;
        }
        let base_vertex = positions.len() as u32;
        positions.extend_from_slice(&cluster.positions);

        if cluster.normals.len() == cluster.positions.len() {
            normals.extend_from_slice(&cluster.normals);
        } else {
            let computed = compute_smooth_normals(&cluster.positions, &cluster.indices);
            normals.extend_from_slice(&computed);
        }

        if cluster.uv0.len() == cluster.positions.len() {
            uv0.extend_from_slice(&cluster.uv0);
        } else {
            for p in &cluster.positions {
                uv0.push([p[0] * 0.005, p[1] * 0.005]);
            }
        }

        if cluster.tangents.len() == cluster.positions.len() {
            tangents.extend_from_slice(&cluster.tangents);
        } else {
            let computed = compute_mikkt_tangents(
                &cluster.positions,
                &normals[base_vertex as usize..],
                &uv0[base_vertex as usize..],
                &cluster.indices,
            );
            tangents.extend_from_slice(&computed);
        }

        if let Some(ref mut uv1_dst) = uv1 {
            if let Some(ref c_uv1) = cluster.uv1 {
                if c_uv1.len() == cluster.positions.len() {
                    uv1_dst.extend_from_slice(c_uv1);
                } else {
                    uv1_dst.resize(positions.len(), [0.0, 0.0]);
                }
            } else {
                uv1_dst.resize(positions.len(), [0.0, 0.0]);
            }
        }

        min_lod_error = min_lod_error.min(cluster.lod_error.max(0.0));
        max_lod_error = max_lod_error.max(cluster.lod_error.max(0.0));

        let num_tris = (cluster.indices.len() / 3) as u32;
        if cluster.material_ranges.is_empty() {
            let bucket = by_material.entry(0).or_default();
            for &idx in &cluster.indices[..(num_tris as usize) * 3] {
                bucket.push(base_vertex + idx);
            }
        } else {
            for range in &cluster.material_ranges {
                let start = (range.tri_start as usize).saturating_mul(3);
                let end = (range.tri_start.saturating_add(range.tri_length) as usize)
                    .saturating_mul(3)
                    .min(cluster.indices.len());
                if start >= end {
                    continue;
                }
                let bucket = by_material.entry(range.material_slot).or_default();
                for &idx in &cluster.indices[start..end] {
                    bucket.push(base_vertex + idx);
                }
            }
        }
    }

    let mut indices = Vec::with_capacity(total_indices);
    let mut sections = Vec::with_capacity(by_material.len());
    for (material_index, mat_indices) in by_material {
        let num_triangles = (mat_indices.len() / 3) as u32;
        if num_triangles == 0 {
            continue;
        }
        let first_index = indices.len() as u32;
        indices.extend_from_slice(&mat_indices[..(num_triangles as usize) * 3]);
        sections.push(MeshSection {
            material_index,
            first_index,
            num_triangles,
        });
    }

    if !min_lod_error.is_finite() {
        min_lod_error = 0.0;
    }

    DecodedNaniteMesh {
        positions,
        normals,
        tangents,
        uv0,
        uv1,
        indices,
        sections,
        source_cluster_count: clusters.len(),
        selected_cluster_count: clusters.len(),
        root_pages_decoded: 0,
        streamable_pages_decoded: 0,
        min_lod_error,
        max_lod_error,
    }
}

/// Format-specific parsed page headers inside [`ParsedNanitePage`].
enum ParsedPageFormat {
    Legacy {
        page_hdr: PageDiskHeader,
        disk_headers: Vec<ClusterDiskHeader>,
    },
    Ue58 {
        page_hdr: Ue58PageDiskHeader,
        disk_headers: Vec<Ue58ClusterDiskHeader>,
        extras: Vec<Ue58ClusterExtras>,
    },
}

/// Parsed page headers ready for multi-page hierarchy & LOD cluster selection without decoding
/// unselected clusters.
struct ParsedNanitePage {
    disk_offset: usize,
    raw_bytes: Vec<u8>,
    fixup: Option<ParsedFixupChunk>,
    format: ParsedPageFormat,
    packed_clusters: Vec<PackedClusterHeader>,
}

fn parse_nanite_page_headers(
    page_bytes: Vec<u8>,
    position_precision: i32,
    normal_precision: i32,
) -> Result<ParsedNanitePage, NaniteDecodeError> {
    let parsed_fixup = if page_bytes.len() >= offsets::FFIXUP_CHUNK_HEADER_SIZE
        && rd_u16(&page_bytes, 0) == Some(offsets::NANITE_FIXUP_MAGIC)
    {
        Some(ParsedFixupChunk::parse(&page_bytes)?)
    } else {
        None
    };
    let (fixup_opt, disk) = strip_fixup_chunk(&page_bytes)?;
    let disk_offset = page_bytes.len() - disk.len();

    if is_ue58_disk_page(disk) {
        let page_hdr = Ue58PageDiskHeader::parse(disk)?;
        if let Some(fixup) = fixup_opt {
            if fixup.num_clusters != 0 && u32::from(fixup.num_clusters) != page_hdr.num_clusters {
                return Err(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters));
            }
        }
        let n = page_hdr.num_clusters as usize;
        let mut disk_headers = Vec::with_capacity(n);
        for c in 0..n {
            let off = offsets::UE58_PAGE_DISK_HEADER_SIZE + c * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
            disk_headers.push(Ue58ClusterDiskHeader::parse(&disk[off..])?);
        }
        let cl_base = offsets::UE58_PAGE_DISK_HEADER_SIZE
            + n * offsets::UE58_CLUSTER_DISK_HEADER_SIZE
            + offsets::UE58_PAGE_GPU_HEADER_SIZE;
        let mut packed_clusters = Vec::with_capacity(n);
        let mut extras = Vec::with_capacity(n);
        for c in 0..n {
            let mut words = [0u32; 32];
            for stripe in 0..8 {
                let base = cl_base + (stripe * n + c) * 16;
                for lane in 0..4 {
                    words[stripe * 4 + lane] = rd_u32(disk, base + lane * 4)
                        .ok_or(NaniteDecodeError::TruncatedHeader("UE58 FPackedCluster"))?;
                }
            }
            let (hdr, ex) = unpack_ue58_cluster(words, position_precision, normal_precision);
            packed_clusters.push(hdr);
            extras.push(ex);
        }
        return Ok(ParsedNanitePage {
            disk_offset,
            raw_bytes: page_bytes,
            fixup: parsed_fixup,
            format: ParsedPageFormat::Ue58 {
                page_hdr,
                disk_headers,
                extras,
            },
            packed_clusters,
        });
    }

    let page_hdr = PageDiskHeader::parse(disk)?;

    if let Some(fixup) = fixup_opt {
        if fixup.num_clusters != 0 && u32::from(fixup.num_clusters) != page_hdr.num_clusters {
            return Err(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters));
        }
    }

    let num_clusters = page_hdr.num_clusters as usize;
    let cluster_hdrs_off = offsets::FPAGE_DISK_HEADER_SIZE;
    let cluster_hdrs_end = cluster_hdrs_off
        .checked_add(
            num_clusters
                .checked_mul(offsets::FCLUSTER_DISK_HEADER_SIZE)
                .ok_or(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters))?,
        )
        .ok_or(NaniteDecodeError::TruncatedHeader("FClusterDiskHeader[]"))?;
    if cluster_hdrs_end > disk.len() {
        return Err(NaniteDecodeError::TruncatedHeader("FClusterDiskHeader[]"));
    }

    let mut disk_headers = Vec::with_capacity(num_clusters);
    for c in 0..num_clusters {
        let off = cluster_hdrs_off + c * offsets::FCLUSTER_DISK_HEADER_SIZE;
        disk_headers.push(ClusterDiskHeader::parse(&disk[off..])?);
    }

    let raw_float4_base = cluster_hdrs_end;
    let required_cluster_bytes = num_clusters.saturating_mul(offsets::FPACKED_CLUSTER_SIZE);
    let raw_float4_end = raw_float4_base
        .checked_add(required_cluster_bytes)
        .ok_or(NaniteDecodeError::TruncatedHeader("FPackedCluster[]"))?;
    if raw_float4_end > disk.len() {
        return Err(NaniteDecodeError::TruncatedHeader("FPackedCluster[]"));
    }

    let mut packed_clusters = Vec::with_capacity(num_clusters);
    for c in 0..num_clusters {
        let mut words = [0u32; 16];
        for stripe in 0..4 {
            let base = raw_float4_base + (stripe * num_clusters + c) * 16;
            for lane in 0..4 {
                words[stripe * 4 + lane] =
                    rd_u32(disk, base + lane * 4).ok_or(NaniteDecodeError::TruncatedHeader("FPackedCluster"))?;
            }
        }
        packed_clusters.push(PackedClusterHeader::unpack_from_words(
            words,
            position_precision,
            normal_precision,
        ));
    }

    Ok(ParsedNanitePage {
        disk_offset,
        raw_bytes: page_bytes,
        fixup: parsed_fixup,
        format: ParsedPageFormat::Legacy { page_hdr, disk_headers },
        packed_clusters,
    })
}

/// Resolves a hierarchy leaf's `page_index` to a local resource page in `pages` (supporting both
/// un-fixed local page indices and root-offset GPU page indices).
#[inline]
fn resolve_leaf_page_index(
    raw_page_index: u32,
    root_page_index: i32,
    pages: &BTreeMap<u32, ParsedNanitePage>,
) -> Option<u32> {
    if pages.contains_key(&raw_page_index) {
        return Some(raw_page_index);
    }
    if root_page_index > 0 {
        let base = root_page_index as u32;
        if let Some(local) = raw_page_index.checked_sub(base) {
            if pages.contains_key(&local) {
                return Some(local);
            }
        }
    }
    None
}

/// Selects a non-overlapping set of `(page_index, cluster_index)` across all CPU-available
/// root and streamable pages, using `HierarchyNodes` when resident and never double-drawing
/// parent + child clusters of the same surface.
fn select_multipage_cluster_keys(
    pages: &BTreeMap<u32, ParsedNanitePage>,
    nodes: &[PackedHierarchyNode],
    root_offsets: &[u32],
    num_root_pages: u32,
    total_pages: usize,
    root_page_index: i32,
    target_lod_error: f32,
) -> Vec<(u32, usize)> {
    if pages.is_empty() {
        return Vec::new();
    }
    let threshold = target_lod_error.max(0.0);

    // 1. Collect candidate (page_index, cluster_index) keys.
    //    If HierarchyNodes resolve to available pages, traverse the BVH first so only reachable
    //    cluster groups satisfying `max_parent_lod_error > threshold` are considered.
    let mut candidates: Vec<(u32, usize)> = Vec::new();
    let mut seen: BTreeSet<(u32, usize)> = BTreeSet::new();

    if !nodes.is_empty() {
        let roots: Vec<usize> = if root_offsets.is_empty() {
            vec![0]
        } else {
            root_offsets
                .iter()
                .map(|&r| r as usize)
                .filter(|&r| r < nodes.len())
                .collect()
        };
        let mut stack = Vec::with_capacity(64);
        let mut visited_nodes: BTreeSet<usize> = BTreeSet::new();
        for r in roots {
            stack.push(r);
        }
        let max_visits = nodes.len().min(65_536);

        while let Some(node_idx) = stack.pop() {
            if visited_nodes.len() >= max_visits || !visited_nodes.insert(node_idx) {
                continue;
            }
            let Some(node) = nodes.get(node_idx) else {
                continue;
            };
            for child in &node.children {
                if !child.is_enabled() {
                    continue;
                }
                if child.is_leaf() {
                    let parent_too_coarse =
                        threshold <= 0.0 || child.max_parent_lod_error > threshold || child.max_parent_lod_error <= 0.0;
                    if !parent_too_coarse {
                        continue;
                    }
                    let (raw_page, first_cluster) = child.leaf_page_and_cluster();
                    let Some(page_idx) = resolve_leaf_page_index(raw_page, root_page_index, pages) else {
                        continue;
                    };
                    let page = &pages[&page_idx];
                    let start = first_cluster as usize;
                    let end = start
                        .saturating_add(child.leaf_cluster_count() as usize)
                        .min(page.packed_clusters.len());
                    for c in start..end {
                        if seen.insert((page_idx, c)) {
                            candidates.push((page_idx, c));
                        }
                    }
                } else {
                    let next_idx = child.child_start_reference as usize;
                    if next_idx < nodes.len() && (threshold <= 0.0 || child.max_parent_lod_error > threshold) {
                        stack.push(next_idx);
                    }
                }
            }
        }
    }

    // Also include any available streaming/root pages not referenced by un-fixed HierarchyNodes
    // (e.g., when UE5 only patched GPU hierarchy copies or synthetic meshes omit HierarchyNodes).
    let hierarchy_hit_streaming = candidates.iter().any(|&(p, _)| p >= num_root_pages);
    let available_has_streaming = pages.keys().any(|&p| p >= num_root_pages);
    if candidates.is_empty() || (available_has_streaming && !hierarchy_hit_streaming) {
        candidates.clear();
        seen.clear();
        for (&page_idx, page) in pages {
            for c in 0..page.packed_clusters.len() {
                if seen.insert((page_idx, c)) {
                    candidates.push((page_idx, c));
                }
            }
        }
    }

    // 2. Enforce strict parent/child non-duplication across root & streaming pages.
    // Stage 3H.3: this path's output is the FINAL cut (no parent-replacement step), so a
    // zero-triangle voxel/curve candidate can only poison it — e.g. a `FULL_LEAF` voxel root
    // winning the `all_streaming_loaded` early return below while real `STREAMING_LEAF`
    // triangle leaves are dropped, yielding `zero_output_tris:decoded_clusters=1` on foliage
    // (`BigPalm_SM`/`Kapok_SM`/`UmbrellaTree_SM`). Drop zero-tri candidates whenever any
    // triangle candidate exists; they remain reachable only when nothing else was loaded.
    if candidates
        .iter()
        .any(|&(p, c)| pages[&p].packed_clusters[c].num_tris > 0)
    {
        candidates.retain(|&(p, c)| pages[&p].packed_clusters[c].num_tris > 0);
    }
    let has_streaming = candidates.iter().any(|&(p, _)| p >= num_root_pages);
    let all_streaming_loaded =
        total_pages > num_root_pages as usize && (num_root_pages..total_pages as u32).all(|p| pages.contains_key(&p));

    if threshold <= 0.0 {
        if has_streaming {
            // Streaming leaf pages are available: prefer FULL_LEAF clusters everywhere (both root
            // FULL_LEAF clusters that have no finer children and streaming FULL_LEAF clusters),
            // NEVER double-drawing coarse ROOT_LEAF-only parents whose children are resident!
            let full_leaves: Vec<(u32, usize)> = candidates
                .iter()
                .copied()
                .filter(|&(p, c)| (pages[&p].packed_clusters[c].flags & offsets::NANITE_CLUSTER_FLAG_FULL_LEAF) != 0)
                .collect();
            let streaming_leaves: Vec<(u32, usize)> = candidates
                .iter()
                .copied()
                .filter(|&(p, c)| {
                    p >= num_root_pages
                        && (pages[&p].packed_clusters[c].flags
                            & (offsets::NANITE_CLUSTER_FLAG_FULL_LEAF | offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF))
                            != 0
                })
                .collect();

            // Stage 3H.3: the fully-loaded early return must include STREAMING_LEAF-only
            // streaming clusters (the partial branch below already does). Returning FULL_LEAF
            // clusters alone dropped real triangle leaves whose flag is STREAMING_LEAF and
            // could return a lone zero-tri voxel root (`zero_output_tris:decoded_clusters=1`).
            let full_or_streaming_leaves: Vec<(u32, usize)> = candidates
                .iter()
                .copied()
                .filter(|&(p, c)| {
                    let f = pages[&p].packed_clusters[c].flags;
                    (f & offsets::NANITE_CLUSTER_FLAG_FULL_LEAF) != 0
                        || (p >= num_root_pages && (f & offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF) != 0)
                })
                .collect();
            if all_streaming_loaded && !full_or_streaming_leaves.is_empty() {
                return full_or_streaming_leaves;
            }
            if !full_leaves.is_empty() || !streaming_leaves.is_empty() {
                // Partial streaming: keep all FULL_LEAF + STREAMING_LEAF clusters, plus any
                // ROOT_LEAF-only cluster whose group_index is NOT superseded by a loaded streaming cluster.
                let streaming_groups: BTreeSet<u32> = candidates
                    .iter()
                    .filter(|&&(p, _)| p >= num_root_pages)
                    .map(|&(p, c)| pages[&p].packed_clusters[c].group_index)
                    .collect();
                let mut out = Vec::with_capacity(candidates.len());
                for &(p, c) in &candidates {
                    let hdr = &pages[&p].packed_clusters[c];
                    let is_full_leaf = (hdr.flags & offsets::NANITE_CLUSTER_FLAG_FULL_LEAF) != 0;
                    let is_stream_leaf =
                        p >= num_root_pages && (hdr.flags & offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF) != 0;
                    let is_root_leaf = p < num_root_pages && (hdr.flags & offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF) != 0;
                    if is_full_leaf || is_stream_leaf || (is_root_leaf && !streaming_groups.contains(&hdr.group_index))
                    {
                        out.push((p, c));
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            }
        } else {
            // Root-pages-only: keep FULL_LEAF | ROOT_LEAF clusters, excluding coarse internal parents.
            let leaves: Vec<(u32, usize)> = candidates
                .iter()
                .copied()
                .filter(|&(p, c)| {
                    (pages[&p].packed_clusters[c].flags
                        & (offsets::NANITE_CLUSTER_FLAG_FULL_LEAF | offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF))
                        != 0
                })
                .collect();
            if !leaves.is_empty() {
                return leaves;
            }
        }

        // Fallback when leaf flags are unset: select only the finest LOD-error tier.
        let min_err = candidates
            .iter()
            .map(|&(p, c)| pages[&p].packed_clusters[c].lod_error.max(0.0))
            .fold(f32::INFINITY, f32::min);
        let tol = (min_err * 0.05).max(1e-4);
        let finest: Vec<(u32, usize)> = candidates
            .iter()
            .copied()
            .filter(|&(p, c)| pages[&p].packed_clusters[c].lod_error.max(0.0) <= min_err + tol)
            .collect();
        return if finest.is_empty() { candidates } else { finest };
    }

    // Distance/budget selection (`target_lod_error > 0.0`): pick the single coarsest LOD-error tier
    // whose error <= threshold across all candidate clusters (never mixing parent + child tiers).
    let mut best_tier_err: Option<f32> = None;
    for &(p, c) in &candidates {
        let e = pages[&p].packed_clusters[c].lod_error.max(0.0);
        if e <= threshold {
            best_tier_err = Some(match best_tier_err {
                Some(prev) => prev.max(e),
                None => e,
            });
        }
    }
    let chosen_err = best_tier_err.unwrap_or_else(|| {
        candidates
            .iter()
            .map(|&(p, c)| pages[&p].packed_clusters[c].lod_error.max(0.0))
            .fold(f32::INFINITY, f32::min)
    });
    let tol = (chosen_err * 0.05).max(1e-4);
    let selected: Vec<(u32, usize)> = candidates
        .iter()
        .copied()
        .filter(|&(p, c)| (pages[&p].packed_clusters[c].lod_error.max(0.0) - chosen_err).abs() <= tol)
        .collect();
    if selected.is_empty() {
        candidates
    } else {
        selected
    }
}

#[inline]
fn cluster_tri_count(pages: &BTreeMap<u32, ParsedNanitePage>, page_idx: u32, cluster_idx: usize) -> usize {
    pages
        .get(&page_idx)
        .and_then(|p| p.packed_clusters.get(cluster_idx))
        .map(|h| h.num_tris as usize)
        .unwrap_or(0)
}

#[inline]
fn keys_tri_count(pages: &BTreeMap<u32, ParsedNanitePage>, keys: &[(u32, usize)]) -> usize {
    keys.iter().map(|&(p, c)| cluster_tri_count(pages, p, c)).sum()
}

/// Resolves the contiguous cluster range `[start..end)` owned by one `FPartFixup` inside its page.
fn part_fixup_cluster_range(
    page: &ParsedNanitePage,
    part: &PartFixup,
    all_parts: &[PartFixup],
) -> std::ops::Range<usize> {
    let n = page.packed_clusters.len();
    let start = part.start_cluster_index as usize;
    if start >= n {
        return 0..0;
    }
    let next_part_start = all_parts
        .iter()
        .filter(|other| other.page_index == part.page_index && (other.start_cluster_index as usize) > start)
        .map(|other| other.start_cluster_index as usize)
        .min()
        .unwrap_or(n)
        .min(n);
    let gid = page.packed_clusters[start].group_index;
    let mut end = start + 1;
    while end < next_part_start && page.packed_clusters[end].group_index == gid {
        end += 1;
    }
    start..end
}

/// Resolves all `PageDependencies` of `page_idx` from `PageStreamingStates` + `PageDependencies`.
fn page_dependency_indices(states: &[PageStreamingState], page_deps: &[u16], page_idx: u32) -> Vec<u32> {
    let Some(st) = states.get(page_idx as usize) else {
        return Vec::new();
    };
    let dep_start = st.dependencies_start as usize;
    let dep_end = dep_start.saturating_add(st.dependencies_num as usize);
    if dep_end > page_deps.len() {
        return Vec::new();
    }
    let is_rel = (st.flags & offsets::NANITE_PAGE_FLAG_RELATIVE_ENCODING) != 0;
    let mut out = Vec::with_capacity(st.dependencies_num as usize);
    for &raw_dep in &page_deps[dep_start..dep_end] {
        let dep_page = if is_rel {
            page_idx.wrapping_sub(u32::from(raw_dep))
        } else {
            u32::from(raw_dep)
        };
        if (dep_page as usize) < states.len() {
            out.push(dep_page);
        }
    }
    out
}

/// Picks the finest complete single `lod_error` tier from `candidates` that stays within
/// `max_triangles` (or the coarsest tier if even the coarsest exceeds `max_triangles`).
fn select_best_error_tier_within_budget(
    pages: &BTreeMap<u32, ParsedNanitePage>,
    candidates: &[(u32, usize)],
    target_lod_error: f32,
    max_triangles: usize,
) -> Vec<(u32, usize)> {
    if candidates.is_empty() {
        return Vec::new();
    }
    // Collect distinct sorted LOD error tiers (ascending: finest -> coarsest).
    let mut errs: Vec<f32> = candidates
        .iter()
        .map(|&(p, c)| pages[&p].packed_clusters[c].lod_error.max(0.0))
        .filter(|e| e.is_finite())
        .collect();
    errs.sort_by(|a, b| a.total_cmp(b));
    let mut tiers: Vec<f32> = Vec::new();
    for e in errs {
        let same = tiers
            .last()
            .is_some_and(|&prev| (e - prev).abs() <= (prev * 0.05).max(1e-4));
        if !same {
            tiers.push(e);
        }
    }
    if tiers.is_empty() {
        return candidates.to_vec();
    }

    let threshold = target_lod_error.max(0.0);
    // Start at the coarsest tier <= threshold (or finest if threshold == 0.0), then climb coarser
    // only as needed to fit `max_triangles`.
    let start_idx = if threshold <= 0.0 {
        0
    } else {
        tiers
            .iter()
            .rposition(|&e| e <= threshold + (e * 0.05).max(1e-4))
            .unwrap_or(0)
    };

    let mut fallback_coarsest: Option<Vec<(u32, usize)>> = None;
    for &tier_err in &tiers[start_idx..] {
        let tol = (tier_err * 0.05).max(1e-4);
        let cut: Vec<(u32, usize)> = candidates
            .iter()
            .copied()
            .filter(|&(p, c)| {
                let hdr = &pages[&p].packed_clusters[c];
                hdr.num_tris > 0 && (hdr.lod_error.max(0.0) - tier_err).abs() <= tol
            })
            .collect();
        if cut.is_empty() {
            continue;
        }
        let tris = keys_tri_count(pages, &cut);
        if tris <= max_triangles {
            return cut;
        }
        fallback_coarsest = Some(cut);
    }
    fallback_coarsest.unwrap_or_else(|| candidates.to_vec())
}

/// Seeds the exact root-only complete cut (pages `0..root_count`) under `max_triangles`.
///
/// Uses `ROOT_LEAF | STREAMING_LEAF | FULL_LEAF` root clusters directly when they fit
/// `max_triangles`; if root alone exceeds `max_triangles`, steps intra-root `GroupFixup`s from
/// the coarsest `ROOT_GROUP` clusters or selects the finest `lod_error` tier within budget.
fn seed_root_fixup_cut(
    parsed_pages: &BTreeMap<u32, ParsedNanitePage>,
    root_count: u32,
    target_lod_error: f32,
    max_triangles: usize,
) -> (BTreeSet<(u32, usize)>, usize) {
    let mut root_leaves: BTreeSet<(u32, usize)> = BTreeSet::new();
    let mut all_root_valid: Vec<(u32, usize)> = Vec::new();
    // Stage 3H.3: UE 5.8 foliage root pages (`BigPalm_SM`, `Kapok_SM`, `UmbrellaTree_SM`, ...)
    // carry ONLY zero-triangle voxel/curve clusters (`NumTris == 0`) as far-distance placeholders
    // whose `GroupFixup` children on streamable pages hold the real triangles. They must seed the
    // active cut (at 0 tris) or `apply_ready_fixup_groups` can never validate their parents
    // (`parents_valid` requires the parent in `active_clusters`) and the decoder aborts before
    // descending — the live `zero_output_tris:decoded_clusters=1` / `no_clusters_selected` foliage
    // collapse. Placeholders decode vertex-only and are removed atomically when a group installs.
    let mut zero_tri_placeholders: BTreeSet<(u32, usize)> = BTreeSet::new();
    for (&page_idx, page) in parsed_pages {
        if page_idx >= root_count {
            continue;
        }
        for (c, hdr) in page.packed_clusters.iter().enumerate() {
            if hdr.num_tris == 0 {
                zero_tri_placeholders.insert((page_idx, c));
                continue;
            }
            all_root_valid.push((page_idx, c));
            let is_leaf = (hdr.flags
                & (offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF
                    | offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF
                    | offsets::NANITE_CLUSTER_FLAG_FULL_LEAF))
                != 0;
            if is_leaf {
                root_leaves.insert((page_idx, c));
            }
        }
    }

    // Every return unions the zero-tri placeholders (0 tris, so budgets/`root_already_full`
    // are unaffected) so fixup groups parenting on a voxel/curve root cluster can install.
    let with_placeholders = |mut set: BTreeSet<(u32, usize)>| {
        set.extend(zero_tri_placeholders.iter().copied());
        set
    };

    if root_leaves.is_empty() {
        let fallback =
            select_best_error_tier_within_budget(parsed_pages, &all_root_valid, target_lod_error, max_triangles);
        let tris = keys_tri_count(parsed_pages, &fallback);
        return (with_placeholders(fallback.into_iter().collect()), tris);
    }

    let root_leaf_tris: usize = root_leaves
        .iter()
        .map(|&(p, c)| cluster_tri_count(parsed_pages, p, c))
        .sum();
    if root_leaf_tris <= max_triangles {
        return (with_placeholders(root_leaves), root_leaf_tris);
    }

    // Root leaves alone exceeded max_triangles (e.g. multi-root-page mega-mesh or tight far LOD):
    // try coarsest ROOT_GROUP clusters first, then coarsest lod_error tier within max_triangles.
    let root_groups: Vec<(u32, usize)> = all_root_valid
        .iter()
        .copied()
        .filter(|&(p, c)| (parsed_pages[&p].packed_clusters[c].flags & offsets::NANITE_CLUSTER_FLAG_ROOT_GROUP) != 0)
        .collect();
    if !root_groups.is_empty() {
        let rg_tris = keys_tri_count(parsed_pages, &root_groups);
        if rg_tris <= max_triangles {
            return (with_placeholders(root_groups.into_iter().collect()), rg_tris);
        }
    }

    let tiered =
        select_best_error_tier_within_budget(parsed_pages, &all_root_valid, target_lod_error.max(0.5), max_triangles);
    let tiered_tris = keys_tri_count(parsed_pages, &tiered);
    if tiered_tris < root_leaf_tris {
        (with_placeholders(tiered.into_iter().collect()), tiered_tris)
    } else {
        (with_placeholders(root_leaves), root_leaf_tris)
    }
}

/// Applies all ready, budget-fitting `FFixupChunk::GroupFixup` refinements from `parsed_pages`
/// onto `active_clusters`, preserving the exact zero-hole / zero-overlap cut invariant by
/// induction: a group is installed ONLY when all its `PageDependencies` are loaded, all its
/// `ParentFixup` parent clusters are currently active, and `next_tris <= max_triangles`.
///
/// Returns the number of newly installed groups.
#[allow(clippy::too_many_arguments)]
fn apply_ready_fixup_groups(
    parsed_pages: &BTreeMap<u32, ParsedNanitePage>,
    page_range_lookup: &[u32],
    root_count: u32,
    target_lod_error: f32,
    max_triangles: usize,
    installed_groups: &mut BTreeSet<(u32, usize)>,
    active_clusters: &mut BTreeSet<(u32, usize)>,
    active_tris: &mut usize,
) -> usize {
    let threshold = target_lod_error.max(0.0);
    let mut total_installed = 0usize;

    // Fixed-point loop so chained groups within the same loaded page refine cleanly in
    // coarsest-parent-first order without exceeding `max_triangles`.
    for _pass in 0..8 {
        let mut ready: Vec<(f32, u32, usize, Vec<(u32, usize)>, Vec<(u32, usize)>)> = Vec::new();

        for (&owner_page, page) in parsed_pages {
            if owner_page < root_count {
                continue;
            }
            let Some(ref fixup) = page.fixup else {
                continue;
            };
            for (g_idx, g) in fixup.group_fixups.iter().enumerate() {
                if installed_groups.contains(&(owner_page, g_idx)) {
                    continue;
                }
                if g.num_part_fixups == 0 || g.num_parent_fixups == 0 {
                    continue;
                }
                if !page_range_key_is_resident(g.page_dependencies, page_range_lookup, root_count, &|p| {
                    parsed_pages.contains_key(&p)
                }) {
                    continue;
                }

                // Collect exact parent clusters from `FParentFixup[]`.
                let par_start = g.first_parent_fixup as usize;
                let par_end = par_start.saturating_add(g.num_parent_fixups as usize);
                if par_end > fixup.parent_fixups.len() {
                    continue;
                }
                let mut removed: Vec<(u32, usize)> = Vec::new();
                let mut parents_valid = true;
                let mut max_parent_err = 0.0f32;
                for pf in &fixup.parent_fixups[par_start..par_end] {
                    let ci_start = pf.first_cluster_index as usize;
                    let ci_end = ci_start.saturating_add(pf.num_cluster_indices as usize);
                    if ci_end > fixup.cluster_indices.len() {
                        parents_valid = false;
                        break;
                    }
                    let parent_page = u32::from(pf.page_index);
                    for &ci in &fixup.cluster_indices[ci_start..ci_end] {
                        let key = (parent_page, usize::from(ci));
                        if !active_clusters.contains(&key) {
                            parents_valid = false;
                            break;
                        }
                        if let Some(hdr) = parsed_pages
                            .get(&parent_page)
                            .and_then(|p| p.packed_clusters.get(usize::from(ci)))
                        {
                            let e = hdr.lod_error.max(0.0);
                            if e.is_finite() {
                                max_parent_err = max_parent_err.max(e);
                            }
                        }
                        if !removed.contains(&key) {
                            removed.push(key);
                        }
                    }
                    if !parents_valid {
                        break;
                    }
                }
                if !parents_valid || removed.is_empty() {
                    continue;
                }
                // Respect target_lod_error: if all parent clusters are already within budget, stop refining this patch.
                if threshold > 0.0 && max_parent_err <= threshold {
                    continue;
                }

                // Collect exact child clusters from `FPartFixup[]`.
                let part_start = g.first_part_fixup as usize;
                let part_end = part_start.saturating_add(g.num_part_fixups as usize);
                if part_end > fixup.part_fixups.len() {
                    continue;
                }
                let mut added: Vec<(u32, usize)> = Vec::new();
                let mut parts_resident = true;
                for part in &fixup.part_fixups[part_start..part_end] {
                    let p_idx = u32::from(part.page_index);
                    let Some(target_page) = parsed_pages.get(&p_idx) else {
                        parts_resident = false;
                        break;
                    };
                    let range = part_fixup_cluster_range(target_page, part, &fixup.part_fixups);
                    for c in range {
                        // Stage 3H.3: keep zero-tri clusters as placeholders too — a later
                        // group may parent on a voxel/curve cluster installed by this group,
                        // and `parents_valid` requires it in `active_clusters`. They add 0 tris
                        // and decode vertex-only (`merge_clusters_to_mesh` skips index-less
                        // clusters), so they never displace real triangle siblings.
                        let key = (p_idx, c);
                        if !added.contains(&key) {
                            added.push(key);
                        }
                    }
                }
                if !parts_resident || added.is_empty() {
                    continue;
                }

                ready.push((max_parent_err, owner_page, g_idx, removed, added));
            }
        }

        if ready.is_empty() {
            break;
        }

        // Refine highest-error parent patches FIRST so visual quality stays uniform across the mesh.
        ready.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        // Stage 3H.3 (UltimateRock-style mid-budget cracks): the `active_tris == 0` escape below
        // exists so a mesh whose every covering group alone exceeds the budget still yields SOME
        // geometry. But when the seed is zero-tri placeholders (voxel foliage roots), installing
        // the first oversize group made `active_tris > 0` and blocked every later group — a
        // one-region mesh with holes everywhere else. Only take the escape when NO ready group
        // fits the budget at pass start, and only for the first group installed in the pass.
        let any_group_fits = ready.iter().any(|(_, _, _, removed, added)| {
            let next = (*active_tris)
                .saturating_sub(keys_tri_count(parsed_pages, removed))
                .saturating_add(keys_tri_count(parsed_pages, added));
            next <= max_triangles
        });

        let mut pass_installed = 0usize;
        for (_err, owner_page, g_idx, removed, added) in ready {
            // Re-verify all parents are still active (no overlapping group claimed them this pass).
            if !removed.iter().all(|k| active_clusters.contains(k)) {
                continue;
            }
            let removed_tris = keys_tri_count(parsed_pages, &removed);
            let added_tris = keys_tri_count(parsed_pages, &added);
            let next_tris = active_tris.saturating_sub(removed_tris).saturating_add(added_tris);
            if next_tris > max_triangles && (*active_tris > 0 || any_group_fits || pass_installed > 0) {
                continue;
            }
            for k in &removed {
                active_clusters.remove(k);
            }
            for k in &added {
                active_clusters.insert(*k);
            }
            *active_tris = next_tris;
            installed_groups.insert((owner_page, g_idx));
            pass_installed += 1;
            total_installed += 1;
        }
        if pass_installed == 0 {
            break;
        }
    }

    total_installed
}

/// Handoff between [`decode_static_mesh_nanite_budgeted_ex`] (core) and its `Option` wrappers.
struct BudgetedDecodeOutcome {
    mesh: Option<DecodedNaniteMesh>,
    reason: Option<NaniteFallbackReason>,
}

/// Budgeted, progressive, multi-page UE 5.8.3 Nanite decoder with pluggable streaming-page loader.
///
/// Always selects a **complete, hole-free, non-overlapping** hierarchy cut whose triangle count
/// stays within `max_triangles`:
/// - For cooked UE 5.8.3 pages carrying `FFixupChunk` (`GroupFixup` / `PartFixup` / `ParentFixup`),
///   starts from the root cut (`0..NumRootPages`) and installs streaming pages & cluster groups
///   coarse-to-fine (highest parent error first), fetching ONLY the minimal pages needed to fill
///   `max_triangles` instead of decompressing every leaf page of a 2M-tri asset!
/// - For synthetic or legacy pages without `FFixupChunk` tables, uses `HierarchyNodes` + leaf
///   flags + `lod_error` tiers while still honoring `max_triangles` without parent/child overlap.
/// - Resolves UE 5.8.3 cross-page vertex refs (`RefPageIndex > 0`) via `PageDependencies` in
///   ascending dependency order.
pub fn decode_static_mesh_nanite_budgeted<R, F>(
    reader: &R,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
    max_triangles: usize,
    load_streaming_page: F,
) -> Option<DecodedNaniteMesh>
where
    R: MemoryReader,
    F: FnMut(u32, &PageStreamingState) -> Option<Vec<u8>>,
{
    decode_static_mesh_nanite_budgeted_ex(
        reader,
        exe_base,
        static_mesh_ptr,
        target_lod_error,
        max_triangles,
        load_streaming_page,
    )
    .mesh
}

/// Diagnosed variant of [`decode_static_mesh_nanite_budgeted`]: identical geometry selection, but
/// every failure returns the exact [`NaniteFallbackReason`] (never a blind `None`) so callers can
/// record it verbatim in `fallback_reason`. The `Option` wrappers keep their historic signatures.
pub fn decode_static_mesh_nanite_budgeted_diag<R, F>(
    reader: &R,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
    max_triangles: usize,
    load_streaming_page: F,
) -> Result<DecodedNaniteMesh, NaniteFallbackReason>
where
    R: MemoryReader,
    F: FnMut(u32, &PageStreamingState) -> Option<Vec<u8>>,
{
    let outcome = decode_static_mesh_nanite_budgeted_ex(
        reader,
        exe_base,
        static_mesh_ptr,
        target_lod_error,
        max_triangles,
        load_streaming_page,
    );
    match outcome.mesh {
        Some(mesh) => Ok(mesh),
        None => Err(outcome
            .reason
            .unwrap_or(NaniteFallbackReason::ResourcesHeaderUnreadable)),
    }
}

fn decode_static_mesh_nanite_budgeted_ex<R, F>(
    reader: &R,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
    max_triangles: usize,
    load_streaming_page: F,
) -> BudgetedDecodeOutcome
where
    R: MemoryReader,
    F: FnMut(u32, &PageStreamingState) -> Option<Vec<u8>>,
{
    let fail = |reason: NaniteFallbackReason| BudgetedDecodeOutcome {
        mesh: None,
        reason: Some(reason),
    };
    let Some(meta) = read_static_mesh_nanite_header(reader, static_mesh_ptr) else {
        return fail(diagnose_static_mesh_nanite_header(reader, static_mesh_ptr));
    };
    if !meta.has_nanite_data() {
        return fail(no_nanite_data_reason(&meta));
    }
    let Some(states) = read_nanite_page_streaming_states(reader, &meta) else {
        return fail(NaniteFallbackReason::PageStreamingStatesUnreadable {
            page_streaming_states_ptr: meta.page_streaming_states_ptr,
            page_streaming_states_num: meta.page_streaming_states_num,
        });
    };
    if states.is_empty() {
        return fail(NaniteFallbackReason::PageStreamingStatesEmpty {
            page_streaming_states_num: meta.page_streaming_states_num,
        });
    }

    let root_count = meta.num_root_pages.min(states.len() as u32);
    let page_deps = read_nanite_page_dependencies(reader, &meta).unwrap_or_default();
    let page_range_lookup = read_nanite_page_range_lookup(reader, &meta).unwrap_or_default();
    let nodes = read_nanite_hierarchy_nodes(reader, &meta).unwrap_or_default();
    let root_offsets = read_nanite_hierarchy_root_offsets(reader, &meta).unwrap_or_default();

    let mut parsed_pages: BTreeMap<u32, ParsedNanitePage> = BTreeMap::new();
    let mut root_pages_parsed = 0usize;
    let mut first_failure: Option<NaniteFallbackReason> = None;

    // 1. Load CPU-resident RootData pages (0..NumRootPages), remembering the FIRST exact failure
    //    so an all-pages-failed outcome can report it instead of a generic string (Stage 3B.3).
    for root_idx in 0..root_count {
        let Some(page_bytes) = read_nanite_root_page_bytes(reader, &meta, &states, root_idx) else {
            if first_failure.is_none() {
                first_failure = Some(diagnose_root_page_bytes(&meta, &states, root_idx));
            }
            continue;
        };
        match parse_nanite_page_headers(page_bytes, meta.position_precision, meta.normal_precision) {
            Ok(parsed) => {
                parsed_pages.insert(root_idx, parsed);
                root_pages_parsed += 1;
            }
            Err(e) => {
                if first_failure.is_none() {
                    first_failure = Some(NaniteFallbackReason::PageHeaderParseFailed {
                        page_index: root_idx,
                        source: e,
                    });
                }
            }
        }
    }

    // Prepare opportunistic CPU-staged pending pages (zero disk I/O).
    let mut staged_pages =
        if exe_base != 0 && meta.is_registered_in_streaming_manager() && (states.len() as u32) > root_count {
            read_streaming_manager_staged_pages(reader, exe_base, &meta, &states)
        } else {
            BTreeMap::new()
        };

    let mut load_streaming_page = load_streaming_page;
    let mut first_stream_failure: Option<NaniteFallbackReason> = None;
    let mut fetch_stream_page = |page_idx: u32| -> Option<ParsedNanitePage> {
        let state = states.get(page_idx as usize)?;
        let raw = match read_nanite_streamable_page_bytes(reader, &meta, &states, page_idx)
            .or_else(|| staged_pages.remove(&page_idx))
            .or_else(|| load_streaming_page(page_idx, state))
        {
            Some(raw) => raw,
            None => {
                if first_stream_failure.is_none() {
                    first_stream_failure = Some(diagnose_streamable_page_bytes(&meta, &states, page_idx));
                }
                return None;
            }
        };
        match parse_nanite_page_headers(raw, meta.position_precision, meta.normal_precision) {
            Ok(parsed) => Some(parsed),
            Err(e) => {
                if first_stream_failure.is_none() {
                    first_stream_failure = Some(NaniteFallbackReason::PageHeaderParseFailed {
                        page_index: page_idx,
                        source: e,
                    });
                }
                None
            }
        }
    };

    // Determine whether root pages already carry real UE 5.8.3 FFixupChunk hierarchy tables
    // and whether root alone already fills `max_triangles` (avoiding unnecessary streaming I/O).
    let mut has_real_fixups = parsed_pages
        .values()
        .any(|p| p.fixup.as_ref().is_some_and(ParsedFixupChunk::has_hierarchy_fixups));

    let total_pages = states.len() as u32;
    let has_streaming_states = total_pages > root_count;
    let effective_budget = max_triangles.max(1);

    let root_seed = if root_pages_parsed > 0 {
        Some(seed_root_fixup_cut(
            &parsed_pages,
            root_count,
            target_lod_error,
            effective_budget,
        ))
    } else {
        None
    };
    let root_already_full = root_seed.as_ref().is_some_and(|(_, tris)| *tris >= effective_budget);

    // If root pages had no fixups (or RootData was evicted) AND we still have triangle headroom,
    // probe the first streaming page to detect whether streaming pages carry real FFixupChunk
    // parent/part tables.
    if !has_real_fixups && has_streaming_states && !root_already_full {
        if let Some(first_sp) = fetch_stream_page(root_count) {
            if first_sp
                .fixup
                .as_ref()
                .is_some_and(ParsedFixupChunk::has_hierarchy_fixups)
            {
                has_real_fixups = true;
            }
            parsed_pages.insert(root_count, first_sp);
        }
    }

    if parsed_pages.is_empty() {
        return fail(NaniteFallbackReason::NoPagesParsed {
            root_pages_attempted: root_count,
            streamable_pages_attempted: total_pages.saturating_sub(root_count),
            first_error: Box::new(
                first_failure
                    .or(first_stream_failure)
                    .unwrap_or_else(|| no_resident_pages_reason(&meta)),
            ),
        });
    }

    let selected_keys: Vec<(u32, usize)> = if root_already_full {
        root_seed.unwrap().0.into_iter().collect()
    } else if has_real_fixups && root_pages_parsed > 0 {
        // Exact UE 5.8.3 FFixupChunk progressive coarse-to-fine streaming cut!
        let (mut active_clusters, mut active_tris) = root_seed.unwrap();
        let mut installed_groups: BTreeSet<(u32, usize)> = BTreeSet::new();

        // Apply any groups from streaming page(s) already probed above (e.g. `root_count`).
        if active_tris < effective_budget && parsed_pages.keys().any(|&p| p >= root_count) {
            apply_ready_fixup_groups(
                &parsed_pages,
                &page_range_lookup,
                root_count,
                target_lod_error,
                effective_budget,
                &mut installed_groups,
                &mut active_clusters,
                &mut active_tris,
            );
        }

        // Stream additional pages in coarse-to-fine topological order ONLY while headroom remains!
        let mut consecutive_no_progress = 0usize;
        for page_idx in root_count..total_pages {
            if active_tris >= effective_budget || consecutive_no_progress >= 3 {
                break;
            }
            if !parsed_pages.contains_key(&page_idx) {
                // Skip if a required dependency page was skipped/unavailable.
                let deps = page_dependency_indices(&states, &page_deps, page_idx);
                if deps.iter().any(|d| *d < page_idx && !parsed_pages.contains_key(d)) {
                    consecutive_no_progress += 1;
                    continue;
                }
                let Some(parsed) = fetch_stream_page(page_idx) else {
                    consecutive_no_progress += 1;
                    continue;
                };
                parsed_pages.insert(page_idx, parsed);
            } else if page_idx == root_count {
                // Already processed above.
                continue;
            }

            let installed_now = apply_ready_fixup_groups(
                &parsed_pages,
                &page_range_lookup,
                root_count,
                target_lod_error,
                effective_budget,
                &mut installed_groups,
                &mut active_clusters,
                &mut active_tris,
            );
            if installed_now > 0 {
                consecutive_no_progress = 0;
            } else {
                consecutive_no_progress += 1;
            }
        }

        // Stage 3H.3 rescue: fixup tables yielded zero covering triangles (e.g. every group
        // parenting on the voxel root was invalid for a reason other than the seeded
        // placeholders above). Never emit the old `zero_output_tris` outcome while loaded
        // pages hold real triangle clusters — fall back to the multipage leaf selection
        // (tier-clamped to the budget) over the pages already parsed.
        if active_tris == 0 {
            let rescue = select_multipage_cluster_keys(
                &parsed_pages,
                &nodes,
                &root_offsets,
                meta.num_root_pages,
                states.len(),
                meta.root_page_index,
                target_lod_error,
            );
            let rescue_tri: Vec<(u32, usize)> = rescue
                .into_iter()
                .filter(|&(p, c)| cluster_tri_count(&parsed_pages, p, c) > 0)
                .collect();
            if !rescue_tri.is_empty() {
                let chosen =
                    if max_triangles < usize::MAX && keys_tri_count(&parsed_pages, &rescue_tri) > effective_budget {
                        let tiered = select_best_error_tier_within_budget(
                            &parsed_pages,
                            &rescue_tri,
                            target_lod_error,
                            effective_budget,
                        );
                        if tiered.is_empty() {
                            rescue_tri
                        } else {
                            tiered
                        }
                    } else {
                        rescue_tri
                    };
                active_clusters.clear();
                active_clusters.extend(chosen);
            }
        }

        active_clusters.into_iter().collect()
    } else {
        // Non-fixup / synthetic / evicted-root fallback path: load streaming pages up to a safe
        // triangle cap, then select a non-overlapping cut respecting `effective_budget`.
        let mut loaded_stream_tris: usize = parsed_pages
            .iter()
            .filter(|(&p, _)| p >= root_count)
            .map(|(_, pg)| pg.packed_clusters.iter().map(|h| h.num_tris as usize).sum::<usize>())
            .sum();
        let stream_probe_cap = effective_budget.saturating_mul(2).max(4_096);
        for page_idx in root_count..total_pages {
            if parsed_pages.contains_key(&page_idx) {
                continue;
            }
            if max_triangles < usize::MAX && loaded_stream_tris >= stream_probe_cap {
                break;
            }
            if let Some(parsed) = fetch_stream_page(page_idx) {
                loaded_stream_tris = loaded_stream_tris.saturating_add(
                    parsed
                        .packed_clusters
                        .iter()
                        .map(|h| h.num_tris as usize)
                        .sum::<usize>(),
                );
                parsed_pages.insert(page_idx, parsed);
            }
        }

        let mut keys = select_multipage_cluster_keys(
            &parsed_pages,
            &nodes,
            &root_offsets,
            meta.num_root_pages,
            states.len(),
            meta.root_page_index,
            target_lod_error,
        );

        // Enforce strict per-mesh triangle cap without introducing holes or parent+child overlap:
        // climb coarser LOD error tiers, then fall back to root-only leaves if streaming leaves overflow.
        if max_triangles < usize::MAX && keys_tri_count(&parsed_pages, &keys) > effective_budget {
            let all_keys: Vec<(u32, usize)> = parsed_pages
                .iter()
                .flat_map(|(&p, pg)| (0..pg.packed_clusters.len()).map(move |c| (p, c)))
                .collect();
            let tiered =
                select_best_error_tier_within_budget(&parsed_pages, &all_keys, target_lod_error, effective_budget);
            if keys_tri_count(&parsed_pages, &tiered) <= effective_budget {
                keys = tiered;
            } else if root_pages_parsed > 0 {
                let (root_set, root_tris) =
                    seed_root_fixup_cut(&parsed_pages, root_count, target_lod_error, effective_budget);
                if root_tris > 0 && root_tris < keys_tri_count(&parsed_pages, &keys) {
                    keys = root_set.into_iter().collect();
                }
            }
        }
        keys
    };

    if selected_keys.is_empty() {
        return fail(NaniteFallbackReason::NoClustersSelected {
            parsed_pages: parsed_pages.len(),
        });
    }

    let total_source_clusters: usize = parsed_pages.values().map(|p| p.packed_clusters.len()).sum();
    // Provenance recount below: only streaming pages that yield at least one successfully
    // decoded + selected cluster are counted, so `streamable_pages_decoded` never overclaims
    // leaf pages whose clusters all failed to decode (the old selected-keys count did).

    // Pre-decode any UE 5.8.3 pages (transitively including all `PageDependencies` parent pages
    // in ascending `page_idx` order so cross-page `RefPageIndex > 0` vertex refs resolve cleanly).
    let mut ue58_needed_pages: BTreeSet<u32> = BTreeSet::new();
    let mut dep_queue: Vec<u32> = Vec::new();
    for &(page_idx, _) in &selected_keys {
        if parsed_pages
            .get(&page_idx)
            .is_some_and(|p| matches!(p.format, ParsedPageFormat::Ue58 { .. }))
            && ue58_needed_pages.insert(page_idx)
        {
            dep_queue.push(page_idx);
        }
    }
    while let Some(cur_page) = dep_queue.pop() {
        for dep_page in page_dependency_indices(&states, &page_deps, cur_page) {
            if parsed_pages
                .get(&dep_page)
                .is_some_and(|p| matches!(p.format, ParsedPageFormat::Ue58 { .. }))
                && ue58_needed_pages.insert(dep_page)
            {
                dep_queue.push(dep_page);
            }
        }
    }

    let mut ue58_decoded_pages: BTreeMap<u32, Vec<Option<DecodedNaniteCluster>>> = BTreeMap::new();
    for page_idx in ue58_needed_pages {
        let Some(page) = parsed_pages.get(&page_idx) else {
            continue;
        };
        let ParsedPageFormat::Ue58 {
            page_hdr,
            disk_headers,
            extras,
        } = &page.format
        else {
            continue;
        };
        let disk = &page.raw_bytes[page.disk_offset..];
        let st_opt = states.get(page_idx as usize);
        let resolver = |ref_page_1based: u32, ref_cl: usize, ref_v: usize| {
            let st = st_opt?;
            let dep_slot = (st.dependencies_start as usize).checked_add((ref_page_1based as usize).checked_sub(1)?)?;
            let raw_dep = *page_deps.get(dep_slot)?;
            let dep_page = if (st.flags & offsets::NANITE_PAGE_FLAG_RELATIVE_ENCODING) != 0 {
                page_idx.wrapping_sub(u32::from(raw_dep))
            } else {
                u32::from(raw_dep)
            };
            let parent_clusters = ue58_decoded_pages.get(&dep_page)?;
            let src_cl = parent_clusters.get(ref_cl)?.as_ref()?;
            if ref_v >= src_cl.positions.len() {
                return None;
            }
            Some((
                src_cl.positions[ref_v],
                src_cl.normals[ref_v],
                src_cl.tangents[ref_v],
                src_cl.uv0[ref_v],
                src_cl.uv1.as_ref().and_then(|u| u.get(ref_v).copied()),
            ))
        };
        let decoded_page = decode_ue58_page_all_clusters(
            disk,
            page_hdr,
            disk_headers,
            &page.packed_clusters,
            extras,
            Some(&resolver),
        );
        ue58_decoded_pages.insert(page_idx, decoded_page);
    }

    let mut all_clusters = Vec::with_capacity(selected_keys.len());
    let mut first_cluster_error: Option<String> = None;
    let mut decoded_streamable_pages: BTreeSet<u32> = BTreeSet::new();
    for &(page_idx, cluster_idx) in &selected_keys {
        let Some(page) = parsed_pages.get(&page_idx) else {
            continue;
        };
        match &page.format {
            ParsedPageFormat::Ue58 { .. } => {
                if let Some(cl) = ue58_decoded_pages
                    .get(&page_idx)
                    .and_then(|v| v.get(cluster_idx))
                    .and_then(|o| o.as_ref())
                {
                    all_clusters.push(cl.clone());
                    if page_idx >= root_count {
                        decoded_streamable_pages.insert(page_idx);
                    }
                } else if first_cluster_error.is_none() {
                    first_cluster_error = Some(format!(
                        "invalid_page_header:page={page_idx} cluster={cluster_idx} decode returned None (geometry/strip bounds or vertex-ref bitmask mismatch)"
                    ));
                }
            }
            ParsedPageFormat::Legacy { page_hdr, disk_headers } => {
                let disk = &page.raw_bytes[page.disk_offset..];
                match decode_single_cluster(
                    cluster_idx,
                    disk,
                    page_hdr,
                    &disk_headers[cluster_idx],
                    &page.packed_clusters[cluster_idx],
                ) {
                    Ok(cluster) => {
                        all_clusters.push(cluster);
                        if page_idx >= root_count {
                            decoded_streamable_pages.insert(page_idx);
                        }
                    }
                    Err(e) => {
                        if first_cluster_error.is_none() {
                            first_cluster_error =
                                Some(format!("cluster_decode_err:page={page_idx} cluster={cluster_idx}: {e}"));
                        }
                    }
                }
            }
        }
    }
    if all_clusters.is_empty() {
        return fail(NaniteFallbackReason::AllClustersFailedDecode {
            selected_clusters: selected_keys.len(),
            first_error: first_cluster_error
                .unwrap_or_else(|| "cluster_decode_err:no selected cluster was attempted".to_string()),
        });
    }
    let mut mesh = merge_clusters_to_mesh(&all_clusters);
    mesh.source_cluster_count = total_source_clusters;
    mesh.selected_cluster_count = all_clusters.len();
    mesh.root_pages_decoded = root_pages_parsed;
    mesh.streamable_pages_decoded = decoded_streamable_pages.len();
    if mesh.positions.is_empty() || mesh.indices.is_empty() {
        fail(NaniteFallbackReason::ZeroOutputTriangles {
            decoded_clusters: all_clusters.len(),
        })
    } else {
        BudgetedDecodeOutcome {
            mesh: Some(mesh),
            reason: None,
        }
    }
}

/// End-to-end live-memory Nanite decoder reading BOTH CPU-resident `RootData` pages
/// (`0..NumRootPages`) AND any CPU-resident leaf pages from `StreamablePages` (`FByteBulkData` at
/// `+0x10`, direct or `FOwnedBulkDataPtr`) or `Nanite::GStreamingManager::PendingPages`
/// (`exe_base + 0x0DAB3490 + 0x5B0`), using `HierarchyNodes` and leaf flags to select the finest
/// available LOD cut without double-drawing parent + child clusters.
pub fn decode_static_mesh_nanite_ex(
    reader: &impl MemoryReader,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
) -> Option<DecodedNaniteMesh> {
    decode_static_mesh_nanite_ex_diag(reader, exe_base, static_mesh_ptr, target_lod_error).ok()
}

/// Diagnosed variant of [`decode_static_mesh_nanite_ex`]. Stage 3B.3 fix: the old resident gate
/// (`has_resident_root_data || has_resident_streamable_pages`) returned `None` before the core
/// ever consulted `GStreamingManager::PendingPages` staged buffers, so registered meshes whose
/// CPU `RootData`/`StreamablePages` were released after GPU upload fell straight to
/// `Lod0Fallback` even when staged leaf pages were sitting in memory. The core's
/// `fetch_stream_page` already tries resident -> staged -> loader in order, so the gate is now
/// purely diagnostic: it is only consulted to report `NoResidentPages` when the core (which had
/// staged/loader fallbacks) still produced nothing.
pub fn decode_static_mesh_nanite_ex_diag(
    reader: &impl MemoryReader,
    exe_base: u64,
    static_mesh_ptr: u64,
    target_lod_error: f32,
) -> Result<DecodedNaniteMesh, NaniteFallbackReason> {
    let meta = read_static_mesh_nanite_header(reader, static_mesh_ptr)
        .ok_or_else(|| diagnose_static_mesh_nanite_header(reader, static_mesh_ptr))?;
    if !meta.has_nanite_data() {
        return Err(no_nanite_data_reason(&meta));
    }
    let resident_reason = (!meta.has_resident_root_data() && !meta.has_resident_streamable_pages())
        .then(|| meta.diagnose_missing_data())
        .flatten();
    match decode_static_mesh_nanite_budgeted_diag(
        reader,
        exe_base,
        static_mesh_ptr,
        target_lod_error,
        usize::MAX,
        |_, _| None,
    ) {
        Ok(mesh) => Ok(mesh),
        Err(reason) => Err(resident_reason.unwrap_or(reason)),
    }
}

/// End-to-end live-memory convenience entry point for `ark-renderer-host/src/live/cache_mesh.rs`.
///
/// Inspects `UStaticMesh` -> `RenderData` (`+0xF0`) -> `NaniteResourcesPtr` (`+0x40`).
/// Decodes resident `RootData` and `StreamablePages` at `target_lod_error`.
/// Returns `None` cleanly for classic non-Nanite static meshes or if decoding fails closed.
pub fn decode_static_mesh_nanite(
    reader: &impl MemoryReader,
    static_mesh_ptr: u64,
    target_lod_error: f32,
) -> Option<DecodedNaniteMesh> {
    decode_static_mesh_nanite_ex(reader, 0, static_mesh_ptr, target_lod_error)
}

/// Diagnosed variant of [`decode_static_mesh_nanite`] (see [`decode_static_mesh_nanite_ex_diag`]).
pub fn decode_static_mesh_nanite_diag(
    reader: &impl MemoryReader,
    static_mesh_ptr: u64,
    target_lod_error: f32,
) -> Result<DecodedNaniteMesh, NaniteFallbackReason> {
    decode_static_mesh_nanite_ex_diag(reader, 0, static_mesh_ptr, target_lod_error)
}

// ===========================================================================
// Offline unit tests & binary-anchor verification
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SliceMemory, ARK_CLIENT_98_15, DEFAULT_STEAM_CLIENT_EXE};

    /// Simple LSB-first bit writer for synthetic round-trip Nanite page tests.
    struct BitWriter {
        bytes: Vec<u8>,
        bit_pos: usize,
    }

    impl BitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                bit_pos: 0,
            }
        }

        fn write_bits(&mut self, val: u32, count: u32) {
            for b in 0..count {
                let byte_idx = self.bit_pos >> 3;
                let bit_idx = self.bit_pos & 7;
                if byte_idx >= self.bytes.len() {
                    self.bytes.push(0);
                }
                if ((val >> b) & 1) != 0 {
                    self.bytes[byte_idx] |= 1u8 << bit_idx;
                }
                self.bit_pos += 1;
            }
        }

        fn write_bit(&mut self, val: bool) {
            self.write_bits(u32::from(val), 1);
        }

        fn write_zigzag(&mut self, val: i32, count: u32) {
            self.write_bits(zigzag_encode(val), count);
        }

        fn finish_aligned4(mut self) -> Vec<u8> {
            while self.bytes.len() % 4 != 0 {
                self.bytes.push(0);
            }
            self.bytes
        }
    }

    /// Encodes a unit normal into UE5 octahedral `(oct_x, oct_y)` at `bits` precision.
    fn encode_octahedral_normal(n: [f32; 3], bits: u32) -> (u32, u32) {
        let l1 = n[0].abs() + n[1].abs() + n[2].abs();
        let mut u = n[0] / l1;
        let mut v = n[1] / l1;
        if n[2] < 0.0 {
            let old_u = u;
            let old_v = v;
            u = (1.0 - old_v.abs()) * if old_u >= 0.0 { 1.0 } else { -1.0 };
            v = (1.0 - old_u.abs()) * if old_v >= 0.0 { 1.0 } else { -1.0 };
        }
        let max_val = ((1u32 << bits) - 1) as f32;
        let qx = (((u * 0.5 + 0.5).clamp(0.0, 1.0)) * max_val).round() as u32;
        let qy = (((v * 0.5 + 0.5).clamp(0.0, 1.0)) * max_val).round() as u32;
        (qx, qy)
    }

    /// Convert f32 to IEEE 754 binary16 (round-to-nearest-even for normal positive test values).
    fn f32_to_f16(v: f32) -> u16 {
        let bits = v.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xFF) as i32;
        let mant = bits & 0x007F_FFFF;
        if exp == 0 {
            return sign;
        }
        let new_exp = exp - 127 + 15;
        if new_exp <= 0 {
            return sign;
        }
        if new_exp >= 31 {
            return sign | 0x7C00;
        }
        sign | ((new_exp as u16) << 10) | ((mant >> 13) as u16)
    }

    struct SynthClusterSpec {
        pos_start: [i32; 3],
        pos_bits: [u32; 3],
        pos_precision: i32,
        q_positions: Vec<[u32; 3]>,
        normals: Vec<[f32; 3]>,
        normal_bits: u32,
        tangent_angles: Option<Vec<(u32, bool)>>,
        tangent_bits: u32,
        uv0_range: UvRange,
        q_uv0: Vec<[u32; 2]>,
        uv1_range: Option<UvRange>,
        q_uv1: Option<Vec<[u32; 2]>>,
        triangles: Vec<[u32; 3]>,
        use_strip: bool,
        bits_per_index: u32,
        lod_error: f32,
        edge_length: f32,
        flags: u32,
        material_encoding: u32,
        material_table_entries: Vec<u32>,
        /// Extra UV channels beyond UV0/UV1 (foliage wind-pivot UV2, lightmap/VT auxiliaries).
        extra_uv_channels: Vec<(UvRange, Vec<[u32; 2]>)>,
    }

    /// Builds a valid UE 5.8.3 binary Nanite page (with optional leading `FFixupChunk`)
    /// matching our verified `FFixupChunk` + `FPageDiskHeader` + `FClusterDiskHeader[]` + SOA `FPackedCluster[]` layout.
    fn build_synthetic_nanite_page(with_fixup: bool, specs: &[SynthClusterSpec]) -> Vec<u8> {
        let num_clusters = specs.len();
        let num_tex_coords = specs
            .iter()
            .map(|s| 1 + u32::from(s.uv1_range.is_some()) + s.extra_uv_channels.len() as u32)
            .max()
            .unwrap_or(1);

        let mut disk = Vec::new();
        // Reserve FPageDiskHeader (28B) + FClusterDiskHeader[] (44B * N) + FPackedCluster SOA (64B * N)
        let cluster_hdrs_off = offsets::FPAGE_DISK_HEADER_SIZE;
        let raw_float4_off = cluster_hdrs_off + num_clusters * offsets::FCLUSTER_DISK_HEADER_SIZE;
        let decode_info_off = raw_float4_off + num_clusters * offsets::FPACKED_CLUSTER_SIZE;
        let decode_info_len = num_clusters * (num_tex_coords as usize) * offsets::FUV_RANGE_SIZE;
        let strip_bitmask_off = decode_info_off + decode_info_len;
        let strip_bitmask_len = num_clusters * 16;
        let streams_start = strip_bitmask_off + strip_bitmask_len;

        disk.resize(streams_start, 0u8);

        // Write DecodeInfo (FUVRange entries)
        for (c, s) in specs.iter().enumerate() {
            let mut write_uv_range = |tc: usize, r: &UvRange| {
                let off = decode_info_off + (c * (num_tex_coords as usize) + tc) * offsets::FUV_RANGE_SIZE;
                disk[off..off + 4].copy_from_slice(&r.min[0].to_le_bytes());
                disk[off + 4..off + 8].copy_from_slice(&r.min[1].to_le_bytes());
                disk[off + 8..off + 12].copy_from_slice(&r.gap_start[0].to_le_bytes());
                disk[off + 12..off + 16].copy_from_slice(&r.gap_start[1].to_le_bytes());
                disk[off + 16..off + 20].copy_from_slice(&r.gap_length[0].to_le_bytes());
                disk[off + 20..off + 24].copy_from_slice(&r.gap_length[1].to_le_bytes());
                disk[off + 24..off + 28].copy_from_slice(&r.precision.to_le_bytes());
                let packed_bits = u32::from(r.num_bits[0]) | (u32::from(r.num_bits[1]) << 8);
                disk[off + 28..off + 32].copy_from_slice(&packed_bits.to_le_bytes());
            };
            write_uv_range(0, &s.uv0_range);
            if let Some(ref r1) = s.uv1_range {
                write_uv_range(1, r1);
            }
            for (ei, (er, _)) in s.extra_uv_channels.iter().enumerate() {
                write_uv_range(2 + ei, er);
            }
        }

        // Write cluster streams & patch ClusterDiskHeader + SOA FPackedCluster
        for (c, s) in specs.iter().enumerate() {
            // 1. Position stream
            let pos_off = disk.len() as u32;
            let mut pw = BitWriter::new();
            for q in &s.q_positions {
                pw.write_bits(q[0], s.pos_bits[0]);
                pw.write_bits(q[1], s.pos_bits[1]);
                pw.write_bits(q[2], s.pos_bits[2]);
            }
            disk.extend_from_slice(&pw.finish_aligned4());

            // 2. Index stream (+ strip bitmask if strip-encoded)
            let idx_off = disk.len() as u32;
            let mut iw = BitWriter::new();
            if s.use_strip {
                let mut sw = BitWriter::new();
                let mut prev = [0u32; 3];
                for (ti, tri) in s.triangles.iter().enumerate() {
                    if ti > 0 && tri[0] == prev[1] && tri[1] == prev[2] {
                        // Strip continuation (is_start=0, is_left=0, is_prev=1)
                        sw.write_bit(false);
                        sw.write_bit(false);
                        sw.write_bit(true);
                        iw.write_zigzag(tri[2] as i32 - tri[1] as i32, s.bits_per_index);
                    } else if ti > 0 && tri[0] == prev[0] && tri[1] == prev[2] {
                        // Strip left continuation (is_start=0, is_left=1, is_prev=0)
                        sw.write_bit(false);
                        sw.write_bit(true);
                        sw.write_bit(false);
                        iw.write_zigzag(tri[2] as i32 - tri[1] as i32, s.bits_per_index);
                    } else {
                        // Start triangle
                        sw.write_bit(true);
                        sw.write_bit(false);
                        sw.write_bit(false);
                        iw.write_bits(tri[0], s.bits_per_index);
                        iw.write_zigzag(tri[1] as i32 - tri[0] as i32, s.bits_per_index);
                        iw.write_zigzag(tri[2] as i32 - tri[0] as i32, s.bits_per_index);
                    }
                    prev = *tri;
                }
                let sbytes = sw.finish_aligned4();
                let soff = strip_bitmask_off + c * 16;
                disk[soff..soff + sbytes.len().min(16)].copy_from_slice(&sbytes[..sbytes.len().min(16)]);
            } else {
                for tri in &s.triangles {
                    iw.write_bits(tri[0], s.bits_per_index);
                    iw.write_zigzag(tri[1] as i32 - tri[0] as i32, s.bits_per_index);
                    iw.write_zigzag(tri[2] as i32 - tri[0] as i32, s.bits_per_index);
                }
            }
            disk.extend_from_slice(&iw.finish_aligned4());

            // 3. Attribute stream (octahedral normal + optional tangent + UV0 + optional UV1)
            let attr_off = disk.len() as u32;
            let mut aw = BitWriter::new();
            for vi in 0..s.q_positions.len() {
                if s.normal_bits > 0 {
                    let (ox, oy) = encode_octahedral_normal(s.normals[vi], s.normal_bits);
                    aw.write_bits(ox, s.normal_bits);
                    aw.write_bits(oy, s.normal_bits);
                }
                if let Some(ref tangs) = s.tangent_angles {
                    let (ang_q, neg) = tangs[vi];
                    aw.write_bit(neg);
                    aw.write_bits(ang_q, s.tangent_bits);
                }
                let q0 = s.q_uv0[vi];
                aw.write_bits(q0[0], u32::from(s.uv0_range.num_bits[0]));
                aw.write_bits(q0[1], u32::from(s.uv0_range.num_bits[1]));
                if let (Some(ref r1), Some(ref q1s)) = (&s.uv1_range, &s.q_uv1) {
                    let q1 = q1s[vi];
                    aw.write_bits(q1[0], u32::from(r1.num_bits[0]));
                    aw.write_bits(q1[1], u32::from(r1.num_bits[1]));
                }
                for (er, eqs) in &s.extra_uv_channels {
                    let q = eqs[vi];
                    aw.write_bits(q[0], u32::from(er.num_bits[0]));
                    aw.write_bits(q[1], u32::from(er.num_bits[1]));
                }
            }
            disk.extend_from_slice(&aw.finish_aligned4());

            // 4. Optional slow-path material table
            let mat_enc = if !s.material_table_entries.is_empty() {
                while disk.len() % 4 != 0 {
                    disk.push(0);
                }
                let dword_off = (disk.len() / 4) as u32;
                for &entry in &s.material_table_entries {
                    disk.extend_from_slice(&entry.to_le_bytes());
                }
                let len_m1 = (s.material_table_entries.len() as u32 - 1) & 0x3F;
                offsets::NANITE_MATERIAL_TABLE_SENTINEL | (len_m1 << 19) | (dword_off & 0x7FFFF)
            } else {
                s.material_encoding
            };

            // Write FClusterDiskHeader
            let ch_off = cluster_hdrs_off + c * offsets::FCLUSTER_DISK_HEADER_SIZE;
            disk[ch_off..ch_off + 4].copy_from_slice(&idx_off.to_le_bytes());
            disk[ch_off + 0x18..ch_off + 0x1C].copy_from_slice(&pos_off.to_le_bytes());
            disk[ch_off + 0x1C..ch_off + 0x20].copy_from_slice(&attr_off.to_le_bytes());

            // Write SOA FPackedCluster (4 stripes)
            let bits_idx_field = if s.bits_per_index >= 8 { 0 } else { s.bits_per_index - 1 };
            let pos_prec_field = (s.pos_precision - offsets::NANITE_MIN_POSITION_PRECISION + 1) as u32;
            let w7 = (bits_idx_field & 0x7)
                | ((pos_prec_field & 0x3F) << 3)
                | ((s.pos_bits[0] & 0x1F) << 9)
                | ((s.pos_bits[1] & 0x1F) << 14)
                | ((s.pos_bits[2] & 0x1F) << 19)
                | ((s.normal_precision_bits() & 0xF) << 24)
                | ((s.tangent_bits & 0xF) << 28);
            let w12 = u32::from(f32_to_f16(s.lod_error)) | (u32::from(f32_to_f16(s.edge_length)) << 16);
            let uv_count = 1 + u32::from(s.uv1_range.is_some()) + s.extra_uv_channels.len() as u32;
            let w13 = (s.flags & 0xFFFF)
                | (u32::from(s.use_strip) << 16)
                | (u32::from(s.tangent_angles.is_some()) << 17)
                | ((uv_count & 0x7) << 18);

            let words: [u32; 16] = [
                s.q_positions.len() as u32,
                s.triangles.len() as u32,
                0,
                (c as u32) << 16,
                s.pos_start[0] as u32,
                s.pos_start[1] as u32,
                s.pos_start[2] as u32,
                w7,
                0.0f32.to_bits(),
                0.0f32.to_bits(),
                0.0f32.to_bits(),
                100.0f32.to_bits(),
                w12,
                w13,
                0,
                mat_enc,
            ];
            for stripe in 0..4 {
                let base = raw_float4_off + (stripe * num_clusters + c) * 16;
                for lane in 0..4 {
                    disk[base + lane * 4..base + lane * 4 + 4].copy_from_slice(&words[stripe * 4 + lane].to_le_bytes());
                }
            }
        }

        // Write FPageDiskHeader
        disk[0x00..0x04].copy_from_slice(&(num_clusters as u32).to_le_bytes());
        disk[0x04..0x08].copy_from_slice(&((num_clusters * 4) as u32).to_le_bytes());
        disk[0x08..0x0C].copy_from_slice(&num_tex_coords.to_le_bytes());
        disk[0x0C..0x10].copy_from_slice(&0u32.to_le_bytes());
        disk[0x10..0x14].copy_from_slice(&(decode_info_off as u32).to_le_bytes());
        disk[0x14..0x18].copy_from_slice(&(strip_bitmask_off as u32).to_le_bytes());
        disk[0x18..0x1C].copy_from_slice(&(streams_start as u32).to_le_bytes());

        if !with_fixup {
            return disk;
        }

        // Prepend verified 24-byte FFixupChunk header + 1 group fixup (16B) + 1 part fixup (12B)
        // Total fixup size = 24 + 16 + 12 = 52 bytes.
        let mut out = vec![0u8; 52];
        out[0x00..0x02].copy_from_slice(&offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
        out[0x02..0x04].copy_from_slice(&1u16.to_le_bytes()); // num_group_fixups
        out[0x04..0x06].copy_from_slice(&1u16.to_le_bytes()); // num_part_fixups
        out[0x06..0x08].copy_from_slice(&(num_clusters as u16).to_le_bytes());
        out.extend_from_slice(&disk);
        out
    }

    impl SynthClusterSpec {
        fn normal_precision_bits(&self) -> u32 {
            self.normal_bits
        }
    }

    #[test]
    fn bit_reader_cross_word_and_zigzag() {
        let mut w = BitWriter::new();
        let vals: &[(u32, u32)] = &[
            (0b101, 3),
            (0x1F_ABCD, 21),
            (0xDEAD_BEEF, 32),
            (0b1, 1),
            (0x7FF, 11),
            (0x1234_5678, 32),
        ];
        for &(v, bits) in vals {
            w.write_bits(v, bits);
        }
        let zig_vals = [0i32, -1, 1, -2, 2, -127, 127, -64, 63];
        for &z in &zig_vals {
            w.write_zigzag(z, 9);
        }
        let buf = w.finish_aligned4();

        let mut r = BitReader::new(&buf);
        for &(expected, bits) in vals {
            assert_eq!(r.read_bits(bits).unwrap(), expected);
        }
        for &expected in &zig_vals {
            assert_eq!(r.read_zigzag(9).unwrap(), expected);
        }
        assert_eq!(r.read_bits(0).unwrap(), 0);
        assert!(matches!(r.read_bits(33), Err(NaniteDecodeError::InvalidBitWidth(33))));
        // Seeking past end fails closed.
        let mut eof_r = BitReader::new(&[0xAA]);
        assert_eq!(eof_r.read_bits(8).unwrap(), 0xAA);
        assert!(matches!(
            eof_r.read_bits(1),
            Err(NaniteDecodeError::BitStreamEof { .. })
        ));
    }

    #[test]
    fn fixup_chunk_size_formula_matches_ue583_disasm() {
        let mut raw = vec![0u8; 256];
        raw[0x00..0x02].copy_from_slice(&offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
        raw[0x02..0x04].copy_from_slice(&3u16.to_le_bytes()); // 3 * 16 = 48
        raw[0x04..0x06].copy_from_slice(&2u16.to_le_bytes()); // 2 * 12 = 24
        raw[0x06..0x08].copy_from_slice(&12u16.to_le_bytes()); // NumClusters = 12
        raw[0x08..0x0A].copy_from_slice(&4u16.to_le_bytes()); // 4 * 2 = 8
        raw[0x0C..0x10].copy_from_slice(&5u32.to_le_bytes()); // 5 * 10 = 50
        raw[0x10..0x14].copy_from_slice(&6u32.to_le_bytes()); // 6 * 4 = 24
        raw[0x14..0x18].copy_from_slice(&7u32.to_le_bytes()); // 7 * 1 = 7

        let hdr = FixupChunkHeader::parse(&raw).unwrap();
        assert_eq!(hdr.num_clusters, 12);
        // 24 + 48 + 24 + 50 + 24 + 8 + 7 = 185 bytes
        assert_eq!(hdr.total_byte_size(), Some(185));

        let (parsed, tail) = strip_fixup_chunk(&raw).unwrap();
        assert_eq!(parsed.unwrap().num_clusters, 12);
        assert_eq!(tail.len(), 256 - 185);

        // Corrupt magic rejected fail-closed.
        raw[0] = 0x00;
        assert!(matches!(
            FixupChunkHeader::parse(&raw),
            Err(NaniteDecodeError::InvalidFixupMagic { .. })
        ));
    }

    #[test]
    fn reads_verified_nanite_resources_and_detects_non_nanite_mesh() {
        const BASE: u64 = 0x10_0000;
        const MESH: u64 = BASE;
        const RENDER_DATA: u64 = BASE + 0x200;
        const NANITE_RES: u64 = BASE + 0x400;
        const ROOT_DATA: u64 = BASE + 0x800;
        const PAGE_STATES: u64 = BASE + 0x1000;
        const HIERARCHY: u64 = BASE + 0x1200;

        let mut mem_bytes = vec![0u8; 0x2000];
        let write_at = |buf: &mut [u8], addr: u64, data: &[u8]| {
            let off = (addr - BASE) as usize;
            buf[off..off + data.len()].copy_from_slice(data);
        };

        // Wire UStaticMesh -> RenderData (+0xF0) -> NaniteResourcesPtr (+0x40)
        write_at(
            &mut mem_bytes,
            MESH + offsets::USTATIC_MESH_RENDER_DATA,
            &RENDER_DATA.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &NANITE_RES.to_le_bytes(),
        );

        // Classic non-Nanite mesh (empty Nanite::FResources) -> has_nanite_data() == false
        let classic_mem = SliceMemory::new(BASE, &mem_bytes);
        let classic_meta = read_static_mesh_nanite_header(&classic_mem, MESH).unwrap();
        assert!(!classic_meta.has_nanite_data());
        assert!(decode_static_mesh_nanite(&classic_mem, MESH, 0.0).is_none());

        // Now populate real UE 5.8.3 Nanite::FResources fields + synthetic root page!
        let synth_page = build_synthetic_nanite_page(
            true,
            &[SynthClusterSpec {
                pos_start: [160, 320, 0],
                pos_bits: [8, 8, 8],
                pos_precision: 4, // 2^-4 = 0.0625 cm
                q_positions: vec![[0, 0, 0], [16, 0, 0], [16, 16, 0], [0, 16, 16]],
                normals: vec![
                    [0.0, 0.0, 1.0],
                    [0.0, 0.0, 1.0],
                    [0.0, 0.70710677, 0.70710677],
                    [-0.57735026, 0.57735026, 0.57735026],
                ],
                normal_bits: 9,
                tangent_angles: None,
                tangent_bits: 0,
                uv0_range: UvRange {
                    min: [0, 0],
                    gap_start: [1000, 1000],
                    gap_length: [0, 0],
                    precision: 8, // 1/256
                    num_bits: [9, 9],
                },
                q_uv0: vec![[0, 0], [256, 0], [256, 256], [0, 256]],
                uv1_range: None,
                q_uv1: None,
                triangles: vec![[0, 1, 2], [0, 2, 3]],
                use_strip: false,
                bits_per_index: 4,
                lod_error: 0.0,
                edge_length: 1.0,
                flags: offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
                material_encoding: 2, // single material slot 2
                material_table_entries: Vec::new(),
                extra_uv_channels: Vec::new(),
            }],
        );
        let page_len = synth_page.len() as u32;
        write_at(&mut mem_bytes, ROOT_DATA, &synth_page);

        // RootData TArray<u8> at +0x00
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA,
            &ROOT_DATA.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8,
            &page_len.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12,
            &page_len.to_le_bytes(),
        );

        // HierarchyNodes TArray<FPackedHierarchyNode> at +0x38 (1 node = 240B)
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_HIERARCHY_NODES,
            &HIERARCHY.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_HIERARCHY_NODES + 8,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_HIERARCHY_NODES + 12,
            &1u32.to_le_bytes(),
        );

        // Populate 1 leaf slice in HierarchyNodes[0] child 0 (page 0, cluster 0, count 1)
        write_at(
            &mut mem_bytes,
            HIERARCHY + 0x4C,
            &(u32::from(f32_to_f16(0.0)) | (u32::from(f32_to_f16(5.0)) << 16)).to_le_bytes(),
        );
        write_at(&mut mem_bytes, HIERARCHY + 0x80, &10.0f32.to_le_bytes());
        write_at(&mut mem_bytes, HIERARCHY + 0x8C, &0u32.to_le_bytes()); // page 0, cluster 0
        write_at(&mut mem_bytes, HIERARCHY + 0xC4, &((1u32 << 1) | 1).to_le_bytes()); // is_leaf=1, count=1
                                                                                      // Mark children 1..4 disabled
        for child in 1..4u64 {
            write_at(&mut mem_bytes, HIERARCHY + 0x8C + child * 16, &u32::MAX.to_le_bytes());
        }

        // PageStreamingStates TArray<FPageStreamingState> at +0x58 (1 entry = 20B)
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
            &PAGE_STATES.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
            &1u32.to_le_bytes(),
        );
        write_at(&mut mem_bytes, PAGE_STATES + 0x00, &0u32.to_le_bytes()); // bulk_offset
        write_at(&mut mem_bytes, PAGE_STATES + 0x04, &page_len.to_le_bytes()); // bulk_size
        write_at(&mut mem_bytes, PAGE_STATES + 0x08, &(page_len - 52).to_le_bytes()); // page_size
        write_at(&mut mem_bytes, PAGE_STATES + 0x10, &0u16.to_le_bytes()); // deps_num
        write_at(
            &mut mem_bytes,
            PAGE_STATES + 0x12,
            &[2u8, offsets::NANITE_PAGE_FLAG_RELATIVE_ENCODING],
        );

        // Scalar metadata (+0xD4..+0x120)
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION,
            &4i32.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION,
            &9i32.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_NUM_INPUT_TRIANGLES,
            &12_345u32.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_NUM_CLUSTERS,
            &96u32.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_NUM_INPUT_VERTICES,
            &8_192u32.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_NUM_INPUT_MESHES,
            &1u16.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_NUM_INPUT_TEXCOORDS,
            &1u16.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_RUNTIME_RESOURCE_ID,
            &7u32.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            NANITE_RES + offsets::FRESOURCES_ROOT_PAGE_INDEX,
            &3i32.to_le_bytes(),
        );

        let mem = SliceMemory::new(BASE, &mem_bytes);
        let meta = read_static_mesh_nanite_header(&mem, MESH).unwrap();
        assert!(meta.has_nanite_data());
        assert!(meta.has_resident_root_data());
        assert!(meta.is_registered_in_streaming_manager());
        assert_eq!(meta.num_root_pages, 1);
        assert_eq!(meta.position_precision, 4);
        assert_eq!(meta.normal_precision, 9);
        assert_eq!(meta.num_input_triangles, 12_345);
        assert_eq!(meta.num_input_vertices, 8_192);
        assert_eq!(meta.num_clusters, 96);

        let nodes = read_nanite_hierarchy_nodes(&mem, &meta).unwrap();
        assert_eq!(nodes.len(), 1);
        let refs = select_hierarchy_clusters(&nodes, 0, 1.0);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].page_index, 0);
        assert_eq!(refs[0].first_cluster, 0);
        assert_eq!(refs[0].num_clusters, 1);

        let decoded = decode_static_mesh_nanite(&mem, MESH, 0.0).unwrap();
        assert_eq!(decoded.positions.len(), 4);
        assert_eq!(decoded.indices, vec![0, 1, 2, 0, 2, 3]);
        assert_eq!(decoded.sections.len(), 1);
        assert_eq!(decoded.sections[0].material_index, 2);
        assert_eq!(decoded.sections[0].num_triangles, 2);
        // Verify exact dequantized positions: (160 + 0) / 16 = 10.0, (320 + 0) / 16 = 20.0
        assert!((decoded.positions[0][0] - 10.0).abs() < 1e-5);
        assert!((decoded.positions[0][1] - 20.0).abs() < 1e-5);
        assert!((decoded.positions[3][2] - 1.0).abs() < 1e-5);
        // Verify octahedral normal accuracy (<0.01 dot error at 9 bits)
        let n3 = decoded.normals[3];
        let expected_n3 = [-0.57735026f32, 0.57735026, 0.57735026];
        let dot = n3[0] * expected_n3[0] + n3[1] * expected_n3[1] + n3[2] * expected_n3[2];
        assert!(dot > 0.999, "octahedral normal dot {dot} too low");
        // Verify UV0 round-trip
        assert!((decoded.uv0[2][0] - 1.0).abs() < 1e-4);
        assert!((decoded.uv0[2][1] - 1.0).abs() < 1e-4);

        let mesh_tris = decoded.into_mesh_triangles(RENDER_DATA, 0);
        assert_eq!(mesh_tris.positions.len(), 4);
        assert_eq!(mesh_tris.sections[0].material_index, 2);
    }

    #[test]
    fn strip_indices_gap_uvs_tangents_slow_material_table_and_lod_selection() {
        // Cluster 0: fine detail (LOD error 0.0, FULL_LEAF), strip-encoded quad + fan,
        // UV0 with gap encoding + UV1 + tangents + slow-path material table (2 slots: 5 and 9).
        let c_fine = SynthClusterSpec {
            pos_start: [0, 0, 0],
            pos_bits: [10, 10, 10],
            pos_precision: 2, // 0.25 cm
            q_positions: vec![[0, 0, 0], [40, 0, 0], [40, 40, 0], [0, 40, 0], [20, 20, 20]],
            normals: vec![
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0],
            ],
            normal_bits: 8,
            tangent_angles: Some(vec![(0, false), (16, true), (32, false), (48, true), (8, false)]),
            tangent_bits: 6,
            uv0_range: UvRange {
                min: [-128, 0],
                gap_start: [100, 100],
                gap_length: [56, 28], // q >= 100 skips gap!
                precision: 7,         // 1/128
                num_bits: [8, 8],
            },
            q_uv0: vec![[0, 0], [100, 0], [100, 100], [0, 100], [64, 64]],
            uv1_range: Some(UvRange {
                min: [0, 0],
                gap_start: [999, 999],
                gap_length: [0, 0],
                precision: 6,
                num_bits: [7, 7],
            }),
            q_uv1: Some(vec![[0, 0], [64, 0], [64, 64], [0, 64], [32, 32]]),
            // Strip: tri 0 = [0,1,2], tri 1 = [1,2,3] (continuation!), tri 2 = [0,2,4] (left continuation!)
            triangles: vec![[0, 1, 2], [1, 2, 3], [0, 2, 4]],
            use_strip: true,
            bits_per_index: 5,
            lod_error: 0.0,
            edge_length: 2.0,
            flags: offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
            material_encoding: 0,
            // Slow-path table: tri 0..2 -> slot 5; tri 2..3 -> slot 9
            material_table_entries: vec![(0u32) | (2u32 << 8) | (5u32 << 16), (2u32) | (1u32 << 8) | (9u32 << 16)],
            extra_uv_channels: Vec::new(),
        };

        // Cluster 1: coarser LOD level (LOD error 3.5, non-leaf) with fast-path 2 materials (slot 5 + slot 9)
        let c_coarse = SynthClusterSpec {
            pos_start: [0, 0, 0],
            pos_bits: [8, 8, 8],
            pos_precision: 2,
            q_positions: vec![[0, 0, 0], [40, 0, 0], [40, 40, 0], [0, 40, 0]],
            normals: vec![[0.0, 0.0, 1.0]; 4],
            normal_bits: 8,
            tangent_angles: None,
            tangent_bits: 0,
            uv0_range: UvRange {
                min: [0, 0],
                gap_start: [999, 999],
                gap_length: [0, 0],
                precision: 7,
                num_bits: [8, 8],
            },
            q_uv0: vec![[0, 0], [128, 0], [128, 128], [0, 128]],
            uv1_range: None,
            q_uv1: None,
            triangles: vec![[0, 1, 2], [0, 2, 3]],
            use_strip: false,
            bits_per_index: 4,
            lod_error: 3.5,
            edge_length: 8.0,
            flags: 0,
            // Fast-path: mat0=5 (len 1), mat1=9 (len 1)
            material_encoding: 5 | (9 << 6) | (1 << 18) | (1 << 25),
            material_table_entries: Vec::new(),
            extra_uv_channels: Vec::new(),
        };

        let page = build_synthetic_nanite_page(true, &[c_fine, c_coarse]);

        // Near camera (target_lod_error = 0.0) selects ONLY the fine leaf cluster (3 tris, 5 verts).
        let near = decode_nanite_page(&page, 2, 8, 0.0).unwrap();
        assert_eq!(near.len(), 1);
        assert_eq!(near[0].indices, vec![0, 1, 2, 1, 2, 3, 0, 2, 4]);
        assert_eq!(near[0].material_ranges.len(), 2);
        assert_eq!(near[0].material_ranges[0].material_slot, 5);
        assert_eq!(near[0].material_ranges[1].material_slot, 9);
        // Verify tangent binormal signs preserved
        assert_eq!(near[0].tangents[0][3], 1.0);
        assert_eq!(near[0].tangents[1][3], -1.0);
        // Verify gap-encoded UV0: vert 1 has qu=100 >= gap_start=100 -> 100+56=156; (-128 + 156) / 128 = 28/128 = 0.21875
        assert!((near[0].uv0[1][0] - 0.21875).abs() < 1e-5);
        // Verify UV1 decoded cleanly
        let uv1 = near[0].uv1.as_ref().unwrap();
        assert!((uv1[2][0] - 1.0).abs() < 1e-4);

        // Far camera (target_lod_error = 4.0) selects ONLY the coarser cluster (2 tris, 4 verts).
        let far = decode_nanite_page(&page, 2, 8, 4.0).unwrap();
        assert_eq!(far.len(), 1);
        assert!((far[0].lod_error - 3.5).abs() < 0.05);
        assert_eq!(far[0].indices.len(), 6);

        // Merging both clusters groups triangles by material_slot (slot 5 then slot 9).
        let mut combined = near;
        combined.extend(far);
        let merged = merge_clusters_to_mesh(&combined);
        assert_eq!(merged.sections.len(), 2);
        assert_eq!(merged.sections[0].material_index, 5);
        assert_eq!(merged.sections[0].num_triangles, 3); // 2 + 1
        assert_eq!(merged.sections[1].material_index, 9);
        assert_eq!(merged.sections[1].num_triangles, 2); // 1 + 1
        assert_eq!(merged.indices.len(), 15);
        assert!(merged.uv1.is_some());
    }

    #[test]
    fn foliage_page_with_six_uv_sets_and_slow_path_materials_decodes() {
        // Stage 3.9 regression: palm/tree foliage source meshes carry VT + lightmap + wind-pivot
        // (`UV2`) + auxiliary texcoord sets (here 6 total) and >3 material ranges per cluster
        // (slow path). The old >4-texcoord page guard and slow-path `InvalidMaterialTable` error
        // dropped every such cluster, collapsing 73 foliage meshes to coarse `Lod0Fallback`
        // while single-UV/single-material rocks decoded as `NaniteLeafPages`.
        let extra_range = UvRange {
            min: [0, 0],
            gap_start: [999, 999],
            gap_length: [0, 0],
            precision: 6,
            num_bits: [6, 6],
        };
        let extra_q = vec![[0u32, 0], [32, 0], [32, 32], [0, 32], [16, 16]];
        let make_extras = |n_extra: usize| -> Vec<(UvRange, Vec<[u32; 2]>)> {
            (0..n_extra).map(|_| (extra_range, extra_q.clone())).collect()
        };
        let base_range = UvRange {
            min: [0, 0],
            gap_start: [999, 999],
            gap_length: [0, 0],
            precision: 7,
            num_bits: [8, 8],
        };
        let fine = SynthClusterSpec {
            pos_start: [0, 0, 0],
            pos_bits: [8, 8, 8],
            pos_precision: 2,
            q_positions: vec![[0, 0, 0], [40, 0, 0], [40, 40, 0], [0, 40, 0], [20, 20, 20]],
            normals: vec![[0.0, 0.0, 1.0]; 5],
            normal_bits: 8,
            tangent_angles: None,
            tangent_bits: 0,
            uv0_range: base_range,
            q_uv0: vec![[0, 0], [128, 0], [128, 128], [0, 128], [64, 64]],
            uv1_range: Some(UvRange {
                min: [0, 0],
                gap_start: [999, 999],
                gap_length: [0, 0],
                precision: 6,
                num_bits: [7, 7],
            }),
            q_uv1: Some(vec![[0, 0], [64, 0], [64, 64], [0, 64], [32, 32]]),
            triangles: vec![[0, 1, 2], [0, 2, 3], [0, 3, 4]],
            use_strip: false,
            bits_per_index: 4,
            lod_error: 0.0,
            edge_length: 2.0,
            flags: offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
            material_encoding: 0,
            // Slow-path table: tri 0..2 -> slot 5 (bark); tri 2..end -> slot 9 (fronds).
            // Second entry deliberately overruns num_tris (200 > remaining 1): must clamp,
            // never drop the cluster or its triangles.
            material_table_entries: vec![
                (0u32) | (2u32 << 8) | (5u32 << 16),
                (2u32) | (200u32 << 8) | (9u32 << 16),
            ],
            extra_uv_channels: make_extras(4), // UV2 wind pivot + 3 auxiliaries = 6 sets total
        };
        let coarse = SynthClusterSpec {
            pos_start: [0, 0, 0],
            pos_bits: [8, 8, 8],
            pos_precision: 2,
            q_positions: vec![[0, 0, 0], [40, 0, 0], [40, 40, 0], [0, 40, 0]],
            normals: vec![[0.0, 0.0, 1.0]; 4],
            normal_bits: 8,
            tangent_angles: None,
            tangent_bits: 0,
            uv0_range: base_range,
            q_uv0: vec![[0, 0], [128, 0], [128, 128], [0, 128]],
            uv1_range: Some(UvRange {
                min: [0, 0],
                gap_start: [999, 999],
                gap_length: [0, 0],
                precision: 6,
                num_bits: [7, 7],
            }),
            q_uv1: Some(vec![[0, 0], [64, 0], [64, 64], [0, 64]]),
            triangles: vec![[0, 1, 2], [0, 2, 3]],
            use_strip: false,
            bits_per_index: 4,
            lod_error: 3.5,
            edge_length: 8.0,
            flags: 0,
            material_encoding: 5 | (9 << 6) | (1 << 18) | (1 << 25),
            material_table_entries: Vec::new(),
            extra_uv_channels: make_extras(4),
        };

        let page = build_synthetic_nanite_page(true, &[fine, coarse]);

        // Near: only the FULL_LEAF 6-UV slow-path cluster, fully decoded.
        let near = decode_nanite_page(&page, 2, 8, 0.0)
            .expect("6-texcoord slow-path foliage page must decode, not hard-error");
        assert_eq!(near.len(), 1);
        assert_eq!(near[0].positions.len(), 5);
        assert_eq!(near[0].indices.len(), 9);
        assert_eq!(near[0].material_ranges.len(), 2);
        assert_eq!(near[0].material_ranges[0].material_slot, 5);
        assert_eq!(near[0].material_ranges[0].tri_length, 2);
        assert_eq!(near[0].material_ranges[1].material_slot, 9);
        assert_eq!(near[0].material_ranges[1].tri_start, 2);
        assert_eq!(
            near[0].material_ranges[1].tri_length, 1,
            "entry length must clamp to remaining tris"
        );
        // UV0/UV1 exact despite 4 skipped auxiliary channels in the attribute stream.
        assert!((near[0].uv0[2][0] - 1.0).abs() < 1e-4 && (near[0].uv0[2][1] - 1.0).abs() < 1e-4);
        let uv1 = near[0].uv1.as_ref().expect("UV1 (lightmap) must decode");
        assert!((uv1[2][0] - 1.0).abs() < 1e-4 && (uv1[2][1] - 1.0).abs() < 1e-4);
        assert_eq!(near[0].tangents.len(), 5);

        // Far: coarse cluster at DecodeInfo stride 6*32 must still land on its own UV ranges.
        let far = decode_nanite_page(&page, 2, 8, 4.0).unwrap();
        assert_eq!(far.len(), 1);
        assert_eq!(far[0].positions.len(), 4);
        assert!(
            (far[0].uv0[1][0] - 1.0).abs() < 1e-4,
            "cluster 1 UV0 stride wrong: {:?}",
            far[0].uv0[1]
        );

        // Merge preserves every triangle across both material slots (zero holes).
        let merged = merge_clusters_to_mesh(&near);
        assert_eq!(merged.indices.len() / 3, 3);
        let merged_tris: u32 = merged.sections.iter().map(|s| s.num_triangles).sum();
        assert_eq!(merged_tris, 3);
    }

    #[test]
    fn slow_path_material_table_out_of_bounds_falls_back_without_dropping_geometry() {
        // Direct guard: a slow-path table offset far beyond the page must degrade to a single
        // slot-0 range covering all triangles (Ok), never Err the whole cluster.
        let disk = vec![0u8; 64];
        let enc_oob = offsets::NANITE_MATERIAL_TABLE_SENTINEL | 10_000;
        let ranges = decode_material_ranges(0, enc_oob, 7, &disk).unwrap();
        assert_eq!(
            ranges,
            vec![NaniteMaterialRange {
                tri_start: 0,
                tri_length: 7,
                material_slot: 0
            }]
        );

        // Entry overrunning the cluster clamps its length instead of dropping triangles.
        let mut disk = vec![0u8; 64];
        let entry = 2u32 | (200u32 << 8) | (9u32 << 16);
        disk[16..20].copy_from_slice(&entry.to_le_bytes());
        let enc = offsets::NANITE_MATERIAL_TABLE_SENTINEL | 4; // dword offset 4, len-1 = 0
        let ranges = decode_material_ranges(0, enc, 5, &disk).unwrap();
        assert_eq!(
            ranges,
            vec![NaniteMaterialRange {
                tri_start: 2,
                tri_length: 3,
                material_slot: 9
            }]
        );
    }

    #[test]
    fn page_disk_header_accepts_six_and_eight_texcoord_sets() {
        // Foliage/tree pages legitimately carry up to the UE 8-set ceiling; the old 4-set
        // hard reject (`InvalidTexCoordCount`) failed the entire page before any cluster ran.
        let mut raw = [0u8; offsets::FPAGE_DISK_HEADER_SIZE];
        raw[0..4].copy_from_slice(&1u32.to_le_bytes());
        for (sets, expected) in [(6u32, 6u32), (8, 8), (u32::MAX, 8)] {
            raw[8..12].copy_from_slice(&sets.to_le_bytes());
            let hdr =
                PageDiskHeader::parse(&raw).unwrap_or_else(|e| panic!("{sets} texcoord sets must parse, got {e}"));
            assert_eq!(hdr.num_tex_coords, expected);
        }
    }

    #[test]
    fn corrupt_and_truncated_pages_fail_closed_without_panics() {
        // Empty / truncated
        assert!(decode_nanite_page(&[], 4, 8, 0.0).is_err());
        assert!(decode_nanite_page(&[0u8; 12], 4, 8, 0.0).is_err());

        // FixupChunk claiming huge size
        let mut bad_fixup = vec![0u8; 64];
        bad_fixup[0..2].copy_from_slice(&offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
        bad_fixup[2..4].copy_from_slice(&500u16.to_le_bytes());
        assert!(matches!(
            decode_nanite_page(&bad_fixup, 4, 8, 0.0),
            Err(NaniteDecodeError::InvalidFixupSize { .. })
        ));

        // NumClusters = 0 and NumClusters = 999
        let mut bad_count = vec![0u8; 128];
        assert!(matches!(
            decode_nanite_page(&bad_count, 4, 8, 0.0),
            Err(NaniteDecodeError::InvalidClusterCount(0))
        ));
        bad_count[0..4].copy_from_slice(&999u32.to_le_bytes());
        assert!(matches!(
            decode_nanite_page(&bad_count, 4, 8, 0.0),
            Err(NaniteDecodeError::InvalidClusterCount(999))
        ));

        // Out-of-bounds vertex index inside packed index stream
        let mut iw = BitWriter::new();
        iw.write_bits(5, 4); // vertex 5 >= num_verts 3
        iw.write_zigzag(0, 4);
        iw.write_zigzag(0, 4);
        let ibuf = iw.finish_aligned4();
        assert!(matches!(
            decode_packed_indices(0, &ibuf, 1, 3, 4),
            Err(NaniteDecodeError::InvalidVertexIndex {
                vertex: 5,
                num_verts: 3,
                ..
            })
        ));

        // Truncating a valid synthetic page at EVERY prefix length must never panic!
        let valid = build_synthetic_nanite_page(
            true,
            &[SynthClusterSpec {
                pos_start: [0, 0, 0],
                pos_bits: [6, 6, 6],
                pos_precision: 4,
                q_positions: vec![[0, 0, 0], [8, 0, 0], [0, 8, 0]],
                normals: vec![[0.0, 0.0, 1.0]; 3],
                normal_bits: 8,
                tangent_angles: None,
                tangent_bits: 0,
                uv0_range: UvRange {
                    min: [0, 0],
                    gap_start: [999, 999],
                    gap_length: [0, 0],
                    precision: 8,
                    num_bits: [8, 8],
                },
                q_uv0: vec![[0, 0], [128, 0], [0, 128]],
                uv1_range: None,
                q_uv1: None,
                triangles: vec![[0, 1, 2]],
                use_strip: false,
                bits_per_index: 4,
                lod_error: 0.0,
                edge_length: 1.0,
                flags: offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
                material_encoding: 0,
                material_table_entries: Vec::new(),
                extra_uv_channels: Vec::new(),
            }],
        );
        for cut in 0..valid.len() {
            let _ = decode_nanite_page(&valid[..cut], 4, 8, 0.0);
        }
        assert!(decode_nanite_page(&valid, 4, 8, 0.0).is_ok());
    }

    #[test]
    fn binary_verifies_ue583_nanite_instruction_anchors_in_steam_exe_when_present() {
        use std::fs::File;
        use std::io::{Read, Seek, SeekFrom};
        use std::path::Path;

        let exe_path = Path::new(DEFAULT_STEAM_CLIENT_EXE);
        if !exe_path.exists() {
            return;
        }
        let mut f = File::open(exe_path).expect("open ArkAscended.exe read-only");
        let mut dos = [0u8; 64];
        f.read_exact(&mut dos).unwrap();
        let e_lfanew = u32::from_le_bytes(dos[0x3C..0x40].try_into().unwrap()) as u64;
        f.seek(SeekFrom::Start(e_lfanew)).unwrap();
        let mut coff = [0u8; 24];
        f.read_exact(&mut coff).unwrap();
        let timestamp = u32::from_le_bytes(coff[8..12].try_into().unwrap());
        if timestamp != ARK_CLIENT_98_15.timestamp {
            return;
        }
        let num_sections = u16::from_le_bytes(coff[6..8].try_into().unwrap()) as usize;
        let opt_size = u16::from_le_bytes(coff[20..22].try_into().unwrap()) as u64;
        f.seek(SeekFrom::Start(e_lfanew + 24 + opt_size)).unwrap();
        let mut sec_buf = vec![0u8; num_sections * 40];
        f.read_exact(&mut sec_buf).unwrap();

        let rva_to_file_off = |rva: u32| -> Option<u64> {
            for s in sec_buf.chunks_exact(40) {
                let va = u32::from_le_bytes(s[12..16].try_into().unwrap());
                let raw_sz = u32::from_le_bytes(s[16..20].try_into().unwrap());
                let raw_off = u32::from_le_bytes(s[20..24].try_into().unwrap());
                if rva >= va && rva < va.saturating_add(raw_sz) {
                    return Some(u64::from(raw_off) + u64::from(rva - va));
                }
            }
            None
        };

        // Every single anchor below was disassembled live from ArkAscended.exe (TS=0x8B49AECB):
        let anchors: &[(&str, u32, &[u8])] = &[
            (
                "FStaticMeshRenderData::NaniteResourcesPtr (+0x40) in InitResources",
                0x0364_8160,
                &[0x49, 0x8B, 0x4F, 0x40],
            ),
            (
                "FStaticMeshRenderData::NaniteResourcesPtr (+0x40) in Serialize",
                0x0364_A905,
                &[0x48, 0x8B, 0x4E, 0x40],
            ),
            (
                "NANITE_FIXUP_MAGIC (0x464E) in ApplyFixups",
                0x0349_C511,
                &[0x3D, 0x4E, 0x46, 0x00, 0x00],
            ),
            (
                "Nanite::FResources::NumRootPages (+0xD4) in Add",
                0x0349_2D32,
                &[0x8B, 0x97, 0xD4, 0x00, 0x00, 0x00],
            ),
            (
                "Nanite::FResources::NumInputTriangles (+0xE4)",
                0x0364_8A81,
                &[0x44, 0x8B, 0xB2, 0xE4, 0x00, 0x00, 0x00],
            ),
            (
                "Nanite::FResources::NumInputVertices (+0xEC)",
                0x0364_8A92,
                &[0x8B, 0xB2, 0xEC, 0x00, 0x00, 0x00],
            ),
            (
                "sizeof(FPackedHierarchyNode) = 0xF0 (240B)",
                0x0348_7DAE,
                &[0x4C, 0x69, 0xC0, 0xF0, 0x00, 0x00, 0x00],
            ),
            (
                "sizeof(FPageStreamingState) = 0x14 (20B)",
                0x0348_7CAE,
                &[0xB9, 0x14, 0x00, 0x00, 0x00],
            ),
            (
                "NANITE_ROOT_PAGE_GPU_SIZE_BITS = 15 (32 KiB)",
                0x0349_E2C7,
                &[0x41, 0xC1, 0xE1, 0x0F],
            ),
            (
                "NANITE_STREAMING_PAGE_GPU_SIZE_BITS = 17 (128 KiB)",
                0x0349_DC76,
                &[0x41, 0xC1, 0xE4, 0x11],
            ),
            (
                "PageDependencies TArray<u16> (+0x68) in InstallReadyPages",
                0x0349_FAB5,
                &[0x49, 0x8B, 0x47, 0x68],
            ),
            (
                "FByteBulkData 5B BulkDataSize (+0x08..+0x0C) in FBulkData::Copy",
                0x017E_C06F,
                &[0x0F, 0xB6, 0x41, 0x0B],
            ),
            (
                "FByteBulkData BULKDATA_FLAG_OWNED_PTR (0x40000000) check",
                0x017E_C0BD,
                &[0xF7, 0x41, 0x14, 0x00, 0x00, 0x00, 0x40],
            ),
            (
                "FOwnedBulkDataPtr::MappedRegion (+0x10) -> MappedPtr (+0x08)",
                0x017E_C0D3,
                &[
                    0x48, 0x8B, 0x5B, 0x10, 0x48, 0x85, 0xDB, 0x74, 0x04, 0x48, 0x8B, 0x5B, 0x08,
                ],
            ),
            (
                "GStreamingManager global RVA (0x0DAB3490) -> InstallReadyPages",
                0x0349_EF22,
                &[0x48, 0x8D, 0x0D, 0x67, 0x45, 0x61, 0x0A],
            ),
            (
                "FStreamingManager::PendingPages (+0x5B0) in InstallReadyPages",
                0x0349_F826,
                &[0x48, 0x8B, 0x87, 0xB0, 0x05, 0x00, 0x00],
            ),
            (
                "FStreamingManager::RegisteredVirtualPages (+0x580) in InstallReadyPages",
                0x0349_F8FD,
                &[0x48, 0x8B, 0x8F, 0x80, 0x05, 0x00, 0x00],
            ),
            (
                "FPendingPage::InstallKey.PageIndex (+0x18) in InstallReadyPages",
                0x0349_F8DE,
                &[0x48, 0x63, 0x4E, 0x18],
            ),
            (
                "FPendingPage::Memory handle double-deref in InstallReadyPages",
                0x0349_F8B8,
                &[0x48, 0x8B, 0x06, 0x4C, 0x8B, 0x30],
            ),
        ];

        for &(label, rva, expected) in anchors {
            let file_off = rva_to_file_off(rva).unwrap_or_else(|| panic!("unmapped RVA 0x{rva:08X} for {label}"));
            f.seek(SeekFrom::Start(file_off)).unwrap();
            let mut actual = vec![0u8; expected.len()];
            f.read_exact(&mut actual).unwrap();
            assert_eq!(
                actual.as_slice(),
                expected,
                "machine-code mismatch at 0x{rva:08X} ({label})"
            );
        }
    }

    #[test]
    fn octahedral_normal_all_8_octants_and_tangent_orthogonality() {
        let directions: &[[f32; 3]] = &[
            [1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
            [0.57735026, 0.57735026, 0.57735026],
            [-0.57735026, 0.57735026, 0.57735026],
            [0.57735026, -0.57735026, 0.57735026],
            [-0.57735026, -0.57735026, 0.57735026],
            [0.57735026, 0.57735026, -0.57735026],
            [-0.57735026, 0.57735026, -0.57735026],
            [0.57735026, -0.57735026, -0.57735026],
            [-0.57735026, -0.57735026, -0.57735026],
        ];
        for &dir in directions {
            let (ox, oy) = encode_octahedral_normal(dir, 9);
            let dec = decode_octahedral_normal(ox, oy, 9);
            let len = (dec[0] * dec[0] + dec[1] * dec[1] + dec[2] * dec[2]).sqrt();
            assert!((len - 1.0).abs() < 1e-5, "non-unit normal {dec:?}");
            let dot = dec[0] * dir[0] + dec[1] * dir[1] + dec[2] * dir[2];
            assert!(
                dot > 0.999,
                "octahedral normal mismatch for {dir:?}: got {dec:?} (dot={dot})"
            );

            for &(ang, neg) in &[(0u32, false), (17, true), (45, false)] {
                let t = decode_tangent_from_normal(dec, ang, 6, neg);
                let t_len = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
                assert!((t_len - 1.0).abs() < 1e-5);
                let ortho = dec[0] * t[0] + dec[1] * t[1] + dec[2] * t[2];
                assert!(ortho.abs() < 1e-4, "tangent not orthogonal: dot={ortho}");
                assert_eq!(t[3], if neg { -1.0 } else { 1.0 });
            }
        }
    }

    #[test]
    fn fast_path_three_material_ranges_and_fallback_smooth_normals() {
        // Fast-path 3-material cluster (mat0=1 len 2, mat1=4 len 1, mat2=7 remainder 1) with normal_bits=0
        // to prove fallback smooth normal synthesis and 3-section merge.
        let mat_enc = 1u32 | (4u32 << 6) | (7u32 << 12) | (2u32 << 18) | (1u32 << 25);
        let page = build_synthetic_nanite_page(
            false, // raw PageDiskData without FFixupChunk prefix
            &[SynthClusterSpec {
                pos_start: [0, 0, 0],
                pos_bits: [8, 8, 8],
                pos_precision: 2,
                q_positions: vec![[0, 0, 0], [20, 0, 0], [20, 20, 0], [0, 20, 0], [10, 10, 20]],
                normals: vec![[0.0, 0.0, 1.0]; 5],
                normal_bits: 0, // force smooth normal fallback!
                tangent_angles: None,
                tangent_bits: 0,
                uv0_range: UvRange {
                    min: [0, 0],
                    gap_start: [999, 999],
                    gap_length: [0, 0],
                    precision: 8,
                    num_bits: [8, 8],
                },
                q_uv0: vec![[0, 0], [128, 0], [128, 128], [0, 128], [64, 64]],
                uv1_range: None,
                q_uv1: None,
                triangles: vec![[0, 1, 4], [1, 2, 4], [2, 3, 4], [3, 0, 4]],
                use_strip: false,
                bits_per_index: 4,
                lod_error: 0.0,
                edge_length: 2.0,
                flags: offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
                material_encoding: mat_enc,
                material_table_entries: Vec::new(),
                extra_uv_channels: Vec::new(),
            }],
        );
        let clusters = decode_nanite_page(&page, 2, 0, 0.0).unwrap();
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].material_ranges.len(), 3);
        assert_eq!(
            clusters[0].material_ranges[0],
            NaniteMaterialRange {
                tri_start: 0,
                tri_length: 2,
                material_slot: 1
            }
        );
        assert_eq!(
            clusters[0].material_ranges[1],
            NaniteMaterialRange {
                tri_start: 2,
                tri_length: 1,
                material_slot: 4
            }
        );
        assert_eq!(
            clusters[0].material_ranges[2],
            NaniteMaterialRange {
                tri_start: 3,
                tri_length: 1,
                material_slot: 7
            }
        );

        // Apex vertex 4 smooth normal must point along Z axis (unit length).
        let apex_n = clusters[0].normals[4];
        assert!(apex_n[2].abs() > 0.99, "expected Z-aligned apex normal, got {apex_n:?}");

        let merged = merge_clusters_to_mesh(&clusters);
        assert_eq!(merged.sections.len(), 3);
        assert_eq!(merged.sections[0].material_index, 1);
        assert_eq!(merged.sections[0].num_triangles, 2);
        assert_eq!(merged.sections[1].material_index, 4);
        assert_eq!(merged.sections[1].num_triangles, 1);
        assert_eq!(merged.sections[2].material_index, 7);
        assert_eq!(merged.sections[2].num_triangles, 1);
    }

    #[test]
    fn hierarchy_bvh_multi_level_lod_cut_and_cycle_guard() {
        let make_slice =
            |min_err: f32, max_parent_err: f32, child_ref: u32, is_leaf: bool, count: u32| HierarchyNodeSlice {
                lod_bounds: [0.0, 0.0, 0.0, 100.0],
                box_bounds_center: [0.0; 3],
                box_bounds_extent: [50.0; 3],
                min_lod_error: min_err,
                max_parent_lod_error: max_parent_err,
                child_start_reference: child_ref,
                resource_page_range_key: 0,
                misc2_word1: if is_leaf { (count << 1) | 1 } else { 0 },
                misc2_word2: 0,
            };
        let disabled = HierarchyNodeSlice {
            lod_bounds: [0.0; 4],
            box_bounds_center: [0.0; 3],
            box_bounds_extent: [-1.0; 3],
            min_lod_error: 0.0,
            max_parent_lod_error: 0.0,
            child_start_reference: u32::MAX,
            resource_page_range_key: 0,
            misc2_word1: 0,
            misc2_word2: 0,
        };

        // Node 0 (root): child 0 -> internal node 1 (parent_err 8.0), child 1 -> coarse leaf (page 0, cluster 0, parent_err 12.0)
        // Node 1 (fine): child 0 -> fine leaf (page 1, cluster 2, count 3, parent_err 2.0)
        let nodes = vec![
            PackedHierarchyNode {
                children: [
                    make_slice(0.0, 8.0, 1, false, 0),
                    make_slice(2.0, 12.0, 0, true, 1),
                    disabled,
                    disabled,
                ],
            },
            PackedHierarchyNode {
                children: [
                    make_slice(0.0, 2.0, (1 << 8) | 2, true, 3),
                    disabled,
                    disabled,
                    disabled,
                ],
            },
        ];

        // Near (target 0.5): selects both fine leaf (page 1, cluster 2, count 3) and coarse sibling.
        let near_refs = select_hierarchy_clusters(&nodes, 0, 0.5);
        assert_eq!(near_refs.len(), 2);
        assert!(near_refs
            .iter()
            .any(|r| r.page_index == 1 && r.first_cluster == 2 && r.num_clusters == 3));

        // Mid/far (target 5.0): skips fine leaf (max_parent_err 2.0 <= 5.0), keeps coarse sibling (12.0 > 5.0).
        let far_refs = select_hierarchy_clusters(&nodes, 0, 5.0);
        assert_eq!(far_refs.len(), 1);
        assert_eq!(far_refs[0].page_index, 0);

        // Corrupted cyclic hierarchy (node 0 -> node 0) must terminate safely.
        let cyclic = vec![PackedHierarchyNode {
            children: [make_slice(0.0, 10.0, 0, false, 0), disabled, disabled, disabled],
        }];
        let cyc_refs = select_hierarchy_clusters(&cyclic, 0, 0.0);
        assert!(cyc_refs.is_empty());
    }

    #[test]
    fn multi_root_page_decode_and_streaming_state_20b_stride() {
        const BASE: u64 = 0x20_0000;
        const MESH: u64 = BASE;
        const RENDER_DATA: u64 = BASE + 0x100;
        const NANITE_RES: u64 = BASE + 0x200;
        const PAGE_STATES: u64 = BASE + 0x500;
        const ROOT_DATA: u64 = BASE + 0x800;

        let make_tri_page = |x_offset: i32, mat_slot: u32| {
            build_synthetic_nanite_page(
                true,
                &[SynthClusterSpec {
                    pos_start: [x_offset, 0, 0],
                    pos_bits: [6, 6, 6],
                    pos_precision: 2,
                    q_positions: vec![[0, 0, 0], [4, 0, 0], [0, 4, 0]],
                    normals: vec![[0.0, 0.0, 1.0]; 3],
                    normal_bits: 8,
                    tangent_angles: None,
                    tangent_bits: 0,
                    uv0_range: UvRange {
                        min: [0, 0],
                        gap_start: [999, 999],
                        gap_length: [0, 0],
                        precision: 8,
                        num_bits: [8, 8],
                    },
                    q_uv0: vec![[0, 0], [255, 0], [0, 255]],
                    uv1_range: None,
                    q_uv1: None,
                    triangles: vec![[0, 1, 2]],
                    use_strip: false,
                    bits_per_index: 4,
                    lod_error: 0.0,
                    edge_length: 1.0,
                    flags: offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
                    material_encoding: mat_slot,
                    material_table_entries: Vec::new(),
                    extra_uv_channels: Vec::new(),
                }],
            )
        };

        let p0 = make_tri_page(0, 0);
        let p1 = make_tri_page(40, 3);
        let total_root = p0.len() + p1.len();
        let mut buf = vec![0u8; 0x3000];
        let write_at = |b: &mut [u8], addr: u64, data: &[u8]| {
            let off = (addr - BASE) as usize;
            b[off..off + data.len()].copy_from_slice(data);
        };

        write_at(
            &mut buf,
            MESH + offsets::USTATIC_MESH_RENDER_DATA,
            &RENDER_DATA.to_le_bytes(),
        );
        write_at(
            &mut buf,
            RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &NANITE_RES.to_le_bytes(),
        );
        write_at(&mut buf, ROOT_DATA, &p0);
        write_at(&mut buf, ROOT_DATA + p0.len() as u64, &p1);

        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA,
            &ROOT_DATA.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8,
            &(total_root as u32).to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12,
            &(total_root as u32).to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
            &PAGE_STATES.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
            &2u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
            &2u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES,
            &2u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION,
            &2i32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION,
            &8i32.to_le_bytes(),
        );

        // State 0 (stride 20B)
        write_at(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
        write_at(&mut buf, PAGE_STATES + 4, &(p0.len() as u32).to_le_bytes());
        write_at(&mut buf, PAGE_STATES + 8, &((p0.len() - 52) as u32).to_le_bytes());
        // State 1 (at +20 = +0x14)
        let s1 = PAGE_STATES + offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
        write_at(&mut buf, s1, &(p0.len() as u32).to_le_bytes());
        write_at(&mut buf, s1 + 4, &(p1.len() as u32).to_le_bytes());
        write_at(&mut buf, s1 + 8, &((p1.len() - 52) as u32).to_le_bytes());

        let mem = SliceMemory::new(BASE, &buf);
        let mesh = decode_static_mesh_nanite(&mem, MESH, 0.0).unwrap();
        assert_eq!(mesh.positions.len(), 6);
        assert_eq!(mesh.indices.len(), 6);
        assert_eq!(mesh.sections.len(), 2);
        assert_eq!(mesh.sections[0].material_index, 0);
        assert_eq!(mesh.sections[1].material_index, 3);
        // Page 1 vertex 0 at PosStart.x = 40, prec = 2 -> 40 / 4 = 10.0
        assert!((mesh.positions[3][0] - 10.0).abs() < 1e-5);
        assert_eq!(mesh.root_pages_decoded, 2);
        assert_eq!(mesh.streamable_pages_decoded, 0);
    }

    #[test]
    fn streamable_pages_leaf_decode_prevents_parent_child_duplication_and_preserves_material_slots() {
        const BASE: u64 = 0x30_0000;
        const MESH: u64 = BASE;
        const RENDER_DATA: u64 = BASE + 0x100;
        const NANITE_RES: u64 = BASE + 0x200;
        const PAGE_STATES: u64 = BASE + 0x500;
        const OWNED_BULK: u64 = BASE + 0x600;
        const MAPPED_REGION: u64 = BASE + 0x640;
        const ROOT_DATA: u64 = BASE + 0x800;
        const STREAM_DATA: u64 = BASE + 0x2000;

        let make_uv = || UvRange {
            min: [0, 0],
            gap_start: [999, 999],
            gap_length: [0, 0],
            precision: 8,
            num_bits: [8, 8],
        };

        // Page 0 (RootData):
        //   - Cluster 0: coarse ROOT_LEAF parent (NOT FULL_LEAF, lod_error = 2.5, 1 tri, slot 0 bark)
        //   - Cluster 1: fine ROOT_LEAF | FULL_LEAF detail that stays in root (lod_error = 0.0, 1 tri, slot 0 bark)
        let root_page = build_synthetic_nanite_page(
            true,
            &[
                SynthClusterSpec {
                    pos_start: [0, 0, 0],
                    pos_bits: [8, 8, 8],
                    pos_precision: 2,
                    q_positions: vec![[0, 0, 0], [40, 0, 0], [0, 40, 0]],
                    normals: vec![[0.0, 0.0, 1.0]; 3],
                    normal_bits: 8,
                    tangent_angles: None,
                    tangent_bits: 0,
                    uv0_range: make_uv(),
                    q_uv0: vec![[0, 0], [255, 0], [0, 255]],
                    uv1_range: None,
                    q_uv1: None,
                    triangles: vec![[0, 1, 2]],
                    use_strip: false,
                    bits_per_index: 4,
                    lod_error: 2.5,
                    edge_length: 8.0,
                    flags: offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF, // parent replaced by streaming leaf!
                    material_encoding: 0,
                    material_table_entries: Vec::new(),
                    extra_uv_channels: Vec::new(),
                },
                SynthClusterSpec {
                    pos_start: [100, 0, 0],
                    pos_bits: [8, 8, 8],
                    pos_precision: 2,
                    q_positions: vec![[0, 0, 0], [16, 0, 0], [0, 16, 0]],
                    normals: vec![[0.0, 0.0, 1.0]; 3],
                    normal_bits: 8,
                    tangent_angles: None,
                    tangent_bits: 0,
                    uv0_range: make_uv(),
                    q_uv0: vec![[0, 0], [128, 0], [0, 128]],
                    uv1_range: None,
                    q_uv1: None,
                    triangles: vec![[0, 1, 2]],
                    use_strip: false,
                    bits_per_index: 4,
                    lod_error: 0.0,
                    edge_length: 1.0,
                    flags: offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF | offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
                    material_encoding: 0, // bark slot 0
                    material_table_entries: Vec::new(),
                    extra_uv_channels: Vec::new(),
                },
            ],
        );

        // Page 1 (StreamablePages): fine STREAMING_LEAF | FULL_LEAF child replacing Page 0 Cluster 0!
        // Has 2 material slots: bark trunk (slot 0, 2 tris) + palm leaf fronds (slot 1, 2 tris).
        let stream_page = build_synthetic_nanite_page(
            true,
            &[SynthClusterSpec {
                pos_start: [0, 0, 0],
                pos_bits: [8, 8, 8],
                pos_precision: 2,
                q_positions: vec![[0, 0, 0], [20, 0, 0], [40, 0, 0], [0, 20, 0], [20, 20, 12], [0, 40, 8]],
                normals: vec![[0.0, 0.0, 1.0]; 6],
                normal_bits: 8,
                tangent_angles: None,
                tangent_bits: 0,
                uv0_range: make_uv(),
                q_uv0: vec![[0, 0], [128, 0], [255, 0], [0, 128], [128, 128], [0, 255]],
                uv1_range: None,
                q_uv1: None,
                triangles: vec![[0, 1, 3], [1, 4, 3], [1, 2, 4], [3, 4, 5]],
                use_strip: false,
                bits_per_index: 4,
                lod_error: 0.0,
                edge_length: 1.0,
                flags: offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF | offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
                // Fast-path: mat0=0 (len 2, bark), mat1=1 (len 2, fronds)
                material_encoding: (1u32 << 6) | (2u32 << 18) | (2u32 << 25),
                material_table_entries: Vec::new(),
                extra_uv_channels: Vec::new(),
            }],
        );

        let mut buf = vec![0u8; 0x4000];
        let write_at = |b: &mut [u8], addr: u64, data: &[u8]| {
            let off = (addr - BASE) as usize;
            b[off..off + data.len()].copy_from_slice(data);
        };

        write_at(
            &mut buf,
            MESH + offsets::USTATIC_MESH_RENDER_DATA,
            &RENDER_DATA.to_le_bytes(),
        );
        write_at(
            &mut buf,
            RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &NANITE_RES.to_le_bytes(),
        );
        write_at(&mut buf, ROOT_DATA, &root_page);
        write_at(&mut buf, STREAM_DATA, &stream_page);

        // RootData TArray<u8>
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA,
            &ROOT_DATA.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8,
            &(root_page.len() as u32).to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12,
            &(root_page.len() as u32).to_le_bytes(),
        );

        // StreamablePages (FByteBulkData at +0x10) using FOwnedBulkDataPtr -> MappedRegion -> MappedPtr!
        write_at(
            &mut buf,
            OWNED_BULK + offsets::FOWNED_BULK_DATA_ALLOCATED_PTR,
            &0u64.to_le_bytes(),
        );
        write_at(
            &mut buf,
            OWNED_BULK + offsets::FOWNED_BULK_DATA_MAPPED_REGION,
            &MAPPED_REGION.to_le_bytes(),
        );
        write_at(
            &mut buf,
            MAPPED_REGION + offsets::IMAPPED_FILE_REGION_MAPPED_PTR,
            &STREAM_DATA.to_le_bytes(),
        );

        let bulk_base = NANITE_RES + offsets::FRESOURCES_STREAMABLE_PAGES;
        write_at(
            &mut buf,
            bulk_base + offsets::FBULKDATA_DATA_PTR,
            &OWNED_BULK.to_le_bytes(),
        );
        let stream_sz_bytes = (stream_page.len() as u64).to_le_bytes();
        write_at(&mut buf, bulk_base + offsets::FBULKDATA_SIZE_5B, &stream_sz_bytes[..5]);
        write_at(
            &mut buf,
            bulk_base + offsets::FBULKDATA_FLAGS,
            &offsets::FBULKDATA_FLAG_OWNED_PTR.to_le_bytes(),
        );

        // PageStreamingStates (2 pages: page 0 = root, page 1 = streamable)
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
            &PAGE_STATES.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
            &2u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
            &2u32.to_le_bytes(),
        );
        // State 0
        write_at(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
        write_at(&mut buf, PAGE_STATES + 4, &(root_page.len() as u32).to_le_bytes());
        write_at(
            &mut buf,
            PAGE_STATES + 8,
            &((root_page.len() - 52) as u32).to_le_bytes(),
        );
        // State 1
        let s1 = PAGE_STATES + offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
        write_at(&mut buf, s1, &0u32.to_le_bytes());
        write_at(&mut buf, s1 + 4, &(stream_page.len() as u32).to_le_bytes());
        write_at(&mut buf, s1 + 8, &((stream_page.len() - 52) as u32).to_le_bytes());

        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION,
            &2i32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION,
            &8i32.to_le_bytes(),
        );

        let mem = SliceMemory::new(BASE, &buf);
        let meta = read_static_mesh_nanite_header(&mem, MESH).unwrap();
        assert!(meta.has_resident_root_data());
        assert!(meta.has_resident_streamable_pages());
        assert_eq!(meta.streamable_pages_data_ptr, STREAM_DATA);
        assert_eq!(meta.streamable_pages_size, stream_page.len() as u64);

        // Near camera (target_lod_error = 0.0): MUST select ONLY FULL_LEAF clusters:
        // Page 0 Cluster 1 (1 tri, slot 0) + Page 1 Cluster 0 (2 tris slot 0 + 2 tris slot 1) = 5 tris!
        // Coarse parent Page 0 Cluster 0 (1 tri) MUST NOT be double-drawn!
        let near = decode_static_mesh_nanite(&mem, MESH, 0.0).unwrap();
        assert_eq!(near.root_pages_decoded, 1);
        assert_eq!(near.streamable_pages_decoded, 1);
        assert_eq!(near.selected_cluster_count, 2);
        assert_eq!(near.indices.len() / 3, 5);
        assert_eq!(near.sections.len(), 2);
        assert_eq!(near.sections[0].material_index, 0);
        assert_eq!(near.sections[0].num_triangles, 3); // 1 root leaf + 2 streaming bark tris
        assert_eq!(near.sections[1].material_index, 1);
        assert_eq!(near.sections[1].num_triangles, 2); // 2 streaming frond tris

        // Far camera (target_lod_error = 3.0): selects ONLY the coarse parent tier (lod_error = 2.5 -> 1 tri).
        let far = decode_static_mesh_nanite(&mem, MESH, 3.0).unwrap();
        assert_eq!(far.selected_cluster_count, 1);
        assert_eq!(far.indices.len() / 3, 1);

        // Now clear StreamablePages pointer (simulate unstreamed bulk data): MUST fall back cleanly
        // to RootData pages including Page 0 Cluster 0 (ROOT_LEAF) + Cluster 1 (FULL_LEAF) = 2 tris!
        write_at(&mut buf, bulk_base + offsets::FBULKDATA_DATA_PTR, &0u64.to_le_bytes());
        let root_only_mem = SliceMemory::new(BASE, &buf);
        let root_only = decode_static_mesh_nanite(&root_only_mem, MESH, 0.0).unwrap();
        assert_eq!(root_only.root_pages_decoded, 1);
        assert_eq!(root_only.streamable_pages_decoded, 0);
        assert_eq!(root_only.selected_cluster_count, 2);
        assert_eq!(root_only.indices.len() / 3, 2);
    }

    #[test]
    fn streaming_manager_pending_pages_and_virtual_pages_extract_staged_leaf_page() {
        const BASE: u64 = 0x1_0000_0000;
        const EXE_BASE: u64 = BASE;
        const SM_ADDR: u64 = EXE_BASE + offsets::GSTREAMING_MANAGER_RVA;
        // Allocate compact SliceMemory around GStreamingManager using a synthetic EXE_BASE offset
        // where all pointers live inside a single contiguous buffer.
        const BUF_BASE: u64 = 0x40_0000;
        let _ = (EXE_BASE, SM_ADDR);
        // Set exe_base such that exe_base + GSTREAMING_MANAGER_RVA == BUF_BASE + 0x1000!
        // Use a high virtual base (>= GSTREAMING_MANAGER_RVA + 0x10_0000) so checked_add stays in range.
        const HIGH_EXE: u64 = 0x0001_0000_0000;
        const HIGH_SM: u64 = HIGH_EXE + offsets::GSTREAMING_MANAGER_RVA;
        const MESH: u64 = HIGH_SM + 0x1000;
        const RENDER_DATA: u64 = HIGH_SM + 0x1200;
        const NANITE_RES: u64 = HIGH_SM + 0x1400;
        const PAGE_STATES: u64 = HIGH_SM + 0x1700;
        const ROOT_DATA: u64 = HIGH_SM + 0x1800;
        const PENDING_ARR: u64 = HIGH_SM + 0x2400;
        const MEM_HANDLE: u64 = HIGH_SM + 0x2500;
        const STAGED_PAGE: u64 = HIGH_SM + 0x2600;
        const REG_RES: u64 = HIGH_SM + 0x3400;
        const VPAGES_ARR: u64 = HIGH_SM + 0x3600;
        let _ = BUF_BASE;

        let make_page = |tris: Vec<[u32; 3]>, flags: u32, lod_err: f32| {
            build_synthetic_nanite_page(
                true,
                &[SynthClusterSpec {
                    pos_start: [0, 0, 0],
                    pos_bits: [8, 8, 8],
                    pos_precision: 2,
                    q_positions: vec![[0, 0, 0], [16, 0, 0], [16, 16, 0], [0, 16, 0]],
                    normals: vec![[0.0, 0.0, 1.0]; 4],
                    normal_bits: 8,
                    tangent_angles: None,
                    tangent_bits: 0,
                    uv0_range: UvRange {
                        min: [0, 0],
                        gap_start: [999, 999],
                        gap_length: [0, 0],
                        precision: 8,
                        num_bits: [8, 8],
                    },
                    q_uv0: vec![[0, 0], [255, 0], [255, 255], [0, 255]],
                    uv1_range: None,
                    q_uv1: None,
                    triangles: tris,
                    use_strip: false,
                    bits_per_index: 4,
                    lod_error: lod_err,
                    edge_length: 1.0,
                    flags,
                    material_encoding: 0,
                    material_table_entries: Vec::new(),
                    extra_uv_channels: Vec::new(),
                }],
            )
        };

        let root_page = make_page(vec![[0, 1, 2]], offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF, 2.0);
        let staged_leaf = make_page(
            vec![[0, 1, 2], [0, 2, 3]],
            offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF | offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
            0.0,
        );

        let mut buf = vec![0u8; 0x4000];
        let write_at = |b: &mut [u8], addr: u64, data: &[u8]| {
            let off = (addr - HIGH_SM) as usize;
            b[off..off + data.len()].copy_from_slice(data);
        };

        // Wire UStaticMesh -> FStaticMeshRenderData -> Nanite::FResources (StreamablePages = null!)
        write_at(
            &mut buf,
            MESH + offsets::USTATIC_MESH_RENDER_DATA,
            &RENDER_DATA.to_le_bytes(),
        );
        write_at(
            &mut buf,
            RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &NANITE_RES.to_le_bytes(),
        );
        write_at(&mut buf, ROOT_DATA, &root_page);
        write_at(&mut buf, STAGED_PAGE, &staged_leaf);

        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA,
            &ROOT_DATA.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8,
            &(root_page.len() as u32).to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12,
            &(root_page.len() as u32).to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
            &PAGE_STATES.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
            &2u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
            &2u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION,
            &2i32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION,
            &8i32.to_le_bytes(),
        );
        let res_id = 5u32;
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_RUNTIME_RESOURCE_ID,
            &res_id.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_PAGE_INDEX,
            &0i32.to_le_bytes(),
        );

        // PageStreamingStates[0] = root, [1] = streaming leaf
        write_at(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
        write_at(&mut buf, PAGE_STATES + 4, &(root_page.len() as u32).to_le_bytes());
        write_at(
            &mut buf,
            PAGE_STATES + 8,
            &((root_page.len() - 52) as u32).to_le_bytes(),
        );
        let s1 = PAGE_STATES + offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
        write_at(&mut buf, s1, &0u32.to_le_bytes());
        write_at(&mut buf, s1 + 4, &(staged_leaf.len() as u32).to_le_bytes());
        write_at(&mut buf, s1 + 8, &((staged_leaf.len() - 52) as u32).to_le_bytes());

        // Populate GStreamingManager::PendingPages (+0x5B0) with 1 staged leaf entry for (res_id=5, page=1)
        write_at(&mut buf, MEM_HANDLE, &STAGED_PAGE.to_le_bytes());
        write_at(
            &mut buf,
            PENDING_ARR + offsets::FSM_PENDING_PAGE_MEM_HANDLE,
            &MEM_HANDLE.to_le_bytes(),
        );
        write_at(
            &mut buf,
            PENDING_ARR + offsets::FSM_PENDING_PAGE_GPU_INDEX,
            &12u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            PENDING_ARR + offsets::FSM_PENDING_PAGE_RESOURCE_ID,
            &res_id.to_le_bytes(),
        );
        write_at(
            &mut buf,
            PENDING_ARR + offsets::FSM_PENDING_PAGE_INDEX,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            HIGH_SM + offsets::FSM_PENDING_PAGES,
            &PENDING_ARR.to_le_bytes(),
        );
        write_at(&mut buf, HIGH_SM + offsets::FSM_PENDING_PAGES + 8, &1u32.to_le_bytes());
        write_at(&mut buf, HIGH_SM + offsets::FSM_PENDING_PAGES + 12, &1u32.to_le_bytes());

        // Populate GStreamingManager::RegisteredResources (+0x10) & RegisteredVirtualPages (+0x580)
        write_at(
            &mut buf,
            HIGH_SM + offsets::FSM_REGISTERED_RESOURCES_DATA,
            &REG_RES.to_le_bytes(),
        );
        write_at(
            &mut buf,
            HIGH_SM + offsets::FSM_REGISTERED_RESOURCES_NUM,
            &8u32.to_le_bytes(),
        );
        let slot_addr = REG_RES + u64::from(res_id) * offsets::FSM_REGISTERED_RESOURCE_STRIDE as u64;
        write_at(
            &mut buf,
            slot_addr + offsets::FSM_REGISTERED_RESOURCE_PTR,
            &NANITE_RES.to_le_bytes(),
        );
        write_at(
            &mut buf,
            slot_addr + offsets::FSM_REGISTERED_RESOURCE_ID,
            &res_id.to_le_bytes(),
        );
        write_at(
            &mut buf,
            slot_addr + offsets::FSM_REGISTERED_RESOURCE_VPAGE_START,
            &0u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            slot_addr + offsets::FSM_REGISTERED_RESOURCE_FLAGS,
            &0u32.to_le_bytes(),
        );

        write_at(
            &mut buf,
            HIGH_SM + offsets::FSM_REGISTERED_VIRTUAL_PAGES,
            &VPAGES_ARR.to_le_bytes(),
        );
        write_at(
            &mut buf,
            HIGH_SM + offsets::FSM_REGISTERED_VIRTUAL_PAGES + 8,
            &4u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            HIGH_SM + offsets::FSM_REGISTERED_VIRTUAL_PAGES + 12,
            &4u32.to_le_bytes(),
        );
        write_at(&mut buf, VPAGES_ARR, &0xFFFFu16.to_le_bytes()); // page 0 (root)
        write_at(&mut buf, VPAGES_ARR + 2, &12u16.to_le_bytes()); // page 1 installed at GPU slot 12!

        let mem = SliceMemory::new(HIGH_SM, &buf);
        let meta = read_static_mesh_nanite_header(&mem, MESH).unwrap();
        let states = read_nanite_page_streaming_states(&mem, &meta).unwrap();

        let vpages = read_streaming_manager_resident_virtual_pages(&mem, HIGH_EXE, &meta, &states);
        assert_eq!(vpages, vec![1]);

        let mesh = decode_static_mesh_nanite_ex(&mem, HIGH_EXE, MESH, 0.0).unwrap();
        assert_eq!(mesh.root_pages_decoded, 1);
        assert_eq!(mesh.streamable_pages_decoded, 1);
        // Must pick ONLY the 2-tri FULL_LEAF from GStreamingManager::PendingPages, NOT the 1-tri root parent!
        assert_eq!(mesh.selected_cluster_count, 1);
        assert_eq!(mesh.indices.len() / 3, 2);
    }

    #[test]
    fn has_nanite_data_recognizes_registered_mesh_after_cpu_root_data_release() {
        let mut meta = NaniteResourcesMeta {
            render_data_ptr: 0x10_0000,
            resources_ptr: 0x20_0000,
            root_data_ptr: 0,
            root_data_len: 0, // UE5 FStreamingManager::Add empties RootData on CPU after GPU upload
            streamable_pages_ptr: 0x30_0000,
            streamable_pages_data_ptr: 0x40_0000,
            streamable_pages_size: 65_536,
            streamable_pages_flags: 0,
            hierarchy_nodes_ptr: 0,
            hierarchy_nodes_num: 0,
            hierarchy_root_offsets_ptr: 0,
            hierarchy_root_offsets_num: 0,
            page_streaming_states_ptr: 0x50_0000,
            page_streaming_states_num: 4,
            page_dependencies_ptr: 0,
            page_dependencies_num: 0,
            page_range_lookup_ptr: 0,
            page_range_lookup_num: 0,
            mesh_bounds: NaniteBounds {
                origin: [0.0; 3],
                box_extent: [100.0; 3],
                sphere_radius: 173.2,
            },
            num_root_pages: 1,
            position_precision: 2,
            normal_precision: 0,
            tangent_precision: 0,
            num_input_triangles: 12_000,
            num_clusters: 96,
            num_input_vertices: 8_000,
            num_input_meshes: 1,
            num_input_texcoords: 1,
            resource_flags: 0,
            voxel_materials_mask: 0,
            runtime_resource_id: 7,
            hierarchy_offset: 0,
            root_page_index: 0,
            num_resident_clusters: 32,
            persistent_hash: 0x1234_5678,
        };
        assert!(
            meta.has_nanite_data(),
            "registered Nanite mesh with released CPU RootData must still be detected"
        );
        assert!(!meta.has_resident_root_data());
        meta.streamable_pages_size = 0;
        meta.num_resident_clusters = 0;
        meta.runtime_resource_id = u32::MAX;
        assert!(
            !meta.has_nanite_data(),
            "empty unregistered Nanite::FResources must return false"
        );
    }

    #[test]
    fn ue583_live_disk_page_decodes_zigzag_positions_strip_indices_uvs_and_same_page_vrefs() {
        // Builds a byte-accurate UE 5.8.3 disk page matching NaniteTranscode.usf:
        // 20B FPageDiskHeader (NumVertexRefs=6 > 4, which previously triggered InvalidTexCoordCount),
        // 40B FClusterDiskHeader[2], 16B FPageHeader, 128B 8-stripe SOA FPackedCluster[2],
        // 48B StripBitmask[2], 32B VertexRefBitmask[2], 8B FUVHeader[2], ZigZag Low/Mid bytes,
        // and same-page VertexRefData + PageClusterMap.
        let n = 2usize;
        let page_vrefs = 6u32; // > NANITE_MAX_TEXCOORDS (4) to regress E001!

        let pos_bits = [13u32, 13, 13]; // 2 bytes/value (Low + Mid)
        let pos_prec = 4i32; // 1/16 cm -> PosScale = 1/16
        let pos_prec_enc = (pos_prec - offsets::NANITE_MIN_POSITION_PRECISION) as u32; // 24
        let norm_prec = 8u32; // 1 byte/value (Low only)
        let pos_start_c0 = [160i32, 320, 480]; // [10.0, 20.0, 30.0] cm
        let pos_start_c1 = [0i32, 0, 0];

        // Target quantized positions (all in 0..8192):
        let qpos_c0 = [[16u32, 0, 0], [48, 0, 0], [32, 64, 16]];
        // Expected world pos of c0.v2 = ([160+32, 320+64, 480+16]) / 16 = [12.0, 24.0, 31.0] cm
        let qpos_c1_new = [[0u32, 0, 0], [160, 0, 0], [160, 160, 0]];

        let encode_pos_deltas = |qs: &[[u32; 3]]| -> (Vec<u8>, Vec<u8>) {
            let mut prev = [(1i32 << pos_bits[0]) >> 1; 3];
            let mask = ((1u32 << pos_bits[0]) - 1) as i32;
            let mut lo = Vec::new();
            let mut mid = Vec::new();
            for q in qs {
                for k in 0..3 {
                    let mut d = (q[k] as i32) - (prev[k] & mask);
                    let half = 1i32 << (pos_bits[0] - 1);
                    let modulus = 1i32 << pos_bits[0];
                    if d >= half {
                        d -= modulus;
                    } else if d < -half {
                        d += modulus;
                    }
                    let zz = zigzag_encode(d);
                    lo.push((zz & 0xFF) as u8);
                    mid.push(((zz >> 8) & 0xFF) as u8);
                    prev[k] = prev[k].wrapping_add(d);
                }
            }
            (lo, mid)
        };

        let encode_norm_deltas = |octs: &[[u32; 2]]| -> Vec<u8> {
            let mut prev = [0i32; 2];
            let mut lo = Vec::new();
            for o in octs {
                for k in 0..2 {
                    let d = (o[k] as i32) - prev[k];
                    lo.push((zigzag_encode(d) & 0xFF) as u8);
                    prev[k] += d;
                }
            }
            lo
        };

        let (c0_pos_lo, c0_pos_mid) = encode_pos_deltas(&qpos_c0);
        let c0_nrm_lo = encode_norm_deltas(&[[128, 128], [128, 128], [128, 128]]);
        let (c1_pos_lo, c1_pos_mid) = encode_pos_deltas(&qpos_c1_new);
        let c1_nrm_lo = encode_norm_deltas(&[[128, 128], [128, 128], [128, 128]]);

        let raw_f4_off = offsets::UE58_PAGE_DISK_HEADER_SIZE + n * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
        let cl_base = raw_f4_off + offsets::UE58_PAGE_GPU_HEADER_SIZE;
        let decode_info_off = cl_base + n * offsets::UE58_PACKED_CLUSTER_SIZE;

        let mut disk = vec![0u8; decode_info_off];
        disk[raw_f4_off..raw_f4_off + 4].copy_from_slice(&(n as u32).to_le_bytes());

        // DecodeInfo: 1 FUVHeader (8 bytes) per cluster: bits=0, min=2^19 (decodes to 0.0)
        let c0_decode_info = disk.len() as u32;
        disk.extend_from_slice(&0x0100_0000u32.to_le_bytes());
        disk.extend_from_slice(&0x0100_0000u32.to_le_bytes());
        let c1_decode_info = disk.len() as u32;
        disk.extend_from_slice(&0x0100_0000u32.to_le_bytes());
        disk.extend_from_slice(&0x0100_0000u32.to_le_bytes());

        let c0_idx_off = disk.len() as u32;
        disk.extend_from_slice(&[0u8; 4]);
        let c1_idx_off = disk.len() as u32;
        disk.extend_from_slice(&[0u8; 4]);

        // StripBitmask: 48 B/cluster
        let strip_bm_off = disk.len() as u32;
        let mut c0_strip = [0u8; 48];
        c0_strip[0..4].copy_from_slice(&1u32.to_le_bytes());
        disk.extend_from_slice(&c0_strip);
        let mut c1_strip = [0u8; 48];
        c1_strip[0..4].copy_from_slice(&1u32.to_le_bytes());
        disk.extend_from_slice(&c1_strip);

        // PageClusterMap: entry 0 = (page 0 << 8) | cluster 0
        let pcm_off = disk.len() as u32;
        disk.extend_from_slice(&0u32.to_le_bytes());

        // VertexRefBitmask: 32 B/cluster
        let vref_bm_off = disk.len() as u32;
        disk.extend_from_slice(&[0u8; 32]);
        let mut c1_vbm = [0u8; 32];
        c1_vbm[0..4].copy_from_slice(&(1u32 << 3).to_le_bytes()); // vertex 3 is a ref
        disk.extend_from_slice(&c1_vbm);

        // VertexRefData: page_vrefs bytes of PageClusterIndex + page_vrefs bytes of ZigZag RefVertexIndex
        let vref_data_off = disk.len() as u32;
        let mut vref_buf = vec![0u8; (page_vrefs as usize) * 2];
        vref_buf[0] = 0; // pci = 0 -> (page 0, cluster 0)
        vref_buf[page_vrefs as usize] = zigzag_encode(2) as u8; // ref_v = 2 (c0.v2)
        disk.extend_from_slice(&vref_buf);

        let c0_lo_off = disk.len() as u32;
        disk.extend_from_slice(&c0_pos_lo);
        disk.extend_from_slice(&c0_nrm_lo);
        let c1_lo_off = disk.len() as u32;
        disk.extend_from_slice(&c1_pos_lo);
        disk.extend_from_slice(&c1_nrm_lo);

        let c0_mid_off = disk.len() as u32;
        disk.extend_from_slice(&c0_pos_mid);
        let c1_mid_off = disk.len() as u32;
        disk.extend_from_slice(&c1_pos_mid);
        let hi_off = disk.len() as u32;

        let page_hdr_words = [n as u32, (1 + 8 * n) as u32, page_vrefs, strip_bm_off, vref_bm_off];
        for (i, w) in page_hdr_words.iter().enumerate() {
            disk[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }

        let c0_dh = [
            c0_decode_info,
            c0_idx_off,
            pcm_off,
            vref_data_off,
            c0_lo_off,
            c0_mid_off,
            hi_off,
            0,
            0,
            0,
        ];
        let c1_dh = [
            c1_decode_info,
            c1_idx_off,
            pcm_off,
            vref_data_off,
            c1_lo_off,
            c1_mid_off,
            hi_off,
            1,
            0,
            0,
        ];
        for (ci, dh) in [c0_dh, c1_dh].iter().enumerate() {
            let base = offsets::UE58_PAGE_DISK_HEADER_SIZE + ci * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
            for (i, w) in dh.iter().enumerate() {
                disk[base + i * 4..base + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
        }

        let pack_cluster = |disk: &mut [u8],
                            c: usize,
                            num_verts: u32,
                            num_tris: u32,
                            pos_start: [i32; 3],
                            flags: u32,
                            mat_slot: u32| {
            let mut w = [0u32; 32];
            w[0] = num_verts;
            w[1] = num_tris;
            w[4] = pos_start[0] as u32;
            w[5] = pos_start[1] as u32;
            w[6] = pos_start[2] as u32;
            w[7] = 7u32
                | (pos_prec_enc << 3)
                | (pos_bits[0] << 9)
                | (pos_bits[1] << 14)
                | (pos_bits[2] << 19)
                | (norm_prec << 24);
            w[11] = 100.0f32.to_bits();
            w[16] = 50.0f32.to_bits();
            w[17] = 50.0f32.to_bits();
            w[18] = 50.0f32.to_bits();
            w[19] = flags;
            w[21] = 1u32 << 24; // NumUVs = 1
            w[23] = (mat_slot & 0x3F) | (((num_tris - 1) & 0x7F) << 18);

            for stripe in 0..8 {
                let base = cl_base + (stripe * n + c) * 16;
                for lane in 0..4 {
                    disk[base + lane * 4..base + lane * 4 + 4].copy_from_slice(&w[stripe * 4 + lane].to_le_bytes());
                }
            }
        };
        pack_cluster(
            &mut disk,
            0,
            3,
            1,
            pos_start_c0,
            offsets::NANITE_CLUSTER_FLAG_ROOT_GROUP,
            0,
        );
        pack_cluster(
            &mut disk,
            1,
            4,
            2,
            pos_start_c1,
            offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF,
            1,
        );

        let mut page = vec![0u8; offsets::FFIXUP_CHUNK_HEADER_SIZE];
        page[0..2].copy_from_slice(&offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
        page[6..8].copy_from_slice(&(n as u16).to_le_bytes());
        page.extend_from_slice(&disk);

        // 1. Direct page decode must auto-detect UE 5.8.3 format, select ROOT_LEAF cluster 1,
        //    and resolve vertex 3 via same-page vertex ref to c0.v2 = [12.0, 24.0, 31.0]!
        let decoded = decode_nanite_page(&page, pos_prec, norm_prec as i32, 0.0)
            .expect("UE 5.8.3 disk page must decode without InvalidTexCoordCount");
        assert_eq!(decoded.len(), 1);
        let c1 = &decoded[0];
        assert_eq!(c1.positions.len(), 4);
        assert_eq!(c1.indices, vec![0, 1, 2, 0, 2, 3]);
        assert!((c1.positions[1][0] - 10.0).abs() < 1e-3);
        assert!((c1.positions[2][1] - 10.0).abs() < 1e-3);
        assert!((c1.positions[3][0] - 12.0).abs() < 1e-3, "got {:?}", c1.positions[3]);
        assert!((c1.positions[3][1] - 24.0).abs() < 1e-3, "got {:?}", c1.positions[3]);
        assert!((c1.positions[3][2] - 31.0).abs() < 1e-3, "got {:?}", c1.positions[3]);
        assert_eq!(c1.material_ranges.len(), 1);
        assert_eq!(c1.material_ranges[0].material_slot, 1);

        // 2. End-to-end live-memory decode_static_mesh_nanite_ex must report root_pages_decoded == 1!
        const BASE: u64 = 0x7FF0_0000;
        const MESH: u64 = BASE;
        const RENDER_DATA: u64 = BASE + 0x200;
        const NANITE_RES: u64 = BASE + 0x400;
        const PAGE_STATES: u64 = BASE + 0x600;
        const ROOT_DATA: u64 = BASE + 0x800;
        let mut buf = vec![0u8; 0x2000];
        let write_at = |b: &mut [u8], addr: u64, data: &[u8]| {
            let off = (addr - BASE) as usize;
            b[off..off + data.len()].copy_from_slice(data);
        };
        write_at(
            &mut buf,
            MESH + offsets::USTATIC_MESH_RENDER_DATA,
            &RENDER_DATA.to_le_bytes(),
        );
        write_at(
            &mut buf,
            RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &NANITE_RES.to_le_bytes(),
        );
        write_at(&mut buf, ROOT_DATA, &page);
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA,
            &ROOT_DATA.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8,
            &(page.len() as u32).to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12,
            &(page.len() as u32).to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
            &PAGE_STATES.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION,
            &pos_prec.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION,
            &(norm_prec as i32).to_le_bytes(),
        );
        write_at(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
        write_at(&mut buf, PAGE_STATES + 4, &(page.len() as u32).to_le_bytes());
        write_at(&mut buf, PAGE_STATES + 8, &(disk.len() as u32).to_le_bytes());

        let mem = SliceMemory::new(BASE, &buf);
        let mesh = decode_static_mesh_nanite_ex(&mem, 0, MESH, 0.0)
            .expect("decode_static_mesh_nanite_ex must decode UE 5.8.3 root page");
        assert_eq!(mesh.root_pages_decoded, 1);
        assert_eq!(mesh.selected_cluster_count, 1);
        assert_eq!(mesh.indices.len(), 6);
        assert_eq!(mesh.sections.len(), 1);
        assert_eq!(mesh.sections[0].material_index, 1);
        assert_eq!(mesh.tangents.len(), mesh.positions.len());

        // 3. into_mesh_triangles preserves real unit-length orthogonal UV-aligned tangents.
        let tris = mesh.into_mesh_triangles(RENDER_DATA, 0);
        assert_eq!(tris.tangents.len(), tris.positions.len());
        for (n, t) in tris.normals.iter().zip(&tris.tangents) {
            let len_sq = t[0] * t[0] + t[1] * t[1] + t[2] * t[2];
            assert!((len_sq - 1.0).abs() < 1e-3, "Nanite tangent must be unit length: {t:?}");
            let dot_nt = n[0] * t[0] + n[1] * t[1] + n[2] * t[2];
            assert!(
                dot_nt.abs() < 1e-3,
                "Nanite tangent must be orthogonal to normal: dot={dot_nt}"
            );
            assert!(
                t[3] == 1.0 || t[3] == -1.0,
                "Nanite tangent handedness sign must be +-1: {t:?}"
            );
        }
    }

    #[test]
    fn ue58_curve_clusters_do_not_reject_or_poison_triangle_siblings() {
        // Regression (Stage 3E.1): ASA foliage root pages (BigPalm_SM, Kapok_SM, ...) contain
        // UE 5.8.3 curve clusters — `NumTris == 0` with `NumVerts` curve control points that
        // legitimately exceed `NANITE_MAX_CLUSTER_VERTICES` (256). The old pass-1 gate
        // (`num_verts > 256 || num_tris == 0`) returned `None` for every such cluster, and
        // because foliage root-leaf selection picks the curve cluster, the whole mesh fell
        // back to `Lod0Fallback` (`geometry/strip bounds or vertex-ref bitmask mismatch`).
        // Curve clusters must now decode vertex-only (empty indices, skipped by merge) while
        // triangle siblings in the same page still decode.
        #[derive(Clone, Copy)]
        struct Spec {
            num_verts: u32,
            num_tris: u32,
            flags: u32,
        }
        let build_page = |specs: &[Spec]| -> Vec<u8> {
            let n = specs.len();
            let pos_prec_enc = 24u32; // prec = 24 - 20 = 4 (scale 1/16)
            let raw_f4_off = offsets::UE58_PAGE_DISK_HEADER_SIZE + n * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
            let cl_base = raw_f4_off + offsets::UE58_PAGE_GPU_HEADER_SIZE;
            let packed_end = cl_base + n * offsets::UE58_PACKED_CLUSTER_SIZE;
            let mut disk = vec![0u8; packed_end];
            disk[raw_f4_off..raw_f4_off + 4].copy_from_slice(&(n as u32).to_le_bytes());

            // DecodeInfo: one 8-byte FUVHeader per cluster (bits=8, min=0).
            let decode_info_off = disk.len() as u32;
            for _ in 0..n {
                disk.extend_from_slice(&8u32.to_le_bytes());
                disk.extend_from_slice(&8u32.to_le_bytes());
            }
            // Index data: 16 zero bytes per cluster.
            let mut dh_index = Vec::with_capacity(n);
            for _ in 0..n {
                dh_index.push(disk.len() as u32);
                disk.extend_from_slice(&[0u8; 16]);
            }
            // Strip bitmasks: 48 B/cluster; cluster 1 (triangle) starts its strip at tri 0.
            let strip_off = disk.len() as u32;
            for c in 0..n {
                let mut bm = [0u8; offsets::UE58_STRIP_BITMASK_STRIDE];
                if specs[c].num_tris > 0 {
                    bm[0..4].copy_from_slice(&1u32.to_le_bytes());
                }
                disk.extend_from_slice(&bm);
            }
            // Vertex-ref bitmasks: 32 B/cluster, all-zero (no refs).
            let vref_bm_off = disk.len() as u32;
            disk.extend_from_slice(&vec![0u8; n * offsets::UE58_VERTEX_REF_BITMASK_STRIDE]);
            // LMH low streams: 7 bytes/vert (pos 3x1B + normal 2x1B + UV0 2x1B at 8-bit
            // precisions, all zero -> zigzag 0 -> finite positions). Mid/high unused (bpv=1).
            let mut dh_low = Vec::with_capacity(n);
            for sp in specs {
                dh_low.push(disk.len() as u32);
                disk.extend_from_slice(&vec![0u8; 7 * sp.num_verts as usize]);
            }

            let raw_float4s = ((disk.len() - raw_f4_off) / 16) as u32;
            let page_hdr = [n as u32, raw_float4s, 0, strip_off, vref_bm_off];
            for (i, w) in page_hdr.iter().enumerate() {
                disk[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            for (c, sp) in specs.iter().enumerate() {
                let dh = [
                    decode_info_off + 8 * c as u32,
                    dh_index[c],
                    vref_bm_off,
                    vref_bm_off,
                    dh_low[c],
                    dh_low[c],
                    dh_low[c],
                    0,
                    0,
                    0,
                ];
                let base = offsets::UE58_PAGE_DISK_HEADER_SIZE + c * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
                for (i, w) in dh.iter().enumerate() {
                    disk[base + i * 4..base + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
                }
                let mut w = [0u32; 32];
                w[0] = sp.num_verts;
                w[1] = sp.num_tris;
                w[7] = (pos_prec_enc << 3) | (8 << 9) | (8 << 14) | (8 << 19) | (8 << 24);
                w[11] = 100.0f32.to_bits();
                w[19] = sp.flags;
                w[21] = 1 << 24; // NumUVs = 1, no tangents, color mode 0
                if sp.num_tris > 0 {
                    w[23] = ((sp.num_tris - 1) & 0x7F) << 18;
                }
                for stripe in 0..8 {
                    let b = cl_base + (stripe * n + c) * 16;
                    for lane in 0..4 {
                        disk[b + lane * 4..b + lane * 4 + 4].copy_from_slice(&w[stripe * 4 + lane].to_le_bytes());
                    }
                }
            }
            disk
        };

        const ROOT_GROUP: u32 = offsets::NANITE_CLUSTER_FLAG_ROOT_GROUP;
        const FULL_LEAF: u32 = offsets::NANITE_CLUSTER_FLAG_FULL_LEAF;

        // Mixed page: 300-vert curve cluster (>256 cap), 1-triangle leaf, 10-vert curve.
        let page = build_page(&[
            Spec {
                num_verts: 300,
                num_tris: 0,
                flags: FULL_LEAF,
            },
            Spec {
                num_verts: 3,
                num_tris: 1,
                flags: FULL_LEAF,
            },
            Spec {
                num_verts: 10,
                num_tris: 0,
                flags: ROOT_GROUP,
            },
        ]);
        let decoded = decode_nanite_page(&page, 4, 8, 0.0).expect("mixed curve/triangle page must decode");
        assert_eq!(
            decoded.len(),
            2,
            "both FULL_LEAF clusters (curve + triangle) must decode: {decoded:?}"
        );
        let curve = decoded
            .iter()
            .find(|cl| cl.positions.len() == 300)
            .expect("curve cluster must decode");
        assert!(
            curve.indices.is_empty(),
            "curve cluster must be vertex-only: {:?}",
            curve.indices
        );
        assert!(curve.positions.iter().all(|p| p.iter().all(|v| v.is_finite())));
        let tri = decoded
            .iter()
            .find(|cl| cl.positions.len() == 3)
            .expect("triangle cluster must decode");
        assert_eq!(tri.indices, vec![0, 1, 2]);
        // Merge must skip the index-less curve cluster and keep the triangle geometry.
        let mesh = merge_clusters_to_mesh(&decoded);
        assert_eq!(mesh.positions.len(), 3);
        assert_eq!(mesh.indices, vec![0, 1, 2]);

        // All-curve page (palm/kapok root-page shape): must decode vertex-only instead of
        // being dropped as `None` by the old verts>256 / tris==0 gate.
        let curve_only = build_page(&[Spec {
            num_verts: 300,
            num_tris: 0,
            flags: FULL_LEAF,
        }]);
        let decoded = decode_nanite_page(&curve_only, 4, 8, 0.0).expect("curve-only page must decode");
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].positions.len(), 300);
        assert!(decoded[0].indices.is_empty());
    }

    #[test]
    fn ue58_cluster_kind_matches_cue4parse_curve_voxel_semantics() {
        // CUE4Parse FCluster (UE 5.8): bCurve = NumCurves > 0;
        // bVoxel = NumTris == 0 && NumCurves == 0 (curve/voxel mutually exclusive).
        assert_eq!(ue58_cluster_kind(7, 0), Ue58ClusterKind::Triangle);
        assert_eq!(ue58_cluster_kind(0, 3), Ue58ClusterKind::Curve);
        assert_eq!(ue58_cluster_kind(0, 0), Ue58ClusterKind::Voxel);
        // BigPalm/Kapok root-page shape: NumTris==0, NumCurves==0, PosBits==0 -> Voxel.
        assert_eq!(ue58_cluster_kind(0, 0), Ue58ClusterKind::Voxel);
    }

    #[test]
    fn ue58_packed_cluster_unpacks_stripe6_curve_and_voxel_words() {
        let mut w = [0u32; 32];
        w[24] = 0x123 | (7 << 22); // ExtendedDataOffset=0x123, Num=7
        w[25] = 0x456 | (3 << 22); // BrickDataOffset=0x456, Num=3
                                   // NumCurves=5, NumPointsPerCurve=4, CurveRadiusScale bits=480 (-> f16 1.0),
                                   // CurveRadiusBits=9, bHasCurveRadius=1.
        w[26] = 5 | (4 << 8) | (480 << 16) | (9 << 26) | (1 << 30);
        w[27] = 0x3E00 | (0x67D0 << 16); // f16 1.5 | f16 2000.0
        let (_hdr, ex) = unpack_ue58_cluster(w, 4, 8);
        assert_eq!(ex.extended_data_offset, 0x123);
        assert_eq!(ex.extended_data_num, 7);
        assert_eq!(ex.brick_data_offset, 0x456);
        assert_eq!(ex.brick_data_num, 3);
        assert_eq!(ex.num_curves, 5);
        assert_eq!(ex.num_points_per_curve, 4);
        assert!(
            (ex.curve_radius_scale - 1.0).abs() < 1e-6,
            "scale={}",
            ex.curve_radius_scale
        );
        assert_eq!(ex.curve_radius_bits, 9);
        assert!(ex.has_curve_radius);
        assert!((ex.parent_lod_error - 1.5).abs() < 1e-3);
        assert!((ex.parent_sphere_bound_radius - 2000.0).abs() < 1.0);

        // Voxel word shape (BigPalm root): no curves -> no curve radius even if bit set.
        let mut w2 = [0u32; 32];
        w2[26] = 1 << 30;
        let (_h2, ex2) = unpack_ue58_cluster(w2, 4, 8);
        assert_eq!(ex2.num_curves, 0);
        assert!(!ex2.has_curve_radius);
    }

    #[test]
    fn ue58_brick_parse_matches_cue4parse_fbbrick_layout() {
        // FBrick (20B): ReverseBrickBits u64 | z u32 | w u32 | VertOffset|BoneIndex u32.
        let mut b = vec![0u8; 20];
        b[0..8].copy_from_slice(&0b1011u64.to_le_bytes()); // 3 occupied cells
        let z: u32 = 0 | (1 << 2) | (2 << 4) | (7 << 6) | (9 << 25); // max=(1,2,3), start=(7,9 unconstrained lo)
        let w: u32 = 11 << 12; // start_z = 11
        b[8..12].copy_from_slice(&z.to_le_bytes());
        b[12..16].copy_from_slice(&w.to_le_bytes());
        b[16..20].copy_from_slice(&(5u32 | (2 << 16)).to_le_bytes());
        let brick = Ue58Brick::parse(&b).expect("20B brick must parse");
        assert_eq!(brick.reverse_brick_bits, 0b1011);
        assert_eq!(brick.occupied_count(), 3);
        assert_eq!(brick.brick_max, [1, 2, 3]);
        assert_eq!(brick.start_pos[0], 7);
        assert_eq!(brick.start_pos[1], 9);
        assert_eq!(brick.start_pos[2], 11);
        assert_eq!(brick.vert_offset, 5);
        assert_eq!(brick.bone_index, 2);
        // Truncated brick fails closed.
        assert!(Ue58Brick::parse(&b[..19]).is_none());
        assert!(Ue58Brick::parse(&[]).is_none());
    }

    #[test]
    fn ue58_voxel_page_decodes_vertex_only_and_bricks_parse_fail_closed() {
        // Minimal UE58 page: 1 voxel cluster (NumTris=0, NumCurves=0, PosBits=0,
        // NumVerts=3) + one appended 20B brick with 3 occupied cells.
        // Layout mirrors `ue58_curve_clusters_do_not_reject...` builder.
        let n = 1usize;
        let raw_f4_off = offsets::UE58_PAGE_DISK_HEADER_SIZE + n * offsets::UE58_CLUSTER_DISK_HEADER_SIZE;
        let cl_base = raw_f4_off + offsets::UE58_PAGE_GPU_HEADER_SIZE;
        let packed_end = cl_base + n * offsets::UE58_PACKED_CLUSTER_SIZE;
        let brick_blob_off = packed_end; // immediately after FPackedCluster SOA
        let brick_dword_off = ((brick_blob_off - raw_f4_off) / 4) as u32;
        let mut disk = vec![0u8; packed_end];
        disk[raw_f4_off..raw_f4_off + 4].copy_from_slice(&(n as u32).to_le_bytes());
        // Brick blob: 3 occupied cells, vert_offset 0.
        let mut brick = vec![0u8; 20];
        brick[0..8].copy_from_slice(&0b111u64.to_le_bytes());
        disk.extend_from_slice(&brick);
        // DecodeInfo (8B) + index (16B) + strip bitmask (48B) + vref bitmask (32B).
        let decode_info_off = disk.len() as u32;
        disk.extend_from_slice(&8u32.to_le_bytes());
        disk.extend_from_slice(&8u32.to_le_bytes());
        let dh_index = disk.len() as u32;
        disk.extend_from_slice(&[0u8; 16]);
        let strip_off = disk.len() as u32;
        disk.extend_from_slice(&vec![0u8; 48]);
        let vref_bm_off = disk.len() as u32;
        disk.extend_from_slice(&vec![0u8; 32]);
        // LMH low: PosBits=0 -> 0 pos bytes; normal 2B + UV0 2B per vert (=4B x 3).
        let dh_low = disk.len() as u32;
        disk.extend_from_slice(&vec![0u8; 4 * 3]);
        let raw_float4s = ((disk.len() - raw_f4_off) / 16) as u32;
        for (i, v) in [n as u32, raw_float4s, 0, strip_off, vref_bm_off].iter().enumerate() {
            disk[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        let dh = [
            decode_info_off,
            dh_index,
            vref_bm_off,
            vref_bm_off,
            dh_low,
            dh_low,
            dh_low,
            0,
            0,
            0,
        ];
        let base = offsets::UE58_PAGE_DISK_HEADER_SIZE;
        for (i, v) in dh.iter().enumerate() {
            disk[base + i * 4..base + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        let mut w = [0u32; 32];
        w[0] = 3; // NumVerts = 3 (occupied cells)
        w[1] = 0; // NumTris = 0
        w[7] = (24 << 3) | (8 << 24); // PosPrecision enc, PosBits all 0, NormalPrecision 8
        w[19] = offsets::NANITE_CLUSTER_FLAG_FULL_LEAF;
        w[21] = 1 << 24; // NumUVs=1
        w[25] = brick_dword_off | (1 << 22); // BrickDataNum=1
        for stripe in 0..8 {
            let b = cl_base + (stripe * n) * 16;
            for lane in 0..4 {
                disk[b + lane * 4..b + lane * 4 + 4].copy_from_slice(&w[stripe * 4 + lane].to_le_bytes());
            }
        }

        // Bricks parse from the real dword offset; fail-closed on OOB/huge counts.
        let bricks = parse_ue58_bricks(&disk, raw_f4_off, brick_dword_off, 1);
        assert_eq!(bricks.len(), 1);
        assert_eq!(bricks[0].occupied_count(), 3);
        assert!(parse_ue58_bricks(&disk, raw_f4_off, 999_999, 1).is_empty());
        // Huge declared count is capped to bricks actually present in the page bytes.
        let present = (disk.len() - brick_blob_off) / offsets::UE58_FBRICK_SIZE;
        assert_eq!(
            parse_ue58_bricks(&disk, raw_f4_off, brick_dword_off, 1_000_000).len(),
            present
        );

        // Page decodes vertex-only (fail-closed tessellation): no indices, finite verts,
        // and merge yields zero triangles rather than fabricated voxel quads.
        let decoded = decode_nanite_page(&disk, 4, 8, 0.0).expect("voxel page must decode");
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].positions.len(), 3);
        assert!(decoded[0].indices.is_empty());
        assert!(decoded[0].positions.iter().all(|p| p.iter().all(|v| v.is_finite())));
        let mesh = merge_clusters_to_mesh(&decoded);
        assert!(mesh.indices.is_empty());

        // Corrupt brick offset in the packed cluster -> cluster skipped fail-closed,
        // no panic, no fabricated geometry (page still parses).
        let mut bad = disk.clone();
        let w25_off = cl_base + (6 * n) * 16 + 4; // stripe 6 lane 1 = w[25]
        bad[w25_off..w25_off + 4].copy_from_slice(&(999_999u32 | (1 << 22)).to_le_bytes());
        let decoded_bad = decode_nanite_page(&bad, 4, 8, 0.0).expect("bad-brick page must not panic");
        assert!(
            decoded_bad.is_empty(),
            "OOB brick blob must skip the voxel cluster: {decoded_bad:?}"
        );
    }

    #[test]
    fn budgeted_fixup_hierarchy_cut_enforces_triangle_budget_with_zero_holes_or_overlap() {
        use std::cell::RefCell;

        // Helper to build a synthetic cluster with `tri_count` triangles (<= 128).
        let make_cluster = |tri_count: usize, lod_error: f32, flags: u32, x_offset: u32| -> SynthClusterSpec {
            let mut q_positions = Vec::with_capacity(tri_count + 2);
            let mut normals = Vec::with_capacity(tri_count + 2);
            let mut q_uv0 = Vec::with_capacity(tri_count + 2);
            let mut triangles = Vec::with_capacity(tri_count);
            for v in 0..(tri_count + 2) {
                q_positions.push([x_offset + (v as u32 % 16) * 2, (v as u32 / 16) * 2, (v as u32 % 2) * 2]);
                normals.push([0.0, 0.0, 1.0]);
                q_uv0.push([v as u32 % 8, v as u32 / 8]);
            }
            for t in 0..tri_count {
                triangles.push([0, (t + 1) as u32, (t + 2) as u32]);
            }
            SynthClusterSpec {
                pos_start: [0, 0, 0],
                pos_precision: 2,
                pos_bits: [8, 8, 8],
                q_positions,
                normal_bits: 6,
                normals,
                tangent_bits: 0,
                tangent_angles: None,
                uv0_range: UvRange {
                    min: [0, 0],
                    gap_start: [0, 0],
                    gap_length: [0, 0],
                    precision: 4,
                    num_bits: [4, 4],
                },
                q_uv0,
                uv1_range: None,
                q_uv1: None,
                triangles,
                use_strip: false,
                bits_per_index: 7,
                lod_error,
                edge_length: 1.0,
                flags,
                material_encoding: 0,
                material_table_entries: Vec::new(),
                extra_uv_channels: Vec::new(),
            }
        };

        // Helper to prepend an exact binary-verified UE 5.8.3 FFixupChunk header + payload to a synthetic disk page.
        // Payload order (`ArkAscended.exe` 0x0349C4E0 / `FFixupChunk::GetSize` 0x0349E230):
        //   FHeader(24B) | GroupFixup(16B) | PartFixup(12B) | ParentFixup(10B) | ClusterIndices(1B)
        let wrap_with_fixup = |disk_page: &[u8],
                               num_clusters: u16,
                               group_fixups: &[(u32, u32, u16, u16, u16, u16)],
                               part_fixups: &[(u16, u8, u8)],
                               parent_fixups: &[(u16, u16, u16, u16, u16)],
                               cluster_indices: &[u8]|
         -> Vec<u8> {
            let mut out = vec![0u8; offsets::FFIXUP_CHUNK_HEADER_SIZE];
            out[0..2].copy_from_slice(&offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
            out[2..4].copy_from_slice(&(group_fixups.len() as u16).to_le_bytes());
            out[4..6].copy_from_slice(&(part_fixups.len() as u16).to_le_bytes());
            out[6..8].copy_from_slice(&num_clusters.to_le_bytes());
            out[12..16].copy_from_slice(&(parent_fixups.len() as u32).to_le_bytes());
            out[16..20].copy_from_slice(&0u32.to_le_bytes()); // num_hierarchy_locations
            out[20..24].copy_from_slice(&(cluster_indices.len() as u32).to_le_bytes());
            for &(prk, flags, fpart, npart, fpar, npar) in group_fixups {
                out.extend_from_slice(&prk.to_le_bytes());
                out.extend_from_slice(&flags.to_le_bytes());
                out.extend_from_slice(&fpart.to_le_bytes());
                out.extend_from_slice(&npart.to_le_bytes());
                out.extend_from_slice(&fpar.to_le_bytes());
                out.extend_from_slice(&npar.to_le_bytes());
            }
            for &(page_idx, start_cl, leaf_cnt) in part_fixups {
                out.extend_from_slice(&page_idx.to_le_bytes());
                out.push(start_cl);
                out.push(leaf_cnt);
                out.extend_from_slice(&0u32.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
            }
            for &(page_idx, part_page_idx, part_idx, num_ci, first_ci) in parent_fixups {
                out.extend_from_slice(&page_idx.to_le_bytes());
                out.extend_from_slice(&part_page_idx.to_le_bytes());
                out.extend_from_slice(&part_idx.to_le_bytes());
                out.extend_from_slice(&num_ci.to_le_bytes());
                out.extend_from_slice(&first_ci.to_le_bytes());
            }
            out.extend_from_slice(cluster_indices);
            out.extend_from_slice(disk_page);
            out
        };

        // 3-page DAG:
        // - Page 0 (root): 2 coarse clusters × 64 tris = 128 tris (lod_error=10.0)
        // - Page 1 (mid):  8 clusters × 64 tris = 512 tris (lod_error=3.0),
        //                  2 GroupFixups each replacing 1 root cluster with 4 mid clusters (+192 tris each)
        // - Page 2 (fine): 16 clusters × 64 tris = 1,024 tris (lod_error=0.5),
        //                  4 GroupFixups each replacing 2 mid clusters with 4 fine clusters (+128 tris each)
        // Helper to assign UE 5.8.3 FPackedCluster::GroupIndex (w[3] >> 16) in SOA stripe 0
        // so all clusters belonging to the same FClusterGroupPart share their exact GroupIndex.
        let set_cluster_group_indices = |disk: &mut [u8], num_clusters: usize, group_size: usize| {
            let raw_f4_off = offsets::FPAGE_DISK_HEADER_SIZE + num_clusters * offsets::FCLUSTER_DISK_HEADER_SIZE;
            for c in 0..num_clusters {
                let gid = (c / group_size) as u32;
                let w3_off = raw_f4_off + c * 16 + 12;
                disk[w3_off..w3_off + 4].copy_from_slice(&(gid << 16).to_le_bytes());
            }
        };

        let p0_specs: Vec<_> = (0..2)
            .map(|i| make_cluster(64, 10.0, offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF, i * 4))
            .collect();
        let p0_disk = build_synthetic_nanite_page(false, &p0_specs);
        let page0 = wrap_with_fixup(&p0_disk, 2, &[], &[], &[], &[]);

        let p1_specs: Vec<_> = (0..8).map(|i| make_cluster(64, 3.0, 0, i * 4)).collect();
        let mut p1_disk = build_synthetic_nanite_page(false, &p1_specs);
        set_cluster_group_indices(&mut p1_disk, 8, 4);
        // FPageRangeKey: bit 30 (HasStreamingPages) | (start << 5) | count
        let prk_p1 = (1u32 << 30) | (1u32 << 5) | 1u32;
        let page1 = wrap_with_fixup(
            &p1_disk,
            8,
            &[
                (prk_p1, 0, 0, 1, 0, 1), // group 0: part 0 (p1[0..4]) replaces parent 0 (p0[0])
                (prk_p1, 0, 1, 1, 1, 1), // group 1: part 1 (p1[4..8]) replaces parent 1 (p0[1])
            ],
            &[(1, 0, 4), (1, 4, 4)],
            &[(0, 1, 0, 1, 0), (0, 1, 1, 1, 1)],
            &[0, 1],
        );

        let p2_specs: Vec<_> = (0..16)
            .map(|i| make_cluster(64, 0.5, offsets::NANITE_CLUSTER_FLAG_FULL_LEAF, i * 2))
            .collect();
        let mut p2_disk = build_synthetic_nanite_page(false, &p2_specs);
        set_cluster_group_indices(&mut p2_disk, 16, 4);
        let prk_p2 = (1u32 << 30) | (1u32 << 5) | 2u32; // requires pages 1..=2
        let page2 = wrap_with_fixup(
            &p2_disk,
            16,
            &[
                (prk_p2, 0, 0, 1, 0, 1), // p2[0..4] replaces p1[0, 1]
                (prk_p2, 0, 1, 1, 1, 1), // p2[4..8] replaces p1[2, 3]
                (prk_p2, 0, 2, 1, 2, 1), // p2[8..12] replaces p1[4, 5]
                (prk_p2, 0, 3, 1, 3, 1), // p2[12..16] replaces p1[6, 7]
            ],
            &[(2, 0, 4), (2, 4, 4), (2, 8, 4), (2, 12, 4)],
            &[(1, 2, 0, 2, 0), (1, 2, 1, 2, 2), (1, 2, 2, 2, 4), (1, 2, 3, 2, 6)],
            &[0, 1, 2, 3, 4, 5, 6, 7],
        );

        // Sanity-check ParsedFixupChunk & page_range_key_is_resident directly.
        let parsed1 = ParsedFixupChunk::parse(&page1).expect("page1 fixup must parse");
        assert_eq!(parsed1.group_fixups.len(), 2);
        assert_eq!(parsed1.part_fixups.len(), 2);
        assert_eq!(parsed1.parent_fixups.len(), 2);
        assert_eq!(parsed1.cluster_indices, vec![0, 1]);
        let mut resident = BTreeSet::new();
        resident.insert(0u32);
        assert!(!page_range_key_is_resident(prk_p1, &[], 1, &|p| resident.contains(&p)));
        resident.insert(1u32);
        assert!(page_range_key_is_resident(prk_p1, &[], 1, &|p| resident.contains(&p)));
        assert!(!page_range_key_is_resident(prk_p2, &[], 1, &|p| resident.contains(&p)));
        resident.insert(2u32);
        assert!(page_range_key_is_resident(prk_p2, &[], 1, &|p| resident.contains(&p)));

        // Lay out UStaticMesh -> FStaticMeshRenderData -> Nanite::FResources in SliceMemory.
        const BASE: u64 = 0x7FF2_0000;
        const MESH: u64 = BASE;
        const RENDER_DATA: u64 = BASE + 0x200;
        const NANITE_RES: u64 = BASE + 0x400;
        const PAGE_STATES: u64 = BASE + 0x600;
        const PAGE_DEPS_ARR: u64 = BASE + 0x700;
        const ROOT_DATA: u64 = BASE + 0x800;

        let mut buf = vec![0u8; 0x8000];
        let write_at = |b: &mut [u8], addr: u64, data: &[u8]| {
            let off = (addr - BASE) as usize;
            b[off..off + data.len()].copy_from_slice(data);
        };
        write_at(
            &mut buf,
            MESH + offsets::USTATIC_MESH_RENDER_DATA,
            &RENDER_DATA.to_le_bytes(),
        );
        write_at(
            &mut buf,
            RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &NANITE_RES.to_le_bytes(),
        );
        write_at(&mut buf, ROOT_DATA, &page0);
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA,
            &ROOT_DATA.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8,
            &(page0.len() as u32).to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12,
            &(page0.len() as u32).to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
            &PAGE_STATES.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
            &3u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
            &3u32.to_le_bytes(),
        );
        // PageDependencies array (TArray<uint16>): [0 (for page 1), 1 (for page 2)]
        write_at(&mut buf, PAGE_DEPS_ARR, &0u16.to_le_bytes());
        write_at(&mut buf, PAGE_DEPS_ARR + 2, &1u16.to_le_bytes());
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_DEPENDENCIES,
            &PAGE_DEPS_ARR.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_DEPENDENCIES + 8,
            &2u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_DEPENDENCIES + 12,
            &2u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION,
            &2i32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION,
            &0i32.to_le_bytes(),
        );

        // Write 3 FPageStreamingState entries (20 bytes each):
        //   0: bulk_off=0, bulk_size=page0.len(), page_size=p0_disk.len(), deps_start=0, deps_num=0
        //   1: bulk_off=0, bulk_size=page1.len(), page_size=p1_disk.len(), deps_start=0, deps_num=1
        //   2: bulk_off=page1.len(), bulk_size=page2.len(), page_size=p2_disk.len(), deps_start=1, deps_num=1
        let write_state = |b: &mut [u8], idx: u64, off: u32, bsz: u32, psz: u32, ds: u32, dn: u16| {
            let a = PAGE_STATES + idx * offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
            write_at(b, a, &off.to_le_bytes());
            write_at(b, a + 4, &bsz.to_le_bytes());
            write_at(b, a + 8, &psz.to_le_bytes());
            write_at(b, a + 12, &ds.to_le_bytes());
            write_at(b, a + 16, &dn.to_le_bytes());
        };
        write_state(&mut buf, 0, 0, page0.len() as u32, p0_disk.len() as u32, 0, 0);
        write_state(&mut buf, 1, 0, page1.len() as u32, p1_disk.len() as u32, 0, 1);
        write_state(
            &mut buf,
            2,
            page1.len() as u32,
            page2.len() as u32,
            p2_disk.len() as u32,
            1,
            1,
        );

        let mem = SliceMemory::new(BASE, &buf);

        // Case 1: Budget = 128 tris -> stays at root (128 tris), fetches 0 streaming pages!
        let fetched = RefCell::new(Vec::<u32>::new());
        let cut_root = decode_static_mesh_nanite_budgeted(&mem, 0, MESH, 0.0, 128, |pi, _| {
            fetched.borrow_mut().push(pi);
            match pi {
                1 => Some(page1.clone()),
                2 => Some(page2.clone()),
                _ => None,
            }
        })
        .expect("root-budget cut must succeed");
        assert_eq!(cut_root.indices.len() / 3, 128);
        assert_eq!(cut_root.selected_cluster_count, 2);
        assert_eq!(cut_root.streamable_pages_decoded, 0);
        assert!(
            fetched.borrow().is_empty(),
            "must not read streaming pages when root already fills budget"
        );

        // Case 2: Budget = 320 tris -> fetches ONLY page 1, refines 1 root cluster into 4 mid clusters
        // (1 root cluster 64 tris + 4 mid clusters 256 tris = 320 tris, zero overlap, zero holes).
        fetched.borrow_mut().clear();
        let cut_mid = decode_static_mesh_nanite_budgeted(&mem, 0, MESH, 0.0, 320, |pi, _| {
            fetched.borrow_mut().push(pi);
            match pi {
                1 => Some(page1.clone()),
                2 => Some(page2.clone()),
                _ => None,
            }
        })
        .expect("mid-budget cut must succeed");
        assert_eq!(cut_mid.indices.len() / 3, 320);
        assert_eq!(cut_mid.selected_cluster_count, 5);
        assert_eq!(cut_mid.streamable_pages_decoded, 1);
        assert_eq!(*fetched.borrow(), vec![1], "must stop early before fetching page 2");

        // Case 3: Budget = 640 tris -> fetches page 1 + page 2, upgrades all of page 1 (512 tris) +
        // 1 fine group from page 2 (+128 tris = 640 tris), strictly <= budget, zero overlap!
        fetched.borrow_mut().clear();
        let cut_hybrid = decode_static_mesh_nanite_budgeted(&mem, 0, MESH, 0.0, 640, |pi, _| {
            fetched.borrow_mut().push(pi);
            match pi {
                1 => Some(page1.clone()),
                2 => Some(page2.clone()),
                _ => None,
            }
        })
        .expect("hybrid-budget cut must succeed");
        assert_eq!(cut_hybrid.indices.len() / 3, 640);
        assert_eq!(cut_hybrid.selected_cluster_count, 10);
        assert_eq!(cut_hybrid.streamable_pages_decoded, 2);

        // Case 4: Near budget 16_384 -> full 1,024-tri leaf cut (page 2 completely supersedes
        // page 1 with zero parent/child overlap, so only 1 streaming page remains in the cut).
        let cut_full = decode_static_mesh_nanite_budgeted(&mem, 0, MESH, 0.0, 16_384, |pi, _| match pi {
            1 => Some(page1.clone()),
            2 => Some(page2.clone()),
            _ => None,
        })
        .expect("full-budget cut must succeed");
        assert_eq!(cut_full.indices.len() / 3, 1_024);
        assert_eq!(cut_full.selected_cluster_count, 16);
        assert_eq!(cut_full.streamable_pages_decoded, 1);
    }

    // ---------------------------------------------------------------------------
    // Stage 3H.3: voxel/curve root page must descend to streamable triangle leaf pages
    // (live `BigPalm_SM`/`Kapok_SM`/`UmbrellaTree_SM` = `zero_output_tris:decoded_clusters=1`)
    // ---------------------------------------------------------------------------

    const S3H_BASE: u64 = 0x7FF3_0000;
    const S3H_MESH: u64 = S3H_BASE;

    fn s3h_make_cluster(tri_count: usize, lod_error: f32, flags: u32, x_offset: u32) -> SynthClusterSpec {
        let nverts = if tri_count == 0 { 3 } else { tri_count + 2 };
        let mut q_positions = Vec::with_capacity(nverts);
        let mut normals = Vec::with_capacity(nverts);
        let mut q_uv0 = Vec::with_capacity(nverts);
        for v in 0..nverts {
            q_positions.push([x_offset + (v as u32 % 16) * 2, (v as u32 / 16) * 2, (v as u32 % 2) * 2]);
            normals.push([0.0, 0.0, 1.0]);
            q_uv0.push([v as u32 % 8, v as u32 / 8]);
        }
        let triangles = (0..tri_count).map(|t| [0, (t + 1) as u32, (t + 2) as u32]).collect();
        SynthClusterSpec {
            pos_start: [0, 0, 0],
            pos_precision: 2,
            pos_bits: [8, 8, 8],
            q_positions,
            normal_bits: 6,
            normals,
            tangent_bits: 0,
            tangent_angles: None,
            uv0_range: UvRange {
                min: [0, 0],
                gap_start: [0, 0],
                gap_length: [0, 0],
                precision: 4,
                num_bits: [4, 4],
            },
            q_uv0,
            uv1_range: None,
            q_uv1: None,
            triangles,
            use_strip: false,
            bits_per_index: 7,
            lod_error,
            edge_length: 1.0,
            flags,
            material_encoding: 0,
            material_table_entries: Vec::new(),
            extra_uv_channels: Vec::new(),
        }
    }

    fn s3h_wrap_with_fixup(
        disk_page: &[u8],
        num_clusters: u16,
        group_fixups: &[(u32, u32, u16, u16, u16, u16)],
        part_fixups: &[(u16, u8, u8)],
        parent_fixups: &[(u16, u16, u16, u16, u16)],
        cluster_indices: &[u8],
    ) -> Vec<u8> {
        let mut out = vec![0u8; offsets::FFIXUP_CHUNK_HEADER_SIZE];
        out[0..2].copy_from_slice(&offsets::NANITE_FIXUP_MAGIC.to_le_bytes());
        out[2..4].copy_from_slice(&(group_fixups.len() as u16).to_le_bytes());
        out[4..6].copy_from_slice(&(part_fixups.len() as u16).to_le_bytes());
        out[6..8].copy_from_slice(&num_clusters.to_le_bytes());
        out[12..16].copy_from_slice(&(parent_fixups.len() as u32).to_le_bytes());
        out[20..24].copy_from_slice(&(cluster_indices.len() as u32).to_le_bytes());
        for &(prk, flags, fpart, npart, fpar, npar) in group_fixups {
            out.extend_from_slice(&prk.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&fpart.to_le_bytes());
            out.extend_from_slice(&npart.to_le_bytes());
            out.extend_from_slice(&fpar.to_le_bytes());
            out.extend_from_slice(&npar.to_le_bytes());
        }
        for &(page_idx, start_cl, leaf_cnt) in part_fixups {
            out.extend_from_slice(&page_idx.to_le_bytes());
            out.push(start_cl);
            out.push(leaf_cnt);
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        for &(page_idx, part_page_idx, part_idx, num_ci, first_ci) in parent_fixups {
            out.extend_from_slice(&page_idx.to_le_bytes());
            out.extend_from_slice(&part_page_idx.to_le_bytes());
            out.extend_from_slice(&part_idx.to_le_bytes());
            out.extend_from_slice(&num_ci.to_le_bytes());
            out.extend_from_slice(&first_ci.to_le_bytes());
        }
        out.extend_from_slice(cluster_indices);
        out.extend_from_slice(disk_page);
        out
    }

    fn s3h_set_cluster_group_indices(disk: &mut [u8], num_clusters: usize, group_size: usize) {
        let raw_f4_off = offsets::FPAGE_DISK_HEADER_SIZE + num_clusters * offsets::FCLUSTER_DISK_HEADER_SIZE;
        for c in 0..num_clusters {
            let gid = (c / group_size) as u32;
            let w3_off = raw_f4_off + c * 16 + 12;
            disk[w3_off..w3_off + 4].copy_from_slice(&(gid << 16).to_le_bytes());
        }
    }

    /// Lays out `UStaticMesh -> RenderData -> Nanite::FResources` in a flat buffer whose
    /// `RootData` holds `root` (page 0) and whose streaming pages are supplied by the loader.
    fn s3h_layout(root: &[u8], streaming_lens: &[usize]) -> Vec<u8> {
        const RENDER_DATA: u64 = S3H_BASE + 0x200;
        const NANITE_RES: u64 = S3H_BASE + 0x400;
        const PAGE_STATES: u64 = S3H_BASE + 0x600;
        const PAGE_DEPS_ARR: u64 = S3H_BASE + 0x700;
        const ROOT_DATA: u64 = S3H_BASE + 0x800;
        let total_pages = 1 + streaming_lens.len() as u32;
        let mut buf = vec![0u8; 0x10000];
        let write_at = |b: &mut [u8], addr: u64, data: &[u8]| {
            let off = (addr - S3H_BASE) as usize;
            b[off..off + data.len()].copy_from_slice(data);
        };
        write_at(
            &mut buf,
            S3H_MESH + offsets::USTATIC_MESH_RENDER_DATA,
            &RENDER_DATA.to_le_bytes(),
        );
        write_at(
            &mut buf,
            RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &NANITE_RES.to_le_bytes(),
        );
        write_at(&mut buf, ROOT_DATA, root);
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA,
            &ROOT_DATA.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8,
            &(root.len() as u32).to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12,
            &(root.len() as u32).to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
            &PAGE_STATES.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
            &total_pages.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
            &total_pages.to_le_bytes(),
        );
        // PageDependencies all zero (every streaming page depends on page 0).
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_DEPENDENCIES,
            &PAGE_DEPS_ARR.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_DEPENDENCIES + 8,
            &total_pages.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_DEPENDENCIES + 12,
            &total_pages.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION,
            &2i32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION,
            &0i32.to_le_bytes(),
        );
        let write_state = |b: &mut [u8], idx: u64, off: u32, bsz: u32, psz: u32, ds: u32, dn: u16| {
            let a = PAGE_STATES + idx * offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
            write_at(b, a, &off.to_le_bytes());
            write_at(b, a + 4, &bsz.to_le_bytes());
            write_at(b, a + 8, &psz.to_le_bytes());
            write_at(b, a + 12, &ds.to_le_bytes());
            write_at(b, a + 16, &dn.to_le_bytes());
        };
        write_state(&mut buf, 0, 0, root.len() as u32, root.len() as u32, 0, 0);
        let mut cum = 0u32;
        for (i, &len) in streaming_lens.iter().enumerate() {
            write_state(&mut buf, (i + 1) as u64, cum, len as u32, len as u32, 0, 1);
            cum += len as u32;
        }
        buf
    }

    #[test]
    fn stage3h_voxel_root_descends_to_streaming_leaf_pages_fixup_path() {
        // Root page 0: ONE zero-triangle voxel cluster (BigPalm_SM root shape).
        // Page 1: 4 real triangle clusters (16 tris each) whose GroupFixup replaces it.
        let voxel = s3h_make_cluster(
            0,
            10.0,
            offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF | offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
            0,
        );
        let p0_disk = build_synthetic_nanite_page(false, &[voxel]);
        let page0 = s3h_wrap_with_fixup(&p0_disk, 1, &[], &[], &[], &[]);

        let p1_specs: Vec<_> = (0..4)
            .map(|i| s3h_make_cluster(16, 0.5, offsets::NANITE_CLUSTER_FLAG_FULL_LEAF, i * 100))
            .collect();
        let mut p1_disk = build_synthetic_nanite_page(false, &p1_specs);
        s3h_set_cluster_group_indices(&mut p1_disk, 4, 4);
        let prk_p1 = (1u32 << 30) | (1u32 << 5) | 1u32;
        let page1 = s3h_wrap_with_fixup(
            &p1_disk,
            4,
            &[(prk_p1, 0, 0, 1, 0, 1)],
            &[(1, 0, 4)],
            &[(0, 1, 0, 1, 0)],
            &[0],
        );

        let buf = s3h_layout(&page0, &[page1.len()]);
        let mem = SliceMemory::new(S3H_BASE, &buf);
        let mesh = decode_static_mesh_nanite_budgeted_diag(&mem, 0, S3H_MESH, 0.0, 16_384, |pi, _| {
            if pi == 1 {
                Some(page1.clone())
            } else {
                None
            }
        })
        .expect("voxel root must descend to streaming triangle leaves, never ZeroOutputTriangles");
        assert_eq!(mesh.indices.len() / 3, 64, "all 4x16 leaf triangles must be output");
        assert_eq!(
            mesh.selected_cluster_count, 4,
            "voxel placeholder must be replaced, not drawn"
        );
        assert_eq!(mesh.streamable_pages_decoded, 1);
    }

    #[test]
    fn stage3h_voxel_root_descends_to_streaming_leaf_pages_nonfixup_path() {
        // No FFixupChunk tables anywhere: root voxel (FULL_LEAF, finest lod_error 0.1) +
        // streaming leaves that carry STREAMING_LEAF only / no leaf flags at all. Pre-3H.3
        // both shapes selected the lone voxel cluster -> `zero_output_tris:decoded_clusters=1`.
        for (leaf_flags, leaf_lod) in [(offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF, 1.0f32), (0u32, 1.0f32)] {
            let voxel = s3h_make_cluster(0, 0.1, offsets::NANITE_CLUSTER_FLAG_FULL_LEAF, 0);
            let page0 = build_synthetic_nanite_page(false, &[voxel]);
            let p1_specs: Vec<_> = (0..4)
                .map(|i| s3h_make_cluster(16, leaf_lod, leaf_flags, i * 100))
                .collect();
            let page1 = build_synthetic_nanite_page(false, &p1_specs);

            let buf = s3h_layout(&page0, &[page1.len()]);
            let mem = SliceMemory::new(S3H_BASE, &buf);
            let mesh = decode_static_mesh_nanite_budgeted_diag(&mem, 0, S3H_MESH, 0.0, 16_384, |pi, _| {
                if pi == 1 {
                    Some(page1.clone())
                } else {
                    None
                }
            })
            .unwrap_or_else(|e| panic!("voxel root (flags={leaf_flags:#x}) must descend to leaves, got {e}"));
            assert_eq!(mesh.indices.len() / 3, 64, "flags={leaf_flags:#x}: all leaf triangles");
            assert_eq!(
                mesh.selected_cluster_count, 4,
                "flags={leaf_flags:#x}: voxel must not be selected"
            );
            assert_eq!(mesh.streamable_pages_decoded, 1, "flags={leaf_flags:#x}");
        }
    }

    #[test]
    fn stage3h_fixup_budget_escape_does_not_block_fitting_sibling_group() {
        // Two voxel roots; group 0 (highest parent error, processed first) alone exceeds the
        // 100-tri budget (256 tris) while group 1 fits (64 tris). Pre-3H.3 the
        // `active_tris == 0` escape installed group 0 and blocked group 1, leaving a
        // one-region holey over-budget mesh. The fitting sibling must win instead.
        let v0 = s3h_make_cluster(0, 10.0, offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF, 0);
        let v1 = s3h_make_cluster(0, 5.0, offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF, 0);
        let p0_disk = build_synthetic_nanite_page(false, &[v0, v1]);
        let page0 = s3h_wrap_with_fixup(&p0_disk, 2, &[], &[], &[], &[]);

        let mut p1_specs: Vec<_> = (0..4).map(|i| s3h_make_cluster(64, 3.0, 0, i * 4)).collect();
        // x_offset stays within the clusters' 8-bit position quantization (values wrap mod 256).
        p1_specs
            .extend((0..4).map(|i| s3h_make_cluster(16, 3.0, offsets::NANITE_CLUSTER_FLAG_FULL_LEAF, 200 - i * 40)));
        let mut p1_disk = build_synthetic_nanite_page(false, &p1_specs);
        s3h_set_cluster_group_indices(&mut p1_disk, 8, 4);
        let prk_p1 = (1u32 << 30) | (1u32 << 5) | 1u32;
        let page1 = s3h_wrap_with_fixup(
            &p1_disk,
            8,
            &[(prk_p1, 0, 0, 1, 0, 1), (prk_p1, 0, 1, 1, 1, 1)],
            &[(1, 0, 4), (1, 4, 4)],
            &[(0, 1, 0, 1, 0), (0, 1, 1, 1, 1)],
            &[0, 1],
        );

        let buf = s3h_layout(&page0, &[page1.len()]);
        let mem = SliceMemory::new(S3H_BASE, &buf);
        let mesh = decode_static_mesh_nanite_budgeted_diag(&mem, 0, S3H_MESH, 0.0, 100, |pi, _| {
            if pi == 1 {
                Some(page1.clone())
            } else {
                None
            }
        })
        .expect("fitting sibling group must install under budget");
        assert_eq!(mesh.indices.len() / 3, 64);
        // The 4 installed triangle clusters (the still-unrefined voxel0 placeholder
        // contributes no decoded cluster / no indices).
        assert_eq!(mesh.selected_cluster_count, 4);
        let max_x = mesh.positions.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max);
        assert!(
            max_x > 40.0,
            "surviving geometry must come from the far (group 1) region, max_x={max_x}"
        );
    }

    // ---------------------------------------------------------------------------
    // Stage 3B.3: diagnosed fallbacks + gate/attribute tolerance regressions
    // ---------------------------------------------------------------------------

    fn stage3b3_meta(overrides: &[(&str, u64)]) -> NaniteResourcesMeta {
        let mut m = NaniteResourcesMeta {
            render_data_ptr: 0x10_0000,
            resources_ptr: 0x20_0000,
            root_data_ptr: 0x30_0000,
            root_data_len: 65_536,
            streamable_pages_ptr: 0x40_0000,
            streamable_pages_data_ptr: 0x50_0000,
            streamable_pages_size: 65_536,
            streamable_pages_flags: 0x4000_0000,
            hierarchy_nodes_ptr: 0,
            hierarchy_nodes_num: 0,
            hierarchy_root_offsets_ptr: 0,
            hierarchy_root_offsets_num: 0,
            page_streaming_states_ptr: 0x60_0000,
            page_streaming_states_num: 4,
            page_dependencies_ptr: 0,
            page_dependencies_num: 0,
            page_range_lookup_ptr: 0,
            page_range_lookup_num: 0,
            mesh_bounds: NaniteBounds {
                origin: [0.0; 3],
                box_extent: [100.0; 3],
                sphere_radius: 173.2,
            },
            num_root_pages: 1,
            position_precision: 2,
            normal_precision: 8,
            tangent_precision: 0,
            num_input_triangles: 12_000,
            num_clusters: 96,
            num_input_vertices: 8_000,
            num_input_meshes: 1,
            num_input_texcoords: 1,
            resource_flags: 0,
            voxel_materials_mask: 0,
            runtime_resource_id: 7,
            hierarchy_offset: 0,
            root_page_index: 0,
            num_resident_clusters: 32,
            persistent_hash: 0x1234_5678,
        };
        for &(k, v) in overrides.iter() {
            match k {
                "resources_ptr" => m.resources_ptr = v,
                "root_data_ptr" => m.root_data_ptr = v,
                "root_data_len" => m.root_data_len = v as u32,
                "streamable_pages_data_ptr" => m.streamable_pages_data_ptr = v,
                "streamable_pages_size" => m.streamable_pages_size = v,
                "streamable_pages_flags" => m.streamable_pages_flags = v as u32,
                "page_streaming_states_num" => m.page_streaming_states_num = v as u32,
                "num_root_pages" => m.num_root_pages = v as u32,
                "runtime_resource_id" => m.runtime_resource_id = v as u32,
                "num_resident_clusters" => m.num_resident_clusters = v as u32,
                "resource_flags" => m.resource_flags = v as u32,
                _ => panic!("unknown stage3b3_meta override {k}"),
            }
        }
        m
    }

    #[test]
    fn stage3b3_fallback_reason_codes_are_exact_and_complete() {
        // (reason, expected snake_case code prefix) — every variant has a distinct code.
        let cases: Vec<(NaniteFallbackReason, &str)> = vec![
            (
                NaniteFallbackReason::StaticMeshPtrOutOfRange { addr: 0x1_0000_0000 },
                "static_mesh_ptr_out_of_range",
            ),
            (
                NaniteFallbackReason::RenderDataUnreadable {
                    static_mesh_ptr: 0x10_0000,
                },
                "render_data_unreadable",
            ),
            (
                NaniteFallbackReason::RenderDataPtrInvalid {
                    render_data_ptr: 0x1_0000_0000,
                },
                "render_data_ptr_invalid",
            ),
            (
                NaniteFallbackReason::NaniteResourcesPtrUnreadable {
                    render_data_ptr: 0x10_0000,
                },
                "nanite_resources_ptr_unreadable",
            ),
            (
                NaniteFallbackReason::NaniteResourcesPtrNull,
                "nanite_resources_ptr_null",
            ),
            (
                NaniteFallbackReason::NaniteResourcesPtrInvalid {
                    resources_ptr: 0x1_0000_0000,
                },
                "nanite_resources_ptr_invalid",
            ),
            (
                NaniteFallbackReason::ResourcesHeaderUnreadable,
                "nanite_resources_header_unreadable",
            ),
            (
                NaniteFallbackReason::NoNaniteData {
                    page_streaming_states_num: 0,
                    num_root_pages: 0,
                    root_data_len: 0,
                    streamable_pages_size: 0,
                    num_resident_clusters: 0,
                    runtime_resource_id: u32::MAX,
                    resource_flags: 0,
                },
                "no_nanite_data",
            ),
            (
                NaniteFallbackReason::NoResidentPages {
                    root_data_len: 0,
                    streamable_pages_data_ptr: 0,
                    streamable_pages_size: 0,
                    streamable_pages_flags: 0x4000_0000,
                    page_streaming_states_num: 4,
                    num_root_pages: 1,
                    runtime_resource_id: 7,
                    root_page_index: 0,
                    resource_flags: 0,
                },
                "no_root_data_or_streamable_pages",
            ),
            (
                NaniteFallbackReason::PageStreamingStatesUnreadable {
                    page_streaming_states_ptr: 0x60_0000,
                    page_streaming_states_num: 4,
                },
                "page_streaming_states_unreadable",
            ),
            (
                NaniteFallbackReason::PageStreamingStatesEmpty {
                    page_streaming_states_num: 0,
                },
                "page_streaming_states_empty",
            ),
            (
                NaniteFallbackReason::RootPageBytesUnavailable {
                    page_index: 0,
                    bulk_offset: 0,
                    bulk_size: 0,
                    root_data_len: 0,
                    root_data_ptr: 0,
                },
                "root_page_bytes_unavailable",
            ),
            (
                NaniteFallbackReason::StreamablePageBytesUnavailable {
                    page_index: 1,
                    bulk_offset: 0,
                    bulk_size: 4096,
                    streamable_pages_size: 0,
                    streamable_pages_data_ptr: 0,
                    streamable_pages_flags: 0x4000_0000,
                },
                "streamable_page_bytes_unavailable",
            ),
            (
                NaniteFallbackReason::PageReadFailed { page_index: 2 },
                "page_read_failed",
            ),
            (
                NaniteFallbackReason::PageHeaderParseFailed {
                    page_index: 0,
                    source: NaniteDecodeError::InvalidClusterCount(0),
                },
                "invalid_page_header",
            ),
            (
                NaniteFallbackReason::NoPagesParsed {
                    root_pages_attempted: 1,
                    streamable_pages_attempted: 3,
                    first_error: Box::new(NaniteFallbackReason::RootPageBytesUnavailable {
                        page_index: 0,
                        bulk_offset: 0,
                        bulk_size: 0,
                        root_data_len: 0,
                        root_data_ptr: 0,
                    }),
                },
                "no_pages_parsed",
            ),
            (
                NaniteFallbackReason::NoClustersSelected { parsed_pages: 2 },
                "no_clusters_selected",
            ),
            (
                NaniteFallbackReason::AllClustersFailedDecode {
                    selected_clusters: 3,
                    first_error: "cluster_decode_err:page=0 cluster=0: x".to_string(),
                },
                "cluster_decode_err",
            ),
            (
                NaniteFallbackReason::ZeroOutputTriangles { decoded_clusters: 1 },
                "zero_output_tris",
            ),
        ];
        assert_eq!(cases.len(), 19);
        let mut codes: Vec<&str> = cases.iter().map(|(r, _)| r.code()).collect();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), 19, "fallback codes must be unique: {codes:?}");
        for (reason, code) in &cases {
            assert_eq!(reason.code(), *code, "{reason:?}");
            assert!(reason.to_string().starts_with(code), "{reason} must start with {code}");
        }
        // Bulk flags survive verbatim in the two resident/streamable diagnostics.
        let no_res = stage3b3_meta(&[
            ("root_data_len", 0),
            ("streamable_pages_data_ptr", 0),
            ("streamable_pages_size", 0),
            ("streamable_pages_flags", 0x4000_0000),
        ])
        .diagnose_missing_data()
        .unwrap();
        let s = no_res.to_string();
        assert!(s.starts_with("no_root_data_or_streamable_pages:"), "{s}");
        assert!(s.contains("bulk_data_flags_0x40000000"), "{s}");
        assert!(s.contains("runtime_resource_id=0x00000007"), "{s}");
    }

    #[test]
    fn stage3b3_diagnose_missing_data_memory_free_classification() {
        // Classic / never-streamed mesh -> no_nanite_data with full counts.
        let classic = stage3b3_meta(&[
            ("root_data_len", 0),
            ("streamable_pages_size", 0),
            ("page_streaming_states_num", 0),
            ("num_root_pages", 0),
            ("num_resident_clusters", 0),
            ("runtime_resource_id", u32::MAX as u64),
        ]);
        let r = classic.diagnose_missing_data().unwrap();
        assert_eq!(r.code(), "no_nanite_data");
        assert!(r.to_string().contains("runtime_resource_id=0xFFFFFFFF"), "{r}");

        // Null resources ptr collapses to its own code regardless of the other fields.
        let null_res = stage3b3_meta(&[("resources_ptr", 0)]);
        assert_eq!(
            null_res.diagnose_missing_data().unwrap().code(),
            "nanite_resources_ptr_null"
        );

        // DDC/.ucas-only foliage shape: Nanite claimed, nothing CPU-resident.
        let ddc_only = stage3b3_meta(&[
            ("root_data_len", 0),
            ("streamable_pages_data_ptr", 0),
            ("streamable_pages_size", 0),
        ]);
        assert!(ddc_only.has_nanite_data());
        let r = ddc_only.diagnose_missing_data().unwrap();
        assert_eq!(r.code(), "no_root_data_or_streamable_pages");
        assert!(r.to_string().contains("bulk_data_flags_0x40000000"), "{r}");

        // Healthy resident header diagnoses to None.
        assert!(stage3b3_meta(&[]).diagnose_missing_data().is_none());
    }

    #[test]
    fn stage3b3_diagnosed_decoder_propagates_exact_failures() {
        const BASE: u64 = 0x10_0000;
        const EMPTY_MESH: u64 = BASE;
        let mut mem_bytes = vec![0u8; 0x2000];
        // Wire EMPTY_MESH -> RenderData -> Nanite::FResources, then leave FResources all-zero
        // (classic empty mesh) for the first case.
        let write_at = |buf: &mut [u8], addr: u64, data: &[u8]| {
            let off = (addr - BASE) as usize;
            buf[off..off + data.len()].copy_from_slice(data);
        };
        const RD: u64 = BASE + 0x200;
        const RES: u64 = BASE + 0x400;
        write_at(
            &mut mem_bytes,
            EMPTY_MESH + offsets::USTATIC_MESH_RENDER_DATA,
            &RD.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            RD + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &RES.to_le_bytes(),
        );

        // Case 1: classic empty FResources -> exact no_nanite_data reason (not a bare None).
        let mem = SliceMemory::new(BASE, &mem_bytes);
        let err = decode_static_mesh_nanite_diag(&mem, EMPTY_MESH, 0.0).unwrap_err();
        assert_eq!(err.code(), "no_nanite_data", "{err}");

        // Case 2: header-chain diagnosis pinpoints the first unreadable link.
        assert_eq!(
            diagnose_static_mesh_nanite_header(&mem, 0).code(),
            "static_mesh_ptr_out_of_range"
        );
        assert_eq!(
            diagnose_static_mesh_nanite_header(&mem, EMPTY_MESH).code(),
            "nanite_resources_header_unreadable"
        );

        // Case 3: valid chain, but RootData evicted + StreamablePages empty (DDC-only) while
        // PageStreamingStates claim pages -> exact no_root_data_or_streamable_pages token.
        const PAGE_STATES: u64 = BASE + 0x1000;
        write_at(
            &mut mem_bytes,
            RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
            &PAGE_STATES.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
            &2u32.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
            &2u32.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            RES + offsets::FRESOURCES_NUM_ROOT_PAGES,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut mem_bytes,
            RES + offsets::FRESOURCES_RUNTIME_RESOURCE_ID,
            &7u32.to_le_bytes(),
        );
        // StreamablePages bulk flags = 0x40000000 (memory-mapped), size stays 0.
        let bulk_flags_addr = RES + offsets::FRESOURCES_STREAMABLE_PAGES + offsets::FBULKDATA_FLAGS;
        write_at(&mut mem_bytes, bulk_flags_addr, &0x4000_0000u32.to_le_bytes());
        let mem = SliceMemory::new(BASE, &mem_bytes);
        let meta = read_static_mesh_nanite_header(&mem, EMPTY_MESH).unwrap();
        assert!(meta.has_nanite_data());
        assert!(!meta.has_resident_root_data() && !meta.has_resident_streamable_pages());
        let err = decode_static_mesh_nanite_diag(&mem, EMPTY_MESH, 0.0).unwrap_err();
        assert_eq!(err.code(), "no_root_data_or_streamable_pages", "{err}");
        let s = err.to_string();
        assert!(s.contains("bulk_data_flags_0x40000000"), "{s}");
        assert!(s.contains("runtime_resource_id=0x00000007"), "{s}");
        // And the plain Option API still hard-nulls (no behavior change for existing callers).
        assert!(decode_static_mesh_nanite(&mem, EMPTY_MESH, 0.0).is_none());
    }

    #[test]
    fn stage3b3_truncated_attribute_stream_keeps_real_geometry() {
        // Regression: a legacy cluster whose attribute stream is truncated mid-UV must still
        // decode positions+indices (smooth normals / synthetic UVs), not hard-error the whole
        // cluster. Build a valid page, then chop the tail bytes so the attribute bitstream
        // hits EOF (positions/indices live in earlier streams and stay intact).
        let page = build_synthetic_nanite_page(
            false,
            &[SynthClusterSpec {
                pos_start: [0, 0, 0],
                pos_bits: [10, 10, 10],
                pos_precision: 4,
                q_positions: vec![[0, 0, 0], [160, 0, 0], [160, 160, 0], [0, 160, 160]],
                normals: vec![[0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0]],
                normal_bits: 9,
                tangent_angles: None,
                tangent_bits: 0,
                uv0_range: UvRange {
                    min: [0, 0],
                    gap_start: [1000, 1000],
                    gap_length: [0, 0],
                    precision: 8,
                    num_bits: [9, 9],
                },
                q_uv0: vec![[0, 0], [256, 0], [256, 256], [0, 256]],
                uv1_range: None,
                q_uv1: None,
                triangles: vec![[0, 1, 2], [0, 2, 3]],
                use_strip: false,
                bits_per_index: 4,
                lod_error: 0.0,
                edge_length: 1.0,
                flags: offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
                material_encoding: 0,
                material_table_entries: Vec::new(),
                extra_uv_channels: Vec::new(),
            }],
        );
        // Sanity: the intact page decodes.
        let intact = decode_nanite_page(&page, 4, 9, 0.0).expect("intact page must decode");
        assert_eq!(intact.len(), 1);
        assert_eq!(intact[0].indices.len(), 6);

        // Truncate the last 4 bytes (tail of the attribute stream incl. its dword padding).
        let truncated = &page[..page.len() - 4];
        let decoded =
            decode_nanite_page(truncated, 4, 9, 0.0).expect("truncated attribute stream must keep real geometry");
        assert_eq!(decoded.len(), 1);
        let cl = &decoded[0];
        assert_eq!(cl.positions.len(), 4);
        assert_eq!(cl.indices.len(), 6);
        assert_eq!(cl.normals.len(), 4);
        assert!(cl.normals.iter().all(|n| n.iter().all(|c| c.is_finite())));
        assert_eq!(cl.uv0.len(), 4);
        assert!(cl.uv0.iter().all(|uv| uv.iter().all(|c| c.is_finite())));
        assert_eq!(cl.tangents.len(), 4);
    }

    #[test]
    fn stage3b3_ex_gate_no_longer_blocks_staged_pages_without_resident_data() {
        // Regression for the decode_static_mesh_nanite_ex early gate: RootData released after
        // GPU upload (root_data_len == 0) + StreamablePages empty, but a leaf page staged in
        // GStreamingManager::PendingPages. Old gate -> immediate None -> Lod0Fallback. New core
        // fetches the staged page and decodes it.
        const HIGH_EXE: u64 = 0x0001_0000_0000;
        const HIGH_SM: u64 = HIGH_EXE + offsets::GSTREAMING_MANAGER_RVA;
        const MESH: u64 = HIGH_SM + 0x1000;
        const RENDER_DATA: u64 = HIGH_SM + 0x1200;
        const NANITE_RES: u64 = HIGH_SM + 0x1400;
        const PAGE_STATES: u64 = HIGH_SM + 0x1700;
        const MEM_HANDLE: u64 = HIGH_SM + 0x2500;
        const PENDING_ARR: u64 = HIGH_SM + 0x2400;
        const STAGED_PAGE: u64 = HIGH_SM + 0x2600;

        let make_page = |tris: &[[u32; 3]], flags: u32, lod_error: f32| {
            build_synthetic_nanite_page(
                true,
                &[SynthClusterSpec {
                    pos_start: [0, 0, 0],
                    pos_bits: [10, 10, 10],
                    pos_precision: 4,
                    q_positions: vec![[0, 0, 0], [160, 0, 0], [160, 160, 0], [0, 160, 160]],
                    normals: vec![[0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0]],
                    normal_bits: 8,
                    tangent_angles: None,
                    tangent_bits: 0,
                    uv0_range: UvRange {
                        min: [0, 0],
                        gap_start: [1000, 1000],
                        gap_length: [0, 0],
                        precision: 8,
                        num_bits: [9, 9],
                    },
                    q_uv0: vec![[0, 0], [256, 0], [256, 256], [0, 256]],
                    uv1_range: None,
                    q_uv1: None,
                    triangles: tris.to_vec(),
                    use_strip: false,
                    bits_per_index: 4,
                    lod_error,
                    edge_length: 1.0,
                    flags,
                    material_encoding: 0,
                    material_table_entries: Vec::new(),
                    extra_uv_channels: Vec::new(),
                }],
            )
        };
        let staged_leaf = make_page(
            &[[0, 1, 2], [0, 2, 3]],
            offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF | offsets::NANITE_CLUSTER_FLAG_FULL_LEAF,
            0.0,
        );

        let mut buf = vec![0u8; 0x4000];
        let write_at = |b: &mut [u8], addr: u64, data: &[u8]| {
            let off = (addr - HIGH_SM) as usize;
            b[off..off + data.len()].copy_from_slice(data);
        };
        write_at(
            &mut buf,
            MESH + offsets::USTATIC_MESH_RENDER_DATA,
            &RENDER_DATA.to_le_bytes(),
        );
        write_at(
            &mut buf,
            RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &NANITE_RES.to_le_bytes(),
        );
        // NO RootData bytes written; RootData TArray stays {ptr=0, num=0} (released after upload).
        write_at(&mut buf, STAGED_PAGE, &staged_leaf);
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES,
            &PAGE_STATES.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8,
            &2u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12,
            &2u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION,
            &4i32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION,
            &8i32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_RUNTIME_RESOURCE_ID,
            &9u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            NANITE_RES + offsets::FRESOURCES_ROOT_PAGE_INDEX,
            &0i32.to_le_bytes(),
        );
        // PageStreamingStates: [0]=root (bulk_size = staged len, unused), [1]=streaming leaf.
        write_at(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
        write_at(&mut buf, PAGE_STATES + 4, &(staged_leaf.len() as u32).to_le_bytes());
        write_at(
            &mut buf,
            PAGE_STATES + 8,
            &((staged_leaf.len() - 52) as u32).to_le_bytes(),
        );
        let s1 = PAGE_STATES + offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
        write_at(&mut buf, s1, &0u32.to_le_bytes());
        write_at(&mut buf, s1 + 4, &(staged_leaf.len() as u32).to_le_bytes());
        write_at(&mut buf, s1 + 8, &((staged_leaf.len() - 52) as u32).to_le_bytes());
        // GStreamingManager::PendingPages: one staged entry (res_id=9, page=1).
        write_at(&mut buf, MEM_HANDLE, &STAGED_PAGE.to_le_bytes());
        write_at(
            &mut buf,
            PENDING_ARR + offsets::FSM_PENDING_PAGE_MEM_HANDLE,
            &MEM_HANDLE.to_le_bytes(),
        );
        write_at(
            &mut buf,
            PENDING_ARR + offsets::FSM_PENDING_PAGE_RESOURCE_ID,
            &9u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            PENDING_ARR + offsets::FSM_PENDING_PAGE_INDEX,
            &1u32.to_le_bytes(),
        );
        write_at(
            &mut buf,
            HIGH_SM + offsets::FSM_PENDING_PAGES,
            &PENDING_ARR.to_le_bytes(),
        );
        write_at(&mut buf, HIGH_SM + offsets::FSM_PENDING_PAGES + 8, &1u32.to_le_bytes());
        write_at(&mut buf, HIGH_SM + offsets::FSM_PENDING_PAGES + 12, &1u32.to_le_bytes());

        let mem = SliceMemory::new(HIGH_SM, &buf);
        let meta = read_static_mesh_nanite_header(&mem, MESH).unwrap();
        assert!(meta.has_nanite_data());
        assert!(!meta.has_resident_root_data() && !meta.has_resident_streamable_pages());
        // Diagnosed ex must NOT short-circuit on the old resident gate: staged page decodes.
        let mesh = decode_static_mesh_nanite_ex_diag(&mem, HIGH_EXE, MESH, 0.0)
            .expect("staged leaf page must decode despite released RootData");
        assert_eq!(mesh.streamable_pages_decoded, 1);
        assert_eq!(mesh.indices.len() / 3, 2);
        // Option wrapper inherits the fix.
        let mesh2 = decode_static_mesh_nanite_ex(&mem, HIGH_EXE, MESH, 0.0).expect("Option ex must decode staged page");
        assert_eq!(mesh2.indices.len() / 3, 2);
    }
}

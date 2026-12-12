//! See `super` module documentation for the UE 5.8.3 Nanite decoder overview.

use super::super::{compute_mikkt_tangents, MeshSection, MeshTriangles};
use super::{hierarchy::*, meta::*};
use crate::extract::MemoryReader;
use std::fmt;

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

pub(crate) fn no_nanite_data_reason(m: &NaniteResourcesMeta) -> NaniteFallbackReason {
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

pub(crate) fn no_resident_pages_reason(m: &NaniteResourcesMeta) -> NaniteFallbackReason {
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
pub(crate) fn rd_u16(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

#[inline]
pub(crate) fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
pub(crate) fn rd_i32(b: &[u8], off: usize) -> Option<i32> {
    rd_u32(b, off).map(|v| v as i32)
}

#[inline]
pub(crate) fn rd_f32(b: &[u8], off: usize) -> Option<f32> {
    rd_u32(b, off).map(f32::from_bits)
}

#[inline]
pub(crate) fn mem_read_u16(reader: &impl MemoryReader, addr: u64) -> Option<u16> {
    let mut b = [0u8; 2];
    reader.read_bytes(addr, &mut b).then(|| u16::from_le_bytes(b))
}

#[inline]
pub(crate) fn mem_read_u32(reader: &impl MemoryReader, addr: u64) -> Option<u32> {
    let mut b = [0u8; 4];
    reader.read_bytes(addr, &mut b).then(|| u32::from_le_bytes(b))
}

// ---------------------------------------------------------------------------
// Safe memory-reader structures (UE 5.8.3 Nanite::FResources & Hierarchy)
// ---------------------------------------------------------------------------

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

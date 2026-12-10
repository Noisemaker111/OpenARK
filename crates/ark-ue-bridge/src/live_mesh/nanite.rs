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

use super::{compute_smooth_normals, f16_to_f32, MeshSection, MeshTriangles};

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
    pub const NANITE_MAX_TEXCOORDS: usize = 4;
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

    /// Material encoding slow-path sentinel (`MaterialEncoding >= 0xFC00_0000` -> table offset/len).
    pub const NANITE_MATERIAL_TABLE_SENTINEL: u32 = 0xFC00_0000;

    /// `sizeof(FPageDiskHeader)` (7 x `u32` = 28 bytes).
    pub const FPAGE_DISK_HEADER_SIZE: usize = 28;
    /// `sizeof(FClusterDiskHeader)` (11 x `u32` = 44 bytes).
    pub const FCLUSTER_DISK_HEADER_SIZE: usize = 44;
    /// `sizeof(FPackedCluster)` (4 x `uint4` = 64 bytes).
    pub const FPACKED_CLUSTER_SIZE: usize = 64;
    /// `sizeof(FUVRange)` (8 x `u32` = 32 bytes).
    pub const FUV_RANGE_SIZE: usize = 32;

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
    InvalidFixupMagic { expected: u16, actual: u16 },
    InvalidFixupSize { computed: usize, available: usize },
    InvalidClusterCount(u32),
    InvalidTexCoordCount(u32),
    InvalidClusterGeometry { cluster_index: usize, num_verts: u32, num_tris: u32 },
    InvalidOffset { field: &'static str, offset: usize, limit: usize },
    InvalidBitWidth(u32),
    BitStreamEof { bit_pos: usize, requested: u32, total_bits: usize },
    InvalidVertexIndex { cluster_index: usize, vertex: u32, num_verts: u32 },
    InvalidMaterialTable { cluster_index: usize, offset: usize, count: usize },
    NonFiniteGeometry { cluster_index: usize },
}

impl fmt::Display for NaniteDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader(what) => write!(f, "truncated Nanite {what}"),
            Self::InvalidFixupMagic { expected, actual } => {
                write!(f, "invalid FFixupChunk magic: expected 0x{expected:04X}, got 0x{actual:04X}")
            }
            Self::InvalidFixupSize { computed, available } => {
                write!(f, "FFixupChunk size {computed} exceeds available {available} bytes")
            }
            Self::InvalidClusterCount(n) => write!(f, "invalid Nanite cluster count: {n}"),
            Self::InvalidTexCoordCount(n) => write!(f, "invalid Nanite texcoord count: {n}"),
            Self::InvalidClusterGeometry { cluster_index, num_verts, num_tris } => write!(
                f,
                "cluster {cluster_index} has invalid geometry (verts={num_verts}, tris={num_tris})"
            ),
            Self::InvalidOffset { field, offset, limit } => {
                write!(f, "Nanite {field} offset {offset} out of bounds (limit {limit})")
            }
            Self::InvalidBitWidth(w) => write!(f, "invalid Nanite bitstream read width: {w}"),
            Self::BitStreamEof { bit_pos, requested, total_bits } => write!(
                f,
                "Nanite bitstream EOF at bit {bit_pos} requesting {requested} bits (total {total_bits})"
            ),
            Self::InvalidVertexIndex { cluster_index, vertex, num_verts } => write!(
                f,
                "cluster {cluster_index} references vertex {vertex} >= num_verts {num_verts}"
            ),
            Self::InvalidMaterialTable { cluster_index, offset, count } => write!(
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
        if count == 0 { 1 } else { count }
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
            let box_bounds_center = [
                rd_f32(raw, m0)?,
                rd_f32(raw, m0 + 4)?,
                rd_f32(raw, m0 + 8)?,
            ];
            let err_packed = rd_u32(raw, m0 + 12)?;
            let min_lod_error = f16_to_f32((err_packed & 0xFFFF) as u16);
            let max_parent_lod_error = f16_to_f32(((err_packed >> 16) & 0xFFFF) as u16);

            let box_bounds_extent = [
                rd_f32(raw, m1)?,
                rd_f32(raw, m1 + 4)?,
                rd_f32(raw, m1 + 8)?,
            ];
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
                let parent_too_coarse = threshold <= 0.0
                    || child.max_parent_lod_error > threshold
                    || child.max_parent_lod_error <= 0.0;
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
pub fn read_nanite_resources_header(
    reader: &impl MemoryReader,
    render_data_ptr: u64,
) -> Option<NaniteResourcesMeta> {
    if !is_valid_user_range(render_data_ptr, 0x48) {
        return None;
    }
    let res_ptr = reader.read_u64(
        render_data_ptr.checked_add(offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR)?,
    )?;
    if !is_valid_user_range(res_ptr, offsets::FRESOURCES_SIZEOF) {
        return None;
    }
    read_nanite_resources_at(reader, render_data_ptr, res_ptr)
}

/// Convenience wrapper reading `UStaticMesh::RenderData` (`+0xF0`) -> `NaniteResourcesPtr` (`+0x40`).
pub fn read_static_mesh_nanite_header(
    reader: &impl MemoryReader,
    static_mesh_ptr: u64,
) -> Option<NaniteResourcesMeta> {
    if !is_valid_user_range(static_mesh_ptr, (offsets::USTATIC_MESH_RENDER_DATA + 8) as usize) {
        return None;
    }
    let render_data_ptr =
        reader.read_u64(static_mesh_ptr.checked_add(offsets::USTATIC_MESH_RENDER_DATA)?)?;
    read_nanite_resources_header(reader, render_data_ptr)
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
    let hierarchy_roots =
        reader.read_tarray_header(res_ptr + offsets::FRESOURCES_HIERARCHY_ROOT_OFFSETS)?;
    let page_states =
        reader.read_tarray_header(res_ptr + offsets::FRESOURCES_PAGE_STREAMING_STATES)?;
    let page_deps = reader.read_tarray_header(res_ptr + offsets::FRESOURCES_PAGE_DEPENDENCIES)?;
    let page_ranges =
        reader.read_tarray_header(res_ptr + offsets::FRESOURCES_PAGE_RANGE_LOOKUP)?;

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
    let num_input_triangles =
        mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_INPUT_TRIANGLES)?;
    let num_clusters = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_CLUSTERS)?;
    let num_input_vertices =
        mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_INPUT_VERTICES)?;
    let num_input_meshes = mem_read_u16(reader, res_ptr + offsets::FRESOURCES_NUM_INPUT_MESHES)?;
    let num_input_texcoords =
        mem_read_u16(reader, res_ptr + offsets::FRESOURCES_NUM_INPUT_TEXCOORDS)?;
    let resource_flags = mem_read_u32(reader, res_ptr + offsets::FRESOURCES_RESOURCE_FLAGS)?;
    let voxel_materials_mask =
        reader.read_u64(res_ptr + offsets::FRESOURCES_VOXEL_MATERIALS_MASK)?;
    let runtime_resource_id =
        mem_read_u32(reader, res_ptr + offsets::FRESOURCES_RUNTIME_RESOURCE_ID)?;
    let hierarchy_offset = reader.read_i32(res_ptr + offsets::FRESOURCES_HIERARCHY_OFFSET)?;
    let root_page_index = reader.read_i32(res_ptr + offsets::FRESOURCES_ROOT_PAGE_INDEX)?;
    let num_resident_clusters =
        mem_read_u32(reader, res_ptr + offsets::FRESOURCES_NUM_RESIDENT_CLUSTERS)?;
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
pub fn resolve_byte_bulk_data(
    reader: &impl MemoryReader,
    bulk_addr: u64,
) -> Option<(u64, u64, u64, u32)> {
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
pub fn read_nanite_hierarchy_root_offsets(
    reader: &impl MemoryReader,
    meta: &NaniteResourcesMeta,
) -> Option<Vec<u32>> {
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
    if exe_base == 0
        || !meta.is_registered_in_streaming_manager()
        || states.len() <= meta.num_root_pages as usize
    {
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
    if exe_base == 0
        || !meta.is_registered_in_streaming_manager()
        || states.len() <= meta.num_root_pages as usize
    {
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
    let Some(slot_addr) = res_data.checked_add(
        u64::from(slot_idx).saturating_mul(offsets::FSM_REGISTERED_RESOURCE_STRIDE as u64),
    ) else {
        return resident;
    };
    if !is_valid_user_range(slot_addr, offsets::FSM_REGISTERED_RESOURCE_STRIDE) {
        return resident;
    }
    if mem_read_u32(reader, slot_addr + offsets::FSM_REGISTERED_RESOURCE_ID)
        != Some(meta.runtime_resource_id)
    {
        return resident;
    }
    if mem_read_u32(reader, slot_addr + offsets::FSM_REGISTERED_RESOURCE_FLAGS).unwrap_or(1) & 1 != 0
    {
        return resident;
    }
    let Some(vpage_start) =
        mem_read_u32(reader, slot_addr + offsets::FSM_REGISTERED_RESOURCE_VPAGE_START)
    else {
        return resident;
    };
    let Some(vpages_hdr) =
        reader.read_tarray_header(sm_ptr + offsets::FSM_REGISTERED_VIRTUAL_PAGES)
    else {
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

/// Strips an optional leading `FFixupChunk` (`0x464E`) and returns `(Option<FixupChunkHeader>, page_disk_bytes)`.
pub fn strip_fixup_chunk(
    page_bytes: &[u8],
) -> Result<(Option<FixupChunkHeader>, &[u8]), NaniteDecodeError> {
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
        let num_tex_coords = rd_u32(bytes, 0x08).unwrap_or(0);
        if (num_tex_coords as usize) > offsets::NANITE_MAX_TEXCOORDS {
            return Err(NaniteDecodeError::InvalidTexCoordCount(num_tex_coords));
        }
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
        let bits_per_index = if bits_per_index_raw == 0 { 8 } else { bits_per_index_raw + 1 };
        let pos_prec_raw = ((w[7] >> 3) & 0x3F) as i32;
        let pos_precision = if pos_prec_raw == 0 {
            default_pos_prec
        } else {
            pos_prec_raw + offsets::NANITE_MIN_POSITION_PRECISION - 1
        };
        let pos_bits = [
            (w[7] >> 9) & 0x1F,
            (w[7] >> 14) & 0x1F,
            (w[7] >> 19) & 0x1F,
        ];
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
        let mask = if count == 32 { u64::from(u32::MAX) } else { (1u64 << count) - 1 };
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
        (
            u + if u >= 0.0 { -t } else { t },
            v + if v >= 0.0 { -t } else { t },
        )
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
    [
        if u.is_finite() { u } else { 0.0 },
        if v.is_finite() { v } else { 0.0 },
    ]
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
        let len1 = if len1_raw == 0 { rem_after_0 } else { len1_raw.min(rem_after_0) };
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
        let dword_offset = (material_encoding & 0x0007_FFFF) as usize;
        let table_len = (((material_encoding >> 19) & 0x3F) as usize) + 1;
        let byte_offset = dword_offset.saturating_mul(4);
        let byte_end = byte_offset.saturating_add(table_len.saturating_mul(4));
        if byte_end > page_disk_bytes.len() {
            return Err(NaniteDecodeError::InvalidMaterialTable {
                cluster_index,
                offset: byte_offset,
                count: table_len,
            });
        }
        let mut ranges = Vec::with_capacity(table_len);
        for i in 0..table_len {
            let entry = rd_u32(page_disk_bytes, byte_offset + i * 4).unwrap_or(0);
            let tri_start = entry & 0xFF;
            let tri_length = (entry >> 8) & 0xFF;
            let material_slot = (entry >> 16) & 0x3F;
            if tri_length > 0 && tri_start.saturating_add(tri_length) <= num_tris {
                ranges.push(NaniteMaterialRange {
                    tri_start,
                    tri_length,
                    material_slot,
                });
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
fn apply_delta_checked(
    cluster_index: usize,
    base: u32,
    delta: i32,
    num_verts: u32,
) -> Result<u32, NaniteDecodeError> {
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
        MeshTriangles {
            positions: self.positions,
            normals: self.normals,
            uvs: self.uv0,
            indices: self.indices,
            sections: self.sections,
            render_data_ptr,
            lod_index,
        }
    }
}

/// Decodes a UE 5.8.3 Nanite page (with or without leading `FFixupChunk`) into high-detail
/// [`DecodedNaniteCluster`] geometry, selecting clusters cleanly according to `target_lod_error`.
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
    let page_hdr = PageDiskHeader::parse(disk)?;

    if let Some(fixup) = fixup_opt {
        if fixup.num_clusters != 0 && u32::from(fixup.num_clusters) != page_hdr.num_clusters {
            return Err(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters));
        }
    }

    let num_clusters = page_hdr.num_clusters as usize;
    let cluster_hdrs_off = offsets::FPAGE_DISK_HEADER_SIZE;
    let cluster_hdrs_end = cluster_hdrs_off
        .checked_add(num_clusters.checked_mul(offsets::FCLUSTER_DISK_HEADER_SIZE).ok_or(
            NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters),
        )?)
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
                words[stripe * 4 + lane] = rd_u32(disk, base + lane * 4).ok_or(
                    NaniteDecodeError::TruncatedHeader("FPackedCluster"),
                )?;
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
        let cluster = decode_single_cluster(
            c,
            disk,
            &page_hdr,
            &disk_headers[c],
            &packed_clusters[c],
        )?;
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
                (c.flags & (offsets::NANITE_CLUSTER_FLAG_FULL_LEAF | offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF))
                    != 0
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
        decode_packed_indices(
            cluster_index,
            &disk[idx_off..],
            num_tris,
            num_verts,
            hdr.bits_per_index,
        )?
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
            let range = disk
                .get(off..off + offsets::FUV_RANGE_SIZE)
                .and_then(UvRange::parse)
                .ok_or(NaniteDecodeError::InvalidOffset {
                    field: "DecodeInfoOffset",
                    offset: off,
                    limit: disk.len(),
                })?;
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

        for vi in 0..(num_verts as usize) {
            let vert_start_bit = attr_r.bit_pos();

            let n = if hdr.normal_precision > 0 {
                let oct_x = attr_r.read_bits(hdr.normal_precision)?;
                let oct_y = attr_r.read_bits(hdr.normal_precision)?;
                decode_octahedral_normal(oct_x, oct_y, hdr.normal_precision)
            } else {
                [0.0, 0.0, 1.0]
            };
            normals.push(n);

            let t = if hdr.has_tangents && hdr.tangent_precision > 0 {
                let binormal_neg = attr_r.read_bit()?;
                let angle_q = attr_r.read_bits(hdr.tangent_precision)?;
                decode_tangent_from_normal(n, angle_q, hdr.tangent_precision, binormal_neg)
            } else {
                orthonormal_tangent(n)
            };
            tangents.push(t);

            if has_color_bits {
                for &cb in &hdr.color_bits {
                    let _ = attr_r.read_bits(u32::from(cb))?;
                }
            }

            if let Some(r0) = uv_ranges.first() {
                let qu = attr_r.read_bits(u32::from(r0.num_bits[0]))?;
                let qv = attr_r.read_bits(u32::from(r0.num_bits[1]))?;
                uv0.push(dequantize_uv(r0, qu, qv));
            } else {
                let p = positions[vi];
                uv0.push([p[0] * 0.005, p[1] * 0.005]);
            }

            if let (Some(r1), Some(ref mut uv1_vec)) = (uv_ranges.get(1), &mut uv1) {
                let qu = attr_r.read_bits(u32::from(r1.num_bits[0]))?;
                let qv = attr_r.read_bits(u32::from(r1.num_bits[1]))?;
                uv1_vec.push(dequantize_uv(r1, qu, qv));
            }

            // Skip any extra UV2/UV3 channels present in the stream to keep vertex alignment intact.
            for extra in uv_ranges.iter().skip(2) {
                let _ = attr_r.read_bits(u32::from(extra.num_bits[0]))?;
                let _ = attr_r.read_bits(u32::from(extra.num_bits[1]))?;
            }

            // If BitsPerAttribute specifies a fixed per-vertex stride wider than what we read, advance.
            if hdr.bits_per_attribute > 0 {
                let target_bit = vert_start_bit.saturating_add(hdr.bits_per_attribute as usize);
                if target_bit > attr_r.bit_pos() && target_bit <= attr_r.total_bits {
                    attr_r.seek_bit(target_bit)?;
                }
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
        tangents = normals.iter().map(|&n| orthonormal_tangent(n)).collect();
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

    // 5. Decode material ranges (fast-path inline or slow-path table).
    let material_ranges =
        decode_material_ranges(cluster_index, hdr.material_encoding, num_tris, disk)?;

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

        if cluster.tangents.len() == cluster.positions.len() {
            tangents.extend_from_slice(&cluster.tangents);
        } else {
            for &n in &normals[base_vertex as usize..] {
                tangents.push(orthonormal_tangent(n));
            }
        }

        if cluster.uv0.len() == cluster.positions.len() {
            uv0.extend_from_slice(&cluster.uv0);
        } else {
            for p in &cluster.positions {
                uv0.push([p[0] * 0.005, p[1] * 0.005]);
            }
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

/// Parsed page headers ready for multi-page hierarchy & LOD cluster selection without decoding
/// unselected clusters.
struct ParsedNanitePage {
    disk_offset: usize,
    raw_bytes: Vec<u8>,
    page_hdr: PageDiskHeader,
    disk_headers: Vec<ClusterDiskHeader>,
    packed_clusters: Vec<PackedClusterHeader>,
}

fn parse_nanite_page_headers(
    page_bytes: Vec<u8>,
    position_precision: i32,
    normal_precision: i32,
) -> Result<ParsedNanitePage, NaniteDecodeError> {
    let (fixup_opt, disk) = strip_fixup_chunk(&page_bytes)?;
    let disk_offset = page_bytes.len() - disk.len();
    let page_hdr = PageDiskHeader::parse(disk)?;

    if let Some(fixup) = fixup_opt {
        if fixup.num_clusters != 0 && u32::from(fixup.num_clusters) != page_hdr.num_clusters {
            return Err(NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters));
        }
    }

    let num_clusters = page_hdr.num_clusters as usize;
    let cluster_hdrs_off = offsets::FPAGE_DISK_HEADER_SIZE;
    let cluster_hdrs_end = cluster_hdrs_off
        .checked_add(num_clusters.checked_mul(offsets::FCLUSTER_DISK_HEADER_SIZE).ok_or(
            NaniteDecodeError::InvalidClusterCount(page_hdr.num_clusters),
        )?)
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
                words[stripe * 4 + lane] = rd_u32(disk, base + lane * 4)
                    .ok_or(NaniteDecodeError::TruncatedHeader("FPackedCluster"))?;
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
        page_hdr,
        disk_headers,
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
                    let parent_too_coarse = threshold <= 0.0
                        || child.max_parent_lod_error > threshold
                        || child.max_parent_lod_error <= 0.0;
                    if !parent_too_coarse {
                        continue;
                    }
                    let (raw_page, first_cluster) = child.leaf_page_and_cluster();
                    let Some(page_idx) = resolve_leaf_page_index(raw_page, root_page_index, pages)
                    else {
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
                    if next_idx < nodes.len()
                        && (threshold <= 0.0 || child.max_parent_lod_error > threshold)
                    {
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
    let has_streaming = candidates.iter().any(|&(p, _)| p >= num_root_pages);
    let all_streaming_loaded = total_pages > num_root_pages as usize
        && (num_root_pages..total_pages as u32).all(|p| pages.contains_key(&p));

    if threshold <= 0.0 {
        if has_streaming {
            // Streaming leaf pages are available: prefer FULL_LEAF clusters everywhere (both root
            // FULL_LEAF clusters that have no finer children and streaming FULL_LEAF clusters),
            // NEVER double-drawing coarse ROOT_LEAF-only parents whose children are resident!
            let full_leaves: Vec<(u32, usize)> = candidates
                .iter()
                .copied()
                .filter(|&(p, c)| {
                    (pages[&p].packed_clusters[c].flags & offsets::NANITE_CLUSTER_FLAG_FULL_LEAF)
                        != 0
                })
                .collect();
            let streaming_leaves: Vec<(u32, usize)> = candidates
                .iter()
                .copied()
                .filter(|&(p, c)| {
                    p >= num_root_pages
                        && (pages[&p].packed_clusters[c].flags
                            & (offsets::NANITE_CLUSTER_FLAG_FULL_LEAF
                                | offsets::NANITE_CLUSTER_FLAG_STREAMING_LEAF))
                            != 0
                })
                .collect();

            if all_streaming_loaded && !full_leaves.is_empty() {
                return full_leaves;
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
                    let is_root_leaf =
                        p < num_root_pages && (hdr.flags & offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF) != 0;
                    if is_full_leaf
                        || is_stream_leaf
                        || (is_root_leaf && !streaming_groups.contains(&hdr.group_index))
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
                        & (offsets::NANITE_CLUSTER_FLAG_FULL_LEAF
                            | offsets::NANITE_CLUSTER_FLAG_ROOT_LEAF))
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
    let meta = read_static_mesh_nanite_header(reader, static_mesh_ptr)?;
    if !meta.has_resident_root_data() && !meta.has_resident_streamable_pages() {
        return None;
    }
    let states = read_nanite_page_streaming_states(reader, &meta)?;
    if states.is_empty() {
        return None;
    }

    let mut parsed_pages: BTreeMap<u32, ParsedNanitePage> = BTreeMap::new();
    let mut root_pages_decoded = 0usize;
    let mut streamable_pages_decoded = 0usize;

    // 1. Always decode CPU-resident RootData pages (0..NumRootPages).
    let root_count = meta.num_root_pages.min(states.len() as u32);
    for root_idx in 0..root_count {
        let Some(page_bytes) = read_nanite_root_page_bytes(reader, &meta, &states, root_idx) else {
            continue;
        };
        if let Ok(parsed) = parse_nanite_page_headers(
            page_bytes,
            meta.position_precision,
            meta.normal_precision,
        ) {
            parsed_pages.insert(root_idx, parsed);
            root_pages_decoded += 1;
        }
    }

    // 2. Decode any CPU-resident streaming leaf pages from StreamablePages (FByteBulkData +0x10).
    if meta.has_resident_streamable_pages() {
        for page_idx in root_count..(states.len() as u32) {
            let Some(page_bytes) =
                read_nanite_streamable_page_bytes(reader, &meta, &states, page_idx)
            else {
                continue;
            };
            if let Ok(parsed) = parse_nanite_page_headers(
                page_bytes,
                meta.position_precision,
                meta.normal_precision,
            ) {
                parsed_pages.insert(page_idx, parsed);
                streamable_pages_decoded += 1;
            }
        }
    }

    // 3. Opportunistically pick up any CPU-staged leaf pages currently queued in GStreamingManager::PendingPages.
    if exe_base != 0
        && meta.is_registered_in_streaming_manager()
        && (states.len() as u32) > root_count
    {
        let staged = read_streaming_manager_staged_pages(reader, exe_base, &meta, &states);
        for (page_idx, page_bytes) in staged {
            if parsed_pages.contains_key(&page_idx) {
                continue;
            }
            if let Ok(parsed) = parse_nanite_page_headers(
                page_bytes,
                meta.position_precision,
                meta.normal_precision,
            ) {
                parsed_pages.insert(page_idx, parsed);
                streamable_pages_decoded += 1;
            }
        }
    }

    if parsed_pages.is_empty() {
        return None;
    }

    let nodes = read_nanite_hierarchy_nodes(reader, &meta).unwrap_or_default();
    let root_offsets = read_nanite_hierarchy_root_offsets(reader, &meta).unwrap_or_default();
    let total_source_clusters: usize = parsed_pages
        .values()
        .map(|p| p.packed_clusters.len())
        .sum();

    let selected_keys = select_multipage_cluster_keys(
        &parsed_pages,
        &nodes,
        &root_offsets,
        meta.num_root_pages,
        states.len(),
        meta.root_page_index,
        target_lod_error,
    );

    let mut all_clusters = Vec::with_capacity(selected_keys.len());
    for (page_idx, cluster_idx) in selected_keys {
        let Some(page) = parsed_pages.get(&page_idx) else {
            continue;
        };
        let disk = &page.raw_bytes[page.disk_offset..];
        if let Ok(cluster) = decode_single_cluster(
            cluster_idx,
            disk,
            &page.page_hdr,
            &page.disk_headers[cluster_idx],
            &page.packed_clusters[cluster_idx],
        ) {
            all_clusters.push(cluster);
        }
    }
    if all_clusters.is_empty() {
        return None;
    }
    let mut mesh = merge_clusters_to_mesh(&all_clusters);
    mesh.source_cluster_count = total_source_clusters;
    mesh.selected_cluster_count = all_clusters.len();
    mesh.root_pages_decoded = root_pages_decoded;
    mesh.streamable_pages_decoded = streamable_pages_decoded;
    if mesh.positions.is_empty() || mesh.indices.is_empty() {
        None
    } else {
        Some(mesh)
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
    }

    /// Builds a valid UE 5.8.3 binary Nanite page (with optional leading `FFixupChunk`)
    /// matching our verified `FFixupChunk` + `FPageDiskHeader` + `FClusterDiskHeader[]` + SOA `FPackedCluster[]` layout.
    fn build_synthetic_nanite_page(with_fixup: bool, specs: &[SynthClusterSpec]) -> Vec<u8> {
        let num_clusters = specs.len();
        let num_tex_coords = if specs.iter().any(|s| s.uv1_range.is_some()) { 2u32 } else { 1u32 };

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
                disk[soff..soff + sbytes.len().min(16)]
                    .copy_from_slice(&sbytes[..sbytes.len().min(16)]);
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
            let uv_count = if s.uv1_range.is_some() { 2u32 } else { 1u32 };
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
                    disk[base + lane * 4..base + lane * 4 + 4]
                        .copy_from_slice(&words[stripe * 4 + lane].to_le_bytes());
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
        assert!(matches!(eof_r.read_bits(1), Err(NaniteDecodeError::BitStreamEof { .. })));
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
        write_at(&mut mem_bytes, MESH + offsets::USTATIC_MESH_RENDER_DATA, &RENDER_DATA.to_le_bytes());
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
            }],
        );
        let page_len = synth_page.len() as u32;
        write_at(&mut mem_bytes, ROOT_DATA, &synth_page);

        // RootData TArray<u8> at +0x00
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_ROOT_DATA, &ROOT_DATA.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8, &page_len.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12, &page_len.to_le_bytes());

        // HierarchyNodes TArray<FPackedHierarchyNode> at +0x38 (1 node = 240B)
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_HIERARCHY_NODES, &HIERARCHY.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_HIERARCHY_NODES + 8, &1u32.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_HIERARCHY_NODES + 12, &1u32.to_le_bytes());

        // Populate 1 leaf slice in HierarchyNodes[0] child 0 (page 0, cluster 0, count 1)
        write_at(&mut mem_bytes, HIERARCHY + 0x4C, &(u32::from(f32_to_f16(0.0)) | (u32::from(f32_to_f16(5.0)) << 16)).to_le_bytes());
        write_at(&mut mem_bytes, HIERARCHY + 0x80, &10.0f32.to_le_bytes());
        write_at(&mut mem_bytes, HIERARCHY + 0x8C, &0u32.to_le_bytes()); // page 0, cluster 0
        write_at(&mut mem_bytes, HIERARCHY + 0xC4, &((1u32 << 1) | 1).to_le_bytes()); // is_leaf=1, count=1
        // Mark children 1..4 disabled
        for child in 1..4u64 {
            write_at(&mut mem_bytes, HIERARCHY + 0x8C + child * 16, &u32::MAX.to_le_bytes());
        }

        // PageStreamingStates TArray<FPageStreamingState> at +0x58 (1 entry = 20B)
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES, &PAGE_STATES.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8, &1u32.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12, &1u32.to_le_bytes());
        write_at(&mut mem_bytes, PAGE_STATES + 0x00, &0u32.to_le_bytes()); // bulk_offset
        write_at(&mut mem_bytes, PAGE_STATES + 0x04, &page_len.to_le_bytes()); // bulk_size
        write_at(&mut mem_bytes, PAGE_STATES + 0x08, &(page_len - 52).to_le_bytes()); // page_size
        write_at(&mut mem_bytes, PAGE_STATES + 0x10, &0u16.to_le_bytes()); // deps_num
        write_at(&mut mem_bytes, PAGE_STATES + 0x12, &[2u8, offsets::NANITE_PAGE_FLAG_RELATIVE_ENCODING]);

        // Scalar metadata (+0xD4..+0x120)
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES, &1u32.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION, &4i32.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION, &9i32.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_NUM_INPUT_TRIANGLES, &12_345u32.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_NUM_CLUSTERS, &96u32.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_NUM_INPUT_VERTICES, &8_192u32.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_NUM_INPUT_MESHES, &1u16.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_NUM_INPUT_TEXCOORDS, &1u16.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_RUNTIME_RESOURCE_ID, &7u32.to_le_bytes());
        write_at(&mut mem_bytes, NANITE_RES + offsets::FRESOURCES_ROOT_PAGE_INDEX, &3i32.to_le_bytes());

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
            material_table_entries: vec![
                (0u32) | (2u32 << 8) | (5u32 << 16),
                (2u32) | (1u32 << 8) | (9u32 << 16),
            ],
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
            Err(NaniteDecodeError::InvalidVertexIndex { vertex: 5, num_verts: 3, .. })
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
            ("FStaticMeshRenderData::NaniteResourcesPtr (+0x40) in InitResources", 0x0364_8160, &[0x49, 0x8B, 0x4F, 0x40]),
            ("FStaticMeshRenderData::NaniteResourcesPtr (+0x40) in Serialize", 0x0364_A905, &[0x48, 0x8B, 0x4E, 0x40]),
            ("NANITE_FIXUP_MAGIC (0x464E) in ApplyFixups", 0x0349_C511, &[0x3D, 0x4E, 0x46, 0x00, 0x00]),
            ("Nanite::FResources::NumRootPages (+0xD4) in Add", 0x0349_2D32, &[0x8B, 0x97, 0xD4, 0x00, 0x00, 0x00]),
            ("Nanite::FResources::NumInputTriangles (+0xE4)", 0x0364_8A81, &[0x44, 0x8B, 0xB2, 0xE4, 0x00, 0x00, 0x00]),
            ("Nanite::FResources::NumInputVertices (+0xEC)", 0x0364_8A92, &[0x8B, 0xB2, 0xEC, 0x00, 0x00, 0x00]),
            ("sizeof(FPackedHierarchyNode) = 0xF0 (240B)", 0x0348_7DAE, &[0x4C, 0x69, 0xC0, 0xF0, 0x00, 0x00, 0x00]),
            ("sizeof(FPageStreamingState) = 0x14 (20B)", 0x0348_7CAE, &[0xB9, 0x14, 0x00, 0x00, 0x00]),
            ("NANITE_ROOT_PAGE_GPU_SIZE_BITS = 15 (32 KiB)", 0x0349_E2C7, &[0x41, 0xC1, 0xE1, 0x0F]),
            ("NANITE_STREAMING_PAGE_GPU_SIZE_BITS = 17 (128 KiB)", 0x0349_DC76, &[0x41, 0xC1, 0xE4, 0x11]),
            ("PageDependencies TArray<u16> (+0x68) in InstallReadyPages", 0x0349_FAB5, &[0x49, 0x8B, 0x47, 0x68]),
            ("FByteBulkData 5B BulkDataSize (+0x08..+0x0C) in FBulkData::Copy", 0x017E_C06F, &[0x0F, 0xB6, 0x41, 0x0B]),
            ("FByteBulkData BULKDATA_FLAG_OWNED_PTR (0x40000000) check", 0x017E_C0BD, &[0xF7, 0x41, 0x14, 0x00, 0x00, 0x00, 0x40]),
            ("FOwnedBulkDataPtr::MappedRegion (+0x10) -> MappedPtr (+0x08)", 0x017E_C0D3, &[0x48, 0x8B, 0x5B, 0x10, 0x48, 0x85, 0xDB, 0x74, 0x04, 0x48, 0x8B, 0x5B, 0x08]),
            ("GStreamingManager global RVA (0x0DAB3490) -> InstallReadyPages", 0x0349_EF22, &[0x48, 0x8D, 0x0D, 0x67, 0x45, 0x61, 0x0A]),
            ("FStreamingManager::PendingPages (+0x5B0) in InstallReadyPages", 0x0349_F826, &[0x48, 0x8B, 0x87, 0xB0, 0x05, 0x00, 0x00]),
            ("FStreamingManager::RegisteredVirtualPages (+0x580) in InstallReadyPages", 0x0349_F8FD, &[0x48, 0x8B, 0x8F, 0x80, 0x05, 0x00, 0x00]),
            ("FPendingPage::InstallKey.PageIndex (+0x18) in InstallReadyPages", 0x0349_F8DE, &[0x48, 0x63, 0x4E, 0x18]),
            ("FPendingPage::Memory handle double-deref in InstallReadyPages", 0x0349_F8B8, &[0x48, 0x8B, 0x06, 0x4C, 0x8B, 0x30]),
        ];

        for &(label, rva, expected) in anchors {
            let file_off = rva_to_file_off(rva).unwrap_or_else(|| panic!("unmapped RVA 0x{rva:08X} for {label}"));
            f.seek(SeekFrom::Start(file_off)).unwrap();
            let mut actual = vec![0u8; expected.len()];
            f.read_exact(&mut actual).unwrap();
            assert_eq!(actual.as_slice(), expected, "machine-code mismatch at 0x{rva:08X} ({label})");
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
            assert!(dot > 0.999, "octahedral normal mismatch for {dir:?}: got {dec:?} (dot={dot})");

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
                q_positions: vec![
                    [0, 0, 0],
                    [20, 0, 0],
                    [20, 20, 0],
                    [0, 20, 0],
                    [10, 10, 20],
                ],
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
            }],
        );
        let clusters = decode_nanite_page(&page, 2, 0, 0.0).unwrap();
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].material_ranges.len(), 3);
        assert_eq!(clusters[0].material_ranges[0], NaniteMaterialRange { tri_start: 0, tri_length: 2, material_slot: 1 });
        assert_eq!(clusters[0].material_ranges[1], NaniteMaterialRange { tri_start: 2, tri_length: 1, material_slot: 4 });
        assert_eq!(clusters[0].material_ranges[2], NaniteMaterialRange { tri_start: 3, tri_length: 1, material_slot: 7 });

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
        let make_slice = |min_err: f32, max_parent_err: f32, child_ref: u32, is_leaf: bool, count: u32| {
            HierarchyNodeSlice {
                lod_bounds: [0.0, 0.0, 0.0, 100.0],
                box_bounds_center: [0.0; 3],
                box_bounds_extent: [50.0; 3],
                min_lod_error: min_err,
                max_parent_lod_error: max_parent_err,
                child_start_reference: child_ref,
                resource_page_range_key: 0,
                misc2_word1: if is_leaf { (count << 1) | 1 } else { 0 },
                misc2_word2: 0,
            }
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
        assert!(near_refs.iter().any(|r| r.page_index == 1 && r.first_cluster == 2 && r.num_clusters == 3));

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

        write_at(&mut buf, MESH + offsets::USTATIC_MESH_RENDER_DATA, &RENDER_DATA.to_le_bytes());
        write_at(&mut buf, RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR, &NANITE_RES.to_le_bytes());
        write_at(&mut buf, ROOT_DATA, &p0);
        write_at(&mut buf, ROOT_DATA + p0.len() as u64, &p1);

        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_ROOT_DATA, &ROOT_DATA.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8, &(total_root as u32).to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12, &(total_root as u32).to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES, &PAGE_STATES.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8, &2u32.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12, &2u32.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES, &2u32.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION, &2i32.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION, &8i32.to_le_bytes());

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
                q_positions: vec![
                    [0, 0, 0],
                    [20, 0, 0],
                    [40, 0, 0],
                    [0, 20, 0],
                    [20, 20, 12],
                    [0, 40, 8],
                ],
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
            }],
        );

        let mut buf = vec![0u8; 0x4000];
        let write_at = |b: &mut [u8], addr: u64, data: &[u8]| {
            let off = (addr - BASE) as usize;
            b[off..off + data.len()].copy_from_slice(data);
        };

        write_at(&mut buf, MESH + offsets::USTATIC_MESH_RENDER_DATA, &RENDER_DATA.to_le_bytes());
        write_at(
            &mut buf,
            RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR,
            &NANITE_RES.to_le_bytes(),
        );
        write_at(&mut buf, ROOT_DATA, &root_page);
        write_at(&mut buf, STREAM_DATA, &stream_page);

        // RootData TArray<u8>
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_ROOT_DATA, &ROOT_DATA.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8, &(root_page.len() as u32).to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12, &(root_page.len() as u32).to_le_bytes());

        // StreamablePages (FByteBulkData at +0x10) using FOwnedBulkDataPtr -> MappedRegion -> MappedPtr!
        write_at(&mut buf, OWNED_BULK + offsets::FOWNED_BULK_DATA_ALLOCATED_PTR, &0u64.to_le_bytes());
        write_at(&mut buf, OWNED_BULK + offsets::FOWNED_BULK_DATA_MAPPED_REGION, &MAPPED_REGION.to_le_bytes());
        write_at(&mut buf, MAPPED_REGION + offsets::IMAPPED_FILE_REGION_MAPPED_PTR, &STREAM_DATA.to_le_bytes());

        let bulk_base = NANITE_RES + offsets::FRESOURCES_STREAMABLE_PAGES;
        write_at(&mut buf, bulk_base + offsets::FBULKDATA_DATA_PTR, &OWNED_BULK.to_le_bytes());
        let stream_sz_bytes = (stream_page.len() as u64).to_le_bytes();
        write_at(&mut buf, bulk_base + offsets::FBULKDATA_SIZE_5B, &stream_sz_bytes[..5]);
        write_at(
            &mut buf,
            bulk_base + offsets::FBULKDATA_FLAGS,
            &offsets::FBULKDATA_FLAG_OWNED_PTR.to_le_bytes(),
        );

        // PageStreamingStates (2 pages: page 0 = root, page 1 = streamable)
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES, &PAGE_STATES.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8, &2u32.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12, &2u32.to_le_bytes());
        // State 0
        write_at(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
        write_at(&mut buf, PAGE_STATES + 4, &(root_page.len() as u32).to_le_bytes());
        write_at(&mut buf, PAGE_STATES + 8, &((root_page.len() - 52) as u32).to_le_bytes());
        // State 1
        let s1 = PAGE_STATES + offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
        write_at(&mut buf, s1, &0u32.to_le_bytes());
        write_at(&mut buf, s1 + 4, &(stream_page.len() as u32).to_le_bytes());
        write_at(&mut buf, s1 + 8, &((stream_page.len() - 52) as u32).to_le_bytes());

        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES, &1u32.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION, &2i32.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION, &8i32.to_le_bytes());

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
        write_at(&mut buf, MESH + offsets::USTATIC_MESH_RENDER_DATA, &RENDER_DATA.to_le_bytes());
        write_at(&mut buf, RENDER_DATA + offsets::FSTATIC_MESH_RENDER_DATA_NANITE_RESOURCES_PTR, &NANITE_RES.to_le_bytes());
        write_at(&mut buf, ROOT_DATA, &root_page);
        write_at(&mut buf, STAGED_PAGE, &staged_leaf);

        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_ROOT_DATA, &ROOT_DATA.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 8, &(root_page.len() as u32).to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_ROOT_DATA + 12, &(root_page.len() as u32).to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES, &PAGE_STATES.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 8, &2u32.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_PAGE_STREAMING_STATES + 12, &2u32.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_NUM_ROOT_PAGES, &1u32.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_POSITION_PRECISION, &2i32.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_NORMAL_PRECISION, &8i32.to_le_bytes());
        let res_id = 5u32;
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_RUNTIME_RESOURCE_ID, &res_id.to_le_bytes());
        write_at(&mut buf, NANITE_RES + offsets::FRESOURCES_ROOT_PAGE_INDEX, &0i32.to_le_bytes());

        // PageStreamingStates[0] = root, [1] = streaming leaf
        write_at(&mut buf, PAGE_STATES, &0u32.to_le_bytes());
        write_at(&mut buf, PAGE_STATES + 4, &(root_page.len() as u32).to_le_bytes());
        write_at(&mut buf, PAGE_STATES + 8, &((root_page.len() - 52) as u32).to_le_bytes());
        let s1 = PAGE_STATES + offsets::FPAGE_STREAMING_STATE_STRIDE as u64;
        write_at(&mut buf, s1, &0u32.to_le_bytes());
        write_at(&mut buf, s1 + 4, &(staged_leaf.len() as u32).to_le_bytes());
        write_at(&mut buf, s1 + 8, &((staged_leaf.len() - 52) as u32).to_le_bytes());

        // Populate GStreamingManager::PendingPages (+0x5B0) with 1 staged leaf entry for (res_id=5, page=1)
        write_at(&mut buf, MEM_HANDLE, &STAGED_PAGE.to_le_bytes());
        write_at(&mut buf, PENDING_ARR + offsets::FSM_PENDING_PAGE_MEM_HANDLE, &MEM_HANDLE.to_le_bytes());
        write_at(&mut buf, PENDING_ARR + offsets::FSM_PENDING_PAGE_GPU_INDEX, &12u32.to_le_bytes());
        write_at(&mut buf, PENDING_ARR + offsets::FSM_PENDING_PAGE_RESOURCE_ID, &res_id.to_le_bytes());
        write_at(&mut buf, PENDING_ARR + offsets::FSM_PENDING_PAGE_INDEX, &1u32.to_le_bytes());
        write_at(&mut buf, HIGH_SM + offsets::FSM_PENDING_PAGES, &PENDING_ARR.to_le_bytes());
        write_at(&mut buf, HIGH_SM + offsets::FSM_PENDING_PAGES + 8, &1u32.to_le_bytes());
        write_at(&mut buf, HIGH_SM + offsets::FSM_PENDING_PAGES + 12, &1u32.to_le_bytes());

        // Populate GStreamingManager::RegisteredResources (+0x10) & RegisteredVirtualPages (+0x580)
        write_at(&mut buf, HIGH_SM + offsets::FSM_REGISTERED_RESOURCES_DATA, &REG_RES.to_le_bytes());
        write_at(&mut buf, HIGH_SM + offsets::FSM_REGISTERED_RESOURCES_NUM, &8u32.to_le_bytes());
        let slot_addr = REG_RES + u64::from(res_id) * offsets::FSM_REGISTERED_RESOURCE_STRIDE as u64;
        write_at(&mut buf, slot_addr + offsets::FSM_REGISTERED_RESOURCE_PTR, &NANITE_RES.to_le_bytes());
        write_at(&mut buf, slot_addr + offsets::FSM_REGISTERED_RESOURCE_ID, &res_id.to_le_bytes());
        write_at(&mut buf, slot_addr + offsets::FSM_REGISTERED_RESOURCE_VPAGE_START, &0u32.to_le_bytes());
        write_at(&mut buf, slot_addr + offsets::FSM_REGISTERED_RESOURCE_FLAGS, &0u32.to_le_bytes());

        write_at(&mut buf, HIGH_SM + offsets::FSM_REGISTERED_VIRTUAL_PAGES, &VPAGES_ARR.to_le_bytes());
        write_at(&mut buf, HIGH_SM + offsets::FSM_REGISTERED_VIRTUAL_PAGES + 8, &4u32.to_le_bytes());
        write_at(&mut buf, HIGH_SM + offsets::FSM_REGISTERED_VIRTUAL_PAGES + 12, &4u32.to_le_bytes());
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
}

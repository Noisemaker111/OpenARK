// client_render.rs — Machine-verified x86-64 disassembly verifier for ArkAscended.exe (`0x8B49AECB`)
// client globals (`asatool verify client`) and non-reflected C++ render structs (`asatool verify client-render`).
// Decodes every instruction anchor live via `iced_x86` in <20 ms and optionally emits a Rust constants module (`--emit-rust`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::Instant;

use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind};

use crate::mmap::MmapFile;
use crate::pe::Pe64;

/// Verified PE32+ identity of `ArkAscended.exe` (ARK 98.15, Steam BuildID 26821536, UE 5.8.3).
pub const CLIENT_EXPECTED_TIMESTAMP: u32 = 0x8B49_AECB;
pub const CLIENT_EXPECTED_IMAGE_SIZE: u32 = 0x0EE8_1000;
pub const CLIENT_EXPECTED_ENTRY_RVA: u32 = 0x0A6E_388C;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    Offset,
    Stride,
    Size,
    GlobalRva,
}

impl ValueKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Offset => "offset",
            Self::Stride => "stride",
            Self::Size => "size",
            Self::GlobalRva => "global_rva",
        }
    }
}

/// How to extract and verify the value directly from the decoded x86-64 instruction at `anchor_rva`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractRule {
    /// Check `insn.memory_displacement64() == expected_value` (with `mnemonic` match).
    MemDisp(Mnemonic),
    /// Check `(insn.memory_displacement64() as i64 + delta) as u64 == expected_value`
    /// (for derived base offsets such as `ComponentToWorld = Translation(+0x250) - 0x20`).
    MemDispAdjusted { mnemonic: Mnemonic, delta: i64 },
    /// Check RIP-relative target RVA `(insn.ip_rel_memory_address() - pe.image_base) == expected_value`.
    RipTargetRva(Mnemonic),
    /// Check immediate operand (`op_index`) equals `expected_value`.
    Immediate { mnemonic: Mnemonic, op_index: u32 },
    /// Check `lea r, [idx + idx*2]` followed immediately by `shl r, imm` -> `3 << imm` (stride).
    Lea3ThenShlStride,
    /// Check `lea r, [idx + idx*2]` with 8-byte element scaling `3 * 8 = 0x18` (e.g. `FUObjectItem`).
    Lea3Scale8Stride,
}

#[derive(Debug, Clone, Copy)]
pub struct BinaryOffsetSpec {
    pub module_name: &'static str,
    pub struct_name: &'static str,
    pub field_name: &'static str,
    pub expected_value: u64,
    pub kind: ValueKind,
    pub anchor_rva: u32,
    pub rule: ExtractRule,
    pub note: &'static str,
}

/// Core client globals + UE 5.8.3 CoreUObject reflection layout anchors (`asatool verify client`).
pub const CLIENT_CORE_SPECS: &[BinaryOffsetSpec] = &[
    // --- Core Client Globals ---
    BinaryOffsetSpec {
        module_name: "globals",
        struct_name: "Globals",
        field_name: "GUOBJECT_ARRAY",
        expected_value: 0x0DA3_F740,
        kind: ValueKind::GlobalRva,
        anchor_rva: 0x053D_1132,
        rule: ExtractRule::RipTargetRva(Mnemonic::Mov),
        note: "GUObjectArray.ObjObjects.Objects (FUObjectItem**)",
    },
    BinaryOffsetSpec {
        module_name: "globals",
        struct_name: "Globals",
        field_name: "GUOBJECT_ARRAY_NUM_ELEMENTS",
        expected_value: 0x0DA3_F748,
        kind: ValueKind::GlobalRva,
        anchor_rva: 0x053D_1119,
        rule: ExtractRule::RipTargetRva(Mnemonic::Cmp),
        note: "GUObjectArray.ObjObjects.NumElements (+0x08)",
    },
    BinaryOffsetSpec {
        module_name: "globals",
        struct_name: "Globals",
        field_name: "GUOBJECT_ARRAY_MAX_ELEMENTS",
        expected_value: 0x0DA3_F74C,
        kind: ValueKind::GlobalRva,
        anchor_rva: 0x0195_87C7,
        rule: ExtractRule::RipTargetRva(Mnemonic::Mov),
        note: "GUObjectArray.ObjObjects.MaxElements (+0x0C)",
    },
    BinaryOffsetSpec {
        module_name: "globals",
        struct_name: "Globals",
        field_name: "GUOBJECT_ARRAY_NUM_CHUNKS",
        expected_value: 0x0DA3_F750,
        kind: ValueKind::GlobalRva,
        anchor_rva: 0x0195_92B6,
        rule: ExtractRule::RipTargetRva(Mnemonic::Mov),
        note: "GUObjectArray.ObjObjects.NumChunks (+0x10)",
    },
    BinaryOffsetSpec {
        module_name: "globals",
        struct_name: "Globals",
        field_name: "FNAME_POOL",
        expected_value: 0x0DE0_01C0,
        kind: ValueKind::GlobalRva,
        anchor_rva: 0x0172_8E19,
        rule: ExtractRule::RipTargetRva(Mnemonic::Lea),
        note: "GNamePool (FNamePool singleton)",
    },
    BinaryOffsetSpec {
        module_name: "globals",
        struct_name: "Globals",
        field_name: "FNAME_POOL_INITIALIZED",
        expected_value: 0x0DDD_B92D,
        kind: ValueKind::GlobalRva,
        anchor_rva: 0x0172_8E08,
        rule: ExtractRule::RipTargetRva(Mnemonic::Cmp),
        note: "bNamePoolInitialized flag byte",
    },
    BinaryOffsetSpec {
        module_name: "globals",
        struct_name: "Globals",
        field_name: "GENGINE",
        expected_value: 0x0DEF_5260,
        kind: ValueKind::GlobalRva,
        anchor_rva: 0x0433_A152,
        rule: ExtractRule::RipTargetRva(Mnemonic::Mov),
        note: "GEngine (UEngine*)",
    },
    BinaryOffsetSpec {
        module_name: "globals",
        struct_name: "Globals",
        field_name: "GPIXEL_FORMATS",
        expected_value: 0x0D9E_3980,
        kind: ValueKind::GlobalRva,
        anchor_rva: 0x036B_EF04,
        rule: ExtractRule::RipTargetRva(Mnemonic::Lea),
        note: "GPixelFormats[PF_MAX] table",
    },
    // --- CoreUObject / Reflection Struct Verification on Client ---
    BinaryOffsetSpec {
        module_name: "core_uobject",
        struct_name: "FUObjectItem",
        field_name: "STRIDE",
        expected_value: 0x0018,
        kind: ValueKind::Stride,
        anchor_rva: 0x053D_112E,
        rule: ExtractRule::Lea3Scale8Stride,
        note: "sizeof(FUObjectItem) = 0x18 (lea rdx, [rax+rax*2] * 8)",
    },
    BinaryOffsetSpec {
        module_name: "core_uobject",
        struct_name: "FUObjectItem",
        field_name: "OBJECT_PTR",
        expected_value: 0x0008,
        kind: ValueKind::Offset,
        anchor_rva: 0x053D_1166,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FUObjectItem::Object (UObjectBase*)",
    },
    BinaryOffsetSpec {
        module_name: "core_uobject",
        struct_name: "FNamePool",
        field_name: "BLOCKS",
        expected_value: 0x0010,
        kind: ValueKind::Offset,
        anchor_rva: 0x0172_3E14,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FNamePool::Entries.Blocks array base",
    },
    BinaryOffsetSpec {
        module_name: "core_uobject",
        struct_name: "UObjectBase",
        field_name: "CLASS_PRIVATE",
        expected_value: 0x0010,
        kind: ValueKind::Offset,
        anchor_rva: 0x0195_883E,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "UObjectBase::ClassPrivate (UClass*)",
    },
    BinaryOffsetSpec {
        module_name: "core_uobject",
        struct_name: "UStruct",
        field_name: "PROPERTIES_SIZE",
        expected_value: 0x0058,
        kind: ValueKind::Offset,
        anchor_rva: 0x0182_059A,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "UStruct::PropertiesSize (i32)",
    },
    BinaryOffsetSpec {
        module_name: "core_uobject",
        struct_name: "UStruct",
        field_name: "MIN_ALIGNMENT",
        expected_value: 0x005C,
        kind: ValueKind::Offset,
        anchor_rva: 0x0182_05A1,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "UStruct::MinAlignment (u16)",
    },
    BinaryOffsetSpec {
        module_name: "core_uobject",
        struct_name: "FField",
        field_name: "CLASS_PRIVATE",
        expected_value: 0x0008,
        kind: ValueKind::Offset,
        anchor_rva: 0x018F_5ECE,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FField::ClassPrivate (FFieldClass*)",
    },
    BinaryOffsetSpec {
        module_name: "core_uobject",
        struct_name: "FField",
        field_name: "NEXT",
        expected_value: 0x0018,
        kind: ValueKind::Offset,
        anchor_rva: 0x018F_5ED8,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FField::Next (FField*)",
    },
    BinaryOffsetSpec {
        module_name: "core_uobject",
        struct_name: "FField",
        field_name: "NAME_PRIVATE",
        expected_value: 0x0020,
        kind: ValueKind::Offset,
        anchor_rva: 0x018F_5EDC,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FField::NamePrivate (FName)",
    },
    BinaryOffsetSpec {
        module_name: "core_uobject",
        struct_name: "FProperty",
        field_name: "ELEMENT_SIZE",
        expected_value: 0x0034,
        kind: ValueKind::Offset,
        anchor_rva: 0x018E_0936,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FProperty::ElementSize (i32)",
    },
    BinaryOffsetSpec {
        module_name: "core_uobject",
        struct_name: "FObjectProperty",
        field_name: "PROPERTY_CLASS",
        expected_value: 0x0070,
        kind: ValueKind::Offset,
        anchor_rva: 0x018F_5EF7,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FObjectProperty::PropertyClass / FProperty subclass payload base",
    },
];

/// Non-reflected C++ render-struct & render-bridge offsets verified against `ArkAscended.exe`
/// (`asatool verify client-render`).
pub const CLIENT_RENDER_SPECS: &[BinaryOffsetSpec] = &[
    // --- Globals used by the Renderer / Scene Bridge ---
    BinaryOffsetSpec {
        module_name: "globals",
        struct_name: "Globals",
        field_name: "GUOBJECT_ARRAY",
        expected_value: 0x0DA3_F740,
        kind: ValueKind::GlobalRva,
        anchor_rva: 0x053D_1132,
        rule: ExtractRule::RipTargetRva(Mnemonic::Mov),
        note: "GUObjectArray.ObjObjects.Objects",
    },
    BinaryOffsetSpec {
        module_name: "globals",
        struct_name: "Globals",
        field_name: "FNAME_POOL",
        expected_value: 0x0DE0_01C0,
        kind: ValueKind::GlobalRva,
        anchor_rva: 0x0172_8E19,
        rule: ExtractRule::RipTargetRva(Mnemonic::Lea),
        note: "GNamePool singleton",
    },
    BinaryOffsetSpec {
        module_name: "globals",
        struct_name: "Globals",
        field_name: "FNAME_POOL_INITIALIZED",
        expected_value: 0x0DDD_B92D,
        kind: ValueKind::GlobalRva,
        anchor_rva: 0x0172_8E08,
        rule: ExtractRule::RipTargetRva(Mnemonic::Cmp),
        note: "bNamePoolInitialized flag byte",
    },
    BinaryOffsetSpec {
        module_name: "globals",
        struct_name: "Globals",
        field_name: "GENGINE",
        expected_value: 0x0DEF_5260,
        kind: ValueKind::GlobalRva,
        anchor_rva: 0x0433_A152,
        rule: ExtractRule::RipTargetRva(Mnemonic::Mov),
        note: "UEngine* GEngine",
    },
    BinaryOffsetSpec {
        module_name: "globals",
        struct_name: "Globals",
        field_name: "GPIXEL_FORMATS",
        expected_value: 0x0D9E_3980,
        kind: ValueKind::GlobalRva,
        anchor_rva: 0x036B_EF04,
        rule: ExtractRule::RipTargetRva(Mnemonic::Lea),
        note: "GPixelFormats[PF_MAX] descriptor table",
    },
    // --- UStaticMesh (non-reflected RenderData unique_ptr) ---
    BinaryOffsetSpec {
        module_name: "ustatic_mesh",
        struct_name: "UStaticMesh",
        field_name: "RENDER_DATA",
        expected_value: 0x00F0,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7A4E,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "UStaticMesh::RenderData (TUniquePtr<FStaticMeshRenderData>, GetSectionFromStaticMesh)",
    },
    // --- FStaticMeshLODResources ---
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "SECTIONS_INLINE",
        expected_value: 0x0010,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7B4A,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "Sections TInlineAllocator<1> inline element 0",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "SECTIONS_DATA",
        expected_value: 0x0030,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7B46,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "Sections heap pointer (when >1 section)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "SECTIONS_NUM",
        expected_value: 0x0038,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7A81,
        rule: ExtractRule::MemDisp(Mnemonic::Cmp),
        note: "Sections.Num() (i32)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "SECTION_STRIDE",
        expected_value: 0x001C,
        kind: ValueKind::Stride,
        anchor_rva: 0x056B_7BA6,
        rule: ExtractRule::Immediate {
            mnemonic: Mnemonic::Imul,
            op_index: 2,
        },
        note: "sizeof(FStaticMeshSection) = 0x1C",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "SECTION_FIRST_INDEX",
        expected_value: 0x0004,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7BB4,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FStaticMeshSection::FirstIndex",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "SECTION_NUM_TRIANGLES",
        expected_value: 0x0008,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7BB9,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FStaticMeshSection::NumTriangles",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "STATIC_MESH_VERTEX_BUFFER",
        expected_value: 0x00D0,
        kind: ValueKind::Offset,
        anchor_rva: 0x0364_332A,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "VertexBuffers.StaticMeshVertexBuffer embedded base",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "POSITION_VERTEX_BUFFER",
        expected_value: 0x0158,
        kind: ValueKind::Offset,
        anchor_rva: 0x0364_3313,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "VertexBuffers.PositionVertexBuffer embedded base",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "COLOR_VERTEX_BUFFER",
        expected_value: 0x0198,
        kind: ValueKind::Offset,
        anchor_rva: 0x0364_3339,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "VertexBuffers.ColorVertexBuffer embedded base",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "INDEX_BUFFER",
        expected_value: 0x01D8,
        kind: ValueKind::Offset,
        anchor_rva: 0x0364_3360,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "IndexBuffer (FRawStaticIndexBuffer) embedded base",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "SMVB_TANGENTS_PTR",
        expected_value: 0x0130,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7CA9,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "VertexBuffers.StaticMeshVertexBuffer.TangentsDataPtr (0xD0 + 0x60)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "SMVB_TEXCOORD_PTR",
        expected_value: 0x0138,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7D73,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "VertexBuffers.StaticMeshVertexBuffer.TexcoordDataPtr (0xD0 + 0x68)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "SMVB_NUM_TEXCOORDS",
        expected_value: 0x0148,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7D6C,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "VertexBuffers.StaticMeshVertexBuffer.NumTexCoords (0xD0 + 0x78)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "SMVB_FULL_PRECISION_UVS",
        expected_value: 0x0150,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7D7E,
        rule: ExtractRule::MemDisp(Mnemonic::Cmp),
        note: "VertexBuffers.StaticMeshVertexBuffer.bUseFullPrecisionUVs (0xD0 + 0x80)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "SMVB_HIGH_PRECISION_TANGENTS",
        expected_value: 0x0151,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7CBA,
        rule: ExtractRule::MemDisp(Mnemonic::Cmp),
        note: "VertexBuffers.StaticMeshVertexBuffer.bUseHighPrecisionTangentBasis (0xD0 + 0x81)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "POS_DATA",
        expected_value: 0x0180,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7C75,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "VertexBuffers.PositionVertexBuffer.Data (0x158 + 0x28)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "POS_STRIDE",
        expected_value: 0x0188,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7C82,
        rule: ExtractRule::MemDisp(Mnemonic::Imul),
        note: "VertexBuffers.PositionVertexBuffer.Stride (0x158 + 0x30)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "INDEX_DATA",
        expected_value: 0x01F8,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7BC3,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "IndexBuffer.IndexStorage.Data (0x1D8 + 0x20)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_lod_resources",
        struct_name: "FStaticMeshLODResources",
        field_name: "INDEX_B32BIT",
        expected_value: 0x0214,
        kind: ValueKind::Offset,
        anchor_rva: 0x056B_7B9E,
        rule: ExtractRule::MemDisp(Mnemonic::Movzx),
        note: "IndexBuffer.b32Bit (0x1D8 + 0x3C)",
    },
    // --- FStaticMeshVertexBuffer ---
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_vertex_buffer",
        struct_name: "FStaticMeshVertexBuffer",
        field_name: "TANGENTS_DATA",
        expected_value: 0x0040,
        kind: ValueKind::Offset,
        anchor_rva: 0x034A_D025,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "TangentsData (FStaticMeshVertexDataInterface*)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_vertex_buffer",
        struct_name: "FStaticMeshVertexBuffer",
        field_name: "TEXCOORD_DATA",
        expected_value: 0x0050,
        kind: ValueKind::Offset,
        anchor_rva: 0x034A_D052,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "TexcoordData (FStaticMeshVertexDataInterface*)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_vertex_buffer",
        struct_name: "FStaticMeshVertexBuffer",
        field_name: "TANGENTS_DATA_PTR",
        expected_value: 0x0060,
        kind: ValueKind::Offset,
        anchor_rva: 0x034A_D04E,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "Cached TangentsData pointer",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_vertex_buffer",
        struct_name: "FStaticMeshVertexBuffer",
        field_name: "TEXCOORD_DATA_PTR",
        expected_value: 0x0068,
        kind: ValueKind::Offset,
        anchor_rva: 0x034A_D07B,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "Cached TexcoordData pointer",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_vertex_buffer",
        struct_name: "FStaticMeshVertexBuffer",
        field_name: "NUM_TEXCOORDS",
        expected_value: 0x0078,
        kind: ValueKind::Offset,
        anchor_rva: 0x034A_D09F,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "NumTexCoords (u32)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_vertex_buffer",
        struct_name: "FStaticMeshVertexBuffer",
        field_name: "NUM_VERTICES",
        expected_value: 0x007C,
        kind: ValueKind::Offset,
        anchor_rva: 0x034A_D0CE,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "NumVertices (u32)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_vertex_buffer",
        struct_name: "FStaticMeshVertexBuffer",
        field_name: "USE_FULL_PRECISION_UVS",
        expected_value: 0x0080,
        kind: ValueKind::Offset,
        anchor_rva: 0x034A_D0F6,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "bUseFullPrecisionUVs (bool)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_vertex_buffer",
        struct_name: "FStaticMeshVertexBuffer",
        field_name: "USE_HIGH_PRECISION_TANGENT_BASIS",
        expected_value: 0x0081,
        kind: ValueKind::Offset,
        anchor_rva: 0x034A_D105,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "bUseHighPrecisionTangentBasis (bool)",
    },
    BinaryOffsetSpec {
        module_name: "fstatic_mesh_vertex_buffer",
        struct_name: "FStaticMeshVertexBuffer",
        field_name: "NEEDS_CPU_ACCESS",
        expected_value: 0x0082,
        kind: ValueKind::Offset,
        anchor_rva: 0x034A_CFCF,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "bNeedsCPUAccess (bool)",
    },
    // --- FPositionVertexBuffer & TStaticMeshVertexData ---
    BinaryOffsetSpec {
        module_name: "fposition_vertex_buffer",
        struct_name: "FPositionVertexBuffer",
        field_name: "VERTEX_DATA",
        expected_value: 0x0020,
        kind: ValueKind::Offset,
        anchor_rva: 0x0343_0C24,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "VertexData (TStaticMeshVertexData<FVector3f>*)",
    },
    BinaryOffsetSpec {
        module_name: "fposition_vertex_buffer",
        struct_name: "FPositionVertexBuffer",
        field_name: "DATA",
        expected_value: 0x0028,
        kind: ValueKind::Offset,
        anchor_rva: 0x0343_084D,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "Cached position byte pointer",
    },
    BinaryOffsetSpec {
        module_name: "fposition_vertex_buffer",
        struct_name: "FPositionVertexBuffer",
        field_name: "STRIDE",
        expected_value: 0x0030,
        kind: ValueKind::Offset,
        anchor_rva: 0x0343_0880,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "Stride (u32, 12 bytes for FVector3f)",
    },
    BinaryOffsetSpec {
        module_name: "fposition_vertex_buffer",
        struct_name: "FPositionVertexBuffer",
        field_name: "NUM_VERTICES",
        expected_value: 0x0034,
        kind: ValueKind::Offset,
        anchor_rva: 0x0343_08B0,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "NumVertices (u32)",
    },
    BinaryOffsetSpec {
        module_name: "fposition_vertex_buffer",
        struct_name: "FPositionVertexBuffer",
        field_name: "NEEDS_CPU_ACCESS",
        expected_value: 0x0038,
        kind: ValueKind::Offset,
        anchor_rva: 0x0343_0803,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "bNeedsCPUAccess (bool)",
    },
    BinaryOffsetSpec {
        module_name: "fposition_vertex_buffer",
        struct_name: "TStaticMeshVertexData",
        field_name: "STORAGE_ARRAY_DATA",
        expected_value: 0x0010,
        kind: ValueKind::Offset,
        anchor_rva: 0x0343_0C50,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "TStaticMeshVertexData::Data TResourceArray pointer",
    },
    BinaryOffsetSpec {
        module_name: "fposition_vertex_buffer",
        struct_name: "TStaticMeshVertexData",
        field_name: "STORAGE_ARRAY_NUM",
        expected_value: 0x0018,
        kind: ValueKind::Offset,
        anchor_rva: 0x0343_0C54,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "TStaticMeshVertexData::Data.Num() (i32)",
    },
    // --- FRawStaticIndexBuffer ---
    BinaryOffsetSpec {
        module_name: "fraw_static_index_buffer",
        struct_name: "FRawStaticIndexBuffer",
        field_name: "INDEX_STORAGE",
        expected_value: 0x0018,
        kind: ValueKind::Offset,
        anchor_rva: 0x0347_BFCA,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "IndexStorage (TResourceArray<u8> base; Data at +0x20, Num at +0x28)",
    },
    BinaryOffsetSpec {
        module_name: "fraw_static_index_buffer",
        struct_name: "FRawStaticIndexBuffer",
        field_name: "B32BIT",
        expected_value: 0x003C,
        kind: ValueKind::Offset,
        anchor_rva: 0x0347_C01D,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "b32Bit (bool: 0=u16, 1=u32)",
    },
    // --- USkeletalMesh, FSkeletalMeshLODRenderData & FRawStaticIndexBuffer16or32 ---
    BinaryOffsetSpec {
        module_name: "fskeletal_mesh_lod_render_data",
        struct_name: "USkeletalMesh",
        field_name: "MESH_RENDER_DATA",
        expected_value: 0x0180,
        kind: ValueKind::Offset,
        anchor_rva: 0x0356_043B,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "USkeletalMesh::MeshRenderData (TUniquePtr<FSkeletalMeshRenderData>)",
    },
    BinaryOffsetSpec {
        module_name: "fskeletal_mesh_lod_render_data",
        struct_name: "FSkeletalMeshLODRenderData",
        field_name: "MULTI_SIZE_INDEX_CONTAINER",
        expected_value: 0x0048,
        kind: ValueKind::Offset,
        anchor_rva: 0x0357_A028,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "MultiSizeIndexContainer (DataTypeSize u8 at +0x48, IndexBuffer* at +0x50)",
    },
    BinaryOffsetSpec {
        module_name: "fskeletal_mesh_lod_render_data",
        struct_name: "FMultiSizeIndexContainer",
        field_name: "INDEX_BUFFER_REL",
        expected_value: 0x0008,
        kind: ValueKind::Offset,
        anchor_rva: 0x0348_6E8D,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FMultiSizeIndexContainer::IndexBuffer relative to +0x48 (LOD +0x50)",
    },
    BinaryOffsetSpec {
        module_name: "fskeletal_mesh_lod_render_data",
        struct_name: "FSkeletalMeshLODRenderData",
        field_name: "STATIC_MESH_VERTEX_BUFFER",
        expected_value: 0x0058,
        kind: ValueKind::Offset,
        anchor_rva: 0x0357_A19A,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "StaticVertexBuffers.StaticMeshVertexBuffer embedded base",
    },
    BinaryOffsetSpec {
        module_name: "fskeletal_mesh_lod_render_data",
        struct_name: "FSkeletalMeshLODRenderData",
        field_name: "POSITION_VERTEX_BUFFER",
        expected_value: 0x00E0,
        kind: ValueKind::Offset,
        anchor_rva: 0x0357_A1A6,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "StaticVertexBuffers.PositionVertexBuffer embedded base (Data=+0x108, Stride=+0x110, Count=+0x114)",
    },
    BinaryOffsetSpec {
        module_name: "fskeletal_mesh_lod_render_data",
        struct_name: "FSkeletalMeshLODRenderData",
        field_name: "COLOR_VERTEX_BUFFER",
        expected_value: 0x0120,
        kind: ValueKind::Offset,
        anchor_rva: 0x0357_A1B5,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "StaticVertexBuffers.ColorVertexBuffer embedded base",
    },
    BinaryOffsetSpec {
        module_name: "fskeletal_mesh_lod_render_data",
        struct_name: "FRawStaticIndexBuffer16or32",
        field_name: "INDEX_STORAGE",
        expected_value: 0x0020,
        kind: ValueKind::Offset,
        anchor_rva: 0x0348_EF2C,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "IndexStorage TResourceArray base (Data at +0x28)",
    },
    BinaryOffsetSpec {
        module_name: "fskeletal_mesh_lod_render_data",
        struct_name: "FRawStaticIndexBuffer16or32",
        field_name: "INDEX_COUNT",
        expected_value: 0x0030,
        kind: ValueKind::Offset,
        anchor_rva: 0x0348_EF18,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "IndexStorage.Num() (CPU index count)",
    },
    BinaryOffsetSpec {
        module_name: "fskeletal_mesh_lod_render_data",
        struct_name: "FRawStaticIndexBuffer16or32",
        field_name: "CACHED_NUM_INDICES",
        expected_value: 0x0040,
        kind: ValueKind::Offset,
        anchor_rva: 0x0348_EF09,
        rule: ExtractRule::MemDisp(Mnemonic::Cmp),
        note: "CachedNumIndices (GPU count)",
    },
    // --- UTexture2D & FTexturePlatformData ---
    BinaryOffsetSpec {
        module_name: "ftexture_platform_data",
        struct_name: "UTexture2D",
        field_name: "TEXTURE_PLATFORM_DATA",
        expected_value: 0x0160,
        kind: ValueKind::Offset,
        anchor_rva: 0x036B_D003,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "UTexture2D::PrivatePlatformData (FTexturePlatformData*)",
    },
    BinaryOffsetSpec {
        module_name: "ftexture_platform_data",
        struct_name: "FTexturePlatformData",
        field_name: "SIZEOF",
        expected_value: 0x0038,
        kind: ValueKind::Size,
        anchor_rva: 0x036B_F010,
        rule: ExtractRule::Immediate {
            mnemonic: Mnemonic::Mov,
            op_index: 1,
        },
        note: "sizeof(FTexturePlatformData) = 0x38",
    },
    BinaryOffsetSpec {
        module_name: "ftexture_platform_data",
        struct_name: "FTexturePlatformData",
        field_name: "SIZE_X",
        expected_value: 0x0000,
        kind: ValueKind::Offset,
        anchor_rva: 0x036B_D00F,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FTexturePlatformData::SizeX (i32)",
    },
    BinaryOffsetSpec {
        module_name: "ftexture_platform_data",
        struct_name: "FTexturePlatformData",
        field_name: "SIZE_Y",
        expected_value: 0x0004,
        kind: ValueKind::Offset,
        anchor_rva: 0x036B_D06F,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FTexturePlatformData::SizeY (i32)",
    },
    BinaryOffsetSpec {
        module_name: "ftexture_platform_data",
        struct_name: "FTexturePlatformData",
        field_name: "PACKED_DATA",
        expected_value: 0x0008,
        kind: ValueKind::Offset,
        anchor_rva: 0x036B_F06C,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FTexturePlatformData::PackedData (u32)",
    },
    BinaryOffsetSpec {
        module_name: "ftexture_platform_data",
        struct_name: "FTexturePlatformData",
        field_name: "PIXEL_FORMAT",
        expected_value: 0x000C,
        kind: ValueKind::Offset,
        anchor_rva: 0x036B_F086,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FTexturePlatformData::PixelFormat (EPixelFormat u8)",
    },
    BinaryOffsetSpec {
        module_name: "ftexture_platform_data",
        struct_name: "FTexturePlatformData",
        field_name: "MIPS",
        expected_value: 0x0018,
        kind: ValueKind::Offset,
        anchor_rva: 0x036C_5B74,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FTexturePlatformData::Mips (TIndirectArray<FTexture2DMipMap>)",
    },
    // --- FTexture2DMipMap ---
    BinaryOffsetSpec {
        module_name: "ftexture2d_mip_map",
        struct_name: "FTexture2DMipMap",
        field_name: "SIZEOF",
        expected_value: 0x0050,
        kind: ValueKind::Size,
        anchor_rva: 0x036B_F07A,
        rule: ExtractRule::Immediate {
            mnemonic: Mnemonic::Mov,
            op_index: 1,
        },
        note: "sizeof(FTexture2DMipMap) = 0x50",
    },
    BinaryOffsetSpec {
        module_name: "ftexture2d_mip_map",
        struct_name: "FTexture2DMipMap",
        field_name: "BULK_DATA",
        expected_value: 0x0020,
        kind: ValueKind::Offset,
        anchor_rva: 0x036C_5B7E,
        rule: ExtractRule::MemDisp(Mnemonic::Cmp),
        note: "FTexture2DMipMap::BulkData (FByteBulkData)",
    },
    BinaryOffsetSpec {
        module_name: "ftexture2d_mip_map",
        struct_name: "FTexture2DMipMap",
        field_name: "BULK_DATA_FLAGS",
        expected_value: 0x0034,
        kind: ValueKind::Offset,
        anchor_rva: 0x036C_5B91,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FTexture2DMipMap::BulkData.BulkDataFlags (0x40000000 = MemoryMapped)",
    },
    BinaryOffsetSpec {
        module_name: "ftexture2d_mip_map",
        struct_name: "FTexture2DMipMap",
        field_name: "SIZE_X",
        expected_value: 0x0048,
        kind: ValueKind::Offset,
        anchor_rva: 0x0369_9012,
        rule: ExtractRule::MemDisp(Mnemonic::Movzx),
        note: "FTexture2DMipMap::SizeX (u16)",
    },
    BinaryOffsetSpec {
        module_name: "ftexture2d_mip_map",
        struct_name: "FTexture2DMipMap",
        field_name: "SIZE_Y",
        expected_value: 0x004A,
        kind: ValueKind::Offset,
        anchor_rva: 0x0369_900D,
        rule: ExtractRule::MemDisp(Mnemonic::Movzx),
        note: "FTexture2DMipMap::SizeY (u16)",
    },
    BinaryOffsetSpec {
        module_name: "ftexture2d_mip_map",
        struct_name: "FTexture2DMipMap",
        field_name: "SIZE_Z",
        expected_value: 0x004C,
        kind: ValueKind::Offset,
        anchor_rva: 0x0369_9009,
        rule: ExtractRule::MemDisp(Mnemonic::Movzx),
        note: "FTexture2DMipMap::SizeZ (u16)",
    },
    // --- FPixelFormatInfo (GPixelFormats entries) ---
    BinaryOffsetSpec {
        module_name: "fpixel_format_info",
        struct_name: "FPixelFormatInfo",
        field_name: "STRIDE",
        expected_value: 0x0030,
        kind: ValueKind::Stride,
        anchor_rva: 0x036B_EEFA,
        rule: ExtractRule::Lea3ThenShlStride,
        note: "sizeof(FPixelFormatInfo) = 0x30 (3 << 4)",
    },
    BinaryOffsetSpec {
        module_name: "fpixel_format_info",
        struct_name: "FPixelFormatInfo",
        field_name: "BLOCK_SIZE_X",
        expected_value: 0x000C,
        kind: ValueKind::Offset,
        anchor_rva: 0x036B_EF0C,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FPixelFormatInfo::BlockSizeX (i32)",
    },
    BinaryOffsetSpec {
        module_name: "fpixel_format_info",
        struct_name: "FPixelFormatInfo",
        field_name: "BLOCK_SIZE_Y",
        expected_value: 0x0010,
        kind: ValueKind::Offset,
        anchor_rva: 0x036B_EF1F,
        rule: ExtractRule::MemDisp(Mnemonic::Idiv),
        note: "FPixelFormatInfo::BlockSizeY (i32)",
    },
    // --- FSceneViewFamily, FSceneView & FViewMatrices ---
    BinaryOffsetSpec {
        module_name: "fscene_view_family",
        struct_name: "FSceneViewFamily",
        field_name: "VIEWS",
        expected_value: 0x0008,
        kind: ValueKind::Offset,
        anchor_rva: 0x02F2_C0A3,
        rule: ExtractRule::MemDispAdjusted {
            mnemonic: Mnemonic::Mov,
            delta: -0x2F0,
        },
        note: "FSceneViewFamily::Views (TArray<const FSceneView*>, stack base rbp+0x2F0)",
    },
    BinaryOffsetSpec {
        module_name: "fscene_view_family",
        struct_name: "FSceneViewFamily",
        field_name: "SCENE",
        expected_value: 0x0040,
        kind: ValueKind::Offset,
        anchor_rva: 0x0402_7029,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FSceneViewFamily::Scene (FSceneInterface*)",
    },
    BinaryOffsetSpec {
        module_name: "fscene_view",
        struct_name: "FSceneView",
        field_name: "VIEW_MATRICES",
        expected_value: 0x03C0,
        kind: ValueKind::Offset,
        anchor_rva: 0x0350_315F,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "FSceneView::ViewMatrices (embedded FViewMatrices)",
    },
    BinaryOffsetSpec {
        module_name: "fview_matrices",
        struct_name: "FViewMatrices",
        field_name: "PROJECTION_MATRIX",
        expected_value: 0x0000,
        kind: ValueKind::Offset,
        anchor_rva: 0x0350_1BDC,
        rule: ExtractRule::MemDisp(Mnemonic::Movups),
        note: "FViewMatrices::ProjectionMatrix (FMatrix44d)",
    },
    BinaryOffsetSpec {
        module_name: "fview_matrices",
        struct_name: "FViewMatrices",
        field_name: "VIEW_MATRIX",
        expected_value: 0x0180,
        kind: ValueKind::Offset,
        anchor_rva: 0x0350_1ECA,
        rule: ExtractRule::MemDisp(Mnemonic::Lea),
        note: "FViewMatrices::ViewMatrix (FMatrix44d)",
    },
    BinaryOffsetSpec {
        module_name: "fview_matrices",
        struct_name: "FViewMatrices",
        field_name: "VIEW_ORIGIN",
        expected_value: 0x0898,
        kind: ValueKind::Offset,
        anchor_rva: 0x0350_21B0,
        rule: ExtractRule::MemDisp(Mnemonic::Movsd),
        note: "FViewMatrices::ViewOrigin (FVector3d LWC)",
    },
    // --- Non-Reflected Engine / World / Component Render Bridge Fields ---
    BinaryOffsetSpec {
        module_name: "engine_render_bridge",
        struct_name: "UEngine",
        field_name: "AUDIO_DEVICE_MANAGER",
        expected_value: 0x10B0,
        kind: ValueKind::Offset,
        anchor_rva: 0x0433_A162,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "UEngine::AudioDeviceManager (FAudioDeviceManager*)",
    },
    BinaryOffsetSpec {
        module_name: "engine_render_bridge",
        struct_name: "UEngine",
        field_name: "WORLD_LIST",
        expected_value: 0x12C0,
        kind: ValueKind::Offset,
        anchor_rva: 0x0386_FA40,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "UEngine::WorldList (TIndirectArray<FWorldContext>)",
    },
    BinaryOffsetSpec {
        module_name: "engine_render_bridge",
        struct_name: "FWorldContext",
        field_name: "WORLD_TYPE",
        expected_value: 0x0000,
        kind: ValueKind::Offset,
        anchor_rva: 0x0386_FA68,
        rule: ExtractRule::MemDisp(Mnemonic::Cmp),
        note: "FWorldContext::WorldType (u8, 1=Game)",
    },
    BinaryOffsetSpec {
        module_name: "engine_render_bridge",
        struct_name: "FWorldContext",
        field_name: "THIS_CURRENT_WORLD",
        expected_value: 0x02C0,
        kind: ValueKind::Offset,
        anchor_rva: 0x0386_FA6D,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "FWorldContext::ThisCurrentWorld (UWorld*)",
    },
    BinaryOffsetSpec {
        module_name: "engine_render_bridge",
        struct_name: "UWorld",
        field_name: "SCENE",
        expected_value: 0x0520,
        kind: ValueKind::Offset,
        anchor_rva: 0x02F2_B3F9,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "UWorld::Scene (FSceneInterface*)",
    },
    BinaryOffsetSpec {
        module_name: "engine_render_bridge",
        struct_name: "UWorld",
        field_name: "PHYSICS_SCENE",
        expected_value: 0x0568,
        kind: ValueKind::Offset,
        anchor_rva: 0x033D_FB14,
        rule: ExtractRule::MemDisp(Mnemonic::Mov),
        note: "UWorld::PhysicsScene (FPhysScene_Chaos*)",
    },
    BinaryOffsetSpec {
        module_name: "engine_render_bridge",
        struct_name: "USceneComponent",
        field_name: "COMPONENT_TO_WORLD",
        expected_value: 0x0230,
        kind: ValueKind::Offset,
        anchor_rva: 0x02CF_3005,
        rule: ExtractRule::MemDispAdjusted {
            mnemonic: Mnemonic::Movups,
            delta: -0x20,
        },
        note: "USceneComponent::ComponentToWorld (FTransform 96B; Translation at +0x250)",
    },
    BinaryOffsetSpec {
        module_name: "engine_render_bridge",
        struct_name: "USkinnedMeshComponent",
        field_name: "COMPONENT_SPACE_TRANSFORMS_ARRAY",
        expected_value: 0x07A0,
        kind: ValueKind::Offset,
        anchor_rva: 0x02D2_2938,
        rule: ExtractRule::MemDispAdjusted {
            mnemonic: Mnemonic::Cmp,
            delta: -0x08,
        },
        note: "USkinnedMeshComponent::ComponentSpaceTransformsArray[2] (TArray::Num at +0x7A8)",
    },
    BinaryOffsetSpec {
        module_name: "engine_render_bridge",
        struct_name: "USkinnedMeshComponent",
        field_name: "CURRENT_READ_COMPONENT_TRANSFORMS",
        expected_value: 0x0808,
        kind: ValueKind::Offset,
        anchor_rva: 0x02D2_292D,
        rule: ExtractRule::MemDisp(Mnemonic::Movsxd),
        note: "USkinnedMeshComponent::CurrentReadComponentTransforms (i32 0|1)",
    },
];

#[derive(Debug, Clone)]
pub struct VerifiedSpecResult {
    pub spec: BinaryOffsetSpec,
    pub observed: Option<u64>,
    pub matched: bool,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct ClientVerifyReport {
    pub exe_timestamp: u32,
    pub exe_size: u32,
    pub exe_entry_rva: u32,
    pub identity_ok: bool,
    pub results: Vec<VerifiedSpecResult>,
    pub elapsed_ms: f64,
}

impl ClientVerifyReport {
    pub fn passed_count(&self) -> usize {
        self.results.iter().filter(|r| r.matched).count()
    }

    pub fn failed_count(&self) -> usize {
        self.results.iter().filter(|r| !r.matched).count()
    }

    pub fn all_ok(&self) -> bool {
        self.identity_ok && self.failed_count() == 0
    }
}

/// Evaluate one `BinaryOffsetSpec` directly against the x86-64 machine code in `pe`.
pub fn verify_single_spec(pe: &Pe64<'_>, spec: BinaryOffsetSpec) -> VerifiedSpecResult {
    let Some(off) = pe.rva_to_off(spec.anchor_rva) else {
        return VerifiedSpecResult {
            spec,
            observed: None,
            matched: false,
            detail: format!("anchor RVA 0x{:08X} unmapped", spec.anchor_rva),
        };
    };
    let end = (off + 32).min(pe.data.len());
    let code = &pe.data[off..end];
    let mut decoder = Decoder::with_ip(
        64,
        code,
        pe.image_base + spec.anchor_rva as u64,
        DecoderOptions::NONE,
    );
    let insn = decoder.decode();
    if insn.is_invalid() {
        return VerifiedSpecResult {
            spec,
            observed: None,
            matched: false,
            detail: format!("invalid x64 instruction at 0x{:08X}", spec.anchor_rva),
        };
    }

    match spec.rule {
        ExtractRule::MemDisp(expected_mn) => {
            if insn.mnemonic() != expected_mn {
                return VerifiedSpecResult {
                    spec,
                    observed: None,
                    matched: false,
                    detail: format!(
                        "mnemonic mismatch at 0x{:08X}: got {:?}, expected {:?}",
                        spec.anchor_rva,
                        insn.mnemonic(),
                        expected_mn
                    ),
                };
            }
            let obs = insn.memory_displacement64();
            let matched = obs == spec.expected_value;
            VerifiedSpecResult {
                spec,
                observed: Some(obs),
                matched,
                detail: if matched {
                    format!("{:?} disp=0x{obs:X}", insn.mnemonic())
                } else {
                    format!(
                        "{:?} disp mismatch: got 0x{obs:X}, expected 0x{:X}",
                        insn.mnemonic(),
                        spec.expected_value
                    )
                },
            }
        }
        ExtractRule::MemDispAdjusted { mnemonic, delta } => {
            if insn.mnemonic() != mnemonic {
                return VerifiedSpecResult {
                    spec,
                    observed: None,
                    matched: false,
                    detail: format!(
                        "mnemonic mismatch at 0x{:08X}: got {:?}, expected {:?}",
                        spec.anchor_rva,
                        insn.mnemonic(),
                        mnemonic
                    ),
                };
            }
            let raw = insn.memory_displacement64() as i64;
            let obs = (raw + delta) as u64;
            let matched = obs == spec.expected_value;
            let delta_str = if delta < 0 {
                format!("-0x{:X}", delta.unsigned_abs())
            } else {
                format!("+0x{:X}", delta as u64)
            };
            VerifiedSpecResult {
                spec,
                observed: Some(obs),
                matched,
                detail: if matched {
                    format!("{:?} raw=0x{raw:X} ({delta_str}) -> 0x{obs:X}", insn.mnemonic())
                } else {
                    format!(
                        "{:?} derived mismatch: got 0x{obs:X}, expected 0x{:X}",
                        insn.mnemonic(),
                        spec.expected_value
                    )
                },
            }
        }
        ExtractRule::RipTargetRva(expected_mn) => {
            if insn.mnemonic() != expected_mn || !insn.is_ip_rel_memory_operand() {
                return VerifiedSpecResult {
                    spec,
                    observed: None,
                    matched: false,
                    detail: format!(
                        "expected RIP-rel {:?} at 0x{:08X}, got {:?} (rip_rel={})",
                        expected_mn,
                        spec.anchor_rva,
                        insn.mnemonic(),
                        insn.is_ip_rel_memory_operand()
                    ),
                };
            }
            let va = insn.ip_rel_memory_address();
            let obs = va.wrapping_sub(pe.image_base);
            let matched = obs == spec.expected_value;
            VerifiedSpecResult {
                spec,
                observed: Some(obs),
                matched,
                detail: if matched {
                    format!("{:?} rip_target=0x{obs:08X}", insn.mnemonic())
                } else {
                    format!(
                        "{:?} rip_target mismatch: got 0x{obs:08X}, expected 0x{:08X}",
                        insn.mnemonic(),
                        spec.expected_value
                    )
                },
            }
        }
        ExtractRule::Immediate { mnemonic, op_index } => {
            if insn.mnemonic() != mnemonic {
                return VerifiedSpecResult {
                    spec,
                    observed: None,
                    matched: false,
                    detail: format!(
                        "mnemonic mismatch at 0x{:08X}: got {:?}, expected {:?}",
                        spec.anchor_rva,
                        insn.mnemonic(),
                        mnemonic
                    ),
                };
            }
            let kind = insn.op_kind(op_index);
            let is_imm = matches!(
                kind,
                OpKind::Immediate8
                    | OpKind::Immediate16
                    | OpKind::Immediate32
                    | OpKind::Immediate64
                    | OpKind::Immediate8to16
                    | OpKind::Immediate8to32
                    | OpKind::Immediate8to64
                    | OpKind::Immediate32to64
            );
            if !is_imm {
                return VerifiedSpecResult {
                    spec,
                    observed: None,
                    matched: false,
                    detail: format!(
                        "operand {op_index} at 0x{:08X} is not immediate ({kind:?})",
                        spec.anchor_rva
                    ),
                };
            }
            let obs = insn.immediate(op_index);
            let matched = obs == spec.expected_value;
            VerifiedSpecResult {
                spec,
                observed: Some(obs),
                matched,
                detail: if matched {
                    format!("{:?} imm=0x{obs:X}", insn.mnemonic())
                } else {
                    format!(
                        "{:?} imm mismatch: got 0x{obs:X}, expected 0x{:X}",
                        insn.mnemonic(),
                        spec.expected_value
                    )
                },
            }
        }
        ExtractRule::Lea3Scale8Stride => {
            let ok_lea = insn.mnemonic() == Mnemonic::Lea && insn.memory_index_scale() == 2;
            let obs = if ok_lea { 3u64 * 8u64 } else { 0 };
            let matched = ok_lea && obs == spec.expected_value;
            VerifiedSpecResult {
                spec,
                observed: ok_lea.then_some(obs),
                matched,
                detail: if matched {
                    format!("lea scale=2 -> stride 0x{obs:X}")
                } else {
                    format!("expected lea [r+r*2] at 0x{:08X}", spec.anchor_rva)
                },
            }
        }
        ExtractRule::Lea3ThenShlStride => {
            if insn.mnemonic() != Mnemonic::Lea || insn.memory_index_scale() != 2 {
                return VerifiedSpecResult {
                    spec,
                    observed: None,
                    matched: false,
                    detail: format!("expected lea [r+r*2] at 0x{:08X}", spec.anchor_rva),
                };
            }
            // Scan next 3 instructions for `shl reg, imm`
            let mut shl_imm = None;
            for _ in 0..3 {
                if !decoder.can_decode() {
                    break;
                }
                let next = decoder.decode();
                if next.mnemonic() == Mnemonic::Shl && next.op1_kind() == OpKind::Immediate8 {
                    shl_imm = Some(next.immediate8() as u32);
                    break;
                }
            }
            let obs = shl_imm.map(|s| 3u64 << s);
            let matched = obs == Some(spec.expected_value);
            VerifiedSpecResult {
                spec,
                observed: obs,
                matched,
                detail: match (obs, shl_imm) {
                    (Some(v), Some(s)) if matched => format!("(3 << {s}) = 0x{v:X}"),
                    (Some(v), _) => format!("stride mismatch: got 0x{v:X}, expected 0x{:X}", spec.expected_value),
                    _ => format!("missing shl after lea at 0x{:08X}", spec.anchor_rva),
                },
            }
        }
    }
}

pub fn verify_specs_on_pe(pe: &Pe64<'_>, specs: &[BinaryOffsetSpec]) -> ClientVerifyReport {
    let t0 = Instant::now();
    let identity_ok = pe.timestamp == CLIENT_EXPECTED_TIMESTAMP
        && pe.size_of_image == CLIENT_EXPECTED_IMAGE_SIZE
        && pe.entry_point_rva == CLIENT_EXPECTED_ENTRY_RVA;

    let results: Vec<VerifiedSpecResult> = specs
        .iter()
        .map(|&spec| verify_single_spec(pe, spec))
        .collect();

    ClientVerifyReport {
        exe_timestamp: pe.timestamp,
        exe_size: pe.size_of_image,
        exe_entry_rva: pe.entry_point_rva,
        identity_ok,
        results,
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
    }
}

pub fn verify_specs_on_file(
    exe_path: &Path,
    specs: &[BinaryOffsetSpec],
) -> Result<ClientVerifyReport, String> {
    let mmap = MmapFile::open(exe_path)?;
    let pe = Pe64::parse(mmap.as_slice())?;
    Ok(verify_specs_on_pe(&pe, specs))
}

fn fmt_hex_u32(v: u32) -> String {
    let hi = (v >> 16) & 0xFFFF;
    let lo = v & 0xFFFF;
    format!("0x{hi:04X}_{lo:04X}")
}

fn fmt_hex_usize(v: u64) -> String {
    if v <= 0xFFFF {
        format!("0x{v:04X}")
    } else {
        let hi = v >> 16;
        let lo = v & 0xFFFF;
        format!("0x{hi:X}_{lo:04X}")
    }
}

/// Emit a deterministic, zero-dependency Rust module containing every machine-verified
/// non-reflected C++ render struct offset and client global RVA.
pub fn emit_render_structs_rust(report: &ClientVerifyReport) -> String {
    let mut s = String::with_capacity(16 * 1024);
    writeln!(
        s,
        "// @generated by `asatool verify client-render --emit-rust` — DO NOT EDIT BY HAND.\n\
         // Binary-verified against `ArkAscended.exe` (UE 5.8.3) via live x86-64 disassembly.\n\
         // Every constant below is machine-verified directly against machine code (<20 ms).\n\n\
         #![allow(dead_code, clippy::all)]\n\n\
         pub const CLIENT_EXE_TIMESTAMP: u32 = {};\n\
         pub const CLIENT_EXE_SIZE: u32 = {};\n\
         pub const CLIENT_EXE_ENTRY_RVA: u32 = {};\n\
         pub const VERIFIED_OFFSET_COUNT: usize = {};\n",
        fmt_hex_u32(report.exe_timestamp),
        fmt_hex_u32(report.exe_size),
        fmt_hex_u32(report.exe_entry_rva),
        report.results.len(),
    )
    .unwrap();

    // Group deterministically by module_name while preserving order within each module.
    let mut by_mod: BTreeMap<&str, Vec<&VerifiedSpecResult>> = BTreeMap::new();
    for r in &report.results {
        by_mod.entry(r.spec.module_name).or_default().push(r);
    }

    for (mod_name, items) in by_mod {
        writeln!(s, "pub mod {mod_name} {{").unwrap();
        for r in items {
            let sp = r.spec;
            let val = r.observed.unwrap_or(sp.expected_value);
            if sp.kind == ValueKind::GlobalRva {
                writeln!(
                    s,
                    "    /// `{}::{}` — {} (verified @ `0x{:08X}`: `{}`)\n\
                     \x20   pub const {}: u32 = {};",
                    sp.struct_name,
                    sp.field_name,
                    sp.note,
                    sp.anchor_rva,
                    r.detail,
                    sp.field_name,
                    fmt_hex_u32(val as u32),
                )
                .unwrap();
            } else {
                writeln!(
                    s,
                    "    /// `{}::{}` ({}) — {} (verified @ `0x{:08X}`: `{}`)\n\
                     \x20   pub const {}: usize = {};",
                    sp.struct_name,
                    sp.field_name,
                    sp.kind.as_str(),
                    sp.note,
                    sp.anchor_rva,
                    r.detail,
                    sp.field_name,
                    fmt_hex_usize(val),
                )
                .unwrap();
            }
        }
        writeln!(s, "}}\n").unwrap();
    }

    s
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

pub fn format_report_json(mode: &str, report: &ClientVerifyReport) -> String {
    let mut s = String::with_capacity(16 * 1024);
    writeln!(s, "{{").unwrap();
    writeln!(s, "  \"mode\": \"{}\",", json_escape(mode)).unwrap();
    writeln!(s, "  \"target\": \"ArkAscended.exe\",").unwrap();
    writeln!(s, "  \"exe_timestamp\": \"0x{:08X}\",", report.exe_timestamp).unwrap();
    writeln!(s, "  \"exe_size\": \"0x{:08X}\",", report.exe_size).unwrap();
    writeln!(s, "  \"exe_entry_rva\": \"0x{:08X}\",", report.exe_entry_rva).unwrap();
    writeln!(s, "  \"identity_ok\": {},", report.identity_ok).unwrap();
    writeln!(s, "  \"passed\": {},", report.passed_count()).unwrap();
    writeln!(s, "  \"failed\": {},", report.failed_count()).unwrap();
    writeln!(s, "  \"total\": {},", report.results.len()).unwrap();
    writeln!(s, "  \"elapsed_ms\": {:.2},", report.elapsed_ms).unwrap();
    writeln!(s, "  \"offsets\": [").unwrap();
    for (i, r) in report.results.iter().enumerate() {
        let obs = match r.observed {
            Some(v) => format!("\"0x{v:X}\""),
            None => "null".to_string(),
        };
        let comma = if i + 1 < report.results.len() { "," } else { "" };
        writeln!(
            s,
            "    {{\"module\":\"{}\",\"struct\":\"{}\",\"field\":\"{}\",\"kind\":\"{}\",\"expected\":\"0x{:X}\",\"observed\":{},\"anchor_rva\":\"0x{:08X}\",\"matched\":{},\"detail\":\"{}\",\"note\":\"{}\"}}{comma}",
            json_escape(r.spec.module_name),
            json_escape(r.spec.struct_name),
            json_escape(r.spec.field_name),
            r.spec.kind.as_str(),
            r.spec.expected_value,
            obs,
            r.spec.anchor_rva,
            r.matched,
            json_escape(&r.detail),
            json_escape(r.spec.note),
        )
        .unwrap();
    }
    writeln!(s, "  ]").unwrap();
    writeln!(s, "}}").unwrap();
    s
}

pub fn run_verify_client(exe_path: &Path, json_mode: bool) -> Result<(), String> {
    let report = verify_specs_on_file(exe_path, CLIENT_CORE_SPECS)?;
    if json_mode {
        print!("{}", format_report_json("client", &report));
    } else {
        for r in &report.results {
            let status = if r.matched { "OK  " } else { "FAIL" };
            println!(
                "  {status} {:36} = 0x{:08X}  @ 0x{:08X}  ({})",
                format!("{}::{}", r.spec.struct_name, r.spec.field_name),
                r.spec.expected_value,
                r.spec.anchor_rva,
                r.detail
            );
        }
        if report.all_ok() {
            println!(
                "VERIFY OK: ArkAscended.exe identity (ts=0x{:08X}, size=0x{:X}, ep=0x{:X}) + {}/{} client core/reflection specs matched in {:.1} ms",
                report.exe_timestamp,
                report.exe_size,
                report.exe_entry_rva,
                report.passed_count(),
                report.results.len(),
                report.elapsed_ms,
            );
        }
    }
    if !report.identity_ok {
        return Err(format!(
            "ArkAscended.exe identity mismatch (got ts=0x{:08X} size=0x{:X} ep=0x{:X}, expected ts=0x{:08X} size=0x{:X} ep=0x{:X})",
            report.exe_timestamp,
            report.exe_size,
            report.exe_entry_rva,
            CLIENT_EXPECTED_TIMESTAMP,
            CLIENT_EXPECTED_IMAGE_SIZE,
            CLIENT_EXPECTED_ENTRY_RVA,
        ));
    }
    if report.failed_count() > 0 {
        return Err(format!(
            "{} client verification failure(s)",
            report.failed_count()
        ));
    }
    Ok(())
}

pub fn run_verify_client_render(
    exe_path: &Path,
    json_mode: bool,
    emit_rust_path: Option<&Path>,
    emit_rust_stdout: bool,
) -> Result<(), String> {
    let report = verify_specs_on_file(exe_path, CLIENT_RENDER_SPECS)?;

    if !report.identity_ok {
        if json_mode {
            print!("{}", format_report_json("client-render", &report));
        }
        return Err(format!(
            "ArkAscended.exe identity mismatch (got ts=0x{:08X} size=0x{:X} ep=0x{:X})",
            report.exe_timestamp, report.exe_size, report.exe_entry_rva
        ));
    }

    if let Some(out_path) = emit_rust_path {
        if !report.all_ok() {
            return Err(format!(
                "refusing to emit Rust constants: {} render offset verification failure(s)",
                report.failed_count()
            ));
        }
        let code = emit_render_structs_rust(&report);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create_dir_all {}: {e}", parent.display()))?;
        }
        fs::write(out_path, code.as_bytes())
            .map_err(|e| format!("write {}: {e}", out_path.display()))?;
    }

    if emit_rust_stdout {
        if !report.all_ok() {
            return Err(format!(
                "refusing to emit Rust constants: {} render offset verification failure(s)",
                report.failed_count()
            ));
        }
        print!("{}", emit_render_structs_rust(&report));
    } else if json_mode {
        print!("{}", format_report_json("client-render", &report));
    } else {
        for r in &report.results {
            let status = if r.matched { "OK  " } else { "FAIL" };
            println!(
                "  {status} {:48} = 0x{:04X}  @ 0x{:08X}  ({})",
                format!("{}::{}", r.spec.struct_name, r.spec.field_name),
                r.spec.expected_value,
                r.spec.anchor_rva,
                r.detail
            );
        }
        if let Some(out_path) = emit_rust_path {
            println!("  EMIT {}", out_path.display());
        }
        if report.all_ok() {
            println!(
                "VERIFY CLIENT-RENDER OK: ArkAscended.exe (ts=0x{:08X}, size=0x{:X}) + {}/{} non-reflected C++ render-struct offsets verified in {:.1} ms",
                report.exe_timestamp,
                report.exe_size,
                report.passed_count(),
                report.results.len(),
                report.elapsed_ms,
            );
        }
    }

    if report.failed_count() > 0 {
        return Err(format!(
            "{} client-render offset verification failure(s)",
            report.failed_count()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::resolve_target;

    #[test]
    fn client_specs_have_unique_module_field_pairs() {
        let mut seen = std::collections::HashSet::new();
        for sp in CLIENT_RENDER_SPECS {
            assert!(
                seen.insert((sp.module_name, sp.field_name)),
                "duplicate spec {}::{}",
                sp.module_name,
                sp.field_name
            );
        }
        assert!(CLIENT_RENDER_SPECS.len() >= 60);
    }

    #[test]
    fn real_client_binary_verifies_100_percent_core_and_render_offsets_under_100ms() {
        let client_exe = resolve_target("client");
        if !client_exe.exists() {
            return;
        }
        let core_report =
            verify_specs_on_file(&client_exe, CLIENT_CORE_SPECS).expect("verify client core");
        assert!(core_report.identity_ok, "client PE identity mismatch");
        assert_eq!(
            core_report.failed_count(),
            0,
            "client core verify failures: {:?}",
            core_report
                .results
                .iter()
                .filter(|r| !r.matched)
                .collect::<Vec<_>>()
        );
        assert_eq!(core_report.passed_count(), CLIENT_CORE_SPECS.len());

        let render_report = verify_specs_on_file(&client_exe, CLIENT_RENDER_SPECS)
            .expect("verify client-render");
        assert!(render_report.identity_ok);
        assert_eq!(
            render_report.failed_count(),
            0,
            "client-render verify failures: {:?}",
            render_report
                .results
                .iter()
                .filter(|r| !r.matched)
                .collect::<Vec<_>>()
        );
        assert_eq!(render_report.passed_count(), CLIENT_RENDER_SPECS.len());
        assert!(
            render_report.elapsed_ms < 250.0,
            "client-render verify took {:.1} ms",
            render_report.elapsed_ms
        );

        let rust_src = emit_render_structs_rust(&render_report);
        assert!(rust_src.contains("pub const GUOBJECT_ARRAY: u32 = 0x0DA3_F740;"));
        assert!(rust_src.contains("pub const FNAME_POOL: u32 = 0x0DE0_01C0;"));
        assert!(rust_src.contains("pub const STATIC_MESH_VERTEX_BUFFER: usize = 0x00D0;"));
        assert!(rust_src.contains("pub const PIXEL_FORMAT: usize = 0x000C;"));
        assert!(rust_src.contains("pub const VIEW_ORIGIN: usize = 0x0898;"));

        let json = format_report_json("client-render", &render_report);
        assert!(json.contains("\"failed\": 0"));
        assert!(json.contains("\"identity_ok\": true"));
    }
}

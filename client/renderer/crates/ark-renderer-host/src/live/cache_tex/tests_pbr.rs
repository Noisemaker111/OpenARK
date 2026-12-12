use std::cell::Cell;

use ark_material_bridge::MaterialFeatureFlags;
use ark_ue_bridge::live_mesh::iostore_bulk::IoStoreBulkReader;
use ark_ue_bridge::live_mesh::material_vt::{
    read_texture2d_mip_layer_ex, resolve_material_pbr, AlbedoMipSummary, ResolvedMaterialPbr,
    MAT_INSTANCE_BASE_OVERRIDES, MAT_INSTANCE_PARENT, MAT_INSTANCE_TEXTURE_PARAMS, VT_BASE_OFFSET_PER_MIP, VT_CHUNKS,
    VT_CHUNK_CODEC_TYPE, VT_CHUNK_INDEX_PER_MIP, VT_CHUNK_SIZE_IN_BYTES, VT_HEIGHT, VT_LAYER_TYPES, VT_NUM_LAYERS,
    VT_NUM_MIPS, VT_TILE_BORDER_SIZE, VT_TILE_DATA_OFFSET_PER_LAYER, VT_TILE_OFFSET_ADDRESSES, VT_TILE_OFFSET_DATA,
    VT_TILE_OFFSET_OFFSETS, VT_TILE_SIZE, VT_WIDTH,
};
use ark_ue_bridge::live_mesh::morton_encode_2d;
use ark_ue_bridge::live_mesh::PixelFormatKind;
use ark_ue_bridge::{MemoryReader, SliceMemory};

use super::*;

use super::classify::classify_material_flags;
use super::decode::{lookup_uploaded_tex_meta, record_uploaded_tex_meta};
use super::recover::score_recovery_orm;

struct CountingReader<'a> {
    inner: SliceMemory<'a>,
    reads: Cell<u64>,
}

impl<'a> CountingReader<'a> {
    fn new(base: u64, bytes: &'a [u8]) -> Self {
        Self {
            inner: SliceMemory::new(base, bytes),
            reads: Cell::new(0),
        }
    }
}

impl MemoryReader for CountingReader<'_> {
    fn read_bytes(&self, address: u64, out: &mut [u8]) -> bool {
        self.reads.set(self.reads.get() + 1);
        self.inner.read_bytes(address, out)
    }
}

fn set(buf: &mut [u8], base: u64, addr: u64, val: &[u8]) {
    let off = (addr - base) as usize;
    buf[off..off + val.len()].copy_from_slice(val);
}

fn put_tarray(buf: &mut [u8], base: u64, addr: u64, data: u64, num: u32) {
    set(buf, base, addr, &data.to_le_bytes());
    set(buf, base, addr + 8, &num.to_le_bytes());
    set(buf, base, addr + 12, &num.to_le_bytes());
}

#[test]
fn pbr_channel_cache_decodes_multi_channel_material_and_is_zero_read_in_steady_state() {
    // Synthesize a UMaterialInstance with:
    // - Albedo VT (256x256 BC1, 2x2 Morton tiles, border=4)
    // - Normal texture (4x4 BC5 -> unpacked RGBA8 tangent-space normal)
    // - ORM texture (4x4 RGBA8: AO=0.90, Roughness=0.45, Metallic=0.80)
    const BASE: u64 = 0x10_0000;
    const MAT_MI: u64 = BASE;
    const MAT_BASE: u64 = BASE + 0x400;
    const TEX_ALB: u64 = BASE + 0x800;
    const TEX_NRM: u64 = BASE + 0xA00;
    const TEX_ORM: u64 = BASE + 0xC00;
    const PLAT_ALB: u64 = BASE + 0x1000;
    const PLAT_NRM: u64 = BASE + 0x1100;
    const PLAT_ORM: u64 = BASE + 0x1200;
    const VT: u64 = BASE + 0x1400;
    const CHUNKS: u64 = BASE + 0x1600;
    const CHUNK_IDX: u64 = BASE + 0x1700;
    const BASE_OFF: u64 = BASE + 0x1720;
    const LAYER_OFF: u64 = BASE + 0x1740;
    const TOD_ARR: u64 = BASE + 0x1780;
    const TOD_ADDRS: u64 = BASE + 0x1800;
    const TOD_OFFS: u64 = BASE + 0x1820;
    const MIPS_NRM_PTRS: u64 = BASE + 0x1900;
    const MIP_NRM: u64 = BASE + 0x1940;
    const MIPS_ORM_PTRS: u64 = BASE + 0x1A00;
    const MIP_ORM: u64 = BASE + 0x1A40;
    const TEX_PARAMS: u64 = BASE + 0x1B00;
    const PIX_NRM: u64 = BASE + 0x1D00;
    const PIX_ORM: u64 = BASE + 0x1E00;
    const VT_PAYLOAD: u64 = BASE + 0x2000;

    let tile_bytes: usize = 34 * 34 * 8; // 136x136 padded BC1 tile
    let total_vt = 4 * tile_bytes;
    let mut mem = vec![0u8; 0x2000 + total_vt + 0x200];

    // UMaterialInstance -> Parent = MAT_BASE, Masked + TwoSided + TwoSidedFoliage (6)
    set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_PARENT, &MAT_BASE.to_le_bytes());
    set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_BASE_OVERRIDES, &[0x27]);
    set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_BASE_OVERRIDES + 0x08, &[0x04]); // TwoSided=1
    set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_BASE_OVERRIDES + 0x0A, &[1u8]); // Masked
    set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_BASE_OVERRIDES + 0x0B, &[6u8]); // TwoSidedFoliage
    set(
        &mut mem,
        BASE,
        MAT_MI + MAT_INSTANCE_BASE_OVERRIDES + 0x0C,
        &0.42f32.to_le_bytes(),
    );

    // TextureParameterValues: Albedo VT (sRGB), Normal BC5 (TC_Normalmap=1), ORM (TC_Masks=2)
    put_tarray(&mut mem, BASE, MAT_MI + MAT_INSTANCE_TEXTURE_PARAMS, TEX_PARAMS, 3);
    set(&mut mem, BASE, TEX_PARAMS + 0x10, &TEX_ALB.to_le_bytes());
    set(&mut mem, BASE, TEX_PARAMS + 0x28 + 0x10, &TEX_NRM.to_le_bytes());
    set(&mut mem, BASE, TEX_PARAMS + 0x50 + 0x10, &TEX_ORM.to_le_bytes());

    set(&mut mem, BASE, TEX_ALB + 0x100, &[0u8]); // TC_Default
    set(&mut mem, BASE, TEX_ALB + 0x10E, &[1u8]); // SRGB=1
    set(&mut mem, BASE, TEX_ALB + 0x160, &PLAT_ALB.to_le_bytes());

    set(&mut mem, BASE, TEX_NRM + 0x100, &[1u8]); // TC_Normalmap
    set(&mut mem, BASE, TEX_NRM + 0x10E, &[0u8]); // linear
    set(&mut mem, BASE, TEX_NRM + 0x160, &PLAT_NRM.to_le_bytes());

    set(&mut mem, BASE, TEX_ORM + 0x100, &[2u8]); // TC_Masks
    set(&mut mem, BASE, TEX_ORM + 0x10E, &[0u8]); // linear
    set(&mut mem, BASE, TEX_ORM + 0x160, &PLAT_ORM.to_le_bytes());

    // Albedo VT (256x256 BC1, 2x2 tiles, border=4)
    set(&mut mem, BASE, PLAT_ALB + 0x28, &VT.to_le_bytes());
    set(&mut mem, BASE, VT + VT_NUM_LAYERS, &1u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_NUM_MIPS, &1u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_WIDTH, &256u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_HEIGHT, &256u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_TILE_SIZE, &128u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_TILE_BORDER_SIZE, &4u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_LAYER_TYPES, &[5u8]); // PF_DXT1
    put_tarray(&mut mem, BASE, VT + VT_CHUNKS, CHUNKS, 1);
    put_tarray(&mut mem, BASE, VT + VT_CHUNK_INDEX_PER_MIP, CHUNK_IDX, 1);
    put_tarray(&mut mem, BASE, VT + VT_BASE_OFFSET_PER_MIP, BASE_OFF, 1);
    put_tarray(&mut mem, BASE, VT + VT_TILE_DATA_OFFSET_PER_LAYER, LAYER_OFF, 1);
    put_tarray(&mut mem, BASE, VT + VT_TILE_OFFSET_DATA, TOD_ARR, 1);
    set(&mut mem, BASE, CHUNK_IDX, &0u32.to_le_bytes());
    set(&mut mem, BASE, BASE_OFF, &0u32.to_le_bytes());
    set(&mut mem, BASE, LAYER_OFF, &(tile_bytes as u32).to_le_bytes());
    put_tarray(&mut mem, BASE, TOD_ARR + VT_TILE_OFFSET_ADDRESSES, TOD_ADDRS, 1);
    put_tarray(&mut mem, BASE, TOD_ARR + VT_TILE_OFFSET_OFFSETS, TOD_OFFS, 1);
    set(&mut mem, BASE, TOD_ADDRS, &0u32.to_le_bytes());
    set(&mut mem, BASE, TOD_OFFS, &0u32.to_le_bytes());
    set(&mut mem, BASE, CHUNKS + 0x20, &VT_PAYLOAD.to_le_bytes());
    set(&mut mem, BASE, CHUNKS + 0x28, &(total_vt as u64).to_le_bytes()[..5]);
    set(
        &mut mem,
        BASE,
        CHUNKS + VT_CHUNK_SIZE_IN_BYTES,
        &(total_vt as u32).to_le_bytes(),
    );
    set(&mut mem, BASE, CHUNKS + VT_CHUNK_CODEC_TYPE, &[4u8]);
    for ty in 0..2u32 {
        for tx in 0..2u32 {
            let m = morton_encode_2d(tx, ty) as usize;
            let off = VT_PAYLOAD + (m * tile_bytes) as u64;
            set(&mut mem, BASE, off, &vec![0x55u8; tile_bytes]);
        }
    }

    // Normal 4x4 BC5 (flat upward normal: X=128, Y=128 -> nx≈0, ny≈0, nz≈1.0 -> B=255)
    set(&mut mem, BASE, PLAT_NRM + 0x0C, &[21u8]); // PF_BC5
    put_tarray(&mut mem, BASE, PLAT_NRM + 0x18, MIPS_NRM_PTRS, 1);
    set(&mut mem, BASE, MIPS_NRM_PTRS, &MIP_NRM.to_le_bytes());
    set(&mut mem, BASE, MIP_NRM + 0x20, &PIX_NRM.to_le_bytes());
    set(&mut mem, BASE, MIP_NRM + 0x28, &[16, 0, 0, 0, 0]);
    set(&mut mem, BASE, MIP_NRM + 0x48, &4u16.to_le_bytes());
    set(&mut mem, BASE, MIP_NRM + 0x4A, &4u16.to_le_bytes());
    let bc5_flat = [128u8, 128, 0, 0, 0, 0, 0, 0, 128, 128, 0, 0, 0, 0, 0, 0];
    set(&mut mem, BASE, PIX_NRM, &bc5_flat);

    // ORM 4x4 RGBA8: R=AO(230≈0.90), G=Roughness(115≈0.45), B=Metallic(204≈0.80)
    set(&mut mem, BASE, PLAT_ORM + 0x0C, &[37u8]); // PF_R8G8B8A8
    put_tarray(&mut mem, BASE, PLAT_ORM + 0x18, MIPS_ORM_PTRS, 1);
    set(&mut mem, BASE, MIPS_ORM_PTRS, &MIP_ORM.to_le_bytes());
    set(&mut mem, BASE, MIP_ORM + 0x20, &PIX_ORM.to_le_bytes());
    set(&mut mem, BASE, MIP_ORM + 0x28, &[64, 0, 0, 0, 0]);
    set(&mut mem, BASE, MIP_ORM + 0x48, &4u16.to_le_bytes());
    set(&mut mem, BASE, MIP_ORM + 0x4A, &4u16.to_le_bytes());
    let orm_px: Vec<u8> = [230u8, 115, 204, 255].repeat(16);
    set(&mut mem, BASE, PIX_ORM, &orm_px);

    let reader = CountingReader::new(BASE, &mem);
    let mut cache = PbrChannelCache::new();
    let info = cache
        .ensure_material(&reader, 0, MAT_MI)
        .expect("decode cold material")
        .clone();

    assert!(info.has_gpu_texture);
    assert!(info.albedo_is_vt);
    assert_eq!(info.albedo_dims, [256, 256]);
    assert!(info.is_foliage);
    assert_eq!(info.shading_model, ShadingModelKind::TwoSidedFoliage);
    assert!((info.opacity_mask_clip - 0.42).abs() < 1e-4);
    assert!(info.has_normal_texture);
    assert!(info.has_orm_texture);
    assert!((info.ao - 230.0 / 255.0).abs() < 0.02);
    assert!((info.roughness - 115.0 / 255.0).abs() < 0.02);
    assert!((info.metallic - 204.0 / 255.0).abs() < 0.02);

    // Verify unpacked BC5 normal payload is cached with reconstructed Z=255
    let alb_ptr_before = cache.get_albedo(TEX_ALB).unwrap().bytes.as_ptr();
    let nrm_ptr_before = cache.get_normal(TEX_NRM).unwrap().rgba8.as_ptr();
    let orm_ptr_before = cache.get_orm(TEX_ORM).unwrap().rgba8.as_ptr();
    assert_eq!(&cache.get_normal(TEX_NRM).unwrap().rgba8[0..4], &[128, 128, 255, 255]);

    // Verify Track B MaterialPbrBinding & Track 6 UniversalMaterialGpu slot
    let binding = cache.get_binding(MAT_MI).expect("pbr binding");
    assert_eq!(binding.albedo_key, TEX_ALB);
    assert_eq!(binding.normal_key, TEX_NRM);
    assert_eq!(binding.orm_key, TEX_ORM);
    assert!(binding.has_normal && binding.has_orm && binding.has_gpu_albedo);
    let mat_slot = cache.get_material_slot(MAT_MI).expect("universal slot");
    assert!(mat_slot.0 >= 1, "slot 0 is reserved for neutral sentinel");
    let gpu_desc = cache.get_gpu_descriptor(MAT_MI).expect("universal gpu desc");
    let gpu_flags = gpu_desc.feature_flags();
    assert!(gpu_flags.contains(MaterialFeatureFlags::HAS_ALBEDO_TEX));
    assert!(gpu_flags.contains(MaterialFeatureFlags::HAS_NORMAL_TEX));
    assert!(gpu_flags.contains(MaterialFeatureFlags::HAS_ORM_TEX));
    assert!(gpu_flags.contains(MaterialFeatureFlags::TWO_SIDED_FOLIAGE));
    assert_eq!(
        cache.material_table().to_gpu_bytes().len(),
        cache.material_table().len() * UniversalMaterialGpu::SIZE_BYTES
    );

    // Steady-state lookup proof: 1,000 consecutive lookups perform ZERO memory reads & ZERO buffer reallocations!
    let reads_after_cold = reader.reads.get();
    assert!(reads_after_cold > 0);
    for _ in 0..1_000 {
        let steady = cache.ensure_material(&reader, 0, MAT_MI).unwrap();
        assert_eq!(steady.albedo_texture_ptr, TEX_ALB);
        let b = cache.get_binding(MAT_MI).unwrap();
        assert_eq!(b.normal_key, TEX_NRM);
    }
    assert_eq!(
        reader.reads.get(),
        reads_after_cold,
        "steady-state cache lookups must perform ZERO memory re-reads"
    );
    assert_eq!(cache.get_albedo(TEX_ALB).unwrap().bytes.as_ptr(), alb_ptr_before);
    assert_eq!(cache.get_normal(TEX_NRM).unwrap().rgba8.as_ptr(), nrm_ptr_before);
    assert_eq!(cache.get_orm(TEX_ORM).unwrap().rgba8.as_ptr(), orm_ptr_before);
    assert_eq!(cache.stats().material_hits, 1_000);
    assert_eq!(cache.stats().vt_decoded, 1);

    // Clear evicts all channels cleanly
    cache.clear();
    assert_eq!(cache.stats(), PbrCacheStats::default());
}

#[test]
fn pbr_channel_cache_auto_extracts_multilayer_vt_normal_layer() {
    // 2-layer VT (Layer 0 = BC1 albedo, Layer 1 = BC5 normal) bound ONLY as albedo on MI ->
    // PbrChannelCache automatically extracts Layer 1 BC5 normal without separate normal param!
    const BASE: u64 = 0x30_0000;
    const MAT_MI: u64 = BASE;
    const MAT_BASE: u64 = BASE + 0x400;
    const TEX_VT: u64 = BASE + 0x800;
    const PLAT_VT: u64 = BASE + 0x1000;
    const VT: u64 = BASE + 0x1200;
    const CHUNKS: u64 = BASE + 0x1400;
    const CHUNK_IDX: u64 = BASE + 0x1500;
    const BASE_OFF: u64 = BASE + 0x1520;
    const LAYER_OFF: u64 = BASE + 0x1540;
    const TOD_ARR: u64 = BASE + 0x1580;
    const TOD_ADDRS: u64 = BASE + 0x1600;
    const TOD_OFFS: u64 = BASE + 0x1620;
    const TEX_PARAMS: u64 = BASE + 0x1700;
    const PAYLOAD: u64 = BASE + 0x2000;

    let l0_bytes = 6 * 6 * 8; // 24x24 padded BC1
    let l1_bytes = 6 * 6 * 16; // 24x24 padded BC5
    let stride = l0_bytes + l1_bytes;
    let mut mem = vec![0u8; 0x2000 + stride + 0x200];

    set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_PARENT, &MAT_BASE.to_le_bytes());
    put_tarray(&mut mem, BASE, MAT_MI + MAT_INSTANCE_TEXTURE_PARAMS, TEX_PARAMS, 1);
    set(&mut mem, BASE, TEX_PARAMS + 0x10, &TEX_VT.to_le_bytes());
    set(&mut mem, BASE, TEX_VT + 0x100, &[0u8]);
    set(&mut mem, BASE, TEX_VT + 0x10E, &[1u8]);
    set(&mut mem, BASE, TEX_VT + 0x160, &PLAT_VT.to_le_bytes());
    set(&mut mem, BASE, PLAT_VT + 0x28, &VT.to_le_bytes());
    set(&mut mem, BASE, VT + VT_NUM_LAYERS, &2u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_NUM_MIPS, &1u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_WIDTH, &16u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_HEIGHT, &16u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_TILE_SIZE, &16u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_TILE_BORDER_SIZE, &4u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_LAYER_TYPES, &[5u8, 21u8]); // BC1 + BC5
    put_tarray(&mut mem, BASE, VT + VT_CHUNKS, CHUNKS, 1);
    put_tarray(&mut mem, BASE, VT + VT_CHUNK_INDEX_PER_MIP, CHUNK_IDX, 1);
    put_tarray(&mut mem, BASE, VT + VT_BASE_OFFSET_PER_MIP, BASE_OFF, 1);
    put_tarray(&mut mem, BASE, VT + VT_TILE_DATA_OFFSET_PER_LAYER, LAYER_OFF, 2);
    put_tarray(&mut mem, BASE, VT + VT_TILE_OFFSET_DATA, TOD_ARR, 1);
    set(&mut mem, BASE, CHUNK_IDX, &0u32.to_le_bytes());
    set(&mut mem, BASE, BASE_OFF, &0u32.to_le_bytes());
    set(&mut mem, BASE, LAYER_OFF, &(l0_bytes as u32).to_le_bytes());
    set(&mut mem, BASE, LAYER_OFF + 4, &(stride as u32).to_le_bytes());
    put_tarray(&mut mem, BASE, TOD_ARR + VT_TILE_OFFSET_ADDRESSES, TOD_ADDRS, 1);
    put_tarray(&mut mem, BASE, TOD_ARR + VT_TILE_OFFSET_OFFSETS, TOD_OFFS, 1);
    set(&mut mem, BASE, TOD_ADDRS, &0u32.to_le_bytes());
    set(&mut mem, BASE, TOD_OFFS, &0u32.to_le_bytes());
    set(&mut mem, BASE, CHUNKS + 0x20, &PAYLOAD.to_le_bytes());
    set(&mut mem, BASE, CHUNKS + 0x28, &(stride as u64).to_le_bytes()[..5]);
    set(
        &mut mem,
        BASE,
        CHUNKS + VT_CHUNK_SIZE_IN_BYTES,
        &(stride as u32).to_le_bytes(),
    );
    set(&mut mem, BASE, CHUNKS + VT_CHUNK_CODEC_TYPE, &[4u8, 4u8]);

    let tilted_bc5 = [192u8, 192, 0, 0, 0, 0, 0, 0, 128, 128, 0, 0, 0, 0, 0, 0];
    for b in 0..36usize {
        set(&mut mem, BASE, PAYLOAD + (l0_bytes + b * 16) as u64, &tilted_bc5);
    }

    let reader = SliceMemory::new(BASE, &mem);
    let mut cache = PbrChannelCache::new();
    let info = cache.ensure_material(&reader, 0, MAT_MI).unwrap();
    assert!(info.has_gpu_texture);
    assert!(info.has_normal_texture);
    assert_eq!(info.normal_vt_layer, Some(1));
    let nrm = cache.get_normal(TEX_VT).expect("decoded VT layer 1 normal");
    assert_eq!((nrm.width, nrm.height), (16, 16));
    assert!(nrm.is_vt);
    assert_eq!(nrm.rgba8[0], 192);
    assert_eq!(nrm.rgba8[1], 128);
    assert!(nrm.rgba8[2] > 200 && nrm.rgba8[2] < 255); // tilted Z < 1.0!
}

fn build_synthetic_iostore(
    entries: &[(ark_ue_bridge::live_mesh::iostore_bulk::IoChunkId, Vec<u8>)],
) -> IoStoreBulkReader {
    use ark_ue_bridge::live_mesh::iostore_bulk::{format as iofmt, CompressedBlockEntry, OffsetAndLength};

    let block_size = iofmt::DEFAULT_COMPRESSION_BLOCK_SIZE;
    let mut ucas = Vec::new();
    let mut blocks = Vec::new();
    let mut ols = Vec::new();
    let mut logical_offset = 0u64;

    for (_, payload) in entries {
        ols.push(OffsetAndLength {
            offset: logical_offset,
            length: payload.len() as u64,
        });
        let mut pos = 0usize;
        while pos < payload.len() {
            let take = (payload.len() - pos).min(block_size as usize);
            blocks.push(CompressedBlockEntry {
                offset: ucas.len() as u64,
                compressed_size: take as u32,
                uncompressed_size: take as u32,
                compression_method_index: 0,
            });
            ucas.extend_from_slice(&payload[pos..pos + take]);
            pos += take;
        }
        // Pad logical stream to compression_block_size boundary between chunks
        let rem = payload.len() % (block_size as usize);
        let padded_len = if rem == 0 {
            payload.len()
        } else {
            payload.len() + (block_size as usize - rem)
        };
        logical_offset += padded_len as u64;
    }

    let mut utoc = vec![0u8; iofmt::UTOC_HEADER_SIZE];
    utoc[0..16].copy_from_slice(&iofmt::UTOC_MAGIC);
    utoc[0x10] = iofmt::UTOC_VERSION_V8;
    utoc[0x14..0x18].copy_from_slice(&(iofmt::UTOC_HEADER_SIZE as u32).to_le_bytes());
    utoc[0x18..0x1C].copy_from_slice(&(entries.len() as u32).to_le_bytes());
    utoc[0x1C..0x20].copy_from_slice(&(blocks.len() as u32).to_le_bytes());
    utoc[0x20..0x24].copy_from_slice(&(iofmt::COMPRESSED_BLOCK_ENTRY_SIZE as u32).to_le_bytes());
    utoc[0x28..0x2C].copy_from_slice(&(iofmt::COMPRESSION_METHOD_NAME_LEN as u32).to_le_bytes());
    utoc[0x2C..0x30].copy_from_slice(&block_size.to_le_bytes());
    utoc[0x34..0x38].copy_from_slice(&1u32.to_le_bytes());
    utoc[0x58..0x60].copy_from_slice(&u64::MAX.to_le_bytes());

    for (cid, _) in entries {
        utoc.extend_from_slice(&cid.raw);
    }
    for ol in &ols {
        utoc.extend_from_slice(&ol.encode());
    }
    for blk in &blocks {
        utoc.extend_from_slice(&blk.encode());
    }

    let mut iostore = IoStoreBulkReader::default();
    iostore
        .mount_memory_container("tex_iostore_test", &utoc, ucas)
        .expect("mount synthetic tex container");
    iostore
}

#[test]
fn iostore_vt_and_bc7_mip_fallback_decodes_512px_when_cpu_ptr_is_null() {
    use ark_ue_bridge::live_mesh::iostore_bulk::{format as iofmt, IoChunkId, IoChunkType};

    // Synthesize a material with:
    // - Albedo: non-VT BC7 512x512 (like T_Rock_01_Albedo) with BulkData.Data == 0 -> IoStore!
    // - Normal: GPU-only 512x512 BC5 Virtual Texture with Chunk.BulkData.Data == 0 -> IoStore!
    // - ORM: non-VT BC3 512x512 with BulkData.Data == 0 -> IoStore!
    const BASE: u64 = 0x80_0000;
    const MAT_MI: u64 = BASE;
    const MAT_BASE: u64 = BASE + 0x400;
    const TEX_ALB: u64 = BASE + 0x800;
    const TEX_NRM: u64 = BASE + 0xA00;
    const TEX_ORM: u64 = BASE + 0xC00;
    const PLAT_ALB: u64 = BASE + 0x1000;
    const PLAT_NRM: u64 = BASE + 0x1100;
    const PLAT_ORM: u64 = BASE + 0x1200;
    const MIPS_ALB_PTRS: u64 = BASE + 0x1300;
    const MIP_ALB: u64 = BASE + 0x1340;
    const MIPS_ORM_PTRS: u64 = BASE + 0x1400;
    const MIP_ORM: u64 = BASE + 0x1440;
    const VT: u64 = BASE + 0x1600;
    const CHUNKS: u64 = BASE + 0x1800;
    const CHUNK_IDX: u64 = BASE + 0x1900;
    const BASE_OFF: u64 = BASE + 0x1920;
    const LAYER_OFF: u64 = BASE + 0x1940;
    const TOD_ARR: u64 = BASE + 0x1980;
    const TOD_ADDRS: u64 = BASE + 0x1A00;
    const TOD_OFFS: u64 = BASE + 0x1A20;
    const TEX_PARAMS: u64 = BASE + 0x1B00;

    let mut mem = vec![0u8; 0x3000];

    // 1. Non-VT 512x512 BC7 Albedo payload (128*128*16 = 262,144 bytes) in IoStore
    let cid_alb = IoChunkId::new(0xA1B2_0001, 0, IoChunkType::BulkData);
    // Valid BC7 mode 6 solid block (16 bytes): mode bit 6 (0x40), solid warm rock color
    let mut bc7_block = [0u8; 16];
    bc7_block[0] = 0x40;
    bc7_block[1] = 0xAA;
    bc7_block[2] = 0x88;
    bc7_block[3] = 0x66;
    let alb_bytes: Vec<u8> = bc7_block.repeat(128 * 128);

    // 2. GPU-only 512x512 BC5 Normal VT (4x4 Morton tiles, tile_size=128, border=4 -> 136x136 = 34x34*16 = 18,496 B/tile)
    let cid_nrm = IoChunkId::new(0xA1B2_0002, 0, IoChunkType::BulkData);
    let tile_bytes: usize = 34 * 34 * 16;
    let total_vt_bytes = 16 * tile_bytes;
    let bc5_tilted = [160u8, 160, 0, 0, 0, 0, 0, 0, 128, 128, 0, 0, 0, 0, 0, 0];
    let mut vt_bytes = vec![0u8; total_vt_bytes];
    for ty in 0..4u32 {
        for tx in 0..4u32 {
            let m = morton_encode_2d(tx, ty) as usize;
            let off = m * tile_bytes;
            for b in 0..(34 * 34) {
                vt_bytes[off + b * 16..off + (b + 1) * 16].copy_from_slice(&bc5_tilted);
            }
        }
    }

    // 3. Non-VT 512x512 BC3 ORM payload (128*128*16 = 262,144 bytes) in IoStore
    let cid_orm = IoChunkId::new(0xA1B2_0003, 0, IoChunkType::BulkData);
    // BC3 block: alpha0=255, alpha1=255, color0=RGB565(24,48,16), color1=same -> uniform AO/Roughness/Metallic
    let bc3_block: [u8; 16] = [
        255, 255, 0, 0, 0, 0, 0, 0, // alpha
        0x10, 0xC6, 0x10, 0xC6, 0, 0, 0, 0, // RGB565 uniform
    ];
    let orm_bytes: Vec<u8> = bc3_block.repeat(128 * 128);

    let mut iostore = build_synthetic_iostore(&[
        (cid_alb, alb_bytes.clone()),
        (cid_nrm, vt_bytes.clone()),
        (cid_orm, orm_bytes.clone()),
    ]);

    // Material Instance wiring
    set(&mut mem, BASE, MAT_MI + MAT_INSTANCE_PARENT, &MAT_BASE.to_le_bytes());
    put_tarray(&mut mem, BASE, MAT_MI + MAT_INSTANCE_TEXTURE_PARAMS, TEX_PARAMS, 3);
    set(&mut mem, BASE, TEX_PARAMS + 0x10, &TEX_ALB.to_le_bytes());
    set(&mut mem, BASE, TEX_PARAMS + 0x28 + 0x10, &TEX_NRM.to_le_bytes());
    set(&mut mem, BASE, TEX_PARAMS + 0x50 + 0x10, &TEX_ORM.to_le_bytes());

    // Albedo UTexture2D (non-VT BC7 512x512, BulkData.Data == 0!)
    set(&mut mem, BASE, TEX_ALB + 0x100, &[0u8]); // TC_Default
    set(&mut mem, BASE, TEX_ALB + 0x10E, &[1u8]); // SRGB=1
    set(&mut mem, BASE, TEX_ALB + 0x160, &PLAT_ALB.to_le_bytes());
    set(&mut mem, BASE, PLAT_ALB + 0x0C, &[39u8]); // PF_BC7
    put_tarray(&mut mem, BASE, PLAT_ALB + 0x18, MIPS_ALB_PTRS, 1);
    set(&mut mem, BASE, MIPS_ALB_PTRS, &MIP_ALB.to_le_bytes());
    // BulkData at +0x20: Data = 0 (evicted), Size, Offset = 0, Flags, ChunkId
    set(
        &mut mem,
        BASE,
        MIP_ALB + 0x28,
        &(alb_bytes.len() as u64).to_le_bytes()[..5],
    );
    set(&mut mem, BASE, MIP_ALB + 0x2D, &0u64.to_le_bytes()[..5]);
    set(
        &mut mem,
        BASE,
        MIP_ALB + 0x34,
        &iofmt::BULKDATA_PAYLOAD_IN_SEPARATE_FILE.to_le_bytes(),
    );
    set(&mut mem, BASE, MIP_ALB + 0x38, &cid_alb.raw);
    set(&mut mem, BASE, MIP_ALB + 0x48, &512u16.to_le_bytes());
    set(&mut mem, BASE, MIP_ALB + 0x4A, &512u16.to_le_bytes());

    // Normal UTexture2D (GPU-only VT 512x512 BC5, Chunk.BulkData.Data == 0!)
    set(&mut mem, BASE, TEX_NRM + 0x100, &[1u8]); // TC_Normalmap
    set(&mut mem, BASE, TEX_NRM + 0x10E, &[0u8]); // linear
    set(&mut mem, BASE, TEX_NRM + 0x160, &PLAT_NRM.to_le_bytes());
    set(&mut mem, BASE, PLAT_NRM + 0x28, &VT.to_le_bytes());
    set(&mut mem, BASE, VT + VT_NUM_LAYERS, &1u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_NUM_MIPS, &1u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_WIDTH, &512u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_HEIGHT, &512u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_TILE_SIZE, &128u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_TILE_BORDER_SIZE, &4u32.to_le_bytes());
    set(&mut mem, BASE, VT + VT_LAYER_TYPES, &[21u8]); // PF_BC5
    put_tarray(&mut mem, BASE, VT + VT_CHUNKS, CHUNKS, 1);
    put_tarray(&mut mem, BASE, VT + VT_CHUNK_INDEX_PER_MIP, CHUNK_IDX, 1);
    put_tarray(&mut mem, BASE, VT + VT_BASE_OFFSET_PER_MIP, BASE_OFF, 1);
    put_tarray(&mut mem, BASE, VT + VT_TILE_DATA_OFFSET_PER_LAYER, LAYER_OFF, 1);
    put_tarray(&mut mem, BASE, VT + VT_TILE_OFFSET_DATA, TOD_ARR, 1);
    set(&mut mem, BASE, CHUNK_IDX, &0u32.to_le_bytes());
    set(&mut mem, BASE, BASE_OFF, &0u32.to_le_bytes());
    set(&mut mem, BASE, LAYER_OFF, &(tile_bytes as u32).to_le_bytes());
    put_tarray(&mut mem, BASE, TOD_ARR + VT_TILE_OFFSET_ADDRESSES, TOD_ADDRS, 1);
    put_tarray(&mut mem, BASE, TOD_ARR + VT_TILE_OFFSET_OFFSETS, TOD_OFFS, 1);
    set(&mut mem, BASE, TOD_ADDRS, &0u32.to_le_bytes());
    set(&mut mem, BASE, TOD_OFFS, &0u32.to_le_bytes());
    // Chunk BulkData: Data == 0 (GPU-only!), IoStore ChunkId set
    set(
        &mut mem,
        BASE,
        CHUNKS + 0x28,
        &(total_vt_bytes as u64).to_le_bytes()[..5],
    );
    set(&mut mem, BASE, CHUNKS + 0x2D, &0u64.to_le_bytes()[..5]);
    set(
        &mut mem,
        BASE,
        CHUNKS + 0x34,
        &iofmt::BULKDATA_PAYLOAD_IN_SEPARATE_FILE.to_le_bytes(),
    );
    set(&mut mem, BASE, CHUNKS + 0x38, &cid_nrm.raw);
    set(
        &mut mem,
        BASE,
        CHUNKS + VT_CHUNK_SIZE_IN_BYTES,
        &(total_vt_bytes as u32).to_le_bytes(),
    );
    set(&mut mem, BASE, CHUNKS + VT_CHUNK_CODEC_TYPE, &[4u8]);

    // ORM UTexture2D (non-VT BC3 512x512, BulkData.Data == 0!)
    set(&mut mem, BASE, TEX_ORM + 0x100, &[2u8]); // TC_Masks
    set(&mut mem, BASE, TEX_ORM + 0x10E, &[0u8]); // linear
    set(&mut mem, BASE, TEX_ORM + 0x160, &PLAT_ORM.to_le_bytes());
    set(&mut mem, BASE, PLAT_ORM + 0x0C, &[7u8]); // PF_DXT5 (BC3)
    put_tarray(&mut mem, BASE, PLAT_ORM + 0x18, MIPS_ORM_PTRS, 1);
    set(&mut mem, BASE, MIPS_ORM_PTRS, &MIP_ORM.to_le_bytes());
    set(
        &mut mem,
        BASE,
        MIP_ORM + 0x28,
        &(orm_bytes.len() as u64).to_le_bytes()[..5],
    );
    set(&mut mem, BASE, MIP_ORM + 0x2D, &0u64.to_le_bytes()[..5]);
    set(
        &mut mem,
        BASE,
        MIP_ORM + 0x34,
        &iofmt::BULKDATA_PAYLOAD_IN_SEPARATE_FILE.to_le_bytes(),
    );
    set(&mut mem, BASE, MIP_ORM + 0x38, &cid_orm.raw);
    set(&mut mem, BASE, MIP_ORM + 0x48, &512u16.to_le_bytes());
    set(&mut mem, BASE, MIP_ORM + 0x4A, &512u16.to_le_bytes());

    let reader = SliceMemory::new(BASE, &mem);
    // Confirm RAM-only reads return None for all three textures!
    assert!(read_texture2d_mip_layer_ex(&reader, 0, TEX_ALB, 0, 1024).is_none());
    assert!(read_texture2d_mip_layer_ex(&reader, 0, TEX_NRM, 0, 1024).is_none());
    assert!(read_texture2d_mip_layer_ex(&reader, 0, TEX_ORM, 0, 1024).is_none());

    // Now resolve via PbrChannelCache + IoStore -> all 3 decode at 512x512!
    let mut cache = PbrChannelCache::new();
    let info = cache
        .ensure_material_with_iostore(&reader, 0, MAT_MI, &mut iostore)
        .expect("decode material via IoStore")
        .clone();

    assert!(info.has_gpu_texture);
    assert_eq!(info.albedo_dims, [512, 512]);
    assert!(info.has_normal_texture);
    assert!(info.has_orm_texture);

    let nrm = cache.get_normal(TEX_NRM).expect("512x512 VT BC5 normal");
    assert_eq!((nrm.width, nrm.height), (512, 512));
    assert!(nrm.is_vt);
    assert_eq!(nrm.rgba8[0], 160);
    assert_eq!(nrm.rgba8[1], 128);
    assert!(nrm.rgba8[2] > 200);

    let orm = cache.get_orm(TEX_ORM).expect("512x512 non-VT BC3 ORM");
    assert_eq!((orm.width, orm.height), (512, 512));
    assert_eq!(orm.rgba8.len(), 512 * 512 * 4);
}

#[test]
fn mi_shared_rocks_and_bigpalm_recover_normal_orm_past_rvt_default_and_pivot_painter() {
    // Synthesize MI_Shared_Rocks -> Parent (MI_Rocks_Base):
    // - Child binds unreadable RVT placeholder (PlatformData == 0, SRGB == 0) AND Pivot Painter
    //   HDR float texture (EPixelFormat == 10 = PF_FloatRGBA, SRGB == 0) that previously
    //   hijacked normal_texture_ptr / orm_texture_ptr!
    // - Parent binds real BC5 Normal (TC_Normalmap) and BC1 ORM (TC_Masks) + NaniteOverrideMaterial.
    const BASE: u64 = 0x90_0000;
    const MI_CHILD: u64 = BASE;
    const MI_PARENT: u64 = BASE + 0x400;
    const MAT_BASE: u64 = BASE + 0x800;
    const TEX_RVT_BAD: u64 = BASE + 0xC00;
    const TEX_PIVOT_HDR: u64 = BASE + 0xE00;
    const TEX_ROCK_ALB: u64 = BASE + 0x1000;
    const TEX_ROCK_NRM: u64 = BASE + 0x1200;
    const TEX_ROCK_ORM: u64 = BASE + 0x1400;
    const PLAT_PIVOT: u64 = BASE + 0x1600;
    const PLAT_ALB: u64 = BASE + 0x1700;
    const PLAT_NRM: u64 = BASE + 0x1800;
    const PLAT_ORM: u64 = BASE + 0x1900;
    const MIPS_ALB_PTRS: u64 = BASE + 0x1A00;
    const MIP_ALB: u64 = BASE + 0x1A40;
    const MIPS_NRM_PTRS: u64 = BASE + 0x1B00;
    const MIP_NRM: u64 = BASE + 0x1B40;
    const MIPS_ORM_PTRS: u64 = BASE + 0x1C00;
    const MIP_ORM: u64 = BASE + 0x1C40;
    const CHILD_PARAMS: u64 = BASE + 0x1D00;
    const PARENT_PARAMS: u64 = BASE + 0x1E00;
    const PIX_ALB: u64 = BASE + 0x2000;
    const PIX_NRM: u64 = BASE + 0x2100;
    const PIX_ORM: u64 = BASE + 0x2200;

    let mut mem = vec![0u8; 0x3000];

    // Child MI_Shared_Rocks -> Parent MI_Rocks_Base -> Base MAT_BASE
    set(&mut mem, BASE, MI_CHILD + MAT_INSTANCE_PARENT, &MI_PARENT.to_le_bytes());
    set(&mut mem, BASE, MI_PARENT + MAT_INSTANCE_PARENT, &MAT_BASE.to_le_bytes());

    // Child params: Albedo + RVT placeholder (null PlatformData) + Pivot Painter HDR float (PF_FloatRGBA=10)
    put_tarray(&mut mem, BASE, MI_CHILD + MAT_INSTANCE_TEXTURE_PARAMS, CHILD_PARAMS, 3);
    set(&mut mem, BASE, CHILD_PARAMS + 0x10, &TEX_ROCK_ALB.to_le_bytes());
    set(&mut mem, BASE, CHILD_PARAMS + 0x28 + 0x10, &TEX_RVT_BAD.to_le_bytes());
    set(&mut mem, BASE, CHILD_PARAMS + 0x50 + 0x10, &TEX_PIVOT_HDR.to_le_bytes());

    // Parent params: real BC5 Normal + real RGBA8 ORM
    put_tarray(
        &mut mem,
        BASE,
        MI_PARENT + MAT_INSTANCE_TEXTURE_PARAMS,
        PARENT_PARAMS,
        2,
    );
    set(&mut mem, BASE, PARENT_PARAMS + 0x10, &TEX_ROCK_NRM.to_le_bytes());
    set(&mut mem, BASE, PARENT_PARAMS + 0x28 + 0x10, &TEX_ROCK_ORM.to_le_bytes());

    // TEX_RVT_BAD: linear TC_Normalmap placeholder with PlatformData == 0 (unreadable!)
    set(&mut mem, BASE, TEX_RVT_BAD + 0x100, &[1u8]);
    set(&mut mem, BASE, TEX_RVT_BAD + 0x10E, &[0u8]);
    set(&mut mem, BASE, TEX_RVT_BAD + 0x160, &0u64.to_le_bytes());

    // TEX_PIVOT_HDR: linear TC_Masks HDR float32/float16 PivotPos texture (EPixelFormat = 10 -> undecodable!)
    set(&mut mem, BASE, TEX_PIVOT_HDR + 0x100, &[2u8]);
    set(&mut mem, BASE, TEX_PIVOT_HDR + 0x10E, &[0u8]);
    set(&mut mem, BASE, TEX_PIVOT_HDR + 0x160, &PLAT_PIVOT.to_le_bytes());
    set(&mut mem, BASE, PLAT_PIVOT + 0x0C, &[10u8]); // PF_FloatRGBA

    // TEX_ROCK_ALB: 4x4 RGBA8 sRGB
    set(&mut mem, BASE, TEX_ROCK_ALB + 0x100, &[0u8]);
    set(&mut mem, BASE, TEX_ROCK_ALB + 0x10E, &[1u8]);
    set(&mut mem, BASE, TEX_ROCK_ALB + 0x160, &PLAT_ALB.to_le_bytes());
    set(&mut mem, BASE, PLAT_ALB + 0x0C, &[37u8]); // PF_R8G8B8A8
    put_tarray(&mut mem, BASE, PLAT_ALB + 0x18, MIPS_ALB_PTRS, 1);
    set(&mut mem, BASE, MIPS_ALB_PTRS, &MIP_ALB.to_le_bytes());
    set(&mut mem, BASE, MIP_ALB + 0x20, &PIX_ALB.to_le_bytes());
    set(&mut mem, BASE, MIP_ALB + 0x28, &[64, 0, 0, 0, 0]);
    set(&mut mem, BASE, MIP_ALB + 0x48, &4u16.to_le_bytes());
    set(&mut mem, BASE, MIP_ALB + 0x4A, &4u16.to_le_bytes());
    set(&mut mem, BASE, PIX_ALB, &[140u8, 128, 112, 255].repeat(16));

    // TEX_ROCK_NRM: 4x4 BC5 Normal on Parent
    set(&mut mem, BASE, TEX_ROCK_NRM + 0x100, &[1u8]); // TC_Normalmap
    set(&mut mem, BASE, TEX_ROCK_NRM + 0x10E, &[0u8]);
    set(&mut mem, BASE, TEX_ROCK_NRM + 0x160, &PLAT_NRM.to_le_bytes());
    set(&mut mem, BASE, PLAT_NRM + 0x0C, &[21u8]); // PF_BC5
    put_tarray(&mut mem, BASE, PLAT_NRM + 0x18, MIPS_NRM_PTRS, 1);
    set(&mut mem, BASE, MIPS_NRM_PTRS, &MIP_NRM.to_le_bytes());
    set(&mut mem, BASE, MIP_NRM + 0x20, &PIX_NRM.to_le_bytes());
    set(&mut mem, BASE, MIP_NRM + 0x28, &[16, 0, 0, 0, 0]);
    set(&mut mem, BASE, MIP_NRM + 0x48, &4u16.to_le_bytes());
    set(&mut mem, BASE, MIP_NRM + 0x4A, &4u16.to_le_bytes());
    set(
        &mut mem,
        BASE,
        PIX_NRM,
        &[128u8, 128, 0, 0, 0, 0, 0, 0, 128, 128, 0, 0, 0, 0, 0, 0],
    );

    // TEX_ROCK_ORM: 4x4 RGBA8 ORM on Parent
    set(&mut mem, BASE, TEX_ROCK_ORM + 0x100, &[2u8]); // TC_Masks
    set(&mut mem, BASE, TEX_ROCK_ORM + 0x10E, &[0u8]);
    set(&mut mem, BASE, TEX_ROCK_ORM + 0x160, &PLAT_ORM.to_le_bytes());
    set(&mut mem, BASE, PLAT_ORM + 0x0C, &[37u8]); // PF_R8G8B8A8
    put_tarray(&mut mem, BASE, PLAT_ORM + 0x18, MIPS_ORM_PTRS, 1);
    set(&mut mem, BASE, MIPS_ORM_PTRS, &MIP_ORM.to_le_bytes());
    set(&mut mem, BASE, MIP_ORM + 0x20, &PIX_ORM.to_le_bytes());
    set(&mut mem, BASE, MIP_ORM + 0x28, &[64, 0, 0, 0, 0]);
    set(&mut mem, BASE, MIP_ORM + 0x48, &4u16.to_le_bytes());
    set(&mut mem, BASE, MIP_ORM + 0x4A, &4u16.to_le_bytes());
    set(&mut mem, BASE, PIX_ORM, &[210u8, 196, 0, 255].repeat(16));

    let reader = SliceMemory::new(BASE, &mem);
    // Without recovery, resolve_material_pbr picks the child's unreadable RVT & PivotPos!
    let raw = resolve_material_pbr(&reader, 0, MI_CHILD);
    assert_eq!(raw.normal_texture_ptr, TEX_RVT_BAD);
    assert_eq!(raw.orm_texture_ptr, TEX_PIVOT_HDR);

    // With recovery in PbrChannelCache::ensure_material, placeholders are evicted and parent
    // Normal & ORM maps bind and decode cleanly!
    let mut cache = PbrChannelCache::new();
    let info = cache.ensure_material(&reader, 0, MI_CHILD).unwrap().clone();
    assert!(info.has_gpu_texture);
    assert_eq!(info.normal_texture_ptr, TEX_ROCK_NRM);
    assert!(info.has_normal_texture);
    assert_eq!(info.orm_texture_ptr, TEX_ROCK_ORM);
    assert!(info.has_orm_texture);
    let flags = cache.get_gpu_descriptor(MI_CHILD).unwrap().feature_flags();
    assert!(flags.contains(MaterialFeatureFlags::HAS_ALBEDO_TEX));
    assert!(flags.contains(MaterialFeatureFlags::HAS_NORMAL_TEX));
    assert!(flags.contains(MaterialFeatureFlags::HAS_ORM_TEX));

    // Verify placeholder classifier and wood/bark vs foliage classification:
    assert!(is_non_pbr_placeholder_texture("T_RVT_Default"));
    assert!(is_non_pbr_placeholder_texture(
        "BigPalm_SM_RGB_PivotPos_A_ParentIndexInt_UV2"
    ));
    assert!(is_non_pbr_placeholder_texture("BigPalm_SM_RGB_TipPos_A_Random0-1_UV2"));
    assert!(!is_non_pbr_placeholder_texture("T_Rock_01_Albedo"));
    assert!(!is_non_pbr_placeholder_texture("T_Rock_01_N"));

    let mut cut_surface = ResolvedMaterialPbr::default();
    cut_surface.base.material_name = "MI_BigPalm_cut_surface".into();
    let (_, is_foliage_cut, _) = classify_material_flags(&cut_surface);
    assert!(
        !is_foliage_cut,
        "MI_BigPalm_cut_surface is opaque wood, not TwoSidedFoliage"
    );

    let mut palm_leaves = ResolvedMaterialPbr::default();
    palm_leaves.base.material_name = "MI_BigPalm_Leaves".into();
    let (_, is_foliage_leaves, _) = classify_material_flags(&palm_leaves);
    assert!(is_foliage_leaves);

    // Verify shared-texture metadata cache preserves dims/VT flag across sibling materials:
    const SHARED_KEY: u64 = 0x0000_00AA_BBCC_DD00;
    record_uploaded_tex_meta(SHARED_KEY, 1024, 1024, PixelFormatKind::Bc7, false);
    let meta = lookup_uploaded_tex_meta(SHARED_KEY).expect("shared tex meta");
    assert_eq!(
        (meta.width, meta.height, meta.format, meta.is_vt),
        (1024, 1024, PixelFormatKind::Bc7, false)
    );
}

#[test]
fn mi_shared_rocks_evicts_ripple_sheet_binds_rock_material_triplanar_and_warm_sandstone_tint() {
    // 1. Weather/utility placeholders rejected from ORM and E003.
    assert!(is_non_pbr_placeholder_texture("Ripple_Sheet"));
    assert!(is_non_pbr_placeholder_texture("Heightmap"));
    assert!(is_non_pbr_placeholder_texture("TA_NewGrass_BCR"));
    assert!(is_non_pbr_placeholder_texture(
        "SM_Coral_Table_E_RGB_PivotPos_A_ParentIndexInt_UV2"
    ));
    let (ripple_score, _) = score_recovery_orm("RainRipples", "Ripple_Sheet", 2, Some(false));
    assert!(ripple_score < 0, "Ripple_Sheet must never score positive as ORM");

    // 2. T_Rock_01_Material scores strongly as rock ORM.
    let (rock_mat_score, _) = score_recovery_orm("", "T_Rock_01_Material", 2, Some(false));
    assert!(
        rock_mat_score >= 120,
        "T_Rock_01_Material must score strongly as ORM (got {rock_mat_score})"
    );

    // 3. MI_Shared_Rocks with neutral-grey T_Rock_01_Albedo enables triplanar world-aligned
    //    sampling AND warm Island sandstone calibration when no chromatic UE5 tint exists.
    let mut rocks = ResolvedMaterialPbr::default();
    rocks.base.material_name = "MI_Shared_Rocks".into();
    rocks.base.texture_name = "T_Rock_01_Albedo".into();
    rocks.base.albedo_texture_ptr = 0x5001;
    rocks.normal_texture_ptr = 0x5002;
    rocks.normal_texture_name = "T_Rock_01_Normal".into();
    rocks.orm_texture_ptr = 0x5003;
    rocks.orm_texture_name = "T_Rock_01_Material".into();
    let mut extras = RecoveredMaterialExtras::default();
    extras.force_triplanar = is_tileable_world_aligned_rock_material(
        &rocks.base.material_name,
        &rocks.base.texture_name,
        &extras.parent_names,
    );
    assert!(extras.force_triplanar);

    let neutral_grey = AlbedoMipSummary {
        mean_rgb: [0.58, 0.57, 0.56],
        mean_alpha: 1.0,
        saturation: 0.03,
        luma_stddev: 0.11,
    };
    assert!(maybe_calibrate_neutral_rock_tint(
        &mut rocks,
        &extras,
        false,
        false,
        Some(neutral_grey),
    ));
    assert_eq!(rocks.color_tint, Some(WARM_ISLAND_SANDSTONE_TINT));

    let tr = translate_resolved_material(
        0x5000,
        &rocks,
        false,
        false,
        &extras,
        &MaterialBridgeChannels {
            albedo_dims: [1024, 1024],
            albedo_format: Some(PixelFormatKind::Bc7),
            albedo_is_vt: false,
            albedo_vt_layers: Vec::new(),
            has_albedo: true,
            normal_ptr: 0x5002,
            normal_vt_layer: None,
            normal_dims: [1024, 1024],
            normal_format: Some(PixelFormatKind::Bc5),
            has_normal: true,
            orm_ptr: 0x5003,
            orm_vt_layer: None,
            orm_dims: [1024, 1024],
            orm_format: Some(PixelFormatKind::Bc7),
            has_orm: true,
            orm_summary: Some(OrmChannelSummary {
                mean_ao: 0.88,
                mean_roughness: 0.84,
                mean_metallic: 0.0,
            }),
            emissive_dims: [0, 0],
            emissive_format: None,
            has_emissive: false,
            emissive_color: None,
        },
    );
    assert!(tr.feature_flags.contains(MaterialFeatureFlags::TRIPLANAR_WORLD_ALIGNED));
    assert!(tr.gpu.detail_triplanar_wind[2] >= 0.35);
    assert!(tr.gpu.base_color_alpha_clip[0] > tr.gpu.base_color_alpha_clip[2] * 1.8);

    // 4. Explicit chromatic UE5 vector tint is preserved untouched, and snow/obsidian rocks are skipped.
    let mut custom_rock = rocks.clone();
    custom_rock.color_tint = Some([0.35, 0.52, 0.28, 1.0]);
    assert!(!maybe_calibrate_neutral_rock_tint(
        &mut custom_rock,
        &extras,
        false,
        false,
        Some(neutral_grey),
    ));
    assert_eq!(custom_rock.color_tint, Some([0.35, 0.52, 0.28, 1.0]));

    let mut snow_rock = ResolvedMaterialPbr::default();
    snow_rock.base.material_name = "MI_Snow_Rocks".into();
    snow_rock.base.texture_name = "T_Rock_01_Albedo".into();
    assert!(!maybe_calibrate_neutral_rock_tint(
        &mut snow_rock,
        &RecoveredMaterialExtras::default(),
        false,
        false,
        Some(neutral_grey),
    ));
    assert!(snow_rock.color_tint.is_none());
}

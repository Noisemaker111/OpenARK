//! Compact GPU-aligned `#[repr(C)]` universal PBR material descriptor, feature bitflags,
//! packed ORM swizzle encoding, and deterministic O(1) deduplicating `MaterialTableBuilder`.
//!
//! Layout contract:
//! - `UniversalMaterialGpu` is strictly **144 bytes** (`9 × 16`-byte `vec4` lanes), `align(16)`,
//!   with **zero implicit padding** so it matches WGSL `var<storage, read> materials: array<UniversalMaterialGpu>`
//!   byte-for-byte across Vulkan, DX12, Metal, and WebGPU.
//! - Zero `unsafe` code: GPU serialization uses deterministic little-endian word encoding.

use std::collections::HashMap;
use std::mem::{align_of, offset_of, size_of};

use crate::schema::{UeBlendMode, UeShadingModel};

/// Sentinel bindless texture index indicating no texture is bound to a channel.
pub const INVALID_TEXTURE_INDEX: u32 = u32::MAX;

/// Strongly-typed bindless index set assigned by the renderer's texture table for the
/// 7 universal PBR channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BindlessTextureIndices {
    pub albedo: u32,
    pub normal: u32,
    pub orm: u32,
    pub emissive: u32,
    pub subsurface: u32,
    pub detail_normal: u32,
    pub alpha_mask: u32,
}

impl Default for BindlessTextureIndices {
    fn default() -> Self {
        Self {
            albedo: INVALID_TEXTURE_INDEX,
            normal: INVALID_TEXTURE_INDEX,
            orm: INVALID_TEXTURE_INDEX,
            emissive: INVALID_TEXTURE_INDEX,
            subsurface: INVALID_TEXTURE_INDEX,
            detail_normal: INVALID_TEXTURE_INDEX,
            alpha_mask: INVALID_TEXTURE_INDEX,
        }
    }
}

/// Feature bitflags packed into `UniversalMaterialGpu::flags_and_swizzle[0]`.
///
/// Bit positions are mirrored verbatim as `const MAT_FLAG_*` in `universal_pbr.wgsl`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct MaterialFeatureFlags(u32);

impl MaterialFeatureFlags {
    pub const NONE: Self = Self(0);
    pub const HAS_ALBEDO_TEX: Self = Self(1 << 0);
    pub const HAS_NORMAL_TEX: Self = Self(1 << 1);
    pub const HAS_ORM_TEX: Self = Self(1 << 2);
    pub const HAS_EMISSIVE_TEX: Self = Self(1 << 3);
    pub const HAS_SUBSURFACE: Self = Self(1 << 4);
    pub const TWO_SIDED_FOLIAGE: Self = Self(1 << 5);
    pub const ALPHA_MASKED: Self = Self(1 << 6);
    pub const TRIPLANAR_WORLD_ALIGNED: Self = Self(1 << 7);
    pub const WIND_WPO: Self = Self(1 << 8);
    pub const DETAIL_NORMAL: Self = Self(1 << 9);
    pub const CLEAR_COAT: Self = Self(1 << 10);
    pub const UNLIT: Self = Self(1 << 11);
    pub const WETNESS_RESPONSE: Self = Self(1 << 12);
    pub const HAS_SUBSURFACE_TEX: Self = Self(1 << 13);
    pub const HAS_ALPHA_MASK_TEX: Self = Self(1 << 14);
    pub const TWO_SIDED: Self = Self(1 << 15);
    pub const NORMAL_IS_BC5: Self = Self(1 << 16);
    pub const ALPHA_TO_COVERAGE: Self = Self(1 << 17);
    pub const TRANSLUCENT: Self = Self(1 << 18);
    pub const DETAIL_NORMAL_IS_BC5: Self = Self(1 << 19);

    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & ((1u32 << 20) - 1))
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    #[inline]
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

/// Source selector for an individual packed PBR scalar channel in WGSL.
/// Encoded as a 4-bit nibble inside [`OrmChannelSwizzle::pack_u32`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ChannelSource {
    R = 0,
    G = 1,
    B = 2,
    A = 3,
    ConstZero = 4,
    ConstOne = 5,
    FallbackScalar = 6,
}

/// Packed channel swizzle for linear Roughness / Metallic / AO maps.
///
/// Covers all standard UE5/ARK/Megascans/Substance/Workshop mod conventions without shader permutations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum OrmChannelSwizzle {
    /// R = AO, G = Roughness, B = Metallic (standard UE5 / ARK ORM / ARM).
    #[default]
    Orm = 0,
    /// R = AO, G = Roughness, B = Displacement (Megascans ORD; Metallic = 0).
    Ord = 1,
    /// R = Metallic, G = Roughness, B = AO (MRA / MRAO).
    Mrao = 2,
    /// R = Roughness, G = Metallic, B = AO (RMA / RMO / RoughMetalAO).
    Rmo = 3,
    /// R = Specular, G = Roughness, B = Metallic (SRM; AO = 1).
    Srm = 4,
    /// Single-channel linear roughness (`BC4` / `G8` `_R`): R = Roughness, AO = 1, Metallic = Fallback.
    SingleChannelRoughness = 5,
    /// Single-channel linear metallic (`BC4` / `G8` `_M`): R = Metallic, AO = 1, Roughness = Fallback.
    SingleChannelMetallic = 6,
    /// Single-channel linear AO (`BC4` / `G8` `_AO`): R = AO, Roughness = Fallback, Metallic = Fallback.
    SingleChannelAo = 7,
}

impl OrmChannelSwizzle {
    /// Returns `(ao_source, roughness_source, metallic_source)` for this packed layout.
    pub const fn channel_sources(self) -> (ChannelSource, ChannelSource, ChannelSource) {
        match self {
            Self::Orm => (ChannelSource::R, ChannelSource::G, ChannelSource::B),
            Self::Ord => (ChannelSource::R, ChannelSource::G, ChannelSource::ConstZero),
            Self::Mrao => (ChannelSource::B, ChannelSource::G, ChannelSource::R),
            Self::Rmo => (ChannelSource::B, ChannelSource::R, ChannelSource::G),
            Self::Srm => (ChannelSource::ConstOne, ChannelSource::G, ChannelSource::B),
            Self::SingleChannelRoughness => (
                ChannelSource::ConstOne,
                ChannelSource::R,
                ChannelSource::FallbackScalar,
            ),
            Self::SingleChannelMetallic => (
                ChannelSource::ConstOne,
                ChannelSource::FallbackScalar,
                ChannelSource::R,
            ),
            Self::SingleChannelAo => (
                ChannelSource::R,
                ChannelSource::FallbackScalar,
                ChannelSource::FallbackScalar,
            ),
        }
    }

    /// Packs `(ao_nibble | (rough_nibble << 4) | (metal_nibble << 8) | (tag << 12))` for WGSL.
    pub const fn pack_u32(self) -> u32 {
        let (ao, rough, metal) = self.channel_sources();
        (ao as u32) | ((rough as u32) << 4) | ((metal as u32) << 8) | ((self as u32) << 12)
    }

    /// Recovers the swizzle enum from its packed WGSL `u32` representation.
    pub const fn from_packed_u32(packed: u32) -> Self {
        match (packed >> 12) & 0x0F {
            0 => Self::Orm,
            1 => Self::Ord,
            2 => Self::Mrao,
            3 => Self::Rmo,
            4 => Self::Srm,
            5 => Self::SingleChannelRoughness,
            6 => Self::SingleChannelMetallic,
            7 => Self::SingleChannelAo,
            _ => Self::Orm,
        }
    }
}

/// GPU-ready `#[repr(C, align(16))]` universal material descriptor for WGSL `storage<read>` buffers.
///
/// Exact layout (**144 bytes**, 9 × `vec4`, zero implicit padding):
///
/// | Offset | Rust Field | WGSL Field | Contents |
/// | --- | --- | --- | --- |
/// | `0` | `tex_primary: [u32; 4]` | `tex_primary: vec4<u32>` | `[albedo, normal, orm, emissive]` bindless indices |
/// | `16` | `tex_secondary: [u32; 4]` | `tex_secondary: vec4<u32>` | `[subsurface, detail_normal, alpha_mask, blend_shading_pack]` |
/// | `32` | `flags_and_swizzle: [u32; 4]` | `flags_and_swizzle: vec4<u32>` | `[feature_flags, orm_swizzle, vt_layers_pack, content_hash_lo]` |
/// | `48` | `base_color_alpha_clip: [f32; 4]` | `base_color_alpha_clip: vec4<f32>` | `[tint_r, tint_g, tint_b, opacity_mask_clip]` |
/// | `64` | `pbr_scalars: [f32; 4]` | `pbr_scalars: vec4<f32>` | `[roughness, metallic, ao, normal_strength]` |
/// | `80` | `emissive_color_intensity: [f32; 4]` | `emissive_color_intensity: vec4<f32>` | `[emissive_r, emissive_g, emissive_b, emissive_intensity]` |
/// | `96` | `subsurface_color_strength: [f32; 4]` | `subsurface_color_strength: vec4<f32>` | `[sss_r, sss_g, sss_b, subsurface_strength]` |
/// | `112` | `detail_triplanar_wind: [f32; 4]` | `detail_triplanar_wind: vec4<f32>` | `[detail_uv_scale, detail_strength, triplanar_scale, wind_wpo_strength]` |
/// | `128` | `coat_wetness_uv: [f32; 4]` | `coat_wetness_uv: vec4<f32>` | `[clear_coat, clear_coat_roughness, wetness_response, uv_tiling_scale]` |
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C, align(16))]
pub struct UniversalMaterialGpu {
    pub tex_primary: [u32; 4],
    pub tex_secondary: [u32; 4],
    pub flags_and_swizzle: [u32; 4],
    pub base_color_alpha_clip: [f32; 4],
    pub pbr_scalars: [f32; 4],
    pub emissive_color_intensity: [f32; 4],
    pub subsurface_color_strength: [f32; 4],
    pub detail_triplanar_wind: [f32; 4],
    pub coat_wetness_uv: [f32; 4],
}

// Compile-time C-ABI & WGSL std430 layout verification (zero runtime cost).
const _: () = {
    assert!(size_of::<UniversalMaterialGpu>() == 144);
    assert!(align_of::<UniversalMaterialGpu>() == 16);
    assert!(offset_of!(UniversalMaterialGpu, tex_primary) == 0);
    assert!(offset_of!(UniversalMaterialGpu, tex_secondary) == 16);
    assert!(offset_of!(UniversalMaterialGpu, flags_and_swizzle) == 32);
    assert!(offset_of!(UniversalMaterialGpu, base_color_alpha_clip) == 48);
    assert!(offset_of!(UniversalMaterialGpu, pbr_scalars) == 64);
    assert!(offset_of!(UniversalMaterialGpu, emissive_color_intensity) == 80);
    assert!(offset_of!(UniversalMaterialGpu, subsurface_color_strength) == 96);
    assert!(offset_of!(UniversalMaterialGpu, detail_triplanar_wind) == 112);
    assert!(offset_of!(UniversalMaterialGpu, coat_wetness_uv) == 128);
};

impl Default for UniversalMaterialGpu {
    fn default() -> Self {
        Self {
            tex_primary: [INVALID_TEXTURE_INDEX; 4],
            tex_secondary: [
                INVALID_TEXTURE_INDEX,
                INVALID_TEXTURE_INDEX,
                INVALID_TEXTURE_INDEX,
                pack_blend_and_shading(UeBlendMode::Opaque, UeShadingModel::DefaultLit),
            ],
            flags_and_swizzle: [
                MaterialFeatureFlags::NONE.bits(),
                OrmChannelSwizzle::Orm.pack_u32(),
                0,
                0,
            ],
            base_color_alpha_clip: [1.0, 1.0, 1.0, 0.333],
            pbr_scalars: [0.82, 0.0, 1.0, 1.0],
            emissive_color_intensity: [0.0, 0.0, 0.0, 0.0],
            subsurface_color_strength: [0.0, 0.0, 0.0, 0.0],
            detail_triplanar_wind: [8.0, 0.0, 0.01, 0.0],
            coat_wetness_uv: [0.0, 0.12, 0.0, 1.0],
        }
    }
}

/// Packs `(blend_mode, shading_model)` into `tex_secondary[3]`.
#[inline]
pub const fn pack_blend_and_shading(blend: UeBlendMode, shading: UeShadingModel) -> u32 {
    (blend.as_u8() as u32) | ((shading.as_u8() as u32) << 8)
}

/// Packs Virtual Texture layer indices `(albedo_layer, normal_layer, orm_layer, emissive_layer)`
/// into `flags_and_swizzle[2]`.
#[inline]
pub const fn pack_vt_layers(albedo: u8, normal: u8, orm: u8, emissive: u8) -> u32 {
    (albedo as u32)
        | ((normal as u32) << 8)
        | ((orm as u32) << 16)
        | ((emissive as u32) << 24)
}

impl UniversalMaterialGpu {
    pub const SIZE_BYTES: usize = 144;
    pub const ALIGN_BYTES: usize = 16;
    pub const U32_WORDS: usize = 36;

    #[inline]
    pub const fn feature_flags(&self) -> MaterialFeatureFlags {
        MaterialFeatureFlags::from_bits_truncate(self.flags_and_swizzle[0])
    }

    #[inline]
    pub const fn orm_swizzle(&self) -> OrmChannelSwizzle {
        OrmChannelSwizzle::from_packed_u32(self.flags_and_swizzle[1])
    }

    #[inline]
    pub const fn blend_mode_raw(&self) -> u8 {
        (self.tex_secondary[3] & 0xFF) as u8
    }

    #[inline]
    pub const fn shading_model_raw(&self) -> u8 {
        ((self.tex_secondary[3] >> 8) & 0xFF) as u8
    }

    /// Assigns concrete bindless texture table indices into the descriptor.
    pub fn with_bindless_indices(mut self, indices: BindlessTextureIndices) -> Self {
        self.tex_primary = [
            indices.albedo,
            indices.normal,
            indices.orm,
            indices.emissive,
        ];
        self.tex_secondary[0] = indices.subsurface;
        self.tex_secondary[1] = indices.detail_normal;
        self.tex_secondary[2] = indices.alpha_mask;
        self
    }

    /// Returns `true` iff every floating-point scalar in the GPU descriptor is finite (no NaN/Inf).
    pub fn all_scalars_finite(&self) -> bool {
        self.base_color_alpha_clip
            .iter()
            .chain(self.pbr_scalars.iter())
            .chain(self.emissive_color_intensity.iter())
            .chain(self.subsurface_color_strength.iter())
            .chain(self.detail_triplanar_wind.iter())
            .chain(self.coat_wetness_uv.iter())
            .all(|v| v.is_finite())
    }

    /// Canonicalizes any `-0.0` bits to `+0.0` and converts the descriptor into 36 deterministic
    /// `u32` words in exact C-ABI / WGSL memory order (zero `unsafe`).
    pub fn to_u32_words(&self) -> [u32; Self::U32_WORDS] {
        let mut out = [0u32; Self::U32_WORDS];
        out[0..4].copy_from_slice(&self.tex_primary);
        out[4..8].copy_from_slice(&self.tex_secondary);
        out[8..12].copy_from_slice(&self.flags_and_swizzle);
        write_f32x4_bits(&mut out[12..16], self.base_color_alpha_clip);
        write_f32x4_bits(&mut out[16..20], self.pbr_scalars);
        write_f32x4_bits(&mut out[20..24], self.emissive_color_intensity);
        write_f32x4_bits(&mut out[24..28], self.subsurface_color_strength);
        write_f32x4_bits(&mut out[28..32], self.detail_triplanar_wind);
        write_f32x4_bits(&mut out[32..36], self.coat_wetness_uv);
        out
    }

    /// Serializes this descriptor to a 144-byte little-endian GPU buffer slice (zero `unsafe`).
    pub fn to_le_bytes(&self) -> [u8; Self::SIZE_BYTES] {
        let words = self.to_u32_words();
        let mut bytes = [0u8; Self::SIZE_BYTES];
        for (i, w) in words.iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        bytes
    }

    /// Deterministic 64-bit FNV-1a content hash of all semantic fields (excluding `flags_and_swizzle[3]`,
    /// which stores the truncated hash itself).
    pub fn content_hash(&self) -> u64 {
        let mut words = self.to_u32_words();
        words[11] = 0; // Exclude content_hash_lo self-field so hash is idempotent.
        fnv1a_u32_words(&words)
    }

    /// Exact semantic bit-equality (excluding `content_hash_lo` slot) for collision-safe dedup.
    pub fn semantic_bit_eq(&self, other: &Self) -> bool {
        let mut a = self.to_u32_words();
        let mut b = other.to_u32_words();
        a[11] = 0;
        b[11] = 0;
        a == b
    }
}

#[inline]
fn canonical_f32_bits(v: f32) -> u32 {
    if v == 0.0 || !v.is_finite() {
        0.0f32.to_bits()
    } else {
        v.to_bits()
    }
}

#[inline]
fn write_f32x4_bits(dst: &mut [u32], src: [f32; 4]) {
    dst[0] = canonical_f32_bits(src[0]);
    dst[1] = canonical_f32_bits(src[1]);
    dst[2] = canonical_f32_bits(src[2]);
    dst[3] = canonical_f32_bits(src[3]);
}

/// Deterministic 64-bit FNV-1a hash over `u32` words (no randomized SipHash seed).
pub(crate) fn fnv1a_u32_words(words: &[u32]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &w in words {
        for b in w.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// O(1) index into the GPU `materials: array<UniversalMaterialGpu>` storage buffer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct MaterialSlot(pub u32);

/// Deterministic deduplicating material table builder with O(1) slot lookup by UE material key
/// and collision-safe content hashing.
#[derive(Clone, Debug, Default)]
pub struct MaterialTableBuilder {
    descriptors: Vec<UniversalMaterialGpu>,
    /// `content_hash -> Vec<slot_index>` (almost always length 1; handles hypothetical hash collisions cleanly).
    dedup_buckets: HashMap<u64, Vec<u32>>,
    /// External material key (e.g. `UMaterialInterface*` pointer or asset ID) -> `MaterialSlot`.
    key_to_slot: HashMap<u64, MaterialSlot>,
    dedup_hits: u64,
}

impl MaterialTableBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            descriptors: Vec::with_capacity(cap),
            dedup_buckets: HashMap::with_capacity(cap),
            key_to_slot: HashMap::with_capacity(cap),
            dedup_hits: 0,
        }
    }

    /// Inserts or deduplicates a GPU descriptor and binds `material_key` (if non-zero) to its slot.
    ///
    /// Calling `insert` with an identical descriptor (same flags, texture indices, swizzle, and scalars)
    /// reuses the existing [`MaterialSlot`] in O(1) time.
    pub fn insert(&mut self, material_key: u64, mut desc: UniversalMaterialGpu) -> MaterialSlot {
        let hash = desc.content_hash();
        desc.flags_and_swizzle[3] = (hash & 0xFFFF_FFFF) as u32;

        if let Some(bucket) = self.dedup_buckets.get(&hash) {
            for &existing_idx in bucket {
                if self.descriptors[existing_idx as usize].semantic_bit_eq(&desc) {
                    let slot = MaterialSlot(existing_idx);
                    self.dedup_hits = self.dedup_hits.saturating_add(1);
                    if material_key != 0 {
                        self.key_to_slot.insert(material_key, slot);
                    }
                    return slot;
                }
            }
        }

        let idx = self.descriptors.len() as u32;
        let slot = MaterialSlot(idx);
        self.descriptors.push(desc);
        self.dedup_buckets.entry(hash).or_default().push(idx);
        if material_key != 0 {
            self.key_to_slot.insert(material_key, slot);
        }
        slot
    }

    /// O(1) slot lookup by `material_key`.
    #[inline]
    pub fn lookup_key(&self, material_key: u64) -> Option<MaterialSlot> {
        self.key_to_slot.get(&material_key).copied()
    }

    /// O(1) descriptor lookup by [`MaterialSlot`].
    #[inline]
    pub fn get(&self, slot: MaterialSlot) -> Option<&UniversalMaterialGpu> {
        self.descriptors.get(slot.0 as usize)
    }

    #[inline]
    pub fn as_slice(&self) -> &[UniversalMaterialGpu] {
        &self.descriptors
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.descriptors.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.descriptors.is_empty()
    }

    #[inline]
    pub fn dedup_hits(&self) -> u64 {
        self.dedup_hits
    }

    /// Serializes the entire material table into contiguous little-endian GPU bytes ready for
    /// `wgpu::Queue::write_buffer` (zero `unsafe`).
    pub fn to_gpu_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(self.descriptors.len() * UniversalMaterialGpu::SIZE_BYTES);
        for desc in &self.descriptors {
            buf.extend_from_slice(&desc.to_le_bytes());
        }
        buf
    }

    /// Deterministic 64-bit hash of the entire ordered GPU table.
    pub fn table_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for desc in &self.descriptors {
            let dh = desc.content_hash();
            for b in dh.to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_descriptor_layout_size_alignment_and_zero_padding() {
        assert_eq!(size_of::<UniversalMaterialGpu>(), 144);
        assert_eq!(align_of::<UniversalMaterialGpu>(), 16);
        assert_eq!(UniversalMaterialGpu::SIZE_BYTES, 144);
        assert_eq!(UniversalMaterialGpu::U32_WORDS * 4, 144);

        let d = UniversalMaterialGpu::default();
        assert!(d.all_scalars_finite());
        assert_eq!(d.to_le_bytes().len(), 144);
    }

    #[test]
    fn orm_swizzle_pack_roundtrip_all_variants() {
        let all = [
            OrmChannelSwizzle::Orm,
            OrmChannelSwizzle::Ord,
            OrmChannelSwizzle::Mrao,
            OrmChannelSwizzle::Rmo,
            OrmChannelSwizzle::Srm,
            OrmChannelSwizzle::SingleChannelRoughness,
            OrmChannelSwizzle::SingleChannelMetallic,
            OrmChannelSwizzle::SingleChannelAo,
        ];
        for swizzle in all {
            let packed = swizzle.pack_u32();
            assert_eq!(OrmChannelSwizzle::from_packed_u32(packed), swizzle);
        }
    }

    #[test]
    fn negative_zero_canonicalizes_for_deterministic_dedup() {
        let mut a = UniversalMaterialGpu::default();
        let mut b = UniversalMaterialGpu::default();
        a.pbr_scalars[1] = 0.0;
        b.pbr_scalars[1] = -0.0;

        assert_eq!(a.content_hash(), b.content_hash());
        assert_eq!(a.to_le_bytes(), b.to_le_bytes());

        let mut table = MaterialTableBuilder::new();
        let sa = table.insert(1, a);
        let sb = table.insert(2, b);
        assert_eq!(sa, sb);
        assert_eq!(table.len(), 1);
        assert_eq!(table.dedup_hits(), 1);
    }

    #[test]
    fn feature_flags_operations_and_truncation() {
        let mut f = MaterialFeatureFlags::NONE;
        f.insert(MaterialFeatureFlags::HAS_ALBEDO_TEX);
        f.insert(MaterialFeatureFlags::WIND_WPO);
        assert!(f.contains(MaterialFeatureFlags::HAS_ALBEDO_TEX));
        assert!(f.contains(MaterialFeatureFlags::WIND_WPO));
        assert!(!f.contains(MaterialFeatureFlags::UNLIT));
        f.remove(MaterialFeatureFlags::WIND_WPO);
        assert!(!f.contains(MaterialFeatureFlags::WIND_WPO));
        assert_eq!(
            MaterialFeatureFlags::from_bits_truncate(u32::MAX).bits(),
            (1u32 << 20) - 1
        );
    }
}

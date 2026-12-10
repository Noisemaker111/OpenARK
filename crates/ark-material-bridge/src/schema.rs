//! Pure-data UE5 material snapshot schema aligned 1:1 with Track A (`ark-ue-bridge`'s
//! `material_vt.rs` and `ark-renderer-host`'s `cache_tex.rs`).
//!
//! Zero pointers, zero unsafe memory access, zero hardcoded game-specific allowlists.
//! Any UE5 `UMaterialInterface` / `UMaterialInstance` / `FMaterialResource` from base ASA,
//! DLC maps, or arbitrary Workshop mods can be represented as a [`RawUeMaterialSnapshot`].

use std::collections::BTreeMap;

/// UE5 `EBlendMode` subset covering opaque, alpha-masked, and translucent/additive/modulate passes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UeBlendMode {
    #[default]
    Opaque = 0,
    Masked = 1,
    Translucent = 2,
    Additive = 3,
    Modulate = 4,
}

impl UeBlendMode {
    /// Decodes a raw UE5 `EBlendMode` byte (`UMaterial::BlendMode` / `BasePropertyOverrides`).
    pub const fn from_ue_raw(raw: u8) -> Self {
        match raw {
            0 => Self::Opaque,
            1 => Self::Masked,
            2 => Self::Translucent,
            3 => Self::Additive,
            4 => Self::Modulate,
            _ => Self::Translucent,
        }
    }

    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn is_translucent_family(self) -> bool {
        matches!(self, Self::Translucent | Self::Additive | Self::Modulate)
    }
}

/// UE5 `EMaterialShadingModel` subset mapped to our universal PBR evaluation model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UeShadingModel {
    Unlit = 0,
    #[default]
    DefaultLit = 1,
    Subsurface = 2,
    ClearCoat = 3,
    TwoSidedFoliage = 4,
    Water = 5,
    Eye = 6,
    Hair = 7,
}

impl UeShadingModel {
    /// Decodes a raw UE5 `EMaterialShadingModel` byte (`UMaterial::ShadingModel`).
    ///
    /// Matches Track A `material_vt::decode_shading_model` plus Water/Eye/Hair extensions.
    pub const fn from_ue_raw(raw: u8) -> Self {
        match raw {
            0 => Self::Unlit,
            1 => Self::DefaultLit,
            2 | 3 | 5 => Self::Subsurface, // Subsurface, PreintegratedSkin, SubsurfaceProfile
            4 => Self::ClearCoat,
            6 => Self::TwoSidedFoliage,
            7 => Self::Hair,
            9 => Self::Eye,
            10 => Self::Water, // SingleLayerWater
            _ => Self::DefaultLit,
        }
    }

    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Pixel format of a UE5 `UTexture2D` / `FVirtualTextureBuiltData` layer.
/// Superset of Track A's `PixelFormatKind`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TexturePixelFormat {
    #[default]
    Unknown = 0,
    Bgra8 = 1,
    Rgba8 = 2,
    Bc1 = 3,
    Bc2 = 4,
    Bc3 = 5,
    Bc4 = 6,
    Bc5 = 7,
    Bc6h = 8,
    Bc7 = 9,
    G8 = 10,
    G16 = 11,
    Rgba16f = 12,
}

impl TexturePixelFormat {
    /// Returns `true` for 2-channel tangent-space normal block compression (`PF_BC5`).
    pub const fn is_bc5_normal(self) -> bool {
        matches!(self, Self::Bc5)
    }

    /// Returns `true` for single-channel grayscale/mask formats (`PF_BC4`, `PF_G8`, `PF_G16`).
    pub const fn is_single_channel(self) -> bool {
        matches!(self, Self::Bc4 | Self::G8 | Self::G16)
    }

    /// Returns `true` for HDR floating-point texture formats (`PF_BC6H`, `PF_FloatRGBA`).
    pub const fn is_hdr(self) -> bool {
        matches!(self, Self::Bc6h | Self::Rgba16f)
    }

    /// Returns `true` for 3/4-channel color-capable formats suitable for sRGB Albedo / Emissive.
    pub const fn is_color_capable(self) -> bool {
        matches!(
            self,
            Self::Bgra8 | Self::Rgba8 | Self::Bc1 | Self::Bc2 | Self::Bc3 | Self::Bc7 | Self::Unknown
        )
    }

    /// Returns `true` for 3/4-channel linear formats suitable for packed ORM/ORD/MRAO maps.
    pub const fn is_packed_mask_capable(self) -> bool {
        matches!(
            self,
            Self::Bgra8
                | Self::Rgba8
                | Self::Bc1
                | Self::Bc2
                | Self::Bc3
                | Self::Bc7
                | Self::Unknown
        )
    }
}

/// UE5 `TextureCompressionSettings` (`UTexture::CompressionSettings` at `+0x100`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextureCompression {
    #[default]
    Default,
    Normalmap,
    Masks,
    Grayscale,
    Displacementmap,
    VectorDisplacementmap,
    Hdr,
    EditorIcon,
    Alpha,
    DistanceFieldFont,
    HdrCompressed,
    Bc7,
    HalfFloat,
    Lq,
    Other(u8),
}

impl TextureCompression {
    pub const fn from_ue_raw(raw: u8) -> Self {
        match raw {
            0 => Self::Default,
            1 => Self::Normalmap,
            2 => Self::Masks,
            3 => Self::Grayscale,
            4 => Self::Displacementmap,
            5 => Self::VectorDisplacementmap,
            6 => Self::Hdr,
            7 => Self::EditorIcon,
            8 => Self::Alpha,
            9 => Self::DistanceFieldFont,
            10 => Self::HdrCompressed,
            11 => Self::Bc7,
            12 => Self::HalfFloat,
            13 => Self::Lq,
            other => Self::Other(other),
        }
    }

    pub const fn is_albedo_compatible(self) -> bool {
        matches!(
            self,
            Self::Default | Self::EditorIcon | Self::Bc7 | Self::Lq
        )
    }

    pub const fn is_normal(self) -> bool {
        matches!(self, Self::Normalmap)
    }

    pub const fn is_masks(self) -> bool {
        matches!(self, Self::Masks)
    }

    pub const fn is_linear_forced(self) -> bool {
        matches!(
            self,
            Self::Normalmap
                | Self::Masks
                | Self::Grayscale
                | Self::Displacementmap
                | Self::VectorDisplacementmap
                | Self::Alpha
        )
    }
}

/// A single `FStaticSwitchParameter` entry along the `UMaterialInstance` parent chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaticSwitchEntry {
    pub name: String,
    pub value: bool,
    pub override_enabled: bool,
    /// `0` = leaf child `UMaterialInstance`, `1` = direct parent, `2` = grandparent, etc.
    pub chain_depth: u8,
}

impl StaticSwitchEntry {
    pub fn new(name: impl Into<String>, value: bool, chain_depth: u8) -> Self {
        Self {
            name: name.into(),
            value,
            override_enabled: true,
            chain_depth,
        }
    }
}

/// A single `FScalarParameterValue` entry along the material parent chain.
#[derive(Clone, Debug, PartialEq)]
pub struct ScalarParam {
    pub name: String,
    pub value: f32,
    /// `0` = leaf child `UMaterialInstance`, higher = ancestor.
    pub chain_depth: u8,
}

impl ScalarParam {
    pub fn new(name: impl Into<String>, value: f32) -> Self {
        Self {
            name: name.into(),
            value,
            chain_depth: 0,
        }
    }

    pub fn at_depth(name: impl Into<String>, value: f32, chain_depth: u8) -> Self {
        Self {
            name: name.into(),
            value,
            chain_depth,
        }
    }
}

/// A single `FVectorParameterValue` (`FLinearColor`) entry along the material parent chain.
#[derive(Clone, Debug, PartialEq)]
pub struct VectorParam {
    pub name: String,
    pub value: [f32; 4],
    pub chain_depth: u8,
}

impl VectorParam {
    pub fn new(name: impl Into<String>, value: [f32; 4]) -> Self {
        Self {
            name: name.into(),
            value,
            chain_depth: 0,
        }
    }

    pub fn at_depth(name: impl Into<String>, value: [f32; 4], chain_depth: u8) -> Self {
        Self {
            name: name.into(),
            value,
            chain_depth,
        }
    }
}

/// A single UE5 `FDoubleVectorParameterValue` (`FVector4d`) entry along the material parent chain.
#[derive(Clone, Debug, PartialEq)]
pub struct DoubleVectorParam {
    pub name: String,
    pub value: [f64; 4],
    pub chain_depth: u8,
}

impl DoubleVectorParam {
    pub fn new(name: impl Into<String>, value: [f64; 4]) -> Self {
        Self {
            name: name.into(),
            value,
            chain_depth: 0,
        }
    }

    pub fn at_depth(name: impl Into<String>, value: [f64; 4], chain_depth: u8) -> Self {
        Self {
            name: name.into(),
            value,
            chain_depth,
        }
    }
}

/// A single texture binding from `TextureParameterValues` or `ReferencedDefaultTextures`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextureSlot {
    /// Parameter name (`FName`), or empty string when sourced from `ReferencedDefaultTextures`.
    pub param_name: String,
    /// Asset path or `UObject` name (e.g. `/Game/Mods/Crystal/T_Crystal_D.T_Crystal_D` or `T_Palm_N`).
    pub asset_path: String,
    /// Runtime texture key (e.g. `UTexture2D*` address or stable asset hash). `0` means synthetic/unassigned.
    pub texture_id: u64,
    pub pixel_format: TexturePixelFormat,
    pub compression: TextureCompression,
    /// `Some(true)` for sRGB color textures, `Some(false)` for linear data textures, `None` when unknown.
    pub srgb: Option<bool>,
    pub width: u32,
    pub height: u32,
    pub is_virtual_texture: bool,
    /// Per-layer formats when `is_virtual_texture == true` (`FVirtualTextureBuiltData::LayerTypes`).
    pub vt_layers: Vec<TexturePixelFormat>,
    /// `0` = leaf child `UMaterialInstance`, higher = ancestor, `u8::MAX` = untyped default ref.
    pub chain_depth: u8,
}

impl TextureSlot {
    pub fn new(
        param_name: impl Into<String>,
        asset_path: impl Into<String>,
        texture_id: u64,
        pixel_format: TexturePixelFormat,
        srgb: Option<bool>,
        width: u32,
        height: u32,
    ) -> Self {
        let compression = if pixel_format.is_bc5_normal() {
            TextureCompression::Normalmap
        } else if pixel_format.is_hdr() {
            TextureCompression::Hdr
        } else if srgb == Some(false) && pixel_format.is_single_channel() {
            TextureCompression::Grayscale
        } else {
            TextureCompression::Default
        };
        Self {
            param_name: param_name.into(),
            asset_path: asset_path.into(),
            texture_id,
            pixel_format,
            compression,
            srgb,
            width,
            height,
            is_virtual_texture: false,
            vt_layers: Vec::new(),
            chain_depth: 0,
        }
    }

    pub fn with_compression(mut self, compression: TextureCompression) -> Self {
        self.compression = compression;
        self
    }

    pub fn with_depth(mut self, chain_depth: u8) -> Self {
        self.chain_depth = chain_depth;
        self
    }

    pub fn with_virtual_texture(mut self, vt_layers: Vec<TexturePixelFormat>) -> Self {
        self.is_virtual_texture = true;
        self.vt_layers = vt_layers;
        self
    }
}

/// Complete pure-data snapshot of a UE5 `UMaterialInterface` / `UMaterialInstance` /
/// `FMaterialResource` hierarchy ready for universal black-box PBR translation.
#[derive(Clone, Debug, PartialEq)]
pub struct RawUeMaterialSnapshot {
    /// Optional runtime identity (`UMaterialInterface*` pointer or stable asset hash).
    pub material_id: u64,
    /// Leaf material name (e.g. `MI_Island_PalmFrond_01` or `MI_Mod_CrystalSpire`).
    pub material_name: String,
    /// Ordered child-to-root parent material names (`[ParentMI, ..., MasterMaterial]`).
    pub parent_chain: Vec<String>,
    pub blend_mode: UeBlendMode,
    pub shading_model: UeShadingModel,
    pub two_sided: bool,
    pub opacity_mask_clip: f32,
    /// Flat static switches (`chain_depth = 0`) for convenient construction.
    pub static_switches: BTreeMap<String, bool>,
    /// Full parent-chain static switch overrides (supports child shadowing & `override_enabled`).
    pub layered_static_switches: Vec<StaticSwitchEntry>,
    pub scalar_params: Vec<ScalarParam>,
    pub vector_params: Vec<VectorParam>,
    pub double_vector_params: Vec<DoubleVectorParam>,
    pub texture_slots: Vec<TextureSlot>,
}

impl Default for RawUeMaterialSnapshot {
    fn default() -> Self {
        Self {
            material_id: 0,
            material_name: String::new(),
            parent_chain: Vec::new(),
            blend_mode: UeBlendMode::Opaque,
            shading_model: UeShadingModel::DefaultLit,
            two_sided: false,
            opacity_mask_clip: 0.333,
            static_switches: BTreeMap::new(),
            layered_static_switches: Vec::new(),
            scalar_params: Vec::new(),
            vector_params: Vec::new(),
            double_vector_params: Vec::new(),
            texture_slots: Vec::new(),
        }
    }
}

impl RawUeMaterialSnapshot {
    pub fn new(material_name: impl Into<String>) -> Self {
        Self {
            material_name: material_name.into(),
            ..Self::default()
        }
    }

    pub fn with_id(mut self, material_id: u64) -> Self {
        self.material_id = material_id;
        self
    }

    pub fn with_parent_chain<I, S>(mut self, parents: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.parent_chain = parents.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_blend_mode(mut self, blend_mode: UeBlendMode) -> Self {
        self.blend_mode = blend_mode;
        self
    }

    pub fn with_shading_model(mut self, shading_model: UeShadingModel) -> Self {
        self.shading_model = shading_model;
        self
    }

    pub fn with_two_sided(mut self, two_sided: bool) -> Self {
        self.two_sided = two_sided;
        self
    }

    pub fn with_opacity_mask_clip(mut self, clip: f32) -> Self {
        self.opacity_mask_clip = clip;
        self
    }

    pub fn with_switch(mut self, name: impl Into<String>, value: bool) -> Self {
        self.static_switches.insert(name.into(), value);
        self
    }

    pub fn with_switch_at_depth(
        mut self,
        name: impl Into<String>,
        value: bool,
        chain_depth: u8,
    ) -> Self {
        self.layered_static_switches
            .push(StaticSwitchEntry::new(name, value, chain_depth));
        self
    }

    pub fn with_scalar(mut self, name: impl Into<String>, value: f32) -> Self {
        self.scalar_params.push(ScalarParam::new(name, value));
        self
    }

    pub fn with_scalar_at_depth(
        mut self,
        name: impl Into<String>,
        value: f32,
        chain_depth: u8,
    ) -> Self {
        self.scalar_params
            .push(ScalarParam::at_depth(name, value, chain_depth));
        self
    }

    pub fn with_vector(mut self, name: impl Into<String>, value: [f32; 4]) -> Self {
        self.vector_params.push(VectorParam::new(name, value));
        self
    }

    pub fn with_vector_at_depth(
        mut self,
        name: impl Into<String>,
        value: [f32; 4],
        chain_depth: u8,
    ) -> Self {
        self.vector_params
            .push(VectorParam::at_depth(name, value, chain_depth));
        self
    }

    pub fn with_double_vector(mut self, name: impl Into<String>, value: [f64; 4]) -> Self {
        self.double_vector_params
            .push(DoubleVectorParam::new(name, value));
        self
    }

    pub fn with_texture(mut self, slot: TextureSlot) -> Self {
        self.texture_slots.push(slot);
        self
    }
}

/// The 7 standardized bindless PBR texture channels supported by the universal material bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MaterialChannel {
    Albedo = 0,
    Normal = 1,
    Orm = 2,
    Emissive = 3,
    Subsurface = 4,
    DetailNormal = 5,
    AlphaMask = 6,
}

/// Resolved texture binding metadata for a single PBR channel before bindless index assignment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedChannelTexture {
    pub texture_id: u64,
    pub param_name: String,
    pub asset_path: String,
    pub pixel_format: TexturePixelFormat,
    pub srgb: Option<bool>,
    pub width: u32,
    pub height: u32,
    /// Non-zero when extracted from a secondary layer of a multi-layer Virtual Texture.
    pub vt_layer: u8,
    /// Multi-signal classification confidence score.
    pub score: i32,
}

/// Complete 7-channel texture routing result produced by the black-box classifier.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedTextureChannels {
    pub albedo: Option<ResolvedChannelTexture>,
    pub normal: Option<ResolvedChannelTexture>,
    pub orm: Option<ResolvedChannelTexture>,
    pub emissive: Option<ResolvedChannelTexture>,
    pub subsurface: Option<ResolvedChannelTexture>,
    pub detail_normal: Option<ResolvedChannelTexture>,
    pub alpha_mask: Option<ResolvedChannelTexture>,
}

impl ResolvedTextureChannels {
    pub fn get(&self, channel: MaterialChannel) -> Option<&ResolvedChannelTexture> {
        match channel {
            MaterialChannel::Albedo => self.albedo.as_ref(),
            MaterialChannel::Normal => self.normal.as_ref(),
            MaterialChannel::Orm => self.orm.as_ref(),
            MaterialChannel::Emissive => self.emissive.as_ref(),
            MaterialChannel::Subsurface => self.subsurface.as_ref(),
            MaterialChannel::DetailNormal => self.detail_normal.as_ref(),
            MaterialChannel::AlphaMask => self.alpha_mask.as_ref(),
        }
    }

    pub fn bound_count(&self) -> usize {
        [
            self.albedo.is_some(),
            self.normal.is_some(),
            self.orm.is_some(),
            self.emissive.is_some(),
            self.subsurface.is_some(),
            self.detail_normal.is_some(),
            self.alpha_mask.is_some(),
        ]
        .into_iter()
        .filter(|b| *b)
        .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ue_raw_blend_and_shading_decoders_match_track_a() {
        assert_eq!(UeBlendMode::from_ue_raw(0), UeBlendMode::Opaque);
        assert_eq!(UeBlendMode::from_ue_raw(1), UeBlendMode::Masked);
        assert_eq!(UeBlendMode::from_ue_raw(2), UeBlendMode::Translucent);
        assert_eq!(UeBlendMode::from_ue_raw(3), UeBlendMode::Additive);
        assert_eq!(UeBlendMode::from_ue_raw(4), UeBlendMode::Modulate);

        assert_eq!(UeShadingModel::from_ue_raw(0), UeShadingModel::Unlit);
        assert_eq!(UeShadingModel::from_ue_raw(1), UeShadingModel::DefaultLit);
        assert_eq!(UeShadingModel::from_ue_raw(2), UeShadingModel::Subsurface);
        assert_eq!(UeShadingModel::from_ue_raw(4), UeShadingModel::ClearCoat);
        assert_eq!(UeShadingModel::from_ue_raw(6), UeShadingModel::TwoSidedFoliage);
        assert_eq!(UeShadingModel::from_ue_raw(7), UeShadingModel::Hair);
        assert_eq!(UeShadingModel::from_ue_raw(9), UeShadingModel::Eye);
        assert_eq!(UeShadingModel::from_ue_raw(10), UeShadingModel::Water);
    }

    #[test]
    fn texture_compression_raw_decoders_match_ue5_enum() {
        assert!(TextureCompression::from_ue_raw(0).is_albedo_compatible());
        assert!(TextureCompression::from_ue_raw(1).is_normal());
        assert!(TextureCompression::from_ue_raw(2).is_masks());
        assert!(TextureCompression::from_ue_raw(11).is_albedo_compatible());
        assert!(!TextureCompression::from_ue_raw(1).is_albedo_compatible());
    }
}

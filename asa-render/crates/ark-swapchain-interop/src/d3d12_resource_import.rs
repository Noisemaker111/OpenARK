//! Generic zero-copy D3D12 -> Vulkan 1.3 GPU resource import descriptors, RAII handle &
//! generation tracking, Windows D3D12 shared-handle export helpers, and bidirectional
//! `ID3D12Fence` <-> `VkSemaphore` pass synchronization tokens.
//!
//! Designed so `ark-vk-pipeline` can execute real UE5 RDG graphics and compute passes directly
//! on live D3D12 textures (2D, 2D-array, 3D, mipmapped, HDR, depth, block-compressed BC1..BC7)
//! and GPU buffers (vertex, index, uniform/CBV, storage SRV/UAV, indirect) with zero VRAM
//! duplication and zero Win32 NT handle or Vulkan memory leaks.

use std::collections::BTreeMap;
use std::ops::{BitAnd, BitOr, BitOrAssign};

#[cfg(feature = "vulkan")]
use ash::vk;

use crate::d3d12_export::D3d12ExportSet;
#[cfg(feature = "vulkan")]
use crate::vk_import::VkImportedImageMeta;
use crate::{dxgi_format, AdapterLuid, InteropError, InteropFormat, InteropResult, OwnedWin32Handle, SharedHandleKind};

pub const MAX_TEXTURE_EXTENT_2D: u32 = 16_384;
pub const MAX_TEXTURE_DEPTH_OR_LAYERS: u32 = 2_048;
pub const MAX_SHARED_BUFFER_BYTES: u64 = 4u64 * 1024 * 1024 * 1024;

macro_rules! define_d3d12_formats {
    ($(
        $variant:ident => ($dxgi:path $(| $alias:path)*, $vk:path, $bpe:expr, $depth:expr, $stencil:expr, $bc:expr, $srgb:expr)
    ),* $(,)?) => {
        /// Supported `DXGI_FORMAT` values for generic D3D12 -> Vulkan 1.3 RDG texture import.
        #[repr(u32)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum D3d12ResourceFormat { $($variant = $dxgi,)* }

        impl D3d12ResourceFormat {
            #[inline]
            pub const fn from_dxgi(raw: u32) -> Option<Self> {
                match raw { $($dxgi $(| $alias)* => Some(Self::$variant),)* _ => None }
            }
            #[inline]
            pub const fn as_dxgi(self) -> u32 { self as u32 }
            #[cfg(feature = "vulkan")]
            #[inline]
            pub const fn as_vk(self) -> vk::Format { match self { $(Self::$variant => $vk,)* } }
            #[inline]
            pub const fn bytes_per_element(self) -> u32 { match self { $(Self::$variant => $bpe,)* } }
            #[inline]
            pub const fn is_depth(self) -> bool { match self { $(Self::$variant => $depth,)* } }
            #[inline]
            pub const fn has_stencil(self) -> bool { match self { $(Self::$variant => $stencil,)* } }
            #[inline]
            pub const fn is_block_compressed(self) -> bool { match self { $(Self::$variant => $bc,)* } }
            #[inline]
            pub const fn is_srgb(self) -> bool { match self { $(Self::$variant => $srgb,)* } }
        }
    };
}

define_d3d12_formats! {
    R32G32B32A32Float => (dxgi_format::R32G32B32A32_FLOAT | dxgi_format::R32G32B32A32_TYPELESS, vk::Format::R32G32B32A32_SFLOAT, 16, false, false, false, false),
    R32G32B32A32Uint  => (dxgi_format::R32G32B32A32_UINT, vk::Format::R32G32B32A32_UINT, 16, false, false, false, false),
    R16G16B16A16Float => (dxgi_format::R16G16B16A16_FLOAT | dxgi_format::R16G16B16A16_TYPELESS, vk::Format::R16G16B16A16_SFLOAT, 8, false, false, false, false),
    R16G16B16A16Unorm => (dxgi_format::R16G16B16A16_UNORM, vk::Format::R16G16B16A16_UNORM, 8, false, false, false, false),
    R32G32Float       => (dxgi_format::R32G32_FLOAT | dxgi_format::R32G32_TYPELESS, vk::Format::R32G32_SFLOAT, 8, false, false, false, false),
    R32G32Uint        => (dxgi_format::R32G32_UINT, vk::Format::R32G32_UINT, 8, false, false, false, false),
    R10G10B10A2Unorm  => (dxgi_format::R10G10B10A2_UNORM | dxgi_format::R10G10B10A2_TYPELESS, vk::Format::A2B10G10R10_UNORM_PACK32, 4, false, false, false, false),
    R10G10B10A2Uint   => (dxgi_format::R10G10B10A2_UINT, vk::Format::A2B10G10R10_UINT_PACK32, 4, false, false, false, false),
    R11G11B10Float    => (dxgi_format::R11G11B10_FLOAT, vk::Format::B10G11R11_UFLOAT_PACK32, 4, false, false, false, false),
    R9G9B9E5SharedExp => (dxgi_format::R9G9B9E5_SHAREDEXP, vk::Format::E5B9G9R9_UFLOAT_PACK32, 4, false, false, false, false),
    R8G8B8A8Unorm     => (dxgi_format::R8G8B8A8_UNORM | dxgi_format::R8G8B8A8_TYPELESS, vk::Format::R8G8B8A8_UNORM, 4, false, false, false, false),
    R8G8B8A8UnormSrgb => (dxgi_format::R8G8B8A8_UNORM_SRGB, vk::Format::R8G8B8A8_SRGB, 4, false, false, false, true),
    R8G8B8A8Snorm     => (dxgi_format::R8G8B8A8_SNORM, vk::Format::R8G8B8A8_SNORM, 4, false, false, false, false),
    R8G8B8A8Uint      => (dxgi_format::R8G8B8A8_UINT, vk::Format::R8G8B8A8_UINT, 4, false, false, false, false),
    B8G8R8A8Unorm     => (dxgi_format::B8G8R8A8_UNORM | dxgi_format::B8G8R8A8_TYPELESS, vk::Format::B8G8R8A8_UNORM, 4, false, false, false, false),
    B8G8R8A8UnormSrgb => (dxgi_format::B8G8R8A8_UNORM_SRGB, vk::Format::B8G8R8A8_SRGB, 4, false, false, false, true),
    R16G16Float       => (dxgi_format::R16G16_FLOAT | dxgi_format::R16G16_TYPELESS, vk::Format::R16G16_SFLOAT, 4, false, false, false, false),
    R16G16Unorm       => (dxgi_format::R16G16_UNORM, vk::Format::R16G16_UNORM, 4, false, false, false, false),
    R32Float          => (dxgi_format::R32_FLOAT | dxgi_format::R32_TYPELESS, vk::Format::R32_SFLOAT, 4, false, false, false, false),
    R32Uint           => (dxgi_format::R32_UINT, vk::Format::R32_UINT, 4, false, false, false, false),
    R32Sint           => (dxgi_format::R32_SINT, vk::Format::R32_SINT, 4, false, false, false, false),
    R8G8Unorm         => (dxgi_format::R8G8_UNORM | dxgi_format::R8G8_TYPELESS, vk::Format::R8G8_UNORM, 2, false, false, false, false),
    R16Float          => (dxgi_format::R16_FLOAT | dxgi_format::R16_TYPELESS, vk::Format::R16_SFLOAT, 2, false, false, false, false),
    R16Unorm          => (dxgi_format::R16_UNORM, vk::Format::R16_UNORM, 2, false, false, false, false),
    R16Uint           => (dxgi_format::R16_UINT, vk::Format::R16_UINT, 2, false, false, false, false),
    R8Unorm           => (dxgi_format::R8_UNORM | dxgi_format::R8_TYPELESS, vk::Format::R8_UNORM, 1, false, false, false, false),
    R8Uint            => (dxgi_format::R8_UINT, vk::Format::R8_UINT, 1, false, false, false, false),
    D32Float          => (dxgi_format::D32_FLOAT, vk::Format::D32_SFLOAT, 4, true, false, false, false),
    D32FloatS8X24Uint => (dxgi_format::D32_FLOAT_S8X24_UINT | dxgi_format::R32G8X24_TYPELESS, vk::Format::D32_SFLOAT_S8_UINT, 8, true, true, false, false),
    D24UnormS8Uint    => (dxgi_format::D24_UNORM_S8_UINT | dxgi_format::R24G8_TYPELESS, vk::Format::D24_UNORM_S8_UINT, 4, true, true, false, false),
    D16Unorm          => (dxgi_format::D16_UNORM, vk::Format::D16_UNORM, 2, true, false, false, false),
    Bc1Unorm          => (dxgi_format::BC1_UNORM | dxgi_format::BC1_TYPELESS, vk::Format::BC1_RGBA_UNORM_BLOCK, 8, false, false, true, false),
    Bc1UnormSrgb      => (dxgi_format::BC1_UNORM_SRGB, vk::Format::BC1_RGBA_SRGB_BLOCK, 8, false, false, true, true),
    Bc2Unorm          => (dxgi_format::BC2_UNORM | dxgi_format::BC2_TYPELESS, vk::Format::BC2_UNORM_BLOCK, 16, false, false, true, false),
    Bc2UnormSrgb      => (dxgi_format::BC2_UNORM_SRGB, vk::Format::BC2_SRGB_BLOCK, 16, false, false, true, true),
    Bc3Unorm          => (dxgi_format::BC3_UNORM | dxgi_format::BC3_TYPELESS, vk::Format::BC3_UNORM_BLOCK, 16, false, false, true, false),
    Bc3UnormSrgb      => (dxgi_format::BC3_UNORM_SRGB, vk::Format::BC3_SRGB_BLOCK, 16, false, false, true, true),
    Bc4Unorm          => (dxgi_format::BC4_UNORM | dxgi_format::BC4_TYPELESS, vk::Format::BC4_UNORM_BLOCK, 8, false, false, true, false),
    Bc4Snorm          => (dxgi_format::BC4_SNORM, vk::Format::BC4_SNORM_BLOCK, 8, false, false, true, false),
    Bc5Unorm          => (dxgi_format::BC5_UNORM | dxgi_format::BC5_TYPELESS, vk::Format::BC5_UNORM_BLOCK, 16, false, false, true, false),
    Bc5Snorm          => (dxgi_format::BC5_SNORM, vk::Format::BC5_SNORM_BLOCK, 16, false, false, true, false),
    Bc6hUf16          => (dxgi_format::BC6H_UF16 | dxgi_format::BC6H_TYPELESS, vk::Format::BC6H_UFLOAT_BLOCK, 16, false, false, true, false),
    Bc6hSf16          => (dxgi_format::BC6H_SF16, vk::Format::BC6H_SFLOAT_BLOCK, 16, false, false, true, false),
    Bc7Unorm          => (dxgi_format::BC7_UNORM | dxgi_format::BC7_TYPELESS, vk::Format::BC7_UNORM_BLOCK, 16, false, false, true, false),
    Bc7UnormSrgb      => (dxgi_format::BC7_UNORM_SRGB, vk::Format::BC7_SRGB_BLOCK, 16, false, false, true, true),
}

impl D3d12ResourceFormat {
    #[cfg(feature = "vulkan")]
    #[inline]
    pub const fn vk_aspect_mask(self) -> vk::ImageAspectFlags {
        if self.has_stencil() {
            vk::ImageAspectFlags::from_raw(
                vk::ImageAspectFlags::DEPTH.as_raw() | vk::ImageAspectFlags::STENCIL.as_raw(),
            )
        } else if self.is_depth() {
            vk::ImageAspectFlags::DEPTH
        } else {
            vk::ImageAspectFlags::COLOR
        }
    }
    #[cfg(feature = "vulkan")]
    #[inline]
    pub const fn vk_view_aspect_mask(self) -> vk::ImageAspectFlags {
        if self.is_depth() {
            vk::ImageAspectFlags::DEPTH
        } else {
            vk::ImageAspectFlags::COLOR
        }
    }
    #[inline]
    pub const fn block_extent(self) -> (u32, u32) {
        if self.is_block_compressed() {
            (4, 4)
        } else {
            (1, 1)
        }
    }
}

impl From<InteropFormat> for D3d12ResourceFormat {
    #[inline]
    fn from(fmt: InteropFormat) -> Self {
        match fmt {
            InteropFormat::R8G8B8A8Unorm => Self::R8G8B8A8Unorm,
            InteropFormat::R8G8B8A8UnormSrgb => Self::R8G8B8A8UnormSrgb,
            InteropFormat::B8G8R8A8Unorm => Self::B8G8R8A8Unorm,
            InteropFormat::B8G8R8A8UnormSrgb => Self::B8G8R8A8UnormSrgb,
            InteropFormat::R10G10B10A2Unorm => Self::R10G10B10A2Unorm,
            InteropFormat::R16G16B16A16Float => Self::R16G16B16A16Float,
        }
    }
}

/// Maps a raw `DXGI_FORMAT` integer directly to its Vulkan `vk::Format` (fails closed if unknown).
#[cfg(feature = "vulkan")]
#[inline]
pub fn dxgi_format_to_vk(dxgi: u32) -> InteropResult<vk::Format> {
    D3d12ResourceFormat::from_dxgi(dxgi)
        .map(D3d12ResourceFormat::as_vk)
        .ok_or(InteropError::UnsupportedFormat(dxgi))
}

macro_rules! impl_bitflags_ops {
    ($ty:ident) => {
        impl $ty {
            pub const EMPTY: Self = Self(0);
            #[inline]
            pub const fn contains(self, other: Self) -> bool {
                (self.0 & other.0) == other.0
            }
            #[inline]
            pub const fn is_empty(self) -> bool {
                self.0 == 0
            }
        }
        impl BitOr for $ty {
            type Output = Self;
            #[inline]
            fn bitor(self, rhs: Self) -> Self {
                Self(self.0 | rhs.0)
            }
        }
        impl BitOrAssign for $ty {
            #[inline]
            fn bitor_assign(&mut self, rhs: Self) {
                self.0 |= rhs.0;
            }
        }
        impl BitAnd for $ty {
            type Output = Self;
            #[inline]
            fn bitand(self, rhs: Self) -> Self {
                Self(self.0 & rhs.0)
            }
        }
    };
}

/// Dimensionality of a shared D3D12 texture imported into Vulkan.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureDimension {
    Tex2D = 1,
    Tex2DArray = 2,
    Tex3D = 3,
}

impl TextureDimension {
    #[cfg(feature = "vulkan")]
    #[inline]
    pub const fn as_vk_image_type(self) -> vk::ImageType {
        match self {
            Self::Tex2D | Self::Tex2DArray => vk::ImageType::TYPE_2D,
            Self::Tex3D => vk::ImageType::TYPE_3D,
        }
    }
    #[cfg(feature = "vulkan")]
    #[inline]
    pub const fn as_vk_view_type(self) -> vk::ImageViewType {
        match self {
            Self::Tex2D => vk::ImageViewType::TYPE_2D,
            Self::Tex2DArray => vk::ImageViewType::TYPE_2D_ARRAY,
            Self::Tex3D => vk::ImageViewType::TYPE_3D,
        }
    }
}

/// Requested Vulkan usage intents for a shared D3D12 texture.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextureUsageFlags(pub u32);
impl_bitflags_ops!(TextureUsageFlags);

impl TextureUsageFlags {
    pub const SAMPLED: Self = Self(1 << 0);
    pub const STORAGE: Self = Self(1 << 1);
    pub const COLOR_ATTACHMENT: Self = Self(1 << 2);
    pub const DEPTH_STENCIL_ATTACHMENT: Self = Self(1 << 3);
    pub const TRANSFER_SRC: Self = Self(1 << 4);
    pub const TRANSFER_DST: Self = Self(1 << 5);

    #[inline]
    pub const fn default_for_format(format: D3d12ResourceFormat) -> Self {
        let base = Self::SAMPLED.0 | Self::TRANSFER_SRC.0 | Self::TRANSFER_DST.0;
        if format.is_depth() {
            Self(base | Self::DEPTH_STENCIL_ATTACHMENT.0)
        } else if format.is_block_compressed() {
            Self(base)
        } else if format.is_srgb() {
            Self(base | Self::COLOR_ATTACHMENT.0)
        } else {
            Self(base | Self::COLOR_ATTACHMENT.0 | Self::STORAGE.0)
        }
    }

    #[cfg(feature = "vulkan")]
    pub const fn to_vk_image_usage(self, format: D3d12ResourceFormat) -> vk::ImageUsageFlags {
        let mut raw = 0u32;
        if self.contains(Self::SAMPLED) {
            raw |= vk::ImageUsageFlags::SAMPLED.as_raw();
        }
        if self.contains(Self::TRANSFER_SRC) {
            raw |= vk::ImageUsageFlags::TRANSFER_SRC.as_raw();
        }
        if self.contains(Self::TRANSFER_DST) {
            raw |= vk::ImageUsageFlags::TRANSFER_DST.as_raw();
        }
        if format.is_depth() {
            if self.contains(Self::DEPTH_STENCIL_ATTACHMENT) {
                raw |= vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT.as_raw();
            }
        } else if !format.is_block_compressed() {
            if self.contains(Self::COLOR_ATTACHMENT) {
                raw |= vk::ImageUsageFlags::COLOR_ATTACHMENT.as_raw();
            }
            if self.contains(Self::STORAGE) && !format.is_srgb() {
                raw |= vk::ImageUsageFlags::STORAGE.as_raw();
            }
        }
        vk::ImageUsageFlags::from_raw(raw)
    }
}

#[inline]
pub const fn max_mip_levels(width: u32, height: u32, depth: u32) -> u32 {
    let max_wh = if width > height { width } else { height };
    let max_dim = if max_wh > depth { max_wh } else { depth };
    if max_dim == 0 {
        0
    } else {
        u32::BITS - max_dim.leading_zeros()
    }
}

/// Descriptor for a shared D3D12 texture (2D, 2D-array, or 3D, with optional mip chain).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SharedD3d12TextureDesc {
    pub dimension: TextureDimension,
    pub width: u32,
    pub height: u32,
    pub depth_or_array_layers: u32,
    pub mip_levels: u32,
    pub sample_count: u32,
    pub format: D3d12ResourceFormat,
    pub usage: TextureUsageFlags,
    pub handle_kind: SharedHandleKind,
}

impl SharedD3d12TextureDesc {
    const fn base(
        dimension: TextureDimension,
        width: u32,
        height: u32,
        depth_or_array_layers: u32,
        mip_levels: u32,
        format: D3d12ResourceFormat,
    ) -> Self {
        Self {
            dimension,
            width,
            height,
            depth_or_array_layers,
            mip_levels,
            sample_count: 1,
            format,
            usage: TextureUsageFlags::default_for_format(format),
            handle_kind: SharedHandleKind::D3d12Resource,
        }
    }
    pub const fn new_2d(w: u32, h: u32, mips: u32, fmt: D3d12ResourceFormat) -> Self {
        Self::base(TextureDimension::Tex2D, w, h, 1, mips, fmt)
    }
    pub const fn new_2d_array(w: u32, h: u32, layers: u32, mips: u32, fmt: D3d12ResourceFormat) -> Self {
        Self::base(TextureDimension::Tex2DArray, w, h, layers, mips, fmt)
    }
    pub const fn new_3d(w: u32, h: u32, depth: u32, mips: u32, fmt: D3d12ResourceFormat) -> Self {
        Self::base(TextureDimension::Tex3D, w, h, depth, mips, fmt)
    }

    #[cfg(feature = "vulkan")]
    pub const fn from_interop_image_meta(meta: VkImportedImageMeta) -> Self {
        let fmt = match meta.format {
            InteropFormat::R8G8B8A8Unorm => D3d12ResourceFormat::R8G8B8A8Unorm,
            InteropFormat::R8G8B8A8UnormSrgb => D3d12ResourceFormat::R8G8B8A8UnormSrgb,
            InteropFormat::B8G8R8A8Unorm => D3d12ResourceFormat::B8G8R8A8Unorm,
            InteropFormat::B8G8R8A8UnormSrgb => D3d12ResourceFormat::B8G8R8A8UnormSrgb,
            InteropFormat::R10G10B10A2Unorm => D3d12ResourceFormat::R10G10B10A2Unorm,
            InteropFormat::R16G16B16A16Float => D3d12ResourceFormat::R16G16B16A16Float,
        };
        let mut d = Self::new_2d(meta.width, meta.height, 1, fmt);
        d.usage = TextureUsageFlags(
            TextureUsageFlags::TRANSFER_SRC.0
                | TextureUsageFlags::TRANSFER_DST.0
                | TextureUsageFlags::SAMPLED.0
                | TextureUsageFlags::COLOR_ATTACHMENT.0,
        );
        d.handle_kind = meta.handle_kind;
        d
    }

    #[inline]
    pub const fn with_usage(mut self, usage: TextureUsageFlags) -> Self {
        self.usage = usage;
        self
    }
    #[inline]
    pub const fn with_sample_count(mut self, sample_count: u32) -> Self {
        self.sample_count = sample_count;
        self
    }

    pub fn validate(&self) -> InteropResult<()> {
        if self.width == 0
            || self.height == 0
            || self.width > MAX_TEXTURE_EXTENT_2D
            || self.height > MAX_TEXTURE_EXTENT_2D
        {
            return Err(InteropError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        }
        match self.dimension {
            TextureDimension::Tex2D if self.depth_or_array_layers != 1 => {
                return Err(InteropError::InvalidResourceDesc(
                    "Tex2D depth_or_array_layers must be 1",
                ));
            }
            TextureDimension::Tex2DArray
                if self.depth_or_array_layers == 0 || self.depth_or_array_layers > MAX_TEXTURE_DEPTH_OR_LAYERS =>
            {
                return Err(InteropError::InvalidResourceDesc(
                    "Tex2DArray layers must be in 1..=2048",
                ));
            }
            TextureDimension::Tex3D
                if self.depth_or_array_layers == 0
                    || self.depth_or_array_layers > MAX_TEXTURE_DEPTH_OR_LAYERS
                    || self.width > MAX_TEXTURE_DEPTH_OR_LAYERS
                    || self.height > MAX_TEXTURE_DEPTH_OR_LAYERS =>
            {
                return Err(InteropError::InvalidResourceDesc("Tex3D extents must be in 1..=2048"));
            }
            _ => {}
        }
        let d_mips = if self.dimension == TextureDimension::Tex3D {
            self.depth_or_array_layers
        } else {
            1
        };
        if self.mip_levels == 0 || self.mip_levels > max_mip_levels(self.width, self.height, d_mips) {
            return Err(InteropError::InvalidResourceDesc("mip_levels out of bounds"));
        }
        #[cfg(feature = "vulkan")]
        let _ = self.vk_sample_count()?;
        #[cfg(not(feature = "vulkan"))]
        if !matches!(self.sample_count, 1 | 2 | 4 | 8) {
            return Err(InteropError::InvalidResourceDesc("sample_count must be 1, 2, 4, or 8"));
        }
        if self.sample_count > 1
            && (self.dimension == TextureDimension::Tex3D || self.mip_levels > 1 || self.format.is_block_compressed())
        {
            return Err(InteropError::InvalidResourceDesc(
                "MSAA requires non-3D, non-BC, single-mip texture",
            ));
        }
        #[cfg(feature = "vulkan")]
        let handle_ok = self.handle_kind.as_vk_memory_handle_type().is_some();
        #[cfg(not(feature = "vulkan"))]
        let handle_ok = !matches!(self.handle_kind, SharedHandleKind::D3d12Fence);
        if !handle_ok {
            return Err(InteropError::InvalidResourceDesc(
                "texture requires memory-backed Win32 handle kind",
            ));
        }
        if self.format.is_depth() && self.usage.contains(TextureUsageFlags::COLOR_ATTACHMENT) {
            return Err(InteropError::InvalidResourceDesc(
                "depth format cannot use COLOR_ATTACHMENT",
            ));
        }
        if !self.format.is_depth() && self.usage.contains(TextureUsageFlags::DEPTH_STENCIL_ATTACHMENT) {
            return Err(InteropError::InvalidResourceDesc(
                "color/BC format cannot use DEPTH_STENCIL_ATTACHMENT",
            ));
        }
        if self.format.is_block_compressed()
            && (self.usage.contains(TextureUsageFlags::COLOR_ATTACHMENT)
                || self.usage.contains(TextureUsageFlags::STORAGE))
        {
            return Err(InteropError::InvalidResourceDesc(
                "BC format cannot use COLOR_ATTACHMENT or STORAGE",
            ));
        }
        #[cfg(feature = "vulkan")]
        let usage_empty = self.vk_image_usage().is_empty();
        #[cfg(not(feature = "vulkan"))]
        let usage_empty = !(self.usage.contains(TextureUsageFlags::SAMPLED)
            || self.usage.contains(TextureUsageFlags::TRANSFER_SRC)
            || self.usage.contains(TextureUsageFlags::TRANSFER_DST)
            || (self.format.is_depth() && self.usage.contains(TextureUsageFlags::DEPTH_STENCIL_ATTACHMENT))
            || (!self.format.is_depth()
                && !self.format.is_block_compressed()
                && (self.usage.contains(TextureUsageFlags::COLOR_ATTACHMENT)
                    || (self.usage.contains(TextureUsageFlags::STORAGE) && !self.format.is_srgb()))));
        if usage_empty {
            return Err(InteropError::InvalidResourceDesc(
                "texture must enable at least one Vulkan usage flag",
            ));
        }
        Ok(())
    }

    #[cfg(feature = "vulkan")]
    #[inline]
    pub const fn vk_extent(&self) -> vk::Extent3D {
        vk::Extent3D {
            width: self.width,
            height: self.height,
            depth: if matches!(self.dimension, TextureDimension::Tex3D) {
                self.depth_or_array_layers
            } else {
                1
            },
        }
    }
    #[inline]
    pub const fn vk_array_layers(&self) -> u32 {
        if matches!(self.dimension, TextureDimension::Tex2DArray) {
            self.depth_or_array_layers
        } else {
            1
        }
    }
    #[cfg(feature = "vulkan")]
    #[inline]
    pub const fn vk_image_usage(&self) -> vk::ImageUsageFlags {
        self.usage.to_vk_image_usage(self.format)
    }
    #[cfg(feature = "vulkan")]
    #[inline]
    pub const fn vk_sample_count(&self) -> InteropResult<vk::SampleCountFlags> {
        match self.sample_count {
            1 => Ok(vk::SampleCountFlags::TYPE_1),
            2 => Ok(vk::SampleCountFlags::TYPE_2),
            4 => Ok(vk::SampleCountFlags::TYPE_4),
            8 => Ok(vk::SampleCountFlags::TYPE_8),
            _ => Err(InteropError::InvalidResourceDesc("sample_count must be 1, 2, 4, or 8")),
        }
    }

    pub fn estimated_byte_size(&self) -> u64 {
        let (bw, bh) = self.format.block_extent();
        let bpe = u64::from(self.format.bytes_per_element());
        let layers = u64::from(self.vk_array_layers());
        let samples = u64::from(self.sample_count.max(1));
        (0..self.mip_levels).fold(0u64, |acc, mip| {
            let mw = (self.width >> mip).max(1);
            let mh = (self.height >> mip).max(1);
            let md = if self.dimension == TextureDimension::Tex3D {
                (self.depth_or_array_layers >> mip).max(1)
            } else {
                1
            };
            acc.saturating_add(
                u64::from(mw.div_ceil(bw))
                    .saturating_mul(u64::from(mh.div_ceil(bh)))
                    .saturating_mul(u64::from(md))
                    .saturating_mul(layers)
                    .saturating_mul(samples)
                    .saturating_mul(bpe),
            )
        })
    }
}

/// Requested Vulkan usage intents for a shared D3D12 GPU buffer.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BufferUsageFlags(pub u32);
impl_bitflags_ops!(BufferUsageFlags);

impl BufferUsageFlags {
    pub const VERTEX: Self = Self(1 << 0);
    pub const INDEX: Self = Self(1 << 1);
    pub const UNIFORM: Self = Self(1 << 2);
    pub const STORAGE: Self = Self(1 << 3);
    pub const INDIRECT: Self = Self(1 << 4);
    pub const TRANSFER_SRC: Self = Self(1 << 5);
    pub const TRANSFER_DST: Self = Self(1 << 6);
    pub const SHADER_DEVICE_ADDRESS: Self = Self(1 << 7);
    pub const ALL_GPU_PASS: Self = Self(
        Self::VERTEX.0
            | Self::INDEX.0
            | Self::UNIFORM.0
            | Self::STORAGE.0
            | Self::INDIRECT.0
            | Self::TRANSFER_SRC.0
            | Self::TRANSFER_DST.0,
    );

    #[cfg(feature = "vulkan")]
    pub const fn to_vk_buffer_usage(self) -> vk::BufferUsageFlags {
        let mut raw = 0u32;
        if self.contains(Self::VERTEX) {
            raw |= vk::BufferUsageFlags::VERTEX_BUFFER.as_raw();
        }
        if self.contains(Self::INDEX) {
            raw |= vk::BufferUsageFlags::INDEX_BUFFER.as_raw();
        }
        if self.contains(Self::UNIFORM) {
            raw |= vk::BufferUsageFlags::UNIFORM_BUFFER.as_raw();
        }
        if self.contains(Self::STORAGE) {
            raw |= vk::BufferUsageFlags::STORAGE_BUFFER.as_raw();
        }
        if self.contains(Self::INDIRECT) {
            raw |= vk::BufferUsageFlags::INDIRECT_BUFFER.as_raw();
        }
        if self.contains(Self::TRANSFER_SRC) {
            raw |= vk::BufferUsageFlags::TRANSFER_SRC.as_raw();
        }
        if self.contains(Self::TRANSFER_DST) {
            raw |= vk::BufferUsageFlags::TRANSFER_DST.as_raw();
        }
        if self.contains(Self::SHADER_DEVICE_ADDRESS) {
            raw |= vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS.as_raw();
        }
        vk::BufferUsageFlags::from_raw(raw)
    }
}

/// Descriptor for a shared D3D12 GPU buffer (vertex, index, uniform/CBV, storage SRV/UAV, indirect).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SharedD3d12BufferDesc {
    pub size_bytes: u64,
    pub stride_bytes: u32,
    pub usage: BufferUsageFlags,
    pub handle_kind: SharedHandleKind,
}

impl SharedD3d12BufferDesc {
    const XFER_RW: u32 = BufferUsageFlags::TRANSFER_SRC.0 | BufferUsageFlags::TRANSFER_DST.0;
    #[inline]
    pub const fn new(size_bytes: u64, stride_bytes: u32, usage: BufferUsageFlags) -> Self {
        Self {
            size_bytes,
            stride_bytes,
            usage,
            handle_kind: SharedHandleKind::D3d12Resource,
        }
    }
    #[inline]
    pub const fn vertex(size_bytes: u64, stride_bytes: u32) -> Self {
        Self::new(
            size_bytes,
            stride_bytes,
            BufferUsageFlags(BufferUsageFlags::VERTEX.0 | BufferUsageFlags::STORAGE.0 | Self::XFER_RW),
        )
    }
    #[inline]
    pub const fn index(size_bytes: u64, stride_bytes: u32) -> Self {
        Self::new(
            size_bytes,
            stride_bytes,
            BufferUsageFlags(BufferUsageFlags::INDEX.0 | BufferUsageFlags::STORAGE.0 | Self::XFER_RW),
        )
    }
    #[inline]
    pub const fn uniform(size_bytes: u64) -> Self {
        Self::new(
            size_bytes,
            0,
            BufferUsageFlags(BufferUsageFlags::UNIFORM.0 | Self::XFER_RW),
        )
    }
    #[inline]
    pub const fn storage(size_bytes: u64, stride_bytes: u32) -> Self {
        Self::new(
            size_bytes,
            stride_bytes,
            BufferUsageFlags(BufferUsageFlags::STORAGE.0 | Self::XFER_RW),
        )
    }
    #[inline]
    pub const fn indirect(size_bytes: u64, stride_bytes: u32) -> Self {
        Self::new(
            size_bytes,
            stride_bytes,
            BufferUsageFlags(BufferUsageFlags::INDIRECT.0 | BufferUsageFlags::STORAGE.0 | Self::XFER_RW),
        )
    }
    #[inline]
    pub const fn with_device_address(mut self) -> Self {
        self.usage.0 |= BufferUsageFlags::SHADER_DEVICE_ADDRESS.0;
        self
    }
    #[cfg(feature = "vulkan")]
    #[inline]
    pub const fn vk_buffer_usage(&self) -> vk::BufferUsageFlags {
        self.usage.to_vk_buffer_usage()
    }

    pub fn validate(&self) -> InteropResult<()> {
        if self.size_bytes == 0 || self.size_bytes > MAX_SHARED_BUFFER_BYTES {
            return Err(InteropError::InvalidResourceDesc(
                "buffer size_bytes must be in 1..=4GiB",
            ));
        }
        if self.stride_bytes > 0 && u64::from(self.stride_bytes) > self.size_bytes {
            return Err(InteropError::InvalidResourceDesc(
                "buffer stride_bytes exceeds size_bytes",
            ));
        }
        if self.usage.is_empty() {
            return Err(InteropError::InvalidResourceDesc(
                "buffer must specify at least one usage flag",
            ));
        }
        if self.handle_kind != SharedHandleKind::D3d12Resource {
            return Err(InteropError::InvalidResourceDesc(
                "shared buffers require SharedHandleKind::D3d12Resource",
            ));
        }
        Ok(())
    }
}

/// Discriminated typed descriptor for any generic shared D3D12 GPU resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImportedResourceKind {
    Texture(SharedD3d12TextureDesc),
    Buffer(SharedD3d12BufferDesc),
}

impl ImportedResourceKind {
    pub fn validate(&self) -> InteropResult<()> {
        match self {
            Self::Texture(t) => t.validate(),
            Self::Buffer(b) => b.validate(),
        }
    }
    #[inline]
    pub const fn is_texture(&self) -> bool {
        matches!(self, Self::Texture(_))
    }
    #[inline]
    pub const fn is_buffer(&self) -> bool {
        matches!(self, Self::Buffer(_))
    }
    #[inline]
    pub const fn handle_kind(&self) -> SharedHandleKind {
        match self {
            Self::Texture(t) => t.handle_kind,
            Self::Buffer(b) => b.handle_kind,
        }
    }
    pub fn estimated_byte_size(&self) -> u64 {
        match self {
            Self::Texture(t) => t.estimated_byte_size(),
            Self::Buffer(b) => b.size_bytes,
        }
    }
}

/// RAII owner of a D3D12 shared resource NT handle paired with its descriptor, LUID, ID, and generation.
#[derive(Debug)]
pub struct SharedD3d12ResourceHandle {
    pub resource_id: u64,
    pub generation: u64,
    pub adapter_luid: AdapterLuid,
    pub kind: ImportedResourceKind,
    pub handle: OwnedWin32Handle,
    pub debug_name: Option<String>,
}

impl SharedD3d12ResourceHandle {
    pub fn new(
        resource_id: u64,
        generation: u64,
        adapter_luid: AdapterLuid,
        kind: ImportedResourceKind,
        handle: OwnedWin32Handle,
        debug_name: Option<String>,
    ) -> InteropResult<Self> {
        if adapter_luid.is_zero() {
            return Err(InteropError::ZeroLuid);
        }
        if resource_id == 0 {
            return Err(InteropError::InvalidResourceDesc("resource_id must be non-zero"));
        }
        kind.validate()?;
        if handle.kind() != kind.handle_kind() {
            return Err(InteropError::InvalidResourceDesc("OwnedWin32Handle kind mismatch"));
        }
        Ok(Self {
            resource_id,
            generation,
            adapter_luid,
            kind,
            handle,
            debug_name,
        })
    }

    pub fn new_mock(
        resource_id: u64,
        generation: u64,
        adapter_luid: AdapterLuid,
        kind: ImportedResourceKind,
        mock_handle_raw: isize,
        debug_name: Option<String>,
    ) -> InteropResult<Self> {
        let handle = OwnedWin32Handle::new_mock(mock_handle_raw, kind.handle_kind())?;
        Self::new(resource_id, generation, adapter_luid, kind, handle, debug_name)
    }
}

/// Live entry inside [`ImportedResourceTable`]. Drops `payload` before `shared` (`OwnedWin32Handle`).
#[derive(Debug)]
pub struct ImportedResourceEntry<V = ()> {
    pub payload: V,
    pub shared: SharedD3d12ResourceHandle,
    pub generation: u64,
    pub last_used_frame: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResourceTableStats {
    pub active_entries: usize,
    pub active_textures: usize,
    pub active_buffers: usize,
    pub total_imports: u64,
    pub total_replacements: u64,
    pub total_evictions: u64,
    pub luid_rejections: u64,
    pub next_generation: u64,
}

/// Generation-tracked, LUID-verified zero-copy resource table with deterministic leak-free eviction.
#[derive(Debug)]
pub struct ImportedResourceTable<V = ()> {
    expected_luid: AdapterLuid,
    next_generation: u64,
    entries: BTreeMap<u64, ImportedResourceEntry<V>>,
    total_imports: u64,
    total_replacements: u64,
    total_evictions: u64,
    luid_rejections: u64,
}

impl<V> ImportedResourceTable<V> {
    pub fn new(expected_luid: AdapterLuid) -> InteropResult<Self> {
        if expected_luid.is_zero() {
            return Err(InteropError::ZeroLuid);
        }
        Ok(Self {
            expected_luid,
            next_generation: 1,
            entries: BTreeMap::new(),
            total_imports: 0,
            total_replacements: 0,
            total_evictions: 0,
            luid_rejections: 0,
        })
    }

    #[inline]
    pub const fn expected_luid(&self) -> AdapterLuid {
        self.expected_luid
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn stats(&self) -> ResourceTableStats {
        let active_textures = self.entries.values().filter(|e| e.shared.kind.is_texture()).count();
        ResourceTableStats {
            active_entries: self.entries.len(),
            active_textures,
            active_buffers: self.entries.len() - active_textures,
            total_imports: self.total_imports,
            total_replacements: self.total_replacements,
            total_evictions: self.total_evictions,
            luid_rejections: self.luid_rejections,
            next_generation: self.next_generation,
        }
    }

    /// Inserts or replaces a resource under `resource_id`, bumping generation. Fails closed on LUID mismatch.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_or_replace(
        &mut self,
        resource_id: u64,
        adapter_luid: AdapterLuid,
        kind: ImportedResourceKind,
        handle: OwnedWin32Handle,
        payload: V,
        frame_index: u64,
        debug_name: Option<String>,
    ) -> InteropResult<(u64, Option<ImportedResourceEntry<V>>)> {
        if let Err(err) = D3d12ExportSet::verify_luid(self.expected_luid, adapter_luid) {
            self.luid_rejections += 1;
            drop(handle);
            drop(payload);
            return Err(err);
        }
        let generation = self.next_generation;
        let shared = SharedD3d12ResourceHandle::new(resource_id, generation, adapter_luid, kind, handle, debug_name)?;
        self.next_generation = self.next_generation.saturating_add(1);
        self.total_imports += 1;
        let replaced = self.entries.insert(
            resource_id,
            ImportedResourceEntry {
                payload,
                shared,
                generation,
                last_used_frame: frame_index,
            },
        );
        if replaced.is_some() {
            self.total_replacements += 1;
        }
        Ok((generation, replaced))
    }

    #[inline]
    pub fn get(&self, resource_id: u64) -> Option<&ImportedResourceEntry<V>> {
        self.entries.get(&resource_id)
    }

    pub fn get_checked(&self, resource_id: u64, expected_generation: u64) -> InteropResult<&ImportedResourceEntry<V>> {
        match self.entries.get(&resource_id) {
            Some(entry) if entry.generation == expected_generation => Ok(entry),
            Some(entry) => Err(InteropError::GenerationStale {
                resource_id,
                expected: expected_generation,
                actual: entry.generation,
            }),
            None => Err(InteropError::GenerationStale {
                resource_id,
                expected: expected_generation,
                actual: 0,
            }),
        }
    }

    pub fn touch(&mut self, resource_id: u64, frame_index: u64) -> Option<u64> {
        let entry = self.entries.get_mut(&resource_id)?;
        entry.last_used_frame = entry.last_used_frame.max(frame_index);
        Some(entry.generation)
    }

    pub fn invalidate(&mut self, resource_id: u64) -> Option<ImportedResourceEntry<V>> {
        let removed = self.entries.remove(&resource_id);
        if removed.is_some() {
            self.total_evictions += 1;
        }
        removed
    }

    pub fn evict_stale(&mut self, current_frame: u64, max_idle_frames: u64) -> Vec<ImportedResourceEntry<V>> {
        let stale_ids: Vec<u64> = self
            .entries
            .iter()
            .filter_map(|(&id, e)| (current_frame.saturating_sub(e.last_used_frame) > max_idle_frames).then_some(id))
            .collect();
        stale_ids.into_iter().filter_map(|id| self.invalidate(id)).collect()
    }

    pub fn drain_all(&mut self) -> Vec<ImportedResourceEntry<V>> {
        let keys: Vec<u64> = self.entries.keys().copied().collect();
        keys.into_iter().filter_map(|id| self.invalidate(id)).collect()
    }

    pub fn clear_with<F: FnMut(ImportedResourceEntry<V>)>(&mut self, mut on_evict: F) {
        for entry in self.drain_all() {
            on_evict(entry);
        }
    }
}

/// Stage-mask type carried by [`PassSyncToken`]: `vk::PipelineStageFlags` with the
/// `vulkan` feature, raw `VkPipelineStageFlags` bits without it (so D3D12-only
/// consumers can build and test sync tokens without compiling `ash`).
#[cfg(feature = "vulkan")]
pub type PipelineStageMask = vk::PipelineStageFlags;
#[cfg(not(feature = "vulkan"))]
pub type PipelineStageMask = u32;

/// Direction of cross-API GPU execution for a [`PassSyncToken`].
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PassSyncDirection {
    D3d12ToVulkan = 1,
    VulkanToD3d12 = 2,
}

/// Bidirectional `ID3D12Fence` <-> `VkSemaphore` timeline synchronization token for one RDG pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PassSyncToken {
    pub frame_index: u64,
    pub pass_id: u64,
    pub adapter_luid: AdapterLuid,
    pub acquire_value: u64,
    pub signal_value: u64,
    pub wait_stage_mask: PipelineStageMask,
    pub direction: PassSyncDirection,
}

impl PassSyncToken {
    pub fn new(
        frame_index: u64,
        pass_id: u64,
        adapter_luid: AdapterLuid,
        acquire_value: u64,
        signal_value: u64,
        wait_stage_mask: PipelineStageMask,
        direction: PassSyncDirection,
    ) -> InteropResult<Self> {
        let tok = Self {
            frame_index,
            pass_id,
            adapter_luid,
            acquire_value,
            signal_value,
            wait_stage_mask,
            direction,
        };
        tok.validate()?;
        Ok(tok)
    }

    pub fn validate(&self) -> InteropResult<()> {
        if self.adapter_luid.is_zero() {
            return Err(InteropError::ZeroLuid);
        }
        if self.acquire_value == 0 {
            return Err(InteropError::NonMonotonicTimeline {
                previous: 0,
                attempted: 0,
            });
        }
        if self.signal_value <= self.acquire_value {
            return Err(InteropError::NonMonotonicTimeline {
                previous: self.acquire_value,
                attempted: self.signal_value,
            });
        }
        #[cfg(feature = "vulkan")]
        let mask_empty = self.wait_stage_mask.is_empty();
        #[cfg(not(feature = "vulkan"))]
        let mask_empty = self.wait_stage_mask == 0;
        if mask_empty {
            return Err(InteropError::InvalidResourceDesc(
                "PassSyncToken wait_stage_mask must be non-empty",
            ));
        }
        Ok(())
    }

    pub fn follows(&self, previous: &Self) -> InteropResult<()> {
        self.validate()?;
        previous.validate()?;
        D3d12ExportSet::verify_luid(previous.adapter_luid, self.adapter_luid)?;
        if self.acquire_value < previous.signal_value {
            return Err(InteropError::NonMonotonicTimeline {
                previous: previous.signal_value,
                attempted: self.acquire_value,
            });
        }
        Ok(())
    }
}

/// Monotonic bidirectional timeline coordinator pairing a shared `ID3D12Fence` with `VkSemaphore`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PassTimelineClock {
    adapter_luid: AdapterLuid,
    last_issued_value: u64,
    completed_d3d12_value: u64,
    completed_vulkan_value: u64,
}

impl PassTimelineClock {
    pub fn new(adapter_luid: AdapterLuid, initial_value: u64) -> InteropResult<Self> {
        if adapter_luid.is_zero() {
            return Err(InteropError::ZeroLuid);
        }
        Ok(Self {
            adapter_luid,
            last_issued_value: initial_value,
            completed_d3d12_value: initial_value,
            completed_vulkan_value: initial_value,
        })
    }

    #[inline]
    pub const fn adapter_luid(&self) -> AdapterLuid {
        self.adapter_luid
    }
    #[inline]
    pub const fn last_issued_value(&self) -> u64 {
        self.last_issued_value
    }
    #[inline]
    pub const fn completed_d3d12_value(&self) -> u64 {
        self.completed_d3d12_value
    }
    #[inline]
    pub const fn completed_vulkan_value(&self) -> u64 {
        self.completed_vulkan_value
    }

    pub fn issue_pass_token(
        &mut self,
        frame_index: u64,
        pass_id: u64,
        wait_stage_mask: PipelineStageMask,
        direction: PassSyncDirection,
    ) -> InteropResult<PassSyncToken> {
        let acquire_value = self
            .last_issued_value
            .checked_add(1)
            .ok_or(InteropError::NonMonotonicTimeline {
                previous: self.last_issued_value,
                attempted: u64::MAX,
            })?;
        let signal_value = acquire_value.checked_add(1).ok_or(InteropError::NonMonotonicTimeline {
            previous: acquire_value,
            attempted: u64::MAX,
        })?;
        let tok = PassSyncToken::new(
            frame_index,
            pass_id,
            self.adapter_luid,
            acquire_value,
            signal_value,
            wait_stage_mask,
            direction,
        )?;
        self.last_issued_value = signal_value;
        Ok(tok)
    }

    pub fn validate_and_record(&mut self, token: &PassSyncToken) -> InteropResult<()> {
        token.validate()?;
        D3d12ExportSet::verify_luid(self.adapter_luid, token.adapter_luid)?;
        if token.acquire_value < self.last_issued_value {
            return Err(InteropError::NonMonotonicTimeline {
                previous: self.last_issued_value,
                attempted: token.acquire_value,
            });
        }
        self.last_issued_value = token.signal_value;
        Ok(())
    }

    pub fn observe_d3d12_completed(&mut self, value: u64) -> InteropResult<()> {
        if value < self.completed_d3d12_value {
            return Err(InteropError::NonMonotonicTimeline {
                previous: self.completed_d3d12_value,
                attempted: value,
            });
        }
        self.completed_d3d12_value = value;
        Ok(())
    }

    pub fn observe_vulkan_completed(&mut self, value: u64) -> InteropResult<()> {
        if value < self.completed_vulkan_value {
            return Err(InteropError::NonMonotonicTimeline {
                previous: self.completed_vulkan_value,
                attempted: value,
            });
        }
        self.completed_vulkan_value = value;
        Ok(())
    }

    #[inline]
    pub const fn is_token_retired(&self, token: &PassSyncToken) -> bool {
        self.completed_d3d12_value >= token.signal_value && self.completed_vulkan_value >= token.signal_value
    }
}

#[cfg(windows)]
pub mod win32 {
    //! Live Windows D3D12 generic shared-resource export & bidirectional timeline fence helpers.

    use windows::core::{Interface, PCWSTR};
    use windows::Win32::Foundation::GENERIC_ALL;
    use windows::Win32::Graphics::Direct3D12::{
        ID3D12CommandQueue, ID3D12Device, ID3D12DeviceChild, ID3D12Fence, ID3D12Resource,
        D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT,
        D3D12_MEMORY_POOL_UNKNOWN, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D, D3D12_RESOURCE_FLAGS,
        D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        D3D12_TEXTURE_LAYOUT_UNKNOWN,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

    use super::{
        BufferUsageFlags, D3d12ResourceFormat, ImportedResourceKind, PassSyncToken, SharedD3d12BufferDesc,
        SharedD3d12ResourceHandle, SharedD3d12TextureDesc, TextureDimension, TextureUsageFlags,
    };
    use crate::d3d12_export::win32::query_d3d12_adapter_luid;
    use crate::d3d12_export::D3d12ExportSet;
    use crate::{AdapterLuid, InteropError, InteropResult, OwnedWin32Handle, SharedHandleKind};

    const DEFAULT_HEAP_PROPS: D3D12_HEAP_PROPERTIES = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
        MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
    };

    #[inline]
    fn map_hresult(api: &'static str, err: windows::core::Error) -> InteropError {
        InteropError::Win32Api {
            api,
            code: err.code().0,
        }
    }

    pub fn describe_d3d12_resource(resource: &ID3D12Resource) -> InteropResult<ImportedResourceKind> {
        let desc = unsafe { resource.GetDesc() };
        match desc.Dimension {
            D3D12_RESOURCE_DIMENSION_BUFFER => {
                let mut usage = BufferUsageFlags::ALL_GPU_PASS;
                if (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).0 != 0 {
                    usage |= BufferUsageFlags::STORAGE;
                }
                let buf = SharedD3d12BufferDesc::new(desc.Width, 0, usage);
                buf.validate()?;
                Ok(ImportedResourceKind::Buffer(buf))
            }
            D3D12_RESOURCE_DIMENSION_TEXTURE2D | D3D12_RESOURCE_DIMENSION_TEXTURE3D => {
                let dxgi_raw = desc.Format.0 as u32;
                let format =
                    D3d12ResourceFormat::from_dxgi(dxgi_raw).ok_or(InteropError::UnsupportedFormat(dxgi_raw))?;
                let dimension = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
                    TextureDimension::Tex3D
                } else if desc.DepthOrArraySize > 1 {
                    TextureDimension::Tex2DArray
                } else {
                    TextureDimension::Tex2D
                };
                let mut usage =
                    TextureUsageFlags::SAMPLED | TextureUsageFlags::TRANSFER_SRC | TextureUsageFlags::TRANSFER_DST;
                if (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET).0 != 0
                    && !format.is_depth()
                    && !format.is_block_compressed()
                {
                    usage |= TextureUsageFlags::COLOR_ATTACHMENT;
                }
                if (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL).0 != 0 && format.is_depth() {
                    usage |= TextureUsageFlags::DEPTH_STENCIL_ATTACHMENT;
                }
                if (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).0 != 0
                    && !format.is_depth()
                    && !format.is_block_compressed()
                    && !format.is_srgb()
                {
                    usage |= TextureUsageFlags::STORAGE;
                }
                let tex = SharedD3d12TextureDesc {
                    dimension,
                    width: u32::try_from(desc.Width)
                        .map_err(|_| InteropError::InvalidResourceDesc("width overflows u32"))?,
                    height: desc.Height,
                    depth_or_array_layers: u32::from(desc.DepthOrArraySize),
                    mip_levels: u32::from(desc.MipLevels.max(1)),
                    sample_count: desc.SampleDesc.Count.max(1),
                    format,
                    usage,
                    handle_kind: SharedHandleKind::D3d12Resource,
                };
                tex.validate()?;
                Ok(ImportedResourceKind::Texture(tex))
            }
            _ => Err(InteropError::InvalidResourceDesc(
                "unsupported D3D12_RESOURCE_DIMENSION",
            )),
        }
    }

    pub fn export_existing_d3d12_resource_handle(
        device: &ID3D12Device,
        resource: &ID3D12Resource,
        resource_id: u64,
        generation: u64,
        expected_luid: AdapterLuid,
        kind: ImportedResourceKind,
        debug_name: Option<String>,
    ) -> InteropResult<SharedD3d12ResourceHandle> {
        let adapter_luid = query_d3d12_adapter_luid(device)?;
        D3d12ExportSet::verify_luid(expected_luid, adapter_luid)?;
        kind.validate()?;
        let child: ID3D12DeviceChild = resource
            .cast()
            .map_err(|e| map_hresult("ID3D12Resource::cast<ID3D12DeviceChild>", e))?;
        let raw_handle = unsafe { device.CreateSharedHandle(&child, None, GENERIC_ALL.0, PCWSTR::null()) }
            .map_err(|e| map_hresult("ID3D12Device::CreateSharedHandle(GenericResource)", e))?;
        let owned =
            unsafe { OwnedWin32Handle::from_raw_win32(raw_handle.0 as isize, SharedHandleKind::D3d12Resource) }?;
        SharedD3d12ResourceHandle::new(resource_id, generation, adapter_luid, kind, owned, debug_name)
    }

    #[allow(clippy::too_many_arguments)]
    fn create_committed_and_export(
        device: &ID3D12Device,
        res_desc: &D3D12_RESOURCE_DESC,
        kind: ImportedResourceKind,
        resource_id: u64,
        generation: u64,
        expected_luid: Option<AdapterLuid>,
        debug_name: Option<String>,
        api_name: &'static str,
    ) -> InteropResult<(ID3D12Resource, SharedD3d12ResourceHandle)> {
        let adapter_luid = query_d3d12_adapter_luid(device)?;
        if let Some(expected) = expected_luid {
            D3d12ExportSet::verify_luid(expected, adapter_luid)?;
        }
        let mut resource: Option<ID3D12Resource> = None;
        unsafe {
            device.CreateCommittedResource(
                &DEFAULT_HEAP_PROPS,
                D3D12_HEAP_FLAG_SHARED,
                res_desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut resource,
            )
        }
        .map_err(|e| map_hresult(api_name, e))?;
        let resource = resource.ok_or(InteropError::NullHandle)?;
        let handle = export_existing_d3d12_resource_handle(
            device,
            &resource,
            resource_id,
            generation,
            adapter_luid,
            kind,
            debug_name,
        )?;
        Ok((resource, handle))
    }

    pub fn create_shared_d3d12_texture(
        device: &ID3D12Device,
        desc: &SharedD3d12TextureDesc,
        resource_id: u64,
        generation: u64,
        expected_luid: Option<AdapterLuid>,
        debug_name: Option<String>,
    ) -> InteropResult<(ID3D12Resource, SharedD3d12ResourceHandle)> {
        desc.validate()?;
        let mut flags: D3D12_RESOURCE_FLAGS = D3D12_RESOURCE_FLAG_NONE;
        if desc.format.is_depth() {
            if desc.usage.contains(TextureUsageFlags::DEPTH_STENCIL_ATTACHMENT) {
                flags |= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
            }
        } else if !desc.format.is_block_compressed() {
            if desc.usage.contains(TextureUsageFlags::COLOR_ATTACHMENT) {
                flags |= D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
            }
            if desc.usage.contains(TextureUsageFlags::STORAGE) && !desc.format.is_srgb() {
                flags |= D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
            }
            if desc.sample_count == 1 {
                flags |= D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS;
            }
        }
        let res_desc = D3D12_RESOURCE_DESC {
            Dimension: match desc.dimension {
                TextureDimension::Tex2D | TextureDimension::Tex2DArray => D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                TextureDimension::Tex3D => D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            },
            Alignment: 0,
            Width: u64::from(desc.width),
            Height: desc.height,
            DepthOrArraySize: desc.depth_or_array_layers as u16,
            MipLevels: desc.mip_levels as u16,
            Format: DXGI_FORMAT(desc.format.as_dxgi() as i32),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: desc.sample_count,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
        };
        create_committed_and_export(
            device,
            &res_desc,
            ImportedResourceKind::Texture(*desc),
            resource_id,
            generation,
            expected_luid,
            debug_name,
            "ID3D12Device::CreateCommittedResource(SharedTexture)",
        )
    }

    pub fn create_shared_d3d12_buffer(
        device: &ID3D12Device,
        desc: &SharedD3d12BufferDesc,
        resource_id: u64,
        generation: u64,
        expected_luid: Option<AdapterLuid>,
        debug_name: Option<String>,
    ) -> InteropResult<(ID3D12Resource, SharedD3d12ResourceHandle)> {
        desc.validate()?;
        let flags = if desc.usage.contains(BufferUsageFlags::STORAGE) {
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        } else {
            D3D12_RESOURCE_FLAG_NONE
        };
        let res_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: desc.size_bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT(0),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
        };
        create_committed_and_export(
            device,
            &res_desc,
            ImportedResourceKind::Buffer(*desc),
            resource_id,
            generation,
            expected_luid,
            debug_name,
            "ID3D12Device::CreateCommittedResource(SharedBuffer)",
        )
    }

    pub fn signal_pass_acquire_d3d12(
        queue: &ID3D12CommandQueue,
        fence: &ID3D12Fence,
        token: &PassSyncToken,
    ) -> InteropResult<()> {
        token.validate()?;
        unsafe { queue.Signal(fence, token.acquire_value) }
            .map_err(|e| map_hresult("ID3D12CommandQueue::Signal(PassAcquire)", e))
    }

    pub fn wait_pass_signal_d3d12(
        queue: &ID3D12CommandQueue,
        fence: &ID3D12Fence,
        token: &PassSyncToken,
    ) -> InteropResult<()> {
        token.validate()?;
        unsafe { queue.Wait(fence, token.signal_value) }
            .map_err(|e| map_hresult("ID3D12CommandQueue::Wait(PassSignal)", e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_win32_handle_count;
    #[cfg(feature = "vulkan")]
    use ash::vk;
    use std::sync::Mutex;

    static HANDLE_COUNTER_LOCK: Mutex<()> = Mutex::new(());
    const GPU_LUID_PRIMARY: AdapterLuid = AdapterLuid::from_parts(0x0001_C9FD, 0);
    const GPU_LUID_OTHER: AdapterLuid = AdapterLuid::from_parts(0x0000_77AA, 1);

    #[cfg(feature = "vulkan")]
    #[test]
    fn dxgi_to_vk_format_covers_all_hdr_depth_integer_and_bc_formats() {
        use dxgi_format as df;
        use D3d12ResourceFormat as F;
        let cases: &[(u32, F, vk::Format, bool, bool, bool)] = &[
            (
                df::R8G8B8A8_UNORM,
                F::R8G8B8A8Unorm,
                vk::Format::R8G8B8A8_UNORM,
                false,
                false,
                false,
            ),
            (
                df::R8G8B8A8_UNORM_SRGB,
                F::R8G8B8A8UnormSrgb,
                vk::Format::R8G8B8A8_SRGB,
                false,
                false,
                false,
            ),
            (
                df::B8G8R8A8_UNORM,
                F::B8G8R8A8Unorm,
                vk::Format::B8G8R8A8_UNORM,
                false,
                false,
                false,
            ),
            (
                df::B8G8R8A8_UNORM_SRGB,
                F::B8G8R8A8UnormSrgb,
                vk::Format::B8G8R8A8_SRGB,
                false,
                false,
                false,
            ),
            (
                df::R10G10B10A2_UNORM,
                F::R10G10B10A2Unorm,
                vk::Format::A2B10G10R10_UNORM_PACK32,
                false,
                false,
                false,
            ),
            (
                df::R16G16B16A16_FLOAT,
                F::R16G16B16A16Float,
                vk::Format::R16G16B16A16_SFLOAT,
                false,
                false,
                false,
            ),
            (
                df::R11G11B10_FLOAT,
                F::R11G11B10Float,
                vk::Format::B10G11R11_UFLOAT_PACK32,
                false,
                false,
                false,
            ),
            (
                df::R32G32B32A32_FLOAT,
                F::R32G32B32A32Float,
                vk::Format::R32G32B32A32_SFLOAT,
                false,
                false,
                false,
            ),
            (df::R32_FLOAT, F::R32Float, vk::Format::R32_SFLOAT, false, false, false),
            (df::R32_UINT, F::R32Uint, vk::Format::R32_UINT, false, false, false),
            (df::R32_SINT, F::R32Sint, vk::Format::R32_SINT, false, false, false),
            (df::D32_FLOAT, F::D32Float, vk::Format::D32_SFLOAT, true, false, false),
            (
                df::D32_FLOAT_S8X24_UINT,
                F::D32FloatS8X24Uint,
                vk::Format::D32_SFLOAT_S8_UINT,
                true,
                true,
                false,
            ),
            (
                df::D24_UNORM_S8_UINT,
                F::D24UnormS8Uint,
                vk::Format::D24_UNORM_S8_UINT,
                true,
                true,
                false,
            ),
            (df::D16_UNORM, F::D16Unorm, vk::Format::D16_UNORM, true, false, false),
            (
                df::BC1_UNORM,
                F::Bc1Unorm,
                vk::Format::BC1_RGBA_UNORM_BLOCK,
                false,
                false,
                true,
            ),
            (
                df::BC1_UNORM_SRGB,
                F::Bc1UnormSrgb,
                vk::Format::BC1_RGBA_SRGB_BLOCK,
                false,
                false,
                true,
            ),
            (
                df::BC2_UNORM,
                F::Bc2Unorm,
                vk::Format::BC2_UNORM_BLOCK,
                false,
                false,
                true,
            ),
            (
                df::BC3_UNORM,
                F::Bc3Unorm,
                vk::Format::BC3_UNORM_BLOCK,
                false,
                false,
                true,
            ),
            (
                df::BC3_UNORM_SRGB,
                F::Bc3UnormSrgb,
                vk::Format::BC3_SRGB_BLOCK,
                false,
                false,
                true,
            ),
            (
                df::BC4_UNORM,
                F::Bc4Unorm,
                vk::Format::BC4_UNORM_BLOCK,
                false,
                false,
                true,
            ),
            (
                df::BC4_SNORM,
                F::Bc4Snorm,
                vk::Format::BC4_SNORM_BLOCK,
                false,
                false,
                true,
            ),
            (
                df::BC5_UNORM,
                F::Bc5Unorm,
                vk::Format::BC5_UNORM_BLOCK,
                false,
                false,
                true,
            ),
            (
                df::BC5_SNORM,
                F::Bc5Snorm,
                vk::Format::BC5_SNORM_BLOCK,
                false,
                false,
                true,
            ),
            (
                df::BC6H_UF16,
                F::Bc6hUf16,
                vk::Format::BC6H_UFLOAT_BLOCK,
                false,
                false,
                true,
            ),
            (
                df::BC6H_SF16,
                F::Bc6hSf16,
                vk::Format::BC6H_SFLOAT_BLOCK,
                false,
                false,
                true,
            ),
            (
                df::BC7_UNORM,
                F::Bc7Unorm,
                vk::Format::BC7_UNORM_BLOCK,
                false,
                false,
                true,
            ),
            (
                df::BC7_UNORM_SRGB,
                F::Bc7UnormSrgb,
                vk::Format::BC7_SRGB_BLOCK,
                false,
                false,
                true,
            ),
        ];

        for &(dxgi, expected_enum, expected_vk, is_depth, has_stencil, is_bc) in cases {
            let parsed = F::from_dxgi(dxgi).unwrap_or_else(|| panic!("DXGI {dxgi} missing"));
            assert_eq!(
                (parsed, parsed.as_dxgi(), parsed.as_vk()),
                (expected_enum, dxgi, expected_vk)
            );
            assert_eq!(dxgi_format_to_vk(dxgi).unwrap(), expected_vk);
            assert_eq!(
                (parsed.is_depth(), parsed.has_stencil(), parsed.is_block_compressed()),
                (is_depth, has_stencil, is_bc)
            );
            if has_stencil {
                assert_eq!(
                    parsed.vk_aspect_mask(),
                    vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL
                );
                assert_eq!(parsed.vk_view_aspect_mask(), vk::ImageAspectFlags::DEPTH);
            } else if is_depth {
                assert_eq!(parsed.vk_aspect_mask(), vk::ImageAspectFlags::DEPTH);
            } else {
                assert_eq!(parsed.vk_aspect_mask(), vk::ImageAspectFlags::COLOR);
            }
            assert_eq!(parsed.block_extent(), if is_bc { (4, 4) } else { (1, 1) });
        }
        assert_eq!(
            dxgi_format_to_vk(df::R8G8B8A8_TYPELESS).unwrap(),
            vk::Format::R8G8B8A8_UNORM
        );
        assert_eq!(dxgi_format_to_vk(df::R32_TYPELESS).unwrap(), vk::Format::R32_SFLOAT);
        assert_eq!(
            dxgi_format_to_vk(df::BC7_TYPELESS).unwrap(),
            vk::Format::BC7_UNORM_BLOCK
        );
        assert_eq!(dxgi_format_to_vk(df::UNKNOWN), Err(InteropError::UnsupportedFormat(0)));
        assert_eq!(dxgi_format_to_vk(999), Err(InteropError::UnsupportedFormat(999)));
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn texture_and_buffer_descriptor_validation_and_usage_mapping() {
        let hdr_2d = SharedD3d12TextureDesc::new_2d(1920, 1080, 5, D3d12ResourceFormat::R11G11B10Float);
        hdr_2d.validate().unwrap();
        assert_eq!(hdr_2d.dimension.as_vk_image_type(), vk::ImageType::TYPE_2D);
        assert!(hdr_2d
            .vk_image_usage()
            .contains(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::STORAGE));

        let shadow_arr = SharedD3d12TextureDesc::new_2d_array(2048, 2048, 4, 1, D3d12ResourceFormat::D32Float);
        shadow_arr.validate().unwrap();
        assert_eq!(shadow_arr.vk_array_layers(), 4);
        assert!(shadow_arr
            .vk_image_usage()
            .contains(vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT));
        assert!(!shadow_arr
            .vk_image_usage()
            .contains(vk::ImageUsageFlags::COLOR_ATTACHMENT));

        let fog_3d = SharedD3d12TextureDesc::new_3d(160, 90, 64, 2, D3d12ResourceFormat::R16G16B16A16Float);
        fog_3d.validate().unwrap();
        assert_eq!(
            (fog_3d.dimension.as_vk_view_type(), fog_3d.vk_extent().depth),
            (vk::ImageViewType::TYPE_3D, 64)
        );
        assert!(fog_3d.estimated_byte_size() > 160 * 90 * 64 * 8);

        let bc7 = SharedD3d12TextureDesc::new_2d(1024, 1024, 11, D3d12ResourceFormat::Bc7UnormSrgb);
        bc7.validate().unwrap();
        assert!(!bc7.vk_image_usage().contains(vk::ImageUsageFlags::STORAGE));

        assert!(
            SharedD3d12TextureDesc::new_2d(1024, 1024, 12, D3d12ResourceFormat::R8G8B8A8Unorm)
                .validate()
                .is_err()
        );
        assert!(
            SharedD3d12TextureDesc::new_2d(256, 256, 1, D3d12ResourceFormat::D32Float)
                .with_usage(TextureUsageFlags::COLOR_ATTACHMENT)
                .validate()
                .is_err()
        );
        assert!(
            SharedD3d12TextureDesc::new_2d(256, 256, 1, D3d12ResourceFormat::Bc7Unorm)
                .with_usage(TextureUsageFlags::STORAGE)
                .validate()
                .is_err()
        );
        assert!(
            SharedD3d12TextureDesc::new_3d(32, 32, 32, 1, D3d12ResourceFormat::R16G16B16A16Float)
                .with_sample_count(4)
                .validate()
                .is_err()
        );

        let vb = SharedD3d12BufferDesc::vertex(65_536, 32).with_device_address();
        let ib = SharedD3d12BufferDesc::index(16_384, 4);
        let cb = SharedD3d12BufferDesc::uniform(4096);
        let sb = SharedD3d12BufferDesc::storage(1_048_576, 64);
        let ind = SharedD3d12BufferDesc::indirect(4096, 16);
        for b in [vb, ib, cb, sb, ind] {
            b.validate().unwrap();
        }
        assert!(vb
            .vk_buffer_usage()
            .contains(vk::BufferUsageFlags::VERTEX_BUFFER | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS));
        assert!(ib.vk_buffer_usage().contains(vk::BufferUsageFlags::INDEX_BUFFER));
        assert!(cb.vk_buffer_usage().contains(vk::BufferUsageFlags::UNIFORM_BUFFER));
        assert!(sb.vk_buffer_usage().contains(vk::BufferUsageFlags::STORAGE_BUFFER));
        assert!(ind.vk_buffer_usage().contains(vk::BufferUsageFlags::INDIRECT_BUFFER));
        assert!(SharedD3d12BufferDesc::uniform(0).validate().is_err());
        assert!(SharedD3d12BufferDesc::storage(16, 32).validate().is_err());
    }

    #[test]
    fn luid_mismatch_and_zero_luid_fail_closed_with_zero_handle_leaks() {
        let _guard = HANDLE_COUNTER_LOCK.lock().unwrap();
        assert_eq!(live_win32_handle_count(), 0);
        assert_eq!(
            ImportedResourceTable::<()>::new(AdapterLuid::ZERO).unwrap_err(),
            InteropError::ZeroLuid
        );

        let mut table = ImportedResourceTable::<()>::new(GPU_LUID_PRIMARY).unwrap();
        let kind = ImportedResourceKind::Texture(SharedD3d12TextureDesc::new_2d(
            512,
            512,
            1,
            D3d12ResourceFormat::R16G16B16A16Float,
        ));

        let h_bad = OwnedWin32Handle::new_mock(0x1001, SharedHandleKind::D3d12Resource).unwrap();
        assert_eq!(live_win32_handle_count(), 1);
        let err = table
            .insert_or_replace(0xAAAA_0001, GPU_LUID_OTHER, kind, h_bad, (), 1, Some("WrongGpu".into()))
            .unwrap_err();
        assert_eq!(
            err,
            InteropError::LuidMismatch {
                expected: GPU_LUID_PRIMARY,
                actual: GPU_LUID_OTHER
            }
        );
        assert_eq!((table.stats().luid_rejections, live_win32_handle_count()), (1, 0));

        let h_zero = OwnedWin32Handle::new_mock(0x1002, SharedHandleKind::D3d12Resource).unwrap();
        assert_eq!(
            table
                .insert_or_replace(0xAAAA_0002, AdapterLuid::ZERO, kind, h_zero, (), 1, None)
                .unwrap_err(),
            InteropError::ZeroLuid
        );
        assert_eq!((table.stats().luid_rejections, live_win32_handle_count()), (2, 0));
    }

    #[test]
    fn generation_invalidation_replacement_and_eviction_leave_zero_live_handles() {
        let _guard = HANDLE_COUNTER_LOCK.lock().unwrap();
        assert_eq!(live_win32_handle_count(), 0);

        let mut table = ImportedResourceTable::<u32>::new(GPU_LUID_PRIMARY).unwrap();
        let tex_kind = ImportedResourceKind::Texture(SharedD3d12TextureDesc::new_2d(
            1920,
            1080,
            1,
            D3d12ResourceFormat::R11G11B10Float,
        ));
        let depth_kind = ImportedResourceKind::Texture(SharedD3d12TextureDesc::new_2d(
            1920,
            1080,
            1,
            D3d12ResourceFormat::D32Float,
        ));
        let buf_kind = ImportedResourceKind::Buffer(SharedD3d12BufferDesc::storage(131_072, 64));

        let (gen_tex_1, prev) = table
            .insert_or_replace(
                0x100,
                GPU_LUID_PRIMARY,
                tex_kind,
                OwnedWin32Handle::new_mock(0x2001, SharedHandleKind::D3d12Resource).unwrap(),
                10,
                1,
                Some("SceneColor".into()),
            )
            .unwrap();
        assert!(prev.is_none());
        let (gen_depth, _) = table
            .insert_or_replace(
                0x200,
                GPU_LUID_PRIMARY,
                depth_kind,
                OwnedWin32Handle::new_mock(0x2002, SharedHandleKind::D3d12Resource).unwrap(),
                20,
                1,
                Some("SceneDepthZ".into()),
            )
            .unwrap();
        let (gen_buf, _) = table
            .insert_or_replace(
                0x300,
                GPU_LUID_PRIMARY,
                buf_kind,
                OwnedWin32Handle::new_mock(0x2003, SharedHandleKind::D3d12Resource).unwrap(),
                30,
                2,
                Some("InstanceDataSB".into()),
            )
            .unwrap();
        assert_eq!(
            (
                live_win32_handle_count(),
                table.stats().active_textures,
                table.stats().active_buffers
            ),
            (3, 2, 1)
        );

        let (gen_tex_2, replaced) = table
            .insert_or_replace(
                0x100,
                GPU_LUID_PRIMARY,
                ImportedResourceKind::Texture(SharedD3d12TextureDesc::new_2d(
                    2560,
                    1440,
                    1,
                    D3d12ResourceFormat::R11G11B10Float,
                )),
                OwnedWin32Handle::new_mock(0x2004, SharedHandleKind::D3d12Resource).unwrap(),
                11,
                5,
                Some("SceneColorResized".into()),
            )
            .unwrap();
        assert!(gen_tex_2 > gen_tex_1);
        assert_eq!(
            (replaced.as_ref().unwrap().generation, live_win32_handle_count()),
            (gen_tex_1, 4)
        );
        drop(replaced);
        assert_eq!(live_win32_handle_count(), 3);
        assert_eq!(
            table.get_checked(0x100, gen_tex_1).unwrap_err(),
            InteropError::GenerationStale {
                resource_id: 0x100,
                expected: gen_tex_1,
                actual: gen_tex_2
            }
        );
        assert_eq!(table.get_checked(0x100, gen_tex_2).unwrap().payload, 11);

        assert_eq!(table.touch(0x300, 10), Some(gen_buf));
        let evicted = table.evict_stale(10, 5);
        assert_eq!((evicted.len(), evicted[0].shared.resource_id), (1, 0x200));
        drop(evicted);
        assert_eq!(live_win32_handle_count(), 2);
        assert_eq!(
            table.get_checked(0x200, gen_depth).unwrap_err(),
            InteropError::GenerationStale {
                resource_id: 0x200,
                expected: gen_depth,
                actual: 0
            }
        );

        drop(table.invalidate(0x300).unwrap());
        assert_eq!(live_win32_handle_count(), 1);
        let mut destroyed = Vec::new();
        table.clear_with(|entry| destroyed.push(entry.payload));
        assert_eq!(destroyed, vec![11]);
        assert!(table.is_empty());
        assert_eq!(
            (
                table.stats().total_imports,
                table.stats().total_replacements,
                table.stats().total_evictions
            ),
            (4, 1, 3)
        );
        assert_eq!(live_win32_handle_count(), 0);
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn pass_sync_token_monotonic_timeline_ordering_and_clock() {
        assert_eq!(
            PassTimelineClock::new(AdapterLuid::ZERO, 0).unwrap_err(),
            InteropError::ZeroLuid
        );

        let mut clock = PassTimelineClock::new(GPU_LUID_PRIMARY, 10).unwrap();
        let t1 = clock
            .issue_pass_token(
                1,
                100,
                vk::PipelineStageFlags::ALL_GRAPHICS,
                PassSyncDirection::D3d12ToVulkan,
            )
            .unwrap();
        let t2 = clock
            .issue_pass_token(
                1,
                101,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                PassSyncDirection::D3d12ToVulkan,
            )
            .unwrap();
        assert_eq!(
            (t1.acquire_value, t1.signal_value, t2.acquire_value, t2.signal_value),
            (11, 12, 13, 14)
        );
        t2.follows(&t1).unwrap();
        assert_eq!(
            t1.follows(&t2).unwrap_err(),
            InteropError::NonMonotonicTimeline {
                previous: 14,
                attempted: 11
            }
        );
        assert_eq!(
            PassSyncToken::new(
                1,
                102,
                GPU_LUID_PRIMARY,
                20,
                20,
                vk::PipelineStageFlags::ALL_COMMANDS,
                PassSyncDirection::D3d12ToVulkan
            )
            .unwrap_err(),
            InteropError::NonMonotonicTimeline {
                previous: 20,
                attempted: 20
            }
        );
        assert_eq!(
            PassSyncToken::new(
                1,
                103,
                GPU_LUID_PRIMARY,
                0,
                1,
                vk::PipelineStageFlags::ALL_COMMANDS,
                PassSyncDirection::D3d12ToVulkan
            )
            .unwrap_err(),
            InteropError::NonMonotonicTimeline {
                previous: 0,
                attempted: 0
            }
        );

        let ext_ok = PassSyncToken::new(
            2,
            200,
            GPU_LUID_PRIMARY,
            14,
            18,
            vk::PipelineStageFlags::ALL_COMMANDS,
            PassSyncDirection::VulkanToD3d12,
        )
        .unwrap();
        clock.validate_and_record(&ext_ok).unwrap();
        assert_eq!(clock.last_issued_value(), 18);

        let ext_regress = PassSyncToken::new(
            2,
            201,
            GPU_LUID_PRIMARY,
            17,
            19,
            vk::PipelineStageFlags::ALL_COMMANDS,
            PassSyncDirection::D3d12ToVulkan,
        )
        .unwrap();
        assert_eq!(
            clock.validate_and_record(&ext_regress).unwrap_err(),
            InteropError::NonMonotonicTimeline {
                previous: 18,
                attempted: 17
            }
        );

        let wrong_luid = PassSyncToken::new(
            2,
            202,
            GPU_LUID_OTHER,
            18,
            20,
            vk::PipelineStageFlags::ALL_COMMANDS,
            PassSyncDirection::D3d12ToVulkan,
        )
        .unwrap();
        assert_eq!(
            clock.validate_and_record(&wrong_luid).unwrap_err(),
            InteropError::LuidMismatch {
                expected: GPU_LUID_PRIMARY,
                actual: GPU_LUID_OTHER
            }
        );

        assert!(!clock.is_token_retired(&t1));
        clock.observe_d3d12_completed(12).unwrap();
        assert!(!clock.is_token_retired(&t1));
        clock.observe_vulkan_completed(12).unwrap();
        assert!(clock.is_token_retired(&t1));
        assert!(!clock.is_token_retired(&t2));
        assert_eq!(
            clock.observe_vulkan_completed(11).unwrap_err(),
            InteropError::NonMonotonicTimeline {
                previous: 12,
                attempted: 11
            }
        );
        assert_eq!(
            clock.observe_d3d12_completed(11).unwrap_err(),
            InteropError::NonMonotonicTimeline {
                previous: 12,
                attempted: 11
            }
        );

        // Empty wait stage mask and zero LUID fail closed.
        assert!(PassSyncToken::new(
            1,
            300,
            GPU_LUID_PRIMARY,
            1,
            2,
            vk::PipelineStageFlags::empty(),
            PassSyncDirection::D3d12ToVulkan
        )
        .is_err());
        assert_eq!(
            PassSyncToken::new(
                1,
                301,
                AdapterLuid::ZERO,
                1,
                2,
                vk::PipelineStageFlags::ALL_COMMANDS,
                PassSyncDirection::D3d12ToVulkan
            )
            .unwrap_err(),
            InteropError::ZeroLuid
        );
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn interop_meta_bridge_byte_footprint_and_handle_validation() {
        let _guard = HANDLE_COUNTER_LOCK.lock().unwrap();
        assert_eq!(live_win32_handle_count(), 0);

        // Legacy VkImportedImageMeta bridges 1:1 into SharedD3d12TextureDesc.
        let meta = VkImportedImageMeta {
            width: 1920,
            height: 1080,
            format: InteropFormat::R10G10B10A2Unorm,
            handle_kind: SharedHandleKind::D3d12Resource,
            resize_epoch: 3,
            slot_index: 1,
        };
        let bridged = SharedD3d12TextureDesc::from_interop_image_meta(meta);
        bridged.validate().unwrap();
        assert_eq!(bridged.format, D3d12ResourceFormat::R10G10B10A2Unorm);
        assert_eq!(bridged.format.as_vk(), vk::Format::A2B10G10R10_UNORM_PACK32);
        assert_eq!(bridged.estimated_byte_size(), 1920 * 1080 * 4);

        // BC1 4x4 block footprint (8 bytes per 4x4 block) and BC7 (16 bytes per 4x4 block).
        let bc1 = ImportedResourceKind::Texture(SharedD3d12TextureDesc::new_2d(8, 8, 1, D3d12ResourceFormat::Bc1Unorm));
        assert_eq!(bc1.estimated_byte_size(), 4 * 8);
        let bc7 = ImportedResourceKind::Texture(SharedD3d12TextureDesc::new_2d(8, 8, 1, D3d12ResourceFormat::Bc7Unorm));
        assert_eq!(bc7.estimated_byte_size(), 4 * 16);
        let buf = ImportedResourceKind::Buffer(SharedD3d12BufferDesc::vertex(65_536, 32));
        assert_eq!(buf.estimated_byte_size(), 65_536);

        // Invalid resource_id=0 and mismatched SharedHandleKind fail closed without leaking handles.
        assert!(SharedD3d12ResourceHandle::new_mock(0, 1, GPU_LUID_PRIMARY, buf, 0x3001, None).is_err());
        let fence_handle = OwnedWin32Handle::new_mock(0x3002, SharedHandleKind::D3d12Fence).unwrap();
        assert!(SharedD3d12ResourceHandle::new(0x99, 1, GPU_LUID_PRIMARY, buf, fence_handle, None).is_err());
        assert_eq!(live_win32_handle_count(), 0);
    }
}

//! Buffers, textures, views and samplers. Each owns its Vulkan objects and frees them
//! on drop; a context holds a reference to everything its unfinished GPU work uses, so
//! the last reference only goes away once the GPU is done with it.
use crate::{Device, Result, err};
use ash::vk;
use gpu_allocator::MemoryLocation;
use gpu_allocator::vulkan::{Allocation, AllocationCreateDesc, AllocationScheme};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Where a resource's memory lives.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Memory {
    /// GPU-local; filled by copies.
    Gpu,
    /// CPU-written, GPU-read (constant data, staging uploads).
    Upload,
    /// GPU-written, CPU-read.
    Readback,
}

impl Memory {
    fn location(self) -> MemoryLocation {
        match self {
            Memory::Gpu => MemoryLocation::GpuOnly,
            Memory::Upload => MemoryLocation::CpuToGpu,
            Memory::Readback => MemoryLocation::GpuToCpu,
        }
    }
}

fn allocate(device: &Device, name: &str, req: vk::MemoryRequirements, memory: Memory, linear: bool) -> Result<Allocation> {
    let mut a = device.allocator.lock().unwrap();
    a.as_mut()
        .ok_or("device shut down")?
        .allocate(&AllocationCreateDesc { name, requirements: req, location: memory.location(), linear, allocation_scheme: AllocationScheme::GpuAllocatorManaged })
        .map_err(err)
}

fn free(device: &Device, a: Allocation) {
    if let Some(al) = device.allocator.lock().unwrap().as_mut() {
        let _ = al.free(a);
    }
}

pub struct Buffer {
    pub(crate) device: Arc<Device>,
    pub raw: vk::Buffer,
    alloc: Option<Allocation>,
    pub size: u64,
    pub memory: Memory,
}

impl Buffer {
    /// Every usage a D3D11 buffer can be bound with, so one buffer serves any binding.
    pub const ALL_USAGE: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
        vk::BufferUsageFlags::VERTEX_BUFFER.as_raw()
            | vk::BufferUsageFlags::INDEX_BUFFER.as_raw()
            | vk::BufferUsageFlags::UNIFORM_BUFFER.as_raw()
            | vk::BufferUsageFlags::STORAGE_BUFFER.as_raw()
            | vk::BufferUsageFlags::UNIFORM_TEXEL_BUFFER.as_raw()
            | vk::BufferUsageFlags::STORAGE_TEXEL_BUFFER.as_raw()
            | vk::BufferUsageFlags::INDIRECT_BUFFER.as_raw()
            | vk::BufferUsageFlags::TRANSFER_SRC.as_raw()
            | vk::BufferUsageFlags::TRANSFER_DST.as_raw(),
    );

    pub fn new(device: &Arc<Device>, size: u64, memory: Memory) -> Result<Arc<Buffer>> {
        let d = &device.raw;
        unsafe {
            let raw = d.create_buffer(&vk::BufferCreateInfo::default().size(size.max(16)).usage(Self::ALL_USAGE), None).map_err(err)?;
            let req = d.get_buffer_memory_requirements(raw);
            let alloc = match allocate(device, "buffer", req, memory, true) {
                Ok(a) => a,
                Err(e) => {
                    d.destroy_buffer(raw, None);
                    return Err(e);
                }
            };
            d.bind_buffer_memory(raw, alloc.memory(), alloc.offset()).map_err(err)?;
            let b = Buffer { device: device.clone(), raw, alloc: Some(alloc), size, memory };
            if memory != Memory::Gpu {
                b.mapped().fill(0);
            }
            Ok(Arc::new(b))
        }
    }

    /// An upload buffer holding `data`.
    pub fn with_data(device: &Arc<Device>, data: &[u8]) -> Result<Arc<Buffer>> {
        let b = Self::new(device, data.len() as u64, Memory::Upload)?;
        b.mapped()[..data.len()].copy_from_slice(data);
        Ok(b)
    }

    /// The CPU view of an upload or readback buffer.
    #[allow(clippy::mut_from_ref)]
    pub fn mapped(&self) -> &mut [u8] {
        let a = self.alloc.as_ref().unwrap();
        let p = a.mapped_ptr().expect("buffer is not CPU-visible").as_ptr() as *mut u8;
        unsafe { std::slice::from_raw_parts_mut(p, self.size as usize) }
    }

    pub fn read_u32(&self) -> Vec<u32> {
        self.mapped().chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe { self.device.raw.destroy_buffer(self.raw, None) };
        if let Some(a) = self.alloc.take() {
            free(&self.device, a);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TextureDesc {
    /// The full-resource view type: 1D, 2D, 3D, CUBE and their arrays.
    pub kind: vk::ImageViewType,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// Array layers (6 per cube).
    pub layers: u32,
    pub mips: u32,
    pub samples: vk::SampleCountFlags,
    pub format: vk::Format,
    pub usage: vk::ImageUsageFlags,
}

impl TextureDesc {
    pub fn d2(width: u32, height: u32, format: vk::Format, usage: vk::ImageUsageFlags) -> TextureDesc {
        TextureDesc { kind: vk::ImageViewType::TYPE_2D, width, height, depth: 1, layers: 1, mips: 1, samples: vk::SampleCountFlags::TYPE_1, format, usage }
    }
}

pub fn aspect_of(f: vk::Format) -> vk::ImageAspectFlags {
    match f {
        vk::Format::D16_UNORM | vk::Format::D32_SFLOAT | vk::Format::X8_D24_UNORM_PACK32 => vk::ImageAspectFlags::DEPTH,
        vk::Format::D24_UNORM_S8_UINT | vk::Format::D32_SFLOAT_S8_UINT | vk::Format::D16_UNORM_S8_UINT => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        vk::Format::S8_UINT => vk::ImageAspectFlags::STENCIL,
        _ => vk::ImageAspectFlags::COLOR,
    }
}

pub struct Texture {
    pub(crate) device: Arc<Device>,
    pub raw: vk::Image,
    alloc: Option<Allocation>,
    pub desc: TextureDesc,
    /// Set once the image has been moved out of UNDEFINED into GENERAL, where it stays.
    pub(crate) ready: AtomicBool,
}

impl Texture {
    pub fn new(device: &Arc<Device>, desc: TextureDesc) -> Result<Arc<Texture>> {
        use vk::ImageViewType as V;
        let (ty, flags) = match desc.kind {
            V::TYPE_1D | V::TYPE_1D_ARRAY => (vk::ImageType::TYPE_1D, vk::ImageCreateFlags::empty()),
            V::TYPE_3D => (vk::ImageType::TYPE_3D, vk::ImageCreateFlags::empty()),
            V::CUBE | V::CUBE_ARRAY => (vk::ImageType::TYPE_2D, vk::ImageCreateFlags::CUBE_COMPATIBLE),
            _ => (vk::ImageType::TYPE_2D, vk::ImageCreateFlags::empty()),
        };
        // Views may reinterpret the format, as D3D11 typeless resources do.
        let flags = flags | vk::ImageCreateFlags::MUTABLE_FORMAT;
        let d = &device.raw;
        unsafe {
            let raw = d
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .flags(flags)
                        .image_type(ty)
                        .format(desc.format)
                        .extent(vk::Extent3D { width: desc.width, height: desc.height, depth: desc.depth })
                        .mip_levels(desc.mips)
                        .array_layers(desc.layers)
                        .samples(desc.samples)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(desc.usage | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST),
                    None,
                )
                .map_err(err)?;
            let req = d.get_image_memory_requirements(raw);
            let alloc = match allocate(device, "texture", req, Memory::Gpu, false) {
                Ok(a) => a,
                Err(e) => {
                    d.destroy_image(raw, None);
                    return Err(e);
                }
            };
            d.bind_image_memory(raw, alloc.memory(), alloc.offset()).map_err(err)?;
            Ok(Arc::new(Texture { device: device.clone(), raw, alloc: Some(alloc), desc, ready: AtomicBool::new(false) }))
        }
    }

    pub fn aspect(&self) -> vk::ImageAspectFlags {
        aspect_of(self.desc.format)
    }

    pub(crate) fn needs_init(&self) -> bool {
        !self.ready.swap(true, Ordering::AcqRel)
    }

    /// A view of the whole texture as its own type and format.
    pub fn view(self: &Arc<Self>) -> Result<Arc<View>> {
        let d = self.desc;
        self.view_of(d.kind, d.format, 0, d.mips, 0, d.layers)
    }

    pub fn view_of(self: &Arc<Self>, kind: vk::ImageViewType, format: vk::Format, base_mip: u32, mips: u32, base_layer: u32, layers: u32) -> Result<Arc<View>> {
        let range = vk::ImageSubresourceRange { aspect_mask: aspect_of(format), base_mip_level: base_mip, level_count: mips, base_array_layer: base_layer, layer_count: layers };
        // A depth-stencil format is sampled through its depth aspect, as D3D11 does.
        let mut sampled_range = range;
        if sampled_range.aspect_mask.contains(vk::ImageAspectFlags::DEPTH) {
            sampled_range.aspect_mask = vk::ImageAspectFlags::DEPTH;
        }
        let raw = unsafe {
            self.device
                .raw
                .create_image_view(&vk::ImageViewCreateInfo::default().image(self.raw).view_type(kind).format(format).subresource_range(sampled_range), None)
                .map_err(err)?
        };
        Ok(Arc::new(View { device: self.device.clone(), kind: ViewKind::Image { texture: self.clone(), raw, range, format } }))
    }
}

impl Drop for Texture {
    fn drop(&mut self) {
        unsafe { self.device.raw.destroy_image(self.raw, None) };
        if let Some(a) = self.alloc.take() {
            free(&self.device, a);
        }
    }
}

pub enum ViewKind {
    Image { texture: Arc<Texture>, raw: vk::ImageView, range: vk::ImageSubresourceRange, format: vk::Format },
    /// A typed buffer view (Buffer<T>, RWBuffer<T>).
    Texel { buffer: Arc<Buffer>, raw: vk::BufferView },
    /// A byte range: raw and structured buffers.
    Range { buffer: Arc<Buffer>, offset: u64, size: u64 },
}

/// Something a shader slot can point at: D3D11's SRV, UAV, RTV and DSV in one type.
pub struct View {
    device: Arc<Device>,
    pub kind: ViewKind,
}

impl View {
    pub fn texel(buffer: &Arc<Buffer>, format: vk::Format, offset: u64, size: u64) -> Result<Arc<View>> {
        let raw = unsafe {
            buffer
                .device
                .raw
                .create_buffer_view(&vk::BufferViewCreateInfo::default().buffer(buffer.raw).format(format).offset(offset).range(size), None)
                .map_err(err)?
        };
        Ok(Arc::new(View { device: buffer.device.clone(), kind: ViewKind::Texel { buffer: buffer.clone(), raw } }))
    }

    pub fn range(buffer: &Arc<Buffer>, offset: u64, size: u64) -> Arc<View> {
        Arc::new(View { device: buffer.device.clone(), kind: ViewKind::Range { buffer: buffer.clone(), offset, size } })
    }

    pub fn texture(&self) -> Option<&Arc<Texture>> {
        match &self.kind {
            ViewKind::Image { texture, .. } => Some(texture),
            _ => None,
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            match &self.kind {
                ViewKind::Image { raw, .. } => self.device.raw.destroy_image_view(*raw, None),
                ViewKind::Texel { raw, .. } => self.device.raw.destroy_buffer_view(*raw, None),
                ViewKind::Range { .. } => {}
            }
        }
    }
}

pub struct Sampler {
    device: Arc<Device>,
    pub raw: vk::Sampler,
}

impl Sampler {
    pub fn new(device: &Arc<Device>, info: &vk::SamplerCreateInfo) -> Result<Arc<Sampler>> {
        let raw = unsafe { device.raw.create_sampler(info, None).map_err(err)? };
        Ok(Arc::new(Sampler { device: device.clone(), raw }))
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        unsafe { self.device.raw.destroy_sampler(self.raw, None) }
    }
}

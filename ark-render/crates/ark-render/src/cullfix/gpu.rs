//! The graphics-card half: the farthest-depth image, the box test and the draws' arguments.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use game_toolkit::d3d11::com;
use game_toolkit::ptr::GamePtr;

use super::{MAX_BOXES, MAX_SLOTS, Pass, Slot, View};
use crate::cullfix::boxes::Bounds;
use crate::cullfix::gather::Draws;

/// FNV-1a of `tiles.hlsl` and `test.hlsl` when the `.dxbc` files were compiled from them.
#[cfg(test)]
pub(super) const SOURCES: [u64; 2] = [0x8c14_8ccb_d478_d044, 0xfcc6285ef24e0437];

/// `FD3D11DynamicRHI::Direct3DDeviceIMContext` and `Direct3DDevice`, from its `IRHICommandContext` part.
const CONTEXT: usize = 0x88;
const DEVICE: usize = 0x90;
/// Where the engine's vertex buffer object keeps its `ID3D11Buffer`.
const ENGINE_BUFFER_RESOURCE: usize = 7;
/// The draws' arguments, then the two parts each one dropped, then a note about ranges that made no sense: how many, and
/// the first one's numbers.
const ARGS_BYTES: usize = ODD + 64;
const ODD: usize = MAX_SLOTS * 20 * 3;

/// Vtable slots, in the order the interfaces are published.
mod slot {
    pub const RELEASE: usize = 2;
    pub mod device {
        pub const CREATE_BUFFER: usize = 3;
        pub const CREATE_TEXTURE_2D: usize = 5;
        pub const CREATE_SHADER_VIEW: usize = 7;
        pub const CREATE_UNORDERED_VIEW: usize = 8;
        pub const CREATE_COMPUTE_SHADER: usize = 18;
        pub const CREATE_QUERY: usize = 24;
    }
    pub mod context {
        pub const MAP: usize = 14;
        pub const UNMAP: usize = 15;
        pub const BEGIN: usize = 27;
        pub const END: usize = 28;
        pub const GET_DATA: usize = 29;
        pub const SET_TARGETS: usize = 33;
        pub const DISPATCH: usize = 41;
        pub const COPY_RESOURCE: usize = 47;
        pub const CS_SET_VIEWS: usize = 67;
        pub const CS_SET_UNORDERED: usize = 68;
        pub const CS_SET_SHADER: usize = 69;
        pub const CS_SET_CONSTANTS: usize = 71;
        pub const GET_TARGETS: usize = 89;
        pub const CS_GET_VIEWS: usize = 105;
        pub const CS_GET_UNORDERED: usize = 106;
        pub const CS_GET_SHADER: usize = 107;
        pub const CS_GET_CONSTANTS: usize = 109;
    }
    pub const VIEW_RESOURCE: usize = 7;
    pub const VIEW_DESC: usize = 8;
}

type Failure = &'static str;

/// Calls a COM method: `call!(object, slot, fn(args) -> ret, args...)`.
macro_rules! call {
    ($object:expr, $slot:expr, fn($($t:ty),*) $(-> $r:ty)?, $($arg:expr),* $(,)?) => {{
        let object: usize = $object;
        com::<unsafe extern "system" fn(usize $(, $t)*) $(-> $r)?>(object, $slot).ok_or("a graphics object went away")?(object $(, $arg)*)
    }};
}

fn made(hr: i32, object: usize) -> Result<usize, Failure> {
    if hr >= 0 && object != 0 { Ok(object) } else { Err("the graphics driver refused a request") }
}

unsafe fn release(object: usize) {
    if object != 0
        && let Some(f) = unsafe { com::<unsafe extern "system" fn(usize) -> u32>(object, slot::RELEASE) }
    {
        unsafe { f(object) };
    }
}

/// Everything made once for a device. It lives as long as the game does.
pub(super) struct Gpu {
    device: usize,
    tiles_shader: usize,
    test_shader: usize,
    constants: usize,
    slots: (usize, usize),
    boxes: (usize, usize),
    args: usize,
    args_out: usize,
    args_back: usize,
    /// The farthest-depth image for one screen size: (size in tiles, read, write).
    farthest: Option<([u32; 2], usize, usize)>,
    /// The depth image seen last, and our view of it.
    depth: (usize, usize),
    queries: Vec<usize>,
    counted: Vec<usize>,
}

/// Stands in for the engine's vertex buffer object: its indirect draw reads only the resource.
static ARGS: [AtomicUsize; 8] = [const { AtomicUsize::new(0) }; 8];

pub(super) fn args_as_engine_buffer() -> usize {
    ARGS.as_ptr().expose_provenance()
}

#[derive(Clone, Copy)]
#[repr(C)]
struct BufferDesc {
    bytes: u32,
    usage: u32,
    bind: u32,
    cpu: u32,
    misc: u32,
    stride: u32,
}

const DYNAMIC: u32 = 2;
const STAGING: u32 = 3;
const BIND_CONSTANT: u32 = 0x4;
const BIND_SHADER: u32 = 0x8;
const BIND_UNORDERED: u32 = 0x80;
const CPU_WRITE: u32 = 0x10000;
const CPU_READ: u32 = 0x20000;
const MISC_INDIRECT: u32 = 0x10;
const MISC_RAW: u32 = 0x20;
const MISC_STRUCTURED: u32 = 0x40;
const R32_TYPELESS: u32 = 39;
const R32_FLOAT: u32 = 41;

unsafe fn buffer(device: usize, d: BufferDesc) -> Result<usize, Failure> {
    let mut out = 0usize;
    let hr = unsafe { call!(device, slot::device::CREATE_BUFFER, fn(&BufferDesc, usize, &mut usize) -> i32, &d, 0, &mut out) };
    made(hr, out)
}

unsafe fn view(device: usize, which: usize, resource: usize, desc: Option<&[u32; 6]>) -> Result<usize, Failure> {
    let mut out = 0usize;
    let hr = unsafe { call!(device, which, fn(usize, Option<&[u32; 6]>, &mut usize) -> i32, resource, desc, &mut out) };
    made(hr, out)
}

unsafe fn shader(device: usize, code: &'static [u8]) -> Result<usize, Failure> {
    let mut out = 0usize;
    let hr = unsafe { call!(device, slot::device::CREATE_COMPUTE_SHADER, fn(*const u8, usize, usize, &mut usize) -> i32, code.as_ptr(), code.len(), 0, &mut out) };
    made(hr, out)
}

impl Gpu {
    unsafe fn new(device: usize) -> Result<Self, Failure> {
        let list = |count: usize, stride: usize| BufferDesc {
            bytes: (count * stride) as u32,
            usage: DYNAMIC,
            bind: BIND_SHADER,
            cpu: CPU_WRITE,
            misc: MISC_STRUCTURED,
            stride: stride as u32,
        };
        let args = BufferDesc { bytes: ARGS_BYTES as u32, usage: 0, bind: BIND_UNORDERED, cpu: 0, misc: MISC_INDIRECT | MISC_RAW, stride: 0 };
        unsafe {
            let read = slot::device::CREATE_SHADER_VIEW;
            let slots = buffer(device, list(MAX_SLOTS, size_of::<Slot>()))?;
            let boxes = buffer(device, list(MAX_BOXES, size_of::<Bounds>()))?;
            let args_buffer = buffer(device, args)?;
            // Buffer view: first 0, every 4-byte element, raw.
            let raw = [R32_TYPELESS, 1, 0, ARGS_BYTES as u32 / 4, 1, 0];
            let gpu = Self {
                device,
                tiles_shader: shader(device, include_bytes!("tiles.dxbc"))?,
                test_shader: shader(device, include_bytes!("test.dxbc"))?,
                constants: buffer(device, BufferDesc { bytes: size_of::<View>() as u32, usage: DYNAMIC, bind: BIND_CONSTANT, cpu: CPU_WRITE, misc: 0, stride: 0 })?,
                slots: (slots, view(device, read, slots, None)?),
                boxes: (boxes, view(device, read, boxes, None)?),
                args: args_buffer,
                args_out: view(device, slot::device::CREATE_UNORDERED_VIEW, args_buffer, Some(&raw))?,
                args_back: buffer(device, BufferDesc { usage: STAGING, bind: 0, cpu: CPU_READ, misc: 0, ..args })?,
                farthest: None,
                depth: (0, 0),
                queries: vec![],
                counted: vec![],
            };
            ARGS[ENGINE_BUFFER_RESOURCE].store(gpu.args, Relaxed);
            Ok(gpu)
        }
    }

    unsafe fn farthest(&mut self, tiles: [u32; 2]) -> Result<(usize, usize), Failure> {
        if let Some((size, read, write)) = self.farthest {
            if size == tiles {
                return Ok((read, write));
            }
            self.farthest = None;
            unsafe {
                release(read);
                release(write);
            }
        }
        // Width, height, mips, slices, format, samples (count, quality), usage, bind, cpu, misc.
        let height = tiles[1] + tiles[1] / 2 + tiles[1] / 4 + tiles[1] / 8;
        let desc = [tiles[0], height, 1, 1, R32_FLOAT, 1, 0, 0, BIND_SHADER | BIND_UNORDERED, 0, 0];
        let mut image = 0usize;
        unsafe {
            let hr = call!(self.device, slot::device::CREATE_TEXTURE_2D, fn(&[u32; 11], usize, &mut usize) -> i32, &desc, 0, &mut image);
            made(hr, image)?;
            let read = view(self.device, slot::device::CREATE_SHADER_VIEW, image, None)?;
            let write = view(self.device, slot::device::CREATE_UNORDERED_VIEW, image, None)?;
            release(image);
            self.farthest = Some((tiles, read, write));
            Ok((read, write))
        }
    }

    /// A view of the depth image behind the bound depth target.
    unsafe fn depth(&mut self, target: usize) -> Result<usize, Failure> {
        let mut resource = 0usize;
        let mut desc = [0u32; 6];
        unsafe {
            call!(target, slot::VIEW_RESOURCE, fn(&mut usize), &mut resource);
            call!(target, slot::VIEW_DESC, fn(&mut [u32; 6]), &mut desc);
        }
        if self.depth.0 == resource {
            unsafe { release(resource) };
            return Ok(self.depth.1);
        }
        // Depth formats and how a shader reads them; a plain 2D image (dimension 3), whole (mip 0).
        let format = match desc[0] {
            45 => 46,
            20 => 21,
            40 => R32_FLOAT,
            _ => 0,
        };
        let seen = if format == 0 || desc[1] != 3 {
            Err("the depth image has an unknown format")
        } else {
            unsafe { view(self.device, slot::device::CREATE_SHADER_VIEW, resource, Some(&[format, 4, 0, 1, 0, 0])) }
        };
        // The view keeps the image alive, so its address cannot come back as another image.
        unsafe { release(resource) };
        let seen = seen?;
        unsafe { release(self.depth.1) };
        self.depth = (resource, seen);
        Ok(seen)
    }
}

unsafe fn upload<T: Copy>(context: usize, to: usize, values: &[T]) -> Result<(), Failure> {
    const WRITE_DISCARD: u32 = 4;
    let mut mapped = [0usize; 2];
    unsafe {
        let hr = call!(context, slot::context::MAP, fn(usize, u32, u32, u32, &mut [usize; 2]) -> i32, to, 0, WRITE_DISCARD, 0, &mut mapped);
        let room = GamePtr::<T>::new(mapped[0]).filter(|_| hr >= 0).ok_or("the graphics driver refused a buffer")?;
        std::ptr::copy_nonoverlapping(values.as_ptr(), room.as_mut_ptr(), values.len());
        call!(context, slot::context::UNMAP, fn(usize, u32), to, 0);
    }
    Ok(())
}

/// Runs the test for a fully recorded pass, leaving every setting of the context as it was.
///
/// # Safety
/// The thread that owns the engine's graphics context, with the pass's own depth target bound.
pub(super) unsafe fn test(held: &mut Option<Gpu>, engine: usize, pass: &Pass) -> Result<(), Failure> {
    use slot::context as c;
    let field = |off| GamePtr::<()>::new(engine)?.read_at::<usize>(off).filter(|p| *p != 0);
    let (context, device) = field(CONTEXT).zip(field(DEVICE)).ok_or("no graphics device")?;
    if held.as_ref().is_none_or(|g| g.device != device) {
        *held = Some(unsafe { Gpu::new(device)? });
    }
    let gpu = held.as_mut().ok_or("no graphics device")?;
    gpu.counted.clear();
    unsafe {
        let mut constants = *pass.view.get();
        let draws = &*pass.draws.get();
        constants.slots = draws.slots.len() as u32;
        if constants.slots == 0 {
            return Ok(());
        }
        let (tiles_in, tiles_out) = gpu.farthest(constants.tiles)?;
        upload(context, gpu.slots.0, &draws.slots)?;
        upload(context, gpu.boxes.0, &draws.boxes)?;
        upload(context, gpu.constants, &[constants])?;

        let (mut targets, mut depth) = ([0usize; 8], 0usize);
        call!(context, c::GET_TARGETS, fn(u32, &mut [usize; 8], &mut usize), 8, &mut targets, &mut depth);
        let seen = if depth == 0 { Err("no depth image") } else { gpu.depth(depth) };
        if let Ok(seen) = seen {
            let (mut views, mut unordered, mut shader, mut constant) = ([0usize; 3], [0usize; 1], 0usize, [0usize; 1]);
            call!(context, c::CS_GET_VIEWS, fn(u32, u32, &mut [usize; 3]), 0, 3, &mut views);
            call!(context, c::CS_GET_UNORDERED, fn(u32, u32, &mut [usize; 1]), 0, 1, &mut unordered);
            call!(context, c::CS_GET_SHADER, fn(&mut usize, usize, usize), &mut shader, 0, 0);
            call!(context, c::CS_GET_CONSTANTS, fn(u32, u32, &mut [usize; 1]), 0, 1, &mut constant);

            let keep = u32::MAX;
            let set_views = |v: [usize; 3]| -> Result<(), Failure> { call!(context, c::CS_SET_VIEWS, fn(u32, u32, &[usize; 3]), 0, 3, &v); Ok(()) };
            let set_out = |v: usize| -> Result<(), Failure> { call!(context, c::CS_SET_UNORDERED, fn(u32, u32, &[usize; 1], &u32), 0, 1, &[v], &keep); Ok(()) };
            let set_shader = |s: usize| -> Result<(), Failure> { call!(context, c::CS_SET_SHADER, fn(usize, usize, u32), s, 0, 0); Ok(()) };
            let dispatch = |x: u32, y: u32| -> Result<(), Failure> { call!(context, c::DISPATCH, fn(u32, u32, u32), x, y, 1); Ok(()) };

            // The depth image can't be read while it is also the depth target.
            call!(context, c::SET_TARGETS, fn(u32, usize, usize), 0, 0, 0);
            call!(context, c::CS_SET_CONSTANTS, fn(u32, u32, &[usize; 1]), 0, 1, &[gpu.constants]);
            set_views([seen, 0, 0])?;
            set_out(tiles_out)?;
            set_shader(gpu.tiles_shader)?;
            dispatch(constants.tiles[0] / 8, constants.tiles[1] / 8)?;
            set_out(gpu.args_out)?;
            set_views([gpu.slots.1, gpu.boxes.1, tiles_in])?;
            set_shader(gpu.test_shader)?;
            dispatch(constants.slots.div_ceil(64), 1)?;

            set_out(0)?;
            set_views(views)?;
            set_out(unordered[0])?;
            set_shader(shader)?;
            call!(context, c::CS_SET_CONSTANTS, fn(u32, u32, &[usize; 1]), 0, 1, &constant);
            call!(context, c::SET_TARGETS, fn(u32, &[usize; 8], usize), 8, &targets, depth);
            views.into_iter().chain(unordered).chain([shader]).chain(constant).for_each(|o| release(o));
        }
        targets.into_iter().chain([depth]).for_each(|o| release(o));
        seen.map(|_| ())
    }
}

/// Counts the pixels `draw` puts on screen.
///
/// # Safety
/// As [`test`], with the pass running.
pub(super) unsafe fn count_pixels(held: &mut Option<Gpu>, slot_index: usize, draw: impl FnOnce()) {
    let Some(gpu) = held.as_mut() else { return };
    let run = || -> Result<(), Failure> {
        const OCCLUSION: [u32; 2] = [1, 0];
        let context = unsafe { immediate(gpu.device)? };
        if gpu.counted.len() == gpu.queries.len() {
            let mut q = 0usize;
            let hr = unsafe { call!(gpu.device, slot::device::CREATE_QUERY, fn(&[u32; 2], &mut usize) -> i32, &OCCLUSION, &mut q) };
            gpu.queries.push(made(hr, q)?);
        }
        let q = gpu.queries[gpu.counted.len()];
        gpu.counted.push(slot_index);
        unsafe {
            call!(context, slot::context::BEGIN, fn(usize), q);
            draw();
            call!(context, slot::context::END, fn(usize), q);
        }
        Ok(())
    };
    if let Err(why) = run() {
        crate::log(&format!("cullfix: a check could not count: {why}"));
    }
}

/// The device's own context, without keeping a reference.
unsafe fn immediate(device: usize) -> Result<usize, Failure> {
    const GET_IMMEDIATE_CONTEXT: usize = 40;
    let mut context = 0usize;
    unsafe {
        call!(device, GET_IMMEDIATE_CONTEXT, fn(&mut usize), &mut context);
        release(context);
    }
    Ok(context)
}

/// What one checked frame found.
#[derive(Default)]
pub(super) struct Findings {
    pub tested: usize,
    pub boxes: usize,
    pub dropped: usize,
    pub shortened: usize,
    pub tested_triangles: usize,
    pub dropped_triangles: usize,
    pub wrong_draws: usize,
    pub wrong_pixels: u64,
    pub worst: String,
    /// Ranges that made no sense since the game started, and the first one.
    pub odd: [u32; 13],
}

/// Waits for the card and adds up a checked pass.
///
/// # Safety
/// As [`test`], after the pass has run.
pub(super) unsafe fn findings(held: &mut Option<Gpu>, pass: &Pass) -> Result<Findings, Failure> {
    use slot::context as c;
    const READ: u32 = 1;
    let gpu = held.as_mut().ok_or("no graphics device")?;
    let mut found = Findings::default();
    unsafe {
        let context = immediate(gpu.device)?;
        let Draws { slots, boxes, .. } = &*pass.draws.get();
        found.tested = slots.iter().filter(|s| s.boxes > 0).count();
        found.boxes = boxes.len();
        let mut mapped = [0usize; 2];
        call!(context, c::COPY_RESOURCE, fn(usize, usize), gpu.args_back, gpu.args);
        let hr = call!(context, c::MAP, fn(usize, u32, u32, u32, &mut [usize; 2]) -> i32, gpu.args_back, 0, READ, 0, &mut mapped);
        let back = GamePtr::<()>::new(mapped[0]).filter(|_| hr >= 0).ok_or("the results could not be read")?;
        for (i, s) in slots.iter().enumerate() {
            let triangles = (s.indices / 3) as usize * s.instances as usize;
            found.tested_triangles += if s.boxes > 0 { triangles } else { 0 };
            let left = back.read_at::<u32>(i * 20 + 4).unwrap_or(s.instances);
            found.dropped += (left == 0) as usize;
            found.shortened += (left != 0 && left < s.instances) as usize;
            found.dropped_triangles += (s.indices / 3) as usize * s.instances.saturating_sub(left) as usize;
        }
        found.odd = back.read_at(ODD).unwrap_or_default();
        call!(context, c::UNMAP, fn(usize, u32), gpu.args_back, 0);
        let mut most = 0;
        for (q, slot_index) in gpu.queries.iter().zip(&gpu.counted) {
            let mut pixels = 0u64;
            while call!(context, c::GET_DATA, fn(usize, &mut u64, u32, u32) -> i32, *q, &mut pixels, 8, 0) == 1 {
                std::hint::spin_loop();
            }
            if pixels > 0 {
                found.wrong_draws += 1;
                found.wrong_pixels += pixels;
                if pixels > most {
                    most = pixels;
                    let s = slots[*slot_index];
                    let b = boxes[s.first_box as usize];
                    found.worst = format!("; worst {pixels} px: {} triangles x {}, {} boxes, first at {:?} half {:?}", s.indices / 3, s.instances, s.boxes, b.centre, b.half);
                }
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::super::passes;
    use super::*;

    #[link(name = "d3d11")]
    unsafe extern "system" {
        fn D3D11CreateDevice(adapter: usize, kind: i32, software: usize, flags: u32, levels: usize, n: u32, sdk: u32, device: *mut usize, level: usize, context: *mut usize) -> i32;
    }

    const W: usize = 1920;
    const H: usize = 1080;
    /// A camera at the origin looking along +z, 90 degrees across and up, near plane 10, reversed depth.
    const TO_CLIP: [[f32; 4]; 4] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 10.0, 0.0]];

    /// The pixels a box may touch and its nearest depth; `None` when it reaches the camera.
    fn on_screen(b: &Bounds) -> Option<([f32; 4], f32)> {
        let near = b.centre[2] - b.half[2];
        if near <= 10.0 {
            return None;
        }
        let mut r = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for i in 0..8 {
            let p: [f32; 3] = std::array::from_fn(|a| b.centre[a] + if i >> a & 1 == 1 { b.half[a] } else { -b.half[a] });
            let (x, y) = ((p[0] / p[2] * 0.5 + 0.5) * W as f32, (0.5 - p[1] / p[2] * 0.5) * H as f32);
            r = [r[0].min(x), r[1].min(y), r[2].max(x), r[3].max(y)];
        }
        Some((r, 10.0 / near))
    }

    /// Whether any pixel within `room` of the box lets something at its nearest depth through.
    fn could_show(b: &Bounds, depth: &[f32], room: f32) -> bool {
        let Some((r, nearest)) = on_screen(b) else { return true };
        let span = |lo: f32, hi: f32, n: usize| (lo - room).max(0.0) as usize..((hi + room).max(0.0) as usize + 1).min(n);
        span(r[1], r[3], H).any(|y| span(r[0], r[2], W).any(|x| depth[y * W + x] <= nearest))
    }

    #[test]
    fn a_draw_is_dropped_only_when_every_pixel_is_covered_on_a_software_card() {
        let mut seed = 7u32;
        let mut rnd = |lo: f32, hi: f32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            lo + (hi - lo) * (seed >> 8) as f32 / 16777216.0
        };
        // A wall 1000 away with holes of every size, the smallest one pixel.
        let mut depth = vec![10.0 / 1000.0f32; W * H];
        for i in 0..60 {
            let (x, y, n) = (rnd(0.0, W as f32) as usize, rnd(0.0, H as f32) as usize, 1 + i % 30);
            for row in y..(y + n).min(H) {
                depth[row * W + x..row * W + (x + n).min(W)].fill(0.0);
            }
        }
        let boxes: Vec<Bounds> = (0..6000)
            .map(|_| {
                let z = rnd(5.0, 4000.0);
                let size = rnd(1.0, 1.0 + z * 0.3);
                Bounds { centre: [rnd(-z, z), rnd(-z, z), z], half: [rnd(0.5, size), rnd(0.5, size), rnd(0.5, size)], plants: [0, u32::MAX] }
            })
            .collect();
        let pass = &passes()[2];
        let draws = unsafe { &mut *pass.draws.get() };
        for b in &boxes {
            draws.slots.push(Slot { indices: 300, instances: 5, first_index: 9, base_vertex: -4, first_instance: 77, first_box: draws.boxes.len() as u32, boxes: 1, unused: 0 });
            draws.boxes.push(*b);
        }
        let n = boxes.len() as u32;
        draws.slots.push(Slot { indices: 3, instances: 1, first_box: 0, boxes: n, ..Slot::default() });
        // A draw without a box is always drawn.
        draws.slots.push(Slot { indices: 3, instances: 1, ..Slot::default() });
        // Rows of plants 100..=199 in ten boxes of ten and a bit: the row starts inside its first box and ends inside its last.
        let rows = draws.slots.len();
        for row in boxes.chunks_exact(10) {
            draws.slots.push(Slot { indices: 6, instances: 100, first_instance: 100, first_box: draws.boxes.len() as u32, boxes: 10, ..Slot::default() });
            draws.boxes.extend(row.iter().zip(0u32..).map(|(b, i)| Bounds { plants: [if i == 0 { 90 } else { 100 + i * 10 }, if i == 9 { 210 } else { 109 + i * 10 }], ..*b }));
        }
        unsafe {
            *pass.view.get() = View { to_clip: TO_CLIP, size: [W as u32, H as u32], tiles: [240, 136], inspect: 1, ..View::default() };
            let (mut device, mut context) = (0usize, 0usize);
            assert!(D3D11CreateDevice(0, 5, 0, 0, 0, 0, 7, &mut device, 0, &mut context) >= 0, "the software device");
            let image = |bind: u32, data: Option<&[usize; 2]>| {
                let mut out = 0usize;
                let desc = [W as u32, H as u32, 1, 1, R32_TYPELESS, 1, 0, 0, bind, 0, 0];
                let hr = (|| Ok::<_, Failure>(call!(device, slot::device::CREATE_TEXTURE_2D, fn(&[u32; 11], Option<&[usize; 2]>, &mut usize) -> i32, &desc, data, &mut out)))().unwrap();
                assert!(hr >= 0);
                out
            };
            let source = image(BIND_SHADER, Some(&[depth.as_ptr().expose_provenance(), W * 4]));
            let target_image = image(BIND_SHADER | 0x40, None);
            let run = || -> Result<Findings, Failure> {
                let target = view(device, 10, target_image, Some(&[40, 3, 0, 0, 0, 0]))?;
                call!(context, slot::context::COPY_RESOURCE, fn(usize, usize), target_image, source);
                call!(context, slot::context::SET_TARGETS, fn(u32, usize, usize), 0, 0, target);
                let mut engine = [0usize; 32];
                engine[CONTEXT / 8] = context;
                engine[DEVICE / 8] = device;
                let mut gpu = None;
                test(&mut gpu, engine.as_ptr().expose_provenance(), pass)?;
                let (mut held, mut bound) = ([0usize; 8], 0usize);
                call!(context, slot::context::GET_TARGETS, fn(u32, &mut [usize; 8], &mut usize), 8, &mut held, &mut bound);
                assert_eq!(bound, target, "the depth target is put back");
                let found = findings(&mut gpu, pass)?;
                // Read every draw's arguments back and compare with the slow, exact answer.
                let g = gpu.as_ref().unwrap();
                let mut mapped = [0usize; 2];
                call!(context, slot::context::MAP, fn(usize, u32, u32, u32, &mut [usize; 2]) -> i32, g.args_back, 0, 1, 0, &mut mapped);
                let back = GamePtr::<()>::new(mapped[0]).unwrap();
                let args = |i: usize| back.read_at::<[u32; 5]>(i * 20).unwrap();
                let (mut dropped, mut kept_though_covered, mut covered) = (0, 0, 0);
                for (i, b) in boxes.iter().enumerate() {
                    let a = args(i);
                    let shown = a[1] != 0;
                    assert_eq!([a[0], a[2], a[3], a[4]], [300, 9, -4i32 as u32, 77]);
                    assert_eq!(args(MAX_SLOTS + i)[1], if shown { 0 } else { 5 }, "the opposite answer");
                    if !shown {
                        dropped += 1;
                        assert!(!could_show(b, &depth, 0.0), "box {i} {b:?} was dropped but could show");
                    }
                    // With no gap within the coarsest square's reach there is no reason to keep it.
                    if on_screen(b).is_some_and(|(r, _)| r[0] >= 0.0 && r[1] >= 0.0 && r[2] < W as f32 && r[3] < H as f32) && !could_show(b, &depth, 66.0) {
                        covered += 1;
                        kept_though_covered += shown as usize;
                    }
                }
                assert_eq!(args(boxes.len())[1], 1, "a draw with one box that can show is drawn");
                assert_eq!(args(boxes.len() + 1)[1], 1, "a draw without a box is drawn");
                assert!(dropped > 500 && covered > 300, "{dropped} dropped, {covered} plainly covered");
                assert_eq!(kept_though_covered, 0);
                let mut shortened = 0;
                for (r, row) in (0..boxes.len()).step_by(10).enumerate() {
                    // The single draws above say which boxes may show.
                    let shows: Vec<u32> = (0..10).filter(|i| args(row + i)[1] != 0).map(|i| i as u32).collect();
                    let [_, n, _, _, first] = args(rows + r);
                    let (first_box, last_box) = (shows.first().copied(), shows.last().copied());
                    let want = first_box.zip(last_box).map_or((100, 0), |(a, z)| (100 + a * 10, (z - a + 1) * 10));
                    assert_eq!((first, n), want, "row {r} shows boxes {shows:?}");
                    let ([_, n1, _, _, first1], [_, n2, _, _, first2]) = (args(MAX_SLOTS + rows + r), args(MAX_SLOTS * 2 + rows + r));
                    assert_eq!(n1 + n + n2, 100, "every plant is drawn or dropped, once");
                    assert!(first1 == 100 && (n == 0 || (first1 + n1 == first && first + n == first2)));
                    dropped += (n == 0) as usize;
                    shortened += (1..100).contains(&n) as usize;
                }
                assert!(shortened > 100, "{shortened} rows shortened");
                assert_eq!((found.dropped, found.shortened), (dropped, shortened));
                Ok(found)
            };
            run().unwrap();
        }
    }
}

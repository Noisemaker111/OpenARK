//! Runs a rebuilt frame and measures it: GPU time as a whole and per rendering pass, the CPU time spent issuing it,
//! how much the GPU shaded, and the picture it ends with.
use crate::ops::{Op, Shader, Stage};
use crate::recording::Error;
use crate::scene::{Call, Scene, Texture};
use std::time::Instant;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// A stretch of calls drawing into the same targets (or one run of compute or copies).
#[derive(Clone, Debug)]
pub struct Pass {
    pub name: String,
    pub from: usize,
    pub to: usize,
    pub draws: usize,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Shaded {
    pub vertices: u64,
    pub triangles: u64,
    pub pixels: u64,
    pub compute: u64,
}

struct Clock {
    disjoint: ID3D11Query,
    stamps: Vec<ID3D11Query>,
}

pub(crate) fn query(d: &ID3D11Device, kind: D3D11_QUERY) -> Result<ID3D11Query, Error> {
    let mut q = None;
    unsafe { d.CreateQuery(&D3D11_QUERY_DESC { Query: kind, MiscFlags: 0 }, Some(&mut q))? };
    q.ok_or_else(|| "no query".into())
}

pub(crate) unsafe fn wait<T: Default>(c: &ID3D11DeviceContext, q: &ID3D11Query) -> Result<T, Error> {
    let mut t = T::default();
    let started = Instant::now();
    loop {
        // S_FALSE (not ready) also counts as success here, so the size check is on the returned code's own data.
        let done = unsafe { ready(c, q, &mut t)? };
        if done {
            return Ok(t);
        }
        if started.elapsed().as_secs() > 20 {
            return Err("the GPU did not finish a frame in 20 s".into());
        }
        std::thread::yield_now();
    }
}

unsafe fn ready<T>(c: &ID3D11DeviceContext, q: &ID3D11Query, t: &mut T) -> Result<bool, Error> {
    use windows::core::Interface;
    let r = unsafe {
        (Interface::vtable(c).GetData)(Interface::as_raw(c), Interface::as_raw(q), t as *mut T as _, size_of::<T>() as u32, 0)
    };
    r.ok()?;
    Ok(r.0 == 0)
}

fn format_name(f: DXGI_FORMAT) -> String {
    match f.0 {
        10 => "RGBA16F".into(),
        24 => "RGB10A2".into(),
        26 => "R11G11B10F".into(),
        27 | 28 | 29 => "RGBA8".into(),
        39 | 40 | 41 => "R32F".into(),
        44 | 45 => "D24S8".into(),
        19 | 20 => "D32S8".into(),
        53 | 54 | 55 | 56 => "R16".into(),
        60 | 61 => "R8".into(),
        87 | 88 | 90 | 91 => "BGRA8".into(),
        n => format!("fmt{n}"),
    }
}

unsafe fn describe(v: &ID3D11View) -> String {
    use windows::core::Interface;
    unsafe {
        let Ok(r) = v.GetResource() else { return "?".into() };
        match r.cast::<ID3D11Texture2D>() {
            Ok(t) => {
                let mut d = D3D11_TEXTURE2D_DESC::default();
                t.GetDesc(&mut d);
                let slices = if d.ArraySize > 1 { format!("[{}]", d.ArraySize) } else { String::new() };
                format!("{}x{}{slices} {}", d.Width, d.Height, format_name(d.Format))
            }
            Err(_) => "volume/buffer".into(),
        }
    }
}

/// Splits a frame where the targets change, naming each pass after what it draws into.
pub fn passes(calls: &[Call]) -> Vec<Pass> {
    use windows::core::Interface;
    let mut out: Vec<Pass> = vec![];
    let mut target = String::from("start state");
    let mut key = (String::new(), 0usize, 0usize);
    let same = |a: &(String, usize, usize), b: &(String, usize, usize)| a == b;
    let mut open: Option<(String, usize, usize)> = None;
    for (i, c) in calls.iter().enumerate() {
        match &c.op {
            Op::Targets(t, d) | Op::TargetsAndUavs(t, d, ..) => {
                let colors: Vec<String> = t.iter().flatten().map(|v| unsafe { describe(&v.cast().unwrap()) }).collect();
                let depth = d.as_ref().map(|v| unsafe { describe(&v.cast().unwrap()) });
                target = match (colors.len(), depth) {
                    (0, None) => "no target".into(),
                    (0, Some(d)) => format!("depth only {d}"),
                    (1, None) => format!("full-screen {}", colors[0]),
                    (n, d) => format!("{n}x {}{}", colors[0], if d.is_some() { " + depth" } else { "" }),
                };
                key.1 = t.iter().flatten().next().map_or(0, |v| v.as_raw() as usize);
                key.2 = d.as_ref().map_or(0, |v| v.as_raw() as usize);
            }
            op if op.is_work() => {
                key.0 = match op {
                    Op::Dispatch(..) | Op::DispatchIndirect(..) => "compute".into(),
                    Op::Copy(..) | Op::CopyRegion(..) | Op::Resolve(..) | Op::GenerateMips(..) => "copy".into(),
                    o if o.is_draw() => target.clone(),
                    _ => continue,
                };
                let k = if key.0 == target { key.clone() } else { (key.0.clone(), 0, 0) };
                if !open.as_ref().is_some_and(|o| same(o, &k)) {
                    let from = out.last().map_or(0, |p| p.to);
                    out.push(Pass { name: k.0.clone(), from, to: i, draws: 0 });
                    open = Some(k);
                }
                if let Some(p) = out.last_mut() {
                    p.to = i + 1;
                    p.draws += op.is_draw() as usize;
                }
            }
            _ => {}
        }
    }
    if let Some(p) = out.last_mut() {
        p.to = calls.len();
    }
    out
}

pub struct Timing {
    /// Whole-frame GPU milliseconds, one per run.
    pub gpu: Vec<f64>,
    /// Milliseconds the CPU spent issuing the frame, one per run.
    pub cpu: Vec<f64>,
}

pub fn median(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    s.get(s.len() / 2).copied().unwrap_or(0.0)
}

pub struct Runner<'a> {
    pub(crate) scene: &'a Scene,
    pub(crate) blobs: &'a [Vec<u8>],
    clock: Clock,
    pub(crate) lists: Vec<Option<ID3D11CommandList>>,
    /// Calls [`Runner::run`] leaves out, by index.
    pub skip: Vec<bool>,
}

impl<'a> Runner<'a> {
    pub fn new(scene: &'a Scene, blobs: &'a [Vec<u8>], marks: usize) -> Result<Self, Error> {
        let stamps = (0..marks + 1).map(|_| query(&scene.device, D3D11_QUERY_TIMESTAMP)).collect::<Result<_, _>>()?;
        let clock = Clock { disjoint: query(&scene.device, D3D11_QUERY_TIMESTAMP_DISJOINT)?, stamps };
        Ok(Self { scene, blobs, clock, lists: vec![None; scene.list_count], skip: vec![] })
    }

    pub(crate) fn imm(&self) -> &'a ID3D11DeviceContext {
        &self.scene.contexts[0]
    }

    /// Puts every resource and the pipeline back to how the recorded frame found them, and waits for the GPU.
    pub fn rewind(&mut self) -> Result<(), Error> {
        let c = self.imm();
        unsafe {
            c.ClearState();
            for (live, copy) in &self.scene.restore {
                c.CopyResource(live, copy);
            }
            for op in &self.scene.start {
                op.issue(c, self.blobs, &mut []);
            }
            let q = query(&self.scene.device, D3D11_QUERY_EVENT)?;
            c.End(&q);
            c.Flush();
            wait::<i32>(c, &q)?;
        }
        Ok(())
    }

    /// Runs the frame once, stamping before the first call and at each index in `marks`. Returns the CPU
    /// milliseconds spent issuing it and the GPU milliseconds between stamps.
    pub fn run(&mut self, calls: &[Call], marks: &[usize]) -> Result<(f64, Vec<f64>), Error> {
        let c = self.imm();
        self.rewind()?;
        unsafe {
            c.Begin(&self.clock.disjoint);
            c.End(&self.clock.stamps[0]);
            let started = Instant::now();
            let mut next = 0;
            for (i, call) in calls.iter().enumerate() {
                while next < marks.len() && marks[next] == i {
                    c.End(&self.clock.stamps[next + 1]);
                    next += 1;
                }
                if self.skip.get(i) != Some(&true) {
                    call.op.issue(&self.scene.contexts[call.context], self.blobs, &mut self.lists);
                }
            }
            while next < marks.len() {
                c.End(&self.clock.stamps[next + 1]);
                next += 1;
            }
            c.End(&self.clock.disjoint);
            c.Flush();
            let cpu = started.elapsed().as_secs_f64() * 1e3;
            let d: D3D11_QUERY_DATA_TIMESTAMP_DISJOINT = wait(c, &self.clock.disjoint)?;
            if d.Disjoint.as_bool() {
                return Err("the GPU changed speed during a run".into());
            }
            let at = self.clock.stamps[..marks.len() + 1].iter().map(|q| wait::<u64>(c, q)).collect::<Result<Vec<_>, _>>()?;
            let ms = |a: u64, b: u64| b.saturating_sub(a) as f64 * 1e3 / d.Frequency as f64;
            Ok((cpu, at.windows(2).map(|w| ms(w[0], w[1])).collect()))
        }
    }

    pub fn time(&mut self, calls: &[Call], runs: usize) -> Result<Timing, Error> {
        let mut t = Timing { gpu: vec![], cpu: vec![] };
        for i in 0..runs + 3 {
            let (cpu, gpu) = self.run(calls, &[calls.len()])?;
            // The first runs build the driver's shader variants.
            if i >= 3 {
                t.cpu.push(cpu);
                t.gpu.push(gpu[0]);
            }
        }
        Ok(t)
    }

    /// Times two versions of the frame in turn, so a change in the machine's speed hits both alike.
    pub fn time_both(&mut self, a: &[Call], b: &[Call], runs: usize) -> Result<[Timing; 2], Error> {
        let mut t = [Timing { gpu: vec![], cpu: vec![] }, Timing { gpu: vec![], cpu: vec![] }];
        for i in 0..runs + 3 {
            for (calls, t) in [a, b].into_iter().zip(&mut t) {
                let (cpu, gpu) = self.run(calls, &[calls.len()])?;
                if i >= 3 {
                    t.cpu.push(cpu);
                    t.gpu.push(gpu[0]);
                }
            }
        }
        Ok(t)
    }

    /// The hash of a shader's code.
    pub(crate) fn hash(&self, s: &Shader) -> u64 {
        let id = self.scene.objects.shaders.iter().find(|(_, x)| *x == s).map(|(id, _)| *id);
        id.and_then(|id| self.scene.objects.shader_hash.get(&id)).copied().unwrap_or(0)
    }

    /// The pixel or compute shader behind most of each pass's draws or dispatches.
    pub fn main_shaders(&self, calls: &[Call], passes: &[Pass]) -> Vec<u64> {
        let mut on = [None::<&Shader>, None];
        let one = |p: &Pass| {
            let mut n: Vec<(Option<&Shader>, usize)> = vec![];
            for c in &calls[p.from..p.to] {
                match &c.op {
                    Op::Shader(Stage::Ps, s) => on[0] = s.as_ref(),
                    Op::Shader(Stage::Cs, s) => on[1] = s.as_ref(),
                    Op::ClearState => on = [None, None],
                    o if o.is_draw() || matches!(o, Op::Dispatch(..) | Op::DispatchIndirect(..)) => {
                        let s = on[!o.is_draw() as usize];
                        match n.iter_mut().find(|(x, _)| *x == s) {
                            Some(e) => e.1 += 1,
                            None => n.push((s, 1)),
                        }
                    }
                    _ => {}
                }
            }
            n.iter().max_by_key(|x| x.1).and_then(|x| x.0).map_or(0, |s| self.hash(s))
        };
        passes.iter().map(one).collect()
    }

    /// GPU milliseconds, draws and pixels by pixel or compute shader (its code's hash), dearest first. Stamping every
    /// draw stops the GPU overlapping them, so the sum is above the whole frame's time: use it to rank.
    pub fn time_shaders(&mut self, calls: &[Call], runs: usize) -> Result<Vec<(u64, f64, usize)>, Error> {
        let mut on = [None::<Shader>, None];
        let (mut marks, mut owner) = (vec![], vec![]);
        let hash_of = |s: &Option<Shader>| s.as_ref().map_or(0, |s| self.hash(s));
        for (i, c) in calls.iter().enumerate() {
            match &c.op {
                Op::Shader(Stage::Ps, s) => on[0] = s.clone(),
                Op::Shader(Stage::Cs, s) => on[1] = s.clone(),
                Op::ClearState => on = [None, None],
                o if o.is_work() => {
                    let compute = matches!(o, Op::Dispatch(..) | Op::DispatchIndirect(..));
                    owner.push(if compute { hash_of(&on[1]) } else if o.is_draw() { hash_of(&on[0]) } else { 1 });
                    marks.push(i + 1);
                }
                _ => {}
            }
        }
        while self.clock.stamps.len() < marks.len() + 1 {
            self.clock.stamps.push(query(&self.scene.device, D3D11_QUERY_TIMESTAMP)?);
        }
        let mut each = vec![vec![]; marks.len()];
        for i in 0..runs + 2 {
            let (_, gpu) = self.run(calls, &marks)?;
            if i >= 2 {
                each.iter_mut().zip(gpu).for_each(|(v, g)| v.push(g));
            }
        }
        let mut sums: std::collections::HashMap<u64, (f64, usize)> = Default::default();
        for (h, v) in owner.iter().zip(&each) {
            let e = sums.entry(*h).or_default();
            e.0 += median(v);
            e.1 += 1;
        }
        let mut v: Vec<_> = sums.into_iter().map(|(h, (ms, n))| (h, ms, n)).collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1));
        Ok(v)
    }

    /// Median GPU milliseconds of each pass.
    pub fn time_passes(&mut self, calls: &[Call], passes: &[Pass], runs: usize) -> Result<Vec<f64>, Error> {
        let marks: Vec<usize> = passes.iter().map(|p| p.to).collect();
        let mut all = vec![vec![]; passes.len()];
        for i in 0..runs + 3 {
            let (_, gpu) = self.run(calls, &marks)?;
            if i >= 3 {
                all.iter_mut().zip(gpu).for_each(|(v, g)| v.push(g));
            }
        }
        Ok(all.iter().map(|v| median(v)).collect())
    }

    /// What the GPU processed in each pass.
    pub fn count(&mut self, calls: &[Call], passes: &[Pass]) -> Result<Vec<Shaded>, Error> {
        let c = self.imm();
        self.rewind()?;
        let qs = passes.iter().map(|_| query(&self.scene.device, D3D11_QUERY_PIPELINE_STATISTICS)).collect::<Result<Vec<_>, _>>()?;
        for (p, q) in passes.iter().zip(&qs) {
            unsafe {
                c.Begin(q);
                for call in &calls[p.from..p.to] {
                    call.op.issue(&self.scene.contexts[call.context], self.blobs, &mut self.lists);
                }
                c.End(q);
            }
        }
        qs.iter()
            .map(|q| {
                let s: D3D11_QUERY_DATA_PIPELINE_STATISTICS = unsafe { wait(c, q)? };
                Ok(Shaded { vertices: s.VSInvocations, triangles: s.CPrimitives, pixels: s.PSInvocations, compute: s.CSInvocations })
            })
            .collect()
    }

    /// A texture's first image as tightly packed rows, with its description.
    pub fn read(&self, id: u64) -> Result<(D3D11_TEXTURE2D_DESC, Vec<u8>), Error> {
        let Some(Texture::D2(t)) = self.scene.objects.textures.get(&id) else { return Err(format!("no 2D texture {id}").into()) };
        self.read_texture(t)
    }

    pub(crate) fn read_texture(&self, t: &ID3D11Texture2D) -> Result<(D3D11_TEXTURE2D_DESC, Vec<u8>), Error> {
        let c = self.imm();
        unsafe {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            t.GetDesc(&mut d);
            let whole = d;
            (d.Usage, d.BindFlags, d.CPUAccessFlags, d.MiscFlags) = (D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32, 0);
            (d.MipLevels, d.ArraySize) = (1, 1);
            let mut s = None;
            self.scene.device.CreateTexture2D(&d, None, Some(&mut s))?;
            let s = s.ok_or("no staging texture")?;
            c.CopySubresourceRegion(&s, 0, 0, 0, 0, t, 0, None);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            c.Map(&s, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let row = bytes_per_pixel(d.Format)? * d.Width as usize;
            let mut out = Vec::with_capacity(row * d.Height as usize);
            for y in 0..d.Height as usize {
                out.extend_from_slice(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), row));
            }
            c.Unmap(&s, 0);
            Ok((whole, out))
        }
    }
}

/// What a resource is for and how many bytes of graphics memory its contents take.
pub fn size_of_texture(t: &Texture) -> (&'static str, u64) {
    let kind = |bind: u32, compressed: bool| {
        if bind & (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_DEPTH_STENCIL.0) as u32 != 0 {
            "render targets"
        } else if compressed {
            "compressed textures"
        } else {
            "plain textures"
        }
    };
    let levels = |w: u32, h: u32, d: u32, mips: u32, f: DXGI_FORMAT| -> (u64, bool) {
        let block = match f.0 {
            70..=72 | 79..=81 => Some(8),
            73..=78 | 82..=84 | 94..=99 => Some(16),
            _ => None,
        };
        let sum = (0..mips.max(1)).map(|m| {
            let (w, h, d) = ((w >> m).max(1) as u64, (h >> m).max(1) as u64, (d >> m).max(1) as u64);
            block.map_or(w * h * d * bytes_per_pixel(f).unwrap_or(4) as u64, |b| w.div_ceil(4) * h.div_ceil(4) * d * b)
        });
        (sum.sum(), block.is_some())
    };
    unsafe {
        match t {
            Texture::Buffer(b) => {
                let mut d = D3D11_BUFFER_DESC::default();
                b.GetDesc(&mut d);
                let on = |f: D3D11_BIND_FLAG| d.BindFlags & f.0 as u32 != 0;
                let kind = if on(D3D11_BIND_CONSTANT_BUFFER) {
                    "constant buffers"
                } else if on(D3D11_BIND_VERTEX_BUFFER) || on(D3D11_BIND_INDEX_BUFFER) {
                    "geometry"
                } else {
                    "other buffers"
                };
                (kind, d.ByteWidth as u64)
            }
            Texture::D1(t) => {
                let mut d = D3D11_TEXTURE1D_DESC::default();
                t.GetDesc(&mut d);
                (kind(d.BindFlags, false), levels(d.Width, 1, 1, d.MipLevels, d.Format).0 * d.ArraySize as u64)
            }
            Texture::D2(t) => {
                let mut d = D3D11_TEXTURE2D_DESC::default();
                t.GetDesc(&mut d);
                let (n, c) = levels(d.Width, d.Height, 1, d.MipLevels, d.Format);
                (kind(d.BindFlags, c), n * (d.ArraySize * d.SampleDesc.Count) as u64)
            }
            Texture::D3(t) => {
                let mut d = D3D11_TEXTURE3D_DESC::default();
                t.GetDesc(&mut d);
                let (n, c) = levels(d.Width, d.Height, d.Depth, d.MipLevels, d.Format);
                (kind(d.BindFlags, c), n)
            }
        }
    }
}

fn bytes_per_pixel(f: DXGI_FORMAT) -> Result<usize, Error> {
    Ok(match f.0 {
        1..=4 => 16,
        5..=8 => 12,
        9..=22 => 8,
        23..=47 | 67 | 87..=93 => 4,
        48..=59 | 85 | 86 => 2,
        60..=65 => 1,
        n => return Err(format!("cannot read back format {n}").into()),
    })
}

/// A picture as 8-bit RGB, for looking at.
pub fn rgb(d: &D3D11_TEXTURE2D_DESC, px: &[u8]) -> Result<Vec<u8>, Error> {
    let size = bytes_per_pixel(d.Format)?;
    let half = |b: &[u8]| {
        let h = u16::from_le_bytes([b[0], b[1]]) as u32;
        let (e, m) = (h >> 10 & 31, h & 1023);
        if h >> 15 == 1 { 0.0 } else if e == 0 { m as f32 / 16777216.0 } else { f32::from_bits((e + 112) << 23 | m << 13) }
    };
    let tone = |v: f32| (v.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0 + 0.5) as u8;
    Ok(px
        .chunks_exact(size)
        .flat_map(|p| match d.Format.0 {
            27..=29 => [p[0], p[1], p[2]],
            87 | 88 | 90 | 91 => [p[2], p[1], p[0]],
            23..=25 => {
                let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                [(v >> 2) as u8, (v >> 12) as u8, (v >> 22) as u8]
            }
            9 | 10 => [tone(half(&p[0..])), tone(half(&p[2..])), tone(half(&p[4..]))],
            _ => [p[0]; 3],
        })
        .collect())
}

pub fn write_png(path: &std::path::Path, w: u32, h: u32, rgb: &[u8]) -> Result<(), Error> {
    let mut e = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path)?), w, h);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.write_header()?.write_image_data(rgb)?;
    Ok(())
}

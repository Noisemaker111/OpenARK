//! `difftest <dxbc files or dirs>...`: runs each game shader twice on the same GPU and
//! the same inputs, once as the original DXBC through D3D11 and once as our SPIR-V
//! through Vulkan, and compares every value it writes. This is the proof that the
//! translation computes what the game's shader computes, not just that it compiles.
//!
//! Compute shaders run one thread group. Pixel shaders draw one full-screen triangle
//! from a feeder vertex shader assembled to match the pixel shader's inputs; D3D11
//! runs it as DXBC and Vulkan runs our translation of it.
//!
//! Inputs are deterministic noise. Shaders with loops get only small integers (0-15)
//! so loop bounds stay small, and their Vulkan run has a loop guard: if any loop runs
//! past the guard the D3D11 run is skipped, because an endless shader would hang the
//! GPU and reset the display driver for everything running on the PC.
// The harness is one long run of FFI calls; marking each inside an unsafe fn adds noise.
#![allow(unsafe_op_in_unsafe_fn)]
mod dx;
mod vk;

use dxbc::sig::{self, Element};
use dxbc::spirv::{BindingKind, Translated, Ty};
use std::collections::BTreeMap;

/// Iterations one invocation may run across all its loops. Big enough for the
/// light-grid shader (up to 300 lights x 2 nested loops), small enough that a runaway
/// loop ends in milliseconds instead of hanging the GPU.
const LOOP_BUDGET: u32 = 1 << 16;

#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub w: u32,
    pub h: u32,
    pub d: u32,
    pub layers: u32,
}

pub struct Resource {
    pub kind: BindingKind,
    pub binding: u32,
    pub slot: u32,
    pub dim: u32,
    pub ty: Ty,
    pub shape: Shape,
    pub data: Vec<u32>,
    pub writable: bool,
    pub comparison: bool,
    /// 4 for RGBA32 texels, 1 for R32 (UAVs the shader loads from or uses atomically).
    pub components: u32,
}

/// A pixel shader draw: render target size, the targets the shader writes (slot,
/// type), and whether it writes depth.
pub struct Draw {
    pub w: u32,
    pub h: u32,
    pub targets: Vec<(u32, Ty)>,
    pub depth: bool,
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }
    fn value(&mut self, ty: Ty, small: bool) -> u32 {
        let r = self.next();
        match (ty, small) {
            (Ty::F, true) => ((r % 16) as f32).to_bits(),
            (Ty::F, false) => ((r % 10_000) as f32 / 1250.0 - 4.0).to_bits(),
            (_, true) => r % 16,
            (_, false) => r % 256,
        }
    }
}

fn shape(dim: u32) -> Shape {
    let s = |w, h, d, layers| Shape { w, h, d, layers };
    match dim {
        1 => s(1024, 1, 1, 1),
        2 => s(64, 1, 1, 1),
        5 => s(8, 8, 8, 1),
        4 => s(16, 16, 1, 1),
        9 => s(16, 16, 1, 3),
        6 => s(16, 16, 1, 6),
        10 => s(16, 16, 1, 12),
        8 => s(32, 32, 1, 4),
        _ => s(32, 32, 1, 1),
    }
}

/// How inputs are made, tried in this order until the shader's loops end. Constant
/// buffers mix floats and integers word by word (`Mixed`); a float's bits read as an
/// integer loop bound are huge, so the next try has integer-only constant buffers
/// (whose words read as floats are denormals, an odd input but a finite one); the last
/// gives every other resource one value throughout, for loops that walk ranges read
/// from their inputs (start, end), where noise makes end < start and the loop endless
/// on D3D11 too.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Inputs {
    Mixed,
    IntConstants,
    Uniform,
}

fn resources(t: &Translated, small: bool, seed: u64, mode: Inputs) -> Vec<Resource> {
    let mut rng = Rng(seed | 1);
    t.bindings
        .iter()
        .filter(|b| b.binding != dxbc::spirv::BINDING_LOOP_GUARD && b.binding != dxbc::spirv::BINDING_CAPTURE)
        .map(|b| {
            let sh = shape(b.dim);
            let uav = matches!(b.kind, BindingKind::StorageImage | BindingKind::StorageTexelBuffer);
            let one = uav && b.access & (dxbc::spirv::ACCESS_READ | dxbc::spirv::ACCESS_ATOMIC) != 0;
            let components = if one { 1 } else { 4 };
            let words = match b.kind {
                BindingKind::UniformBuffer => (b.size.max(1) * 4) as usize,
                BindingKind::Sampler => 0,
                BindingKind::StorageBuffer => 4096,
                _ => (sh.w * sh.h * sh.d * sh.layers * components) as usize,
            };
            let one_value = rng.value(b.ty, small);
            let data = (0..words)
                .map(|k| {
                    if mode == Inputs::Uniform && b.kind != BindingKind::UniformBuffer {
                        return one_value;
                    }
                    let ty = if b.kind == BindingKind::UniformBuffer {
                        // Each word gets the kind of value the shader reads it as; words
                        // read both ways or only moved alternate.
                        let (f, i) = t.constant_types.get(&(b.slot, k as u32 / 4)).copied().unwrap_or_default();
                        let bit = 1u8 << (k % 4);
                        let float = match (f & bit != 0, i & bit != 0) {
                            (true, false) => true,
                            (false, true) => false,
                            _ => k % 2 == 0,
                        };
                        if float && mode == Inputs::Mixed { Ty::F } else { Ty::U }
                    } else {
                        b.ty
                    };
                    rng.value(ty, small)
                })
                .collect();
            Resource {
                kind: b.kind,
                binding: b.binding,
                slot: b.slot,
                dim: b.dim,
                ty: b.ty,
                shape: sh,
                data,
                writable: uav,
                comparison: b.kind == BindingKind::Sampler && b.dim == 1,
                components,
            }
        })
        .collect()
}

#[derive(Default, Debug)]
struct Tally {
    order_dependent: usize,
    exact: usize,
    close: usize,
    differ: usize,
}

impl Tally {
    fn add(&mut self, o: &Tally) {
        self.order_dependent += o.order_dependent;
        self.exact += o.exact;
        self.close += o.close;
        self.differ += o.differ;
    }
}

fn compare(a: &[u32], b: &[u32], ty: Ty, t: &mut Tally) -> Option<(usize, u32, u32)> {
    let mut first = None;
    for (k, (&x, &y)) in a.iter().zip(b).enumerate() {
        if x == y {
            t.exact += 1;
            continue;
        }
        let (fx, fy) = (f32::from_bits(x), f32::from_bits(y));
        // A float NaN is the same value whatever its sign and payload bits; GPUs and
        // compilers pick different ones (D3D folds to 0xffc00000, NVIDIA's Vulkan
        // writes 0x7fffffff).
        if ty == Ty::F && fx.is_nan() && fy.is_nan() {
            t.exact += 1;
            continue;
        }
        if ty == Ty::F && fx.is_finite() && fy.is_finite() && (fx - fy).abs() <= 1e-3 * fx.abs().max(fy.abs()).max(1.0) {
            t.close += 1;
            continue;
        }
        t.differ += 1;
        first.get_or_insert((k, x, y));
    }
    first
}

/// Compares one output across a D3D11 run and its rerun and a Vulkan run and its
/// rerun, leaving out words that change between runs of the same API (threads racing
/// for an atomic counter or writing the same address: the winner is up to the GPU).
fn compare_stable(name: &str, what: &str, dx: &[u32], dx_again: Option<&[u32]>, vk: &[u32], vk_again: Option<&[u32]>, ty: Ty, total: &mut Tally) -> bool {
    let steady = |a: &[u32], b: Option<&[u32]>| -> Vec<bool> {
        match b {
            Some(b) => a.iter().zip(b).map(|(x, y)| x == y).collect(),
            None => vec![true; a.len()],
        }
    };
    let stable: Vec<bool> = steady(dx, dx_again).iter().zip(steady(vk, vk_again)).map(|(a, b)| *a && b).collect();
    let mut t = Tally { order_dependent: stable.iter().filter(|s| !**s).count(), ..Default::default() };
    let a: Vec<u32> = dx.iter().zip(&stable).map(|(v, s)| if *s { *v } else { 0 }).collect();
    let b: Vec<u32> = vk.iter().zip(&stable).map(|(v, s)| if *s { *v } else { 0 }).collect();
    let first = compare(&a, &b, ty, &mut t);
    if let Some((i, x, y)) = first {
        eprintln!("{name}: {what} word {i}: d3d11 {x:#010x} vulkan {y:#010x} ({} differ)", t.differ);
        if std::env::var_os("DIFFTEST_SHOW").is_some() {
            let at = i / 4 * 4;
            eprintln!("  d3d11  {:x?}\n  vulkan {:x?}", &dx[at..(at + 8).min(dx.len())], &vk[at..(at + 8).min(vk.len())]);
        }
    }
    total.add(&t);
    first.is_none()
}

/// System values the rasterizer makes for a pixel shader: the feeder never writes them.
fn rasterizer_made(e: &Element) -> bool {
    matches!(e.system_value, sig::sv::IS_FRONT_FACE | sig::sv::SAMPLE_INDEX | sig::sv::PRIMITIVE_ID | sig::sv::COVERAGE | sig::sv::RENDER_TARGET_ARRAY_INDEX | sig::sv::VIEWPORT_ARRAY_INDEX)
}

/// Assembles the feeder vertex shader as DXBC: its output signature is the pixel
/// shader's input signature copied element for element (same names, registers and
/// masks, so the two link by construction), plus SV_Position if the pixel shader does
/// not read it. Floats vary linearly across the screen (so interpolation and
/// derivatives are exercised) at off-grid values; integers are constant per triangle.
const TEMP: u32 = 0;
const INPUT: u32 = 1;
const OUTPUT: u32 = 2;

// Operand and instruction tokens, for the small shaders the harness assembles itself.
fn masked(ty: u32, reg: u32, mask: u8) -> [u32; 2] {
    [2 | (mask as u32) << 4 | ty << 12 | 1 << 20, reg]
}
fn swz(ty: u32, reg: u32, s: [u32; 4]) -> [u32; 2] {
    [2 | 1 << 2 | (s[0] | s[1] << 2 | s[2] << 4 | s[3] << 6) << 4 | ty << 12 | 1 << 20, reg]
}
fn imm(v: [u32; 4]) -> [u32; 5] {
    [2 | 4 << 12, v[0], v[1], v[2], v[3]]
}
fn ins(op: u32, parts: &[&[u32]]) -> Vec<u32> {
    let body: Vec<u32> = parts.concat();
    let mut v = vec![op | ((body.len() as u32 + 1) << 24)];
    v.extend(body);
    v
}

/// Shaders that fill a multisampled texture the same way on both APIs: the feeder's
/// full-screen triangle, whose values vary across the screen, into a pixel shader run
/// once per sample (`linear_sample` input), so each sample of a pixel holds its own
/// value. Integer textures get value * 64 converted. `layer` changes the feeder's
/// coefficients, so array layers differ too. Returns (vertex, pixel) DXBC.
pub fn ms_fill(ty: Ty, layer: u32) -> (Vec<u8>, Vec<u8>) {
    let tex = Element { name: "TEXCOORD".into(), index: 0, system_value: 0, component_type: 3, register: 0, mask: 0xf, stream: 0 };
    let vs = feeder(std::slice::from_ref(&tex), 0x5eed_0000 + layer as u64);
    let mut code = vec![];
    code.extend(ins(0x62 | 6 << 11, &[&masked(INPUT, 0, 0xf)])); // dcl_input_ps linear_sample v0
    code.extend(ins(0x65, &[&masked(OUTPUT, 0, 0xf)])); // dcl_output o0
    if ty == Ty::F {
        code.extend(ins(0x36, &[&masked(OUTPUT, 0, 0xf), &swz(INPUT, 0, [0, 1, 2, 3])]));
    } else {
        code.extend(ins(0x68, &[&[1]])); // dcl_temps 1
        code.extend(ins(0x38, &[&masked(TEMP, 0, 0xf), &swz(INPUT, 0, [0, 1, 2, 3]), &imm([64f32.to_bits(); 4])]));
        let convert = if ty == Ty::U { 0x1c } else { 0x1b }; // ftou / ftoi
        code.extend(ins(convert, &[&masked(OUTPUT, 0, 0xf), &swz(TEMP, 0, [0, 1, 2, 3])]));
    }
    code.push(0x3e | 1 << 24); // ret
    let mut shex = vec![0x0000_0050u32, code.len() as u32 + 2];
    shex.extend(code);
    let ct = match ty {
        Ty::U => 1,
        Ty::I => 2,
        Ty::F => 3,
    };
    let target = Element { name: "SV_Target".into(), index: 0, system_value: sig::sv::TARGET, component_type: ct, register: 0, mask: 0xf, stream: 0 };
    let ps = dxbc::patch::build(&[
        (*b"ISGN", sig::write(&[(tex, 0xf)])),
        (*b"OSGN", sig::write(&[(target, 0)])),
        (*b"SHEX", shex.iter().flat_map(|w| w.to_le_bytes()).collect()),
    ]);
    (vs, ps)
}

fn feeder(inputs: &[Element], seed: u64) -> Vec<u8> {
    let f = |x: f32| x.to_bits();
    let mut rng = Rng(seed | 1);
    let mut outs: Vec<Element> = inputs.iter().filter(|e| !rasterizer_made(e)).cloned().collect();
    if !outs.iter().any(|e| e.system_value == sig::sv::POSITION) {
        let reg = outs.iter().map(|e| e.register + 1).max().unwrap_or(0);
        outs.push(Element { name: "SV_Position".into(), index: 0, system_value: sig::sv::POSITION, component_type: 3, register: reg, mask: 0xf, stream: 0 });
    }
    let mut code = vec![];
    code.extend(ins(0x60, &[&masked(INPUT, 0, 1), &[sig::sv::VERTEX_ID]])); // dcl_input_sgv v0.x, vertex_id
    for e in &outs {
        if e.system_value == 0 {
            code.extend(ins(0x65, &[&masked(OUTPUT, e.register, e.mask)]));
        } else {
            code.extend(ins(0x67, &[&masked(OUTPUT, e.register, e.mask), &[e.system_value]]));
        }
    }
    code.extend(ins(0x68, &[&[2]])); // dcl_temps 2
    // p = (id == 1 ? 3 : -1, id == 2 ? 3 : -1): one triangle covering the screen.
    code.extend(ins(0x20, &[&masked(TEMP, 0, 3), &swz(INPUT, 0, [0; 4]), &imm([1, 2, 0, 0])]));
    code.extend(ins(0x37, &[&masked(TEMP, 0, 3), &swz(TEMP, 0, [0, 1, 0, 0]), &imm([f(3.0); 4]), &imm([f(-1.0); 4])]));
    for e in &outs {
        let o = masked(OUTPUT, e.register, e.mask);
        if e.system_value == sig::sv::POSITION {
            code.extend(ins(0x36, &[&masked(OUTPUT, e.register, 3), &swz(TEMP, 0, [0, 1, 0, 1])]));
            code.extend(ins(0x36, &[&masked(OUTPUT, e.register, 0xc), &imm([0, 0, f(0.5), f(1.0)])]));
        } else if e.component_type == 3 {
            let mut base = [0; 4];
            let mut kx = [0; 4];
            let mut ky = [0; 4];
            for k in 0..4 {
                let r = rng.next();
                // Pixel centres sit on a 1/16 grid; round coefficients would put texture
                // coordinates exactly on texel edges, where the last bit of
                // interpolation picks the texel.
                base[k] = f((r % 800) as f32 / 100.0 + 0.003_17);
                kx[k] = f(((r >> 8) % 400) as f32 / 100.0 - 2.0 + 0.000_71);
                ky[k] = f(((r >> 16) % 400) as f32 / 100.0 - 2.0 + 0.000_53);
            }
            code.extend(ins(0x32, &[&masked(TEMP, 1, 0xf), &swz(TEMP, 0, [0; 4]), &imm(kx), &imm(base)]));
            code.extend(ins(0x32, &[&o, &swz(TEMP, 0, [1; 4]), &imm(ky), &swz(TEMP, 1, [0, 1, 2, 3])]));
        } else {
            let v = [0u32; 4].map(|_| rng.next() % 16);
            code.extend(ins(0x36, &[&o, &imm(v)]));
        }
    }
    code.push(0x3e | 1 << 24); // ret
    let mut shex = vec![0x0001_0050u32, code.len() as u32 + 2];
    shex.extend(code);
    let vid = Element { name: "SV_VertexID".into(), index: 0, system_value: sig::sv::VERTEX_ID, component_type: 1, register: 0, mask: 1, stream: 0 };
    let out_rw: Vec<(Element, u8)> = outs.into_iter().map(|e| (e, 0)).collect();
    dxbc::patch::build(&[
        (*b"ISGN", sig::write(&[(vid, 1)])),
        (*b"OSGN", sig::write(&out_rw)),
        (*b"SHEX", shex.iter().flat_map(|w| w.to_le_bytes()).collect()),
    ])
}

struct Ctx<'a> {
    vk: &'a vk::Vk,
    dx: &'a dx::Dx,
    probe: Option<usize>,
    /// `--cut`: only o0 holds the register under test; outputs the cut skipped are
    /// left unwritten, which D3D11 and Vulkan fill differently (w reads 1.0 vs 0).
    cut: bool,
    values: Tally,
}

enum Attempt {
    /// A loop ran past the guard on Vulkan, so D3D11 was not run.
    Guard,
    Compared { same: bool, tally: Tally },
}

/// Runs one shader over both passes. The small pass tries each kind of `Inputs` in
/// turn until one both terminates and matches (a shader whose integer inputs get
/// float bits can index out of bounds, which D3D11 leaves undefined); the wide pass,
/// only for loop-free shaders, uses mixed inputs alone. The verdict names the
/// simplest inputs it took.
fn check(c: &mut Ctx, has_loops: bool, mut attempt: impl FnMut(&mut Ctx, bool, Inputs) -> Result<Attempt, String>) -> Result<&'static str, String> {
    let mut result = "same";
    for small in [true, false] {
        if !small && has_loops {
            break;
        }
        let modes = [Inputs::Mixed, Inputs::IntConstants, Inputs::Uniform];
        let mut outcome = None;
        for mode in modes {
            match attempt(c, small, mode)? {
                Attempt::Guard => continue,
                Attempt::Compared { same: true, tally } => {
                    c.values.add(&tally);
                    outcome = Some(Ok(mode));
                    break;
                }
                Attempt::Compared { same: false, tally } => {
                    if outcome.is_none() {
                        outcome = Some(Err(tally));
                    }
                }
            }
        }
        match outcome {
            None => return Ok("loop guard hit (D3D11 run skipped)"),
            Some(Err(tally)) => {
                c.values.add(&tally);
                return Ok("differs");
            }
            Some(Ok(Inputs::Mixed)) => {}
            Some(Ok(Inputs::IntConstants)) => result = "same on integer-only constants",
            Some(Ok(Inputs::Uniform)) => result = "same on uniform inputs (noise makes its loops endless)",
        }
    }
    Ok(result)
}

fn check_compute(c: &mut Ctx, name: &str, blob: &[u8], t: &Translated, has_loops: bool) -> Result<&'static str, String> {
    check(c, has_loops, |c, small, mode| {
        let res = resources(t, small, dxbc::hash(blob) ^ small as u64, mode);
        let (vk_out, guard) = c.vk.run_compute(t, &res)?;
        if guard > 0 {
            return Ok(Attempt::Guard);
        }
        let dx_out = c.dx.run_compute(blob, &res).map_err(|e| format!("d3d11 harness gap: {e}"))?;
        let dx_again = c.dx.run_compute(blob, &res).unwrap_or_default();
        let vk_again = c.vk.run_compute(t, &res).map(|x| x.0).unwrap_or_default();
        let mut tally = Tally::default();
        let mut same = true;
        let label = format!("{name} ({mode:?})");
        for (k, (a, b)) in vk_out.iter().zip(&dx_out).enumerate() {
            if let (Some(a), Some(b)) = (a, b) {
                let again = dx_again.get(k).and_then(|x| x.as_deref());
                let a2 = vk_again.get(k).and_then(|x| x.as_deref());
                same &= compare_stable(&label, &format!("u{}", res[k].slot), b, again, a, a2, res[k].ty, &mut tally);
            }
        }
        Ok(Attempt::Compared { same, tally })
    })
}

fn check_pixel(c: &mut Ctx, name: &str, blob: &[u8], t: &Translated, has_loops: bool) -> Result<&'static str, String> {
    let sigs = sig::read(blob);
    let vs_blob = feeder(&sigs.inputs, dxbc::hash(blob));
    let vs = dxbc::spirv::translate(&vs_blob).map_err(|e| format!("feeder translate: {}", e.0))?;
    let draw = Draw {
        w: 16,
        h: 16,
        targets: t.outputs.clone(),
        depth: sigs.outputs.iter().any(|e| e.name.to_ascii_uppercase().starts_with("SV_DEPTH")),
    };
    check(c, has_loops, |c, small, mode| {
        let res = resources(t, small, dxbc::hash(blob) ^ small as u64, mode);
        let (vk_out, vk_rt, vk_depth, guard) = c.vk.run_pixel(&vs, t, &res, &draw)?;
        if guard > 0 {
            return Ok(Attempt::Guard);
        }
        let (dx_out, dx_rt, dx_depth) = c.dx.run_pixel(&vs_blob, blob, &res, &draw).map_err(|e| format!("d3d11 harness gap: {e}"))?;
        let again = c.dx.run_pixel(&vs_blob, blob, &res, &draw).ok();
        let vk_again = c.vk.run_pixel(&vs, t, &res, &draw).ok();
        let mut tally = Tally::default();
        let mut same = true;
        let label = format!("{name} ({mode:?})");
        for (k, (a, b)) in vk_out.iter().zip(&dx_out).enumerate() {
            if let (Some(a), Some(b)) = (a, b) {
                let b2 = again.as_ref().and_then(|x| x.0.get(k)).and_then(|x| x.as_deref());
                let a2 = vk_again.as_ref().and_then(|x| x.0.get(k)).and_then(|x| x.as_deref());
                same &= compare_stable(&label, &format!("u{}", res[k].slot), b, b2, a, a2, res[k].ty, &mut tally);
            }
        }
        for (k, (a, b)) in vk_rt.iter().zip(&dx_rt).enumerate() {
            // Components the shader does not output are undefined on both APIs (the
            // game masks them off with its blend state), so only declared ones count.
            let slot = draw.targets[k].0;
            let mask = sigs.outputs.iter().filter(|e| e.register == slot).fold(0u8, |m, e| m | e.mask);
            let keep = |v: &[u32]| -> Vec<u32> { v.iter().enumerate().map(|(i, x)| if mask & (1 << (i % 4)) != 0 { *x } else { 0 }).collect() };
            let b2 = again.as_ref().and_then(|x| x.1.get(k)).map(|x| keep(x));
            let a2 = vk_again.as_ref().and_then(|x| x.1.get(k)).map(|x| keep(x));
            same &= compare_stable(&label, &format!("o{slot}"), &keep(b), b2.as_deref(), &keep(a), a2.as_deref(), draw.targets[k].1, &mut tally);
        }
        if let (Some(a), Some(b)) = (&vk_depth, &dx_depth) {
            same &= compare_stable(&label, "oDepth", b, None, a, None, Ty::F, &mut tally);
        }
        Ok(Attempt::Compared { same, tally })
    })
}

/// Vertex shaders: 64 vertices of noise through the shader as a point list; D3D11
/// streams the outputs out, Vulkan captures them (translator test option), and every
/// output component is compared.
fn check_vertex(c: &mut Ctx, name: &str, blob: &[u8], t: &Translated, has_loops: bool, test_instanced: bool) -> Result<&'static str, String> {
    let sigs = sig::read(blob);
    let count = 64u32;
    let regs_in = sigs.inputs.iter().filter(|e| e.system_value == 0).map(|e| e.vertex_location() + 1).max().unwrap_or(0);
    let regs_out = sigs.outputs.iter().filter(|e| e.register != u32::MAX).map(|e| e.register + 1).max().unwrap_or(0);
    let inst_slot = if test_instanced { t.instanced_primitive_slot } else { None };
    let instances = if inst_slot.is_some() { 4u32 } else { 1u32 };
    check(c, has_loops, |c, small, mode| {
        let seed = dxbc::hash(blob) ^ small as u64;
        let mut vk_res = resources(t, small, seed, mode);
        let mut rng = Rng(seed.rotate_left(17) | 1);
        let mut vertices = vec![0u32; (count * regs_in * 4) as usize];
        for v in 0..count {
            for e in sigs.inputs.iter().filter(|e| e.system_value == 0) {
                let ty = match e.component_type { 1 => Ty::U, 2 => Ty::I, _ => Ty::F };
                for k in 0..4 {
                    vertices[((v * regs_in + e.vertex_location()) * 4 + k) as usize] = rng.value(ty, small);
                }
            }
        }
        // When testing automatic GPU instancing, pack 4 distinct 272-byte Primitive buffers
        // into the single Vulkan uniform buffer and compare each instance against its own D3D11 draw.
        let mut per_inst_prim: Vec<Vec<u32>> = Vec::new();
        let prim_res_idx = inst_slot.and_then(|s| vk_res.iter().position(|r| r.kind == BindingKind::UniformBuffer && r.slot == s));
        if let Some(idx) = prim_res_idx {
            let stride_words = (dxbc::spirv::PRIMITIVE_UB_VEC4S * 4) as usize;
            let mut packed_ub = Vec::with_capacity(stride_words * instances as usize);
            for inst in 0..instances {
                let r_i = resources(t, small, seed ^ ((inst as u64 + 1) * 0x9e37_79b9_7f4a_7c15), mode);
                let mut slice = r_i[idx].data.clone();
                slice.resize(stride_words, 0);
                packed_ub.extend_from_slice(&slice);
                per_inst_prim.push(slice);
            }
            vk_res[idx].data = packed_ub;
        }
        let mut tally = Tally::default();
        let mut same = true;
        let ty = if sigs.outputs.iter().all(|e| e.component_type == 3) { Ty::F } else { Ty::U };
        for inst in 0..instances {
            let (vk_out, cap, guard) = c.vk.run_vertex(t, &vk_res, &vertices, regs_in, count, regs_out, inst)?;
            if guard > 0 {
                return Ok(Attempt::Guard);
            }
            let mut dx_res_owned;
            let dx_res = if let Some(idx) = prim_res_idx {
                dx_res_owned = vk_res.iter().map(|r| Resource { data: r.data.clone(), ..*r }).collect::<Vec<_>>();
                dx_res_owned[idx].data = per_inst_prim[inst as usize].clone();
                &dx_res_owned[..]
            } else {
                &vk_res[..]
            };
            let (dx_out, streamed) = c.dx.run_vertex(blob, dx_res, &vertices, regs_in, count, &sigs.inputs, &sigs.outputs).map_err(|e| format!("d3d11 harness gap: {e}"))?;
            let again = if inst == 0 { c.dx.run_vertex(blob, dx_res, &vertices, regs_in, count, &sigs.inputs, &sigs.outputs).ok() } else { None };
            let packed: Vec<u32> = (0..count)
                .flat_map(|v| {
                    let cap = &cap;
                    sigs.outputs.iter().flat_map(move |e| {
                        let lo = e.mask.trailing_zeros();
                        (lo..lo + e.mask.count_ones()).map(move |k| cap.get(((v * regs_out + e.register) * 4 + k) as usize).copied().unwrap_or(0))
                    })
                })
                .collect();
            let o0: Vec<bool> = (0..count).flat_map(|_| sigs.outputs.iter().flat_map(|e| std::iter::repeat_n(e.register == 0, e.mask.count_ones() as usize))).collect();
            let keep = |w: &[u32]| -> Vec<u32> { if c.cut { w.iter().zip(&o0).filter(|x| *x.1).map(|x| *x.0).collect() } else { w.to_vec() } };
            let (streamed, packed) = (keep(&streamed), keep(&packed));
            let again_streamed = again.as_ref().map(|x| keep(&x.1));
            let label = format!("{name} ({mode:?} inst={inst})");
            same &= compare_stable(&label, "outputs", &streamed, again_streamed.as_deref(), &packed, None, ty, &mut tally);
            for (k, (a, b)) in vk_out.iter().zip(&dx_out).enumerate() {
                if let (Some(a), Some(b)) = (a, b) {
                    let b2 = again.as_ref().and_then(|x| x.0.get(k)).and_then(|x| x.as_deref());
                    same &= compare_stable(&label, &format!("u{}", dx_res[k].slot), b, b2, a, None, dx_res[k].ty, &mut tally);
                }
            }
        }
        Ok(Attempt::Compared { same, tally })
    })
}


fn main() {
    // `--only <hash>` runs one shader: the smallest run that reproduces a problem.
    // `--stage ps|cs` limits the run to one kind. `--feeder` writes the feeder vertex shader to <hash>.feeder.dxbc.
    let mut paths = vec![];
    let mut only: Option<String> = None;
    let mut probe: Option<usize> = None;
    let mut stage: Option<usize> = None;
    let mut show_feeder = false;
    let mut instanced = false;
    let mut cut: Option<(usize, u32)> = None;
    let mut sample = 1u64;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--probe" => probe = args.next().and_then(|v| v.parse().ok()),
            "--only" => only = args.next(),
            "--stage" => stage = args.next().map(|s| match s.as_str() { "ps" => 0, "vs" => 1, _ => 5 }),
            "--feeder" => show_feeder = true,
            "--instanced" => instanced = true,
            // `--sample 20`: only shaders whose hash is a multiple of 20, a fixed 1-in-20
            // slice of a big corpus (the whole game holds 271,200 shaders).
            "--sample" => sample = args.next().and_then(|v| v.parse().ok()).unwrap_or(1).max(1),
            // `--cut 70:2`: stop each shader after instruction 70 and output r2 to o0
            // on both APIs, to find the first instruction where they disagree.
            "--cut" => {
                cut = args.next().and_then(|v| {
                    let (k, r) = v.split_once(':')?;
                    Some((k.parse().ok()?, r.parse().ok()?))
                })
            }
            _ => paths.push(a),
        }
    }
    // DIFFTEST_TRACE names each shader before it runs, to find one that crashes the process.
    let trace = std::env::var_os("DIFFTEST_TRACE").is_some();
    let vk = vk::Vk::new();
    let dx = dx::Dx::new();
    let mut c = Ctx { vk: &vk, dx: &dx, probe, cut: cut.is_some(), values: Tally::default() };
    let mut verdict: BTreeMap<(usize, String), Vec<String>> = BTreeMap::new();
    dxbc::each_shader(&paths, |hash, blob| {
        if hash % sample != 0 {
            return;
        }
        let Some(prog) = dxbc::program(blob) else { return };
        if !matches!(prog.stage, 0 | 1 | 5) || stage.is_some_and(|s| s != prog.stage) {
            return;
        }
        let name = format!("{hash:016x}");
        if only.as_ref().is_some_and(|o| *o != name) {
            return;
        }
        let cut_blob;
        let blob = match cut {
            Some((k, r)) => {
                cut_blob = dxbc::patch::cut(blob, k, r).expect("cut point past the end");
                &cut_blob[..]
            }
            None => blob,
        };
        if show_feeder && prog.stage == 0 {
            std::fs::write(format!("{name}.feeder.dxbc"), feeder(&sig::read(blob).inputs, dxbc::hash(blob))).unwrap();
        }
        if trace {
            eprintln!("> {name} stage {}", prog.stage);
        }
        let has_loops = prog.instructions().any(|i| i.opcode == 48);
        let opts = dxbc::spirv::Options {
            loop_guard: Some(LOOP_BUDGET),
            probe: c.probe,
            capture: prog.stage == 1,
            instance_primitive_ub: instanced && prog.stage == 1,
            exclude_cb_mask: 1, // exclude cb0 ($Globals) in standalone raw-DXBC difftest
            ..Default::default()
        };
        let r = match dxbc::spirv::translate_with(blob, opts) {
            Err(e) => Err(format!("not translated: {}", e.0)),
            Ok(t) if prog.stage == 5 => check_compute(&mut c, &name, blob, &t, has_loops),
            Ok(t) if prog.stage == 1 => {
                if instanced && t.instanced_primitive_slot.is_none() {
                    return;
                }
                check_vertex(&mut c, &name, blob, &t, has_loops, instanced)
            }
            Ok(t) => check_pixel(&mut c, &name, blob, &t, has_loops),
        };
        let r = match r {
            Ok(v) => v.to_string(),
            Err(e) if e.contains("DEVICE_LOST") => {
                // A lost device means the GPU faulted: stop, never keep going.
                println!("stopped: GPU fault on {name}: {e}");
                std::process::exit(2);
            }
            Err(e) => {
                eprintln!("{name}: {e}");
                e.split(':').next().unwrap_or(&e).to_string()
            }
        };
        verdict.entry((prog.stage, r)).or_default().push(name);
    });
    for s in [5, 0, 1] {
        if !verdict.keys().any(|k| k.0 == s) {
            continue;
        }
        println!("{} shaders:", ["pixel", "vertex", "", "", "", "compute"][s]);
        for ((st, k), v) in &verdict {
            if *st != s {
                continue;
            }
            println!("  {k}: {}", v.len());
            if k != "same" {
                println!("    {}", v.iter().take(12).cloned().collect::<Vec<_>>().join(" "));
            }
        }
    }
    let v = &c.values;
    println!(
        "values written: {} identical, {} within 1e-3, {} different, {} depend on thread order (left out)",
        v.exact, v.close, v.differ, v.order_dependent
    );
}

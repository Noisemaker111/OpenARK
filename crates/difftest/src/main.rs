//! `difftest <dxbc files or dirs>...`: runs each game shader twice on the same GPU and
//! the same inputs, once as the original DXBC through D3D11 and once as our SPIR-V
//! through Vulkan, and compares every value it writes. This is the proof that the
//! translation computes what the game's shader computes, not just that it compiles.
//!
//! Inputs are deterministic noise. Shaders with loops get only small integers (0-15)
//! so loop bounds stay small, and their Vulkan run has a loop guard: if any loop runs
//! past the guard the D3D11 run is skipped, because an endless shader would hang the
//! GPU and reset the display driver for everything running on the PC.
/// Iterations one invocation may run across all its loops. Big enough for the
/// light-grid shader (up to 300 lights x 2 nested loops), small enough that a runaway
/// loop ends in milliseconds instead of hanging the GPU.
const LOOP_BUDGET: u32 = 1 << 16;
mod dx;
mod vk;

use dxbc::spirv::{BindingKind, Ty};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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
    match dim {
        1 => Shape {
            w: 1024,
            h: 1,
            d: 1,
            layers: 1,
        },
        2 => Shape {
            w: 64,
            h: 1,
            d: 1,
            layers: 1,
        },
        5 => Shape {
            w: 8,
            h: 8,
            d: 8,
            layers: 1,
        },
        6 => Shape {
            w: 16,
            h: 16,
            d: 1,
            layers: 6,
        },
        10 => Shape {
            w: 16,
            h: 16,
            d: 1,
            layers: 12,
        },
        8 => Shape {
            w: 32,
            h: 32,
            d: 1,
            layers: 4,
        },
        _ => Shape {
            w: 32,
            h: 32,
            d: 1,
            layers: 1,
        },
    }
}

fn resources(t: &dxbc::spirv::Translated, small: bool, seed: u64, uniform: bool) -> Vec<Resource> {
    let mut rng = Rng(seed | 1);
    t.bindings
        .iter()
        .filter(|b| b.binding != dxbc::spirv::BINDING_LOOP_GUARD)
        .map(|b| {
            let sh = shape(b.dim);
            let uav = matches!(
                b.kind,
                BindingKind::StorageImage | BindingKind::StorageTexelBuffer
            );
            let one =
                uav && b.access & (dxbc::spirv::ACCESS_READ | dxbc::spirv::ACCESS_ATOMIC) != 0;
            let components = if one { 1 } else { 4 };
            let words = match b.kind {
                BindingKind::UniformBuffer => (b.size.max(1) * 4) as usize,
                BindingKind::Sampler => 0,
                BindingKind::StorageBuffer => 4096,
                _ => (sh.w * sh.h * sh.d * sh.layers * components) as usize,
            };
            // Uniform inputs: every word of a resource holds the same value. For shaders
            // whose loops walk ranges read from their inputs (start, end): noise makes
            // end < start, which loops forever on D3D11 as well.
            let one_value = rng.value(b.ty, small);
            let data = (0..words)
                .map(|k| {
                    if uniform && b.kind != BindingKind::UniformBuffer {
                        return one_value;
                    }
                    // Constant buffers mix floats and integers word by word, except in the
                    // small pass: a float's bits read as an integer loop bound are huge.
                    let ty = if b.kind == BindingKind::UniformBuffer {
                        if k % 2 == 0 && !small { Ty::F } else { Ty::U }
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
                writable: matches!(
                    b.kind,
                    BindingKind::StorageImage | BindingKind::StorageTexelBuffer
                ),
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

fn compare(a: &[u32], b: &[u32], ty: Ty, t: &mut Tally) -> Option<(usize, u32, u32)> {
    let mut first = None;
    for (k, (&x, &y)) in a.iter().zip(b).enumerate() {
        if x == y {
            t.exact += 1;
            continue;
        }
        let (fx, fy) = (f32::from_bits(x), f32::from_bits(y));
        if ty == Ty::F
            && fx.is_finite()
            && fy.is_finite()
            && (fx - fy).abs() <= 1e-3 * fx.abs().max(fy.abs()).max(1.0)
        {
            t.close += 1;
            continue;
        }
        t.differ += 1;
        first.get_or_insert((k, x, y));
    }
    first
}

fn files(p: &Path, out: &mut Vec<PathBuf>) {
    if p.is_dir() {
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            files(&e.path(), out);
        }
    } else {
        out.push(p.to_path_buf());
    }
}

fn main() {
    // `--only <hash>` runs one shader: the smallest run that reproduces a problem.
    let mut paths = vec![];
    let mut only: Option<String> = None;
    let mut probe: Option<usize> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--probe" {
            probe = args.next().and_then(|v| v.parse().ok());
            continue;
        }
        if a == "--only" {
            only = args.next();
            continue;
        }
        files(Path::new(&a), &mut paths);
    }
    let vk = vk::Vk::new();
    let dx = dx::Dx::new();
    let mut seen = std::collections::HashSet::new();
    let mut verdict: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut values = Tally::default();
    for p in &paths {
        let bytes = std::fs::read(p).unwrap();
        let mut at = 0;
        while let Some(i) = bytes[at..].windows(4).position(|w| w == b"DXBC") {
            let start = at + i;
            at = start + 4;
            let Some(len) = dxbc::container_len(&bytes[start..]) else {
                continue;
            };
            let blob = &bytes[start..start + len];
            at = start + len;
            if !seen.insert(blob.to_vec()) {
                continue;
            }
            let Some(prog) = dxbc::program(blob) else {
                continue;
            };
            if prog.stage != 5 {
                continue;
            }
            let h = blob.iter().fold(0xcbf29ce484222325u64, |h, &b| {
                (h ^ b as u64).wrapping_mul(0x100000001b3)
            });
            let name = format!("{h:016x}");
            if only.as_ref().is_some_and(|o| *o != name) {
                continue;
            }
            let has_loops = prog.instructions().any(|i| i.opcode == 48);
            let t = match dxbc::spirv::translate_with(
                blob,
                dxbc::spirv::Options {
                    loop_guard: Some(LOOP_BUDGET),
                    probe,
                },
            ) {
                Ok(t) => t,
                Err(e) => {
                    verdict
                        .entry(format!("not translated: {}", e.0))
                        .or_default()
                        .push(name);
                    continue;
                }
            };
            let mut result = "same";
            // Loop shaders: small integers only. Others: small integers, then wide values.
            for (pass, small) in [(0u64, true), (1, false)] {
                if pass == 1 && has_loops {
                    break;
                }
                let mut res = resources(&t, small, h ^ pass, false);
                let mut uniform = false;
                let (vk_out, guard) = loop {
                    let (out, guard) = match vk.run_compute(&t, &res) {
                        Ok(x) => x,
                        Err(e) => {
                            eprintln!("{name}: vulkan {e}");
                            if e.contains("DEVICE_LOST") {
                                // A lost device means the GPU faulted: stop, never keep going.
                                println!("stopped: GPU fault on {name}");
                                std::process::exit(2);
                            }
                            result = "vulkan error";
                            break (Vec::new(), 0);
                        }
                    };
                    if guard > 0 && !uniform {
                        uniform = true;
                        res = resources(&t, small, h ^ pass, true);
                        continue;
                    }
                    break (out, guard);
                };
                if result == "vulkan error" {
                    break;
                }
                if guard > 0 {
                    result = "loop guard hit (D3D11 run skipped)";
                    break;
                }
                if uniform {
                    result = "same on uniform inputs (noise makes its loops endless)";
                }
                let dx_out = match dx.run_compute(blob, &res) {
                    Ok(x) => x,
                    Err(e) => {
                        result = "d3d11 harness gap";
                        eprintln!("{name}: d3d11 {e}");
                        break;
                    }
                };
                // A second D3D11 run shows which words depend on thread order (atomic
                // counters handing out slots): those differ run to run on D3D11 itself
                // and are left out of the comparison.
                let dx_again = dx.run_compute(blob, &res).unwrap_or_default();
                for (k, (a, b)) in vk_out.iter().zip(&dx_out).enumerate() {
                    if let (Some(a), Some(b)) = (a, b) {
                        let mut tally = Tally::default();
                        let stable: Vec<bool> = match dx_again.get(k) {
                            Some(Some(b2)) => b.iter().zip(b2).map(|(x, y)| x == y).collect(),
                            _ => vec![true; b.len()],
                        };
                        let unstable = stable.iter().filter(|s| !**s).count();
                        values.order_dependent += unstable;
                        let a: Vec<u32> = a
                            .iter()
                            .zip(&stable)
                            .map(|(v, s)| if *s { *v } else { 0 })
                            .collect();
                        let b: Vec<u32> = b
                            .iter()
                            .zip(&stable)
                            .map(|(v, s)| if *s { *v } else { 0 })
                            .collect();
                        if let Some((i, x, y)) = compare(&b, &a, res[k].ty, &mut tally) {
                            eprintln!(
                                "{name}: u{} word {i}: d3d11 {x:#010x} vulkan {y:#010x} ({} differ)",
                                res[k].slot, tally.differ
                            );
                            result = "differs";
                        }
                        values.exact += tally.exact;
                        values.close += tally.close;
                        values.differ += tally.differ;
                    }
                }
            }
            verdict.entry(result.to_string()).or_default().push(name);
        }
    }
    println!("compute shaders:");
    for (k, v) in &verdict {
        println!("  {k}: {}", v.len());
        if k != "same" {
            println!("    {}", v.join(" "));
        }
    }
    println!(
        "values written: {} identical, {} within 1e-3, {} different, {} depend on thread order (left out)",
        values.exact, values.close, values.differ, values.order_dependent
    );
}

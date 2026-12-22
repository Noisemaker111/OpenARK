//! Changes to a recorded frame, to see what an idea saves (or could save at most) before building it in the game.
//! Each takes the frame's calls and gives back new ones; the picture is compared afterwards, so a change that is meant
//! to be invisible has to prove it.
use crate::measure::passes;
use crate::ops::{Op, Stage};
use crate::recording::Error;
use crate::scene::{Call, Scene};
use std::collections::HashMap;

pub const HELP: &str = "changes for --try (join several with +):
  repeats          leave out calls that set what is already set (same picture)
  no-pixels        draw everything into one pixel: what vertices, triangles and calls cost without shading
  no-copies        leave out copies and resolves: the most that removing them could save
  skip:<a>[-<b>]   leave out passes a to b of the --passes table: what they cost with everything overlapping
  only:<a>[-<b>]   leave out every other pass
  unseen:<a>[-<b>] leave out the draws of passes a to b with no pixel left at the end (on its own, not joined)
  reorder[:<n>]    the same triangles in an order that reuses the last n corners (32)
  no-shader:<hash> leave out the draws and dispatches that use this pixel or compute shader";

/// Moves work recorded on deferred contexts to where it is executed, so every call is on the immediate context in the
/// order the GPU sees it. `start` is the state the frame begins with.
pub fn inline(start: &[Op], calls: &[Call]) -> Vec<Call> {
    let mut open: HashMap<usize, Vec<Call>> = HashMap::new();
    let mut lists: HashMap<usize, Vec<Call>> = HashMap::new();
    let mut state: HashMap<Slot, Op> = HashMap::new();
    let mut track = |op: &Op| -> Vec<Op> {
        if matches!(op, Op::ClearState) {
            state.clear();
        }
        state.extend(slots(op).into_iter().flatten());
        // Only an executed list asks for the state itself.
        if matches!(op, Op::Flush) { state.values().cloned().collect() } else { vec![] }
    };
    start.iter().for_each(|op| drop(track(op)));
    let mut out = vec![];
    for c in calls {
        match &c.op {
            Op::Finish(list, _) => {
                lists.insert(*list, open.remove(&c.context).unwrap_or_default());
            }
            Op::Execute(list, restore) => {
                // A command list starts from cleared state; afterwards the context's own comes back, if asked for.
                let clear = Call { op: Op::ClearState, ..c.clone() };
                let mine = track(&Op::Flush);
                out.push(clear.clone());
                out.extend(lists.get(list).into_iter().flatten().map(|c| Call { context: 0, ..c.clone() }));
                out.push(clear);
                if *restore {
                    out.extend(mine.into_iter().filter(|op| !is_cleared(op)).map(|op| Call { op, ..c.clone() }));
                } else {
                    track(&Op::ClearState);
                }
            }
            _ if c.context != 0 => open.entry(c.context).or_default().push(c.clone()),
            op => {
                if slots(op).is_some() || matches!(op, Op::ClearState) {
                    track(op);
                }
                out.push(c.clone());
            }
        }
    }
    out
}

/// True for a single-slot call that sets nothing, which is what a cleared context already has.
fn is_cleared(op: &Op) -> bool {
    match op {
        Op::Shader(_, None) | Op::InputLayout(None) | Op::IndexBuffer(None, ..) | Op::Raster(None) | Op::DepthStencil(None, _) => true,
        Op::ConstantBuffers(_, _, v) => v[..] == [None],
        Op::Views(_, _, v) => v[..] == [None],
        Op::Samplers(_, _, v) => v[..] == [None],
        Op::VertexBuffers(_, v, ..) => v[..] == [None],
        _ => false,
    }
}

#[derive(PartialEq, Eq, Hash, Clone, Copy)]
enum Slot {
    Shader(Stage),
    Constants(Stage, u32),
    View(Stage, u32),
    Sampler(Stage, u32),
    Vertices(u32),
    Layout,
    Indices,
    Topology,
    Viewports,
    Scissors,
    Raster,
    Blend,
    Depth,
    Targets,
    Uavs,
}

/// The slots a state call sets, each with the value it gives that slot as a call of its own.
fn slots(op: &Op) -> Option<Vec<(Slot, Op)>> {
    fn each<T: Clone>(at: u32, v: &[T], f: impl Fn(u32, T) -> (Slot, Op)) -> Vec<(Slot, Op)> {
        v.iter().enumerate().map(|(i, x)| f(at + i as u32, x.clone())).collect()
    }
    Some(match op {
        Op::Shader(s, _) => vec![(Slot::Shader(*s), op.clone())],
        Op::ConstantBuffers(s, at, v) => each(*at, v, |i, x| (Slot::Constants(*s, i), Op::ConstantBuffers(*s, i, vec![x]))),
        Op::Views(s, at, v) => each(*at, v, |i, x| (Slot::View(*s, i), Op::Views(*s, i, vec![x]))),
        Op::Samplers(s, at, v) => each(*at, v, |i, x| (Slot::Sampler(*s, i), Op::Samplers(*s, i, vec![x]))),
        Op::VertexBuffers(at, v, st, of) => (0..v.len())
            .map(|i| (Slot::Vertices(at + i as u32), Op::VertexBuffers(at + i as u32, vec![v[i].clone()], vec![st[i]], vec![of[i]])))
            .collect(),
        Op::InputLayout(_) => vec![(Slot::Layout, op.clone())],
        Op::IndexBuffer(..) => vec![(Slot::Indices, op.clone())],
        Op::Topology(_) => vec![(Slot::Topology, op.clone())],
        Op::Viewports(_) => vec![(Slot::Viewports, op.clone())],
        Op::Scissors(_) => vec![(Slot::Scissors, op.clone())],
        Op::Raster(_) => vec![(Slot::Raster, op.clone())],
        Op::Blend(..) => vec![(Slot::Blend, op.clone())],
        Op::DepthStencil(..) => vec![(Slot::Depth, op.clone())],
        Op::Targets(..) | Op::TargetsAndUavs(..) => vec![(Slot::Targets, op.clone())],
        Op::CsUavs(..) => vec![(Slot::Uavs, op.clone())],
        _ => return None,
    })
}

fn without_repeats(calls: Vec<Call>) -> Vec<Call> {
    let mut now: HashMap<(usize, Slot), Op> = HashMap::new();
    calls
        .into_iter()
        .filter(|c| {
            // Binding an output unbinds the same resource as an input, so inputs are unknown afterwards.
            let outputs = matches!(c.op, Op::Targets(..) | Op::TargetsAndUavs(..) | Op::CsUavs(..) | Op::StreamOut(..));
            let repeat = match slots(&c.op) {
                Some(v) => {
                    let same = v.iter().all(|(s, x)| now.get(&(c.context, *s)) == Some(x));
                    now.extend(v.into_iter().map(|(s, x)| ((c.context, s), x)));
                    same
                }
                None => {
                    if matches!(c.op, Op::ClearState | Op::Finish(..) | Op::Execute(..)) {
                        now.clear();
                    }
                    false
                }
            };
            if outputs && !repeat {
                now.retain(|(_, s), _| !matches!(s, Slot::View(..)));
            }
            !repeat
        })
        .collect()
}

pub fn range(s: &str) -> Result<std::ops::RangeInclusive<usize>, Error> {
    let (a, b) = s.split_once('-').unwrap_or((s, s));
    Ok(a.parse()?..=b.parse()?)
}

/// Leaves out the work (never the state) of the calls `drop` names.
fn without_work(calls: Vec<Call>, mut drop: impl FnMut(usize, &Call) -> bool) -> Vec<Call> {
    calls.into_iter().enumerate().filter(|(i, c)| !(c.op.is_work() && drop(*i, c))).map(|(_, c)| c).collect()
}

/// Applies the changes `spec` names, in order.
pub fn apply(scene: &Scene, calls: &[Call], spec: &str) -> Result<Vec<Call>, Error> {
    let mut calls = calls.to_vec();
    for one in spec.split('+') {
        let (name, arg) = one.split_once(':').unwrap_or((one, ""));
        calls = match name {
            "repeats" => without_repeats(calls),
            "no-pixels" => {
                let shrink = |v: &Op| match v {
                    Op::Viewports(v) => Op::Viewports(v.iter().map(|v| windows::Win32::Graphics::Direct3D11::D3D11_VIEWPORT { Width: 1.0, Height: 1.0, ..*v }).collect()),
                    o => o.clone(),
                };
                calls.iter().map(|c| Call { op: shrink(&c.op), ..c.clone() }).collect()
            }
            "reorder" => crate::reorder::apply(scene, calls, if arg.is_empty() { 32 } else { arg.parse()? })?,
            "no-copies" => without_work(calls, |_, c| matches!(c.op, Op::Copy(..) | Op::CopyRegion(..) | Op::Resolve(..))),
            "skip" | "only" => {
                let (r, ps) = (range(arg)?, passes(&calls));
                let named = |i: usize| ps.iter().enumerate().any(|(n, p)| r.contains(&n) && (p.from..p.to).contains(&i));
                without_work(calls, |i, _| named(i) == (name == "skip"))
            }
            "no-shader" => {
                let hash = u64::from_str_radix(arg.trim_start_matches("0x"), 16)?;
                let ids: Vec<_> = scene.objects.shader_hash.iter().filter(|(_, h)| **h == hash).filter_map(|(id, _)| scene.objects.shaders.get(id)).collect();
                if ids.is_empty() {
                    return Err(format!("no shader {arg} in this frame").into());
                }
                let mut filter = crate::no_shader::NoShaderState::default();
                calls
                    .into_iter()
                    .filter(|c| match &c.op {
                        Op::Shader(Stage::Ps, x) => {
                            filter.set_ps(c.context, x.as_ref().is_some_and(|x| ids.contains(&x)));
                            true
                        }
                        Op::Shader(Stage::Cs, x) => {
                            filter.set_cs(c.context, x.as_ref().is_some_and(|x| ids.contains(&x)));
                            true
                        }
                        Op::ClearState => {
                            filter.clear_state(c.context);
                            true
                        }
                        op if op.is_draw() => !filter.should_drop(c.context, false),
                        Op::Dispatch(..) | Op::DispatchIndirect(..) => !filter.should_drop(c.context, true),
                        _ => true,
                    })
                    .collect()
            }
            _ => return Err(format!("unknown change {one}\n{HELP}").into()),
        };
    }
    Ok(calls)
}

//! Work in a recorded frame that never reaches the picture.
//!
//! [`reach`] draws everything a second time against the finished depth buffer and counts the pixels that are still in
//! front: a draw with none was hidden behind something else, or off the target. [`needless`] knows nothing about how
//! the frame is made: it leaves work out, and what the picture doesn't miss was not needed for it.
use crate::measure::{Pass, Runner, query, wait};
use crate::ops::{Op, Shader, Stage};
use crate::recording::Error;
use crate::scene::Call;
use std::collections::HashMap;
use windows::Win32::Graphics::Direct3D11::*;
use windows::core::Interface;

/// One draw that tests depth.
pub struct Reach {
    pub at: usize,
    pub vs: u64,
    pub ps: u64,
    /// Pixels of it in the finished depth buffer.
    pub seen: u64,
    pub triangles: u64,
    /// Tells one mesh from another: the index buffer it draws with.
    pub mesh: usize,
}

struct Tested {
    at: usize,
    /// Which stretch of its depth target's life (between clears) it draws into.
    life: usize,
    targets: Op,
    depth: Op,
    vs: Option<Shader>,
    ps: Option<Shader>,
    mesh: usize,
}
struct Life {
    view: ID3D11DepthStencilView,
    last: usize,
}

/// Every draw that tests depth, with the depth target it uses. `calls` must be on one context (`changes::inline`).
fn tested(start: &[Op], calls: &[Call]) -> (Vec<Tested>, Vec<Life>) {
    let (mut out, mut lives, mut now) = (vec![], Vec::<Life>::new(), HashMap::<usize, usize>::new());
    let (mut targets, mut depth, mut vs, mut ps) = (Op::ClearState, Op::ClearState, None, None);
    let mut mesh = 0;
    let resource = |v: &ID3D11DepthStencilView| unsafe { v.GetResource() }.map_or(0, |r| r.as_raw() as usize);
    for (at, op) in start.iter().map(|op| (usize::MAX, op)).chain(calls.iter().enumerate().map(|(i, c)| (i, &c.op))) {
        match op {
            Op::Targets(..) | Op::TargetsAndUavs(..) => targets = op.clone(),
            Op::DepthStencil(..) => depth = op.clone(),
            Op::Shader(Stage::Vs, s) => vs = s.clone(),
            Op::Shader(Stage::Ps, s) => ps = s.clone(),
            Op::IndexBuffer(b, ..) => mesh = b.as_ref().map_or(0, |b| b.as_raw() as usize),
            Op::ClearState => (targets, depth, vs, ps) = (Op::ClearState, Op::ClearState, None, None),
            Op::ClearDepth(v, ..) => drop(now.remove(&resource(v))),
            o if o.is_draw() && at != usize::MAX => {
                let (Op::Targets(_, Some(view)), Op::DepthStencil(Some(state), _)) = (&targets, &depth) else { continue };
                let mut d = D3D11_DEPTH_STENCIL_DESC::default();
                unsafe { state.GetDesc(&mut d) };
                if !d.DepthEnable.as_bool() || d.DepthFunc == D3D11_COMPARISON_ALWAYS {
                    continue;
                }
                let life = *now.entry(resource(view)).or_insert_with(|| {
                    lives.push(Life { view: view.clone(), last: at });
                    lives.len() - 1
                });
                if d.DepthWriteMask == D3D11_DEPTH_WRITE_MASK_ALL {
                    lives[life].last = at;
                }
                out.push(Tested { at, life, targets: targets.clone(), depth: depth.clone(), vs: vs.clone(), ps: ps.clone(), mesh });
            }
            _ => {}
        }
    }
    (out, lives)
}

pub fn reach(r: &mut Runner, calls: &[Call]) -> Result<Vec<Reach>, Error> {
    let (draws, lives) = tested(&r.scene.start, calls);
    let (dev, c) = (&r.scene.device, r.imm());
    let mut finished = vec![];
    for l in &lives {
        unsafe {
            let of: ID3D11Texture2D = l.view.GetResource()?.cast()?;
            let (mut d, mut v) = (D3D11_TEXTURE2D_DESC::default(), D3D11_DEPTH_STENCIL_VIEW_DESC::default());
            of.GetDesc(&mut d);
            l.view.GetDesc(&mut v);
            (d.Usage, d.CPUAccessFlags, d.MiscFlags) = (D3D11_USAGE_DEFAULT, 0, d.MiscFlags & D3D11_RESOURCE_MISC_TEXTURECUBE.0 as u32);
            v.Flags = 0;
            let (mut copy, mut view) = (None, None);
            dev.CreateTexture2D(&d, None, Some(&mut copy))?;
            let copy = copy.ok_or("no depth copy")?;
            dev.CreateDepthStencilView(&copy, Some(&v), Some(&mut view))?;
            finished.push((of, copy, view.ok_or("no depth view")?));
        }
    }
    r.rewind()?;
    for (i, call) in calls.iter().enumerate() {
        unsafe { call.op.issue(c, r.blobs, &mut r.lists) };
        for (_, (of, copy, _)) in lives.iter().zip(&finished).filter(|(l, _)| l.last == i) {
            unsafe { c.CopyResource(copy, of) };
        }
    }
    r.rewind()?;
    let mut states = HashMap::<usize, ID3D11DepthStencilState>::new();
    let (mut next, mut asked) = (0, vec![]);
    for (i, call) in calls.iter().enumerate() {
        unsafe { call.op.issue(c, r.blobs, &mut r.lists) };
        let Some(t) = draws.get(next).filter(|t| t.at == i) else { continue };
        next += 1;
        let Op::DepthStencil(Some(state), _) = &t.depth else { continue };
        let key = state.as_raw() as usize;
        if !states.contains_key(&key) {
            let (mut d, mut made) = (D3D11_DEPTH_STENCIL_DESC::default(), None);
            unsafe {
                state.GetDesc(&mut d);
                d.StencilEnable = false.into();
                d.DepthWriteMask = D3D11_DEPTH_WRITE_MASK_ZERO;
                d.DepthFunc = match d.DepthFunc {
                    D3D11_COMPARISON_GREATER => D3D11_COMPARISON_GREATER_EQUAL,
                    D3D11_COMPARISON_LESS => D3D11_COMPARISON_LESS_EQUAL,
                    f => f,
                };
                dev.CreateDepthStencilState(&d, Some(&mut made))?;
            }
            states.insert(key, made.ok_or("no depth state")?);
        }
        let (seen, work) = (query(dev, D3D11_QUERY_OCCLUSION)?, query(dev, D3D11_QUERY_PIPELINE_STATISTICS)?);
        unsafe {
            c.OMSetRenderTargets(None, &finished[t.life].2);
            c.OMSetDepthStencilState(&states[&key], 0);
            c.Begin(&seen);
            c.Begin(&work);
            call.op.issue(c, r.blobs, &mut r.lists);
            c.End(&work);
            c.End(&seen);
            t.targets.issue(c, r.blobs, &mut r.lists);
            t.depth.issue(c, r.blobs, &mut r.lists);
        }
        asked.push((t, seen, work));
    }
    unsafe { c.Flush() };
    let hash = |s: &Option<Shader>| s.as_ref().map_or(0, |s| r.hash(s));
    asked
        .iter()
        .map(|(t, seen, work)| unsafe {
            let w: D3D11_QUERY_DATA_PIPELINE_STATISTICS = wait(c, work)?;
            Ok(Reach { at: t.at, vs: hash(&t.vs), ps: hash(&t.ps), seen: wait(c, seen)?, triangles: w.IAPrimitives, mesh: t.mesh })
        })
        .collect()
}

/// The work (indices into `calls`) that can all be left out at once with the same picture, tried pass by pass and then
/// in halves. Work the picture needs only because other needless work was there stays in, so this is a lower bound.
/// It says nothing about later frames: what only the next frame reads counts as needless here.
pub fn needless(r: &mut Runner, calls: &[Call], passes: &[Pass], screen: u64) -> Result<Vec<usize>, Error> {
    let mut picture = |skip: &[bool]| -> Result<Vec<u8>, Error> {
        r.skip = skip.to_vec();
        let ran = r.run(calls, &[]);
        r.skip.clear();
        ran?;
        Ok(r.read(screen)?.1)
    };
    let mut skip = vec![false; calls.len()];
    let want = picture(&skip)?;
    // What the frame does differently from run to run by itself is not a difference.
    let off = |a: &[u8]| a.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
    let mut noise = 0;
    for _ in 0..5 {
        noise = noise.max(off(&picture(&skip)?));
    }
    if noise > 1 {
        return Err(format!("the same frame differs from itself by {noise}").into());
    }
    let mut todo: Vec<Vec<usize>> = passes.iter().map(|p| (p.from..p.to).filter(|&i| calls[i].op.is_work()).collect()).collect();
    while let Some(some) = todo.pop() {
        if some.is_empty() {
            continue;
        }
        some.iter().for_each(|&i| skip[i] = true);
        if off(&picture(&skip)?) > noise {
            some.iter().for_each(|&i| skip[i] = false);
            if some.len() > 1 {
                let (a, b) = some.split_at(some.len() / 2);
                todo.extend([a.to_vec(), b.to_vec()]);
            }
        }
    }
    Ok((0..calls.len()).filter(|&i| skip[i]).collect())
}

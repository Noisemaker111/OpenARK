//! Draws every mesh with its triangles in an order that lets the card reuse the corners it has just worked out.
//!
//! A card keeps only the last few dozen corners; a triangle whose corners are gone has them worked out again. The
//! triangles, their winding and their corners stay the same, only the order they are drawn in changes.
use crate::ops::Op;
use crate::recording::Error;
use crate::scene::{Call, Scene};
use std::collections::{HashMap, HashSet};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_UINT};
use windows::core::Interface;

/// Corners worked out when `tris` is drawn on a card that remembers the last `cache` of them.
pub fn worked_out(tris: &[[u32; 3]], cache: usize) -> usize {
    let (mut at, mut n) = (HashMap::<u32, usize>::new(), 0);
    for v in tris.iter().flatten() {
        if at.get(v).is_none_or(|&i| n - i >= cache) {
            at.insert(*v, n);
            n += 1;
        }
    }
    n
}

/// The same triangles, each next one picked near the corners just used (Sander, Nehab and Barczak's "tipsify").
pub fn reordered(tris: &[[u32; 3]], cache: usize) -> Vec<[u32; 3]> {
    let mut ids = HashMap::new();
    let local: Vec<[usize; 3]> = tris
        .iter()
        .map(|t| {
            t.map(|v| {
                let n = ids.len();
                *ids.entry(v).or_insert(n)
            })
        })
        .collect();
    let mut around = vec![vec![]; ids.len()];
    local.iter().enumerate().for_each(|(i, t)| t.iter().for_each(|&v| around[v].push(i)));
    let mut live: Vec<usize> = around.iter().map(Vec::len).collect();
    let (mut stamp, mut now) = (vec![0usize; ids.len()], cache + 1);
    let (mut done, mut out) = (vec![false; tris.len()], Vec::with_capacity(tris.len()));
    let (mut dead_ends, mut cursor, mut fan) = (vec![], 0, (!local.is_empty()).then(|| local[0][0]));
    while let Some(f) = fan {
        let mut near = vec![];
        for &t in &around[f] {
            if std::mem::replace(&mut done[t], true) {
                continue;
            }
            out.push(tris[t]);
            for v in local[t] {
                dead_ends.push(v);
                near.push(v);
                live[v] -= 1;
                if now - stamp[v] > cache {
                    stamp[v] = now;
                    now += 1;
                }
            }
        }
        // The corner that leaves the cache soonest but can still finish its triangles before it does.
        let score = |v: usize| if now - stamp[v] + 2 * live[v] <= cache { now - stamp[v] } else { 0 };
        fan = near.into_iter().filter(|&v| live[v] > 0).max_by_key(|&v| score(v));
        while fan.is_none() && let Some(v) = dead_ends.pop() {
            fan = (live[v] > 0).then_some(v);
        }
        while fan.is_none() && cursor < live.len() {
            fan = (live[cursor] > 0).then_some(cursor);
            cursor += 1;
        }
    }
    out
}

unsafe fn contents(scene: &Scene, b: &ID3D11Buffer) -> Result<Vec<u8>, Error> {
    let (c, mut d, mut copy) = (&scene.contexts[0], D3D11_BUFFER_DESC::default(), None);
    unsafe {
        b.GetDesc(&mut d);
        (d.Usage, d.BindFlags, d.CPUAccessFlags, d.MiscFlags) = (D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32, 0);
        scene.device.CreateBuffer(&d, None, Some(&mut copy))?;
        let copy = copy.ok_or("no copy of an index buffer")?;
        c.CopyResource(&copy, b);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        c.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        let v = std::slice::from_raw_parts(m.pData as *const u8, d.ByteWidth as usize).to_vec();
        c.Unmap(&copy, 0);
        Ok(v)
    }
}

/// `calls` with every indexed triangle draw reordered, except from buffers the frame itself writes.
pub fn apply(scene: &Scene, calls: Vec<Call>, cache: usize) -> Result<Vec<Call>, Error> {
    type Bound = (Option<ID3D11Buffer>, DXGI_FORMAT, u32);
    let written: HashSet<usize> = scene.restore.iter().map(|(r, _)| r.as_raw() as usize).collect();
    let mut bytes = HashMap::<usize, Vec<u8>>::new();
    let mut made = HashMap::<(usize, u32, u32, u32), ID3D11Buffer>::new();
    let (mut bound, mut list) = (HashMap::<usize, Bound>::new(), HashMap::<usize, bool>::new());
    let (mut out, mut sums) = (Vec::with_capacity(calls.len()), [0u64; 5]);
    let start = scene.start.iter().map(|op| (0, op.clone(), None));
    for (context, op, call) in start.chain(calls.into_iter().map(|c| (c.context, c.op.clone(), Some(c)))) {
        match &op {
            Op::IndexBuffer(b, f, o) => drop(bound.insert(context, (b.clone(), *f, *o))),
            Op::Topology(t) => drop(list.insert(context, *t == D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST)),
            Op::ClearState => {
                bound.remove(&context);
                list.remove(&context);
            }
            _ => {}
        }
        let Some(call) = call else { continue };
        let (n, k, first) = match op {
            Op::DrawIndexed(n, i, _) => (n, 1, i),
            Op::DrawIndexedInstanced(n, k, i, ..) => (n, k, i),
            _ => (0, 0, 0),
        };
        let now = bound.get(&context).cloned();
        let Some((Some(b), format, offset)) = now.filter(|_| n >= 6 && list.get(&context) == Some(&true)) else {
            out.push(call);
            continue;
        };
        let raw = b.as_raw() as usize;
        let wide = format == DXGI_FORMAT_R32_UINT;
        if written.contains(&raw) || !(wide || format == DXGI_FORMAT_R16_UINT) {
            out.push(call);
            continue;
        }
        if let std::collections::hash_map::Entry::Vacant(e) = bytes.entry(raw) {
            e.insert(unsafe { contents(scene, &b)? });
        }
        let size = if wide { 4 } else { 2 };
        let from = offset as usize + first as usize * size;
        let Some(part) = bytes[&raw].get(from..from + n as usize * size) else {
            out.push(call);
            continue;
        };
        let index: Vec<u32> = part.chunks_exact(size).map(|c| c.iter().rev().fold(0, |v, b| v << 8 | *b as u32)).collect();
        let tris: Vec<[u32; 3]> = index.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).collect();
        let key = (raw, offset, first, n);
        let new = reordered(&tris, cache);
        let of: HashSet<u32> = index.iter().copied().collect();
        for (sum, one) in sums.iter_mut().zip([tris.len(), worked_out(&tris, cache), worked_out(&new, cache), of.len(), 1]) {
            *sum += one as u64 * k as u64;
        }
        if let std::collections::hash_map::Entry::Vacant(e) = made.entry(key) {
            let data: Vec<u8> = new.iter().flatten().flat_map(|v| v.to_le_bytes()[..size].to_vec()).collect();
            let d = D3D11_BUFFER_DESC { ByteWidth: data.len() as u32, Usage: D3D11_USAGE_IMMUTABLE, BindFlags: D3D11_BIND_INDEX_BUFFER.0 as u32, ..Default::default() };
            let init = D3D11_SUBRESOURCE_DATA { pSysMem: data.as_ptr() as _, ..Default::default() };
            let mut b = None;
            unsafe { scene.device.CreateBuffer(&d, Some(&init), Some(&mut b))? };
            e.insert(b.ok_or("no index buffer")?);
        }
        let draw = match op {
            Op::DrawIndexed(n, _, v) => Op::DrawIndexed(n, 0, v),
            Op::DrawIndexedInstanced(n, k, _, v, s) => Op::DrawIndexedInstanced(n, k, 0, v, s),
            other => other,
        };
        for op in [Op::IndexBuffer(Some(made[&key].clone()), format, 0), draw, Op::IndexBuffer(Some(b), format, offset)] {
            out.push(Call { op, ..call.clone() });
        }
    }
    let m = |i: usize| sums[i] as f64 / 1e6;
    println!("reorder: {:.2} M triangles, corners worked out {:.2} M now, {:.2} M reordered, {:.2} M at the very least ({} meshes)", m(0), m(1), m(2), m(3), made.len());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_every_triangle_and_works_out_fewer_corners() {
        // A 40 by 40 grid, its triangles shuffled.
        let at = |x: u32, y: u32| y * 41 + x;
        let mut tris: Vec<[u32; 3]> = (0..1600)
            .flat_map(|i| {
                let (x, y) = (i % 40, i / 40);
                [[at(x, y), at(x + 1, y), at(x, y + 1)], [at(x + 1, y), at(x + 1, y + 1), at(x, y + 1)]]
            })
            .collect();
        tris.sort_by_key(|t| t.iter().fold(7u32, |h, v| (h ^ v).wrapping_mul(0x0100_0193)));
        let new = reordered(&tris, 32);
        assert!(worked_out(&tris, 32) > 8000);
        assert!(worked_out(&new, 32) < 2600, "{}", worked_out(&new, 32));
        let sorted = |mut t: Vec<[u32; 3]>| {
            t.sort();
            t
        };
        assert_eq!(sorted(new), sorted(tris));
        assert!(reordered(&[], 32).is_empty());
    }
}

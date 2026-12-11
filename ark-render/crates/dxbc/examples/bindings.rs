//! Prints how often each binding shape appears per stage across the given shaders.
use std::collections::BTreeMap;
fn main() {
    let mut hist: BTreeMap<String, usize> = BTreeMap::new();
    let mut loops = [0usize; 6];
    for a in std::env::args().skip(1) {
        let b = std::fs::read(&a).unwrap();
        let mut at = 0;
        let mut seen = std::collections::HashSet::new();
        while let Some(i) = b[at..].windows(4).position(|w| w == b"DXBC") {
            let s = at + i;
            at = s + 4;
            let Some(len) = dxbc::container_len(&b[s..]) else { continue };
            let blob = &b[s..s + len];
            at = s + len;
            if !seen.insert(blob.to_vec()) { continue; }
            let Ok(t) = dxbc::spirv::translate(blob) else { continue };
            let prog = dxbc::program(blob).unwrap();
            if prog.instructions().any(|i| i.opcode == 48) { loops[t.stage] += 1; }
            for bd in &t.bindings {
                *hist.entry(format!("{} {:?} dim{} {:?} stride{}", dxbc::STAGES[t.stage], bd.kind, bd.dim, bd.ty, bd.stride.min(1))).or_default() += 1;
            }
        }
    }
    for (k, v) in hist { println!("{v:5} {k}"); }
    println!("shaders with loops per stage: {loops:?}");
}

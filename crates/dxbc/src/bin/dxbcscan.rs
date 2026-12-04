//! `dxbcscan <files or dirs>...`: finds every compiled shader inside them (shader
//! caches, packages, or the `ark-render-shaders/` folder the DLL fills while playing)
//! and reports what the translator has to cover: shaders per stage and how often each
//! instruction appears.
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

fn files(p: &Path, out: &mut Vec<std::path::PathBuf>) {
    if p.is_dir() {
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            files(&e.path(), out);
        }
    } else {
        out.push(p.to_path_buf());
    }
}

fn main() {
    let mut paths = vec![];
    for a in std::env::args().skip(1) {
        files(Path::new(&a), &mut paths);
    }
    let mut seen = HashSet::new();
    let mut stages = [0usize; 6];
    let mut models: BTreeMap<String, usize> = BTreeMap::new();
    let mut ops: BTreeMap<u32, usize> = BTreeMap::new();
    let mut instructions = 0usize;
    let mut unreadable = 0usize;
    for p in &paths {
        let Ok(b) = std::fs::read(p) else { continue };
        let mut at = 0;
        while let Some(i) = memfind(&b[at..], b"DXBC") {
            let start = at + i;
            at = start + 4;
            let Some(len) = dxbc::container_len(&b[start..]) else { continue };
            let blob = &b[start..start + len];
            at = start + len;
            if !seen.insert(blob.to_vec()) {
                continue;
            }
            let Some(prog) = dxbc::program(blob) else {
                unreadable += 1;
                continue;
            };
            if let Some(s) = stages.get_mut(prog.stage) {
                *s += 1;
            }
            *models.entry(format!("{}_{}", prog.major, prog.minor)).or_default() += 1;
            for ins in prog.instructions() {
                instructions += 1;
                *ops.entry(ins.opcode).or_default() += 1;
            }
        }
    }
    println!("{} unique shaders in {} files ({unreadable} without a program)", seen.len(), paths.len());
    for (name, n) in dxbc::STAGES.iter().zip(stages) {
        println!("  {name}: {n}");
    }
    println!("shader models: {models:?}");
    println!("{instructions} instructions, {} distinct opcodes:", ops.len());
    let mut v: Vec<_> = ops.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    for (op, n) in v {
        println!("  {:>3} {:<16} {n}", op, dxbc::opcode_name(op));
    }
}

fn memfind(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

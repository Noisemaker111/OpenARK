//! `dxbcscan <files or dirs>...`: finds every compiled shader inside them (shader
//! caches, packages, or the `ark-render-shaders/` folder the DLL fills while playing)
//! and reports what the translator has to cover: shaders per stage and how often each
//! instruction appears.
use std::collections::BTreeMap;

fn main() {
    // `--spirv <dir>` also translates every shader and writes the SPIR-V there.
    let mut paths = vec![];
    let mut spirv_out: Option<std::path::PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--spirv" {
            spirv_out = args.next().map(Into::into);
            continue;
        }
        paths.push(a);
    }
    let mut translate_errors: BTreeMap<String, usize> = BTreeMap::new();
    let mut translated = 0usize;
    let mut shaders = 0usize;
    let mut stages = [0usize; 6];
    let mut models: BTreeMap<String, usize> = BTreeMap::new();
    let mut ops: BTreeMap<u32, usize> = BTreeMap::new();
    let mut instructions = 0usize;
    let mut unreadable = 0usize;
    let mut decode_errors: BTreeMap<String, usize> = BTreeMap::new();
    dxbc::each_shader(&paths, |h, blob| {
        shaders += 1;
        let Some(prog) = dxbc::program(blob) else {
            unreadable += 1;
            return;
        };
        if let Some(s) = stages.get_mut(prog.stage) {
            *s += 1;
        }
        *models.entry(format!("{}_{}", prog.major, prog.minor)).or_default() += 1;
        if let Err(e) = dxbc::decode::decode(&prog.tokens) {
            *decode_errors.entry(e.split(" at ").next().unwrap_or("").to_string()).or_default() += 1;
        }
        if let Some(dir) = &spirv_out {
            match dxbc::spirv::translate(blob) {
                Ok(t) => {
                    translated += 1;
                    let _ = std::fs::create_dir_all(dir);
                    let bytes: Vec<u8> = t.words.iter().flat_map(|w| w.to_le_bytes()).collect();
                    let _ = std::fs::write(dir.join(format!("{h:016x}.{}.spv", dxbc::STAGES[t.stage])), bytes);
                    let _ = std::fs::write(dir.join(format!("{h:016x}.dxbc")), blob);
                }
                Err(e) => *translate_errors.entry(e.0).or_default() += 1,
            }
        }
        for ins in prog.instructions() {
            instructions += 1;
            *ops.entry(ins.opcode).or_default() += 1;
        }
    });
    println!("{shaders} unique shaders ({unreadable} without a program)");
    for (name, n) in dxbc::STAGES.iter().zip(stages) {
        println!("  {name}: {n}");
    }
    println!("shader models: {models:?}");
    println!("full decode failures: {decode_errors:?}");
    if spirv_out.is_some() {
        println!("translated {translated}; failures: {translate_errors:?}");
    }
    println!("{instructions} instructions, {} distinct opcodes:", ops.len());
    let mut v: Vec<_> = ops.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    for (op, n) in v {
        println!("  {:>3} {:<16} {n}", op, dxbc::opcode_name(op));
    }
}

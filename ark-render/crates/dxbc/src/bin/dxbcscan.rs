//! `dxbcscan <files or dirs>...`: finds every compiled shader inside them (shader
//! caches, packages, or the `ark-render-shaders/` folder the DLL fills while playing)
//! and reports what the translator has to cover: shaders per stage and how often each
//! instruction appears.
use std::collections::BTreeMap;

fn main() {
    // `--translate` also translates every shader and counts failures; `--spirv <dir>`
    // does that and writes the SPIR-V there. `--collect <file>` writes every distinct
    // shader into one file, which every tool reads like any other: the game's 338 GB of
    // content hold about 1 GB of shaders.
    let mut paths = vec![];
    let mut translate = false;
    let mut spirv_out: Option<std::path::PathBuf> = None;
    let mut collect: Option<std::io::BufWriter<std::fs::File>> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--translate" => translate = true,
            "--spirv" => {
                translate = true;
                spirv_out = args.next().map(Into::into);
            }
            "--collect" => {
                let f = args.next().expect("--collect <file>");
                collect = Some(std::io::BufWriter::new(std::fs::File::create(f).expect("create collect file")));
            }
            _ => paths.push(a),
        }
    }
    let mut failed_example: BTreeMap<String, u64> = BTreeMap::new();
    std::panic::set_hook(Box::new(|_| {}));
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
        if let Some(w) = collect.as_mut() {
            use std::io::Write;
            w.write_all(blob).expect("write collect file");
        }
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
        if translate {
            // A panic is a translator bug like any failure: count it and keep going.
            let r = std::panic::catch_unwind(|| dxbc::spirv::translate(blob)).unwrap_or_else(|p| {
                let m = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()));
                Err(dxbc::spirv::Error(format!("panic: {}", m.unwrap_or_default())))
            });
            match r {
                Ok(t) => {
                    translated += 1;
                    if let Some(dir) = &spirv_out {
                        let _ = std::fs::create_dir_all(dir);
                        let bytes: Vec<u8> = t.words.iter().flat_map(|w| w.to_le_bytes()).collect();
                        let _ = std::fs::write(dir.join(format!("{h:016x}.{}.spv", dxbc::STAGES[t.stage])), bytes);
                        let _ = std::fs::write(dir.join(format!("{h:016x}.dxbc")), blob);
                    }
                }
                Err(e) => {
                    failed_example.entry(e.0.clone()).or_insert(h);
                    *translate_errors.entry(e.0).or_default() += 1
                }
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
    if translate {
        println!("translated {translated}; failures:");
        for (e, n) in &translate_errors {
            println!("  {n} {e} (e.g. {:016x})", failed_example[e]);
        }
    }
    println!("{instructions} instructions, {} distinct opcodes:", ops.len());
    let mut v: Vec<_> = ops.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    for (op, n) in v {
        println!("  {:>3} {:<16} {n}", op, dxbc::opcode_name(op));
    }
}

//! `arkbpvm`: UE 4.5 / ASE Blueprint Bytecode VM census, runner, and real-script verifier.
//!
//! Usage:
//!   arkbpvm census <file|dir>...            scan cooked .uasset/.umap files and report exact opcode
//!                                           coverage (% of all tokens supported by ark-bpvm)
//!   arkbpvm run <uasset> <func> [k=v...]    load a cooked .uasset, spawn its class, and execute <func>
//!   arkbpvm verify <file|dir>...            scan cooked .uasset files, execute pure/stateless ARK
//!                                           Blueprint functions end-to-end, and report pass/fail counts

use ark_bpvm::opcode::{CastToken, Opcode, TokenCensus};
use ark_bpvm::{MemoryHost, Value, Vm, VmHost, load_package};
use ark_package::Package;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn walk(p: &Path, out: &mut Vec<PathBuf>) {
    if p.is_dir() {
        let Ok(rd) = std::fs::read_dir(p) else { return };
        let mut kids: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        kids.sort();
        for k in kids {
            walk(&k, out);
        }
    } else if p.extension().is_some_and(|e| e == "uasset" || e == "umap") {
        out.push(p.to_path_buf());
    }
}

fn cmd_census(paths: &[String]) -> bool {
    let mut files = Vec::new();
    for p in paths {
        walk(Path::new(p), &mut files);
    }
    let t0 = Instant::now();
    let mut census = TokenCensus::default();
    let (mut pkgs_ok, mut pkgs_err, mut field_exports) = (0u64, 0u64, 0u64);

    for f in &files {
        let Ok(bytes) = std::fs::read(f) else {
            pkgs_err += 1;
            continue;
        };
        let Ok(pkg) = Package::read(&bytes) else {
            pkgs_err += 1;
            continue;
        };
        pkgs_ok += 1;
        for e in &pkg.exports {
            let Some(layout) = pkg.layout(e) else { continue };
            field_exports += 1;
            let Ok((body, _)) = pkg.check_body(&bytes, e) else { continue };
            let Ok((field, _)) = pkg.check_field(body.native, layout) else { continue };
            if let Some(script) = field.script() {
                census.record_script(script);
            }
        }
    }

    let elapsed = t0.elapsed().as_secs_f64();
    println!(
        "arkbpvm census: {pkgs_ok} packages ({pkgs_err} unreadable), {field_exports} field exports in {elapsed:.1} s"
    );
    println!(
        "  scripts: {} total ({} with bytecode), {} tokens total, {} supported ({:.4}% coverage)",
        census.scripts_total,
        census.scripts_with_code,
        census.tokens_total,
        census.tokens_supported,
        census.coverage_percent()
    );

    let mut seen: Vec<(u64, u8)> = (0..=255u8).map(|t| (census.counts[usize::from(t)], t)).filter(|&(c, _)| c > 0).collect();
    seen.sort_by_key(|&(c, t)| (std::cmp::Reverse(c), t));
    println!(
        "  opcodes ({} distinct): {}",
        seen.len(),
        seen.iter()
            .map(|&(c, t)| {
                let name = Opcode::from_byte(t).map_or("UNSUPPORTED", Opcode::name);
                format!("0x{t:02x} {name} {c}")
            })
            .collect::<Vec<_>>()
            .join(", ")
    );

    let mut casts: Vec<(u64, u8)> = (0..=255u8).map(|c| (census.cast_counts[usize::from(c)], c)).filter(|&(n, _)| n > 0).collect();
    casts.sort_by_key(|&(n, c)| (std::cmp::Reverse(n), c));
    if !casts.is_empty() {
        println!(
            "  primitive casts ({} distinct): {}",
            casts.len(),
            casts
                .iter()
                .map(|&(n, c)| format!("0x{c:02x} {:?} {n}", CastToken::from_byte(c)))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    let unsup_ops = census.unsupported_tokens();
    let unsup_casts = census.unsupported_casts();
    if !unsup_ops.is_empty() {
        println!("  UNSUPPORTED OPCODES: {unsup_ops:?}");
    }
    if !unsup_casts.is_empty() {
        println!("  UNSUPPORTED CASTS: {unsup_casts:?}");
    }
    unsup_ops.is_empty() && unsup_casts.is_empty()
}

fn parse_cli_value(s: &str) -> Value {
    if s.eq_ignore_ascii_case("true") {
        Value::Bool(true)
    } else if s.eq_ignore_ascii_case("false") {
        Value::Bool(false)
    } else if let Ok(i) = s.parse::<i32>() {
        Value::Int(i)
    } else if let Ok(f) = s.parse::<f32>() {
        Value::Float(f)
    } else {
        Value::Str(s.to_string())
    }
}

fn cmd_run(uasset: &str, func_name: &str, kv_args: &[String]) -> bool {
    let bytes = match std::fs::read(uasset) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{uasset}: {e}");
            return false;
        }
    };
    let pkg = match Package::read(&bytes) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{uasset}: {e}");
            return false;
        }
    };
    let mut host = MemoryHost::new();
    let loaded = match load_package(&pkg, &bytes, &mut host) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{uasset}: {e}");
            return false;
        }
    };
    let Some(class_name) = loaded
        .functions
        .iter()
        .find(|(_, f)| f.eq_ignore_ascii_case(func_name))
        .map(|(c, _)| c.clone())
        .or_else(|| loaded.classes.first().cloned())
    else {
        eprintln!("{uasset}: no Blueprint class found");
        return false;
    };

    let obj = host.spawn_object(format!("Instance_{class_name}"), class_name.clone());
    let mut positional = Vec::new();
    for arg in kv_args {
        if let Some((k, v)) = arg.split_once('=') {
            let _ = host.set_property(obj, k, parse_cli_value(v));
        } else {
            positional.push(parse_cli_value(arg));
        }
    }

    let vm = Vm::new();
    match vm.call_by_name(&mut host, obj, func_name, &mut positional) {
        Ok(res) => {
            println!("{class_name}::{func_name} -> return={:?}, out_params={:?}, steps={}", res.return_value, res.out_params, res.steps);
            if !host.print_log.is_empty() {
                println!("  print_log: {:?}", host.print_log);
            }
            true
        }
        Err(e) => {
            eprintln!("{class_name}::{func_name} FAILED: {e}");
            false
        }
    }
}

fn cmd_verify(paths: &[String]) -> bool {
    let mut files = Vec::new();
    for p in paths {
        walk(Path::new(p), &mut files);
    }
    let t0 = Instant::now();
    let vm = Vm::new();
    let (mut pkgs, mut funcs_tried, mut funcs_ok, mut funcs_missing_native, mut funcs_other_err, mut total_steps) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let mut examples_ok = Vec::new();
    let mut err_examples: Vec<String> = Vec::new();

    for f in &files {
        let Ok(bytes) = std::fs::read(f) else { continue };
        let Ok(pkg) = Package::read(&bytes) else { continue };
        let mut host = MemoryHost::new();
        host.fail_on_assert = false;
        let Ok(loaded) = load_package(&pkg, &bytes, &mut host) else { continue };
        pkgs += 1;
        for (cls, fn_name) in &loaded.functions {
            if fn_name.starts_with("ExecuteUbergraph_") || fn_name.eq_ignore_ascii_case("UserConstructionScript") {
                continue;
            }
            let Some(cdef) = host.classes.get(&cls.to_ascii_lowercase()) else { continue };
            let Some(compiled) = cdef.functions.get(&fn_name.to_ascii_lowercase()).cloned() else { continue };
            if compiled.stmts.is_empty() {
                continue;
            }
            // Only try functions that need no complex object arguments (pure/getter/math/config functions).
            let input_params: Vec<_> = compiled.params.iter().filter(|p| p.is_parm() && !p.is_out() && !p.is_return()).collect();
            let all_scalar = input_params.iter().all(|p| {
                matches!(
                    p.prop_class.as_str(),
                    "BoolProperty" | "ByteProperty" | "IntProperty" | "FloatProperty" | "DoubleProperty" | "StrProperty" | "NameProperty"
                )
            });
            if !all_scalar {
                continue;
            }
            let obj = host.spawn_object(format!("Test_{cls}"), cls.clone());
            let mut args: Vec<Value> = compiled
                .params
                .iter()
                .filter(|p| p.is_parm() && !p.is_return())
                .map(|p| match p.prop_class.as_str() {
                    "BoolProperty" => Value::Bool(false),
                    "ByteProperty" => Value::Byte(1),
                    "IntProperty" => Value::Int(1),
                    "FloatProperty" => Value::Float(10.0),
                    "DoubleProperty" => Value::Double(10.0),
                    "StrProperty" => Value::Str("Test".into()),
                    "NameProperty" => Value::Name("None".into()),
                    _ => Value::None,
                })
                .collect();
            funcs_tried += 1;
            match vm.exec_function(&mut host, obj, &compiled, &mut args) {
                Ok(res) => {
                    funcs_ok += 1;
                    total_steps += res.steps;
                    if examples_ok.len() < 12 {
                        examples_ok.push(format!("{cls}::{fn_name} -> ret={:?}, out={:?} ({} steps)", res.return_value, res.out_params, res.steps));
                    }
                }
                Err(ark_bpvm::VmError::FunctionNotFound { .. }) => {
                    funcs_missing_native += 1;
                }
                Err(e) => {
                    funcs_other_err += 1;
                    if err_examples.len() < 15 {
                        err_examples.push(format!("{cls}::{fn_name}: {e}"));
                    }
                }
            }
        }
    }

    println!(
        "arkbpvm verify: {pkgs} packages in {:.1} s -> {funcs_ok}/{funcs_tried} pure/scalar ARK BP functions executed cleanly ({total_steps} total VM steps; {funcs_missing_native} call game-specific C++ natives, {funcs_other_err} other errors)",
        t0.elapsed().as_secs_f64()
    );
    for ex in &examples_ok {
        println!("  ok: {ex}");
    }
    for ex in &err_examples {
        println!("  err: {ex}");
    }
    funcs_ok > 0 && funcs_other_err == 0
}

fn cmd_dump(uasset: &str, func_name: &str) -> bool {
    let Ok(bytes) = std::fs::read(uasset) else {
        eprintln!("{uasset}: unreadable");
        return false;
    };
    let Ok(pkg) = Package::read(&bytes) else {
        eprintln!("{uasset}: invalid package");
        return false;
    };
    let mut host = MemoryHost::new();
    let Ok(loaded) = load_package(&pkg, &bytes, &mut host) else {
        eprintln!("{uasset}: failed to load");
        return false;
    };
    for (cls, f) in &loaded.functions {
        if f.eq_ignore_ascii_case(func_name)
            && let Some(cdef) = host.classes.get(&cls.to_ascii_lowercase())
            && let Some(cf) = cdef.functions.get(&f.to_ascii_lowercase())
        {
            println!("{cls}::{f} (mem_size={}, params={:?}, locals={:?}):", cf.memory_size, cf.params, cf.locals);
            for (i, s) in cf.stmts.iter().enumerate() {
                println!("  [{i:3} @{:4}] {s:?}", s.mem_offset);
            }
            return true;
        }
    }
    eprintln!("{uasset}: function {func_name} not found");
    false
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ok = match args.first().map(String::as_str) {
        Some("census") if args.len() >= 2 => cmd_census(&args[1..]),
        Some("run") if args.len() >= 3 => cmd_run(&args[1], &args[2], &args[3..]),
        Some("verify") if args.len() >= 2 => cmd_verify(&args[1..]),
        Some("dump") if args.len() == 3 => cmd_dump(&args[1], &args[2]),
        _ => {
            eprintln!("usage: arkbpvm census <file|dir>... | arkbpvm run <uasset> <func> [prop=val|arg]... | arkbpvm verify <file|dir>... | arkbpvm dump <uasset> <func>");
            false
        }
    };
    std::process::exit(if ok { 0 } else { 1 });
}

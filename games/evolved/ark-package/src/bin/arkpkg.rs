//! `arkpkg`: ASE cooked packages through ark-package.
//!   arkpkg roundtrip <file|dir>...   every .uasset/.umap: header written back byte for byte, exports tile the data
//!   arkpkg props <file|dir>...       every export written back from its decoded properties; what stays raw
//!   arkpkg fields <file|dir>...      every class, function, property, struct and enum export decoded, its
//!                                    bytecode checked against both stored sizes, written back byte for byte
//!   arkpkg show <file>               summary, imports, exports and their properties of one package
use ark_package::fields::Field;
use ark_package::props::Value;
use ark_package::{script, Package};
use std::collections::BTreeMap;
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

/// The first words of an error, so failures group by kind rather than by offset.
fn kind(e: &str) -> String {
    e.split(|c: char| c.is_ascii_digit()).next().unwrap_or(e).trim().to_string()
}

fn roundtrip(paths: &[String]) -> bool {
    let mut files = Vec::new();
    for p in paths {
        walk(Path::new(p), &mut files);
    }
    let t0 = Instant::now();
    let (mut ok, mut bytes, mut header_bytes, mut exports) = (0usize, 0u64, 0u64, 0u64);
    let mut failures: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in &files {
        let b = match std::fs::read(f) {
            Ok(b) => b,
            Err(e) => {
                failures.entry("unreadable".into()).or_default().push(format!("{}: {e}", f.display()));
                continue;
            }
        };
        bytes += b.len() as u64;
        match Package::read(&b) {
            Err(e) => failures.entry(format!("read: {}", kind(&e))).or_default().push(format!("{}: {e}", f.display())),
            Ok(p) => {
                let c = p.check(&b);
                header_bytes += c.header_bytes as u64;
                exports += p.exports.len() as u64;
                if c.ok() {
                    ok += 1;
                } else {
                    let why = if let Some(at) = c.first_diff {
                        ("header differs".to_string(), format!("first difference at byte {at}"))
                    } else if c.gap_bytes > 0 {
                        ("unaccounted header bytes".to_string(), format!("{} bytes", c.gap_bytes))
                    } else if let Some(t) = &c.tiling {
                        ("exports do not tile".to_string(), t.clone())
                    } else {
                        ("no trailing package tag".to_string(), String::new())
                    };
                    failures.entry(why.0).or_default().push(format!("{}: {}", f.display(), why.1));
                }
            }
        }
    }
    let secs = t0.elapsed().as_secs_f64();
    println!(
        "{} packages, {:.1} MB ({:.1} MB of headers, {} exports): {} identical headers with tiled exports, {} not, in {:.1} s",
        files.len(),
        bytes as f64 / 1e6,
        header_bytes as f64 / 1e6,
        exports,
        ok,
        files.len() - ok,
        secs
    );
    for (why, list) in &failures {
        println!("  {why}: {}", list.len());
        for l in list.iter().take(5) {
            println!("    {l}");
        }
    }
    failures.is_empty()
}

/// Step 2 over every export: count, bytes, raw bytes (by name, so the biggest gaps list first).
#[derive(Default)]
struct Tally(BTreeMap<String, (u64, u64)>);

impl Tally {
    fn add(&mut self, k: String, bytes: usize) {
        let e = self.0.entry(k).or_default();
        e.0 += 1;
        e.1 += bytes as u64;
    }

    fn top(&self, n: usize) -> String {
        let mut v: Vec<_> = self.0.iter().collect();
        v.sort_by_key(|(k, (c, b))| (std::cmp::Reverse(*b), std::cmp::Reverse(*c), (*k).clone()));
        v.iter().take(n).map(|(k, (c, b))| format!("{k} {c} ({:.1} MB)", *b as f64 / 1e6)).collect::<Vec<_>>().join(", ")
    }
}

fn props(paths: &[String]) -> bool {
    let mut files = Vec::new();
    for p in paths {
        walk(Path::new(p), &mut files);
    }
    let t0 = Instant::now();
    let (mut exports, mut identical, mut data, mut tagged, mut raw, mut native, mut no_native) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut types, mut raw_types, mut raw_structs, mut by_class) = (Tally::default(), Tally::default(), Tally::default(), Tally::default());
    let mut failures: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in &files {
        let Ok(b) = std::fs::read(f) else { continue };
        let Ok(p) = Package::read(&b) else { continue };
        for e in &p.exports {
            exports += 1;
            let class = p.class_of(e);
            match p.check_body(&b, e) {
                Err(err) => failures.entry(format!("read: {} ({class})", kind(&err))).or_default().push(format!("{} {}: {err}", f.display(), p.name(e.object_name))),
                Ok((body, c)) => {
                    data += e.serial_size as u64;
                    tagged += c.props_bytes as u64;
                    raw += c.raw_bytes as u64;
                    native += c.native_bytes as u64;
                    if c.native_bytes == 0 {
                        no_native += 1;
                    } else {
                        by_class.add(class.clone(), c.native_bytes);
                    }
                    for x in body.props.iter().flat_map(|s| &s.props) {
                        let ty = p.name(x.ty);
                        let r = ark_package::props::raw_len(&x.value);
                        if r > 0 {
                            let what = match x.tag {
                                ark_package::props::Tag::Struct(s) => format!("{ty} {}", p.name(s)),
                                ark_package::props::Tag::Array(i) => format!("{ty} of {}", p.name(i)),
                                _ => ty.clone(),
                            };
                            if matches!(x.tag, ark_package::props::Tag::Struct(_)) {
                                raw_structs.add(what.clone(), r);
                            }
                            raw_types.add(what, r);
                        }
                        types.add(ty, 0);
                    }
                    match c.first_diff {
                        None => identical += 1,
                        Some(at) => failures.entry(format!("written back differs ({class})")).or_default().push(format!("{} {}: first difference at byte {at}", f.display(), p.name(e.object_name))),
                    }
                }
            }
        }
    }
    let mb = |v: u64| v as f64 / 1e6;
    println!(
        "{} packages, {exports} exports, {:.1} MB of export data: {identical} written back identical from decoded properties, {} not, in {:.1} s",
        files.len(),
        mb(data),
        exports - identical,
        t0.elapsed().as_secs_f64()
    );
    println!(
        "  tagged properties {:.1} MB ({:.1} MB of values kept raw, {:.2}%), class data {:.1} MB; {no_native} exports have no class data",
        mb(tagged),
        mb(raw),
        100.0 * raw as f64 / tagged.max(1) as f64,
        mb(native)
    );
    let mut counts: Vec<_> = types.0.iter().map(|(k, (c, _))| (*c, k.clone())).collect();
    counts.sort_by_key(|(c, k)| (std::cmp::Reverse(*c), k.clone()));
    println!("  properties by type: {}", counts.iter().map(|(c, k)| format!("{k} {c}")).collect::<Vec<_>>().join(", "));
    println!("  raw values by type: {}", raw_types.top(25));
    println!("  raw structs: {}", raw_structs.top(25));
    println!("  class data by class: {}", by_class.top(25));
    for (why, list) in &failures {
        println!("  {why}: {}", list.len());
        for l in list.iter().take(5) {
            println!("    {l}");
        }
    }
    failures.is_empty()
}

/// Step 3 over every class-definition export.
fn fields(paths: &[String]) -> bool {
    let mut files = Vec::new();
    for p in paths {
        walk(Path::new(p), &mut files);
    }
    let t0 = Instant::now();
    let (mut count, mut identical, mut bytes, mut scripts, mut with_code, mut disk, mut memory) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let mut by_class = Tally::default();
    let mut tokens = [0u64; 256];
    let mut failures: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in &files {
        let Ok(b) = std::fs::read(f) else { continue };
        let Ok(p) = Package::read(&b) else { continue };
        for e in &p.exports {
            let Some(layout) = p.layout(e) else { continue };
            count += 1;
            let class = p.class_of(e);
            let at = || format!("{} {}", f.display(), p.name(e.object_name));
            let body = match p.check_body(&b, e) {
                Ok((body, _)) => body,
                Err(err) => {
                    failures.entry(format!("properties: {} ({class})", kind(&err))).or_default().push(format!("{}: {err}", at()));
                    continue;
                }
            };
            bytes += body.native.len() as u64;
            by_class.add(class.clone(), body.native.len());
            match p.check_field(body.native, layout) {
                Err(err) => failures.entry(format!("decode: {} ({class})", kind(&err))).or_default().push(format!("{}: {err}", at())),
                Ok((field, diff)) => {
                    if let Some(s) = field.script() {
                        scripts += 1;
                        if s.memory_size > 0 {
                            with_code += 1;
                        }
                        memory += s.memory_size as u64;
                        let mut w = ue_archive::Writer::default();
                        script::write_script(&mut w, s);
                        disk += (w.len() - 8) as u64;
                        script::count_tokens(&s.exprs, &mut tokens);
                    }
                    match diff {
                        None => identical += 1,
                        Some(at_byte) => failures.entry(format!("written back differs ({class})")).or_default().push(format!("{}: first difference at byte {at_byte}", at())),
                    }
                }
            }
        }
    }
    let mb = |v: u64| v as f64 / 1e6;
    println!(
        "{} packages, {count} class-definition exports ({:.1} MB of class data): {identical} decoded and written back identical, {} not, in {:.1} s",
        files.len(),
        mb(bytes),
        count - identical,
        t0.elapsed().as_secs_f64()
    );
    let total: u64 = tokens.iter().sum();
    println!("  scripts: {scripts} ({with_code} with bytecode), {total} tokens, {:.1} MB on disk and {:.1} MB in memory, each equal to its stored sizes", mb(disk), mb(memory));
    println!("  by class: {}", by_class.top(30));
    let mut seen: Vec<(u64, u8)> = (0..=255u8).map(|t| (tokens[usize::from(t)], t)).filter(|&(c, _)| c > 0).collect();
    seen.sort_by_key(|&(c, t)| (std::cmp::Reverse(c), t));
    println!("  tokens: {}", seen.iter().map(|&(c, t)| format!("{:02x} {} {c}", t, script::token_name(t))).collect::<Vec<_>>().join(", "));
    for (why, list) in &failures {
        println!("  {why}: {}", list.len());
        for l in list.iter().take(5) {
            println!("    {l}");
        }
    }
    failures.is_empty()
}

/// A class-definition export in one line.
fn field_brief(f: &Field) -> String {
    let code = |s: &script::Script| format!("script {} B in memory, {} expressions", s.memory_size, s.exprs.len());
    match f {
        Field::Property { array_dim, flags, extra, .. } => format!("property dim {array_dim} flags {flags:#x} {extra:?}"),
        Field::Function { st, flags, rep_offset } => format!("function flags {flags:#x}{}, {}", rep_offset.map_or(String::new(), |o| format!(" rep offset {o}")), code(&st.script)),
        Field::ScriptStruct { st, flags } => format!("struct flags {flags:#x}, {}", code(&st.script)),
        Field::Class(c) => format!("class flags {:#x}, {} functions, {} interfaces, default object {}, {}", c.flags, c.func_map.len(), c.interfaces.len(), c.default_object, code(&c.st.script)),
        Field::Enum { names, cpp_form, .. } => format!("enum of {} names, form {cpp_form}", names.len()),
    }
}

fn show(path: &str) -> Result<(), String> {
    let b = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let p = Package::read(&b)?;
    let s = &p.summary;
    println!(
        "{path}: UE4 {} licensee {}, {} names, {} imports, {} exports, header {} B, data to {} of {} B, flags {:#x}, source {:#x}, package id {:#x}",
        s.file_version_ue4, s.file_version_licensee_ue4, s.name_count, s.import_count, s.export_count, s.total_header_size, s.bulk_data_start(), b.len(), s.package_flags, s.package_source, s.package_id.unwrap_or(0)
    );
    let mut regions = Vec::new();
    for (start, end, what) in &p.regions {
        let label = match what {
            ark_package::Region::Gap(_) => "UNACCOUNTED".to_string(),
            other => format!("{other:?}"),
        };
        regions.push(format!("{label} {start}..{end}"));
    }
    println!("regions: {}", regions.join(", "));
    for (start, _, what) in &p.regions {
        if let ark_package::Region::Gap(raw) = what {
            let hex: Vec<String> = raw.iter().take(160).map(|b| format!("{b:02x}")).collect();
            println!("  unaccounted at {start}: {}", hex.join(" "));
        }
    }
    for (i, x) in p.imports.iter().enumerate() {
        println!("  import -{} {}.{} {} (outer {})", i + 1, p.name(x.class_package), p.name(x.class_name), p.name(x.object_name), x.outer);
    }
    for (i, e) in p.exports.iter().enumerate() {
        println!("  export {} {} : {} @{} +{} (outer {}, flags {:#x})", i + 1, p.name(e.object_name), p.class_of(e), e.serial_offset, e.serial_size, e.outer, e.object_flags);
        match p.check_body(&b, e) {
            Err(err) => println!("    properties: {err}"),
            Ok((body, c)) => {
                for x in body.props.iter().flat_map(|s| &s.props) {
                    let idx = if x.index > 0 { format!("[{}]", x.index) } else { String::new() };
                    println!("    {}{idx}: {} = {}", p.name(x.name), p.name(x.ty), brief(&p, &x.value));
                }
                let guid = body.guid.map_or("no GUID flag (class default object)".to_string(), |(f, _)| format!("GUID flag {f}"));
                println!("    {guid}, class data {} B, written back {}", c.native_bytes, c.first_diff.map_or("identical".into(), |at| format!("differs at {at}")));
                if let Some(layout) = p.layout(e) {
                    match p.check_field(body.native, layout) {
                        Ok((f, diff)) => println!("    {}, written back {}", field_brief(&f), diff.map_or("identical".into(), |at| format!("differs at {at}"))),
                        Err(err) => println!("    {layout:?}: {err}"),
                    }
                }
            }
        }
    }
    let c = p.check(&b);
    println!("check: {}", if c.ok() { "ok".to_string() } else { format!("{c:?}") });
    Ok(())
}

/// A value in one line (structs and arrays summarized).
fn brief(p: &Package, v: &Value) -> String {
    match v {
        Value::Bool => "(in tag)".into(),
        Value::Enum(n) | Value::Name(n) => p.name(*n),
        Value::Str(s) | Value::Asset(s) => format!("{:?}", s.to_string_lossy()),
        Value::F32(b) => format!("{}", f32::from_bits(*b)),
        Value::F64(b) => format!("{}", f64::from_bits(*b)),
        Value::Object(i) => match *i {
            0 => "null".into(),
            i if i < 0 => p.imports.get((-i - 1) as usize).map_or(format!("import {i}"), |x| p.name(x.object_name)),
            i => p.exports.get((i - 1) as usize).map_or(format!("export {i}"), |x| p.name(x.object_name)),
        },
        Value::Struct(s) => format!("{{{}}}", s.props.iter().map(|x| format!("{}: {}", p.name(x.name), brief(p, &x.value))).collect::<Vec<_>>().join(", ")),
        Value::Array(items) => format!("[{} items{}]", items.len(), items.first().map_or(String::new(), |f| format!(": {}, ..", brief(p, f)))),
        Value::Binary(b) => format!("({} bytes)", b.len()),
        Value::Raw(b) => format!("RAW {} bytes", b.len()),
        other => format!("{other:?}"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ok = match args.first().map(String::as_str) {
        Some("roundtrip") if args.len() > 1 => roundtrip(&args[1..]),
        Some("props") if args.len() > 1 => props(&args[1..]),
        Some("fields") if args.len() > 1 => fields(&args[1..]),
        Some("show") if args.len() == 2 => show(&args[1]).map_err(|e| eprintln!("{e}")).is_ok(),
        _ => {
            eprintln!("usage: arkpkg roundtrip <file|dir>... | arkpkg props <file|dir>... | arkpkg fields <file|dir>... | arkpkg show <file>");
            false
        }
    };
    std::process::exit(if ok { 0 } else { 1 });
}

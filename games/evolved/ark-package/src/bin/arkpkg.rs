//! `arkpkg`: ASE cooked packages through ark-package.
//!   arkpkg roundtrip <file|dir>...   every .uasset/.umap: header written back byte for byte, exports tile the data
//!   arkpkg props <file|dir>...       every export written back from its decoded properties; what stays raw
//!   arkpkg fields <file|dir>...      every class, function, property, struct and enum export decoded, its
//!                                    bytecode checked against both stored sizes, written back byte for byte
//!   arkpkg defaults-request <Content> the class-defaults request (stdout): every class default object
//!                                    and the properties its package sets
//!   arkpkg defaults <dump> <Content> every class default object's decoded values against a server's
//!                                    class-defaults dump (identical, emptied on load, differing, not compared)
//!   arkpkg show <file>               summary, imports, exports and their properties of one package
use ark_contracts::class_defaults as cd;
use ark_package::defaults::{check, Unloaded};
use ark_package::fields::Field;
use ark_package::props::{Props, Value, RF_CLASS_DEFAULT_OBJECT};
use ark_package::{script, Package};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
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

/// Every class default object in the packages under `root`, with its package (`/Game/...`), its
/// path and its decoded properties (or why they did not decode).
fn each_default_object(root: &Path, files: &[PathBuf], mut f: impl FnMut(&Package, &str, String, Result<&Props, String>)) {
    for file in files {
        let Ok(b) = std::fs::read(file) else { continue };
        let Ok(p) = Package::read(&b) else { continue };
        let rel = file.strip_prefix(root).unwrap_or(file).with_extension("");
        let pkg = format!("/Game/{}", rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"));
        for (i, e) in p.exports.iter().enumerate() {
            if e.object_flags & RF_CLASS_DEFAULT_OBJECT == 0 {
                continue;
            }
            let path = p.path_of(i as i32 + 1, &pkg);
            match p.check_body(&b, e) {
                Ok((body, _)) => {
                    let empty = Props { props: vec![], end: e.object_name };
                    f(&p, &pkg, path, Ok(body.props.as_ref().unwrap_or(&empty)));
                }
                Err(err) => f(&p, &pkg, path, Err(err)),
            }
        }
    }
}

/// Step 3b, the request: every class default object under `content` and the properties its
/// package sets, which the server then writes whatever their value (`class-defaults.req`).
fn defaults_request(content: &str) -> bool {
    let root = Path::new(content);
    let mut files = Vec::new();
    walk(root, &mut files);
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let (mut objects, mut names) = (0u64, 0u64);
    each_default_object(root, &files, |p, _, path, props| {
        let Ok(props) = props else { return };
        let mut seen = std::collections::HashSet::new();
        let list: Vec<String> = props.props.iter().map(|x| p.name(x.name)).filter(|n| seen.insert(n.to_ascii_lowercase())).collect();
        objects += 1;
        names += list.len() as u64;
        let _ = out.write_all(cd::request_line(&path, &list).as_bytes());
    });
    let _ = out.flush();
    eprintln!("{content}: {objects} default objects, {names} properties requested");
    true
}

/// Step 3b: every package's class default objects against a server's class-defaults dump.
fn defaults(dump: &str, content: &str) -> bool {
    let t0 = Instant::now();
    let cd::Dump { classes, objects } = match std::fs::read_to_string(dump).map_err(|e| e.to_string()).and_then(|t| cd::parse(&t)) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{dump}: {e}");
            return false;
        }
    };
    let by_path: HashMap<String, &cd::Object> = objects.iter().map(|o| (o.path.to_ascii_lowercase(), o)).collect();
    let root = Path::new(content);
    let mut files = Vec::new();
    walk(root, &mut files);
    let (mut matched, mut not_loaded, mut identical, mut zeroed, mut enum_max, mut dormant, mut skipped, mut differ) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let mut refs = Unloaded::new(root, &classes);
    let mut unloaded: BTreeMap<&str, (u64, String)> = BTreeMap::new();
    let (mut not_on_server, mut server_only) = (Tally::default(), Tally::default());
    // (property, server class, flags) -> (count, first example)
    let mut by_prop: BTreeMap<(String, String, u64), (u64, String)> = BTreeMap::new();
    let mut seen = std::collections::HashSet::new();
    let mut failures: BTreeMap<String, Vec<String>> = BTreeMap::new();
    each_default_object(root, &files, |p, pkg, path, props| {
        let Some(server) = by_path.get(&path.to_ascii_lowercase()) else {
            not_loaded += 1;
            return;
        };
        seen.insert(path.to_ascii_lowercase());
        matched += 1;
        let props = match props {
            Ok(props) => props,
            Err(err) => {
                failures.entry(format!("properties: {}", kind(&err))).or_default().push(format!("{path}: {err}"));
                return;
            }
        };
        let mut values = Vec::new();
        p.flatten(props, pkg, "", &mut values);
        let c = check(&values, server, &mut |p| refs.why(p));
        identical += c.identical as u64;
        zeroed += c.zeroed as u64;
        enum_max += c.enum_max as u64;
        dormant += c.dormant as u64;
        for (k, why) in &c.unloaded {
            let e = unloaded.entry(why).or_default();
            e.0 += 1;
            if e.1.is_empty() {
                e.1 = format!("{path} {k}");
            }
        }
        skipped += c.skipped as u64;
        differ += c.differ.len() as u64;
        for d in &c.differ {
            let prop = d.key.split(['.', '[', '#']).next().unwrap_or(&d.key).to_string();
            let e = by_prop.entry((prop, d.kind.clone(), d.flags)).or_default();
            e.0 += 1;
            if e.1.is_empty() {
                e.1 = format!("{path} {}: package {}, server {}", d.key, d.package, d.server);
            }
        }
        c.not_on_server.iter().for_each(|k| not_on_server.add(k.split('#').next().unwrap_or(k).to_string(), 0));
        c.server_only.iter().for_each(|(k, kind, flags)| server_only.add(format!("{} ({kind}, flags {flags:#x})", k.split('#').next().unwrap_or(k)), 0));
    });
    let count = |t: &Tally, n: usize| {
        let mut v: Vec<_> = t.0.iter().map(|(k, (c, _))| (*c, k.clone())).collect();
        v.sort_by_key(|(c, k)| (std::cmp::Reverse(*c), k.clone()));
        let total: u64 = v.iter().map(|(c, _)| c).sum();
        (total, v.iter().take(n).map(|(c, k)| format!("{k} {c}")).collect::<Vec<_>>().join(", "))
    };
    let mut only = Tally::default();
    for o in objects.iter().filter(|o| !seen.contains(&o.path.to_ascii_lowercase())) {
        only.add(o.path.split('/').take(4).collect::<Vec<_>>().join("/"), 0);
    }
    let (n_only, top_only) = count(&only, 12);
    println!(
        "{dump}: {} default objects ({} native classes in {} script packages) against {} packages in {:.1} s: {matched} in both, {n_only} only on the server ({top_only}), {not_loaded} in packages the server had not loaded",
        objects.len(),
        classes.len(),
        classes.iter().filter_map(|c| c.split_once('.')).map(|(p, _)| p.to_ascii_lowercase()).collect::<std::collections::HashSet<_>>().len(),
        files.len(),
        t0.elapsed().as_secs_f64(),
    );
    let unloaded_n: u64 = unloaded.values().map(|(c, _)| c).sum();
    println!(
        "  values: {identical} identical, {differ} differ, {skipped} not compared (text, lazy, weak, delegates, structs with non-plain members); stock load rules: {zeroed} strings the dedicated server empties (flag {:#x}), {enum_max} enum values stored as None that load as the enum's _MAX, {dormant} structures made to start dormant, {unloaded_n} references to objects that do not load there",
        cd::CPF_ZERO_ON_DEDICATED_LOAD
    );
    for (why, (c, example)) in &unloaded {
        println!("    not loaded, {why}: {c}, e.g. {example}");
    }
    let (n, top) = count(&not_on_server, 15);
    println!("  package values of properties the server's class or struct lacks: {n} ({top})");
    let (n, top) = count(&server_only, 15);
    println!("  server values the packages do not set (differ from the parent's after load): {n} ({top})");
    if differ > 0 {
        let mut rows: Vec<_> = by_prop.iter().collect();
        rows.sort_by_key(|(k, (c, _))| (std::cmp::Reverse(*c), (*k).clone()));
        println!("  differences by property ({} properties):", rows.len());
        for ((prop, kind, flags), (c, example)) in rows.iter().take(60) {
            println!("    {prop} ({kind}, flags {flags:#x}): {c}, e.g. {example}");
        }
    }
    for (why, list) in &failures {
        println!("  {why}: {}", list.len());
        list.iter().take(5).for_each(|l| println!("    {l}"));
    }
    differ == 0 && failures.is_empty()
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
        Some("defaults-request") if args.len() == 2 => defaults_request(&args[1]),
        Some("defaults") if args.len() == 3 => defaults(&args[1], &args[2]),
        Some("show") if args.len() == 2 => show(&args[1]).map_err(|e| eprintln!("{e}")).is_ok(),
        _ => {
            eprintln!("usage: arkpkg roundtrip <file|dir>... | arkpkg props <file|dir>... | arkpkg fields <file|dir>... | arkpkg defaults-request <Content dir> | arkpkg defaults <class-defaults.txt> <Content dir> | arkpkg show <file>");
            false
        }
    };
    std::process::exit(if ok { 0 } else { 1 });
}

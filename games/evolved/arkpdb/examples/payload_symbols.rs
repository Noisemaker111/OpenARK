//! `payload_symbols <Win64 dir> <src>...`: every engine symbol the payload source names
//! (`?mangled`, `__imp_*` and `??_7Class@@` vtable prefixes, the same scan that builds
//! `ark_symbols.bin`) looked up in `ShooterGame.pdb`. Driven by `ark-render/tools/symbols.ts`.
//!
//! Prints `BAD file:line name` for each name the PDB lacks and exits 1 on any: such a name
//! compiles but resolves to nothing in the game, so the feature behind it silently stays off.
//! A `?...` string that is not a symbol (a URL option, a test fixture) says so on its line:
//! `// not-a-symbol`.
use arkpdb::compact_symbols::{collect_referenced_symbols, extract_from_pdb, unresolved};
use std::path::{Path, PathBuf};

const MARKER: &str = "// not-a-symbol";

/// `(path:line, line text)` of every string literal `"name"` under `src`.
fn locate(src: &[PathBuf], name: &str) -> Vec<(String, String)> {
    fn walk(p: &Path, needle: &str, out: &mut Vec<(String, String)>) {
        if p.is_dir() {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(p)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .collect();
            entries.sort();
            for e in entries {
                walk(&e, needle, out);
            }
        } else if p.extension().is_some_and(|e| e == "rs")
            && let Ok(text) = std::fs::read_to_string(p)
        {
            for (i, line) in text.lines().enumerate() {
                if line.contains(needle) {
                    out.push((format!("{}:{}", p.display(), i + 1), line.to_string()));
                }
            }
        }
    }
    let mut out = Vec::new();
    for s in src {
        walk(s, &format!("\"{name}\""), &mut out);
    }
    out
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 2 {
        eprintln!("usage: payload_symbols <Win64 dir> <src dir or .rs>...");
        std::process::exit(2);
    }
    let bin = PathBuf::from(&a[0]);
    let src: Vec<PathBuf> = a[1..].iter().map(PathBuf::from).collect();
    let refs: Vec<&Path> = src.iter().map(PathBuf::as_path).collect();
    let (exact, prefixes) = collect_referenced_symbols(&refs).expect("scan sources");
    let table = extract_from_pdb(
        &bin.join("ShooterGame.exe"),
        &bin.join("ShooterGame.pdb"),
        &exact,
        &prefixes,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let mut skipped = 0;
    let mut bad = 0;
    for name in unresolved(&table, &exact, &prefixes) {
        let at = locate(&src, &name);
        if !at.is_empty() && at.iter().all(|(_, line)| line.contains(MARKER)) {
            skipped += 1;
            continue;
        }
        bad += 1;
        let places: Vec<&str> = at
            .iter()
            .filter(|(_, l)| !l.contains(MARKER))
            .map(|(a, _)| a.as_str())
            .collect();
        let why = if name.contains('{') {
            " (a format! template: ark_symbols.bin holds only literal names, write each one out)"
        } else {
            ""
        };
        println!(
            "BAD  {} {name}{why}",
            if places.is_empty() {
                "(not found as a literal)".into()
            } else {
                places.join(", ")
            }
        );
    }
    let total = exact.len() + prefixes.len() - skipped;
    println!(
        "[symbols] {} of {total} payload symbols resolve in ShooterGame.pdb ({skipped} marked not-a-symbol)",
        total - bad
    );
    if bad > 0 {
        println!("[symbols] fix: use the PDB's name (`target/release/pdbscan.exe client find <Class::Method>`)");
    }
    std::process::exit(if bad == 0 { 0 } else { 1 });
}

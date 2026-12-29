//! Batch MSVC symbol demangler matching `llvm-undname`'s echo format.
//! Uses the same `msvc-demangler` crate and `DemangleFlags::llvm()` as `games/evolved/arkpdb/src/scan.rs`.
use std::io::{self, BufRead, Write};

fn main() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let flags = msvc_demangler::DemangleFlags::llvm();
    for line in stdin.lock().lines() {
        let Ok(name) = line else { break };
        if name.is_empty() {
            continue;
        }
        let demangled = msvc_demangler::demangle(&name, flags).unwrap_or_else(|_| name.clone());
        let _ = writeln!(out, "{name}\n{demangled}\n");
    }
}

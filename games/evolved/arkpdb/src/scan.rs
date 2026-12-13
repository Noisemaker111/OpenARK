//! Shared x64 mnemonic classifiers, UTF-8/16/32 binary string readers, C++ demangling, hashing, and worktree-safe index directory resolution.

use iced_x86::Mnemonic;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Normalize a demangled C++ function name to `Namespace::Class::Function`.
pub fn clean_base_name(s: &str) -> String {
    s.split('@')
        .next()
        .unwrap_or("")
        .replace("class ", "")
        .replace("struct ", "")
        .replace(", ", ",")
        .replace(" >", ">")
        .trim()
        .to_string()
}

pub fn demangle_name_only(mangled: &str) -> String {
    if mangled.starts_with('?') {
        let s = msvc_demangler::demangle(mangled, msvc_demangler::DemangleFlags::NAME_ONLY)
            .unwrap_or_else(|_| mangled.to_string());
        clean_base_name(&s)
    } else if mangled.starts_with("_Z") {
        let s = cpp_demangle::Symbol::new(mangled)
            .ok()
            .and_then(|s| {
                s.demangle(
                    &cpp_demangle::DemangleOptions::new()
                        .no_params()
                        .no_return_type(),
                )
                .ok()
            })
            .unwrap_or_else(|| mangled.to_string());
        clean_base_name(&s)
    } else {
        demangle_rust(mangled).unwrap_or_else(|| mangled.to_string())
    }
}

/// `ark_payload::loadfix::install` for a Rust v0 (`_R...`) or legacy (`_ZN...17h<hash>E`) name, without the hash.
pub fn demangle_rust(mangled: &str) -> Option<String> {
    if !(mangled.starts_with("_R") || mangled.starts_with("_ZN")) {
        return None;
    }
    rustc_demangle::try_demangle(mangled).ok().map(|d| format!("{d:#}"))
}

pub fn demangle_full(mangled: &str) -> String {
    if mangled.starts_with('?') {
        msvc_demangler::demangle(mangled, msvc_demangler::DemangleFlags::llvm())
            .unwrap_or_else(|_| mangled.to_string())
    } else {
        mangled.to_string()
    }
}

/// Directory for saved binary indexes, shared safely across git worktrees.
pub fn index_dir() -> PathBuf {
    if let Ok(d) = std::env::var("PDBSCAN_INDEX_DIR") {
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    if let Ok(d) = std::env::var("CARGO_TARGET_DIR") {
        if !d.is_empty() {
            return PathBuf::from(d).join("pdbscan-index");
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc.file_name().and_then(|n| n.to_str()) == Some("target") {
                return anc.join("pdbscan-index");
            }
        }
        if exe.starts_with("/srv/ark/bin") {
            return PathBuf::from("/srv/ark/pdbscan-index");
        }
    }
    if let Some(common_root) = git_common_repo_root() {
        let candidate = common_root.join("target").join("pdbscan-index");
        if candidate.exists() || !Path::new("target/pdbscan-index").exists() {
            return candidate;
        }
    }
    if Path::new("/srv/ark").is_dir() {
        return PathBuf::from("/srv/ark/pdbscan-index");
    }
    PathBuf::from("target").join("pdbscan-index")
}

fn git_common_repo_root() -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let common = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    common.parent().map(|p| p.to_path_buf())
}

/// Fast 128-bit full-content hash of a file (two independent 64-bit lanes mixed per 8-byte word).
pub fn hash_file_128(path: &Path) -> io::Result<[u8; 16]> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut h1: u64 = 0xcbf29ce484222325 ^ len;
    let mut h2: u64 = 0x9e3779b97f4a7c15 ^ len.rotate_left(31);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let slice = &buf[..n];
        let chunks = slice.chunks_exact(8);
        let rem = chunks.remainder();
        for c in chunks {
            let w = u64::from_le_bytes(c.try_into().unwrap());
            h1 = (h1 ^ w).wrapping_mul(0x100000001b3);
            h2 = h2.wrapping_add(w).wrapping_mul(0x9e3779b97f4a7c15);
            h2 ^= h2 >> 29;
        }
        if !rem.is_empty() {
            let mut tail = [0u8; 8];
            tail[..rem.len()].copy_from_slice(rem);
            let w = u64::from_le_bytes(tail);
            h1 = (h1 ^ w).wrapping_mul(0x100000001b3);
            h2 = h2.wrapping_add(w).wrapping_mul(0x9e3779b97f4a7c15);
        }
    }
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&h1.to_le_bytes());
    out[8..16].copy_from_slice(&h2.to_le_bytes());
    Ok(out)
}

/// Cached 128-bit file hash keyed by `(file_len, mtime_sec, mtime_nsec, path_hash)` inside `cache_dir`.
/// Avoids re-reading 80-120 MB binaries on every query while staying 100% identical to [`hash_file_128`].
pub fn hash_file_128_cached(path: &Path, cache_dir: &Path) -> io::Result<[u8; 16]> {
    use std::time::UNIX_EPOCH;
    let meta = std::fs::metadata(path)?;
    let len = meta.len();
    let (mtime_sec, mtime_nsec) = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()))
        .unwrap_or((0, 0));

    let path_str = path.to_string_lossy();
    let mut path_hash: u64 = 0xcbf29ce484222325;
    for &b in path_str.as_bytes() {
        path_hash = (path_hash ^ b as u64).wrapping_mul(0x100000001b3);
    }

    let stem = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("binary");
    let cache_path = cache_dir.join(format!("{stem}-{:08x}.fhash", (path_hash as u32)));

    if let Ok(raw) = std::fs::read(&cache_path) {
        if raw.len() == 44 {
            let c_len = u64::from_le_bytes(raw[0..8].try_into().unwrap());
            let c_sec = u64::from_le_bytes(raw[8..16].try_into().unwrap());
            let c_nsec = u32::from_le_bytes(raw[16..20].try_into().unwrap());
            let c_ph = u64::from_le_bytes(raw[20..28].try_into().unwrap());
            if c_len == len && c_sec == mtime_sec && c_nsec == mtime_nsec && c_ph == path_hash {
                return Ok(raw[28..44].try_into().unwrap());
            }
        }
    }

    let hash = hash_file_128(path)?;
    if std::fs::create_dir_all(cache_dir).is_ok() {
        let mut buf = [0u8; 44];
        buf[0..8].copy_from_slice(&len.to_le_bytes());
        buf[8..16].copy_from_slice(&mtime_sec.to_le_bytes());
        buf[16..20].copy_from_slice(&mtime_nsec.to_le_bytes());
        buf[20..28].copy_from_slice(&path_hash.to_le_bytes());
        buf[28..44].copy_from_slice(&hash);
        let tmp = cache_path.with_extension(format!("fhash.tmp.{}", std::process::id()));
        if std::fs::write(&tmp, buf).is_ok() {
            let _ = std::fs::rename(&tmp, &cache_path);
        }
    }
    Ok(hash)
}

/// Fast fingerprint for huge PDBs (MSF header + file size + first/last 64 KB).
pub fn pdb_fingerprint(path: &Path) -> io::Result<[u8; 16]> {
    use std::io::{Seek, SeekFrom};
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut h1: u64 = 0xcbf29ce484222325 ^ len;
    let mut h2: u64 = 0x9e3779b97f4a7c15 ^ len.rotate_left(17);
    let mut buf = vec![0u8; 64 * 1024];
    let n1 = f.read(&mut buf)?;
    for c in buf[..n1].chunks_exact(8) {
        let w = u64::from_le_bytes(c.try_into().unwrap());
        h1 = (h1 ^ w).wrapping_mul(0x100000001b3);
        h2 = h2.wrapping_add(w).wrapping_mul(0x9e3779b97f4a7c15);
    }
    if len > 64 * 1024 {
        f.seek(SeekFrom::End(-(64 * 1024)))?;
        let n2 = f.read(&mut buf)?;
        for c in buf[..n2].chunks_exact(8) {
            let w = u64::from_le_bytes(c.try_into().unwrap());
            h1 = (h1 ^ w).wrapping_mul(0x100000001b3);
            h2 = h2.wrapping_add(w).wrapping_mul(0x9e3779b97f4a7c15);
        }
    }
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&h1.to_le_bytes());
    out[8..16].copy_from_slice(&h2.to_le_bytes());
    Ok(out)
}

pub fn hex_short(h: &[u8; 16]) -> String {
    let mut s = String::with_capacity(16);
    for b in &h[..8] {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Read a null-terminated printable ASCII/UTF-16LE/UTF-32LE string (`unit` = 1, 2, or 4 bytes).
pub fn read_text_unit(bytes: &[u8], unit: usize, min_len: usize, max_len: usize) -> Option<String> {
    let printable = |c: u32| (0x20..0x7f).contains(&c) || c == 9 || c == 10;
    let mut out = String::new();
    for ch in bytes.chunks_exact(unit).take(max_len) {
        let c = match unit {
            1 => ch[0] as u32,
            2 => u16::from_le_bytes([ch[0], ch[1]]) as u32,
            _ => u32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]),
        };
        if c == 0 {
            return (out.len() >= min_len).then_some(out);
        }
        if !printable(c) {
            return None;
        }
        out.push(c as u8 as char);
    }
    None
}

/// String literal at RVA in PE data sections (UTF-16LE or ASCII, >= 3 printable chars).
pub fn pe_string_at(data_secs: &[(u32, &[u8])], rva: u32) -> Option<(String, bool)> {
    let &(sec_rva, bytes) = data_secs
        .iter()
        .find(|&&(a, b)| rva >= a && (rva - a) < b.len() as u32)?;
    let rest = &bytes[(rva - sec_rva) as usize..];
    if let Some(w) = read_text_unit(rest, 2, 3, 240) {
        return Some((w, true));
    }
    read_text_unit(rest, 1, 3, 240).map(|s| (s, false))
}

pub fn pe_read_bytes<'a>(secs: &'a [(u32, &'a [u8])], rva: u32, len: usize) -> Option<&'a [u8]> {
    let &(sec_rva, bytes) = secs
        .iter()
        .find(|&&(a, b)| rva >= a && ((rva - a) as usize + len) <= b.len())?;
    let off = (rva - sec_rva) as usize;
    Some(&bytes[off..off + len])
}

/// String literal at VA in ELF data sections (UTF-32LE or ASCII, >= 3 printable chars).
pub fn elf_string_at(data_secs: &[(u64, &[u8])], addr: u64) -> Option<String> {
    let &(base, bytes) = data_secs
        .iter()
        .find(|&&(a, b)| addr >= a && addr < a + b.len() as u64)?;
    let rest = &bytes[(addr - base) as usize..];
    read_text_unit(rest, 4, 3, 240).or_else(|| read_text_unit(rest, 1, 3, 240))
}

pub fn elf_read_bytes<'a>(secs: &'a [(u64, &'a [u8])], addr: u64, len: usize) -> Option<&'a [u8]> {
    let &(base, bytes) = secs
        .iter()
        .find(|&&(a, b)| addr >= a && ((addr - a) as usize + len) <= b.len())?;
    let off = (addr - base) as usize;
    Some(&bytes[off..off + len])
}

pub fn is_f32_load_mnemonic(m: Mnemonic) -> bool {
    matches!(
        m,
        Mnemonic::Movss
            | Mnemonic::Addss
            | Mnemonic::Subss
            | Mnemonic::Mulss
            | Mnemonic::Divss
            | Mnemonic::Comiss
            | Mnemonic::Ucomiss
            | Mnemonic::Maxss
            | Mnemonic::Minss
            | Mnemonic::Sqrtss
            | Mnemonic::Cvtss2sd
            | Mnemonic::Vmovss
            | Mnemonic::Vaddss
            | Mnemonic::Vsubss
            | Mnemonic::Vmulss
            | Mnemonic::Vdivss
            | Mnemonic::Vcomiss
            | Mnemonic::Vucomiss
            | Mnemonic::Vmaxss
            | Mnemonic::Vminss
    )
}

pub fn is_f64_load_mnemonic(m: Mnemonic) -> bool {
    matches!(
        m,
        Mnemonic::Movsd
            | Mnemonic::Addsd
            | Mnemonic::Subsd
            | Mnemonic::Mulsd
            | Mnemonic::Divsd
            | Mnemonic::Comisd
            | Mnemonic::Ucomisd
            | Mnemonic::Maxsd
            | Mnemonic::Minsd
            | Mnemonic::Sqrtsd
            | Mnemonic::Cvtsd2ss
            | Mnemonic::Vmovsd
            | Mnemonic::Vaddsd
            | Mnemonic::Vsubsd
            | Mnemonic::Vmulsd
            | Mnemonic::Vdivsd
            | Mnemonic::Vcomisd
            | Mnemonic::Vucomisd
            | Mnemonic::Vmaxsd
            | Mnemonic::Vminsd
    )
}

pub fn is_notable_int_const(v: u64) -> bool {
    let signed = v as i64;
    if (-16..=64).contains(&signed) {
        return false;
    }
    if v <= 65536 && v.is_power_of_two() {
        return false;
    }
    !matches!(
        v,
        0x7fff_ffff
            | 0x8000_0000
            | 0xffff_ffff
            | 0xffff_ffff_ffff_ffff
            | 0x7fff_ffff_ffff_ffff
            | 0x8000_0000_0000_0000
            | 0xcccc_cccc
            | 0xcccc_cccc_cccc_cccc
    )
}

pub fn is_notable_f32(f: f32) -> bool {
    f.is_finite() && f != 0.0 && f.abs() >= 1e-7 && f.abs() <= 1e15
}

pub fn is_notable_f64(f: f64) -> bool {
    f.is_finite() && f != 0.0 && f.abs() >= 1e-12 && f.abs() <= 1e18
}

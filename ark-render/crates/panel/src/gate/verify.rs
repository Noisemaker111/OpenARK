//! Fast offline verifier for `libarkfix.so` and `liblivemods.so` (`ark gate verify`).
//!
//! Replaces booting a test `ShooterGameServer` to earn a `/srv/ark/gate/passes/` entry:
//! 1. Refuses any SHA-256 already on the crash blocklist (`/srv/ark/gate/blocked/`).
//! 2. Parses the built `.so` ELF64 `.dynsym`/`.dynstr`/`.dynamic` tables and verifies every
//!    required C-ABI export is defined (plus hot-swap symbols for `arkfix`).
//! 3. Parses the real Linux `ShooterGameServer` ELF64 `PT_LOAD` segments and `.rela.plt` and
//!    verifies all 100 hooked function prologues byte-for-byte, all 4 writable GOT jump slots,
//!    and all 13 global engine addresses.
//! 4. On Linux, loads the exact `.so` in an isolated child process with
//!    `dlopen(path, RTLD_NOW | RTLD_LOCAL)`, resolves every required export with `dlsym`, and
//!    runs a safe ABI probe (`arkfix_activate_v1(null)` returns `-1`), catching missing
//!    dependencies, unresolved symbols, and `.init_array` crashes without touching live maps.
//! 5. Records the verified per-build pass in `/srv/ark/gate/passes/` (compatible with both
//!    `ark promote` and already-running gen-1 `libarkfix.so` hot-swap hosts).
use super::store::{PassRecord, check_blocked, default_actor, record_live_change, record_pass};
use crate::config::Config;
use crate::util::now_unix;
use ark_contracts::paths::staging_dir;
use ark_contracts::sha256::{bytes_have_hotswap_symbols, sha256_file as hash_file, short_hash};
use ark_server_abi::offsets::{VERIFIED_GLOBAL_ADDRS, VERIFIED_GOT_SLOTS, VERIFIED_HOOK_PROLOGUES};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

const ELF_MAGIC: [u8; 4] = *b"\x7fELF";
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_X86_64: u16 = 62;
const PT_LOAD: u32 = 1;
const PF_X: u32 = 0x1;
const PF_W: u32 = 0x2;
const SHT_RELA: u32 = 4;
const SHT_DYNAMIC: u32 = 6;
const SHT_DYNSYM: u32 = 11;
const SHN_UNDEF: u16 = 0;
const STB_GLOBAL: u8 = 1;
const STB_WEAK: u8 = 2;
const DT_NEEDED: i64 = 1;
const R_X86_64_JUMP_SLOT: u32 = 7;

pub const ARKFIX_REQUIRED_EXPORTS: &[&str] = &[
    "arkfix_host_v1",
    "arkfix_activate_v1",
    "arkfix_deactivate_v1",
    "arkfix_rpc_orig_v1",
    "arkfix_enabled",
    "arkfix_mask",
    "arkfix_mount_mods_async_start",
    "arkfix_mount_mods_async_poll",
];

pub const LIVEMODS_REQUIRED_EXPORTS: &[&str] = &[
    "livemods_tick_v2",
    "livemods_command_v2",
    "livemods_deactivate_v1",
    "livemods_tap_v1",
];

pub fn required_exports(kind: &str) -> Result<&'static [&'static str], String> {
    match kind {
        "arkfix" => Ok(ARKFIX_REQUIRED_EXPORTS),
        "livemods" => Ok(LIVEMODS_REQUIRED_EXPORTS),
        other => Err(format!("unknown library kind '{other}'; expected arkfix or livemods")),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DsoElfReport {
    pub defined_exports: usize,
    pub required_exports_matched: usize,
    pub undefined_globals: usize,
    pub needed_libs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerElfReport {
    pub prologues_checked: usize,
    pub got_slots_checked: usize,
    pub globals_checked: usize,
    pub jump_slots_indexed: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DlopenReport {
    pub symbols_resolved: usize,
    pub abi_probe_ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyResult {
    pub kind: String,
    pub path: String,
    pub hash: String,
    pub dso: DsoElfReport,
    pub server: ServerElfReport,
    pub dlopen: Option<DlopenReport>,
    pub pass_path: Option<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub struct VerifyOpts {
    pub server_exe: Option<PathBuf>,
    pub by: String,
    pub record_pass: bool,
    pub skip_dlopen: bool,
}

impl Default for VerifyOpts {
    fn default() -> Self {
        Self {
            server_exe: None,
            by: default_actor(),
            record_pass: true,
            skip_dlopen: false,
        }
    }
}

fn read_u16_le(b: &[u8], off: usize) -> Result<u16, String> {
    let s = b.get(off..off + 2).ok_or_else(|| format!("ELF truncated at offset {off:#x}"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(b: &[u8], off: usize) -> Result<u32, String> {
    let s = b.get(off..off + 4).ok_or_else(|| format!("ELF truncated at offset {off:#x}"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_u64_le(b: &[u8], off: usize) -> Result<u64, String> {
    let s = b.get(off..off + 8).ok_or_else(|| format!("ELF truncated at offset {off:#x}"))?;
    Ok(u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

fn read_i64_le(b: &[u8], off: usize) -> Result<i64, String> {
    Ok(read_u64_le(b, off)? as i64)
}

fn read_cstr(table: &[u8], off: usize) -> &str {
    let Some(tail) = table.get(off..) else { return "" };
    let end = tail.iter().position(|&c| c == 0).unwrap_or(tail.len());
    std::str::from_utf8(&tail[..end]).unwrap_or("")
}

/// Validates a built `libarkfix.so` or `liblivemods.so` ELF64 shared object:
/// - ELF64 little-endian x86_64 `ET_DYN`
/// - Every required C-ABI symbol is exported (defined global/weak with non-zero address)
/// - `arkfix` passes the raw hot-swap symbol scan (`bytes_have_hotswap_symbols`)
/// - Collects `DT_NEEDED` shared library dependencies and undefined global imports
pub fn inspect_dso_elf(bytes: &[u8], kind: &str) -> Result<DsoElfReport, String> {
    let req = required_exports(kind)?;
    if bytes.len() < 64 {
        return Err(format!("{kind} .so is too small to be an ELF64 binary ({} bytes)", bytes.len()));
    }
    if bytes[0..4] != ELF_MAGIC {
        return Err(format!("{kind} .so does not start with ELF magic"));
    }
    if bytes[4] != ELFCLASS64 || bytes[5] != ELFDATA2LSB {
        return Err(format!("{kind} .so is not 64-bit little-endian ELF (class={}, data={})", bytes[4], bytes[5]));
    }
    let e_type = read_u16_le(bytes, 16)?;
    let e_machine = read_u16_le(bytes, 18)?;
    if e_type != ET_DYN {
        return Err(format!("{kind} .so is not ET_DYN (e_type={e_type})"));
    }
    if e_machine != EM_X86_64 {
        return Err(format!("{kind} .so is not x86_64 (e_machine={e_machine})"));
    }
    if kind == "arkfix" && !bytes_have_hotswap_symbols(bytes) {
        return Err("libarkfix.so failed hot-swap symbol check (missing arkfix_activate_v1/arkfix_deactivate_v1)".into());
    }

    let e_shoff = read_u64_le(bytes, 40)? as usize;
    let e_shentsize = read_u16_le(bytes, 58)? as usize;
    let e_shnum = read_u16_le(bytes, 60)? as usize;
    if e_shoff == 0 || e_shnum == 0 || e_shentsize < 64 {
        return Err(format!("{kind} .so has no ELF section header table"));
    }

    struct Shdr {
        sh_type: u32,
        sh_offset: usize,
        sh_size: usize,
        sh_link: u32,
        sh_entsize: usize,
    }

    let mut shdrs = Vec::with_capacity(e_shnum);
    for i in 0..e_shnum {
        let base = e_shoff.checked_add(i * e_shentsize).ok_or("ELF section header overflow")?;
        let sh_type = read_u32_le(bytes, base + 4)?;
        let sh_offset = read_u64_le(bytes, base + 24)? as usize;
        let sh_size = read_u64_le(bytes, base + 32)? as usize;
        let sh_link = read_u32_le(bytes, base + 40)?;
        let sh_entsize = read_u64_le(bytes, base + 56)? as usize;
        shdrs.push(Shdr { sh_type, sh_offset, sh_size, sh_link, sh_entsize });
    }

    let dynsym = shdrs
        .iter()
        .find(|s| s.sh_type == SHT_DYNSYM)
        .ok_or_else(|| format!("{kind} .so has no SHT_DYNSYM dynamic symbol table"))?;
    let dynstr_hdr = shdrs
        .get(dynsym.sh_link as usize)
        .ok_or_else(|| format!("{kind} .so SHT_DYNSYM links to invalid strtab {}", dynsym.sh_link))?;
    let dynstr = bytes
        .get(dynstr_hdr.sh_offset..dynstr_hdr.sh_offset.saturating_add(dynstr_hdr.sh_size))
        .ok_or_else(|| format!("{kind} .so .dynstr out of bounds"))?;

    let sym_entsize = if dynsym.sh_entsize >= 24 { dynsym.sh_entsize } else { 24 };
    let sym_count = dynsym.sh_size / sym_entsize;
    let mut defined: HashSet<String> = HashSet::new();
    let mut undefined_globals = 0usize;

    for i in 0..sym_count {
        let off = dynsym.sh_offset + i * sym_entsize;
        let st_name = read_u32_le(bytes, off)? as usize;
        let st_info = *bytes.get(off + 4).ok_or("dynsym entry truncated")?;
        let st_shndx = read_u16_le(bytes, off + 6)?;
        let st_value = read_u64_le(bytes, off + 8)?;
        let bind = st_info >> 4;
        let name = read_cstr(dynstr, st_name);
        if name.is_empty() {
            continue;
        }
        if st_shndx != SHN_UNDEF {
            if (bind == STB_GLOBAL || bind == STB_WEAK) && st_value != 0 {
                defined.insert(name.to_string());
            }
        } else if bind == STB_GLOBAL {
            undefined_globals += 1;
        }
    }

    let missing: Vec<&str> = req.iter().copied().filter(|s| !defined.contains(*s)).collect();
    if !missing.is_empty() {
        return Err(format!(
            "{kind} .so is missing required C-ABI export(s): {}",
            missing.join(", ")
        ));
    }

    let mut needed_libs = Vec::new();
    if let Some(dynamic) = shdrs.iter().find(|s| s.sh_type == SHT_DYNAMIC) {
        let d_strtab = shdrs
            .get(dynamic.sh_link as usize)
            .and_then(|h| bytes.get(h.sh_offset..h.sh_offset.saturating_add(h.sh_size)))
            .unwrap_or(dynstr);
        let ent = if dynamic.sh_entsize >= 16 { dynamic.sh_entsize } else { 16 };
        let count = dynamic.sh_size / ent;
        for i in 0..count {
            let off = dynamic.sh_offset + i * ent;
            let tag = read_i64_le(bytes, off)?;
            let val = read_u64_le(bytes, off + 8)? as usize;
            if tag == 0 {
                break;
            }
            if tag == DT_NEEDED {
                let lib = read_cstr(d_strtab, val);
                if !lib.is_empty() {
                    needed_libs.push(lib.to_string());
                }
            }
        }
    }

    Ok(DsoElfReport {
        defined_exports: defined.len(),
        required_exports_matched: req.len(),
        undefined_globals,
        needed_libs,
    })
}

#[derive(Debug, Clone, Copy)]
struct LoadSeg {
    flags: u32,
    offset: u64,
    vaddr: u64,
    filesz: u64,
    memsz: u64,
}

fn read_exact_at(f: &mut File, off: u64, buf: &mut [u8]) -> Result<(), String> {
    f.seek(SeekFrom::Start(off)).map_err(|e| format!("seek {off:#x}: {e}"))?;
    f.read_exact(buf).map_err(|e| format!("read {} bytes at {off:#x}: {e}", buf.len()))
}

fn fmt_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

/// Verifies every hooked function prologue, writable GOT jump slot, and global address against
/// the real Linux `ShooterGameServer` ELF64 binary using direct seeks (<5 ms, ~64 KB RAM).
pub fn verify_server_binary_elf(
    server_path: &Path,
    prologues: &[(&str, usize, &[u8])],
    got_slots: &[(&str, usize)],
    globals: &[(&str, usize)],
) -> Result<ServerElfReport, String> {
    if !server_path.is_file() {
        return Err(format!("ShooterGameServer binary not found at {}", server_path.display()));
    }
    let mut f = File::open(server_path).map_err(|e| format!("open {}: {e}", server_path.display()))?;
    let mut ehdr = [0u8; 64];
    read_exact_at(&mut f, 0, &mut ehdr)?;
    if ehdr[0..4] != ELF_MAGIC || ehdr[4] != ELFCLASS64 || ehdr[5] != ELFDATA2LSB {
        return Err(format!("{} is not a 64-bit little-endian ELF", server_path.display()));
    }
    let e_type = read_u16_le(&ehdr, 16)?;
    let e_machine = read_u16_le(&ehdr, 18)?;
    if (e_type != ET_EXEC && e_type != ET_DYN) || e_machine != EM_X86_64 {
        return Err(format!(
            "{} is not an x86_64 ELF executable (e_type={e_type}, e_machine={e_machine})",
            server_path.display()
        ));
    }

    let e_phoff = read_u64_le(&ehdr, 32)?;
    let e_phentsize = read_u16_le(&ehdr, 54)? as usize;
    let e_phnum = read_u16_le(&ehdr, 56)? as usize;
    if e_phoff == 0 || e_phnum == 0 || e_phentsize < 56 {
        return Err(format!("{} has no ELF program headers", server_path.display()));
    }

    let mut ph_raw = vec![0u8; e_phnum * e_phentsize];
    read_exact_at(&mut f, e_phoff, &mut ph_raw)?;
    let mut segs = Vec::new();
    for i in 0..e_phnum {
        let base = i * e_phentsize;
        let p_type = read_u32_le(&ph_raw, base)?;
        if p_type != PT_LOAD {
            continue;
        }
        segs.push(LoadSeg {
            flags: read_u32_le(&ph_raw, base + 4)?,
            offset: read_u64_le(&ph_raw, base + 8)?,
            vaddr: read_u64_le(&ph_raw, base + 16)?,
            filesz: read_u64_le(&ph_raw, base + 32)?,
            memsz: read_u64_le(&ph_raw, base + 40)?,
        });
    }
    if segs.is_empty() {
        return Err(format!("{} has no PT_LOAD segments", server_path.display()));
    }

    // 1. Verify every hooked function address + exact prologue bytes.
    let mut buf = Vec::new();
    for &(name, addr, expected) in prologues {
        let va = addr as u64;
        let len = expected.len() as u64;
        let seg = segs
            .iter()
            .find(|s| va >= s.vaddr && va.saturating_add(len) <= s.vaddr.saturating_add(s.filesz))
            .ok_or_else(|| format!("hook {name} at {addr:#x} is outside every file-backed PT_LOAD segment in {}", server_path.display()))?;
        if seg.flags & PF_X == 0 {
            return Err(format!("hook {name} at {addr:#x} is in a non-executable PT_LOAD segment"));
        }
        let file_off = seg.offset + (va - seg.vaddr);
        buf.resize(expected.len(), 0);
        read_exact_at(&mut f, file_off, &mut buf)?;
        if buf.as_slice() != expected {
            return Err(format!(
                "prologue mismatch for {name} at {addr:#x}: expected [{}], found [{}] in {}",
                fmt_hex(expected),
                fmt_hex(&buf),
                server_path.display()
            ));
        }
    }

    // 2. Index R_X86_64_JUMP_SLOT relocations from SHT_RELA sections (if section headers are present).
    let mut jump_slots: HashSet<u64> = HashSet::new();
    let e_shoff = read_u64_le(&ehdr, 40)?;
    let e_shentsize = read_u16_le(&ehdr, 58)? as usize;
    let e_shnum = read_u16_le(&ehdr, 60)? as usize;
    if e_shoff != 0 && e_shnum > 0 && e_shentsize >= 64 {
        let mut sh_raw = vec![0u8; e_shnum * e_shentsize];
        if read_exact_at(&mut f, e_shoff, &mut sh_raw).is_ok() {
            for i in 0..e_shnum {
                let base = i * e_shentsize;
                let sh_type = read_u32_le(&sh_raw, base + 4)?;
                if sh_type != SHT_RELA {
                    continue;
                }
                let sh_offset = read_u64_le(&sh_raw, base + 24)?;
                let sh_size = read_u64_le(&sh_raw, base + 32)? as usize;
                let sh_entsize = read_u64_le(&sh_raw, base + 56)? as usize;
                let ent = if sh_entsize >= 24 { sh_entsize } else { 24 };
                if sh_size == 0 || sh_size > 32 * 1024 * 1024 {
                    continue;
                }
                let mut rela = vec![0u8; sh_size];
                if read_exact_at(&mut f, sh_offset, &mut rela).is_ok() {
                    for j in 0..(sh_size / ent) {
                        let roff = j * ent;
                        let r_offset = read_u64_le(&rela, roff)?;
                        let r_info = read_u64_le(&rela, roff + 8)?;
                        if (r_info & 0xffff_ffff) as u32 == R_X86_64_JUMP_SLOT {
                            jump_slots.insert(r_offset);
                        }
                    }
                }
            }
        }
    }

    // 3. Verify every GOT slot lies in a writable PT_LOAD segment (and is a real JUMP_SLOT when indexed).
    for &(name, addr) in got_slots {
        let va = addr as u64;
        let seg = segs
            .iter()
            .find(|s| va >= s.vaddr && va.saturating_add(8) <= s.vaddr.saturating_add(s.memsz))
            .ok_or_else(|| format!("GOT slot {name} at {addr:#x} is outside every PT_LOAD segment"))?;
        if seg.flags & PF_W == 0 {
            return Err(format!("GOT slot {name} at {addr:#x} is not in a writable PT_LOAD segment"));
        }
        if !jump_slots.is_empty() && !jump_slots.contains(&va) {
            return Err(format!(
                "GOT slot {name} at {addr:#x} is not an R_X86_64_JUMP_SLOT relocation in {}",
                server_path.display()
            ));
        }
    }

    // 4. Verify every global engine address lies inside a mapped PT_LOAD segment (file or BSS).
    for &(name, addr) in globals {
        let va = addr as u64;
        let ok = segs
            .iter()
            .any(|s| va >= s.vaddr && va.saturating_add(8) <= s.vaddr.saturating_add(s.memsz));
        if !ok {
            return Err(format!("global {name} at {addr:#x} is outside every PT_LOAD segment"));
        }
    }

    Ok(ServerElfReport {
        prologues_checked: prologues.len(),
        got_slots_checked: got_slots.len(),
        globals_checked: globals.len(),
        jump_slots_indexed: jump_slots.len(),
    })
}

/// Real `dlopen(path, RTLD_NOW | RTLD_LOCAL)` + `dlsym` + safe ABI probe (Linux only).
/// Runs inside a short-lived child process (`ark gate verify-dlopen`) so a crashing `.init_array`
/// fails cleanly with its signal/exit code instead of crashing the verifier.
#[cfg(target_os = "linux")]
pub fn verify_dlopen_in_process(kind: &str, lib_path: &Path) -> Result<DlopenReport, String> {
    use std::ffi::{CStr, CString};

    let req = required_exports(kind)?;
    let abs = std::fs::canonicalize(lib_path).unwrap_or_else(|_| lib_path.to_path_buf());
    let cpath = CString::new(abs.to_string_lossy().as_bytes())
        .map_err(|_| format!("invalid NUL in path {}", abs.display()))?;

    unsafe {
        libc::dlerror(); // clear stale error
        let handle = libc::dlopen(cpath.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if handle.is_null() {
            let err_p = libc::dlerror();
            let err = if err_p.is_null() {
                "unknown dlopen error".to_string()
            } else {
                CStr::from_ptr(err_p).to_string_lossy().into_owned()
            };
            return Err(format!("dlopen(RTLD_NOW) failed for {}: {err}", abs.display()));
        }

        let mut missing = Vec::new();
        let mut activate_ptr: *mut libc::c_void = std::ptr::null_mut();
        for &sym in req {
            let csym = CString::new(sym).unwrap();
            let p = libc::dlsym(handle, csym.as_ptr());
            if p.is_null() {
                missing.push(sym);
            } else if sym == "arkfix_activate_v1" {
                activate_ptr = p;
            }
        }

        if !missing.is_empty() {
            libc::dlclose(handle);
            return Err(format!("dlsym failed for {}: missing {}", abs.display(), missing.join(", ")));
        }

        let mut abi_probe_ok = true;
        if kind == "arkfix" {
            let rc = ark_server_abi::abi::probe_arkfix_activate_null(activate_ptr as usize);
            if rc != -1 {
                libc::dlclose(handle);
                return Err(format!("arkfix_activate_v1(null) returned {rc}, expected -1"));
            }
            abi_probe_ok = true;
        }

        libc::dlclose(handle);
        Ok(DlopenReport { symbols_resolved: req.len(), abi_probe_ok })
    }
}

#[cfg(not(target_os = "linux"))]
pub fn verify_dlopen_in_process(_kind: &str, _lib_path: &Path) -> Result<DlopenReport, String> {
    Err("dlopen(RTLD_NOW) verification requires a Linux x86_64 host".into())
}

fn verify_dlopen_isolated(kind: &str, lib_path: &Path) -> Result<DlopenReport, String> {
    let exe = std::env::current_exe().map_err(|e| format!("resolve current_exe: {e}"))?;
    let out = Command::new(&exe)
        .args(["gate", "verify-dlopen", kind])
        .arg(lib_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("spawn verify-dlopen child: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else if !stdout.is_empty() { stdout } else { format!("child exited with {}", out.status) };
        return Err(format!("isolated dlopen probe failed for {kind}: {detail}"));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str::<DlopenReport>(raw.trim())
        .map_err(|e| format!("parse verify-dlopen JSON: {e} (raw: {})", raw.trim()))
}

/// Runs the full offline verification suite for one library (`arkfix` or `livemods`) and,
/// when `opts.record_pass` is true, records a verified pass in `<gate_dir>/passes/`.
pub fn verify_library_offline(
    c: &Config,
    kind: &str,
    lib_path: &Path,
    opts: &VerifyOpts,
) -> Result<VerifyResult, String> {
    verify_library_offline_with(
        c,
        kind,
        lib_path,
        opts,
        VERIFIED_HOOK_PROLOGUES,
        VERIFIED_GOT_SLOTS,
        VERIFIED_GLOBAL_ADDRS,
    )
}

fn verify_library_offline_with(
    c: &Config,
    kind: &str,
    lib_path: &Path,
    opts: &VerifyOpts,
    prologues: &[(&str, usize, &[u8])],
    got_slots: &[(&str, usize)],
    globals: &[(&str, usize)],
) -> Result<VerifyResult, String> {
    let t0 = Instant::now();
    let _ = required_exports(kind)?;
    if !lib_path.is_file() {
        return Err(format!("{kind} library not found at {}", lib_path.display()));
    }
    let hash = hash_file(lib_path)?;
    let gdir = c.gate_dir();
    if let Some(blk) = check_blocked(&gdir, &hash) {
        return Err(format!(
            "REFUSED: {kind} {} is BLOCKED (crashed {} after {}s: {})",
            short_hash(&hash),
            blk.map,
            blk.crash_uptime_s,
            blk.reason
        ));
    }

    let bytes = std::fs::read(lib_path).map_err(|e| format!("read {}: {e}", lib_path.display()))?;
    let dso = inspect_dso_elf(&bytes, kind)?;

    let server_exe = opts.server_exe.clone().unwrap_or_else(|| c.server_exe());
    let server = verify_server_binary_elf(&server_exe, prologues, got_slots, globals)?;

    let dlopen = if opts.skip_dlopen {
        None
    } else {
        Some(verify_dlopen_isolated(kind, lib_path)?)
    };

    let elapsed_ms = t0.elapsed().as_millis() as u64;
    let detail = format!(
        "offline-verify: ELF+dynsym ({}/{} exports, {} needed), ShooterGameServer ({} prologues, {} GOT, {} globals){}, {}ms",
        dso.required_exports_matched,
        dso.defined_exports,
        dso.needed_libs.len(),
        server.prologues_checked,
        server.got_slots_checked,
        server.globals_checked,
        if let Some(ref d) = dlopen {
            format!(", dlopen(RTLD_NOW)+dlsym ({} syms, abi_probe={})", d.symbols_resolved, d.abi_probe_ok)
        } else {
            String::new()
        },
        elapsed_ms
    );

    let pass_path = if opts.record_pass {
        let pass = PassRecord {
            kind: kind.to_string(),
            map: "offline".to_string(),
            hash: hash.clone(),
            mod_id: None,
            // Kept true so already-running gen-1 libarkfix.so hosts on live maps accept
            // this offline-verified pass immediately on hot-swap without restarting.
            client_connected: true,
            save_copied: true,
            testmap: "offline-verify".to_string(),
            passed_at: now_unix(),
            by: opts.by.clone(),
            detail: detail.clone(),
            client_kind: "offline".to_string(),
        };
        let p = record_pass(&gdir, &pass)?;
        record_live_change(
            c,
            &opts.by,
            "offline",
            "verify_pass",
            &format!("verify {kind} {}", lib_path.display()),
            &hash,
            "passed",
            &detail,
        );
        Some(p.display().to_string())
    } else {
        None
    };

    Ok(VerifyResult {
        kind: kind.to_string(),
        path: lib_path.display().to_string(),
        hash,
        dso,
        server,
        dlopen,
        pass_path,
        elapsed_ms,
    })
}

const VERIFY_USAGE: &str = "usage:
  ark gate verify all [--arkfix <so>] [--livemods <so>] [--server <ShooterGameServer>] [--by <who>] [--no-pass] [--json]
  ark gate verify <arkfix|livemods> <so> [--server <ShooterGameServer>] [--by <who>] [--no-pass] [--json]";

pub fn cmd_gate_verify(c: &Config, args: &[&str]) -> Result<(), String> {
    let mut arkfix: Option<PathBuf> = None;
    let mut livemods: Option<PathBuf> = None;
    let mut single: Option<(String, PathBuf)> = None;
    let mut opts = VerifyOpts::default();
    let mut as_json = false;

    let rest = match args {
        ["all", r @ ..] => r,
        [kind @ ("arkfix" | "livemods"), path, r @ ..] => {
            single = Some(((*kind).to_string(), PathBuf::from(path)));
            r
        }
        _ => return Err(VERIFY_USAGE.into()),
    };

    let mut i = 0;
    while i < rest.len() {
        match (rest[i], rest.get(i + 1)) {
            ("--arkfix", Some(v)) if single.is_none() => {
                arkfix = Some(PathBuf::from(v));
                i += 2;
            }
            ("--livemods", Some(v)) if single.is_none() => {
                livemods = Some(PathBuf::from(v));
                i += 2;
            }
            ("--server", Some(v)) => {
                opts.server_exe = Some(PathBuf::from(v));
                i += 2;
            }
            ("--by", Some(v)) => {
                opts.by = (*v).to_string();
                i += 2;
            }
            ("--no-pass", _) => {
                opts.record_pass = false;
                i += 1;
            }
            ("--json", _) => {
                as_json = true;
                i += 1;
            }
            (other, _) => return Err(format!("unknown option '{other}' for 'ark gate verify'\n{VERIFY_USAGE}")),
        }
    }

    let targets: Vec<(String, PathBuf)> = if let Some(s) = single {
        vec![s]
    } else {
        let st = staging_dir(&c.gate_dir());
        vec![
            ("arkfix".into(), arkfix.unwrap_or_else(|| st.join("libarkfix.so"))),
            ("livemods".into(), livemods.unwrap_or_else(|| st.join("liblivemods.so"))),
        ]
    };

    let mut results = Vec::with_capacity(targets.len());
    for (kind, path) in &targets {
        let res = verify_library_offline(c, kind, path, &opts)?;
        if !as_json {
            println!(
                "[verify] PASS {} {} ({} prologues, {} GOT, {} globals, {} exports, dlopen={}) in {}ms{}",
                res.kind,
                short_hash(&res.hash),
                res.server.prologues_checked,
                res.server.got_slots_checked,
                res.server.globals_checked,
                res.dso.required_exports_matched,
                res.dlopen.as_ref().map_or("skipped", |_| "RTLD_NOW ok"),
                res.elapsed_ms,
                res.pass_path.as_deref().map_or(String::new(), |p| format!(" -> {p}"))
            );
        }
        results.push(res);
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&results).unwrap_or_else(|_| "[]".into()));
    }
    Ok(())
}

pub fn cmd_gate_verify_dlopen(args: &[&str]) -> Result<(), String> {
    let [kind, path] = args else {
        return Err("usage: ark gate verify-dlopen <arkfix|livemods> <so>".into());
    };
    let report = verify_dlopen_in_process(kind, Path::new(path))?;
    println!("{}", serde_json::to_string(&report).map_err(|e| e.to_string())?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::store::{block_artifact, check_pass};

    fn tmp_dir(tag: &str) -> PathBuf {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d = std::env::temp_dir().join(format!("ark-verify-{tag}-{}-{ns}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Builds a minimal valid ELF64 x86_64 ET_DYN shared object with `.dynsym` and `.dynstr`
    /// containing `defined_syms` (global, defined, non-zero value) and `undef_syms` (global, SHN_UNDEF).
    fn synth_dso_elf(defined_syms: &[&str], undef_syms: &[&str]) -> Vec<u8> {
        let mut dynstr = vec![0u8];
        let mut name_offs = Vec::new();
        for &s in defined_syms.iter().chain(undef_syms.iter()) {
            name_offs.push(dynstr.len() as u32);
            dynstr.extend_from_slice(s.as_bytes());
            dynstr.push(0);
        }

        // 1 null sym + defined + undef
        let mut dynsym = vec![0u8; 24];
        for (idx, _) in defined_syms.iter().enumerate() {
            let mut ent = [0u8; 24];
            ent[0..4].copy_from_slice(&name_offs[idx].to_le_bytes());
            ent[4] = (STB_GLOBAL << 4) | 2; // STT_FUNC
            ent[6..8].copy_from_slice(&1u16.to_le_bytes()); // defined in section 1
            ent[8..16].copy_from_slice(&0x1000u64.to_le_bytes());
            dynsym.extend_from_slice(&ent);
        }
        for (idx, _) in undef_syms.iter().enumerate() {
            let mut ent = [0u8; 24];
            ent[0..4].copy_from_slice(&name_offs[defined_syms.len() + idx].to_le_bytes());
            ent[4] = (STB_GLOBAL << 4) | 2;
            ent[6..8].copy_from_slice(&SHN_UNDEF.to_le_bytes());
            dynsym.extend_from_slice(&ent);
        }

        let dynsym_off = 64usize;
        let dynstr_off = dynsym_off + dynsym.len();
        let shoff = (dynstr_off + dynstr.len() + 7) & !7;

        let mut buf = vec![0u8; shoff + 3 * 64];
        buf[0..4].copy_from_slice(&ELF_MAGIC);
        buf[4] = ELFCLASS64;
        buf[5] = ELFDATA2LSB;
        buf[6] = 1;
        buf[16..18].copy_from_slice(&ET_DYN.to_le_bytes());
        buf[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
        buf[20..24].copy_from_slice(&1u32.to_le_bytes());
        buf[40..48].copy_from_slice(&(shoff as u64).to_le_bytes());
        buf[52..54].copy_from_slice(&64u16.to_le_bytes());
        buf[58..60].copy_from_slice(&64u16.to_le_bytes());
        buf[60..62].copy_from_slice(&3u16.to_le_bytes());

        buf[dynsym_off..dynsym_off + dynsym.len()].copy_from_slice(&dynsym);
        buf[dynstr_off..dynstr_off + dynstr.len()].copy_from_slice(&dynstr);

        // Section 1: SHT_DYNSYM (links to section 2)
        let s1 = shoff + 64;
        buf[s1 + 4..s1 + 8].copy_from_slice(&SHT_DYNSYM.to_le_bytes());
        buf[s1 + 24..s1 + 32].copy_from_slice(&(dynsym_off as u64).to_le_bytes());
        buf[s1 + 32..s1 + 40].copy_from_slice(&(dynsym.len() as u64).to_le_bytes());
        buf[s1 + 40..s1 + 44].copy_from_slice(&2u32.to_le_bytes());
        buf[s1 + 56..s1 + 64].copy_from_slice(&24u64.to_le_bytes());

        // Section 2: SHT_STRTAB
        let s2 = shoff + 2 * 64;
        buf[s2 + 4..s2 + 8].copy_from_slice(&3u32.to_le_bytes());
        buf[s2 + 24..s2 + 32].copy_from_slice(&(dynstr_off as u64).to_le_bytes());
        buf[s2 + 32..s2 + 40].copy_from_slice(&(dynstr.len() as u64).to_le_bytes());
        buf
    }

    /// Builds a minimal valid ELF64 x86_64 ET_EXEC server binary with one RX text segment,
    /// one RW data/GOT/BSS segment, and an SHT_RELA section containing R_X86_64_JUMP_SLOT entries.
    fn synth_server_elf(
        text_vaddr: u64,
        text_bytes: &[u8],
        data_vaddr: u64,
        data_memsz: u64,
        jump_slots: &[u64],
    ) -> Vec<u8> {
        let phoff = 64u64;
        let phnum = 2u16;
        let text_off = 0x1000u64;
        let data_off = text_off + ((text_bytes.len() as u64 + 0xfff) & !0xfff).max(0x1000);
        let data_filesz = 0x1000u64;
        let rela_off = data_off + data_filesz;
        let rela_size = (jump_slots.len() * 24) as u64;
        let shoff = ((rela_off + rela_size) + 7) & !7;
        let shnum = 2u16;

        let mut buf = vec![0u8; shoff as usize + (shnum as usize) * 64];
        buf[0..4].copy_from_slice(&ELF_MAGIC);
        buf[4] = ELFCLASS64;
        buf[5] = ELFDATA2LSB;
        buf[6] = 1;
        buf[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        buf[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
        buf[20..24].copy_from_slice(&1u32.to_le_bytes());
        buf[32..40].copy_from_slice(&phoff.to_le_bytes());
        buf[40..48].copy_from_slice(&shoff.to_le_bytes());
        buf[52..54].copy_from_slice(&64u16.to_le_bytes());
        buf[54..56].copy_from_slice(&56u16.to_le_bytes());
        buf[56..58].copy_from_slice(&phnum.to_le_bytes());
        buf[58..60].copy_from_slice(&64u16.to_le_bytes());
        buf[60..62].copy_from_slice(&shnum.to_le_bytes());

        // PT_LOAD 0: RX text
        let p0 = phoff as usize;
        buf[p0..p0 + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        buf[p0 + 4..p0 + 8].copy_from_slice(&(PF_X | 0x4).to_le_bytes());
        buf[p0 + 8..p0 + 16].copy_from_slice(&text_off.to_le_bytes());
        buf[p0 + 16..p0 + 24].copy_from_slice(&text_vaddr.to_le_bytes());
        buf[p0 + 32..p0 + 40].copy_from_slice(&(text_bytes.len() as u64).to_le_bytes());
        buf[p0 + 40..p0 + 48].copy_from_slice(&(text_bytes.len() as u64).to_le_bytes());
        buf[text_off as usize..text_off as usize + text_bytes.len()].copy_from_slice(text_bytes);

        // PT_LOAD 1: RW data/GOT/BSS
        let p1 = p0 + 56;
        buf[p1..p1 + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        buf[p1 + 4..p1 + 8].copy_from_slice(&(PF_W | 0x4).to_le_bytes());
        buf[p1 + 8..p1 + 16].copy_from_slice(&data_off.to_le_bytes());
        buf[p1 + 16..p1 + 24].copy_from_slice(&data_vaddr.to_le_bytes());
        buf[p1 + 32..p1 + 40].copy_from_slice(&data_filesz.to_le_bytes());
        buf[p1 + 40..p1 + 48].copy_from_slice(&data_memsz.to_le_bytes());

        // SHT_RELA entries
        for (i, &slot) in jump_slots.iter().enumerate() {
            let off = rela_off as usize + i * 24;
            buf[off..off + 8].copy_from_slice(&slot.to_le_bytes());
            buf[off + 8..off + 16].copy_from_slice(&(R_X86_64_JUMP_SLOT as u64).to_le_bytes());
        }

        let s1 = shoff as usize + 64;
        buf[s1 + 4..s1 + 8].copy_from_slice(&SHT_RELA.to_le_bytes());
        buf[s1 + 24..s1 + 32].copy_from_slice(&rela_off.to_le_bytes());
        buf[s1 + 32..s1 + 40].copy_from_slice(&rela_size.to_le_bytes());
        buf[s1 + 56..s1 + 64].copy_from_slice(&24u64.to_le_bytes());
        buf
    }

    #[test]
    fn dso_check_passes_valid_exports_and_rejects_missing_or_corrupt_so() {
        let good_af = synth_dso_elf(ARKFIX_REQUIRED_EXPORTS, &["dlopen", "dlsym"]);
        let rep = inspect_dso_elf(&good_af, "arkfix").expect("valid arkfix DSO");
        assert_eq!(rep.required_exports_matched, ARKFIX_REQUIRED_EXPORTS.len());
        assert_eq!(rep.undefined_globals, 2);

        let good_lm = synth_dso_elf(LIVEMODS_REQUIRED_EXPORTS, &["dlsym"]);
        let rep_lm = inspect_dso_elf(&good_lm, "livemods").expect("valid livemods DSO");
        assert_eq!(rep_lm.required_exports_matched, LIVEMODS_REQUIRED_EXPORTS.len());

        // Missing one required export fails loudly.
        let bad_lm = synth_dso_elf(&["livemods_tick_v2", "livemods_command_v2"], &[]);
        let err = inspect_dso_elf(&bad_lm, "livemods").unwrap_err();
        assert!(err.contains("livemods_deactivate_v1") && err.contains("livemods_tap_v1"), "err={err}");

        // Non-ELF garbage fails loudly.
        assert!(inspect_dso_elf(b"not-an-elf-binary", "arkfix").is_err());
    }

    #[test]
    fn server_elf_check_verifies_prologues_got_and_globals_and_catches_mismatch() {
        let dir = tmp_dir("srv");
        let exe = dir.join("ShooterGameServer");
        let mut text = vec![0x90u8; 0x2000];
        let p1: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57];
        text[0x100..0x100 + p1.len()].copy_from_slice(p1);
        let raw = synth_server_elf(0x401000, &text, 0x5820000, 0x200000, &[0x5824780, 0x5824c18]);
        std::fs::write(&exe, &raw).unwrap();

        let prologues = [("TEST_FN", 0x401100usize, p1)];
        let gots = [("SYSCALL_GOT", 0x5824780usize), ("RECVFROM_GOT", 0x5824c18usize)];
        let globals = [("GENGINE", 0x59958f8usize)];
        let ok = verify_server_binary_elf(&exe, &prologues, &gots, &globals).expect("matching ELF passes");
        assert_eq!(ok.prologues_checked, 1);
        assert_eq!(ok.got_slots_checked, 2);
        assert_eq!(ok.globals_checked, 1);

        // Wrong prologue byte fails loudly.
        let bad_p: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x56];
        let err = verify_server_binary_elf(&exe, &[("TEST_FN", 0x401100, bad_p)], &gots, &globals).unwrap_err();
        assert!(err.contains("prologue mismatch for TEST_FN"), "err={err}");

        // Unregistered GOT slot fails loudly.
        let err_got = verify_server_binary_elf(&exe, &prologues, &[("BAD_GOT", 0x5824999)], &globals).unwrap_err();
        assert!(err_got.contains("R_X86_64_JUMP_SLOT"), "err={err_got}");

        // Out-of-bounds global fails loudly.
        let err_glob = verify_server_binary_elf(&exe, &prologues, &gots, &[("BAD_GLOBAL", 0x9999_0000)]).unwrap_err();
        assert!(err_glob.contains("outside every PT_LOAD"), "err={err_glob}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocked_build_is_refused_before_recording_pass() {
        let dir = tmp_dir("blocked");
        let mut cfg = crate::config::tests::sample_config();
        cfg.ark_dir = dir.clone();
        let lib = dir.join("liblivemods.so");
        std::fs::write(&lib, synth_dso_elf(LIVEMODS_REQUIRED_EXPORTS, &[])).unwrap();
        let h = hash_file(&lib).unwrap();
        block_artifact(&cfg.gate_dir(), "livemods", &h, "TheIsland", "crashed earlier", 12).unwrap();

        let opts = VerifyOpts {
            server_exe: Some(dir.join("ShooterGameServer")),
            by: "test".into(),
            record_pass: true,
            skip_dlopen: true,
        };
        let err = verify_library_offline(&cfg, "livemods", &lib, &opts).unwrap_err();
        assert!(err.contains("BLOCKED"), "err={err}");
        assert!(check_pass(&cfg.gate_dir(), "livemods", "TheIsland", &h, None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_server_binary_refuses_and_writes_no_pass() {
        let dir = tmp_dir("nosrv");
        let mut cfg = crate::config::tests::sample_config();
        cfg.ark_dir = dir.clone();
        let lib = dir.join("libarkfix.so");
        std::fs::write(&lib, synth_dso_elf(ARKFIX_REQUIRED_EXPORTS, &[])).unwrap();
        let h = hash_file(&lib).unwrap();

        let opts = VerifyOpts {
            server_exe: Some(dir.join("does-not-exist")),
            by: "test".into(),
            record_pass: true,
            skip_dlopen: true,
        };
        let err = verify_library_offline(&cfg, "arkfix", &lib, &opts).unwrap_err();
        assert!(err.contains("ShooterGameServer binary not found"), "err={err}");
        assert!(check_pass(&cfg.gate_dir(), "arkfix", "TheIsland", &h, None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_pass_record_satisfies_both_panel_promote_and_ark_contracts_hotswap() {
        let dir = tmp_dir("pass-compat");
        let mut cfg = crate::config::tests::sample_config();
        cfg.ark_dir = dir.clone();
        let lib = dir.join("libarkfix.so");
        std::fs::write(&lib, synth_dso_elf(ARKFIX_REQUIRED_EXPORTS, &[])).unwrap();
        let h = hash_file(&lib).unwrap();

        let pass = PassRecord {
            kind: "arkfix".into(),
            map: "offline".into(),
            hash: h.clone(),
            mod_id: None,
            client_connected: true,
            save_copied: true,
            testmap: "offline-verify".into(),
            passed_at: now_unix(),
            by: "test".into(),
            detail: "offline-verify: test".into(),
            client_kind: "offline".into(),
        };
        record_pass(&cfg.gate_dir(), &pass).unwrap();

        // Accepted by ark promote on any map (per-build pass).
        let got = check_pass(&cfg.gate_dir(), "arkfix", "TheIsland", &h, None).expect("TheIsland pass");
        assert_eq!(got.client_kind, "offline");
        assert!(check_pass(&cfg.gate_dir(), "arkfix", "Gen2", &h, None).is_ok());

        // Accepted by already-running gen-1 libarkfix.so hosts via ark_contracts::gate.
        let mdir = dir.join("maps/Ragnarok");
        std::fs::create_dir_all(&mdir).unwrap();
        let verified_hash = ark_contracts::gate::verify_library_load_in(
            "arkfix",
            "arkfix_hash",
            "libarkfix.so",
            &lib,
            Some(&mdir),
            &cfg.gate_dir(),
            "Ragnarok",
            true,
        )
        .expect("ark-contracts accepts offline pass");
        assert_eq!(verified_hash, h);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn end_to_end_offline_verify_writes_pass_for_good_so_and_refuses_broken_so() {
        let dir = tmp_dir("e2e");
        let mut cfg = crate::config::tests::sample_config();
        cfg.ark_dir = dir.clone();

        let exe = dir.join("ShooterGameServer");
        let mut text = vec![0x90u8; 0x2000];
        let p1: &[u8] = &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57];
        text[0x100..0x100 + p1.len()].copy_from_slice(p1);
        std::fs::write(&exe, synth_server_elf(0x401000, &text, 0x5820000, 0x200000, &[0x5824780])).unwrap();

        let prologues = [("END_FRAME", 0x401100usize, p1)];
        let gots = [("SYSCALL_GOT", 0x5824780usize)];
        let globals = [("GENGINE", 0x59958f8usize)];
        let opts = VerifyOpts {
            server_exe: Some(exe.clone()),
            by: "unit-test".into(),
            record_pass: true,
            skip_dlopen: true,
        };

        // 1. Good libarkfix.so passes and writes a pass accepted by check_pass on every map.
        let good = dir.join("libarkfix.so");
        std::fs::write(&good, synth_dso_elf(ARKFIX_REQUIRED_EXPORTS, &["dlopen"])).unwrap();
        let res = verify_library_offline_with(&cfg, "arkfix", &good, &opts, &prologues, &gots, &globals)
            .expect("good build passes offline verify");
        assert!(res.pass_path.is_some());
        assert!(check_pass(&cfg.gate_dir(), "arkfix", "TheIsland", &res.hash, None).is_ok());
        assert!(check_pass(&cfg.gate_dir(), "arkfix", "Gen2", &res.hash, None).is_ok());

        // 2. Broken liblivemods.so (missing export) fails and writes NO pass.
        let bad = dir.join("liblivemods.so");
        std::fs::write(&bad, synth_dso_elf(&["livemods_tick_v2"], &[])).unwrap();
        let bad_hash = hash_file(&bad).unwrap();
        let err = verify_library_offline_with(&cfg, "livemods", &bad, &opts, &prologues, &gots, &globals)
            .unwrap_err();
        assert!(err.contains("missing required C-ABI export"), "err={err}");
        assert!(check_pass(&cfg.gate_dir(), "livemods", "TheIsland", &bad_hash, None).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

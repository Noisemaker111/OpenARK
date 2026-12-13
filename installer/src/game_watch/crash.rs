//! UE4 crash files -> one crash report with named frames.
//!
//! When ShooterGame dies, UE4's crash handler writes into `ShooterGame/Saved/Logs`:
//! - `Dump-<n>.dmp` at the crash (a minidump: module list with each image base, plus the
//!   exception record: code + faulting address) — this is what makes a ~1 s report possible,
//! - `<MM.DD-HH.MM.SS>.crashstack` up to a minute later (UTF-16LE text, no BOM, one
//!   `Module!UnknownFunction (0x<abs addr>) + 0 bytes [UnknownFile:0]` line per frame;
//!   ASE 361.8 ships without symbols so every name is `UnknownFunction`).
//!
//! Neither has RVAs, so frames are rebased with the minidump's module list (exact) or,
//! before the dump is readable, the `exe_base` the payload logs in its diag `boot` event.
//! Names come from `pdbscan <pdb> sym <rva...>` for every module whose PDB (matched by the
//! dump's CodeView GUID, see crash/symbols.rs) is on this PC, payload included; players get
//! module+RVA. The dump also gives the faulting thread's registers and, for an access
//! violation, whether it was a read, write or execute and of which address.
//! Measured on the Dec 13 14:55 crash: exe base 0x7ff70ac80000, access violation at
//! RVA 0x22a45f8, 27 frames (9 identical recursion frames).

mod symbols;
pub use symbols::{module_pdb, parse_sym_output, pdb_guid, symbolize_here, Symbolizer};

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const CRASHSTACK_EXT: &str = "crashstack";
pub const DUMP_EXT: &str = "dmp";
/// Frames kept in a report (after collapsing identical recursion runs).
pub const MAX_FRAMES: usize = 12;
pub(crate) const EXE_NAME: &str = "ShooterGame.exe";

/// `<win64>/../../Saved/Logs`, where UE4 writes crash files.
pub fn logs_dir(win64: &Path) -> Option<PathBuf> {
    Some(win64.parent()?.parent()?.join("Saved").join("Logs"))
}

/// True for file names the crash watcher cares about.
pub fn is_crash_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".crashstack") || lower.ends_with(".dmp")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    /// Module file name (`ShooterGame.exe`, `run-v1014-g3-27672.dll`, ...).
    pub module: String,
    pub addr: u64,
    /// Offset from the module's image base when the base is known.
    pub rva: Option<u64>,
    /// `Function+0xOFF` when symbolized.
    pub symbol: Option<String>,
    /// Identical consecutive frames folded into this one (recursion).
    pub repeat: u32,
}

impl Frame {
    pub fn label(&self) -> String {
        let place = match (&self.symbol, self.rva) {
            (Some(s), _) => format!("{s} ({})", self.module),
            (None, Some(rva)) => format!("{}+{rva:#x}", self.module),
            (None, None) => format!("{}!{:#x}", self.module, self.addr),
        };
        if self.repeat > 1 {
            format!("{place} x{}", self.repeat)
        } else {
            place
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Crash {
    pub crashstack: Option<PathBuf>,
    pub dump: Option<PathBuf>,
    /// Windows exception code from the minidump (`0xC0000005`).
    pub exception_code: Option<u32>,
    pub exception: Option<String>,
    pub fault_addr: Option<u64>,
    pub exe_base: Option<u64>,
    pub frames: Vec<Frame>,
    pub symbolized: bool,
    /// Registers, access address and module PDB identities from the minidump.
    #[serde(default)]
    pub fault: Option<Fault>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fault {
    /// `("read" | "write" | "execute", address)` for an access violation or in-page error.
    pub access: Option<(String, u64)>,
    /// Faulting thread's registers, `rip` first.
    pub registers: Vec<(String, u64)>,
    /// PDB identity of each module a frame lands in (for naming its frames).
    pub modules: Vec<ModulePdb>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModulePdb {
    pub module: String,
    /// CodeView GUID, `XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX`.
    pub guid: String,
    /// PDB file name the module was linked with (`ShooterGame.pdb`, `ark_payload.pdb`).
    pub pdb_name: String,
}

/// Windows GUID text from its 16 raw bytes (Data1..3 little-endian).
pub fn guid_string(g: [u8; 16]) -> String {
    let d1 = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
    let d2 = u16::from_le_bytes([g[4], g[5]]);
    let d3 = u16::from_le_bytes([g[6], g[7]]);
    let tail: String = g[10..].iter().map(|b| format!("{b:02X}")).collect();
    format!("{d1:08X}-{d2:04X}-{d3:04X}-{:02X}{:02X}-{tail}", g[8], g[9])
}

impl Crash {
    /// One line: `access violation in UWorld::Tick+0x1c (ShooterGame.exe)`.
    pub fn headline(&self) -> String {
        let what = self.exception.clone().unwrap_or_else(|| "fatal error".into());
        match self.frames.first() {
            Some(f) => format!("{what} in {}", f.label()),
            None => what,
        }
    }

    /// Frame lines for CLI text (`  #0 ...`).
    pub fn frame_lines(&self) -> Vec<String> {
        self.frames.iter().enumerate().map(|(i, f)| format!("  #{i} {}", f.label())).collect()
    }

    /// Frames, then the fault (`read of 0x10 at ...`) and registers, for `game crash`.
    pub fn report_lines(&self) -> Vec<String> {
        let mut lines = self.frame_lines();
        if let Some(addr) = self.fault_addr {
            let place = self.frames.iter().find(|f| f.addr == addr).map_or_else(|| format!("{addr:#x}"), Frame::label);
            match self.fault.as_ref().and_then(|f| f.access.as_ref()) {
                Some((kind, at)) => lines.push(format!("  fault: {kind} of {at:#x} at {place}")),
                None => lines.push(format!("  fault: at {place}")),
            }
        }
        let regs = self.fault.as_ref().map(|f| f.registers.as_slice()).unwrap_or_default();
        for row in regs.chunks(6) {
            let cells: Vec<String> = row.iter().map(|(n, v)| format!("{n}={v:016x}")).collect();
            lines.push(format!("  regs: {}", cells.join(" ")));
        }
        lines
    }
}

pub fn exception_name(code: u32) -> String {
    let name = match code {
        0xC000_0005 => "access violation",
        0xC000_00FD => "stack overflow",
        0xC000_0409 => "fail-fast (stack buffer overrun)",
        0xC000_0374 => "heap corruption",
        0xC000_001D => "illegal instruction",
        0xC000_0094 => "integer divide by zero",
        0xC000_0096 => "privileged instruction",
        0xC000_0006 => "in-page error (file read failed)",
        0x8000_0003 => "breakpoint (UE4 check/assert)",
        0xE06D_7363 => "C++ exception",
        _ => return format!("exception {code:#010X}"),
    };
    format!("{name} ({code:#010X})")
}

// ---------------------------------------------------------------------------
// .crashstack
// ---------------------------------------------------------------------------

/// `(module, function, absolute address)` per stack line; zero addresses dropped.
pub fn parse_crashstack(bytes: &[u8]) -> Vec<(String, String, u64)> {
    let text = decode_text(bytes);
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let Some((module, rest)) = line.split_once('!') else { continue };
        let Some(open) = rest.find("(0x") else { continue };
        let func = rest[..open].trim().to_string();
        let hex: String = rest[open + 3..].chars().take_while(|c| c.is_ascii_hexdigit()).collect();
        let Ok(addr) = u64::from_str_radix(&hex, 16) else { continue };
        if addr == 0 || module.contains(' ') {
            continue;
        }
        out.push((module.to_string(), func, addr));
    }
    out
}

/// UE4 writes crashstacks as UTF-16LE without a BOM; tolerate a BOM or plain UTF-8.
fn decode_text(bytes: &[u8]) -> String {
    let body = bytes.strip_prefix(&[0xFF, 0xFE]).unwrap_or(bytes);
    let utf16 = body.len() >= 2 && body.len() % 2 == 0 && body[1] == 0 && body[0] != 0;
    if utf16 || body.len() != bytes.len() {
        let units: Vec<u16> = body.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

// ---------------------------------------------------------------------------
// Minidump (MINIDUMP_HEADER / directory / ModuleListStream=4 / ExceptionStream=6)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpModule {
    pub base: u64,
    pub size: u32,
    /// File name only.
    pub name: String,
    /// CodeView RSDS record: GUID + the PDB path the module was linked with.
    pub cv: Option<([u8; 16], String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MiniDump {
    pub modules: Vec<DumpModule>,
    pub exception: Option<(u32, u64)>,
    /// ExceptionInformation[0..2] of an access violation or in-page error: (0 read, 1 write, 8 execute; address).
    pub access: Option<(u64, u64)>,
    pub registers: Vec<(String, u64)>,
}

/// x64 CONTEXT register offsets, in report order.
const CONTEXT_REGS: [(&str, usize); 17] = [
    ("rip", 0xF8), ("rsp", 0x98), ("rbp", 0xA0), ("rax", 0x78), ("rbx", 0x90), ("rcx", 0x80),
    ("rdx", 0x88), ("rsi", 0xA8), ("rdi", 0xB0), ("r8", 0xB8), ("r9", 0xC0), ("r10", 0xC8),
    ("r11", 0xD0), ("r12", 0xD8), ("r13", 0xE0), ("r14", 0xE8), ("r15", 0xF0),
];

impl MiniDump {
    pub fn module_of(&self, addr: u64) -> Option<&DumpModule> {
        self.modules.iter().find(|m| addr >= m.base && addr < m.base + m.size as u64)
    }
}

fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}
fn rd_u64(b: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(off..off + 8)?.try_into().ok()?))
}

/// Bounds-checked minidump read; `None` when it is not (yet) a complete dump.
pub fn parse_minidump(b: &[u8]) -> Option<MiniDump> {
    if b.get(0..4)? != b"MDMP" {
        return None;
    }
    let streams = rd_u32(b, 8)? as usize;
    let dir = rd_u32(b, 12)? as usize;
    let mut out = MiniDump::default();
    for i in 0..streams.min(256) {
        let e = dir + 12 * i;
        let (kind, rva) = (rd_u32(b, e)?, rd_u32(b, e + 8)? as usize);
        match kind {
            4 => {
                let n = rd_u32(b, rva)? as usize;
                for m in 0..n.min(4096) {
                    let o = rva + 4 + 108 * m; // sizeof(MINIDUMP_MODULE)
                    let (base, size, name_rva) = (rd_u64(b, o)?, rd_u32(b, o + 8)?, rd_u32(b, o + 20)? as usize);
                    let len = rd_u32(b, name_rva)? as usize;
                    let raw = b.get(name_rva + 4..name_rva + 4 + len)?;
                    let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    let full = String::from_utf16_lossy(&units);
                    let name = full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string();
                    // MINIDUMP_MODULE.CvRecord (size, rva) at +76: "RSDS", GUID, age, PDB path.
                    let (cv_len, cv_rva) = (rd_u32(b, o + 76)? as usize, rd_u32(b, o + 80)? as usize);
                    let cv = (cv_len > 24 && b.get(cv_rva..cv_rva + 4) == Some(b"RSDS")).then(|| {
                        let guid: [u8; 16] = b.get(cv_rva + 4..cv_rva + 20)?.try_into().ok()?;
                        let path = b.get(cv_rva + 24..cv_rva + cv_len)?;
                        Some((guid, String::from_utf8_lossy(path).trim_end_matches('\0').to_string()))
                    });
                    out.modules.push(DumpModule { base, size, name, cv: cv.flatten() });
                }
            }
            6 => {
                // ThreadId, align, then MINIDUMP_EXCEPTION { code, flags, record, address, ... }.
                let code = rd_u32(b, rva + 8)?;
                out.exception = Some((code, rd_u64(b, rva + 24)?));
                if matches!(code, 0xC000_0005 | 0xC000_0006) && rd_u32(b, rva + 32).is_some_and(|n| n >= 2) {
                    out.access = Some((rd_u64(b, rva + 40)?, rd_u64(b, rva + 48)?));
                }
                // ThreadContext (size, rva) follows the 152-byte MINIDUMP_EXCEPTION: an x64 CONTEXT.
                let ctx_len = rd_u32(b, rva + 160).unwrap_or(0) as usize;
                let ctx = rd_u32(b, rva + 164).unwrap_or(0) as usize;
                if ctx_len >= 0x100 {
                    out.registers = CONTEXT_REGS.iter().filter_map(|(n, off)| Some((n.to_string(), rd_u64(b, ctx + off)?))).collect();
                }
            }
            _ => {}
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

/// Join the crashstack frames and the dump into one report. Either may be missing.
pub fn build_report(
    crashstack: Option<(&Path, &[u8])>,
    dump: Option<(&Path, &[u8])>,
    exe_base: Option<u64>,
) -> Crash {
    let md = dump.and_then(|(_, b)| parse_minidump(b));
    let exe_base = md
        .as_ref()
        .and_then(|m| m.modules.iter().find(|m| m.name.eq_ignore_ascii_case(EXE_NAME)).map(|m| m.base))
        .or(exe_base);
    let mut raw = crashstack.map(|(_, b)| parse_crashstack(b)).unwrap_or_default();
    if raw.is_empty() {
        if let Some((_, addr)) = md.as_ref().and_then(|m| m.exception) {
            raw.push((String::new(), String::new(), addr));
        }
    }
    let mut frames: Vec<Frame> = Vec::new();
    for (module, func, addr) in raw {
        let (module, rva) = match md.as_ref().and_then(|m| m.module_of(addr)) {
            Some(m) => (m.name.clone(), Some(addr - m.base)),
            None if module.eq_ignore_ascii_case(EXE_NAME) || module.is_empty() => {
                let rva = exe_base.filter(|b| addr >= *b && addr - *b < 0x1_0000_0000).map(|b| addr - b);
                (if rva.is_some() || module.is_empty() { EXE_NAME.to_string() } else { module }, rva)
            }
            None => (module, None),
        };
        let symbol = (!func.is_empty() && func != "UnknownFunction").then_some(func);
        if let Some(last) = frames.last_mut() {
            if last.addr == addr {
                last.repeat += 1;
                continue;
            }
        }
        if frames.len() == MAX_FRAMES {
            break;
        }
        frames.push(Frame { module, addr, rva, symbol, repeat: 1 });
    }
    let code = md.as_ref().and_then(|m| m.exception).map(|(c, _)| c);
    let fault = md.as_ref().map(|m| Fault {
        access: m.access.map(|(kind, at)| {
            let kind = match kind {
                0 => "read",
                1 => "write",
                8 => "execute",
                _ => "access",
            };
            (kind.to_string(), at)
        }),
        registers: m.registers.clone(),
        modules: m
            .modules
            .iter()
            .filter(|dm| frames.iter().any(|f| f.module == dm.name))
            .filter_map(|dm| dm.cv.as_ref().map(|(g, p)| module_pdb(&dm.name, *g, p)))
            .collect(),
    });
    Crash {
        crashstack: crashstack.map(|(p, _)| p.to_path_buf()),
        dump: dump.map(|(p, _)| p.to_path_buf()),
        exception_code: code,
        exception: code.map(exception_name),
        fault_addr: md.as_ref().and_then(|m| m.exception).map(|(_, a)| a),
        exe_base,
        frames,
        symbolized: false,
        fault,
    }
}

/// Newest `.crashstack` and `.dmp` in `logs` modified at or after `since`.
pub fn newest_files(logs: &Path, since: SystemTime) -> (Option<(PathBuf, SystemTime)>, Option<(PathBuf, SystemTime)>) {
    let mut stack: Option<(PathBuf, SystemTime)> = None;
    let mut dump: Option<(PathBuf, SystemTime)> = None;
    let Ok(rd) = std::fs::read_dir(logs) else { return (None, None) };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        let Some(mtime) = e.metadata().ok().and_then(|m| m.modified().ok()) else { continue };
        if mtime < since {
            continue;
        }
        let slot = if name.ends_with(".crashstack") {
            &mut stack
        } else if name.ends_with(".dmp") {
            &mut dump
        } else {
            continue;
        };
        if slot.as_ref().is_none_or(|(_, t)| mtime > *t) {
            *slot = Some((e.path(), mtime));
        }
    }
    (stack, dump)
}

/// Read the newest crash files since `since` into a report (unsymbolized).
pub fn read_crash(logs: &Path, since: SystemTime, exe_base: Option<u64>) -> Option<Crash> {
    let (stack, dump) = newest_files(logs, since);
    if stack.is_none() && dump.is_none() {
        return None;
    }
    let stack_bytes = stack.as_ref().and_then(|(p, _)| std::fs::read(p).ok());
    let dump_bytes = dump.as_ref().and_then(|(p, _)| std::fs::read(p).ok());
    Some(build_report(
        stack.as_ref().zip(stack_bytes.as_deref()).map(|((p, _), b)| (p.as_path(), b)),
        dump.as_ref().zip(dump_bytes.as_deref()).map(|((p, _), b)| (p.as_path(), b)),
        exe_base,
    ))
}

/// The newest crash in `logs`, whatever run it came from: the newest crash file plus
/// the other kind only when written within [`PAIR_WINDOW`] of it (UE4 writes the dump
/// first and the crashstack seconds later; older files belong to other crashes).
pub fn read_latest(logs: &Path, exe_base: Option<u64>) -> Option<(Crash, SystemTime)> {
    let (stack, dump) = newest_files(logs, SystemTime::UNIX_EPOCH);
    let newest = [&stack, &dump].into_iter().flatten().map(|(_, t)| *t).max()?;
    let since = newest.checked_sub(PAIR_WINDOW).unwrap_or(SystemTime::UNIX_EPOCH);
    read_crash(logs, since, exe_base).map(|c| (c, newest))
}

/// Dump and crashstack of one crash land this close together (Dec 13 14:54:18 dump,
/// 14:55:03 crashstack: 45 s, the stack walk is slow without symbols).
pub const PAIR_WINDOW: Duration = Duration::from_secs(120);

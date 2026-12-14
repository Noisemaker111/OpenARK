//! Shared binary-analysis query helpers (boilerplate filter, register normalization, RW flags) and command re-exports.
mod callgraph;
mod field;
mod ini;
mod linux;
mod summary;
mod sym;
mod xrefs;

pub use callgraph::cmd_callgraph;
pub use xrefs::{cmd_bytes, cmd_xrefs};
pub use field::cmd_field;
pub use ini::cmd_ini;
pub use linux::cmd_linux;
pub use summary::cmd_summary;
pub use sym::{cmd_sym, name_rva};

use crate::win_index::{RW_ADDR, RW_READ, RW_WRITE};
use iced_x86::{Instruction, InstructionInfoFactory, Mnemonic, OpAccess, Register};
use object::{Object, ObjectSection};

/// Extract owning class name from `Namespace::Class::Method` -> `Class`.
pub fn func_class(pretty: &str) -> Option<&str> {
    let pos = pretty.rfind("::")?;
    let prefix = &pretty[..pos];
    // Handle `Outer::Inner::Method` -> `Inner` or `Outer::Inner`
    Some(prefix.rsplit("::").next().unwrap_or(prefix))
}

/// True for ubiquitous C++/UE runtime & container helpers that drown call graphs.
pub fn is_boilerplate(pretty: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "FMemory::",
        "FString::",
        "TArray<",
        "TMap<",
        "TSet<",
        "TSparseArray<",
        "TBitArray<",
        "TSharedPtr<",
        "TSharedRef<",
        "TWeakPtr<",
        "TWeakObjectPtr<",
        "FWeakObjectPtr::",
        "FName::FName",
        "FText::",
        "FArchive::",
        "FOutputDevice::",
        "FMsg::",
        "FDebug::",
        "FGenericPlatformMemory::",
        "FWindowsPlatformMemory::",
        "FPlatformMemory::",
        "FCriticalSection::",
        "FScopeLock::",
        "std::",
        "__security_",
        "_RTC_",
        "__Cxx",
        "_Cxx",
    ];
    if PREFIXES.iter().any(|p| pretty.starts_with(p)) {
        return true;
    }
    matches!(
        pretty,
        "operator new"
            | "operator delete"
            | "operator new[]"
            | "operator delete[]"
            | "memcpy"
            | "memmove"
            | "memset"
            | "memcmp"
            | "wcslen"
            | "strlen"
            | "__GSHandlerCheck"
            | "_purecall"
            | "free"
            | "malloc"
            | "realloc"
    ) || pretty.contains("::~")
        || pretty.starts_with("`scalar deleting destructor'")
        || pretty.starts_with("`vector deleting destructor'")
}

pub(super) fn format_rw(flags: u8) -> &'static str {
    match (flags & RW_READ != 0, flags & RW_WRITE != 0, flags & RW_ADDR != 0) {
        (true, true, _) => "RW",
        (false, true, _) => "W ",
        (true, false, _) => "R ",
        (false, false, true) => "& ",
        _ => "? ",
    }
}

/// Canonical 64-bit general-purpose register normalization (`eax` -> `rax`, `r14d` -> `r14`).
pub(super) fn norm_reg(r: Register) -> Register {
    match r {
        Register::AL | Register::AH | Register::AX | Register::EAX | Register::RAX => Register::RAX,
        Register::BL | Register::BH | Register::BX | Register::EBX | Register::RBX => Register::RBX,
        Register::CL | Register::CH | Register::CX | Register::ECX | Register::RCX => Register::RCX,
        Register::DL | Register::DH | Register::DX | Register::EDX | Register::RDX => Register::RDX,
        Register::SIL | Register::SI | Register::ESI | Register::RSI => Register::RSI,
        Register::DIL | Register::DI | Register::EDI | Register::RDI => Register::RDI,
        Register::BPL | Register::BP | Register::EBP | Register::RBP => Register::RBP,
        Register::SPL | Register::SP | Register::ESP | Register::RSP => Register::RSP,
        Register::R8L | Register::R8W | Register::R8D | Register::R8 => Register::R8,
        Register::R9L | Register::R9W | Register::R9D | Register::R9 => Register::R9,
        Register::R10L | Register::R10W | Register::R10D | Register::R10 => Register::R10,
        Register::R11L | Register::R11W | Register::R11D | Register::R11 => Register::R11,
        Register::R12L | Register::R12W | Register::R12D | Register::R12 => Register::R12,
        Register::R13L | Register::R13W | Register::R13D | Register::R13 => Register::R13,
        Register::R14L | Register::R14W | Register::R14D | Register::R14 => Register::R14,
        Register::R15L | Register::R15W | Register::R15D | Register::R15 => Register::R15,
        other => other,
    }
}

pub(super) fn exact_mem_rw(factory: &mut InstructionInfoFactory, ins: &Instruction) -> u8 {
    if ins.mnemonic() == Mnemonic::Lea {
        return RW_ADDR;
    }
    let info = factory.info(ins);
    let mut flags = 0u8;
    for m in info.used_memory() {
        match m.access() {
            OpAccess::Read | OpAccess::CondRead => flags |= RW_READ,
            OpAccess::Write | OpAccess::CondWrite => flags |= RW_WRITE,
            OpAccess::ReadWrite | OpAccess::ReadCondWrite => flags |= RW_READ | RW_WRITE,
            _ => {}
        }
    }
    if flags == 0 {
        flags = RW_READ;
    }
    flags
}

pub(super) fn pe_func_slice<'a>(pe: &'a object::read::pe::PeFile64<'a>, base: u64, rva: u32, size: u32) -> Option<&'a [u8]> {
    let sec = pe.sections().find(|s| {
        let a = (s.address() - base) as u32;
        rva >= a && rva < a + s.size() as u32
    })?;
    let d = sec.data().ok()?;
    let off = (rva - (sec.address() - base) as u32) as usize;
    let len = (size as usize).min(d.len().saturating_sub(off));
    Some(&d[off..off + len])
}


pub(super) fn parse_hex_or_dec(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else if let Some(h) = s.strip_suffix('h').or_else(|| s.strip_suffix('H')) {
        u64::from_str_radix(h, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

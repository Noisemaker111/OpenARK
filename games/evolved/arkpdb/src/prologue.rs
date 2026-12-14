//! The first bytes a hook can take over at the start of a Linux server function (`arkhook`
//! copies them to run elsewhere): whole instructions, at least 5 bytes, none relative to the
//! instruction pointer and none a branch, call or return. `pdbscan prologue <linux addr>` prints
//! them as hex for `openark difftest`, so no hook prologue is copied by hand.
use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction};
use object::{Object, ObjectSection};
use std::path::Path;

/// Bytes arkhook's jump needs.
pub const MIN: usize = 5;

/// The hookable prologue of the code at `addr` (`code` starts there).
pub fn hookable(code: &[u8], addr: u64) -> Result<Vec<u8>, String> {
    let mut dec = Decoder::with_ip(64, code, addr, DecoderOptions::NONE);
    let mut ins = Instruction::default();
    let mut len = 0usize;
    while len < MIN {
        if !dec.can_decode() {
            return Err(format!("{addr:#x}: ran out of code after {len} bytes"));
        }
        dec.decode_out(&mut ins);
        if ins.is_invalid() {
            return Err(format!("{addr:#x}+{len:#x}: not an instruction"));
        }
        if ins.is_ip_rel_memory_operand() || ins.flow_control() != FlowControl::Next {
            return Err(format!("{addr:#x}+{len:#x}: `{ins}` can't move (relative or a branch); hook a caller or patch by hand"));
        }
        len += ins.len();
    }
    Ok(code[..len].to_vec())
}

/// [`hookable`] for `addr` in the Linux server binary at `elf`.
pub fn linux(elf: &Path, addr: u64) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(elf).map_err(|e| format!("{}: {e}", elf.display()))?;
    let file = object::File::parse(&*bytes).map_err(|e| format!("{}: {e}", elf.display()))?;
    for s in file.sections() {
        let (start, size) = (s.address(), s.size());
        if addr >= start && addr < start + size {
            let data = s.data().map_err(|e| e.to_string())?;
            let off = (addr - start) as usize;
            return hookable(&data[off..data.len().min(off + 32)], addr);
        }
    }
    Err(format!("{addr:#x} is in no section of {}", elf.display()))
}

/// `pdbscan prologue <linux addr> [--elf <path>]`.
pub fn command(args: &[String]) -> Result<String, String> {
    let usage = || "usage: pdbscan prologue <linux addr> [--elf <ShooterGameServer>]".to_string();
    let addr = args.first().and_then(|a| u64::from_str_radix(a.trim_start_matches("0x"), 16).ok()).ok_or_else(usage)?;
    let elf = match args.iter().position(|a| a == "--elf") {
        Some(i) => args.get(i + 1).map(std::path::PathBuf::from).ok_or_else(usage)?,
        None => crate::linux_index::ensure_elf(None, false).map_err(|e| e.to_string())?,
    };
    let p = linux(&elf, addr)?;
    Ok(p.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_at_five_bytes_and_refuses_relative_code() {
        // xorpd xmm1, xmm1 | test rdi, rdi | je +0x34 (AShooterGameState::GetNetworkTimeDelta)
        let code = [0x66, 0x0f, 0x57, 0xc9, 0x48, 0x85, 0xff, 0x74, 0x34];
        assert_eq!(hookable(&code, 0xedd620).unwrap(), code[..7]);
        // push rbp | mov rbp, rsp | push rbx | push rax
        assert_eq!(hookable(&[0x55, 0x48, 0x89, 0xe5, 0x53, 0x50], 0).unwrap().len(), 5);
        // push rbp | je: a branch inside the first 5 bytes
        assert!(hookable(&[0x55, 0x74, 0x10, 0x90, 0x90, 0x90], 0).is_err());
        // mov rax, [rip+0x10]
        assert!(hookable(&[0x48, 0x8b, 0x05, 0x10, 0, 0, 0], 0).is_err());
    }
}

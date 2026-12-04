//! Reads compiled D3D11 shaders (DXBC) as the game hands them to the driver: the
//! container, the shader stage, and the instruction stream. This is the input side of
//! the DXBC -> SPIR-V translator, and what `dxbcscan` uses to measure what it must cover.

pub const STAGES: [&str; 6] = ["pixel", "vertex", "geometry", "hull", "domain", "compute"];

pub struct Program {
    pub stage: usize,
    pub major: u32,
    pub minor: u32,
    pub tokens: Vec<u32>,
}

pub struct Instruction<'a> {
    pub opcode: u32,
    pub tokens: &'a [u32],
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

/// Length of a DXBC container starting at `b`, if its header is sane.
pub fn container_len(b: &[u8]) -> Option<usize> {
    if b.get(0..4)? != b"DXBC" || u32_at(b, 20)? != 1 {
        return None;
    }
    let total = u32_at(b, 24)? as usize;
    (total >= 32 && total <= b.len()).then_some(total)
}

/// The SHEX/SHDR program inside a container.
pub fn program(b: &[u8]) -> Option<Program> {
    let n = u32_at(b, 28)? as usize;
    for i in 0..n.min(64) {
        let off = u32_at(b, 32 + i * 4)? as usize;
        let fourcc = b.get(off..off + 4)?;
        if fourcc == b"SHEX" || fourcc == b"SHDR" {
            let size = u32_at(b, off + 4)? as usize;
            let body = b.get(off + 8..off + 8 + size)?;
            let words: Vec<u32> = body.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
            let v = *words.first()?;
            let len = (*words.get(1)? as usize).min(words.len());
            return Some(Program {
                stage: ((v >> 16) & 0xffff) as usize,
                major: (v >> 4) & 0xf,
                minor: v & 0xf,
                tokens: words[2..len].to_vec(),
            });
        }
    }
    None
}

impl Program {
    pub fn instructions(&self) -> impl Iterator<Item = Instruction<'_>> + '_ {
        let mut at = 0;
        std::iter::from_fn(move || {
            let t = *self.tokens.get(at)?;
            let opcode = t & 0x7ff;
            // customdata (0x35) carries its length in the next token.
            let len = if opcode == 0x35 { *self.tokens.get(at + 1)? as usize } else { ((t >> 24) & 0x7f) as usize };
            if len == 0 || at + len > self.tokens.len() {
                return None;
            }
            let ins = Instruction { opcode, tokens: &self.tokens[at..at + len] };
            at += len;
            Some(ins)
        })
    }
}

/// Instruction names for the shader model 4 opcodes (0-87); later opcodes print as
/// their number until the translator names them.
pub fn opcode_name(op: u32) -> &'static str {
    const SM4: [&str; 88] = [
        "add", "and", "break", "breakc", "call", "callc", "case", "continue", "continuec", "cut",
        "default", "deriv_rtx", "deriv_rty", "discard", "div", "dp2", "dp3", "dp4", "else", "emit",
        "emitthencut", "endif", "endloop", "endswitch", "eq", "exp", "frc", "ftoi", "ftou", "ge",
        "iadd", "if", "ieq", "ige", "ilt", "imad", "imax", "imin", "imul", "ine", "ineg", "ishl",
        "ishr", "itof", "label", "ld", "ld_ms", "log", "loop", "lt", "mad", "min", "max",
        "customdata", "mov", "movc", "mul", "ne", "nop", "not", "or", "resinfo", "ret", "retc",
        "round_ne", "round_ni", "round_pi", "round_z", "rsq", "sample", "sample_c", "sample_c_lz",
        "sample_l", "sample_d", "sample_b", "sqrt", "switch", "sincos", "udiv", "ult", "uge",
        "umul", "umad", "umax", "umin", "ushr", "utof", "xor",
    ];
    SM4.get(op as usize).copied().unwrap_or("sm4.1/5 or dcl")
}

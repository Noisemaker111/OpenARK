//! Check scalar SSE comparisons without executing either binary.
//! The comparison opcode, memory access and all four EFLAGS outcomes matter.
use iced_x86::{ConditionCode, Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

const LESS: u8 = 1;
const EQUAL: u8 = 2;
const GREATER: u8 = 4;
const UNORDERED: u8 = 8;
const ALL: u8 = LESS | EQUAL | GREATER | UNORDERED;

fn mask(cc: ConditionCode) -> Option<u8> {
    Some(match cc {
        ConditionCode::b => LESS | UNORDERED,
        ConditionCode::ae => EQUAL | GREATER,
        ConditionCode::e => EQUAL | UNORDERED,
        ConditionCode::ne => LESS | GREATER,
        ConditionCode::be => LESS | EQUAL | UNORDERED,
        ConditionCode::a => GREATER,
        ConditionCode::p => UNORDERED,
        ConditionCode::np => LESS | EQUAL | GREATER,
        _ => return None,
    })
}

fn comparison(op: Mnemonic) -> Option<(u8, bool)> {
    Some(match op {
        Mnemonic::Comiss => (4, true),
        Mnemonic::Ucomiss => (4, false),
        Mnemonic::Comisd => (8, true),
        Mnemonic::Ucomisd => (8, false),
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FieldCompare {
    pub width: u8,
    pub offset: u64,
    pub signals_quiet_nan: bool,
}

fn zeroed_xmm(ins: &Instruction) -> Option<Register> {
    let reg = ins.op0_register();
    (matches!(ins.mnemonic(), Mnemonic::Xorps | Mnemonic::Xorpd | Mnemonic::Pxor)
        && reg.is_xmm()
        && reg == ins.op1_register())
    .then_some(reg)
}

fn field_compare(ins: &Instruction, zero: Register) -> Option<FieldCompare> {
    let (width, signals_quiet_nan) = comparison(ins.mnemonic())?;
    if zero == Register::None
        || ins.op0_register() != zero
        || ins.op1_kind() != OpKind::Memory
        || ins.memory_base() != Register::RCX
        || ins.memory_index() != Register::None
        || ins.memory_size().size() != usize::from(width)
    {
        return None;
    }
    Some(FieldCompare {
        width,
        offset: ins.memory_displacement64(),
        signals_quiet_nan,
    })
}

fn clean(ins: &Instruction) -> bool {
    !ins.is_invalid()
        && !ins.has_segment_prefix()
        && !ins.has_lock_prefix()
        && !ins.has_rep_prefix()
        && !ins.has_repne_prefix()
}

fn plain_return(ins: &Instruction) -> bool {
    clean(ins) && ins.mnemonic() == Mnemonic::Ret && ins.op_count() == 0
}

// Recover native conjunctions of zero-field tests. Every failure must go
// directly to the common false return, and the success path has no effects
// other than the listed comparisons.
pub(super) fn zero_guard(code: &[u8]) -> Option<Vec<(FieldCompare, bool)>> {
    let mut d = Decoder::new(64, code, DecoderOptions::NONE);
    let first = d.decode();
    let zero = clean(&first).then(|| zeroed_xmm(&first)).flatten()?;
    let mut fields = Vec::new();
    let mut failure = None;
    loop {
        let ins = d.decode();
        if !clean(&ins) {
            return None;
        }
        if ins.mnemonic() == Mnemonic::Mov && ins.op0_register() == Register::AL && ins.try_immediate(1).ok() == Some(1)
        {
            if fields.is_empty() || !plain_return(&d.decode()) || failure != Some(d.position()) {
                return None;
            }
            let xor = d.decode();
            return (clean(&xor)
                && xor.mnemonic() == Mnemonic::Xor
                && xor.op0_register() == Register::AL
                && xor.op1_register() == Register::AL
                && plain_return(&d.decode()))
            .then_some(fields);
        }
        let field = field_compare(&ins, zero)?;
        let branch = d.decode();
        if !clean(&branch) || !branch.is_jcc_short_or_near() {
            return None;
        }
        let accepted = ALL ^ mask(branch.condition_code())?;
        if accepted != EQUAL && accepted != (EQUAL | UNORDERED) {
            return None;
        }
        let dest = usize::try_from(branch.near_branch_target()).ok()?;
        if dest >= code.len() || failure.is_some_and(|old| old != dest) {
            return None;
        }
        failure = Some(dest);
        fields.push((field, accepted & UNORDERED != 0));
    }
}

#[derive(Clone)]
struct Machine {
    pc: usize,
    zero: Register,
    flags: Option<Flags>,
    bytes: [Option<u8>; 6],
}

#[derive(Clone, Copy)]
enum Flags {
    Comparison(u8),
    Zero(bool),
}

impl Flags {
    fn test(self, cc: ConditionCode) -> Option<bool> {
        match self {
            Self::Comparison(outcome) => Some(mask(cc)? & outcome != 0),
            Self::Zero(value) => match cc {
                ConditionCode::e => Some(value),
                ConditionCode::ne => Some(!value),
                _ => None,
            },
        }
    }
}

impl Default for Machine {
    fn default() -> Self {
        Self {
            pc: 0,
            zero: Register::None,
            flags: None,
            bytes: [None; 6],
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Compare(FieldCompare),
    Return(u8),
}

fn byte_register(reg: Register) -> Option<usize> {
    let first = match reg.full_register() {
        Register::RAX => 0,
        Register::RDX => 1,
        Register::R8 => 2,
        Register::R9 => 3,
        Register::R10 => 4,
        Register::R11 => 5,
        _ => return None,
    };
    // In particular do not treat AH as AL or accept a write to the receiver.
    (!matches!(reg, Register::AH | Register::DH)).then_some(first)
}

impl Machine {
    fn step(&mut self, code: &[u8]) -> Option<Event> {
        for _ in 0..code.len().min(128) {
            let ins = Decoder::with_ip(64, code.get(self.pc..)?, self.pc as u64, DecoderOptions::NONE).decode();
            if !clean(&ins) {
                return None;
            }
            self.pc += ins.len();
            if let Some(reg) = zeroed_xmm(&ins) {
                self.zero = reg;
                continue;
            }
            if let Some(compare) = field_compare(&ins, self.zero) {
                return Some(Event::Compare(compare));
            }
            let dst = ins.op0_register();
            let src = ins.op1_register();
            match ins.mnemonic() {
                Mnemonic::Ret if ins.op_count() == 0 => return Some(Event::Return(self.bytes[0]?)),
                Mnemonic::Mov if dst.size() == 1 => {
                    self.bytes[byte_register(dst)?] = Some(if src.size() == 1 {
                        self.bytes[byte_register(src)?]?
                    } else {
                        u8::try_from(ins.try_immediate(1).ok()?).ok()?
                    });
                }
                Mnemonic::Xor if dst == src => {
                    self.bytes[byte_register(dst)?] = Some(0);
                    self.flags = Some(Flags::Zero(true));
                }
                Mnemonic::Test if dst.size() == 1 => {
                    let left = self.bytes[byte_register(dst)?]?;
                    let right = if src.size() == 1 {
                        self.bytes[byte_register(src)?]?
                    } else {
                        u8::try_from(ins.try_immediate(1).ok()?).ok()?
                    };
                    self.flags = Some(Flags::Zero(left & right == 0));
                }
                Mnemonic::Setb
                | Mnemonic::Setae
                | Mnemonic::Sete
                | Mnemonic::Setne
                | Mnemonic::Setbe
                | Mnemonic::Seta
                | Mnemonic::Setp
                | Mnemonic::Setnp
                    if dst.size() == 1 =>
                {
                    self.bytes[byte_register(dst)?] = Some(u8::from(self.flags?.test(ins.condition_code())?));
                }
                _ if ins.is_jcc_short_or_near() => {
                    if self.flags?.test(ins.condition_code())? {
                        self.pc = usize::try_from(ins.near_branch_target()).ok()?;
                    }
                }
                _ => return None,
            }
        }
        None
    }
}

// Both programs must perform the same loads and use the same exception
// behavior for every comparison reached on every outcome.
pub(super) fn equivalent(stock: &[u8], candidate: &[u8]) -> Option<bool> {
    let mut pending = vec![(Machine::default(), Machine::default())];
    for _ in 0..1024 {
        let Some((mut left, mut right)) = pending.pop() else {
            return Some(true);
        };
        let a = left.step(stock)?;
        let b = right.step(candidate)?;
        if a != b {
            return Some(false);
        }
        if let Event::Compare(_) = a {
            for value in [LESS, EQUAL, GREATER, UNORDERED] {
                left.flags = Some(Flags::Comparison(value));
                right.flags = Some(Flags::Comparison(value));
                pending.push((left.clone(), right.clone()));
            }
        }
    }
    None
}

pub(super) fn report_branches(label: &str, code: &[u8]) {
    let mut d = Decoder::new(64, code, DecoderOptions::NONE);
    while d.can_decode() {
        let ins = d.decode();
        let Some((_, signals)) = comparison(ins.mnemonic()) else {
            continue;
        };
        let offset = ins.ip();
        let next = d.decode();
        if let Some(taken) = mask(next.condition_code()) {
            println!(
                "{label}\t{offset:x}\t{:?}\t{:?}\t{taken:04b}\t{signals}",
                ins.mnemonic(),
                next.condition_code()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reversing_the_quality_comparison_does_not_reverse_unordered() {
        // Stock continues on JBE for quality vs. threshold. The old
        // candidate exits on JB for threshold vs. quality.
        let stock = Decoder::new(64, &[0x76, 0], DecoderOptions::NONE).decode();
        let old = Decoder::new(64, &[0x72, 0], DecoderOptions::NONE).decode();
        let stock_continues = mask(stock.condition_code()).unwrap();
        let candidate_exits_swapped = mask(old.condition_code()).unwrap();
        for (original, reversed) in [(LESS, GREATER), (EQUAL, EQUAL), (GREATER, LESS), (UNORDERED, UNORDERED)] {
            let stock_returns_one = stock_continues & original == 0;
            let old_returns_one = candidate_exits_swapped & reversed != 0;
            if original == UNORDERED {
                assert!(!stock_returns_one);
                assert!(old_returns_one);
            } else {
                assert_eq!(stock_returns_one, old_returns_one);
            }
        }
    }

    #[test]
    fn equivalent_zero_guards_keep_unordered_and_exception_behavior() {
        let stock = [
            0x0f, 0x57, 0xc0, // xorps xmm0,xmm0
            0x0f, 0x2e, 0x41, 4, // ucomiss xmm0,[rcx+4]
            0x75, 3, // jne false
            0xb0, 1, 0xc3, // mov al,1; ret
            0x30, 0xc0, 0xc3, // xor al,al; ret
        ];
        let rewritten = [
            0x0f, 0x57, 0xc0, // xorps xmm0,xmm0
            0x0f, 0x2e, 0x41, 4, // ucomiss xmm0,[rcx+4]
            0x0f, 0x94, 0xc0, // sete al
            0xc3,
        ];
        let ordered_only = [
            0x0f, 0x57, 0xc0, 0x0f, 0x2e, 0x41, 4, 0x7a, 5, // jp false (unordered)
            0x75, 3, 0xb0, 1, 0xc3, 0x30, 0xc0, 0xc3,
        ];
        assert_eq!(zero_guard(&stock).unwrap()[0].1, true);
        assert_eq!(equivalent(&stock, &rewritten), Some(true));
        assert_eq!(equivalent(&stock, &ordered_only), Some(false));
        for (index, wrong) in [(4, 0x2f), (6, 8), (8, 0x95)] {
            let mut changed = rewritten;
            changed[index] = wrong;
            assert_eq!(equivalent(&stock, &changed), Some(false));
        }
    }
}

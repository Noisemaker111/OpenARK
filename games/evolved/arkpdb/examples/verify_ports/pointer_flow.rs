//! Compare nullable-pointer control flow without running either executable.
//! At each load, require the same base and displacement, then let memory
//! return null, any live pointer, or a fresh pointer. Equality and null tests
//! cannot distinguish fresh addresses. Canonicalizing their identities at
//! every load makes pointer-walking loops checkable to a fixed point.
use iced_x86::{ConditionCode, Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};
use std::collections::HashSet;

const GPRS: [Register; 7] = [
    Register::RAX,
    Register::RCX,
    Register::RDX,
    Register::R8,
    Register::R9,
    Register::R10,
    Register::R11,
];

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
struct Word {
    // Zero is null. Positive identities stand for distinct nonzero words.
    pointer: Option<u8>,
    offset: u64,
    low: Option<u8>,
}

impl Word {
    fn pointer(value: u8) -> Self {
        Self {
            pointer: Some(value),
            offset: 0,
            low: (value == 0).then_some(0),
        }
    }

    fn identity(&self) -> Option<u8> {
        (self.offset == 0).then_some(self.pointer?)
    }

    fn with_offset(self, offset: u64) -> Option<Self> {
        Some(Self {
            pointer: Some(self.pointer?),
            offset: self.offset.wrapping_add(offset),
            low: None,
        })
    }
}

#[derive(Clone, Debug, Default, Hash, PartialEq, Eq)]
struct State {
    pc: usize,
    regs: [Word; GPRS.len()],
    zero: Option<bool>,
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Load { base: u8, disp: u64 },
    Return { value: u8, offset: u64 },
}

#[derive(Clone, Copy)]
pub(super) enum ReturnKind {
    Byte,
    Pointer,
}

fn reg(reg: Register, width: usize) -> Option<usize> {
    (reg.size() == width && !matches!(reg, Register::AH | Register::CH | Register::DH))
        .then(|| GPRS.iter().position(|&r| r == reg.full_register()))
        .flatten()
}

impl State {
    fn low(&self, r: Register) -> Option<u8> {
        self.regs[reg(r, 1)?].low
    }

    fn write_low(&mut self, r: Register, value: u8) -> Option<()> {
        self.regs[reg(r, 1)?] = Word {
            pointer: None,
            offset: 0,
            low: Some(value),
        };
        Some(())
    }

    fn condition(&self, ins: &Instruction) -> Option<bool> {
        match ins.condition_code() {
            ConditionCode::e => self.zero,
            ConditionCode::ne => self.zero.map(|zero| !zero),
            _ => None,
        }
    }

    // Stop before each read, with the destination register identified. The
    // caller must pair that read with the corresponding read on the other side.
    fn step_to_event(&mut self, code: &[u8], result: ReturnKind) -> Option<(Event, Option<usize>)> {
        for _ in 0..256 {
            let ins = Decoder::with_ip(64, code.get(self.pc..)?, self.pc as u64, DecoderOptions::NONE).decode();
            if ins.is_invalid()
                || (ins.has_segment_prefix() && ins.mnemonic() != Mnemonic::Nop)
                || ins.has_lock_prefix()
                || ins.has_rep_prefix()
                || ins.has_repne_prefix()
            {
                return None;
            }
            self.pc += ins.len();
            let dst = ins.op0_register();
            let src = ins.op1_register();
            match ins.mnemonic() {
                Mnemonic::Nop => (),
                Mnemonic::Mov if ins.op0_kind() == OpKind::Register => match ins.op1_kind() {
                    OpKind::Memory if ins.memory_index() == Register::None && ins.memory_size().size() == 8 => {
                        let address = self.regs[reg(ins.memory_base(), 8)?];
                        return Some((
                            Event::Load {
                                base: address.pointer?,
                                disp: address.offset.wrapping_add(ins.memory_displacement64()),
                            },
                            Some(reg(dst, 8)?),
                        ));
                    }
                    OpKind::Register if dst.size() == 8 => self.regs[reg(dst, 8)?] = self.regs[reg(src, 8)?],
                    OpKind::Register => self.write_low(dst, self.low(src)?)?,
                    _ => {
                        let value = u8::try_from(ins.try_immediate(1).ok()?).ok()?;
                        if dst.size() == 1 {
                            self.write_low(dst, value)?;
                        } else if value == 0 && [4, 8].contains(&dst.size()) {
                            self.regs[reg(dst, dst.size())?] = Word::pointer(0);
                        } else {
                            return None;
                        }
                    }
                },
                Mnemonic::Lea if ins.memory_index() == Register::None => {
                    let base = self.regs[reg(ins.memory_base(), 8)?];
                    self.regs[reg(dst, 8)?] = base.with_offset(ins.memory_displacement64())?;
                }
                Mnemonic::Add | Mnemonic::Sub if dst.size() == 8 => {
                    let slot = &mut self.regs[reg(dst, 8)?];
                    let offset = ins.try_immediate(1).ok()?;
                    *slot = slot.with_offset(if ins.mnemonic() == Mnemonic::Sub {
                        offset.wrapping_neg()
                    } else {
                        offset
                    })?;
                    // Only loads use the affine address. Testing it or using
                    // flags from the arithmetic requires an address model.
                    self.zero = None;
                }
                Mnemonic::Xor if dst == src && dst.size() == 1 => {
                    self.write_low(dst, 0)?;
                    self.zero = Some(true);
                }
                Mnemonic::Xor if dst == src && [4, 8].contains(&dst.size()) => {
                    self.regs[reg(dst, dst.size())?] = Word::pointer(0);
                    self.zero = Some(true);
                }
                Mnemonic::Test if dst == src && dst.size() == 8 => {
                    self.zero = Some(self.regs[reg(dst, 8)?].identity()? == 0);
                }
                Mnemonic::Test if dst == src && dst.size() == 1 => self.zero = Some(self.low(dst)? == 0),
                Mnemonic::Cmp if dst.size() == 8 => {
                    let a = self.regs[reg(dst, 8)?].identity()?;
                    let b = if ins.op1_kind() == OpKind::Register {
                        self.regs[reg(src, 8)?].identity()?
                    } else if ins.try_immediate(1).ok()? == 0 {
                        0
                    } else {
                        return None;
                    };
                    self.zero = Some(a == b);
                }
                Mnemonic::Sete | Mnemonic::Setne => self.write_low(dst, u8::from(self.condition(&ins)?))?,
                Mnemonic::Or | Mnemonic::And if dst.size() == 1 => {
                    let a = self.low(dst)?;
                    let b = self.low(src)?;
                    let value = if ins.mnemonic() == Mnemonic::Or { a | b } else { a & b };
                    self.write_low(dst, value)?;
                    self.zero = Some(value == 0);
                }
                Mnemonic::Jmp | Mnemonic::Je | Mnemonic::Jne if ins.op0_kind() == OpKind::NearBranch64 => {
                    if ins.mnemonic() == Mnemonic::Jmp || self.condition(&ins)? {
                        self.pc = usize::try_from(ins.near_branch_target()).ok()?;
                    }
                }
                Mnemonic::Ret if ins.op_count() == 0 => {
                    let (value, offset) = match result {
                        ReturnKind::Byte => (self.low(Register::AL)?, 0),
                        ReturnKind::Pointer => {
                            let word = self.regs[reg(Register::RAX, 8)?];
                            (word.pointer?, word.offset)
                        }
                    };
                    return Some((Event::Return { value, offset }, None));
                }
                _ => return None,
            }
        }
        None
    }
}

// Only equality between live identities matters. Rename jointly across the
// two executions so a pointer forgotten on both sides never grows the state.
fn canonicalize(a: &mut State, b: &mut State) -> u8 {
    let mut names = [0; GPRS.len() * 2 + 2];
    let mut last = 0;
    for r in a.regs.iter_mut().chain(b.regs.iter_mut()) {
        if let Some(id) = r.pointer.as_mut().filter(|id| **id != 0) {
            let name = &mut names[usize::from(*id)];
            if *name == 0 {
                last += 1;
                *name = last;
            }
            *id = *name;
        }
    }
    last
}

pub(super) fn equivalent(stock: &[u8], generated: &[u8], argc: usize, result: ReturnKind) -> Option<bool> {
    if !(1..=4).contains(&argc) {
        return None;
    }
    let mut initial = vec![(State::default(), 0)];
    for arg in 1..=argc {
        initial = initial
            .into_iter()
            .flat_map(|(state, live)| {
                (0..=live + 1).map(move |value| {
                    let mut state = state.clone();
                    state.regs[arg] = Word::pointer(value);
                    (state, live.max(value))
                })
            })
            .collect();
    }
    let mut pending = initial
        .into_iter()
        .map(|(state, _)| (state.clone(), state))
        .collect::<Vec<_>>();
    let mut seen = HashSet::new();
    while let Some((mut a, mut b)) = pending.pop() {
        canonicalize(&mut a, &mut b);
        if !seen.insert((a.clone(), b.clone())) {
            continue;
        }
        if seen.len() > 4096 {
            return None;
        }
        let (left, dst_a) = a.step_to_event(stock, result)?;
        let (right, dst_b) = b.step_to_event(generated, result)?;
        if left != right {
            return Some(false);
        }
        if let (Some(dst_a), Some(dst_b)) = (dst_a, dst_b) {
            let live = canonicalize(&mut a, &mut b);
            for value in 0..=live + 1 {
                a.regs[dst_a] = Word::pointer(value);
                b.regs[dst_b] = Word::pointer(value);
                pending.push((a.clone(), b.clone()));
            }
        }
    }
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pointer_loop_must_agree_on_each_read_and_return_including_null() {
        let stock = [
            0x48, 0x85, 0xc9, // test rcx,rcx
            0x74, 11, // je false
            0x48, 0x39, 0xd1, // cmp rcx,rdx
            0x74, 9, // je true
            0x48, 0x8b, 0x49, 0x18, // mov rcx,[rcx+0x18]
            0xeb, 0xf0, // jmp test
            0x30, 0xc0, 0xc3, // xor al,al; ret
            0xb0, 1, 0xc3, // mov al,1; ret
        ];
        let generated = [
            0x48, 0x39, 0xca, // cmp rdx,rcx
            0x41, 0x0f, 0x94, 0xc0, // sete r8b
            0x48, 0x85, 0xc9, // test rcx,rcx
            0x0f, 0x95, 0xc0, // setne al
            0x74, 11, // je ret
            0x45, 0x84, 0xc0, // test r8b,r8b
            0x75, 6, // jne ret
            0x48, 0x8b, 0x49, 0x18, // mov rcx,[rcx+0x18]
            0xeb, 0xe6, // jmp cmp
            0xc3,
        ];
        assert_eq!(equivalent(&stock, &generated, 2, ReturnKind::Byte), Some(true));
        for (i, wrong) in [(5, 0x95), (13, 0x75), (23, 0x10), (24, 0xc3)] {
            let mut candidate = generated;
            candidate[i] = wrong;
            assert_ne!(equivalent(&stock, &candidate, 2, ReturnKind::Byte), Some(true));
        }
        assert_ne!(equivalent(&stock, &generated, 1, ReturnKind::Byte), Some(true));
    }

    #[test]
    fn pointer_loop_compares_load_addresses_across_lea_and_add() {
        let stock = [
            0x48, 0x8b, 0x41, 0x10, // mov rax,[rcx+0x10]
            0x48, 0x85, 0xc0, // test rax,rax
            0x74, 11, // je false
            0x48, 0x39, 0xd0, // cmp rax,rdx
            0x74, 9, // je true
            0x48, 0x8b, 0x40, 0x30, // mov rax,[rax+0x30]
            0xeb, 0xf0, // jmp test
            0x30, 0xc0, 0xc3, // xor al,al; ret
            0xb0, 1, 0xc3, // mov al,1; ret
        ];
        let generated = [
            0x48, 0x83, 0xc1, 0x10, // add rcx,0x10
            0x48, 0x8b, 0x01, // mov rax,[rcx]
            0x48, 0x39, 0xd0, // cmp rax,rdx
            0x74, 9, // je finish
            0x48, 0x8d, 0x48, 0x30, // lea rcx,[rax+0x30]
            0x48, 0x85, 0xc0, // test rax,rax
            0x75, 0xef, // jne load
            0x48, 0x85, 0xc0, // test rax,rax
            0x0f, 0x95, 0xc0, 0xc3, // setne al; ret
        ];
        assert_eq!(equivalent(&stock, &generated, 2, ReturnKind::Byte), Some(true));
        for (position, wrong) in [(3, 0x18), (15, 0x38), (18, 0xc9)] {
            let mut candidate = generated;
            candidate[position] = wrong;
            assert_ne!(equivalent(&stock, &candidate, 2, ReturnKind::Byte), Some(true));
        }
    }

    #[test]
    fn pointer_returns_preserve_the_null_guard_and_the_loaded_identity() {
        let stock = [
            0x48, 0x8b, 0x41, 0x10, // mov rax,[rcx+16]
            0x48, 0x85, 0xc0, // test rax,rax
            0x74, 4, // je ret
            0x48, 0x8b, 0x40, 0x18, // mov rax,[rax+24]
            0xc3,
        ];
        let generated = [
            0x48, 0x8b, 0x51, 0x10, // mov rdx,[rcx+16]
            0x31, 0xc0, // xor eax,eax
            0x48, 0x85, 0xd2, // test rdx,rdx
            0x74, 4, // je ret
            0x48, 0x8b, 0x42, 0x18, // mov rax,[rdx+24]
            0xc3,
        ];
        let compare = |candidate: &[u8]| equivalent(&stock, candidate, 1, ReturnKind::Pointer);
        assert_eq!(compare(&generated), Some(true));
        for (offset, wrong) in [(9, 0x75), (13, 0x4a), (14, 0x20)] {
            let mut candidate = generated;
            candidate[offset] = wrong;
            assert_eq!(compare(&candidate), Some(false));
        }
    }
}

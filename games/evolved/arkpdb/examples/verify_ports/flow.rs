//! Symbolic Win64 call-boundary comparison. Never run either binary.
//! Track argument bytes, constants, and the result of each call. Calls
//! allow register moves and private stack spills. Straight-line leaves
//! can also read fields and perform integer addition or subtraction.
use iced_x86::{
    Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register,
    Register::{AH, BH, CH, DH, R8, R9, R12, R13, R14, R15, RAX, RBP, RBX, RCX, RDI, RDX, RSI, RSP},
};
use std::collections::HashMap;

const ARG: [Register; 4] = [RCX, RDX, R8, R9];
const SAVED: [Register; 8] = [RBX, RBP, RSI, RDI, R12, R13, R14, R15];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Byte {
    Unknown,
    Input(Register, usize),
    Value(u8),
    Result(usize, usize),
    Scalar(usize, usize),
}
type Word = [Byte; 8];
const ZERO: Byte = Byte::Value(0);
const UNKNOWN: Word = [Byte::Unknown; 8];

#[derive(Debug, PartialEq, Eq)]
struct Trace {
    calls: Vec<(u32, Vec<Word>)>,
    effects: Vec<ScalarEffect>,
    returned: Word,
}

#[derive(Debug, PartialEq, Eq)]
enum ScalarEffect {
    Load {
        base: Word,
        offset: u64,
        width: usize,
    },
    Arithmetic {
        op: Mnemonic,
        lhs: Word,
        rhs: Word,
        width: usize,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum Path {
    Returned(Trace),
    Test {
        before: Vec<(u32, Vec<Word>)>,
        effects: Vec<ScalarEffect>,
        predicate: Predicate,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Predicate {
    Zero(Word),
    Equal { lhs: Word, rhs: Word },
}

#[derive(Clone, Copy)]
enum ZeroTest {
    Known(bool),
    Symbolic(Predicate),
}

fn test_zero(mut word: Word, width: usize) -> Option<ZeroTest> {
    word[width..].fill(ZERO);
    if word.contains(&Byte::Unknown) {
        return None;
    }
    if word.iter().any(|b| matches!(b, Byte::Value(v) if *v != 0)) {
        return Some(ZeroTest::Known(false));
    }
    if word == [ZERO; 8] {
        return Some(ZeroTest::Known(true));
    }
    Some(ZeroTest::Symbolic(Predicate::Zero(word)))
}

fn test_equal(mut lhs: Word, mut rhs: Word, width: usize) -> Option<ZeroTest> {
    lhs[width..].fill(ZERO);
    rhs[width..].fill(ZERO);
    if lhs.contains(&Byte::Unknown) || rhs.contains(&Byte::Unknown) {
        return None;
    }
    if rhs == [ZERO; 8] {
        return test_zero(lhs, width);
    }
    if lhs == rhs {
        return Some(ZeroTest::Known(true));
    }
    let (lhs, rhs) = if lhs < rhs { (lhs, rhs) } else { (rhs, lhs) };
    Some(ZeroTest::Symbolic(Predicate::Equal { lhs, rhs }))
}

fn widths(abi: &str) -> Option<(Vec<usize>, usize)> {
    let (args, result) = abi.split_once('_')?;
    let args = if args == "v" { "" } else { args };
    if (args.is_empty() && !abi.starts_with("v_"))
        || args.len() > 4
        || !args.bytes().all(|c| matches!(c, b'1' | b'2' | b'4' | b'8'))
        || !matches!(result, "0" | "1" | "2" | "4" | "8")
    {
        return None;
    }
    Some((
        args.bytes().map(|c| usize::from(c - b'0')).collect(),
        result.parse().ok()?,
    ))
}

fn argument(mut word: Word, width: usize) -> Option<Word> {
    word[width..].fill(Byte::Unknown);
    (!word[..width].contains(&Byte::Unknown)).then_some(word)
}

struct Frame {
    regs: HashMap<Register, Word>,
    stack: HashMap<i64, Byte>,
    sp: i64,
    effects: Vec<ScalarEffect>,
}

fn gpr(r: Register) -> Option<Register> {
    (r.is_gpr() && !matches!(r, AH | BH | CH | DH) && r.full_register() != RSP).then(|| r.full_register())
}

impl Frame {
    fn new(args: &[usize]) -> Self {
        let mut regs = HashMap::new();
        for (reg, width) in ARG.into_iter().zip(args.iter().copied()).chain(SAVED.map(|r| (r, 8))) {
            let mut value = UNKNOWN;
            for (i, b) in value[..width].iter_mut().enumerate() {
                *b = Byte::Input(reg, i);
            }
            regs.insert(reg, value);
        }
        Self {
            regs,
            stack: HashMap::new(),
            sp: 0,
            effects: Vec::new(),
        }
    }
    fn read(&self, r: Register) -> Word {
        self.regs.get(&r).copied().unwrap_or(UNKNOWN)
    }
    fn write(&mut self, r: Register, word: Word) -> Option<()> {
        let slot = self.regs.entry(gpr(r)?).or_insert(UNKNOWN);
        slot[..r.size()].copy_from_slice(&word[..r.size()]);
        if r.size() == 4 {
            slot[4..].fill(ZERO);
        }
        Some(())
    }
    fn address(&self, ins: &Instruction) -> Option<(i64, usize)> {
        if ins.memory_base() != RSP || ins.memory_index() != Register::None {
            return None;
        }
        let len = ins.memory_size().size();
        let pos = self.sp.checked_add(ins.memory_displacement64() as i64)?;
        let end = pos.checked_add(len as i64)?;
        // The return address is never scratch space. Only the caller's
        // shadow space and this function's own frame are writable.
        (matches!(len, 1 | 2 | 4 | 8) && ((pos >= self.sp && end <= 0) || (pos >= 8 && end <= 40)))
            .then_some((pos, len))
    }
    fn load(&self, pos: i64, len: usize) -> Word {
        std::array::from_fn(|i| {
            if i < len {
                self.stack.get(&(pos + i as i64)).copied().unwrap_or(Byte::Unknown)
            } else {
                ZERO
            }
        })
    }
    fn effect(&mut self, effect: ScalarEffect, width: usize) -> Word {
        let index = self.effects.len();
        self.effects.push(effect);
        std::array::from_fn(|lane| if lane < width { Byte::Scalar(index, lane) } else { ZERO })
    }
    fn read_memory(&mut self, ins: &Instruction, leaf: bool) -> Option<Word> {
        if let Some((pos, width)) = self.address(ins) {
            return Some(self.load(pos, width));
        }
        let width = ins.memory_size().size();
        if !leaf || ins.memory_index() != Register::None || !matches!(width, 1 | 2 | 4 | 8) {
            return None;
        }
        let base = argument(self.read(gpr(ins.memory_base())?), 8)?;
        let offset = ins.memory_displacement64();
        Some(self.effect(ScalarEffect::Load { base, offset, width }, width))
    }
    fn store(&mut self, pos: i64, len: usize, word: Word) {
        for (i, b) in word.into_iter().take(len).enumerate() {
            self.stack.insert(pos + i as i64, b);
        }
    }
    fn restored(&self) -> bool {
        self.sp == 0
            && SAVED
                .iter()
                .all(|&r| self.read(r) == std::array::from_fn(|i| Byte::Input(r, i)))
    }
}

// Compiled calls must reference the right named import at precisely the
// displacement. Stock direct transfers must target the same symbol RVA.
fn trace(
    code: &[u8],
    entry: u32,
    abi: &str,
    calls: &[&str],
    reloc: Option<&HashMap<usize, String>>,
    decisions: Option<&[(Predicate, bool)]>,
) -> Option<Path> {
    let (args, result) = widths(abi)?;
    let leaf = calls.is_empty();
    let mut frame = Frame::new(&args);
    let mut events = Vec::new();
    let mut decoder = Decoder::with_ip(64, code, u64::from(entry), DecoderOptions::NONE);
    let mut flags = None;
    for _ in 0..code.len().min(1024) {
        let ins = decoder.decode();
        if ins.is_invalid()
            || ins.has_segment_prefix()
            || ins.has_lock_prefix()
            || ins.has_rep_prefix()
            || ins.has_repne_prefix()
        {
            return None;
        }
        let target = ins.op0_register();
        let source = ins.op1_register();
        let jump = |decoder: &mut Decoder<'_>| {
            let ip = ins.near_branch_target();
            let offset = usize::try_from(ip.checked_sub(u64::from(entry))?).ok()?;
            if offset >= code.len() {
                return None;
            }
            decoder.set_position(offset).ok()?;
            decoder.set_ip(ip);
            Some(())
        };
        let branch = decisions.is_some();
        match ins.mnemonic() {
            Mnemonic::Nop if branch => (),
            Mnemonic::Mov | Mnemonic::Movzx => {
                let word = match ins.op1_kind() {
                    OpKind::Register => {
                        let mut value = frame.read(gpr(source)?);
                        value[source.size()..].fill(ZERO);
                        value
                    }
                    OpKind::Memory => frame.read_memory(&ins, leaf)?,
                    _ => ins.try_immediate(1).ok()?.to_le_bytes().map(Byte::Value),
                };
                match ins.op0_kind() {
                    OpKind::Register => frame.write(target, word)?,
                    OpKind::Memory => {
                        let (pos, len) = frame.address(&ins)?;
                        frame.store(pos, len, word);
                    }
                    _ => return None,
                }
            }
            Mnemonic::Xor if target == source => {
                frame.write(target, [ZERO; 8])?;
                flags = Some(ZeroTest::Known(true));
            }
            Mnemonic::Test if branch && target == source => {
                flags = test_zero(frame.read(gpr(target)?), target.size());
            }
            Mnemonic::Cmp if branch && ins.try_immediate(1).ok() == Some(0) => {
                flags = match ins.op0_kind() {
                    OpKind::Register => test_zero(frame.read(gpr(target)?), target.size()),
                    OpKind::Memory => {
                        let (pos, len) = frame.address(&ins)?;
                        test_zero(frame.load(pos, len), len)
                    }
                    _ => return None,
                };
            }
            Mnemonic::Cmp if branch && leaf && ins.op0_kind() == OpKind::Register => {
                let rhs = match ins.op1_kind() {
                    OpKind::Register => frame.read(gpr(source)?),
                    OpKind::Memory => frame.read_memory(&ins, leaf)?,
                    _ => ins.try_immediate(1).ok()?.to_le_bytes().map(Byte::Value),
                };
                flags = test_equal(frame.read(gpr(target)?), rhs, target.size());
            }
            Mnemonic::Je | Mnemonic::Jne | Mnemonic::Cmove | Mnemonic::Cmovne | Mnemonic::Sete | Mnemonic::Setne
                if branch =>
            {
                let zero = match flags? {
                    ZeroTest::Known(zero) => zero,
                    ZeroTest::Symbolic(predicate) => match decisions?.iter().find(|(test, _)| *test == predicate) {
                        Some((_, zero)) => *zero,
                        None => {
                            return Some(Path::Test {
                                before: events,
                                effects: frame.effects,
                                predicate,
                            });
                        }
                    },
                };
                let take = zero == matches!(ins.mnemonic(), Mnemonic::Je | Mnemonic::Cmove | Mnemonic::Sete);
                if matches!(ins.mnemonic(), Mnemonic::Je | Mnemonic::Jne) {
                    if ins.op0_kind() != OpKind::NearBranch64 {
                        return None;
                    }
                    if take {
                        jump(&mut decoder)?;
                    }
                } else if matches!(ins.mnemonic(), Mnemonic::Sete | Mnemonic::Setne) {
                    if !leaf || ins.op0_kind() != OpKind::Register || target.size() != 1 {
                        return None;
                    }
                    let mut byte = UNKNOWN;
                    byte[0] = Byte::Value(u8::from(take));
                    frame.write(target, byte)?;
                } else {
                    if ins.op0_kind() != OpKind::Register || ins.op1_kind() != OpKind::Register {
                        return None;
                    }
                    if take {
                        frame.write(target, frame.read(gpr(source)?))?;
                    } else if target.size() == 4 {
                        frame.write(target, frame.read(gpr(target)?))?;
                    }
                }
            }
            Mnemonic::Add | Mnemonic::Sub if target == RSP => {
                let n = ins.try_immediate(1).ok()?;
                if n > 4096 || n % 8 != 0 {
                    return None;
                }
                frame.sp += if ins.mnemonic() == Mnemonic::Add {
                    n as i64
                } else {
                    -(n as i64)
                };
                if !(-4096..=0).contains(&frame.sp) {
                    return None;
                }
                frame.stack.retain(|&pos, _| pos >= frame.sp);
                flags = None;
            }
            Mnemonic::Add | Mnemonic::Sub if leaf && ins.op0_kind() == OpKind::Register => {
                let width = target.size();
                let lhs = argument(frame.read(gpr(target)?), width)?;
                let operand = match ins.op1_kind() {
                    OpKind::Register => frame.read(gpr(source)?),
                    OpKind::Memory => frame.read_memory(&ins, leaf)?,
                    _ => ins.try_immediate(1).ok()?.to_le_bytes().map(Byte::Value),
                };
                let rhs = argument(operand, width)?;
                let word = frame.effect(
                    ScalarEffect::Arithmetic {
                        op: ins.mnemonic(),
                        lhs,
                        rhs,
                        width,
                    },
                    width,
                );
                frame.write(target, word)?;
                flags = None;
            }
            Mnemonic::Push if target.is_gpr64() && frame.sp >= -4088 => {
                frame.sp -= 8;
                frame.store(frame.sp, 8, frame.read(gpr(target)?));
            }
            Mnemonic::Pop if target.is_gpr64() && frame.sp <= -8 => {
                frame.write(target, frame.load(frame.sp, 8))?;
                frame.sp += 8;
                frame.stack.retain(|&pos, _| pos >= frame.sp);
            }
            Mnemonic::Call | Mnemonic::Jmp if ins.op0_kind() == OpKind::NearBranch64 => {
                let pos = decoder.position().checked_sub(4)?;
                let destination = ins.near_branch_target();
                let label = if branch {
                    if ins.mnemonic() == Mnemonic::Jmp
                        && (u64::from(entry)..u64::from(entry) + code.len() as u64).contains(&destination)
                        && reloc.is_none_or(|r| !r.contains_key(&pos))
                    {
                        jump(&mut decoder)?;
                        continue;
                    }
                    calls.iter().copied().find(|label| {
                        if let Some(symbols) = reloc {
                            symbols.get(&pos).is_some_and(|symbol| symbol == *label)
                        } else {
                            label
                                .strip_prefix("dep_")
                                .and_then(|suffix| suffix.split_once('_'))
                                .and_then(|(rva, _)| u64::from_str_radix(rva, 16).ok())
                                == Some(destination)
                        }
                    })?
                } else {
                    *calls.get(events.len())?
                };
                let (addr, signature) = label.strip_prefix("dep_")?.split_once('_')?;
                let addr = u32::from_str_radix(addr, 16).ok()?;
                let (params, ret) = widths(signature)?;
                if let Some(symbols) = reloc {
                    if ins.len() != 5 || symbols.get(&pos)?.as_str() != label || code[pos..pos + 4] != [0; 4] {
                        return None;
                    }
                } else if ins.near_branch_target() != u64::from(addr) {
                    return None;
                }
                let values = ARG
                    .into_iter()
                    .zip(params)
                    .map(|(r, width)| argument(frame.read(r), width))
                    .collect::<Option<Vec<_>>>()?;
                events.push((addr, values));
                frame.regs.retain(|r, _| SAVED.contains(r));
                let mut value = UNKNOWN;
                for (i, b) in value[..ret].iter_mut().enumerate() {
                    *b = Byte::Result(events.len(), i);
                }
                frame.write(RAX, value)?;
                flags = None;
                if ins.mnemonic() == Mnemonic::Jmp {
                    return finish(frame, result, events, calls, reloc, branch);
                }
                if frame.sp > -40 || frame.sp.rem_euclid(16) != 8 {
                    return None;
                }
                frame.stack.retain(|&pos, _| pos >= frame.sp + 32);
            }
            Mnemonic::Ret if ins.op_count() == 0 => return finish(frame, result, events, calls, reloc, branch),
            _ => return None,
        }
        if !decoder.can_decode() {
            return None;
        }
    }
    None
}

fn finish(
    frame: Frame,
    result: usize,
    events: Vec<(u32, Vec<Word>)>,
    calls: &[&str],
    reloc: Option<&HashMap<usize, String>>,
    branch: bool,
) -> Option<Path> {
    if !frame.restored() || (!branch && (events.len() != calls.len() || reloc.is_some_and(|r| r.len() != events.len())))
    {
        return None;
    }
    Some(Path::Returned(Trace {
        calls: events,
        returned: argument(frame.read(RAX), result)?,
        effects: frame.effects,
    }))
}

pub(super) fn leaf_equivalent(stock: &[u8], generated: &[u8], abi: &str) -> Option<bool> {
    Some(trace(stock, 0, abi, &[], None, None)? == trace(generated, 0, abi, &[], None, None)?)
}

pub(super) fn compare(
    stock: &[u8],
    entry: u32,
    generated: &[u8],
    abi: &str,
    calls: &[&str],
    reloc: &HashMap<usize, String>,
) -> &'static str {
    match (
        trace(stock, entry, abi, calls, None, None),
        trace(generated, 0, abi, calls, Some(reloc), None),
    ) {
        (Some(a), Some(b)) if a == b => "call-flow",
        (Some(_), Some(_)) => "different-flow",
        _ => "unsupported-flow",
    }
}

// Reachability and relocation ownership are checked by the caller. Compare
// both outcomes of the same symbolic zero tests, including the calls that
// happened before each test. A call's result can be any value of its ABI type.
pub(super) fn branch_equivalent(
    stock: &[u8],
    entry: u32,
    generated: &[u8],
    abi: &str,
    calls: &[&str],
    reloc: &HashMap<usize, String>,
) -> Option<bool> {
    let mut pending = vec![Vec::new()];
    let mut explored = 0;
    while let Some(mut decisions) = pending.pop() {
        explored += 1;
        if explored > 64 {
            return None;
        }
        let a = trace(stock, entry, abi, calls, None, Some(&decisions))?;
        let b = trace(generated, 0, abi, calls, Some(reloc), Some(&decisions))?;
        if a != b {
            return Some(false);
        }
        if let Path::Test { predicate, .. } = a {
            decisions.push((predicate, false));
            pending.push(decisions.clone());
            decisions.last_mut()?.1 = true;
            pending.push(decisions);
        }
    }
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    const TAIL: &[u8] = &[0xe9, 0, 0, 0, 0];
    const TARGET: &str = "dep_200_8_8";

    #[test]
    fn a_register_move_only_needs_to_preserve_the_return_width() {
        let low = [0x89, 0xc8, 0xc3]; // mov eax,ecx; ret
        let wide = [0x48, 0x89, 0xc8, 0xc3]; // mov rax,rcx; ret
        assert_eq!(leaf_equivalent(&low, &wide, "8_4"), Some(true));
        assert_eq!(leaf_equivalent(&low, &wide, "8_8"), Some(false));
        assert_ne!(leaf_equivalent(&low, &[0x89, 0xd0, 0xc3], "88_4"), Some(true));
        assert_ne!(leaf_equivalent(&low, &[0x8b, 0x01, 0xc3], "8_4"), Some(true));
    }

    #[test]
    fn scalar_leaves_preserve_both_container_reads_and_the_subtraction() {
        let stock = [
            0x48, 0x89, 0x4c, 0x24, 8, // mov [rsp+8],rcx
            0x48, 0x8b, 0x44, 0x24, 8, // mov rax,[rsp+8]
            0x8b, 0x48, 0x10, // mov ecx,[rax+16]
            0x8b, 0x50, 0x20, // mov edx,[rax+32]
            0x29, 0xd1, // sub ecx,edx
            0x89, 0xc8, // mov eax,ecx
            0xc3,
        ];
        let generated = [
            0x8b, 0x41, 0x10, // mov eax,[rcx+16]
            0x2b, 0x41, 0x20, // sub eax,[rcx+32]
            0xc3,
        ];
        let compare = |candidate: &[u8]| leaf_equivalent(&stock, candidate, "8_4");
        assert_eq!(compare(&generated), Some(true));
        for (index, wrong) in [(2, 0x20), (3, 0x03), (5, 0x28)] {
            let mut candidate = generated;
            candidate[index] = wrong;
            assert_eq!(compare(&candidate), Some(false));
        }
        let widened = [0x48, 0x8b, 0x41, 0x10, 0x2b, 0x41, 0x20, 0xc3];
        assert_eq!(compare(&widened), Some(false));
    }

    #[test]
    fn enum_wrapper_compares_a_zero_extended_byte_with_the_full_argument() {
        let stock = [
            0x89, 0x54, 0x24, 0x10, // spill edx
            0x48, 0x89, 0x4c, 0x24, 8, // spill rcx
            0x48, 0x83, 0xec, 0x18, // sub rsp,24
            0x48, 0x8b, 0x44, 0x24, 0x20, // load rcx into rax
            0x0f, 0xb6, 0x00, // movzx eax,byte ptr [rax]
            0x3b, 0x44, 0x24, 0x28, // cmp eax,dword ptr [rsp+40]
            0x75, 9, // jne false
            0xc7, 4, 0x24, 1, 0, 0, 0, // true
            0xeb, 7, // jmp return
            0xc7, 4, 0x24, 0, 0, 0, 0, // false
            0x0f, 0xb6, 4, 0x24, // movzx eax,byte ptr [rsp]
            0x48, 0x83, 0xc4, 0x18, // add rsp,24
            0xc3,
        ];
        let check = |candidate| branch_equivalent(&stock, 0, candidate, "84_1", &[], &HashMap::new());
        let correct = [0x0f, 0xb6, 1, 0x39, 0xc2, 0x0f, 0x94, 0xc0, 0xc3];
        assert_eq!(check(&correct), Some(true));
        // Loading four bytes would treat [2, 1, 0, 0] as 258 instead of 2.
        let wide_load = [0x8b, 1, 0x39, 0xc2, 0x0f, 0x94, 0xc0, 0xc3];
        assert_eq!(check(&wide_load), Some(false));
        // Comparing only DL would accept argument 258 when the stored byte is 2.
        let truncated_argument = [0x0f, 0xb6, 1, 0x38, 0xc2, 0x0f, 0x94, 0xc0, 0xc3];
        assert_eq!(check(&truncated_argument), Some(false));
        let mut inverted = correct;
        inverted[6] = 0x95;
        assert_eq!(check(&inverted), Some(false));
    }

    #[test]
    fn spilled_argument_and_tail_transfer_agree_only_for_the_right_target_and_result() {
        let native = [
            0x48, 0x89, 0x4c, 0x24, 8, // save rcx in home slot
            0x48, 0x83, 0xec, 40, 0x48, 0x8b, 0x4c, 0x24, 48, 0xe8, 0xed, 0, 0, 0, // 0x113 + 0xed
            0x48, 0x83, 0xc4, 40, 0xc3,
        ];
        let imports = HashMap::from([(1, TARGET.to_owned())]);
        let check = |bytes: &[u8]| compare(bytes, 0x100, TAIL, "8_8", &[TARGET], &imports);
        assert_eq!(check(&native), "call-flow");
        let mut wrong = native;
        wrong[15] -= 1;
        assert_ne!(check(&wrong), "call-flow");
        let mut result = native[..23].to_vec();
        result.extend([0x31, 0xc0, 0xc3]); // replace result
        assert_eq!(check(&result), "different-flow");
        assert_ne!(check(&native[..23]), "call-flow");
        let altered = HashMap::from([(1, "dep_300_8_8".to_owned())]);
        assert_ne!(compare(&native, 0x100, TAIL, "8_8", &[TARGET], &altered), "call-flow");
        assert_ne!(
            compare(&native, 0x100, TAIL, "8_8", &[TARGET], &HashMap::new()),
            "call-flow"
        );
    }

    #[test]
    fn call_order_and_result_forwarding_are_observable() {
        let mut native = vec![
            0x48, 0x83, 0xec, 40, 0xe8, 0xf7, 0, 0, 0, // call 200
            0x48, 0x89, 0xc1, // mov rcx,rax
            0x48, 0x83, 0xc4, 40, 0xe9, 0xeb, 1, 0, 0, // jmp 300
        ];
        let second = "dep_300_8_8";
        let mut rust = native.clone();
        rust[5..9].fill(0);
        rust[17..].fill(0);
        let imports = HashMap::from([(5, TARGET.to_owned()), (17, second.to_owned())]);
        let check = |bytes: &[u8], calls: &[&str]| compare(bytes, 0x100, &rust, "8_8", calls, &imports);
        assert_eq!(check(&native, &[TARGET, second]), "call-flow");
        assert_ne!(check(&native, &[second, TARGET]), "call-flow");
        assert_ne!(check(&native, &[TARGET]), "call-flow");
        native[11] = 0xd1; // rdx was clobbered
        assert_ne!(check(&native, &[TARGET, second]), "call-flow");
    }

    #[test]
    fn reject_changed_receiver_corrupt_frames_or_external_effects() {
        let imports = HashMap::from([(1, TARGET.to_owned())]);
        let check = |prefix: &[u8]| {
            let mut stock = prefix.to_vec();
            stock.extend([0xe9, 0xfb - prefix.len() as u8, 0, 0, 0]);
            compare(&stock, 0x100, TAIL, "88_8", &[TARGET], &imports)
        };
        assert_eq!(check(&[]), "call-flow");
        assert_eq!(check(&[0x48, 0x89, 0xd1]), "different-flow");
        for bad in [
            &[0x53][..],
            &[0x48, 0x89, 0xcb],
            &[0x48, 0x89, 0x11],
            &[0x48, 0x89, 0x0c, 0x24],
            &[0x75, 0],
        ] {
            assert_eq!(check(bad), "unsupported-flow");
        }
    }
}

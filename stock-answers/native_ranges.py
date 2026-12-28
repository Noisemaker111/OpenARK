"""Infer fixed byte ranges of erased pointer arguments in straight-line x64 leaves."""
from functools import lru_cache
import re

from capstone import CS_AC_WRITE, CS_GRP_CALL, CS_GRP_JUMP, CS_GRP_RET, x86
from iced_x86 import Decoder, FlowControl, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register, RegisterExt


@lru_cache(maxsize=4096)
def index_limits(program, start, end, kind):
    """Find a field used as an index into a fixed array on the same receiver.

    Follow the load, scale and address calculation within a basic block. Only
    a stride that agrees with both the PDB field width and count is evidence.
    """
    arrays = {}
    for name, (at, n, _, _, decl) in program.a.layouts.of(kind)[1].items():
        match = re.search(r" (\w+)\[(\d+)\]$", decl)
        if match and match[1] == name and (count := int(match[2])) and n % count == 0:
            arrays[at, n//count] = count
    if not arrays:
        return {}
    limits, loaded, addresses = {}, {}, {}
    info = InstructionInfoFactory()
    reg = RegisterExt.full_register
    for op in Decoder(64, program.a.read(start, end-start), ip=start):
        if op.flow_control != FlowControl.NEXT:
            loaded.clear()
            addresses.clear()
            continue
        dst = reg(op.op0_register)
        src = reg(op.op1_register)
        base, off = reg(op.memory_base), op.memory_displacement
        index, address = None, None
        if op.op0_kind == OpKind.REGISTER:
            if op.op1_kind == OpKind.MEMORY and not op.memory_index and base:
                if op.mnemonic in (Mnemonic.MOV, Mnemonic.MOVZX, Mnemonic.MOVSX, Mnemonic.MOVSXD):
                    index = (base, off, 1)
                elif op.mnemonic == Mnemonic.LEA:
                    address = (base, off)
            elif op.mnemonic == Mnemonic.SHL and op.op1_kind == OpKind.IMMEDIATE8 and dst in loaded:
                obj, field, stride = loaded[dst]
                index = obj, field, stride << op.immediate8
            elif op.mnemonic == Mnemonic.ADD and dst in addresses and src in loaded:
                obj, field, stride = loaded[src]
                target, offset = addresses[dst]
                if target == obj and (count := arrays.get((offset, stride))):
                    limits[field] = min(count, limits.get(field, count))
        for used in info.info(op).used_registers():
            if used.access in (OpAccess.READ, OpAccess.COND_READ):
                continue
            written = reg(used.register)
            for table in (loaded, addresses):
                for key in list(table):
                    if key == written or table[key][0] == written:
                        del table[key]
        if index and index[0] != dst:
            loaded[dst] = index
        if address and address[0] != dst:
            addresses[dst] = address
    return limits


def byte_range(program, start, end, slot):
    """Follow one incoming pointer through copies and spills in the caller's home area.

    Return only a small contiguous range. An indexed access, a branch, or an
    unknown source cannot establish a length. Execution checks the bounds again.
    """
    registers = (x86.X86_REG_RCX, x86.X86_REG_RDX, x86.X86_REG_R8, x86.X86_REG_R9)
    if end-start > 1024:
        return None
    aliases = {registers[slot]} if slot < 4 else set()
    stack = {8+slot*8} if slot >= 4 else set()
    seen = set()
    for op in program.md.disasm(program.a.read(start, end-start), start):
        if op.group(CS_GRP_RET):
            if not seen or max(seen)-min(seen)+1 != len(seen) or len(seen) > 256:
                return None
            return min(seen), len(seen)
        if op.group(CS_GRP_CALL) or op.group(CS_GRP_JUMP):
            return None
        operands = op.operands
        for operand in operands:
            if operand.type != x86.X86_OP_MEM:
                continue
            mem = operand.mem
            if mem.base not in aliases:
                continue
            if mem.index or mem.disp < 0 or mem.disp+operand.size > 1024*1024:
                return None
            if op.mnemonic != "lea":
                seen.update(range(mem.disp, mem.disp+operand.size))
        # Remember provenance only for complete pointer copies. Invalidate a
        # register even for a write through its low byte or 32-bit alias.
        copied = None
        if op.mnemonic == "mov" and len(operands) == 2 and operands[1].size == 8:
            dst, src = operands
            if src.type == x86.X86_OP_REG and src.reg in aliases:
                copied = dst
            if src.type == x86.X86_OP_MEM and src.mem.base == x86.X86_REG_RSP and not src.mem.index and src.mem.disp in stack:
                copied = dst
        for reg in op.regs_access()[1]:
            name = op.reg_name(reg)
            if name in ("rsp", "esp"):
                return None
            aliases = {r for r in aliases if not same_register(op.reg_name(r), name)}
        for operand in operands:
            if operand.type == x86.X86_OP_MEM and operand.access & CS_AC_WRITE and operand.mem.base == x86.X86_REG_RSP:
                if operand.mem.index:
                    return None
                at = operand.mem.disp
                stack = {p for p in stack if at+operand.size <= p or p+8 <= at}
        if copied is not None:
            if copied.type == x86.X86_OP_REG:
                aliases.add(copied.reg)
            elif copied.type == x86.X86_OP_MEM and copied.mem.base == x86.X86_REG_RSP and not copied.mem.index:
                stack.add(copied.mem.disp)
    return None


def same_register(reg, name):
    if reg in ("rax", "rbx", "rcx", "rdx"):
        return name in (reg, "e"+reg[1:], reg[1:], reg[1]+"l", reg[1]+"h")
    if reg in ("rsi", "rdi", "rbp", "rsp"):
        return name in (reg, "e"+reg[1:], reg[1:], reg[1:]+"l")
    return name in (reg, reg+"b", reg+"w", reg+"d")


def forwarding_slots(program, frame, address, length):
    """Which argument slots could the caller supply before its first direct call?
    Include all incoming slots and every slot it writes, even partially. A wrapper
    may spill its own arguments or load a function name before forwarding this.
    """
    from ark_image import BASE, Unanswered
    if address-BASE not in program.names or length > 64:
        return 4
    ops = list(Decoder(64, program.a.read(address, length), ip=address))
    if not ops or ops[-1].flow_control != FlowControl.CALL or ops[-1].op0_kind != OpKind.NEAR_BRANCH64:
        return 4
    high = 1
    info = InstructionInfoFactory()
    registers = {Register.RDX: 2, Register.R8: 3, Register.R9: 4,
                 Register.ZMM1: 2, Register.ZMM2: 3, Register.ZMM3: 4}
    for op in ops[:-1]:
        if op.is_invalid or op.flow_control != FlowControl.NEXT:
            return 4
        for used in info.info(op).used_registers():
            if used.access not in (OpAccess.READ, OpAccess.COND_READ):
                high = max(high, registers.get(RegisterExt.full_register(used.register), 0))
    if high == 4:
        return 4
    r = address-BASE
    try:
        entry = program.common_call(r) if r in program.folded else program.names[r]
        if not entry:
            return 4
        name, m = entry
        sig = program.prototype(r, name, m)
    except Unanswered:
        return 4
    return max(high, int(sig.member) + int(frame.storage(sig)) + len(sig.params))

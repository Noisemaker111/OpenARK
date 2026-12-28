"""Infer fixed byte ranges of erased pointer arguments in straight-line x64 leaves."""
from capstone import CS_AC_WRITE, CS_GRP_CALL, CS_GRP_JUMP, CS_GRP_RET, x86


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
    """An entry block that adjusts only the stack and this cannot have supplied any extra registers."""
    from ark_image import BASE, Unanswered
    if address-BASE not in program.names or length > 64:
        return 4
    ops = list(program.md.disasm(program.a.read(address, length), address))
    if not ops or not ops[-1].group(CS_GRP_CALL) or ops[-1].operands[0].type != x86.X86_OP_IMM:
        return 4
    for op in ops[:-1]:
        if op.mnemonic == "sub" and op.operands[0].reg == x86.X86_REG_RSP:
            continue
        if op.mnemonic in ("lea", "mov") and op.operands[0].type == x86.X86_OP_REG and op.operands[0].reg == x86.X86_REG_RCX:
            continue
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
    return max(1, int(sig.member) + int(frame.storage(sig)) + len(sig.params))

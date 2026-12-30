"""Rank setting loads on the receiver and in calls on that same receiver, including methods the shared Blood reader cannot yet finish."""
import argparse
from collections import defaultdict
from functools import lru_cache
from pathlib import Path

from iced_x86 import (Decoder, FlowControl as Flow, InstructionInfoFactory, MemorySizeExt, Mnemonic as M,
                      OpAccess as Access, OpKind as Op, Register as R, RegisterExt)

import ark_image as image
from native_program import Program
from setting_readers import candidates, inputs, print_rank

READ = (Access.READ, Access.COND_READ, Access.READ_WRITE, Access.READ_COND_WRITE)
VOLATILE = (R.RAX, R.RCX, R.RDX, R.R8, R.R9, R.R10, R.R11)
LOADS = (M.MOV, M.MOVZX, M.MOVSX, M.MOVSXD)


def mask(insn):
    """A test of specific bits. Never attribute a packed word load to all its flags."""
    if insn.op_count != 2 or not Op.IMMEDIATE8 <= insn.op1_kind <= Op.IMMEDIATE32TO64:
        return 0
    if insn.mnemonic == M.TEST or (insn.mnemonic == M.AND and insn.op0_kind == Op.REGISTER):
        return insn.immediate(1)
    if insn.mnemonic == M.BT:
        return 1 << insn.immediate8
    return 0


def sites(code, start, fields, calls=None):
    """Follow the incoming receiver through copies and spills along paths inside this symbol.

    The first path to an instruction is enough for ranking. A later different path, a
    stack alias or a pointer obtained from another object needs the full reader.
    """
    info = InstructionInfoFactory()
    ops = {op.ip: op for op in Decoder(64, code, ip=start)}
    todo = [(start, {R.RCX: 0}, {}, 0, {})]
    found = set()

    def note(at, width, bits):
        for key, begin, end, bit in fields.get(at, ()):
            if bit is None:
                if begin <= at and at + width <= end:
                    found.add(key)
            elif at * 8 <= bit < (at+width)*8 and bits & (1 << (bit - at*8)):
                found.add(key)

    while todo:
        ip, pointers, loaded, sp, saved = todo.pop()
        while pointers or loaded or saved:
            op = ops.pop(ip, None)
            if not op or op.is_invalid:
                break
            ip = op.next_ip
            if calls is not None and pointers.get(R.RCX) == 0:
                # A tail jump can pass the very same receiver on to a base method.
                if (op.flow_control in (Flow.CALL, Flow.UNCONDITIONAL_BRANCH, Flow.CONDITIONAL_BRANCH)
                        and op.op0_kind == Op.NEAR_BRANCH64 and not start <= op.near_branch_target < start + len(code)):
                    calls.add(("direct", op.near_branch_target))
                if (op.flow_control in (Flow.INDIRECT_CALL, Flow.INDIRECT_BRANCH)
                        and op.op0_kind == Op.MEMORY and not op.memory_index
                        and loaded.get(op.memory_base) == (0, 8, 0) and op.memory_displacement % 8 == 0):
                    calls.add(("virtual", op.memory_displacement))
            if op.flow_control in (Flow.CALL, Flow.INDIRECT_CALL):
                for reg in VOLATILE:
                    pointers.pop(reg, None)
                    loaded.pop(reg, None)
                continue
            if op.flow_control == Flow.CONDITIONAL_BRANCH:
                todo.append((op.near_branch_target, pointers.copy(), loaded.copy(), sp, saved.copy()))
                continue
            if op.flow_control == Flow.UNCONDITIONAL_BRANCH:
                ip = op.near_branch_target
                continue
            if op.flow_control != Flow.NEXT:
                break
            effect = info.info(op)
            dst = RegisterExt.full_register(op.op0_register)
            pointer = load = None
            if op.mnemonic == M.MOV and RegisterExt.is_gpr64(op.op0_register):
                pointer = pointers.get(op.op1_register)
            if op.memory_base == R.RSP and not op.memory_index:
                slot = sp + op.memory_displacement
                if op.op0_kind == Op.MEMORY and effect.op0_access not in (Access.READ, Access.COND_READ):
                    width = MemorySizeExt.size(op.memory_size)
                    for old in tuple(saved):
                        if old < slot + width and slot < old + 8:
                            del saved[old]
                    if op.mnemonic == M.MOV and op.op1_register in pointers:
                        saved[slot] = pointers[op.op1_register]
                elif op.mnemonic == M.MOV and RegisterExt.is_gpr64(op.op0_register):
                    pointer = saved.get(slot)
            if op.op0_register == R.RSP and op.mnemonic in (M.ADD, M.SUB):
                if not Op.IMMEDIATE8 <= op.op1_kind <= Op.IMMEDIATE32TO64:
                    break
                sp += op.immediate(1) if op.mnemonic == M.ADD else -op.immediate(1)
            else:
                sp += op.stack_pointer_increment
            if op.memory_base in pointers and not op.memory_index:
                at = pointers[op.memory_base] + op.memory_displacement
                if op.mnemonic == M.LEA and RegisterExt.is_gpr64(op.op0_register):
                    pointer = at
                elif (at in fields or calls is not None and at == 0) and any(m.access in READ for m in effect.used_memory()):
                    width = MemorySizeExt.size(op.memory_size)
                    if width:
                        # Track the primary method table at zero even when no
                        # setting lives there. A call can use it later.
                        note(at, width, mask(op))
                        if op.mnemonic in LOADS and RegisterExt.is_gpr(op.op0_register):
                            load = (at, width, 0)
            if dst in loaded and op.op0_register not in (R.AH, R.BH, R.CH, R.DH):
                at, width, shift = loaded[dst]
                bits = mask(op)
                if op.mnemonic == M.NOT:
                    load = loaded[dst]
                if op.mnemonic == M.SHR and op.op1_kind in (Op.IMMEDIATE8, Op.IMMEDIATE8_2ND):
                    if shift + op.immediate8 < width*8:
                        load = at, width, shift + op.immediate8
                if op.mnemonic == M.TEST and op.op0_register == op.op1_register and ip in ops and ops[ip].mnemonic in (M.JS, M.JNS):
                    bits = 1 << (RegisterExt.size(op.op0_register)*8 - 1)
                if bits:
                    note(at, width, bits << shift)
            for used in effect.used_registers():
                if used.access not in (Access.READ, Access.COND_READ):
                    reg = RegisterExt.full_register(used.register)
                    pointers.pop(reg, None)
                    loaded.pop(reg, None)
            if pointer is not None:
                pointers[dst] = pointer
            if load is not None:
                loaded[dst] = load
    return found


def index(layouts, settings):
    declared = defaultdict(dict)
    for key in settings:
        owner, _, field = key.partition("::")
        declared[owner][field.lower()] = key

    @lru_cache(None)
    def fields(owner):
        if not layouts.known(owner):
            return {}
        _, props, bases = layouts.of(owner)
        result = defaultdict(list)
        for base in [owner] + [b for off, b in bases if off == 0]:
            if base not in declared:
                continue
            for name, layout in layouts.of(base)[1].items():
                key = declared[base].get(name.lower())
                if not key or props.get(name) != layout:
                    continue
                at, size, shift, count, _ = layout
                if count and count != 1:
                    continue
                bit = at*8 + shift if count else None
                for offset in range(at, at + size):
                    result[offset].append((key, at, at + size, bit))
        return result
    return fields


def inherited_reads(rows, bases):
    """Walk calls backwards until no caller learns of another candidate.

    A compiler can give unrelated methods one address. Only pass a setting
    up an edge to a receiver that actually inherits the called class.
    """
    targets = defaultdict(list)
    for name, (addr, owner, _, _) in rows.items():
        targets[addr].append((name, owner))
    callers = defaultdict(set)
    found = {}
    for name, (_, owner, keys, calls) in rows.items():
        if keys:
            found[name] = set(keys)
        for dest in calls:
            for callee, declared in targets.get(dest, ()):
                if declared == owner or declared in bases(owner):
                    callers[callee].add(name)
    todo = list(found)
    while todo:
        callee = todo.pop()
        for caller in callers.get(callee, ()):
            keys = found.setdefault(caller, set())
            if not found[callee] <= keys:
                keys.update(found[callee])
                todo.append(caller)
    return found


def direct(p, pairs, why):
    """The original direct-only scan for consumers that request just loads."""
    yield from discover(p, pairs, why, callers=False)


def discover(p, pairs, why, *, callers=True):
    fields = index(p.a.layouts, pairs)
    # Include methods of subclasses that declare no setting of their own.
    owners = {c for c in p.a.class_flags if fields(c)}
    rows = {}

    @lru_cache(None)
    def bases(owner):
        return {base for off, base in p.a.layouts.of(owner)[2] if off == 0}

    @lru_cache(None)
    def virtual(owner, slot):
        # Only slots declared by the receiver or a primary base can belong to it.
        if not any((kind, slot) in p.virtual_slots for kind in (owner, *bases(owner))):
            return None
        try:
            return p.a.u64(image.BASE + p.a.table_of(owner) + slot)
        except (KeyError, image.Unanswered):
            return None

    for key in candidates(p, pairs, None, owners):
        name, _, variant = key.partition("#")
        try:
            rva, size, sig = p.body(name, int(variant) if variant else None)
        except image.Unanswered as e:
            print(key, str(e), sep="\t", file=why)
            continue
        if not sig.member or sig.constructor:
            continue
        owner, _, method = name.rpartition("::")
        if method == owner or method.startswith("~"):
            continue
        layout = fields(sig.owner or owner)
        if layout:
            addr = image.BASE + rva
            calls = set() if callers else None
            keys = sites(p.a.read(addr, size), addr, layout, calls)
            if callers:
                cls = sig.owner or owner
                destinations = {n if kind == "direct" else virtual(cls, n) for kind, n in calls}
                destinations.discard(None)
                rows[key] = addr, cls, keys, destinations
            elif keys:
                yield key, keys
    if callers:
        found = inherited_reads(rows, bases)
        # Keep existing method names stable when the generator resolves
        # collisions. Append the newly discovered callers in program order.
        for has_direct in (True, False):
            for key, (_, _, keys, _) in rows.items():
                if bool(keys) == has_direct and key in found:
                    yield key, found[key]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("table", type=Path)
    parser.add_argument("--callers", action="store_true", help="include calls and tail jumps on the same receiver")
    parser.add_argument("--why", type=Path, required=True)
    args = parser.parse_args()
    pairs, present = inputs(args.table)
    with args.why.open("w") as why:
        print_rank(discover(Program(image.Ark()), pairs, why, callers=args.callers), pairs, present)

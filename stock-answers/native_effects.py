"""Find the client's observed call labels that cannot write outside their own stack frame.

Use the same PDB aliases as the asker. Publish only the set of proven labels, never the image,
addresses or instructions. Run with the native asker's Python environment from the repository root.
"""
from array import array
from collections import defaultdict
import re

from iced_x86 import (Decoder, FlowControl, InstructionInfoFactory, MemorySizeExt, Mnemonic,
                      OpAccess, OpKind, Register, RegisterExt)
from native_questions import ROOT, Program, engine_calls, image, quoted

WRITE = {OpAccess.WRITE, OpAccess.COND_WRITE, OpAccess.READ_WRITE, OpAccess.READ_COND_WRITE}
F = FlowControl
INFO = InstructionInfoFactory()


def answers():
    for path in sorted((ROOT / "client-answers/answers").glob("native-*.tsv")):
        with path.open() as lines:
            for line in lines:
                if not line or line[0] in "#%":
                    continue
                name, _, _, cells = line.split("\t")
                words = cells.split()
                n = int(words[0])
                yield name, array("H", map(int, words[1:1+(n+1)//2])).tobytes()[:n].decode()


def observed():
    # The sky DLLs have their own symbols. Never transfer a proof across images.
    sky = {c[1] for line in (ROOT / "ark-client-list/stock.tsv").read_text().splitlines()
           if (c := line.split("\t"))[0] == "clouds"}
    client, other = set(), set()
    for name, text in answers():
        (other if name in sky else client).update(call.partition("(")[0] for call in text.split("|>")[1:])
    return client - other


def dependencies(code, start):
    """Walk every path. Track RSP from entry; the return address and the caller's frame are not scratch.
    The x64 caller also reserves 32 bytes immediately above the return address for the callee.
    """
    todo, seen, calls = [(start, 0)], {}, set()
    while todo:
        pc, sp = todo.pop()
        if pc in seen:
            if sp != seen[pc]:
                return None
            continue
        if not start <= pc < start + len(code):
            return None
        seen[pc] = sp
        op = Decoder(64, code[pc-start:pc-start+15], ip=pc).decode()
        flow = op.flow_control
        if op.is_invalid or op.is_privileged or op.has_lock_prefix or op.has_segment_prefix:
            return None
        if flow == F.RETURN:
            if op.mnemonic != Mnemonic.RET or op.op_count or sp:
                return None
            continue
        if flow == F.CALL:
            if op.op0_kind != OpKind.NEAR_BRANCH64 or sp > -32:
                return None
            calls.add(op.near_branch_target)
        elif flow in (F.UNCONDITIONAL_BRANCH, F.CONDITIONAL_BRANCH):
            if op.op0_kind != OpKind.NEAR_BRANCH64:
                return None
            target = op.near_branch_target
            if start <= target < start + len(code):
                todo.append((target, sp))
            elif sp == 0:
                calls.add(target)
            else:
                return None
            if flow == F.UNCONDITIONAL_BRANCH:
                continue
        elif flow != F.NEXT:
            return None
        elif op.mnemonic in (Mnemonic.PUSH, Mnemonic.POP) and op.op0_kind == OpKind.REGISTER and op.op0_register != Register.RSP:
            sp += op.stack_pointer_increment
        elif (op.mnemonic in (Mnemonic.ADD, Mnemonic.SUB) and op.op0_register == Register.RSP
              and op.op1_kind in (OpKind.IMMEDIATE8TO64, OpKind.IMMEDIATE32TO64)):
            sp += op.immediate(1) * (1 if op.mnemonic == Mnemonic.ADD else -1)
        else:
            # Explicitly restrict the instruction families as well as inspecting implicit operands.
            # System instructions and changes to the floating point environment are not local arithmetic.
            if not re.fullmatch(r"(?:mov\w*|lea|cmp\w*|u?comis[sd]|test|set\w+|cmov\w+|nop|"
                                r"v?(?:p?xor|p?and|p?or|add|sub|mul|div|max|min|sqrt|shuf|unpck|cvt)\w*|"
                                r"imul|idiv|not|neg|inc|dec|sar|shr|shl|sal|rol|ror|sbb|adc|cdq|cqo|bt|bsr|bsf)",
                                str(op).split()[0]):
                return None
            info = INFO.info(op)
            if any(r.access in WRITE and RegisterExt.full_register(r.register) == Register.RSP for r in info.used_registers()):
                return None
            for m in info.used_memory():
                if m.access not in WRITE:
                    continue
                size = MemorySizeExt.size(m.memory_size)
                if (m.base != Register.RSP or m.index != Register.NONE or not size
                        or not (0 <= m.displacement <= -sp-size or 8 <= sp + m.displacement <= 40-size)):
                    return None
        if not -0x100000 <= sp <= 0:
            return None
        todo.append((op.next_ip, sp))
    return calls


def proven(p, wanted):
    targets, lengths = defaultdict(set), defaultdict(set)
    for name, places in p.a.by_name.items():
        label = quoted(name)
        for r, size, kind, _ in places:
            if kind == "func" and size:
                lengths[r].add(size)
                if label in wanted:
                    targets[label].add(r)
    for r in p.folded:
        label = quoted(p.folded_name(r))
        if label in wanted:
            targets[label].add(r)
    safe, checked = set(), set()

    def private(r):
        if r in checked:
            return r in safe
        checked.add(r)
        if r in p.diverted or len(lengths[r]) != 1 or not p.names.get(r):
            return False
        if any("::ProcessEvent" in name or "::exec" in name or "::ProcessInternal" in name
               for name, _ in p.folded.get(r, (p.names[r],))):
            return False
        size, = lengths[r]
        deps = dependencies(p.a.read(image.BASE+r, size), r)
        if deps is None or not all(private(t) for t in sorted(deps)):
            return False
        safe.add(r)
        return True

    return [label for label, bodies in sorted(targets.items()) if all(private(r) for r in sorted(bodies))]


if __name__ == "__main__":
    image.PROGRAM = image.PROGRAM.with_name("ShooterGame.exe")
    engine_calls.use_client()
    calls = observed()
    labels = proven(Program(image.Ark()), calls)
    print(len(labels), "proven private of", len(calls), "observed client labels")
    (ROOT / "client-answers/private-calls.tsv").write_text("".join(label + "\n" for label in labels))

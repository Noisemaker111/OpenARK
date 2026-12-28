"""The engine functions a script can call that only read a field, set one, give a constant or do nothing, read from ARK's
machine code. Writes `blood-ark-bpvm/plain_natives.blood`, so none of these is written by hand.

    python stock-answers/plain_natives.py
"""
import collections
import pathlib
import re
import sys

import capstone
from capstone import x86

from ark_image import BASE, Layouts, PROGRAM, cached, read_symbols

HERE = pathlib.Path(__file__).resolve().parent
OUT = HERE.parent / "blood-ark-bpvm" / "plain_natives.blood"
FULL = {}
for wide, *rest in [
        n.split() for n in ("rax eax ax al", "rbx ebx bx bl", "rcx ecx cx cl", "rdx edx dx dl", "rsi esi si sil", "rdi edi di dil", "rsp", "rbp", *(f"r{k} r{k}d r{k}w r{k}b" for k in range(8, 16)))]:
    for name in (wide, *rest):
        FULL[name] = wide


class Code:
    def __init__(self):
        import struct
        raw = PROGRAM.read_bytes()
        pe = struct.unpack_from("<I", raw, 0x3C)[0]
        table = pe + 24 + struct.unpack_from("<H", raw, pe + 20)[0]
        self.raw, self.parts = raw, []
        for i in range(struct.unpack_from("<H", raw, pe + 6)[0]):
            size, rva, kept, at = struct.unpack_from("<4I", raw, table + 40 * i + 8)
            changes = struct.unpack_from("<I", raw, table + 40 * i + 36)[0] >> 31
            self.parts.append((rva, kept, at, changes))
        self.md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        self.md.detail = True

    def at(self, rva, size):
        rva0, _, at, changes = next((p for p in self.parts if p[0] <= rva < p[0] + p[1]), (0, 0, 0, 1))
        if changes:
            raise NotPlain
        return self.raw[at + rva - rva0:at + rva - rva0 + size]


class NotPlain(Exception):
    pass


def meaning(code, rva, size):
    """What a function without a jump or a call does: `(what it gives, what it writes)`, in terms of `this` and its arguments."""
    regs = {"rcx": ("ptr", 0, 0), "rdx": ("ptr", 1, 0), "r8": ("ptr", 2, 0), "r9": ("ptr", 3, 0), "rsp": ("stack", 0),
            "xmm1": ("ptr", 1, 0), "xmm2": ("ptr", 2, 0), "xmm3": ("ptr", 3, 0)}
    stack, writes = {}, []

    def address(m, insn):
        if m.index:
            raise NotPlain
        name = insn.reg_name(m.base) if m.base else None
        if name == "rip":
            return "image", insn.address + insn.size + m.disp
        base = regs.get(FULL.get(name))
        if base is None:
            raise NotPlain
        if base[0] == "stack":
            return "stack", base[1] + m.disp
        if base[0] == "ptr":
            return "field", base[1], base[2] + m.disp
        raise NotPlain

    def load(op, insn):
        if op.type == x86.X86_OP_IMM:
            return "const", op.imm
        if op.type == x86.X86_OP_REG:
            name = insn.reg_name(op.reg)
            return regs.get(FULL.get(name, name))
        where = address(op.mem, insn)
        if where[0] == "stack":
            return stack.get(where[1])
        if where[0] == "image":
            return "const", int.from_bytes(code.at(where[1] - BASE, op.size), "little")
        for at, size, value in writes:
            if at[1] == where[1] and at[2] < where[2] + op.size and where[2] < at[2] + size:
                raise NotPlain
        return "read", where[1], where[2], op.size, None

    def store(op, insn, value):
        if op.type == x86.X86_OP_REG:
            name = insn.reg_name(op.reg)
            regs[FULL.get(name, name)] = value
            return
        where = address(op.mem, insn)
        if where[0] == "stack":
            stack[where[1]] = value
        elif where[0] == "field":
            writes.append((where, op.size, value))
        else:
            raise NotPlain

    for insn in code.md.disasm(code.at(rva, size), BASE + rva):
        ops, name = insn.operands, insn.mnemonic
        if name == "ret":
            return regs, writes
        if name == "nop":
            continue
        if name in ("sub", "add") and insn.reg_name(ops[0].reg) == "rsp":
            regs["rsp"] = ("stack", regs["rsp"][1] + (ops[1].imm if name == "add" else -ops[1].imm))
        elif name in ("mov", "movzx", "movss", "movsd", "movaps", "movups", "movabs", "movdqa", "movdqu", "movd", "movq"):
            store(ops[0], insn, load(ops[1], insn))
        elif name in ("xor", "xorps", "xorpd", "pxor") and ops[0].type == ops[1].type == x86.X86_OP_REG and ops[0].reg == ops[1].reg:
            store(ops[0], insn, ("const", 0))
        elif name in ("shr", "and") and ops[1].type == x86.X86_OP_IMM:
            value = load(ops[0], insn)
            if value is None or value[0] != "read":
                raise NotPlain
            _, who, at, size_, bit = value
            if name == "shr":
                bit = (bit or 0) + ops[1].imm
            elif ops[1].imm == 1:
                bit = bit or 0
            else:
                raise NotPlain
            store(ops[0], insn, ("read", who, at, size_, bit) if name == "shr" else ("flag", who, at + bit // 8, bit % 8))
        elif name == "lea" and ops[1].mem.index == 0:
            where = address(ops[1].mem, insn)
            store(ops[0], insn, ("ptr", where[1], where[2]) if where[0] == "field" else ("stack", where[1]) if where[0] == "stack" else None)
        else:
            raise NotPlain
    raise NotPlain


KINDS = {"float": "Float", "double": "Double", "int": "Int", "unsigned int": "Int", "unsigned short": "Int", "short": "Int", "bool": "Bool", "unsigned char": "Byte", "FName": "Name", "FString": "Str",
         "FVector": "Vector", "FRotator": "Rotator", "FLinearColor": "None", "FTransform": "Transform"}


class Fields:
    def __init__(self):
        self.layouts = Layouts()

    def named(self, kind, at, size, bit=None):
        """The field of a class that fills those bytes, and what kind of value it is."""
        while True:
            _, fields, bases = self.layouts.of(kind)
            for name, (start, length, first, bits, decl) in fields.items():
                if bit is not None:
                    if bits == 1 and start * 8 + first == at * 8 + bit:
                        return name, "Bool"
                elif start == at and length == size and not bits:
                    return name, self.kind(decl[:decl.rindex(name)].strip(), size)
            base = next((b for where, b in bases if where == 0), None)
            if base is None:
                raise NotPlain
            kind = base

    def kind(self, decl, size):
        if decl in KINDS:
            return KINDS[decl]
        if decl.startswith("TEnumAsByte<"):
            return "Byte"
        if decl.startswith("TSubclassOf<") or decl == "UClass *":
            return "Class"
        if decl.startswith("TArray<"):
            return "Array"
        if decl.startswith("TWeakObjectPtr<"):
            raise NotPlain
        if decl.endswith("*") or decl.startswith("TSubobjectPtr<"):
            return "Object"
        return "Byte" if size == 1 else "None"

    def parents(self, kind):
        out = []
        while kind:
            out.append(kind)
            kind = next((b for where, b in self.layouts.of(kind)[2] if where == 0), None) if self.layouts.known(kind) else None
        return out


SIZES = {"int": 4, "float": 4, "bool": 1}


def one(code, fields, owner, mangled, rva, size):
    """The row of one function, or `NotPlain`."""
    sig = re.match(r"\?\w+@\w+@@([A-Z])([A-Z]*?)([A-Z_].*)$", mangled)
    fixed = mangled.split("@@", 1)[1][0] in "SCK"
    regs, writes = meaning(code, rva, size)
    gives = re.match(r"\?\w+@\w+@@(?:[A-DI-LQ-TE-HM-PU-X]E?[A-D]?)", mangled)
    rest = mangled[gives.end():]
    rest = rest[1:] if rest[:1] in "AE" and not fixed else rest
    void, by_pointer = rest.startswith("X"), rest.startswith("?A") and not re.match(r"\?AW4", rest)
    who = 0
    if by_pointer:
        given = [w for w in writes if w[0][1] == 1]
        if len(given) != len(writes) or not given or fixed:
            raise NotPlain
        given.sort(key=lambda w: w[0][2])
        at = 0
        start = None
        for (_, _, to), size_, value in given:
            if to != at or not value or value[0] != "read" or value[1] != 0 or value[4] is not None:
                raise NotPlain
            start = value[2] if start is None else start
            if value[2] != start + to:
                raise NotPlain
            at += size_
        return ("Reads", *fields.named(owner, start, at))
    if void:
        if not writes:
            return "Nothing", "", "None"
        if len(writes) != 1 or fixed:
            raise NotPlain
        (_, whom, at), size_, value = writes[0]
        if whom != 0 or value is None:
            raise NotPlain
        name, kind = fields.named(owner, at, size_)
        if value[0] == "ptr" and value[1] == 1 and value[2] == 0:
            return "Sets", name, kind
        if value[0] == "const" and kind in ("Bool", "Int", "Byte"):
            return "Puts", name, constant(kind, value[1])
        if value[0] == "const" and value[1] == 0 and kind == "Object":
            return "Puts", name, ".Object(.None)"
        raise NotPlain
    if writes:
        raise NotPlain
    single = rest[0] in "MNO"
    value = regs.get("xmm0" if single else "rax")
    if value is None:
        raise NotPlain
    if value[0] == "const":
        kind = {"M": "Float", "N": "Double", "H": "Int", "I": "Int", "E": "Byte"}.get(rest[0]) or ("Bool" if rest.startswith("_N") else "Object" if rest.startswith("PE") else None)
        if kind is None or kind == "Object" and value[1]:
            raise NotPlain
        return "Gives", "", constant(kind, value[1])
    if value[0] == "flag" and value[1] == 0 and not fixed:
        return ("Reads", *fields.named(owner, value[2], 1, value[3]))
    if value[0] == "read" and value[1] == 0 and value[4] is None and not fixed:
        return ("Reads", *fields.named(owner, value[2], value[3]))
    raise NotPlain


def constant(kind, bits):
    import struct
    if kind == "Bool":
        return f".Bool({'true' if bits & 0xFF else 'false'})"
    if kind == "Float":
        return f".Float({struct.unpack('<f', struct.pack('<I', bits & 0xFFFFFFFF))[0]!r}f32)"
    if kind == "Double":
        return f".Double({struct.unpack('<d', struct.pack('<Q', bits & (1 << 64) - 1))[0]!r})"
    if kind == "Byte":
        return f".Byte({bits & 0xFF}u8)"
    if kind == "Object":
        return ".Object(.None)"
    return f".Int({(bits & 0xFFFFFFFF ^ 0x80000000) - 0x80000000}i32)"


def main():
    symbols = cached("symbols", read_symbols)
    code, fields = Code(), Fields()
    calls, bodies = set(), collections.defaultdict(list)
    for rva, size, kind, name, mangled in symbols:
        if m := re.match(r"\?exec(\w+)@([AU]\w+)@@", mangled or ""):
            calls.add((m[1], m[2]))
        elif (m := re.match(r"\?(\w+)@([AU]\w+)@@", mangled or "")) and size:
            bodies[m[1]].append((m[2], mangled, rva, size))
    rows, other = collections.defaultdict(dict), collections.Counter()
    for name, owner in sorted(calls):
        own = bodies.get(name + "_Implementation") if any(b[0] == owner for b in bodies.get(name + "_Implementation", ())) else bodies.get(name, ())
        for kind, mangled, rva, size in own:
            changes = mangled.split("@@", 1)[1][0] in "EFMNUV"
            if kind != owner and not (changes and owner in fields.parents(kind)):
                continue
            try:
                row = one(code, fields, kind, mangled, rva, size)
            except NotPlain:
                row = None
            before = rows[name].get(kind, row)
            rows[name][kind] = row if before == row else None
    for name in list(rows):
        if not any(rows[name].values()):
            del rows[name]
    return rows


NOTHING = {"Float": ".Float(0.0f32)", "Double": ".Double(0.0)", "Int": ".Int(0i32)", "Bool": ".Bool(false)", "Byte": ".Byte(0u8)", "Name": '.Name("None")',
           "Str": '.Str("")', "Vector": ".Vector(Vec3.zero())", "Rotator": ".Rotator(Rotator.zero())", "Class": ".Class(.None)", "Array": ".Array([])",
           "Object": ".Object(.None)", "None": ".None", "Transform": ".None"}


def program(rows, fields, kinds):
    """The Blood text: each function asks for the nearest class that has a body of its own, as ARK's virtual call does."""
    def answer(row, target):
        if row is None:
            return ".None"
        does, name, value = row
        if does == "Nothing":
            return ".Some(.None)"
        if does == "Gives":
            return f".Some(.Some({value}))"
        if does == "Reads":
            return f'host.plain_read({target}, "{name}", {NOTHING[value]})'
        if does == "Puts":
            return f'host.plain_set({target}, "{name}", {value})'
        return f'host.plain_set({target}, "{name}", arg_at(args, 0))'

    same = collections.defaultdict(list)
    for name, by in sorted(rows.items()):
        order = sorted(by, key=lambda k: (-len(fields.parents(k)), k))
        # A body of its own only matters where a class above it has a plain one.
        order = [k for k in order if by[k] or any(by.get(up) for up in fields.parents(k)[1:])]
        body = "\n".join(f'            if host.is_a(id, "{k[1:]}") {{ return {answer(by[k], "id")} }}' for k in order)
        same[body].append(name.lower())
    arms = "\n".join(f"        {' | '.join(chr(34) + n + chr(34) for n in names)} => {{\n{body}\n            .None\n        }}" for body, names in same.items())
    known = " | ".join(f'"{n.lower()}"' for n in sorted(rows))
    up = collections.defaultdict(list)
    for kind in kinds:
        chain = fields.parents(kind)
        if len(chain) > 1 and "UObjectBase" in chain and kind != "UObject":
            up[chain[1][1:].lower()].append(kind[1:].lower())
    parents = "\n".join(f"        {' | '.join(chr(34) + n + chr(34) for n in sorted(set(names)))} => .Some(\"{parent}\")" for parent, names in sorted(up.items()))
    return f'''/// Made by `stock-answers/plain_natives.py` from ARK's machine code: the engine functions a script can call that only read a
/// field, set one, give a constant or do nothing, and which engine class each engine class comes from.
namespace blood_ark_bpvm

/// @derived ShooterGameServer.exe exec* and the bodies they call, read instruction by instruction
priv fn call_plain_native(mut host: ArkNativeHost, id: ObjectId, lower: str, args: Vec<Value>) -> Option<Option<Value>> {{
    match lower {{
{arms}
        _ => .None
    }}
}}

/// Whether some class has a plain function of that name: which one answers then depends on whose it is.
fn is_plain_native(lower: str) -> bool {{
    match lower {{
        {known} => true
        _ => false
    }}
}}

/// The engine class an engine class comes from.
/// @derived ShooterGameServer.pdb the base of every class made from UObject
pub fn native_super_class(lower_cls: str) -> Option<str> {{
    match lower_cls {{
{parents}
        _ => .None
    }}
}}
'''


if __name__ == "__main__":
    rows, fields = main(), Fields()
    kinds = sorted({m[1] for *_, mangled in cached("symbols", read_symbols) if (m := re.match(r"\?\?_7([AU]\w+)@@6B", mangled or "")) and fields.layouts.known(m[1])})
    OUT.write_text(program(rows, fields, kinds))
    count = collections.Counter(r[0] for n in rows.values() for r in n.values() if r)
    print(len(rows), "functions", dict(count), len(kinds), "classes")

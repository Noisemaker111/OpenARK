"""What a function of ARK's program does, read from its machine code: every branch, as expressions over named fields.

`Reader(program).meaning(name)` runs the code on symbols instead of numbers. A register or a field holds an expression
(`Node`), a conditional jump runs both ways and joins them with `ite`. What comes out is what the function gives and what it
leaves in each field it writes. Anything not understood ends in `NotPlain`: nothing is ever guessed.
"""
import re
import struct
from collections import namedtuple

from capstone import x86

from ark_image import BASE, Unanswered
from native_program import signature
from script_questions import quoted

SIZES = {"char": 1, "signed char": 1, "unsigned char": 1, "short": 2, "unsigned short": 2, "wchar_t": 2, "int": 4, "unsigned int": 4,
         "long": 4, "unsigned long": 4, "__int64": 8, "unsigned __int64": 8, "float": 4, "double": 8, "bool": 1}
NUMBERS = {"char": "i8", "signed char": "i8", "unsigned char": "u8", "short": "i16", "unsigned short": "u16", "wchar_t": "u16", "int": "i32",
           "unsigned int": "u32", "long": "i32", "unsigned long": "u32", "__int64": "i64", "unsigned __int64": "u64", "float": "f32",
           "double": "f64", "bool": "bool"}
Leaf = namedtuple("Leaf", "at width kind paths to")


class NotPlain(Exception):
    pass


# ---- expressions -------------------------------------------------------------------------------------------------------------

class Node:
    __slots__ = ("op", "w", "a", "n")
    made = {}

    def __repr__(self):
        return f"{self.op}:{self.w}{self.a}"


def node(op, w, *a):
    key = (op, w, *((id(x) if isinstance(x, Node) else x) for x in a))
    found = Node.made.get(key)
    if found is None:
        found = Node()
        found.op, found.w, found.a, found.n = op, w, a, len(Node.made)
        Node.made[key] = found
    return found


def const(v, w):
    return node("const", w, v & ((1 << w) - 1))


ZERO, ONE = const(0, 1), const(1, 1)


def is_const(n, v=None):
    return n.op == "const" and (v is None or n.a[0] == v & ((1 << n.w) - 1))


def cat(*parts):
    """Low bits first."""
    # Kept with the nodes, since it is made of them: a choice of choices would be put together again at every level.
    key = ("cat of", *(id(p) for p in parts))
    if key not in Node.made:
        Node.made[key] = joined(parts)
    return Node.made[key]


def joined(parts):
    out = []
    for p in parts:
        for q in p.a if p.op == "cat" else (p,):
            if not q.w:
                continue
            last = out[-1] if out else None
            if last is not None and last.op == q.op == "const":
                out[-1] = const(last.a[0] | q.a[0] << last.w, last.w + q.w)
            elif last is not None and last.op == q.op == "unk":
                out[-1] = node("unk", last.w + q.w)
            elif last is not None and last.op == q.op == "ext" and last.a[0] is q.a[0] and last.a[1] + last.w == q.a[1]:
                out[-1] = ext(q.a[0], last.a[1], last.w + q.w)
            else:
                out.append(q)
    return out[0] if len(out) == 1 else node("cat", sum(p.w for p in out), *out)


def ext(n, lo, w):
    if lo == 0 and w == n.w:
        return n
    assert lo + w <= n.w, (n, lo, w)
    if n.op == "const":
        return const(n.a[0] >> lo, w)
    if n.op == "unk":
        return node("unk", w)
    if n.op == "cat":
        out, at = [], 0
        for p in n.a:
            a, b = max(lo, at), min(lo + w, at + p.w)
            if a < b:
                out.append(ext(p, a - at, b - a))
            at += p.w
        return cat(*out)
    if n.op == "ext":
        return ext(n.a[0], n.a[1] + lo, w)
    if n.op == "sext":
        inner = n.a[0]
        if lo + w <= inner.w:
            return ext(inner, lo, w)
        if lo < inner.w:
            return sext(ext(inner, lo, inner.w - lo), w)
        return sext(ext(inner, inner.w - 1, 1), w)
    if n.op == "ite":
        return ite(n.a[0], ext(n.a[1], lo, w), ext(n.a[2], lo, w))
    if lo == 0 and n.op in ("add", "sub", "mul"):
        return ARITH[n.op](ext(n.a[0], 0, w), ext(n.a[1], 0, w))
    return node("ext", w, n, lo)


def zext(n, w):
    return cat(n, const(0, w - n.w)) if w > n.w else n


def sext(n, w):
    if w == n.w:
        return n
    if n.op == "const":
        v = n.a[0]
        return const(v - (1 << n.w) if v >> (n.w - 1) else v, w)
    if n.op == "sext":
        return sext(n.a[0], w)
    if n.op == "cat" and is_const(n.a[-1]) and not n.a[-1].a[0] >> (n.a[-1].w - 1):
        return zext(n, w)
    return node("sext", w, n)


def ite(c, a, b):
    if a is b or is_const(c, 1):
        return a
    if is_const(c, 0):
        return b
    if c.op == "not":
        return ite(c.a[0], b, a)
    if a.op == "unk" or b.op == "unk":
        # What one side leaves undefined nobody may read.
        return node("unk", a.w)
    if a.op == "ite" and a.a[0] is c:
        a = a.a[1]
    if b.op == "ite" and b.a[0] is c:
        b = b.a[2]
    if a.w == 1:
        if is_const(a, 1):
            return either(c, b)
        if is_const(a, 0):
            return both(no(c), b)
        if is_const(b, 0):
            return both(c, a)
        if is_const(b, 1):
            return either(no(c), a)
    if "cat" in (a.op, b.op) and not (a.op == "ptr" or b.op == "ptr"):
        cuts = sorted(edges(a) | edges(b))
        return cat(*(ite(c, ext(a, lo, hi - lo), ext(b, lo, hi - lo)) for lo, hi in zip(cuts, cuts[1:])))
    return a if a is b else node("ite", a.w, c, a, b)


def edges(n):
    out, at = {0, n.w}, 0
    if n.op == "cat":
        for p in n.a:
            at += p.w
            out.add(at)
    if n.op == "const":
        for i in range(1, n.w):
            if (n.a[0] >> i ^ n.a[0] >> i - 1) & 1:
                out.add(i)
    return out


def no(c):
    if c.op == "const":
        return const(~c.a[0], 1)
    if c.op == "not":
        return c.a[0]
    if c.op in ("both", "either") and "not" in (c.a[0].op, c.a[1].op):
        return (either if c.op == "both" else both)(no(c.a[0]), no(c.a[1]))
    return node("not", 1, c)


def both(a, b):
    if is_const(a, 0) or is_const(b, 0) or a is no(b):
        return ZERO
    if is_const(a, 1) or a is b:
        return b
    if is_const(b, 1):
        return a
    return node("both", 1, a, b)


def either(a, b):
    if is_const(a, 1) or is_const(b, 1) or a is no(b):
        return ONE
    if is_const(a, 0) or a is b:
        return b
    if is_const(b, 0):
        return a
    return node("either", 1, a, b)


def bitwise(op, a, b):
    cuts = sorted(edges(a) | edges(b))
    if len(cuts) > 2:
        return cat(*(bitwise(op, ext(a, lo, hi - lo), ext(b, lo, hi - lo)) for lo, hi in zip(cuts, cuts[1:])))
    w = a.w
    if a.op == b.op == "const":
        x, y = a.a[0], b.a[0]
        return const({"and": x & y, "or": x | y, "xor": x ^ y}[op], w)
    if b.op == "const":
        a, b = b, a
    if a.op == "const":
        ones = a.a[0] != 0
        if op == "and":
            return b if ones else a
        if op == "or":
            return a if ones else b
        if not ones:
            return b
        if w == 1:
            return no(b)
    if "unk" in (a.op, b.op):
        return node("unk", w)
    if w == 1 and op != "xor":
        return (both if op == "and" else either)(a, b)
    if a is b:
        return const(0, w) if op == "xor" else a
    if op == "xor":
        for x, y in ((a, b), (b, a)):
            if x.op == "xor" and y in x.a:
                return x.a[1] if x.a[0] is y else x.a[0]
    if a.n > b.n:
        a, b = b, a
    return node(op, w, a, b)


def add(a, b):
    if a.op == b.op == "const":
        return const(a.a[0] + b.a[0], a.w)
    if a.op == "const":
        a, b = b, a
    if is_const(b, 0):
        return a
    if b.op == "const":
        if a.op == "ptr":
            off = b.a[0]
            return node("ptr", 64, a.a[0], a.a[1] + (off - (1 << 64) if off >> 63 else off))
        if a.op == "add" and a.a[1].op == "const":
            return add(a.a[0], const(a.a[1].a[0] + b.a[0], a.w))
        if a.op == "ite" and a.w == 64 and "ptr" in (a.a[1].op, a.a[2].op):
            return ite(a.a[0], add(a.a[1], b), add(a.a[2], b))
    if "unk" in (a.op, b.op):
        return node("unk", a.w)
    return node("add", a.w, a, b)


def sub(a, b):
    if b.op == "const":
        return add(a, const(-b.a[0], a.w))
    if a is b and a.op != "unk":
        return const(0, a.w)
    if a.op == b.op == "ptr" and a.a[0] == b.a[0]:
        return const(a.a[1] - b.a[1], 64)
    if "unk" in (a.op, b.op):
        return node("unk", a.w)
    return node("sub", a.w, a, b)


def mul(a, b):
    if a.op == "const":
        a, b = b, a
    if b.op == "const":
        v = b.a[0]
        if a.op == "const":
            return const(a.a[0] * v, a.w)
        if v == 0:
            return b
        if v & (v - 1) == 0:
            return shift_left(a, v.bit_length() - 1)
    if "unk" in (a.op, b.op):
        return node("unk", a.w)
    return node("mul", a.w, a, b)


ARITH = {"add": add, "sub": sub, "mul": mul}


def shift_left(a, k):
    return cat(const(0, k), ext(a, 0, a.w - k)) if k else a


def same(a, b):
    """a == b"""
    if a is b and a.op != "unk":
        return ONE
    if a.op == b.op == "const":
        return const(a.a[0] == b.a[0], 1)
    if a.op == "const":
        a, b = b, a
    if a.op == "ptr" or b.op == "ptr":
        if is_const(b, 0):
            return ZERO
        if a.op == b.op and a.a[0] == b.a[0]:
            return const(a.a[1] == b.a[1], 1)
    if a.op == "ite" and b.op == "const" and (a.a[1].op in ("const", "ptr") or a.a[2].op in ("const", "ptr")):
        return ite(a.a[0], same(a.a[1], b), same(a.a[2], b))
    if a.w == 1:
        if b.op == "const":
            return a if b.a[0] else no(a)
        return no(bitwise("xor", a, b))
    if a.op == "sext" and b.op == "const" and a.a[0].w == 1:
        return no(a.a[0]) if not b.a[0] else a.a[0] if is_const(b, -1) else ZERO
    if a.op == "cat" or b.op == "cat":
        cuts = {0, a.w}
        for x in (a, b):
            if x.op == "cat":
                cuts |= edges(x)
        cuts, out = sorted(cuts), ONE
        for lo, hi in zip(cuts, cuts[1:]):
            out = both(out, same(ext(a, lo, hi - lo), ext(b, lo, hi - lo)))
        return out
    if "unk" in (a.op, b.op):
        return node("unk", 1)
    return node("eq", 1, a, b)


def less(kind, a, b):
    """ult, slt: a < b"""
    if a.op == b.op == "const":
        x, y = a.a[0], b.a[0]
        if kind == "slt":
            x, y = (v - (1 << a.w) if v >> (a.w - 1) else v for v in (x, y))
        return const(x < y, 1)
    if a is b and a.op != "unk":
        return ZERO
    if kind == "ult" and is_const(b, 0):
        return ZERO
    if kind == "ult" and is_const(b, 1):
        return same(a, const(0, a.w))
    if kind == "ult" and is_const(a, 0):
        return no(same(b, a))
    if kind == "slt" and is_const(b, 0):
        return ext(a, a.w - 1, 1)
    if "unk" in (a.op, b.op):
        return node("unk", 1)
    return node(kind, 1, a, b)


def number(n):
    return struct.unpack("<f" if n.w == 32 else "<d", n.a[0].to_bytes(n.w // 8, "little"))[0]


def nan(n):
    return const(number(n) != number(n), 1) if n.op == "const" else node("nan", 1, n)


def fcmp(kind, a, b):
    if a.op == b.op == "const":
        x, y = number(a), number(b)
        return const({"feq": x == y, "flt": x < y, "fle": x <= y}[kind], 1)
    if "unk" in (a.op, b.op):
        return node("unk", 1)
    return node(kind, 1, a, b)


def f(op, *a):
    if any(x.op == "unk" for x in a):
        return node("unk", a[0].w)
    return node(op, a[0].w, *a)


# ---- the places a type is made of --------------------------------------------------------------------------------------------

class Places:
    """The named numbers a type is made of: where each lies, how wide it is and what kind of value it holds."""

    def __init__(self, layouts):
        self.layouts, self.made, self.faces = layouts, {}, {}

    def size(self, t):
        if t.endswith(("*", "&")):
            return 8
        if t.startswith("enum "):
            sizes = {n for kind, n, *_ in self.layouts._read(t[5:]) if kind == "enum" and n}
            if len(sizes) != 1:
                raise NotPlain("enum of unknown width")
            return sizes.pop()
        if t.startswith("TArray<") and "TSizedDefaultAllocator<32>" in t:
            return 16
        if t.startswith("TEnumAsByte<"):
            return 1
        try:
            return SIZES.get(t) or self.layouts.size(t)
        except Unanswered:
            raise NotPlain("no layout: " + t) from None

    def of(self, t):
        if t not in self.made:
            self.made[t] = None
            parts = list(self.parts(t, 0, "", 0))
            # The other faces of a union say again what its first one holds.
            self.faces[t] = [p._replace(kind=p.kind[5:]) for p in parts if p.kind.startswith("face:")]
            self.made[t] = self.merge([p for p in parts if not p.kind.startswith("face:")])
        if self.made[t] is None:
            raise NotPlain("a type inside itself: " + t)
        return self.made[t]

    def merge(self, parts):
        parts.sort(key=lambda p: (p.at, p.width))
        out = []
        for p in parts:
            if out and p.at < out[-1].at + out[-1].width:
                last = out[-1]
                if (p.at, p.width) == (last.at, last.width) and p.kind == last.kind:
                    out[-1] = last._replace(paths=last.paths + p.paths)
                else:
                    out[-1] = last._replace(kind="clash", width=max(last.width, p.at + p.width - last.at))
            else:
                out.append(p)
        return out

    def parts(self, t, at, path, depth):
        t = re.sub(r"\bconst ", "", t).strip()
        if array := re.fullmatch(r"(.+?) [a-zA-Z_0-9]+((?:\[\d+\])+)", t):
            each, count = array[1], 1
            for n in re.findall(r"\d+", array[2]):
                count *= int(n)
            # A frame writes a table of rows as one list.
            if count > 64:
                yield Leaf(at, 8 * self.size(each) * count, "clash", (path,), "")
                return
            for i in range(count):
                yield from self.parts(each, at + 8 * self.size(each) * i, f"{path}.{i}", depth + 1)
            return
        if t.endswith("*"):
            yield Leaf(at, 64, "obj", (path,), t[:-1].strip())
        elif t.endswith("&"):
            yield Leaf(at, 64, "obj", (path,), "")
        elif t in NUMBERS:
            yield Leaf(at, 8 * SIZES[t], NUMBERS[t], (path,), "")
        elif t == "FName":
            yield Leaf(at, 64, "name", (path,), "")
        elif t.startswith("TEnumAsByte<"):
            yield Leaf(at, 8, "u8", (path,), "")
        elif t.startswith("enum "):
            n = self.size(t)
            yield Leaf(at, 8 * n, {1: "u8", 2: "u16", 4: "u32", 8: "u64"}[n], (path,), "")
        elif t == "FString" or t.startswith("TArray<") and self.size(t) == 16:
            yield Leaf(at, 64, "data", (path + "#data",), "")
            yield Leaf(at + 64, 32, "i32", (path + "#num",), "")
            yield Leaf(at + 96, 32, "i32", (path + "#max",), "")
        else:
            try:
                size, fields, _ = self.layouts.of(t)
            except Unanswered:
                if self.layouts.enum(t):
                    yield from self.parts("enum " + t, at, path, depth)
                else:
                    yield Leaf(at, 0, "clash", (path,), "")
                return
            if depth > 12:
                raise NotPlain("too deep: " + t)
            taken = []
            for name, (off, n, bit, bits, decl) in fields.items():
                where = f"{path}.{name}"
                lo = 8 * off + bit
                hi = lo + (bits or 8 * n)
                again = any(lo < b and a < hi for a, b in taken)
                taken.append((lo, hi))
                if bits:
                    found = [Leaf(at + lo, bits, "bool" if bits == 1 else f"bits{bits}", (where,), "")]
                else:
                    try:
                        found = list(self.parts(decl.removesuffix(name).strip(), at + lo, where, depth + 1))
                    except NotPlain:
                        found = [Leaf(at + lo, 8 * n, "clash", (where,), "")]
                for x in found:
                    yield x._replace(kind="face:" + x.kind) if again and not x.kind.startswith("face:") else x


# ---- running the code --------------------------------------------------------------------------------------------------------

FULL = {}
for wide, *rest in [n.split() for n in (
        "rax eax ax al ah", "rbx ebx bx bl bh", "rcx ecx cx cl ch", "rdx edx dx dl dh", "rsi esi si sil", "rdi edi di dil", "rsp esp sp spl",
        "rbp ebp bp bpl", *(f"r{k} r{k}d r{k}w r{k}b" for k in range(8, 16)))]:
    for name_, w_, lo_ in zip((wide, *rest), (64, 32, 16, 8, 8), (0, 0, 0, 0, 8)):
        FULL[name_] = (wide, lo_, w_)
for k in range(16):
    FULL[f"xmm{k}"] = (f"xmm{k}", 0, 128)
CONDITIONS = {"e": "e", "z": "e", "ne": "!e", "nz": "!e", "b": "b", "c": "b", "nae": "b", "ae": "!b", "nb": "!b", "nc": "!b", "be": "be", "na": "be",
              "a": "!be", "nbe": "!be", "l": "l", "nge": "l", "ge": "!l", "nl": "!l", "le": "le", "ng": "le", "g": "!le", "nle": "!le", "s": "s",
              "ns": "!s", "p": "p", "np": "!p"}
Meaning = namedtuple("Meaning", "sig kind building gives result writes reads calls kinds name")


class State:
    __slots__ = ("regs", "mem", "stack", "flags", "calls")

    def copy(self):
        s = State()
        s.regs, s.mem, s.stack, s.flags, s.calls = dict(self.regs), dict(self.mem), dict(self.stack), self.flags, self.calls
        return s


class Reader:
    def __init__(self, program):
        self.p, self.a = program, program.a
        self.places = Places(program.a.layouts)
        self.sections = self.constant_parts()
        self.bodies = {}
        self.sizes = {r: n for places in program.funcs.values() for r, n, _ in places}

    def constant_parts(self):
        """The parts of the image nothing can write: constants lie there."""
        return [(BASE + rva, BASE + rva + size) for name, rva, size, *_ in self.a.sections if name in (".rdata", "_RDATA")]

    def meaning(self, name):
        name, _, variant = name.partition("#")
        rva, size, sig = self.p.body(name, int(variant) if variant else None)
        kind = sig.owner or name.rsplit("::", 1)[0]
        if sig.member and not self.a.layouts.known(kind):
            kind = kind.replace("___ptr64", "").replace("_*", " *").replace("_>", " >")
        self.kinds, self.reads, self.steps, self.inside = {}, {}, 0, []
        s = State()
        s.regs = {full: node("unk", w) for full, _, w in FULL.values() if w in (64, 128)}
        s.regs["rsp"] = node("ptr", 64, "stack", 0)
        s.mem, s.stack, s.flags, s.calls = {}, {}, None, ()
        given = []
        if sig.member:
            self.kinds["this"] = kind
            given.append(node("ptr", 64, "this", 0))
        result = sig.result
        stored = self.stored(sig)
        if stored:
            self.kinds["result"] = result
            given.append(node("ptr", 64, "result", 0))
        for i, t in enumerate(sig.params):
            base = f"arg{i}"
            if t.endswith("*"):
                self.kinds[base + "*"] = t[:-1].strip()
                given.append(self.leaf(base, Leaf(0, 64, "obj", ("",), t[:-1].strip())))
            elif t.endswith("&"):
                self.kinds[base] = t[:-1].strip()
                given.append(node("ptr", 64, base, 0))
            else:
                self.kinds[base] = t
                n = self.places.size(t)
                if n in (1, 2, 4, 8):
                    given.append(self.load(s, base, 0, n))
                else:
                    given.append(node("ptr", 64, base, 0))
        for i, v in enumerate(given):
            slot = v if v.w == 64 else cat(v, node("unk", 64 - v.w))
            if i < 4:
                t = sig.params[i - (len(given) - len(sig.params))] if i >= len(given) - len(sig.params) else ""
                if t in ("float", "double"):
                    s.regs[f"xmm{i}"] = cat(v, node("unk", 128 - v.w))
                else:
                    s.regs[("rcx", "rdx", "r8", "r9")[i]] = slot
            else:
                self.push(s, 8 + 8 * i, slot)
        s = self.whole(rva, s)
        if s is None:
            raise NotPlain("always stops the program")
        gives = None
        if stored:
            if not (s.regs["rax"].op == "ptr" and s.regs["rax"].a == ("result", 0)):
                raise NotPlain("the result is not where it was asked for")
        elif result != "void":
            n = self.places.size(result)
            gives = ext(s.regs["xmm0" if result in ("float", "double") else "rax"], 0, 8 * n)
        writes = {}
        for (base, leaf), v in s.mem.items():
            if v is not self.initial(base, leaf):
                if "." in base or base.endswith("*") and self.is_object(self.kinds[base]):
                    raise NotPlain("writes into another object")
                writes[base, leaf] = v
        method = name.rsplit("::", 1)[-1]
        building = sig.member and (sig.constructor or method == kind.rsplit("::", 1)[-1])
        return Meaning(sig, kind, building, gives, result if stored else None, writes, dict(self.reads), s.calls, dict(self.kinds), name + (variant and "#" + variant))

    def is_object(self, kind):
        return kind in self.a.class_flags or kind in self.a.class_pointers

    def stored(self, sig):
        t = sig.result
        if t == "void" or t.endswith(("*", "&")) or t.startswith("enum ") or t in SIZES:
            return False
        return sig.member or self.places.size(t) not in (1, 2, 4, 8) or f"{t}::{t}" in self.a.by_name

    # -- blocks

    def whole(self, rva, s):
        """All of one function, called or gone on in."""
        if rva not in self.bodies:
            self.bodies[rva] = self.control(rva, self.sizes[rva])
        fn = self.bodies[rva]
        again = rva in self.inside or len(self.inside) > 12
        self.inside.append(rva)
        if isinstance(fn, str):
            raise NotPlain(fn)
        if again:
            raise NotPlain("calls itself")
        s = self.run(fn, BASE + rva, s, None)
        self.inside.pop()
        return s

    def call(self, to, s):
        """Another function of the program, run here with what it is given. `None` where the program ends."""
        rva = to - BASE
        if rva not in self.p.names:
            raise NotPlain("calls " + self.a.name_of(to))
        name = self.p.names[rva][0]
        if name == "FDebug::AssertFailed":
            return None
        if name == "__security_check_cookie":
            s.calls += ((">__security_check_cookie(@symbol __security_cookie;)", ()),)
            return s
        if name in ("__chkstk", "_alloca_probe"):
            n = self.reg(s, "eax")
            if n.op != "const":
                raise NotPlain("a stack of any size")
            s.calls += ((f">__chkstk({n.a[0]})", ()),)
            return s
        if rva not in self.sizes or rva in self.p.diverted:
            raise NotPlain("calls " + name)
        try:
            name, symbol = self.callee(rva, s)
            sig = self.p.prototype(rva, name, symbol)
        except Unanswered as e:
            raise NotPlain(str(e)) from None
        s.calls += ((">" + quoted(name), self.handed(sig, s)),)
        return self.whole(rva, s)

    def callee(self, r, s):
        """Several names may share one body: the one that fits what it is called on, as the asker decides it."""
        if r not in self.p.folded:
            return self.p.names[r]
        spelled = {(n.replace(" __ptr64", ""), m) for n, m in self.p.folded[r] if m}
        if len(spelled) == 1:
            one, m = next(iter(spelled))
            if all(n.replace(" __ptr64", "") == one for n, _ in self.p.folded[r]):
                return one, m
        this, kinds = self.reg(s, "rcx"), set()
        if this.op == "ptr" and this.a[0] != "stack":
            kinds = self.p.receivers(self.kinds[this.a[0]], this.a[1])
        choices = [(n, m) for n, m in self.p.folded[r] if m and n.rpartition("::")[0] in kinds]
        if len(choices) == 1 and signature(self.p.signatures.get(choices[0][1], "")).member:
            return choices[0]
        raise NotPlain("a body of several names: " + self.p.names[r][0])

    def handed(self, sig, s):
        """The arguments of a call as `(type, value)`."""
        kinds = ["this *"] if sig.member else []
        if self.stored(sig):
            kinds.append("result *")
        kinds.extend(sig.params)
        out = []
        for i, t in enumerate(kinds):
            if i < 4:
                v = s.regs[f"xmm{i}"] if t in ("float", "double") else s.regs[("rcx", "rdx", "r8", "r9")[i]]
            else:
                v = self.load(s, "stack", s.regs["rsp"].a[1] + 8 + 8 * i, 8)
            n = self.places.size(t)
            if n not in (1, 2, 4, 8):
                t, n = t + " &", 8
            out.append((t, ext(v, 0, 8 * n)))
        return tuple(out)

    def control(self, rva, size):
        try:
            return self.ways(BASE + rva, size)
        except NotPlain as e:
            return str(e)

    def along(self, code, start, at):
        """The instructions from there on, a few at a time: the decoder works through all it is given before it answers."""
        while some := list(self.p.md.disasm(code[at - start:at - start + 240], at)):
            yield from some
            at = some[-1].address + some[-1].size

    def ways(self, start, size):
        blocks, todo, tables = {}, [start], {}
        code = self.a.read(start, size)
        while todo:
            at = todo.pop()
            if at in blocks:
                continue
            here, here_at = [], at
            for insn in self.along(code, start, at):
                here.append(insn)
                name = insn.mnemonic
                if name == "ret" or name == "int3":
                    blocks[here_at] = (here, ())
                    break
                if name.startswith("j"):
                    if insn.operands[0].type != x86.X86_OP_IMM:
                        tables[here_at] = self.table(here, here_at, blocks)
                        blocks[here_at] = (here, tuple(dict.fromkeys(tables[here_at][2])))
                        break
                    to = insn.operands[0].imm
                    if not start <= to < start + size:
                        blocks[to] = ((), ())
                    blocks[here_at] = (here, (to,) if name == "jmp" else (to, insn.address + insn.size))
                    break
            else:
                raise NotPlain("runs off its end")
            todo.extend(blocks[here_at][1])
        # Who comes after whom, and where two ways meet again.
        order, seen = [], {}

        def visit(b):
            seen[b] = 1
            for t in blocks[b][1]:
                if seen.get(t) == 1:
                    raise NotPlain("loops")
                if t not in seen:
                    visit(t)
            seen[b] = 2
            order.append(b)
        visit(start)
        after = {}
        for b in order:
            sets = [after[t] for t in blocks[b][1]]
            after[b] = {b} | (set.intersection(*sets) if sets else set())
        rank = {b: i for i, b in enumerate(order)}
        return blocks, {b: max(after[b] - {b}, key=rank.get, default=None) for b in order}, tables

    def table(self, here, at, blocks):
        """A `switch`: the register that picks, the instructions that only look the place up, and where each number from 0 leads."""
        lost = NotPlain("a jump through a table")
        jump, looks, place, bytes_at = here[-1], set(), None, None
        if jump.operands[0].type != x86.X86_OP_REG:
            raise lost
        want = FULL[jump.reg_name(jump.operands[0].reg)][0]
        for insn in reversed(here[:-1]):
            ops = insn.operands
            if len(ops) != 2 or ops[0].type != x86.X86_OP_REG or FULL.get(insn.reg_name(ops[0].reg), ("",))[0] != want:
                continue
            if insn.mnemonic == "add" and place is None:
                looks.add(insn.address)
                continue
            m = ops[1].mem if ops[1].type == x86.X86_OP_MEM else None
            if insn.mnemonic == "mov" and m and m.index and m.scale == 4 and place is None:
                place = m.disp
            elif insn.mnemonic == "movzx" and m and m.index and m.scale == 1 and ops[1].size == 1 and place is not None:
                bytes_at = m.disp
            else:
                break
            looks.add(insn.address)
            want = FULL[insn.reg_name(m.index)][0]
            if bytes_at is not None:
                break
        before = [b for b, (code, after) in blocks.items() if len(after) == 2 and after[1] == at and code[-1].mnemonic == "ja"]
        bound = next((i.operands[1].imm for i in reversed(blocks[before[0]][0]) if i.mnemonic == "cmp" and i.operands[1].type == x86.X86_OP_IMM), None) if len(before) == 1 else None
        if place is None or bound is None or not 0 <= bound < 1024:
            raise lost
        many = range(bound + 1)
        if bytes_at is not None:
            many = self.a.read(BASE + bytes_at, bound + 1)
        return want, looks, [BASE + self.a.u32(BASE + place + 4 * k) for k in many]

    def run(self, fn, at, s, stop):
        while at != stop:
            insns, after = fn[0][at]
            if not insns:
                return self.call(at, s)
            picks, looks, leads = fn[2].get(at, (None, (), ()))
            picked = None
            for insn in insns:
                if insn.address in looks:
                    picked = picked or ext(self.reg(s, picks), 0, 32)
                    continue
                self.steps += 1
                if self.steps > 6000:
                    raise NotPlain("too many ways through")
                if insn.mnemonic.startswith("j") or insn.mnemonic == "ret":
                    break
                if insn.mnemonic == "call":
                    if insn.operands[0].type != x86.X86_OP_IMM:
                        raise NotPlain("calls what a table says")
                    s.regs["rsp"] = add(s.regs["rsp"], const(-8, 64))
                    s = self.call(insn.operands[0].imm, s)
                    if s is None:
                        return None
                    s.regs["rsp"] = add(s.regs["rsp"], const(8, 64))
                    continue
                self.step(insn, s)
            if insn.mnemonic == "ret":
                return s
            if insn.mnemonic == "int3":
                return None
            if picks:
                meet, joined = fn[1][at], None
                for to in reversed(after):
                    way = self.run(fn, to, s.copy(), meet)
                    if way is None:
                        continue
                    here = ZERO
                    for k, lead in enumerate(leads):
                        if lead == to:
                            here = either(here, same(picked, const(k, 32)))
                    joined = way if joined is None else self.join(here, way, joined)
                s = joined
                if meet is None or s is None:
                    return s
                at = meet
                continue
            if len(after) == 1:
                at = after[0]
                continue
            c = self.condition(insn.mnemonic[1:], s)
            if c.op == "const":
                at = after[0 if c.a[0] else 1]
                continue
            if c.op == "unk":
                raise NotPlain("a jump on something undefined")
            meet = fn[1][at]
            one, two = self.run(fn, after[0], s.copy(), meet), self.run(fn, after[1], s, meet)
            # A way that ends the program (a failed check) leaves the other one.
            s = self.join(c, one, two) if one and two else one or two
            if meet is None or s is None:
                return s
            at = meet
        return s

    def join(self, c, a, b):
        s = State()
        s.regs = {r: ite(c, v, b.regs[r]) for r, v in a.regs.items()}
        s.mem = {k: ite(c, a.mem.get(k) or self.initial(*k), b.mem.get(k) or self.initial(*k)) for k in {**a.mem, **b.mem}}
        s.stack = {k: ite(c, a.stack.get(k, node("unk", 8)), b.stack.get(k, node("unk", 8))) for k in {**a.stack, **b.stack}}
        s.flags = a.flags if a.flags == b.flags else None
        n = 0
        while n < min(len(a.calls), len(b.calls)) and a.calls[n] is b.calls[n]:
            n += 1
        s.calls = a.calls[:n] + (((c, a.calls[n:], b.calls[n:]),) if len(a.calls) > n or len(b.calls) > n else ())
        return s

    # -- memory

    def initial(self, base, leaf):
        if base == "result":
            return node("unk", leaf.width)
        return self.leaf(base, leaf)

    def leaf(self, base, leaf):
        if leaf.kind == "bool" and leaf.width == 8:
            return cat(node("leaf", 1, base, leaf), const(0, 7))
        return node("leaf", leaf.width, base, leaf)

    def pieces(self, base, off, n):
        """The leaves those bytes lie in, with what lies between them."""
        lo, hi, at = 8 * off, 8 * (off + n), 8 * off
        for leaf in self.places.of(self.kinds[base]):
            if leaf.at + leaf.width <= lo or leaf.at >= hi or not leaf.width:
                continue
            if leaf.kind == "clash":
                raise NotPlain(f"{self.kinds[base]}{leaf.paths[0]} is read as another type")
            if leaf.at > at:
                yield None, at, leaf.at
            yield leaf, max(at, leaf.at), min(hi, leaf.at + leaf.width)
            at = min(hi, leaf.at + leaf.width)
        if at < hi:
            yield None, at, hi

    def load(self, s, base, off, n):
        if base == "stack":
            return cat(*(s.stack.get(off + i, node("unk", 8)) for i in range(n)))
        out = []
        for leaf, lo, hi in self.pieces(base, off, n):
            if leaf is None:
                out.append(node("unk", hi - lo))
                continue
            now = s.mem.get((base, leaf))
            if now is None:
                now = self.initial(base, leaf)
                if base != "result":
                    self.reads[base, leaf] = True
                if "." in base or base.endswith("*"):
                    if any(k[1].paths == leaf.paths for k in s.mem):
                        raise NotPlain("may read what it has just written through another name")
            out.append(ext(now, lo - leaf.at, hi - lo))
        return cat(*out)

    def store(self, s, base, off, v):
        n = v.w // 8
        if base == "stack":
            for i in range(n):
                s.stack[off + i] = ext(v, 8 * i, 8)
            return
        start = 8 * off
        for leaf, lo, hi in self.pieces(base, off, n):
            piece = ext(v, lo - start, hi - lo)
            if leaf is None:
                if piece.op == "unk" or base == "result":
                    continue
                raise NotPlain(f"writes {self.kinds[base]}+{lo // 8:#x}, which no field names")
            was = s.mem.get((base, leaf)) or self.initial(base, leaf)
            s.mem[base, leaf] = cat(ext(was, 0, lo - leaf.at), piece, ext(was, hi - leaf.at, leaf.at + leaf.width - hi)) \
                if hi - lo < leaf.width else piece

    def push(self, s, off, v):
        self.store(s, "stack", off, v)

    def reach(self, p):
        """What a pointer points at: `(base, offset)`."""
        while p.op == "ite":
            # Nobody reads through nothing.
            a, b = (x for x in p.a[1:])
            if is_const(a, 0):
                p = b
            elif is_const(b, 0):
                p = a
            else:
                raise NotPlain("one of two objects")
        off = 0
        if p.op == "add" and p.a[1].op == "const":
            v = p.a[1].a[0]
            p, off = p.a[0], v - (1 << 64) if v >> 63 else v
            if p.op == "ite":
                base, more = self.reach(p)
                return base, more + off
        if p.op == "ptr":
            return p.a[0], p.a[1] + off
        if p.op == "leaf" and p.a[1].kind == "obj" and p.a[1].to:
            base, leaf = p.a
            if leaf.to == "void":
                raise NotPlain("through a pointer to anything")
            at = base + "*" if leaf.paths == ("",) else base + leaf.paths[0]
            self.kinds[at] = leaf.to
            if at.count(".") > 1:
                raise NotPlain("an object of an object")
            return at, off
        raise NotPlain("through a pointer it works out")

    def address(self, m, insn, s):
        if m.segment:
            raise NotPlain("the thread's own memory")
        base = insn.reg_name(m.base) if m.base else None
        if base == "rip":
            return const(insn.address + insn.size + m.disp, 64)
        at = self.reg(s, base) if base else const(0, 64)
        if m.index:
            at = add(at, mul(self.reg(s, insn.reg_name(m.index)), const(m.scale, 64)))
        return add(at, const(m.disp, 64))

    def fetch(self, p, n, s):
        if p.op == "const":
            at = p.a[0]
            if not any(lo <= at and at + n <= hi for lo, hi in self.sections):
                raise NotPlain("reads the global " + re.sub(r"\+0x.*", "", self.a.name_of(at)))
            return const(int.from_bytes(self.a.read(at, n), "little"), 8 * n)
        base, off = self.reach(p)
        return self.load(s, base, off, n)

    # -- instructions

    def reg(self, s, name):
        if name not in FULL:
            raise NotPlain("register " + name)
        full, lo, w = FULL[name]
        return ext(s.regs[full], lo, w)

    def set_reg(self, s, name, v):
        full, lo, w = FULL[name]
        was = s.regs[full]
        if w == 32:
            s.regs[full] = zext(v, 64)
        elif w == was.w:
            s.regs[full] = v
        else:
            s.regs[full] = cat(ext(was, 0, lo), v, ext(was, lo + w, was.w - lo - w))

    def value(self, op, insn, s, w=None):
        if op.type == x86.X86_OP_IMM:
            return const(op.imm, w or 8 * op.size)
        if op.type == x86.X86_OP_REG:
            v = self.reg(s, insn.reg_name(op.reg))
            return ext(v, 0, w) if w and w < v.w else v
        return self.fetch(self.address(op.mem, insn, s), (w or 8 * op.size) // 8, s)

    def put(self, op, insn, s, v):
        if op.type == x86.X86_OP_REG:
            self.set_reg(s, insn.reg_name(op.reg), v)
        else:
            at = self.address(op.mem, insn, s)
            if at.op == "const":
                raise NotPlain("writes the global " + re.sub(r"\+0x.*", "", self.a.name_of(at.a[0])))
            self.store(s, *self.reach(at), v)

    def condition(self, cc, s):
        if cc not in CONDITIONS:
            raise NotPlain("condition " + cc)
        cc, flags = CONDITIONS[cc], s.flags
        if cc[0] == "!":
            return no(self.condition(cc[1:], s))
        if flags is None:
            raise NotPlain("flags nobody set")
        kind, a, b = flags
        if kind == "float":
            if cc == "p":
                return either(nan(a), nan(b))
            if cc == "e":
                return either(fcmp("feq", a, b), either(nan(a), nan(b)))
            if cc == "b":
                return no(fcmp("fle", b, a))
            if cc == "be":
                return no(fcmp("flt", b, a))
        elif kind == "sub":
            if cc == "e":
                return same(a, b)
            if cc == "b":
                return less("ult", a, b)
            if cc == "be":
                return no(less("ult", b, a))
            if cc == "l":
                return less("slt", a, b)
            if cc == "le":
                return no(less("slt", b, a))
            if cc == "s":
                return less("slt", sub(a, b), const(0, a.w))
        elif kind == "carry":
            if cc == "b":
                return b
            if cc in "es":
                return self.condition(cc, type("S", (), {"flags": ("logic", a, None)}))
        else:
            if cc == "e":
                return same(a, const(0, a.w))
            if cc == "s":
                return ext(a, a.w - 1, 1)
            if kind == "logic":
                if cc == "b":
                    return ZERO
                if cc == "be":
                    return same(a, const(0, a.w))
                if cc == "l":
                    return ext(a, a.w - 1, 1)
                if cc == "le":
                    return either(ext(a, a.w - 1, 1), same(a, const(0, a.w)))
        raise NotPlain(f"condition {cc} after {kind}")

    def step(self, insn, s):
        ops, name = insn.operands, insn.mnemonic
        if name.startswith(("rep", "lock")) or insn.prefix[0] in (0xF0, 0xF2, 0xF3) and name.startswith(("movsb", "movsd ", "movsq", "stos", "cmps", "scas")):
            raise NotPlain("repeats " + name)
        get = lambda i, w=None: self.value(ops[i], insn, s, w)
        put = lambda v: self.put(ops[0], insn, s, v)
        if name in ("nop", "prefetcht0", "prefetchnta"):
            return
        if name in ("push", "pop"):
            sp = s.regs["rsp"]
            if name == "push":
                s.regs["rsp"] = sp = add(sp, const(-8, 64))
                self.push(s, sp.a[1], self.saved(get(0), ops[0]))
            else:
                v = self.load(s, "stack", sp.a[1], 8)
                s.regs["rsp"] = add(sp, const(8, 64))
                put(v)
            return
        if name in ("mov", "movabs"):
            return put(get(1, 8 * ops[0].size))
        if name in ("movzx", "movsx", "movsxd"):
            return put((zext if name == "movzx" else sext)(get(1), 8 * ops[0].size))
        if name == "lea":
            return put(ext(self.address(ops[1].mem, insn, s), 0, 8 * ops[0].size))
        if name in ("and", "or", "xor"):
            v = const(0, 8 * ops[0].size) if name == "xor" and ops[1].type == x86.X86_OP_REG and ops[0].reg == ops[1].reg \
                else bitwise(name, get(0), get(1, 8 * ops[0].size))
            s.flags = ("logic", v, None)
            return put(v)
        if name in ("add", "sub", "cmp"):
            a, b = get(0), get(1, 8 * ops[0].size)
            v = add(a, b) if name == "add" else sub(a, b)
            s.flags = ("sum", v, None) if name == "add" else ("sub", a, b)
            return None if name == "cmp" else put(v)
        if name in ("inc", "dec"):
            v = add(get(0), const(1 if name == "inc" else -1, 8 * ops[0].size))
            s.flags = ("sum", v, None)
            return put(v)
        if name == "test":
            s.flags = ("logic", bitwise("and", get(0), get(1, 8 * ops[0].size)), None)
            return
        if name == "neg":
            a = get(0)
            v = sub(const(0, a.w), a)
            s.flags = ("carry", v, no(same(a, const(0, a.w))))
            return put(v)
        if name == "not":
            a = get(0)
            return put(bitwise("xor", a, const(-1, a.w)))
        if name == "sbb":
            if ops[1].type == x86.X86_OP_REG and ops[0].reg == ops[1].reg:
                return put(sext(self.condition("b", s), 8 * ops[0].size))
            a, b = get(0), get(1, 8 * ops[0].size)
            v = sub(a, add(b, zext(self.condition("b", s), a.w)))
            s.flags = None
            return put(v)
        if name == "imul":
            if len(ops) == 1:
                raise NotPlain("a wide multiplication")
            s.flags = None
            return put(mul(get(0), get(1)) if len(ops) == 2 else mul(get(1), get(2, 8 * ops[0].size)))
        if name in ("shl", "shr", "sar", "sal"):
            a = get(0)
            by = get(1, 8) if len(ops) > 1 else const(1, 8)
            if by.op != "const":
                count = zext(ext(by, 0, 6 if a.w == 64 else 5), a.w)
                if a.w < 32:
                    raise NotPlain("shifts a narrow number by a variable")
                s.flags = None
                return put(node({"shl": "shl", "sal": "shl", "shr": "shr", "sar": "sar"}[name], a.w, a, count))
            k = by.a[0] & (63 if a.w == 64 else 31)
            if not k:
                return
            if k >= a.w:
                raise NotPlain("shifts everything out")
            v = shift_left(a, k) if name in ("shl", "sal") else zext(ext(a, k, a.w - k), a.w) if name == "shr" else sext(ext(a, k, a.w - k), a.w)
            s.flags = ("sum", v, None)
            return put(v)
        if name in ("cdq", "cqo"):
            r = "eax" if name == "cdq" else "rax"
            a = self.reg(s, r)
            return self.set_reg(s, "edx" if name == "cdq" else "rdx", sext(ext(a, a.w - 1, 1), a.w))
        if name in ("cdqe", "cwde"):
            return self.set_reg(s, "rax" if name == "cdqe" else "eax", sext(self.reg(s, "eax" if name == "cdqe" else "ax"), 64 if name == "cdqe" else 32))
        if name in ("div", "idiv"):
            b = get(0)
            if b.w < 32:
                raise NotPlain("a narrow division")
            lo, hi = ("eax", "edx") if b.w == 32 else ("rax", "rdx")
            a, top = self.reg(s, lo), self.reg(s, hi)
            if name == "div" and not is_const(top, 0) or name == "idiv" and top is not sext(ext(a, a.w - 1, 1), a.w):
                raise NotPlain("a wide division")
            sign = "u" if name == "div" else "s"
            self.set_reg(s, lo, node(sign + "div", b.w, a, b))
            self.set_reg(s, hi, node(sign + "rem", b.w, a, b))
            s.flags = None
            return
        if name == "bt":
            a, by = get(0), get(1, 8)
            if by.op == "const":
                c = ext(a, by.a[0] % a.w, 1)
            elif ops[0].type == x86.X86_OP_REG:
                full = get(1)
                c = ext(node("shr", a.w, a, zext(ext(full, 0, 6 if a.w == 64 else 5), a.w)), 0, 1)
            else:
                raise NotPlain("a bit of an array")
            s.flags = ("carry", node("unk", 8), c)
            return
        if name in ("bts", "btr") and ops[1].type == x86.X86_OP_IMM:
            a, k = get(0), ops[1].imm % (8 * ops[0].size)
            s.flags = None
            return put(cat(ext(a, 0, k), const(name == "bts", 1), ext(a, k + 1, a.w - k - 1)))
        if name.startswith("set"):
            return put(zext(self.condition(name[3:], s), 8))
        if name.startswith("cmov"):
            return put(ite(self.condition(name[4:], s), get(1), get(0)))
        if name == "xchg" and ops[0].type == ops[1].type == x86.X86_OP_REG:
            a, b = get(0), get(1)
            put(b)
            return self.put(ops[1], insn, s, a)
        return self.vector(insn, s, ops, name, get, put)

    def saved(self, v, op):
        """A register put aside only to be taken back need not hold anything."""
        return v if v.w == 64 else zext(v, 64)

    def vector(self, insn, s, ops, name, get, put):
        lane = lambda v, i, w=32: ext(v, i * w, w)
        is_reg = lambda i: ops[i].type == x86.X86_OP_REG
        if name in ("movaps", "movups", "movapd", "movupd", "movdqa", "movdqu"):
            return put(get(1))
        if name in ("movss", "movsd", "movq", "movd"):
            w = 32 if name in ("movss", "movd") else 64
            if name == "movd" and any(is_reg(i) and FULL[insn.reg_name(ops[i].reg)][2] == 64 for i in (0, 1)):
                w = 64
            v = get(1, w)
            if not is_reg(0) or FULL[insn.reg_name(ops[0].reg)][2] != 128:
                return put(v)
            if name in ("movss", "movsd") and is_reg(1):
                return put(cat(v, ext(get(0), w, 128 - w)))
            return put(zext(v, 128))
        if name in ("xorps", "xorpd", "pxor") and is_reg(1) and ops[0].reg == ops[1].reg:
            return put(const(0, 128))
        if name in ("andps", "andpd", "pand", "orps", "orpd", "por", "xorps", "xorpd", "pxor", "andnps", "andnpd", "pandn"):
            a, b = get(0), get(1)
            w = 64 if name.endswith("pd") else 32
            out = []
            for i in range(128 // w):
                x, y = lane(a, i, w), lane(b, i, w)
                top = 1 << w - 1
                if name[:3] in ("and", "pan") and "n" not in name[3:] and is_const(y, top - 1) and x.op not in ("const", "unk"):
                    out.append(f("fabs", x))
                elif name[:3] in ("xor", "pxo") and is_const(y, top) and x.op not in ("const", "unk"):
                    out.append(f("fneg", x))
                elif "andn" in name:
                    out.append(bitwise("and", bitwise("xor", x, const(-1, w)), y))
                else:
                    out.append(bitwise("and" if "and" in name else "xor" if "xor" in name else "or", x, y))
            return put(cat(*out))
        if m := re.fullmatch(r"(add|sub|mul|div|min|max|sqrt)(s|p)(s|d)", name):
            op, w = m[1], 32 if m[3] == "s" else 64
            a, count = get(0), 1 if m[2] == "s" else 128 // w
            b = get(1) if m[2] == "p" else get(1, w)
            out = []
            for i in range(count):
                x, y = lane(a, i, w), lane(b, i, w)
                if op == "sqrt":
                    out.append(f("fsqrt", y))
                elif op in ("min", "max"):
                    out.append(ite(fcmp("flt", x, y) if op == "min" else fcmp("flt", y, x), x, y))
                else:
                    out.append(f("f" + op, x, y))
            return put(cat(*out, ext(a, count * w, 128 - count * w)))
        if name in ("comiss", "ucomiss", "comisd", "ucomisd"):
            w = 32 if name.endswith("ss") else 64
            s.flags = ("float", get(0, w), get(1, w))
            return
        if name in ("cvtsi2ss", "cvtsi2sd"):
            w, v = 32 if name.endswith("ss") else 64, get(1)
            return put(cat(node("unk", w) if v.op == "unk" else node("from_int", w, v), ext(get(0), w, 128 - w)))
        if name in ("cvttss2si", "cvttsd2si"):
            v = get(1, 32 if "ss2" in name else 64)
            w = 8 * ops[0].size
            return put(node("unk", w) if v.op == "unk" else node("to_int", w, v))
        if name in ("cvtss2sd", "cvtsd2ss"):
            v, w = get(1, 32 if name == "cvtss2sd" else 64), 64 if name == "cvtss2sd" else 32
            return put(cat(node("unk", w) if v.op == "unk" else node("resize", w, v), ext(get(0), w, 128 - w)))
        if name in ("cvtdq2ps", "cvtdq2pd", "cvtps2pd", "cvtpd2ps", "cvttps2dq"):
            v = get(1)
            if name == "cvtdq2ps":
                return put(cat(*(node("from_int", 32, lane(v, i)) if lane(v, i).op != "unk" else node("unk", 32) for i in range(4))))
            if name == "cvtdq2pd":
                return put(cat(*(node("from_int", 64, lane(v, i)) if lane(v, i).op != "unk" else node("unk", 64) for i in range(2))))
            if name == "cvttps2dq":
                return put(cat(*(node("to_int", 32, lane(v, i)) if lane(v, i).op != "unk" else node("unk", 32) for i in range(4))))
            if name == "cvtps2pd":
                return put(cat(*(node("resize", 64, lane(v, i)) if lane(v, i).op != "unk" else node("unk", 64) for i in range(2))))
            return put(cat(*(node("resize", 32, lane(v, i, 64)) if lane(v, i, 64).op != "unk" else node("unk", 32) for i in range(2)), const(0, 64)))
        if name == "unpcklps":
            a, b = get(0), get(1)
            return put(cat(lane(a, 0), lane(b, 0), lane(a, 1), lane(b, 1)))
        if name == "unpckhps":
            a, b = get(0), get(1)
            return put(cat(lane(a, 2), lane(b, 2), lane(a, 3), lane(b, 3)))
        if name in ("unpcklpd", "movlhps", "punpcklqdq"):
            return put(cat(lane(get(0), 0, 64), lane(get(1, 128), 0, 64)))
        if name == "movhlps":
            return put(cat(lane(get(1), 1, 64), lane(get(0), 1, 64)))
        if name in ("movhps", "movhpd", "movlps", "movlpd"):
            high = name[3] == "h"
            if is_reg(0):
                a, b = get(0), get(1, 64)
                return put(cat(lane(a, 0, 64), b) if high else cat(b, lane(a, 1, 64)))
            return put(lane(get(1), 1 if high else 0, 64))
        if name in ("shufps", "pshufd"):
            a, b, k = (get(0), get(1), ops[2].imm) if name == "shufps" else (get(1), get(1), ops[2].imm)
            return put(cat(*(lane(a if i < 2 else b, k >> 2 * i & 3) for i in range(4))))
        if name == "shufpd":
            a, b, k = get(0), get(1), ops[2].imm
            return put(cat(lane(a, k & 1, 64), lane(b, k >> 1 & 1, 64)))
        if m := re.fullmatch(r"cmp(eq|lt|le|unord|neq|nlt|nle|ord)(s|p)s", name):
            a, b = get(0), get(1) if m[2] == "p" else get(1, 32)
            count, out = 1 if m[2] == "s" else 4, []
            for i in range(count):
                x, y = lane(a, i), lane(b, i)
                kind = m[1]
                turn = kind in ("neq", "nlt", "nle", "ord")
                kind = {"neq": "eq", "nlt": "lt", "nle": "le", "ord": "unord"}.get(kind, kind)
                c = either(nan(x), nan(y)) if kind == "unord" else fcmp("f" + kind, x, y)
                out.append(sext(no(c) if turn else c, 32))
            return put(cat(*out, ext(a, count * 32, 128 - count * 32)))
        if name == "movmskps":
            a = get(1)
            return put(zext(cat(*(ext(a, 32 * i + 31, 1) for i in range(4))), 8 * ops[0].size))
        raise NotPlain("instruction " + name)

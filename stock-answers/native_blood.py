"""Writes Blood for the functions of ARK whose machine code `native_meaning.py` can read whole.

    python stock-answers/native_blood.py <family>... [--only TEXT] [--why]

One file for each family of `ark-client-list/stock.tsv` in `blood-ark-client/functions/`: a struct for every class with the fields
these functions touch, each function as a function on that struct, and the binding the general comparer calls. A function
that cannot be read whole is left out and named by `--why`: nothing here is guessed and nothing holds an answer.
"""
import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import re
import struct
import sys

import ark_image as image
import engine_calls
from ark_image import BASE, STACK, STACK_SIZE, Unanswered
from native_meaning import NotPlain, Places, Reader, node
from native_program import Program
from script_questions import quoted

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "blood-ark-client" / "functions"
RESERVED = {"self", "in", "is", "if", "else", "for", "while", "loop", "match", "fn", "let", "pub", "priv", "struct", "enum", "type", "move", "mut",
            "return", "break", "continue", "true", "false", "where", "view", "test", "fail", "fails", "needs", "provide", "defer", "const", "trait",
            "impl", "namespace", "linear", "layer", "service", "try", "catch", "fork", "assert", "requires", "ensures", "as", "this", "heard", "and", "or", "not", "dyn", "use", "import", "yield", "await", "async", "spawn", "region", "copy", "extern", "static", "module", "errdefer", "Self", "none", "some", "dbg"}
SIGNED = {"i8": 8, "i16": 16, "i32": 32, "i64": 64}


def turned(text, was, now):
    """A number of one kind as another. Blood has no turning of a kind into itself."""
    return text if was == now else f"{text}.to_{now}()"


def snake(text):
    text = re.sub(r"[^0-9A-Za-z]+", "_", text)
    text = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", text)
    text = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1_\2", text)
    text = re.sub(r"_+", "_", text).strip("_").lower()
    text = "n" + text if text[:1].isdigit() else text or "value"
    return text + "_" if text in RESERVED else text


def camel(text):
    text = re.sub(r"[^0-9A-Za-z]+", "_", text).strip("_")
    return text[:1].upper() + text[1:]


def wide(w):
    return next(k for k in (8, 16, 32, 64) if w <= k)


class Writer:
    """Expressions as Blood text. Whole numbers are unsigned unless asked for otherwise."""

    def __init__(self, function):
        self.fn, self.named, self.size = function, {}, 0

    def leaf(self, n):
        return self.fn.place(*n.a)

    def named_or(self, n, view, make):
        if (n, view) in self.named:
            return self.named[n, view]
        self.size += 1
        if self.size > 6000:
            raise NotPlain("too long")
        return make()

    def u(self, n):
        return self.named_or(n, "u", lambda: self._u(n))

    def _u(self, n):
        w, t = wide(n.w), f"u{wide(n.w)}"
        op = n.op
        if n.w == 1:
            return f"(if {self.b(n)} {{ 1{t} }} else {{ 0{t} }})"
        if op == "const" and n.w == 64 and BASE <= n.a[0] < image.TRAPS:
            return self.fn.symbol(n)
        if op == "const":
            return f"{n.a[0]}{t}" if n.a[0] < 65536 else f"{n.a[0]:#x}{t}"
        if op == "leaf":
            k, place = n.a[1].kind, self.leaf(n)
            if k in ("f32", "f64"):
                return f"std.{k}.to_bits({place})"
            return turned(place, blood_kind(n.a[1]), t)
        if op == "ptr":
            return self.fn.pointer(n)
        if op == "ite":
            return f"(if {self.b(n.a[0])} {{ {self.u(n.a[1])} }} else {{ {self.u(n.a[2])} }})"
        if op == "cat":
            out, at = [], 0
            for p in n.a:
                if not (p.op == "const" and p.a[0] == 0):
                    # A part that is still in its place needs only a mask.
                    if p.op == "ext" and p.a[1] == at and p.a[0].w == n.w:
                        out.append(f"({self.u(p.a[0])} & {((1 << p.w) - 1) << at:#x}{t})")
                    else:
                        v = self.u(p) + (f".to_{t}()" if wide(p.w) != w else "")
                        out.append(f"({v} << {at}{t})" if at else v)
                at += p.w
            return out[0] if len(out) == 1 else "(" + " | ".join(out) + ")"
        if op == "ext":
            x, lo = n.a
            v = self.u(x)
            if lo:
                v = f"({v} >> {lo}u{wide(x.w)})"
            if wide(x.w) != w:
                v += f".to_{t}()"
            return v if n.w == w or lo + n.w == x.w and wide(x.w) == x.w and n.w == w or lo + n.w == x.w else f"({v} & {(1 << n.w) - 1:#x}{t})"
        if op == "sext":
            return f"{self.s(n)}.to_{t}()"
        if op in ("add", "sub", "mul"):
            return f"{self.u(n.a[0])}.wrapping_{op}({self.u(n.a[1])})"
        if op in ("and", "or", "xor"):
            return f"({self.u(n.a[0])} {dict(zip(('and', 'or', 'xor'), '&|^'))[op]} {self.u(n.a[1])})"
        if op in ("shl", "shr"):
            return f"({self.u(n.a[0])} {'<<' if op == 'shl' else '>>'} {self.u(n.a[1])})"
        if op == "udiv":
            return turned(f"ark_divide({turned(self.u(n.a[0]), t, 'u64')}, {turned(self.u(n.a[1]), t, 'u64')})", "u64", t)
        if op == "urem":
            return turned(f"ark_remainder({turned(self.u(n.a[0]), t, 'u64')}, {turned(self.u(n.a[1]), t, 'u64')})", "u64", t)
        if op in ("sar", "sdiv", "srem", "to_int"):
            return f"{self.s(n)}.to_{t}()"
        if n.w in (32, 64) and op in ("fadd", "fsub", "fmul", "fdiv", "fsqrt", "fneg", "fabs", "from_int", "resize"):
            return f"std.f{n.w}.to_bits({self.f(n)})"
        raise NotPlain("no Blood for " + op)

    def s(self, n):
        return self.named_or(n, "s", lambda: self._s(n))

    def _s(self, n):
        w = wide(n.w)
        t, op = f"i{w}", n.op
        if op == "const":
            v = n.a[0] - (1 << n.w) if n.a[0] >> (n.w - 1) else n.a[0]
            return f"({v}{t})" if v < 0 else f"{v}{t}"
        if op == "leaf" and n.a[1].kind == t:
            return self.leaf(n)
        if op == "ite":
            return f"(if {self.b(n.a[0])} {{ {self.s(n.a[1])} }} else {{ {self.s(n.a[2])} }})"
        if op in ("add", "sub", "mul") and n.w == w:
            return f"{self.s(n.a[0])}.wrapping_{op}({self.s(n.a[1])})"
        if op == "sar":
            return f"({self.s(n.a[0])} >> {self.u(n.a[1])}.to_{t}())"
        if op in ("sdiv", "srem"):
            return turned(f"ark_signed_{'divide' if op == 'sdiv' else 'remainder'}({turned(self.s(n.a[0]), t, 'i64')}, {turned(self.s(n.a[1]), t, 'i64')})", "i64", t)
        if op == "to_int":
            return f"ark_whole_{n.a[0].w}_{n.w}({self.f(n.a[0])})"
        if op == "sext":
            x = n.a[0]
            if x.w == 1:
                return f"(if {self.b(x)} {{ -1{t} }} else {{ 0{t} }})"
            if x.w == wide(x.w):
                return turned(self.s(x), f"i{x.w}", t)
            k = wide(x.w)
            return turned(f"(({self.u(x)} << {k - x.w}u{k}).to_i{k}() >> {k - x.w}i{k})", f"i{k}", t)
        if n.w != w:
            raise NotPlain("a signed number of an odd width")
        return f"{self.u(n)}.to_{t}()"

    def f(self, n):
        return self.named_or(n, "f", lambda: self._f(n))

    def _f(self, n):
        t, op = f"f{n.w}", n.op
        if op == "const":
            v = struct.unpack("<f" if n.w == 32 else "<d", n.a[0].to_bytes(n.w // 8, "little"))[0]
            if v != v or v in (float("inf"), float("-inf")) or n.a[0] == 1 << (n.w - 1) or 0 < abs(v) < 1e-30 or abs(v) > 1e15:
                return f"std.{t}.from_bits({n.a[0]:#x}u{n.w})"
            text = next(s for d in range(1, 18) if float(s := f"{v:.{d}g}") == v or n.w == 32 and struct.pack("<f", float(s)) == struct.pack("<f", v))
            text = format(__import__("decimal").Decimal(text), "f")
            text += "" if "." in text else ".0"
            return f"({text}{t})" if v < 0 else text + t
        if op == "leaf" and n.a[1].kind == t:
            return self.leaf(n)
        if op == "ite":
            return f"(if {self.b(n.a[0])} {{ {self.f(n.a[1])} }} else {{ {self.f(n.a[2])} }})"
        if op in ("fadd", "fsub", "fmul", "fdiv"):
            return f"({self.f(n.a[0])} {dict(fadd='+', fsub='-', fmul='*', fdiv='/')[op]} {self.f(n.a[1])})"
        if op == "fsqrt":
            return f"std.{t}.sqrt({self.f(n.a[0])})"
        if op == "fneg":
            return f"std.{t}.from_bits(std.{t}.to_bits({self.f(n.a[0])}) ^ {1 << n.w - 1:#x}u{n.w})"
        if op == "fabs":
            return f"std.{t}.from_bits(std.{t}.to_bits({self.f(n.a[0])}) & {(1 << n.w - 1) - 1:#x}u{n.w})"
        if op == "from_int":
            return f"{self.s(n.a[0])}.to_{t}()"
        if op == "resize":
            return f"{self.f(n.a[0])}.to_{t}()"
        if n.w not in (32, 64):
            raise NotPlain("a number of an odd width")
        if any(x.op == "leaf" and x.a[1].kind in ("obj", "name", "data") for x in (n, *(x for x in n.a if hasattr(x, "op")))):
            raise NotPlain("reads a pointer as a number")
        return f"std.{t}.from_bits({self.u(n)})"

    def b(self, n):
        return self.named_or(n, "b", lambda: self._b(n))

    def _b(self, n):
        op = n.op
        if op == "const":
            return "true" if n.a[0] else "false"
        if op == "leaf":
            return self.leaf(n)
        if op == "not":
            x = n.a[0]
            if x.op == "eq":
                return self.compare(x, "!=")
            return f"!{self.b(x)}"
        if op in ("both", "either"):
            return f"({self.b(n.a[0])} {'&&' if op == 'both' else '||'} {self.b(n.a[1])})"
        if op == "ite":
            return f"(if {self.b(n.a[0])} {{ {self.b(n.a[1])} }} else {{ {self.b(n.a[2])} }})"
        if op == "eq":
            return self.compare(n, "==")
        if op == "ult":
            return f"({self.u(n.a[0])} < {self.u(n.a[1])})"
        if op == "slt":
            return f"({self.s(n.a[0])} < {self.s(n.a[1])})"
        if op in ("feq", "flt", "fle"):
            return f"({self.f(n.a[0])} {dict(feq='==', flt='<', fle='<=')[op]} {self.f(n.a[1])})"
        if op == "nan":
            return f"std.f{n.a[0].w}.is_nan({self.f(n.a[0])})"
        if op == "ext":
            x, lo = n.a
            if x.op == "leaf" and x.a[1].kind in SIGNED and lo == x.w - 1:
                return f"({self.s(x)} < 0{x.a[1].kind})"
            return f"({self.u(x)} & {1 << lo:#x}u{wide(x.w)}) != 0u{wide(x.w)}" if False else f"(({self.u(x)} & {1 << lo:#x}u{wide(x.w)}) != 0u{wide(x.w)})"
        if op == "xor":
            return f"({self.b(n.a[0])} != {self.b(n.a[1])})"
        raise NotPlain("no Blood for the condition " + op)

    def compare(self, n, sign):
        a, b = n.a
        signed = any(x.op == "leaf" and x.a[1].kind in SIGNED for x in (a, b)) and a.w == wide(a.w)
        view = self.s if signed else self.u
        return f"({view(a)} {sign} {view(b)})"

    def as_kind(self, n, leaf):
        k = leaf.kind
        if k == "bool":
            from native_meaning import const, no, same
            return self.b(n if n.w == 1 else no(same(n, const(0, n.w))))
        if k in SIGNED:
            return self.s(n)
        if k in ("f32", "f64"):
            return self.f(n)
        return self.u(n)


def blood_kind(leaf):
    k = leaf.kind
    if k in ("obj", "name", "data"):
        return "u64"
    return f"u{wide(leaf.width)}" if k.startswith("bits") else k


def nothing(kind):
    return "false" if kind == "bool" else "0.0" if kind[0] == "f" else "0"


def a_place(n):
    """Whether this is a place in memory: one that was handed over, one of the program's own, or none."""
    if n.op == "ite":
        return a_place(n.a[1]) and a_place(n.a[2])
    if n.op == "leaf":
        return n.a[1].kind in ("obj", "data") or n.w == 64
    return n.op == "ptr" or n.op == "const" and (n.a[0] == 0 or BASE <= n.a[0] < image.TRAPS) or n.op == "add" and a_place(n.a[0])


def simple(leaf):
    return leaf.paths == ("",)


class Function:
    """One function as Blood text, and what the comparer must hand it and take back."""

    def __init__(self, made, m):
        self.made, self.m = made, m
        self.method = snake(re.sub(r"^~", "destroy_", m.name.rsplit("::", 1)[-1].replace("#", " ")))
        self.old, self.touched = {}, defaultdict(dict)
        self.text = self.write()

    def base_name(self, base):
        return re.sub(r"_+", "_", snake(base.replace("*", "_at"))) if base != "this" else "this"

    def place(self, base, leaf):
        """Where a value lies: a field of `this`, of an argument, or of what one of them points at."""
        self.touched[base][leaf] = True
        if (base, leaf) in self.old:
            return self.old[base, leaf]
        return self.spot(base, leaf)

    def spot(self, base, leaf):
        return self.base_name(base) if simple(leaf) else f"{self.base_name(base)}.{self.made.field(self.m.kinds[base], leaf)}"

    def symbol(self, n):
        """The address of something of the program's own, by its name."""
        try:
            name = self.made.reader.a.name_of(n.a[0])
        except (KeyError, ValueError):
            raise NotPlain("gives an address without a name") from None
        return f"ark_place(3, {self.made.symbols.setdefault(quoted(name), len(self.made.symbols))})"

    def pointer(self, n):
        base, off = n.a
        if off < 0:
            raise NotPlain("gives a place before what it was handed")
        if base in ("this", "result") or re.fullmatch(r"arg\d+", base):
            who = {"this": 1, "result": 2}.get(base) or 16 + int(base[3:])
            return f"ark_place({who}, {off})"
        raise NotPlain("gives a place on the stack")

    def conditions(self, calls):
        for c in calls:
            if len(c) == 3:
                yield c[0]
                yield from self.conditions(c[1])
                yield from self.conditions(c[2])
            else:
                for _, v in c[1]:
                    yield v

    def write(self):
        m = self.m
        w = Writer(self)
        writes = dict(m.writes)
        for (base, leaf), v in writes.items():
            if v.op == "unk" or leaf.kind == "clash":
                raise NotPlain("leaves something undefined in " + (leaf.paths[0] or base))
            if leaf.kind in ("obj", "data") and not a_place(v):
                raise NotPlain("makes a place out of numbers")
        roots = list(writes.values()) + ([m.gives] if m.gives is not None else []) + list(self.conditions(m.calls))
        uses, order = Counter(), []

        def walk(n):
            uses[n] += 1
            if uses[n] > 1:
                return
            for x in n.a:
                if hasattr(x, "op"):
                    walk(x)
            order.append(n)
        for n in roots:
            walk(n)
        lines = []
        # A field that is read after it is written keeps what it held in a name of its own.
        read = {n.a for n in order if n.op == "leaf"}
        for (base, leaf), v in sorted(writes.items(), key=lambda x: (x[0][0], x[0][1].at)):
            own = node("leaf", leaf.width if leaf.kind != "bool" else 1, base, leaf)
            if (base, leaf) in read and (len(writes) > 1 or m.gives is not None or m.calls) and base != "result" \
                    and not self.only_keeps(own, base, leaf, writes, roots):
                was = "was_" + (self.made.field(m.kinds[base], leaf) if not simple(leaf) else self.base_name(base))
                k = 2
                while was in self.old.values():
                    was, k = f"{was}_{k}", k + 1
                lines.append(f"let {was} = {self.place(base, leaf)}")
                self.old[base, leaf] = was
        views = {}
        for n in order:
            views[n] = "b" if n.w == 1 else "f" if n.op in ("fadd", "fsub", "fmul", "fdiv", "fsqrt", "fneg", "fabs", "from_int", "resize") else \
                "s" if n.op in ("sdiv", "srem", "sar", "sext", "to_int") else None
        # A long chain of conditions is told in steps: Blood reads no line of any depth.
        deep, steps = {}, set()
        for n in order:
            deep[n] = 1 + max((deep[x] for x in n.a if hasattr(x, "op")), default=0)
            if n.w == 1 and deep[n] > 24 and n.op in ("both", "either", "ite"):
                steps.add(n)
                deep[n] = 1
        for n in order:
            if (uses[n] > 1 or n in steps) and n.op not in ("leaf", "const", "ptr", "ext", "cat", "not", "unk") and views[n]:
                name = f"v{len(w.named) + 1}"
                lines.append(f"let {name} = {getattr(w, views[n])(n)}")
                w.named[n, views[n]] = name
        lines.extend(self.told(w, m.calls))
        result = {leaf: v for (base, leaf), v in writes.items() if base == "result"}
        lines.extend(self.effects(w, {k: v for k, v in writes.items() if k[0] != "result"}))
        self.gives = None
        if m.result:
            kind = m.result
            leaves = [x for x in self.made.places.of(kind) if x.width]
            if any(x not in result for x in leaves):
                raise NotPlain("leaves part of its result undefined")
            if any(x.kind == "clash" for x in leaves):
                raise NotPlain("gives a type of several faces")
            for x in leaves:
                self.touched["result"][x] = True
            if len(leaves) == 1 and simple(leaves[0]):
                lines.append(w.as_kind(result[leaves[0]], leaves[0]))
                self.gives = blood_kind(leaves[0])
            else:
                lines.append(f"{camel(kind)} {{ " + ", ".join(f"{self.made.field(kind, x)}: {w.as_kind(result[x], x)}" for x in leaves) + " }")
                self.gives = camel(kind)
        elif m.gives is not None:
            leaf = self.result_leaf()
            if m.gives.op == "unk":
                raise NotPlain("gives something undefined")
            lines.append(w.as_kind(m.gives, leaf))
            self.gives = blood_kind(leaf)
        params = []
        self.params = []
        order = (["this"] if m.sig.member else []) + [f"arg{i}" for i in range(len(m.sig.params))]
        for base in [*order, *sorted(b for b in self.touched if b not in order and b != "result")]:
            if base == "result":
                continue
            changed = any(b == base for b, _ in writes)
            name = self.base_name(base)
            simple_leaf = next((x for x in self.touched[base] if simple(x)), None)
            if base in order and base != "this" and m.sig.params[int(base[3:])].endswith("*"):
                kind = "u64"
            elif simple_leaf:
                kind = blood_kind(simple_leaf)
            elif base != "this" and base in m.kinds and self.one(m.kinds[base]):
                kind = blood_kind(self.one(m.kinds[base]))
            else:
                kind = camel(m.kinds[base])
                self.made.use(m.kinds[base])
            params.append(f"{'mut ' if changed else ''}{name}: {kind}")
            self.params.append((base, name, kind, changed))
        self.calls = bool(m.calls)
        if self.calls:
            params.append("mut heard: Heard")
        body = "\n".join("    " + x for x in lines)
        owner = camel(m.kind) if m.sig.member else camel(m.name.rsplit("::", 1)[0]) if "::" in m.name else ""
        self.owner = owner
        self.method = self.made.method(owner, self.method, m.name)
        self.full = f"{owner}.{self.method}" if owner else self.method
        if owner:
            self.made.types.setdefault(owner, m.kind if m.sig.member else m.name.rsplit("::", 1)[0])
        head = f"/// @derived {image.PROGRAM.name} {m.name}\npub fn {self.full}({', '.join(params)})" + (f" -> {self.gives}" if self.gives else "")
        return head + (" {\n" + body + "\n}" if body else " {}")

    def one(self, kind):
        leaves = self.made.places.of(kind)
        return leaves[0] if len(leaves) == 1 and simple(leaves[0]) else None

    def only_keeps(self, own, base, leaf, writes, roots):
        """Whether the field's old value is only what it keeps where nothing is written."""
        def count(n, seen):
            if n in seen:
                return 0
            seen.add(n)
            return sum((x is own) + count(x, seen) for x in n.a if hasattr(x, "op"))

        def kept(n):
            if n is own:
                return True
            return n.op == "ite" and own not in self.inside(n.a[0]) and all(kept(x) or own not in self.inside(x) for x in n.a[1:])
        others = [n for n in roots if n is not writes[base, leaf]]
        return kept(writes[base, leaf]) and not any(own is n or own in self.inside(n) for n in others)

    def inside(self, n, seen=None):
        seen = set() if seen is None else seen
        for x in n.a:
            if hasattr(x, "op") and x not in seen:
                seen.add(x)
                self.inside(x, seen)
        return seen

    def result_leaf(self):
        leaves = [x for x in self.made.places.of(self.m.sig.result) if x.width] if not self.m.sig.result.endswith(("*", "&")) else \
            [node_leaf(64)]
        if len(leaves) != 1 or not simple(leaves[0]):
            raise NotPlain("gives a small struct in a register")
        return leaves[0]

    def effects(self, w, writes):
        """The writes, those under one condition together."""
        out, groups = [], {}
        for (base, leaf), v in sorted(writes.items(), key=lambda x: (x[0][0], x[0][1].at)):
            own = node("leaf", 1 if leaf.kind == "bool" else leaf.width, base, leaf)
            if v is own or leaf.kind == "bool" and v.op == "cat" and v.a[0] is own:
                continue
            if v.op == "cat" and leaf.kind == "bool" and v.a[0].w == 1 and v.a[0].op == "ite":
                v = v.a[0]
            if v.op == "ite":
                groups.setdefault(v.a[0], []).append(((base, leaf), v))
            else:
                self.touched[base][leaf] = True
                out.append(f"{self.spot(base, leaf)} = {w.as_kind(v, leaf)}")
        for c, some in groups.items():
            yes = self.effects(w, {k: v.a[1] for k, v in some})
            other = self.effects(w, {k: v.a[2] for k, v in some})
            if yes:
                out += [f"if {bare(w.b(c))} {{", *("    " + x for x in yes)] + (["} else {", *("    " + x for x in other)] if other else []) + ["}"]
            elif other:
                out += [f"if {bare(w.b(node('not', 1, c)))} {{", *("    " + x for x in other), "}"]
        return out

    def told(self, w, calls):
        """The calls a comparer hears, in ARK's order."""
        out = []
        for c in calls:
            if len(c) == 3:
                yes, other = self.told(w, c[1]), self.told(w, c[2])
                if yes:
                    out += [f"if {bare(w.b(c[0]))} {{", *("    " + x for x in yes)] + (["} else {", *("    " + x for x in other)] if other else []) + ["}"]
                elif other:
                    out += [f"if {bare(w.b(node('not', 1, c[0])))} {{", *("    " + x for x in other), "}"]
                continue
            name, args = c
            if not args and name.endswith(")"):
                out.append(f'heard.call("{name}")')
            else:
                out.append(f'heard.call("{name}(' + ",".join("${" + self.shown(w, t, v) + "}" for t, v in args) + ')")')
        return out

    def shown(self, w, t, v):
        if v.op == "unk":
            raise NotPlain("hands on something undefined")
        if t.endswith(("*", "&")):
            if v.op == "ptr" and v.a[0] == "stack":
                return f'"@stack{0x10000 - v.a[1]};"'
            return f"heard.thing({w.u(v)})"
        leaves = self.made.places.of(t)
        if len(leaves) != 1 or not simple(leaves[0]):
            raise NotPlain("hands on a small struct")
        k = leaves[0].kind
        if k == "name":
            return f"heard.name({w.u(v)})"
        if k in ("f32", "f64"):
            return f"heard.{k}({w.f(v)})"
        if k == "bool":
            return f'(if {w.as_kind(v, leaves[0])} {{ "T" }} else {{ "F" }})'
        return f'"${{{w.as_kind(v, leaves[0])}}}"'


def node_leaf(width):
    from native_meaning import Leaf
    return Leaf(0, width, "obj", ("",), "")


def bare(text):
    """A condition needs no brackets around all of it."""
    if text[0] == "(" and text[-1] == ")":
        depth = 0
        for i, c in enumerate(text):
            depth += (c == "(") - (c == ")")
            if not depth and i < len(text) - 1:
                return text
        return text[1:-1]
    return text


class Made:
    """Everything one run writes: the classes with the fields somebody touches, and the functions."""

    def __init__(self, reader):
        self.reader, self.places = reader, reader.places
        self.types, self.fields, self.methods, self.used = {}, defaultdict(dict), {}, set()
        self.functions, self.why, self.symbols = [], {}, {}

    def use(self, kind):
        self.types.setdefault(camel(kind), kind)
        if self.types[camel(kind)] != kind:
            raise NotPlain("two types of one name: " + kind)

    def field(self, kind, leaf):
        self.use(kind)
        mine = self.fields[camel(kind)]
        if leaf not in mine:
            name = snake(leaf.paths[0].replace("#num", " count").replace("#max", " room").replace("#data", " data"))
            names = {n for n in mine.values()}
            while name in names:
                name += "_"
            mine[leaf] = name
        return mine[leaf]

    def method(self, owner, name, whole):
        taken = self.methods.setdefault((owner, name), whole)
        if taken != whole:
            return self.method(owner, name + "_", whole)
        return name

    def add(self, name):
        before = {k: dict(v) for k, v in self.fields.items()}
        types = dict(self.types)
        try:
            fn = Function(self, self.reader.meaning(name))
            fn.binding = self.bind(fn)
            self.functions.append(fn)
        except (NotPlain, Unanswered) as e:
            self.why[name] = str(e)
            self.fields = defaultdict(dict, before)
            self.types = types

    # -- the comparer's side

    def bind(self, fn):
        """How the comparer's frame becomes the arguments, and what the function leaves becomes the frame again."""
        m, lines = fn.m, []
        # A union's other faces change with the one that is written, and take all of it that lies under them.
        turned_too = defaultdict(list)
        for base, name, _, changed in fn.params:
            if not changed or base not in m.kinds:
                continue
            written = [x for b, x in m.writes if b == base]
            for face in self.places.faces.get(m.kinds[base], ()):
                if any(x.at < face.at + face.width and face.at < x.at + x.width for x in written):
                    turned_too[base].append((face, self.under(m.kinds[base], face)))
                    for x in turned_too[base][-1][1]:
                        fn.touched[base][x] = True
        for base, name, kind, changed in fn.params:
            if base in m.kinds or base == "this":
                where = self.where(base)
            leaves = [x for x in fn.touched.get(base, ()) if x.width]
            if kind[0].isupper():
                parts = ", ".join(f"{self.field(m.kinds[base], x)}: {self.get(where, x)}" for x in sorted(leaves, key=lambda x: x.at))
                lines.append(f"let {name} = {kind} {{ {parts} }}")
            elif base.startswith("arg") and base[3:].isdigit() and m.sig.params[int(base[3:])].endswith("*"):
                lines.append(f'let {name} = f.thing(["{base}"])')
            else:
                leaf = next(iter(leaves), None) or fn.one(m.kinds[base])
                lines.append(f"let {name} = {self.get(where, leaf)}")
        args = ", ".join([("mut " if changed else "") + name for _, name, _, changed in fn.params] + (["mut f.heard"] if fn.calls else []))
        call = f"{fn.full}({args})"
        if fn.gives is None:
            lines.append(call)
        else:
            lines.append(f"let given = {call}")
        for base, name, kind, changed in fn.params:
            if not changed:
                continue
            where = self.where(base)
            for (b, leaf), _ in sorted(m.writes.items(), key=lambda x: x[0][1].at):
                if b == base:
                    value = name if simple(leaf) else f"{name}.{self.field(m.kinds[base], leaf)}"
                    lines.append(self.put(where, leaf, value))
            for face, _ in turned_too[base]:
                lines.append(self.put(where, face, self.seen(m.kinds[base], face, name)))
        lines.append('f.give("-")' if fn.gives is None else f"f.give({self.show(fn)})")
        return lines

    def under(self, kind, face):
        """The numbers of a union's first face that lie under one of another."""
        found = [x for x in self.places.of(kind) if x.width and x.at < face.at + face.width and face.at < x.at + x.width]
        if face.kind == "clash" or any(x.kind == "clash" for x in found) or sum(x.width for x in found) < face.width:
            raise NotPlain(f"{kind}{face.paths[0]} is another face of it")
        return found

    def seen(self, kind, face, holder):
        """What another face of a union says, from the first one's numbers in `holder`."""
        from native_meaning import cat, ext, node
        under = self.under(kind, face)
        at = under[0].at
        whole = cat(*(node("leaf", x.width, holder, x) for x in under))

        class Held:
            place = staticmethod(lambda base, leaf: f"{base}.{self.field(kind, leaf)}")
        return Writer(Held).as_kind(ext(whole, face.at - at, face.width), face)

    def where(self, base):
        """The frame's name for a place. What a pointer points at is the argument itself, or `this` where it is `this`."""
        return base

    def get(self, base, leaf):
        k = leaf.kind
        how = {"obj": "thing", "data": "thing", "name": "name"}.get(k) or ("number" if k in SIGNED or k[0] == "u" or k.startswith("bits") else k)
        text = f'f.{how}([{", ".join(chr(34) + base + p + chr(34) for p in leaf.paths)}])'
        kind = blood_kind(leaf)
        return text + (f".to_{kind}()" if how == "number" and kind != "u64" else "")

    def put(self, base, leaf, value):
        k = leaf.kind
        paths = ", ".join(chr(34) + base + p + chr(34) for p in leaf.paths)
        if k in ("obj", "data"):
            text = f"f.heard.thing({value})"
        elif k == "name":
            text = f"f.heard.name({value})"
        elif k in ("f32", "f64"):
            text = f"f.heard.{k}({value})"
        elif k == "bool":
            text = f'if {value} {{ "T" }} else {{ "F" }}'
        else:
            text = f'"${{{value}}}"'
        return f"f.put([{paths}], {text})"

    def show(self, fn):
        m = fn.m
        if not m.result:
            return self.put("", fn.result_leaf(), "given").split("], ", 1)[1][:-1]
        return '"' + self.spelled(m.result, "", fn) + '"'

    def spelled(self, t, path, fn):
        """A struct as the frame writes it: `(Vector X=..,Y=..)`."""
        leaves = {p: x for x in self.places.of(fn.m.result) for p in x.paths}
        t = re.sub(r"\bconst ", "", t).strip()
        if array := re.fullmatch(r"(.+?) [a-zA-Z_0-9]+((?:\[\d+\])+)", t):
            many = 1
            for n in re.findall(r"\d+", array[2]):
                many *= int(n)
            return "[" + ",".join(self.spelled(array[1], f"{path}.{i}", fn) for i in range(many)) + "]"
        faces = {p: x for x in self.places.faces[fn.m.result] for p in x.paths}
        if path in leaves or path in faces:
            leaf = leaves.get(path) or faces[path]
            value = self.seen(fn.m.result, leaf, "given") if path in faces else "given" if simple(leaf) else "given." + self.field(fn.m.result, leaf)
            text = self.put("", leaf, value).split("], ", 1)[1][:-1]
            return text[1:-1] if text.startswith('"') else "${" + text + "}"
        if path + "#num" in leaves:
            num = "given." + self.field(fn.m.result, leaves[path + "#num"])
            return "${f.empty(" + num + ', "' + ("s;" if t == "FString" else "[]") + '")}'
        parts = []
        if t.startswith(("TWeakObjectPtr<", "TSharedPtr<", "TWeakPtr<", "TSharedRef<")):
            raise NotPlain("gives a shared pointer")
        for name, (_, _, _, _, decl) in self.places.layouts.of(t)[1].items():
            parts.append(name + "=" + self.spelled(decl.split(name + " : ")[0] if " : " in decl else decl.removesuffix(name).strip(), f"{path}.{name}", fn))
        return "(" + t.removeprefix("F") + " " + ",".join(parts) + ")"


HEAD = """/// Made by `stock-answers/native_blood.py` from the machine code of ARK's own {side}: {what}.
/// Do not edit: change the reader and run it again.
namespace blood_ark_functions
"""


def package(made, families):
    """One file for the classes, and for each family one of functions and one that ties them to the comparer."""
    side = "server" if image.PROGRAM.name == "ShooterGameServer.exe" else "client"
    head = HEAD.format(side=side, what="{what}")
    pdb = image.PROGRAM.with_suffix(".pdb").name
    out = {}
    blocks = []
    for name in sorted(made.types):
        fields = made.fields.get(name, {})
        body = "\n".join(f"    pub {n}: {blood_kind(x)} = {nothing(blood_kind(x))}" for x, n in sorted(fields.items(), key=lambda p: p[0].at))
        blocks.append(f"/// @derived {pdb} {made.types[name]}\npub struct {name} {{\n{body}\n}}" if body else
                      f"/// @derived {pdb} {made.types[name]}\npub struct {name} {{}}")
    out["classes.blood"] = head.format(what="the classes its functions work on, with the fields they touch") + "\n" + "\n\n".join(blocks) + "\n"
    out["symbols.blood"] = head.format(what="the things of the program itself these functions name") + "\nfn ark_symbols() -> Vec<str> {\n    [\n" + "".join(f"        {json.dumps(x)},\n" for x in made.symbols) + "    ]\n}\n"
    ties = []
    for family, functions in families.items():
        if not functions:
            continue
        out[f"{family}.blood"] = head.format(what=f"the functions of the part \"{family}\"") + "\n" + "\n\n".join(f.text for f in functions) + "\n"
        parts = [functions[i:i + 60] for i in range(0, len(functions), 60)]
        text = []
        for i, some in enumerate(parts):
            arms = "\n".join(f'        "{f.m.name}" => {{\n' + "\n".join("            " + x for x in f.binding) + "\n        }" for f in some)
            text.append(f"priv fn {family}_tied_{i + 1}(function: str, mut f: Frame) -> bool {{\n    match function {{\n{arms}\n        _ => return false\n    }}\n    true\n}}")
            ties.append(f"{family}_tied_{i + 1}")
        out[f"{family}_tied.blood"] = head.format(what=f"how the general comparer calls the functions of the part \"{family}\"") + "\n" + "\n\n".join(text) + "\n"
    out["tied.blood"] = head.format(what="which function answers a frame") + "\npriv fn tied(function: str, mut f: Frame) -> bool {\n    " + "\n        || ".join(f"{t}(function, mut f)" for t in ties) + "\n}\n"
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("families", nargs="+")
    parser.add_argument("--only", default="")
    parser.add_argument("--why", action="store_true")
    args = parser.parse_args()
    image.PROGRAM = image.PROGRAM.with_name("ShooterGame.exe")
    engine_calls.NAMES_READY = 0x4BF2DB9
    made = Made(Reader(Program(image.Ark())))
    asked = set()
    for file in (ROOT / "client-answers" / "answers").glob("native-*.tsv"):
        with file.open() as lines:
            asked.update(line[2:].split("\t")[0] for line in lines if line.startswith("# "))
    families, count = {}, 0
    for family in args.families:
        names = [c[1] for line in (ROOT / "ark-client-list" / "stock.tsv").read_text().splitlines()
                 if (c := line.split("\t"))[0] == family and not c[2] and c[1] in asked and args.only in c[1]]
        first = len(made.functions)
        for name in sorted(names):
            many = len(made.reader.p.variants(name))
            for one in [name] if many == 1 else [f"{name}#{i + 1}" for i in range(many)]:
                made.add(one)
        families[family] = made.functions[first:]
        count += len(names)
        print(f"{family}: {len(families[family])} of {len(names)} read whole")
    if args.why:
        said = Counter(re.sub(r"^(calls|reads the global|goes on in) .*", r"\1 ..", w) for w in made.why.values())
        for why, n in said.most_common(40):
            print(n, why)
    if not args.only:
        OUT.mkdir(exist_ok=True)
        for name, text in package(made, families).items():
            (OUT / name).write_text(text)
    else:
        for f in made.functions:
            print(f.text)
            print("\n".join(f.binding))
        print(made.why)


if __name__ == "__main__":
    main()

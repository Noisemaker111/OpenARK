"""Writes Blood for the functions of ARK whose machine code `native_meaning.py` can read whole.

    python stock-answers/native_blood.py <family>... [--only TEXT] [--why]

One file for each family of `ark-client-list/stock.tsv` in `blood-ark-client/functions/`: a struct for every class with the fields
these functions touch, each function as a function on that struct, and the binding the general comparer calls. A function
that cannot be read whole is left out and named by `--why`: nothing here is guessed and nothing holds an answer.
"""
import argparse
from functools import lru_cache
import hashlib
import os
from collections import Counter, defaultdict, deque
import json
from pathlib import Path
from types import SimpleNamespace
import re
import struct
import sys

import ark_image as image
import engine_calls
from ark_image import BASE, STACK, STACK_SIZE, Unanswered
from native_meaning import FIRST_NODES, Leaf, Loop, Node, NotPlain, Reader, ONE, ZERO, const, is_const, ite, native_flow, no, node, same
from native_program import Program
from script_questions import quoted

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "blood-ark-client" / "functions"
RESERVED = {"self", "in", "is", "if", "else", "for", "while", "loop", "match", "fn", "let", "pub", "priv", "struct", "enum", "type", "move", "mut",
            "return", "break", "continue", "true", "false", "where", "view", "test", "fail", "fails", "needs", "provide", "defer", "const", "trait",
            "impl", "namespace", "linear", "layer", "service", "try", "catch", "fork", "assert", "requires", "ensures", "as", "this", "heard", "and", "or", "not", "dyn", "use", "import", "yield", "await", "async", "spawn", "region", "copy", "extern", "static", "module", "errdefer", "Self", "none", "some", "dbg"}
FLOATS = {"fadd", "fsub", "fmul", "fdiv", "fsqrt", "fneg", "fabs", "fround", "from_int", "resize", "math"}
# What every question is asked in: the engine and the world of its level, under the names the frame gives them.
STANDS = (".GEngine", ".GWorld.World")
SIGNED = {"i8": 8, "i16": 16, "i32": 32, "i64": 64}
SKIP_NAME_OPS = frozenset(("leaf", "const", "ptr", "ext", "cat", "not", "unk", "unseen", "var", "class", "function", "property", "struct", "struct_ops", "child", "property_class", "gmalloc", "block", "named", "pair", "sext"))


def turned(text, was, now):
    """A number of one kind as another. Blood has no turning of a kind into itself."""
    return text if was == now else f"{text}.to_{now}()"


_RE_NON_ALNUM = re.compile(r"[^0-9A-Za-z]+")
_RE_CAMEL_1 = re.compile(r"([a-z0-9])([A-Z])")
_RE_CAMEL_2 = re.compile(r"([A-Z]+)([A-Z][a-z])")
_RE_MULTI_UNDER = re.compile(r"_+")


@lru_cache(maxsize=None)
def snake(text):
    text = _RE_NON_ALNUM.sub("_", text)
    text = _RE_CAMEL_1.sub(r"\1_\2", text)
    text = _RE_CAMEL_2.sub(r"\1_\2", text)
    text = _RE_MULTI_UNDER.sub("_", text).strip("_").lower()
    text = "n" + text if text[:1].isdigit() else text or "value"
    return text + "_" if text in RESERVED else text


@lru_cache(maxsize=None)
def camel(text):
    text = _RE_NON_ALNUM.sub("_", text).strip("_")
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
        if (n, "s") in self.named and n.w == w:
            return f"{self.named[n, 's']}.to_{t}()"
        if (n, "f") in self.named and n.w in (32, 64):
            return f"std.f{n.w}.to_bits({self.named[n, 'f']})"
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
        if op == "text":
            return f"{self.fn.text_id(n.a[0])}u64"
        if op == "name_text":
            return self.name(n.a[0])
        if op == "named":
            return self.fn.made.own_name(*n.a)
        if op == "class":
            return f"ark_place(5, {self.fn.made.classes.setdefault(n.a[0], len(self.fn.made.classes))})"
        if op == "function":
            return f"ark_place(3, {self.fn.made.symbols.setdefault(self.fn.event(n), len(self.fn.made.symbols))})"
        if op == "var":
            name, kind = self.fn.variable(n)
            return f"std.{kind}.to_bits({name})" if kind[0] == "f" else name
        if op == "elem":
            k, text = n.a[2].kind, self.fn.element(self, n)
            return f"std.{k}.to_bits({text})" if k in ("f32", "f64") else turned(text, blood_kind(n.a[2]), t)
        if op == "table":
            off, stride, length, idx = n.a
            return f"{self.fn.rdata_table(off, stride, length, n.w)}({self.u(idx)})"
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
            v = f"{self.s(n)}.to_{t}()"
            return v if n.w == w else f"({v} & {(1 << n.w) - 1:#x}{t})"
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
        if op == "umulh":
            return f"ark_umulh({self.u(n.a[0])}, {self.u(n.a[1])})"
        if op in ("bsr", "bsf"):
            return turned(f"ark_{op}({turned(self.u(n.a[0]), t, 'u64')})", "u64", t)
        if op in ("sar", "sdiv", "srem", "smulh", "to_int"):
            return f"{self.s(n)}.to_{t}()"
        if n.w in (32, 64) and op in ("fadd", "fsub", "fmul", "fdiv", "fsqrt", "fneg", "fabs", "from_int", "resize", "math"):
            return f"std.f{n.w}.to_bits({self.f(n)})"
        raise NotPlain("no Blood for " + op)

    def s(self, n):
        return self.named_or(n, "s", lambda: self._s(n))

    def _s(self, n):
        w = wide(n.w)
        t, op = f"i{w}", n.op
        if (n, "u") in self.named and n.w == w:
            return f"{self.named[n, 'u']}.to_{t}()"
        if op == "const":
            v = n.a[0] - (1 << n.w) if n.a[0] >> (n.w - 1) else n.a[0]
            return f"({v}{t})" if v < 0 else f"{v}{t}"
        if op == "leaf" and n.a[1].kind == t:
            return self.leaf(n)
        if op == "elem" and n.a[2].kind == t:
            return self.fn.element(self, n)
        if op == "ite":
            return f"(if {self.b(n.a[0])} {{ {self.s(n.a[1])} }} else {{ {self.s(n.a[2])} }})"
        if op in ("add", "sub", "mul") and n.w == w:
            return f"{self.s(n.a[0])}.wrapping_{op}({self.s(n.a[1])})"
        if op == "sar":
            return f"({self.s(n.a[0])} >> {self.u(n.a[1])}.to_{t}())"
        if op in ("sdiv", "srem"):
            return turned(f"ark_signed_{'divide' if op == 'sdiv' else 'remainder'}({turned(self.s(n.a[0]), t, 'i64')}, {turned(self.s(n.a[1]), t, 'i64')})", "i64", t)
        if op == "smulh":
            return f"ark_smulh({self.s(n.a[0])}, {self.s(n.a[1])})"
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
        if (n, "u") in self.named and n.w in (32, 64):
            return f"std.{t}.from_bits({self.named[n, 'u']})"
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
        if op == "elem" and n.a[2].kind == t:
            return self.fn.element(self, n)
        if op == "var" and self.fn.variable(n)[1] == t:
            return self.fn.variable(n)[0]
        if op == "ite":
            return f"(if {self.b(n.a[0])} {{ {self.f(n.a[1])} }} else {{ {self.f(n.a[2])} }})"
        if op in ("fadd", "fsub", "fmul", "fdiv"):
            return f"({self.f(n.a[0])} {dict(fadd='+', fsub='-', fmul='*', fdiv='/')[op]} {self.f(n.a[1])})"
        if op == "math":
            name, *args = n.a
            if name == "fmod":
                return f"({self.f(args[0])} % {self.f(args[1])})"
            return f"std.f{n.w}.{dict(log='ln').get(name, name)}(" + ", ".join(self.f(x) for x in args) + ")"
        if op == "fsqrt":
            return f"std.{t}.sqrt({self.f(n.a[0])})"
        if op == "fround":
            return f"std.{t}.round_ties_even({self.f(n.a[0])})"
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
        if op == "elem":
            return self.fn.element(self, n)
        if op == "var":
            return self.fn.variable(n)[0]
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
        if op in ("ult", "slt") and (self.of_a_name(n.a[0]) or self.of_a_name(n.a[1])):
            raise NotPlain("asks which name comes first")
        if op == "ult":
            return f"({self.u(n.a[0])} < {self.u(n.a[1])})"
        if op == "slt":
            return f"({self.s(n.a[0])} < {self.s(n.a[1])})"
        if op in ("feq", "flt", "fle"):
            return f"({self.f(n.a[0])} {dict(feq='==', flt='<', fle='<=')[op]} {self.f(n.a[1])})"
        if op == "isa":
            return f'heard.is_a({self.u(n.a[0])}, "{quoted(n.a[1])}")'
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

    def of_a_name(self, n):
        """Whether this is a name, or the half of it that says which text it is."""
        if n.op == "ext" and n.a[1] == 0 and n.w == 32:
            n = n.a[0]
        return n.op == "named" or n.op in ("leaf", "elem") and n.a[-1].kind == "name"

    def name(self, n):
        """A name. ARK's own code says its built-in ones by number."""
        if n.op == "ite":
            return f"(if {self.b(n.a[0])} {{ {self.name(n.a[1])} }} else {{ {self.name(n.a[2])} }})"
        if n.op != "const" or not n.a[0] & 0xffffffff:
            return self.u(n)
        text = self.fn.made.built_in.get(n.a[0] & 0xffffffff)
        if text is None:
            raise NotPlain("a number for a name nobody knows")
        return self.fn.made.own_name(text, n.a[0] >> 32, n.w)

    def compare(self, n, sign):
        a, b = n.a
        if self.of_a_name(a) or self.of_a_name(b):
            return f"({self.name(a)} {sign} {self.name(b)})"
        signed = any(x.op == "leaf" and x.a[1].kind in SIGNED for x in (a, b)) and a.w == wide(a.w)
        view = self.s if signed else self.u
        return f"({view(a)} {sign} {view(b)})"

    def as_kind(self, n, leaf):
        k = leaf.kind
        if k == "bool":
            return self.b(n if n.w == 1 else no(same(n, const(0, n.w))))
        if k in SIGNED:
            return self.s(n)
        if k in ("f32", "f64"):
            return self.f(n)
        return self.name(n) if k == "name" else self.u(n)


def blood_kind(leaf):
    k = leaf.kind
    if k.startswith("Vec<"):
        return k
    if k in ("obj", "name", "data"):
        return "u64"
    return f"u{wide(leaf.width)}" if k.startswith("bits") else k


def nothing(kind):
    return "[]" if kind[0] == "V" else "false" if kind == "bool" else "0.0" if kind[0] == "f" else "0"


def a_place(n, seen=()):
    """Whether this is a place in memory: one that was handed over, one of the program's own, or none."""
    if n in seen:
        return True
    if n.op == "ite":
        return a_place(n.a[1], seen) and a_place(n.a[2], seen)
    if n.op in ("leaf", "elem"):
        return n.a[-1].kind in ("obj", "data") or n.w == 64
    if n.op == "var":
        loop = n.a[0]
        return n.w == 64 and all(a_place(x, (*seen, n)) for x in (loop.first.get(n), loop.next.get(n)) if x is not None)
    return n.op in ("ptr", "class", "text", "name_text") or n.op == "const" and (n.a[0] == 0 or BASE <= n.a[0] < image.TRAPS) or n.op == "add" and a_place(n.a[0], seen)


def simple(leaf):
    return leaf.paths == ("",)


def compact_calls(calls):
    """Factor identical call sequences on mutually exclusive paths.

    If both paths issue the same calls under different tests, select the
    test first. Keep order and multiplicity within a path. Loops and list
    writes carry state and are never moved across a branch.
    """
    def trace_only(seq):
        return all(len(c) == 2 or len(c) == 3 and trace_only(c[1]) and trace_only(c[2]) for c in seq)

    def guarded(seq):
        if len(seq) == 1 and len(seq[0]) == 3:
            condition, left, right = seq[0]
            if not right:
                return condition, left
            if not left:
                return no(condition), right
        return (ONE if seq else ZERO), seq

    out = []
    for call in calls:
        if len(call) != 3:
            out.append(call)
            continue
        test, yes, other = call
        left, right = compact_calls(yes), compact_calls(other)
        a, on = guarded(left)
        b, off = guarded(right)
        if (not test.hole and not a.hole and not b.hole and (on == off or not on or not off)
                and trace_only(on or off)):
            condition = ite(test, a, b)
            if is_const(condition, 1):
                out.extend(on or off)
            elif not is_const(condition, 0):
                out.append((condition, on or off, ()))
        else:
            out.append((test, left, right))
    return tuple(out)


class Function:
    """One function as Blood text, and what the comparer must hand it and take back."""

    def __init__(self, made, m):
        self.made, self.m = made, m
        self.method = snake(re.sub(r"^~", "destroy_", m.name.rsplit("::", 1)[-1].replace("#", " ")))
        self.old, self.touched, self.embedded = {}, defaultdict(dict), set()
        self.nested = (any("[]" in holder or holder in m.lists for holder, _ in m.lists.values())
                       or len({m.kinds[b] for b in m.lists if b in m.kinds}) > 1)
        self.row_types = {}
        self.texts = []
        self.text = self.write()

    def oversized(self):
        return self.text.count("if ") > 700 or self.text.count("\n") > 2500 or self.text.count("let ") > 900 or len(self.variables) > 100

    def base_name(self, base):
        if base == "this":
            return base
        return snake("every " + base[1:]) if base[0] == "*" else snake(base.replace("*", " at ").replace("[]", " each "))

    def place(self, base, leaf):
        """Where a value lies: a field of `this`, of an argument, or of what one of them points at."""
        self.touched[base][leaf] = True
        if (base, leaf) in self.old:
            return self.old[base, leaf]
        return self.spot(base, leaf)

    def spot(self, base, leaf):
        return self.base_name(base) if simple(leaf) else f"{self.base_name(base)}.{self.made.field(self.m.kinds[base], leaf)}"

    def rdata_table(self, off, stride, length, w):
        key = (off, stride, length, w)
        if key not in self.made.rdata_tables:
            self.made.rdata_tables[key] = f"ark_table_{off - BASE:x}_{stride}_{length}_{w}"
        return self.made.rdata_tables[key]

    def symbol(self, n):
        """The address of something of the program's own, by its name."""
        try:
            name = self.made.reader.a.name_of(n.a[0])
        except (KeyError, ValueError):
            raise NotPlain("gives an address without a name") from None
        return f"ark_place(3, {self.made.symbols.setdefault(quoted(name), len(self.made.symbols))})"

    def text_id(self, s):
        if s not in self.texts:
            self.texts.append(s)
        return self.texts.index(s)

    def pointer(self, n):
        base, off = n.a
        if base == "stack":
            return f"ark_place(4, {off})"
        if base.startswith("heap"):
            return f"ark_place(6, {off})"
        if off < 0:
            raise NotPlain("gives a place before what it was handed")
        if base in ("this", "result") or re.fullmatch(r"arg\d+", base):
            who = {"this": 1, "result": 2}.get(base) or 16 + int(base[3:])
            return f"ark_place({who}, {off})"
        raise NotPlain("gives a place on the stack")

    def variable(self, n):
        """The name and the kind of what a loop carries."""
        if n not in self.variables:
            loop, place = n.a[0], n.a[1]
            hint = "round" if place == "round" else "way" if place == "way" else \
                snake(place[1][1].paths[0]) if place[0] == "mem" and place[1][1].paths[0] else "x"
            taken = {name for name, _ in self.variables.values()}
            name = next(x for k in range(1, 999) if (x := f"{hint}{k}") not in taken)
            kind = "bool" if n.w == 1 else f"f{n.w}" if n.w in (32, 64) and self.is_float(n, set()) else f"u{wide(n.w)}"
            self.variables[n] = name, kind
        return self.variables[n]

    def is_float(self, n, seen):
        if n in seen:
            return False
        seen.add(n)
        if n.op in FLOATS:
            return True
        if n.op in ("leaf", "elem"):
            return n.a[-1].kind in ("f32", "f64")
        if n.op == "ite":
            return self.is_float(n.a[1], seen) or self.is_float(n.a[2], seen)
        if n.op == "var":
            loop = n.a[0]
            return any(x is not None and self.is_float(x, seen) for x in (loop.first.get(n), loop.next.get(n)))
        return False

    def struct_of(self, base):
        """The Blood type of the things a list or a table holds."""
        kind = self.m.kinds[base]
        if one := self.one(kind):
            return blood_kind(one)
        self.made.use(kind)
        return camel(kind)

    def one_of(self, w, base, index):
        """One thing out of a list or a table, or an empty one where it has none such."""
        kind = self.struct_of(base)
        none = f"{kind} {{}}" if kind[0].isupper() else "false" if kind == "bool" else f"0.0{kind}" if kind[0] == "f" else f"0{kind}"
        prefix = base[:base.rindex("[]") + 2] if "[]" in base else ""
        if (base in self.m.lists and self.m.lists[base][0] in self.m.kinds) or (prefix in self.m.lists and index.op == "pair" and self.m.lists[prefix][0] in self.m.kinds):
            suffix = "" if base in self.m.lists else base[len(prefix):]
            holder, held = self.m.lists[base if base in self.m.lists else prefix]
            if suffix:
                self.embedded.add(base)
            field = Leaf(held.at, 0, f"Vec<{kind}>", (held.paths[0].replace("#data", "") + "[]" + suffix,), base)
            self.touched[holder][field] = True
            whose = self.base_name(holder)
            if index.op == "pair":
                which, index = index.a
                whose = self.one_of(w, holder, which)
            row = f"{whose}.{self.made.field(self.m.kinds[holder], field)}"
        elif base[0] == "*":
            return f"({self.base_name(base)}.lookup({w.u(index)}) ?? {none})"
        else:
            row = self.base_name(base)
        if self.nested:
            # Keep generic Vec instantiations out of deeply nested expressions.
            # Blood 0.0.19 otherwise rejects the mixed element types during codegen.
            self.row_types[kind] = none
            return f"ark_row_{kind}({row}, {w.u(index)})"
        return f"({row}.get_cloned({w.u(index)}) ?? {none})"

    def element(self, w, n):
        base, index, leaf = n.a
        self.touched[base][leaf] = True
        kind = self.struct_of(base)
        text = self.one_of(w, base, index)
        return text if simple(leaf) else f"{text}.{self.made.field(self.m.kinds[base], leaf)}"

    def write(self):
        m = self.m
        self.variables = {}
        w = Writer(self)
        # What nobody wrote stays as our own result begins, which is nothing: ARK leaves whatever lay there.
        blank = {k for k, v in m.writes.items() if k[0] == "result" and v.op == "unk" and v.a and v.a[0] != "xor"} if m.result else set()
        writes = {k: v for k, v in m.writes.items() if k not in blank}
        for (base, leaf), v in list(writes.items()):
            if base == "result" and v.op in ("text", "name_len"):
                del writes[base, leaf]
                continue
            if v.op == "unk" or leaf.kind == "clash":
                raise NotPlain("leaves something undefined in " + (leaf.paths[0] or base))
            if leaf.kind in ("obj", "data") and not a_place(v):
                raise NotPlain("makes a place out of numbers")
        others = {k: v for k, v in writes.items() if isinstance(k[0], tuple)}
        writes = {k: v for k, v in writes.items() if k not in others}
        finals = list(writes.values()) + list(others.values()) + [k[0][1] for k in others] + ([m.gives] if m.gives is not None else [])
        uses, order, level, live = Counter(), [], {}, {}

        def roots(told):
            for c in told:
                if len(c) == 3:
                    yield c[0]
                    yield from roots(c[1])
                    yield from roots(c[2])
                elif len(c) == 2:
                    for _, v in c[1]:
                        yield v
                elif len(c) == 4 and c[0] == "zero":
                    yield c[2]
                    yield c[3]
                elif len(c) == 5 and c[0] == "put":
                    yield c[2]
                    yield c[4]
                elif len(c) == 5 and c[0] == "move":
                    yield c[2]
                    yield c[3]
                    yield c[4]
                elif len(c) == 6 and c[0] == "copy":
                    yield c[2]
                    yield c[4]
                    yield c[5]

        def loops(told):
            for c in told:
                if len(c) == 3:
                    yield from loops(c[1])
                    yield from loops(c[2])
                elif len(c) == 1:
                    yield c[0]
                    yield from loops(c[0].calls)

        def speaks(told):
            return any(len(c) in (2, 4, 5, 6) or len(c) == 3 and (speaks(c[1]) or speaks(c[2])) or len(c) == 1 and speaks(c[0].calls) for c in told)

        def puts(told):
            for c in told:
                if len(c) == 5 and c[0] == "put":
                    yield c[1], c[3]
                elif len(c) in (4, 5, 6) and c[0] in ("move", "zero", "copy"):
                    leaves = self.made.places.of(m.kinds[c[1]])
                    if not leaves or len(leaves) > 16 or any(x.kind == "clash" for x in leaves):
                        raise NotPlain("moves a complex list element")
                    for leaf in leaves:
                        yield c[1], leaf
                elif len(c) == 3:
                    yield from puts(c[1])
                    yield from puts(c[2])
                elif len(c) == 1:
                    yield from puts(c[0].calls)

        def has_heard(told):
            return any(len(c) == 2 or len(c) == 3 and (has_heard(c[1]) or has_heard(c[2])) or len(c) == 1 and has_heard(c[0].calls) for c in told)
        todo = deque(finals)
        todo.extend(roots(m.calls))

        def wake(loop):
            if loop not in live:
                live[loop] = set()
                todo.extend(loop.ends)
                todo.extend(roots(loop.calls))
        for loop in loops(m.calls):
            if speaks(loop.calls):
                wake(loop)

        def walk(n):
            uses[n] += 1
            if uses[n] > 1:
                return
            some = frozenset()
            for x in n.a:
                if type(x) is Node:
                    walk(x)
                    some |= level[x]
            if n.op == "var":
                loop = n.a[0]
                some |= {loop}
                wake(loop)
                if n.a[1] != "way":
                    live[loop].add(n)
                    todo.extend((loop.first[n], loop.next[n]))
            level[n] = some
            order.append(n)
        while todo:
            walk(todo.popleft())
        lines = []
        # A field that is read by another write or the return value keeps what it held in a name of its own.
        # Everything in `told` (including loops) and `put_back` runs before `effects` mutates any field.
        later_reads = defaultdict(set)
        def mark_reads(root, tag):
            stack, seen = [root], set()
            while stack:
                n = stack.pop()
                if n in seen:
                    continue
                seen.add(n)
                if n.op == "leaf":
                    later_reads[n.a].add(tag)
                for x in n.a:
                    if type(x) is Node:
                        stack.append(x)
        for k, v in writes.items():
            mark_reads(v, k)
        if m.gives is not None:
            mark_reads(m.gives, "gives")
        for (base, leaf), v in sorted(writes.items(), key=lambda x: (x[0][0], x[0][1].at)):
            if base != "result" and any(tag != (base, leaf) for tag in later_reads.get((base, leaf), ())):
                was = "was_" + (self.made.field(m.kinds[base], leaf) if not simple(leaf) else self.base_name(base))
                k = 2
                while was in self.old.values():
                    was, k = f"{was}_{k}", k + 1
                lines.append(f"let {was} = {self.place(base, leaf)}")
                self.old[base, leaf] = was
        self.lets = 0
        # A long chain of conditions is told in steps: Blood reads no line of any depth.
        deep, steps = {}, set()
        for n in order:
            deep[n] = 1 + max((deep.get(x, 0) for x in n.a if hasattr(x, "op")), default=0)
            if n.w == 1 and deep[n] > 24 and n.op in ("both", "either", "ite"):
                steps.add(n)
                deep[n] = 1

        def view(n):
            return "b" if n.w == 1 else "f" if n.op in FLOATS or n.op == "elem" and n.a[2].kind in ("f32", "f64") or n.op == "ite" and self.is_float(n, set()) else \
                "s" if n.op in ("sdiv", "srem", "smulh", "sar", "sext", "to_int") or n.op == "elem" and n.a[2].kind in SIGNED else "u"

        def reach(told, ends):
            """Everything those statements and values need, with what their loops do inside."""
            seen, stack = set(), list(ends)
            stack.extend(roots(told))
            for loop in loops(told):
                if loop in live:
                    stack.extend(loop.ends)
                    stack.extend(roots(loop.calls))
                    for v in live[loop]:
                        stack.append(loop.first[v])
                        stack.append(loop.next[v])
            while stack:
                n = stack.pop()
                if n not in seen:
                    seen.add(n)
                    for x in n.a:
                        if type(x) is Node:
                            stack.append(x)
            return seen

        temp_cache = {}
        def has_temp(n):
            if n.w != 64:
                return False
            if n in temp_cache:
                return temp_cache[n]
            res = n.op == "ptr" and (n.a[0] == "stack" or n.a[0].startswith("heap")) or (
                n.op in ("ite", "add") and any(type(x) is Node and has_temp(x) for x in n.a))
            temp_cache[n] = res
            return res

        base_cands = []
        base_cands_set = set()
        order_idx = {}
        elem_by_base = defaultdict(list)
        for idx, n in enumerate(order):
            order_idx[n] = idx
            if n.op in SKIP_NAME_OPS or has_temp(n):
                continue
            if uses[n] > 1 or n in steps:
                base_cands.append(n)
                base_cands_set.add(n)
            elif n.op == "elem":
                elem_by_base[n.a[0]].append(n)

        def block(told, ends, known):
            """Statements in ARK's order, each value that is needed twice named as soon as it is known."""
            out = []
            put_bases = {b for b, _ in puts(told)}
            extra_elems = []
            for b in put_bases:
                if b in elem_by_base:
                    extra_elems.extend(elem_by_base[b])
            if extra_elems:
                cands = sorted([*base_cands, *extra_elems], key=order_idx.__getitem__)
            else:
                cands = base_cands

            def name_some(rest):
                if not cands:
                    return
                near = reach(rest, ends)
                for n in cands:
                    if n in near and (not level[n] or level[n] <= known):
                        vn = view(n)
                        if (n, vn) not in w.named:
                            text = getattr(w, vn)(n)
                            self.lets += 1
                            out.append(f"let v{self.lets} = {bare(text)}")
                            w.named[n, vn] = f"v{self.lets}"
            name_some(told)
            for k, c in enumerate(told):
                if len(c) == 1:
                    if c[0] not in live:
                        continue
                    out.extend(self.round(w, c[0], live[c[0]], block, known))
                    known = known | {c[0]}
                    name_some(told[k + 1:])
                elif len(c) == 3:
                    kept = dict(w.named)
                    yes = block(c[1], [], known)
                    w.named = dict(kept)
                    other = block(c[2], [], known)
                    w.named = kept
                    out.extend(self.either(w, c[0], yes, other))
                    inner = {x for x in loops((c,)) if x in live}
                    if inner:
                        known = known | inner
                        name_some(told[k + 1:])
                elif len(c) == 4 and c[0] == "zero":
                    _, base, dst, count = c
                    d_arg = (bare(w.u(dst.a[0])), bare(w.u(dst.a[1]))) if dst.op == "pair" else bare(w.u(dst))
                    out += self.zero_in(base, d_arg, bare(w.u(count)))
                elif len(c) == 5 and c[0] == "put":
                    _, base, idx, leaf, val = c
                    if val.op == "unk" or leaf.kind == "clash":
                        raise NotPlain("leaves something undefined in " + (leaf.paths[0] or base))
                    if leaf.kind in ("obj", "data") and not a_place(val):
                        raise NotPlain("makes a place out of numbers")
                    which = (bare(w.u(idx.a[0])), bare(w.u(idx.a[1]))) if idx.op == "pair" else bare(w.u(idx))
                    out += self.put_into(base, leaf, which, bare(w.as_kind(val, leaf)))
                elif len(c) == 5 and c[0] == "move":
                    _, base, dst, src, count = c
                    d_arg = (bare(w.u(dst.a[0])), bare(w.u(dst.a[1]))) if dst.op == "pair" else bare(w.u(dst))
                    s_arg = (bare(w.u(src.a[0])), bare(w.u(src.a[1]))) if src.op == "pair" else bare(w.u(src))
                    out += self.move_in(base, d_arg, s_arg, bare(w.u(count)))
                elif len(c) == 6 and c[0] == "copy":
                    _, dst_base, dst, src_base, src, count = c
                    d_arg = (bare(w.u(dst.a[0])), bare(w.u(dst.a[1]))) if dst.op == "pair" else bare(w.u(dst))
                    s_arg = (bare(w.u(src.a[0])), bare(w.u(src.a[1]))) if src.op == "pair" else bare(w.u(src))
                    out += self.copy_in(dst_base, d_arg, src_base, s_arg, bare(w.u(count)))
                else:
                    out.append(self.heard(w, *c))
            return out
        told = block(m.calls, finals, frozenset())
        for n, (name, kind) in self.variables.items():
            lines.append(f"let {name}: {kind} = {nothing(kind)}")
        lines.extend(told)
        result = {leaf: v for (base, leaf), v in writes.items() if base == "result"}
        # What it leaves in things others point at is worked out before anything is put: each value is of the state it found.
        put_back = []
        for i, (((base, index), leaf), v) in enumerate(others.items()):
            if index.op == "pair":
                lines.append(f"let which{i + 1}_a = {bare(w.u(index.a[0]))}")
                lines.append(f"let which{i + 1}_b = {bare(w.u(index.a[1]))}")
                lines.append(f"let left{i + 1} = {bare(w.as_kind(v, leaf))}")
                put_back += self.put_into(base, leaf, (f"which{i + 1}_a", f"which{i + 1}_b"), f"left{i + 1}")
            else:
                lines.append(f"let which{i + 1} = {bare(w.u(index))}")
                lines.append(f"let left{i + 1} = {bare(w.as_kind(v, leaf))}")
                put_back += self.put_into(base, leaf, f"which{i + 1}", f"left{i + 1}")
        lines.extend(self.effects(w, {k: v for k, v in writes.items() if k[0] != "result"}))
        self.gives = None
        if m.result:
            kind = m.result
            leaves = [x for x in self.made.places.of(kind) if x.width]
            if any(x.kind == "clash" for x in leaves):
                raise NotPlain("gives a type of several faces")
            if not result:
                raise NotPlain("leaves its result undefined")
            if left := [x.paths[0].lstrip(".") for x in leaves if x not in result]:
                if len(leaves) == 1:
                    raise NotPlain("leaves its result undefined")
                self.made.reader.assumed.add("nobody reads what ARK leaves unwritten in the result, here nothing: " + ", ".join(left))
            leaves = [x for x in leaves if x in result]
            for x in leaves:
                self.touched["result"][x] = True
            if len(leaves) == 1 and not left and simple(leaves[0]):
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
        if put_back:
            if self.gives is not None:
                lines[-1] = f"let given = {lines[-1]}"
                put_back.append("given")
            lines += put_back
        self.loop_puts = list(dict.fromkeys(puts(m.calls)))
        params = []
        self.params = []
        def root_owner(b):
            while b in m.lists and m.lists[b][0] in m.kinds:
                b = m.lists[b][0]
            return b

        order = (["this"] if m.sig.member else []) + [f"arg{i}" for i in range(len(m.sig.params))]
        for base in [*order, *sorted(b for b in self.touched if b not in order and b != "result" and (b not in m.lists or m.lists[b][0] not in m.kinds) and b not in self.embedded)]:
            changed = any(b == base for b, _ in writes) or any(b == base or root_owner(b) == base for (b, _), _ in others) \
                or any(b == base or root_owner(b) == base for b, _ in self.loop_puts)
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
            if base[0] == "*":
                kind = f"Map<u64, {self.struct_of(base)}>"
            elif "[]" in base:
                kind = f"Vec<{self.struct_of(base)}>"
            params.append(f"{'mut ' if changed else ''}{name}: {kind}")
            self.params.append((base, name, kind, changed))
        self.calls = has_heard(m.calls) or any("heard." in x for x in lines)
        if self.calls:
            params.append("mut heard: Heard")
        body = "\n".join("    " + x for x in lines)
        self.body = body
        owner = camel(m.kind) if m.sig.member else camel(m.name.rsplit("::", 1)[0]) if "::" in m.name else ""
        self.owner = owner
        self.method = self.made.method(owner, self.method, m.name)
        self.full = f"{owner}.{self.method}" if owner else self.method
        if owner:
            self.made.types.setdefault(owner, m.kind if m.sig.member else m.name.rsplit("::", 1)[0])
        told = "".join(f"/// Holds where {x}.\n" for x in sorted(self.made.reader.assumed))
        head = f"/// @derived {image.PROGRAM.name} {m.name}\n{told}pub fn {self.full}({', '.join(params)})" + (f" -> {self.gives}" if self.gives else "")
        return head + (" {\n" + body + "\n}" if body else " {}")

    def one(self, kind):
        leaves = self.made.places.of(kind)
        return leaves[0] if len(leaves) == 1 and simple(leaves[0]) and leaves[0].kind != "clash" else None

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

    def put_into(self, base, leaf, which, value):
        """One value put into a thing out of a table or a list, where it holds such a one."""
        self.touched[base][leaf] = True
        field = "" if simple(leaf) else "." + self.made.field(self.m.kinds[base], leaf)
        if isinstance(which, tuple):
            outer_idx, inner_idx = which
            holder, held = self.m.lists[base]
            row = Leaf(held.at, 0, f"Vec<{self.struct_of(base)}>", (held.paths[0].replace("#data", "") + "[]",), base)
            self.touched[holder][row] = True
            inner_field = self.made.field(self.m.kinds[holder], row)
            if holder in self.m.lists:
                top, top_held = self.m.lists[holder]
                top_row = Leaf(top_held.at, 0, f"Vec<{self.struct_of(holder)}>", (top_held.paths[0].replace("#data", "") + "[]",), holder)
                self.touched[top][top_row] = True
                outer = f"{self.base_name(top)}.{self.made.field(self.m.kinds[top], top_row)}"
                return [f"if {outer_idx} < {outer}.len() && {inner_idx} < {outer}[{outer_idx}].{inner_field}.len() {{ {outer}[{outer_idx}].{inner_field}[{inner_idx}]{field} = {value} }}"]
            if holder[0] == "*":
                outer = self.base_name(holder)
                return [
                    f"if {outer}.lookup({outer_idx}) is .Some(found) {{",
                    "    let thing = found.clone()",
                    f"    if {inner_idx} < thing.{inner_field}.len() {{",
                    f"        thing.{inner_field}[{inner_idx}]{field} = {value}",
                    f"        {outer}.insert({outer_idx}, move thing)",
                    "    }",
                    "}",
                ]
            outer = self.base_name(holder)
            return [f"if {outer_idx} < {outer}.len() && {inner_idx} < {outer}[{outer_idx}].{inner_field}.len() {{ {outer}[{outer_idx}].{inner_field}[{inner_idx}]{field} = {value} }}"]
        if base in self.m.lists and self.m.lists[base][0] in self.m.kinds:
            holder, held = self.m.lists[base]
            row = Leaf(held.at, 0, f"Vec<{self.struct_of(base)}>", (held.paths[0].replace("#data", "") + "[]",), base)
            self.touched[holder][row] = True
            where = f"{self.base_name(holder)}.{self.made.field(self.m.kinds[holder], row)}"
        elif base[0] == "*":
            where = self.base_name(base)
            return [f"if {where}.lookup({which}) is .Some(found) {{", "    let thing = found.clone()", f"    thing{field} = {value}" if field else f"    thing = {value}", f"    {where}.insert({which}, move thing)", "}"]
        else:
            where = self.base_name(base)
        out = []
        if base in self.m.grown:
            kind = self.struct_of(base)
            none = f"{kind} {{}}" if kind[0].isupper() else "false" if kind == "bool" else f"0.0{kind}" if kind[0] == "f" else f"0{kind}"
            out.append(f"while {where}.len() <= {which} && {which} < 65536u64 {{ {where}.push({none}) }}")
        out.append(f"if {which} < {where}.len() {{ {where}[{which}]{field} = {value} }}")
        return out

    def list_expr(self, base, outer_idx=None):
        leaves = self.made.places.of(self.m.kinds[base])
        for leaf in leaves:
            self.touched[base][leaf] = True
        if outer_idx is not None:
            holder, held = self.m.lists[base]
            row = Leaf(held.at, 0, f"Vec<{self.struct_of(base)}>", (held.paths[0].replace("#data", "") + "[]",), base)
            self.touched[holder][row] = True
            inner_field = self.made.field(self.m.kinds[holder], row)
            if holder in self.m.lists and self.m.lists[holder][0] in self.m.kinds:
                top, top_held = self.m.lists[holder]
                top_row = Leaf(top_held.at, 0, f"Vec<{self.struct_of(holder)}>", (top_held.paths[0].replace("#data", "") + "[]",), holder)
                self.touched[top][top_row] = True
                outer = f"{self.base_name(top)}.{self.made.field(self.m.kinds[top], top_row)}"
            else:
                outer = self.base_name(holder)
            return f"{outer}[{outer_idx}].{inner_field}", leaves, f"{outer_idx} < {outer}.len()"
        if base in self.m.lists and self.m.lists[base][0] in self.m.kinds:
            holder, held = self.m.lists[base]
            row = Leaf(held.at, 0, f"Vec<{self.struct_of(base)}>", (held.paths[0].replace("#data", "") + "[]",), base)
            self.touched[holder][row] = True
            where = f"{self.base_name(holder)}.{self.made.field(self.m.kinds[holder], row)}"
        else:
            where = self.base_name(base)
        return where, leaves, None

    def zero_in(self, base, dst, count):
        """Zeroes `count` elements in a list starting at `dst` (`TArray::AddZeroed`/`SetNumZeroed`)."""
        self.moved = getattr(self, "moved", 0) + 1
        n = self.moved
        pre = []
        if isinstance(dst, tuple):
            pre.append(f"let mm_out_{n} = {dst[0]}")
            where, _, guard = self.list_expr(base, f"mm_out_{n}")
            dst = dst[1]
        else:
            where, _, guard = self.list_expr(base)
        kind = self.struct_of(base)
        none = f"{kind} {{}}" if kind[0].isupper() else "false" if kind == "bool" else f"0.0{kind}" if kind[0] == "f" else f"0{kind}"
        grow = [f"    while {where}.len() <= mm_dst_{n} + mm_i_{n} {{ {where}.push({none}) }}"] if base in self.m.grown else []
        body = [
            f"let mm_dst_{n} = {dst}",
            f"let mm_n_{n} = {count}",
            f"let mm_i_{n} = 0u64",
            f"while mm_i_{n} < mm_n_{n} && mm_dst_{n} + mm_i_{n} < 65536u64 {{",
            *grow,
            f"    if mm_dst_{n} + mm_i_{n} < {where}.len() {{ {where}[mm_dst_{n} + mm_i_{n}] = {none} }}",
            f"    mm_i_{n} += 1u64",
            "}",
        ]
        if guard:
            return [*pre, f"if {guard} {{", *("    " + x for x in body), "}"]
        return body

    def copy_in(self, dst_base, dst, src_base, src, count):
        """Copies `count` elements from `src_base[src..]` into `dst_base[dst..]`."""
        self.moved = getattr(self, "moved", 0) + 1
        n = self.moved
        pre, guards = [], []
        if isinstance(dst, tuple):
            pre.append(f"let mm_dout_{n} = {dst[0]}")
            dst_where, leaves, dg = self.list_expr(dst_base, f"mm_dout_{n}")
            if dg:
                guards.append(dg)
            dst = dst[1]
        else:
            dst_where, leaves, _ = self.list_expr(dst_base)
        if isinstance(src, tuple):
            pre.append(f"let mm_sout_{n} = {src[0]}")
            src_where, _, sg = self.list_expr(src_base, f"mm_sout_{n}")
            if sg:
                guards.append(sg)
            src = src[1]
        else:
            src_where, _, _ = self.list_expr(src_base)
        kind = self.struct_of(dst_base)
        none = f"{kind} {{}}" if kind[0].isupper() else "false" if kind == "bool" else f"0.0{kind}" if kind[0] == "f" else f"0{kind}"
        copy = "" if len(leaves) == 1 and simple(leaves[0]) else ".clone()"
        grow = [f"    while {dst_where}.len() <= mm_dst_{n} + mm_i_{n} {{ {dst_where}.push({none}) }}"] if dst_base in self.m.grown else []
        body = [
            f"let mm_dst_{n} = {dst}",
            f"let mm_src_{n} = {src}",
            f"let mm_n_{n} = {count}",
            f"let mm_i_{n} = 0u64",
            f"while mm_i_{n} < mm_n_{n} && mm_src_{n} + mm_i_{n} < {src_where}.len() && mm_dst_{n} + mm_i_{n} < 65536u64 {{",
            *grow,
            f"    if mm_dst_{n} + mm_i_{n} < {dst_where}.len() {{ {dst_where}[mm_dst_{n} + mm_i_{n}] = {src_where}[mm_src_{n} + mm_i_{n}]{copy} }}",
            f"    mm_i_{n} += 1u64",
            "}",
        ]
        if guards:
            return [*pre, f"if {' && '.join(guards)} {{", *("    " + x for x in body), "}"]
        return body

    def move_in(self, base, dst, src, count):
        """Shifts `count` elements within a list from `src` to `dst` (`TArray::RemoveAt`/`Insert`)."""
        self.moved = getattr(self, "moved", 0) + 1
        n = self.moved
        pre = []
        if isinstance(dst, tuple):
            pre.append(f"let mm_out_{n} = {dst[0]}")
            where, leaves, guard = self.list_expr(base, f"mm_out_{n}")
            dst = dst[1]
            src = src[1] if isinstance(src, tuple) else src
        else:
            where, leaves, guard = self.list_expr(base)
        copy = "" if len(leaves) == 1 and simple(leaves[0]) else ".clone()"
        body = [
            f"let mm_dst_{n} = {dst}",
            f"let mm_src_{n} = {src}",
            f"let mm_n_{n} = {count}",
            f"if mm_dst_{n} <= mm_src_{n} {{",
            f"    let mm_i_{n} = 0u64",
            f"    while mm_i_{n} < mm_n_{n} && mm_src_{n} + mm_i_{n} < {where}.len() && mm_dst_{n} + mm_i_{n} < {where}.len() {{",
            f"        {where}[mm_dst_{n} + mm_i_{n}] = {where}[mm_src_{n} + mm_i_{n}]{copy}",
            f"        mm_i_{n} += 1u64",
            "    }",
            "} else {",
            f"    let mm_i_{n} = mm_n_{n}",
            f"    while mm_i_{n} > 0u64 {{",
            f"        mm_i_{n} -= 1u64",
            f"        if mm_src_{n} + mm_i_{n} < {where}.len() && mm_dst_{n} + mm_i_{n} < {where}.len() {{",
            f"            {where}[mm_dst_{n} + mm_i_{n}] = {where}[mm_src_{n} + mm_i_{n}]{copy}",
            "        }",
            "    }",
            "}",
        ]
        if guard:
            return [*pre, f"if {guard} {{", *("    " + x for x in body), "}"]
        return body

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

    def either(self, w, c, yes, other):
        if yes:
            return [f"if {bare(w.b(c))} {{", *("    " + x for x in yes)] + (["} else {", *("    " + x for x in other)] if other else []) + ["}"]
        return [f"if {bare(w.b(no(c)))} {{", *("    " + x for x in other), "}"] if other else []

    def round(self, w, loop, carried, block, known):
        """A loop: first values, then round by round what it tells, whether it ends, and the next values."""
        carried = sorted(carried, key=lambda n: n.n)
        view = {n: {"b": "b", "f": "f"}.get(self.variable(n)[1][0], "u") for n in carried}
        out = [f"{self.variable(n)[0]} = {bare(getattr(w, view[n])(loop.first[n]))}" for n in carried]
        kept = dict(w.named)
        body = block(loop.calls, [*loop.ends, *(loop.next[n] for n in carried)], known | {loop})
        if len(loop.ends) == 1:
            body.append(f"if {bare(w.b(loop.ends[0]))} {{ break }}")
        else:
            way = self.variable(node("var", 8, loop, "way", 0))[0]
            body.append(f"{way} = " + " else ".join(f"if {bare(w.b(c))} {{ {k + 1}u8 }}" for k, c in enumerate(loop.ends)) + " else { 0u8 }")
            body.append(f"if {way} != 0u8 {{ break }}")
        moving = [n for n in carried if loop.next[n] is not n]
        for n in moving:
            if loop.next[n].op == "unk":
                raise NotPlain("carries something undefined")
        text = {n: bare(getattr(w, view[n])(loop.next[n])) for n in moving}
        if len(moving) == 1:
            body.append(f"{self.variable(moving[0])[0]} = {text[moving[0]]}")
        else:
            body += [f"let next_{self.variable(n)[0]} = {text[n]}" for n in moving]
            body += [f"{self.variable(n)[0]} = next_{self.variable(n)[0]}" for n in moving]
        w.named = kept
        return [*out, "loop {", *("    " + x for x in body), "}"]

    def heard(self, w, name, args):
        escaped = name.replace("$", "$$")
        if not args and name.endswith(")"):
            return f'heard.call("{escaped}")'
        return f'heard.call("{escaped}(' + ",".join("${" + self.shown(w, t, v, name.startswith(">")) + "}" for t, v in args) + ')")'

    def event(self, n):
        events = self.made.reader.events
        return f"{n.a[0]}::{events.classes[n.a[0]][n.a[1]][0]}"

    def block(self, w, v):
        """What an event is handed, as the asker writes it down: `{Name=value,..}` without what it gives back."""
        kind, at, *held = v.a
        places = self.made.places
        told = {q: (x, y) for x, y in zip(places.of(kind), held) for q in x.paths}

        def spelled(t, path):
            t = re.sub(r"\bconst ", "", t).strip()
            if path in told:
                leaf, value = told[path]
                if value.op == "unk":
                    raise NotPlain("hands on something undefined")
                k = leaf.kind
                if k in ("obj", "data"):
                    return "${heard.thing(" + w.u(value) + ")}"
                if k == "name":
                    return "${heard.name(" + w.name(value) + ")}"
                if k in ("f32", "f64"):
                    return "${heard." + k + "(" + w.f(value) + ")}"
                if k == "bool":
                    return "${if " + bare(w.as_kind(value, leaf)) + ' { "T" } else { "F" }}'
                return "${" + w.as_kind(value, leaf) + "}"
            if path + "#num" in told:
                if path + "#data" in told:
                    dv = told[path + "#data"][1]
                    if t == "FString":
                        if dv.op == "text":
                            return "s" + quoted(dv.a[0]).replace("\\", "\\\\").replace('"', '\\"').replace("$", "$$") + ";"
                        if dv.op == "name_text":
                            return "${heard.name_text(" + w.name(dv.a[0]) + ")}"
                        if dv.op != "unk" and not self.has_temp_ptr(dv):
                            return "${heard.text(" + w.u(dv) + ")}"
                    elif dv.op != "unk" and not self.has_temp_ptr(dv):
                        return "${heard.list(" + w.u(dv) + ")}"
                if is_const(told[path + "#num"][1], 0):
                    return "s;" if t == "FString" else "[]"
                raise NotPlain("hands an event a list")
            if t.startswith(("TSharedPtr<", "TSharedRef<", "TWeakPtr<")) and path + ".Object" in told:
                return spelled(t, path + ".Object")
            if t.startswith("TWeakObjectPtr<") and path + ".ObjectIndex" in told and path + ".ObjectSerialNumber" in told:
                oil, oiv = told[path + ".ObjectIndex"]
                snl, snv = told[path + ".ObjectSerialNumber"]
                if oiv.op == "unk" or snv.op == "unk":
                    raise NotPlain("hands on something undefined")
                if is_const(oiv, 0) and is_const(snv, 0):
                    return "@;"
                oi, sn = bare(w.as_kind(oiv, oil)), bare(w.as_kind(snv, snl))
                return '${heard.weak_ptr("' + t + '", ' + oi + ', ' + sn + ')}'
            if arr := re.fullmatch(r"(.+?) ?((?:\[\d+\])+)", t):
                many = 1
                for n in re.findall(r"\d+", arr[2]):
                    many *= int(n)
                return "[" + ",".join(spelled(arr[1], f"{path}.{i}") for i in range(many)) + "]"
            if t.startswith(("TWeakObjectPtr<", "TSharedPtr<", "TWeakPtr<", "TSharedRef<")):
                raise NotPlain("hands an event a row or a shared pointer")
            return "(" + t.removeprefix("F") + " " + ",".join(name + "=" + spelled(of, f"{path}.{name}") for name, of in fields(t)) + ")"

        def fields(t):
            for name, (_, _, _, _, decl) in places.layouts.of(t)[1].items():
                if t == "FTransform" and decl.startswith("__m128 "):
                    decl = ("FQuat " if name == "Rotation" else "FVector ") + name
                yield name, decl.split(name + " : ")[0] if " : " in decl else decl.removesuffix(name).strip()
        return f'"@stack{0x10000 - at};{{' + ",".join(name + "=" + spelled(t, "." + name) for name, t in fields(kind) if name != "ReturnValue") + '}"'

    def has_temp_ptr(self, n):
        if n.op == "ptr":
            return n.a[0] == "stack" or n.a[0].startswith("heap")
        return n.op in ("ite", "add") and any(hasattr(x, "op") and self.has_temp_ptr(x) for x in n.a)

    def shown(self, w, t, v, private=False):
        if v.op in ("struct", "struct_ops", "child"):
            name, *_, (_, fields) = self.made.reader.events.structures[0][v.a[0]]
            if v.op == "child":
                return f'"@property {name}.{fields[v.a[1] - 1][0]};"'
            kind = "struct" if v.op == "struct" else "struct operations"
            return f'"@{kind} {name};"'
        if v.op == "function":
            return f'"@function {self.event(v)};"'
        if v.op == "gmalloc":
            return '"@GMalloc;"'
        if v.op == "property":
            of, at, i = v.a
            name, _, (_, props) = self.made.reader.events.classes[of][at]
            return f'"@property {of}::{name}.{props[i - 1][0]};"'
        if t == "nothing":
            return '"@no result;"'
        if v.op == "block":
            return self.block(w, v)
        if v.op == "unseen":
            return '"~"'
        if v.op == "unk":
            if private:
                return '"~"'
            raise NotPlain("hands on something undefined")
        if t.endswith(("*", "&")) or t == "std::nullptr_t":
            if v.op == "ptr" and v.a[0] == "stack":
                return f'"@stack{0x10000 - v.a[1]};"'
            if v.op == "ptr" and v.a[0].startswith("heap"):
                return '"@heap;"'
            if v.op == "add" and v.a[0].op == "ptr" and v.a[0].a[0].startswith("heap"):
                return '"@heap;"'
            if v.op == "ite" and self.has_temp_ptr(v):
                return f"(if {bare(w.b(v.a[0]))} {{ {self.shown(w, t, v.a[1], private)} }} else {{ {self.shown(w, t, v.a[2], private)} }})"
            if v.op == "const" and self.made.reader.name_statics:
                address, = v.a
                reader = self.made.reader
                if address in reader.name_statics and address not in reader.p.scalars:
                    return f'"@{reader.name_statics[address][0]};"'
                if reader.p.constant_span(address, 1):
                    symbol = reader.a.name_of(address)
                    if symbol.startswith("0x") or "+0x" in symbol and not any(
                            r <= address - BASE < r + length for r, length, _, _ in reader.a.by_name.get(symbol.rsplit("+0x", 1)[0], ())):
                        if number := reader.p.constant_ids.get(address):
                            return f'"@constant{number};"'
            return f"heard.thing({w.u(v)})"
        leaves = self.made.places.of(t)
        if len(leaves) != 1 or not simple(leaves[0]):
            return self.shown_struct(w, t, v)
        k = leaves[0].kind
        if k == "name":
            return f"heard.name({w.name(v)})"
        if k in ("f32", "f64"):
            return f"heard.{k}({w.f(v)})"
        if k == "bool":
            return f'(if {w.as_kind(v, leaves[0])} {{ "T" }} else {{ "F" }})'
        inner = v.a[0] if v.op == "ext" else v
        if inner.op == "ptr" and inner.a[0] == "stack":
            lo = v.a[1] if v.op == "ext" else 0
            val = ((0x10000 + inner.a[1]) >> lo) & ((1 << v.w) - 1)
            if k in SIGNED and val >= (1 << (v.w - 1)):
                val -= 1 << v.w
            return f'"{val}"'
        if inner.op == "ptr" and inner.a[0].startswith("heap"):
            return '"@heap;"'
        return f'"${{{w.as_kind(v, leaves[0])}}}"'

    def shown_struct(self, w, t, v):
        """A small struct passed by value in a register, formatted as `(Kind Field=value,...)`."""
        from native_meaning import ext
        leaves = {p: x for x in self.made.places.of(t) if x.width for p in x.paths}
        if not leaves or any(x.kind == "clash" or x.at + x.width > v.w for x in leaves.values()):
            raise NotPlain("hands on a small struct")

        def spell(kind, path):
            kind = re.sub(r"\bconst ", "", kind).strip()
            if path in leaves:
                leaf = leaves[path]
                part = ext(v, leaf.at, leaf.width)
                k = leaf.kind
                if k in ("obj", "data"):
                    return "${heard.thing(" + w.u(part) + ")}"
                if k == "name":
                    return "${heard.name(" + w.name(part) + ")}"
                if k in ("f32", "f64"):
                    return "${heard." + k + "(" + w.f(part) + ")}"
                if k == "bool":
                    return "${if " + bare(w.as_kind(part, leaf)) + ' { "T" } else { "F" }}'
                return "${" + w.as_kind(part, leaf) + "}"
            if re.fullmatch(r".+? ?(?:\[\d+\])+", kind) or kind.startswith(("TWeakObjectPtr<", "TSharedPtr<", "TWeakPtr<", "TSharedRef<")):
                raise NotPlain("hands on a small struct")
            fields = []
            for name, (_, _, _, _, decl) in self.made.places.layouts.of(kind)[1].items():
                if name == "AlignmentDummy":
                    continue
                of = decl.split(name + " : ")[0] if " : " in decl else decl.removesuffix(name).strip()
                fields.append(name + "=" + spell(of, f"{path}.{name}"))
            return "(" + kind.removeprefix("F") + " " + ",".join(fields) + ")"

        return '"' + spell(t, "") + '"'


def node_leaf(width):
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
        self.new_fields = []
        self.types, self.fields, self.methods, self.used = {}, defaultdict(dict), {}, set()
        self.built_in = {v: k.removeprefix("NAME_") for k, v in reversed(reader.a.layouts.enum("EName").items())}
        self.functions, self.why, self.symbols, self.classes, self.names, self.rdata_tables = [], {}, {}, {}, {}, {}

    def use(self, kind):
        self.types.setdefault(camel(kind), kind)
        if self.types[camel(kind)] != kind:
            raise NotPlain("two types of one name: " + kind)

    def field(self, kind, leaf):
        self.use(kind)
        mine = self.fields[camel(kind)]
        if leaf not in mine:
            name = "items" if leaf.paths[0] == "[]" else snake(leaf.paths[0].replace("#num", " count").replace("#max", " room").replace("#data", " data"))
            names = {n for n in mine.values()}
            while name in names:
                name += "_"
            mine[leaf] = name
            self.new_fields.append((mine, leaf))
        return mine[leaf]

    def method(self, owner, name, whole):
        taken = self.methods.setdefault((owner, name), whole)
        if taken != whole:
            return self.method(owner, name + "_", whole)
        return name

    def add_meaning(self, name, m, assumed, receiver=None):
        """Finish translating a precomputed `Meaning` in exact declaration order."""
        self.new_fields.clear()
        before = (len(self.fields), len(self.types), len(self.rdata_tables),
                  len(self.names), len(self.classes), len(self.symbols), len(self.methods))
        self.reader.assumed = set(assumed)
        try:
            fn = Function(self, m)
            if fn.oversized():
                calls = compact_calls(fn.m.calls)
                if calls != fn.m.calls:
                    fn = Function(self, fn.m._replace(calls=calls))
            fn.binding = self.bind(fn)
            if fn.text.count("\n    let was_") > 84:
                # Forty of these alone made the build need more than 16 GB.
                raise NotPlain("replaces too many fields at once to be written as one function")
            if fn.oversized():
                raise NotPlain("too many branches to be written as one function")
            # Keep only emitted code in a whole-program run. Setting readers can
            # inspect the returned function while they need its typed inputs.
            self.functions.append(SimpleNamespace(m=SimpleNamespace(name=fn.m.name), text=fn.text, binding=fn.binding,
                                                  row_types=fn.row_types))
            return fn
        except (NotPlain, Unanswered) as e:
            self.why[name if receiver is None else f"{name}@{receiver}"] = str(e)
            for fields, leaf in self.new_fields:
                del fields[leaf]
            for table, size in zip((self.fields, self.types, self.rdata_tables,
                                    self.names, self.classes, self.symbols, self.methods), before):
                while len(table) > size:
                    table.popitem()
        finally:
            self.new_fields.clear()

    def add(self, name, receiver=None, self_arg=None):
        # These dictionaries only grow during a read. Roll back the additions
        # on refusal without copying every class already read on each attempt.
        try:
            if self_arg is None:
                m = self.reader.meaning(name, receiver) if receiver else self.reader.meaning(name)
            else:
                m = self.reader.meaning(name, receiver, self_arg)._replace(name=f"{name}#self_{self_arg}")
        except (NotPlain, Unanswered) as e:
            self.why[name if receiver is None else f"{name}@{receiver}"] = str(e)
            return None
        return self.add_meaning(name, m, self.reader.assumed, receiver)

    def own_name(self, text, number, width=64):
        """A name of the program's own: its place in `ark_names`, above every index a run gives out itself."""
        return f"{number << 32 | 0x80000000 | self.names.setdefault(text, len(self.names)):#x}u{width}"

    def at_start(self, leaf):
        """What a value of the program's own is once the program has started."""
        kind = blood_kind(leaf)
        if kind[0] == "V" or leaf.kind in ("obj", "data") or leaf.width % 8 and leaf.width != 1:
            return nothing(kind)
        try:
            v = int.from_bytes(self.reader.settled(BASE + leaf.at // 8, max(1, leaf.width // 8)), "little")
        except (NotPlain, Unanswered, KeyError):
            return nothing(kind)
        if leaf.kind == "name":
            return self.own_name(self.reader.a.name_of_index[v & 0xffffffff], v >> 32) if v else "0"
        if kind == "bool":
            return "true" if v >> leaf.at % 8 & 1 else "false"
        if kind[0] == "f":
            return Writer(None).f(const(v, leaf.width))
        return str(v - (1 << leaf.width) if kind[0] == "i" and v >> leaf.width - 1 else v)

    # -- the comparer's side

    def bind(self, fn):
        """How the comparer's frame becomes the arguments, and what the function leaves becomes the frame again."""
        m, lines = fn.m, []
        self.rows = 0
        # A union's other faces change with the one that is written, and take all of it that lies under them.
        turned_too = defaultdict(list)
        for base, name, _, changed in fn.params:
            if not changed or base not in m.kinds:
                continue
            written = [x for b, x in m.writes if b == base]
            owner_kind = m.kinds[base]
            self.places.of(owner_kind)
            for face in self.places.faces.get(owner_kind, ()):
                if any(x.at < face.at + face.width and face.at < x.at + x.width for x in written):
                    turned_too[base].append((face, self.under(m.kinds[base], face)))
                    for x in turned_too[base][-1][1]:
                        fn.touched[base][x] = True
        globals_written = []
        for base, name, kind, changed in fn.params:
            if base == "program":
                # The engine and the world are the ones every question is asked in. The rest is as the program starts.
                stands = [f"{self.field('ArkProgram', x)}: {self.get(base, x)}" for x in fn.touched.get(base, ()) if x.paths[0] in STANDS]
                lines.append(f"let program = ArkProgram {{ {', '.join(stands)} }}" if stands else "let program = ArkProgram {}")
                # A frame can also carry the before value of a mutable global.
                # Object pointers are identities in the frame, never heap
                # addresses. Container storage needs its own payload.
                for b, x in sorted(m.writes, key=lambda item: item[1].at):
                    if b != base or x.at % 8 or x.kind == "data":
                        continue
                    address = BASE + x.at // 8
                    symbol = self.reader.p.scalars.get(address) or self.reader.name_statics.get(address)
                    if not symbol or x.paths != ("." + symbol[0],) or x.width != 8 * self.places.size(symbol[1]):
                        continue
                    if x.kind == "obj" and not symbol[1].endswith(("*", "&")):
                        continue
                    if x.kind == "name" and symbol[1] != "FName":
                        continue
                    field = "program." + self.field("ArkProgram", x)
                    test = f'f.values.contains("this.global{x.paths[0]}")'
                    lines.append(f"if {test} {{ {field} = {self.get('this.global', x)} }}")
                    globals_written.append(f"if {test} {{ {self.put('this.global', x, field)} }}")
            elif base[0] == "*":
                # The frame shows what some things hold that others may point at.
                lines.append(f"let {name}: {kind} = Map.new()")
                inner = []
                made = self.construct(fn, base, "$who", inner)
                lines += ["for who in f.holders() {", *("    " + x for x in inner), f"    {name}.insert(f.holder(who), {made})", "}"]
            elif "[]" in base:
                holder = base[:base.rindex("[]")]
                self.row(fn, name, kind, base, holder, holder + ".$i" + base[base.rindex("[]") + 2:], lines)
            elif kind[0].isupper():
                lines.append(f"let {name} = {self.construct(fn, base, base, lines)}")
            elif base.startswith("arg") and base[3:].isdigit() and m.sig.params[int(base[3:])].endswith("*"):
                lines.append(f'let {name} = f.thing(["{base}"])')
            else:
                leaf = next(iter(fn.touched.get(base, ())), None) or fn.one(m.kinds[base])
                lines.append(f"let {name} = {self.get(base, leaf)}")
        by_path = Counter(leaf.paths for (b, leaf) in m.writes if not isinstance(b, tuple))
        guarded = {(b, leaf) for (b, leaf) in m.writes if not isinstance(b, tuple) and by_path[leaf.paths] > 1}
        saved = {}
        for base, name, kind, changed in fn.params:
            if not changed or base == "program":
                continue
            for (b, leaf), _ in sorted(m.writes.items(), key=lambda x: x[0][1].at):
                if b == base and (b, leaf) in guarded:
                    value = name if simple(leaf) else f"{name}.{self.field(m.kinds[base], leaf)}"
                    saved[b, leaf] = f"was_{len(saved)}"
                    lines.append(f"let {saved[b, leaf]} = {value}")
        args = ", ".join([("mut " if changed else "") + name for _, name, _, changed in fn.params] + (["mut f.heard"] if fn.calls else []))
        call = f"{fn.full}({args})"
        if fn.gives is None:
            lines.append(call)
        else:
            lines.append(f"let given = {call}")
        lines.extend(globals_written)
        for base, name, kind, changed in fn.params:
            if not changed or base == "program":
                # Private program storage stays internal.
                continue
            where = self.where(base)
            lines += self.put_others(fn, base, name)
            for (b, leaf), _ in sorted(m.writes.items(), key=lambda x: x[0][1].at):
                if b == base:
                    value = name if simple(leaf) else f"{name}.{self.field(m.kinds[base], leaf)}"
                    if (b, leaf) in saved:
                        diff = f"{value}.to_bits() != {saved[b, leaf]}.to_bits()" if leaf.kind in ("f32", "f64") else f"{value} != {saved[b, leaf]}"
                        lines.append(f"if {diff} {{ {self.put(where, leaf, value)} }}")
                    else:
                        lines.append(self.put(where, leaf, value))
            for face, _ in turned_too[base]:
                lines.append(self.put(where, face, self.seen(m.kinds[base], face, name)))
        lines.append('f.give("-")' if fn.gives is None else f"f.give({self.show(fn)})")
        return lines

    def put_others(self, fn, base, name):
        """What the function left in the things a table or a list holds becomes the frame again."""
        m, lines = fn.m, []
        grown_done = set()
        for (b, leaf) in dict.fromkeys([(k[0][0], k[1]) for k in m.writes if isinstance(k[0], tuple)] + fn.loop_puts):
            value = lambda x: x if simple(leaf) else f"{x}.{self.field(m.kinds[b], leaf)}"
            if b == base and base[0] == "*":
                lines += ["for who in f.holders() {", f"    if {name}.lookup(f.holder(who)) is .Some(left) {{",
                          "        " + self.put("$who", leaf, value("left")), "    }", "}"]
            elif b in m.lists and m.lists[b][0] == base and "[]" in base:
                inner_held = next(x for x in fn.touched[base] if x.kind.startswith("Vec<") and x.to == b)
                inner_f = self.field(m.kinds[base], inner_held)
                outer_path = base[:base.rindex("[]")] + ".$i" + base[base.rindex("[]") + 2:]
                inner_path = outer_path + m.lists[b][1].paths[0].replace("#data", "") + ".$j"
                lines += [
                    f"for i in 0..{name}.len() {{",
                    f"    for j in 0..{name}[i].{inner_f}.len() {{",
                    "        " + self.put(inner_path, leaf, value(f"{name}[i].{inner_f}[j]")),
                    "    }",
                    "}",
                ]
            elif b in m.lists and m.lists[b][0] == base and base in m.kinds or b == base:
                holder = base if b != base else base[:base.rindex("[]")]
                row = name
                list_path = base + m.lists[b][1].paths[0].replace("#data", "") if b != base else holder
                path = list_path + ".$i" + (b[b.rindex("[]") + 2:] if b == base else "")
                if b != base:
                    held = next(x for x in fn.touched[base] if x.kind.startswith("Vec<") and x.to == b)
                    row = f"{name}.{self.field(m.kinds[base], held)}"
                if b in m.grown and simple(leaf) and list_path not in grown_done:
                    grown_done.add(list_path)
                    lines.append(f'f.grow_list("{list_path}", {row}.len())')
                lines += [f"for i in 0..{row}.len() {{", "    " + self.put(path, leaf, value(f"{row}[i]")), "}"]
            elif b in m.lists and m.lists[b][0] in m.lists and m.lists[m.lists[b][0]][0] == base:
                holder = m.lists[b][0]
                top_held = next(x for x in fn.touched[base] if x.kind.startswith("Vec<") and x.to == holder)
                inner_held = next(x for x in fn.touched[holder] if x.kind.startswith("Vec<") and x.to == b)
                outer_row = f"{name}.{self.field(m.kinds[base], top_held)}"
                inner_f = self.field(m.kinds[holder], inner_held)
                outer_path = base + m.lists[holder][1].paths[0].replace("#data", "") + ".$i"
                inner_path = outer_path + m.lists[b][1].paths[0].replace("#data", "") + ".$j"
                lines += [
                    f"for i in 0..{outer_row}.len() {{",
                    f"    for j in 0..{outer_row}[i].{inner_f}.len() {{",
                    "        " + self.put(inner_path, leaf, value(f"{outer_row}[i].{inner_f}[j]")),
                    "    }",
                    "}",
                ]
            elif b in m.lists and m.lists[b][0] == base and base[0] == "*":
                inner_held = next(x for x in fn.touched[base] if x.kind.startswith("Vec<") and x.to == b)
                inner_f = self.field(m.kinds[base], inner_held)
                inner_path = "$who" + m.lists[b][1].paths[0].replace("#data", "") + ".$j"
                lines += [
                    "for who in f.holders() {",
                    f"    if {name}.lookup(f.holder(who)) is .Some(left) {{",
                    f"        for j in 0..left.{inner_f}.len() {{",
                    "            " + self.put(inner_path, leaf, value(f"left.{inner_f}[j]")),
                    "        }",
                    "    }",
                    "}",
                ]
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

    def row(self, fn, name, kind, base, count, where, lines):
        lines.append(f"let {name}: {kind} = []")
        # Preserve the index of every enclosing row in nested frame paths.
        depth = count.count(".$i") + 1
        index = "i" if depth == 1 else f"i{depth}"
        where = count + ".$" + index + where.removeprefix(count + ".$i")
        inner = []
        made = self.construct(fn, base, where, inner)
        lines += [f'for {index} in 0..f.count("{count}") {{', *("    " + x for x in inner), f"    {name}.push({made})", "}"]

    def construct(self, fn, base, where, lines):
        """A thing as the frame shows it. The lists in it are filled first, in lines of their own."""
        leaves = sorted(fn.touched.get(base, ()), key=lambda x: (x.at, x.width))
        if len(leaves) == 1 and simple(leaves[0]):
            return self.get(where, leaves[0])
        parts = []
        for x in leaves:
            field = self.field(fn.m.kinds[base], x)
            if x.kind.startswith("Vec<"):
                self.rows += 1
                name = f"row{self.rows}"
                cut = x.paths[0].index("[]")
                path = where + x.paths[0][:cut]
                suffix = x.paths[0][cut + 2:]
                self.row(fn, name, x.kind, x.to, path, path + ".$i" + suffix, lines)
                parts.append(f"{field}: {name}")
            else:
                parts.append(f"{field}: {self.get(where, x)}")
        return f"{camel(fn.m.kinds[base])} {{ {', '.join(parts)} }}"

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
            if t == "FString" and path + "#data" in leaves:
                tv = fn.m.writes.get(("result", leaves[path + "#data"]))
                if tv is not None and tv.op == "text":
                    return "s" + quoted(tv.a[0]).replace("\\", "\\\\").replace('"', '\\"').replace("$", "$$") + ";"
                if tv is not None and tv.op == "name_text":
                    data_f = "given." + self.field(fn.m.result, leaves[path + "#data"])
                    return "${f.heard.name_text(" + data_f + ")}"
                if tv is not None and fn.texts:
                    data_f = "given." + self.field(fn.m.result, leaves[path + "#data"])
                    arms = ", ".join(f'{i}u64 => "s' + quoted(s).replace("\\", "\\\\").replace('"', '\\"').replace("$", "$$") + ';"' for i, s in enumerate(fn.texts))
                    return "${match " + data_f + " { " + arms + ', _ => "s;" }}'
            num = "given." + self.field(fn.m.result, leaves[path + "#num"])
            return "${f.empty(" + num + ', "' + ("s;" if t == "FString" else "[]") + '")}'
        parts = []
        if t.startswith(("TSharedPtr<", "TSharedRef<", "TWeakPtr<")) and path + ".Object" in leaves:
            # The frame says what it holds, not who else does.
            return self.spelled(t, path + ".Object", fn)
        if t.startswith("TWeakObjectPtr<") and path + ".ObjectIndex" in leaves and path + ".ObjectSerialNumber" in leaves:
            oi = "given." + self.field(fn.m.result, leaves[path + ".ObjectIndex"])
            sn = "given." + self.field(fn.m.result, leaves[path + ".ObjectSerialNumber"])
            return '${f.weak_ptr("' + t + '", ' + oi + ', ' + sn + ')}'
        if t.startswith(("TWeakObjectPtr<", "TSharedPtr<", "TWeakPtr<", "TSharedRef<")):
            raise NotPlain("gives a shared pointer")
        for name, (_, _, _, _, decl) in self.places.layouts.of(t)[1].items():
            if t == "FTransform" and decl.startswith("__m128 "):
                decl = ("FQuat " if name == "Rotation" else "FVector ") + name
            parts.append(name + "=" + self.spelled(decl.split(name + " : ")[0] if " : " in decl else decl.removesuffix(name).strip(), f"{path}.{name}", fn))
        return "(" + t.removeprefix("F") + " " + ",".join(parts) + ")"


HEAD = """/// Made by `stock-answers/native_blood.py` from the machine code of ARK's own {side}: {what}.
/// Do not edit: change the reader and run it again.
namespace {namespace}
"""


def tied_dispatch(groups):
    """Preserve the first matching binding, even across overlapping families."""
    index = {}
    for i, (_, names) in enumerate(groups):
        for name in names:
            index.setdefault(name, i)
    if not index:
        return """
priv fn tied_group(function: str) -> Option<u64> { .None }

priv fn tied(group: u64, function: str, mut f: Frame) -> bool { false }
"""
    keys = sorted(index)
    labels = "".join('    ' + json.dumps(name).replace("$", "$$") + ',\n' for name in keys)
    ids = "".join("    " + ", ".join(f"{index[name]}u64" for name in keys[i:i+16]) + ",\n"
                  for i in range(0, len(keys), 16))
    calls = "".join(f"        {i}u64 => {target}(function, mut f)\n" for i, (target, _) in enumerate(groups))
    return f"""
const TIED_NAMES: [str; {len(keys)}] = [
{labels}]

const TIED_GROUPS: [u64; {len(keys)}] = [
{ids}]

priv fn tied_group(function: str) -> Option<u64> {{
    let lo = 0u64
    let hi = {len(keys)}u64
    while lo < hi {{
        let mid = (lo + hi) / 2u64
        if TIED_NAMES[mid] == function {{ return .Some(TIED_GROUPS[mid]) }}
        if TIED_NAMES[mid] < function {{ lo = mid + 1u64 }} else {{ hi = mid }}
    }}
    .None
}}

priv fn tied(group: u64, function: str, mut f: Frame) -> bool {{
    match group {{
{calls}        _ => false
    }}
}}
"""


def package(made, families, namespace="blood_ark_functions", include_lookup=False, lookup_families=None):
    """One file for the classes, and for each family one of functions and one that ties them to the comparer."""
    side = "server" if image.PROGRAM.name == "ShooterGameServer.exe" else "client"
    def header(what):
        return HEAD.format(side=side, what=what, namespace=namespace)

    def literal(name):
        # Compiler-generated names such as $S38+0x20 are data, not interpolation.
        return json.dumps(name).replace("$", "$$")

    pdb = image.PROGRAM.with_suffix(".pdb").name
    out = {}
    blocks = []
    for name in sorted(made.types):
        fields = made.fields.get(name, {})
        body = "\n".join(f"    pub {n}: {blood_kind(x)} = {made.at_start(x) if name == 'ArkProgram' else nothing(blood_kind(x))}" for x, n in sorted(fields.items(), key=lambda p: p[0].at))
        blocks.append(f"/// @derived {pdb} {made.types[name]}\npub struct {name} {{\n{body}\n}}" if body else
                      f"/// @derived {pdb} {made.types[name]}\npub struct {name} {{}}")
    rows = {k: v for group in families.values() for fn in group for k, v in fn.row_types.items()}
    for kind, none in sorted(rows.items()):
        blocks.append(f"priv fn ark_row_{kind}(items: Vec<{kind}>, i: u64) -> {kind} {{ items.get_cloned(i) ?? {none} }}")
    for (off, stride, length, w), fn_name in sorted(made.rdata_tables.items()):
        t = f"u{w}"
        nbytes = w // 8
        arms = [f"        {i}u64 => {int.from_bytes(made.reader.a.read(off + i * stride, nbytes), 'little'):#x}{t}" for i in range(length)]
        blocks.append(f"priv fn {fn_name}(i: u64) -> {t} {{\n    match i {{\n" + "\n".join(arms) + f"\n        _ => 0{t}\n    }}\n}}")
    out["classes.blood"] = header("the classes its functions work on, with the fields they touch") + "\n" + "\n\n".join(blocks) + "\n"
    out["symbols.blood"] = header("the things of the program itself these functions name") + "\nfn ark_symbols() -> Vec<str> {\n    [\n" + "".join(f"        {literal(x)},\n" for x in made.symbols) + "    ]\n}\n"
    out["things.blood"] = header("the classes and names these functions hold") + "\nfn ark_names() -> Vec<str> {\n    [" + ("\n" + "".join(f"        {literal(quoted(x))},\n" for x in made.names) + "    " if made.names else "") + "]\n}\n\nfn ark_classes() -> Vec<str> {\n    [" + ("\n" + "".join(f"        {literal(quoted(x))},\n" for x in made.classes) + "    " if made.classes else "") + "]\n}\n"
    events = made.reader.events
    above = {kind: chain[1] for kind in sorted(events.classes) if len(chain := list(events.parents(kind))) > 1}
    out["parents.blood"] = header("the class each class is made from") + "\npriv fn ark_parent(of: str) -> str {\n    match of {\n" + "".join(f'        "{k}" => "{v}"\n' for k, v in above.items()) + '        _ => ""\n    }\n}\n'
    ties = []
    for family, functions in families.items():
        if not functions:
            continue
        out[f"{family}.blood"] = header(f"the functions of the part \"{family}\"") + "\n" + "\n\n".join(f.text for f in functions) + "\n"
        parts = [functions[i:i + 60] for i in range(0, len(functions), 60)]
        text = []
        for i, some in enumerate(parts):
            arms = "\n".join(f'        "{f.m.name}" => {{\n' + "\n".join("            " + x for x in f.binding) + "\n        }" for f in some)
            text.append(f"priv fn {family}_tied_{i + 1}(function: str, mut f: Frame) -> bool {{\n    match function {{\n{arms}\n        _ => return false\n    }}\n    true\n}}")
            ties.append((f"{family}_tied_{i + 1}", [f.m.name for f in some]))
        out[f"{family}_tied.blood"] = header(f"how the general comparer calls the functions of the part \"{family}\"") + "\n" + "\n\n".join(text) + "\n"
    tied_body = tied_dispatch(ties)
    if include_lookup:
        selected = families if lookup_families is None else lookup_families
        all_names = sorted({f.m.name for family in selected for f in families[family]})
        arms = "\n".join(f'        "{name}" => true' for name in all_names)
        tied_body += f"\npub fn has_function(function: str) -> bool {{\n    match function {{\n{arms}\n        _ => false\n    }}\n}}\n"
    out["tied.blood"] = header("which function answers a frame") + tied_body
    return out


READER_MODULES = (
    "native_blood", "native_meaning", "native_interfaces", "native_program", "native_codeview",
    "native_ranges", "native_calls", "ark_image", "engine_calls", "native_registry", "script_questions",
)


def reader_fingerprint(extra=()):
    """Content hash of the reader/emitter Python sources, `blood-re` pin, and target binary/PDB."""
    here = Path(__file__).resolve().parent
    code = hashlib.sha256()
    for module in READER_MODULES:
        code.update(hashlib.sha256((here / f"{module}.py").read_bytes()).digest())
    lifter_dir = here / "native-lifter"
    if lifter_dir.is_dir():
        for path in sorted(lifter_dir.glob("*.blood")):
            if path.is_file() and not path.name.endswith("_tests.blood"):
                code.update(path.name.encode())
                code.update(hashlib.sha256(path.read_bytes()).digest())
    code.update(image.BLOOD_RE_REV.encode())
    for path in (image.PROGRAM, image.PROGRAM.with_suffix(".pdb")):
        stamp = path.stat() if path.exists() else None
        identity = (stamp.st_dev, stamp.st_ino, stamp.st_size, stamp.st_mtime_ns, stamp.st_ctime_ns) if stamp else None
        code.update(repr((path.name, identity)).encode())
    for item in extra:
        code.update(repr(item).encode())
    return code.hexdigest()[:16]


class MeaningCache:
    """Content-addressed cache of lifted `reader.meaning()` results and refusals.

    Keyed by `reader_fingerprint()` (reader/emitter sources + `BLOOD_RE_REV` +
    target binary/PDB identity) and the `with_state` shape. Stored as an
    append-only pickle stream under `image.KEEP` so repeated `--write` / `--why`
    runs reuse unchanged lifted `Meaning` DAGs without re-lifting them.
    """

    def __init__(self, with_state=False):
        suffix = "-state" if with_state else ""
        self.with_state = with_state
        self.path = image.KEEP / f"meanings-{reader_fingerprint((with_state,))}{suffix}.pkl"
        self.known = {}
        self.read()

    def read(self):
        if not self.path.exists():
            return
        import pickle
        try:
            with self.path.open("rb") as f:
                load = pickle.Unpickler(f).load
                while True:
                    try:
                        batch = load()
                    except EOFError:
                        break
                    for task_key, ok, payload in batch:
                        self.known[task_key] = (ok, payload)
        except (EOFError, pickle.UnpicklingError, OSError):
            # Keep every complete batch already loaded; missing keys re-lift cleanly.
            pass

    def append(self, entries):
        if not entries:
            return
        import pickle
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with self.path.open("ab") as out:
            try:
                import fcntl
                fcntl.flock(out, fcntl.LOCK_EX)
            except ImportError:
                pass
            pickle.Pickler(out, protocol=5).dump(entries)


class Unread:
    """Which functions the reader cannot read whole, and why, for as long as its code is what it is: a run that was cut off goes on
    from there, and one after a change to something else reads only what can be read."""

    def __init__(self):
        self.path = image.KEEP / f"unread-{reader_fingerprint()}.tsv"
        self.known = {}
        self.read()

    def read(self):
        if self.path.exists():
            for line in self.path.read_text().splitlines(keepends=True):
                if line.endswith("\n") and line.count("\t") == 1:
                    name, why = line[:-1].split("\t")
                    self.known[name] = why

    def find(self, made, names):
        """Reads those nobody read yet, in parallel."""
        names = [n for n in names if n not in self.known]
        if len(names) <= 40 or not hasattr(os, "fork"):
            return  # the caller reads small sets inline
        # Workers only predict refusals. Building a successful function here
        # discards its entire translation and the ordered pass does it again.
        # Use prior names only to schedule work: all of them still go through
        # made.add below, even when the new reader can no longer translate one.
        previous = emitted_names()
        if all(name in previous for name in names):
            return
        native_flow()  # Build and bind once before forking the reader pool.
        image.native_lifter()
        import gc
        gc.collect()
        gc.freeze()
        workers = min(4, os.cpu_count() or 2)
        children = []
        parts = [self.path.with_suffix(f".{os.getpid()}.part{k}") for k in range(workers)]
        for k, part in enumerate(parts):
            if pid := os.fork():
                children.append(pid)
                continue
            try:
                gc.disable()
                with part.open("w", buffering=1) as out:
                    for name in names[k::workers]:
                        if name in previous:
                            continue
                        made.add(name)
                        # Whether two types have one name hangs on what was read before.
                        if not (why := made.why.get(name, "")).startswith("two types"):
                            out.write(name + "\t" + re.sub(r"\s+", " ", why) + "\n")
                os._exit(0)
            except BaseException:
                import traceback
                traceback.print_exc()
                os._exit(1)
        # Wait for every writer, even after a failure. Concurrent commands
        # own separate parts and append complete batches under the same lock.
        import fcntl
        try:
            statuses = [os.waitpid(pid, 0)[1] for pid in children]
            if any(statuses):
                raise SystemExit("reading the functions failed")
            with self.path.open("a") as out:
                fcntl.flock(out, fcntl.LOCK_EX)
                for part in parts:
                    out.write(part.read_text())
        finally:
            for part in parts:
                part.unlink(missing_ok=True)
        self.read()


def start_level(program):
    """Use the question world's initialized globals when writing ArkProgram's defaults."""
    from native_questions import Ask
    from native_registry import Functions
    from registry import text_functions

    a = program.a
    text_functions(a)
    a.native_registry = Functions(a)
    engine_calls.name_index(a, "None")
    Ask(program)


def emitted_names(rev=None):
    """All `@derived ShooterGame.exe` function names in `blood-ark-client/functions/*.blood` (current tree or git `rev`)."""
    import subprocess
    skip = {"things.blood", "classes.blood", "tied.blood", "frame.blood", "numbers.blood", "frame_tests.blood"}
    marker = re.compile(r"/// @derived ShooterGame\.exe ([^\n]+)")
    if rev:
        # Search the revision itself. Iterating today's files hides every
        # removed family and used to launch a separate git show for each file.
        prefix = OUT.relative_to(ROOT).as_posix() + "/"
        tree = subprocess.check_output(["git", "rev-parse", "--verify", "--end-of-options", rev + "^{tree}"],
                                       cwd=ROOT, text=True).strip()
        paths = [":(glob)" + prefix + "*.blood", ":!" + prefix + "*_tied.blood",
                 *(":!" + prefix + name for name in sorted(skip))]
        result = subprocess.run(["git", "grep", "-h", "--no-color", "-F", "/// @derived ShooterGame.exe ",
                                 tree, "--", *paths], cwd=ROOT, stdout=subprocess.PIPE, text=True)
        if result.returncode != 1:  # git grep reports no matches with 1
            result.check_returncode()
        return set(marker.findall(result.stdout))
    return {name for p in OUT.glob("*.blood")
            if p.is_file() and not p.name.endswith("_tied.blood") and p.name not in skip
            for name in marker.findall(p.read_text())}


def audit_against(rev="origin/main", answers_out=None):
    """Compare emitted client functions against `rev`, optionally reporting answer diffs from `answers_out`."""
    old, new = emitted_names(rev), emitted_names()
    added, removed = sorted(new - old), sorted(old - new)
    print(f"audit vs {rev}: old={len(old)} new={len(new)} added={len(added)} removed={len(removed)}")
    if removed:
        print("REMOVED:", ", ".join(removed))
    diffs = []
    if answers_out and Path(answers_out).exists():
        res = dict(l.split(": ", 1) for l in Path(answers_out).read_text().splitlines() if ": " in l and not l.startswith(" "))
        diffs = [(f, res.get(f, "MISSING")) for f in added if "0 answers differ" not in res.get(f, "")]
        print(f"newly added exact: {len(added) - len(diffs)} / {len(added)}")
        for f, r in diffs:
            print(f"  DIFF: {f} -> {r}")
    return added, removed, diffs


def family_names(families, only):
    """Read the answer headers and the client inventory together, preserving order and overloads."""
    import subprocess
    import tempfile
    source = image.blood_re_dir() / "native-inputs"
    digest = hashlib.sha256(image.BLOOD_RE_REV.encode())
    for path in sorted(p for p in source.glob("*.blood") if p.is_file()):
        digest.update(path.name.encode() + b"\0" + hashlib.sha256(path.read_bytes()).digest())
    digest.update(subprocess.check_output(["blood", "--version"]))
    binary = image.KEEP / ("native-inputs-" + digest.hexdigest()[:20])
    if not binary.is_file():
        image.KEEP.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=image.KEEP) as d:
            part = Path(d).resolve() / "reader"
            subprocess.run(["blood", "build", "--release", "-o", part], cwd=source, check=True, stdout=subprocess.DEVNULL)
            part.replace(binary)
    files = sorted((ROOT / "client-answers" / "answers").glob("native-*.tsv"))
    rows = subprocess.check_output([binary, ROOT / "ark-client-list" / "stock.tsv", only, *families, "--", *files])
    groups = {family: [] for family in families}
    for row in rows.decode().splitlines():
        family, name = row.split("\t")
        groups[family].append(name)
    return groups


def write_package(files):
    """An unchanged generated source must not invalidate Blood's source index."""
    OUT.mkdir(exist_ok=True)
    for name, text in files.items():
        dest = OUT / name
        content = text.encode()
        if not dest.exists() or dest.read_bytes() != content:
            dest.write_bytes(content)


def register_nodes(root):
    """Register unpickled `Node`s into `Node.made` so parent `node()` calls match exact identity."""
    made = dict(FIRST_NODES)
    Node.made = made
    seen = set()
    stack = [root]
    while stack:
        x = stack.pop()
        tx = type(x)
        if tx is int or tx is str or tx is bytes or x is None:
            continue
        ix = id(x)
        if ix in seen:
            continue
        seen.add(ix)
        if tx is Node:
            made[(x.op, x.w, x.a)] = x
            stack.extend(x.a)
        elif tx is Loop:
            stack.extend(x.vars.values())
            stack.extend(x.first.values())
            stack.extend(x.next.values())
            stack.extend(x.ends)
            stack.extend(x.calls)
        elif tx is dict:
            stack.extend(x.keys())
            stack.extend(x.values())
        elif isinstance(x, (tuple, list)):
            stack.extend(x)


def _task_parts(spec):
    if type(spec) is tuple:
        key, name, receiver, self_arg = spec
    else:
        key, name, receiver, self_arg = spec, spec, None, None
    return key, (name, receiver, self_arg)


def _compute_meaning(reader, task_key, with_state):
    name, receiver, self_arg = task_key
    try:
        if self_arg is not None:
            m = reader.meaning(name, receiver, self_arg)._replace(name=f"{name}#self_{self_arg}")
        elif receiver:
            m = reader.meaning(name, receiver)
        else:
            m = reader.meaning(name)
        if with_state:
            payload = (
                m,
                tuple(reader.assumed),
                tuple(getattr(reader, "virtual_args", ())),
                bool(getattr(reader, "receiver_dependent", False)),
                dict(getattr(reader, "name_statics", {})),
            )
        else:
            payload = (m, tuple(reader.assumed))
        return True, payload
    except (NotPlain, Unanswered) as e:
        return False, str(e)


def parallel_meanings(made, names, unread, with_state=False):
    """Compute `reader.meaning()` in parallel with dynamic chunk scheduling and caching.

    Each entry in `names` is either a plain function name string or a
    `(key, name, receiver, self_arg)` tuple. Returns `{key: (ok, payload)}`
    where `ok=True` has `(meaning, assumed)` (or
    `(meaning, assumed, virtual_args, receiver_dependent, name_statics)` when
    `with_state=True`) and `ok=False` has the refusal reason string. Results
    are automatically cached under `image.KEEP` keyed by `reader_fingerprint()`
    and `(name, receiver, self_arg)`, and the caller still runs
    `Function()`/`bind()` sequentially in original order so emitted output is
    byte-for-byte identical.
    """
    if len(names) <= 40 or not hasattr(os, "fork"):
        return None
    import fcntl
    import gc
    import pickle
    import tempfile

    cache = MeaningCache(with_state=with_state)
    results = {}
    misses = []
    seen_miss = set()
    key_to_task = {}
    for spec in names:
        key, task_key = _task_parts(spec)
        key_to_task[key] = task_key
        if task_key in cache.known:
            results[key] = cache.known[task_key]
        elif task_key not in seen_miss:
            seen_miss.add(task_key)
            misses.append(task_key)

    if not misses:
        return results

    new_entries = []
    if len(misses) <= 40:
        reader = made.reader
        bodies = getattr(reader, "bodies", None)
        for idx, task_key in enumerate(misses):
            if bodies is not None and idx and idx % 150 == 0:
                bodies.clear()
            ok, payload = _compute_meaning(reader, task_key, with_state)
            cache.known[task_key] = (ok, payload)
            new_entries.append((task_key, ok, payload))
        cache.append(new_entries)
        for key, task_key in key_to_task.items():
            if key not in results:
                results[key] = cache.known[task_key]
        return results

    native_flow()  # Build and bind once before forking the reader pool.
    image.native_lifter()
    # Warm lazy signature/CodeView tables before fork so workers share them via CoW.
    prog = getattr(made.reader, "p", None)
    if prog is not None:
        _ = prog.signatures
        _ = prog.private
    image.KEEP.mkdir(parents=True, exist_ok=True)
    gc.collect()
    gc.freeze()
    workers = min(4, os.cpu_count() or 2)
    chunk = 16
    with tempfile.TemporaryDirectory(dir=image.KEEP) as tmp:
        tmp_path = Path(tmp)
        cursor_path = tmp_path / "cursor"
        cursor_path.write_text("0\n")
        parts = [tmp_path / f"part-{k}.pkl" for k in range(workers)]
        children = []
        total = len(misses)
        for k, part in enumerate(parts):
            if pid := os.fork():
                children.append(pid)
                continue
            try:
                gc.disable()
                reader = made.reader
                bodies = getattr(reader, "bodies", None)
                seen = 0
                with cursor_path.open("r+") as cur, part.open("wb") as out:
                    dump = pickle.Pickler(out, protocol=5).dump
                    while True:
                        fcntl.flock(cur, fcntl.LOCK_EX)
                        cur.seek(0)
                        lo = int(cur.read().strip() or "0")
                        if lo >= total:
                            fcntl.flock(cur, fcntl.LOCK_UN)
                            break
                        hi = min(total, lo + chunk)
                        cur.seek(0)
                        cur.truncate()
                        cur.write(f"{hi}\n")
                        cur.flush()
                        fcntl.flock(cur, fcntl.LOCK_UN)
                        batch = []
                        for idx in range(lo, hi):
                            if bodies is not None:
                                seen += 1
                                if seen >= 150:
                                    bodies.clear()
                                    seen = 0
                            task_key = misses[idx]
                            ok, payload = _compute_meaning(reader, task_key, with_state)
                            batch.append((task_key, ok, payload))
                        dump(batch)
                os._exit(0)
            except BaseException:
                import traceback
                traceback.print_exc()
                os._exit(1)
        statuses = [os.waitpid(pid, 0)[1] for pid in children]
        if any(statuses):
            raise SystemExit("reading the functions failed")
        for part in parts:
            with part.open("rb") as f:
                load = pickle.Unpickler(f).load
                while True:
                    try:
                        batch = load()
                    except EOFError:
                        break
                    for task_key, ok, payload in batch:
                        cache.known[task_key] = (ok, payload)
                        new_entries.append((task_key, ok, payload))
    cache.append(new_entries)
    for key, task_key in key_to_task.items():
        if key not in results:
            results[key] = cache.known[task_key]
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("families", nargs="*")
    parser.add_argument("--only", default="")
    parser.add_argument("--why", action="store_true")
    parser.add_argument("--audit", nargs="?", const="origin/main", default=None, help="Compare emitted functions against git rev (default origin/main)")
    parser.add_argument("--answers-out", default=None, help="Optional stock-answers output file for --audit diff checking")
    parser.add_argument("--probe", nargs="+", default=None, help="Probe specific function names and print OK or stop reason")
    args = parser.parse_args()
    if args.audit is not None:
        _, removed, _ = audit_against(args.audit, args.answers_out)
        if removed:
            raise SystemExit(1)
        return
    image.PROGRAM = image.PROGRAM.with_name("ShooterGame.exe")
    engine_calls.use_client()
    made = Made(Reader(Program(image.Ark())))
    if args.probe:
        for fn in args.probe:
            r = made.add(fn)
            print(f"{fn}: {'OK' if r else made.why.get(fn, 'unknown')}")
        return
    if not args.families:
        parser.error("families are required unless --audit or --probe is given")
    families, count, all_names, unread = {}, 0, {}, Unread()
    for family, names in family_names(args.families, args.only).items():
        all_names[family] = names, [one for name in sorted(names) for many in [len(made.reader.p.variants(name))]
                                    for one in ([name] if many == 1 else [f"{name}#{i + 1}" for i in range(many)])]
    pending = [one for _, ones in all_names.values() for one in ones if one not in unread.known]
    computed = parallel_meanings(made, pending, unread)
    import gc
    gc.freeze()
    gc_was_enabled = gc.isenabled()
    gc.disable()
    new_unread = []
    try:
        for family, (names, ones) in all_names.items():
            first = len(made.functions)
            for one in ones:
                if why := unread.known.get(one):
                    made.why[one] = why
                elif computed is not None:
                    ok, payload = computed[one]
                    if ok:
                        m, assumed = payload
                        register_nodes(m)
                        made.add_meaning(one, m, assumed)
                        if (why := made.why.get(one, "")) and not why.startswith("two types"):
                            new_unread.append((one, why))
                    else:
                        made.why[one] = payload
                        if not payload.startswith("two types"):
                            new_unread.append((one, payload))
                else:
                    made.add(one)
            families[family] = made.functions[first:]
            count += len(names)
            print(f"{family}: {len(families[family])} of {len(names)} read whole")
    finally:
        if gc_was_enabled:
            gc.enable()
    if new_unread:
        try:
            import fcntl
        except ImportError:
            fcntl = None
        with unread.path.open("a") as out:
            if fcntl is not None:
                fcntl.flock(out, fcntl.LOCK_EX)
            for one, why in new_unread:
                out.write(one + "\t" + re.sub(r"\s+", " ", why) + "\n")
        unread.read()
    if args.why:
        said = Counter(re.sub(r"^(calls|reads the global|goes on in|a jump on something undefined in) .*", r"\1 ..", w) for w in made.why.values())
        for why, n in said.most_common(40):
            print(n, why)
    if not args.only:
        # Registration installs hooks. Keep them out of symbolic reading and its workers.
        start_level(made.reader.p)
        write_package(package(made, families))
    else:
        for f in made.functions:
            print(f.text)
            print("\n".join(f.binding))
        if not args.why:
            if len(made.why) <= 20:
                for fn_name, reason in made.why.items():
                    print(f"{fn_name}: {reason}")
            else:
                said = Counter(re.sub(r"^(calls|reads the global|goes on in|a jump on something undefined in) .*", r"\1 ..", w) for w in made.why.values())
                print(f"{len(made.why)} stopped (showing top 20; pass --why for top 40):")
                for why, n in said.most_common(20):
                    print(n, why)


if __name__ == "__main__":
    main()

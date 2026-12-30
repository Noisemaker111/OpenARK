"""What a function of ARK's program does, read from its machine code: every branch, as expressions over named fields.

`Reader(program).meaning(name)` runs the code on symbols instead of numbers. A register or a field holds an expression
(`Node`), a conditional jump runs both ways and joins them with `ite`. What comes out is what the function gives and what it
leaves in each field it writes. Anything not understood ends in `NotPlain`: nothing is ever guessed.
"""
import bisect
import copy
import ctypes
import functools
import math
import re
import struct
import sys
from array import array
from collections import namedtuple
from dataclasses import replace
from functools import cached_property
from types import SimpleNamespace

from capstone import Cs, _cs, _cs_insn, x86

import ark_image as image
import engine_calls
import native_codeview
from ark_image import BASE, Unanswered
from native_calls import Calls, spills_only
from native_program import Signature, arguments, clean, demangle, signature
from native_ranges import forwarding_slots
from native_registry import registrations
from native_interfaces import registered_interfaces
from script_questions import quoted

sys.setrecursionlimit(20000)
SIZES = {"char": 1, "signed char": 1, "unsigned char": 1, "short": 2, "unsigned short": 2, "wchar_t": 2, "int": 4, "unsigned int": 4,
         "long": 4, "unsigned long": 4, "__int64": 8, "unsigned __int64": 8, "float": 4, "double": 8, "bool": 1}
NUMBERS = {"char": "i8", "signed char": "i8", "unsigned char": "u8", "short": "i16", "unsigned short": "u16", "wchar_t": "u16", "int": "i32",
           "unsigned int": "u32", "long": "i32", "unsigned long": "u32", "__int64": "i64", "unsigned __int64": "u64", "float": "f32",
           "double": "f64", "bool": "bool"}
# Where on the stack, far below all of it, stands whether an event was run.
RAN = -(1 << 40)
Leaf = namedtuple("Leaf", "at width kind paths to")


WIDE_SPEC = re.compile(r"%[-+ #0]*(\*|\d*)(?:\.(\*|\d*))?(I64|ll|I32|[hlw])?([dicuxXsofgGeE])")
_VECT_ARITH = {
    f"{op}{sp}{sd}": (op, sp == "p", 32 if sd == "s" else 64)
    for op in ("add", "sub", "mul", "div", "min", "max", "sqrt")
    for sp in ("s", "p")
    for sd in ("s", "d")
}
_VECT_CMP = {
    f"cmp{kind}{sp}s": (
        {"neq": "eq", "nlt": "lt", "nle": "le", "ord": "unord"}.get(kind, kind),
        sp == "p",
        kind in ("neq", "nlt", "nle", "ord"),
    )
    for kind in ("eq", "lt", "le", "unord", "neq", "nlt", "nle", "ord")
    for sp in ("s", "p")
}


def wide_arguments(text):
    """Each '*' consumes one int. A float or small integer has already been promoted."""
    pos = 0
    while (at := text.find("%", pos)) != -1:
        if text.startswith("%%", at):
            pos = at + 2
            continue
        match = WIDE_SPEC.match(text, at)
        if not match:
            raise Unanswered("unrecognized wide format")
        width, precision, length, kind = match.groups()
        pos = match.end()
        for size in (width, precision):
            if size == "*":
                yield "int"
        if kind == "s" and length in (None, "l", "h", "w"):
            yield "char *" if length == "h" else "wchar_t *"
        elif kind in "fgeEG" and length in (None, "l"):
            yield "double"
        elif kind == "c" and length in (None, "l", "h", "w"):
            yield "int"
        elif kind in "diuxXo" and length != "w":
            unsigned = kind in "uxXo" and length != "h"
            yield ("unsigned " if unsigned else "") + ("__int64" if length in ("I64", "ll") else "int")
        else:
            raise Unanswered("unrecognized wide format")


class NotPlain(Exception):
    pass


class NullRead(NotPlain):
    """A direct memory operand is wholly determined and falls in the unmapped null page."""


class OffTheEnd(NotPlain):
    pass


# ---- expressions -------------------------------------------------------------------------------------------------------------

class Node:
    __slots__ = ("op", "w", "a", "n", "hole")
    made = {}

    def __repr__(self):
        return f"{self.op}:{self.w}{self.a}"


STRICT = frozenset("""not both either eq ult slt feq flt fle nan add sub mul and or xor shl shr sar udiv urem sdiv srem sext
    umulh smulh bsr bsf fadd fsub fmul fdiv fsqrt fneg fabs fround from_int to_int resize""".split())


_Node = Node
_CONST_MASK = {w: (1 << w) - 1 for w in (1, 7, 8, 16, 32, 64, 128)}


def node(op, w, *a):
    if op in STRICT:
        for x in a:
            if type(x) is _Node and x.op == "unk":
                # What is worked out from something undefined is undefined.
                op, a = "unk", ()
                break
    # Nodes already compare and hash by identity. Keep the argument tuple
    # intact, including the distinction between an integer and a node.
    key = (op, w, a)
    made = Node.made
    found = made.get(key)
    if found is None:
        found = _Node()
        found.op, found.w, found.a, found.n = op, w, a, len(made)
        # Two undefined values are one node and still not the same: nothing with one in it may be taken as equal to anything.
        hole = op == "unk"
        if not hole:
            for x in a:
                if type(x) is _Node and x.hole:
                    hole = True
                    break
        found.hole = hole
        made[key] = found
    return found


def const(v, w):
    mask = _CONST_MASK.get(w)
    masked = v & (mask if mask is not None else (1 << w) - 1)
    key = ("const", w, (masked,))
    made = Node.made
    found = made.get(key)
    if found is None:
        found = _Node()
        found.op = "const"
        found.w = w
        found.a = (masked,)
        found.n = len(made)
        found.hole = False
        made[key] = found
    return found


def unwritten(w, place, lo):
    """What lies in memory nobody has written yet. Nothing is known of it but that it stays what it is: put over itself it is
    gone, which is how one bit is set and the others are left alone."""
    return node("unk", w, place, lo)


ZERO, ONE = const(0, 1), const(1, 1)
FIRST_NODES = dict(Node.made)


def is_const(n, v=None):
    if n.op != "const":
        return False
    if v is None:
        return True
    mask = _CONST_MASK.get(n.w)
    return n.a[0] == (v & (mask if mask is not None else (1 << n.w) - 1))


def cat(*parts):
    """Low bits first."""
    # Kept with the nodes, since it is made of them: a choice of choices would be put together again at every level.
    key = ("cat of", parts)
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
                if len(out) >= 2 and out[-2].op == "ext" and out[-2].a[0].op == "named" and out[-2].a[1] == 0 and out[-2].w == 32 and out[-1].w == 32:
                    out[-2:] = [node("named", 64, out[-2].a[0].a[0], out[-1].a[0])]
            elif last is not None and last.op == q.op == "unk" and "xor" not in (last.a[:1] + q.a[:1]):
                if not last.a and not q.a:
                    out[-1] = node("unk", last.w + q.w)
                elif last.a and q.a and last.a[0] == q.a[0] and last.a[1] + last.w == q.a[1]:
                    out[-1] = node("unk", last.w + q.w, *last.a)
                else:
                    out.append(q)
            elif last is not None and last.op == q.op == "ext" and last.a[0] is q.a[0] and last.a[1] + last.w == q.a[1]:
                out[-1] = ext(q.a[0], last.a[1], last.w + q.w)
            elif last is not None and last.op == q.op == "sext" and last.a[0] is q.a[0] and last.a[0].w == 1:
                out[-1] = sext(q.a[0], last.w + q.w)
            elif last is not None and q.op == "sext" and q.a[0] is ext(last, last.w - 1, 1):
                out[-1] = sext(last, last.w + q.w)
            elif last is not None and last.op == "ext" and last.a[0].op == "named" and last.a[1] == 0 and last.w == 32 and q.op == "const" and q.w == 32:
                out[-1] = node("named", 64, last.a[0].a[0], q.a[0])
            elif last is not None and last.op == q.op == "ite" and last.a[0] is q.a[0] and \
                    "cat" not in ((one := cat(last.a[1], q.a[1])).op, (two := cat(last.a[2], q.a[2])).op):
                # One of two values, kept in parts: whole again where both are.
                out[-1] = ite(q.a[0], one, two)
            else:
                out.append(q)
                if q.op == "ext" and q.a[1] and len(out) > 1:
                    # The low part of a sum may stand as a sum of low parts: together they are the whole again.
                    low, k = 0, len(out) - 1
                    while k and low < q.a[1]:
                        k -= 1
                        low += out[k].w
                    if low == q.a[1]:
                        before = out[k] if k == len(out) - 2 else node("cat", low, *out[k:-1])
                        if ext(q.a[0], 0, low) is before:
                            out[k:] = [ext(q.a[0], 0, low + q.w)]
    return out[0] if len(out) == 1 else node("cat", sum(p.w for p in out), *out)


def ext(n, lo, w):
    if lo == 0 and w == n.w:
        return n
    assert lo + w <= n.w, (n, lo, w)
    op = n.op
    if op == "const":
        return const(n.a[0] >> lo, w)
    if op == "unk":
        na = n.a
        if na and na[0] == "xor":
            return bitwise("xor", ext(na[1], lo, w), ext(na[2], lo, w))
        return node("unk", w, *((na[0], na[1] + lo) if na else ()))
    if op == "cat":
        out, at, hi = [], 0, lo + w
        for p in n.a:
            pw = p.w
            end = at + pw
            a = lo if lo > at else at
            b = hi if hi < end else end
            if a < b:
                out.append(ext(p, a - at, b - a))
            at = end
            if at >= hi:
                break
        return cat(*out)
    if op == "ext":
        return ext(n.a[0], n.a[1] + lo, w)
    if op == "sext":
        inner = n.a[0]
        iw = inner.w
        if lo + w <= iw:
            return ext(inner, lo, w)
        if lo < iw:
            return sext(ext(inner, lo, iw - lo), w)
        return sext(ext(inner, iw - 1, 1), w)
    if op == "ite":
        na = n.a
        return ite(na[0], ext(na[1], lo, w), ext(na[2], lo, w))
    if lo == 0 and w < 32 and op in ("add", "sub", "mul"):
        ea, eb = ext(n.a[0], 0, w), ext(n.a[1], 0, w)
        if ea.op == "const" and eb.op == "const":
            av, bv = ea.a[0], eb.a[0]
            return const(av + bv if op == "add" else av - bv if op == "sub" else av * bv, w)
    if lo == 0 and w >= 32 and op in ("add", "sub", "mul"):
        na = n.a
        return ARITH[op](ext(na[0], 0, w), ext(na[1], 0, w))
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
    if n.op == "ite" and n.a[1].op == n.a[2].op == "const":
        return ite(n.a[0], sext(n.a[1], w), sext(n.a[2], w))
    if n.op == "cat" and is_const(n.a[-1]) and not n.a[-1].a[0] >> (n.a[-1].w - 1):
        return zext(n, w)
    return node("sext", w, n)


def ite(c, a, b):
    if a is b:
        return a
    cop = c.op
    if cop == "const":
        return a if c.a[0] else b
    if cop == "not":
        return ite(c.a[0], b, a)
    if cop == "eq":
        ca = c.a
        if ca[1].op == "const" and a is ca[0] and a.w <= 32:
            a = ca[1]
    aop, bop = a.op, b.op
    if cop == "unk" or (aop == "unk" and bop == "unk"):
        return node("unk", a.w)
    if aop == "ite" and a.a[0] is c:
        a = a.a[1]
        aop = a.op
    if bop == "ite" and b.a[0] is c:
        b = b.a[2]
        bop = b.op
    if a is b:
        return a
    aw = a.w
    if aw == 1 and aop != "unk" and bop != "unk":
        if aop == "const":
            return either(c, b) if a.a[0] else both(no(c), b)
        if bop == "const":
            return either(no(c), a) if b.a[0] else both(c, a)
    if (aop == "cat" or bop == "cat") and aop != "ptr" and bop != "ptr":
        cuts = sorted(edges(a) | edges(b))
        return cat(*(ite(c, ext(a, lo, hi - lo), ext(b, lo, hi - lo)) for lo, hi in zip(cuts, cuts[1:])))
    return node("ite", aw, c, a, b)


def edges(n):
    nw = n.w
    out = {0, nw}
    op = n.op
    if op == "cat":
        at = 0
        for p in n.a:
            at += p.w
            out.add(at)
    elif op == "const":
        v = n.a[0]
        mask = _CONST_MASK.get(nw)
        if v and v != (mask if mask is not None else (1 << nw) - 1):
            diff = v ^ (v >> 1)
            for i in range(1, nw):
                if (diff >> (i - 1)) & 1:
                    out.add(i)
    return out


def seams(n):
    """Where the parts of a number meet, whatever is in them."""
    out, at = {0, n.w}, 0
    if n.op == "cat":
        for p in n.a:
            at += p.w
            out.add(at)
    return out


def no(c):
    if c.op == "const":
        return const(~c.a[0], 1)
    if c.op == "not":
        return c.a[0]
    if c.op in ("both", "either") and "not" in (c.a[0].op, c.a[1].op):
        return (either if c.op == "both" else both)(no(c.a[0]), no(c.a[1]))
    return node("not", 1, c)


def _bound(p, signed):
    """`(var, lo, hi)` inclusive interval for a constant comparison `p` (or `None`)."""
    neg = p.op == "not"
    q = p.a[0] if neg else p
    op = q.op
    if op == "eq" and not neg and q.a[1].op == "const" and not q.hole:
        v = q.a[1].a[0]
        if signed:
            s = 1 << (q.a[0].w - 1)
            v = (v + s) % (2 * s) - s
        return q.a[0], v, v
    if op != ("slt" if signed else "ult") or q.hole:
        return None
    w = q.a[0].w
    lo, hi = (-(1 << (w - 1)), (1 << (w - 1)) - 1) if signed else (0, (1 << w) - 1)
    def val(c):
        v = c.a[0]
        return v - (1 << w) if signed and (v >> (w - 1)) else v
    if q.a[1].op == "const":
        c = val(q.a[1])
        return (q.a[0], c, hi) if neg else (q.a[0], lo, c - 1)
    if q.a[0].op == "const":
        c = val(q.a[0])
        return (q.a[1], lo, c) if neg else (q.a[1], c + 1, hi)
    return None


def _disjoint_bounds(a, b):
    """True when `a && b` is unsatisfiable by single-variable constant interval bounds (no Node allocation)."""
    ao = a.a[0].op if a.op == "not" and a.a[0].op in ("slt", "ult") else a.op
    bo = b.a[0].op if b.op == "not" and b.a[0].op in ("slt", "ult") else b.op
    if ao in ("slt", "ult", "eq") and bo in ("slt", "ult", "eq") and (ao != "eq" or bo != "eq"):
        if not ("slt" in (ao, bo) and "ult" in (ao, bo)):
            signed = "slt" in (ao, bo)
            ba, bb = _bound(a, signed), _bound(b, signed)
            return ba is not None and bb is not None and ba[0] is bb[0] and max(ba[1], bb[1]) > min(ba[2], bb[2])
    return False


def both(a, b):
    if is_const(a, 0) or is_const(b, 0) or a is no(b) and not a.hole:
        return ZERO
    if is_const(a, 1) or a is b:
        return b
    if is_const(b, 1):
        return a
    if a.op == "ite" and b.op == "ite" and a.a[0] is b.a[0]:
        return ite(a.a[0], both(a.a[1], b.a[1]), both(a.a[2], b.a[2]))
    for x, y in ((a, b), (b, a)):
        if x.op == "ite" and (y is x.a[0] or y is no(x.a[0])) and not y.hole:
            return both(y, x.a[1] if y is x.a[0] else x.a[2])
        if x.op == "eq" and is_const(x.a[1], 0) and y.op == "eq" and is_const(y.a[1], 0) and y.a[0].op == "ext" and y.a[0].a[0] is x.a[0]:
            return x
    if _disjoint_bounds(a, b):
        return ZERO
    return node("both", 1, a, b)


def either(a, b):
    if is_const(a, 1) or is_const(b, 1) or a is no(b) and not a.hole:
        return ONE
    if is_const(a, 0) or a is b:
        return b
    if is_const(b, 0):
        return a
    if a.op == "not" and b.op == "not" and is_const(both(a.a[0], b.a[0]), 0):
        return ONE
    return node("either", 1, a, b)


def write_guard(v, init, depth=0):
    """Condition under which `v` may differ from `init`."""
    if v is init:
        return ZERO
    if v.op == "ite" and depth < 8:
        if v.a[2] is init:
            return both(v.a[0], write_guard(v.a[1], init, depth + 1))
        if v.a[1] is init:
            return both(no(v.a[0]), write_guard(v.a[2], init, depth + 1))
        a = write_guard(v.a[1], init, depth + 1)
        b = write_guard(v.a[2], init, depth + 1)
        if a is ZERO:
            return both(no(v.a[0]), b)
        if b is ZERO:
            return both(v.a[0], a)
    return ONE


def heap_text(v, n, heap, depth=0, heap_name=None):
    """Resolve a temporary heap FString (or ite of them) to `node('text', 64, ...)` or `node('name_text', 64, ...)`."""
    if depth > 24:
        return None
    if is_const(v, 0) and is_const(n, 0):
        return node("text", 64, "")
    if heap_name and v.op == "ptr" and v.a[0] in heap_name and v.a[1] == 0:
        return node("name_text", 64, heap_name[v.a[0]])
    if v.op == "ptr" and v.a[0] in heap and v.a[1] == 0 and n.op == "const" and 1 <= n.a[0] <= 4096:
        block = heap[v.a[0]]
        if all(i in block and block[i].op == "const" for i in range(2 * n.a[0])):
            raw = bytes(block[i].a[0] for i in range(2 * n.a[0]))
            if raw[-2:] == b"\0\0":
                try:
                    return node("text", 64, raw[:-2].decode("utf-16-le"))
                except UnicodeDecodeError:
                    return None
    if v.op == "ite":
        c = v.a[0]
        n1 = n.a[1] if n.op == "ite" and n.a[0] is c else given_facts(n, add_fact(frozenset(), c))
        n2 = n.a[2] if n.op == "ite" and n.a[0] is c else given_facts(n, add_fact(frozenset(), no(c)))
        a = heap_text(v.a[1], n1, heap, depth + 1, heap_name)
        b = heap_text(v.a[2], n2, heap, depth + 1, heap_name)
        if a is not None and b is not None and not (a.op == "text" and b.op == "name_text") and not (a.op == "name_text" and b.op == "text"):
            return ite(c, a, b)
    return None


def dead_ptr(x, freed, cond_heap=None, depth=0):
    """True when every arm of pointer `x` is null/low-page or a freed temporary heap block."""
    if depth > 8:
        return False
    if x.op == "const" and 0 <= x.a[0] < 4096:
        return True
    if x.op == "ptr" and x.a[0] in freed and (not cond_heap or x.a[0] not in cond_heap):
        return True
    if x.op == "ite":
        return dead_ptr(x.a[1], freed, cond_heap, depth + 1) and dead_ptr(x.a[2], freed, cond_heap, depth + 1)
    return False


def disjoint(g, og):
    """True when `g && og` is unsatisfiable."""
    if is_const(both(g, og), 0):
        return True
    fg, fog = add_fact(frozenset(), g), add_fact(frozenset(), og)
    if ZERO in fg or ZERO in fog or any(no(x) in fg for x in fog):
        return True
    return any(is_const(given_facts(x, fg), 0) for x in fog) or any(is_const(given_facts(x, fog), 0) for x in fg)


def same_as(v, init, facts=frozenset(), depth=0, budget=None):
    """True when `v == init` holds on every reachable path under `facts`."""
    if v is init or ZERO in facts:
        return True
    if depth > 10:
        return False
    if budget is None:
        budget = [512]
    if budget[0] <= 0:
        return False
    budget[0] -= 1
    if v.op == "ite":
        c = given_facts(v.a[0], facts, None, 0, False, budget)
        if is_const(c, 1):
            return same_as(v.a[1], init, facts, depth + 1, budget)
        if is_const(c, 0):
            return same_as(v.a[2], init, facts, depth + 1, budget)
        f1, f2 = add_fact(facts, c), add_fact(facts, no(c))
        derived = [f for f in facts if f.op in ("ite", "either") or f.op == "not" and f.a[0].op in ("both", "ite")]
        for x in derived:
            f1 = add_fact(f1, given_facts(x, f1 - {x}, None, 0, False, budget))
            f2 = add_fact(f2, given_facts(x, f2 - {x}, None, 0, False, budget))
        return same_as(v.a[1], init, f1, depth + 1, budget) and same_as(v.a[2], init, f2, depth + 1, budget)
    return is_const(given_facts(same(v, init), facts, None, 0, False, budget), 1)


def add_fact(facts, f):
    """Expand conjunctive path facts so branch conditions can cancel unreachable arms."""
    if f in facts:
        return facts
    fop = f.op
    if fop != "both" and not (fop == "not" and f.a[0].op == "either"):
        return facts | {f}
    out, stack = set(facts), [f]
    while stack:
        x = stack.pop()
        if x in out:
            continue
        out.add(x)
        if x.op == "both":
            stack.extend(x.a)
        elif x.op == "not" and x.a[0].op == "either":
            stack.extend(no(y) for y in x.a[0].a)
    return frozenset(out)


def given_facts(n, facts, seen=None, depth=0, root=False, budget=None):
    """Simplify `n` under known path `facts` within a bounded step budget."""
    if (not facts and not root) or depth > 8:
        return n
    if budget is None:
        budget = [512]
    if budget[0] <= 0:
        return n
    budget[0] -= 1
    if n.w == 1:
        if n in facts:
            return ONE
        if no(n) in facts:
            return ZERO
        if (n.op in ("eq", "slt", "ult") or n.op == "not" and n.a[0].op in ("slt", "ult")) and not n.hole:
            nn = no(n)
            for f in facts:
                if (f.op in ("eq", "slt", "ult") or f.op == "not" and f.a[0].op in ("slt", "ult")) and not f.hole:
                    if _disjoint_bounds(n, f):
                        return ZERO
                    if _disjoint_bounds(nn, f):
                        return ONE
            # Bidirectional unsigned/zero-extended interval check across mixed bit-widths (e.g. u8 Role vs zext32(Role)).
            def _uatom(expr):
                neg_e = expr.op == "not"
                core = expr.a[0] if neg_e else expr
                if core.op not in ("eq", "slt", "ult"):
                    return None
                a, b = core.a
                a_z = a.op == "cat" and len(a.a) == 2 and is_const(a.a[1], 0)
                b_z = b.op == "cat" and len(b.a) == 2 and is_const(b.a[1], 0)
                if core.op == "eq":
                    if b.op == "const":
                        return (neg_e, "eq", a.a[0] if a_z else a, b.a[0])
                    if a.op == "const":
                        return (neg_e, "eq", b.a[0] if b_z else b, a.a[0])
                    return None
                if b.op == "const" and (core.op == "ult" or (a_z and not (b.a[0] >> (b.w - 1)))):
                    return (neg_e, "lt", a.a[0] if a_z else a, b.a[0])
                if a.op == "const" and (core.op == "ult" or (b_z and not (a.a[0] >> (a.w - 1)))):
                    return (neg_e, "gt", b.a[0] if b_z else b, a.a[0])
                return None
            q = _uatom(n)
            if q is not None:
                qneg, qop, qx, qk = q
                lo, hi, neq = 0, (1 << qx.w) - 1, set()
                for f in facts:
                    if f.hole:
                        continue
                    fa = _uatom(f)
                    if fa is None or fa[2] is not qx:
                        continue
                    fneg, fop, _, fk = fa
                    if fop == "eq":
                        if fneg:
                            neq.add(fk)
                        else:
                            lo, hi = max(lo, fk), min(hi, fk)
                    elif fop == "lt":
                        if fneg:
                            lo = max(lo, fk)
                        else:
                            hi = min(hi, fk - 1)
                    elif fop == "gt":
                        if fneg:
                            hi = min(hi, fk)
                        else:
                            lo = max(lo, fk + 1)
                verdict = None
                if lo > hi:
                    verdict = False
                elif qop == "eq":
                    if qk < lo or qk > hi or qk in neq:
                        verdict = False
                    elif lo == hi == qk:
                        verdict = True
                elif qop == "lt":
                    if hi < qk:
                        verdict = True
                    elif lo >= qk:
                        verdict = False
                elif qop == "gt":
                    if lo > qk:
                        verdict = True
                    elif hi <= qk:
                        verdict = False
                if verdict is not None:
                    return (ZERO if verdict else ONE) if qneg else (ONE if verdict else ZERO)
            # Bidirectional signed/sign-extended interval check (e.g. i32 enum/state comparisons).
            def _sval(cnode):
                v = cnode.a[0]
                return v - (1 << cnode.w) if v >> (cnode.w - 1) else v
            def _satom(expr):
                neg_e = expr.op == "not"
                core = expr.a[0] if neg_e else expr
                if core.op not in ("eq", "slt"):
                    return None
                a, b = core.a
                ax = a.a[0] if a.op == "sext" else a
                bx = b.a[0] if b.op == "sext" else b
                if core.op == "eq":
                    if b.op == "const":
                        return (neg_e, "eq", ax, _sval(b))
                    if a.op == "const":
                        return (neg_e, "eq", bx, _sval(a))
                    return None
                if b.op == "const":
                    return (neg_e, "lt", ax, _sval(b))
                if a.op == "const":
                    return (neg_e, "gt", bx, _sval(a))
                return None
            sq = _satom(n)
            if sq is not None:
                qneg, qop, qx, qk = sq
                lo, hi, neq = -(1 << (qx.w - 1)), (1 << (qx.w - 1)) - 1, set()
                for f in facts:
                    if f.hole:
                        continue
                    fa = _satom(f)
                    if fa is None or fa[2] is not qx:
                        continue
                    fneg, fop, _, fk = fa
                    if fop == "eq":
                        if fneg:
                            neq.add(fk)
                        else:
                            lo, hi = max(lo, fk), min(hi, fk)
                    elif fop == "lt":
                        if fneg:
                            lo = max(lo, fk)
                        else:
                            hi = min(hi, fk - 1)
                    elif fop == "gt":
                        if fneg:
                            hi = min(hi, fk)
                        else:
                            lo = max(lo, fk + 1)
                verdict = None
                if lo > hi:
                    verdict = False
                elif qop == "eq":
                    if qk < lo or qk > hi or qk in neq:
                        verdict = False
                    elif lo == hi == qk:
                        verdict = True
                elif qop == "lt":
                    if hi < qk:
                        verdict = True
                    elif lo >= qk:
                        verdict = False
                elif qop == "gt":
                    if lo > qk:
                        verdict = True
                    elif hi <= qk:
                        verdict = False
                if verdict is not None:
                    return (ZERO if verdict else ONE) if qneg else (ONE if verdict else ZERO)
    seen = {} if seen is None else seen
    if n in seen:
        return seen[n]
    if n.op == "ite":
        c = given_facts(n.a[0], facts, seen, depth + 1, False, budget)
        if is_const(c, 1):
            res = given_facts(n.a[1], facts, seen, depth + 1, False, budget)
        elif is_const(c, 0):
            res = given_facts(n.a[2], facts, seen, depth + 1, False, budget)
        else:
            f1 = add_fact(facts, c)
            f2 = add_fact(facts, no(c))
            derived = [f for f in facts if f.op in ("ite", "either") or f.op == "not" and f.a[0].op in ("both", "ite")]
            if derived:
                n1 = frozenset(given_facts(f, f1 - {f}, None, depth + 1, False, budget) for f in derived)
                if ZERO in n1:
                    res = given_facts(n.a[2], f2, None, depth + 1, False, budget)
                else:
                    n2 = frozenset(given_facts(f, f2 - {f}, None, depth + 1, False, budget) for f in derived)
                    if ZERO in n2:
                        res = given_facts(n.a[1], f1, None, depth + 1, False, budget)
                    else:
                        for x in n1:
                            f1 = add_fact(f1, x)
                        for x in n2:
                            f2 = add_fact(f2, x)
                        res = ite(c, given_facts(n.a[1], f1, None, depth + 1, False, budget), given_facts(n.a[2], f2, None, depth + 1, False, budget))
            else:
                res = ite(c, given_facts(n.a[1], f1, None, depth + 1, False, budget), given_facts(n.a[2], f2, None, depth + 1, False, budget))
    elif n.op == "not":
        res = no(given_facts(n.a[0], facts, seen, depth + 1, False, budget))
    elif n.op == "both":
        a = given_facts(n.a[0], facts, seen, depth + 1, False, budget)
        b = given_facts(n.a[1], add_fact(facts, a), None, depth + 1, False, budget) if a is not ZERO else ZERO
        res = both(a, b)
    elif n.op == "either":
        a = given_facts(n.a[0], facts, seen, depth + 1, False, budget)
        b = given_facts(n.a[1], add_fact(facts, no(a)), None, depth + 1, False, budget) if a is not ONE else ONE
        res = either(a, b)
    elif n.op == "eq":
        res = same(given_facts(n.a[0], facts, seen, depth + 1, False, budget), given_facts(n.a[1], facts, seen, depth + 1, False, budget))
    elif n.op in ("ult", "slt"):
        res = less(n.op, given_facts(n.a[0], facts, seen, depth + 1, False, budget), given_facts(n.a[1], facts, seen, depth + 1, False, budget))
    elif n.op == "add":
        res = add(given_facts(n.a[0], facts, seen, depth + 1, False, budget), given_facts(n.a[1], facts, seen, depth + 1, False, budget))
    elif n.op == "sub":
        res = sub(given_facts(n.a[0], facts, seen, depth + 1, False, budget), given_facts(n.a[1], facts, seen, depth + 1, False, budget))
    else:
        res = n
    seen[n] = res
    return res


def bitwise(op, a, b):
    # One of two without a jump: `-(c)` is all ones or none, and `a | (b & -(a == 0))` is `a`, or `b` where `a` is nothing.
    for x, y in ((a, b), (b, a)):
        if op == "and" and y.op == "sext" and y.a[0].w == 1 and (x.op != "const" or (x.w == 64 and BASE <= x.a[0] < image.TRAPS)) and x.w >= 32:
            return ite(y.a[0], x, const(0, x.w))
        if x.op == "ite" and a.w > 1 and all(k.op == "const" and k.a[0] in (0, (1 << a.w) - 1) for k in x.a[1:]):
            return ite(x.a[0], bitwise(op, y, x.a[1]), bitwise(op, y, x.a[2]))
        if op == "or" and y.op == "ite" and is_const(y.a[2], 0) and y.a[0] is same(x, const(0, x.w)):
            return ite(y.a[0], y.a[1], x)
        if op == "or" and x.op == "ite" and y.op == "ite":
            if is_const(x.a[2], 0) and is_const(y.a[2], 0) and (y.a[0] is no(x.a[0]) or x.a[0] is no(y.a[0])):
                return ite(x.a[0], x.a[1], y.a[1])
            if x.a[0] is y.a[0] and is_const(x.a[2], 0) and is_const(y.a[1], 0):
                return ite(x.a[0], x.a[1], y.a[2])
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
        if w == 1 and b.op != "unk":
            return no(b)
    if op == "xor":
        for x, y in ((a, b), (b, a)):
            if x.op == "unk" and x.a:
                if x is y:
                    return const(0, w)
                if x.a[0] == "xor" and y in x.a[1:] and (not y.hole or y.op == "unk" and y.a):
                    return x.a[2] if x.a[1] is y else x.a[1]
        for x, y in ((a, b), (b, a)):
            if x.op == "unk" and x.a and x.a[0] != "xor" and (not y.hole or y.op == "unk" and y.a and y.a[0] != "xor"):
                return node("unk", w, "xor", x, y)
    if "unk" in (a.op, b.op):
        return node("unk", w)
    for x, y in ((a, b), (b, a)):
        # A choice made without a jump: a mask of all ones or none, and what is let through by it.
        if x.op == "ite" and w > 1 and all(k.op == "const" and k.a[0] in (0, (1 << w) - 1) for k in x.a[1:]):
            return ite(x.a[0], bitwise(op, y, x.a[1]), bitwise(op, y, x.a[2]))
        if op == "or" and x.op == "ite" and x.a[0].op == "eq" and x.a[0].a[0] is y and is_const(x.a[0].a[1], 0) and is_const(x.a[2], 0):
            return ite(x.a[0], x.a[1], y)
    if w == 1 and op != "xor":
        return (both if op == "and" else either)(a, b)
    if a is b and not (a.hole and op == "xor"):
        return const(0, w) if op == "xor" else a
    if op == "xor" and not (a.hole or b.hole):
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
    if a.op == "name_len" and b.op == "const" and b.a[0] < 2:
        return ZERO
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
    if a.w == 64 and "sub" in (a.op, b.op):
        # How far one place is from another is a number, though neither place is.
        (one, x), (two, y) = linear(a), linear(b)
        if {k: -v for k, v in one.items()} == two:
            return const(x + y, 64)
    return node("add", a.w, a, b)


def sub(a, b):
    if b.op == "const":
        return add(a, const(-b.a[0], a.w))
    if a is b and not a.hole:
        return const(0, a.w)
    if a.op == b.op == "ptr" and a.a[0] == b.a[0]:
        return const(a.a[1] - b.a[1], 64)
    if is_const(a, 0) and b.op == "cat" and all(is_const(x, 0) for x in b.a[1:]):
        # Nothing less a yes: all ones, or none.
        yes = b.a[0]
        if yes.op == "ite" and is_const(yes.a[1], 1) and is_const(yes.a[2], 0):
            yes = yes.a[0]
        elif yes.op == "ite" and is_const(yes.a[1], 0) and is_const(yes.a[2], 1):
            yes = no(yes.a[0])
        if yes.w == 1:
            return ite(yes, const(-1, a.w), const(0, a.w))
    if "unk" in (a.op, b.op):
        return node("unk", a.w)
    if is_const(a, 0) and b.op == "cat" and b.a[0].w == 1 and len(b.a) == 2 and is_const(b.a[1], 0):
        return sext(b.a[0], a.w)
    return node("sub", a.w, a, b)


def mul(a, b):
    if a.op == "const":
        a, b = b, a
    if a.op == "name_len" and b.op == "const" and b.a[0] < 2:
        return ZERO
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


REGISTERED = frozenset(("class", "function", "property", "struct", "struct_ops", "child", "property_class", "gmalloc"))


def same(a, b):
    """a == b"""
    if a is b and not a.hole:
        return ONE
    if a.op == b.op == "pair":
        return both(same(a.a[0], b.a[0]), same(a.a[1], b.a[1]))
    if a.op == b.op == "const":
        return const(a.a[0] == b.a[0], 1)
    if a.op == "const":
        a, b = b, a
    if a.op == "name_len" and b.op == "const" and b.a[0] < 2:
        return ZERO
    if a.op in REGISTERED and (b.op in REGISTERED or b.op == "const"):
        return ZERO
    if a.op == "ptr" or b.op == "ptr":
        if is_const(b, 0):
            return ZERO
        if a.op == b.op:
            if a.a[0] == b.a[0]:
                return const(a.a[1] == b.a[1], 1)
            if "stack" in (a.a[0], b.a[0]):
                return ZERO
        for x, y in ((a, b), (b, a)):
            if x.op == "ptr" and (x.a[0] == "stack" and x.a[1] < 0 or x.a[0].startswith("heap")) and (
                    y.op == "const" or y.op in REGISTERED
                    or points(y) and not any(p.op == "ptr" and p.a[0] == x.a[0] for p in linear(y)[0])):
                return ZERO
    if a.op == "add" and a.a[1].op == "const" and b.op == "const":
        return same(a.a[0], const(b.a[0] - a.a[1].a[0], a.w))
    if a.op == "ite" and b.op == "const" and (a.a[1].op in ("const", "ptr", "ite") or a.a[2].op in ("const", "ptr", "ite")):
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
    if a.op == "add" and a.a[1].op == b.op == "const":
        return same(a.a[0], const(b.a[0] - a.a[1].a[0], a.w))
    if a.w == 64 and (points(a) or points(b)) and b.op != "const" and not (a.hole or b.hole):
        # Two places in one list are the same where their numbers in it are.
        (one, x), (two, y) = linear(a), linear(b)
        rest = {k: d for k in {**one, **two} if (d := one.get(k, 0) - two.get(k, 0))}
        if not any(points(k) for k in rest) and all((x - y) % abs(d) == 0 for d in rest.values()) and len({abs(d) for d in rest.values()}) == 1:
            step = abs(next(iter(rest.values())))
            left = right = const(0, 64)
            for k, d in sorted(rest.items(), key=lambda t: t[0].n):
                left, right = (add(k, left), right) if d > 0 else (left, add(k, right))
            return same(add(left, const((x - y) // step, 64)), right)
    return node("eq", 1, a, b)


def less(kind, a, b):
    """ult, slt: a < b"""
    if a.op == b.op == "const":
        x, y = a.a[0], b.a[0]
        if kind == "slt":
            x, y = (v - (1 << a.w) if v >> (a.w - 1) else v for v in (x, y))
        return const(x < y, 1)
    if a is b and not a.hole:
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

_PLUS_OFF_RE = re.compile(r"\+0x[0-9a-f]+$")
_CV_PREFIX_RE = re.compile(r"^(?:(?:const|volatile) )+")
_ARRAY_DECL_RE = re.compile(r"(.+?)((?:\[\d+\])+)")


def _strip_field_name(decl, name):
    decl = decl.strip()
    if decl.endswith(name):
        return decl[:-len(name)].strip()
    if (i := decl.find(" " + name + "[")) >= 0:
        return decl[:i].strip() + decl[i + 1 + len(name):]
    return decl
_DIGITS_RE = re.compile(r"\d+")
_WEAK_PTR_RE = re.compile(r"(TWeakObjectPtr|TAutoWeakObjectPtr)<")
_HEAP_ALLOC_RE = re.compile(r"TSizedHeapAllocator<32,FMemory>::ForElementType<(.+?) ?>")
_MEM_STACK_ALLOC_RE = re.compile(r"TMemStackAllocator<\d+>")
_OFFSET_SUFFIX_RE = re.compile(r"\+0x[0-9a-f]+$")
_FNAME_GLOBAL_RE = re.compile(r"[A-Z][A-Z0-9]*_\w+")
_FNAME_SYM_RE = re.compile(r"@@3VFName@@A$")
_LOCAL_GUARD_RE = re.compile(r"\$S\d+")
_LINEAR_OPS = frozenset(("const", "ptr", "add", "sub", "mul", "cat"))


class Places:
    """The named numbers a type is made of: where each lies, how wide it is and what kind of value it holds."""

    def __init__(self, layouts):
        self.layouts, self.made, self.faces, self.max_ends = layouts, {}, {}, {}

    def _lambda_type(self, t):
        if t.startswith("<lambda_") and t.endswith(">") and not self.layouts.known(t):
            if not hasattr(self, "_lambdas"):
                seen = {}
                for k in self.layouts.places:
                    if "::<lambda_" in k:
                        short = k.rsplit("::", 1)[-1]
                        seen[short] = None if short in seen else k
                self._lambdas = {k: v for k, v in seen.items() if v is not None}
            return self._lambdas.get(t, t)
        return t

    def size(self, t):
        if "[" in t and (array := _ARRAY_DECL_RE.fullmatch(t)):
            each, count = array[1].strip(), 1
            for n in _DIGITS_RE.findall(array[2]):
                count *= int(n)
            return self.size(each) * count
        if t.endswith(("*", "&")) or t == "std::nullptr_t":
            return 8
        if t.startswith("enum "):
            sizes = {n for kind, n, *_ in self.layouts._read(t[5:]) if kind == "enum" and n}
            if len(sizes) != 1:
                raise NotPlain("enum of unknown width")
            return sizes.pop()
        if t.startswith("TArray<"):
            alloc = list(arguments(t[7:-1]))[1:]
            if alloc == ["TSizedDefaultAllocator<32>"] or len(alloc) == 1 and _MEM_STACK_ALLOC_RE.fullmatch(alloc[0]):
                return 16
        if t.startswith("TEnumAsByte<"):
            return 1
        t = self._lambda_type(t)
        try:
            return SIZES.get(t) or self.layouts.size(t)
        except Unanswered:
            raise NotPlain("no layout: " + t) from None

    def of(self, t):
        if t not in self.made:
            self.made[t] = None
            try:
                parts = list(self.parts(t, 0, "", 0))
            except BaseException:
                self.made.pop(t, None)
                raise
            # The other faces of a union say again what its first one holds.
            self.faces[t] = [p._replace(kind=p.kind[5:]) for p in parts if p.kind.startswith("face:")]
            merged = self.merge([p for p in parts if not p.kind.startswith("face:")])
            self.made[t] = merged
            ends = []
            best = 0
            for leaf in merged:
                end = leaf.at + leaf.width
                if end > best:
                    best = end
                ends.append(best)
            self.max_ends[t] = ends
        if self.made[t] is None:
            raise NotPlain("a type inside itself: " + t)
        return self.made[t]

    def rows(self, t, at=0, depth=0):
        """The rows of a known length inside a type, outer ones first: `(where, how far apart, how many)`."""
        if t in ("FString", "FName") or t in NUMBERS or t.endswith(("*", "&")) or t.startswith(("TEnumAsByte<", "enum ")) or (t.startswith("TArray<") and self.size(t) == 16) or depth > 12:
            return
        try:
            _, fields, _ = self.layouts.of(t)
        except Unanswered:
            return
        for name, (off, n, _, bits, decl) in fields.items():
            if bits:
                continue
            each, count = re.sub(r"^(?:(?:const|volatile) )+", "", decl.removesuffix(name).strip()), 1
            if row := re.fullmatch(r"(.+?) " + re.escape(name) + r"((?:\[\d+\])+)", decl.strip()):
                each = re.sub(r"^(?:(?:const|volatile) )+", "", row[1])
                for k in re.findall(r"\d+", row[2]):
                    count *= int(k)
                if not count or n % count:
                    continue
                yield at + off, n // count, count
            for i in range(min(count, 64)):
                yield from self.rows(each, at + off + i * (n // count), depth + 1)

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
        # The words of the type itself; those of what it is made from are part of its name.
        t = t.strip()
        if t.startswith(("const ", "volatile ")):
            t = _CV_PREFIX_RE.sub("", t)
        t = self._lambda_type(t)
        if "[" in t and (array := _ARRAY_DECL_RE.fullmatch(t)):
            each, count = array[1].strip(), 1
            for n in _DIGITS_RE.findall(array[2]):
                count *= int(n)
            # A frame writes a table of rows as one list.
            if count > 64:
                yield Leaf(at, 8 * self.size(each) * count, "clash", (path,), "")
                return
            step = 8 * self.size(each)
            for i in range(count):
                yield from self.parts(each, at + step * i, f"{path}.{i}", depth + 1)
            return
        if t.endswith("*") or t == "std::nullptr_t":
            yield Leaf(at, 64, "obj", (path,), "void" if t == "std::nullptr_t" else t[:-1].strip())
        elif t.endswith("&"):
            yield Leaf(at, 64, "obj", (path,), t[:-1].strip())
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
            yield Leaf(at, 64, "data", (path + "#data",), "wchar_t" if t == "FString" else next(arguments(t[7:-1])))
            yield Leaf(at + 64, 32, "i32", (path + "#num",), "")
            yield Leaf(at + 96, 32, "i32", (path + "#max",), "")
        elif t.startswith("TIndirectArray<") and self.size(t) == 16:
            # A list of where its things are, kept without saying of what kind.
            yield Leaf(at, 64, "data", (path + ".Array#data",), next(arguments(t[15:-1])) + " *")
            yield Leaf(at + 64, 32, "i32", (path + ".Array#num",), "")
            yield Leaf(at + 96, 32, "i32", (path + ".Array#max",), "")
        elif t.startswith("TTransArray<") and self.size(t) == 24:
            # A list that knows whose it is: what it holds stands one deeper in a frame.
            yield Leaf(at, 64, "data", (path + ".Items.Data#data",), next(arguments(t[12:-1])))
            yield Leaf(at + 64, 32, "i32", (path + ".Items.Data#num",), "")
            yield Leaf(at + 96, 32, "i32", (path + ".Items.Capacity",), "")
            yield Leaf(at + 128, 64, "obj", (path + ".Owner",), "UObject")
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
            if t.startswith("TWeakObjectPtr<"):
                own = next(arguments(t[15:-1]))
                for part in self.parts("FWeakObjectPtr", at, path, depth + 1):
                    yield part._replace(to=own) if part.paths[0].endswith(".ObjectIndex") else part
                return
            if t.startswith("TSubobjectPtr<"):
                own = next(arguments(t[14:-1]))
                for part in self.parts(fields["Object"][4].removesuffix("Object").strip(), at, path + ".Object", depth + 1) if "Object" in fields else ():
                    yield part._replace(to=own)
                return
            if (weak := _WEAK_PTR_RE.match(t)):
                # Two numbers. The first is the place in the engine's list of every object of the thing its type names.
                own = next(arguments(t[weak.end():-1]))
                for part in self.parts("FWeakObjectPtr", at, path, depth + 1):
                    yield part._replace(to=own) if part.paths[0].endswith(".ObjectIndex") else part
                return
            if path.endswith(".Hash.InlineData.0"):
                # A map's one place in itself: a number, kept as bytes.
                yield Leaf(at, 32, "i32", (path,), "")
                return
            if t.startswith("TSizedHeapAllocator<") and (heap := _HEAP_ALLOC_RE.fullmatch(t)):
                # Where the things lie is kept without saying of what kind they are. Its own name says it.
                yield Leaf(at, 64, "obj", (path + ".Data",), heap[1])
                return
            if t.startswith("TSparseArray<"):
                depths, own = 0, t[13:]
                for k, c in enumerate(own):
                    depths += (c == "<") - (c == ">")
                    if c == "," and not depths:
                        # As the layouts spell it, blanks and all.
                        own = own[:k]
                        break
                for name, (off, n, bit, bits, decl) in fields.items():
                    for part in self.parts(_strip_field_name(decl, name), at + 8 * off, f"{path}.{name}", depth + 1):
                        yield part._replace(to=own) if part.kind == "data" else part
                return
            taken = []
            max_hi = 0
            for name, (off, n, bit, bits, decl) in fields.items():
                where = f"{path}.{name}"
                lo = 8 * off + bit
                hi = lo + (bits or 8 * n)
                again = False
                if lo < max_hi:
                    for a, b in taken:
                        if lo < b and a < hi:
                            again = True
                            break
                if hi > max_hi:
                    max_hi = hi
                taken.append((lo, hi))
                if t == "FTransform" and decl.startswith("__m128 "):
                    # Four numbers, said as the frame says them: a quaternion, or a vector with a fourth nobody names.
                    found = [Leaf(at + lo + 32 * i, 32, "f32", (f"{where}.{x}",), "") for i, x in enumerate("XYZW")]
                elif bits:
                    found = [Leaf(at + lo, bits, "bool" if bits == 1 else f"bits{bits}", (where,), "")]
                else:
                    try:
                        found = list(self.parts(_strip_field_name(decl, name), at + lo, where, depth + 1))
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
Meaning = namedtuple("Meaning", "sig kind building gives result writes reads calls kinds lists name grown", defaults=(frozenset(),))


class Loop:
    """What a loop carries from round to round: each name's first value and its next one, and when it ends."""

    def __init__(self, head):
        self.head, self.places, self.pieces, self.steps = head, {}, set(), {}
        self.vars, self.first, self.next, self.ends, self.calls = {}, {}, {}, [], ()
        self.isa, self.bad_isa = [], set()


@functools.lru_cache(maxsize=1)
def native_flow():
    flow = image.native_lib().ark_flow
    flow.argtypes = [ctypes.c_uint64] * 2 + [ctypes.c_void_p, ctypes.c_uint64] * 5
    flow.restype = ctypes.c_uint64
    return flow


def _flow_sets(start, before, after):
    order = list(after)
    index = {b: i for i, b in enumerate(order)}
    n = len(order)
    if n == 1:
        return {start: None}, index, (1,), 1
    width = (n + 63) // 64
    get_idx = index.__getitem__

    def graph(links):
        out = [0] * (n + 1)
        out[0] = n + 1
        ext = out.extend
        for i, b in enumerate(order, 1):
            ext(map(get_idx, links[b]))
            out[i] = len(out)
        return array("Q", out)

    first = array("Q", [0]) * (width * n)
    last = array("Q", [0]) * (width * n)
    meet = array("Q", [0]) * n
    incoming, outgoing = graph(before), graph(after)
    if native_flow()(n, index[start], *incoming.buffer_info(), *outgoing.buffer_info(),
                      *first.buffer_info(), *last.buffer_info(), *meet.buffer_info()) != 1:
        raise RuntimeError("failed to compute native control flow")
    joins = {}
    for i, b in enumerate(order):
        p = meet[i]
        if p <= n:
            joins[b] = order[p] if p < n else None
        else:
            # Multiple choices in a region with no exit. Preserve the reader's set iteration order.
            def members(row):
                return {x for j, x in enumerate(order) if last[row * width + j // 64] & (1 << (j % 64))}
            choices = members(i)
            joins[b] = next((x for x in choices - {b} if len(members(index[x])) == len(choices) - 1), None)
    return joins, index, first, width


# A retained Capstone operand keeps its whole ctypes detail record alive. The
# reader revisits blocks, so copy just the decoded x64 fields it actually uses.
AddressParts = namedtuple("AddressParts", "segment base index scale disp")
DecodedOperand = namedtuple("DecodedOperand", "type size reg imm mem")
DecodedInstruction = namedtuple("DecodedInstruction", "address size mnemonic prefix operands reg_name")


def decoded_instruction(insn, register_name):
    operands = []
    for op in insn.operands:
        mem = None
        if op.type == x86.X86_OP_MEM:
            m = op.mem
            mem = AddressParts(m.segment, m.base, m.index, m.scale, m.disp)
        operands.append(DecodedOperand(op.type, op.size, op.reg, op.imm, mem))
    return DecodedInstruction(insn.address, insn.size, sys.intern(insn.mnemonic), bytes(insn.prefix),
                              tuple(operands), register_name)


_cs_disasm_iter = _cs.cs_disasm_iter
_cs_disasm_iter.argtypes = [ctypes.c_size_t, ctypes.POINTER(ctypes.c_void_p), ctypes.POINTER(ctypes.c_size_t),
                            ctypes.POINTER(ctypes.c_uint64), ctypes.c_void_p]
_cs_disasm_iter.restype = ctypes.c_bool
_cs_malloc = _cs.cs_malloc
_cs_malloc.restype = ctypes.c_void_p
_cs_free = _cs.cs_free
_cs_free.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
_PyBytes_AsString = ctypes.pythonapi.PyBytes_AsString
_PyBytes_AsString.argtypes = [ctypes.py_object]
_PyBytes_AsString.restype = ctypes.c_void_p
_MNEMONICS = {}
_PREFIXES = {0: b"\x00\x00\x00\x00", 0xF0: b"\xf0\x00\x00\x00", 0xF2: b"\xf2\x00\x00\x00", 0xF3: b"\xf3\x00\x00\x00"}
_EMPTY_OPS = ()
_CS_LAYOUT = None
_BLOOD_REG_NAMES = (
    "",
    "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi",
    "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15",
    "eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi",
    "r8d", "r9d", "r10d", "r11d", "r12d", "r13d", "r14d", "r15d",
    "ax", "cx", "dx", "bx", "sp", "bp", "si", "di",
    "r8w", "r9w", "r10w", "r11w", "r12w", "r13w", "r14w", "r15w",
    "al", "cl", "dl", "bl", "spl", "bpl", "sil", "dil",
    "r8b", "r9b", "r10b", "r11b", "r12b", "r13b", "r14b", "r15b",
    "ah", "ch", "dh", "bh",
    "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7",
    "xmm8", "xmm9", "xmm10", "xmm11", "xmm12", "xmm13", "xmm14", "xmm15",
    "rip", "gs", "fs",
)
_BLOOD_TO_CS_REG = tuple(0 if not n else getattr(x86, "X86_REG_" + n.upper()) for n in _BLOOD_REG_NAMES)


def _cs_field_ok(cls, fields, name, offset, size, signed=None, elem_type=None, length=None):
    field_desc = getattr(cls, name, None)
    field_type = fields.get(name)
    if field_desc is None or field_type is None:
        return False
    if field_desc.offset != offset or ctypes.sizeof(field_type) != size:
        return False
    if signed is not None and (field_type(-1).value < 0) is not signed:
        return False
    if elem_type is not None and getattr(field_type, "_type_", None) is not elem_type:
        return False
    if length is not None and getattr(field_type, "_length_", None) != length:
        return False
    return True


def _cs_layout(raw_ptr):
    """Derive exact x86-64 struct offsets once from Capstone's ctypes definitions."""
    global _CS_LAYOUT
    if _CS_LAYOUT is not None:
        return _CS_LAYOUT
    if sys.byteorder != "little":
        return None
    from capstone import _cs_detail
    insn_view = ctypes.cast(raw_ptr, ctypes.POINTER(_cs_insn)).contents
    if not insn_view.detail:
        return None
    x86_cls = type(insn_view.detail.contents.arch.x86)
    op_cls = x86.X86Op
    mem_cls = x86.X86OpMem
    val_cls = op_cls._fields_[1][1]
    insn_fields = dict(_cs_insn._fields_)
    x86_fields = dict(x86_cls._fields_)
    op_fields = dict(op_cls._fields_)
    val_fields = dict(val_cls._fields_)
    mem_fields = dict(mem_cls._fields_)
    op_stride = ctypes.sizeof(op_cls)
    if not (
        _cs_field_ok(_cs_insn, insn_fields, "address", 8, 8, signed=False)
        and _cs_field_ok(_cs_insn, insn_fields, "size", 16, 2, signed=False)
        and _cs_field_ok(_cs_insn, insn_fields, "mnemonic", _cs_insn.mnemonic.offset, 32,
                         elem_type=ctypes.c_char, length=32)
        and _cs_field_ok(x86_cls, x86_fields, "prefix", 0, 4,
                         elem_type=ctypes.c_ubyte, length=4)
        and _cs_field_ok(x86_cls, x86_fields, "op_count", 64, 1, signed=False)
        and _cs_field_ok(op_cls, op_fields, "type", 0, 4, signed=False)
        and _cs_field_ok(op_cls, op_fields, "value", 8, ctypes.sizeof(val_cls))
        and _cs_field_ok(op_cls, op_fields, "size", 32, 1, signed=False)
        and _cs_field_ok(val_cls, val_fields, "reg", 0, 4, signed=False)
        and _cs_field_ok(val_cls, val_fields, "imm", 0, 8, signed=True)
        and _cs_field_ok(val_cls, val_fields, "mem", 0, 24)
        and _cs_field_ok(mem_cls, mem_fields, "segment", 0, 4, signed=False)
        and _cs_field_ok(mem_cls, mem_fields, "base", 4, 4, signed=False)
        and _cs_field_ok(mem_cls, mem_fields, "index", 8, 4, signed=False)
        and _cs_field_ok(mem_cls, mem_fields, "scale", 12, 4, signed=True)
        and _cs_field_ok(mem_cls, mem_fields, "disp", 16, 8, signed=True)
        and op_stride >= 33
        and getattr(x86_fields.get("operands"), "_type_", None) is op_cls
    ):
        return None
    x86_off = _cs_detail.arch.offset
    _CS_LAYOUT = (
        ctypes.sizeof(_cs_insn),
        ctypes.sizeof(_cs_detail),
        _cs_insn.address.offset,
        _cs_insn.size.offset,
        _cs_insn.mnemonic.offset,
        x86_off + x86_cls.prefix.offset,
        x86_off + x86_cls.op_count.offset,
        x86_off + x86_cls.operands.offset,
        op_stride,
        struct.Struct("<8xQH").unpack_from,
        struct.Struct("<I60xB").unpack_from,
        struct.Struct("<I4xIIIiqB").unpack_from,
        struct.Struct("<I").pack,
    )
    return _CS_LAYOUT


class _CapstoneStream:
    """Reuses one C `_cs_insn` buffer via `cs_disasm_iter`, avoiding CsInsn and ctypes detail copies."""

    def __init__(self, md, register_name):
        self.csh = md.csh
        self.register_name = register_name
        self.raw_ptr = _cs_malloc(self.csh)
        if not self.raw_ptr:
            raise MemoryError("cs_malloc failed")
        self.insn = ctypes.cast(self.raw_ptr, ctypes.POINTER(_cs_insn)).contents
        self._p_buf = ctypes.c_void_p(0)
        self._p_size = ctypes.c_size_t(0)
        self._p_addr = ctypes.c_uint64(0)
        self._r_buf = ctypes.byref(self._p_buf)
        self._r_size = ctypes.byref(self._p_size)
        self._r_addr = ctypes.byref(self._p_addr)
        self._code = None
        self._buf = None
        self._buf_addr = 0
        self._buf_len = 0
        self._bl_out = array("q", [0]) * (256 * 16)
        self._bl_mbuf = ctypes.create_string_buffer(256 * 20)
        self._bl_mmv = memoryview(self._bl_mbuf).cast("B")
        self.hit_stop = False
        layout = _cs_layout(self.raw_ptr)
        self._layout = layout
        if layout is not None:
            insn_sz, detail_sz, addr_off, size_off, mnem_off, prefix_off, op_cnt_off, ops_off, op_stride, hdr_unpack, meta_unpack, op_unpack, pfx_pack = layout
            detail_ptr_addr = ctypes.addressof(self.insn.detail.contents)
            self._insn_buf = (ctypes.c_char * insn_sz).from_address(self.raw_ptr)
            self._detail_buf = (ctypes.c_char * detail_sz).from_address(detail_ptr_addr)
            self._insn_mv = memoryview(self._insn_buf).cast("B")
            self._detail_mv = memoryview(self._detail_buf).cast("B")
            self._mnem_end = mnem_off + 32
            self._prefix_end = prefix_off + 4

    def __del__(self):
        self._insn_mv = None
        self._detail_mv = None
        self._insn_buf = None
        self._detail_buf = None
        raw_ptr = getattr(self, "raw_ptr", None)
        if raw_ptr:
            self.raw_ptr = None
            _cs_free(ctypes.c_void_p(raw_ptr), 1)

    def _bind(self, code):
        if code is self._code:
            return self._buf_addr, self._buf_len
        total = len(code)
        if type(code) is bytes:
            # Stable ABI pointer directly to the immutable bytes backing store (handles embedded NULs).
            buf = None
            addr = _PyBytes_AsString(code) or 0
        else:
            buf = (ctypes.c_uint8 * total).from_buffer_copy(code)
            addr = ctypes.addressof(buf)
        self._code = code
        self._buf = buf
        self._buf_addr = addr
        self._buf_len = total
        return addr, total

    def _decode_one_mv(self, insn_mv, detail_mv, addr, size):
        _, _, _, _, mnem_off, prefix_off, op_cnt_off, ops_off, op_stride, _, meta_unpack, op_unpack, pfx_pack = self._layout
        op_mem = x86.X86_OP_MEM
        op_new = DecodedOperand
        mem_new = AddressParts
        pfx_u32, count = meta_unpack(detail_mv, prefix_off)
        if count == 0:
            ops = _EMPTY_OPS
        elif count == 1:
            otype, reg, base, index, scale, disp, osize = op_unpack(detail_mv, ops_off)
            u = reg | (base << 32)
            imm = u - 0x10000000000000000 if u >= 0x8000000000000000 else u
            if otype == op_mem:
                ops = (op_new(otype, osize, reg, imm, mem_new(reg, base, index, scale, disp)),)
            else:
                ops = (op_new(otype, osize, reg, imm, None),)
        elif count == 2:
            otype0, reg0, base0, index0, scale0, disp0, osize0 = op_unpack(detail_mv, ops_off)
            u0 = reg0 | (base0 << 32)
            imm0 = u0 - 0x10000000000000000 if u0 >= 0x8000000000000000 else u0
            d0 = op_new(otype0, osize0, reg0, imm0,
                        mem_new(reg0, base0, index0, scale0, disp0) if otype0 == op_mem else None)
            otype1, reg1, base1, index1, scale1, disp1, osize1 = op_unpack(detail_mv, ops_off + op_stride)
            u1 = reg1 | (base1 << 32)
            imm1 = u1 - 0x10000000000000000 if u1 >= 0x8000000000000000 else u1
            d1 = op_new(otype1, osize1, reg1, imm1,
                        mem_new(reg1, base1, index1, scale1, disp1) if otype1 == op_mem else None)
            ops = (d0, d1)
        else:
            ops_list = []
            off = ops_off
            for _ in range(count):
                otype, reg, base, index, scale, disp, osize = op_unpack(detail_mv, off)
                u = reg | (base << 32)
                imm = u - 0x10000000000000000 if u >= 0x8000000000000000 else u
                ops_list.append(op_new(otype, osize, reg, imm,
                                       mem_new(reg, base, index, scale, disp) if otype == op_mem else None))
                off += op_stride
            ops = tuple(ops_list)
        raw_mnem = insn_mv[mnem_off:self._mnem_end].tobytes().split(b"\x00", 1)[0]
        mnem = _MNEMONICS.get(raw_mnem)
        if mnem is None:
            mnem = sys.intern(raw_mnem.decode("ascii"))
            _MNEMONICS[raw_mnem] = mnem
        pfx_bytes = _PREFIXES.get(pfx_u32)
        if pfx_bytes is None:
            pfx_bytes = pfx_pack(pfx_u32)
            _PREFIXES[pfx_u32] = pfx_bytes
        return DecodedInstruction(addr, size, mnem, pfx_bytes, ops, self.register_name)

    def iter_from(self, code, start, at, stop_at=None):
        off = at - start
        buf_addr, total = self._bind(code)
        if off < 0 or off >= total:
            self.hit_stop = False
            return
        p_buf = self._p_buf
        p_size = self._p_size
        p_addr = self._p_addr
        p_buf.value = buf_addr + off
        p_size.value = total - off
        p_addr.value = at
        r_buf = self._r_buf
        r_size = self._r_size
        r_addr = self._r_addr
        csh = self.csh
        raw_ptr = self.raw_ptr
        disasm_iter = _cs_disasm_iter
        self.hit_stop = False
        if self._layout is not None:
            hdr_unpack = self._layout[9]
            insn_mv = self._insn_mv
            detail_mv = self._detail_mv
            decode_one = self._decode_one_mv
            while disasm_iter(csh, r_buf, r_size, r_addr, raw_ptr):
                addr, size = hdr_unpack(insn_mv, 0)
                if stop_at is not None and addr in stop_at:
                    self.hit_stop = True
                    break
                yield decode_one(insn_mv, detail_mv, addr, size)
            return
        insn = self.insn
        reg_name = self.register_name
        intern = sys.intern
        mnemonics = _MNEMONICS
        mnemonics_get = mnemonics.get
        op_mem = x86.X86_OP_MEM
        op_new = DecodedOperand
        mem_new = AddressParts
        insn_new = DecodedInstruction
        empty_ops = _EMPTY_OPS
        detail_ptr = insn.detail
        while disasm_iter(csh, r_buf, r_size, r_addr, raw_ptr):
            addr = insn.address
            if stop_at is not None and addr in stop_at:
                self.hit_stop = True
                break
            x = detail_ptr.contents.arch.x86
            raw_ops = x.operands
            count = x.op_count
            if count == 0:
                ops = empty_ops
            else:
                ops_list = []
                for idx in range(count):
                    op = raw_ops[idx]
                    otype = op.type
                    v = op.value
                    if otype == op_mem:
                        m = v.mem
                        ops_list.append(op_new(otype, op.size, v.reg, v.imm,
                                               mem_new(m.segment, m.base, m.index, m.scale, m.disp)))
                    else:
                        ops_list.append(op_new(otype, op.size, v.reg, v.imm, None))
                ops = tuple(ops_list)
            raw_mnem = insn.mnemonic
            mnem = mnemonics_get(raw_mnem)
            if mnem is None:
                mnem = intern(raw_mnem.decode("ascii"))
                mnemonics[raw_mnem] = mnem
            yield insn_new(addr, insn.size, mnem, bytes(x.prefix), ops, reg_name)

    def scan_ways(self, reader, code, start, end, insns, heads, todo, tables, straight):
        """Decode all reachable blocks directly using compiled Blood `ark_decode_stream` with Capstone fallback."""
        if self._layout is None:
            return False
        buf_addr, total = self._bind(code)
        bl_decode = image.native_lifter().ark_decode_block
        bl_out = self._bl_out
        bl_out_ptr, bl_out_len = bl_out.buffer_info()
        bl_mbuf = self._bl_mbuf
        bl_mmv = self._bl_mmv
        bl_mbuf_len = len(bl_mbuf)
        to_cs = _BLOOD_TO_CS_REG
        p_buf = self._p_buf
        p_size = self._p_size
        p_addr = self._p_addr
        r_buf = self._r_buf
        r_size = self._r_size
        r_addr = self._r_addr
        csh = self.csh
        raw_ptr = self.raw_ptr
        disasm_iter = _cs_disasm_iter
        _, _, _, _, mnem_off, prefix_off, op_cnt_off, ops_off, op_stride, hdr_unpack, meta_unpack, op_unpack, pfx_pack = self._layout
        mnem_end = self._mnem_end
        insn_mv = self._insn_mv
        detail_mv = self._detail_mv
        op_mem = x86.X86_OP_MEM
        op_imm = x86.X86_OP_IMM
        op_new = tuple.__new__
        op_cls = DecodedOperand
        mem_cls = AddressParts
        insn_cls = DecodedInstruction
        empty_ops = _EMPTY_OPS
        reg_name = self.register_name
        mnemonics = _MNEMONICS
        mnemonics_get = mnemonics.get
        prefixes = _PREFIXES
        prefixes_get = prefixes.get
        intern = sys.intern
        pop_todo = todo.pop
        push_todo = todo.append
        add_head = heads.add
        add_straight = straight.add
        while todo:
            at = pop_todo()
            if at in insns:
                continue
            off = at - start
            here = []
            stopped = False
            if 0 <= off < total:
                # Fast path: decode straight-line block in pure compiled Blood.
                cur_off = off
                cur_addr = at
                while cur_off < total and not stopped:
                    cnt = bl_decode(buf_addr + cur_off, total - cur_off, cur_addr, bl_out_ptr, bl_out_len, bl_mbuf, bl_mbuf_len)
                    if cnt == 0:
                        break
                    for k in range(cnt):
                        b = k * 16
                        addr = bl_out[b]
                        if addr in insns:
                            stopped = True
                            break
                        size = bl_out[b + 1]
                        count = bl_out[b + 2]
                        moff = bl_out[b + 3]
                        mlen = bl_out[b + 4]
                        raw_mnem = bl_mmv[moff : moff + mlen].tobytes()
                        name = mnemonics_get(raw_mnem)
                        if name is None:
                            name = intern(raw_mnem.decode("ascii"))
                            mnemonics[raw_mnem] = name
                        pfx_u32 = bl_out[b + 11]
                        pfx_bytes = prefixes_get(pfx_u32)
                        if pfx_bytes is None:
                            pfx_bytes = pfx_pack(pfx_u32)
                            prefixes[pfx_u32] = pfx_bytes
                        if count == 0:
                            ops = empty_ops
                        elif count == 1:
                            pk0 = bl_out[b + 5]
                            v0 = bl_out[b + 6]
                            t0 = pk0 & 0xFF
                            s0 = (pk0 >> 8) & 0xFF
                            if t0 == op_mem:
                                r0 = to_cs[(pk0 >> 24) & 0xFF]
                                ops = (op_new(op_cls, (t0, s0, r0, v0, op_new(mem_cls, (r0, to_cs[(pk0 >> 32) & 0xFF], to_cs[(pk0 >> 40) & 0xFF], (pk0 >> 48) & 0xFF, v0)))),)
                            else:
                                ops = (op_new(op_cls, (t0, s0, to_cs[(pk0 >> 16) & 0xFF], v0, None)),)
                        elif count == 2:
                            pk0 = bl_out[b + 5]
                            v0 = bl_out[b + 6]
                            t0 = pk0 & 0xFF
                            s0 = (pk0 >> 8) & 0xFF
                            if t0 == op_mem:
                                r0 = to_cs[(pk0 >> 24) & 0xFF]
                                d0 = op_new(op_cls, (t0, s0, r0, v0, op_new(mem_cls, (r0, to_cs[(pk0 >> 32) & 0xFF], to_cs[(pk0 >> 40) & 0xFF], (pk0 >> 48) & 0xFF, v0))))
                            else:
                                d0 = op_new(op_cls, (t0, s0, to_cs[(pk0 >> 16) & 0xFF], v0, None))
                            pk1 = bl_out[b + 7]
                            v1 = bl_out[b + 8]
                            t1 = pk1 & 0xFF
                            s1 = (pk1 >> 8) & 0xFF
                            if t1 == op_mem:
                                r1 = to_cs[(pk1 >> 24) & 0xFF]
                                d1 = op_new(op_cls, (t1, s1, r1, v1, op_new(mem_cls, (r1, to_cs[(pk1 >> 32) & 0xFF], to_cs[(pk1 >> 40) & 0xFF], (pk1 >> 48) & 0xFF, v1))))
                            else:
                                d1 = op_new(op_cls, (t1, s1, to_cs[(pk1 >> 16) & 0xFF], v1, None))
                            ops = (d0, d1)
                        else:
                            ops_list = []
                            for oi in range(count):
                                pk = bl_out[b + 5 + oi * 2]
                                val = bl_out[b + 6 + oi * 2]
                                ot = pk & 0xFF
                                osz = (pk >> 8) & 0xFF
                                if ot == op_mem:
                                    seg_r = to_cs[(pk >> 24) & 0xFF]
                                    ops_list.append(op_new(op_cls, (ot, osz, seg_r, val, op_new(mem_cls, (seg_r, to_cs[(pk >> 32) & 0xFF], to_cs[(pk >> 40) & 0xFF], (pk >> 48) & 0xFF, val)))))
                                else:
                                    ops_list.append(op_new(op_cls, (ot, osz, to_cs[(pk >> 16) & 0xFF], val, None)))
                            ops = tuple(ops_list)
                        insn = op_new(insn_cls, (addr, size, name, pfx_bytes, ops, reg_name))
                        insns[addr] = insn
                        here.append(insn)
                        cur_off = (addr + size) - start
                        cur_addr = addr + size
                        if name == "ret" or name == "int3":
                            stopped = True
                            break
                        if name[0] == "j":
                            stopped = True
                            op0 = ops[0]
                            if op0.type != op_imm:
                                if table := reader.jump_table(here, at, insns):
                                    tables[addr] = at, table
                                    for t in table[2]:
                                        add_straight(t)
                                        if t not in heads:
                                            add_head(t)
                                            if start <= t < end and t not in insns:
                                                push_todo(t)
                                break
                            target = op0.imm
                            add_straight(target)
                            if target not in heads:
                                add_head(target)
                                if start <= target < end and target not in insns:
                                    push_todo(target)
                            if name != "jmp":
                                fall = addr + size
                                if fall not in heads:
                                    add_head(fall)
                                    if start <= fall < end and fall not in insns:
                                        push_todo(fall)
                            break
                if stopped:
                    continue
                off = cur_off
                at = cur_addr
            if 0 <= off < total:
                p_buf.value = buf_addr + off
                p_size.value = total - off
                p_addr.value = at
                while disasm_iter(csh, r_buf, r_size, r_addr, raw_ptr):
                    addr, size = hdr_unpack(insn_mv, 0)
                    if addr in insns:
                        stopped = True
                        break
                    pfx_u32, count = meta_unpack(detail_mv, prefix_off)
                    if count == 0:
                        ops = empty_ops
                    elif count == 1:
                        otype, reg, base, index, scale, disp, osize = op_unpack(detail_mv, ops_off)
                        u = reg | (base << 32)
                        imm = u - 0x10000000000000000 if u >= 0x8000000000000000 else u
                        if otype == op_mem:
                            ops = (op_new(op_cls, (otype, osize, reg, imm, op_new(mem_cls, (reg, base, index, scale, disp)))),)
                        else:
                            ops = (op_new(op_cls, (otype, osize, reg, imm, None)),)
                    elif count == 2:
                        otype0, reg0, base0, index0, scale0, disp0, osize0 = op_unpack(detail_mv, ops_off)
                        u0 = reg0 | (base0 << 32)
                        imm0 = u0 - 0x10000000000000000 if u0 >= 0x8000000000000000 else u0
                        d0 = op_new(op_cls, (otype0, osize0, reg0, imm0,
                                    op_new(mem_cls, (reg0, base0, index0, scale0, disp0)) if otype0 == op_mem else None))
                        otype1, reg1, base1, index1, scale1, disp1, osize1 = op_unpack(detail_mv, ops_off + op_stride)
                        u1 = reg1 | (base1 << 32)
                        imm1 = u1 - 0x10000000000000000 if u1 >= 0x8000000000000000 else u1
                        d1 = op_new(op_cls, (otype1, osize1, reg1, imm1,
                                    op_new(mem_cls, (reg1, base1, index1, scale1, disp1)) if otype1 == op_mem else None))
                        ops = (d0, d1)
                    else:
                        ops_list = []
                        op_off = ops_off
                        for _ in range(count):
                            otype, reg, base, index, scale, disp, osize = op_unpack(detail_mv, op_off)
                            u = reg | (base << 32)
                            imm = u - 0x10000000000000000 if u >= 0x8000000000000000 else u
                            ops_list.append(op_new(op_cls, (otype, osize, reg, imm,
                                                   op_new(mem_cls, (reg, base, index, scale, disp)) if otype == op_mem else None)))
                            op_off += op_stride
                        ops = tuple(ops_list)
                    raw_mnem = insn_mv[mnem_off:mnem_end].tobytes().split(b"\x00", 1)[0]
                    name = mnemonics_get(raw_mnem)
                    if name is None:
                        name = intern(raw_mnem.decode("ascii"))
                        mnemonics[raw_mnem] = name
                    pfx_bytes = prefixes_get(pfx_u32)
                    if pfx_bytes is None:
                        pfx_bytes = pfx_pack(pfx_u32)
                        prefixes[pfx_u32] = pfx_bytes
                    insn = op_new(insn_cls, (addr, size, name, pfx_bytes, ops, reg_name))
                    insns[addr] = insn
                    here.append(insn)
                    if name == "ret" or name == "int3":
                        stopped = True
                        break
                    if name[0] == "j":
                        stopped = True
                        op0 = ops[0]
                        if op0.type != op_imm:
                            if table := reader.jump_table(here, at, insns):
                                tables[addr] = at, table
                                for t in table[2]:
                                    add_straight(t)
                                    if t not in heads:
                                        add_head(t)
                                        if start <= t < end and t not in insns:
                                            push_todo(t)
                            break
                        target = op0.imm
                        add_straight(target)
                        if target not in heads:
                            add_head(target)
                            if start <= target < end and target not in insns:
                                push_todo(target)
                        if name != "jmp":
                            fall = addr + size
                            if fall not in heads:
                                add_head(fall)
                                if start <= fall < end and fall not in insns:
                                    push_todo(fall)
                        break
            if not stopped:
                if not here or here[-1].mnemonic != "call":
                    raise OffTheEnd("runs off its end")
        return True


class Ways:
    """The blocks of a function, where two ways meet again, and its loops: `{head: (blocks, where it is left to)}`."""

    def __init__(self, start, blocks, tables):
        self.start, self.blocks, self.tables = start, blocks, tables
        order = list(blocks)
        n = len(order)
        if n == 1:
            self.meet = {start: None}
            after0 = blocks[start][1]
            self.loops = {start: ({start}, frozenset())} if (after0 and start in after0) else {}
            return
        index = {b: i for i, b in enumerate(order)}
        width = (n + 63) // 64
        out_edges = [0] * (n + 1)
        out_edges[0] = n + 1
        in_lists = [[] for _ in range(n)]
        after_idx = [None] * n
        for i, b in enumerate(order):
            raw_after = blocks[b][1]
            if not raw_after:
                after_idx[i] = ()
            elif len(raw_after) == 1:
                t0 = index[raw_after[0]]
                after_idx[i] = (t0,)
                out_edges.append(t0)
                in_lists[t0].append(i)
            elif len(raw_after) == 2:
                t0 = index[raw_after[0]]
                t1 = index[raw_after[1]]
                if t0 == t1:
                    after_idx[i] = (t0,)
                    out_edges.append(t0)
                    in_lists[t0].append(i)
                else:
                    after_idx[i] = (t0, t1)
                    out_edges.append(t0)
                    out_edges.append(t1)
                    in_lists[t0].append(i)
                    in_lists[t1].append(i)
            else:
                dedup = tuple(dict.fromkeys(map(index.__getitem__, raw_after)))
                after_idx[i] = dedup
                out_edges.extend(dedup)
                for t in dedup:
                    in_lists[t].append(i)
            out_edges[i + 1] = len(out_edges)
        in_edges = [0] * (n + 1)
        in_edges[0] = n + 1
        ext_in = in_edges.extend
        for i, preds in enumerate(in_lists, 1):
            ext_in(preds)
            in_edges[i] = len(in_edges)
        first = array("Q", [0]) * (width * n)
        last = array("Q", [0]) * (width * n)
        meet = array("Q", [0]) * n
        incoming = array("Q", in_edges)
        outgoing = array("Q", out_edges)
        start_i = index[start]
        if native_flow()(n, start_i, *incoming.buffer_info(), *outgoing.buffer_info(),
                          *first.buffer_info(), *last.buffer_info(), *meet.buffer_info()) != 1:
            raise RuntimeError("failed to compute native control flow")
        joins = {}
        for i, b in enumerate(order):
            p = meet[i]
            if p <= n:
                joins[b] = order[p] if p < n else None
            else:
                # Multiple choices in a region with no exit. Preserve the reader's set iteration order.
                def members(row):
                    return {x for j, x in enumerate(order) if last[row * width + j // 64] & (1 << (j % 64))}
                choices = members(i)
                joins[b] = next((x for x in choices - {b} if len(members(index[x])) == len(choices) - 1), None)
        self.meet = joins
        loops = {}
        start_after = after_idx[start_i]
        seen = [0] * n
        seen[start_i] = 1
        stack = [(start_i, iter(sorted(start_after, key=order.__getitem__) if len(start_after) > 1 else start_after))]
        while stack:
            bi, some = stack[-1]
            ti = next(some, None)
            if ti is None:
                seen[bi] = 2
                stack.pop()
            elif seen[ti] == 1:
                if not first[bi * width + ti // 64] & (1 << (ti % 64)):
                    raise NotPlain("a loop with two ways in")
                body, todo = {ti}, [bi]
                while todo:
                    x = todo.pop()
                    if x not in body:
                        body.add(x)
                        todo.extend(in_lists[x])
                prev = loops.get(ti)
                loops[ti] = body if prev is None else (prev | body)
            elif seen[ti] == 0:
                seen[ti] = 1
                nxt = after_idx[ti]
                stack.append((ti, iter(sorted(nxt, key=order.__getitem__) if len(nxt) > 1 else nxt)))
        self.loops = {
            order[hi]: (
                {order[x] for x in body},
                frozenset(order[ti] for x in body for ti in after_idx[x] if ti not in body),
            )
            for hi, body in loops.items()
        }


def has_put(told, base, idx, leaf):
    """Whether any loop-body list write in `told` may write `(base, idx, leaf)`."""
    for c in told:
        if len(c) in (4, 5, 6) and c[0] in ("move", "zero", "copy") and c[1] == base:
            return True
        if len(c) == 5 and c[0] == "put" and c[1] == base and c[3] == leaf:
            if not is_const(same(c[2], idx), 0):
                return True
        if len(c) == 3 and (has_put(c[1], base, idx, leaf) or has_put(c[2], base, idx, leaf)):
            return True
        if len(c) == 1 and has_put(c[0].calls, base, idx, leaf):
            return True
    return False


def latest_put(told, base, idx, leaf, fallback=None, depth=0, end=None):
    """Value of `(base, idx, leaf)` after `told[:end]` if every path can be expressed without an opaque loop/move; else `None`."""
    stop = len(told) if end is None else end
    for i in range(stop - 1, -1, -1):
        c = told[i]
        lc = len(c)
        if lc == 4 and c[0] == "zero" and c[1] == base:
            if fallback is None or depth >= 8:
                return None
            before = latest_put(told, base, idx, leaf, fallback, depth + 1, i)
            if before is None:
                return None
            in_range = both(no(less("ult", idx, c[2])), less("ult", idx, add(c[2], c[3])))
            return ite(in_range, const(0, before.w), before)
        if lc == 6 and c[0] == "copy" and c[1] == base:
            if fallback is None or depth >= 8 or idx.op == "pair":
                return None
            before = latest_put(told, base, idx, leaf, fallback, depth + 1, i)
            if before is None:
                return None
            in_range = both(no(less("ult", idx, c[2])), less("ult", idx, add(c[2], c[5])))
            src_elem = node("elem", 1 if leaf.kind == "bool" else leaf.width, c[3], add(c[4], sub(idx, c[2])), leaf)
            src_elem = cat(src_elem, const(0, 7)) if leaf.kind == "bool" and leaf.width == 8 else src_elem
            return ite(in_range, src_elem, before)
        if lc == 5 and c[0] == "move" and c[1] == base:
            if fallback is None or depth >= 8 or idx.op == "pair":
                return None
            before_dst = latest_put(told, base, idx, leaf, fallback, depth + 1, i)
            if before_dst is None:
                return None
            src_idx = add(c[3], sub(idx, c[2]))
            src_fb = node("elem", 1 if leaf.kind == "bool" else leaf.width, base, src_idx, leaf)
            src_fb = cat(src_elem := src_fb, const(0, 7)) if leaf.kind == "bool" and leaf.width == 8 else src_fb
            before_src = latest_put(told, base, src_idx, leaf, src_fb, depth + 1, i)
            if before_src is None:
                return None
            in_range = both(no(less("ult", idx, c[2])), less("ult", idx, add(c[2], c[4])))
            return ite(in_range, before_src, before_dst)
        if lc == 5 and c[0] == "put" and c[1] == base and c[3] == leaf:
            if is_const(same(c[2], idx), 1):
                return c[4]
            if is_const(same(c[2], idx), 0):
                continue
            if fallback is None or depth >= 8:
                return None
            before = latest_put(told, base, idx, leaf, fallback, depth + 1, i)
            if before is None:
                return None
            return ite(same(c[2], idx), c[4], before)
        elif lc == 3:
            hp1 = has_put(c[1], base, idx, leaf)
            hp2 = has_put(c[2], base, idx, leaf)
            if hp1 or hp2:
                if depth >= 8:
                    return None
                before = latest_put(told, base, idx, leaf, fallback, depth + 1, i)
                va = latest_put(c[1], base, idx, leaf, before, depth + 1) if hp1 else before
                vb = latest_put(c[2], base, idx, leaf, before, depth + 1) if hp2 else before
                if va is None or vb is None:
                    return None
                return ite(c[0], va, vb)
        elif lc == 1 and has_put(c[0].calls, base, idx, leaf):
            return None
    return fallback


def both_calls(c, a, b):
    """What is told on two ways: what they share, then each its own."""
    n = 0
    while n < min(len(a), len(b)) and a[n] is b[n]:
        n += 1
    return a[:n] + (((c, a[n:], b[n:]),) if len(a) > n or len(b) > n else ())


def sub_const(b, a):
    """The number by which `b` is more than `a`, if it is one."""
    (one, x), (two, y) = linear(b), linear(a)
    if one != two:
        return None
    d = (x - y) & ((1 << 64) - 1)
    return d - (1 << 64) if d >> 63 else d


def linear(n):
    """A sum as `{part: how often}` and a number, each part 64 bits wide. An index is taken never to run over."""
    op = n.op
    nw = n.w
    if nw >= 64 and op not in _LINEAR_OPS:
        return {n: 1}, 0
    if op == "const":
        v = n.a[0]
        return {}, v - (1 << nw) if nw < 64 and v >> (nw - 1) else v
    if op == "ptr":
        return {node("ptr", 64, n.a[0], 0): 1}, n.a[1]
    if (op == "add" or op == "sub") and nw > 32:
        (one, x), (two, y) = linear(n.a[0]), linear(n.a[1])
        sign = 1 if op == "add" else -1
        out = dict(one)
        for k, v in two.items():
            nv = out.get(k, 0) + sign * v
            if nv:
                out[k] = nv
            else:
                out.pop(k, None)
        return out, x + sign * y
    if op == "mul" and nw > 32 and n.a[1].op == "const":
        one, x = linear(n.a[0])
        k = n.a[1].a[0]
        if k >> (nw - 1):
            k -= 1 << nw
        return {p: v * k for p, v in one.items()}, x * k
    if op == "cat" and nw > 32 and is_const(n.a[0], 0):
        k = n.a[0].w
        one, x = linear(cat(*n.a[1:]))
        return {p: v << k for p, v in one.items()}, x << k
    if nw < 64:
        if op == "sext":
            return {sext(n.a[0], 64): 1}, 0
        if op == "ext" and n.a[1] == 0 and n.a[0].w == 64 and nw > 32:
            return linear(n.a[0])
        return {zext(n, 64): 1}, 0
    return {n: 1}, 0


def points(n):
    """Whether a number is a place: of what was handed over, or of what a pointer says."""
    return any(p.op == "ptr" or p.op in ("leaf", "elem") and p.a[-1].kind in ("obj", "data") or p.op == "ite" and any(map(points, p.a[1:]))
               for p in linear(n)[0])


class Events:
    """The scripts' own functions each class of the program has, as its registration code hands them to the engine."""
    NATIVE = 0x400

    def __init__(self, program):
        self.p, self.a = program, program.a
        registered = image.cached("native-registered-interfaces", lambda: registrations(True))
        self.classes = registered[0]
        self._structures = registered[1:3]
        self._interfaces = registered[4]
        # The emulator answers these itself unless their own code is put back.
        for name in (
            "UObject::FindFunctionChecked",
            "AActor::ProcessEvent",
            "USceneComponent::UpdateBounds",
            "UStaticMeshComponent::CalcBounds",
            "USplineMeshComponent::CalcBounds",
            "USkeletalMeshComponent::CalcBounds",
            "UBillboardComponent::CalcBounds",
            "UTextRenderComponent::CalcBounds",
        ):
            if name in self.a.first_bytes:
                r, first = self.a.first_bytes[name]
                self.a.uc.mem_write(BASE + r, first[:5])
                self.p.diverted.discard(r)

    def parents(self, kind):
        while kind:
            yield kind
            kind = next((base for at, base in self.a.layouts.of(kind)[2] if at == 0), None)

    @cached_property
    def interfaces(self):
        return self._interfaces

    def find(self, kind, name):
        """UClass::FindFunctionByName tries each class, then its own interfaces, before its parent."""
        looked = []
        for owner in self.parents(kind):
            if owner not in self.interfaces:
                raise NotPlain("an event of a class nobody registers")
            entries, _ = self.interfaces[owner]
            for slot, of in enumerate([owner, *(row[0] for row in entries)]):
                if of not in self.classes:
                    raise NotPlain("an event of a class nobody registers")
                names = [n for n, *_ in self.classes[of]]
                looked.append((of, bool(names), slot != 0))
                if (at := next((i for i, n in enumerate(names) if n.lower() == name.lower()), None)) is not None:
                    return looked, (of, at)
            if owner == "UObject":
                break
        return looked, None

    def values(self, of, at):
        return self.classes[of][at][1]

    def field(self, what, off, n):
        """A number the registration left in the event itself. No script stands behind one."""
        values = {**self.values(*what.a), "Script": 0}
        for name, value in values.items():
            at, size, *_ = self.a.layouts.field("UFunction", name)
            if at <= off and off + n <= at + size and name != "Func":
                return ext(const(value, 8 * size), 8 * (off - at), 8 * n)
        if (off, n) == (self.a.layouts.field("UFunction", "SuperStruct")[0], 8):
            # The same event in the nearest class above is what it stands on.
            of, at = what.a
            above = next((k for k in list(self.parents(of))[1:] if k in self.classes and any(x[0] == self.classes[of][at][0] for x in self.classes[k])), None)
            return node("function", 64, *self.find(above, self.classes[of][at][0])[1]) if above else const(0, 64)
        raise NotPlain(f"reads more of an event than its registration says: +{off:#x}")

    @cached_property
    def structures(self):
        return self._structures

    def registered(self, what, off, n):
        """Read a registered struct or one of its declared properties by index, never a heap address."""
        structs, uses = self.structures
        if what.op == "property_class":
            kind, = what.a
            values = {}
            if kind in self.a.class_flags:
                target = engine_calls.class_of(self.a, kind)
                values = {key: self.a.get(target, "UClass", key) for key in ("ClassFlags", "ClassCastFlags")}
            return self.member("UClass", values, off, n)
        index = what.a[0]
        _, table, fields, operation, parent, (links, children) = structs[index]
        if what.op == "struct_ops":
            vtable, values = operation
            if 0 <= off and off + n <= 8:
                return ext(const(vtable, 64), 8 * off, 8 * n)
            return self.member("UScriptStruct::ICppStructOps", values, off, n)
        if what.op == "struct":
            if 0 <= off and off + n <= 8:
                return ext(const(table, 64), 8 * off, 8 * n)
            first = links["Children"]
            values = dict(fields, CppStructOps=node("struct_ops", 64, index) if operation else 0,
                          SuperStruct=node("struct", 64, parent) if parent is not None else 0,
                          Children=node("child", 64, index, first) if first else 0)
            return self.member("UScriptStruct", values, off, n)
        i = what.a[1]
        _, kind, table, data, chain = children[i - 1]
        if 0 <= off and off + n <= 8:
            return ext(const(table, 64), 8 * off, 8 * n)
        values = dict(data, Class=node("property_class", 64, kind))
        for key, link in chain.items():
            values[key] = node("child", 64, index, link) if link else 0
        if i - 1 in uses.get(index, {}):
            values["Struct"] = node("struct", 64, uses[index][i - 1])
        return self.member(kind, values, off, n)

    def member(self, kind, values, off, n):
        for key, value in values.items():
            lo, size, *_ = self.a.layouts.field(kind, key)
            if lo <= off and off + n <= lo + size:
                v = const(value, 8 * size) if isinstance(value, int) else value
                return ext(v, 8 * (off - lo), 8 * n)
        raise NotPlain(f"unknown registration member of {kind} at {off:#x}")

    def property(self, what, off, n):
        """A number the registration left in one of an event's arguments."""
        of, at, i = what.a
        name, kind, vtable, values, chain = self.classes[of][at][2][1][i - 1]
        if 0 <= off and off + n <= 8:
            return ext(const(vtable, 64), 8 * off, 8 * n)
        for key, value in {**values, **chain}.items():
            lo, size, *_ = self.a.layouts.field(kind, key)
            if lo <= off and off + n <= lo + size:
                v = (node("property", 64, of, at, value) if value else const(0, 64)) if key in chain else const(value, 8 * size)
                return ext(v, 8 * (off - lo), 8 * n)
        if (off, n) == self.a.layouts.field("UObject", "Class")[:2]:
            return node("property_class", 64, kind)
        if kind == "UStructProperty" and (off, n) == self.a.layouts.field(kind, "Struct")[:2]:
            owner = of + "::" + self.classes[of][at][0]
            if i - 1 in self.structures[1].get(owner, {}):
                return node("struct", 64, self.structures[1][owner][i - 1])
        raise NotPlain("reads more of an event's argument than its registration says")

    def handed(self, of, at):
        """The struct its arguments lie in, or nothing where it takes none."""
        name, values, _ = self.classes[of][at]
        return f"{of[1:]}_event{name}_Parms" if values["ParmsSize"] else None


class State:
    __slots__ = ("regs", "mem", "stack", "flags", "calls", "facts", "heap", "freed", "cond_heap", "heap_copy", "heap_name", "tls")

    def __init__(self):
        # Temporary blocks are independent of stack slots and of caller-owned
        # objects. Each path owns its byte map, including which bytes it wrote.
        self.heap = {}
        self.freed = frozenset()
        self.cond_heap = {}
        self.heap_copy = {}
        self.heap_name = {}
        self.tls = {}

    def copy(self):
        s = State()
        s.regs, s.mem, s.stack, s.flags, s.calls = dict(self.regs), dict(self.mem), dict(self.stack), self.flags, self.calls
        s.heap = {key: data.copy() for key, data in self.heap.items()}
        s.freed = self.freed
        s.cond_heap = {key: (cond, data.copy(), hc, hn) for key, (cond, data, hc, hn) in self.cond_heap.items()}
        s.heap_copy = dict(self.heap_copy)
        s.heap_name = dict(self.heap_name)
        s.tls = dict(self.tls)
        s.facts = self.facts
        return s


def pointee(n, seen=None, resolve=None, kinds_map=None, above=None, receivers=None):
    """The kind of thing a pointer worked out by the function points at."""
    seen = set() if seen is None else seen
    if n in seen:
        return None
    seen.add(n)
    if n.op == "ptr":
        if kinds_map and n.a[0] in kinds_map and n.a[0] != "program":
            if n.a[1] == 0:
                return kinds_map[n.a[0]]
            if n.a[1] > 0 and receivers is not None:
                rec = receivers(kinds_map[n.a[0]], n.a[1])
                if len(rec) == 1:
                    return next(iter(rec))
        return None
    if n.op in ("leaf", "elem"):
        leaf = n.a[-1]
        if leaf.kind == "obj":
            to = resolve(n, leaf.to) if resolve else leaf.to
            return to if to and to != "void" else None
        return None
    if n.op == "class":
        return "UClass"
    some = n.a[1:] if n.op == "ite" else (n.a[0].first.get(n), n.a[0].next.get(n)) if n.op == "var" else ()
    kinds = {k for x in some if x is not None and (k := pointee(x, seen, resolve, kinds_map, above, receivers))}
    if len(kinds) == 1:
        return kinds.pop()
    if len(kinds) > 1 and above is not None:
        common = frozenset.intersection(*(above(k) for k in kinds))
        if common:
            best = [k for k in common if all(o in above(k) for o in common)]
            if len(best) == 1:
                return best[0]
    return None


class Reader:
    def __init__(self, program):
        self.inside = []
        self.deep, self.frames, self.ran_at, self.comes_back = {}, {}, None, False
        self.lines, self.looping = {}, 0
        self.guarded, self.setting, self.statics, self.ready = {}, None, {}, set()
        self.name_guards = {}
        self.name_statics, self.name_scopes, self.omitted = {}, set(), set()
        self.p, self.a = program, program.a
        self.places = Places(program.a.layouts)
        self.sections = self.constant_parts()
        self.bodies, self.globals, self.tables = {}, {}, {}
        self.events = Events(program)
        self.public_types = {}
        self.own_class = {BASE + at: kind for kind, some in self.a.class_pointers.items() for at in some}
        # Single pass over `by_name` for StaticClass slots, `const` globals, and header-duplicated constants.
        fixed = set()
        class_pointers = self.a.class_pointers
        class_flags = self.a.class_flags
        own_class = self.own_class
        read_mem = self.a.read
        for name, places in self.a.by_name.items():
            if name.endswith("::StaticClass") and "::" in name:
                cls = name[:-13]
                if cls in class_pointers or cls in class_flags:
                    rva = places[0][0]
                    raw = read_mem(BASE + rva, 32)
                    idx = raw.find(b"\x48\x8b\x05")
                    if idx >= 0 and idx + 7 <= len(raw):
                        target = BASE + rva + idx + 7 + struct.unpack_from("<i", raw, idx + 3)[0]
                        own_class.setdefault(target, cls)
            if len(places) > 8 and all(n == 16 and k == "data" and m == "" for _, n, k, m in places):
                fixed.add(name)
            else:
                for _, _, k, m in places:
                    if k == "data" and m and m[0] == "?" and m[-1] == "B":
                        fixed.add(name)
                        break
        self.fixed = fixed
        self.starts, self.table_names = self.a.sorted, []
        self.sizes = dict(program.max_size) if hasattr(program, "max_size") else {}
        if not self.sizes:
            for places in program.funcs.values():
                for r, n, _ in places:
                    if n > self.sizes.get(r, 0):
                        self.sizes[r] = n
        self.fmemory_malloc = {r for r, *_ in self.a.by_name.get("FMemory::Malloc", ())}
        self.fmemory_free = {r for r, *_ in self.a.by_name.get("FMemory::Free", ())}
        self.fmemory_realloc = {r for r, *_ in self.a.by_name.get("FMemory::Realloc", ())}

    @cached_property
    def data_symbols(self):
        symbols = image.cached("native-data-symbols-v2", lambda: native_codeview.data_symbols(self.a))
        return sorted(symbols), symbols

    def private_global(self, lo, hi, name):
        """A preceding public name can belong to a different object. Require the whole read inside one typed symbol."""
        starts, symbols = self.data_symbols
        i = bisect.bisect_right(starts, lo // 8) - 1
        if i >= 0 and (i + 1 == len(starts) or hi <= 8 * starts[i+1]):
            start = starts[i]
            if entry := symbols[start]:
                label, spelling = entry
                kind = clean(spelling)
                if hi <= 8 * (start + self.places.size(kind)):
                    return start, label, kind
        raise NotPlain("reads the global " + name)

    @cached_property
    def public_spellings(self):
        # llvm-undname echoes each input. Resolve unique data symbols in one
        # invocation, keeping ambiguous names on the private-symbol path.
        symbols = set()
        for entries in self.a.by_name.values():
            symbol = None
            for _, _, kind, spelling in entries:
                if kind == "data" and spelling.startswith("?"):
                    if symbol is not None:
                        break
                    symbol = spelling
            else:
                if symbol is not None:
                    symbols.add(symbol)
        return demangle([*sorted(symbols), ""])

    def name_storage(self, address, size):
        for start, (_, kind) in self.name_statics.items():
            if start <= address and address + size <= start + self.places.size(kind):
                return start
        return None

    def globe(self, lo, hi):
        """The leaves of the program's globals that lie in those bits. File statics may share a name, never a cache key."""
        name = _PLUS_OFF_RE.sub("", self.a.name_of(BASE + lo // 8))
        if name not in self.public_types:
            places = [(r, sz, m) for r, sz, k, m in self.a.by_name.get(name, ()) if k == "data" and m.startswith("?")]
            text = self.public_spellings.get(places[0][2], "") if len(places) == 1 else ""
            if "`" in text:
                text = re.sub(r"`[^`'()]+ __cdecl ([^ ()`']+)\([^()`']*\)(?: const)?'::", r"`\1'::", text)
            m = re.fullmatch(r"(?:(?:public|private|protected): static )?(.+?) ?(?:\b|(?<=[*&])|(?=`))" + re.escape(name), text)
            if m:
                kind = clean(m[1])
                sym_size = places[0][1]
                if kind.endswith(" *") and sym_size > 8:
                    elem = kind[:-2].strip()
                    try:
                        esize = self.places.size(elem)
                    except NotPlain:
                        esize = 0
                    if esize > 0 and sym_size % esize == 0:
                        kind = f"{elem}[{sym_size // esize}]"
                self.public_types[name] = (places[0][0], name, kind)
            else:
                self.public_types[name] = None
        address = BASE + lo // 8
        if slot := self.name_storage(address, (hi - lo) // 8):
            start, (label, kind) = slot - BASE, self.name_statics[slot]
        else:
            pub = self.public_types[name]
            if pub and hi <= 8 * (pub[0] + self.places.size(pub[2])):
                start, label, kind = pub
            else:
                start, label, kind = self.private_global(lo, hi, name)
        if "[" in kind and (array := _ARRAY_DECL_RE.fullmatch(kind)):
            each, count = array[1].strip(), 1
            for n in _DIGITS_RE.findall(array[2]):
                count *= int(n)
            if count > 64:
                esize = self.places.size(each)
                idx0 = (lo // 8 - start) // esize
                idx1 = (hi // 8 - 1 - start) // esize
                if 0 <= idx0 <= idx1 < count and idx1 - idx0 < 64:
                    key = (start, label, idx0, idx1)
                    if key not in self.globals:
                        parts = []
                        for i in range(idx0, idx1 + 1):
                            parts.extend(x for x in self.places.parts(each, 8 * (start + i * esize), f".{label}.{i}", 0) if not x.kind.startswith("face:"))
                        self.globals[key] = self.places.merge(parts)
                    return self.globals[key]
        key = (start, label)
        if key not in self.globals:
            leaves = self.places.merge([x for x in self.places.parts(kind, 0, "", 0) if not x.kind.startswith("face:")])
            self.globals[key] = [p._replace(at=p.at + 8 * start, paths=tuple("." + label + q for q in p.paths)) for p in leaves]
        return self.globals[key]

    def settled(self, at, n):
        """A constant the program works out while it starts."""
        for _ in range(8):
            if self.a.unset_from <= at < self.a.unset_to and not all(self.a.set_globals[at - self.a.data_from:at - self.a.data_from + n]):
                try:
                    self.a._initialise(image.UnsetGlobal(at, BASE, "unset " + self.a.name_of(at)))
                except Unanswered:
                    if not self.set_on_the_way(at):
                        raise
            else:
                return self.a.read(at, n)
        raise NotPlain("a constant nobody sets")

    def set_on_the_way(self, at):
        """A constant of a function that lives only inside others: the code that reads it sets it first, from a number of the image."""
        if not self.inside:
            return False
        rva, held = self.inside[-1], {}
        for insn in self.p.md.disasm(self.a.read(BASE + rva, self.sizes[rva]), BASE + rva):
            if not insn.mnemonic.startswith("mov") or len(insn.operands) != 2:
                continue
            to, by = insn.operands
            place = lambda o: insn.address + insn.size + o.mem.disp if o.type == x86.X86_OP_MEM and insn.reg_name(o.mem.base) == "rip" else None
            if to.type == x86.X86_OP_REG and place(by) and any(lo <= place(by) and place(by) + by.size <= hi for lo, hi in self.sections):
                held[to.reg] = self.a.read(place(by), by.size)
            elif to.type == x86.X86_OP_REG:
                held.pop(to.reg, None)
            elif place(to) == at and by.type == x86.X86_OP_REG and by.reg in held:
                self.a.write(at, held[by.reg].ljust(to.size, b"\0"))
                return True
        return False

    def own_name(self, at, n):
        """A name (`FName`) the program makes while it starts, by its text: the number it has in the table is the run's own."""
        lo = 8 * (at - BASE)
        try:
            leaf = next((x for x in self.globe(lo, lo + 8 * n) if x.kind == "name" and x.at <= lo and lo + 8 * n <= x.at + 64), None)
        except NotPlain:
            return None
        if leaf is None:
            return None
        whole = int.from_bytes(self.settled(BASE + leaf.at // 8, 8), "little")
        if whole == 0:
            return const(0, 8 * n)
        return ext(node("named", 64, self.a.name_of_index[whole & 0xffffffff], whole >> 32), lo - leaf.at, 8 * n)

    def constant_parts(self):
        """The parts of the image nothing can write: constants lie there."""
        return [(BASE + rva, BASE + rva + size) for name, rva, size, *_ in self.a.sections if name in (".rdata", "_RDATA")]

    def meaning(self, name, receiver=None, self_arg=None):
        name, _, variant = name.partition("#")
        rva, size, sig = self.p.body(name, int(variant) if variant else None)
        kind = sig.owner or name.rsplit("::", 1)[0]
        if sig.member and not self.a.layouts.known(kind):
            kind = kind.replace("___ptr64", "").replace("_*", " *").replace("_>", " >")
        # A derived receiver can use a different virtual table and event map
        # even when the selected entry point belongs to its base class.
        if receiver is not None:
            if not sig.member or sig.constructor or (0, kind) not in self.a.layouts.of(receiver)[2]:
                raise NotPlain("not a zero-offset base of " + receiver)
            kind = receiver
        self.receiver_dependent = False
        self.virtual_args = set()
        # What one function was worked out of is nothing to the next.
        Node.made = dict(FIRST_NODES)
        if len(self.bodies) > 1500:
            # Read again where needed: instructions taken apart are large.
            self.bodies.clear()
        self.lists, self.addrs = {}, {}
        self.kinds, self.reads, self.steps, self.inside, self.widths = {"program": "ArkProgram"}, {}, 0, [], {}
        self.called_on, self.assumed = [], set()
        self.setting, self.statics, self.ready = None, {}, set()
        s = State()
        s.regs = {full: node("unk", w) for full, _, w in FULL.values() if w in (64, 128)}
        s.regs["rsp"] = node("ptr", 64, "stack", 0)
        s.mem, s.stack, s.flags, s.calls, s.facts = {}, {}, None, (), frozenset()
        self.allocations = {}
        self.tls_slots = 0
        self.name_statics, self.name_scopes, self.omitted = {}, set(), set()
        self.alloc_sizes = {}
        self.grown = set()
        self.pointers = {}
        given = []
        if sig.member:
            self.kinds["this"] = kind
            self.addrs["this"] = node("ptr", 64, "this", 0)
            given.append(node("ptr", 64, "this", 0))
        result = sig.result
        stored = self.stored(sig)
        if stored:
            self.kinds["result"] = result
            given.append(node("ptr", 64, "result", 0))
        for i, t in enumerate(sig.params):
            base = f"arg{i}"
            if i == self_arg:
                if not sig.member or not t.endswith("*") or t[:-1].strip() not in self.events.parents(kind):
                    raise NotPlain("argument is not a primary base of the receiver")
                given.append(self.addrs["this"])
                self.assumed.add(f"argument {i} is the receiver itself")
            elif t.endswith("*"):
                to = t[:-1].strip()
                if to == "void" and (own := re.fullmatch(r"UScriptStruct::TCppStructOps<(.+)>", kind)):
                    to = own[1].strip()
                given.append(self.leaf(base, Leaf(0, 64, "obj", ("",), to)))
            elif t.endswith("&"):
                self.kinds[base] = t[:-1].strip()
                self.addrs[base] = node("ptr", 64, base, 0)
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
        writes, guards = {}, {}
        for (base, leaf), v in s.mem.items():
            if v.hole and s.facts:
                v = given_facts(v, s.facts)
            init = self.initial(base, leaf)
            if v is not init and v.op == "ite" and same_as(v, init):
                v = init
            if v is not init:
                g = write_guard(v, init)
                for other, of in writes:
                    # Two of one line may be one thing, which then holds what was written last.
                    if of.paths == leaf.paths and (self.reached(base) or self.reached(other)) and self.akin(base, other):
                        if isinstance(base, tuple) and isinstance(other, tuple):
                            if base[0] == other[0] and base[1].op != "pair" and other[1].op != "pair" and is_const(same(base[1], other[1]), 0):
                                continue
                            if (base[0] in self.lists and other[0] in self.lists
                                    and self.lists[base[0]][0] == self.lists[other[0]][0]
                                    and self.lists[base[0]][1] != self.lists[other[0]][1]):
                                continue
                        if (a1 := self.addr_of(base)) is not None and (a2 := self.addr_of(other)) is not None and is_const(same(a1, a2), 0):
                            continue
                        if not disjoint(g, guards[other, of]):
                            raise NotPlain("may write one thing under two names")
                writes[base, leaf] = v
                guards[base, leaf] = g
        if stored:
            by_path = {leaf.paths[0]: (leaf, v) for (base, leaf), v in writes.items() if base == "result"}
            for path, (leaf, v) in list(by_path.items()):
                if path.endswith("#data") and leaf.to == "wchar_t":
                    num_entry = by_path.get(path[:-5] + "#num")
                    if num_entry and (tv := heap_text(v, num_entry[1], s.heap, heap_name=s.heap_name)) is not None:
                        writes["result", leaf] = tv
        method = name.rsplit("::", 1)[-1]
        building = sig.member and (sig.constructor or method == kind.rsplit("::", 1)[-1])
        return Meaning(sig, kind, building, gives, result if stored else None, writes, dict(self.reads), s.calls, dict(self.kinds), dict(self.lists), name + (variant and "#" + variant), frozenset(self.grown))

    def is_object(self, kind):
        return kind in self.a.class_flags or kind in self.a.class_pointers

    def is_class(self, kind):
        """Whether others are made from it, so that a pointer to it may be to one of those."""
        return self.is_object(kind) or bool(self.p.below(kind))

    def stored(self, sig):
        t = sig.result
        if t == "void" or t.endswith(("*", "&")) or t.startswith("enum ") or t in SIZES:
            return False
        return sig.member or self.places.size(t) not in (1, 2, 4, 8) or f"{t}::{t}" in self.a.by_name

    # -- blocks

    def whole(self, rva, s, obj=None, tail=False):
        """All of one function, called or gone on in."""
        if rva not in self.bodies:
            self.bodies[rva] = self.control(rva, self.sizes[rva])
        fn = self.bodies[rva]
        again = rva in self.inside or len(self.inside) > 12
        self.inside.append(rva)
        self.called_on.append(obj)
        if isinstance(fn, str):
            raise NotPlain(fn)
        if again:
            if tail and self.inside[-2] == rva:
                self.inside.pop()
                self.called_on.pop()
                if BASE + rva in fn.loops:
                    self.comes_back = True
                    return s
                # It ends by calling itself: from the second time on, a loop from its first instruction.
                fn.loops[BASE + rva] = frozenset(fn.blocks), frozenset()
                try:
                    return self.run(fn, BASE + rva, s, frozenset()).get(None, (None, None))[1]
                finally:
                    del fn.loops[BASE + rva]
            raise NotPlain("calls itself")
        if self.name_scopes.intersection(self.inside) and s.regs["rsp"].op == "ptr":
            # Win64 has no red zone. The caller owns nothing below the
            # return address. Bytes from a prior invocation cannot supply
            # a new outgoing argument inside this callee.
            floor = s.regs["rsp"].a[1]
            s.stack = {i: v for i, v in s.stack.items() if i >= floor}
        s = self.run(fn, BASE + rva, s, frozenset()).get(None, (None, None))[1]
        self.inside.pop()
        self.called_on.pop()
        return s

    def call(self, to, s, last=None, slot=None):
        """Another function of the program, run here with what it is given. `None` where the program ends."""
        if isinstance(to, tuple) and to[0] == "ite":
            c, a, b = to[1].a
            def resolve(x):
                if x.op == "gmalloc_fn":
                    return ("gmalloc", x.a[0])
                if x.op == "ite":
                    return ("ite", x)
                if x.op != "const" or not x.a[0]:
                    raise NotPlain("calls what a table says")
                return x.a[0]
            ra, rb = resolve(a), resolve(b)
            sa = self.call(ra, self.where(s.copy(), c), last, slot)
            sb = self.call(rb, self.where(s.copy(), no(c)), last, slot)
            if sa is None:
                return sb
            if sb is None:
                return sa
            return self.join(c, sa, sb)
        if isinstance(to, tuple) and to[0] == "gmalloc":
            return self.gmalloc_call(to[1], s)
        if image.TRAPS <= to < image.TRAPS + image.TRAPS_SIZE:
            trap_idx = (to - image.TRAPS) // 16
            if trap_idx < len(self.a.traps) and self.a.traps[trap_idx].endswith("!_purecall"):
                return None
        rva = to - BASE
        if (outside := self.outside(to)) in self.OUTSIDE:
            return self.OUTSIDE[outside](self, s, outside)
        if rva not in self.p.names:
            target = self.a.name_of(to)
            if target == "_purecall" or target.endswith("!_purecall"):
                return None
            raise NotPlain("calls " + target)
        name = self.p.names[rva][0]
        if name in ("FDebug::AssertFailed", "FDebug::EnsureFailed", "FDebug::EnsureNotFalseFormatted",
                    "FError::LowLevelFatal", "FError::Throwf__VA", "_purecall"):
            return None
        if name == "SharedPointerInternals::EnableSharedFromThis":
            s.calls += ((">" + quoted(name), ()),)
            self.forget(s)
            return s
        if name == "__security_check_cookie":
            s.calls += ((">__security_check_cookie(@symbol __security_cookie;)", ()),)
            return s
        if name in ("__chkstk", "_alloca_probe"):
            n = self.reg(s, "eax")
            if n.op != "const":
                raise NotPlain("a stack of any size")
            s.calls += ((f">__chkstk({n.a[0]})", ()),)
            return s
        if name == "UClass::FindFunctionByName":
            return self.find_event(rva, s, last)
        if self.setting is not None and (made := self.static_made(name, rva, s)):
            return made
        if name == "UObject::ProcessEvent":
            return self.run_event(s)
        if name == "FFrame::StepExplicitProperty":
            return self.step_argument(s)
        if rva in self.fmemory_free or rva in self.fmemory_malloc or rva in self.fmemory_realloc:
            op = "Free" if rva in self.fmemory_free else "Malloc" if rva in self.fmemory_malloc else "Realloc"
            label = quoted(self.p.folded_name(rva)) if rva in self.p.folded else "FMemory::" + op
            return self.allocator(s, op, label)
        if name == "UObjectBaseUtility::GetInterfaceAddress":
            obj, wanted = self.reg(s, "rcx"), self.reg(s, "rdx")
            if wanted.op == "class":
                s.calls += ((">UObjectBaseUtility::GetInterfaceAddress", (("this *", obj), ("UClass *", wanted))),)
                iface = "I" + wanted.a[0][1:]
                if is_const(obj, 0):
                    res = const(0, 64)
                else:
                    base, off = self.reach(obj, s)
                    kind = self.kinds.get(base[0] if isinstance(base, tuple) else base)
                    if not kind or off != 0:
                        raise NotPlain("calls UObjectBaseUtility::GetInterfaceAddress")
                    self.receiver_dependent |= base == "this"
                    self.assumed.add("it is of its own class, with no script's class below it" if base == "this" else
                                     f"a `{kind}` is taken to be of that class itself: one of a class made from it may do something else")
                    res = const(0, 64)
                    for k in self.events.parents(kind):
                        if f"??_7{k}@@6B{iface}@@@" in self.a.by_mangled:
                            at = next((o for o, b in self.a.layouts.of(k)[2] if b == iface), None)
                            if at is None:
                                raise NotPlain("calls UObjectBaseUtility::GetInterfaceAddress")
                            res = add(obj, const(at, 64))
                            break
                self.forget(s)
                s.regs["rax"] = res
                return s
            raise NotPlain("calls UObjectBaseUtility::GetInterfaceAddress")
        if name in ("FName::InitInternal_FindOrAddNameEntry<char>", "FName::InitInternal_FindOrAddNameEntry<wchar_t>"):
            wide = name.endswith("<wchar_t>")
            src, out_idx = self.reg(s, "rcx"), self.reg(s, "r9")
            step, raw = (2, bytearray()) if wide else (1, bytearray())
            while len(raw) < 512:
                ch = self.fetch(add(src, const(len(raw), 64)), step, s)
                if ch.op != "const":
                    raise NotPlain("calls " + name)
                if ch.a[0] == 0:
                    break
                raw.extend(ch.a[0].to_bytes(step, "little"))
            text = raw.decode("utf-16-le") if wide else raw.decode("latin-1")
            sig = self.p.prototype(rva, *self.p.names[rva])
            args = self.handed(sig, s)
            # The import hook writes the buffer and RAX. The observer sees
            # the low byte of the copy count in the unused ENameCase slot.
            # Never feed that volatile register back into the computation.
            case = s.regs["r8"]
            if case.op == "unk" and len(case.a) == 3 and case.a[:2] == ("strncpy", 0) and args[2][0] == "enum ENameCase":
                args = (*args[:2], (args[2][0], ext(case.a[2], 0, args[2][1].w)), *args[3:])
            s.calls += ((">" + quoted(name), args),)
            idx = ext(node("named", 64, text, 0), 0, 32)
            self.store(s, *self.deeper(*self.reach(out_idx, s), 4), idx)
            self.forget(s)
            s.regs["rax"] = const(1, 64)
            return s
        if rva in self.p.diverted:
            if name in ("FName::ToString", "FName::AppendString"):
                this_p, out = self.reg(s, "rcx"), self.reg(s, "rdx")
                raw_name = self.fetch(this_p, 8, s)
                if raw_name.op == "leaf" and raw_name.a[0] == "program" and raw_name.a[1].width == 64:
                    try:
                        raw_name = const(int.from_bytes(self.settled(BASE + raw_name.a[1].at // 8, 8), "little"), 64)
                    except NotPlain:
                        pass
                if raw_name.op == "named":
                    text = raw_name.a[0] + (f"_{raw_name.a[1] - 1}" if raw_name.a[1] else "")
                elif raw_name.op == "const":
                    idx, num = raw_name.a[0] & 0xFFFFFFFF, raw_name.a[0] >> 32
                    if idx == 0:
                        text = "None"
                    elif idx in self.a.name_of_index:
                        text = self.a.name_of_index[idx] + (f"_{num - 1}" if num else "")
                    else:
                        raise NotPlain("calls " + name)
                elif raw_name.op != "unk":
                    if name == "FName::AppendString":
                        cur_num = self.fetch(add(out, const(8, 64)), 4, s)
                        if not is_const(cur_num, 0):
                            raise NotPlain("calls " + name)
                    sig = self.p.prototype(rva, *self.p.names[rva])
                    s.calls += ((">" + quoted(name), self.handed(sig, s)),)
                    chars_base = f"heap{len(self.allocations)}"
                    self.allocations[chars_base] = None
                    s.heap[chars_base] = {}
                    s.heap_name[chars_base] = raw_name
                    chars_ptr = node("ptr", 64, chars_base, 0)
                    n_chars = node("name_len", 32, raw_name)
                    self.store(s, *self.deeper(*self.reach(out, s), 8), chars_ptr)
                    self.store(s, *self.deeper(*self.reach(add(out, const(8, 64)), s), 4), n_chars)
                    self.store(s, *self.deeper(*self.reach(add(out, const(12, 64)), s), 4), n_chars)
                    self.forget(s)
                    return s
                else:
                    raise NotPlain("calls " + name)
                if name == "FName::AppendString":
                    cur_num = self.fetch(add(out, const(8, 64)), 4, s)
                    if not is_const(cur_num, 0):
                        cur_data = self.fetch(out, 8, s)
                        tv = heap_text(cur_data, cur_num, s.heap)
                        if tv is None or tv.op != "text":
                            raise NotPlain("calls " + name)
                        text = tv.a[0] + text
                sig = self.p.prototype(rva, *self.p.names[rva])
                s.calls += ((">" + quoted(name), self.handed(sig, s)),)
                encoded = text.encode("utf-16-le") + b"\0\0"
                chars_base = f"heap{len(self.allocations)}"
                self.allocations[chars_base] = len(encoded)
                s.heap[chars_base] = {i: const(b, 8) for i, b in enumerate(encoded)}
                chars_ptr = node("ptr", 64, chars_base, 0)
                n_chars = const(len(encoded) // 2, 32)
                self.store(s, *self.deeper(*self.reach(out, s), 8), chars_ptr)
                self.store(s, *self.deeper(*self.reach(add(out, const(8, 64)), s), 4), n_chars)
                self.store(s, *self.deeper(*self.reach(add(out, const(12, 64)), s), 4), n_chars)
                self.forget(s)
                return s
            if name == "LoadStringCacheProperty":
                return self.string_cache(s, name)
            if name == "FCommandLine::Get":
                s.calls += ((">" + quoted(name), ()),)
                self.forget(s)
                base = f"heap{len(self.allocations)}"
                self.allocations[base] = 2
                s.heap[base] = {0: const(0, 8), 1: const(0, 8)}
                s.regs["rax"] = node("ptr", 64, base, 0)
                return s
            if re.fullmatch(r"FPaths::(Game\w*Dir|EngineDir)", name):
                out = self.reg(s, "rcx")
                sig = self.p.prototype(rva, *self.p.names[rva])
                s.calls += ((">" + quoted(name), self.handed(sig, s)),)
                for off in (0, 8):
                    self.store(s, *self.deeper(*self.reach(add(out, const(off, 64)), s), 8), const(0, 64))
                self.forget(s)
                s.regs["rax"] = out
                return s
            if name == "FTickFunction::RegisterTickFunction":
                this_p = self.reg(s, "rcx")
                sig = self.p.prototype(rva, *self.p.names[rva])
                s.calls += ((">" + quoted(name), self.handed(sig, s)),)
                b_off, b_sz, b_bit, _, _ = self.a.layouts.field("FTickFunction", "bAllowTickOnDedicatedServer")
                r_off, r_sz, r_bit, _, _ = self.a.layouts.field("FTickFunction", "bRegistered")
                allow = ext(self.fetch(add(this_p, const(b_off, 64)), b_sz, s), b_bit, 1)
                was = self.fetch(add(this_p, const(r_off, 64)), r_sz, s)
                set_reg = bitwise("or", was, const(1 << r_bit, 8 * r_sz))
                self.store(s, *self.deeper(*self.reach(add(this_p, const(r_off, 64)), s), r_sz), ite(allow, set_reg, was))
                self.forget(s)
                s.regs["rax"] = const(0, 64)
                return s
            if name in ("UObject::Modify", "atexit", "FTickTaskLevel::AddTickFunction",
                        "FTickTaskLevel::RemoveTickFunction") or re.fullmatch(r"FFileHelper::LoadFileTo\w+", name):
                sig = self.p.prototype(rva, *self.p.names[rva])
                s.calls += ((">" + quoted(name), self.handed(sig, s)),)
                self.forget(s)
                s.regs["rax"] = const(0, 64)
                return s
            if name in ("UObjectBaseUtility::MarkPackageDirty", "AActor::PostActorConstruction",
                        "AActor::ExecuteConstruction", "ATrueSkySequenceActor::SetTime",
                        "FBodyInstance::SetCollisionProfileName", "FBodyInstance::LoadProfileData",
                        "FPostConstructInitializeProperties::AssertIfSubobjectSetupIsNotAllowed"):
                sig = self.p.prototype(rva, *self.p.names[rva])
                s.calls += ((">" + quoted(name), self.handed(sig, s)),)
                self.forget(s)
                return s
            if (name in ("UMaterialParameterCollectionInstance::SetScalarParameterValue",
                         "UMaterialParameterCollectionInstance::SetVectorParameterValue")
                    or re.fullmatch(r"FCollisionResponse::(\w+Array|SetCollisionResponseContainer)", name)):
                sig = self.p.prototype(rva, *self.p.names[rva])
                s.calls += ((">" + quoted(name), self.handed(sig, s)),)
                self.forget(s)
                s.regs["rax"] = const(1, 64)
                return s
        if rva not in self.sizes or rva in self.p.diverted:
            raise NotPlain("calls " + name)
        try:
            try:
                name, symbol = self.callee(rva, s)
            except NotPlain:
                if not (found := slot and self.p.virtual_target(*slot, rva)):
                    raise
                name, symbol = found
            sig = self.call_signature(rva, name, symbol, s)
        except NotPlain:
            # Its names take different things. What it does is known all the same, and one that only copies has one thing it takes.
            ops = [(i.mnemonic, i.op_str) for i in self.p.md.disasm(self.a.read(to, self.sizes[rva]), to)]
            group = self.folded_slots(rva, ops, s)
            s.calls += (group or (">one of several functions with the same code()", ()),)
            return self.whole(rva, s)
        except Unanswered as e:
            raise NotPlain(str(e)) from None
        seen = 4
        if last is not None:
            # A function that begins by handing on what it was given: the registers it does not touch say nothing.
            entry = BASE + self.inside[-1]
            seen = forwarding_slots(self.p, SimpleNamespace(storage=self.stored), entry, last - entry)
        if name in ("UObjectBaseUtility::IsA", "UStruct::IsChildOf") and self.reg(s, "rdx").op == "class":
            # The walk up a class's parents, which are the same in every run: a table of them answers it.
            s.calls += ((">" + quoted(name), self.handed(sig, s, seen)),)
            at, above = self.reg(s, "rcx"), self.reg(s, "rdx").a[0]
            if name.endswith("IsA"):
                at = self.fetch(add(at, const(self.a.layouts.field("UObject", "Class")[0], 64)), 8, s)
            if at.op == "class":
                yes = const(above in self.events.parents(at.a[0]), 1)
            elif is_const(at, 0):
                yes = ZERO
            elif (at.op in ("leaf", "elem") and at.a[-1].paths[0] == ".Class"
                  and (hk := self.kinds.get(at.a[0])) and self.is_object(hk)
                  and above not in self.p.above(hk) and hk not in self.p.above(above)):
                yes = ZERO
            else:
                yes = node("isa", 1, at, above)
            self.forget(s)
            s.regs["rax"] = cat(yes, const(0, 7), node("unk", 56))
            return s
        if name.endswith("::ProcessEvent"):
            # Whether it runs is worked out first, as one condition: the ways there tell nothing else apart.
            who = [self.reg(s, r) for r in ("rcx", "rdx", "r8")]
            s.calls += ((">" + quoted(name), self.event_given(s, *who)),)
            s.stack[RAN], self.ran_at = const(0, 8), None
            s = self.whole(rva, s, who[0])
            ran, at = ext(s.stack.pop(RAN), 0, 1), s.regs["rsp"]
            if is_const(ran, 0):
                return s
            on = s.copy()
            on.regs["rsp"] = self.ran_at
            on = self.event_ran(on, *who)
            on.regs["rsp"] = at
            return on if is_const(ran, 1) else self.join(ran, on, s)
        else:
            call = ((">" + quoted(name), self.handed(sig, s, seen)),)
            # A conditional receiver can identify a shared body only on the
            # non-null path. A constant-return leaf also runs without a receiver.
            receiver = self.reg(s, "rcx")
            nullable = self.solid(receiver)[1] or receiver.op in ("leaf", "elem") and receiver.a[-1].kind == "obj"
            if sig.member and rva in self.p.folded and nullable and not self.p.common_call(rva):
                ops = [(i.mnemonic, i.op_str) for i in self.p.md.disasm(self.a.read(to, self.sizes[rva]), to)]
                shared = self.folded_slots(rva, ops, s)
                if shared and not shared[1]:
                    call = both_calls(same(receiver, const(0, 64)), (shared,), call)
            s.calls += call
            owner = quoted(name).rpartition("::")[0]
            if sig.member and rva not in self.p.folded and self.is_object(owner):
                s.facts |= {node("isa", 1, self.solid(self.reg(s, "rcx"))[0], owner)}
        out = self.whole(rva, s, self.reg(s, "rcx") if sig.member else None, last is None)
        if out is not None and rva not in self.p.folded and sig.result.endswith("*"):
            ret_kind = sig.result[:-1].strip()
            if self.is_object(ret_kind):
                out.facts |= {node("isa", 1, self.solid(out.regs["rax"])[0], ret_kind)}
        return out

    def caller_realloc(self, ptr, count, s=None, depth=0):
        """When resizing a caller-owned `TArray`/`FString` buffer, keep its logical list identity."""
        if depth > 12:
            return None
        live = self.unwrap_array_ptr(self.solid(ptr)[0], s)
        if live.op == "var" and (first := live.a[0].first.get(live)) is not None and first is not live:
            return self.caller_realloc(first, count, s, depth + 1)
        if live.op == "ite":
            la = const(0, 64) if is_const(live.a[1], 0) else self.caller_realloc(live.a[1], count, s, depth + 1)
            ra = const(0, 64) if is_const(live.a[2], 0) else self.caller_realloc(live.a[2], count, s, depth + 1)
            if la is None or ra is None or (is_const(la, 0) and is_const(ra, 0)):
                return None
            if is_const(la, 0):
                return ra
            if is_const(ra, 0):
                return la
            return ite(live.a[0], la, ra)
        if live.op == "leaf" and (live.a[-1].kind == "data" or (live.a[-1].kind == "obj" and live.a[-1].paths[0].endswith(".Data"))):
            at = live.a[0] + (live.a[-1].paths[0].replace("#data", "[]") if live.a[-1].kind == "data" else live.a[-1].paths[0] + "[]")
            if hasattr(self, "grown"):
                self.grown.add(at)
            return ite(same(count, const(0, 64)), const(0, 64), live)
        if live.op == "elem" and (live.a[-1].kind == "data" or (live.a[-1].kind == "obj" and live.a[-1].paths[0].endswith(".Data"))) and live.a[1].op != "pair" and (live.a[0][0] == "*" or live.a[0].count("[]") == 1):
            at = live.a[0] + (live.a[-1].paths[0].replace("#data", "[]") if live.a[-1].kind == "data" else live.a[-1].paths[0] + "[]")
            if hasattr(self, "grown"):
                self.grown.add(at)
            return ite(same(count, const(0, 64)), const(0, 64), live)
        return None

    def allocator(self, s, op, label, member=False):
        """Interpret the same heap operations as engine_calls, retaining the actual ABI arguments."""
        regs = iter(("rcx", "rdx", "r8", "r9"))
        args = []

        def take(kind):
            v = self.reg(s, next(regs))
            if kind == "unsigned int":
                v = ext(v, 0, 32)
            args.append((kind, v))
            return v

        if member:
            take("void *")
        old = take("void *") if op in ("Free", "Realloc") else const(0, 64)
        size = None
        if op != "Free":
            size = take("unsigned __int64")
            alignment = take("unsigned int")
            if op != "QuantizeSize" and (alignment.op != "const" or alignment.a[0] not in (0, 1, 2, 4, 8, 16)):
                raise NotPlain("unresolved heap alignment")
        s.calls += ((">" + label, tuple(args)),)
        self.forget(s)
        if op == "QuantizeSize":
            s.regs["rax"] = size
            return s
        def heap_targets(v, depth=0):
            if depth > 8:
                return None
            if is_const(v, 0):
                return set()
            if v.op == "ptr" and v.a[0] in self.allocations and not v.a[1]:
                return {v.a[0]}
            if v.op == "ite":
                la, ra = heap_targets(v.a[1], depth + 1), heap_targets(v.a[2], depth + 1)
                if la is not None and ra is not None:
                    return la | ra
            return None

        prior = {}
        live_old, _ = self.solid(old)
        if op in ("Free", "Realloc") and old.op == "ite" and (targets := heap_targets(old)):
            live_targets = [b for b in targets if b in s.heap or b in s.cond_heap]
            if not live_targets:
                if op == "Free":
                    raise NotPlain("invalid temporary allocation base")
            else:
                if len(live_targets) == 1:
                    b0 = live_targets[0]
                    prior = s.heap[b0] if b0 in s.heap else s.cond_heap[b0][1]
                for b in live_targets:
                    s.heap.pop(b, None)
                    s.heap_copy.pop(b, None)
                    s.heap_name.pop(b, None)
                    s.cond_heap.pop(b, None)
                    s.freed = s.freed | {b}
                if op == "Free":
                    return s
        elif live_old.op == "ptr" and live_old.a[0] in self.allocations:
            if live_old.a[1] or live_old.a[0] not in s.heap:
                raise NotPlain("invalid temporary allocation base")
            prior = s.heap.pop(live_old.a[0])
            s.heap_copy.pop(live_old.a[0], None)
            s.heap_name.pop(live_old.a[0], None)
            s.cond_heap.pop(live_old.a[0], None)
            s.freed = s.freed | {live_old.a[0]}
        elif not is_const(old, 0) and op == "Realloc" and not is_const(size, 0):
            if (resized := self.caller_realloc(old, size, s)) is not None:
                s.regs["rax"] = resized
                return s
            raise NotPlain("resizes caller-owned storage")
        if op == "Free":
            return s
        if op == "Realloc" and is_const(size, 0):
            s.regs["rax"] = const(0, 64)
            return s
        # Malloc(0) owns one byte. Realloc(0) returns null. Bytes past
        # the surviving prefix have no value until the caller stores one.
        base = f"heap{len(self.allocations)}"
        extent = max(1, size.a[0]) if size.op == "const" else None
        self.allocations[base] = extent
        if hasattr(self, "alloc_sizes"):
            self.alloc_sizes[base] = size
        s.heap[base] = {i: v for i, v in prior.items() if extent is not None and i < extent}
        result = node("ptr", 64, base, 0)
        if op == "Realloc" and extent is None:
            result = ite(same(size, const(0, 64)), const(0, 64), result)
        s.regs["rax"] = result
        return s

    def temporary(self, s, base, off, n):
        extent = self.allocations[base]
        if base not in s.heap or off < 0:
            raise NotPlain("unproven temporary allocation bounds")
        if extent is not None:
            if off + n > extent:
                raise NotPlain("unproven temporary allocation bounds")
            return s.heap[base]
        # Symbolic allocation size: allow access when `size` + `s.facts` provably cover `off + n`.
        size = getattr(self, "alloc_sizes", {}).get(base)
        if size is not None:
            if self._min_size(size, s.facts) >= off + n:
                return s.heap[base]
            some, k = linear(size)
            if len(some) == 1 and k >= 0:
                (term, stride), = some.items()
                if term.op == "cat" and len(term.a) == 2 and is_const(term.a[0], 0):
                    stride *= 1 << term.a[0].w
                    term = term.a[1]
                if stride > 0:
                    if k >= off + n:
                        return s.heap[base]
                    need = (off + n - k + stride - 1) // stride
                    inner = term.a[0] if term.op == "sext" or (term.op == "cat" and len(term.a) == 2 and is_const(term.a[1], 0)) else term
                    if need <= 1 and (no(same(term, const(0, term.w))) in s.facts or no(same(inner, const(0, inner.w))) in s.facts):
                        return s.heap[base]
                    lo = 0 if (inner.op == "leaf" and inner.a[-1].paths[0].endswith("#num")) else None
                    for f in s.facts:
                        if f.op == "slt" and f.a[1] is inner and f.a[0].op == "const":
                            m = f.a[0].a[0]
                            m = m - (1 << f.a[0].w) if m >> (f.a[0].w - 1) else m
                            lo = max(lo, m + 1) if lo is not None else m + 1
                        elif f.op == "not" and f.a[0].op == "slt" and f.a[0].a[0] is inner and f.a[0].a[1].op == "const":
                            m = f.a[0].a[1].a[0]
                            m = m - (1 << f.a[0].a[1].w) if m >> (f.a[0].a[1].w - 1) else m
                            lo = max(lo, m) if lo is not None else m
                        elif f.op == "ult" and f.a[1] is inner and f.a[0].op == "const":
                            m = f.a[0].a[0]
                            lo = max(lo, m + 1) if lo is not None else m + 1
                        elif f.op == "not" and f.a[0].op == "ult" and f.a[0].a[0] is inner and f.a[0].a[1].op == "const":
                            m = f.a[0].a[1].a[0]
                            lo = max(lo, m) if lo is not None else m
                    if lo is not None and lo >= 0:
                        while lo < need and no(same(inner, const(lo, inner.w))) in s.facts:
                            lo += 1
                        if lo >= need:
                            return s.heap[base]
        raise NotPlain("unproven temporary allocation bounds")

    @staticmethod
    def _min_size(expr, facts, depth=0):
        """Conservative non-negative lower bound on `expr` under `facts`."""
        if depth > 8:
            return 0
        op = expr.op
        if op == "const":
            v = expr.a[0]
            return 0 if v >> (expr.w - 1) else v
        if op == "ite":
            c, a, b = expr.a
            if c in facts:
                return Reader._min_size(a, facts, depth + 1)
            if no(c) in facts:
                return Reader._min_size(b, facts, depth + 1)
            return min(Reader._min_size(a, add_fact(facts, c), depth + 1),
                       Reader._min_size(b, add_fact(facts, no(c)), depth + 1))
        if op == "cat":
            parts = list(expr.a)
            shift = 0
            while len(parts) > 1 and is_const(parts[0], 0):
                shift += parts.pop(0).w
            while len(parts) > 1 and is_const(parts[-1], 0):
                parts.pop()
            if len(parts) == 1:
                return Reader._min_size(parts[0], facts, depth + 1) << shift
            c = next((p.a[0] for p in parts if p.op == "ite"), None)
            if c is not None:
                if c in facts:
                    a = cat(*(p.a[1] if p.op == "ite" and p.a[0] is c else given_facts(p, facts) for p in parts))
                    return Reader._min_size(a, facts, depth + 1) << shift
                if no(c) in facts:
                    b = cat(*(p.a[2] if p.op == "ite" and p.a[0] is c else given_facts(p, facts) for p in parts))
                    return Reader._min_size(b, facts, depth + 1) << shift
                fa, fb = add_fact(facts, c), add_fact(facts, no(c))
                a = cat(*(p.a[1] if p.op == "ite" and p.a[0] is c else given_facts(p, fa) for p in parts))
                b = cat(*(p.a[2] if p.op == "ite" and p.a[0] is c else given_facts(p, fb) for p in parts))
                return min(Reader._min_size(a, fa, depth + 1),
                           Reader._min_size(b, fb, depth + 1)) << shift
            return 0
        if op == "sext":
            return Reader._min_size(expr.a[0], facts, depth + 1)
        if op == "mul":
            a, b = expr.a
            if b.op == "const" and not (b.a[0] >> (b.w - 1)):
                return Reader._min_size(a, facts, depth + 1) * b.a[0]
            if a.op == "const" and not (a.a[0] >> (a.w - 1)):
                return Reader._min_size(b, facts, depth + 1) * a.a[0]
            return 0
        if op == "add":
            a, b = expr.a
            if b.op == "const":
                sv = b.a[0] - (1 << b.w) if b.a[0] >> (b.w - 1) else b.a[0]
                return max(0, Reader._min_size(a, facts, depth + 1) + sv)
            if a.op == "const":
                sv = a.a[0] - (1 << a.w) if a.a[0] >> (a.w - 1) else a.a[0]
                return max(0, Reader._min_size(b, facts, depth + 1) + sv)
            return Reader._min_size(a, facts, depth + 1) + Reader._min_size(b, facts, depth + 1)
        if op == "sub" and expr.a[1].op == "const":
            b = expr.a[1]
            sv = b.a[0] - (1 << b.w) if b.a[0] >> (b.w - 1) else b.a[0]
            return max(0, Reader._min_size(expr.a[0], facts, depth + 1) - sv)
        lo = 0
        for f in facts:
            if f.op == "slt" and f.a[1] is expr and f.a[0].op == "const":
                m = f.a[0].a[0]
                m = m - (1 << f.a[0].w) if m >> (f.a[0].w - 1) else m
                if m + 1 > lo:
                    lo = m + 1
            elif f.op == "not" and f.a[0].op == "slt" and f.a[0].a[0] is expr and f.a[0].a[1].op == "const":
                m = f.a[0].a[1].a[0]
                m = m - (1 << f.a[0].a[1].w) if m >> (f.a[0].a[1].w - 1) else m
                if m > lo:
                    lo = m
            elif f.op == "ult" and f.a[1] is expr and f.a[0].op == "const":
                if f.a[0].a[0] + 1 > lo:
                    lo = f.a[0].a[0] + 1
            elif f.op == "not" and f.a[0].op == "ult" and f.a[0].a[0] is expr and f.a[0].a[1].op == "const":
                if f.a[0].a[1].a[0] > lo:
                    lo = f.a[0].a[1].a[0]
            elif f.op == "not" and f.a[0].op == "eq" and f.a[0].a[0] is expr and is_const(f.a[0].a[1], 0):
                if 1 > lo:
                    lo = 1
            elif f.op == "eq" and f.a[0] is expr and f.a[1].op == "const" and not (f.a[1].a[0] >> (f.a[1].w - 1)):
                if f.a[1].a[0] > lo:
                    lo = f.a[1].a[0]
        return lo

    def gmalloc_call(self, slot, s):
        """Virtual FMalloc calls have the allocator itself in the first register."""
        op = {0x10: "QuantizeSize", engine_calls.FREE_AT: "Free",
              engine_calls.REALLOC_AT: "Realloc", engine_calls.MALLOC_AT: "Malloc"}.get(slot)
        if not op:
            raise NotPlain(f"calls GMalloc+{slot:#x}")
        return self.allocator(s, op, "FMalloc::" + op, member=True)

    def outside(self, to):
        """The name of a function of the system or of the C library, which the program only borrows."""
        if image.TRAPS <= to < image.TRAPS + 16 * len(self.a.traps):
            return self.a.traps[(to - image.TRAPS) // 16]
        name = self.p.names[to - BASE][0] if to - BASE in self.p.names else self.a.name_of(to)
        return "MSVCR120!" + name if to - BASE not in self.sizes or to - BASE in self.p.diverted else name

    def copy_into_heap(self, s, to, what, count):
        """Record a symbolic-length copy of a caller TArray/FString/literal/inline buffer into fresh temporary heap block(s)."""
        def dst_heaps(v, depth=0):
            if depth > 12:
                return None
            if dead_ptr(v, s.freed):
                return set()
            if v.op == "ptr" and v.a[1] == 0:
                if v.a[0] in s.heap and not s.heap[v.a[0]]:
                    return {v.a[0]}
                if v.a[0] in s.cond_heap and not s.cond_heap[v.a[0]][1]:
                    return {v.a[0]}
                return None
            if v.op == "ite":
                la, ra = dst_heaps(v.a[1], depth + 1), dst_heaps(v.a[2], depth + 1)
                if la is not None and ra is not None:
                    return la | ra
            return None
        targets = dst_heaps(to)
        if not targets:
            return False
        def resolve_src(v, depth=0):
            if depth > 12:
                return None
            if is_const(v, 0):
                return v
            if v.op == "const" and BASE <= v.a[0] < image.TRAPS:
                return v
            if v.op in ("leaf", "elem") and v.a[-1].kind in ("data", "obj"):
                return v
            if v.op == "ptr" and (v.a[0] == "stack" or v.a[0] in self.kinds):
                return v
            if v.op == "ptr" and v.a[0] in s.heap_copy and not s.heap.get(v.a[0]):
                return add(s.heap_copy[v.a[0]][0], const(v.a[1], 64))
            if v.op == "ptr" and v.a[0] in s.cond_heap and not s.cond_heap[v.a[0]][1]:
                if s.cond_heap[v.a[0]][2] is not None:
                    return add(s.cond_heap[v.a[0]][2][0], const(v.a[1], 64))
                if is_const(given_facts(s.cond_heap[v.a[0]][0], s.facts), 0):
                    return const(0, 64)
            if v.op == "add":
                left = resolve_src(v.a[0], depth + 1)
                if left is not None:
                    return add(left, v.a[1])
            if v.op == "ite":
                cond = given_facts(v.a[0], s.facts)
                if is_const(cond, 1):
                    return resolve_src(v.a[1], depth + 1)
                if is_const(cond, 0):
                    return resolve_src(v.a[2], depth + 1)
                la, ra = resolve_src(v.a[1], depth + 1), resolve_src(v.a[2], depth + 1)
                if la is not None and ra is not None:
                    return ite(v.a[0], la, ra)
            return None
        resolved = resolve_src(what)
        if resolved is None:
            return False
        for base in targets:
            if base in s.heap:
                s.heap_copy[base] = (resolved, count)
            elif base in s.cond_heap:
                lc, ldata, _, lhn = s.cond_heap[base]
                s.cond_heap[base] = (lc, ldata, (resolved, count), lhn)
        return True

    def unwrap_array_ptr(self, v, s=None, depth=0):
        """Collapse `ite(c, heapN/0, caller_array_data)` back to `caller_array_data` when `heapN` is empty."""
        if depth > 6:
            return v
        def is_data_leaf(n):
            return (n.op == "leaf" or (
                n.op == "elem" and n.a[1].op != "pair" and (n.a[0][0] == "*" or n.a[0].count("[]") == 1)
            )) and (n.a[-1].kind == "data" or (n.a[-1].kind == "obj" and n.a[-1].paths[0].endswith(".Data")))
        def grown_name(n):
            return n.a[0] + (n.a[-1].paths[0].replace("#data", "[]") if n.a[-1].kind == "data" else n.a[-1].paths[0] + "[]")
        if v.op == "var" and (first := v.a[0].first.get(v)) is not None and first is not v:
            u = self.unwrap_array_ptr(first, s, depth + 1)
            if is_data_leaf(u):
                nxt = v.a[0].next.get(v)
                if nxt is None or self.unwrap_array_ptr(nxt, s, depth + 1) is u:
                    return u
        if v.op == "ite":
            if s is not None:
                cond = given_facts(v.a[0], s.facts)
                if is_const(cond, 1):
                    return self.unwrap_array_ptr(v.a[1], s, depth + 1)
                if is_const(cond, 0):
                    return self.unwrap_array_ptr(v.a[2], s, depth + 1)
            a = self.unwrap_array_ptr(v.a[1], s, depth + 1)
            b = self.unwrap_array_ptr(v.a[2], s, depth + 1)
            if a is b:
                return a
            def is_empty_alloc_or_null(n):
                if is_const(n, 0):
                    return True
                if n.op == "ptr" and n.a[0] in self.allocations and not n.a[1]:
                    return s is None or (not s.heap.get(n.a[0]) and n.a[0] not in s.heap_copy)
                return False
            if is_data_leaf(a) and is_empty_alloc_or_null(b):
                if hasattr(self, "grown"):
                    self.grown.add(grown_name(a))
                return a
            if is_data_leaf(b) and is_empty_alloc_or_null(a):
                if hasattr(self, "grown"):
                    self.grown.add(grown_name(b))
                return b
        return v

    def array_op_index(self, ptr, byte_cnt, s):
        """Decode `(holder, at, elem_type, size, idx, elem_cnt)` for a symbolic-length `TArray` slice, or `None`."""
        ptr = self.unwrap_array_ptr(self.solid(ptr)[0], s)
        if ptr.op == "add":
            a0 = self.unwrap_array_ptr(self.solid(ptr.a[0])[0], s)
            a1 = self.unwrap_array_ptr(self.solid(ptr.a[1])[0], s)
            ptr = add(a0, a1)
        terms, off = linear(ptr)
        # Unwrap `ite(..., 0/heapN, leaf)` terms produced by `caller_realloc` / `Realloc(0, ...)`.
        unwrapped = {}
        for x, k in terms.items():
            lx = self.unwrap_array_ptr(self.solid(x)[0], s)
            unwrapped[lx] = unwrapped.get(lx, 0) + k
        terms = {x: k for x, k in unwrapped.items() if k}
        holders = [x for x, k in terms.items() if k == 1 and (
            x.op == "leaf" or (x.op == "elem" and x.a[1].op != "pair" and x.a[0].count("[]") == 1
                               and x.a[0] in self.kinds and not x.a[0].startswith("*"))
        ) and (x.a[-1].kind == "data" or (x.a[-1].kind == "obj" and x.a[-1].paths[0].endswith(".Data")))]
        if len(holders) != 1:
            return None
        holder = holders[0]
        leaf = holder.a[-1]
        to_type = self.to_level(holder, leaf.to)
        at = holder.a[0] + (leaf.paths[0].replace("#data", "[]") if leaf.kind == "data" else leaf.paths[0] + "[]")
        want_depth = 2 if holder.op == "elem" else 1
        if not to_type or to_type in ("void", "FScriptContainerElement") or at.count("[]") != want_depth:
            return None
        try:
            size = self.places.size(to_type)
        except NotPlain:
            return None
        cnt_terms, cnt_off = linear(byte_cnt)
        if not (size > 0 and off % size == 0 and cnt_off % size == 0
                and all(k % size == 0 for x, k in terms.items() if x is not holder)
                and all(k % size == 0 for k in cnt_terms.values())):
            return None
        def idx_of(t_map, o, skip=None):
            out = const(o // size, 64)
            for x, k in sorted(t_map.items(), key=lambda t: t[0].n):
                if x is not skip:
                    out = add(out, x if k == size else mul(x, const(k // size, 64)))
            return out
        inner_idx = idx_of(terms, off, holder)
        idx = node("pair", 64, holder.a[1], inner_idx) if holder.op == "elem" else inner_idx
        return holder, at, to_type, size, idx, idx_of(cnt_terms, cnt_off)

    def flush_array_mem(self, s, at):
        """Flush uncommitted element writes to `at` in `s.mem` into `s.calls` as `put` entries, or return `False`."""
        keys = [k for k in s.mem if isinstance(k[0], tuple) and k[0][0] == at]
        if not keys:
            return True
        for b, _ in keys:
            pair_ok = b[1].op == "pair" and b[1].a[0].op != "pair" and b[1].a[1].op != "pair" and b[0].count("[]") == 2
            if not pair_ok and (b[1].op == "pair" or not (b[0][0] == "*" or b[0].count("[]") == 1)):
                return False
        for k in keys:
            val = s.mem.pop(k)
            s.calls += (("put", k[0][0], k[0][1], k[1], val),)
        return True

    def array_copy_op(self, s, to, what, byte_cnt):
        """Return a `("move", ...)` or `("copy", ...)` call tuple for copying between `TArray`s, or `None`."""
        dst = self.array_op_index(to, byte_cnt, s)
        if dst is None:
            return None
        def resolve_heap_copy(v, depth=0):
            if depth > 12:
                return None
            if is_const(v, 0):
                return set()
            if v.op == "ptr":
                if v.a[0] in s.heap_copy and not s.heap.get(v.a[0]):
                    return {add(s.heap_copy[v.a[0]][0], const(v.a[1], 64))}
                if v.a[0] in s.cond_heap and not s.cond_heap[v.a[0]][1]:
                    if s.cond_heap[v.a[0]][2] is not None:
                        return {add(s.cond_heap[v.a[0]][2][0], const(v.a[1], 64))}
                    if is_const(given_facts(s.cond_heap[v.a[0]][0], s.facts), 0):
                        return set()
                return None
            if v.op == "ite":
                cond = given_facts(v.a[0], s.facts)
                if is_const(cond, 1):
                    return resolve_heap_copy(v.a[1], depth + 1)
                if is_const(cond, 0):
                    return resolve_heap_copy(v.a[2], depth + 1)
                la, ra = resolve_heap_copy(v.a[1], depth + 1), resolve_heap_copy(v.a[2], depth + 1)
                if la is not None and ra is not None:
                    return la | ra
            return None
        resolved = resolve_heap_copy(what)
        if resolved and len(resolved) == 1:
            what = next(iter(resolved))
        src = self.array_op_index(what, byte_cnt, s)
        if src is None:
            return None
        h_to, at_to, t_to, _, dst_idx, elem_cnt = dst
        h_wh, at_wh, t_wh, _, src_idx, _ = src
        if t_to != t_wh:
            return None
        for b, _ in s.mem:
            if isinstance(b, tuple) and b[0] in (at_to, at_wh):
                pair_ok = b[1].op == "pair" and b[1].a[0].op != "pair" and b[1].a[1].op != "pair" and b[0].count("[]") == 2
                if not pair_ok and (b[1].op == "pair" or not (b[0][0] == "*" or b[0].count("[]") == 1)):
                    return None
        self.flush_array_mem(s, at_to)
        if h_to is not h_wh:
            self.flush_array_mem(s, at_wh)
        self.kinds[at_to] = t_to
        self.lists[at_to] = h_to.a[0], h_to.a[-1]
        if h_to is h_wh:
            return ("move", at_to, dst_idx, src_idx, elem_cnt)
        self.kinds[at_wh] = t_wh
        self.lists[at_wh] = h_wh.a[0], h_wh.a[-1]
        return ("copy", at_to, dst_idx, at_wh, src_idx, elem_cnt)

    def array_zero_op(self, s, to, fill, byte_cnt):
        """Return a `("zero", ...)` call tuple for zeroing a `TArray` slice, or `None`."""
        if not is_const(fill, 0):
            return None
        dst = self.array_op_index(to, byte_cnt, s)
        if dst is None:
            return None
        h_to, at_to, t_to, _, dst_idx, elem_cnt = dst
        if not self.flush_array_mem(s, at_to):
            return None
        self.kinds[at_to] = t_to
        self.lists[at_to] = h_to.a[0], h_to.a[-1]
        return ("zero", at_to, dst_idx, elem_cnt)

    def fills(self, s, name, depth=0):
        """`memset`, `memcpy` and `memmove` of so many bytes: all is read before any is written."""
        to, what, count = (self.reg(s, r) for r in ("rcx", "rdx", "r8"))
        max_const = 8192 if name.endswith("memset") else 4096
        if count.op != "const" or count.a[0] > max_const:
            if name in ("MSVCR120!memmove", "MSVCR120!memcpy"):
                if self.copy_into_heap(s, to, what, count):
                    s.calls += ((">" + quoted(name), (("void *", to), ("void *", what), ("unsigned __int64", count))),)
                    self.forget(s)
                    s.regs["rax"] = to
                    return s
                if (op := self.array_copy_op(s, to, what, count)) is not None:
                    s.calls += ((">" + quoted(name), (("void *", to), ("void *", what), ("unsigned __int64", count))), op)
                    self.forget(s)
                    s.regs["rax"] = to
                    return s
                if depth < 4 and what.op == "ite" and self.array_op_index(to, count, s) is not None:
                    c, wa, wb = what.a
                    s1 = self.where(s.copy(), c)
                    s1.regs["rdx"] = wa
                    s2 = self.where(s.copy(), no(c))
                    s2.regs["rdx"] = wb
                    return self.join(c, self.fills(s1, name, depth + 1), self.fills(s2, name, depth + 1))
            elif name == "MSVCR120!memset":
                if (op := self.array_zero_op(s, to, ext(what, 0, 8), count)) is not None:
                    s.calls += ((">" + quoted(name), (("void *", to), ("int", ext(what, 0, 32)), ("unsigned __int64", count))), op)
                    self.forget(s)
                    s.regs["rax"] = to
                    return s
            raise NotPlain(f"{name} of a size it works out")
        n, filled = count.a[0], name.endswith("memset")
        s.calls += ((">" + quoted(name), (("void *", to), ("int", ext(what, 0, 32)) if filled else ("void *", what), ("unsigned __int64", count))),)
        steps = [(at, min(8, n - at)) for at in range(0, n, 8)]
        read = [cat(*[ext(what, 0, 8)] * k) if filled else self.fetch(add(what, const(at, 64)), k, s) for at, k in steps]
        for (at, k), v in zip(steps, read):
            self.store(s, *self.reach(add(to, const(at, 64)), s), v)
        self.forget(s)
        s.regs["rax"] = to
        return s

    def thread(self, s, name):
        s.calls += ((">" + quoted(name), ()),)
        self.assumed.add("it runs on the game's own thread")
        ours = self.fetch(const(BASE + self.a.rva("GGameThreadId"), 64), 4, s)
        self.forget(s)
        s.regs["rax"] = zext(ours, 64)
        return s

    def odd_number(self, s, name):
        """`_isnan` and `_finite`."""
        v = ext(s.regs["xmm0"], 0, 64)
        s.calls += ((">" + quoted(name), (("double", v),)),)
        yes = nan(v) if name.endswith("_isnan") else no(same(ext(v, 52, 11), const(0x7ff, 11)))
        self.forget(s)
        s.regs["rax"] = zext(yes, 64)
        return s

    MATHS = {**{n + "f": (n, 1, 32) for n in "sin cos tan asin acos atan sqrt floor exp log log10".split()}, **{n + "f": (n, 2, 32) for n in ("pow", "atan2", "fmod")},
             **{n: (n, 1, 64) for n in "sin cos tan asin acos atan sqrt floor ceil exp log log10".split()}, **{n: (n, 2, 64) for n in ("pow", "atan2", "fmod")}}

    def maths(self, s, name):
        what, count, w = self.MATHS[name.split("!")[1]]
        given = [ext(s.regs[f"xmm{i}"], 0, w) for i in range(count)]
        s.calls += ((">" + quoted(name), tuple(("float" if w == 32 else "double", v) for v in given)),)
        v = node("unk", w) if any(x.op == "unk" for x in given) else f("fsqrt", given[0]) if what == "sqrt" else node("math", w, what, *given)
        self.forget(s)
        s.regs["xmm0"] = cat(v, node("unk", 128 - w))
        return s

    def counter(self, s, name):
        """`QueryPerformanceCounter`: writes the offline clock sample and returns 1."""
        to = self.reg(s, "rcx")
        s.calls += ((">" + quoted(name), (("void *", to),)),)
        self.assumed.add("the clock reads the offline sample")
        sample = const(int.from_bytes(engine_calls.COUNTER_SAMPLE, "little"), 64)
        self.store(s, *self.deeper(*self.reach(to, s), 8), sample)
        self.forget(s)
        s.regs["rax"] = const(1, 64)
        return s

    def system_time(self, s, name):
        """`GetSystemTime`: writes Thursday 1 January 2026, midnight (`SYSTEMTIME`, 16 bytes)."""
        to = self.reg(s, "rcx")
        s.calls += ((">" + quoted(name), (("void *", to),)),)
        self.assumed.add("the clock reads the offline sample")
        raw = struct.pack("<8H", 2026, 1, 4, 1, 0, 0, 0, 0)
        for off in (0, 8):
            v = const(int.from_bytes(raw[off:off + 8], "little"), 64)
            self.store(s, *self.deeper(*self.reach(add(to, const(off, 64)), s), 8), v)
        self.forget(s)
        return s

    def tls_call(self, s, name):
        """`TlsAlloc`, `TlsGetValue`, `TlsSetValue` on the single game thread."""
        op = name.split("!")[1]
        if op == "TlsAlloc":
            self.tls_slots += 1
            s.calls += ((">" + quoted(name), ()),)
            self.forget(s)
            s.regs["rax"] = const(self.tls_slots, 64)
            return s
        slot = ext(self.reg(s, "rcx"), 0, 32)
        if op == "TlsGetValue":
            s.calls += ((">" + quoted(name), (("unsigned long", slot),)),)
            val = const(0, 64)
            for k, v in s.tls.items():
                val = ite(same(slot, k), v, val)
            self.forget(s)
            s.regs["rax"] = val
            return s
        val = self.reg(s, "rdx")
        s.calls += ((">" + quoted(name), (("unsigned long", slot), ("void *", val))),)
        s.tls.pop(slot, None)
        s.tls[slot] = val
        self.forget(s)
        s.regs["rax"] = const(1, 64)
        return s

    def lock(self, s, name):
        """Critical section operations on the single game thread."""
        at = self.reg(s, "rcx")
        if name.endswith(("SetCriticalSectionSpinCount", "InitializeCriticalSectionAndSpinCount")):
            args = (("void *", at), ("unsigned long", ext(self.reg(s, "rdx"), 0, 32)))
        else:
            args = (("void *", at),)
        s.calls += ((">" + quoted(name), args),)
        self.forget(s)
        if name.endswith(("TryEnterCriticalSection", "InitializeCriticalSectionAndSpinCount")):
            s.regs["rax"] = const(1, 64)
        return s

    def no_op_outside(self, s, name):
        if name.endswith("OutputDebugStringW"):
            s.calls += ((">" + quoted(name), (("const wchar_t *", self.reg(s, "rcx")),)),)
            self.forget(s)
            return s
        if name.endswith("!free"):
            s.calls += ((">" + quoted(name), (("void *", self.reg(s, "rcx")),)),)
            self.forget(s)
            return s
        if name.endswith("!_onexit"):
            fn = self.reg(s, "rcx")
            s.calls += ((">" + quoted(name), (("void *", fn),)),)
            self.forget(s)
            s.regs["rax"] = fn
            return s
        s.calls += ((">" + quoted(name), ()),)
        self.forget(s)
        s.regs["rax"] = const(0, 64)
        return s

    def string_cache(self, s, name):
        """`LoadStringCacheProperty`: returns a temporary `FString` holding the key text, matching `engine_calls._text`."""
        arg0 = self.reg(s, "rcx")
        if arg0.op != "const" or not (BASE <= arg0.a[0] < image.TRAPS):
            raise NotPlain(f"calls {name}")
        key = self.a.wide(arg0.a[0]).encode("utf-16-le") + b"\0\0"
        s.calls += ((">" + quoted(name), (("const wchar_t *", arg0),)),)
        self.forget(s)
        chars_base = f"heap{len(self.allocations)}"
        self.allocations[chars_base] = len(key)
        s.heap[chars_base] = {i: const(b, 8) for i, b in enumerate(key)}
        out_base = f"heap{len(self.allocations)}"
        self.allocations[out_base] = 16
        chars_ptr = node("ptr", 64, chars_base, 0)
        n = const(len(key) // 2, 32)
        s.heap[out_base] = {
            **{i: ext(chars_ptr, 8 * i, 8) for i in range(8)},
            **{8 + i: ext(n, 8 * i, 8) for i in range(4)},
            **{12 + i: ext(n, 8 * i, 8) for i in range(4)},
        }
        s.regs["rax"] = node("ptr", 64, out_base, 0)
        return s

    def wcsnicmp_call(self, s, name):
        """`_wcsnicmp` / `wcsncmp` / `_wcsicmp` / `wcscmp` / `_stricmp` / `strcmp` on constant strings."""
        short = name.rsplit("!", 1)[-1]
        bounded = short in ("_wcsnicmp", "wcsncmp", "_strnicmp", "strncmp")
        wide = "wcs" in short
        fold = "icmp" in short
        p1, p2 = self.reg(s, "rcx"), self.reg(s, "rdx")
        if bounded:
            count = self.reg(s, "r8")
            if count.op != "const" or count.a[0] > 256:
                raise NotPlain(f"calls {name}")
            n = count.a[0]
        else:
            count, n = None, 4096
        step = 2 if wide else 1
        def read_str(p):
            chars = []
            while len(chars) < n:
                v = self.fetch(add(p, const(step * len(chars), 64)), step, s)
                if v.op != "const":
                    return None
                c = v.a[0]
                if c == 0:
                    break
                chars.append(chr(c + 32) if fold and 65 <= c <= 90 else chr(c))
            return "".join(chars)
        x, y = read_str(p1), read_str(p2)
        if x is None or y is None:
            raise NotPlain(f"calls {name}")
        pt = "const wchar_t *" if wide else "const char *"
        args = ((pt, p1), (pt, p2), ("unsigned __int64", count)) if bounded else ((pt, p1), (pt, p2))
        s.calls += ((">" + quoted(name), args),)
        self.forget(s)
        res = (x > y) - (x < y)
        s.regs["rax"] = const(res & 0xFFFFFFFF, 64)
        return s

    def strlen_call(self, s, name):
        """`strlen` / `wcslen` on a constant NUL-terminated string."""
        p = self.reg(s, "rcx")
        step = 2 if name.endswith("wcslen") else 1
        k = 0
        while k < 4096:
            v = self.fetch(add(p, const(k * step, 64)), step, s)
            if v.op != "const":
                raise NotPlain(f"calls {name}")
            if v.a[0] == 0:
                break
            k += 1
        else:
            raise NotPlain(f"calls {name}")
        s.calls += ((">" + quoted(name), (("const void *", p),)),)
        self.forget(s)
        s.regs["rax"] = const(k, 64)
        return s

    def memcmp_call(self, s, name):
        """`memcmp(a, b, n)` for constant `n <= 256` and constant bytes."""
        p1, p2, count = (self.reg(s, r) for r in ("rcx", "rdx", "r8"))
        if count.op != "const" or count.a[0] > 256:
            raise NotPlain(f"calls {name}")
        n = count.a[0]
        b1, b2 = bytearray(), bytearray()
        for i in range(n):
            v1 = self.fetch(add(p1, const(i, 64)), 1, s)
            v2 = self.fetch(add(p2, const(i, 64)), 1, s)
            if v1.op != "const" or v2.op != "const":
                raise NotPlain(f"calls {name}")
            b1.append(v1.a[0])
            b2.append(v2.a[0])
        s.calls += ((">" + quoted(name), (("const void *", p1), ("const void *", p2), ("unsigned __int64", count))),)
        self.forget(s)
        res = (b1 > b2) - (b1 < b2)
        s.regs["rax"] = const(res & 0xFFFFFFFF, 64)
        return s

    def vsnwprintf_call(self, s, name):
        """`_vsnwprintf(Buffer, Count, Format, Arguments)` for constant format and constant arguments."""
        from decimal import Context, Decimal, ROUND_HALF_UP
        to, room_n, form_ptr, at = (self.reg(s, r) for r in ("rcx", "rdx", "r8", "r9"))
        if room_n.op != "const" or room_n.a[0] > 4096:
            raise NotPlain(f"calls {name}")
        if form_ptr.op != "const" or not (BASE <= form_ptr.a[0] < image.TRAPS):
            raise NotPlain(f"calls {name}")
        room = room_n.a[0]
        form = self.a.wide(form_ptr.a[0])
        arg_off = 0

        def read_wide_arg(p):
            if is_const(p, 0):
                return "(null)"
            if p.op == "const" and BASE <= p.a[0] < image.TRAPS:
                return self.a.wide(p.a[0])
            chars = []
            while len(chars) < 1024:
                v = self.fetch(add(p, const(2 * len(chars), 64)), 2, s)
                if v.op != "const":
                    raise NotPlain(f"calls {name}")
                if v.a[0] == 0:
                    return "".join(chars)
                chars.append(chr(v.a[0]))
            raise NotPlain(f"calls {name}")

        def one(m):
            nonlocal arg_off
            if m[4] == "%":
                return "%"
            if "*" in m[0]:
                raise NotPlain(f"calls {name}")
            val = self.fetch(add(at, const(arg_off, 64)), 8, s)
            arg_off += 8
            flags = "%" + m[1] + m[2]
            if m[4] == "s":
                return (flags + "s") % read_wide_arg(val)
            if m[4] in "diuxX":
                bits = 64 if m[3] in ("ll", "I64") else 32
                val = ext(val, 0, bits)
            elif m[4] == "c":
                val = ext(val, 0, 16)
            if val.op != "const":
                raise NotPlain(f"calls {name}")
            raw = val.a[0]
            if m[4] in "fFgGeE":
                x = struct.unpack("<d", struct.pack("<Q", raw))[0]
                if m[4] in "fF" and math.isfinite(x) and not m[1]:
                    wide, _, after = m[2].partition(".")
                    exact = Decimal(x).quantize(Decimal(1).scaleb(-int(after or 6)), ROUND_HALF_UP, Context(prec=400))
                    return f"{exact:f}".rjust(int(wide or 0))
                return (flags + m[4]) % x
            if m[4] in "di":
                return (flags + "d") % (raw - (1 << bits) if raw >> bits - 1 else raw)
            if m[4] in "uxX":
                return (flags + m[4].replace("u", "d")) % raw
            if m[4] == "c":
                return chr(raw)
            raise NotPlain(f"calls {name}")

        text = re.sub(r"%([-+ 0#]*)([\d*]*(?:\.[\d*]+)?)(ll|I64|l|h)?(\w|%)", one, form)
        raw_out = (text[:room].encode("utf-16-le") + b"\0\0")[:2 * room]
        s.calls += ((">" + quoted(name), (("wchar_t *", to), ("unsigned __int64", room_n), ("const wchar_t *", form_ptr), ("char *", at))),)
        for off in range(0, len(raw_out), 8):
            k = min(8, len(raw_out) - off)
            v = const(int.from_bytes(raw_out[off:off + k], "little"), 8 * k)
            dst = add(to, const(off, 64))
            if dst.op == "const" and BASE <= dst.a[0] < image.TRAPS:
                self.store(s, "program", dst.a[0] - BASE, v)
            else:
                self.write_at(dst, v, s)
        self.forget(s)
        res = len(text) if len(text) <= room else 0xFFFFFFFFFFFFFFFF
        s.regs["rax"] = const(res, 64)
        return s

    def wtoi_call(self, s, name):
        """`_wtoi(str)` on a constant wide string."""
        p = self.reg(s, "rcx")
        chars = []
        while len(chars) < 64:
            v = self.fetch(add(p, const(2 * len(chars), 64)), 2, s)
            if v.op != "const":
                raise NotPlain(f"calls {name}")
            if v.a[0] == 0:
                break
            chars.append(chr(v.a[0]))
        else:
            raise NotPlain(f"calls {name}")
        text = "".join(chars)
        m = re.match(r"\s*([+-]?\d+)", text)
        val = int(m[1], 10) if m else 0
        lo, hi = -(1 << 31), (1 << 31) - 1
        val = max(lo, min(hi, val))
        s.calls += ((">" + quoted(name), (("const wchar_t *", p),)),)
        self.forget(s)
        s.regs["rax"] = const(val & 0xFFFFFFFF, 64)
        return s

    def wcstoi64_call(self, s, name):
        """`_wcstoi64` / `_wcstoui64(str, endptr, base)` on a constant wide string and base."""
        p, rest, base_n = (self.reg(s, r) for r in ("rcx", "rdx", "r8"))
        base_n = ext(base_n, 0, 32)
        if base_n.op != "const":
            raise NotPlain(f"calls {name}")
        base = base_n.a[0]
        if base != 0 and not (2 <= base <= 36):
            raise NotPlain(f"calls {name}")
        chars = []
        while len(chars) < 64:
            v = self.fetch(add(p, const(2 * len(chars), 64)), 2, s)
            if v.op != "const":
                raise NotPlain(f"calls {name}")
            if v.a[0] == 0:
                break
            chars.append(chr(v.a[0]))
        else:
            raise NotPlain(f"calls {name}")
        text = "".join(chars)
        val, end = engine_calls._digits(text, base)
        bits = 64 if name.endswith("_wcstoui64") else 63
        res = engine_calls._whole(text, base, bits) if bits < 64 else min((1 << 64) - 1, val) & ((1 << 64) - 1)
        s.calls += ((">" + quoted(name), (("const wchar_t *", p), ("wchar_t **", rest), ("int", base_n))),)
        if not is_const(rest, 0):
            self.store(s, *self.deeper(*self.reach(rest, s), 8), add(p, const(2 * end, 64)))
        self.forget(s)
        s.regs["rax"] = const(res, 64)
        return s

    def wcsstr_call(self, s, name):
        """`wcsstr(haystack, needle)` on constant wide strings."""
        p1, p2 = self.reg(s, "rcx"), self.reg(s, "rdx")
        def read_wide(p):
            chars = []
            while len(chars) < 512:
                v = self.fetch(add(p, const(2 * len(chars), 64)), 2, s)
                if v.op != "const":
                    return None
                if v.a[0] == 0:
                    return "".join(chars)
                chars.append(chr(v.a[0]))
            return None
        hay, needle = read_wide(p1), read_wide(p2)
        if hay is None or needle is None:
            raise NotPlain(f"calls {name}")
        idx = hay.find(needle)
        s.calls += ((">" + quoted(name), (("const wchar_t *", p1), ("const wchar_t *", p2))),)
        self.forget(s)
        s.regs["rax"] = add(p1, const(2 * idx, 64)) if idx >= 0 else const(0, 64)
        return s

    def wchar_rule(self, s, name):
        """C-locale wide character helpers (`towupper`, `towlower`, `iswspace`, `iswdigit`)."""
        c = ext(self.reg(s, "rcx"), 0, 16)
        s.calls += ((">" + quoted(name), (("wchar_t", c),)),)
        op = name.split("!")[1]
        if op == "towupper":
            lo, hi = const(97, 16), const(122, 16)
            v = ite(both(no(less("ult", c, lo)), no(less("ult", hi, c))), sub(c, const(32, 16)), c)
        elif op == "towlower":
            lo, hi = const(65, 16), const(90, 16)
            v = ite(both(no(less("ult", c, lo)), no(less("ult", hi, c))), add(c, const(32, 16)), c)
        elif op == "iswdigit":
            lo, hi = const(48, 16), const(57, 16)
            v = zext(both(no(less("ult", c, lo)), no(less("ult", hi, c))), 32)
        else:
            yes = ZERO
            for code in (32, 9, 10, 11, 12, 13):
                yes = either(yes, same(c, const(code, 16)))
            v = zext(yes, 32)
        self.forget(s)
        s.regs["rax"] = zext(v, 64)
        return s

    def malloc_call(self, s, name):
        size = self.reg(s, "rcx")
        s.calls += ((">" + quoted(name), (("unsigned __int64", size),)),)
        self.forget(s)
        base = f"heap{len(self.allocations)}"
        extent = max(1, size.a[0]) if size.op == "const" else None
        self.allocations[base] = extent
        if hasattr(self, "alloc_sizes"):
            self.alloc_sizes[base] = size
        s.heap[base] = {}
        s.regs["rax"] = node("ptr", 64, base, 0)
        return s

    def strncpy_call(self, s, name):
        """`strncpy` / `wcsncpy` for constant `n <= 4096` and NUL-terminated constant chars at `src`."""
        to, src, count = (self.reg(s, r) for r in ("rcx", "rdx", "r8"))
        step = 2 if name.endswith("wcsncpy") else 1
        max_const = 16384
        if count.op != "const" or count.a[0] > max_const:
            if self.copy_into_heap(s, to, src, count if step == 1 else mul(count, const(step, 64))):
                s.calls += ((">" + quoted(name), (("void *", to), ("const void *", src), ("unsigned __int64", count))),)
                self.forget(s)
                s.regs["rax"] = to
                return s
            raise NotPlain(f"{name} of a size it works out")
        n = count.a[0] * step
        raw = bytearray()
        while len(raw) < n:
            b = self.fetch(add(src, const(len(raw), 64)), step, s)
            if b.op != "const":
                raise NotPlain(f"calls {name}")
            raw.extend(b.a[0].to_bytes(step, "little"))
            if b.a[0] == 0:
                break
        s.calls += ((">" + quoted(name), (("void *", to), ("void *", src), ("unsigned __int64", count))),)
        if to.op == "const" and BASE <= to.a[0] < image.TRAPS:
            # Write the string + NUL, and clear any previously-written bytes in the zero-padded tail.
            rva0 = to.a[0] - BASE
            for off in range(0, len(raw), 8):
                k = min(8, len(raw) - off)
                v = const(int.from_bytes(raw[off:off + k], "little"), 8 * k)
                self.store(s, "program", rva0 + off, v)
            lo_bit, hi_bit = 8 * (rva0 + len(raw)), 8 * (rva0 + n)
            for (b, leaf) in list(s.mem):
                if b == "program" and lo_bit <= leaf.at and leaf.at + leaf.width <= hi_bit:
                    s.mem[b, leaf] = const(0, leaf.width)
        else:
            if len(raw) < n:
                raw.extend(bytes(n - len(raw)))
            for off in range(0, n, 8):
                k = min(8, n - off)
                v = const(int.from_bytes(raw[off:off + k], "little"), 8 * k)
                self.store(s, *self.reach(add(to, const(off, 64)), s), v)
        self.forget(s)
        s.regs["rax"] = to
        if self.name_scopes.intersection(self.inside):
            s.regs["r8"] = node("unk", 64, "strncpy", 0, count)
        return s

    OUTSIDE = {**dict.fromkeys(["MSVCR120!" + n for n in MATHS], maths),
               "KERNEL32!GetCurrentThreadId": thread,
               "KERNEL32!QueryPerformanceCounter": counter,
               "KERNEL32!GetSystemTime": system_time,
               "KERNEL32!TlsAlloc": tls_call,
               "KERNEL32!TlsGetValue": tls_call,
               "KERNEL32!TlsSetValue": tls_call,
               "KERNEL32!EnterCriticalSection": lock,
               "KERNEL32!TryEnterCriticalSection": lock,
               "KERNEL32!LeaveCriticalSection": lock,
               "KERNEL32!InitializeCriticalSection": lock,
               "KERNEL32!DeleteCriticalSection": lock,
               "KERNEL32!SetCriticalSectionSpinCount": lock,
               "KERNEL32!InitializeCriticalSectionAndSpinCount": lock,
               "KERNEL32!IsDebuggerPresent": no_op_outside,
               "KERNEL32!OutputDebugStringW": no_op_outside,
               "LoadStringCacheProperty": string_cache,
               **{f"MSVCR120!{n}": f for n, f in dict(
                   memset=fills, memcpy=fills, memmove=fills, strncpy=strncpy_call, wcsncpy=strncpy_call,
                   _wcsnicmp=wcsnicmp_call, wcsncmp=wcsnicmp_call, _wcsicmp=wcsnicmp_call, wcscmp=wcsnicmp_call,
                   _stricmp=wcsnicmp_call, strcmp=wcsnicmp_call, strlen=strlen_call, wcslen=strlen_call, memcmp=memcmp_call,
                   _vsnwprintf=vsnwprintf_call, _wtoi=wtoi_call, _wcstoi64=wcstoi64_call, _wcstoui64=wcstoi64_call, wcsstr=wcsstr_call,
                   malloc=malloc_call, free=no_op_outside, _onexit=no_op_outside,
                   _isnan=odd_number, _finite=odd_number,
                   towupper=wchar_rule, towlower=wchar_rule, iswspace=wchar_rule, iswdigit=wchar_rule).items()}}

    @cached_property
    def lookup_slots(self):
        """FindId receives separate result addresses for the class and interface maps."""
        name = "UClass::FindFunctionByName"
        depth = self.pushed(name)
        slots = []
        for ins in self.original_instructions(name):
            if ins.mnemonic != "lea" or len(ins.operands) != 2:
                continue
            dst, src = ins.operands
            if (dst.type == x86.X86_OP_REG and dst.reg == x86.X86_REG_RDX
                    and src.type == x86.X86_OP_MEM and src.mem.base == x86.X86_REG_RSP and not src.mem.index):
                slots.append(src.mem.disp - depth)
        if len(set(slots)) != 2 or len(slots) != 2:
            raise NotPlain("cannot locate both function map result slots")
        return slots

    def find_event(self, rva, s, last):
        """The engine looks for a script's function by name: in the class's own map, then in those above it."""
        cls, name = self.reg(s, "rcx"), self.reg(s, "rdx")
        while cls.op == "ite" and (is_const(cls.a[1], 0) or is_const(cls.a[2], 0)):
            cls = cls.a[2] if is_const(cls.a[1], 0) else cls.a[1]
        if cls.op == "ite":
            cond, one, two = cls.a
            a_s, b_s = s.copy(), s.copy()
            a_s.regs["rcx"], b_s.regs["rcx"] = one, two
            return self.join(cond, self.find_event(rva, a_s, last), self.find_event(rva, b_s, last))
        if cls.op == "leaf" and ".Class" in cls.a[1].paths or cls.op == "elem" and ".Class" in cls.a[-1].paths:
            base = cls.a[0]
            self.receiver_dependent |= base == "this"
            cls_kind = self.kinds[base]
            if cls_kind == "UObjectBase" and cls.op == "elem" and (own := self.weak(cls.a[1])):
                cls_kind = own
            self.assumed.add("it is of its own class, with no script's class below it" if base == "this" else
                             f"a `{cls_kind}` is taken to be of that class itself: one of a class made from it may do something else")
            cls = node("class", 64, cls_kind)
        if cls.op != "class" or name.op != "named" or name.a[1]:
            raise NotPlain(f"looks for a script's function it works out: {cls.op} {name.op} {name.a[-1]}")
        kind, name = cls.a[0], name.a[0]
        s.regs["rcx"] = cls
        entry = BASE + self.inside[-1]
        seen = 4 if last is None else forwarding_slots(self.p, SimpleNamespace(storage=self.stored), entry, last - entry)
        sig = self.p.prototype(rva, *self.p.names[rva])
        # The x64 lookup reuses the third argument's home for FindId's
        # result. An aggregate address left in R8 is not an include-super
        # flag. Keep genuine enum arguments, including an explicit zero.
        if sig.params == ("FName", "enum EIncludeSuperFlag::Type") and self.reg(s, "r8").op == "ptr":
            seen = min(seen, 2)
        s.calls += ((">UClass::FindFunctionByName", self.handed(sig, s, seen)),)
        looked, found = self.events.find(kind, name)
        key = quoted(name)
        say = lambda what: s.calls.__add__(((">" + what, ()),))
        for of, some, interface in looked:
            offset = self.lookup_slots[interface]
            out = f"@stack{0x10000 - (s.regs['rsp'].a[1] + offset)};"
            s.calls = say(f"{self.FIND}(@map {of};,{out},n{key};)")
            if some:
                s.calls = say(f"folded-low32(n{key};)")
                s.calls = say(f"{self.INLINE}(@map {of}+56;)")
        if found:
            s.calls = say(f"{self.debug_get}(@map {found[0]};,{found[1]})")
        self.forget(s)
        s.regs["rax"] = node("function", 64, *found) if found else const(0, 64)
        return s

    def forget(self, s):
        """What a call leaves in the registers it may use for itself is nobody's to read."""
        s.regs = {k: v if k in ("rsp", "rbx", "rbp", "rsi", "rdi", "r12", "r13", "r14", "r15") or k in (f"xmm{i}" for i in range(6, 16)) else node("unk", v.w) for k, v in s.regs.items()}

    FIND = quoted("TSet<TPair<FName,UFunction *>,TDefaultMapKeyFuncs<FName,UFunction *,0>,FDefaultSetAllocator>::FindId")
    INLINE = quoted("TSizedInlineAllocator<1,32,TSizedDefaultAllocator<32> >::ForElementType<FSetElementId>::GetInlineElements")

    @cached_property
    def debug_get(self):
        rva = self.a.by_name["TArray<FKey,TSizedDefaultAllocator<32> >::DebugGet"][0][0]
        return quoted(self.p.folded_name(rva))

    def run_event(self, s):
        """A script's function is run, or would be: no script stands behind it here, so nothing is what it does and gives."""
        this, what, given = (self.reg(s, r) for r in ("rcx", "rdx", "r8"))
        if what.op != "function":
            raise NotPlain("runs a script's function it works out")
        if RAN in s.stack:
            s.stack[RAN], self.ran_at = const(1, 8), s.regs["rsp"]
        else:
            s = self.event_ran(s, this, what, given)
        self.forget(s)
        return s

    def event_ran(self, s, this, what, given):
        """`UObject::ProcessEvent`, from its own first instruction."""
        s.calls += ((">UObject::ProcessEvent", self.event_given(s, this, what, given)),)
        if self.events.values(*what.a)["FunctionFlags"] & Events.NATIVE:
            gone = ext(self.fetch(add(this, const(self.a.layouts.field("UObject", "ObjectFlags")[0], 64)), 4, s), 14, 1)
            if not is_const(gone, 1):
                on = self.native_event(s.copy(), this, what, given)
                s = on if is_const(gone, 0) else self.join(gone, s, on)
        s.calls += ((">__security_check_cookie(@symbol __security_cookie;)", ()),)
        return s

    def original_instructions(self, name):
        (rva, size, _), = self.p.variants(name)
        code = bytearray(self.a.read(BASE + rva, size))
        if name in self.a.first_bytes:
            first = self.a.first_bytes[name][1]
            code[:len(first)] = first
        return self.p.md.disasm(bytes(code), BASE + rva)

    @cached_property
    def invoke_returns(self):
        """Calls between dispatch through UFunction::Func and returning to ProcessEvent."""
        offset = self.a.layouts.field("UFunction", "Func")[0]
        ops = self.original_instructions("UFunction::Invoke")
        for ins in ops:
            if ins.mnemonic == "call" and ins.operands[0].type == x86.X86_OP_MEM and ins.disp == offset:
                break
        calls = []
        for ins in ops:
            if ins.mnemonic == "ret":
                return tuple(calls)
            if ins.mnemonic in ("nop", "mov", "xor", "add", "lea", "pop"):
                continue
            if (ins.mnemonic == "call" and ins.operands[0].type == x86.X86_OP_IMM
                    and self.p.names.get(ins.operands[0].imm - BASE, (None,))[0] == "__security_check_cookie"):
                calls.append((">__security_check_cookie(@symbol __security_cookie;)", ()))
                continue
            raise NotPlain("unknown instruction returning from UFunction::Invoke")
        raise NotPlain("could not locate the return from UFunction::Invoke")

    def pushed(self, name):
        """How far a function's own frame reaches down, the pushed registers and what it takes: before any of its calls."""
        if name not in self.deep:
            down = 0
            for i in self.original_instructions(name):
                down += 8 * (i.mnemonic == "push")
                if i.mnemonic == "sub" and i.op_str.startswith("rsp, "):
                    self.deep[name] = down + i.operands[1].imm
                    break
        return self.deep[name]

    # How the engine copies each kind of argument out of the block: by its bytes, or as a thing.
    BYTES = frozenset(f"U{k}Property" for k in "Struct Float Int Bool Byte Name UInt32 UInt64 UInt16 Double Int8 Int16 Int64".split())
    THINGS = frozenset(("UObjectProperty", "UClassProperty"))
    COPY = quoted("folded[UProperty::CopyCompleteValueFromScriptVM/UProperty::CopyCompleteValueToScriptVM]")

    @cached_property
    def frame_offset(self):
        """Offset of `FFrame` above `UObject::ProcessEvent`'s `sub rsp` frame base (`0x50` client, `0x40` server)."""
        insns = list(self.original_instructions("UObject::ProcessEvent"))
        rbp_off, seen_sub = 0, False
        for ins in insns[:24]:
            if ins.mnemonic == "sub" and ins.op_str.startswith("rsp, "):
                seen_sub = True
            elif seen_sub and ins.mnemonic == "lea" and len(ins.operands) == 2 and ins.operands[0].type == x86.X86_OP_REG \
                    and ins.reg_name(ins.operands[0].reg) == "rbp" and ins.operands[1].type == x86.X86_OP_MEM \
                    and ins.reg_name(ins.operands[1].mem.base) == "rsp":
                rbp_off = ins.operands[1].mem.disp
                break
        fframe_rvas = {r for r, _, _ in self.p.variants("FFrame::FFrame")}
        for i, ins in enumerate(insns):
            if ins.mnemonic == "call" and ins.operands[0].type == x86.X86_OP_IMM and (ins.operands[0].imm - BASE) in fframe_rvas:
                for prev in reversed(insns[max(0, i - 16):i]):
                    if prev.mnemonic == "lea" and len(prev.operands) == 2 and prev.operands[0].type == x86.X86_OP_REG \
                            and prev.reg_name(prev.operands[0].reg) == "rcx" and prev.operands[1].type == x86.X86_OP_MEM:
                        base = prev.reg_name(prev.operands[1].mem.base)
                        if base == "rbp":
                            return rbp_off + prev.operands[1].mem.disp
                        if base == "rsp":
                            return prev.operands[1].mem.disp
        raise NotPlain("could not locate FFrame offset in UObject::ProcessEvent")

    def native_event(self, s, this, what, given):
        """An event the program itself has: it is run here, or goes to the other side of the connection."""
        of, at = what.a
        name, values, (links, props) = self.events.classes[of][at]
        event = quoted(f"{of}::{name}")
        top = s.regs["rsp"].a[1]
        own = top - self.pushed("UObject::ProcessEvent")
        block = self.event_given(s, this, what, given)
        # Whose it is to run.
        table = self.fetch(this, 8, s)
        if table.op != "const":
            raise NotPlain("an event of a thing whose class it works out")

        def through(slot):
            to = self.fetch(add(table, const(slot, 64)), 8, s).a[0]
            named = self.p.virtual_target(table.a[0] - BASE, slot, to - BASE)
            return to - BASE, quoted((named or self.p.names[to - BASE])[0])
        rva, whose = through(0x1e8)
        nothing = ("void *", const(0, 64))
        s.calls += ((">" + whose, (*block, nothing)),)
        s.regs.update(rcx=this, rdx=what, r8=given, r9=const(0, 64), rsp=node("ptr", 64, "stack", own - 8))
        s = self.whole(rva, s, this)
        space = ext(s.regs["rax"], 0, 32)
        away, here = ext(space, 0, 1), ext(space, 1, 1)
        if "unk" in (away.op, here.op):
            raise NotPlain("an event whose place to run is undefined")
        if not is_const(away, 0):
            # ProcessEvent calls the receiver's virtual CallRemoteFunction
            # before local invocation. Its owner and world lookups, and any
            # writes to the receiver, are part of the same ordered effect.
            remote, send = through(0x1f0)
            sent = self.where(s.copy(), away)
            sent.calls += ((">" + send, (*block, nothing, nothing)),)
            sent.regs.update(rcx=this, rdx=what, r8=given, r9=const(0, 64), rsp=node("ptr", 64, "stack", own - 8))
            self.store(sent, "stack", own + 32, const(0, 64))
            sent = self.whole(remote, sent, this)
            if sent is None:
                raise NotPlain("remote event has no return")
            s = sent if is_const(away, 1) else self.join(away, sent, s)
        self.forget(s)
        s.regs["rsp"] = node("ptr", 64, "stack", top)
        if is_const(here, 0):
            return s
        on = s.copy()
        size, taken = values["PropertiesSize"], values["ParmsSize"]
        if links["FirstPropertyToInit"] or taken and (given.op != "ptr" or given.a[0] != "stack"):
            raise NotPlain("an event with things of its own to set up")
        for field, kind, _, data, chain in props:
            if "Outer" in chain:
                continue
            if not data["PropertyFlags"] & 0x100 and kind not in self.BYTES | self.THINGS | {"UStrProperty", "UArrayProperty"}:
                raise NotPlain(f"hands an event a {kind[1:]}")
        stack = lambda off: f"@stack{0x10000 - off};"
        frame = own + self.frame_offset
        low, local = own, None
        say = lambda text: on.calls.__add__(((">" + text, ()),))
        if size:
            low -= (size + 15 + 15) & ~15
            on.calls = say(f"__chkstk({own - low})")
            local = (low + 0x30 + 15) & ~15
        ptr = lambda off: const(0, 64) if off is None else node("ptr", 64, "stack", off)
        first = links["Children"]
        chain = node("property", 64, of, at, first) if first else const(0, 64)
        void = lambda v: ("void *", v)
        on.calls += ((">FFrame::FFrame", (void(ptr(frame)), ("this *", this), ("UFunction *", what), void(ptr(local)), nothing, ("UField *", chain))),)
        # Where its list of places to come back to would lie once it no longer fits in the eight kept in the frame itself.
        flow = stack(frame + self.a.layouts.field("FFrame", "FlowStack")[0] + 32)
        heap = "TSizedHeapAllocator<32,FMemory>::"
        on.calls = say(quoted(heap + "ForElementType<unsigned int>::ForElementType<unsigned int>") + f"({flow})")
        on.calls = say(quoted(heap + "ForAnyElementType::ForAnyElementType") + f"({flow})")
        where = lambda off: "@;" if off is None else stack(off)
        block_at = given.a[1] if given.op == "ptr" else None
        on.calls = say(quoted("MSVCR120!memcpy") + f"({where(local)},{where(block_at)},{taken})")
        on.calls = say(quoted("MSVCR120!memset") + f"({where(None if local is None else local + taken)},0,{size - taken})")
        for i in range(size):
            on.stack[local + i] = on.stack.get(block_at + i, node("unk", 8)) if i < taken else const(0, 8)
        for field, v in {"Node": what, "Object": this, "Code": const(0, 64), "Locals": ptr(local), "PropertyChainForCompiledIn": chain,
                         "MostRecentPropertyAddress": const(0, 64), "MostRecentProperty": const(0, 64)}.items():
            if field in self.a.layouts.of("FFrame")[1]:
                self.store(on, "stack", frame + self.a.layouts.field("FFrame", field)[0], v)
        # Where an argument is handed back, each such and the result have a note of their own on the stack.
        back = [data["PropertyFlags"] & 0x500 for _, _, _, data, chain in props if "Outer" not in chain and data["PropertyFlags"] & 0x100]
        low -= 0x30 * len(back) if 0x100 in back else 0
        gives = values["ReturnValueOffset"]
        result = ptr(block_at + gives) if block_at is not None else const(gives, 64)
        width = self.a.layouts.field("UFunction", "ReturnValueOffset")[1]
        returned = ("nothing", result) if gives == (1 << (8 * width)) - 1 else void(result)
        for label in ("UFunction::Invoke", None):
            if label:
                args = (("UFunction *", what), ("this *", this), void(ptr(frame)))
            else:
                rva = values["Func"] - BASE if values["Func"] >= BASE else values["Func"]
                label = f"{of}::exec{name}"
                args = (("this *", this), void(ptr(frame)))
            on.calls += ((">" + quoted(label), args + (returned,)),)
        on.regs.update(rcx=this, rdx=ptr(frame), r8=result, rsp=ptr(low - 8 - self.pushed("UFunction::Invoke") - 8))
        self.frames[frame] = of, at, block_at
        on = self.whole(rva, on, this)
        on.calls += self.invoke_returns
        say = lambda text: on.calls.__add__(((">" + text, ()),))
        on.calls = say(f"FFrame::~FFrame({stack(frame)})")
        on.calls = say(quoted("KERNEL32!GetCurrentThreadId") + "()")
        on.calls = say(quoted(heap + "ForElementType<unsigned int>::~ForElementType<unsigned int>") + f"({flow})")
        self.forget(on)
        on.regs["rsp"] = node("ptr", 64, "stack", top)
        return on if is_const(here, 1) else self.join(here, on, s)

    def static_made(self, name, rva, s):
        """What sets a static up by a call: a name from its text. What is to be undone at the end is nobody's to see."""
        if name == "atexit":
            self.forget(s)
            s.regs["rax"] = const(0, 64)
            return s
        if name == "FName::Init":
            to, text = self.reg(s, "rcx"), self.reg(s, "rdx")
            if to.op != "const" or text.op != "const" or not text.a[0]:
                return None
            narrow = self.p.names[rva][1].startswith("?Init@FName@@AEAAXPEBD")
            said = self.a.text(text.a[0]).decode("latin-1") if narrow else self.a.wide(text.a[0])
            head, _, tail = said.rpartition("_")
            number = 0
            if head and tail.isdigit() and (tail == "0" or tail[0] != "0"):
                said, number = head, int(tail) + 1
            v = node("named", 64, said, number)
            self.setting.update({to.a[0] + i: ext(v, 8 * i, 8) for i in range(8)})
            self.forget(s)
            s.regs["rax"] = to
            return s
        return None

    def step_argument(self, s):
        """`FFrame::StepExplicitProperty`: the next argument is taken out of the block an event was handed."""
        frame, to, what = (self.reg(s, r) for r in ("rcx", "rdx", "r8"))
        if frame.op != "ptr" or frame.a[1] not in self.frames or what.op != "property":
            raise NotPlain("steps a script it works out")
        of, at, block = self.frames[frame.a[1]]
        field, kind, _, data, _ = self.events.classes[of][at][2][1][what.a[2] - 1]
        label = quoted(f"{of}::{self.events.classes[of][at][0]}.{field}")
        say = lambda text: s.calls.__add__(((">" + text, ()),))
        stack = lambda off: f"@stack{0x10000 - off};"
        s.calls = say(f"FFrame::StepExplicitProperty({stack(frame.a[1])},{stack(to.a[1]) if to.op == 'ptr' else '@;'},@property {label};)")
        # For a by-value struct, string, or array the virtual copy can allocate or traverse fields.
        if kind in ("UStructProperty", "UStrProperty", "UArrayProperty") and not data["PropertyFlags"] & 0x100:
            return self.whole(self.a.rva("FFrame::StepExplicitProperty"), s, frame)
        off, size = data["Offset_Internal"], data["ElementSize"] * data["ArrayDim"]
        recent = frame.a[1] + self.a.layouts.field("FFrame", "MostRecentPropertyAddress")[0]
        if data["PropertyFlags"] & 0x100:
            self.store(s, "stack", recent, node("ptr", 64, "stack", block + off))
        else:
            local = self.load(s, "stack", frame.a[1] + self.a.layouts.field("FFrame", "Locals")[0], 8).a[1] + off
            self.store(s, "stack", recent, node("ptr", 64, "stack", local))
            if to.op == "ptr":
                if to.a[0] != "stack":
                    raise NotPlain("takes an argument to somewhere else")
                if kind in self.THINGS:
                    s.calls = say(f"UObjectPropertyBase::CopyCompleteValueToScriptVM(@property {label};,{stack(to.a[1])},{stack(local)})")
                    for i in range(data["ArrayDim"]):
                        s.calls = say(f"UObjectProperty::GetObjectPropertyValue(@property {label};,{stack(local + 8 * i)})")
                else:
                    s.calls = say(f"{self.COPY}(@property {label};,{stack(to.a[1])},{stack(local)})")
                    s.calls = say(quoted("MSVCR120!memcpy") + f"({stack(to.a[1])},{stack(local)},{size})")
                for i in range(size):
                    s.stack[to.a[1] + i] = s.stack.get(local + i, node("unk", 8))
        self.forget(s)
        return s

    def event_given(self, s, this, what, given):
        """What an event is handed, with each argument in the block as it stands."""
        if what.op != "function":
            raise NotPlain("runs a script's function it works out")
        kind = self.events.handed(*what.a)
        if kind and given.op == "ptr" and given.a[0] == "stack":
            leaves = self.places.of(kind)
            held = []
            for leaf in leaves:
                lo, hi = leaf.at // 8, (leaf.at + max(leaf.width, 1) + 7) // 8
                v = ext(self.load(s, "stack", given.a[1] + lo, hi - lo), leaf.at - 8 * lo, leaf.width) if leaf.width else const(0, 1)
                held.append(v)
            by_path = {leaf.paths[0]: (i, leaf, v) for i, (leaf, v) in enumerate(zip(leaves, held))}
            def resolve_event_str(v, depth=0):
                if depth > 6:
                    return None
                if is_const(v, 0):
                    return v
                if v.op == "const" and BASE <= v.a[0] < image.TRAPS:
                    return node("text", 64, self.a.wide(v.a[0]))
                if v.op in ("leaf", "elem") and v.a[-1].kind == "data":
                    return v
                if v.op == "ptr" and v.a[0] in s.heap_copy:
                    return resolve_event_str(s.heap_copy[v.a[0]][0], depth + 1)
                if v.op == "ite":
                    a, b = resolve_event_str(v.a[1], depth + 1), resolve_event_str(v.a[2], depth + 1)
                    if a is not None and b is not None and a.op != "text" and b.op != "text":
                        return ite(v.a[0], a, b)
                return None
            for path, (i, leaf, v) in by_path.items():
                if path.endswith("#data"):
                    num_entry = by_path.get(path[:-5] + "#num")
                    if num_entry:
                        if leaf.to == "wchar_t" and (tv := heap_text(v, num_entry[2], s.heap, heap_name=s.heap_name)) is not None:
                            held[i] = tv
                        elif (rv := resolve_event_str(v)) is not None:
                            held[i] = rv if rv.op in ("text", "name_text") else ite(same(num_entry[2], const(0, 32)), const(0, 64), rv)
            given = node("block", 64, kind, given.a[1], *held)
        elif kind:
            raise NotPlain("hands an event what lies elsewhere")
        return ("this *", this), ("UFunction *", what), ("void *", given)

    AT_HAND = ("UWorld", "ULevel", "AShooterGameState", "APrimalWorldSettings", "UShooterGameInstance", "AShooterGameMode", "UShooterEngine",
               "UShooterGameUserSettings", "UShooterGameViewportClient")

    @cached_property
    def call_slots(self):
        return Calls(self.p, SimpleNamespace(storage=self.stored))

    def unused_slot(self, rva, slot):
        """Prove the incoming register dead on every branch, before any read or external transfer."""
        if rva not in self.bodies:
            self.bodies[rva] = self.control(rva, self.sizes[rva])
        fn = self.bodies[rva]
        if isinstance(fn, str):
            return False
        todo, visited = [BASE + rva], set()
        while todo:
            at = todo.pop()
            if at in visited:
                continue
            visited.add(at)
            block, after = fn.blocks[at]
            if not block:
                return False
            size = block[-1].address + block[-1].size - at
            use = self.call_slots.use(at, size, slot)
            if use == "later" and after:
                todo.extend(after)
            elif use != "dead":
                return False
        return True

    def folded_slots(self, rva, ops, s):
        """An alias group can agree on the storage it takes even when its C++ declarations disagree."""
        if rva not in self.p.folded:
            return None
        label = ">" + quoted(self.p.folded_name(rva))
        if ops and ops[-1] in (("ret", ""), ("ret", "0")):
            if len(ops) == 1 or len(ops) == 2 and (ops[0] == ("xor", "eax, eax") or
                    re.fullmatch(r"mov (al|ax|eax|rax), -?(0x)?[0-9a-f]+", " ".join(ops[0]))):
                return label, ()
            if len(ops) == 2 and ops[0] == ("mov", "rax, rcx"):
                return ">folded-pointer", (("void *", self.reg(s, "rcx")),)
            if len(ops) == 2 and ops[0] == ("mov", "eax, ecx"):
                low = self.reg(s, "ecx")
                if low.op == "ext" and low.a[0].op in ("leaf", "elem") and low.a[0].a[-1].kind == "name":
                    return ">folded-low32", (("FName", low.a[0]),)
            if len(ops) == 2 and ops[0] in (("mov", "rax, rdx"), ("mov", "eax, edx")):
                wide = ops[0][1] == "rax, rdx"
                value = self.reg(s, "rdx" if wide else "edx")
                return label, (("void *", node("unseen", 64)), ("void *" if wide else "unsigned int", value))
        try:
            bounds = self.call_slots.pointer_slots(rva)
        except NotPlain:
            return None
        if bounds:
            common, possible = bounds
            args = self.handed(Signature(False, "void", ("void *",) * common), s)
            for i in range(common, possible):
                if rva not in self.bodies:
                    self.bodies[rva] = self.control(rva, self.sizes[rva])
                fn = self.bodies[rva]
                if isinstance(fn, str):
                    return None
                block, _ = fn.blocks[BASE + rva]
                if not block:
                    return None
                size = block[-1].address + block[-1].size - (BASE + rva)
                if self.call_slots.use(BASE + rva, size, i) == "read pointer width":
                    args += (("void *", self.argument(s, i, "void *")),)
                elif self.unused_slot(rva, i):
                    args += (("void *", node("unseen", 64)),)
                else:
                    return None
            return label, args
        # A complete body that only saves incoming registers in their own
        # x64 home slots consumes no argument. Retain the symbol group.
        if spills_only(self.a.read(BASE + rva, self.sizes[rva])):
            return label, ()
        return None

    def callee(self, r, s):
        """Several names may share one body: the one that fits what it is called on, as the asker decides it."""
        if r not in self.p.folded:
            return self.p.names[r]
        if single := self.p.single_symbol(r):
            return single
        this, kinds = self.reg(s, "rcx"), set()
        if this.op == "ptr" and this.a[0] in self.kinds:
            kinds = self.p.receivers(self.kinds[this.a[0]], this.a[1])
        if not kinds:
            # The one world, its level, its mode and the engine every question is asked in are of the game's own classes.
            some, off = linear(self.solid(this)[0])
            if len(some) == 1 and next(iter(some.values())) == 1:
                # The field offset may have been added after the null checks.
                p, _ = self.solid(next(iter(some)))
            else:
                p = None
            if p is not None and p.op in ("leaf", "elem") and p.a[-1].kind == "obj":
                to = self.to_level(p, p.a[-1].to)
                own = [k for k in self.AT_HAND if to in self.p.above(k)]
                if len(own) == 1 and to not in ("UObject", "AActor") and 0 <= off < self.places.size(own[0]):
                    kinds = self.p.receivers(own[0], off)
                elif to and to not in ("UObject", "AActor", "void") and self.is_object(to) and (sz := self.places.size(to)) and 0 <= off < sz:
                    kinds = self.p.receivers(to, off)
        if not kinds and (obj := self.called_on[-1]) is not None:
            # A part of the thing its caller was called on.
            at = 0 if this is obj else this.a[1] - obj.a[1] if this.op == obj.op == "ptr" and this.a[0] == obj.a[0] else \
                this.a[1].a[0] if this.op == "add" and this.a[0] is obj and this.a[1].op == "const" else -1
            if 0 <= at <= 1024 * 1024:
                kinds = self.p.shared_receivers(self.inside[-1], at)
        if kinds and (choice := self.p.member_at(r, frozenset(kinds))):
            return choice
        if common := self.p.common_call(r):
            return common
        raise NotPlain("a body of several names: " + self.p.names[r][0])

    def call_signature(self, rva, name, symbol, s):
        """Resolve a wide printf's actual slots at the call site. A variadic entry on its own has no such evidence."""
        try:
            return self.p.prototype(rva, name, symbol)
        except Unanswered as error:
            if str(error) != "variadic procedure" or name.rsplit("::", 1)[-1] not in (
                    "Printf__VA", "Sprintf__VA", "Snprintf__VA", "Logf__VA", "EnsureNotFalseFormatted",
                    "LowLevelOutputDebugStringf"):
                raise
            text = self.p.signatures.get(symbol, "")
            if not text.endswith(", ...)"):
                raise
            sig = signature(text.removesuffix(", ...)") + ")")
            if not sig.params or sig.params[-1] != "wchar_t *":
                raise
            slot = int(sig.member) + int(self.stored(sig)) + len(sig.params) - 1
            fmt = self.argument(s, slot, "wchar_t *")
            if fmt.op != "const":
                raise Unanswered("a format supplied at runtime") from None
            at = fmt.a[0]
            end = next((hi for lo, hi in self.sections if lo <= at < hi), None)
            if end is None or at % 2:
                raise Unanswered("a format outside constant storage") from None
            raw = bytearray()
            while at + 2 <= end:
                unit = self.a.read(at, 2)
                if unit == bytes(2):
                    types = tuple(wide_arguments(raw.decode("utf-16-le", "surrogatepass")))
                    return replace(sig, params=sig.params + types)
                raw += unit
                at += 2
            raise Unanswered("unterminated wide format") from None

    def argument(self, s, slot, t):
        if slot < 4:
            return s.regs[f"xmm{slot}"] if t in ("float", "double") else s.regs[("rcx", "rdx", "r8", "r9")[slot]]
        return self.load(s, "stack", s.regs["rsp"].a[1] + 8 + 8 * slot, 8)

    def handed(self, sig, s, seen=4):
        """The arguments of a call as `(type, value)`."""
        kinds = ["this *"] if sig.member else []
        if self.stored(sig):
            kinds.append("result *")
        kinds.extend(sig.params)
        out = []
        for i, t in enumerate(kinds):
            if seen <= i < 4:
                out.append((t, node("unseen", 64)))
                continue
            n = self.places.size(t)
            if (i >= 4 and n in (1, 2, 4, 8) and t in NUMBERS
                    and self.name_scopes.intersection(self.inside)):
                offset = s.regs["rsp"].a[1] + 8 * (i + 1)
                span = range(offset, offset + n)
                if all(pos not in s.stack for pos in span):
                    # Any read before assignment refuses the translation.
                    self.omitted.update(span)
                    out.append((t, node("unseen", 64)))
                    continue
            v = self.argument(s, i, t)
            if (i < 4 and (t in ("bool", "int", "unsigned int", "__int64", "unsigned __int64", "long", "unsigned long")
                           or t.startswith("enum ") and not t.endswith(("*", "&"))) and points(v)):
                out.append((t, node("unseen", 64)))
                continue
            if n not in (1, 2, 4, 8):
                t, n = t + " &", 8
            ev = ext(v, 0, 8 * n)
            if ev.hole and s.facts:
                ev = given_facts(ev, s.facts)
            if ev.hole:
                ev = node("unk", ev.w)
            out.append((t, ev))
        return tuple(out)

    def control(self, rva, size):
        """The ways through a function. One the compiler laid out in parts goes on past the end its first part has."""
        try:
            try:
                return self.ways(BASE + rva, size)
            except OffTheEnd:
                k = bisect.bisect_right(self.starts, rva)
                return self.ways(BASE + rva, self.starts[k] - rva)
        except NotPlain as e:
            return str(e)

    def along(self, code, start, at):
        """The instructions from there on, a few at a time: the decoder works through all it is given before it answers."""
        # Capstone constructs a Python instruction only when its iterator is
        # consumed. Stop at a branch without instantiating the rest of the window.
        while at < start + len(code):
            before = at
            for insn in self.p.md.disasm(code[at - start:at - start + 240], at):
                at = insn.address + insn.size
                yield insn
            if at == before:
                return

    @cached_property
    def register_name(self):
        return functools.lru_cache(maxsize=512)(self.p.md.reg_name)

    def decoded_from(self, code, start, at, stop_at=None):
        md = self.p.md
        if isinstance(md, Cs) and md.detail:
            stream = getattr(self, "_cs_stream", None)
            if stream is None or stream.csh != md.csh:
                stream = _CapstoneStream(md, self.register_name)
                self._cs_stream = stream
            return stream.iter_from(code, start, at, stop_at)
        return (decoded_instruction(insn, self.register_name) for insn in self.along(code, start, at))

    def ways(self, start, size):
        code, insns, heads, todo = self.a.read(start, size), {}, {start}, [start]
        end = start + size
        tables, straight = {}, set()
        decoded_from = self.decoded_from
        op_imm = x86.X86_OP_IMM
        try:
            md = self.p.md
            used_stream = False
            if isinstance(md, Cs) and md.detail:
                stream = getattr(self, "_cs_stream", None)
                if stream is None or stream.csh != md.csh:
                    stream = _CapstoneStream(md, self.register_name)
                    self._cs_stream = stream
                used_stream = stream.scan_ways(self, code, start, end, insns, heads, todo, tables, straight)
            if not used_stream:
                while todo:
                    at = todo.pop()
                    if at in insns:
                        continue
                    here = []
                    stopped = False
                    for insn in decoded_from(code, start, at, insns):
                        addr = insn.address
                        if addr in insns:
                            stopped = True
                            break
                        insns[addr] = insn
                        here.append(insn)
                        name = insn.mnemonic
                        if name == "ret" or name == "int3":
                            stopped = True
                            break
                        if name[0] == "j":
                            stopped = True
                            if insn.operands[0].type != op_imm:
                                if table := self.jump_table(here, at, insns):
                                    tables[addr] = at, table
                                    for t in table[2]:
                                        straight.add(t)
                                        if t not in heads:
                                            heads.add(t)
                                            if start <= t < end and t not in insns:
                                                todo.append(t)
                                break
                            target = insn.operands[0].imm
                            straight.add(target)
                            if target not in heads:
                                heads.add(target)
                                if start <= target < end and target not in insns:
                                    todo.append(target)
                            if name != "jmp":
                                fall = addr + insn.size
                                if fall not in heads:
                                    heads.add(fall)
                                    if start <= fall < end and fall not in insns:
                                        todo.append(fall)
                            break
                    if not stopped:
                        stream = getattr(self, "_cs_stream", None)
                        if not (stream is not None and stream.hit_stop):
                            if not here or here[-1].mnemonic != "call":
                                raise OffTheEnd("runs off its end")
        finally:
            stream = getattr(self, "_cs_stream", None)
            if stream is not None and stream._code is code:
                stream._code = None
                stream._buf = None
        blocks = {}
        for head in heads:
            if not start <= head < end:
                blocks[head] = (), ()
                continue
            here, at = [], head
            while True:
                insn = insns[at]
                here.append(insn)
                at += insn.size
                name = insn.mnemonic
                if name == "ret" or name == "int3":
                    after = ()
                elif name == "jmp" and insn.operands[0].type != op_imm:
                    # The check before a table holds only where nobody else comes to it.
                    begin, table = tables.get(insn.address, (None, None))
                    if begin != head or begin in straight:
                        tables.pop(insn.address, None)
                        after = ()
                    else:
                        after = tuple(dict.fromkeys(table[2]))
                elif name[0] == "j":
                    after = (insn.operands[0].imm,) if name == "jmp" else (insn.operands[0].imm, at)
                elif at in heads:
                    after = (at,)
                elif at not in insns:
                    after = ()
                else:
                    continue
                blocks[head] = here, after
                break
        return Ways(start, blocks, {at: table for at, (_, table) in tables.items()})

    def jump_table(self, here, at, insns):
        """A `switch`: the register that picks, the instructions that only look the place up, and where each number from 0 leads.
        `None` where the jump goes somewhere else."""
        jump, looks, place, bytes_at = here[-1], set(), None, None
        if jump.operands[0].type != x86.X86_OP_REG:
            return None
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
        # Its bound is checked right before it.
        before = sorted((i for i in insns.values() if i.address < at), key=lambda i: -i.address)[:8]
        bound = None
        if before and before[0].mnemonic == "ja" and before[0].address + before[0].size == at:
            bound = next((i.operands[1].imm for i in before if i.mnemonic == "cmp" and i.operands[1].type == x86.X86_OP_IMM), None)
        if place is None or bound is None or not 0 <= bound < 1024:
            return None
        many = range(bound + 1)
        if bytes_at is not None:
            many = self.a.read(BASE + bytes_at, bound + 1)
        return want, looks, [BASE + self.a.u32(BASE + place + 4 * k) for k in many]

    def name_guard(self, rva):
        """A private, typed initialization flag and the name constructed behind it.

        The PDB can reuse the guard spelling across translation units. Look up
        each address in its own data record and use its stable frame number.
        """
        flags = self.guards(rva)
        if len(flags) != 1 or image.PROGRAM.name != "ShooterGameServer.exe":
            return None
        guard, = flags
        entry = self.p.variable_at(guard, 4, self.places.size)
        if not entry or entry[1:] != (0, "unsigned int"):
            return None
        names = set()
        for ins in self.p.md.disasm(self.a.read(BASE + rva, self.sizes[rva]), BASE + rva):
            if ins.mnemonic != "lea":
                continue
            for op in ins.operands:
                if op.type == x86.X86_OP_MEM and ins.reg_name(op.mem.base) == "rip":
                    address = ins.address + ins.size + op.mem.disp
                    name = self.p.variable_at(address, 8, self.places.size)
                    if name and name[1:] == (0, "FName"):
                        names.add((address, name[0]))
        if len(names) != 1:
            return None
        (address, number), = names
        return {guard: self.p.scalars.get(guard, (f"static{entry[0]}", entry[2])),
                address: self.p.scalars.get(address, (f"static{number}", "FName"))}

    def guards(self, rva):
        """Where a function keeps whether its statics are set up: a number it reads, sets one bit of and puts back."""
        if rva not in self.guarded:
            found, reads, sets = set(), set(), {}
            for i in self.p.md.disasm(self.a.read(BASE + rva, self.sizes[rva]), BASE + rva):
                ops = i.operands
                if i.mnemonic == "mov" and len(ops) == 2:
                    mem = next((o for o in ops if o.type == x86.X86_OP_MEM and i.reg_name(o.mem.base) == "rip"), None)
                    if mem is not None and mem.size == 4:
                        to = i.address + i.size + mem.mem.disp
                        if ops[0].type == x86.X86_OP_REG:
                            reads.add(to)
                        elif ops[1].type == x86.X86_OP_REG and to in reads and sets.get(ops[1].reg, 0) > 0:
                            found.add(to)
                if i.mnemonic == "or" and ops[0].type == x86.X86_OP_REG and ops[1].type == x86.X86_OP_IMM and ops[1].imm > 0 and not ops[1].imm & (ops[1].imm - 1):
                    sets[ops[0].reg] = 12
                sets = {k: v - 1 for k, v in sets.items() if v > 1}
            self.guarded[rva] = found
        return self.guarded[rva]

    def set_up(self, fn, asks, first, after, s, inside):
        """The first call's way, for what it leaves in the statics: nothing else it does is of any later call."""
        key = asks.a[0].a[0], asks.a[1]
        if key in self.ready:
            return
        self.ready.add(key)
        self.assumed.add("its statics are taken as set up, as they are from the second call on")
        kept = self.setting, len(self.inside), len(self.called_on), self.steps, dict(self.reads), dict(self.kinds)
        self.setting = {}
        try:
            self.run(fn, first, s.copy(), frozenset({after}), inside)
            self.statics.update({at: v for at, v in self.setting.items() if v.op in ("const", "ext")})
        except NotPlain:
            # What it leaves is not known: whoever reads it is told so.
            pass
        self.setting = kept[0]
        del self.inside[kept[1]:], self.called_on[kept[2]:]
        self.steps, self.reads, self.kinds = kept[3:]

    def returned(self, fn, s):
        """After a jump to another function: the end, or the first instruction again where that function is this one."""
        back, self.comes_back = self.comes_back, False
        return {fn.start if back else None: (ONE, s)} if s else {}

    def run(self, fn, at, s, stops, inside=()):
        """Runs from `at` until each way ends, comes to one of `stops` or returns: `{where: (condition, state)}`, `None` for
        the return. A way that ends the program (a failed check) is in none of them."""
        while True:
            if at is None or at in stops:
                return {at: (ONE, s)}
            if at in fn.loops and at not in inside:
                ends = self.class_walk(fn, at, s) or self.loop(fn, at, s, inside)
                if not ends:
                    return {}
                if len(ends) == 1:
                    (at, (_, s)), = ends.items()
                    continue
                out = None
                for to, (c, after) in reversed(ends.items()):
                    one = self.run(fn, to, after, stops, inside)
                    out = one if out is None else self.merge(c, one, out)
                return out
            insns, after = fn.blocks[at]
            if not insns:
                s = self.call(at, s)
                return self.returned(fn, s)
            picks, looks, leads = fn.tables.get(insns[-1].address, (None, (), ()))
            picked = None
            for insn in insns:
                if insn.address in looks:
                    picked = picked or ext(self.reg(s, picks), 0, 32)
                    continue
                self.steps += 1
                # A guarded name runs its own conversion loops on first use.
                # Give each distinct initializer one reader budget, once.
                if self.steps > 30000 * (1 + len(self.name_scopes)):
                    raise NotPlain("too many ways through")
                mnem = insn.mnemonic
                if mnem[0] == "j" or mnem == "ret":
                    break
                if mnem == "call":
                    to, slot = self.target(insn, s, "calls what a table says"), self.slot(insn, s)
                    s.regs["rsp"] = add(s.regs["rsp"], const(-8, 64))
                    s = self.call(to, s, insn.address + insn.size, slot)
                    if s is None:
                        return {}
                    s.regs["rsp"] = add(s.regs["rsp"], const(8, 64))
                    continue
                try:
                    self.step(insn, s)
                except NullRead:
                    self.assumed.add("a read from the null page ends the program")
                    return {}
            if insn.mnemonic == "ret":
                return {None: (ONE, s)}
            if insn.mnemonic == "int3" or not after and insn.mnemonic == "call":
                return {}
            if not after:
                s = self.call(self.target(insn, s, "a jump through a table"), s, None, self.slot(insn, s))
                return self.returned(fn, s)
            if len(after) == 1:
                at = after[0]
                continue
            meet = fn.meet[at]
            until = stops if meet is None else stops | {meet}
            if picks:
                if picked.op == "const":
                    at = leads[picked.a[0]]
                    continue
                out = None
                for to in reversed(after):
                    here = ZERO
                    for k, lead in enumerate(leads):
                        if lead == to:
                            here = either(here, same(picked, const(k, 32)))
                    one = self.run(fn, to, s.copy(), until, inside)
                    out = one if out is None else self.merge(here, one, out)
                if meet is None or meet in stops or meet not in out:
                    return out
                c, s = out.pop(meet)
                if out:
                    return self.merge(c, self.run(fn, meet, s, stops, inside), out)
                at = meet
                continue
            c = self.condition(insn.mnemonic[1:], s)
            if (asks := c.a[0] if c.op == "not" else c).op == "ext" and asks.a[0].op == "guard":
                # Whether a static of the function is set up: it is, from the second call on. What it was set to is found by going that way.
                yes, other = (after[1], after[0]) if c.op == "not" else after[:2]
                self.set_up(fn, asks, other, yes, s, inside)
                at = yes
                continue
            if s.facts and c.op not in ("const", "unk"):
                if c in s.facts:
                    c = ONE
                elif no(c) in s.facts:
                    c = ZERO
                elif c.hole or c.op in ("ite", "eq", "slt", "ult", "both", "either") or c.op == "not" and c.a[0].op in ("ite", "eq", "slt", "ult", "both", "either"):
                    c = given_facts(c, s.facts)
            if c.op == "const":
                at = after[0 if c.a[0] else 1]
                continue
            if c.op == "unk" or c.hole:
                raise NotPlain("a jump on something undefined in " + self.p.names[self.inside[-1]][0])
            other = s.copy()
            other.facts, s.facts = add_fact(s.facts, c), add_fact(s.facts, no(c))
            one, two = self.run(fn, after[0], other, until, inside), self.run(fn, after[1], s, until, inside)
            out = self.merge(c, one, two)
            if meet is None or meet in stops or meet not in out:
                return out
            c, s = out.pop(meet)
            if out:
                rest = self.run(fn, meet, s, stops, inside)
                return self.merge(c, rest, out)
            at = meet

    def vtable_slot(self, insn, s, allow_upgrade=False):
        """The class vtable RVA and slot offset for an indirect call, upgrading to a unique subclass if the slot overruns the base vtable."""
        op = insn.operands[0]
        if op.type != x86.X86_OP_MEM or not op.mem.base or op.mem.index or op.mem.disp < 0 or op.mem.disp % 8 or insn.reg_name(op.mem.base) in ("rsp", "rip"):
            return None
        table = self.reg(s, insn.reg_name(op.mem.base))
        if table.op != "const" or table.a[0] - BASE not in self.a.names:
            return None
        va, disp = table.a[0], op.mem.disp
        sym = self.a.name_of(va)
        if not sym.endswith("::`vftable'"):
            return (va - BASE, disp)
        if _PLUS_OFF_RE.sub("", self.a.name_of(va + disp)) == sym:
            return (va - BASE, disp)
        kind = sym.removesuffix("::`vftable'")
        if self.table_of(kind) != va:
            # An overrun of an interface table cannot be resolved through
            # the primary table of a subclass.
            if allow_upgrade:
                raise NotPlain("calls beyond a secondary virtual table")
            return None
        # First check if `rcx` has a proven subclass fact (`Cast<T>` / `IsA`) whose vtable covers `disp`.
        rcx_s, rcx_held = self.solid(self.reg(s, "rcx"))
        self.told = {}
        proven = []
        for fact in (*rcx_held, *sorted(s.facts, key=lambda f: -f.n)):
            for one, is_a in sorted(self.tests(fact), key=lambda t: t[1]):
                if one is rcx_s and (tv := self.table_of(is_a)) is not None and _PLUS_OFF_RE.sub("", self.a.name_of(tv + disp)) == self.a.name_of(tv):
                    proven.append(is_a)
        if proven:
            best = max(proven, key=lambda k: len(self.p.above(k)))
            tv = self.table_of(best)
            if allow_upgrade:
                self.assumed.add(f"a `{best}` is taken to be of that class itself: one of a class made from it may do something else")
            return (tv - BASE, disp)
        some = [k for k in self.p.below(kind) if (tv := self.table_of(k)) is not None and _PLUS_OFF_RE.sub("", self.a.name_of(tv + disp)) == self.a.name_of(tv)]
        top = [k for k in some if all(k in self.p.above(other) for other in some)]
        if top:
            tv = self.table_of(top[0])
            if allow_upgrade:
                self.assumed.add(f"a `{top[0]}` is taken to be of that class itself: one of a class made from it may do something else")
            return (tv - BASE, disp)
        if allow_upgrade:
            raise NotPlain("calls what a table says")
        return None

    def slot(self, insn, s):
        """The class table a call goes through and the place in it."""
        return self.vtable_slot(insn, s, allow_upgrade=False)

    def target(self, insn, s, why):
        """Where a call goes. A virtual one goes to the version of the class the pointer names."""
        op = insn.operands[0]
        if op.type == x86.X86_OP_IMM:
            return op.imm
        if (vt := self.vtable_slot(insn, s, allow_upgrade=True)) is not None:
            table = self.reg(s, insn.reg_name(op.mem.base))
            if BASE + vt[0] != table.a[0]:
                v = self.fetch(const(BASE + vt[0] + vt[1], 64), 8, s)
                if v.op != "const" or not v.a[0]:
                    raise NotPlain(why)
                return v.a[0]
        v = self.value(op, insn, s, 64)
        if v.op == "gmalloc_fn":
            return ("gmalloc", v.a[0])
        if v.op == "ite":
            return ("ite", v)
        if v.op != "const" or not v.a[0]:
            raise NotPlain(why)
        return v.a[0]

    def merge(self, c, one, two):
        """Two ways as one: `one` where `c` holds."""
        if not one:
            return two
        if not two:
            return one
        if len(one) == 1 and len(two) == 1:
            (k1, v1), = one.items()
            (k2, v2), = two.items()
            if k1 == k2:
                return {k1: (ite(c, v1[0], v2[0]), self.join(c, v1[1], v2[1]))}
        out = {}
        for to, v1 in one.items():
            if (v2 := two.get(to)) is not None:
                out[to] = ite(c, v1[0], v2[0]), self.join(c, v1[1], v2[1])
            else:
                out[to] = both(c, v1[0]), v1[1]
        for to, v2 in two.items():
            if to not in one:
                out[to] = both(no(c), v2[0]), v2[1]
        return out

    def class_walk(self, fn, head, s):
        """`IsA` and `IsChildOf` written out where they are used: `do { if (at == class) .. } while (at = at->SuperStruct)`. A class's
        parents are the same in every run, so a table of them answers it. Nothing where the loop is any other."""
        first, after = fn.blocks[head]
        if [i.mnemonic for i in first] != ["cmp", "je"] or len(after) != 2 or after[1] not in fn.blocks:
            return None
        then, back = fn.blocks[after[1]]
        if [i.mnemonic for i in then] != ["mov", "test", "jne"] or len(back) != 2 or back[0] != head:
            return None
        (x, y), (to, up), (t, u) = first[0].operands, then[0].operands, then[1].operands
        if not all(o.type == x86.X86_OP_REG for o in (x, y, to, t, u)) or up.type != x86.X86_OP_MEM or t.reg != to.reg or u.reg != to.reg:
            return None
        at, above = (x, y) if x.reg == to.reg else (y, x)
        if at.reg != to.reg or up.mem.base != to.reg or up.mem.index or up.mem.disp != self.a.layouts.field("UStruct", "SuperStruct")[0]:
            return None
        walked, kind = first[0].reg_name(at.reg), self.reg(s, first[0].reg_name(above.reg))
        now = self.reg(s, walked)
        if kind.op != "class" or now.w != 64 or now.hole:
            return None
        found = const(kind.a[0] in self.events.parents(now.a[0]), 1) if now.op == "class" else node("isa", 1, now, kind.a[0])
        yes, over = s.copy(), s
        self.set_reg(yes, walked, node("unk", 64))
        self.set_reg(over, walked, const(0, 64))
        yes.facts, over.facts = s.facts | {found}, s.facts | {no(found)}
        ends = {after[0]: (found, yes), back[1]: (no(found), over)}
        return {k: v for k, v in ends.items() if not is_const(v[0], 0)}

    def loop(self, fn, head, s, inside):
        """A loop: round by round where each round's end is known beforehand, else over names for what changes."""
        stops = frozenset({head}) | fn.loops[head][1]
        first = s
        self.looping += 1
        try:
            return self.rounds(fn, head, s, inside, stops, first)
        finally:
            self.looping -= 1

    def rounds(self, fn, head, s, inside, stops, first):
        for _ in range(256):
            ends = self.round(fn, head, s.copy(), stops, inside)
            if head not in ends:
                # It does not come back: no loop from here on.
                return ends
            if len(ends) != 1:
                break
            (_, (_, s)), = ends.items()
        s = first
        loop = Loop(head)
        try:
            for _ in range(12):
                begin = self.named(loop, s)
                ends = self.round(fn, head, begin.copy(), stops, inside)
                if head not in ends:
                    raise NotPlain("a loop that stops coming back")
                if begin.heap != ends[head][1].heap:
                    raise NotPlain("carries heap changes around a loop")
                bad_isa = False
                if loop.isa:
                    back_s = ends[head][1]
                    self.told = {}
                    for v, place, lo, hi, cls in loop.isa:
                        bv = ext(self.held(back_s, place), lo, hi - lo)
                        if bv is v or is_const(bv, 0):
                            continue
                        sbv, held_b = self.solid(bv)
                        if sbv is v:
                            continue
                        ok = any(one is sbv and (is_a == cls or cls in self.p.above(is_a))
                                 for fact in (*held_b, *back_s.facts) for one, is_a in self.tests(fact))
                        if not ok:
                            loop.bad_isa.add((place, lo, hi, cls))
                            bad_isa = True
                if not self.changed(loop, s, begin, ends[head][1]) and not bad_isa:
                    break
            else:
                raise NotPlain("a loop that never settles")
        except NotPlain as err:
            if str(err) not in ("one of a fixed row", "carries heap changes around a loop") or self.steps > 15000:
                raise
            # Bounded early-exit unroll fallback for small fixed-trip loops over stack/heap buffers.
            u, exits, alive = first, {}, ONE
            for _ in range(8):
                ends = self.round(fn, head, u.copy(), stops, inside)
                if head not in ends:
                    for to, (e, st) in ends.items():
                        ec = both(alive, e)
                        exits[to] = (either(exits[to][0], ec), self.join(ec, st, exits[to][1])) if to in exits else (ec, st)
                    return exits
                bc, u = ends.pop(head)
                for to, (e, st) in ends.items():
                    ec = both(alive, e)
                    exits[to] = (either(exits[to][0], ec), self.join(ec, st, exits[to][1])) if to in exits else (ec, st)
                alive = both(alive, bc)
            raise err from None
        c, back = ends.pop(head)
        if not ends:
            raise NotPlain("a loop without an end")
        loop.ends = [e[0] for e in ends.values()]
        told, all_ends = back.calls, list(ends.values())
        for e, after in reversed(all_ends):
            told = both_calls(e, after.calls, told)
        loop.calls = told
        loop.next = {v: self.held(back, place) for v, place in loop.vars.items()}
        for v, n in loop.next.items():
            nv = n if v.a[1] == "round" else ext(n, v.a[2], v.w)
            loop.next[v] = given_facts(nv, back.facts) if nv.hole and back.facts else nv
        way, mark = node("var", 8, loop, "way", 0), (loop,)
        out = {}
        for k, (to, (e, after)) in enumerate(ends.items()):
            after = after.copy()
            after.calls = s.calls + (mark,)
            out[to] = (same(way, const(k + 1, 8)) if len(ends) > 1 else ONE), after
        return out

    def round(self, fn, head, s, stops, inside):
        """Once through a loop, from its head to its head or out."""
        insns = fn.blocks[head]
        # The head itself is where the round ends, so it is entered under a name of its own.
        fn.blocks["in", head] = insns
        fn.meet["in", head] = fn.meet[head]
        return self.run(fn, ("in", head), s, stops, (*inside, head))

    def held(self, s, place):
        where, key = place
        if where == "regs":
            return s.regs[key]
        if where == "mem":
            return s.mem.get(key) or self.initial(*key)
        if where == "round":
            return add(node("var", 64, key, "round", 0), const(1, 64))
        off, n = key
        return cat(*(s.stack.get(off + i) or unwritten(8, "stack", 8 * (off + i)) for i in range(n)))

    def named(self, loop, s):
        """The state at the head of a loop: what changes from round to round under a name."""
        out = s.copy()
        out.calls, out.flags = (), None
        loop.vars, loop.first, loop.isa = {}, {}, []
        self.told = {}
        entry_isa = {}
        for fact in s.facts:
            for one, is_a in self.tests(fact):
                entry_isa.setdefault(one, set()).add(is_a)
        for place, cuts in loop.places.items():
            was, parts = self.held(s, place), []
            cuts = sorted(cuts | seams(was))
            cuts = [c for c in cuts if not any(at == place and lo < c < hi for at, lo, hi in loop.steps)]
            for lo, hi in zip(cuts, cuts[1:]):
                now = ext(was, lo, hi - lo)
                if now.hole and s.facts:
                    now = given_facts(now, s.facts)
                if (place, lo, hi) not in loop.pieces and not any(p == place and a < hi and lo < b for p, a, b in loop.pieces) or now.hole:
                    parts.append(now)
                    continue
                step = loop.steps.get((place, lo, hi))
                if step is not None:
                    # A place that moves on by the same step each round is counted, not carried.
                    n = node("var", 64, loop, "round", 0)
                    loop.vars[n], loop.first[n] = ("round", loop), const(0, 64)
                    parts.append(add(now, mul(n, const(step, 64))))
                    continue
                v = node("var", hi - lo, loop, place, lo)
                loop.vars[v], loop.first[v] = place, now
                if hi - lo == 64:
                    snow = self.solid(now)[0]
                    for cls in sorted(entry_isa.get(snow, ())):
                        if (place, lo, hi, cls) not in loop.bad_isa:
                            out.facts = out.facts | {node("isa", 1, v, cls)}
                            loop.isa.append((v, place, lo, hi, cls))
                parts.append(v)
            self.hold(out, place, cat(*parts))
        return out

    def hold(self, s, place, v):
        where, key = place
        if where == "regs":
            s.regs[key] = v
        elif where == "mem":
            s.mem[key] = v
        else:
            for i in range(key[1]):
                s.stack[key[0] + i] = ext(v, 8 * i, 8)

    def changed(self, loop, s, begin, back):
        """Notes what the round left otherwise than it found it. False when nothing new is."""
        new = False
        places = [("regs", r) for r in back.regs if back.regs[r] is not begin.regs[r]]
        places += [("mem", k) for k in back.mem if self.held(back, ("mem", k)) is not self.held(begin, ("mem", k))]
        done = set()
        for off in sorted(back.stack):
            if off in done or back.stack[off] is begin.stack.get(off):
                continue
            n = next((n for at, n in ((off, self.widths.get(off, 1)),)), 1)
            places.append(("stack", (off, n)))
            done.update(range(off, off + n))
        for place in places:
            was, now = self.held(begin, place), self.held(back, place)
            whole = (place, 0, 64)
            if was.w == 64 and (whole in loop.steps or place not in loop.places):
                # What moves on by one step is counted whole, before the bits a step of 8 never touches are told from the others.
                step, begins = sub_const(now, was), self.held(s, place)
                if step and whole not in loop.steps and (
                    points(begins) or begins.op == "const"
                    or (abs(step) > 1 and (b_terms := linear(begins)) and b_terms[1] % step == 0 and all(k % step == 0 for k in b_terms[0].values()))
                ):
                    loop.steps[whole] = step
                    loop.pieces.add(whole)
                    loop.places[place] = {0, 64}
                    new = True
                    continue
                if step and step == loop.steps.get(whole):
                    continue
            cuts = sorted(seams(was) | seams(now) | loop.places.get(place, set()))
            # What moves on by one step is one number, however the program takes it apart.
            cuts = [c for c in cuts if not any(at == place and lo < c < hi for at, lo, hi in loop.steps)]
            for lo, hi in zip(cuts, cuts[1:]):
                a, b = ext(was, lo, hi - lo), ext(now, lo, hi - lo)
                if a is b or a.op == "unk":
                    continue
                if a.op == "var" and a.a[0] is loop:
                    continue
                key = (place, lo, hi)
                if key in loop.steps:
                    n = node("var", 64, loop, "round", 0)
                    if b is add(ext(self.held(s, place), lo, hi - lo), mul(add(n, const(1, 64)), const(loop.steps[key], 64))) \
                            or sub_const(b, a) == loop.steps[key]:
                        continue
                    del loop.steps[key]
                    new = True
                    continue
                if key in loop.pieces:
                    # The part has split since: it is carried in its parts.
                    continue
                first = ext(self.held(s, place), lo, hi - lo)
                step = sub_const(b, a)
                if hi - lo == 64 and step is not None and (points(first) or first.op == "const"):
                    loop.steps[key] = step
                loop.pieces.add(key)
                loop.places.setdefault(place, set()).update((lo, hi))
                new = True
        return new

    def join(self, c, a, b):
        s = State()
        b_regs = b.regs
        s.regs = {r: v if v is (bv := b_regs[r]) else ite(c, v, bv) for r, v in a.regs.items()}
        a_mem = a.mem
        b_mem = b.mem
        mem = {}
        if a_mem or b_mem:
            initial = self.initial
            for k, av in a_mem.items():
                bv = b_mem.get(k)
                if bv is None:
                    bv = initial(*k)
                mem[k] = av if av is bv else ite(c, av, bv)
            for k, bv in b_mem.items():
                if k not in a_mem:
                    av = initial(*k)
                    mem[k] = av if av is bv else ite(c, av, bv)
        s.mem = mem
        a_stack = a.stack
        b_stack = b.stack
        stack = {}
        if a_stack or b_stack:
            for k, av in a_stack.items():
                bv = b_stack.get(k)
                if bv is None:
                    bv = unwritten(8, "stack", 8 * k)
                stack[k] = av if av is bv else ite(c, av, bv)
            for k, bv in b_stack.items():
                if k not in a_stack:
                    av = unwritten(8, "stack", 8 * k)
                    stack[k] = av if av is bv else ite(c, av, bv)
        s.stack = stack
        a_freed, b_freed = a.freed, b.freed
        s.freed = a_freed | b_freed if a_freed or b_freed else a_freed
        a_heap, b_heap = a.heap, b.heap
        a_ch, b_ch = a.cond_heap, b.cond_heap
        s_ch = s.cond_heap
        if a_heap or b_heap:
            s_heap = s.heap
            for key, left in a_heap.items():
                right = b_heap.get(key)
                if right is not None:
                    s_heap[key] = {i: lv if lv is (rv := right[i]) else ite(c, lv, rv) for i, lv in left.items() if i in right}
                elif key not in b_freed:
                    s_heap[key] = left.copy()
                else:
                    s_ch[key] = (c, left.copy(), a.heap_copy.get(key), a.heap_name.get(key))
            for key, right in b_heap.items():
                if key not in a_heap:
                    if key not in a_freed:
                        s_heap[key] = right.copy()
                    else:
                        s_ch[key] = (no(c), right.copy(), b.heap_copy.get(key), b.heap_name.get(key))
        if a_ch or b_ch:
            for key, (ac, adata, ahc, ahn) in a_ch.items():
                if key in s.heap or key in s_ch:
                    continue
                if key in b_ch:
                    bc, bdata, bhc, bhn = b_ch[key]
                    merged = {i: lv if lv is (rv := bdata[i]) else ite(c, lv, rv) for i, lv in adata.items() if i in bdata}
                    mhc = ahc if ahc == bhc else ((ite(c, ahc[0], bhc[0]), ite(c, ahc[1], bhc[1])) if ahc and bhc else (ahc if ahc and not bdata else (bhc if bhc and not adata else None)))
                    mhn = ahn if ahn is bhn else (ite(c, ahn, bhn) if ahn is not None and bhn is not None else None)
                    s_ch[key] = (ite(c, ac, bc), merged, mhc, mhn)
                else:
                    s_ch[key] = (both(c, ac), adata.copy(), ahc, ahn)
            for key, (bc, bdata, bhc, bhn) in b_ch.items():
                if key not in s.heap and key not in s_ch:
                    s_ch[key] = (both(no(c), bc), bdata.copy(), bhc, bhn)
        a_hc, b_hc = a.heap_copy, b.heap_copy
        if a_hc or b_hc:
            s_hc = s.heap_copy
            for key, left in a_hc.items():
                right = b_hc.get(key)
                if right is not None:
                    s_hc[key] = left if left == right else (ite(c, left[0], right[0]), ite(c, left[1], right[1]))
                elif key not in b_freed:
                    s_hc[key] = left
            for key, right in b_hc.items():
                if key not in a_hc and key not in a_freed:
                    s_hc[key] = right
        a_hn, b_hn = a.heap_name, b.heap_name
        if a_hn or b_hn:
            s_hn = s.heap_name
            for key, left in a_hn.items():
                right = b_hn.get(key)
                if right is not None:
                    s_hn[key] = left if left is right else ite(c, left, right)
                elif key not in b_freed:
                    s_hn[key] = left
            for key, right in b_hn.items():
                if key not in a_hn and key not in a_freed:
                    s_hn[key] = right
        a_tls, b_tls = a.tls, b.tls
        if a_tls or b_tls:
            zero64 = const(0, 64)
            tls = {}
            for k, av in a_tls.items():
                bv = b_tls.get(k, zero64)
                tls[k] = av if av is bv else ite(c, av, bv)
            for k, bv in b_tls.items():
                if k not in a_tls:
                    tls[k] = zero64 if bv is zero64 else ite(c, zero64, bv)
            s.tls = tls
        s.flags = a.flags if a.flags == b.flags else ("one", (c, a.flags), b.flags) if a.flags and b.flags else None
        s.calls = both_calls(c, a.calls, b.calls)
        s.facts = a.facts & b.facts if a.facts and b.facts else frozenset()
        return s

    # -- memory

    def reached(self, base):
        """Whether it is a thing some pointer leads to, and not what was handed over itself."""
        return isinstance(base, tuple) or "." in base or base.endswith("*")

    def akin(self, one, two):
        """Whether two names may be of one thing: their kinds are of one line."""
        a, b = (self.kinds[x[0] if isinstance(x, tuple) else x] for x in (one, two))
        return a == b or a in self.line(b) or b in self.line(a)

    def initial(self, base, leaf):
        if isinstance(base, tuple):
            if leaf.kind == "bool" and leaf.width == 8:
                return cat(node("elem", 1, *base, leaf), const(0, 7))
            return node("elem", 1 if leaf.kind == "bool" else leaf.width, *base, leaf)
        if base == "result":
            return unwritten(leaf.width, "result", leaf.at)
        if leaf.paths == (".NetDriverName",) and "AActor" in self.p.receivers(self.kinds[base], 0):
            # Set by the class itself, and by nothing in the game to anything else: only a beacon speaks through another.
            self.assumed.add("an actor speaks through the game's own net driver")
            return const(self.a.layouts.enum("EName")["NAME_GameNetDriver"], 64)
        return self.leaf(base, leaf)

    def leaf(self, base, leaf):
        if leaf.kind == "bool" and leaf.width == 8:
            return cat(node("leaf", 1, base, leaf), const(0, 7))
        return node("leaf", leaf.width, base, leaf)

    def pieces(self, base, off, n):
        """The leaves those bytes lie in, with what lies between them."""
        lo, hi, at = 8 * off, 8 * (off + n), 8 * off
        if base == "program":
            leaves = self.globe(lo, hi)
            idx = 0
        else:
            kind = self.kinds[base]
            leaves = self.places.of(kind)
            idx = bisect.bisect_right(self.places.max_ends[kind], lo)
        count = len(leaves)
        while idx < count:
            leaf = leaves[idx]
            idx += 1
            lat = leaf.at
            if lat >= hi:
                break
            lw = leaf.width
            lend = lat + lw
            if lend <= lo or not lw:
                continue
            if leaf.kind == "clash":
                raise NotPlain(f"{self.kinds[base]}{leaf.paths[0]} is read as another type")
            if lat > at:
                yield None, at, lat
            yield leaf, at if at > lat else lat, hi if hi < lend else lend
            at = hi if hi < lend else lend
        if at < hi:
            yield None, at, hi

    def unwritten(self, s, base, leaf):
        """What was written through one name is not known through another that may be of the same thing."""
        for other, written in s.mem:
            if other != base and written.paths == leaf.paths and (self.reached(base) or self.reached(other)) and self.akin(base, other):
                raise NotPlain("may read what it has just written through another name")

    def line(self, kind):
        """A kind and those it is made from, one above the other."""
        if kind not in self.lines:
            try:
                self.lines[kind] = frozenset(self.events.parents(kind)) if self.a.layouts.known(kind) else frozenset((kind,))
            except Unanswered:
                self.lines[kind] = frozenset((kind,))
        return self.lines[kind]

    def addr_of(self, base):
        if isinstance(base, tuple):
            at, idx = base
            if at[0] == "*":
                return idx
            if idx.op != "pair" and at in self.lists:
                owner, data_leaf = self.lists[at]
                if not (isinstance(owner, tuple) and owner[1].op == "pair"):
                    size = self.places.size(self.kinds[at])
                    return add(self.initial(owner, data_leaf), mul(idx, const(size, 64)))
            return self.addrs.get(base)
        return self.addrs.get(base)

    def resolve_aliases(self, s, base, leaf, orig):
        """Fold statically-comparable aliasing writes into `orig` in write order, or raise if unresolvable."""
        aliases = []
        a1 = self.addr_of(base)
        for (other, written), wval in s.mem.items():
            if other != base and written.paths == leaf.paths and (self.reached(base) or self.reached(other)) and self.akin(base, other):
                init = self.initial(other, written)
                if wval.op == "ite" and same_as(wval, init):
                    continue
                if written != leaf:
                    raise NotPlain("may read what it has just written through another name")
                if isinstance(base, tuple) and isinstance(other, tuple) and base[0] == other[0] and base[1].op != "pair" and other[1].op != "pair":
                    eq = same(base[1], other[1])
                elif a1 is not None and (a2 := self.addr_of(other)) is not None:
                    eq = same(a1, a2)
                else:
                    raise NotPlain("may read what it has just written through another name")
                if not is_const(eq, 0):
                    if wval.op == "ite" and wval.a[1] is init:
                        aliases.append((both(eq, no(wval.a[0])), wval.a[2]))
                    elif wval.op == "ite" and wval.a[2] is init:
                        aliases.append((both(eq, wval.a[0]), wval.a[1]))
                    else:
                        aliases.append((eq, wval))
        if len(aliases) > 8:
            raise NotPlain("may read what it has just written through another name")
        out = orig
        for cond, val in aliases:
            out = ite(cond, val, out)
        return out

    def load(self, s, base, off, n):
        if base in self.allocations:
            data = self.temporary(s, base, off, n)
            v = cat(*(data.get(i) or unwritten(8, base, 8 * i) for i in range(off, off + n)))
            return given_facts(v, s.facts) if v.hole and s.facts else v
        if base == "stack":
            if getattr(self, "omitted", None) and any(k in self.omitted and k not in s.stack for k in range(off, off + n)):
                raise NotPlain("reads an omitted stack argument")
            v = cat(*(s.stack.get(off + i) or unwritten(8, "stack", 8 * (off + i)) for i in range(n)))
            return given_facts(v, s.facts) if v.hole and s.facts else v
        if isinstance(base, tuple):
            whole = base
            base, index = base
            out = []
            for leaf, lo, hi in self.pieces(base, off, n):
                if leaf is None:
                    out.append(self.table(base, lo) if hi - lo == 64 else node("unk", hi - lo))
                    continue
                now = s.mem.get((whole, leaf))
                if now is not None:
                    out.append(ext(now, lo - leaf.at, hi - lo))
                    continue
                if has_put(s.calls, base, index, leaf):
                    v = node("elem", 1 if leaf.kind == "bool" else leaf.width, base, index, leaf)
                    v = cat(v, const(0, 7)) if leaf.kind == "bool" and leaf.width == 8 else v
                    v = self.resolve_aliases(s, whole, leaf, v)
                    if (put := latest_put(s.calls, base, index, leaf, v)) is not None:
                        self.reads[base, leaf] = True
                        out.append(ext(put, lo - leaf.at, hi - lo))
                        continue
                    raise NotPlain("writes into a list")
                v = node("elem", 1 if leaf.kind == "bool" else leaf.width, base, index, leaf)
                v = cat(v, const(0, 7)) if leaf.kind == "bool" and leaf.width == 8 else v
                v = self.resolve_aliases(s, whole, leaf, v)
                self.reads[base, leaf] = True
                out.append(ext(v, lo - leaf.at, hi - lo))
            return cat(*out)
        out = []
        for leaf, lo, hi in self.pieces(base, off, n):
            if leaf is None:
                out.append(self.table(base, lo) if hi - lo == 64 and base != "result" else node("unk", hi - lo))
                continue
            now = s.mem.get((base, leaf))
            if now is None:
                now = self.initial(base, leaf)
                if base != "result":
                    now = self.resolve_aliases(s, base, leaf, now)
                    self.reads[base, leaf] = True
            out.append(ext(now, lo - leaf.at, hi - lo))
        return cat(*out)

    def table_of(self, kind):
        """Primary vtable virtual address for `kind`, or `None` if unavailable."""
        if kind not in self.tables:
            head = f"??_7{kind}@@6B"
            if not self.table_names:
                self.table_names = sorted((name, rva) for name, rva in self.a.by_mangled.items() if name.startswith("??_7"))
            k = bisect.bisect_left(self.table_names, (head,))
            own = self.tables[kind] = []
            while k < len(self.table_names) and self.table_names[k][0].startswith(head):
                name, rva = self.table_names[k]
                k += 1
                if not re.match("I[A-Z]|@$", name[len(head):]):
                    own.append(rva)
        own = self.tables[kind]
        try:
            return BASE + (own[0] if len(own) == 1 else self.a.table_of(kind))
        except (KeyError, Unanswered):
            return None

    def table(self, base, bit=0):
        """A secondary base has its own table and receives its own adjusted this pointer."""
        kind = self.kinds[base]
        if not bit:
            va = self.table_of(kind)
        else:
            if bit < 0 or bit % 8 or not self.a.layouts.known(kind):
                return node("unk", 64)
            bases = self.a.layouts.of(kind)[2]
            # Require both directions to be unique. One interface may occur
            # twice, and several ancestors may share one subobject.
            tables = {self.a.by_mangled[symbol] for off, name in bases if off * 8 == bit
                      and (symbol := f"??_7{kind}@@6B{name}@@@") in self.a.by_mangled
                      and all(at == off for at, other in bases if name == other)}
            if len(tables) != 1:
                return node("unk", 64)
            va = BASE + tables.pop()
        self.receiver_dependent |= base == "this"
        if isinstance(base, str) and re.fullmatch(r"arg\d+\*", base):
            self.virtual_args.add(int(base[3:-1]))
        self.assumed.add(f"a `{kind}` is taken to be of that class itself: one of a class made from it may do something else")
        return const(va, 64) if va is not None else node("unk", 64)

    def store(self, s, base, off, v):
        n = v.w // 8
        if base in self.allocations:
            data = self.temporary(s, base, off, n)
            for i in range(n):
                data[off + i] = ext(v, 8 * i, 8)
            return
        if isinstance(base, tuple):
            pair_ok = (base[1].op == "pair" and base[1].a[0].op != "pair" and base[1].a[1].op != "pair"
                       and base[0] in self.lists and ((h := self.lists[base[0]][0])[0] == "*" or h.count("[]") == 1))
            if not pair_ok and (base[1].op == "pair" or not (base[0][0] == "*" or base[0].count("[]") == 1)):
                raise NotPlain("writes into a list")
            if self.looping:
                start = 8 * off
                for leaf, lo, hi in self.pieces(base[0], off, n):
                    piece = ext(v, lo - start, hi - lo)
                    if leaf is None:
                        if piece.op == "unk" or piece.hole:
                            continue
                        if (lo, hi) == (0, 64) and piece.op == "const" and self.a.name_of(piece.a[0]).endswith("::`vftable'") \
                                and any("~" in self.p.names[r][0] or "deleting destructor" in self.p.names[r][0] for r in self.inside):
                            continue
                        raise NotPlain(f"writes {self.kinds[base[0]]}+{lo // 8:#x}, which no field names")
                    was = s.mem.get((base, leaf))
                    if was is None:
                        init = self.initial(base, leaf)
                        was = latest_put(s.calls, base[0], base[1], leaf, init) if has_put(s.calls, base[0], base[1], leaf) else init
                    if was is None:
                        if hi - lo < leaf.width:
                            raise NotPlain("writes into a list")
                        was = self.initial(base, leaf)
                    full = cat(ext(was, 0, lo - leaf.at), piece, ext(was, hi - leaf.at, leaf.at + leaf.width - hi)) \
                        if hi - lo < leaf.width else piece
                    s.calls += (("put", base[0], base[1], leaf, full),)
                return
        if base == "stack":
            self.widths[off] = max(n, self.widths.get(off, 0)) if self.widths.get(off, 0) <= 8 else n
            for i in range(n):
                s.stack[off + i] = ext(v, 8 * i, 8)
            return
        start = 8 * off
        for leaf, lo, hi in self.pieces(base[0] if isinstance(base, tuple) else base, off, n):
            piece = ext(v, lo - start, hi - lo)
            if leaf is None:
                if piece.op == "unk" or piece.hole or base == "result":
                    continue
                if (lo, hi) == (0, 64) and piece.op == "const" and self.a.name_of(piece.a[0]).endswith("::`vftable'") \
                        and any("~" in self.p.names[r][0] or "deleting destructor" in self.p.names[r][0] for r in self.inside):
                    continue
                raise NotPlain(f"writes {self.kinds[base[0] if isinstance(base, tuple) else base]}+{lo // 8:#x}, which no field names")
            init = self.initial(base, leaf)
            was = s.mem.get((base, leaf)) or init
            full = cat(ext(was, 0, lo - leaf.at), piece, ext(was, hi - leaf.at, leaf.at + leaf.width - hi)) \
                if hi - lo < leaf.width else piece
            if base != "result" and full is init:
                s.mem.pop((base, leaf), None)
            else:
                s.mem.pop((base, leaf), None)
                s.mem[base, leaf] = full

    def push(self, s, off, v):
        self.store(s, "stack", off, v)

    # -- what class an object is of

    def solid(self, p):
        """A pointer without the ways on which it is nothing, for nobody reads through nothing, and what held where it was picked."""
        held = []
        while p.op == "ite":
            # Returning the tested register when it is zero is the same null
            # edge as clearing a register. Only accept the exact comparison.
            condition, yes, other = p.a
            nothing = is_const(yes, 0) or (yes.op == "ite" and same(yes, const(0, yes.w)) is condition)
            if not nothing and not is_const(other, 0):
                break
            held.append(no(p.a[0]) if nothing else p.a[0])
            p = p.a[2 if nothing else 1]
        return p, held

    def tests(self, fact):
        """The tests of an object's class a condition says were passed: `(object, class)`."""
        if fact in self.told:
            return self.told[fact]
        out = self.told[fact] = set()
        if fact.op == "isa":
            # Asked of an object, or of the class read from one.
            out |= {fact.a} | {(o, fact.a[1]) for o in self.whose_class(fact.a[0], set())}
        elif fact.op == "both":
            out |= self.tests(fact.a[0]) | self.tests(fact.a[1])
        elif fact.op == "not" and fact.a[0].op == "either":
            out |= self.tests(no(fact.a[0].a[0])) | self.tests(no(fact.a[0].a[1]))
        elif fact.op == "eq":
            for a, b in (fact.a, fact.a[::-1]):
                if b.op == "class":
                    out |= {(o, b.a[0]) for o in self.whose_class(a, set())}
                elif b.op == "const" and a.op == "var" and a.a[1] == "way" and 0 < b.a[0] <= len(a.a[0].ends):
                    out |= self.tests(a.a[0].ends[b.a[0] - 1])
        elif fact.op == "ext" and fact.w == 1 and fact.a[0].op in ("leaf", "elem") and fact.a[0].a[-1].paths[0] == ".ClassCastFlags":
            if kind := self.p.class_of_bit.get(fact.a[1]):
                if held := self.pointers.get(self.base_of(fact.a[0])):
                    out |= {(o, kind) for o in self.whose_class(held, set())}
        return out

    @staticmethod
    def base_of(n):
        return n.a[0] if n.op == "leaf" else (n.a[0], n.a[1])

    def whose_class(self, n, seen):
        """The objects a class, or one above it, was read from."""
        n = self.solid(n)[0]
        if n in seen:
            return set()
        seen.add(n)
        if n.op in ("leaf", "elem"):
            holder = self.pointers.get(self.base_of(n))
            if n.a[-1].paths[0] == ".Class":
                return {holder} if holder else set()
            return self.whose_class(holder, seen) if holder and n.a[-1].paths[0].startswith(".Super") else set()
        if n.op == "var":
            return {o for x in (n.a[0].first.get(n), n.a[0].next.get(n)) if x is not None for o in self.whose_class(x, seen)}
        return set()

    def weak(self, p):
        """The class a weak pointer says of the object looked up for it."""
        seen, todo, kinds = set(), [p], set()
        while todo and len(seen) < 400:
            n = todo.pop()
            if n in seen:
                continue
            seen.add(n)
            if n.op in ("leaf", "elem") and n.a[-1].paths[0].endswith(("ObjectIndex", "ObjectSerialNumber")):
                # Where the weak pointer itself lies may hang on another one: that is another object's class.
                if n.a[-1].to:
                    kinds.add(n.a[-1].to)
                continue
            if n.op in ("leaf", "elem") and n.a[-1].paths[0] == ".InternalIndex":
                if k := self.kinds.get(n.a[0]):
                    kinds.add(k)
                continue
            if n.op == "var":
                # What a loop carries is of the class it was when the loop began, and of what each round leaves.
                todo.extend(x for x in (n.a[0].first.get(n), n.a[0].next.get(n)) if x is not None)
            todo.extend(x for x in (n.a[1:] if n.op == "ite" else n.a) if isinstance(x, Node))
        return kinds.pop() if len(kinds) == 1 else None

    def really(self, p, kind, held, s):
        """The class of what `p` points at: the one it is declared to be of, or one below it that the code has made sure of or
        takes it for."""
        if not self.is_object(kind) and kind != "UObjectBase":
            return kind
        if kind == "UObjectBase" and (own := self.weak(p)) and kind in self.p.above(own):
            kind = own
        self.told = {}
        for fact in (*held, *(sorted(s.facts, key=lambda f: -f.n) if s else ())):
            for one, is_a in sorted(self.tests(fact), key=lambda t: t[1]):
                if one is p and is_a != kind and kind in self.p.above(is_a):
                    kind = is_a
        if p.op == "var" and p.a[0].ends:
            nn = add_fact(frozenset(), no(same(p, const(0, p.w))))
            live_ends = [e for e in p.a[0].ends if not is_const(given_facts(e, nn), 0)]
            if live_ends:
                common = None
                for e in live_ends:
                    cs = {is_a for one, is_a in self.tests(e) if one is p}
                    common = cs if common is None else (common & cs)
                for is_a in sorted(common or ()):
                    if is_a != kind and kind in self.p.above(is_a):
                        kind = is_a
        return kind

    def deeper(self, base, off, n):
        """A place past the end of a thing's class: the code takes it, unasked, for the one class below that has something there."""
        key = base[0] if isinstance(base, tuple) else base
        kind = self.kinds.get(key)
        if key in ("stack", "program") or not kind or base not in self.pointers or not self.is_class(kind) or off < self.places.size(kind):
            return base, off
        some = [k for k in self.p.below(kind) if self.places.size(k) > off
                and any(x.at < 8 * (off + n) and 8 * off < x.at + x.width for x in self.places.of(k))]
        # What is read whole is a field of its own there, not the middle of another one.
        some = [k for k in some if any((x.at, x.width) == (8 * off, 8 * n) or x.kind == "bool" and x.at == 8 * off and n == 1 for x in self.places.of(k))] or some
        top = [k for k in some if all(k in self.p.above(other) for other in some)]
        return (self.is_of(base, top[0], self.pointers[base]), off) if top else (base, off)

    def is_of(self, base, kind, p):
        """Notes the class of a thing and gives its name. What is taken for one class here and for one below it there has the
        fields of the lower one; what is taken for two that have nothing to do with each other is seen as each of them."""
        key, index = base if isinstance(base, tuple) else (base, None)
        was = self.kinds.get(key)
        if was and was != kind and self.is_class(was):
            if kind in self.p.above(was):
                kind = was
            elif was not in self.p.above(kind):
                key += "~" + kind
                base = key if index is None else (key, index)
        self.kinds[key] = kind
        self.pointers[base] = p
        return base

    @staticmethod
    def const_cases(n, limit=16):
        """When `n` can only take at most `limit` constant values via `ite`, returns `[(cond, value)]`, else `None`."""
        def go(x):
            if x.op == "const":
                return [(ONE, x.a[0])]
            if x.op == "ite":
                a, b = go(x.a[1]), go(x.a[2])
                if a is None or b is None or len(a) + len(b) > limit:
                    return None
                return [(both(x.a[0], c), v) for c, v in a] + [(both(no(x.a[0]), c), v) for c, v in b]
            if x.op == "cat":
                res, at = [(ONE, 0)], 0
                for part in x.a:
                    a = go(part)
                    if a is None or len(res) * len(a) > limit:
                        return None
                    res = [(both(c1, c2), v1 | (v2 << at)) for c1, v1 in res for c2, v2 in a]
                    at += part.w
                return res
            if x.op == "ext":
                a = go(x.a[0])
                return None if a is None else [(c, (v >> x.a[1]) & ((1 << x.w) - 1)) for c, v in a]
            if x.op == "sext":
                a = go(x.a[0])
                if a is None:
                    return None
                sw = x.a[0].w
                mask = (1 << x.w) - 1
                return [(c, (v - (1 << sw) if v >> (sw - 1) else v) & mask) for c, v in a]
            if x.op in ("add", "sub", "mul"):
                a, b = go(x.a[0]), go(x.a[1])
                if a is None or b is None or len(a) * len(b) > limit:
                    return None
                mask = (1 << x.w) - 1
                fn = (lambda u, v: (u + v) & mask) if x.op == "add" else (lambda u, v: (u - v) & mask) if x.op == "sub" else (lambda u, v: (u * v) & mask)
                return [(both(ca, cb), fn(va, vb)) for ca, va in a for cb, vb in b]
            return None
        res = go(n)
        if not res:
            return None
        # Deduplicate identical offsets by combining their conditions.
        by_val = {}
        for c, v in res:
            by_val[v] = either(by_val[v], c) if v in by_val else c
        return [(c, v) for v, c in by_val.items()]

    def picks(self, p, n, s=None):
        """A place in a row of a known length that a number picks: `[(whether it is that one, its place)]`, else `None`."""
        some, off = linear(p)
        holders = [x for x, k in some.items() if k == 1 and (x.op == "ptr" or x.op in ("leaf", "elem") and x.a[-1].kind in ("obj", "data"))]
        if not holders and some and BASE <= off < image.TRAPS:
            # Indexing a fixed-length global array in `.data` (e.g. `GDefaultMaterials[Domain]`, `GPixelFormats[Fmt]`).
            rva = off - BASE
            name = _PLUS_OFF_RE.sub("", self.a.name_of(off))
            if name not in self.public_types:
                try:
                    self.globe(8 * rva, 8 * (rva + n))
                except NotPlain:
                    pass
            pub = self.public_types.get(name)
            start = kind = None
            if pub and pub[0] <= rva < pub[0] + self.places.size(pub[2]):
                start, _, kind = pub
            else:
                try:
                    start, _, kind = self.private_global(8 * rva, 8 * (rva + n), name)
                except NotPlain:
                    pass
            if kind and "[" in kind and (array := _ARRAY_DECL_RE.fullmatch(kind)):
                each, count = array[1].strip(), 1
                for k_str in _DIGITS_RE.findall(array[2]):
                    count *= int(k_str)
                try:
                    step = self.places.size(each)
                except NotPlain:
                    step = 0
                if 1 < count <= 64 and step >= n and not any(k % step for k in some.values()):
                    first, more = divmod(rva - start, step)
                    index = const(first, 64)
                    for x, k in sorted(some.items(), key=lambda t: t[0].n):
                        index = add(mul(x, const(k // step, 64)), index)
                    self.assumed.add("a number that picks one of a row of a known length picks one that is there")
                    return [(same(index, const(i, 64)), const(BASE + start + i * step + more, 64)) for i in range(count)]
            return None
        if len(holders) != 1 or len(some) < 2:
            return None
        if holders[0].op == "ptr" and (holders[0].a[0] == "stack" or holders[0].a[0] in self.allocations):
            bname = holders[0].a[0]
            delta = const(off, 64)
            for x, k in sorted(some.items(), key=lambda t: t[0].n):
                if x is not holders[0]:
                    delta = add(delta, x if k == 1 else mul(x, const(k, 64)))
            if cases := self.const_cases(delta, limit=16):
                alloc_sz = self.allocations.get(bname)
                signed = [(c, (v + (1 << 63)) % (1 << 64) - (1 << 63)) for c, v in cases]
                if bname == "stack" or not isinstance(alloc_sz, int) or all(0 <= v and v + n <= alloc_sz for _, v in signed):
                    return [(c, node("ptr", 64, bname, v)) for c, v in signed]
            if bname in self.allocations and isinstance(alloc_sz := self.allocations[bname], int):
                rest = {x: k for x, k in some.items() if x is not holders[0]}
                step = math.gcd(*rest.values()) if rest else 0
                if step >= n and alloc_sz >= step and 0 <= off < alloc_sz:
                    count = alloc_sz // step
                    if count <= 32:
                        first, more = divmod(off, step)
                        index = const(first, 64)
                        for x, k in sorted(rest.items(), key=lambda t: t[0].n):
                            index = add(mul(x, const(k // step, 64)), index)
                        self.assumed.add("a number that picks one of a row of a known length picks one that is there")
                        return [(same(index, const(i, 64)), node("ptr", 64, bname, i * step + more)) for i in range(count)]
            return None
        holder, = holders
        kind = None if holder.op == "ptr" else holder.a[-1].to
        size = 0
        if kind:
            try:
                size = self.places.size(kind)
            except NotPlain:
                return None
        elif holder.op != "ptr":
            return None
        inner, at = {}, add(holder, const(off, 64))
        for x, k in sorted(some.items(), key=lambda t: t[0].n):
            if x is holder:
                continue
            if size and k % size == 0:
                at = add(at, mul(x, const(k, 64)))
            else:
                inner[x] = k
        if not inner:
            return None
        base, off = self.reach(at, s)
        kind = self.kinds.get(base[0] if isinstance(base, tuple) else base)
        if not kind or base == "program":
            return None
        for start, step, count in self.places.rows(kind):
            if start <= off < start + step * count and n <= step and not any(k % step for k in inner.values()):
                break
        else:
            return None
        if count > 64:
            raise NotPlain("one of a long row")
        first, more = divmod(off - start, step)
        index = const(first, 64)
        for x, k in inner.items():
            index = add(mul(x, const(k // step, 64)), index)
        self.assumed.add("a number that picks one of a row of a known length picks one that is there")
        return [(same(index, const(i, 64)), add(at, const(start + i * step + more - off, 64))) for i in range(count)]

    def reach(self, p, s=None):
        """What a pointer points at: `(base, offset)`. A base is what was handed over, what a pointer in it points at, or one
        of a list."""
        p, held = self.solid(p)
        p = self.unwrap_array_ptr(p, s)
        if p.op == "add" and p.a[1].op == "const" and p.a[0].op == "ite":
            inner, held = self.solid(p.a[0])
            p = add(self.unwrap_array_ptr(inner, s), p.a[1])
        some, off = linear(p)
        if any(x.op in ("ite", "var") for x in some):
            unwrapped = {}
            for x, k in some.items():
                lx = self.unwrap_array_ptr(x, s)
                unwrapped[lx] = unwrapped.get(lx, 0) + k
            some = {x: k for x, k in unwrapped.items() if k}
        off = (off + (1 << 63)) % (1 << 64) - (1 << 63)
        holders = [x for x, k in some.items() if k == 1 and (x.op == "ptr" or x.op in ("leaf", "elem") and x.a[-1].kind in ("obj", "data"))]
        if len(holders) != 1 or holders[0].op == "elem" and holders[0].a[-1].kind == "obj" and len(some) == 1 and holders[0].a[0].startswith("*"):
            if not holders and BASE <= off < image.TRAPS:
                try:
                    bit = 8 * (off - BASE)
                    leaves = self.globe(bit, bit + 32)
                except NotPlain:
                    leaves = ()
                if any(l.at == bit and l.paths[0].endswith(".Hash.InlineData.0") for l in leaves):
                    return "program", off - BASE
            if len(some) == 1 and next(iter(some.values())) == 1:
                whole, p = p, next(iter(some))
                if kind := self.to_level(p, pointee(p, resolve=self.to_level, kinds_map=self.kinds, above=self.p.above, receivers=self.p.receivers)):
                    kind = self.really(p, kind, held, s)
                    return self.is_of(("*" + kind, p), kind, p), off
                if p.op == "ite" and p is not whole:
                    base, more = self.reach(p, s)
                    total = more + off
                    if isinstance(base, tuple) and base[0] in self.lists and base[1].op != "pair":
                        sz = self.places.size(self.kinds[base[0]])
                        if sz and (total < 0 or total >= sz):
                            return (base[0], add(base[1], const(total // sz, 64))), total % sz
                    return base, total
            raise NotPlain("through a pointer it works out")
        p, = holders
        rest = {x: k for x, k in some.items() if x is not p}
        if p.op == "ptr":
            if rest:
                leaf = next((x for x in self.places.of(self.kinds[p.a[0]]) if x.at == 8 * off), None) if p.a[0] in self.kinds and p.a[0] != "program" else None
                if leaf and leaf.paths[0].endswith(".Hash.InlineData.0"):
                    # A map keeps its one place in itself only while it has no more than one.
                    return p.a[0], off
                raise NotPlain("one of a fixed row")
            return p.a[0], off
        leaf = p.a[-1]
        leaf = leaf._replace(to=self.to_level(p, leaf.to))
        if not leaf.to or leaf.to == "void":
            if s:
                for fact in sorted(s.facts, key=lambda f: -f.n):
                    for one, is_a in sorted(self.tests(fact), key=lambda t: t[1]):
                        if one is p:
                            leaf = leaf._replace(to=is_a)
                            break
                    if leaf.to and leaf.to != "void":
                        break
            if not leaf.to or leaf.to == "void":
                raise NotPlain("through a pointer to anything")
        if p.op == "leaf":
            base = p.a[0]
            at = (base + leaf.paths[0].replace("#data", "[]")) if leaf.paths != ("",) else base + "*"
            index = None
        else:
            base, index, _ = p.a
            at = base + leaf.paths[0].replace("#data", "[]") + ("*" if leaf.kind == "obj" else "")
        if leaf.kind == "obj" and p.op == "leaf" and (rest or (off > 0 and (leaf.to in NUMBERS or leaf.paths[0].endswith(".Data")) and off >= self.places.size(leaf.to))):
            at = base + leaf.paths[0] + "[]"
        elif leaf.kind == "obj" and not rest and index is None:
            at = self.is_of(at, self.really(p, leaf.to, held, s), p)
            if at.count(".") - leaf.paths[0].count(".") > 8:
                raise NotPlain("an object of an object")
            self.addrs[at] = p
            return at, off
        elif leaf.kind == "obj" and (rest or (p.op == "elem" and off > 0 and (leaf.to in NUMBERS or leaf.paths[0].endswith(".Data")) and off >= self.places.size(leaf.to))):
            # A row that something in a list points at: each of its things is known by where it lies.
            place = p
            for x, k in sorted(rest.items(), key=lambda t: t[0].n):
                place = add(place, mul(x, const(k, 64)))
            self.kinds["*" + leaf.to] = leaf.to
            size = self.places.size(leaf.to)
            return ("*" + leaf.to, add(place, const(off // size * size, 64))), off % size
        if leaf.kind == "obj" and p.op == "elem":
            kind = self.really(p, leaf.to, held, s)
            if index.op == "pair" or at.count("[]") > 1:
                res = self.is_of(("*" + kind, p), kind, p)
            else:
                res = self.is_of((at, index), kind, p)
            self.addrs[res] = p
            return res, off
        self.kinds[at] = leaf.to
        self.lists[at] = base, leaf
        size = self.places.size(leaf.to)
        n = const(off // size, 64)
        for x, k in sorted(rest.items(), key=lambda t: t[0].n):
            if k % size == 0:
                n = add(mul(x, const(k // size, 64)), n)
                continue
            step = size // abs(k) if k and size % abs(k) == 0 else 0
            if (x.op == "var" and x.w == 64 and step > 1 and (step & (step - 1)) == 0
                    and (first := x.a[0].first.get(x)) is not None and first.op == "const" and first.a[0] % step == 0):
                nxt = x.a[0].next.get(x)
                if nxt is not None:
                    n_terms, n_off = linear(nxt)
                    if n_terms != {x: 1} or n_off % step != 0:
                        raise NotPlain("a step that is not one of the list's")
                q = zext(ext(x, step.bit_length() - 1, 64 - (step.bit_length() - 1)), 64)
                n = add(q if k > 0 else sub(const(0, 64), q), n)
                continue
            raise NotPlain("a step that is not one of the list's")
        # A list that a thing out of a list or a table holds: which thing, and which of its list.
        return (at, n if index is None else node("pair", 64, index, n)), off % size

    def to_level(self, p, kind):
        """What an actor lies in is a level: `AActor::GetLevel` takes it for one unasked."""
        actor = p.op in ("leaf", "elem") and p.a[-1].paths == (".Outer",) and "AActor" in self.p.receivers(self.kinds[p.a[0]], 0)
        # AActor::GetWorldSettings uses the first actor of the persistent
        # level. The question world installs its APrimalWorldSettings there.
        if (p.op == "elem" and kind == "AActor" and is_const(p.a[1], 0)
                and p.a[0].endswith(".PersistentLevel.Actors.Items.Data[]")):
            return "APrimalWorldSettings"
        # AGameMode::InitGameState installs its state in the world. Both
        # pointers on the question level refer to the same constructed actor.
        if (kind == "AGameState" and p.op == "leaf" and p.a[-1].paths == (".GameState",)
                and self.p.above(self.kinds[p.a[0]]) & {"UWorld", "AGameMode"}):
            return "AShooterGameState"
        if (p.op in ("leaf", "elem") and p.a[-1].paths == (".UserData",) and kind == "void"
                and (p.a[0] == "*SWidget" or self.kinds.get(p.a[0]) == "SWidget")):
            # ARK's SWidget::UserData stores UPrimalUI/UObject pointers.
            return "UObject"
        if p.op == "leaf" and p.a[0] == "program.GEngine" and p.a[-1].paths == (".GameSingleton",):
            # The one thing ARK keeps for the whole game: every function that asks for it takes it for this, unasked.
            return "UPrimalGlobals"
        return "ULevel" if actor else kind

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

    @staticmethod
    def where(s, fact):
        """The same moment, where a condition is known to hold."""
        out = copy.copy(s)
        out.facts = add_fact(s.facts, fact)
        if s.cond_heap:
            cond_heap = dict(s.cond_heap)
            heap = None
            freed = s.freed
            heap_copy = None
            heap_name = None
            for key, (live, data, hc, hn) in list(cond_heap.items()):
                rem = given_facts(live, out.facts)
                if is_const(rem, 0):
                    del cond_heap[key]
                elif is_const(rem, 1):
                    del cond_heap[key]
                    if heap is None:
                        heap = {k: v.copy() for k, v in s.heap.items()}
                    heap[key] = data.copy()
                    if hc is not None:
                        if heap_copy is None:
                            heap_copy = dict(s.heap_copy)
                        heap_copy[key] = hc
                    if hn is not None:
                        if heap_name is None:
                            heap_name = dict(s.heap_name)
                        heap_name[key] = hn
                    freed = freed - {key}
                elif rem is not live:
                    cond_heap[key] = (rem, data, hc, hn)
            out.cond_heap = cond_heap
            if heap is not None:
                out.heap = heap
                out.freed = freed
            if heap_copy is not None:
                out.heap_copy = heap_copy
            if heap_name is not None:
                out.heap_name = heap_name
        return out

    @staticmethod
    def split_ite(p):
        """Peels linear terms around an `ite` pointer, returning `(ite_node, offset)` or `(None, None)`."""
        if p.op == "ite":
            return p, const(0, 64)
        if p.op != "add":
            return None, None
        some, off = linear(p)
        found = next((x for x, k in some.items() if k == 1 and x.op == "ite"), None)
        if found is None:
            return None, None
        more = const(off, 64)
        for x, k in sorted(some.items(), key=lambda t: t[0].n):
            if x is not found:
                more = add(more, x if k == 1 else mul(x, const(k, 64)))
        return found, more

    def fetch(self, p, n, s):
        if p.op == "const":
            at = p.a[0]
            if self.setting and all(at + i in self.setting for i in range(n)):
                return cat(*(self.setting[at + i] for i in range(n)))
            if all(at + i in self.statics for i in range(n)):
                return cat(*(self.statics[at + i] for i in range(n)))
            if n == 4 and self.inside and at in self.guards(self.inside[-1]):
                rva = self.inside[-1]
                if rva not in self.name_guards:
                    self.name_guards[rva] = self.name_guard(rva)
                if self.setting is None and self.name_guards[rva]:
                    self.name_statics.update(self.name_guards[rva])
                    self.name_scopes.add(rva)
                    return self.load(s, "program", at - BASE, n)
                return node("guard", 32, at)
            # The engine installs these two readiness bytes before any question.
            # They have no PDB names and do not belong to the adjacent statics.
            if n == 1 and at - BASE in (engine_calls.NAMES_READY, engine_calls.PROFILES_READY):
                self.assumed.add("the name table and collision profiles are initialized")
                return const(self.a.read(at, 1)[0], 8)
            if not any(lo <= at and at + n <= hi for lo, hi in self.sections):
                raw_name = self.a.name_of(at)
                name = _OFFSET_SUFFIX_RE.sub("", raw_name) if "+0x" in raw_name else raw_name
                if at in self.own_class and n == 8:
                    return node("class", 64, self.own_class[at])
                if name == "__security_cookie":
                    return node("cookie", 64)
                if name == "GMalloc" and n == 8:
                    self.assumed.add("the allocator is initialized")
                    return node("gmalloc", 64)
                if name == "FCommandLine::CmdLine" and n <= 8:
                    self.assumed.add("the command line is empty")
                    return const(0, 8 * n)
                if raw_name == name == "FCommandLine::bIsInitialized" and n == 1:
                    self.assumed.add("the command line is empty")
                    return const(1, 8)
                if name in self.fixed or _FNAME_GLOBAL_RE.fullmatch(name) and _FNAME_SYM_RE.search(self.a.by_name[name][0][3]):
                    # Generated code makes one name for each event of a module, and nothing changes one after the start.
                    if (own := self.own_name(at, n)) is not None:
                        return own
                    return const(int.from_bytes(self.settled(at, n), "little"), 8 * n)
                if raw_name == name and n <= 8 and (name.endswith("`local static guard'") or _LOCAL_GUARD_RE.fullmatch(name)):
                    # A static of a function is taken as set up: it is from the second call on.
                    self.assumed.add("its statics are taken as set up, as they are from the second call on")
                    return const(-1, 8 * n)
                return self.load(s, "program", at - BASE, n)
            return const(int.from_bytes(self.a.read(at, n), "little"), 8 * n)
        # Read through one of two pointers: one of two values. Nobody reads through nothing.
        base_p, more = self.split_ite(p)
        if base_p is not None:
            # A return of the tested pointer on its own null branch is zero
            # even if that pointer was itself chosen on several paths.
            check, left, right = base_p.a
            if not left.hole and check is same(left, const(0, left.w)):
                return self.fetch(add(right, more), n, self.where(s, no(check)))
            null1 = dead_ptr(left, s.freed, s.cond_heap)
            null2 = dead_ptr(right, s.freed, s.cond_heap)
            if not null1 and not null2:
                resolved_c = given_facts(check, s.facts)
                if is_const(resolved_c, 1):
                    return self.fetch(add(left, more), n, s)
                if is_const(resolved_c, 0):
                    return self.fetch(add(right, more), n, s)
                s1, s2 = self.where(s, base_p.a[0]), self.where(s, no(base_p.a[0]))
                for f in s.facts:
                    if f.op == "isa" and f.a[0] is base_p:
                        s1.facts = add_fact(s1.facts, node("isa", 1, left, f.a[1]))
                        s2.facts = add_fact(s2.facts, node("isa", 1, right, f.a[1]))
                return ite(base_p.a[0], self.fetch(add(left, more), n, s1), self.fetch(add(right, more), n, s2))
            if null1 != null2:
                live, fact = (base_p.a[2], no(base_p.a[0])) if null1 else (base_p.a[1], base_p.a[0])
                s1 = self.where(s, fact)
                for f in s.facts:
                    if f.op == "isa" and f.a[0] is base_p:
                        s1.facts = add_fact(s1.facts, node("isa", 1, live, f.a[1]))
                return self.fetch(add(live, more), n, s1)
        some, off = linear(p)
        if len(some) == 1 and next(iter(some)).op == "function":
            return self.events.field(next(iter(some)), off, n)
        if len(some) == 1 and next(iter(some)).op in ("struct", "struct_ops", "child", "property_class"):
            return self.events.registered(next(iter(some)), off, n)
        if len(some) == 1 and next(iter(some)).op == "property":
            return self.events.property(next(iter(some)), off, n)
        if len(some) == 1 and next(iter(some)).op == "gmalloc" and off == 0 and n == 8:
            return node("gmalloc_vt", 64)
        if len(some) == 1 and next(iter(some)).op == "gmalloc_vt" and n == 8:
            return node("gmalloc_fn", 64, off)
        if row := self.picks(p, n, s):
            v = self.fetch(row[-1][1], n, s)
            for c, one in reversed(row[:-1]):
                v = ite(c, self.fetch(one, n, s), v)
            return v
        if len(some) == 1 and n in (1, 2, 4, 8):
            (idx, stride), = some.items()
            if stride > 0 and (sec := next(((lo, hi) for lo, hi in self.sections if lo <= off < hi), None)):
                lo, hi = sec
                bound = None
                if idx.op == "cat" and len(idx.a) == 2 and idx.a[0].w <= 8 and is_const(idx.a[1], 0):
                    bound = 1 << idx.a[0].w
                elif idx.op == "and" and idx.a[1].op == "const" and 0 < idx.a[1].a[0] < 256:
                    bound = idx.a[1].a[0] + 1
                elif stride == n and n in (1, 2) and self.a.name_of(off) == "`string'":
                    k = 0
                    while k < 256 and off + (k + 1) * n <= hi:
                        val = int.from_bytes(self.a.read(off + k * n, n), "little")
                        k += 1
                        if val == 0:
                            bound = k
                            break
                if bound is None and s.facts:
                    # Path-proven upper bound on the index (`idx < N`, `idx <= N`, or signed `0 <= idx < N`).
                    keys = {idx}
                    if idx.op == "cat" and len(idx.a) == 2 and is_const(idx.a[1], 0):
                        keys.add(idx.a[0])
                    elif idx.op == "sext":
                        keys.add(idx.a[0])
                    found = None
                    for f in s.facts:
                        k = None
                        if f.op == "ult" and f.a[0] in keys and f.a[1].op == "const":
                            k = f.a[1].a[0]
                        elif f.op == "not" and f.a[0].op == "ult" and f.a[0].a[1] in keys and f.a[0].a[0].op == "const":
                            k = f.a[0].a[0].a[0] + 1
                        elif f.op == "slt" and f.a[0] in keys and f.a[1].op == "const":
                            v = f.a[1].a[0]
                            if v < (1 << (f.a[0].w - 1)) and (
                                no(node("slt", 1, f.a[0], const(0, f.a[0].w))) in s.facts
                                or (idx.op == "cat" and f.a[0] is idx.a[0] and is_const(idx.a[1], 0))
                            ):
                                k = v
                        elif f.op == "not" and f.a[0].op == "slt" and f.a[0].a[1] in keys and f.a[0].a[0].op == "const":
                            v = f.a[0].a[0].a[0]
                            if v < (1 << (f.a[0].a[1].w - 1)) and (
                                no(node("slt", 1, f.a[0].a[1], const(0, f.a[0].a[1].w))) in s.facts
                                or (idx.op == "cat" and f.a[0].a[1] is idx.a[0] and is_const(idx.a[1], 0))
                            ):
                                k = v + 1
                        if k is not None and 0 < k <= 256:
                            found = k if found is None else min(found, k)
                    bound = found
                if bound == 1 and int.from_bytes(self.a.read(off, n), "little") == 0:
                    return const(0, 8 * n)
                if bound and off + (bound - 1) * stride + n <= hi:
                    return node("table", 8 * n, off, stride, bound, idx)
        if s.heap_copy:
            h_ptrs = [x for x, k in some.items() if k == 1 and x.op == "ptr" and x.a[0] in s.heap_copy and not s.heap.get(x.a[0])]
            if len(h_ptrs) == 1:
                hp = h_ptrs[0]
                src_ptr = s.heap_copy[hp.a[0]][0]
                redir = add(src_ptr, const(off, 64))
                for x, k in sorted(some.items(), key=lambda t: t[0].n):
                    if x is not hp:
                        redir = add(redir, x if k == 1 else mul(x, const(k, 64)))
                return self.fetch(redir, n, s)
        base, off = self.deeper(*self.reach(p, s), n)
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
        at = self.address(op.mem, insn, s)
        # Check the effective address before fetch splits choices. A single invalid
        # alternative must never discard the other possible addresses.
        if at.op == "const" and 0 <= at.a[0] < 4096:
            raise NullRead("reads the null page")
        return self.fetch(at, (w or 8 * op.size) // 8, s)

    def write_at(self, at, v, s, guard=ONE):
        """Stores `v` at `at` (conditionally under `guard`), splitting `ite` pointers."""
        n = v.w // 8
        base_p, more = self.split_ite(at)
        if base_p is not None:
            # A return of the tested pointer on its own null branch is zero
            # even if that pointer was itself chosen on several paths.
            check, left, right = base_p.a
            if left.op == "ite" and not left.hole and check is same(left, const(0, left.w)):
                self.write_at(add(right, more), v, self.where(s, no(check)), guard)
                return
            null1 = dead_ptr(left, s.freed, s.cond_heap)
            null2 = dead_ptr(right, s.freed, s.cond_heap)
            if not null1 and not null2:
                resolved_c = given_facts(check, s.facts)
                if is_const(resolved_c, 1):
                    self.write_at(add(left, more), v, s, guard)
                    return
                if is_const(resolved_c, 0):
                    self.write_at(add(right, more), v, s, guard)
                    return
                pt = pointee(base_p, resolve=self.to_level, kinds_map=self.kinds, above=self.p.above)
                written_same = pt and any(not isinstance(b, tuple) and self.kinds.get(b) == pt for b, _ in s.mem)
                if not pt or written_same:
                    s1, s2 = self.where(s, base_p.a[0]), self.where(s, no(base_p.a[0]))
                    for f in s.facts:
                        if f.op == "isa" and f.a[0] is base_p:
                            s1.facts = add_fact(s1.facts, node("isa", 1, left, f.a[1]))
                            s2.facts = add_fact(s2.facts, node("isa", 1, right, f.a[1]))
                    self.write_at(add(base_p.a[1], more), given_facts(v, s1.facts), s1, both(guard, base_p.a[0]))
                    self.write_at(add(base_p.a[2], more), given_facts(v, s2.facts), s2, both(guard, no(base_p.a[0])))
                    return
            if null1 != null2:
                live, fact = (base_p.a[2], no(base_p.a[0])) if null1 else (base_p.a[1], base_p.a[0])
                s1 = self.where(s, fact)
                for f in s.facts:
                    if f.op == "isa" and f.a[0] is base_p:
                        s1.facts = add_fact(s1.facts, node("isa", 1, live, f.a[1]))
                self.write_at(add(live, more), given_facts(v, s1.facts), s1, guard)
                return
        for c, one in self.picks(at, n, s) or [(ONE, at)]:
            cond = both(guard, c)
            self.store(s, *self.deeper(*self.reach(one, s), n), v if cond is ONE else ite(cond, v, self.fetch(one, n, s)))

    def put(self, op, insn, s, v):
        if op.type == x86.X86_OP_REG:
            self.set_reg(s, insn.reg_name(op.reg), v)
        else:
            at = self.address(op.mem, insn, s)
            if at.op == "const" and self.setting is not None:
                self.setting.update({at.a[0] + i: ext(v, 8 * i, 8) for i in range(v.w // 8)})
                return
            if at.op == "const" and self.name_storage(at.a[0], v.w // 8):
                return self.store(s, "program", at.a[0] - BASE, v)
            if at.op == "const" and len([1 for _, _, k, _ in self.a.by_name.get(re.sub(r"\+0x[0-9a-f]+$", "", self.a.name_of(at.a[0])), ()) if k == "data"]) == 1:
                return self.store(s, "program", at.a[0] - BASE, v)
            if at.op == "const":
                raw_at = at.a[0] - BASE
                try:
                    self.private_global(8 * raw_at, 8 * (raw_at + v.w // 8), "")
                    return self.store(s, "program", raw_at, v)
                except NotPlain:
                    pass
                raise NotPlain("writes the global " + re.sub(r"\+0x.*", "", self.a.name_of(at.a[0])))
            self.write_at(at, v, s)

    def condition(self, cc, s):
        if cc not in CONDITIONS:
            raise NotPlain("condition " + cc)
        cc, flags = CONDITIONS[cc], s.flags
        if cc[0] == "!":
            return no(self.condition(cc[1:], s))
        if flags is None:
            raise NotPlain("flags nobody set")
        kind, a, b = flags
        if kind == "one":
            c, one = a
            holder = type("S", (), {})
            holder.flags = one
            x = self.condition(cc, holder)
            holder.flags = b
            return ite(c, x, self.condition(cc, holder))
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
        c0 = name[0]
        if c0 == "m":
            if name == "mov" or name == "movabs":
                return self.put(ops[0], insn, s, self.value(ops[1], insn, s, 8 * ops[0].size))
            if name == "movzx":
                return self.put(ops[0], insn, s, zext(self.value(ops[1], insn, s), 8 * ops[0].size))
            if name == "movsx" or name == "movsxd":
                return self.put(ops[0], insn, s, sext(self.value(ops[1], insn, s), 8 * ops[0].size))
        elif c0 == "l" and name == "lea":
            return self.put(ops[0], insn, s, ext(self.address(ops[1].mem, insn, s), 0, 8 * ops[0].size))
        elif c0 == "r" or c0 == "l":
            if name.startswith(("rep movs", "rep stos")):
                return self.row_of_bytes(insn, s)
            # No other thread looks on, so what is done in one go is done like anything else.
            if name in ("lock inc", "lock dec", "lock add", "lock sub", "lock or", "lock and", "lock xor", "lock xchg"):
                name = name[5:]
            elif name == "lock cmpxchg":
                was, to = self.value(ops[0], insn, s), self.value(ops[1], insn, s)
                have = {8: "al", 16: "ax", 32: "eax", 64: "rax"}[was.w]
                mine = self.reg(s, have)
                c = same(mine, was)
                s.flags = ("sub", mine, was)
                self.set_reg(s, have, ite(c, mine, was))
                return self.put(ops[0], insn, s, ite(c, to, was))
            elif name == "lock xadd":
                a, b = self.value(ops[0], insn, s), self.value(ops[1], insn, s)
                v = add(a, b)
                s.flags = ("sum", v, None)
                self.put(ops[1], insn, s, a)
                return self.put(ops[0], insn, s, v)
            elif name in ("rep movsb", "rep movsd", "rep movsq", "rep stosb", "rep stosd", "rep stosq"):
                cnt = self.reg(s, "rcx")
                if cnt.op == "const" and cnt.a[0] <= 2048:
                    n = cnt.a[0]
                    unit = {"b": 1, "d": 4, "q": 8}[name[-1]]
                    total = n * unit
                    rdi = self.reg(s, "rdi")
                    if "movs" in name:
                        rsi = self.reg(s, "rsi")
                        off = 0
                        while off < total:
                            step = 8 if total - off >= 8 else (4 if total - off >= 4 else (2 if total - off >= 2 else 1))
                            v = self.fetch(add(rsi, const(off, 64)), step, s)
                            dst = add(rdi, const(off, 64))
                            self.store(s, *self.deeper(*self.reach(dst, s), step), v)
                            off += step
                        self.set_reg(s, "rsi", add(rsi, const(total, 64)))
                    else:
                        val = self.reg(s, {1: "al", 4: "eax", 8: "rax"}[unit])
                        for i in range(n):
                            dst = add(rdi, const(i * unit, 64))
                            self.store(s, *self.deeper(*self.reach(dst, s), unit), val)
                    self.set_reg(s, "rdi", add(rdi, const(total, 64)))
                    self.set_reg(s, "rcx", const(0, 64))
                    return
            if name.startswith(("rep", "lock")):
                raise NotPlain("repeats " + name)
        if insn.prefix[0] in (0xF0, 0xF2, 0xF3) and name.startswith(("movsb", "movsd ", "movsq", "stos", "cmps", "scas")):
            raise NotPlain("repeats " + name)
        if name in ("nop", "prefetcht0", "prefetchnta"):
            return
        if name == "push":
            sp = s.regs["rsp"]
            s.regs["rsp"] = sp = add(sp, const(-8, 64))
            return self.push(s, sp.a[1], self.saved(self.value(ops[0], insn, s), ops[0]))
        if name == "pop":
            sp = s.regs["rsp"]
            v = self.load(s, "stack", sp.a[1], 8)
            s.regs["rsp"] = add(sp, const(8, 64))
            return self.put(ops[0], insn, s, v)
        if name == "and" or name == "or" or name == "xor":
            op0 = ops[0]
            op1 = ops[1]
            v = const(0, 8 * op0.size) if name == "xor" and op1.type == x86.X86_OP_REG and op0.reg == op1.reg \
                else bitwise(name, self.value(op0, insn, s), self.value(op1, insn, s, 8 * op0.size))
            s.flags = ("logic", v, None)
            return self.put(op0, insn, s, v)
        if name == "add" or name == "sub" or name == "cmp":
            op0 = ops[0]
            a = self.value(op0, insn, s)
            b = self.value(ops[1], insn, s, 8 * op0.size)
            v = add(a, b) if name == "add" else sub(a, b)
            s.flags = ("sum", v, None) if name == "add" else ("sub", a, b)
            return None if name == "cmp" else self.put(op0, insn, s, v)
        if name == "inc" or name == "dec":
            op0 = ops[0]
            v = add(self.value(op0, insn, s), const(1 if name == "inc" else -1, 8 * op0.size))
            s.flags = ("sum", v, None)
            return self.put(op0, insn, s, v)
        if name == "test":
            op0 = ops[0]
            s.flags = ("logic", bitwise("and", self.value(op0, insn, s), self.value(ops[1], insn, s, 8 * op0.size)), None)
            return
        get = lambda i, w=None: self.value(ops[i], insn, s, w)
        put = lambda v: self.put(ops[0], insn, s, v)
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
        if name in ("rol", "ror"):
            a = get(0)
            by = get(1, 8) if len(ops) > 1 else const(1, 8)
            s.flags = None
            if by.op == "const":
                k = (by.a[0] if name == "ror" else -by.a[0]) % a.w
                return put(cat(ext(a, k, a.w - k), ext(a, 0, k)) if k else a)
            if a.w < 32:
                raise NotPlain("rotates a narrow number by a variable")
            k = zext(ext(by, 0, 6 if a.w == 64 else 5), a.w)
            inv = sub(const(a.w, a.w), k)
            rot = bitwise("or", node("shr", a.w, a, k), node("shl", a.w, a, inv)) if name == "ror" \
                else bitwise("or", node("shl", a.w, a, k), node("shr", a.w, a, inv))
            return put(ite(same(k, const(0, a.w)), a, rot))
        if name in ("mul", "imul") and len(ops) == 1:
            b = get(0)
            if b.w == 32:
                wide = zext if name == "mul" else sext
                v = mul(wide(self.reg(s, "eax"), 64), wide(b, 64))
                s.flags = None
                self.set_reg(s, "eax", ext(v, 0, 32))
                return self.set_reg(s, "edx", ext(v, 32, 32))
            if b.w == 64:
                a = self.reg(s, "rax")
                s.flags = None
                if a.op == b.op == "const":
                    x, y = a.a[0], b.a[0]
                    if name == "imul":
                        x = x - (1 << 64) if x >> 63 else x
                        y = y - (1 << 64) if y >> 63 else y
                    prod = x * y
                    self.set_reg(s, "rax", const(prod, 64))
                    return self.set_reg(s, "rdx", const(prod >> 64, 64))
                self.set_reg(s, "rax", mul(a, b))
                return self.set_reg(s, "rdx", node("umulh" if name == "mul" else "smulh", 64, a, b))
            raise NotPlain("a wide multiplication")
        if name == "imul":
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
        if name in ("bsr", "bsf"):
            src = get(1)
            s.flags = ("logic", src, None)
            if src.op == "const":
                v = const((src.a[0].bit_length() - 1) if name == "bsr" else (src.a[0] & -src.a[0]).bit_length() - 1, src.w) if src.a[0] else node("unk", src.w)
            else:
                v = node(name, src.w, src)
            return put(v)
        if name == "xchg":
            a, b = get(0), get(1)
            if ops[0].type == x86.X86_OP_REG and ops[1].type == x86.X86_OP_MEM:
                self.put(ops[1], insn, s, a)
                return put(b)
            put(b)
            return self.put(ops[1], insn, s, a)
        return self.vector(insn, s, ops, name, get, put)

    def row_of_bytes(self, insn, s):
        """`rep movsb` and `rep stosb`: so many bytes copied, or filled with one value."""
        each = insn.operands[0].size
        count, to = self.reg(s, "rcx"), self.reg(s, "rdi")
        if count.op != "const" or count.a[0] * each > 1024:
            byte_cnt = count if each == 1 else mul(count, const(each, 64))
            if "movs" in insn.mnemonic:
                src = self.reg(s, "rsi")
                if self.copy_into_heap(s, to, src, byte_cnt):
                    s.regs["rcx"], s.regs["rdi"], s.regs["rsi"] = const(0, 64), add(to, byte_cnt), add(src, byte_cnt)
                    return
                if (op := self.array_copy_op(s, to, src, byte_cnt)) is not None:
                    s.calls += (op,)
                    s.regs["rcx"], s.regs["rdi"], s.regs["rsi"] = const(0, 64), add(to, byte_cnt), add(src, byte_cnt)
                    return
            else:
                fill = self.reg(s, {1: "al", 2: "ax", 4: "eax", 8: "rax"}[each])
                if (op := self.array_zero_op(s, to, fill, byte_cnt)) is not None:
                    s.calls += (op,)
                    s.regs["rcx"], s.regs["rdi"] = const(0, 64), add(to, byte_cnt)
                    return
            raise NotPlain(f"{insn.mnemonic} of a size it works out")
        n = count.a[0] * each
        copies = "movs" in insn.mnemonic
        src = self.reg(s, "rsi")
        fill = None if copies else self.reg(s, {1: "al", 2: "ax", 4: "eax", 8: "rax"}[each])
        # All is read before any is written: the copies of a compiled program do not lie over what they copy.
        steps = [(at, min(8, n - at)) for at in range(0, n, 8)]
        read = [ext(cat(*[fill] * (8 // each)), 0, 8 * k) if fill is not None else self.fetch(add(src, const(at, 64)), k, s) for at, k in steps]
        for (at, k), v in zip(steps, read):
            self.store(s, *self.reach(add(to, const(at, 64)), s), v)
        s.regs["rcx"], s.regs["rdi"] = const(0, 64), add(to, const(n, 64))
        if copies:
            s.regs["rsi"] = add(src, const(n, 64))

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
        if (va := _VECT_ARITH.get(name)) is not None:
            op, packed, w = va
            a, count = get(0), (128 // w) if packed else 1
            b = get(1) if packed else get(1, w)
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
        if name in ("rsqrtss", "rcpss"):
            # ARK's processor gives twelve bits of it, and ARK works out the rest; the machine the answers come from gives all.
            v = get(1, 32)
            v = f("fsqrt", v) if name == "rsqrtss" else v
            return put(cat(f("fdiv", const(0x3F800000, 32), v), ext(get(0), 32, 96)))
        if name in ("rsqrtps", "rcpps"):
            v = get(1)
            return put(cat(*(f("fdiv", const(0x3F800000, 32), f("fsqrt", lane(v, i)) if name == "rsqrtps" else lane(v, i)) for i in range(4))))
        if name in ("psrldq", "pslldq"):
            a, k = get(0), ops[1].imm
            if k >= 16:
                return put(const(0, 128))
            if k == 0:
                return
            return put(zext(ext(a, 8 * k, 128 - 8 * k), 128) if name == "psrldq" else cat(const(0, 8 * k), ext(a, 0, 128 - 8 * k)))
        if name in ("comiss", "ucomiss", "comisd", "ucomisd"):
            w = 32 if name.endswith("ss") else 64
            s.flags = ("float", get(0, w), get(1, w))
            return
        if name in ("cvtsi2ss", "cvtsi2sd"):
            w, v = 32 if name.endswith("ss") else 64, get(1)
            return put(cat(node("unk", w) if v.op == "unk" else node("from_int", w, v), ext(get(0), w, 128 - w)))
        if name == "cvtss2si":
            v, w = get(1, 32), 8 * ops[0].size
            return put(node("unk", w) if v.op == "unk" else node("to_int", w, f("fround", v)))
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
        if name in ("unpckhpd", "punpckhqdq"):
            return put(cat(lane(get(0), 1, 64), lane(get(1), 1, 64)))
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
        if (vc := _VECT_CMP.get(name)) is not None:
            kind, packed, turn = vc
            a, b = get(0), get(1) if packed else get(1, 32)
            count, out = (4 if packed else 1), []
            for i in range(count):
                x, y = lane(a, i), lane(b, i)
                c = either(nan(x), nan(y)) if kind == "unord" else fcmp("f" + kind, x, y)
                out.append(sext(no(c) if turn else c, 32))
            return put(cat(*out, ext(a, count * 32, 128 - count * 32)))
        if name == "movmskps":
            a = get(1)
            return put(zext(cat(*(ext(a, 32 * i + 31, 1) for i in range(4))), 8 * ops[0].size))
        if name == "movmskpd":
            a = get(1)
            return put(zext(cat(*(ext(a, 64 * i + 63, 1) for i in range(2))), 8 * ops[0].size))
        raise NotPlain("instruction " + name)

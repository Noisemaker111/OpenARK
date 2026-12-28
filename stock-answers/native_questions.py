"""Ask whole lists of C++ functions. No function-specific questions. See docs/client-answers.md."""
import argparse
from collections import Counter
from pathlib import Path
import re
import struct
import time

import unicorn as U
import ark_image as image
from ark_image import BASE, HEAP, HEAP_SIZE, XMM, Unanswered
from engine_calls import construct
import engine_calls
from native_program import Program
from script_questions import WHOLE, quoted

ROOT = Path(__file__).resolve().parents[1]
SIZES = {k: struct.calcsize("<" + v) for k, v in WHOLE.items()} | {
    "long": 4, "unsigned long": 4, "float": 4, "double": 8, "bool": 1, "wchar_t": 2}
FAULTS = (KeyError, Unanswered, U.UcError, struct.error, ValueError)


def width(t):
    if t.endswith(("*", "&")):
        return 8
    if t.startswith("enum "):
        return 4
    return SIZES.get(t)


def words(text):
    """Two bytes per cell, exact in the existing numeric answer sheets and in Blood's f32."""
    data = text.encode()
    return [len(data)] + [int.from_bytes(data[i:i+2], "little") for i in range(0, len(data), 2)]


def scalar(t, v):
    if t == "bool":
        return "T" if v else "F"
    if t in ("float", "double"):
        return ("f" if t == "float" else "d") + v.to_bytes(width(t), "big").hex()
    if not t.startswith("unsigned") and v >= 1 << (8*width(t)-1):
        v -= 1 << (8*width(t))
    return str(v)


def values(a, t, ints, floats):
    if t == "bool":
        return [0, 1]
    if t.startswith("enum "):
        return list(dict.fromkeys(a.layouts.enum(t[5:]).values())) or [0]
    if t in ("float", "double"):
        points = {0, image.bits(1), image.bits(-1)} | floats
        choices = [x + d for x in sorted(points) for d in (0, -1, 1) if 0 <= x+d <= 0xffffffff and (x+d) & 0x7f800000 != 0x7f800000]
        return choices if t == "float" else [int.from_bytes(struct.pack("<d", struct.unpack("<f", x.to_bytes(4, "little"))[0]), "little") for x in choices]
    mask = (1 << (width(t)*8)) - 1
    return list(dict.fromkeys((n+d) & mask for n in sorted(ints, key=lambda x: (abs(x), x)) for d in (0, 1, -1)))


class Ask:
    def __init__(self, p):
        self.p, self.a = p, p.a
        self.active = False
        self.defaults = {}
        self.a.uc.hook_add(U.UC_HOOK_BLOCK, self.block)
        self.a.uc.hook_add(U.UC_HOOK_MEM_READ, self.read, begin=HEAP, end=HEAP+HEAP_SIZE-1)
        self.a.uc.ctl_flush_tb()

    def block(self, uc, address, length, _):
        self.budget -= 1
        if self.budget < 0:
            self.a._stop(Unanswered("block budget at " + self.a.name_of(address)))
        if self.active:
            if not self.start <= address < self.end:
                self.a._stop(Unanswered("calls " + self.a.name_of(address)))
                return
            self.path.add((self.last, address))
            self.last = address + length

    def read(self, uc, access, address, size, value, _):
        if self.active:
            self.reads.add((address, size))

    def instance(self, t):
        """Native UObjects start as the engine constructs them. Keep them between runs, undo each question's writes."""
        a = self.a
        if t in self.defaults:
            obj = self.defaults[t]
            if isinstance(obj, str):
                raise Unanswered(obj)
            return obj
        size = a.layouts.size(t)
        if t in a.class_flags or t in a.class_pointers:
            try:
                obj = construct(a, t)
            except FAULTS as e:
                self.defaults[t] = f"constructor {t}: {e}"
                raise Unanswered(self.defaults[t]) from e
        else:
            obj = a.alloc(size, t)
            ctor = f"??0{t}@@QEAA@XZ"
            if ctor in a.by_mangled:
                a.call(ctor, obj)
            elif f"??_7{t}@@6B@" in a.by_mangled:
                a.write(obj, struct.pack("<Q", BASE + a.table_of(t)))
        self.defaults[t] = obj
        return obj

    def fields(self, kind, addr, size):
        """PDB members touched, including bitfields sharing the same byte."""
        for name, (at, n, bit, count, decl) in self.a.layouts.of(kind)[1].items():
            if at < addr+size and addr < at+n:
                t = decl.split(name + " : ")[0] if count else decl.removesuffix(name).strip()
                t = t.removeprefix("const ").strip()
                if count:
                    t = "bool" if count == 1 else "unsigned int"
                yield name, at, n, bit, count, t

    def describe(self, t, v):
        if not t.endswith(("*", "&")):
            return scalar(t, v)
        if not v:
            return "@;"
        if v == self.obj:
            return "@this;"
        if v in self.a.class_names:
            return "@class " + quoted(self.a.class_names[v]) + ";"
        if BASE <= v < image.TRAPS:
            return "@symbol " + quoted(self.a.name_of(v)) + ";"
        raise Unanswered(f"pointer outside arguments ({t})")

    def run(self, args):
        a = self.a
        self.budget = 4096
        self.path, self.reads, self.last = set(), set(), 0
        mark = a.mark()
        a.journal, a.began = {}, a.top
        self.active = True
        try:
            given = [struct.unpack("<f", struct.pack("<I", v))[0] if t == "float" else v for t, v in zip(self.sig.params, args)]
            raw = a._call(self.start, ([self.obj] if self.sig.member else []) + given, "int")
            result = self.sig.result
            if result in ("float", "double"):
                raw = a.uc.reg_read(XMM[0])
            answer = "-" if result == "void" else self.describe(result, raw & ((1 << (8*width(result)))-1))
            written = set(a.journal)
            changes = {at: a.read(at, size) for at, size in written}
        finally:
            self.active = False
            a._start_over(mark, [], [])
            a.began = 0
        before = [self.binding, *(self.describe(t, v) for t, v in zip(self.sig.params, args))]
        after = [answer]
        touched = set()
        for at, size in self.reads | written:
            if not self.obj or not self.obj <= at < self.obj + a.layouts.size(self.kind):
                raise Unanswered("indirect field " + a.label(at))
            fields = list(self.fields(self.kind, at-self.obj, size))
            if not fields:
                raise Unanswered(f"no field at {self.kind}+{at-self.obj:#x}")
            touched.update(fields)
        self.vary = []
        for name, at, n, bit, count, t in sorted(touched):
            if not width(t) or (not count and width(t) != n):
                raise Unanswered("field type " + t)
            place = self.obj + at
            was = bytearray(a.read(place, n))
            now = was.copy()
            for address, data in changes.items():
                lo, hi = max(place, address), min(place+n, address+len(data))
                if lo < hi:
                    now[lo-place:hi-place] = data[lo-address:hi-address]
            def show(data):
                value = int.from_bytes(data, "little")
                return self.describe(t, (value >> bit) & ((1 << count)-1) if count else value)
            before.append(f".{name}={show(was)}")
            if show(was) != show(now):
                after.append(f".{name}={show(now)}")
            if not t.endswith(("*", "&")) and not name.startswith(("Num", "MaxElements", "ObjectFlags", "InternalIndex")):
                self.vary.append((name, t))
        return "|".join(before), "|".join(after), self.path

    def ask(self, name):
        a = self.a
        self.budget = 30000
        r, size, sig = self.p.body(name)
        self.sig, self.kind = sig, name.rsplit("::", 1)[0]
        self.start, self.end = BASE+r, BASE+r+size
        if r not in self.p.leaves:
            raise Unanswered("calls other functions")
        if sig.result != "void" and not width(sig.result):
            raise Unanswered("return type " + sig.result)
        for t in sig.params:
            if not width(t) or t.endswith("&") or t == "double":
                raise Unanswered("argument type " + t)
        native = name.replace("::", "::exec") in a.by_name
        self.binding = ("exec" if sig.member else "exec-static") if native else ("member" if sig.member else "static")
        self.obj = self.instance(self.kind) if sig.member else 0
        edges, ints, floats = self.p.explore(r, size)
        choices = [[0] if t.endswith("*") else values(a, t, ints, floats) for t in sig.params]
        args = [opts[0] for opts in choices]
        first, answer, path = self.run(args)
        rows = {first: answer}
        reached = edges & path
        def trial(given):
            try:
                inputs, out, hit = self.run(given)
            except FAULTS:
                return
            if (edges & hit) - reached or out not in rows.values() or len(rows) < 2:
                rows[inputs] = out
                reached.update(edges & hit)
        for i, opts in enumerate(choices):
            for v in opts[1:16]:
                trial(args[:i]+[v]+args[i+1:])
        for name, t in self.vary[:12]:
            at, n, *_ = a.layouts.field(self.kind, name)
            original = a.read(self.obj+at, n)
            try:
                for v in values(a, t, ints, floats)[:16]:
                    if t in ("float", "double"):
                        a.write(self.obj+at, v.to_bytes(n, "little"))
                    else:
                        a.set(self.obj, self.kind, name, v)
                    trial(args)
            finally:
                a.write(self.obj+at, original)
        return rows, edges, reached


def entries(side):
    names = set()
    for line in (ROOT / f"ark-{side}-list/stock.tsv").read_text().splitlines():
        if line.startswith("#"):
            continue
        family, name, why, *_ = line.split("\t")
        if why or name.startswith("/") or family in ("clouds", "shader", "value it takes in", "call it answers", "call it sends"):
            continue
        if side == "client" or "::" in name:
            names.add(name)
    return names


def sheet(out, name, rows, edges, reached):
    data = [(words(given), words(answer)) for given, answer in rows.items()]
    length = max(len(result) for _, result in data)
    cols = " ".join(f"effect#{i+1}" for i in range(length))
    print(f"# {name}\tframe...\t{cols}", file=out)
    print(f"% {name}\t{1+len(reached)}\t{1+len(edges)}", file=out)
    for i, (args, result) in enumerate(data):
        result.extend([0]*(length-len(result)))
        print(name, i, " ".join(map(str, args)), " ".join(map(str, result)), sep="\t", file=out)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("side", choices=["client", "server"])
    parser.add_argument("output", type=Path)
    parser.add_argument("--limit", type=int)
    parser.add_argument("--filter", default="")
    args = parser.parse_args()
    start = time.monotonic()
    if args.side == "client":
        image.PROGRAM = image.PROGRAM.with_name("ShooterGame.exe")
        engine_calls.NAMES_READY = 0x4BF2DB9
    p = Program(image.Ark())
    ask = Ask(p)
    names = entries(args.side)
    folder = ROOT / ("client-answers" if args.side == "client" else "stock-answers") / "answers"
    known = {l.split("\t")[0][2:] for f in folder.glob("*.tsv") if f.resolve() != args.output.resolve() for l in f.open() if l.startswith("# ")}
    wanted = sorted((n for n in names-known if args.filter in n), key=p.order)
    reasons, count, complete = Counter(), 0, 0
    with args.output.open("w") as out:
        for name in wanted[:args.limit]:
            try:
                rows, edges, reached = ask.ask(name)
            except FAULTS as e:
                why = str(e).split(" < ")[0].replace("\n", " ")
                print(f"%! {name}\t{why}", file=out)
                key = re.split(r" by | at |: | \(", why)[0]
                reasons[re.sub("0x[0-9a-f]+", "address", key)] += 1
                continue
            sheet(out, name, rows, edges, reached)
            if edges - reached:
                missing = " ".join(f"{a-ask.start:x}>{b-ask.start:x}" for a,b in sorted(edges-reached))
                print(f"%? {name}\t{missing}", file=out)
            count += 1
            complete += reached == edges
    took = time.monotonic()-start
    print(f"{count} of {len(names)} names, {complete} covered every conditional edge, {len(known & names)} already asked. {took:.2f}s, {count*60/took:.0f} functions/minute")
    for cause, n in reasons.most_common(15):
        print(n, cause)


if __name__ == "__main__":
    main()

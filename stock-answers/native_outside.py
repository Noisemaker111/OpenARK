"""One reply table per emulated environment, independent of the ARK function under test.

Keys are imported symbol and observed arguments. Each question replays each key's replies from the start.
Never use a reply for a different key or repeat the last sample of a clock or random stream.
"""
from collections import Counter
import json
import os
import struct
from pathlib import Path

from ark_image import BASE, Double, HEAP, HEAP_SIZE, KEEP, STACK, STACK_SIZE, Unanswered, XMM, bits
from engine_calls import COUNTER_SAMPLE, performance_counter
from questions import dice
from script_questions import quoted


LOCK_START = ("KERNEL32!InitializeCriticalSection", "KERNEL32!InitializeCriticalSectionAndSpinCount")
LOCK_ENTER = ("KERNEL32!TryEnterCriticalSection", "KERNEL32!EnterCriticalSection")
LOCK_LEAVE = "KERNEL32!LeaveCriticalSection"


class Outside:
    def __init__(self, ark, path=KEEP / "outside.json"):
        self.ark = ark
        self.rows = {}
        self.transfers = {}
        self.scalars = {}
        self.counter = None
        self.constructed = {}
        self.locks = {}
        self.reset()
        if not path.exists() and "GGameThreadId" not in ark.by_name:
            # A standalone library has no game thread or item world to record.
            return
        if not path.exists():
            # The existing item questions supply the roll seed for the shared world.
            file = Path(__file__).parent / "answers" / "items.tsv"
            with file.open() as lines:
                header = next(line for line in lines if line.startswith("# ") and "seed" in line.split("\t")[1].split())
                name, inputs, _ = header.split("\t")
                column = inputs.split().index("seed")
                seed = next(int(line.split("\t")[2].split()[column]) for line in lines if line.startswith(name[2:] + "\t"))
            path.parent.mkdir(parents=True, exist_ok=True)
            part = path.with_suffix(f".{os.getpid()}")
            part.write_text(json.dumps(environment(ark, seed)))
            part.replace(path)
        for row in json.loads(path.read_text()):
            self.add(row)

    def add(self, row):
        name = row["name"]
        types, cases = self.rows.setdefault(name, (tuple(row["types"]), {}))
        args = tuple(row["args"])
        if types != tuple(row["types"]) or len(args) != len(types) or args in cases:
            raise ValueError(f"inconsistent or duplicate environment key for {name}")
        cases[args] = row["replies"]

    def reset(self):
        self.used = Counter()
        self.inputs = []
        self.held = Counter()

    def allocation(self, at):
        """Use the allocation itself as the lifetime token. A later arena can reuse its address."""
        a = self.ark
        if HEAP <= at < HEAP + HEAP_SIZE and a.layouts.known("_RTL_CRITICAL_SECTION"):
            size = a.layouts.size("_RTL_CRITICAL_SECTION")
            for objects in (a.objects, a.lasting):
                for obj in reversed(objects):
                    if obj[0] <= at and at+size <= obj[0]+obj[1]:
                        return obj
        return None

    def reply(self, frame, name):
        """Match scalars exactly, floating point as bits, and pointers by frame identity."""
        if name not in self.rows:
            raise Unanswered("external " + name)
        a = self.ark
        types, cases = self.rows[name]
        args = []
        for i, t in enumerate(types):
            value = a.uc.reg_read(XMM[i]) if i < 4 and t in ("float", "double") else a.arg(i)
            args.append(frame.describe(t, value & ((1 << (8 * frame.size(t))) - 1)))
        key = tuple(args)
        if name in self.locks:
            lock = a.arg(0)
            if lock not in self.constructed or self.constructed[lock] is not self.allocation(lock):
                raise Unanswered("unobserved critical section for " + name)
            if name == LOCK_LEAVE and not self.held[lock]:
                raise Unanswered("release of an unheld critical section")
            if key not in cases:
                cases[key] = [{"value": self.locks[name](a)}]
        if name == self.counter:
            cases.setdefault(key, [{"value": 1, "writes": [(0, 0, COUNTER_SAMPLE.hex())]}])
        if name in self.scalars and key not in cases:
            # Record exactly the register value Ark._finish would deliver.
            value = self.scalars[name](a)
            if isinstance(value, Double):
                row = {"value": int.from_bytes(struct.pack("<d", value.v), "little"), "xmm": True}
            elif isinstance(value, float):
                row = {"value": bits(value), "xmm": True}
            else:
                row = {"value": value}
            cases[key] = [row]
        replies = cases.get(key, ())
        index = self.used[name, key]
        if name == self.counter:
            # Moving the output buffer cannot give the clock another tick.
            index = self.used[name]
        if name in self.scalars or name in self.locks or (name == "KERNEL32!GetCurrentThreadId" and not args
                and "GGameThreadId" in a.by_name and replies == [{"value": a.u32(BASE + a.rva("GGameThreadId"))}]):
            index = 0
        label = quoted(name) + "(" + ",".join(args) + ")"
        if index >= len(replies):
            raise Unanswered(f"no external reply {index+1} for {label}")
        self.used[name, key] += 1
        if name == self.counter:
            self.used[name] += 1
        reply = replies[index]
        value = reply["value"]
        if name in self.locks:
            if name == LOCK_LEAVE:
                self.held[lock] -= 1
            elif value is None or value:
                self.held[lock] += 1
        supplied = ["-" if value is None else str(value)]
        for i, offset, raw in reply.get("writes", ()):
            if not 0 <= i < len(types) or not types[i].endswith(("*", "&")):
                raise Unanswered("external write to a scalar for " + name)
            at, data = a.arg(i) + offset, bytes.fromhex(raw)
            if not STACK <= at <= STACK+STACK_SIZE-len(data):
                if not any(start <= at and at + len(data) <= start + n for start, n, *_ in a.objects + a.lasting):
                    raise Unanswered("external write outside objects or stack for " + name)
            a.write(at, data)
            supplied.append(f"{i}+{offset}={raw}")
        self.inputs.append("!" + label + "=" + ",".join(supplied))
        frame.trace.heard.append(">" + label)
        if reply.get("xmm"):
            a.uc.reg_write(XMM[0], value)
            return None
        return value

    def transfer(self, frame, name, handler):
        """Record a pure CRT transfer in the shared offline world. Replay by source bytes, never by address."""
        a = self.ark
        dst, src, n = (a.arg(i) for i in range(3))
        fill = name.endswith("!memset")
        if n > 65536:
            raise Unanswered("large CRT transfer " + name)

        def check(at, read):
            if not n or STACK <= at <= STACK + STACK_SIZE - n:
                return
            if read and frame.p.constant_span(at, n):
                return
            if not HEAP <= at <= HEAP + HEAP_SIZE - n or not any(
                    p <= at and at+n <= p+size for p, size, *_ in reversed(a.objects)):
                raise Unanswered("CRT transfer outside stack or objects " + name)
            if read:
                if not all(a.filled[at-HEAP:at-HEAP+n]):
                    raise Unanswered("CRT read of uninitialized memory " + name)
                frame.reads.add((at, n))

        check(dst, False)
        if not fill:
            check(src, True)
        arg = str(src & 255) if fill else frame.describe("void *", src)
        label = quoted(name) + f"({frame.describe('void *', dst)},{arg},{n})"
        frame.trace.heard.append(">" + label)
        source = src & 255 if fill else a.read(src, n) if n else b""
        if name.endswith("!strncpy"):
            # The existing CRT service reads a C string. Only invoke it for a
            # complete string inside the checked span. Ignore padding on input.
            if n and b"\0" not in source:
                raise Unanswered("truncated CRT string " + name)
            if not n:
                return dst
            source = source.partition(b"\0")[0]
            if src < dst+n and dst < src+len(source)+1:
                raise Unanswered("overlapping CRT string copy")
        key = name, n, source
        if key not in self.transfers:
            result = handler(a)
            if result != dst:
                raise Unanswered("unexpected CRT return " + name)
            self.transfers[key] = a.read(dst, n) if n else b""
        elif n:
            a.write(dst, self.transfers[key])
        return dst

    def install(self, frame):
        # Constructors keep the world's own services. During an actual question every
        # import goes through the table, even if a constructor has used it before.
        for name in set(self.ark.traps):
            if "!" not in name:
                continue
            old = self.ark.handlers.get(name)
            if old is performance_counter and name not in self.rows:
                self.counter = name
                self.rows[name] = (("void *",), {})
            if old and name not in self.rows and name in (*LOCK_ENTER, LOCK_LEAVE):
                self.locks[name] = old
                self.rows[name] = (("void *",), {})
            service = getattr(self.ark, "scalar_services", {}).get(name)
            if service and old is service[1] and name not in self.rows:
                self.rows[name] = (service[0], {})
                self.scalars[name] = old

            def run(a, name=name, old=old):
                if frame.active:
                    if old and name in ("MSVCR120!memcpy", "MSVCR120!memmove", "MSVCR120!memset", "MSVCR120!strncpy"):
                        return self.transfer(frame, name, old)
                    return self.reply(frame, name)
                if old is None:
                    raise Unanswered("external during construction " + name)
                result = old(a)
                if name in LOCK_START and (result is None or result):
                    if owner := self.allocation(a.arg(0)):
                        self.constructed[a.arg(0)] = owner
                elif name == "KERNEL32!DeleteCriticalSection":
                    self.constructed.pop(a.arg(0), None)
                return result
            self.ark.handlers[name] = run


def environment(ark, seed):
    """Record the established offline world's game thread and dice. No device or wall clock is invented."""
    thread = ark.u32(BASE + ark.rva("GGameThreadId"))
    return [
        {"name": "KERNEL32!GetCurrentThreadId", "args": [], "types": [], "replies": [{"value": thread}]},
        {"name": "MSVCR120!rand", "args": [], "types": [], "replies": [{"value": v} for v in dice(seed, 64)]},
    ]

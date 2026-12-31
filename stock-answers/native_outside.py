"""One reply table per emulated environment, independent of the ARK function under test.

Keys are imported symbol and observed arguments. Each question replays each key's replies from the start.
Never use a reply for a different key or repeat the last sample of a clock or random stream.
"""
from collections import Counter
import json
import math
import os
import re
import struct
from pathlib import Path

from ark_image import BASE, Double, HEAP, HEAP_SIZE, KEEP, STACK, STACK_SIZE, Unanswered, XMM, bits
from engine_calls import COUNTER_SAMPLE, performance_counter
from questions import dice
from script_questions import quoted


LOCK_START = ("KERNEL32!InitializeCriticalSection", "KERNEL32!InitializeCriticalSectionAndSpinCount")
LOCK_ENTER = ("KERNEL32!TryEnterCriticalSection", "KERNEL32!EnterCriticalSection")
LOCK_LEAVE = "KERNEL32!LeaveCriticalSection"


WIDE_SPEC = re.compile(r"%[-+ #0]*(\*|\d*)(?:\.(\*|\d*))?(I64|ll|I32|[hlw])?([dicuxXsofgGeE])")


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


def wide_format(program, at):
    """Only a complete immutable format can supply the missing variadic types."""
    if at % 2:
        raise Unanswered("unaligned wide format")
    raw = bytearray()
    while len(raw) < 8192 and program.constant_span(at + len(raw), 2):
        unit = program.a.read(at + len(raw), 2)
        if unit == bytes(2):
            form = raw.decode("utf-16-le")
            return form, tuple(wide_arguments(form))
        raw += unit
    raise Unanswered("wide format outside constant storage")


class Outside:
    check_comparison = False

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
        if not a.layouts.known("_RTL_CRITICAL_SECTION"):
            return None
        size = a.layouts.size("_RTL_CRITICAL_SECTION")
        if HEAP <= at < HEAP + HEAP_SIZE:
            for objects in (a.objects, a.lasting):
                for obj in reversed(objects):
                    if obj[0] <= at and at+size <= obj[0]+obj[1]:
                        return obj
        elif a.data_from <= at and at+size <= a.data_from + len(a.set_globals):
            return ("global", at)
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
        # The frame parser reconstructs the deterministic reply on the Blood
        # side; the input only names the call when it is an observed service.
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
        limit = 4 * 1024 * 1024 if fill else 65536
        if n > limit:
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
        if fill and n > 65536:
            a.write(dst, bytes([src & 255]) * n)
            return dst
        key = name, n, source
        if key not in self.transfers:
            result = handler(a)
            if result != dst:
                raise Unanswered("unexpected CRT return " + name)
            self.transfers[key] = a.read(dst, n) if n else b""
        elif n:
            a.write(dst, self.transfers[key])
        return dst

    def wide_transfer(self, frame, name):
        """Key the shared CRT table by the UTF-16 units actually consumed, never by a pointer."""
        a = self.ark
        op = name.split("!")[1]
        copy = op == "wcsncpy"
        bounded = copy or op in ("wcsncmp", "_wcsnicmp")
        count = a.arg(2) if bounded else 32768
        if count > 32768:
            raise Unanswered("oversize wide CRT operation " + name)
        pointers = [a.arg(i) for i in range(1 if op == "wcslen" else 2)]
        args = [frame.describe("wchar_t *", v) for v in pointers]
        if bounded:
            args.append(str(count))
        frame.trace.heard.append(">" + quoted(name) + "(" + ",".join(args) + ")")
        if not count:
            return pointers[0] if copy else 0

        def units(start):
            if start % 2:
                raise Unanswered("unaligned wide CRT input")
            heap = HEAP <= start < HEAP+HEAP_SIZE
            if heap:
                end = next((p+n for p, n, *_ in reversed(a.objects) if p <= start < p+n), 0)
            elif STACK <= start < STACK+STACK_SIZE:
                end = STACK+STACK_SIZE
            else:
                end = 0
            for i in range(count):
                at = start + i*2
                if at+2 > end and not frame.p.constant_span(at, 2):
                    raise Unanswered("wide CRT input outside storage")
                if heap:
                    if not all(a.filled[at-HEAP:at-HEAP+2]):
                        raise Unanswered("uninitialized wide CRT input")
                    frame.reads.add((at, 2))
                unit = int.from_bytes(a.read(at, 2), "little")
                yield unit
                if not unit:
                    return
            if not bounded:
                raise Unanswered("unterminated wide CRT input")

        if copy:
            dst, src = pointers
            end = dst + 2*count
            if dst % 2 or not (STACK <= dst and end <= STACK+STACK_SIZE or
                    any(p <= dst and end <= p+n for p, n, *_ in reversed(a.objects))):
                raise Unanswered("wide CRT copy outside destination")
            data = tuple(units(src))
            if src < end and dst < src + 2*len(data):
                raise Unanswered("overlapping wide CRT copy")
            key = name, count, data
            if key not in self.transfers:
                self.transfers[key] = struct.pack(f"<{len(data)}H", *data).ljust(count*2, b"\0")
            a.write(dst, self.transfers[key])
            return dst

        if op == "wcslen":
            data = tuple(units(pointers[0]))
            return self.transfers.setdefault((name, data), len(data)-1)
        if op == "wcsstr":
            needle = tuple(units(pointers[1]))[:-1]
            if not needle:
                return pointers[0]
            text = tuple(units(pointers[0]))[:-1]
            key = name, text, needle
            if key not in self.transfers:
                self.transfers[key] = "".join(map(chr, text)).find("".join(map(chr, needle)))
            index = self.transfers[key]
            return 0 if index < 0 else pointers[0] + 2*index

        # The C locale folds only A..Z. Refuse all locale-sensitive comparisons.
        seen = []
        result = 0
        for x, y in zip(units(pointers[0]), units(pointers[1])):
            seen.append((x, y))
            if op == "_wcsnicmp":
                if x > 127 or y > 127:
                    raise Unanswered("locale-dependent wide CRT comparison")
                x, y = (u+32 if 65 <= u <= 90 else u for u in (x, y))
            if x != y:
                result = (x > y) - (x < y)
                break
        # Only the sign is portable. The second emulator run also checks
        # that changing the magnitude affects no path, call, write or result.
        value = self.transfers.setdefault((name, count, tuple(seen)), result)
        return value * 65535 if self.check_comparison else value

    def ascii_compare(self, frame, name):
        """Deterministic ASCII string comparison (`strcmp`, `_stricmp`)."""
        a = self.ark
        op = name.split("!", 1)[1]
        p0, p1 = a.arg(0), a.arg(1)
        frame.trace.heard.append(f">{quoted(name)}({frame.describe('void *', p0)},{frame.describe('void *', p1)})")

        def units(start):
            if not start:
                raise Unanswered("null ASCII CRT input")
            stack = STACK <= start < STACK + STACK_SIZE
            obj = None if stack else next(((p, n) for p, n, *_ in reversed(a.objects) if p <= start < p+n), None)
            for i in range(32768):
                at = start + i
                if stack:
                    if at >= STACK + STACK_SIZE:
                        raise Unanswered("ASCII CRT input past stack")
                elif obj:
                    if at >= obj[0] + obj[1]:
                        raise Unanswered("ASCII CRT input past object")
                    if a.filled and not a.filled[at - HEAP]:
                        raise Unanswered("uninitialized ASCII CRT input")
                    frame.reads.add((at, 1))
                elif not frame.p.constant_span(at, 1):
                    raise Unanswered("ASCII CRT input outside constant storage")
                unit = a.read(at, 1)[0]
                yield unit
                if not unit:
                    return
            raise Unanswered("unterminated ASCII CRT input")

        seen, result = [], 0
        for x, y in zip(units(p0), units(p1)):
            seen.append((x, y))
            if op == "_stricmp":
                if x > 127 or y > 127:
                    raise Unanswered("locale-dependent ASCII CRT comparison")
                x, y = (u+32 if 65 <= u <= 90 else u for u in (x, y))
            if x != y:
                result = (x > y) - (x < y)
                break
        value = self.transfers.setdefault((name, tuple(seen)), result)
        return value * 65535 if self.check_comparison else value

    def ascii_strlen(self, frame, name):
        """Deterministic bounded ASCII string length (`strlen`)."""
        a = self.ark
        p0 = a.arg(0)
        frame.trace.heard.append(f">{quoted(name)}({frame.describe('void *', p0)})")
        if not p0:
            raise Unanswered("null ASCII CRT input")
        stack = STACK <= p0 < STACK + STACK_SIZE
        obj = None if stack else next(((p, n) for p, n, *_ in reversed(a.objects) if p <= p0 < p+n), None)
        seen = []
        for i in range(32768):
            at = p0 + i
            if stack:
                if at >= STACK + STACK_SIZE:
                    raise Unanswered("ASCII CRT input past stack")
            elif obj:
                if at >= obj[0] + obj[1]:
                    raise Unanswered("ASCII CRT input past object")
                if a.filled and not a.filled[at - HEAP]:
                    raise Unanswered("uninitialized ASCII CRT input")
                frame.reads.add((at, 1))
            elif not frame.p.constant_span(at, 1):
                raise Unanswered("ASCII CRT input outside constant storage")
            unit = a.read(at, 1)[0]
            seen.append(unit)
            if not unit:
                return self.transfers.setdefault((name, tuple(seen)), i)
        raise Unanswered("unterminated ASCII CRT input")

    def wide_print(self, frame, name, handler):
        """Use the shared CRT service only for its supported, non-truncating cases.
        Store replies by format and promoted values. No format text leaves this table."""
        a = self.ark
        dst, room, fmt, at = (a.arg(i) for i in range(4))
        form, types = wide_format(frame.p, fmt)
        # Zero padding switches the shared float formatter away from MSVC's
        # tie rule. Decline that flag and any width or precision from arguments.
        supported = r"%%|%s|%0?[0-9]{0,3}(?:ll|I64)?[diuxX]|%(?:[1-9][0-9]{0,2})?(?:\.[0-9]{1,2})?f"
        if not form.isascii() or "%" in re.sub(supported, "", form):
            raise Unanswered("unsupported CRT format")
        if not (0 < room <= 65536 and STACK <= dst <= STACK + STACK_SIZE - room*2
                and STACK <= at <= STACK + STACK_SIZE - 8*len(types)):
            raise Unanswered("CRT formatting outside stack")
        if dst < at + 8*len(types) and at < dst + 2*room:
            raise Unanswered("overlapping CRT argument list")
        values = []
        for i, t in enumerate(types):
            value = a.u64(at + i*8)
            if t == "wchar_t *" and value:
                limit = next((p+n for p, n, *_ in reversed(a.objects) if p <= value < p+n), 0)
                if STACK <= value < STACK + STACK_SIZE:
                    limit = STACK + STACK_SIZE
                raw = bytearray()
                while len(raw) < 2*room:
                    pos = value + len(raw)
                    if pos + 2 > limit and not frame.p.constant_span(pos, 2):
                        raise Unanswered("untracked CRT string")
                    if HEAP <= pos < HEAP+HEAP_SIZE:
                        if not all(a.filled[pos-HEAP:pos-HEAP+2]):
                            raise Unanswered("uninitialized CRT string")
                        frame.reads.add((pos, 2))
                    if dst < pos+2 and pos < dst+2*room:
                        raise Unanswered("overlapping CRT string")
                    unit = a.read(pos, 2)
                    if unit == bytes(2):
                        break
                    raw += unit
                else:
                    raise Unanswered("truncated CRT string")
                value = raw.decode("utf-16-le")
                if not value.isascii():
                    raise Unanswered("non-ASCII CRT string")
            if t == "double" and not math.isfinite(struct.unpack("<d", struct.pack("<Q", value))[0]):
                raise Unanswered("non-finite CRT number")
            values.append(value)
        args = [frame.describe("void *", x) for x in (dst, fmt, at)]
        frame.trace.heard.append(f">{quoted(name)}({args[0]},{room},{args[1]},{args[2]})")
        key = name, room, form, tuple(values)
        if key not in self.transfers:
            result = handler(a)
            if not 0 <= result < room:
                raise Unanswered("truncated CRT result")
            self.transfers[key] = a.read(dst, 2*(result+1))
        else:
            a.write(dst, self.transfers[key])
        return len(self.transfers[key])//2-1

    def install(self, frame):
        # Constructors keep the world's own services. During an actual question every
        # import goes through the table, even if a constructor has used it before.
        for lock in getattr(self.ark, "initialized_locks", ()):
            if owner := self.allocation(lock):
                self.constructed[lock] = owner
        beside = getattr(self.ark, "beside_handlers", ())
        for name in set(self.ark.traps):
            if "!" not in name or name in beside:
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
                    if old and name not in self.rows and name == "MSVCP120!??0_Container_base12@std@@QEAA@XZ":
                        ptr = a.arg(0)
                        if not (STACK <= ptr <= STACK + STACK_SIZE - 8 or any(
                                p <= ptr and ptr + 8 <= p + n for p, n, *_ in reversed(a.objects))):
                            raise Unanswered("CRT container init outside stack or objects")
                        frame.trace.heard.append(f">{quoted(name)}({frame.describe('void *', ptr)})")
                        return old(a)
                    if name not in self.rows and name in (
                        "MSVCP120!?_Orphan_all@_Container_base0@std@@QEAAXXZ",
                        "MSVCP120!?_Orphan_all@_Container_base12@std@@QEAAXXZ",
                        "MSVCP120!??1_Container_base12@std@@QEAAXXZ",
                    ):
                        frame.trace.heard.append(f">{quoted(name)}({frame.describe('void *', a.arg(0))})")
                        return None
                    if name not in self.rows and name == "MSVCP120!?_Swap_all@_Container_base0@std@@QEAAXAEAU12@@Z":
                        frame.trace.heard.append(f">{quoted(name)}({frame.describe('void *', a.arg(0))},{frame.describe('void *', a.arg(1))})")
                        return None
                    if old and name not in self.rows and name == "KERNEL32!QueryPerformanceFrequency":
                        dst = a.arg(0)
                        if not (STACK <= dst <= STACK + STACK_SIZE - 8 or any(
                                p <= dst and dst + 8 <= p + n for p, n, *_ in reversed(a.objects))):
                            raise Unanswered("QueryPerformanceFrequency outside stack or objects")
                        frame.trace.heard.append(f">{quoted(name)}({frame.describe('void *', dst)})")
                        return old(a)
                    if old and name not in self.rows and name in (
                        "MSVCR120!??2@YAPEAX_K@Z",
                        "MSVCR120!??_U@YAPEAX_K@Z",
                        "MSVCR120!malloc",
                    ):
                        size = a.arg(0)
                        if size > 4 * 1024 * 1024:
                            raise Unanswered("large CRT allocation " + name)
                        frame.trace.heard.append(f">{quoted(name)}({size})")
                        return old(a)
                    if old and name not in self.rows and name == "MSVCR120!calloc":
                        count, elem = a.arg(0), a.arg(1)
                        if count * elem > 4 * 1024 * 1024:
                            raise Unanswered("large CRT allocation " + name)
                        frame.trace.heard.append(f">{quoted(name)}({count},{elem})")
                        return old(a)
                    if name not in self.rows and name == "MSVCP120!?_Swap_all@_Container_base0@std@@QEAAXAEAU12@@Z":
                        frame.trace.heard.append(f">{quoted(name)}({frame.describe('void *', a.arg(0))},{frame.describe('void *', a.arg(1))})")
                        return None
                    if old and name not in self.rows and name == "KERNEL32!QueryPerformanceFrequency":
                        dst = a.arg(0)
                        if not (STACK <= dst <= STACK + STACK_SIZE - 8 or any(
                                p <= dst and dst + 8 <= p + n for p, n, *_ in reversed(a.objects))):
                            raise Unanswered("QueryPerformanceFrequency outside stack or objects")
                        frame.trace.heard.append(f">{quoted(name)}({frame.describe('void *', dst)})")
                        return old(a)
                    if old and name not in self.rows and name in (
                        "MSVCR120!??3@YAXPEAX@Z",
                        "MSVCR120!??_V@YAXPEAX@Z",
                        "MSVCR120!free",
                    ):
                        ptr = a.arg(0)
                        if ptr and not any(p <= ptr < p + n for p, n, *_ in a.objects + a.lasting):
                            raise Unanswered("CRT free outside heap " + name)
                        frame.trace.heard.append(f">{quoted(name)}({frame.describe('void *', ptr)})")
                        return old(a)
                    if old and name not in self.rows and name == "MSVCR120!_errno":
                        frame.trace.heard.append(f">{quoted(name)}()")
                        ptr = old(a)
                        a.write(ptr, bytes(4))
                        return ptr
                    if name not in self.rows and name == "MSVCR120!strlen":
                        return self.ascii_strlen(frame, name)
                    if name not in self.rows and name in ("MSVCR120!strcmp", "MSVCR120!_stricmp"):
                        return self.ascii_compare(frame, name)
                    if name not in self.rows and name in ("MSVCR120!wcsncpy", "MSVCR120!wcslen", "MSVCR120!wcsstr",
                                                          "MSVCR120!wcsncmp", "MSVCR120!_wcsnicmp"):
                        return self.wide_transfer(frame, name)
                    if old and name == "MSVCR120!_vsnwprintf":
                        return self.wide_print(frame, name, old)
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

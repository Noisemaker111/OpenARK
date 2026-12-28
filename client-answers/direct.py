"""Runs functions of ARK's program and its libraries as they are on this processor, not in the emulator, for work that is too much for
the emulator: a recording has a hundred thousand samples, each of which the emulator takes a hundred steps for and watches.

What the emulator has made ready (the program, the libraries beside it, every call between them found) is laid out in this process
at the very same addresses. What ARK asks of Windows and of its runtime is answered by this machine's own; a call of anything else ends
the process with its name. The emulator stays the check: who uses this asks both about something small first."""
import ctypes
import mmap
import os
import struct
import sys

from ark_image import BASE, TRAPS, TRAPS_SIZE

SEGMENT_SET_GS, ARCH_PRCTL = 0x1001, 158
FIXED = 0x100000  # MAP_FIXED_NOREPLACE
libc, libm = ctypes.CDLL(None, use_errno=True), ctypes.CDLL("libm.so.6")
libc.mmap.restype, libc.mmap.argtypes = ctypes.c_void_p, [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_long]


def place(size, at=0):
    got = libc.mmap(at, size, mmap.PROT_READ | mmap.PROT_WRITE | mmap.PROT_EXEC, mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS | (FIXED if at else 0), -1, 0)
    if got in (None, 2**64 - 1) or at and got != at:
        raise OSError(ctypes.get_errno(), f"no room at {at:#x}")
    return got


def address(f):
    return ctypes.cast(f, ctypes.c_void_p).value


class Direct:
    def __init__(self, a, answers):
        """`a`: the emulator as it is now. `answers`: by the name of a call, `to(address)` of ARK's own or a function of this machine."""
        self.kept, self.code, self.used = [], place(1 << 20), 0
        for start, end, _ in a.uc.mem_regions():
            if BASE <= start < BASE + (1 << 32) and start != TRAPS:
                place(end + 1 - start, start)
                ctypes.memmove(start, bytes(a.uc.mem_read(start, end + 1 - start)), end + 1 - start)
        place(TRAPS_SIZE, TRAPS)
        for k, label in enumerate(a.traps):
            to = answers.get(label)
            if to is None:
                to = self.lacks(label)
            elif not isinstance(to, int):
                to = self.from_ark(address(to))
            # jmp [rip]; the address
            ctypes.memmove(TRAPS + 16 * k, b"\xff\x25\0\0\0\0" + struct.pack("<Q", to), 14)
        # Windows keeps a thread's own things at `gs`; ARK's code looks there for how far its stack may grow.
        self.thread = place(0x2000)
        self.here()

    def here(self):
        if libc.syscall(ARCH_PRCTL, SEGMENT_SET_GS, ctypes.c_void_p(self.thread)):
            raise OSError("no place for the thread's own things")

    def add(self, code):
        at = self.code + self.used
        ctypes.memmove(at, code, len(code))
        self.used += (len(code) + 15) & ~15
        return at

    def from_ark(self, to):
        """Windows passes four values in rcx, rdx, r8, r9 and keeps rdi, rsi and xmm6 to xmm15; Linux passes them in rdi, rsi, rdx, rcx."""
        keep = lambda op: b"".join((b"\x44" if x > 7 else b"") + b"\x0f" + op + bytes([0x84 | (x & 7) << 3, 0x24]) + struct.pack("<i", 16 * (x - 6)) for x in range(6, 16))
        return self.add(b"\x57\x56\x48\x81\xec\xa8\0\0\0" + keep(b"\x11") + b"\x48\x89\xcf\x48\x89\xd6\x4c\x89\xc2\x4c\x89\xc9\x48\xb8" + struct.pack("<Q", to) + b"\xff\xd0"
                        + keep(b"\x10") + b"\x48\x81\xc4\xa8\0\0\0\x5e\x5f\xc3")

    def to_ark(self, to):
        """A function of ARK's as one of this machine's, of up to four whole numbers or addresses."""
        at = self.add(b"\x49\x89\xc9\x49\x89\xd0\x48\x89\xf2\x48\x89\xf9\x48\x83\xec\x28\x48\xb8" + struct.pack("<Q", to) + b"\xff\xd0\x48\x83\xc4\x28\xc3")
        return ctypes.CFUNCTYPE(ctypes.c_uint64, *[ctypes.c_uint64] * 4)(at)

    def lacks(self, label):
        def ends(*_):
            print(f"ARK calls {label}, which nothing answers here", file=sys.stderr, flush=True)
            os._exit(3)
        return self.from_ark(address(self.keep(ctypes.CFUNCTYPE(ctypes.c_uint64)(ends))))

    def keep(self, f):
        self.kept.append(f)
        return f


def word(at):
    return ctypes.c_uint64.from_address(at).value


def ordered(at, count, size, _):
    """`qsort` as Vorbis uses it: addresses by the numbers that lie there, no two of which are the same."""
    of = struct.unpack(f"<{count}Q", ctypes.string_at(at, 8 * count))
    values = {x: ctypes.c_uint32.from_address(x).value for x in of}
    if size != 8 or len(set(values.values())) != count:
        print("a qsort of something else", file=sys.stderr, flush=True)
        os._exit(3)
    ctypes.memmove(at, struct.pack(f"<{count}Q", *sorted(of, key=values.get)), 8 * count)


WHOLE = ctypes.c_uint64
# What the C runtime does, by its own names. `ldexp`'s whole number comes second, in Windows' way of counting.
RUNTIME = {f"MSVCR120!{n}": getattr(libc, n) for n in ("malloc", "calloc", "realloc", "free", "memcpy", "memmove", "memset", "memcmp", "memchr")}
RUNTIME |= {f"MSVCR120!{n}": getattr(libm, n) for n in ("sin", "cos", "atan", "log", "exp", "pow", "sqrt", "floor", "ceil")}
RUNTIME["MSVCR120!_errno"] = libc.__errno_location
RUNTIME["MSVCR120!ldexp"] = ctypes.CFUNCTYPE(ctypes.c_double, WHOLE, ctypes.c_int, ctypes.c_double)(lambda _, by, x: __import__("math").ldexp(x, by))
RUNTIME["MSVCR120!qsort"] = ctypes.CFUNCTYPE(None, WHOLE, WHOLE, WHOLE, WHOLE)(ordered)

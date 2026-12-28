"""The libraries ARK's client draws its sky and clouds with (trueSKY, `SimulSky_MD.dll` and `SimulClouds_MD.dll`), each as a
program for the emulator, and the maths library the clouds call (`SimulMath_MD.dll`) running beside them."""
import ctypes
import math
import os
import struct
from pathlib import Path

PLACE = Path(os.environ.get("ARK_SKY", Path.home() / ".cache/openark/sky/files/Engine/Binaries/ThirdParty/Simul/Win64"))


PROGRAMS = {"sky": "SimulSky_MD.dll", "clouds": "SimulClouds_MD.dll"}


def choose(image, which):
    """Points the emulator at a library. It has none of the engine's objects: only C's own functions are answered."""
    image.PROGRAM = PLACE / PROGRAMS[which]
    image.BASE = 0x180000000
    image.TRAPS = image.BASE + 0x8000000
    import engine_calls
    engine_calls.install = install


class Made:
    """An object of a library as its own constructor leaves it."""

    def __init__(self, a, kind, constructor):
        import ark_image
        size = a.layouts.size(kind)
        self.a, self.base, self.at = a, ark_image.BASE, a.alloc(size, kind)
        a.call(constructor, self.at)
        # It is several classes in one, each with a table of its functions and a place of its own in it. A function is
        # handed the place of the class that declares it; one in no table is handed the whole object.
        self.places = {}
        for place in range(self.at, self.at + size, 8):
            table = a.u64(place) - self.base
            if "vftable" not in a.names.get(table, ""):
                continue
            while (entry := a.u64(self.base + table)) and self.base < entry < ark_image.TRAPS:
                self.places.setdefault(self._behind_jump(entry), place)
                table += 8
                if table in a.names:
                    break

    def _behind_jump(self, entry):
        code = self.a.read(entry, 5)
        return entry + 5 + int.from_bytes(code[1:], "little", signed=True) if code[0] == 0xE9 else entry

    def __call__(self, code, *args, returns="float"):
        address = self.base + self.a.rva(code)
        return self.a.call(address, self.places.get(address, self.at), *args, returns=returns)


def beside(a, name, place=PLACE):
    """Loads another library, of the folder `place`, next to the program, and lets the program's calls of it run its own code. A global of it that
    nothing in its file gives a value is an error, as the program's own are."""
    import unicorn as U
    from ark_image import BASE, GoOn, Unanswered
    raw = (place / f"{name}.dll").read_bytes()
    word = lambda form, at, data=raw: struct.unpack_from("<" + form, data, at)
    pe = word("I", 0x3C)[0]
    opt = pe + 24
    a.libraries = getattr(a, "libraries", 0) + 1
    made_for, at = word("Q", opt + 24)[0], BASE + 0x10000000 * a.libraries
    image = bytearray((word("I", opt + 56)[0] + 0xFFF) & ~0xFFF)
    unset = []
    for k in range(word("H", pe + 6)[0]):
        size, rva, stored, off = word("4I", opt + word("H", pe + 20)[0] + 40 * k + 8)
        image[rva:rva + stored] = raw[off:off + stored]
        if size > stored:
            unset.append((at + rva + stored, at + rva + size))
    # Every address written into it is for the place it was made for.
    block, left = word("II", opt + 112 + 8 * 5)
    while left > 0:
        page, size = word("II", block, image)
        for k in range((size - 8) // 2):
            entry = word("H", block + 8 + 2 * k, image)[0]
            if entry >> 12 == 10:
                where = page + (entry & 0xFFF)
                struct.pack_into("<Q", image, where, word("Q", where, image)[0] - made_for + at)
        block, left = block + size, left - size
    a._imports(image, raw, opt)
    a.uc.mem_map(at, len(image))
    a.uc.mem_write(at, bytes(image))
    for start, end in unset:
        a.uc.hook_add(U.UC_HOOK_MEM_READ, lambda uc, access, address, *_: a._stop(Unanswered(f"read of {name}+{address - at:#x}, which nothing set")), begin=start, end=end - 1)
    text = lambda rva: bytes(image[rva:image.index(0, rva)]).decode()
    table = word("I", opt + 112)[0]
    count, functions, names, places = word("4I", table + 24, image)
    exports = {}
    for k in range(count):
        label = text(word("I", names + 4 * k, image)[0])
        exports[label] = at + word("I", functions + 4 * word("H", places + 2 * k, image)[0], image)[0]
        a.handlers[f"{name}!{label}"] = lambda a, to=exports[label]: GoOn(to)
    return exports


def install(a):
    import ark_image as image
    from ark_image import BASE
    from engine_calls import _double, _float, _memcpy, _memset
    # The nearest single to the true value. This box's own `expf` is one off in every two thousandth answer.
    single = lambda name: lambda a: ctypes.c_float(getattr(math, name)(a.farg(0))).value
    c = "MSVCR120"
    for n in ("tanf", "asinf", "acosf", "sqrtf", "logf"):
        a.handlers[f"{c}!{n}"] = _float(n)
    for n in ("sin", "cos", "exp"):
        a.handlers[f"{c}!{n}f"] = single(n)
    for n in ("powf", "atan2f"):
        a.handlers[f"{c}!{n}"] = _float(n, 2)
    for n in ("sin", "cos", "asin", "acos", "exp", "sqrt", "fabs", "log", "floor", "ceil"):
        a.handlers[f"{c}!{n}"] = _double(n)
    for n in ("pow", "atan2"):
        a.handlers[f"{c}!{n}"] = _double(n, 2)
    a.handlers[f"{c}!memmove"] = _memcpy
    a.handlers[f"{c}!memset"] = _memset
    a.handlers[f"{c}!_isnan"] = lambda a: int(math.isnan(a.darg(0)))
    # `errno`: no error, ever.
    fine = a.alloc(16, note="errno", keep=True)
    a.handlers[f"{c}!_errno"] = lambda a: fine
    a.handlers[f"{c}!??2@YAPEAX_K@Z"] = lambda a: a.alloc(max(a.arg(0), 1), note="new", zero=False)
    a.handlers[f"{c}!??3@YAXPEAX@Z"] = a.handlers[f"{c}!??_V@YAXPEAX@Z"] = lambda a: None
    a.handlers[f"{c}!??_U@YAPEAX_K@Z"] = a.handlers[f"{c}!??2@YAPEAX_K@Z"]
    if image.PROGRAM.name == PROGRAMS["clouds"]:
        a.maths = beside(a, "SimulMath_MD")
        # What is to be done when the program ends: it never does.
        a.answer("_onexit", lambda a: a.arg(0))
        a.handlers["SimulBase_MD!??0Referenced@base@simul@@QEAA@XZ"] = lambda a: a.arg(0)
        # The sky library's part of a keyframe: its time, which every question gives.
        a.handlers["SimulSky_MD!??0BaseKeyframe@sky@simul@@QEAA@XZ"] = lambda a: a.arg(0)
        return
    # What a sky inherits from the library's graph of nodes: who points at it, which no number here is made of.
    a.handlers["SimulMeta_MD!??0Node@meta@graph@simul@@QEAA@XZ"] = lambda a: a.arg(0)
    # A table let go of before it is filled again.
    a.handlers["SimulBase_MD!?PrepareToDestroy@Referenced@base@simul@@MEAAXXZ"] = lambda a: None
    # Air added above 20 km: a constant without a name or a start value, which only that one line reads.
    a.write(BASE + 0x13932C, bytes(4))
    # `fix_step`, a step length for its makers to try: only read, and zero leaves the steps as they are.
    a.write(BASE + 0x139320, bytes(4))

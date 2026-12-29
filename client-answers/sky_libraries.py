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
        self.places = receiver_places(a, self.at, size)

    def __call__(self, code, *args, returns="float"):
        address = self.base + self.a.rva(code)
        return self.a.call(address, self.places.get(address, self.at), *args, returns=returns)


def receiver_places(a, at, size):
    """Find the base or interface that owns each virtual function, following the linker jumps."""
    from ark_image import BASE, TRAPS
    places = {}
    for place in range(at, at + size - 7, 8):
        table = a.u64(place) - BASE
        if "vftable" not in a.names.get(table, ""):
            continue
        while (entry := a.u64(BASE + table)) and BASE < entry < TRAPS:
            code = a.read(entry, 5)
            if code[0] == 0xE9:
                entry += 5 + int.from_bytes(code[1:], "little", signed=True)
            places.setdefault(entry, place)
            table += 8
            if table in a.names:
                break
    return places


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
    written = bytearray(len(image))
    if name == "SimulBase_MD":
        # Zero-initialized .bss globals in SimulBase_MD: `profilingInterface` (0x4f408, 8B),
        # `gpuProfilingInterface` (0x4f418, 16B), and `simul::base::Timer::OverheadTicks` (0x4f560, 8B).
        written[0x4f408:0x4f428] = b"\1" * 0x20
        written[0x4f560:0x4f568] = b"\1" * 8
    elif name == "SimulSky_MD":
        # Zero-initialized empty MSVC 2013 STL tag objects (`piecewise_construct`, `_Nil_obj`) and
        # sky debug step flags (`fix_step` etc.) in .bss.
        written[0x139320:0x139380] = b"\1" * 0x60
    for start, end in unset:
        def on_write(uc, access, address, size, value, _, base=at, buf=written):
            buf[address - base:address - base + size] = b"\1" * size
        def on_read(uc, access, address, size, value, _, base=at, buf=written, lib=name):
            if not all(buf[address - base:address - base + size]):
                a._stop(Unanswered(f"read of {lib}+{address - base:#x}, which nothing set"))
        a.uc.hook_add(U.UC_HOOK_MEM_WRITE, on_write, begin=start, end=end - 1)
        a.uc.hook_add(U.UC_HOOK_MEM_READ, on_read, begin=start, end=end - 1)
    text = lambda rva: bytes(image[rva:image.index(0, rva)]).decode()
    table = word("I", opt + 112)[0]
    count, functions, names, places = word("4I", table + 24, image)
    exports = {}
    beside_handlers = getattr(a, "beside_handlers", None)
    if beside_handlers is None:
        beside_handlers = a.beside_handlers = set()
    for k in range(count):
        label = text(word("I", names + 4 * k, image)[0])
        exports[label] = at + word("I", functions + 4 * word("H", places + 2 * k, image)[0], image)[0]
        key = f"{name}!{label}"
        a.handlers[key] = lambda a, to=exports[label]: GoOn(to)
        beside_handlers.add(key)
    return exports


def install(a):
    import ark_image as image
    from ark_image import BASE
    from engine_calls import _double, _float, _memcpy, _memset, performance_counter
    # The nearest single to the true value. This box's own `expf` is one off in every two thousandth answer.
    single = lambda name: lambda a: ctypes.c_float(getattr(math, name)(a.farg(0))).value
    a.class_names, a.classes = {}, {}
    a.scalar_services = {}
    c = "MSVCR120"

    def scalar(name, types, handler):
        label = f"{c}!{name}"
        a.handlers[label] = handler
        a.scalar_services[label] = (types, handler)

    for n in ("tanf", "asinf", "acosf", "atanf", "sqrtf", "floorf", "ceilf", "logf", "log10f"):
        scalar(n, ("float",), _float(n))
    for n in ("sin", "cos", "exp"):
        scalar(f"{n}f", ("float",), single(n))
    for n in ("powf", "atan2f", "fmodf"):
        scalar(n, ("float", "float"), _float(n, 2))
    for n in ("sin", "cos", "tan", "asin", "acos", "atan", "exp", "sqrt", "fabs", "log", "log10", "floor", "ceil"):
        scalar(n, ("double",), _double(n))
    for n in ("pow", "atan2", "fmod"):
        scalar(n, ("double", "double"), _double(n, 2))
    scalar("_isnan", ("double",), lambda a: int(math.isnan(a.darg(0))))
    a.handlers[f"{c}!memmove"] = _memcpy
    a.handlers[f"{c}!memcpy"] = _memcpy
    a.handlers[f"{c}!memset"] = _memset

    def strlen(a):
        return len(a.text(a.arg(0)))

    def memcmp(a):
        b1, b2 = a.read(a.arg(0), a.arg(2)), a.read(a.arg(1), a.arg(2))
        return (b1 > b2) - (b1 < b2)

    def strcmp(a):
        s1, s2 = a.text(a.arg(0)), a.text(a.arg(1))
        return (s1 > s2) - (s1 < s2)

    def stricmp(a):
        s1, s2 = a.text(a.arg(0)).lower(), a.text(a.arg(1)).lower()
        return (s1 > s2) - (s1 < s2)

    def strcpy_s(a):
        dst, cap, src = a.arg(0), a.arg(1), a.arg(2)
        text = a.text(src)
        if len(text) + 1 > cap:
            return 34  # ERANGE
        a.write(dst, text + b"\0")
        return 0

    def query_frequency(a):
        a.write(a.arg(0), struct.pack("<Q", 10_000_000))
        return 1

    a.handlers[f"{c}!strlen"] = strlen
    a.handlers[f"{c}!memcmp"] = memcmp
    a.handlers[f"{c}!strcmp"] = strcmp
    a.handlers[f"{c}!_stricmp"] = stricmp
    a.handlers[f"{c}!strcpy_s"] = strcpy_s
    a.handlers[f"{c}!malloc"] = lambda a: a.alloc(max(a.arg(0), 1), note="malloc", zero=False)
    a.handlers[f"{c}!calloc"] = lambda a: a.alloc(max(a.arg(0) * a.arg(1), 1), note="calloc", zero=True)
    a.handlers[f"{c}!free"] = lambda a: None
    a.handlers["KERNEL32!QueryPerformanceFrequency"] = query_frequency
    a.handlers["KERNEL32!QueryPerformanceCounter"] = performance_counter
    # Release-mode MSVC 2013 STL debug iterator tracking is a no-op (`_Myproxy = nullptr`).
    a.handlers["MSVCP120!?_Orphan_all@_Container_base0@std@@QEAAXXZ"] = lambda a: None
    def container_base12_ctor(a):
        a.write(a.arg(0), bytes(8))
        return a.arg(0)
    a.handlers["MSVCP120!??0_Container_base12@std@@QEAA@XZ"] = container_base12_ctor
    a.handlers["MSVCP120!??1_Container_base12@std@@QEAA@XZ"] = lambda a: None
    a.handlers["MSVCP120!?_Orphan_all@_Container_base12@std@@QEAAXXZ"] = lambda a: None
    # `errno`: no error, ever.
    fine = a.alloc(16, note="errno", keep=True)
    a.handlers[f"{c}!_errno"] = lambda a: fine
    a.handlers[f"{c}!??2@YAPEAX_K@Z"] = lambda a: a.alloc(max(a.arg(0), 1), note="new", zero=True)
    a.handlers[f"{c}!??3@YAXPEAX@Z"] = a.handlers[f"{c}!??_V@YAXPEAX@Z"] = lambda a: None
    a.handlers[f"{c}!??_U@YAPEAX_K@Z"] = a.handlers[f"{c}!??2@YAPEAX_K@Z"]
    a.answer("_onexit", lambda a: a.arg(0))
    # Empty 1-byte MSVC 2013 STL tag objects in .bss (one per translation unit).
    for tag in ("piecewise_construct", "_Nil_obj"):
        for rva, size, kind, _ in a.by_name.get(tag, ()):
            if kind == "data" and size == 1:
                a.write(BASE + rva, b"\0")
    if image.PROGRAM.name == PROGRAMS["clouds"]:
        beside(a, "SimulBase_MD")
        beside(a, "SimulMeta_MD")
        a.maths = beside(a, "SimulMath_MD")
        beside(a, "SimulGeometry_MD")
        beside(a, "SimulCrossPlatform_MD")
        beside(a, "SimulTerrain_MD")
        beside(a, "SimulSky_MD")
        return
    beside(a, "SimulBase_MD")
    beside(a, "SimulMeta_MD")
    a.maths = beside(a, "SimulMath_MD")
    beside(a, "SimulGeometry_MD")
    # Air added above 20 km: a constant without a name or a start value, which only that one line reads.
    a.write(BASE + 0x13932C, bytes(4))
    # `fix_step`, a step length for its makers to try: only read, and zero leaves the steps as they are.
    a.write(BASE + 0x139320, bytes(4))

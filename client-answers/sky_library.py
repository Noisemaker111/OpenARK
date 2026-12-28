"""The sky library ARK's client draws its sky and clouds with (trueSKY, `SimulSky_MD.dll`), as a program for the emulator."""
import ctypes
import math
import os
from pathlib import Path

PLACE = Path(os.environ.get("ARK_SKY", Path.home() / ".cache/openark/sky/files/Engine/Binaries/ThirdParty/Simul/Win64"))


def choose(image):
    """Points the emulator at the library. It has none of the engine's objects: only C's own functions are answered."""
    image.PROGRAM = PLACE / "SimulSky_MD.dll"
    image.BASE = 0x180000000
    image.TRAPS = image.BASE + 0x8000000
    import engine_calls
    engine_calls.install = install


def install(a):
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
    for n in ("sin", "cos", "asin", "acos", "exp", "sqrt"):
        a.handlers[f"{c}!{n}"] = _double(n)
    for n in ("pow", "atan2"):
        a.handlers[f"{c}!{n}"] = _double(n, 2)
    a.handlers[f"{c}!memmove"] = _memcpy
    a.handlers[f"{c}!memset"] = _memset
    # `errno`: no error, ever.
    fine = a.alloc(16, note="errno", keep=True)
    a.handlers[f"{c}!_errno"] = lambda a: fine
    a.handlers[f"{c}!??2@YAPEAX_K@Z"] = lambda a: a.alloc(max(a.arg(0), 1), note="new", zero=False)
    a.handlers[f"{c}!??3@YAXPEAX@Z"] = a.handlers[f"{c}!??_V@YAXPEAX@Z"] = lambda a: None
    # What a sky inherits from the library's graph of nodes: who points at it, which no number here is made of.
    a.handlers["SimulMeta_MD!??0Node@meta@graph@simul@@QEAA@XZ"] = lambda a: a.arg(0)
    # A table let go of before it is filled again.
    a.handlers["SimulBase_MD!?PrepareToDestroy@Referenced@base@simul@@MEAAXXZ"] = lambda a: None
    # Air added above 20 km: a constant without a name or a start value, which only that one line reads.
    a.write(BASE + 0x13932C, bytes(4))
    # `fix_step`, a step length for its makers to try: only read, and zero leaves the steps as they are.
    a.write(BASE + 0x139320, bytes(4))

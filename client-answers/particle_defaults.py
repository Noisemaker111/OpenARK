#!/usr/bin/env python3
"""Writes `blood-ark-client/particle_defaults.blood`: what every particle class holds before its cooked file changes anything,
from ARK's own constructors, and the number behind every choice those files spell as a name.

    client-answers/particle_defaults.py <folder of cooked effects>
"""
import re
import struct
import sys
from pathlib import Path

HERE = Path(__file__).parent
effects = sys.argv[1]
sys.argv = ["ask"]
sys.path[:0] = [str(HERE), str(HERE.parent / "stock-answers")]
import ask  # noqa: E402,F401 - chooses the client's program
from ark_image import Ark, Unanswered  # noqa: E402
import particle_objects as P  # noqa: E402


def fields_of(a, kind):
    """Every field of a class and of the classes under it, down to what is no particle's own: name, place, size, bit, bits, C++ type."""
    _, fields, bases = a.layouts.of(kind)
    out = {}
    for offset, base in bases:
        if not re.match(r"(UObject|I[A-Z])", base):
            out.update({f[0]: (f[0], f[1] + offset, *f[2:]) for f in fields_of(a, base)})
    out.update({name: (name, *rest) for name, rest in fields.items()})
    return list(out.values())


def values(a, at, kind, inside=""):
    """`name value` of all that is not nothing."""
    for name, offset, size, bit, bits, decl in fields_of(a, kind):
        if re.match(r"InternalIndex$|bEditable$|LODDuplicate$|b(Supported)?3DDrawMode$|bCurvesAsColor$|ThumbnailImage|ConvertedModules$|bLit_DEPR|bIsDirty$", name):
            continue
        full, where = inside + name, at + offset
        if bits:
            v = a.u32(where) >> bit & ((1 << bits) - 1)
        elif re.match(r"float\b[^\[]*;?$", decl):
            v = a.f32(where)
        elif re.match(r"(int\b|unsigned int\b|unsigned char\b|bool\b|TEnumAsByte<[^>]*>)[^*\[]*$", decl):
            v = int.from_bytes(a.read(where, size), "little", signed=decl.startswith("int"))
        elif re.match(r"TEnumAsByte<[^>]*>[^*]*\[\d+\]$", decl):
            for k in range(size):
                if a.read(where + k, 1)[0]:
                    yield f"{full}[{k}]", a.read(where + k, 1)[0]
            continue
        elif re.match(r"F(Vector2D|Vector|Rotator|LinearColor|OrbitOptions|BeamModifierOptions|BeamTargetData|ParticleRandomSeedInfo)\b[^*]*$", decl):
            yield from values(a, where, decl.split(" ")[0], full + ".")
            continue
        else:
            continue
        if v:
            yield full, v


def main():
    a = Ark()
    P.answer_engine(a)
    made = P.Templates(a)
    kinds, choices = {"VectorFieldStatic": None}, {}

    def choose(kind, name, v):
        if isinstance(v, dict):
            for field, x in v.items():
                choose(kind, field, x)
        elif isinstance(v, list):
            for x in v:
                choose(kind, name, x)
        elif isinstance(v, str) and re.fullmatch(r"[A-Z]\w+(_|::)\w+", v):
            choices.setdefault(v, set()).add((kind, name))

    for effect in P.read_effects(sorted(Path(effects).rglob("*.uasset"))):
        for e in effect["exports"]:
            if re.match("Particle|Distribution", e["class"]):
                kinds.setdefault(e["class"], None)
                for p in e["props"]:
                    choose(e["class"], p["name"], p["value"])
    enums = {}
    for name in a.layouts.names:
        if re.match(r"(E(Particle|Beam|Beam2|Trail|Trails|Cylinder|Location|Attractor|Mesh|Orbit|Emitter|Interp|Distribution|Module|Dynamic|Lock|Color|Optic|Burst|Sort|LODMethod|Track|Point|Axis|View)\w*|Beam\w*|ParticleSystem\w*|EDetailMode|DistributionParamMode|CylinderHeightAxis)(::Type)?$", name):
            try:
                numbers = a.layouts.enum(name)
                enums.update(numbers)
                enums.update({f"{name.removesuffix('::Type')}::{n}": v for n, v in numbers.items()})
            except Unanswered:
                pass
    rows = []
    for kind in sorted(kinds):
        at = made.new(f"U{kind}")
        held = [f"{n}={v:.9g}" for n, v in values(a, at, f"U{kind}")]
        rows.append(f"{kind} {' '.join(held)}".strip())
    known = [f"{n} {enums[n]}" for n in sorted(choices) if n in enums]
    # What is left has to be names people gave things.
    named = {f"{kind}.{field}" for n, w in choices.items() if n not in enums for kind, field in w}
    print(f"{len(rows)} classes, {len(known)} choices; taken for names: {' '.join(sorted(named))}")
    text = '''/// What each of ARK's particle classes holds before its cooked file changes anything, and the numbers behind the choices those
/// files spell as names. Written by `client-answers/particle_defaults.py` from ARK's own constructors and symbols: never by hand.
namespace blood_ark_client

/// A class a line: its name, then every field its constructor leaves with something in it.
/// @derived ShooterGame.exe, the constructor of each class named
const PARTICLE_DEFAULTS: str = """
''' + "\n".join(rows) + '''
"""

/// @derived ShooterGame.pdb, the enums of the particle classes
const PARTICLE_CHOICES: str = """
''' + "\n".join(known) + '''
"""
'''
    (HERE.parent / "blood-ark-client/particle_defaults.blood").write_text(text)
    a.layouts.save()


main()

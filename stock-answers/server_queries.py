"""Write native server methods that read their inputs directly from class settings."""

from collections import Counter
import math
import re

import tempfile
from pathlib import Path

import ark_image as image
from engine_calls import class_of, construct
from lifter_cli import ROOT, inspect_functions, snake, translate_functions
from native_program import Program
from native_questions import FAULTS
from setting_readers import candidates, touched


def member_path(layouts, owner, leaf, name):
    """Accept a nested value only if its entire path agrees with the leaf in the program."""
    bits = 0
    parts = name.split(".")
    for i, part in enumerate(parts):
        if not re.fullmatch(r"\w+", part) or not layouts.known(owner):
            return False
        layout = layouts.of(owner)[1].get(part)
        if not layout:
            return False
        at, size, bit, width, decl = layout
        bits += at * 8 + bit
        if i == len(parts) - 1:
            return (width or size * 8) == leaf.width and bits == leaf.at
        if width or "*" in decl or "[" in decl or not decl.startswith("F"):
            return False
        owner = decl.split(" ")[0]


def fields(fn, settings, expanded, registered=False):
    """Every operand must come from the class, including operands on branches not yet taken."""
    if fn.m.building or fn.m.writes or fn.calls or fn.made.reader.assumed:
        return
    if [p[0] for p in fn.params] != ["this"] + [f"arg{i}" for i in range(len(fn.m.sig.params))]:
        return
    keys = touched(fn, fn.made.reader.a.layouts, settings)
    if not keys:
        return
    names = {key.partition("::")[2] for key in keys}
    used = []
    for leaf in fn.touched.get("this", ()):
        if len(leaf.paths) != 1 or (leaf.kind not in ("bool", "i32", "f32")
                                    and not (registered and leaf.kind in ("u8", "u16", "u32"))):
            return
        name = leaf.paths[0].removeprefix(".")
        if ("this", leaf) not in fn.m.reads:
            return
        if expanded and leaf.kind == "i32" and re.fullmatch(r"\w+#num", name):
            # Only TArray::Num. A method reading the allocation or elements needs
            # its own storage and will not pass the same checks on those leaves.
            field = name.removesuffix("#num")
            offset, size, _, _, decl = fn.made.reader.a.layouts.field(fn.m.kind, field)
            if not decl.startswith("TArray<") or size != 16 or leaf.at != (offset + 8)*8:
                return
        elif registered:
            if not member_path(fn.made.reader.a.layouts, fn.m.kind, leaf, name):
                return
        elif not re.fullmatch(r"\w+", name):
            return
        if not expanded and name not in names:
            return
        used.append((leaf, name))
    return sorted(used, key=lambda pair: pair[0].at)


def queries(program, settings, expanded=False, registered=False):
    """Ask the pure-Blood `native-lifter` about every unambiguous scalar method of the listed classes."""
    cands = []
    for name in candidates(program, settings, None):
        if "#" in name:
            continue
        try:
            _, _, sig = program.body(name)
            if not sig.member or sig.result not in ("bool", "int", "float"):
                continue
            if sig.params and (not expanded or any(t not in ("bool", "float", "int") and not t.endswith("*") for t in sig.params)):
                continue
        except image.Unanswered:
            continue
        cands.append(name)
    inspected = inspect_functions(program, cands)
    for name in cands:
        row = inspected.get(name)
        if row is not None and row.ok and row.write_count == 0 and not row.calls and touched(row, program.a.layouts, settings):
            yield name


def constructors(made, members):
    """Recover missing classes and empty constructor rows for the scalar fields these bodies use."""
    a = made.reader.a
    defaults = (ROOT / "blood-ark-server/native_defaults.blood").read_text()
    known = dict(re.findall(r'^        "(\w+)" => \.Some\(\("(\w*)",', defaults, re.MULTILINE))
    empty = set(re.findall(r'^        "(\w+)" => \.Some\(\("\w*", ""\)\)', defaults, re.MULTILINE))
    a.make_new = lambda cls: construct(a, a.class_names[cls])
    physics = class_of(a, "UPhysicsSettings")
    construct(a, "UPhysicsSettings", before=lambda obj: a.set(physics, "UClass", "ClassDefaultObject", obj))
    rows, skipped = {}, {}
    for kind in sorted(a.class_flags):
        plain = kind[1:]
        if (plain in known and plain not in empty) or not a.layouts.known(kind):
            continue
        line = [kind] + [base for off, base in a.layouts.of(kind)[2] if off == 0]
        fields = {key: leaf for owner in line for key, leaf in members.get(owner, {}).items()}
        if not fields:
            continue
        # C++ has already applied the parent constructors. Keep explicit zero overrides, too.
        mark = a.mark()
        try:
            obj = construct(a, kind)
            values = []
            for key, leaf in sorted(fields.items()):
                at, size, bit, width, _ = a.layouts.field(kind, key)
                if at*8 + bit != leaf.at or (width or size*8) != leaf.width:
                    raise image.Unanswered("layout differs on subclass")
                if not all(a.filled[obj+at-image.HEAP:obj+at-image.HEAP+size]):
                    raise image.Unanswered("uninitialized " + key)
                value = a.get(obj, kind, key)
                if leaf.kind == "bool":
                    value = str(bool(value)).lower()
                elif leaf.kind == "f32" and not math.isfinite(value):
                    raise image.Unanswered("nonfinite " + key)
                t = {"bool": "BoolProperty", "i32": "IntProperty", "f32": "FloatProperty",
                     "u8": "ByteProperty", "u16": "UInt16Property", "u32": "UInt32Property"}[leaf.kind]
                values.append(f"{key}[0] {t} {value}")
            base = known.get(plain, line[1][1:] if len(line) > 1 else "")
            rows[plain] = base, "\\n".join(values)
        except FAULTS as e:
            skipped[kind] = str(e)
        finally:
            a.release(mark)
    for kind, why in skipped.items():
        print(kind, why[:100])
    print(len(rows), "constructor rows,", len(skipped), "open")
    arms = [f'        "{name}" => .Some(("{base}", "{text}"))' for name, (base, text) in sorted(rows.items())]
    return """/// Scalar settings of native classes missing a constructor row in native_defaults.
/// @derived ShooterGameServer.exe InternalConstructor and native class initializers
fn query_class(name: str) -> Option<(str, str)> {
    match name {
""" + "\n".join(arms) + """
        _ => native_class(name)
    }
}"""


def generate():
    settings = {key for line in (ROOT / "ark-server-list/stock.tsv").read_text().splitlines()
                for kind, key, why in [line.split("\t")] if kind == "setting" and not why}
    program = Program(image.Ark())
    names = sorted(queries(program, settings, expanded=True, registered=True))
    with tempfile.TemporaryDirectory(dir=image.KEEP) as tmp:
        out_dir = Path(tmp) / "queries-pkg"
        translate_functions(program, [(n, "queries") for n in names], out_dir)
        blocks = [(out_dir / "classes.blood").read_text(encoding="utf-8"),
                  (out_dir / "queries.blood").read_text(encoding="utf-8")]
    print(len(names), "methods lifted via native-lifter")
    return """/// Made by stock-answers/server_queries.py with `stock-answers/native-lifter`.
/// Each method receives the fields it reads from the native and cooked class defaults.
namespace blood_ark_server

""" + "\n\n".join(blocks) + "\n"


if __name__ == "__main__":
    (ROOT / "blood-ark-server/class_queries.blood").write_text(generate())

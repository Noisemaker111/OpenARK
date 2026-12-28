"""Write native server methods that read their inputs directly from class settings."""

from collections import Counter
import math
import re

from engine_calls import class_of, construct
from native_questions import FAULTS
from native_blood import Made, Program, Reader, ROOT, image, package, snake
from setting_readers import candidates, touched


def fields(fn, settings, expanded):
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
        if leaf.kind not in ("bool", "i32", "f32") or len(leaf.paths) != 1:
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
        elif not re.fullmatch(r"\w+", name):
            return
        if not expanded and name not in names:
            return
        used.append((leaf, name))
    return sorted(used, key=lambda pair: pair[0].at)


def queries(program, settings, expanded=False):
    """Ask the shared reader about every unambiguous scalar method of the listed classes."""
    reader = Reader(program)
    made = Made(reader)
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
        made.add(name)
        if name not in made.why and fields(made.functions[-1], settings, expanded):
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
                t = {"bool": "BoolProperty", "i32": "IntProperty", "f32": "FloatProperty"}[leaf.kind]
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
    names = sorted(queries(program, settings, expanded=True))
    methods = Counter(snake(n.rsplit("::", 1)[-1]) for n in names)
    # Emit only the classes and fields needed by these methods.
    made = Made(Reader(program))
    adapters, cases, members = [], [], {}
    for name in names:
        made.add(name)
        if name in made.why:
            raise ValueError(name + ": " + made.why[name])
        fn = made.functions[-1]
        used = fields(fn, settings, expanded=True)
        if not used:
            raise ValueError("changed inputs of " + name)
        args = []
        for leaf, key in used:
            if key.endswith("#num"):
                args.append(f'{made.field(fn.m.kind, leaf)}: s.count_items("{key.removesuffix("#num")}")')
                continue
            members.setdefault(fn.m.kind, {})[key] = leaf
            read = {"bool": "on", "f32": "number", "i32": "whole"}[leaf.kind]
            args.append(f'{made.field(fn.m.kind, leaf)}: s.{read}("{key}")')
        method = fn.method
        # Distinguish methods of the same name on different classes.
        entry = method if methods[method] == 1 else snake(fn.owner[1:]) + "_" + method
        parameters = fn.params[1:]
        typed = "".join(f", {var}: {kind}" for _, var, kind, _ in parameters)
        given = ", ".join(var for _, var, _, _ in parameters)
        adapters.append(f'fn ClassSettings.{entry}(s: ClassSettings{typed}) -> {fn.gives} {{\n'
                        f'    let own = {fn.owner} {{ {", ".join(args)} }}\n'
                        f'    own.{method}({given})\n}}')
        out = {"bool": "Flag", "f32": "Number", "i32": "Whole"}[fn.gives]
        checks = [f's.is_a("{fn.m.kind[1:]}")', f'args.len() == {len(parameters)}u64']
        for i, (_, var, kind, _) in enumerate(parameters):
            variant = {"bool": "Bool", "f32": "Float", "i32": "Int32", "u64": "UInt64"}[kind]
            checks.append(f'args[{i}] is .{variant} {{ v: {var} }}')
        cases.append(f'        "{name}" => if {" && ".join(checks)} {{ .Some(.{out} {{ v: s.{entry}({given}) }}) }} else {{ .None }}')
    if not cases:
        raise ValueError("no methods supported by the native class table")
    files = package(made, {"queries": made.functions})
    blocks = [files[key].split("namespace blood_ark_functions\n", 1)[1].strip()
              for key in ("classes.blood", "queries.blood")]
    blocks.append(constructors(made, members))
    blocks.extend(adapters)
    blocks.append("""/// Evaluate a specific native body on the settings of a class derived from its owner.
/// @derived ShooterGameServer.pdb UObject::IsA and the methods above
pub fn ClassSettings.query(s: ClassSettings, function: str) -> Option<Setting> {
    s.query_with(function, [])
}

/// Pointer arguments are native identities. No method may read through them.
/// @derived ShooterGameServer.pdb named class member signatures
pub fn ClassSettings.query_with(s: ClassSettings, function: str, args: Vec<RepPropValue>) -> Option<Setting> {
    match function {
""" + "\n".join(cases) + """
        _ => .None
    }
}""")
    print(len(names), "methods on", len(made.types), "classes")
    return """/// Made by stock-answers/server_queries.py with the shared machine-code reader.
/// Each method receives the fields it reads from the native and cooked class defaults.
namespace blood_ark_server

""" + "\n\n".join(blocks) + "\n"


if __name__ == "__main__":
    (ROOT / "blood-ark-server/class_queries.blood").write_text(generate())

"""Compare a whole table of setting readers at native, cooked and changed values."""
import argparse
from collections import Counter
import csv
from dataclasses import dataclass
import re
import struct
import tempfile
from pathlib import Path

import cooked
import engine_calls
import ark_image as image
from lifter_cli import inspect_functions, run_generated_package, translate_functions
from native_program import Program
from native_questions import FAULTS
from registry import text_functions
from setting_readers import inputs


def subjects(content, package):
    """The class, native subobjects and components added by the construction script."""
    values = content.defaults(package)
    yield "", content.native(package), values
    parts = {}
    for parent in reversed(content.chain(package)):
        for e in content.packages[parent]["exports"]:
            if not e["default"] and e["outer"].startswith("Default__"):
                key = e["name"], e["class"]
                cooked.Cooked._lay(parts.setdefault(key, {}), e["props"])
    for (name, kind), values in parts.items():
        yield name, kind, values
    # Walk only the nodes reached from the roots. A template left in the file need
    # not be constructed. A Blueprint component class needs its own defaults too.
    seen = {name for name, _ in parts}
    for part in content.parts(package).values():
        if part["added"] and not part["class"].endswith("_C"):
            seen.add(part["template"])
            yield part["template"], part["class"], part["values"]
    # Also include BlueprintGeneratedClass ComponentTemplates (created by AddComponent nodes).
    templates = {}
    for parent in reversed(content.chain(package)):
        for tmpl in content.packages[parent].get("templates", ()):
            if tmpl["name"] not in seen and not tmpl["class"].endswith("_C"):
                key = tmpl["name"], tmpl["class"]
                cooked.Cooked._lay(templates.setdefault(key, {}), tmpl["props"])
    for (name, kind), values in templates.items():
        yield name, kind, values


def compatible(a, kind, base):
    for prefix in ("A", "U"):
        cls = prefix + kind
        if cls == base or a.layouts.known(cls) and (0, base) in a.layouts.of(cls)[2]:
            return cls


@dataclass(frozen=True)
class _Leaf:
    at: int
    width: int
    kind: str


def targets(fn, kind, setting, props, layouts, a=None, identity=None):
    """Only vary a leaf that is both used in Blood and set by this cooked class."""
    owner, _, field = setting.partition("::")
    if owner != kind and (0, owner) not in layouts.of(kind)[2]:
        raise image.Unanswered("setting is not on the receiver")
    if layouts.field(owner, field) != layouts.field(kind, field):
        raise image.Unanswered("different field on subclass")
    paths = {}
    for path, lkind in fn.reads:
        if identity == "asset" and lkind == "obj" and path.startswith("." + field + "."):
            member = path[len(field) + 2:]
            row = props[field, 0]["value"]
            if not isinstance(row, dict) or member not in row:
                continue
            offset, _, _, _, decl = layouts.field(kind, field)
            base = decl.split()[0]
            at, size, _, _, member_type = layouts.field(base, member)
            if not member_type.startswith("U") or "*" not in member_type or size != 8:
                raise image.Unanswered("asset member does not match symbols")
            ref = row[member]
            if isinstance(ref, str) and cooked.asset_package(ref):
                paths[path] = (offset, base, member, _Leaf((offset + at) * 8, 64, lkind), cooked.asset(a, ref))
            continue
        if identity == "name" and lkind == "name" and path.startswith("." + field + "."):
            member = path[len(field) + 2:]
            row = props[field, 0]["value"]
            if not isinstance(row, dict) or member not in row:
                continue
            offset, _, _, _, decl = layouts.field(kind, field)
            base = decl.split()[0]
            at, size, _, _, member_type = layouts.field(base, member)
            if not member_type.startswith("FName ") or size != 8:
                raise image.Unanswered("name member does not match symbols")
            ref = row[member]
            if isinstance(ref, str) and ref and ref != "None":
                paths[path] = (offset, base, member, _Leaf((offset + at) * 8, 64, lkind),
                               int.from_bytes(engine_calls.name_bytes(a, ref), "little"))
            continue
        if identity in ("asset", "name", "class") and path == "." + field + (".Class" if identity == "class" else ""):
            at, size, _, _, decl = layouts.field(kind, field)
            value = props[field, 0]["value"]
            if size != 8:
                raise image.Unanswered("identity does not match symbols")
            leaf = _Leaf(at * 8, 64, lkind)
            if identity == "asset" and value is None:
                paths[path] = (0, kind, field, leaf, 0)
                continue
            if not isinstance(value, str):
                raise image.Unanswered("identity does not match symbols")
            if not value or value == "None":
                raise image.Unanswered("empty reference or name")
            if identity == "name":
                value = int.from_bytes(engine_calls.name_bytes(a, value), "little")
            elif identity == "class":
                value = a.blueprint_class(cooked.class_package(value) or value)
            else:
                if not cooked.asset_package(value):
                    raise image.Unanswered("asset has no package identity")
                value = cooked.asset(a, value)
            paths[path] = (0, kind, field, leaf, value)
            continue
        if path == "." + field + "#num" and lkind == "i32":
            at, size, _, _, decl = layouts.field(kind, field)
            value = props[field, 0]["value"]
            if size != 16 or not decl.startswith("TArray<") or not isinstance(value, list):
                raise image.Unanswered("array count does not match symbols")
            paths[path] = (0, kind, field, _Leaf((at + 8) * 8, 32, lkind), len(value))
            continue
        parts = path.lstrip(".").split(".")
        if parts[0] != field or lkind not in ("bool", "i8", "i16", "i32", "i64",
                                              "u8", "u16", "u32", "u64", "f32", "f64"):
            continue
        value = props[field, 0]["value"]
        base, offset = kind, 0
        for name, child in zip(parts, parts[1:]):
            at, _, _, _, decl = layouts.field(base, name)
            offset += at
            base = decl.split(" ")[0]
            if not isinstance(value, dict) or child not in value:
                break
            value = value[child]
        else:
            at, size, bit, count, decl = layouts.field(base, parts[-1])
            if a and lkind == "u8" and isinstance(value, str) and decl.startswith("TEnumAsByte"):
                value = cooked._enum(a, decl, value)
            if not isinstance(value, (int, float)):
                continue
            paths[path] = (offset, base, parts[-1], _Leaf((offset + at) * 8 + bit, count or size * 8, lkind), value)
    if not paths:
        raise image.Unanswered("no supported numeric input in " + props[field, 0]["type"])
    return paths


def receiver(ask, objects, kind):
    """Keep a pristine native object and its subobjects outside the per-question arena."""
    if kind not in objects:
        a = ask.a
        mark = a.mark()
        ask.budget = 500000
        try:
            obj = ask.make(kind)
            objects[kind] = obj, a.keep(mark[0])
        except FAULTS:
            a.release(mark)
            raise
    return objects[kind]


def retained_component(a, obj, kind, name, index, value):
    """Check that the export names this exact constructor-owned component."""
    match = re.fullmatch(r"(\S+) \((\w+)\)", value) if isinstance(value, str) else None
    offset, size, *_, decl = a.layouts.field(kind, name)
    if not match or index or size != 8 or not ("*" in decl or decl.startswith("TSubobjectPtr<")):
        return False
    ptr = a.u64(obj + offset)
    actual = next((cls for start, _, cls, _ in reversed(a.objects) if start == ptr), None)
    if not actual or actual != "U" + match[2] or not a.classes.get(actual):
        return False
    return (a.get(ptr, actual, "Outer") == obj and a.get(ptr, actual, "Class") == a.classes[actual]
            and engine_calls.name_said(a, ptr + a.layouts.field(actual, "Name")[0]) == match[1])


def setting_asker(a, content):
    """Trace pre-existing object fields and resolve cooked parent classes for every trial."""
    from setting_links import LinkedAsk, LinkedClasses
    text_functions(a)
    a.built_parts = re.compile(r"U(Shooter|Primal)?\w*(Movement|StatusComponent|InventoryComponent|SkeletalMeshComponent|SceneComponent|CapsuleComponent)")
    a.native_registry = LinkedClasses(a, content)
    a.blueprint_class = a.native_registry.link
    engine_calls.name_index(a, "None")
    # Build the program after the registry has installed its entry points.
    ask = LinkedAsk(Program(a))
    ask.linked = True
    return ask


def ask_one(ask, objects, fn, kind, props, setting, arguments=None, state=(), include_unread=False, alternate=None, selected=None,
            backed=False, scalar=None, identity=None, cached_default=None, skip_unread_changed=False):
    """Keep arguments fixed. Each trial changes only one leaf, even for flags sharing a byte."""
    a = ask.a
    paths = targets(fn, kind, setting, props, a.layouts, a, identity)
    if selected is not None:
        paths = {selected: paths[selected]}
    obj, restore = receiver(ask, objects, kind)
    mark = a.mark()
    saved = ask.kind, ask.obj
    ask.temporary = True
    try:
        ask.budget = 30000
        ask.kind = kind
        ask.obj = obj
        args = ask.prepare()
        if backed:
            args = ask.pointers(args, optional=True)
        if scalar is not None:
            index, bits = scalar
            args[index] = bits
        if arguments is not None:
            if len(arguments) != len(args):
                raise ValueError("wrong argument count")
            args = list(arguments)
        default = cached_default if cached_default is not None else ask.run(args)[:2]
        inputs = {path.lstrip(".").partition(".")[0].partition("#")[0] for path, _ in fn.reads}
        for (name, index), prop in props.items():
            if name in inputs:
                try:
                    cooked.put(a, ask.obj, kind, name, index, prop["value"])
                except cooked.KeepPart:
                    if not retained_component(a, ask.obj, kind, name, index, prop["value"]):
                        raise image.Unanswered(f"unverified constructor component {kind}.{name}")
                except (TypeError, AttributeError) as e:
                    raise image.Unanswered(f"cannot load {kind}.{name}: {e}") from e
        # The caller sees an asset's package and export, never an emulator
        # address. An indirect read of its contents still needs its own data.
        from script_questions import quoted
        for (field, index), prop in props.items():
            if index or field not in inputs:
                continue
            value = prop["value"]
            refs = [(ask.obj, kind, field, value)]
            if isinstance(value, dict):
                at, _, _, _, decl = a.layouts.field(kind, field)
                base = decl.split()[0]
                refs = [(ask.obj + at, base, child, ref) for child, ref in value.items()
                        if a.layouts.known(base) and child in a.layouts.of(base)[1]]
            for position, owner, name, ref in refs:
                if not isinstance(ref, str) or not cooked.asset_package(ref):
                    continue
                if (addr := a.assets.get(ref)) and a.get(position, owner, name) == addr:
                    ask.roots[addr] = "asset " + quoted(ref.split("'")[1])
        for ref, addr in a.assets.items():
            if addr not in ask.roots and isinstance(ref, str) and cooked.asset_package(ref):
                ask.roots[addr] = "asset " + quoted(ref.split("'")[1])
        for field, v in state:
            member = "." + field
            if member in paths:
                raise ValueError("not an independent receiver input")
            obj, base = ask.obj, kind
            parts = field.split(".")
            for name in parts[:-1]:
                at, _, _, _, decl = a.layouts.field(base, name)
                obj += at
                base = decl.split(" ")[0]
            if isinstance(v, tuple) and len(v) == 2 and v[0] == "weak":
                at, size, _, _, decl = a.layouts.field(base, parts[-1])
                if not decl.startswith("TWeakObjectPtr<") or size != 8:
                    raise image.Unanswered(f"not a weak pointer field {base}.{parts[-1]}")
                if v[1] == "valid":
                    m_tgt = re.match(r"TWeakObjectPtr<([A-Za-z0-9_]+)\s*[,>]", decl)
                    if not m_tgt:
                        raise image.Unanswered(f"cannot parse weak target {decl}")
                    target_cls = m_tgt.group(1)
                    if target_cls not in objects:
                        mark_w = a.mark()
                        saved_budget = ask.budget
                        ask.budget = 500000
                        try:
                            wobj = ask.make(target_cls)
                            objects[target_cls] = wobj, a.keep(mark_w[0])
                        except FAULTS:
                            a.release(mark_w)
                            raise
                        finally:
                            ask.budget = saved_budget
                    wobj, _ = objects[target_cls]
                    raw_weak = engine_calls.weak(a, wobj)
                    a.write(obj + at, raw_weak)
                else:
                    a.write(obj + at, struct.pack("<ii", -1, 0))
            else:
                a.set(obj, base, parts[-1], v)
        original = ask.run(args)[:2]
        reads = ask.reads
        for path, (offset, base, name, leaf, value) in sorted(paths.items()):
            start = ask.obj*8 + leaf.at
            read = any(p*8 < start + leaf.width and start < (p+n)*8 for p, n in reads)
            if not read and not include_unread:
                yield path, None, "cooked branch did not read the setting"
                continue
            if not read and skip_unread_changed:
                yield path, (default, original, original), "unread"
                continue
            obj = ask.obj + offset
            array = path.endswith("#num")
            if array:
                address = obj + a.layouts.field(base, name)[0]
                header = a.read(address, 16)
                before = a.u32(address + 8)
            else:
                before = a.get(obj, base, name)
            if leaf.kind == "f32":
                value = struct.unpack("<f", struct.pack("<f", value))[0]
            if before != value:
                yield path, None, "cooked value did not reach the receiver"
                continue
            try:
                if array:
                    if not before and not alternate:
                        raise image.Unanswered("no populated class array to compare")
                    cooked.put(a, obj, base, name, 0, alternate if not before else [])
                elif identity == "asset" and not before:
                    if not alternate or not cooked.asset_package(alternate):
                        raise image.Unanswered("no populated asset on another class")
                    addr = cooked.asset(a, alternate)
                    ask.roots[addr] = "asset " + quoted(alternate.split("'")[1])
                    a.set(obj, base, name, addr)
                else:
                    a.set(obj, base, name, int(not before))
                changed = ask.run(args)[:2]
                if not read and original[1] != changed[1]:
                    raise image.Unanswered("changed result without an observed read")
                if read and original[0] == changed[0]:
                    raise image.Unanswered("no distinct changed input")
                yield path, (default, original, changed), "" if read else "unread"
            except FAULTS as e:
                yield path, None, str(e)
            finally:
                if array:
                    a.write(address, header)
                else:
                    a.set(obj, base, name, before)
    finally:
        ask.kind, ask.obj = saved
        ask.temporary = False
        restore()
        a.release(mark)


def compare(table, rank, report):
    packages, _ = inputs(table)
    with rank.open() as source:
        wanted = {}
        for row in csv.DictReader(source, delimiter="\t"):
            key, settings = row["function"], row["inputs"].split()
            if key in wanted or not settings or any(k not in packages for k in settings):
                raise ValueError("inconsistent ranking for " + key)
            wanted[key] = settings
    content = cooked.Cooked()
    content.read(sorted({pkg for keys in wanted.values() for key in keys for pkg in packages[key]}))
    a = image.Ark()
    program = Program(a)
    inspected = inspect_functions(program, list(wanted))
    ask = setting_asker(a, content)
    objects = {}
    attempts, cases, stops = [], [], []
    for key, settings in wanted.items():
        name, _, variant = key.partition("#")
        try:
            row = inspected.get(key)
            if row is None:
                raise image.Unanswered("no body in the server symbols")
            if not row.ok:
                raise image.Unanswered(row.reason)
            ask.ask(name, int(variant) if variant else None)
        except FAULTS as e:
            stops.extend((key, setting, path, "", "", str(e)) for setting in settings for path in sorted(packages[setting]))
            continue
        for setting in settings:
            field = setting.partition("::")[2]
            for path in sorted(packages[setting]):
                try:
                    receivers = [(part, kind, props) for part, cls, props in subjects(content, path)
                                 if (field, 0) in props and (kind := compatible(a, cls, row.this_class))]
                    if not receivers:
                        raise image.Unanswered("no matching receiver with this property")
                except FAULTS as e:
                    stops.append((key, setting, path, "", "", str(e)))
                    continue
                for part, kind, props in receivers:
                    case = key, setting, path, part
                    try:
                        for leaf, samples, why in ask_one(ask, objects, row, kind, props, setting):
                            if samples is None:
                                stops.append((*case, leaf, why))
                                continue
                            cases.append((*case, leaf))
                            attempts.extend((name, given, effect) for given, effect in samples)
                    except FAULTS as e:
                        stops.append((*case, "", str(e)))
    if not attempts:
        raise image.Unanswered("no complete questions: " + str(stops[:3]))
    with tempfile.TemporaryDirectory(dir=image.KEEP) as tmp:
        out_dir = Path(tmp) / "settings-pkg"
        translate_functions(program, [(k, "settings") for k in wanted], out_dir)
        answers = run_generated_package(out_dir, [(name, given) for name, given, _ in attempts])
    if len(answers) != len(attempts):
        raise image.Unanswered("wrong response count")
    counts = Counter()
    with report.open("w") as out:
        print("function\tsetting\tpackage\tpart\tmember\tresult\treason", file=out)
        for i, case in enumerate(cases):
            start = 3*i
            different = [label for j, label in enumerate(("default", "cooked", "changed"))
                         if answers[start+j] != attempts[start+j][2]]
            status = "differ" if different else ("same" if answers[start+1] != answers[start+2] else "no effect")
            counts[status] += 1
            print(*case, status, ",".join(different), sep="\t", file=out)
        for *who, why in stops:
            print(*who, "open", " ".join(why.split()), sep="\t", file=out)
    print(len(attempts), "questions", dict(counts), len(stops), "open")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("table", "rank", "report"):
        parser.add_argument(arg, type=Path)
    args = parser.parse_args()
    compare(args.table, args.rank, args.report)

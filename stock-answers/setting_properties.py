"""Build one private property table from server registration, symbols and native constructors."""
import argparse
from collections import Counter, defaultdict
import csv
from pathlib import Path
import re

import ark_image as image
from engine_calls import class_of, construct
from native_questions import FAULTS
from registry import Registry
from script_questions import Teller, World
from setting_readers import inputs

# ShooterGameServer.exe UObject::LoadConfig, while walking PropertyLink.
CONFIG, GLOBAL_CONFIG, SKIP_CONFIG = 1 << 14, 1 << 18, 1 << 35
DEPRECATED = 1 << 29
CLASS_CONFIG, PER_OBJECT = 1 << 2, 1 << 10


def registered():
    """Store names and scalar layout facts only. The registration heap dies here."""
    r = Registry()
    a = r.a
    result = {}
    for owner, cls in r.all_classes().items():
        config = r.text(a.u32(cls + a.layouts.field("UClass", "ClassConfigName")[0]))
        section = r.name(a.get(cls, "UClass", "Outer")) + "." + r.name(cls)
        flags = a.get(cls, "UClass", "ClassFlags")
        for prop in r.fields(cls):
            kind = r.kind(prop)
            if not kind.endswith("Property"):
                continue
            name = owner + "::" + r.name(prop)
            if name.lower() in result:
                raise ValueError("duplicate property " + name)
            data = {key: a.get(prop, "UProperty", key) for key in
                    ("PropertyFlags", "Offset_Internal", "ArrayDim", "ElementSize")}
            if kind == "BoolProperty":
                data.update({key: a.get(prop, "UBoolProperty", key) for key in ("ByteOffset", "FieldMask")})
            data.update(name=name, kind=kind, section=section, config=config, flags=flags)
            result[name.lower()] = data
    return result


def ini(p):
    """The declaring class's default section. Derived classes can have another."""
    bits = p["PropertyFlags"]
    if not (p["flags"] & CLASS_CONFIG and bits & CONFIG) or bits & SKIP_CONFIG:
        return "", "", ""
    scope = "global" if bits & GLOBAL_CONFIG else "class"
    if p["flags"] & PER_OBJECT:
        scope += " or per object"
    return p["config"], p["section"], scope


def checked_field(layouts, owner, prop):
    """Reconcile a reflected FName and byte mask with a unique field from the PDB."""
    name = prop["name"].partition("::")[2].lower()
    if prop["PropertyFlags"] & DEPRECATED:
        name += "_deprecated"
    matches = [(n, f) for n, f in layouts.of(owner)[1].items() if n.lower() == name]
    if len(matches) != 1:
        raise image.Unanswered("no unique field in symbols")
    field, layout = matches[0]
    offset, size, bit, count, decl = layout
    if count:
        if (prop["kind"] != "BoolProperty" or count != 1 or offset + bit//8 != prop["Offset_Internal"] + prop["ByteOffset"]
                or 1 << (bit % 8) != prop["FieldMask"]):
            raise image.Unanswered("flag position differs from registration")
    else:
        row = re.search(r"\[(\d+)\]$", decl)
        if (offset != prop["Offset_Internal"] or size != prop["ElementSize"] * prop["ArrayDim"]
                or (int(row[1]) if row else 1) != prop["ArrayDim"]):
            raise image.Unanswered("offset or extent differs from registration")
    return field, layout


def table(pairs, props):
    names = defaultdict(dict)
    for key in pairs:
        owner, _, field = key.partition("::")
        if field.lower() in names[owner]:
            raise ValueError("ambiguous setting " + key)
        names[owner][field.lower()] = key
    for p in props.values():
        if ini(p)[2]:
            owner, _, field = p["name"].partition("::")
            names[owner].setdefault(field.lower(), p["name"])
    world = World()
    a, tell = world.ark, Teller(world)
    a.make_new, a.is_actor = world.new, world.is_actor
    physics = class_of(a, "UPhysicsSettings")
    construct(a, "UPhysicsSettings", before=lambda obj: a.set(physics, "UClass", "ClassDefaultObject", obj))
    for owner, group in sorted(names.items()):
        mark = a.mark()
        try:
            try:
                obj = construct(a, owner)
            except FAULTS as e:
                obj, reason = None, str(e)
            for key in sorted(group.values()):
                prop = props.get(key.lower())
                typed, symbol, default, why = "", "", "", ""
                if prop:
                    typed = prop["kind"]
                try:
                    if not prop:
                        raise image.Unanswered("not a registered class property")
                    symbol, field = checked_field(a.layouts, owner, prop)
                    if obj is None:
                        raise image.Unanswered("constructor: " + reason)
                    if typed == "ByteProperty" and prop["ArrayDim"] == 1:
                        # CodeView may use the enum's own name instead of TEnumAsByte.
                        default = tell.typed("unsigned char", obj + field[0], field[1])
                    elif typed == "MulticastDelegateProperty" and prop["ArrayDim"] == 1:
                        default = tell.typed("TArray<FScriptDelegate,TSizedDefaultAllocator<32> >", obj + field[0], field[1])
                    else:
                        default = tell.field(obj, field)
                    if "?" in default:
                        raise image.Unanswered("incomplete constructor value")
                except FAULTS as e:
                    default, why = "", " ".join(str(e).split())
                yield (key, len(pairs.get(key, ())), prop["name"] if prop else "", symbol, typed, default,
                       *(ini(prop) if prop else ("", "", "")), why)
        finally:
            a.release(mark)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inputs", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    pairs, _ = inputs(args.inputs)
    props = image.cached("server-setting-properties", registered)
    counts = Counter()
    with args.output.open("w") as out:
        rows = csv.writer(out, delimiter="\t", lineterminator="\n")
        rows.writerow(("setting", "packages", "registered", "symbol", "type", "default", "ini", "section", "scope", "open"))
        for row in table(pairs, props):
            rows.writerow(row)
            counts["cooked" if row[1] else "config only"] += 1
            counts["both"] += bool(row[1] and row[8])
            counts["registered"] += bool(row[2])
            counts["defaults"] += bool(row[5])
    print(dict(counts))


if __name__ == "__main__":
    main()

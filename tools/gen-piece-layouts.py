"""Generate Blood wire fields from the offline server's property registrations.

Run in the stock-answers environment. No sender answers are read. The layout is
the union of registered fields, with class-specific values supplied by Blood.
"""
from collections import defaultdict
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "stock-answers"))
from lifetime_classes import Lifetime, classes
from replicated_values import Registry, Replication
import cooked


def wire_type(r, prop):
    a = r.a
    kind = r.kind(prop).removesuffix("Property")
    if kind == "Byte":
        enum = a.get(prop, "UByteProperty", "Enum")
        if enum:
            count = a.i32(enum + a.layouts.field("UEnum", "Names")[0] + 8)
            return f".Enum {{ max_value: {count}u32 }}"
    if kind == "Array":
        inner = wire_type(r, a.get(prop, "UArrayProperty", "Inner"))
        if inner not in (".Object", ".UInt32", ".Bool"):
            raise ValueError("unsupported array of " + inner)
        return ".DynamicArray { elem: " + inner + " }"
    if kind == "Struct":
        kind = r.name(a.get(prop, "UStructProperty", "Struct"))
    return "." + {"Class": "Object", "WeakObject": "Object", "Int": "Int32"}.get(kind, kind)


def switches(body, registered, samples):
    """Flip each flag read by the lifetime function on an enabled receiver.
    Accept a conjunction only if it predicts every cooked class and the CDO.
    """
    a = body.a
    guards = []
    props = next(props for props, active in samples if registered in active)
    body.load(props)
    for name, (at, _, bit, width, _) in sorted(body.fields.items()):
        if width != 1 or not any(lo <= at + bit//8 < lo + n for lo, n in body.reads):
            continue
        before = a.get(body.obj, body.kind, name)
        a.set(body.obj, body.kind, name, int(not before))
        after = body.ask()
        a.set(body.obj, body.kind, name, before)
        if registered not in after:
            guards.append((name, bool(before)))
    a.write(body.obj, body.original)
    tests = [(name, required, bool(a.get(body.obj, body.kind, name))) for name, required in guards]
    return tests


def fields():
    r = Registry()
    a = r.a
    names = {v: k.removeprefix("COND_") for k, v in a.layouts.enum("ELifetimeCondition").items()}
    content = cooked.Cooked()
    kinds = {kind for line in (ROOT / "ark-server-list/content.tsv").read_text().splitlines()
             if line.startswith("structure\t") for _, _, kind, _, why, _ in [line.split("\t")]
             if not why and (kind == "APrimalStructure" or (0, "APrimalStructure") in a.layouts.of(kind)[2])}
    # The common layout writes its own defaults and flattened structs. Only
    # emit additional native container fields after those handles.
    common = (ROOT / "blood-ark-server/stock_structures.blood").read_text().split("fn piece_layout(")[0]
    last_container = max(map(int, re.findall(r"l\.add\((\d+)u16,", common)))
    observed = defaultdict(dict)
    extensions = {}
    containers = []
    for kind in sorted(kinds | {"ADroppedItemEgg"}):
        chain = [kind] + [base for off, base in a.layouts.of(kind)[2] if not off]
        owner = next(n for n in chain if n + "::GetLifetimeReplicatedProps" in a.by_name)
        body = Lifetime(a, kind, owner)
        try:
            active = set(body.native)
            samples = [({}, body.native)]
            if kind in kinds:
                for _, props in classes(content, kind):
                    samples.append((props, body.load(props)))
                    active.update(samples[-1][1])
        finally:
            body.close()
        a.write(body.obj, body.original)
        layout = Replication(r, kind, None, body.obj)
        if "APrimalStructureItemContainer" in chain:
            containers.extend((kind, props, active_set) for props, active_set in samples)
        for i, c in sorted(active):
            parent = layout.parents[i]
            p = a.get(parent, "FRepParentCmd", "Property")
            base = r.name(a.get(p, "UObject", "Outer"))
            if "A" + base not in kinds | {"ADroppedItemEgg"}:
                continue
            # The two common bases also carry flattened structs and custom
            # defaults. Their own table handles those. BedID is registered
            # by descendants even though it belongs to the base class.
            if base == "PrimalStructure" and r.name(p) != "BedID":
                continue
            start = a.get(parent, "FRepParentCmd", "CmdStart")
            handle = a.get(layout.commands[start], "FRepLayoutCmd", "RelativeHandle")
            if base == "PrimalStructureItemContainer" and handle <= last_container:
                continue
            if a.get(p, "UProperty", "ArrayDim") != 1:
                raise ValueError("fixed array " + r.name(p))
            row = r.name(p), wire_type(r, p), names[c]
            if base == "PrimalStructureItemContainer":
                if base == kind[1:]:
                    extensions[handle] = row, switches(body, (i, c), samples), (i, c)
                elif handle not in extensions or extensions[handle][0] != row:
                    raise ValueError(f"unresolved container extension {kind} {handle}")
                continue
            if observed[base].setdefault(handle, row) != row:
                raise ValueError(f"inconsistent registration {base} {handle}")
    # An inherited lifetime index must obey the same rule on derived
    # receivers, including classes where every package suppresses it.
    for (field, _, _), tests, registered in extensions.values():
        for kind, props, active in containers:
            enabled = all(bool(props.get((name, 0), {}).get("value", default)) == required
                          for name, required, default in tests)
            if enabled != (registered in active):
                raise ValueError(f"lifetime predicate differs for {kind} {field}")
    return observed, extensions


def main():
    out = ['''/// Generated by tools/gen-piece-layouts.py from the server's native registrations.
namespace blood_ark_server

/// @derived ShooterGameServer.pdb FRepLayout::InitFromObjectClass, GetLifetimeReplicatedProps
fn add_piece_fields(mut l: RepLayout, native: str) {
    match native {''']
    observed, extensions = fields()
    for base, rows in sorted(observed.items()):
        out.append(f'        "{base}" => {{')
        for handle, (name, ty, condition) in sorted(rows.items()):
            out.append(f'            l.add({handle}u16, "{name}", {ty}, .{condition})')
        out.append("        }")
    out.extend(["        _ => {}", "    }", "}", ""])
    out.extend(["/// @derived ShooterGameServer.pdb APrimalStructureItemContainer::GetLifetimeReplicatedProps",
                "fn add_container_extensions(mut l: RepLayout, chain: Vec<ChainLink>) {"])
    for handle, ((name, ty, condition), tests, _) in sorted(extensions.items()):
        checks = [f'{"" if required else "!"}chain_bool(chain, "{field}", {str(default).lower()})'
                  for field, required, default in tests]
        line = f'l.add({handle}u16, "{name}", {ty}, .{condition})'
        out.append("    " + ("if " + " && ".join(checks) + " { " + line + " }" if checks else line))
    out.extend(["}", ""])
    # Keep the catalog usable before the world has loaded its classes.
    server = ROOT / "blood-ark-server"
    packages = {p for name in ("structures.blood", "station_items.blood", "player_beds.blood")
                for p in re.findall(r'blueprint_path: "(/Game/[^."]+)\.', (server / name).read_text())}
    content = cooked.Cooked()
    content.read(sorted(packages))
    by_base = defaultdict(list)
    for path in sorted(packages):
        content.all_here(path)
        base = content.native(path)
        if not base:
            raise ValueError(path)
        by_base[base].append(path)
    out.extend(["/// @derived ShooterGame/Content BlueprintGeneratedClass SuperStruct",
                "fn catalog_piece_base(package: str) -> str {", "    match package {"])
    for base, paths in sorted(by_base.items()):
        out.append("        " + "\n        | ".join(f'"{p}"' for p in paths) + f' => "{base}"')
    out.extend(['        _ => ""', "    }", "}", ""])
    (ROOT / "blood-ark-server/piece_fields.blood").write_text("\n".join(out))


if __name__ == "__main__":
    main()

"""Generate native save bindings from the server's own UProperty registrations."""
from collections import defaultdict
from pathlib import Path

import ark_image as image
from setting_properties import checked_field, registered

ROOT = Path(__file__).resolve().parents[1]
NET, SAVE_GAME = 0x20, 0x01000000
TARGET = ROOT / "blood-ark-server/saved_replication.blood"
SCALARS = {"Bool", "Double", "Float", "Int", "UInt32", "UInt64", "Int16", "Int8", "UInt16", "Int64"}


def fields():
    a = image.Ark()
    props = image.cached("server-setting-properties", registered)
    roots = ("APrimalDinoCharacter", "APrimalStructure")
    ancestors = {kind for root in roots for offset, kind in a.layouts.of(root)[2] if not offset}
    names = defaultdict(list)
    for prop in props.values():
        base, _, name = prop["name"].partition("::")
        if prop["kind"] != "ArrayProperty" and prop["kind"].removesuffix("Property") not in SCALARS:
            continue
        if (prop["PropertyFlags"] & (NET | SAVE_GAME)) != (NET | SAVE_GAME) or prop["ArrayDim"] != 1:
            continue
        if base not in ancestors and base not in roots and not (
                a.layouts.known(base) and any((0, root) in a.layouts.of(base)[2] for root in roots)):
            continue
        member, layout = checked_field(a.layouts, base, prop)
        if prop["kind"] == "ArrayProperty" and not layout[-1].startswith("TArray<bool,"):
            continue
        if member.lower() != name.lower():
            raise ValueError(prop["name"])
        names[base[1:], prop["kind"]].append(name)
    return names


def main():
    old = TARGET.read_text()
    before, _, tail = old.partition("    // Begin reflected types\n")
    _, end, after = tail.partition("    // End reflected types\n")
    if not end:
        raise ValueError("missing generated table delimiters")
    lines = []
    for (base, kind), names in sorted(fields().items()):
        ty = kind.removesuffix("Property")
        wire = {"Int": ".Int32", "Array": ".DynamicArray { elem: .Bool }"}.get(ty, "." + ty)
        for name in sorted(names):
            lines.append(f'        ("{base}", "{name}") => .Some(("{kind}", {wire}))\n')
    if not lines:
        raise ValueError("no reflected native save fields")
    TARGET.write_text(before + "    // Begin reflected types\n" + "".join(lines) + end + after)
    print(len(lines), "saved network fields")


if __name__ == "__main__":
    main()

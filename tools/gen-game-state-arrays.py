"""Generate struct-array schemas from native FRepLayout commands, without sending any values."""
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
SERVER = ROOT / "blood-ark-server"
sys.path.insert(0, str(ROOT / "stock-answers"))
from replicated_values import Registry, Replication


def generate():
    registry = Registry()
    a = registry.a
    layout = Replication(registry, "AShooterGameState", None)
    conditions = {v: k.removeprefix("COND_") for k, v in a.layouts.enum("ELifetimeCondition").items()}
    calls = (SERVER / "stock_calls.blood").read_text()
    structs = SERVER / "stock_structs.blood"
    layouts = SERVER / "stock_layouts.blood"
    body = layouts.read_text()
    start, rest = body.split("pub fn build_game_state_layout()", 1)
    state, tail = rest.split("\n}", 1)
    variants, cases = [], []

    def scalar(prop):
        kind = registry.kind(prop).removesuffix("Property")
        if kind == "Struct":
            name = registry.name(a.get(prop, "UStructProperty", "Struct"))
            index = re.search(rf'"{name}" => .Some\((\d+u32)\)', calls)
            if not index or f"F{name}::NetSerialize" not in a.by_name:
                raise ValueError("no shared native wire schema for " + name)
            return ".Serialized { kind: .Listed { index: " + index[1] + " } }"
        if kind == "Byte" and a.get(prop, "UByteProperty", "Enum"):
            raise ValueError("enum needs its bit width")
        return "." + {"Class": "Object", "WeakObject": "Object", "Int": "Int32"}.get(kind, kind)

    def command(j, field):
        return a.get(layout.commands[j], "FRepLayoutCmd", field)

    for i in sorted(layout.eligible):
        parent = layout.parents[i]
        prop = a.get(parent, "FRepParentCmd", "Property")
        if registry.kind(prop) != "ArrayProperty":
            continue
        inner = a.get(prop, "UArrayProperty", "Inner")
        if registry.kind(inner) != "StructProperty":
            continue
        name = registry.name(prop)
        kind = registry.name(a.get(inner, "UStructProperty", "Struct"))
        first, end = (a.get(parent, "FRepParentCmd", key) for key in ("CmdStart", "CmdEnd"))
        if command(first, "EndCmd") != end or command(end - 1, "Property"):
            raise ValueError("invalid array range for " + name)
        handle = command(first, "RelativeHandle")
        condition = conditions[a.get(parent, "FRepParentCmd", "Condition")]
        fields = []
        j = first + 1
        while j < end - 1:
            q = command(j, "Property")
            if not q or command(j, "RelativeHandle") != len(fields) + 1:
                raise ValueError("unexpected inner handle for " + name)
            if registry.kind(q) == "ArrayProperty":
                nested = a.get(q, "UArrayProperty", "Inner")
                if (command(j, "EndCmd") != j + 3 or command(j + 1, "Property") != nested
                        or command(j + 2, "Property")):
                    raise ValueError("unsupported nested array " + registry.name(q))
                ty = ".DynamicArray { elem: " + scalar(nested) + " }"
                j += 3
            else:
                ty = scalar(q)
                if ty.startswith(".Serialized"):
                    raise ValueError("atomic field inside " + name)
                j += 1
            fields.append(f"            f.push({ty}) // {registry.name(q)}")
        if not fields or j != end - 1 or kind in variants:
            raise ValueError("unexpected field group for " + name)
        variants.append(kind)
        cases.extend(["        ." + kind + " => {", *fields, "        }"])
        line = f'    l.add({handle}u16, "{name}", .DynamicArray {{ elem: .Struct {{ kind: .{kind} }} }}, .{condition})'
        state, count = re.subn(rf'^    l.add\({handle}u16, "{name}", .*$', line, state, flags=re.M)
        if count != 1:
            raise ValueError(f"unmatched handle {handle} for {name}")

    def replace(text, indent, lines):
        prefix, rest = text.split(indent + "// Begin generated game-state arrays\n", 1)
        _, suffix = rest.split(indent + "// End generated game-state arrays\n", 1)
        return (prefix + indent + "// Begin generated game-state arrays\n" + "\n".join(lines) +
                "\n" + indent + "// End generated game-state arrays\n" + suffix)

    if not variants:
        raise ValueError("no game-state struct arrays")
    text = replace(structs.read_text(), "    ", ["    " + kind for kind in variants])
    structs.write_text(replace(text, "        ", cases))
    layouts.write_text(start + "pub fn build_game_state_layout()" + state + "\n}" + tail)
    print(len(variants), "game-state array schemas")


if __name__ == "__main__":
    generate()

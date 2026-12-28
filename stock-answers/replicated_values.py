"""Ask the dedicated server which changes it sends, to whom and in what order.

Run with the stock-answers virtual environment. Only the tab-separated results on stdout
are shared. The executable, symbols and emulator heap stay local.
"""
from collections import defaultdict
from pathlib import Path
import struct
import sys

import engine_calls
from ark_image import BASE, Unanswered

ROOT = Path(__file__).resolve().parents[1]
sys.path.append(str(ROOT / "client-answers"))
from registry import Registry

NUMBERS = {"Byte": "B", "UInt16": "H", "UInt32": "I", "UInt64": "Q", "Int8": "b",
           "Int16": "h", "Int": "i", "Int64": "q", "Float": "f", "Double": "d"}


def array(addr, count):
    return struct.pack("<Qii", addr, count, count)


class Replication:
    def __init__(self, registry, name):
        self.r, a = registry, registry.a
        self.a = a
        self.cls = a.call("Z_Construct_UClass_" + name)
        a.classes[name] = self.cls
        default = engine_calls.construct(a, name)
        a.set(self.cls, "UClass", "ClassDefaultObject", default)
        layout = self.layout = a.alloc(a.layouts.size("FRepLayout"), "FRepLayout")
        a.call("??0FRepLayout@@QEAA@XZ", layout)
        # Calls the class default's GetLifetimeReplicatedProps, including the parent implementations.
        a.call("FRepLayout::InitFromObjectClass", layout, self.cls)
        self.parents = list(self.rows(layout, "FRepLayout", "Parents", "FRepParentCmd"))
        self.commands = list(self.rows(layout, "FRepLayout", "Cmds", "FRepLayoutCmd"))
        self.state = a.alloc(a.layouts.size("FRepState"))
        self.flags = a.alloc(a.layouts.size("FReplicationFlags"))
        tracker = self.tracker = a.alloc(a.layouts.size("FRepChangedPropertyTracker"))
        size = a.layouts.size("FRepChangedParent")
        changed = a.alloc(len(self.parents) * size)
        a.set(tracker, "FRepChangedPropertyTracker", "Parents", array(changed, len(self.parents)))
        self.changes = list(self.rows(tracker, "FRepChangedPropertyTracker", "Parents", "FRepChangedParent"))
        for place in self.changes:
            a.set(place, "FRepChangedParent", "Active", 1)
        self.eligible = defaultdict(int)
        always = self.indices(layout, "FRepLayout", "UnconditionalLifetime")
        for flags in range(16):
            for bit, field in enumerate(("bNetOwner", "bNetInitial", "bNetSimulated", "bRepPhysics")):
                a.set(self.flags, "FReplicationFlags", field, flags >> bit & 1)
            a.call("FRepLayout::RebuildConditionalProperties", layout, self.state, tracker, self.flags)
            for index in always + self.indices(self.state, "FRepState", "ConditionalLifetime"):
                self.eligible[index] |= 1 << flags
        size = a.get(self.cls, "UClass", "PropertiesSize")
        self.live, self.shadow = a.alloc(size), a.alloc(size)
        a.set(self.state, "FRepState", "StaticBuffer", array(self.shadow, size))
        self.size = size

    def rows(self, obj, kind, field, entry):
        a = self.a
        ptr, count = struct.unpack("<Qi", a.read(obj + a.layouts.field(kind, field)[0], 12))
        step = a.layouts.size(entry) if entry else 2
        return range(ptr, ptr + count * step, step)

    def indices(self, obj, kind, field):
        return [int.from_bytes(self.a.read(p, 2), "little") for p in self.rows(obj, kind, field, None)]

    def changed(self, indices):
        a = self.a
        for i in indices:
            a.set(self.changes[i], "FRepChangedParent", "Changed", bytes(16))
        a.call("FRepLayout::CompareProperties", self.layout, self.state, self.shadow, self.live,
               self.tracker + a.layouts.field("FRepChangedPropertyTracker", "Parents")[0], self.list_of(indices))
        return {i: self.indices(self.changes[i], "FRepChangedParent", "Changed") for i in indices}

    def list_of(self, words):
        a = self.a
        at = a.alloc(16)
        data = a.alloc(2 * len(words))
        a.write(data, struct.pack(f"<{len(words)}H", *words))
        a.write(at, array(data, len(words)))
        return at

    def send(self, handles):
        a = self.a
        writer = a.alloc(a.layouts.size("FNetBitWriter"))
        a.call("??0FBitWriter@@QEAA@_J_N@Z", writer, 16384, 1)
        a.write(writer, struct.pack("<Q", BASE + a.rva("??_7FNetBitWriter@@6B@")))
        a.call("FRepLayout::SendProperties", self.layout, self.state, self.flags, self.live,
               self.cls, 0, writer, self.list_of(handles + [0]), 0, 0)
        if a.get(writer, "FNetBitWriter", "ArIsError"):
            raise Unanswered("writer failed")
        bits = a.get(writer, "FNetBitWriter", "Num")
        raw = a.read(a.u64(writer + a.layouts.field("FNetBitWriter", "Buffer")[0]), (bits + 7) // 8)
        return "".join(f"{v:08b}"[::-1] for v in raw)[:bits]

    def scalar(self, index):
        a, parent = self.a, self.parents[index]
        p = a.get(parent, "FRepParentCmd", "Property")
        kind = self.r.kind(p).removesuffix("Property")
        start = a.get(parent, "FRepParentCmd", "CmdStart")
        if start + 1 != a.get(parent, "FRepParentCmd", "CmdEnd"):
            return
        cmd = self.commands[start]
        place = self.live + a.get(cmd, "FRepLayoutCmd", "Offset")
        if kind == "Bool":
            place += a.get(p, "UBoolProperty", "ByteOffset")
            a.write(place, bytes([a.read(place, 1)[0] | a.get(p, "UBoolProperty", "ByteMask")]))
        elif kind in NUMBERS:
            a.write(place, struct.pack("<" + NUMBERS[kind], 1))
        elif kind == "Str":
            a.write(place, array(self.r.wide(self.r.name(p)), len(self.r.name(p)) + 1))
        else:
            return
        sub = a.get(parent, "FRepParentCmd", "ArrayIndex")
        owner = self.r.name(a.get(p, "UObject", "Outer"))
        return (owner, self.r.name(p), kind, sub, a.get(p, "UProperty", "ArrayDim"),
                a.get(cmd, "FRepLayoutCmd", "RelativeHandle"))

    def ask(self):
        fields = {i: x for i in self.eligible if (x := self.scalar(i))}
        if not fields:
            return
        up = self.direction(fields)
        self.a.write(self.live, bytes(self.size))
        down = self.direction(fields)
        for i in sorted(fields):
            owner, name, kind, sub, dim, handle = fields[i]
            yield owner, name, sub, dim, kind, handle, self.eligible[i], up[i], down[i]

    def direction(self, fields):
        changes = self.changed(list(fields))
        results = {}
        for i, handles in changes.items():
            if handles != [fields[i][-1]]:
                raise Unanswered(f"unexpected handles for {fields[i]}: {handles}")
            results[i] = self.send(handles)
        same = self.changed(list(fields))
        for i in fields:
            if same[i]:
                raise Unanswered(f"repeated send for {fields[i]}")
        # ReplicateProperties concatenates Changed in parent order. Check that the
        # per-field replies compose exactly into each recipient's single update.
        for flags in range(16):
            group = [i for i in sorted(fields) if self.eligible[i] & (1 << flags)]
            if not group:
                continue
            self.a.set(self.flags, "FReplicationFlags", "Value", flags)
            together = self.send([changes[i][0] for i in group])
            expected = "0" + "".join(results[i][1:-8] for i in group) + "00000000"
            if together != expected:
                raise Unanswered(f"combined update differs for connection {flags}")
        return results


def main():
    wanted = defaultdict(set)
    for line in (ROOT / "ark-server-list/stock.tsv").read_text().splitlines():
        kind, key, why = line.split("\t")
        if kind == "value" and not why:
            owner, field = key.split("::")
            wanted[owner].add(field)
    registry = Registry()
    print("# layout\tvalue\tindex\tcount\ttype\thandle\tconnections\tset\tclear")
    owners = {c[1:]: c for c in wanted}
    if len(owners) != len(wanted):
        raise Unanswered("ambiguous reflected owner")
    for name in sorted(wanted, key=lambda c: (-len(wanted[c]), c)):
        result = list(Replication(registry, name).ask())
        found = set()
        for base, field, *data in result:
            owner = owners.get(base)
            if owner and field in wanted[owner]:
                print(name, owner + "::" + field, *data, sep="\t")
                found.add(owner + "::" + field)
        print(name, len(found), file=sys.stderr, flush=True)


if __name__ == "__main__":
    main()

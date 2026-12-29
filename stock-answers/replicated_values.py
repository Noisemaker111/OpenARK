"""Ask the dedicated server which changes it sends, to whom and in what order.

Run with the stock-answers virtual environment. Only the tab-separated results on stdout
are shared. The executable, symbols and emulator heap stay local.
"""
from collections import defaultdict
from pathlib import Path
import struct
import sys

import cooked
import engine_calls
from world import make_level
from ark_image import BASE, Unanswered

ROOT = Path(__file__).resolve().parents[1]
sys.path.append(str(ROOT / "client-answers"))
from registry import Registry
from lifetime_classes import Lifetime, variants

NUMBERS = {"Byte": "B", "UInt16": "H", "UInt32": "I", "UInt64": "Q", "Int8": "b",
           "Int16": "h", "Int": "i", "Int64": "q", "Float": "f", "Double": "d"}


def array(addr, count):
    return struct.pack("<Qii", addr, count, count)


class References:
    """Give each reflected target a network ID in the server's own GUID cache.
    The update is for a peer that already knows the object, so no export bunch.
    """

    def __init__(self, registry):
        self.r, a = registry, registry.a
        self.objects = {}
        # Actor constructors can ask for their world as they become relevant.
        world = a.alloc(a.layouts.size("UWorld"), "UWorld")
        self.level = make_level(a, world)
        for at, kind in ((world, "UWorld"), (self.level, "ULevel")):
            a.write(at, struct.pack("<Q", BASE + a.table_of(kind)))
            a.set(at, kind, "Class", a.call("Z_Construct_UClass_" + kind))
            engine_calls.register(a, at)
        a.set(world, "UWorld", "PersistentLevel", self.level)
        a.classes["UNetDriver"] = a.call("Z_Construct_UClass_UNetDriver")
        driver = engine_calls.construct(a, "UNetDriver")
        a.set(driver, "UNetDriver", "World", world)
        a.set(world, "UWorld", "NetDriver", driver)
        self.cache = a.alloc(a.layouts.size("FNetGUIDCache"), "FNetGUIDCache")
        a.call("FNetGUIDCache::FNetGUIDCache", self.cache, driver)
        self.map = a.alloc(a.layouts.size("UPackageMapClient"), "UPackageMapClient")
        a.write(self.map, struct.pack("<Q", BASE + a.rva("??_7UPackageMapClient@@6B@")))
        a.set(self.map, "UPackageMapClient", "GuidCache", struct.pack("<QQ", self.cache, 0))
        self.guid = a.alloc(a.layouts.size("FNetworkGUID"))

    def resolve(self, p, kind):
        a = self.r.a
        is_class = kind == "Class"
        cls = (a.get(p, "UClassProperty", "MetaClass") if is_class else
               a.get(p, "UObjectPropertyBase", "PropertyClass"))
        if (cls, is_class) not in self.objects:
            # IsFullNameStableForNetworking dispatches on the registered outer.
            outer = a.get(cls, "UObject", "Outer")
            if outer not in self.r.packages.values():
                raise Unanswered("unregistered class package")
            if not a.u64(outer):
                a.write(outer, struct.pack("<Q", BASE + a.table_of("UPackage")))
            if is_class:
                obj = cls
            else:
                names = [prefix + self.r.name(cls) for prefix in "AU"]
                name, = [k for k in names if "Z_Construct_UClass_" + k in a.by_name
                         and a.call("Z_Construct_UClass_" + k) == cls]
                a.classes[name] = cls
                # An actor belongs to the level. For a non-actor reference use
                # the class default, constructed in its registered package.
                def prepare(at):
                    if name.startswith("A"):
                        a.set(at, "UObject", "Outer", self.level)
                    else:
                        flags = a.layouts.enum("EObjectFlags")
                        a.set(at, "UObject", "ObjectFlags", flags["RF_ClassDefaultObject"] | flags["RF_Public"])
                        a.set(at, "UObject", "Outer", outer)
                        a.set(cls, "UClass", "ClassDefaultObject", at)

                obj = engine_calls.construct(a, name, before=prepare)
            a.call("FNetGUIDCache::AssignNewNetGUID_Server", self.cache, self.guid, obj)
            number = a.u32(self.guid)
            a.call("FNetGUIDCache::GetOrAssignNetGUID", self.cache, self.guid, obj)
            if number < 2 or a.u32(self.guid) != number:
                raise Unanswered("unstable network ID for " + self.r.name(cls))
            self.objects[cls, is_class] = obj, number
        return self.objects[cls, is_class]


class Replication:
    def __init__(self, registry, name, refs, default=None):
        self.refs = refs
        self.r, a = registry, registry.a
        self.a = a
        self.cls = a.call("Z_Construct_UClass_" + name)
        a.classes[name] = self.cls
        if default is None:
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
        self.payloads = {}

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
        a.set(writer, "FNetBitWriter", "PackageMap", self.refs.map)
        a.call("FRepLayout::SendProperties", self.layout, self.state, self.flags, self.live,
               self.cls, 0, writer, self.list_of(handles + [0]), 0, 0)
        if a.get(writer, "FNetBitWriter", "ArIsError"):
            raise Unanswered("writer failed")
        bits = a.get(writer, "FNetBitWriter", "Num")
        raw = a.read(a.u64(writer + a.layouts.field("FNetBitWriter", "Buffer")[0]), (bits + 7) // 8)
        return "".join(f"{v:08b}"[::-1] for v in raw)[:bits]

    def put(self, p, place, field, sample=1):
        a = self.a
        kind = self.r.kind(p).removesuffix("Property")
        if kind == "Bool":
            place += a.get(p, "UBoolProperty", "ByteOffset")
            a.write(place, bytes([a.read(place, 1)[0] | a.get(p, "UBoolProperty", "ByteMask")]))
        elif kind in NUMBERS:
            a.write(place, struct.pack("<" + NUMBERS[kind], sample))
        elif kind == "Str":
            a.write(place, array(self.r.wide(field), len(field) + 1))
        elif kind in ("Class", "Object", "WeakObject"):
            obj, number = self.refs.resolve(p, kind)
            a.write(place, engine_calls.weak(a, obj) if kind == "WeakObject" else struct.pack("<Q", obj))
            kind += "#" + str(number)
        elif kind == "Name":
            a.write(place, self.r.fname(field))
        elif kind == "Struct":
            kind = self.r.name(a.get(p, "UStructProperty", "Struct"))
            if kind == "RepMovement":
                for member, coords in (("Location", (1, -2, 3)), ("LinearVelocity", (-4, 5, 6)),
                                       ("AngularVelocity", (7, 8, -9)), ("Rotation", (45, -90, 180))):
                    at, size, *_ = a.layouts.field("FRepMovement", member)
                    if size != 12:
                        raise Unanswered("unexpected movement field layout " + member)
                    a.write(place + at, struct.pack("<fff", *coords))
                a.set(place, "FRepMovement", "bRepPhysics", 1)
            elif kind in ("Vector", "Vector_NetQuantize", "Vector_NetQuantize100"):
                a.write(place, struct.pack("<fff", 1, -2, 3))
            elif kind == "Vector_NetQuantizeNormal":
                a.write(place, struct.pack("<fff", 0, -1, 0))
            elif kind in ("Rotator", "Rotator_NetQuantize", "Rotator_NetQuantizeSmartPitch"):
                a.write(place, struct.pack("<fff", 45, -90, 180))
            else:
                return
        else:
            return
        return kind

    def atomic_element(self, p, place, number):
        """A native serializer may pack several reflected members under one handle."""
        a = self.a
        owner = a.get(p, "UStructProperty", "Struct")
        props = self.r.fields(owner, above=True)
        words = []
        for i, q in enumerate(props):
            name = self.r.name(q)
            if (not name.isidentifier() or a.get(q, "UProperty", "ArrayDim") != 1
                    or self.r.kind(q) in ("ArrayProperty", "StructProperty")):
                return
            kind = self.put(q, place + a.get(q, "UProperty", "Offset_Internal"), name, number + i)
            if not kind:
                return
            words.append(name + "=" + kind)
        if words:
            return "(" + "|".join(words) + ")"

    def elements(self, p, place, commands):
        """Two live elements, followed by a clear. A nested array starts
        its own handle sequence and has its own payload to restore.
        """
        a = self.a
        inner = a.get(p, "UArrayProperty", "Inner")
        size = a.get(inner, "UProperty", "ElementSize")
        if not commands or not size:
            return
        simple = len(commands) == 1 and a.get(commands[0], "FRepLayoutCmd", "Property") == inner
        if not simple and self.r.kind(inner) != "StructProperty":
            raise Unanswered("array element differs from reflection: " + self.r.name(p))
        data = a.alloc(2 * size)
        kinds = []
        for k in range(2):
            base = data + k * size
            if simple:
                kind = self.put(inner, base, self.r.name(p), k + 1)
                if not kind and self.r.kind(inner) == "StructProperty":
                    kind = self.atomic_element(inner, base, k + 1)
            else:
                kind = self.members(inner, commands, base, k)
            if not kind:
                return
            kinds.append(kind)
        if kinds[0] != kinds[1]:
            raise Unanswered("array element type changed: " + self.r.name(p))
        a.write(place, array(data, 2))
        self.payloads[data] = 2 * size
        return "[" + kinds[0] + "]"

    def members(self, p, commands, base, element=0):
        """One native parent can span several handles. Change every member
        together, following embedded fields by their reflected offsets.
        """
        a = self.a
        owner = a.get(p, "UStructProperty", "Struct")
        words, seen = [], set()
        first = a.get(commands[0], "FRepLayoutCmd", "RelativeHandle")
        i = 0
        while i < len(commands):
            cmd = commands[i]
            q = a.get(cmd, "FRepLayoutCmd", "Property")
            if not q or a.get(q, "UProperty", "ArrayDim") != 1:
                return
            name = self.r.name(q)
            if not name.isidentifier():
                return
            if a.get(q, "UObject", "Outer") != owner:
                if base == self.live:
                    return
                offset = a.get(cmd, "FRepLayoutCmd", "Offset") - a.get(q, "UProperty", "Offset_Internal")
                parents = [v for v in self.r.fields(owner) if self.r.kind(v) == "StructProperty"
                           and a.get(v, "UStructProperty", "Struct") == a.get(q, "UObject", "Outer")
                           and a.get(v, "UProperty", "Offset_Internal") == offset
                           and a.get(v, "UProperty", "ArrayDim") == 1]
                if len(parents) != 1:
                    return
                name = self.r.name(parents[0]) + "." + name
            if name in seen:
                return
            seen.add(name)
            if a.get(cmd, "FRepLayoutCmd", "RelativeHandle") != first + len(words):
                raise Unanswered("nonconsecutive struct commands for " + name)
            place = base + a.get(cmd, "FRepLayoutCmd", "Offset")
            if self.r.kind(q) == "ArrayProperty":
                if base == self.live:  # A flat struct needs separate array handles on the server.
                    return
                end = a.get(cmd, "FRepLayoutCmd", "EndCmd")
                if (end < 3 or end > len(self.commands) or self.commands[end - 3] != cmd
                        or i + 3 > len(commands) or a.get(commands[i + 2], "FRepLayoutCmd", "Property")):
                    return
                kind = self.elements(q, place, commands[i + 1:i + 2])
                i += 3
            else:
                kind = self.put(q, place, name, len(words) + 1 + element)
                i += 1
            if not kind:
                return
            words.append(name + ":" + kind)
        return "{" + ",".join(words) + "}"

    def populate(self, index):
        a, parent = self.a, self.parents[index]
        p = a.get(parent, "FRepParentCmd", "Property")
        start = a.get(parent, "FRepParentCmd", "CmdStart")
        end = a.get(parent, "FRepParentCmd", "CmdEnd")
        cmd = self.commands[start]
        place = self.live + a.get(cmd, "FRepLayoutCmd", "Offset")
        field = self.r.name(p)
        if self.r.kind(p) == "ArrayProperty":
            if (end < start + 3 or end > len(self.commands) or a.get(cmd, "FRepLayoutCmd", "EndCmd") != end
                    or a.get(cmd, "FRepLayoutCmd", "Property") != p
                    or a.get(self.commands[end - 1], "FRepLayoutCmd", "Property")):
                raise Unanswered("bad array command range: " + field)
            kind = self.elements(p, place, self.commands[start + 1:end - 1])
        elif end > start + 1 and self.r.kind(p) == "StructProperty":
            kind = self.members(p, self.commands[start:end], self.live)
        elif end == start + 1:
            kind = self.put(p, place, field)
        else:
            return
        if not kind:
            return
        sub = a.get(parent, "FRepParentCmd", "ArrayIndex")
        owner = self.r.name(a.get(p, "UObject", "Outer"))
        return (owner, self.r.name(p), kind, sub, a.get(p, "UProperty", "ArrayDim"),
                a.get(cmd, "FRepLayoutCmd", "RelativeHandle"))

    def ask(self):
        fields = {i: x for i in self.eligible if (x := self.populate(i))}
        if not fields:
            return
        up = self.direction(fields)
        self.a.write(self.live, bytes(self.size))
        self.payloads.clear()
        down = self.direction(fields)
        for i in sorted(fields):
            owner, name, kind, sub, dim, handle = fields[i]
            yield owner, name, sub, dim, kind, handle, self.eligible[i], up[i], down[i]

    def direction(self, fields):
        # NetSerialize can quantize a field in place (e.g. SmartPitch).
        # Each recipient must start with the same input as the individual sends.
        def snapshot():
            return [(self.live, self.a.read(self.live, self.size)),
                    *((at, self.a.read(at, n)) for at, n in self.payloads.items())]

        def restore(state):
            for at, data in state:
                self.a.write(at, data)

        original = snapshot()
        changes = self.changed(list(fields))
        results = {}
        for i, handles in changes.items():
            if fields[i][2].startswith("["):
                if len(handles) < 3 or handles[0] != fields[i][-1] or handles[-1] != 0:
                    raise Unanswered(f"unexpected array changes for {fields[i]}: {handles}")
            elif fields[i][2].startswith("{"):
                start = fields[i][-1]
                if handles != list(range(start, start + fields[i][2].count(":"))):
                    raise Unanswered(f"incomplete struct changes for {fields[i]}: {handles}")
            elif handles != [fields[i][-1]]:
                raise Unanswered(f"unexpected handles for {fields[i]}: {handles}")
            results[i] = self.send(handles)
        sent = snapshot()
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
            restore(original)
            together = self.send([h for i in group for h in changes[i]])
            expected = "0" + "".join(results[i][1:-8] for i in group) + "00000000"
            if together != expected:
                at = next((j for j, (x, y) in enumerate(zip(together, expected)) if x != y), min(len(together), len(expected)))
                pos = 1
                for i in group:
                    pos += len(results[i]) - 9
                    if at < pos:
                        break
                raise Unanswered(f"combined update differs for connection {flags}, bit {at} near {fields[i]} "
                                 f"({len(together)} vs {len(expected)} bits)")
        restore(sent)
        return results


def structure_layouts(registry, refs):
    """Collect native registrations on cooked structures. A group can share a
    sender trial only when both the native type and every index/condition agree.
    """
    a = registry.a
    types = defaultdict(list)
    for line in (ROOT / "ark-server-list/content.tsv").read_text().splitlines():
        if not line.startswith("structure\t"):
            continue
        _, path, kind, _, why, _ = line.split("\t")
        if not why and (kind == "APrimalStructure" or (0, "APrimalStructure") in a.layouts.of(kind)[2]):
            types[kind].append(path)
    content = cooked.Cooked()
    for kind, paths in sorted(types.items()):
        chain = [kind] + [base for off, base in a.layouts.of(kind)[2] if not off]
        owner = next(n for n in chain if n + "::GetLifetimeReplicatedProps" in a.by_name)
        body = Lifetime(a, kind, owner)
        try:
            content.read(paths)
            groups = defaultdict(list)
            for path in sorted(paths):
                content.all_here(path)
                props = content.defaults(path)
                if content.native(path) != kind[1:]:
                    raise Unanswered("wrong structure class " + path)
                groups[body.load(props)].append(path)
            for i, (lifetime, packages) in enumerate(groups.items()):
                if body.load(content.defaults(packages[0])) != lifetime:
                    raise Unanswered("unstable structure layout " + packages[0])
                layout = Replication(registry, kind, refs, body.obj)
                if lifetime != {(j, a.get(layout.parents[j], "FRepParentCmd", "Condition")) for j in layout.eligible}:
                    raise Unanswered("class registration disagrees with its layout " + packages[0])
                yield f"{kind}#{i}", packages, list(layout.ask())
        finally:
            body.close()


def registration_key(wanted, chain, declaring, field):
    """Match a live field to one registration on this exact inheritance path."""
    owners = [i for i, cls in enumerate(chain) if cls[1:] == declaring]
    if len(owners) != 1:
        raise Unanswered("unresolved declaring class " + declaring)
    # FName preserves the case of the first spelling interned in this run.
    # Keep the list's spelling and refuse ambiguous matches on this branch.
    registered = [cls + "::" + name for cls in chain[:owners[0] + 1]
                  for name in wanted.get(cls, ()) if name.lower() == field.lower()]
    if len(registered) > 1:
        raise Unanswered("ambiguous registration " + field)
    return registered[0] if registered else None


def main():
    wanted = defaultdict(set)
    for line in (ROOT / "ark-server-list/stock.tsv").read_text().splitlines():
        kind, key, why = line.split("\t")
        if kind == "value" and not why:
            owner, field = key.split("::")
            wanted[owner].add(field)
    registry = Registry()
    refs = References(registry)
    print("# layout\tvalue\tindex\tcount\ttype\thandle\tconnections\tset\tclear")

    def record(layout, kind, rows):
        # The list names the class whose GetLifetimeReplicatedProps registers a
        # property. The UProperty itself may belong to any of its ancestors.
        chain = [kind] + [base for off, base in registry.a.layouts.of(kind)[2] if off == 0]
        found = set()
        for base, field, *data in rows:
            key = registration_key(wanted, chain, base, field)
            if key:
                print(layout, key, *data, sep="\t")
                found.add(key)
        return found

    for name in sorted(wanted, key=lambda c: (-len(wanted[c]), c)):
        result = list(Replication(registry, name, refs).ask())
        found = record(name, name, result)
        print(name, len(found), file=sys.stderr, flush=True)

    kind = "APrimalDinoCharacter"
    for path, obj, lifetime in variants(registry.a, kind):
        layout = Replication(registry, kind, refs, obj)
        if lifetime != {(i, registry.a.get(layout.parents[i], "FRepParentCmd", "Condition")) for i in layout.eligible}:
            raise Unanswered("layout disagrees with lifetime list " + path)
        record(path, kind, layout.ask())
        print(path, len(lifetime), file=sys.stderr, flush=True)

    for label, packages, rows in structure_layouts(registry, refs):
        print("@ " + label, *packages, sep="\t")
        record(label, label.partition("#")[0], rows)
        print(label, len(packages), file=sys.stderr, flush=True)


if __name__ == "__main__":
    main()

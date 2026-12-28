"""What ARK's client is asked about everything that crosses the wire by name: all 792 calls between a client and its server and all
660 values the server keeps in step. Each call gets made-up words, ARK writes them (`FRepLayout::SendPropertiesForRPC`) and reads
them back (`ReceivePropertiesForRPC`); each value arrives in a bunch and ARK puts it into an object (`ReceiveProperties`). The
classes are the game's own (`registry.py`), so nobody lists a call, a value or a word of one."""
import random
import re
import struct
import zlib

import engine_calls
from ark_image import BASE, Unanswered
from ask import family
from registry import Registry

TEXTS = ["", "a", "Bob", "Käse", "the quick brown fox", "日本", "x_7", "%s\"'"]
NAMES = ["None", "Actor", "Head_3", "SomeBone", "ByteProperty", "Weapon_12", "Övrigt", "a"]
NATIVE = 0x400  # STRUCT_NetSerializeNative
NOT_SENT = 0x80000000  # CPF_RepSkip
NUMBERS = {"IntProperty": "<i", "UInt32Property": "<I", "Int8Property": "<b", "Int16Property": "<h", "UInt16Property": "<H", "Int64Property": "<q", "UInt64Property": "<Q",
           "FloatProperty": "<f", "DoubleProperty": "<d", "ByteProperty": "<B"}
CALL_SETS, VALUE_SETS = 4, 3


class Unread(Unanswered):
    """ARK does not read what it wrote, or not all of it."""


def words(raw):
    """Bytes as numbers of sixteen bits, which every reader of answers holds exactly."""
    raw += b"\0" * (len(raw) % 2)
    return [int.from_bytes(raw[k:k + 2], "little") for k in range(0, len(raw), 2)]


class Crossing:
    """Bunches written and read by ARK, and the memory they are written from and read into."""

    def __init__(self, r):
        self.r, self.a = r, r.a
        a, L = r.a, r.a.layouts
        self.things, self.numbers, self.made, self.items = {}, {}, {}, []
        cache = a.alloc(L.size("FNetGUIDCache"), "FNetGUIDCache")
        self.map = a.alloc(L.size("UPackageMapClient"), "UPackageMapClient")
        a.write(self.map, struct.pack("<Q", BASE + a.rva("??_7UPackageMapClient@@6B@")))
        a.set(self.map, "UPackageMapClient", "GuidCache", struct.pack("<QQ", cache, 0))
        # Which number an object has is agreed between the two sides beforehand.
        def number(a):
            a.write(a.arg(1), struct.pack("<I", self.numbers.get(a.arg(2), 0)))
            return a.arg(1)
        a.answer("FNetGUIDCache::GetOrAssignNetGUID", number)
        a.answer("UPackageMapClient::GetObjectFromNetGUID", lambda a: self.things.get(a.u32(a.arg(1)), 0))
        # Who a player is, is made from a text by the part of ARK that speaks with Steam.
        maker = a.alloc(8)
        a.write(maker, struct.pack("<Q", BASE + a.rva("??_7FOnlineIdentitySteam@@6B@")))

        def identity(a):
            a.write(a.arg(0), struct.pack("<QQ", maker, 0))
            return a.arg(0)
        a.answer_all("Online::GetIdentityInterface", lambda m: identity)
        a.handlers["MSVCR120!modf"] = self._modf

    def _modf(self, a):
        import math
        from ark_image import Double
        part, whole = math.modf(a.darg(0))
        a.write(a.arg(1), struct.pack("<d", whole))
        return Double(part)

    def writer(self):
        a = self.a
        at = a.alloc(a.layouts.size("FNetBitWriter"))
        a.call("??0FBitWriter@@QEAA@_J_N@Z", at, 1 << 16, 1)
        a.write(at, struct.pack("<Q", BASE + a.rva("??_7FNetBitWriter@@6B@")))
        a.set(at, "FNetBitWriter", "PackageMap", self.map)
        return at

    def written(self, w):
        """How many bits, and the bits."""
        a = self.a
        if a.get(w, "FNetBitWriter", "ArIsError"):
            raise Unanswered("ARK found no room for it")
        bits = struct.unpack("<q", a.read(w + a.layouts.field("FNetBitWriter", "Num")[0], 8))[0]
        return bits, a.read(a.u64(w + a.layouts.field("FNetBitWriter", "Buffer")[0]), (bits + 7) // 8)

    def reader(self, bits, raw):
        a = self.a
        at, source = a.alloc(a.layouts.size("FNetBitReader")), a.alloc(len(raw) + 8)
        a.write(source, raw)
        a.call("??0FBitReader@@QEAA@PEAE_J@Z", at, source, bits)
        a.write(at, struct.pack("<Q", BASE + a.rva("??_7FNetBitReader@@6B@")))
        a.set(at, "FNetBitReader", "PackageMap", self.map)
        return at

    def read_all(self, reader):
        a = self.a
        if a.get(reader, "FNetBitReader", "ArIsError"):
            raise Unread("ARK could not read it")
        left = [struct.unpack("<q", a.read(reader + a.layouts.field("FNetBitReader", n)[0], 8))[0] for n in ("Num", "Pos")]
        if left[0] != left[1]:
            raise Unread(f"ARK read {left[1]} of {left[0]} bits")

    # ---- made-up values ----------------------------------------------------------------------------------------------

    def thing(self, cls, meta, which):
        """An object of a class, or a class under `meta`: the first three items are told apart by what a new one of them has."""
        a, r = self.a, self.r
        key = cls, meta, which
        if key not in self.made:
            if meta:
                size = a.layouts.size("UClass")
                at = a.alloc(size, "UClass")
                a.write(at, a.read(meta, size))
                a.set(at, "UClass", "SuperStruct", meta)
                new = a.alloc(a.get(meta, "UClass", "PropertiesSize"), "UObject")
                a.set(at, "UClass", "ClassDefaultObject", new)
                a.set(new, "UObject", "Class", at)
                if r.name(meta) == "PrimalItem":
                    ammo, hardness, stats = [(0, 0.0, 0), (0, 40.0, 1), (6, 25.5, 1)][which % 3]
                    # The third of its scores is how much it can wear.
                    a.set(new + a.layouts.field("UPrimalItem", "ItemStatInfos")[0] + 2 * a.layouts.size("FItemStatInfo"), "FItemStatInfo", "InitialValueConstant", hardness)
                    a.set(new, "UPrimalItem", "bUseItemStats", stats)
                    if ammo:
                        weapon = self.thing(r.static("UClass"), r.classes["AShooterWeapon"], 0)[0]
                        held = a.u64(weapon + a.layouts.field("UClass", "ClassDefaultObject")[0]) + a.layouts.field("AShooterWeapon", "WeaponConfig")[0]
                        a.set(held, "FWeaponData", "AmmoPerClip", ammo)
                        a.set(new, "UPrimalItem", "WeaponTemplate", weapon)
                    facts = ammo, hardness, stats
            else:
                at = a.alloc(a.get(cls, "UClass", "PropertiesSize"), "UObject")
                a.set(at, "UObject", "Class", cls)
            engine_calls.register(a, at)
            number = 2 * len(self.made) + 2 + (len(self.made) % 3 == 0)
            self.made[key] = at, number
            self.things[number], self.numbers[at] = at, number
            if meta and r.name(meta) == "PrimalItem":
                self.items.append((number, *facts))
        return self.made[key]

    def value(self, code, dice, plain):
        """A number: nothing at all when `plain`, else as often a small one as any."""
        if plain:
            return 0
        if code in "<f<d":
            v = dice.choice([1.0, -1.0, 0.5, 100.0, dice.uniform(-2, 2), dice.uniform(-500, 500), dice.uniform(-4e4, 4e4), dice.uniform(0, 1e6)])
            return struct.unpack(code, struct.pack(code, v))[0]
        top = 8 * struct.calcsize(code)
        v = dice.choice([1, 2, dice.getrandbits(7), dice.getrandbits(top)])
        return struct.unpack(code, struct.pack(code.upper(), v & ((1 << top) - 1)))[0]

    def fill(self, p, box, dice, plain=False):
        """Gives every place of a property in `box` a value."""
        a = self.a
        for k in range(a.get(p, "UProperty", "ArrayDim")):
            self.fill_one(p, box + a.get(p, "UProperty", "Offset_Internal") + k * a.get(p, "UProperty", "ElementSize"), dice, plain or dice.random() < 0.15)

    def fill_one(self, p, at, dice, plain):
        a, r, kind = self.a, self.r, self.r.kind(p)
        if kind == "BoolProperty":
            offset, mask, field = (a.get(p, "UBoolProperty", f) for f in ("ByteOffset", "ByteMask", "FieldMask"))
            old = a.read(at + offset, 1)[0]
            a.write(at + offset, bytes([old & ~field & 0xFF | (0 if plain or dice.random() < 0.4 else mask)]))
        elif kind == "ByteProperty" and (enum := a.get(p, "UByteProperty", "Enum")):
            count = a.i32(enum + a.layouts.field("UEnum", "Names")[0] + 8)
            a.write(at, bytes([0 if plain else dice.randrange(max(1, count - 1))]))
        elif kind in NUMBERS:
            a.write(at, struct.pack(NUMBERS[kind], self.value(NUMBERS[kind], dice, plain)))
        elif kind == "StrProperty":
            text = "" if plain else dice.choice(TEXTS)
            if text:
                a.write(at, struct.pack("<Qii", r.wide(text), len(text.encode("utf-16-le")) // 2 + 1, len(text.encode("utf-16-le")) // 2 + 1))
        elif kind == "NameProperty":
            a.write(at, r.fname("None" if plain else dice.choice(NAMES)))
        elif kind in ("ObjectProperty", "ClassProperty", "WeakObjectProperty"):
            meta = a.get(p, "UClassProperty", "MetaClass") if kind == "ClassProperty" else 0
            obj = 0 if plain else self.thing(a.get(p, "UObjectPropertyBase", "PropertyClass"), meta, dice.randrange(3))[0]
            a.write(at, engine_calls.weak(a, obj) if kind == "WeakObjectProperty" and obj else struct.pack("<Q", obj))
        elif kind == "TextProperty":
            a.call("FText::FromString", at, self.string("" if plain else dice.choice(TEXTS)))
        elif kind == "ArrayProperty":
            count = 0 if plain else dice.randrange(4)
            inner = a.get(p, "UArrayProperty", "Inner")
            size = a.get(inner, "UProperty", "ElementSize")
            if count:
                items = a.alloc(size * count)
                a.write(at, struct.pack("<Qii", items, count, count))
                for k in range(count):
                    self.fill_one(inner, items + k * size, dice, False)
        elif kind == "StructProperty":
            s = a.get(p, "UStructProperty", "Struct")
            if r.name(s) == "UniqueNetIdRepl":
                if not plain:
                    a.call("?CreateUniquePlayerId@FOnlineIdentitySteam@@UEAA?AV?$TSharedPtr@VFUniqueNetId@@$0A@@@AEBVFString@@@Z", 0, at, self.string(dice.choice(["76561198000000001", "76561197960265729"])))
                return
            for f in self.fields(s):
                self.fill(f, at, dice, plain)
        else:
            raise Unanswered(f"a {kind} is not made up yet")

    def string(self, text):
        at = self.a.alloc(16)
        self.a.write(at, struct.pack("<Qii", self.r.wide(text), len(text) + 1, len(text) + 1))
        return at

    def fields(self, s):
        """What of a struct crosses the wire: one that writes itself may write any of it."""
        a, own = self.a, self.a.get(s, "UScriptStruct", "StructFlags") & NATIVE
        return [p for p in self.r.fields(s, above=True) if own or not a.u64(p + a.layouts.field("UProperty", "PropertyFlags")[0]) & NOT_SENT]

    # ---- values as numbers -------------------------------------------------------------------------------------------

    def told(self, p, box):
        a, out = self.a, []
        for k in range(a.get(p, "UProperty", "ArrayDim")):
            out += self.told_one(p, box + a.get(p, "UProperty", "Offset_Internal") + k * a.get(p, "UProperty", "ElementSize"))
        return out

    def told_text(self, text):
        raw = text.encode("utf-16-le")
        return [len(raw) // 2] + words(raw)

    def told_one(self, p, at):
        """A value in numbers of sixteen bits: a text and an array say first how long they are, an object is its number."""
        a, r, kind = self.a, self.r, self.r.kind(p)
        if kind == "BoolProperty":
            return [int(a.read(at + a.get(p, "UBoolProperty", "ByteOffset"), 1)[0] & a.get(p, "UBoolProperty", "FieldMask") != 0)]
        if kind in NUMBERS:
            return words(a.read(at, struct.calcsize(NUMBERS[kind])))
        if kind == "StrProperty":
            return self.told_string(at)
        if kind == "NameProperty":
            index, number = struct.unpack("<iI", a.read(at, 8))
            return self.told_text(r.text(index)) + words(struct.pack("<I", number))
        if kind in ("ObjectProperty", "ClassProperty", "WeakObjectProperty"):
            obj = a.u64(at)
            if kind == "WeakObjectProperty":
                obj = a.u64(a.object_slots + 16 * a.u32(at)) if obj and a.i32(at) >= 0 else 0
            return words(struct.pack("<I", self.numbers[obj] if obj else 0))
        if kind == "TextProperty":
            return self.told_string(a.call("FText::ToString", at)) if a.u64(at) else [0]
        if kind == "ArrayProperty":
            items, count = struct.unpack("<Qi", a.read(at, 12))
            inner = a.get(p, "UArrayProperty", "Inner")
            return [count] + [v for k in range(count) for v in self.told_one(inner, items + k * a.get(inner, "UProperty", "ElementSize"))]
        if kind == "StructProperty":
            s = a.get(p, "UStructProperty", "Struct")
            if r.name(s) == "UniqueNetIdRepl":
                who = a.u64(at)
                if not who:
                    return [0]
                text = a.alloc(16)
                a.call("FUniqueNetIdSteamOrEOS::ToString", who, text)
                return self.told_string(text)
            return [v for f in self.fields(s) for v in self.told(f, at)]
        raise Unanswered(f"a {kind} is not told yet")

    def told_string(self, at):
        text, count = struct.unpack("<Qi", self.a.read(at, 12))
        return self.told_text(self.a.wide(text)) if count else [0]

    def told_items(self, numbers):
        """What a new one has of every item in it: the loaded weapon's rounds, how hard it is, and whether it has scores."""
        inside = [i for i in self.items if any(numbers[k:k + 2] == words(struct.pack("<I", i[0])) for k in range(len(numbers)))]
        return [len(inside)] + [w for number, ammo, hardness, stats in inside for w in words(struct.pack("<IIf", number, ammo, hardness)) + [stats]]


def layout_of(a, init, *args):
    at = a.alloc(a.layouts.size("FRepLayout"), "FRepLayout")
    a.call("??0FRepLayout@@QEAA@XZ", at)
    a.call(init, at, *args)
    return at


class Layout:
    """How ARK walks through the values of a class: its parents are the values, its commands the single numbers in them."""

    def __init__(self, a, at):
        self.a, self.at = a, at
        self.parents, count = struct.unpack("<Qi", a.read(at + a.layouts.field("FRepLayout", "Parents")[0], 12))
        self.commands, self.count = struct.unpack("<Qi", a.read(at + a.layouts.field("FRepLayout", "Cmds")[0], 12))
        self.handles, k, handle = {}, 0, 0
        while k < self.count - 1:
            handle += 1
            self.handles[k] = handle
            k = self.command(k)[2] if self.command(k)[1] == 0 else k + 1

    def command(self, k):
        """The property, what kind of command it is (0 an array, 1 its end), where the array ends, one element's size, and the place."""
        return struct.unpack("<QBxHHxxi", self.a.read(self.commands + 0x18 * k, 0x14))

    def partner(self, parent):
        return self.a.i32(self.parents + 0x20 * parent + 0x10)

    def packed(self, w, number):
        at = self.a.alloc(8)
        self.a.write(at, struct.pack("<I", number))
        self.a.call("FArchive::SerializeIntPacked", w, at)

    def send(self, w, box, parent, x):
        """Everything of one value as a server sends all of it: before each number the handle that says which it is."""
        k, end = struct.unpack("<HH", self.a.read(self.parents + 0x20 * parent + 0xC, 4))
        while k < end:
            k = self._send(w, box, k, self.handles[k], x)

    def _send(self, w, box, k, handle, x):
        a = self.a
        p, kind, end, size, offset = self.command(k)
        self.packed(w, handle)
        if kind:
            a.call(a.u64(a.u64(p) + 0x260), p, w, x.map, box + offset, 0)
            return k + 1
        items, count = struct.unpack("<Qi", a.read(box + offset, 12))
        a.write(at := a.alloc(8), struct.pack("<H", count))
        a.call("FBitWriter::Serialize", w, at, 2)
        handle = 0
        for n in range(count):
            inner = k + 1
            while inner < end - 1:
                handle += 1
                inner = self._send(w, items + n * size, inner, handle, x)
        self.packed(w, 0)
        return end


def parameters(r, f):
    """What a call carries: its properties up to what it gives back."""
    out = []
    for p in r.fields(f):
        if r.kind(p) == "Function" or r.a.u64(p + r.a.layouts.field("UProperty", "PropertyFlags")[0]) & 0x480 != 0x80:
            break
        out.append(p)
    return out


# How many numbers of an answer are written out.
WRITTEN = 24


def shortened(told):
    """How many numbers an answer has, the first of them, and one made of all the others: most are short, and one has 1,888."""
    rest = 0
    for v in told[WRITTEN:]:
        rest = (rest * 31 + v + 1) % 65521
    return [len(told)] + (told + [0] * WRITTEN)[:WRITTEN] + [rest]


class Wire:
    """Everything that crosses by name, asked one at a time."""

    def __init__(self, r):
        self.r, self.a = r, r.a
        a, self.classes = r.a, r.all_classes()
        self.x = Crossing(r)
        self.fresh()
        every = lambda call: [(c, f"{c}::{r.name(p)}", o, p) for c, o in self.classes.items() for p in r.list(o, "UClass", "NetFields") if (r.kind(p) == "Function") == call]
        self.calls, self.values = every(True), every(False)
        # A new object says which of its values it sends to whom, which decides nothing for the client that reads them.
        self.nothing = a.alloc(8 * 0x100)
        a.write(self.nothing, struct.pack("<Q", a._slot("GetLifetimeReplicatedProps")) * 0x100)
        a.handlers["GetLifetimeReplicatedProps"] = lambda a: 0

    def fresh(self):
        """As if nothing had been asked yet."""
        a, x = self.a, self.x
        self.layouts = {}
        x.things, x.numbers, x.made = {}, {}, {}
        x.items.clear()
        self.cache = a.alloc(a.layouts.size("FClassNetCacheMgr"))
        a.set(self.cache, "FClassNetCacheMgr", "ClassFieldIndices", bytes(a.layouts.size("FClassNetCacheMgr")))

    def number(self, s, c, only=None):
        """Which number each has among all its class sends, and how many those are, which says how the number is written."""
        a, L = self.a, self.a.layouts
        kept = a.call("FClassNetCacheMgr::GetClassNetCache", self.cache, self.classes[c])
        first, (fields, count) = a.get(kept, "FClassNetCache", "FieldsBase"), struct.unpack("<Qi", a.read(kept + L.field("FClassNetCache", "Fields")[0], 12))
        for k in range(count):
            at = fields + k * L.size("FFieldNetCache")
            name = f"{c}::{self.r.name(a.get(at, 'FFieldNetCache', 'Field'))}"
            if only in (None, name):
                s.add("FClassNetCacheMgr::GetClassNetCache", name, [0], [a.get(at, "FFieldNetCache", "FieldNetIndex"), first + count])

    def call(self, s, name, _, f):
        a, r, x = self.a, self.r, self.x
        for by in "FClassNetCacheMgr::GetClassNetCache", "FRepLayout::SendPropertiesForRPC", "FRepLayout::ReceivePropertiesForRPC":
            s.proves(by, name, [f"/{name}"])
        layout, given = layout_of(a, "FRepLayout::InitFromFunction", f), parameters(r, f)
        room = max(16, a.get(f, "UFunction", "ParmsSize"))
        for k in range(CALL_SETS if given else 1):
            dice, box = random.Random(zlib.crc32(name.encode()) + k), a.alloc(room)
            for p in given:
                x.fill(p, box, dice, plain=k == 0)
            values = [v for p in given for v in x.told(p, box)]
            w = x.writer()
            a.call("FRepLayout::SendPropertiesForRPC", layout, 0, f, 0, w, box)
            bits, raw = x.written(w)
            items = x.told_items(values)
            s.add("FRepLayout::SendPropertiesForRPC", name, items + values, shortened([bits] + words(raw)))
            back, reader = a.alloc(room), x.reader(bits, raw)
            a.call("FRepLayout::ReceivePropertiesForRPC", layout, 0, f, 0, reader, back)
            x.read_all(reader)
            s.add("FRepLayout::ReceivePropertiesForRPC", name, items + [bits] + words(raw), shortened([v for p in given for v in x.told(p, back)] or [0]))

    def value(self, s, name, cls, p):
        a, x, layouts = self.a, self.x, self.layouts
        if cls not in layouts:
            new = a.alloc(a.get(cls, "UClass", "PropertiesSize"))
            a.write(new, struct.pack("<Q", self.nothing))
            a.set(cls, "UClass", "ClassDefaultObject", new)
            layouts[cls] = Layout(a, layout_of(a, "FRepLayout::InitFromObjectClass", cls))
        s.proves("FRepLayout::ReceiveProperties", name, [f"/{name}"])
        layout, size = layouts[cls], a.get(cls, "UClass", "PropertiesSize")
        first = a.get(p, "UProperty", "RepIndex")
        for k in range(VALUE_SETS):
            dice, box = random.Random(zlib.crc32(name.encode()) + k), a.alloc(size)
            x.fill(p, box, dice, plain=k == VALUE_SETS - 1)
            w = x.writer()
            a.call("FBitWriter::WriteBit", w, 0)
            for parent in range(first, first + a.get(p, "UProperty", "ArrayDim")):
                layout.send(w, box, parent, x)
            layout.packed(w, 0)
            bits, raw = x.written(w)
            to, state, flags, reader = a.alloc(size), a.alloc(a.layouts.size("FRepState")), a.alloc(8), x.reader(bits, raw)
            a.call("??0FRepState@@QEAA@XZ", state)
            a.set(state, "FRepState", "StaticBuffer", struct.pack("<Qii", a.alloc(size), size, size))
            if not a.call("FRepLayout::ReceiveProperties", layout.at, cls, state, to, reader, flags, returns="bool"):
                raise Unread("ARK gave up reading it")
            x.read_all(reader)
            # The two sides of a connection see each other's part: what is sent as `Role` is the reader's `RemoteRole`.
            partner = layout.partner(first)
            place = first if partner < 0 else partner
            told = [v for v in x.told(a.u64(layout.parents + 0x20 * place), to)]
            count = a.i32(state + a.layouts.field("FRepState", "RepNotifies")[0] + 8)
            s.add("FRepLayout::ReceiveProperties", name, x.told_items(x.told(p, box)) + [bits] + words(raw), shortened([place, count] + told))


@family("wire")
def wire(a, s):
    w = Wire(Registry())
    s.a = w.a
    s.function("FRepLayout::SendPropertiesForRPC", "items values...", "many bits words...")
    s.function("FRepLayout::ReceivePropertiesForRPC", "items bits words...", "many values...")
    s.function("FRepLayout::ReceiveProperties", "items bits words...", "many place notified values...")
    s.function("FClassNetCacheMgr::GetClassNetCache", "nothing", "number of")
    for c in w.classes:
        w.number(s, c)
    for ask, all_of in (w.call, w.calls), (w.value, w.values):
        for _, *q in all_of:
            try:
                ask(s, *q)
            except Unanswered as e:
                s.missed.append(f"%! {q[0]}\t{str(e).split(' < ')[0]}")

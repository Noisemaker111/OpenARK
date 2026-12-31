"""Ask whole lists of C++ functions. No function-specific questions. See docs/client-answers.md."""
import argparse
from collections import Counter
from functools import lru_cache
from pathlib import Path
import re
import struct
import time
import sys

import unicorn as U
import ark_image as image
# The image must be selected before code that imports its base and trap addresses.
ROOT = Path(__file__).resolve().parents[1]
sys.path.append(str(ROOT / "client-answers"))
from sky_libraries import PROGRAMS, choose, receiver_places


def options():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("side", choices=["client", "server", *PROGRAMS])
    parser.add_argument("output", type=Path)
    parser.add_argument("--limit", type=int)
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--listed", action="store_true", help="recheck the entire list, including names with previous answers")
    scope.add_argument("--batch", type=Path, help="re-ask the function headers in a sheet without reading its answers")
    scope.add_argument("--program", action="store_true", help="walk all named PDB functions, including those outside the player list")
    parser.add_argument("--filter", default="")
    parser.add_argument("--family", action="append", help="limit a batch to these list families")
    parser.add_argument("--overloads", action="store_true", help="only names with multiple bodies")
    parser.add_argument("--linked", action="store_true", help="trace existing objects and retry empty PDB pointer fields with constructed objects")
    parser.add_argument("--components", action="store_true", help="construct and trace the placed actor's components")
    parser.add_argument("--materials", type=Path, help="load the configured default material packages from a private depot root")
    parser.add_argument("--null-rhi", action="store_true", help="load the client's own headless graphics driver")
    parser.add_argument("--slate", type=Path, help="boot client styles twice using this private Engine folder")
    parser.add_argument("--application", type=Path, help="with --slate, also boot input and the application with this private game config root")
    parser.add_argument("--icu", action="store_true", help="with --application, initialize the client text library from ARK_CONTENT")
    parser.add_argument("--skeleton", type=Path, help="private cooked skeleton to sample its reference pose")
    args = parser.parse_args()
    if args.application and not args.slate:
        parser.error("--application also needs --slate")
    if args.icu and not args.application:
        parser.error("--icu needs --application")
    return args


if __name__ == "__main__":
    request = options()
    if request.side in PROGRAMS:
        choose(image, request.side)

from ark_image import BASE, HEAP, HEAP_SIZE, XMM, Unanswered
from engine_calls import construct
import engine_calls
from native_program import Program, layout_key
from native_inputs import Samples, contents
from native_ranges import byte_range, index_limits
from native_results import existing_object, returned_fields
from native_shader_map import GlobalShaders
from native_calls import Calls, StackProbe
from native_outside import Outside
from script_questions import WHOLE, quoted

SIZES = {k: struct.calcsize("<" + v) for k, v in WHOLE.items()} | {
    "long": 4, "unsigned long": 4, "float": 4, "double": 8, "bool": 1, "wchar_t": 2}
FAULTS = (KeyError, Unanswered, U.UcError, struct.error, ValueError)
# Values a missing frame field has on both sides (blood_ark_frame.put_frame_value).
NOTHING_FRAME_VALUES = frozenset(("F", "0", "f00000000", "d0000000000000000", "@;", "nNone;"))


def width(t):
    if t == "std::nullptr_t":
        return 8
    if t.endswith(("*", "&")):
        return 8
    if t.startswith("enum "):
        return 4
    return SIZES.get(t)


def enum_members(a, t):
    """PDB enum values for a declared enum or its TEnumAsByte wrapper."""
    name = t
    if name.startswith("TEnumAsByte<") and name.endswith(">"):
        name = name[len("TEnumAsByte<"):-1].strip()
    if name.startswith("enum "):
        name = name[len("enum "):]
    return a.layouts.enum(name)


def words(text):
    """Two bytes per cell, exact in the existing numeric answer sheets and in Blood's f32."""
    return frame_words(text.encode())


def frame_words(data):
    size = len(data)
    if size % 2:
        data += b"\0"
    return [size, *struct.unpack(f"<{len(data)//2}H", data)]


def scalar(t, v):
    if t == "bool":
        return "T" if v else "F"
    if t in ("float", "double"):
        return ("f" if t == "float" else "d") + v.to_bytes(width(t), "big").hex()
    if not t.startswith("unsigned") and v >= 1 << (8*width(t)-1):
        v -= 1 << (8*width(t))
    return str(v)


def values(a, t, ints, floats):
    if t == "std::nullptr_t":
        return [0]
    if t == "bool":
        return [0, 1]
    enum = enum_members(a, t)
    if enum:
        return list(dict.fromkeys([0, *enum.values()]))
    if t in ("float", "double"):
        n = width(t)
        fmt, exponent = ("<f", 0x7f800000) if n == 4 else ("<d", 0x7ff0000000000000)
        points = {int.from_bytes(struct.pack(fmt, v), "little") for v in (0, 1, -1)} | floats[n]
        # +/- the smallest subnormal straddle zero. At every other finite
        # boundary the adjacent bit patterns are the two representable neighbours.
        choices = [0, 1, (1 << (8*n-1)) + 1]
        for x in sorted(points):
            if x & exponent != exponent:
                choices.extend(v for v in (x, x-1, x+1) if v >= 0 and v & exponent != exponent)
        return list(dict.fromkeys(choices))
    mask = (1 << (width(t)*8)) - 1
    return list(dict.fromkeys((n+d) & mask for n in sorted(ints, key=lambda x: (abs(x), x)) for d in (0, 1, -1)))


class IndirectObject(Unanswered):
    """Retry with the same object named before the first pointer to it is recorded."""


def secondary_table(a, kind, base, at, size, written):
    """A read of a secondary vptr observes the receiver type, not a property.

    Validate the constructor's pointer independently against the dedicated
    table symbol and the actual base offset. No part may have been written.
    """
    offset = at - base
    if size != 8 or offset <= 0 or not a.layouts.known(kind):
        return False
    if any(start < at + size and at < start + n for start, n in written):
        return False
    bases = a.layouts.of(kind)[2]
    names = {f"??_7{kind}@@6B{name}@@@" for pos, name in bases if pos == offset
             and all(p == pos for p, other in bases if other == name)}
    symbols = a.by_name.get(kind + "::`vftable'", ())
    locations = {BASE + rva for rva, _, tag, name in symbols if tag == "data" and name in names}
    return len(locations) == 1 and a.u64(at) in locations


class Ask:
    def __init__(self, p, skeleton=None):
        self.p, self.a = p, p.a
        self.active = False
        self.builtin_names = {v: k.removeprefix("NAME_") for k, v in reversed(self.a.layouts.enum("EName").items())
                              if k.startswith("NAME_")}
        self.defaults = {}
        self.places = {}
        self.scratch_states = {}
        self.samples = Samples(skeleton)
        self.payloads = None
        self.shaders = None
        self.slate = None
        self.registry = getattr(self.a, "native_registry", None)
        self.event_depth = None
        if self.registry:
            # The script host initializes these lists to empty. A native question
            # can only use that value when registration really left the head null.
            for kind, link in self.registry.incomplete:
                off, n, *_ = self.a.layouts.field("UClass", link)
                self.a.unfill(self.a.classes[kind] + off, n)
            from native_registry import event_startup
            self.event_depth = event_startup(p)
        self.default_errors = {}
        self.temporary = False
        self.trace = Calls(p, self)
        self.outside = Outside(self.a)
        self.outside.install(self)
        self.budget = 30000
        if self.a.default_at is not None:
            self.a.make_default = self.default
        self.a.make_new = self.new
        self.a.is_actor = self.is_actor
        self.a.uc.hook_add(U.UC_HOOK_BLOCK, self.block)
        self.a.uc.hook_add(U.UC_HOOK_MEM_READ, self.read, begin=HEAP, end=HEAP+HEAP_SIZE-1)
        self.a.uc.hook_add(U.UC_HOOK_MEM_READ | U.UC_HOOK_MEM_WRITE, self.trace.stack_access,
                           begin=image.STACK, end=image.STACK+image.STACK_SIZE-1)
        self.a.uc.ctl_flush_tb()
        self.components = None
        self.linked = False
        self.materials = {}
        self.referenced_parts = set()
        self.graphics = None
        self.level = None
        if self.registry:
            from native_level import Level
            self.budget = 500000
            self.level = Level(self.a)
            self.defaults.update({kind: p for p, (_, kind) in self.level.objects.items()})

    def block(self, uc, address, length, _):
        self.budget -= 1
        if self.budget < 0:
            self.a._stop(Unanswered("block budget at " + self.a.name_of(address)))
        if self.active:
            try:
                self.trace.block(address, length)
            except FAULTS as e:
                self.a._stop(e)
                return
            if self.start <= self.last-1 < self.end:
                self.path.add((self.last, address))
            self.last = address + length

    def read(self, uc, access, address, size, value, _):
        if self.active:
            self.reads.add((address, size))

    def new(self, cls):
        """An object ARK's code makes while it runs, as its class's own constructor leaves it."""
        kind = self.a.class_names[cls]
        if kind.startswith("/"):
            raise Unanswered(f"a new {kind}, whose file is not here")
        return construct(self.a, kind)

    def is_actor(self, cls):
        kind = self.a.class_names.get(cls, "")
        return bool(kind) and not kind.startswith("/") and (
            kind == "AActor" or (0, "AActor") in self.a.layouts.of(kind)[2]
        )

    def default(self, cls):
        """Publish a default object before its own constructor asks for it."""
        a = self.a
        kind = a.class_names[cls]
        if cls in self.default_errors:
            raise Unanswered(self.default_errors[cls])
        if a.filled[cls + a.default_at - HEAP]:
            return a.get(cls, "UClass", "ClassDefaultObject")
        if self.temporary:
            raise image.UnmadeDefault(cls, f"default requested while preparing {kind}")
        flags = a.layouts.enum("EObjectFlags")

        def publish(obj):
            a.set(obj, kind, "ObjectFlags", flags["RF_ClassDefaultObject"] | flags["RF_Public"])
            a.set(obj, kind, "Outer", a.get(cls, "UClass", "Outer"))
            a.set(cls, "UClass", "ClassDefaultObject", obj)

        try:
            return construct(a, kind, before=publish)
        except FAULTS as e:
            a.unfill(cls + a.default_at, 8)
            self.default_errors[cls] = f"default {kind}: {e}"
            raise Unanswered(self.default_errors[cls]) from e

    def instance(self, t):
        """Native UObjects start as the engine constructs them. Keep them between runs, undo each question's writes."""
        if t in self.defaults:
            obj = self.defaults[t]
            if isinstance(obj, str):
                raise Unanswered(obj)
            return obj
        try:
            if t == "UClass" and self.registry:
                obj = self.a.classes["UObject"]
            elif t == GlobalShaders.kind and image.PROGRAM.name == "ShooterGame.exe":
                self.budget = 5000000
                self.shaders = GlobalShaders(self.a)
                obj = self.shaders.obj
            elif self.slate and self.slate.factory(self.a, t):
                obj = self.slate.construct(self, t)
            else:
                if self.components is not None:
                    # Constructing every subobject can take as much work as the
                    # initial world. The function itself retains its own limit.
                    self.budget = 500000
                if self.a.default_at is None:
                    # Sky and cloud constructors calculate atmospheric tables before use.
                    self.budget = 20000000
                first = len(self.a.objects)
                obj = self.make(t)
                if self.components is not None and self.a.layouts.known(t):
                    from native_level import actor_components
                    self.components[obj] = actor_components(self.a, first, obj, t, self.level)
                if self.a.default_at is None:
                    self.places[obj] = receiver_places(self.a, obj, self.size(t))
        except FAULTS as e:
            self.defaults[t] = f"constructor {t}: {e}"
            raise Unanswered(self.defaults[t]) from e
        self.defaults[t] = obj
        return obj

    def fields(self, kind, addr, size):
        """PDB members touched, including bitfields sharing the same byte."""
        for name, (at, n, bit, count, decl) in self.a.layouts.of(kind)[1].items():
            if at < addr+size and addr < at+n:
                if count:
                    t = "bool" if count == 1 else "unsigned int"
                else:
                    # cv qualifiers do not change the stored bits. Keep the
                    # exact template arguments for lookup in the PDB, though.
                    t = decl.removesuffix(name).strip()
                    t = re.sub(r"^(?:(?:const|volatile)\s+)+|(?:\s+(?:const|volatile))+$", "", t)
                yield name, at, n, bit, count, t

    @lru_cache(maxsize=4096)
    def size(self, t):
        if t.endswith(("*", "&")):
            return 8
        if t.startswith("enum "):
            sizes = {n for kind, n, *_ in self.a.layouts._read(t[5:]) if kind == "enum" and n}
            if len(sizes) != 1:
                raise Unanswered("unknown or ambiguous enum width " + t)
            return sizes.pop()
        # Inline allocators can contain a default allocator of their own.
        if re.fullmatch(r"TArray<.+,TSizedDefaultAllocator<32> *>", t):
            return 16
        if t.startswith("TEnumAsByte<"):
            return 1
        return width(t) or self.a.layouts.size(t)

    def make(self, kind):
        """One independent backing store per reference, even for two of the same type."""
        a = self.a
        if kind in a.class_flags or kind in a.class_pointers:
            obj = construct(a, kind, before=(lambda obj: self.level.place(a, kind, obj)) if self.level else None)
            if self.level and hasattr(self.level, "after_place"):
                self.level.after_place(a, kind, obj)
            return obj
        # The program compiled this singleton's constructor to write GUObjectArray directly,
        # regardless of RCX. The registry already installed and populated its only real instance.
        if self.registry and kind == "FUObjectArray":
            return BASE + a.rva("GUObjectArray")
        n = self.size(kind)
        if n > 1024*1024:
            raise Unanswered("object too large " + kind)
        obj = a.alloc(n, kind)
        decorated = "@".join(reversed(kind.split("::")))
        # MSVC encodes access on a constructor. Friends and subclasses can
        # construct receivers whose no-argument entry is not public.
        ctors = [key for access in "QIA" if (key := f"??0{decorated}@@{access}EAA@XZ") in a.by_mangled]
        identity = kind + "::Identity"
        if identity in a.by_name and any(size == n and k == "data" for _, size, k, _ in a.by_name[identity]):
            at = BASE + a.rva(identity)
            if a.unset_from <= at < a.unset_to and not a.set_globals[at-a.data_from]:
                a._initialise(image.UnsetGlobal(at, self.start, "unset " + identity))
            a.write(obj, a.read(at, n))
        elif ctors:
            if len(ctors) != 1:
                raise Unanswered("ambiguous default constructor for " + kind)
            a.call(ctors[0], obj)
        elif a.default_at is None and kind+"::"+kind.rsplit("::", 1)[-1] in a.by_name:
            ctor_name = kind + "::" + kind.rsplit("::", 1)[-1]
            candidates = []
            for r, _, k, m in a.by_name[ctor_name]:
                if k != "func" or not m:
                    continue
                try:
                    sig = self.p.prototype(r, ctor_name, m)
                except Unanswered:
                    continue
                if len(sig.params) == 1 and sig.params[0] in (f"const {kind} &", f"{kind} &", f"{kind} &&"):
                    continue
                candidates.append((m, sig))
            if len(candidates) > 1:
                # Prefer a unique constructor taking only numeric/boolean scalars (e.g. vec4(float, float, float, float)).
                scalar_types = ("bool", "char", "signed char", "unsigned char", "short", "unsigned short",
                                "int", "unsigned int", "long", "unsigned long", "__int64", "unsigned __int64",
                                "size_t", "float", "double")
                scalar_ctors = [c for c in candidates if c[1].params and all(pt in scalar_types for pt in c[1].params)]
                if len(scalar_ctors) == 1:
                    candidates = scalar_ctors
            if len(candidates) != 1:
                raise Unanswered("constructor needs arguments for " + kind)
            mangled, sig = candidates[0]
            making = getattr(self, "_making", None)
            if making is None:
                making = self._making = set()
            if kind in making:
                raise Unanswered("recursive constructor for " + kind)
            making.add(kind)
            try:
                cargs = []
                for pt in sig.params:
                    if pt in ("const char *", "char *"):
                        s = a.alloc(16, note="empty-cstr", keep=True)
                        a.write(s, b"\0")
                        cargs.append(s)
                    elif pt in ("bool", "char", "signed char", "unsigned char", "short", "unsigned short",
                                "int", "unsigned int", "long", "unsigned long", "__int64", "unsigned __int64",
                                "size_t"):
                        cargs.append(0)
                    elif pt in ("float", "double"):
                        cargs.append(0.0)
                    elif pt.endswith("*"):
                        target = pt[:-1].strip()
                        if target.startswith("const "):
                            target = target[6:].strip()
                        if target and target not in making and self.a.layouts.known(target):
                            saved_budget = self.budget
                            try:
                                cargs.append(self.instance(target))
                            except FAULTS:
                                cargs.append(0)
                            finally:
                                self.budget = saved_budget
                        else:
                            cargs.append(0)
                    else:
                        raise Unanswered(f"constructor needs {pt} for {kind}")
                a.call(mangled, obj, *cargs)
            finally:
                making.discard(kind)
        elif f"??_7{kind}@@6B@" in a.by_mangled:
            a.write(obj, struct.pack("<Q", BASE + a.table_of(kind)))
        return obj

    def describe(self, t, v):
        if t == "std::nullptr_t":
            if v:
                raise Unanswered("non-null value in nullptr_t slot")
            return "@;"
        if t == "FName":
            index, number = v & 0xffffffff, v >> 32
            label = self.a.name_of_index.get(index) or self.builtin_names.get(index)
            if label is None:
                raise Unanswered("unregistered name")
            return "n" + quoted(label + (f"_{number-1}" if number else "")) + ";"
        if t.startswith("TEnumAsByte<"):
            return str(v & 255)
        if not t.endswith(("*", "&")):
            if t.startswith("enum "):
                mask = (1 << (8*self.size(t))) - 1
                return str(next((x for x in self.a.layouts.enum(t[5:]).values() if x & mask == v & mask), v & mask))
            return scalar(t, v) if width(t) else self.aggregate(t, v.to_bytes(self.size(t), "little"))
        if not v:
            return "@;"
        if v == self.graphics:
            return "@graphics;"
        if v in self.labels:
            return "@" + self.labels[v] + ";"
        if self.level and v in self.level.objects:
            if v in self.materials or self.components and self.level.objects[v][0].startswith("part"):
                self.referenced_parts.add(v)
            return "@" + self.level.objects[v][0] + ";"
        if self.shaders and v in self.shaders.names:
            return "@shader " + quoted(self.shaders.names[v]) + ";"
        if self.registry and (label := self.registry.labels.get(v) or self.registry.map_pointer(v)):
            return "@" + quoted(label) + ";"
        if v in self.a.class_names:
            return "@class " + quoted(self.a.class_names[v]) + ";"
        if BASE <= v < image.TRAPS:
            symbol = self.a.name_of(v)
            if symbol.startswith("0x") or "+0x" in symbol and not any(
                    r <= v - BASE < r + n for r, n, _, _ in self.a.by_name.get(symbol.rsplit("+0x", 1)[0], ())):
                if self.p.constant_span(v, 1) and (number := self.p.constant_ids.get(v)):
                    return f"@constant{number};"
                if self.a.data_from <= v < self.a.unset_to and (place := self.p.variable_at(v, 1, self.size)):
                    number, offset, _ = place
                    return f"@static{number}" + (f"+{offset}" if offset else "") + ";"
                raise Unanswered("image pointer outside a named symbol")
            if symbol.endswith("::`vcall'"):
                thunks = sorted({r for r, _, k, _ in self.a.by_name[symbol] if k == "func"})
                if len(thunks) > 1:
                    symbol += "#" + str(thunks.index(v - BASE) + 1)
            return "@symbol " + quoted(symbol) + ";"
        if image.STACK <= v < image.STACK + image.STACK_SIZE:
            return f"@stack{image.STACK + image.STACK_SIZE - v};"
        if HEAP <= v < HEAP + HEAP_SIZE:
            for start, n, kind, note in reversed(self.a.objects):
                if start <= v < start+n:
                    if self.level and start in self.level.objects and start not in self.labels:
                        return f"@{self.level.objects[start][0]}+{v-start};"
                    return "@" + self.labels.setdefault(start, "object" + str(len(self.labels))) + (f"+{v-start}" if v != start else "") + ";"
            for start, n, kind, note in reversed(self.a.lasting):
                if start <= v < start+n:
                    if self.level and start in self.level.objects and start not in self.labels:
                        return f"@{self.level.objects[start][0]}+{v-start};"
                    return "@" + self.labels.setdefault(start, "object" + str(len(self.labels))) + (f"+{v-start}" if v != start else "") + ";"
        raise Unanswered(f"pointer outside arguments ({t})")

    def aggregate(self, kind, data):
        """Represent structs by their named fields, never publish arbitrary memory or program bytes."""
        if array := re.fullmatch(r"(.+?) [a-zA-Z_0-9]+((?:\[\d+\])+)", kind):
            base = array[1]
            n = self.size(base)
            if not n or len(data) > 2048 or len(data) % n:
                raise Unanswered("array type " + kind)
            return "[" + ",".join(self.aggregate(base, data[i:i+n]) for i in range(0,len(data),n)) + "]"
        if kind.startswith("TSharedRef<") and not any(data[:8]):
            raise Unanswered("unbound shared reference " + kind)
        if kind == "FName":
            return self.describe(kind, int.from_bytes(data, "little"))
        if kind.startswith(("TArray<", "FString")) and len(data) == 16:
            return contents(self, kind, data)
        if kind.startswith("TArray<") and kind.endswith(">") and not any(data) and len(data) == self.size(kind):
            # A fresh inline array is empty only when its entire storage,
            # secondary pointer, count and capacity are still clear.
            allocator = self.a.layouts.field(kind, "AllocatorInstance")[4]
            if allocator.startswith("TSizedInlineAllocator<"):
                return "[]"
        if kind.startswith(("TWeakObjectPtr<", "TSharedPtr<", "TWeakPtr<")) and not any(data):
            return "@;"
        if kind.startswith(("TEnumAsByte", "enum ")) or len(data) <= 8 and self.a.layouts.enum(kind):
            return str(int.from_bytes(data, "little"))
        if width(kind) == len(data):
            return self.describe(kind, int.from_bytes(data, "little"))
        if len(data) > 512 or not self.a.layouts.known(kind):
            raise Unanswered("field type " + kind)
        parts = []
        field_list = list(self.fields(kind, 0, len(data)))
        float_offsets = {f[1] for f in field_list if f[5] == "float"}
        for name, at, n, bit, count, t in field_list:
            if not n or t == kind:
                raise Unanswered("recursive field " + t)
            part = data[at:at+n]
            if kind == "FTransform" and t == "__m128":
                t = "FQuat" if name == "Rotation" else "FVector"
                part = part[:self.size(t)]
            if t == "float" and at % 8 == 0 and at+8 <= len(data) and (at+4) in float_offsets:
                # A misidentified union can otherwise publish an address as
                # two colour channels, constant across both scratch patterns.
                ptr = int.from_bytes(data[at:at+8], "little")
                if (HEAP <= ptr < HEAP+HEAP_SIZE or image.STACK <= ptr < image.STACK+image.STACK_SIZE
                        or BASE <= ptr < image.TRAPS):
                    raise Unanswered("possible pointer in float field " + kind + "." + name)
            if count:
                value = scalar(t, int.from_bytes(part, "little") >> bit & ((1 << count)-1))
            else:
                value = self.aggregate(t, part)
            parts.append(name+"="+value)
        if not parts:
            raise Unanswered("opaque field " + kind)
        return "(" + kind.removeprefix("F") + " " + ",".join(parts) + ")"

    def storage(self, sig):
        kind = sig.result
        if kind == "void" or width(kind):
            return False
        return sig.member or self.size(kind) not in (1, 2, 4, 8) or f"{kind}::{kind}" in self.a.by_name

    def prepare(self):
        a, sig = self.a, self.sig
        self.labels = {self.obj: "this"} if self.obj else {}
        self.buffers = {}
        self.offsets = {}
        self.pointed = {}
        self.ret = 0
        if sig.result != "void" and not width(sig.result):
            n = self.size(sig.result)
            # x64 member functions return user types via a buffer immediately after this.
            if self.storage(sig):
                self.ret = a.alloc(n, sig.result)
                self.labels[self.ret] = "result"
        args = []
        for i, t in enumerate(sig.params):
            if self.graphics and t == "FRHICommandBase *" and self.kind.startswith("FRHICommand<"):
                from native_graphics import command_type
                concrete = command_type(self.p, self.kind)
                at = self.make(concrete)
                a.set(at, concrete, "ExecuteAndDestructPtr", self.start)
                self.buffers[i] = (at, concrete, self.size(concrete))
                self.pointed[i] = at
                args.append(at)
            elif t.endswith("*"):
                args.append(0)
            elif width(t) and not t.endswith("&"):
                args.append(values(a, t, set(), set())[0] if t.startswith("enum ") else 0)
            else:
                kind = t.removesuffix("&").strip()
                if kind.startswith("TArray<") and not a.layouts.known(kind):
                    # Public signatures close nested templates with >>. CodeView
                    # often spells the same type with spaces between the brackets.
                    matches = [name for name in self.p.layout_aliases.get(layout_key(kind), ()) if a.layouts.known(name)]
                    if len(matches) == 1:
                        kind = matches[0]
                if self.slate and kind.replace(" ", "") == "TSharedRef<SWidget,0>":
                    # The borrowed reference and the caller's owning copy are
                    # distinct. The callee can release the latter before return.
                    loc = self.slate.parent if t.endswith("&") else self.slate.owned
                    if loc in self.labels:
                        raise Unanswered("repeated widget reference argument")
                else:
                    loc = self.make(kind)
                    if self.slate and kind == "FPaintArgs":
                        self.slate.paint_args(a, loc)
                length = self.size(kind)
                if not t.endswith("&") and length in (1, 2, 4, 8):
                    args.append(int.from_bytes(a.read(loc, length), "little"))
                else:
                    self.buffers[i] = (loc, kind, length)
                    self.labels[loc] = f"arg{i}"
                    args.append(loc)
        self.roots = self.labels.copy()
        return args

    def optional_default(self, cls):
        """A failed extra pointer sample must not discard a null input or its startup request."""
        try:
            self.default(cls)
        except Unanswered:
            # default records the construction error. A required argument will still report it.
            if cls not in self.default_errors:
                raise

    def pointers(self, args, *, optional=False):
        """Try a compatible receiver, its class, or independent typed storage."""
        a = self.a
        given = args.copy()
        bases = {self.kind}
        if self.obj:
            bases.update(k for offset, k in a.layouts.of(self.kind)[2] if not offset)
        for i, t in enumerate(self.sig.params):
            if not t.endswith("*") or i in self.pointed and args[i] == self.pointed[i]:
                continue
            kind = t[:-1].strip()
            slot = i + int(self.sig.member) + int(bool(self.ret))
            # Memory without a type, such as a tree node's own: as much as the function touches.
            extent = byte_range(self.p, self.start, self.end, slot) if kind in ("void", "unsigned char") else None
            if not extent and kind in ("void", "unsigned char"):
                extent = self.reach(given, i)
            if kind == "void" or extent and extent[1] > 1:
                if extent:
                    offset, n = extent
                    before = max(-offset, 0)
                    base = a.alloc(before+max(offset+n, 1), note="pointer argument", zero=False) + before
                    a.write(base+offset, bytes(n))
                    self.offsets[i] = offset
                    self.buffers[i] = (base+offset, f"unsigned char data[{n}]", n)
                    self.pointed[i] = base
                    given[i] = base
            elif self.obj and kind in bases:
                given[i] = self.obj
            elif kind == "UClass" and self.registry:
                # Static methods need an actual registered class too. A default
                # instance of UClass has no corresponding registration.
                given[i] = a.classes[self.kind] if self.obj and self.kind in a.classes else a.classes["UObject"]
            elif self.level and kind in self.level.by_type:
                given[i] = self.level.by_type[kind]
            elif kind in a.class_flags or kind in a.class_pointers:
                # Another object it works with, as that class's own constructor leaves one.
                cls = engine_calls.class_of(a, kind)
                extra = optional or given != args
                if extra and cls in self.default_errors:
                    continue
                try:
                    at = self.default(cls)
                except image.UnmadeDefault as needed:
                    if extra:
                        needed.maker = self.optional_default
                    raise
                self.pointed[i] = at
                if a.layouts.known(kind) and (self.size(kind) > 256 or self.linked):
                    self.buffers[i] = (at, kind, self.size(kind))
                given[i] = at
            elif not kind.endswith(("*", "&")):
                try:
                    n = self.size(kind)
                    if not 0 < n <= 256:
                        continue
                    at = self.make(kind)
                    self.aggregate(kind, a.read(at, n))
                except image.UnmadeDefault:
                    raise
                except FAULTS:
                    continue
                self.buffers[i] = (at, kind, n)
                self.pointed[i] = at
                given[i] = at
        return given

    def reach(self, args, i):
        """Where in memory without a type the function reads or writes, found by letting it: each read of a byte nobody set says
        where the next one is. A tree node that is due at a time keeps that time in front of its own memory."""
        a = self.a
        first = a.alloc(320, note="pointer argument", zero=False)
        base, end = first+64, first+320
        given, seen = [*args[:i], base, *args[i+1:]], set()
        for _ in range(64):
            try:
                self.observe(given)
            except (image.UnmadeDefault, image.UnsetGlobal):
                raise
            except image.Unfilled as e:
                if not first <= e.address <= end-e.size:
                    break
                seen.update(range(e.address-base, e.address-base+e.size))
                a.write(e.address, bytes(e.size))
                continue
            except FAULTS:
                pass
            seen.update(k-base for at, n in self.wrote for k in range(at, at+n) if first <= k < end)
            break
        return (min(seen), max(seen)-min(seen)+1) if seen else None

    def buffer(self, i):
        at, kind, n = self.buffers[i]
        value = self.aggregate(kind, self.a.read(at, n))
        if i in self.offsets:
            return f"(Bytes Offset={self.offsets[i]},Data={value})"
        return value

    def run(self, args, probe=False):
        added = []
        try:
            while True:
                try:
                    return self.compare_runs(args, probe)
                except IndirectObject as retry:
                    if len(added) >= 16:
                        raise Unanswered("more than 16 indirect objects")
                    at, extent, kind, registered = retry.args
                    prefix = "peer" if registered else "indirect"
                    used = {label for label, _ in self.level.objects.values()}
                    label = next(f"{prefix}{i}" for i in range(len(used)+1) if f"{prefix}{i}" not in used)
                    self.level.objects[at] = label, kind
                    self.level.regions.append((at, extent, label, kind))
                    added.append(at)
        finally:
            for at in reversed(added):
                self.level.regions.pop()
                del self.level.objects[at]

    def compare_runs(self, args, probe):
        """Unused registers and stack space are not inputs to a C++ function."""
        self.outside.check_comparison = False
        self.scratch(0)
        first = self.observe(args, StackProbe(0) if probe else None)
        self.outside.check_comparison = True
        self.scratch(0x51)
        try:
            second = self.observe(args, StackProbe(0x51) if probe else None)
        except image.UnmadeDefault:
            raise
        except FAULTS as e:
            raise Unanswered(f"changed scratch state: {e}") from e
        finally:
            self.outside.check_comparison = False
        for what, left, right in zip(("inputs", "effects", "path"), first, second):
            if left != right:
                if what == "effects" and not probe and first[2] == second[2]:
                    return self.compare_runs(args, probe=True)
                raise Unanswered(f"{what} depend on unused registers or stack")
        return first

    def scratch(self, byte):
        # A CPU context holds registers only. Never restore the heap, image,
        # hooks or arguments from a different question or a different emulator.
        if byte not in self.scratch_states:
            self.scratch_states[byte] = self.scratch_image(byte)
        registers, stack = self.scratch_states[byte]
        self.a.uc.context_restore(registers)
        self.a.uc.mem_write(image.STACK + image.STACK_SIZE - 0x20000, stack)

    def scratch_image(self, byte):
        # Set only before entering from the top level. The x64 call path then
        # writes all live arguments, the return address and the stack pointer.
        uc, x = self.a.uc, image.X
        for reg in (x.UC_X86_REG_RAX, x.UC_X86_REG_RBX, x.UC_X86_REG_RCX, x.UC_X86_REG_RDX,
                    x.UC_X86_REG_RSI, x.UC_X86_REG_RDI, x.UC_X86_REG_RBP, x.UC_X86_REG_R8,
                    x.UC_X86_REG_R9, x.UC_X86_REG_R10, x.UC_X86_REG_R11, x.UC_X86_REG_R12,
                    x.UC_X86_REG_R13, x.UC_X86_REG_R14, x.UC_X86_REG_R15):
            uc.reg_write(reg, byte * 0x0101010101010101)
        for reg in XMM:
            uc.reg_write(reg, byte * 0x01010101010101010101010101010101)
        # Vary the arithmetic flags as well, keeping the ABI direction flag clear.
        arithmetic = 0x8d5  # OF, SF, ZF, AF, PF, CF
        flags = uc.reg_read(x.UC_X86_REG_EFLAGS) & ~arithmetic
        uc.reg_write(x.UC_X86_REG_EFLAGS, flags | (arithmetic if byte else 0))
        return uc.context_save(), bytes([byte]) * 0x10400

    def container_fields(self, targets, accesses):
        """Read named array payloads before rollback releases their storage."""
        fields = set()
        for p, kind, extent in targets:
            for address, size in accesses:
                if p <= address < p+extent:
                    for _, offset, n, _, _, t in self.fields(kind, address-p, size):
                        if (n == 16 and (t == "FString" or t.startswith("TArray<"))) or t.startswith(("TTransArray<", "TIndirectArray<")):
                            fields.add((p+offset, t))
        return fields

    def container_value(self, address, kind):
        if kind.startswith("TIndirectArray<"):
            offset, _, _, _, decl = self.a.layouts.field(kind, "Array")
            value = self.container_value(address+offset, decl.removesuffix(" Array"))
            return f"(IndirectArray Array={value})"
        if kind.startswith("TTransArray<"):
            bases = [t for offset, t in self.a.layouts.of(kind)[2] if offset == 0 and t.startswith("TArray<")]
            if len(bases) != 1:
                raise Unanswered("ambiguous array base " + kind)
            value = self.container_value(address, bases[0])
            owner = self.describe("UObject *", self.a.get(address, kind, "Owner"))
            return f"(TransArray Items={value},Owner={owner})"
        data = self.a.read(address, 16)
        pointer, _, capacity = struct.unpack("<Qii", data)
        value = self.aggregate(kind, data)
        if pointer or capacity:
            return f"(Container Data={value},Capacity={capacity},Storage={self.describe('void *', pointer)})"
        return value

    def static_change(self, at, size, changes):
        """Reassemble split stores only for one complete, unambiguous PDB variable.
        Each fragment is the final value captured before the emulator rolled back."""
        place = self.p.variable_at(at, size, self.size)
        if not place:
            return
        index, offset, kind = place
        start, extent = at-offset, self.size(kind)
        if not 0 < extent <= 256:
            return
        parts = set()
        now, covered = bytearray(extent), bytearray(extent)
        for (address, n), data in changes.items():
            pos = address-start
            if pos < extent and pos+n > 0:
                if pos < 0 or pos+n > extent:
                    return
                parts.add((address, n))
                now[pos:pos+n] = data
                covered[pos:pos+n] = bytes([1])*n
        if not all(covered):
            return
        old = self.a.read(start, extent)
        if kind == "FString" or kind.startswith("TArray<"):
            # A payload or spare capacity needs its own lifetime and identity.
            if extent != 16 or any(old) or any(now):
                return
        elif not width(kind) and kind != "FName":
            # No unions, bit padding, opaque tails or nested allocations.
            end = 0
            for _, pos, n, _, bits, t in sorted(self.fields(kind, 0, extent), key=lambda f: f[1]):
                if pos != end or bits or SIZES.get(t) != n:
                    return
                end += n
            if end != extent:
                return

        def value(data):
            if kind.endswith(("*", "&")):
                pointer = int.from_bytes(data, "little")
                if self.p.constant_span(pointer, 1) and self.a.name_of(pointer) == "`string'":
                    # The public name is shared by different string literals.
                    if number := self.p.constant_ids.get(pointer):
                        return f"@constant{number};"
                    raise Unanswered("unnumbered literal in static storage")
            return self.aggregate(kind, data)

        name = self.p.scalars[start][0] if start in self.p.scalars else f"static{index}"
        return parts, ".global."+name, value(old), value(bytes(now))

    def observe(self, args, probe=None):
        a = self.a
        self.budget = 16384
        self.path, self.reads, self.last = set(), set(), 0
        mark = a.mark()
        self.trace.reset()
        self.referenced_parts.clear()
        self.outside.reset()
        self.labels = self.roots.copy()
        self.payloads, self.decoding = set(), set()
        buffers = {i: b for i, b in self.buffers.items() if args[i] == b[0]-self.offsets.get(i, 0)}
        # Only arguments of this call own labels. A null trial must not
        # rename later allocations just because another trial supplied an object.
        for i, at in self.pointed.items():
            if args[i] == at and self.labels.setdefault(at, f"arg{i}") != f"arg{i}":
                # Several slots can carry the same class default. Record its
                # fields once and describe subsequent slots by their identity.
                buffers.pop(i, None)
        self.live_buffers = buffers
        # Describe registered pointer arguments by the fields observed even
        # when the object is small. It must retain its argument identity.
        sparse = {i for i, (_, kind, n) in buffers.items()
                  if (n > 256 or self.sig.params[i] == "FRHICommandBase *" and kind != "FRHICommandBase"
                      or i in self.pointed and (kind in a.class_flags or kind in a.class_pointers))
                  and not kind.startswith("TArray<") and a.layouts.known(kind)}
        this = self.places.get(self.obj, {}).get(self.start, self.obj)
        before, given = [self.binding], [this] if this else []
        if self.ret:
            given.append(self.ret)
        for i, (t, v) in enumerate(zip(self.sig.params, args)):
            if i in sparse:
                before.append(None)
            elif i in buffers:
                before.append(self.buffer(i))
            else:
                before.append(self.describe(t, v))
            if t in ("float", "double") and len(given) < 4:
                a.uc.reg_write(XMM[len(given)], v)
            given.append(v)
        if this != self.obj:
            before.append(f".ReceiverOffset={this-self.obj}")
        string = self.obj and self.kind == "FString"
        if string:
            before.append(".Data=" + self.aggregate("FString", a.read(self.obj, 16)))
        # Capture writes to persistent allocations above the temporary arena as well.
        a.journal, a.began = {}, HEAP+HEAP_SIZE
        self.active = True
        a.stack_probe = probe
        try:
            raw = a._call(self.start, given, "int", require_return=True)
            if any(self.outside.held.values()):
                raise Unanswered("critical section still held after return")
            self.trace.check_saved()
            if self.trace.pending:
                raise Unanswered(next(iter(self.trace.pending.values())))
            result = self.sig.result
            if result in ("float", "double"):
                raw = a.uc.reg_read(XMM[0])
            if self.ret:
                if raw != self.ret:
                    raise Unanswered("return storage mismatch " + result)
                answer = self.aggregate(result, a.read(self.ret, self.size(result)))
            elif result == "void":
                answer = "-"
            else:
                answer = self.describe(result, raw & ((1 << (8*self.size(result)))-1))
            for ptr, length in self.trace.released.items():
                if any(a.filled[ptr-HEAP:ptr-HEAP+length]):
                    raise Unanswered("write after free")
                if result.endswith(("*", "&")) and ptr <= raw < ptr+length:
                    raise Unanswered("returned released storage")
                self.payloads.add((ptr, length))
            for ptr, length, _, note in a.objects[mark[1]:]:
                if note == "text":
                    self.payloads.add((ptr, length))
            calls = self.trace.heard
            written = set(a.journal)
            changes = {(at, size): a.read(at, size) for at, size in written}
            created = returned_fields(self, raw, mark, written)
            outputs = {i: self.buffer(i) for i in buffers if i not in sparse}
            targets = [buffers[i] for i in sparse]
            if self.obj and not string:
                targets.append((self.obj, self.kind, self.size(self.kind)))
            if self.level:
                targets.extend((p, t, n) for p, n, _, t in self.level.regions if p != self.obj)
            fields = self.container_fields(targets, written | self.reads)
            containers = {field: self.container_value(*field) for field in sorted(fields)}
            if string:
                after = self.aggregate("FString", a.read(self.obj, 16))
        finally:
            self.active = False
            a.stack_probe = None
            self.wrote = set(a.journal or ())
            a._start_over(mark, [], [])
            a.began = 0
        writes = created + [f"arg{i}={now}" for i, now in outputs.items() if now != before[i+1]]
        self.containers = {key: (self.container_value(*key), end) for key, end in containers.items()}
        payloads, self.payloads = self.payloads, None
        if string and ".Data="+after != before[-1]:
            writes.append(".Data="+after)
        touched = set()
        if self.obj and self.kind == "FName":
            # The emulator's name services can read the receiver from a handler
            # without a CPU load. Its two PDB fields are still inputs.
            touched.update(self.fields("FName", 0, self.size("FName")))
        if self.registry and self.obj in self.registry.classes:
            before.append(".RegisteredClass=@class " + quoted(self.registry.classes[self.obj]) + ";")
        if self.shaders and self.obj == self.shaders.obj:
            before.append(".Shaders=@asset " + quoted(self.shaders.cache.name) + ";")
        members = {i: set() for i in sparse}
        surrounding = set()
        static_parts = set()
        for at, size in sorted(self.reads | written):
            if (at, size) in static_parts:
                continue
            if string and self.obj <= at and at+size <= self.obj+16:
                continue
            if any(p <= at and at+size <= p+n for p, n in payloads):
                continue
            if at == self.graphics and size == 8 and (at, size) not in written:
                continue
            if (at, size) in self.trace.service_reads and (at, size) not in written:
                continue
            if at == self.event_depth and size == 4 and changes.get((at, size)) == bytes(size):
                # ProcessEvent balances the nesting count, including nested dispatches.
                continue
            if a.data_from <= at < a.unset_to and (at, size) in written and (entry := self.p.scalars.get(at)):
                name, t = entry
                if t in SIZES and SIZES[t] == size:
                    old = scalar(t, int.from_bytes(a.read(at, size), "little"))
                    new = scalar(t, int.from_bytes(changes[at, size], "little"))
                    before.append(f".global.{name}={old}")
                    if old != new:
                        writes.append(f".global.{name}={new}")
                    continue
            if a.data_from <= at < a.unset_to and (at, size) in written:
                change = self.static_change(at, size, changes)
                if change:
                    parts, name, old, new = change
                    static_parts.update(parts)
                    before.append(f"{name}={old}")
                    if old != new:
                        writes.append(f"{name}={new}")
                    continue
            if self.registry and (at, size) not in written and (
                    self.registry.contains(at, size) or self.registry.registered_read(self, at, size)):
                continue
            if self.shaders and self.obj == self.shaders.obj and self.shaders.contains(at, size):
                if (at, size) in written and changes[at, size] != a.read(at, size):
                    raise Unanswered("mutation of the loaded global shader map")
                continue
            if self.ret and self.ret <= at < self.ret + self.size(result):
                continue
            arg = next((i for i, (p, _, n) in buffers.items() if p <= at and at+size <= p+n), None)
            if arg is not None:
                if arg in sparse:
                    p, kind, _ = buffers[arg]
                    fields = list(self.fields(kind, at-p, size))
                    if not fields:
                        if at == p and size == 8 and (at, size) not in written and BASE <= a.u64(at) < image.TRAPS:
                            continue
                        if secondary_table(a, kind, p, at, size, written):
                            continue
                        raise Unanswered(f"no field at argument {arg} {kind}+{at-p:#x}")
                    members[arg].update(fields)
                continue
            if not self.obj or not self.obj <= at < self.obj + a.layouts.size(self.kind):
                if self.level:
                    all_regions = self.level.regions + getattr(a, "cdo_regions", [])
                    region = next(((p, label, t) for p, n, label, t in all_regions if p <= at and at+size <= p+n), None)
                    if region:
                        p, label, kind = region
                        fields = list(self.fields(kind, at-p, size))
                        if not fields and at == p and size == 8 and (at, size) not in written:
                            continue
                        if not fields:
                            if secondary_table(a, kind, p, at, size, written):
                                continue
                            raise Unanswered(f"no field at {kind}+{at-p:#x}")
                        if label.startswith(("indirect", "peer")) and any(
                                not any(offset <= i < offset+n for _, offset, n, *_ in fields)
                                for i in range(at-p, at-p+size)):
                            raise Unanswered(f"unnamed bytes at {kind}+{at-p:#x}")
                        surrounding.update((label, p, field) for field in fields)
                        continue
                    if self.linked and (obj := existing_object(self, at, size)):
                        raise IndirectObject(*obj)
                if (at, size) in written and changes[at, size] != a.read(at, size):
                    raise Unanswered("indirect write " + a.label(at))
                raise Unanswered("indirect read " + a.label(at))
            fields = list(self.fields(self.kind, at-self.obj, size))
            if not fields:
                if at == self.obj and size == 8 and (at, size) not in written and BASE <= a.u64(at) < image.TRAPS:
                    continue
                if secondary_table(a, self.kind, self.obj, at, size, written):
                    continue
                raise Unanswered(f"no field at {self.kind}+{at-self.obj:#x}")
            touched.update(fields)
        self.observed = members
        for i in sorted(members):
            p, kind, _ = buffers[i]
            if not members[i] and i in self.pointed:
                # A pointer can be stored or forwarded without dereferencing
                # it. Its identity is the entire input in that case.
                before[i+1] = self.describe(self.sig.params[i], p)
                continue
            old, new = [], []
            for field in sorted(members[i]):
                was, now = self.field_change(p, field, changes)
                old.append(f"{field[0]}={was}")
                new.append(f"{field[0]}={now}")
            label = kind.removeprefix("F").replace(" ", "_")
            if i in self.pointed and (kind in a.class_flags or kind in a.class_pointers):
                label = "@" + label
            before[i+1] = "(" + label + " " + ",".join(old) + ")"
            if old != new:
                writes.append(f"arg{i}=(" + label + " " + ",".join(new) + ")")
        self.vary = []
        self.pointer_fields = []
        self.payloads = set()
        try:
            for field in sorted(touched):
                name, at, n, _, count, t = field
                old, new = self.field_change(self.obj, field, changes)
                if old != new or old not in NOTHING_FRAME_VALUES:
                    before.append(f".{name}={old}")
                if old != new:
                    writes.append(f".{name}={new}")
                if ((width(t) and (count or width(t) == n) or enum_members(a, t))
                        and not t.endswith(("*", "&"))
                        and not name.startswith(("Num", "MaxElements", "ObjectFlags", "InternalIndex", "ComparisonIndex"))):
                    self.vary.append((name, t))
                elif (t.endswith("*") and not t.endswith("**") and n == 8 and count == 0
                      and not name.startswith("__") and name not in ("Class", "Outer")
                      and a.u64(self.obj + at) == 0 and (kind := self.pointer_kind(t))):
                    self.pointer_fields.append((name, at, n, kind))
        finally:
            self.payloads = None
        if self.components:
            for p, n, label, kind in self.components.get(self.obj, ()):
                if p in self.referenced_parts or any(obj == p for _, obj, _ in surrounding):
                    offset, size, *_ = a.layouts.field(kind, "Class")
                    surrounding.update((label, p, f) for f in self.fields(kind, offset, size))
        for p, label in self.materials.items():
            if p in self.referenced_parts or any(obj == p for _, obj, _ in surrounding):
                for field in ("Class", "MaterialDomain"):
                    offset, size, *_ = a.layouts.field("UMaterial", field)
                    surrounding.update((label, p, f) for f in self.fields("UMaterial", offset, size))
        if self.linked:
            for p, _, label, kind in self.level.regions:
                if label.startswith("indirect"):
                    before.append(f".{label}.vftable=@table " + quoted(kind) + ";")
                if label.startswith("peer") and p not in self.materials:
                    offset, size, *_ = a.layouts.field(kind, "Class")
                    surrounding.update((label, p, f) for f in self.fields(kind, offset, size))
        for label, p, field in sorted(surrounding):
            if label.startswith(("indirect", "peer")):
                start = p - HEAP + field[1]
                if not all(a.filled[start:start+field[2]]):
                    raise Unanswered(f"partial input field {label}.{field[0]}")
            old, new = self.field_change(p, field, changes)
            if old != new or old not in NOTHING_FRAME_VALUES:
                before.append(f".{label}.{field[0]}={old}")
            if old != new:
                writes.append(f".{label}.{field[0]}={new}")
        before.extend(self.outside.inputs)
        return "|".join(before), "|".join([answer, *sorted(writes), *calls]), self.path

    def field_change(self, obj, field, changes):
        """Reconstruct one named field from every overlapping write after rollback."""
        _, at, n, bit, count, t = field
        place = obj + at
        if (place, t) in self.containers:
            return self.containers[place, t]
        was = bytearray(self.a.read(place, n))
        now = was.copy()
        for (address, _), data in changes.items():
            lo, hi = max(place, address), min(place+n, address+len(data))
            if lo < hi:
                now[lo-place:hi-place] = data[lo-address:hi-address]

        def show(data):
            if t == "FLatentActionManager" and self.level and data == self.level.empty_delays:
                return "(LatentActionManager ObjectToActionListMap=[],ProcessedThisFrame=[],ObjectsToRemove=[])"
            if obj == self.obj and self.kind == "FName" and field[0] == "ComparisonIndex":
                # A name assigned while loading this particular batch has no
                # portable numeric ID. Preserve its identity, not the slot.
                return self.describe("FName", int.from_bytes(data, "little"))
            if obj == self.obj and self.kind == "FTransform" and t == "__m128":
                logical = "FQuat" if field[0] == "Rotation" else "FVector"
                return self.aggregate(logical, data[:self.size(logical)])
            if count:
                return scalar(t, (int.from_bytes(data, "little") >> bit) & ((1 << count)-1))
            return self.aggregate(t, data)
        return show(was), show(now)

    def ask(self, name, variant=None, server_family=None):
        a = self.a
        self.rpc = server_family in ("client call", "server call")
        self.tick = server_family == "timed" and name.rsplit("::", 1)[-1] in ("Tick", "TickActor", "ReceiveTick", "TickComponent")
        self.budget = 500000
        r, size, sig = self.p.body(name, variant)
        self.sig, self.kind = sig, sig.owner or name.rsplit("::", 1)[0]
        if sig.member and not a.layouts.known(self.kind):
            self.kind = self.kind.replace("___ptr64", "").replace("_*", " *").replace("_>", " >")
        self.start, self.end = BASE+r, BASE+r+size
        native = name.replace("::", "::exec") in a.by_name
        self.binding = ("exec" if sig.member else "exec-static") if native else ("member" if sig.member else "static")
        if variant is not None:
            # An exec thunk alone cannot identify which C++ overload it calls.
            self.binding = ("member" if sig.member else "static") + f"|^{variant}"
        # A constructor is asked on fresh storage. Ordinary methods need a constructed receiver.
        method = name.rsplit("::", 1)[-1]
        building = sig.member and (sig.constructor or method == self.kind.rsplit("::", 1)[-1])
        try:
            self.obj = self.instance(self.kind) if sig.member and not building else 0
            placed = self.batch(r, size, building)
        except FAULTS as first:
            if building or not sig.member or self.kind not in a.class_flags and self.kind not in a.class_pointers:
                raise
            # A class default is a valid receiver even when an ordinary actor needs a level.
            # Allocate it outside the argument arena so UClass never points into released memory.
            self.budget = 30000
            try:
                self.obj = self.default(engine_calls.class_of(a, self.kind))
                return self.batch(r, size, False)
            except FAULTS as second:
                if str(first) == str(second):
                    raise
                raise Unanswered(f"{first} / class default: {second}") from second

        if not self.rpc or not sig.member or building or self.kind not in a.classes:
            return placed
        # A newly available placed actor must not displace its class-default
        # questions. Both are constructed by ARK and can take different paths.
        original = self.obj
        try:
            self.budget = 30000
            self.obj = self.default(a.classes[self.kind])
            if self.obj == original:
                return placed
            extra, edges, reached = self.batch(r, size, False)
        except FAULTS:
            # As in scenarios(), a different receiver may be unconstructible.
            # Only edges actually traversed contribute to coverage.
            return placed
        finally:
            self.obj = original
        rows, expected, seen = placed
        if edges != expected or any(k in rows and rows[k] != v for k, v in extra.items()):
            raise Unanswered("inconsistent RPC batches for placed and default receivers")
        rows.update(extra)
        return rows, edges, seen | reached

    def empty_links(self, obj, owner):
        """Only a whole, unambiguous UObject pointer read from the receiver."""
        a = self.a
        abstract = a.layouts.enum("EClassFlags").get("CLASS_Abstract")
        for addr, size in sorted(self.reads):
            at = addr-obj
            if size != 8 or not 0 <= at <= self.size(owner)-8 or a.u64(addr):
                continue
            fields = list(self.fields(owner, at, size))
            if len(fields) != 1:
                continue
            name, offset, n, _, bits, decl = fields[0]
            if offset != at or n != size or bits or not decl.endswith("*"):
                continue
            kind = decl[:-1].strip()
            if kind in ("UObject", "UClass", self.kind, owner) or kind not in a.class_flags:
                continue
            if kind not in self.level.by_type and (abstract is None or a.class_flags[kind][0] & abstract):
                continue
            if a.layouts.known(kind) and (0, "UObject") in a.layouts.of(kind)[2]:
                yield addr, kind

    def linked_questions(self, r, size):
        """Retry with constructed objects for empty fields, restoring each link even on a fault."""
        a = self.a
        linked = []
        samples = []
        regions = []
        self.reads = set()
        try:
            while True:
                try:
                    rows, edges, reached = self.questions_for_object(r, size, False)
                    break
                except FAULTS:
                    if len(linked) >= 6:
                        raise
                    choices = list(self.empty_links(self.obj, self.kind))
                    for obj, _, _, owner in regions:
                        choices.extend(self.empty_links(obj, owner))
                    if not choices:
                        raise
                    for addr, kind in choices:
                        self.budget = 500000
                        at = self.level.by_type.get(kind) or self.instance(kind)
                        if at == self.obj or not a.classes.get(kind) or a.get(at, kind, "Class") != a.classes[kind]:
                            continue
                        if at not in self.level.objects:
                            label = f"peer{len(self.materials)+len(regions)}"
                            region = at, self.size(kind), label, kind
                            self.level.objects[at] = label, kind
                            self.level.regions.append(region)
                            regions.append(region)
                        linked.append(addr)
                        if kind == "UMaterial" and self.materials:
                            samples.append((addr, at))
                        a.write(addr, struct.pack("<Q", at))
                        break
                    else:
                        raise
                    self.reads = set()
            # Vary one link at a time with the cooked objects of its declared
            # class. Preserve every distinct frame even for branchless getters.
            for addr, original in samples:
                for sample in self.materials:
                    a.write(addr, struct.pack("<Q", sample))
                    try:
                        extra, other, hit = self.questions_for_object(r, size, False)
                    except FAULTS:
                        continue
                    finally:
                        a.write(addr, struct.pack("<Q", original))
                    if other != edges or any(k in rows and rows[k] != v for k, v in extra.items()):
                        raise Unanswered("conflicting results for a cooked object link")
                    rows.update(extra)
                    reached.update(hit)
            return rows, edges, reached
        finally:
            for addr in linked:
                a.write(addr, bytes(8))
            for at, *_ in reversed(regions):
                del self.level.objects[at]
                self.level.regions.pop()

    def batch(self, r, size, building):
        def ask_receiver():
            if self.linked and self.obj and not building and self.defaults.get(self.kind) == self.obj:
                return self.linked_questions(r, size)
            return self.questions_for_object(r, size, building)

        parts = self.components.get(self.obj) if self.components else None
        if not parts:
            return ask_receiver()
        # Keep the names local to this receiver, including across retries.
        self.level.regions.extend(parts)
        for at, _, label, kind in parts:
            self.level.objects[at] = label, kind
        try:
            return ask_receiver()
        finally:
            del self.level.regions[-len(parts):]
            for at, *_ in parts:
                del self.level.objects[at]

    def questions_for_object(self, r, size, building):
        a = self.a
        for _ in range(32):
            mark = a.mark()
            self.temporary = True
            try:
                if building:
                    self.obj = a.alloc(a.layouts.size(self.kind), self.kind)
                return self.scenarios(r, size, building)
            except (image.UnmadeDefault, image.UnsetGlobal) as e:
                needed = e
            finally:
                self.temporary = False
                a.release(mark)
            self.budget = 30000
            if isinstance(needed, image.UnmadeDefault):
                if self.components is not None:
                    self.budget = 500000
                (needed.maker or self.default)(needed.cls)
            else:
                a._initialise(needed)
        raise Unanswered("more than 32 class defaults or globals requested")

    def scenarios(self, r, size, building):
        """Keep the original question and also try data-bearing arguments, even if empty inputs failed."""
        a = self.a
        rows, reached, failed = {}, set(), []
        startup = None
        receiver = self.obj and not building and self.kind in ("FString", "FName", "FTransform", "FQuat", "FVector")
        original = a.read(self.obj, self.size(self.kind)) if receiver else None
        variable = receiver or any(t.startswith(("FString", "FName", "FTransform", "FVector", "FQuat", "TArray<")) for t in self.sig.params)
        methods = []
        if self.registry and self.obj and "FName" in self.sig.params:
            cls = self.obj if self.kind == "UClass" else a.classes.get(self.kind)
            methods = self.registry.methods.get(cls, [])[:3]
        for index in range(-1, 3 + len(methods) if variable else 0):
            mark = a.mark()
            try:
                given = self.prepare()
                if index >= 3:
                    for i, t in enumerate(self.sig.params):
                        if t == "FName":
                            given[i] = int.from_bytes(engine_calls.name_bytes(a, methods[index-3]), "little")
                elif index >= 0:
                    changed = self.samples.fill(self, given, index)
                    if receiver:
                        data = self.samples.data(self, self.kind, index)
                        if data is not None:
                            if len(data) != len(original):
                                raise Unanswered("sample layout mismatch for "+self.kind)
                            a.write(self.obj, data)
                            changed = True
                    if not changed:
                        break
                if rows:
                    inputs, out, hit = self.run(given)
                    more, covered = {inputs: out}, hit & edges
                    if edges - (reached | covered):
                        try:
                            extra, same_edges, extra_covered = self.questions(given, r, size)
                        except FAULTS:
                            pass
                        else:
                            if same_edges != edges:
                                raise Unanswered("different edges for the same sampled frame")
                            more.update(extra)
                            covered |= extra_covered
                else:
                    more, edges, covered = self.questions(given, r, size)
            except image.UnmadeDefault:
                raise
            except image.UnsetGlobal as error:
                if any(r not in a.initialised for r in a.initialisers.get(error.address, ())):
                    raise
                # Let the emulator prove whether this read is of a startup
                # constant, a local guard, or a variable set only by its reader.
                # Do so after releasing the temporary allocations.
                if startup is None:
                    startup = error
                failed.append(str(error))
                continue
            except FAULTS as error:
                failed.append(str(error))
                continue
            finally:
                if receiver:
                    a.write(self.obj, original)
                a.release(mark)
                self.payloads = None
            if any(k in rows and rows[k] != v for k, v in more.items()):
                raise Unanswered("different effects for the same sampled frame")
            rows.update(more)
            reached.update(covered)
        if not rows:
            if startup is not None and len(set(failed)) == 1:
                raise startup
            raise Unanswered(" / sampled: ".join(dict.fromkeys(failed)))
        return rows, edges, reached

    def pointer_kind(self, t):
        kind = t[:-1].strip()
        if kind.startswith("const "):
            kind = kind[6:].strip()
        if not kind or kind in ("void", "char", "wchar_t", "unsigned char", "signed char", "short",
                                "unsigned short", "int", "unsigned int", "long", "unsigned long",
                                "float", "double") or "(" in kind:
            return None
        if kind in self.a.class_flags or kind in self.a.class_pointers:
            return kind
        return None

    def pointer_candidates(self, kind):
        a = self.a
        hits = []
        for p, (label, owner) in self.level.objects.items():
            if p == self.obj or not owner or not a.layouts.known(owner):
                continue
            if owner == kind or kind in self.p.above(owner):
                hits.append((p, owner, label, False))
        hits.sort(key=lambda x: (x[1] != kind, x[2]))
        if hits:
            return hits[:3]
        # A value of the declared class itself, as its own constructor leaves it.
        flags = a.class_flags.get(kind)
        abstract = a.layouts.enum("EClassFlags").get("CLASS_Abstract")
        if flags is not None and not (abstract and flags[0] & abstract):
            try:
                obj = self.make(kind)
            except (FAULTS + (image.UnmadeDefault,)):
                return []
            used = {label for label, _ in self.level.objects.values()}
            label = next(f"ptr{i}" for i in range(16) if f"ptr{i}" not in used)
            return [(obj, kind, label, True)]
        return hits

    def vary_pointers(self, args, trial, pointer_fields):
        a = self.a
        for name, at, n, kind in pointer_fields:
            for p, owner, label, temporary in self.pointer_candidates(kind):
                original = a.read(self.obj + at, n)
                added = False
                if p not in self.level.objects:
                    self.level.objects[p] = (label, owner)
                    self.level.regions.append((p, self.size(owner), label, owner))
                    added = True
                try:
                    a.write(self.obj + at, struct.pack("<Q", p))
                    trial(args)
                finally:
                    a.write(self.obj + at, original)
                    if added:
                        self.level.regions.pop()
                        del self.level.objects[p]

    def questions(self, args, r, size):
        a, sig = self.a, self.sig
        try:
            first, answer, path = self.run(args)
        except image.UnmadeDefault:
            raise
        except FAULTS as first_error:
            # An unset global can be an event's guarded name, read before
            # any argument. Preserve that retry if a supplementary object fails.
            backed = self.pointers(args, optional=isinstance(first_error, image.UnsetGlobal))
            if backed == args:
                raise
            try:
                first, answer, path = self.run(backed)
            except image.UnmadeDefault:
                raise
            except FAULTS as second_error:
                # Keep the original startup request intact even if a different
                # argument reaches a different global. A string cannot retry it.
                if isinstance(first_error, image.UnsetGlobal):
                    raise first_error
                if isinstance(second_error, image.UnsetGlobal):
                    raise
                if str(first_error) == str(second_error):
                    raise
                raise Unanswered(f"{first_error} / typed pointers: {second_error}") from second_error
            args, backed = backed, args
        else:
            backed = self.pointers(args, optional=True)
        edges, ints, floats = self.p.explore(r, size)
        pointer_fields = list(self.pointer_fields)
        choices = [values(a, t, ints, floats) if (width(t) or enum_members(a, t)) and not t.endswith(("*", "&")) else [] for t in sig.params]
        rows = {first: answer}
        reached = edges & path
        def trial(given, required=False):
            try:
                inputs, out, hit = self.run(given)
            except FAULTS:
                if required:
                    raise
                return
            if inputs in rows and rows[inputs] != out:
                raise Unanswered("different effects for the same frame")
            if required or self.rpc or (edges & hit) - reached or out not in rows.values() or len(rows) < 2:
                rows[inputs] = out
                reached.update(edges & hit)
        vary, observed = self.vary, self.observed
        if self.tick:
            # A timer callback often takes no delta. For ticks, retain each
            # duration even when the same branch and effect recur.
            for i, t in enumerate(sig.params):
                if t in ("float", "double"):
                    for value in frame_times(t):
                        trial(args[:i] + [value] + args[i+1:], required=True)
        if backed != args:
            trial(backed)
            for i, v in enumerate(backed):
                if v != args[i]:
                    trial(args[:i]+[v]+args[i+1:])
        for i, opts in enumerate(choices):
            for v in opts[1:64]:
                trial(args[:i]+[v]+args[i+1:])
                if backed != args and reached != edges:
                    trial(backed[:i]+[v]+backed[i+1:])
        # Vary scalar references and numeric members of argument structures.
        # Never edit container lengths, pointer representations or an object's identity.
        for i, (loc, kind, n) in self.buffers.items():
            given = args if args[i] == loc else backed
            if width(kind) and not kind.endswith(("*", "&")) and not self.sig.params[i].endswith("*"):
                fields = [(0, n, kind)]
            elif a.layouts.known(kind) and not kind.startswith(("T", "FName", "FString")):
                candidates = sorted(observed[i]) if i in observed else self.fields(kind, 0, n)
                command = self.graphics and self.sig.params[i] == "FRHICommandBase *"
                fields = [(at, size, t) for name, at, size, _, bits, t in candidates
                          if not bits and (width(t) == size or enum_members(a, t))
                          and (t in ("float", "double", "bool") or enum_members(a, t)
                          or command and t in ("int", "unsigned int") and not name.startswith("Num"))]
            else:
                continue
            for offset, size, t in fields[:12]:
                original = a.read(loc+offset, size)
                try:
                    for v in values(a, t, ints, floats)[:16]:
                        a.write(loc+offset, (v % (1 << (8*size))).to_bytes(size, "little"))
                        trial(given)
                finally:
                    a.write(loc+offset, original)
        limits = index_limits(self.p, self.start, self.end, self.kind) if vary else {}
        for name, t in vary[:12]:
            at, n, *_ = a.layouts.field(self.kind, name)
            original = a.read(self.obj+at, n)
            try:
                for v in values(a, t, ints, floats)[:16]:
                    if at in limits and not 0 <= v < limits[at]:
                        continue
                    if t in ("float", "double"):
                        a.write(self.obj+at, v.to_bytes(n, "little"))
                    else:
                        a.set(self.obj, self.kind, name, v)
                    trial(args)
            finally:
                a.write(self.obj+at, original)
        if self.level and reached != edges and pointer_fields:
            self.vary_pointers(args, trial, pointer_fields)
        return rows, edges, reached


def frame_times(kind):
    """UGameEngine::GetMaxTickRate bounds a connected server at 10 to 120
    frames/s and can drop an empty one to 3. Also try uneven frame lengths."""
    fmt = "<f" if kind == "float" else "<d"
    return [int.from_bytes(struct.pack(fmt, seconds), "little") for seconds in
            (0, 1/120, 1/30, 1/10, 1/3, 0.0173, 0.0417)]


def server_targets(name, family, functions):
    """A generated RPC wrapper calls ProcessEvent. Its body and any separate
    validator have their own symbols, including folded bodies at shared addresses."""
    if family in ("server call", "client call"):
        if name + "_Validate" in functions:
            yield name + "_Validate"
        yield name + "_Implementation"
        # An outgoing call also has a sender on the server unless inlined.
        if family == "server call" and name in functions:
            yield name
    elif family == "timed":
        yield name


def families(side, library=False, server_functions=None, wanted=None, client_functions=None):
    names = {}
    for line in (ROOT / f"ark-{side}-list/stock.tsv").read_text().splitlines():
        if line.startswith("#"):
            continue
        family, name, why, *_ = line.split("\t")
        if library:
            if family == "clouds" and not why:
                names[name] = family
            continue
        if why or name.startswith("/") or family in ("clouds", "shader", "value it takes in", "call it sends"):
            continue
        if family == "call it answers":
            if not wanted or family not in wanted:
                continue
            if client_functions is not None:
                for target in (name + "_Implementation", name):
                    if target in client_functions:
                        names.setdefault(target, family)
            else:
                names.setdefault(name, family)
            continue
        if server_functions is not None:
            # A timer can fire a network call. Filter before deduplication
            # so that either family can ask that shared function.
            if not wanted or family in wanted:
                for target in server_targets(name, family, server_functions):
                    names.setdefault(target, family)
        elif side == "client" or "::" in name:
            names.setdefault(name, family)
    return names


def entries(side):
    return set(families(side))


def ranked(p, wanted, family):
    """One turn per family. Within a family, high-fan-in leaves go first."""
    queues = {}
    for name in sorted(wanted, key=p.order):
        queues.setdefault(family.get(name, ""), []).append(name)
    for queue in queues.values():
        queue.reverse()
    while queues:
        for key in list(queues):
            yield queues[key].pop()
            if not queues[key]:
                del queues[key]


def sheet(out, name, rows, total, covered):
    # Only the widest answer determines the columns. Expand one row at a time.
    data = [(given, answer.encode()) for given, answer in rows.items()]
    length = 1 + (max(len(result) for _, result in data) + 1)//2
    cols = " ".join(f"effect#{i+1}" for i in range(length))
    print(f"# {name}\tframe...\t{cols}", file=out)
    print(f"% {name}\t{covered}\t{total}", file=out)
    for i, (given, answer) in enumerate(data):
        result = frame_words(answer)
        padded = " ".join(map(str, result)) + " 0" * (length - len(result))
        print(name, i, " ".join(map(str, words(given))), padded, sep="\t", file=out)


def warm_static_constants(a):
    """Initialize ARK's one-time guarded local static math/query constants and process-wide
    empty container globals by running ARK's own code once before any measured question."""
    for bss in ("OverrideGameDir", "FPaths::GameProjectFilePath", "FPageAllocator::TheSmallAllocator"):
        if bss in a.by_name:
            sizes = {n for _, n, kind, _ in a.by_name[bss] if kind == "data" and n}
            if len(sizes) == 1:
                a.set_global(bss, bytes(sizes.pop()))
    for init in (
        "`dynamic initializer for 'FPackageName::TotalConversionMod''",
        "`dynamic initializer for 'FPackageName::ActiveMods''",
        "`dynamic initializer for 'actorCrossThreadProperties''",
        "`dynamic initializer for 'FPageAllocator::TheSmallAllocator''",
        "`anonymous namespace'::`dynamic initializer for 'UnusedCustomVersion''",
        "`dynamic initializer for 'FMaterialShaderMap::AllMaterialShaderMaps''",
        "`dynamic initializer for 'OverrideGameDir''",
        "`dynamic initializer for 'FPaths::GameProjectFilePath''",
    ):
        if init in a.by_name:
            rva = a.rva(init)
            if rva not in a.initialised:
                a.call(BASE + rva)
                a.initialised.add(rva)
    for flag in (
        "FVertexFactoryType::bInitializedSerializationHistory",
        "FShaderType::bInitializedSerializationHistory",
        "GIsCriticalError",
    ):
        if flag in a.by_name:
            a.set_global(flag, bytes(1))
    if "GSRandSeed" in a.by_name:
        a.set_global("GSRandSeed", bytes(4))
    for tls in (
        "TThreadSingleton<FMemStack>::GetTlsSlot",
        "TThreadSingleton<FThreadIdleStats>::GetTlsSlot",
        "TThreadSingleton<FCompressionScratchBuffers>::GetTlsSlot",
    ):
        if tls in a.by_name:
            a.call(tls)
    if image.PROGRAM.name == "ShooterGame.exe" and "IConsoleManager::Get" in a.by_name:
        for init in sorted(k for k in a.by_name if "dynamic initializer for 'CVar" in k or "dynamic initializer for 'r_" in k):
            rva = a.rva(init)
            if rva not in a.initialised:
                try:
                    a.call(BASE + rva)
                    a.initialised.add(rva)
                except FAULTS:
                    pass
    scratch = a.alloc(128)
    if "FRotationMatrix::MakeFromYZ" in a.by_name:
        v1, v2 = a.alloc(16), a.alloc(16)
        a.write(v1, struct.pack("<3f", 2.0, 3.0, 4.0))
        a.write(v2, struct.pack("<3f", 1.0, 5.0, 2.0))
        a.call("FRotationMatrix::MakeFromYZ", scratch, v1, v2)
    if "FQuat::Rotator" in a.by_name:
        q = a.alloc(16)
        a.write(q, struct.pack("<4f", 0.0, 0.0, 0.0, 1.0))
        a.call("FQuat::Rotator", q, scratch)
    if "FTransform::GetRelativeTransform" in a.by_name:
        t1, t2 = a.alloc(48), a.alloc(48)
        identity = struct.pack("<4f4f4f", 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0)
        a.write(t1, identity)
        a.write(t2, identity)
        a.call("FTransform::GetRelativeTransform", t1, scratch, t2)
    if "FCollisionObjectQueryParams::IsValidObjectQuery" in a.by_name:
        a.call("FCollisionObjectQueryParams::IsValidObjectQuery", 1)


def main(args, destination=None, fill=0):
    start = time.monotonic()
    if args.side == "client":
        image.PROGRAM = image.PROGRAM.with_name("ShooterGame.exe")
        engine_calls.use_client()
    a = image.Ark()
    library = args.side in PROGRAMS
    if not library:
        from registry import text_functions
        from native_registry import Functions
        text_functions(a)
        a.native_registry = Functions(a)
        engine_calls.name_index(a, "None")
        warm_static_constants(a)
        if image.PROGRAM.name == "ShooterGameServer.exe" and "IOnlineSubsystem::GetAsShared" in a.by_name:
            # No plugin modules are loaded into this offline server image. Ask
            # the module manager finds none, so the online subsystem shared
            # pointer is empty, as the reader already models the same call.
            def no_online_subsystem(ark):
                out = ark.arg(0)
                ark.write(out, bytes(16))
                return out
            a.answer("IOnlineSubsystem::GetAsShared", no_online_subsystem)
    p = Program(a)
    if args.components:
        # The offline level builds its actors during Ask; every component must
        # run its own constructor before the level's actors are constructed.
        a.built_parts = re.compile(a.built_parts.pattern + r"|U\w*Component")
    ask = Ask(p, args.skeleton)
    if args.linked:
        if not ask.level:
            raise SystemExit("--linked needs a client or server level")
        ask.linked = True
    if args.components:
        if not ask.level:
            raise SystemExit("--components needs a client or server level")
        from native_level import actor_components
        for at, (label, kind) in list(ask.level.objects.items()):
            if kind not in a.class_flags:
                continue
            parts = actor_components(a, 0, at, kind, ask.level)
            for part_at, part_size, part_label, part_kind in parts:
                if part_at not in ask.level.objects:
                    unique = f"{label}_{part_label}"
                    ask.level.objects[part_at] = (unique, part_kind)
                    ask.level.regions.append((part_at, part_size, unique, part_kind))
        ask.components = {}
    if args.materials:
        if not ask.level:
            raise SystemExit("--materials needs a client or server level")
        from native_materials import load_defaults
        load_defaults(ask, args.materials)
    if args.null_rhi:
        if args.side != "client":
            raise SystemExit("--null-rhi needs the client program")
        from native_graphics import start as start_graphics
        ask.graphics = start_graphics(ask)
    if args.slate:
        from native_style import start as start_style
        start_style(ask, args.slate, fill, args.application)
        if args.icu:
            from native_style import start_text
            start_text(ask)
    server = args.side == "server"
    family = families("client" if library else args.side, library, p.funcs if server else None, args.family, p.funcs if args.side == "client" else None)
    space = ""
    if library and not args.program:
        space = "simul::" + args.side + "::"
        family = {space+k: v for k, v in family.items() if space+k in p.funcs}
    names = set(p.funcs) if args.program else set(family)
    # A call observed while asking a different subject (%=) is not a
    # direct question. Only a function header owns its name.
    folder = ROOT / ("client-answers" if args.side != "server" else "stock-answers") / "answers"
    known = set()
    for file in folder.glob("*.tsv"):
        if file.resolve() == args.output.resolve():
            continue
        with file.open() as rows:
            for line in rows:
                if line.startswith("# "):
                    known.add(space + line.rstrip("\r\n").split("\t")[0][2:])
    if args.batch:
        with args.batch.open() as rows:
            requested = {space + line.rstrip("\r\n").split("\t")[0][2:] for line in rows if line.startswith("# ")}
        if not requested or requested - names:
            raise SystemExit("empty batch or names outside this list: " + ", ".join(sorted(requested - names)))
        names = requested
    eligible = [n for n in names if args.filter in n and (args.program or args.listed or args.batch or n not in known)
                and (not args.family or family.get(n) in args.family)
                and (not args.overloads or len(p.variants(n)) > 1)]
    wanted = list(ranked(p, eligible, {} if args.program else family))[:args.limit]
    reasons, count, complete, answered = Counter(), 0, 0, 0
    with (destination or args.output).open("w", newline="\n") as out:
        for symbol in wanted:
            name = symbol.removeprefix(space)
            places = p.variants(symbol)
            if server and not places:
                why = "timer callback has no name" if name.endswith(" (its timer)") else "no body in the server symbols"
                print(f"%! {name}\t{why}", file=out)
                reasons[why] += 1
                continue
            choices = list(range(1, len(places)+1)) if len(places) > 1 else [None]
            if len(choices) > 1:
                choices.sort(key=lambda i: (places[i-1][0] not in p.leaves, -p.callers[places[i-1][0]], i))
            rows, missing, causes = {}, [], set()
            total, covered = len(choices), 0
            for variant in choices:
                prefix = f"#{variant}:" if variant else ""
                try:
                    batch, edges, reached = ask.ask(symbol, variant, family.get(symbol) if server else None)
                except FAULTS as e:
                    why = str(e).split(" < ")[0].replace("\n", " ")
                    print(f"%! {name}{prefix.rstrip(':')}\t{why}", file=out)
                    missing.append(prefix+"entry")
                    # Keep each diagnostic intact above. Group by the last attempted receiver,
                    # without pairing one attempt's fault with a different attempt's caller.
                    why = re.split(r" / (?:class default|sampled|typed pointers): ", why)[-1]
                    key = re.split(r" by | at |: | \(", why)[0]
                    if " by " in why and ("access of " in why or "which nothing" in why):
                        key = why.split(" by ")[-1].split("+0x")[0] + ": " + key
                    if "::" in key and "read of global " in key:
                        key = re.sub(r".+read of global .*::(\w+).*", r"unset global member \1", key)
                    causes.add(re.sub("0x[0-9a-f]+", "address", key))
                    continue
                rows.update(batch)
                total += len(edges)
                covered += 1 + len(reached)
                answered += 1
                missing.extend(f"{prefix}{a-ask.start:x}>{b-ask.start:x}" for a,b in sorted(edges-reached))
            reasons.update(sorted(causes))
            if not rows:
                continue
            sheet(out, name, rows, total, covered)
            if missing:
                print(f"%? {name}\t{' '.join(missing)}", file=out)
            count += 1
            complete += not missing
    took = time.monotonic()-start
    print(f"{count} of {len(names)} names ({answered} signatures, {len(wanted)} names tried), {complete} covered every conditional edge, {len(known & names)} already asked. {took:.2f}s, {count*60/took:.0f} functions/minute")
    for cause, n in reasons.most_common(15):
        print(n, cause)


def stable_frames(first, second, output):
    """Compare complete groups, including overloads, diagnostics and missed edges.
    One unstable receiver must not discard the rest of a large batch."""
    from itertools import groupby, zip_longest

    def subject(line):
        key = line.split("\t", 1)[0]
        if key.startswith("%! "):
            return re.sub(r"#\d+$", "", key[3:])
        return key.removeprefix("%? ").removeprefix("% ").removeprefix("# ")

    def groups(rows):
        for key, lines in groupby(rows, subject):
            yield key, list(lines)

    rejected = 0
    for left, right in zip_longest(groups(first), groups(second)):
        if not left or not right or left[0] != right[0]:
            raise Unanswered("different function order across application starts")
        if left == right:
            output.writelines(left[1])
        else:
            rejected += 1
            print(f"%! {left[0]}\tclient results changed with initial style storage", file=output)
    return rejected


def repeat_style(args):
    """Never publish a result, trace or coverage claim that depends on uninitialized style storage."""
    import gc
    import tempfile
    if args.side != "client":
        raise SystemExit("--slate needs the client program")
    with tempfile.TemporaryDirectory(dir=args.output.parent) as tmp:
        first, second = Path(tmp) / "first", Path(tmp) / "second"
        main(args, first)
        gc.collect()
        main(args, second, 0xa5)
        stable = Path(tmp) / "stable"
        with first.open() as left, second.open() as right, stable.open("w") as out:
            rejected = stable_frames(left, right, out)
        if rejected:
            print(f"{rejected} functions rejected after comparing initial style storage")
        stable.replace(args.output)


if __name__ == "__main__":
    if request.slate:
        repeat_style(request)
    else:
        main(request)

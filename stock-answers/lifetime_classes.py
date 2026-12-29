"""Find cooked classes that activate additional native replication entries."""

from pathlib import Path
import struct

import unicorn

import cooked
from ark_image import Unanswered
from engine_calls import construct

ROOT = Path(__file__).resolve().parents[1]


class Lifetime:
    """Ask the same native body with each class's inherited receiver inputs."""

    def __init__(self, a, kind, owner=None):
        self.a, self.kind = a, kind
        self.owner = owner or kind
        if self.owner != kind and (0, self.owner) not in a.layouts.of(kind)[2]:
            raise Unanswered("incompatible lifetime receiver " + kind)
        self.cls = a.call("Z_Construct_UClass_" + kind)
        a.classes[kind] = self.cls

        # A class default belongs to the registered package. In particular,
        # AActor::GetWorld during construction must see RF_ClassDefaultObject.
        def prepare(obj):
            flags = a.layouts.enum("EObjectFlags")
            a.set(obj, "UObject", "ObjectFlags", flags["RF_ClassDefaultObject"] | flags["RF_Public"])
            a.set(obj, "UObject", "Outer", a.get(self.cls, "UClass", "Outer"))
            a.set(self.cls, "UClass", "ClassDefaultObject", obj)

        self.obj = construct(a, kind, before=prepare)
        self.original = a.read(self.obj, a.layouts.size(kind))
        self.fields = a.layouts.of(kind)[1]
        self.reads = set()
        self.hook = a.uc.hook_add(unicorn.UC_HOOK_MEM_READ, self.read, begin=self.obj,
                                  end=self.obj + len(self.original) - 1)
        a.uc.ctl_flush_tb()
        self.content = cooked.Cooked()
        self.class_pointer = a.blueprint_class
        a.blueprint_class = self.link_class
        self.out = a.alloc(16)
        self.native = self.ask()

    def close(self):
        self.a.uc.hook_del(self.hook)
        self.a.blueprint_class = self.class_pointer

    def link_class(self, path):
        # TSubclassOf::Get checks IsChildOf even when the pointer is non-null.
        # The last parent must be the UClass registered by the program itself.
        if not path.startswith("/Game/"):
            return self.class_pointer(path)
        self.content.all_here(path)
        native = self.content.native(path)
        symbols = ["Z_Construct_UClass_" + letter + native for letter in "UA"]
        symbol, = [s for s in symbols if s in self.a.by_name]
        parent = self.a.call(symbol)
        for package in reversed(self.content.chain(path)):
            cls = self.class_pointer(package)
            self.a.set(cls, "UClass", "SuperStruct", parent)
            parent = cls
        return parent

    def read(self, uc, access, addr, size, value, user):
        self.reads.add((addr - self.obj, size))

    def ask(self):
        a = self.a
        a.write(self.out, bytes(16))
        a.call(self.owner + "::GetLifetimeReplicatedProps", self.obj, self.out)
        ptr, n = struct.unpack("<Qi", a.read(self.out, 12))
        step = a.layouts.size("FLifetimeProperty")
        out = {}
        for p in range(ptr, ptr + n * step, step):
            index = a.get(p, "FLifetimeProperty", "RepIndex")
            if index in out:
                raise Unanswered("duplicate lifetime index")
            out[index] = a.get(p, "FLifetimeProperty", "Condition")
        return frozenset(out.items())

    def load(self, props):
        """A cooked override can open a branch that reads another field. Repeat until
        every field overlapping a receiver read has its value from that package.
        """
        self.a.write(self.obj, self.original)
        applied = set()
        while True:
            reads = self.reads.copy()
            for key, prop in props.items():
                name, index = key
                if name not in self.fields or key in applied:
                    continue
                at, size, *_ = self.fields[name]
                if any(at < start + n and at + size > start for start, n in reads):
                    cooked.put(self.a, self.obj, self.kind, name, index, prop["value"])
                    applied.add(key)
            result = self.ask()
            if self.reads == reads:
                return result


def classes(content, kind):
    paths = sorted(path for line in (ROOT / "ark-server-list/content.tsv").read_text().splitlines()
                   if not line.startswith("#")
                   for _, path, native, _, why, _ in [line.split("\t")] if native == kind and not why)
    if not paths:
        raise Unanswered("no listed class for " + kind)
    content.read(paths)
    for path in paths:
        content.all_here(path)
        if content.native(path) != kind[1:]:
            raise Unanswered("wrong class for " + path)
        yield path, content.defaults(path)


def variants(a, kind):
    """Choose a real class for every condition missing from the native default.
    The sender still has to demonstrate the change individually and in order.
    """
    body = Lifetime(a, kind)
    try:
        content = cooked.Cooked()
        layouts = {path: body.load(props) for path, props in classes(content, kind)}
        remaining = set().union(*layouts.values()) - body.native
        while remaining:
            path = max(layouts, key=lambda p: len(layouts[p] & remaining))
            remaining.difference_update(layouts[path])
            props = content.defaults(path)
            if body.load(props) != layouts[path]:
                raise Unanswered("unstable lifetime registration for " + path)
            yield path, body.obj, layouts[path]
    finally:
        body.close()

"""Check registered references, native parent reads and array counts on cooked receivers."""
import re
from functools import lru_cache

import ark_image
import cooked
import engine_calls
from ark_image import Unanswered
from native_registry import Functions
from native_questions import Ask
from setting_properties import checked_field, registered
from setting_questions import compatible, subjects


def check_registration(layouts, key, kind):
    """A cooked field can share a name with unrelated UObject storage."""
    props = property_table()
    prop = props.get(key.lower())
    if not prop:
        raise Unanswered("no native property registration for " + key)
    wanted = {"class": "ClassProperty", "asset": "ObjectProperty", "count": "ArrayProperty", "name": "NameProperty"}
    if prop["kind"] != wanted[kind]:
        raise Unanswered("property type differs from registration for " + key)
    owner, field = key.split("::")
    actual, _ = checked_field(layouts, owner, prop)
    if field != actual:
        raise Unanswered("field differs from registered storage for " + key)


@lru_cache(maxsize=1)
def property_table():
    return ark_image.cached("server-setting-properties", registered)


class LinkedClasses(Functions):
    def __init__(self, a, content):
        super().__init__(a)
        self.image, self.content = a, content
        self.links = {}

    def native(self, name):
        names = [c + name for c in "AU" if "Z_Construct_UClass_" + c + name in self.image.by_name]
        if len(names) != 1:
            raise Unanswered("unresolved class " + name)
        return names[0]

    def link(self, path):
        a = self.image
        if path.startswith("/Game/"):
            self.content.all_here(path)
            native_cls = self.native(self.content.native(path))
            parent = native_cls
            for package in reversed(self.content.chain(path)):
                cls = engine_calls.class_of(a, package, parent)
                self.links[cls + a.layouts.field("UClass", "SuperStruct")[0]] = a.classes[parent]
                parent = package
            cls = a.classes[path]
            cdo_off = a.layouts.field("UClass", "ClassDefaultObject")[0]
            if not all(a.filled[cls + cdo_off - ark_image.HEAP : cls + cdo_off + 8 - ark_image.HEAP]):
                cdo_mark = a.mark()
                try:
                    cdo = engine_calls.construct(a, native_cls)
                    a.set(cdo, "UObject", "Class", cls)
                    a.keep(cdo_mark[0])
                    a.set(cls, "UClass", "ClassDefaultObject", cdo)
                    self.links[cls + cdo_off] = cdo
                    short = path.rsplit("/", 1)[-1]
                    if not hasattr(a, "cdo_regions"):
                        a.cdo_regions = []
                    a.cdo_regions.append((cdo, a.layouts.size(native_cls), f"cdo_{short}", native_cls))
                except Exception:
                    a.release(cdo_mark)
            return cls
        if match := re.search(r"/Script/\w+\.(\w+)", path):
            return engine_calls.class_of(a, self.native(match[1]))
        raise Unanswered("not a class package " + path)

    def registered_read(self, frame, at, size):
        if size == 8 and at in self.links:
            return frame.a.u64(at) == self.links[at]
        return super().registered_read(frame, at, size)


class LinkedAsk(Ask):
    """A count-only receiver read needs no serialization of untouched elements."""
    counts = ()

    def container_value(self, address, kind):
        if self.obj and kind.startswith("TArray<"):
            for name in self.counts:
                offset, size, *_ = self.a.layouts.field(self.kind, name)
                if self.obj + offset != address or size != 16:
                    continue
                touches = {(p, n) for p, n in self.reads if p < address + size and address < p + n}
                if touches != {(address + 8, 4)}:
                    break
                if self.a.journal and any(p < address + size and address < p + n for p, n in self.a.journal):
                    raise Unanswered("write to count-only input " + name)
                length = self.a.i32(address + 8)
                if not 0 <= length <= self.a.i32(address + 12):
                    raise Unanswered("invalid count on " + name)
                return str(length)
        return super().container_value(address, kind)


def alternate_asset(content, a, packages, key):
    """Change a null asset to one really assigned to the same declared property."""
    owner, field = key.split("::")
    for path in sorted(packages):
        try:
            for _, cls, props in subjects(content, path):
                if (field, 0) not in props or not compatible(a, cls, owner):
                    continue
                prop = props[field, 0]
                ref = prop["value"]
                if prop["type"] == "ObjectProperty" and isinstance(ref, str) and cooked.class_package(ref):
                    return ref
        except Unanswered:
            continue

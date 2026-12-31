"""Bind the pure-Blood `native-lifter` outputs to reflected class setting inputs."""
from functools import lru_cache
import re

import ark_image as image
from lifter_cli import ROOT
from setting_properties import checked_field, registered
from setting_readers import touched


def inputs(row, settings, layouts=None):
    """The scalar-only interface used by the original scalar recorder."""
    for field, kind in method_inputs(row, settings, layouts):
        if kind in ("bool", "i32", "u8", "u16", "u32", "f32"):
            yield field, kind


def method_inputs(row, settings, layouts=None):
    """Map `native-lifter inspect` read fields on `this` to reflected receiver setting types."""
    if layouts is None:
        return
    names = {k.partition("::")[2] for k in touched(row, layouts, settings)}
    seen = set()
    for raw_path, lkind in row.reads:
        path = raw_path.removeprefix(".")
        name = path.removesuffix("#num").removesuffix(".Class")
        if name not in names or name in seen or not re.fullmatch(r"\w+", name):
            continue
        offset, size, _, _, decl = layouts.field(row.this_class, name)
        if path == name + "#num":
            if lkind == "i32" and decl.startswith("TArray<") and size == 16:
                seen.add(name)
                yield name, "count"
        elif path == name + ".Class":
            if lkind == "obj" and decl.startswith("TSubclassOf<") and size == 8:
                seen.add(name)
                yield name, "class"
        elif path == name:
            if lkind == "obj" and re.fullmatch(r"[AU]\w+\* \w+", decl):
                seen.add(name)
                yield name, "asset"
            elif lkind == "name" and decl.startswith("FName "):
                seen.add(name)
                yield name, "name"
            elif lkind in ("bool", "i32", "u8", "u16", "u32", "f32"):
                seen.add(name)
                yield name, lkind


@lru_cache(maxsize=1)
def struct_properties():
    return image.cached("server-setting-properties", registered)


def struct_inputs(row, settings, layouts=None):
    """Validated member inputs of a registered single struct property on this receiver.

    A struct can leave the frame only when the reflected property matches the symbol
    layout and every read inside it names one supported member. Pseudo-paths such as
    TSubclassOf.Class are not struct members.
    """
    if layouts is None:
        return
    keys = touched(row, layouts, settings)
    reads = [(raw_path.removeprefix("."), kind) for raw_path, kind in row.reads]
    for key in sorted(keys):
        owner, field = key.split("::", 1)
        prefix = field + "."
        inside = [(path, kind) for path, kind in reads if path == field or path.startswith(prefix)]
        if not any(path.startswith(prefix) for path, _ in inside):
            continue
        prop = struct_properties().get(key.lower())
        if not prop or prop["kind"] != "StructProperty" or prop["ArrayDim"] != 1:
            continue
        try:
            name, info = checked_field(layouts, owner, prop)
        except image.Unanswered:
            continue
        if name != field or layouts.field(row.this_class, field) != info:
            continue
        if any(path == field or path.count(".") != 1 for path, _ in inside):
            continue
        decl = info[-1]
        struct = decl.split()[0]
        if not layouts.known(struct):
            continue
        members = []
        for path, kind in inside:
            member = path.partition(".")[2]
            if member not in layouts.of(struct)[1]:
                break
            member_decl = layouts.field(struct, member)[-1]
            if kind == "obj":
                if not re.fullmatch(r"U\w+\* \w+", member_decl):
                    break
                kind = "asset"
            elif kind not in ("bool", "i32", "f32", "name"):
                break
            members.append((path, kind))
        else:
            yield from members


def bound_inputs(row, settings, layouts=None):
    """Scalar, linked, and reflected struct member inputs read by `row`."""
    yield from method_inputs(row, settings, layouts)
    yield from struct_inputs(row, settings, layouts)

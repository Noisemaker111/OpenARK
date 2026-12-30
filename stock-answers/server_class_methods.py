"""Bind the pure-Blood `native-lifter` outputs to reflected class setting inputs."""
from functools import lru_cache
import re

import ark_image as image
from lifter_cli import ROOT
from setting_properties import registered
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


def bound_inputs(row, settings, layouts=None):
    """Scalar, linked, and reflected struct member inputs read by `row`."""
    yield from method_inputs(row, settings, layouts)
    if layouts is None:
        return
    names = {k.partition("::")[2] for k in touched(row, layouts, settings)}
    for raw_path, lkind in row.reads:
        path = raw_path.removeprefix(".")
        if path.count(".") != 1:
            continue
        root = path.partition(".")[0]
        if root not in names:
            continue
        if lkind in ("bool", "i32", "u8", "u16", "u32", "f32"):
            yield path, lkind
        elif lkind == "obj":
            yield path, "asset"

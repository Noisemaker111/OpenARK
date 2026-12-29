"""Load the configured default materials before asking methods of rendering classes."""
import re
import struct

import cooked
from ark_image import BASE, HEAP, Unanswered
from engine_calls import construct_at


def settings(root, references):
    keys = []
    for reference in references:
        where, sep, key = reference.removeprefix("engine-ini:").rpartition(".")
        if not reference.startswith("engine-ini:") or not where or not sep or not key.isidentifier():
            raise Unanswered("invalid default material config reference")
        keys.append((where.casefold(), key.casefold()))
    values = {}
    for path in ("Engine/Config/BaseEngine.ini", "ShooterGame/Config/DefaultEngine.ini",
                 "Engine/Config/Windows/WindowsEngine.ini"):
        section = ""
        for line in (root/path).read_text(encoding="utf-8-sig").splitlines():
            line = line.strip()
            if line.startswith("[") and line.endswith("]"):
                section = line[1:-1].casefold()
                continue
            key, sep, value = line.partition("=")
            field = section, key.strip().casefold()
            if sep and key.startswith(("+", "-", "!", ".")) and (section, key[1:].strip().casefold()) in keys:
                raise Unanswered("unsupported material config operator")
            if sep and field in keys:
                values[field] = value.strip()
    for field in keys:
        value = values.get(field, "")
        if not re.fullmatch(r"/Engine/(?:[\w-]+/)+[\w-]+\.\w+", value):
            raise Unanswered("missing or invalid material path for "+field[1])
        yield value.rsplit(".", 1)


def load_defaults(frame, root):
    a = frame.a
    count = a.layouts.enum("EMaterialDomain")["MD_MAX"]
    for symbol in ("GDefaultMaterialNames", "GDefaultMaterials"):
        sizes = {n for _, n, kind, _ in a.by_name[symbol] if kind == "data"}
        if sizes != {8*count} or not count:
            raise Unanswered("unexpected material table extent")
    names = BASE+a.rva("GDefaultMaterialNames")
    refs = [a.wide(a.u64(names+8*i)) for i in range(count)]
    entries = list(settings(root, refs))
    files = [(pkg, root/"Engine/Content"/(pkg.removeprefix("/Engine/")+".uasset")) for pkg, _ in entries]
    packages = cooked.dump_packages(files)
    defaults = []
    for (_, name), (_, file) in zip(entries, files):
        matches = [e for e in packages[str(file)]["exports"]
                   if e["class"] == "Material" and e["name"] == name and not e["outer"]]
        if len(matches) != 1:
            raise Unanswered("missing or ambiguous default material export "+name)
        defaults.append({(p["name"], p["index"]): p for p in matches[0]["props"]})

    # UMaterial's own constructor calls back into the table initializer. Reserve
    # all objects first. Their fields stay unreadable until construction.
    size = a.layouts.size("UMaterial")
    objects = [a.alloc(size, "UMaterial", zero=False) for _ in entries]
    a.set_global("GDefaultMaterials", struct.pack(f"<{count}Q", *objects))
    frame.budget = 500000
    a.call("UMaterialInterface::InitDefaultMaterials")
    offset, length, *_ = a.layouts.field("UMaterial", "MaterialDomain")
    for index, (at, props) in enumerate(zip(objects, defaults)):
        a.write(at, bytes(size))
        construct_at(a, "UMaterial", at)
        cooked.apply(a, at, "UMaterial", props)
        if (not all(a.filled[at+offset-HEAP:at+offset-HEAP+length])
                or a.get(at, "UMaterial", "MaterialDomain") != index
                or a.u64(BASE+a.rva("GDefaultMaterials")+8*index) != at):
            raise Unanswered("default material does not match its registered domain")
        label = f"peer{index}"
        frame.materials[at] = label
        frame.level.objects[at] = label, "UMaterial"
        frame.level.regions.append((at, size, label, "UMaterial"))

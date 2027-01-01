"""The game's cooked class defaults, and putting them on an object in the emulator.

A class's value is the most derived one its Blueprint chain sets; what no Blueprint sets is what the C++ constructor
left, which `engine_calls.construct` runs for real.
"""
import hashlib
import json
import os
import re
import struct
import pickle
import shutil
import subprocess
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from ark_image import BASE, KEEP, Unanswered
from engine_calls import class_of, name_bytes

THIS_CODE = hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
CONTENT = Path(os.environ.get("ARK_CONTENT", KEEP / "content/ShooterGame/Content"))


def mod_folders():
    """Folder of each installed mod by the lowercased name its packages go by, which its `mod.info` starts with."""
    out = {}
    for info in CONTENT.glob("Mods/*/mod.info"):
        try:
            said = info.read_bytes()
        except PermissionError:
            continue
        out[said[4:3 + struct.unpack_from("<i", said)[0]].decode().lower()] = info.parent.name
    return out


MODS = mod_folders()


def package_file(package):
    """A package's file: a map's is named otherwise."""
    if package.startswith("/Engine/"):
        return CONTENT.parent.parent / "Engine/Content" / (package.removeprefix("/Engine/") + ".uasset")
    parts = package.removeprefix("/Game/").split("/")
    if parts[0] == "Mods" and len(parts) > 2:
        parts[1] = MODS.get(parts[1].lower(), parts[1])
    at = CONTENT / ("/".join(parts) + ".uasset")
    level = at.with_suffix(".umap")
    return level if level.exists() and not at.exists() else at


def class_package(reference):
    """`BlueprintGeneratedClass'/Game/A/B.B_C'` is the class in package `/Game/A/B` (or `/Engine/...`)."""
    m = re.search(r"'(/(?:Game|Engine)/[^.']+)\.", reference or "")
    return m[1] if m else ""


def asset_package(reference):
    """`StaticMesh'/Game/A/B.B'` or `StaticMesh'/Engine/A/B.B'` is an asset with package identity."""
    m = re.search(r"'(/(?:Game|Engine)/[^.']+)\.", reference or "")
    return m[1] if m else ""


REFERENCE = re.compile(r"(\S+) \((\w+)\)")


def plain(value):
    """A value that names no object of the file it is in."""
    if isinstance(value, dict):
        return all(plain(v) for v in value.values())
    if isinstance(value, list):
        return all(plain(v) for v in value)
    return not (isinstance(value, str) and REFERENCE.fullmatch(value))


# What `UAnimSequenceBase` is the base of.
ANIMATIONS = ("AnimSequence", "AnimMontage", "AnimComposite")


# Assets whose own file is read. A server's are small: nothing that is only seen or heard is in them.
FROM_FILE = (*ANIMATIONS, "SoundCue", "ParticleSystem", "Material", "MaterialInstanceConstant", "MaterialFunction", "InterpData", "CurveFloat", "CurveVector", "CurveLinearColor", "BehaviorTree", "BlackboardData", "StaticMesh", "SkeletalMesh")
NAMED_WITH = re.compile("|".join(k for k in FROM_FILE if k not in ("AnimSequence", "AnimComposite")) + "|UserDefined|Curve|MaterialParameterCollection|GeneratedClass")


class KeepPart(Exception):
    """A component the constructor made: the Blueprint names the same one."""


def dump_packages(files):
    """Read the packages together, keyed by the exact file passed to the reader."""
    cli = shutil.which("openark-cli") or shutil.which("openark") or "openark"
    run = subprocess.run([cli, "asset", "dump", *(str(f) for _, f in files), "--json"], capture_output=True, text=True)
    rows = [json.loads(line) for line in run.stdout.splitlines() if line.startswith("{")]
    by_file = {r["path"]: r for r in rows}
    for package, file in files:
        if str(file) not in by_file:
            raise Unanswered(f"cannot read cooked package {package}: {run.stderr[-300:]}")
    return by_file


class Cooked:
    def __init__(self):
        self.status_parts = {}
        self.packages = {}

    def read(self, packages):
        """Reads packages and every parent Blueprint they have."""
        while packages := [p for p in dict.fromkeys(packages) if p and p not in self.packages]:
            files = [(p, package_file(p)) for p in packages]
            for p, f in files:
                if not f.exists():
                    self.packages[p] = None
            files = [(p, f) for p, f in files if f.exists()]
            step = 25 if os.name == "nt" else 100
            groups = [files[i:i + step] for i in range(0, len(files), step)]
            with ThreadPoolExecutor(4) as pool:
                for done in pool.map(self._dump, groups):
                    self.packages.update(done)
            packages = [self.parent(p) for p, _ in files]

    def _dump(self, files):
        """What is kept of each package, from disk when the same file was dumped before by the same code."""
        out, new = {}, []
        for p, f in files:
            stamp = f.stat()
            at = KEEP / "cooked" / hashlib.sha256(f"{f} {stamp.st_size} {stamp.st_mtime_ns} {THIS_CODE}".encode()).hexdigest()
            if at.exists():
                try:
                    out[p] = pickle.loads(at.read_bytes())
                    continue
                except (PermissionError, EOFError, OSError):
                    pass
            new.append((p, f, at))
        if new:
            (KEEP / "cooked").mkdir(parents=True, exist_ok=True)
            fresh = self._dump_new([(p, f) for p, f, _ in new])
            for p, _, at in new:
                part = at.with_suffix(f".{os.getpid()}")
                part.write_bytes(pickle.dumps(fresh[p]))
                try:
                    part.replace(at)
                except PermissionError:
                    part.unlink(missing_ok=True)
            out.update(fresh)
        return out

    def _dump_new(self, files):
        by_file = dump_packages(files)
        out = {}
        for p, f in files:
            r = by_file[str(f)]
            keep = [e for e in r["exports"] if e["default"] or e["class"] in ("UserDefinedEnum", "MaterialParameterCollection") or e["class"].endswith("BlueprintGeneratedClass") or e["class"] == "TimelineTemplate" or "StatusComponent" in e["class"] or "InventoryBP" in e["class"] or "Movement" in e["class"] or "CapsuleComponent" in e["class"] or "Movement" in e["name"] or e["class"] in ("SCS_Node", "SimpleConstructionScript", *FROM_FILE) or e["class"].startswith(("Interp", "Blackboard", "BT", "MaterialExpression")) or "Component" in e["class"]]
            # What its scripts make parts of: the class lists each by its name.
            made_of = {n.split(" ")[0] for e in r["exports"] if e["class"] == "BlueprintGeneratedClass" for q in e["props"] if q["name"] == "ComponentTemplates" for n in q["value"] if isinstance(n, str)}
            named = set()
            if f.suffix == ".umap":
                # What stands in a level that its script speaks of.
                named = {m[1] for e in keep if e["default"] for v in e["props"] if isinstance(v["value"], str) and (m := REFERENCE.fullmatch(v["value"]))}
            placed = {e["name"]: {"class": e["class"], "props": [v for v in e["props"] if plain(v["value"])]} for e in r["exports"] if e["name"] in named and e["outer"] == "PersistentLevel"}
            templates = [{"name": e["name"], "class": e["class"], "props": e["props"]} for e in r["exports"] if e["name"] in made_of]
            out[p] = {"parent": r["parent_class"], "placed": placed, "templates": templates, "refs": [x["path"] for x in r["refs"]],
                      "exports": [{"name": e["name"], "class": e["class"], "default": e["default"], "outer": e["outer"], "props": e["props"], **({"static_mesh": e["static_mesh"]} if "static_mesh" in e else {})} for e in keep]}
        return out

    def parent(self, package):
        """The Blueprint a Blueprint extends, or nothing when that is a native class."""
        at = self.packages.get(package)
        return at["parent"].split(".")[0] if at and at["parent"].startswith("/Game/") else ""

    def native(self, package):
        """The C++ class at the end of the chain, without its prefix letter."""
        while self.parent(package):
            package = self.parent(package)
        at = self.packages.get(package)
        return at["parent"].split(".")[-1] if at else ""

    def chain(self, package):
        """Packages of a class and its parents, most derived first."""
        out = []
        while package and self.packages.get(package):
            out.append(package)
            package = self.parent(package)
        return out

    def all_here(self, package):
        """A class whose file or whose parent's file is missing has values nobody knows."""
        while package:
            self.read([package])
            if self.packages[package] is None:
                raise Unanswered(f"no file of {package} in the cooked content here")
            package = self.parent(package)

    def defaults(self, package):
        """Every property the class sets, as {(name, array index): property}; the most derived wins."""
        self.all_here(package)
        out = {}
        for p in reversed(self.chain(package)):
            for e in self.packages[p]["exports"]:
                if e["default"]:
                    self._lay(out, [{**prop, "value": self._own_class(p, prop["value"])} for prop in e["props"]])
        return out

    def _own_class(self, package, value):
        """A class that names itself, or a list of classes with itself in it, does so without saying in which file it is."""
        if isinstance(value, list):
            return [self._own_class(package, v) for v in value]
        name = package.rsplit("/", 1)[-1] + "_C"
        return f"BlueprintGeneratedClass'{package}.{name}'" if value == f"{name} (BlueprintGeneratedClass)" else value

    @staticmethod
    def _lay(out, props):
        """Puts a class's values over its parent's. A struct carries only the fields that differ from the parent's."""
        for prop in props:
            key = prop["name"], prop["index"]
            under = out.get(key)
            if under and isinstance(prop["value"], dict) and isinstance(under["value"], dict):
                prop = {**prop, "value": {**under["value"], **prop["value"]}}
            out[key] = prop

    def part(self, package, word):
        """The component whose class name holds `word`: its class's package and the values the Blueprint's own copy sets."""
        own, found = [], ""
        for p in self.chain(package):
            for e in self.packages[p]["exports"]:
                if not e["default"] and word in e["class"] and e["class"] != "SCS_Node":
                    own.append(e["props"])
                    if not found:
                        found = next((class_package(r) for r in self.packages[p]["refs"] if r.rstrip("'").endswith("." + e["class"])), "")
                    break
            if found:
                break
        return found, own

    def parts(self, package):
        """Every part a class's files say something of, by its name: the class of it, what is set on it over its parents, and
        for one its Blueprint adds what it hangs on: a name, whether that is a part C++ made, and the socket."""
        out = {}
        for p in reversed(self.chain(package)):
            exports = self.packages[p]["exports"]
            by_name = {e["name"]: e for e in exports}
            refs = self.packages[p]["refs"]
            under = {}
            nodes = [(e["name"], {q["name"]: q["value"] for q in e["props"]}) for e in exports if e["class"] == "SCS_Node"]
            for _, node in nodes:
                for child in node.get("ChildNodes", ()):
                    under[child.split(" ")[0]] = node["VariableName"]
            # A root nobody needed, as C++ made one, stays in the file and is never built.
            built = {n.split(" ")[0] for e in exports if e["class"] == "SimpleConstructionScript" for q in e["props"] if q["name"] == "RootNodes" for n in q["value"]} | set(under)
            for name, node in ((n, v) for n, v in nodes if n in built):
                made = by_name.get(str(node.get("ComponentTemplate", "")).split(" ")[0])
                if made:
                    of = next((class_package(r) for r in refs if r.rstrip("'").endswith("." + made["class"])), "") if made["class"].endswith("_C") else ""
                    above = under.get(name) or node.get("ParentComponentOrVariableName", "None")
                    values = {}
                    self._lay(values, made["props"])
                    out[node["VariableName"]] = {"template": made["name"], "class": made["class"], "from": of, "values": values, "added": True, "on": "" if above == "None" else above,
                                                 "native": name not in under and bool(node.get("bIsParentComponentNative")), "socket": node.get("AttachToName", "None")}
            for e in exports:
                if e["outer"].startswith("Default__") and "Component" in e["class"]:
                    self._lay(out.setdefault(e["name"], {"class": e["class"], "values": {}, "added": False})["values"], e["props"])
        return out

    def roots(self, package):
        """The parts its Blueprints add that hang on none they add themselves, in the order they are made."""
        for p in reversed(self.chain(package)):
            by_name = {e["name"]: {q["name"]: q["value"] for q in e["props"]} for e in self.packages[p]["exports"] if e["class"] in ("SCS_Node", "SimpleConstructionScript")}
            for script in (v for v in by_name.values() if "RootNodes" in v):
                yield from (by_name[n.split(" ")[0]]["VariableName"] for n in script["RootNodes"] if n.split(" ")[0] in by_name)

    def status_built(self, package):
        """Every status component a creature's classes build, a parent's first: its class's package and its own values."""
        for p in reversed(self.chain(package)):
            for e in self.packages[p]["exports"]:
                if not e["default"] and "CharacterStatusComponent" in e["class"] and e["class"] != "SCS_Node":
                    yield next((class_package(r) for r in self.packages[p]["refs"] if r.rstrip("'").endswith("." + e["class"])), ""), e["props"]

    def status_part(self, package):
        """The one of them a creature uses, as `APrimalCharacter::PreInitializeComponents` picks it: the highest priority, and
        of those the first built."""
        if package not in self.status_parts:
            best, highest = ("", {}), None
            for found, own in self.status_built(package):
                self.read([found])
                out = self.defaults(found)
                self._lay(out, own)
                priority = out.get(("CharacterStatusComponentPriority", 0), {"value": 0})["value"]
                if highest is None or priority > highest:
                    best, highest = (found, out), priority
            self.status_parts[package] = best
        return self.status_parts[package]

    def part_defaults(self, package, word):
        found, own = self.part(package, word)
        self.read([found])
        out = self.defaults(found)
        for props in reversed(own):
            self._lay(out, props)
        return found, out


def element_type(decl):
    m = re.match(r"TArray<(.+),TSizedDefaultAllocator<32> *>", decl)
    return m[1].strip() if m else None


def _enum(a, decl, value):
    kind = re.search(r"enum ([\w:]+)", decl)
    names = a.layouts.enum(kind[1]) or a.layouts.enum(kind[1] + "::Type") if kind else {}
    short = value.split("::")[-1]
    if short not in names:
        raise Unanswered(f"enum value {value} of {decl}")
    return names[short]


def _bytes(a, decl, value, size):
    """A cooked value as the bytes its C++ field holds."""
    bare = decl.split(" ")[0] if not decl.startswith("TArray") else decl
    if re.match(r"float\b", decl):
        return struct.pack("<f", value)
    if re.match(r"double\b", decl):
        return struct.pack("<d", value)
    if isinstance(value, bool):
        return bytes([value]) + bytes(size - 1)
    if isinstance(value, str) and (decl.startswith("TEnumAsByte") or decl.startswith("unsigned char")):
        return bytes([_enum(a, decl, value)])
    if isinstance(value, (int, float)):
        return (int(value) & ((1 << 8 * size) - 1)).to_bytes(size, "little")
    if bare == "FName" or decl.startswith("FName "):
        return name_bytes(a, value)
    if isinstance(value, str) and bare in ("FString", "FStringAssetReference"):
        return _string(a, value)
    if isinstance(value, str) and bare.startswith(("TAssetPtr<", "TAssetSubclassOf<")):
        # What the file says is where it is. Nobody has looked yet whether that is loaded.
        return struct.pack("<iiii", -1, 0, 0, 0) + _string(a, value)
    if isinstance(value, str) and bare == "FText":
        out, said = a.alloc(size, "FText"), a.alloc(16, "FString", "a text")
        a.write(said, _string(a, value))
        a.call("FText::FromString", out, said)
        return a.read(out, size)
    if element_type(decl):
        return _array(a, element_type(decl), value)
    if decl.startswith("TSubobjectPtr"):
        raise KeepPart()
    if "TWeakObjectPtr<" in decl and value in (None, "", "None"):
        return bytes(8)
    if "TSubclassOf<" in decl or "*" in decl:
        if value in (None, "", "None"):
            return bytes(8)
        return struct.pack("<Q", a.blueprint_class(class_package(value) or value) if "Class'" in value or "TSubclassOf<" in decl else asset(a, value))
    if isinstance(value, dict):
        return _struct(a, bare, value)
    if bare == "FGuid" and isinstance(value, str) and re.fullmatch(r"[0-9a-f]{32}", value):
        return bytes.fromhex(value)
    raise Unanswered(f"cooked value {value!r} for a {decl}")


def _string(a, value):
    text = value.encode("utf-16-le") + b"\0\0"
    if len(text) == 2:
        return bytes(16)
    chars = a.alloc(len(text), note="text")
    a.write(chars, text)
    return struct.pack("<Qii", chars, len(text) // 2, len(text) // 2)


def asset(a, reference):
    """Something to point at. Its own fields are not loaded, so a read of one is an error."""
    kind, _, path = reference.rstrip("'").partition("'")
    if kind in ANIMATIONS and getattr(a, "animation", None) and (made := a.animation(path)):
        return made
    if reference not in a.assets and getattr(a, "load_asset", None) and (made := a.load_asset(kind, path, reference)):
        a.assets[reference] = made
    if reference not in a.assets:
        at = a.assets[reference] = a.alloc(0x400, note=f"asset {reference}", zero=False, keep=True)
        if a.layouts.known("U" + kind):
            # A loaded thing of its class. What the file says of it is not here.
            table = a.table_of("U" + kind)
            if table:
                a.write(at, struct.pack("<Q", BASE + table))
            a.set(at, "UObject", "ObjectFlags", 0)
            a.set(at, "UObject", "Class", a.blueprint_class("/Script/Engine." + kind))
            if kind == "StaticMesh":
                # Nothing that was made yet wears it.
                a.set(at, "UStaticMesh", "LinkedStaticMeshComponents", 0)
    return a.assets[reference]


def _struct(a, kind, value):
    """A struct starts as its own C++ constructor leaves it, when it has one, and takes the values the tags name."""
    size, fields, _ = a.layouts.of(kind)
    if "raw_len" in value:
        if value["raw_len"] != size:
            raise Unanswered(f"{value['raw_len']} plain bytes for a {kind} of {size}")
        if "hex" in value:
            raw = bytes.fromhex(value["hex"])
            if len(raw) != size:
                raise Unanswered(f"{len(raw)} hex bytes for a {kind} of {size}")
            return raw
        # One the engine writes as its plain bytes, such as a vector in a list: the dump gives them as floats.
        numbers = [float(x) for x in value.get("f32", "").split(",") if x.strip()]
        if 4 * len(numbers) != size:
            raise Unanswered(f"{value['raw_len']} plain bytes for a {kind} of {size}")
        return struct.pack(f"<{len(numbers)}f", *numbers)
    at = a.alloc(size, kind)
    ctor = f"??0{kind}@@QEAA@XZ"
    if ctor in a.by_mangled:
        a.call(ctor, at)
    for name, v in value.items():
        if name in fields:
            put(a, at, kind, name, 0, v)
    return a.read(at, size)


SCALAR_SIZES = {
    "char": 1, "signed char": 1, "unsigned char": 1, "bool": 1,
    "short": 2, "unsigned short": 2, "wchar_t": 2,
    "int": 4, "unsigned int": 4, "long": 4, "unsigned long": 4, "float": 4,
    "double": 8, "__int64": 8, "unsigned __int64": 8, "FName": 8, "FString": 16,
}


def _array(a, kind, items):
    if not items:
        return bytes(16)
    size = SCALAR_SIZES.get(kind) or (1 if kind.startswith("TEnumAsByte") else 8 if "*" in kind or "<" in kind and "TSubclassOf" in kind else a.layouts.size(kind))
    data = b"".join(_bytes(a, kind, v, size) for v in items)
    at = a.alloc(len(data), note=f"array of {kind}")
    a.write(at, data)
    return struct.pack("<Qii", at, len(items), len(items))


def put(a, obj, kind, name, index, value):
    """Puts one cooked value in its C++ field."""
    at, size, bit, nbits, decl = a.layouts.field(kind, name)
    if nbits:
        a.set(obj, kind, name, bool(value))
        return
    count = re.search(r"\[(\d+)\]$", decl)
    each = size // int(count[1]) if count else size
    if isinstance(value, dict):
        if "raw_len" in value:
            a.write(obj + at + each * index, _struct(a, decl.split(" ")[0], value))
            return
        # What the tags leave out stays as the constructor left it.
        inside, own = decl.split(" ")[0], a.layouts.of(decl.split(" ")[0])[1]
        for field, v in value.items():
            if field in own:
                put(a, obj + at + each * index, inside, field, 0, v)
        return
    # `CollisionCylinder (CapsuleComponent)` is a part inside the class's own file: the one the constructor made.
    if "*" in decl and isinstance(value, str) and re.fullmatch(r"\S+ \(\w+\)", value) and a.u64(obj + at + each * index):
        raise KeepPart()
    data = _bytes(a, decl, value, each)
    a.write(obj + at + each * index, data[:each].ljust(each, b"\0"))


def apply(a, obj, kind, props):
    """Puts a class's cooked values on an object. A value of a type this cannot write is left unreadable."""
    fields = a.layouts.of(kind)[1]
    for (name, index), prop in props.items():
        if name not in fields:
            continue
        try:
            put(a, obj, kind, name, index, prop["value"])
        except KeepPart:
            pass
        except (Unanswered, KeyError, TypeError, ValueError, AttributeError, struct.error) as e:
            a.unreadable.setdefault(f"{kind}.{name}", str(e))
            at, size, *_ = fields[name]
            a.unfill(obj + at, size)

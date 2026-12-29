"""Blueprints' own functions, run by ARK's own interpreter.

A Blueprint's script and variables come from its cooked file (`blood-ark-bpvm in-memory`), laid out as the running game
holds them: `UFunction` and `UProperty` objects with ARK's own virtual functions, and scripts whose places for objects and
names are filled in. `UObject::ProcessEvent` of the program then runs them, and what they call is ARK's own code. What a
script names and nobody could make is a thing whose every read stops the call with its name.
"""
import hashlib
import os
import pickle
import re
import struct
import subprocess
from pathlib import Path

from unicorn import UcError

from ark_image import BASE, KEEP, Unanswered
from cooked import _bytes, asset, element_type, package_file
from engine_calls import class_of, construct, name_bytes, register

BPVM = Path(__file__).parent.parent / "blood-ark-bpvm"


def _reader_code():
    h = hashlib.sha256()
    try:
        ver = subprocess.run(["blood", "--version"], capture_output=True, text=True, check=False)
        h.update(ver.stdout.encode())
    except OSError:
        pass
    for name in ("loader.blood", "opcodes.blood", "main.blood", "package.blood"):
        h.update((BPVM / name).read_bytes())
    return h.hexdigest()[:16]


READER_CODE = _reader_code()
NATIVE, OUT_PARMS = 0x400, 0x400000
PARM, OUT, ZEROED, RETURNED, PLAIN, NOTHING_TO_FREE = 0x80, 0x100, 0x200, 0x400, 0x40000000, 0x1000000000
NUMBERS = {"FloatProperty": ("float", 4), "IntProperty": ("int", 4), "DoubleProperty": ("double", 8), "ByteProperty": ("unsigned char", 1), "UInt32Property": ("unsigned int", 4),
           "UInt16Property": ("unsigned short", 2), "Int16Property": ("short", 2), "Int8Property": ("signed char", 1), "UInt64Property": ("unsigned __int64", 8), "Int64Property": ("__int64", 8),
           "NameProperty": ("FName", 8), "ObjectProperty": ("UObject *", 8), "ClassProperty": ("TSubclassOf<UObject>", 8), "WeakObjectProperty": ("TWeakObjectPtr<UObject>", 8)}
# Kinds that are nothing when all their bytes are zero, but own memory.
OWNERS = {"StrProperty": ("FString", 16), "ArrayProperty": ("TArray", 16), "DelegateProperty": ("FScriptDelegate", 16), "MulticastDelegateProperty": ("TArray", 16), "InterfaceProperty": ("FScriptInterface", 16),
          "AssetClassProperty": ("TAssetSubclassOf<UObject>", 32), "AssetObjectProperty": ("TAssetPtr<UObject>", 32)}
MEMBER_KINDS = [(r"float\b", "FloatProperty"), (r"double\b", "DoubleProperty"), (r"bool\b", "BoolProperty"), (r"int\b", "IntProperty"), (r"unsigned int\b", "UInt32Property"),
                (r"unsigned char\b|TEnumAsByte|enum ", "ByteProperty"), (r"unsigned short\b", "UInt16Property"), (r"short\b", "Int16Property"), (r"unsigned __int64\b", "UInt64Property"), (r"__int64\b", "Int64Property"), (r"FName\b", "NameProperty"), (r"FString\b", "StrProperty"), (r"FText\b", "TextProperty"), (r"TScriptInterface<", "InterfaceProperty"),
                (r"TArray<", "ArrayProperty"), (r"TSubclassOf<", "ClassProperty"), (r"TAssetSubclassOf<", "AssetClassProperty"), (r"TAssetPtr<", "AssetObjectProperty"), (r"TWeakObjectPtr<", "WeakObjectProperty"), (r"TSubobjectPtr<", "ObjectProperty"), (r"(class |struct )?[UA]\w+ ?\*", "ObjectProperty"), (r"F\w+", "StructProperty")]


def reader():
    """The program that reads scripts out of cooked files, built when the source that reads them changed, or `$BPVM`."""
    if given := os.environ.get("BPVM"):
        return Path(given)
    at = KEEP / f"bpvm-{READER_CODE}"
    if not at.exists():
        KEEP.mkdir(parents=True, exist_ok=True)
        part = at.with_suffix(f".{os.getpid()}")
        build = subprocess.run(["blood", "build", "--dev", "-o", str(part)], cwd=BPVM, stdout=subprocess.DEVNULL)
        if build.returncode:
            subprocess.run(["blood", "pkg", "fetch"], cwd=BPVM.parent, check=True, stdout=subprocess.DEVNULL)
            subprocess.run(["blood", "build", "--dev", "-o", str(part)], cwd=BPVM, check=True, stdout=subprocess.DEVNULL)
        part.replace(at)
    return at


def member_kind(decl, layouts=None):
    decl = decl.removeprefix("const ")
    kind = next((kind for pattern, kind in MEMBER_KINDS if re.match(pattern, decl)), None)
    if layouts and (kind == "StructProperty" or not kind and re.match(r"E\w+(::\w+)?\b", decl)):
        word = re.match(r"[\w:]+", decl)[0]
        if not kind:
            return "ByteProperty" if layouts.enum(word) else None
        # What tells others is a kind of its own, though the program declares a struct for each.
        while layouts.known(word) and (up := next((b for at, b in layouts.of(word)[2] if at == 0), None)):
            if up.startswith(("TMulticastScriptDelegate<", "TScriptDelegate<")):
                return "MulticastDelegateProperty" if up[1] == "M" else "DelegateProperty"
            word = up
    return kind


# What is made here from what its file says, rather than only pointed at.
MADE_HERE = {"Class", "BlueprintGeneratedClass", "WidgetBlueprintGeneratedClass", "AnimBlueprintGeneratedClass", "Function", "UserDefinedEnum", "UserDefinedStruct", "Enum", "ScriptStruct", "Package"}


class Package:
    def __init__(self, package, lines):
        """Paths inside the package are written with the package in front, like those outside it."""
        full = lambda path: path if path.startswith("/") or not path else f"{package}.{path}"
        self.classes, self.functions, self.variables, self.structs, self.enums = {}, {}, {}, {}, {}
        for line in lines:
            what, *f = line.split("\t")
            if what == "class":
                self.classes[full(f[0])] = full(f[1]), int(f[2]), [full(i) for i in f[3].split("|") if i]
            elif what == "struct":
                self.structs[full(f[0])] = int(f[2])
            elif what == "enum":
                self.enums[full(f[0])] = f[1].split("|") if f[1] else []
            elif what == "function":
                places = [p.split(" ", 2) for p in f[5].split("|")] if f[5] else []
                places = [(int(at), full(rest[0] if len(rest) == 1 else " ".join(rest))) if of == "object" else (int(at), (int(rest[0]), " ".join(rest[1:]))) for at, of, *rest in
                          ((p[0], p[1], *p[2].split(" ", 1)) for p in places)]
                self.functions[full(f[0])] = int(f[1]), bytes.fromhex(f[4]), places
            elif what == "variable":
                self.variables.setdefault(full(f[0]), []).append((f[1], f[2], int(f[3]), int(f[4]), full(f[5])))
            elif what == "error":
                raise Unanswered(f"the script reader on {package}: {f[0]}")


class Blueprints:
    def __init__(self, w):
        self.w, self.a = w, w.ark
        self.packages, self.things, self.layouts_of = {}, {}, {}
        self.kinds, self.asked_kinds = {}, 0
        # Members of C++ structs no Blueprint variable can be made of, with why.
        self.left_out = {}
        self.reader = reader()
        self.a.find_function = self.find
        # ARK's start-up code that lists the interpreter's steps and casts.
        for name, places in self.a.by_name.items():
            if re.match(r"`dynamic initializer for 'UObjectexec\w+Temp''", name):
                self.a.call(BASE + places[0][0])
        self.native = {}
        for name, places in self.a.by_name.items():
            kind, _, function = name.rpartition("::exec")
            if kind and function:
                self.native[kind, function.lower()] = places[0][0]

    # ---- cooked files ------------------------------------------------------------------------------------------------

    def read_packages(self, packages):
        """One Blood reader for a bounded group. Keep the original rows for the interpreter."""
        paths, fresh, ready = [], [], {}
        for package in packages:
            f = package_file(package)
            if not f.exists():
                continue
            stamp = f.stat()
            key = f"{package} {f} {stamp.st_size} {stamp.st_mtime_ns} {READER_CODE}"
            at = KEEP / "scripts" / hashlib.sha256(key.encode()).hexdigest()
            paths.append(package)
            if at.exists():
                try:
                    ready[package] = pickle.loads(at.read_bytes())
                    continue
                except (PermissionError, EOFError, OSError):
                    pass
            fresh.append((package, str(f), at))
        if fresh:
            args = [arg for package, file, _ in fresh for arg in (package, file)]
            run = subprocess.run([str(self.reader), "script-inputs", *args], capture_output=True, text=True)
            groups = []
            for row in run.stdout.splitlines():
                if row.startswith("package\t"):
                    groups.append((row[8:], [], [], []))
                elif not groups:
                    raise Unanswered(f"missing package header for {fresh[0][0]}")
                elif row.startswith("library\t"):
                    groups[-1][1].append(row[8:])
                elif row.startswith("near\t"):
                    groups[-1][2].append(row[5:])
                elif row.startswith("error\t"):
                    raise Unanswered(f"the script reader on {fresh[len(groups)-1][0]}: {row[6:]}")
                else:
                    groups[-1][3].append(row)
            if run.returncode or [g[0] for g in groups] != [f for _, f, _ in fresh]:
                raise Unanswered(f"incomplete script reader output for {fresh[0][0]}: {run.stderr[-300:]}")
            (KEEP / "scripts").mkdir(parents=True, exist_ok=True)
            for (package, _, at), (_, libraries, nearby, lines) in zip(fresh, groups):
                ready[package] = libraries, nearby, lines
                part = at.with_suffix(f".{os.getpid()}")
                part.write_bytes(pickle.dumps(ready[package]))
                try:
                    part.replace(at)
                except PermissionError:
                    part.unlink(missing_ok=True)
        for package in paths:
            yield package, ready[package]

    def of(self, package):
        if package not in self.packages:
            found = next(self.read_packages([package]), None)
            if found is None:
                raise Unanswered(f"no file of {package} in the cooked content here")
            self.packages[package] = Package(package, found[1][2])
        return self.packages[package]

    def class_path(self, package):
        classes = list(self.of(package).classes)
        if len(classes) != 1:
            raise Unanswered(f"{package} has {len(classes)} classes")
        return classes[0]

    def class_flags(self, package):
        return self.of(package).classes[self.class_path(package)][1]

    def interfaces(self, package):
        """The interface classes its Blueprint says it has."""
        return [self.named(i) for i in self.of(package).classes[self.class_path(package)][2]]

    # ---- what a script names -----------------------------------------------------------------------------------------

    def named(self, path):
        """The object a script means by a path."""
        if path not in self.things:
            try:
                self.things[path] = self._make(path)
            except Unanswered as e:
                self.things[path] = self.unknown(f"{path} ({e})")
        return self.things[path]

    def _library(self, package):
        self.w.cooked.read([package])
        return self.w.cooked.packages[package] is not None and "UBlueprintFunctionLibrary" in self.native_chain(self.native_class(self.w.cooked.native(package)))

    def _said_kind(self, path):
        """What a file that was read says another one's thing is, by its class's name."""
        read = self.w.cooked.packages
        for p in list(read)[self.asked_kinds:]:
            for r in read[p]["refs"] if read[p] else ():
                kind, _, of = r.rstrip("'").partition("'")
                self.kinds.setdefault(of, kind)
        self.asked_kinds = len(read)
        return self.kinds.get(path)

    def unknown(self, what):
        return self.a.alloc(0x400, note=what, zero=False, keep=True)

    def _make(self, path):
        a = self.a
        package, *inside = path.split(".")
        if package.startswith("/Script/"):
            if inside[0].startswith("Default__"):
                # What a C++ class's static functions are called on: they never look at it.
                kind = self.native_class(inside[0][9:])
                if "Library" not in kind and (made := self._default_of(kind)):
                    return made
                at = a.alloc(a.layouts.size(kind), kind, note=f"the default {kind}", zero=False, keep=True)
                if kind[0] == "A":
                    # Whether a call of one is made here is asked of it all the same.
                    a.set(at, kind, "Role", 3)
                    a.set(at, kind, "RemoteRole", 0)
                a.write(at, struct.pack("<Q", BASE + a.table_of(kind)))
                a.set(at, "UObject", "ObjectFlags", 0)
                a.set(at, "UObject", "Class", class_of(a, kind))
                a.set(at, "UObject", "Outer", 0)
                return at
            if len(inside) == 1 and not self.is_class(inside[0]) and a.layouts.known("F" + inside[0]):
                return self.named(f"/Script/CoreUObject.Object.{inside[0]}")
            if len(inside) == 1 and not self.is_class(inside[0]) and (names := self.registered("UEnum", inside[0])):
                return self.enum_object(path, names)
            if len(inside) == 1:
                return class_of(a, self.native_class(inside[0]))
            *owner, name = inside
            if a.layouts.known("F" + name) and len(owner) == 1 and (owner == ["Object"] or self.is_class(owner[0]) and name not in a.layouts.of(self.native_class(owner[0]))[1]):
                # A struct is one, whichever class's header it stands in.
                return self.named(f"/Script/CoreUObject.Object.{name}") if owner != ["Object"] or not package.endswith("/CoreUObject") else self.struct_object(path)
            if len(owner) == 1 and (names := self.registered("UEnum", name)):
                return self.enum_object(path, names)
            kind = "F" + owner[-1] if owner[-1] != "Object" and a.layouts.known("F" + owner[-1]) and not self.is_class(owner[-1]) or len(owner) == 2 else self.native_class(owner[-1])
            return self.native_function(kind, name) or self.event_without_body(kind, name) or self.member(kind, name)
        if made := getattr(a, "animation", lambda _: 0)(path):
            return made
        # A picture, a sound or the like: a file that names it says what it is.
        kind = self._said_kind(path)
        if kind and kind not in MADE_HERE and not kind.endswith("Property") and a.layouts.known("U" + kind):
            return asset(a, f"{kind}'{path}'")
        cooked = self.of(package)
        if inside and inside[0].startswith("Default__") and self._library(package):
            # What the functions of a class with nothing but functions are called on.
            at = a.alloc(a.layouts.size("UObject"), "UObject", note=f"the default {package}", zero=False, keep=True)
            a.write(at, struct.pack("<Q", BASE + a.table_of("UBlueprintFunctionLibrary")))
            a.set(at, "UObject", "ObjectFlags", 0)
            a.set(at, "UObject", "Class", self.w.blueprint_class(package))
            return at
        if inside and inside[0].startswith("Default__"):
            # The same for any other class whose functions need no object.
            native = self.native_class(self.w.cooked.native(package))
            at = a.alloc(a.layouts.size(native), native, note=f"the default {package}", zero=False, keep=True)
            a.write(at, struct.pack("<Q", BASE + a.table_of(native)))
            for field, value in (("ObjectFlags", 0), ("Class", self.w.blueprint_class(package)), ("Outer", 0), *((("Role", 3), ("RemoteRole", 0)) if native[0] == "A" else ())):
                a.set(at, native, field, value)
            return at
        if path in cooked.classes:
            return self.w.blueprint_class(package)
        if path in cooked.functions:
            return self.script(path)
        if path in cooked.structs:
            return self.made_struct(path)
        if path in cooked.enums:
            return self.enum_object(path, cooked.enums[path])
        owner, _, name = path.rpartition(".")
        if owner in cooked.classes or owner in cooked.functions:
            if owner in cooked.functions:
                self.script(owner)
            else:
                self.lay_out(package)
            if path in self.things:
                return self.things[path]
        raise Unanswered("not loaded")

    def registered(self, what, name):
        """What ARK's own code calls the members of an enum or struct as it makes it known to Blueprints, in its order."""
        a = self.a
        if not hasattr(self, "makers"):
            self.makers = {}
            for made, places in a.by_name.items():
                if m := re.fullmatch(r"Z_Construct_(UEnum|UScriptStruct)_\w+?_([EF]\w+)", made):
                    # A name may have the line in it too, so every end of it is one it could be known by.
                    parts = made.split("_")
                    for k in range(3, len(parts)):
                        self.makers.setdefault((m[1], "_".join(parts[k:])), places[0])
        if what == "UClass" and (made := a.by_name.get(f"Z_Construct_UClass_{name}")):
            self.makers[what, name] = made[0]
        if (what, name) not in self.makers:
            return []
        import capstone
        rva, size, *_ = self.makers[what, name]
        said = []
        for one in capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64).disasm(a.read(BASE + rva, size), BASE + rva):
            if one.mnemonic == "lea" and (m := re.search(r"\[rip ([+-]) 0x([0-9a-f]+)\]", one.op_str)):
                at = one.address + one.size + (int(m[2], 16) if m[1] == "+" else -int(m[2], 16))
                raw = a.read(at, 2) if BASE < at < a.data_from else b""
                if raw and re.fullmatch(rb"[A-Za-z_]\0", raw) and re.fullmatch(r"[\w:]+", text := a.wide(at)):
                    said.append(text)
        return list(dict.fromkeys(t for t in said if t != name and t != name[1:]))

    def enum_object(self, path, names):
        """A list of names as Blueprints ask about it. What it shows players for each is not made."""
        a, kind = self.a, "UUserDefinedEnum" if path.startswith("/Game/") else "UEnum"
        at = self.things[path] = a.alloc(a.layouts.size(kind), kind, note=f"enum {path}", zero=False, keep=True)
        a.write(at, struct.pack("<Q", BASE + a.by_mangled[f"??_7{kind}@@6B@"]))
        a.set(at, kind, "Class", class_of(a, kind))
        a.set(at, kind, "Name", name_bytes(a, path.rsplit(".", 1)[1]))
        a.set(at, kind, "ObjectFlags", 0)
        a.set(at, kind, "Outer", 0)
        memory = a.alloc(8 * max(len(names), 1), note=f"names of {path}", keep=True)
        a.write(memory, b"".join(name_bytes(a, n) for n in names))
        a.set(at, kind, "Names", struct.pack("<Qii", memory, len(names), len(names)))
        if kind == "UUserDefinedEnum":
            self._shown_names(at, path)
            a.layouts.enums[path.rsplit(".", 1)[1]] = {n.rsplit("::", 1)[-1]: k for k, n in enumerate(names)}
        return at

    def _default_of(self, kind):
        """The object a C++ class starts from, as its own constructor leaves it, or nothing when that needs what is not here."""
        a = self.a
        keeping, a.keeping = a.keeping, True
        try:
            at = construct(a, kind)
        except (Unanswered, UcError, KeyError):
            return None
        finally:
            a.keeping = keeping
        a.noted[at] = f"the default {kind}"
        for field, value in (("ObjectFlags", 0), ("Outer", 0), *((("Role", 3), ("RemoteRole", 0)) if kind[0] == "A" else ())):
            a.set(at, kind, field, value)
        return at

    def _shown_names(self, at, path):
        """What players read for each name of a list somebody made in the editor."""
        a, package = self.a, path.split(".")[0]
        self.w.cooked.read([package])
        made = next((e for e in (self.w.cooked.packages[package] or {"exports": ()})["exports"] if e["class"] == "UserDefinedEnum"), None)
        shown = next((p["value"] for p in made["props"] if p["name"] == "DisplayNames"), []) if made else None
        if shown is None or any(not isinstance(text, str) for text in shown):
            return  # Reading them is then the error.
        size = a.layouts.size("FText")
        memory = a.alloc(size * max(len(shown), 1), note=f"shown names of {path}", keep=True)
        for k, text in enumerate(shown):
            wide = (text + "\0").encode("utf-16-le")
            letters, said = a.alloc(len(wide), note="a text", keep=True), a.alloc(16, note="a text", keep=True)
            a.write(letters, wide)
            a.write(said, struct.pack("<Qii", letters, len(wide) // 2, len(wide) // 2) if text else bytes(16))
            a.keeping = True
            try:
                a.call("FText::FromString", memory + size * k, said)
            finally:
                a.keeping = False
        a.set(at, "UUserDefinedEnum", "DisplayNames", struct.pack("<Qii", memory, len(shown), len(shown)))

    def made_struct(self, path):
        """A struct somebody made in the editor: its members in order, and nothing in them to start with."""
        a, package = self.a, path.split(".")[0]
        name = "F" + path.rsplit(".", 1)[1]
        at = self.things[path] = a.alloc(a.layouts.size("UScriptStruct"), "UScriptStruct", note=f"struct {name}", keep=True)
        a.write(at, struct.pack("<Q", BASE + a.by_mangled["??_7UUserDefinedStruct@@6B@"]))
        a.set(at, "UScriptStruct", "Class", class_of(a, "UUserDefinedStruct"))
        a.set(at, "UScriptStruct", "Name", name_bytes(a, name[1:]))
        a.set(at, "UScriptStruct", "StructFlags", self.of(package).structs[path])
        a.set(at, "UScriptStruct", "bPrepareCppStructOpsCompleted", 1)
        end, most, chain, fields = 0, 1, [], {}
        for each, kind, count, marks, holds in self.of(package).variables.get(path, ()):
            prop = self.variable(path, each, kind, count, marks, holds)
            align, size = self.alignment(kind, holds), a.get(prop, "UProperty", "ElementSize")
            offset, most = (end + align - 1) & -align, max(most, align)
            end = offset + count * size
            a.set(prop, "UProperty", "Offset_Internal", offset)
            fields[each] = offset, count * size, 0, 0, f"{self.decl(path, each, kind, holds)} {each}" + (f"[{count}]" if count > 1 else "")
            chain.append(prop)
        end = (end + most - 1) & -most
        a.set(at, "UScriptStruct", "PropertiesSize", end)
        a.set(at, "UScriptStruct", "MinAlignment", most)
        self._link(at, chain)
        # From here on it is a type like the program's own.
        a.layouts.types[name] = end, fields, []
        return at

    def members(self, struct_at):
        """The names of a struct's members, in the order a script lists them."""
        a, out = self.a, []
        prop = a.get(struct_at, "UStruct", "PropertyLink")
        while prop:
            out.append(a.name_of_index[a.i32(prop + a.layouts.field("UObject", "Name")[0])])
            prop = a.get(prop, "UProperty", "PropertyLinkNext")
        return out

    def is_class(self, name):
        return any(self.a.layouts.known(letter + name) for letter in "UA")

    def native_class(self, name):
        kind = next((letter + name for letter in "UA" if self.a.layouts.known(letter + name)), None)
        if not kind:
            raise Unanswered(f"no C++ class {name}")
        return kind

    def native_chain(self, kind):
        while kind:
            yield kind
            kind = next((b for at, b in self.a.layouts.of(kind)[2] if at == 0), None)

    # ---- functions ---------------------------------------------------------------------------------------------------

    def find(self, cls, name):
        """`FindFunctionByName`: the most derived class that has it."""
        a = self.a
        while cls:
            kind = a.class_names[cls]
            if kind.startswith("/"):
                path = f"{self.class_path(kind)}.{name}".lower()
                found = next((p for p in self.of(kind).functions if p.lower() == path), None)
                if found:
                    return self.named(found)
                cls = a.get(cls, "UClass", "SuperStruct")
            else:
                return self.native_function(kind, name) or self.event_without_body(kind, name)
        return 0

    def native_function(self, kind, name):
        """A C++ function Blueprints can call. Its script-side start (`exec...`) reads the arguments itself."""
        a = self.a
        kind = next((k for k in self.native_chain(kind) if (k, name.lower()) in self.native), None)
        if not kind:
            return 0
        key = f"{kind}::exec{name.lower()}"
        if key not in self.things:
            at = self.things[key] = self._function(name, class_of(a, kind), f"function {kind}::{name}")
            a.set(at, "UFunction", "FunctionFlags", NATIVE)
            a.set(at, "UFunction", "Func", BASE + self.native[kind, name.lower()])
            self._native_parameters(at, kind, name)
        return self.things[key]

    def event_without_body(self, kind, name):
        """An event of a C++ class that only Blueprints give a body. A script may call its parent's: it has no script, so
        `CallFunction` reads the arguments and runs nothing."""
        # One that is handed nothing has no such struct: only the C++ function that raises it.
        kind = next((k for k in self.native_chain(kind) if self.a.layouts.known(f"{k[1:]}_event{name}_Parms") or re.match("Receive|UserConstructionScript|BP|K2_", name) and f"{k}::{name}" in self.a.by_name), None)
        if not kind:
            return 0
        key = f"{kind}::event{name.lower()}"
        if key not in self.things:
            at = self.things[key] = self._function(name, class_of(self.a, kind), f"event {kind}::{name}")
            for field in ("FunctionFlags", "FirstPropertyToInit"):
                self.a.set(at, "UFunction", field, 0)
            self.a.set(at, "UFunction", "Script", bytes(16))
            self.a.set(at, "UFunction", "NumParms", 0)
            self.a.no_code.add(at)
            self._native_parameters(at, kind, name)
        return self.things[key]

    def _native_parameters(self, at, kind, name):
        """What C++ code hands to an event of its own: a struct with every parameter in order."""
        a = self.a
        parms = f"{kind[1:]}_event{name}_Parms"
        if not a.layouts.known(parms):
            return
        size, fields, _ = a.layouts.of(parms)
        chain = []
        for field, (offset, each, _, _, decl) in fields.items():
            prop = self.member(parms, field)
            flags = a.get(prop, "UProperty", "PropertyFlags") | PARM | (OUT | RETURNED if field == "ReturnValue" else 0)
            a.set(prop, "UProperty", "PropertyFlags", flags)
            chain.append(prop)
            if field == "ReturnValue":
                a.set(at, "UFunction", "ReturnValueOffset", offset)
        a.set(at, "UFunction", "ParmsSize", size)
        a.set(at, "UFunction", "PropertiesSize", size)
        self._link(at, chain)

    def _function(self, name, owner, note):
        a = self.a
        at = a.alloc(a.layouts.size("UFunction"), "UFunction", note=note, keep=True)
        a.write(at, struct.pack("<Q", BASE + a.by_mangled["??_7UFunction@@6B@"]))
        a.set(at, "UFunction", "Class", class_of(a, "UFunction"))
        a.set(at, "UFunction", "Name", name_bytes(a, name))
        a.set(at, "UFunction", "Outer", owner)
        a.set(at, "UFunction", "ReturnValueOffset", 0xFFFF)
        return at

    def script(self, path):
        """A Blueprint's function: its script, parameters and variables."""
        a = self.a
        if path in self.things:
            return self.things[path]
        package = path.split(".")[0]
        flags, code, places = self.of(package).functions[path]
        at = self.things[path] = self._function(path.rsplit(".", 1)[1], self.w.blueprint_class(package), f"function {path}")
        a.set(at, "UFunction", "Func", BASE + a.rva("UObject::ProcessInternal"))
        chain, size, parms = [], 0, 0
        for name, kind, count, marks, holds in self.of(package).variables.get(path, ()):
            prop = self.variable(path, name, kind, count, marks, holds)
            align = self.alignment(kind, holds)
            offset = (size + align - 1) & -align
            size = offset + count * a.get(prop, "UProperty", "ElementSize")
            a.set(prop, "UProperty", "Offset_Internal", offset)
            if marks & PARM:
                parms = size
                if marks & RETURNED:
                    a.set(at, "UFunction", "ReturnValueOffset", offset)
                if marks & OUT:
                    flags |= OUT_PARMS
            elif not a.get(at, "UFunction", "FirstPropertyToInit") and not a.get(prop, "UProperty", "PropertyFlags") & ZEROED:
                a.set(at, "UFunction", "FirstPropertyToInit", prop)
            chain.append(prop)
        for field, value in (("FunctionFlags", flags), ("ParmsSize", parms), ("PropertiesSize", (size + 15) & -16), ("NumParms", sum(bool(v[3] & PARM) for v in self.of(package).variables.get(path, ())))):
            a.set(at, "UFunction", field, value)
        self._link(at, chain)
        code = bytearray(code)
        for where, what in places:
            if isinstance(what, str):
                code[where:where + 8] = struct.pack("<Q", self.named(what))
            else:
                index = struct.unpack("<i", name_bytes(a, what[1], split=False)[:4])[0]
                code[where:where + 12] = struct.pack("<iiI", index, index, what[0])
        if code:
            memory = a.script_memory(code)
            a.set(at, "UFunction", "Script", struct.pack("<Qii", memory, len(code), len(code)))
        return at

    def _link(self, owner, chain):
        a = self.a
        for first, after, some in (("Children", "Next", chain), ("PropertyLink", "PropertyLinkNext", chain),
                                   ("DestructorLink", "DestructorLinkNext", [p for p in chain if not a.get(p, "UProperty", "PropertyFlags") & NOTHING_TO_FREE])):
            a.set(owner, "UStruct", first, some[0] if some else 0)
            for prop, following in zip(some, [*some[1:], 0]):
                a.set(prop, "UProperty", after, following)

    # ---- variables ---------------------------------------------------------------------------------------------------

    def variable(self, owner, name, kind, count, marks, holds):
        path = f"{owner}.{name}"
        if path not in self.things:
            self.things[path] = self.property(path, name, kind, count, marks, holds)
        return self.things[path]

    def property(self, path, name, kind, count, marks, holds):
        a = self.a
        c = "U" + kind
        at = a.alloc(a.layouts.size(c), c, note=f"variable {path}", keep=True)
        a.write(at, struct.pack("<Q", BASE + a.by_mangled[f"??_7{c}@@6B@"]))
        a.set(at, c, "Class", class_of(a, c))
        a.set(at, c, "Name", name_bytes(a, name))
        a.set(at, c, "ArrayDim", count)
        if kind == "BoolProperty":
            size, more = 1, ZEROED | PLAIN | NOTHING_TO_FREE
            for field, value in (("FieldSize", 1), ("ByteOffset", 0), ("ByteMask", 1), ("FieldMask", 255)):
                a.set(at, c, field, value)
        elif kind in NUMBERS:
            size, more = NUMBERS[kind][1], ZEROED | PLAIN | NOTHING_TO_FREE
        elif kind in OWNERS:
            size, more = OWNERS[kind][1], ZEROED
        elif kind == "TextProperty":
            size, more = a.layouts.size("FText"), 0
        elif kind == "StructProperty":
            struct_at = self.named(holds)
            if a.kind_of(struct_at) != "UScriptStruct":
                raise Unanswered(f"variable {path} of an unknown struct")
            size, flags, names = a.get(struct_at, "UStruct", "PropertiesSize"), a.get(struct_at, "UScriptStruct", "StructFlags"), a.layouts.enum("EStructFlags")
            more = sum(mark for word, mark in (("STRUCT_ZeroConstructor", ZEROED), ("STRUCT_IsPlainOldData", PLAIN), ("STRUCT_NoDestructor", NOTHING_TO_FREE)) if flags & names[word])
            a.set(at, c, "Struct", struct_at)
        else:
            raise Unanswered(f"variable {path} is a {kind}")
        if kind == "ObjectProperty" and holds:
            a.set(at, c, "PropertyClass", self.named(holds))
        if kind == "ArrayProperty":
            inner = next(iter(self.of(path.split(".")[0]).variables.get(path, ())), None) if path.startswith("/Game/") else None
            a.set(at, c, "Inner", self.variable(path, *inner) if inner else self.unknown(f"what {path} holds"))
        a.set(at, c, "ElementSize", size)
        a.set(at, c, "PropertyFlags", marks | more)
        return at

    def member(self, kind, name):
        """A C++ field, as Blueprints see it."""
        a = self.a
        path = f"{kind}.{name}"
        if path in self.things:
            return self.things[path]
        fields = a.layouts.of(kind)[1]
        if name not in fields:
            raise Unanswered(f"{kind} has no field or Blueprint function {name}")
        offset, size, bit, nbits, decl = fields[name]
        what = "BoolProperty" if nbits else member_kind(decl, a.layouts)
        if not what:
            raise Unanswered(f"{path} is a {decl}")
        count = re.search(r"\[(\d+)\]$", decl)
        count = int(count[1]) if count else 1
        def struct_of(d, w):
            if w != "StructProperty":
                return ""
            m = re.match(r"(?:struct\s+)?F(\w+)", d)
            if not m:
                raise Unanswered(f"struct {d}")
            return "/Script/CoreUObject.Object." + m[1]
        at = self.things[path] = self.property(path, name, what, count, 0, struct_of(decl, what))
        of = element_type(decl) if what == "ArrayProperty" else None
        inner = member_kind(of, a.layouts) if of else None
        if inner:
            a.set(at, "UArrayProperty", "Inner", self.property(f"{path}[]", name, inner, 1, 0, struct_of(of, inner)))
        # ARK keeps a flag by the very byte it is in: a script tests the first byte it is given and no other.
        a.set(at, "UProperty", "Offset_Internal", offset + bit // 8)
        if nbits:
            for field, value in (("ByteOffset", 0), ("ByteMask", 1 << bit % 8), ("FieldMask", 1 << bit % 8)):
                a.set(at, "UBoolProperty", field, value)
            # Its byte holds other flags too, so it may not be copied whole.
            a.set(at, "UProperty", "PropertyFlags", a.get(at, "UProperty", "PropertyFlags") & ~PLAIN)
        elif a.get(at, "UProperty", "ElementSize") * count != size:
            raise Unanswered(f"{path} is {size} bytes and not {count} times a {what}")
        return at

    def alignment(self, kind, holds):
        if kind == "BoolProperty":
            return 1
        if kind in NUMBERS:
            return 4 if kind in ("NameProperty", "WeakObjectProperty") else NUMBERS[kind][1]
        return self.a.get(self.named(holds), "UStruct", "MinAlignment") if kind == "StructProperty" else 8

    def struct_object(self, path):
        """A C++ struct as Blueprints know it, with ARK's own code to copy and clear one."""
        a = self.a
        name = "F" + path.rsplit(".", 1)[1]
        at = self.things[path] = a.alloc(a.layouts.size("UScriptStruct"), "UScriptStruct", note=f"struct {name}", keep=True)
        a.write(at, struct.pack("<Q", BASE + a.by_mangled["??_7UScriptStruct@@6B@"]))
        a.set(at, "UScriptStruct", "Class", class_of(a, "UScriptStruct"))
        a.set(at, "UScriptStruct", "Name", name_bytes(a, name[1:]))
        a.set(at, "UScriptStruct", "PropertiesSize", a.layouts.size(name))
        align = self.struct_alignment(name)
        a.set(at, "UScriptStruct", "MinAlignment", align)
        table = next((rva for rva, *_ in a.by_name.get(f"UScriptStruct::TCppStructOps<{name}>::`vftable'", ())), None)
        if table is None:
            raise Unanswered(f"no code to copy a {name}")
        ops = a.alloc(16, note=f"code of {name}", keep=True)
        a.write(ops, struct.pack("<Qii", BASE + table, a.layouts.size(name), align))
        a.set(at, "UScriptStruct", "CppStructOps", ops)
        a.call("UScriptStruct::PrepareCppStructOps", at)
        # A script that writes a whole struct gives one value a member, in their order.
        members, known = [], {field for up in self.native_chain(name) for field in self.registered("UScriptStruct", up)}
        for field in a.layouts.of(name)[1]:
            if known and field not in known or field == "AlignmentDummy":
                continue
            try:
                members.append(self.member(name, field))
            except Unanswered as e:
                self.left_out.setdefault(name, []).append(str(e))
        self._link(at, members)
        return at

    def struct_alignment(self, name):
        layouts, most = self.a.layouts, 1
        for _, size, _, _, decl in layouts.of(name)[1].values():
            if "*" in decl or decl.startswith(("T", "FString", "FText")) and not decl.startswith("TEnumAsByte"):
                most = max(most, 8)
            elif re.match(r"F\w+", decl) and decl.split(" ")[0] != "FName" and layouts.known(decl.split(" ")[0]):
                most = max(most, self.struct_alignment(decl.split(" ")[0]))
            else:
                count = re.search(r"\[(\d+)\]$", decl)
                most = max(most, min(8, size // int(count[1]) if count else size) if decl.split(" ")[0] != "FName" else 4)
        return most

    # ---- a Blueprint class's own variables ---------------------------------------------------------------------------

    def lay_out(self, package):
        """`(end, [(offset, name, kind, count, holds)])` of a class: its variables come after those of its parent."""
        if package in self.layouts_of:
            return self.layouts_of[package]
        a, cooked = self.a, self.w.cooked
        parent = cooked.parent(package)
        end = self.lay_out(parent)[0] if parent else a.layouts.size(self.native_class(cooked.native(package)))
        path, out = self.class_path(package), []
        for name, kind, count, marks, holds in self.of(package).variables.get(path, ()):
            try:
                prop = self.variable(path, name, kind, count, marks, holds)
            except Unanswered as e:
                self.things[f"{path}.{name}"] = self.unknown(f"{path}.{name} ({e})")
                continue
            align = self.alignment(kind, holds)
            offset = (end + align - 1) & -align
            end = offset + count * a.get(prop, "UProperty", "ElementSize")
            a.set(prop, "UProperty", "Offset_Internal", offset)
            out.append((offset, name, kind, count, holds))
        self.layouts_of[package] = end, out
        a.set(self.w.blueprint_class(package), "UClass", "PropertiesSize", end)
        return self.layouts_of[package]

    def link_variables(self, cls):
        """Makes a class's own variables one that code can walk through."""
        package = self.a.class_names[cls]
        own = [self.things[f"{self.class_path(package)}.{name}"] for _, name, *_ in self.lay_out(package)[1]]
        self.a.set(cls, "UStruct", "Children", own[0] if own else 0)
        for prop, following in zip(own, [*own[1:], 0]):
            self.a.set(prop, "UProperty", "Next", following)

    def more(self, package):
        """How many bytes of its own variables an object of the class has behind its C++ part."""
        return self.lay_out(package)[0] - self.a.layouts.size(self.native_class(self.w.cooked.native(package)))

    def fill(self, obj, package, props):
        """Gives a new object's Blueprint variables what its class sets. The parts the engine makes from the Blueprint's
        list of parts are not made here: reading one is an error."""
        a, cooked = self.a, self.w.cooked
        parts = {e["props"][k]["value"] for p in cooked.chain(package) for e in cooked.packages[p]["exports"] if e["class"] == "SCS_Node" for k in range(len(e["props"])) if e["props"][k]["name"] == "VariableName"}
        for p in cooked.chain(package):
            for offset, name, kind, count, holds in self.lay_out(p)[1]:
                size = a.get(self.things[f"{self.class_path(p)}.{name}"], "UProperty", "ElementSize")
                if name in parts:
                    a.unfill(obj + offset, size)
                for k in range(count):
                    if (name, k) in props:
                        try:
                            a.write(obj + offset + size * k, _bytes(a, self.decl(self.class_path(p), name, kind, holds), props[name, k]["value"], size)[:size].ljust(size, b"\0"))
                        except (Unanswered, KeyError, TypeError, ValueError, AttributeError, struct.error) as e:
                            a.unreadable.setdefault(f"{p}.{name}", str(e))
                            a.unfill(obj + offset + size * k, size)

    def decl(self, owner, name, kind, holds):
        """The C++ type a variable of a Blueprint's class or struct would be."""
        if kind == "BoolProperty":
            return "bool"
        if holds.startswith("/Game/"):
            self.named(holds)  # which makes its type known
        if kind == "ByteProperty" and holds:
            return f"TEnumAsByte<enum {holds.rsplit('.', 1)[1]}>"
        if kind == "StructProperty":
            return "F" + holds.rsplit(".", 1)[1]
        if kind == "ArrayProperty":
            _, inner, _, _, of = self.of(owner.split(".")[0]).variables[f"{owner}.{name}"][0]
            return f"TArray<{self.decl(owner, name, inner, of)},TSizedDefaultAllocator<32> >"
        return {**NUMBERS, **OWNERS, "TextProperty": ("FText", 0)}[kind][0]

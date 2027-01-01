"""Prepare cooked widget animations for offline calls to the original client.

The screen constructor and registered native functions are the existing reference tools. Export indices, not names,
join the two cooked readers. Unreadable fields remain unreadable and missing objects stop the question.
"""
import json
import os
import re
import struct
import subprocess
from pathlib import Path

import native_registry
import screen_questions
from ark_image import GoOn, Unanswered
from blueprints import Blueprints
from cooked import Cooked, package_file
from engine_calls import class_of, construct
from registry import Registry
from world import World

ROOT = Path(__file__).resolve().parents[1]


def _merge(value, indexed):
    """Replace references in the full dump with the same property's actual package indices."""
    if isinstance(indexed, dict) and "$ref" in indexed:
        if indexed["kind"] == "export":
            match = re.fullmatch(r"export:(\d+):.*", indexed["$ref"])
            if not match:
                raise Unanswered(f"bad export reference {indexed['$ref']}")
            return {"at": int(match[1]), "ref": indexed["objectName"]}
        return {"at": -1, "ref": indexed["$ref"]}
    if isinstance(value, list) and isinstance(indexed, list):
        if len(value) != len(indexed):
            raise Unanswered("cooked readers disagree on an array's length")
        return [_merge(v, i) for v, i in zip(value, indexed)]
    if isinstance(value, dict) and isinstance(indexed, dict):
        return {k: _merge(v, indexed.get(k)) for k, v in value.items()}
    return value


def _references(value):
    if isinstance(value, dict):
        if "at" in value and "ref" in value:
            if value["at"] > 0:
                yield value["at"]
        else:
            for v in value.values():
                yield from _references(v)
    elif isinstance(value, list):
        for v in value:
            yield from _references(v)


def package(file):
    """Read a cooked widget with both existing readers and retain each export's outer index."""
    file = Path(file).resolve()
    run = subprocess.run(["bun", str(ROOT / "client-answers/widget_package.ts"), str(file)],
                         cwd=ROOT, capture_output=True, text=True, check=True)
    parsed = json.loads(run.stdout)
    dump = subprocess.run(["openark", "asset", "dump", str(file), "--json"],
                          cwd=ROOT, capture_output=True, text=True, check=True)
    rows = [json.loads(line) for line in dump.stdout.splitlines() if line.startswith("{")]
    if len(rows) != 1 or not parsed["screen"]:
        raise Unanswered(f"no complete widget tree in {file}")
    exports = {e["index"]: e for e in rows[0]["exports"]}
    indices = {e["index"]: e for e in parsed["exports"]}
    classes = [e for e in exports.values() if e["class"] == "WidgetBlueprintGeneratedClass"]
    if len(classes) != 1:
        raise Unanswered(f"{file} has {len(classes)} widget classes")
    cls = classes[0]["index"]
    props = indices[cls].get("props")
    if props is None:
        raise Unanswered(f"cannot read widget class {cls}: {indices[cls].get('error')}")
    anims = props.get("Animations", [])
    if not isinstance(anims, list):
        raise Unanswered("widget class animations are not an array")
    roots = [_merge("", a) for a in anims]
    if any(not isinstance(r, dict) or r["at"] <= 0 for r in roots):
        raise Unanswered("widget class has an external animation")
    objects = dict(parsed["screen"]["objects"])
    pending = [r["at"] for r in roots]
    while pending:
        index = pending.pop()
        if str(index) in objects:
            continue
        if index not in exports or index not in indices or "props" not in indices[index]:
            raise Unanswered(f"unreadable widget export {index}")
        e, raw = exports[index], indices[index]["props"]
        values = {}
        for prop in e["props"]:
            key = prop["name"] + (f"[{prop['index']}]" if prop["index"] else "")
            if key not in raw:
                raise Unanswered(f"export {index}: missing indexed property {key}")
            values[key] = _merge(prop["value"], raw[key])
        objects[str(index)] = {"name": e["name"], "kind": e["class"], "values": values}
        pending.extend(_references(values))
    tree = _merge("", props.get("WidgetTree"))
    if not isinstance(tree, dict) or tree["at"] <= 0:
        raise Unanswered("widget class has no local widget tree")
    return {"screen": parsed["screen"], "objects": objects, "indices": indices, "exports": exports,
            "class": cls, "tree": tree["at"], "animations": [a["at"] for a in roots]}


def _extract_properties(reg, kinds):
    """Read the game's class registration before the screen changes the emulator hooks."""
    refs = native_registry.Structs(reg)
    rows = {}
    for kind in kinds:
        symbol = "Z_Construct_UClass_" + kind
        if symbol not in reg.a.by_name:
            raise Unanswered(f"no registration for {kind}")
        cls = reg.a.call(symbol)
        children = []
        for child in reg.fields(cls):
            name, typ = reg.name(child), reg.kind(child)
            if typ == "Function":
                children.append(("function", name))
                continue
            native = "U" + typ
            if not reg.a.layouts.known(native):
                raise Unanswered(f"unknown registered child {kind}.{name}: {typ}")
            data = {k: reg.a.get(child, native, k) for k in ("ObjectFlags",)}
            struct_id = None
            if typ.endswith("Property"):
                data.update({k: reg.a.get(child, native, k) for k in
                             ("PropertyFlags", "Offset_Internal", "ArrayDim", "ElementSize", "RepIndex")})
                if typ == "BoolProperty":
                    data.update({k: reg.a.get(child, native, k) for k in ("ByteOffset", "ByteMask", "FieldMask", "FieldSize")})
                if typ == "StructProperty":
                    struct_id = refs.index(reg.a.get(child, native, "Struct"))
            children.append(("field", name, native, reg.a.u64(child), data, struct_id))
        rows[kind] = children
    return rows, refs.entries, refs.uses


def _restore_properties(ark, functions, extracted, write_name):
    """Restore registered class children, leaving fields the reader cannot prove unreadable."""
    rows, structs, uses = extracted
    # Registered struct descriptions were already restored by Functions; use those exact objects.
    labels = {label: at for at, label in functions.labels.items()}
    layouts = []
    for name, table, fields, operation, parent, children in structs:
        at = ark.alloc(ark.layouts.size("UScriptStruct"), "UScriptStruct", zero=False)
        ark.write(at, struct.pack("<Q", table))
        for key, value in fields.items():
            ark.set(at, "UScriptStruct", key, value)
        cpp = 0
        if operation:
            op_table, op_fields = operation
            cpp = ark.alloc(ark.layouts.size("UScriptStruct::ICppStructOps"), zero=False)
            ark.write(cpp, struct.pack("<Q", op_table))
            for key, value in op_fields.items():
                ark.set(cpp, "UScriptStruct::ICppStructOps", key, value)
        ark.set(at, "UScriptStruct", "CppStructOps", cpp)
        layouts.append(at)
    for at, (_, _, _, _, parent, _) in zip(layouts, structs):
        ark.set(at, "UScriptStruct", "SuperStruct", 0 if parent is None else layouts[parent])
    for owner, (at, (_, _, _, _, _, (links, props))) in enumerate(zip(layouts, structs)):
        addresses = [0] + [ark.alloc(ark.layouts.size(typ), typ, zero=False) for _, typ, *_ in props]
        for child, (name, typ, table, data, chain) in zip(addresses[1:], props):
            ark.write(child, struct.pack("<Q", table))
            ark.set(child, typ, "Class", class_of(ark, typ))
            ark.set(child, typ, "Name", write_name(name))
            if "Outer" not in chain:
                ark.set(child, typ, "Outer", at)
            for key, value in data.items():
                ark.set(child, typ, key, value)
            for key, index in chain.items():
                ark.set(child, typ, key, addresses[index])
        for index, struct_id in uses.get(owner, {}).items():
            ark.set(addresses[index + 1], "UStructProperty", "Struct", layouts[struct_id])
        for key, index in links.items():
            ark.set(at, "UScriptStruct", key, addresses[index])
    for kind, rows in rows.items():
        cls, children = class_of(ark, kind), []
        for row in rows:
            if row[0] == "function":
                at = labels.get(f"function {kind}::{row[1]}")
                if at is None:
                    raise Unanswered(f"missing registered function {kind}::{row[1]}")
            else:
                _, name, native, table, data, sid = row
                at = ark.alloc(ark.layouts.size(native), native, zero=False)
                ark.write(at, struct.pack("<Q", table))
                ark.set(at, native, "Class", class_of(ark, native))
                ark.set(at, native, "Outer", cls)
                ark.set(at, native, "Name", write_name(name))
                for key, value in data.items():
                    ark.set(at, native, key, value)
                if sid is not None:
                    ark.set(at, native, "Struct", layouts[sid])
            children.append(at)
        ark.set(cls, "UClass", "Children", children[0] if children else 0)
        for current, following in zip(children, [*children[1:], 0]):
            ark.set(current, "UField", "Next", following)


def prepare(package_name, file, files_root):
    """Return a real client owner, its cooked tree and animations, and their stock emulator."""
    reader = os.environ.get("BPVM")
    if not reader or not Path(reader).is_file():
        raise Unanswered("set BPVM to the current offline Blueprint reader executable")
    if Path(file).resolve() != package_file(package_name).resolve():
        raise Unanswered("widget file does not match its package under ARK_CONTENT")
    files = Path(files_root) / "files"
    for relative in ("Engine/Content/EngineFonts/Roboto51SlateFont.uasset",
                     "Engine/Content/Localization/ICU/icudt53l/brkitr/line.brk"):
        if not (files / relative).is_file():
            raise Unanswered(f"missing client screen input {files / relative}")
    data = package(file)
    registry = Registry()
    kinds = set()
    for entry in data["screen"]["objects"].values():
        kind = "U" + entry["kind"]
        symbol = "Z_Construct_UClass_" + kind
        if symbol not in registry.a.by_name:
            raise Unanswered(f"no native registration for screen class {kind}")
        cls = registry.a.call(symbol)
        while cls:
            kinds.add("U" + registry.name(cls))
            cls = registry.a.get(cls, "UClass", "SuperStruct")
    properties = _extract_properties(registry, sorted(kinds))
    screen_questions.FILES = Path(files_root)
    placed = screen_questions.load_placed()
    ark = screen_questions.prepare(placed, {package_name: data["screen"]})
    ark.rubbish = b""
    context = World.__new__(World)
    context.ark, context.cooked, context.linked, context.tagged = ark, Cooked(), set(), set()
    ark.blueprint_class = context.blueprint_class
    context.blueprints = Blueprints(context)
    context._cdo_building = set()
    ark.make_new, ark.is_actor = context.new, context.is_actor
    ark.answer("UClass::GetDefaultObject", context._default_object)
    functions = native_registry.Functions(ark)
    context.cooked.read([package_name])
    native = context.blueprints.native_class(context.cooked.native(package_name))
    owner = context.thing(native, package_name)

    class Screen(placed.Screen):
        def make(self, at):
            kind = self.objects[str(at)]["kind"]
            if kind.endswith("_C"):
                raise Unanswered(f"nested Blueprint widget {kind} needs its own class and tree")
            return super().make(at)

        def put(self, obj, kind, name, value, of_script=False):
            if not placed.field_of(self.ark, kind, name):
                raise Unanswered(f"unknown widget field {kind}.{name}")
            return super().put(obj, kind, name, value, of_script)

        def object(self, ref):
            if ref["at"] < 0:
                if ref["ref"].startswith("/Script/"):
                    return self.ark.blueprint_class(ref["ref"])
                raise Unanswered(f"external widget reference {ref['ref']}")
            if str(ref["at"]) not in self.objects:
                raise Unanswered(f"widget export {ref['at']} is absent")
            return self.make(ref["at"])

        def write(self, at, size, decl, value, what):
            if decl == "FGuid" and isinstance(value, str):
                if not re.fullmatch(r"[0-9a-fA-F]{32}", value):
                    raise Unanswered(f"bad GUID for {what}")
                return self.ark.write(at, bytes.fromhex(value))
            bare = re.sub(r"^(const|struct|class|enum) ", "", decl)
            if isinstance(value, str) and bare not in ("FName", "FString", "FText") and not bare.startswith("TEnumAsByte<"):
                raise Unanswered(f"unsupported string value for {what}: {decl}")
            if isinstance(value, list):
                array = re.match(r"TArray<(.*),TSizedDefaultAllocator<32> ?>$", bare)
                if array:
                    inner = array[1].strip()
                    if inner in ("FString", "FText", "FName"):
                        raise Unanswered(f"unsupported name or text array {what}")
                    if not inner.endswith("*") and inner not in ("float", "int", "bool"):
                        if not self.ark.layouts.known(inner):
                            raise Unanswered(f"unknown array element {inner} for {what}")
                        fields = set(self.ark.layouts.of(inner)[1])
                        for item in value:
                            if not isinstance(item, dict) or not fields.issubset(item):
                                raise Unanswered(f"incomplete {inner} element in {what}")
            if value is None and "*" not in bare:
                raise Unanswered(f"unexpected null value for {what}")
            return super().write(at, size, decl, value, what)

    stage = Screen(ark, data["objects"], {})
    root = stage.make(data["screen"]["root"])
    animations = {i: stage.make(i) for i in data["animations"]}
    tree = construct(ark, "UWidgetTree")
    source = data["exports"][data["tree"]]
    raw = data["indices"][data["tree"]]["props"]
    for prop in source["props"]:
        stage.put(tree, "UWidgetTree", prop["name"], _merge(prop["value"], raw.get(prop["name"])))
    ark.set(tree, "UWidgetTree", "Outer", owner)
    ark.set(owner, native, "WidgetTree", tree)
    for index, at in stage.made.items():
        e = data["exports"][index]
        stage.write(at + ark.layouts.field("UObject", "Name")[0], 8, "FName", e["name"], "object name")
        outer = data["indices"][index]["outer"]
        if outer == data["tree"]:
            parent = tree
        elif outer == data["class"]:
            parent = context.blueprint_class(package_name)
        elif outer in stage.made:
            parent = stage.made[outer]
        else:
            raise Unanswered(f"export {index} has unavailable outer {outer}")
        ark.set(at, "UObject", "Outer", parent)
        ark.call("HashObject", at)
    if stage.unknown:
        raise Unanswered("unknown widget properties: " + ", ".join(stage.unknown))

    def name_bytes(name):
        at = ark.alloc(8)
        stage.write(at, 8, "FName", name, "registered name")
        return ark.read(at, 8)
    _restore_properties(ark, functions, properties, name_bytes)
    original = ark.original("StaticFindObject")
    ark.answer("StaticFindObject", lambda a: GoOn(original))
    labels = {label: at for at, label in functions.labels.items()}
    def find(a):
        index, number = a.arg(1) & 0xffffffff, a.arg(1) >> 32
        name = screen_questions.name_text(a, index) + (f"_{number - 1}" if number else "")
        kind = a.class_names[a.arg(0)]
        if kind.startswith("/"):
            return context.blueprints.find(a.arg(0), name)
        return next((labels[f"function {base}::{name}"] for base in context.blueprints.native_chain(kind)
                     if f"function {base}::{name}" in labels), 0)
    ark.answer("UClass::FindFunctionByName", find)
    import engine_calls
    ark.answer("UObject::ProcessEvent", engine_calls._event)
    return ark, owner, tree, root, animations, stage

#!/usr/bin/env python3
"""Writes `blood-ark-client/wire_tables.blood` and `ark-client-list/wire.tsv`: every call and value of ARK's own classes that crosses the wire, with what it is
made of, as ARK's own registration code sets them up (`registry.py`). A minute, and no game starts.

    client-answers/wire_tables.py [script types from script-calls --types]
"""
import re
import sys
from pathlib import Path

HERE = Path(__file__).parent
script_types = Path(sys.argv[1]) if len(sys.argv) == 2 else None
sys.argv = ["ask"]
sys.path[:0] = [str(HERE.parent / "stock-answers"), str(HERE)]
sys.path.insert(0, str(HERE))
import ask  # noqa: E402,F401 - chooses the client's program
from registry import Registry  # noqa: E402
from wire_questions import NATIVE, NOT_SENT, parameters  # noqa: E402

PLAIN = {"BoolProperty": "b", "IntProperty": "i32", "UInt32Property": "u32", "Int8Property": "i8", "Int16Property": "i16", "UInt16Property": "u16", "Int64Property": "i64", "UInt64Property": "u64",
         "FloatProperty": "f", "DoubleProperty": "d", "StrProperty": "s", "NameProperty": "N", "TextProperty": "t", "ObjectProperty": "o", "ClassProperty": "c", "WeakObjectProperty": "o"}
COMPARED = 2  # STRUCT_IdenticalNative
TOLD, FROM_SERVER = 1 << 32, 0x200000  # CPF_RepNotify, FUNC_NetServer

r = Registry()
a, structs = r.a, {}


def flags(p):
    return a.u64(p + a.layouts.field("UProperty", "PropertyFlags")[0])


def kind(p):
    k = r.kind(p)
    if k in PLAIN:
        return PLAIN[k]
    if k == "ByteProperty":
        enum = a.get(p, "UByteProperty", "Enum")
        return f"e{a.i32(enum + a.layouts.field('UEnum', 'Names')[0] + 8)}" if enum else "e0"
    if k == "ArrayProperty":
        return f"[{kind(a.get(p, 'UArrayProperty', 'Inner'))}]"
    if k == "StructProperty":
        s = a.get(p, "UStructProperty", "Struct")
        name = register_struct(s)
        return "{" + name + "}"
    raise SystemExit(f"{r.name(p)} is a {k}")


def register_struct(s):
    name = r.name(s)
    if name not in structs:
        structs[name] = ""
        own = a.get(s, "UScriptStruct", "StructFlags") & NATIVE
        structs[name] = ("+" if own else "-") + ("!" if a.get(s, "UScriptStruct", "StructFlags") & COMPARED else "") + " ".join(field(f) for f in r.fields(s, above=True) if own or not flags(f) & NOT_SENT)
    return name


def field(p):
    many = a.get(p, "UProperty", "ArrayDim")
    return f"{r.name(p)}:{kind(p)}{f'*{many}' if many > 1 else ''}@{a.get(p, 'UProperty', 'Offset_Internal')}{'!' if flags(p) & TOLD else ''}"


classes = {}
for name, cls in r.all_classes().items():
    # In the order ARK's own link goes through them, which decides between two values in one place.
    sent = set(r.list(cls, "UClass", "NetFields"))
    lines = []
    for f in r.fields(cls):
        if f not in sent:
            continue
        if r.kind(f) == "Function":
            to = ">" if a.get(f, "UFunction", "FunctionFlags") & FROM_SERVER else "<"
            lines.append(" ".join([to + r.name(f)] + [field(p) for p in parameters(r, f)]))
        else:
            lines.append("=" + field(f))
    classes[name] = r.a.get(cls, "UStruct", "SuperStruct"), lines
of = {cls: name for name, cls in r.classes.items()}
above = {name: of.get(up, "") for name, (up, _) in classes.items()}


def nearest(name):
    """The class above that has anything of its own to send."""
    while name and not classes[name][1]:
        name = above[name]
    return name


known = [r.text(k) for k in range(0x19B)]
out = ["""/// Every call and value of ARK's own classes that crosses the wire, and what each is made of.
/// Written by `client-answers/wire_tables.py` from ARK's own registration code: change that, not this.
///
/// A class is its lines: the class above, then `>` a call to the server, `<` a call from it, `=` a value the server keeps in step.
/// Every word is `name:kind@place`: `b` a bit, `e5` one of a choice of which ARK knows five names (`e0` any byte), `i32` and the
/// like whole numbers, `f` and `d` fractions, `s` a text, `N` a name, `t` a translated text, `o` an object, `c` a class, `[..]` a
/// list, `{..}` a struct, `*3` three of them, `!` one whose change is told. `+` before a struct's words: it writes itself; `!` it also compares
/// itself, and is never the same as nothing.
namespace blood_ark_client

/// @derived ShooterGame.pdb Z_Construct_UClass_..., UClass::Link
pub fn wire_class_lines(name: str) -> str {
    match name {"""]
for name in sorted(classes):
    if classes[name][1]:
        out.append(f'        "{name}" => "{nearest(above[name])}\\n' + "\\n".join(classes[name][1]) + '"')
out.append('''        _ => ""
    }
}

/// @derived ShooterGame.pdb Z_Construct_UScriptStruct_...
pub fn wire_struct_words(name: str) -> str {
    match name {''')
for name in sorted(structs):
    out.append(f'        "{name}" => "{structs[name]}"')
out.append('''        _ => ""
    }
}

/// The names both sides know by number.
/// @derived ShooterGame.pdb FName::StaticInit, UPackageMap::SerializeName
pub const WIRE_NAMES: str = "''' + " ".join(n or "-" for n in known) + '"')
# A class no object is of by itself is told under its own name too.
out.append('''
/// Which of those classes a class of ARK's that sends nothing of its own is like.
/// @derived ShooterGame.pdb Z_Construct_UClass_...
pub fn wire_class_like(name: str) -> str {
    match name {''')
def is_part(name):
    while name and name != "UActorComponent":
        name = above[name]
    return bool(name)


like = {}
for name in sorted(classes):
    if not classes[name][1] and nearest(name) and (name[0] == "A" or is_part(name)):
        like.setdefault(nearest(name), []).append(name)
for n in sorted(like):
    out.append("        " + " | ".join(f'"{x}"' for x in like[n]) + f' => "{n}"')
out.append('''        _ => ""
    }
}
''')
(HERE.parent / "blood-ark-client" / "wire_tables.blood").write_text("\n".join(out).rstrip("\n") + "\n")
# The same for the list of everything the client does (`blood run ark-client-list -- wire` takes it over).
kinds = {">": "call it sends", "<": "call it answers", "=": "value it takes in"}
listed = [f"{kinds[line[0]]}\t{name}::{re.split('[ :]', line[1:])[0]}" for name in sorted(classes) for line in classes[name][1]]
(HERE.parent / "ark-client-list" / "wire.tsv").write_text("\n".join(listed) + "\n")
print(len([1 for c in classes.values() if c[1]]), "classes,", sum(len(c[1]) for c in classes.values()), "calls and values,", len(structs), "structs")

# Extra native types can be referenced only by a cooked RPC and never by a native net field.
# Resolve their registration routines by type and reject ambiguous names. A cooked enum or
# user-defined structure without a native registration is loaded directly by the interpreter.
if script_types:
    native = set(structs)
    enums = {}
    for line in sorted(set(script_types.read_text().splitlines())):
        category, name = line.split("\t")
        prefix = "Z_Construct_UEnum_" if category == "ByteProperty" else "Z_Construct_UScriptStruct_"
        suffix = "_" + (name if category == "ByteProperty" else "F" + name)
        found = [f for f in a.by_name if f.startswith(prefix) and f.endswith(suffix)]
        if len(found) != 1:
            continue
        obj = a.call(found[0])
        if r.name(obj) != name:
            raise ValueError(f"registration for {name} returned {r.name(obj)}")
        if category == "ByteProperty":
            enums[name] = a.i32(obj + a.layouts.field("UEnum", "Names")[0] + 8)
        elif category == "StructProperty":
            register_struct(obj)
    extra = ["/// Generated by client-answers/wire_tables.py from cooked RPC parameter types and native registration.",
             "namespace blood_ark_client", "", "fn script_enum_size(name: str) -> Option<u32> {", "    match name {"]
    extra.extend(f'        "{name}" => .Some({n}u32)' for name, n in sorted(enums.items()))
    extra.extend(['        _ => .None', '    }', '}', '', 'fn script_struct_words(name: str) -> str {', '    match name {'])
    extra.extend(f'        "{name}" => "{structs[name]}"' for name in sorted(structs.keys() - native))
    extra.extend(['        _ => ""', '    }', '}', ''])
    (HERE.parent / "blood-ark-client" / "wire_script_types.blood").write_text("\n".join(extra))

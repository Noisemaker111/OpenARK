"""What each of the engine's structs starts from, where that is not nothing: its own C++ constructor is run in the emulator.
Writes `blood-ark-bpvm/struct_starts.blood`.

    python stock-answers/struct_starts.py
"""
import json
import pathlib
import re
import struct
import sys

from ark_image import BASE, Ark, Unanswered
from cooked import element_type
from engine_calls import install

OUT = pathlib.Path(__file__).resolve().parent.parent / "blood-ark-bpvm" / "struct_starts.blood"
# Those our values keep in a form of their own.
OWN_FORM = {"FVector": "Vector", "FRotator": "Rotator", "FQuat": "Quat", "FTransform": "Transform"}


def number(v):
    return repr(v) if "e" not in repr(v) and "inf" not in repr(v) and "nan" not in repr(v) else None


class Starts:
    def __init__(self, a):
        self.a, self.starts = a, {}

    def value(self, decl, at, size, bit, nbits):
        """A field's value as Blood text; nothing where it is zero, or no plain value."""
        a = self.a
        raw = a.read(at, size)
        if nbits:
            return ".Bool(true)" if nbits == 1 and int.from_bytes(raw, "little") >> bit & 1 else None
        if not any(raw) or re.search(r"\[\d+\]$", decl):
            return None
        if decl.startswith("float "):
            text = number(struct.unpack("<f", raw)[0])
            return f".Float({text}f32)" if text else None
        if decl.startswith("double "):
            text = number(struct.unpack("<d", raw)[0])
            return f".Double({text})" if text else None
        if decl.startswith("bool "):
            return ".Bool(true)"
        if decl.startswith(("TEnumAsByte<", "unsigned char ", "enum ")) and size == 1:
            return f".Byte({raw[0]}u8)"
        if decl.startswith(("int ", "unsigned int ")):
            return f".Int({struct.unpack('<i', raw)[0]}i32)"
        kind = decl.split(" ")[0]
        if kind.startswith(("TSubclassOf<", "UClass*")):
            name = a.class_names.get(struct.unpack("<Q", raw[:8])[0])
            return f'.Class(.Some({json.dumps(name[1:])}))' if name else None
        if kind == "FString":
            data, n = struct.unpack("<Qi", raw[:12])
            return f'.Str({json.dumps(a.wide(data), ensure_ascii=False)})' if n > 1 else None
        if kind == "FName":
            name = a.name_of_index.get(struct.unpack("<i", raw[:4])[0])
            return f'.Name({json.dumps(name)})' if name and name != "None" else None
        if of := element_type(decl):
            data, n = struct.unpack("<Qi", raw[:12])
            each = a.layouts.size(of) if a.layouts.known(of) else {"bool": 1, "int": 4, "float": 4, "double": 8, "FName": 8, "FString": 16}.get(of) or (1 if of.startswith("TEnumAsByte<") else 0)
            if not 0 < n <= 64 or not each:
                return None
            nothing = {"bool": ".Bool(false)", "int": ".Int(0i32)", "float": ".Float(0.0f32)", "double": ".Double(0.0)"}.get(of, ".None")
            return ".Array([" + ", ".join(self.value(f"{of} x", data + each * k, each, 0, 0) or nothing for k in range(n)) + "])"
        if "*" in decl or not kind.startswith("F") or kind in ("FName", "FString") or not a.layouts.known(kind):
            return None
        if kind in OWN_FORM:
            if kind == "FTransform":
                return ".Transform(Transform.identity())" if raw[:48] == struct.pack("<12f", 0, 0, 0, 1, 0, 0, 0, 0, 1, 1, 1, 0) else None
            names = {"FVector": "Vec3", "FRotator": "Rotator", "FQuat": "Quat"}[kind]
            return f".{OWN_FORM[kind]}({names}.new({', '.join(f'{x!r}f32' for x in struct.unpack(f'<{size // 4}f', raw))}))"
        own = self.fields(kind, at)
        inside = ", ".join(f'StructFieldEntry {{ name: "{n}", val: {v} }}' for n, v in own)
        return f'.Struct {{ type_name: "{kind[1:]}", fields: [{inside}] }}' if own else None

    def fields(self, kind, at):
        out = []
        while kind:
            _, fields, bases = self.a.layouts.of(kind)
            for name, (offset, size, bit, nbits, decl) in fields.items():
                # A field of the same name in a class above is another one, which no script can name.
                if name.lower() not in {n.lower() for n, _ in out} and (text := self.value(decl, at + offset, size, bit, nbits)):
                    out.append((name, text))
            base = next(((w, b) for w, b in bases if w == 0), None)
            kind = base[1] if base else None
        return out


def main():
    a = Ark()
    install(a)
    s = Starts(a)
    left = {}
    made = {}
    for mangled in sorted(a.by_mangled):
        m = re.fullmatch(r"\?Construct@\?\$TCppStructOps@U(F\w+)@@@UScriptStruct@@UEAAXPEAX@Z", mangled)
        if not m or m[1] in OWN_FORM or not a.layouts.known(m[1]):
            continue
        kind, mark = m[1], a.mark()
        try:
            at = a.alloc(a.layouts.size(kind), kind)
            a.call(BASE + a.by_mangled[mangled], 0, at)
            if own := s.fields(kind, at):
                made[kind[1:]] = own
        except Exception as e:  # noqa: BLE001 - said below
            left[kind] = str(e)[:120]
        a.release(mark)
    # These two our values hold in a form of their own: nothing turned is a turn all the same.
    made["Transform"] = [("Rotation", ".Quat(Quat.identity())"), ("Scale3D", ".Vector(Vec3.one())")]
    arms = []
    for kind, own in sorted(made.items()):
        inside = "\n".join(f'            "{name.lower()}" => .Some({text})' for name, text in own)
        arms.append(f'        "{kind.lower()}" => match field {{\n{inside}\n            _ => .None\n        }}')
    body = "\n".join(arms)
    OUT.write_text(f'''/// Made by `stock-answers/struct_starts.py`, which runs each struct's own C++ constructor: the fields that start as
/// something. Every other field starts as zero, nothing or empty.
namespace blood_ark_bpvm

/// @derived ShooterGameServer.exe UScriptStruct::TCppStructOps<...>::Construct
fn struct_start(kind: str, field: str) -> Option<Value> {{
    match kind {{
{body}
        _ => .None
    }}
}}
''')
    print(len(made), "structs start as something;", sum(map(len, made.values())), "fields;", len(left), "could not be made")
    for kind, why in list(left.items())[:12]:
        print(" ", kind, why, file=sys.stderr)


if __name__ == "__main__":
    main()

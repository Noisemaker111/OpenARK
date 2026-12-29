"""Generate the Blood server's property table from registration and constructor results."""
import argparse
from collections import defaultdict
import csv
import json
import math
import struct
from urllib.parse import unquote
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]


def literal(kind, text):
    if kind == "BoolProperty" and text in ("T", "F"):
        return ".Flag { v: " + ("true" if text == "T" else "false") + " }"
    if kind == "FloatProperty" and re.fullmatch("f[0-9a-f]{8}", text):
        return ".Number { v: std.f32.from_bits(0x" + text[1:] + "u32) }"
    if kind == "IntProperty" and re.fullmatch("-?[0-9]+", text) and -(1 << 31) <= int(text) < 1 << 31:
        return ".Whole { v: " + text + "i32 }"
    if kind in ("ByteProperty", "UInt32Property") and text.isdigit() and int(text) < 1 << (8 if kind == "ByteProperty" else 32):
        return ".Whole { v: " + text + "u32.to_i32() }"
    raise ValueError(f"unrecognized {kind} default: {text}")


class Unrepresentable(ValueError):
    """A constructor value that the server's Setting type cannot preserve."""


class Constructor:
    """Turn Teller's typed fields into the existing native class loader's syntax."""

    def __init__(self, text):
        self.text = text
        self.at = 0

    def take(self, token):
        if self.text.startswith(token, self.at):
            self.at += len(token)
            return True
        return False

    def until(self, token):
        pos = self.text.index(token, self.at)
        value = self.text[self.at:pos]
        self.at = pos + 1
        return value

    def sequence(self, end, record=False):
        items = []
        if self.take(end):
            return items
        while True:
            if record:
                key = self.until("=")
                if not re.fullmatch(r"\w+", key):
                    raise ValueError("invalid field " + key)
                for i, item in enumerate(self.elements()):
                    items.append((key if i == 0 else f"{key}[{i}]") + "=" + item)
            else:
                items.append(self.value())
            if self.take(end):
                return items
            if not self.take(","):
                raise ValueError("invalid constructor sequence")

    def elements(self):
        return self.sequence("}") if self.take("{") else [self.value()]

    def value(self):
        if self.take("("):
            self.until(" ")
            return "{" + ",".join(self.sequence(")", record=True)) + "}"
        if self.take("["):
            return "[" + ",".join(self.sequence("]")) + "]"
        if self.take("T"):
            return "true"
        if self.take("F"):
            return "false"
        if self.text[self.at] in "ns@":
            kind = self.text[self.at]
            self.at += 1
            value = unquote(self.until(";"), errors="strict")
            if kind == "@" and value:
                if not re.fullmatch(r"class [AU]\w+", value):
                    raise Unrepresentable("unresolved object reference")
                value = value[len("class A"):]
            if '"' in value or "\n" in value or "\r" in value:
                raise Unrepresentable("quoted class text")
            return '"' + value + '"'
        if self.text[self.at] in "fd":
            size = 4 if self.take("f") else 8
            if size == 8:
                self.at += 1
            self.at += 2 * size
            raw = bytes.fromhex(self.text[self.at - 2 * size:self.at])
            number, = struct.unpack(">f" if size == 4 else ">d", raw)
            if not math.isfinite(number) or size == 8 and struct.unpack(">f", struct.pack(">f", number))[0] != number:
                raise Unrepresentable("not a finite single-precision value")
            return repr(number)
        m = re.match(r"-?\d+", self.text[self.at:])
        if m and -(1 << 31) <= int(m[0]) < 1 << 31:
            self.at += len(m[0])
            return m[0]
        raise Unrepresentable("unsupported member")

    def read(self):
        values = self.elements()
        if not values or self.at != len(self.text):
            raise ValueError("incomplete constructor input")
        return values


def defaults(kind, text):
    if kind in ("BoolProperty", "FloatProperty", "IntProperty", "ByteProperty", "UInt32Property"):
        values = text[1:-1].split(",") if text.startswith("{") and text.endswith("}") else [text]
        return [literal(kind, value) for value in values]
    if kind not in ("NameProperty", "StrProperty", "ClassProperty", "ObjectProperty", "StructProperty", "ArrayProperty"):
        raise Unrepresentable("unsupported property kind")
    values = Constructor(text).read()
    return ['declared_value(' + json.dumps(s, ensure_ascii=False).replace("$", "$$") + ')' for s in values]


def generate(path):
    # A private table made with filtered verdicts could lose properties as they are proven.
    listed = {key for line in (ROOT / "ark-server-list/stock.tsv").read_text().splitlines()
              for category, key, why in [line.split("\t")] if category == "setting" and not why}
    if path:
        with path.open() as f:
            entries = list(csv.DictReader(f, delimiter="\t"))
    else:
        from class_query_sheet import packages
        from setting_properties import image, registered, table
        columns = ("setting", "packages", "registered", "symbol", "type", "default", "ini", "section", "scope", "open")
        properties = image.cached("server-setting-properties", registered)
        entries = [dict(zip(columns, row, strict=True)) for row in table(packages(), properties)]
    if {r["setting"] for r in entries if int(r["packages"])} != listed:
        raise ValueError("generate the private table from the entire setting list")
    owners = defaultdict(dict)
    defaults_by_value = {}
    indexed = set()
    count = 0
    for row in entries:
        if row["open"]:
            continue
        owner, _, key = row["registered"].partition("::")
        if not row["symbol"] or row["setting"].lower() != row["registered"].lower():
            raise ValueError("property name not verified: " + row["setting"])
        default = row["default"]
        array = default.startswith("{") and default.endswith("}")
        try:
            values = defaults(row["type"], default)
        except Unrepresentable as e:
            print(row["setting"], e)
            continue
        for i, value in enumerate(values):
            name = key.lower() + (f"[{i}]" if array else "")
            fields = owners[owner[1:].lower()]
            if array and row["ini"]:
                indexed.add((owner[1:].lower(), key.lower()))
            if name in fields:
                raise ValueError("duplicate property " + name)
            # Native rows store element zero under the bare C++ name. INI
            # rows always carry the index, including zero.
            symbol = row["symbol"]
            if symbol.lower() != key.lower() or not re.fullmatch(r"[a-zA-Z_]\w*", symbol):
                raise ValueError("no native key for " + key)
            spelling = symbol + (f"[{i}]" if i else "")
            facts = row["ini"], row["section"], row["type"], value
            fields[name] = spelling, defaults_by_value.setdefault(facts, len(defaults_by_value))
        count += 1
    print(count, "properties,", sum(map(len, owners.values())), "elements,", len(owners), "owners")
    out = ['''/// Generated by stock-answers/server_properties.py. Names are case insensitive like FName.
/// Each entry holds the config file category and section (empty for cooked inputs) and
/// the exact constructor value on the declaring class. A fixed array has one entry per index.
namespace blood_ark_server

/// @derived ShooterGameServer.exe native property registration and PDB member names
fn declared_slot(owner: str, name: str) -> Option<(str, u64)> {
    match owner {''']
    for owner, fields in sorted(owners.items()):
        out.append(f'        "{owner}" => match name {{')
        for name, (spelling, index) in sorted(fields.items()):
            alias = f'"{name[:-3]}" | ' if name.endswith("[0]") and (owner, name[:-3]) not in indexed else ""
            out.append(f'            {alias}"{name}" => .Some(("{spelling}", {index}u64))')
        out.append("            _ => .None\n        }")
    out.append('''        _ => .None
    }
}

/// @derived ShooterGameServer.exe UObject::LoadConfig and class constructors
fn declared_property(owner: str, name: str) -> Option<(str, str, str, Setting)> {
    let (_, index) = declared_slot(owner, name) ?? return .None
    declared_default(index)
}

/// Defaults are decoded on demand, only when a class has no complete override.
fn declared_default(index: u64) -> Option<(str, str, str, Setting)> {
    match index {''')
    for (ini, section, kind, value), index in defaults_by_value.items():
        out.append(f'        {index}u64 => .Some(("{ini}", "{section}", "{kind}", {value}))')
    return "\n".join(out) + "\n        _ => .None\n    }\n}\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("properties", nargs="?", type=Path, help="reuse the complete private property table")
    args = parser.parse_args()
    (ROOT / "blood-ark-server/declared_scalars.blood").write_text(generate(args.properties))

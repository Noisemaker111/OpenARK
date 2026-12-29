"""Bind the native server reader's full effects to reflected scalar class inputs."""
from collections import Counter
import io
import re

from native_blood import ROOT, Unread
from server_queries import member_path
from setting_readers import touched
from setting_sites import direct


def inputs(fn, settings):
    """A reflected receiver member, never a same-named argument or another bit in its byte."""
    layouts = fn.made.reader.a.layouts
    names = {k.partition("::")[2] for k in touched(fn, layouts, settings)}
    for leaf in fn.touched.get("this", ()):
        if len(leaf.paths) != 1 or leaf.kind not in ("bool", "i32", "u8", "u16", "u32", "f32"):
            continue
        name = leaf.paths[0].removeprefix(".")
        if name not in names or not member_path(layouts, fn.m.kind, leaf, name):
            continue
        yield name, leaf.kind


def extend(made, groups):
    """Keep RPC dispatch separate. Only the server's class API can select additional bodies."""
    settings = {key for line in (ROOT / "ark-server-list/stock.tsv").read_text().splitlines()
                for kind, key, why in [line.split("\t")] if kind == "setting" and not why}
    existing = {f.m.name for f in made.functions}
    extra = []
    methods = {}
    stops = Counter()
    reader = made.reader
    names = [name for name, _ in direct(reader.p, settings, io.StringIO())
             if name not in existing and "#" not in name]
    # The same cache used by the client is keyed by executable and reader.
    # A successful translation is always regenerated in this package.
    cache = Unread()
    cache.find(made, names)
    for i, name in enumerate(names):
        if not i % 150:
            reader.bodies.clear()
        if cache.known.get(name):
            stops[cache.known[name]] += 1
            continue
        fn = made.add(name)
        if not fn:
            stops[made.why[name]] += 1
            continue
        fields = sorted(set(inputs(fn, settings)))
        if not fields:
            continue
        extra.append(made.functions[-1])
        methods[name] = (fn.m.kind, fields, len(fn.m.sig.params))
    if not methods:
        raise ValueError("no class methods")
    print(len(methods), "class methods on", len({kind for kind, _, _ in methods.values()}),
          "owners,", len({(kind, k) for kind, fields, _ in methods.values() for k, _ in fields}), "inputs")
    print("First stops:", stops.most_common(8))
    groups["setting_methods"] = extra
    out = ['''namespace blood_ark_server_functions

/// A reflected class may have no sparse constructor row, yet still have
/// declared scalar properties and a parent in the program's class hierarchy.
/// @derived ShooterGameServer.pdb UObject and AActor class hierarchy
pub fn setting_parent(name: str) -> Option<str> {
    let actor = ark_parent("A$name")
    let object = ark_parent("U$name")
    if actor.is_empty() == object.is_empty() { return .None }
    let base = if actor.is_empty() { object } else { actor }
    .Some(base[1u64..base.len()].clone())
}

/// The owner, arity and typed settings read by a native method.
/// @derived ShooterGameServer.pdb receiver layouts and ShooterGameServer.exe loads
pub fn setting_inputs(function: str) -> Option<(str, u64, Vec<(str, str)>)> {
    match function {''']
    for name, (owner, fields, arity) in sorted(methods.items()):
        if not re.fullmatch(r"[AU]\w+", owner) or not re.fullmatch(r"[\w:]+", name):
            raise ValueError(name)
        values = ", ".join(f'("{field}", "{kind}")' for field, kind in fields)
        out.append(f'        "{name}" => .Some(("{owner[1:]}", {arity}u64, [{values}]))')
    out.append("        _ => .None\n    }\n}\n")
    return "\n".join(out) + "\n" + enum_table(reader.a.layouts, methods)


def enum_table(layouts, methods):
    """Cooked enum names have a meaning only in the declaring member's enum."""
    out = ['''/// @derived ShooterGameServer.pdb enum types of the receiver fields
pub fn setting_enum(owner: str, field: str, label: str) -> Option<str> {
    match (owner, field) {''']
    for owner, field, kind in sorted({(owner, field, kind) for owner, fields, _ in methods.values()
                                      for field, kind in fields if kind.startswith("u")}):
        decl = layouts.field(owner, field)[-1]
        tag = re.search(r"\benum ([\w:]+)", decl)
        if not tag:
            continue
        choices = layouts.enum(tag[1]) or layouts.enum(tag[1] + "::Type")
        if not choices:
            continue
        out.append(f'        ("{owner[1:]}", "{field}") => match label {{')
        for label, value in sorted(choices.items()):
            if not re.fullmatch(r"\w+", label) or not 0 <= value < 1 << int(kind[1:]):
                raise ValueError((owner, field, label, value))
            out.append(f'            "{label}" => .Some("{value}")')
        out.append("            _ => .None\n        }")
    out.append("        _ => .None\n    }\n}\n")
    return "\n".join(out)

"""Bind the native server reader's full effects to reflected class inputs."""
from collections import Counter, defaultdict
try:
    import fcntl
except ImportError:
    fcntl = None
from functools import lru_cache
import gc
import io
import re

from native_blood import ROOT, Function, NotPlain, Unread, compact_calls, image, parallel_meanings, register_nodes
from setting_properties import checked_field, registered
from server_queries import member_path
from setting_readers import touched
from setting_sites import discover


def inputs(fn, settings):
    """The scalar-only interface used by the original scalar recorder."""
    for field, kind in method_inputs(fn, settings):
        if kind in ("bool", "i32", "u8", "u16", "u32", "f32"):
            yield field, kind


def method_inputs(fn, settings):
    """A reflected receiver member, never a same-named argument or another bit in its byte."""
    layouts = fn.made.reader.a.layouts
    names = {k.partition("::")[2] for k in touched(fn, layouts, settings)}
    leaves = fn.touched.get("this", ())
    for leaf in leaves:
        if len(leaf.paths) != 1 or ("this", leaf) not in fn.m.reads:
            continue
        path = leaf.paths[0].removeprefix(".")
        name = path.removesuffix("#num").removesuffix(".Class")
        if name not in names or not re.fullmatch(r"\w+", name):
            continue
        offset, size, _, _, decl = layouts.field(fn.m.kind, name)
        if path == name + "#num":
            # A count cannot supply storage, capacity or an element. Leave the
            # whole field to the runtime if the method needs any of those too.
            if (leaf.kind == "i32" and leaf.width == 32 and decl.startswith("TArray<")
                    and size == 16 and leaf.at == (offset + 8) * 8
                    and all(not (offset * 8 <= x.at < (offset + size) * 8) or x == leaf for x in leaves)):
                yield name, "count"
        elif path == name + ".Class":
            if (leaf.kind == "obj" and decl.startswith("TSubclassOf<") and size == 8
                    and member_path(layouts, fn.m.kind, leaf, name)):
                yield name, "class"
        elif path == name and member_path(layouts, fn.m.kind, leaf, name):
            if leaf.kind == "obj" and re.fullmatch(r"[AU]\w+\* \w+", decl):
                yield name, "asset"
            elif leaf.kind == "name" and decl.startswith("FName "):
                yield name, "name"
            elif leaf.kind in ("bool", "i32", "u8", "u16", "u32", "f32"):
                yield name, leaf.kind


@lru_cache(maxsize=1)
def struct_properties():
    return image.cached("server-setting-properties", registered)


def struct_inputs(fn, settings):
    """A struct can leave the frame only if the loader supplies every leaf the method reads."""
    layouts = fn.made.reader.a.layouts
    reads = [leaf for leaf in fn.touched.get("this", ()) if ("this", leaf) in fn.m.reads]
    for key in sorted(touched(fn, layouts, settings)):
        owner, field = key.split("::")
        prefix = "." + field + "."
        if not any(p.startswith(prefix) for leaf in reads for p in leaf.paths):
            continue
        prop = struct_properties().get(key.lower())
        if not prop or prop["kind"] != "StructProperty" or prop["ArrayDim"] != 1:
            continue
        try:
            name, info = checked_field(layouts, owner, prop)
        except image.Unanswered:
            continue
        if name != field or layouts.field(fn.m.kind, field) != info:
            continue
        offset, size, _, _, decl = info
        start, end = offset * 8, (offset + size) * 8
        if any(base == "this" and start <= leaf.at < end for base, leaf in fn.m.writes):
            continue
        members = []
        for leaf in reads:
            if leaf.at + leaf.width <= start or leaf.at >= end:
                continue
            if len(leaf.paths) != 1 or not leaf.paths[0].startswith(prefix):
                break
            path = leaf.paths[0][1:]
            if path.count(".") != 1 or not member_path(layouts, fn.m.kind, leaf, path):
                break
            kind = leaf.kind
            if kind == "obj":
                member = layouts.field(decl.split()[0], path.split(".")[1])[-1]
                if not re.fullmatch(r"U\w+\* \w+", member):
                    break
                kind = "asset"
            elif kind not in ("bool", "i32", "f32", "name"):
                break
            members.append((path, kind))
        else:
            yield from members


def bound_inputs(fn, settings):
    yield from method_inputs(fn, settings)
    yield from struct_inputs(fn, settings)


def emitted_method(fn):
    """Keep the same binding, with repeated guarded call sequences emitted once.

    The shared reader retries oversized methods this way. Even below that
    limit a hierarchy can repeat the same trace on hundreds of branches.
    Compare the full generated adapter, including the inputs and writes.
    """
    selected = fn.made.functions[-1]
    calls = compact_calls(fn.m.calls)
    if calls != fn.m.calls:
        try:
            small = Function(fn.made, fn.m._replace(calls=calls))
            if (len(small.text) < len(fn.text) and not small.oversized()
                    and small.row_types == fn.row_types and fn.made.bind(small) == fn.binding):
                selected.text = small.text
        except NotPlain:
            # The unfactored body was already translated in full.
            pass
    return selected


def extend(made, groups):
    """Keep RPC dispatch separate. Only the server's class API can select additional bodies."""
    settings = {key for line in (ROOT / "ark-server-list/stock.tsv").read_text().splitlines()
                for kind, key, why in [line.split("\t")] if kind == "setting" and not why}
    existing = {f.m.name for f in made.functions}
    extra = []
    methods, dependent, aliases = {}, {}, {}
    stops = Counter()
    reader = made.reader
    names = [name for name, _ in discover(reader.p, settings, io.StringIO())
             if name not in existing and "#" not in name]
    # The same cache used by the client is keyed by executable and reader.
    # Avoid Unread.find() here: it scans client files and throws away every
    # successful meaning, forcing this loop to re-read them single-threaded.
    cache = Unread()
    pending = [name for name in names if not cache.known.get(name)]
    computed = parallel_meanings(made, pending, None, with_state=True)
    gc.freeze()
    gc_was_enabled = gc.isenabled()
    gc.disable()
    new_unread = []
    try:
        for i, name in enumerate(names):
            if computed is None and not i % 150:
                reader.bodies.clear()
            if cache.known.get(name):
                stops[cache.known[name]] += 1
                continue
            if computed is not None:
                ok, payload = computed[name]
                if ok:
                    m, assumed, virtual_args, receiver_dependent, name_statics = payload
                    register_nodes(m)
                    reader.virtual_args = set(virtual_args)
                    reader.receiver_dependent = receiver_dependent
                    reader.name_statics = dict(name_statics)
                    fn = made.add_meaning(name, m, assumed)
                else:
                    made.why[name] = payload
                    fn = None
            else:
                fn = made.add(name)
            if not fn:
                why = made.why[name]
                stops[why] += 1
                if not why.startswith("two types"):
                    new_unread.append((name, why))
                continue
            fields = sorted(set(bound_inputs(fn, settings)))
            if not fields:
                continue
            extra.append(emitted_method(fn))
            methods[name] = (fn.m.kind, fields, len(fn.m.sig.params))
            # A virtual call on a pointer argument can use the receiver's actual
            # class only when the frame explicitly gives it that same identity.
            slots = [i for i in reader.virtual_args if fn.m.sig.params[i].endswith("*")
                     and fn.m.sig.params[i][:-1].strip() in reader.events.parents(fn.m.kind)]
            if len(slots) == 1:
                aliases[name] = slots[0]
            if reader.receiver_dependent:
                dependent[name] = fn.body
    finally:
        if gc_was_enabled:
            gc.enable()
    if new_unread:
        cache.path.parent.mkdir(parents=True, exist_ok=True)
        with cache.path.open("a") as out:
            if fcntl is not None:
                fcntl.flock(out, fcntl.LOCK_EX)
            for name, why in new_unread:
                out.write(name + "\t" + re.sub(r"\s+", " ", why) + "\n")
        cache.read()
    if not methods:
        raise ValueError("no class methods")
    print(len(methods), "class methods on", len({kind for kind, _, _ in methods.values()}),
          "owners,", len({(kind, k) for kind, fields, _ in methods.values() for k, _ in fields}), "inputs")
    print("First stops:", stops.most_common(8))
    calls = dispatch(made, methods, dependent, settings, extra)
    calls += self_dispatch(made, methods, aliases, settings, extra)
    # Balance generated setting methods across 8 compilation units so clang/Blood
    # compiles them in parallel instead of choking one core on a single 90K+ line file.
    shards = [[] for _ in range(8)]
    weights = [0] * 8
    for fn in extra:
        idx = min(range(len(shards)), key=weights.__getitem__)
        shards[idx].append(fn)
        weights[idx] += len(fn.text)
    for idx, shard in enumerate(shards):
        if shard:
            groups[f"setting_methods_{idx}"] = shard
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

/// Native class references in the config table omit the C++ prefix.
/// @derived ShooterGameServer.pdb native class hierarchy
pub fn setting_class(name: str) -> Option<str> {
    let actor = !ark_parent("A$name").is_empty()
    let object = !ark_parent("U$name").is_empty()
    if actor == object { return .None }
    .Some(if actor { "A$name" } else { "U$name" })
}

/// The owner, arity and typed settings read by a native method.
/// @derived ShooterGameServer.pdb receiver layouts and ShooterGameServer.exe loads
pub fn setting_inputs(function: str) -> Option<(str, u64, Vec<(str, str)>)> {
    match function {''']
    for name, (owner, fields, arity) in sorted(methods.items()):
        if not re.fullmatch(r"[AU]\w+", owner) or not re.fullmatch(r"[\w:]+(?:@[AU]\w+)?", name):
            raise ValueError(name)
        values = ", ".join(f'("{field}", "{kind}")' for field, kind in fields)
        out.append(f'        "{name}" => .Some(("{owner[1:]}", {arity}u64, [{values}]))')
    out.append("        _ => .None\n    }\n}\n")
    references = sorted({field for _, fields, _ in methods.values() for field, kind in fields if kind == "class"})
    out.append('/// @derived ShooterGameServer.pdb TSubclassOf receiver fields')
    out.append('pub fn setting_references() -> Vec<str> { [' + ", ".join(f'"{k}"' for k in references) + '] }')
    return "\n".join(out) + "\n" + enum_table(reader.a.layouts, methods) + "\n" + calls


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


def dispatch(made, methods, dependent, settings, extra):
    """Translate inherited virtual calls on the real classes that set these inputs."""
    directory = ROOT / "ark-server-list"
    names = (directory / "names.tsv").read_text().splitlines()
    by_key = defaultdict(set)
    for line in (directory / "content.tsv").read_text().splitlines():
        if line.startswith("#"):
            continue
        category, _, kind, _, why, ids = line.split("\t")
        if kind and not why and category != "script":
            for index in ids.split():
                by_key[names[int(index, 36)]].add(kind)
    reader = made.reader
    out = ['''/// @derived ShooterGameServer.exe virtual tables of the listed receivers
pub fn setting_body(function: str, native: str) -> Option<str> {
    match (function, native) {''']
    count, blocked = 0, 0
    planned = []
    tasks = []
    for name, original in sorted(dependent.items()):
        owner, fields, _ = methods[name]
        receivers = {kind for base in reader.events.parents(owner) for field, _ in fields
                     for kind in by_key.get(base + "::" + field.partition(".")[0], ())
                     if kind != owner and owner in reader.events.parents(kind)}
        for kind in sorted(receivers):
            label = f"{name}@{kind}"
            planned.append((name, original, owner, fields, kind, label))
            tasks.append((label, name, kind, None))
    computed = parallel_meanings(made, tasks, None, with_state=True)
    gc.freeze()
    gc_was_enabled = gc.isenabled()
    gc.disable()
    try:
        for name, original, owner, fields, kind, label in planned:
            if computed is not None:
                ok, payload = computed[label]
                if ok:
                    m, assumed, _, _, name_statics = payload
                    register_nodes(m)
                    reader.name_statics = dict(name_statics)
                    fn = made.add_meaning(name, m, assumed, receiver=kind)
                else:
                    made.why[label] = payload
                    fn = None
            else:
                fn = made.add(name, receiver=kind)
            arm = f'        ("{name}", "{kind[1:]}") => '
            actual = sorted(set(bound_inputs(fn, settings))) if fn else []
            if not fn or not actual:
                out.append(arm + ".None")
                blocked += 1
                continue
            if fn.body == original and actual == fields:
                continue
            if actual != fields:
                methods[label] = kind, actual, len(fn.m.sig.params)
            selected = emitted_method(fn)
            selected.m.name = label
            extra.append(selected)
            out.append(arm + f'.Some("{label}")')
            count += 1
    finally:
        if gc_was_enabled:
            gc.enable()
    out.append("        _ => .Some(function.clone())\n    }\n}\n")
    print(count, "derived bodies,", blocked, "unresolved")
    return "\n".join(out)


def self_dispatch(made, methods, aliases, settings, extra):
    """Resolve virtual calls through an argument that is exactly this object.

    Components can belong to a package listed under their actor's class.
    Enumerate the symbol hierarchy, including those subobject classes.
    """
    reader = made.reader
    slots = ["""/// @derived ShooterGameServer.exe arguments used for virtual dispatch
pub fn setting_self_slot(function: str) -> Option<u64> {
    match function {"""]
    for name, slot in sorted(aliases.items()):
        slots.append(f'        "{name}" => .Some({slot}u64)')
    slots.append("        _ => .None\n    }\n}\n")
    out = ["""/// @derived ShooterGameServer.exe virtual calls on a primary-base argument equal to this
pub fn setting_self_body(function: str, native: str) -> Option<str> {
    match (function, native) {"""]
    generated, blocked = 0, 0
    planned = []
    tasks = []
    for name, slot in sorted(aliases.items()):
        owner, fields, arity = methods[name]
        for kind in [owner, *sorted(reader.p.below(owner))]:
            if owner not in reader.events.parents(kind):
                continue
            receiver = kind if kind != owner else None
            key = f"{name}@{kind}#self_{slot}"
            planned.append((name, slot, owner, fields, arity, kind, receiver, key))
            tasks.append((key, name, receiver, slot))
    computed = parallel_meanings(made, tasks, None, with_state=True)
    shared_by_name = defaultdict(dict)
    gc.freeze()
    gc_was_enabled = gc.isenabled()
    gc.disable()
    try:
        for name, slot, owner, fields, arity, kind, receiver, key in planned:
            shared = shared_by_name[name]
            arm = f'        ("{name}", "{kind[1:]}") => '
            if computed is not None:
                ok, payload = computed[key]
                if ok:
                    m, assumed, _, _, name_statics = payload
                    register_nodes(m)
                    reader.name_statics = dict(name_statics)
                    fn = made.add_meaning(name, m, assumed, receiver=receiver)
                else:
                    made.why[name if receiver is None else f"{name}@{receiver}"] = payload
                    fn = None
            else:
                fn = made.add(name, receiver=receiver, self_arg=slot)
            if not fn:
                blocked += 1
                out.append(arm + ".None")
                continue
            actual = sorted(set(bound_inputs(fn, settings)))
            # Share across classes only when the same named leaves at the
            # same offsets feed identical code and frame operations.
            binding = tuple(line.replace(f"let this = {fn.owner} {{", "let this = Self {")
                            .replace(fn.full + "(", "Self.invoke(") for line in fn.binding)
            dedup_key = (tuple(actual), tuple(fn.touched["this"]), fn.body, binding)
            if dedup_key not in shared:
                label = f"{name}@{kind}_self{slot}"
                shared[dedup_key] = label
                if actual != fields:
                    methods[label] = kind, actual, arity
                selected = emitted_method(fn)
                selected.m.name = label
                extra.append(selected)
                generated += 1
            out.append(arm + f'.Some("{shared[dedup_key]}")')
    finally:
        if gc_was_enabled:
            gc.enable()
    out.append("        _ => .None\n    }\n}\n")
    print(generated, "bodies for", len(out) - blocked - 2, "self arguments,", blocked, "unresolved")
    return "\n".join(slots + out)

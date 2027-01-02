"""Ask every server method binding for its default, cooked and changed effects."""
import argparse
from collections import Counter
from itertools import combinations, product
import io
import re
import struct
from pathlib import Path

import cooked
import engine_calls
from class_query_sheet import packages
import ark_image as image
from lifter_cli import InspectRow, ROOT, inspect_functions
from native_program import Program
from native_questions import FAULTS, families, values
from server_class_methods import bound_inputs, inputs, method_inputs
from setting_questions import ask_one, compatible, setting_asker, subjects, targets
from setting_readers import touched
from setting_sites import discover


def actions(program):
    """Return the set of RPC/action/timer function names listed in `ark-server-list/stock.tsv`."""
    return set(families("server", server_functions=program.funcs, wanted=("client call", "server call", "timed")))


def bound_roots(bound):
    return {name.partition(".")[0] for name in bound}


def member_paths(bound, field):
    return sorted(path for path, kind in bound.items() if path.startswith(field + ".") and kind in ("bool", "i32", "f32", "asset", "name"))


def prod_fields():
    """Return all `(method, field)` pairs already emitted in blood-ark-server/functions/settings_meta/setting_inputs.blood."""
    txt = (ROOT / "blood-ark-server/functions/settings_meta/setting_inputs.blood").read_text(encoding="utf-8", errors="replace")
    pairs = set()
    # A virtual entry point also has receiver-specific arms named `Method@Native`.
    # They are read with the base method's label, so keep their fields too.
    for m in re.finditer(r'"([A-Za-z0-9_]+::[A-Za-z0-9_~]+)(?:@[^"]+)?"\s*=>\s*\.Some\(\("[^"]+",\s*\d+u64,\s*\[([^\]]*)\]\)\)', txt):
        method = m.group(1)
        for fm in re.finditer(r'\("([^"]+)",\s*"[^"]+"\)', m.group(2)):
            pairs.add((method, fm.group(1)))
    return pairs


def prod_methods():
    """Return all setting method names already emitted in blood-ark-server/functions/setting_inputs.blood."""
    return sorted({m for m, _ in prod_fields()})


def bindings(program, pairs, linked=False, members=False, only=None):
    """Discover loaded members from the symbols and code, without consulting a verdict."""
    fields = bound_inputs if members else method_inputs if linked else inputs
    receivers = {}
    for line in (ROOT / "ark-server-list/content.tsv").read_text().splitlines():
        if not line.startswith("#"):
            category, path, kind, _, why, _ = line.split("\t")
            if kind and not why and category != "script":
                receivers.setdefault(path, set()).add(kind)
    reserved = actions(program)
    if only is not None:
        names = [n for n in only if "#" not in n and n not in reserved]
    else:
        names = [n for n, _ in discover(program, pairs, io.StringIO()) if "#" not in n and n not in reserved]
    inspected = inspect_functions(program, names)
    for name in names:
        row = inspected.get(name)
        if not row or not row.ok:
            continue
        bound = dict(fields(row, pairs, program.a.layouts))
        roots = bound_roots(bound)
        keys = sorted(k for k in touched(row, program.a.layouts, pairs) if k.partition("::")[2] in roots)
        if not keys:
            continue
        variants = {}
        if members:
            keys = [k for k in keys if member_paths(bound, k.partition("::")[2])]
        elif linked:
            keys = [k for k in keys if bound.get(k.partition("::")[2]) in ("asset", "class", "name", "count")]
        if keys:
            yield row, bound, keys, variants


def token(text):
    if not text or any(c in text for c in "\r\n\t"):
        raise ValueError("invalid frame")
    return text.replace("%", "%25").replace(" ", "%20")


def state(frame, bound):
    """Omit all bound class settings. The server must load them independently."""
    return token("|".join(p for p in frame.split("|")
                          if not (p.startswith(".") and p[1:].partition("=")[0] in bound)))


def _field_layout(layouts, kind, path):
    """Walk a top-level or dotted struct member path and return `(at, size, bit, width, decl)`."""
    parts = path.split(".")
    base = kind
    total_at = 0
    for name in parts[:-1]:
        if not layouts.known(base) or name not in layouts.of(base)[1]:
            return None
        at, _, _, _, decl = layouts.field(base, name)
        total_at += at
        base = decl.split(" ")[0]
    leaf = parts[-1]
    if not layouts.known(base) or leaf not in layouts.of(base)[1]:
        return None
    at, size, bit, width, decl = layouts.field(base, leaf)
    return total_at + at, size, bit, width, decl


def controls(fn, bound, kind, field, layouts, program, configured=False, length=None, extra_names=()):
    """Probe one observed branch input, never the subject of the trial."""
    seen = set()
    candidates = list(fn.reads)
    if not configured:
        weak_roots = {}
        for raw_path, _ in candidates:
            nm = raw_path.removeprefix(".")
            if nm.endswith((".ObjectIndex", ".ObjectSerialNumber")):
                root = nm.rsplit(".", 1)[0]
                if root != field and root not in bound:
                    weak_roots.setdefault(root, set()).add(nm.rsplit(".", 1)[1])
        for root, subs in sorted(weak_roots.items()):
            if {"ObjectIndex", "ObjectSerialNumber"}.issubset(subs):
                info = _field_layout(layouts, kind, root)
                if info and info[4].startswith("TWeakObjectPtr<") and info[1] == 8:
                    seen.add(root)
                    seen.add(root + ".ObjectIndex")
                    seen.add(root + ".ObjectSerialNumber")
                    yield root, (("weak", "valid"), ("weak", "invalid"))
    if not configured and extra_names:
        own_fields = layouts.of(kind)[1]
        for ename in sorted(extra_names):
            if ename in own_fields and "." not in ename:
                _, sz, _, bits, decl = own_fields[ename]
                ekind = ("bool" if bits or decl.startswith("bool ")
                         else "f32" if decl.startswith("float ")
                         else "i32" if decl.startswith("int ")
                         else "u16" if sz == 2 and decl.startswith("unsigned short ")
                         else "u8" if sz == 1 else None)
                if ekind:
                    candidates.append(("." + ename, ekind))
    for raw_path, lkind in candidates:
        name = raw_path.removeprefix(".")
        if name == field or name in seen or (name in bound) != configured or not re.fullmatch(r"\w+(?:\.\w+)*", name):
            continue
        if lkind not in ("bool", "u8", "u16", "i32", "u32", "f32"):
            continue
        seen.add(name)
        info = _field_layout(layouts, kind, name)
        if info is None:
            continue
        at, size, bit, width, decl = info
        bits = width or size * 8
        if lkind == "bool":
            yield name, (0, 1)
        elif not configured and lkind == "u16":
            yield name, (0, 1)
        elif tag := re.search(r"\benum ([\w:]+)", decl):
            values = layouts.enum(tag[1]) or layouts.enum(tag[1] + "::Type")
            choices = sorted({n for k, n in values.items() if not k.endswith("MAX") and 0 <= n < 1 << bits})
            if choices:
                yield name, choices
        elif not configured and lkind in ("i32", "u8") and length:
            # The constructor can leave an index at INDEX_NONE (or 0xff for u8). Exercise
            # positions and the upper boundary of the actual cooked array.
            cap = 255 if lkind == "u8" else (1 << 31) - 1
            yield name, sorted({v for v in (0, length - 1, length) if 0 <= v <= cap})
        elif lkind == "f32":
            yield name, (0, 1)
        elif lkind == "i32":
            cache = getattr(program, "_explore_numbers", None)
            if cache is None:
                cache = program._explore_numbers = {}
            if fn.name not in cache:
                rva, size, _ = program.body(fn.name)
                _, numbers, _ = program.explore(rva, size)
                cache[fn.name] = sorted(n for n in numbers if -(1 << 31) <= n < 1 << 31)
            choices = cache[fn.name]
            if len(choices) <= 8:
                yield name, choices


def control_token(kind, n):
    if kind == "bool":
        return "T" if n else "F"
    if kind == "f32":
        return "f%08x" % struct.unpack("<I", struct.pack("<f", n))[0]
    return "i" + str(n)


def argument_variants(ask):
    """Use the questioner's typed objects, Boolean alternatives, non-None names and registered enum values."""
    pointers = any(t.endswith("*") for t in ask.sig.params)
    if pointers:
        yield True, None
    for i, t in enumerate(ask.sig.params):
        if t == "bool" or t.startswith("enum "):
            for value in values(ask.a, t, set(), set())[1:]:
                yield False, (i, value)
                if pointers:
                    yield True, (i, value)
        elif t == "FName":
            value = int.from_bytes(engine_calls.name_bytes(ask.a, "Socket"), "little")
            yield False, (i, value)
            if pointers:
                yield True, (i, value)


def argument_description(text):
    """Split a sparse struct argument into its type and top-level field values."""
    if not (text.startswith("(") and text.endswith(")")):
        return None
    m = re.match(r"([^% ]+)(?:(?:%20| )(.*))?$", text[1:-1])
    if not m:
        return None
    kind, rest = m.group(1), m.group(2) or ""
    if not rest:
        return kind, {}
    fields, start, depth, quote = {}, 0, 0, None
    parts = []
    for j, c in enumerate(rest):
        if quote:
            if c == quote:
                quote = None
        elif c in "'\"":
            quote = c
        elif c in "([{<":
            depth += 1
        elif c in ")]}>":
            depth -= 1
        elif c == "," and depth == 0:
            parts.append(rest[start:j])
            start = j + 1
    parts.append(rest[start:])
    for part in parts:
        name, sep, value = part.partition("=")
        if not sep or not name or name in fields:
            return None
        fields[name] = value
    return kind, fields


def fixed_arguments(frames, count):
    """Sparse struct arguments name only the fields each branch read; keep their union fixed."""
    rows = [frame.split("|") for frame in frames]
    for i in range(count):
        given = {row[i+1] for row in rows}
        if len(given) == 1:
            continue
        identity = f"@arg{i};"
        kind = fields = None
        for text in given:
            if text == identity or re.fullmatch(r"\(@?[\w:]+(?: |%20)\)", text):
                continue
            description = argument_description(text)
            if description is None or not text.startswith("("):
                raise image.Unanswered("argument fields differ across branches")
            this_kind, this_fields = description
            if kind is None:
                kind, fields = this_kind, dict(this_fields)
            else:
                if this_kind != kind:
                    raise image.Unanswered("argument fields differ across branches")
                for name, value in this_fields.items():
                    if name in fields and fields[name] != value:
                        raise image.Unanswered("argument fields differ across branches")
                    fields[name] = value
        if kind is None:
            raise image.Unanswered("argument fields differ across branches")
        obj = "(" + kind + "%20" + ",".join(f"{name}={fields[name]}" for name in sorted(fields)) + ")"
        for row in rows:
            row[i+1] = obj
    return ["|".join(row) for row in rows]


def trials(ask, objects, fn, bound, kind, props, key, alternate=None, member=None):
    field = member or key.partition("::")[2]
    identity = bound[field] if bound[field] in ("count", "class", "name", "asset") else None
    if identity:
        ask.counts = tuple(key for key, ty in bound.items() if ty == "count")
    target = "." + field + {"count": "#num", "class": ".Class"}.get(identity, "")
    # In particular a cooked enum label for numeric zero must change to one.
    choices = targets(fn, kind, key, props, ask.a.layouts, ask.a, identity)
    if target not in choices:
        raise image.Unanswered("member not assigned by the cooked class")
    value = choices[target][-1]

    default_cache = {}

    def attempt(context, backed=False, scalar=None, skip_unread_changed=False):
        ck = (backed, scalar)
        rows = list(ask_one(ask, objects, fn, kind, props, key, selected=target,
                            state=context, include_unread=True, backed=backed, scalar=scalar,
                            identity=identity, alternate=alternate,
                            cached_default=default_cache.get(ck),
                            skip_unread_changed=skip_unread_changed))
        if len(rows) != 1 or rows[0][0] != target:
            raise image.Unanswered("expected one receiver member")
        _, samples, why = rows[0]
        if not samples:
            raise image.Unanswered(why)
        default_cache.setdefault(ck, samples[0])
        return samples, why != "unread"

    roots = bound_roots(bound)

    def emit(samples, control=None):
        frames = fixed_arguments([state(frame, roots) for frame, _ in samples], len(ask.sig.params))
        effects = [token(effect) for _, effect in samples]
        frames = [frames[0], *["=" if s == frames[0] else s for s in frames[1:]]]
        if control:
            frames.extend(control)
        if identity == "asset" and not value:
            return token(alternate.split("'")[1]), frames, effects
        return str(int(not value)), frames, effects

    def branch(samples, emitted, backed, scalar):
        # Only a control read in the cooked or changed execution can change the branch it took.
        seen = {}
        for frame in (samples[2][0], samples[1][0]):
            for p in frame.split("|"):
                if p.startswith("."):
                    seen[p[1:].partition("=")[0]] = p.partition("=")[2]
        # Runtime controls are already in the frame. An additional class input
        # must be explicit and held fixed for the cooked and changed executions.
        opened = []
        for configured in (False, True):
            length = value if identity == "count" else None
            for name, choices in controls(fn, bound, kind, field, ask.a.layouts, ask.p, configured, length, extra_names=seen):
                if name not in seen and name.partition(".")[0] not in seen:
                    continue
                if emitted and configured and bound.get(name) not in ("bool", "u8"):
                    continue
                for n in choices:
                    is_weak = isinstance(n, tuple) and len(n) == 2 and n[0] == "weak"
                    if not is_weak:
                        word = control_token(bound[name], n) if configured else str(n)
                        if seen.get(name) == word.removeprefix("i") or (not configured and seen.get(name) == ("T" if n else "F")):
                            continue
                    try:
                        other, observed = attempt(((name, n),), backed, scalar, skip_unread_changed=True)
                    except FAULTS:
                        continue
                    if observed and other[1][1] != other[2][1]:
                        if not emitted:
                            yield emit(samples)
                        yield emit(other, [name + "=" + word] if configured else None)
                        return True
                    if not emitted and observed:
                        other_seen = {p[1:].partition("=")[0]: p.partition("=")[2] for p in other[1][0].split("|") if p.startswith(".")}
                        opened.append((configured, name, n, word if configured else None, other_seen))
        # A runtime or configured guard (e.g. bIsBaby=T or BoxExtent.X=0) can make the subject
        # observed while a second control (e.g. BabyAge=0 or BoxExtent.Z=0) is still needed to change the effect.
        if opened:
            length = value if identity == "count" else None
            for cfg1, name1, n1, w1, seen1 in opened[:4]:
                for cfg2 in (cfg1,):
                    second_controls = list(controls(fn, bound, kind, field, ask.a.layouts, ask.p, cfg2, length, extra_names=seen1))
                    for name2, choices2 in second_controls:
                        if name2 == name1 or (name2 not in seen1 and name2.partition(".")[0] not in seen1) or len(choices2) > 4:
                            continue
                        for n2 in choices2:
                            is_weak2 = isinstance(n2, tuple) and len(n2) == 2 and n2[0] == "weak"
                            w2 = None if is_weak2 else (control_token(bound[name2], n2) if cfg2 else str(n2))
                            if not is_weak2 and (seen1.get(name2) == w2.removeprefix("i") or (not cfg2 and seen1.get(name2) == ("T" if n2 else "F"))):
                                continue
                            try:
                                other, observed = attempt(((name1, n1), (name2, n2)), backed, scalar, skip_unread_changed=True)
                            except FAULTS:
                                continue
                            if observed and other[1][1] != other[2][1]:
                                if not emitted:
                                    yield emit(samples)
                                ctrl = [f"{name1}={w1}", f"{name2}={w2}"] if cfg2 else None
                                yield emit(other, ctrl)
                                return True
        # Two short-circuiting configured guards (e.g. BoxExtent.X=0 && BoxExtent.Y=0 before reading BoxExtent.Z)
        # can hide the subject on every single-control probe.
        if not emitted and not opened:
            cfg_controls = [
                (name, choices) for name, choices in controls(fn, bound, kind, field, ask.a.layouts, ask.p, True, None, extra_names=seen)
                if (name in seen or name.partition(".")[0] in seen) and len(choices) <= 2
            ]
            if len(cfg_controls) == 2:
                (n_a, ch_a), (n_b, ch_b) = cfg_controls
                for va in ch_a:
                    wa = control_token(bound[n_a], va)
                    for vb in ch_b:
                        wb = control_token(bound[n_b], vb)
                        try:
                            other, observed = attempt(((n_a, va), (n_b, vb)), backed, scalar, skip_unread_changed=True)
                        except FAULTS:
                            continue
                        if observed and other[1][1] != other[2][1]:
                            yield emit(samples)
                            yield emit(other, [f"{n_a}={wa}", f"{n_b}={wb}"])
                            return True
        if member and identity == "asset":
            # A selector can choose among several struct properties using
            # independent flags. Visit each combination, shortest changes first.
            flags = sorted(n for n, _ in controls(fn, bound, kind, field, ask.a.layouts, ask.p, True) if bound[n] == "bool")
            for count in range(2, len(flags) + 1):
                for names in combinations(flags, count):
                    for bits in product((0, 1), repeat=count):
                        changes = tuple(zip(names, bits))
                        if any(seen.get(n) == control_token("bool", v) for n, v in changes):
                            continue
                        try:
                            other, observed = attempt(changes, backed, scalar)
                        except FAULTS:
                            continue
                        if observed and other[1][1] != other[2][1]:
                            if not emitted:
                                yield emit(samples)
                            yield emit(other, [n + "=" + control_token("bool", v) for n, v in changes])
                            return True
        return False

    read = False
    first_fault = None
    try:
        samples, read = attempt(())
    except FAULTS as e:
        first_fault = e
    else:
        if read:
            yield emit(samples)
            if samples[1][1] != samples[2][1]:
                return
        if (yield from branch(samples, read, False, None)):
            return

    # A null object or a false argument can end the method before it ever
    # looks at this property. Keep all three executions on the same arguments.
    for backed, scalar in argument_variants(ask):
        try:
            other, observed = attempt((), backed, scalar)
        except FAULTS:
            continue
        changed = other[1][1] != other[2][1]
        emitted = observed and (not read or changed)
        if emitted:
            yield emit(other)
            read = True
            if changed:
                return
        if not read and (yield from branch(other, emitted, backed, scalar)):
            return
    if not read:
        if first_fault is not None:
            raise first_fault
        raise image.Unanswered("cooked branch did not read the setting")


SHARD_BYTES = 40 * 1024 * 1024


def sheet_paths(base, sheet):
    """Return existing shard paths (`sheet_00.tsv`...) or the single `sheet.tsv` path."""
    ans = base / "answers"
    shards = sorted(ans.glob(f"{sheet}_[0-9][0-9].tsv"))
    if shards:
        return shards
    single = ans / f"{sheet}.tsv"
    return [single] if single.exists() else []


def read_sheet_lines(base, sheet):
    out = []
    for p in sheet_paths(base, sheet):
        out.extend(p.read_text().splitlines())
    return out


def write_sheet_lines(base, sheet, lines):
    """Write `lines`, sharding on `# ` header boundaries when `sheet == 'setting_effects'` or over SHARD_BYTES."""
    ans = base / "answers"
    total = sum(len(ln) + 1 for ln in lines)
    if sheet != "setting_effects" and total <= SHARD_BYTES:
        (ans / f"{sheet}.tsv").write_text("\n".join(lines) + "\n", newline="\n")
        return
    # Group by `# ` header blocks so no function header is split across shards.
    blocks = []
    cur = []
    for ln in lines:
        if ln.startswith("# ") and cur:
            blocks.append(cur)
            cur = []
        cur.append(ln)
    if cur:
        blocks.append(cur)
    shards = []
    cur_shard, cur_bytes = [], 0
    for blk in blocks:
        blk_bytes = sum(len(ln) + 1 for ln in blk)
        if cur_shard and cur_bytes + blk_bytes > SHARD_BYTES:
            shards.append(cur_shard)
            cur_shard, cur_bytes = [], 0
        cur_shard.extend(blk)
        cur_bytes += blk_bytes
    if cur_shard:
        shards.append(cur_shard)
    single = ans / f"{sheet}.tsv"
    if single.exists():
        single.unlink()
    for idx, shard_lines in enumerate(shards):
        (ans / f"{sheet}_{idx:02d}.tsv").write_text("\n".join(shard_lines) + "\n", newline="\n")
    for old in sorted(ans.glob(f"{sheet}_[0-9][0-9].tsv"))[len(shards):]:
        old.unlink()


def retain_unselected(base, sheet, lines):
    """A reader change must not erase a whole previously asked method.
    Keep its original native questions verbatim, separate from fresh trial counts.
    """
    paths = sheet_paths(base, sheet)
    if not paths:
        return set()
    fresh = {line.partition("\t")[0] for line in lines if line.startswith("# ")}
    keep, packages = False, set()
    for p in paths:
        with p.open() as old:
            for row in old:
                if row.startswith("# "):
                    label = row.partition("\t")[0]
                    keep = label not in fresh
                    if keep:
                        print("Retaining prior batch outside this reader:", label[2:])
                if keep:
                    lines.append(row.rstrip("\n"))
                    if not row.startswith(("# ", "! ", "& ")):
                        packages.add(row.split("\t", 2)[1])
    return packages


def questions_for(fn, bound, keys, members, prior, allowed_fields=None):
    """Select whole method/field pairs before loading any of their packages."""
    for key in keys:
        root = key.partition("::")[2]
        for field in member_paths(bound, root) if members else [root]:
            if allowed_fields is not None and (fn.name, field) not in allowed_fields:
                continue
            label = f"class.effect.{fn.name}.{field}"
            if label not in prior:
                yield key, root, field, label


def record(linked=False, members=False, new=False, only=None, allowed_fields=None):
    sheet = "setting_members" if members else "setting_links" if linked else "setting_effects"
    base = Path(__file__).parent
    prior = set()
    if new:
        prior = {row.partition("\t")[0][2:] for row in read_sheet_lines(base, sheet) if row.startswith("# ")}
    pairs = packages()
    a = image.Ark()
    methods = []
    for fn, bound, keys, variants in bindings(Program(a), pairs, linked, members, only=only):
        questions = list(questions_for(fn, bound, keys, members, prior, allowed_fields=allowed_fields))
        if questions:
            methods.append((fn, bound, questions, variants))
    print(len(methods), "methods", flush=True)
    if new and not methods:
        return
    content = cooked.Cooked()
    content.read(sorted({p for _, _, questions, _ in methods for key, *_ in questions for p in pairs[key]}))
    if linked:
        from setting_links import alternate_asset, check_registration
    ask = setting_asker(a, content)
    objects, lines, counts = {}, [], Counter()
    alternatives = {}
    for fn, bound, questions, variants in methods:
        name = fn.name
        ask.counts = ()
        print(name, dict(counts), flush=True)
        try:
            ask.ask(name)
        except FAULTS as e:
            print(name, str(e)[:140])
            counts["unavailable"] += 1
            continue
        for key, root, field, label in questions:
            owner = key.partition("::")[0]
            lines.append(f"# {label}\tpart native field type change frames...\tdefault cooked changed")
            for path in sorted(pairs[key]):
                try:
                    if linked:
                        check_registration(a.layouts, key, bound[field])
                    found = False
                    owner_found = False
                    for part, cls, props in subjects(content, path):
                        if (root, 0) not in props:
                            continue
                        if fn.this_class != owner and compatible(a, cls, owner):
                            owner_found = True
                        if not (kind := compatible(a, cls, fn.this_class)):
                            continue
                        body, required = variants.get(kind, (fn, bound))
                        if field not in required:
                            continue
                        found = True
                        if linked and required[field] == "asset" and props[field, 0]["value"] is None and key not in alternatives:
                            alternatives[key] = alternate_asset(content, a, pairs[key], key)
                        rows = trials(ask, objects, body, required, kind, props, key,
                                      alternate=alternatives.get(key), member=field if members else None)
                        for change, frames, effects in rows:
                            args = [token(part or "-"), cls, field, required[field], change, *frames]
                            lines.append(f"{label}\t{path}\t{' '.join(args)}\t{' '.join(effects)}")
                            counts["asked"] += 1
                            if effects[1] != effects[2]:
                                lines.append(f"& {label}\t{path}\t{root}")
                                counts["changed"] += 1
                    if not found:
                        if fn.this_class != owner and owner_found:
                            continue
                        raise image.Unanswered("no matching receiver")
                except FAULTS as e:
                    lines.append(f"! {path}\t{field}: {' '.join(str(e).split())}")
                    counts["open"] += 1
    print(dict(counts))
    if new and not counts["asked"]:
        print("No new trials. Keeping the existing sheet.")
        for reason, count in Counter(row.partition("\t")[2] for row in lines if row.startswith("! ")).most_common():
            print(count, reason)
        return
    if not new and not counts["changed"]:
        raise ValueError("no setting effects")
    dependencies = set(content.packages) - {l.split("\t")[1] for l in lines if l.startswith("& ")}
    files = {cooked.package_file(p).relative_to(cooked.CONTENT.parent.parent).as_posix()
             for p in dependencies if content.packages[p] is not None and
             not (p.startswith("/Game/Mods/") and p.split("/")[3].lower() in cooked.MODS)}
    publish(base, lines, files, sheet, new)


def publish(base, lines, files, sheet, new=False):
    if new:
        lines[:0] = read_sheet_lines(base, sheet)
    if new or retain_unselected(base, sheet, lines):
        # Keep possible parent dependencies too. A path attributed in a new
        # trial is already fetched directly by the stock answer runner.
        attributed = {line.split("\t")[1] for line in lines if line.startswith("& ")}
        for dependency in (base / f"files/{sheet}.txt").read_text().splitlines():
            if dependency.removesuffix(".uasset").replace("ShooterGame/Content/", "/Game/") not in attributed:
                files.add(dependency)
    (base / f"files/{sheet}.txt").write_text("".join(p + "\n" for p in sorted(files)), newline="\n")
    write_sheet_lines(base, sheet, lines)


def refresh_reason(reason_substr, linked=False, members=False, only=None):
    """Re-record only `! <path>` rows whose failure reason contains `reason_substr`."""
    sheet = "setting_members" if members else "setting_links" if linked else "setting_effects"
    base = Path(__file__).parent
    old_lines = read_sheet_lines(base, sheet)
    # Map (label, path) -> line index for every matching `! ` row.
    retry = {}
    cur_label = None
    for idx, row in enumerate(old_lines):
        if row.startswith("# "):
            cur_label = row.partition("\t")[0][2:]
        elif cur_label and row.startswith("! ") and reason_substr in row:
            path = row[2:].partition("\t")[0]
            retry.setdefault(cur_label, {})[path] = idx
    if not retry:
        print(f"No `!` rows matching {reason_substr!r} in {sheet}.tsv")
        return
    print(f"Refreshing {sum(len(v) for v in retry.values())} rows across {len(retry)} headers in {sheet}.tsv", flush=True)
    fields = bound_inputs if members else method_inputs if linked else inputs
    pairs = packages()
    a = image.Ark()
    program = Program(a)
    receivers = {}
    for line in (ROOT / "ark-server-list/content.tsv").read_text().splitlines():
        if not line.startswith("#"):
            category, path, kind, _, why, _ = line.split("\t")
            if kind and not why and category != "script":
                receivers.setdefault(path, set()).add(kind)
    only_set = set(only) if only else None
    by_method = {}
    for label in sorted(retry):
        method, _, field = label.removeprefix("class.effect.").partition(".")
        if only_set and method not in only_set:
            continue
        by_method.setdefault(method, []).append((label, field))
    inspected = inspect_functions(program, list(by_method))
    methods = []
    for method, items in by_method.items():
        row = inspected.get(method)
        if not row or not row.ok:
            print("Cannot translate:", method, row.reason if row else "missing")
            continue
        bound = dict(fields(row, pairs, program.a.layouts))
        roots = bound_roots(bound)
        keys = sorted(k for k in touched(row, program.a.layouts, pairs) if k.partition("::")[2] in roots)
        variants = {}
        key_by_root = {k.partition("::")[2]: k for k in keys}
        qs = []
        extra_reads = list(row.reads)
        for label, field in items:
            root = field.partition(".")[0]
            if root in key_by_root:
                qs.append((key_by_root[root], root, field, label))
            else:
                # Fallback when native-lifter inspect omits helper-inlined reads on an already-recorded header.
                fallback = next((k for k in pairs if k.partition("::")[2] == root
                                 and (k.partition("::")[0] == row.this_class
                                      or (0, k.partition("::")[0]) in program.a.layouts.of(row.this_class)[2]
                                      or (program.a.layouts.known(k.partition("::")[0])
                                          and (0, row.this_class) in program.a.layouts.of(k.partition("::")[0])[2]))), None)
                if fallback:
                    if not linked and not members and field == root and field not in bound:
                        _, sz, _, bits, decl = program.a.layouts.field(fallback.partition("::")[0], root)
                        lkind = ("bool" if bits or decl.startswith("bool ")
                                 else "f32" if decl.startswith("float ")
                                 else "i32" if decl.startswith("int ")
                                 else "u8" if sz == 1
                                 else "u16" if sz == 2
                                 else "u32" if decl.startswith("unsigned int ") else None)
                        if lkind:
                            bound[field] = lkind
                            extra_reads.append(("." + field, lkind))
                    qs.append((fallback, root, field, label))
        if extra_reads != list(row.reads):
            row = InspectRow(row.name, row.ok, row.reason, row.this_class, row.ret_kind,
                             row.param_count, row.write_count, tuple(extra_reads), row.calls)
        if qs:
            methods.append((row, bound, qs, variants))
    content = cooked.Cooked()
    all_paths = sorted({p for _, _, qs, _ in methods for _, _, _, label in qs for p in retry[label]})
    content.read(all_paths)
    if linked:
        from setting_links import alternate_asset, check_registration
    ask = setting_asker(a, content)
    objects, counts, alternatives = {}, Counter(), {}
    replacements = {}
    for fn, bound, qs, variants in methods:
        name = fn.name
        ask.counts = ()
        print(name, dict(counts), flush=True)
        try:
            ask.ask(name)
        except FAULTS as e:
            print(name, str(e)[:140])
            counts["unavailable"] += 1
            continue
        for key, root, field, label in qs:
            owner = key.partition("::")[0]
            for path, line_idx in sorted(retry[label].items()):
                new_rows = []
                try:
                    found = False
                    owner_found = False
                    for part, cls, props in subjects(content, path):
                        if (root, 0) not in props:
                            continue
                        if fn.this_class != owner and compatible(a, cls, owner):
                            owner_found = True
                        if not (kind := compatible(a, cls, fn.this_class)):
                            continue
                        body, required = variants.get(kind, (fn, bound))
                        if field not in required:
                            continue
                        if linked:
                            check_registration(a.layouts, key, required[field])
                        found = True
                        if linked and required[field] == "asset" and props[field, 0]["value"] is None and key not in alternatives:
                            alternatives[key] = alternate_asset(content, a, pairs[key], key)
                        rows = trials(ask, objects, body, required, kind, props, key,
                                      alternate=alternatives.get(key), member=field if members else None)
                        for change, frames, effects in rows:
                            args = [token(part or "-"), cls, field, required[field], change, *frames]
                            new_rows.append(f"{label}\t{path}\t{' '.join(args)}\t{' '.join(effects)}")
                            counts["asked"] += 1
                            if effects[1] != effects[2]:
                                new_rows.append(f"& {label}\t{path}\t{root}")
                                counts["changed"] += 1
                    if not found:
                        if fn.this_class != owner and owner_found:
                            counts["skipped_subclass"] += 1
                        else:
                            raise image.Unanswered("no matching receiver")
                except FAULTS as e:
                    new_rows.append(f"! {path}\t{field}: {' '.join(str(e).split())}")
                    counts["open"] += 1
                replacements[line_idx] = new_rows
    print(dict(counts), flush=True)
    if not counts["asked"] and not counts["skipped_subclass"]:
        print("No refreshed trials produced. Keeping existing sheet.")
        for reason, count in Counter(row.partition("\t")[2] for rows in replacements.values() for row in rows if row.startswith("! ")).most_common(12):
            print(count, reason)
        return
    out_lines = []
    for idx, row in enumerate(old_lines):
        if idx in replacements:
            out_lines.extend(replacements[idx])
        else:
            out_lines.append(row)
    attributed = {line.split("\t")[1] for line in out_lines if line.startswith("& ")}
    files = set((base / f"files/{sheet}.txt").read_text().splitlines())
    for p, pkg in content.packages.items():
        if pkg is not None and p not in attributed and not (p.startswith("/Game/Mods/") and p.split("/")[3].lower() in cooked.MODS):
            files.add(cooked.package_file(p).relative_to(cooked.CONTENT.parent.parent).as_posix())
    (base / f"files/{sheet}.txt").write_text("".join(p + "\n" for p in sorted(files)), newline="\n")
    write_sheet_lines(base, sheet, out_lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    sheets = parser.add_mutually_exclusive_group()
    sheets.add_argument("--members", action="store_true", help="ask fields inside registered structs")
    sheets.add_argument("--links", action="store_true", help="ask references, names and array counts")
    parser.add_argument("--new", action="store_true", help="append newly discovered method/field batches only")
    parser.add_argument("--from-prod", action="store_true", help="restrict discovery to methods emitted in blood-ark-server/functions/setting_inputs.blood")
    parser.add_argument("--method", action="append", help="restrict discovery to specific Class::Method name(s)")
    parser.add_argument("--field", action="append", help="restrict discovery to specific field name(s)")
    parser.add_argument("--refresh-reason", help="re-record only `!` rows whose reason contains this substring")
    args = parser.parse_args()
    if args.refresh_reason:
        refresh_reason(args.refresh_reason, args.links, args.members, only=args.method)
    else:
        allowed_fields = prod_fields() if args.from_prod else None
        only = args.method if args.method else (sorted({m for m, _ in allowed_fields}) if allowed_fields is not None else None)
        if args.field:
            want_fields = set(args.field)
            if allowed_fields is not None:
                allowed_fields = {(m, f) for m, f in allowed_fields if f in want_fields}
            elif only:
                allowed_fields = {(m, f) for m in only for f in want_fields}
        record(args.links, args.members, args.new, only=only, allowed_fields=allowed_fields)

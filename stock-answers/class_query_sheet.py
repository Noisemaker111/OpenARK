"""Ask scalar class methods about every listed package, without reading product verdicts."""
from collections import Counter, defaultdict
from itertools import combinations, product
from pathlib import Path
import re
import struct

import cooked
import engine_calls
import ark_image as image
from lifter_cli import ROOT, inspect_functions
from native_program import Program
from native_questions import Ask, FAULTS
from native_registry import Functions
from registry import text_functions
from server_queries import queries
from setting_questions import ask_one, compatible, subjects, targets
from setting_readers import touched


def packages():
    """Read the list's base-36 name indices, including already proven packages and mods."""
    directory = ROOT / "ark-server-list"
    names = (directory / "names.tsv").read_text().splitlines()
    listed = {k for line in (directory / "stock.tsv").read_text().splitlines()
              for category, k, why in [line.split("\t")] if category == "setting" and not why}
    result = defaultdict(set)
    for line in (directory / "content.tsv").read_text().splitlines():
        if line.startswith("#"):
            continue
        category, path, _, _, why, ids = line.split("\t")
        if why or category == "script":
            continue
        for index in ids.split():
            key = names[int(index, 36)]
            if key in listed:
                result[key].add(path)
    if set(result) != listed:
        raise ValueError("settings without a listed package")
    return result


def scalar(effect):
    """A complete result. Never discard a write or call to make a method a scalar query."""
    if effect in ("T", "F"):
        return effect
    if re.fullmatch("f[0-9a-f]{8}", effect):
        return "f" + str(int(effect[1:], 16))
    if re.fullmatch("-?[0-9]+", effect):
        return "i" + effect
    raise image.Unanswered("non-scalar effect")


def arguments(fn, props):
    """Keep native scalar argument bits constant through all three states."""
    choices = []
    for t in fn.m.sig.params:
        if t == "bool":
            choices.append([(0, "F"), (1, "T")])
        elif t == "float":
            values = {-1.0, 0.0, 1.0}
            for leaf in fn.touched.get("this", ()):
                prop = props.get((leaf.paths[0].lstrip("."), 0))
                if prop and prop["type"] == "FloatProperty":
                    x = prop["value"]
                    values.update((x-1, x, x+1))
            bits = sorted({struct.unpack("<I", struct.pack("<f", v))[0] for v in values})
            choices.append([(b, f"f{b:08x}") for b in bits])
        elif t == "int":
            choices.append([(0, "i0"), (1, "i1")])
        elif t.endswith("*"):
            choices.append([(0, "@;")])
        else:
            raise image.Unanswered("unsupported argument: " + t)
    for trial in product(*choices):
        yield [x for x, _ in trial], [text for _, text in trial]


def contexts(fn, field):
    """Open dependent branches with one input, then pairs. Never change the subject here."""
    yield (), []
    choices = []
    for leaf in sorted(fn.touched["this"], key=lambda item: item.at):
        name = leaf.paths[0].removeprefix(".")
        if name == field or name.endswith("#num"):
            continue
        if leaf.kind.startswith("u"):
            layouts = fn.made.reader.a.layouts
            decl = layouts.field(fn.m.kind, name)[-1]
            tag = re.search(r"\b(E[\w:]+)\b", decl)
            labels = layouts.enum(tag[1]) if tag else {}
            values = sorted({v for k, v in labels.items() if not k.endswith("MAX")} or {0, 1})
            choices.append([((name, v), f"{name}=i{v}") for v in values])
        else:
            values = {"bool": ("F", "T"), "i32": ("i0", "i1"), "f32": ("f00000000", "f3f800000")}[leaf.kind]
            choices.append([((name, v), name + "=" + token) for v, token in enumerate(values)])
    for count in (1, 2):
        for fields in combinations(choices, count):
            for trial in product(*fields):
                state, text = zip(*trial)
                yield state, list(text)


def change(content, pairs, a, fn, key, prop):
    """Clear populated arrays. For an empty array, use the same field of another real class."""
    if not prop["type"].startswith("Array<") or prop["value"]:
        return str(int(not prop["value"])), None
    owner, _, field = key.partition("::")
    for path in sorted(pairs[key]):
        other = content.defaults(path).get((field, 0))
        if not other or not other["value"] or other["type"] != prop["type"]:
            continue
        kind = compatible(a, content.native(path), fn.m.kind)
        if kind and a.layouts.field(kind, field) == a.layouts.field(owner, field):
            return path, other["value"]
    raise image.Unanswered("no populated class array to compare")


def trials(ask, objects, fn, kind, props, key, values, alternate, target):
    for state, extra in contexts(fn, target[1:]):
        rows = list(ask_one(ask, objects, fn, kind, props, key, values, state, include_unread=True,
                            alternate=alternate, selected=target))
        if len(rows) != 1 or rows[0][0] != target:
            raise image.Unanswered("wrong receiver field")
        _, samples, why = rows[0]
        if samples is None:
            raise image.Unanswered(why)
        results = [scalar(effect) for _, effect in samples]
        yield extra, results, why != "unread"
        if results[1] != results[2]:
            return


class ClassAsk(Ask):
    """The class comparison supplies the cooked array on both sides. Only its length
    can be consumed by these methods. Refuse any access beyond that verified input.
    """

    def container_value(self, address, kind):
        if kind.startswith("TArray<"):
            if any(at < address + 16 and at + size > address for at, size in (self.a.journal or ())):
                raise image.Unanswered("write to the array header")
            for at, size in self.reads:
                if at < address + 16 and at + size > address and not (address + 8 <= at and at + size <= address + 12):
                    raise image.Unanswered("read outside the array count")
            # Without a payload description, Ask rejects indirect reads and writes.
            return str(self.a.u32(address + 8))
        return super().container_value(address, kind)


def record():
    pairs = packages()
    a = image.Ark()
    program = Program(a)
    qnames = sorted(queries(program, pairs, expanded=True, registered=True))
    inspected = inspect_functions(program, qnames)
    if not inspected or any(not r.ok for r in inspected.values()):
        raise ValueError("could not reproduce the translated methods")
    wanted = {name: sorted(touched(row, a.layouts, pairs)) for name, row in inspected.items() if row.ok}
    content = cooked.Cooked()
    content.read(sorted({p for keys in wanted.values() for key in keys for p in pairs[key]}))
    for package in content.packages:
        content.all_here(package)
    # The file fetcher already sees every & subject. Include parents and classes with
    # no observable effect as well. Workshop packages are installed by their mod.
    dependencies = set(content.packages)
    text_functions(a)
    a.native_registry = Functions(a)
    engine_calls.name_index(a, "None")
    ask = ClassAsk(Program(a))
    objects, lines, counts = {}, [], Counter()
    for fn in methods:
        name = fn.m.name
        label = "class." + name
        lines.append(f"# {label}\tpart native field type change arguments...\tdefault cooked changed")
        ask.ask(name)
        for key in wanted[name]:
            field = key.partition("::")[2]
            for path in sorted(pairs[key]):
                found = False
                for part, cls, props in subjects(content, path):
                    if (field, 0) not in props or not (kind := compatible(a, cls, fn.m.kind)):
                        continue
                    found = True
                    try:
                        prop = props[field, 0]
                        change_token, alternate = change(content, pairs, a, fn, key, prop)
                        for target, (_, _, _, leaf, value) in sorted(targets(fn, kind, key, props, a.layouts, a).items()):
                            member = target[1:].removesuffix("#num")
                            typed = prop["type"]
                            if member != field:
                                typed = {"bool": "BoolProperty", "f32": "FloatProperty", "i32": "IntProperty"}[leaf.kind]
                            changed = change_token if target.endswith("#num") else str(int(not value))
                            read = False
                            for values, given in arguments(fn, props):
                                for extra, results, observed in trials(ask, objects, fn, kind, props, key, values, alternate, target):
                                    read |= observed
                                    args = [part or "-", cls, member, typed, changed, *given, *extra]
                                    if any(len(v.split()) != 1 or v.strip() != v for v in args):
                                        raise image.Unanswered("not a single name")
                                    lines.append(f"{label}\t{path}\t{' '.join(args)}\t{' '.join(results)}")
                                    counts["asked"] += 1
                                    if results[1] != results[2]:
                                        lines.append(f"& {label}\t{path}\t{field}")
                                        counts["changed"] += 1
                                        dependencies.discard(path)
                            if not read:
                                raise image.Unanswered("no tested branch read the setting")
                    except FAULTS as e:
                        lines.append(f"! {path}\t{field}: {' '.join(str(e).split())}")
                        counts["open"] += 1
                if not found:
                    lines.append(f"! {path}\t{field}: no matching receiver")
                    counts["open"] += 1
    if not counts["asked"]:
        raise ValueError("no questions")
    print(len(wanted), "methods", dict(counts))
    base = Path(__file__).parent
    files = sorted(cooked.package_file(p).relative_to(cooked.CONTENT.parent.parent).as_posix()
                   for p in dependencies if not (p.startswith("/Game/Mods/") and p.split("/")[3].lower() in cooked.MODS))
    (base / "files/class_queries.txt").write_text("".join(p + "\n" for p in files), newline="\n")
    (base / "answers/class_queries.tsv").write_text("\n".join(lines) + "\n", newline="\n")


def refresh_reason(reason_substr):
    """Re-record only `! <path>` rows in class_queries.tsv matching `reason_substr`."""
    base = Path(__file__).parent
    sheet_path = base / "answers/class_queries.tsv"
    old_lines = sheet_path.read_text().splitlines()
    retry = {}
    cur_label = None
    for idx, row in enumerate(old_lines):
        if row.startswith("# "):
            cur_label = row.partition("\t")[0][2:]
        elif cur_label and row.startswith("! ") and reason_substr in row:
            path, _, rest = row[2:].partition("\t")
            field = rest.partition(":")[0]
            retry.setdefault(cur_label, []).append((idx, path, field))
    if not retry:
        print(f"No `!` rows matching {reason_substr!r} in class_queries.tsv")
        return
    print(f"Refreshing {sum(len(v) for v in retry.values())} rows across {len(retry)} headers in class_queries.tsv", flush=True)
    pairs = packages()
    a = image.Ark()
    program = Program(a)
    inspected = inspect_functions(program, [label.removeprefix("class.") for label in sorted(retry)])
    wanted = {name: {k.partition("::")[2]: k for k in touched(row, a.layouts, pairs)} for name, row in inspected.items() if row.ok}
    content = cooked.Cooked()
    content.read(sorted({path for items in retry.values() for _, path, _ in items}))
    for package in content.packages:
        content.all_here(package)
    text_functions(a)
    a.native_registry = Functions(a)
    engine_calls.name_index(a, "None")
    ask = ClassAsk(Program(a))
    objects, counts, replacements = {}, Counter(), {}
    for fn in methods:
        if not fn:
            continue
        name = fn.m.name
        label = "class." + name
        ask.ask(name)
        for line_idx, path, field in retry[label]:
            key = wanted[name].get(field)
            new_rows = []
            if not key:
                continue
            found = False
            for part, cls, props in subjects(content, path):
                if (field, 0) not in props or not (kind := compatible(a, cls, fn.m.kind)):
                    continue
                found = True
                try:
                    prop = props[field, 0]
                    change_token, alternate = change(content, pairs, a, fn, key, prop)
                    for target, (_, _, _, leaf, value) in sorted(targets(fn, kind, key, props, a.layouts, a).items()):
                        member = target[1:].removesuffix("#num")
                        typed = prop["type"]
                        if member != field:
                            typed = {"bool": "BoolProperty", "f32": "FloatProperty", "i32": "IntProperty"}[leaf.kind]
                        changed = change_token if target.endswith("#num") else str(int(not value))
                        read = False
                        for values, given in arguments(fn, props):
                            for extra, results, observed in trials(ask, objects, fn, kind, props, key, values, alternate, target):
                                read |= observed
                                args = [part or "-", cls, member, typed, changed, *given, *extra]
                                if any(len(v.split()) != 1 or v.strip() != v for v in args):
                                    raise image.Unanswered("not a single name")
                                new_rows.append(f"{label}\t{path}\t{' '.join(args)}\t{' '.join(results)}")
                                counts["asked"] += 1
                                if results[1] != results[2]:
                                    new_rows.append(f"& {label}\t{path}\t{field}")
                                    counts["changed"] += 1
                        if not read:
                            raise image.Unanswered("no tested branch read the setting")
                except FAULTS as e:
                    new_rows.append(f"! {path}\t{field}: {' '.join(str(e).split())}")
                    counts["open"] += 1
            if not found:
                new_rows.append(f"! {path}\t{field}: no matching receiver")
                counts["open"] += 1
            replacements[line_idx] = new_rows
    print(dict(counts), flush=True)
    if not counts["asked"]:
        return
    out_lines = []
    for idx, row in enumerate(old_lines):
        if idx in replacements:
            out_lines.extend(replacements[idx])
        else:
            out_lines.append(row)
    attributed = {line.split("\t")[1] for line in out_lines if line.startswith("& ")}
    files = set((base / "files/class_queries.txt").read_text().splitlines())
    for p, pkg in content.packages.items():
        if pkg is not None and p not in attributed and not (p.startswith("/Game/Mods/") and p.split("/")[3].lower() in cooked.MODS):
            files.add(cooked.package_file(p).relative_to(cooked.CONTENT.parent.parent).as_posix())
    (base / "files/class_queries.txt").write_text("".join(p + "\n" for p in sorted(files)), newline="\n")
    sheet_path.write_text("\n".join(out_lines) + "\n", newline="\n")


if __name__ == "__main__":
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--refresh-reason", help="re-record only `!` rows whose reason contains this substring")
    args = parser.parse_args()
    if args.refresh_reason:
        refresh_reason(args.refresh_reason)
    else:
        record()

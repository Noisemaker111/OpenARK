"""Ask scalar class methods about every listed package, without reading product verdicts."""
from collections import Counter, defaultdict
from itertools import product
from pathlib import Path
import re
import struct

import cooked
import engine_calls
from native_blood import Made, Program, ROOT, Reader, image
from native_questions import Ask, FAULTS
from native_registry import Functions
from registry import text_functions
from server_queries import queries
from setting_questions import ask_one, compatible, subjects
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
    """The cooked state first. Try each other direct input separately to open a closed branch."""
    yield None, []
    for leaf in sorted(fn.touched["this"], key=lambda item: item.at):
        name = leaf.paths[0].removeprefix(".")
        if name == field:
            continue
        for value, text in enumerate({"bool": ("F", "T"), "i32": ("i0", "i1"), "f32": ("f00000000", "f3f800000")}[leaf.kind]):
            yield (name, value), [name + "=" + text]


def trials(ask, objects, fn, kind, props, key, values):
    field = key.partition("::")[2]
    read = False
    for state, extra in contexts(fn, field):
        rows = list(ask_one(ask, objects, fn, kind, props, key, values, state, include_unread=True))
        if len(rows) != 1 or rows[0][0] != "." + field:
            raise image.Unanswered("not a direct class setting")
        _, samples, why = rows[0]
        if samples is None:
            raise image.Unanswered(why)
        read |= why != "unread"
        results = [scalar(effect) for _, effect in samples]
        yield extra, results
        if results[1] != results[2]:
            return
    if not read:
        raise image.Unanswered("no tested branch read the setting")


def record():
    pairs = packages()
    a = image.Ark()
    program = Program(a)
    made = Made(Reader(program))
    for name in sorted(queries(program, pairs, expanded=True)):
        made.add(name)
    if made.why or not made.functions:
        raise ValueError("could not reproduce the translated methods")
    wanted = {fn.m.name: sorted(touched(fn, a.layouts, pairs)) for fn in made.functions}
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
    ask = Ask(Program(a))
    objects, lines, counts = {}, [], Counter()
    for fn in made.functions:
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
                        for values, given in arguments(fn, props):
                            for extra, results in trials(ask, objects, fn, kind, props, key, values):
                                prop = props[field, 0]
                                args = [part or "-", cls, field, prop["type"], str(int(not prop["value"])), *given, *extra]
                                if any(len(v.split()) != 1 or v.strip() != v for v in args):
                                    raise image.Unanswered("not a single name")
                                lines.append(f"{label}\t{path}\t{' '.join(args)}\t{' '.join(results)}")
                                counts["asked"] += 1
                                if results[1] != results[2]:
                                    lines.append(f"& {label}\t{path}\t{field}")
                                    counts["changed"] += 1
                                    dependencies.discard(path)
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
    files = sorted(str(cooked.package_file(p).relative_to(cooked.CONTENT.parent.parent))
                   for p in dependencies if not (p.startswith("/Game/Mods/") and p.split("/")[3].lower() in cooked.MODS))
    (base / "files/class_queries.txt").write_text("".join(p + "\n" for p in files))
    (base / "answers/class_queries.tsv").write_text("\n".join(lines) + "\n")


if __name__ == "__main__":
    record()

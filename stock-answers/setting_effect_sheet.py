"""Ask every server method binding for its default, cooked and changed effects."""
from collections import Counter
import io
from pathlib import Path

import cooked
import engine_calls
from class_query_sheet import packages
from native_blood import Made, Program, Reader, Unread, image
from native_questions import Ask, FAULTS
from native_registry import Functions
from registry import text_functions
from server_blood import targets as actions
from server_class_methods import inputs
from setting_questions import ask_one, compatible, subjects, targets
from setting_readers import touched
from setting_sites import direct


def bindings(program, pairs):
    """Discover loaded members from the symbols and code, without consulting a verdict."""
    made = Made(Reader(program))
    reserved = actions(program)
    names = [n for n, _ in direct(program, pairs, io.StringIO()) if "#" not in n and n not in reserved]
    cache = Unread()
    cache.find(made, names)
    for i, name in enumerate(names):
        if not i % 150:
            made.reader.bodies.clear()
        if cache.known.get(name) or not (fn := made.add(name)):
            continue
        bound = dict(inputs(fn, pairs))
        keys = sorted(k for k in touched(fn, program.a.layouts, pairs) if k.partition("::")[2] in bound)
        if keys:
            yield fn, bound, keys


def token(text):
    if not text or any(c in text for c in "\r\n\t"):
        raise ValueError("invalid frame")
    return text.replace("%", "%25").replace(" ", "%20")


def state(frame, bound):
    """Omit all scalar class settings. The server must load them independently."""
    return token("|".join(p for p in frame.split("|")
                          if not (p.startswith(".") and p[1:].partition("=")[0] in bound)))


def trial(ask, objects, fn, bound, kind, props, key):
    field = key.partition("::")[2]
    target = "." + field
    # In particular a cooked enum label for numeric zero must change to one.
    value = targets(fn, kind, key, props, ask.a.layouts, ask.a)[target][-1]
    rows = list(ask_one(ask, objects, fn, kind, props, key, selected=target))
    if len(rows) != 1 or rows[0][0] != target:
        raise image.Unanswered("expected one scalar receiver member")
    _, samples, why = rows[0]
    if not samples:
        raise image.Unanswered(why)
    frames = [state(frame, bound) for frame, _ in samples]
    effects = [token(effect) for _, effect in samples]
    return str(int(not value)), [frames[0], *["=" if s == frames[0] else s for s in frames[1:]]], effects


def record():
    pairs = packages()
    a = image.Ark()
    methods = list(bindings(Program(a), pairs))
    print(len(methods), "methods", flush=True)
    content = cooked.Cooked()
    content.read(sorted({p for _, _, keys in methods for key in keys for p in pairs[key]}))
    dependencies = set(content.packages)
    text_functions(a)
    a.native_registry = Functions(a)
    engine_calls.name_index(a, "None")
    ask = Ask(Program(a))
    objects, lines, counts = {}, [], Counter()
    for fn, bound, keys in methods:
        name = fn.m.name
        try:
            ask.ask(name)
        except FAULTS as e:
            print(name, str(e)[:140])
            counts["unavailable"] += 1
            continue
        for key in keys:
            field = key.partition("::")[2]
            label = f"class.effect.{name}.{field}"
            lines.append(f"# {label}\tpart native field type change frames...\tdefault cooked changed")
            for path in sorted(pairs[key]):
                try:
                    found = False
                    for part, cls, props in subjects(content, path):
                        if (field, 0) not in props or not (kind := compatible(a, cls, fn.m.kind)):
                            continue
                        found = True
                        change, frames, effects = trial(ask, objects, fn, bound, kind, props, key)
                        args = [token(part or "-"), cls, field, bound[field], change, *frames]
                        lines.append(f"{label}\t{path}\t{' '.join(args)}\t{' '.join(effects)}")
                        counts["asked"] += 1
                        if effects[1] != effects[2]:
                            lines.append(f"& {label}\t{path}\t{field}")
                            counts["changed"] += 1
                            dependencies.discard(path)
                    if not found:
                        raise image.Unanswered("no matching receiver")
                except FAULTS as e:
                    lines.append(f"! {path}\t{field}: {' '.join(str(e).split())}")
                    counts["open"] += 1
    if not counts["changed"]:
        raise ValueError("no setting effects")
    print(dict(counts))
    base = Path(__file__).parent
    files = sorted(str(cooked.package_file(p).relative_to(cooked.CONTENT.parent.parent))
                   for p in dependencies if content.packages[p] is not None and
                   not (p.startswith("/Game/Mods/") and p.split("/")[3].lower() in cooked.MODS))
    (base / "files/setting_effects.txt").write_text("".join(p + "\n" for p in files))
    (base / "answers/setting_effects.tsv").write_text("\n".join(lines) + "\n")


if __name__ == "__main__":
    record()

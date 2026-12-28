"""What becomes of a screen when ARK's own functions change one of its elements, and what those functions say of it.

Every function of the client's list that a screen's element has (`UWidget::SetRenderAngle`, `USizeBox::ClearWidthOverride`) and
whose inputs are plain values is called on elements of cooked screens that stand, with values made for the kinds of its inputs.
What ARK then paints is the answer (`screen_questions.py` says how a screen is told), or the value the function gives back.
Nobody lists a function here: they are read from the list and from the program's own symbols.
"""
import json
import multiprocessing
import re
import struct
import subprocess
import sys
import time
from pathlib import Path

import screen_questions as q

try:
    from ask import family
except ImportError:
    def family(_):
        return lambda f: f

# What each kind of input is asked with, by the letters the compiler writes for it.
NUMBERS = {"_N": [(0,), (1,)], "M": [(0.0,), (37.5,), (-12.0,), (0.25,)], "H": [(0,), (1,), (2,)],
           "UFVector2D@@": [(0.0, 0.0), (13.5, -7.0), (0.5, 2.0)], "AEBUFVector2D@@": [(0.0, 0.0), (13.5, -7.0), (0.5, 2.0)],
           "UFLinearColor@@": [(0.1, 0.5, 0.9, 0.4), (1.0, 1.0, 1.0, 1.0)], "AEBUFLinearColor@@": [(0.1, 0.5, 0.9, 0.4), (1.0, 1.0, 1.0, 1.0)],
           "UFMargin@@": [(3.0, 5.0, 7.0, 11.0), (0.0, 0.0, 0.0, 0.0)], "AEBUFMargin@@": [(3.0, 5.0, 7.0, 11.0), (0.0, 0.0, 0.0, 0.0)],
           "UFSlateColor@@": [(0.1, 0.5, 0.9, 0.4), (1.0, 1.0, 1.0, 1.0)],
           "UFAnchors@@": [(0.0, 0.0, 1.0, 1.0), (0.5, 0.5, 0.5, 0.5)],
           "W4EHorizontalAlignment@@": [(0,), (1,), (2,), (3,)], "W4EVerticalAlignment@@": [(0,), (1,), (2,), (3,)],
           "W4Type@ESlateVisibility@@": [(k,) for k in range(5)], "W4Type@ETextJustify@@": [(0,), (1,), (2,)],
           "W4Type@ESlateCheckBoxState@@": [(0,), (1,), (2,)]}
NUMBERS |= {f"V?$TEnumAsByte@{k}@@": v for k, v in NUMBERS.items() if k.startswith("W4")}
TEXTS = ["Rex", "", "Two words"]
WORDS = ("VFText@@", "AEBVFText@@", "VFString@@", "AEBVFString@@")
# What it gives back, and how many numbers that is.
GIVES = {"X": 0, "_N": 1, "M": 1, "H": 1, "?AUFVector2D@@": 2, "?AUFLinearColor@@": 4, "?AUFAnchors@@": 4, "?AUFMargin@@": 4,
         "?AV?$TEnumAsByte@W4Type@ESlateVisibility@@@@": 1, "?AVFText@@": 1, "?AVFString@@": 1}


def signature(mangled):
    """What a function takes and gives, or nothing when one of them is no plain value: `QEAA` or `UEBA`, then what it gives, then
    what it takes."""
    m = re.search(r"@@([A-Z])E([AB])A(.*)Z$", mangled or "")
    if not m or m[1] in "SCK":
        return None
    rest = m[3]
    gives = next((g for g in sorted(GIVES, key=len, reverse=True) if rest.startswith(g)), None)
    if gives is None:
        return None
    rest, takes = rest[len(gives):], []
    while rest and rest not in ("X", "@"):
        kind = next((k for k in sorted([*NUMBERS, *WORDS], key=len, reverse=True) if rest.startswith(k)), None)
        if kind is None:
            return None
        takes.append(kind)
        rest = rest[len(kind):]
    return takes, gives


def parents(ark, kind):
    out = [kind]
    while ark.layouts.known(kind) and ark.layouts.of(kind)[2]:
        kind = re.sub(r"^(class|struct) ", "", ark.layouts.of(kind)[2][0][1])
        out.append(kind)
    return out


def functions(ark):
    """`{class: [(function, address, what it takes, what it gives)]}` of the list's functions with plain values."""
    out = {}
    names = sorted({r.split("\t")[1] for r in (q.ROOT / "ark-client-list/stock.tsv").read_text().splitlines() if r.split("\t")[0] in ("screen", "widget", "HUD", "shared") and "\tU" in r})
    for name in names:
        kind, _, what = name.partition("::")
        # What any object of the engine has says nothing of a screen.
        if kind.startswith("UObject"):
            continue
        # What runs by itself while a screen is made and thrown away is asked by the screens.
        if re.match(r"(U\w+|SynchronizeProperties|ReleaseSlateResources|PostInitProperties|PostLoad|BeginDestroy|Modify)$", what):
            continue
        for rva, _, which, mangled in ark.by_name.get(name, ()):
            read = signature(mangled) if which == "func" else None
            if read:
                out.setdefault(kind, []).append((name, rva, *read))
                break
    return out


def give(ark, kind, value):
    """An input as the program takes it."""
    if kind in WORDS:
        raw = (value + "\0").encode("utf-16-le")
        letters, string = ark.alloc(len(raw), note="text"), ark.alloc(16, "FString")
        ark.write(letters, raw)
        ark.write(string, struct.pack("<Qii", letters, len(raw) // 2, len(raw) // 2))
        if "FText" not in kind:
            return string
        text = ark.alloc(ark.layouts.size("FText"), "FText")
        ark.call("FText::FromString", text, string)
        return text
    if kind == "UFVector2D@@":
        return struct.unpack("<Q", struct.pack("<2f", *value))[0]
    if "TEnumAsByte" in kind:
        at = ark.alloc(1, note="a value")
        ark.write(at, bytes(value))
        return at
    if len(value) == 1:
        return value[0]
    raw = struct.pack(f"<{len(value)}f", *value)
    if "FSlateColor" in kind:
        at = ark.alloc(ark.layouts.size("FSlateColor"), "FSlateColor")
        ark.write(at + ark.layouts.field("FSlateColor", "SpecifiedColor")[0], raw)
        return at
    at = ark.alloc(len(raw), note="a value")
    ark.write(at, raw)
    return at


def taken(ark, gives, at, obj, args):
    """Calls the function and reads what it gives back."""
    where = q.PLACED.engine.BASE + at if hasattr(q.PLACED.engine, "BASE") else 0x140000000 + at
    if gives in ("X", "_N", "M", "H"):
        said = ark.call(where, obj, *args, returns="float" if gives == "M" else "int")
        return [] if gives == "X" else [said & 1] if gives == "_N" else [float(said)] if gives == "M" else [struct.unpack("<i", struct.pack("<I", said & 0xFFFFFFFF))[0]]
    out = ark.alloc(32, note="what it gives back")
    ark.call(where, obj, out, *args)
    if "TEnumAsByte" in gives:
        return [ark.read(out, 1)[0]]
    if "FText" in gives:
        text = ark.alloc(16, "FString")
        out = ark.call("FText::ToString", out)
        return [q.number_of(ark.wide(ark.u64(out)) if ark.i32(out + 8) else "")]
    if "FString" in gives:
        return [q.number_of(ark.wide(ark.u64(out)) if ark.i32(out + 8) else "")]
    return list(struct.unpack(f"<{GIVES[gives]}f", ark.read(out, 4 * GIVES[gives])))


def one(job):
    """`(function, screen, element, inputs)`"""
    name, rva, takes, gives, package, element, inputs = job
    ark, said, after, began = q.ARK, [], [], time.time()

    def change(s):
        obj = s.made[int(element.split("#")[1])]
        said.extend(taken(ark, gives, rva, obj, [give(ark, k, v) for k, v in zip(takes, inputs)]))
        after.extend((f, *rest) for f, _, _, *rest in says(s, package, element))
    try:
        found, _ = q.drawn(ark, q.PLACED, SCREENS[package], q.CLASSES, b"\x5a", change)
        return job, {"drawn": found, "said": said, "after": after}, time.time() - began
    except Exception as e:  # noqa: BLE001 - written down with its reason
        return job, {"stopped": str(e)[:300]}, time.time() - began


def says(s, package, only=None):
    """What every function that only answers says of the elements of a screen: `(function, screen, element, answer)`."""
    ark, out = q.ARK, []
    for element, kind in elements(ark, SCREENS[package]):
        if only and element != only:
            continue
        for owner in parents(ark, kind):
            for name, rva, takes, gives in KNOWN.get(owner, ()):
                if takes or gives == "X":
                    continue
                try:
                    said = taken(ark, gives, rva, s.made[int(element.split("#")[1])], [])
                except Exception as e:  # noqa: BLE001 - written down with its reason
                    said = str(e)[:200]
                out.append((name, package, element, said))
    return out


def all_said(package):
    out, began = [], time.time()
    try:
        q.drawn(q.ARK, q.PLACED, SCREENS[package], q.CLASSES, b"\x5a", lambda s: out.extend(says(s, package)))
    except Exception as e:  # noqa: BLE001
        out.append((None, package, None, str(e)[:200]))
    return package, out, time.time() - began


def elements(ark, screen):
    """The elements of a screen that stand on it: `(name#number, class)`."""
    from collections import deque
    objects, out, left = screen["objects"], [], deque([screen["root"]])
    while left:
        at = left.popleft()
        o = objects.get(str(at))
        if not o or o["kind"].endswith("_C"):
            continue
        out.append((f"{o['name']}#{at}", "U" + o["kind"]))
        for slot in o["values"].get("Slots", []):
            s = objects.get(str(slot.get("at")))
            if s:
                out.append((f"{o['name']}.{s['name']}#{slot['at']}", "U" + s["kind"]))
                left.append((s["values"].get("Content") or {}).get("at"))
    return out


def cross(kinds):
    """Every value of the first input with the values of the others, one after the other."""
    lists = [TEXTS if k in WORDS else NUMBERS[k] for k in kinds]
    most = max(map(len, lists), default=1)
    return [tuple(v[k % len(v)] for v in lists) for k in range(most)]


def questions(ark, rows):
    """Each function on elements of two screens; `rows` is how many things each screen that ours draws the same has on it."""
    known, asked = {k: [f for f in v if f[2] or f[3] == "X"] for k, v in KNOWN.items()}, {}
    for package in sorted(rows, key=lambda p: (rows[p], p)):
        for element, kind in elements(ark, SCREENS[package]):
            for owner in parents(ark, kind):
                for f in known.get(owner, ()):
                    places = asked.setdefault(f[0], (f, []))[1]
                    if len(places) < 3 and all(p != package for p, *_ in places):
                        places.append((package, element))
    return [(*f, *place, inputs) for f, places in asked.values() for place in places for inputs in cross(f[2])]


if __name__ == "__main__":
    import reached
    out = Path(sys.argv[1])
    q.PLACED = q.load_placed()
    packages = q.cooked_screens()
    keep = Path("/var/tmp/stock-answers/screen-objects.json")
    objects = json.loads(keep.read_text())
    SCREENS = {p: objects[q.file_of(p)] for p in packages}
    q.CLASSES = {p.rsplit("/", 1)[1] + "_C": s for p, s in SCREENS.items()}
    q.ARK = q.prepare(q.PLACED, SCREENS)
    good, told = reached.same_screens(), reached.answers()
    KNOWN = functions(q.ARK)
    if len(sys.argv) > 2 and sys.argv[2] == "say":
        left, some, seen = {p for p in good if 4 <= len(told[p]) <= 60}, [], {}
        # The screens with the most kinds of elements seen on fewer than three before.
        while left and len(some) < 24:
            kinds = {p: {k for _, k in elements(q.ARK, SCREENS[p])} for p in left}
            best = max(sorted(left), key=lambda p: (sum(seen.get(k, 0) < 3 for k in kinds[p]), -len(told[p])))
            left.discard(best)
            some.append(best)
            for k in kinds[best]:
                seen[k] = seen.get(k, 0) + 1
        with multiprocessing.get_context("fork").Pool(2, maxtasksperchild=1) as pool, out.open("w") as f:
            for r in pool.imap_unordered(all_said, some):
                print(json.dumps(r), file=f, flush=True)
        sys.exit()
    jobs = questions(q.ARK, {p: len(told[p]) for p in good if 4 <= len(told[p]) <= 40})
    jobs = [j for j in jobs if len(sys.argv) < 3 or re.search(sys.argv[2], j[0])]
    done = {json.dumps(json.loads(line)[0]) for line in out.read_text().splitlines()} if out.exists() else set()
    jobs = [j for j in jobs if json.dumps(j) not in done]
    print(len(jobs), "to ask of", len({j[0] for j in jobs}), "functions", flush=True)
    with multiprocessing.get_context("fork").Pool(2, maxtasksperchild=1) as pool, out.open("a") as f:
        for r in pool.imap_unordered(one, jobs):
            print(json.dumps(r), file=f, flush=True)

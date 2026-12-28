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


def places(ark, rows):
    """Where each function that changes something can be asked, the screens with the fewest things first: `{function: (function,
    [(screen, element)])}`. `rows` is how many things each screen that ours draws the same has on it. What holds a whole screen is
    placed by whoever shows it, so it is not asked."""
    out = {}
    for package in sorted(rows, key=lambda p: (rows[p], p)):
        for element, kind in elements(ark, SCREENS[package]):
            if element.endswith(f"#{SCREENS[package]['root']}"):
                continue
            for owner in parents(ark, kind):
                for f in KNOWN.get(owner, ()):
                    if f[2] or f[3] == "X":
                        out.setdefault(f[0], (f, []))[1].append((package, element))
    return out


def next_questions(where, tried):
    """A function is asked on one element after the other until it moved something on two of them, or on none of eight. The next
    one is on another screen, or where all were, on the one with the fewest things."""
    jobs = []
    for name, (f, candidates) in where.items():
        asked = {}
        for place, moved in tried.get(name, ()):
            asked[place] = asked.get(place, False) or moved
        # What was stopped in the middle of an element goes on there: what is asked already is left out by whoever calls this.
        if sum(asked.values()) >= 2 or len(asked) >= 8:
            continue
        screens = {p for p, _ in asked}
        left = [c for c in candidates if c not in asked]
        if left:
            place = next((c for c in left if c[0] not in screens), left[0])
            jobs += [(*f, *place, inputs) for inputs in cross(f[2])]
    return jobs


def write(changes, says_file):
    """answers/changes.tsv. What changes nothing on any screen was not asked, and neither was what always says the same."""
    import reached
    objects = json.loads(Path("/var/tmp/stock-answers/screen-objects.json").read_text())
    before = reached.answers()

    def node(package, element):
        """The number of the element in its file; of a place, that of the element in it."""
        at = element.split("#")[1]
        o = objects[q.file_of(package)]["objects"]
        return str(o[at]["values"]["Content"]["at"]) if "." in element.split("#")[0] and "Content" in o[at]["values"] else at
    done, said = {}, {}
    for job, answer, _ in reached.lines_of(changes):
        name, _, takes, gives, package, element, inputs = job
        if "stopped" in answer:
            continue
        words = [v for k, v in zip(takes, inputs) if k in WORDS]
        numbers = [float(x) for k, v in zip(takes, inputs) if k not in WORDS for x in v]
        rows = [" ".join(map(q.number_text, r)) for r in q.told(answer["drawn"])]
        subject = " ".join([package, node(package, element)]) + "".join(f"|{w}" for w in words)
        entry = done.setdefault(name, {"moves": False, "asks": []})
        moved = rows != before[package]
        entry["moves"] |= moved
        entry["asks"].append((subject, numbers, moved, rows))
        for f, value in answer["after"]:
            if isinstance(value, list):
                said.setdefault(f, []).append((" ".join([subject.split("|")[0], name, *map(repr, numbers)]) + "".join(f"|{w}" for w in words), value))
    for package, all_of_it, _ in reached.lines_of(says_file):
        for f, _, element, value in all_of_it:
            if f and isinstance(value, list):
                said.setdefault(f, []).insert(0, (" ".join([package, node(package, element)]), value))
    out = []
    for name, e in sorted(done.items()):
        if not e["moves"]:
            print("moves nothing:", name)
            continue
        count = max(len(n) for _, n, *_ in e["asks"])
        # The elements it moved something on, and one it moved nothing on.
        moved = {s.split("|")[0] for s, _, m, _ in e["asks"] if m}
        still = [s.split("|")[0] for s, *_ in e["asks"] if s.split("|")[0] not in moved][:1]
        out.append(f"# {name}\t{' '.join([f'input{k + 1}' for k in range(count)] + ['number'])}\t{q.TOLD}")
        for subject, numbers, _, rows in e["asks"]:
            if subject.split("|")[0] not in moved | set(still):
                continue
            out += ["\t".join((name, subject, " ".join(map(q.number_text, [*numbers, k])), row)) for k, row in enumerate(rows)]
    # Only ARK's editor changes these: they are asked with the functions that only read a field (`native-leaves.tsv`).
    said.pop("UWidget::IsDesignTime", None)
    for name, asks in sorted(said.items()):
        if len({str(v) for _, v in asks}) < 2:
            print("says one thing:", name, asks[0][1])
            continue
        out.append(f"# {name}\tof\t{' '.join(f'said{k + 1}' for k in range(len(asks[0][1])))}")
        # Every answer there is, each from the first few elements that gave it, and the first hundred of all.
        times, kept = {}, []
        for k, (subject, value) in enumerate(asks):
            times[str(value)] = times.get(str(value), 0) + 1
            if times[str(value)] <= 5 and len(times) <= 60 or k < 100:
                kept.append((subject, value))
        # What a function changed is said by another: asked on one element with two inputs, it says two things.
        shown, by = [], {}
        for subject, value in asks:
            words = subject.split("|")[0].split(" ")
            if len(words) > 2:
                by.setdefault(words[2], {}).setdefault(" ".join(words[:2]), []).append((subject, value))
        for setter, on in sorted(by.items()):
            for element in [e for e, said_there in on.items() if len({str(v) for _, v in said_there}) > 1][:2]:
                kept += on[element]
                shown += [f"%= {name}\t{subject}\t{setter}" for subject, _ in on[element]]
        # After what changed nothing it only says what it said before.
        changed = {setter for setter in by if done[setter]["moves"]} | {line.split("\t")[2] for line in shown}
        kept = [(s, v) for s, v in kept if len(s.split("|")[0].split(" ")) == 2 or s.split("|")[0].split(" ")[2] in changed]
        out += ["\t".join((name, subject, "0", " ".join(map(q.number_text, value)))) for subject, value in dict((s, v) for s, v in kept).items()]
        out += shown
    (q.HERE / "answers/changes.tsv").write_text("\n".join(out) + "\n")
    print(len(out), "lines")


if __name__ == "__main__":
    import reached
    if sys.argv[1] == "write":
        write(Path(sys.argv[2]), Path(sys.argv[3]))
        sys.exit()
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
    where = places(q.ARK, {p: len(told[p]) for p in good if 4 <= len(told[p]) <= 40})
    where = {n: w for n, w in where.items() if len(sys.argv) < 3 or re.search(sys.argv[2], n)}
    done, tried = set(), {}

    def took(job, answer):
        done.add(json.dumps(job))
        moved = "stopped" not in answer and [" ".join(map(q.number_text, r)) for r in q.told(answer["drawn"])] != told[job[4]]
        tried.setdefault(job[0], []).append(((job[4], job[5]), moved))
    for job, answer, _ in reached.lines_of(out):
        took(job, answer)
    with out.open("a") as f:
        while jobs := [j for j in next_questions(where, tried) if json.dumps(j) not in done]:
            print(len(jobs), "to ask of", len({j[0] for j in jobs}), "functions", flush=True)
            with multiprocessing.get_context("fork").Pool(2, maxtasksperchild=1) as pool:
                for r in pool.imap_unordered(one, jobs):
                    r = json.loads(json.dumps(r))
                    print(json.dumps(r), file=f, flush=True)
                    took(r[0], r[1])

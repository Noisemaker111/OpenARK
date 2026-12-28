"""Which of ARK's functions the answers about its screens hang on.

    python client-answers/reached.py ran <out.jsonl> [<part of a screen's name>]       every function of the client's list that runs while a screen is made and painted
    python client-answers/reached.py without <ran.jsonl> <out.jsonl>      paints a screen again with each of them made to do nothing
    python client-answers/reached.py write <ran.jsonl> <out.jsonl>        writes them down in answers/screens.tsv

    python client-answers/reached.py ran-mouse|without-mouse|write-mouse … <mouse.jsonl>      the same while the mouse goes over it, in answers/mouse.tsv

Each goes on where it was stopped.

A function that can do nothing without a single number changing was not asked, whatever ran it. Nor is one without which ARK's code
only stops: that says it is needed, not that what it says matters.
"""
import json
import multiprocessing
import os
import re
import sys
import time
from pathlib import Path

import screen_questions as q

BASE = 0x140000000
# What does nothing answers nothing (`xor eax, eax; ret`), or gives back the place a value was to be put in, or the thing it was
# asked of (`mov rax, rdx; ret`, `mov rax, rcx; ret`): what the caller goes on with has to be there.
NOTHING = [b"\x31\xc0\xc3", b"\x48\x89\xd0\xc3", b"\x48\x89\xc8\xc3"]


def listed():
    """Every function on the client's list, by its name there."""
    rows = [line.split("\t") for line in (q.ROOT / "ark-client-list/stock.tsv").read_text().splitlines() if not line.startswith("#")]
    return {r[1] for r in rows if "::" in r[1] and not r[1].startswith("/")}


def places(ark):
    """Where each of them starts, but those that are answered here instead of run."""
    out, at = {}, {}
    # Functions made of the same instructions are one in the program: nobody can say which of them ran.
    for name, found in ark.by_name.items():
        for rva, _, kind, _ in found:
            if kind == "func":
                at.setdefault(rva, set()).add(name)
    for name in listed():
        if name in ark.handlers:
            continue
        for rva, size, kind, _ in ark.by_name.get(name, ()):
            # The first bytes of one that is answered here jump away.
            if kind == "func" and size >= 4 and len(at[rva]) == 1 and not any(rva == at for at, _ in ark.first_bytes.values()):
                out.setdefault(rva, []).append(name)
    return out


def asked_of(package):
    """What ARK says of a screen, as it stands or with the mouse over it."""
    if MOUSE:
        _, said, _ = pointer.session(package)
        if "stopped" in said:
            raise q.PLACED.Unanswered(said["stopped"])
        return json.loads(json.dumps([said["places"], said["steps"]]))
    found, _ = q.drawn(q.ARK, q.PLACED, SCREENS[package], q.CLASSES, b"")
    return [" ".join(map(q.number_text, row)) for row in q.told(json.loads(json.dumps(found)))]


def ran(package):
    import unicorn as U
    ark, seen = q.ARK, set()
    ark.uc.ctl_flush_tb()
    for rva in PLACES:
        ark.uc.hook_add(U.UC_HOOK_CODE, lambda uc, at, size, _: seen.add(at - BASE), begin=BASE + rva, end=BASE + rva)
    began = time.time()
    try:
        asked_of(package)
    except (q.PLACED.Unanswered, KeyError, RecursionError) as e:
        return package, None, str(e)[:200], time.time() - began
    return package, sorted(n for rva in seen for n in PLACES[rva]), "", time.time() - began


def without(job):
    """Whether what ARK draws of a screen is the same when one function does nothing."""
    name, package, how = job
    ark, began = q.ARK, time.time()
    for rva, names in PLACES.items():
        if name in names:
            ark.uc.mem_write(BASE + rva, NOTHING[how])
    ark.uc.ctl_flush_tb()
    try:
        said = "same" if asked_of(package) == ANSWERS[package] else "other"
    except Exception as e:  # noqa: BLE001 - whatever stops it, ARK's own paints this screen
        said = "none: " + str(e)[:120]
    return name, package, how, said, time.time() - began


def answers():
    """What is written down of each screen, a line for each thing on it."""
    out = {}
    for line in SHEET.read_text().splitlines():
        cells = line.split("\t")
        if len(cells) == 4 and cells[0] == q.PAINT:
            out.setdefault(cells[1], []).append(cells[3])
    return out


def lines_of(path):
    return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []


def same_screens():
    """The screens ours draws the same, by the last `tools/client-answers.sh SWidget::Paint`."""
    wrong = {line.split("\t")[0] for line in Path("/var/tmp/client-answers-lists/SWidget.Paint.tsv").read_text().splitlines()}
    return set(answers()) - wrong


def write_mouse(ran_file, without_file):
    """The same for what only shows when the mouse is there. A function counts with the presses of the screens it ran in."""
    sheet = q.HERE / "answers/mouse.tsv"
    lines = [line for line in sheet.read_text().splitlines() if not line.startswith("%= ")]
    subjects = {}
    for line in lines:
        cells = line.split("\t")
        if cells[0] == MOUSE_STEP:
            subjects[cells[1].split(" ")[0]] = cells[1]
    asked = {name for name, _, _, said, _ in lines_of(without_file) if said == "other"}
    rows = [f"%= {MOUSE_STEP}\t{subjects[package]}\t{' '.join(mine)}" for package, names, _, _ in sorted(lines_of(ran_file))
            if package in subjects and (mine := [n for n in names or () if n in asked and " " not in n])]
    sheet.write_text("\n".join(lines + rows) + "\n")
    print(f"{len(asked)} functions asked on {len(rows)} screens")


def known():
    """The functions another answer already hangs on."""
    out = set()
    for sheet in (q.HERE / "answers").glob("*.tsv"):
        for line in sheet.read_text().splitlines():
            if line.startswith("%= "):
                out.update(line.split("\t")[2].split(" "))
            elif line.startswith("# "):
                out.add(line[2:].split("\t")[0])
    return out


def write(ran_file, without_file):
    """A function some screen is drawn otherwise without: with every screen it runs in that ours draws the same. When one of them
    is drawn otherwise one day, the function is not proven any more."""
    asked = {name for name, _, _, said, _ in lines_of(without_file) if said == "other"}
    good, rows = same_screens(), []
    for package, names, _, _ in sorted(lines_of(ran_file)):
        mine = [n for n in names or () if n in asked and " " not in n]
        if package in good and mine:
            rows.append(f"%= {q.PAINT}\t{package}\t{' '.join(mine)}")
    kept = [line for line in SHEET.read_text().splitlines() if not (line.startswith("%= ") and "::" in line.split("\t")[2])]
    SHEET.write_text("\n".join(kept + rows) + "\n")
    print(f"{len(asked)} functions asked on {len(rows)} screens")


SHEET = q.HERE / "answers/screens.tsv"
MOUSE_STEP = "FSlateApplication::OnMouseUp"

if __name__ == "__main__":
    mode, _, way = sys.argv[1].partition("-")
    MOUSE = way == "mouse"
    if mode == "write" and MOUSE:
        write_mouse(Path(sys.argv[2]), Path(sys.argv[3]))
        sys.exit()
    if mode == "write":
        write(Path(sys.argv[2]), Path(sys.argv[3]))
        sys.exit()
    q.PLACED = q.load_placed()
    packages = q.cooked_screens()
    keep = Path("/var/tmp/stock-answers/screen-objects.json")
    if not keep.exists():
        keep.write_text(json.dumps(q.objects_of(packages)))
    objects = json.loads(keep.read_text())
    SCREENS = {p: objects[q.file_of(p)] for p in packages}
    q.CLASSES = {p.rsplit("/", 1)[1] + "_C": s for p, s in SCREENS.items()}
    q.ARK = q.prepare(q.PLACED, SCREENS, mouse=MOUSE)
    if MOUSE:
        import pointer_questions as pointer
        pointer.SCREENS, pointer.APP = SCREENS, pointer.application(q.ARK)
    PLACES = places(q.ARK)
    fork = multiprocessing.get_context("fork")
    if mode == "ran":
        out = Path(sys.argv[2])
        done = {json.loads(line)[0] for line in out.read_text().splitlines()} if out.exists() else set()
        jobs = sorted((p for p in packages if p not in done and (len(sys.argv) < 4 or re.search(sys.argv[3], p))), key=lambda p: len(SCREENS[p]["objects"]))
        with fork.Pool(2, maxtasksperchild=1) as pool, out.open("a") as f:
            for r in pool.imap_unordered(ran, jobs):
                print(json.dumps(r), file=f, flush=True)
    else:
        if MOUSE:
            ANSWERS = {p: [said["places"], said["steps"]] for p, said, _ in lines_of(Path(sys.argv[4])) if said.get("steps")}
            before, good = known(), {line.split("\t")[1].split(" ")[0] for line in (q.HERE / "answers/mouse.tsv").read_text().splitlines() if line.startswith(MOUSE_STEP + "\t")}
        else:
            # On one with hardly a thing on it hardly a function can show.
            ANSWERS, before = answers(), set()
            good = {p for p in same_screens() if len(ANSWERS[p]) >= 5}
        took, runs = {}, {}
        for package, names, _, seconds in lines_of(Path(sys.argv[2])):
            took[package] = seconds
            for name in names or ():
                if package in good and name not in before:
                    runs.setdefault(name, []).append(package)
        out = Path(sys.argv[3])
        tried = {}
        for name, package, how, said, _ in lines_of(out):
            tried.setdefault(name, []).append((package, how, said))

        def next_ask(name):
            """The quickest screen first. One that shows nothing there gets a middling one and a large one."""
            before, where = tried.get(name, []), sorted(runs[name], key=took.get)
            if any(said == "other" for *_, said in before):
                return None
            if before and before[-1][2] != "same":
                package, how, _ = before[-1]
                return (package, how + 1) if how + 1 < len(NOTHING) else None
            seen = [p for p, _, said in before if said == "same"]
            left = [p for p in where if p not in seen]
            if not left or len(seen) > 2:
                return None
            return left[0 if not seen else len(left) // 2 if len(seen) == 1 else -1], before[-1][1] if before else 0
        with out.open("a") as f:
            while jobs := [(name, *ask) for name in runs if (ask := next_ask(name))]:
                jobs.sort(key=lambda j: took[j[1]])
                print(len(jobs), "to ask", flush=True)
                with fork.Pool(2, maxtasksperchild=1) as pool:
                    for r in pool.imap_unordered(without, jobs):
                        print(json.dumps(r), file=f, flush=True)
                        tried.setdefault(r[0], []).append(r[1:4])

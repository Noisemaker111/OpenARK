"""Which entries of the client's list no player's game can ever run.

    python stock-answers/client_reach.py <decompiled client folder> <calls> <marks>

Walks ARK's client from where the program, its data and its scripts start a function, along every call `server_calls.py` finds
in it (kept in <calls>), and stops at what `ark-client-list/stock.tsv` already leaves out: the editor, phones, developers' views.
What it never comes to goes to `ark-client-list/unreached.tsv`, and `blood run ark-client-list -- reasons` names it on the list.

A doubt always counts as reached. A call through a table runs that slot in every class made from the one it is made on; in
every class where nothing tells which it is; and a table of a class the symbol file has no tree of answers every call.
Names that share one body with a function that runs are reached with it. What is proven already (<marks>, as
`match --marks` writes them) stays on the list: it is only said how many those are."""
import collections
import re
import sys
from pathlib import Path

import numpy as np

import ark_image
import engine_calls

ark_image.PROGRAM = ark_image.PROGRAM.with_name("ShooterGame.exe")
engine_calls.use_client()
import native_program
import server_calls

LIST, OUT = Path("ark-client-list/stock.tsv"), Path("ark-client-list/unreached.tsv")
# These name a message, not the function that runs when it is sent or comes in.
NOT_FUNCTIONS = ("call it answers", "call it sends", "change it shows", "value it takes in")
STARTS = {"WinMain", "WinMainCRTStartup", "GuardedMain", "mainCRTStartup"}
# What every player's game runs: a walk without one of these lost its way.
SURE = ("AHUD::PostRender", "FDeferredShadingSceneRenderer::Render", "UWorld::Tick", "APrimalCharacter::PlayDying", "UMaterialInstance::GetMaterial")
WHY = "no code a player's game can run calls it"


class Tables:
    """Every table of virtual functions: what it holds and which classes a call on it can be made by."""

    def __init__(self, ark, program, code):
        mangled = sorted((rva, name) for name, rva in ark.by_mangled.items() if name.startswith("??_7"))
        plain = {}
        for i in range(0, len(mangled), 400):
            # The tool drops the last of many names.
            plain.update(native_program.demangle([name for _, name in mangled[i:i + 400]] + [""]))
        classes = collections.defaultdict(set)
        for rva, name in mangled:
            classes[rva].add(native_program.clean(re.sub(r"::`vftable'.*$", "", plain[name])))
        self.holds, self.places, self.above, self.loose = {}, set(), {}, set()
        for rva, own in classes.items():
            held = []
            while not held or rva + 8 * len(held) not in classes:
                to = int.from_bytes(ark.read(ark_image.BASE + rva + 8 * len(held), 8), "little") - ark_image.BASE
                if not code[0] <= to < code[1]:
                    break
                self.places.add(rva + 8 * len(held))
                held.append(to)
            self.holds[rva], above = held, set(own)
            for one in own:
                try:
                    above |= program.above(one) | {base for _, base in ark.layouts.of(one)[2]}
                except ark_image.Unanswered:
                    self.loose.add(rva)
            self.above[rva] = above
        self.classes = set().union(*self.above.values())


def pointed_to(ark, starts, tables):
    """The functions and tables other data of the program points to."""
    functions, made = set(), set()
    for name, rva, size in (s[:3] for s in ark.sections[1:]):
        if "pdata" in str(name):
            continue
        words = np.frombuffer(ark.read(ark_image.BASE + rva, size // 8 * 8), np.uint64).astype(np.int64) - ark_image.BASE
        for k in np.nonzero((words >= 0) & (words < 1 << 32))[0].tolist():
            to = int(words[k])
            if to in starts and rva + 8 * k not in tables.places:
                functions.add(to)
            elif to in tables.holds:
                made.add(to)
    return functions, made


def walk(calls, tables, functions, made, closed):
    """Every function that can run when none of `closed` does."""
    seen, used, todo = set(), set(), []
    anywhere, asked, under = set(), collections.defaultdict(set), collections.defaultdict(list)
    slots = set()  # asked of any class: a table without a tree answers them all

    def run(f):
        if f in calls and f not in seen and f not in closed:
            seen.add(f)
            todo.append(f)

    def slot(table, at):
        held = tables.holds[table]
        if at // 8 < len(held):
            run(held[at // 8])

    def use(table):
        if table in used:
            return
        used.add(table)
        for at in {0} | (slots if table in tables.loose else anywhere):
            slot(table, at)
        for one in tables.above[table]:
            under[one].append(table)
            for at in asked[one]:
                slot(table, at)

    for f in functions:
        run(f)
    for table in made:
        use(table)
    while todo:
        through, names = calls[todo.pop()]
        for to in names:
            use(to) if to in tables.holds else run(to)
        for at, whose in through:
            if at not in slots:
                slots.add(at)
                for table in used & tables.loose:
                    slot(table, at)
            if whose not in tables.classes:
                if at not in anywhere:
                    anywhere.add(at)
                    for table in used:
                        slot(table, at)
            elif at not in asked[whose]:
                asked[whose].add(at)
                for table in under[whose]:
                    slot(table, at)
    return seen


def all_calls(folder, kept):
    if not kept.exists() or kept.stat().st_mtime < Path(server_calls.__file__).stat().st_mtime:
        server_calls.NEVER = ()  # a player's game may be anything the program can be
        sys.argv = ["", folder, str(kept)]
        server_calls.main()
    out = {}
    for line in kept.read_text().splitlines():
        f, through, names = line.split("\t")
        through = [(int(at), whose) for at, _, whose in (c.partition(":") for c in through.split(" ") if c)]
        out[int(f, 16) - ark_image.BASE] = through, [int(n, 16) - ark_image.BASE for n in names.split()]
    return out


def main():
    folder, kept, marks = sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3])
    calls = all_calls(folder, kept)
    ark = ark_image.Ark()
    program = native_program.Program(ark)
    names = collections.defaultdict(set)
    for name, places in program.funcs.items():
        for rva, *_ in places:
            names[rva].add(re.sub(r"#\d+$", "", name))
    for rva, folded in program.folded.items():
        names[rva].update(name.replace(" __ptr64", "") for name, _ in folded)
    _, code, size = ark.sections[0][:3]
    tables = Tables(ark, program, (code, code + size))
    functions, made = pointed_to(ark, calls, tables)
    # The program's own start, what the compiler starts by itself, and what has no name to tell.
    functions |= {f for f in calls if not names[f] or names[f] & STARTS or any("$" in n or "dynamic" in n for n in names[f])}
    entries = [line.split("\t") for line in LIST.read_text().splitlines()[1:]]
    left = {e[1] for e in entries if e[2] and e[2] != WHY}
    runs = walk(calls, tables, functions, made, {f for f in calls if names[f] and names[f] <= left})
    reached, known = {n for f in runs for n in names[f]}, {n for f in calls for n in names[f]}
    dead = known - reached
    lost = [one for one in SURE if one not in reached]
    if lost:
        raise SystemExit(f"the walk never came to {', '.join(lost)}, which every player's game runs")
    proven = {tuple(m[1:3]) for m in (line.split("\t") for line in marks.read_text().splitlines()) if m[0] == "exact"}
    never = [e for e in entries if e[0] not in NOT_FUNCTIONS and e[1] in dead and e[1] not in left]
    named = sorted({e[1] for e in never if (e[0], e[1]) not in proven})
    OUT.write_text("".join(n + "\n" for n in named))
    print(f"{len(runs)} of {len(calls)} functions can run; {len(named)} open entries never do, and {len(never) - len(named)} proven ones, which stay")


if __name__ == "__main__":
    main()

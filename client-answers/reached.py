"""Which of ARK's functions the answers about its screens, effects, animations and the wire hang on.

    python client-answers/reached.py <screens|mouse|keys|effects|wire|animations> ran [<part of a name>]     every function of the client's list that runs while one is made, played and painted
    python client-answers/reached.py <screens|mouse|keys|effects|wire|animations> without                    does one again with each of them made to do nothing
    python client-answers/reached.py <screens|mouse|keys|effects|wire|animations> write                      writes them down with the answers

Each goes on where it was stopped, from what it keeps in /var/tmp/stock-answers.

A function that can do nothing without a single number changing was not asked, whatever ran it. Nor is one without which ARK's code
only stops: that says it is needed, not that what it says matters.
"""
import json
import multiprocessing
import os
import re
import sys
import threading
import time
from collections import Counter
from pathlib import Path

HERE = Path(__file__).parent
BASE = 0x140000000
# What does nothing answers nothing (`xor eax, eax; ret`), or gives back the place a value was to be put in, or the thing it was
# asked of (`mov rax, rdx; ret`, `mov rax, rcx; ret`): what the caller goes on with has to be there.
NOTHING = [b"\x31\xc0\xc3", b"\x48\x89\xd0\xc3", b"\x48\x89\xc8\xc3"]


class Screens:
    """Every screen of the game, made and painted."""
    sheets = {"SWidget::Paint": "screens.tsv"}
    # On one with hardly a thing on it hardly a function can show.
    least = 5
    # In how many of those it runs in a function is held to be right: all.
    most = None

    def __init__(self, **how):
        import screen_questions as q
        self.q, self.placed = q, q.load_placed()
        packages = q.cooked_screens()
        keep = KEPT / "screen-objects.json"
        if not keep.exists():
            keep.write_text(json.dumps(q.objects_of(packages)))
        objects = json.loads(keep.read_text())
        self.screens = {p: objects[q.file_of(p)] for p in packages}
        q.CLASSES = {p.rsplit("/", 1)[1] + "_C": s for p, s in self.screens.items()}
        self.ark = q.prepare(self.placed, self.screens, **how)

    def subjects(self):
        return sorted(self.screens, key=lambda p: len(self.screens[p]["objects"]))

    def told(self, package):
        q = self.q
        found, _ = q.drawn(self.ark, self.placed, self.screens[package], q.CLASSES, b"")
        return {"SWidget::Paint": [" ".join(map(q.number_text, row)) for row in q.told(json.loads(json.dumps(found)))]}


class Mouse(Screens):
    """The screens with the mouse over them: moved, pressed and let go on up to eight elements of each."""
    sheets = {f: "mouse.tsv" for f in ("FSlateApplication::OnMouseMove", "FSlateApplication::OnMouseDown", "FSlateApplication::OnMouseUp", "UButton::SlateHandleClicked", "SEditableText::OnFocusLost")}
    file = "mouse.tsv"
    # ARK's application keeps where the mouse was, so each asks a new one.
    fresh = True

    def __init__(self):
        super().__init__(mouse=True)
        import pointer_questions
        self.pointer = pointer_questions
        self.q.ARK, self.q.PLACED = self.ark, self.placed
        self.pointer.SCREENS, self.pointer.APP = self.screens, self.pointer.application(self.ark)
        self.places = dict.fromkeys(line.split("\t")[1] for line in (HERE / "answers" / self.file).read_text().splitlines() if line.startswith("FSlateApplication::"))
        # What another sheet hangs on already needs not be asked by this one.
        self.known = {name for sheet in (HERE / "answers").glob("*.tsv") if sheet.name != self.file for line in sheet.read_text().splitlines() if line.startswith("%= ") for name in line.split("\t")[2].split(" ")}
        # Nor what is asked by its own name.
        self.known |= {line[2:].split("\t")[0] for sheet in (HERE / "answers").glob("*.tsv") if sheet.name != self.file for line in sheet.read_text().splitlines() if line.startswith("# ")}

    def subjects(self):
        return sorted(self.places, key=lambda s: len(self.screens[s.split(" ")[0]]["objects"]))

    def ask(self, package):
        return self.pointer.session(package)

    def rows(self, subject, said):
        return self.pointer.rows_of(said) if self.pointer.subject_of(subject.split(" ")[0], said) == subject else {}

    def told(self, subject):
        _, said, _ = self.ask(subject.split(" ")[0])
        if "stopped" in said:
            from ark_image import Unanswered
            raise Unanswered(said["stopped"])
        # Another way to go is another answer too: then there are none.
        return {f: [row for _, row in rows] for f, rows in self.rows(subject, json.loads(json.dumps(said))).items()}


class Keys(Mouse):
    """The screens typed in, with the wheel turned and clicked twice."""
    file = "keys.tsv"
    sheets = {line[2:].split("\t")[0]: "keys.tsv" for line in (HERE / "answers/keys.tsv").read_text().splitlines() if line.startswith("# ")}

    def ask(self, package):
        return self.pointer.typed(package)

    def rows(self, subject, said):
        package = subject.split(" ")[0]
        return self.pointer.typed_rows(said, self.screens[package]["objects"]) if self.pointer.typed_subject(package, said) == subject else {}


class Effects:
    """The game's particle effects, played and drawn. Not all of them: as many as it takes for each class of thing in one to be in
    twelve, and every fifth."""
    sheets = {"UParticleSystemComponent::TickComponent": "effects.tsv", "FParticleSystemSceneProxy::GetDynamicMeshElements": "drawn.tsv", "FParticleSystemSceneProxy::GatherSimpleLights": "drawn.tsv"}
    least = 1
    most = 20

    def __init__(self):
        sys.argv = ["ask"]
        import ask  # noqa: F401 - the client's program, not the server's
        import draw_questions
        import particle_card
        import particle_draw
        import particle_objects as P
        import particle_questions
        from ark_image import Ark
        self.P, self.moves, self.draws, self.card = P, particle_questions, draw_questions, particle_card
        self.ark = a = Ark()
        P.answer_engine(a)
        self.templates, self.world = P.Templates(a), P.World(a)
        self.drawer = particle_draw.Drawer(a, self.world)

    def file(self, name):
        return self.moves.EFFECTS / (re.sub("^/Engine/", "Engine/Content/", re.sub("^/Game/", "ShooterGame/Content/", name)) + ".uasset")

    def subjects(self):
        names = [m[1] for m in re.finditer(r"^particle system\t(/\S+) \(", self.moves.LIST.read_text(), re.M)]
        having, out = {}, []
        for k, (name, dumped) in enumerate(zip(names, self.P.read_effects([self.file(n) for n in names]))):
            kinds = {e["class"] for e in dumped["exports"]}
            if k % 5 == 0 or any(having.get(c, 0) < 12 for c in kinds):
                out.append((sum(len(e["props"]) for e in dumped["exports"]), name))
                for c in kinds:
                    having[c] = having.get(c, 0) + 1
        return [name for _, name in sorted(out)]

    def told(self, name):
        a, dumped, out = self.ark, next(iter(self.P.read_effects([self.file(name)]))), {}
        for play in "moves", "draws":
            # Its things are made anew: what makes them is ARK's too.
            self.templates.made.clear()
            mark = a.mark()
            if play == "moves":
                numbers = [self.moves.play(a, self.templates, self.world, dumped, self.card.Handed(a, {}))]
            else:
                numbers = self.draws.play(a, self.templates, self.world, self.drawer, dumped)
            a.release(mark)
            for function, row in zip(list(self.sheets)[:1] if play == "moves" else list(self.sheets)[1:], numbers):
                out[function] = [" ".join(map(str, row))]
        return out


class Wire:
    """Every call and every value that crosses the wire, each by itself."""
    sheets = {"FRepLayout::SendPropertiesForRPC": "wire.tsv", "FRepLayout::ReceivePropertiesForRPC": "wire.tsv", "FRepLayout::ReceiveProperties": "wire.tsv", "FClassNetCacheMgr::GetClassNetCache": "wire.tsv"}
    least = 1
    most = 20
    # Things get their numbers in the order they are asked about, so what is asked alone has others than on the sheet.
    alone = True

    def __init__(self):
        sys.argv = ["ask"]
        import ask
        import wire_questions
        from registry import Registry
        self.ask, self.wire, self.unread = ask, wire_questions.Wire(Registry()), wire_questions.Unread
        self.ark = self.wire.a
        self.every = {q[1]: (one, q) for one, all_of in ((self.wire.call, self.wire.calls), (self.wire.value, self.wire.values)) for q in all_of}

    def subjects(self):
        return sorted(self.every)

    def told(self, name):
        one, (c, *q) = self.every[name]
        sheet, mark = self.ask.Sheet(self.ark), self.ark.mark()
        self.wire.fresh()
        self.wire.number(sheet, c, name)
        try:
            one(sheet, *q)
        except self.unread:
            # That is an answer too, and another one than any on the sheet.
            pass
        self.ark.release(mark)
        out = {}
        for line in sheet.lines:
            function, _, _, answer = line.split("\t")
            out.setdefault(function, []).append(answer)
        return out


class Animations:
    """The game's animations: graphs that play, what lies between several, montages in their slots, and sequences by themselves.
    Every graph and every mix of several, and of the others each way of being packed and every twentieth."""
    least = 1
    most = 20

    def __init__(self):
        sys.argv = ["ask"]
        import ask
        import graph_questions
        import pose_questions
        import space_questions
        from ark_image import Ark
        self.ask, self.graphs, self.spaces, self.poses = ask, graph_questions, space_questions, pose_questions
        self.ark = Ark()
        self.all = graph_questions.Graphs(self.ark)
        self.sheets = {graph_questions.STEP: "graphs.tsv", graph_questions.POSE: "graphs.tsv", pose_questions.POSES: "poses.tsv", pose_questions.SLOT: "slots.tsv",
                       **{n: "spaces.tsv" for n in (space_questions.WHERE, space_questions.NEAR, space_questions.SLIDE, space_questions.LONG, space_questions.WHOLE, space_questions.TICK, space_questions.POSE)}}
        self.kind = {n: kind for kind, names in (("sequence", pose_questions.names("AnimSequence")), ("montage", pose_questions.names("AnimMontage")), ("space", space_questions.names()), ("graph", graph_questions.names())) for n in names}
        # Answers of one function are all as long as the longest.
        self.long = {}
        for file in set(self.sheets.values()):
            for line in (HERE / "answers" / file).read_text().splitlines():
                if line.startswith("# "):
                    name, _, says = line[2:].split("\t")
                    self.long[name] = len(says.split(" "))

    def subjects(self):
        out, having = [], {}
        told = ("KeyEncodingFormat", "RotationCompressionFormat", "TranslationCompressionFormat", "ScaleCompressionFormat", "AdditiveAnimType", "RefPoseType")
        packed = lambda n: tuple(sorted((p["name"], p["value"]) for e in self.dumps[n]["exports"] if e["class"] == "AnimSequence" for p in e["props"] if p["name"] in told))
        self.dumps = self.poses.dumps_of([n for n, kind in self.kind.items() if kind == "sequence"])
        for k, (name, kind) in enumerate(self.kind.items()):
            way = packed(name) if name in self.dumps else ()
            if kind in ("graph", "space") or k % 20 == 0 or way and having.get(way, 0) < 12:
                having[way] = having.get(way, 0) + 1
                out.append(name)
        self.dumps = {}
        return out

    def told(self, name):
        a, all_of, kind, mark = self.ark, self.all, self.kind[name], self.ark.mark()
        # A graph keeps what it has made for its nodes; nothing of the last subject is left.
        all_of.bodies, all_of.among, all_of.numbers, all_of.spaces = {}, {}, {}, {}
        if kind == "graph":
            all_of.dumps = self.graphs.dumps_for([name])
            said, steps, posed = all_of.ask(name)
            rows = [(self.graphs.STEP, steps), (self.graphs.POSE, posed)]
        else:
            all_of.dumps = self.poses.dumps_of([name])
            if kind != "sequence":
                all_of.dumps.update(self.poses.dumps_of(sorted(set(re.findall(r"AnimSequence'([^'.]*)", str(all_of.dumps))))))
            if kind == "space":
                rows = [(f, numbers) for f, _, numbers in self.spaces.Spaces.ask(all_of, name)]
            else:
                rows = [(self.poses.POSES, all_of.poses(name)[1]) if kind == "sequence" else (self.poses.SLOT, all_of.montage(name)[1])]
        a.release(mark)
        out = {}
        for f, numbers in rows:
            numbers = [f"{self.ask.bits(v):08x}" if isinstance(v, float) else str(v) for v in numbers]
            out.setdefault(f, []).append(" ".join(numbers + ["0"] * (self.long[f] - len(numbers))))
        return {f: sorted(rows) for f, rows in out.items()}


def listed():
    """Every function on the client's list, by its name there."""
    rows = [line.split("\t") for line in (HERE.parent / "ark-client-list/stock.tsv").read_text().splitlines() if not line.startswith("#")]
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


# What ran of a subject, and that somebody listens: it takes a process longer to start than to go on with the next.
seen, LISTENS = set(), []


def ran(package):
    import unicorn as U
    uc = KIND.ark.uc
    if not LISTENS:
        uc.ctl_flush_tb()
        LISTENS.extend(uc.hook_add(U.UC_HOOK_CODE, lambda uc, at, size, _: seen.add(at - BASE), begin=BASE + rva, end=BASE + rva) for rva in PLACES)
    seen.clear()
    began, told = time.time(), None
    try:
        told = KIND.told(package)
    except (Unanswered, KeyError, RecursionError) as e:
        return package, None, str(e)[:200], time.time() - began
    return package, sorted(n for rva in seen for n in PLACES[rva]), "", time.time() - began, *([told] if getattr(KIND, "alone", False) else [])


def without(job):
    """Which of ARK's answers about a subject are others when one function does nothing."""
    name, package, how, longest = job
    ark, began = KIND.ark, time.time()
    for rva, names in PLACES.items():
        if name in names:
            ark.uc.mem_write(BASE + rva, NOTHING[how])
    ark.uc.ctl_flush_tb()
    done = threading.Event()

    def end():
        """Without it ARK may go round for ever."""
        wait = longest
        while not done.wait(wait):
            ark._stop(Unanswered("never ends"))
            wait = 0.2
    threading.Thread(target=end, daemon=True).start()
    try:
        told, right = KIND.told(package), ALONE.get(package) or {f: ANSWERS[f][package] for f in KIND.sheets if package in ANSWERS[f]}
        said = " ".join(f for f in right if sorted(told.get(f, [])) != sorted(right[f])) or "same"
    except Exception as e:  # noqa: BLE001 - whatever stops it, ARK's own does this one
        said = "none: " + str(e)[:120]
    done.set()
    return name, package, how, said, time.time() - began


def answers():
    """What is written down of each subject by each function asked: a line for each thing it says."""
    out = {f: {} for f in KIND.sheets}
    for file in set(KIND.sheets.values()):
        for line in (HERE / "answers" / file).read_text().splitlines():
            cells = line.split("\t")
            if len(cells) == 4 and cells[0] in out:
                out[cells[0]].setdefault(cells[1], []).append(cells[3])
    return out


def lines_of(path):
    return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []


def same(function):
    """What ours answers the same of, by the last `tools/client-answers.sh`."""
    wrong = {line.split("\t")[0] for line in Path(f"/var/tmp/client-answers-lists/{function.replace('::', '.')}.tsv").read_text().splitlines()}
    return set(ANSWERS[function]) - wrong


def changed(said):
    """The answers that were others."""
    return [f for f in said.split(" ") if f in KIND.sheets]


def write():
    """A function without which some answer is another: with every subject it runs in that ours answers the same, or as many of them
    as `most`, spread over all. When one of them differs one day, the function is not proven any more."""
    by = {}
    for name, _, _, said, _ in lines_of(WITHOUT):
        if changed(said):
            by.setdefault(name, changed(said)[0])
    runs = {}
    for package, names in sorted({package: names for package, names, *_ in lines_of(RAN)}.items()):
        for n in names or ():
            if n in by and " " not in n and package in GOOD[by[n]]:
                runs.setdefault(n, []).append(package)
    sys.argv = ["ask"]
    import ask
    proves = {}
    for n, packages in runs.items():
        step = max(1, len(packages) // KIND.most) if KIND.most else 1
        for package in packages[::step][:KIND.most]:
            proves.setdefault((by[n], package), []).append(n)
    for file in set(KIND.sheets.values()):
        rows = [f"%= {f}\t{package}\t{' '.join(sorted(names))}" for (f, package), names in sorted(proves.items()) if KIND.sheets[f] == file]
        sheet = HERE / "answers" / file
        kept = [line for line in sheet.read_text().splitlines() if not (line.startswith("%= ") and ask.names_functions(line))]
        sheet.write_text("\n".join(kept + rows) + "\n")
    print(f"{len(by)} functions asked, {len(runs)} of them where ours answers the same")


def try_each():
    good = {p: {f for f in KIND.sheets if p in GOOD[f] and len(ANSWERS[f][p]) >= KIND.least} for p in set().union(*GOOD.values())}
    took, runs = {}, {}
    for package, names, _, seconds, *_ in lines_of(RAN):
        took[package] = seconds
        # All that ARK says of it is right in ours: then whatever changes was asked.
        if good.get(package) and all(package in GOOD[f] for f in KIND.sheets if package in ANSWERS[f]):
            for name in set(names or ()) - getattr(KIND, "known", set()):
                runs.setdefault(name, []).append(package)
    tried = {}
    for name, package, how, said, _ in lines_of(WITHOUT):
        tried.setdefault(name, []).append((package, how, said))

    def next_ask(name):
        """The quickest first. One that shows nothing there gets a middling one and a large one."""
        before, where = tried.get(name, []), sorted(runs[name], key=took.get)
        if any(changed(said) for *_, said in before):
            return None
        if before and before[-1][2] != "same":
            package, how, _ = before[-1]
            return (package, how + 1) if how + 1 < len(NOTHING) else None
        seen = [p for p, _, said in before if said == "same"]
        left = [p for p in where if p not in seen]
        if not left or len(seen) > 2:
            return None
        return left[0 if not seen else len(left) // 2 if len(seen) == 1 else -1], before[-1][1] if before else 0
    with WITHOUT.open("a") as f:
        while jobs := [(name, *ask, 5 + 10 * took[ask[0]]) for name in runs if (ask := next_ask(name))]:
            jobs.sort(key=lambda j: took[j[1]])
            print(len(jobs), "to ask", flush=True)
            with FORK.Pool(PROCESSES, maxtasksperchild=1) as pool:
                results, left = pool.imap_unordered(without, jobs), {j[:3]: j for j in jobs}
                while left:
                    try:
                        r = results.next(timeout=2 * max(j[3] for j in left.values()))
                    except multiprocessing.TimeoutError:
                        # What answers ARK here goes round for ever too: those still out are given up.
                        for name, package, how in left:
                            print(json.dumps((name, package, how, "none: never ends", 0)), file=f, flush=True)
                            tried.setdefault(name, []).append((package, how, "none: never ends"))
                        break
                    left.pop(r[:3])
                    print(json.dumps(r), file=f, flush=True)
                    tried.setdefault(r[0], []).append(r[1:4])


if __name__ == "__main__":
    kind, mode, *part = sys.argv[1:]
    KEPT, FORK = Path("/var/tmp/stock-answers"), multiprocessing.get_context("fork")
    RAN, WITHOUT = KEPT / f"reached-{kind}.jsonl", KEPT / f"without-{kind}.jsonl"
    PROCESSES = 2 if kind in ("screens", "mouse", "keys") else os.cpu_count()
    KIND = {"screens": Screens, "mouse": Mouse, "keys": Keys, "effects": Effects, "wire": Wire, "animations": Animations}[kind]()
    from ark_image import Unanswered
    PLACES = places(KIND.ark)
    if mode == "ran":
        done = {package for package, *_ in lines_of(RAN)}
        # What runs in more of them than it can be held to needs no more of them, and is what runs most often.
        for name, times in Counter(n for _, names, *_ in lines_of(RAN) for n in names or ()).items():
            if KIND.most and times >= 2 * KIND.most:
                PLACES = {rva: names for rva, names in PLACES.items() if name not in names}
        jobs = [p for p in KIND.subjects() if p not in done and (not part or re.search(part[0], p))]
        print(len(jobs), "to run", flush=True)
        with FORK.Pool(PROCESSES, maxtasksperchild=1 if getattr(KIND, "fresh", False) else None) as pool, RAN.open("a") as f:
            for r in pool.imap_unordered(ran, jobs):
                print(json.dumps(r), file=f, flush=True)
        sys.exit()
    ANSWERS = answers()
    ALONE = {row[0]: row[4] for row in lines_of(RAN) if len(row) > 4}
    GOOD = {f: same(f) for f in KIND.sheets}
    write() if mode == "write" else try_each()

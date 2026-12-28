"""What becomes of a screen when the mouse goes over it, is pressed and is let go, by ARK's own `FSlateApplication`.

ARK's program finds what is under the mouse in the grid it fills while it paints, sends the event to it and to what is around it,
and paints again. Nobody lists an element here: the mouse goes to the middle of everything on a screen that lets it be hit.
"""
import json
import multiprocessing
import re
import struct
import sys
import time
from pathlib import Path

import change_questions as changes
import screen_questions as q

BASE = 0x140000000


def stand_in(ark, label, vtable, count):
    """A thing of the system ARK runs on: each of its functions is known by its name, and answered or asked for by it."""
    own = struct.unpack(f"<{count}Q", ark.read(BASE + ark.rva(vtable), 8 * count))
    table = ark.alloc(8 * count, note=label, zero=False)
    for k, at in enumerate(own):
        name = f"{label}->{ark.name_of(at)}".split("+")[0]
        # One that Windows has no part in is ARK's own.
        if "::" in name and not name.startswith(f"{label}->FWindows"):
            ark.write(table + 8 * k, struct.pack("<Q", at))
            continue
        ark.write(table + 8 * k, struct.pack("<Q", ark._slot(name)))
    thing = ark.alloc(0x100, note=label)
    ark.write(thing, struct.pack("<Q", table))
    return thing


def application(ark):
    """ARK's own application, as its constructor leaves it, on a system whose mouse is where we say."""
    L, say = ark.layouts, ark.handlers
    ark.mouse = (-100.0, -100.0)
    say.setdefault("KERNEL32!QueryPerformanceCounter", lambda a: a.write(a.arg(0), bytes(8)) or 1)
    say.setdefault("KERNEL32!QueryPerformanceFrequency", lambda a: a.write(a.arg(0), struct.pack("<Q", 10000000)) or 1)
    def told(a):
        raise q.PLACED.Unanswered("ARK stops: " + a.wide(a.arg(0)))
    say.setdefault("KERNEL32!OutputDebugStringW", told)
    # Started with no words behind its name.
    ark.set_global("FCommandLine::bIsInitialized", b"\1")
    # The letters and digits of an American keyboard are their own numbers, its other keys these.
    others = dict(zip((0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF, 0xC0, 0xDB, 0xDC, 0xDD, 0xDE), map(ord, ";=,-./`[\\]'")))
    say.setdefault("USER32!MapVirtualKeyW", lambda a: a.arg(0) if 0x30 <= a.arg(0) <= 0x5A else others.get(a.arg(0), 0))
    system = stand_in(ark, "system", "??_7FWindowsApplication@@6BGenericApplication@@@", 60)
    cursor = stand_in(ark, "cursor", "FWindowsCursor::`vftable'", 10)
    ark.write(system + L.field("GenericApplication", "Cursor")[0], struct.pack("<2Q", cursor, 0))

    def position(a):
        a.write(a.arg(1), struct.pack("<2f", *ark.mouse))
        return a.arg(1)
    say["cursor->FWindowsCursor::GetPosition"] = position
    say["system->FWindowsApplication::GetModifierKeys"] = lambda a: a.write(a.arg(1), bytes(9)) or a.arg(1)
    for quiet in ("cursor->FWindowsCursor::SetType", "cursor->FWindowsCursor::Lock", "cursor->FWindowsCursor::Show", "system->FWindowsApplication::SetCapture", "system->FWindowsApplication::SetHighPrecisionMouseMode"):
        say[quiet] = lambda a: 0
    say["system->FWindowsApplication::GetTextInputMethodSystem"] = lambda a: 0
    ark.set_global("FSlateApplicationBase::PlatformApplication", struct.pack("<2Q", system, 0))
    old = ark.call("FSlateApplicationBase::Get")
    renderer = ark.read(old + L.field("FSlateApplication", "Renderer")[0], 16)
    # The one module it asks for is the one that knows the keys.
    thing = ark.alloc(0x40, note="InputCore")
    ark.answer("FModuleManager::IsModuleLoaded", lambda a: 1)
    ark.answer_all(r"FModuleManager::GetModuleChecked<.*", lambda m: lambda a: thing)
    ark.call("EKeys::Initialize")
    # The shortcuts of a text box (copy, paste) would be read from the user's own file.
    ark.answer("FGenericCommands::RegisterCommands", lambda a: None)
    app = ark.alloc(L.size("FSlateApplication"), "FSlateApplication")
    ark.call("FSlateApplication::FSlateApplication", app)
    ark.write(app + L.field("FSlateApplication", "Renderer")[0], renderer)
    ark.write(app + L.field("FSlateApplication", "VirtualDesktopRect")[0], struct.pack("<4f", 0, 0, *q.GLASS))
    for get in ("FSlateApplicationBase::Get", "FSlateApplication::Get"):
        ark.answer(get, lambda a: app)
    return app


def window(ark, app):
    """The one window of the application, as large as the glass."""
    L = ark.layouts
    args = ark.alloc(L.size("SWindow::FArguments"), "SWindow::FArguments")
    ark.call("SWindow::FArguments::FArguments", args)
    one = ark.alloc(L.size("SWindow"), "SWindow")
    ark.call("SWindow::SWindow", one)
    # It is held once by us, and knows itself (`TSharedFromThis`).
    held = ark.alloc(0x20)
    ark.write(held, struct.pack("<iiQQ", 1, 1, 0, one))
    ark.write(one + 8, struct.pack("<2Q", one, held))
    for field in ("Size", "ViewportSize"):
        ark.write(one + L.field("SWindow", field)[0], struct.pack("<2f", *q.GLASS))
    rows = ark.alloc(16)
    ark.write(rows, struct.pack("<2Q", one, held))
    ark.write(app + L.field("FSlateApplication", "SlateWindows")[0], struct.pack("<Qii", rows, 1, 1))
    native = stand_in(ark, "native", "??_7FWindowsWindow@@6BFGenericWindow@@@", 40)
    ark.handlers["native->FWindowsWindow::IsVisible"] = ark.handlers["native->FWindowsWindow::IsPointInWindow"] = lambda a: 1
    ark.write(one + L.field("SWindow", "NativeWindow")[0], struct.pack("<2Q", native, 0))
    ark.answer("SWindow::IsScreenspaceMouseWithin", lambda a: 1)
    return one, held


def fired(ark, s, log):
    """Every event an element tells its screen's script of goes in `log`: which, and whose."""
    L, fields = ark.layouts, {}

    def tell(a):
        at = a.arg(0)
        for number, (obj, kind) in s.kinds.items():
            if obj <= at < obj + L.size(kind):
                if kind not in fields:
                    fields[kind] = {o: n for n, o in events(ark, kind)}
                log.append([fields[kind].get(at - obj, "?"), number])
                return
        log.append(["?", 0])
    ark.answer("TMulticastScriptDelegate<FWeakObjectPtr>::ProcessMulticastDelegate<UObject>", tell)
    # A screen that told something while it was made has run the function already, and the processor keeps what it has run.
    ark.uc.ctl_flush_tb()


def events(ark, kind):
    """The events of a class: `(name, where it is in it)`."""
    return [(name, at) for owner in changes.parents(ark, kind) for name, (at, *_) in ark.layouts.of(owner)[1].items() if name.startswith("On")]


def what_is_there(ark, s, grid):
    """Everything the grid holds: `(widget, the middle of it)`."""
    L = ark.layouts
    size, where = L.size("FHittestGrid::FCachedWidget"), L.field("FHittestGrid::FCachedWidget", "CachedGeometry")[0]
    data, count = struct.unpack("<Qi", ark.read(ark.u64(grid), 12))
    for k in range(count):
        at = data + size * k
        g = struct.unpack("<13f", ark.read(at + where, 0x34))
        yield ark.u64(at + L.field("FHittestGrid::FCachedWidget", "WidgetPtr")[0]), g


def session(package, most=8):
    """The mouse is held over the middle of everything on a screen, and goes to each thing that is another, is pressed and let go
    there: what is under it, what is drawn, and what the screen's script is told."""
    ark, screen, told, log = q.ARK, SCREENS[package], [], []
    L, app = ark.layouts, APP

    def begin(s):
        one, held = window(ark, app)
        ark.write(one + L.field("SWindow", "ChildSlot")[0] + L.field("FSimpleSlot", "Widget")[0], ark.read(s.top + 8, 16))
        grid = s.grid = ark.u64(app + L.field("FSlateApplication", "HittestGrid")[0])
        first = ark.alloc(L.size("FPaintArgs"), "FPaintArgs")
        ark.write(first, ark.read(s.paint_args, L.size("FPaintArgs")))
        ark.write(first + 8, struct.pack("<QQi", one, grid, -1) + ark.read(BASE + ark.rva("EVisibility::Visible"), 4))

        def frame():
            """The window is the first to say where it is, and the screen stands in it."""
            ark.call("FHittestGrid::BeginFrame", grid, app + L.field("FSlateApplication", "VirtualDesktopRect")[0])
            ark.call("FPaintArgs::RecordHittestGeometry", first, s.paint_args, one, s.geometry, s.glass)
        s.before_a_frame = [frame]
        s.window = one + L.field("SWindow", "NativeWindow")[0]
        s.kinds = {n: (obj, "U" + k if not (k := screen["objects"][str(n)]["kind"]).endswith("_C") else "UUserWidget") for n, obj in s.made.items()}
        s.widgets = {}
        for n, (obj, kind) in s.kinds.items():
            for field in ("MyWidget", "MyGCWidget"):
                try:
                    at = ark.u64(obj + L.field("UWidget", field)[0]) if "UWidget" in changes.parents(ark, kind) else 0
                except KeyError:
                    at = 0
                if at:
                    s.widgets[at] = n
        fired(ark, s, log)

    def under(s, x, y):
        ret = ark.alloc(16)
        ark.call("FHittestGrid::GetBubblePath", s.grid, ret, struct.unpack("<Q", struct.pack("<2f", x, y))[0], 0)
        rows, n, _ = struct.unpack("<Qii", ark.read(ret, 16))
        return [s.widgets[w] for w in (ark.u64(rows + 0x48 * k + 0x38) for k in range(n)) if w in s.widgets]
    places = []

    def look(s):
        """Finds what there is, before the mouse moves."""
        seen = set()
        for _, g in list(what_is_there(ark, s, s.grid)):
            (w, h), (m00, m01, m10, m11, tx, ty) = g[:2], g[7:13]
            x, y = round(w / 2 * m00 + h / 2 * m10 + tx, 1), round(w / 2 * m01 + h / 2 * m11 + ty, 1)
            if (x, y) in seen or not (0 < x < q.GLASS[0] and 0 < y < q.GLASS[1]):
                continue
            seen.add((x, y))
            places.append([x, y, under(s, x, y)])

    def go(what, k):
        def step(s):
            log.clear()
            chosen = s.chosen
            if k >= len(chosen):
                return
            ark.mouse = tuple(chosen[k][:2])
            handler = app + 0x18
            if what == "OnMouseMove":
                ark.call("FSlateApplication::OnMouseMove", handler)
            elif what == "OnMouseDown":
                ark.call("FSlateApplication::OnMouseDown", handler, s.window, 0, 0)
            else:
                ark.call("FSlateApplication::OnMouseUp", handler, 0)
            told.append([what, *chosen[k], list(log)])
        return step

    def choose(s):
        look(s)
        ends = {}
        for p in places:
            if p[2] and p[2][-1] not in ends:
                ends[p[2][-1]] = p
        s.chosen = list(ends.values())[:most]
    steps = [choose] + [go(what, k) for k in range(most) for what in ("OnMouseMove", "OnMouseDown", "OnMouseUp")]
    began = time.time()
    ark.mouse = (-100.0, -100.0)
    try:
        frames = q.drawn(ark, q.PLACED, screen, q.CLASSES, b"\x5a", steps, begin)[0]
    except Exception as e:  # noqa: BLE001 - written down with its reason
        return package, {"stopped": str(e)[:600], "places": places}, time.time() - began
    rows = [[" ".join(map(q.number_text, r)) for r in q.told(json.loads(json.dumps(f)))] for f in frames]
    return package, {"places": places, "rest": rows[0], "steps": [[*t, f] for t, f in zip(told, rows[1:])]}, time.time() - began


CLICKED, COMMITTED = "UButton::SlateHandleClicked", "SEditableText::OnFocusLost"


def subject_of(package, r):
    """A screen with every place the mouse goes to, one after the other."""
    return " ".join([package, *(f"{t[1]},{t[2]}" for t in r["steps"][::3])])


def rows_of(r):
    """What the answers say of each step, by function: `(inputs, answer)`. A step is one move, press or release."""
    out = {}
    for k, (what, _, _, _, said, rows) in enumerate(r["steps"]):
        # One told of the element too is the same event. One nobody of this screen's own file sent came from a screen within it.
        said = {"OnClicked" if name == "?" else name: at or -1 for name, at in reversed(said) if not name.endswith("Object")}
        out.setdefault("FSlateApplication::" + what, []).extend(
            (f"{k} {n}", row) for n, row in enumerate(rows) if not n or n >= len(r["rest"]) or row != r["rest"][n] or len(rows) != len(r["rest"]))
        out.setdefault(CLICKED, []).append((str(k), str(said.get("OnClicked", 0))))
        if "OnTextCommitted" in said:
            out.setdefault(COMMITTED, []).append((str(k), str(said["OnTextCommitted"])))
    return out


def write(asked):
    """answers/mouse.tsv, of the screens ours draws the same when nothing touches them."""
    wrong = {line.split("\t")[0] for line in Path("/var/tmp/client-answers-lists/SWidget.Paint.tsv").read_text().splitlines()}
    good = {line.split("\t")[1] for line in (q.HERE / "answers/screens.tsv").read_text().splitlines() if line.startswith(q.PAINT + "\t")} - wrong
    under, steps, most = [], {}, 16
    for package, r, _ in sorted((json.loads(line) for line in asked.read_text().splitlines()), key=lambda r: r[0]):
        if package not in good or "stopped" in r:
            continue
        for x, y, path in r["places"]:
            # One element is two of ARK's, one in the other.
            path = [n for k, n in enumerate(path) if not k or n != path[k - 1]]
            assert len(path) <= most, package
            under.append(f"FHittestGrid::GetBubblePath\t{package}\t{q.number_text(float(x))} {q.number_text(float(y))}\t{' '.join(map(str, path + [0] * (most - len(path))))}")
        for function, rows in rows_of(r).items() if r["steps"] else ():
            steps.setdefault(function, []).extend(f"{function}\t{subject_of(package, r)}\t{asks}\t{says}" for asks, says in rows)
    out = ["# FHittestGrid::GetBubblePath\tx y\t" + " ".join(f"under#{k + 1}" for k in range(most)), *under]
    for function, rows in sorted(steps.items()):
        out += [f"# {function}\t" + {CLICKED: "step\tclicked", COMMITTED: "step\tcommitted"}.get(function, f"step number\t{q.TOLD}"), *rows]
    (q.HERE / "answers/mouse.tsv").write_text("\n".join(out) + "\n")
    print(len(out), "lines")


if __name__ == "__main__":
    if sys.argv[1] == "write":
        write(Path(sys.argv[2]))
        sys.exit()
    out = Path(sys.argv[1])
    q.PLACED = q.load_placed()
    q.PLACED.image.TOLD_DEEP = 30
    objects = json.loads(Path("/var/tmp/stock-answers/screen-objects.json").read_text())
    packages = q.cooked_screens()
    SCREENS = {p: objects[q.file_of(p)] for p in packages}
    q.CLASSES = {p.rsplit("/", 1)[1] + "_C": s for p, s in SCREENS.items()}
    q.ARK = q.prepare(q.PLACED, SCREENS, mouse=True)
    APP = application(q.ARK)
    done = {json.loads(line)[0] for line in out.read_text().splitlines()} if out.exists() else set()
    jobs = sorted((p for p in packages if p not in done and (len(sys.argv) < 3 or re.search(sys.argv[2], p))), key=lambda p: len(SCREENS[p]["objects"]))
    print(len(jobs), "to ask", flush=True)
    with multiprocessing.get_context("fork").Pool(2, maxtasksperchild=1) as pool, out.open("a") as f:
        for r in pool.imap_unordered(session, jobs):
            print(json.dumps(r), file=f, flush=True)

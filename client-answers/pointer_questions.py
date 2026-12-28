"""What becomes of a screen when the mouse goes over it, is pressed and is let go, by ARK's own `FSlateApplication`.

ARK's program finds what is under the mouse in the grid it fills while it paints, sends the event to it and to what is around it,
and paints again. Nobody lists an element here: the mouse goes to the middle of everything on a screen that lets it be hit.
"""
import json
import struct
import sys
import time
from pathlib import Path

import screen_questions as q

BASE = 0x140000000


def stand_in(ark, label, vtable, count):
    """A thing of the system ARK runs on: each of its functions is known by its name, and answered or asked for by it."""
    own = struct.unpack(f"<{count}Q", ark.read(BASE + ark.rva(vtable), 8 * count))
    table = ark.alloc(8 * count, note=label, zero=False)
    for k, at in enumerate(own):
        name = f"{label}->{ark.name_of(at) if BASE < at < BASE + 0x5000000 else k}".split("+")[0]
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
    system = stand_in(ark, "system", "??_7FWindowsApplication@@6BGenericApplication@@@", 60)
    cursor = stand_in(ark, "cursor", "FWindowsCursor::`vftable'", 10)
    ark.write(system + L.field("GenericApplication", "Cursor")[0], struct.pack("<2Q", cursor, 0))

    def position(a):
        a.write(a.arg(1), struct.pack("<2f", *ark.mouse))
        return a.arg(1)
    say["cursor->FWindowsCursor::GetPosition"] = position
    for quiet in ("cursor->FWindowsCursor::SetType", "cursor->FWindowsCursor::Lock", "cursor->FWindowsCursor::Show", "system->FWindowsApplication::SetCapture", "system->FWindowsApplication::SetHighPrecisionMouseMode"):
        say[quiet] = lambda a: 0
    say["system->FWindowsApplication::GetTextInputMethodSystem"] = lambda a: 0
    ark.set_global("FSlateApplicationBase::PlatformApplication", struct.pack("<2Q", system, 0))
    old = ark.call("FSlateApplicationBase::Get")
    renderer = ark.read(old + L.field("FSlateApplication", "Renderer")[0], 16)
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
    ark.write(held, struct.pack("<Qii", 0, 1, 1))
    ark.write(one + 8, struct.pack("<2Q", one, held))
    for field in ("Size", "ViewportSize"):
        ark.write(one + L.field("SWindow", field)[0], struct.pack("<2f", *q.GLASS))
    rows = ark.alloc(16)
    ark.write(rows, struct.pack("<2Q", one, held))
    ark.write(app + L.field("FSlateApplication", "SlateWindows")[0], struct.pack("<Qii", rows, 1, 1))
    ark.answer("SWindow::IsScreenspaceMouseWithin", lambda a: 1)
    ark.answer("SWindow::IsVisible", lambda a: 1)
    return one, held


def session(ark, screen, spots):
    """The mouse goes to each of `spots`, is pressed and let go there, and leaves: `[(what, under it, drawn)]`."""
    L, told = ark.layouts, []
    whole = L.field("FSlateApplication", "FGenericApplicationMessageHandler")[0] if False else 0x18

    def begin(s):
        app = s.app = application(ark)
        one, held = window(ark, app)
        grid = ark.u64(app + L.field("FSlateApplication", "HittestGrid")[0])
        ark.write(s.paint_args + 8, struct.pack("<QQi", one, grid, -1))
        ark.write(s.paint_args + 28, ark.read(BASE + ark.rva("EVisibility::Visible"), 4))
        s.before_a_frame = [lambda: ark.call("FHittestGrid::BeginFrame", grid, app + L.field("FSlateApplication", "VirtualDesktopRect")[0])]
        s.window = ark.alloc(16)

    def at(place, what):
        def go(s):
            ark.mouse = place
            handler = s.app + whole
            if what == "over":
                ark.call("FSlateApplication::OnMouseMove", handler)
            elif what == "down":
                ark.call("FSlateApplication::OnMouseDown", handler, s.window, 0, 0)
            else:
                ark.call("FSlateApplication::OnMouseUp", handler, 0)
        return go
    steps = [begin]
    for place in spots:
        steps += [at(place, "over"), at(place, "down"), at(place, "up")]
    return q.drawn(ark, q.PLACED, screen, q.CLASSES, b"\x5a", steps)[0]


if __name__ == "__main__":
    q.PLACED = q.load_placed()
    objects = json.loads(Path("/var/tmp/stock-answers/screen-objects.json").read_text())
    packages = q.cooked_screens()
    SCREENS = {p: objects[q.file_of(p)] for p in packages}
    q.CLASSES = {p.rsplit("/", 1)[1] + "_C": s for p, s in SCREENS.items()}
    q.ARK = ark = q.prepare(q.PLACED, SCREENS, mouse=True)
    began = time.time()
    p = next(p for p in packages if p.endswith("ContextMenuItem_SimpleCaption"))
    try:
        r = session(ark, SCREENS[p], [(500.0, 500.0)])
        for step in r:
            print([(x["kind"], x.get("picture"), [round(c, 2) for c in x["tint"]]) for x in step][:3])
    except Exception as e:
        print("stopped:", str(e)[:900])
    print(time.time() - began)

"""Where ARK's own layout breaks a text into lines, and how large it then is: every text on ARK's screens that wraps
(`truth-pack/screens.txt`), in boxes of several widths.

`FTextLayout::FlowLayout` lays out the lines that ARK's own marshaller makes of a text, with ARK's own runs, font measure and
Unicode rules (`line.brk`, a file of the game). The inputs carry where those rules let a line break, so ours is asked without a game file.
"""
import re
import struct

from ask import array, family
from ark_image import BASE
from text_questions import ARK, SCALES, SCREENS, Font, answer_font_calls, characters, font_cache, packages, styles

FLOW = "FTextLayout::FlowLayout"
MODEL, VIEW, CANDIDATE = "FTextLayout::FLineModel", "FTextLayout::FLineView", "FTextLayout::FBreakCandidate"
RULES = "Engine/Content/Localization/ICU/icudt53l/brkitr/line.brk"
# How wide the box is, as a share of the text in one line: a letter, some words, nearly all of it, and room enough.
SHARES = [0.02, 0.2, 0.35, 0.5, 0.8, 0.97, 1.5]


def texts():
    """(font package, draw scalar, shadow, text) of every text ARK's screens wrap."""
    out = set()
    for exports in packages([f for f in SCREENS.read_text().splitlines() if f and not f.startswith("#")]).values():
        for e in exports:
            p = {q["name"]: q["value"] for q in e["props"] if not q["index"]}
            if not isinstance(p.get("Text"), str) or not p["Text"] or not (p.get("AutoWrapText") or p.get("WrapTextAt")):
                continue
            shadow = p.get("ShadowOffset") or {}
            for font in styles({"style": p.get("WidgetStyle"), "own": {"Font": p.get("Font")}}):
                if m := re.search(r"'(/Game/[^.']+)", str(font.get("FontObject"))):
                    out.add((m[1], font.get("FontDrawScalar", 1.0), (shadow.get("X", 0.0), shadow.get("Y", 0.0)), p["Text"]))
    return sorted(out)


def reference(a, thing):
    """A `TSharedRef` to a thing nobody lets go of."""
    counts = a.alloc(24)
    a.write(counts, struct.pack("<ii", 1000, 1000))
    return struct.pack("<QQ", thing, counts)


def rules_file():
    at = next((d / RULES for d in sorted(ARK.iterdir()) if (d / RULES).exists()), None)
    if at is None:
        raise SystemExit(f"no folder of {ARK} has {RULES}: run `bun truth-pack/score.ts` once, it fetches it")
    return at.read_bytes()


def rules_in_memory(a, data):
    file = a.alloc(len(data))
    a.write(file, data)
    return file


def break_rules(a, file):
    """ARK's own iterator over the places a line may break at, on those rules (`rules_in_memory`)."""
    memory, wrong = a.alloc(0x40), a.alloc(4)
    a.write(memory + 8, struct.pack("<Q", file))
    rules = a.alloc(0x200)
    a.call("??0RuleBasedBreakIterator@icu_53@@QEAA@PEAUUDataMemory@@AEAW4UErrorCode@@@Z", rules, memory, wrong)
    if a.i32(wrong) > 0:
        raise SystemExit(f"ICU does not read {RULES}: error {a.i32(wrong)}")
    return rules


@family("wraps")
def wraps_family(a, s):
    asked = texts()
    files = {p: f"ShooterGame/Content/{p.removeprefix('/Game/')}.uasset" for p in {t[0] for t in asked}}
    exports = packages(list(files.values()))
    s.function(FLOW, "draw.scalar scale width shadow.x shadow.y font.height kerning characters breaks...", "x y lines from.to...")
    answer_font_calls(a)
    fonts = {p: Font(a, p, exports[f]) for p, f in files.items()}
    data = rules_file()
    held = a.alloc(16)

    def iterator(a):
        a.write(a.arg(1), a.read(held, 16))
        return a.arg(1)

    def copy(a):
        """`wcsncpy`: up to the end of the text, then zeros."""
        letters = b""
        while len(letters) < 2 * a.arg(2) and letters[-2:] != b"\0\0":
            letters += a.read(a.arg(1) + len(letters), 2)
        a.write(a.arg(0), letters.ljust(2 * a.arg(2), b"\0"))
        return a.arg(0)

    a.handlers["MSVCR120!wcsncpy"] = copy
    a.answer("uprv_malloc_53", lambda a: a.alloc(max(a.arg(0), 16)))
    a.answer("uprv_free_53", lambda a: None)
    a.set_global("FICUBreakIteratorManager::Singleton", struct.pack("<Q", a.alloc(16)))
    a.answer("FICUBreakIteratorManager::CreateLineBreakIterator", iterator)
    # Words are only what the cursor of a text being edited jumps over.
    a.answer("FICUBreakIteratorManager::CreateWordBreakIterator", iterator)
    a.answer("FICUBreakIteratorManager::DestroyIterator", lambda a: None)
    application = a.alloc(a.layouts.size("FSlateApplication"), "FSlateApplication")
    a.answer("FSlateApplication::Get", lambda a: application)
    renderer = a.alloc(a.layouts.size("FSlateRenderer"), "FSlateRenderer")
    a.write(application + a.layouts.field("FSlateApplication", "Renderer")[0], reference(a, renderer))

    drawn, lines, views = (a.layouts.field("FTextLayout", f)[0] for f in ("DrawSize", "LineModels", "LineViews"))
    candidates, ranged = a.layouts.field(MODEL, "BreakCandidates")[0], a.layouts.field(VIEW, "Range")[0]

    def ask(subject):
        package, scalar, shadow, text, scale = subject
        font = fonts[package]
        # A new one for each text: the last still holds the text before.
        a.write(held, reference(a, break_rules(a, rules_in_memory(a, data))))
        measure = a.alloc(a.layouts.size("FSlateFontMeasure"), "FSlateFontMeasure")
        a.write(measure, struct.pack("<Q", BASE + a.rva("FSlateFontMeasure::`vftable'")))
        a.write(measure + a.layouts.field("FSlateFontMeasure", "FontCache")[0], reference(a, font_cache(a)))
        a.write(renderer + a.layouts.field("FSlateRenderer", "FontMeasure")[0], reference(a, measure))
        style = a.alloc(a.layouts.size("FTextBlockStyle"), "FTextBlockStyle")
        a.call("??0FTextBlockStyle@@QEAA@XZ", style)
        info = style + a.layouts.field("FTextBlockStyle", "Font")[0]
        a.set(info, "FSlateFontInfo", "FontObject", font.at)
        a.set(info, "FSlateFontInfo", "FontDrawScalar", scalar)
        a.write(style + a.layouts.field("FTextBlockStyle", "ShadowOffset")[0], struct.pack("<ff", *shadow))
        letters = text.encode("utf-16-le")
        out = a.alloc(16)
        a.call("FSlateTextLayout::Create", out, style)
        layout = a.u64(out)
        marshaller = a.alloc(a.layouts.size("FPlainTextLayoutMarshaller"), "FPlainTextLayoutMarshaller")
        a.call("FPlainTextLayoutMarshaller::SetText", marshaller, array(a, letters + b"\0\0", len(letters) // 2 + 1), layout)
        a.set(layout, "FTextLayout", "Scale", float(scale))
        models = [a.u64(layout + lines) + k * a.layouts.size(MODEL) for k in range(a.i32(layout + lines + 8))]

        def flow(width):
            a.set(layout, "FTextLayout", "WrappingWidth", width)
            a.set(layout, "FTextLayout", "DirtyFlags", 1)
            a.call("FTextLayout::UpdateLayout", layout)
            return struct.unpack("<2f", a.read(layout + drawn, 8))

        whole = flow(0.0)[0] / scale
        starts, at = [], 0
        for m in models:
            line = a.wide(a.u64(a.u64(m))) if a.i32(a.u64(m) + 8) else ""
            starts.append(text.index(line, at))
            at = starts[-1] + len(line)
        table = [n for row in characters(font, struct.unpack(f"<{len(letters) // 2}H", letters)) for n in row]
        for share in SHARES:
            width = struct.unpack("<f", struct.pack("<f", whole * share))[0]
            x, y = flow(width)
            breaks = []
            for m, start in zip(models, starts):
                spot, count = a.u64(m + candidates), a.i32(m + candidates + 8)
                breaks += [start + a.i32(spot + k * a.layouts.size(CANDIDATE) + 4) for k in range(count)]
            ends = []
            for k in range(a.i32(layout + views + 8)):
                v = a.u64(layout + views) + k * a.layouts.size(VIEW)
                first, last = struct.unpack("<2i", a.read(v + ranged, 8))
                start = starts[a.i32(v + a.layouts.field(VIEW, "ModelIndex")[0])]
                ends += [start + first, start + last]
            s.add(FLOW, package.rsplit("/", 1)[1], [float(scalar), float(scale), width, float(shadow[0]), float(shadow[1]), max(r[3] for r in font.rows), font.kerning, len(letters) // 2, *table, *breaks],
                  [x, y, len(ends) // 2, *ends])

    s.each([(*t, scale) for t in asked for scale in SCALES], ask)

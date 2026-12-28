"""What ARK draws of every screen it has cooked: each picture and each text, in the order they are drawn, with its place, size,
clip and colour, on a glass of 1920 by 1080.

ARK's own constructors make the elements, the values of the screen's file are written in (`truth-pack/placed/ask.py` does both),
and ARK's own `SlatePrepass` and `SWidget::Paint` run over the whole screen, with its own fonts, font measure and rules for
where a line breaks. What it hands its renderer (`FSlateWindowElementList`) is the answer. It is the screen as its file has it:
before a script fills it in, with nothing under the mouse and the clock at zero.

This needs a copy of the program of its own for each screen, so it runs as a program beside the others: `screens` starts it.
"""
import hashlib
import importlib.util
import json
import multiprocessing
import os
import re
import struct
import subprocess
import sys
import time
from pathlib import Path

try:
    from ask import family
except ImportError:  # started by itself, beside the emulator's own files
    def family(_):
        return lambda f: f

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
PAINT = "SWidget::Paint"
GLASS = (1920.0, 1080.0)
# The one a text has that names none (`UTextBlock::UTextBlock`).
FONT = "/Engine/EngineFonts/Roboto51SlateFont.Roboto51SlateFont"
# How many texts one screen may break into lines.
READERS = 3000
# `tools/screen-files.sh` puts them there.
FILES = Path.home() / ".cache/openark/screens"


def cooked_screens():
    """Every cooked screen on the client's list."""
    rows = [line.split("\t") for line in (ROOT / "ark-client-list/stock.tsv").read_text().splitlines()]
    return sorted(r[1].split(" (")[0] for r in rows if r[0] == "cooked screen" and not r[2])


def file_of(package):
    if package.startswith("/Engine/"):
        return f"Engine/Content/{package.removeprefix('/Engine/')}.uasset"
    return f"ShooterGame/Content/{package.removeprefix('/Game/')}.uasset"


def let_run(ark, code, pattern):
    """Gives ARK's functions back what was answered for them: `code` is the program as it was loaded."""
    want = re.compile(pattern)
    for name in [n for n in ark.first_bytes if want.fullmatch(n)]:
        for rva, *_ in ark.by_name[name]:
            ark.uc.mem_write(0x140000000 + rva, code[rva:rva + 5])
        del ark.handlers[name]
    ark.uc.ctl_flush_tb()


def drawn(ark, placed, screen, classes, rubbish, change=None, stand=None):
    """What ARK draws of one screen, one after the other. `change` is told of the screen once it stands, and what is drawn after it
    is the answer; of several changes, one after the other, there are as many. `stand`
    is told of it before its first frame."""
    ark.rubbish, ark.texts_read = rubbish, 0
    s = placed.Screen(ark, screen["objects"], classes)
    root = s.make(screen["root"])
    ret = ark.alloc(16)
    ark.call("UWidget::TakeWidget", root, ret)
    top = ark.u64(ret)
    # What of a picture is on the graphics card is what a canvas draws with.
    resources, held = {}, ark.layouts.field("UTexture", "Resource")[0]
    for ref, thing in ark.pictures.items():
        if not ref.startswith("/Engine/EngineFonts") and "/Fonts/" not in ref:
            if not ark.u64(thing + held):
                on_card = ark.alloc(ark.layouts.size("FTexture2DResource"), "FTexture2DResource")
                ark.write(on_card, struct.pack("<Q", 0x140000000 + ark.rva("FTexture2DResource::`vftable'")))
                ark.write(thing + held, struct.pack("<Q", on_card))
            resources[ark.u64(thing + held)] = ref
    geometry = ark.alloc(0x34, "FGeometry")
    ark.write(geometry, struct.pack("<13f", *GLASS, 1, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0))
    glass = ark.alloc(16)
    ark.write(glass, struct.pack("<4f", 0, 0, *GLASS))
    style = ark.alloc(ark.layouts.size("FWidgetStyle"), "FWidgetStyle")
    ark.write(style, struct.pack("<12f", *[1.0] * 12))
    grid, parent = ark.alloc(16), ark.alloc(16)
    args = ark.alloc(ark.layouts.size("FPaintArgs"), "FPaintArgs")
    ark.write(args, struct.pack("<8xQQii2f4iQ", parent, grid, -1, 0, 0, 0, 0, 0, 1920, 1080, glass))
    out = ark.alloc(ark.layouts.size("FSlateWindowElementList"), "FSlateWindowElementList")
    # A text that wraps knows how wide it is only once it was drawn: ARK's second frame is the one that stays.
    s.top, s.paint_args, s.geometry, s.glass = top, args, geometry, glass
    if stand:
        stand(s)
    answers = []
    for step in [None, *(change if isinstance(change, list) else [change] if change else [])]:
        if step:
            step(s)
        for _ in range(2):
            for ready in getattr(s, "before_a_frame", ()):
                ready()
            ark.call("SWidget::SlatePrepass", top)
            ark.write(out, bytes(0x60))
            ark.call(PAINT, top, args, geometry, glass, glass, out, 0, style, 1)
        if step or not change:
            answers.append(told_drawn(ark, placed, out, resources))
    return (answers if isinstance(change, list) else answers[0]), sorted(set(s.unknown))


def told_drawn(ark, placed, out, resources):
    """Everything on ARK's list of what a frame draws."""
    if ark.i32(out + 0x58):
        raise placed.Unanswered("what is drawn after everything else")
    kinds = {v: k for k, v in ark.layouts.enum("FSlateDrawElement::EElementType").items()}
    names = {at: ref for ref, at in ark.pictures.items()}
    found = []
    data, count = ark.u64(out + 0x10), ark.i32(out + 0x18)
    for k in range(count):
        e = ark.read(data + 0x128 * k, 0x128)
        kind = kinds[struct.unpack_from("<I", e, 0x114)[0]]
        turned = struct.unpack_from("<6f", e, 0xD0)
        one = {"kind": kind.removeprefix("ET_"), "layer": struct.unpack_from("<I", e, 0x10C)[0], "size": struct.unpack_from("<2f", e, 0x100), "transform": turned, "scale": struct.unpack_from("<f", e, 0x108)[0],
               "clip": struct.unpack_from("<4f", e, 0xE8), "effects": struct.unpack_from("<I", e, 0x110)[0], "tint": struct.unpack_from("<4f", e, 0), "free": e[0x118]}
        if one["kind"] == "Text":
            length = struct.unpack_from("<i", e, 0x70)[0]
            font = struct.unpack_from("<Q", e, 0x48)[0]
            one |= {"text": ark.read(struct.unpack_from("<Q", e, 0x68)[0], 2 * max(length - 1, 0)).decode("utf-16-le"), "font": names.get(font), "scalar": struct.unpack_from("<f", e, 0x50)[0]}
            if not font:
                # A font file and how many points large.
                one |= {"font": "/Engine/" + name_text(ark, struct.unpack_from("<Q", e, 0x58)[0]), "points": struct.unpack_from("<i", e, 0x60)[0]}
        elif one["kind"] in ("Box", "Border"):
            b = ark.read(struct.unpack_from("<Q", e, 0x30)[0], 0x78)
            thing = struct.unpack_from("<Q", b, 0x60)[0]
            one |= {"picture": names.get(thing, "?" if thing else None), "file": None if thing else name_text(ark, struct.unpack_from("<Q", b, 0x68)[0]), "image": struct.unpack_from("<2f", b, 0), "margin": struct.unpack_from("<4f", b, 0xC), "as": b[8], "tiling": b[0x58], "mirroring": b[0x59]}
        elif one["kind"] == "Custom":
            canvas = ark.u64(struct.unpack_from("<Q", e, 0xB8)[0] + ark.layouts.field("FCustomCanvasWidgetElement", "Canvas")[0])
            one["corner"] = struct.unpack("<2i", ark.read(canvas + ark.layouts.field("FCanvas", "ViewRect")[0], 8))
            one["canvas"] = on_canvas(ark, placed, canvas, resources)
        found.append(one)
    return found


WHITE = "/Engine/WhiteTexture"


def on_canvas(ark, placed, canvas, names):
    """What an element that draws by itself put on its canvas, from first to last: every upright piece of a picture, by its corners."""
    at = lambda kind, field: ark.layouts.field(kind, field)[0]
    data, batch, mesh = "FCanvasBatchedElementRenderItem::FRenderData", "FBatchedElements", "FBatchedElements::FBatchedMeshElement"
    found = []
    # What is drawn without a picture has the engine's white one.
    names = {ark.u64(0x140000000 + ark.rva("GWhiteTexture")): WHITE, **names}
    layers = canvas + at("FCanvas", "SortedElements")
    for k in range(ark.i32(layers + 8)):
        items = ark.u64(layers) + 0x18 * k + 8
        for n in range(ark.i32(items + 8)):
            item = ark.u64(ark.u64(items) + 8 * n)
            if not ark.name_of(ark.u64(item)).startswith("FCanvasBatchedElementRenderItem::"):
                raise placed.Unanswered(f"{ark.name_of(ark.u64(item))} on a canvas")
            inside = ark.u64(item + 8)
            elements = inside + at(data, "BatchedElements")
            for other in ("LineVertices", "Points", "WireTris", "ThickLines", "Sprites", "QuadMeshElements"):
                if ark.i32(elements + at(batch, other) + 8):
                    raise placed.Unanswered(f"{other} on a canvas")
            # Arrays with room for their first few inside them: after that room is where more would be, and how many there are.
            vertices, meshes = elements + at(batch, "MeshVertices"), elements + at(batch, "MeshElements")
            corners = vertices if ark.i32(vertices + 0xD0) <= 4 else ark.u64(vertices + 0xC0)
            first = meshes if ark.i32(meshes + 0x70) <= 1 else ark.u64(meshes + 0x68)
            for m in (first + 0x68 * i for i in range(ark.i32(meshes + 0x70))):
                numbers, count = m + at(mesh, "Indices"), ark.i32(m + at(mesh, "Indices") + 0x18)
                numbers = numbers if count <= 6 else ark.u64(numbers + 0x10)
                # Two triangles are one upright piece of a picture.
                for v in range(0, count, 6):
                    four = [ark.read(corners + 0x30 * (ark.i32(m) + of), 0x30) for of in sorted(set(struct.unpack("<6H", ark.read(numbers + 2 * v, 12))))]
                    xs, ys, us, vs = zip(*(struct.unpack_from("<2f8x2f", c) for c in four))
                    if len(four) != 4 or len(set(xs)) > 2 or len(set(ys)) > 2:
                        raise placed.Unanswered("two triangles on a canvas that are no upright piece")
                    found.append({"picture": names.get(ark.u64(m + at(mesh, "Texture")), "?"), "blend": ark.i32(m + at(mesh, "BlendMode")), "at": (min(xs), min(ys), max(xs), max(ys)), "of": (min(us), min(vs), max(us), max(vs)), "tint": struct.unpack_from("<4f", four[0], 0x18)})
    return found


def name_text(ark, name):
    """What a name says, by ARK's own table of names."""
    entry = ark.u64(ark.u64(ark.names_at + 8 * (name // 16384)) + 8 * (name % 16384))
    return ark.wide(entry + 0x10) if ark.read(entry, 1)[0] & 1 else ark.text(entry + 0x10).decode()


def font_files(placed, ark, reader):
    """ARK's own FreeType opens each font file ARK ships; which one is asked for is then a look at its name."""
    library = ark.u64(reader + ark.layouts.field("FFreeTypeInterface", "FTLibrary")[0])
    faces = {}
    for file in sorted((FILES / "files/Engine/Content/Slate/Fonts").glob("*.ttf")):
        data = file.read_bytes()
        at, face = ark.alloc(len(data), note=file.name), ark.alloc(8)
        ark.write(at, data)
        if ark.call("FT_New_Memory_Face", library, at, len(data), 0, face) & 0xFFFFFFFF:
            raise SystemExit(f"FreeType does not open {file}")
        faces[f"slate/fonts/{file.name}".lower()] = ark.u64(face)

    def face(a):
        name = name_text(a, a.u32(a.arg(1)))
        # Some screens name a font of the machine they were made on ("Open Sans Regular"): ARK has no such file and gets no face.
        return faces.get(name.lower(), 0)
    ark.answer("FFreeTypeInterface::GetFontFace", face)


def prepare(placed, screens, mouse=False):
    """ARK's program as every screen finds it: started, with ARK's fonts, and with nothing answered for them. With a `mouse` ARK
    writes down what it could hit."""
    sys.path.insert(0, str(HERE))
    import text_questions as texts
    import wrap_questions as wraps
    texts.ARK = wraps.ARK = FILES
    answered, code = placed.engine.install, []

    def install(ark):
        code.append(bytes(ark.uc.mem_read(0x140000000, 0x391B000)))
        answered(ark)
    placed.engine.install = install
    ark = placed.image.Ark()
    ark.names_at = ark.call("FName::GetNames")

    def add_name(a, after=True):
        """A name is in ARK's own table when ARK made it, and in the emulator's when that did."""
        index, number = struct.unpack("<ii", a.read(a.arg(0), 8))
        text = a.name_of_index[index] if index in getattr(a, "name_of_index", ()) and index >= 100000 else name_text(a, index)
        text += f"_{number - 1}" if number else ""
        if after and a.i32(a.arg(1) + 8):
            text = a.wide(a.u64(a.arg(1))) + text
        raw = text.encode("utf-16-le") + b"\0\0"
        letters = a.alloc(len(raw), note="text")
        a.write(letters, raw)
        a.write(a.arg(1), struct.pack("<Qii", letters, len(text) + 1, len(text) + 1))
    ark.answer("?AppendString@FName@@QEBAXAEAVFString@@@Z", add_name)
    ark.answer("?ToString@FName@@QEBAXAEAVFString@@@Z", lambda a: add_name(a, False))
    ark.call("FCoreStyle::ResetToDefault")
    let_run(ark, code[0], r"(STextBlock|SEditableText|SMultiLineEditableText|SRichTextBlock)::ComputeDesiredSize|FSlateTextRun::(GetMaxHeight|GetBaseLine|Measure)|FICU.*BreakIterator::.*|FSlateApplication::Get")
    ark.answer("UObjectBaseUtility::GetInterfaceAddress", placed.engine._interface)
    # Where to go on from after a mistake in a font file; there is none, and going there would stop the question.
    ark.handlers[f"{placed.RUNTIME}!_setjmp"] = lambda a: 0
    # No setting of the computer's own is there.
    ark.handlers[f"{placed.RUNTIME}!getenv"] = lambda a: 0

    def where(which):
        def make(a):
            at = getattr(bytes(placed.text(a, a.arg(0), False)), which)(bytes([a.arg(1) & 0xFF]))
            return a.arg(0) + at if at >= 0 else 0
        return make

    def inside(a):
        at = a.text(a.arg(0)).find(a.text(a.arg(1)))
        return a.arg(0) + at if at >= 0 else 0
    ark.handlers[f"{placed.RUNTIME}!strstr"] = inside

    def wide_inside(a):
        at = a.wide(a.arg(0)).find(a.wide(a.arg(1)))
        return a.arg(0) + 2 * at if at >= 0 else 0
    ark.handlers[f"{placed.RUNTIME}!wcsstr"] = wide_inside

    def number(a):
        """`_wtof`: the number a text starts with."""
        found = re.match(r"\s*[-+]?(\d+\.?\d*|\.\d+)([eE][-+]?\d+)?", a.wide(a.arg(0)))
        return placed.image.Double(float(found[0]) if found else 0.0)
    ark.handlers[f"{placed.RUNTIME}!_wtof"] = number
    ark.handlers[f"{placed.RUNTIME}!strchr"], ark.handlers[f"{placed.RUNTIME}!strrchr"] = where("find"), where("rfind")
    ark.handlers[f"{placed.RUNTIME}!malloc"], ark.handlers[f"{placed.RUNTIME}!realloc"], ark.handlers[f"{placed.RUNTIME}!free"] = placed.memory, placed.more_memory, lambda a: None
    texts.answer_font_calls(ark)
    # A font an element names in a value of its own is a font too, whatever the value is called.
    refs = set(re.findall(r'"\w*Font": {"ref": "([^"]*)"', json.dumps(screens))) | set(re.findall(r'"FontObject": {"ref": "([^"]*)"', json.dumps(screens))) | {FONT}
    files = {r: file_of(r.split(".")[0]) for r in refs}
    exports = texts.packages(sorted(set(files.values()))) if files else {}
    for ref, file in files.items():
        ark.pictures[ref] = texts.Font(ark, ref, exports[file]).at

    def font(a):
        """The font a constructor asks for by name."""
        name = a.wide(a.u64(a.arg(0)))
        ref = next((r for r in refs if name in (r, r.split(".")[0])), None)
        if ref is None:
            raise placed.Unanswered(f"the font {name}")
        return a.pictures[ref]
    ark.answer("ConstructorHelpersInternal::FindOrLoadObject<UFont>", font)
    # What asks the application asks it for the time, for the way it writes and for how it measures a font.
    whole = ark.alloc(ark.layouts.size("FSlateApplication"), "FSlateApplication")
    ark.write(whole, ark.read(ark.call("FSlateApplicationBase::Get"), 8))
    renderer = ark.alloc(ark.layouts.size("FSlateRenderer"), "FSlateRenderer")
    ark.write(whole + ark.layouts.field("FSlateApplication", "Renderer")[0], wraps.reference(ark, renderer))
    measure = ark.alloc(ark.layouts.size("FSlateFontMeasure"), "FSlateFontMeasure")
    ark.write(measure, struct.pack("<Q", 0x140000000 + ark.rva("FSlateFontMeasure::`vftable'")))
    let_run(ark, code[0], r"FFreeTypeInterface::FFreeTypeInterface")
    cache = texts.font_cache(ark)
    ark.write(measure + ark.layouts.field("FSlateFontMeasure", "FontCache")[0], wraps.reference(ark, cache))
    font_files(placed, ark, ark.u64(cache + ark.layouts.field("FSlateFontCache", "FTInterface")[0]))
    ark.write(renderer + ark.layouts.field("FSlateRenderer", "FontMeasure")[0], wraps.reference(ark, measure))
    for get in ("FSlateApplicationBase::Get", "FSlateApplication::Get"):
        ark.answer(get, lambda a: whole)
    # Unicode's rules for where a line may break: a reader of its own for each text, which holds that text.
    rules = wraps.rules_in_memory(ark, wraps.rules_file())
    ark.answer("uprv_malloc_53", lambda a: a.alloc(max(a.arg(0), 16)))
    ark.answer("uprv_free_53", lambda a: None)
    ark.set_global("FICUBreakIteratorManager::Singleton", struct.pack("<Q", ark.alloc(16)))
    ark.break_rules = lambda: wraps.reference(ark, wraps.break_rules(ark, rules))

    def iterator(a):
        if ark.texts_read >= READERS:
            raise placed.Unanswered("more texts than readers were made for")
        k, ark.texts_read = ark.texts_read, ark.texts_read + 1
        a.write(a.arg(1), ark.readers[k])
        return a.arg(1)
    ark.readers = [ark.break_rules() for _ in range(READERS)]
    for kind in ("Line", "Word"):
        ark.answer(f"FICUBreakIteratorManager::Create{kind}BreakIterator", iterator)
    ark.answer("FICUBreakIteratorManager::DestroyIterator", lambda a: None)

    def picture(a):
        """A picture a text names: it is there, as in the game, where `UPrimalGlobals` lets a text load it."""
        name = a.wide(a.arg(2))
        return placed.Screen(a, {}, {}).object({"at": 0, "ref": re.sub(r"^\w+'(.*)'$", r"\1", name)})
    ark.answer("StaticFindObject", picture)
    def side(k):
        """How wide or high a picture on the graphics card is: as large as its file has it."""
        def make(a):
            ref = next(r for r, thing in ark.pictures.items() if ark.u64(thing + ark.layouts.field("UTexture", "Resource")[0]) == a.arg(0))
            if ref not in ark.picture_sizes:
                raise placed.Unanswered(f"the size of the picture {ref}")
            return ark.picture_sizes[ref][k]
        return make
    # The ones a list's button cuts at its corners (`tools/screen-files.sh`).
    ark.picture_sizes = {}
    pictures = [str(p.relative_to(FILES / "files")) for p in sorted((FILES / "files").glob("ShooterGame/Content/PrimalEarth/UI/**/Textures/*.uasset"))]
    for file, exports in texts.packages(pictures).items():
        for e in exports:
            size = next(q["value"] for q in e["props"] if q["name"] == "ImportedSize")
            ark.picture_sizes[f"/Game/{file.removeprefix('ShooterGame/Content/').removesuffix('.uasset')}.{e['name']}"] = (size["X"], size["Y"])
    ark.answer("FTexture2DResource::GetSizeX", side(0))
    ark.answer("FTexture2DResource::GetSizeY", side(1))
    # The world's clock stands still.
    world = ark.alloc(ark.layouts.size("UWorld"), "UWorld")
    for clock in ("DeltaTimeSeconds", "TimeSeconds"):
        ark.set(world, "UWorld", clock, 0.0)
    ark.answer("UShooterGameViewportClient::GetGameWorld", lambda a: world)
    # The canvas ARK's own drawing elements draw on, as its constructor leaves it.
    canvas = placed.engine.construct(ark, "UCanvas")
    ark.set(placed.engine.class_of(ark, "UCanvas"), "UClass", "ClassDefaultObject", placed.engine.construct(ark, "UCanvas"))
    ark.answer("DoGetCanvasByName", lambda a: canvas)

    def record(a):
        """What the mouse could hit is not asked here: the arguments go on as they are."""
        a.write(a.arg(1), a.read(a.arg(0), 0x40))
        return a.arg(1)
    if mouse:
        let_run(ark, code[0], r"SWidget::(HasKeyboardFocus|HasMouseCapture)")
    else:
        ark.answer("FPaintArgs::RecordHittestGeometry", record)
    return ark


def one_screen(job):
    package, screen = job
    began = time.time()
    try:
        got = []
        for rubbish in (b"", b"\x5a"):
            got.append(drawn(ARK, PLACED, screen, CLASSES, rubbish))
        (one, unknown), (two, _) = got
        if one != two:
            k = next((k for k, (x, y) in enumerate(zip(one, two)) if x != y), min(len(one), len(two)))
            return package, {"stopped": f"what is drawn number {k + 1} comes from memory ARK never filled"}, time.time() - began
        return package, {"drawn": one, "unknown": unknown}, time.time() - began
    except (PLACED.Unanswered, KeyError, RecursionError) as e:
        if os.environ.get("TRACE"):
            print(str(e), file=sys.stderr)
        return package, {"stopped": str(e)[:900]}, time.time() - began
    finally:
        ARK.layouts.save()


def load_placed():
    spec = importlib.util.spec_from_file_location("placed", ROOT / "truth-pack/placed/ask.py")
    placed = importlib.util.module_from_spec(spec)
    sys.modules["placed"] = placed
    spec.loader.exec_module(placed)
    write = placed.Screen.write

    def with_names(self, at, size, decl, value, what):
        """A name decides no place, but it does decide which font file a text is drawn with."""
        if decl.removeprefix("struct ").removeprefix("class ") == "FName" and isinstance(value, str):
            raw = (value + "\0").encode("utf-16-le")
            letters = self.ark.alloc(len(raw), note=what)
            self.ark.write(letters, raw)
            return self.ark.call("?Init@FName@@AEAAXPEB_WHW4EFindName@@_NH@Z", at, letters, 0, 1, 1, -1)
        return write(self, at, size, decl, value, what)
    placed.Screen.write = with_names

    def file_there(ark):
        """ARK looks for a font under its own content and then under the engine's. A font of the machine a screen was made on
        is in neither, nor is a path that leads out of them (`../../../Engine/Content/...`)."""
        return 0x80 if ark.wide(ark.arg(0)) in placed.FONTS else 0xFFFFFFFF
    placed.file_there = file_there
    return placed


def objects_of(packages):
    """What each file is made of, by the reader the score has of its own."""
    script = f"""const {{ objectsOf }} = await import("./truth-pack/screens.ts"); const files = JSON.parse(await Bun.stdin.text());
console.log(JSON.stringify(Object.fromEntries(files.map((f) => [f, objectsOf(require("fs").readFileSync("{FILES}/files/" + f))]))));"""
    run = subprocess.run(["bun", "-e", script], cwd=ROOT, input=json.dumps([file_of(p) for p in packages]), capture_output=True, text=True)
    if run.returncode:
        raise SystemExit(run.stderr[-2000:])
    return json.loads(run.stdout.splitlines()[-1])


# What is told of each thing drawn, in this order: how many things the screen draws, what this one is, its place and how it is turned,
# its clip, its colour and look, what it shows (a picture, or a text and its font, as numbers made of their names), and how the
# picture is cut and as large as what (a text: how large its letters are, and the points of a font file).
TOLD = ("all kind layer width height scale xx xy yx yy x y clip.left clip.top clip.right clip.bottom red green blue alpha disabled"
        " shows font as tiling mirroring cut.left cut.top cut.right cut.bottom size.x size.y")
KINDS = {"Box": 0, "Border": 1, "Text": 2, "Tile": 3}


def number_of(name):
    """A name as a whole number a float holds: FNV-1a over its small letters, cut down to seven digits."""
    if not name:
        return 0
    h = 0x811C9DC5
    for byte in name.encode():
        h = (h ^ byte) * 0x01000193 & 0xFFFFFFFF
    return h % 9999991 or 1


def number_text(v):
    """A number as `answers/` has it."""
    return f"{struct.unpack('<I', struct.pack('<f', v))[0]:08x}" if isinstance(v, float) else str(v)


def package_of(ref):
    return ref.split(".")[0].lower() if ref else ""


def told(drawn):
    """The things of a screen as rows of numbers, from the lowest layer up."""
    rows = []
    for e in sorted(drawn, key=lambda e: e["layer"]):
        place = [*map(float, e["size"]), float(e["scale"]), *map(float, e["transform"])]
        clip, tint = list(map(float, e["clip"])), list(map(float, e["tint"]))
        if e["kind"] == "Custom":
            # Each picture on a canvas, from the canvas's own corner; an empty canvas shows nothing.
            for t in e["canvas"]:
                (x, y, x1, y1), of = t["at"], list(map(float, t["of"]))
                rows.append([KINDS["Tile"], e["layer"], x1 - x, y1 - y, 1.0, 1.0, 0.0, 0.0, 1.0, e["corner"][0] + x, e["corner"][1] + y, *clip, *map(float, t["tint"]), 0, number_of(package_of(t["picture"])), 0, t["blend"], 0, 0, *of, 0.0, 0.0])
            continue
        if e["kind"] == "Text":
            shows = [number_of(e["text"]), number_of(package_of(e["font"])), 0, 0, 0, 0.0, 0.0, 0.0, 0.0, float(e["scalar"]), float(e.get("points", 0))]
        elif e["kind"] in ("Box", "Border"):
            shows = [number_of(package_of(e["picture"] or (f"/Engine/{e['file']}" if e["file"] and e["file"] != "None" else None))), 0, e["as"], e["tiling"], e["mirroring"], *map(float, e["margin"]), *map(float, e["image"])]
        else:
            raise SystemExit(f"a {e['kind']} is drawn, which is not told yet")
        rows.append([KINDS[e["kind"]], e["layer"], *place, *clip, *tint, e["effects"], *shows])
    # Nothing drawn is an answer too.
    return [[len(rows), *r] for r in rows] or [[0] * len(TOLD.split(" "))]


@family("screens")
def screens_family(a, s):
    out = Path("/var/tmp/stock-answers/screens-drawn.jsonl")
    subprocess.run([sys.executable, __file__, str(out)], check=True)
    s.function(PAINT, "glass.width glass.height number", TOLD, code=False)
    for line in sorted(out.read_text().splitlines()):
        package, answer = json.loads(line)
        if "stopped" in answer:
            s.missed.append(f"%! {package}\t{answer['stopped'].split(' < ')[0]}")
            continue
        for k, row in enumerate(told(answer["drawn"])):
            s.add(PAINT, package, [*GLASS, k], row)
        s.proves(PAINT, package, [package])


if __name__ == "__main__":
    # <answers.jsonl> [<part of a screen's name>]
    where = Path(sys.argv[1])
    PLACED = load_placed()
    packages = cooked_screens()
    keep = Path("/var/tmp/stock-answers/screen-objects.json")
    if keep.exists() and set(json.loads(keep.read_text())) == {file_of(p) for p in packages}:
        objects = json.loads(keep.read_text())
    else:
        objects = objects_of(packages)
        keep.write_text(json.dumps(objects))
    screens = {p: objects[file_of(p)] for p in packages}
    CLASSES = {p.rsplit("/", 1)[1] + "_C": s for p, s in screens.items()}
    wanted = sorted(((p, s) for p, s in screens.items() if len(sys.argv) < 3 or re.search(sys.argv[2], p)), key=lambda s: -len(s[1]["objects"]))
    ARK = prepare(PLACED, {p: s for p, s in screens.items()})
    with multiprocessing.get_context("fork").Pool(os.cpu_count(), maxtasksperchild=1) as pool, where.open("w") as out:
        for package, answer, took in pool.imap_unordered(one_screen, wanted):
            print(json.dumps([package, answer]), file=out, flush=True)
            print(f"{took:6.1f} s {package}: " + (f"STOPPED {answer['stopped']}" if "stopped" in answer else f"{len(answer['drawn'])} drawn {answer['unknown'][:5] or ''}"), file=sys.stderr, flush=True)

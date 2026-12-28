"""Asks ARK's own client program where it puts every element of every screen, on a glass of 1920 by 1080:

    ask.py <screens.json> <answers.json> [<part of a screen's name>]

No game, window or graphics card. ARK's program is loaded into the emulator of `stock-answers/`. ARK's own constructors make
each element, the values its files give are written in, and ARK's own `UWidget::TakeWidget`, `SWidget::SlatePrepass` and
`SWidget::ArrangeChildren` do the rest. How large a text is depends on its font, which is another question: here every text
is 100 by 20, and whoever is compared with these answers is given the same.
"""
import bisect
import hashlib
import json
import multiprocessing
import os
import re
import struct
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "stock-answers"))
import ark_image as image  # noqa: E402
import engine_calls as engine  # noqa: E402
from ark_image import BASE, Unanswered  # noqa: E402

image.PROGRAM = image.PROGRAM.with_name("ShooterGame.exe")
GLASS = (1920.0, 1080.0)
TEXT_SIZE = (100.0, 20.0)
RUNTIME = "MSVCR120"


# ---- what ARK's program finds when it starts ---------------------------------------------------------------------------

def start_at_zero(ark, e):
    """A global no start-up code sets is the zeros it is loaded with until ARK's code sets it. Each is noted."""
    try:
        return engine_initialise(ark, e)
    except Unanswered:
        rva = e.address - BASE
        start = ark.sorted[bisect.bisect_right(ark.sorted, rva) - 1]
        name = ark.names[start]
        size = max(size for at, size, *_ in ark.by_name[name] if at == start)
        ark.zeros.add(name if rva < start + max(size, 1) else "a function's own static")
        ark.write(e.address & ~7, bytes(8))


engine_initialise = image.Ark._initialise
image.Ark._initialise = start_at_zero


def text(ark, at, wide, most=1 << 20):
    out = []
    for k in range(most):
        v = int.from_bytes(ark.read(at + k * (2 if wide else 1), 2 if wide else 1), "little")
        if not v:
            break
        out.append(v)
    return out


def lower(t):
    return [v + 32 if 65 <= v <= 90 else v for v in t]


def compare(wide, fold, counted):
    def make(ark):
        most = ark.arg(2) if counted else 1 << 20
        x, y = text(ark, ark.arg(0), wide, most), text(ark, ark.arg(1), wide, most)
        if fold:
            x, y = lower(x), lower(y)
        return (x > y) - (x < y)
    return make


def find(last):
    def make(ark):
        at = [k for k, v in enumerate(text(ark, ark.arg(0), True)) if v == ark.arg(1) & 0xFFFF]
        return ark.arg(0) + 2 * at[-1 if last else 0] if at else 0
    return make


def copy(counted):
    def make(ark):
        t = text(ark, ark.arg(1), True, ark.arg(2) if counted else 1 << 20)
        t += [0] * (ark.arg(2) - len(t) if counted else 1)
        ark.write(ark.arg(0), struct.pack(f"<{len(t)}H", *t))
        return ark.arg(0)
    return make


def print_to(ark):
    """`_vsnwprintf(to, room, format, arguments)`"""
    form, at = ark.wide(ark.arg(2)), [ark.arg(3)]

    def one(m):
        if m[0] == "%%":
            return "%"
        v = ark.u64(at[0])
        at[0] += 8
        spec, kind, wide = re.sub("ll|I64|l|h", "", m[0]), m[0][-1], re.search("ll|I64", m[0])
        if kind in "sS":
            return (spec[:-1] + "s") % ark.wide(v)
        if kind in "di":
            return spec % int.from_bytes(struct.pack("<Q", v)[:8 if wide else 4], "little", signed=True)
        if kind in "uxX":
            return spec.replace("u", "d") % (v if wide else v & 0xFFFFFFFF)
        if kind in "fg":
            return spec % struct.unpack("<d", struct.pack("<Q", v))[0]
        raise Unanswered(f"a format of {form!r}")
    out = re.sub(r"%[-+0 #]*[\d.]*(?:ll|I64|l|h)?[a-zA-Z%]", one, form).encode("utf-16-le")
    if len(out) // 2 >= ark.arg(1):
        return -1
    ark.write(ark.arg(0), out + b"\0\0")
    return len(out) // 2


def asserts(ark):
    raise Unanswered(f'ARK asserts "{bytes(text(ark, ark.arg(0), False)).decode()}" at {ark.where()}')


def where_it_is(ark):
    here = "C:\\ARK\\ShooterGame\\Binaries\\Win64\\ShooterGame.exe"
    ark.write(ark.arg(1), (here + "\0").encode("utf-16-le"))
    return len(here)


def compare_texts(ark):
    """`FText::CompareTo`: ARK asks the language's own order, and only whether two are the same is used where screens are built."""
    x, y = (ark.wide(p) if (p := ark.u64(ark.u64(ark.arg(k) + 0x18))) else "" for k in (0, 1))
    return (x > y) - (x < y)


def break_iterator(m):
    def make(ark):
        ark.write(ark.arg(0), struct.pack("<Q", BASE + ark.rva(f"??_7FICU{m[1]}BreakIterator@@6B@")))
        return ark.arg(0)
    return make


def application(ark):
    """`FSlateApplicationBase::Get()`: only its clock (`GetCurrentTime`, the seventh of its functions) is answered."""
    ark.handlers["FSlateApplicationBase->GetCurrentTime"] = lambda a: image.Double(0.0)
    table = ark.alloc(8 * 80, note="FSlateApplicationBase's functions", zero=False)
    ark.write(table + 0x30, struct.pack("<Q", ark._slot("FSlateApplicationBase->GetCurrentTime")))
    one = ark.alloc(8, note="FSlateApplicationBase", zero=False)
    ark.write(one, struct.pack("<Q", table))
    ark.answer("FSlateApplicationBase::Get", lambda a: one)
    ark.answer("FSlateApplication::Get", lambda a: one)
    ark.answer_all(r"SWidget::SetToolTipText", lambda m: lambda a: None)
    # The system it runs on has no way of typing but the keyboard (`GetTextInputMethodSystem`).
    own = ark.read(BASE + ark.rva("??_7FWindowsApplication@@6BGenericApplication@@@"), 8 * 80)
    slot = struct.unpack("<80Q", own).index(BASE + ark.rva("FWindowsApplication::GetTextInputMethodSystem"))
    ark.handlers["GenericApplication->GetTextInputMethodSystem"] = lambda a: 0
    table = ark.alloc(8 * 80, note="GenericApplication's functions", zero=False)
    ark.write(table + 8 * slot, struct.pack("<Q", ark._slot("GenericApplication->GetTextInputMethodSystem")))
    system = ark.alloc(8, note="GenericApplication", zero=False)
    ark.write(system, struct.pack("<Q", table))
    ark.set_global("FSlateApplicationBase::PlatformApplication", struct.pack("<2Q", system, 0))


# The fonts in `Engine/Content/Slate/Fonts`, by the file list of ARK's free server (Steam depot 376031).
FONTS = {f"Slate/Fonts/{n}.ttf" for n in ("DefaultFont", "DroidSansFallback", "DroidSansMono", "LastResort", "NanumGothic", "Roboto-Bold", "Roboto-Light", "Roboto-Regular", "Sansation_Bold")}


def file_there(ark):
    """Whether ARK ships a file: told that a font is missing, `FCoreStyle::Create` makes no style at all."""
    path = ark.wide(ark.arg(0))
    if path not in FONTS:
        raise Unanswered(f"whether ARK ships {path}")
    return 0x80


def text_size(ark):
    """`ComputeDesiredSize() const` of what shows text: its answer goes where the caller says."""
    ark.write(ark.arg(1), struct.pack("<2f", *TEXT_SIZE))
    return ark.arg(1)


def memory(ark, first=0):
    """Memory ARK asks for. ARK copies parts of its styles it never filled, so it holds something: zeros the first time a screen is
    asked about and rubbish the second. A place that comes from any of it is not the same twice."""
    size = max(ark.arg(first), 1)
    at = ark.alloc(size, note="memory ARK allocated")
    if ark.rubbish:
        ark.write(at, ark.rubbish * size)
    return at


def more_memory(ark, first=0):
    old, size = ark.arg(first), ark.arg(first + 1)
    if not size:
        return 0
    new = memory(ark, first + 1)
    had = next((s for start, s, *_ in reversed(ark.objects) if start == old), 0) if old else 0
    if had:
        ark.write(new, ark.read(old, min(had, size)))
    return new


def text_of_the_program(ark):
    """A text written in ARK's program (`LOCTEXT`), untranslated."""
    raw = (ark.wide(ark.arg(1)) + "\0").encode("utf-16-le")
    letters, string = ark.alloc(len(raw)), ark.alloc(16, "FString")
    ark.write(letters, raw)
    ark.write(string, struct.pack("<Qii", letters, len(raw) // 2, len(raw) // 2))
    ark.set_args(ark.arg(0), string)
    return image.GoOn(BASE + ark.rva("FText::FromString"))


engine._malloc, engine._realloc = memory, more_memory


def install(ark):
    """ARK's own table of names is used, where a server's questions do with one of their own."""
    import capstone
    ark.zeros, ark.rubbish = set(), b""
    names = [ark.rva(f"FName::InitInternal_FindOrAddNameEntry<{c}>") for c in ("wchar_t", "char")]
    code = {at: ark.read(BASE + at, 5) for at in names}
    md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
    md.detail = True
    engine.NAMES_READY = next(op.address + op.size + op.disp - BASE for at, *_ in ark.by_name["FName::Init"] for op in md.disasm(ark.read(BASE + at, 200), BASE + at) if op.mnemonic == "cmp" and "byte ptr [rip" in op.op_str)
    engine_install(ark)
    for at, was in code.items():
        ark.uc.mem_write(BASE + at, was)
    ark.write(BASE + engine.NAMES_READY, b"\0")
    ark.set_global("GIsGameThreadIdInitialized", b"\1")
    ark.set_global("GGameThreadId", struct.pack("<I", 1))
    objects = BASE + ark.rva("GUObjectArray") + ark.layouts.field("FUObjectArray", "ObjObjects")[0]
    for field in ("NumChunks", "MaxChunks"):
        ark.set(objects, "FChunkedFixedUObjectArray", field, 1)
    say = ark.handlers
    say["KERNEL32!TryEnterCriticalSection"] = lambda a: 1
    say["KERNEL32!GetModuleFileNameW"] = where_it_is
    say["KERNEL32!GetFileAttributesW"] = file_there
    say["KERNEL32!GetLastError"] = lambda a: 2
    for name, wide, fold, counted in (("wcscmp", 1, 0, 0), ("_wcsicmp", 1, 1, 0), ("wcsncmp", 1, 0, 1), ("_wcsnicmp", 1, 1, 1), ("strcmp", 0, 0, 0), ("_stricmp", 0, 1, 0), ("strncmp", 0, 0, 1), ("_strnicmp", 0, 1, 1)):
        say[f"{RUNTIME}!{name}"] = compare(wide, fold, counted)
    say[f"{RUNTIME}!wcschr"], say[f"{RUNTIME}!wcsrchr"] = find(False), find(True)
    say[f"{RUNTIME}!wcscpy"], say[f"{RUNTIME}!wcsncpy"] = copy(False), copy(True)
    say[f"{RUNTIME}!towupper"] = lambda a: (a.arg(0) & 0xFFFF) - 32 * (97 <= a.arg(0) & 0xFFFF <= 122)
    say[f"{RUNTIME}!towlower"] = lambda a: (a.arg(0) & 0xFFFF) + 32 * (65 <= a.arg(0) & 0xFFFF <= 90)
    say[f"{RUNTIME}!toupper"], say[f"{RUNTIME}!tolower"] = say[f"{RUNTIME}!towupper"], say[f"{RUNTIME}!towlower"]
    say[f"{RUNTIME}!iswdigit"] = lambda a: int(48 <= a.arg(0) & 0xFFFF <= 57)
    say[f"{RUNTIME}!iswspace"] = lambda a: int(a.arg(0) & 0xFFFF in (9, 10, 11, 12, 13, 32))
    say[f"{RUNTIME}!_wtoi"] = lambda a: int(re.match(r"\s*[-+]?\d+|", "".join(map(chr, text(a, a.arg(0), True))))[0] or 0)
    say[f"{RUNTIME}!_vsnwprintf"] = print_to
    ark.answer("SWidget::SetDebugInfo", lambda a: None)
    # Keyboard shortcuts of a text field place nothing.
    ark.answer("TCommands<FGenericCommands>::Get", lambda a: a.alloc(a.layouts.size("FGenericCommands"), "FGenericCommands"))
    ark.answer_all(r"FUICommandList::MapAction", lambda m: lambda a: None)
    ark.answer("SEditableText::SetIMERegister", lambda a: None)
    # The screen as its file has it: what its script moves once it is open is not asked here.
    ark.answer("UClass::FindFunctionByName", lambda a: 0)
    ark.answer("UObject::ProcessEvent", lambda a: None)
    ark.answer_all(r"FText::CompareTo", lambda m: compare_texts)
    # A font can give its letters; reading from what is given stops the question.
    ark.answer("UObjectBaseUtility::GetInterfaceAddress", lambda a: 1)
    # Nothing has the keyboard or the mouse, and the clock stands at zero.
    ark.answer("SWidget::HasKeyboardFocus", lambda a: 0)
    ark.answer("SWidget::HasMouseCapture", lambda a: 0)
    application(ark)
    # Nothing is thrown away while a screen is asked about, so nothing has to be kept from it.
    ark.answer("FGCObject::StaticInit", lambda a: None)
    ark.answer_all(r"UGCObjectReferencer::(Add|Remove)Object", lambda m: lambda a: None)
    ark.set_global("FGCObject::GGCObjectReferencer", struct.pack("<Q", ark.alloc(ark.layouts.size("UGCObjectReferencer"), "UGCObjectReferencer")))
    # Where a line may break is asked only when a text's own size is worked out, which is not asked here.
    ark.answer_all(r"FICU(Word|Line)BreakIterator::FICU(Word|Line)BreakIterator", break_iterator)
    ark.answer_all(r"FICUBreakIterator::(~FICUBreakIterator|SetString|ClearString)", lambda m: lambda a: None)
    ark.answer_all(r"FICUBreakIterator::(MoveTo\w+|ResetTo\w+|GetCurrentPosition)", lambda m: lambda a: -1)
    # What a list's button draws itself on: it is only kept.
    ark.answer("DoGetCanvasByName", lambda a: a.alloc(a.layouts.size("UCanvas"), "UCanvas"))
    # The language is the one the files are in, so no font is swapped for another.
    ark.answer("UEngine::CheckFontRedirection", lambda a: a.arg(0))
    # No translations are installed: every text is the one in the file.
    ark.answer("FInternationalization::Initialize", lambda a: None)
    ark.answer_all(r"FPaths::\w*ContentDir", lambda m: engine._no_string)
    ark.answer_all(r"FDebug::(AssertFailed|Ensure\w*|LogAssert\w*)", lambda m: asserts)
    ark.answer_all(r"(STextBlock|SEditableText|SMultiLineEditableText|SRichTextBlock)::ComputeDesiredSize", lambda m: text_size)
    ark.answer("FSlateTextRun::GetMaxHeight", lambda a: TEXT_SIZE[1])
    ark.answer("FSlateTextRun::GetBaseLine", lambda a: 0.0)
    ark.answer("FSlateTextRun::Measure", text_size)
    ark.answer("FInternationalization::ForUseOnlyByLocMacroAndGraphNodeTextLiterals_CreateText", text_of_the_program)
    ark.pictures = {}


engine_install = engine.install
engine.install = install


# ---- ARK's own objects, with the values of its files -------------------------------------------------------------------

def field_of(ark, kind, name, at=0):
    """The class or one of its bases that has the field, and where that part of the object starts."""
    try:
        _, fields, bases = ark.layouts.of(kind)
    except Unanswered:
        return None
    if name in fields:
        return kind, at, fields[name]
    for offset, base in bases:
        found = field_of(ark, base, name, at + offset)
        if found:
            return found
    return None


class Screen:
    def __init__(self, ark, objects, classes, inside=()):
        self.ark, self.objects, self.classes, self.inside = ark, objects, classes, inside
        self.made, self.unknown = {}, []

    def make(self, at):
        """The object ARK's file has at `at`, made once."""
        if at in self.made:
            return self.made[at]
        o = self.objects[str(at)]
        kind = o["kind"]
        native = "U" + kind if not kind.endswith("_C") else "UUserWidget"
        obj = self.made[at] = engine.construct(self.ark, native)
        if native == "UUserWidget":
            self.ark.set(obj, native, "bInitialized", True)
        for name, value in o["values"].items():
            self.put(obj, native, name, value, kind.endswith("_C"))
        if kind.endswith("_C") and kind in self.classes and kind not in self.inside:
            within = Screen(self.ark, self.classes[kind]["objects"], self.classes, (*self.inside, kind))
            # As `UWidgetBlueprintGeneratedClass::InitializeWidget` leaves it: the first of its parts is what it shows.
            parts = self.ark.alloc(8, note="UUserWidget.Components")
            self.ark.write(parts, struct.pack("<Q", within.make(self.classes[kind]["root"])))
            self.ark.write(obj + self.ark.layouts.field("UUserWidget", "Components")[0], struct.pack("<Qii", parts, 1, 1))
            self.unknown += within.unknown
        return obj

    def put(self, obj, kind, name, value, of_script=False):
        found = field_of(self.ark, kind, name)
        if not found:
            # A Blueprint's own variable is nothing ARK's program reads.
            if not of_script:
                self.unknown.append(f"{kind}.{name}")
            return
        owner, at, (offset, size, _, nbits, decl) = found
        if nbits:
            return self.ark.set(obj + at, owner, name, value)
        self.write(obj + at + offset, size, re.sub(rf"\s*{re.escape(name)}(\[\d+\])?;?$", "", decl), value, f"{kind}.{name}")

    def write(self, at, size, decl, value, what):
        ark = self.ark
        decl = re.sub(r"^(const|struct|class|enum) ", "", decl)
        if isinstance(value, dict) and "at" in value and "ref" in value:
            return ark.write(at, struct.pack("<Q", self.object(value)))
        if value is None:
            return ark.write(at, bytes(8))
        array = re.match(r"TArray<(.*),TSizedDefaultAllocator<32> ?>$", decl)
        if array and isinstance(value, list):
            inner = array[1].strip()
            if inner in ("FString", "FText", "FName"):
                return None
            each = 8 if inner.endswith("*") else {"float": 4, "int": 4, "bool": 1}.get(inner) or ark.layouts.size(inner)
            data = ark.alloc(max(each * len(value), 1), note=what)
            for k, v in enumerate(value):
                self.write(data + each * k, each, inner, v, what)
            return ark.write(at, struct.pack("<Qii", data, len(value), len(value)))
        if isinstance(value, dict):
            for name, v in value.items():
                self.put(at, decl, name, v)
            return None
        if isinstance(value, bool):
            return ark.write(at, bytes([value]))
        if isinstance(value, str):
            enum = re.match(r"TEnumAsByte<(?:enum )?(.*?) ?>$", decl)
            if enum:
                values = ark.layouts.enum(enum[1]) or ark.layouts.enum(enum[1].split("::")[0])
                if value not in values:
                    raise Unanswered(f"{what}: {enum[1]} has no {value}")
                return ark.write(at, bytes([values[value]]))
            if decl in ("FString", "FText"):
                raw = (value + "\0").encode("utf-16-le")
                letters = ark.alloc(len(raw), note=what)
                ark.write(letters, raw)
                string = at if decl == "FString" else ark.alloc(16, "FString")
                ark.write(string, struct.pack("<Qii", letters, len(raw) // 2, len(raw) // 2))
                if decl == "FText":
                    ark.call("FText::FromString", at, string)
            # A name decides no place.
            return None
        if decl == "float":
            return ark.write(at, struct.pack("<f", value))
        return ark.write(at, (int(value) & ((1 << 8 * size) - 1)).to_bytes(size, "little"))

    def object(self, ref):
        if str(ref["at"]) in self.objects:
            return self.make(ref["at"])
        if ref["at"] > 0:
            return 0
        # A picture, a material or a font: something to point at.
        ark = self.ark
        if ref["ref"] not in ark.pictures:
            obj = ark.alloc(ark.layouts.size("UTexture2D"), "UTexture2D", ref["ref"])
            ark.set(obj, "UTexture2D", "Class", engine.class_of(ark, "UTexture2D"))
            engine.register(ark, obj)
            ark.pictures[ref["ref"]] = obj
        return ark.pictures[ref["ref"]]


def place(ark, widget, geometry, shown, found):
    """Walks what ARK arranged: every layout object, its place on the glass, and what it holds."""
    x, y = struct.unpack("<2f", geometry[12:20])
    w, h, scale = struct.unpack("<3f", geometry[:12])
    found.setdefault(widget, (x, y, w * scale, h * scale))
    given = ark.alloc(0x34, "FGeometry")
    ark.write(given, geometry)
    out = ark.alloc(0x18, "FArrangedChildren")
    ark.write(out, struct.pack("<I", shown))
    ark.call("SWidget::ArrangeChildren", widget, given, out)
    data, n = ark.u64(out + 8), ark.u32(out + 16)
    for k in range(n):
        one = ark.read(data + 0x48 * k, 0x48)
        place(ark, struct.unpack_from("<Q", one, 0x38)[0], one[:0x34], shown, found)


def ask(ark, screen, classes, rubbish):
    ark.rubbish = rubbish
    s = Screen(ark, screen["objects"], classes)
    root = s.make(screen["root"])
    ret = ark.alloc(16)
    ark.call("UWidget::TakeWidget", root, ret)
    top = ark.u64(ret)
    ark.call("SWidget::SlatePrepass", top)
    found = {}
    # The pass before has used this value, so ARK's start-up code has set it.
    collapsed = ark.u32(BASE + ark.rva("EVisibility::Collapsed"))
    if bin(collapsed).count("1") != 1:
        raise Unanswered(f"collapsed is {collapsed:#x}, not one bit")
    place(ark, top, struct.pack("<13f", *GLASS, 1, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0), 0xFF & ~collapsed, found)
    out = {}
    for at, obj in s.made.items():
        o = screen["objects"][str(at)]
        if o["kind"].endswith("Slot"):
            continue
        own = ark.u64(obj + ark.layouts.field("UWidget", "MyGCWidget")[0]) or ark.u64(obj + ark.layouts.field("UWidget", "MyWidget")[0])
        out[o["name"]] = [round(v, 3) for v in found[own]] if own in found else None
    return out, sorted(set(s.unknown))


def both(job):
    name, screen = job
    began = time.time()
    try:
        (one, unknown), (two, _) = (ask(ARK, screen, CLASSES, rubbish) for rubbish in (b"", b"\x5a"))
    except (Unanswered, KeyError, RecursionError) as e:
        return name, {"stopped": str(e)[:600]}, round(time.time() - began, 1)
    finally:
        # This copy of the program ends here, and what it looked up in the symbol file with it.
        ARK.layouts.save()
    return name, {"placed": {k: v if v == two[k] else "from memory ARK never filled" for k, v in one.items()}, "unknown": unknown}, round(time.time() - began, 1)


def kept(screens):
    """Where the answers of exactly this program and these screens are kept as they come: a run that is cut off goes on from there."""
    code = [Path(__file__).read_bytes()] + [Path(m.__file__).read_bytes() for m in (image, engine)]
    return image.KEEP / f"placed-{hashlib.sha256(b''.join(code) + json.dumps(screens).encode()).hexdigest()[:16]}.jsonl"


if __name__ == "__main__":
    screens = json.loads(Path(sys.argv[1]).read_text())
    CLASSES = {re.sub(r"^.*/|\.uasset$", "", f) + "_C": s for f, s in screens.items()}
    wanted = {f: s for f, s in screens.items() if len(sys.argv) < 4 or re.search(sys.argv[3], f)}
    file = kept(screens)
    got = dict(json.loads(line) for line in file.read_text().splitlines()) if file.exists() else {}
    left = sorted(((f, s) for f, s in wanted.items() if f not in got), key=lambda s: -len(s[1]["objects"]))
    if left:
        ARK = image.Ark()
        ARK.call("FCoreStyle::ResetToDefault")
        # Every screen gets a copy of the program as it is now: ARK keeps what it makes for all of them.
        with multiprocessing.get_context("fork").Pool(os.cpu_count(), maxtasksperchild=1) as pool, file.open("a") as keep:
            for name, answer, took in pool.imap_unordered(both, left):
                got[name] = answer
                print(json.dumps([name, answer]), file=keep, flush=True)
                said = "STOPPED " + answer["stopped"] if "stopped" in answer else f"{sum(isinstance(v, list) for v in answer['placed'].values())} of {len(answer['placed'])} placed {answer['unknown'][:6] or ''}"
                print(f"{took:6} s {name.split('/')[-1]}: {said}", file=sys.stderr, flush=True)
    Path(sys.argv[2]).write_text(json.dumps({f: got[f] for f in sorted(wanted)}, indent=0))

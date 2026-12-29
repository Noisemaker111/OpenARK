"""ARK writes numbers, dates and sentences for people with a text library (ICU) that reads its rules from files the server
ships. Its own start-up runs here on those files, so what a number looks like is ARK's answer, not ours."""
import re
import struct

from ark_image import BASE, Double, GoOn, Unanswered
from cooked import CONTENT
from engine_calls import _no_text

HOME = CONTENT.parent.parent / "Engine/Content/Localization/ICU"
# What it reads for a machine set to American English, as Steam's file lists name them.
FILES = (r"regex:^Engine/Content/Localization/ICU/icudt53l/((coll/)?[^/]*\.(icu|nrm)|(coll/|curr/|lang/|region/|zone/|brkitr/)?"
         r"(en|en_US|root|res_index|pool|likelySubtags|supplementalData|numberingSystems|plurals|metaZones|zoneinfo64|"
         r"timezoneTypes|windowsZones|keyTypeData|currencyNumericCodes|dayPeriods)\.res|brkitr/[a-z]*\.brk)$")


def here():
    return (HOME / "icudt53l/en_US.res").exists()


def _open(a):
    """A file of the library: (context, its handle, where it is, its name)."""
    name = a.text(a.arg(3)).decode().replace("\\", "/")
    path = HOME / name.split("ICU/")[-1].lstrip("/")
    if name not in a.library:
        data = path.read_bytes() if path.is_file() else None
        a.library[name] = data and a.alloc(len(data), note=f"text rules {path.name}", keep=True)
        if data:
            a.write(a.library[name], data)
    if not a.library[name]:
        return 0
    at = a.library[name]
    a.write(a.arg(1), struct.pack("<Q", at))
    a.write(a.arg(2), struct.pack("<Q", at))
    return 1


def _what_it_is(a, thing):
    """What the compiler wrote of a thing's class before its virtual functions: where the whole of it starts, its class and
    each class it is made of, with its place in the whole."""
    about = a.u64(a.u64(thing) - 8)
    _, inside, _, own, family = struct.unpack("<5I", a.read(about, 20))
    _, _, many, bases = struct.unpack("<4I", a.read(BASE + family, 16))
    each = [struct.unpack("<IIiii", a.read(BASE + at, 20)) for at in struct.unpack(f"<{many}I", a.read(BASE + bases, 4 * many))]
    return thing - inside, BASE + own, [(BASE + kind, place) for kind, _, place, _, _ in each]


def _as_a(a):
    """`dynamic_cast`: the part of a thing that is of a class, or nothing."""
    if not a.arg(0):
        return 0
    whole, _, made_of = _what_it_is(a, a.arg(0))
    return next((whole + place for kind, place in made_of if kind == a.arg(3)), 0)


def _windows_language(a):
    """What Windows calls its language, country and both."""
    word = {0x59: b"en", 0x5A: b"US", 0x5C: b"en-US"}[a.arg(1) & 0xFFFF] + b"\0"
    if a.arg(3) & 0xFFFFFFFF:
        a.write(a.arg(2), word)
    return len(word)


def _number(a, form, turn):
    """`strtol` and its like: the number a text starts with, and where it ends."""
    found = re.match(form, a.text(a.arg(0)))
    if a.arg(1):
        a.write(a.arg(1), struct.pack("<Q", a.arg(0) + (found.end() if found else 0)))
    return turn(found.group(1)) if found else turn(b"0")


def _whole(a):
    base = a.arg(2) & 0xFFFFFFFF
    if base != 10:
        a._stop(Unanswered(f"strtol of base {base}"))
    return max(-1 << 31, min((1 << 31) - 1, _number(a, rb"[ \t-\r]*([+-]?\d+)", int)))


def _written(a):
    """`sprintf`, whose numbers with a power of ten have at least three digits of it in Microsoft's C."""
    form, k = a.text(a.arg(1)).decode("latin-1"), 2

    def take():
        nonlocal k
        k += 1
        return a.arg(k - 1)

    def one(m):
        flags, wide, exact, kind = m.groups()
        if kind == "%":
            return "%"
        if wide == "*":
            wide = str(whole(take()))
        if exact == ".*":
            exact = "." + str(whole(take()))
        v = take()
        if kind in "eEfgG":
            v = struct.unpack("<d", struct.pack("<Q", v))[0]
            return re.sub(r"([eE][+-])(\d\d)$", r"\g<1>0\2", f"%{flags}{wide}{exact or ''}{kind}" % v)
        if kind in "di":
            return f"%{flags}{wide}{exact or ''}d" % whole(v)
        if kind in "uxX":
            return f"%{flags}{wide}{exact or ''}{'d' if kind == 'u' else kind}" % (v & 0xFFFFFFFF)
        if kind == "c":
            return chr(v & 0xFF)
        if kind == "s":
            return f"%{flags}{wide}{exact or ''}s" % a.text(v).decode("latin-1")
        raise Unanswered(f"sprintf of {form!r}")

    whole = lambda v: struct.unpack("<i", struct.pack("<I", v & 0xFFFFFFFF))[0]
    out = re.sub(r"%([-+ #0]*)(\*|\d*)(\.\*|\.\d*)?(\w|%)", one, form).encode("latin-1")
    a.write(a.arg(0), out + b"\0")
    return len(out)


def _c_text(a):
    """What the library asks of C for plain text, in the C locale."""
    c = "MSVCR120!"
    text = lambda a, k: a.text(a.arg(k))
    order = lambda one, two: (one > two) - (one < two)
    count = lambda a, k: a.arg(k) & 0xFFFFFFFF

    def put(a, at, what):
        a.write(at, what + b"\0")
        return a.arg(0)

    def found(a, at):
        return a.arg(0) + at if at >= 0 else 0

    a.handlers[c + "strcpy"] = lambda a: put(a, a.arg(0), text(a, 1))
    a.handlers[c + "strcat"] = lambda a: put(a, a.arg(0) + len(text(a, 0)), text(a, 1))
    a.handlers[c + "strncat"] = lambda a: put(a, a.arg(0) + len(text(a, 0)), text(a, 1)[:count(a, 2)])
    a.handlers[c + "strcmp"] = lambda a: order(text(a, 0), text(a, 1))
    a.handlers[c + "strncmp"] = lambda a: order(text(a, 0)[:count(a, 2)], text(a, 1)[:count(a, 2)])
    a.handlers[c + "_stricmp"] = lambda a: order(text(a, 0).lower(), text(a, 1).lower())
    a.handlers[c + "_strnicmp"] = lambda a: order(text(a, 0).lower()[:count(a, 2)], text(a, 1).lower()[:count(a, 2)])
    a.handlers[c + "strchr"] = lambda a: found(a, (text(a, 0) + b"\0").find(bytes([a.arg(1) & 0xFF])))
    a.handlers[c + "strrchr"] = lambda a: found(a, (text(a, 0) + b"\0").rfind(bytes([a.arg(1) & 0xFF])))
    a.handlers[c + "strstr"] = lambda a: found(a, text(a, 0).find(text(a, 1)))
    a.handlers[c + "memchr"] = lambda a: found(a, a.read(a.arg(0), a.arg(2)).find(bytes([a.arg(1) & 0xFF])))
    a.handlers[c + "tolower"] = lambda a: (a.arg(0) & 0xFF) + (32 if 65 <= a.arg(0) & 0xFF <= 90 else 0)
    a.handlers[c + "toupper"] = lambda a: (a.arg(0) & 0xFF) - (32 if 97 <= a.arg(0) & 0xFF <= 122 else 0)
    # Nobody set anything for the program before it started.
    a.handlers[c + "getenv"] = lambda a: 0
    # Its rules in one single file: ARK ships them one by one.
    a.handlers[c + "fopen"] = lambda a: 0
    # It copies whole things of which it never set every field, so its memory starts as zeros.
    a.answer("uprv_malloc_53", lambda a: a.alloc(max(a.arg(0), 1), note="memory of the text library"))
    # A server machine keeps the world's time.
    a.answer("uprv_tzset_53", lambda a: None)
    a.answer("uprv_timezone_53", lambda a: 0)
    zone = a.alloc(8, note="the machine's time zone", keep=True)
    a.write(zone, b"Etc/UTC\0")
    a.answer("uprv_tzname_53", lambda a: zone)
    # The same moment as the engine's clock here: the first of January 2026, counted in tenths of microseconds since 1601.
    a.handlers["KERNEL32!GetSystemTimeAsFileTime"] = lambda a: a.write(a.arg(0), struct.pack("<Q", 134116992000000000))
    a.handlers["KERNEL32!GetLocaleInfoA"] = _windows_language
    for name in ("GetThreadLocale", "GetUserDefaultLCID", "GetSystemDefaultLCID", "GetUserDefaultLangID"):
        a.handlers["KERNEL32!" + name] = lambda a: 0x409
    a.handlers[c + "strtol"] = _whole
    a.handlers[c + "sprintf"] = _written
    a.handlers[c + "strtod"] = lambda a: Double(_number(a, rb"[ \t-\r]*([+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?)", float))
    a.handlers[c + "atof"] = lambda a: Double(float((re.match(rb"[ \t-\r]*([+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?)", text(a, 0)) or [0, 0])[1]))
    a.handlers[c + "__RTDynamicCast"] = _as_a
    a.handlers[c + "__RTtypeid"] = lambda a: _what_it_is(a, a.arg(0))[1]
    a.handlers[c + "atoi"] = lambda a: int((re.match(rb"[ \t-\r]*([+-]?\d+)", text(a, 0)) or [0, 0])[1])
    a.handlers[c + "isdigit"] = lambda a: int(48 <= a.arg(0) & 0xFF <= 57)
    a.handlers[c + "isspace"] = lambda a: int(a.arg(0) & 0xFF in b" \t\n\v\f\r")


def start(a, *, directory="Content/Localization/ICU"):
    """`FInternationalization::Initialize`, for a machine set to American English. ARK makes every language of the world
    ready; only the machine's own is ever asked for, so that is the one it is told of."""
    a.library, a.keeping = {}, True
    _c_text(a)
    a.answer("FICUDataCallbacks::OpenDataFile", _open)
    a.answer("FICUDataCallbacks::CloseDataFile", lambda a: None)
    # The game's own folder holds no rules, the engine's does (folders are named from the program's here).
    a.answer("FFileManagerGeneric::DirectoryExists", lambda a: int(a.wide(a.arg(1)) == directory))
    english = a.alloc(a.layouts.size("icu_53::Locale"), note="the languages there are", keep=True)
    word = a.alloc(8, note="en_US", keep=True)
    a.write(word, b"en_US\0")

    def languages(a):
        a.write(a.arg(0), struct.pack("<i", 1))
        return english

    a.answer("icu_53::Locale::getAvailableLocales", languages)
    a.call("??0Locale@icu_53@@QEAA@PEBD000@Z", english, word, 0, 0, 0)
    library = a.alloc(a.layouts.size("FInternationalization"), "FInternationalization", note="the text library")
    a.call("FInternationalization::FInternationalization", library)
    a.set_global("FInternationalization::Instance", struct.pack("<Q", library))
    a.call("FInternationalization::Initialize", library)
    if not a.get(library, "FInternationalization", "bIsInitialized"):
        raise Unanswered("the text library did not start")
    # A text made from what a script says is a real one: with no other language loaded, just those words. The list of all
    # texts outlives a class, so what is made while one is built, before its first question, stays without.
    made = a.original("FInternationalization::ForUseOnlyByLocMacroAndGraphNodeTextLiterals_CreateText")
    a.answer("FInternationalization::ForUseOnlyByLocMacroAndGraphNodeTextLiterals_CreateText", lambda a: GoOn(made) if a.texts else _no_text(a))
    a.texts = True
    first = a.alloc(a.layouts.size("FText"), note="the first text")
    words = a.call("FTextLocalizationManager::Get")
    for said in ("bIsInitialized", "bIsEnglish"):
        a.set(words, "FTextLocalizationManager", said, 1)
    a.call("FInternationalization::ForUseOnlyByLocMacroAndGraphNodeTextLiterals_CreateText", first, *(3 * [a.empty_text]))
    a.keeping = a.texts = False

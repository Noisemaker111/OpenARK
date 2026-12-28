"""How large ARK's own measure says a text is: every font, size and text on ARK's screens (`truth-pack/screens.txt`).

`FSlateFontMeasure::MeasureStringInternal` adds up what the font says of each character, and a cooked font answers from the table
in its file (`UFont::GenerateRenderData`). Its picture is only copied along, so a blank one of the same size stands in for it.
The inputs carry what the table says of the characters in the text (`characters...`: code, width and height of each), so ours is asked without any game file.
"""
import json
import os
import re
import struct
import subprocess
from pathlib import Path

from ask import array, family
from engine_calls import construct

SCREENS = Path(__file__).parent.parent / "truth-pack/screens.txt"
ARK = Path(os.environ.get("ARK_FILES_AT", Path.home() / ".cache/openark-client-score/ark"))
# A screen as designed, one on a 1440p display, and one on a small window.
SCALES = [1.0, 1.3333334, 0.6666667]
MEASURE = "FSlateFontMeasure::MeasureStringInternal"


def packages(files):
    """The dump of each cooked file, by its path."""
    at = next((d for d in sorted(ARK.iterdir()) if all((d / f).exists() for f in files)), None) if ARK.exists() else None
    if at is None:
        raise SystemExit(f"no folder of {ARK} has {files[0]} and the rest: run `bun truth-pack/score.ts` once, it fetches them")
    run = subprocess.run(["openark", "asset", "dump", *(str(at / f) for f in files), "--json"], capture_output=True, text=True)
    rows = [json.loads(line) for line in run.stdout.splitlines() if line.startswith("{")]
    return {str(Path(r["path"]).relative_to(at)): r["exports"] for r in rows}


def styles(value):
    """Every `FSlateFontInfo` in a value."""
    if isinstance(value, dict):
        if isinstance(value.get("Font"), dict):
            yield value["Font"]
        for inner in value.values():
            yield from styles(inner)


def texts():
    """(font package, draw scalar, text) of everything ARK's screens write with a cooked font."""
    files = [f for f in SCREENS.read_text().splitlines() if f and not f.startswith("#")]
    out = set()
    for exports in packages(files).values():
        for e in exports:
            p = {q["name"]: q["value"] for q in e["props"] if not q["index"]}
            if not isinstance(p.get("Text"), str) or not p["Text"]:
                continue
            for font in styles({"style": p.get("WidgetStyle")}):
                if m := re.search(r"'(/Game/[^.']+)", str(font.get("FontObject"))):
                    out.add((m[1], font.get("FontDrawScalar", 1.0), p["Text"]))
    return sorted(out)


class Font:
    """A cooked font on the emulator's heap: ARK's constructor, the file's values, and ARK's own count of them."""

    def __init__(self, a, package, exports):
        p = {q["name"]: q["value"] for q in exports[0]["props"]}
        self.rows = [struct.unpack("<4iBi", bytes.fromhex(c["hex"])) for c in p["Characters"]]
        self.kerning = p.get("Kerning", 0)
        if p.get("IsRemapped") or any(k in p for k in ("FontCacheType", "ScalingFactor")):
            raise SystemExit(f"{package} says more of itself than is put on it here")
        self.at = construct(a, "UFont")
        characters = b"".join(struct.pack("<4iB3xi", *row) for row in self.rows)
        a.write(self.at + a.layouts.field("UFont", "Characters")[0], a.read(array(a, characters, len(self.rows)), 16))
        a.set(self.at, "UFont", "Kerning", self.kerning)
        pages = [e for e in exports if e["class"] == "Texture2D"]
        a.write(self.at + a.layouts.field("UFont", "Textures")[0], a.read(array(a, b"".join(struct.pack("<Q", page(a, e)) for e in pages), len(pages)), 16))
        a.call("UFont::CacheCharacterCountAndMaxCharHeight", self.at)


def page(a, export):
    """A font's picture: of its own size, and blank."""
    size = next(q["value"] for q in export["props"] if q["name"] == "ImportedSize")
    wide, high = size["X"], size["Y"]
    mip = a.alloc(a.layouts.size("FTexture2DMipMap"), "FTexture2DMipMap")
    bulk = mip + a.layouts.field("FTexture2DMipMap", "BulkData")[0]
    a.set(bulk, "FUntypedBulkData", "ElementCount", wide * high)
    a.write(mip, struct.pack("<ii", wide, high))
    a.write(bulk, struct.pack("<Q", 0x140000000 + a.rva("FByteBulkData::`vftable'")))
    a.set(bulk, "FUntypedBulkData", "BulkData", a.alloc(wide * high))
    data = a.alloc(a.layouts.size("FTexturePlatformData"), "FTexturePlatformData")
    a.write(data, struct.pack("<iiii", wide, high, 1, a.layouts.enum("EPixelFormat")["PF_G8"]) + a.read(array(a, struct.pack("<Q", mip), 1), 16))
    # Its constructor starts the renderer. The font reads only where the picture is, through the texture's own functions.
    texture = a.alloc(a.layouts.size("UTexture2D"), "UTexture2D", zero=False)
    a.write(texture, struct.pack("<Q", 0x140000000 + a.rva("UTexture2D::`vftable'")))
    a.set(texture, "UTexture2D", "PlatformData", data)
    return texture


def answer_font_calls(a):
    """The few calls a font makes out of ARK's own code."""
    a.answer("FUntypedBulkData::Lock", lambda a: a.get(a.arg(0), "FUntypedBulkData", "BulkData"))
    a.answer("FUntypedBulkData::Unlock", lambda a: None)
    # Windows' own list of white space.
    a.handlers["MSVCR120!iswspace"] = lambda a: int(chr(a.arg(0) & 0xFFFF) in "\t\n\v\f\r \x85\xa0\u1680\u2028\u2029\u202f\u205f\u3000" or 0x2000 <= a.arg(0) & 0xFFFF <= 0x200A)
    a.answer("FFreeTypeInterface::FFreeTypeInterface", lambda a: a.arg(0))
    # Where in ARK's own picture of its characters one lands says nothing of its size.
    a.answer("FSlateTextureAtlas::AddTexture", lambda a: a.alloc(a.layouts.size("FAtlasedTextureSlot")))


def font_cache(a):
    """An empty `FSlateFontCache`."""
    cache = a.alloc(a.layouts.size("FSlateFontCache"), "FSlateFontCache")
    a.call("FSlateFontCache::FSlateFontCache", cache, a.alloc(16))
    atlas = a.alloc(0x100)
    a.write(cache + a.layouts.field("FSlateFontCache", "FontAtlases")[0], a.read(array(a, struct.pack("<QQ", atlas, 0), 1), 16))
    return cache


def characters(font, letters):
    """(code, width, height) of each of those characters in the font's table: one it does not have is its last."""
    out = []
    for c in letters:
        row = font.rows[c] if c < len(font.rows) and (font.rows[c][3] or c < 32) else font.rows[127]
        out.append((c, row[2], row[3]))
    return out


@family("texts")
def texts_family(a, s):
    asked = texts()
    files = {p: f"ShooterGame/Content/{p.removeprefix('/Game/')}.uasset" for p in {t[0] for t in asked}}
    exports = packages(list(files.values()))
    s.function(MEASURE, "draw.scalar scale font.height kerning characters...", "x y")
    answer_font_calls(a)
    fonts = {p: Font(a, p, exports[f]) for p, f in files.items()}

    def ask(subject):
        package, scalar, scale, written = subject
        font = fonts[package]
        cache = font_cache(a)
        measure = a.alloc(a.layouts.size("FSlateFontMeasure"), "FSlateFontMeasure")
        a.write(measure + a.layouts.field("FSlateFontMeasure", "FontCache")[0], struct.pack("<QQ", cache, 0))
        info = a.alloc(a.layouts.size("FSlateFontInfo"), "FSlateFontInfo")
        a.set(info, "FSlateFontInfo", "FontObject", font.at)
        a.set(info, "FSlateFontInfo", "FontDrawScalar", scalar)
        out, last = a.alloc(8), a.alloc(4)
        highest = max(row[3] for row in font.rows)
        for text in written:
            letters = text.encode("utf-16-le")
            count = len(letters) // 2
            # The kerning flag asks for no letter before the first: it only keeps ARK from answering out of its own store of texts.
            a.call(MEASURE, measure, out, array(a, letters + b"\0\0", count + 1), 0, count, info, 1, float(scale), -1, 0, last)
            table = [n for row in characters(font, struct.unpack(f"<{count}H", letters)) for n in row]
            s.add(MEASURE, package.rsplit("/", 1)[1], [float(scalar), float(scale), highest, font.kerning, *table], list(struct.unpack("<2f", a.read(out, 8))))
    groups = {}
    for package, scalar, text in asked:
        groups.setdefault((package, scalar), []).append(text)
    s.each([(package, scalar, scale, written) for (package, scalar), written in groups.items() for scale in SCALES], ask)

"""Records real MovieScene widget animation evaluation answers for all 36 cooked screens with
MovieScene tracks by running ShooterGame.exe's real:
  - UMovieSceneColorSection::Eval
  - FMovieScene2DTransformTrackInstance::Update
  - FMovieSceneMarginTrackInstance::Update
"""
import re
import struct
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "stock-answers"))
sys.path.insert(0, str(ROOT / "client-answers"))

from ark_image import Ark, BASE
import ask

MS_DIR = Path("/var/tmp/ms-files")
COLOR_EVAL = "UMovieSceneColorSection::Eval"
TRANSFORM_UPDATE = "FMovieScene2DTransformTrackInstance::Update"
MARGIN_UPDATE = "FMovieSceneMarginTrackInstance::Update"

KEY_RE = re.compile(
    r"RichCurveKey\("
    r"InterpMode=(\d+),\s*TangentMode=(\d+),\s*TangentWeightMode=(\d+),\s*"
    r"Time=([^,]+),\s*Value=([^,]+),\s*"
    r"ArriveTangent=([^,]+),\s*ArriveTangentWeight=([^,]+),\s*"
    r"LeaveTangent=([^,]+),\s*LeaveTangentWeight=([^)]+)\)"
)
EXPORT_RE = re.compile(r"^\[(\d+)\]\s+(\S+)\s+:\s+(\S+)\s+in\s+(\S+)")

COLOR_CURVES = {
    "RedCurve": 0x38,
    "GreenCurve": 0xA0,
    "BlueCurve": 0x108,
    "AlphaCurve": 0x170,
}
TRANSFORM_CURVES = {
    "Translation[0]": 0x38,
    "Translation[1]": 0xA0,
    "Rotation": 0x108,
    "Scale[0]": 0x170,
    "Scale[1]": 0x1D8,
    "Shear[0]": 0x240,
    "Shear[1]": 0x2A8,
}
MARGIN_CURVES = {
    "TopCurve": 0x38,
    "LeftCurve": 0xA0,
    "RightCurve": 0x108,
    "BottomCurve": 0x170,
}


def movie_scene_screens():
    """Return sorted list of /Game/... package paths for cooked screens with MovieScene."""
    rows = [
        line.split("\t")
        for line in (ROOT / "ark-client-list/stock.tsv").read_text().splitlines()
        if line and not line.startswith("#")
    ]
    out = []
    for r in rows:
        if r[0] == "cooked screen" and "MovieScene" in r[1]:
            out.append(r[1].split(" (")[0])
    return sorted(out)


def uasset_path(pkg, root=MS_DIR):
    rel = pkg.removeprefix("/Game/")
    return root / "ShooterGame/Content" / f"{rel}.uasset"


def parse_sections(uasset):
    """Parse MovieScene*Section exports and their RichCurve keys via `openark asset dump`."""
    res = subprocess.run(
        ["openark", "asset", "dump", str(uasset), "--filter", "MovieScene"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=True,
    )
    sections = []
    cur = None
    for line in res.stdout.splitlines():
        m = EXPORT_RE.match(line)
        if m:
            idx, name, cls, outer = int(m.group(1)), m.group(2), m.group(3), m.group(4)
            if cls in ("MovieSceneColorSection", "MovieScene2DTransformSection", "MovieSceneMarginSection"):
                cur = {
                    "idx": idx,
                    "name": name,
                    "cls": cls,
                    "outer": outer,
                    "start": 0.0,
                    "end": 0.0,
                    "curves": {},
                }
                sections.append(cur)
            else:
                cur = None
            continue
        if cur is None or not line.startswith("  "):
            continue
        prop = line.strip()
        if " = " not in prop:
            continue
        lhs, rhs = prop.split(" = ", 1)
        if lhs == "StartTime":
            cur["start"] = float(rhs)
            continue
        if lhs == "EndTime":
            cur["end"] = float(rhs)
            continue
        keys = []
        for km in KEY_RE.finditer(rhs):
            keys.append((
                int(km.group(1)),
                int(km.group(2)),
                int(km.group(3)),
                float(km.group(4)),
                float(km.group(5)),
                float(km.group(6)),
                float(km.group(7)),
                float(km.group(8)),
                float(km.group(9)),
            ))
        if not keys:
            continue
        # Normalize curve name: e.g. "Scale.Keys[0]" -> "Scale[0]", "Scale[1].Keys[0]" -> "Scale[1]"
        base = lhs.split(".Keys", 1)[0]
        if cur["cls"] == "MovieScene2DTransformSection" and base in ("Translation", "Scale", "Shear"):
            base = f"{base}[0]"
        cur["curves"].setdefault(base, []).extend(keys)

    # Deduplicate identical (cls, outer, name, start, end, curves) from _INST copies
    seen = set()
    unique = []
    for s in sections:
        sig = (
            s["cls"],
            s["outer"],
            s["name"],
            s["start"],
            s["end"],
            tuple(sorted((k, tuple(v)) for k, v in s["curves"].items())),
        )
        if sig not in seen:
            seen.add(sig)
            unique.append(s)
    return unique


def sample_times(section):
    """Choose deterministic evaluation timestamps covering before, start, interior, end, and after."""
    t0, t1 = section["start"], section["end"]
    pts = [t0 - 0.1, t0]
    if t1 > t0 + 1e-6:
        pts.extend([
            t0 + 0.25 * (t1 - t0),
            t0 + 0.50 * (t1 - t0),
            t0 + 0.75 * (t1 - t0),
            t1,
        ])
    pts.append(t1 + 0.1)
    # Round to float32 precision and deduplicate preserving order
    out = []
    seen = set()
    for t in pts:
        f = struct.unpack("<f", struct.pack("<f", t))[0]
        if f not in seen:
            seen.add(f)
            out.append(f)
    return out


def write_rich_curve(a, curve_addr, keys):
    """Write an FRichCurve (size 0x68) with its TArray<FRichCurveKey> (stride 0x1c)."""
    a.write(curve_addr, b"\x00" * 0x68)
    if not keys:
        return
    buf = bytearray()
    for im, tm, twm, t, v, at, atw, lt, ltw in keys:
        buf += struct.pack("<BBBBffffff", im, tm, twm, 0, t, v, at, atw, lt, ltw)
    data_ptr = a.alloc(len(buf), 8)
    a.write(data_ptr, bytes(buf))
    a.write(curve_addr + 0x58, struct.pack("<Qii", data_ptr, len(keys), len(keys)))


def build_section(a, section):
    """Allocate and populate a UMovieScene*Section in Unicorn memory."""
    cls = section["cls"]
    if cls == "MovieSceneColorSection":
        size, cmap = 0x1E0, COLOR_CURVES
    elif cls == "MovieScene2DTransformSection":
        size, cmap = 0x320, TRANSFORM_CURVES
    elif cls == "MovieSceneMarginSection":
        size, cmap = 0x1E0, MARGIN_CURVES
    else:
        raise ValueError(cls)

    ptr = a.alloc(size, 16)
    a.write(ptr, b"\x00" * size)
    a.write(ptr + 0x28, struct.pack("<ff", section["start"], section["end"]))
    for cname, off in cmap.items():
        write_rich_curve(a, ptr + off, section["curves"].get(cname, []))
    return ptr


def prepare_ark():
    """Boot Ark with minimal hooks for TrackInstance::Update property bindings and ProcessEvent."""
    a = Ark()
    captured = {"transform": None, "margin": None}

    # Hook FUObjectArray::AllocateSerialNumber -> 1
    a.answer("FUObjectArray::AllocateSerialNumber", lambda ark: 1)

    # Hook TSet<..., FPropertyAndFunction>::FindId -> write 0 to *rdx
    find_id_sym = (
        "TSet<TPair<TWeakObjectPtr<UObject,FWeakObjectPtr,FIndexToObject>,"
        "FTrackInstancePropertyBindings::FPropertyAndFunction>,"
        "TDefaultMapKeyFuncs<TWeakObjectPtr<UObject,FWeakObjectPtr,FIndexToObject>,"
        "FTrackInstancePropertyBindings::FPropertyAndFunction,0>,"
        "FDefaultSetAllocator>::FindId"
    )
    def hook_find_id(ark):
        out_id = ark.arg(1)
        ark.write(out_id, struct.pack("<i", 0))
        return out_id
    a.answer(find_id_sym, hook_find_id)

    # Hook FTrackInstancePropertyBindings::GetCurrentValue<FWidgetTransform>
    # Writes default FWidgetTransform(0, 0, 1, 1, 0, 0, 0) to *rdx and returns rdx.
    def hook_get_transform(ark):
        out_ptr = ark.arg(1)
        ark.write(out_ptr, struct.pack("<7f", 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0))
        return out_ptr
    a.answer("FTrackInstancePropertyBindings::GetCurrentValue<FWidgetTransform>", hook_get_transform)

    # Hook FTrackInstancePropertyBindings::GetCurrentValue<FMargin>
    # Writes default FMargin(0, 0, 0, 0) to *rdx and returns rdx.
    def hook_get_margin(ark):
        out_ptr = ark.arg(1)
        ark.write(out_ptr, struct.pack("<4f", 0.0, 0.0, 0.0, 0.0))
        return out_ptr
    a.answer("FTrackInstancePropertyBindings::GetCurrentValue<FMargin>", hook_get_margin)

    # Build a synthetic UObject + vtable whose ProcessEvent (+0x1e0) captures the updated value.
    a.handlers["movie_scene_pe_transform"] = lambda ark: _capture(ark, captured, "transform", 7)
    pe_stub_transform = a._slot("movie_scene_pe_transform")
    a.handlers["movie_scene_pe_margin"] = lambda ark: _capture(ark, captured, "margin", 4)
    pe_stub_margin = a._slot("movie_scene_pe_margin")

    def make_env(pe_stub):
        vtable = a.alloc(0x200, 16)
        a.write(vtable, b"\x00" * 0x200)
        a.write(vtable + 0x1E0, struct.pack("<Q", pe_stub))

        uobj = a.alloc(0x40, 16)
        a.write(uobj, b"\x00" * 0x40)
        a.write(uobj, struct.pack("<Q", vtable))
        a.write(uobj + 0x0C, struct.pack("<i", 1))

        # TArray<UObject*> RuntimeObjects = [uobj]
        objs_arr_data = a.alloc(8, 8)
        a.write(objs_arr_data, struct.pack("<Q", uobj))
        objs_arr = a.alloc(16, 8)
        a.write(objs_arr, struct.pack("<Qii", objs_arr_data, 1, 1))

        # FTrackInstancePropertyBindings (rdi):
        #   [rdi + 0x00] = entry_array_ptr
        #   entry[0]: +0x08 = UProperty* (with +0x4c = 0), +0x10 = default FMargin*, +0x18 = UFunction* (non-null)
        prop = a.alloc(0x60, 16)
        a.write(prop, b"\x00" * 0x60)
        default_margin = a.alloc(16, 16)
        a.write(default_margin, struct.pack("<4f", 0.0, 0.0, 0.0, 0.0))
        entry = a.alloc(40, 8)
        a.write(entry, b"\x00" * 40)
        a.write(entry + 0x08, struct.pack("<QQQ", prop, default_margin, 0x1))
        bindings = a.alloc(32, 8)
        a.write(bindings, b"\x00" * 32)
        a.write(bindings, struct.pack("<Q", entry))

        # Track: +0x40 = TArray<UMovieSceneSection*> Sections
        sec_arr_data = a.alloc(8, 8)
        track = a.alloc(0x60, 16)
        a.write(track, b"\x00" * 0x60)
        a.write(track + 0x40, struct.pack("<Qii", sec_arr_data, 1, 1))

        # TrackInstance: +0x08 = track, +0x10 = bindings
        inst = a.alloc(0x30, 16)
        a.write(inst, b"\x00" * 0x30)
        a.write(inst + 0x08, struct.pack("<QQ", track, bindings))

        return inst, sec_arr_data, objs_arr

    env_transform = make_env(pe_stub_transform)
    env_margin = make_env(pe_stub_margin)
    return a, captured, env_transform, env_margin


def _capture(ark, captured, key, nfloats):
    param_ptr = ark.arg(2)
    captured[key] = struct.unpack(f"<{nfloats}f", ark.read(param_ptr, nfloats * 4))
    return 0


def fmt_f(x):
    if x == 0.0:
        return "0"
    return f"{x:.6g}"


def main():
    screens = movie_scene_screens()
    print(f"movie_scene_questions: {len(screens)} cooked screens with MovieScene", flush=True)

    a, captured, env_transform, env_margin = prepare_ark()
    sheet = ask.Sheet(a)
    sheet.function(
        COLOR_EVAL,
        "time default_r default_g default_b default_a",
        "r g b a",
    )
    sheet.function(
        TRANSFORM_UPDATE,
        "time",
        "tx ty sx sy shx shy angle",
    )
    sheet.function(
        MARGIN_UPDATE,
        "time",
        "left top right bottom",
    )

    color_out = a.alloc(16, 16)
    color_def = a.alloc(16, 16)
    a.write(color_def, struct.pack("<4f", 1.0, 1.0, 1.0, 1.0))

    total_rows = 0
    proved_color = []
    proved_transform = []
    proved_margin = []

    for pkg in screens:
        path = uasset_path(pkg)
        if not path.exists():
            raise FileNotFoundError(f"missing {path}; fetch MovieScene screens first")
        sections = parse_sections(path)
        has_c = has_t = has_m = False
        mark = a.mark()
        for sec in sections:
            sec_ptr = build_section(a, sec)
            subj = f"{pkg}:{sec['outer']}:{sec['name']}#{sec['idx']}"
            times = sample_times(sec)
            if sec["cls"] == "MovieSceneColorSection":
                has_c = True
                for t in times:
                    a.call(COLOR_EVAL, sec_ptr, color_out, float(t), color_def)
                    r, g, b, al = struct.unpack("<4f", a.read(color_out, 16))
                    sheet.add(
                        COLOR_EVAL,
                        subj,
                        [fmt_f(t), "1", "1", "1", "1"],
                        [fmt_f(r), fmt_f(g), fmt_f(b), fmt_f(al)],
                    )
                    total_rows += 1
                sheet.proves(COLOR_EVAL, subj, [pkg])
            elif sec["cls"] == "MovieScene2DTransformSection":
                has_t = True
                inst, sec_arr_data, objs_arr = env_transform
                a.write(sec_arr_data, struct.pack("<Q", sec_ptr))
                for t in times:
                    captured["transform"] = None
                    a.call(TRANSFORM_UPDATE, inst, float(t), float(t), objs_arr, 0)
                    vals = captured["transform"]
                    if vals is None:
                        raise RuntimeError(f"ProcessEvent not called for {subj} at t={t}")
                    sheet.add(TRANSFORM_UPDATE, subj, [fmt_f(t)], [fmt_f(v) for v in vals])
                    total_rows += 1
                sheet.proves(TRANSFORM_UPDATE, subj, [pkg])
            elif sec["cls"] == "MovieSceneMarginSection":
                has_m = True
                inst, sec_arr_data, objs_arr = env_margin
                a.write(sec_arr_data, struct.pack("<Q", sec_ptr))
                for t in times:
                    captured["margin"] = None
                    a.call(MARGIN_UPDATE, inst, float(t), float(t), objs_arr, 0)
                    vals = captured["margin"]
                    if vals is None:
                        raise RuntimeError(f"ProcessEvent not called for {subj} at t={t}")
                    sheet.add(MARGIN_UPDATE, subj, [fmt_f(t)], [fmt_f(v) for v in vals])
                    total_rows += 1
                sheet.proves(MARGIN_UPDATE, subj, [pkg])
        a.release(mark)
        if has_c:
            proved_color.append(pkg)
        if has_t:
            proved_transform.append(pkg)
        if has_m:
            proved_margin.append(pkg)

    out_path = ROOT / "client-answers/answers/movie_scenes.tsv"
    sheet.write(out_path)
    print(
        f"wrote {out_path} ({out_path.stat().st_size / 1024:.1f} KB): "
        f"{total_rows} rows across {len(screens)} screens "
        f"(color={len(proved_color)}, transform={len(proved_transform)}, margin={len(proved_margin)})"
    )


if __name__ == "__main__":
    main()

"""What ARK's client functions are asked. Inputs come from what the game has: the angles and places a player can be in, the
screens it can run on, its settings file and its own animations."""
import math
import random
import re
import struct

from ark_image import BASE
from ask import array, family, floats, read_floats

YAWS = [-180.0, -135.5, -90.0, -35.0, 0.0, 12.0, 45.0, 90.0, 133.7, 179.9]
PITCHES = [-89.9, -60.0, -25.0, -5.0, 0.0, 10.0, 45.0, 89.0]
ROLLS = [0.0, 15.0, -90.0]
# Where the six recorded scenes stand, in ARK's centimetres, and the edges of The Island.
PLACES = [(0.0, 0.0, 0.0), (-51222.0, 80000.0, -13500.0), (228000.0, -330000.0, -14000.0), (-342900.0, 342900.0, 25000.0)]


@family("rotations")
def rotations(a, s):
    """Which way the camera, a creature or a bone looks."""
    s.function("FRotator::Vector", "pitch yaw roll", "x y z")
    s.function("FRotator::Quaternion", "pitch yaw roll", "x y z w")

    def ask(angles):
        at, out = floats(a, *angles), a.alloc(16)
        a.call("FRotator::Vector", at, out)
        s.add("FRotator::Vector", "look", list(angles), read_floats(a, out, 3))
        a.call("FRotator::Quaternion", at, out)
        s.add("FRotator::Quaternion", "look", list(angles), read_floats(a, out, 4))
    s.each([(p, y, r) for p in PITCHES for y in YAWS for r in ROLLS], ask)


def view_projection(place, pitch, yaw, across, wide, high):
    """The matrix ARK culls with: world to clip, row vectors, depth 1 at the near plane (10 cm) and 0 far away."""
    p, y = math.radians(pitch), math.radians(yaw)
    look = (math.cos(p) * math.cos(y), math.cos(p) * math.sin(y), math.sin(p))
    right = (-math.sin(y), math.cos(y), 0.0)
    up = (-math.sin(p) * math.cos(y), -math.sin(p) * math.sin(y), math.cos(p))
    sx = 1 / math.tan(math.radians(across) / 2)
    sy = sx * wide / high
    axes = (right, up, look)
    move = [-sum(place[k] * axis[k] for k in range(3)) for axis in axes]
    rows = [[right[k] * sx, up[k] * sy, 0.0, look[k]] for k in range(3)]
    rows.append([move[0] * sx, move[1] * sy, 10.0, move[2]])
    return [v for row in rows for v in row], axes


@family("culling")
def culling(a, s):
    """Whether something is on the screen: the planes of the view, then a ball and a box against them."""
    matrix = " ".join(f"m{r}{c}" for r in range(4) for c in range(4))
    ball, box = "FConvexVolume::IntersectSphere", "FConvexVolume::IntersectBox"
    box_code = next(m for *_, m in a.by_name[box] if m.endswith("QEBA_NAEBVFVector@@0@Z"))
    s.function(ball, f"{matrix} x y z radius", "seen")
    s.function(box, f"{matrix} x y z half.x half.y half.z", "seen", box_code)
    bounds = next(m for *_, m in a.by_name["GetViewFrustumBounds"])
    views = [(place, pitch, yaw, across, wide, high) for place in PLACES for pitch in (-60.0, -5.0, 0.0, 45.0) for yaw in (-135.5, 0.0, 90.0, 12.0)
             for across, wide, high in ((90.0, 1920, 1080), (70.0, 2560, 1440), (110.0, 3440, 1440))]

    def ask(view):
        m, (right, up, look) = view_projection(*view)
        volume = a.alloc(a.layouts.size("FConvexVolume"), "FConvexVolume")
        a.call(bounds, volume, floats(a, *m), floats(a, 0.0, 0.0, 0.0, 0.0), 0, 0)
        place, half = view[0], math.tan(math.radians(view[3]) / 2)
        for ahead in (-3000.0, 200.0, 5000.0, 60000.0):
            # At the middle, just inside, across, and just outside the edge.
            for side in (0.0, 0.97, 1.02, 1.3):
                for radius in (50.0, 900.0):
                    at = [place[k] + look[k] * ahead + right[k] * side * half * abs(ahead) for k in range(3)]
                    where = floats(a, *at)
                    seen = a.call(ball, volume, where, floats(a, radius), returns="bool")
                    s.add(ball, "view", m + at + [radius], [int(seen)])
                    size = [radius, radius * 0.5, radius * 2.0]
                    seen = a.call(box_code, volume, where, floats(a, *size), returns="bool")
                    s.add(box, "view", m + at + size, [int(seen)])
    # Every seventh: each place, angle and screen comes up, without every mix of them.
    s.each(views[::7], ask)


def quaternion(pitch, yaw, roll):
    sp, cp, sy, cy, sr, cr = (f(math.radians(v) / 2) for v in (pitch, yaw, roll) for f in (math.sin, math.cos))
    return [cr * sp * sy - sr * cp * cy, -cr * sp * cy - sr * cp * sy, cr * cp * sy - sr * sp * cy, cr * cp * cy + sr * sp * sy]


@family("blending")
def blending(a, s):
    """One bone between two poses, as every blend of two animations makes it."""
    parts = "qx qy qz qw x y z sx sy sz"
    lerp = "FAnimationRuntime::LerpBoneTransforms"
    s.function(lerp, " ".join(f"{side}.{p}" for side in "ab" for p in parts.split()) + " part", parts)
    turns = [quaternion(*t) for t in ((0.0, 0.0, 0.0), (10.0, 40.0, 5.0), (-80.0, 170.0, 60.0), (30.0, -175.0, -120.0), (0.0, 359.0, 0.0))]
    # The same turn written the other way round: a blend must take the short way.
    turns.append([-v for v in turns[1]])

    def ask(q):
        one, other, part = q
        first = one + [1.5, -20.0, 7.25] + [1.0, 1.0, 1.0]
        second = other + [-4.0, 33.0, 0.5] + [1.0, 1.2, 0.8]
        pack = lambda t: struct.pack("<12f", *t[:4], *t[4:7], 0.0, *t[7:10], 0.0)
        a_pose = array(a, pack(first), 1)
        a.call(lerp, a_pose, array(a, pack(second), 1), part, array(a, struct.pack("<H", 0), 1))
        out = read_floats(a, a.u64(a_pose), 12)
        s.add(lerp, "bone", first + second + [part], out[:7] + out[8:11])
    s.each([(one, other, part) for one in turns for other in turns for part in (0.0, 0.000005, 0.1, 0.25, 0.5, 0.9, 0.999995, 1.0)], ask)


@family("colours")
def colours(a, s):
    """A colour of the content as the 8 bits a screen shows."""
    name = "FLinearColor::ToFColor"
    s.function(name, "r g b", "r g b")

    def ask(c):
        out = a.alloc(4)
        a.call(name, floats(a, *c, 1.0), out, 1)
        b, g, r, _ = a.read(out, 4)
        s.add(name, "colour", list(c), [r, g, b])
    s.each([(k / 255, (k / 255) ** 2, k / 200 - 0.1) for k in range(256)], ask)


SCREENS = [(1024, 768), (1280, 720), (1280, 800), (1280, 1024), (1366, 768), (1440, 900), (1600, 900), (1680, 1050), (1920, 1080), (1920, 1200),
           (2560, 1080), (2560, 1440), (2560, 1600), (3440, 1440), (3840, 1600), (3840, 2160), (5120, 1440), (5120, 2880), (7680, 4320), (640, 480), (800, 600), (320, 200), (480, 480), (1080, 1920)]


@family("interface_scale")
def interface_scale(a, s):
    """How large ARK draws its whole interface on a screen, by the curves its settings file ships."""
    from ask import HERE
    name = "URendererSettings::GetDPIScaleBasedOnSize"
    s.function(name, "width height", "scale")
    text = (HERE / "DefaultEngine.UIScale.ini").read_text()
    kind = "URendererSettings"
    size = a.layouts.size("FRichCurveKey")

    def curve(field):
        line = re.search(rf"^{field}=(.*)$", text, re.M)[1]
        keys = re.findall(r"Time=([\d.]+),Value=([\d.]+)", line)
        block = a.alloc(size * len(keys))
        for k, (time, value) in enumerate(keys):
            for f, v in (("InterpMode", 0), ("TangentMode", 0), ("TangentWeightMode", 0), ("Time", float(time)), ("Value", float(value))):
                a.set(block + size * k, "FRichCurveKey", f, v)
        at = a.layouts.field(kind, field)[0] + a.layouts.field("FRuntimeFloatCurve", "EditorCurveData")[0] + a.layouts.field("FRichCurve", "Keys")[0]
        return at, struct.pack("<Qii", block, len(keys), len(keys))

    def ask(screen):
        settings = a.alloc(a.layouts.size(kind), kind)
        rule = re.search(r"^UIScaleRule=(\w+)$", text, re.M)[1]
        rules = a.layouts.enum(re.search(r"enum ([\w:]+)", a.layouts.field(kind, "UIScaleRule")[4])[1])
        a.set(settings, kind, "UIScaleRule", rules[rule])
        for field in ("UIScaleCurve", "UIScaleCurveX"):
            at, data = curve(field)
            a.write(settings + at, data)
        w, h = screen
        scale = a.call(name, settings, w | h << 32, returns="float")
        s.add(name, "screen", [float(w), float(h)], [scale])
    s.each(SCREENS, ask)


def packed_keys(rng, form, mask, count, frames, reach, header=True):
    """A track of `count` keys as an animation keeps it: its header, the range of the axes, the keys, and with 8 in the mask
    the frame of each. The keys are made up, as numbers of a turn (`reach` 1) or of a place; nothing of the game's is in it."""
    out = struct.pack("<I", form << 28 | mask << 24 | count) if header else b""
    axes = [k for k in range(3) if mask >> k & 1]
    if form == 3:
        ranges = [(low / 2, -low) for low in (rng.uniform(-0.5, 0.0) * reach for _ in axes)]
        # With a header each axis has its low and its span; without one the three lows come first.
        out += struct.pack(f"<{2 * len(axes)}f", *(v for r in (ranges if header else zip(*ranges)) for v in r))
    for _ in range(count):
        if form in (0, 1):
            out += struct.pack(f"<{len(axes) or 3}f", *(rng.uniform(-0.55, 0.55) * reach for _ in axes or range(3)))
        elif form == 2:
            out += struct.pack(f"<{len(axes)}H", *(rng.randrange(32767 - 18000, 32767 + 18000) for _ in axes))
        elif form in (3, 4, 5):
            out += struct.pack("<I", rng.getrandbits(32))
    if mask & 8:
        out += bytes(-len(out) % 4)
        steps = sorted([0, *rng.sample(range(1, frames - 1), max(count - 2, 0)), frames - 1][:count])
        out += struct.pack(f"<{count}{'B' if frames < 256 else 'H'}", *steps)
    return out + bytes(-len(out) % 4)


def as_words(data):
    return [f"{w:08x}" for w in struct.unpack(f"<{len(data) // 4}I", data)]


def animation(a, stream, frames):
    kind = "UAnimSequence"
    at = a.alloc(a.layouts.size(kind), kind)
    a.set(at, kind, "NumFrames", frames)
    a.write(at + a.layouts.field(kind, "CompressedByteStream")[0], a.read(array(a, stream, len(stream)), 16))
    return at


MOMENTS = [0.0, 0.03, 0.31, 0.5, 0.77, 0.999, 1.0]
PARTS = {"Rotation": ("x y z w", 1.0, 4), "Translation": ("x y z", 40.0, 3), "Scale": ("x y z", 2.0, 3)}


@family("animation_tracks")
def animation_tracks(a, s):
    """Where one bone is at a moment of an animation, from its track: every way ARK packs one, with every mix of axes."""
    rng = random.Random(1)
    for part, (outputs, reach, count) in PARTS.items():
        name = f"AEFPerTrackCompressionCodec::GetBoneAtom{part}"
        s.function(name, "moment frames track...", outputs)

        def ask(q):
            subject, stream, frames = q
            for moment in MOMENTS:
                out = a.alloc(48, "FTransform")
                a.call(name, out, animation(a, stream, frames), 0, 0.0, moment)
                s.add(name, subject, [moment, float(frames), *as_words(stream)], read_floats(a, out + 16 * list(PARTS).index(part), count))
        forms = (1, 2, 3, 4, 5, 6) if part == "Rotation" else (1, 2, 3, 6)
        s.each([(f"format {form} axes {mask & 7}{' timed' if mask & 8 else ''} keys {keys} frames {frames}", packed_keys(rng, form, mask, keys, frames, reach), frames)
                for form in forms for mask in (range(16) if form in (2, 3) or (form == 1 and part != "Rotation") else (7, 15)) for keys, frames in ((1, 30), (2, 30), (5, 30), (6, 300))
                if mask & 7 or form not in (2, 3)], ask)


@family("animation_keys")
def animation_keys(a, s):
    """The same from an animation whose tracks all share one way of packing, and have no headers."""
    rng = random.Random(2)
    for part, (outputs, reach, count) in list(PARTS.items())[:2]:
        # ARK stops at a place in format 4 or 5: they are for turns only.
        for form in (1, 2, 3, 4, 5, 6) if part == "Rotation" else (1, 2, 3, 6):
            for lerp in ("Constant", "Variable"):
                # Of places in format 3 ARK reads one alone past the track's end, and the frames from the wrong spot: nothing it
                # packs has those.
                if part == "Translation" and (form, lerp) == (3, "Variable"):
                    continue
                name = f"AEF{lerp}KeyLerp<{form}>::GetBoneAtom{part}"
                s.function(name, "moment frames keys track...", outputs)

                def ask(q):
                    subject, stream, frames, keys = q
                    for moment in MOMENTS:
                        out = a.alloc(48, "FTransform")
                        a.call(name, 0, out, animation(a, b"", frames), a.u64(array(a, stream, len(stream))), keys, 0.0, moment)
                        s.add(name, subject, [moment, float(frames), float(keys), *as_words(stream)], read_floats(a, out + 16 * list(PARTS).index(part), count))
                mask = 15 if lerp == "Variable" else 7
                # A single turn is always three plain floats, and so are places in every format but 3.
                plain = lambda keys: keys == 1 if part == "Rotation" else form != 3
                s.each([(f"keys {keys} frames {frames}", packed_keys(rng, 1 if plain(keys) else form, mask if keys > 1 else 7, keys, frames, reach, header=False), frames, keys)
                        for keys, frames in ((1, 30), (2, 30), (5, 30), (6, 300), (9, 40))
                        if keys > 1 or part == "Rotation" or form != 3], ask)


@family("light")
def light(a, s):
    """What decides how bright the picture is and how far the sun's shadows reach."""
    split = "FDirectionalLightSceneProxy::ComputeAccumulatedScale"
    s.function(split, "exponent index count", "part")
    s.each([(exponent, index, count) for exponent in (1.0, 2.0, 3.0, 4.0) for count in range(1, 11) for index in range(count + 1)],
           lambda q: s.add(split, "slice", [q[0], float(q[1]), float(q[2])], [a.call(split, *q, returns="float")]))

    name, view = "FRCPassPostProcessEyeAdaptation::ComputeExposureScaleValue", "FViewInfo"
    s.function(name, "darkest brightest bias", "scale")

    def exposure(q):
        family = a.alloc(a.layouts.size("FSceneViewFamily"), "FSceneViewFamily")
        # The flag that lets the eye adapt, as in every picture of the game, and the graphics cards of today.
        a.write(family + a.layouts.field("FSceneViewFamily", "EngineShowFlags")[0], bytes([0x20]))
        at = a.alloc(a.layouts.size(view), view)
        a.set(at, view, "Family", family)
        a.set(at, view, "FeatureLevel", a.layouts.enum("ERHIFeatureLevel::Type")["SM5"])
        final = at + a.layouts.field(view, "FinalPostProcessSettings")[0]
        for field, value in zip(("AutoExposureMinBrightness", "AutoExposureMaxBrightness", "AutoExposureBias"), q):
            a.set(final, "FPostProcessSettings", field, value)
        s.add(name, "exposure", list(q), [a.call(name, at, returns="float")])
    s.each([(low, high, bias) for low in (0.0, 0.00005, 0.03, 0.4, 1.0, 2.9) for high in (0.0, 0.03, 0.995, 2.0, 8.0) for bias in (-3.0, 0.0, 0.5, 1.0, 2.7)], exposure)


@family("matrices")
def matrices(a, s):
    """Turning a matrix round, from the screen back into the world, and how far a placed object reaches."""
    inverse, longest = "FMatrix::Inverse", "FMatrix::GetMaximumAxisScale"
    s.function(inverse, "matrix...", " ".join(f"m{r}{c}" for r in range(4) for c in range(4)))
    s.function(longest, "matrix...", "scale")

    def ask(m):
        out = a.alloc(64)
        a.call(inverse, floats(a, *m), out)
        s.add(inverse, "matrix", list(m), read_floats(a, out, 16))
        s.add(longest, "matrix", list(m), [a.call(longest, floats(a, *m), returns="float")])
    placed = []
    for pitch in (-60.0, 0.0, 25.0):
        for yaw in YAWS[::3]:
            for place in ((0.0, 0.0, 0.0), (-512.0, 800.0, -135.0)):
                for scale in ((1.0, 1.0, 1.0), (0.4, 2.5, 1.2), (30.0, 30.0, 6.0)):
                    x, y, z, w = quaternion(pitch, yaw, 15.0)
                    rows = [(1 - 2 * (y * y + z * z), 2 * (x * y + z * w), 2 * (x * z - y * w)), (2 * (x * y - z * w), 1 - 2 * (x * x + z * z), 2 * (y * z + x * w)),
                            (2 * (x * z + y * w), 2 * (y * z - x * w), 1 - 2 * (x * x + y * y))]
                    placed.append([v for k in range(3) for v in (*(n * scale[k] for n in rows[k]), 0.0)] + [*place, 1.0])
    s.each(placed, ask)


@family("biomes")
def biomes(a, s):
    """How warm a part of the map is, from the day's temperature: what a survivor feels, and what the HUD shows."""
    name, kind = "ABiomeZoneVolume::GetBiomeTemperature", "ABiomeZoneVolume"
    fields = ("PreOffsetTemperatureMultiplier", "PreOffsetTemperatureExponent", "PreOffsetTemperatureAddition", "AboveTemperatureOffsetThreshold",
              "AboveTemperatureOffsetMultiplier", "AboveTemperatureOffsetExponent", "BelowTemperatureOffsetThreshold", "BelowTemperatureOffsetMultiplier",
              "BelowTemperatureOffsetExponent", "FinalTemperatureMultiplier", "FinalTemperatureExponent", "FinalTemperatureAddition", "AbsoluteTemperatureOverride",
              "AbsoluteMaxTemperature", "AbsoluteMinTemperature", "MaxMultiplier")
    s.function(name, "day " + " ".join(fields), "temperature")
    native = dict(zip(fields, (1.0, 1.0, 0.0, 1e6, 1.0, 1.0, -1e6, 1.0, 1.0, 1.0, 1.0, 0.0, -1e6, 70.0, -999.0, 1.4)))
    zones = [{}, {"PreOffsetTemperatureAddition": -35.0}, {"PreOffsetTemperatureAddition": 12.0, "AboveTemperatureOffsetThreshold": 30.0, "AboveTemperatureOffsetMultiplier": 1.25},
             {"AboveTemperatureOffsetThreshold": 20.0, "AboveTemperatureOffsetExponent": 1.3, "BelowTemperatureOffsetThreshold": 10.0, "BelowTemperatureOffsetExponent": 1.2, "BelowTemperatureOffsetMultiplier": 1.9},
             {"PreOffsetTemperatureMultiplier": 1.7, "FinalTemperatureMultiplier": 0.6, "FinalTemperatureAddition": 5.0}, {"FinalTemperatureExponent": 1.1},
             {"AbsoluteTemperatureOverride": 24.0}, {"AbsoluteMaxTemperature": 25.0, "AbsoluteMinTemperature": 12.0}, {"MaxMultiplier": 1.0, "PreOffsetTemperatureMultiplier": 1.3}]

    def ask(zone):
        at = a.alloc(a.layouts.size(kind), kind)
        values = [zone.get(f, native[f]) for f in fields]
        for f, v in zip(fields, values):
            a.set(at, kind, f, v)
        for day in (-60.0, -5.0, 0.0, 8.0, 14.0, 21.5, 33.0, 48.0, 90.0):
            s.add(name, "zone", [day, *values], [a.call(name, at, day, returns="float")])
    s.each(zones, ask)


@family("curves")
def curves(a, s):
    """A number or a place at a moment of a curve: the day's light, a door that opens, the colour of the sky. Every way a
    curve gets from a key to the next, the slopes ARK's editor makes by itself among them, and two keys at one moment."""
    rng = random.Random(3)
    scene, place, rich = "FInterpCurve<float>::Eval", "FInterpCurve<FVector>::Eval", "FRichCurve::Eval"
    for name, outputs in ((scene, "value"), (place, "x y z"), (rich, "value")):
        s.function(name, "at keys...", outputs)

    def ask(q):
        name, times, modes = q
        parts = 3 if name == place else 1
        value = lambda size: [rng.uniform(-size, size) for _ in range(parts)]
        keys = [(t, value(20.0), value(4.0), value(4.0), mode) for t, mode in zip(times, modes)]
        if name == rich:
            data = b"".join(struct.pack("<3Bx6f", mode, 0, 0, t, *v, *arrive, 0.0, *leave, 0.0) for t, v, arrive, leave, mode in keys)
        else:
            data = b"".join(struct.pack(f"<f{3 * parts}fB3x", t, *v, *arrive, *leave, mode) for t, v, arrive, leave, mode in keys)
        shown = [float(n) for t, v, arrive, leave, mode in keys for n in (t, *v, *arrive, *leave, mode)]
        curve = a.alloc(a.layouts.size("FRichCurve"), "FRichCurve") if name == rich else a.alloc(32)
        a.write(curve + (a.layouts.field("FRichCurve", "Keys")[0] if name == rich else 0), a.read(array(a, data, len(keys)), 16))
        for at in sorted({times[0] - 1.0, *times, *(t + d for t in times for d in (0.13, 0.5, 2.9)), times[-1] + 1.0}):
            if name == place:
                out = a.alloc(16)
                a.call(name, curve, out, at, floats(a, 0.0, 0.0, 0.0))
                got = read_floats(a, out, 3)
            else:
                got = [a.call(name, curve, at, 0.0 if name == rich else floats(a, 0.0), returns="float")]
            s.add(name, f"keys {len(keys)}", [at, *shown], got)
    times = ([0.0], [0.0, 5.0], [-2.0, 0.5, 0.5, 4.0], [0.0, 3.0, 7.5, 12.0, 24.0])
    s.each([(name, t, [mode] * len(t)) for name in (scene, place, rich) for t in times for mode in range(3 if name == rich else 6)]
           + [(name, times[3], modes) for name in (scene, place, rich) for modes in ((0, 1, 2, 1, 0), (2, 1, 0, 2, 1))], ask)


# Meshes of The Island: how large each is (cm), and how much of the screen it covers when it goes to its next level of detail.
MESHES = [
    ("SM_Pinecone02_Clutter", 6.760766, (1.0, 0.0049594627)),
    ("SM_SeaShell01", 32.0668, (1.0, 0.01102256)),
    ("MGrass_01_Snow_SM", 111.8246, (1.0, 0.025)),
    ("Ruins_ValleyVineCornerInt", 190.4988, (1.0, 0.016401216)),
    ("SM_MediumRock_02_Moss-NoWetness", 250.3513, (1.0, 0.25)),
    ("Ruins_RubblePileB", 345.8239, (1.0, 0.013826813)),
    ("Cave_6_LandscapeStaticMesh_Entrance", 816.8658, (1.0, 0.18742721)),
    ("SM_CaveRock_05", 1645.999, (1.0, 0.042742196)),
    ("SM_FrozenCorpse01", 79.34337, (1.0, 0.069585964, 0.026028704)),
    ("oilRock_Interior_sidePivot_Snow", 134.5215, (1.0, 0.15231109, 0.024896761)),
    ("BriarBerry_Clutter", 185.4964, (1.0, 0.025, 0.005)),
    ("UltimateRock_04_LargeRock", 333.4733, (1.0, 0.01, 0.0099)),
    ("SM_LargeCrystalChunk_Cheaper", 707.3929, (1.0, 0.25, 0.05)),
    ("SM_CaveWall_01", 1325.549, (1.0, 0.034041733)),
    ("SM_LakeIce_02", 2269.834, (1.0, 0.35637793, 0.08366683)),
    ("TEK_Advanced_PlatformSupportA", 8633.241, (1.0, 0.07785654)),
    ("SM_SoilPile", 94.2175, (1.0, 0.05, 0.01)),
    ("SM_RootWall_04", 361.637, (1.0, 0.10594601, 0.057188153, 0.030337699)),
    ("HammockOak02_SM", 1274.698, (1.0, 0.35, 0.01, 0.005)),
    ("UmbrellaTree_SM", 3003.104, (1.0, 0.6, 0.2, 0.02)),
    ("SM_IceCliff_03", 6441.549, (1.0, 0.2984956, 0.15200588, 0.0509264)),
    ("SM_IceCave", 1849.416, (1.0, 0.38664433, 0.20276123, 0.09498316)),
]


@family("detail")
def detail(a, s):
    """How finely the world is drawn: how much of the screen a thing covers, the level of detail a rock, tree or wall is drawn
    at for that, and the one a patch of land is drawn at."""
    covers, level, moving, land = "ComputeBoundsScreenSize", "ComputeLODForMeshes", "FStaticMeshSceneProxy::GetLOD", "FLandscapeComponentSceneProxy::CalcLODForSubsectionNoForced"
    s.function(covers, "ahead aside radius fov width height", "part")
    # `epic`: ARK's "super detail", which it turns on by itself when the graphics settings are all at Epic.
    for name in (level, moving):
        s.function(name, "epic ahead aside radius fov width height levels " + " ".join(f"size{k}" for k in range(10)), "level")
    s.function(land, "x y quads falloff factor deepest", "level")
    view, flags = "FSceneView", "FEngineShowFlags"

    def seen(across, wide, high):
        family = a.alloc(a.layouts.size("FSceneViewFamily"), "FSceneViewFamily")
        a.write(family + a.layouts.field("FSceneViewFamily", "EngineShowFlags")[0], bytes(a.layouts.size(flags)))
        a.set(family + a.layouts.field("FSceneViewFamily", "EngineShowFlags")[0], flags, "LOD", 1)
        at = a.alloc(a.layouts.size(view), view)
        a.set(at, view, "Family", family)
        a.set(at, view, "ViewRect", struct.pack("<4i", 0, 0, wide, high))
        sx = 1 / math.tan(math.radians(across) / 2)
        matrices = at + a.layouts.field(view, "ViewMatrices")[0]
        # Looking along X: right is Y, up is Z. Depth is 1 at 10 cm and 0 far away.
        for field, m in (("ProjMatrix", [sx, 0, 0, 0, 0, sx * wide / high, 0, 0, 0, 0, 0, 1, 0, 0, 10, 0]), ("ViewMatrix", [0, 0, 1, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1])):
            a.set(matrices, "FViewMatrices", field, struct.pack("<16f", *m))
        a.set(matrices, "FViewMatrices", "ViewOrigin", bytes(12))
        return at

    def mesh(q):
        (name, radius, sizes), (across, wide, high) = q
        at = seen(across, wide, high)
        data = a.alloc(a.layouts.size("FStaticMeshRenderData"), "FStaticMeshRenderData")
        a.set(data, "FStaticMeshRenderData", "ScreenSize", struct.pack("<10f", *sizes, *[0.0] * (10 - len(sizes))))
        proxy = a.alloc(a.layouts.size("FStaticMeshSceneProxy"), "FStaticMeshSceneProxy")
        a.set(proxy, "FStaticMeshSceneProxy", "ForcedLodModel", 0)
        a.set(proxy, "FStaticMeshSceneProxy", "RenderData", data)
        drawn = []
        for k, size in enumerate(sizes):
            one = a.alloc(a.layouts.size("FStaticMesh"), "FStaticMesh")
            a.set(one, "FStaticMesh", "LODIndex", k)
            a.set(one, "FStaticMesh", "ScreenSize", size)
            drawn.append(one)
        meshes = array(a, struct.pack(f"<{len(drawn)}Q", *drawn), len(drawn))
        # A little either side of how far away each change of level is.
        sx = wide * 0.5 / math.tan(math.radians(across) / 2)
        changes = [sx * radius * math.sqrt(math.pi / (size * wide * high)) for size in sizes[1:]]
        for ahead in sorted({150.0, 2500.0, 20000.0, 90000.0, *(round(c * k, 1) for c in changes for k in (0.98, 1.02, 1.47, 1.51))}):
            for aside in (0.0, ahead * 0.6):
                a.write(proxy + a.layouts.field("FStaticMeshSceneProxy", "Bounds")[0], struct.pack("<7f", ahead, aside, 0.0, radius, radius, radius, radius))
                asked = [ahead, aside, radius, across, float(wide), float(high)]
                s.add(covers, name, asked, [a.call(covers, floats(a, ahead, aside, 0.0, 1.0), radius, at, returns="float")])
                for epic in (0, 1):
                    a.write(BASE + a.rva("GIsSuperDetailMode"), bytes([epic]))
                    shown = [float(epic), *asked, float(len(sizes)), *sizes, *[0.0] * (10 - len(sizes))]
                    s.add(level, name, shown, [a.call(level, meshes, at, floats(a, ahead, aside, 0.0, 1.0), radius, -1, 1.0, returns="i32") & 0xFF])
                    s.add(moving, name, shown, [a.call(moving, proxy, at, returns="i32")])
    screens = ((90.0, 1920, 1080), (70.0, 2560, 1440), (110.0, 3440, 1440))
    s.each([(m, screens[k % 3]) for k, m in enumerate(MESHES)], mesh)

    def patch(q):
        quads, falloff, factor, deepest = q
        kind = "FLandscapeComponentSceneProxy"
        at, proxy = seen(90.0, 1920, 1080), a.alloc(a.layouts.size(kind), kind)
        # As its constructor makes it from the map's settings.
        far = min(factor * 1.5, 10.0) ** 2 if falloff == "SquareRoot" else factor
        for field, value in (("HeightmapTexture", 0), ("SubsectionSizeQuads", quads), ("SubsectionSizeVerts", quads + 1), ("NumSubsections", 2), ("ForcedLOD", -1), ("LODBias", 0),
                             ("MaxLOD", min(deepest, (quads + 1).bit_length() - 2)), ("LODDistance", math.sqrt(2.0 * quads * quads) * 2.0 / far), ("DistDiff", -math.sqrt(quads * quads / 2.0)),
                             ("LODFalloff", a.layouts.enum("ELandscapeLODFalloff::Type")[falloff])):
            a.set(proxy, kind, field, value)
        middle = quads / 2
        for away in (0.0, 60.0, 150.0, 230.0, 240.0, 400.0, 448.0, 450.0, 520.0, 800.0, 807.0, 810.0, 1000.0, 1166.0, 1169.0, 1400.0, 1600.0, 6000.0):
            for x, y in ((away, 0.0), (away * -0.6, away * 0.8)):
                eye = [middle + x, middle + y]
                s.add(land, "patch", eye + [float(quads), 0.0 if falloff == "Linear" else 1.0, factor, float(deepest)],
                      [a.call(land, proxy, at, 0, 0, floats(a, *eye), returns="i32")])
    # The Island's own (127, linear, 1, 4) first; then the other sizes, falloff and factors a map can have.
    s.each([(127, "Linear", 1.0, 4), (127, "Linear", 1.0, 6), (63, "Linear", 1.0, 5), (127, "SquareRoot", 1.0, 6), (63, "Linear", 2.0, 5), (127, "Linear", 0.5, 4)], patch)

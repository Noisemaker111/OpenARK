"""What ARK's client functions are asked. Inputs come from what the game has: the angles and places a player can be in, the
screens it can run on, its settings file and its own animations."""
import math
import random
import re
import struct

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


@family("weights")
def weights(a, s):
    """How much of each animation shows while one slides into another."""
    tick, state = "FAnimationRuntime::TickBlendWeight", "FAnimNode_StateMachine::GetStateWeight"
    s.function(tick, "seconds wanted weight left", "weight left")

    def step(q):
        weight, left = floats(a, q[2]), floats(a, q[3])
        a.call(tick, q[0], q[1], weight, left)
        s.add(tick, "step", list(q), read_floats(a, weight, 1) + read_floats(a, left, 1))
    s.each([(seconds, wanted, weight, left) for seconds in (1 / 144, 1 / 60, 0.1, 0.5) for wanted in (0.0, 0.35, 1.0) for weight in (0.0, 0.2, 0.5, 0.99, 1.0)
            for left in (0.0, 0.004, 0.15, 0.4)], step)

    # Up to three slides at once, each from one of four states to another, with how far it is.
    s.function(state, "state now from1 to1 part1 from2 to2 part2 from3 to3 part3", "weight")
    entry, machine = "FAnimationActiveTransitionEntry", "FAnimNode_StateMachine"

    def show(q):
        now, slides = q
        size = a.layouts.size(entry)
        block = a.alloc(size * 3, entry)
        for k, (from_, to, part) in enumerate(slides):
            for field, value in (("PreviousState", from_), ("NextState", to), ("Alpha", part)):
                a.set(block + size * k, entry, field, value)
        at = a.alloc(a.layouts.size(machine), machine)
        a.set(at, machine, "CurrentState", now)
        a.set(at, machine, "ActiveTransitionArray", struct.pack("<Qii", block, len(slides), 3))
        # A slide that is not there is -1.
        shown = [float(v) for k in range(3) for v in (slides[k] if k < len(slides) else (-1, -1, 0.0))]
        for which in range(4):
            s.add(state, "graph", [float(which), float(now), *shown], [a.call(state, at, which, returns="float")])
    slides = [[], [(0, 1, 0.0)], [(0, 1, 0.3)], [(1, 0, 1.0)], [(2, 2, 0.4)], [(0, 1, 0.8), (1, 2, 0.25)], [(0, 1, 0.5), (1, 0, 0.5)], [(3, 1, 0.9), (1, 2, 0.6), (2, 3, 0.1)],
              [(0, 1, 0.7), (1, 0, 0.35), (0, 1, 0.05)], [(0, 1, 1.0), (1, 2, 1.0), (2, 3, 1.0)]]
    s.each([(k[-1][1] if k else 2, k) for k in slides], show)


@family("shadows")
def shadows(a, s):
    """The ball each of the sun's shadow maps covers, of the view between two depths: its size is how fine the shadow is."""
    name, view, sun = "FDirectionalLightSceneProxy::GetShadowSplitBoundsDepthRange", "FSceneView", "FDirectionalLightSceneProxy"
    s.function(name, "near far fov width height", "depth radius")

    def ask(q):
        near, far, (across, wide, high) = q
        sx = 1 / math.tan(math.radians(across) / 2)
        at = a.alloc(a.layouts.size(view), view)
        matrices = at + a.layouts.field(view, "ShadowViewMatrices")[0]
        for field, m in (("ProjMatrix", [sx, 0, 0, 0, 0, sx * wide / high, 0, 0, 0, 0, 0, 1, 0, 0, 10, 0]), ("ViewMatrix", [0, 0, 1, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1])):
            a.set(matrices, "FViewMatrices", field, struct.pack("<16f", *m))
        light, out = a.alloc(a.layouts.size(sun), sun), a.alloc(16)
        a.write(light + a.layouts.field(sun, "WorldToLight")[0], struct.pack("<16f", 0.6, 0, 0.8, 0, 0, 1, 0, 0, -0.8, 0, 0.6, 0, 0, 0, 0, 1))
        a.call(name, light, out, at, floats(a, 0.0, 0.0, 0.0), near, far, 0)
        x, _, _, radius = read_floats(a, out, 4)
        s.add(name, "slice", [near, far, across, float(wide), float(high)], [x, radius])
    s.each([(near, far, screen) for near, far in ((10.0, 300.0), (10.0, 1500.0), (800.0, 2400.0), (2300.0, 9500.0), (9000.0, 26000.0), (25000.0, 30000.0), (26000.0, 52000.0))
            for screen in ((90.0, 1920, 1080), (70.0, 2560, 1440), (110.0, 3440, 1440), (100.0, 1280, 1024), (40.0, 1920, 1080))], ask)

"""What ARK's client functions are asked. Inputs come from what the game has: the angles and places a player can be in, the
screens it can run on, its settings file and its own animations."""
import math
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

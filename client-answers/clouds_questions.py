"""What ARK's cloud library is asked: where the light volumes of its clouds lie for each height and direction of the sun, with
the clouds of every sky the game ships, and the random numbers its clouds are made of."""
import math
import re
from pathlib import Path

from ask import family, floats, read_floats
from sky_libraries import Made

NODE, SETUP = "simul::clouds::CellularCloudNode", "simul::clouds::LightingSetupStruct"
SEQUENCES = Path.home() / ".cache/openark/sky/sequences"


def clouds():
    """The different clouds the game's skies have: squares across and up, and base, height and width in km."""
    out = {}
    for file in sorted(SEQUENCES.rglob("*.uasset")):
        text = file.read_bytes().decode("latin-1")
        for part in text.split('"GridHeight"')[1:]:
            numbers = lambda name: [float(v) for v in re.findall(rf'"{name}": "\s*([-\d.e]+)"', part)]
            grid = [int(re.match(r': "\s*(\d+)"', part)[1]), int(numbers("GridWidth")[0])]
            for base, height, width in zip(numbers("cloud_base_km"), numbers("cloud_height_km"), numbers("cloud_width_km")):
                out.setdefault((grid[1], grid[0], base, height, width), file.stem)
    if not out:
        raise ValueError(f"no clouds in {SEQUENCES}")
    return [(name, *values) for values, name in out.items()]


@family("cloud_light")
def light(a, s):
    """The box each light of the clouds is swept through: along which side, how many squares, and its place in the clouds."""
    setup, matrix = "CellularCloudNode::CalcLightingSetup", "CellularCloudNode::GetTransformLightspaceToCloudspaceMatrix"
    given = "across up base height width sun.x sun.y sun.z"
    s.function(setup, given, "axis across along deep", f"simul::clouds::{setup}")
    s.function(matrix, given, " ".join(f"m{c}{r}" for c in range(4) for r in range(4)), f"simul::clouds::{matrix}")
    cloud = Made(a, NODE, "??0CellularCloudNode@clouds@simul@@QEAA@XZ")
    node = cloud.at
    # As the game's keyframer leaves it: the clouds repeat, and the light reaches half a box past them.
    a.set(node, NODE, "LightExtend", 0.5)
    a.set(node, NODE, "Wrap", 1)

    def ask(q):
        (name, across, up, base, height, width), sun = q
        for field, value in (("GridWidth", across), ("GridLength", across), ("GridHeight", up)):
            a.set(node, NODE, field, value)
        out = a.alloc(a.layouts.size(SETUP), SETUP)
        box = [v * 1000.0 for v in (base, width, height)]
        cloud(f"simul::clouds::{setup}", out, floats(a, *sun, 0.0), *box, returns="int")
        at = lambda field: out + a.layouts.field(SETUP, field)[0]
        axis = a.u32(out)
        shown = [float(across), float(up), base, height, width, *sun]
        s.add(setup, name, shown, [axis, *(a.u32(at("light_gridsizes") + 4 * k) for k in range(3))])
        rows = read_floats(a, cloud(f"simul::clouds::{matrix}", axis, at("light_vector"), at("light_origin"), at("light_scales"), *box, returns="int"), 16)
        s.add(matrix, name, shown, [rows[4 * r + c] for c in range(4) for r in range(4)])
    # Straight up, high, low, at and under the lowest height the clouds are lit from; from every side.
    suns = [(0.0, 0.0, 1.0)] + [(math.cos(up) * math.sin(way), math.cos(up) * math.cos(way), math.sin(up))
                                for up in (1.2, 0.6, 0.21, 0.19, 0.06, 0.03, -0.3) for way in (0.3, 1.2, 2.5, 3.6, 4.4, 5.9)]
    every = clouds()
    s.each([(every[(5 * k) % len(every)], sun) for k, sun in enumerate(suns * 4)], ask)


@family("cloud_noise")
def noise(a, s):
    """The random numbers the shape of the clouds is made from, and how fine a noise the grid of the clouds can hold."""
    name, limit = "RandomNumberGenerator::FRand", "CellularCloudGrid::LimitNoiseByGrid"
    s.function(name, "seed", " ".join(f"r{k}" for k in range(12)), False)
    s.function(limit, "across finest", "octaves", f"simul::clouds::{limit}")

    def ask(seed):
        at = a.alloc(24)
        a.call(a.maths["??0RandomNumberGenerator@math@simul@@QEAA@XZ"], at)
        a.call(a.maths["?Seed@RandomNumberGenerator@math@simul@@QEAAXH@Z"], at, seed)
        s.add(name, "seed", [float(seed)], [a.call(a.maths["?FRand@RandomNumberGenerator@math@simul@@QEBAMMM@Z"], at, 0.0, 1.0, returns="float") for _ in range(12)])
    s.each([0, 1, 2, 3, 7, 21, 42, 100, 1234, 4357, 20000, 65535, 99999, 1000003], ask)

    def octaves(q):
        across, finest = q
        node = a.alloc(a.layouts.size(NODE), NODE)
        # More octaves than any grid holds: what is left is what the grid allows.
        for field, value in (("GridWidth", across), ("GridLength", across), ("NoiseResolution", finest), ("NoiseOctaves", 10)):
            a.set(node, NODE, field, value)
        a.call(f"simul::clouds::{limit}", node)
        s.add(limit, "grid", [float(across), float(finest)], [a.u32(node + a.layouts.field(NODE, "NoiseOctaves")[0])])
    s.each([(across, finest) for across in (32, 64, 128, 256, 512) for finest in (4, 8, 16, 32)], octaves)


KEYFRAME, KEYFRAMER = "simul::clouds::CloudKeyframe", "simul::clouds::CloudKeyframer"
# What a keyframe holds, as the sky's own text calls it and as the library does.
HELD = {"time": "time", "cloudiness": "cloudiness", "distributionBaseLayer": "distribution_base_layer", "distributionTransition": "distribution_transition",
        "upperDensity": "upper_density", "persistence": "persistence", "diffusivity": "diffusivity", "cloud_base_km": "cloud_base_km",
        "cloud_height_km": "cloud_height_km", "cloud_width_km": "cloud_width_km", "direct_light": "direct_light", "indirect_light": "indirect_light",
        "ambient_light": "ambient_light", "light_asymmetry": "light_asymmetry", "extinction": "extinction", "fractal_amplitude": "fractal_amplitude",
        "fractal_wavelength": "fractal_wavelength", "edgeSharpness": "edge_sharpness", "baseNoiseFactor": "base_noise_factor", "churn": "churn",
        "wind_speed": "wind_speed", "wind_direction": "wind_direction", "offsetx": "offsetx", "offsety": "offsety"}


def days():
    """The keyframes of each different sky the game has, in the order of the day."""
    out = {}
    for file in sorted(SEQUENCES.rglob("*.uasset")):
        text = file.read_bytes().decode("latin-1")
        start = text.find('"cloudKeyframer"')
        if start < 0:
            continue
        start = text.index('"keyframes"', start)
        keys = []
        # A rain cloud's keyframe has a list of its own in it: the ring it is cut to.
        text = re.sub(r'"masks":\s*\[[^\]]*\]', "", text[start:])
        for part in text[:text.index("]")].split("{")[1:]:
            numbers = dict(re.findall(r'"([\w.]+)": "\s*([-\d.e+]+)"', part))
            keys.append(tuple(float(numbers[name]) for name in HELD))
        out.setdefault(tuple(keys), file.stem)
    if not out:
        raise ValueError(f"no cloud keyframes in {SEQUENCES}")
    return [(name, keys) for keys, name in out.items()]


@family("cloud_keys")
def keys(a, s):
    """How the clouds go from one keyframe of a sky to the next, and how far the wind has carried them by then."""
    mix, drift = "CloudKeyframer::InterpolateKeyframe", "CloudKeyframer::CalcOffsets"
    held = lambda k: " ".join(f"{k}.{name}" for name in HELD.values())
    s.function(mix, f"time part {held('from')} {held('to')}", " ".join(list(HELD.values())[1:]),
               "?InterpolateKeyframe@CloudKeyframer@clouds@simul@@IEBAXPEAUCloudKeyframe@23@PEBU423@1M@Z")
    s.function(drift, " ".join(f"time{k} speed{k} heading{k}" for k in range(4)), "x1 y1 x2 y2 x3 y3", f"simul::clouds::{drift}")
    names = list(HELD.values())
    # The mark by which the game sees that a keyframe was changed and the drift is to be worked out again.
    a.answer("simul::clouds::CloudKeyframer::GetOffsetChecksum", lambda a: 0)

    def keyframer():
        at = a.alloc(a.layouts.size(KEYFRAMER), KEYFRAMER)
        # As its constructor leaves them; no sky changes them.
        a.set(at, KEYFRAMER, "TimeFactor", 86400.0)
        for flag in ("ExplicitOffsets", "OverrideWind"):
            a.set(at, KEYFRAMER, flag, 0)
        return at

    def keyframe(values):
        at = a.alloc(a.layouts.size(KEYFRAME), KEYFRAME)
        a.call("??0CloudKeyframe@clouds@simul@@QEAA@XZ", at)
        for name, value in zip(names, values):
            a.set(at, KEYFRAME, name, value)
        return at

    def ask_mix(q):
        name, one, two, time, part = q
        out = keyframe([time] + [0.0] * (len(names) - 1))
        a.call("?InterpolateKeyframe@CloudKeyframer@clouds@simul@@IEBAXPEAUCloudKeyframe@23@PEBU423@1M@Z",
               keyframer(), out, keyframe(one), keyframe(two), part)
        s.add(mix, name, [time, part, *one, *two], [read_floats(a, out + a.layouts.field(KEYFRAME, f)[0], 1)[0] for f in names[1:]])

    def ask_drift(q):
        name, four = q
        at, frames = keyframer(), [keyframe(k) for k in four]
        for axis in (0, 4):
            a.write(at + a.layouts.field(KEYFRAMER, "initialOffset")[0] + axis, bytes(4))
        table = a.alloc(8 * len(frames))
        for k, frame in enumerate(frames):
            a.write(table + 8 * k, frame.to_bytes(8, "little"))
        vector = at + a.layouts.field(KEYFRAMER, "keyframes")[0]
        for k, end in enumerate((table, table + 8 * len(frames), table + 8 * len(frames))):
            a.write(vector + 8 * k, end.to_bytes(8, "little"))
        a.call(f"simul::clouds::{drift}", at)
        moved = [read_floats(a, f + a.layouts.field(KEYFRAME, "offsetx")[0], 2) for f in frames[1:]]
        s.add(drift, name, [k[names.index(f)] for k in four for f in ("time", "wind_speed", "wind_direction")], [v for xy in moved for v in xy])

    mixes, drifts = [], []
    for name, day in days():
        for k, one in enumerate(day):
            two, last = day[(k + 1) % len(day)], k + 1 == len(day)
            span = two[0] + (1.0 if last else 0.0) - one[0]
            mixes += [(name, one, two, one[0] + span * part, part) for part in (0.0, 0.125, 0.4, 0.75, 1.0)]
        drifts += [(name, day[k:k + 4]) for k in range(len(day) - 3)]
    s.each(mixes, ask_mix)
    s.each(drifts, ask_drift)

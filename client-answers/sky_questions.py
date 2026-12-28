"""What ARK's sky library is asked: its air, haze and sunlight at the heights and angles its own tables cover, with the haze
of every keyframe of every sky the game ships."""
import math
import re
from pathlib import Path

import ark_image
from ask import family, floats, read_floats

SKY, HAZE = "simul::sky::Sky", "simul::sky::HazeStruct"
SEQUENCES = Path.home() / ".cache/openark/sky/sequences"
HEIGHTS = [-1.0, 0.0, 0.05, 0.3, 1.0, 2.0, 5.0, 8.5, 11.0, 11.5, 15.0, 20.0, 20.5, 26.0, 32.0, 33.0, 40.0, 47.0, 47.5, 51.0, 55.0, 60.0, 63.9]
ANGLES = [-1.5, -0.8, -0.2, -0.05, -0.01, 0.0, 0.005, 0.05, 0.3, 0.9, 1.5]


class Air:
    """A sky as the library's own constructor leaves it. Nothing asked here changes it."""

    def __init__(self, a):
        size = a.layouts.size(SKY)
        self.a, self.at = a, a.alloc(size, SKY)
        a.call("??0Sky@sky@simul@@QEAA@XZ", self.at)
        # A sky is several classes in one, each with a table of its functions and a place of its own in it. A function is
        # handed the place of the class that declares it; one in no table is handed the whole sky.
        self.places = {}
        for place in range(self.at, self.at + size, 8):
            table = a.u64(place) - ark_image.BASE
            if "vftable" not in a.names.get(table, ""):
                continue
            while (entry := a.u64(ark_image.BASE + table)) and ark_image.BASE < entry < ark_image.TRAPS:
                self.places.setdefault(self._behind_jump(entry), place)
                table += 8
                if table in a.names:
                    break

    def _behind_jump(self, entry):
        code = self.a.read(entry, 5)
        return entry + 5 + int.from_bytes(code[1:], "little", signed=True) if code[0] == 0xE9 else entry

    def __call__(self, code, *args, returns="float"):
        address = ark_image.BASE + self.a.rva(code)
        return self.a.call(address, self.places.get(address, self.at), *args, returns=returns)


def hazes():
    """The haze of every keyframe the game's skies have: amount, base and scale height, eccentricity, mie and rayleigh."""
    out = {}
    for file in sorted(SEQUENCES.rglob("*.uasset")):
        text = file.read_bytes().decode("latin-1")
        if '"HazeScaleKm"' not in text:
            continue
        numbers = lambda name: [[float(v) for v in m.split(",")] for m in re.findall(rf'"{name}": "([^"]*)"', text)]
        columns = [numbers(n) for n in ("Haze", "HazeBaseKm", "HazeScaleKm", "HazeEccentricity", "Mie")]
        if len({len(c) for c in columns}) != 1:
            raise ValueError(f"{file.name}: its keyframes do not all have every haze number")
        rayleigh = numbers("Rayleigh")[0][:3]
        for haze, base, scale, eccentricity, mie in zip(*columns):
            out.setdefault(tuple(haze + base + scale + eccentricity + mie[:3] + rayleigh), f"{file.stem}")
    if not out:
        raise ValueError(f"no skies in {SEQUENCES}")
    return [(name, list(values)) for values, name in out.items()]


def haze_struct(a, v):
    at = a.alloc(a.layouts.size(HAZE), HAZE)
    for field, value in zip(("haze", "haze_base_height_km", "haze_scale_height_km", "eccentricity"), v):
        a.set(at, HAZE, field, value)
    for field, from_ in (("mie", 4), ("rayleigh", 7)):
        a.write(at + a.layouts.field(HAZE, field)[0], a.read(floats(a, *v[from_:from_ + 3], 0.0), 16))
    return at


HAZE_INPUTS = "haze base scale eccentricity mie.x mie.y mie.z rayleigh.x rayleigh.y rayleigh.z"


@family("sky_air")
def air(a, s):
    """The air, ozone and warmth at each height, along a ray, and how a warm thing glows."""
    sky = Air(a)
    at = {"GetTemperatureKelvins": "kelvin", "GetDensityFactorAtAltitude": "air", "GetOzoneAtAltitude": "ozone"}
    for name, out in at.items():
        s.function(f"Sky::{name}", "km", out, f"{SKY}::{name}")

    def ask(km):
        for name in at:
            s.add(f"Sky::{name}", "height", [km], [sky(f"{SKY}::{name}", km)])
    s.each(HEIGHTS, ask)

    ray = {"GetOpticalLength": ("air", "?GetOpticalLength@Sky@sky@simul@@UEBAMMM@Z"), "GetOzoneOpticalLength": ("ozone", f"{SKY}::GetOzoneOpticalLength")}
    for name, (out, code) in ray.items():
        s.function(f"Sky::{name}", "elevation km", out, code)

    def along(q):
        for name, (_, code) in ray.items():
            s.add(f"Sky::{name}", "ray", list(q), [sky(code, *q)])
    s.each([(angle, km) for angle in ANGLES if angle > -0.02 for km in HEIGHTS if km >= 0], along)

    s.function("BaseSky::GetDistanceToAltitude", "elevation km", "km", "simul::sky::BaseSky::GetDistanceToAltitude")
    s.each([(angle, km) for angle in ANGLES for km in HEIGHTS if km >= 0],
           lambda q: s.add("BaseSky::GetDistanceToAltitude", "ray", list(q),
                           [sky("simul::sky::BaseSky::GetDistanceToAltitude", *q, 64.0, 1)]))

    s.function("Sky::Blackbody", "kelvin nm", "glow", f"{SKY}::Blackbody")
    s.each([(100.0 + 500.0 * k / 64, nm) for k in range(64) for nm in (630.0, 540.0, 450.0)],
           lambda q: s.add("Sky::Blackbody", "glow", list(q), [a.call(f"{SKY}::Blackbody", *q, returns="float")]))


@family("sky_haze")
def haze(a, s):
    """What haze does to light: how thick it is at a height and along a ray, and how bright it is around the sun."""
    sky = Air(a)
    thick, long, glow = "BaseSky::GetHazeFactorAtAltitude", "Sky::GetHazeOpticalLength", "Sky::GetInscatterAngularMultiplier"
    s.function(thick, f"{HAZE_INPUTS} km", "haze", f"simul::sky::{thick}")
    s.function(long, f"{HAZE_INPUTS} elevation km", "haze", f"simul::sky::{long}")
    s.function(glow, f"{HAZE_INPUTS} cosine share", "x y z", f"simul::sky::{glow}")

    def ask(q):
        name, v = q
        given = lambda: haze_struct(a, v)
        for km in (0.0, 0.1, 0.5, 1.0, 3.0, 12.0):
            s.add(thick, name, v + [km], [sky(f"simul::sky::{thick}", km, given())])
            for angle in (-0.2, -0.01, 0.0, 0.005, 0.3, 1.5):
                s.add(long, name, v + [angle, km], [sky(f"simul::sky::{long}", angle, km, given())])
        for degrees in (0, 3, 20, 90, 140, 180):
            for share in (0.0, 0.4, 1.0):
                out, cosine = a.alloc(16), math.cos(math.radians(degrees))
                sky(f"simul::sky::{glow}", out, cosine, share, given(), returns="int")
                s.add(glow, name, v + [cosine, share], read_floats(a, out, 3))
    s.each(hazes()[::3], ask)


@family("sky_overcast")
def overcast(a, s):
    """How much of the light a layer of cloud takes, between two heights below, in and above it."""
    kind, name, sky = "simul::sky::OvercastStruct", "BaseSky::GetOvercastAtAltitudeRange", Air(a)
    s.function(name, "overcast base height from to", "share", f"simul::sky::{name}")

    def ask(q):
        given = a.alloc(a.layouts.size(kind), kind)
        for field, value in zip(("overcast", "overcast_base_km", "overcast_scale_km"), q):
            a.set(given, kind, field, value)
        s.add(name, "layer", list(q), [sky(f"simul::sky::{name}", given, *q[3:])])
    # The three strengths the game's skies have, and full cover.
    s.each([(amount, base, height, low, high) for amount in (0.33, 0.521, 0.588, 1.0) for base, height in ((0.5, 1.0), (1.5, 2.5), (3.0, 4.0))
            for low in (0.0, 0.5, 1.2, 2.0, 3.5, 8.0) for high in (0.0, 0.5, 1.7, 3.0, 5.0, 15.0)], ask)


@family("sky_light")
def light(a, s):
    """What lights the world: the sun and the moon through the air, the glow of the sky along a ray, and the light it
    casts on the ground. All inputs are `sky...`: moonlight is a hundred thousandth of sunlight, so each answer is judged by its own size."""
    sky = Air(a)
    # The tables every answer reads. A sky fills them when first asked, and keeps them.
    for table in ("MakeSkyLookupTable", "MakeDensityLookupTable"):
        sky(f"{SKY}::{table}", returns="int")
    kind, base = "simul::sky::OvercastStruct", a.layouts.field(SKY, "SunIrradiance")[0]
    sun = read_floats(a, sky.at + base, 4)
    waves, stars = [630.0, 540.0, 450.0, 0.0], [0.00001, 0.00001, 0.00001, 0.0]
    codes = {
        "Sky::GetSunlightFactor": "?GetSunlightFactor@Sky@sky@simul@@MEBA?AUfloat4@23@MAEBU423@UHazeStruct@23@@Z",
        "BaseSky::GetSunlightColour": "?GetSunlightColour@BaseSky@sky@simul@@UEBA?AUfloat4@23@MAEBU423@0UHazeStruct@23@@Z",
        "BaseSky::GetLocalMoonIrradiance": "simul::sky::BaseSky::GetLocalMoonIrradiance",
        "BaseSky::GetAmbientLight": "simul::sky::BaseSky::GetAmbientLight",
        "Sky::GetAnisotropicInscatterFactor": f"{SKY}::GetAnisotropicInscatterFactor",
        "Sky::GetIsotropicInscatter": f"{SKY}::GetIsotropicInscatter",
    }
    for name, code in codes.items():
        s.function(name, "sky...", "x y z w", code)

    def ask(q):
        (file, v), up, moon_up, km, cover = q
        to_sun = [0.6 * math.cos(up), 0.8 * math.cos(up), math.sin(up), 0.0]
        to_moon = [math.cos(moon_up), 0.0, math.sin(moon_up), 0.0]
        clouds = a.alloc(a.layouts.size(kind), kind)
        for field, value in zip(("overcast", "overcast_base_km", "overcast_scale_km"), cover):
            a.set(clouds, kind, field, value)
        given = lambda: haze_struct(a, v)
        at = lambda numbers: floats(a, *numbers)
        shown = [*v, *sun[:3], sun[3], *stars[:3], *to_sun[:3], *to_moon[:3], *cover, km]

        def asked(name, extra, *args):
            out = a.alloc(16)
            sky(codes[name], out, *args, returns="int")
            s.add(name, f"{file} sun {up} moon {moon_up} km {km} cloud {cover[0]} {extra}", [*shown, *extra], read_floats(a, out, 4))
        lights = lambda: (at(sun), at(stars), at(to_sun), at(to_moon), given(), at(waves), clouds)
        asked("Sky::GetSunlightFactor", [], km, at(to_sun), given())
        asked("BaseSky::GetSunlightColour", [], km, at(sun), at(to_sun), given())
        asked("BaseSky::GetLocalMoonIrradiance", [], km, at(sun), at(to_moon), at(to_sun), given())
        asked("BaseSky::GetAmbientLight", [], at(waves), km, at(sun), at(stars), at(to_sun), at(to_moon), given(), clouds)
        for angle, far, steps in ((1.5707964, 100000.0, 1), (0.02, 300.0, 1), (0.4, 40.0, 6), (-0.1, 5.0, 3)):
            asked("Sky::GetAnisotropicInscatterFactor", [angle, far, float(steps)], 1, km, angle, 0.0, far, *lights(), 0, steps)
            asked("Sky::GetIsotropicInscatter", [angle, far, float(steps)], km, angle, 0.0, far, *lights(), 0, steps)
    clear, grey = (0.0, 0.0, 1.0), (0.588, 1.5, 2.5)
    every = hazes()
    s.each([(every[(3 * n) % len(every)], up, moon_up, km, cover) for n, (up, moon_up, km, cover) in enumerate(
        (up, moon_up, km, cover) for up in (-0.4, -0.03, 0.0, 0.04, 0.35, 1.2) for moon_up in (-0.6, 0.5) for km in (0.0, 2.0, 9.0) for cover in (clear, grey))], ask)

"""What ARK's client is asked about sound: every different cue the game has, played as `FActiveSound::UpdateWaveInstances`
plays it, with the numbers of ARK's own files (`tools/sound-files.sh` reads those)."""
import json
import math
import re
import struct
from pathlib import Path

from ark_image import BASE, GoOn
from ask import family, floats, read_floats
from engine_calls import construct, name_bytes

FILES = Path.home() / ".cache/openark/sounds"
# The kinds of node, in the order both sides number them.
KINDS = ["WavePlayer", "Modulator", "Random", "Mixer", "Delay", "Looping", "Concatenator", "Enveloper", "Attenuation", "ModulatorContinuous",
         "ParamCrossFade", "DistanceCrossFade", "Doppler", "LocalPlayer", "Branch", "VehicleEngine", "Oscillator"]
ALGORITHMS = ["ATTENUATION_Linear", "ATTENUATION_Logarithmic", "ATTENUATION_Inverse", "ATTENUATION_LogReverse", "ATTENUATION_NaturalSound"]
ATTENUATION = ["bAttenuate", "bSpatialize", "bAttenuateWithLPF", "DistanceAlgorithm", "AttenuationShape", "dBAttenuationAtMax", "OmniRadius",
               "AttenuationShapeExtents", "ConeOffset", "FalloffDistance", "LPFRadiusMin", "LPFRadiusMax"]
CLASS = ["Volume", "Pitch", "StereoBleed", "LFEBleed", "VoiceCenterChannelVolume", "RadioFilterVolume", "RadioFilterVolumeThreshold", "bAlwaysPlay",
         "bIsUISound", "bIsMusic", "bReverb", "bCenterChannelOnly", "bApplyEffects", "OutputTarget"]
FADES = ["FadeInDistanceStart", "FadeInDistanceEnd", "FadeOutDistanceStart", "FadeOutDistanceEnd", "Volume"]
ENGINE = ["FadeInRPMStart", "FadeInRPMEnd", "FadeOutRPMStart", "FadeOutRPMEnd", "MaxPitchMultiplier"]
PARAM = ["Default", "MinInput", "MaxInput", "MinOutput", "MaxOutput", "ParamMode"]
KEY = ["InterpMode", "TangentMode", "TangentWeightMode", "Time", "Value", "ArriveTangent", "ArriveTangentWeight", "LeaveTangent", "LeaveTangentWeight"]
# What a wave says of how it is heard.
WAVE = ["Volume", "Pitch", "bLooping", "bApplyRadioFilterOverride", "SoundClassObject", "AttenuationSettings"]
# What a wave is heard with after each step, and which of the flags are asked.
HEARD = ["Volume", "VolumeMultiplier", "Pitch", "PlayPriority", "HighFrequencyGain", "StartTime", "OmniRadius", "VoiceCenterChannelVolume",
         "RadioFilterVolume", "RadioFilterVolumeThreshold", "StereoBleed", "LFEBleed"]
MARKS = ["bApplyRadioFilter", "bUseSpatialization", "bEQFilterApplied", "bIsUISound", "bIsMusic", "bReverb", "bCenterChannelOnly"]
# Where `FMath::SRand` keeps its number.
DICE = BASE + 0x4BE3E6C
# Seconds that pass, and what happens after: 0 nothing, 1 every wave that does not repeat has ended, 2 it is played again.
STEPS = [(0.0, 0), (0.033, 0), (0.25, 1), (0.033, 0), (1.0, 1), (0.033, 1), (4.0, 0), (0.033, 2), (0.0, 0), (0.1, 1), (0.033, 0)]


def read(name):
    with open(FILES / name) as lines:
        for line in lines:
            yield json.loads(line)


class Cooked:
    """The sound files of the game, by the name others call them by."""

    def __init__(self):
        self.cues, self.waves, self.things = [], [], {}
        for file in ("all.jsonl", "waves.jsonl"):
            for d in read(file):
                path = re.sub(r"^.*?(ShooterGame|Engine)/Content/", lambda m: "/Game/" if m[1] == "ShooterGame" else "/Engine/", d["path"])[:-7]
                parts = {e["name"]: (e["class"], {p["name"]: p["value"] for p in e["props"]}) for e in d["exports"]}
                for name, (kind, props) in parts.items():
                    if kind == "SoundCue":
                        self.cues.append((path, props, parts))
                    if kind == "SoundWave":
                        self.waves.append((path, props, name))
                    if kind in ("SoundWave", "SoundClass", "SoundAttenuation"):
                        self.things[f"{path}.{name}".lower()] = (kind, props)

    def named(self, ref):
        """What `SoundWave'/Game/...'` points at."""
        name = re.search(r"'(.*)'", ref)[1].lower()
        if name not in self.things:
            raise KeyError(f"{ref} is not among the files")
        return self.things[name][1]


class Builder:
    """Makes ARK's own objects of what the files say. A setting it does not know is an error."""

    def __init__(self, a, files):
        self.a, self.files, self.names = a, files, {}

    def array(self, obj, kind, field, data, count):
        a = self.a
        items = a.alloc(max(len(data), 16))
        a.write(items, data)
        a.write(obj + a.layouts.field(kind, field)[0], struct.pack("<Qii", items, count, count))

    def struct(self, obj, kind, values):
        """Numbers, flags and vectors by name into a structure."""
        a = self.a
        for name, value in values.items():
            if name == "DistanceAlgorithm":
                value = ALGORITHMS.index(value)
            elif name == "AttenuationShape":
                value = ["Sphere", "Capsule", "Box", "Cone"].index(value.split("::")[-1].replace("EAttenuationShape_", ""))
            elif name == "OutputTarget":
                value = ["Speaker", "Controller", "ControllerFallbackToSpeaker"].index(value.split("::")[-1].replace("EAudioOutputTarget_", ""))
            elif name == "ParamMode":
                value = ["MPM_Normal", "MPM_Abs", "MPM_Direct"].index(value.split("::")[-1])
            if isinstance(value, dict):
                a.write(obj + a.layouts.field(kind, name)[0], struct.pack("<3f", value["X"], value["Y"], value["Z"]))
            elif name == "ParameterName":
                a.write(obj + a.layouts.field(kind, name)[0], name_bytes(a, value))
            elif isinstance(value, (int, float, bool)):
                a.set(obj, kind, name, value)
            else:
                raise ValueError(f"{kind}.{name} = {value!r}")


def attenuation(a, at):
    """The numbers of ARK's `FAttenuationSettings` that lie at `at`."""
    out = []
    for name in ATTENUATION:
        if name == "AttenuationShapeExtents":
            out += read_floats(a, at + a.layouts.field("FAttenuationSettings", name)[0], 3)
        else:
            v = a.get(at, "FAttenuationSettings", name)
            out.append(v if isinstance(v, float) else int(v))
    return out


def told(a, w):
    """What a heard wave is told to the mixer with."""
    marks = sum(a.get(w, "FWaveInstance", m) << n for n, m in enumerate(MARKS))
    return [a.get(w, "FWaveInstance", "LoopingMode"), marks, a.get(w, "FWaveInstance", "OutputTarget"), *(a.get(w, "FWaveInstance", f) for f in HEARD)]


def play(a, files, cue_name, cue_props, parts, k, params=None):
    """Everything one question says: the numbers for our side, and ARK's objects. `params`, when cues share them, are the
    names of the numbers the game sets, which both sides number. `parts` is the name of a wave that is played by itself."""
    b = Builder(a, files)
    params = [] if params is None else params
    waves, order, made = [], {}, []

    def param(name):
        if name not in params:
            params.append(name)
        return params.index(name)

    def asset(ref):
        obj = construct(a, "USoundAttenuation")
        b.struct(obj + a.layouts.field("USoundAttenuation", "Attenuation")[0], "FAttenuationSettings", files.named(ref)["Attenuation"])
        return obj

    def wave(ref):
        for n, (name, obj) in enumerate(waves):
            if name == ref:
                return n
        obj = construct(a, "USoundWave")
        for name, value in files.named(ref).items():
            if name in ("Volume", "Pitch", "bLooping", "NumChannels", "Duration", "bApplyRadioFilterOverride"):
                a.set(obj, "USoundWave", name, value)
        waves.append((ref, obj))
        return len(waves) - 1

    def node(ref):
        """The number of a node, made with everything under it first."""
        if not ref or ref in ("None", "null"):
            return -1
        name = ref.split(" (")[0]
        if name in order:
            return order[name]
        kind, props = parts[name]
        props, cls = dict(props), "U" + kind
        kids = [node(c) for c in props.pop("ChildNodes", [])]
        # ARK tells the places of a tree apart by the addresses of its nodes: evenly spaced ones, unlike a game's, would give
        # two places the same name.
        a.alloc(16 * (1 + len(made) * len(made) * 7 % 61))
        obj = construct(a, cls)
        b.array(obj, cls, "ChildNodes", b"".join(struct.pack("<Q", made[c][0] if c >= 0 else 0) for c in kids), len(kids))
        short = kind.replace("SoundNode", "")
        own = []
        if short == "WavePlayer":
            n = wave(props.pop("SoundWave")) if props.get("SoundWave", "None") != "None" else -1
            props.pop("SoundWave", None)
            a.set(obj, cls, "SoundWave", waves[n][1] if n >= 0 else 0)
            a.set(obj, cls, "bLooping", props.pop("bLooping", a.get(obj, cls, "bLooping")))
            own = [n, a.get(obj, cls, "bLooping")]
        for field in ("Weights", "InputVolume"):
            if field in props:
                b.array(obj, cls, field, struct.pack(f"<{len(props[field])}f", *props[field]), len(props[field]))
                own = [len(props[field]), *map(float, props.pop(field))]
        for field, kind_in, names in (("CrossFadeInput", "FDistanceDatum", FADES), ("EngineSamples", "FVehicleEngineDatum", ENGINE)):
            if field in props:
                rows = props.pop(field)
                b.array(obj, cls, field, b"".join(struct.pack("<5f", *(r[n] for n in names)) for r in rows), len(rows))
                own = [len(rows), *(float(r[n]) for r in rows for n in names)]
        if short == "ParamCrossFade":
            name_of = props.pop("ParamName", None)
            if name_of:
                a.write(obj + a.layouts.field(cls, "ParamName")[0], name_bytes(a, name_of))
            own = [param(name_of) if name_of else -1, *own]
        if short == "Branch":
            a.write(obj + a.layouts.field(cls, "BoolParameterName")[0], name_bytes(a, props["BoolParameterName"]))
            own = [param(props.pop("BoolParameterName"))]
        if short == "ModulatorContinuous":
            for field in ("PitchModulationParams", "VolumeModulationParams"):
                at = obj + a.layouts.field(cls, field)[0]
                given = props.pop(field, {})
                b.struct(at, "FModulatorContinuousParams", given)
                own += [param(given["ParameterName"]) if "ParameterName" in given else -1, *(a.get(at, "FModulatorContinuousParams", n) for n in PARAM)]
        if short == "Attenuation":
            ref = props.pop("AttenuationSettings", None)
            if ref:
                a.set(obj, cls, "AttenuationSettings", asset(ref))
            b.struct(obj + a.layouts.field(cls, "AttenuationOverrides")[0], "FAttenuationSettings", props.pop("AttenuationOverrides", {}))
            a.set(obj, cls, "bOverrideAttenuation", props.pop("bOverrideAttenuation", False))
            used = (obj, cls, "AttenuationOverrides") if a.get(obj, cls, "bOverrideAttenuation") else (a.get(obj, cls, "AttenuationSettings"), "USoundAttenuation", "Attenuation")
            own = [1, *attenuation(a, used[0] + a.layouts.field(*used[1:])[0])] if used[0] else [0]
        curves = []
        if short == "Enveloper":
            for field in ("VolumeCurve", "PitchCurve"):
                keys = props.pop(field, {}).get("EditorCurveData", {}).get("Keys", [])
                size, block = a.layouts.size("FRichCurveKey"), a.alloc(max(16, a.layouts.size("FRichCurveKey") * len(keys)))
                for n, key in enumerate(keys):
                    for part in KEY:
                        a.set(block + size * n, "FRichCurveKey", part, key[part])
                at = obj + a.layouts.field(cls, field)[0] + a.layouts.field("FRuntimeFloatCurve", "EditorCurveData")[0]
                a.write(at + a.layouts.field("FRichCurve", "Keys")[0], struct.pack("<Qii", block, len(keys), len(keys)))
                curves += [len(keys), *(v if n in KEY[:3] else float(v) for key in keys for n, v in ((n, key[n]) for n in KEY))]
        for field in list(props):
            if field != "PreselectAtLevelLoad":
                a.set(obj, cls, field, props.pop(field))
        numbers = {"Modulator": ["VolumeMin", "VolumeMax", "PitchMin", "PitchMax"], "Random": ["bRandomizeWithoutReplacement"], "Delay": ["DelayMin", "DelayMax"],
                   "Enveloper": ["LoopStart", "LoopEnd", "DurationAfterLoop", "LoopCount", "bLoopIndefinitely", "bLoop", "VolumeMin", "VolumeMax", "PitchMin", "PitchMax"],
                   "Doppler": ["DopplerIntensity"], "VehicleEngine": ["CurrentRPM", "CurrentMaxRPM"],
                   "Oscillator": ["bModulateVolume", "bModulatePitch", "AmplitudeMin", "AmplitudeMax", "FrequencyMin", "FrequencyMax", "OffsetMin", "OffsetMax", "CenterMin", "CenterMax"]}
        own = [a.get(obj, cls, n) for n in numbers.get(short, [])] + own + curves
        order[name] = len(made)
        made.append((obj, [KINDS.index(short), len(kids), *kids, *own]))
        return order[name]

    cue_props = dict(cue_props)
    alone = isinstance(parts, str)
    if alone:
        # On our side a cue of one node, which repeats when the wave says so.
        cue, root = waves[wave(f"SoundWave'{cue_name}.{parts}'")][1], 0
        made.append((cue, [KINDS.index("WavePlayer"), 0, 0, a.get(cue, "USoundWave", "bLooping")]))
        multipliers = [1.0, 1.0]
    else:
        root = node(cue_props.get("FirstNode"))
        cue = construct(a, "USoundCue")
        a.set(cue, "USoundCue", "FirstNode", made[root][0] if root >= 0 else 0)
        for name in ("VolumeMultiplier", "PitchMultiplier"):
            if name in cue_props:
                a.set(cue, "USoundCue", name, cue_props[name])
        b.struct(cue + a.layouts.field("USoundCue", "AttenuationOverrides")[0], "FAttenuationSettings", cue_props.get("AttenuationOverrides", {}))
        a.set(cue, "USoundCue", "bOverrideAttenuation", cue_props.get("bOverrideAttenuation", False))
        multipliers = [a.get(cue, "USoundCue", "VolumeMultiplier"), a.get(cue, "USoundCue", "PitchMultiplier")]
    if cue_props.get("AttenuationSettings"):
        a.set(cue, "USoundBase", "AttenuationSettings", asset(cue_props["AttenuationSettings"]))
    of_class = [0]
    if cue_props.get("SoundClassObject"):
        cls = construct(a, "USoundClass")
        at = cls + a.layouts.field("USoundClass", "Properties")[0]
        b.struct(at, "FSoundClassProperties", files.named(cue_props["SoundClassObject"]).get("Properties", {}))
        a.set(cue, "USoundBase", "SoundClassObject", cls)
        of_class = [1, *(a.get(at, "FSoundClassProperties", n) for n in CLASS)]
    settings = a.call("USoundBase::GetAttenuationSettingsToApply" if alone else "USoundCue::GetAttenuationSettingsToApply", cue)
    near = [0]
    reach = 3000.0
    if settings:
        near = [1, *attenuation(a, settings)]
        reach = near[8] + near[12]
    # From beside the listener to just past where it can be heard, on any side; a sound that fades in or out every third time.
    far = (0.2, 0.55, 0.0, 0.4, 0.9, 0.1, 0.7, 0.3, 0.5, 1.02, 0.15)[k % 11] * reach
    way = 0.7 * k
    listener = [1000.0 + 7.0 * k, -2000.0, 300.0]
    place = [listener[0] + far * math.cos(way), listener[1] + far * math.sin(way), listener[2] + 0.1 * far]
    own = [1.0, 1.0, 0.0, -1.0, 0] if k % 3 == 0 else [0.8, 1.1, 1.0, 0.5, 0] if k % 3 == 1 else [1.0, 0.9, 0.0, 2.0, 1]
    given = [(1.0 if k % 2 else 0.0), 0.35 * (k % 4), k % 2] if params else [0.0, 0.0, 0]
    seeds = [17 + 31 * k, 5 + 13 * k]
    of_waves = [v for _, w in waves for v in (a.get(w, "USoundWave", "Volume"), a.get(w, "USoundWave", "Pitch"), a.get(w, "USoundWave", "bLooping"), a.get(w, "USoundWave", "bApplyRadioFilterOverride"))]
    numbers = [*own[:3], *multipliers, *own[3:], *seeds, *listener, *place, *given,
               *near, *of_class, len(waves), *of_waves, len(made), root, *(v for _, line in made for v in line)]
    return cue, waves, params, given, seeds, listener, place, own, settings, numbers


@family("cues")
def cues(a, s):
    """Every different sound of the game, a cue or a wave by itself, played for some seconds, its waves ending in between, and
    played again."""
    name = "FActiveSound::UpdateWaveInstances"
    s.function(name, "volume pitch fade.to cue.volume cue.pitch cue...", "over waves heard...")
    files = Cooked()
    stopped = []
    a.answer("FActiveSound::Stop", lambda a: stopped.append(1))

    def new_wave(a):
        # It sets its flags one by one in a word it has not set before.
        a.write(a.arg(0) + 0x50, b"\0\0\0\0")
        return GoOn(constructor)
    a.answer("FWaveInstance::FWaveInstance", new_wave)
    constructor = a.original("FWaveInstance::FWaveInstance")
    a.set_global("FWaveInstance::TypeHashCounter", b"\0\0\0\0")

    # What the device holds for a class before a mix changes it: the class's own numbers.
    at_class = a.layouts.field("USoundClass", "Properties")[0]
    a.answer("FAudioDevice::GetSoundClassCurrentProperties", lambda a: a.arg(1) + at_class if a.arg(1) else 0)
    slot = hook_slot(a)

    def ask(q):
        cue_name, props, parts, k = q
        cue, waves, params, given, seeds, listener, place, own, settings, numbers = play(a, files, cue_name, props, parts, k)
        a.write(DICE, struct.pack("<I", seeds[0]))
        a.rolls = c_rolls(seeds[1], 400)
        b = Builder(a, files)
        device = a.alloc(a.layouts.size("FXAudio2Device"), "FXAudio2Device")
        a.set(device, "FAudioDevice", "TransientMasterVolume", 1.0)
        ears = a.alloc(a.layouts.size("FListener"), "FListener")
        # Facing along X, standing still.
        a.write(ears, struct.pack("<12f", 0, 0, 0, 1, *listener, 0, 1, 1, 1, 0))
        a.write(device + a.layouts.field("FAudioDevice", "Listeners")[0], struct.pack("<Qii", ears, 1, 1))

        def start():
            sound = a.alloc(a.layouts.size("FActiveSound"), "FActiveSound")
            a.call("??0FActiveSound@@QEAA@XZ", sound)
            for field, value in (("Sound", cue), ("VolumeMultiplier", own[0]), ("PitchMultiplier", own[1]), ("bFadingOut", own[4]), ("bAllowSpatialization", 1),
                                 ("bLocationDefined", 1), ("bHasAttenuationSettings", int(bool(settings)))):
                a.set(sound, "FActiveSound", field, value)
            if own[3] >= 0.0:
                a.set(sound, "FActiveSound", "TargetAdjustVolumeMultiplier", own[2])
                a.set(sound, "FActiveSound", "TargetAdjustVolumeStopTime", own[3])
            a.write(sound + a.layouts.field("FActiveSound", "Transform")[0], struct.pack("<12f", 0, 0, 0, 1, *place, 0, 1, 1, 1, 0))
            if settings:
                a.write(sound + a.layouts.field("FActiveSound", "AttenuationSettings")[0], a.read(settings, a.layouts.size("FAttenuationSettings")))
            if given[0]:
                size = a.layouts.size("FAudioComponentParam")
                rows = a.alloc(size * len(params))
                for n, param in enumerate(params):
                    a.write(rows + size * n, name_bytes(a, param))
                    a.set(rows + size * n, "FAudioComponentParam", "FloatParam", given[1])
                    a.set(rows + size * n, "FAudioComponentParam", "BoolParam", given[2])
                a.write(sound + a.layouts.field("FActiveSound", "InstanceParameters")[0], struct.pack("<Qii", rows, len(params), len(params)))
            return sound

        sound, heard, over = start(), [], False
        for seconds, then in STEPS:
            if not over:
                out = a.alloc(16)
                stopped.clear()
                a.call("FActiveSound::UpdateWaveInstances", sound, device, out, seconds)
                at, count = struct.unpack("<Qi", a.read(out, 12))
                over = bool(stopped)
                heard += [int(over), count]
                playing = [a.u64(at + 8 * n) for n in range(count)]
                for w in playing:
                    heard += [[obj for _, obj in waves].index(a.get(w, "FWaveInstance", "WaveData")), *told(a, w)]
                    a.set(w, "FWaveInstance", "bIsStarted", 1)
                if then == 1 and not over:
                    for w in playing:
                        if a.get(w, "FWaveInstance", "LoopingMode") == 0 and not a.get(w, "FWaveInstance", "bAlreadyNotifiedHook"):
                            finish(a, w, slot)
            if then == 2:
                sound, over = start(), False
        s.add(name, cue_name, numbers, heard)

    alike, every = {}, []
    for cue_name, props, parts in sorted(files.cues, key=lambda c: c[0]):
        same = alike.setdefault(graph(files, props, parts), [])
        if not same:
            every.append((cue_name, props, parts, len(every)))
        same.append(cue_name)
    # Waves that say the same of all that a playing one is told are played the same.
    for path, props, own in sorted(files.waves, key=lambda w: w[0]):
        same = alike.setdefault(json.dumps([props.get(p) for p in WAVE], sort_keys=True), [])
        if not same:
            every.append((path, props, own, len(every)))
        same.append(path)
    s.each(every, ask)
    for same in alike.values():
        s.proves(name, same[0], same)


def c_rolls(seed, count):
    """What `rand()` of the C library gives after `srand(seed)`."""
    out = []
    for _ in range(count):
        seed = (seed * 214013 + 2531011) & 0xFFFFFFFF
        out.append(seed >> 16 & 0x7FFF)
    return out


def graph(files, props, parts):
    """A cue's nodes, numbered as they are reached, and its waves by their order: cues with the same are played the same."""
    met, waves = {}, {}

    def walk(ref):
        if not ref or ref in ("None", "null"):
            return -1
        name = ref.split(" (")[0]
        if name in met:
            return met[name]
        met[name] = len(met)
        kind, own = parts[name]
        own = dict(own)
        if own.get("SoundWave", "None") != "None":
            w = files.named(own["SoundWave"])
            own["SoundWave"] = [waves.setdefault(own["SoundWave"], len(waves)), *(w.get(f) for f in ("Volume", "Pitch", "bLooping"))]
        return [met[name], kind, own, [walk(c) for c in own.pop("ChildNodes", [])]]
    return json.dumps(walk(props.get("FirstNode")), sort_keys=True)


def hook_slot(a):
    """Which of a node's functions is told that a wave has ended."""
    repeats = a.u64(construct(a, "USoundNodeLooping"))
    return next(k for k in range(200) if a.names.get(a.u64(repeats + 8 * k) - BASE, "") == "USoundNodeLooping::NotifyWaveInstanceFinished")


def finish(a, w, slot):
    """A wave has ended, as `FXAudio2SoundSource::IsFinished` tells it: the nodes that asked to know are told, the last to ask
    first, until one says that it goes on."""
    a.set(w, "FWaveInstance", "bIsFinished", 1)
    a.set(w, "FWaveInstance", "bAlreadyNotifiedHook", 1)
    at, count = struct.unpack("<Qi", a.read(w + a.layouts.field("FWaveInstance", "NotifyBufferFinishedHooks")[0], 12))
    for n in range(count - 1, -1, -1):
        node = a.u64(at + 16 * n)
        if a.call(a.u64(a.u64(node) + 8 * slot), node, w, returns="bool"):
            return


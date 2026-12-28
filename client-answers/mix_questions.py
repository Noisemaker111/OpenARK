"""What ARK's client is asked about its sound classes: how loud each of them is while mixes come and go, asked for by the
game or by the sounds that are heard, and what the equaliser does meanwhile. Its own classes and mixes, and made-up ones
that use what the game's leave alone (delays, mixes that end by themselves, the equaliser)."""
import random
import re
import struct

from ark_image import HEAP
from ask import family
from engine_calls import construct
from sound_questions import FILES, read

EQ = ["HFFrequency", "HFGain", "MFCutoffFrequency", "MFBandwidth", "MFGain", "LFFrequency", "LFGain"]
ADJUST = ["VolumeAdjuster", "PitchAdjuster", "VoiceCenterChannelVolumeAdjuster"]
MIX = ["InitialDelay", "FadeInTime", "Duration", "FadeOutTime"]


def games_own():
    """The game's classes (own numbers, parent, children, mixes they ask for) and its mixes, by the names in its files."""
    classes, mixes = {}, {}
    name_in = lambda ref, path: (re.search(r"'(.*)'", ref)[1] if "'" in ref else f"{path}.{ref.split(' (')[0]}").lower()
    for d in read(FILES / "all.jsonl"):
        path = "/Game/" + d["path"].split("Content/")[-1][:-7]
        for e in d["exports"]:
            props = {p["name"]: p["value"] for p in e["props"]}
            if e["class"] == "SoundClass":
                own = props.get("Properties", {})
                classes[f"{path}.{e['name']}".lower()] = {
                    "own": {k: own[k] for k in ("Volume", "Pitch", "VoiceCenterChannelVolume", "bIsUISound", "bIsMusic") if k in own},
                    "above": name_in(props["ParentClass"], path) if "ParentClass" in props else "",
                    "kids": [name_in(c, path) for c in props.get("ChildClasses", [])],
                    "asks": [(name_in(m["SoundMix"], path), m["MinVolumeThreshold"], m["MaxVolumeThreshold"]) for m in props.get("PassiveSoundMixModifiers", [])]}
            if e["class"] == "SoundMix":
                mixes[f"{path}.{e['name']}".lower()] = {
                    "does": [(name_in(x["SoundClassObject"], path), *(x[k] for k in ADJUST[:2]), x["VoiceCenterChannelVolumeAdjuster"], x["bApplyToChildren"]) for x in props.get("SoundClassEffects", [])],
                    "eq": None, "first": 1.0, **{k: props[k] for k in MIX if k in props}}
    return classes, mixes


def made_up(r):
    """Classes under each other and mixes with everything a mix can have."""
    half = lambda a, b: round(r.uniform(a, b) * 16) / 16
    names = [f"class{k}" for k in range(8)]
    above = {n: "" if k in (0, 5) else r.choice(names[:k] if k < 5 else names[5:k]) for k, n in enumerate(names)}
    mixes = {f"mix{k}": {"does": [(r.choice(names), half(0, 2), half(0.5, 1.5), half(0, 2), r.random() < 0.5) for _ in range(r.randint(0, 3))],
                         "eq": [r.uniform(5, 25000), r.uniform(0, 9), r.uniform(5, 25000), r.uniform(0, 3), r.uniform(0, 9), r.uniform(5, 25000), r.uniform(0, 9)] if r.random() < 0.6 else None,
                         "first": float(r.randint(0, 3)), "InitialDelay": r.choice([0.0, 0.0, 0.5]) if k > 2 else 0.0, "FadeInTime": r.choice([0.0, 0.25, 1.0]),
                         "Duration": r.choice([-1.0, -1.0, 0.0, 1.5]), "FadeOutTime": r.choice([0.0, 0.5, 1.0] if k > 2 else [0.25, 0.5, 1.0])} for k in range(5)}
    # Sounds ask for the first three. Those fade, as the game's do: ARK fails its own check when one is gone at once.
    classes = {n: {"own": {"Volume": half(0.25, 1.5), "Pitch": half(0.5, 1.5), "VoiceCenterChannelVolume": half(0, 1), "bIsUISound": r.random() < 0.2, "bIsMusic": r.random() < 0.2}, "above": above[n],
                   "kids": [m for m in names if above[m] == n], "asks": [(r.choice(list(mixes)[:3]), half(0, 0.5), half(0.5, 2)) for _ in range(r.randint(0, 2))]} for n in names}
    return classes, mixes


def zeroed(a):
    """Memory ARK asks for starts as zeros, until what this gives is called: a class's flags are set one by one in a word that
    nothing set before, and every one of them is."""
    before = {}
    for name, size in (("FMemory::Malloc", 0), ("FMemory::Realloc", 1), ("GMalloc->Malloc", 1), ("GMalloc->Realloc", 2)):
        def give(a, old=a.handlers[name], size=size):
            many = a.arg(size)
            at = old(a)
            for k in range(many):
                if at and not a.filled[at - HEAP + k]:
                    a.write(at + k, b"\0")
            return at
        before[name], a.handlers[name] = a.handlers[name], give
    return lambda: a.handlers.update(before)


def no_hardware(a):
    """A table of functions for what a device leaves to its sound card: every one of them does nothing."""
    label = "the device's part of an update"
    a.handlers[label] = lambda a: 1
    table = a.alloc(0x200, keep=True)
    a.write(table, struct.pack("<Q", a._slot(label)) * 64)
    return table


def quiet_device(a, table):
    """ARK's sound device and its effects, with no sound card."""
    device = a.alloc(a.layouts.size("FXAudio2Device"), "FXAudio2Device")
    a.call("??0FAudioDevice@@QEAA@XZ", device)
    a.write(device, struct.pack("<Q", table))
    effects = a.alloc(a.layouts.size("FXAudio2EffectsManager"), "FXAudio2EffectsManager")
    a.call("FAudioEffectsManager::FAudioEffectsManager", effects, device)
    a.write(effects, struct.pack("<Q", table))
    a.set(device, "FAudioDevice", "Effects", effects)
    a.set(device, "FAudioDevice", "bGameWasTicking", 1)
    return device, effects


@family("mixes")
def mixes(a, s):
    """Forty stretches of time with every kind of event in them."""
    name = "FAudioDevice::UpdateSoundClassProperties"
    s.function(name, "classes...", "heard...")
    table = no_hardware(a)
    single = lambda v: struct.unpack("<f", struct.pack("<f", v))[0]

    def now(t):
        a.set_global("FApp::CurrentTime", struct.pack("<d", t))

    def ask(q):
        subject, (classes, mixes), r = q
        order, plays = list(classes), list(mixes)
        now(10.0)
        made = {n: construct(a, "USoundClass") for n in order}
        kept = {n: construct(a, "USoundMix") for n in plays}
        numbers = [len(order)]

        def listed(obj, kind, field, data, count):
            items = a.alloc(max(16, len(data)))
            a.write(items, data)
            a.write(obj + a.layouts.field(kind, field)[0], struct.pack("<Qii", items, count, count))
        for n in order:
            c, obj = classes[n], made[n]
            at = obj + a.layouts.field("USoundClass", "Properties")[0]
            for k, v in c["own"].items():
                a.set(at, "FSoundClassProperties", k, v)
            a.set(obj, "USoundClass", "ParentClass", made[c["above"]] if c["above"] else 0)
            listed(obj, "USoundClass", "ChildClasses", b"".join(struct.pack("<Q", made[k]) for k in c["kids"]), len(c["kids"]))
            listed(obj, "USoundClass", "PassiveSoundMixModifiers", b"".join(struct.pack("<Qff", kept[m], lo, hi) for m, lo, hi in c["asks"]), len(c["asks"]))
            numbers += [*(a.get(at, "FSoundClassProperties", k) for k in ("Volume", "Pitch", "VoiceCenterChannelVolume", "bIsUISound", "bIsMusic")), order.index(c["above"]) if c["above"] else -1,
                        len(c["asks"]), *(v for m, lo, hi in c["asks"] for v in (plays.index(m), single(lo), single(hi)))]
        numbers.append(len(plays))
        for n in plays:
            m, obj = mixes[n], kept[n]
            for k in MIX:
                if k in m:
                    a.set(obj, "USoundMix", k, m[k])
            a.set(obj, "USoundMix", "bApplyEQ", int(m["eq"] is not None))
            a.set(obj, "USoundMix", "EQPriority", m["first"])
            at = obj + a.layouts.field("USoundMix", "EQSettings")[0]
            for k, v in zip(EQ, m["eq"] or []):
                a.set(at, "FAudioEQEffect", k, v)
            listed(obj, "USoundMix", "SoundClassEffects", b"".join(struct.pack("<QQffIf", 0, made[c], volume, pitch, int(kids), centre) for c, volume, pitch, centre, kids in m["does"]), len(m["does"]))
            numbers += [*(a.get(obj, "USoundMix", k) for k in MIX), a.get(obj, "USoundMix", "EQPriority"), int(m["eq"] is not None), *(a.get(at, "FAudioEQEffect", k) for k in EQ),
                        len(m["does"]), *(v for c, volume, pitch, centre, kids in m["does"] for v in (order.index(c), single(volume), single(pitch), single(centre), int(kids)))]

        device, effects = quiet_device(a, table)
        for n in order:
            a.call("FAudioDevice::GetSoundClassCurrentProperties", device, made[n])

        t, out, steps = 10.0, [], []
        for k in range(24):
            t += r.choice([1 / 64, 1 / 64, 0.125, 0.25, 0.5, 1.0])
            now(t)
            event, which = r.choice([0, 0, 0, 1, 1, 2, 3, 4]), r.randrange(len(plays))
            mix = kept[plays[which]]
            if event == 1:
                a.call("FAudioDevice::PushSoundMixModifier", device, mix, 0)
            elif event == 2:
                a.call("FAudioDevice::PopSoundMixModifier", device, mix, 0)
            elif event == 3:
                a.call("FAudioDevice::SetBaseSoundMix", device, mix)
            elif event == 4 and k % 3 == 0:
                a.call("FAudioDevice::ClearSoundMixModifiers", device)
            else:
                event = 0
            heard = [(r.randrange(len(order)), r.randint(0, 20) / 16) for _ in range(r.choice([0, 0, 1, 2]))]
            steps += [t - 10.0, event, which, len(heard), *(v for h in heard for v in h)]
            a.call("FAudioDevice::Update", device, 1)
            for n in order:
                p = a.call("FAudioDevice::GetSoundClassCurrentProperties", device, made[n])
                out += [*(a.get(p, "FSoundClassProperties", f) for f in ("Volume", "Pitch", "VoiceCenterChannelVolume")), a.get(p, "FSoundClassProperties", "bIsUISound") + 2 * a.get(p, "FSoundClassProperties", "bIsMusic")]
            at = effects + a.layouts.field("FAudioEffectsManager", "CurrentEQEffect")[0]
            out += [a.get(at, "FAudioEQEffect", f) for f in EQ]
            waves = []
            for c, volume in heard:
                w = a.alloc(a.layouts.size("FWaveInstance"), "FWaveInstance")
                a.set(w, "FWaveInstance", "SoundClass", made[order[c]])
                a.set(w, "FWaveInstance", "Volume", volume)
                a.set(w, "FWaveInstance", "VolumeMultiplier", 1.0)
                waves.append(w)
            row = a.alloc(16)
            listed_at = a.alloc(max(16, 8 * len(waves)))
            a.write(listed_at, struct.pack(f"<{len(waves)}Q", *waves))
            a.write(row, struct.pack("<Qii", listed_at, len(waves), len(waves)))
            a.call("FAudioDevice::UpdatePassiveSoundMixModifiers", device, row, 0)
        s.add(name, subject, [*numbers, *steps], out)
    r, as_before = random.Random(11), zeroed(a)
    s.each([(f"the game's own {k}", games_own(), r) for k in range(8)] + [(f"made up {k}", made_up(r), r) for k in range(40)], ask)
    as_before()

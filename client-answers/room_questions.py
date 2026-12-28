"""What ARK's client is asked about the places sounds are heard in: a map has rooms with an echo and a loudness of their own.
Who listens walks through them, and scripts switch echoes on and off. After each frame both sides say in which room that is,
how much of a sound is left there, for one that has a place and one that has none, and what the sound card is told of the
echo. Whether a place is inside a room is given: that is the map's geometry."""
import random
import struct

from ark_image import BASE
from ask import family, floats
from engine_calls import construct, name_bytes, register, weak
from mix_questions import no_hardware, quiet_device, zeroed

CALLS = ["FAudioDevice::SetListener", "UWorld::GetAudioSettings", "FAudioEffectsManager::SetReverbSettings", "FAudioDevice::ActivateReverbEffect", "FAudioDevice::DeactivateReverbEffect"]
EFFECT = ["Density", "Diffusion", "Gain", "GainHF", "DecayTime", "DecayHFRatio", "ReflectionsGain", "ReflectionsDelay", "LateGain", "LateDelay", "RoomRolloffFactor"]
INSIDE = ["InteriorVolume", "InteriorTime", "InteriorLPF", "InteriorLPFTime"]


@family("rooms")
def rooms(a, s):
    for name in CALLS:
        s.function(name, "session...", "heard...")
    table, as_before = no_hardware(a), zeroed(a)
    world = a.alloc(a.layouts.size("UWorld"), "UWorld", keep=True)
    a.write(world, struct.pack("<Q", BASE + a.rva("??_7UWorld@@6BUObject@@@")))
    a.set(BASE + a.rva("GUObjectArray") + a.layouts.field("FUObjectArray", "ObjObjects")[0], "FChunkedFixedUObjectArray", "NumChunks", 1)
    now = {}
    a.answer("UWorld::GetWorldSettings", lambda a: now["outside"])
    inside = a.names[a.u64(a.u64(construct(a, "AReverbVolume")) + 0xA58) - BASE]
    a.answer(inside, lambda a: int(a.arg(0) in now["in"]))

    # The names of echoes are only put together for the log.
    entry = a.alloc(a.layouts.size("FNameEntry"), "FNameEntry", keep=True)
    listed = a.alloc(16, keep=True)
    a.write(listed, struct.pack("<Q", entry))
    for what, does in (("FName::GetNames", lambda a: listed), ("TStaticIndirectArrayThreadSafeRead<FNameEntry,4194304,16384>::operator[]", lambda a: listed), ("FNameEntry::AppendNameToString", lambda a: 0)):
        a.answer(what, does)

    # The sound card: the voice that echoes is told everything in one block.
    def told(a):
        now["told"] = a.read(a.arg(2), 0x34)
        return 0
    a.handlers["the echo's SetEffectParameters"], a.handlers["the sound card's ValidateAPICall"] = told, lambda a: 1
    voice, card = a.alloc(0x100, keep=True), a.alloc(0x100, keep=True)
    a.write(voice, struct.pack("<Q", voice + 8))
    a.write(voice + 8 + 0x30, struct.pack("<Q", a._slot("the echo's SetEffectParameters")))
    a.write(card, struct.pack("<Q", card + 8))
    a.write(card + 8 + 0x58, struct.pack("<Q", a._slot("the sound card's ValidateAPICall")))
    single = lambda v: struct.unpack("<f", struct.pack("<f", v))[0]

    def ask(q):
        name, subject, r = q
        some = lambda lo, hi: single(r.uniform(lo, hi))
        register(a, world)
        device, effects = quiet_device(a, table)
        real = a.alloc(8 * 16)
        a.write(real, struct.pack("<16Q", *[a.u64(table)] * 16))
        a.write(real + 8, struct.pack("<Q", BASE + a.rva("FXAudio2EffectsManager::SetReverbEffectParameters")))
        a.write(effects, struct.pack("<Q", real))
        a.set(effects, "FXAudio2EffectsManager", "ReverbEffectVoice", voice)
        a.set(effects, "FXAudio2EffectsManager", "XAudio2Device", card)
        numbers, made = [], []
        # Echoes: soft and hard ones, with a decay on both sides of one, which the sound card is told in two ways.
        for _ in range(4):
            e = construct(a, "UReverbEffect")
            values = [some(0, 1), some(0, 1), some(0, 1), some(0, 1), some(0.1, 8), some(0.1, 3), some(0, 3.16), some(0, 0.3), some(0, 10), some(0, 0.1), some(0, 10)]
            for k, v in zip(EFFECT, values):
                a.set(e, "UReverbEffect", k, v)
            made.append(e)
            numbers += values

        def settings(obj, kind, echo_field, room_field):
            """Fills in what a room or the map says, and gives its numbers."""
            at, room = (obj + a.layouts.field(kind, f)[0] for f in (echo_field, room_field))
            which, volume, fade, apply = r.choice([-1, 0, 1, 2, 3]), some(0, 1), r.choice([0.0, 0.5, 2.0]), int(r.random() < 0.85)
            for k, v in (("bApplyReverb", apply), ("ReverbEffect", made[which] if which >= 0 else 0), ("Volume", volume), ("FadeTime", fade)):
                a.set(at, "FReverbSettings", k, v)
            of_map, values = int(kind == "AWorldSettings"), [some(0, 1), r.choice([0.0, 0.5, 1.5]), some(0, 1), r.choice([0.0, 0.5, 1.5])]
            a.set(room, "FInteriorSettings", "bIsWorldSettings", of_map)
            for k, v in zip(INSIDE, values):
                a.set(room, "FInteriorSettings", k, v)
            return [which, volume, fade, apply, of_map, *values]
        outside = now["outside"] = a.alloc(a.layouts.size("AWorldSettings"), "AWorldSettings")
        numbers += settings(outside, "AWorldSettings", "DefaultReverbSettings", "DefaultAmbientZoneSettings")
        volumes = [construct(a, "AReverbVolume") for _ in range(4)]
        # The map keeps them in a chain, the most important first.
        ranks = sorted((float(r.randrange(6)) for _ in volumes), reverse=True)
        for n, (v, rank) in enumerate(zip(volumes, ranks)):
            enabled = int(r.random() < 0.85)
            a.set(v, "AReverbVolume", "Priority", rank)
            a.set(v, "AReverbVolume", "bEnabled", enabled)
            a.set(v, "AReverbVolume", "NextLowerPriorityVolume", volumes[n + 1] if n < 3 else 0)
            numbers += [rank, enabled, *settings(v, "AReverbVolume", "Settings", "AmbientZoneSettings")]
        a.write(world + a.layouts.field("UWorld", "HighestPriorityReverbVolume")[0], weak(a, volumes[0]))
        ears = a.alloc(a.layouts.size("FListener"), "FListener")
        a.write(ears, struct.pack("<12f", 0, 0, 0, 1, 0, 0, 0, 0, 1, 1, 1, 0))
        a.write(ears + a.layouts.field("FListener", "InteriorSettings")[0], struct.pack("<I8f", 0, *[1.0, 0.5] * 4))
        a.write(device + a.layouts.field("FAudioDevice", "Listeners")[0], struct.pack("<Qii", ears, 1, 1))
        start = struct.pack("<12f", 0, 0, 0, 1, 0, 0, 0, 0, 1, 1, 1, 0)

        def sound(placed):
            x = a.alloc(a.layouts.size("FActiveSound"), "FActiveSound")
            a.call("??0FActiveSound@@QEAA@XZ", x)
            a.set(x, "FActiveSound", "bAllowSpatialization", 1)
            a.set(x, "FActiveSound", "bHasAttenuationSettings", placed)
            return x
        sounds, late = [sound(1), sound(0)], 6
        t, here, on, out = 10.0, [], [], []
        for step in range(28):
            t += r.choice([1 / 64, 0.125, 0.25, 0.5])
            a.set_global("FApp::CurrentTime", struct.pack("<d", t))
            if r.random() < (0.5 if name in CALLS[:2] else 0.25):
                here = [n for n in range(4) if r.random() < 0.35]
            now["in"] = {volumes[n] for n in here}
            event, given = 0, []
            if r.random() < (0.4 if name in CALLS[3:] else 0.15):
                slot = r.randrange(3)
                if r.random() < 0.6:
                    event, given = 1, [slot, r.randrange(4), float(r.randrange(8)), some(0, 1), r.choice([0.0, 0.5, 2.0])]
                    a.call("FAudioDevice::ActivateReverbEffect", device, made[given[1]], struct.unpack("<q", name_bytes(a, f"echo {slot}"))[0], *given[2:])
                else:
                    event, given = 2, [slot]
                    a.call("FAudioDevice::DeactivateReverbEffect", device, struct.unpack("<q", name_bytes(a, f"echo {slot}"))[0])
            echo, room = a.alloc(a.layouts.size("FReverbSettings"), "FReverbSettings"), a.alloc(a.layouts.size("FInteriorSettings"), "FInteriorSettings")
            found = a.call("UWorld::GetAudioSettings", world, floats(a, 0.0, 0.0, 0.0), echo, room)
            x = a.alloc(48)
            a.write(x, start)
            a.call("FAudioDevice::SetListener", device, 0, x, 0.0, found, room)
            # A script's echo that is the most important one is a line of the device's own; which wins is the game's to say.
            top = a.get(device, "FAudioDevice", "HighestPriorityReverb")
            by_script = int(bool(top) and r.random() < 0.5)
            use = top if by_script else echo
            if a.get(use, "FReverbSettings", "bApplyReverb"):
                a.call("FAudioEffectsManager::SetReverbSettings", effects, use)
            now["told"] = b""
            a.call("FAudioDevice::Update", device, 1)
            if step == late:
                sounds.append(sound(1))
            out += [volumes.index(found) if found else -1, a.get(top, "FActivatedReverb", "Priority") if top else -1.0]
            for x in sounds:
                say = a.alloc(a.layouts.size("FSoundParseParameters"), "FSoundParseParameters")
                a.set(say, "FSoundParseParameters", "VolumeMultiplier", 0.75)
                a.set(say, "FSoundParseParameters", "HighFrequencyGain", 0.5)
                a.call("FActiveSound::HandleInteriorVolumes", x, ears, say)
                out += [a.get(say, "FSoundParseParameters", "VolumeMultiplier"), a.get(say, "FSoundParseParameters", "HighFrequencyGain")]
            block = now["told"]
            # XAUDIO2FX_REVERB_PARAMETERS: 100 % echo, two delays, eleven small numbers, then the floats.
            out += [*struct.unpack_from("<fI", block, 0), *struct.unpack_from("<12B", block, 8), *struct.unpack_from("<8f", block, 20)]
            numbers += [single(t - 10.0), sum(1 << n for n in here), event, *given, by_script]
        s.add(name, subject, numbers, out)

    r = random.Random(77)
    s.each([(name, f"{name.split('::')[1]} {k}", r) for name in CALLS for k in range(6)], ask)
    as_before()

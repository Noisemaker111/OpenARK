"""What ARK's client is asked about its speakers: how loud each of them plays a wave that is heard, wherever it comes from,
as `FXAudio2SoundSource::Update` tells the sound card. Where a sound lies between two speakers is worked out by a library of
Microsoft's that the game calls (`X3DAudio1_7.dll`, which `tools/client-answers.sh ask` fetches); it runs beside the game."""
import math
import random
import struct
from pathlib import Path

from ark_image import BASE
from ask import family, read_floats
from engine_calls import _float, class_of, construct
from sky_libraries import beside

LIBRARY = Path.home() / ".cache/openark/directx/files"
# Speakers as Windows names them, a bit each: a card's number of channels, then which they are.
CARDS = [(2, 0x3), (6, 0x3F), (6, 0x60F), (8, 0x63F), (8, 0xFF), (4, 0x33), (5, 0x3B), (4, 0x107), (3, 0xB), (1, 0x4), (7, 0x70F), (5, 0x607)]


@family("speakers")
def speakers(a, s):
    """Waves of every number of channels, from every side, near and far, through every kind of set of speakers."""
    name = "FXAudio2SoundSource::Update"
    s.function(name, "app.volume volume pitch high sound...", "pitch filter.frequency filter.resonance routes...")
    s.function("FXAudio2Device::GetOutputMatrix", "channels speakers", "matrix...")
    c = "msvcrt"
    for n in ("tanf", "cosf", "acosf", "sinf"):
        a.handlers[f"{c}!{n}"] = _float(n)
    a.handlers[f"{c}!atan2f"] = _float("atan2f", 2)
    beside(a, "X3DAudio1_7", LIBRARY)

    # What the sound card is told.
    told = {}
    slots = {0xD0: "ratio", 0x40: "filter", 0x80: "matrix"}

    def ratio(a):
        told["pitch"] = a.farg(1)
        return 0

    def tone(a):
        kind, frequency, q = struct.unpack("<Iff", a.read(a.arg(1), 12))
        assert kind == 0
        told["filter"] = [frequency, q]
        return 0

    def matrix(a):
        told.setdefault("routes", []).append((a.arg(1), a.arg(2) & 0xFFFFFFFF, a.arg(3) & 0xFFFFFFFF, read_floats(a, a.arg(4), (a.arg(2) & 0xFFFFFFFF) * (a.arg(3) & 0xFFFFFFFF))))
        return 0
    table = bytearray(0x100)
    for at, handler in ((0xD0, ratio), (0x40, tone), (0x80, matrix)):
        label = f"the voice's {slots[at]}"
        a.handlers[label] = handler
        struct.pack_into("<Q", table, at, a._slot(label))
    voice_table = a.alloc(0x100, keep=True)
    a.write(voice_table, bytes(table))
    label = "the device's check of a call"
    a.handlers[label] = lambda a: 1
    device_table = a.alloc(0x100, keep=True)
    a.write(device_table, struct.pack("<Q", a._slot(label)) * 32)
    # Engine/Config/BaseEngine.ini, [/Script/Engine.AudioSettings]: the game's own file changes it nowhere.
    settings = construct(a, "UAudioSettings")
    a.set(settings, "UAudioSettings", "LowPassFilterResonance", 0.9)
    a.set(class_of(a, "UAudioSettings"), "UClass", "ClassDefaultObject", settings)

    def ask(q):
        k, (count, mask), channels, r = q
        told.clear()
        a.set_global("FXAudioDeviceProperties::NumSpeakers", struct.pack("<i", count))
        a.write(BASE + a.rva("FXAudioDeviceProperties::DeviceDetails") + 0x404 + 0x14, struct.pack("<I", mask))
        a.write(BASE + a.rva("FXAudio2Device::SpatializationHelper"), bytes(0x180))
        a.call("FSpatializationHelper::Init", BASE + a.rva("FXAudio2Device::SpatializationHelper"))
        app = 1.0 if k % 9 else (0.0 if k % 2 else 0.35)
        a.set_global("GVolumeMultiplier", struct.pack("<f", app))

        turn = [r.gauss(0, 1) for _ in range(4)]
        if k % 3:
            turn[0] = turn[1] = 0.0
        size = math.sqrt(sum(v * v for v in turn))
        turn = [v / size for v in turn]
        # Near the middle of the world: far from it ARK's own rounding, not its rule, decides a sound right above.
        ear = [float(r.randint(-40, 40)) for _ in range(3)] if k % 17 != 6 else [0.0] * 3
        # Around the listener, right above them, or where they are.
        way = [r.gauss(0, 1), r.gauss(0, 1), r.gauss(0, 0.3)]
        far = r.choice([30.0, 150.0, 400.0, 900.0])
        place = [e + far * w for e, w in zip(ear, way)]
        if k % 17 == 5:
            place = list(ear)
        if k % 17 == 6:
            place = [ear[0], ear[1], ear[2] + 200.0]
        ears = a.alloc(a.layouts.size("FListener"), "FListener")
        a.write(ears, struct.pack("<12f", *turn, *ear, 0, 1, 1, 1, 0))
        turn, ear = read_floats(a, ears, 4), read_floats(a, ears + 16, 3)
        device = a.alloc(a.layouts.size("FXAudio2Device"), "FXAudio2Device")
        a.write(device, struct.pack("<Q", device_table))
        a.set(device, "FAudioDevice", "DebugState", 0)
        a.write(device + a.layouts.field("FAudioDevice", "Listeners")[0], struct.pack("<Qii", ears, 1, 1))
        a.call("FXAudio2Device::UpdateHardware", device)

        wave = a.alloc(a.layouts.size("USoundWave"), "USoundWave")
        a.set(wave, "USoundWave", "NumChannels", channels)
        ogg = int(channels == 6 and k % 2)
        a.write(wave + a.layouts.field("USoundWave", "bProcedural")[0], struct.pack("<I", ogg << 6))
        w = a.alloc(a.layouts.size("FWaveInstance"), "FWaveInstance")
        half = lambda *v: struct.unpack("<f", struct.pack("<f", r.choice(v)))[0]
        given = {"Volume": half(1.0, 0.6, 0.05, 2.5), "VolumeMultiplier": half(1.0, 0.75, 3.0), "Pitch": half(1.0, 0.2, 0.93, 1.4, 2.7), "HighFrequencyGain": half(1.0, 1.0, 0.99995, 0.8, 0.3, 0.05),
                 "StereoBleed": half(0.25, 0.0, 0.7), "LFEBleed": half(0.5, 0.0, 0.2), "VoiceCenterChannelVolume": half(0.0, 0.0, 0.4, 1.0), "RadioFilterVolume": half(0.0, 0.7), "OmniRadius": half(0.0, 0.0, 100.0, 500.0)}
        marks = {"bUseSpatialization": int(k % 4 != 1), "bApplyRadioFilter": int(k % 7 == 3), "bCenterChannelOnly": int(k % 11 == 4)}
        a.write(w + 0x50, bytes(4))
        for field, value in {**given, **marks, "WaveData": wave}.items():
            a.set(w, "FWaveInstance", field, value)
        a.write(w + a.layouts.field("FWaveInstance", "Location")[0], struct.pack("<3f", *place))
        place = read_floats(a, w + a.layouts.field("FWaveInstance", "Location")[0], 3)

        buffer = a.alloc(a.layouts.size("FXAudio2SoundBuffer"), "FXAudio2SoundBuffer")
        a.set(buffer, "FSoundBuffer", "NumChannels", channels)
        a.set(buffer, "FXAudio2SoundBuffer", "DecompressionState", 0)
        voice = a.alloc(16)
        a.write(voice, struct.pack("<Q", voice_table))
        source = a.alloc(a.layouts.size("FXAudio2SoundSource"), "FXAudio2SoundSource")
        echo = int(channels <= 2 and k % 2 == 0)
        a.write(source + 8, struct.pack("<Q", device))
        a.write(source + 0x20, struct.pack("<I", echo << 2))
        a.write(source + 0x10, struct.pack("<QQ", w, buffer))
        a.write(source + 0x38, struct.pack("<QQQQ", device, 0, buffer, voice))
        # Where it goes: dry, then the echo when it has one, then the radio.
        a.write(source + 0x68, b"".join(struct.pack("<IQ", 0, n + 1) for n in range(3)))
        a.call(name, source)
        routes = []
        for to, wide, high, levels in told["routes"]:
            routes += [to - 1, wide, high, *levels]
        numbers = [app, given["Volume"] * given["VolumeMultiplier"], given["Pitch"], given["HighFrequencyGain"], given["StereoBleed"], given["LFEBleed"], given["VoiceCenterChannelVolume"], given["RadioFilterVolume"],
                   given["OmniRadius"], *marks.values(), echo, ogg, channels, count, mask, *turn, *ear, *place]
        s.add(name, f"{channels} channels on {mask:#x} {k}", numbers, [told["pitch"], *told["filter"], *routes])

    rolls = random.Random(5)
    s.each([(k, CARDS[k % len(CARDS)], (1, 1, 2, 1, 2, 4, 6)[k // len(CARDS) % 7], rolls) for k in range(len(CARDS) * 70)], ask)

    def through(card):
        count, mask = card
        a.call("FXAudio2Device::GetOutputMatrix", mask, count)
        at = a.u64(BASE + a.rva("FXAudioDeviceProperties::OutputMixMatrix"))
        s.add("FXAudio2Device::GetOutputMatrix", f"{mask:#x}", [count, mask], read_floats(a, at, 6 * count))
    s.each(CARDS, through)

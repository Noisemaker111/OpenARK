"""What ARK's client is asked about its recordings: the samples of an Ogg Vorbis stream, as `FVorbisAudioInfo` gives them to
the sound card with the three libraries the game ships. The game's own recordings are not public, and the free server's files
come without them, so the streams are made here: every rate the game's have, one channel and two, coarse to fine, with
sweeps, noise, clicks and silence, so that long and short blocks follow each other in every order."""
import math
import random
import struct
import subprocess
import tempfile
from pathlib import Path

from ark_image import BASE, Double
from ask import family
from engine_calls import _double, _malloc, _realloc
from sky_libraries import beside

PLACE = Path.home() / ".cache/openark/vorbis/files/Engine/Binaries/ThirdParty"
C = "MSVCR120"


def libraries(a):
    """ARK's three, next to the game, and the game's calls of them."""
    for n in ("sin", "cos", "log", "floor", "ceil", "exp", "sqrt", "atan"):
        a.handlers[f"{C}!{n}"] = _double(n)
    a.handlers[f"{C}!ldexp"] = lambda a: Double(math.ldexp(a.darg(0), (a.arg(1) + 2**31) % 2**32 - 2**31))
    a.handlers[f"{C}!malloc"], a.handlers[f"{C}!realloc"], a.handlers[f"{C}!free"] = _malloc, _realloc, lambda a: 0
    a.handlers[f"{C}!calloc"] = lambda a: a.alloc(max(16, a.arg(0) * a.arg(1)))
    errno = a.alloc(16, keep=True)
    a.handlers[f"{C}!_errno"] = lambda a: errno
    a.handlers[f"{C}!qsort"] = _order
    calls = {}
    for name, folder in (("libogg_64", "Ogg"), ("libvorbis_64", "Vorbis"), ("libvorbisfile_64", "Vorbis")):
        calls.update(beside(a, name, PLACE / folder / "Win64/VS2013"))

    def load(a):
        """Windows' part of a call of a library that is loaded when it is first needed: which function, by its name."""
        what, slot = a.arg(0), a.arg(1)
        _, _, _, table, names = struct.unpack("<5I", a.read(what, 20))
        entry = a.u64(BASE + names + slot - (BASE + table))
        to = calls[a.text(BASE + entry + 2).decode()]
        a.write(slot, struct.pack("<Q", to))
        return to
    a.answer("__delayLoadHelper2", load)


def _order(a):
    """`qsort` as Vorbis uses it: addresses by the numbers that lie there, no two of which are the same."""
    at, count, size = a.arg(0), a.arg(1), a.arg(2)
    of = struct.unpack(f"<{count}Q", a.read(at, 8 * count))
    values = {x: a.u32(x) for x in of}
    if size != 8 or len(set(values.values())) != count:
        raise ValueError("a qsort of something else")
    a.write(at, struct.pack(f"<{count}Q", *sorted(of, key=values.get)))
    return 0


def tune(rate, channels, seconds, r, kind):
    """16-bit samples of something to hear."""
    out, loud = [], 0.0
    for i in range(int(rate * seconds)):
        t = i / rate
        for c in range(channels):
            if kind == "sweep":
                v = 0.6 * math.sin(6.2832 * (120 + 9000 * t) * t + c) + 0.1 * r.uniform(-1, 1)
            elif kind == "clicks":
                loud = 1.0 if r.random() < 0.0012 else loud * 0.97
                v = loud * r.uniform(-1, 1)
            elif kind == "loud":
                v = 1.6 * math.sin(6.2832 * 440 * t) * (1 if c else 0.7)
            elif kind == "bursts":
                v = (0.8 * r.uniform(-1, 1) if int(t * 40) % 3 == 0 else 0.0) * (1.0 if c == 0 else 0.2)
            out.append(max(-32768, min(32767, int(32767 * v))))
    return out


def stream(rate, channels, quality, seconds, r, kind):
    """That as an Ogg Vorbis stream."""
    raw = tune(rate, channels, seconds, r, kind)
    with tempfile.TemporaryDirectory() as at:
        Path(at, "in.raw").write_bytes(struct.pack(f"<{len(raw)}h", *raw))
        subprocess.run(["oggenc", "-Q", "-r", "-R", str(rate), "-C", str(channels), "-q", str(quality), "-s", "7", "-o", f"{at}/out.ogg", f"{at}/in.raw"], check=True)
        return Path(at, "out.ogg").read_bytes()


def heard(a, ogg):
    """What ARK makes of a stream: its rate, its channels, and every sample."""
    info = a.alloc(a.layouts.size("FVorbisAudioInfo"), "FVorbisAudioInfo")
    a.call("FVorbisAudioInfo::FVorbisAudioInfo", info)
    data = a.alloc(len(ogg) + 16)
    a.write(data, ogg)
    quality = a.alloc(a.layouts.size("FSoundQualityInfo"), "FSoundQualityInfo")
    if not a.call("FVorbisAudioInfo::ReadCompressedInfo", info, data, len(ogg), quality, returns="bool"):
        raise ValueError("ARK cannot read this stream")
    size = a.get(quality, "FSoundQualityInfo", "SampleDataSize")
    out = a.alloc(size + 16)
    a.call("FVorbisAudioInfo::ExpandFile", info, out, quality)
    return a.get(quality, "FSoundQualityInfo", "SampleRate"), a.get(quality, "FSoundQualityInfo", "NumChannels"), struct.unpack(f"<{size // 2}h", a.read(out, size))


@family("recordings")
def recordings(a, s):
    """Every rate, number of channels and quality in turn."""
    name = "FVorbisAudioInfo::ExpandFile"
    s.function(name, "bytes stream...", "rate channels sample...")
    libraries(a)
    r = random.Random(5)

    def ask(q):
        label, *how = q
        ogg = stream(*how[:4], r, how[4])
        rate, channels, samples = heard(a, ogg)
        whole = ogg + b"\0" * (len(ogg) % 2)
        s.add(name, label, [len(ogg), *struct.unpack(f"<{len(whole) // 2}H", whole)], [rate, channels, *samples])
    kinds = ["sweep", "clicks", "bursts", "loud"]
    s.each([(f"{kinds[k % 4]}, {rate} Hz, {channels} channels, quality {quality}", rate, channels, quality, 9000 / rate / channels, kinds[k % 4])
            for k, (rate, channels, quality) in enumerate([(44100, 1, 3), (44100, 2, 1), (44100, 2, 6), (48000, 1, 5), (48000, 2, 4), (96000, 1, 2), (22050, 1, 4), (11127, 1, 1), (8000, 1, 0),
                                                           (44100, 1, -1), (44100, 2, 10), (44100, 1, 8), (44100, 1, 1), (44100, 2, 4)])], ask)

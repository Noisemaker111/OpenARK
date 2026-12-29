"""What ARK's client is asked about its recordings: the samples of an Ogg Vorbis stream, as `FVorbisAudioInfo` gives them to
the sound card with the three libraries the game ships. The game's own recordings are not public, and the free server's files
come without them, so the streams of `recordings` are made here: every rate the game's have, one channel and two, coarse to fine, with
sweeps, noise, clicks and silence, so that long and short blocks follow each other in every order. `player_recordings` asks for
every recording of a player's copy (`tools/player-files.sh`); of those only sums are written down."""
import ctypes
import hashlib
import math
import multiprocessing
import os
import random
import struct
import subprocess
import tempfile
from concurrent.futures import ProcessPoolExecutor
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

    def memchr(a):
        at, byte, count = a.arg(0), a.arg(1) & 0xFF, a.arg(2)
        k = a.read(at, count).find(bytes([byte]))
        return at + k if k >= 0 else 0
    a.handlers[f"{C}!memchr"] = memchr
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
    return calls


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


COPY = Path("/var/tmp/openark-player-copy/files/ShooterGame/Content")
DECODES = "FAsyncAudioDecompressWorker::DoWork"
# `DTYPE_Native`: the whole recording at once.
WHOLE_AT_ONCE = 3
PARTS = 64


def stored(path):
    """The Ogg Vorbis stream in the file of a sound, as long as the file says it is; nothing for another file."""
    raw = path.read_bytes()
    pos = 0
    while (at := raw.find(b"OggS\x00\x02", pos)) >= 0:
        if at >= 32:
            # Before it: how it is kept, its length twice, where it is in the file, and the 16 bytes that name it.
            count, on_disk = struct.unpack_from("<ii", raw, at - 32)
            if count == on_disk and count > 0 and at + count <= len(raw):
                return raw[at:at + count]
        pos = at + 1
    return None


def halves(data, count):
    """The first `count` times 16 bits of a sum over all of it."""
    return list(struct.unpack(f">{count}H", hashlib.sha256(data).digest()[:2 * count]))


def told(ogg, rate, channels, samples):
    return [*halves(ogg, 4), rate & 0xFFFF, rate >> 16, channels, len(samples) >> 16, len(samples) & 0xFFFF, *halves(samples, 8)]


def decoded_in_emulator(a, ogg):
    """What ARK makes of a sound that has this stream."""
    wave, info, worker = a.alloc(a.layouts.size("USoundWave"), "USoundWave"), a.alloc(a.layouts.size("FVorbisAudioInfo"), "FVorbisAudioInfo"), a.alloc(16)
    data = a.alloc(len(ogg) + 16)
    a.write(data, ogg)
    a.write(wave, struct.pack("<Q", BASE + a.table_of("USoundWave")))
    for field, value in (("ResourceData", data), ("ResourceSize", len(ogg)), ("DecompressionType", bytes([WHOLE_AT_ONCE]))):
        a.set(wave, "USoundWave", field, value)
    a.call("FVorbisAudioInfo::FVorbisAudioInfo", info)
    a.write(worker, struct.pack("<QQ", wave, info))
    a.call(DECODES, worker)
    get = lambda f: a.get(wave, "USoundWave", f)
    return told(ogg, get("SampleRate"), get("NumChannels"), a.read(get("RawPCMData"), get("RawPCMDataSize")))


class Decoder:
    """The same on this processor itself (`direct.py`)."""

    def __init__(self, a, calls):
        import direct
        answers = {**direct.RUNTIME, **{f"{lib}!{name}": at for lib in ("libogg_64", "libvorbis_64", "libvorbisfile_64") for name, at in calls.items()}}
        whole = ctypes.c_uint64
        take = ctypes.CFUNCTYPE(whole, whole, whole, whole, whole)(lambda _, size, align, __: direct.libc.malloc(size))
        give = ctypes.CFUNCTYPE(None, whole, whole)(lambda _, at: direct.libc.free(at))
        direct.libc.malloc.restype, direct.libc.malloc.argtypes, direct.libc.free.argtypes = whole, [ctypes.c_size_t], [whole]
        answers |= {"FMemory::Malloc": direct.libc.malloc, "FMemory::Free": direct.libc.free, "GMalloc->Malloc": take, "GMalloc->Free": give, "USoundWave::GetResourceSize": ctypes.CFUNCTYPE(whole)(lambda: 0)}
        self.answers, self.direct, self.a = answers, direct.Direct(a, answers), a
        self.libc = direct.libc
        # The allocator stands where the emulator's own objects do: its functions go into this process too.
        at = BASE + a.rva("GMalloc")
        table = self.libc.malloc(256)
        ctypes.memmove(table, bytes(a.uc.mem_read(a.u64(a.u64(at)), 128)), 128)
        own = self.libc.malloc(16)
        ctypes.memmove(own, struct.pack("<Q", table), 8)
        ctypes.memmove(at, struct.pack("<Q", own), 8)
        self.make, self.work = (self.direct.to_ark(BASE + a.rva(n)) for n in ("FVorbisAudioInfo::FVorbisAudioInfo", DECODES))
        self.table = BASE + a.table_of("USoundWave")
        self.places = {f: a.layouts.field("USoundWave", f)[0] for f in ("ResourceData", "ResourceSize", "DecompressionType", "SampleRate", "NumChannels", "RawPCMData", "RawPCMDataSize")}

    def decoded(self, ogg):
        a, at, libc = self.a, self.places, self.libc
        wave = ctypes.create_string_buffer(a.layouts.size("USoundWave"))
        # Both are ARK's to give back.
        data, info = libc.malloc(len(ogg) + 16), libc.malloc(a.layouts.size("FVorbisAudioInfo"))
        ctypes.memmove(data, ogg, len(ogg))
        struct.pack_into("<Q", wave, 0, self.table)
        struct.pack_into("<Q", wave, at["ResourceData"], data)
        struct.pack_into("<i", wave, at["ResourceSize"], len(ogg))
        wave[at["DecompressionType"]] = WHOLE_AT_ONCE
        self.make(info, 0, 0, 0)
        worker = ctypes.create_string_buffer(struct.pack("<QQ", ctypes.addressof(wave), info), 16)
        self.work(ctypes.addressof(worker), 0, 0, 0)
        get = lambda f, form="<i": struct.unpack_from(form, wave, at[f])[0]
        out = get("RawPCMData", "<Q")
        said = told(ogg, get("SampleRate"), get("NumChannels"), ctypes.string_at(out, get("RawPCMDataSize")) if out else b"")
        libc.free(out)
        return said


DECODER, FILES = None, []


def some(k):
    DECODER.direct.here()
    return [(name, len(ogg), DECODER.decoded(ogg)) for name, path in FILES[k::PARTS] if (ogg := stored(path))]


@family("player_recordings")
def player_recordings(a, s, files=None):
    """Every recording there is, whole."""
    global DECODER, FILES
    s.function(DECODES, "bytes.high bytes.low", "stream.1 stream.2 stream.3 stream.4 rate.low rate.high channels size.high size.low " + " ".join(f"sound.{k + 1}" for k in range(8)))
    calls = libraries(a)
    a.answer("USoundWave::GetResourceSize", lambda a: 0)
    FILES = sorted(files) if files is not None else sorted(("/Game/" + str(p.relative_to(COPY).with_suffix("")), p) for p in COPY.rglob("*.uasset"))
    # The shortest of each rate and number of channels goes through the emulator, which has to say the same.
    first = {}
    for name, path in FILES:
        if ogg := stored(path):
            kind = ogg[39:44]
            if kind not in first or len(ogg) < len(first[kind][1]):
                first[kind] = name, ogg
    checks = {}
    for name, ogg in first.values():
        mark = a.mark()
        checks[name] = decoded_in_emulator(a, ogg)
        a.release(mark)
    DECODER = Decoder(a, calls)
    with ProcessPoolExecutor(os.cpu_count(), multiprocessing.get_context("fork")) as pool:
        rows = sorted(row for part in pool.map(some, range(PARTS)) for row in part)
    for name, size, said in rows:
        if checks.get(name, said) != said:
            raise SystemExit(f"{name}: the emulator gives {checks[name]}, the processor {said}")
        s.add(DECODES, name, [size >> 16, size & 0xFFFF], said)
        s.proves(DECODES, name, [name])
    print(f"{len(checks)} of them through the emulator too: the same")

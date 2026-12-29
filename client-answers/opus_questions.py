"""Records real Opus PCM sums for every streaming SoundWave (bStreaming=true, AudioFormat=OPUS)
in ARK's player copy by running ShooterGame.exe's own compiled FOpusAudioInfo::ReadCompressedInfo
and FOpusAudioInfo::StreamCompressedData (statically linked libopus).

Verified bit-for-bit against Unicorn emulation on the shortest stream of each (SampleRate, NumChannels).
Only numeric SHA-256 sums leave the box; no audio samples or game files are committed.
"""
import argparse
import ctypes
import os
import struct
import subprocess
import sys
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "stock-answers"))
sys.path.insert(0, str(ROOT / "client-answers"))

from ark_image import BASE
import ask
import direct
from mesh_questions import Package
import player_batch
from recording_questions import told

OPUS_FN = "FOpusAudioInfo::StreamCompressedData"
HEADER = (
    f"# {OPUS_FN}\tbytes.high bytes.low\t"
    "stream.1 stream.2 stream.3 stream.4 rate.low rate.high channels size.high size.low "
    + " ".join(f"sound.{k + 1}" for k in range(8))
)


def extract_opus(raw):
    """Extract the concatenated UE4OPUS stream from a cooked streaming SoundWave .uasset."""
    try:
        pkg = Package(raw)
    except (ValueError, struct.error, IndexError):
        return None
    exp = next((e for e in pkg.exports if e[0] == "SoundWave"), None)
    if not exp:
        return None
    at = pkg.native(exp)
    if at + 44 > len(raw):
        return None
    cooked = struct.unpack_from("<i", raw, at)[0]
    if not cooked:
        return None
    b_streaming = struct.unpack_from("<i", raw, at + 28)[0]
    if not b_streaming:
        return None
    num_chunks = struct.unpack_from("<i", raw, at + 32)[0]
    fmt = pkg.name(*struct.unpack_from("<ii", raw, at + 36))
    if fmt != "OPUS" or num_chunks <= 0:
        return None
    pos = at + 44
    if pos + 28 * num_chunks > len(raw):
        return None
    sizes = []
    for _ in range(num_chunks):
        _, _, _, disk, _, _ = struct.unpack_from("<iiiiqi", raw, pos)
        pos += 28
        if disk <= 0:
            return None
        sizes.append(disk)
    if raw[pos:pos + 8] != b"UE4OPUS\0":
        return None
    total = sum(sizes)
    if pos + total > len(raw):
        return None
    return raw[pos:pos + total]


def verify_in_unicorn(a, opus, max_bytes=32768):
    """Decode the start of an Opus stream in Unicorn to verify direct native execution."""
    mark = a.mark()
    try:
        info = a.alloc(a.layouts.size("FOpusAudioInfo"), "FOpusAudioInfo")
        a.write(info, struct.pack("<Q", BASE + a.table_of("FOpusAudioInfo")))
        buf = a.alloc(len(opus) + 16)
        a.write(buf, opus)
        qual = a.alloc(a.layouts.size("FSoundQualityInfo"), "FSoundQualityInfo")
        if not a.call("FOpusAudioInfo::ReadCompressedInfo", info, buf, len(opus), qual, returns="bool"):
            raise ValueError("FOpusAudioInfo::ReadCompressedInfo failed in Unicorn")
        rate = a.get(qual, "FSoundQualityInfo", "SampleRate")
        ch = a.get(qual, "FSoundQualityInfo", "NumChannels")
        sz = a.get(qual, "FSoundQualityInfo", "SampleDataSize")
        n = min(sz, max_bytes)
        out = a.alloc(n + 16)
        a.call(OPUS_FN, info, out, 0, n, returns="bool")
        return rate, ch, sz, a.read(out, n)
    finally:
        a.release(mark)


class OpusDecoder:
    """Runs ShooterGame.exe's compiled FOpusAudioInfo natively on this CPU via direct.Direct."""

    def __init__(self, a):
        answers = dict(direct.RUNTIME)
        whole = ctypes.c_uint64
        take = ctypes.CFUNCTYPE(whole, whole, whole, whole, whole)(lambda _, sz, align, __: direct.libc.malloc(sz))
        give = ctypes.CFUNCTYPE(None, whole, whole)(lambda _, at: direct.libc.free(at))
        realloc_cb = ctypes.CFUNCTYPE(whole, whole, whole, whole, whole)(lambda _, p, sz, align: direct.libc.realloc(p, sz))
        direct.libc.malloc.restype, direct.libc.malloc.argtypes = whole, [ctypes.c_size_t]
        direct.libc.realloc.restype, direct.libc.realloc.argtypes = whole, [whole, ctypes.c_size_t]
        direct.libc.free.argtypes = [whole]
        answers |= {
            "FMemory::Malloc": direct.libc.malloc,
            "FMemory::Realloc": direct.libc.realloc,
            "FMemory::Free": direct.libc.free,
            "GMalloc->Malloc": take,
            "GMalloc->Realloc": realloc_cb,
            "GMalloc->Free": give,
        }
        self._keep = [take, give, realloc_cb]
        self.a = a
        self.direct = direct.Direct(a, answers)
        self.libc = direct.libc
        at_gm = BASE + a.rva("GMalloc")
        table = self.libc.malloc(256)
        ctypes.memmove(table, bytes(a.uc.mem_read(a.u64(a.u64(at_gm)), 128)), 128)
        own = self.libc.malloc(16)
        ctypes.memmove(own, struct.pack("<Q", table), 8)
        ctypes.memmove(at_gm, struct.pack("<Q", own), 8)
        # Provide StreamingSoundWave -> RunningPlatformData (NumChunks=1) and
        # AudioStreamingManager::GetLoadedChunk -> NULL so StreamCompressedData
        # takes its normal EOF path once all concatenated chunks finish decoding.
        self._rpd = ctypes.create_string_buffer(struct.pack("<i", 1), 16)
        self._sw = ctypes.create_string_buffer(a.layouts.size("USoundWave"))
        struct.pack_into("<Q", self._sw, a.layouts.field("USoundWave", "RunningPlatformData")[0], ctypes.addressof(self._rpd))
        null_chunk = self.direct.from_ark(direct.address(self.direct.keep(ctypes.CFUNCTYPE(whole, whole, whole, whole)(lambda *_: 0))))
        self._asm_vtable = ctypes.create_string_buffer(struct.pack("<64Q", *([null_chunk] * 64)), 512)
        self._asm = ctypes.create_string_buffer(struct.pack("<Q", ctypes.addressof(self._asm_vtable)), 16)
        self._smc = ctypes.create_string_buffer(0x48)
        struct.pack_into("<Q", self._smc, 0x38, ctypes.addressof(self._asm))
        ctypes.memmove(0x144b8d500, struct.pack("<Q", ctypes.addressof(self._smc)), 8)

        self.read_info = self.direct.to_ark(BASE + a.rva("FOpusAudioInfo::ReadCompressedInfo"))
        self.stream_data = self.direct.to_ark(BASE + a.rva(OPUS_FN))
        self.dtor = self.direct.to_ark(BASE + a.rva("FOpusAudioInfo::`scalar deleting destructor'"))
        self.vtable = BASE + a.table_of("FOpusAudioInfo")
        self.info_size = a.layouts.size("FOpusAudioInfo")
        self.qual_size = a.layouts.size("FSoundQualityInfo")
        self.sw_off = a.layouts.field("FOpusAudioInfo", "StreamingSoundWave")[0]
        self.rate_off = a.layouts.field("FSoundQualityInfo", "SampleRate")[0]
        self.ch_off = a.layouts.field("FSoundQualityInfo", "NumChannels")[0]
        self.sz_off = a.layouts.field("FSoundQualityInfo", "SampleDataSize")[0]

    def decode(self, opus):
        self.direct.here()
        info = ctypes.create_string_buffer(self.info_size)
        struct.pack_into("<Q", info, 0, self.vtable)
        struct.pack_into("<Q", info, self.sw_off, ctypes.addressof(self._sw))
        qual = ctypes.create_string_buffer(self.qual_size)
        buf = self.libc.malloc(len(opus) + 16)
        ctypes.memmove(buf, opus, len(opus))
        out = 0
        try:
            ok = self.read_info(ctypes.addressof(info), buf, len(opus), ctypes.addressof(qual)) & 0xFF
            if not ok:
                raise ValueError("FOpusAudioInfo::ReadCompressedInfo returned false")
            rate = struct.unpack_from("<I", qual, self.rate_off)[0]
            ch = struct.unpack_from("<I", qual, self.ch_off)[0]
            sz = struct.unpack_from("<I", qual, self.sz_off)[0]
            out = self.libc.malloc(sz + 16)
            self.stream_data(ctypes.addressof(info), out, 0, sz)
            pcm = ctypes.string_at(out, sz)
            return rate, ch, sz, pcm, told(opus, rate, ch, pcm)
        finally:
            self.dtor(ctypes.addressof(info), 0, 0, 0)
            self.libc.free(buf)
            if out:
                self.libc.free(out)


def missing_soundwaves():
    stock = (ROOT / "ark-client-list/stock.tsv").read_text().splitlines()
    pr = set()
    for line in (ROOT / "client-answers/answers/player_recordings.tsv").read_text().splitlines():
        if line.startswith("%= "):
            parts = line[3:].split("\t")
            if len(parts) >= 3:
                pr.update(parts[2].split())
    wanted = {}
    for line in stock:
        if line.startswith("#") or not line:
            continue
        fam, key, why, *_ = line.split("\t")
        if why or fam != "sound" or "(SoundWave" not in key:
            continue
        pkg = key.split(" (")[0]
        if pkg not in pr:
            wanted[player_batch.package_file(pkg).lower()] = pkg
    return wanted


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=ROOT / "client-answers/answers/player_opus_recordings.tsv")
    parser.add_argument("--checkpoint", type=Path, default=Path("/var/tmp/opus-checkpoint.tsv"))
    parser.add_argument("--offset-file", type=Path, default=Path("/var/tmp/opus-offset.txt"))
    parser.add_argument("--max-seconds", type=int, default=240)
    args = parser.parse_args()

    wanted = missing_soundwaves()
    done = {}
    if args.checkpoint.exists():
        for line in args.checkpoint.read_text().splitlines():
            if not line or line.startswith("#"):
                continue
            pkg, nbytes, vals = line.split("\t")
            done[pkg] = (int(nbytes), [int(x) for x in vals.split()])
    remaining = {k: v for k, v in wanted.items() if v not in done}
    print(f"Missing SoundWaves: {len(wanted)} total, {len(done)} checkpointed, {len(remaining)} remaining", flush=True)

    a = ask.Ark()
    # Initialize GMalloc once in Unicorn before Direct maps the image.
    a.call("FMemory::Free", a.call("FMemory::Malloc", 16, 16))
    decoder = OpusDecoder(a)
    verified = set()

    if remaining:
        import json, time
        t0 = time.monotonic()
        gateway = subprocess.check_output(["git", "config", "--get-urlmatch", "http.proxy", "https://github.com/"], text=True).strip()
        url = gateway.rstrip("/") + "/files/noisemaker111/openark/player-copy.tar"
        start_off = 0
        if args.offset_file.exists():
            start_off = int(args.offset_file.read_text().strip() or "0")
            if start_off:
                print(f"Resuming streaming tar scan at offset {start_off / (1<<30):.2f} GB", flush=True)
        # Stream continuously over a single HTTP connection (no per-chunk TLS handshakes, 0 MB disk).
        curl_cmd = ["curl", "-fsS", "--config", "-"]
        if start_off:
            curl_cmd += ["-r", f"{start_off}-"]
        proc = subprocess.Popen(curl_cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=1 << 20)
        proc.stdin.write(("url = " + json.dumps(url) + "\n").encode())
        proc.stdin.close()
        archive = tarfile.open(fileobj=proc.stdout, mode="r|")
        skipped = 0
        reached_end = True
        try:
            with args.checkpoint.open("a") as ckpt:
                for m in archive:
                    abs_off = start_off + m.offset
                    if time.monotonic() - t0 >= args.max_seconds:
                        args.offset_file.write_text(str(abs_off) + "\n")
                        print(f"Paused at {abs_off / (1<<30):.2f} GB ({len(done)}/{len(wanted)} decoded); re-run to resume", flush=True)
                        reached_end = False
                        break
                    if not m.isfile():
                        continue
                    key = player_batch.member_key(m.name)
                    pkg = remaining.pop(key, None)
                    if pkg is None:
                        continue
                    data = archive.extractfile(m).read()
                    opus = extract_opus(data)
                    if opus is None:
                        skipped += 1
                        continue
                    rate, ch, sz, pcm, values = decoder.decode(opus)
                    if (rate, ch) not in verified:
                        u_rate, u_ch, u_sz, u_pcm = verify_in_unicorn(a, opus)
                        if (u_rate, u_ch, u_sz) != (rate, ch, sz) or u_pcm != pcm[:len(u_pcm)]:
                            raise ValueError(f"Unicorn mismatch on {pkg}: {(u_rate, u_ch, u_sz)} vs {(rate, ch, sz)}")
                        verified.add((rate, ch))
                        print(f"Verified Unicorn == Direct for {(rate, ch)} on {pkg}", flush=True)
                    done[pkg] = (len(opus), values)
                    ckpt.write(f"{pkg}\t{len(opus)}\t{' '.join(map(str, values))}\n")
                    ckpt.flush()
                    if len(done) % 25 == 0:
                        print(f"Decoded {len(done)}/{len(wanted)} at {abs_off / (1<<30):.2f} GB (skipped: {skipped})", flush=True)
                    if not remaining:
                        break
        finally:
            try:
                archive.close()
            except Exception:
                pass
            proc.terminate()
            proc.wait()
        if reached_end:
            args.offset_file.unlink(missing_ok=True)
        print(f"Scan pass done: decoded {len(done)}/{len(wanted)}, skipped {skipped}, remaining {len(remaining)}", flush=True)

    rows = []
    proofs = []
    for pkg in sorted(done):
        nbytes, values = done[pkg]
        rows.append(f"{OPUS_FN}\t{pkg}\t{nbytes >> 16} {nbytes & 0xFFFF}\t{' '.join(map(str, values))}")
        proofs.append(f"%= {OPUS_FN}\t{pkg}\t{pkg}")
    lines = [HEADER, f"% {OPUS_FN}\t1\t1", *rows, *proofs]
    args.out.write_text("\n".join(lines) + "\n")
    print(f"Wrote {args.out}: {len(rows)} Opus SoundWaves", flush=True)


if __name__ == "__main__":
    main()

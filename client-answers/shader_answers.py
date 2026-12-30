"""Compares ours of every compiled shader in ARK's own shader file with what ARK's does (`docs/client-answers/shaders.md`).

    shader_answers.py <our client> <ARK's shader file> <hash of the code> [part of a name]

Without a part of a name the verdicts go to `client-answers/shader-verdicts.tsv`. Every answer is kept as it comes, so one that was
cut off goes on from there while the code is the same."""
import bisect
import collections
import hashlib
import json
import os
import re
import select
import shutil
import struct
import subprocess
import sys
import threading
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import shader_reference  # noqa: E402

LONGEST = 60  # seconds one shader may take before it counts as one that never ends
WORKERS = 3


def stage(program):
    for o in struct.unpack_from(f"<{struct.unpack_from('<I', program, 28)[0]}I", program, 32):
        if program[o:o + 4] in (b"SHEX", b"SHDR"):
            return "PS VS GS HS DS CS".split()[struct.unpack_from("<I", program, o + 8)[0] >> 16]
    raise ValueError("a program without code")


def programs(data):
    """Each shader's name and its program. A name is the text right before the text "None", and its program comes after it."""
    names = {}
    for m in re.finditer(rb"(....)([A-Za-z_][\x20-\x7e]{3,200})\0", data, re.S):
        if struct.unpack("<i", m[1])[0] == len(m[2]) + 1:
            names[m.start()] = m[2].decode()
    order = sorted(names)
    names = {a: names[a] for a, b in zip(order, order[1:]) if names[b] == "None"}
    order = sorted(names)
    out = collections.defaultdict(list)
    for m in re.finditer(b"DXBC", data):
        size = struct.unpack_from("<I", data, m.start() + 24)[0]
        out[names[order[bisect.bisect(order, m.start()) - 1]]].append(data[m.start():m.start() + size])
    return out


def uasset_names(data):
    """The NameTable of a cooked UE4 `.uasset`/`.umap` package, or None if not a UE4 package."""
    if len(data) < 64:
        return None
    tag, legacy = struct.unpack_from("<Ii", data, 0)
    if tag != 0x9E2A83C1 or legacy >= 0:
        return None
    off = 20  # tag, legacy, legacy_ue3, ver_ue4, ver_lic
    if legacy <= -2:
        ncv, = struct.unpack_from("<i", data, off)
        off += 4
        if ncv < 0 or ncv > 10000:
            return None
        for _ in range(ncv):
            off += 20  # 16-byte GUID + int32 version
            if legacy <= -3:
                if off + 4 > len(data):
                    return None
                fl, = struct.unpack_from("<i", data, off)
                off += 4 + (fl if fl > 0 else -fl * 2)
    if off + 8 > len(data):
        return None
    off += 4  # TotalHeaderSize
    flen, = struct.unpack_from("<i", data, off)
    off += 4
    if abs(flen) > 4096:
        return None
    off += flen if flen > 0 else -flen * 2
    if off + 12 > len(data):
        return None
    _, name_cnt, name_off = struct.unpack_from("<Iii", data, off)
    if name_cnt <= 0 or name_cnt > 1000000 or name_off < 0 or name_off >= len(data):
        return None
    names, p = [], name_off
    for _ in range(name_cnt):
        if p + 4 > len(data):
            return None
        l, = struct.unpack_from("<i", data, p)
        p += 4
        if l > 0:
            if p + l > len(data):
                return None
            names.append(data[p:p + l - 1].decode("latin1"))
            p += l
        elif l < 0:
            if p + (-l) * 2 > len(data):
                return None
            names.append(data[p:p + (-l - 1) * 2].decode("utf-16le", errors="ignore"))
            p += (-l) * 2
        else:
            names.append("")
    return names


def uasset_programs(root, want):
    """Extracts material/mesh shader DXBC blobs from cooked `.uasset`/`.umap` shader maps under `root`."""
    out = {}
    if not want or not root.is_dir():
        return out
    files = sorted(
        (p for p in (*root.rglob("*.uasset"), *root.rglob("*.umap")) if p.is_file()),
        key=lambda p: p.stat().st_size,
    )
    remaining = set(want)
    for f in files:
        if not remaining:
            break
        data = f.read_bytes()
        if b"DXBC" not in data:
            continue
        names = uasset_names(data)
        if not names:
            continue
        wanted_idx = {i: n for i, n in enumerate(names) if n in remaining}
        if not wanted_idx:
            continue
        for idx, name in wanted_idx.items():
            pat = struct.pack("<ii", idx, 0)
            start = 0
            while True:
                pos = data.find(pat, start)
                if pos < 0:
                    break
                start = pos + 4
                d = data.find(b"DXBC", pos + 28, min(len(data), pos + 320))
                if d >= 0 and d + 32 <= len(data):
                    sz, = struct.unpack_from("<I", data, d + 24)
                    if 64 <= sz <= 4 * 1024 * 1024 and d + sz <= len(data):
                        blob = data[d:d + sz]
                        try:
                            st = stage(blob)
                        except (ValueError, struct.error, IndexError):
                            continue
                        if st in name:
                            out[name] = [blob]
                            remaining.discard(name)
                            break
    return out


def listed():
    """The shaders of the whole list that count: name to its key."""
    out = {}
    for line in (HERE.parent / "ark-client-list/stock.tsv").read_text().splitlines():
        c = line.split("\t")
        if c[0] == "shader" and not c[2]:
            out[c[1].split(" (")[0]] = c[1]
    return out


def run_all(folder, work, keep):
    """Every program's answer, from workers that are replaced when a program never ends."""
    said, lock, left = {}, threading.Lock(), sorted(work)
    env = {**os.environ, "LP_NUM_THREADS": "1", "VK_ICD_FILENAMES": "/usr/share/vulkan/icd.d/lvp_icd.json"}

    def start(*how):
        return subprocess.Popen([sys.executable, HERE / "shader_run.py", folder, *how], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, env=env)

    def worker():
        p = start()
        while True:
            with lock:
                if not left:
                    p.kill()
                    p.wait()
                    return
                k = left.pop(0)
            # One that counts too far in its loops is asked again with small numbers only, by a worker of its own.
            for how in ([], ["--calm"]):
                try:
                    p.stdin.write(f"{k} {work[k]}\n")
                    p.stdin.flush()
                    ready = select.select([p.stdout], [], [], LONGEST)[0]
                    line = p.stdout.readline() if ready else ""
                except BrokenPipeError:
                    line = ""
                if line and not how:
                    break
                p.kill()
                p.wait()
                p = start(*([] if how else ["--calm"]))
                if line:
                    break
            said[k] = json.loads(line) if line else {"why": f"it does not end within {LONGEST} seconds"}
            with lock:
                keep(k, said[k])

    threads = [threading.Thread(target=worker) for _ in range(WORKERS)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    return said


def verdict(answers):
    """Same, differ, not asked and why, for all the programs of one name."""
    same = differ = silent = 0
    why = ""
    for r in answers:
        if "why" in r:
            silent, why = 1, r["why"]
            continue
        for k, (equal, near, off, told) in r["outputs"].items():
            differ += off
            if told > 1:
                same += equal + near
            else:
                # Once may be luck.
                silent, why = 1, f"it writes {'only once' if told else 'nothing'} to {k} on {r['rounds']} different inputs"
        if not r["outputs"]:
            silent, why = 1, "it gives nothing"
        if r["worst"]:
            why = r["worst"][0]
    return same, differ, silent, why


def main():
    client, file, code = sys.argv[1:4]
    part = sys.argv[4] if len(sys.argv) > 4 else ""
    keys = listed()
    gsc = Path(file)
    found = {n: p for n, p in programs(gsc.read_bytes()).items() if n in keys and part in n}
    missing_want = {n for n in keys if n not in found and part in n}
    if missing_want:
        ark_root = Path(os.environ["ARK_DIR"]) if os.environ.get("ARK_DIR") else gsc.resolve().parent.parent
        found.update(uasset_programs(ark_root, missing_want))
    home = Path(os.environ.get("TMPDIR", "/var/tmp")) / "shader-answers"
    folder = home / code
    for old in home.glob("*"):
        if old != folder:
            shutil.rmtree(old)
    folder.mkdir(parents=True, exist_ok=True)
    number, work = {}, {}
    for blobs in found.values():
        for b in blobs:
            if b not in number:
                number[b] = k = hashlib.sha256(b).hexdigest()[:16]
                work[k] = stage(b)
                (folder / f"{k}.dxbc").write_bytes(b)
    kept = folder / "said.jsonl"
    before = dict(map(json.loads, kept.read_text().splitlines())) if kept.exists() else {}
    before = {k: v for k, v in before.items() if k in work}
    subprocess.run([client, "shader-texts", folder], check=True)

    def refer(k):
        if work[k] == "GS":
            return k, None
        try:
            (folder / f"{k}.spvasm").write_text(shader_reference.told(folder / f"{k}.dxbc"))
        except (ValueError, KeyError) as e:
            return k, f"the reference does not read it: {e}"
        return k, None

    with ThreadPoolExecutor(WORKERS) as pool:
        lost = {k: {"why": why} for k, why in pool.map(refer, [k for k in work if k not in before]) if why}
    lost |= {k: {"why": "WGSL knows no program for whole triangles"} for k, s in work.items() if s == "GS"}
    with kept.open("a") as file:
        def keep(k, answer):
            file.write(json.dumps([k, answer]) + "\n")
            file.flush()

        said = before | lost | run_all(folder, {k: s for k, s in work.items() if k not in lost and k not in before}, keep)

    lines, count = [f"# {code}"], collections.Counter()
    for name in sorted(found):
        same, differ, silent, why = verdict([said[number[b]] for b in found[name]])
        count["differ" if differ else "not asked" if silent else "same"] += 1
        # No tabs or lines of a fault's own in the table.
        why = re.sub(r"\s+", " ", why)[:300]
        lines.append(f"{name}\twhat it gives\t{same}\t{differ}\t{silent}\t{why}\t\t")
        if differ or silent:
            print(f"  {name} ({'/'.join(sorted({work[number[b]] for b in found[name]}))}): {f'{differ} numbers differ' if differ else 'not asked'}: {why}")
    print(f"shaders: {len(found)} of {len(keys)} are in ARK's shader file: {count['same']} the same, {count['differ']} differ, {count['not asked']} not asked")
    if not part:
        (HERE / "shader-verdicts.tsv").write_text("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()

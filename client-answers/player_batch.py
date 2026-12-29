"""One private, bounded batch of player packages. Only numeric answers leave the box."""
import argparse
from contextlib import contextmanager, nullcontext
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]
HERE = ROOT / "client-answers"
HOME = Path("/var/tmp/openark-player-copy")
COPY = HOME / "files"
SHEETS = ("meshes", "skinned_meshes", "player_recordings")
CACHES = {"SHAPES": "mesh-shapes.tsv", "RECORDINGS": "recording-samples.tsv"}


class PrivateTar:
    """Seek over unneeded packages and resume at tar header boundaries. No whole-archive download."""
    def __init__(self):
        self.url = os.environ.pop("PLAYER_TAR")
        self.at = 0
        self.start, self.data = 0, b""
        headers = self.request(["--head"]).decode("latin1")
        fields = {k.lower(): v.strip() for k, v in (line.split(":", 1) for line in headers.splitlines() if ":" in line)}
        self.size = int(fields["content-length"])
        self.version = fields.get("etag") or fields["last-modified"]

    def request(self, options):
        # Keep the private gateway out of arguments, logs and exception text.
        return subprocess.check_output(["curl", "-fsS", "--retry", "3", *options, "--config", "-"],
                                       input=("url = " + json.dumps(self.url) + "\n").encode())

    def tell(self):
        return self.at

    def seek(self, offset, whence=0):
        self.at = (0, self.at, self.size)[whence] + offset
        if self.at < 0:
            raise ValueError("invalid tar offset")
        return self.at

    def read(self, length):
        out = bytearray()
        while len(out) < length and self.at < self.size:
            if not self.start <= self.at < self.start+len(self.data):
                self.start = self.at
                size = min(16 << 20, self.size-self.at)
                end = self.at+size-1
                self.data = self.request(["--range", f"{self.at}-{end}", "--max-filesize", str(size),
                                          "--header", "If-Range: " + self.version, "--write-out", "%{response_code}"])
                if len(self.data) != size+3 or not self.data.endswith(b"206"):
                    raise ValueError("private archive changed or range unavailable")
                self.data = self.data[:-3]
            index = self.at - self.start
            chunk = self.data[index:index+length-len(out)]
            out.extend(chunk)
            self.at += len(chunk)
        return bytes(out)


def package_file(package):
    _, root, rest = package.split("/", 2)
    folder = {"Game": "ShooterGame", "Engine": "Engine"}[root]
    return f"{folder}/Content/{rest}.uasset"


def inventory(stock):
    """Trust only the paths the list names. The server-only copies have no render or sound data."""
    files = {}
    for line in stock.splitlines():
        if line.startswith("#"):
            continue
        family, key, why, *_ = line.split("\t")
        if why or family not in ("mesh", "sound") or not key.startswith("/"):
            continue
        package, _, kinds = key.partition(" (")
        kind = kinds.split()[0].rstrip(")")
        if kind not in ("SoundWave", "StaticMesh", "SkeletalMesh", "DestructibleMesh"):
            continue
        name = package_file(package)
        if ".." in name.split("/") or "\\" in name or name.lower() in files:
            raise ValueError("unsafe or duplicate package " + package)
        files[name.lower()] = name, package, kind
    return files


def member_key(name):
    parts = name.replace("\\", "/").lower().split("/")
    if ".." in parts:
        return ""
    for i in range(len(parts)-2):
        if parts[i] in ("shootergame", "engine") and parts[i+1] == "content":
            return "/".join(parts[i:])
    return ""


def collect(archive, files, dest, budget, limit, scan=1 << 30):
    selected = {}
    used = 0
    # A full install can contain gigabytes of unrelated packages between
    # matches. Checkpoint even an empty scan, at the next complete header.
    start = None
    while member := archive.next():
        if start is None:
            start = member.offset
        elif member.offset - start >= scan:
            return selected, member.offset
        if not member.isfile() or member.issparse():
            continue
        entry = files.get(member_key(member.name))
        if not entry:
            continue
        name, package, kind = entry
        if not 0 < member.size <= budget:
            raise ValueError(f"{name} needs a batch of at least {member.size} bytes")
        if used + member.size > budget:
            return selected, member.offset
        path = dest / name
        path.parent.mkdir(parents=True, exist_ok=True)
        with archive.extractfile(member) as src, path.open("xb") as out:
            shutil.copyfileobj(src, out)
        selected[package] = kind
        used += member.size
        if len(selected) == limit:
            return selected, archive.offset
    return selected, None


@contextmanager
def mounted(folder):
    # Both existing readers open the same fixed root. Never replace a prior copy.
    COPY.symlink_to(folder, target_is_directory=True)
    try:
        yield
    finally:
        if COPY.is_symlink() and COPY.readlink() == folder:
            COPY.unlink()


def ask_batch(selected, folder):
    import ask
    import mesh_questions as meshes
    import skinned_questions as skin
    import recording_questions as sounds
    ark = ask.Ark()
    if "SoundWave" in selected.values():
        sheet = ask.Sheet(ark)
        waves = [(p, COPY / package_file(p)) for p, k in selected.items() if k == "SoundWave"]
        sounds.player_recordings(ark, sheet, waves)
        sheet.write(folder / "player_recordings.tsv")
    for kind, name, family in ((("StaticMesh",), meshes.SHAPE, "meshes"),
                               (("SkeletalMesh", "DestructibleMesh"), skin.SKINNED, "skinned_meshes")):
        packages = [p for p, k in selected.items() if k in kind]
        if not packages:
            continue
        places = ["player:" + package_file(p) for p in packages]
        asked = sorted(meshes.packed(packages, places, kind).items())
        if not asked:
            continue
        sheet = ask.Sheet(ark)
        columns = skin.SAYS if family == "skinned_meshes" else meshes.STATIC_SAYS + meshes.SHAPE_SAYS
        sheet.function(name, "copy", " ".join(columns))
        reader = skin.read_skinned if family == "skinned_meshes" else meshes.read_shape
        meshes.ask_all(sheet, asked, name, reader, (name,))
        sheet.write(folder / (family + ".tsv"))


def numbers(path, header):
    lines = path.read_text().splitlines()
    if not lines or lines[0] != "# " + header:
        raise ValueError(f"stale reader numbers in {path.name}")
    held = {}
    for row in lines[1:]:
        name, value = row.split("\t", 1)
        if name in held:
            raise ValueError(f"duplicate reader result for {name}")
        held[name] = value
    return held


def compare(batch, client, selected):
    answers = batch / "answers"
    answers.mkdir()
    # The direct and emulated audio paths share one process image per batch.
    subprocess.run([sys.executable, __file__, "--ask", str(answers)], input=json.dumps(selected), text=True, check=True)
    env = os.environ.copy()
    for key, name in CACHES.items():
        env[key+"_KEPT"] = str(batch / name)
    subprocess.run([client, "stock-answers", answers, batch], check=True, env=env)
    seen = set()
    for path in answers.glob("*.tsv"):
        key = "RECORDINGS" if path.stem == "player_recordings" else "SHAPES"
        rows = [l.split("\t")[1] for l in path.read_text().splitlines() if not l.startswith(("#", "%"))]
        if not rows:
            continue
        ours = numbers(batch / CACHES[key], env[key+"_CODE"])
        for subject in rows:
            package = subject.split("@")[0]
            if package not in selected or package in seen or subject not in ours:
                raise ValueError(f"missing comparison or repeated package {package}")
            seen.add(package)
    missing = sorted(selected.keys() - seen)
    (batch / "missing").write_text("".join(p+"\n" for p in missing))
    print(f"Compared {len(seen)} of {len(selected)}. {len(missing)} had no ARK answer.", flush=True)


def merged_sheet(original, additions):
    """Preserve all earlier questions and their coverage. Never replace a different answer silently."""
    head, rows, proofs = [], {}, {}
    headers = set()
    for i, source in enumerate([original, *additions]):
        for line in source.splitlines():
            if line.startswith(("# ", "% ", "%! ")):
                if i == 0:
                    head.append(line)
                    if line.startswith("# "):
                        headers.add(line)
                elif line.startswith("# ") and line not in headers:
                    raise ValueError(f"unexpected answer columns for {line.split()[1]}")
                continue
            key = tuple(line.split("\t")[:2])
            group = proofs if line.startswith("%= ") else rows
            if group.setdefault(key, line) != line:
                raise ValueError(f"conflicting answers for {key}")
    return "\n".join(head + sorted(rows.values()) + sorted(proofs.values())) + "\n"


def publish(work, batches):
    # Stage all five tables before changing the checkout. Stale numbers must never acquire today's stamp.
    out = work / "result"
    out.mkdir(exist_ok=True)
    for family in SHEETS:
        file = Path("answers") / (family + ".tsv")
        updates = [(b/file).read_text() for b in batches if (b/file).exists()]
        text = merged_sheet((HERE/file).read_text(), updates)
        (out / file.name).write_text(text)
    for key, file in CACHES.items():
        stamp = os.environ[key+"_CODE"]
        held = numbers(HERE / file, stamp)
        for b in batches:
            if (b/file).exists():
                for name, values in numbers(b/file, stamp).items():
                    if held.setdefault(name, values) != values:
                        raise ValueError(f"conflicting reader numbers for {name}")
        if key == "RECORDINGS":
            stamp = recording_stamp(out / "player_recordings.tsv")
        (out/file).write_text("# "+stamp+"\n"+"".join(f"{n}\t{held[n]}\n" for n in sorted(held)))
    return out


def recording_stamp(answers):
    command = 'source tools/player-answer-stamps.sh; recording_reader_stamp "$1"'
    return subprocess.check_output(["bash", "-eo", "pipefail", "-c", command, "stamp", answers], text=True, cwd=ROOT).strip()


def fingerprint(files):
    """Include file boundaries and names. A regenerated batch must prove its own numbers."""
    signature = hashlib.sha256()
    for path in files:
        signature.update(path.name.encode() + b"\0")
        with path.open("rb") as stream:
            signature.update(hashlib.file_digest(stream, "sha256").digest())
    return signature.hexdigest()


def replay(work, batches, client, limit):
    """Verify bounded groups without the player copy. Expose all five tables together."""
    if COPY.exists() or COPY.is_symlink():
        raise ValueError("cannot replay the cache with a player copy mounted")
    with tempfile.TemporaryDirectory(dir=work) as tmp:
        staged = publish(Path(tmp), batches)
        tables = sorted(staged.iterdir())
        version = fingerprint([client, *tables])
        env = os.environ.copy()
        env["RECORDINGS_CODE"] = recording_stamp(staged / "player_recordings.tsv")
        for key, name in CACHES.items():
            env[key+"_KEPT"] = str(staged / name)
        groups = [b for b in batches if (b/"answers").exists()]
        checked = 0
        for i, batch in enumerate(groups):
            outputs = [batch/"ours.tsv", batch/"verdicts.tsv"]
            signature = version + " " + fingerprint([*sorted((batch/"answers").glob("*.tsv")), *outputs])
            receipt = batch / "replayed"
            if receipt.exists() and receipt.read_text() == signature:
                continue
            if limit is not None and checked >= limit:
                print(f"Verified {i} of {len(groups)} cached batches. Resume with the same command.")
                return False
            with tempfile.TemporaryDirectory(dir=tmp) as folder:
                check = Path(folder)
                (check/"answers").symlink_to((batch/"answers").resolve())
                subprocess.run([client, "stock-answers", check/"answers", check],
                               check=True, env=env, stdout=subprocess.DEVNULL)
                for original in outputs:
                    if (check/original.name).read_bytes() != original.read_bytes():
                        raise ValueError(f"cached replay differs in {batch.name}/{original.name}")
            pending = Path(tmp) / "checked"
            pending.write_text(signature)
            pending.replace(receipt)
            checked += 1
        result = work / "result"
        if result.exists():
            if fingerprint(sorted(result.iterdir())) != fingerprint(tables):
                raise ValueError("previous result differs, use a fresh work directory")
        else:
            staged.rename(result)
        print("Cached replay agrees. Staged numeric tables in", result)
        return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ask", type=Path, help=argparse.SUPPRESS)
    parser.add_argument("--manifest", action="store_true")
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--archive", type=Path)
    source.add_argument("--private", action="store_true")
    parser.add_argument("--client", type=Path)
    parser.add_argument("--work", type=Path, default=HOME / "index")
    parser.add_argument("--mib", type=int, default=256)
    parser.add_argument("--limit", type=int, default=6000)
    parser.add_argument("--batches", type=int, help="cap new archive batches and cache checks per invocation")
    args = parser.parse_args()
    if args.ask:
        return ask_batch(json.load(sys.stdin), args.ask)
    files = inventory((ROOT/"ark-client-list/stock.tsv").read_text())
    if args.manifest:
        for name, _, _ in sorted(files.values()):
            print(name)
        return
    if not (args.archive or args.private) or not args.client or min(args.limit, args.mib) < 1 or (
            args.batches is not None and args.batches < 1):
        parser.error("need --archive or --private, --client and positive batch limits")
    args.client = args.client.resolve(strict=True)
    HOME.mkdir(exist_ok=True)
    work = args.work.resolve()
    work.mkdir(parents=True, exist_ok=True)
    if args.private:
        remote = PrivateTar()
        source = nullcontext(remote)
        identity = ["private", remote.size, remote.version]
    else:
        source = args.archive.open("rb")
        identity = [str(args.archive.resolve()), args.archive.stat().st_size, args.archive.stat().st_mtime_ns]
    identity += [os.environ["SHAPES_CODE"], os.environ["RECORDINGS_CODE"], hashlib.sha256(repr(files).encode()).hexdigest()]
    stamp = work / "source.json"
    if stamp.exists() and json.loads(stamp.read_text()) != identity:
        raise ValueError("source, list or reader changed, use a fresh work directory")
    if not stamp.exists():
        stamp.write_text(json.dumps(identity))
    offset, batches, completed = 0, [], 0
    with source as stream:
        while offset is not None:
            batch = work / str(offset)
            if not (batch/"next").exists():
                if args.batches is not None and completed >= args.batches:
                    print(f"Saved {len(batches)} batches. Resume at byte {offset} with the same command.")
                    return
                with tempfile.TemporaryDirectory(dir=work) as temp:
                    part = Path(temp)
                    assets = part / "assets"
                    assets.mkdir()
                    stream.seek(offset)
                    with tarfile.open(fileobj=stream, mode="r:") as archive:
                        selected, after = collect(archive, files, assets, args.mib << 20, args.limit)
                    if selected:
                        with mounted(assets):
                            compare(part, args.client, selected)
                    shutil.rmtree(assets)
                    (part/"next").write_text(json.dumps(after))
                    part.rename(batch)
                    completed += 1
            batches.append(batch)
            offset = json.loads((batch/"next").read_text())
    if not any((b/"answers").exists() for b in batches):
        raise ValueError("archive contains no listed packages")
    replay(work, batches, args.client, args.batches)


if __name__ == "__main__":
    main()

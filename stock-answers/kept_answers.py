"""What ARK's own interpreter did with every script, kept from one whole run to the next (.github/workflows/scripts.yml).

ARK's half of a comparison takes most of the time and changes only when a script does. So it is asked once and kept, in
sixteen shelves of classes, with the hash of the files the class is made of. It is asked again when one of those files
changes or the program that asks changes. Our half runs over all scripts when the interpreter, CLI, workspace or compiler
pins change, over only the packages asked when none did, and over all of it once a night.

  plan <folder> <verdicts> <index> <manifest> <mods> [all]        which scripts to ask, in parts: `list.tsv`, `ask.tsv`, `parts`
  reach <folder> <verdicts> <since> [all]                         which classes our interpreter must run on: `reach.txt`
  touch <shelf> <folder>                                          `skip`, `read` or `write` for one shelf
  shelve <shelf> <folder> <kept> <run_out> <need_out> <new…>      updated shelf on stdout (when writing), reachable classes in `run_out`,
                                                                  needed Steam paths in `need_out`, and `index-<shelf>.tsv` beside it
  missing <content> <run…>                                        absent packages needed to replay a saved question stream
  merge <folder> <last_verdicts> <out_verdicts> <fresh…>          merges fresh verdicts over last run's, requiring fresh results for
                                                                  requested keys and dropping unlisted scripts
"""
import collections
import fileinput
import gzip
import hashlib
import math
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).parent
ROOT = HERE.parent
LIST = ROOT / "ark-server-list/scripts.tsv"
CLIENT_LIST = ROOT / "ark-client-list/scripts.tsv"
# What a player's own game runs too: the blueprints of moving bodies, whose scripts say what their nodes show.
SEEN = ROOT / "ark-client-list/stock.tsv"
SHELVES, WORKSHOP = 16, 2  # the last two hold what comes from the Steam Workshop, so only one machine fetches that
A_PART, MOST_PARTS = 400, 20
WHOLE = "*"  # a moving body's blueprint is asked by what it carries, all of it at once
OF_A_SCRIPT = {"script", "run", "did", "gave", "asked", "closed", "stop", "blocked"}

def _read_list(path, part=""):
    out = {}
    # Skip unselected packages before parsing their individual function rows.
    for group in ("\n" + path.read_text(encoding="utf-8")).split("\n@")[1:]:
        header, _, body = group.partition("\n")
        package, native, _ = header.split("\t")
        if part in package:
            out.setdefault((package, native), []).extend(
                line.partition("\t")[0] for line in body.splitlines() if not line.startswith(("#", "-")))
    return out


def _moving(part=""):
    # The stock list includes every native function. Only read animation blueprint rows.
    rows = SEEN.read_bytes()
    moving = set()
    for match in re.finditer(b"AnimBlueprintGeneratedClass", rows):
        start = rows.rfind(b"\n", 0, match.start()) + 1
        if rows.startswith(b"moving picture\t/", start):
            end = rows.find(b"\n", match.end())
            line = rows[start:end if end >= 0 else None].decode().rstrip("\r")
            package = line.split("\t")[1].partition(" (")[0]
            if part in package:
                moving.add(package)
    return moving


def script_inventory(part=""):
    """Union of the two script lists and the client-only calls, in one pass."""
    moving = _moving(part)
    out = {of: scripts for of, scripts in _read_list(LIST, part).items() if of[0] not in moving}
    server = {(pkg, s) for (pkg, _), scripts in out.items() for s in scripts}
    only = set()
    if CLIENT_LIST.exists():
        for of, scripts in _read_list(CLIENT_LIST, part).items():
            if of[0] in moving:
                continue
            cur = out.setdefault(of, [])
            seen = set(cur)
            for s in scripts:
                if (of[0], s) not in server:
                    only.add((of[0], s))
                if s not in seen:
                    seen.add(s)
                    cur.append(s)
    for package in moving:
        out[(package, "")] = None
    return out, only


def client_only_set():
    return script_inventory()[1]


def scripts_by_class():
    return script_inventory()[0]


def asker():
    """The program that asks ARK's side: `script_questions.py` and every file here it is made of, but this one."""
    needs, waiting = {}, ["script_questions"]
    while waiting:
        name = waiting.pop()
        if name in needs or name == Path(__file__).stem or not (HERE / f"{name}.py").exists():
            continue
        needs[name] = (HERE / f"{name}.py").read_bytes()
        waiting += re.findall(r"^\s*(?:from|import) (\w+)", needs[name].decode(), re.M)
    return hashlib.sha256(b"".join(needs[name] for name in sorted(needs))).hexdigest()[:16]


class Files:
    """ARK's files by the hashes Steam lists, and the mods by the version of each that Steam has now."""

    def __init__(self, manifest, mods):
        listed = Path(manifest).read_text(encoding="utf-8")
        # Its own program answers for every script, so another version of it is asked everything.
        self.program = re.search(r"([0-9a-f]{40})\s+\S+\s+ShooterGame/Binaries/Linux/ShooterGameServer\s*$", listed, re.M)[1]
        self.of = {}
        self.paths = {}
        for line in listed.splitlines():
            m = re.match(r"\s*\d+\s+\d+\s+([0-9a-f]{40})\s+\S+\s+(ShooterGame/Content/(.+)\.(?:uasset|umap))\s*$", line)
            if m:
                low = m[3].lower()
                self.of[low] = m[1]
                self.paths[low] = m[2]
        if len(self.of) < 10000:
            raise SystemExit(f"{manifest} lists {len(self.of)} files: that is not all of ARK")
        self.mods = Path(mods).read_text(encoding="utf-8").strip()

    def hash(self, package):
        return self.of.get(package.removeprefix("/Game/").lower())

    def steam_path(self, package):
        return self.paths.get(package.removeprefix("/Game/").lower())

    def key(self, chain):
        """What a class and its parents are made of."""
        return hashlib.sha256("|".join([self.program, *(self.hash(p) or f"{p} {self.mods}" for p in chain)]).encode()).hexdigest()[:16]

    def shelf(self, package):
        n = int(hashlib.sha256(package.encode()).hexdigest()[:8], 16)
        return n % (SHELVES - WORKSHOP) if self.hash(package) else SHELVES - WORKSHOP + n % WORKSHOP


def rows(path):
    if not path or not Path(path).exists():
        return []
    with open(path, encoding="utf-8") as f:
        return [line.rstrip("\n").split("\t") for line in f if line.strip()]


def plan(folder, verdicts, index, manifest, mods, everything):
    files, now, folder = Files(manifest, mods), asker(), Path(folder)
    classes, client_only = script_inventory()
    kept = collections.defaultdict(dict)
    for package, script, chain, key, by in rows(index):
        # A cached ARK shelf is only reusable when the same asker made it: a changed asker can ask more or different inputs.
        kept[package][script] = key == files.key(chain.split("|")) and by == now
    listed, ask = [], []
    for (package, _), scripts in sorted(classes.items(), key=lambda x: (files.shelf(x[0][0]), x[0][0])):
        listed += [(package, s) for s in ([WHOLE] if scripts is None else scripts)]
        had = {} if everything else kept[package]
        lacks = [WHOLE] * (not had or not all(had.values())) if scripts is None else [s for s in scripts if not had.get(s)]
        if lacks:
            # A moving body carries about twenty.
            ask.append((package, lacks, 5 + (20 if scripts is None else len(lacks))))
    cost = sum(c for *_, c in ask)
    parts = min(MOST_PARTS, math.ceil(cost / A_PART))
    folder.mkdir(parents=True, exist_ok=True)
    so_far = 0
    with open(folder / "ask.tsv", "w", encoding="utf-8") as f:
        for package, lacks, c in ask:
            part = min(parts - 1, so_far * parts // cost)
            so_far += c
            f.writelines(f"{part}\t{package}\t{s}\n" for s in lacks)
    (folder / "list.tsv").write_text("".join(f"{p}\t{s}\n" for p, s in listed), encoding="utf-8")
    (folder / "client-list.tsv").write_text("".join(f"{p}\t{s}\n" for p, s in listed if (p, s) in client_only), encoding="utf-8")
    (folder / "parts").write_text(str(list(range(parts))), encoding="utf-8")
    asked = sum(len(lacks) for _, lacks, _ in ask)
    print(f"{asked} of {len(listed)} to ask of ARK's own interpreter, in {parts} parts")


# Everything that changes what our interpreter answers: the VM and core it is built from, its production CLI,
# the workspace and compiler pins. Any change re-runs every script; safe incremental reuse is only skipping that
# run when none of these changed.
INTERPRETER_PATHS = (
    "blood-ark-bpvm",
    "blood-ark-core",
    "bin/blood-ark-bpvm",
    "workspace.blood",
    "package.lock",
    ".github/actions/setup-blood/action.yml",
    ".github/workflows/scripts.yml",
    "tools/blood-path.sh",
    "tools/script-answers.sh",
)


def changed_since(since):
    """Interpreter, CLI, workspace or compiler-pin files changed since `since`, or None if `git` cannot tell."""
    if not since:
        return None
    r = subprocess.run(
        ["git", "diff", "--name-only", since, "HEAD", "--", *INTERPRETER_PATHS],
        cwd=ROOT, capture_output=True, text=True,
    )
    if r.returncode != 0:
        return None
    return [p for p in r.stdout.splitlines() if not p.endswith("_tests.blood")]


def reach(folder, verdicts, since, everything):
    """Writes `reach.txt` saying which classes our interpreter must run on: `all` or `ask`."""
    folder = Path(folder)
    if everything or not since or not verdicts or not Path(verdicts).exists() or Path(verdicts).stat().st_size == 0:
        mode = "all"
    else:
        changed = changed_since(since)
        mode = "ask" if changed == [] else "all"
    (folder / "reach.txt").write_text(mode + "\n", encoding="utf-8")
    print(f"our half: {mode}")


def reach_mode(folder):
    """The mode written to `reach.txt`: only an explicit `ask` may reuse other scripts' last answers."""
    path = Path(folder) / "reach.txt"
    if not path.exists():
        return "all"
    return "ask" if path.read_text(encoding="utf-8").strip().split("\t", 1)[0] == "ask" else "all"


def classes(path):
    """Each class of a file of answers: its first line, and the lines about it."""
    head, lines = None, []
    with (gzip.open if str(path).endswith(".gz") else open)(path, "rt", encoding="utf-8", newline="\n") as f:
        for line in f:
            if line.startswith("package\t"):
                if head:
                    yield head, lines
                head, lines = line.rstrip("\n").split("\t"), []
            lines.append(line)
    if head:
        yield head, lines


def told_of(lines):
    return [line.rstrip("\n").split("\t")[1] for line in lines if line.startswith("script\t")]


def shelf_parts(shelf, folder, files):
    return {part for part, package, _ in rows(Path(folder) / "ask.tsv") if files.shelf(package) == shelf}


def touch(shelf, folder):
    """Whether `shelf` needs `write` (new ARK answers or re-asked scripts to purge), `read` (filter for our half), or `skip`."""
    folder = Path(folder)
    files = Files(folder / "manifest.txt", folder / "mods.txt")
    parts = shelf_parts(shelf, folder, files)
    if parts or any(Path(p).name.split("-")[1] in parts for p in folder.glob("part-*.gz")):
        print("write")
        return
    print("skip" if reach_mode(folder) == "ask" else "read")


def packages_in(lines):
    """Every `/Game/...` package our interpreter reads from disk for one class block."""
    pkgs = set()
    for line in lines:
        if not line.startswith(("package\t", "makes\t", "object\t", "animation\t", "line\t")):
            continue
        c = line.rstrip("\n").split("\t")
        if c[0] == "package" and len(c) >= 4:
            pkgs.update(p for p in c[3].split("|") if p.startswith("/Game/"))
        elif c[0] == "makes" and len(c) >= 2:
            pkgs.update(p for p in c[1].split("|") if p.startswith("/Game/"))
        elif c[0] == "object" and len(c) >= 3:
            if len(c) >= 4 and c[3]:
                pkgs.update(p for p in c[3].split("|") if p.startswith("/Game/"))
            # Every `/Game/...` asset row is file-backed for our interpreter, whatever its class.
            if c[1].startswith("asset /Game/"):
                pkgs.add(c[1][6:].split(".")[0])
        elif c[0] == "animation" and len(c) >= 2:
            pkg = c[1].split(".")[0]
            if pkg.startswith("/Game/"):
                pkgs.add(pkg)
        elif c[0] == "line" and len(c) >= 2:
            pkgs.update(p for p in c[1].split("|") if p.startswith("/Game/"))
    return pkgs


def missing_packages(content, lines):
    """Resolve recorded dependencies as ScriptShelf does, including Workshop mount points."""
    content = Path(content)
    mods = content / "Mods"
    mounts = [p for p in mods.iterdir() if p.is_dir()] if mods.is_dir() else []

    def present(path):
        return any(Path(f"{path}{ext}").is_file() for ext in (".uasset", ".umap"))

    for package in sorted(packages_in(lines)):
        rel = package.removeprefix("/Game/")
        if not rel or any(part in ("", ".", "..") for part in rel.split("/")) or "\\" in rel:
            raise SystemExit(f"stock-answers: invalid replay package {package!r}")
        if present(content / rel):
            continue
        if rel.startswith("Mods/") and rel.count("/") >= 2:
            tail = rel.split("/", 2)[2]
            if any(present(root / tail) for root in mounts):
                continue
        yield rel


def shelve(shelf, folder, kept, run_out, need_out, new):
    """What was kept of every script still listed whose files are the same and that was not asked again, then what is new.
    Writes reachable classes to `run_out` and the Steam paths they need to `need_out`."""
    folder, now = Path(folder), asker()
    files = Files(folder / "manifest.txt", folder / "mods.txt")
    listed = {(p, s) for p, s in rows(folder / "list.tsv")}
    was = {(r[0], r[1]): r for r in rows(folder / "index.tsv")}
    asked_rows = rows(folder / "ask.tsv")
    parts = shelf_parts(shelf, folder, files)
    asked_for_shelf = {(package, s) for _, package, s in asked_rows if files.shelf(package) == shelf}
    new = [path for path in new if Path(path).name.split("-")[1] in parts]  # part-<part>-<core>.gz
    writing = bool(new) or bool(asked_for_shelf) or not (Path(kept).exists() and Path(kept).stat().st_size > 0)

    mode = reach_mode(folder)
    asked_pkgs = {package for _, package, _ in asked_rows}

    def fresh():
        return ((head, lines) for path in new for head, lines in classes(path) if files.shelf(head[1]) == shelf)

    def name(package, script):
        return package, WHOLE if (package, WHOLE) in listed else script

    def is_reachable(package):
        return mode != "ask" or package in asked_pkgs

    # Never carry forward old shelf rows for scripts that were re-asked (even if their ask part failed or returned 0 rows).
    reasked = {name(package, s) for package, s in asked_for_shelf}
    again = reasked | {name(head[1], s) for head, lines in fresh() for s in (told_of(lines) or [WHOLE])}
    needed_pkgs = set()
    with open(folder / f"index-{shelf}.tsv", "w", encoding="utf-8") as index, open(run_out, "w", encoding="utf-8") as run_f:
        for head, lines in classes(kept):
            package, key = head[1], files.key(head[3].split("|"))
            told = told_of(lines)
            if not told and (package, WHOLE) in listed:
                if (package, WHOLE) in again or (package, WHOLE) not in was or was[package, WHOLE][3] != key:
                    continue
                kept_lines = lines
                index.write("\t".join(was[package, WHOLE]) + "\n")
            else:
                stays = {s for s in told if name(package, s) in listed and name(package, s) not in again and (package, s) in was and was[package, s][3] == key}
                if not stays:
                    continue
                this = None
                kept_lines = []
                for line in lines:
                    kind = line.partition("\t")[0]
                    if kind == "script":
                        this = line.rstrip("\n").split("\t")[1]
                    if kind not in OF_A_SCRIPT or this in stays:
                        kept_lines.append(line)
                index.writelines("\t".join(was[package, s]) + "\n" for s in told if s in stays)
            if writing:
                sys.stdout.writelines(kept_lines)
            if is_reachable(package):
                run_f.writelines(kept_lines)
                needed_pkgs.update(packages_in(kept_lines))
        for head, lines in fresh():
            package, key = head[1], files.key(head[3].split("|"))
            if writing:
                sys.stdout.writelines(lines)
            if is_reachable(package):
                run_f.writelines(lines)
                needed_pkgs.update(packages_in(lines))
            told = told_of(lines)
            if told:
                index.writelines(f"{package}\t{s}\t{head[3]}\t{key}\t{now}\n" for s in told)
            elif (package, WHOLE) in listed:
                index.write(f"{package}\t{WHOLE}\t{head[3]}\t{key}\t{now}\n")

    with open(need_out, "w", encoding="utf-8") as nf:
        mods_needed = False
        for pkg in sorted(needed_pkgs):
            sp = files.steam_path(pkg)
            if sp:
                nf.write(sp + "\n")
            elif pkg.startswith("/Game/Mods/"):
                mods_needed = True
        if mods_needed:
            nf.write("MODS\n")


def write_index(folder):
    """Updates `index.tsv` by replacing entries for shelves that ran `shelve` and keeping skipped shelves as-is."""
    folder = Path(folder)
    updated_shelves = {}
    for idx_path in sorted(folder.glob("index-*.tsv")):
        shelf_num = int(idx_path.stem.split("-")[1])
        updated_shelves[shelf_num] = idx_path.read_text(encoding="utf-8")
        idx_path.unlink()
    if updated_shelves:
        files = Files(folder / "manifest.txt", folder / "mods.txt")
        kept_lines = []
        if (folder / "index.tsv").exists():
            for line in (folder / "index.tsv").read_text(encoding="utf-8").splitlines(True):
                if not line.strip():
                    continue
                pkg = line.split("\t", 1)[0]
                if files.shelf(pkg) not in updated_shelves:
                    kept_lines.append(line)
        for shelf_num in sorted(updated_shelves):
            kept_lines.append(updated_shelves[shelf_num])
        (folder / "index.tsv").write_text("".join(kept_lines), encoding="utf-8")


def _verdict_lines(path):
    if not path or not Path(path).exists():
        return []
    with open(path, encoding="utf-8") as f:
        return [line if line.endswith("\n") else line + "\n" for line in f if line.strip()]


SCRIPT_STATES = {"exact", "partly", "differs", "missing", "unasked", "carries"}


def _is_count(text):
    return re.fullmatch(r"[0-9]+", text) is not None


def _verdict_problem(fields):
    if len(fields) != 8:
        return f"has {len(fields)} columns, expected 8"
    package, script, state = fields[0], fields[1], fields[2]
    if not package:
        return "has no package"
    if state not in SCRIPT_STATES:
        return f"has invalid state {state!r}"
    if state == "carries":
        if script:
            return "has a carries row with a script name"
        if not _is_count(fields[3]):
            return f"has an invalid count {fields[3]!r}"
        if fields[4] or fields[5]:
            return "has carries step or run counts"
        return None
    if not script:
        return "has no script name"
    for index, label in ((3, "asked"), (4, "need"), (5, "runs")):
        if not _is_count(fields[index]):
            return f"has an invalid {label} count {fields[index]!r}"
    asked, need, runs = int(fields[3]), int(fields[4]), int(fields[5])
    if asked > need:
        return f"has mismatched steps {asked} > {need}"
    if state == "exact":
        if asked != need:
            return f"is exact with mismatched steps {asked} != {need}"
        if asked == 0 or runs == 0:
            return "is exact with no probes"
    return None


def _validated_verdicts(path, what):
    rows = []
    seen = {}
    for line in _verdict_lines(path):
        fields = line.rstrip("\n").split("\t")
        problem = _verdict_problem(fields)
        if problem:
            raise SystemExit(f"stock-answers: {what} {path} has an invalid verdict row {line.strip()!r}: {problem}")
        key = (fields[0], fields[1])
        earlier = seen.get(key)
        if earlier is not None:
            if earlier != line:
                raise SystemExit(f"stock-answers: {what} {path} has a conflicting duplicate key {key[0]}\t{key[1]}")
            continue
        seen[key] = line
        rows.append((key, line, fields))
    return rows


def merge(folder, last_verdicts, out_verdicts, fresh_paths, client_last=None, client_out=None):
    """Merges fresh verdicts over `last_verdicts` (and `client_last`), keeping only entries still in `list.tsv`,
    requiring complete fresh results for every requested key, dropping stale verdicts for re-asked scripts/packages,
    splitting client-only scripts into `client_out` when requested, and updating `index.tsv`."""
    folder = Path(folder)
    listed = {(p, s) for p, s in rows(folder / "list.tsv")}
    client_listed = {(p, s) for p, s in rows(folder / "client-list.tsv")}
    moving = {p for p, s in listed if s == WHOLE}
    normal_listed = {(p, s) for p, s in listed if s != WHOLE}
    if client_out and not (folder / "client-list.tsv").is_file():
        raise SystemExit("stock-answers: missing client-list.tsv")
    if not listed or not client_listed <= normal_listed:
        raise SystemExit("stock-answers: empty script inventory or invalid client subset")
    # shelve runs every script in each requested package, including unchanged siblings.
    requested = {p for p, _ in listed}
    if reach_mode(folder) == "ask":
        if not (folder / "ask.tsv").is_file():
            raise SystemExit("stock-answers: missing ask.tsv for incremental comparison")
        requested = {p for _, p, _ in rows(folder / "ask.tsv")}

    by_key = {}
    for prev, what in ((last_verdicts, "previous verdicts"), (client_last, "client verdicts")):
        for key, line, _ in _validated_verdicts(prev, what):
            package = key[0]
            if package not in requested and (key in normal_listed or package in moving):
                by_key[key] = line

    # These files are shards of one comparison. Only the previous side-specific
    # inputs above have override semantics. A shard cannot supersede a peer.
    for path in fresh_paths:
        for key, line, _ in _validated_verdicts(path, "fresh verdicts"):
            package, script = key
            if package not in requested or (key not in normal_listed and package not in moving):
                raise SystemExit(f"stock-answers: unexpected fresh verdict in {path}: {package}\t{script}")
            if by_key.setdefault(key, line) != line:
                raise SystemExit(f"stock-answers: conflicting duplicate key across shards: {package}\t{script}")

    # Check the entire publication, including unchanged evidence from both sides.
    problems = [f"{p}\t{s}" for p, s in sorted(normal_listed - by_key.keys())]
    indexed = collections.defaultdict(set)
    if moving:
        # Counts alone cannot detect substitutions behind a wildcard. The stock
        # index records the actual names or a '*' marker for an empty class.
        for package, script, *_ in rows(folder / "index.tsv"):
            if package in moving:
                indexed[package].add(script)
    carried = collections.defaultdict(set)
    for package, script in by_key:
        if package in moving and script:
            carried[package].add(script)
    for package in sorted(moving):
        carry = by_key.get((package, ""))
        if not carry:
            problems.append(f"{package}\t{WHOLE}")
            continue
        expected = int(carry.split("\t")[3])
        got = len(carried[package])
        if got != expected:
            problems.append(f"{package}\t{WHOLE} (expected {expected} script verdicts, got {got})")
        elif indexed[package] != (carried[package] or {WHOLE}):
            problems.append(f"{package}\t{WHOLE} (script names disagree with stock index)")
    if problems:
        shown = ", ".join(problems[:20]) + (f" (+{len(problems) - 20} more)" if len(problems) > 20 else "")
        raise SystemExit(f"stock-answers: incomplete script verdicts: {shown}")

    server_keys = sorted(k for k in by_key if k not in client_listed)
    Path(out_verdicts).write_text("".join(by_key[k] for k in server_keys), encoding="utf-8")
    if client_out:
        client_keys = sorted(k for k in by_key if k in client_listed)
        Path(client_out).parent.mkdir(parents=True, exist_ok=True)
        Path(client_out).write_text("".join(by_key[k] for k in client_keys), encoding="utf-8")
    write_index(folder)


if __name__ == "__main__":
    cmd = sys.argv[1]
    if cmd == "plan":
        plan(*sys.argv[2:7], everything=sys.argv[7:] == ["all"])
    elif cmd == "reach":
        reach(sys.argv[2], sys.argv[3], sys.argv[4], everything=sys.argv[5:] == ["all"])
    elif cmd == "touch":
        touch(int(sys.argv[2]), sys.argv[3])
    elif cmd == "missing":
        with fileinput.input(files=sys.argv[3:], encoding="utf-8") as run:
            for package in missing_packages(sys.argv[2], run):
                print(package)
    elif cmd == "shelve":
        shelve(int(sys.argv[2]), sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6], sys.argv[7:])
    elif cmd == "index":
        write_index(sys.argv[2])
    elif cmd == "merge":
        merge(sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[7:], client_last=sys.argv[5], client_out=sys.argv[6])
    else:
        raise SystemExit(f"unknown command: {cmd}")

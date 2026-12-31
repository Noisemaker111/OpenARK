#!/usr/bin/env python3
"""Content-hashed per-file verdict cache and size-balanced shard planner for stock-answers and client-answers."""
import hashlib
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

INDEX_VERSION = 2

CLIENT_STEAM_GROUPS = {
    "effects": {"effects.tsv", "drawn.tsv", "steps.tsv"},
    "materials": {"materials.tsv"},
    "meshes": {"meshes.tsv", "skinned_meshes.tsv", "destructible_meshes.tsv"},
    "poses": {"poses.tsv", "slots.tsv", "spaces.tsv", "graphs.tsv", "graph_nodes.tsv"},
    "screens": {"screens.tsv", "changes.tsv", "mouse.tsv", "keys.tsv", "movie_scenes.tsv"},
}
GENERATED_OUTPUTS = {
    "stock-answers/verdicts.tsv", "stock-answers/verdicts-by-subject.tsv",
    "stock-answers/verdicts-by-value.tsv", "stock-answers/replication-verdicts.tsv",
    "stock-answers/script-verdicts.tsv", "stock-answers/script-starts.tsv",
    "client-answers/verdicts.tsv", "client-answers/script-verdicts.tsv",
    "client-answers/script-starts.tsv",
}


def client_inputs(path: Path) -> set[str]:
    """Mirror compare_every's per-header branches. A sheet may use both."""
    kinds = set()
    with path.open("rb") as lines:
        for line in lines:
            if line.startswith(b"# "):
                function, inputs, _ = line.split(b"\t", 2)
                kinds.add("frame" if inputs == b"frame..." else "ordinary")
                if function.startswith(b"# TShaderMap<FGlobalShaderType>::GetShader<"):
                    kinds.add("shader")
    return kinds


def tsv_needs_server_content(path: Path) -> bool:
    if path.name in ("class_queries.tsv", "lifetime.tsv"):
        return True
    try:
        with path.open("rb") as f:
            while True:
                chunk = f.read(1 << 20)
                if not chunk:
                    return False
                if b"/Game/" in chunk:
                    return True
    except OSError:
        return True


def git_blob_hashes(answers_dir: Path) -> dict[str, str]:
    """Fast content hashes from git index/HEAD; falls back to sha256 for dirty or non-git files."""
    hashes: dict[str, str] = {}
    try:
        rel = answers_dir.as_posix()
        out = subprocess.check_output(
            ["git", "ls-tree", "HEAD", f"{rel}/"],
            text=True,
            stderr=subprocess.DEVNULL,
        )
        dirty = set(
            subprocess.check_output(
                ["git", "status", "--porcelain", "--", rel],
                text=True,
                stderr=subprocess.DEVNULL,
            ).splitlines()
        )
        dirty_names = {os.path.basename(line[3:].strip().strip('"')) for line in dirty if len(line) > 3}
        for line in out.splitlines():
            parts = line.split("\t", 1)
            if len(parts) != 2:
                continue
            meta = parts[0].split()
            name = os.path.basename(parts[1])
            if name.endswith(".tsv") and name not in dirty_names and len(meta) >= 3:
                hashes[name] = "git:" + meta[2]
    except Exception:
        pass
    for p in sorted(answers_dir.glob("*.tsv")):
        if p.name not in hashes:
            h = hashlib.sha256()
            with p.open("rb") as f:
                for chunk in iter(lambda: f.read(1 << 20), b""):
                    h.update(chunk)
            hashes[p.name] = "sha256:" + h.hexdigest()
    return hashes


def changed_files_since(prev_commit: str) -> list[str] | None:
    if not prev_commit:
        return None
    try:
        out = subprocess.check_output(
            ["git", "diff", "--name-only", prev_commit, "HEAD"],
            text=True,
            stderr=subprocess.DEVNULL,
        )
        files = [line.strip() for line in out.splitlines() if line.strip()]
    except Exception:
        return None
    # A local cached run can be on a dirty checkout whose HEAD is still prev_commit;
    # include tracked edits and new files relative to HEAD as well.
    for args in (
        ["git", "diff", "--name-only", "HEAD"],
        ["git", "ls-files", "--others", "--exclude-standard"],
    ):
        try:
            out = subprocess.check_output(args, text=True, stderr=subprocess.DEVNULL)
            files.extend(line.strip() for line in out.splitlines() if line.strip())
        except Exception:
            pass
    return sorted(set(files))


def head_commit() -> str:
    try:
        return subprocess.check_output(["git", "rev-parse", "HEAD"], text=True, stderr=subprocess.DEVNULL).strip()
    except Exception:
        return ""


def _file_digest(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return "sha256:" + h.hexdigest()


def result_suffixes(side: str) -> tuple[str, ...]:
    return ("verdicts", "subjects", "values") if side == "server" else ("verdicts",)


def result_path(files_dir: Path, fname: str, suffix: str) -> Path:
    return files_dir / f"{fname}.{suffix}.tsv"


def result_integrity(side: str, files_dir: Path, fname: str) -> dict[str, str] | None:
    """Digests of every output file one answer sheet's shard must leave behind."""
    digests = {}
    for suffix in result_suffixes(side):
        path = result_path(files_dir, fname, suffix)
        if not path.is_file():
            return None
        try:
            digests[suffix] = _file_digest(path)
        except OSError:
            return None
    return digests


def _git_bytes(*args: str) -> bytes | None:
    try:
        return subprocess.check_output(["git", *args], stderr=subprocess.DEVNULL)
    except Exception:
        return None


def git_toplevel() -> Path | None:
    out = _git_bytes("rev-parse", "--show-toplevel")
    if out is None:
        return None
    path = out.decode("utf-8", "surrogateescape").strip()
    return Path(path) if path else None


def current_provenance() -> dict | None:
    """Reproducible source state: HEAD plus content digests of every tracked edit or untracked file."""
    top = git_toplevel()
    if top is None:
        return None
    commit_out = _git_bytes("-C", str(top), "rev-parse", "HEAD")
    if commit_out is None:
        return None
    commit = commit_out.decode("utf-8", "surrogateescape").strip()
    if not commit:
        return None
    paths: set[str] = set()
    for args in (
        ("-C", str(top), "diff", "--name-only", "-z", "--no-renames", "HEAD"),
        ("-C", str(top), "ls-files", "--others", "--exclude-standard", "-z"),
    ):
        out = _git_bytes(*args)
        if out is None:
            return None
        paths.update(p for p in out.decode("utf-8", "surrogateescape").split("\0") if p)
    dirty = {}
    for rel in sorted(paths):
        try:
            dirty[rel] = _file_digest(top / rel)
        except FileNotFoundError:
            dirty[rel] = "deleted"
        except OSError:
            dirty[rel] = "unreadable"
    return {"commit": commit, "dirty": dirty}


def effective_changed_paths(old: object, new: object) -> list[str] | None:
    """Every path whose content differs between two saved provenance states, or None if that cannot be proved."""
    if not isinstance(old, dict) or not isinstance(new, dict):
        return None
    old_commit, new_commit = old.get("commit"), new.get("commit")
    old_dirty, new_dirty = old.get("dirty"), new.get("dirty")
    if not isinstance(old_commit, str) or not isinstance(new_commit, str) or not old_commit or not new_commit:
        return None
    if not isinstance(old_dirty, dict) or not isinstance(new_dirty, dict):
        return None
    changed: set[str] = set()
    if old_commit != new_commit:
        top = git_toplevel()
        if top is None:
            return None
        out = _git_bytes("-C", str(top), "diff", "--name-only", "-z", "--no-renames", old_commit, new_commit)
        if out is None:
            return None
        changed.update(p for p in out.decode("utf-8", "surrogateescape").split("\0") if p)
    for path in set(old_dirty) | set(new_dirty):
        if old_dirty.get(path) != new_dirty.get(path):
            changed.add(path)
    return sorted(changed)


def atomic_write_text(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(text)
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def affected_by_diff(side: str, diff_files: list[str] | None, all_tsvs: list[Path]) -> set[str]:
    names = {p.name for p in all_tsvs}
    if diff_files is None:
        return set(names)
    affected: set[str] = set()
    inputs = None

    def sheets(kind: str) -> set[str]:
        nonlocal inputs
        if inputs is None:
            inputs = {p.name: client_inputs(p) for p in all_tsvs}
        return {name for name, kinds in inputs.items() if kind in kinds}

    for path in diff_files:
        if path in GENERATED_OUTPUTS:
            continue
        if path in ("workspace.blood", "package.lock", "tools/answer-cache.py", ".github/actions/setup-blood/action.yml", ".github/workflows/server-list.yml") or path.startswith(("blood-ark-core/", "blood-ark-bpvm/", "blood-ark-frame/", "blood-ark-client/mod-host/")):
            return set(names)
        if side == "client":
            if path in (
                "tools/client-answers.sh", "blood-ark-client/package.blood",
                "blood-ark-client/stock_answers.blood", "blood-ark-client/native_compare.blood",
                "blood-ark-client/stock_cli.blood",
                "blood-ark-client/shader_map.blood", "blood-ark-client/shader_types.blood",
                "blood-ark-client/stock_answers_shaders.blood",
            ):
                return set(names)
            if path.startswith("client-answers/answers/") and path.endswith(".tsv"):
                base = os.path.basename(path)
                if base in names:
                    affected.add(base)
            elif path.startswith("blood-ark-client/functions/"):
                # Every client sheet builds and runs against blood-ark-client/functions: frame
                # sheets call blood_ark_functions.answer directly, and ordinary answer paths
                # reach it through client modules such as umg_ui, day_cycle and anim_montage.
                affected.update(names)
            elif path.startswith("blood-ark-client/compare/") or path == "client-answers/private-calls.tsv":
                affected.update(sheets("frame"))
            elif path.startswith("blood-ark-client/compare-cli/"):
                continue  # Standalone CLI wrapper, not linked into blood-ark-client.
            elif path.startswith("blood-ark-client/"):
                affected.update(sheets("ordinary"))
            elif path.startswith("client-answers/"):
                if path == "client-answers/shader-map.tsv":
                    affected.update(sheets("shader"))
                elif path == "client-answers/shader-verdicts.tsv":
                    continue  # Read directly at merge.
                elif path == "client-answers/card-moves.tsv":
                    affected.update(CLIENT_STEAM_GROUPS["effects"] & names)
                elif path == "client-answers/material-parts.txt":
                    affected.update(CLIENT_STEAM_GROUPS["materials"] & names)
                elif path == "client-answers/mesh-shapes.tsv":
                    affected.update(CLIENT_STEAM_GROUPS["meshes"] & names)
                elif path == "client-answers/skeletons.txt":
                    affected.update(CLIENT_STEAM_GROUPS["poses"] & names)
                elif path == "client-answers/recording-samples.tsv":
                    affected.update({"recordings.tsv", "player_recordings.tsv", "player_opus_recordings.tsv"} & names)
                elif path.startswith("client-answers/setup/"):
                    return set(names)
            elif path.startswith(("ark-client-list/", "ark-server-list/")):
                continue  # Only affects `ark-client-list -- match`, not answer verdicts
        else:  # server
            if path.startswith("stock-answers/answers/") and path.endswith(".tsv"):
                base = os.path.basename(path)
                if base in names:
                    affected.add(base)
            elif path in ("tools/stock-answers.sh",) or path.startswith(("blood-ark-server/", "stock-answers/")):
                if path.startswith("stock-answers/") and path.endswith(".py"):
                    continue  # Python ask scripts don't change Blood comparison unless answers/*.tsv also changed
                return set(names)
            elif path.startswith(("ark-server-list/", "ark-client-list/")):
                continue
    return affected


def shard_by_size(files: list[Path], num_shards: int) -> list[list[str]]:
    if not files:
        return []
    n = max(1, min(num_shards, len(files)))
    sized = sorted(((p.stat().st_size, p.name) for p in files), reverse=True)
    loads = [0] * n
    buckets: list[list[str]] = [[] for _ in range(n)]
    for sz, name in sized:
        idx = min(range(n), key=lambda i: loads[i])
        buckets[idx].append(name)
        loads[idx] += sz
    return [b for b in buckets if b]


def cached_file_valid(side: str, files_dir: Path, fname: str, expected: object = None) -> bool:
    if expected is None:
        return all(result_path(files_dir, fname, suffix).is_file() for suffix in result_suffixes(side))
    if not isinstance(expected, dict) or set(expected) != set(result_suffixes(side)):
        return False
    return result_integrity(side, files_dir, fname) == expected


def sheet_has_header(path: Path) -> bool:
    try:
        with path.open("rb") as f:
            for line in f:
                if line.startswith(b"# "):
                    return True
    except OSError:
        return True
    return False


def cmd_plan(side: str, cache_dir: Path, prev_commit: str, num_shards: int, force_all: bool) -> int:
    answers_dir = Path("stock-answers/answers" if side == "server" else "client-answers/answers")
    all_tsvs = sorted(answers_dir.glob("*.tsv"))
    hashes = git_blob_hashes(answers_dir)

    index_path = cache_dir / "index.json"
    files_dir = cache_dir / "files"
    files_dir.mkdir(parents=True, exist_ok=True)

    prev_index: dict = {}
    if index_path.is_file():
        try:
            prev_index = json.loads(index_path.read_text(encoding="utf-8"))
        except Exception:
            prev_index = {}

    valid_prev = isinstance(prev_index, dict) and prev_index.get("version") == INDEX_VERSION and prev_index.get("side") == side
    prev_hashes: dict[str, str] = prev_index.get("files", {}) if valid_prev and isinstance(prev_index.get("files"), dict) else {}
    prev_provenance = prev_index.get("provenance") if valid_prev else None
    prev_results = prev_index.get("results", {}) if valid_prev and isinstance(prev_index.get("results"), dict) else {}
    provenance = current_provenance()

    if force_all or not prev_hashes:
        to_run = {p.name for p in all_tsvs}
        reason = "full sweep" if force_all else "cold cache"
    else:
        changed = effective_changed_paths(prev_provenance, provenance)
        if changed is None:
            to_run = {p.name for p in all_tsvs}
            reason = "full sweep (provenance unavailable)"
        else:
            to_run = affected_by_diff(side, changed, all_tsvs)
            for p in all_tsvs:
                if prev_hashes.get(p.name) != hashes.get(p.name) or not cached_file_valid(side, files_dir, p.name, prev_results.get(p.name)):
                    to_run.add(p.name)
            base = prev_provenance.get("commit", "") if isinstance(prev_provenance, dict) else ""
            if not base:
                base = prev_commit
            reason = f"incremental since {base[:9] or 'none'}"

    run_paths = [p for p in all_tsvs if p.name in to_run]
    shards = shard_by_size(run_paths, num_shards)

    need_steam: list[str] = []
    if side == "client":
        for group, members in CLIENT_STEAM_GROUPS.items():
            if to_run & members:
                need_steam.append(group)
    else:
        if any(tsv_needs_server_content(p) for p in run_paths):
            need_steam.append("server")

    plan = {
        "version": INDEX_VERSION,
        "side": side,
        "provenance": provenance,
        "files": hashes,
        "reason": reason,
        "total": len(all_tsvs),
        "run_count": len(run_paths),
        "cached_count": len(all_tsvs) - len(run_paths),
        "run": sorted(to_run),
        "need_steam": need_steam,
        "shards": shards,
    }
    atomic_write_text(cache_dir / "plan.json", json.dumps(plan, indent=2) + "\n")
    print(
        f"{side} answer plan ({reason}): run {len(run_paths)}/{len(all_tsvs)} files "
        f"({len(all_tsvs) - len(run_paths)} cached), {len(shards)} shards, "
        f"steam={','.join(need_steam) or 'none'}"
    )
    return 0


def cmd_merge(side: str, cache_dir: Path, answers_dir: Path) -> int:
    files_dir = cache_dir / "files"
    parent = answers_dir.parent
    all_tsvs = sorted(p.name for p in answers_dir.glob("*.tsv"))
    index_path = cache_dir / "index.json"

    result_digests: dict[str, dict[str, str]] = {}
    missing = []
    for fname in all_tsvs:
        digests = result_integrity(side, files_dir, fname)
        if digests is None:
            missing.append(fname)
        else:
            result_digests[fname] = digests
    if missing:
        print(f"error: missing cached per-file verdicts for {len(missing)} files: {missing[:5]}", file=sys.stderr)
        return 1
    empty_verdicts = [
        fname for fname in all_tsvs
        if sheet_has_header(answers_dir / fname) and (files_dir / f"{fname}.verdicts.tsv").stat().st_size == 0
    ]
    if empty_verdicts:
        print(f"error: empty cached per-file verdicts for sheets with functions: {empty_verdicts[:5]}", file=sys.stderr)
        return 1

    old_index: dict = {}
    if index_path.is_file():
        try:
            old_index = json.loads(index_path.read_text(encoding="utf-8"))
        except Exception:
            old_index = {}
    valid_old = isinstance(old_index, dict) and old_index.get("version") == INDEX_VERSION and old_index.get("side") == side
    old_results = old_index.get("results", {}) if valid_old and isinstance(old_index.get("results"), dict) else {}

    plan: dict = {}
    plan_path = cache_dir / "plan.json"
    if plan_path.is_file():
        try:
            plan = json.loads(plan_path.read_text(encoding="utf-8"))
        except Exception:
            plan = {}
    provenance = current_provenance()
    hashes = git_blob_hashes(answers_dir)
    recorded_provenance = provenance
    recorded_hashes = hashes
    if isinstance(plan, dict) and plan.get("version") == INDEX_VERSION and plan.get("side") == side:
        if provenance is not None and plan.get("provenance") == provenance and plan.get("files") == hashes:
            recorded_provenance = plan.get("provenance")
            recorded_hashes = plan.get("files")
            run = plan.get("run")
            if valid_old and old_results and isinstance(run, list):
                run_set = set(run)
                for fname in all_tsvs:
                    if fname not in run_set and not cached_file_valid(side, files_dir, fname, old_results.get(fname)):
                        print(f"error: cached per-file verdicts changed after plan for {fname}", file=sys.stderr)
                        return 1
        else:
            # A plan from another source state cannot vouch for these result files. Keep the
            # evidence untrusted so the next plan reruns instead of reusing it as clean.
            recorded_provenance = None

    verdict_chunks = ["function\tcolumn\tsame\tdiffer\tnot_asked\treason\tblocks_reached\tblocks_total\n"]
    try:
        for fname in all_tsvs:
            verdict_chunks.append((files_dir / f"{fname}.verdicts.tsv").read_text(encoding="utf-8"))
        if side == "client":
            shaders_kept = os.environ.get("SHADERS_KEPT", "")
            shaders_code = os.environ.get("SHADERS_CODE", "")
            if shaders_kept and os.path.isfile(shaders_kept):
                kept = Path(shaders_kept).read_text(encoding="utf-8")
                if kept.startswith(f"# {shaders_code}\n"):
                    verdict_chunks.append(kept)
        subject_chunks = ["subject\tfunction\tsame\tdiffer\tnot_asked\n"]
        value_chunks = ["subject\tvalue\tfunction\tsame\tdiffer\tnot_asked\n"]
        if side == "server":
            for fname in all_tsvs:
                subject_chunks.append((files_dir / f"{fname}.subjects.tsv").read_text(encoding="utf-8"))
                value_chunks.append((files_dir / f"{fname}.values.tsv").read_text(encoding="utf-8"))
    except (OSError, UnicodeError) as e:
        print(f"error: could not read cached per-file verdicts: {e}", file=sys.stderr)
        return 1

    atomic_write_text(parent / "verdicts.tsv", "".join(verdict_chunks))
    if side == "server":
        atomic_write_text(parent / "verdicts-by-subject.tsv", "".join(subject_chunks))
        atomic_write_text(parent / "verdicts-by-value.tsv", "".join(value_chunks))

    # Prune deleted .tsv files from cache
    valid_set = set(all_tsvs)
    for p in files_dir.glob("*.tsv"):
        base = p.name
        for suffix in (".verdicts.tsv", ".subjects.tsv", ".values.tsv"):
            if base.endswith(suffix):
                orig = base[: -len(suffix)]
                if orig not in valid_set:
                    p.unlink(missing_ok=True)
                break

    commit = recorded_provenance.get("commit", "") if isinstance(recorded_provenance, dict) else head_commit()
    index = {
        "version": INDEX_VERSION,
        "side": side,
        "commit": commit,
        "provenance": recorded_provenance,
        "files": recorded_hashes,
        "results": result_digests,
    }
    atomic_write_text(index_path, json.dumps(index, indent=2) + "\n")
    return 0

def main() -> int:
    if len(sys.argv) < 2:
        print("usage: answer-cache.py plan|merge ...", file=sys.stderr)
        return 2
    cmd = sys.argv[1]
    if cmd == "plan":
        side = sys.argv[2]
        cache_dir = Path(sys.argv[3])
        prev_commit = sys.argv[4] if len(sys.argv) > 4 else ""
        num_shards = int(sys.argv[5]) if len(sys.argv) > 5 else (os.cpu_count() or 4)
        force_all = len(sys.argv) > 6 and sys.argv[6] == "all"
        return cmd_plan(side, cache_dir, prev_commit, num_shards, force_all)
    if cmd == "merge":
        side = sys.argv[2]
        cache_dir = Path(sys.argv[3])
        answers_dir = Path(sys.argv[4])
        return cmd_merge(side, cache_dir, answers_dir)
    print(f"unknown command: {cmd}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())

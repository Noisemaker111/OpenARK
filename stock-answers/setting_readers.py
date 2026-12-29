"""Find setting inputs in translated server functions, by typed receiver and property."""
import argparse
import csv
import os
from collections import defaultdict
from pathlib import Path
from native_blood import Made, Reader, Program, ROOT, image, native_flow


def inputs(table):
    pairs = defaultdict(dict)
    present = set()
    with table.open() as source:
        for row in csv.DictReader(source, delimiter="\t"):
            key = row["setting"]
            if row["server"] not in ("present", "missing") or row["proof"] not in ("matched", "failed", "unasked", "switched"):
                raise ValueError("unknown setting state for " + key)
            if row["package"] in pairs[key]:
                raise ValueError("duplicate package for " + key)
            pairs[key][row["package"]] = row["native"], row["proof"]
            if row["server"] == "present":
                present.add(key)
    if not pairs:
        raise ValueError("empty setting input table")
    return pairs, present


def touched(fn, layouts, settings):
    """Use the named leaves needed in the emitted function, not every bit sharing a load."""
    if fn.m.building or not fn.m.sig.member:
        return set()
    owner = fn.m.kind
    fields = fn.touched.get("this", ())
    if not fields or owner.startswith("enum ") or not layouts.known(owner):
        return set()
    chain = [owner] + [base for off, base in layouts.of(owner)[2] if off == 0]
    result = set()
    for leaf in fields:
        if ("this", leaf) not in fn.m.reads:
            continue
        for path in leaf.paths:
            field = path.lstrip(".").partition(".")[0].partition("#")[0]
            for base in chain:
                key = base + "::" + field
                if key in settings:
                    result.add(key)
                    break
    return result


def candidates(program, settings, owners, inherited=()):
    classes = {key.partition("::")[0] for key in settings}.union(inherited)
    lines = (ROOT / "ark-server-list/functions.tsv").read_text().splitlines()
    listed = {line.partition("\t")[0] for line in lines if not line.startswith("#")}
    methods = {n for n in program.funcs if n.partition("::")[0] in classes}
    for name in sorted(listed | methods, key=program.order):
        if owners and name.partition("::")[0] not in owners:
            continue
        variants = program.variants(name)
        if len(variants) <= 1:
            yield name
        else:
            for i in range(len(variants)):
                yield f"{name}#{i+1}"


def scalar_query(program, key):
    """The receiver is the only input in the signature. Check effects after translation."""
    name, _, variant = key.partition("#")
    _, _, sig = program.body(name, int(variant) if variant else None)
    return sig.member and not sig.params and sig.result in ("bool", "float", "int")


def _eval_one(p, reader, made, settings, name, queries):
    """Evaluate one candidate function, returning `(kind, name, payload)` or `None`."""
    if not p.variants(name.partition("#")[0]):
        return ("stop", name, "no body in the server symbols")
    if queries:
        try:
            if not scalar_query(p, name):
                return None
        except image.Unanswered as e:
            return ("stop", name, str(e))
    fn = made.add(name)
    if fn is None:
        return ("stop", name, made.why[name])
    if queries and (fn.m.writes or fn.calls or len(fn.params) != 1 or reader.assumed):
        return None
    found = touched(fn, p.a.layouts, settings)
    return ("found", name, sorted(found)) if found else None


def _read_batch(p, reader, settings, names, queries):
    """Run candidate reading for a list of names using one Reader instance."""
    made = Made(reader)
    out = []
    for i, name in enumerate(names):
        if i and i % 200 == 0:
            # Free disassemblies between batches. The ranking needs only names.
            reader.bodies.clear()
            made = Made(reader)
        item = _eval_one(p, reader, made, settings, name, queries)
        if item is not None:
            out.append(item)
    return out


def worker_count(mem_gib=None):
    """Cap forked reader workers by CPU count and RAM (~3 GiB/worker) to avoid swap thrashing on 8 GiB boxes."""
    import os

    cpus = os.cpu_count() or 2
    if mem_gib is None:
        try:
            with open("/proc/meminfo") as f:
                for line in f:
                    if line.startswith("MemTotal:"):
                        mem_gib = int(line.split()[1]) // (1024 * 1024)
                        break
        except OSError:
            pass
    if mem_gib is not None:
        return max(1, min(4, cpus, max(1, mem_gib // 3)))
    return min(4, cpus)


def _parallel_read(p, reader, settings, names, queries):
    """Read candidates across forked workers with dynamic chunk scheduling.

    Each worker only returns compact `(kind, name, payload)` tuples instead of
    pickling full AST trees. Results are returned in exact original order.
    """
    import fcntl
    import gc
    import os
    import pickle
    import tempfile

    image.KEEP.mkdir(parents=True, exist_ok=True)
    native_flow()  # Build and bind once before forking the worker pool.
    gc.collect()
    gc.freeze()
    workers = worker_count()
    chunk = 16
    total = len(names)
    collected = []
    with tempfile.TemporaryDirectory(dir=image.KEEP) as tmp:
        tmp_path = Path(tmp)
        cursor_path = tmp_path / "cursor"
        cursor_path.write_text("0\n")
        parts = [tmp_path / f"part-{k}.pkl" for k in range(workers)]
        children = []
        for part in parts:
            if pid := os.fork():
                children.append(pid)
                continue
            try:
                gc.disable()
                made = Made(reader)
                seen = 0
                with cursor_path.open("r+") as cur, part.open("wb") as out:
                    dump = pickle.Pickler(out, protocol=5).dump
                    while True:
                        fcntl.flock(cur, fcntl.LOCK_EX)
                        cur.seek(0)
                        lo = int(cur.read().strip() or "0")
                        if lo >= total:
                            fcntl.flock(cur, fcntl.LOCK_UN)
                            break
                        hi = min(total, lo + chunk)
                        cur.seek(0)
                        cur.truncate()
                        cur.write(f"{hi}\n")
                        cur.flush()
                        fcntl.flock(cur, fcntl.LOCK_UN)
                        batch = []
                        for idx in range(lo, hi):
                            if seen and seen % 200 == 0:
                                reader.bodies.clear()
                                made = Made(reader)
                            seen += 1
                            item = _eval_one(p, reader, made, settings, names[idx], queries)
                            if item is not None:
                                batch.append((idx, *item))
                        if batch:
                            dump(batch)
                os._exit(0)
            except BaseException:
                import traceback
                traceback.print_exc()
                os._exit(1)
        statuses = [os.waitpid(pid, 0)[1] for pid in children]
        if any(statuses):
            raise SystemExit("reading setting candidates failed")
        for part in parts:
            with part.open("rb") as f:
                load = pickle.Unpickler(f).load
                while True:
                    try:
                        collected.extend(load())
                    except EOFError:
                        break
    collected.sort(key=lambda item: item[0])
    return [(kind, name, payload) for _, kind, name, payload in collected]


def readers(settings, owners, stops, queries=False, sites=None):
    p = Program(image.Ark())
    reader = Reader(p)
    if sites:
        with sites.open() as f:
            names = [r["function"] for r in csv.DictReader(f, delimiter="\t")
                     if not owners or r["function"].partition("::")[0] in owners]
        if not names or len(names) != len(set(names)):
            raise ValueError("empty or duplicate candidate functions")
    else:
        names = list(candidates(p, settings, owners))
    results = (_parallel_read(p, reader, settings, names, queries)
               if len(names) > 40 and hasattr(os, "fork") else _read_batch(p, reader, settings, names, queries))
    for kind, name, payload in results:
        if kind == "stop":
            print(name, payload, sep="\t", file=stops)
        else:
            yield name, set(payload)


def print_rank(found, pairs, present):
    ready = {k for k in present if all(status != "failed" for _, status in pairs[k].values())}
    rows = []
    for name, settings in found:
        classes = {pkg for k in settings for pkg in pairs[k]}
        rows.append((len(ready & settings), len(settings), len(classes), name, " ".join(sorted(settings))))
    print("present without failures\tsettings\tpackages\tfunction\tinputs")
    for row in sorted(rows, key=lambda r: (-r[0], -r[1], -r[2], r[3])):
        print(*row, sep="\t")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("table", type=Path)
    parser.add_argument("--owner", action="append")
    parser.add_argument("--sites", type=Path, help="translate the candidates from setting_sites.py")
    parser.add_argument("--queries", action="store_true", help="only scalar queries on the receiver without calls or writes")
    parser.add_argument("--why", type=Path, required=True)
    args = parser.parse_args()
    pairs, present = inputs(args.table)
    with args.why.open("w") as stops:
        print_rank(readers(pairs, args.owner, stops, args.queries, args.sites), pairs, present)


if __name__ == "__main__":
    main()

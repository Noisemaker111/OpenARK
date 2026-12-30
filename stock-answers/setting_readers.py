"""Find setting inputs in translated server functions, by typed receiver and property."""
import argparse
import csv
from collections import defaultdict
from pathlib import Path

import ark_image as image
from lifter_cli import ROOT, inspect_functions
from native_program import Program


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


def touched_from_row(row, layouts, settings):
    """Map `native-lifter inspect` read paths on `this` to setting keys."""
    owner = row.this_class
    if not owner or owner.startswith("enum ") or not layouts.known(owner):
        return set()
    chain = [owner] + [base for off, base in layouts.of(owner)[2] if off == 0]
    result = set()
    for path, _kind in row.reads:
        field = path.lstrip(".").partition(".")[0].partition("#")[0]
        for base in chain:
            key = base + "::" + field
            if key in settings:
                result.add(key)
                break
    return result


def touched(fn, layouts, settings):
    """Backward-compatible wrapper supporting both `InspectRow` and legacy `Function` objects."""
    if hasattr(fn, "reads") and hasattr(fn, "this_class"):
        return touched_from_row(fn, layouts, settings)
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


def readers(settings, owners, stops, queries=False, sites=None):
    p = Program(image.Ark())
    if sites:
        with sites.open() as f:
            names = [r["function"] for r in csv.DictReader(f, delimiter="\t")
                     if not owners or r["function"].partition("::")[0] in owners]
        if not names or len(names) != len(set(names)):
            raise ValueError("empty or duplicate candidate functions")
    else:
        names = list(candidates(p, settings, owners))
    inspected = inspect_functions(p, names)
    for name in names:
        row = inspected.get(name)
        if row is None:
            print(name, "no body in the server symbols", sep="\t", file=stops)
            continue
        if not row.ok:
            print(name, row.reason, sep="\t", file=stops)
            continue
        if queries and (row.write_count > 0 or row.calls or row.param_count != 0 or row.ret_kind not in ("bool", "f32", "i32")):
            continue
        found = touched_from_row(row, p.a.layouts, settings)
        if found:
            yield name, found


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

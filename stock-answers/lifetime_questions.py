"""Which handles change when a single cooked switch changes in GetLifetimeReplicatedProps?"""
from collections import defaultdict
from pathlib import Path

import cooked
from class_query_sheet import packages
from lifetime_classes import Lifetime, ROOT, classes
from replicated_values import Registry, Replication

KIND = "APrimalDinoCharacter"
METHOD = "class." + KIND + "::GetLifetimeReplicatedProps"


def handles(registry):
    """Expand a parent into its wire handles. Array elements have their own numbering."""
    layout = Replication(registry, KIND, None)
    a = registry.a
    out = []
    for parent in layout.parents:
        prop = a.get(parent, "FRepParentCmd", "Property")
        start = a.get(parent, "FRepParentCmd", "CmdStart")
        end = a.get(parent, "FRepParentCmd", "CmdEnd")
        if registry.kind(prop) == "ArrayProperty":
            end = start + 1
        out.append([a.get(cmd, "FRepLayoutCmd", "RelativeHandle") for cmd in layout.commands[start:end]])
    flat = [h for row in out for h in row]
    if flat != list(range(1, len(flat) + 1)) or not all(out):
        raise ValueError("incomplete or nested property layout")
    return out


def affected(wire, default, cooked_state, changed):
    """All entries added or removed by this setting, in wire order, for all three states."""
    before, after = dict(cooked_state), dict(changed)
    if any(before[i] != after[i] for i in before.keys() & after.keys()):
        raise ValueError("recipient condition changed on a retained field")
    effects = before.keys() ^ after.keys()
    for state in (dict(default), before, after):
        yield ",".join(str(h) for i in sorted(effects & state.keys()) for h in wire[i]) or "-"


def ask_class(registry, kind, pairs, wire, questions, observed):
    # The server's creature filter covers the base portion of each subclass.
    # Call that exact body, leaving the subclass's extra fields to its own layout.
    body = Lifetime(registry.a, kind, KIND)
    owners = {KIND} | {base for off, base in body.a.layouts.of(KIND)[2] if off == 0}
    keys = {key.split("::")[1]: key for key in pairs if key.split("::")[0] in owners}
    content = cooked.Cooked()
    ineffective = set()
    try:
        for path, props in classes(content, kind):
            current = body.load(props)
            for (name, sub), prop in props.items():
                if (name not in keys or path not in pairs[keys[name]] or name not in body.fields
                        or prop["type"] != "BoolProperty" or sub):
                    continue
                if body.fields[name] != body.a.layouts.field(KIND, name):
                    raise ValueError("shadowed field " + name)
                at, _, bit, _, _ = body.fields[name]
                if not any(p <= at + bit//8 < p+n for p, n in body.reads):
                    continue
                value = bool(prop["value"])
                if body.a.get(body.obj, KIND, name) != value:
                    raise ValueError("cooked switch did not reach the class: " + name)
                body.a.set(body.obj, KIND, name, not value)
                reads = body.reads.copy()
                changed = body.ask()
                if reads != body.reads:
                    # The changed branch may need overrides the cooked branch never consulted.
                    changed = body.load({**props, (name, sub): {**prop, "value": not value}})
                    if body.load(props) != current:
                        raise ValueError("unstable cooked class " + path)
                body.a.set(body.obj, KIND, name, value)
                results = list(affected(wire, body.native, current, changed))
                if current != changed:
                    observed.add(name)
                questions[name].append((path, int(value), "", results))
                if current == changed and (name, value) not in ineffective:
                    # A different cooked override can close the branch. Also isolate
                    # this very same tagged flag against that class's native defaults.
                    original = body.load({(name, sub): prop})
                    flipped = body.load({(name, sub): {**prop, "value": not value}})
                    if body.load(props) != current:
                        raise ValueError("did not restore " + path)
                    if original == flipped:
                        # Identical native class and input bit. This trial earns no credit.
                        ineffective.add((name, value))
                    else:
                        trial = list(affected(wire, body.native, original, flipped))
                        observed.add(name)
                        questions[name].append((path, int(value), " isolated", trial))
    finally:
        body.close()


def record():
    pairs = packages()
    registry = Registry()
    wire = handles(registry)
    questions = defaultdict(list)
    observed = set()
    kinds = {native for line in (ROOT / "ark-server-list/content.tsv").read_text().splitlines()
             if line.startswith("creature\t") for _, _, native, _, why, _ in [line.split("\t")] if not why}
    for kind in sorted(kinds):
        ask_class(registry, kind, pairs, wire, questions, observed)
    rows = []
    for name in sorted(observed):
        label = METHOD + "." + name
        rows.append(f"# {label}\tfield cooked_flag context...\tdefault cooked changed")
        for path, value, context, results in questions[name]:
            rows.append(f"{label}\t{path}\t{name} {value}{context}\t{' '.join(results)}")
            if results[1] != results[2]:
                rows.append(f"& {label}\t{path}\t{name}")
    if not rows:
        raise ValueError("no observed changes")
    print(len(observed), "switches,", sum(len(v) for v in questions.values()), "flips,",
          sum(row.startswith("& ") for row in rows), "changes")
    (Path(__file__).parent / "answers/lifetime.tsv").write_text("\n".join(rows) + "\n")


if __name__ == "__main__":
    record()

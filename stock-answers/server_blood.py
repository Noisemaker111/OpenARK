"""Run the shared machine-code reader across the server list. No answer sheet filters the list."""
import argparse
from collections import Counter, defaultdict
from itertools import groupby
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile

from native_blood import Made, Program, Reader, ROOT, image, package, parallel_meanings, register_nodes
from native_questions import families

ACTIONS = ("client call", "server call", "timed")


def targets(program):
    names = families("server", server_functions=program.funcs, wanted=ACTIONS)
    # A replicated value is a property, not a C++ method with that name.
    # Its class registers lifetime conditions. The shared layout executes them.
    for line in (ROOT / "ark-server-list/stock.tsv").read_text().splitlines():
        kind, key, why = line.split("\t")
        if kind == "value" and not why:
            names.setdefault(key.partition("::")[0] + "::GetLifetimeReplicatedProps", "value")
    for method in ("InitFromObjectClass", "RebuildConditionalProperties", "CompareProperties",
                   "ReplicateProperties", "SendProperties"):
        names["FRepLayout::" + method] = "value"
    return names


def read_all():
    import gc

    program = Program(image.Ark())
    made = Made(Reader(program))
    names = targets(program)
    groups = defaultdict(list)
    counts = Counter(names.values())
    read = Counter()
    reasons = {}
    planned = []
    pending = []
    for name, family in sorted(names.items()):
        variants = program.variants(name)
        if not variants:
            reasons[name] = "no body in the server symbols"
            planned.append((name, family, ()))
            continue
        keys = tuple(name if len(variants) == 1 else f"{name}#{i+1}" for i in range(len(variants)))
        planned.append((name, family, keys))
        pending.extend(keys)
    # Reuse the client reader's forked worker pool for reader.meaning(), then
    # replay Function()/bind() sequentially in sorted order for byte-identical output.
    # Cap workers by physical RAM (~3 GiB/worker) so 8 GiB boxes stay out of swap.
    import os
    from setting_readers import worker_count

    image.KEEP.mkdir(parents=True, exist_ok=True)
    orig_cpu_count = os.cpu_count
    capped = worker_count()
    os.cpu_count = lambda: capped
    try:
        computed = parallel_meanings(made, pending, None, with_state=True)
    finally:
        os.cpu_count = orig_cpu_count
    gc.freeze()
    gc_was_enabled = gc.isenabled()
    gc.disable()
    try:
        for name, family, keys in planned:
            if not keys:
                continue
            first = len(made.functions)
            for key in keys:
                if computed is not None:
                    ok, payload = computed[key]
                    if ok:
                        m, assumed, _, _, name_statics = payload
                        register_nodes(m)
                        made.reader.name_statics = dict(name_statics)
                        made.add_meaning(key, m, assumed)
                    else:
                        made.why[key] = payload
                else:
                    made.add(key)
                if key in made.why:
                    reasons[key] = made.why[key]
            if len(made.functions) - first == len(keys):
                read[family] += 1
            groups[family.replace(" ", "_")].extend(made.functions[first:])
    finally:
        if gc_was_enabled:
            gc.enable()
    for family in (*ACTIONS, "value"):
        print(f"{family}: {read[family]} of {counts[family]} names read whole")
    print(f"Calls and timed: {sum(read[k] for k in ACTIONS)} of {sum(counts[k] for k in ACTIONS)}")
    print(f"All: {sum(read.values())} of {len(names)} names, {len(made.functions)} signatures read")
    stops = Counter(re.sub(r"^(calls|reads the global|goes on in) .*", r"\1 ..", w) for w in reasons.values())
    for why, count in stops.most_common(15):
        print(count, why)
    return made, groups, reasons


def decode(cells):
    words = list(map(int, cells.split()))
    size = words[0]
    try:
        data = struct.pack(f"<{len(words)-1}H", *words[1:])
    except struct.error as error:
        raise OverflowError("frame word outside unsigned 16-bit range") from error
    if size < 0 or size > len(data) or any(data[size:]):
        raise ValueError("invalid frame length or padding")
    return data[:size].decode()


def run_generated(made, groups, attempts):
    """Give the generated Blood only the names and inputs, in question order."""
    with tempfile.TemporaryDirectory(dir="/var/tmp", prefix="server-functions-") as folder:
        root = Path(folder)
        for name, text in package(made, groups).items():
            (root / name).write_text(text)
        write_support(root, "blood_ark_functions")
        (root / "package.blood").write_text('Package { name: "blood_ark_functions", entry: "blood_ark_functions.main" }\n')
        shutil.copyfile(ROOT / "stock-answers/server_functions.blood.in", root / "main.blood")
        (root / "inputs.tsv").write_text("".join(f"{name}\t{given}\n" for name, given, _ in attempts))
        exe = "check.exe" if os.name == "nt" else "check"
        subprocess.run(["blood", "build", "--dev", "-o", exe], cwd=root, check=True)
        return subprocess.check_output([str(root / exe)], cwd=root, text=True).splitlines()


def action_sheet(frames, output, selected):
    """Keep complete native batches, including every disagreement, in question order."""
    if frames.resolve() == output.resolve() or not selected:
        raise ValueError("need a separate output and at least one complete batch")
    headers, counts = set(), Counter()
    result = []
    current = None
    with frames.open() as source:
        for row in source:
            name, _, rest = row.partition("\t")
            if name.startswith("# "):
                current = name[2:]
                if current in selected:
                    if current in headers or not rest.startswith("frame...\t"):
                        raise ValueError("bad action header " + current)
                    headers.add(current)
                    result.append(row)
            elif current in selected and name == "% " + current:
                result.append(row)
            elif name in selected:
                if name != current or rest.partition("\t")[0] != str(counts[name]):
                    raise ValueError("out-of-order frame " + name)
                counts[name] += 1
                result.append(row)
    if set(counts) != selected or headers != selected:
        raise ValueError("missing action frames")
    if output.exists():
        previous = {line.partition("\t")[0][2:] for line in output.read_text().splitlines() if line.startswith("# ")}
        if previous - selected:
            raise ValueError("would lose existing questions: " + ", ".join(sorted(previous - selected)))
    output.write_text("".join(result))
    print(f"Recorded {sum(counts.values())} trials for {len(selected)} server functions")


def compare(made, groups, frames, sheet=None):
    """Build the reader's Blood privately with the same frame decoder used by the client."""
    readable = {f.m.name for f in made.functions}
    base_names = {n.partition("#")[0] for n in readable}
    coverage, attempts, tested = {}, [], set()
    blocked = set()
    with frames.open() as rows:
        for row in rows:
            parts = row.rstrip("\n").split("\t")
            name = parts[0]
            if name.startswith(("%! ", "%? ")):
                blocked.add(name[3:].partition("#")[0])
            if name.startswith("% ") and len(parts) == 3:
                if name[2:] in coverage:
                    raise ValueError("duplicate coverage for " + name[2:])
                coverage[name[2:]] = int(parts[1]) == int(parts[2]) > 0
            if name not in base_names:
                continue
            if len(parts) != 4:
                raise ValueError("malformed question for " + name)
            given = decode(parts[2])
            pick = given.split("|", 2)[1:2]
            key = name + "#" + pick[0][1:] if pick and pick[0].startswith("^") else name
            if key not in readable:
                blocked.add(name)
                continue
            attempts.append((name, given, decode(parts[3])))
            tested.add(key)
    if not attempts:
        raise ValueError("no server frames for the generated functions")
    answers = run_generated(made, groups, attempts)
    failed = set()
    for (name, _, expected), got in zip(attempts, answers, strict=True):
        if got != expected and name not in failed:
            print(f"{name}: ARK {expected}, Blood {got}")
            failed.add(name)
    blocked.update(n.partition("#")[0] for n in readable - tested)
    covered = {n for n in base_names - blocked if coverage.get(n, False)}
    if sheet:
        actions = {fn.m.name.partition("#")[0] for family, functions in groups.items()
                   if family != "value" for fn in functions}
        action_sheet(frames, sheet, covered & actions)
    complete = covered - failed
    print(f"{len(attempts)} frames for {len(tested)} signatures, {len(failed)} names differed or unanswered, "
          f"{len(complete)} matched with full branch coverage")
    for family, functions in groups.items():
        matched = {f.m.name.partition("#")[0] for f in functions} & complete
        print(f"{family}: {len(matched)} functions matched with full branch coverage")
    return complete


SERVER_OUT = ROOT / "blood-ark-server" / "functions"
SERVER_NAMESPACE = "blood_ark_server_functions"


def share_traces(source, prefix="setting_trace"):
    """Emit repeated, closed sequences once, with the same Heard instance.

    Use only whole lines of adjacent calls. A branch, write or local operand
    ends a sequence. Only literals and lookups on Heard itself may move.
    """
    shared, helpers = share_traces_across({"_": source}, prefix=prefix)
    if not helpers:
        return shared["_"]
    return shared["_"].rstrip("\n") + "\n\n" + "\n".join(helpers) + "\n"


def share_traces_across(sources, prefix="setting_trace", private=True):
    """Deduplicate closed call sequences across one or more generated shard files."""
    fixed = re.compile(r'\$\{(?:heard\.thing\(ark_place\(\d+, -?\d+\)\)|heard\.name\(0x[0-9a-f]+u64\)|"[^"$]*")\}')

    def closed(line):
        return line.startswith("heard.call(") and line.endswith(")") and "$" not in fixed.sub("", line)

    by_file = {name: [(is_trace, tuple(lines)) for is_trace, lines in groupby(
        text.splitlines(), lambda line: closed(line.lstrip()))] for name, text in sources.items()}
    counts = Counter(tuple(line.lstrip() for line in lines)
                     for runs in by_file.values() for is_trace, lines in runs if is_trace)
    helpers, out = {}, {}
    for name, runs in by_file.items():
        lines = []
        for is_trace, run in runs:
            if not is_trace:
                lines.extend(run)
                continue
            key = tuple(line.lstrip() for line in run)
            if counts[key] < 2 or len(key) == 1 and (counts[key] < 4 or "$" not in key[0]):
                lines.extend(run)
                continue
            indent = run[0][:len(run[0]) - len(key[0])]
            helper = helpers.setdefault(key, f"{prefix}_{len(helpers)}")
            lines.append(indent + helper + "(mut heard)")
        out[name] = "\n".join(lines) + "\n"
    vis = "priv fn" if private else "fn"
    defs = []
    for calls, helper in helpers.items():
        if defs:
            defs.append("")
        defs.append(f"{vis} {helper}(mut heard: Heard) {{")
        defs.extend("    " + call for call in calls)
        defs.append("}")
    return out, defs


def write_package(made, groups, out=SERVER_OUT):
    """Write the generated server Blood package beside `blood-ark-server`."""
    out.mkdir(parents=True, exist_ok=True)
    from server_arguments import arguments
    from server_class_methods import extend
    # Preserve the action-only lookup used by validation and timer dispatch.
    action_groups = {}
    for k, v in groups.items():
        if k == "value":
            continue
        if k == "server_call" and len(v) >= 4:
            buckets = [(0, []) for _ in range(4)]
            for fn in v:
                sz, lst = min(buckets, key=lambda b: b[0])
                idx = buckets.index((sz, lst))
                buckets[idx] = (sz + len(fn.text), lst + [fn])
            for idx, (_, lst) in enumerate(buckets):
                if lst:
                    action_groups[f"server_call_{idx}"] = lst
        else:
            action_groups[k] = v
    all_groups = dict(action_groups)
    inputs = extend(made, all_groups)
    generated = package(made, all_groups, namespace=SERVER_NAMESPACE, include_lookup=True, lookup_families=action_groups)
    shards = {name: generated[name] for name in sorted(generated)
              if re.fullmatch(r"setting_methods(?:_\d+)?\.blood", name)}
    if shards:
        rewritten, defs = share_traces_across(shards, prefix="setting_trace", private=False)
        generated.update(rewritten)
        if defs:
            generated["setting_traces.blood"] = (
                f"/// Shared closed call traces deduplicated across setting_methods shards.\n"
                f"namespace {SERVER_NAMESPACE}\n\n" + "\n".join(defs) + "\n"
            )
    generated["setting_inputs.blood"] = inputs
    generated["arguments.blood"] = arguments()
    for stale in (*out.glob("setting_methods*.blood"), *out.glob("setting_traces.blood"), *out.glob("server_call*.blood")):
        if stale.name not in generated:
            stale.unlink()
    for name, text in generated.items():
        dest = out / name
        content = text.encode()
        if not dest.exists() or dest.read_bytes() != content:
            dest.write_bytes(content)
    write_support(out)
    pkg_path = out / "package.blood"
    pkg_text = (
        '/// Functions of ARK\'s own server in Blood, made from the program\'s machine code by `stock-answers/server_blood.py`:\n'
        '/// RPCs, validators, timed callbacks and class methods on the typed fields they touch.\n'
        f'Package {{ name: "{SERVER_NAMESPACE}", entry: "{SERVER_NAMESPACE}" }}\n'
    ).encode()
    if not pkg_path.exists() or pkg_path.read_bytes() != pkg_text:
        pkg_path.write_bytes(pkg_text)


def write_support(out, namespace=SERVER_NAMESPACE):
    """Use the shared native frame syntax with server actor state and container layouts."""
    for name in ("frame.blood", "numbers.blood"):
        src = (ROOT / "blood-ark-client/functions" / name).read_text()
        src = src.replace("namespace blood_ark_functions", f"namespace {namespace}", 1)
        if name == "frame.blood":
            # The shared frame can handle array edits between finding a
            # supplied field and deciding an absent field is an error.
            absent = "    let was = f.find(paths)"
            if src.count(absent) != 1:
                raise ValueError("cannot locate Frame.put's absent-field check")
            maths = " | ".join(f'"MSVCR120%21{n}"' for n in sorted(Reader.MATHS))
            src = src.replace(
                "    odd: bool\n}",
                "    odd: bool\n    /// Live server execution records newly written fields instead of treating omitted fields as errors.\n    live: bool = false\n}",
                1,
            ).replace(
                "mut pieces: Vec<Piece>) -> u64 {",
                "mut pieces: Vec<Piece>) -> u64 {\n    f.read_member(text, at, path, mut pieces, false)\n}\n\npriv fn Frame.read_member(mut f: Frame, text: str, at: u64, path: str, mut pieces: Vec<Piece>, trans: bool) -> u64 {",
                1,
            ).replace(
                '            i = f.read(text, eq + 1u64, "$path.$name", mut pieces)',
                '''            // A populated native array names its storage as well as its elements.
            // TTransArray retains the extra Items.Data level used by the reader.
            let member = if !trans && text[at..begin] == "(Container " {
                match name {
                    "Data" => path.clone()
                    "Capacity" => "$path#max"
                    "Storage" => "$path#data"
                    _ => "$path.$name"
                }
            } else { "$path.$name" }
            let items = text[at..begin] == "(TransArray " && name == "Items"
            i = f.read_member(text, eq + 1u64, member, mut pieces, items)''',
                1,
            ).replace(
                'f.values.lookup("$path#num") ?? "0"',
                'f.values.lookup(f.resolve("$path#num") ?? return 0u64) ?? "0"',
                1,
            ).replace(
                '            if f.parts[k].was.ends_with("=@${who[1]};") {',
                '''            // An array element can point to a named object just as a field can.
            let refers = false
            for j in 0..f.parts[k].pieces.len() {
                if f.parts[k].pieces[j].text == "@${who[1]};" { refers = true; break }
            }
            if refers {''',
                1,
            ).replace(
                "    let picked = parts.len()",
                "    let maths = Vec.new<str>()\n    let picked = parts.len()",
                1,
            ).replace(
                '        if parts[i].starts_with("!") { return .None }',
                '''        // Generated Blood computes these imports. Check the recorded
        // arguments against the calls it actually made, never use the supplied result.
        if parts[i].starts_with("!") {
            let eq = parts[i].find(")=") catch { NotFound => return .None }
            let call = parts[i][1u64..eq + 1u64].clone()
            if !native_math(call) { return .None }
            maths.push(">$call")
            continue
        }''',
                1,
            ).replace(
                "    let changed: Vec<str> = []",
                '''    if !maths.is_empty() {
        let called = Vec.new<str>()
        for k in 0..f.heard.said.len() {
            let call = f.heard.said[k]
            if call.starts_with(">MSVCR120%21") && native_math(call[1u64..call.len()].clone()) {
                called.push(call.clone())
            }
        }
        if called != maths { return .None }
    }
    let changed: Vec<str> = []''',
                1,
            ).replace(
                absent,
                '    if f.live && !paths.is_empty() {\n        let p = paths[0].clone()\n        let label = if p.starts_with("this.") { "${p[4u64..p.len()]}=" } else { "$p=" }\n        f.parts.push(Part { label, pieces: [Piece { path: p, text: text.clone() }].to_vec(), was: "" })\n        return\n    }\n' + absent,
                1,
            ).replace(
                "pub fn answer(function: str, frame: str) -> Option<str> {\n",
                "pub fn answer(function: str, frame: str) -> Option<str> { run_frame(function, frame, false) }\n\n/// Runs the function against live server actor state, recording newly mutated fields.\npub fn run_live(function: str, frame: str) -> Option<str> { run_frame(function, frame, true) }\n\npriv fn run_frame(function: str, frame: str, live: bool) -> Option<str> {\n",
                1,
            ).replace(
                "    let f = Frame { heard: Heard { on: true }, parts: [], values: Map.new(), given: \"\", named: [], odd: false }",
                "    let f = Frame { heard: Heard { on: true }, parts: [], values: Map.new(), given: \"\", named: [], odd: false, live }",
                1,
            )
            # Class arguments keep their package identity in calls. IsChildOf
            # begins at the native parent read from the actual Blueprint.
            src = src.replace(
                "    things: Vec<str> = []",
                "    things: Vec<str> = []\n    parents: Map<str, str> = Map.new()",
                1,
            ).replace(
                "    while !of.is_empty() {",
                "    if h.parents.lookup(of) is .Some(base) { of = base.clone() }\n    while !of.is_empty() {",
                1,
            ).replace(
                "priv fn run_frame(function: str, frame: str, live: bool) -> Option<str> {",
                """priv fn run_frame(function: str, frame: str, live: bool) -> Option<str> {
    run_with_parents(function, frame, live, Map.new<str, str>())
}

pub fn run_with_parents(function: str, frame: str, live: bool, parents: Map<str, str>) -> Option<str> {""",
                1,
            ).replace("heard: Heard { on: true }", "heard: Heard { on: true, parents: parents.clone() }", 1)
            src += f'''\npriv fn native_math(call: str) -> bool {{
    match call.split("(")[0] {{
        {maths} => true
        _ => false
    }}
}}
'''
        dest = out / name
        content = src.encode()
        if not dest.exists() or dest.read_bytes() != content:
            dest.write_bytes(content)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--why", type=Path, help="write the first stop at each unread signature")
    parser.add_argument("--frames", type=Path, help="compare generated Blood with private server questions")
    parser.add_argument("--write", action="store_true", help="write blood-ark-server/functions/ from the server binary")
    parser.add_argument("--action-sheet", type=Path, help="record fully covered RPC and timer batches, including mismatches")
    args = parser.parse_args()
    if args.action_sheet and (not args.frames or args.write):
        parser.error("--action-sheet needs --frames and a separate run from --write")
    made, groups, reasons = read_all()
    if args.why:
        args.why.write_text("".join(f"{n}\t{why}\n" for n, why in reasons.items()))
    if args.frames:
        compare(made, groups, args.frames, args.action_sheet)
    if args.write:
        write_package(made, groups)


if __name__ == "__main__":
    main()

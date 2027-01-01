"""Compare stock widget_playback JSON with a candidate's PROOF observations.

The candidate adapter emits tab-separated rows with an input file, phase, cursor, playing, finished,
RGBA document bits, RGBA Blueprint-object bits and whether the object value exists. No expected data
is generated here: missing candidate observations and uninitialized object values remain unanswered.
"""
import argparse
import json
import math
import struct
from collections import Counter
from pathlib import Path

PHASES = ("initial", "tick0", "tick1", "tick2", "stop0", "stop1")


def _bits(targets):
    if len(targets) != 1:
        raise ValueError("the observation adapter must identify exactly one target")
    raw = bytes.fromhex(targets[0]["value_le"])
    if len(raw) != 16:
        raise ValueError("the observation adapter supports one FLinearColor target")
    return list(struct.unpack("<4I", raw))


def compare(cases, log, directory):
    expected = {}
    for line in Path(cases).read_text().splitlines():
        if not line:
            continue
        fields = line.split("\t")
        if len(fields) != 5 or fields[0] in expected or Path(fields[0]).name != fields[0]:
            raise ValueError(f"invalid case {line!r}")
        stock = json.loads((Path(directory) / fields[0]).read_text())
        if stock["package"] != fields[1] or stock["animation"] != fields[2]:
            raise ValueError(f"case metadata differs from stock {fields[0]}")
        if len(stock["ticks"]) != 3 or fields[3] != stock["initial"][0]["widget"]:
            raise ValueError(f"unsupported stock observation {fields[0]}")
        if float(fields[4]) != stock["ticks"][1]["delta"]:
            raise ValueError(f"case delta differs from stock {fields[0]}")
        expected[fields[0]] = stock
    actual = {}
    for line in Path(log).read_text().splitlines():
        if not line.startswith("PROOF\t"):
            continue
        fields = line.split("\t")
        if len(fields) != 15 or fields[1] not in expected or fields[2] not in PHASES:
            raise ValueError(f"invalid candidate observation {line!r}")
        key = fields[1], fields[2]
        if key in actual:
            raise ValueError(f"duplicate candidate observation {key}")
        if fields[4] not in ("true", "false") or fields[5] not in ("true", "false") or fields[14] not in ("true", "false"):
            raise ValueError(f"invalid candidate state {key}")
        cursor = float(fields[3])
        if not math.isfinite(cursor):
            raise ValueError(f"nonfinite cursor {key}")
        values = [int(v) for v in fields[6:14]]
        if any(v < 0 or v >= 2**32 for v in values):
            raise ValueError(f"invalid f32 bits {key}")
        actual[key] = {"cursor": cursor, "playing": fields[4] == "true", "finished": fields[5] == "true",
                       "document": values[:4], "object": values[4:], "object_present": fields[14] == "true"}
    counts, details = Counter(), []
    def check(case, phase, field, want, got, present=True):
        result = "missing" if not present else "same" if want == got else "different"
        counts[result] += 1
        if result != "same":
            details.append({"case": case, "phase": phase, "field": field, "result": result,
                            "stock": want, "candidate": got if present else None})
    for case, stock in expected.items():
        phases = {"initial": stock["initial"], **{f"tick{i}": t["targets"] for i, t in enumerate(stock["ticks"])},
                  "stop0": stock["stop"]["before_tick"], "stop1": stock["stop"]["after_tick"]}
        for phase, targets in phases.items():
            obs = actual.get((case, phase))
            if obs is None:
                counts["missing_observation"] += 1
                details.append({"case": case, "phase": phase, "result": "missing_observation"})
                continue
            want = _bits(targets)
            check(case, phase, "document_rgba", want, obs["document"])
            check(case, phase, "object_rgba", want, obs["object"], obs["object_present"])
            if phase.startswith("tick"):
                tick = stock["ticks"][int(phase[-1])]
                check(case, phase, "cursor", tick["cursor"], obs["cursor"])
                check(case, phase, "playing", tick["status"] == 1, obs["playing"])
                if phase == "tick2":
                    check(case, phase, "completion", stock["finished_players"] > 0, obs["finished"])
            elif phase.startswith("stop"):
                stop = stock["stop"]
                check(case, phase, "cursor", stop["cursor_before" if phase == "stop0" else "cursor_after"], obs["cursor"])
                check(case, phase, "playing", stop["status"] == 1, obs["playing"])
    return {"cases": len(expected), "expected_observations": len(expected) * len(PHASES),
            "candidate_observations": len(actual), "checks": dict(counts), "details": details}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cases", help="tab-separated case manifest")
    parser.add_argument("candidate_log", help="candidate adapter's PROOF rows")
    parser.add_argument("reference_directory", help="directory containing stock JSON files")
    args = parser.parse_args()
    result = compare(args.cases, args.candidate_log, args.reference_directory)
    print(json.dumps(result, indent=2))
    return int(bool(result["checks"].get("different") or result["checks"].get("missing") or result["checks"].get("missing_observation")))


if __name__ == "__main__":
    raise SystemExit(main())

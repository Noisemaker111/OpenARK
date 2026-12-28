"""Compare a continuous Island session twice. No scores are read from disk."""
import importlib
import json
from pathlib import Path
import subprocess
import sys

# Each line is an action and the observations needed to finish it. Names, never answers.
STEPS = (
    ("Join", "control player_state creation_screen"),
    ("Choose a region and spawn", "selection pawn position facing"),
    ("Wake", "control status equipment"),
    ("Move", "position velocity acknowledgement stamina"),
    ("Level up", "experience level points stats"),
    ("Harvest common resources", "hits yields inventory depletion regrowth"),
    ("Craft", "ingredients queue result experience"),
    ("Eat", "inventory food status"),
    ("Drink", "water status"),
    ("Weather", "sky rain effects"),
    ("Temperature", "ambient insulation status"),
    ("Build", "placement support inventory structure"),
    ("Demolish", "removal support refunds"),
    ("Use storage", "open transfer contents close"),
    ("Form a tribe", "invitation membership ownership permissions"),
    ("Tame", "torpor food affinity ownership"),
    ("Ride", "possession movement stamina dismount"),
    ("Breed", "mating incubation offspring inheritance growth"),
    ("Fight", "attack damage health"),
    ("Die", "death inventory remains respawn"),
    ("Recover the body", "access transfer inventory remains"),
    ("Sleep", "sleeping body status"),
    ("Leave", "disconnect body persistence"),
    ("Rejoin", "control survivor inventory tribe world"),
    ("Restart the server", "save reload rejoin survivor inventory tribe structures creatures"),
)
REGIONS = range(12)


def compare(required, expected, observed):
    """Both sides must report the same complete sequence of named results for every case."""
    if not expected or expected.keys() != observed.keys():
        return False
    for case, stock in expected.items():
        if not stock or set(stock) != set(required.split()):
            return False
        if any(not isinstance(events, list) or not events or None in events for events in stock.values()):
            return False
        if json.dumps(stock, sort_keys=True, allow_nan=False) != json.dumps(observed[case], sort_keys=True, allow_nan=False):
            return False
    return True


def score(play):
    # A later action cannot borrow the state of another session or skip a failed prerequisite.
    rows = [dict(name=name, passes=0, status="blocked") for name, _ in STEPS]
    for attempt in range(2):
        events = iter(play())
        try:
            for row, (name, required) in zip(rows, STEPS):
                pair = next(events, None)
                if pair is None:
                    row["status"] = "unasked"
                    break
                step, expected, observed = pair
                if step != name:
                    raise ValueError(f"expected {name}, received {step}")
                if name == STEPS[1][0] and set(expected) != set(REGIONS):
                    row["status"] = "incomplete regions"
                    break
                if not compare(required, expected, observed):
                    row["status"] = "different or incomplete"
                    break
                row["passes"] += 1
                row["status"] = "passed" if row["passes"] == 2 else "once"
            else:
                if next(events, None) is not None:
                    raise ValueError("unexpected results after restart")
        finally:
            if hasattr(events, "close"):
                events.close()
    return dict(product="The Island evening", passed=sum(r["passes"] == 2 for r in rows),
                total=len(rows), steps=rows)


def play():
    # Drivers run both sides live, in order, sharing this run's state only.
    from contextlib import ExitStack
    with ExitStack() as lifetime:
        session = {}
        for i, (name, _) in enumerate(STEPS):
            module = f"step_{i + 1:02d}"
            if not Path(__file__).with_name(module + ".py").exists():
                return
            driver = importlib.import_module(module)
            expected, observed = driver.run(session, lifetime)
            yield name, expected, observed


if __name__ == "__main__":
    result = score(play)
    result["commit"] = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    json.dump(result, sys.stdout, indent=2)
    print()

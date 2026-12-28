#!/usr/bin/env python3
"""Asks ARK's own functions for their numbers and writes them down.

    bash tools/stock-answers.sh ask [family ...]     (every family by default)

Each family is a file of `answers/`. A line is one call: the function, what it was asked about, what went in, and what
came out. Numbers that are floats in ARK are written as their 32 bits, so nothing is rounded. Where ARK rolls dice, `seed`
says which: `questions.dice`, and `dice_of` in the Blood checker, give both sides the same.
"""
import os
import sys
import time
from collections import Counter
from concurrent.futures import ProcessPoolExecutor
from importlib import import_module
from multiprocessing import get_context
from pathlib import Path

import attack_questions  # noqa: F401
import content_questions  # noqa: F401
import damage_questions  # noqa: F401
import item_made_questions  # noqa: F401
import item_questions  # noqa: F401
import item_rule_questions  # noqa: F401
import level_questions  # noqa: F401
import mission_questions  # noqa: F401
import place_questions  # noqa: F401 - each file adds its families
import speed_questions  # noqa: F401
import status_questions  # noqa: F401
import target_questions  # noqa: F401
from blueprints import reader
from questions import FAMILIES, Rows
from world import World

# Each `*_questions.py` beside this file adds its families.
for questions in sorted(Path(__file__).parent.glob("*_questions.py")):
    import_module(questions.stem)

ANSWERS = Path(__file__).parent / "answers"


def ask_share(wanted, some, share, shares):
    """Asks every `shares`th subject from the `share`th on, in a process of its own."""
    w = World()
    out = {}
    for name in wanted:
        start = time.time()
        rows = Rows(w, some, share, shares)
        FAMILIES[name][0](w, rows)
        out[name] = (rows.heads, rows.answers, rows.unanswered, time.time() - start, rows.missed, rows.functions, rows.facts)
    return out, w.ark.unreadable


def main():
    """The file starts with, for each function: `#` its inputs and outputs, `%` how many of its basic blocks the questions
    entered and how many it has. `!` is a subject ARK's code could not be asked about here, and why.
    `@` is something many questions share.

    `--some N` asks every Nth subject only, for trying a new question out."""
    wanted = [a for a in sys.argv[1:] if a in FAMILIES] or list(FAMILIES)
    some = int(sys.argv[sys.argv.index("--some") + 1]) if "--some" in sys.argv else 1
    ANSWERS.mkdir(exist_ok=True)
    shares = len(os.sched_getaffinity(0)) if some == 1 else 1
    reader()  # Built once here, or every process below would build it at the same time.
    with ProcessPoolExecutor(shares, get_context("spawn")) as pool:
        parts = list(pool.map(ask_share, *zip(*((wanted, some, k, shares) for k in range(shares)))))
    for name in wanted:
        heads = parts[0][0][name][0]
        answers = sorted((at, line) for part, _ in parts for at, line in part[name][1])
        unanswered = sum((part[name][2] for part, _ in parts), Counter())
        missed = sorted(line for part, _ in parts for line in part[name][4])
        reached = [f"% {f}\t{len(set().union(*(part[name][5][f][0] for part, _ in parts)))}\t{len(blocks)}" for f, (_, blocks) in parts[0][0][name][5].items()]
        facts = {k: v for part, _ in parts for k, v in part[name][6].items()}
        text = "\n".join([*heads, *reached, *(f"@ {k}\t{facts[k]}" for k in sorted(facts)), *(line for _, line in missed), *(line for _, line in answers)]) + "\n"
        (ANSWERS / f"{name}.tsv" if some == 1 else Path(f"/tmp/{name}.tsv")).write_text(text)
        print(f"{name}: {len(answers)} answers in {max(part[name][3] for part, _ in parts):.1f} s")
        for why, n in unanswered.most_common(12):
            print(f"  {n} not answered: {why}")
    for field, why in list({k: v for _, unreadable in parts for k, v in unreadable.items()}.items())[:20]:
        print(f"  left unreadable: {field}: {why}")


if __name__ == "__main__":
    main()

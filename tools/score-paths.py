#!/usr/bin/env python3
"""Paths whose change moves a published whole-list or script verdict score."""
import sys

SCORE_PATHS = {
    "server": (
        "blood-ark-server",
        "blood-ark-bpvm",
        "blood-ark-core",
        "blood-ark-frame",
        "blood-ark-client/mod-host",
        "ark-server-list",
        "bin/ark-server-list",
        "stock-answers",
        "tools/stock-answers.sh",
        "tools/answer-cache.py",
        "tools/list-publication.ts",
        ".github/workflows/server-list.yml",
        ".github/actions/setup-blood/action.yml",
        "workspace.blood",
        "package.lock",
    ),
    "client": (
        "blood-ark-client",
        "blood-ark-bpvm",
        "blood-ark-core",
        "blood-ark-frame",
        "ark-client-list",
        "ark-server-list",
        "client-answers",
        "tools/client-answers.sh",
        "tools/answer-cache.py",
        "tools/list-publication.ts",
        ".github/workflows/server-list.yml",
        ".github/actions/setup-blood/action.yml",
        "workspace.blood",
        "package.lock",
    ),
    "scripts": (
        "blood-ark-bpvm",
        "bin/blood-ark-bpvm",
        "blood-ark-core",
        "stock-answers",
        "ark-server-list/scripts.tsv",
        "ark-client-list/scripts.tsv",
        "tools/script-answers.sh",
        ".github/workflows/scripts.yml",
        ".github/actions/setup-blood/action.yml",
        "workspace.blood",
        "package.lock",
    ),
}


def paths(side: str) -> tuple[str, ...]:
    if side not in SCORE_PATHS:
        raise SystemExit(f"unknown score side: {side}")
    return SCORE_PATHS[side]


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: score-paths.py <server|client|scripts>")
    for item in paths(sys.argv[1]):
        print(item)

#!/usr/bin/env python3
"""Check whether a server-list mark is already queued or running for one side."""
import json
import os
import subprocess
import sys

MARK_JOBS = {"mark (server)": "server", "mark (client)": "client"}


def gh_api(path: str) -> dict:
    done = subprocess.run(["gh", "api", path], text=True, capture_output=True)
    if done.returncode != 0:
        raise RuntimeError(done.stderr.strip() or f"gh api {path} failed")
    return json.loads(done.stdout)


def active_sides(repo: str, exclude_run: str = "", api=gh_api) -> set[str]:
    runs = api(f"repos/{repo}/actions/workflows/server-list.yml/runs?branch=main&per_page=50").get("workflow_runs", [])
    sides: set[str] = set()
    for run in runs:
        if run.get("status") == "completed":
            continue
        run_id = str(run.get("id", ""))
        if exclude_run and run_id == str(exclude_run):
            continue
        jobs = api(f"repos/{repo}/actions/runs/{run_id}/jobs").get("jobs", [])
        for job in jobs:
            if job.get("status") == "completed":
                continue
            side = MARK_JOBS.get(job.get("name", ""))
            if side:
                sides.add(side)
    return sides


def main() -> int:
    if len(sys.argv) not in (3, 4) or sys.argv[1] != "active":
        print("usage: score-runs.py active <server|client> [exclude-run-id]", file=sys.stderr)
        return 2
    side = sys.argv[2]
    if side not in ("server", "client"):
        print(f"unknown score side: {side}", file=sys.stderr)
        return 2
    repo = os.environ.get("GITHUB_REPOSITORY", "")
    if not repo:
        print("GITHUB_REPOSITORY is not set", file=sys.stderr)
        return 2
    exclude = sys.argv[3] if len(sys.argv) == 4 else ""
    try:
        sides = active_sides(repo, exclude)
    except Exception as error:
        print(f"::error::{error}", file=sys.stderr)
        return 2
    print("yes" if side in sides else "no")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

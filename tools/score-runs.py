#!/usr/bin/env python3
"""Check queued/running score runs and whether trunk should dispatch scripts again."""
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


def workflow_runs(repo: str, workflow: str, api=gh_api) -> list[dict]:
    return api(f"repos/{repo}/actions/workflows/{workflow}/runs?branch=main&per_page=50").get("workflow_runs", [])


def active_sides(repo: str, exclude_run: str = "", api=gh_api) -> set[str]:
    runs = workflow_runs(repo, "server-list.yml", api)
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


def git_changed(base: str, head: str, paths: list[str]) -> bool:
    done = subprocess.run(["git", "diff", "--quiet", base, head, "--", *paths], text=True, capture_output=True)
    if done.returncode == 0:
        return False
    if done.returncode == 1:
        return True
    raise RuntimeError(done.stderr.strip() or f"git diff failed comparing {base} and {head}")


def scripts_should_dispatch(
    repo: str,
    head: str,
    verdict_commit: str,
    paths: list[str],
    api=gh_api,
    changed=git_changed,
) -> bool:
    """Whether trunk should automatically dispatch scripts.yml for head.

    A failed attempt is still an attempt: compare script inputs against the
    last completed run so unrelated commits do not repeat identical failed
    builds, while changed dependencies still dispatch. Before any completed
    run, compare against the published verdict commit. Scheduled runs and
    manual workflow dispatches never call this guard.
    """
    runs = workflow_runs(repo, "scripts.yml", api)
    if any(run.get("status") != "completed" for run in runs):
        return False
    last = next(
        (run.get("head_sha") for run in runs if run.get("status") == "completed" and run.get("head_sha")),
        "",
    )
    base = last or verdict_commit
    if not base or not head:
        raise RuntimeError("scripts dispatch needs a base and head commit")
    return changed(base, head, paths)


def main() -> int:
    usage = "usage: score-runs.py active <server|client> [exclude-run-id] | scripts <verdict-commit> <head> <path>..."
    active_cmd = len(sys.argv) in (3, 4) and sys.argv[1] == "active"
    scripts_cmd = len(sys.argv) >= 5 and sys.argv[1] == "scripts"
    if not active_cmd and not scripts_cmd:
        print(usage, file=sys.stderr)
        return 2
    if active_cmd and sys.argv[2] not in ("server", "client"):
        print(f"unknown score side: {sys.argv[2]}", file=sys.stderr)
        return 2
    repo = os.environ.get("GITHUB_REPOSITORY", "")
    if not repo:
        print("GITHUB_REPOSITORY is not set", file=sys.stderr)
        return 2
    if active_cmd:
        exclude = sys.argv[3] if len(sys.argv) == 4 else ""
        try:
            sides = active_sides(repo, exclude)
        except Exception as error:
            print(f"::error::{error}", file=sys.stderr)
            return 2
        print("yes" if sys.argv[2] in sides else "no")
        return 0
    try:
        needed = scripts_should_dispatch(repo, sys.argv[3], sys.argv[2], sys.argv[4:])
    except Exception as error:
        print(f"::error::{error}", file=sys.stderr)
        return 2
    print("yes" if needed else "no")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

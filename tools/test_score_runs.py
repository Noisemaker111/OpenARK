#!/usr/bin/env python3
"""Unit tests for tools/score-runs.py."""
import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location("score_runs", Path(__file__).with_name("score-runs.py"))
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MOD)


class ScoreRunsTests(unittest.TestCase):
    def test_completed_runs_and_jobs_do_not_block_dispatch(self):
        responses = {
            "runs": {
                "workflow_runs": [
                    {"id": 1, "status": "completed"},
                    {"id": 2, "status": "in_progress"},
                ]
            },
            "jobs/2": {
                "jobs": [
                    {"name": "mark (server)", "status": "completed"},
                    {"name": "mark (client)", "status": "in_progress"},
                ]
            },
        }

        def api(path: str) -> dict:
            if path.endswith("/runs?branch=main&per_page=50"):
                return responses["runs"]
            if path.endswith("/runs/2/jobs"):
                return responses["jobs/2"]
            raise AssertionError(path)

        self.assertEqual(MOD.active_sides("owner/repo", api=api), {"client"})

    def test_excluded_current_run_is_not_reported(self):
        responses = {
            "runs": {"workflow_runs": [{"id": 7, "status": "in_progress"}]},
            "jobs/7": {"jobs": [{"name": "mark (server)", "status": "in_progress"}]},
        }

        def api(path: str) -> dict:
            if path.endswith("/runs?branch=main&per_page=50"):
                return responses["runs"]
            if path.endswith("/runs/7/jobs"):
                return responses["jobs/7"]
            raise AssertionError(path)

        self.assertEqual(MOD.active_sides("owner/repo", exclude_run="7", api=api), set())
        self.assertEqual(MOD.active_sides("owner/repo", api=api), {"server"})

    def test_queued_jobs_count_as_existing_runs(self):
        responses = {
            "runs": {"workflow_runs": [{"id": 9, "status": "queued"}]},
            "jobs/9": {
                "jobs": [
                    {"name": "mark (server)", "status": "queued"},
                    {"name": "mark (client)", "status": "queued"},
                ]
            },
        }

        def api(path: str) -> dict:
            if path.endswith("/runs?branch=main&per_page=50"):
                return responses["runs"]
            if path.endswith("/runs/9/jobs"):
                return responses["jobs/9"]
            raise AssertionError(path)

        self.assertEqual(MOD.active_sides("owner/repo", api=api), {"server", "client"})

    def test_scripts_dispatch_skips_while_any_run_is_active(self):
        runs = {"workflow_runs": [{"id": 2, "status": "in_progress", "head_sha": "new"}, {"id": 1, "status": "completed", "head_sha": "old"}]}
        calls = []

        def api(path: str) -> dict:
            self.assertTrue(path.endswith("/actions/workflows/scripts.yml/runs?branch=main&per_page=50"))
            return runs

        def changed(base: str, head: str, paths: list[str]) -> bool:
            calls.append((base, head, paths))
            return True

        self.assertFalse(MOD.scripts_should_dispatch("owner/repo", "new", "verdict", ["blood-ark-bpvm"], api=api, changed=changed))
        self.assertEqual(calls, [])

    def test_scripts_dispatch_uses_last_completed_attempt_for_identical_inputs(self):
        runs = {"workflow_runs": [{"id": 2, "status": "completed", "conclusion": "failure", "head_sha": "failed"}, {"id": 1, "status": "completed", "head_sha": "older"}]}
        seen = []

        def api(path: str) -> dict:
            return runs

        def changed(base: str, head: str, paths: list[str]) -> bool:
            seen.append((base, head, paths))
            return False

        self.assertFalse(MOD.scripts_should_dispatch("owner/repo", "unrelated", "verdict", ["blood-ark-bpvm", "bin/blood-ark-bpvm"], api=api, changed=changed))
        self.assertEqual(seen, [("failed", "unrelated", ["blood-ark-bpvm", "bin/blood-ark-bpvm"])])

    def test_scripts_dispatch_runs_when_a_dependency_changed_after_failure(self):
        runs = {"workflow_runs": [{"id": 2, "status": "completed", "conclusion": "failure", "head_sha": "failed"}]}

        def api(path: str) -> dict:
            return runs

        def changed(base: str, head: str, paths: list[str]) -> bool:
            return base == "failed" and head == "fixed" and "bin/blood-ark-bpvm" in paths

        self.assertTrue(MOD.scripts_should_dispatch("owner/repo", "fixed", "verdict", ["bin/blood-ark-bpvm"], api=api, changed=changed))

    def test_scripts_dispatch_falls_back_to_verdict_before_first_completed_run(self):
        seen = []

        def api(path: str) -> dict:
            return {"workflow_runs": []}

        def changed(base: str, head: str, paths: list[str]) -> bool:
            seen.append((base, head))
            return True

        self.assertTrue(MOD.scripts_should_dispatch("owner/repo", "head", "verdict", ["workspace.blood"], api=api, changed=changed))
        self.assertEqual(seen, [("verdict", "head")])

    def test_git_changed_checks_only_script_input_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            def git(*args: str) -> None:
                subprocess.run(["git", "-C", tmp, *args], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            git("init", "-q")
            git("config", "user.email", "test@example.com")
            git("config", "user.name", "test")
            (root / "input.txt").write_text("one\n")
            (root / "other.txt").write_text("one\n")
            git("add", ".")
            git("commit", "-q", "-m", "one")
            first = subprocess.check_output(["git", "-C", tmp, "rev-parse", "HEAD"], text=True).strip()
            (root / "other.txt").write_text("two\n")
            git("commit", "-q", "-am", "unrelated")
            second = subprocess.check_output(["git", "-C", tmp, "rev-parse", "HEAD"], text=True).strip()
            old_cwd = Path.cwd()
            try:
                import os
                os.chdir(tmp)
                self.assertFalse(MOD.git_changed(first, second, ["input.txt"]))
                (root / "input.txt").write_text("two\n")
                git("commit", "-q", "-am", "changed dependency")
                third = subprocess.check_output(["git", "-C", tmp, "rev-parse", "HEAD"], text=True).strip()
                self.assertTrue(MOD.git_changed(second, third, ["input.txt"]))
            finally:
                os.chdir(old_cwd)


if __name__ == "__main__":
    unittest.main()

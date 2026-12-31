#!/usr/bin/env python3
"""Unit tests for tools/score-runs.py."""
import importlib.util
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


if __name__ == "__main__":
    unittest.main()

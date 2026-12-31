#!/usr/bin/env python3
"""Unit tests for tools/score-paths.py."""
import importlib.util
import subprocess
import sys
import unittest
from pathlib import Path

PATH = Path(__file__).with_name("score-paths.py")
SPEC = importlib.util.spec_from_file_location("score_paths", PATH)
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MOD)


class ScorePathsTests(unittest.TestCase):
    def test_server_reads_every_shared_input(self):
        server = MOD.paths("server")
        for path in (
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
            "workspace.blood",
            "package.lock",
        ):
            self.assertIn(path, server)

    def test_client_reads_every_shared_input(self):
        client = MOD.paths("client")
        for path in (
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
            "workspace.blood",
            "package.lock",
        ):
            self.assertIn(path, client)

    def test_scripts_reads_every_shared_input(self):
        scripts = MOD.paths("scripts")
        for path in (
            "blood-ark-bpvm",
            "bin/blood-ark-bpvm",
            "blood-ark-core",
            "stock-answers",
            "tools/script-answers.sh",
            ".github/workflows/scripts.yml",
            "workspace.blood",
            "package.lock",
        ):
            self.assertIn(path, scripts)

    def test_cli_prints_one_path_per_line_and_rejects_unknown_sides(self):
        out = subprocess.run([sys.executable, str(PATH), "server"], text=True, capture_output=True, check=True)
        self.assertEqual(out.stdout.splitlines(), list(MOD.paths("server")))
        bad = subprocess.run([sys.executable, str(PATH), "unknown"], text=True, capture_output=True)
        self.assertNotEqual(bad.returncode, 0)


if __name__ == "__main__":
    unittest.main()

"""Check the real partitioning without requiring a copy of the dedicated server."""
import gzip
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parent))
import script_questions as q


class ScriptShards(unittest.TestCase):
    def test_sparse_shares(self):
        # Use the real union and the same sorted slicing as a four-core box.
        listed = q.scripts_by_class()
        part = next(k[0] for k in listed if sum(k[0] in p for p, _ in listed) == 1)
        expected = [(key, scripts) for key, scripts in listed.items() if part in key[0]]
        with tempfile.TemporaryDirectory() as d, patch.dict(os.environ, ONLY_SCRIPTS=""), patch.object(q, "Asker") as asker:
            for share in range(4):
                path = Path(d) / f"{share}.gz"
                with patch.object(sys, "argv", ["script_questions", "ask", str(share), "4", part, str(path)]):
                    q.main()
                with gzip.open(path) as f:
                    self.assertEqual(f.read(), b"")
            self.assertEqual(asker.call_count, 1)
            (package, native), scripts = expected[0]
            asker.return_value.ask_class.assert_called_once_with(package, native, scripts)
            with patch.object(sys, "argv", ["script_questions", "prime"]):
                q.main()
            self.assertEqual(asker.call_count, 2)


class ReaderBatch(unittest.TestCase):
    def test_complete_and_partial_reads(self):
        import blueprints as bp
        import subprocess
        with tempfile.TemporaryDirectory() as d, patch.object(bp, "KEEP", Path(d)), patch.object(bp, "package_file", lambda p: Path(d) / p):
            b = bp.Blueprints.__new__(bp.Blueprints)
            b.packages, b.reader = {}, "bpvm"
            for p in ("A", "B"):
                (Path(d) / p).touch()
            first = f"package\t{d}/A\nlibrary\t/Game/L\nnear\t/Game/V\nclass\tX\tParent\t7\t\n"
            second = f"package\t{d}/B\n"
            with patch.object(bp.subprocess, "run") as run:
                for bad in (first, second + first, first + second + "error\tinvalid\n"):
                    run.return_value = subprocess.CompletedProcess([], 0, bad, "")
                    with self.assertRaises(bp.Unanswered):
                        list(b.read_packages(["A", "B"]))
                    self.assertFalse((Path(d) / "scripts").exists())
                run.return_value = subprocess.CompletedProcess([], 0, first + second, "")
                rows = dict(b.read_packages(["A", "B"]))
                self.assertEqual(rows["A"][:2], (["/Game/L"], ["/Game/V"]))
                self.assertEqual(rows["B"], ([], [], []))
                run.reset_mock()
                self.assertEqual(b.of("A").classes["A.X"], ("A.Parent", 7, []))
                run.assert_not_called()

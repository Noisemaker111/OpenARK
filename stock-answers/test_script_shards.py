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

"""Unit tests for native_blood diagnostic helpers (--audit / emitted_names)."""
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "stock-answers"))
sys.path.insert(0, str(ROOT / "client-answers"))

import native_blood as nb


class TestNativeDiagnostics(unittest.TestCase):
    def test_emitted_names_skips_support_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            (out / "widget.blood").write_text(
                "/// @derived ShooterGame.exe A::Foo\npub fn A.foo() {}\n"
                "/// @derived ShooterGame.exe B::Bar\npub fn B.bar() {}\n"
            )
            (out / "widget_tied.blood").write_text("/// @derived ShooterGame.exe C::Ignored\n")
            (out / "classes.blood").write_text("/// @derived ShooterGame.exe D::Ignored\n")
            with mock.patch.object(nb, "OUT", out):
                self.assertEqual(nb.emitted_names(), {"A::Foo", "B::Bar"})

    def test_audit_against_reports_added_removed_and_diffs(self):
        with tempfile.TemporaryDirectory() as tmp:
            ans = Path(tmp) / "out.txt"
            ans.write_text(
                "A::NewOk: asked 2 times, 0 answers differ\n"
                "A::NewDiff: asked 1 times, 1 answers differ\n"
            )
            with mock.patch.object(nb, "emitted_names", side_effect=[{"A::Kept", "A::Lost"}, {"A::Kept", "A::NewOk", "A::NewDiff"}]):
                added, removed, diffs = nb.audit_against("origin/main", str(ans))
            self.assertEqual(added, ["A::NewDiff", "A::NewOk"])
            self.assertEqual(removed, ["A::Lost"])
            self.assertEqual(diffs, [("A::NewDiff", "asked 1 times, 1 answers differ")])


if __name__ == "__main__":
    unittest.main()

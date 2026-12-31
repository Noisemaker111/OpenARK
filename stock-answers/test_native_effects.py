"""Run with the native asker's Python environment. No game files required."""
from collections import Counter
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

from native_effects import ROOT, answers, dependencies
from native_questions import words


def changes(text):
    yield "return", "!" + text
    parts = text.split("|")
    for i, part in enumerate(parts[1:], 1):
        removed = "|".join(parts[:i] + parts[i+1:])
        if not part.startswith(">"):
            yield "write", removed
        elif "::ProcessEvent(" in part:
            yield "script call", removed
            yield "script argument", "|".join(parts[:i] + [part.replace("(", "(1,", 1)] + parts[i+1:])
        elif re.match(r">[A-Za-z0-9_.-]+%21[A-Za-z_]", part):
            yield "import", removed
        elif "@object" in part:
            yield "object call", removed


class NativeEffects(unittest.TestCase):
    def test_scratch(self):
        # Synthetic x64 examples. Accept a local save or a load, reject an argument or return-address
        # store, an indirect call, and a branch that can skip a return and reach a store.
        for code in ("4889442408c3", "488b01c3", "5058c3"):
            self.assertEqual(dependencies(bytes.fromhex(code), 0), set())
        for code in ("488901c3", "48890424c3", "ffd0c3", "7401c3488901c3", "4889442428c3"):
            self.assertIsNone(dependencies(bytes.fromhex(code), 0))

    def test_visible(self):
        # One negative example of every available kind for every function.
        tried = {}
        with tempfile.TemporaryDirectory() as folder:
            pairs, result = (Path(folder) / f for f in ("pairs", "judgments"))
            with pairs.open("w") as out:
                for name, text in answers():
                    encoded = None
                    for kind, wrong in changes(text):
                        if (name, kind) not in tried:
                            tried[name, kind] = None
                            if encoded is None:
                                encoded = " ".join(map(str, words(text)))
                            out.write(f"{encoded}\t{' '.join(map(str, words(wrong)))}\n")
            subprocess.run(["blood", "run", "blood-ark-client/compare-cli", "--", pairs, result], cwd=ROOT, check=True)
            verdicts = result.read_text()
        counts = Counter(kind for _, kind in tried)
        print(counts)
        self.assertEqual(len(counts), 6)
        self.assertEqual(len(verdicts), len(tried))
        self.assertEqual([key for key, v in zip(tried, verdicts) if v != "0"], [])


if __name__ == "__main__":
    unittest.main()

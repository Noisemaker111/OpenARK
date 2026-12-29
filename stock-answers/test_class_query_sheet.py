"""Check the structure of every generated class trial without the private game files."""
from pathlib import Path
import unittest


class ClassQueries(unittest.TestCase):
    def test_trials(self):
        path = Path(__file__).with_name("answers") / "class_queries.tsv"
        original = {}
        pending = None
        for row in path.read_text().splitlines():
            cells = row.split("\t")
            if pending:
                self.assertEqual(cells, pending)
                pending = None
                continue
            if row.startswith(("# ", "! ")):
                continue
            function, package, inputs, outputs = cells
            part, native, field, kind, change, *args = inputs.split()
            default, cooked, changed = outputs.split()
            extra = set()
            while args and "=" in args[-1]:
                name, value = args.pop().split("=")
                self.assertTrue(name and value)
                self.assertNotIn(name, extra)
                self.assertNotEqual(name, field)
                self.assertFalse(field.startswith(name + "."))
                self.assertFalse(name.startswith(field + "."))
                extra.add(name)
            self.assertFalse(any("=" in arg for arg in args))
            key = function, package, part, native, field, kind, change, tuple(args)
            if not extra:
                original[key] = default
            # Extra state cannot replace the full cooked trial or change the constructor.
            self.assertEqual(original.get(key), default, key)
            if cooked != changed:
                pending = ["& " + function, package, field.partition(".")[0]]
        self.assertIsNone(pending)
        self.assertTrue(original)


if __name__ == "__main__":
    unittest.main()

"""Audit every default/cooked/changed trial and every attribution without game files."""
from pathlib import Path
import unittest


class SettingEffects(unittest.TestCase):
    def test_effect_rows(self):
        path = Path(__file__).with_name("answers") / "setting_effects.tsv"
        label, pending = None, None
        seen = set()
        starts = {}
        branches = set()
        for line in path.read_text().splitlines():
            cells = line.split("\t")
            if pending:
                self.assertEqual(cells, pending)
                pending = None
                continue
            if line.startswith("# "):
                label = cells[0][2:]
                self.assertTrue(label.startswith("class.effect."))
                self.assertEqual(cells[2], "default cooked changed")
                continue
            if line.startswith("! "):
                self.assertEqual(len(cells), 2)
                continue
            name, package, args, effects = cells
            self.assertEqual(name, label)
            part, cls, field, kind, change, first, second, third, *control = args.split(" ")
            self.assertEqual(name.rsplit(".", 1)[1], field)
            self.assertIn(change, ("0", "1"))
            self.assertIn(kind, ("bool", "f32", "u8", "u16", "u32", "i32"))
            self.assertNotEqual(first, "=")
            arguments = None
            for frame in (first, second, third):
                if frame == "=":
                    continue
                fields = frame.split("|")
                self.assertIn(fields[0], ("member", "exec"))
                given = tuple(s for s in fields[1:] if not s.startswith((".", "!")))
                if arguments is None:
                    arguments = given
                self.assertEqual(given, arguments)
                self.assertFalse(any(s.startswith("." + field + "=") for s in fields))
            default, cooked, changed = effects.split(" ")
            self.assertTrue(default and cooked and changed)
            # A guard trial must keep the native constructor and arguments.
            key = name, package, part, cls, field, kind, change, arguments
            if control:
                self.assertEqual(len(control), 1)
                other, value = control[0].split("=")
                self.assertRegex(other, r"^\w+$")
                self.assertNotEqual(other, field)
                self.assertRegex(value, r"^(?:T|F|i-?[0-9]+|f[0-9a-f]{8})$")
                self.assertIn(key, starts)
                self.assertNotEqual(cooked, changed)
                self.assertNotIn(key, branches)
                branches.add(key)
                for frame in (first, second, third):
                    self.assertNotIn("|." + other + "=", frame)
            self.assertEqual(starts.setdefault(key, (first, default)), (first, default))
            if cooked != changed:
                pending = ["& " + label, package, field]
                seen.add(label)
        self.assertIsNone(pending)
        self.assertTrue(seen)
        self.assertTrue(branches)


if __name__ == "__main__":
    unittest.main()

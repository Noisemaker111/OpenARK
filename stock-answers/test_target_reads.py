"""Check controller attribution against the actual question batches."""
from collections import defaultdict
from pathlib import Path
import unittest


class ControllerReads(unittest.TestCase):
    def test_controller_and_creature_stay_paired(self):
        owners = {}
        users = defaultdict(set)
        for family in ("targets", "angry_targets"):
            subjects, links = set(), set()
            rows = Path(__file__).with_name("answers") / (family + ".tsv")
            for line in rows.read_text().splitlines():
                cells = line.split("\t")
                if line.startswith("& "):
                    self.assertIn(len(cells), (3, 4))
                    if len(cells) == 4:
                        function, owner, names, subject = cells
                        self.assertTrue(names and owner and subject)
                        self.assertNotEqual(subject, owner)
                        self.assertEqual(owners.setdefault(subject, owner), owner)
                        users[owner].add(subject)
                        links.add((function[2:], subject))
                elif not line.startswith(("# ", "% ", "! ", "@ ")):
                    subjects.add(tuple(cells[:2]))
            self.assertTrue(links)
            self.assertEqual(links, subjects)
        self.assertTrue(any(len(subjects) > 1 for subjects in users.values()))


if __name__ == "__main__":
    unittest.main()

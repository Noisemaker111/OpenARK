import unittest
from evening import score, STEPS


class Evening(unittest.TestCase):
    def test_no_driver(self):
        self.assertEqual(score(lambda: iter(()))["passed"], 0)

    def test_partial_step(self):
        item = {"control": [1]}
        self.assertEqual(score(lambda: [(STEPS[0][0], {0: item}, {0: item})])["passed"], 0)

    def test_two_runs_and_every_region(self):
        def play():
            for i, (name, required) in enumerate(STEPS):
                cases = range(11) if i == 1 else range(1)
                data = {c: {k: [c] for k in required.split()} for c in cases}
                yield name, data, data
        result = score(play)
        self.assertEqual(result["passed"], 1)
        self.assertEqual(result["steps"][1]["status"], "incomplete regions")
        self.assertEqual(result["steps"][2]["status"], "blocked")

    def test_failure_on_second_run(self):
        results = iter([1, 2])
        def play():
            event = {k: [1] for k in STEPS[0][1].split()}
            yield STEPS[0][0], {0: event}, {0: dict(event, control=[next(results)])}
        self.assertEqual(score(play)["passed"], 0)

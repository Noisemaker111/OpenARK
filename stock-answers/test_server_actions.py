"""Run in the native questioner's environment with the private server symbols."""
from pathlib import Path
import tempfile
import unittest

from ark_image import Layouts
from server_blood import action_sheet, decode, share_traces, write_support


class ServerActions(unittest.TestCase):
    def test_shared_traces_preserve_each_branch_and_never_capture_locals(self):
        sequence = ('    heard.call(">Start(${heard.thing(ark_place(1, 0))})")\n'
                    '    heard.call(">End()")\n')
        use = '    heard.call(">Use(${heard.thing(v1)})")\n'
        source = "if enabled {\n" + sequence + use + "} else {\n" + sequence + use + "}\n"
        result = share_traces(source)
        self.assertEqual(result.count("priv fn setting_trace_"), 1)
        self.assertEqual(result.count(use), 2)
        before, helper = result.split("\npriv fn setting_trace_0(mut heard: Heard) {\n")
        self.assertEqual(helper, sequence + "}\n")
        self.assertEqual(before.replace("    setting_trace_0(mut heard)\n", sequence), source)

    def test_generated_server_frame_keeps_new_live_writes(self):
        with tempfile.TemporaryDirectory() as directory:
            write_support(Path(directory))
            frame = (Path(directory) / "frame.blood").read_text()
            self.assertEqual(frame.count("if f.live && !paths.is_empty()"), 1)
            self.assertLess(frame.index("if there { return }"), frame.index("if f.live"))
            self.assertLess(frame.index("if f.live"), frame.index("let was = f.find(paths)"))

    def test_enum_lookups_are_independent_of_aggregate_order(self):
        layouts = Layouts()
        for name in ("EName", "EObjectFlags"):
            spelling = "enum " + name
            self.assertFalse(layouts.known(spelling))
            members = layouts.enum(name)
            self.assertTrue(members)
            self.assertFalse(layouts.known(spelling))
            self.assertEqual(layouts.enum(name), members)

    def test_complete_actions_keep_every_trial(self):
        source = Path(__file__).parent / "answers/native-actions.tsv"
        headers, covered, seen = set(), set(), set()
        with source.open() as rows:
            for row in rows:
                name, *cells = row.rstrip("\n").split("\t")
                if name.startswith("# "):
                    headers.add(name[2:])
                elif name.startswith("% "):
                    self.assertEqual(cells[0], cells[1])
                    self.assertGreater(int(cells[0]), 0)
                    covered.add(name[2:])
                else:
                    self.assertTrue(decode(cells[1]))
                    self.assertTrue(decode(cells[2]))
                    seen.add(name)
        self.assertEqual(headers, covered)
        self.assertEqual(headers, seen)
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "actions.tsv"
            action_sheet(source, output, headers)
            self.assertEqual(source.read_bytes(), output.read_bytes())
            with self.assertRaises(ValueError):
                action_sheet(source, output, headers - {min(headers)})
            self.assertEqual(source.read_bytes(), output.read_bytes())


if __name__ == "__main__":
    unittest.main()

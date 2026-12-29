"""Unit tests for native_blood diagnostic helpers (--audit / emitted_names)."""
from pathlib import Path
import os
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "stock-answers"))
sys.path.insert(0, str(ROOT / "client-answers"))

import native_blood as nb


class TestNativeDiagnostics(unittest.TestCase):
    def test_dispatch_keeps_the_first_family_and_distinguishes_overloads(self):
        body = nb.tied_dispatch([("first", ["Z::f", "A::f#2"]), ("second", ["A::f#1", "Z::f"])])
        self.assertIn('"A::f#1",\n    "A::f#2",\n    "Z::f",', body)
        self.assertIn("1u64, 0u64, 0u64,", body)
        self.assertIn("0u64 => first(function, mut f)", body)
        self.assertIn("1u64 => second(function, mut f)", body)
        self.assertNotIn("TIED_NAMES", nb.tied_dispatch([]))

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

    @unittest.skipUnless(hasattr(os, "fork"), "the parallel reader forks workers")
    def test_parallel_cache_keeps_each_result_and_invalidates_changed_symbols(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(nb.image, "KEEP", Path(tmp)), \
                mock.patch.object(nb.image, "PROGRAM", Path(tmp) / "ShooterGame.exe"):
            nb.image.PROGRAM.write_bytes(b"exe")
            pdb = nb.image.PROGRAM.with_suffix(".pdb")
            pdb.write_bytes(b"one")
            cache = nb.Unread()
            names = [f"entry{i}" for i in range(80)]
            made = mock.Mock(why={n: "unreadable" for n in names})
            cache.find(made, names)
            self.assertEqual(nb.Unread().known, made.why)
            self.assertFalse(list(Path(tmp).glob("*.part*")))
            stamp = pdb.stat()
            pdb.write_bytes(b"two")
            os.utime(pdb, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
            self.assertEqual(nb.Unread().known, {})

    def test_previously_emitted_functions_still_run_in_the_ordered_pass(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(nb.image, "KEEP", Path(tmp)), \
                mock.patch.object(nb.image, "PROGRAM", Path(tmp) / "ShooterGame.exe"):
            names = [f"entry{i}" for i in range(80)]
            previous = set(names[::2])
            cache = nb.Unread()
            made = mock.Mock(why={n: "now refused" for n in names})
            with mock.patch.object(nb, "emitted_names", return_value=previous):
                cache.find(made, names)
            # The parent calls made.add unless there is a recorded refusal.
            self.assertEqual([n for n in names if not cache.known.get(n)], names[::2])
            self.assertEqual(set(cache.known), set(names[1::2]))

    def test_failed_function_undoes_only_its_own_fields_types_and_tables(self):
        reader = mock.MagicMock()
        made = nb.Made(reader)
        leaf = nb.Leaf(0, 32, "i", ("before",), None)
        made.field("Player", leaf)
        made.rdata_tables[1] = "one"

        def refuse(builder, meaning):
            builder.field("Player", leaf)
            builder.field("Player", leaf._replace(at=32))
            builder.field("New", leaf)
            builder.rdata_tables[2] = "two"
            raise nb.NotPlain("rejected")

        with mock.patch.object(nb, "Function", refuse):
            self.assertIsNone(made.add("bad"))
        self.assertEqual(made.fields, {"Player": {leaf: "before"}})
        self.assertEqual(made.types, {"Player": "Player"})
        self.assertEqual(made.rdata_tables, {1: "one"})
        self.assertEqual(made.why, {"bad": "rejected"})

    def test_native_flow_meets_loops_and_irreducible_edges(self):
        from native_meaning import Ways, NotPlain

        def ways(edges):
            return Ways(0, {k: ((), v) for k, v in edges.items()}, {})

        # Cross two bit-set word boundaries. The branch arms meet at block 129.
        edges = {i: (i + 1,) for i in range(129)}
        edges.update({0: (1, 129), 129: (130, 131), 130: (129,), 131: ()})
        graph = ways(edges)
        self.assertEqual(graph.meet[0], 129)
        self.assertEqual(graph.meet[129], 131)
        self.assertEqual(graph.loops, {129: ({129, 130}, frozenset({131}))})
        self.assertIsNone(ways({0: (1, 2), 1: (), 2: ()}).meet[0])
        self.assertEqual(ways({0: (0,)}).loops, {0: ({0}, frozenset())})
        with self.assertRaisesRegex(NotPlain, "two ways in"):
            ways({0: (1, 2), 1: (2,), 2: (1,)})

    def test_retained_instructions_preserve_the_decoder_fields(self):
        import capstone
        from capstone import x86
        from native_meaning import Reader
        from types import SimpleNamespace
        md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        md.detail = True
        # Scaled index, segment override, signed displacement, RIP-relative load,
        # conditional jump, immediate, repeated string move and return.
        code = bytes.fromhex("488b448bf0 65488b042530000000 488b0501000000 7505 b878563412 f3a4 c3")
        reader = Reader.__new__(Reader)
        reader.p = SimpleNamespace(md=md)
        reader.a = SimpleNamespace(read=lambda addr, size: code)
        flow = reader.ways(4096, len(code))
        by_address = {i.address: i for block, _ in flow.blocks.values() for i in block}
        original = list(md.disasm(code, 4096))
        self.assertEqual(len(by_address), len(original))
        for i in original:
            kept = by_address[i.address]
            self.assertEqual((i.size, i.mnemonic, bytes(i.prefix)), (kept.size, kept.mnemonic, kept.prefix))
            self.assertEqual(len(i.operands), len(kept.operands))
            for op, saved in zip(i.operands, kept.operands):
                self.assertEqual((op.type, op.size), (saved.type, saved.size))
                if op.type == x86.X86_OP_MEM:
                    m = op.mem
                    self.assertEqual((m.segment, m.base, m.index, m.scale, m.disp), saved.mem)
                elif op.type == x86.X86_OP_REG:
                    self.assertEqual(i.reg_name(op.reg), kept.reg_name(saved.reg))
                else:
                    self.assertEqual(op.imm, saved.imm)

    def test_instruction_stream_stops_at_branch_and_resumes_across_windows(self):
        import capstone
        from types import SimpleNamespace
        md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        md.detail = True
        reader = SimpleNamespace(p=SimpleNamespace(md=md))
        data = bytes.fromhex("90" * 239 + "4889c1" + "75fb" + "c3")
        expected = list(md.disasm(data, 4096))
        actual = list(nb.Reader.along(reader, data, 4096, 4096))
        self.assertEqual([(i.address, i.bytes) for i in expected], [(i.address, i.bytes) for i in actual])
        self.assertEqual(actual[-2].operands[0].imm, expected[-2].operands[0].imm)
        self.assertEqual(list(nb.Reader.along(reader, b"\x0f", 0, 0)), [])
        def decode(code, at):
            yield expected[-1]
            self.fail("read beyond the return")
        reader.p.md = SimpleNamespace(disasm=decode)
        self.assertEqual(next(nb.Reader.along(reader, data, 4096, 4096)).mnemonic, "ret")

    def test_selection_preserves_requested_order_duplicates_and_filter(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(nb, "ROOT", Path(tmp)):
            stock = Path(tmp) / "ark-client-list"
            stock.mkdir()
            (stock / "stock.tsv").write_text("a\tAsk1\nb\tAsk2\na\tOther\na\tAsk1\nb\tAsk3\n")
            answers = Path(tmp) / "client-answers" / "answers"
            answers.mkdir(parents=True)
            (answers / "native-a.tsv").write_bytes(b"# Ask1\tX\r\n# Other\tY\nAsk3\t# Ask3\tignored\n")
            (answers / "native-b.tsv").write_text("# Ask2\tZ\n")
            names = nb.family_names(["b", "a", "empty"], "Ask")
            self.assertEqual(list(names.items()), [("b", ["Ask2"]), ("a", ["Ask1", "Ask1"]), ("empty", [])])

    def test_same_sources_keep_their_dates_and_deleted_family_is_a_loss(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, out = Path(tmp), Path(tmp) / "functions"
            with mock.patch.object(nb, "ROOT", root), mock.patch.object(nb, "OUT", out):
                files = {"sky.blood": "/// @derived ShooterGame.exe A::Sky\n",
                         "sky_tied.blood": "/// @derived ShooterGame.exe O::Ignore\n"}
                nb.write_package(files)
                sky = out / "sky.blood"
                os.utime(sky, (100, 100))
                nb.write_package(files)
                self.assertEqual(sky.stat().st_mtime, 100)
                for args in (["init", "-q"], ["add", "."], ["commit", "-qm", "base"]):
                    subprocess.run(["git", "-c", "user.name=test", "-c", "user.email=test@example.org",
                                    "-c", "core.hooksPath=/dev/null", *args], cwd=root, check=True)
                nb.write_package({"sky.blood": files["sky.blood"].replace("Sky", "Sun")})
                self.assertEqual(nb.emitted_names(), {"A::Sun"})
                sky.unlink()
                self.assertEqual(nb.audit_against("HEAD")[1], ["A::Sky"])


if __name__ == "__main__":
    unittest.main()

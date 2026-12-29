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

    @unittest.skipUnless(hasattr(os, "fork"), "the parallel reader forks workers")
    def test_parallel_meanings_with_state_and_tuple_tasks(self):
        class DictReader:
            def __init__(self):
                self.bodies = {}
                self.assumed = set()
                self.virtual_args = set()
                self.receiver_dependent = False

            def meaning(self, name, receiver=None, self_arg=None):
                idx = int(name.split("_")[-1])
                self.bodies[idx] = idx
                self.assumed = {f"a{idx}"}
                self.virtual_args = {0} if idx % 3 == 0 else set()
                self.receiver_dependent = (idx % 2 == 0)
                if idx % 7 == 0:
                    raise nb.NotPlain(f"stop_{idx}")
                return {"name": name, "receiver": receiver, "self_arg": self_arg}

        tasks = [
            (f"k_{i}", f"fn_{i}", (f"ASub{i}" if i % 4 == 0 else None), None)
            for i in range(60)
        ]
        made = mock.Mock(reader=DictReader())
        with tempfile.TemporaryDirectory() as tmp, \
                mock.patch.object(nb.image, "KEEP", Path(tmp)), \
                mock.patch.object(nb, "native_flow", lambda: None):
            got = nb.parallel_meanings(made, tasks, None, with_state=True)
        self.assertEqual(len(got), 60)
        for key, name, receiver, _ in tasks:
            idx = int(name.split("_")[-1])
            ok, payload = got[key]
            if idx % 7 == 0:
                self.assertFalse(ok)
                self.assertEqual(payload, f"stop_{idx}")
            else:
                self.assertTrue(ok)
                m, assumed, vargs, rdep, name_statics = payload
                self.assertEqual(m, {"name": name, "receiver": receiver, "self_arg": None})
                self.assertEqual(assumed, (f"a{idx}",))
                self.assertEqual(vargs, (0,) if idx % 3 == 0 else ())
                self.assertEqual(rdep, idx % 2 == 0)
                self.assertEqual(name_statics, {})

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

    def test_capstone_stream_matches_disasm_and_handles_nul_bytes(self):
        import capstone
        from types import SimpleNamespace
        from native_meaning import Reader, decoded_instruction
        md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        md.detail = True
        code = bytes.fromhex("488b448bf0 65488b042530000000 488b0500000000 7505 b800000000 f3a4 c3")
        reader = Reader.__new__(Reader)
        reader.p = SimpleNamespace(md=md)
        expected = [decoded_instruction(i, reader.register_name) for i in reader.along(code, 4096, 4096)]
        actual = list(reader.decoded_from(code, 4096, 4096))
        self.assertEqual(
            [(i.address, i.size, i.mnemonic, i.prefix, i.operands) for i in actual],
            [(i.address, i.size, i.mnemonic, i.prefix, i.operands) for i in expected],
        )

    def test_capstone_stream_avoids_redundant_copies_and_revisits(self):
        import capstone
        from types import SimpleNamespace
        from native_meaning import OffTheEnd, Reader, Ways
        md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        md.detail = True
        # Conditional jump to fallthrough, then fallthrough into already-decoded block, plus embedded NUL bytes.
        # 0x1000: test eax,eax (2); je +0 (2) -> targets both 0x1004; 0x1004: mov eax, 0 (5); ret (1)
        code = bytes.fromhex("85c0 7400 b800000000 c3")
        reader = Reader.__new__(Reader)
        reader.p = SimpleNamespace(md=md)
        reader.a = SimpleNamespace(read=lambda addr, size: code, u32=lambda addr: 0)
        flow = reader.ways(0x1000, len(code))
        self.assertEqual(set(flow.blocks), {0x1000, 0x1004})
        self.assertEqual(flow.meet[0x1000], 0x1004)
        self.assertEqual(flow.loops, {})
        # Non-bytes buffer fallback (bytearray) produces the same result and clears cached buffer after ways().
        buf = bytearray(code)
        reader.a = SimpleNamespace(read=lambda addr, size: buf, u32=lambda addr: 0)
        flow_ba = reader.ways(0x1000, len(buf))
        self.assertEqual(set(flow_ba.blocks), {0x1000, 0x1004})
        self.assertIsNone(reader._cs_stream._code)
        self.assertIsNone(reader._cs_stream._buf)
        # Running off the end without a trailing call/ret/jump still raises OffTheEnd.
        trunc = bytes.fromhex("9090")
        reader.a = SimpleNamespace(read=lambda addr, size: trunc, u32=lambda addr: 0)
        with self.assertRaises(OffTheEnd):
            reader.ways(0x2000, len(trunc))
        # Single-block fast path in Ways handles both straight return and self-loop.
        self.assertEqual(Ways(0, {0: ((), ())}, {}).loops, {})
        self.assertEqual(Ways(0, {0: ((), (0,))}, {}).loops, {0: ({0}, frozenset())})
        # stop_at halts iter_from cleanly when hitting an already-decoded address.
        stream = reader._cs_stream
        stopped = list(stream.iter_from(code, 0x1000, 0x1000, stop_at={0x1002}))
        self.assertEqual([i.address for i in stopped], [0x1000])
        self.assertTrue(stream.hit_stop)

    def test_capstone_stream_does_not_alias_shared_ids_across_orders(self):
        import capstone
        from types import SimpleNamespace
        from native_meaning import Reader, _CapstoneStream
        md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        md.detail = True
        # Capstone 5.0.7 assigns id=108,pfx=0 to cmpsb, cmpleps, cmplesd, and cmpless,
        # and id=8,pfx=0xf0000000 to both xacquire and xrelease lock add.
        samples = [
            ("cmpsb", bytes.fromhex("a6")),
            ("cmpleps", bytes.fromhex("0fc284240007000002")),
            ("cmplesd", bytes.fromhex("f2480fc2c102")),
            ("cmpless", bytes.fromhex("f30fc2c102")),
            ("xacquire lock add", bytes.fromhex("f2f00100")),
            ("xrelease lock add", bytes.fromhex("f3f00100")),
        ]
        # Verify alternating orders through both iter_from and actual Reader.ways/scan_ways.
        for order in (samples, list(reversed(samples)), samples[::2] + samples[1::2], samples[1::2] + samples[::2]):
            code = b"".join(raw for _, raw in order) + b"\xc3"
            expected = [i.mnemonic for i in md.disasm(code, 0x3000)]
            self.assertEqual(expected[:-1], [name for name, _ in order])

            reader = Reader.__new__(Reader)
            reader.p = SimpleNamespace(md=md)
            reader.a = SimpleNamespace(read=lambda addr, size, c=code: c, u32=lambda addr: 0)
            flow = reader.ways(0x3000, len(code))
            self.assertIsNotNone(reader._cs_stream._layout)
            ways_mnems = [i.mnemonic for i in flow.blocks[0x3000][0]]
            self.assertEqual(ways_mnems, expected)

            stream = _CapstoneStream(md, reader.register_name)
            iter_mnems = [i.mnemonic for i in stream.iter_from(code, 0x3000, 0x3000)]
            self.assertEqual(iter_mnems, expected)

        # Explicitly verify scan_ways directly (not just fallback) handles aliased pairs back-to-back.
        for a, b in (("a6", "0fc284240007000002"), ("0fc284240007000002", "a6"),
                     ("f2f00100", "f3f00100"), ("f3f00100", "f2f00100")):
            code = bytes.fromhex(a + b + "c3")
            expected = [i.mnemonic for i in md.disasm(code, 0x4000)]
            reader = Reader.__new__(Reader)
            reader.p = SimpleNamespace(md=md)
            reader.a = SimpleNamespace(read=lambda addr, size, c=code: c, u32=lambda addr: 0)
            stream = _CapstoneStream(md, reader.register_name)
            insns, heads, todo, tables, straight = {}, {0x4000}, [0x4000], {}, set()
            self.assertTrue(stream.scan_ways(reader, code, 0x4000, 0x4000 + len(code),
                                             insns, heads, todo, tables, straight))
            self.assertEqual([insns[a_addr].mnemonic for a_addr in sorted(insns)], expected)

    def test_native_refs_matches_python_scan(self):
        import ctypes
        from array import array
        import ark_image as image
        code = bytes.fromhex("9000100000 00000000 0f1f00 0410000000 488b05fc0f0000 c3")
        first, data, held = 0x1000, 0x2000, 0x20
        expected = []
        for shift in range(4):
            at = first + shift
            for far in memoryview(code)[shift:shift + (len(code) - shift) // 4 * 4].cast("i"):
                if data <= at + far + 4 < data + held:
                    expected.append((at + far, at))
                at += 4
        expected.sort()
        scan = image.native_lib().ark_refs
        scan.argtypes = [ctypes.c_void_p, ctypes.c_uint64, ctypes.c_int64, ctypes.c_int64, ctypes.c_int64,
                         ctypes.c_void_p, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_uint64]
        scan.restype = ctypes.c_uint64
        buf = (ctypes.c_uint8 * len(code)).from_buffer_copy(code)
        total = scan(buf, len(code), first, data, held, 0, 0, 0, 0)
        targets = array("q", [0]) * total
        sites = array("q", [0]) * total
        if total:
            scan(buf, len(code), first, data, held, *targets.buffer_info(), *sites.buffer_info())
        self.assertEqual(sorted(zip(targets, sites)), expected)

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

    def test_register_nodes_preserves_unpickled_loop_way_identity(self):
        import pickle
        import native_meaning as nm
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            loop = nm.Loop(0x1000)
            way = nm.node("var", 8, loop, "way", 0)
            loop.vars["way"] = way
            payload = pickle.dumps((way, loop), protocol=5)
        way2, loop2 = pickle.loads(payload)
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            nb.register_nodes((way2, loop2))
            self.assertIs(nm.node("var", 8, loop2, "way", 0), way2)

    def test_add_meaning_rolls_back_all_tables_on_refusal(self):
        import native_meaning as nm
        made = object.__new__(nb.Made)
        made.reader = mock.Mock(assumed=set())
        made.new_fields = []
        made.types = {"A": "A"}
        made.fields = {"A": {}}
        made.methods = {("A", "m"): "A::m"}
        made.names = {"ExistingName": 0}
        made.classes = {"ExistingClass": 0}
        made.symbols = {"ExistingSym": 0}
        made.rdata_tables = {"ExistingTbl": 0}
        made.functions = []
        made.why = {}

        def fail_fn(_made, _m):
            _made.names["LeakedName"] = 1
            _made.classes["LeakedClass"] = 1
            _made.symbols["LeakedSym"] = 1
            _made.methods[("A", "leaked")] = "A::leaked"
            _made.types["LeakedType"] = "LeakedType"
            _made.rdata_tables["LeakedTbl"] = 1
            raise nm.NotPlain("gives a place on the stack")

        with mock.patch.object(nb, "Function", side_effect=fail_fn):
            self.assertIsNone(made.add_meaning("A::Bad", object(), ("assumed",)))
        self.assertEqual(made.why["A::Bad"], "gives a place on the stack")
        self.assertEqual(list(made.names), ["ExistingName"])
        self.assertEqual(list(made.classes), ["ExistingClass"])
        self.assertEqual(list(made.symbols), ["ExistingSym"])
        self.assertEqual(list(made.methods), [("A", "m")])
        self.assertEqual(list(made.types), ["A"])
        self.assertEqual(list(made.rdata_tables), ["ExistingTbl"])

    def test_bind_populates_union_faces_before_lookup(self):
        made = object.__new__(nb.Made)
        made.places = mock.Mock()
        made.places.faces = {}
        face = nb.Leaf(0, 32, "u32", (".Packed",), "")
        written_leaf = nb.Leaf(0, 32, "u32", (".X",), "")
        made.places.of.side_effect = lambda k: made.places.faces.__setitem__(k, [face])
        made.under = mock.Mock(return_value=[written_leaf])
        made.rows = 0
        made.reader = mock.Mock()
        made.field = mock.Mock(return_value="x")
        made.get = mock.Mock(return_value="0u32")
        made.put = mock.Mock(return_value="")
        fn = mock.Mock()
        fn.params = [("this", "this", "FVec", True)]
        fn.m = mock.Mock()
        fn.m.writes = {("this", written_leaf): None}
        fn.m.kinds = {"this": "FVec"}
        fn.m.gives = None
        fn.m.result = None
        fn.gives = None
        fn.touched = {"this": {}}
        fn.used_names = []
        fn.changed = []
        fn.args = []
        fn.loop_puts = []
        made.construct = mock.Mock(return_value="FVec {}")
        made.bind(fn)
        made.places.of.assert_called_once_with("FVec")

    @unittest.skipUnless(hasattr(os, "fork"), "the parallel reader forks workers")
    def test_parallel_meanings_cache_hits_byte_identical_and_invalidates(self):
        import time

        class CountingReader:
            def __init__(self):
                self.bodies = {}
                self.assumed = set()
                self.calls = 0

            def meaning(self, name, receiver=None, self_arg=None):
                self.calls += 1
                time.sleep(0.002)
                idx = int(name.split("_")[-1])
                self.assumed = {f"a{idx}"}
                if idx % 11 == 0:
                    raise nb.NotPlain(f"stop_{idx}")
                return {"name": name, "receiver": receiver, "self_arg": self_arg, "val": idx * 3}

        tasks = [f"fn_{i}" for i in range(60)]
        with tempfile.TemporaryDirectory() as tmp, \
                mock.patch.object(nb.image, "KEEP", Path(tmp)), \
                mock.patch.object(nb.image, "PROGRAM", Path(tmp) / "ShooterGame.exe"), \
                mock.patch.object(nb, "native_flow", lambda: None):
            nb.image.PROGRAM.write_bytes(b"exe")
            pdb = nb.image.PROGRAM.with_suffix(".pdb")
            pdb.write_bytes(b"pdb-v1")

            # Cold run populates the content-addressed MeaningCache.
            reader1 = CountingReader()
            t0 = time.perf_counter()
            first = nb.parallel_meanings(mock.Mock(reader=reader1), tasks, None)
            cold_s = time.perf_counter() - t0
            self.assertEqual(len(first), 60)

            # Warm run returns 100% identical payloads with zero forks and zero meaning() calls.
            reader2 = CountingReader()
            t1 = time.perf_counter()
            with mock.patch.object(os, "fork", side_effect=AssertionError("should not fork on full cache hit")):
                second = nb.parallel_meanings(mock.Mock(reader=reader2), tasks, None)
            warm_s = time.perf_counter() - t1
            self.assertEqual(first, second)
            self.assertEqual(reader2.calls, 0)
            self.assertLess(warm_s, cold_s)

            # Incremental run with 5 new names computes only those 5 inline without forking.
            reader3 = CountingReader()
            extended = tasks + [f"fn_{i}" for i in range(60, 65)]
            with mock.patch.object(os, "fork", side_effect=AssertionError("should not fork for <=40 misses")):
                third = nb.parallel_meanings(mock.Mock(reader=reader3), extended, None)
            self.assertEqual(reader3.calls, 5)
            self.assertEqual({k: third[k] for k in tasks}, first)
            self.assertEqual(third["fn_64"], (True, ({"name": "fn_64", "receiver": None, "self_arg": None, "val": 192}, ("a64",))))

            # Changing the PDB content (even with same mtime) invalidates the cache automatically.
            stamp = pdb.stat()
            pdb.write_bytes(b"pdb-v22")
            os.utime(pdb, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
            self.assertEqual(nb.MeaningCache().known, {})

            # Changing the reader source hash invalidates the cache automatically.
            fp_before = nb.reader_fingerprint()
            with mock.patch.object(nb, "READER_MODULES", nb.READER_MODULES[:-1]):
                fp_after = nb.reader_fingerprint()
            self.assertNotEqual(fp_before, fp_after)

            # Truncated tail in the cache file is ignored while preserving valid earlier batches.
            cache = nb.MeaningCache()
            cache.append([(("fn_0", None, None), True, ({"ok": 1}, ()))])
            with cache.path.open("ab") as f:
                f.write(b"\x80\x05corrupt-tail")
            reloaded = nb.MeaningCache()
            self.assertEqual(reloaded.known[("fn_0", None, None)], (True, ({"ok": 1}, ())))


if __name__ == "__main__":
    unittest.main()

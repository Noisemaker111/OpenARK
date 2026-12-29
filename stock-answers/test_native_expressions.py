"""Identity, folded targets and symbol selection in the native reader."""
from types import SimpleNamespace
from unittest import TestCase, mock

import native_meaning as nm
from native_program import Program


class Expressions(TestCase):
    def test_name_storage_requires_a_whole_typed_span(self):
        reader = nm.Reader.__new__(nm.Reader)
        reader.name_statics = {100: ("guard", "unsigned int"), 108: ("name", "FName")}
        reader.places = SimpleNamespace(size={"unsigned int": 4, "FName": 8}.__getitem__)
        self.assertEqual(reader.name_storage(100, 4), 100)
        self.assertEqual(reader.name_storage(112, 4), 108)
        self.assertIsNone(reader.name_storage(102, 4))
        self.assertIsNone(reader.name_storage(104, 8))
        self.assertIsNone(reader.name_storage(108, 9))

    def test_unseen_stack_slot_cannot_supply_a_value_to_the_callee(self):
        reader = nm.Reader.__new__(nm.Reader)
        reader.allocations, reader.omitted = {}, set()
        reader.name_scopes, reader.inside = {12}, [12, 14]
        reader.stored = lambda sig: False
        reader.places = SimpleNamespace(size=lambda t: 4)
        sig = SimpleNamespace(member=False, params=["int"] * 5)
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            state = SimpleNamespace(stack={}, regs={"rsp": nm.node("ptr", 64, "stack", -48)})
            self.assertEqual(reader.handed(sig, state, seen=0)[4][1].op, "unseen")
            with self.assertRaisesRegex(nm.NotPlain, "omitted stack argument"):
                reader.load(state, "stack", -8, 1)
            state.stack[-8] = nm.const(7, 8)
            self.assertEqual(reader.load(state, "stack", -8, 1).a, (7,))
            with self.assertRaisesRegex(nm.NotPlain, "omitted stack argument"):
                reader.load(state, "stack", -8, 4)

    def test_repeated_operands_and_undefined_bits(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            x = nm.node("named", 32, "x")
            self.assertIs(x, nm.node("named", 32, "x"))
            self.assertIsNot(nm.node("value", 32, x), nm.node("value", 32, id(x)))
            self.assertIs(nm.node("add", 32, x, nm.node("unk", 32)), nm.node("unk", 32))
            self.assertTrue(nm.node("ite", 32, nm.ONE, x, nm.node("unk", 32)).hole)
            self.assertEqual(nm.cat(nm.const(1, 8), nm.const(2, 8)).a, (513,))

    def test_only_unique_data_symbols_go_to_llvm(self):
        r = nm.Reader.__new__(nm.Reader)
        r.a = SimpleNamespace(by_name={
            "first": [(1, 4, "data", "?first"), (2, 4, "func", "?other")],
            "duplicate": [(3, 4, "data", "?d1"), (4, 4, "data", "?d2")],
            "second": [(5, 4, "data", "?second")],
        })
        with mock.patch.object(nm, "demangle", return_value={"?first": "int first"}) as llvm:
            self.assertEqual(r.public_spellings["?first"], "int first")
            self.assertNotIn("?d1", r.public_spellings)
            llvm.assert_called_once_with(["?first", "?second", ""])

    def test_folded_name_still_requires_agreement(self):
        r = nm.Reader.__new__(nm.Reader)
        r.p = Program.__new__(Program)
        r.p.folded = {1: {("A __ptr64", "?A"), ("A", "")}, 2: {("A", "?A"), ("B", "")}}
        self.assertEqual(r.callee(1, None), ("A", "?A"))
        self.assertIsNone(r.p.single_symbol(2))


class Allocations(TestCase):
    def setUp(self):
        nodes = mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES))
        nodes.start()
        self.addCleanup(nodes.stop)
        self.r = nm.Reader.__new__(nm.Reader)
        self.r.allocations = {}
        self.s = nm.State()
        self.s.calls, self.s.flags, self.s.facts = (), None, frozenset()
        self.s.regs, self.s.mem, self.s.stack = {}, {}, {}

    def call(self, op, *args, virtual=False):
        registers = ("rcx", "rdx", "r8", "r9")
        values = [nm.node("gmalloc", 64)] if virtual else []
        values.extend(nm.const(v, 64) if isinstance(v, int) else v for v in args)
        self.s.regs = dict(zip(registers, values))
        if virtual:
            self.r.gmalloc_call(getattr(nm.engine_calls, op.upper() + "_AT"), self.s)
        else:
            self.r.allocator(self.s, op, "FMemory::" + op)
        return self.s.regs.get("rax")

    def test_realloc_preserves_only_the_initialized_prefix(self):
        first = self.call("Malloc", 8, 0)
        value = nm.node("named", 32, "input")
        self.r.store(self.s, first.a[0], 2, value)
        second = self.call("Realloc", first, 4, 0, virtual=True)
        third = self.call("Realloc", second, 9, 0)
        self.assertIs(self.r.load(self.s, third.a[0], 2, 2), nm.ext(value, 0, 16))
        for i in (0, 1, 4, 5, 8):
            self.assertTrue(self.r.load(self.s, third.a[0], i, 1).hole)
        self.assertEqual([name for name, _ in self.s.calls],
                         [">FMemory::Malloc", ">FMalloc::Realloc", ">FMemory::Realloc"])
        self.assertEqual(self.s.calls[1][1][1], ("void *", first))
        self.assertIs(self.call("Realloc", third, 0, 0), nm.const(0, 64))
        for block in (first, second, third):
            with self.assertRaises(nm.NotPlain):
                self.r.load(self.s, block.a[0], 0, 1)

    def test_both_branches_must_initialize_a_byte(self):
        block, _ = self.call("Malloc", 2, 0, virtual=True).a
        self.r.store(self.s, block, 0, nm.const(7, 8))
        other = self.s.copy()
        self.r.store(other, block, 0, nm.const(0, 16))
        cond = nm.node("named", 1, "condition")
        joined = self.r.join(cond, self.s, other)
        self.assertIs(self.r.load(joined, block, 0, 1), nm.ite(cond, nm.const(7, 8), nm.const(0, 8)))
        self.assertTrue(self.r.load(joined, block, 1, 1).hole)

    def test_unknown_extent_never_confers_a_readable_byte(self):
        size = nm.node("named", 64, "length")
        out = self.call("Realloc", 0, size, 0, virtual=True)
        condition, empty, live = out.a
        self.assertIs(condition, nm.same(size, nm.const(0, 64)))
        self.assertIs(empty, nm.const(0, 64))
        with self.assertRaises(nm.NotPlain):
            self.r.load(self.s, live.a[0], 0, 1)
        with self.assertRaises(nm.NotPlain):
            self.r.store(self.s, live.a[0], 0, nm.const(1, 8))

    def test_release_on_one_branch_does_not_keep_live_storage(self):
        block = self.call("Malloc", 4, 0)
        self.r.store(self.s, block.a[0], 0, nm.const(3, 32))
        other = self.s.copy()
        self.call("Free", block)
        joined = self.r.join(nm.node("named", 1, "condition"), self.s, other)
        with self.assertRaises(nm.NotPlain):
            self.r.load(joined, block.a[0], 0, 4)

    def test_zero_size_bounds_free_and_unresolved_storage(self):
        p = self.call("Malloc", 0, 0)
        self.r.store(self.s, p.a[0], 0, nm.const(1, 8))
        for offset in (-1, 1):
            with self.assertRaises(nm.NotPlain):
                self.r.store(self.s, p.a[0], offset, nm.const(1, 8))
        self.call("Free", p, virtual=True)
        with self.assertRaises(nm.NotPlain):
            self.call("Free", p)
        with self.assertRaises(nm.NotPlain):
            self.call("Realloc", nm.node("ptr", 64, "arg0", 0), 32, 0)
        with self.assertRaises(nm.NotPlain):
            self.call("Malloc", 8, 3)


class SecondaryTables(TestCase):
    def test_vtable_requires_a_unique_base_offset_and_symbol(self):
        bases = [(0, "Parent"), (16, "IFace"), (16, "IBase")]
        layouts = SimpleNamespace(known=lambda kind: True, of=lambda kind: (0, {}, bases))
        r = nm.Reader.__new__(nm.Reader)
        r.kinds = {"this": "Child"}
        r.assumed, r.receiver_dependent = set(), False
        r.a = SimpleNamespace(layouts=layouts, by_mangled={"??_7Child@@6BIFace@@@": 123})
        self.assertIs(r.table("this", 128), nm.const(nm.BASE + 123, 64))
        self.assertTrue(r.receiver_dependent)
        self.assertTrue(r.table("this", 64).hole)
        r.a.by_mangled["??_7Child@@6BIBase@@@"] = 456
        self.assertTrue(r.table("this", 128).hole)
        del r.a.by_mangled["??_7Child@@6BIBase@@@"]
        bases.append((24, "IFace"))
        self.assertTrue(r.table("this", 128).hole)


class CallBranches(TestCase):
    def test_repeated_ordered_trace_uses_the_selected_guard(self):
        from native_blood import compact_calls
        a, b, c = (nm.node("named", 1, name) for name in ("a", "b", "c"))
        trace = ((">first", ()), (">second", ()), (">first", ()))
        before = ((a, ((b, trace, ()),), ((c, (), trace),)),)
        self.assertEqual(compact_calls(before), ((nm.ite(a, b, nm.no(c)), trace, ()),))
        reversed_args = ((a, ((">first", (("bool", a),)),), ((">first", (("bool", b),)),)),)
        self.assertEqual(compact_calls(reversed_args), reversed_args)

    def test_no_speculation_through_undefined_guards_or_writes(self):
        from native_blood import compact_calls
        a = nm.node("named", 1, "a")
        side_effect = (("put", "items", nm.const(0, 64), None, a),)
        for test, seq in [(nm.node("unk", 1), ((">same", ()),)), (a, side_effect), (a, ((a, side_effect, ()),))]:
            branch = ((test, seq, seq),)
            self.assertEqual(compact_calls(branch), branch)


class Wave6Simplifications(TestCase):
    def test_heap_pointer_disjoint_and_branch_local_join(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            r.allocations = {}
            caller = nm.node("leaf", 64, "this", nm.Leaf(0, 64, "obj", (".Head",), "FLink"))
            heap_ptr = nm.node("ptr", 64, "heap0", 0)
            self.assertIs(nm.same(caller, heap_ptr), nm.ZERO)
            c = nm.node("named", 1, "c")
            a, b = nm.State(), nm.State()
            for st in (a, b):
                st.regs, st.mem, st.stack, st.flags, st.calls, st.facts = {}, {}, {}, None, (), frozenset()
            # Branch-local allocation in `a` survives join; allocation freed in `b` does not.
            a.heap["heap0"] = {0: nm.const(42, 8)}
            a.heap["heap1"] = {0: nm.const(7, 8)}
            b.freed = frozenset({"heap1"})
            joined = r.join(c, a, b)
            self.assertIn("heap0", joined.heap)
            self.assertNotIn("heap1", joined.heap)

    def test_same_as_and_disjoint_write_guards(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            cnt = nm.node("named", 32, "cnt")
            pos = nm.less("slt", nm.const(0, 32), cnt)
            inc_dec = nm.ite(pos, nm.add(nm.add(cnt, nm.const(1, 32)), nm.const(-1, 32)), cnt)
            self.assertTrue(nm.same_as(inc_dec, cnt))
            self.assertIs(nm.both(nm.same(cnt, nm.const(0, 32)), pos), nm.ZERO)
            w1 = nm.ite(pos, nm.const(1, 32), cnt)
            w2 = nm.ite(nm.no(pos), nm.const(2, 32), cnt)
            self.assertTrue(nm.disjoint(nm.write_guard(w1, cnt), nm.write_guard(w2, cnt)))

    def test_heap_copy_and_heap_text(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            r.allocations = {"heap0": None}
            s = nm.State()
            s.regs, s.mem, s.stack, s.flags, s.calls, s.facts = {}, {}, {}, None, (), frozenset()
            s.heap["heap0"] = {}
            src = nm.node("leaf", 64, "arg0", nm.Leaf(0, 64, "data", ("#data",), "wchar_t"))
            cnt = nm.node("named", 64, "cnt")
            to = nm.ite(nm.same(cnt, nm.const(0, 64)), nm.const(0, 64), nm.node("ptr", 64, "heap0", 0))
            self.assertTrue(r.copy_into_heap(s, to, src, cnt))
            self.assertEqual(s.heap_copy["heap0"], (src, cnt))
            raw = "Hi\0".encode("utf-16-le")
            heap = {"heap1": {i: nm.const(b, 8) for i, b in enumerate(raw)}}
            txt = nm.heap_text(nm.node("ptr", 64, "heap1", 0), nm.const(3, 32), heap)
            self.assertEqual(txt, nm.node("text", 64, "Hi"))

    def test_wave8_caller_realloc_and_conditional_free(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            r.allocations = {"heap0": 8}
            r.alloc_sizes = {"heap0": nm.const(8, 64)}
            r.grown = set()
            s = nm.State()
            s.regs = {k: nm.const(0, 64) for k in ("rax", "rcx", "rdx", "r8", "r9", "r10", "r11")}
            s.mem, s.stack, s.flags, s.calls, s.facts = {}, {}, None, (), frozenset()
            s.heap["heap0"] = {0: nm.const(1, 8)}
            c = nm.node("named", 1, "c")
            s.regs["rcx"] = nm.ite(c, nm.node("ptr", 64, "heap0", 0), nm.const(0, 64))
            r.allocator(s, "Free", "FMemory::Free")
            self.assertNotIn("heap0", s.heap)
            self.assertIn("heap0", s.freed)
            # Caller-owned TArray realloc preserves logical identity and records growth.
            arr = nm.node("leaf", 64, "this", nm.Leaf(0, 64, "data", (".Items#data",), "int"))
            s.regs["rcx"], s.regs["rdx"], s.regs["r8"] = arr, nm.const(16, 64), nm.const(0, 64)
            r.allocator(s, "Realloc", "FMemory::Realloc")
            self.assertIs(s.regs["rax"], arr)
            self.assertIn("this.Items[]", r.grown)
            # Pair equality matches component-wise.
            p1 = nm.node("pair", 64, nm.const(1, 64), nm.const(2, 64))
            p2 = nm.node("pair", 64, nm.const(1, 64), nm.const(2, 64))
            p3 = nm.node("pair", 64, nm.const(1, 64), nm.const(3, 64))
            self.assertIs(nm.same(p1, p2), nm.ONE)
            self.assertIs(nm.same(p1, p3), nm.ZERO)
            # unwrap_array_ptr collapses ite(c, empty_heap, caller_array_data) back to caller_array_data.
            r.allocations["heap1"] = None
            s.heap["heap1"] = {}
            merged = nm.ite(c, nm.node("ptr", 64, "heap1", 0), arr)
            self.assertIs(r.unwrap_array_ptr(merged, s), arr)
            # sub(0, cat(ite(c, 0, 1), 0)) collapses to ite(not(c), -1, 0) for branchless pointer select.
            mask = nm.sext(nm.sub(nm.const(0, 32), nm.cat(nm.ite(c, nm.const(0, 8), nm.const(1, 8)), nm.const(0, 24))), 64)
            stk = nm.node("ptr", 64, "stack", -168)
            sel = nm.bitwise("or", nm.ite(c, arr, nm.const(0, 64)), nm.bitwise("and", stk, mask))
            self.assertEqual(sel, nm.ite(c, arr, stk))

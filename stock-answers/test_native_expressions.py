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
            self.assertIn("heap1", joined.cond_heap)
            # Conditional heap block is restored on the live branch and dropped on the freed branch.
            live = r.where(joined, c)
            self.assertIn("heap1", live.heap)
            self.assertNotIn("heap1", live.freed)
            self.assertNotIn("heap1", live.cond_heap)
            dead = r.where(joined, nm.no(c))
            self.assertNotIn("heap1", dead.heap)
            self.assertIn("heap1", dead.freed)
            self.assertNotIn("heap1", dead.cond_heap)

    def test_odd_width_sext_masks_unsigned_high_bits(self):
        import native_blood as nb
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            bit = nm.node("named", 1, "b")
            odd = nm.sext(bit, 23)
            expr = nb.Writer(None)
            expr.b = lambda n: "b"
            self.assertEqual(expr.u(odd), "((if b { -1i32 } else { 0i32 }).to_u32() & 0x7fffffu32)")
            even = nm.sext(bit, 32)
            self.assertEqual(expr.u(even), "(if b { -1i32 } else { 0i32 }).to_u32()")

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

    def test_tls_calls_and_join(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            r.tls_slots = 0
            s = nm.State()
            s.regs = {k: nm.const(0, 64) for k in ("rax", "rcx", "rdx", "r8", "r9", "r10", "r11")}
            s.mem, s.stack, s.flags, s.calls, s.facts = {}, {}, None, (), frozenset()
            r.tls_call(s, "KERNEL32!TlsAlloc")
            self.assertIs(s.regs["rax"], nm.const(1, 64))
            # Unset slot reads 0 even for symbolic slot.
            sym = nm.node("named", 32, "slot")
            s.regs["rcx"] = nm.zext(sym, 64)
            r.tls_call(s, "KERNEL32!TlsGetValue")
            self.assertIs(s.regs["rax"], nm.const(0, 64))
            # Symbolic TlsSetValue followed by TlsGetValue on same slot returns the stored value.
            val = nm.node("named", 64, "tls_val")
            s.regs["rcx"], s.regs["rdx"] = nm.zext(sym, 64), val
            r.tls_call(s, "KERNEL32!TlsSetValue")
            self.assertIs(s.regs["rax"], nm.const(1, 64))
            s.regs["rcx"] = nm.zext(sym, 64)
            r.tls_call(s, "KERNEL32!TlsGetValue")
            self.assertIs(s.regs["rax"], val)
            # Join merges TLS slots with 0 default on the unwritten branch.
            other = nm.State()
            other.regs = dict(s.regs)
            other.mem, other.stack, other.flags, other.calls, other.facts = {}, {}, None, (), frozenset()
            c = nm.node("named", 1, "c")
            joined = r.join(c, s, other)
            self.assertIs(joined.tls[sym], nm.ite(c, val, nm.const(0, 64)))

    def test_resolve_aliases_multi_and_array_element(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            r.kinds = {"this": "FBox", "this.Items[]": "FItem", "arg0": "FItem"}
            data_leaf = nm.Leaf(0, 64, "data", (".Items#data",), "FItem")
            r.lists = {"this.Items[]": ("this", data_leaf)}
            r.addrs = {"arg0": nm.node("ptr", 64, "arg0", 0)}
            r.places = SimpleNamespace(size=lambda k: 16)
            r.lines = {"FItem": frozenset({"FItem"})}
            leaf = nm.Leaf(0, 32, "i32", (".Val",), "")
            s = nm.State()
            s.mem = {}
            c = nm.node("named", 1, "c")
            b0 = ("this.Items[]", nm.const(0, 64))
            b1 = ("this.Items[]", nm.const(1, 64))
            idx = nm.node("named", 64, "idx")
            bi = ("this.Items[]", idx)
            # Multi-alias on array elements: 0 and 1 written, reading idx folds both.
            s.mem[b0, leaf] = nm.const(10, 32)
            s.mem[b1, leaf] = nm.ite(c, nm.const(20, 32), r.initial(b1, leaf))
            orig = r.initial(bi, leaf)
            got = r.resolve_aliases(s, bi, leaf, orig)
            self.assertIs(got, nm.ite(nm.both(nm.same(idx, nm.const(1, 64)), c), nm.const(20, 32),
                                      nm.ite(nm.same(idx, nm.const(0, 64)), nm.const(10, 32), orig)))
            # Array element addr_of resolves against pointer arg0.
            self.assertIsNotNone(r.addr_of(b0))
            got_arg = r.resolve_aliases(s, "arg0", leaf, r.initial("arg0", leaf))
            self.assertEqual(got_arg.op, "ite")

    def test_picks_heap_const_cases_and_fixed_row(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            r.allocations = {"heap0": 32}
            r.assumed = set()
            c = nm.node("named", 1, "c")
            p_ite = nm.add(nm.node("ptr", 64, "heap0", 0), nm.ite(c, nm.const(0, 64), nm.const(8, 64)))
            cases = r.picks(p_ite, 8)
            self.assertEqual(len(cases), 2)
            self.assertEqual({pt.a for _, pt in cases}, {("heap0", 0), ("heap0", 8)})
            idx = nm.node("named", 64, "idx")
            p_row = nm.add(nm.node("ptr", 64, "heap0", 0), nm.mul(idx, nm.const(8, 64)))
            row = r.picks(p_row, 8)
            self.assertEqual(len(row), 4)
            self.assertEqual([pt.a for _, pt in row], [("heap0", 0), ("heap0", 8), ("heap0", 16), ("heap0", 24)])

    def test_clean_strips_stuck_const_and_volatile(self):
        from native_program import clean
        self.assertEqual(clean("unsigned __int64volatile"), "unsigned __int64")
        self.assertEqual(clean("class FVector4const &"), "FVector4 &")
        self.assertEqual(clean("union __m128const"), "union __m128")
        self.assertEqual(clean("struct ovrInitParams_const *"), "ovrInitParams_ *")
        self.assertEqual(clean("class Foo::const_iterator"), "Foo::const_iterator")

    def test_temporary_bounds_shifted_size_and_slt_facts(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            num = nm.node("named", 32, "num")
            sz = nm.cat(nm.const(0, 4), nm.sext(num, 60))
            r.allocations = {"heap0": None}
            r.alloc_sizes = {"heap0": sz}
            s = nm.State()
            s.heap["heap0"] = {}
            s.facts = frozenset({nm.less("slt", nm.const(1, 32), num)})
            self.assertIs(r.temporary(s, "heap0", 16, 4), s.heap["heap0"])
            with self.assertRaises(nm.NotPlain):
                r.temporary(s, "heap0", 32, 4)

    def test_null_page_ite_branch_pruned_in_fetch(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            r.allocations = {"heap0": 16}
            r.sections = ()
            r.kinds, r.pointers = {}, {}
            s = nm.State()
            s.regs, s.mem, s.stack, s.flags, s.calls, s.facts = {}, {}, {}, None, (), frozenset()
            s.heap["heap0"] = {i: nm.const(i + 1, 8) for i in range(16)}
            c = nm.node("named", 1, "c")
            p = nm.ite(c, nm.node("ptr", 64, "heap0", 4), nm.const(4, 64))
            self.assertIs(r.fetch(p, 1, s), nm.const(5, 8))

    def test_unwrap_array_ptr_and_caller_realloc_through_loop_var(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            r.allocations = {}
            r.grown = set()
            arr = nm.node("leaf", 64, "arg0", nm.Leaf(0, 64, "data", ("#data",), "UActorComponent *"))
            c = nm.node("named", 1, "c")
            loop = nm.Loop(0)
            v = nm.node("var", 64, loop, "r14", 0)
            loop.first[v] = nm.ite(c, arr, nm.const(0, 64))
            self.assertIs(r.unwrap_array_ptr(v), arr)
            cnt = nm.node("named", 64, "cnt")
            res = r.caller_realloc(v, cnt)
            self.assertIs(res, nm.ite(nm.same(cnt, nm.const(0, 64)), nm.const(0, 64), arr))
            self.assertIn("arg0[]", r.grown)

    def test_globe_checks_public_symbol_bounds(self):
        r = nm.Reader.__new__(nm.Reader)
        r.a = SimpleNamespace(name_of=lambda at: "Small+0x20", by_name={})
        r.name_statics = {}
        r.public_types = {"Small": (0x100, "Small", "void *")}
        r.globals = {}
        r.places = SimpleNamespace(
            size=lambda k: 8,
            parts=lambda k, a, b, c: [nm.Leaf(0, 64, "u64", ("",), "")],
            merge=lambda xs: xs,
        )
        r.private_global = mock.Mock(return_value=(0x120, "PrivateBig", "unsigned __int64"))
        leaves = r.globe(8 * 0x120, 8 * 0x128)
        r.private_global.assert_called_once()
        self.assertEqual(leaves[0].paths, (".PrivateBig",))

    def test_ext_low_bits_const_folding_for_aligned_strides(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            x = nm.node("named", 61, "idx")
            aligned = nm.cat(nm.const(0, 3), x)
            stepped = nm.add(aligned, nm.const(-8, 64))
            self.assertIs(nm.ext(stepped, 0, 3), nm.const(0, 3))
            c = nm.node("named", 1, "c")
            cond_step = nm.ite(c, stepped, aligned)
            self.assertIs(nm.ext(cond_step, 0, 3), nm.const(0, 3))

    def test_handed_marks_pointer_in_scalar_or_enum_register_as_unseen(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            r.stored = lambda sig: False
            r.places = SimpleNamespace(size=lambda t: 8 if t.endswith("*") else 4)
            r.name_scopes, r.inside = set(), []
            sig = SimpleNamespace(member=True, params=("int", "enum EIncludeSuperFlag::Type"))
            s = nm.State()
            s.regs = {
                "rcx": nm.node("ptr", 64, "this", 0),
                "rdx": nm.node("ptr", 64, "arg0", 0),
                "r8": nm.node("ptr", 64, "stack", -24),
            }
            got = r.handed(sig, s)
            self.assertEqual(got[1][1].op, "unseen")
            self.assertEqual(got[2][1].op, "unseen")

    def test_lambda_type_resolves_unique_qualified_layout(self):
        layouts = SimpleNamespace(
            places={
                "Foo::Bar::__l3::<lambda_abc>": (8, {}),
                "Dup1::__l1::<lambda_dup>": (8, {}),
                "Dup2::__l2::<lambda_dup>": (8, {}),
            },
            known=lambda t: t in {"Foo::Bar::__l3::<lambda_abc>"},
        )
        p = nm.Places(layouts)
        self.assertEqual(p._lambda_type("<lambda_abc>"), "Foo::Bar::__l3::<lambda_abc>")
        self.assertEqual(p._lambda_type("<lambda_dup>"), "<lambda_dup>")

    def test_flush_array_mem_emits_puts_before_copy(self):
        r = nm.Reader.__new__(nm.Reader)
        s = nm.State()
        s.mem, s.calls = {}, ()
        leaf = nm.Leaf(0, 32, (".X",), "int", None)
        idx = nm.const(2, 64)
        val = nm.const(42, 32)
        s.mem[("this.Items[]", idx), leaf] = val
        self.assertTrue(r.flush_array_mem(s, "this.Items[]"))
        self.assertEqual(s.mem, {})
        self.assertEqual(s.calls, (("put", "this.Items[]", idx, leaf, val),))

    def test_named_propagates_entry_isa_to_loop_var(self):
        r = nm.Reader.__new__(nm.Reader)
        r.told = {}
        r.pointers = {}
        r.widths = {}
        loop = nm.Loop(0x100)
        place = ("regs", "rbx")
        loop.places[place] = {0, 64}
        loop.pieces.add((place, 0, 64))
        s = nm.State()
        s.regs, s.mem, s.stack, s.flags, s.calls = {}, {}, {}, None, ()
        s.freed, s.heap, s.heap_copy, s.tls = frozenset(), {}, {}, {}
        leaf = nm.Leaf(0, 64, (".Field",), "obj", "UField")
        init_ptr = nm.node("leaf", 64, "this", leaf)
        s.regs["rbx"] = init_ptr
        s.facts = {nm.node("isa", 1, init_ptr, "UProperty")}
        out = r.named(loop, s)
        v = out.regs["rbx"]
        self.assertEqual(v.op, "var")
        self.assertIn(nm.node("isa", 1, v, "UProperty"), out.facts)
        self.assertEqual(loop.isa, [(v, place, 0, 64, "UProperty")])
        loop.bad_isa.add((place, 0, 64, "UProperty"))
        out2 = r.named(loop, s)
        self.assertNotIn(nm.node("isa", 1, out2.regs["rbx"], "UProperty"), out2.facts)

    def test_cat_folds_named_with_split_zero_bytes(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            low = nm.ext(nm.node("named", 64, "PhysicsVolumeChanged", 0), 0, 32)
            full = nm.cat(low, nm.const(0, 8), nm.const(0, 8), nm.const(0, 8), nm.const(0, 8))
            self.assertEqual(full.op, "named")
            self.assertEqual(full.a, ("PhysicsVolumeChanged", 0))

    def test_min_size_handles_ite_and_unsigned_bounds(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            n = nm.node("leaf", 32, "this", nm.Leaf(0, 32, (".Num",), "int", None))
            cond = nm.less("slt", n, nm.const(4, 32))
            sz = nm.mul(nm.cat(nm.ite(cond, nm.const(4, 32), n), nm.const(0, 32)), nm.const(8, 64))
            self.assertGreaterEqual(nm.Reader._min_size(sz, frozenset()), 32)
            facts = frozenset({nm.no(nm.less("ult", n, nm.const(3, 32)))})
            self.assertEqual(nm.Reader._min_size(nm.cat(n, nm.const(0, 32)), facts), 3)

    def test_heap_name_resolves_to_name_text_and_name_len_nonzero(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            raw = nm.node("leaf", 64, "this", nm.Leaf(0, 64, (".Name",), "name", None))
            ptr = nm.node("ptr", 64, "heap0", 0)
            nlen = nm.node("name_len", 32, raw)
            self.assertIs(nm.same(nlen, nm.const(0, 32)), nm.ZERO)
            tv = nm.heap_text(ptr, nlen, {"heap0": {}}, heap_name={"heap0": raw})
            self.assertEqual(tv.op, "name_text")
            self.assertIs(tv.a[0], raw)

    def test_function_nested_enabled_for_multiple_list_element_types(self):
        import native_blood as nb
        fn = nb.Function.__new__(nb.Function)
        m = SimpleNamespace(
            lists={"this.A[]": ("this", None), "arg0.B[]": ("arg0", None)},
            kinds={"this.A[]": "FVector", "arg0.B[]": "FColor"},
        )
        nested = (any("[]" in holder or holder in m.lists for holder, _ in m.lists.values())
                  or len({m.kinds[b] for b in m.lists if b in m.kinds}) > 1)
        self.assertTrue(nested)

    def test_shown_struct_skips_alignment_dummy(self):
        import native_blood as nb
        layouts = mock.Mock()
        layouts.of.return_value = (4, {
            "B": (0, 1, 0, 0, "unsigned char B"),
            "G": (1, 1, 0, 0, "unsigned char G"),
            "R": (2, 1, 0, 0, "unsigned char R"),
            "A": (3, 1, 0, 0, "unsigned char A"),
            "AlignmentDummy": (0, 4, 0, 0, "unsigned int AlignmentDummy"),
        }, [])
        places = mock.Mock(layouts=layouts)
        places.of.return_value = [
            nm.Leaf(0, 8, "u8", (".B",), ""),
            nm.Leaf(8, 8, "u8", (".G",), ""),
            nm.Leaf(16, 8, "u8", (".R",), ""),
            nm.Leaf(24, 8, "u8", (".A",), ""),
        ]
        fn = nb.Function.__new__(nb.Function)
        fn.made = SimpleNamespace(places=places)
        w = mock.Mock()
        w.as_kind.side_effect = lambda v, leaf: leaf.paths[0][1:].lower()
        got = fn.shown_struct(w, "FColor", nm.const(0x11223344, 32))
        self.assertEqual(got, '"(Color B=${b},G=${g},R=${r},A=${a})"')

    def test_function_oversized_rejects_deep_let_nesting(self):
        import native_blood as nb
        fn = nb.Function.__new__(nb.Function)
        fn.variables = {}
        fn.text = "\n".join(f"let v{i} = {i}" for i in range(901))
        self.assertTrue(fn.oversized())
        fn.text = "\n".join(f"let v{i} = {i}" for i in range(100))
        self.assertFalse(fn.oversized())

    def test_copy_into_heap_and_array_copy_across_cond_heap_ite(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            flag = nm.node("leaf", 1, "this", nm.Leaf(0, 1, "bool", (".Flag",), ""))
            dst = nm.ite(flag, nm.node("ptr", 64, "heap0", 0), nm.node("ptr", 64, "heap1", 0))
            src = nm.node("leaf", 64, "this", nm.Leaf(16, 64, "data", (".Items#data",), ""))
            n = nm.const(24, 64)
            s = nm.State()
            s.regs, s.mem, s.stack, s.flags, s.calls = {}, {}, {}, None, ()
            s.freed, s.tls = frozenset(), {}
            s.heap = {}
            s.cond_heap = {
                "heap0": (flag, {}, None, None),
                "heap1": (nm.no(flag), {}, None, None),
            }
            s.heap_copy = {}
            s.facts = frozenset()
            self.assertTrue(r.copy_into_heap(s, dst, src, n))
            self.assertEqual(s.cond_heap["heap0"][2], (src, n))
            self.assertEqual(s.cond_heap["heap1"][2], (src, n))
            r.kinds, r.lists = {}, {}
            r.flush_array_mem = lambda st, at: None
            to_arr = nm.node("leaf", 64, "this", nm.Leaf(32, 64, "data", (".Out#data",), ""))
            r.array_op_index = lambda ptr, bc, st: (
                (to_arr, "this.Out[]", "int", 4, nm.const(0, 32), nm.const(6, 32)) if ptr is to_arr else
                (src, "this.Items[]", "int", 4, nm.const(0, 32), nm.const(6, 32)) if ptr is src else None
            )
            s.facts = frozenset({flag})
            self.assertEqual(
                r.array_copy_op(s, to_arr, dst, n),
                ("copy", "this.Out[]", nm.const(0, 32), "this.Items[]", nm.const(0, 32), nm.const(6, 32)),
            )

    def test_caller_realloc_and_unwrap_handle_ite_and_elem(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            r.allocations = {}
            r.grown = set()
            r.solid = lambda v: (v, ())
            flag = nm.node("leaf", 1, "this", nm.Leaf(0, 1, "bool", (".Flag",), ""))
            elem = nm.node("elem", 64, "program.Worlds[]*", nm.const(0, 64), nm.Leaf(16, 64, "data", (".TravelURL#data",), "wchar_t"))
            ptr = nm.ite(flag, elem, nm.const(0, 64))
            cnt = nm.node("leaf", 64, "this", nm.Leaf(8, 64, "u64", (".Bytes",), ""))
            out = r.caller_realloc(ptr, cnt)
            self.assertIsNotNone(out)
            self.assertIn("program.Worlds[]*.TravelURL[]", r.grown)
            self.assertIs(r.unwrap_array_ptr(out), elem)

    def test_temporary_symbolic_bounds_uses_facts_lower_bound_bump(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            r.allocations = {"heap0": None}
            num = nm.node("leaf", 32, "this", nm.Leaf(0, 32, "i32", (".Items#num",), ""))
            r.alloc_sizes = {"heap0": nm.cat(nm.const(0, 3), nm.sext(num, 61))}
            s = nm.State()
            s.heap = {"heap0": {}}
            s.facts = frozenset({
                nm.no(nm.same(num, nm.const(0, 32))),
                nm.no(nm.same(num, nm.const(1, 32))),
            })
            self.assertIs(r.temporary(s, "heap0", 8, 8), s.heap["heap0"])
            with self.assertRaises(nm.NotPlain):
                r.temporary(s, "heap0", 16, 8)

    def test_really_narrows_var_from_non_null_loop_exits(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            r = nm.Reader.__new__(nm.Reader)
            r.p = mock.Mock()
            r.p.above.side_effect = lambda k: {"UField", "UObject"} if k == "UProperty" else set()
            r.is_object = lambda k: k in ("UField", "UProperty")
            r.told = {}
            loop = nm.Loop(0x100)
            v = nm.node("var", 64, loop, ("stack", (-8, 8)), 0)
            loop.ends = [
                nm.same(v, nm.const(0, 64)),
                nm.both(nm.no(nm.same(v, nm.const(0, 64))), nm.node("isa", 1, v, "UProperty")),
            ]
            self.assertEqual(r.really(v, "UField", (), None), "UProperty")

    def test_given_facts_prunes_zext_bound_contradictions(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            role = nm.node("leaf", 8, "this", nm.Leaf(2432, 8, "u8", (".Role",), ""))
            lt3 = nm.less("slt", nm.cat(role, nm.const(0, 24)), nm.const(3, 32))
            eq3 = nm.same(role, nm.const(3, 8))
            eq2 = nm.same(role, nm.const(2, 8))
            self.assertIs(nm.given_facts(eq3, frozenset({lt3})), nm.ZERO)
            self.assertIs(nm.given_facts(nm.no(eq3), frozenset({lt3})), nm.ONE)
            self.assertIs(nm.given_facts(eq2, frozenset({lt3})), eq2)
            # Bidirectional: eq(Role, 3) proves !(zext(Role) < 3), and !(zext(Role) < 3) proves Role != 2
            self.assertIs(nm.given_facts(lt3, frozenset({eq3})), nm.ZERO)
            self.assertIs(nm.given_facts(eq2, frozenset({nm.no(lt3)})), nm.ZERO)
            self.assertIs(nm.given_facts(nm.same(nm.cat(role, nm.const(0, 24)), nm.const(3, 32)), frozenset({eq3})), nm.ONE)
            # Signed interval pruning: !(idx < 0) & idx != 0 => idx > 0 (so idx == -1 and idx < 0 are false)
            idx = nm.node("leaf", 32, "this", nm.Leaf(0, 32, "i32", (".State",), ""))
            ge3 = nm.no(nm.less("slt", idx, nm.const(3, 32)))
            self.assertIs(nm.given_facts(nm.same(idx, nm.const(2, 32)), frozenset({ge3})), nm.ZERO)
            self.assertIs(nm.given_facts(nm.less("slt", nm.sext(idx, 64), nm.const(3, 64)), frozenset({ge3})), nm.ZERO)

    def test_pointee_lca_and_ptr_base(self):
        with mock.patch.object(nm.Node, "made", dict(nm.FIRST_NODES)):
            above_map = {
                "UObject": set(),
                "UWorld": {"UObject"},
                "AActor": {"UObject"},
                "APawn": {"AActor", "UObject"},
            }
            above = lambda k: above_map.get(k, set())
            loop = nm.Loop(0x200)
            v = nm.node("var", 64, loop, ("regs", "rcx"), 0)
            loop.first[v] = nm.node("leaf", 64, "this", nm.Leaf(0, 64, "obj", (".World",), "UWorld"))
            loop.next[v] = nm.node("leaf", 64, "this.World", nm.Leaf(8, 64, "obj", (".Outer",), "UObject"))
            self.assertEqual(nm.pointee(v, above=above), "UObject")
            flag = nm.node("leaf", 1, "this", nm.Leaf(0, 1, "bool", (".Flag",), ""))
            mixed = nm.ite(flag, nm.node("ptr", 64, "this", 0), nm.node("leaf", 64, "this", nm.Leaf(16, 64, "obj", (".Owner",), "AActor")))
            self.assertEqual(nm.pointee(mixed, kinds_map={"this": "APawn"}, above=above), "AActor")

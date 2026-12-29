"""Identity, folded targets and symbol selection in the native reader."""
from types import SimpleNamespace
from unittest import TestCase, mock

import native_meaning as nm
from native_program import Program


class Expressions(TestCase):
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

"""Receiver identity in the lightweight server setting scan."""
from unittest import TestCase

from setting_sites import inherited_reads, sites


class ReceiverCalls(TestCase):
    def calls(self, code):
        calls = set()
        self.assertEqual(sites(bytes.fromhex(code), 0x1000, {}, calls), set())
        return calls

    def test_receiver_survives_a_saved_register_but_not_a_volatile_call(self):
        # mov rbx,rcx / call / call / mov rcx,rbx / jmp
        self.assertEqual(self.calls("48 89 cb e8 10 00 00 00 e8 20 00 00 00 48 89 d9 e9 30 00 00 00"),
                         {("direct", 0x1018), ("direct", 0x1045)})

    def test_internal_jump_and_adjusted_receiver_are_not_calls_on_this(self):
        self.assertFalse(self.calls("eb 00 48 8d 49 08 e9 10 00 00 00"))
        self.assertFalse(self.calls("48 89 d1 e8 10 00 00 00"))

    def test_virtual_call_and_tail_jump_require_the_receivers_table(self):
        # mov rax,[rcx] / call or jmp qword ptr [rax+0x18]
        for op in ("50", "60"):
            self.assertEqual(self.calls(f"48 8b 01 ff {op} 18"), {("virtual", 24)})
            self.assertFalse(self.calls(f"48 8b 02 ff {op} 18"))
            self.assertFalse(self.calls(f"48 8b 41 10 ff {op} 18"))
            self.assertFalse(self.calls(f"48 8b 01 48 89 d1 ff {op} 18"))
            self.assertFalse(self.calls(f"48 8b 01 31 c0 ff {op} 18"))

    def test_distinct_branches_keep_their_own_receiver(self):
        # je to the second jmp. The fallthrough changes rcx to the other argument.
        self.assertEqual(self.calls("74 08 48 89 d1 e9 10 00 00 00 e9 20 00 00 00"), {("direct", 0x102f)})

    def test_a_packed_word_is_still_only_the_bits_tested(self):
        fields = {8: [("A::Enabled", 8, 9, 64), ("A::Hidden", 8, 9, 65)]}
        calls = set()
        self.assertEqual(sites(bytes.fromhex("f6 41 08 02 c3"), 0x1000, fields, calls), {"A::Hidden"})
        self.assertFalse(calls)

    def test_cycles_and_shared_addresses_do_not_copy_unrelated_settings(self):
        rows = {
            "entry": (10, "Child", set(), {20}),
            "first": (20, "Child", set(), {30, 40}),
            "second": (30, "Child", {"Child::Ready"}, {20}),
            "getter": (40, "Base", {"Base::Weight"}, set()),
            "folded": (40, "Other", {"Other::Amount"}, set()),
            "empty": (50, "Other", set(), {50}),
        }
        found = inherited_reads(rows, lambda kind: {"Base"} if kind == "Child" else set())
        for key in ("entry", "first", "second"):
            self.assertEqual(found[key], {"Child::Ready", "Base::Weight"})
        self.assertEqual(found["folded"], {"Other::Amount"})
        self.assertNotIn("empty", found)
        self.assertFalse(rows["entry"][2])

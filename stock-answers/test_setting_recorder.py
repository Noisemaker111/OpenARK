"""Recorder input-selection invariants without game files or a program image."""
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import patch

import ark_image as image
import cooked
import server_class_methods
from lifter_cli import InspectRow
from setting_effect_sheet import fixed_arguments, prod_fields


class ProdFields(TestCase):
    def test_receiver_specific_arms_keep_their_fields(self):
        pairs = prod_fields()
        self.assertIn(("APrimalCharacter::CanBeBaseForCharacter", "bUseBPCanBaseOnCharacter"), pairs)
        self.assertIn(("APrimalCharacter::GetDefaultMovementSpeed", "FlyingRunSpeedModifier"), pairs)
        self.assertIn(("AShooterWeapon::ShouldDealDamage", "bCanBeDamaged"), pairs)
        self.assertIn(("USceneComponent::CalcNewComponentToWorld", "StaticMesh"), pairs)
        self.assertFalse([method for method, _ in pairs if "@" in method])


class StructInputs(TestCase):
    class Layouts:
        def known(self, kind):
            return kind in ("ARow", "FStruct")

        def of(self, kind):
            if kind == "ARow":
                return (None, {"Gadget": (0, 8, 0, 0, "FStruct Gadget")}, [])
            return (None, {"Value": (0, 4, 0, 0, "float Value")}, [])

        def field(self, kind, name):
            return self.of(kind)[1][name]

    def row(self, *reads):
        return InspectRow("ARow::Read", True, "", "ARow", "", 0, 0, tuple(reads), ())

    def bound(self, row, prop):
        with patch.object(server_class_methods, "struct_properties", lambda: {"arow::gadget": prop}), \
                patch.object(server_class_methods, "checked_field",
                             lambda layouts, owner, prop: ("Gadget", (0, 8, 0, 0, "FStruct Gadget"))):
            return list(server_class_methods.bound_inputs(row, {"ARow::Gadget"}, self.Layouts()))

    def test_registered_struct_member_is_kept(self):
        self.assertEqual(self.bound(self.row((".Gadget.Value", "f32")),
                                    {"kind": "StructProperty", "ArrayDim": 1}), [("Gadget.Value", "f32")])

    def test_class_pseudo_path_is_not_a_struct_member(self):
        prop = {"kind": "ClassProperty", "ArrayDim": 1}
        self.assertEqual(self.bound(self.row((".Gadget.Class", "obj")), prop), [])

    def test_whole_struct_read_is_left_to_its_own_handling(self):
        prop = {"kind": "StructProperty", "ArrayDim": 1}
        self.assertEqual(self.bound(self.row((".Gadget.Value", "f32"), (".Gadget", "obj")), prop), [])


class FixedArguments(TestCase):
    def test_branches_keep_the_union_of_observed_argument_fields(self):
        frames = [
            "member|(ItemNetInfo%20A=f00000000,B=[1,2])|.Setting=F",
            "member|(ItemNetInfo%20A=f00000000,C=(Inner%20X=0,Y=0))|.Setting=T",
            "member|(ItemNetInfo%20B=[1,2],C=(Inner%20X=0,Y=0))|.Setting=F",
        ]
        fixed = fixed_arguments(frames, 1)
        self.assertEqual(fixed, ["member|(ItemNetInfo%20A=f00000000,B=[1,2],C=(Inner%20X=0,Y=0))|.Setting=F",
                                 "member|(ItemNetInfo%20A=f00000000,B=[1,2],C=(Inner%20X=0,Y=0))|.Setting=T",
                                 "member|(ItemNetInfo%20A=f00000000,B=[1,2],C=(Inner%20X=0,Y=0))|.Setting=F"])

    def test_identity_and_empty_descriptions_use_the_observed_struct_fields(self):
        frames = ["member|@arg0;|.Setting=F", "member|(ItemNetInfo%20)|.Setting=T",
                  "member|(ItemNetInfo%20SlotIndex=1)|.Setting=F"]
        fixed = fixed_arguments(frames, 1)
        self.assertTrue(all("(ItemNetInfo%20SlotIndex=1)" in frame for frame in fixed))

    def test_conflicting_argument_fields_are_rejected(self):
        with self.assertRaises(image.Unanswered):
            fixed_arguments(["member|(ItemNetInfo%20SlotIndex=0)", "member|(ItemNetInfo%20SlotIndex=1)"], 1)
        with self.assertRaises(image.Unanswered):
            fixed_arguments(["member|(ItemNetInfo%20SlotIndex=0)", "member|(FOther%20SlotIndex=0)"], 1)


class CookedArrays(TestCase):
    class Alloc:
        class layouts:
            @staticmethod
            def of(kind):
                return (4, {}, None)

        def __init__(self):
            self.bytes = b""

        def alloc(self, size, note):
            return 0x1000

        def write(self, at, data):
            self.bytes = data

    def test_nested_unsigned_int_matches_scalar_size(self):
        a = self.Alloc()
        header = cooked._array(a, "unsigned int", [1, 0xFFFFFFFF])
        self.assertEqual(header, (0x1000).to_bytes(8, "little") + (2).to_bytes(4, "little") * 2)
        self.assertEqual(a.bytes, b"\x01\x00\x00\x00\xff\xff\xff\xff")

    def test_plain_hex_struct_bytes_are_not_reinterpreted_as_floats(self):
        a = self.Alloc()
        self.assertEqual(cooked._struct(a, "FColor", {"raw_len": 4, "hex": "01020304"}), b"\x01\x02\x03\x04")

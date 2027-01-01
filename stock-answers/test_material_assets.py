"""Check file-backed Material assets build their root and cooked expressions as real objects."""
import io
from pathlib import Path
import struct
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parent))
import script_questions as q
import world as world_module
from ark_image import OutOfTime, Unanswered
from cooked import package_file
from engine_calls import class_of, name_said


class MaterialAssets(unittest.TestCase):
    def test_material_constructs_cooked_expressions_and_inputs(self):
        package = "/Game/Aberration/Structures/Zipline/M_CablePreview"
        if not q.PROGRAM.is_file() or not package_file(package).is_file():
            self.skipTest("Original executable and recovered cooked material required")
        asker = q.Asker(io.StringIO())
        ark = asker.a
        material = asker.loaded(
            "Material",
            f"{package}.M_CablePreview",
            f"Material'{package}.M_CablePreview'",
        )
        self.assertTrue(material, ark.why)

        exports = {e["name"]: e["class"] for e in asker.w.cooked.packages[package]["exports"]}
        self.assertEqual(exports.get("M_CablePreview"), "Material")
        self.assertEqual(exports.get("MaterialExpressionVectorParameter_0"), "MaterialExpressionVectorParameter")
        self.assertEqual(exports.get("MaterialExpressionScalarParameter_0"), "MaterialExpressionScalarParameter")

        fields = ark.layouts.field
        expressions_at, _, _, _, _ = fields("UMaterial", "Expressions")
        expressions = ark.u64(material + expressions_at)
        self.assertEqual(ark.i32(material + expressions_at + 8), 2)
        vector = ark.u64(expressions)
        scalar = ark.u64(expressions + 8)
        self.assertNotEqual(vector, material)
        self.assertNotEqual(scalar, material)
        self.assertNotEqual(vector, scalar)

        base_at, _, _, _, base_decl = fields("UMaterial", "BaseColor")
        expression_field = fields(base_decl.split(" ")[0], "Expression")[0]
        self.assertEqual(ark.u64(material + base_at + expression_field), vector)
        opacity_at, _, _, _, opacity_decl = fields("UMaterial", "Opacity")
        self.assertEqual(ark.u64(material + opacity_at + fields(opacity_decl.split(" ")[0], "Expression")[0]), scalar)

        outer_at = fields("UObject", "Outer")[0]
        for obj, kind, parameter in (
            (vector, "UMaterialExpressionVectorParameter", "Color"),
            (scalar, "UMaterialExpressionScalarParameter", "Opacity"),
        ):
            self.assertEqual(ark.u64(obj + outer_at), material)
            self.assertEqual(ark.u64(obj + fields(kind, "Material")[0]), material)
            self.assertEqual(name_said(ark, obj + fields(kind, "ParameterName")[0]), parameter)

        self.assertIsInstance(ark.call("UMaterialInterface::GetDistanceFieldPenumbraScale", material, returns="float"), float)

    def test_material_function_load_errors_and_native_default_persistence(self):
        package = "/Game/Genesis/CoreMaterials/Functions/VFX/ARK_GEN_CharacterDamage"
        material = "/Game/Aberration/Structures/Zipline/M_CablePreview"
        if not q.PROGRAM.is_file() or not all(package_file(p).is_file() for p in (package, material)):
            self.skipTest("Original executable and recovered cooked assets required")
        seen, original = {}, world_module.apply

        def spy(a, obj, cls, values):
            seen.setdefault("assets", list(a.assets))
            seen.setdefault("global", a.u64(q.BASE + a.rva("GDefaultMaterials")))
            return original(a, obj, cls, values)

        with patch.object(world_module, "apply", spy):
            asker = q.Asker(io.StringIO())
        ark = asker.a
        defaults = [f"Material'/Engine/EngineMaterials/default {k}'" for k in range(4)]
        self.assertEqual([k for k in seen.get("assets", []) if k in defaults], defaults)
        self.assertNotEqual(seen.get("global"), 0)
        address = q.BASE + ark.rva("GDefaultMaterials")
        self.assertEqual(struct.unpack("<4Q", ark.read(address, 32)), tuple(ark.assets[k] for k in defaults))

        path = f"{package}.ARK_GEN_CharacterDamage"
        made = asker.loaded("MaterialFunction", path, f"MaterialFunction'{path}'")
        self.assertTrue(made, ark.why)
        exports = {e["name"]: e for e in asker.w.cooked.packages[package]["exports"]}
        outer_at = ark.layouts.field("UObject", "Outer")[0]
        children = [name for name, e in exports.items() if e["outer"] == "ARK_GEN_CharacterDamage"]
        self.assertTrue(children)
        expressions_at = ark.layouts.field("UMaterialFunction", "FunctionExpressions")[0]
        expressions = ark.u64(made + expressions_at)
        count = ark.i32(made + expressions_at + 8)
        self.assertGreater(count, 0)
        for k in range(count):
            self.assertEqual(ark.u64(ark.u64(expressions + 8 * k) + outer_at), made)
        self.assertIn("/Engine/Functions/MaterialLayerFunctions/MatLayerBlend_Standard",
                      q.cooked_dependencies(asker.w.cooked.packages[package]))

        with patch("world.construct", side_effect=KeyError("broken")) as broken:
            self.assertEqual(asker.w.loaded("Material", f"{material}.M_CablePreview",
                                            f"Material'{material}.M_CablePreview'"), 0)
            self.assertEqual(broken.call_count, 1)
        self.assertIsInstance(ark.why, Unanswered)
        self.assertIn("KeyError", str(ark.why))
        ark.why = None

        cls = class_of(ark, "UObject")
        before = len(asker.defaults)
        cdo = ark.call("UClass::GetDefaultObject", cls)
        self.assertTrue(cdo)
        self.assertEqual(asker.defaults[before:], [cls])
        self.assertEqual(ark.get(cls, "UClass", "ClassDefaultObject"), cdo)
        self.assertEqual(ark.call("UClass::GetDefaultObject", cls), cdo)
        self.assertEqual(len(asker.defaults), before + 1)

        ark.work_limit, ark.work = 1_000_000, 0
        try:
            first = ark.call("UClass::GetDefaultObject", cls)
            work = ark.work
            ark.work = 0
            self.assertEqual(ark.call("UClass::GetDefaultObject", cls), first)
            self.assertEqual(ark.work, work)
            self.assertGreater(work, 0)
            ark.work_limit = max(1, work - 1)
            stopped = []
            for _ in range(2):
                ark.work = 0
                try:
                    ark.call("UClass::GetDefaultObject", cls)
                except OutOfTime as e:
                    stopped.append(str(e))
                else:
                    self.fail("low work limit did not stop the call")
            self.assertEqual(stopped[0], stopped[1])
            self.assertGreaterEqual(ark.work, ark.work_limit)
        finally:
            ark.work_limit = 0


if __name__ == "__main__":
    unittest.main()

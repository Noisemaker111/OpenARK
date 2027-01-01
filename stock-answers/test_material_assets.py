"""Check file-backed Material assets build their root and cooked expressions as real objects."""
import io
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).parent))
import script_questions as q
from cooked import package_file
from engine_calls import name_said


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


if __name__ == "__main__":
    unittest.main()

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

    def test_loaded_retains_nested_assets_and_restores_local_export_keys(self):
        class FakeLayouts:
            def of(self, native):
                return (0, {}, [])

        class FakeArk:
            def __init__(self):
                self.assets = {"Shared (Material)": 0x1000}
                self.keeping = False
                self.noted = {}
                self.why = None
                self.load_asset = None
                self.layouts = FakeLayouts()

            def set(self, *args):
                pass

        class FakeBlueprints:
            def native_class(self, cls):
                return "U" + cls

            def native_chain(self, native):
                return []

            def registered(self, kind, cls):
                return []

        class FakeCooked:
            def __init__(self):
                self.packages = {
                    "/Game/Outer": {
                        "exports": [
                            {"name": "Outer", "class": "Material", "outer": "", "props": [{"name": "Nested", "index": 0}]},
                            {"name": "Shared", "class": "Material", "outer": "Outer", "props": []},
                        ]
                    },
                    "/Game/Inner": {
                        "exports": [
                            {"name": "Inner", "class": "MaterialFunction", "outer": "", "props": []},
                        ]
                    },
                }

            def read(self, packages):
                return None

        w = object.__new__(world_module.World)
        w.ark = FakeArk()
        w.blueprints = FakeBlueprints()
        w.cooked = FakeCooked()
        w.ark.load_asset = w.loaded
        created = []

        def fake_construct(ark, native):
            obj = 0x2000 + len(created) * 0x100
            created.append((native, obj))
            return obj

        def fake_apply(ark, obj, native, props):
            if ("Nested", 0) in props:
                ark.assets["SoundNodeWavePlayer_0 (SoundNodeWavePlayer)"] = 0x9999
                first = world_module.asset(ark, "MaterialFunction'/Game/Inner.Inner'")
                second = world_module.asset(ark, "MaterialFunction'/Game/Inner.Inner'")
                self.assertEqual(first, second)

        inner_ref = "MaterialFunction'/Game/Inner.Inner'"
        with patch.object(world_module, "package_file") as pkg_file, \
             patch.object(world_module, "construct", side_effect=fake_construct), \
             patch.object(world_module, "apply", side_effect=fake_apply):
            pkg_file.return_value.exists.return_value = True
            outer = w.loaded("Material", "/Game/Outer.Outer", "Material'/Game/Outer.Outer'")

        self.assertTrue(outer)
        self.assertIn(inner_ref, w.ark.assets)
        self.assertEqual(w.ark.assets["Shared (Material)"], 0x1000)
        self.assertNotIn("Outer (Material)", w.ark.assets)
        self.assertNotIn("Inner (MaterialFunction)", w.ark.assets)
        self.assertNotIn("SoundNodeWavePlayer_0 (SoundNodeWavePlayer)", w.ark.assets)
        self.assertEqual(len(created), 3)

        # Failed load still cleans up export-local keys and restores outer bindings.
        def failing_apply(ark, obj, native, props):
            ark.assets["Transient (SoundNodeMixer)"] = 0x8888
            raise KeyError("boom")

        with patch.object(world_module, "package_file") as pkg_file, \
             patch.object(world_module, "construct", side_effect=fake_construct), \
             patch.object(world_module, "apply", side_effect=failing_apply):
            pkg_file.return_value.exists.return_value = True
            self.assertEqual(w.loaded("Material", "/Game/Outer.Outer", "Material'/Game/Outer.Outer'"), 0)

        self.assertEqual(w.ark.assets["Shared (Material)"], 0x1000)
        self.assertNotIn("Outer (Material)", w.ark.assets)
        self.assertNotIn("Transient (SoundNodeMixer)", w.ark.assets)
        self.assertIn(inner_ref, w.ark.assets)

    def test_animation_asset_preserves_identity_and_caches_once(self):
        class FakeArk:
            def __init__(self):
                self.assets = {"AnimSequence'/Game/Pre.Pre'": 0x1111}
                self.calls = []

            def animation(self, path):
                self.calls.append(path)
                return 0x2222 + len(self.calls)

        ark = FakeArk()
        # Already-cached animation returns the existing pointer without calling animation().
        self.assertEqual(world_module.asset(ark, "AnimSequence'/Game/Pre.Pre'"), 0x1111)
        self.assertEqual(ark.calls, [])
        # Uncached animation calls animation() once and caches in a.assets for repeat lookups.
        first = world_module.asset(ark, "AnimSequence'/Game/New.New'")
        second = world_module.asset(ark, "AnimSequence'/Game/New.New'")
        self.assertEqual(first, 0x2223)
        self.assertEqual(second, 0x2223)
        self.assertEqual(ark.calls, ["/Game/New.New"])
        self.assertEqual(ark.assets["AnimSequence'/Game/New.New'"], 0x2223)


if __name__ == "__main__":
    unittest.main()

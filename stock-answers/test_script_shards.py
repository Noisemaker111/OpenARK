"""Check script partitioning and, with the original inputs, the world each shard asks."""
import gzip
import io
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).parent))
import script_questions as q


class ScriptShards(unittest.TestCase):
    def test_new_controller_components_resolve_their_outer(self):
        from cooked import package_file
        from engine_calls import class_of
        from world import GAME_DATA
        if not q.PROGRAM.is_file() or not package_file(GAME_DATA).is_file():
            self.skipTest("Original executable and cooked game data required")
        asker = q.Asker(io.StringIO())
        ark = asker.a
        controller = asker.w.made("AAIController", {})
        for kind in ("UBlackboardComponent", "UBehaviorTreeComponent"):
            with self.subTest(kind=kind):
                component = ark.call("StaticConstructObject", class_of(ark, kind), controller)
                self.assertEqual(ark.call("UActorComponent::GetOwner", component), controller)

    def test_primary_map_comes_from_the_world_package(self):
        from cooked import package_file
        from engine_calls import name_bytes
        from world import GAME_DATA, World
        if not q.PROGRAM.is_file() or not package_file(GAME_DATA).is_file():
            self.skipTest("Original executable and cooked game data required")
        world = World()
        ark = world.ark
        package = ark.get(world.world, "UObject", "Outer")
        self.assertNotEqual(package, ark.u64(q.BASE + ark.rva("GObjTransientPkg")))

        def primary_map():
            result = ark.alloc(16, note="map name")
            ark.call("UVictoryCore::BPGetPrimaryMapName", result, world.world)
            return ark.wide(ark.u64(result))

        self.assertEqual(primary_map(), "TheIsland")
        # The original function takes the short name from the outermost package, even with a numbered suffix.
        ark.set(package, "UObject", "Name", name_bytes(ark, "/Game/Maps/TheIslandSubMaps/BossArena_01"))
        self.assertEqual(primary_map(), "BossArena_01")

    def test_charge_timelines_keep_their_own_curves(self):
        from cooked import package_file
        from engine_calls import name_said
        from world import GAME_DATA, World
        package = "/Game/Aberration/CoreBlueprints/Buffs/Buff_ChargeEmitter"
        if not q.PROGRAM.is_file() or not all(package_file(p).is_file() for p in (GAME_DATA, package)):
            self.skipTest("Original executable, game data and charge emitter required")
        world = World()
        ark = world.ark
        cls = world.blueprint_class(package)
        world.make_construction(cls)

        def field(obj, kind, name):
            return obj + ark.layouts.field(kind, name)[0]

        def array(obj, kind, name, count):
            at = field(obj, kind, name)
            self.assertEqual(ark.u32(at + 8), count)
            return ark.u64(at)

        timelines = array(cls, "UBlueprintGeneratedClass", "Timelines", 2)
        for i, name in enumerate(("FadeInTimeline_Template", "FadeOutTimeline_Template")):
            template = ark.u64(timelines + 8 * i)
            self.assertEqual(name_said(ark, field(template, "UObject", "Name")), name)
            self.assertEqual(ark.get(template, "UObject", "Outer"), cls)
            track = array(template, "UTimelineTemplate", "FloatTracks", 1)
            curve = ark.get(track, "FTTFloatTrack", "CurveFloat")
            keys = array(field(curve, "UCurveFloat", "FloatCurve"), "FRichCurve", "Keys", 2)
            self.assertEqual(ark.get(keys, "FRichCurveKey", "Value"), float(i))

    def test_nested_behavior_tree_discovers_its_blackboard(self):
        from cooked import Cooked, package_file
        tree = "/Game/Aberration/Boss/Rockwell/AI/Dino_BT_Rockwell"
        board = "/Game/PrimalEarth/CoreAI/Dino_BB"
        if not package_file(tree).is_file():
            self.skipTest("Cooked Rockwell behavior tree required")
        cooked = Cooked()
        cooked.read([tree])
        missing = q.construction_assets(cooked)
        self.assertIn(board, cooked.packages)
        self.assertEqual(board in missing, not package_file(board).is_file())

    def test_spawned_class_inherits_cooked_component_packages(self):
        from cooked import Cooked, package_file
        package = "/Game/Mods/Shiny/Items/Loot/SupplyCrate_Shiny"
        if not package_file(package).is_file():
            self.skipTest("Shiny cooked content unavailable")
        cooked = Cooked()
        cooked.read([package])
        self.assertIn("/Game/Mods/Shiny/Items/Loot/SupplyCrateBaseBP_Shiny", cooked.chain(package))
        self.assertIn("/Game/PrimalEarth/CoreBlueprints/Inventories/PrimalInventoryBP_SupplyCrate",
                      q.component_packages(cooked, package))

    def test_cooked_and_asset_types_accept_engine_paths(self):
        from cooked import FROM_FILE, NAMED_WITH, class_package
        self.assertEqual(class_package("Material'/Engine/EngineMaterials/default 0.default 0'"), "/Engine/EngineMaterials/default 0")
        self.assertEqual(class_package("BlueprintGeneratedClass'/Game/A/B.B_C'"), "/Game/A/B")
        self.assertIn("MaterialFunction", FROM_FILE)
        self.assertIn("SkeletalMesh", FROM_FILE)
        self.assertTrue(NAMED_WITH.search("MaterialFunction"))
        self.assertTrue(NAMED_WITH.search("SkeletalMesh"))

    def test_given_plans_key_by_full_function_path(self):
        given = [
            ("t", "same", 12, True, "/Game/A/BP_One.Same"),
            ("t", "same", 12, False, "/Game/B/BP_Two.Same"),
            ("g", "same", 12, 0x1234, "/Game/A/BP_One.Same"),
            ("h", "same", 12, 0x5678, "/Game/B/BP_Two.Same"),
            ("p:", "arg", None, b"", ""),
        ]
        gifts, turns, holds = q.given_plans(given)
        self.assertEqual(gifts, {("/Game/A/BP_One.Same", 12): 0x1234})
        self.assertEqual(turns, {("/Game/A/BP_One.Same", 12): True, ("/Game/B/BP_Two.Same", 12): False})
        self.assertEqual(holds, {("/Game/B/BP_Two.Same", 12): 0x5678})

    def test_missing_follows_transitive_assets_and_engine_paths(self):
        from cooked import package_file
        from world import GAME_DATA
        package = "/Game/PrimalEarth/Dinos/Mammoth/Drums/Buff_MammothDrummer"
        if not q.PROGRAM.is_file() or not all(package_file(p).is_file() for p in (package, GAME_DATA, q.DODO)):
            self.skipTest("Original executable, game data and drummer buff required")
        scripts = ["BPSetupForInstigator"]
        key = (package, "UPrimalBuff")
        deps = [str(p) for p in q.stock_dependency_files(package, "UPrimalBuff", scripts)]
        radial = package_file("/Game/Extinction/Effects/Gameplay/DinoLeash/M_DinoLeash_Radial")
        time_of_day = package_file("/Game/PrimalEarth/CoreMaterials/Functions/Utility/ARK-TimeOfDayMult")
        self.assertIn(str(radial), deps)
        self.assertIn(str(time_of_day), deps)

        missing = q.missing([(key, scripts)])
        radial_rel = q.content_path("/Game/Extinction/Effects/Gameplay/DinoLeash/M_DinoLeash_Radial")
        time_rel = q.content_path("/Game/PrimalEarth/CoreMaterials/Functions/Utility/ARK-TimeOfDayMult")
        if radial.is_file():
            self.assertNotIn(radial_rel, missing)
        if not time_of_day.is_file():
            self.assertIn(time_rel, missing)
        self.assertEqual(q.content_path("/Engine/EngineSky/C_Sky_Zenith_Color"),
                         "Engine/Content/EngineSky/C_Sky_Zenith_Color.uasset")

    def test_sparse_shares(self):
        # Use the real union and the same sorted slicing as a four-core box.
        listed = q.scripts_by_class()
        part = next(k[0] for k in listed if sum(k[0] in p for p, _ in listed) == 1)
        expected = [(key, scripts) for key, scripts in listed.items() if part in key[0]]
        with tempfile.TemporaryDirectory() as d, patch.dict(os.environ, ONLY_SCRIPTS="", STOCK_ANSWERS_CACHE=d), patch.object(q, "Asker") as asker:
            for share in range(4):
                path = Path(d) / f"{share}.gz"
                with patch.object(sys, "argv", ["script_questions", "ask", str(share), "4", part, str(path)]):
                    q.main()
                with gzip.open(path) as f:
                    self.assertEqual(f.read(), b"")
            self.assertEqual(asker.call_count, 1)
            (package, native), scripts = expected[0]
            asker.return_value.ask_class.assert_called_once_with(package, native, scripts)
            with patch.object(sys, "argv", ["script_questions", "prime"]):
                q.main()
            self.assertEqual(asker.call_count, 2)


class StockCacheTests(unittest.TestCase):
    def _make_fake_asker(self, calls, payload):
        class FakeAsker:
            def __init__(self, out):
                calls.append("init")
                self.out = out
                self._client_only = set()

            def ask_class(self, package, native, scripts):
                calls.append(("ask", package, native, tuple(scripts) if scripts is not None else None))
                self.out.write(payload(package, native, scripts))

        return FakeAsker

    def test_cache_hit_byte_identical_and_invalidation(self):
        pkg = "/Game/Test/BP_Cached"
        native = "AActor"
        scripts = ["ReceiveBeginPlay"]
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            asset = root / "BP_Cached.uasset"
            asset.write_bytes(b"asset-v1")
            exe = root / "ShooterGameServer.exe"
            exe.write_bytes(b"exe-v1")
            cache_root = root / "cache"
            out1 = root / "run1.gz"
            out2 = root / "run2.gz"
            out3 = root / "run3.gz"
            out4 = root / "run4.gz"
            out5 = root / "run5.gz"
            calls = []
            gen = [0]

            def payload(package, nat, sc):
                gen[0] += 1
                return f"package\t{package}\t{nat}\t{package}\nscript\t{sc[0]}\ngen\t{gen[0]}\n"

            env = {
                "ONLY_SCRIPTS": "",
                "STOCK_ANSWERS_CACHE": str(cache_root),
                "ARK_DIR": str(root),
                "STOCK_ANSWERS_REFRESH": "",
            }
            fake_cls = self._make_fake_asker(calls, payload)
            with (
                patch.dict(os.environ, env),
                patch.object(q, "script_inventory", return_value=({(pkg, native): scripts}, set())),
                patch.object(q, "package_file", return_value=asset),
                patch.object(q, "_ark_program_path", return_value=exe),
                patch.object(q, "Asker", fake_cls),
            ):
                # 1. Cold run: populates cache
                with patch.object(sys, "argv", ["script_questions", "ask", "0", "1", "BP_Cached", str(out1)]):
                    q.main()
                self.assertEqual(calls, ["init", ("ask", pkg, native, ("ReceiveBeginPlay",))])
                bytes1 = gzip.open(out1, "rb").read()
                self.assertIn(b"gen\t1\n", bytes1)

                # 2. Warm run: cache hit, Asker is never instantiated, byte-identical output
                calls.clear()
                with patch.object(sys, "argv", ["script_questions", "ask", "0", "1", "BP_Cached", str(out2)]):
                    q.main()
                self.assertEqual(calls, [])
                bytes2 = gzip.open(out2, "rb").read()
                self.assertEqual(bytes2, bytes1)

                # 3. Target .uasset change: automatic invalidation
                asset.write_bytes(b"asset-v2-changed")
                calls.clear()
                with patch.object(sys, "argv", ["script_questions", "ask", "0", "1", "BP_Cached", str(out3)]):
                    q.main()
                self.assertEqual(calls, ["init", ("ask", pkg, native, ("ReceiveBeginPlay",))])
                bytes3 = gzip.open(out3, "rb").read()
                self.assertIn(b"gen\t2\n", bytes3)

                # 4. ShooterGameServer.exe change: automatic invalidation
                exe.write_bytes(b"exe-v2-changed")
                calls.clear()
                with patch.object(sys, "argv", ["script_questions", "ask", "0", "1", "BP_Cached", str(out4)]):
                    q.main()
                self.assertEqual(calls, ["init", ("ask", pkg, native, ("ReceiveBeginPlay",))])
                bytes4 = gzip.open(out4, "rb").read()
                self.assertIn(b"gen\t3\n", bytes4)

                # 5. STOCK_ANSWERS_REFRESH=1: forces re-emulation and updates cache
                calls.clear()
                with patch.dict(os.environ, {**env, "STOCK_ANSWERS_REFRESH": "1"}):
                    with patch.object(sys, "argv", ["script_questions", "ask", "0", "1", "BP_Cached", str(out5)]):
                        q.main()
                self.assertEqual(calls, ["init", ("ask", pkg, native, ("ReceiveBeginPlay",))])
                bytes5 = gzip.open(out5, "rb").read()
                self.assertIn(b"gen\t4\n", bytes5)

                # Next normal run reuses the refreshed cache entry (gen 4)
                calls.clear()
                out6 = root / "run6.gz"
                with patch.object(sys, "argv", ["script_questions", "ask", "0", "1", "BP_Cached", str(out6)]):
                    q.main()
                self.assertEqual(calls, [])
                self.assertEqual(gzip.open(out6, "rb").read(), bytes5)

    def test_source_digest_invalidation(self):
        with tempfile.TemporaryDirectory() as d:
            src = Path(d)
            for name in q._STOCK_CACHE_SOURCES:
                (src / name).write_text(f"# {name}\n", encoding="utf-8")
            self.assertTrue({"text_library.py", "kept_answers.py", "questions.py"} <= set(q._STOCK_CACHE_SOURCES))
            d1 = q._stock_code_digest(src)
            for name in q._STOCK_CACHE_SOURCES:
                (src / name).write_text(f"# changed {name}\n", encoding="utf-8")
                self.assertNotEqual(q._stock_code_digest(src), d1, name)
                (src / name).write_text(f"# {name}\n", encoding="utf-8")
            (src / "script_questions.py").write_text("# changed\n", encoding="utf-8")
            d2 = q._stock_code_digest(src)
            self.assertNotEqual(d1, d2)
            k1 = q.stock_cache_key("/Game/A", "AActor", ["F"], code_digest=d1, target_path=src / "missing.uasset",
                                   program_path=src / "missing.exe", dependency_paths=[])
            k2 = q.stock_cache_key("/Game/A", "AActor", ["F"], code_digest=d2, target_path=src / "missing.uasset",
                                   program_path=src / "missing.exe", dependency_paths=[])
            self.assertNotEqual(k1, k2)

    def test_dependency_and_reader_invalidation(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            asset = root / "BP_Cached.uasset"
            dependency = root / "M_Looks.uasset"
            exe = root / "ShooterGameServer.exe"
            asset.write_bytes(b"asset-v1")
            dependency.write_bytes(b"dependency-v1")
            exe.write_bytes(b"exe-v1")

            def key(deps):
                return q.stock_cache_key("/Game/Test/BP_Cached", "AActor", ["ReceiveBeginPlay"], code_digest="code",
                                         target_path=asset, program_path=exe, dependency_paths=deps)

            first = key([asset, dependency])
            dependency.write_bytes(b"dependency-v2")
            second = key([asset, dependency])
            self.assertNotEqual(first, second)
            dependency.unlink()
            missing = key([asset, dependency])
            self.assertNotEqual(second, missing)
            dependency.write_bytes(b"dependency-v3")
            self.assertNotEqual(missing, key([asset, dependency]))
            with patch.object(q, "READER_CODE", "reader-one"):
                one = key([asset, dependency])
            with patch.object(q, "READER_CODE", "reader-two"):
                two = key([asset, dependency])
            self.assertNotEqual(one, two)


class ReaderBatch(unittest.TestCase):
    def test_complete_and_partial_reads(self):
        import blueprints as bp
        import subprocess
        with tempfile.TemporaryDirectory() as d, patch.object(bp, "KEEP", Path(d)), patch.object(bp, "package_file", lambda p: Path(d) / p):
            b = bp.Blueprints.__new__(bp.Blueprints)
            b.packages, b.reader = {}, "bpvm"
            for p in ("A", "B"):
                (Path(d) / p).touch()
            first = f"package\t{d}/A\nlibrary\t/Game/L\nnear\t/Game/V\nclass\tX\tParent\t7\t\n"
            second = f"package\t{d}/B\n"
            with patch.object(bp.subprocess, "run") as run:
                for bad in (first, second + first, first + second + "error\tinvalid\n"):
                    run.return_value = subprocess.CompletedProcess([], 0, bad, "")
                    with self.assertRaises(bp.Unanswered):
                        list(b.read_packages(["A", "B"]))
                    self.assertFalse((Path(d) / "scripts").exists())
                run.return_value = subprocess.CompletedProcess([], 0, first + second, "")
                rows = dict(b.read_packages(["A", "B"]))
                self.assertEqual(rows["A"][:2], (["/Game/L"], ["/Game/V"]))
                self.assertEqual(rows["B"], ([], [], []))
                run.reset_mock()
                self.assertEqual(b.of("A").classes["A.X"], ("A.Parent", 7, []))
                run.assert_not_called()

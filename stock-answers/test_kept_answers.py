"""Tests for hash-cached ARK script answers and reachable-only comparison (`kept_answers.py`)."""
import gzip
import io
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).parent))
import kept_answers as ka


def make_manifest(path, entries, program_sha="a" * 40):
    lines = [
        f"100 0 {program_sha} 0 ShooterGame/Binaries/Linux/ShooterGameServer",
    ]
    for rel, sha in entries.items():
        lines.append(f"100 0 {sha} 0 ShooterGame/Content/{rel}.uasset")
    # Pad to >= 10,000 entries to satisfy the sanity check.
    for i in range(10000):
        lines.append(f"100 0 {'0' * 40} 0 ShooterGame/Content/Pad/Asset_{i}.uasset")
    Path(path).write_text("\n".join(lines) + "\n", encoding="utf-8")


class KeptAnswersTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.manifest = self.dir / "manifest.txt"
        self.mods = self.dir / "mods.txt"
        self.mods.write_text("731604991 123456\n", encoding="utf-8")
        make_manifest(self.manifest, {
            "PrimalEarth/Dinos/Dodo_BP": "1" * 40,
            "PrimalEarth/Dinos/Dino_Base": "2" * 40,
            "PrimalEarth/Dinos/Dodo_AnimBP": "3" * 40,
            "PrimalEarth/Dinos/Empty_AnimBP": "4" * 40,
        })
        self.fake_classes = {
            ("/Game/PrimalEarth/Dinos/Dodo_BP", "APrimalDinoCharacter"): ["ReceiveBeginPlay", "LayEgg"],
            ("/Game/PrimalEarth/Dinos/Dodo_AnimBP", ""): None,
            ("/Game/PrimalEarth/Dinos/Empty_AnimBP", ""): None,
            ("/Game/Mods/Custom/ModItem", "APrimalItem"): ["UseItem"],
        }

    def tearDown(self):
        self.tmp.cleanup()

    def test_targeted_inventory_preserves_class_order_and_client_only_calls(self):
        server, client, stock = (self.dir / name for name in ("server", "client", "stock"))
        server.write_text("@/Game/Foo\tA\tARK\nStart\tx\n@/Game/Bar\tB\tARK\nFoo\tx\n")
        client.write_text("# heading\n@/Game/Foo\tA\tARK\nStart\tx\nDraw\tx\nDraw\tx\n@/Game/FooAnim\tC\tARK\nTick\tx\n")
        stock.write_text("moving picture\t/Game/FooAnim (AnimBlueprintGeneratedClass)\t1")
        with mock.patch.multiple(ka, LIST=server, CLIENT_LIST=client, SEEN=stock):
            classes, only = ka.script_inventory("Foo")
            self.assertEqual(classes, {("/Game/Foo", "A"): ["Start", "Draw"], ("/Game/FooAnim", ""): None})
            self.assertEqual(only, {("/Game/Foo", "Draw")})
            self.assertIn(("/Game/Bar", "B"), ka.scripts_by_class())

    def test_plan_reasks_all_on_asker_or_hash_change(self):
        files = ka.Files(self.manifest, self.mods)
        dodo_chain = "/Game/PrimalEarth/Dinos/Dodo_BP|/Game/PrimalEarth/Dinos/Dino_Base"
        dodo_key = files.key(dodo_chain.split("|"))
        anim_key = files.key(["/Game/PrimalEarth/Dinos/Dodo_AnimBP"])
        empty_key = files.key(["/Game/PrimalEarth/Dinos/Empty_AnimBP"])
        mod_key = files.key(["/Game/Mods/Custom/ModItem"])

        verdicts = self.dir / "last.tsv"
        verdicts.write_text(
            "/Game/PrimalEarth/Dinos/Dodo_BP\tReceiveBeginPlay\texact\t10\t10\t2\t\t\n"
            "/Game/PrimalEarth/Dinos/Dodo_BP\tLayEgg\tdiffers\t10\t10\t2\tFoo\tdetail\n"
            "/Game/PrimalEarth/Dinos/Dodo_AnimBP\tBlueprintUpdateAnimation\texact\t5\t5\t1\t\t\n"
            "/Game/Mods/Custom/ModItem\tUseItem\texact\t4\t4\t1\t\t\n",
            encoding="utf-8",
        )
        index = self.dir / "index.tsv"
        index.write_text(
            f"/Game/PrimalEarth/Dinos/Dodo_BP\tReceiveBeginPlay\t{dodo_chain}\t{dodo_key}\toldasker\n"
            f"/Game/PrimalEarth/Dinos/Dodo_BP\tLayEgg\t{dodo_chain}\t{dodo_key}\toldasker\n"
            f"/Game/PrimalEarth/Dinos/Dodo_AnimBP\tBlueprintUpdateAnimation\t/Game/PrimalEarth/Dinos/Dodo_AnimBP\t{anim_key}\toldasker\n"
            f"/Game/PrimalEarth/Dinos/Empty_AnimBP\t*\t/Game/PrimalEarth/Dinos/Empty_AnimBP\t{empty_key}\toldasker\n"
            f"/Game/Mods/Custom/ModItem\tUseItem\t/Game/Mods/Custom/ModItem\t{mod_key}\toldasker\n",
            encoding="utf-8",
        )

        # A changed asker can ask more or different inputs, so every cached script and moving body is asked again,
        # including exact ones.
        with mock.patch.object(ka, "script_inventory", return_value=(self.fake_classes, set())), \
             mock.patch.object(ka, "asker", return_value="newasker"):
            ka.plan(self.dir, verdicts, index, self.manifest, self.mods, everything=False)
        asked = {(r[1], r[2]) for r in ka.rows(self.dir / "ask.tsv")}
        self.assertEqual(asked, {
            ("/Game/PrimalEarth/Dinos/Dodo_BP", "ReceiveBeginPlay"),
            ("/Game/PrimalEarth/Dinos/Dodo_BP", "LayEgg"),
            ("/Game/PrimalEarth/Dinos/Dodo_AnimBP", "*"),
            ("/Game/PrimalEarth/Dinos/Empty_AnimBP", "*"),
            ("/Game/Mods/Custom/ModItem", "UseItem"),
        })

        # When asker() is unchanged, nothing is asked.
        with mock.patch.object(ka, "script_inventory", return_value=(self.fake_classes, set())), \
             mock.patch.object(ka, "asker", return_value="oldasker"):
            ka.plan(self.dir, verdicts, index, self.manifest, self.mods, everything=False)
        self.assertEqual(ka.rows(self.dir / "ask.tsv"), [])
        self.assertEqual((self.dir / "parts").read_text(encoding="utf-8"), "[]")

        # When Dino_Base's hash changes, both Dodo_BP scripts are re-asked even though ReceiveBeginPlay was exact.
        make_manifest(self.manifest, {
            "PrimalEarth/Dinos/Dodo_BP": "1" * 40,
            "PrimalEarth/Dinos/Dino_Base": "9" * 40,
            "PrimalEarth/Dinos/Dodo_AnimBP": "3" * 40,
            "PrimalEarth/Dinos/Empty_AnimBP": "4" * 40,
        })
        with mock.patch.object(ka, "script_inventory", return_value=(self.fake_classes, set())), \
             mock.patch.object(ka, "asker", return_value="oldasker"):
            ka.plan(self.dir, verdicts, index, self.manifest, self.mods, everything=False)
        ask_rows = ka.rows(self.dir / "ask.tsv")
        self.assertEqual(
            {(r[1], r[2]) for r in ask_rows},
            {("/Game/PrimalEarth/Dinos/Dodo_BP", "ReceiveBeginPlay"), ("/Game/PrimalEarth/Dinos/Dodo_BP", "LayEgg")},
        )

    def test_shelve_and_merge_with_targeted_reach(self):
        files = ka.Files(self.manifest, self.mods)
        dodo_pkg = "/Game/PrimalEarth/Dinos/Dodo_BP"
        dodo_chain = f"{dodo_pkg}|/Game/PrimalEarth/Dinos/Dino_Base"
        dodo_key = files.key(dodo_chain.split("|"))
        shelf_num = files.shelf(dodo_pkg)

        (self.dir / "list.tsv").write_text(f"{dodo_pkg}\tReceiveBeginPlay\n{dodo_pkg}\tLayEgg\n", encoding="utf-8")
        (self.dir / "ask.tsv").write_text(f"0\t{dodo_pkg}\tLayEgg\n", encoding="utf-8")
        (self.dir / "last.tsv").write_text(
            f"{dodo_pkg}\tReceiveBeginPlay\texact\t10\t10\t2\t\t\n"
            f"{dodo_pkg}\tLayEgg\tdiffers\t10\t10\t2\tModifyCurrentStatusValue\tdetail\n",
            encoding="utf-8",
        )
        (self.dir / "index.tsv").write_text(
            f"{dodo_pkg}\tReceiveBeginPlay\t{dodo_chain}\t{dodo_key}\task1\n"
            f"{dodo_pkg}\tLayEgg\t{dodo_chain}\t{dodo_key}\task1\n",
            encoding="utf-8",
        )
        (self.dir / "reach.txt").write_text("ask\n", encoding="utf-8")

        old_shelf = self.dir / "old.txt"
        old_shelf.write_text(
            f"package\t{dodo_pkg}\tAPrimalDinoCharacter\t{dodo_chain}\n"
            "object\tself\tAPrimalDinoCharacter\t\n"
            "script\tReceiveBeginPlay\n"
            "run\tReceiveBeginPlay\t\t1\n"
            "did\t0:SetActorHiddenInGame\n"
            "script\tLayEgg\n"
            "run\tLayEgg\t\t1\n"
            "did\t0:ModifyCurrentStatusValue\n",
            encoding="utf-8",
        )
        part_gz = self.dir / "part-0-0.gz"
        with gzip.open(part_gz, "wt", encoding="utf-8") as gz:
            gz.write(
                f"package\t{dodo_pkg}\tAPrimalDinoCharacter\t{dodo_chain}\n"
                "object\tself\tAPrimalDinoCharacter\t\n"
                "script\tLayEgg\n"
                "run\tLayEgg\t\t1\n"
                "did\t0:ModifyCurrentStatusValue\n"
            )

        run_out = self.dir / "run.txt"
        need_out = self.dir / "need.txt"
        buf = io.StringIO()
        with mock.patch.object(ka, "asker", return_value="ask2"), redirect_stdout(buf):
            ka.shelve(shelf_num, self.dir, old_shelf, run_out, need_out, [str(part_gz)])

        # Updated shelf keeps ReceiveBeginPlay from old and replaces LayEgg with fresh.
        shelved = buf.getvalue()
        self.assertEqual(shelved.count("script\tReceiveBeginPlay"), 1)
        self.assertEqual(shelved.count("script\tLayEgg"), 1)
        # Need file lists both uassets in the chain.
        needs = set(need_out.read_text(encoding="utf-8").splitlines())
        self.assertEqual(needs, {
            "ShooterGame/Content/PrimalEarth/Dinos/Dodo_BP.uasset",
            "ShooterGame/Content/PrimalEarth/Dinos/Dino_Base.uasset",
        })
        # Merge replaces LayEgg verdict and updates index.tsv.
        fresh_v = self.dir / "v0.tsv"
        fresh_v.write_text(f"{dodo_pkg}\tReceiveBeginPlay\texact\t10\t10\t2\t\t\n{dodo_pkg}\tLayEgg\texact\t10\t10\t2\t\t\n", encoding="utf-8")
        out_v = self.dir / "out.tsv"
        ka.merge(self.dir, self.dir / "last.tsv", out_v, [str(fresh_v)])
        merged = ka.rows(out_v)
        self.assertEqual(len(merged), 2)
        self.assertEqual({(r[1], r[2]) for r in merged}, {("ReceiveBeginPlay", "exact"), ("LayEgg", "exact")})
        idx_rows = ka.rows(self.dir / "index.tsv")
        self.assertEqual({(r[1], r[4]) for r in idx_rows}, {("ReceiveBeginPlay", "ask1"), ("LayEgg", "ask2")})

    def test_packages_in_includes_line_row_chain(self):
        lines = [
            "line\t/Game/A/Child|/Game/A/Parent|UParentNative\n",
            "line\t/Game/B/Only|UNative\n",
            "line\tUNativeOnly\n",
            "makes\t/Game/C/Made|/Game/C/Also\n",
        ]
        self.assertEqual(
            ka.packages_in(lines),
            {"/Game/A/Child", "/Game/A/Parent", "/Game/B/Only", "/Game/C/Made", "/Game/C/Also"},
        )

    def test_packages_in_includes_every_game_asset_row(self):
        lines = [
            "package\t/Game/Classes/Caller\tAActor\t/Game/Classes/Caller|/Game/Classes/Base\n",
            "makes\t/Game/Library/Functions|/Game/Buffs/Emitter\n",
            "object\tasset /Game/Curves/FloatCurve.FloatCurve\tUCurveFloat\t\n",
            "object\tasset /Game/Curves/VectorCurve.VectorCurve\tUCurveVector\t\n",
            "object\tasset /Game/Curves/LinearCurve.LinearCurve\tUCurveLinearColor\t\n",
            "object\tasset /Game/Anims/Montage.Montage\tUAnimMontage\t\n",
            "object\tasset /Game/Anims/Sequence.Sequence\tUAnimSequence\t\n",
            "object\tasset /Game/Materials/MPC_VolcanoCaveCollection.MPC_VolcanoCaveCollection\tUMaterialParameterCollection\t\n",
            "object\tasset /Game/Materials/MI_Thing.MI_Thing\tUMaterialInstanceConstant\t\n",
            "object\tasset /Game/Effects/Particles/P_Hit.P_Hit\tUParticleSystem\t\n",
            "object\tasset /Game/Sounds/Cue.Cue\tUSoundCue\t\n",
            "object\tasset /Game/Sounds/Wave.Wave\tUSoundWave\t\n",
            "object\tasset /Game/Textures/T_Icon.T_Icon\tUTexture2D\t\n",
            "object\tasset /Game/Objects/NoTrailingTab.NoTrailingTab\tUMaterialParameterCollection\n",
            "object\tasset /Engine/EngineMaterials/DefaultMaterial.DefaultMaterial\tUMaterial\t\n",
            "object\tother.SomeClass\tAActor\t/Game/Objects/Chain\n",
            "object\tself\tAActor\t\n",
            "animation\t/Game/Anims/Run.Run\n",
        ]
        self.assertEqual(ka.packages_in(lines), {
            "/Game/Classes/Caller", "/Game/Classes/Base", "/Game/Library/Functions", "/Game/Buffs/Emitter",
            "/Game/Curves/FloatCurve", "/Game/Curves/VectorCurve", "/Game/Curves/LinearCurve",
            "/Game/Anims/Montage", "/Game/Anims/Sequence",
            "/Game/Materials/MPC_VolcanoCaveCollection", "/Game/Materials/MI_Thing",
            "/Game/Effects/Particles/P_Hit", "/Game/Sounds/Cue", "/Game/Sounds/Wave",
            "/Game/Textures/T_Icon", "/Game/Objects/NoTrailingTab", "/Game/Objects/Chain",
            "/Game/Anims/Run",
        })

    def test_replay_checks_recorded_dependencies_before_comparing(self):
        content = self.dir / "Content"
        lines = [
            "package\t/Game/Dinos/Pet\tAActor\t/Game/Dinos/Pet|/Game/Dinos/Base\n",
            "line\t/Game/Buffs/Emitter|APrimalBuff\n",
            "makes\t/Game/Library/Functions|/Game/Buffs/Emitter\n",
            "object\tself\tAActor\t/Game/Mods/Custom/Item\n",
            "animation\t/Game/Dinos/Run.Run\n",
            "line\t/Game/Levels/World|ALevelScriptActor\n",
        ]
        for rel in ("Dinos/Pet.uasset", "Dinos/Base.uasset", "Levels/World.umap",
                    "Mods/731604991/Item.uasset", "Dinos/Run.uasset"):
            path = content / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.touch()
        self.assertEqual(list(ka.missing_packages(content, lines)), ["Buffs/Emitter", "Library/Functions"])
        for rel in ("Buffs/Emitter.uasset", "Library/Functions.uasset"):
            path = content / rel
            path.parent.mkdir()
            path.touch()
        self.assertEqual(list(ka.missing_packages(content, lines)), [])
        with self.assertRaisesRegex(SystemExit, "invalid replay package"):
            list(ka.missing_packages(content, ["makes\t/Game/../outside\n"]))

    def test_replay_requires_material_parameter_collection_asset(self):
        content = self.dir / "Content"
        lines = [
            "package\t/Game/EndGame/Dinos/Drone/EndDrone_Character_BP\tAPrimalDinoCharacter\t"
            "/Game/EndGame/Dinos/Drone/EndDrone_Character_BP|/Game/PrimalEarth/CoreBlueprints/Dino_Character_BP\n",
            "line\t/Game/EndGame/CoreBlueprints/EndBoss_FunctionObject|UObject\n",
            "makes\t/Game/EndGame/CoreBlueprints/EndBoss_FunctionObject\n",
            "object\tasset /Game/PrimalEarth/Environment/VolcanoCave/Materials/MPC_VolcanoCaveCollection.MPC_VolcanoCaveCollection\tUMaterialParameterCollection\t\n",
            "object\tasset /Game/EndGame/Effects/Particles/EndBoss/Minions/P_Endboss_Drone_HitFX.P_Endboss_Drone_HitFX\tUParticleSystem\t\n",
            "object\tasset /Game/EndGame/Dinos/Drone/Animations/Drone-Hurt_Montage.Drone-Hurt_Montage\tUAnimMontage\t\n",
        ]
        for rel in ("EndGame/Dinos/Drone/EndDrone_Character_BP.uasset",
                    "PrimalEarth/CoreBlueprints/Dino_Character_BP.uasset",
                    "EndGame/CoreBlueprints/EndBoss_FunctionObject.uasset"):
            path = content / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.touch()
        self.assertEqual(list(ka.missing_packages(content, lines)), [
            "EndGame/Dinos/Drone/Animations/Drone-Hurt_Montage",
            "EndGame/Effects/Particles/EndBoss/Minions/P_Endboss_Drone_HitFX",
            "PrimalEarth/Environment/VolcanoCave/Materials/MPC_VolcanoCaveCollection",
        ])
        for rel in ("EndGame/Dinos/Drone/Animations/Drone-Hurt_Montage.uasset",
                    "EndGame/Effects/Particles/EndBoss/Minions/P_Endboss_Drone_HitFX.uasset",
                    "PrimalEarth/Environment/VolcanoCave/Materials/MPC_VolcanoCaveCollection.uasset"):
            path = content / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.touch()
        self.assertEqual(list(ka.missing_packages(content, lines)), [])

    def test_reach_modes(self):
        v = self.dir / "last.tsv"
        v.write_text("/Game/A\tF\texact\t1\t1\t1\t\t\n", encoding="utf-8")

        # No interpreter, CLI, workspace or compiler-pin changes -> ask
        with mock.patch.object(ka, "changed_since", return_value=[]):
            ka.reach(self.dir, v, "abc123", everything=False)
        self.assertEqual((self.dir / "reach.txt").read_text(encoding="utf-8").strip(), "ask")

        # Any interpreter, CLI, workspace or compiler-pin change -> all; there is no unsafe native-only diff narrowing.
        for path in (
            "blood-ark-bpvm/vm.blood",
            "blood-ark-bpvm/seldom_answers.blood",
            "blood-ark-core/lib.blood",
            "bin/blood-ark-bpvm/main.blood",
            "workspace.blood",
            "package.lock",
            ".github/actions/setup-blood/action.yml",
            ".github/workflows/scripts.yml",
            "tools/blood-path.sh",
            "tools/script-answers.sh",
        ):
            with self.subTest(path=path), mock.patch.object(ka, "changed_since", return_value=[path]):
                ka.reach(self.dir, v, "abc123", everything=False)
            self.assertEqual((self.dir / "reach.txt").read_text(encoding="utf-8").strip(), "all")

        # Git cannot tell what changed -> all
        with mock.patch.object(ka, "changed_since", return_value=None):
            ka.reach(self.dir, v, "abc123", everything=False)
        self.assertEqual((self.dir / "reach.txt").read_text(encoding="utf-8").strip(), "all")

        # Nightly / all flag -> all
        with mock.patch.object(ka, "changed_since", return_value=[]):
            ka.reach(self.dir, v, "abc123", everything=True)
        self.assertEqual((self.dir / "reach.txt").read_text(encoding="utf-8").strip(), "all")

    def test_changed_since_covers_interpreter_cli_workspace_and_compiler_paths(self):
        repo = self.dir / "repo"
        repo.mkdir()

        def git(*args):
            subprocess.run(["git", *args], cwd=repo, check=True, capture_output=True, text=True)

        paths = [
            "blood-ark-bpvm/vm.blood",
            "blood-ark-bpvm/seldom_answers.blood",
            "blood-ark-core/lib.blood",
            "bin/blood-ark-bpvm/main.blood",
            "workspace.blood",
            "package.lock",
            ".github/actions/setup-blood/action.yml",
            ".github/workflows/scripts.yml",
            "tools/blood-path.sh",
            "tools/script-answers.sh",
            "blood-ark-bpvm/foo_tests.blood",
        ]
        git("init", "-q")
        git("config", "user.email", "test@example.com")
        git("config", "user.name", "Test")
        for rel in paths:
            target = repo / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text("base\n", encoding="utf-8")
        git("add", "-A")
        git("commit", "-q", "-m", "base")

        parent = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
        with mock.patch.object(ka, "ROOT", repo):
            for rel in paths:
                (repo / rel).write_text("changed\n", encoding="utf-8")
                git("add", "-A")
                git("commit", "-q", "-m", rel)
                head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
                expected = [] if rel.endswith("_tests.blood") else [rel]
                self.assertEqual(ka.changed_since(parent), expected, rel)
                parent = head


    def test_client_only_scripts_split_and_cache(self):
        files = ka.Files(self.manifest, self.mods)
        dodo_pkg = "/Game/PrimalEarth/Dinos/Dodo_BP"
        dodo_chain = f"{dodo_pkg}|/Game/PrimalEarth/Dinos/Dino_Base"
        dodo_key = files.key(dodo_chain.split("|"))

        classes = {
            (dodo_pkg, "APrimalDinoCharacter"): ["ReceiveBeginPlay", "OnRep_HatColor"],
        }
        client_only = {(dodo_pkg, "OnRep_HatColor")}
        verdicts = self.dir / "last.tsv"
        verdicts.write_text(f"{dodo_pkg}\tReceiveBeginPlay\texact\t10\t10\t2\t\t\n", encoding="utf-8")
        client_verdicts = self.dir / "client-last.tsv"
        client_verdicts.write_text(f"{dodo_pkg}\tOnRep_HatColor\texact\t6\t6\t1\t\t\n", encoding="utf-8")
        index = self.dir / "index.tsv"
        index.write_text(
            f"{dodo_pkg}\tReceiveBeginPlay\t{dodo_chain}\t{dodo_key}\toldasker\n"
            f"{dodo_pkg}\tOnRep_HatColor\t{dodo_chain}\t{dodo_key}\toldasker\n",
            encoding="utf-8",
        )
        # With the same asker, both server and client-only cached scripts are reused.
        with mock.patch.object(ka, "script_inventory", return_value=(classes, client_only)), \
             mock.patch.object(ka, "asker", return_value="oldasker"):
            ka.plan(self.dir, verdicts, index, self.manifest, self.mods, everything=False)
        self.assertEqual(ka.rows(self.dir / "ask.tsv"), [])
        self.assertEqual(ka.rows(self.dir / "client-list.tsv"), [[dodo_pkg, "OnRep_HatColor"]])

        # A changed asker re-asks both server and client-only scripts.
        with mock.patch.object(ka, "script_inventory", return_value=(classes, client_only)), \
             mock.patch.object(ka, "asker", return_value="newasker"):
            ka.plan(self.dir, verdicts, index, self.manifest, self.mods, everything=False)
        self.assertEqual(
            {(r[1], r[2]) for r in ka.rows(self.dir / "ask.tsv")},
            {(dodo_pkg, "ReceiveBeginPlay"), (dodo_pkg, "OnRep_HatColor")},
        )
        self.assertEqual(ka.rows(self.dir / "client-list.tsv"), [[dodo_pkg, "OnRep_HatColor"]])

        # Merge splits server verdicts and client-only verdicts into separate files, requiring both scripts in the re-run package.
        (self.dir / "ask.tsv").write_text(f"0\t{dodo_pkg}\tOnRep_HatColor\n", encoding="utf-8")
        (self.dir / "reach.txt").write_text("ask\n", encoding="utf-8")
        out_server = self.dir / "server-out.tsv"
        out_client = self.dir / "client-out.tsv"
        fresh = self.dir / "fresh.tsv"
        fresh.write_text(f"{dodo_pkg}\tOnRep_HatColor\tdiffers\t6\t6\t2\tFoo\tdetail\n", encoding="utf-8")
        with self.assertRaisesRegex(SystemExit, "ReceiveBeginPlay"):
            ka.merge(self.dir, verdicts, out_server, [fresh], client_last=client_verdicts, client_out=out_client)
        fresh.write_text(verdicts.read_text() + fresh.read_text(), encoding="utf-8")
        ka.merge(self.dir, verdicts, out_server, [str(fresh)], client_last=client_verdicts, client_out=out_client)
        server_rows = ka.rows(out_server)
        client_rows = ka.rows(out_client)
        self.assertEqual([(r[0], r[1], r[2]) for r in server_rows], [(dodo_pkg, "ReceiveBeginPlay", "exact")])
        self.assertEqual([(r[0], r[1], r[2]) for r in client_rows], [(dodo_pkg, "OnRep_HatColor", "differs")])

    def test_failed_or_empty_ask_drops_stale_shelf_and_verdicts(self):
        files = ka.Files(self.manifest, self.mods)
        dodo_pkg = "/Game/PrimalEarth/Dinos/Dodo_BP"
        anim_pkg = "/Game/PrimalEarth/Dinos/Dodo_AnimBP"
        dodo_chain = f"{dodo_pkg}|/Game/PrimalEarth/Dinos/Dino_Base"
        dodo_key = files.key(dodo_chain.split("|"))
        anim_key = files.key([anim_pkg])
        shelf_num = files.shelf(dodo_pkg)

        (self.dir / "list.tsv").write_text(
            f"{dodo_pkg}\tReceiveBeginPlay\n{dodo_pkg}\tLayEgg\n{anim_pkg}\t*\n",
            encoding="utf-8",
        )
        # Re-ask LayEgg and whole Dodo_AnimBP, but provide NO part-*.gz (simulating failed/empty ask).
        (self.dir / "ask.tsv").write_text(
            f"0\t{dodo_pkg}\tLayEgg\n1\t{anim_pkg}\t*\n",
            encoding="utf-8",
        )
        (self.dir / "last.tsv").write_text(
            f"{dodo_pkg}\tReceiveBeginPlay\texact\t10\t10\t2\t\t\n"
            f"{dodo_pkg}\tLayEgg\texact\t10\t10\t2\t\t\n"
            f"{anim_pkg}\tBlueprintUpdateAnimation\texact\t5\t5\t1\t\t\n",
            encoding="utf-8",
        )
        (self.dir / "index.tsv").write_text(
            f"{dodo_pkg}\tReceiveBeginPlay\t{dodo_chain}\t{dodo_key}\task1\n"
            f"{dodo_pkg}\tLayEgg\t{dodo_chain}\t{dodo_key}\task1\n"
            f"{anim_pkg}\t*\t{anim_pkg}\t{anim_key}\task1\n",
            encoding="utf-8",
        )
        (self.dir / "reach.txt").write_text("ask\n", encoding="utf-8")

        # touch must say "write" for a shelf with re-asked scripts even when no part-*.gz arrived.
        touch_buf = io.StringIO()
        with redirect_stdout(touch_buf):
            ka.touch(shelf_num, self.dir)
        self.assertEqual(touch_buf.getvalue().strip(), "write")

        old_shelf = self.dir / "old.txt"
        old_shelf.write_text(
            f"package\t{dodo_pkg}\tAPrimalDinoCharacter\t{dodo_chain}\n"
            "object\tself\tAPrimalDinoCharacter\t\n"
            "script\tReceiveBeginPlay\n"
            "run\tReceiveBeginPlay\t\t1\n"
            "script\tLayEgg\n"
            "run\tLayEgg\t\t1\n",
            encoding="utf-8",
        )
        run_out = self.dir / "run.txt"
        need_out = self.dir / "need.txt"
        shelve_buf = io.StringIO()
        with mock.patch.object(ka, "asker", return_value="ask2"), redirect_stdout(shelve_buf):
            ka.shelve(shelf_num, self.dir, old_shelf, run_out, need_out, [])

        # Shelve keeps non-reasked ReceiveBeginPlay, but drops stale LayEgg.
        shelved = shelve_buf.getvalue()
        self.assertEqual(shelved.count("script\tReceiveBeginPlay"), 1)
        self.assertEqual(shelved.count("script\tLayEgg"), 0)
        idx_rows = ka.rows(self.dir / f"index-{shelf_num}.tsv")
        self.assertEqual([(r[0], r[1]) for r in idx_rows], [(dodo_pkg, "ReceiveBeginPlay")])

        # Merge fails without writing outputs or index when requested keys have no fresh rows.
        empty_fresh = self.dir / "empty.tsv"
        empty_fresh.write_text("", encoding="utf-8")
        out_v = self.dir / "out.tsv"
        out_v.write_text("sentinel\n", encoding="utf-8")
        with self.assertRaises(SystemExit) as raised:
            ka.merge(self.dir, self.dir / "last.tsv", out_v, [str(empty_fresh)])
        self.assertIn("LayEgg", str(raised.exception))
        self.assertEqual(out_v.read_text(encoding="utf-8"), "sentinel\n")
        self.assertTrue((self.dir / f"index-{shelf_num}.tsv").exists())
        self.assertEqual(
            sorted((r[0], r[1]) for r in ka.rows(self.dir / "index.tsv")),
            sorted([(dodo_pkg, "ReceiveBeginPlay"), (dodo_pkg, "LayEgg"), (anim_pkg, "*")]),
        )

    def test_merge_requires_complete_fresh_moving_body_and_reuses_incremental_answers(self):
        case = self.dir / "case"
        case.mkdir()
        (case / "list.tsv").write_text(
            "/Game/A\tReceiveBeginPlay\n/Game/A\tLayEgg\n/Game/B\t*\n/Game/C\t*\n",
            encoding="utf-8",
        )
        (case / "client-list.tsv").write_text("", encoding="utf-8")
        (case / "ask.tsv").write_text("0\t/Game/A\tLayEgg\n1\t/Game/B\t*\n2\t/Game/C\t*\n", encoding="utf-8")
        (case / "reach.txt").write_text("ask\n", encoding="utf-8")
        last = case / "last.tsv"
        last.write_text(
            "/Game/A\tReceiveBeginPlay\texact\t10\t10\t2\t\t\n"
            "/Game/A\tLayEgg\tdiffers\t10\t10\t2\tFoo\tdetail\n"
            "/Game/B\t\tcarries\t1\t\t\t/Game/B|/Game/Base\tBone\n"
            "/Game/B\tOldScript\texact\t3\t3\t1\t\t\n"
            "/Game/C\t\tcarries\t1\t\t\t/Game/C|/Game/Base\tBone\n"
            "/Game/C\tOldScript\texact\t3\t3\t1\t\t\n",
            encoding="utf-8",
        )
        fresh = case / "fresh.tsv"
        fresh.write_text(
            "/Game/A\tReceiveBeginPlay\texact\t10\t10\t2\t\t\n"
            "/Game/A\tLayEgg\texact\t10\t10\t3\t\t\n"
            "/Game/B\t\tcarries\t1\t\t\t/Game/B|/Game/Base\tBone\n"
            "/Game/B\tNewScript\texact\t4\t4\t1\t\t\n"
            "/Game/C\t\tcarries\t0\t\t\t/Game/C|/Game/Base\ttouches nothing\n",
            encoding="utf-8",
        )
        out = case / "out.tsv"
        (case / "index.tsv").write_text("/Game/B\tNewScript\t/Game/B\thash\tasker\n/Game/C\t*\t/Game/C\thash\tasker\n")
        ka.merge(case, last, out, [str(fresh)])
        merged = {(r[0], r[1]): r for r in ka.rows(out)}
        self.assertEqual(set(merged), {
            ("/Game/A", "ReceiveBeginPlay"),
            ("/Game/A", "LayEgg"),
            ("/Game/B", ""),
            ("/Game/B", "NewScript"),
            ("/Game/C", ""),
        })
        self.assertEqual(merged[("/Game/A", "ReceiveBeginPlay")][2], "exact")
        self.assertEqual(merged[("/Game/A", "LayEgg")][2], "exact")
        self.assertEqual(merged[("/Game/B", "NewScript")][2], "exact")

        # An ask-mode run with nothing to ask preserves every previous verdict without fresh rows.
        (case / "ask.tsv").write_text("", encoding="utf-8")
        out2 = case / "out2.tsv"
        ka.merge(case, out, out2, [])
        self.assertEqual(ka.rows(out2), ka.rows(out))

    def test_merge_fails_on_missing_malformed_or_incomplete_requested_results(self):
        def make_case(name, reach="ask\n"):
            case = self.dir / name
            case.mkdir()
            (case / "list.tsv").write_text("/Game/A\tA\n/Game/B\t*\n", encoding="utf-8")
            (case / "client-list.tsv").write_text("", encoding="utf-8")
            (case / "ask.tsv").write_text("0\t/Game/A\tA\n1\t/Game/B\t*\n", encoding="utf-8")
            (case / "reach.txt").write_text(reach, encoding="utf-8")
            (case / "last.tsv").write_text(
                "/Game/A\tA\texact\t1\t1\t1\t\t\n"
                "/Game/B\t\tcarries\t1\t\t\t/Game/B|/Game/Base\tBone\n"
                "/Game/B\tOld\texact\t1\t1\t1\t\t\n",
                encoding="utf-8",
            )
            out = case / "out.tsv"
            out.write_text("sentinel\n", encoding="utf-8")
            client_out = case / "client-out.tsv"
            client_out.write_text("sentinel-client\n", encoding="utf-8")
            return case, out, client_out

        complete_b = "/Game/B\t\tcarries\t1\t\t\t/Game/B|/Game/Base\tBone\n/Game/B\tNew\texact\t1\t1\t1\t\t\n"
        cases = {
            "missing_normal": "/Game/B\t\tcarries\t0\t\t\t/Game/B|/Game/Base\ttouches nothing\n",
            "malformed_normal": "/Game/A\tA\n" + complete_b,
            "missing_carries": "/Game/A\tA\texact\t1\t1\t1\t\t\n/Game/B\tNew\texact\t1\t1\t1\t\t\n",
            "incomplete_moving": "/Game/A\tA\texact\t1\t1\t1\t\t\n/Game/B\t\tcarries\t1\t\t\t/Game/B|/Game/Base\tBone\n",
        }
        for name, fresh_text in cases.items():
            case, out, client_out = make_case(name)
            fresh = case / "fresh.tsv"
            fresh.write_text(fresh_text, encoding="utf-8")
            with self.subTest(name=name), self.assertRaises(SystemExit):
                ka.merge(case, case / "last.tsv", out, [str(fresh)],
                         client_last=None, client_out=client_out)
            self.assertEqual(out.read_text(encoding="utf-8"), "sentinel\n")
            self.assertEqual(client_out.read_text(encoding="utf-8"), "sentinel-client\n")
            self.assertFalse((case / "index.tsv").exists())

    def test_merge_rejects_invalid_counts_and_conflicting_duplicates(self):
        def make_case(name):
            case = self.dir / name
            case.mkdir()
            (case / "list.tsv").write_text("/Game/A\tA\n/Game/B\t*\n", encoding="utf-8")
            (case / "client-list.tsv").write_text("", encoding="utf-8")
            (case / "ask.tsv").write_text("0\t/Game/A\tA\n1\t/Game/B\t*\n", encoding="utf-8")
            (case / "reach.txt").write_text("ask\n", encoding="utf-8")
            last = case / "last.tsv"
            last.write_text(
                "/Game/A\tA\texact\t1\t1\t1\t\t\n"
                "/Game/B\t\tcarries\t1\t\t\t/Game/B|/Game/Base\tBone\n"
                "/Game/B\tNew\texact\t1\t1\t1\t\t\n",
                encoding="utf-8",
            )
            out = case / "out.tsv"
            out.write_text("sentinel\n", encoding="utf-8")
            return case, out

        carries = "/Game/B\t\tcarries\t1\t\t\t/Game/B|/Game/Base\tBone\n/Game/B\tNew\texact\t1\t1\t1\t\t\n"
        cases = {
            "invalid_exact_steps": "/Game/A\tA\texact\t2\t1\t1\t\t\n" + carries,
            "invalid_exact_no_probes": "/Game/A\tA\texact\t1\t1\t0\t\t\n" + carries,
            "invalid_count": "/Game/A\tA\tpartly\tx\t2\t1\t\t\n" + carries,
            "invalid_carries_count": "/Game/A\tA\texact\t1\t1\t1\t\t\n/Game/B\t\tcarries\tx\t\t\t/Game/B|/Game/Base\tBone\n",
            "duplicate_conflict": "/Game/A\tA\texact\t1\t1\t1\t\t\n/Game/A\tA\tpartly\t1\t1\t1\t\t\n" + carries,
            "duplicate_conflict_and_invalid": (
                "/Game/A\tA\texact\t1\t1\t1\t\t\n"
                "/Game/A\tA\texact\t1\t1\t0\t\t\n"
                + carries
            ),
        }
        for name, fresh_text in cases.items():
            case, out = make_case(name)
            fresh = case / "fresh.tsv"
            fresh.write_text(fresh_text, encoding="utf-8")
            with self.subTest(name=name), self.assertRaises(SystemExit):
                ka.merge(case, case / "last.tsv", out, [str(fresh)])
            self.assertEqual(out.read_text(encoding="utf-8"), "sentinel\n")

    def test_merge_allows_carries_and_per_side_overrides(self):
        case = self.dir / "overrides"
        case.mkdir()
        (case / "list.tsv").write_text("/Game/A\tA\n/Game/B\t*\n", encoding="utf-8")
        (case / "client-list.tsv").write_text("", encoding="utf-8")
        (case / "ask.tsv").write_text("", encoding="utf-8")
        (case / "reach.txt").write_text("ask\n", encoding="utf-8")
        (case / "last.tsv").write_text(
            "/Game/A\tA\texact\t1\t1\t1\t\t\n"
            "/Game/B\t\tcarries\t1\t\t\t/Game/B|/Game/Base\tBone\n"
            "/Game/B\tNew\texact\t1\t1\t1\t\t\n",
            encoding="utf-8",
        )
        # The client side overrides the shared side for the same key.
        (case / "client-last.tsv").write_text("/Game/A\tA\tdiffers\t1\t1\t1\tFoo\tdetail\n", encoding="utf-8")
        out = case / "out.tsv"
        (case / "index.tsv").write_text("/Game/B\tNew\t/Game/B\thash\tasker\n")
        ka.merge(case, case / "last.tsv", out, [], client_last=case / "client-last.tsv")
        rows = {(r[0], r[1]): r for r in ka.rows(out)}
        self.assertEqual(rows[("/Game/A", "A")][2], "differs")
        self.assertEqual(rows[("/Game/B", "")][2], "carries")

        # Fresh files are peer shelves, never side overrides.
        (case / "reach.txt").write_text("all\n")
        first = case / "first.tsv"
        second = case / "second.tsv"
        first.write_text("/Game/A\tA\texact\t1\t1\t1\t\t\n/Game/B\t\tcarries\t0\t\t\t\t\n")
        second.write_text("/Game/A\tA\tpartly\t1\t1\t1\tno input reaches the rest\t\n")
        out2 = case / "out2.tsv"
        for paths in ([first, second], [second, first]):
            with self.assertRaisesRegex(SystemExit, "conflicting duplicate"):
                ka.merge(case, None, out2, paths)
            self.assertFalse(out2.exists())
        (case / "index.tsv").write_text("/Game/B\t*\t/Game/B\thash\tasker\n")
        ka.merge(case, None, out2, [first, first])
        self.assertEqual(out2.read_bytes(), first.read_bytes())

    def test_incremental_requires_complete_reused_inventory_and_matching_stock_names(self):
        case = self.dir
        (case / "list.tsv").write_text("/Game/A\tA\n/Game/B\t*\n/Game/C\tC\n")
        (case / "client-list.tsv").write_text("/Game/C\tC\n")
        (case / "reach.txt").write_text("ask\n")
        (case / "ask.tsv").write_text("")
        index = case / "index.tsv"
        index.write_text("/Game/B\tReal\t/Game/B\thash\tasker\n")
        common, client = case / "common", case / "client"
        out, other = case / "out", case / "other"
        normal = "/Game/A\tA\texact\t1\t1\t1\t\t\n"
        carry = "/Game/B\t\tcarries\t1\t\t\t\t\n"
        script = "/Game/B\tReal\tpartly\t1\t2\t1\t\t\n"
        only = "/Game/C\tC\tunasked\t0\t0\t0\t\t\n"
        complete = normal + carry + script
        for stock, side in [(carry + script, only), (complete, ""), (normal + script, only),
                            (normal + carry, only), (complete.replace("Real", "Other"), only)]:
            common.write_text(stock)
            client.write_text(side)
            with self.assertRaisesRegex(SystemExit, "incomplete"):
                ka.merge(case, common, out, [], client, other)
            self.assertFalse(out.exists())
            self.assertFalse(other.exists())
        common.write_text(complete)
        for stale in [normal, normal.replace("/Game/A", "/Game/D")]:
            fresh = case / "stale"
            fresh.write_text(stale)
            with self.assertRaisesRegex(SystemExit, "unexpected fresh"):
                ka.merge(case, common, out, [fresh], client, other)
        ka.merge(case, common, out, [], client, other)
        self.assertEqual(out.read_text(), complete)
        self.assertEqual(other.read_text(), only)
        for name in ("ask.tsv", "client-list.tsv", "index.tsv"):
            path = case / name
            saved = path.read_bytes()
            path.unlink()
            with self.subTest(name=name), self.assertRaises(SystemExit):
                ka.merge(case, common, out, [], client, other)
            path.write_bytes(saved)

    def test_merge_reach_all_requires_every_listed_key_fresh(self):
        case = self.dir / "all_case"
        case.mkdir()
        (case / "list.tsv").write_text("/Game/A\tA\n/Game/A\tB\n/Game/C\t*\n", encoding="utf-8")
        (case / "client-list.tsv").write_text("", encoding="utf-8")
        (case / "ask.tsv").write_text("", encoding="utf-8")
        (case / "reach.txt").write_text("all\n", encoding="utf-8")
        (case / "last.tsv").write_text(
            "/Game/A\tA\texact\t1\t1\t1\t\t\n"
            "/Game/A\tB\texact\t2\t2\t1\t\t\n"
            "/Game/C\t\tcarries\t1\t\t\t/Game/C|/Game/Base\tBone\n"
            "/Game/C\tOld\texact\t1\t1\t1\t\t\n",
            encoding="utf-8",
        )
        partial = case / "partial.tsv"
        partial.write_text(
            "/Game/A\tA\texact\t1\t1\t1\t\t\n"
            "/Game/C\t\tcarries\t0\t\t\t/Game/C|/Game/Base\ttouches nothing\n",
            encoding="utf-8",
        )
        out = case / "out.tsv"
        with self.assertRaises(SystemExit) as raised:
            ka.merge(case, case / "last.tsv", out, [str(partial)])
        self.assertIn("/Game/A\tB", str(raised.exception))
        self.assertFalse(out.exists())

        # Missing reach.txt is conservative and also requires every listed key fresh.
        (case / "reach.txt").unlink()
        with self.assertRaises(SystemExit):
            ka.merge(case, case / "last.tsv", out, [str(partial)])

        complete = case / "complete.tsv"
        complete.write_text(
            "/Game/A\tA\tpartly\t1\t1\t1\tno input reaches the rest\t\n"
            "/Game/A\tB\texact\t2\t2\t1\t\t\n"
            "/Game/C\t\tcarries\t0\t\t\t/Game/C|/Game/Base\ttouches nothing\n",
            encoding="utf-8",
        )
        (case / "index.tsv").write_text("/Game/C\t*\t/Game/C\thash\tasker\n")
        ka.merge(case, case / "last.tsv", out, [str(complete)])
        rows = ka.rows(out)
        self.assertEqual([(r[0], r[1], r[2]) for r in rows], [
            ("/Game/A", "A", "partly"),
            ("/Game/A", "B", "exact"),
            ("/Game/C", "", "carries"),
        ])


if __name__ == "__main__":
    unittest.main()

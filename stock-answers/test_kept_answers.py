"""Tests for hash-cached ARK script answers and reachable-only comparison (`kept_answers.py`)."""
import gzip
import io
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

    def test_plan_caches_exact_and_reasks_changed_hash_or_non_exact(self):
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

        # When asker() changed, exact scripts (and 0-script moving bodies) are kept; only non-exact LayEgg is asked!
        with mock.patch.object(ka, "script_inventory", return_value=(self.fake_classes, set())), \
             mock.patch.object(ka, "asker", return_value="newasker"):
            ka.plan(self.dir, verdicts, index, self.manifest, self.mods, everything=False)
        ask_rows = ka.rows(self.dir / "ask.tsv")
        self.assertEqual(ask_rows, [["0", "/Game/PrimalEarth/Dinos/Dodo_BP", "LayEgg"]])

        # When asker() is unchanged, nothing is asked!
        with mock.patch.object(ka, "script_inventory", return_value=(self.fake_classes, set())), \
             mock.patch.object(ka, "asker", return_value="oldasker"):
            ka.plan(self.dir, verdicts, index, self.manifest, self.mods, everything=False)
        self.assertEqual(ka.rows(self.dir / "ask.tsv"), [])
        self.assertEqual((self.dir / "parts").read_text(encoding="utf-8"), "[]")

        # When Dino_Base's hash changes, BOTH Dodo_BP scripts are re-asked even though ReceiveBeginPlay was exact!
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
        (self.dir / "reach.txt").write_text("natives\tModifyCurrentStatusValue\n", encoding="utf-8")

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
        fresh_v.write_text(f"{dodo_pkg}\tLayEgg\texact\t10\t10\t2\t\t\n", encoding="utf-8")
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

    def test_reach_modes(self):
        v = self.dir / "last.tsv"
        v.write_text("/Game/A\tF\texact\t1\t1\t1\t\t\n", encoding="utf-8")

        # No blood-ark-bpvm changes -> ask
        with mock.patch.object(ka, "changed_since", return_value=[]):
            ka.reach(self.dir, v, "abc123", everything=False)
        self.assertEqual((self.dir / "reach.txt").read_text(encoding="utf-8").strip(), "ask")

        # Native-only file change -> natives
        with mock.patch.object(ka, "changed_since", return_value=["blood-ark-bpvm/seldom_answers.blood"]), \
             mock.patch.object(ka, "diff_natives", return_value={"GetFloatValue"}):
            ka.reach(self.dir, v, "abc123", everything=False)
        self.assertEqual((self.dir / "reach.txt").read_text(encoding="utf-8").strip(), "natives\tGetFloatValue")

        # Core VM file change -> all
        with mock.patch.object(ka, "changed_since", return_value=["blood-ark-bpvm/vm.blood"]):
            ka.reach(self.dir, v, "abc123", everything=False)
        self.assertEqual((self.dir / "reach.txt").read_text(encoding="utf-8").strip(), "all")

        # Nightly / all flag -> all
        with mock.patch.object(ka, "changed_since", return_value=[]):
            ka.reach(self.dir, v, "abc123", everything=True)
        self.assertEqual((self.dir / "reach.txt").read_text(encoding="utf-8").strip(), "all")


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
        with mock.patch.object(ka, "script_inventory", return_value=(classes, client_only)), \
             mock.patch.object(ka, "asker", return_value="newasker"):
            ka.plan(self.dir, verdicts, index, self.manifest, self.mods, everything=False)
        # Both server and client-only exact scripts are cached even when asker() changes.
        self.assertEqual(ka.rows(self.dir / "ask.tsv"), [])
        self.assertEqual(ka.rows(self.dir / "client-list.tsv"), [[dodo_pkg, "OnRep_HatColor"]])

        # Merge splits server verdicts and client-only verdicts into separate files.
        out_server = self.dir / "server-out.tsv"
        out_client = self.dir / "client-out.tsv"
        fresh = self.dir / "fresh.tsv"
        fresh.write_text(f"{dodo_pkg}\tOnRep_HatColor\texact\t6\t6\t2\t\t\n", encoding="utf-8")
        ka.merge(self.dir, verdicts, out_server, [str(fresh)], client_last=client_verdicts, client_out=out_client)
        self.assertEqual([(r[0], r[1]) for r in ka.rows(out_server)], [(dodo_pkg, "ReceiveBeginPlay")])
        self.assertEqual([(r[0], r[1]) for r in ka.rows(out_client)], [(dodo_pkg, "OnRep_HatColor")])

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

        # Merge drops stale verdicts for re-asked LayEgg and whole Dodo_AnimBP when 0 fresh rows arrive.
        empty_fresh = self.dir / "empty.tsv"
        empty_fresh.write_text("", encoding="utf-8")
        out_v = self.dir / "out.tsv"
        ka.merge(self.dir, self.dir / "last.tsv", out_v, [str(empty_fresh)])
        self.assertEqual([(r[0], r[1]) for r in ka.rows(out_v)], [(dodo_pkg, "ReceiveBeginPlay")])


if __name__ == "__main__":
    unittest.main()

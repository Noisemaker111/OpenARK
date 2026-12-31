#!/usr/bin/env python3
"""Unit tests for tools/answer-cache.py."""
import importlib.util
import json
import os
import tempfile
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location("answer_cache", Path(__file__).with_name("answer-cache.py"))
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MOD)


class AnswerCacheTests(unittest.TestCase):
    def make_tsvs(self, root: Path) -> list[Path]:
        files = {
            "native-batch.tsv": "# Foo::Bar\tframe...\teffect\nFoo::Bar\tsubj\t1\t2\n",
            "effects.tsv": "# UParticleSystemComponent::TickComponent\tx\ty\n",
            "materials.tsv": "# UMaterialInstance::GetScalarParameterValue\tx\ty\n",
            "curves.tsv": "# FRichCurve::Eval\tx\ty\n",
        }
        out = []
        for name, content in files.items():
            p = root / name
            p.write_text(content, encoding="utf-8")
            out.append(p)
        return sorted(out)

    def test_client_functions_touch_frames_and_ordinary_sheets(self):
        with tempfile.TemporaryDirectory() as tmp:
            tsvs = self.make_tsvs(Path(tmp))
            every = {p.name for p in tsvs}
            for path in (
                "blood-ark-client/functions/frame.blood",
                "blood-ark-client/functions/native_foo.blood",
            ):
                self.assertEqual(MOD.affected_by_diff("client", [path], tsvs), every, path)
            # The server does not link the client's functions package.
            self.assertEqual(MOD.affected_by_diff("server", ["blood-ark-client/functions/native_foo.blood"], tsvs), set())

    def test_client_functions_touch_real_ordinary_sheet_classes(self):
        answers = Path(__file__).resolve().parent.parent / "client-answers" / "answers"
        if not answers.is_dir():
            self.skipTest("client answer sheets are not in this checkout")
        tsvs = sorted(answers.glob("*.tsv"))
        got = MOD.affected_by_diff("client", ["blood-ark-client/functions/frame.blood"], tsvs)
        self.assertEqual(got, {p.name for p in tsvs})
        # Compare still only moves frame comparison, not ordinary answer sheets.
        frames = {p.name for p in tsvs if "frame" in MOD.client_inputs(p)}
        self.assertEqual(MOD.affected_by_diff("client", ["blood-ark-client/compare/effects.blood"], tsvs), frames)
        # The compare CLI is a separate workspace package, not part of the client build.
        self.assertEqual(MOD.affected_by_diff("client", ["blood-ark-client/compare-cli/main.blood"], tsvs), set())

    def test_client_native_and_shader_dependencies(self):
        with tempfile.TemporaryDirectory() as tmp:
            sheets = self.make_tsvs(Path(tmp))
            mixed = Path(tmp) / "mixed.tsv"
            mixed.write_text("# A\tx\ty\n# TShaderMap<FGlobalShaderType>::GetShader<F>\tframe...\teffect\n")
            sheets.append(mixed)
            for path in ("blood-ark-client/compare/effects.blood", "client-answers/private-calls.tsv"):
                self.assertEqual(MOD.affected_by_diff("client", [path], sheets), {"native-batch.tsv", mixed.name})
            self.assertIn(mixed.name, MOD.affected_by_diff("client", ["blood-ark-client/ue4_curves.blood"], sheets))
            self.assertEqual(MOD.affected_by_diff("client", ["client-answers/shader-map.tsv"], sheets), {mixed.name})
            self.assertEqual(MOD.affected_by_diff("client", ["client-answers/shader-verdicts.tsv"], sheets), set())
            for path in ("blood-ark-client/stock_answers_shaders.blood", "tools/answer-cache.py"):
                self.assertEqual(MOD.affected_by_diff("client", [path], sheets), {p.name for p in sheets})

    def test_client_single_tsv_only_touches_that_tsv(self):
        with tempfile.TemporaryDirectory() as tmp:
            tsvs = self.make_tsvs(Path(tmp))
            got = MOD.affected_by_diff("client", ["client-answers/answers/curves.tsv"], tsvs)
            self.assertEqual(got, {"curves.tsv"})

    def test_client_non_function_code_touches_non_frames(self):
        with tempfile.TemporaryDirectory() as tmp:
            tsvs = self.make_tsvs(Path(tmp))
            got = MOD.affected_by_diff("client", ["blood-ark-client/ue4_curves.blood"], tsvs)
            self.assertEqual(got, {"effects.tsv", "materials.tsv", "curves.tsv"})

    def test_client_core_change_touches_everything(self):
        with tempfile.TemporaryDirectory() as tmp:
            tsvs = self.make_tsvs(Path(tmp))
            got = MOD.affected_by_diff("client", ["blood-ark-core/math.blood"], tsvs)
            self.assertEqual(got, {"native-batch.tsv", "effects.tsv", "materials.tsv", "curves.tsv"})

    def test_list_only_change_touches_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            tsvs = self.make_tsvs(Path(tmp))
            self.assertEqual(MOD.affected_by_diff("client", ["ark-client-list/main.blood"], tsvs), set())
            self.assertEqual(MOD.affected_by_diff("server", ["ark-server-list/main.blood"], tsvs), set())

    def test_server_shared_inputs_touch_everything(self):
        with tempfile.TemporaryDirectory() as tmp:
            tsvs = self.make_tsvs(Path(tmp))
            every = {p.name for p in tsvs}
            for path in (
                "tools/stock-answers.sh",
                "blood-ark-server/stock_answers.blood",
                "blood-ark-frame/frame.blood",
                "blood-ark-client/mod-host/mod_host.blood",
                ".github/workflows/server-list.yml",
            ):
                self.assertEqual(MOD.affected_by_diff("server", [path], tsvs), every, path)

    def test_client_shared_inputs_touch_everything(self):
        with tempfile.TemporaryDirectory() as tmp:
            tsvs = self.make_tsvs(Path(tmp))
            every = {p.name for p in tsvs}
            for path in (
                "blood-ark-frame/frame.blood",
                ".github/workflows/server-list.yml",
                "tools/client-answers.sh",
            ):
                self.assertEqual(MOD.affected_by_diff("client", [path], tsvs), every, path)

    def test_server_single_tsv_and_ask_script_preserve_slices(self):
        with tempfile.TemporaryDirectory() as tmp:
            tsvs = self.make_tsvs(Path(tmp))
            self.assertEqual(MOD.affected_by_diff("server", ["stock-answers/answers/curves.tsv"], tsvs), {"curves.tsv"})
            self.assertEqual(MOD.affected_by_diff("server", ["stock-answers/questions.py"], tsvs), set())

    def test_changed_files_since_includes_dirty_checkout(self):
        import subprocess
        old = os.getcwd()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            def git(*args):
                subprocess.run(["git", *args], cwd=root, check=True, capture_output=True, text=True)
            try:
                git("init", "-q")
                git("config", "user.name", "test")
                git("config", "user.email", "test@example.com")
                (root / "tracked.blood").write_text("one\n", encoding="utf-8")
                git("add", "tracked.blood")
                git("commit", "-q", "-m", "base")
                commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
                (root / "tracked.blood").write_text("two\n", encoding="utf-8")
                (root / "new.blood").write_text("new\n", encoding="utf-8")
                os.chdir(root)
                got = MOD.changed_files_since(commit)
                self.assertEqual(got, ["new.blood", "tracked.blood"])
            finally:
                os.chdir(old)

    def test_shard_by_size_balances(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name, sz in [("big.tsv", 1000), ("m1.tsv", 500), ("m2.tsv", 500), ("s1.tsv", 100)]:
                (root / name).write_bytes(b"x" * sz)
            shards = MOD.shard_by_size(sorted(root.glob("*.tsv")), 2)
            self.assertEqual(len(shards), 2)
            self.assertEqual(sorted(x for s in shards for x in s), ["big.tsv", "m1.tsv", "m2.tsv", "s1.tsv"])
            # big.tsv (1000) should be in one shard, m1+m2 (1000) in the other
            sizes = [sum((root / x).stat().st_size for x in s) for s in shards]
            self.assertEqual(sorted(sizes), [1000, 1100])

    def test_merge_server_and_client(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ans = root / "answers"
            ans.mkdir()
            (ans / "a.tsv").write_text("# A\tx\ty\n", encoding="utf-8")
            (ans / "b.tsv").write_text("# B\tx\ty\n", encoding="utf-8")
            cache = root / "cache"
            fdir = cache / "files"
            fdir.mkdir(parents=True)
            for name in ("a.tsv", "b.tsv"):
                (fdir / f"{name}.verdicts.tsv").write_text(f"{name}\tcol\t1\t0\t0\t\t\t\n", encoding="utf-8")
                (fdir / f"{name}.subjects.tsv").write_text(f"s\t{name}\t1\t0\t0\n", encoding="utf-8")
                (fdir / f"{name}.values.tsv").write_text(f"s\tv\t{name}\t1\t0\t0\n", encoding="utf-8")
            # Also a stale file to verify pruning
            (fdir / "deleted.tsv.verdicts.tsv").write_text("stale\n", encoding="utf-8")
            rc = MOD.cmd_merge("server", cache, ans)
            self.assertEqual(rc, 0)
            self.assertFalse((fdir / "deleted.tsv.verdicts.tsv").exists())
            verdicts = (root / "verdicts.tsv").read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(verdicts), 3)
            self.assertTrue(verdicts[0].startswith("function\tcolumn\t"))
            idx = json.loads((cache / "index.json").read_text(encoding="utf-8"))
            self.assertEqual(sorted(idx["files"].keys()), ["a.tsv", "b.tsv"])


if __name__ == "__main__":
    unittest.main()

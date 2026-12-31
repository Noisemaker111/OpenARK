#!/usr/bin/env python3
"""Unit tests for tools/answer-cache.py."""
import importlib.util
import json
import os
import subprocess
import tempfile
import unittest
from contextlib import contextmanager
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


def _write_results(cache: Path, side: str, name: str, verdicts: str, subjects: str | None = None, values: str | None = None) -> None:
    files = cache / "files"
    files.mkdir(parents=True, exist_ok=True)
    (files / f"{name}.verdicts.tsv").write_text(verdicts, encoding="utf-8")
    if side == "server":
        (files / f"{name}.subjects.tsv").write_text(subjects or "", encoding="utf-8")
        (files / f"{name}.values.tsv").write_text(values or "", encoding="utf-8")


def _read_plan(cache: Path) -> dict:
    return json.loads((cache / "plan.json").read_text(encoding="utf-8"))


@contextmanager
def _fixture(side: str, sheets: dict[str, str], extra_files: dict[str, str] | None = None):
    old = os.getcwd()
    with tempfile.TemporaryDirectory() as tmp, tempfile.TemporaryDirectory() as cache_tmp:
        root = Path(tmp)
        cache = Path(cache_tmp)
        def git(*args: str) -> None:
            subprocess.run(["git", *args], cwd=root, check=True, capture_output=True, text=True)
        git("init", "-q")
        git("config", "user.name", "test")
        git("config", "user.email", "test@example.com")
        source = "blood-ark-server/ui.blood" if side == "server" else "blood-ark-client/ui.blood"
        files = {source: "base\n"}
        if extra_files:
            files.update(extra_files)
        for path, text in files.items():
            p = root / path
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(text, encoding="utf-8")
        answers = Path("stock-answers/answers" if side == "server" else "client-answers/answers")
        (root / answers).mkdir(parents=True, exist_ok=True)
        for name, text in sheets.items():
            (root / answers / name).write_text(text, encoding="utf-8")
        git("add", ".")
        git("commit", "-q", "-m", "fixture")
        os.chdir(root)
        try:
            yield root, answers, cache
        finally:
            os.chdir(old)


class AnswerCacheIntegrityTests(unittest.TestCase):
    def test_stock_cli_blood_affects_frame_and_ordinary_client_sheets(self):
        with tempfile.TemporaryDirectory() as tmp:
            tsvs = AnswerCacheTests().make_tsvs(Path(tmp))
            mixed = Path(tmp) / "mixed.tsv"
            mixed.write_text("# A\tx\ty\n# TShaderMap<FGlobalShaderType>::GetShader<F>\tframe...\teffect\n", encoding="utf-8")
            sheets = sorted(tsvs + [mixed])
            every = {p.name for p in sheets}
            self.assertEqual(MOD.affected_by_diff("client", ["blood-ark-client/stock_cli.blood"], sheets), every)

    def test_dirty_source_evidence_is_not_reused_as_clean_after_restore_both_sides(self):
        for side, sheet, source in (
            ("client", "ui.tsv", "blood-ark-client/ui.blood"),
            ("server", "ui.tsv", "blood-ark-server/ui.blood"),
        ):
            with self.subTest(side=side):
                with _fixture(side, {sheet: "# A\tx\ty\nA\ts\t1\t2\n"}) as (root, answers, cache):
                    clean = "A\tx\t1\t0\t0\t\t\t\n"
                    dirty = "A\tx\t0\t1\t0\t\t\t\n"
                    _write_results(cache, side, sheet, clean)
                    self.assertEqual(MOD.cmd_merge(side, cache, answers), 0)
                    self.assertEqual(MOD.cmd_plan(side, cache, "", 1, False), 0)
                    self.assertEqual(_read_plan(cache)["run"], [])
                    # Dirty source is planned and merged; its content hash is recorded as provenance.
                    (root / source).write_text("dirty\n", encoding="utf-8")
                    self.assertEqual(MOD.cmd_plan(side, cache, "", 1, False), 0)
                    self.assertEqual(_read_plan(cache)["run"], [sheet])
                    _write_results(cache, side, sheet, dirty)
                    self.assertEqual(MOD.cmd_merge(side, cache, answers), 0)
                    self.assertEqual(MOD.cmd_plan(side, cache, "", 1, False), 0)
                    self.assertEqual(_read_plan(cache)["run"], [])
                    # Restoring the clean working tree invalidates evidence produced by the dirty tree.
                    (root / source).write_text("base\n", encoding="utf-8")
                    self.assertEqual(MOD.cmd_plan(side, cache, "", 1, False), 0)
                    self.assertEqual(_read_plan(cache)["run"], [sheet])
                    _write_results(cache, side, sheet, clean)
                    self.assertEqual(MOD.cmd_merge(side, cache, answers), 0)
                    self.assertEqual(MOD.cmd_plan(side, cache, "", 1, False), 0)
                    self.assertEqual(_read_plan(cache)["run"], [])

    def test_cached_result_is_digest_checked_and_legitimate_empty_aux_is_valid(self):
        for side, sheet in (("client", "ui.tsv"), ("server", "ui.tsv")):
            with self.subTest(side=side):
                with _fixture(side, {sheet: "# A\tx\ty\nA\ts\t1\t2\n"}) as (root, answers, cache):
                    files = cache / "files"
                    verdict = "A\tx\t1\t0\t0\t\t\t\n"
                    _write_results(cache, side, sheet, verdict, subjects="", values="")
                    self.assertEqual(MOD.cmd_merge(side, cache, answers), 0)
                    self.assertEqual(MOD.cmd_plan(side, cache, "", 1, False), 0)
                    self.assertEqual(_read_plan(cache)["run"], [])
                    # A truncated primary verdict must not count as a valid cached result.
                    (files / f"{sheet}.verdicts.tsv").write_text("", encoding="utf-8")
                    self.assertEqual(MOD.cmd_plan(side, cache, "", 1, False), 0)
                    self.assertIn(sheet, _read_plan(cache)["run"])
                    # Restoring the exact bytes makes the recorded digest valid again.
                    (files / f"{sheet}.verdicts.tsv").write_text(verdict, encoding="utf-8")
                    self.assertEqual(MOD.cmd_plan(side, cache, "", 1, False), 0)
                    self.assertEqual(_read_plan(cache)["run"], [])
                    # Deleted cached result files invalidate the sheet too.
                    (files / f"{sheet}.verdicts.tsv").unlink()
                    self.assertEqual(MOD.cmd_plan(side, cache, "", 1, False), 0)
                    self.assertEqual(_read_plan(cache)["run"], [sheet])

    def test_partial_overwrite_with_old_index_invalidates_only_that_result(self):
        with _fixture("server", {
            "a.tsv": "# A\tx\ty\nA\ts\t1\t2\n",
            "b.tsv": "# B\tx\ty\nB\ts\t1\t2\n",
        }) as (root, answers, cache):
            files = cache / "files"
            _write_results(cache, "server", "a.tsv", "A\tx\t1\t0\t0\t\t\t\n", subjects="s\tA\t1\t0\t0\n")
            _write_results(cache, "server", "b.tsv", "B\tx\t1\t0\t0\t\t\t\n", subjects="s\tB\t1\t0\t0\n")
            self.assertEqual(MOD.cmd_merge("server", cache, answers), 0)
            # Simulate an aborted shard overwriting a cached file while index.json still has the old digest.
            (files / "a.tsv.subjects.tsv").write_text("partial", encoding="utf-8")
            self.assertEqual(MOD.cmd_plan("server", cache, "", 1, False), 0)
            self.assertEqual(_read_plan(cache)["run"], ["a.tsv"])
            # A merge that fails before writing leaves the previous merged tables untouched.
            before = (root / "stock-answers" / "verdicts.tsv").read_text(encoding="utf-8")
            (files / "b.tsv.values.tsv").unlink()
            self.assertEqual(MOD.cmd_merge("server", cache, answers), 1)
            self.assertEqual((root / "stock-answers" / "verdicts.tsv").read_text(encoding="utf-8"), before)
            _write_results(cache, "server", "b.tsv", "B\tx\t1\t0\t0\t\t\t\n", subjects="s\tB\t1\t0\t0\n")
            (files / "a.tsv.verdicts.tsv").write_text("", encoding="utf-8")
            self.assertEqual(MOD.cmd_merge("server", cache, answers), 1)
            self.assertEqual((root / "stock-answers" / "verdicts.tsv").read_text(encoding="utf-8"), before)

    def test_unrelated_changes_reuse_cache_and_stock_cli_reruns_both_client_sheet_types(self):
        with _fixture(
            "client",
            {
                "ordinary.tsv": "# A\tx\ty\nA\ts\t1\t2\n",
                "native.tsv": "# Foo\tframe...\teffect\nFoo\ts\t1\t2\n",
            },
            extra_files={
                "blood-ark-client/stock_cli.blood": "base\n",
                "blood-ark-client/compare/effects.blood": "base\n",
                "docs/notes.md": "base\n",
            },
        ) as (root, answers, cache):
            _write_results(cache, "client", "ordinary.tsv", "A\tx\t1\t0\t0\t\t\t\n")
            _write_results(cache, "client", "native.tsv", "Foo\teffect\t1\t0\t0\t\t\t\n")
            self.assertEqual(MOD.cmd_merge("client", cache, answers), 0)
            (root / "docs" / "notes.md").write_text("unrelated\n", encoding="utf-8")
            self.assertEqual(MOD.cmd_plan("client", cache, "", 1, False), 0)
            self.assertEqual(_read_plan(cache)["run"], [])
            (root / "blood-ark-client" / "compare" / "effects.blood").write_text("frame\n", encoding="utf-8")
            self.assertEqual(MOD.cmd_plan("client", cache, "", 1, False), 0)
            self.assertEqual(_read_plan(cache)["run"], ["native.tsv"])
            (root / "blood-ark-client" / "stock_cli.blood").write_text("entry\n", encoding="utf-8")
            self.assertEqual(MOD.cmd_plan("client", cache, "", 1, False), 0)
            self.assertEqual(_read_plan(cache)["run"], ["native.tsv", "ordinary.tsv"])

    def test_deleted_source_and_answer_sheet_invalidate_and_prune(self):
        with _fixture("client", {
            "a.tsv": "# A\tx\ty\nA\ts\t1\t2\n",
            "b.tsv": "# B\tx\ty\nB\ts\t1\t2\n",
        }) as (root, answers, cache):
            files = cache / "files"
            _write_results(cache, "client", "a.tsv", "A\tx\t1\t0\t0\t\t\t\n")
            _write_results(cache, "client", "b.tsv", "B\tx\t1\t0\t0\t\t\t\n")
            self.assertEqual(MOD.cmd_merge("client", cache, answers), 0)
            # Deleting a tracked source file invalidates its sheets until it is restored with the same content.
            source = root / "blood-ark-client" / "ui.blood"
            source.unlink()
            self.assertEqual(MOD.cmd_plan("client", cache, "", 1, False), 0)
            self.assertEqual(_read_plan(cache)["run"], ["a.tsv", "b.tsv"])
            source.write_text("base\n", encoding="utf-8")
            self.assertEqual(MOD.cmd_plan("client", cache, "", 1, False), 0)
            self.assertEqual(_read_plan(cache)["run"], [])
            # Deleting an answer sheet removes it from the plan and prunes its cached outputs at merge.
            (root / answers / "a.tsv").unlink()
            self.assertEqual(MOD.cmd_plan("client", cache, "", 1, False), 0)
            self.assertEqual(_read_plan(cache)["run"], [])
            self.assertEqual(MOD.cmd_merge("client", cache, answers), 0)
            self.assertFalse((files / "a.tsv.verdicts.tsv").exists())
            self.assertEqual(MOD.cmd_plan("client", cache, "", 1, False), 0)
            self.assertEqual(_read_plan(cache)["run"], [])


if __name__ == "__main__":
    unittest.main()

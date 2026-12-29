"""Tests for parallel server_blood and setting_readers execution without game files."""
from pathlib import Path
from types import SimpleNamespace
import io
import os
import sys
import tempfile
import time
import types
import unittest
from unittest.mock import patch


def _ensure_native_stubs():
    """Allow importing server_blood and setting_readers when iced_x86/capstone aren't installed."""
    try:
        import native_blood  # noqa: F401
        return
    except ModuleNotFoundError:
        pass
    nb = types.ModuleType("native_blood")
    nb.ROOT = Path(__file__).resolve().parents[1]
    nb.image = SimpleNamespace(
        KEEP=Path("/var/tmp/test-server-readers"),
        Ark=lambda: None,
        Unanswered=type("Unanswered", (Exception,), {}),
    )
    nb.native_flow = lambda: None
    nb.register_nodes = lambda root: None
    nb.parallel_meanings = lambda made, names, unread: None
    nb.package = lambda made, groups, **kwargs: {}

    class FakeReader:
        MATHS = ("sqrt",)

        def __init__(self, p):
            self.p = p
            self.a = p.a
            self.bodies = {}
            self.assumed = set()

    class FakeMade:
        def __init__(self, reader):
            self.reader = reader
            self.functions = []
            self.why = {}

        def add_meaning(self, key, m, assumed):
            self.reader.assumed = set(assumed)
            if m.get("fail"):
                self.why[key] = m["fail"]
                return None
            fn = SimpleNamespace(
                m=SimpleNamespace(name=key, kind=m["kind"], building=False, sig=m["sig"], reads=m["reads"], writes=m["writes"]),
                touched=m["touched"],
                calls=m["calls"],
                params=m["params"],
                text=m["text"],
            )
            self.functions.append(fn)
            return fn

        def add(self, key):
            try:
                m = self.reader.meaning(key)
            except Exception as exc:
                self.why[key] = str(exc)
                return None
            return self.add_meaning(key, m, self.reader.assumed)

    nb.Made = FakeMade
    nb.Reader = FakeReader
    nb.Program = lambda ark: None
    sys.modules["native_blood"] = nb

    nq = types.ModuleType("native_questions")
    nq.families = lambda *args, **kwargs: {}
    sys.modules["native_questions"] = nq


_ensure_native_stubs()
import server_blood
import setting_readers


class ServerBloodParallelTests(unittest.TestCase):
    def _make_fake_env(self, count):
        names = {f"ATest::Func{i:03d}": ("server call" if i % 2 == 0 else "client call") for i in range(count)}

        class FakeProgram:
            def __init__(self, _ark):
                self.funcs = {}
                self.a = SimpleNamespace(layouts=None)

            def variants(self, name):
                idx = int(name[-3:])
                if idx == 5:
                    return []
                if idx % 10 == 0:
                    return [1, 2]
                return [1]

        class FakeReader:
            def __init__(self, p):
                self.p = p
                self.a = p.a
                self.bodies = {}
                self.assumed = set()

            def meaning(self, key):
                num = int(key.split("Func")[1].split("#")[0])
                if num % 7 == 0:
                    raise ValueError(f"stop {key}")
                return {"key": key, "kind": "ATest", "sig": None, "reads": set(), "writes": set(), "touched": {}, "calls": [], "params": ["this"], "text": key}

        return names, FakeProgram, FakeReader

    def test_read_all_parallel_matches_sequential(self):
        names, FakeProgram, FakeReader = self._make_fake_env(55)

        def run(parallel):
            def fake_parallel(made, pending, unread):
                if not parallel:
                    return None
                out = {}
                for k in pending:
                    try:
                        out[k] = (True, (made.reader.meaning(k), ("assumed",)))
                    except Exception as exc:
                        out[k] = (False, str(exc))
                return out

            with patch.object(server_blood, "Program", FakeProgram), \
                 patch.object(server_blood, "Reader", FakeReader), \
                 patch.object(server_blood, "targets", return_value=names), \
                 patch.object(server_blood, "parallel_meanings", side_effect=fake_parallel), \
                 patch.object(server_blood.image, "KEEP", Path(tempfile.gettempdir()) / "test-sb-keep"):
                made, groups, reasons = server_blood.read_all()
            return (
                [(f.m.name, f.text) for f in made.functions],
                {k: [f.m.name for f in v] for k, v in groups.items()},
                reasons,
            )

        with patch("builtins.print"):
            seq = run(False)
            par = run(True)
        self.assertEqual(seq, par)

    def test_write_support_skips_unchanged_files(self):
        with tempfile.TemporaryDirectory() as d:
            out = Path(d)
            server_blood.write_support(out)
            frame = out / "frame.blood"
            old_mtime = frame.stat().st_mtime - 5.0
            os.utime(frame, (old_mtime, old_mtime))
            server_blood.write_support(out)
            self.assertEqual(frame.stat().st_mtime, old_mtime)


class FakeLayouts:
    def known(self, owner):
        return owner == "ATest"

    def of(self, owner):
        return (0, 0, [])


class SettingReadersParallelTests(unittest.TestCase):
    def test_parallel_read_matches_batch_order_and_content(self):
        names = [f"ATest::Read{i:03d}" for i in range(65)]
        settings = {"ATest::Speed"}

        class FakeProgram:
            a = SimpleNamespace(layouts=FakeLayouts())

            def variants(self, name):
                return [] if name.endswith("003") else [1]

        class FakeReader:
            def __init__(self):
                self.bodies = {}
                self.assumed = set()
                self.p = FakeProgram()
                self.a = self.p.a

            def meaning(self, name):
                idx = int(name[-3:])
                if idx % 9 == 0:
                    raise ValueError(f"unsupported {idx}")
                from collections import namedtuple
                Leaf = namedtuple("Leaf", ["paths"])
                leaf = Leaf((".Speed" if idx % 3 == 0 else ".Other",))
                sig = SimpleNamespace(member=True, params=[], result="float")
                self.assumed = set()
                return {
                    "kind": "ATest",
                    "sig": sig,
                    "reads": {("this", leaf)},
                    "writes": set(),
                    "touched": {"this": (leaf,)},
                    "calls": [],
                    "params": ["this"],
                    "text": name,
                }

        p = FakeProgram()
        reader = FakeReader()
        seq = setting_readers._read_batch(p, reader, settings, names, queries=False)
        par = setting_readers._parallel_read(p, reader, settings, names, queries=False)
        self.assertEqual(seq, par)
        self.assertTrue(any(k == "stop" for k, _, _ in par))
        self.assertTrue(any(k == "found" for k, _, _ in par))


if __name__ == "__main__":
    unittest.main()

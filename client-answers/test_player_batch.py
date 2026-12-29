"""Batch and restart invariants without game data."""
from io import BytesIO
from pathlib import Path
import tarfile
from tempfile import TemporaryDirectory
from unittest import TestCase, main
from unittest.mock import patch

import player_batch as index


class Batches(TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.files = index.inventory("mesh\t/Game/Tree (StaticMesh)\t\tARK\n"
                                     "sound\t/Game/Bird (SoundWave)\t\tARK\n"
                                     "sound\t/Game/Cue (SoundCue)\t\tARK\n"
                                     "mesh\t/Game/Gone (StaticMesh)\tremoved\tARK\n")
        self.archive = BytesIO()
        with tarfile.open(fileobj=self.archive, mode="w") as tar:
            for name in ["Gone", "Cue", "TREE", "Bird"]:
                data = name.encode()
                member = tarfile.TarInfo("ARK/shootergame/content/"+name+".uasset")
                member.size = len(data)
                tar.addfile(member, BytesIO(data))

    def batch(self, at, budget=5, limit=10, scan=1 << 30):
        self.archive.seek(at)
        with tarfile.open(fileobj=self.archive, mode="r:") as archive:
            return index.collect(archive, self.files, self.root, budget, limit, scan)

    def test_unrelated_packages_also_checkpoint_and_resume(self):
        first, after = self.batch(0, scan=2048)
        self.assertEqual((first, after), ({}, 2048))
        picked, end = self.batch(after, budget=8)
        self.assertEqual(picked, {"/Game/Tree": "StaticMesh", "/Game/Bird": "SoundWave"})
        self.assertIsNone(end)

    def test_byte_limit_leaves_the_next_header_for_resume(self):
        picked, after = self.batch(0)
        self.assertEqual(picked, {"/Game/Tree": "StaticMesh"})
        self.assertEqual(self.batch(after), ({"/Game/Bird": "SoundWave"}, None))
        self.assertEqual((self.root/"ShooterGame/Content/Tree.uasset").read_bytes(), b"TREE")
        self.assertEqual(len(list(self.root.rglob("*.uasset"))), 2)

    def test_count_limit_and_archive_end_on_a_boundary(self):
        _, pos = self.batch(0, limit=1)
        picked, end = self.batch(pos, limit=1)
        self.assertEqual(picked, {"/Game/Bird": "SoundWave"})
        self.assertEqual(self.batch(end), ({}, None))

    def test_untrusted_archive_names_do_not_choose_paths(self):
        self.assertEqual(index.member_key("../ShooterGame/Content/Tree.uasset"), "")
        self.assertEqual(index.member_key("ShooterGame/Content/../Tree.uasset"), "")
        with self.assertRaisesRegex(ValueError, "batch"):
            self.batch(0, budget=2)

    def test_never_replace_a_preexisting_copy(self):
        path = self.root / "files"
        path.mkdir()
        with patch.object(index, "COPY", path):
            with self.assertRaises(FileExistsError), index.mounted(self.root/"assets"):
                self.fail()
            self.assertTrue(path.is_dir())
            path.rmdir()
            with self.assertRaises(RuntimeError), index.mounted(self.root/"assets"):
                raise RuntimeError()
            self.assertFalse(path.is_symlink())

    def test_cached_replay_resumes_and_withholds_partial_results(self):
        client = self.root/"reader"
        client.write_bytes(b"reader one")
        batches = []
        for name in ("0", "1024"):
            batch = self.root/name
            (batch/"answers").mkdir(parents=True)
            (batch/"answers"/"data.tsv").write_text(name)
            (batch/"ours.tsv").write_text(name)
            (batch/"verdicts.tsv").write_text(name)
            batches.append(batch)

        def stage(work, parts):
            staged = work/"result"
            staged.mkdir()
            for name in ("player_recordings.tsv", "recording-samples.tsv", "mesh-shapes.tsv"):
                (staged/name).write_text("numbers")
            return staged

        def compare(command, **kwargs):
            source, dest = command[-2:]
            for name in ("ours.tsv", "verdicts.tsv"):
                (dest/name).write_text((source/"data.tsv").read_text())

        with (patch.object(index, "COPY", self.root/"absent"),
              patch.object(index, "publish", stage),
              patch.object(index, "recording_stamp", return_value="stamp"),
              patch.object(index.subprocess, "run", side_effect=compare) as run):
            self.assertFalse(index.replay(self.root, batches, client, 1))
            self.assertFalse((self.root/"result").exists())
            self.assertTrue(index.replay(self.root, batches, client, 1))
            self.assertTrue((self.root/"result"/"mesh-shapes.tsv").exists())
            self.assertEqual(run.call_count, 2)
            self.assertTrue(index.replay(self.root, batches, client, 1))
            self.assertEqual(run.call_count, 2)
            client.write_bytes(b"reader two")
            self.assertTrue(index.replay(self.root, batches, client, 2))
            self.assertEqual(run.call_count, 4)
            (batches[0]/"verdicts.tsv").write_text("changed")
            with self.assertRaisesRegex(ValueError, "differs in 0/verdicts"):
                index.replay(self.root, batches, client, 1)

    def test_source_or_reader_disagreements_are_not_silently_merged(self):
        row = "F\t/Game/A\t0\t1\n"
        original = "# F\tx\ty\n% F\t1\t2\n"+row+"%= F\t/Game/A\t/Game/A\n"
        self.assertEqual(index.merged_sheet(original, [original]), original)
        with self.assertRaisesRegex(ValueError, "conflicting"):
            index.merged_sheet(original, [original.replace(row, "F\t/Game/A\t0\t2\n")])
        path = self.root/"numbers"
        path.write_text("# old\n/Game/A\t1\n")
        with self.assertRaisesRegex(ValueError, "stale"):
            index.numbers(path, "new")


if __name__ == "__main__":
    main()

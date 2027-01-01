"""Exercise populated widget animation calls when the supplied client files are available."""
import json
import os
import subprocess
import sys
import struct
import unittest
from pathlib import Path

import ask  # Selects the client executable before importing the emulator.
from widget_animation_loader import package, prepare

CONTENT = Path(os.environ.get("ARK_CONTENT", ""))
FILES = Path(os.environ.get("WIDGET_FILES_ROOT", ""))
PACKAGE = "/Game/Fjordur/Dinos/Desmodus/DesmodusHUD"
FILE = CONTENT / "Fjordur/Dinos/Desmodus/DesmodusHUD.uasset"
READY = bool(os.environ.get("ARK_CONTENT") and os.environ.get("WIDGET_FILES_ROOT") and
             os.environ.get("BPVM") and FILE.is_file() and (FILES / "files").is_dir())


@unittest.skipUnless(READY, "supplied cooked client files and offline reader are required")
class WidgetAnimationLoaderTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.data = package(FILE)
        cls.ark, cls.owner, cls.tree, cls.root, cls.animations, cls.stage = prepare(PACKAGE, FILE, FILES)

    def player_for(self, animation):
        a = self.ark
        field = self.owner + a.layouts.field("UUserWidget", "ActiveSequencePlayers")[0]
        data, count = a.u64(field), a.i32(field + 8)
        found = [a.u64(data + 8 * i) for i in range(count)
                 if a.call("UUMGSequencePlayer::GetAnimation", a.u64(data + 8 * i)) == animation]
        self.assertEqual(len(found), 1)
        return found[0]

    def test_cli_samples_real_packages(self):
        samples = [(PACKAGE, 113), ("/Game/LostIsland/Dinos/Dinopithecus/DinopithecusHUDWidget", 81)]
        for name, index in samples:
            with self.subTest(package=name):
                path = CONTENT / (name.removeprefix("/Game/") + ".uasset")
                if not path.is_file():
                    self.skipTest(f"missing supplied package {name}")
                run = subprocess.run([sys.executable, str(Path(__file__).with_name("widget_playback.py")),
                                      name, str(index)], capture_output=True, text=True, check=True)
                answer = json.loads(run.stdout)
                self.assertEqual(answer["animation_export"], index)
                self.assertEqual([t["status"] for t in answer["ticks"]], [1, 1, 0])
                self.assertEqual(answer["ticks"][-1]["cursor"], answer["upper"])
                self.assertGreater(answer["finished_players"], 0)
                self.assertNotEqual(answer["ticks"][0]["targets"], answer["ticks"][-1]["targets"])
                self.assertEqual(answer["stop"]["before_tick"], answer["stop"]["after_tick"])
                self.assertEqual(answer["stop"]["cursor_before"], answer["stop"]["cursor_after"])
                self.assertEqual(answer["stop"]["status"], 0)

    def test_indexed_graph_and_live_play_stop(self):
        a = self.ark
        self.assertGreaterEqual(len(self.animations), 2)
        for index, animation in self.animations.items():
            with self.subTest(animation=index):
                binding = a.read(animation + a.layouts.field("UWidgetAnimation", "AnimationBindings")[0], 16)
                data, count, _ = struct.unpack("<Qii", binding)
                self.assertGreater(count, 0)
                self.assertEqual(a.call("FWidgetAnimationBinding::FindRuntimeObject", data, self.tree), self.root)
                a.call("UUserWidget::PlayAnimation", self.owner, animation)
                player = self.player_for(animation)
                self.assertEqual(a.get(player, "UUMGSequencePlayer", "PlayerStatus"), 1)
                a.call("UUMGSequencePlayer::Tick", player, 0.25)
                self.assertEqual(a.get(player, "UUMGSequencePlayer", "PlayerStatus"), 1)
                a.call("UUserWidget::StopAnimation", self.owner, animation)
                self.assertEqual(a.get(player, "UUMGSequencePlayer", "PlayerStatus"), 0)
                color_at = self.root + a.layouts.field("UCanvasPanel", "ColorAndOpacity")[0]
                color = a.read(color_at, 16)
                cursor = a.get(player, "UUMGSequencePlayer", "TimeCursorPosition")
                a.call("UUMGSequencePlayer::Tick", player, 0.25)
                self.assertEqual(a.read(color_at, 16), color)
                self.assertEqual(a.get(player, "UUMGSequencePlayer", "TimeCursorPosition"), cursor)


if __name__ == "__main__":
    unittest.main()

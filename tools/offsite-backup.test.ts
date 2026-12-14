import { describe, expect, test } from "bun:test";
import { backupNameFromArkOutput, MAX_SAVE_AGE_MS, staleMaps, worldEntry } from "./offsite-backup.ts";

describe("offsite-backup", () => {
  test("reads the archive name the panel printed for the offsite backup", () => {
    expect(backupNameFromArkOutput("  backed up to saves-20261214-010509-offsite.tar.gz\n")).toBe("saves-20261214-010509-offsite.tar.gz");
    expect(backupNameFromArkOutput("backed up to saves-a.tar.gz\nbacked up to saves-b-offsite.tar.gz\n")).toBe("saves-b-offsite.tar.gz");
    expect(backupNameFromArkOutput("no saved world yet")).toBeUndefined();
  });

  test("finds a map's world in a panel archive, in SavedArks or its per-map folder", () => {
    const entries = [
      "server/ShooterGame/Saved/SavedArks/TheIsland.ark",
      "server/ShooterGame/Saved/SavedArks/76561198090602628.arkprofile",
      "server/ShooterGame/Saved/Ragnarok/Ragnarok.ark",
      "server/ShooterGame/Saved/Ragnarok/Config/LinuxServer/Game.ini",
      "cluster/data.bin",
    ];
    expect(worldEntry(entries, "TheIsland")).toBe("server/ShooterGame/Saved/SavedArks/TheIsland.ark");
    expect(worldEntry(entries, "Ragnarok")).toBe("server/ShooterGame/Saved/Ragnarok/Ragnarok.ark");
    expect(worldEntry(entries, "Gen2")).toBeUndefined();
    // A dated world copy is not a map's live world entry.
    expect(worldEntry(["server/ShooterGame/Saved/SavedArks/TheIsland_13.12.2026_22.00.08.ark"], "TheIsland")).toBeUndefined();
  });

  test("an online map without a fresh save fails the run; offline maps do not", () => {
    const now = 10 * MAX_SAVE_AGE_MS;
    const fresh = { rel: "a", mtimeMs: now - 60_000 };
    const old = { rel: "b", mtimeMs: now - MAX_SAVE_AGE_MS - 1 };
    expect(
      staleMaps(
        [
          { map: "TheIsland", online: true, save: fresh },
          { map: "Ragnarok", online: true, save: old },
          { map: "Gen2", online: true },
          { map: "Genesis", online: false, save: old },
        ],
        now,
      ),
    ).toEqual(["Ragnarok", "Gen2"]);
  });
});

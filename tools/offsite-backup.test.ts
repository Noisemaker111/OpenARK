import { describe, expect, test } from "bun:test";
import { backupName, isSharedSaveFile, MAX_SAVE_AGE_MS, pickSaveFile, SAVED_REL, staleMaps } from "./offsite-backup.ts";

describe("offsite-backup", () => {
  test("name matches the panel's backup name rule (saves-*.tar.gz, plain characters)", () => {
    const n = backupName(new Date(Date.UTC(2026, 11, 14, 1, 5, 9)));
    expect(n).toBe("saves-20261214-010509-offsite.tar.gz");
    expect(/^saves-[A-Za-z0-9._-]+\.tar\.gz$/.test(n)).toBe(true);
  });

  test("picks the newer of the shared SavedArks world and the per-map folder world", () => {
    const shared = `${SAVED_REL}/SavedArks/TheIsland.ark`;
    const own = `${SAVED_REL}/TheIsland/TheIsland.ark`;
    // Dec 13 2026: the live world is in SavedArks; the per-map copy is a week old.
    expect(pickSaveFile("TheIsland", (r) => ({ [shared]: 2000, [own]: 1000 })[r])?.rel).toBe(shared);
    expect(pickSaveFile("TheIsland", (r) => ({ [shared]: 1000, [own]: 2000 })[r])?.rel).toBe(own);
    expect(pickSaveFile("TheIsland", (r) => (r === own ? 5 : undefined))?.rel).toBe(own);
    expect(pickSaveFile("TheIsland", () => undefined)).toBeUndefined();
  });

  test("takes player and tribe files, not dated world copies or .bak files", () => {
    for (const n of ["76561198090602628.arkprofile", "1103873111.arktribe", "1103873111.tribebak"]) expect(isSharedSaveFile(n)).toBe(true);
    for (const n of ["TheIsland_13.12.2026_22.00.08.ark", "TheIsland_AntiCorruptionBackup.bak", "TheIsland.ark"]) expect(isSharedSaveFile(n)).toBe(false);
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

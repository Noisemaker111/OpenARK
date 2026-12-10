// depot-filter.test.ts — Offline unit tests for DepotDownloader manifest parsing & selective -filelist filtering.

import { describe, expect, test } from "bun:test";
import {
  DEFAULT_ISLAND_FILTER,
  buildSelectiveFilelist,
  categorizePath,
  parseDepotManifest,
  shouldDownloadEntry,
} from "./depot-filter";

const SAMPLE_MANIFEST = `
Content Manifest for Depot 2399831
Manifest ID / date     : 1234567890123456789 / 12/8/2026 12:00:00 PM
          Size Chunks File SHA                                 Flags Name
     220000000    210 0123456789abcdef0123456789abcdef01234567     0 ShooterGame\\Binaries\\Win64\\ArkAscended.exe
  180000000000 180000 1123456789abcdef0123456789abcdef01234567     0 ShooterGame\\Content\\Paks\\pakchunk0-Windows.ucas
      24000000     24 2123456789abcdef0123456789abcdef01234567     0 ShooterGame\\Content\\Paks\\pakchunk0-Windows.utoc
   12000000000  12000 3123456789abcdef0123456789abcdef01234567     0 ShooterGame\\Content\\Paks\\pakchunk7-Windows.ucas
    4500000000   4500 4123456789abcdef0123456789abcdef01234567     0 ShooterGame\\Content\\Movies\\Intro_4K.bk2
     120000000    120 5123456789abcdef0123456789abcdef01234567     0 ShooterGame\\Content\\Localization\\Game\\zh-Hans\\Game.locres
      10000000     10 6123456789abcdef0123456789abcdef01234567     0 ShooterGame\\Content\\Localization\\Game\\en\\Game.locres
      80000000     80 7123456789abcdef0123456789abcdef01234567     0 Engine\\Binaries\\Win64\\CrashReportClient.exe
`;

describe("depot-filter", () => {
  test("parses DepotDownloader -manifest-only format and filters out unused pakchunks, movies, non-English, and crash tools", () => {
    const entries = parseDepotManifest(SAMPLE_MANIFEST);
    expect(entries.length).toBe(8);

    const summary = buildSelectiveFilelist(entries, DEFAULT_ISLAND_FILTER);
    expect(summary.keptCount).toBe(4);
    expect(summary.skippedCount).toBe(4);
    expect(summary.filelistLines).toContain("ShooterGame/Binaries/Win64/ArkAscended.exe");
    expect(summary.filelistLines).toContain("ShooterGame/Content/Paks/pakchunk0-Windows.ucas");
    expect(summary.filelistLines).toContain("ShooterGame/Content/Localization/Game/en/Game.locres");
    expect(summary.filelistLines).not.toContain("ShooterGame/Content/Paks/pakchunk7-Windows.ucas");
    expect(summary.filelistLines).not.toContain("ShooterGame/Content/Movies/Intro_4K.bk2");
    expect(summary.filelistLines).not.toContain("ShooterGame/Content/Localization/Game/zh-Hans/Game.locres");
    expect(summary.skippedBytes).toBe(12_000_000_000 + 4_500_000_000 + 120_000_000 + 80_000_000);
  });

  test("categorizes paths and enforces custom FilterConfig toggles accurately", () => {
    expect(categorizePath("ShooterGame/Content/Paks/pakchunk0-Windows.ucas")).toBe("pakchunk0");
    expect(categorizePath("ShooterGame/Content/Paks/global.utoc")).toBe("paks-global");
    expect(categorizePath("ShooterGame/Content/Movies/Logo.mp4")).toBe("movies");
    expect(categorizePath("ShooterGame/Binaries/Win64/ArkAscended.pdb")).toBe("debug-crash");
    expect(categorizePath("ShooterGame/Binaries/Win64/BattlEye/BEService.exe")).toBe("battleye");

    const entry = {
      size: 1024,
      chunks: 1,
      sha1: "0".repeat(40),
      flags: 0,
      path: "ShooterGame/Content/Paks/pakchunk7-Windows.ucas",
    };
    expect(shouldDownloadEntry(entry, DEFAULT_ISLAND_FILTER).keep).toBe(false);
    expect(shouldDownloadEntry(entry, { ...DEFAULT_ISLAND_FILTER, keepPakchunks: [0, 7] }).keep).toBe(true);
  });
});

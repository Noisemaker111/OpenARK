// seed.test.ts — Offline unit tests for ASA client-seed manifest filtering and Steam appmanifest_2399830.acf generation.
import { describe, expect, test } from "bun:test";
import { filterSmallClientFiles, parseDepotManifest } from "./download-small";
import { buildAppManifestAcf } from "./steam-manifest";

const SAMPLE_MANIFEST = `
Content Manifest for Depot 2399831

          Size Chunks File SHA                                 Flags Name
             0      0 0000000000000000000000000000000000000000    40 ShooterGame
     245095528    235 2748c5307935553d126c19de0ea517203828a183     0 ShooterGame\\Binaries\\Win64\\ArkAscended.exe
     733183848    700 2717ba06362efc6d63eaf216dd43cec0b1a45a87     0 ShooterGame\\Content\\Movies\\TheIsland_in.bk2
  203126520400 202950 c62c9a7c4f3b6b399eef256f9e20841bdd6ed5ab     0 ShooterGame\\Content\\Paks\\pakchunk0-Windows.ucas
      94069845     90 e9490d3fadf4d8c3a0860737e4f76264827793f6     0 ShooterGame\\Content\\Paks\\pakchunk0-Windows.utoc
    1619996098   1587 04fbd8426f6ab1470866d15821aae18e3b119ad8     0 ShooterGame\\Content\\Paks\\pakchunk0-Windows.pak
`;

describe("client-seed offline invariants", () => {
  test("filterSmallClientFiles skips dirs, movies, and pakchunk0-Windows.ucas", () => {
    const entries = parseDepotManifest(SAMPLE_MANIFEST);
    expect(entries.length).toBe(6);
    const res = filterSmallClientFiles(entries);
    expect(res.kept.map((e) => e.name)).toEqual([
      "ShooterGame/Binaries/Win64/ArkAscended.exe",
      "ShooterGame/Content/Paks/pakchunk0-Windows.utoc",
      "ShooterGame/Content/Paks/pakchunk0-Windows.pak",
    ]);
    expect(res.skippedMovies).toBe(1);
    expect(res.skippedUcasBytes).toBe(203126520400);
  });

  test("buildAppManifestAcf writes required Steam fields with AutoUpdateBehavior=1", () => {
    const acf = buildAppManifestAcf({ sizeOnDiskBytes: 27_400_000_000, lastUpdatedUnix: 1796800000 });
    expect(acf).toContain('"appid"\t\t"2399830"');
    expect(acf).toContain('"StateFlags"\t\t"4"');
    expect(acf).toContain('"buildid"\t\t"26821536"');
    expect(acf).toContain('"AutoUpdateBehavior"\t\t"1"');
    expect(acf).toContain('"manifest"\t\t"2361110110825778296"');
    expect(acf).toContain('"SizeOnDisk"\t\t"27400000000"');
  });
});

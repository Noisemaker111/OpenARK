// Unit tests for tools/ase-thin-seed.ts covering all 13 ASE maps, Workshop mods,
// dead-weight drops (.SM4/.pdb/Movies/locales), DepotDownloader regex parity, and local inspection.

import { describe, expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import {
  ALL_13_ASE_MAPS,
  ASE_BASE_APP_ID,
  ASE_BASE_WIN_DEPOT_ID,
  buildDepotDownloaderPlan,
  classifyAseFile,
  compileDepotFilelistRegexes,
  generateDepotFilelistRegexes,
  inspectLocalArkInstall,
  parseMapSelection,
  resolveMapSpec,
} from "./ase-thin-seed";

describe("ase-thin-seed all-13-maps registry", () => {
  test("covers all 13 official ASE maps and resolves UE4 package names & aliases", () => {
    expect(ALL_13_ASE_MAPS.length).toBe(13);
    const cases: Array<[string, string]> = [
      ["TheIsland", "theisland"],
      ["TheCenter", "thecenter"],
      ["ScorchedEarth_P", "scorchedearth"],
      ["Ragnarok", "ragnarok"],
      ["Aberration_P", "aberration"],
      ["Extinction", "extinction"],
      ["Valguero_P", "valguero"],
      ["Genesis", "genesis"],
      ["CrystalIsles", "crystalisles"],
      ["Gen2", "gen2"],
      ["LostIsland", "lostisland"],
      ["Fjordur", "fjordur"],
      ["FjordurOfficial", "fjordur"],
      ["Aquatica", "aquatica"],
      ["Abyss", "aquatica"],
    ];
    for (const [alias, want] of cases) {
      expect(resolveMapSpec(alias)?.key).toBe(want);
    }
    expect(parseMapSelection("all").length).toBe(13);
    expect(parseMapSelection("TheIsland,Gen2,Fjordur").map((m) => m.key)).toEqual([
      "theisland",
      "gen2",
      "fjordur",
    ]);
    expect(() => parseMapSelection("NotARealMap")).toThrow();
  });
});

describe("ase-thin-seed file classifier & DepotDownloader regex parity", () => {
  const coreSamples = [
    "ShooterGame/Binaries/Win64/ShooterGame.exe",
    "ShooterGame/Binaries/Win64/EOSSDK-Win64-Shipping.dll",
    "ShooterGame/Binaries/Win64/steamclient64.dll",
    "ShooterGame/Config/DefaultEngine.ini",
    "ShooterGame/Content/Splash/Splash.bmp",
    "ShooterGame/Content/Cookinfo.bin",
    "ShooterGame/AssetRegistry.bin",
    "ShooterGame/ShooterGame.uproject",
    "PackageInfo.bin",
    "Manifest_UFSFiles.txt",
    "Engine/Binaries/ThirdParty/PhysX/PhysX-3.4/Win64/VS2015/PhysX3_x64.dll",
    "Engine/Config/BaseEngine.ini",
    "Engine/Content/EngineMaterials/DefaultMaterial.uasset",
    "Engine/Plugins/TrueSkyPlugin/TrueSkyPlugin.uplugin",
  ];

  const streamSamples: Array<[string, string]> = [
    ["ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/TheIsland.umap", "map:theisland"],
    ["ShooterGame/Content/Mods/TheCenter/TheCenter.umap", "map:thecenter"],
    ["ShooterGame/Content/Maps/ScorchedEarth/ScorchedEarth_P.umap", "map:scorchedearth"],
    ["ShooterGame/Content/ScorchedEarth/Dinos/Wyvern.uasset", "map:scorchedearth"],
    ["ShooterGame/SeekFreeContent/Mods/Ragnarok/Ragnarok.umap", "map:ragnarok"],
    ["ShooterGame/SeekFreeContent/Maps/Aberration/Aberration_P.umap", "map:aberration"],
    ["ShooterGame/SeekFreeContent/Maps/Extinction/Extinction.umap", "map:extinction"],
    ["ShooterGame/Content/Mods/Valguero/Valguero_P.umap", "map:valguero"],
    ["ShooterGame/SeekFreeContent/Maps/Genesis/Genesis.umap", "map:genesis"],
    ["ShooterGame/Content/Mods/CrystalIsles/CrystalIsles.umap", "map:crystalisles"],
    ["ShooterGame/SeekFreeContent/Maps/Genesis2/Gen2.umap", "map:gen2"],
    ["ShooterGame/Content/Mods/LostIsland/LostIsland.umap", "map:lostisland"],
    ["ShooterGame/SeekFreeContent/Mods/FjordurOfficial/Fjordur.umap", "map:fjordur"],
    ["ShooterGame/SeekFreeContent/Maps/Abyss/Aquatica.umap", "map:aquatica"],
    ["ShooterGame/SeekFreeContent/PrimalEarth/CoreBlueprints/PrimalGameData_BP.uasset", "shared:primalearth"],
    ["ShooterGame/Content/Mods/1404697612.mod", "mod:1404697612"],
    ["ShooterGame/Content/Mods/1404697612/PrimalGameData_BP.uasset", "mod:1404697612"],
    ["ShooterGame/Content/Localization/Game/en/ShooterGame.locres", "shared:content"],
  ];

  const dropSamples = [
    "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/A1_Near_WIP.umap.sm4",
    "ShooterGame/SeekFreeContent/Maps/Genesis2/A10_Near_Eden_2.umap.sm4",
    "ShooterGame/Binaries/Win64/ShooterGame.pdb",
    "ShooterGame/Binaries/Win64/ShooterGameServer.pdb",
    "ShooterGame/Binaries/Win64/ShooterGameServer.exe",
    "Engine/Binaries/ThirdParty/PhysX/PhysX-3.4/Win64/VS2015/PhysX3_x64.pdb",
    "ShooterGame/Content/Movies/ARK_Intro.mp4",
    "ShooterGame/Content/Movies/Gen2_Outro.bk2",
    "ShooterGame/Content/Localization/Game/ja/ShooterGame.locres",
    "ShooterGame/Content/Localization/Game/ru/ShooterGame.locres",
  ];

  test("classifies core vs stream-on-demand vs drop-dead-weight accurately", () => {
    for (const p of coreSamples) {
      expect(classifyAseFile(p).tier).toBe("keep-core");
    }
    for (const [p, bucket] of streamSamples) {
      const cls = classifyAseFile(p);
      expect(cls.tier).toBe("stream-on-demand");
      expect(cls.bucket).toBe(bucket);
    }
    for (const p of dropSamples) {
      expect(classifyAseFile(p).tier).toBe("drop-dead-weight");
    }
    // Genesis1 and Genesis2 must never cross-contaminate
    expect(classifyAseFile("ShooterGame/SeekFreeContent/Maps/Genesis/A1.umap").bucket).toBe("map:genesis");
    expect(classifyAseFile("ShooterGame/SeekFreeContent/Maps/Genesis2/A10.umap").bucket).toBe("map:gen2");
  });

  test("DepotDownloader regexes match 100% of keep-core and 0% of stream/drop files", () => {
    const regexes = compileDepotFilelistRegexes(generateDepotFilelistRegexes());
    for (const p of coreSamples) {
      expect(regexes.some((rx) => rx.test(p))).toBe(true);
    }
    for (const [p] of streamSamples) {
      expect(regexes.some((rx) => rx.test(p))).toBe(false);
    }
    for (const p of dropSamples) {
      expect(regexes.some((rx) => rx.test(p))).toBe(false);
    }
  });

  test("thin-base plan pulls ONLY base depot 346111 and optional --map adds DLC depot cleanly", () => {
    const basePlan = buildDepotDownloaderPlan({
      outDir: "./thin-ark",
      filelistPath: "./thin-ark/filelist.txt",
    });
    expect(basePlan.mode).toBe("thin-base-all-13-maps");
    expect(basePlan.steps.length).toBe(1);
    expect(basePlan.steps[0]!.appId).toBe(ASE_BASE_APP_ID);
    expect(basePlan.steps[0]!.depotId).toBe(ASE_BASE_WIN_DEPOT_ID);
    expect(basePlan.all13MapsStreamable).toBe(true);

    const prewarmPlan = buildDepotDownloaderPlan({
      outDir: "./thin-ark",
      filelistPath: "./thin-ark/filelist.txt",
      opts: { prewarmMaps: ["ragnarok", "gen2"] },
    });
    expect(prewarmPlan.mode).toBe("prewarm-maps");
    expect(prewarmPlan.steps.length).toBe(3); // base + ragnarok (375354) + gen2 (473857)
    const rx = compileDepotFilelistRegexes(prewarmPlan.filelistLines);
    expect(rx.some((r) => r.test("ShooterGame/SeekFreeContent/Maps/Genesis2/Gen2.umap"))).toBe(true);
    expect(rx.some((r) => r.test("ShooterGame/SeekFreeContent/Maps/Genesis2/Gen2.umap.sm4"))).toBe(false);
    expect(rx.some((r) => r.test("ShooterGame/SeekFreeContent/Mods/Ragnarok/Ragnarok.umap"))).toBe(true);
    expect(rx.some((r) => r.test("ShooterGame/SeekFreeContent/Maps/Aberration/Aberration_P.umap"))).toBe(false);
  });

  test("inspectLocalArkInstall computes exact tiers & 0 regex mismatches on synthetic 13-map tree", () => {
    const root = mkdtempSync(join(tmpdir(), "ase-thin-seed-test-"));
    try {
      const write = (rel: string, bytes: number) => {
        const full = join(root, rel);
        mkdirSync(dirname(full), { recursive: true });
        writeFileSync(full, Buffer.alloc(bytes, 0x42));
      };
      // Minimal core
      write("ShooterGame/Binaries/Win64/ShooterGame.exe", 50_000);
      write("Engine/Config/BaseEngine.ini", 2_000);
      write("ShooterGame/Config/DefaultEngine.ini", 2_000);
      write("PackageInfo.bin", 4_000);
      // Dead weight
      write("ShooterGame/Binaries/Win64/ShooterGame.pdb", 100_000);
      write("ShooterGame/Binaries/Win64/ShooterGameServer.exe", 40_000);
      write("ShooterGame/Content/Movies/Intro.mp4", 30_000);
      write("ShooterGame/Content/Localization/Game/ru/ShooterGame.locres", 10_000);
      // All 13 maps + dead .sm4 + PrimalEarth + Workshop mod
      for (const spec of ALL_13_ASE_MAPS) {
        const dir = spec.pathPrefixes[0]!;
        write(`${dir}/${spec.mapPackage}.umap`, 20_000);
        write(`${dir}/${spec.mapPackage}.umap.sm4`, 5_000);
      }
      write("ShooterGame/SeekFreeContent/PrimalEarth/CoreBlueprints/PrimalGameData_BP.uasset", 15_000);
      write("ShooterGame/Content/Mods/1404697612.mod", 300);
      write("ShooterGame/Content/Mods/1404697612/Data.uasset", 8_000);

      const rep = inspectLocalArkInstall(root);
      expect(rep.regexFalsePositives).toBe(0);
      expect(rep.regexFalseNegatives).toBe(0);
      expect(rep.keepCoreFiles).toBe(4);
      expect(rep.keepCoreBytes).toBe(58_000);
      expect(rep.keepCoreWithPdbBytes).toBe(158_000);
      expect(rep.perMap.length).toBe(13);
      for (const m of rep.perMap) {
        expect(m.hasMainUmap).toBe(true);
        expect(m.sm5Bytes).toBe(20_000);
        expect(m.sm4Bytes).toBe(5_000);
      }
      expect(rep.dropSm4Files).toBe(13);
      expect(rep.dropSm4Bytes).toBe(65_000);
      expect(rep.dropPdbBytes).toBe(100_000);
      expect(rep.dropMoviesBytes).toBe(30_000);
      expect(rep.dropUnusedLocalesBytes).toBe(10_000);
      expect(rep.dropServerExeBytes).toBe(40_000);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  buildBlueprintUasset,
  buildDotMod,
  buildModInfo,
  buildModMeta,
  guidHexUpper,
  PACKAGE_FILE_TAG,
  parseAssetRef,
  parseUasset,
} from "./uasset";

describe("ARK cooked uasset & .mod packager", () => {
  test("round-trips a cooked 5-export PrimalGameData uasset", () => {
    const buf = buildBlueprintUasset({
      packagePath: "/Game/Mods/DemoMod/PrimalGameData_BP_DemoMod",
      assetName: "PrimalGameData_BP_DemoMod",
      parent: parseAssetRef("/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP.PrimalGameData_BP_C"),
      properties: {
        ModName: { type: "str", value: "Demo Mod" },
        ModDescription: { type: "str", value: "Built without Dev Kit" },
        AdditionalEngramBlueprintClasses: {
          type: "object_array",
          refs: [parseAssetRef("/Game/Mods/DemoMod/EngramEntry_Demo.EngramEntry_Demo_C")],
        },
        Remap_Items: {
          type: "remap_array",
          entries: [
            {
              from: parseAssetRef("/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponTorch.PrimalItem_WeaponTorch_C"),
              to: parseAssetRef("/Game/Mods/DemoMod/PrimalItem_DemoTorch.PrimalItem_DemoTorch_C"),
            },
          ],
        },
      },
    });
    const parsed = parseUasset(buf);
    expect(parsed.tag).toBe(PACKAGE_FILE_TAG);
    expect(parsed.trailingMagic).toBe(PACKAGE_FILE_TAG);
    expect(parsed.ue4Version).toBe(404);
    expect(parsed.licenseeVersion).toBe(10);
    expect(parsed.exports.length).toBe(5);
    expect(parsed.exports[2].objectName).toBe("PrimalGameData_BP_DemoMod_C");
    expect(parsed.exports[3].objectName).toBe("Default__PrimalGameData_BP_DemoMod_C");
    expect(parsed.exports[4].objectName).toBe("PrimalGameData_BP_DemoMod");
    expect(parsed.names).toContain("ModName");
    expect(parsed.names).toContain("Remap_Items");
    // Exact UE4.5-ARK FPackageFileSummary offsets verified against 1404697612/PrimalGameData_BP_AwesomeSpyglass.uasset:
    expect(buf.readInt32LE(0x97)).toBe(parsed.totalHeaderSize - 4); // AssetRegistryDataOffset
    expect(buf.readBigInt64LE(0x9b)).toBe(BigInt(buf.length - 4)); // BulkDataStartOffset
  });

  test("writes valid .mod matching FSteamWorkshop::LoadInstalledMods layout", () => {
    const guid = guidHexUpper("test-mod");
    expect(guid.length).toBe(32);
    const meta = buildModMeta({ primalGameDataPath: "/Game/Mods/DemoMod/PrimalGameData_BP_DemoMod", guidHex: guid });
    const info = buildModInfo("DemoMod", ["DemoMod"]);
    const dotMod = buildDotMod(999000101n, ["DemoMod"], meta);
    expect(dotMod.readBigUInt64LE(0)).toBe(999000101n);
    expect(dotMod.includes(Buffer.from("../../../ShooterGame/Content/Mods/999000101"))).toBe(true);
    expect(dotMod.includes(Buffer.from([0x33, 0xff, 0x22, 0xff, 0x02, 0x00, 0x00, 0x00, 0x01]))).toBe(true);
    expect(dotMod.includes(Buffer.from("/Game/Mods/DemoMod/PrimalGameData_BP_DemoMod"))).toBe(true);
    expect(info.includes(Buffer.from("DemoMod"))).toBe(true);
  });

  test("Spell Book mod manifest cooks a valid ordinary engram + item uasset for auto-engrams", () => {
    const manifest = JSON.parse(readFileSync(resolve(import.meta.dir, "spell-book/mod.json"), "utf8"));
    expect(manifest.folder).toBe("OpenARKSpellBook");
    expect(manifest.engrams).toContain("EngramEntry_SpellBook");
    const engram = manifest.assets.find((a: { name: string }) => a.name === "EngramEntry_SpellBook");
    const item = manifest.assets.find((a: { name: string }) => a.name === "PrimalItem_SpellBook");
    expect(engram).toBeDefined();
    expect(item).toBeDefined();
    expect(engram.properties.RequiredCharacterLevel.value).toBeGreaterThanOrEqual(1);
    expect(item.properties.DescriptiveNameBase.value).toBe("Spell Book");

    // Round-trip the cooked engram uasset to guarantee UE4 404/10 validity.
    const engramBuf = buildBlueprintUasset({
      packagePath: `/Game/Mods/${manifest.folder}/${engram.name}`,
      assetName: engram.name,
      parent: parseAssetRef(engram.parent),
      properties: engram.properties,
    });
    const parsed = parseUasset(engramBuf);
    expect(parsed.ue4Version).toBe(404);
    expect(parsed.licenseeVersion).toBe(10);
    expect(parsed.exports[2].objectName).toBe("EngramEntry_SpellBook_C");
  });
});

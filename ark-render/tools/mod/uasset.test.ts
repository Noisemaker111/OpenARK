import { describe, expect, test } from "bun:test";
import { cpSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative, resolve } from "node:path";
import { buildMod } from "./mod";
import { decodePngRgbaCore } from "../../../tools/kit/parity-png";
import { extractTextureFromUasset } from "../ark-assets";
import {
  buildBlueprintUasset,
  buildDotMod,
  buildModInfo,
  buildModMeta,
  guidHexUpper,
  PACKAGE_FILE_TAG,
  parseAssetRef,
  parseUasset,
  type ParsedUasset,
} from "./uasset";

function readCdoProps(buf: Buffer, parsed: ParsedUasset): Record<string, { type: string; value: number | boolean }> {
  const cdo = parsed.exports[3];
  let pos = cdo.serialOffset;
  const end = cdo.serialOffset + cdo.serialSize;
  const out: Record<string, { type: string; value: number | boolean }> = {};
  while (pos < end) {
    const nameIdx = buf.readInt32LE(pos);
    pos += 8; // FName (index + number)
    const propName = parsed.names[nameIdx];
    if (propName === "None") break;
    const typeIdx = buf.readInt32LE(pos);
    pos += 8; // FName (index + number)
    const propType = parsed.names[typeIdx];
    const size = buf.readInt32LE(pos);
    pos += 8; // size + arrayIdx
    if (propType === "BoolProperty") {
      out[propName] = { type: propType, value: buf.readUInt8(pos) !== 0 };
      pos += 1;
    } else if (propType === "IntProperty") {
      out[propName] = { type: propType, value: buf.readInt32LE(pos) };
      pos += size;
    } else if (propType === "ArrayProperty" || propType === "StructProperty") {
      pos += 8 + size; // inner/struct FName + payload
    } else {
      pos += size;
    }
  }
  return out;
}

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

  test("Dino Books mod manifest cooks three learnable handheld books with recipes", () => {
    const manifest = JSON.parse(readFileSync(resolve(import.meta.dir, "spell-book/mod.json"), "utf8"));
    expect(manifest.folder).toBe("OpenARKSpellBook");
    for (const [engramName, itemName, label, expectedLevel, expectedWeapon] of [
      ["EngramEntry_DinoBook_Metal", "PrimalItem_DinoBook_Metal", "Dino Book (Metal)", 25, "WeapCompass_C"],
      ["EngramEntry_DinoBook_Fab", "PrimalItem_DinoBook_Fab", "Dino Book (Fabricator)", 55, "WeapCompass_C"],
      ["EngramEntry_DinoBook_Tek", "PrimalItem_DinoBook_Tek", "Dino Book (Tek)", 85, "WeapCompass_C"],
    ] as const) {
      expect(manifest.engrams).toContain(engramName);
      const engram = manifest.assets.find((a: { name: string }) => a.name === engramName);
      const item = manifest.assets.find((a: { name: string }) => a.name === itemName);
      expect(engram).toBeDefined();
      expect(item).toBeDefined();
      expect(engram.properties.RequiredCharacterLevel.value).toBe(expectedLevel);
      expect(item.properties.DescriptiveNameBase.value).toBe(label);
      expect(item.properties.WeaponTemplate.ref.objectName).toBe(expectedWeapon);
      expect(item.properties.BaseCraftingResourceRequirements.entries.length).toBeGreaterThanOrEqual(3);

      const engramBuf = buildBlueprintUasset({
        packagePath: `/Game/Mods/${manifest.folder}/${engram.name}`,
        assetName: engram.name,
        parent: parseAssetRef(engram.parent),
        properties: engram.properties,
      });
      const parsedEngram = parseUasset(engramBuf);
      expect(parsedEngram.ue4Version).toBe(404);
      expect(parsedEngram.licenseeVersion).toBe(10);
      expect(parsedEngram.exports[2].objectName).toBe(`${engramName}_C`);
      const engramProps = readCdoProps(engramBuf, parsedEngram);
      expect(engramProps.RequiredCharacterLevel).toEqual({ type: "IntProperty", value: expectedLevel });
      expect(engramProps.bForceIsTekEngram).toBeUndefined();

      const itemBuf = buildBlueprintUasset({
        packagePath: `/Game/Mods/${manifest.folder}/${item.name}`,
        assetName: item.name,
        parent: parseAssetRef(item.parent),
        properties: item.properties,
      });
      const parsedItem = parseUasset(itemBuf);
      expect(parsedItem.ue4Version).toBe(404);
      expect(parsedItem.licenseeVersion).toBe(10);
      expect(parsedItem.exports[2].objectName).toBe(`${itemName}_C`);
      expect(parsedItem.names).toContain("BaseCraftingResourceRequirements");
      expect(parsedItem.names).toContain("WeaponTemplate");
      expect(parsedItem.names).toContain("ItemIcon");
      expect(parsedItem.names).not.toContain("/Game/PrimalEarth/CoreBlueprints/Weapons/WeapMap");
      const iconRef = item.properties.ItemIcon.ref;
      const iconImp = parsedItem.imports.find((imp) => imp.objectName === iconRef.objectName);
      expect(iconImp?.className).toBe("Texture2D");
    }
    const icons = new Set(
      ["PrimalItem_DinoBook_Metal", "PrimalItem_DinoBook_Fab", "PrimalItem_DinoBook_Tek"].map(
        (n) => (manifest.assets.find((a: { name: string }) => a.name === n)!.properties.ItemIcon as { ref: { objectName: string } }).ref.objectName,
      ),
    );
    expect(icons.size).toBe(3);

    // Checked-in dist bundle embedded by ark-render and installer must stay in sync with mod.json.
    const distDir = resolve(import.meta.dir, "spell-book/dist");
    const distMod = readFileSync(resolve(distDir, "999000095.mod"));
    expect(distMod.readBigUInt64LE(0)).toBe(999000095n);
    const distInfo = readFileSync(resolve(distDir, "999000095/mod.info"));
    const distMeta = readFileSync(resolve(distDir, "999000095/modmeta.info"));
    const expectedGuid = guidHexUpper("arkmod:999000095:OpenARKSpellBook");
    expect(distMeta.includes(Buffer.from(expectedGuid))).toBe(true);
    expect(distInfo.equals(buildModInfo("OpenARKSpellBook", ["OpenARKSpellBook"], 0n))).toBe(true);
    const fresh = mkdtempSync(join(tmpdir(), "openark-dino-books-"));
    try {
      cpSync(resolve(import.meta.dir, "spell-book"), fresh, { recursive: true });
      for (const file of readdirSync(buildMod(fresh).distDir, { recursive: true, withFileTypes: true })) {
        if (!file.isFile()) continue;
        const rel = relative(join(fresh, "dist"), join(file.parentPath, file.name));
        expect({ rel, same: readFileSync(join(distDir, rel)).equals(readFileSync(join(fresh, "dist", rel))) }).toEqual({ rel, same: true });
      }
    } finally {
      rmSync(fresh, { recursive: true, force: true });
    }
  });

  test("cooked Dino Books textures decode to their original RGBA artwork", () => {
    const dir = resolve(import.meta.dir, "spell-book");
    const { icons } = JSON.parse(readFileSync(resolve(dir, "mod.json"), "utf8")) as { icons: Record<string, string> };
    for (const [asset, file] of Object.entries(icons)) {
      const png = decodePngRgbaCore(readFileSync(resolve(dir, file)));
      const cooked = extractTextureFromUasset(readFileSync(resolve(dir, "dist/999000095", `${asset}.uasset`)));
      expect([cooked.width, cooked.height]).toEqual([png.width, png.height]);
      expect(Buffer.from(cooked.rgba).equals(Buffer.from(png.rgba))).toBe(true);
    }
  });
});

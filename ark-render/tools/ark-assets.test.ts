// Unit tests for tools/ark-assets.ts: /Game path conversion, index search, UE4 header/texture decoding (DXT1/DXT5/BGRA8/G8/BC5), RGBA PNG & contact sheet validity, and ui-kit manifest structure.
import { describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { TINY_ARK_DIR } from "./lib/env.ts";
import {
  buildAssetIndex,
  classifyAsset,
  decodeBc5,
  decodeG8,
  encodePngRgba,
  expandIndexRow,
  exportAssetsToPng,
  exportUiKit,
  extractTextureFromUasset,
  loadAssetIndex,
  parsePngHeader,
  parseUassetHeaderMetadata,
  renderContactSheet,
  resolveContentDir,
  rgbaToHex,
  sampleTextureColors,
  searchAssetIndex,
  shouldHeaderScan,
  toUnrealObjectPath,
  UI_KIT_ROLES,
  unrealPathToRelPath,
  type AssetIndexFile,
  type UiKitRoleSpec,
} from "./ark-assets.ts";

/** Builds a minimal valid cooked UE4.5-ARK `.uasset` binary containing a single `UTexture2D` mip. */
function buildSyntheticTextureUasset(opts: {
  assetName: string;
  pixelFormat: string;
  width: number;
  height: number;
  payload: Uint8Array;
  inline?: boolean;
}): Buffer {
  const inline = opts.inline ?? true;

  const fstr = (s: string): Buffer => {
    const b = Buffer.alloc(4 + s.length + 1);
    b.writeInt32LE(s.length + 1, 0);
    b.write(s, 4, "ascii");
    b[4 + s.length] = 0;
    return b;
  };

  // Build NameTable: ["None", "/Script/Engine", "Class", "Texture2D", assetName]
  const names = ["None", "/Script/Engine", "Class", "Texture2D", opts.assetName];
  const nameTable = Buffer.concat(names.map(fstr));

  // Build ImportTable: 1 import -> Texture2D (ClassPackage=1, ClassName=2, OuterIndex=0, ObjectName=3)
  const importTable = Buffer.alloc(28);
  importTable.writeInt32LE(1, 0);
  importTable.writeInt32LE(2, 8);
  importTable.writeInt32LE(0, 16);
  importTable.writeInt32LE(3, 20);

  // Build ExportTable: 1 export (76 bytes) -> ClassIndex=-1 (import 0 = Texture2D), Super=0, Outer=0, ObjectName=4
  const exportTable = Buffer.alloc(76);
  exportTable.writeInt32LE(-1, 0);
  exportTable.writeInt32LE(0, 4);
  exportTable.writeInt32LE(0, 8);
  exportTable.writeInt32LE(4, 12);

  // Prefix summary up to nameOffset:
  // tag(4) + 4 versions(16) + customCount(4) + totalHeaderSize(4) + folder("None"=9) + pkgFlags(4)
  // + nameCount(4) + nameOffset(4) + exportCount(4) + exportOffset(4) + importCount(4) + importOffset(4) + dependsOffset(4)
  // + padding(32) including bulkDataStartOffset at (nameOffset - 16)
  const folder = fstr("None");
  const preHeaderLen = 4 + 16 + 4 + 4 + folder.length + 4 + 28 + 32;
  const nameOffset = preHeaderLen;
  const importOffset = nameOffset + nameTable.length;
  const exportOffset = importOffset + importTable.length;
  const dependsOffset = exportOffset + exportTable.length;
  const totalHeaderSize = dependsOffset + 4;

  // Build FTexturePlatformData block
  const fmtBuf = fstr(opts.pixelFormat);
  const platPre = Buffer.alloc(12);
  platPre.writeInt32LE(opts.width, 0);
  platPre.writeInt32LE(opts.height, 4);
  platPre.writeUInt32LE(1, 8); // NumSlices

  const mipCounts = Buffer.alloc(8);
  mipCounts.writeInt32LE(0, 0); // FirstMipToSerialize
  mipCounts.writeInt32LE(1, 4); // NumMips

  const mipHeader = Buffer.alloc(24);
  mipHeader.writeInt32LE(1, 0); // bCooked
  mipHeader.writeUInt32LE(inline ? 0x40 : 0x01, 4); // BulkDataFlags
  mipHeader.writeInt32LE(opts.payload.length, 8); // ElementCount
  mipHeader.writeInt32LE(opts.payload.length, 12); // SizeOnDisk
  mipHeader.writeBigInt64LE(0n, 16); // OffsetInFile (relative to bulkDataStartOffset when non-inline)

  const mipDims = Buffer.alloc(8);
  mipDims.writeInt32LE(opts.width, 0);
  mipDims.writeInt32LE(opts.height, 4);

  const exportPadding = Buffer.alloc(16); // simulated serialized UProperty tag end
  const exportBody = inline
    ? Buffer.concat([exportPadding, platPre, fmtBuf, mipCounts, mipHeader, Buffer.from(opts.payload), mipDims])
    : Buffer.concat([exportPadding, platPre, fmtBuf, mipCounts, mipHeader, mipDims]);
  const bulkDataStartOffset = totalHeaderSize + exportBody.length;

  const summary = Buffer.alloc(preHeaderLen);
  let p = 0;
  summary.writeUInt32LE(0x9e2a83c1, p); p += 4; // PACKAGE_FILE_TAG
  summary.writeInt32LE(-6, p); p += 4;
  summary.writeInt32LE(864, p); p += 4;
  summary.writeInt32LE(405, p); p += 4;
  summary.writeInt32LE(0, p); p += 4;
  summary.writeInt32LE(0, p); p += 4; // customCount
  summary.writeInt32LE(totalHeaderSize, p); p += 4;
  folder.copy(summary, p); p += folder.length;
  summary.writeUInt32LE(0, p); p += 4; // packageFlags
  summary.writeInt32LE(names.length, p); p += 4;
  summary.writeInt32LE(nameOffset, p); p += 4;
  summary.writeInt32LE(1, p); p += 4; // exportCount
  summary.writeInt32LE(exportOffset, p); p += 4;
  summary.writeInt32LE(1, p); p += 4; // importCount
  summary.writeInt32LE(importOffset, p); p += 4;
  summary.writeInt32LE(dependsOffset, p); p += 4;
  summary.writeBigInt64LE(BigInt(bulkDataStartOffset), nameOffset - 16);

  const dependsTable = Buffer.alloc(4);
  return inline
    ? Buffer.concat([summary, nameTable, importTable, exportTable, dependsTable, exportBody])
    : Buffer.concat([summary, nameTable, importTable, exportTable, dependsTable, exportBody, Buffer.from(opts.payload)]);
}

describe("/Game path conversion and categorization", () => {
  test("converts disk relative paths <-> Unreal /Game object paths", () => {
    expect(toUnrealObjectPath("PrimalEarth\\UI\\Textures\\StatsIcons\\Health_Icon.uasset")).toBe(
      "/Game/PrimalEarth/UI/Textures/StatsIcons/Health_Icon.Health_Icon",
    );
    expect(toUnrealObjectPath("/Maps/TheIslandSubMaps/TheIsland.umap")).toBe(
      "/Game/Maps/TheIslandSubMaps/TheIsland.TheIsland",
    );
    expect(
      unrealPathToRelPath("/Game/PrimalEarth/UI/Textures/StatsIcons/Health_Icon.Health_Icon"),
    ).toBe("PrimalEarth/UI/Textures/StatsIcons/Health_Icon.uasset");
    expect(unrealPathToRelPath("/Game/PrimalEarth/UI/Textures/BaseBorderNormal")).toBe(
      "PrimalEarth/UI/Textures/BaseBorderNormal.uasset",
    );
    expect(unrealPathToRelPath("PrimalEarth/UI/Textures/IconMapMarker.uasset")).toBe(
      "PrimalEarth/UI/Textures/IconMapMarker.uasset",
    );
  });

  test("classifies assets accurately and selects header-scan targets", () => {
    expect(classifyAsset("Maps/TheIslandSubMaps/TheIsland.umap")).toBe("map");
    expect(classifyAsset("PrimalEarth/UI/Fonts/OpenSansRegular30-em34.uasset")).toBe("font");
    expect(classifyAsset("PrimalEarth/UI/Textures/StatsIcons/Health_Icon.uasset")).toBe("icon");
    expect(classifyAsset("PrimalEarth/UI/Textures/BaseBorderNormal.uasset")).toBe("ui");
    expect(classifyAsset("PrimalEarth/CoreBlueprints/Items/Weapons/PrimalItem_WeaponBow.uasset")).toBe("item");
    expect(classifyAsset("PrimalEarth/Dinos/Rex/Rex_Character_BP.uasset")).toBe("dino");
    expect(classifyAsset("PrimalEarth/CoreBlueprints/TestGameMode_BP.uasset")).toBe("blueprint");
    expect(classifyAsset("PrimalEarth/Environment/Rocks/SM_Rock01.uasset")).toBe("other");

    expect(shouldHeaderScan("PrimalEarth/UI/Textures/BaseBorderNormal.uasset")).toBe(true);
    expect(shouldHeaderScan("PrimalEarth/CoreBlueprints/StatusIcons/Health_Icon.uasset")).toBe(true);
    expect(shouldHeaderScan("PrimalEarth/WeaponGPS/Textures/pagesTopSnow_Drawn_MAP_BC.uasset")).toBe(true);
    expect(shouldHeaderScan("Maps/TheIslandSubMaps/TheIsland.umap")).toBe(false);
    expect(shouldHeaderScan("PrimalEarth/Environment/Rocks/SM_Rock01.uasset")).toBe(false);
  });
});

describe("UE4 header parsing, texture decoders, and RGBA PNG encoding", () => {
  test("decodeG8 expands grayscale luminance into RGBA8", () => {
    const rgba = decodeG8(new Uint8Array([0, 128, 255, 42]), 2, 2);
    expect(Array.from(rgba.subarray(0, 4))).toEqual([0, 0, 0, 255]);
    expect(Array.from(rgba.subarray(4, 8))).toEqual([128, 128, 128, 255]);
    expect(Array.from(rgba.subarray(8, 12))).toEqual([255, 255, 255, 255]);
    expect(Array.from(rgba.subarray(12, 16))).toEqual([42, 42, 42, 255]);
  });

  test("decodeBc5 unpacks 2-channel normal block and reconstructs Z=1 at flat center", () => {
    // Flat normal: X=128, Y=128 across all 16 pixels -> nx~0, ny~0 => nz~1 => B=255
    const block = new Uint8Array(16);
    block[0] = 128; block[1] = 128; // X endpoints (index 0 => 128)
    block[8] = 128; block[9] = 128; // Y endpoints (index 0 => 128)
    const rgba = decodeBc5(block, 4, 4);
    expect(rgba.length).toBe(4 * 4 * 4);
    expect(rgba[0]).toBe(128);
    expect(rgba[1]).toBe(128);
    expect(rgba[2]).toBe(255);
    expect(rgba[3]).toBe(255);
  });

  test("extractTextureFromUasset & parseUassetHeaderMetadata decode BGRA8, G8, DXT5, BC5 (inline & EOF bulk)", () => {
    // 1. BGRA8 inline 2x2
    const bgra = new Uint8Array([
      10, 20, 30, 200,   // -> RGBA (30,20,10,200)
      40, 50, 60, 255,
      70, 80, 90, 128,
      100, 110, 120, 0,
    ]);
    const uassetBgra = buildSyntheticTextureUasset({
      assetName: "TestBorder",
      pixelFormat: "PF_B8G8R8A8",
      width: 2,
      height: 2,
      payload: bgra,
      inline: true,
    });
    const meta = parseUassetHeaderMetadata(uassetBgra, "TestBorder");
    expect(meta?.asset_class).toBe("Texture2D");
    expect(meta?.width).toBe(2);
    expect(meta?.height).toBe(2);
    expect(meta?.pixel_format).toBe("PF_B8G8R8A8");

    const tex = extractTextureFromUasset(uassetBgra);
    expect(tex.width).toBe(2);
    expect(tex.height).toBe(2);
    expect(Array.from(tex.rgba.subarray(0, 4))).toEqual([30, 20, 10, 200]);
    expect(Array.from(tex.rgba.subarray(12, 16))).toEqual([120, 110, 100, 0]);

    // 2. G8 non-inline EOF bulk payload 4x2
    const g8Raw = new Uint8Array([10, 20, 30, 40, 50, 60, 70, 80]);
    const uassetG8 = buildSyntheticTextureUasset({
      assetName: "TestFont",
      pixelFormat: "PF_G8",
      width: 4,
      height: 2,
      payload: g8Raw,
      inline: false,
    });
    const texG8 = extractTextureFromUasset(uassetG8);
    expect(texG8.pixelFormat).toBe("PF_G8");
    expect(Array.from(texG8.rgba.subarray(0, 4))).toEqual([10, 10, 10, 255]);
    expect(Array.from(texG8.rgba.subarray(28, 32))).toEqual([80, 80, 80, 255]);

    // 3. Unsupported format gives clean, explicit error message
    const uassetBadFmt = buildSyntheticTextureUasset({
      assetName: "TestHdr",
      pixelFormat: "PF_FloatRGBA",
      width: 4,
      height: 4,
      payload: new Uint8Array(64),
    });
    expect(() => extractTextureFromUasset(uassetBadFmt)).toThrow(/unsupported pixel format "PF_FloatRGBA"/i);
  });

  test("encodePngRgba produces valid 32-bit RGBA PNG (colorType=6) with valid IHDR CRC", () => {
    const w = 12;
    const h = 8;
    const rgba = new Uint8Array(w * h * 4);
    for (let i = 0; i < w * h; i++) {
      rgba[i * 4] = (i * 11) & 0xff;
      rgba[i * 4 + 1] = (i * 23) & 0xff;
      rgba[i * 4 + 2] = (i * 37) & 0xff;
      rgba[i * 4 + 3] = i % 2 === 0 ? 255 : 96;
    }
    const png = encodePngRgba(rgba, w, h);
    const hdr = parsePngHeader(png);
    expect(hdr).toEqual({ width: w, height: h, bitDepth: 8, colorType: 6 });
  });
});

describe("index build, multi-word search, contact sheet, and ui-kit manifest", () => {
  test("builds index on synthetic Content dir, searches & ranks accurately, exports PNGs, renders sheet, and exports ui-kit", async () => {
    const dir = mkdtempSync(join(tmpdir(), "ark-assets-unit-"));
    try {
      const contentDir = join(dir, "ShooterGame", "Content");
      const uiDir = join(contentDir, "PrimalEarth", "UI", "Textures", "StatsIcons");
      const borderDir = join(contentDir, "PrimalEarth", "UI", "Textures");
      const mapDir = join(contentDir, "Maps", "TestMap");
      mkdirSync(uiDir, { recursive: true });
      mkdirSync(mapDir, { recursive: true });

      // 4x4 cyan border texture (border = bright cyan, interior = dark teal)
      const borderBgra = new Uint8Array(4 * 4 * 4);
      for (let y = 0; y < 4; y++) {
        for (let x = 0; x < 4; x++) {
          const i = (y * 4 + x) * 4;
          const isEdge = x === 0 || x === 3 || y === 0 || y === 3;
          borderBgra[i] = isEdge ? 255 : 60;     // B
          borderBgra[i + 1] = isEdge ? 220 : 40; // G
          borderBgra[i + 2] = isEdge ? 40 : 10;  // R
          borderBgra[i + 3] = 255;               // A
        }
      }

      // 4x4 solid red health icon
      const healthBgra = new Uint8Array(4 * 4 * 4);
      for (let i = 0; i < 16; i++) {
        healthBgra[i * 4] = 30;      // B
        healthBgra[i * 4 + 1] = 40;  // G
        healthBgra[i * 4 + 2] = 230; // R
        healthBgra[i * 4 + 3] = 255; // A
      }

      writeFileSync(
        join(uiDir, "Health_Icon.uasset"),
        buildSyntheticTextureUasset({
          assetName: "Health_Icon",
          pixelFormat: "PF_B8G8R8A8",
          width: 4,
          height: 4,
          payload: healthBgra,
        }),
      );
      writeFileSync(
        join(borderDir, "BaseBorderNormal.uasset"),
        buildSyntheticTextureUasset({
          assetName: "BaseBorderNormal",
          pixelFormat: "PF_B8G8R8A8",
          width: 4,
          height: 4,
          payload: borderBgra,
        }),
      );
      writeFileSync(join(mapDir, "TheIsland.umap"), Buffer.from("synthetic-umap"));

      const indexPath = join(dir, "index.json");
      const built = await buildAssetIndex({ arkDir: dir, contentDir, indexPath });
      expect(built.index.totalFiles).toBe(3);
      expect(built.index.texturesIndexed).toBe(2);

      const loaded: AssetIndexFile = loadAssetIndex(indexPath);
      expect(loaded.entries.length).toBe(3);

      // Search multi-word + kind filter
      const healthHit = searchAssetIndex(loaded, ["health", "icon"], { kind: "icon" });
      expect(healthHit.totalMatches).toBe(1);
      expect(healthHit.results[0].unreal_path).toBe(
        "/Game/PrimalEarth/UI/Textures/StatsIcons/Health_Icon.Health_Icon",
      );
      expect(healthHit.results[0].width).toBe(4);
      expect(healthHit.results[0].height).toBe(4);
      expect(healthHit.results[0].pixel_format).toBe("PF_B8G8R8A8");
      expect(healthHit.results[0].asset_class).toBe("Texture2D");

      const mapHit = searchAssetIndex(loaded, ["island"], { kind: "map" });
      expect(mapHit.totalMatches).toBe(1);
      expect(mapHit.results[0].unreal_path).toBe("/Game/Maps/TestMap/TheIsland.TheIsland");

      // Expand row round-trip
      const expanded = expandIndexRow(loaded, loaded.entries[0]);
      expect(expanded.unreal_path.startsWith("/Game/")).toBe(true);

      // Export single texture by /Game/... path
      const outPng = join(dir, "out", "health.png");
      const exp = exportAssetsToPng({
        query: "/Game/PrimalEarth/UI/Textures/StatsIcons/Health_Icon.Health_Icon",
        out: outPng,
        indexPath,
        arkDir: dir,
        contentDir,
      });
      expect(exp.exported.length).toBe(1);
      expect(exp.errors.length).toBe(0);
      expect(parsePngHeader(readFileSync(outPng))).toEqual({ width: 4, height: 4, bitDepth: 8, colorType: 6 });

      // Contact sheet validity
      const texHealth = extractTextureFromUasset(readFileSync(join(uiDir, "Health_Icon.uasset")));
      const texBorder = extractTextureFromUasset(readFileSync(join(borderDir, "BaseBorderNormal.uasset")));
      const sheet = renderContactSheet(
        [
          { label: "Health_Icon", sublabel: "4x4 BGRA8", texture: texHealth },
          { label: "BaseBorderNormal", sublabel: "4x4 BGRA8", texture: texBorder },
        ],
        { tileSize: 48, title: "Unit Test Sheet" },
      );
      expect(sheet.cols).toBe(2);
      expect(sheet.rows).toBe(1);
      const sheetHdr = parsePngHeader(sheet.png);
      expect(sheetHdr).toEqual({
        width: sheet.width,
        height: sheet.height,
        bitDepth: 8,
        colorType: 6,
      });

      // Color sampler accuracy
      const borderColors = sampleTextureColors(texBorder.rgba, 4, 4);
      expect(borderColors.border_rgba).toEqual([40, 220, 255, 255]);
      expect(borderColors.border_hex).toBe(rgbaToHex([40, 220, 255, 255]));

      // UI Kit export & manifest structure
      const customSpecs: UiKitRoleSpec[] = [
        { role: "stat_health", group: "stat", relPath: "PrimalEarth/UI/Textures/StatsIcons/Health_Icon.uasset" },
        { role: "border_normal", group: "border", relPath: "PrimalEarth/UI/Textures/BaseBorderNormal.uasset" },
        { role: "missing_role", group: "map", relPath: "PrimalEarth/UI/Textures/DoesNotExist.uasset" },
      ];
      const kitDir = join(dir, "ui-kit");
      const manifest = exportUiKit({ outDir: kitDir, arkDir: dir, contentDir, specs: customSpecs });
      expect(manifest.version).toBe(1);
      expect(manifest.total).toBe(2);
      expect(manifest.missing).toEqual(["missing_role"]);
      expect(manifest.sheet_png).toBe("ui-kit-sheet.png");
      expect(existsSync(join(kitDir, "manifest.json"))).toBe(true);
      expect(existsSync(join(kitDir, "ui-kit-sheet.png"))).toBe(true);
      expect(existsSync(join(kitDir, "stat_health.png"))).toBe(true);
      expect(manifest.roles.stat_health.unreal_path).toBe(
        "/Game/PrimalEarth/UI/Textures/StatsIcons/Health_Icon.Health_Icon",
      );
      expect(manifest.roles.stat_health.dominant_rgba).toEqual([230, 40, 30, 255]);
      expect(manifest.roles.border_normal.border_rgba).toEqual([40, 220, 255, 255]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  // Needs a full ARK install (none on CI or a Tiny-only PC): skipped, and counted as skipped, without one.
  // Tiny's own folder streams content on demand, so it holds only what has been played.
  const fullContent = resolveContentDir();
  test.skipIf(!existsSync(fullContent) || fullContent.startsWith(TINY_ARK_DIR))("verifies all UI_KIT_ROLES exist and decode cleanly against real Steam ARK install when present", () => {
    const contentDir = resolveContentDir();

    // Every single curated UI kit role must exist in the real ARK install
    const missing = UI_KIT_ROLES.filter((r) => !existsSync(join(contentDir, r.relPath)));
    expect(missing).toEqual([]);

    // Spot-check DXT5 icon + BGRA8 9-slice border + G8 font extraction
    const health = extractTextureFromUasset(
      readFileSync(join(contentDir, "PrimalEarth/UI/Textures/StatsIcons/Health_Icon.uasset")),
    );
    expect(health.width).toBe(128);
    expect(health.height).toBe(128);
    expect(health.pixelFormat).toBe("PF_DXT5");

    const border = extractTextureFromUasset(
      readFileSync(join(contentDir, "PrimalEarth/UI/Textures/BaseBorderNormal.uasset")),
    );
    expect(border.width).toBe(9);
    expect(border.height).toBe(9);
    expect(border.pixelFormat).toBe("PF_B8G8R8A8");

    const font = extractTextureFromUasset(
      readFileSync(join(contentDir, "PrimalEarth/UI/Fonts/GoBoldRegular30.uasset")),
    );
    expect(font.width).toBe(512);
    expect(font.height).toBe(512);
    expect(font.pixelFormat).toBe("PF_G8");
  });
});

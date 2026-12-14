// Unit tests for tools/gen-map-art.ts: filename contract vs tiles.rs, DXT1/DXT5/BGRA8 decoding, PNG encoding, GPS rectification, and all-6-map generation.
import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  CLUSTER_MAPS,
  MAP_ART_SPECS,
  PARCHMENT_GPS_RECT,
  decodeBgra8,
  decodeDxt1,
  decodeDxt5,
  encodePngRgb,
  expectedMapArtFiles,
  extractTexture2DFromUasset,
  generateMapArt,
  mapArtFilename,
  parsePngHeader,
  rectifyGpsRect,
  renderStylizedMap,
  renderTerrainMap,
  sanitizeMapSlug,
} from "./gen-map-art.ts";
import { resolveArkDir } from "./lib/env.ts";

const REPO = resolve(import.meta.dir, "..");

describe("gen-map-art filename & URL contract", () => {
  test("matches crates/ark-render/src/map/tiles.rs and crates/panel/src/routes/mod.rs", () => {
    const tilesSrc = readFileSync(join(REPO, "crates/ark-render/src/map/tiles.rs"), "utf8");
    expect(tilesSrc).toContain('MapImageryMode::Stylized => "stylized"');
    expect(tilesSrc).toContain('MapImageryMode::Terrain => "terrain"');
    expect(tilesSrc).toContain('format!("/maps-art/{slug}_{suffix}.png")');

    const configSrc = readFileSync(join(REPO, "crates/panel/src/config.rs"), "utf8");
    for (const slug of CLUSTER_MAPS) {
      expect(configSrc).toContain(`"${slug}"`);
    }

    const files = expectedMapArtFiles();
    expect(files).toEqual([
      "TheIsland_stylized.png",
      "TheIsland_terrain.png",
      "Ragnarok_stylized.png",
      "Ragnarok_terrain.png",
      "Aberration_P_stylized.png",
      "Aberration_P_terrain.png",
      "Extinction_stylized.png",
      "Extinction_terrain.png",
      "Genesis_stylized.png",
      "Genesis_terrain.png",
      "Gen2_stylized.png",
      "Gen2_terrain.png",
    ]);

    // Every generated filename satisfies panel routes/mod.rs::sanitize_asset_filename
    for (const f of files) {
      expect(f.length).toBeGreaterThan(0);
      expect(f.length).toBeLessThanOrEqual(96);
      expect(f.includes("..")).toBe(false);
      expect(f.startsWith(".")).toBe(false);
      expect(/^[A-Za-z0-9_.-]+\.png$/.test(f)).toBe(true);
    }

    expect(sanitizeMapSlug("../Ragnarok?listen")).toBe("Ragnaroklisten");
    expect(sanitizeMapSlug("///")).toBe("TheIsland");
    expect(mapArtFilename("Aberration_P", "terrain")).toBe("Aberration_P_terrain.png");
  });
});

describe("pure TS texture decoders", () => {
  test("decodeDxt1 unpacks RGB565 endpoints and 4-color interpolation", () => {
    // 4x4 block: c0 = pure red (0xF800), c1 = pure blue (0x001F), c0 > c1 => 4-color mode
    // Indices: px 0 -> 0 (red), px 1 -> 1 (blue), px 2 -> 2 (2/3 red + 1/3 blue), px 3 -> 3 (1/3 red + 2/3 blue)
    const block = new Uint8Array(8);
    block[0] = 0x00; block[1] = 0xf8; // c0 = 0xF800
    block[2] = 0x1f; block[3] = 0x00; // c1 = 0x001F
    block[4] = (0) | (1 << 2) | (2 << 4) | (3 << 6); // first row: 0, 1, 2, 3
    const rgba = decodeDxt1(block, 4, 4);
    expect(rgba.length).toBe(4 * 4 * 4);
    expect(Array.from(rgba.subarray(0, 4))).toEqual([255, 0, 0, 255]);
    expect(Array.from(rgba.subarray(4, 8))).toEqual([0, 0, 255, 255]);
    expect(Array.from(rgba.subarray(8, 12))).toEqual([170, 0, 85, 255]);
    expect(Array.from(rgba.subarray(12, 16))).toEqual([85, 0, 170, 255]);
  });

  test("decodeDxt5 unpacks alpha ramp and color block", () => {
    const block = new Uint8Array(16);
    block[0] = 240; // a0
    block[1] = 30;  // a1 (a0 > a1 => 8-value ramp)
    // First 2 pixels use alpha indices 0 and 1 (bits 0..2 = 0, bits 3..5 = 1 => 0b001000 = 8)
    block[2] = 0x08;
    // Color: c0 = pure green (0x07E0), c1 = black (0x0000), all color indices 0
    block[8] = 0xe0; block[9] = 0x07;
    const rgba = decodeDxt5(block, 4, 4);
    expect(Array.from(rgba.subarray(0, 4))).toEqual([0, 255, 0, 240]);
    expect(Array.from(rgba.subarray(4, 8))).toEqual([0, 255, 0, 30]);
  });

  test("decodeBgra8 swaps B and R channels", () => {
    const src = new Uint8Array([10, 20, 30, 255]);
    expect(Array.from(decodeBgra8(src, 1, 1))).toEqual([30, 20, 10, 255]);
  });
});

describe("PNG encoding, header validation, and GPS rectification", () => {
  test("encodePngRgb -> parsePngHeader round-trip validates dimensions and CRC", () => {
    const w = 16;
    const h = 12;
    const rgba = new Uint8Array(w * h * 4);
    for (let i = 0; i < w * h; i++) {
      rgba[i * 4] = (i * 7) & 0xff;
      rgba[i * 4 + 1] = (i * 13) & 0xff;
      rgba[i * 4 + 2] = (i * 29) & 0xff;
      rgba[i * 4 + 3] = 255;
    }
    const png = encodePngRgb(rgba, w, h);
    const hdr = parsePngHeader(png);
    expect(hdr).toEqual({ width: w, height: h, bitDepth: 8, colorType: 2 });

    // Flipping a bit in IHDR invalidates CRC
    const corrupt = Buffer.from(png);
    corrupt[19] ^= 0x01;
    expect(() => parsePngHeader(corrupt)).toThrow(/CRC mismatch/);
  });

  test("rectifyGpsRect aligns GPS center (50, 50) to exact destination center", () => {
    const srcSize = 100;
    const src = new Uint8Array(srcSize * srcSize * 4);
    // Paint a bright white 3x3 target at the exact GPS (50, 50) coordinate inside PARCHMENT_GPS_RECT
    const cx = Math.round(((PARCHMENT_GPS_RECT.u0 + PARCHMENT_GPS_RECT.u1) * 0.5) * srcSize);
    const cy = Math.round(((PARCHMENT_GPS_RECT.v0 + PARCHMENT_GPS_RECT.v1) * 0.5) * srcSize);
    for (let dy = -1; dy <= 1; dy++) {
      for (let dx = -1; dx <= 1; dx++) {
        const p = ((cy + dy) * srcSize + (cx + dx)) * 4;
        src[p] = 255; src[p + 1] = 255; src[p + 2] = 255; src[p + 3] = 255;
      }
    }
    const dstSize = 64;
    const dst = rectifyGpsRect(src, srcSize, srcSize, dstSize, dstSize, PARCHMENT_GPS_RECT);
    const centerIdx = ((dstSize >> 1) * dstSize + (dstSize >> 1)) * 4;
    expect(dst[centerIdx]).toBeGreaterThan(150);
    // Corners must remain dark
    expect(dst[0]).toBe(0);
  });

  test("renderStylizedMap and renderTerrainMap produce distinct visual outputs", () => {
    const w = 32;
    const h = 32;
    const src = new Uint8Array(w * h * 4);
    for (let y = 0; y < h; y++) {
      for (let x = 0; x < w; x++) {
        const p = (y * w + x) * 4;
        const isLand = x > 6 && x < 26 && y > 6 && y < 26;
        src[p] = isLand ? 215 : 105;
        src[p + 1] = isLand ? 198 : 138;
        src[p + 2] = isLand ? 148 : 136;
        src[p + 3] = 255;
      }
    }
    const sty = renderStylizedMap(src, null, w, h);
    const ter = renderTerrainMap(src, null, w, h, MAP_ART_SPECS.TheIsland);
    // Ocean corner (x=1, y=1) in vibrant Terrain mode must be rich bathymetric blue (B >> R)
    const oceanP = (1 * w + 1) * 4;
    expect(ter[oceanP + 2]).toBeGreaterThan(140);
    expect(ter[oceanP + 2] - ter[oceanP]).toBeGreaterThan(90);
    // Land center (x=16, y=16) in Terrain mode must differ strongly from warm beige Stylized parchment
    let meanDiff = 0;
    for (let i = 0; i < w * h; i++) {
      const p = i * 4;
      meanDiff += Math.abs(sty[p] - ter[p]) + Math.abs(sty[p + 1] - ter[p + 1]) + Math.abs(sty[p + 2] - ter[p + 2]);
    }
    meanDiff /= w * h;
    expect(meanDiff).toBeGreaterThan(80);
  });
});

describe("end-to-end 6-map generation", () => {
  test("generates all 12 valid PNGs for all 6 cluster maps in fallback mode", () => {
    const dir = mkdtempSync(join(tmpdir(), "ark-map-art-test-"));
    try {
      const entries = generateMapArt({ outDir: dir, size: 64, maps: CLUSTER_MAPS, fallbackOnly: true });
      expect(entries.length).toBe(12);
      const filenames = entries.map((e) => e.filename);
      expect(filenames).toEqual(expectedMapArtFiles());

      for (const e of entries) {
        expect(existsSync(e.path)).toBe(true);
        const buf = readFileSync(e.path);
        const hdr = parsePngHeader(buf);
        expect(hdr.width).toBe(64);
        expect(hdr.height).toBe(64);
        expect(hdr.bitDepth).toBe(8);
        expect(hdr.colorType).toBe(2);
        expect(buf.length).toBeGreaterThan(500);
      }

      // Stylized and Terrain PNGs must differ for every single map
      for (const slug of CLUSTER_MAPS) {
        const sBuf = readFileSync(join(dir, mapArtFilename(slug, "stylized")));
        const tBuf = readFileSync(join(dir, mapArtFilename(slug, "terrain")));
        expect(sBuf.equals(tBuf)).toBe(false);
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  const theIsland = join(resolveArkDir(), "ShooterGame/Content", MAP_ART_SPECS.TheIsland.uassetRel);
  // Needs a real ARK install: skipped, and counted as skipped, without one.
  test.skipIf(!existsSync(theIsland))("extracts real ARK TheIsland UTexture2D .uasset when Steam install is present", () => {
    const p = theIsland;
    const tex = extractTexture2DFromUasset(readFileSync(p));
    expect(tex.width).toBe(2048);
    expect(tex.height).toBe(2048);
    expect(tex.pixelFormat).toBe("PF_DXT1");
    expect(tex.rgba.length).toBe(2048 * 2048 * 4);
  });
});

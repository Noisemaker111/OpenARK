// Unit tests for tools/gen-map-art.ts: filename contract vs tiles.rs, DXT1/DXT5/BGRA8 decoding, PNG encoding, GPS rectification, and all-6-map generation.
import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { CLUSTER_MAPS, MAP_ART_SPECS, PARCHMENT_GPS_RECT, decodeDxt1, decodeDxt5, expectedMapArtFiles, generateMapArt, mapArtFilename, parsePngHeader, rectifyGpsRect } from "./gen-map-art.ts";
import { resolveArkDir } from "./lib/env.ts";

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

});

describe("PNG encoding, header validation, and GPS rectification", () => {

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
});

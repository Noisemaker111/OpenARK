import { expect, test } from "bun:test";
import { decodeGrid, encodeGrid, frameOf, type Grid, quadTexel, shade, treeKind } from "./gen-map-art-terrain.ts";

test("the two subsections of a landscape component share no texel", () => {
  expect([quadTexel(0, 127, 2), quadTexel(126, 127, 2), quadTexel(127, 127, 2), quadTexel(254, 127, 2)]).toEqual([0, 126, 128, 255]);
});

test("grass and bushes are not trees", () => {
  expect(["Kapok_SM", "SM_Redwood_01", "Palm01_SM", "Fir_Snow", "UltimateRock_04"].map(treeKind)).toEqual(["broadleaf", "redwood", "palm", "pine", "rock"]);
  expect(["Grass01_sm", "PineSnowBush", "SM_Sword_Fern01", "TrunkLanded_01_SM"].map(treeKind).slice(0, 3)).toEqual([null, null, null]);
});

test("water is blue, land keeps its ground colour, and the grid survives its file", () => {
  const n = 16;
  const g: Grid = {
    map: "Aberration_P",
    size: n,
    cell: 100,
    seaZ: 0,
    height: Float32Array.from({ length: n * n }, (_, i) => (i % n < n / 2 ? -5000 : 5000)),
    albedo: new Uint8Array(n * n * 3).map((_, i) => [70, 110, 40][i % 3]!),
    water: new Float32Array(n * n).fill(NaN),
    biome: new Uint8Array(n * n),
    biomes: [""],
    trees: new Float32Array(0),
  };
  const out = shade(decodeGrid(encodeGrid(g)));
  const px = (x: number) => [...out.subarray((8 * n + x) * 4, (8 * n + x) * 4 + 3)];
  const [sea, land] = [px(2), px(13)];
  expect(sea[2]!).toBeGreaterThan(sea[0]!);
  expect(land[1]!).toBeGreaterThan(land[2]!);
});

test("GPS 0..100 spans the scale the map's world settings give", () => {
  expect(frameOf({ bOverrideLongitudeAndLatitude: true, LongitudeOrigin: -655123, LatitudeOrigin: -655123, LongitudeScale: 1310, LatitudeScale: 1310 })).toEqual({ x: -655123, y: -655123, width: 1_310_000, height: 1_310_000 });
  expect(frameOf({}).width).toBe(800_000);
});

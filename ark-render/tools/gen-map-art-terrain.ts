#!/usr/bin/env bun
// Bakes a map's `<Map>_relief.png` and `_relief_detail.png` from the game's own cooked level files: landscape heights and
// ground layers, the sea and water volumes, biome volumes and every placed tree and rock.
/**
 *   bun tools/gen-map-art-terrain.ts extract --content <.../ShooterGame/Content> --map Ragnarok --grid Ragnarok.grid.gz [--size 4096]
 *   bun tools/gen-map-art-terrain.ts shade --grid TheIsland.grid.gz --out <dir>
 *
 * `extract` needs the client's files (the dedicated server's carry no ground-layer pixels);
 * `shade` needs only the grid, so the picture can be retuned without the game. Reads only.
 * The picture covers GPS 0..100, north up, like every map tile (`map/tiles.rs`).
 */
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { gunzipSync, gzipSync } from "node:zlib";
import {
  parsePackage,
  parseExportProperties,
  resolveIndex,
  type ParsedPackage,
  type PropMap,
  type UassetExport,
  type UPropVal,
} from "../../tools/sim/uasset-props.ts";
import { encodePngRgb } from "./gen-map-art.ts";
import { cooked, layerColours, paintAt, readMip, type TextureMip } from "./landscape-layer-colours.ts";

/** The square GPS 0..100 covers, from the map's `PrimalWorldSettings`. */
export interface Frame {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** A GPS degree is `Scale * 10` units from `Origin`, so the picture spans `Scale * 1000`. */
export function frameOf(p: PropMap): Frame {
  // Without the override the game, and the client (`GpsConfig::default`), use The Island's frame.
  if (p.bOverrideLongitudeAndLatitude !== true) return { x: -400_000, y: -400_000, width: 800_000, height: 800_000 };
  const [x, y, lon, lat] = [p.LongitudeOrigin, p.LatitudeOrigin, p.LongitudeScale, p.LatitudeScale].map(Number);
  if (![x, y, lon, lat].every(Number.isFinite) || lon! <= 0 || lat! <= 0) throw new Error("the world settings give no GPS frame");
  return { x: x!, y: y!, width: lon! * 1000, height: lat! * 1000 };
}

export const TREE_KINDS = ["broadleaf", "pine", "palm", "redwood", "swamp", "rock"] as const;

/** What a foliage mesh looks like from above, `null` for grass, bushes and the rest. */
export function treeKind(mesh: string): (typeof TREE_KINDS)[number] | null {
  const m = mesh.toLowerCase();
  if (/grass|bush|fern|shrub|flower|weed|clover|reed|lily|coral|kelp|seaweed|mushroom|stump|log|branch|root|vine|moss/.test(m)) return null;
  if (/redwood|sequoia/.test(m)) return "redwood";
  if (/palm|cycad|banana/.test(m)) return "palm";
  if (/pine|fir|spruce|conifer|snowtree/.test(m)) return "pine";
  if (/swamp|mangrove|willow|cypress/.test(m)) return "swamp";
  if (/tree|jungle|oak|birch|maple|baobab|kapok/.test(m)) return "broadleaf";
  if (/rock|boulder|stone|cliff/.test(m)) return "rock";
  return null;
}

/** Texel of a component's vertex `q` (0..254): two subsections of 127 quads share no texel. */
export function quadTexel(q: number, subQuads: number, subsections: number): number {
  const sub = Math.min(Math.floor(q / subQuads), subsections - 1);
  return sub * (subQuads + 1) + (q - sub * subQuads);
}

export interface Grid {
  /** The map's name, as the client asks for its pictures. */
  map: string;
  size: number;
  /** World units per pixel, across. */
  cell: number;
  seaZ: number;
  /** World height per pixel; NaN where the map has no landscape. */
  height: Float32Array;
  /** Ground colour from the layer weights. */
  albedo: Uint8Array;
  /** Water surface above the sea (lakes, rivers), NaN elsewhere. */
  water: Float32Array;
  /** Index into `biomes`, 0 for none. */
  biome: Uint8Array;
  biomes: string[];
  /** `[x px, y px, radius px, kind]` per tree or rock. */
  trees: Float32Array;
}

export function encodeGrid(g: Grid): Buffer {
  const head = Buffer.from(JSON.stringify({ map: g.map, size: g.size, cell: g.cell, seaZ: g.seaZ, biomes: g.biomes, trees: g.trees.length }));
  const len = Buffer.alloc(4);
  len.writeUInt32LE(head.length);
  const bytes = (a: ArrayBufferView) => Buffer.from(a.buffer, a.byteOffset, a.byteLength);
  return gzipSync(Buffer.concat([len, head, bytes(g.height), bytes(g.water), bytes(g.trees), g.albedo, g.biome]), { level: 6 });
}

export function decodeGrid(file: Buffer): Grid {
  const raw = gunzipSync(file);
  const n = raw.readUInt32LE(0);
  const head = JSON.parse(raw.subarray(4, 4 + n).toString()) as { map: string; size: number; cell: number; seaZ: number | null; biomes: string[]; trees: number };
  const px = head.size * head.size;
  let at = 4 + n;
  const take = (bytes: number) => {
    // A copy, so the typed views are aligned.
    const b = new Uint8Array(raw.subarray(at, at + bytes));
    at += bytes;
    return b.buffer;
  };
  const height = new Float32Array(take(px * 4));
  const water = new Float32Array(take(px * 4));
  const trees = new Float32Array(take(head.trees * 4));
  const albedo = new Uint8Array(take(px * 3));
  const biome = new Uint8Array(take(px));
  return { map: head.map, size: head.size, cell: head.cell, seaZ: head.seaZ ?? -Infinity, biomes: head.biomes, height, water, trees, albedo, biome };
}

// ------------------------------------------------------------------------------------------------
// Reading the level files

const classOf = (pkg: ParsedPackage, e: UassetExport) => resolveIndex(pkg, e.classIndex)?.objectName ?? "";
const num = (v: UPropVal | undefined, d = 0) => (typeof v === "number" ? v : d);
const obj = (v: UPropVal | undefined) => (v && typeof v === "object" && !Array.isArray(v) ? (v as unknown as PropMap) : undefined);
const list = (v: UPropVal | undefined) => (Array.isArray(v) ? v : []);
const refName = (v: UPropVal | undefined) => String(obj(v)?.objectName ?? "");
const vec = (v: UPropVal | undefined, d: [number, number, number]): [number, number, number] => {
  const s = obj(v);
  return s ? [num(s.X), num(s.Y), num(s.Z)] : d;
};
/** The export an object property points at. */
function target(pkg: ParsedPackage, v: UPropVal | undefined): UassetExport | undefined {
  const m = /^export:(\d+):/.exec(String(obj(v)?.$ref ?? ""));
  return m ? pkg.exports[Number(m[1]) - 1] : undefined;
}

interface Transform {
  t: [number, number, number];
  q: [number, number, number, number];
  s: [number, number, number];
}

function transformOf(p: PropMap): Transform {
  const c = obj(p.ComponentToWorld);
  const q = obj(c?.Rotation);
  return {
    t: vec(c?.Translation, vec(p.RelativeLocation, [0, 0, 0])),
    q: q ? [num(q.X), num(q.Y), num(q.Z), num(q.W, 1)] : [0, 0, 0, 1],
    s: vec(c?.Scale3D, vec(p.RelativeScale3D, [1, 1, 1])),
  };
}

export function place(v: [number, number, number], x: Transform): [number, number, number] {
  const [px, py, pz] = [v[0] * x.s[0], v[1] * x.s[1], v[2] * x.s[2]];
  const [qx, qy, qz, qw] = x.q;
  const [tx, ty, tz] = [2 * (qy * pz - qz * py), 2 * (qz * px - qx * pz), 2 * (qx * py - qy * px)];
  return [
    px + qw * tx + (qy * tz - qz * ty) + x.t[0],
    py + qw * ty + (qz * tx - qx * tz) + x.t[1],
    pz + qw * tz + (qx * ty - qy * tx) + x.t[2],
  ];
}

/** Convex hull of points seen from above. */
export function hull(points: [number, number][]): [number, number][] {
  const p = [...points].sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  if (p.length < 3) return p;
  const half = (pts: [number, number][]) => {
    const out: [number, number][] = [];
    for (const c of pts) {
      while (out.length >= 2) {
        const [a, b] = [out[out.length - 2]!, out[out.length - 1]!];
        if ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]) > 0) break;
        out.pop();
      }
      out.push(c);
    }
    out.pop();
    return out;
  };
  return [...half(p), ...half(p.reverse())];
}

/** Calls `at` for every pixel whose centre lies inside the convex, counter-clockwise polygon. */
export function fillPolygon(size: number, poly: [number, number][], at: (i: number) => void) {
  if (poly.length < 3) return;
  const ys = poly.map((p) => p[1]);
  for (let y = Math.max(0, Math.floor(Math.min(...ys))); y <= Math.min(size - 1, Math.ceil(Math.max(...ys))); y++) {
    const cy = y + 0.5;
    const xs: number[] = [];
    for (let i = 0; i < poly.length; i++) {
      const [a, b] = [poly[i]!, poly[(i + 1) % poly.length]!];
      if (a[1] <= cy !== b[1] <= cy) xs.push(a[0] + ((cy - a[1]) / (b[1] - a[1])) * (b[0] - a[0]));
    }
    if (xs.length < 2) continue;
    for (let x = Math.max(0, Math.ceil(Math.min(...xs) - 0.5)); x <= Math.min(size - 1, Math.floor(Math.max(...xs) - 0.5)); x++) at(y * size + x);
  }
}

/** A brush volume's footprint in pixels and its top. */
function volume(pkg: ParsedPackage, actor: PropMap, frame: Frame, size: number): { poly: [number, number][]; top: number }[] {
  const comp = target(pkg, actor.BrushComponent);
  if (!comp) return [];
  const cp = parseExportProperties(pkg, comp);
  const body = target(pkg, cp.BrushBodySetup);
  if (!body) return [];
  const x = transformOf(cp);
  return list(obj(parseExportProperties(pkg, body).AggGeom)?.ConvexElems).map((elem) => {
    const verts = list(obj(elem)?.VertexData).map((v) => place(vec(v, [0, 0, 0]), x));
    const px = verts.map((v) => [((v[0] - frame.x) / frame.width) * size, ((v[1] - frame.y) / frame.height) * size] as [number, number]);
    return { poly: hull(px), top: Math.max(...verts.map((v) => v[2])) };
  });
}

/** `plain` is the level's file under `Content`, which keeps the texture pixels. */
function readLandscape(content: string, pkg: ParsedPackage, plain: string, frame: Frame, g: Grid): number {
  // Bulk payloads follow the last export.
  const bulkStart = pkg.exports.reduce((m, e) => Math.max(m, e.serialOffset + e.serialSize), 0);
  const size = g.size;
  const [cellX, cellY] = [frame.width / size, frame.height / size];
  let pixels: Buffer | undefined;
  const separate = () => (pixels ??= readFileSync(plain));
  const textures = new Map<number, TextureMip>();
  const mip = (e: UassetExport) => textures.get(e.index) ?? (textures.set(e.index, readMip(pkg, e, bulkStart, separate)), textures.get(e.index)!);
  const colourOf = layerColours(content, pkg, mip);
  let components = 0;
  for (const e of pkg.exports) {
    if (classOf(pkg, e) !== "LandscapeComponent") continue;
    const p = parseExportProperties(pkg, e);
    const quads = num(p.ComponentSizeQuads, 254);
    const subQuads = num(p.SubsectionSizeQuads, 127);
    const subs = num(p.NumSubsections, 2);
    const x = transformOf(p);
    // Where this component's quads sit in the whole landscape.
    const [baseX, baseY] = [num(p.SectionBaseX), num(p.SectionBaseY)];
    const heightTex = target(pkg, p.HeightmapTexture);
    if (!heightTex) throw new Error(`${e.objectName} names no heightmap`);
    const hm = mip(heightTex);
    const bias = obj(p.HeightmapScaleBias);
    const [hx, hy] = [Math.round(num(bias?.Z) * hm.width), Math.round(num(bias?.W) * hm.height)];
    const weights = list(p.WeightmapTextures).map((t) => target(pkg, t)).map((t) => (t ? mip(t) : undefined));
    const allocations = list(p.WeightmapLayerAllocations).flatMap((a) => {
      const s = obj(a)!;
      const info = target(pkg, s.LayerInfo);
      const material = target(pkg, p.MaterialInstance);
      // The engine's own `DataLayer` (an import) marks holes; it paints nothing.
      if (!info) return [];
      if (!material) throw new Error(`${e.objectName} names no material`);
      const colour = colourOf(material, String(parseExportProperties(pkg, info).LayerName));
      if (!colour) return [];
      const tex = weights[num(s.WeightmapTextureIndex)];
      // BGRA bytes of channel R, G, B, A.
      return tex ? [{ tex, byte: [2, 1, 0, 3][num(s.WeightmapTextureChannel)]!, colour }] : [];
    });
    const [x0, y0] = [x.t[0], x.t[1]];
    const [wide, tall] = [quads * x.s[0], quads * x.s[1]];
    const first = (w: number, origin: number, cell: number) => Math.max(0, Math.ceil((w - origin) / cell - 0.5));
    for (let py = first(y0, frame.y, cellY); py < size && frame.y + (py + 0.5) * cellY < y0 + tall; py++) {
      const qy = (frame.y + (py + 0.5) * cellY - y0) / x.s[1];
      const iy = Math.floor(qy);
      const fy = qy - iy;
      const ty = [quadTexel(iy, subQuads, subs), quadTexel(iy + 1, subQuads, subs)] as const;
      for (let px = first(x0, frame.x, cellX); px < size && frame.x + (px + 0.5) * cellX < x0 + wide; px++) {
        const qx = (frame.x + (px + 0.5) * cellX - x0) / x.s[0];
        const ix = Math.floor(qx);
        const fx = qx - ix;
        const tx = [quadTexel(ix, subQuads, subs), quadTexel(ix + 1, subQuads, subs)] as const;
        const z = (i: number, j: number) => {
          const at = ((hy + ty[j]!) * hm.width + hx + tx[i]!) * 4;
          return (hm.data[at + 2]! << 8) | hm.data[at + 1]!;
        };
        const h = (z(0, 0) * (1 - fx) + z(1, 0) * fx) * (1 - fy) + (z(0, 1) * (1 - fx) + z(1, 1) * fx) * fy;
        const i = py * size + px;
        const z0 = x.t[2] + ((h - 32768) / 128) * x.s[2];
        if (z0 < g.height[i]!) continue;
        g.height[i] = z0;
        const sum = [0, 0, 0];
        let total = 0;
        for (const a of allocations) {
          const at = (ty[fy < 0.5 ? 0 : 1]! * a.tex.width + tx[fx < 0.5 ? 0 : 1]!) * 4;
          const w = a.tex.data[at + a.byte]!;
          if (!w) continue;
          total += w;
          const colour = paintAt(a.colour, baseX + qx, baseY + qy);
          for (let c = 0; c < 3; c++) sum[c] += w * colour[c]!;
        }
        if (total > 0) for (let c = 0; c < 3; c++) g.albedo[i * 3 + c] = sum[c]! / total;
      }
    }
    components++;
  }
  return components;
}

/** Every foliage instance that reads from above as a tree or a rock. */
function readFoliage(pkg: ParsedPackage, frame: Frame, g: Grid, out: number[]) {
  for (const e of pkg.exports) {
    if (!/InstancedStaticMeshComponent$/.test(classOf(pkg, e))) continue;
    const p = parseExportProperties(pkg, e);
    const kind = treeKind(refName(p.StaticMesh));
    if (!kind) continue;
    const bounds = num(p.LargestSingleBounds, 300);
    // Loose stones are too small to show from the air; boulders and cliffs are not.
    if (kind === "rock" && bounds < 500) continue;
    const radius = Math.min(900, Math.max(150, bounds * 0.55));
    const x = transformOf(p);
    const b = pkg.buffer.subarray(e.serialOffset, e.serialOffset + e.serialSize);
    // `PerInstanceSMData`, bulk serialized: element size 80, count, one FMatrix and lightmap bias each.
    for (let at = 0; at + 8 < b.length; at++) {
      if (b.readInt32LE(at) !== 80) continue;
      const count = b.readInt32LE(at + 4);
      if (count < 1 || at + 8 + count * 80 > b.length) continue;
      for (let i = 0; i < count; i++) {
        const m = at + 8 + i * 80;
        const w = place([b.readFloatLE(m + 48), b.readFloatLE(m + 52), b.readFloatLE(m + 56)], x);
        const [px, py] = [((w[0] - frame.x) / frame.width) * g.size, ((w[1] - frame.y) / frame.height) * g.size];
        const ground = g.height[Math.floor(py) * g.size + Math.floor(px)]!;
        // Outside the picture, off the landscape, or growing in a cave under the ground.
        if (px < 0 || py < 0 || px >= g.size || py >= g.size || !(w[2] >= ground - CAVE_DEPTH)) continue;
        out.push(px, py, (radius / frame.width) * g.size, TREE_KINDS.indexOf(kind));
      }
      break;
    }
  }
}

/** Foliage this far under the landscape is in a cave. */
const CAVE_DEPTH = 1500;

/** The folder of `<map>.umap`, under `Maps/` or `Mods/`, in either cooked root. */
function mapFolder(content: string, map: string): string {
  for (const root of ["Content", "SeekFreeContent"]) {
    for (const top of ["Maps", "Mods"]) {
      const dir = join(content, "..", root, top);
      if (!existsSync(dir)) continue;
      for (const folder of readdirSync(dir)) {
        if (existsSync(join(dir, folder, `${map}.umap`))) return `${top}/${folder}`;
      }
    }
  }
  throw new Error(`no ${map}.umap under ${content}`);
}

export function extract(content: string, map: string, size: number): Grid {
  const folder = mapFolder(content, map);
  const names = new Set(
    ["Content", "SeekFreeContent"]
      .map((root) => join(content, "..", root, folder))
      .flatMap((dir) => (existsSync(dir) ? readdirSync(dir) : []))
      .filter((n) => n.endsWith(".umap")),
  );
  const read = (name: string) => {
    const file = cooked(content, `${folder}/${name}`);
    return parsePackage(readFileSync(file), file);
  };
  // The persistent level places the GPS frame and, where the map has one, the ocean.
  const main = read(`${map}.umap`);
  const settings = main.exports.find((e) => classOf(main, e) === "PrimalWorldSettings");
  if (!settings) throw new Error(`${map}.umap has no PrimalWorldSettings`);
  const frame = frameOf(parseExportProperties(main, settings));
  const plane = main.exports.find((e) => /WaterPlane_C$/.test(classOf(main, e)));
  const dry = plane && parseExportProperties(main, plane).NoWaterPlane === true;
  const sea = dry ? undefined : main.exports.find((e) => e.objectName === "RenderMeshSurface");
  if (plane && !dry && !sea) throw new Error(`${map}.umap has an ocean plane with no surface`);
  const g: Grid = {
    map,
    size,
    cell: frame.width / size,
    seaZ: sea ? transformOf(parseExportProperties(main, sea)).t[2] : -Infinity,
    height: new Float32Array(size * size).fill(NaN),
    albedo: new Uint8Array(size * size * 3),
    water: new Float32Array(size * size).fill(NaN),
    biome: new Uint8Array(size * size),
    biomes: [""],
    trees: new Float32Array(0),
  };
  let components = 0;
  for (const name of names) {
    const pkg = read(name);
    if (pkg.names.includes("LandscapeComponent")) components += readLandscape(content, pkg, join(content, folder, name), frame, g);
  }
  if (!components) throw new Error(`${map} has no landscape`);

  // Water and trees are placed against the ground, so they come after all of it.
  const zones: { name: string; priority: number; volumes: ReturnType<typeof volume> }[] = [];
  const trees: number[] = [];
  for (const name of names) {
    const pkg = read(name);
    for (const e of pkg.exports) {
      const cls = classOf(pkg, e);
      if (cls !== "PhysicsVolume" && cls !== "BiomeZoneVolume") continue;
      const p = parseExportProperties(pkg, e);
      if (cls === "PhysicsVolume") {
        if (p.bWaterVolume !== true) continue;
        for (const v of volume(pkg, p, frame, size)) {
          fillPolygon(size, v.poly, (i) => {
            if (v.top > g.height[i]! && !(g.water[i]! > v.top)) g.water[i] = v.top;
          });
        }
      } else {
        const zone = String(p.BiomeZoneName ?? "");
        if (zone && !/underwater/i.test(zone)) zones.push({ name: zone, priority: num(p.BiomeZonePriority), volumes: volume(pkg, p, frame, size) });
      }
    }
    readFoliage(pkg, frame, g, trees);
  }
  for (const z of zones.sort((a, b) => a.priority - b.priority)) {
    if (!g.biomes.includes(z.name)) g.biomes.push(z.name);
    // A zone that ends under the ground is a cave's, and colours nothing seen from above.
    for (const v of z.volumes) {
      fillPolygon(size, v.poly, (i) => {
        if (v.top > g.height[i]!) g.biome[i] = g.biomes.indexOf(z.name);
      });
    }
  }
  g.trees = new Float32Array(trees);
  console.log(`[terrain] ${map}: ${components} landscape components, sea ${sea ? g.seaZ.toFixed(0) : "none"}, ${g.biomes.length - 1} biomes, ${trees.length / 4} trees and rocks`);
  return g;
}

// ------------------------------------------------------------------------------------------------
// Painting it

type RGB = [number, number, number];
const mix = (a: RGB, b: RGB, t: number): RGB => [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
const clamp01 = (v: number) => (v < 0 ? 0 : v > 1 ? 1 : v);
const TREE_COLOURS: RGB[] = [[74, 116, 48], [52, 92, 62], [112, 146, 56], [66, 90, 42], [86, 102, 54], [118, 112, 100]];
const BIOME_TINTS: [RegExp, RGB, number][] = [
  [/swamp/i, [70, 76, 46], 0.3],
  [/redwood/i, [58, 52, 34], 0.22],
  [/volcan|lava/i, [52, 40, 36], 0.4],
  [/jungle/i, [46, 86, 34], 0.14],
];
/** Sun from the north-west, 45 degrees up. */
const SUN: RGB = [-0.5, -0.5, Math.SQRT1_2];

/** Mean of a square window, for how far a point sits below its surroundings. */
function blur(src: Float32Array, size: number, r: number): Float32Array {
  const out = new Float32Array(src.length);
  const tmp = new Float32Array(src.length);
  const pass = (from: Float32Array, to: Float32Array, step: number, line: number) => {
    for (let l = 0; l < size; l++) {
      let sum = 0;
      const at = (i: number) => from[l * line + Math.min(size - 1, Math.max(0, i)) * step]!;
      for (let i = -r; i <= r; i++) sum += at(i);
      for (let i = 0; i < size; i++) {
        to[l * line + i * step] = sum / (2 * r + 1);
        sum += at(i + r + 1) - at(i - r);
      }
    }
  };
  pass(src, tmp, 1, size);
  pass(tmp, out, size, 1);
  return out;
}

export function shade(g: Grid): Uint8Array {
  const n = g.size;
  const cell = g.cell;
  // Off the landscape the sea floor keeps falling away.
  const lowest = g.height.reduce((m, h) => (h < m ? h : m), Infinity);
  const bed = Number.isFinite(g.seaZ) ? g.seaZ - 12_000 : lowest;
  const floor = g.height.map((h) => (Number.isNaN(h) ? bed : h));
  const around = blur(floor, n, Math.max(1, Math.round(6000 / cell)));
  const rgba = new Uint8Array(n * n * 4);
  for (let y = 0; y < n; y++) {
    for (let x = 0; x < n; x++) {
      const i = y * n + x;
      const h = floor[i]!;
      const dx = (floor[y * n + Math.min(n - 1, x + 1)]! - floor[y * n + Math.max(0, x - 1)]!) / (2 * cell);
      const dy = (floor[Math.min(n - 1, y + 1) * n + x]! - floor[Math.max(0, y - 1) * n + x]!) / (2 * cell);
      const rise = 1.5;
      const len = Math.hypot(dx * rise, dy * rise, 1);
      const sun = Math.max(0, (-dx * rise * SUN[0] - dy * rise * SUN[1] + SUN[2]) / len);
      const hollow = clamp01((around[i]! - h) / 2500);
      // Flat ground keeps its own colour; slopes facing the sun brighten, others fall into shade.
      const light = (0.42 + 0.82 * sun) * (1 - 0.28 * hollow);
      const landscape = !Number.isNaN(g.height[i]!);
      let ground: RGB = landscape ? [g.albedo[i * 3]!, g.albedo[i * 3 + 1]!, g.albedo[i * 3 + 2]!] : [46, 62, 70];
      const name = g.biomes[g.biome[i]!] ?? "";
      for (const [re, tint, t] of BIOME_TINTS) if (re.test(name)) ground = mix(ground, tint, t);
      const grey = 0.3 * ground[0] + 0.59 * ground[1] + 0.11 * ground[2];
      // The layer textures average out darker and duller than they look under the game's sun.
      ground = ground.map((c) => 255 * clamp01((grey + (c - grey) * 1.18) / 255) ** 0.72) as RGB;
      // A soft shoulder keeps the relief readable on sunlit snow.
      let c = ground.map((v) => (v * light > 190 ? 190 + (v * light - 190) * 0.45 : v * light)) as RGB;
      const level = g.water[i]! > g.seaZ ? g.water[i]! : g.seaZ;
      const depth = level - h;
      if (depth > 0) {
        const shallow: RGB = [58, 158, 160];
        const mid: RGB = [24, 92, 128];
        const deep: RGB = [10, 36, 66];
        const sea = depth < 2500 ? mix(shallow, mid, depth / 2500) : mix(mid, deep, clamp01((depth - 2500) / 8000));
        // The bed shows through the shallows, and its relief stays faintly readable.
        c = mix(sea.map((v) => v * (0.9 + 0.14 * sun)) as RGB, c, 0.55 * Math.exp(-depth / 600));
        if (depth < 90) c = mix(c, [205, 228, 224], 0.55 * (1 - depth / 90));
      }
      if (!landscape && !(depth > 0)) c = [6, 16, 22];
      rgba[i * 4] = Math.min(255, c[0]);
      rgba[i * 4 + 1] = Math.min(255, c[1]);
      rgba[i * 4 + 2] = Math.min(255, c[2]);
      rgba[i * 4 + 3] = 255;
    }
  }

  // Trees and rocks: a shadow to the south-east, then a crown lit from the north-west.
  const dry = (i: number) => floor[i]! >= (g.water[i]! > g.seaZ ? g.water[i]! : g.seaZ);
  const dab = (cx: number, cy: number, r: number, paint: (at: number, cover: number, lit: number) => void) => {
    for (let y = Math.max(0, Math.floor(cy - r)); y <= Math.min(n - 1, Math.ceil(cy + r)); y++) {
      for (let x = Math.max(0, Math.floor(cx - r)); x <= Math.min(n - 1, Math.ceil(cx + r)); x++) {
        const [ox, oy] = [x + 0.5 - cx, y + 0.5 - cy];
        const cover = clamp01(r + 0.5 - Math.hypot(ox, oy));
        const i = y * n + x;
        if (cover > 0 && dry(i)) paint(i * 4, cover, clamp01(0.5 - (ox + oy) / (2 * r)));
      }
    }
  };
  for (let t = 0; t < g.trees.length; t += 4) {
    const [cx, cy, r, kind] = [g.trees[t]!, g.trees[t + 1]!, Math.max(0.6, g.trees[t + 2]!), g.trees[t + 3]!];
    if (kind !== TREE_KINDS.indexOf("rock")) {
      dab(cx + r * 0.7, cy + r * 0.7, r, (at, cover) => {
        for (let c = 0; c < 3; c++) rgba[at + c]! *= 1 - 0.3 * cover;
      });
    }
    const colour = TREE_COLOURS[kind] ?? TREE_COLOURS[0]!;
    // Neighbouring crowns differ a little, as they do.
    const tone = 0.88 + 0.24 * (Math.abs(Math.sin(cx * 12.9898 + cy * 78.233) * 43758.5453) % 1);
    // Boulders stay part of the ground they sit in; crowns cover it.
    const solid = kind === TREE_KINDS.indexOf("rock") ? 0.45 : 0.9;
    dab(cx, cy, r, (at, cover, lit) => {
      const a = solid * cover;
      for (let c = 0; c < 3; c++) rgba[at + c] = rgba[at + c]! * (1 - a) + Math.min(255, colour[c]! * tone * (0.72 + 0.6 * lit)) * a;
    });
  }
  return rgba;
}

/** Box-filtered half size, so the overview picture does not shimmer. */
export function halve(rgba: Uint8Array, size: number): Uint8Array {
  const half = size >> 1;
  const out = new Uint8Array(half * half * 4);
  for (let y = 0; y < half; y++) {
    for (let x = 0; x < half; x++) {
      const at = (y * size + x) * 8;
      for (let c = 0; c < 4; c++) {
        out[(y * half + x) * 4 + c] = (rgba[at + c]! + rgba[at + 4 + c]! + rgba[at + size * 4 + c]! + rgba[at + size * 4 + 4 + c]! + 2) >> 2;
      }
    }
  }
  return out;
}

if (import.meta.main) {
  const [verb, ...args] = process.argv.slice(2);
  const arg = (name: string) => (args.includes(name) ? args[args.indexOf(name) + 1] : undefined);
  const grid = arg("--grid");
  const map = arg("--map") ?? "TheIsland";
  const content = arg("--content");
  const out = arg("--out");
  const t0 = performance.now();
  if (verb === "extract" && content && grid) {
    writeFileSync(grid, encodeGrid(extract(content, map, Number(arg("--size") ?? 4096))));
  } else if (verb === "shade" && grid && out) {
    const g = decodeGrid(readFileSync(grid));
    const detail = shade(g);
    writeFileSync(join(out, `${g.map}_relief_detail.png`), encodePngRgb(detail, g.size, g.size));
    writeFileSync(join(out, `${g.map}_relief.png`), encodePngRgb(halve(detail, g.size), g.size >> 1, g.size >> 1));
  } else {
    console.error("usage: gen-map-art-terrain.ts extract --content <Content> --grid <file> [--map TheIsland] [--size 4096] | shade --grid <file> --out <dir>");
    process.exit(2);
  }
  console.log(`[terrain] ${verb} done in ${((performance.now() - t0) / 1000).toFixed(1)}s`);
}

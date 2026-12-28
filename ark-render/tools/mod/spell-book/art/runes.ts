#!/usr/bin/env bun
/**
 * The ground runes, carved and glowing: the client projects them onto the terrain as deferred decals.
 * Each rune is strokes drawn here, turned into three textures: the cut stone (albedo with its coverage,
 * and normals from the groove's depth) and the light in the bottom of the cut.
 *
 *   bun art/runes.ts [preview-dir] && (cd .. && bun mod.ts build spell-book)
 *
 * A seal ring per growth stage (and one for a dino still being learned), and a sigil for its middle that
 * the client picks by species.
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { deflateSync, crc32 } from "node:zlib";
import { buildInstance, buildTexture, type Image } from "./cook";

export const RINGS = ["Learning", "Stage1", "Stage2", "Stage3", "Stage4", "Stage5"] as const;
export const SIGILS = 12;
/** The sigil's decal is this much of the ring's width. */
export const SIGIL_FILL = 0.34;

const CARVE_PARENT = { path: "/Game/PrimalEarth/Environment/Ruins/TekRuins/MM_TekRunes_Decal", className: "Material" } as const;
const GLOW_PARENT = { path: "/Game/Genesis/Effects/Materials/Gameplay/Missions/Hunts/MM_Decal_Transparent", className: "Material" } as const;

// --------------------------------------------------------------------------- strokes, in [-1, 1] with y down

type Stroke = { ax: number; ay: number; bx: number; by: number; w: number };
type Pt = [number, number];

function random(seed: number) {
  let s = seed >>> 0 || 1;
  return () => {
    s ^= s << 13;
    s ^= s >>> 17;
    s ^= s << 5;
    return (s >>> 0) / 0x100000000;
  };
}

const line = (out: Stroke[], a: Pt, b: Pt, w: number) => out.push({ ax: a[0], ay: a[1], bx: b[0], by: b[1], w });
const polar = (r: number, turn: number): Pt => [r * Math.sin(turn * 2 * Math.PI), -r * Math.cos(turn * 2 * Math.PI)];

function arc(out: Stroke[], r: number, from: number, to: number, w: number) {
  const steps = Math.max(2, Math.ceil((to - from) * 160 * r));
  for (let i = 0; i < steps; i++) line(out, polar(r, from + ((to - from) * i) / steps), polar(r, from + ((to - from) * (i + 1)) / steps), w);
}
const ring = (out: Stroke[], r: number, w: number) => arc(out, r, 0, 1, w);

function polygon(out: Stroke[], r: number, sides: number, turn: number, w: number, skip = 1) {
  for (let i = 0; i < sides; i++) line(out, polar(r, turn + i / sides), polar(r, turn + (i + skip) / sides), w);
}

/** One letter of the script: a stem and a few angular branches on a 3 by 5 lattice, standing at `turn` on radius `r`. */
function letter(out: Stroke[], rand: () => number, r: number, turn: number, size: number, w: number) {
  const centre = polar(r, turn);
  const a = turn * 2 * Math.PI;
  const at = (x: number, y: number): Pt => {
    const lx = (x - 1) * size * 0.3;
    const ly = (y - 2) * size * 0.25;
    return [centre[0] + lx * Math.cos(a) - ly * Math.sin(a), centre[1] + lx * Math.sin(a) + ly * Math.cos(a)];
  };
  const stem = rand() < 0.5 ? 0 : 1;
  line(out, at(stem, 0), at(stem, 4), w);
  const branches = 1 + Math.floor(rand() * 3);
  for (let i = 0; i < branches; i++) {
    const from = Math.floor(rand() * 4);
    const to = Math.min(4, Math.max(0, from + (rand() < 0.5 ? -2 : 2)));
    const side = stem === 0 ? 2 : rand() < 0.5 ? 0 : 2;
    line(out, at(stem, from), at(side, to), w);
    if (rand() < 0.3) line(out, at(side, to), at(stem, Math.min(4, to + 1)), w);
  }
}

function script(out: Stroke[], seed: number, r: number, count: number, size: number, w: number) {
  const rand = random(seed);
  for (let i = 0; i < count; i++) letter(out, rand, r, (i + 0.5) / count, size, w);
}

/** The seal ring for a growth stage (1 to 5), or the broken seal of a dino not yet learned (0). */
export function ringStrokes(stage: number): Stroke[] {
  const out: Stroke[] = [];
  const bold = 0.024;
  const fine = 0.013;
  if (stage === 0) {
    for (let i = 0; i < 5; i++) arc(out, 0.86, i / 5 + 0.02, i / 5 + 0.15, bold);
    for (let i = 0; i < 3; i++) arc(out, 0.6, i / 3 + 0.08, i / 3 + 0.34, fine);
    script(out, 71, 0.73, 10, 0.13, fine);
    return out;
  }
  if (stage === 1) {
    ring(out, 0.68, bold);
    ring(out, 0.44, fine);
    script(out, 11, 0.56, 9, 0.14, fine);
  } else if (stage === 2) {
    ring(out, 0.8, bold);
    ring(out, 0.75, fine);
    ring(out, 0.48, fine);
    script(out, 23, 0.615, 12, 0.16, fine);
    for (let i = 0; i < 4; i++) line(out, polar(0.8, i / 4), polar(0.9, i / 4), bold);
  } else if (stage === 3) {
    ring(out, 0.9, bold);
    ring(out, 0.73, fine);
    ring(out, 0.68, fine);
    script(out, 37, 0.815, 18, 0.12, fine);
    polygon(out, 0.68, 6, 0, fine, 2);
  } else if (stage === 4) {
    ring(out, 0.86, bold);
    ring(out, 0.69, fine);
    script(out, 41, 0.775, 16, 0.12, fine);
    polygon(out, 0.69, 8, 0, fine, 2);
    for (let i = 0; i < 4; i++) {
      const c = polar(0.93, i / 4 + 0.125);
      for (let k = 0; k < 24; k++) {
        const p = (t: number): Pt => {
          const q = polar(0.06, t);
          return [c[0] + q[0], c[1] + q[1]];
        };
        line(out, p(k / 24), p((k + 1) / 24), fine);
      }
      line(out, polar(0.86, i / 4 + 0.125), polar(0.87, i / 4 + 0.125), bold);
    }
  } else {
    ring(out, 0.95, bold);
    ring(out, 0.905, fine);
    ring(out, 0.74, bold);
    ring(out, 0.52, fine);
    script(out, 53, 0.822, 22, 0.11, fine);
    script(out, 59, 0.63, 12, 0.14, fine);
    polygon(out, 0.52, 7, 0, fine, 2);
    for (let i = 0; i < 12; i++) {
      line(out, polar(0.95, i / 12 - 0.014), polar(0.99, i / 12), bold);
      line(out, polar(0.99, i / 12), polar(0.95, i / 12 + 0.014), bold);
    }
  }
  return out;
}

/** A species' sigil: an upright spine with mirrored angular limbs, sometimes crowned or cradled by an arc. */
export function sigilStrokes(index: number): Stroke[] {
  const rand = random(1009 + index * 7919);
  const out: Stroke[] = [];
  const w = 0.055;
  const mirrored = (a: Pt, b: Pt, width = w) => {
    line(out, a, b, width);
    line(out, [-a[0], a[1]], [-b[0], b[1]], width);
  };
  const top = -0.82 + rand() * 0.2;
  const bottom = 0.82 - rand() * 0.2;
  line(out, [0, top], [0, bottom], w);
  const limbs = 2 + (index % 2);
  for (let i = 0; i < limbs; i++) {
    const y = top + ((i + 0.5) / limbs) * (bottom - top);
    const reach = 0.3 + rand() * 0.4;
    const rise = (rand() < 0.5 ? -1 : 1) * (0.15 + rand() * 0.3);
    const elbow: Pt = [reach, Math.max(-0.85, Math.min(0.85, y + rise))];
    mirrored([0, y], elbow);
    if (rand() < 0.7) mirrored(elbow, [reach + (rand() - 0.6) * 0.3, Math.max(-0.9, Math.min(0.9, elbow[1] + Math.sign(rise) * (0.15 + rand() * 0.2)))], w * 0.8);
  }
  if (index % 3 === 0) arc(out, 0.92, -0.16, 0.16, w * 0.7);
  if (index % 3 === 1) arc(out, 0.92, 0.34, 0.66, w * 0.7);
  if (index % 3 === 2) polygon(out, 0.22, 4, 0, w * 0.7);
  return out;
}

/** The ground broken by a landing: jagged cracks running out from under the dino, forking, and slabs lifted round them. */
export function impactStrokes(): Stroke[] {
  const rand = random(4421);
  const out: Stroke[] = [];
  const crack = (from: Pt, turn: number, reach: number, w: number) => {
    let at = from;
    let heading = turn;
    const steps = 11;
    for (let i = 0; i < steps; i++) {
      // Rock breaks in short runs that kink hard and then find their way out again.
      heading = turn + (heading - turn) * 0.3 + (rand() - 0.5) * 0.24;
      const a = heading * 2 * Math.PI;
      const run = (reach / steps) * (0.5 + rand());
      const to: Pt = [at[0] + Math.sin(a) * run, at[1] - Math.cos(a) * run];
      if (Math.hypot(to[0], to[1]) > 0.97) return;
      // Widest where the weight came down, a hair at the end.
      line(out, at, to, w * (1 - (0.85 * i) / steps));
      if (i % 3 === 2 && w > 0.009) crack(to, heading + (rand() < 0.5 ? -0.12 : 0.12), reach * 0.3, w * 0.45);
      at = to;
    }
  };
  for (let i = 0; i < 13; i++) {
    const turn = (i + rand() * 0.8) / 13;
    crack(polar(0.5, turn), turn, 0.25 + rand() * 0.25, 0.012 + rand() * 0.01);
  }
  return out;
}

// --------------------------------------------------------------------------- textures

/** Smooth value noise in [0, 1], `cells` across the texture. */
function noise(seed: number, cells: number) {
  const rand = random(seed);
  const side = cells + 2;
  const grid = Float32Array.from({ length: side * side }, rand);
  return (u: number, v: number) => {
    const x = Math.min(cells, Math.max(0, u * cells));
    const y = Math.min(cells, Math.max(0, v * cells));
    const ix = Math.floor(x);
    const iy = Math.floor(y);
    const s = (t: number) => t * t * (3 - 2 * t);
    const fx = s(x - ix);
    const fy = s(y - iy);
    const at = (dx: number, dy: number) => grid[(iy + dy) * side + ix + dx];
    return (at(0, 0) * (1 - fx) + at(1, 0) * fx) * (1 - fy) + (at(0, 1) * (1 - fx) + at(1, 1) * fx) * fy;
  };
}

const smooth = (a: number, b: number, x: number) => {
  const t = Math.min(1, Math.max(0, (x - a) / (b - a)));
  return t * t * (3 - 2 * t);
};

export type Carving = { albedo: Image; normal: Image; glow: Image };

export function carve(strokes: Stroke[], size: number, seed: number): Carving {
  // Distance from each texel to the nearest cut's edge-line, in units of that cut's half width.
  const units = new Float32Array(size * size).fill(1e9);
  const toTexel = (v: number) => ((v + 1) / 2) * size;
  for (const s of strokes) {
    const reach = s.w * 7;
    const x0 = Math.max(0, Math.floor(toTexel(Math.min(s.ax, s.bx) - reach)));
    const x1 = Math.min(size - 1, Math.ceil(toTexel(Math.max(s.ax, s.bx) + reach)));
    const y0 = Math.max(0, Math.floor(toTexel(Math.min(s.ay, s.by) - reach)));
    const y1 = Math.min(size - 1, Math.ceil(toTexel(Math.max(s.ay, s.by) + reach)));
    const dx = s.bx - s.ax;
    const dy = s.by - s.ay;
    const len2 = dx * dx + dy * dy || 1;
    for (let y = y0; y <= y1; y++) {
      const py = ((y + 0.5) / size) * 2 - 1;
      for (let x = x0; x <= x1; x++) {
        const px = ((x + 0.5) / size) * 2 - 1;
        const t = Math.min(1, Math.max(0, ((px - s.ax) * dx + (py - s.ay) * dy) / len2));
        const d = Math.hypot(px - s.ax - dx * t, py - s.ay - dy * t);
        const i = y * size + x;
        if (d / s.w < units[i]) {
          units[i] = d / s.w;
        }
      }
    }
  }
  const chip = noise(seed, 48);
  const grain = noise(seed + 1, 160);
  const flow = noise(seed + 2, 12);
  const height = new Float32Array(size * size);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const i = y * size + x;
      const u = x / size;
      const v = y / size;
      // Chisel marks: the cut's edge wanders.
      const d = units[i] + (chip(u, v) - 0.5) * 0.7;
      const groove = 1 - smooth(0.25, 1.35, d);
      const lip = Math.exp(-(((d - 1.75) / 0.45) ** 2));
      height[i] = -groove + 0.22 * lip + (grain(u, v) - 0.5) * 0.12 * (1 - smooth(1.5, 3, d));
      units[i] = d;
    }
  }
  const image = (): Image => ({ rgba: new Uint8Array(size * size * 4), width: size, height: size });
  const albedo = image();
  const normal = image();
  const glow = image();
  const byte = (v: number) => Math.round(Math.min(1, Math.max(0, v)) * 255);
  const depth = (size / 512) * 9;
  const h = (x: number, y: number) => height[Math.min(size - 1, Math.max(0, y)) * size + Math.min(size - 1, Math.max(0, x))];
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const i = y * size + x;
      const u = x / size;
      const v = y / size;
      const d = units[i];
      const speckle = grain(u, v);

      const nx = -(h(x + 1, y) - h(x - 1, y)) * depth * 0.5;
      const ny = -(h(x, y + 1) - h(x, y - 1)) * depth * 0.5;
      const len = Math.hypot(nx, ny, 1);
      normal.rgba.set([byte(nx / len / 2 + 0.5), byte(ny / len / 2 + 0.5), byte(1 / len / 2 + 0.5), 255], i * 4);

      // Cut stone: black in the bottom, raw rock on the walls, a pale broken lip, a scorched skirt.
      const wall = smooth(0.2, 1.3, d);
      const lip = Math.exp(-(((d - 1.75) / 0.45) ** 2));
      const tone = 0.02 + 0.13 * wall + 0.3 * lip * (0.5 + speckle);
      const skirt = (1 - smooth(1.8, 5.5, d)) * 0.5;
      const cover = Math.max(1 - smooth(1.6, 2.3, d), skirt * (0.55 + speckle * 0.9));
      const sooty = smooth(2.1, 3, d);
      const c = tone * (1 - sooty) + 0.06 * sooty;
      albedo.rgba.set([byte(c * 1.06), byte(c), byte(c * 0.92), byte(cover)], i * 4);

      // Light pooled in the bottom of the cut, spilling up its walls and fading over the ground.
      const core = Math.exp(-((d / 0.4) ** 2));
      const halo = 0.22 * Math.exp(-Math.max(0, d) / 2.2);
      const light = Math.min(1, (core + halo) * (0.35 + flow(u, v) * 1.15));
      glow.rgba.set([byte(light), byte(Math.min(1, light * 1.1)), 0, 255], i * 4);
    }
  }
  return { albedo, normal, glow };
}

/** Light thrown over the ground round a cast: no cut, only a glow that is strongest under it and dies away. */
export function pool(size: number): Carving {
  const image = (): Image => ({ rgba: new Uint8Array(size * size * 4), width: size, height: size });
  const [albedo, normal, glow] = [image(), image(), image()];
  const ground = noise(911, 24);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const i = (y * size + x) * 4;
      const d = Math.hypot(((x + 0.5) / size) * 2 - 1, ((y + 0.5) / size) * 2 - 1);
      // Uneven, as light on rough ground is, and gone before the edge of the decal.
      const light = Math.max(0, 1 - d) ** 2 * (0.75 + 0.5 * ground(x / size, y / size));
      const v = Math.round(Math.min(1, light) * 255);
      normal.rgba.set([128, 128, 255, 255], i);
      glow.rgba.set([Math.round(v * 0.15), v, 0, 255], i);
    }
  }
  return { albedo, normal, glow };
}

// --------------------------------------------------------------------------- cooking

export type RuneSpec = { name: string; strokes: Stroke[]; size: number; seed: number };

export function runeSpecs(): RuneSpec[] {
  return [
    ...RINGS.map((name, i) => ({ name, strokes: ringStrokes(i), size: 512, seed: 100 + i * 3 })),
    { name: "Impact", strokes: impactStrokes(), size: 512, seed: 300 },
    // No strokes: see `pool`.
    { name: "Pool", strokes: [], size: 256, seed: 0 },
    ...Array.from({ length: SIGILS }, (_, i) => ({ name: `Sigil${String(i).padStart(2, "0")}`, strokes: sigilStrokes(i), size: 256, seed: 500 + i * 3 })),
  ];
}

export const runeAssetNames = (name: string) => ({
  textures: [`T_Rune_${name}_D`, `T_Rune_${name}_N`, `T_Rune_${name}_G`] as const,
  carve: `MIC_RuneCut_${name}`,
  glow: `MIC_RuneLight_${name}`,
});

export function cookRune(spec: RuneSpec, carving: Carving): [name: string, bytes: Buffer][] {
  const names = runeAssetNames(spec.name);
  const [d, n, g] = names.textures;
  const path = (asset: string) => `/Game/Mods/OpenARKSpellBook/${asset}`;
  return [
    [d, buildTexture(path(d), carving.albedo, "cutout")],
    [n, buildTexture(path(n), carving.normal, "normal")],
    [g, buildTexture(path(g), carving.glow, "mask")],
    [names.carve, buildInstance(names.carve, CARVE_PARENT, {
      scalars: [["Opacity", 1], ["Roughness", 0.85], ["Metallic", 0]],
      textures: [["Albedo", d], ["Normal", n]],
    })],
    [names.glow, buildInstance(names.glow, GLOW_PARENT, {
      scalars: [["Intensity", 6], ["Outline - Intensity", 0], ["Opacity - Multiplier", 0], ["Pulse - Speed", 0]],
      textures: [["Decal", g], ["Normal", n]],
      vector: ["Color", [1, 1, 1, 1]],
    })],
  ];
}

// --------------------------------------------------------------------------- command

function png({ rgba, width, height }: Image): Buffer {
  const chunk = (type: string, data: Buffer) => {
    const body = Buffer.concat([Buffer.from(type, "latin1"), data]);
    const out = Buffer.alloc(body.length + 8);
    out.writeUInt32BE(data.length, 0);
    body.copy(out, 4);
    out.writeUInt32BE(crc32(body), body.length + 4);
    return out;
  };
  const head = Buffer.alloc(13);
  head.writeUInt32BE(width, 0);
  head.writeUInt32BE(height, 4);
  head.set([8, 6], 8);
  const raw = Buffer.alloc((width * 4 + 1) * height);
  for (let y = 0; y < height; y++) raw.set(rgba.subarray(y * width * 4, (y + 1) * width * 4), y * (width * 4 + 1) + 1);
  return Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"), chunk("IHDR", head), chunk("IDAT", deflateSync(raw)), chunk("IEND", Buffer.alloc(0))]);
}

if (import.meta.main) {
  const preview = process.argv[2] ? resolve(process.argv[2]) : null;
  if (preview) mkdirSync(preview, { recursive: true });
  const dist = join(import.meta.dir, "..", "dist/999000095");
  let total = 0;
  for (const spec of runeSpecs()) {
    const carving = spec.strokes.length ? carve(spec.strokes, spec.size, spec.seed) : pool(spec.size);
    for (const [name, bytes] of cookRune(spec, carving)) {
      writeFileSync(join(dist, `${name}.uasset`), bytes);
      total += bytes.length;
    }
    if (preview) for (const [kind, image] of Object.entries(carving)) writeFileSync(join(preview, `${spec.name}_${kind}.png`), png(image));
  }
  console.log(`${runeSpecs().length} runes, ${(total / 1e6).toFixed(1)} MB`);
}

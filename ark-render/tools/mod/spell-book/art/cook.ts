#!/usr/bin/env bun
/**
 * Cooks what `books.py` baked into the mod's held books: per tier a skinned mesh, its material
 * instance and four block-compressed textures, written straight into `dist/`.
 *
 *   python art/books.py /tmp/books && bun art/cook.ts /tmp/books
 */
import { copyFileSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { decodePngRgbaCore } from "../../../../../tools/kit/parity-png";
import { buildCookedPackage, parseUasset, Writer } from "../../uasset";

export const BOOK_TIERS = ["Metal", "Fab", "Tek"] as const;
const SOURCE_TIER = { Metal: "metal", Fab: "fab", Tek: "tek" } as const;
const FOLDER = "/Game/Mods/OpenARKSpellBook";
/** Stock's equipment material as the compass wears it: albedo, normal, material and emissive maps. */
const MASTER = "/Game/PrimalEarth/CoreMaterials/MasterMaterials/MIC/MM_Equipment_Metallic_MIC";
const GLOW = { Metal: 3, Fab: 3.5, Tek: 4 } as const;

export function bookAssetNames(tier: (typeof BOOK_TIERS)[number]) {
  const t = (k: string) => `T_DinoBook_${tier}_${k}`;
  return { mesh: `SK_DinoBook_${tier}`, thirdPerson: `SK_DinoBook_${tier}_TP`, material: `MIC_DinoBook_${tier}`, textures: [t("D"), t("N"), t("M"), t("E")] as const };
}

// --------------------------------------------------------------------------- package parts

type Import = { classPackage: string; className: string; outerIndex: number; objectName: string };

export class Pack {
  names: string[] = [];
  imports: Import[] = [];
  constructor(readonly path: string) {
    this.name(path);
    this.name("None");
  }
  name(s: string): number {
    const at = this.names.indexOf(s);
    return at >= 0 ? at : this.names.push(s) - 1;
  }
  fname(w: Writer, s: string) {
    w.fname(this.name(s));
  }
  /** Import index of `object` of class `classPackage.className` in `pkg`. */
  object(pkg: string, object: string, classPackage: string, className: string): number {
    const push = (im: Import) => {
      for (const s of [im.classPackage, im.className, im.objectName]) this.name(s);
      const at = this.imports.findIndex((o) => o.objectName === im.objectName && o.className === im.className && o.outerIndex === im.outerIndex);
      return -(at >= 0 ? at : this.imports.push(im) - 1) - 1;
    };
    const outer = push({ classPackage: "/Script/CoreUObject", className: "Package", outerIndex: 0, objectName: pkg });
    return push({ classPackage, className, outerIndex: outer, objectName: object });
  }
  engineClass(name: string): number {
    return this.object("/Script/Engine", name, "/Script/CoreUObject", "Class");
  }
  asset(path: string, classPackage: string, className: string): number {
    return this.object(path, path.split("/").pop()!, classPackage, className);
  }

  tag(w: Writer, name: string, type: string, size: number, extra?: string) {
    this.fname(w, name);
    this.fname(w, type);
    w.i32(size);
    w.i32(0);
    if (extra) this.fname(w, extra);
  }
  objectProp(w: Writer, name: string, index: number) {
    this.tag(w, name, "ObjectProperty", 4);
    w.i32(index);
  }
  floatProp(w: Writer, name: string, v: number) {
    this.tag(w, name, "FloatProperty", 4);
    w.f32(v);
  }
  boolProp(w: Writer, name: string, v: boolean) {
    this.tag(w, name, "BoolProperty", 0);
    w.u8(v ? 1 : 0);
  }
  enumProp(w: Writer, name: string, type: string, value: string) {
    this.tag(w, name, "ByteProperty", 8, type);
    this.fname(w, value);
  }
  /** An array of tagged structs, each closed by `None`. */
  structArray(w: Writer, name: string, items: ((inner: Writer) => void)[]) {
    const inner = new Writer();
    inner.i32(items.length);
    for (const item of items) {
      item(inner);
      this.fname(inner, "None");
    }
    const bytes = inner.finish();
    this.tag(w, name, "ArrayProperty", bytes.length, "StructProperty");
    w.bytes(bytes);
  }

  finish(className: number, body: Writer, version: 404 | 405): Buffer {
    const name = this.path.split("/").pop()!;
    this.name(name);
    const depends = new Writer();
    const used = this.imports.map((_, i) => -i - 1).filter((i) => this.imports[-i - 1].className !== "Package");
    depends.i32(used.length);
    for (const i of used) depends.i32(i);
    return buildCookedPackage(
      this.path,
      this.names,
      this.imports,
      [{ cls: className, sup: 0, outer: 0, name, flags: 0xb, notEditorGame: 0 }],
      [body.finish()],
      depends.finish(),
      undefined,
      version,
    );
  }
}

// --------------------------------------------------------------------------- textures

type Format = "PF_DXT1" | "PF_DXT5" | "PF_BC5";

/** One 4x4 block of one channel as BC4: two end values and a 3-bit index per texel. */
function bc4(px: number[], out: Buffer, at: number) {
  const hi = Math.max(...px);
  const lo = Math.min(...px);
  out[at] = hi;
  out[at + 1] = lo;
  let bits = 0n;
  if (hi > lo) {
    for (let i = 0; i < 16; i++) {
      const step = Math.round(((hi - px[i]) / (hi - lo)) * 7);
      const code = step === 0 ? 0 : step === 7 ? 1 : step + 1;
      bits |= BigInt(code) << BigInt(3 * i);
    }
  }
  for (let i = 0; i < 6; i++) out[at + 2 + i] = Number((bits >> BigInt(8 * i)) & 0xffn);
}

/** One 4x4 RGB block as BC1, its end colours along the block's principal axis. */
function bc1(px: number[][], out: Buffer, at: number) {
  const mean = [0, 1, 2].map((c) => px.reduce((a, p) => a + p[c], 0) / 16);
  let axis = [1, 1, 1];
  for (let it = 0; it < 6; it++) {
    const next = [0, 0, 0];
    for (const p of px) {
      const d = (p[0] - mean[0]) * axis[0] + (p[1] - mean[1]) * axis[1] + (p[2] - mean[2]) * axis[2];
      for (let c = 0; c < 3; c++) next[c] += d * (p[c] - mean[c]);
    }
    const len = Math.hypot(...next);
    if (len < 1e-6) break;
    axis = next.map((v) => v / len);
  }
  const along = px.map((p) => (p[0] - mean[0]) * axis[0] + (p[1] - mean[1]) * axis[1] + (p[2] - mean[2]) * axis[2]);
  const n = Math.hypot(...axis) ** 2;
  const end = (t: number) => mean.map((m, c) => Math.min(255, Math.max(0, m + (axis[c] * t) / n)));
  const pack = (c: number[]) => (Math.round((c[0] * 31) / 255) << 11) | (Math.round((c[1] * 63) / 255) << 5) | Math.round((c[2] * 31) / 255);
  const unpack = (v: number) => [((v >> 11) * 255) / 31, (((v >> 5) & 63) * 255) / 63, ((v & 31) * 255) / 31];
  let a = pack(end(Math.max(...along)));
  let b = pack(end(Math.min(...along)));
  if (a < b) [a, b] = [b, a];
  out.writeUInt16LE(a, at);
  out.writeUInt16LE(b, at + 2);
  let bits = 0;
  if (a !== b) {
    const ca = unpack(a);
    const cb = unpack(b);
    const palette = [ca, cb, ca.map((v, c) => (2 * v + cb[c]) / 3), ca.map((v, c) => (v + 2 * cb[c]) / 3)];
    for (let i = 0; i < 16; i++) {
      let best = 0;
      let err = Infinity;
      for (let k = 0; k < 4; k++) {
        const e = (px[i][0] - palette[k][0]) ** 2 + (px[i][1] - palette[k][1]) ** 2 + (px[i][2] - palette[k][2]) ** 2;
        if (e < err) [best, err] = [k, e];
      }
      bits |= best << (2 * i);
    }
  }
  out.writeUInt32LE(bits >>> 0, at + 4);
}

export function compress(rgba: Uint8Array, w: number, h: number, format: Format): Buffer {
  const size = format === "PF_DXT1" ? 8 : 16;
  const bw = Math.max(1, Math.ceil(w / 4));
  const bh = Math.max(1, Math.ceil(h / 4));
  const out = Buffer.alloc(bw * bh * size);
  for (let by = 0; by < bh; by++) {
    for (let bx = 0; bx < bw; bx++) {
      const px: number[][] = [];
      const alpha: number[] = [];
      for (let y = 0; y < 4; y++) {
        for (let x = 0; x < 4; x++) {
          const i = (Math.min(by * 4 + y, h - 1) * w + Math.min(bx * 4 + x, w - 1)) * 4;
          px.push([rgba[i], rgba[i + 1], rgba[i + 2]]);
          alpha.push(rgba[i + 3]);
        }
      }
      const at = (by * bw + bx) * size;
      if (format === "PF_DXT1") bc1(px, out, at);
      else if (format === "PF_DXT5") {
        bc4(alpha, out, at);
        bc1(px, out, at + 8);
      } else {
        bc4(px.map((p) => p[0]), out, at);
        bc4(px.map((p) => p[1]), out, at + 8);
      }
    }
  }
  return out;
}

function halve(rgba: Uint8Array, w: number, h: number) {
  const nw = Math.max(1, w >> 1);
  const nh = Math.max(1, h >> 1);
  const out = new Uint8Array(nw * nh * 4);
  for (let y = 0; y < nh; y++) {
    for (let x = 0; x < nw; x++) {
      for (let c = 0; c < 4; c++) {
        const at = (dx: number, dy: number) => rgba[(Math.min(y * 2 + dy, h - 1) * w + Math.min(x * 2 + dx, w - 1)) * 4 + c];
        out[(y * nw + x) * 4 + c] = (at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) >> 2;
      }
    }
  }
  return { rgba: out, w: nw, h: nh };
}

export type TextureKind = "color" | "cutout" | "normal" | "mask";

export type Image = { rgba: Uint8Array; width: number; height: number };

export function buildTexture(path: string, image: Image, kind: TextureKind): Buffer {
  const format: Format = kind === "normal" ? "PF_BC5" : kind === "cutout" ? "PF_DXT5" : "PF_DXT1";
  const mips: { data: Buffer; w: number; h: number }[] = [];
  let level = { rgba: image.rgba, w: image.width, h: image.height };
  for (;;) {
    mips.push({ data: compress(level.rgba, level.w, level.h, format), w: level.w, h: level.h });
    if (level.w === 1 && level.h === 1) break;
    level = halve(level.rgba, level.w, level.h);
  }

  const p = new Pack(path);
  const cls = p.engineClass("Texture2D");
  const w = new Writer();
  p.tag(w, "ImportedSize", "StructProperty", 8, "IntPoint");
  w.i32(image.width);
  w.i32(image.height);
  p.boolProp(w, "NeverStream", true);
  if (kind === "normal" || kind === "mask") p.boolProp(w, "SRGB", false);
  if (kind === "normal") p.enumProp(w, "CompressionSettings", "TextureCompressionSettings", "TC_Normalmap");
  if (kind === "mask") p.enumProp(w, "CompressionSettings", "TextureCompressionSettings", "TC_Masks");
  p.fname(w, "None");
  w.i32(0); // no UObject GUID
  w.u16(1); // UTexture strip flags
  w.u16(1); // UTexture2D strip flags
  w.i32(1); // bCooked
  p.fname(w, format);
  const skipAt = w.offset;
  w.i32(0);
  w.i32(image.width);
  w.i32(image.height);
  w.i32(1); // NumSlices
  w.fstring(format);
  w.i32(0); // FirstMipToSerialize
  w.i32(mips.length);
  const bulkAt: number[] = [];
  for (const m of mips) {
    w.i32(1); // bCooked
    w.i32(0x40); // BULKDATA_ForceInlinePayload
    w.i32(m.data.length);
    w.i32(m.data.length);
    bulkAt.push(w.offset);
    w.i64(0n);
    w.bytes(m.data);
    w.i32(m.w);
    w.i32(m.h);
  }
  const end = w.offset;
  p.fname(w, "None");
  const out = p.finish(cls, w, 404);
  const start = parseUasset(out).exports[0].serialOffset;
  out.writeInt32LE(start + end, start + skipAt);
  for (const at of bulkAt) out.writeBigInt64LE(BigInt(start + at + 8), start + at);
  return out;
}

// --------------------------------------------------------------------------- material

export type InstanceParams = {
  scalars: [string, number][];
  textures: [param: string, asset: string][];
  vector?: [name: string, value: [number, number, number, number]];
};

/** A material instance of a stock `parent`, its textures from this mod's folder. */
export function buildInstance(name: string, parent: { path: string; className: "Material" | "MaterialInstanceConstant" }, params: InstanceParams): Buffer {
  const p = new Pack(`${FOLDER}/${name}`);
  const cls = p.engineClass("MaterialInstanceConstant");
  const w = new Writer();
  p.objectProp(w, "Parent", p.asset(parent.path, "/Script/Engine", parent.className));
  const guid = (inner: Writer) => {
    p.tag(inner, "ExpressionGUID", "StructProperty", 16, "Guid");
    inner.bytes(Buffer.alloc(16));
  };
  const named = (inner: Writer, param: string) => {
    p.tag(inner, "ParameterName", "NameProperty", 8);
    p.fname(inner, param);
  };
  p.structArray(w, "ScalarParameterValues", params.scalars.map(([param, value]) => (inner: Writer) => {
    named(inner, param);
    p.floatProp(inner, "ParameterValue", value);
    guid(inner);
  }));
  p.structArray(w, "TextureParameterValues", params.textures.map(([param, asset]) => (inner: Writer) => {
    named(inner, param);
    p.objectProp(inner, "ParameterValue", p.asset(`${FOLDER}/${asset}`, "/Script/Engine", "Texture2D"));
    guid(inner);
  }));
  if (params.vector) {
    const [param, value] = params.vector;
    p.structArray(w, "VectorParameterValues", [(inner: Writer) => {
      named(inner, param);
      p.tag(inner, "ParameterValue", "StructProperty", 16, "LinearColor");
      for (const v of value) inner.f32(v);
      guid(inner);
    }]);
  }
  p.fname(w, "None");
  w.i32(0); // no UObject GUID
  return p.finish(cls, w, 404);
}

function buildBookMaterial(tier: (typeof BOOK_TIERS)[number]): Buffer {
  const names = bookAssetNames(tier);
  return buildInstance(names.material, { path: MASTER, className: "MaterialInstanceConstant" }, {
    scalars: [["Metalness - Min", 0], ["Metalness - Max", 1], ["Rougness - Min", 0], ["Rougness - Max", 1]],
    textures: ["Albedo Map", "Normal Map", "Material Map", "Emissive Map"].map((param, i) => [param, names.textures[i]]),
    vector: ["Emissive - Color and Intensity", [1, 1, 1, GLOW[tier]]],
  });
}

// --------------------------------------------------------------------------- rigs

type Quat = [number, number, number, number];
type Vec = [number, number, number];
export type Bone = { name: string; parent: number; rot: Quat; pos: Vec };

const qmul = (a: Quat, b: Quat): Quat => [
  a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
  a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
  a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
  a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
];
const conj = (q: Quat): Quat => [-q[0], -q[1], -q[2], q[3]];
const qrot = (q: Quat, v: number[]): Vec => {
  const r = qmul(qmul(q, [v[0], v[1], v[2], 0]), conj(q));
  return [r[0], r[1], r[2]];
};
const add = (a: number[], b: number[]): Vec => [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
const axisAngle = (axis: Vec, degrees: number): Quat => {
  const h = (degrees * Math.PI) / 360;
  return [axis[0] * Math.sin(h), axis[1] * Math.sin(h), axis[2] * Math.sin(h), Math.cos(h)];
};
/** A child's transform in its parent's space, given both in component space. */
const under = (parent: { rot: Quat; pos: Vec }, world: { rot: Quat; pos: Vec }) => ({
  rot: qmul(conj(parent.rot), world.rot),
  pos: qrot(conj(parent.rot), [world.pos[0] - parent.pos[0], world.pos[1] - parent.pos[1], world.pos[2] - parent.pos[2]]),
});

export function componentSpace(bones: Bone[]): { rot: Quat; pos: Vec }[] {
  const out: { rot: Quat; pos: Vec }[] = [];
  for (const b of bones) {
    const p = out[b.parent];
    out.push(p ? { rot: qmul(p.rot, b.rot), pos: add(p.pos, qrot(p.rot, b.pos)) } : { rot: b.rot, pos: b.pos });
  }
  return out;
}

/** The arm bones of stock's first-person GPS and compass rig, which the survivor's arms follow by name. */
const ARMS: Bone[] = JSON.parse(readFileSync(join(import.meta.dir, "arms.json"), "utf8"));
/** The right wrist at the start of stock's `FPV_Compass_WP_Idle`, in component space. */
const IDLE_WRIST = { rot: [0.447162, -0.73293, 0.133861, -0.494915] as Quat, pos: [-17.5368, 22.929, -14.0977] as Vec };
/** Where the closed book sits at idle: camera forward, right, up in cm, its size, and how it turns. */
const HELD = { forward: 28.5, right: 13.5, up: -6.5, scale: 0.66, spineTurn: -22, lean: 10 };

export type Rigged = { bones: Bone[]; skeleton: string; vertices: BookMesh["vertices"]; indices: number[]; reach: Vec; origin: Vec };

/**
 * Hangs the book's own bones under `hand` of a stock rig, so that at `hand`'s idle pose the book's centre is at
 * `at` turned by `turn` (both in component space). Vertices are moved into the rig's reference pose and re-indexed.
 */
function hang(mesh: BookMesh, rig: Bone[], hand: number, idle: { rot: Quat; pos: Vec }, turn: Quat, at: Vec, scale: number) {
  const local = under(idle, { rot: turn, pos: at });
  const ref = componentSpace(rig)[hand];
  const root = { rot: qmul(ref.rot, local.rot), pos: add(ref.pos, qrot(ref.rot, local.pos)) };
  const place = (p: number[]) => add(root.pos, qrot(root.rot, [p[0] * scale, p[1] * scale, p[2] * scale]));
  const still: Quat = [0, 0, 0, 1];
  const bones: Bone[] = [
    ...rig,
    ...mesh.bones.map((b, i) =>
      i === 0
        ? { name: b.name, parent: hand, ...local }
        : { name: b.name, parent: rig.length, rot: still, pos: [b.pivot[0] * scale, b.pivot[1] * scale, b.pivot[2] * scale] as Vec },
    ),
  ];
  const vertices = mesh.vertices.map((v) => ({ ...v, pos: place(v.pos), normal: qrot(root.rot, v.normal), tangent: qrot(root.rot, v.tangent) }));
  return { bones, vertices, indices: mesh.indices };
}

export function firstPerson(mesh: BookMesh): Rigged {
  // The model faces X; the rig looks down +Y with the right hand at -X.
  const facing = axisAngle([0, 0, 1], 90);
  const turn = qmul(facing, qmul(axisAngle([0, 0, 1], HELD.spineTurn), axisAngle([0, 1, 0], HELD.lean)));
  const hand = ARMS.findIndex((b) => b.name === "r_wrist1");
  return {
    ...hang(mesh, ARMS, hand, IDLE_WRIST, turn, [-HELD.right, HELD.forward, HELD.up], HELD.scale),
    skeleton: "/Game/PrimalEarth/WeaponGPS/GPS_FPV_RIG_Skeleton",
    origin: [0, 20, -14],
    reach: [50, 45, 40],
  };
}

/** Other players and the third-person camera: the book in place of stock's GPS body, on its two bones. */
export function thirdPerson(mesh: BookMesh): Rigged {
  const root: Bone = { name: "d_gps_root_jnt", parent: -1, rot: [0, 0, 0, 1], pos: [0, 0, 0] };
  const offset: Bone = { name: "d_gps_offset_jnt", parent: 0, rot: [0, 0, 0, 1], pos: [0, 0, 0] };
  return {
    ...hang(mesh, [root, offset], 1, { rot: [0, 0, 0, 1], pos: [0, 0, 0] }, [0, 0, 0, 1], [0, -1, 5], 1),
    skeleton: "/Game/PrimalEarth/WeaponGPS/GPS_TPV_RIG_Skeleton",
    origin: [0, -4, 5],
    reach: [14, 24, 18],
  };
}

// --------------------------------------------------------------------------- mesh

export type BookMesh = {
  bones: { name: string; pivot: [number, number, number] }[];
  vertices: { pos: number[]; normal: number[]; tangent: number[]; sign: number; uv: number[]; bone: number }[];
  indices: number[];
};

export function readBookMesh(buf: Buffer): BookMesh {
  if (buf.toString("latin1", 0, 4) !== "BOOK" || buf.readUInt32LE(4) !== 1) throw new Error("not a BOOK v1 mesh");
  let at = 8;
  const u32 = () => (at += 4, buf.readUInt32LE(at - 4));
  const f32 = () => (at += 4, buf.readFloatLE(at - 4));
  const vec = (n: number) => Array.from({ length: n }, f32);
  const bones = Array.from({ length: u32() }, () => {
    const len = buf[at++];
    const name = buf.toString("latin1", at, (at += len));
    return { name, pivot: vec(3) as [number, number, number] };
  });
  const vertices = Array.from({ length: u32() }, () => ({ pos: vec(3), normal: vec(3), tangent: vec(3), sign: f32(), uv: vec(2), bone: buf[at++] }));
  const count = u32();
  const indices = Array.from({ length: count }, () => (at += 2, buf.readUInt16LE(at - 2)));
  return { bones, vertices, indices };
}

function half(v: number): number {
  const f = new Float32Array([v]);
  const x = new Uint32Array(f.buffer)[0];
  const sign = (x >>> 16) & 0x8000;
  const exp = ((x >>> 23) & 0xff) - 127 + 15;
  if (exp <= 0) return sign;
  return sign | Math.min(0x7bff, (exp << 10) + (((x & 0x7fffff) + 0x1000) >>> 13));
}

/** The stock `USkeletalMesh` layout with one level of detail, one section and every vertex on one bone. */
export function buildBookMesh(tier: (typeof BOOK_TIERS)[number], name: string, mesh: Rigged): Buffer {
  const names = bookAssetNames(tier);
  const p = new Pack(`${FOLDER}/${name}`);
  const cls = p.engineClass("SkeletalMesh");
  const material = p.asset(`${FOLDER}/${names.material}`, "/Script/Engine", "MaterialInstanceConstant");
  const w = new Writer();
  p.objectProp(w, "Skeleton", p.asset(mesh.skeleton, "/Script/Engine", "Skeleton"));
  p.structArray(w, "LODInfo", [(lod: Writer) => {
    p.floatProp(lod, "ScreenSize", 1);
    p.floatProp(lod, "LODHysteresis", 0.02);
    p.structArray(lod, "TriangleSortSettings", [() => {}]);
  }]);
  p.fname(w, "None");
  w.i32(0); // no UObject GUID

  const verts = mesh.vertices.length;
  const tris = mesh.indices.length / 3;
  const u16s = (values: number[]) => {
    const b = Buffer.alloc(values.length * 2);
    values.forEach((v, i) => b.writeUInt16LE(v, i * 2));
    return b;
  };
  const all = mesh.bones.map((_, i) => i);
  // The book's own bones come last; its vertices index them through the chunk's bone map.
  const skinned = all.slice(mesh.bones.findIndex((b) => b.name === "d_compass_root_jnt"));
  const strip = () => w.u16(1);

  strip();
  // Bounds hold the book and the arms through every swing, so neither is culled mid-way.
  for (const v of [...mesh.origin, ...mesh.reach, Math.hypot(...mesh.reach)]) w.f32(v);
  w.i32(1);
  w.i32(material);
  w.i32(1); // casts shadow

  w.i32(mesh.bones.length);
  for (const b of mesh.bones) {
    p.fname(w, b.name);
    w.i32(b.parent);
  }
  w.i32(mesh.bones.length);
  for (const b of mesh.bones) for (const v of [...b.rot, ...b.pos, 1, 1, 1]) w.f32(v);
  w.i32(mesh.bones.length);
  mesh.bones.forEach((b, i) => {
    p.fname(w, b.name);
    w.i32(i);
  });

  w.i32(1); // levels of detail
  strip();
  w.i32(1); // sections
  strip();
  w.u16(0); // material
  w.u16(0); // chunk
  w.i32(0); // first index
  w.i32(tris);
  w.u8(0); // triangle sorting
  w.i32(0); // not disabled
  w.u16(0xffff); // no cloth section
  w.u8(0);
  // ARK is left-handed: Blender's counter-clockwise triangles are written the other way round.
  const indices: number[] = [];
  for (let i = 0; i < mesh.indices.length; i += 3) indices.push(mesh.indices[i], mesh.indices[i + 2], mesh.indices[i + 1]);
  w.u8(2);
  w.i32(2);
  w.i32(indices.length);
  w.bytes(u16s(indices));
  w.i32(all.length); // active bones
  w.bytes(u16s(all));
  w.i32(1); // chunks
  strip();
  w.i32(0); // first vertex
  w.i32(skinned.length);
  w.bytes(u16s(skinned));
  w.i32(0); // rigid vertices
  w.i32(verts); // soft vertices
  w.i32(4); // max influences
  w.i32(0); // cloth mapping
  w.i32(0); // cloth vertices
  w.i32(0); // cloth normals
  w.u16(0xffff);
  w.u16(0xffff);
  w.i32(0); // size
  w.i32(verts);
  w.i32(all.length); // required bones
  w.bytes(u16s(all));
  w.i32(verts); // import vertex map
  for (let i = 0; i < verts; i++) w.i32(i);
  w.i32(verts - 1);
  w.i32(1); // UV sets

  strip();
  w.i32(1); // UV sets
  w.i32(0); // half-precision UVs
  w.i32(0); // four bone influences
  for (const v of [1, 1, 1, 0, 0, 0]) w.f32(v);
  const stride = 32;
  w.i32(stride);
  w.i32(verts);
  const data = Buffer.alloc(stride * verts);
  const unit = (v: number) => Math.min(255, Math.max(0, Math.round((v + 1) * 127.5)));
  mesh.vertices.forEach((v, i) => {
    const o = i * stride;
    for (let c = 0; c < 3; c++) {
      data[o + c] = unit(v.tangent[c]);
      data[o + 4 + c] = unit(v.normal[c]);
      data.writeFloatLE(v.pos[c], o + 16 + c * 4);
    }
    data[o + 3] = unit(0);
    data[o + 7] = v.sign > 0 ? 0 : 255; // flipping V flips the bitangent
    data[o + 8] = v.bone;
    data[o + 12] = 255;
    data.writeUInt16LE(half(v.uv[0]), o + 28);
    data.writeUInt16LE(half(v.uv[1]), o + 30);
  });
  w.bytes(data);

  // Adjacency for tessellated materials (PN-AEN, 12 per triangle), which the layout always carries.
  const adjacency: number[] = [];
  for (let i = 0; i < indices.length; i += 3) {
    const [a, b, c] = indices.slice(i, i + 3);
    adjacency.push(a, b, c, a, b, b, c, c, a, a, b, c);
  }
  w.u8(2);
  w.i32(2);
  w.i32(adjacency.length);
  w.bytes(u16s(adjacency));

  w.i32(0); // no clothing assets
  w.i32(4); // texture streaming factor per UV set
  for (const v of [1024, 0, 0, 0]) w.f32(v);
  return p.finish(cls, w, 405);
}

// --------------------------------------------------------------------------- command

export function cookBooks(baked: string, distMod: string): string[] {
  const written: string[] = [];
  const put = (name: string, bytes: Buffer) => {
    writeFileSync(join(distMod, `${name}.uasset`), bytes);
    written.push(`${name}.uasset ${bytes.length} B`);
  };
  for (const tier of BOOK_TIERS) {
    const source = SOURCE_TIER[tier];
    const names = bookAssetNames(tier);
    const kinds: [string, TextureKind][] = [["albedo", "color"], ["normal", "normal"], ["material", "mask"], ["emissive", "color"]];
    kinds.forEach(([map, kind], i) => put(names.textures[i], buildTexture(`${FOLDER}/${names.textures[i]}`, decodePngRgbaCore(readFileSync(join(baked, `${source}_${map}.png`))), kind)));
    put(names.material, buildBookMaterial(tier));
    const book = readBookMesh(readFileSync(join(baked, `${source}.mesh`)));
    put(names.mesh, buildBookMesh(tier, names.mesh, firstPerson(book)));
    put(names.thirdPerson, buildBookMesh(tier, names.thirdPerson, thirdPerson(book)));
  }
  return written;
}

if (import.meta.main) {
  const baked = resolve(process.argv[2] ?? "");
  const mod = resolve(import.meta.dir, "..");
  const icons = { metal: "T_DinoTome_Metal", fab: "T_DinoCodex_Fabricator", tek: "T_DinoGrimoire_Tek" };
  for (const [source, name] of Object.entries(icons)) copyFileSync(join(baked, `${source}_icon.png`), join(mod, "icons", `${name}.png`));
  console.log(cookBooks(baked, join(mod, "dist/999000095")).join("\n"));
}

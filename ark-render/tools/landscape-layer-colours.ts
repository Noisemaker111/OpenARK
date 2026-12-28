// The mean ground colour of each landscape layer, read from the level's own cooked material graph:
// component material instance -> parent instance (its texture and scalar overrides) -> material ->
// `LandscapeLayerBlend` input for the layer -> its `BaseColor` expression. A layer that mixes its
// textures by a mask laid over the whole landscape (the distant mountains) varies from place to place.
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { parseExportProperties, resolveIndex, type ParsedPackage, type PropMap, type UassetExport, type UPropVal } from "../../tools/sim/uasset-props.ts";
import { decodeBgra8, decodeDxt1, decodeDxt5, extractTexture2DFromUasset } from "./gen-map-art.ts";

/** The client loads a package from `SeekFreeContent`, beside `Content`, before `Content` itself. */
export function cooked(content: string, path: string): string {
  const seekFree = join(content, "..", "SeekFreeContent", path);
  return existsSync(seekFree) ? seekFree : join(content, path);
}

export type RGB = [number, number, number];
/** A colour, or one that depends on the landscape quad coordinates it is read at. */
export type Paint = RGB | ((x: number, y: number) => RGB);

export const paintAt = (p: Paint, x: number, y: number): RGB => (typeof p === "function" ? p(x, y) : p);
const combine = (f: (...c: RGB[]) => RGB, ...p: Paint[]): Paint =>
  p.every((v) => typeof v !== "function") ? f(...(p as RGB[])) : (x, y) => f(...p.map((v) => paintAt(v, x, y)));

const obj = (v: UPropVal | undefined) => (v && typeof v === "object" && !Array.isArray(v) ? (v as unknown as PropMap) : undefined);
const list = (v: UPropVal | undefined) => (Array.isArray(v) ? v : []);
/** Read only when the function uses them: many are normals and the like, with no colour to read. */
type Inputs = Map<string, () => Paint | null>;
const toLinear = (c: number) => (c / 255) ** 2.2;
const toByte = (c: number) => 255 * Math.min(1, Math.max(0, c)) ** (1 / 2.2);

export interface TextureMip {
  format: string;
  width: number;
  height: number;
  data: Buffer;
}

/** Bytes per pixel of the cooked formats read here. */
const PIXEL_BYTES: Record<string, number> = { PF_B8G8R8A8: 4, PF_DXT5: 1, PF_DXT1: 0.5 };

/** One mip of a cooked texture export (`UTexture2D` platform data, as `checkCookedTexture` reads it): the top one, or the
 * largest `packed` in the export itself, a small copy that has the texture's mean colour.
 * A `SeekFreeContent` package keeps its pixels in the `Content` package of the same name: bulk flag
 * 0x80, offset from the start of that file (`separate`). */
export function readMip(pkg: ParsedPackage, e: UassetExport, bulkStart: number, separate: () => Buffer, packed = false): TextureMip {
  const buf = pkg.buffer;
  const formats = new Map(Object.keys(PIXEL_BYTES).map((f) => [pkg.names.indexOf(f), f] as const));
  formats.delete(-1);
  const end = e.serialOffset + e.serialSize;
  for (let at = e.serialOffset; at + 40 < end; at++) {
    const format = formats.get(buf.readInt32LE(at));
    if (!format || buf.readInt32LE(at + 4) !== 0) continue;
    let p = at + 8 + (pkg.ue4Version < 405 ? 4 : 8) + 12;
    const chars = buf.readInt32LE(p);
    if (chars !== format.length + 1) continue;
    p += 4 + chars + 4;
    const mips = buf.readInt32LE(p);
    if (mips < 1 || mips > 16) continue;
    p += 4;
    for (let m = 0; m < mips; m++) {
      p += 4; // bCooked
      const flags = buf.readUInt32LE(p);
      const bytes = buf.readInt32LE(p + 8);
      const offset = Number(buf.readBigInt64LE(p + 12));
      p += 20;
      const elsewhere = (flags & 0x80) !== 0;
      const inline = !elsewhere && (flags & 0x21) === 0;
      const at = p;
      if (inline) p += bytes;
      const [width, height] = [buf.readInt32LE(p), buf.readInt32LE(p + 4)];
      p += 8;
      if (packed && !inline) continue;
      const source = elsewhere ? separate() : buf;
      const from = elsewhere ? offset : inline ? at : bulkStart + offset;
      if (bytes !== width * height * PIXEL_BYTES[format]! || from + bytes > source.length) throw new Error(`${e.objectName}: mip of ${bytes} bytes for ${width}x${height}`);
      return { format, width, height, data: source.subarray(from, from + bytes) };
    }
    break;
  }
  throw new Error(`${e.objectName} has no pixels (the dedicated server's files are stripped of them: extract from the client's)`);
}

/** `(material instance, layer name)` -> ground colour (sRGB bytes), `null` when the material draws none. */
export function layerColours(content: string, pkg: ParsedPackage, mip: (e: UassetExport) => TextureMip) {
  const classOf = (e: UassetExport) => resolveIndex(pkg, e.classIndex)?.objectName ?? "";
  const props = (e: UassetExport) => parseExportProperties(pkg, e);
  const refPath = (v: UPropVal | undefined) => String(obj(v)?.packagePath ?? "");
  const target = (v: UPropVal | undefined) => {
    const m = /^export:(\d+):/.exec(String(obj(v)?.$ref ?? ""));
    return m ? pkg.exports[Number(m[1]) - 1] : undefined;
  };

  const decoded = ({ format, width, height, data }: TextureMip) =>
    (format === "PF_DXT1" ? decodeDxt1 : format === "PF_DXT5" ? decodeDxt5 : decodeBgra8)(data, width, height);
  const means = new Map<string, RGB>();
  /** Mean of a texture's pixels, linear: from the small copy packed in the level, or its own file when it is not packed. */
  const mean = (ref: UPropVal | undefined): RGB | null => {
    const e = target(ref);
    const path = String((e ? obj(ref)?.$ref : obj(ref)?.packagePath) ?? "");
    if (!e && !path.startsWith("/Game/")) return null;
    let colour = means.get(path);
    if (!colour) {
      const rgba = e
        ? decoded(readMip(pkg, e, 0, () => Buffer.alloc(0), true))
        : extractTexture2DFromUasset(readFileSync(cooked(content, `${path.slice(6)}.uasset`))).rgba;
      const sum = [0, 0, 0];
      for (let i = 0; i < rgba.length; i += 4) for (let c = 0; c < 3; c++) sum[c] += rgba[i + c]!;
      means.set(path, (colour = sum.map((v) => toLinear(v / (rgba.length / 4))) as RGB));
    }
    return colour;
  };
  /** A mask stretched over the landscape (`LandscapeLayerCoords`), clamped at its edges. */
  const mask = (ref: UPropVal | undefined, scale: number): Paint => {
    const e = target(ref);
    if (!e) throw new Error(`a landscape mask is not packed in ${pkg.filePath}`);
    const { width, height, ...rest } = mip(e);
    const rgba = decoded({ width, height, ...rest });
    const clamp = (v: number, n: number) => Math.min(n - 1, Math.max(0, Math.floor((v / scale) * n)));
    return (x, y) => {
      const at = (clamp(y, height) * width + clamp(x, width)) * 4;
      return [rgba[at]! / 255, rgba[at + 1]! / 255, rgba[at + 2]! / 255];
    };
  };

  /** Walks an instance's parents to its material, nearer overrides winning. */
  const chain = (instance: UassetExport) => {
    const params = new Map<string, UPropVal>();
    let base: UassetExport | undefined;
    let at: UassetExport | undefined = instance;
    while (at && classOf(at) !== "Material") {
      const p = props(at);
      if (classOf(at) === "MaterialInstanceConstant") base ??= at;
      for (const kind of ["TextureParameterValues", "ScalarParameterValues", "VectorParameterValues"]) {
        for (const v of list(p[kind])) {
          const s = obj(v)!;
          const name = String(s.ParameterName);
          if (!params.has(name)) params.set(name, s.ParameterValue!);
        }
      }
      at = target(p.Parent);
    }
    if (!at) throw new Error(`${instance.objectName} leads to no material in ${pkg.filePath}`);
    return { material: at, key: (base ?? at).objectName, params };
  };

  /** What an expression input shows. `inputs` binds the enclosing material function's inputs. */
  const evaluate = (ref: UPropVal | undefined, params: Map<string, UPropVal>, inputs: Inputs): Paint | null => {
    const e = target(obj(ref)?.Expression);
    if (!e) return null;
    const p = props(e);
    const value = params.get(String(p.ParameterName));
    const input = (name: string) => evaluate(p[name], params, inputs);
    const rgb = (v: UPropVal | undefined): RGB => {
      const c = obj(v);
      return c ? [Number(c.R ?? 0), Number(c.G ?? 0), Number(c.B ?? 0)] : [Number(v ?? 0), Number(v ?? 0), Number(v ?? 0)];
    };
    switch (classOf(e).replace("MaterialExpression", "")) {
      case "TextureSample":
      case "TextureSampleParameter2D":
      case "TextureObjectParameter": {
        const uv = target(obj(p.Coordinates)?.Expression);
        if (uv && classOf(uv) === "MaterialExpressionLandscapeLayerCoords") {
          const [ref, scale] = [value ?? p.Texture, Number(props(uv).MappingScale ?? 1)];
          const id = `${String(obj(ref)?.$ref)}/${scale}`;
          return masks.get(id) ?? masks.set(id, mask(ref, scale)).get(id)!;
        }
        return mean(value ?? p.Texture);
      }
      case "ScalarParameter":
      case "VectorParameter":
        return rgb(value ?? p.DefaultValue);
      case "Multiply": {
        const [a, b] = [input("A"), input("B")];
        // A side this cannot read (a world tint from a parameter collection) leaves the other as it is.
        return a && b ? combine((m, n) => [m[0] * n[0], m[1] * n[1], m[2] * n[2]], a, b) : (a ?? b);
      }
      case "Desaturation": {
        const c = input("Input");
        if (!c) return null;
        return combine(
          (v, t) => {
            const grey = 0.3 * v[0] + 0.59 * v[1] + 0.11 * v[2];
            return v.map((n) => n + (grey - n) * t[0]) as RGB;
          },
          c,
          input("Fraction") ?? [1, 1, 1],
        );
      }
      case "LinearInterpolate": {
        const [a, b, alpha] = [input("A"), input("B"), input("Alpha")];
        // Only a mask over the landscape places B; fades by distance or wetness show the near, dry A.
        if (!a || !b || typeof alpha !== "function") return a;
        return combine((m, n, t) => m.map((v, i) => v + (n[i]! - v) * t[0]) as RGB, a, b, alpha);
      }
      case "AppendVector":
        return input("A");
      case "ComponentMask":
        return input("Input");
      case "PlatformSwitch":
        return input("Default");
      case "StaticSwitch":
        return input(p.DefaultValue === true ? "A" : "B");
      case "MakeMaterialAttributes":
        return input("BaseColor");
      case "BreakMaterialAttributes":
        return input("MaterialAttributes");
      case "FunctionInput":
        return inputs.get(String(obj(p.Id)?.Hex))?.() ?? null;
      case "MaterialFunctionCall": {
        const channel = Number(obj(ref)?.OutputIndex ?? 0);
        const args = list(p.FunctionInputs).map((f) => obj(f)!);
        const evaluated = (f: PropMap) => evaluate(f.Input, params, inputs);
        if (refPath(p.MaterialFunction).endsWith("/BreakOutFloat3Components")) {
          const c = evaluated(args[0]!);
          return c && combine((v) => [v[channel]!, v[channel]!, v[channel]!], c);
        }
        const diffuse = args.find((f) => obj(f.Input)!.InputName === "Diffuse");
        if (diffuse) return evaluated(diffuse);
        const fn = target(p.MaterialFunction);
        if (!fn) return null;
        const wanted = obj(obj(list(p.FunctionOutputs)[channel])?.ExpressionOutputId)?.Hex;
        const output = list(props(fn).FunctionExpressions)
          .map((x) => target(x))
          .find((x) => x && classOf(x) === "MaterialExpressionFunctionOutput" && obj(props(x).Id)?.Hex === wanted);
        if (!output) return null;
        const bound: Inputs = new Map(args.map((f) => [String(obj(f.ExpressionInputId)?.Hex), () => evaluated(f)]));
        return evaluate(props(output).A, params, bound);
      }
      default:
        return null;
    }
  };

  const masks = new Map<string, Paint>();
  const blends = pkg.exports.filter((e) => classOf(e) === "MaterialExpressionLandscapeLayerBlend").map((e) => props(e));
  const cache = new Map<string, Paint | null>();
  return (instance: UassetExport, layer: string): Paint | null => {
    const { material, key, params } = chain(instance);
    const id = `${key}:${layer}`;
    let colour = cache.get(id);
    if (colour === undefined) {
      const blend = blends.find((b) => target(b.Material) === material);
      if (!blend) throw new Error(`${material.objectName} has no layer blend in ${pkg.filePath}`);
      const entry = list(blend.Layers).map((l) => obj(l)!).find((l) => l.LayerName === layer);
      const linear = entry ? evaluate(entry.LayerInput, params, new Map()) : null;
      colour = linear === null ? null : combine((c) => c.map(toByte) as RGB, linear);
      if (!colour) console.log(`[terrain] ${key} draws no colour for layer ${layer}: left out of the ground colour`);
      cache.set(id, colour);
    }
    return colour;
  };
}

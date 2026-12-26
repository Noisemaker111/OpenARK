#!/usr/bin/env bun
/**
 * Deterministic Raw-Capture Extractor for OpenARK Client Truth Pack.
 *
 * Reads ONLY real pure-stock ShooterGame.exe RenderDoc captures (.rdc -> .zip.xml + .zip),
 * live engine state (scenes.jsonl), live settings (settings-frames.json), pure-stock log proof
 * (ark-render-pure-stock.log verifying `opt_registry: 0/N enabled`), and GlobalShaderCache
 * shader-name table (shader-names.tsv).
 *
 * Splits captured scenes into:
 *   - Public scenes -> `truth-pack/recordings/stock_ark_client.json` (committed, signed)
 *   - Held-out scenes -> `~/.openark/truth-captures/pure-stock-v1-heldout/heldout_stock.json`
 *     (NEVER committed to git; only its SHA-256 hash & scene count are stored in the signed pack
 *      so builders cannot see held-out poses or expected values).
 *
 * Every single expected value is extracted directly from raw pure-stock capture files.
 * Zero hand-typed expected values, zero self-checks, zero static-only cooked-asset checklists.
 */
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import zlib from "node:zlib";
import { spawnSync } from "node:child_process";

export const DEFAULT_CAPTURE_DIR = path.join(os.homedir(), ".openark", "truth-captures", "pure-stock-v1");
export const DEFAULT_HELDOUT_DIR = path.join(os.homedir(), ".openark", "truth-captures", "pure-stock-v1-heldout");
export const RENDERDOCCMD = path.join(
  os.homedir(),
  ".openark",
  "perf-loop",
  "renderdoc",
  "RenderDoc_1.47_64",
  "renderdoccmd.exe",
);
export const SHADER_NAMES_TSV = path.join(os.homedir(), ".openark", "perf-loop", "shader-names.tsv");

export const HELDOUT_SCENE_NAMES = new Set<string>();

const SCENE_TIME_OF_DAY: Record<string, number> = {
  home: 12.0,
  "home-inventory": 12.0,
  "home-night": 23.5,
  underwater: 12.0,
  jungle: 12.0,
  creatures: 12.0,
  snow: 20.0,
  "big-base": 12.0,
  redwoods: 16.5,
  "sunrise-beach": 6.25,
  "volcano-rim": 14.0,
};

function toPortablePath(p: string): string {
  const home = os.homedir();
  const rel = path.relative(home, p);
  if (rel && !rel.startsWith("..") && !path.isAbsolute(rel)) {
    return `~/${rel.replace(/\\/g, "/")}`;
  }
  return p.replace(/\\/g, "/");
}

function sha256(buf: Buffer | Uint8Array | string): string {
  return crypto.createHash("sha256").update(buf).digest("hex");
}

function sha256File(filePath: string): string {
  const hash = crypto.createHash("sha256");
  const fd = fs.openSync(filePath, "r");
  const buf = Buffer.allocUnsafe(8 * 1024 * 1024);
  try {
    for (;;) {
      const n = fs.readSync(fd, buf, 0, buf.length, null);
      if (n <= 0) break;
      hash.update(n === buf.length ? buf : buf.subarray(0, n));
    }
  } finally {
    fs.closeSync(fd);
  }
  return hash.digest("hex");
}

function fnv1a64(buf: Buffer): string {
  let h = 0xcbf29ce484222325n;
  for (let i = 0; i < buf.length; i++) {
    h = ((h ^ BigInt(buf[i])) * 0x100000001b3n) & 0xffffffffffffffffn;
  }
  return h.toString(16).padStart(16, "0");
}

function openZipIndex(zipPath: string) {
  const fd = fs.openSync(zipPath, "r");
  const stat = fs.fstatSync(fd);
  const tailSize = Math.min(stat.size, 65557);
  const tail = Buffer.alloc(tailSize);
  fs.readSync(fd, tail, 0, tailSize, stat.size - tailSize);
  let eocd = -1;
  for (let i = tailSize - 22; i >= 0; i--) {
    if (tail.readUInt32LE(i) === 0x06054b50) {
      eocd = i;
      break;
    }
  }
  if (eocd < 0) {
    fs.closeSync(fd);
    throw new Error(`Invalid ZIP (no EOCD): ${zipPath}`);
  }
  let cdSize = tail.readUInt32LE(eocd + 12);
  let cdOffset = tail.readUInt32LE(eocd + 16);
  if (cdOffset === 0xffffffff || cdSize === 0xffffffff) {
    let loc = -1;
    for (let i = eocd - 20; i >= 0; i--) {
      if (tail.readUInt32LE(i) === 0x07064b50) {
        loc = i;
        break;
      }
    }
    if (loc < 0) {
      fs.closeSync(fd);
      throw new Error(`Invalid ZIP64 (no locator): ${zipPath}`);
    }
    const z64 = Buffer.alloc(56);
    fs.readSync(fd, z64, 0, 56, Number(tail.readBigUInt64LE(loc + 8)));
    cdSize = Number(z64.readBigUInt64LE(40));
    cdOffset = Number(z64.readBigUInt64LE(48));
  }
  const cd = Buffer.alloc(cdSize);
  fs.readSync(fd, cd, 0, cdSize, cdOffset);
  const entries = new Map<number, { method: number; compSize: number; uncompSize: number; localOff: number }>();
  let pos = 0;
  while (pos + 46 <= cd.length) {
    if (cd.readUInt32LE(pos) !== 0x02014b50) break;
    const method = cd.readUInt16LE(pos + 10);
    let compSize = cd.readUInt32LE(pos + 20);
    let uncompSize = cd.readUInt32LE(pos + 24);
    const nameLen = cd.readUInt16LE(pos + 28);
    const extraLen = cd.readUInt16LE(pos + 30);
    const commentLen = cd.readUInt16LE(pos + 32);
    let localOff = cd.readUInt32LE(pos + 42);
    const name = cd.subarray(pos + 46, pos + 46 + nameLen).toString("utf8");
    if (compSize === 0xffffffff || uncompSize === 0xffffffff || localOff === 0xffffffff) {
      let ep = pos + 46 + nameLen;
      const eend = ep + extraLen;
      while (ep + 4 <= eend) {
        const hdr = cd.readUInt16LE(ep);
        const sz = cd.readUInt16LE(ep + 2);
        ep += 4;
        if (hdr === 0x0001) {
          let p2 = ep;
          if (uncompSize === 0xffffffff) {
            uncompSize = Number(cd.readBigUInt64LE(p2));
            p2 += 8;
          }
          if (compSize === 0xffffffff) {
            compSize = Number(cd.readBigUInt64LE(p2));
            p2 += 8;
          }
          if (localOff === 0xffffffff) {
            localOff = Number(cd.readBigUInt64LE(p2));
            p2 += 8;
          }
        }
        ep += sz;
      }
    }
    if (/^\d+$/.test(name)) {
      entries.set(Number(name), { method, compSize, uncompSize, localOff });
    }
    pos += 46 + nameLen + extraLen + commentLen;
  }
  const readBlob = (idx: number): Buffer => {
    const e = entries.get(idx);
    if (!e) return Buffer.alloc(0);
    const lh = Buffer.alloc(30);
    fs.readSync(fd, lh, 0, 30, e.localOff);
    const nl = lh.readUInt16LE(26);
    const el = lh.readUInt16LE(28);
    const raw = Buffer.alloc(e.compSize);
    fs.readSync(fd, raw, 0, e.compSize, e.localOff + 30 + nl + el);
    return e.method === 0 ? raw : zlib.inflateRawSync(raw);
  };
  return { entries, readBlob, close: () => fs.closeSync(fd) };
}

function decodePngTo64x36(pngPath: string): {
  grid_w: number;
  grid_h: number;
  rgb_b64: string;
  mean_rgb: [number, number, number];
  mean_luma: number;
  luma_std: number;
} | null {
  if (!fs.existsSync(pngPath)) return null;
  const raw = fs.readFileSync(pngPath);
  if (raw.length < 33 || raw.readUInt32BE(0) !== 0x89504e47) return null;
  let w = 0, h = 0, ct = 0;
  const idat: Buffer[] = [];
  for (let off = 8; off + 12 <= raw.length; ) {
    const len = raw.readUInt32BE(off);
    const ty = raw.subarray(off + 4, off + 8).toString("ascii");
    const ds = off + 8, de = ds + len;
    if (de + 4 > raw.length) break;
    if (ty === "IHDR") { w = raw.readUInt32BE(ds); h = raw.readUInt32BE(ds + 4); ct = raw[ds + 9]; }
    else if (ty === "IDAT") idat.push(raw.subarray(ds, de));
    else if (ty === "IEND") break;
    off = de + 4;
  }
  if (w < 64 || h < 36) return null;
  const inf = zlib.inflateSync(Buffer.concat(idat));
  const bpp = ct === 6 ? 4 : ct === 2 ? 3 : 1;
  const stride = w * bpp;
  const prev = new Uint8Array(stride), curr = new Uint8Array(stride);
  const GW = 64, GH = 36;
  const accR = new Float64Array(GW * GH), accG = new Float64Array(GW * GH), accB = new Float64Array(GW * GH);
  const cnt = new Uint32Array(GW * GH);
  const paeth = (a: number, b: number, c: number) => {
    const p = a + b - c, pa = Math.abs(p - a), pb = Math.abs(p - b), pc = Math.abs(p - c);
    return pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
  };
  for (let y = 0; y < h; y++) {
    const rs = y * (stride + 1), ft = inf[rs];
    for (let i = 0; i < stride; i++) {
      const x = inf[rs + 1 + i], a = i >= bpp ? curr[i - bpp] : 0, b = prev[i], c = i >= bpp ? prev[i - bpp] : 0;
      curr[i] = ft === 1 ? (x + a) & 255 : ft === 2 ? (x + b) & 255 : ft === 3 ? (x + ((a + b) >> 1)) & 255 : ft === 4 ? (x + paeth(a, b, c)) & 255 : x;
    }
    const gy = Math.min(GH - 1, Math.floor((y * GH) / h));
    for (let x = 0; x < w; x += 2) {
      const gx = Math.min(GW - 1, Math.floor((x * GW) / w));
      const idx = gy * GW + gx, px = x * bpp;
      accR[idx] += curr[px];
      accG[idx] += bpp >= 3 ? curr[px + 1] : curr[px];
      accB[idx] += bpp >= 3 ? curr[px + 2] : curr[px];
      cnt[idx]++;
    }
    prev.set(curr);
  }
  const rgb = Buffer.allocUnsafe(GW * GH * 3);
  let sumR = 0, sumG = 0, sumB = 0, sumL = 0, sumL2 = 0;
  for (let i = 0; i < GW * GH; i++) {
    const n = cnt[i] || 1;
    const r = Math.round(accR[i] / n), g = Math.round(accG[i] / n), b = Math.round(accB[i] / n);
    rgb[i * 3] = r; rgb[i * 3 + 1] = g; rgb[i * 3 + 2] = b;
    const l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    sumR += r; sumG += g; sumB += b; sumL += l; sumL2 += l * l;
  }
  const N = GW * GH;
  const meanL = sumL / N;
  return {
    grid_w: GW,
    grid_h: GH,
    rgb_b64: rgb.toString("base64"),
    mean_rgb: [round4(sumR / N), round4(sumG / N), round4(sumB / N)],
    mean_luma: round4(meanL),
    luma_std: round4(Math.sqrt(Math.max(0, sumL2 / N - meanL * meanL))),
  };
}

function readPngDims(pngPath: string): [number, number] | null {
  if (!fs.existsSync(pngPath)) return null;
  const fd = fs.openSync(pngPath, "r");
  const hdr = Buffer.alloc(24);
  try {
    fs.readSync(fd, hdr, 0, 24, 0);
  } finally {
    fs.closeSync(fd);
  }
  if (hdr.readUInt32BE(0) !== 0x89504e47) return null;
  return [hdr.readUInt32BE(16), hdr.readUInt32BE(20)];
}

function loadShaderNames(tsvPath: string): Map<string, string> {
  const m = new Map<string, string>();
  if (!fs.existsSync(tsvPath)) return m;
  for (const line of fs.readFileSync(tsvPath, "utf8").split(/\r?\n/)) {
    const tab = line.indexOf("\t");
    if (tab > 0) m.set(line.slice(0, tab).toLowerCase(), line.slice(tab + 1));
  }
  return m;
}

function round4(n: number): number {
  return Number.isFinite(n) ? Number(n.toFixed(4)) : 0;
}

function readF32(buf: Buffer | undefined, idx: number): number {
  if (!buf || (idx + 1) * 4 > buf.length) return NaN;
  return buf.readFloatLE(idx * 4);
}

function readF32Vec(buf: Buffer | undefined, start: number, count: number): number[] {
  const out: number[] = [];
  for (let i = 0; i < count; i++) out.push(round4(readF32(buf, start + i)));
  return out;
}

interface Tex2DDesc {
  w: number;
  h: number;
  fmt: string;
  arraySize: number;
}

export interface ExtractedScene {
  name: string;
  time_of_day: number;
  raw_capture: {
    rdc_file: string;
    rdc_bytes: number;
    rdc_sha256: string;
    xml_file: string;
    xml_bytes: number;
    xml_sha256: string;
    png_file: string | null;
    png_dims: [number, number] | null;
    png_sha256: string | null;
  };
  pixel_ref: {
    grid_w: number;
    grid_h: number;
    rgb_b64: string;
    mean_rgb: [number, number, number];
    mean_luma: number;
    luma_std: number;
  } | null;
  engine_state: {
    map: string;
    location_ue: [number, number, number];
    rotation_pyr: [number, number, number];
    movement_mode: number;
    hud_visible: boolean;
    hub_visible: boolean;
    player_hud_visible: boolean;
    slot_list_visible: boolean;
    equipped_weapon: string;
    own_inventory_items: number;
  };
  render_targets: {
    resolution: [number, number];
    gbuffer_mrt_count: number;
    gbuffer_formats: string[];
    scene_depth_format: string;
    shadow_map_size: number;
    shadow_map_format: string;
    shadow_cascade_passes: number;
    hzb_target: { width: number; height: number; format: string } | null;
    ssao_target: { width: number; height: number; format: string } | null;
    hdr_post_format: string | null;
    output_format: string | null;
  };
  passes: {
    total_chunks: number;
    total_draws: number;
    instanced_draws: number;
    indirect_draws: number;
    compute_dispatches: number;
    unique_shaders: number;
    depth_prepass_draws: number;
    base_pass_draws: number;
    base_pass_triangles: number;
    shadow_depth_draws: number;
    shadow_depth_triangles: number;
    shader_invocations: Record<string, number>;
  };
  cbuffers: {
    view_world_pos_ue: [number, number, number] | null;
    fov_horiz_deg: number | null;
    fov_vert_deg: number | null;
    sun_radiance_rgb: [number, number, number] | null;
    sun_dir_ue: [number, number, number] | null;
    sky_sh_r: number[] | null;
    sky_sh_g: number[] | null;
    sky_sh_b: number[] | null;
    tonemap_sat: number | null;
    tonemap_film_cm2: number | null;
    tonemap_film_cm0_cd2_cm1_ch3: number[] | null;
    tonemap_film_ch1_ch2: number[] | null;
    tonemap_bloom_rgb: number[] | null;
    tonemap_vignette: number | null;
    tonemap_dirt: number | null;
    tonemap_exposure: number | null;
  };
}

function getId(s: string, name: string): string {
  const m = new RegExp(`<ResourceId[^>]*name="${name}"[^>]*>(\\d+)<`).exec(s);
  return m ? m[1] : "";
}

function getNum(s: string, name: string): number {
  const m = new RegExp(`name="${name}"[^>]*>(-?\\d+)<`).exec(s);
  return m ? Number(m[1]) : 0;
}

function getStr(s: string, name: string): string {
  const m = new RegExp(`name="${name}"[^>]*string="([^"]+)"`).exec(s);
  return m ? m[1] : "";
}

function extractOneScene(
  dir: string,
  sceneName: string,
  stateRow: any,
  shaderNames: Map<string, string>,
): ExtractedScene {
  const rdcPath = path.join(dir, `${sceneName}.rdc`);
  const xmlPath = path.join(dir, `${sceneName}.zip.xml`);
  const zipPath = path.join(dir, `${sceneName}.zip`);
  const rdcPngPath = path.join(dir, `${sceneName}-rdc.png`);
  const framesPngPath = path.join(dir, `${sceneName}-frames.png`);

  if (!fs.existsSync(rdcPath)) throw new Error(`Missing raw .rdc capture: ${rdcPath}`);
  if (!fs.existsSync(rdcPngPath) && fs.existsSync(RENDERDOCCMD)) {
    const th = spawnSync(RENDERDOCCMD, ["thumb", "-o", rdcPngPath, rdcPath], {
      encoding: "utf8",
      timeout: 60_000,
      windowsHide: true,
    });
    if (th.status !== 0) {
      try { fs.rmSync(rdcPngPath, { force: true }); } catch {}
    }
  }
  // Prefer the .rdc's own embedded 1920x1080 presented backbuffer so pixel_ref and View/cbuffers
  // are guaranteed to come from the exact same D3D11 frame (zero mid-fall / 1-2s screenshot desync).
  const pngPath = fs.existsSync(rdcPngPath) ? rdcPngPath : framesPngPath;
  const pngFileName = fs.existsSync(rdcPngPath) ? `${sceneName}-rdc.png` : fs.existsSync(framesPngPath) ? `${sceneName}-frames.png` : null;
  if (!fs.existsSync(xmlPath) || !fs.existsSync(zipPath)) {
    if (!fs.existsSync(RENDERDOCCMD)) throw new Error(`Missing renderdoccmd.exe at ${RENDERDOCCMD}`);
    console.error(`Unpacking ${sceneName}.rdc -> ${sceneName}.zip.xml ...`);
    const conv = spawnSync(RENDERDOCCMD, ["convert", "-f", rdcPath, "-o", xmlPath, "-c", "zip.xml"], {
      encoding: "utf8",
      timeout: 600_000,
      windowsHide: true,
    });
    if (conv.status !== 0 || !fs.existsSync(xmlPath)) {
      throw new Error(`renderdoccmd convert failed for ${sceneName}: ${conv.stderr || conv.stdout}`);
    }
  }

  const z = openZipIndex(zipPath);
  const xml = fs.readFileSync(xmlPath, "utf8");
  const chunks = xml.split("</chunk>");

  const tex2d = new Map<string, Tex2DDesc>();
  const rtvToTex = new Map<string, string>();
  const dsvToTex = new Map<string, string>();
  const psName = new Map<string, string>();
  const vsName = new Map<string, string>();
  const csName = new Map<string, string>();
  const bufData = new Map<string, Buffer>();
  const shaderIds = new Set<string>();

  let curRtvs: string[] = [];
  let curDsv = "";
  let curPs = "";
  let curCs = "";
  const curPsCbs = new Map<number, string>();

  let totalChunks = 0;
  let totalDraws = 0;
  let instancedDraws = 0;
  let indirectDraws = 0;
  let computeDispatches = 0;

  let depthPrepassDraws = 0;
  let basePassDraws = 0;
  let basePassTriangles = 0;
  let shadowDepthDraws = 0;
  let shadowDepthTriangles = 0;
  let shadowCascadePasses = 0;
  let inShadowDepthPass = false;

  let gbufferFormats: string[] = [];
  let sceneDepthFormat = "";
  let shadowMapSize = 0;
  let shadowMapFormat = "";
  let resolution: [number, number] = [0, 0];
  let hzbTarget: { width: number; height: number; format: string } | null = null;
  let ssaoTarget: { width: number; height: number; format: string } | null = null;
  let hdrPostFormat: string | null = null;
  let outputFormat: string | null = null;

  const shaderInv: Record<string, number> = {
    hzb_build: 0,
    gpu_particles: 0,
    shadow_projection: 0,
    distance_field_shadows: 0,
    tiled_deferred_light: 0,
    deferred_directional_light: 0,
    skylight_diffuse: 0,
    ssao: 0,
    ssr: 0,
    reflection_capture: 0,
    subsurface_scattering: 0,
    truesky_clouds: 0,
    translucent_distortion: 0,
    light_shafts: 0,
    bokeh_dof: 0,
    motion_blur: 0,
    eye_adaptation: 0,
    bloom: 0,
    lens_flare: 0,
    lut_blender: 0,
    tonemap: 0,
    temporal_aa: 0,
    slate_ui: 0,
  };

  let viewCb: Buffer | undefined;
  let deferredLightCb1: Buffer | undefined;
  let tonemapCb0: Buffer | undefined;
  let tonemapCb1: Buffer | undefined;

  for (const c of chunks) {
    const nm = /<chunk[^>]*name="([^"]+)"/.exec(c)?.[1];
    if (!nm) continue;
    totalChunks++;

    if (nm.startsWith("ID3D11Device::CreateTexture2D")) {
      const id = getId(c, "pTexture") || getId(c, "pTexture2D");
      tex2d.set(id, {
        w: getNum(c, "Width"),
        h: getNum(c, "Height"),
        fmt: getStr(c, "Format"),
        arraySize: Math.max(1, getNum(c, "ArraySize")),
      });
    } else if (nm === "ID3D11Device::CreateRenderTargetView") {
      rtvToTex.set(getId(c, "pView"), getId(c, "pResource"));
    } else if (nm === "ID3D11Device::CreateDepthStencilView") {
      dsvToTex.set(getId(c, "pView"), getId(c, "pResource"));
    } else if (
      nm === "ID3D11Device::CreatePixelShader" ||
      nm === "ID3D11Device::CreateVertexShader" ||
      nm === "ID3D11Device::CreateComputeShader" ||
      nm === "ID3D11Device::CreateGeometryShader" ||
      nm === "ID3D11Device::CreateHullShader" ||
      nm === "ID3D11Device::CreateDomainShader"
    ) {
      const id = getId(c, "pShader");
      shaderIds.add(id);
      const bm = /<buffer name="pShaderBytecode"[^>]*>(\d+)</.exec(c);
      if (bm) {
        const hash = fnv1a64(z.readBlob(Number(bm[1])));
        const sname = shaderNames.get(hash) ?? hash;
        if (nm.includes("Pixel")) psName.set(id, sname);
        else if (nm.includes("Vertex")) vsName.set(id, sname);
        else if (nm.includes("Compute")) csName.set(id, sname);
      }
    } else if (nm === "ID3D11Device::CreateBuffer") {
      const id = getId(c, "pBuffer");
      const bm = /<buffer name="InitialData"[^>]*>(\d+)</.exec(c);
      if (bm) bufData.set(id, z.readBlob(Number(bm[1])));
    } else if (nm === "Internal::Initial Contents") {
      const id = getId(c, "id");
      const bm = /<buffer name="Contents"[^>]*>(\d+)</.exec(c);
      if (id && bm) bufData.set(id, z.readBlob(Number(bm[1])));
    } else if (
      nm === "ID3D11DeviceContext::UpdateSubresource" ||
      nm === "ID3D11DeviceContext::UpdateSubresource1"
    ) {
      const id = getId(c, "pDstResource");
      const bm = /<buffer name="Contents"[^>]*>(\d+)</.exec(c);
      if (bm) bufData.set(id, z.readBlob(Number(bm[1])));
    } else if (nm === "ID3D11DeviceContext::Unmap") {
      const id = getId(c, "pResource");
      const bm = /<buffer name="MapWrittenData"[^>]*>(\d+)</.exec(c);
      if (bm) bufData.set(id, z.readBlob(Number(bm[1])));
    } else if (nm === "ID3D11DeviceContext::PSSetShader") {
      curPs = getId(c, "pShader");
    } else if (nm === "ID3D11DeviceContext::CSSetShader") {
      curCs = getId(c, "pShader");
    } else if (
      nm === "ID3D11DeviceContext::PSSetConstantBuffers" ||
      nm === "ID3D11DeviceContext::PSSetConstantBuffers1"
    ) {
      const start = getNum(c, "StartSlot");
      const arrM = /<array name="ppConstantBuffers"[^>]*>([\s\S]*?)<\/array>/.exec(c);
      if (arrM) {
        [...arrM[1].matchAll(/<ResourceId[^>]*>(\d+)</g)].forEach((m, i) => curPsCbs.set(start + i, m[1]));
      }
    } else if (
      nm === "ID3D11DeviceContext::OMSetRenderTargets" ||
      nm === "ID3D11DeviceContext::OMSetRenderTargetsAndUnorderedAccessViews"
    ) {
      const arrM = /<array name="ppRenderTargetViews"[^>]*>([\s\S]*?)<\/array>/.exec(c);
      curRtvs = arrM ? [...arrM[1].matchAll(/<ResourceId[^>]*>(\d+)</g)].map((m) => m[1]) : [];
      curDsv = getId(c, "pDepthStencilView");
      inShadowDepthPass = false;
    } else if (nm === "ID3D11DeviceContext::Dispatch" || nm === "ID3D11DeviceContext::DispatchIndirect") {
      computeDispatches++;
      const s = csName.get(curCs) ?? "";
      if (/TDistanceFieldShadowingCS/.test(s)) shaderInv.distance_field_shadows++;
      else if (/FClearTilesCS|FTiledDeferredLightData/.test(s)) shaderInv.tiled_deferred_light++;
      else if (/FReflectionCaptureData/.test(s)) shaderInv.reflection_capture++;
      else if (/FPostProcessHistogramCS/.test(s)) shaderInv.eye_adaptation++;
    } else if (nm.startsWith("ID3D11DeviceContext::Draw")) {
      totalDraws++;
      if (nm.includes("Instanced")) instancedDraws++;
      if (nm.includes("Indirect")) indirectDraws++;

      const idxCount =
        getNum(c, "IndexCount") ||
        getNum(c, "IndexCountPerInstance") ||
        getNum(c, "VertexCount") ||
        getNum(c, "VertexCountPerInstance");
      const instCount = nm.includes("Instanced") ? Math.max(1, getNum(c, "InstanceCount")) : 1;
      const tris = Math.floor(idxCount / 3) * instCount;

      const rtvDescs = curRtvs.map((r) => tex2d.get(rtvToTex.get(r) ?? "")).filter(Boolean) as Tex2DDesc[];
      const dsvDesc = tex2d.get(dsvToTex.get(curDsv) ?? "");
      const ps = psName.get(curPs) ?? "";

      if (rtvDescs.length >= 5 && dsvDesc && rtvDescs[0].w >= 1280) {
        basePassDraws++;
        basePassTriangles += tris;
        if (gbufferFormats.length === 0) {
          resolution = [rtvDescs[0].w, rtvDescs[0].h];
          gbufferFormats = rtvDescs.map((d) => d.fmt);
          sceneDepthFormat = dsvDesc.fmt;
        }
      } else if (rtvDescs.length === 0 && dsvDesc) {
        if (dsvDesc.w === dsvDesc.h && dsvDesc.w >= 1024) {
          // Only count main-world CSM shadow cascades (before tonemap; excludes post-tonemap inventory 3D preview shadows)
          if (shaderInv.tonemap === 0) {
            shadowDepthDraws++;
            shadowDepthTriangles += tris;
            if (!inShadowDepthPass) {
              inShadowDepthPass = true;
              shadowCascadePasses++;
            }
            if (!shadowMapSize) {
              shadowMapSize = dsvDesc.w;
              shadowMapFormat = dsvDesc.fmt;
            }
          }
        } else if (dsvDesc.w >= 1280) {
          depthPrepassDraws++;
          if (!sceneDepthFormat) sceneDepthFormat = dsvDesc.fmt;
        }
      }

      if (
        rtvDescs.length >= 1 &&
        rtvDescs[0].fmt === "DXGI_FORMAT_R16G16B16A16_FLOAT" &&
        ((rtvDescs[0].w === 962 && rtvDescs[0].h === 542) || (rtvDescs[0].w === 481 && rtvDescs[0].h === 271))
      ) {
        shaderInv.truesky_clouds++;
      }

      if (/THZBBuildPS/.test(ps)) {
        shaderInv.hzb_build++;
        if (!hzbTarget && rtvDescs[0]) hzbTarget = { width: rtvDescs[0].w, height: rtvDescs[0].h, format: rtvDescs[0].fmt };
      }
      if (/TParticleSimulationPS|FParticleInjectionPS/.test(ps)) shaderInv.gpu_particles++;
      if (/FShadowProjectionPS/.test(ps)) shaderInv.shadow_projection++;
      if (/TDistanceFieldShadowingUpsamplePS/.test(ps)) shaderInv.distance_field_shadows++;
      if (/TDeferredLightPS|efalsefalsefalsefalse/.test(ps)) {
        shaderInv.deferred_directional_light++;
        if (rtvDescs[0] && rtvDescs[0].w >= 1280) {
          const cb1 = bufData.get(curPsCbs.get(1) ?? "");
          if (!deferredLightCb1 && cb1 && cb1.length === 96) {
            const dx = readF32(cb1, 8), dy = readF32(cb1, 9), dz = readF32(cb1, 10);
            const mag = Math.hypot(dx, dy, dz);
            if (mag > 0.9 && mag < 1.1) deferredLightCb1 = cb1;
          }
          const cb0 = bufData.get(curPsCbs.get(0) ?? "");
          if (!viewCb && cb0 && cb0.length === 4096) {
            const m00 = readF32(cb0, 64);
            if (m00 > 0.1 && m00 < 5.0) viewCb = cb0;
          }
        }
      }
      if (/TDynamicSkyLightDiffusePS/.test(ps)) {
        shaderInv.skylight_diffuse++;
        if (rtvDescs[0] && rtvDescs[0].w >= 1280) {
          const cb0 = bufData.get(curPsCbs.get(0) ?? "");
          if (!viewCb && cb0 && cb0.length === 4096) {
            const m00 = readF32(cb0, 64);
            if (m00 > 0.1 && m00 < 5.0) viewCb = cb0;
          }
        }
      }
      if (/FPostProcessAmbientOcclusionPS/.test(ps)) {
        shaderInv.ssao++;
        if (!ssaoTarget && rtvDescs[0]) ssaoTarget = { width: rtvDescs[0].w, height: rtvDescs[0].h, format: rtvDescs[0].fmt };
      }
      if (/FPostProcessScreenSpaceReflectionsPS/.test(ps)) shaderInv.ssr++;
      if (/TPostProcessSubsurfacePS|FPostProcessSubsurfaceSetupPS/.test(ps)) shaderInv.subsurface_scattering++;
      if (/FDistortionApplyScreenPS/.test(ps)) shaderInv.translucent_distortion++;
      if (/DownsampleLightShafts|BlurLightShafts|ApplyLightShafts/.test(ps)) shaderInv.light_shafts++;
      if (/FPostProcessBokehDOFRecombinePS/.test(ps)) shaderInv.bokeh_dof++;
      if (/FPostProcessMotionBlur/.test(ps)) shaderInv.motion_blur++;
      if (/FPostProcessEyeAdaptationPS|FPostProcessHistogramReducePS/.test(ps)) shaderInv.eye_adaptation++;
      if (/FPostProcessBloomSetupPS|TFilterPS320|TFilterPS321/.test(ps)) {
        shaderInv.bloom++;
        if (!hdrPostFormat && rtvDescs[0]) hdrPostFormat = rtvDescs[0].fmt;
      }
      if (/FPostProcessLensFlaresPS|FPostProcessLensBlurPS/.test(ps)) shaderInv.lens_flare++;
      if (/FLUTBlenderPS/.test(ps)) shaderInv.lut_blender++;
      if (/FPostProcessTonemapPS/.test(ps)) {
        shaderInv.tonemap++;
        if (rtvDescs[0] && rtvDescs[0].w >= 1280) {
          const cb0 = bufData.get(curPsCbs.get(0) ?? "");
          const cb1 = bufData.get(curPsCbs.get(1) ?? "");
          if (!tonemapCb0 && cb0 && cb0.length >= 512) tonemapCb0 = cb0;
          if (!tonemapCb1 && cb1 && cb1.length >= 16) tonemapCb1 = cb1;
          if (!outputFormat) outputFormat = rtvDescs[0].fmt;
        }
      }
      if (/FPostProcessAntiAliasingPS/.test(ps)) shaderInv.temporal_aa++;
      if (/TSlateElementPS|FSimpleElement/.test(ps)) {
        shaderInv.slate_ui++;
        if (rtvDescs[0] && rtvDescs[0].w >= 1280) outputFormat = rtvDescs[0].fmt;
      }

      if (
        !deferredLightCb1 &&
        rtvDescs.length === 1 &&
        rtvDescs[0].fmt === "DXGI_FORMAT_R16G16B16A16_FLOAT" &&
        rtvDescs[0].w >= 1280 &&
        idxCount <= 6
      ) {
        const cb0 = bufData.get(curPsCbs.get(0) ?? "");
        const cb1 = bufData.get(curPsCbs.get(1) ?? "");
        if (cb0 && cb0.length === 4096 && cb1 && cb1.length === 96) {
          const dx = readF32(cb1, 8), dy = readF32(cb1, 9), dz = readF32(cb1, 10);
          const mag = Math.hypot(dx, dy, dz);
          if (mag > 0.95 && mag < 1.05) {
            deferredLightCb1 = cb1;
            shaderInv.deferred_directional_light++;
            if (!viewCb) viewCb = cb0;
          }
        }
      }
    }
  }
  z.close();

  let viewWorldPosUe: [number, number, number] | null = null;
  let fovHorizDeg: number | null = null;
  let fovVertDeg: number | null = null;
  let skyShR: number[] | null = null;
  let skyShG: number[] | null = null;
  let skyShB: number[] | null = null;
  if (viewCb && viewCb.length >= 4096) {
    viewWorldPosUe = [round4(readF32(viewCb, 124)), round4(readF32(viewCb, 125)), round4(readF32(viewCb, 126))];
    const m00 = readF32(viewCb, 64);
    const m11 = readF32(viewCb, 69);
    if (m00 > 0.1 && m00 < 5.0 && m11 > 0.1 && m11 < 5.0) {
      fovHorizDeg = round4((2 * Math.atan(1 / m00) * 180) / Math.PI);
      fovVertDeg = round4((2 * Math.atan(1 / m11) * 180) / Math.PI);
    }
    skyShR = readF32Vec(viewCb, 460, 4);
    skyShG = readF32Vec(viewCb, 464, 4);
    skyShB = readF32Vec(viewCb, 468, 4);
  }

  const sunRadianceRgb: [number, number, number] | null = deferredLightCb1
    ? [round4(readF32(deferredLightCb1, 4)), round4(readF32(deferredLightCb1, 5)), round4(readF32(deferredLightCb1, 6))]
    : null;
  const sunDirUe: [number, number, number] | null = deferredLightCb1
    ? [round4(readF32(deferredLightCb1, 8)), round4(readF32(deferredLightCb1, 9)), round4(readF32(deferredLightCb1, 10))]
    : null;

  const tonemapSat = tonemapCb0 ? round4(readF32(tonemapCb0, 76) - readF32(tonemapCb0, 77)) : null;
  const tonemapFilmCm2 = tonemapCb0 ? round4(readF32(tonemapCb0, 87)) : null;
  const tonemapFilm4 = tonemapCb0 ? readF32Vec(tonemapCb0, 88, 4) : null;
  // cb0[23] (f[92..94] = [0.75, 0.166, 0.0833]) in FPostProcessTonemapPS holds recycled FXAA 3.11 constants,
  // not ColorCurve_Ch1_Ch2 (stock uses the 3D LUT from FLUTBlenderPS); keep null rather than mislabeling FXAA.
  const tonemapFilm2: number[] | null = null;
  const tonemapBloomRgb = tonemapCb0 ? readF32Vec(tonemapCb0, 112, 3) : null;
  const tonemapVignette = tonemapCb0 ? round4(readF32(tonemapCb0, 123)) : null;
  const tonemapDirt = tonemapCb1 ? round4(readF32(tonemapCb1, 0)) : null;
  const tonemapExposure = tonemapCb1 ? round4(readF32(tonemapCb1, 3)) : null;

  const st = stateRow?.state?.state ?? {};
  const loc = Array.isArray(st.location) && st.location.length >= 3 ? st.location : [0, 0, 0];
  const rot = Array.isArray(st.rotation) && st.rotation.length >= 3 ? st.rotation : [0, 0, 0];

  return {
    name: sceneName,
    time_of_day: SCENE_TIME_OF_DAY[sceneName] ?? 12.0,
    raw_capture: {
      rdc_file: `${sceneName}.rdc`,
      rdc_bytes: fs.statSync(rdcPath).size,
      rdc_sha256: sha256File(rdcPath),
      xml_file: `${sceneName}.zip.xml`,
      xml_bytes: fs.statSync(xmlPath).size,
      xml_sha256: sha256File(xmlPath),
      png_file: pngFileName,
      png_dims: readPngDims(pngPath),
      png_sha256: pngFileName ? sha256File(pngPath) : null,
    },
    pixel_ref: decodePngTo64x36(pngPath),
    engine_state: {
      map: String(st.map ?? "theisland"),
      location_ue: [round4(loc[0]), round4(loc[1]), round4(loc[2])],
      rotation_pyr: [round4(rot[0]), round4(rot[1]), round4(rot[2])],
      movement_mode: Number(st.movement_mode ?? 0),
      hud_visible: Boolean(st.hud_visible),
      hub_visible: Boolean(st.hud?.hub_visible),
      player_hud_visible: Boolean(st.hud?.player_hud_visible),
      slot_list_visible: Boolean(st.hud?.slot_list_visible),
      equipped_weapon: String(st.equipped_weapon ?? ""),
      own_inventory_items: Number(st.own_inventory_items ?? 0),
    },
    render_targets: {
      resolution,
      gbuffer_mrt_count: gbufferFormats.length,
      gbuffer_formats: gbufferFormats,
      scene_depth_format: sceneDepthFormat,
      shadow_map_size: shadowMapSize,
      shadow_map_format: shadowMapFormat,
      shadow_cascade_passes: shadowCascadePasses,
      hzb_target: hzbTarget,
      ssao_target: ssaoTarget,
      hdr_post_format: hdrPostFormat,
      output_format: outputFormat,
    },
    passes: {
      total_chunks: totalChunks,
      total_draws: totalDraws,
      instanced_draws: instancedDraws,
      indirect_draws: indirectDraws,
      compute_dispatches: computeDispatches,
      unique_shaders: shaderIds.size,
      depth_prepass_draws: depthPrepassDraws,
      base_pass_draws: basePassDraws,
      base_pass_triangles: basePassTriangles,
      shadow_depth_draws: shadowDepthDraws,
      shadow_depth_triangles: shadowDepthTriangles,
      shader_invocations: shaderInv,
    },
    cbuffers: {
      view_world_pos_ue: viewWorldPosUe,
      fov_horiz_deg: fovHorizDeg,
      fov_vert_deg: fovVertDeg,
      sun_radiance_rgb: sunRadianceRgb,
      sun_dir_ue: sunDirUe,
      sky_sh_r: skyShR,
      sky_sh_g: skyShG,
      sky_sh_b: skyShB,
      tonemap_sat: tonemapSat,
      tonemap_film_cm2: tonemapFilmCm2,
      tonemap_film_cm0_cd2_cm1_ch3: tonemapFilm4,
      tonemap_film_ch1_ch2: tonemapFilm2,
      tonemap_bloom_rgb: tonemapBloomRgb,
      tonemap_vignette: tonemapVignette,
      tonemap_dirt: tonemapDirt,
      tonemap_exposure: tonemapExposure,
    },
  };
}

export function extractStockTruthPack(captureDir = DEFAULT_CAPTURE_DIR, heldoutDir = DEFAULT_HELDOUT_DIR) {
  const scenesJsonlPath = path.join(captureDir, "scenes.jsonl");
  const settingsPath = path.join(captureDir, "settings-frames.json");
  const logProofPath = path.join(captureDir, "ark-render-pure-stock.log");
  if (!fs.existsSync(scenesJsonlPath)) throw new Error(`Missing scenes.jsonl in ${captureDir}`);
  if (!fs.existsSync(settingsPath)) throw new Error(`Missing settings-frames.json in ${captureDir}`);
  if (!fs.existsSync(logProofPath)) throw new Error(`Missing ark-render-pure-stock.log in ${captureDir}`);

  const logText = fs.readFileSync(logProofPath, "utf8");
  const optLine = /opt_registry:[^\r\n]+/.exec(logText)?.[0] ?? "";
  if (!/opt_registry:\s*0\/\d+\s+enabled/.test(optLine)) {
    throw new Error(
      `REFUSED: ${logProofPath} does not prove pure-stock ShooterGame.exe (expected 'opt_registry: 0/N enabled', got: '${optLine}')`,
    );
  }

  const rows = fs
    .readFileSync(scenesJsonlPath, "utf8")
    .split(/\r?\n/)
    .filter(Boolean)
    .map((l) => JSON.parse(l))
    .filter((r) => r.kind === "frames" && !r.error);

  const settings = JSON.parse(fs.readFileSync(settingsPath, "utf8"));
  const shaderNames = loadShaderNames(SHADER_NAMES_TSV);
  if (shaderNames.size < 100) {
    throw new Error(`shader-names.tsv missing or incomplete at ${SHADER_NAMES_TSV} (${shaderNames.size} entries)`);
  }

  const publicScenes: ExtractedScene[] = [];
  const heldoutScenes: ExtractedScene[] = [];

  for (const row of rows) {
    const rdc = path.join(captureDir, `${row.scene}.rdc`);
    if (!fs.existsSync(rdc)) continue;
    console.error(`Extracting raw stock capture [public]: ${row.scene} ...`);
    const ex = extractOneScene(captureDir, row.scene, row, shaderNames);
    const vp = ex.cbuffers.view_world_pos_ue;
    const loc = ex.engine_state.location_ue;
    if (!vp || Math.hypot(vp[0] - loc[0], vp[1] - loc[1]) > 5000) {
      console.error(`Skipping ${row.scene}: RenderDoc View pose ${JSON.stringify(vp)} mismatches engine_state ${JSON.stringify(loc)} (wakeup transition)`);
      continue;
    }
    publicScenes.push(ex);
  }

  const heldoutJsonlPath = path.join(heldoutDir, "scenes.jsonl");
  const heldoutConfigPath = path.join(heldoutDir, "scenes-config.json");
  const heldoutHours = new Map<string, number>();
  if (fs.existsSync(heldoutConfigPath)) {
    for (const def of JSON.parse(fs.readFileSync(heldoutConfigPath, "utf8")) as Array<{ name: string; hour?: string }>) {
      if (def.hour) {
        const [hh, mm] = def.hour.split(":").map(Number);
        heldoutHours.set(def.name, hh + (mm || 0) / 60);
      }
    }
  }
  if (fs.existsSync(heldoutJsonlPath)) {
    const hRows = fs
      .readFileSync(heldoutJsonlPath, "utf8")
      .split(/\r?\n/)
      .filter(Boolean)
      .map((l) => JSON.parse(l))
      .filter((r) => r.kind === "frames" && !r.error);
    for (const row of hRows) {
      const rdc = path.join(heldoutDir, `${row.scene}.rdc`);
      if (!fs.existsSync(rdc)) continue;
      console.error(`Extracting raw stock capture [HELDOUT]: ${row.scene} ...`);
      const ex = extractOneScene(heldoutDir, row.scene, row, shaderNames);
      if (heldoutHours.has(row.scene)) ex.time_of_day = heldoutHours.get(row.scene)!;
      heldoutScenes.push(ex);
    }
  }

  if (publicScenes.length < 5) {
    throw new Error(`Expected >= 5 public captured scenes in ${captureDir}, found ${publicScenes.length}`);
  }

  // Write held-out extracted ground truth strictly OUTSIDE git; record only its SHA-256 in the public pack!
  let heldoutMeta: { dir: string; file: string; sha256: string; scene_count: number } | null = null;
  if (heldoutScenes.length > 0) {
    fs.mkdirSync(heldoutDir, { recursive: true });
    const heldoutPayload = {
      schema: "openark-raw-stock-client-heldout-v4",
      source: "pure-stock-shootergame-renderdoc-d3d11",
      extracted_at: new Date().toISOString(),
      capture_dir: toPortablePath(heldoutDir),
      scenes: heldoutScenes,
    };
    const heldoutJson = JSON.stringify(heldoutPayload, null, 2) + "\n";
    const heldoutHash = sha256(heldoutJson);
    // Content-addressed filename so older signed commits (e.g. main / --base) never lose their held-out file.
    const heldoutFile = path.join(heldoutDir, `heldout_stock_${heldoutHash.slice(0, 12)}.json`);
    fs.writeFileSync(heldoutFile, heldoutJson);
    heldoutMeta = {
      dir: toPortablePath(heldoutDir),
      file: toPortablePath(heldoutFile),
      sha256: heldoutHash,
      scene_count: heldoutScenes.length,
    };
  }

  const byName = new Map(publicScenes.map((s) => [s.name, s]));
  const dayRef = byName.get("home") ?? byName.get("big-base");
  const homeNight = byName.get("home-night");
  const homeInv = byName.get("home-inventory");
  const underwater = byName.get("underwater");
  const snow = byName.get("snow");

  const sum3 = (v: [number, number, number] | null | undefined) => (v ? v[0] + v[1] + v[2] : 0);
  const shL0 = (s: ExtractedScene | undefined) =>
    s?.cbuffers.sky_sh_r && s.cbuffers.sky_sh_g && s.cbuffers.sky_sh_b
      ? (s.cbuffers.sky_sh_r[3] + s.cbuffers.sky_sh_g[3] + s.cbuffers.sky_sh_b[3]) / 3
      : 0;

  const cross_scene = {
    day_vs_night_sun_ratio:
      dayRef && homeNight && sum3(homeNight.cbuffers.sun_radiance_rgb) > 0
        ? round4(sum3(dayRef.cbuffers.sun_radiance_rgb) / sum3(homeNight.cbuffers.sun_radiance_rgb))
        : dayRef && homeNight
          ? round4(sum3(dayRef.cbuffers.sun_radiance_rgb))
          : null,
    day_sun_sum: dayRef ? round4(sum3(dayRef.cbuffers.sun_radiance_rgb)) : null,
    night_sun_sum: homeNight ? round4(sum3(homeNight.cbuffers.sun_radiance_rgb)) : null,
    day_sky_sh_l0: round4(shL0(dayRef)),
    night_sky_sh_l0: round4(shL0(homeNight)),
    hud_ui_draws_home: dayRef?.passes.shader_invocations.slate_ui ?? null,
    hud_ui_draws_inventory: homeInv?.passes.shader_invocations.slate_ui ?? null,
    inventory_ui_draw_delta:
      dayRef && homeInv
        ? homeInv.passes.shader_invocations.slate_ui - dayRef.passes.shader_invocations.slate_ui
        : null,
    surface_eye_z: dayRef?.cbuffers.view_world_pos_ue?.[2] ?? null,
    underwater_eye_z: underwater?.cbuffers.view_world_pos_ue?.[2] ?? null,
    noon_sun_elev_z: dayRef?.cbuffers.sun_dir_ue?.[2] ?? null,
    dusk_sun_elev_z: snow?.cbuffers.sun_dir_ue?.[2] ?? null,
  };

  const worldSavePath = path.join(captureDir, "TheIsland.ark");
  const hasWorldSave = fs.existsSync(worldSavePath);

  return {
    schema: "openark-raw-stock-client-v4",
    source: "pure-stock-shootergame-renderdoc-d3d11",
    extracted_at: new Date().toISOString(),
    capture_provenance: {
      capture_dir: toPortablePath(captureDir),
      pure_stock_opt_registry_line: optLine,
      ark_all_opts_zero: true,
      scenes_jsonl_sha256: sha256File(scenesJsonlPath),
      scenes_jsonl_bytes: fs.statSync(scenesJsonlPath).size,
      settings_sha256: sha256File(settingsPath),
      settings_bytes: fs.statSync(settingsPath).size,
      log_proof_sha256: sha256File(logProofPath),
      log_proof_bytes: fs.statSync(logProofPath).size,
      shader_names_sha256: sha256File(SHADER_NAMES_TSV),
      ...(hasWorldSave
        ? {
            world_save_file: "TheIsland.ark",
            world_save_sha256: sha256File(worldSavePath),
            world_save_bytes: fs.statSync(worldSavePath).size,
          }
        : {}),
      settings: Object.fromEntries(settings.settings ?? []),
    },
    heldout: heldoutMeta,
    scenes: publicScenes,
    cross_scene,
  };
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const flag = (n: string) => (args.includes(n) ? args[args.indexOf(n) + 1] : undefined);
  const captureDir = flag("--captures") ?? DEFAULT_CAPTURE_DIR;
  const heldoutDir = flag("--heldout") ?? DEFAULT_HELDOUT_DIR;
  const outPath = flag("--out") ?? path.resolve(import.meta.dir, "recordings", "stock_ark_client.json");
  const pack = extractStockTruthPack(captureDir, heldoutDir);
  fs.mkdirSync(path.dirname(outPath), { recursive: true });
  fs.writeFileSync(outPath, JSON.stringify(pack, null, 2) + "\n");
  console.log(
    `Extracted ${pack.scenes.length} public + ${pack.heldout?.scene_count ?? 0} held-out pure-stock scenes -> ${outPath}`,
  );
}

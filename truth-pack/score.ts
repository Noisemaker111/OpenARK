#!/usr/bin/env bun
/**
 * OpenARK Client Truth Pack Scorer
 *
 * Scores `blood-ark-client` offline against ground truth deterministically extracted from
 * raw pure-stock `ShooterGame.exe` RenderDoc D3D11 captures (.rdc -> .zip.xml + .zip)
 * and simultaneous live engine state (scenes.jsonl) across public AND held-out scenes.
 *
 * ZERO padding / ZERO repeats:
 *   - Render targets (13) and UE4 render passes (25) are scored ONCE across the entire pipeline
 *     (passing only if ALL scenes where stock uses them match).
 *   - Global tonemap constants (sat, vignette, dirt, bloom_int) are scored ONCE across all scenes.
 *   - Scene-varying cbuffer lighting/SH/film-toe and scene geometry are scored per distinct scene.
 *   - Held-out scenes live outside git (SHA-256 locked in stock_ark_client.json) and emit opaque
 *     IDs (`heldout.s0.*`) with ZERO expected-value leakage even under `--why`.
 *
 * EXPLICIT LENIENCIES (exact matching everywhere else):
 *   1. fp32 decimal rounding: tonemap sat/vignette/dirt/film curve <= 0.002, bloom <= 0.01
 *   2. sun_dir: cosine >= 0.999 (~2.5 deg) — live game clock advances 1-2 s before RenderDoc trigger
 *   3. sun_radiance_rgb: rel 5% or abs 0.5 — live game clock tick between SetTimeOfDay and trigger
 *   4. sky_sh_r/g/b L0 & L1: abs 0.05 — TrueSky dynamic cloud drift between stock frames
 *   5. scene_geometry draw/tri/instance floors: 15% of stock base pass / 10% of stock shadow &
 *      instanced draws (offline `slice` renders 280 m radius vs stock full-map streaming)
 *   6. cross_scene invariants: directional & order-of-magnitude physical deltas across scenes
 *   7. pixel-level stock reference gate (64x36 box-filtered RGB vs captured stock `*-frames.png`):
 *      - master anti-spoof gate: gridVar >= 16, horizNcc (row-demeaned 2D horizontal correlation) >= 0.12,
 *        max(lumaNcc, rgbNcc) >= 0.05, rgbMae <= 100
 *      - visual_parity features: lumaNcc >= 0.50, rgbMae <= 45 (dynamic foliage/clouds/exposure)
 *
 * Usage:
 *   bun truth-pack/score.ts                  score current checkout (cached by source tree + pack hash)
 *   bun truth-pack/score.ts --no-cache       force fresh offline replay of all scenes
 *   bun truth-pack/score.ts --json           one-line JSON output by family, for HQ
 *   bun truth-pack/score.ts --why <filter>   show passing/failing details (held-out values stay redacted)
 *   bun truth-pack/score.ts --base <commit>  refuse (exit 1) any feature passing on <commit> that fails now
 *   bun truth-pack/score.ts --probe-exe <p>  score an explicit executable (no cache)
 *   bun truth-pack/score.ts --verify-stubs   prove do-nothing, black, flat-bands, and 32x18 stubs all score 0
 *   bun truth-pack/score.ts --verify-raw     verify raw .rdc/.zip.xml files on disk match recorded SHA-256 hashes
 */
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import zlib from "node:zlib";
import { spawnSync } from "node:child_process";

interface FeatureResult {
  id: string;
  family: string;
  pass: boolean;
  detail: string;
}

interface ScoreOutput {
  matched: number;
  total: number;
  families: Record<string, { matched: number; total: number }>;
  features: FeatureResult[];
}

interface PngIntegrity {
  ok: boolean;
  reason: string;
  width: number;
  height: number;
  meanLuma: number;
  lumaVariance: number;
  meanGradX: number;
  meanGradY: number;
  nonZeroGradXFrac: number;
  blueOverRed: number;
  grid64x36: Uint8Array | null;
  gridVar: number;
}

interface PixelMatchResult {
  ok: boolean;
  reason: string;
  lumaNcc: number;
  rgbNcc: number;
  horizNcc: number;
  gradXNcc: number;
  rgbMae: number;
}

interface SceneRunResult {
  name: string;
  rc: number;
  gpu: Record<string, any> | null;
  png: PngIntegrity;
  pixelMatch: PixelMatchResult;
  stdout: string;
  handwrittenCount: number;
  wgpuErrors: number;
  cullStats: Record<string, number>;
  sliceStats: Record<string, number>;
  hasUmgHud: boolean;
  hasUmgInv: boolean;
  umgQuads: number;
}

const ROOT = path.resolve(import.meta.dir, "..");
const REC_PATH = path.join(ROOT, "truth-pack", "recordings", "stock_ark_client.json");
const STORE = path.join(os.homedir(), ".cache", "openark-client-truth");
const CLIENT_SRC_ROOT = "blood-ark-client";
const PERSISTENT_SLICE_CACHE =
  process.platform === "win32"
    ? path.join(os.homedir(), "AppData", "Local", "OpenARK", "slice-cache")
    : path.join(os.homedir(), ".cache", "openark", "slice-cache");

function expandHome(p: string): string {
  if (p.startsWith("~/") || p.startsWith("~\\")) return path.join(os.homedir(), p.slice(2));
  return p;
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

function runGit(args: string[]): string {
  const r = spawnSync("git", args, { cwd: ROOT, encoding: "utf8", windowsHide: true, maxBuffer: 32 * 1024 * 1024 });
  if (r.status !== 0) throw new Error(`git ${args.slice(0, 3).join(" ")} failed: ${r.stderr || r.stdout}`);
  return r.stdout;
}

/** Pure-TS PNG decoder & anti-fake integrity validator (rejects missing, wrong-res, black, flat-band, or 32x18 PNGs). */
function inspectRenderedPng(pngPath: string, expectedW: number, expectedH: number): PngIntegrity {
  const fail = (reason: string, width = 0, height = 0): PngIntegrity => ({
    ok: false,
    reason,
    width,
    height,
    meanLuma: 0,
    lumaVariance: 0,
    meanGradX: 0,
    meanGradY: 0,
    nonZeroGradXFrac: 0,
    blueOverRed: 0,
    grid64x36: null,
    gridVar: 0,
  });
  if (!fs.existsSync(pngPath)) return fail("png_missing");
  const raw = fs.readFileSync(pngPath);
  if (raw.length < 33 || raw.readUInt32BE(0) !== 0x89504e47 || raw.readUInt32BE(4) !== 0x0d0a1a0a) {
    return fail("invalid_png_signature");
  }

  let width = 0;
  let height = 0;
  let bitDepth = 0;
  let colorType = 0;
  const idatParts: Buffer[] = [];
  let off = 8;
  while (off + 12 <= raw.length) {
    const len = raw.readUInt32BE(off);
    const type = raw.subarray(off + 4, off + 8).toString("ascii");
    const dataStart = off + 8;
    const dataEnd = dataStart + len;
    if (dataEnd + 4 > raw.length) break;
    if (type === "IHDR" && len >= 13) {
      width = raw.readUInt32BE(dataStart);
      height = raw.readUInt32BE(dataStart + 4);
      bitDepth = raw[dataStart + 8];
      colorType = raw[dataStart + 9];
    } else if (type === "IDAT") {
      idatParts.push(raw.subarray(dataStart, dataEnd));
    } else if (type === "IEND") {
      break;
    }
    off = dataEnd + 4;
  }

  if (width !== expectedW || height !== expectedH) {
    return fail(`wrong_resolution_${width}x${height}_expected_${expectedW}x${expectedH}`, width, height);
  }
  if (bitDepth !== 8 || ![0, 2, 6].includes(colorType)) {
    return fail(`unsupported_png_format_bd${bitDepth}_ct${colorType}`, width, height);
  }

  let inflated: Buffer;
  try {
    inflated = zlib.inflateSync(Buffer.concat(idatParts));
  } catch {
    return fail("png_inflate_failed", width, height);
  }

  const bpp = colorType === 6 ? 4 : colorType === 2 ? 3 : 1;
  const stride = width * bpp;
  if (inflated.length < height * (stride + 1)) {
    return fail("png_truncated_scanlines", width, height);
  }

  const prev = new Uint8Array(stride);
  const curr = new Uint8Array(stride);
  const step = 8;
  const gw = Math.floor(width / step);
  const gh = Math.floor(height / step);
  const lumaGrid = new Float32Array(gw * gh);
  const GW = 64, GH = 36;
  const accR = new Float64Array(GW * GH);
  const accG = new Float64Array(GW * GH);
  const accB = new Float64Array(GW * GH);
  const cnt = new Uint32Array(GW * GH);
  let sumR = 0;
  let sumB = 0;
  let sumL = 0;
  let sumL2 = 0;
  let samples = 0;

  const paeth = (a: number, b: number, c: number) => {
    const p = a + b - c;
    const pa = Math.abs(p - a);
    const pb = Math.abs(p - b);
    const pc = Math.abs(p - c);
    return pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
  };

  for (let y = 0; y < height; y++) {
    const rowStart = y * (stride + 1);
    const ftype = inflated[rowStart];
    for (let i = 0; i < stride; i++) {
      const x = inflated[rowStart + 1 + i];
      const a = i >= bpp ? curr[i - bpp] : 0;
      const b = prev[i];
      const c = i >= bpp ? prev[i - bpp] : 0;
      let v = x;
      if (ftype === 1) v = (x + a) & 0xff;
      else if (ftype === 2) v = (x + b) & 0xff;
      else if (ftype === 3) v = (x + ((a + b) >> 1)) & 0xff;
      else if (ftype === 4) v = (x + paeth(a, b, c)) & 0xff;
      curr[i] = v;
    }
    const gy64 = Math.min(GH - 1, Math.floor((y * GH) / height));
    for (let x = 0; x < width; x += 2) {
      const gx64 = Math.min(GW - 1, Math.floor((x * GW) / width));
      const idx = gy64 * GW + gx64;
      const px = x * bpp;
      accR[idx] += curr[px];
      accG[idx] += bpp >= 3 ? curr[px + 1] : curr[px];
      accB[idx] += bpp >= 3 ? curr[px + 2] : curr[px];
      cnt[idx]++;
    }
    if (y % step === 0 && y / step < gh) {
      const gy = y / step;
      for (let gx = 0; gx < gw; gx++) {
        const px = gx * step * bpp;
        const r = curr[px];
        const g = bpp >= 3 ? curr[px + 1] : r;
        const b = bpp >= 3 ? curr[px + 2] : r;
        const l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        lumaGrid[gy * gw + gx] = l;
        sumL += l;
        sumL2 += l * l;
        sumR += r;
        sumB += b;
        samples++;
      }
    }
    prev.set(curr);
  }

  const meanLuma = samples > 0 ? sumL / samples : 0;
  const lumaVariance = samples > 0 ? Math.max(0, sumL2 / samples - meanLuma * meanLuma) : 0;

  let sumGx = 0;
  let sumGy = 0;
  let nzGx = 0;
  let edgeCount = 0;
  for (let gy = 0; gy < gh - 1; gy++) {
    for (let gx = 0; gx < gw - 1; gx++) {
      const l0 = lumaGrid[gy * gw + gx];
      const dx = Math.abs(lumaGrid[gy * gw + gx + 1] - l0);
      const dy = Math.abs(lumaGrid[(gy + 1) * gw + gx] - l0);
      sumGx += dx;
      sumGy += dy;
      if (dx >= 1.5) nzGx++;
      edgeCount++;
    }
  }
  const meanGradX = edgeCount > 0 ? sumGx / edgeCount : 0;
  const meanGradY = edgeCount > 0 ? sumGy / edgeCount : 0;
  const nonZeroGradXFrac = edgeCount > 0 ? nzGx / edgeCount : 0;
  const blueOverRed = sumR > 1 ? sumB / sumR : 0;

  const grid64x36 = new Uint8Array(GW * GH * 3);
  let gSumL = 0, gSumL2 = 0;
  for (let i = 0; i < GW * GH; i++) {
    const n = cnt[i] || 1;
    const r = Math.round(accR[i] / n), g = Math.round(accG[i] / n), b = Math.round(accB[i] / n);
    grid64x36[i * 3] = r; grid64x36[i * 3 + 1] = g; grid64x36[i * 3 + 2] = b;
    const l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    gSumL += l; gSumL2 += l * l;
  }
  const gMean = gSumL / (GW * GH);
  const gridVar = Math.max(0, gSumL2 / (GW * GH) - gMean * gMean);

  if (lumaVariance < 16.0) {
    return { ok: false, reason: `flat_or_black_screen_var_${lumaVariance.toFixed(2)}`, width, height, meanLuma, lumaVariance, meanGradX, meanGradY, nonZeroGradXFrac, blueOverRed, grid64x36, gridVar };
  }
  if (gridVar < 16.0) {
    return { ok: false, reason: `high_freq_synthetic_or_checkerboard_gvar_${gridVar.toFixed(2)}`, width, height, meanLuma, lumaVariance, meanGradX, meanGradY, nonZeroGradXFrac, blueOverRed, grid64x36, gridVar };
  }
  if (meanGradX < 1.0 || nonZeroGradXFrac < 0.05) {
    return { ok: false, reason: `flat_horizontal_bands_gx_${meanGradX.toFixed(2)}_nz_${nonZeroGradXFrac.toFixed(3)}`, width, height, meanLuma, lumaVariance, meanGradX, meanGradY, nonZeroGradXFrac, blueOverRed, grid64x36, gridVar };
  }
  if (meanGradY < 1.0) {
    return { ok: false, reason: `flat_vertical_bands_gy_${meanGradY.toFixed(2)}`, width, height, meanLuma, lumaVariance, meanGradX, meanGradY, nonZeroGradXFrac, blueOverRed, grid64x36, gridVar };
  }
  return { ok: true, reason: "ok", width, height, meanLuma, lumaVariance, meanGradX, meanGradY, nonZeroGradXFrac, blueOverRed, grid64x36, gridVar };
}

function comparePixelGrids(png: PngIntegrity, pixelRef: any): PixelMatchResult {
  if (!png.ok || !png.grid64x36) return { ok: false, reason: png.reason, lumaNcc: 0, rgbNcc: 0, horizNcc: 0, gradXNcc: 0, rgbMae: 255 };
  if (!pixelRef?.rgb_b64) return { ok: false, reason: "stock_pixel_ref_missing", lumaNcc: 0, rgbNcc: 0, horizNcc: 0, gradXNcc: 0, rgbMae: 255 };
  const ref = Buffer.from(pixelRef.rgb_b64, "base64");
  const cli = png.grid64x36;
  if (ref.length !== cli.length) return { ok: false, reason: "pixel_grid_size_mismatch", lumaNcc: 0, rgbNcc: 0, horizNcc: 0, gradXNcc: 0, rgbMae: 255 };

  const GW = 64, GH = 36;
  const n = cli.length / 3;
  const la = new Float64Array(n), lb = new Float64Array(n);
  let sa = 0, sb = 0, mae = 0, sumCA = 0, sumCB = 0;
  for (let i = 0; i < n; i++) {
    const ra = cli[i * 3], ga = cli[i * 3 + 1], ba = cli[i * 3 + 2];
    const rb = ref[i * 3], gb = ref[i * 3 + 1], bb = ref[i * 3 + 2];
    mae += Math.abs(ra - rb) + Math.abs(ga - gb) + Math.abs(ba - bb);
    sumCA += ra + ga + ba;
    sumCB += rb + gb + bb;
    la[i] = 0.2126 * ra + 0.7152 * ga + 0.0722 * ba;
    lb[i] = 0.2126 * rb + 0.7152 * gb + 0.0722 * bb;
    sa += la[i];
    sb += lb[i];
  }
  const ma = sa / n, mb = sb / n;
  let covL = 0, vaL = 0, vbL = 0;
  for (let i = 0; i < n; i++) {
    const da = la[i] - ma, db = lb[i] - mb;
    covL += da * db; vaL += da * da; vbL += db * db;
  }
  const lumaNcc = vaL > 1e-6 && vbL > 1e-6 ? covL / Math.sqrt(vaL * vbL) : 0;

  const mca = sumCA / cli.length, mcb = sumCB / cli.length;
  let covC = 0, vaC = 0, vbC = 0;
  for (let i = 0; i < cli.length; i++) {
    const da = cli[i] - mca, db = ref[i] - mcb;
    covC += da * db; vaC += da * da; vbC += db * db;
  }
  const rgbNcc = vaC > 1e-6 && vbC > 1e-6 ? covC / Math.sqrt(vaC * vbC) : 0;
  const rgbMae = mae / cli.length;

  // Row-demeaned 2D horizontal structural NCC (defeats any 1D vertical sky/ground gradient + noise spoof!)
  let covH = 0, vaH = 0, vbH = 0;
  let covGx = 0, vaGx = 0, vbGx = 0;
  for (let y = 0; y < GH; y++) {
    let rma = 0, rmb = 0;
    for (let x = 0; x < GW; x++) {
      rma += la[y * GW + x];
      rmb += lb[y * GW + x];
    }
    rma /= GW;
    rmb /= GW;
    for (let x = 0; x < GW; x++) {
      const da = la[y * GW + x] - rma, db = lb[y * GW + x] - rmb;
      covH += da * db; vaH += da * da; vbH += db * db;
    }
    for (let x = 0; x < GW - 1; x++) {
      const ga = la[y * GW + x + 1] - la[y * GW + x];
      const gb = lb[y * GW + x + 1] - lb[y * GW + x];
      covGx += ga * gb; vaGx += ga * ga; vbGx += gb * gb;
    }
  }
  const horizNcc = vaH > 1e-6 && vbH > 1e-6 ? covH / Math.sqrt(vaH * vbH) : 0;
  const gradXNcc = vaGx > 1e-6 && vbGx > 1e-6 ? covGx / Math.sqrt(vaGx * vbGx) : 0;

  const bestNcc = Math.max(lumaNcc, rgbNcc);
  if (horizNcc < 0.12 || bestNcc < 0.05 || rgbMae > 100.0) {
    return {
      ok: false,
      reason: `pixel_mismatch_hNcc_${horizNcc.toFixed(3)}_ncc_${lumaNcc.toFixed(3)}_mae_${rgbMae.toFixed(1)}`,
      lumaNcc,
      rgbNcc,
      horizNcc,
      gradXNcc,
      rgbMae,
    };
  }
  return { ok: true, reason: "ok", lumaNcc, rgbNcc, horizNcc, gradXNcc, rgbMae };
}

function parseKeyValNumbers(line: string): Record<string, number> {
  const out: Record<string, number> = {};
  for (const m of line.matchAll(/([a-zA-Z0-9_]+)=(-?\d+(?:\.\d+)?)/g)) {
    out[m[1]] = Number(m[2]);
  }
  return out;
}

function approxEq(a: unknown, b: unknown, absTol: number, relTol = 0): boolean {
  if (typeof a !== "number" || typeof b !== "number" || !Number.isFinite(a) || !Number.isFinite(b)) return false;
  return Math.abs(a - b) <= Math.max(absTol, Math.abs(b) * relTol);
}

function cosineSim3(a: unknown, b: [number, number, number]): number {
  if (!Array.isArray(a) || a.length < 3) return -1;
  const ax = Number(a[0]), ay = Number(a[1]), az = Number(a[2]);
  const na = Math.hypot(ax, ay, az);
  const nb = Math.hypot(b[0], b[1], b[2]);
  if (!Number.isFinite(na) || na < 1e-5 || nb < 1e-5) return -1;
  return (ax * b[0] + ay * b[1] + az * b[2]) / (na * nb);
}

function l2Dist3(a: unknown, b: number[]): number {
  if (!Array.isArray(a) || a.length < 3 || b.length < 3) return Infinity;
  return Math.hypot(Number(a[0]) - b[0], Number(a[1]) - b[1], Number(a[2]) - b[2]);
}

function matchDxgiToWgpuFormat(dxgiFmt: string, wgpuFmt: unknown): boolean {
  if (typeof wgpuFmt !== "string") return false;
  const w = wgpuFmt.toLowerCase();
  if (dxgiFmt === "DXGI_FORMAT_R16G16B16A16_FLOAT") return w === "rgba16float";
  if (dxgiFmt === "DXGI_FORMAT_R10G10B10A2_UNORM") return w === "rgb10a2unorm";
  if (dxgiFmt === "DXGI_FORMAT_B8G8R8A8_TYPELESS" || dxgiFmt === "DXGI_FORMAT_B8G8R8A8_UNORM") {
    return w === "rgba8unorm" || w === "bgra8unorm" || w === "rgba8unormsrgb" || w === "bgra8unormsrgb";
  }
  if (dxgiFmt === "DXGI_FORMAT_R32G8X24_TYPELESS") return w === "depth32floatstencil8";
  if (dxgiFmt === "DXGI_FORMAT_R16_FLOAT") return w === "r16float";
  if (dxgiFmt === "DXGI_FORMAT_R16_TYPELESS" || dxgiFmt === "DXGI_FORMAT_D16_UNORM") {
    return w === "depth16unorm" || w === "r16unorm" || w === "r16float";
  }
  if (dxgiFmt === "DXGI_FORMAT_R11G11B10_FLOAT") return w === "rg11b10ufloat" || w === "r11g11b10float";
  if (dxgiFmt === "DXGI_FORMAT_R8_UNORM") return w === "r8unorm";
  return false;
}

function loadAndVerifyHeldout(stock: any, verifyRawHashes: boolean): any[] {
  const hm = stock.heldout;
  if (!hm) return [];
  const hmFile = expandHome(hm.file);
  const hmDir = expandHome(hm.dir);
  if (!fs.existsSync(hmFile)) {
    throw new Error(`REFUSED: held-out stock capture pack missing on disk (${hm.file})`);
  }
  const bytes = fs.readFileSync(hmFile);
  if (sha256(bytes) !== hm.sha256) {
    throw new Error(`REFUSED: held-out stock capture pack hash mismatch (${hm.file})`);
  }
  const parsed = JSON.parse(bytes.toString("utf8"));
  if (!Array.isArray(parsed.scenes) || parsed.scenes.length !== hm.scene_count) {
    throw new Error(`REFUSED: held-out scene count mismatch (${parsed.scenes?.length} vs ${hm.scene_count})`);
  }
  if (verifyRawHashes) {
    for (const sc of parsed.scenes) {
      const rdcPath = path.join(hmDir, sc.raw_capture.rdc_file);
      const xmlPath = path.join(hmDir, sc.raw_capture.xml_file);
      if (!fs.existsSync(rdcPath) || sha256File(rdcPath) !== sc.raw_capture.rdc_sha256) {
        throw new Error(`REFUSED: held-out raw .rdc hash mismatch`);
      }
      if (!fs.existsSync(xmlPath) || sha256File(xmlPath) !== sc.raw_capture.xml_sha256) {
        throw new Error(`REFUSED: held-out raw .zip.xml hash mismatch`);
      }
    }
  }
  return parsed.scenes;
}

function validateStockPackIntegrity(stock: any, verifyRawHashes: boolean): any[] {
  if (stock?.schema !== "openark-raw-stock-client-v4" || stock?.source !== "pure-stock-shootergame-renderdoc-d3d11") {
    throw new Error(`REFUSED: truth pack schema/source is not a real raw stock capture (${stock?.schema})`);
  }
  const prov = stock.capture_provenance;
  const optLine = String(prov?.pure_stock_opt_registry_line ?? "");
  if (!prov?.ark_all_opts_zero || !/opt_registry:\s*0\/\d+\s+enabled/.test(optLine)) {
    throw new Error("REFUSED: truth pack lacks pure-stock opt_registry 0/N proof");
  }
  if (!Array.isArray(stock.scenes) || stock.scenes.length < 5) {
    throw new Error(`REFUSED: truth pack has too few captured scenes (${stock.scenes?.length ?? 0})`);
  }
  for (const sc of stock.scenes) {
    const rc = sc.raw_capture;
    if (!rc || !/^[0-9a-f]{64}$/.test(rc.rdc_sha256) || !/^[0-9a-f]{64}$/.test(rc.xml_sha256) || rc.rdc_bytes < 100_000_000) {
      throw new Error(`REFUSED: scene '${sc.name}' lacks valid raw RenderDoc capture metadata`);
    }
    if (verifyRawHashes) {
      const capDir = expandHome(prov.capture_dir);
      const rdcPath = path.join(capDir, rc.rdc_file);
      const xmlPath = path.join(capDir, rc.xml_file);
      if (!fs.existsSync(rdcPath) || sha256File(rdcPath) !== rc.rdc_sha256) {
        throw new Error(`REFUSED: raw .rdc hash mismatch for ${sc.name} (${rdcPath})`);
      }
      if (!fs.existsSync(xmlPath) || sha256File(xmlPath) !== rc.xml_sha256) {
        throw new Error(`REFUSED: raw .zip.xml hash mismatch for ${sc.name} (${xmlPath})`);
      }
    }
  }
  return loadAndVerifyHeldout(stock, verifyRawHashes);
}

function sceneCameraParams(sc: any) {
  const loc: [number, number, number] = sc.engine_state.location_ue;
  const rot: [number, number, number] = sc.engine_state.rotation_pyr;
  const vp: [number, number, number] | null = sc.cbuffers.view_world_pos_ue ?? null;
  // Use RenderDoc's exact grounded View camera position when in the same zone (fixes mid-air movement_mode=2 location_ue!)
  const useViewPos =
    vp !== null &&
    Number.isFinite(vp[0]) &&
    Number.isFinite(vp[1]) &&
    Number.isFinite(vp[2]) &&
    Math.hypot(vp[0] - loc[0], vp[1] - loc[1]) < 5000;
  const camPos: [number, number, number] = useViewPos ? vp! : loc;
  const eyeZ = useViewPos ? 0.0 : 64.0;
  const fov = useViewPos && sc.cbuffers.fov_horiz_deg ? sc.cbuffers.fov_horiz_deg : 112.5;
  const [w, h] = sc.render_targets.resolution;
  const showHud = Boolean(sc.engine_state.hud_visible);
  const showInv = Boolean(sc.engine_state.hub_visible);
  return { camPos, rot, eyeZ, fov, w, h, showHud, showInv };
}

function buildSceneRunResult(
  sc: any,
  pngPath: string,
  tracePath: string,
  w: number,
  h: number,
  exitCode: number,
  stdout: string,
): SceneRunResult {
  let gpu: Record<string, any> | null = null;
  if (fs.existsSync(tracePath)) {
    try {
      gpu = JSON.parse(fs.readFileSync(tracePath, "utf8"));
    } catch {
      gpu = null;
    }
  }
  const png = inspectRenderedPng(pngPath, w, h);
  const pixelMatch = comparePixelGrids(png, sc.pixel_ref);
  const cullLine = stdout.split(/\r?\n/).find((l) => l.includes("gpu_culling_stats:")) ?? "";
  const sliceLine = stdout.split(/\r?\n/).find((l) => l.includes("world_slice:")) ?? "";
  const umgLine = stdout.split(/\r?\n/).find((l) => l.includes("umg_inventory_overlay:") || l.includes("umg_hud_overlay:")) ?? "";
  const umgStats = parseKeyValNumbers(umgLine);

  return {
    name: sc.name,
    rc: exitCode,
    gpu,
    png,
    pixelMatch,
    stdout,
    handwrittenCount: (stdout.match(/\[NOT-1:1\]\[HANDWRITTEN\]/g) ?? []).length,
    wgpuErrors: (stdout.match(/wgpu.*(?:validation|error)|Validation Error/gi) ?? []).length,
    cullStats: parseKeyValNumbers(cullLine),
    sliceStats: parseKeyValNumbers(sliceLine),
    hasUmgHud: Boolean(gpu?.passes_ready?.umg_hud === true || (umgStats.hud_quads ?? 0) > 0),
    hasUmgInv: Boolean(gpu?.passes_ready?.umg_inventory === true || (umgStats.quads ?? 0) > 0),
    umgQuads: umgStats.quads ?? umgStats.hud_quads ?? 0,
  };
}

async function runClientOnScene(exe: string, sc: any, tmpDir: string, outStem: string): Promise<SceneRunResult> {
  const pngPath = path.join(tmpDir, `${outStem}.png`);
  const tracePath = path.join(tmpDir, `${outStem}.json`);
  const { camPos, rot, eyeZ, fov, w, h, showHud, showInv } = sceneCameraParams(sc);

  const args = [
    "slice",
    pngPath,
    "--ue-pos", `${camPos[0]},${camPos[1]},${camPos[2]}`,
    "--eye-z", String(eyeZ),
    "--yaw", String(rot[1]),
    "--pitch", String(rot[0]),
    "--fov", String(fov),
    "--tod", String(sc.time_of_day),
    "--width", String(w),
    "--height", String(h),
    "--bench", "0",
    "--max-tex", "512",
    "--slice-radius", "28000",
    "--cache-dir", PERSISTENT_SLICE_CACHE,
  ];
  if (showHud) {
    args.push("--show-hud");
  }
  if (showInv) {
    args.push("--show-inventory");
  }

  const cmd = exe.endsWith(".mjs") ? [process.execPath, exe, ...args] : [exe, ...args];
  const proc = Bun.spawn(cmd, {
    cwd: ROOT,
    stdout: "pipe",
    stderr: "pipe",
    windowsHide: true,
    env: { ...process.env, OPENARK_DUMP_GPU_INPUTS: tracePath },
  });
  const timer = setTimeout(() => {
    try { proc.kill(); } catch {}
  }, 90_000);
  const [outText, errText, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  clearTimeout(timer);
  return buildSceneRunResult(sc, pngPath, tracePath, w, h, exitCode ?? 1, `${outText}\n${errText}`);
}

async function runClientBatch(
  exe: string,
  jobs: Array<{ kind: "pub" | "ho"; idx: number; sc: any; stem: string }>,
  tmpDir: string,
): Promise<SceneRunResult[] | null> {
  if (exe.endsWith(".mjs") || jobs.length === 0) return null;
  const batchPath = path.join(tmpDir, "batch.tsv");
  const lines: string[] = [];
  const meta = jobs.map((j) => {
    const pngPath = path.join(tmpDir, `${j.stem}.png`);
    const tracePath = path.join(tmpDir, `${j.stem}.json`);
    const p = sceneCameraParams(j.sc);
    lines.push(
      [
        j.stem,
        pngPath,
        tracePath,
        p.camPos[0],
        p.camPos[1],
        p.camPos[2],
        p.eyeZ,
        p.rot[1],
        p.rot[0],
        p.fov,
        j.sc.time_of_day,
        p.w,
        p.h,
        512,
        28000,
        p.showInv ? 2 : p.showHud ? 1 : 0,
      ].join("\t"),
    );
    return { pngPath, tracePath, w: p.w, h: p.h };
  });
  fs.writeFileSync(batchPath, lines.join("\n") + "\n", "utf8");

  const proc = Bun.spawn([exe, "slice-batch", batchPath, "--cache-dir", PERSISTENT_SLICE_CACHE], {
    cwd: ROOT,
    stdout: "pipe",
    stderr: "pipe",
    windowsHide: true,
    env: { ...process.env },
  });
  const timer = setTimeout(() => {
    try { proc.kill(); } catch {}
  }, 300_000);
  const [outText, errText, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  clearTimeout(timer);
  if (exitCode !== 0) return null;

  const blocks = new Map<string, string>();
  let curStem: string | null = null;
  let curLines: string[] = [];
  for (const line of `${outText}\n${errText}`.split(/\r?\n/)) {
    const bm = /^===SCENE_BEGIN (.+)===$/.exec(line);
    if (bm) {
      curStem = bm[1];
      curLines = [];
      continue;
    }
    const em = /^===SCENE_END (.+)===$/.exec(line);
    if (em && curStem === em[1]) {
      blocks.set(curStem, curLines.join("\n"));
      curStem = null;
      curLines = [];
      continue;
    }
    if (curStem !== null) curLines.push(line);
  }
  if (blocks.size !== jobs.length) return null;
  return jobs.map((j, i) =>
    buildSceneRunResult(j.sc, meta[i].pngPath, meta[i].tracePath, meta[i].w, meta[i].h, 0, blocks.get(j.stem) ?? ""),
  );
}

async function runPool<T, R>(items: T[], concurrency: number, fn: (item: T) => Promise<R>): Promise<R[]> {
  const results = new Array<R>(items.length);
  let next = 0;
  const workers = Array.from({ length: Math.min(concurrency, items.length) }, async () => {
    for (;;) {
      const i = next++;
      if (i >= items.length) break;
      results[i] = await fn(items[i]);
    }
  });
  await Promise.all(workers);
  return results;
}

export async function scoreBinary(exe: string, stock: any, heldoutScenes: any[] = []): Promise<ScoreOutput> {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "oa-tp-v4-"));
  const pubRuns = new Map<string, SceneRunResult>();
  const heldRuns: Array<{ idx: number; sc: any; run: SceneRunResult }> = [];
  try {
    const jobs: Array<{ kind: "pub" | "ho"; idx: number; sc: any; stem: string }> = [
      ...stock.scenes.map((sc: any, idx: number) => ({ kind: "pub" as const, idx, sc, stem: `pub_${sc.name}` })),
      ...heldoutScenes.map((sc: any, idx: number) => ({ kind: "ho" as const, idx, sc, stem: `ho_${idx}` })),
    ];
    const batchResults = await runClientBatch(exe, jobs, tmpDir);
    const results = batchResults ?? (await runPool(jobs, 4, (j) => runClientOnScene(exe, j.sc, tmpDir, j.stem)));
    for (let i = 0; i < jobs.length; i++) {
      const j = jobs[i];
      if (j.kind === "pub") pubRuns.set(j.sc.name, results[i]);
      else heldRuns.push({ idx: j.idx, sc: j.sc, run: results[i] });
    }
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }

  const features: FeatureResult[] = [];
  const add = (family: string, id: string, pass: boolean, detail: string) => {
    features.push({ id: `${family}.${id}`, family, pass, detail });
  };

  const pubEntries = stock.scenes.map((sc: any) => ({ sc, run: pubRuns.get(sc.name)! }));
  const isRunValid = (run: SceneRunResult) => run.rc === 0 && run.png.ok && run.pixelMatch.ok && run.gpu !== null;

  // ==========================================================================
  // 1. RENDER TARGETS (13 deduplicated features — must hold across ALL public scenes!)
  // ==========================================================================
  const allMatch = (
    pred: (sc: any, run: SceneRunResult) => boolean,
    whyFn: (sc: any, run: SceneRunResult) => string,
    subset = pubEntries,
  ): { ok: boolean; detail: string } => {
    if (subset.length === 0) return { ok: false, detail: "no_scenes" };
    for (const { sc, run } of subset) {
      if (!isRunValid(run)) return { ok: false, detail: `${sc.name}: blocked(rc=${run.rc},png=${run.png.reason},pix=${run.pixelMatch.reason},gpu=${Boolean(run.gpu)})` };
      if (!pred(sc, run)) return { ok: false, detail: `${sc.name}: ${whyFn(sc, run)}` };
    }
    return { ok: true, detail: `matched all ${subset.length} scenes` };
  };

  const rt0 = stock.scenes[0].render_targets;
  const g0: string[] = rt0.gbuffer_formats ?? [];

  const checkRt = (id: string, pred: (sc: any, run: SceneRunResult) => boolean, why: (sc: any, run: SceneRunResult) => string) => {
    const r = allMatch(pred, why);
    add("render_targets", id, r.ok, r.detail);
  };
  checkRt(
    "resolution",
    (sc, r) => Array.isArray(r.gpu?.resolution) && r.gpu.resolution[0] === sc.render_targets.resolution[0] && r.gpu.resolution[1] === sc.render_targets.resolution[1],
    (sc, r) => `client=${JSON.stringify(r.gpu?.resolution)} stock=${JSON.stringify(sc.render_targets.resolution)}`,
  );
  if (g0[0]) checkRt("scene_color_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.gbuffer_formats[0], r.gpu?.render_targets?.scene_color), (sc, r) => `client=${r.gpu?.render_targets?.scene_color} stock=${sc.render_targets.gbuffer_formats[0]}`);
  if (g0[1]) checkRt("gbuf_a_normal_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.gbuffer_formats[1], r.gpu?.render_targets?.gbuf_a_normal), (sc, r) => `client=${r.gpu?.render_targets?.gbuf_a_normal} stock=${sc.render_targets.gbuffer_formats[1]}`);
  if (g0[2]) checkRt("gbuf_b_spec_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.gbuffer_formats[2], r.gpu?.render_targets?.gbuf_b_spec_metal_ao), (sc, r) => `client=${r.gpu?.render_targets?.gbuf_b_spec_metal_ao} stock=${sc.render_targets.gbuffer_formats[2]}`);
  if (g0[3]) checkRt("gbuf_c_basecolor_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.gbuffer_formats[3], r.gpu?.render_targets?.gbuf_c_basecolor), (sc, r) => `client=${r.gpu?.render_targets?.gbuf_c_basecolor} stock=${sc.render_targets.gbuffer_formats[3]}`);
  if (g0[4]) checkRt("gbuf_d_roughness_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.gbuffer_formats[4], r.gpu?.render_targets?.gbuf_d_roughness), (sc, r) => `client=${r.gpu?.render_targets?.gbuf_d_roughness} stock=${sc.render_targets.gbuffer_formats[4]}`);
  if (g0[5]) checkRt("gbuf_e_precomp_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.gbuffer_formats[5], r.gpu?.render_targets?.gbuf_e_precomp_shadow), (sc, r) => `client=${r.gpu?.render_targets?.gbuf_e_precomp_shadow} stock=${sc.render_targets.gbuffer_formats[5]}`);
  if (rt0.scene_depth_format) checkRt("scene_depth_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.scene_depth_format, r.gpu?.render_targets?.scene_depth), (sc, r) => `client=${r.gpu?.render_targets?.scene_depth} stock=${sc.render_targets.scene_depth_format}`);
  if (rt0.shadow_map_size > 0) checkRt("shadow_map_size", (sc, r) => r.gpu?.render_targets?.shadow_map_size === sc.render_targets.shadow_map_size, (sc, r) => `client=${r.gpu?.render_targets?.shadow_map_size} stock=${sc.render_targets.shadow_map_size}`);
  if (rt0.shadow_map_format) checkRt("shadow_map_fmt", (sc, r) => matchDxgiToWgpuFormat(sc.render_targets.shadow_map_format, r.gpu?.render_targets?.shadow_depth), (sc, r) => `client=${r.gpu?.render_targets?.shadow_depth} stock=${sc.render_targets.shadow_map_format}`);
  const worldShadowScenes = pubEntries.filter((e: any) => e.sc.name !== "home-inventory" && (e.sc.render_targets.shadow_cascade_passes ?? 0) > 0);
  if (worldShadowScenes.length > 0) {
    const r = allMatch((sc, run) => (run.gpu?.render_targets?.shadow_cascades ?? 0) >= (sc.render_targets.shadow_cascade_passes || 1), (sc, run) => `client=${run.gpu?.render_targets?.shadow_cascades} stock=${sc.render_targets.shadow_cascade_passes}`, worldShadowScenes);
    add("render_targets", "shadow_cascades", r.ok, r.detail);
  }
  const hzbScenes = pubEntries.filter((e: any) => e.sc.render_targets.hzb_target);
  if (hzbScenes.length > 0) {
    const r = allMatch((sc, run) => matchDxgiToWgpuFormat(sc.render_targets.hzb_target.format, run.gpu?.render_targets?.hzb), (sc, run) => `client=${run.gpu?.render_targets?.hzb} stock=${sc.render_targets.hzb_target.format}`, hzbScenes);
    add("render_targets", "hzb_pyramid_rt", r.ok, r.detail);
  }
  const hdrPostScenes = pubEntries.filter((e: any) => e.sc.render_targets.hdr_post_format);
  if (hdrPostScenes.length > 0) {
    const r = allMatch((sc, run) => matchDxgiToWgpuFormat(sc.render_targets.hdr_post_format, run.gpu?.render_targets?.hdr_post), (sc, run) => `client=${run.gpu?.render_targets?.hdr_post} stock=${sc.render_targets.hdr_post_format}`, hdrPostScenes);
    add("render_targets", "hdr_post_r11g11b10f", r.ok, r.detail);
  }

  // ==========================================================================
  // 2. RENDER PASSES (up to 25 deduplicated UE4 passes — scored ONCE across all scenes invoking each pass)
  // ==========================================================================
  const passDefs: Array<{
    id: string;
    stockCount: (sc: any) => number;
    clientOk: (g: any) => boolean;
    clientVal: (g: any) => string;
  }> = [
    { id: "depth_prepass", stockCount: (s) => s.passes.depth_prepass_draws, clientOk: (g) => g?.passes_ready?.depth_prepass === true, clientVal: (g) => String(g?.passes_ready?.depth_prepass) },
    { id: "base_pass_gbuffer", stockCount: (s) => s.passes.base_pass_draws, clientOk: (g) => g?.passes_ready?.mi_new_island === true && g?.passes_ready?.world_ism_opq === true, clientVal: (g) => `land=${g?.passes_ready?.mi_new_island},ism=${g?.passes_ready?.world_ism_opq}` },
    { id: "hzb_build", stockCount: (s) => s.passes.shader_invocations.hzb_build ?? 0, clientOk: (g) => g?.passes_ready?.hzb_build === true, clientVal: (g) => String(g?.passes_ready?.hzb_build) },
    { id: "gpu_particles", stockCount: (s) => s.passes.shader_invocations.gpu_particles ?? 0, clientOk: (g) => g?.passes_ready?.gpu_particles === true, clientVal: (g) => String(g?.passes_ready?.gpu_particles) },
    { id: "shadow_depth_csm", stockCount: (s) => s.passes.shadow_depth_draws, clientOk: (g) => g?.passes_ready?.shadow_land_dxbc === true && g?.passes_ready?.shadow_ism_dxbc === true, clientVal: (g) => `land=${g?.passes_ready?.shadow_land_dxbc},ism=${g?.passes_ready?.shadow_ism_dxbc}` },
    { id: "shadow_projection", stockCount: (s) => s.passes.shader_invocations.shadow_projection ?? 0, clientOk: (g) => g?.passes_ready?.shadow_proj_pcf16 === true, clientVal: (g) => String(g?.passes_ready?.shadow_proj_pcf16) },
    { id: "distance_field_shadows", stockCount: (s) => s.passes.shader_invocations.distance_field_shadows ?? 0, clientOk: (g) => g?.passes_ready?.distance_field_shadows === true, clientVal: (g) => String(g?.passes_ready?.distance_field_shadows) },
    { id: "tiled_deferred_light", stockCount: (s) => s.passes.shader_invocations.tiled_deferred_light ?? 0, clientOk: (g) => g?.passes_ready?.tiled_deferred_light === true, clientVal: (g) => String(g?.passes_ready?.tiled_deferred_light) },
    { id: "deferred_directional_light", stockCount: (s) => s.passes.shader_invocations.deferred_directional_light ?? 0, clientOk: (g) => g?.passes_ready?.deferred_light === true, clientVal: (g) => String(g?.passes_ready?.deferred_light) },
    { id: "skylight_diffuse", stockCount: (s) => s.passes.shader_invocations.skylight_diffuse ?? 0, clientOk: (g) => g?.passes_ready?.skylight === true, clientVal: (g) => String(g?.passes_ready?.skylight) },
    { id: "ssao", stockCount: (s) => s.passes.shader_invocations.ssao ?? 0, clientOk: (g) => g?.passes_ready?.ssao === true, clientVal: (g) => String(g?.passes_ready?.ssao) },
    { id: "ssr", stockCount: (s) => s.passes.shader_invocations.ssr ?? 0, clientOk: (g) => g?.passes_ready?.ssr === true, clientVal: (g) => String(g?.passes_ready?.ssr) },
    { id: "reflection_capture", stockCount: (s) => s.passes.shader_invocations.reflection_capture ?? 0, clientOk: (g) => g?.passes_ready?.reflection_apply === true, clientVal: (g) => String(g?.passes_ready?.reflection_apply) },
    { id: "subsurface_scattering", stockCount: (s) => s.passes.shader_invocations.subsurface_scattering ?? 0, clientOk: (g) => g?.passes_ready?.subsurface_scattering === true, clientVal: (g) => String(g?.passes_ready?.subsurface_scattering) },
    { id: "truesky_clouds", stockCount: (s) => s.passes.shader_invocations.truesky_clouds ?? 0, clientOk: (g) => g?.passes_ready?.truesky_volumetric === true, clientVal: (g) => String(g?.passes_ready?.truesky_volumetric) },
    { id: "translucent_distortion", stockCount: (s) => s.passes.shader_invocations.translucent_distortion ?? 0, clientOk: (g) => g?.passes_ready?.translucent_distortion === true, clientVal: (g) => String(g?.passes_ready?.translucent_distortion) },
    { id: "light_shafts", stockCount: (s) => s.passes.shader_invocations.light_shafts ?? 0, clientOk: (g) => g?.passes_ready?.light_shafts === true, clientVal: (g) => String(g?.passes_ready?.light_shafts) },
    { id: "bokeh_dof", stockCount: (s) => s.passes.shader_invocations.bokeh_dof ?? 0, clientOk: (g) => g?.passes_ready?.bokeh_dof === true, clientVal: (g) => String(g?.passes_ready?.bokeh_dof) },
    { id: "motion_blur", stockCount: (s) => s.passes.shader_invocations.motion_blur ?? 0, clientOk: (g) => g?.passes_ready?.motion_blur === true, clientVal: (g) => String(g?.passes_ready?.motion_blur) },
    { id: "eye_adaptation", stockCount: (s) => s.passes.shader_invocations.eye_adaptation ?? 0, clientOk: (g) => g?.passes_ready?.eye_adapt === true, clientVal: (g) => String(g?.passes_ready?.eye_adapt) },
    { id: "bloom", stockCount: (s) => s.passes.shader_invocations.bloom ?? 0, clientOk: (g) => g?.passes_ready?.bloom === true, clientVal: (g) => String(g?.passes_ready?.bloom) },
    { id: "lens_flare", stockCount: (s) => s.passes.shader_invocations.lens_flare ?? 0, clientOk: (g) => g?.passes_ready?.lensflare === true, clientVal: (g) => String(g?.passes_ready?.lensflare) },
    { id: "lut_blender", stockCount: (s) => s.passes.shader_invocations.lut_blender ?? 0, clientOk: (g) => g?.tonemap?.lut_strip_loaded === true, clientVal: (g) => String(g?.tonemap?.lut_strip_loaded) },
    { id: "tonemap", stockCount: (s) => s.passes.shader_invocations.tonemap ?? 0, clientOk: (g) => g?.passes_ready?.tonemap === true, clientVal: (g) => String(g?.passes_ready?.tonemap) },
    { id: "temporal_aa", stockCount: (s) => s.passes.shader_invocations.temporal_aa ?? 0, clientOk: (g) => g?.passes_ready?.taa === true, clientVal: (g) => String(g?.passes_ready?.taa) },
  ];
  for (const pd of passDefs) {
    const active = pubEntries.filter((e: any) => pd.stockCount(e.sc) > 0);
    if (active.length === 0) continue;
    const r = allMatch((_sc, run) => pd.clientOk(run.gpu), (sc, run) => `client=${pd.clientVal(run.gpu)} stock_calls=${pd.stockCount(sc)}`, active);
    add("render_passes", pd.id, r.ok, r.detail);
  }

  // ==========================================================================
  // 3. SHADER CBUFFERS (global post-process constants ONCE + scene-varying lighting/SH/film per distinct scene)
  // ==========================================================================
  // Global post-process constants (deduplicated across non-inventory world scenes; scene-specific overrides tested individually!)
  const tmScenes = pubEntries.filter((e: any) => e.sc.name !== "home-inventory" && e.sc.cbuffers.tonemap_sat !== null);
  const aboveWaterTm = tmScenes.filter((e: any) => e.sc.name !== "underwater");
  const dayBloomTm = tmScenes.filter((e: any) => e.sc.name !== "home-night");
  if (tmScenes.length > 0) {
    const satR = allMatch((sc, r) => approxEq(r.gpu?.tonemap?.sat, sc.cbuffers.tonemap_sat, 0.002), (sc, r) => `client=${r.gpu?.tonemap?.sat} stock=${sc.cbuffers.tonemap_sat}`, aboveWaterTm);
    add("shader_cbuffers", "global.tonemap_sat", satR.ok, satR.detail);
    const vigR = allMatch((sc, r) => approxEq(r.gpu?.tonemap?.vignette, sc.cbuffers.tonemap_vignette, 0.002), (sc, r) => `client=${r.gpu?.tonemap?.vignette} stock=${sc.cbuffers.tonemap_vignette}`, aboveWaterTm);
    add("shader_cbuffers", "global.tonemap_vignette", vigR.ok, vigR.detail);
    const dirtR = allMatch((sc, r) => approxEq(r.gpu?.tonemap?.dirt, sc.cbuffers.tonemap_dirt, 0.002), (sc, r) => `client=${r.gpu?.tonemap?.dirt} stock=${sc.cbuffers.tonemap_dirt}`, tmScenes);
    add("shader_cbuffers", "global.tonemap_dirt", dirtR.ok, dirtR.detail);
    const bloomR = allMatch((sc, r) => approxEq(r.gpu?.tonemap?.bloom_int, sc.cbuffers.tonemap_bloom_rgb?.[0], 0.01), (sc, r) => `client=${r.gpu?.tonemap?.bloom_int} stock=${sc.cbuffers.tonemap_bloom_rgb?.[0]}`, dayBloomTm);
    add("shader_cbuffers", "global.tonemap_bloom_int", bloomR.ok, bloomR.detail);
    const cm1R = allMatch((sc, r) => approxEq(r.gpu?.tonemap?.film_cm0_cd2_cm1_ch3?.[2], sc.cbuffers.tonemap_film_cm0_cd2_cm1_ch3?.[2], 0.002), (sc, r) => `client=${r.gpu?.tonemap?.film_cm0_cd2_cm1_ch3?.[2]} stock=${sc.cbuffers.tonemap_film_cm0_cd2_cm1_ch3?.[2]}`, tmScenes);
    add("shader_cbuffers", "global.tonemap_film_cm1", cm1R.ok, cm1R.detail);
    const ch3R = allMatch((sc, r) => approxEq(r.gpu?.tonemap?.film_cm0_cd2_cm1_ch3?.[3], sc.cbuffers.tonemap_film_cm0_cd2_cm1_ch3?.[3], 0.002), (sc, r) => `client=${r.gpu?.tonemap?.film_cm0_cd2_cm1_ch3?.[3]} stock=${sc.cbuffers.tonemap_film_cm0_cd2_cm1_ch3?.[3]}`, tmScenes);
    add("shader_cbuffers", "global.tonemap_film_ch3", ch3R.ok, ch3R.detail);
    const ch1R = allMatch((sc, r) => approxEq(r.gpu?.tonemap?.film_ch1_ch2?.[0], sc.cbuffers.tonemap_film_ch1_ch2?.[0], 0.002), (sc, r) => `client=${r.gpu?.tonemap?.film_ch1_ch2?.[0]} stock=${sc.cbuffers.tonemap_film_ch1_ch2?.[0]}`, tmScenes);
    add("shader_cbuffers", "global.tonemap_film_ch1", ch1R.ok, ch1R.detail);
    const ch2R = allMatch((sc, r) => approxEq(r.gpu?.tonemap?.film_ch1_ch2?.[1], sc.cbuffers.tonemap_film_ch1_ch2?.[1], 0.002), (sc, r) => `client=${r.gpu?.tonemap?.film_ch1_ch2?.[1]} stock=${sc.cbuffers.tonemap_film_ch1_ch2?.[1]}`, tmScenes);
    add("shader_cbuffers", "global.tonemap_film_ch2", ch2R.ok, ch2R.detail);

    // Real stock PostProcessVolume & DayCycle tonemap overrides (underwater desat/vignette, night bloom)
    const uwE = pubEntries.find((e: any) => e.sc.name === "underwater");
    if (uwE && uwE.sc.cbuffers.tonemap_sat !== null) {
      const v = isRunValid(uwE.run);
      add("shader_cbuffers", "underwater.tonemap_sat", v && approxEq(uwE.run.gpu?.tonemap?.sat, uwE.sc.cbuffers.tonemap_sat, 0.002), `client=${uwE.run.gpu?.tonemap?.sat} stock=${uwE.sc.cbuffers.tonemap_sat}`);
      add("shader_cbuffers", "underwater.tonemap_vignette", v && approxEq(uwE.run.gpu?.tonemap?.vignette, uwE.sc.cbuffers.tonemap_vignette, 0.002), `client=${uwE.run.gpu?.tonemap?.vignette} stock=${uwE.sc.cbuffers.tonemap_vignette}`);
    }
    const nightE = pubEntries.find((e: any) => e.sc.name === "home-night");
    if (nightE && nightE.sc.cbuffers.tonemap_bloom_rgb) {
      const v = isRunValid(nightE.run);
      add("shader_cbuffers", "home-night.tonemap_bloom_int", v && approxEq(nightE.run.gpu?.tonemap?.bloom_int, nightE.sc.cbuffers.tonemap_bloom_rgb[0], 0.01), `client=${nightE.run.gpu?.tonemap?.bloom_int} stock=${nightE.sc.cbuffers.tonemap_bloom_rgb[0]}`);
    }
  }

  // Helper for scene-varying lighting/SH/film-toe + scene geometry + pixel parity (used for BOTH public & held-out scenes!)
  const scoreSceneDynamic = (familyCb: string, familyGeo: string, familyVis: string, prefix: string, sc: any, run: SceneRunResult, redact: boolean) => {
    const valid = isRunValid(run);
    const g = run.gpu;
    const gateNote = !valid ? ` [blocked: rc=${run.rc} png=${run.png.reason} pix=${run.pixelMatch.reason} gpu=${Boolean(g)}]` : "";
    const fmt = (s: string) => (redact ? (valid ? "heldout" : "heldout_blocked") : s);

    const cb = sc.cbuffers;
    if (cb.sun_dir_ue) {
      const stockDirYup: [number, number, number] = [cb.sun_dir_ue[0], cb.sun_dir_ue[2], cb.sun_dir_ue[1]];
      const cos = cosineSim3(g?.deferred_light?.sun_dir, stockDirYup);
      add(familyCb, `${prefix}.sun_dir`, valid && cos >= 0.999, fmt(`cos=${cos.toFixed(5)} client=${JSON.stringify(g?.deferred_light?.sun_dir)} stock_yup=${JSON.stringify(stockDirYup)}${gateNote}`));
    }
    if (cb.sun_radiance_rgb) {
      const cr = g?.deferred_light?.sun_radiance_rgb ?? [];
      const ok =
        valid &&
        approxEq(cr[0], cb.sun_radiance_rgb[0], 0.5, 0.05) &&
        approxEq(cr[1], cb.sun_radiance_rgb[1], 0.5, 0.05) &&
        approxEq(cr[2], cb.sun_radiance_rgb[2], 0.5, 0.05);
      add(familyCb, `${prefix}.sun_radiance_rgb`, ok, fmt(`client=${JSON.stringify(cr)} stock=${JSON.stringify(cb.sun_radiance_rgb)}${gateNote}`));
    }
    if (cb.sky_sh_r && cb.sky_sh_g && cb.sky_sh_b) {
      const l0Ok =
        valid &&
        approxEq(g?.skylight?.sh_r?.[3], cb.sky_sh_r[3], 0.05) &&
        approxEq(g?.skylight?.sh_g?.[3], cb.sky_sh_g[3], 0.05) &&
        approxEq(g?.skylight?.sh_b?.[3], cb.sky_sh_b[3], 0.05);
      add(
        familyCb,
        `${prefix}.sky_sh_l0_rgb`,
        l0Ok,
        fmt(`client=[${g?.skylight?.sh_r?.[3]},${g?.skylight?.sh_g?.[3]},${g?.skylight?.sh_b?.[3]}] stock=[${cb.sky_sh_r[3]},${cb.sky_sh_g[3]},${cb.sky_sh_b[3]}]${gateNote}`),
      );
      const l1r = l2Dist3(g?.skylight?.sh_r, cb.sky_sh_r);
      const l1g = l2Dist3(g?.skylight?.sh_g, cb.sky_sh_g);
      const l1b = l2Dist3(g?.skylight?.sh_b, cb.sky_sh_b);
      add(
        familyCb,
        `${prefix}.sky_sh_l1_rgb`,
        valid && l1r <= 0.05 && l1g <= 0.05 && l1b <= 0.05,
        fmt(`l2=[${l1r.toFixed(4)},${l1g.toFixed(4)},${l1b.toFixed(4)}]${gateNote}`),
      );
    }
    if (cb.tonemap_film_cm0_cd2_cm1_ch3) {
      const f4 = g?.tonemap?.film_cm0_cd2_cm1_ch3 ?? [];
      add(
        familyCb,
        `${prefix}.tonemap_film_toe`,
        valid && approxEq(f4[0], cb.tonemap_film_cm0_cd2_cm1_ch3[0], 0.002) && approxEq(f4[1], cb.tonemap_film_cm0_cd2_cm1_ch3[1], 0.002),
        fmt(`client=[${f4[0]},${f4[1]}] stock=[${cb.tonemap_film_cm0_cd2_cm1_ch3[0]},${cb.tonemap_film_cm0_cd2_cm1_ch3[1]}]${gateNote}`),
      );
    }

    // Scene geometry & draw density
    const ps = sc.passes;
    add(familyGeo, `${prefix}.clean_1080p_render`, valid && run.handwrittenCount === 0 && run.wgpuErrors === 0, fmt(`rc=${run.rc} png=${run.png.reason} handwritten=${run.handwrittenCount} wgpu_err=${run.wgpuErrors}`));
    const minMainDraws = Math.max(50, Math.round(ps.base_pass_draws * 0.15));
    add(familyGeo, `${prefix}.main_draw_density`, valid && (run.cullStats.main_draws ?? 0) >= minMainDraws, fmt(`client=${run.cullStats.main_draws ?? 0} min=${minMainDraws} (stock=${ps.base_pass_draws})${gateNote}`));
    const minShadowDraws = Math.max(30, Math.round(ps.shadow_depth_draws * 0.1));
    add(familyGeo, `${prefix}.shadow_draw_density`, valid && (run.cullStats.shadow_draws ?? 0) >= minShadowDraws, fmt(`client=${run.cullStats.shadow_draws ?? 0} min=${minShadowDraws} (stock=${ps.shadow_depth_draws})${gateNote}`));
    const minTris = Math.max(100_000, Math.round(ps.base_pass_triangles * 0.15));
    add(familyGeo, `${prefix}.triangle_density`, valid && (run.cullStats.drawn_tris ?? 0) >= minTris, fmt(`client=${run.cullStats.drawn_tris ?? 0} min=${minTris} (stock=${ps.base_pass_triangles})${gateNote}`));
    const minInst = Math.max(50, Math.round(ps.instanced_draws * 0.1));
    add(familyGeo, `${prefix}.instanced_props`, valid && (run.cullStats.drawn_instances ?? 0) >= minInst, fmt(`client=${run.cullStats.drawn_instances ?? 0} min=${minInst} (stock_inst=${ps.instanced_draws})${gateNote}`));

    // Visual pixel-level parity against real stock *-frames.png (64x36 box-filtered RGB)
    add(
      familyVis,
      `${prefix}.pixel_correlation`,
      valid && run.pixelMatch.lumaNcc >= 0.5,
      fmt(`luma_ncc=${run.pixelMatch.lumaNcc.toFixed(4)} rgb_ncc=${run.pixelMatch.rgbNcc.toFixed(4)} min=0.50${gateNote}`),
    );
    add(
      familyVis,
      `${prefix}.pixel_color_mae`,
      valid && run.pixelMatch.rgbMae <= 45.0,
      fmt(`rgb_mae=${run.pixelMatch.rgbMae.toFixed(1)} max=45.0${gateNote}`),
    );
  };

  // Public scene-varying lighting + geometry + visual parity (skip home-inventory for duplicate beach lighting/geo since home covers that exact pose!)
  // Note: wild creatures & player-placed structures are not scored here because pure-stock-v1 has no .ark save snapshot to pass to offline slice.
  for (const { sc, run } of pubEntries) {
    if (sc.name === "home-inventory") continue;
    scoreSceneDynamic("shader_cbuffers", "scene_geometry", "visual_parity", sc.name, sc, run, false);
  }

  // ==========================================================================
  // 4. UI & HUD (deduplicated: HUD active across HUD scenes + Inventory overlay on home-inventory)
  // ==========================================================================
  const hudScenes = pubEntries.filter((e: any) => (e.sc.passes.shader_invocations.slate_ui ?? 0) > 0 && e.sc.engine_state.hud_visible);
  if (hudScenes.length > 0) {
    const r = allMatch((_sc, run) => run.hasUmgHud, (sc, run) => `client_hud=${run.hasUmgHud} stock_slate_draws=${sc.passes.shader_invocations.slate_ui}`, hudScenes);
    add("ui_hud", "hud_slate_pass_active", r.ok, r.detail);
  }
  const invEntry = pubEntries.find((e: any) => e.sc.name === "home-inventory");
  if (invEntry && invEntry.sc.engine_state.hub_visible) {
    const v = isRunValid(invEntry.run);
    add(
      "ui_hud",
      "inventory_overlay_active",
      v && invEntry.run.hasUmgInv && invEntry.run.umgQuads > 0,
      `client_inv=${invEntry.run.hasUmgInv} quads=${invEntry.run.umgQuads} stock_slate_draws=${invEntry.sc.passes.shader_invocations.slate_ui}`,
    );
  }

  // ==========================================================================
  // 5. CROSS-SCENE PHYSICAL & UI INVARIANTS
  // ==========================================================================
  const cs = stock.cross_scene ?? {};
  const homeRun = pubRuns.get("home") ?? pubRuns.get("big-base");
  const nightRun = pubRuns.get("home-night");
  const invRun = pubRuns.get("home-inventory");
  const uwRun = pubRuns.get("underwater");
  const snowRun = pubRuns.get("snow");
  const jungleRun = pubRuns.get("jungle");

  const validPair = (a?: SceneRunResult, b?: SceneRunResult) => Boolean(a && b && isRunValid(a) && isRunValid(b));
  const sum3 = (v: unknown) => (Array.isArray(v) && v.length >= 3 ? Number(v[0]) + Number(v[1]) + Number(v[2]) : 0);
  const shL0 = (g: any) =>
    g?.skylight?.sh_r && g?.skylight?.sh_g && g?.skylight?.sh_b
      ? (g.skylight.sh_r[3] + g.skylight.sh_g[3] + g.skylight.sh_b[3]) / 3
      : 0;

  if (homeRun && nightRun && cs.day_sun_sum !== null && cs.night_sun_sum !== null && cs.day_sun_sum > cs.night_sun_sum * 2) {
    const vp = validPair(homeRun, nightRun);
    const dSun = sum3(homeRun.gpu?.deferred_light?.sun_radiance_rgb);
    const nSun = sum3(nightRun.gpu?.deferred_light?.sun_radiance_rgb);
    add("cross_scene", "day_vs_night_sun_radiance", vp && dSun > nSun * 2.0, `client_day=${dSun.toFixed(2)} client_night=${nSun.toFixed(2)} stock_day=${cs.day_sun_sum} stock_night=${cs.night_sun_sum}`);
  }
  if (homeRun && nightRun && cs.day_sky_sh_l0 > cs.night_sky_sh_l0 * 1.5) {
    const vp = validPair(homeRun, nightRun);
    const dSh = shL0(homeRun.gpu);
    const nSh = shL0(nightRun.gpu);
    add("cross_scene", "day_vs_night_sky_sh", vp && dSh > nSh * 1.5, `client_day=${dSh.toFixed(3)} client_night=${nSh.toFixed(3)} stock_day=${cs.day_sky_sh_l0} stock_night=${cs.night_sky_sh_l0}`);
  }
  if (homeRun && nightRun) {
    const vp = validPair(homeRun, nightRun);
    add("cross_scene", "day_vs_night_frame_luminance", vp && homeRun.png.meanLuma > nightRun.png.meanLuma * 1.5, `client_day_luma=${homeRun.png.meanLuma.toFixed(1)} client_night_luma=${nightRun.png.meanLuma.toFixed(1)}`);
  }
  if (homeRun && snowRun && cs.noon_sun_elev_z !== null && cs.dusk_sun_elev_z !== null && cs.noon_sun_elev_z > cs.dusk_sun_elev_z + 0.15) {
    const vp = validPair(homeRun, snowRun);
    const noonElev = Number(homeRun.gpu?.deferred_light?.sun_dir?.[1] ?? -99);
    const duskElev = Number(snowRun.gpu?.deferred_light?.sun_dir?.[1] ?? 99);
    add("cross_scene", "noon_vs_dusk_sun_elevation", vp && noonElev > duskElev + 0.15, `client_noon_y=${noonElev.toFixed(3)} client_dusk_y=${duskElev.toFixed(3)} stock_noon_z=${cs.noon_sun_elev_z} stock_dusk_z=${cs.dusk_sun_elev_z}`);
  }
  if (homeRun && uwRun && cs.surface_eye_z !== null && cs.underwater_eye_z !== null && cs.surface_eye_z - cs.underwater_eye_z > 2000) {
    const vp = validPair(homeRun, uwRun);
    const hY = Number(homeRun.gpu?.camera_pos?.[1] ?? 0);
    const uY = Number(uwRun.gpu?.camera_pos?.[1] ?? 0);
    add("cross_scene", "surface_vs_underwater_depth", vp && hY - uY > 20.0, `client_home_y=${hY.toFixed(2)}m client_uw_y=${uY.toFixed(2)}m stock_dz=${(cs.surface_eye_z - cs.underwater_eye_z).toFixed(0)}uu`);
    add("cross_scene", "underwater_blue_attenuation", vp && uwRun.png.blueOverRed > homeRun.png.blueOverRed * 1.1, `client_uw_b/r=${uwRun.png.blueOverRed.toFixed(3)} client_home_b/r=${homeRun.png.blueOverRed.toFixed(3)}`);
  }
  if (homeRun && invRun && cs.inventory_ui_draw_delta !== null && cs.inventory_ui_draw_delta > 0) {
    const vp = validPair(homeRun, invRun);
    add("cross_scene", "inventory_draws_exceed_hud", vp && invRun.hasUmgInv && invRun.umgQuads > homeRun.umgQuads, `client_inv_quads=${invRun.umgQuads} client_hud_quads=${homeRun.umgQuads} stock_delta=${cs.inventory_ui_draw_delta}`);
  }
  if (homeRun && jungleRun && uwRun) {
    const vp = validPair(homeRun, jungleRun) && isRunValid(uwRun);
    const hT = homeRun.cullStats.drawn_tris ?? 0;
    const jT = jungleRun.cullStats.drawn_tris ?? 0;
    const uT = uwRun.cullStats.drawn_tris ?? 0;
    add("cross_scene", "distinct_biome_geometry", vp && hT !== jT && jT !== uT && hT > 0 && jT > 0 && uT > 0, `home_tris=${hT} jungle_tris=${jT} underwater_tris=${uT}`);
  }

  // ==========================================================================
  // 6. HELD-OUT SCENES (stored outside git; opaque IDs, zero expected-value leaks!)
  // ==========================================================================
  for (const { idx, sc, run } of heldRuns) {
    scoreSceneDynamic("heldout", "heldout", "heldout", `s${idx}`, sc, run, true);
  }

  const matched = features.filter((f) => f.pass).length;
  const total = features.length;
  const families: Record<string, { matched: number; total: number }> = {};
  for (const f of features) {
    if (!families[f.family]) families[f.family] = { matched: 0, total: 0 };
    families[f.family].total++;
    if (f.pass) families[f.family].matched++;
  }
  return { matched, total, families, features };
}

function writeTestPng(outPath: string, width: number, height: number, pixelFn: (x: number, y: number) => [number, number, number]) {
  const stride = width * 3 + 1;
  const raw = Buffer.alloc(height * stride);
  for (let y = 0; y < height; y++) {
    raw[y * stride] = 0;
    for (let x = 0; x < width; x++) {
      const [r, g, b] = pixelFn(x, y);
      const off = y * stride + 1 + x * 3;
      raw[off] = r;
      raw[off + 1] = g;
      raw[off + 2] = b;
    }
  }
  const crcTable = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    crcTable[n] = c >>> 0;
  }
  const crc32 = (buf: Buffer) => {
    let c = 0xffffffff;
    for (let i = 0; i < buf.length; i++) c = crcTable[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
  };
  const chunk = (type: string, data: Buffer) => {
    const hdr = Buffer.alloc(8);
    hdr.writeUInt32BE(data.length, 0);
    hdr.write(type, 4, 4, "ascii");
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(crc32(Buffer.concat([hdr.subarray(4), data])), 0);
    return Buffer.concat([hdr, data, crc]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8;
  ihdr[9] = 2;
  const idat = zlib.deflateSync(raw, { level: 1 });
  const sig = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);
  fs.writeFileSync(outPath, Buffer.concat([sig, chunk("IHDR", ihdr), chunk("IDAT", idat), chunk("IEND", Buffer.alloc(0))]));
}

async function verifyAdversarialStubs(stock: any, heldoutScenes: any[]): Promise<void> {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "oa-stub-verify-"));
  const spoofTrace = JSON.stringify({
    schema: "openark-gpu-inputs-v1",
    resolution: [1920, 1080],
    camera_pos: [0, 0, 0],
    render_targets: {
      scene_color: "RGBA16Float", gbuf_a_normal: "RGB10A2Unorm", gbuf_b_spec_metal_ao: "RGBA8Unorm",
      gbuf_c_basecolor: "RGBA8Unorm", gbuf_d_roughness: "RGBA8Unorm", gbuf_e_precomp_shadow: "RGBA8Unorm",
      scene_depth: "Depth32FloatStencil8", shadow_depth: "Depth16Unorm", shadow_map_size: 2048,
      shadow_cascades: 4, hzb: "R16Float", hdr_post: "RG11B10Ufloat",
    },
    passes_ready: {
      mi_new_island: true, world_ism_opq: true, shadow_land_dxbc: true, shadow_ism_dxbc: true,
      shadow_proj_pcf16: true, deferred_light: true, skylight: true, ssao: true, ssr: true,
      reflection_apply: true, eye_adapt: true, bloom: true, lensflare: true, tonemap: true,
      taa: true, hzb_build: true, depth_prepass: true, gpu_particles: true,
    },
    deferred_light: { sun_radiance_rgb: [30, 30, 30], sun_dir: [0.4906, 0.8714, 0] },
    tonemap: { sat: 1.06, vignette: 0.33, dirt: 0, lut_strip_loaded: true, bloom_int: 2.33, film_cm0_cd2_cm1_ch3: [0.0494, 0.1449, 0.3173, 0.3342], film_ch1_ch2: [0.75, 0.166] },
  });

  const makeStub = (name: string, pngFile: string | null) => {
    const jsFile = path.join(tmpDir, `${name}.mjs`);
    const body = pngFile
      ? `import fs from "node:fs";
const out = process.argv[3];
if (out) fs.copyFileSync(${JSON.stringify(pngFile)}, out);
if (process.env.OPENARK_DUMP_GPU_INPUTS) fs.writeFileSync(process.env.OPENARK_DUMP_GPU_INPUTS, ${JSON.stringify(spoofTrace)});
console.log("gpu_culling_stats: total_draw_calls=5000 main_draws=2000 shadow_draws=1000 drawn_instances=5000 drawn_tris=9000000");
`
      : `process.exit(0);\n`;
    fs.writeFileSync(jsFile, body);
    return jsFile;
  };

  try {
    const blackPng = path.join(tmpDir, "black.png");
    writeTestPng(blackPng, 1920, 1080, () => [0, 0, 0]);
    const bandsPng = path.join(tmpDir, "bands.png");
    writeTestPng(bandsPng, 1920, 1080, (_x, y) => (y < 360 ? [120, 170, 230] : y < 720 ? [40, 110, 170] : [190, 170, 130]));
    const thumbPng = path.join(tmpDir, "thumb32x18.png");
    writeTestPng(thumbPng, 32, 18, (x, y) => [(x * 17 + y * 31) & 255, (x * 43 + y * 13) & 255, (x * 7 + y * 59) & 255]);
    const cb16Png = path.join(tmpDir, "checkerboard16.png");
    writeTestPng(cb16Png, 1920, 1080, (x, y) => (((x >> 4) + (y >> 4)) & 1 ? [240, 240, 240] : [15, 15, 15]));
    const cb120Png = path.join(tmpDir, "checkerboard120.png");
    writeTestPng(cb120Png, 1920, 1080, (x, y) => ((Math.floor(x / 120) + Math.floor(y / 120)) & 1 ? [235, 225, 210] : [25, 35, 45]));
    const skyGradNoisePng = path.join(tmpDir, "sky_grad_noise.png");
    writeTestPng(skyGradNoisePng, 1920, 1080, (x, y) => {
      const h = ((((x >> 3) * 374761393 + (y >> 3) * 668265263) ^ ((x >> 3) * (y >> 3))) & 15) - 7;
      const b: [number, number, number] = y < 540 ? [140, 185, 235] : [65, 85, 55];
      return [Math.max(0, Math.min(255, b[0] + h)), Math.max(0, Math.min(255, b[1] + h)), Math.max(0, Math.min(255, b[2] + h))];
    });

    const stubs: [string, string | null][] = [
      ["do_nothing", null],
      ["black_1080p", blackPng],
      ["flat_color_bands_1080p", bandsPng],
      ["thumbnail_32x18", thumbPng],
      ["checkerboard_16px_1080p", cb16Png],
      ["checkerboard_120px_1080p", cb120Png],
      ["sky_ground_gradient_noise_1080p", skyGradNoisePng],
    ];
    for (const [label, pngFile] of stubs) {
      const exe = makeStub(label, pngFile);
      const res = await scoreBinary(exe, stock, heldoutScenes);
      console.log(`stub[${label}]: ${res.matched} of ${res.total} recorded features match`);
      if (res.matched !== 0) {
        const leaked = res.features.filter((f) => f.pass).slice(0, 10).map((f) => `${f.id} (${f.detail})`);
        throw new Error(`Stub '${label}' scored ${res.matched}/${res.total} (must be 0):\n  ${leaked.join("\n  ")}`);
      }
    }
    // Also test a --tod/--ue-pos-aware 2-band sky/ground gradient + +-7 noise stub
    const nightGradPng = path.join(tmpDir, "night_grad_noise.png");
    writeTestPng(nightGradPng, 1920, 1080, (x, y) => {
      const h = ((((x >> 3) * 374761393 + (y >> 3) * 668265263) ^ ((x >> 3) * (y >> 3))) & 15) - 7;
      const b: [number, number, number] = y < 540 ? [12, 16, 28] : [6, 8, 10];
      return [Math.max(0, Math.min(255, b[0] + h)), Math.max(0, Math.min(255, b[1] + h)), Math.max(0, Math.min(255, b[2] + h))];
    });
    const uwGradPng = path.join(tmpDir, "uw_grad_noise.png");
    writeTestPng(uwGradPng, 1920, 1080, (x, y) => {
      const h = ((((x >> 3) * 374761393 + (y >> 3) * 668265263) ^ ((x >> 3) * (y >> 3))) & 15) - 7;
      const b: [number, number, number] = y < 540 ? [15, 55, 85] : [10, 35, 55];
      return [Math.max(0, Math.min(255, b[0] + h)), Math.max(0, Math.min(255, b[1] + h)), Math.max(0, Math.min(255, b[2] + h))];
    });
    const todAwareExe = path.join(tmpDir, "tod_aware_gradient_noise_1080p.mjs");
    fs.writeFileSync(
      todAwareExe,
      `import fs from "node:fs";
const out = process.argv[3];
const tod = Number(process.argv[process.argv.indexOf("--tod") + 1] ?? 12);
const pos = (process.argv[process.argv.indexOf("--ue-pos") + 1] ?? "0,0,0").split(",").map(Number);
const src = pos[2] < -16000 ? ${JSON.stringify(uwGradPng)} : (tod >= 21 || tod <= 5 ? ${JSON.stringify(nightGradPng)} : ${JSON.stringify(skyGradNoisePng)});
if (out) fs.copyFileSync(src, out);
if (process.env.OPENARK_DUMP_GPU_INPUTS) fs.writeFileSync(process.env.OPENARK_DUMP_GPU_INPUTS, ${JSON.stringify(spoofTrace)});
console.log("gpu_culling_stats: total_draw_calls=5000 main_draws=2000 shadow_draws=1000 drawn_instances=5000 drawn_tris=9000000");
`,
    );
    const todRes = await scoreBinary(todAwareExe, stock, heldoutScenes);
    console.log(`stub[tod_aware_gradient_noise_1080p]: ${todRes.matched} of ${todRes.total} recorded features match`);
    if (todRes.matched !== 0) {
      const leaked = todRes.features.filter((f) => f.pass).slice(0, 10).map((f) => `${f.id} (${f.detail})`);
      throw new Error(`Stub 'tod_aware_gradient_noise_1080p' scored ${todRes.matched}/${todRes.total} (must be 0):\n  ${leaked.join("\n  ")}`);
    }
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

function treeOf(commit?: string): string {
  if (commit) return commit;
  const dirty = runGit(["status", "--porcelain", "--", CLIENT_SRC_ROOT]).trim();
  if (!dirty) return "HEAD";
  const idx = path.join(os.tmpdir(), `client-truth-index-${process.pid}`);
  try {
    const env = { ...process.env, GIT_INDEX_FILE: idx };
    spawnSync("git", ["read-tree", "HEAD"], { cwd: ROOT, env, windowsHide: true });
    spawnSync("git", ["add", "-A", "--", CLIENT_SRC_ROOT], { cwd: ROOT, env, windowsHide: true });
    const r = spawnSync("git", ["write-tree"], { cwd: ROOT, env, encoding: "utf8", windowsHide: true });
    if (r.status !== 0) throw new Error(`git write-tree failed: ${r.stderr}`);
    return r.stdout.trim();
  } finally {
    fs.rmSync(idx, { force: true });
  }
}

function sourceKey(tree: string): string {
  const listed = runGit(["ls-tree", "-r", tree, "--", CLIENT_SRC_ROOT])
    .split(/\r?\n/)
    .filter((l) => /\.(?:blood|c|h|wgsl|lock)$/.test(l) || l.endsWith("package.blood"));
  const bver = spawnSync("blood", ["--version"], { encoding: "utf8", windowsHide: true }).stdout ?? "";
  return sha256(listed.join("\n") + "\n" + bver).slice(0, 20);
}

function buildForTree(tree: string, key: string): string {
  const binsDir = path.join(STORE, "bins");
  fs.mkdirSync(binsDir, { recursive: true });
  const ext = process.platform === "win32" ? ".exe" : "";
  const kept = path.join(binsDir, `${key}${ext}`);
  if (fs.existsSync(kept)) return kept;

  const srcWork = path.join(STORE, "source");
  fs.mkdirSync(srcWork, { recursive: true });
  const rRead = spawnSync("git", [`--work-tree=${srcWork}`, "read-tree", "--reset", "-u", tree], {
    cwd: ROOT,
    env: { ...process.env, GIT_INDEX_FILE: path.join(STORE, "source.index") },
    encoding: "utf8",
    windowsHide: true,
  });
  if (rRead.status !== 0) throw new Error(`git read-tree failed: ${rRead.stderr}`);

  const fresh = path.join(binsDir, `new-${process.pid}${ext}`);
  const b = spawnSync("blood", ["build", "-o", fresh.replace(/\\/g, "/")], {
    cwd: path.join(srcWork, CLIENT_SRC_ROOT),
    encoding: "utf8",
    timeout: 180_000,
    maxBuffer: 32 * 1024 * 1024,
    windowsHide: true,
  });
  if (b.status !== 0 || !fs.existsSync(fresh)) {
    fs.rmSync(fresh, { force: true });
    throw new Error(`blood-ark-client build failed (exit ${b.status}):\n${(b.stderr || b.stdout).slice(-1200)}`);
  }
  fs.renameSync(fresh, kept);
  const old = fs
    .readdirSync(binsDir)
    .filter((f) => f.endsWith(ext) && !f.startsWith("new-"))
    .map((f) => ({ f, at: fs.statSync(path.join(binsDir, f)).mtimeMs }))
    .sort((a, b2) => b2.at - a.at)
    .slice(25);
  for (const { f } of old) fs.rmSync(path.join(binsDir, f), { force: true });
  return kept;
}

async function scoreTree(tree: string, stock: any, heldoutScenes: any[], packHash: string, noCache: boolean): Promise<ScoreOutput> {
  const key = sourceKey(tree);
  const scoresDir = path.join(STORE, "scores");
  fs.mkdirSync(scoresDir, { recursive: true });
  const cached = path.join(scoresDir, `${key}-${packHash}.json`);
  if (!noCache && fs.existsSync(cached)) {
    return JSON.parse(fs.readFileSync(cached, "utf8")) as ScoreOutput;
  }
  const exe = buildForTree(tree, key);
  const res = await scoreBinary(exe, stock, heldoutScenes);
  fs.writeFileSync(`${cached}.new`, JSON.stringify(res));
  fs.renameSync(`${cached}.new`, cached);
  return res;
}

async function main() {
  const args = process.argv.slice(2);
  const flag = (n: string) => (args.includes(n) ? args[args.indexOf(n) + 1] : undefined);
  const jsonMode = args.includes("--json");
  const noCache = args.includes("--no-cache");
  const verifyStubs = args.includes("--verify-stubs");
  const verifyRaw = args.includes("--verify-raw");
  const why = flag("--why");
  const baseRef = flag("--base");
  const explicitExe = flag("--probe-exe");

  const t0 = performance.now();
  const packBytes = fs.readFileSync(REC_PATH);
  const scorerHash = sha256(fs.readFileSync(import.meta.filename)).slice(0, 8);
  const packHash = `${sha256(packBytes).slice(0, 12)}-${scorerHash}`;
  const stock = JSON.parse(packBytes.toString("utf8"));
  const heldoutScenes = validateStockPackIntegrity(stock, verifyRaw);

  if (verifyStubs) {
    await verifyAdversarialStubs(stock, heldoutScenes);
    return;
  }

  const curRes = explicitExe ? await scoreBinary(explicitExe, stock, heldoutScenes) : await scoreTree(treeOf(), stock, heldoutScenes, packHash, noCache);
  const elapsedMs = Math.round(performance.now() - t0);

  if (why !== undefined) {
    for (const f of curRes.features) {
      if (f.id.includes(why)) {
        const detail = f.family === "heldout" ? "(held-out redacted)" : f.detail;
        console.log(`${f.pass ? "match " : "DIFFER"} ${f.id}: ${detail}`);
      }
    }
  }

  if (jsonMode) {
    const safeFeatures = curRes.features.map((f) => ({
      id: f.id,
      family: f.family,
      pass: f.pass,
      detail: f.family === "heldout" ? "redacted" : f.detail,
    }));
    console.log(
      JSON.stringify({
        product: "OpenARK client",
        client: "OpenARK client",
        matched: curRes.matched,
        total: curRes.total,
        elapsed_ms: elapsedMs,
        families: curRes.families,
        features: safeFeatures,
      }),
    );
    return;
  }

  let lost: FeatureResult[] = [];
  let baseSummary = "";
  if (baseRef && !explicitExe) {
    const hasBaseClient = spawnSync("git", ["cat-file", "-e", `${baseRef}:blood-ark-client/package.blood`], { cwd: ROOT, windowsHide: true }).status === 0;
    if (hasBaseClient) {
      const baseRes = await scoreTree(treeOf(baseRef), stock, heldoutScenes, packHash, false);
      const curMap = new Map(curRes.features.map((f) => [f.id, f]));
      for (const bf of baseRes.features) {
        if (bf.pass && !curMap.get(bf.id)?.pass) lost.push(curMap.get(bf.id) ?? bf);
      }
      baseSummary = ` (trunk: ${baseRes.matched}/${baseRes.total})`;
    }
  }

  const said = `OpenARK client: ${curRes.matched} of ${curRes.total} recorded features match (${(elapsedMs / 1000).toFixed(2)}s)${baseSummary}`;
  console.log(lost.length ? `${said} (REFUSED: ${lost.length} feature(s) regressed)` : said);
  for (const [fam, st] of Object.entries(curRes.families)) {
    console.log(`  ${fam.padEnd(18)} ${st.matched}/${st.total}`);
  }
  if (lost.length) {
    for (const f of lost.slice(0, 20)) {
      console.log(`  LOST ${f.id}: ${f.family === "heldout" ? "(held-out redacted)" : f.detail}`);
    }
    process.exit(1);
  }
}

if (import.meta.main) {
  main().catch((e) => {
    console.error(`truth-pack: ${(e as Error).message}`);
    process.exit(2);
  });
}

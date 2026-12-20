// parity-oracle.ts — ASE Layer-3 exact-parity differential oracle (zero deps): 8x8 tile + 4x4 sub-quadrant perceptual diff calibrated on stock self-noise, temporal motion-delta parity, Layer-2 trap parser, DAG-aware O(log N) OPT_REGISTRY bisector.
// Same contract as ../asa-render/tools/parity-oracle.ts, adapted to ASE: BMP screenshots (`HighResShot` -> `FFileHelper::GenerateNextBitmapFilename` `%s%05i.bmp`),
// `ark-render-diag.jsonl` `kind:"invariant"` traps from crates/ark-render/src/invariants.rs, and `ARK_*` overrides read by crates/ark-render/src/opt_registry.rs.

import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { inflateSync } from "node:zlib";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_OPT_REGISTRY_RS = path.join(REPO_ROOT, "crates", "ark-render", "src", "opt_registry.rs");
/** Sidecar file the payload re-reads on every activation (`opt_registry::OVERRIDE_FILE_NAME`). */
export const OPT_OVERRIDE_FILE_NAME = "ark_opt_override.env";

import type {
  DecodedRgbaImage, MotionRegionResult, MotionRegionSpec, MotionTileCell, OptRegistryEntry, OptTier,
  ReloadScope, RgbaBuffer, StockNoiseFloor, TileDiffCell, TileDiffOptions, TileDiffResult,
} from "../../tools/kit/parity.ts";
export type {
  DecodedRgbaImage, MotionRegionResult, MotionRegionSpec, MotionTileCell, OptRegistryEntry, OptTier,
  ReloadScope, RgbaBuffer, StockNoiseFloor, TileDiffCell, TileDiffOptions, TileDiffResult,
};
import { calibrateStockNoiseFloor, computeMotionParityCore, computeTileDiff } from "../../tools/kit/parity.ts";
import { decodePngRgbaCore, perceptualColorError, roundNum, sortedPercentile, validateRgbaDimensions } from "../../tools/kit/parity-png.ts";
import { bisectCulpritOptCore, computeBisectSlice, evaluateAbaParityCore, evaluateParityGateCore } from "../../tools/kit/parity-bisect.ts";
export { calibrateStockNoiseFloor, computeTileDiff, perceptualColorError };

export interface MotionParityOptions {
  tileSize?: number;
  /** Stock per-tile inter-frame motion [0, 1] above which a tile counts as moving (default 0.012). */
  activeMotionThreshold?: number;
  /** Minimum patched/stock motion ratio over moving tiles (default 0.40). */
  minGlobalMotionRatio?: number;
  /** Maximum patched/stock motion ratio, catches flicker (default 3.0). */
  maxGlobalMotionRatio?: number;
  /** Per-tile ratio below which a moving stock tile is frozen in patched (default 0.35). */
  minTileMotionRatio?: number;
  /** Maximum fraction of moving stock tiles allowed frozen (default 0.15). */
  maxFrozenTileFraction?: number;
  /** Named regions (canopy, shoreline) judged on their own. */
  regions?: MotionRegionSpec[];
  topWorst?: number;
}

export interface MotionParityResult {
  pass: boolean;
  width: number;
  height: number;
  tileSize: number;
  stockMeanMotion: number;
  patchedMeanMotion: number;
  motionRatio: number;
  activeStockTiles: number;
  frozenPatchedTiles: number;
  frozenFraction: number;
  regionResults: MotionRegionResult[];
  worstFrozenTiles: MotionTileCell[];
  reason: string;
}

/** Client traps from `invariants.rs::InvariantCode` plus the server's `SPAWNER_STARVED` (arkfix). */
export const LAYER2_TRAP_CODES = [
  "ASSET_FALLBACK_BOUND",
  "VISIBLE_SIM_FROZEN",
  "STREAM_THRASH_OSCILLATION",
  "VIS_ORACLE_WAKE_MISS",
  "WORLD_CLOCK_OR_SAVE_DRIFT",
  "SPAWNER_STARVED",
] as const;

export type Layer2TrapCode = (typeof LAYER2_TRAP_CODES)[number];

export interface Layer2TrapRecord {
  code: Layer2TrapCode;
  where: string;
  why: string;
  count: number;
  tMs?: number;
  lineNumber: number;
}

export interface Layer2TrapParseResult {
  ok: boolean;
  traps: Layer2TrapRecord[];
  countsByCode: Record<string, number>;
  linesParsed: number;
  invariantLinesParsed: number;
}

// OptTier/ReloadScope/OptRegistryEntry now live in tools/kit/parity.ts (imported above).

export interface BisectEnvOverride {
  ARK_ALL_OPTS: string;
  ARK_OPT_BISECT_LO: string;
  ARK_OPT_BISECT_HI: string;
  ARK_OPT_BISECT_MASK: string;
}

export interface BisectStepTrace {
  step: number;
  lo: number;
  hi: number;
  candidateIds: string[];
  effectiveIds: string[];
  env: BisectEnvOverride;
  reproduced: boolean;
}

export interface BisectResult {
  culprit: OptRegistryEntry | null;
  culpritIndex: number | null;
  steps: number;
  maxBudget: number;
  history: BisectStepTrace[];
  reason: string;
}

export interface ParityGateVerdict {
  pass: boolean;
  tileDiff: TileDiffResult | null;
  motionParity: MotionParityResult | null;
  layer2Traps: Layer2TrapParseResult | null;
  failures: string[];
}

// ============================================================================
// 0. Zero-dep image decoding (ASE BMP screenshots, PNG for anything else)
// ============================================================================

export function decodePngRgba(pngBytes: Uint8Array): DecodedRgbaImage {
  return decodePngRgbaCore(pngBytes, { verboseErrors: false });
}

/** Decode an uncompressed 24/32-bit BMP (`BI_RGB`/`BI_BITFIELDS`, bottom-up or top-down) into RGBA. */
export function decodeBmpRgba(bmp: Uint8Array): DecodedRgbaImage {
  if (bmp.length < 54 || bmp[0] !== 0x42 || bmp[1] !== 0x4d) throw new Error("Invalid BMP signature");
  const view = new DataView(bmp.buffer, bmp.byteOffset, bmp.byteLength);
  const dataOffset = view.getUint32(10, true);
  const width = view.getInt32(18, true);
  const rawHeight = view.getInt32(22, true);
  const bitCount = view.getUint16(28, true);
  const compression = view.getUint32(30, true);
  if (width <= 0 || rawHeight === 0) throw new Error(`Invalid BMP dimensions ${width}x${rawHeight}`);
  if (bitCount !== 24 && bitCount !== 32) throw new Error(`Unsupported BMP bitCount=${bitCount} (expected 24 or 32)`);
  if (compression !== 0 && !(compression === 3 && bitCount === 32)) {
    throw new Error(`Unsupported BMP compression=${compression}`);
  }
  const height = Math.abs(rawHeight);
  const topDown = rawHeight < 0;
  const bpp = bitCount / 8;
  const stride = Math.ceil((width * bpp) / 4) * 4;
  if (dataOffset + stride * height > bmp.length) throw new Error("Truncated BMP pixel data");
  const rgba = new Uint8Array(width * height * 4);
  for (let y = 0; y < height; y++) {
    const srcRow = dataOffset + (topDown ? y : height - 1 - y) * stride;
    for (let x = 0; x < width; x++) {
      const s = srcRow + x * bpp;
      const d = (y * width + x) * 4;
      rgba[d] = bmp[s + 2];
      rgba[d + 1] = bmp[s + 1];
      rgba[d + 2] = bmp[s];
      rgba[d + 3] = 255;
    }
  }
  return { width, height, rgba };
}

/** Decode a BMP or PNG by its signature. */
export function decodeImageRgba(bytes: Uint8Array): DecodedRgbaImage {
  if (bytes[0] === 0x42 && bytes[1] === 0x4d) return decodeBmpRgba(bytes);
  return decodePngRgba(bytes);
}

export function loadImageRgba(filePath: string): DecodedRgbaImage {
  return decodeImageRgba(readFileSync(filePath));
}

// Pixel helpers + calibrateStockNoiseFloor now live in tools/kit/parity-png.ts + parity.ts.

// computeTileDiff now lives in tools/kit/parity.ts (imported + re-exported above).

export function computeMotionParity(
  t0Rgba: RgbaBuffer,
  t10Rgba: RgbaBuffer,
  stockT0: RgbaBuffer,
  stockT10: RgbaBuffer,
  w: number,
  h: number,
  opts: MotionParityOptions = {},
): MotionParityResult {
  return computeMotionParityCore(t0Rgba, t10Rgba, stockT0, stockT10, w, h, { ...opts, variant: "ase" }) as unknown as MotionParityResult;
}

// ============================================================================
// 3. Layer-2 trap parser (`ark-render-diag.jsonl` kind:"invariant" lines)
// ============================================================================

const TRAP_CODE_SET = new Set<string>(LAYER2_TRAP_CODES);

function isTrapCode(v: unknown): v is Layer2TrapCode {
  return typeof v === "string" && TRAP_CODE_SET.has(v);
}

/**
 * Parse Layer-2 traps from one or more JSONL texts: `ark-render-diag.jsonl` (`invariants.rs` emits
 * `{"kind":"invariant","code":...,"where":...,"why":...,"count":N}`) or any line carrying a nested
 * `traps`/`invariants` array. Non-JSON and unrelated lines are skipped.
 */
export function parseLayer2Traps(...texts: string[]): Layer2TrapParseResult {
  const traps: Layer2TrapRecord[] = [];
  const countsByCode: Record<string, number> = {};
  let linesParsed = 0;
  let invariantLinesParsed = 0;

  const push = (it: Record<string, unknown>, tMs: unknown, lineNumber: number) => {
    const code = it.code as Layer2TrapCode;
    const count = typeof it.count === "number" && it.count > 0 ? it.count : 1;
    invariantLinesParsed++;
    traps.push({
      code,
      where: typeof it.where === "string" ? it.where : `ark-render :: ${code}`,
      why: typeof it.why === "string" ? it.why : typeof it.msg === "string" ? it.msg : code,
      count,
      tMs: typeof tMs === "number" ? tMs : undefined,
      lineNumber,
    });
    countsByCode[code] = (countsByCode[code] ?? 0) + count;
  };

  for (const text of texts) {
    const lines = text.split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i].trim();
      if (!line) continue;
      let obj: Record<string, unknown>;
      try {
        obj = JSON.parse(line) as Record<string, unknown>;
      } catch {
        continue;
      }
      linesParsed++;
      if (isTrapCode(obj.code)) {
        push(obj, obj.t_ms, i + 1);
        continue;
      }
      const nested = Array.isArray(obj.traps) ? obj.traps : Array.isArray(obj.invariants) ? obj.invariants : null;
      for (const item of nested ?? []) {
        if (item && typeof item === "object" && isTrapCode((item as Record<string, unknown>).code)) {
          push(item as Record<string, unknown>, obj.t_ms, i + 1);
        }
      }
    }
  }
  return { ok: traps.length === 0, traps, countsByCode, linesParsed, invariantLinesParsed };
}

// ============================================================================
// 4. OPT_REGISTRY loader & DAG-aware O(log N) culprit bisector
// ============================================================================

/**
 * Parse `OPT_REGISTRY` straight from `crates/ark-render/src/opt_registry.rs` (the one owner of the
 * registry; there is no TS copy). Throws if the file is missing or yields no entries.
 */
export function loadOptRegistryFromSource(rustPath: string = DEFAULT_OPT_REGISTRY_RS): OptRegistryEntry[] {
  if (!existsSync(rustPath)) throw new Error(`OPT_REGISTRY source not found at ${rustPath}`);
  return parseOptRegistrySource(readFileSync(rustPath, "utf8"));
}

export function parseOptRegistrySource(src: string): OptRegistryEntry[] {
  const idMap = new Map<string, string>();
  for (const m of src.matchAll(/pub\s+const\s+([A-Z0-9_]+)\s*:\s*&str\s*=\s*"([^"]+)"\s*;/g)) idMap.set(m[1], m[2]);
  const resolveId = (raw: string): string => {
    const t = raw.trim();
    return t.startsWith("ids::") ? (idMap.get(t.slice(5)) ?? t.slice(5)) : t.replace(/^"|"$/g, "");
  };
  const entries: OptRegistryEntry[] = [];
  const descRe =
    /OptDescriptor::(?:new|feature)\(\s*([^,]+),\s*OptTier::(Tier0|Tier1|Tier2OptIn),\s*ReloadScope::(HotToggle|BootOnly),\s*&\[([^\]]*)\],\s*&\[([^\]]*)\],\s*(true|false),?\s*\)/g;
  // Only the static registry, not test-local descriptors.
  const start = src.indexOf("pub static OPT_REGISTRY");
  const end = start >= 0 ? src.indexOf("];", start) : -1;
  if (start < 0 || end < 0) throw new Error("pub static OPT_REGISTRY not found in opt_registry.rs");
  for (const m of src.slice(start, end).matchAll(descRe)) {
    entries.push({
      index: entries.length,
      id: resolveId(m[1]),
      tier: m[2] as OptTier,
      reloadScope: m[3] as ReloadScope,
      subsystems: m[4].split(",").map((s) => s.trim().replace(/^"|"$/g, "")).filter(Boolean),
      deps: m[5].split(",").map(resolveId).filter(Boolean),
      defaultEnabled: m[6] === "true",
    });
  }
  if (entries.length === 0) throw new Error("OPT_REGISTRY parsed 0 entries");
  // Rust states the count in the array type; a descriptor this regex misses fails here, not later.
  const declared = Number(src.slice(start).match(/^pub static OPT_REGISTRY:\s*\[OptDescriptor;\s*(\d+)\]/)?.[1] ?? NaN);
  if (entries.length !== declared) throw new Error(`OPT_REGISTRY parsed ${entries.length} entries, opt_registry.rs declares ${declared}`);
  return entries;
}

/** HotToggle opts other than `hooks.root`: what a live same-session bisection can flip. */
export function hotToggleCandidates(registry: readonly OptRegistryEntry[]): OptRegistryEntry[] {
  return registry.filter((e) => e.reloadScope === "HotToggle" && e.id !== "hooks.root");
}

/** Throws unless every dependency sits at a lower index (topological order), which bisection relies on. */
export function assertTopologicalOrder(registry: readonly OptRegistryEntry[]): void {
  const byId = new Map(registry.map((e) => [e.id, e]));
  for (const e of registry) {
    for (const d of e.deps) {
      const dep = byId.get(d);
      if (!dep) throw new Error(`opt '${e.id}' depends on unknown '${d}'`);
      if (dep.index >= e.index) throw new Error(`opt '${e.id}' (#${e.index}) depends on later '${d}' (#${dep.index})`);
    }
  }
}

/**
 * `ARK_*` overrides enabling exactly slice `[lo, hi)` plus `hooks.root` and its transitive deps.
 * The mask is authoritative in `opt_registry.rs`; LO/HI are written for readable logs.
 */
export function buildBisectEnvForSlice(
  registry: readonly OptRegistryEntry[],
  lo: number,
  hi: number,
): { env: BisectEnvOverride; effectiveIds: string[] } {
  const { mask, effectiveIds } = computeBisectSlice(registry, lo, hi, true);
  return {
    env: {
      ARK_ALL_OPTS: "1",
      ARK_OPT_BISECT_LO: String(lo),
      ARK_OPT_BISECT_HI: String(hi),
      ARK_OPT_BISECT_MASK: `0x${mask.toString(16)}`,
    },
    effectiveIds,
  };
}

/**
 * Binary search over candidate opts for the single culprit in `ceil(log2 N)` evaluations
 * (`+1` with `verifyFullSet`). Each probe enables the left half plus its dependency closure; since
 * dependencies always sit at lower indices (checked), the closure never pulls in a right-half
 * candidate, so a reproduction means the culprit is in the left half.
 */
export async function bisectCulpritOpt(
  registry: readonly OptRegistryEntry[],
  evaluateSlice: (ctx: {
    step: number;
    lo: number;
    hi: number;
    candidateIds: string[];
    effectiveIds: string[];
    env: BisectEnvOverride;
  }) => boolean | Promise<boolean>,
  opts: { candidateIndices?: number[]; verifyFullSet?: boolean } = {},
): Promise<BisectResult> {
  return bisectCulpritOptCore(registry, evaluateSlice, {
    ...opts,
    fullSetFailReason: "Regression did not reproduce with the full candidate set enabled",
    assertTopo: () => assertTopologicalOrder(registry),
    envForSlice: (lo, hi, slice) => {
      const merged = new Map<string, OptRegistryEntry>();
      for (const i of slice) {
        for (const id of buildBisectEnvForSlice(registry, i, i + 1).effectiveIds) merged.set(id, registry.find((e) => e.id === id)!);
      }
      const effective = [...merged.values()].sort((a, b) => a.index - b.index);
      let mask = 0n;
      for (const e of effective) if (e.index < 64) mask |= 1n << BigInt(e.index);
      return {
        env: {
          ARK_ALL_OPTS: "1",
          ARK_OPT_BISECT_LO: String(lo),
          ARK_OPT_BISECT_HI: String(hi),
          ARK_OPT_BISECT_MASK: `0x${mask.toString(16)}`,
        },
        effectiveIds: effective.map((e) => e.id),
      };
    },
  }) as unknown as Promise<BisectResult>;
}

/** Render overrides as the `ark_opt_override.env` sidecar text. */
export function formatOverrideFile(env: Readonly<Record<string, string>> | BisectEnvOverride, header = "Managed by tools/grind.ts --ab"): string {
  const lines = [`# ${header} (read by crates/ark-render/src/opt_registry.rs on payload activation)`];
  for (const [k, v] of Object.entries(env)) lines.push(`${k}=${v}`);
  return `${lines.join("\n")}\n`;
}

// ============================================================================
// 5. Gate verdicts (single pair and time-matched ABA)
// ============================================================================

/** Combine tile diff, motion parity and Layer-2 traps into one verdict. */
export function evaluateParityGate(input: {
  tileDiff?: TileDiffResult | null;
  motionParity?: MotionParityResult | null;
  layer2Traps?: Layer2TrapParseResult | null;
  requireEvidence?: boolean;
}): ParityGateVerdict {
  return evaluateParityGateCore(input, {
    trapMissingFailure: "layer2-traps: no evidence (ark-render-diag.jsonl missing)",
  }) as unknown as ParityGateVerdict;
}

export interface AbaParityFrames {
  stockBaseline: DecodedRgbaImage | null;
  stockA: DecodedRgbaImage | null;
  stockA10: DecodedRgbaImage | null;
  patchedB: DecodedRgbaImage | null;
  patchedB10: DecodedRgbaImage | null;
  stockA2: DecodedRgbaImage | null;
}

export interface AbaParityResult {
  noiseFloor: StockNoiseFloor | null;
  stockVsPatched: TileDiffResult | null;
  patchedVsStockAfter: TileDiffResult | null;
  verdict: ParityGateVerdict;
}

export function evaluateAbaParity(frames: AbaParityFrames, layer2Traps: Layer2TrapParseResult | null): AbaParityResult {
  return evaluateAbaParityCore(frames, layer2Traps, {
    computeMotion: (patchedT0, patchedT10, stockT0, stockT10, w, h) => computeMotionParity(patchedT0, patchedT10, stockT0, stockT10, w, h),
    trapMissingFailure: "layer2-traps: no evidence (ark-render-diag.jsonl missing)",
  }) as unknown as AbaParityResult;
}

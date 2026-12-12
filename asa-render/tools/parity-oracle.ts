// parity-oracle.ts — Layer 3 Exact-Parity Differential Oracle (zero external deps, zero LLM calls):
//   1. Localized 8x8 tile perceptual diff calibrated against stock-vs-stock self-noise floor (catches 4x4 halos/cloud artifacts).
//   2. Temporal motion-delta parity comparing inter-frame motion energy (catches frozen foliage/fluid even when static frames match).
//   3. Layer-2 invariant trap parser (`asa_client_prof.jsonl` + runtime invariants JSONL) & O(log N) OPT_REGISTRY bisection driver.

import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { inflateSync } from "node:zlib";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_OPT_REGISTRY_RS = path.join(
  REPO_ROOT,
  "client",
  "crates",
  "asa-client-prof",
  "src",
  "opt_registry.rs",
);

import type {
  DecodedRgbaImage, MotionBandResult, MotionParityOptions, MotionParityResult, MotionRegionResult,
  MotionRegionSpec, MotionTileCell, OptRegistryEntry, OptTier, ReloadScope, RgbaBuffer, StockNoiseFloor,
  TileDiffCell, TileDiffOptions, TileDiffResult,
} from "../../tools/kit/parity.ts";
export type {
  DecodedRgbaImage, MotionBandResult, MotionParityOptions, MotionParityResult, MotionRegionResult,
  MotionRegionSpec, MotionTileCell, OptRegistryEntry, OptTier, ReloadScope, RgbaBuffer, StockNoiseFloor,
  TileDiffCell, TileDiffOptions, TileDiffResult,
};
import { calibrateStockNoiseFloor, computeMotionParityCore, computeTileDiff } from "../../tools/kit/parity.ts";
import { decodePngRgbaCore, perceptualColorError, roundNum, sortedPercentile, validateRgbaDimensions } from "../../tools/kit/parity-png.ts";
import { bisectCulpritOptCore, computeBisectSlice, evaluateAbaParityCore, evaluateParityGateCore } from "../../tools/kit/parity-bisect.ts";
export { calibrateStockNoiseFloor, computeTileDiff, perceptualColorError };

export const LAYER2_TRAP_CODES = [
  "ASSET_FALLBACK_BOUND",
  "VISIBLE_SIM_FROZEN",
  "STREAM_THRASH_OSCILLATION",
  "VIS_ORACLE_WAKE_MISS",
  "WORLD_CLOCK_OR_SAVE_DRIFT",
  "NGX_DLSS_INIT_FAILED",
  "VIRTUAL_UCAS_READ_ERROR",
  "CVAR_DRIFT",
] as const;

export type Layer2TrapCode = (typeof LAYER2_TRAP_CODES)[number];

export interface Layer2TrapRecord {
  code: Layer2TrapCode;
  source: "invariant_jsonl" | "telemetry_window";
  where: string;
  why: string;
  count: number;
  win?: number;
  tSec?: number;
  lineNumber: number;
}

export interface Layer2TrapParseResult {
  ok: boolean;
  traps: Layer2TrapRecord[];
  countsByCode: Record<string, number>;
  windowsParsed: number;
  invariantLinesParsed: number;
}

// OptTier/ReloadScope/OptRegistryEntry now live in tools/kit/parity.ts (imported above).

export interface BisectEnvOverride {
  ASA_ALL_OPTS: string;
  ASA_OPT_BISECT_LO: string;
  ASA_OPT_BISECT_HI: string;
  ASA_OPT_BISECT_MASK: string;
  ASA_OPT_ENABLE?: string;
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
// Pure Zero-Dep PNG -> RGBA Decoder (8-bit RGB/RGBA, filters 0..4 via node:zlib)
// ============================================================================

export function decodePngRgba(pngBytes: Uint8Array): DecodedRgbaImage {
  return decodePngRgbaCore(pngBytes, { verboseErrors: true });
}

export function loadPngRgba(filePath: string): DecodedRgbaImage {
  return decodePngRgba(readFileSync(filePath));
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
  return computeMotionParityCore(t0Rgba, t10Rgba, stockT0, stockT10, w, h, { ...opts, variant: "asa" });
}

// ============================================================================
// 3. Layer-2 Trap Parser (`asa_client_prof.jsonl` & Invariant JSONL)
// ============================================================================

const TRAP_CODE_SET = new Set<string>(LAYER2_TRAP_CODES);

function isTrapCode(v: unknown): v is Layer2TrapCode {
  return typeof v === "string" && TRAP_CODE_SET.has(v);
}

/**
 * Parse Layer-2 runtime conservation & liveness traps from `asa_client_prof.jsonl`
 * (and optional runtime invariant JSONL file such as `.runs/runtime-invariants.jsonl` or `~/.4thwall-issues.jsonl`).
 */
export function parseLayer2Traps(
  profJsonlText: string,
  extraInvariantJsonlText = "",
): Layer2TrapParseResult {
  const traps: Layer2TrapRecord[] = [];
  const countsByCode: Record<string, number> = {};
  let windowsParsed = 0;
  let invariantLinesParsed = 0;

  const pushTrap = (rec: Layer2TrapRecord) => {
    traps.push(rec);
    countsByCode[rec.code] = (countsByCode[rec.code] ?? 0) + rec.count;
  };

  const scanText = (text: string, defaultSource: "invariant_jsonl" | "telemetry_window") => {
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

      // Case A: Direct Layer-2 invariant record emitted by invariants.rs or inline trap event.
      if (isTrapCode(obj.code)) {
        invariantLinesParsed++;
        pushTrap({
          code: obj.code,
          source: "invariant_jsonl",
          where: typeof obj.where === "string" ? obj.where : `asa-client-prof :: ${obj.code}`,
          why: typeof obj.why === "string" ? obj.why : String(obj.reason ?? obj.code),
          count: typeof obj.count === "number" && obj.count > 0 ? obj.count : 1,
          win: typeof obj.win === "number" ? obj.win : undefined,
          tSec: typeof obj.t_sec === "number" ? obj.t_sec : undefined,
          lineNumber: i + 1,
        });
        continue;
      }

      // Case B: Inline `traps` or `invariants` array embedded on a telemetry event.
      const nested = Array.isArray(obj.traps)
        ? obj.traps
        : Array.isArray(obj.invariants)
          ? obj.invariants
          : null;
      if (nested) {
        for (const item of nested) {
          if (item && typeof item === "object" && isTrapCode((item as Record<string, unknown>).code)) {
            const it = item as Record<string, unknown>;
            invariantLinesParsed++;
            pushTrap({
              code: it.code as Layer2TrapCode,
              source: "invariant_jsonl",
              where: typeof it.where === "string" ? it.where : `asa-client-prof :: ${it.code}`,
              why: typeof it.why === "string" ? it.why : String(it.reason ?? it.code),
              count: typeof it.count === "number" && it.count > 0 ? it.count : 1,
              win: typeof obj.win === "number" ? obj.win : undefined,
              tSec: typeof obj.t_sec === "number" ? obj.t_sec : undefined,
              lineNumber: i + 1,
            });
          }
        }
      }

      // Case C: Live telemetry `window` event from `asa_client_prof.jsonl` — derive conservation traps.
      if (obj.event === "window" && defaultSource === "telemetry_window") {
        windowsParsed++;
        const win = typeof obj.win === "number" ? obj.win : undefined;
        const tSec = typeof obj.t_sec === "number" ? obj.t_sec : undefined;
        const frameCounter = typeof obj.frame_counter === "number" ? obj.frame_counter : 0;

        // 1. ASSET_FALLBACK_BOUND via failed virtual .ucas indexed reads
        const vucasErrors = typeof obj.vucas_errors === "number" ? obj.vucas_errors : 0;
        if (vucasErrors > 0) {
          pushTrap({
            code: "ASSET_FALLBACK_BOUND",
            source: "telemetry_window",
            where: "asa-client-prof :: ASSET_FALLBACK_BOUND",
            why: `vucas_errors=${vucasErrors} in window ${win ?? "?"} (t=${tSec ?? "?"}s)`,
            count: vucasErrors,
            win,
            tSec,
            lineNumber: i + 1,
          });
        }

        // 2. STREAM_THRASH_OSCILLATION via top_hot_offsets refetch count > 2 inside one 5s window
        if (Array.isArray(obj.top_hot_offsets)) {
          for (const hot of obj.top_hot_offsets) {
            if (hot && typeof hot === "object") {
              const n = Number((hot as Record<string, unknown>).n ?? 0);
              if (Number.isFinite(n) && n > 2) {
                const off = String((hot as Record<string, unknown>).off ?? "0x0");
                const len = Number((hot as Record<string, unknown>).len ?? 0);
                pushTrap({
                  code: "STREAM_THRASH_OSCILLATION",
                  source: "telemetry_window",
                  where: "asa-client-prof :: STREAM_THRASH_OSCILLATION",
                  why: `chunk off=${off} len=${len} refetched ${n}x inside 5s window ${win ?? "?"}`,
                  count: 1,
                  win,
                  tSec,
                  lineNumber: i + 1,
                });
                break;
              }
            }
          }
        }

        // 3. NGX_DLSS_INIT_FAILED when dlss_lock is active past 100 frames and TSR ran instead of DLSS
        const hooksObj = obj.hooks && typeof obj.hooks === "object" ? (obj.hooks as Record<string, unknown>) : null;
        const dlssLock = hooksObj?.dlss_lock === true;
        const tsrPasses = typeof obj.tsr_passes === "number" ? obj.tsr_passes : 0;
        const dlssPasses = typeof obj.dlss_passes === "number" ? obj.dlss_passes : 0;
        if (dlssLock && frameCounter >= 100 && tsrPasses > 0 && dlssPasses === 0) {
          pushTrap({
            code: "NGX_DLSS_INIT_FAILED",
            source: "telemetry_window",
            where: "asa-client-prof :: NGX_DLSS_INIT_FAILED",
            why: `DLSS lock active but tsr_passes=${tsrPasses}, dlss_passes=0 at frame ${frameCounter}`,
            count: 1,
            win,
            tSec,
            lineNumber: i + 1,
          });
        }
      }
    }
  };

  scanText(profJsonlText, "telemetry_window");
  if (extraInvariantJsonlText.trim().length > 0) {
    scanText(extraInvariantJsonlText, "invariant_jsonl");
  }

  return {
    ok: traps.length === 0,
    traps,
    countsByCode,
    windowsParsed,
    invariantLinesParsed,
  };
}

// ============================================================================
// 4. OPT_REGISTRY Loader & O(log N) Automatic Culprit Bisection Driver
// ============================================================================

/** Canonical fallback mirror of `OPT_REGISTRY` (20 entries) synced with `opt_registry.rs`. */
export const DEFAULT_OPT_REGISTRY: readonly OptRegistryEntry[] = [
  { index: 0, id: "hooks.root", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["hooks"], deps: [], defaultEnabled: true },
  { index: 1, id: "cvar.tier0.io_cache", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["data", "iostore"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 2, id: "cvar.tier0.hzb", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["graphics", "visibility"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 3, id: "cvar.tier0.clouds_async", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["graphics", "clouds"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 4, id: "cvar.tier0.lumen_async", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["graphics", "lumen"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 5, id: "cvar.tier0.lumen_surface_cull", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["computations", "lumen"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 6, id: "cvar.tier0.vsm_hzb_and_cache", tier: "Tier0", reloadScope: "HotToggle", subsystems: ["computations", "graphics", "vsm"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 7, id: "cvar.tier1.streaming_pool", tier: "Tier1", reloadScope: "HotToggle", subsystems: ["data", "vram"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 8, id: "cvar.tier1.bloom_async", tier: "Tier1", reloadScope: "HotToggle", subsystems: ["graphics", "postprocess"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 9, id: "cvar.tier1.lumen_feedback", tier: "Tier1", reloadScope: "HotToggle", subsystems: ["computations", "lumen"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 10, id: "cvar.tier1.anim_budget", tier: "Tier1", reloadScope: "HotToggle", subsystems: ["animations"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 11, id: "hook.vsm_sun_snap", tier: "Tier1", reloadScope: "HotToggle", subsystems: ["graphics", "vsm"], deps: ["hooks.root", "cvar.tier0.vsm_hzb_and_cache"], defaultEnabled: true },
  { index: 12, id: "hook.dlss_quality_lock", tier: "Tier2OptIn", reloadScope: "HotToggle", subsystems: ["graphics", "upscaler"], deps: ["hooks.root"], defaultEnabled: true },
  { index: 13, id: "hook.fsr_frame_gen", tier: "Tier2OptIn", reloadScope: "HotToggle", subsystems: ["graphics", "upscaler"], deps: ["hooks.root"], defaultEnabled: false },
  { index: 14, id: "boot.mem_fixes", tier: "Tier0", reloadScope: "BootOnly", subsystems: ["memory", "boot"], deps: [], defaultEnabled: true },
  { index: 15, id: "boot.d3d12_tier0", tier: "Tier0", reloadScope: "BootOnly", subsystems: ["graphics", "d3d12", "vram"], deps: [], defaultEnabled: true },
  { index: 16, id: "boot.virtual_ucas", tier: "Tier0", reloadScope: "BootOnly", subsystems: ["data", "iostore"], deps: [], defaultEnabled: true },
  { index: 17, id: "hook.local_mp_compat", tier: "Tier2OptIn", reloadScope: "BootOnly", subsystems: ["net"], deps: [], defaultEnabled: false },
  { index: 18, id: "hook.vram_budget_hysteresis", tier: "Tier1", reloadScope: "HotToggle", subsystems: ["data", "vram"], deps: ["hooks.root", "cvar.tier1.streaming_pool"], defaultEnabled: true },
  { index: 19, id: "bridge.subsystem.renderer_3d", tier: "Tier2OptIn", reloadScope: "HotToggle", subsystems: ["renderer"], deps: [], defaultEnabled: false },
];

/**
 * Parse `OPT_REGISTRY` directly from `client/crates/asa-client-prof/src/opt_registry.rs`
 * so the TS bisector stays 100% synced with the Rust registry (single owner per fact).
 */
export function loadOptRegistryFromSource(rustPath: string = DEFAULT_OPT_REGISTRY_RS): OptRegistryEntry[] {
  if (!existsSync(rustPath)) {
    return DEFAULT_OPT_REGISTRY.map((e) => ({ ...e, subsystems: [...e.subsystems], deps: [...e.deps] }));
  }
  const src = readFileSync(rustPath, "utf8");

  // Map `ids::CONST_NAME` -> `"id.string"`
  const idMap = new Map<string, string>();
  const constRe = /pub\s+const\s+([A-Z0-9_]+)\s*:\s*&str\s*=\s*"([^"]+)"\s*;/g;
  let cm: RegExpExecArray | null;
  while ((cm = constRe.exec(src)) !== null) {
    idMap.set(cm[1], cm[2]);
  }

  // Non-literal ids: `pub const RENDERER_3D: &str = ark_ue_bridge::SubsystemId::Renderer3D.opt_id();`
  // Resolve via the `SubsystemId::opt_id()` match arms in ark-ue-bridge (`Self::Variant => "bridge.subsystem.…"`).
  const bridgeLibRs = path.resolve(
    path.dirname(rustPath),
    "..",
    "..",
    "..",
    "..",
    "crates",
    "ark-ue-bridge",
    "src",
    "lib.rs",
  );
  if (existsSync(bridgeLibRs)) {
    const bridgeOptIds = new Map<string, string>();
    const armRe = /Self::(\w+)\s*=>\s*"(bridge\.subsystem\.[^"]+)"/g;
    let am: RegExpExecArray | null;
    const bridgeSrc = readFileSync(bridgeLibRs, "utf8");
    while ((am = armRe.exec(bridgeSrc)) !== null) {
      bridgeOptIds.set(am[1], am[2]);
    }
    const exprConstRe =
      /pub\s+const\s+([A-Z0-9_]+)\s*:\s*&str\s*=\s*ark_ue_bridge::SubsystemId::(\w+)\.opt_id\(\)\s*;/g;
    let em: RegExpExecArray | null;
    while ((em = exprConstRe.exec(src)) !== null) {
      const resolved = bridgeOptIds.get(em[2]);
      if (resolved) idMap.set(em[1], resolved);
    }
  }

  const resolveId = (raw: string): string => {
    const trimmed = raw.trim();
    if (trimmed.startsWith("ids::")) {
      const key = trimmed.slice(5);
      return idMap.get(key) ?? key;
    }
    return trimmed.replace(/^"|"$/g, "");
  };

  const entries: OptRegistryEntry[] = [];
  const descRe =
    /OptDescriptor::new\(\s*([^,]+),\s*OptTier::(Tier0|Tier1|Tier2OptIn),\s*ReloadScope::(HotToggle|BootOnly),\s*&\[([^\]]*)\],\s*&\[([^\]]*)\],\s*(true|false),?\s*\)/g;
  let dm: RegExpExecArray | null;
  while ((dm = descRe.exec(src)) !== null) {
    const id = resolveId(dm[1]);
    const tier = dm[2] as OptTier;
    const reloadScope = dm[3] as ReloadScope;
    const subsystems = dm[4]
      .split(",")
      .map((s) => s.trim().replace(/^"|"$/g, ""))
      .filter(Boolean);
    const deps = dm[5]
      .split(",")
      .map((s) => resolveId(s))
      .filter(Boolean);
    const defaultEnabled = dm[6] === "true";
    entries.push({
      index: entries.length,
      id,
      tier,
      reloadScope,
      subsystems,
      deps,
      defaultEnabled,
    });
  }

  return entries.length > 0
    ? entries
    : DEFAULT_OPT_REGISTRY.map((e) => ({ ...e, subsystems: [...e.subsystems], deps: [...e.deps] }));
}

/**
 * Build the exact `ASA_OPT_BISECT_LO` / `ASA_OPT_BISECT_HI` / `ASA_OPT_BISECT_MASK` env overrides
 * for testing slice `[lo, hi)` over `registry`, automatically closing DAG prerequisite deps.
 */
export function buildBisectEnvForSlice(
  registry: readonly OptRegistryEntry[],
  lo: number,
  hi: number,
): { env: BisectEnvOverride; effectiveIds: string[] } {
  const { mask, effectiveIds, externalDeps } = computeBisectSlice(registry, lo, hi, false);
  const env: BisectEnvOverride = {
    ASA_ALL_OPTS: "1",
    ASA_OPT_BISECT_LO: String(lo),
    ASA_OPT_BISECT_HI: String(hi),
    ASA_OPT_BISECT_MASK: `0x${mask.toString(16)}`,
  };
  if (externalDeps.length > 0) env.ASA_OPT_ENABLE = externalDeps.join(",");
  return { env, effectiveIds };
}

/**
 * Pure `O(log N)` binary-search bisector driving `ASA_OPT_BISECT_LO`/`HI` slices over `OPT_REGISTRY`
 * to pinpoint any single culprit optimization in at most `ceil(log2 N)` steps (or `+1` if `verifyFullSet`).
 *
 * `evaluateSlice(trace)` returns `true` if the regression reproduces under that slice's env overrides.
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
    fullSetFailReason: "Regression did not reproduce with full candidate set enabled",
    envForSlice: (lo, hi) => buildBisectEnvForSlice(registry, lo, hi),
  }) as unknown as Promise<BisectResult>;
}

/** Combine Layer-3 tile diff, motion-delta parity, and Layer-2 invariant traps into one gate verdict. */
export function evaluateParityGate(input: {
  tileDiff?: TileDiffResult | null;
  motionParity?: MotionParityResult | null;
  layer2Traps?: Layer2TrapParseResult | null;
  requireEvidence?: boolean;
}): ParityGateVerdict {
  return evaluateParityGateCore(input, {
    trapMissingFailure: "layer2-traps: no evidence (profiler log missing)",
  }) as unknown as ParityGateVerdict;
}

// ============================================================================
// 5. ABA Live Parity (Stock -> Patched -> Stock inside one session)
// ============================================================================

export interface AbaParityFrames {
  /** Stock frame before the switch to patched, and its +~0.6 s follow-up for motion. */
  stockA: DecodedRgbaImage | null;
  stockA10: DecodedRgbaImage | null;
  /** Patched frame (and +~0.6 s follow-up) captured right after the hot-reload settled. */
  patchedB: DecodedRgbaImage | null;
  patchedB10: DecodedRgbaImage | null;
  /** Stock frame again after switching back: same time gap on both sides of `patchedB`. */
  stockA2: DecodedRgbaImage | null;
}

export interface AbaParityResult {
  /** Stock-vs-stock self-noise floor measured across the full A -> A2 gap (2x the A -> B gap). */
  noiseFloor: StockNoiseFloor | null;
  stockVsPatched: TileDiffResult | null;
  patchedVsStockAfter: TileDiffResult | null;
  verdict: ParityGateVerdict;
}

export function evaluateAbaParity(
  frames: AbaParityFrames,
  layer2Traps: Layer2TrapParseResult | null,
): AbaParityResult {
  return evaluateAbaParityCore(frames, layer2Traps, {
    computeMotion: (patchedT0, patchedT10, stockT0, stockT10, w, h) => computeMotionParity(patchedT0, patchedT10, stockT0, stockT10, w, h),
    trapMissingFailure: "layer2-traps: no evidence (profiler log missing)",
  }) as unknown as AbaParityResult;
}

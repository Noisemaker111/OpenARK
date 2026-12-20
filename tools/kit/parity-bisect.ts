// parity-bisect.ts — Shared OPT_REGISTRY bisect-slice computation, O(log N) culprit bisector,
// parity-gate verdict and ABA verdict cores for the ASA/ASE parity oracles.
// Engine env-var names/messages stay in the wrappers: ASA passes a range-slice env builder
// (buildBisectEnvForSlice) and its messages; ASE passes assertTopologicalOrder plus its
// per-candidate merged env builder and messages.
import { calibrateStockNoiseFloor, computeTileDiff, type MotionParityResult, type OptRegistryEntry, type StockNoiseFloor, type TileDiffResult } from "./parity.ts";
import { type DecodedRgbaImage } from "./parity-png.ts";

/** Selected index set for slice [lo, hi) closed over deps, as a bitmask + ordered ids.
 *  `rootWithDeps`: ASE also closes hooks.root over its deps; ASA selects hooks.root alone. */
export function computeBisectSlice(
  registry: readonly OptRegistryEntry[],
  lo: number,
  hi: number,
  rootWithDeps: boolean,
): { mask: bigint; effectiveIds: string[]; externalDeps: string[] } {
  const byId = new Map<string, OptRegistryEntry>(registry.map((e) => [e.id, e]));
  const selected = new Set<number>();
  const addWithDeps = (entry: OptRegistryEntry) => {
    if (selected.has(entry.index)) return;
    selected.add(entry.index);
    for (const depId of entry.deps) {
      const dep = byId.get(depId);
      if (dep) addWithDeps(dep);
    }
  };
  for (let i = Math.max(0, lo); i < Math.min(registry.length, hi); i++) addWithDeps(registry[i]);
  const root = byId.get("hooks.root");
  if (root) {
    if (rootWithDeps) addWithDeps(root);
    else selected.add(root.index);
  }
  let mask = 0n;
  const externalDeps: string[] = [];
  const effectiveIds: string[] = [];
  for (const entry of registry) {
    if (selected.has(entry.index)) {
      if (entry.index < 64) mask |= 1n << BigInt(entry.index);
      effectiveIds.push(entry.id);
      if ((entry.index < lo || entry.index >= hi) && entry.id !== "hooks.root") externalDeps.push(entry.id);
    }
  }
  return { mask, effectiveIds, externalDeps };
}

export interface BisectStepTraceCore<E> {
  step: number;
  lo: number;
  hi: number;
  candidateIds: string[];
  effectiveIds: string[];
  env: E;
  reproduced: boolean;
}

export interface BisectResultCore<E> {
  culprit: OptRegistryEntry | null;
  culpritIndex: number | null;
  steps: number;
  maxBudget: number;
  history: BisectStepTraceCore<E>[];
  reason: string;
}

/** O(log N) binary-search bisector. `envForSlice(lo, hi, sliceIndices)` builds each probe's env. */
export async function bisectCulpritOptCore<E>(
  registry: readonly OptRegistryEntry[],
  evaluateSlice: (ctx: {
    step: number;
    lo: number;
    hi: number;
    candidateIds: string[];
    effectiveIds: string[];
    env: E;
  }) => boolean | Promise<boolean>,
  opts: {
    candidateIndices?: number[];
    verifyFullSet?: boolean;
    fullSetFailReason: string;
    assertTopo?: () => void;
    envForSlice: (lo: number, hi: number, sliceIndices: number[]) => { env: E; effectiveIds: string[] };
  },
): Promise<BisectResultCore<E>> {
  opts.assertTopo?.();
  const indices =
    opts.candidateIndices && opts.candidateIndices.length > 0
      ? [...opts.candidateIndices].sort((a, b) => a - b)
      : registry.map((e) => e.index);
  if (indices.length === 0) {
    return { culprit: null, culpritIndex: null, steps: 0, maxBudget: 0, history: [], reason: "No candidate optimizations provided" };
  }
  const verifyFullSet = Boolean(opts.verifyFullSet);
  const maxBudget = Math.ceil(Math.log2(Math.max(1, indices.length))) + (verifyFullSet ? 1 : 0);
  const history: BisectStepTraceCore<E>[] = [];
  const evalSubRange = async (posLo: number, posHi: number): Promise<boolean> => {
    const sliceIndices = indices.slice(posLo, posHi);
    const lo = sliceIndices[0];
    const hi = sliceIndices[sliceIndices.length - 1] + 1;
    const candidateIds = sliceIndices.map((idx) => registry[idx].id);
    const { env, effectiveIds } = opts.envForSlice(lo, hi, sliceIndices);
    const stepNum = history.length + 1;
    const reproduced = await evaluateSlice({ step: stepNum, lo, hi, candidateIds, effectiveIds, env });
    history.push({ step: stepNum, lo, hi, candidateIds, effectiveIds, env, reproduced });
    return reproduced;
  };
  if (verifyFullSet && !(await evalSubRange(0, indices.length))) {
    return { culprit: null, culpritIndex: null, steps: history.length, maxBudget, history, reason: opts.fullSetFailReason };
  }
  let lo = 0;
  let hi = indices.length;
  while (hi - lo > 1) {
    const mid = lo + Math.floor((hi - lo) / 2);
    if (await evalSubRange(lo, mid)) hi = mid;
    else lo = mid;
  }
  const culpritIdx = indices[lo];
  const culprit = registry[culpritIdx];
  return {
    culprit,
    culpritIndex: culpritIdx,
    steps: history.length,
    maxBudget,
    history,
    reason: `Isolated culprit #${culpritIdx} (${culprit.id}, ${culprit.tier}/${culprit.reloadScope}) in ${history.length} steps (budget <= ${maxBudget})`,
  };
}

export interface ParityGateVerdictCore<M, T> {
  pass: boolean;
  tileDiff: TileDiffResult | null;
  motionParity: M | null;
  layer2Traps: T | null;
  failures: string[];
}

export interface Layer2TrapSummaryLike {
  ok: boolean;
  traps: unknown[];
  countsByCode: Record<string, number>;
}

/** Combine tile diff, motion parity and Layer-2 traps into one verdict (fail-closed evidence). */
export function evaluateParityGateCore<M extends { pass: boolean; reason: string }, T extends Layer2TrapSummaryLike>(
  input: {
    tileDiff?: TileDiffResult | null;
    motionParity?: M | null;
    layer2Traps?: T | null;
    requireEvidence?: boolean;
  },
  opts: { trapMissingFailure: string },
): ParityGateVerdictCore<M, T> {
  const failures: string[] = [];
  const tileDiff = input.tileDiff ?? null;
  const motionParity = input.motionParity ?? null;
  const layer2Traps = input.layer2Traps ?? null;
  if (input.requireEvidence) {
    if (!tileDiff) failures.push("tile-diff: no evidence (stock/patched screenshots missing or size mismatch)");
    if (!motionParity) failures.push("motion-parity: no evidence (T0/T10 screenshot pairs missing or size mismatch)");
    if (!layer2Traps) failures.push(opts.trapMissingFailure);
  }
  if (tileDiff && !tileDiff.pass) failures.push(`tile-diff: ${tileDiff.reason}`);
  if (motionParity && !motionParity.pass) failures.push(`motion-parity: ${motionParity.reason}`);
  if (layer2Traps && !layer2Traps.ok) {
    const summary = Object.entries(layer2Traps.countsByCode).map(([k, v]) => `${k}x${v}`).join(", ");
    failures.push(`layer2-traps (${layer2Traps.traps.length}): ${summary}`);
  }
  return { pass: failures.length === 0, tileDiff, motionParity, layer2Traps, failures };
}

export interface AbaParityFramesCore {
  stockBaseline: DecodedRgbaImage | null;
  stockA: DecodedRgbaImage | null;
  stockA10: DecodedRgbaImage | null;
  patchedB: DecodedRgbaImage | null;
  patchedB10: DecodedRgbaImage | null;
  stockA2: DecodedRgbaImage | null;
}

export function sameSizeCore(...imgs: Array<DecodedRgbaImage | null>): boolean {
  const first = imgs[0];
  if (!first) return false;
  return imgs.every((i) => i !== null && i.width === first.width && i.height === first.height);
}

/** Calibrate before enabling any patches. A2 can still contain persistent changes. */
export function evaluateAbaParityCore<M extends { pass: boolean; reason: string }, T extends Layer2TrapSummaryLike>(
  frames: AbaParityFramesCore,
  layer2Traps: T | null,
  opts: {
    computeMotion: (patchedT0: Uint8Array, patchedT10: Uint8Array, stockT0: Uint8Array, stockT10: Uint8Array, w: number, h: number) => M;
    trapMissingFailure: string;
  },
): {
  noiseFloor: StockNoiseFloor | null;
  stockVsPatched: TileDiffResult | null;
  patchedVsStockAfter: TileDiffResult | null;
  verdict: ParityGateVerdictCore<M, T>;
} {
  const { stockBaseline, stockA, stockA10, patchedB, patchedB10, stockA2 } = frames;
  let noiseFloor: StockNoiseFloor | null = null;
  let stockVsPatched: TileDiffResult | null = null;
  let patchedVsStockAfter: TileDiffResult | null = null;
  let motionParity: M | null = null;
  if (sameSizeCore(stockBaseline, stockA, patchedB, stockA2)) {
    const w = stockA!.width;
    const h = stockA!.height;
    noiseFloor = calibrateStockNoiseFloor(stockBaseline!.rgba, stockA!.rgba, w, h);
    stockVsPatched = computeTileDiff(stockA!.rgba, patchedB!.rgba, w, h, { stockNoiseFloor: noiseFloor });
    patchedVsStockAfter = computeTileDiff(patchedB!.rgba, stockA2!.rgba, w, h, { stockNoiseFloor: noiseFloor });
  }
  if (sameSizeCore(stockA, stockA10, patchedB, patchedB10)) {
    motionParity = opts.computeMotion(patchedB!.rgba, patchedB10!.rgba, stockA!.rgba, stockA10!.rgba, stockA!.width, stockA!.height);
  }
  let tileDiff: TileDiffResult | null = null;
  if (stockVsPatched && patchedVsStockAfter) {
    if (!stockVsPatched.pass) tileDiff = stockVsPatched;
    else if (!patchedVsStockAfter.pass) tileDiff = patchedVsStockAfter;
    else tileDiff = stockVsPatched.worstTileError >= patchedVsStockAfter.worstTileError ? stockVsPatched : patchedVsStockAfter;
  }
  const verdict = evaluateParityGateCore({ tileDiff, motionParity, layer2Traps, requireEvidence: true }, { trapMissingFailure: opts.trapMissingFailure });
  if (!stockBaseline) verdict.failures.push("Missing independent stockBaseline before the patched arm");
  if (noiseFloor && !computeTileDiff(stockA!.rgba, stockA2!.rgba, stockA!.width, stockA!.height, { stockNoiseFloor: noiseFloor }).pass)
    verdict.failures.push("Stock frames disagree after the patched arm. Verify rollback before comparing.");
  verdict.pass = verdict.failures.length === 0;
  return { noiseFloor, stockVsPatched, patchedVsStockAfter, verdict };
}

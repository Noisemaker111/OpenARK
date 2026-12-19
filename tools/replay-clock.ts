// Generic trace-timing diagnostics for two decoded JSONL event lists in file order.
// Reports measurements only: no thresholds, no pass/fail verdict. Callers judge.

export interface ReplayTimestampIssue { index: number; dir: string | null; kind: string | null; name: string | null }
export interface ReplayReset { index: number; previousIndex: number; previousTms: number; tMs: number; deltaMs: number }
export interface ReplaySide {
  totalEvents: number;
  c2sRpcCount: number;
  missingTimestamps: ReplayTimestampIssue[];
  resets: ReplayReset[];
  firstTimestampMs: number | null;
  lastTimestampMs: number | null;
}
export interface ReplayRpcRef {
  index: number; name: string | null; actor: string | null; target: string | null; class: string | null; tMs: number | null;
}
export interface ReplayUnmatched extends ReplayRpcRef { reason: "missing-name" | "no counterpart" }
export interface ReplayUntimedMatch { stockIndex: number; rustIndex: number; name: string }
export interface ReplayOrderViolation { stockIndex: number; rustIndex: number; previousStockIndex: number; previousRustIndex: number; name: string }
export interface ReplayPair {
  stockIndex: number; rustIndex: number; name: string;
  stockRelMs: number; rustRelMs: number; deltaMs: number;
}
export interface ReplayStep { pairIndex: number; stockIndex: number; rustIndex: number; name: string; deltaBeforeMs: number; deltaAfterMs: number; changeMs: number }
export interface ReplayFit { slope: number; interceptMs: number }
export interface ReplayClockResult {
  stock: ReplaySide;
  rust: ReplaySide;
  anchor: { stockIndex: number; rustIndex: number; name: string; stockTms: number; rustTms: number } | null;
  pairs: ReplayPair[];
  untimedMatches: ReplayUntimedMatch[];
  unmatchedStock: ReplayUnmatched[];
  unmatchedRust: ReplayUnmatched[];
  orderViolations: ReplayOrderViolation[];
  timing: {
    pairCount: number;
    stockDurationMs: number | null;
    rustDurationMs: number | null;
    durationDiffMs: number | null;
    durationRatio: number | null;
    delta: { firstMs: number; lastMs: number; minMs: number; maxMs: number; rangeMs: number; meanMs: number; medianMs: number; firstNonZeroPairIndex: number | null } | null;
    largestIncrease: ReplayStep | null;
    largestDecrease: ReplayStep | null;
    linearFit: ReplayFit | null;
    postLargestStepFit: (ReplayFit & { fromPairIndex: number }) | null;
  };
}

type Rec = Record<string, unknown>;

const recordOf = (e: unknown): Rec => (e !== null && typeof e === "object" ? (e as Rec) : {});
const textOf = (e: Rec, k: string): string | null => (typeof e[k] === "string" ? (e[k] as string) : null);
const timeOf = (e: Rec): number | null => (typeof e.t_ms === "number" && Number.isFinite(e.t_ms) ? e.t_ms : null);

function analyzeSide(events: unknown[]): { side: ReplaySide; rpcs: ReplayRpcRef[] } {
  const missingTimestamps: ReplayTimestampIssue[] = [];
  const resets: ReplayReset[] = [];
  const rpcs: ReplayRpcRef[] = [];
  let prevT: number | null = null;
  let prevIndex = -1;
  let firstTimestampMs: number | null = null;
  let lastTimestampMs: number | null = null;
  events.forEach((raw, index) => {
    const e = recordOf(raw);
    const t = timeOf(e);
    if (t === null) {
      missingTimestamps.push({ index, dir: textOf(e, "dir"), kind: textOf(e, "kind"), name: textOf(e, "name") });
    } else {
      firstTimestampMs ??= t;
      lastTimestampMs = t;
      if (prevT !== null && t < prevT) resets.push({ index, previousIndex: prevIndex, previousTms: prevT, tMs: t, deltaMs: t - prevT });
      prevT = t;
      prevIndex = index;
    }
    if (e.dir === "C2S" && e.kind === "rpc") {
      rpcs.push({ index, name: textOf(e, "name"), actor: textOf(e, "actor"), target: textOf(e, "target"), class: textOf(e, "class"), tMs: t });
    }
  });
  return {
    side: { totalEvents: events.length, c2sRpcCount: rpcs.length, missingTimestamps, resets, firstTimestampMs, lastTimestampMs },
    rpcs,
  };
}

// GUIDs and channel indices are allocation-specific per run, so identity is
// name/actor/target/class only; repeated RPCs match in occurrence order (FIFO).
const keyOf = (r: ReplayRpcRef) => [r.name, r.actor ?? "", r.target ?? "", r.class ?? ""].join("\0");

function fit(xs: number[], ys: number[]): ReplayFit | null {
  if (xs.length < 2) return null;
  const n = xs.length;
  const mx = xs.reduce((s, v) => s + v, 0) / n;
  const my = ys.reduce((s, v) => s + v, 0) / n;
  let sxy = 0, sxx = 0;
  for (let i = 0; i < n; i++) { sxy += (xs[i] - mx) * (ys[i] - my); sxx += (xs[i] - mx) ** 2; }
  if (sxx === 0) return null;
  const slope = sxy / sxx;
  return { slope, interceptMs: my - slope * mx };
}

const median = (values: number[]): number => {
  const s = [...values].sort((a, b) => a - b);
  const m = Math.floor(s.length / 2);
  return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
};

export function replayClock(stock: any[], rust: any[], verifiedOrder = false): ReplayClockResult {
  if (!Array.isArray(stock) || !Array.isArray(rust)) throw new TypeError("replayClock expects (stock: any[], rust: any[])");

  const s = analyzeSide(stock);
  const r = analyzeSide(rust);

  // The caller can supply a prefix already verified by target, arguments
  // and method. Session-local labels can differ inside that prefix.
  const matchKey = (ref:ReplayRpcRef,i:number) => verifiedOrder ? String(i) : keyOf(ref);
  const rustQueues = new Map<string, ReplayRpcRef[]>();
  const rustHead = new Map<string, number>();
  const unmatchedRust: ReplayUnmatched[] = [];
  for (const [i,ref] of r.rpcs.entries()) {
    if (ref.name === null) { unmatchedRust.push({ ...ref, reason: "missing-name" }); continue; }
    const k = matchKey(ref,i);
    const q = rustQueues.get(k) ?? [];
    q.push(ref);
    rustQueues.set(k, q);
  }

  const matched: { stockRef: ReplayRpcRef; rustRef: ReplayRpcRef }[] = [];
  const unmatchedStock: ReplayUnmatched[] = [];
  const consumedRust = new Set<number>();
  for (const [i,ref] of s.rpcs.entries()) {
    if (ref.name === null) { unmatchedStock.push({ ...ref, reason: "missing-name" }); continue; }
    const k = matchKey(ref,i);
    const head = rustHead.get(k) ?? 0;
    const q = rustQueues.get(k);
    if (!q || head >= q.length) { unmatchedStock.push({ ...ref, reason: "no counterpart" }); continue; }
    rustHead.set(k, head + 1);
    consumedRust.add(q[head].index);
    matched.push({ stockRef: ref, rustRef: q[head] });
  }
  for (const ref of r.rpcs) {
    if (ref.name !== null && !consumedRust.has(ref.index)) unmatchedRust.push({ ...ref, reason: "no counterpart" });
  }
  unmatchedRust.sort((a, b) => a.index - b.index);

  const orderViolations: ReplayOrderViolation[] = [];
  for (let i = 1; i < matched.length; i++) {
    const prev = matched[i - 1];
    const cur = matched[i];
    if (cur.rustRef.index < prev.rustRef.index) {
      orderViolations.push({
        stockIndex: cur.stockRef.index, rustIndex: cur.rustRef.index,
        previousStockIndex: prev.stockRef.index, previousRustIndex: prev.rustRef.index,
        name: cur.stockRef.name as string,
      });
    }
  }

  const untimedMatches: ReplayUntimedMatch[] = matched
    .filter((m) => m.stockRef.tMs === null || m.rustRef.tMs === null)
    .map((m) => ({ stockIndex: m.stockRef.index, rustIndex: m.rustRef.index, name: m.stockRef.name as string }));

  const timed = matched.filter((m) => m.stockRef.tMs !== null && m.rustRef.tMs !== null);
  let anchor: ReplayClockResult["anchor"] = null;
  let pairs: ReplayPair[] = [];
  if (timed.length) {
    const a = timed[0];
    anchor = { stockIndex: a.stockRef.index, rustIndex: a.rustRef.index, name: a.stockRef.name as string, stockTms: a.stockRef.tMs as number, rustTms: a.rustRef.tMs as number };
    pairs = timed.map((m) => {
      const stockRelMs = (m.stockRef.tMs as number) - (anchor as NonNullable<typeof anchor>).stockTms;
      const rustRelMs = (m.rustRef.tMs as number) - (anchor as NonNullable<typeof anchor>).rustTms;
      return { stockIndex: m.stockRef.index, rustIndex: m.rustRef.index, name: m.stockRef.name as string, stockRelMs, rustRelMs, deltaMs: rustRelMs - stockRelMs };
    });
  }

  let largestIncrease: ReplayStep | null = null;
  let largestDecrease: ReplayStep | null = null;
  let largestStep: ReplayStep | null = null;
  for (let i = 1; i < pairs.length; i++) {
    const step: ReplayStep = {
      pairIndex: i, stockIndex: pairs[i].stockIndex, rustIndex: pairs[i].rustIndex, name: pairs[i].name,
      deltaBeforeMs: pairs[i - 1].deltaMs, deltaAfterMs: pairs[i].deltaMs, changeMs: pairs[i].deltaMs - pairs[i - 1].deltaMs,
    };
    if (!largestIncrease || step.changeMs > largestIncrease.changeMs) largestIncrease = step;
    if (!largestDecrease || step.changeMs < largestDecrease.changeMs) largestDecrease = step;
    if (!largestStep || Math.abs(step.changeMs) > Math.abs(largestStep.changeMs)) largestStep = step;
  }

  const stockDurationMs = pairs.length ? pairs[pairs.length - 1].stockRelMs - pairs[0].stockRelMs : null;
  const rustDurationMs = pairs.length ? pairs[pairs.length - 1].rustRelMs - pairs[0].rustRelMs : null;
  const deltas = pairs.map((p) => p.deltaMs);
  const firstNonZero = deltas.findIndex((d) => d !== 0);

  let postLargestStepFit: ReplayClockResult["timing"]["postLargestStepFit"] = null;
  if (largestStep) {
    const f = fit(pairs.slice(largestStep.pairIndex).map((p) => p.stockRelMs), pairs.slice(largestStep.pairIndex).map((p) => p.rustRelMs));
    if (f) postLargestStepFit = { ...f, fromPairIndex: largestStep.pairIndex };
  }

  const lo = deltas.reduce((a,b)=>Math.min(a,b),Infinity);
  const hi = deltas.reduce((a,b)=>Math.max(a,b),-Infinity);
  return {
    stock: s.side,
    rust: r.side,
    anchor,
    pairs,
    untimedMatches,
    unmatchedStock,
    unmatchedRust,
    orderViolations,
    timing: {
      pairCount: pairs.length,
      stockDurationMs,
      rustDurationMs,
      durationDiffMs: stockDurationMs !== null && rustDurationMs !== null ? rustDurationMs - stockDurationMs : null,
      durationRatio: stockDurationMs !== null && rustDurationMs !== null && stockDurationMs !== 0 ? rustDurationMs / stockDurationMs : null,
      delta: pairs.length ? {
        firstMs: deltas[0], lastMs: deltas[deltas.length - 1],
        minMs: lo, maxMs: hi, rangeMs: hi - lo,
        meanMs: deltas.reduce((sum, v) => sum + v, 0) / deltas.length,
        medianMs: median(deltas),
        firstNonZeroPairIndex: firstNonZero < 0 ? null : firstNonZero,
      } : null,
      largestIncrease,
      largestDecrease,
      linearFit: fit(pairs.map((p) => p.stockRelMs), pairs.map((p) => p.rustRelMs)),
      postLargestStepFit,
    },
  };
}

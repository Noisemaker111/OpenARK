// grind-core.ts — Shared ASA/ASE 6-cell grind ledger/diff/report core (extracted verbatim from
// asa-render/tools/grind.ts; ASE twin in ark-render/tools/grind.ts shared these bodies 1:1).
// Engine differences are explicit parameters: CELL_TARGETS values (makeCellTargets), validateSaveDirName
// forbidden set/example, appendLedgerRecords invalid-record error factory (ASA Failure vs ASE Error),
// computeRecordDiff GT/RT rows (ASE only), and formatMatrixReport engine label/variant branches.
import { appendFileSync, existsSync, mkdirSync, readFileSync } from "node:fs";
import path from "node:path";

export type GrindSide = "client" | "server";
export type GrindTier = "idle" | "load" | "heavy";
export type GrindTierArg = GrindTier | "all";
export type CellKey = `${GrindSide}:${GrindTier}`;

export const ALL_CELLS: ReadonlyArray<{ side: GrindSide; tier: GrindTier; key: CellKey }> = [
  { side: "client", tier: "idle", key: "client:idle" },
  { side: "client", tier: "load", key: "client:load" },
  { side: "client", tier: "heavy", key: "client:heavy" },
  { side: "server", tier: "idle", key: "server:idle" },
  { side: "server", tier: "load", key: "server:load" },
  { side: "server", tier: "heavy", key: "server:heavy" },
];

export interface GpuPassesBreakdown {
  active?: boolean;
  frames?: number;
  baseNaniteMs?: number;
  shadowsMs?: number;
  lumenGiMs?: number;
  lumenReflMs?: number;
  cloudsMs?: number;
  fogWaterMs?: number;
  dlssPostMs?: number;
  otherMs?: number;
  asyncMs?: number;
  sumGfxMs?: number;
}

export interface GrindGpuMetrics {
  ms: number | null;
  vramMb: number | null;
  vramBudgetMb: number | null;
  spillMb: number | null;
  passes?: GpuPassesBreakdown | null;
}

export interface GrindRamMetrics {
  wsMb: number | null;
  privMb: number | null;
  peakWsMb: number | null;
}

export interface GrindCpuMetrics {
  pct: number | null;
  cores: number | null;
  gtMs: number | null;
  rtMs: number | null;
  rhiMs: number | null;
  gtCpuPct?: number | null;
}

export interface GrindFpsMetrics {
  mean: number | null;
  p50Ms: number | null;
  p95Ms: number | null;
  low1Pct: number | null;
  maxMs: number | null;
  hitches25: number | null;
  stalls: number | null;
}

export interface GrindLatencyMetrics {
  frameP50Ms: number | null;
  streamP50Us: number | null;
  streamP95Us: number | null;
  streamMbS: number | null;
  wanRttMs: number | null;
  saveWorldMs: number | null;
  rconMs: number | null;
}

export interface GrindRecord {
  ts: string;
  commit: string;
  side: GrindSide;
  tier: GrindTier;
  tag: string;
  source: string;
  gpu: GrindGpuMetrics;
  ram: GrindRamMetrics;
  cpu: GrindCpuMetrics;
  fps: GrindFpsMetrics;
  latency: GrindLatencyMetrics;
}

export interface CellTargets {
  minFps: number;
  stretchFps?: number;
  maxVramMb?: number;
  maxSpillMb?: number;
  maxRamMb: number;
  maxCpuPct?: number;
  maxGpuMs?: number;
  maxHitches25?: number;
  maxStalls?: number;
  maxSaveWorldMs?: number;
  maxStreamP50Us?: number;
  maxStreamMbS?: number;
}

/** Permanent performance targets per matrix cell (Jon's grind bar). `clientStreamP50Us` and
 * `serverStretchFps` (load/heavy server cells) are the only engine-varying values. */
export function makeCellTargets(opts: { clientStreamP50Us: number; serverStretchFps: number }): Record<CellKey, CellTargets> {
  const { clientStreamP50Us, serverStretchFps } = opts;
  return {
    "client:idle": { minFps: 100, stretchFps: 200, maxVramMb: 4096, maxSpillMb: 256, maxRamMb: 4096, maxGpuMs: 5.0, maxHitches25: 0 },
    "client:load": { minFps: 100, stretchFps: 200, maxVramMb: 4096, maxSpillMb: 256, maxRamMb: 4096, maxGpuMs: 10.0, maxHitches25: 0, maxStreamP50Us: clientStreamP50Us, maxStreamMbS: 20 },
    "client:heavy": { minFps: 100, maxVramMb: 4096, maxSpillMb: 256, maxRamMb: 4096, maxGpuMs: 10.0, maxHitches25: 5, maxStreamP50Us: clientStreamP50Us, maxStreamMbS: 20 },
    "server:idle": { minFps: 29.8, stretchFps: 30, maxRamMb: 1536, maxCpuPct: 5, maxStalls: 0, maxSaveWorldMs: 20 },
    "server:load": { minFps: 29.8, stretchFps: serverStretchFps, maxRamMb: 2560, maxCpuPct: 15, maxStalls: 0, maxSaveWorldMs: 50 },
    "server:heavy": { minFps: 29.8, stretchFps: serverStretchFps, maxRamMb: 2560, maxCpuPct: 35, maxStalls: 0, maxSaveWorldMs: 100 },
  };
}

export interface MetricDelta {
  key: string;
  label: string;
  unit: string;
  direction: "higher" | "lower";
  from: number | null;
  to: number | null;
  diff: number | null;
  pct: number | null;
  improved: boolean | null;
}

export interface CellGapItem {
  metric: string;
  actual: number;
  target: number;
  unit: string;
  gapScore: number;
  summary: string;
}

export interface CellReport {
  side: GrindSide;
  tier: GrindTier;
  key: CellKey;
  status: "pass" | "gap" | "pending";
  count: number;
  targets: CellTargets;
  baseline: GrindRecord | null;
  previous: GrindRecord | null;
  latest: GrindRecord | null;
  diffVsBaseline: MetricDelta[];
  diffVsPrevious: MetricDelta[];
  gaps: CellGapItem[];
  totalGapScore: number;
  worstGap: CellGapItem | null;
}

export interface GrindMatrixReport {
  ts: string;
  ledgerPath: string;
  totalRecords: number;
  measuredCells: number;
  pendingCells: CellKey[];
  cells: CellReport[];
  priorityCell: CellKey | null;
  priorityReason: string;
}

export function round(v: number, digits = 2): number {
  const f = 10 ** digits;
  return Math.round(v * f) / f;
}

export function isFiniteNum(v: unknown): v is number {
  return typeof v === "number" && Number.isFinite(v);
}

export function normalizeSourcePath(src: string): string {
  return src.replace(/\\/g, "/").trim();
}

export function recordDedupKey(rec: Pick<GrindRecord, "side" | "tier" | "tag" | "source">): string {
  return `${rec.side}|${rec.tier}|${rec.tag}|${normalizeSourcePath(rec.source)}`;
}

export function expandTiers(tier: GrindTierArg): GrindTier[] {
  if (tier === "all") return ["idle", "load", "heavy"];
  return [tier];
}

export function validateSaveDirNameCore(
  saveDir: string,
  opts: { forbidden: readonly string[]; example: string },
): { ok: true; value: string } | { ok: false; reason: string } {
  const trimmed = saveDir.trim();
  if (!trimmed) return { ok: false, reason: "save-dir cannot be empty" };
  if (!/^[A-Za-z0-9_-]{3,48}$/.test(trimmed)) {
    return {
      ok: false,
      reason: `save-dir '${saveDir}' must be 3-48 alphanumeric/_/- characters (no path separators)`,
    };
  }
  if (new Set(opts.forbidden).has(trimmed.toLowerCase())) {
    return {
      ok: false,
      reason: `save-dir '${saveDir}' is forbidden — benchmarks must use an isolated save folder (e.g. ${opts.example})`,
    };
  }
  return { ok: true, value: trimmed };
}

export function getHeadCommitShortCore(repoRoot: string): string {
  try {
    const res = Bun.spawnSync(["git", "-C", repoRoot, "rev-parse", "--short", "HEAD"]);
    if (res.exitCode === 0) {
      const sha = res.stdout.toString().trim();
      if (sha) return sha;
    }
  } catch {}
  return "unknown";
}

export function validateGrindRecord(raw: unknown): { ok: true; record: GrindRecord } | { ok: false; error: string } {
  if (!raw || typeof raw !== "object") {
    return { ok: false, error: "record must be an object" };
  }
  const r = raw as Record<string, unknown>;
  if (typeof r.ts !== "string" || !r.ts.trim()) return { ok: false, error: "missing or empty ts" };
  if (typeof r.commit !== "string" || !r.commit.trim()) return { ok: false, error: "missing or empty commit" };
  if (r.side !== "client" && r.side !== "server") return { ok: false, error: `invalid side '${String(r.side)}'` };
  if (r.tier !== "idle" && r.tier !== "load" && r.tier !== "heavy") {
    return { ok: false, error: `invalid tier '${String(r.tier)}'` };
  }
  if (typeof r.tag !== "string" || !r.tag.trim()) return { ok: false, error: "missing or empty tag" };
  if (typeof r.source !== "string" || !r.source.trim()) return { ok: false, error: "missing or empty source" };

  for (const section of ["gpu", "ram", "cpu", "fps", "latency"] as const) {
    if (!r[section] || typeof r[section] !== "object") {
      return { ok: false, error: `missing section '${section}'` };
    }
    const obj = r[section] as Record<string, unknown>;
    for (const [k, v] of Object.entries(obj)) {
      if (v === null || v === undefined) continue;
      if (section === "gpu" && k === "passes") {
        if (typeof v !== "object") return { ok: false, error: "gpu.passes must be an object or null" };
        continue;
      }
      if (typeof v !== "number" || !Number.isFinite(v)) {
        return { ok: false, error: `invalid numeric value at ${section}.${k}: ${String(v)}` };
      }
    }
  }

  return { ok: true, record: r as unknown as GrindRecord };
}

export function loadLedgerCore(ledgerPath: string): GrindRecord[] {
  if (!existsSync(ledgerPath)) return [];
  const text = readFileSync(ledgerPath, "utf8");
  const out: GrindRecord[] = [];
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || !line.startsWith("{")) continue;
    try {
      const parsed = JSON.parse(line);
      const checked = validateGrindRecord(parsed);
      if (checked.ok) out.push(checked.record);
    } catch {
      // Skip malformed trailing/corrupt lines defensively without crashing reporter.
    }
  }
  return out;
}

export function appendLedgerRecordsCore(
  ledgerPath: string,
  records: GrindRecord[],
  opts: { dedup?: boolean; onInvalid?: (message: string) => never } = {},
): { added: number; skipped: number; total: number } {
  const existing = loadLedgerCore(ledgerPath);
  const seen = new Set(existing.map((r) => recordDedupKey(r)));
  const toWrite: GrindRecord[] = [];
  let skipped = 0;

  for (const rec of records) {
    const checked = validateGrindRecord(rec);
    if (!checked.ok) {
      const msg = `refusing to write invalid GrindRecord (${rec.side}:${rec.tier}:${rec.tag}): ${checked.error}`;
      if (opts.onInvalid) opts.onInvalid(msg);
      throw new Error(msg);
    }
    const normalized: GrindRecord = {
      ...checked.record,
      source: normalizeSourcePath(checked.record.source),
    };
    const key = recordDedupKey(normalized);
    if (opts.dedup && seen.has(key)) {
      skipped++;
      continue;
    }
    seen.add(key);
    toWrite.push(normalized);
  }

  if (toWrite.length > 0) {
    mkdirSync(path.dirname(path.resolve(ledgerPath)), { recursive: true });
    const payload = toWrite.map((r) => JSON.stringify(r)).join("\n") + "\n";
    appendFileSync(ledgerPath, payload, "utf8");
  }

  return { added: toWrite.length, skipped, total: existing.length + toWrite.length };
}

export function computeRecordDiffCore(from: GrindRecord, to: GrindRecord, includeGtRt = false): MetricDelta[] {
  const mk = (
    key: string,
    label: string,
    unit: string,
    direction: "higher" | "lower",
    a: number | null | undefined,
    b: number | null | undefined,
  ): MetricDelta => {
    const av = isFiniteNum(a) ? a : null;
    const bv = isFiniteNum(b) ? b : null;
    if (av === null || bv === null) {
      return { key, label, unit, direction, from: av, to: bv, diff: null, pct: null, improved: null };
    }
    const diff = round(bv - av, 2);
    const pct = Math.abs(av) > 1e-6 ? round(((bv - av) / av) * 100, 1) : null;
    const improved = Math.abs(diff) < 1e-6 ? null : direction === "higher" ? diff > 0 : diff < 0;
    return { key, label, unit, direction, from: av, to: bv, diff, pct, improved };
  };

  if (to.side === "client") {
    return [
      mk("fps", "FPS", "fps", "higher", from.fps.mean, to.fps.mean),
      mk("low1", "1% Low", "fps", "higher", from.fps.low1Pct, to.fps.low1Pct),
      mk("gpuMs", "GPU", "ms", "lower", from.gpu.ms, to.gpu.ms),
      mk("vramMb", "VRAM", "MB", "lower", from.gpu.vramMb, to.gpu.vramMb),
      mk("wsMb", "RAM WS", "MB", "lower", from.ram.wsMb, to.ram.wsMb),
      ...(includeGtRt
        ? [mk("gtMs", "GT", "ms", "lower", from.cpu.gtMs, to.cpu.gtMs), mk("rtMs", "RT", "ms", "lower", from.cpu.rtMs, to.cpu.rtMs)]
        : []),
      mk("cpuCores", "CPU", "cores", "lower", from.cpu.cores, to.cpu.cores),
      mk("frameP50Ms", "Frame p50", "ms", "lower", from.latency.frameP50Ms, to.latency.frameP50Ms),
      mk("streamP50Us", "Stream p50", "us", "lower", from.latency.streamP50Us, to.latency.streamP50Us),
      mk("streamMbS", "Stream", "MB/s", "lower", from.latency.streamMbS, to.latency.streamMbS),
    ];
  }

  return [
    mk("fps", "Tick FPS", "fps", "higher", from.fps.mean, to.fps.mean),
    mk("wsMb", "RAM WS", "MB", "lower", from.ram.wsMb, to.ram.wsMb),
    mk("privMb", "RAM Priv", "MB", "lower", from.ram.privMb, to.ram.privMb),
    mk("cpuPct", "CPU", "%", "lower", from.cpu.pct, to.cpu.pct),
    ...(includeGtRt ? [mk("gtMs", "GT", "ms", "lower", from.cpu.gtMs, to.cpu.gtMs)] : []),
    mk("p95Ms", "Tick p95", "ms", "lower", from.fps.p95Ms, to.fps.p95Ms),
    mk("saveWorldMs", "SaveWorld", "ms", "lower", from.latency.saveWorldMs, to.latency.saveWorldMs),
    mk("rconMs", "RCON", "ms", "lower", from.latency.rconMs, to.latency.rconMs),
  ];
}

export function evaluateCellGaps(rec: GrindRecord, targets: CellTargets): CellGapItem[] {
  const gaps: CellGapItem[] = [];

  if (isFiniteNum(rec.fps.mean)) {
    const fpsGoal = targets.stretchFps && rec.side === "client" ? targets.stretchFps : targets.minFps;
    if (rec.fps.mean < targets.minFps) {
      const ratio = round((targets.minFps - rec.fps.mean) / targets.minFps, 3);
      const mult = rec.fps.mean > 0 ? round(fpsGoal / rec.fps.mean, 2) : 99;
      gaps.push({
        metric: "fps",
        actual: rec.fps.mean,
        target: targets.minFps,
        unit: "FPS",
        gapScore: round(ratio * 100, 1),
        summary: `FPS ${rec.fps.mean.toFixed(1)} vs >=${targets.minFps}${targets.stretchFps && rec.side === "client" ? `/${targets.stretchFps}` : ""} (${mult}x to ${fpsGoal})`,
      });
    } else if (targets.stretchFps && rec.side === "client" && rec.fps.mean < targets.stretchFps) {
      const ratio = round(((targets.stretchFps - rec.fps.mean) / targets.stretchFps) * 0.5, 3);
      gaps.push({
        metric: "fps_stretch",
        actual: rec.fps.mean,
        target: targets.stretchFps,
        unit: "FPS",
        gapScore: round(ratio * 100, 1),
        summary: `FPS ${rec.fps.mean.toFixed(1)} vs ${targets.stretchFps} stretch`,
      });
    }
  }

  if (targets.maxGpuMs !== undefined && isFiniteNum(rec.gpu.ms) && rec.gpu.ms > targets.maxGpuMs) {
    const ratio = (rec.gpu.ms - targets.maxGpuMs) / targets.maxGpuMs;
    gaps.push({
      metric: "gpu_ms",
      actual: rec.gpu.ms,
      target: targets.maxGpuMs,
      unit: "ms",
      gapScore: round(ratio * 60, 1),
      summary: `GPU ${rec.gpu.ms.toFixed(2)} ms vs <=${targets.maxGpuMs} ms`,
    });
  }

  if (targets.maxVramMb !== undefined && isFiniteNum(rec.gpu.vramMb) && rec.gpu.vramMb > targets.maxVramMb) {
    const ratio = (rec.gpu.vramMb - targets.maxVramMb) / targets.maxVramMb;
    gaps.push({
      metric: "vram_mb",
      actual: rec.gpu.vramMb,
      target: targets.maxVramMb,
      unit: "MB",
      gapScore: round(ratio * 100, 1),
      summary: `VRAM ${(rec.gpu.vramMb / 1024).toFixed(2)} GB vs <=${(targets.maxVramMb / 1024).toFixed(1)} GB (+${Math.round(rec.gpu.vramMb - targets.maxVramMb)} MB)`,
    });
  }

  const ramVal = isFiniteNum(rec.ram.wsMb) ? rec.ram.wsMb : rec.ram.peakWsMb;
  if (isFiniteNum(ramVal) && ramVal > targets.maxRamMb) {
    const ratio = (ramVal - targets.maxRamMb) / targets.maxRamMb;
    gaps.push({
      metric: "ram_mb",
      actual: ramVal,
      target: targets.maxRamMb,
      unit: "MB",
      gapScore: round(ratio * 100, 1),
      summary: `RAM ${(ramVal / 1024).toFixed(2)} GB vs <=${(targets.maxRamMb / 1024).toFixed(1)} GB (+${Math.round(ramVal - targets.maxRamMb)} MB)`,
    });
  }

  if (targets.maxCpuPct !== undefined && isFiniteNum(rec.cpu.pct) && rec.cpu.pct > targets.maxCpuPct) {
    const ratio = (rec.cpu.pct - targets.maxCpuPct) / targets.maxCpuPct;
    gaps.push({
      metric: "cpu_pct",
      actual: rec.cpu.pct,
      target: targets.maxCpuPct,
      unit: "%",
      gapScore: round(ratio * 100, 1),
      summary: `CPU ${rec.cpu.pct.toFixed(1)}% vs <=${targets.maxCpuPct}%`,
    });
  }

  if (targets.maxStalls !== undefined && isFiniteNum(rec.fps.stalls) && rec.fps.stalls > targets.maxStalls) {
    gaps.push({
      metric: "stalls",
      actual: rec.fps.stalls,
      target: targets.maxStalls,
      unit: "stalls",
      gapScore: round(rec.fps.stalls * 40, 1),
      summary: `Stalls ${rec.fps.stalls} vs ${targets.maxStalls}`,
    });
  }

  if (targets.maxHitches25 !== undefined && isFiniteNum(rec.fps.hitches25) && rec.fps.hitches25 > targets.maxHitches25) {
    gaps.push({
      metric: "hitches25",
      actual: rec.fps.hitches25,
      target: targets.maxHitches25,
      unit: "hitches",
      gapScore: round(Math.min(120, (rec.fps.hitches25 - targets.maxHitches25) * 4), 1),
      summary: `Hitches(>25ms) ${rec.fps.hitches25} vs <=${targets.maxHitches25}`,
    });
  }

  if (
    targets.maxSaveWorldMs !== undefined &&
    isFiniteNum(rec.latency.saveWorldMs) &&
    rec.latency.saveWorldMs > targets.maxSaveWorldMs
  ) {
    const ratio = (rec.latency.saveWorldMs - targets.maxSaveWorldMs) / targets.maxSaveWorldMs;
    gaps.push({
      metric: "saveworld_ms",
      actual: rec.latency.saveWorldMs,
      target: targets.maxSaveWorldMs,
      unit: "ms",
      gapScore: round(ratio * 70, 1),
      summary: `SaveWorld ${rec.latency.saveWorldMs.toFixed(1)} ms vs <=${targets.maxSaveWorldMs} ms`,
    });
  }

  if (
    targets.maxStreamP50Us !== undefined &&
    isFiniteNum(rec.latency.streamP50Us) &&
    rec.latency.streamP50Us > targets.maxStreamP50Us
  ) {
    const ratio = (rec.latency.streamP50Us - targets.maxStreamP50Us) / targets.maxStreamP50Us;
    gaps.push({
      metric: "stream_p50_us",
      actual: rec.latency.streamP50Us,
      target: targets.maxStreamP50Us,
      unit: "us",
      gapScore: round(Math.min(100, ratio * 25), 1),
      summary: `Stream p50 ${rec.latency.streamP50Us} us vs <=${targets.maxStreamP50Us} us`,
    });
  }

  if (
    targets.maxStreamMbS !== undefined &&
    isFiniteNum(rec.latency.streamMbS) &&
    rec.latency.streamMbS > targets.maxStreamMbS
  ) {
    const ratio = (rec.latency.streamMbS - targets.maxStreamMbS) / targets.maxStreamMbS;
    gaps.push({
      metric: "stream_mb_s",
      actual: rec.latency.streamMbS,
      target: targets.maxStreamMbS,
      unit: "MB/s",
      gapScore: round(ratio * 80, 1),
      summary: `Stream ${rec.latency.streamMbS.toFixed(1)} MB/s vs <=${targets.maxStreamMbS} MB/s`,
    });
  }

  gaps.sort((a, b) => b.gapScore - a.gapScore);
  return gaps;
}

export function buildMatrixReportCore(
  records: GrindRecord[],
  ledgerPath: string,
  targetsByCell: Record<CellKey, CellTargets>,
  includeGtRt = false,
): GrindMatrixReport {
  const byCell = new Map<CellKey, GrindRecord[]>();
  for (const c of ALL_CELLS) byCell.set(c.key, []);
  for (const r of records) {
    const key: CellKey = `${r.side}:${r.tier}`;
    byCell.get(key)?.push(r);
  }

  const cells: CellReport[] = ALL_CELLS.map(({ side, tier, key }) => {
    const list = byCell.get(key) ?? [];
    const targets = targetsByCell[key];
    if (list.length === 0) {
      return {
        side,
        tier,
        key,
        status: "pending",
        count: 0,
        targets,
        baseline: null,
        previous: null,
        latest: null,
        diffVsBaseline: [],
        diffVsPrevious: [],
        gaps: [],
        totalGapScore: 0,
        worstGap: null,
      };
    }

    const baseline = list[0];
    const latest = list[list.length - 1];
    const previous = list.length >= 2 ? list[list.length - 2] : null;
    const gaps = evaluateCellGaps(latest, targets);
    const totalGapScore = round(gaps.reduce((s, g) => s + g.gapScore, 0), 1);

    return {
      side,
      tier,
      key,
      status: gaps.length === 0 ? "pass" : "gap",
      count: list.length,
      targets,
      baseline,
      previous,
      latest,
      diffVsBaseline: list.length >= 2 ? computeRecordDiffCore(baseline, latest, includeGtRt) : [],
      diffVsPrevious: previous ? computeRecordDiffCore(previous, latest, includeGtRt) : [],
      gaps,
      totalGapScore,
      worstGap: gaps[0] ?? null,
    };
  });

  const pendingCells = cells.filter((c) => c.status === "pending").map((c) => c.key);
  const measuredWithGaps = cells
    .filter((c) => c.status === "gap")
    .sort((a, b) => b.totalGapScore - a.totalGapScore);

  let priorityCell: CellKey | null = null;
  let priorityReason = "All measured cells meet target thresholds.";
  if (measuredWithGaps.length > 0) {
    const top = measuredWithGaps[0];
    priorityCell = top.key;
    priorityReason = `${top.key} (gap score ${top.totalGapScore}): ${top.gaps
      .slice(0, 3)
      .map((g) => g.summary)
      .join(" | ")}`;
  } else if (pendingCells.length > 0) {
    priorityCell = pendingCells[0];
    priorityReason = `${pendingCells[0]} has no measured baseline yet (pending).`;
  }

  return {
    ts: new Date().toISOString(),
    ledgerPath: normalizeSourcePath(ledgerPath),
    totalRecords: records.length,
    measuredCells: cells.filter((c) => c.status !== "pending").length,
    pendingCells,
    cells,
    priorityCell,
    priorityReason,
  };
}

export function fmtNum(v: number | null | undefined, digits = 1, suffix = ""): string {
  return isFiniteNum(v) ? `${v.toFixed(digits)}${suffix}` : "-";
}

export function fmtGb(mb: number | null | undefined): string {
  return isFiniteNum(mb) ? `${(mb / 1024).toFixed(2)}G` : "-";
}

export function fmtDeltaInline(deltas: MetricDelta[], keys: string[]): string {
  const parts: string[] = [];
  for (const k of keys) {
    const d = deltas.find((x) => x.key === k);
    if (!d || d.diff === null) continue;
    const sign = d.diff > 0 ? "+" : "";
    const pctStr = d.pct !== null ? ` (${sign}${d.pct.toFixed(1)}%)` : "";
    const mark = d.improved === true ? "OK" : d.improved === false ? "REG" : "=";
    parts.push(`${d.label} ${sign}${d.diff.toFixed(1)}${d.unit}${pctStr}[${mark}]`);
  }
  return parts.join(", ");
}

export function formatMatrixReportCore(report: GrindMatrixReport, opts: { diff?: boolean; engine?: "ASA" | "ASE" } = {}): string {
  const lines: string[] = [];
  lines.push(
    `${opts.engine ?? "ASA"} 6-Cell Performance Matrix (${report.measuredCells}/6 measured, ${report.totalRecords} ledger records)`,
  );
  lines.push(`Ledger: ${report.ledgerPath}`);
  lines.push("");

  const header = [
    "CELL".padEnd(13),
    "STATUS".padEnd(8),
    "GPU / VRAM".padEnd(24),
    "RAM (WS/Priv)".padEnd(18),
    "CPU".padEnd(20),
    "FPS / TICK".padEnd(25),
    "LATENCY".padEnd(28),
    "TAG @ COMMIT",
  ].join(" | ");
  lines.push(header);
  lines.push("-".repeat(header.length + 12));

  for (const c of report.cells) {
    if (c.status === "pending" || !c.latest) {
      lines.push(
        [
          c.key.padEnd(13),
          "PENDING".padEnd(8),
          "pending".padEnd(24),
          "pending".padEnd(18),
          "pending".padEnd(20),
          "pending".padEnd(25),
          "pending".padEnd(28),
          "(unmeasured — run grind)",
        ].join(" | "),
      );
      continue;
    }

    const r = c.latest;
    const statusLabel = c.status === "pass" ? "PASS" : `GAP(${c.gaps.length})`;
    const gpuCol =
      c.side === "client"
        ? `${fmtNum(r.gpu.ms, 1, "ms")} ${fmtGb(r.gpu.vramMb)} sp:${fmtNum(r.gpu.spillMb, 0, "M")}`
        : "n/a (CPU server)";
    const ramCol = `${fmtGb(r.ram.wsMb ?? r.ram.peakWsMb)} / ${fmtGb(r.ram.privMb)}`;
    const cpuCol =
      c.side === "client"
        ? `${fmtNum(r.cpu.cores, 1, "c")} G:${fmtNum(r.cpu.gtMs, 1)} R:${fmtNum(r.cpu.rtMs, 1)}`
        : opts.engine === "ASE"
          ? r.cpu.gtMs !== null
            ? `${fmtNum(r.cpu.pct, 1, "%")} GT:${fmtNum(r.cpu.gtMs, 2)}m`
            : `${fmtNum(r.cpu.pct, 1, "%")} (${fmtNum(r.cpu.cores, 2, "c")})`
          : `${fmtNum(r.cpu.pct, 1, "%")} (${fmtNum(r.cpu.cores, 2, "c")})`;
    const fpsCol =
      c.side === "client"
        ? `${fmtNum(r.fps.mean, 1)} (1%:${fmtNum(r.fps.low1Pct, 1)} h:${r.fps.hitches25 ?? "-"})`
        : `${fmtNum(r.fps.mean, 1)} (p95:${fmtNum(r.fps.p95Ms, 1)} s:${r.fps.stalls ?? "-"})`;
    const latCol =
      c.side === "client"
        ? `p50:${fmtNum(r.latency.frameP50Ms, 1)}m io:${r.latency.streamP50Us ?? "-"}u ${fmtNum(r.latency.streamMbS, 1, "M/s")}`
        : `p50:${fmtNum(r.latency.frameP50Ms, 1)}m sv:${fmtNum(r.latency.saveWorldMs, 1)}m rc:${fmtNum(r.latency.rconMs, 1)}m`;

    lines.push(
      [
        c.key.padEnd(13),
        statusLabel.padEnd(8),
        gpuCol.slice(0, 24).padEnd(24),
        ramCol.slice(0, 18).padEnd(18),
        cpuCol.slice(0, 20).padEnd(20),
        fpsCol.slice(0, 25).padEnd(25),
        latCol.slice(0, 28).padEnd(28),
        `${r.tag} @ ${r.commit} (n=${c.count})`,
      ].join(" | "),
    );

    if (opts.engine !== "ASE" && r.gpu.passes?.active) {
      const p = r.gpu.passes;
      lines.push(
        `  gpu_passes: nanite=${fmtNum(p.baseNaniteMs, 2)} shad=${fmtNum(p.shadowsMs, 2)} lGI=${fmtNum(p.lumenGiMs, 2)} lRefl=${fmtNum(p.lumenReflMs, 2)} cloud=${fmtNum(p.cloudsMs, 2)} fog=${fmtNum(p.fogWaterMs, 2)} dlss=${fmtNum(p.dlssPostMs, 2)} other=${fmtNum(p.otherMs, 2)} ms`,
      );
    }

    if (opts.diff && c.diffVsBaseline.length > 0 && c.baseline) {
      const keys =
        opts.engine === "ASE"
          ? c.side === "client"
            ? ["fps", "low1", "gtMs", "rtMs", "gpuMs", "vramMb", "wsMb", "streamP50Us"]
            : ["fps", "wsMb", "cpuPct", "gtMs", "saveWorldMs", "rconMs"]
          : c.side === "client"
            ? ["fps", "gpuMs", "vramMb", "wsMb", "streamP50Us", "streamMbS"]
            : ["fps", "wsMb", "cpuPct", "saveWorldMs", "rconMs"];
      const baseStr = fmtDeltaInline(c.diffVsBaseline, keys);
      if (baseStr) {
        lines.push(`  vs base (${c.baseline.tag}@${c.baseline.commit}): ${baseStr}`);
      }
      if (c.previous && c.previous !== c.baseline) {
        const prevStr = fmtDeltaInline(c.diffVsPrevious, keys);
        if (prevStr) {
          lines.push(`  vs prev (${c.previous.tag}@${c.previous.commit}): ${prevStr}`);
        }
      }
    }
  }

  lines.push("");
  lines.push(`Biggest Gap / Next Priority: ${report.priorityReason}`);
  if (report.pendingCells.length > 0) {
    lines.push(`Pending (unmeasured) cells:  ${report.pendingCells.join(", ")}`);
  }
  lines.push(
    "Targets: Client >=100/200 FPS, <=4.0 GB VRAM, <=4.0 GB RAM | Server >=30 FPS 0 stalls, <=1.5/2.5 GB RAM, <=5/15/35% CPU",
  );
  return lines.join("\n");
}

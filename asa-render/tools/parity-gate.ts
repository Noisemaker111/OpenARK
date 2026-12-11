// parity-gate.ts — Stage 2 · Agent 2.2: Mandatory fast parity & <=5.0 ms GPU budget gate.
//
// The single scorecard every Stage 3 agent reads before/after a visual fix:
//   1. Regional parity: runs `ark_vk_replay.exe --ref <nativePng> --pair <vulkanPng>`
//      (stdout captured to an atomic temp file, then parsed — never parsed
//      straight off a live pipe) OR parses a pre-captured replay file
//      (`--regions-file`). Extracts all 8 regions (`all`, `sky_clouds`,
//      `obelisk`, `hands_1p`, `rocks_L`, `beach_shadow`, `water`, `trees_R`):
//      score, ssim, delta_e, hf_ratio, edge_corr, contrast, d_luma, diagnosis.
//   2. Pillars: runs `ark-render-lint.exe check [parity-audit.json] ... --out <tmp.json>` (the
//      stdout-immune flag) for E001–E010 status, OR parses `--lint-file`. The audit is
//      `--audit <parity-audit.json>`, else a sibling `parity-audit.json` beside
//      `--vulkan <vulkanPng>` auto-discovered when present (explicit wins). PNG inputs
//      accept `--pair <native> <vulkan>` or the `--native`/`--vulkan` aliases.
//   3. Hard NORTH_STAR.md budget: gpu_ms <= 5.0, vram_gb <= 3.7, fps >= 200.
//   4. Ranks the top-3 worst visual regions so the fix target is never a guess.
//   5. Writes ONE atomic JSON scorecard (`--out`, schema_version 1).
//
// Zero-GPU by design: `--dry-run` and `--regions-file`/`--lint-file` modes never
// spawn a native binary, so the whole gate is unit-testable off-PC.

import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import * as os from "node:os";
import path from "node:path";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");

/** Canonical regional-parity regions reported by `ark_vk_replay --pair` (Track 9). */
export const REGIONAL_NAMES = [
  "all",
  "sky_clouds",
  "obelisk",
  "hands_1p",
  "rocks_L",
  "beach_shadow",
  "water",
  "trees_R",
] as const;
export type RegionalName = (typeof REGIONAL_NAMES)[number];
const REGIONAL_SET = new Set<string>(REGIONAL_NAMES);

/** Hard NORTH_STAR.md physics budget (immutable — see root NORTH_STAR.md §2). */
export const GPU_BUDGET_MS = 5.0;
export const VRAM_BUDGET_GB = 3.7;
export const FPS_FLOOR = 200;

export const LINT_CODES = [
  "E001", "E002", "E003", "E004", "E005",
  "E006", "E007", "E008", "E009", "E010",
] as const;
export type LintCode = (typeof LINT_CODES)[number];

export interface RegionalParityRegion {
  region: RegionalName;
  /** Parity score normalized to [0, 1] (42.9% -> 0.429); null when unreported. */
  score: number | null;
  ssim: number | null;
  delta_e: number | null;
  hf_ratio: number | null;
  edge_corr: number | null;
  contrast: number | null;
  d_luma: number | null;
  diagnosis: string;
}

export interface GpuBudgetInput {
  gpu_ms?: number | null;
  vram_gb?: number | null;
  fps?: number | null;
}

export interface GpuBudgetVerdict {
  ok: boolean;
  gpu_ms: number | null;
  vram_gb: number | null;
  /** Reported fps, or derived GPU-only ceiling (1000 / gpu_ms) when unreported. */
  fps: number | null;
  fps_source: "reported" | "derived_gpu_ceiling" | null;
  limits: { gpu_ms: number; vram_gb: number; fps: number };
  /** gpu<=5ms is "on_track" for 200+ FPS even below 200 overall; gpu>5ms is "off_track". */
  trajectory: "on_track" | "off_track" | "unknown";
  failures: string[];
}

export interface LintCodeStatus {
  code: LintCode;
  status: "PASS" | "FAIL" | "NO_EVIDENCE";
  errors: number;
  warnings: number;
}

export interface LintStatus {
  ok: boolean;
  error_count: number;
  warning_count: number;
  failing_codes: LintCode[];
  by_code: Record<string, LintCodeStatus>;
  pillars: Array<{ pillar: string; errors: number; warnings: number; status: string }>;
  source: string;
}

export interface WorstRegion extends RegionalParityRegion {
  rank: number;
}

export interface ParityScorecard {
  schema_version: 1;
  ok: boolean;
  budget_ok: boolean;
  budget: GpuBudgetVerdict;
  parity_summary: {
    region_count: number;
    missing_regions: RegionalName[];
    all_score: number | null;
    mean_score_excl_all: number | null;
    worst_region: string | null;
    worst_score: number | null;
    worst_diagnosis: string | null;
  };
  regions: RegionalParityRegion[];
  worst_regions: WorstRegion[];
  lint_status: LintStatus | null;
  failures: string[];
  meta: Record<string, unknown>;
}

// ============================================================================
// Track 9 `island-rYESx4` fixture (docs/PHASE2_DROPIN_RUST_RENDERER.md) — the
// exact first-contact regional table. Used by --dry-run and unit tests only.
// ============================================================================

export const TRACK9_REGIONS_TEXT = [
  "| Region | Score | SSIM | ΔE | HFx | Edge Corr | ContrastX | dLuma | Diagnosis |",
  "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |",
  "| `all` | `54.1%` | `0.411` | `18.4` | `1.53x` | `0.392` | `1.02x` | `+0.2` | `STRUCTURAL_DRIFT` |",
  "| `sky_clouds` | `73.1%` | `0.784` | `12.3` | `1.49x` | `0.540` | `1.01x` | `-2.9` | `CLOSE_MATCH` |",
  "| `obelisk` | `60.8%` | `0.571` | `16.7` | `1.70x` | `0.580` | `1.14x` | `-21.4` | `NOISY_OR_OVERSHARPENED` |",
  "| `hands_1p` | `57.1%` | `0.417` | `14.3` | `0.87x` | `0.278` | `1.31x` | `-12.9` | `STRUCTURAL_DRIFT` |",
  "| `rocks_L` | `56.9%` | `0.405` | `21.4` | `1.15x` | `0.411` | `1.00x` | `-6.4` | `STRUCTURAL_DRIFT` |",
  "| `beach_shadow` | `46.7%` | `0.332` | `19.6` | `0.79x` | `0.049` | `1.28x` | `+12.6` | `MISALIGNED_OR_MISSING_GEO` |",
  "| `water` | `44.0%` | `0.224` | `16.2` | `1.61x` | `0.133` | `1.06x` | `-1.6` | `MISALIGNED_OR_MISSING_GEO` |",
  "| `trees_R` | `42.9%` | `0.258` | `22.8` | `1.77x` | `0.323` | `1.05x` | `+2.7` | `COLOR_OR_LIGHTING_MISMATCH` |",
].join("\n");

// ============================================================================
// Regional parity parsing (JSON shapes + markdown/plain/key=value text tables)
// ============================================================================

const ANSI_ESCAPE_RE = /\u001b\[[0-9;?]*[ -/]*[@-~]/g;

function stripAnsi(s: string): string {
  return s.replace(ANSI_ESCAPE_RE, "");
}

function canonicalRegion(raw: unknown): RegionalName | null {
  if (typeof raw !== "string") return null;
  const cleaned = stripAnsi(raw).trim().replace(/`/g, "").trim();
  const hit = REGIONAL_NAMES.find((n) => n.toLowerCase() === cleaned.toLowerCase());
  return hit ?? null;
}

/** Coerce `"42.9%"`, `"1.77x"`, `"+2.7"`, numbers -> finite number or null. */
export function parseMetricNumber(v: unknown): number | null {
  if (typeof v === "number") return Number.isFinite(v) ? v : null;
  if (typeof v === "string") {
    // Anchored: the whole (trimmed) token must be a number with an optional
    // `%`/`x` suffix. Junk like "NaN123" or "abc123" must NOT yield 123.
    const m = stripAnsi(v).trim().replace(/`/g, "").replace(/,/g, "").match(/^([-+]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][-+]?\d+)?)\s*[%xX]?$/);
    if (!m) return null;
    const n = Number(m[1]);
    return Number.isFinite(n) ? n : null;
  }
  return null;
}

function pickNum(obj: Record<string, unknown>, keys: string[]): number | null {
  for (const k of keys) {
    if (k in obj) return parseMetricNumber(obj[k]);
  }
  return null;
}

/** Scores arrive as percent (42.9) or fraction (0.429); normalize to [0, 1]. Out-of-range scores are invalid -> null. */
function normalizeScore(v: number | null): number | null {
  if (v === null || !Number.isFinite(v)) return null;
  const scaled = v > 1 ? v / 100 : v;
  return scaled >= 0 && scaled <= 1 ? round(scaled, 6) : null;
}

function round(v: number, digits = 4): number {
  const f = 10 ** digits;
  return Math.round(v * f) / f;
}

function regionFromObject(nameRaw: unknown, obj: Record<string, unknown>): RegionalParityRegion | null {
  const region = canonicalRegion(nameRaw ?? obj.region ?? obj.name);
  if (!region) return null;
  const diagRaw = obj.diagnosis ?? obj.diag ?? obj.status ?? "";
  return {
    region,
    score: normalizeScore(
      pickNum(obj, ["score_100", "score", "pct", "percent", "parity", "score_pct", "scorePct"]),
    ),
    ssim: pickNum(obj, ["ssim", "SSIM"]),
    delta_e: pickNum(obj, ["delta_e", "deltaE", "deltaE_mean", "dE", "de", "ΔE"]),
    hf_ratio: pickNum(obj, ["hf_ratio", "hfRatio", "hf", "hfx", "HFx", "hf_x"]),
    edge_corr: pickNum(obj, ["edge_corr", "edgeCorr", "edge", "edge_correlation"]),
    contrast: pickNum(obj, ["contrast", "contrast_x", "contrastX", "contrast_ratio"]),
    d_luma: pickNum(obj, ["d_luma", "dLuma", "dluma", "d_lum", "luma_delta", "lumaDelta"]),
    diagnosis: typeof diagRaw === "string" ? diagRaw.trim() : String(diagRaw ?? ""),
  };
}

function collectJsonRegions(value: unknown): RegionalParityRegion[] {
  const out: RegionalParityRegion[] = [];
  const push = (r: RegionalParityRegion | null) => {
    if (r && !out.some((x) => x.region === r.region)) out.push(r);
  };
  if (Array.isArray(value)) {
    for (const item of value) {
      if (item && typeof item === "object") push(regionFromObject(undefined, item as Record<string, unknown>));
    }
    return out;
  }
  if (value && typeof value === "object") {
    const obj = value as Record<string, unknown>;
    for (const key of ["regions", "regional", "regional_parity", "parity", "results", "data"]) {
      if (Array.isArray(obj[key])) return collectJsonRegions(obj[key]);
      if (obj[key] && typeof obj[key] === "object") {
        for (const [name, sub] of Object.entries(obj[key] as Record<string, unknown>)) {
          if (sub && typeof sub === "object") push(regionFromObject(name, sub as Record<string, unknown>));
        }
        if (out.length > 0) return out;
      }
    }
    // Keyed map directly at the top level: {"trees_R": {...}, ...}
    for (const [name, sub] of Object.entries(obj)) {
      if (sub && typeof sub === "object" && canonicalRegion(name)) {
        push(regionFromObject(name, sub as Record<string, unknown>));
      }
    }
    if (out.length === 0) push(regionFromObject(undefined, obj));
  }
  return out;
}

type ColumnKey = "region" | "score" | "ssim" | "delta_e" | "hf_ratio" | "edge_corr" | "contrast" | "d_luma" | "diagnosis";

function columnKeyForHeader(cell: string): ColumnKey | null {
  const c = cell.toLowerCase();
  if (c.includes("region")) return "region";
  if (c.includes("score") || c.includes("parity") || c.includes("pct")) return "score";
  if (c.includes("ssim")) return "ssim";
  if (c.includes("delta") || c.includes("δ") || c === "de") return "delta_e";
  if (c.includes("hf")) return "hf_ratio";
  if (c.includes("edge")) return "edge_corr";
  if (c.includes("contrast")) return "contrast";
  if (c.includes("luma")) return "d_luma";
  if (c.includes("diagnos")) return "diagnosis";
  return null;
}

const NUM_TOKEN = /^[-+]?\d+(?:\.\d+)?(?:[eE][-+]?\d+)?%?x?$/;

function parseTextRegions(text: string): RegionalParityRegion[] {
  const out: RegionalParityRegion[] = [];
  const seen = new Set<string>();
  let headerMap: ColumnKey[] | null = null;

  const pushCells = (cells: string[]) => {
    const get = (i: number) => (i >= 0 && i < cells.length ? cells[i] : "");
    let region: RegionalName | null = null;
    let score: number | null = null;
    let ssim: number | null = null;
    let deltaE: number | null = null;
    let hf: number | null = null;
    let edge: number | null = null;
    let contrast: number | null = null;
    let dLuma: number | null = null;
    let diagnosis = "";
    if (headerMap) {
      headerMap.forEach((key, i) => {
        const cell = get(i).trim();
        if (key === "region") region = canonicalRegion(cell);
        else if (key === "score") score = normalizeScore(parseMetricNumber(cell));
        else if (key === "ssim") ssim = parseMetricNumber(cell);
        else if (key === "delta_e") deltaE = parseMetricNumber(cell);
        else if (key === "hf_ratio") hf = parseMetricNumber(cell);
        else if (key === "edge_corr") edge = parseMetricNumber(cell);
        else if (key === "contrast") contrast = parseMetricNumber(cell);
        else if (key === "d_luma") dLuma = parseMetricNumber(cell);
        else if (key === "diagnosis") diagnosis = cell.replace(/`/g, "").trim();
      });
    } else {
      // Positional fallback (documented replay table order), whitespace form.
      region = canonicalRegion(get(0));
      if (!region) return;
      score = normalizeScore(parseMetricNumber(get(1)));
      ssim = parseMetricNumber(get(2));
      deltaE = parseMetricNumber(get(3));
      hf = parseMetricNumber(get(4));
      edge = parseMetricNumber(get(5));
      contrast = parseMetricNumber(get(6));
      dLuma = parseMetricNumber(get(7));
      diagnosis = get(8).replace(/`/g, "").trim();
    }
    if (!region || seen.has(region)) return;
    seen.add(region);
    out.push({ region, score, ssim, delta_e: deltaE, hf_ratio: hf, edge_corr: edge, contrast, d_luma: dLuma, diagnosis });
  };

  for (const rawLine of text.split(/\r?\n/)) {
    const line = stripAnsi(rawLine).trim();
    if (!line) continue;

    // Markdown pipe row.
    if (line.includes("|")) {
      const cells = line.split("|").map((c) => c.trim()).filter((c, i, a) => !(c === "" && (i === 0 || i === a.length - 1)));
      if (cells.length >= 2 && cells.every((c) => /^[\s:.-]*$/.test(c))) continue; // separator row
      const keys = cells.map(columnKeyForHeader);
      if (keys.filter(Boolean).length >= 3 && keys.includes("region")) {
        headerMap = keys.map((k) => k ?? "diagnosis");
        continue;
      }
      if (canonicalRegion(cells[0])) pushCells(cells);
      continue;
    }

    // key=value line: trees_R score=42.9% ssim=0.258 delta_e=22.8 ...
    const firstTok = line.split(/\s+/)[0] ?? "";
    const region = canonicalRegion(firstTok.replace(/:$/, ""));
    if (!region) continue;
    if (line.includes("=")) {
      const kv: Record<string, unknown> = { region };
      for (const m of line.matchAll(/([A-Za-z0-9_Δ]+)=([^\s]+)/g)) {
        const key = m[1].toLowerCase();
        if (key === "diagnosis" || key === "diag") kv.diagnosis = m[2];
        else kv[key] = m[2];
      }
      const r = regionFromObject(region, kv);
      if (r && !seen.has(region)) {
        seen.add(region);
        out.push(r);
      }
      continue;
    }

    // Plain whitespace columns: trees_R 42.9% 0.258 22.8 1.77x 0.323 1.05x +2.7 COLOR_...
    const tokens = line.replace(/:$/, "").split(/\s+/);
    if (tokens.length >= 4 && NUM_TOKEN.test(tokens[1] ?? "")) pushCells(tokens);
  }
  return out;
}

/**
 * Parse the 8 regional parity metrics from `ark_vk_replay --pair` output.
 * Accepts a JSON string/object (array, `{regions:[...]}`, or keyed map) or a
 * text table (markdown, whitespace columns, or key=value lines). Throws when
 * no canonical region row is found — never silently returns an empty table.
 */
export function parseRegionalParity(input: string | unknown): RegionalParityRegion[] {
  let regions: RegionalParityRegion[] = [];
  if (typeof input === "string") {
    const trimmed = input.trim();
    let json: unknown;
    let parsedJson = false;
    try {
      json = JSON.parse(trimmed);
      parsedJson = true;
    } catch {
      const start = trimmed.search(/[[{]/);
      const end = Math.max(trimmed.lastIndexOf("}"), trimmed.lastIndexOf("]"));
      if (start >= 0 && end > start) {
        try {
          json = JSON.parse(trimmed.slice(start, end + 1));
          parsedJson = true;
        } catch {
          parsedJson = false;
        }
      }
    }
    regions = parsedJson ? collectJsonRegions(json) : parseTextRegions(input);
    if (regions.length === 0) regions = parseTextRegions(input);
  } else {
    regions = collectJsonRegions(input);
  }
  if (regions.length === 0) {
    throw new Error(
      "no regional parity rows parsed (expected the 8 canonical regions: " + REGIONAL_NAMES.join(", ") + ")",
    );
  }
  return regions;
}

/** Pull optional gpu_ms/vram/fps hints out of a replay JSON payload, when present. */
export function extractBudgetHints(input: unknown): GpuBudgetInput {
  if (!input || typeof input !== "object") return {};
  const obj = input as Record<string, unknown>;
  const gpu = pickNum(obj, ["gpu_ms", "gpuMs", "gpu_time_ms"]);
  const vram = pickNum(obj, ["vram_gb", "vram_gib", "vramGb", "vramGiB"]);
  const fps = pickNum(obj, ["fps", "FPS"]);
  const out: GpuBudgetInput = {};
  if (gpu !== null) out.gpu_ms = gpu;
  if (vram !== null) out.vram_gb = vram;
  if (fps !== null) out.fps = fps;
  return out;
}

/**
 * Rank the top-N worst visual regions (lowest score first; `all` is the
 * whole-frame aggregate and is never ranked). Ties break on higher delta_e,
 * then region name, so the ranking is fully deterministic.
 */
export function rankWorstRegions(regions: readonly RegionalParityRegion[], topN = 3): WorstRegion[] {
  if (typeof topN !== "number" || Number.isNaN(topN) || topN <= 0) return [];
  const n = Number.isFinite(topN) ? Math.floor(topN) : Number.MAX_SAFE_INTEGER;
  const seen = new Set<string>();
  const eligible: RegionalParityRegion[] = [];
  for (const r of regions) {
    if (r.region === "all") continue;
    if (typeof r.score !== "number" || !Number.isFinite(r.score)) continue;
    if (seen.has(r.region)) continue;
    seen.add(r.region);
    eligible.push(r);
  }
  return eligible
    .sort((a, b) => {
      const sa = a.score as number;
      const sb = b.score as number;
      if (sa !== sb) return sa - sb;
      const da = typeof a.delta_e === "number" && Number.isFinite(a.delta_e) ? a.delta_e : -1;
      const db = typeof b.delta_e === "number" && Number.isFinite(b.delta_e) ? b.delta_e : -1;
      if (da !== db) return db - da;
      return a.region.localeCompare(b.region);
    })
    .slice(0, n)
    .map((r, i) => ({ ...r, rank: i + 1 }));
}

// ============================================================================
// Hard GPU budget gate (NORTH_STAR.md §2)
// ============================================================================

export function evaluateGpuBudget(input: GpuBudgetInput): GpuBudgetVerdict {
  const gpuMs = typeof input.gpu_ms === "number" && Number.isFinite(input.gpu_ms) ? input.gpu_ms : null;
  const vramGb = typeof input.vram_gb === "number" && Number.isFinite(input.vram_gb) ? input.vram_gb : null;
  const reportedFps = typeof input.fps === "number" && Number.isFinite(input.fps) ? input.fps : null;
  const derivedFps = gpuMs !== null && gpuMs > 0 ? 1000 / gpuMs : null;
  const fps =
    reportedFps !== null && Number.isFinite(reportedFps)
      ? reportedFps
      : derivedFps !== null && Number.isFinite(derivedFps)
        ? derivedFps
        : null;

  const failures: string[] = [];
  if (gpuMs === null) {
    failures.push(`gpu_ms missing: cannot prove the <= ${GPU_BUDGET_MS} ms (${FPS_FLOOR}+ FPS) budget — fail closed`);
  } else if (gpuMs <= 0) {
    failures.push(`gpu_ms=${gpuMs} <= 0 is not a real GPU frame time — dead/invalid timer, fail closed`);
  } else if (gpuMs > GPU_BUDGET_MS) {
    failures.push(
      `gpu_ms=${gpuMs} > ${GPU_BUDGET_MS} ms budget — DISQUALIFIED from ${FPS_FLOOR}+ FPS (200 FPS requires <= 5.0 ms total GPU frame time)`,
    );
  }
  if (vramGb === null) {
    failures.push(`vram_gb missing: cannot prove the <= ${VRAM_BUDGET_GB} GiB VRAM budget — fail closed`);
  } else if (vramGb <= 0) {
    failures.push(`vram_gb=${vramGb} <= 0 is not a real VRAM reading — fail closed`);
  } else if (vramGb > VRAM_BUDGET_GB) {
    failures.push(`vram_gb=${vramGb} > ${VRAM_BUDGET_GB} GiB budget (RTX 3070 1080p cap)`);
  }
  if (reportedFps !== null && reportedFps <= 0) {
    failures.push(`fps=${reportedFps} <= 0 is not a real frame rate — fail closed`);
  }
  if (reportedFps !== null && reportedFps < FPS_FLOOR && gpuMs !== null && gpuMs > GPU_BUDGET_MS) {
    failures.push(`fps=${reportedFps} < ${FPS_FLOOR} and gpu_ms=${gpuMs} > ${GPU_BUDGET_MS} ms — off the 200+ FPS trajectory`);
  }

  const trajectory: GpuBudgetVerdict["trajectory"] =
    gpuMs === null || gpuMs <= 0 ? "unknown" : gpuMs <= GPU_BUDGET_MS ? "on_track" : "off_track";

  return {
    ok: failures.length === 0,
    gpu_ms: gpuMs,
    vram_gb: vramGb,
    fps: fps === null ? null : round(fps, 1),
    fps_source: reportedFps !== null ? "reported" : fps !== null ? "derived_gpu_ceiling" : null,
    limits: { gpu_ms: GPU_BUDGET_MS, vram_gb: VRAM_BUDGET_GB, fps: FPS_FLOOR },
    trajectory,
    failures,
  };
}

// ============================================================================
// ark-render-lint E001–E010 status parsing (LintResult JSON via --out file)
// ============================================================================

/** Parse an `ark-render-lint check --out` LintResult JSON (or its text form). */
export function parseLintReport(input: unknown, source = "lint-report"): LintStatus {
  let obj: Record<string, unknown> | null = null;
  if (typeof input === "string") {
    try {
      const parsed: unknown = JSON.parse(input);
      if (parsed && typeof parsed === "object") obj = parsed as Record<string, unknown>;
    } catch {
      obj = null;
    }
    if (obj === null) {
      // Text fallback: scan `E010 ... FAIL` style lines.
      const byCode: Record<string, LintCodeStatus> = {};
      for (const code of LINT_CODES) byCode[code] = { code, status: "NO_EVIDENCE", errors: 0, warnings: 0 };
      let errors = 0;
      let warnings = 0;
      for (const m of input.matchAll(/\b([EW]\d{3})\b[^\n]*?\b(FAIL|PASS|ERROR|WARN(?:ING)?)\b/gi)) {
        const code = m[1].toUpperCase();
        if (code in byCode) {
          const failed = /FAIL|ERROR/.test(m[2].toUpperCase());
          byCode[code].status = failed ? "FAIL" : "PASS";
          if (failed) { byCode[code].errors++; errors++; } else { byCode[code].warnings++; warnings++; }
        }
      }
      const sawAnyCode = Object.values(byCode).some((s) => s.status !== "NO_EVIDENCE");
      return {
        ok: sawAnyCode && errors === 0,
        error_count: errors,
        warning_count: warnings,
        failing_codes: LINT_CODES.filter((c) => byCode[c].status === "FAIL"),
        by_code: byCode,
        pillars: [],
        source,
      };
    }
  } else if (input && typeof input === "object") {
    obj = input as Record<string, unknown>;
  }
  if (obj === null) {
    const byCode: Record<string, LintCodeStatus> = {};
    for (const code of LINT_CODES) byCode[code] = { code, status: "NO_EVIDENCE", errors: 0, warnings: 0 };
    return {
      ok: false,
      error_count: 1,
      warning_count: 0,
      failing_codes: [],
      by_code: byCode,
      pillars: [],
      source,
    };
  }

  const rawDiagnostics = Array.isArray(obj.diagnostics) ? obj.diagnostics : [];
  const diagnostics: Array<Record<string, unknown>> = rawDiagnostics.filter(
    (d): d is Record<string, unknown> => !!d && typeof d === "object",
  );
  const isErrorDiag = (d: Record<string, unknown>): boolean => {
    const severity = String(d.severity ?? "").toLowerCase();
    const code = String(d.code ?? "").trim().toUpperCase();
    return /error|fatal|critical|fail/.test(severity) || /^E\d{3}$/.test(code);
  };
  const byCode: Record<string, LintCodeStatus> = {};
  for (const code of LINT_CODES) byCode[code] = { code, status: "PASS", errors: 0, warnings: 0 };
  for (const d of diagnostics) {
    const code = String(d.code ?? "").toUpperCase();
    if (!(code in byCode)) continue;
    if (isErrorDiag(d)) {
      byCode[code].status = "FAIL";
      byCode[code].errors++;
    } else {
      byCode[code].warnings++;
    }
  }
  const diagErrors = diagnostics.filter(isErrorDiag).length;
  const diagWarnings = diagnostics.length - diagErrors;
  const rawErrorCount = parseMetricNumber(obj.error_count);
  const rawWarningCount = parseMetricNumber(obj.warning_count);
  const errorCountMalformed =
    "error_count" in obj &&
    (rawErrorCount === null || (rawErrorCount !== null && rawErrorCount < 0) || !Number.isFinite(rawErrorCount));
  const warningCountMalformed =
    "warning_count" in obj && (rawWarningCount === null || (rawWarningCount !== null && rawWarningCount < 0));
  let errorCount = rawErrorCount !== null && rawErrorCount >= 0 ? rawErrorCount : diagErrors;
  if (errorCountMalformed) errorCount = Math.max(errorCount, 1);
  errorCount = Math.max(errorCount, diagErrors);
  let warningCount = rawWarningCount !== null && rawWarningCount >= 0 ? rawWarningCount : diagWarnings;
  warningCount = Math.max(warningCount, diagWarnings);
  if (warningCountMalformed) warningCount = Math.max(warningCount, 1);
  if (diagnostics.length > 0 && errorCount === 0 && warningCount === 0) {
    errorCount = diagErrors;
    warningCount = diagWarnings;
  }
  // An empty/malformed report is no evidence — never a PASS.
  const malformedReport =
    errorCountMalformed ||
    warningCountMalformed ||
    (!(("error_count" in obj) || ("diagnostics" in obj)) && diagnostics.length === 0);
  const pillars = Array.isArray(obj.pillar_summary)
    ? (obj.pillar_summary as Array<Record<string, unknown>>).map((p) => ({
        pillar: String(p.pillar ?? ""),
        errors: parseMetricNumber(p.errors) ?? 0,
        warnings: parseMetricNumber(p.warnings) ?? 0,
        status: String(p.status ?? ""),
      }))
    : [];
  return {
    ok: errorCount === 0 && !malformedReport,
    error_count: errorCount,
    warning_count: warningCount,
    failing_codes: LINT_CODES.filter((c) => byCode[c].status === "FAIL"),
    by_code: byCode,
    pillars,
    source,
  };
}

// ============================================================================
// Scorecard assembly + atomic write
// ============================================================================

export interface ScorecardInput {
  regions: readonly RegionalParityRegion[];
  budget: GpuBudgetInput;
  lint: LintStatus | null;
  topN?: number;
  meta?: Record<string, unknown>;
}

const METRIC_KEYS = ["score", "ssim", "delta_e", "hf_ratio", "edge_corr", "contrast", "d_luma"] as const;

function regionHasInvalidMetric(r: RegionalParityRegion): boolean {
  for (const key of METRIC_KEYS) {
    const v = r[key];
    if (v === null || v === undefined) continue;
    if (typeof v !== "number" || !Number.isFinite(v)) return true;
  }
  if (typeof r.score === "number" && Number.isFinite(r.score) && (r.score < 0 || r.score > 1)) return true;
  return false;
}

export function buildScorecard(input: ScorecardInput): ParityScorecard {
  const budget = evaluateGpuBudget(input.budget);
  const present = new Set(input.regions.map((r) => r.region));
  const missing = REGIONAL_NAMES.filter((n) => !present.has(n));
  const allRaw = input.regions.find((r) => r.region === "all")?.score ?? null;
  const allScore = typeof allRaw === "number" && Number.isFinite(allRaw) && allRaw >= 0 && allRaw <= 1 ? allRaw : null;
  const scored = input.regions.filter(
    (r) => r.region !== "all" && typeof r.score === "number" && Number.isFinite(r.score) && r.score >= 0 && r.score <= 1,
  );
  const meanExclAll = scored.length > 0 ? round(scored.reduce((a, r) => a + (r.score as number), 0) / scored.length, 4) : null;
  const worst = rankWorstRegions(input.regions, 1)[0] ?? null;

  const failures: string[] = [...budget.failures];
  if (missing.length > 0) failures.push(`missing regional parity rows: ${missing.join(", ")}`);
  const counts = new Map<string, number>();
  for (const r of input.regions) counts.set(r.region, (counts.get(r.region) ?? 0) + 1);
  const dupes = [...counts.entries()].filter(([, n]) => n > 1).map(([name]) => name);
  if (dupes.length > 0) failures.push(`duplicate regional parity rows: ${dupes.join(", ")}`);
  const invalidRegions = input.regions.filter(regionHasInvalidMetric).map((r) => r.region);
  if (invalidRegions.length > 0) {
    failures.push(`invalid regional parity score/metric values (NaN, Infinity, or score outside [0,1]): ${[...new Set(invalidRegions)].join(", ")}`);
  }
  if (!input.regions.some((r) => r.region !== "all")) {
    failures.push("no non-`all` regional parity rows — nothing to rank, fail closed");
  }
  if (allScore === null && present.has("all")) {
    failures.push("`all` region score is missing or invalid (NaN/Infinity/outside [0,1])");
  }
  if (input.lint === null) {
    failures.push("lint status missing (no ark-render-lint E001–E010 evidence) — fail closed, never PASS on no evidence");
  } else if (!input.lint.ok) {
    failures.push(
      `ark-render-lint failed: ${input.lint.error_count} error(s), ${input.lint.warning_count} warning(s), failing=${input.lint.failing_codes.join(", ") || "n/a"}`,
    );
  }

  return {
    schema_version: 1,
    ok: failures.length === 0,
    budget_ok: budget.ok,
    budget,
    parity_summary: {
      region_count: input.regions.length,
      missing_regions: missing,
      all_score: allScore,
      mean_score_excl_all: meanExclAll,
      worst_region: worst?.region ?? null,
      worst_score: worst?.score ?? null,
      worst_diagnosis: worst?.diagnosis ?? null,
    },
    regions: input.regions.map((r) => ({
    ...r,
    score: typeof r.score === "number" && Number.isFinite(r.score) && r.score >= 0 && r.score <= 1 ? r.score : null,
    ssim: typeof r.ssim === "number" && Number.isFinite(r.ssim) ? r.ssim : null,
    delta_e: typeof r.delta_e === "number" && Number.isFinite(r.delta_e) ? r.delta_e : null,
    hf_ratio: typeof r.hf_ratio === "number" && Number.isFinite(r.hf_ratio) ? r.hf_ratio : null,
    edge_corr: typeof r.edge_corr === "number" && Number.isFinite(r.edge_corr) ? r.edge_corr : null,
    contrast: typeof r.contrast === "number" && Number.isFinite(r.contrast) ? r.contrast : null,
    d_luma: typeof r.d_luma === "number" && Number.isFinite(r.d_luma) ? r.d_luma : null,
  })),
    worst_regions: rankWorstRegions(input.regions, input.topN ?? 3),
    lint_status: input.lint,
    failures,
    meta: input.meta ?? {},
  };
}

/** Atomically write a JSON value: tmp file in the same dir, then rename. */
export function writeScorecardAtomic(outPath: string, value: unknown): void {
  const parent = path.dirname(path.resolve(outPath));
  mkdirSync(parent, { recursive: true });
  const tmp = path.join(parent, `.${path.basename(outPath)}.tmp-${process.pid}-${randomUUID()}`);
  try {
    writeFileSync(tmp, `${JSON.stringify(value, null, 2)}\n`, "utf8");
    renameSync(tmp, outPath);
  } catch (err) {
    try { rmSync(tmp, { force: true }); } catch { /* best effort */ }
    throw err;
  }
}

export function formatScorecard(card: ParityScorecard): string {
  const lines: string[] = [
    `parity-gate schema=${card.schema_version} ok=${card.ok} budget_ok=${card.budget_ok}`,
    `budget: gpu_ms=${card.budget.gpu_ms ?? "?"} (<=${GPU_BUDGET_MS}) vram_gb=${card.budget.vram_gb ?? "?"} (<=${VRAM_BUDGET_GB}) fps=${card.budget.fps ?? "?"} (${card.budget.fps_source ?? "unknown"}) trajectory=${card.budget.trajectory}`,
    `parity: regions=${card.parity_summary.region_count}/8 all=${card.parity_summary.all_score ?? "?"} mean_excl_all=${card.parity_summary.mean_score_excl_all ?? "?"}` +
      (card.parity_summary.missing_regions.length > 0 ? ` MISSING=${card.parity_summary.missing_regions.join(",")}` : ""),
    "worst regions:",
    ...card.worst_regions.map(
      (r) => `  #${r.rank} ${r.region} ${r.score === null ? "?" : `${(r.score * 100).toFixed(1)}%`} ${r.diagnosis || "NO_DIAGNOSIS"}`,
    ),
    `lint: ${card.lint_status === null ? "NO_EVIDENCE" : card.lint_status.ok ? "PASS" : `FAIL (${card.lint_status.failing_codes.join(",")})`}`,
    ...(card.failures.length > 0 ? ["failures:", ...card.failures.map((f) => `  - ${f}`)] : ["failures: none"]),
  ];
  return lines.join("\n");
}

// ============================================================================
// Native runners (zero-GPU proof never reaches here; --dry-run/file modes skip)
// ============================================================================

function exeCandidates(names: { env: string; exe: string }): string[] {
  const envExe = process.env[names.env];
  const out: string[] = [];
  if (envExe) out.push(envExe);
  for (const root of [
    path.join(REPO_ROOT, "target"),
    path.join(REPO_ROOT, "crates", "ark-vk-renderer", "target"),
    path.join(REPO_ROOT, "crates", "ark-render-lint", "target"),
  ]) {
    for (const profile of ["release", "fast", "debug"]) {
      out.push(path.join(root, profile, `${names.exe}.exe`));
      out.push(path.join(root, profile, names.exe));
    }
  }
  return out;
}

export function findReplayExe(explicit?: string): string {
  return resolveExe(explicit, exeCandidates({ env: "ARK_VK_REPLAY_EXE", exe: "ark_vk_replay" }), "ark_vk_replay");
}

export function findLintExe(explicit?: string): string {
  return resolveExe(explicit, exeCandidates({ env: "ARK_RENDER_LINT_EXE", exe: "ark-render-lint" }), "ark-render-lint");
}

function resolveExe(explicit: string | undefined, candidates: string[], label: string): string {
  if (explicit) {
    if (!existsSync(explicit)) throw new Error(`${label} executable not found: ${explicit}`);
    return explicit;
  }
  const found = candidates.find((p) => existsSync(p));
  if (!found) {
    throw new Error(
      `${label} executable not found; tried:\n${candidates.join("\n")}\nBuild it off-PC (zero local cargo while gaming) or pass the pre-captured output via --regions-file/--lint-file.`,
    );
  }
  return found;
}

async function spawnCollect(cmd: string, args: string[]): Promise<{ stdout: string; stderr: string; exitCode: number }> {
  const proc = Bun.spawn([cmd, ...args], { stdout: "pipe", stderr: "pipe", stdin: "ignore" });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { stdout, stderr, exitCode };
}

/**
 * Exact `ark_vk_replay` argv for PNG-to-PNG regional parity: the native PNG is
 * the `--ref` baseline and the Vulkan PNG is the `--pair` image under test
 * (`ark_vk_replay --ref <native> --pair <vulkan>`). `--pair` alone is rejected
 * by the binary ("--pair requires --ref <baseline.png>").
 */
export function buildReplayPairArgs(nativePng: string, vulkanPng: string): string[] {
  return ["--ref", nativePng, "--pair", vulkanPng];
}

/** Run `ark_vk_replay --ref <native> --pair <vulkan>`; stdout lands in an atomic temp file, then parsed from disk. */
export async function runReplayPair(exe: string, nativePng: string, vulkanPng: string): Promise<RegionalParityRegion[]> {
  const { stdout, exitCode } = await spawnCollect(exe, buildReplayPairArgs(nativePng, vulkanPng));
  const tmpDir = path.join(os.tmpdir(), "opencode");
  mkdirSync(tmpDir, { recursive: true });
  const tmpPath = path.join(tmpDir, `ark_vk_replay-${process.pid}-${randomUUID()}.txt`);
  try {
    writeFileSync(tmpPath, stdout, "utf8");
    const captured = readFileSync(tmpPath, "utf8");
    if (exitCode !== 0 && captured.trim().length === 0) {
      throw new Error(`ark_vk_replay --ref <native> --pair <vulkan> exited ${exitCode} with no output`);
    }
    return parseRegionalParity(captured);
  } finally {
    try { rmSync(tmpPath, { force: true }); } catch { /* best effort */ }
  }
}

/** Exact `ark-render-lint check` argv: audit is the positional after `check`, then strict/PNG flags, then `--json --out`. */
export function buildLintCheckArgs(opts: {
  audit?: string;
  nativePng?: string;
  vulkanPng?: string;
  strict?: boolean;
  outPath: string;
}): string[] {
  const args = ["check"];
  if (opts.audit) args.push(opts.audit);
  if (opts.strict !== false) args.push("--strict");
  if (opts.nativePng) args.push("--native-png", opts.nativePng);
  if (opts.vulkanPng) args.push("--vulkan-png", opts.vulkanPng);
  args.push("--json", "--out", opts.outPath);
  return args;
}

/** Run `ark-render-lint check --out <tmp.json>`; parse strictly from the --out file. */
export async function runLintCheck(opts: {
  exe: string;
  audit?: string;
  nativePng?: string;
  vulkanPng?: string;
  strict?: boolean;
}): Promise<LintStatus> {
  const tmpDir = path.join(os.tmpdir(), "opencode");
  mkdirSync(tmpDir, { recursive: true });
  const outPath = path.join(tmpDir, `ark-render-lint-${process.pid}-${randomUUID()}.json`);
  const args = buildLintCheckArgs({ ...opts, outPath });
  try {
    const { exitCode } = await spawnCollect(opts.exe, args);
    if (!existsSync(outPath)) {
      throw new Error(`ark-render-lint check exited ${exitCode} without writing its --out file: ${outPath}`);
    }
    // A strict lint failure exits non-zero but still writes a valid report:
    // parse it regardless — the gate records FAIL, it does not crash.
    return parseLintReport(readFileSync(outPath, "utf8"), outPath);
  } finally {
    try { rmSync(outPath, { force: true }); } catch { /* best effort */ }
  }
}

// ============================================================================
// CLI orchestration (injectable runners keep tests 100% off-GPU)
// ============================================================================

export interface ParityGateOptions {
  nativePng?: string;
  vulkanPng?: string;
  audit?: string;
  regionsFile?: string;
  lintFile?: string;
  replayExe?: string;
  lintExe?: string;
  gpuMs?: number;
  vramGb?: number;
  fps?: number;
  topN?: number;
  outPath?: string;
  dryRun?: boolean;
  strictLint?: boolean;
}

export interface ParityGateDeps {
  runReplay?: (opts: ParityGateOptions) => Promise<RegionalParityRegion[]>;
  runLint?: (opts: ParityGateOptions) => Promise<LintStatus>;
}

/** Canonical proof-run audit filename auto-discovered next to the Vulkan PNG. */
export const PARITY_AUDIT_FILENAME = "parity-audit.json";

/** Sibling `parity-audit.json` next to `--vulkan <png>`, when it exists on disk. */
export function discoverParityAuditPath(vulkanPng?: string): string | undefined {
  if (!vulkanPng) return undefined;
  const candidate = path.join(path.dirname(vulkanPng), PARITY_AUDIT_FILENAME);
  return existsSync(candidate) ? candidate : undefined;
}

/** Explicit `--audit` wins; otherwise auto-discover beside `--vulkan`. */
export function resolveParityAuditPath(opts: ParityGateOptions): string | undefined {
  return opts.audit ?? discoverParityAuditPath(opts.vulkanPng);
}

export async function runParityGate(
  opts: ParityGateOptions,
  deps: ParityGateDeps = {},
): Promise<ParityScorecard> {
  let regions: RegionalParityRegion[];
  let hints: GpuBudgetInput = {};
  let regionsSource: string;

  if (opts.regionsFile) {
    const text = readFileSync(opts.regionsFile, "utf8");
    regions = parseRegionalParity(text);
    try {
      hints = extractBudgetHints(JSON.parse(text) as unknown);
    } catch {
      hints = {};
    }
    regionsSource = opts.regionsFile;
  } else if (opts.dryRun) {
    regions = parseRegionalParity(TRACK9_REGIONS_TEXT);
    regionsSource = "dry-run Track 9 island-rYESx4 fixture";
  } else if (deps.runReplay) {
    regions = await deps.runReplay(opts);
    regionsSource = "injected replay runner";
  } else {
    if (!opts.nativePng || !opts.vulkanPng) {
      throw new Error(
        "parity-gate needs --pair <nativePng> <vulkanPng> (or --native <nativePng> --vulkan <vulkanPng>, or --regions-file / --dry-run)",
      );
    }
    regions = await runReplayPair(findReplayExe(opts.replayExe), opts.nativePng, opts.vulkanPng);
    regionsSource = "ark_vk_replay --ref <native> --pair <vulkan>";
  }

  const effectiveAudit = resolveParityAuditPath(opts);
  const effectiveOpts: ParityGateOptions = effectiveAudit === opts.audit ? opts : { ...opts, audit: effectiveAudit };

  let lint: LintStatus | null = null;
  if (opts.lintFile) {
    lint = parseLintReport(readFileSync(opts.lintFile, "utf8"), opts.lintFile);
  } else if (!opts.dryRun) {
    try {
      lint = deps.runLint
        ? await deps.runLint(effectiveOpts)
        : await runLintCheck({
            exe: findLintExe(opts.lintExe),
            audit: effectiveAudit,
            nativePng: opts.nativePng,
            vulkanPng: opts.vulkanPng,
            strict: opts.strictLint,
          });
    } catch {
      // Missing lint binary must fail closed as NO_EVIDENCE, not crash the gate.
      lint = null;
    }
  }

  const budget: GpuBudgetInput = {
    gpu_ms: opts.gpuMs ?? hints.gpu_ms ?? (opts.dryRun ? 3.2 : null),
    vram_gb: opts.vramGb ?? hints.vram_gb ?? (opts.dryRun ? 3.6 : null),
    fps: opts.fps ?? hints.fps ?? null,
  };

  const card = buildScorecard({
    regions,
    budget,
    lint,
    topN: opts.topN ?? 3,
    meta: {
      dry_run: Boolean(opts.dryRun),
      regions_source: regionsSource,
      lint_source: lint?.source ?? null,
      native_png: opts.nativePng ?? null,
      vulkan_png: opts.vulkanPng ?? null,
      audit: effectiveAudit ?? null,
      audit_source: opts.audit ? "cli_flag" : effectiveAudit ? "auto_discovered_beside_vulkan_png" : null,
      budget_source: opts.gpuMs !== undefined || opts.vramGb !== undefined || opts.fps !== undefined
        ? "cli_flags"
        : hints.gpu_ms !== undefined || hints.vram_gb !== undefined
          ? "regions_file_hints"
          : opts.dryRun
            ? "dry_run_fixture_defaults (gpu_ms=3.2, vram_gb=3.6)"
            : "none",
      generated_at: new Date().toISOString(),
    },
  });

  if (opts.outPath) writeScorecardAtomic(opts.outPath, card);
  return card;
}

export function parseCliArgs(argv: string[]): ParityGateOptions {
  const opts: ParityGateOptions = {};
  const takeValue = (flag: string, i: number): string => {
    const v = argv[i + 1];
    if (v === undefined) throw new Error(`${flag} requires a value`);
    return v;
  };
  const parseNum = (flag: string, raw: string): number => {
    const n = Number(raw);
    if (!Number.isFinite(n)) throw new Error(`${flag} requires a number (got ${raw})`);
    return n;
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const eq = arg.includes("=") ? arg.slice(arg.indexOf("=") + 1) : undefined;
    const valueFor = (flag: string): string => {
      if (eq !== undefined) return eq;
      const v = takeValue(flag, i);
      i++;
      return v;
    };
    if (arg === "--pair" || arg.startsWith("--pair=")) {
      opts.nativePng = valueFor("--pair");
      const second = eq !== undefined ? argv[i + 1] : takeValue("--pair <vulkanPng>", i);
      if (eq === undefined) i++;
      if (second === undefined) throw new Error("--pair requires <nativePng> <vulkanPng>");
      opts.vulkanPng = second;
    } else if (arg === "--native" || arg.startsWith("--native=")) opts.nativePng = valueFor("--native");
    else if (arg === "--vulkan" || arg.startsWith("--vulkan=")) opts.vulkanPng = valueFor("--vulkan");
    else if (arg === "--native-png" || arg.startsWith("--native-png=")) opts.nativePng = valueFor("--native-png");
    else if (arg === "--vulkan-png" || arg.startsWith("--vulkan-png=")) opts.vulkanPng = valueFor("--vulkan-png");
    else if (arg === "--audit" || arg.startsWith("--audit=")) opts.audit = valueFor("--audit");
    else if (arg === "--regions-file" || arg.startsWith("--regions-file=")) opts.regionsFile = valueFor("--regions-file");
    else if (arg === "--lint-file" || arg.startsWith("--lint-file=")) opts.lintFile = valueFor("--lint-file");
    else if (arg === "--replay-exe" || arg.startsWith("--replay-exe=")) opts.replayExe = valueFor("--replay-exe");
    else if (arg === "--lint-exe" || arg.startsWith("--lint-exe=")) opts.lintExe = valueFor("--lint-exe");
    else if (arg === "--out" || arg.startsWith("--out=")) opts.outPath = valueFor("--out");
    else if (arg === "--gpu-ms" || arg.startsWith("--gpu-ms=")) opts.gpuMs = parseNum("--gpu-ms", valueFor("--gpu-ms"));
    else if (arg === "--vram-gb" || arg.startsWith("--vram-gb=")) opts.vramGb = parseNum("--vram-gb", valueFor("--vram-gb"));
    else if (arg === "--fps" || arg.startsWith("--fps=")) opts.fps = parseNum("--fps", valueFor("--fps"));
    else if (arg === "--top" || arg.startsWith("--top=")) opts.topN = parseNum("--top", valueFor("--top"));
    else if (arg === "--dry-run") opts.dryRun = true;
    else if (arg === "--strict") opts.strictLint = true;
    else if (arg === "--no-strict") opts.strictLint = false;
    else if (arg === "--help" || arg === "-h") {
      console.log(
        "Usage: bun asa-render/tools/parity-gate.ts [--pair <nativePng> <vulkanPng> | --native <nativePng> --vulkan <vulkanPng>] " +
          "[--audit <parity-audit.json>] [--regions-file <replay-output>] [--lint-file <lint-report.json>] [--gpu-ms <n>] [--vram-gb <n>] [--fps <n>] " +
          "[--top <n>] [--out <scorecard.json>] [--dry-run] [--strict|--no-strict] " +
          "(without --audit, a sibling parity-audit.json beside --vulkan is auto-discovered when present)",
      );
      process.exit(0);
    } else throw new Error(`unknown flag: ${arg}`);
  }
  // Auto-discover a sibling parity-audit.json beside --vulkan (or --pair's
  // second PNG) unless --audit was given explicitly.
  opts.audit = resolveParityAuditPath(opts);
  return opts;
}

/** Alias matching the parseCliArgs naming used by sibling tools. */
export const parseParityGateArgs = parseCliArgs;

if (import.meta.main) {
  try {
    const opts = parseCliArgs(process.argv.slice(2));
    const card = await runParityGate(opts);
    console.log(formatScorecard(card));
    if (opts.outPath) console.log(`scorecard written: ${opts.outPath}`);
    // Dry-run is a diagnostic preview: report the verdict but exit 0.
    process.exit(opts.dryRun ? 0 : card.ok ? 0 : 1);
  } catch (err) {
    console.error(`parity-gate: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(2);
  }
}

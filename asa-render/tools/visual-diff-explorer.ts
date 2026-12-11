// visual-diff-explorer.ts — Stage 3 · Agent 3.7: Visual-Diff Action Mapper.
//
// Reads a live renderer proof run directory (`parity-lint.json` +
// `replay-regions.json`/`replay-regions.txt` + `parity-audit.json`) and emits a
// prioritized, file-mapped Fix Plan (`--out <action-map.json>`): EVERY failing
// diagnostic (E001–E010, W001–W006; the live Stage 2.1 run carries E001–E008,
// E010, W001, W003, W004) and EVERY worst region (`rocks_L`, `water`, `trees_R`,
// `sky_clouds`, `obelisk`, `hands_1p`, `beach_shadow`) is linked to its exact
// owning source file(s), exact fast test command, and exact impact weight.
//
// Also groups diagnostics into non-overlapping `parallel_slots[]`
// (Stage N.1 / N.2 / N.3 …): greedy coloring by disjoint owned-files, so a Lead
// can dispatch parallel agents with zero merge conflicts.
//
// Zero-GPU / zero-cargo: pure file parsing. The mapper itself always exits 0 on
// a successful generation (it reports failures; `parity-gate.ts` is the gate).

import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");

// ============================================================================
// Deterministic diagnostic -> ownership map (Stage 3 · 3.7 spec, verbatim)
// ============================================================================

export interface CodeOwnership {
  subsystem: string;
  owned_files: string[];
  /** Exact fast test command(s) proving a fix in this subsystem. */
  test_commands: string[];
}

const NANITE_FILES = [
  "asa-render/crates/ark-ue-bridge/src/live_mesh/nanite.rs",
  "asa-render/crates/ark-renderer-host/src/live/cache_mesh.rs",
];
const MATERIAL_FILES = [
  "asa-render/crates/ark-renderer-host/src/live/cache_tex.rs",
  "asa-render/crates/ark-material-bridge/src/lib.rs",
];
const TEXTURE_FILES = [
  "asa-render/crates/ark-renderer-host/src/live/cache_tex.rs",
  "asa-render/crates/ark-material-bridge/src/lib.rs",
];
const LANDSCAPE_FILES = [
  "asa-render/crates/ark-ue-bridge/src/live_mesh/landscape.rs",
  "asa-render/crates/ark-renderer-host/src/live/mod.rs",
];
const CLUTTER_FILES = [
  "asa-render/crates/ark-ue-bridge/src/live_mesh/landscape.rs",
  "asa-render/crates/ark-renderer-host/src/live/mod.rs",
  "asa-render/crates/ark-renderer-host/src/live/cull_ism.rs",
];
const VK_FILES = [
  "asa-render/crates/ark-vk-renderer/src/live.wgsl",
  "asa-render/crates/ark-vk-renderer/src/live/volumetric_clouds.wgsl",
  "asa-render/crates/ark-vk-renderer/src/live/clouds.rs",
];
const SLATE_FILES = ["asa-render/client/crates/asa-client-prof/src/cutover.rs"];
const LINT_FILES = [
  "asa-render/crates/ark-render-lint/src/rules.rs",
  "asa-render/crates/ark-render-lint/src/audit.rs",
];

export const DIAGNOSTIC_OWNERSHIP: Record<string, CodeOwnership> = {
  E001: {
    subsystem: "NaniteGeometry",
    owned_files: NANITE_FILES,
    test_commands: [
      "cargo test -p ark-ue-bridge -p ark-renderer-host --lib",
      "bun asa-render/tools/parity-gate.ts --lint-file <parity-lint.json> --out <scorecard.json>",
    ],
  },
  E002: {
    subsystem: "Materials",
    owned_files: MATERIAL_FILES,
    test_commands: [
      "cargo test -p ark-material-bridge -p ark-renderer-host --lib",
      "bun asa-render/tools/parity-gate.ts --lint-file <parity-lint.json> --out <scorecard.json>",
    ],
  },
  E003: {
    subsystem: "Textures",
    owned_files: TEXTURE_FILES,
    test_commands: [
      "cargo test -p ark-renderer-host -p ark-material-bridge --lib",
      "bun asa-render/tools/parity-gate.ts --lint-file <parity-lint.json> --out <scorecard.json>",
    ],
  },
  E004: {
    subsystem: "Landscape",
    owned_files: LANDSCAPE_FILES,
    test_commands: [
      "cargo test -p ark-ue-bridge -p ark-renderer-host --lib",
      "bun asa-render/tools/parity-gate.ts --lint-file <parity-lint.json> --out <scorecard.json>",
    ],
  },
  E005: {
    subsystem: "FoliageClutter",
    owned_files: CLUTTER_FILES,
    test_commands: [
      "cargo test -p ark-ue-bridge -p ark-renderer-host --lib",
      "bun asa-render/tools/parity-gate.ts --lint-file <parity-lint.json> --out <scorecard.json>",
    ],
  },
  E006: {
    subsystem: "LightingAtmosphere",
    owned_files: VK_FILES,
    test_commands: [
      "cargo test -p ark-vk-renderer --lib",
      "cargo test -p ark-render-lint --lib",
    ],
  },
  E007: {
    subsystem: "SlateCutover",
    owned_files: SLATE_FILES,
    test_commands: [
      "cargo test -p asa-client-prof --lib",
      "bun asa-render/tools/parity-gate.ts --lint-file <parity-lint.json> --out <scorecard.json>",
    ],
  },
  E008: {
    subsystem: "ShaderInvariants",
    owned_files: VK_FILES,
    test_commands: [
      "cargo test -p ark-vk-renderer --lib",
      "cargo test -p ark-render-lint --lib",
    ],
  },
  E009: {
    subsystem: "MissingEvidence",
    owned_files: LINT_FILES,
    test_commands: ["cargo test -p ark-render-lint --lib"],
  },
  E010: {
    subsystem: "VisualPixelDiff",
    owned_files: VK_FILES,
    test_commands: [
      "cargo test -p ark-vk-renderer --lib",
      "cargo test -p ark-render-lint --lib",
      "bun asa-render/client/crates/asa-client-prof/render-dev.ts watch",
    ],
  },
  W001: {
    subsystem: "NaniteGeometry",
    owned_files: NANITE_FILES,
    test_commands: ["cargo test -p ark-ue-bridge -p ark-renderer-host --lib"],
  },
  W002: {
    subsystem: "Materials",
    owned_files: MATERIAL_FILES,
    test_commands: ["cargo test -p ark-material-bridge -p ark-renderer-host --lib"],
  },
  W003: {
    subsystem: "Textures",
    owned_files: TEXTURE_FILES,
    test_commands: ["cargo test -p ark-renderer-host -p ark-material-bridge --lib"],
  },
  W004: {
    subsystem: "FoliageClutter",
    owned_files: CLUTTER_FILES,
    test_commands: ["cargo test -p ark-ue-bridge -p ark-renderer-host --lib"],
  },
  W005: {
    subsystem: "LightingAtmosphere",
    owned_files: VK_FILES,
    test_commands: ["cargo test -p ark-vk-renderer --lib", "cargo test -p ark-render-lint --lib"],
  },
  W006: {
    subsystem: "ShaderInvariants",
    owned_files: VK_FILES,
    test_commands: ["cargo test -p ark-vk-renderer --lib", "cargo test -p ark-render-lint --lib"],
  },
};

/** Region name -> extra owned files (unioned with the diagnosis mapping). */
export const REGION_NAME_OWNERSHIP: Record<string, string[]> = {
  all: ["asa-render/crates/ark-vk-renderer/src/live.wgsl"],
  sky_clouds: [
    "asa-render/crates/ark-vk-renderer/src/live/volumetric_clouds.wgsl",
    "asa-render/crates/ark-vk-renderer/src/live/clouds.rs",
  ],
  obelisk: [...NANITE_FILES],
  rocks_L: [...NANITE_FILES],
  trees_R: [...CLUTTER_FILES],
  water: ["asa-render/crates/ark-vk-renderer/src/live.wgsl"],
  beach_shadow: [...LANDSCAPE_FILES, "asa-render/crates/ark-renderer-host/src/live/cull_ism.rs"],
  hands_1p: [
    "asa-render/client/crates/asa-client-prof/src/cutover.rs",
    "asa-render/crates/ark-vk-renderer/src/live.wgsl",
  ],
};

/** Replay diagnosis string -> owned files. */
export const DIAGNOSIS_OWNERSHIP: Record<string, string[]> = {
  MISALIGNED_OR_MISSING_GEO: [...NANITE_FILES],
  BLURRY_OR_UNTEXTURED: [...TEXTURE_FILES],
  UNDEREXPOSED_OR_CRUSHED: [...VK_FILES],
  COLOR_OR_LIGHTING_MISMATCH: [...VK_FILES],
  CONTRAST_RANGE_MISMATCH: [...VK_FILES],
  NO_DIAGNOSIS: ["asa-render/crates/ark-vk-renderer/src/live.wgsl"],
};

export function regionOwnedFiles(name: string, diagnosis: string): string[] {
  const out: string[] = [];
  for (const f of [...(REGION_NAME_OWNERSHIP[name] ?? []), ...(DIAGNOSIS_OWNERSHIP[diagnosis] ?? DIAGNOSIS_OWNERSHIP.NO_DIAGNOSIS!)]) {
    if (!out.includes(f)) out.push(f);
  }
  return out;
}

// ============================================================================
// Parsed input shapes (exact real Stage 2.1 schemas)
// ============================================================================

export interface LintOffender {
  name: string;
  detail: string;
  impact_weight: number;
}

export interface LintDiagnostic {
  code: string;
  slug: string;
  severity: string;
  pillar: string;
  impact_score: number;
  title: string;
  offenders: LintOffender[];
}

export interface LintReport {
  capture_id: string | null;
  map_name: string | null;
  engine_version: string | null;
  frame_index: number | null;
  error_count: number;
  warning_count: number;
  diagnostics: LintDiagnostic[];
}

export interface ReplayRegion {
  name: string;
  score_100: number | null;
  ssim: number | null;
  delta_e: number | null;
  hf_ratio: number | null;
  edge_corr: number | null;
  contrast_ratio: number | null;
  luma_delta: number | null;
  diagnosis: string;
}

export interface AuditSummary {
  capture_id: string | null;
  map_name: string | null;
  frame_index: number | null;
  counts: { meshes: number; materials: number; textures: number; landscape: number };
}

const asRec = (v: unknown): Record<string, unknown> =>
  v && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : {};

/** Finite number or fallback: 1e999-parsed Infinity and NaN never leak into priorities. */
const finiteNum = (v: unknown, fallback = 0): number =>
  typeof v === "number" && Number.isFinite(v) ? v : fallback;
/** A non-negative priority weight: negative readings collapse to 0. */
const weightNum = (v: unknown): number => Math.max(0, finiteNum(v));

export function parseLintReport(text: string): LintReport {
  const j = asRec(JSON.parse(text) as unknown);
  const diags = Array.isArray(j.diagnostics) ? j.diagnostics : [];
  const diagnostics: LintDiagnostic[] = diags.map((raw) => {
    const d = asRec(raw);
    return {
      code: String(d.code ?? "UNKNOWN"),
      slug: String(d.slug ?? ""),
      severity: String(d.severity ?? ""),
      pillar: String(d.pillar ?? ""),
      impact_score: weightNum(d.impact_score),
      title: String(d.title ?? ""),
      offenders: (Array.isArray(d.offenders) ? d.offenders : []).map((rawOff) => {
        const off = asRec(rawOff);
        return {
          name: String(off.name ?? ""),
          detail: String(off.detail ?? ""),
          impact_weight: weightNum(off.impact_weight),
        };
      }),
    };
  });
  const errors = diagnostics.filter((d) => /^E/i.test(d.code)).length;
  const warnings = diagnostics.filter((d) => /^W/i.test(d.code)).length;
  return {
    capture_id: typeof j.capture_id === "string" ? j.capture_id : null,
    map_name: typeof j.map_name === "string" ? j.map_name : null,
    engine_version: typeof j.engine_version === "string" ? j.engine_version : null,
    frame_index: typeof j.frame_index === "number" && Number.isFinite(j.frame_index) ? j.frame_index : null,
    error_count: typeof j.error_count === "number" && Number.isFinite(j.error_count) ? Math.max(0, j.error_count) : errors,
    warning_count: typeof j.warning_count === "number" && Number.isFinite(j.warning_count) ? Math.max(0, j.warning_count) : warnings,
    diagnostics,
  };
}

const num = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);
/** A region metric: finite, else unknown (null). */
const metric = (v: unknown): number | null => num(v);

/** Parse `replay-regions.json`: `{width,height,regions:[…],worst_tiles:[…]}` (also tolerates a bare array or keyed map). */
export function parseRegionsJson(text: string): ReplayRegion[] {
  const j = JSON.parse(text) as unknown;
  let list: Array<Record<string, unknown>>;
  if (Array.isArray(j)) list = j;
  else if (j && typeof j === "object" && Array.isArray((j as Record<string, unknown>).regions)) {
    list = (j as Record<string, unknown>).regions as Array<Record<string, unknown>>;
  } else if (j && typeof j === "object") {
    list = Object.entries(j as Record<string, unknown>).map(([name, v]) => ({ name, ...asRec(v) }));
  } else return [];
  return list.map((raw) => {
    const r = asRec(raw);
    return {
      name: String(r.name ?? r.region ?? ""),
      score_100: metric(r.score_100) ?? (metric(r.score) !== null ? metric((metric(r.score) as number) * 100) : null),
      ssim: metric(r.ssim),
      delta_e: metric(r.delta_e),
      hf_ratio: metric(r.hf_ratio),
      edge_corr: metric(r.edge_corr),
      contrast_ratio: metric(r.contrast_ratio) ?? metric(r.contrast),
      luma_delta: metric(r.luma_delta) ?? metric(r.d_luma),
      diagnosis: String(r.diagnosis ?? "NO_DIAGNOSIS"),
    };
  }).filter((r) => r.name.length > 0);
}

/** Parse `replay-regions.txt` regional table (fallback when the JSON is absent). */
export function parseRegionsTxt(text: string): ReplayRegion[] {
  const regions: ReplayRegion[] = [];
  for (const line of text.split(/\r?\n/)) {
    const m =
      /^(\S+)\s+([\d.]+)%\s+([-\d.]+)\s+([-\d.]+)\s+([\d.]+)x\s+([-\d.]+)\s+([\d.]+)x\s+([+-][\d.]+)\s+(\S+)\s*$/.exec(line.trim());
    if (!m) continue;
    // "1.2.3" matches [\d.]+ but Number() yields NaN — unknown, never NaN.
    regions.push({
      name: m[1]!,
      score_100: metric(Number(m[2])),
      ssim: metric(Number(m[3])),
      delta_e: metric(Number(m[4])),
      hf_ratio: metric(Number(m[5])),
      edge_corr: metric(Number(m[6])),
      contrast_ratio: metric(Number(m[7])),
      luma_delta: metric(Number(m[8])),
      diagnosis: m[9]!,
    });
  }
  return regions;
}

export function parseAuditSummary(text: string): AuditSummary {
  const j = asRec(JSON.parse(text) as unknown);
  const len = (k: string) => (Array.isArray(j[k]) ? (j[k] as unknown[]).length : 0);
  return {
    capture_id: typeof j.capture_id === "string" ? j.capture_id : null,
    map_name: typeof j.map_name === "string" ? j.map_name : null,
    frame_index: typeof j.frame_index === "number" ? j.frame_index : null,
    counts: { meshes: len("meshes"), materials: len("materials"), textures: len("textures"), landscape: len("landscape") },
  };
}

// ============================================================================
// Action map construction
// ============================================================================

export interface DiagnosticAction {
  rank: number;
  code: string;
  slug: string;
  severity: string;
  pillar: string;
  subsystem: string;
  title: string;
  impact_score: number;
  offender_count: number;
  total_impact_weight: number;
  top_offenders: LintOffender[];
  owned_files: string[];
  test_commands: string[];
  parallel_slot: string | null;
}

export interface RegionAction {
  rank: number;
  name: string;
  score_100: number | null;
  ssim: number | null;
  delta_e: number | null;
  hf_ratio: number | null;
  edge_corr: number | null;
  contrast_ratio: number | null;
  luma_delta: number | null;
  diagnosis: string;
  /** (100 - score_100) + delta_e — deterministic "how wrong is this region" weight. */
  impact_weight: number;
  owned_files: string[];
  /** Diagnostic codes whose owned files intersect this region's (the likely root causes). */
  related_codes: string[];
}

export interface ParallelSlot {
  slot: string;
  codes: string[];
  owned_files: string[];
  total_impact_weight: number;
}

export interface ActionMap {
  schema_version: 1;
  generated_from: {
    run_dir: string | null;
    capture_id: string | null;
    map_name: string | null;
    engine_version: string | null;
    frame_index: number | null;
    sources: Record<string, string | null>;
  };
  summary: {
    error_count: number;
    warning_count: number;
    diagnostic_count: number;
    failing_codes: string[];
    offender_count: number;
    total_impact_weight: number;
    region_count: number;
    worst_region: string | null;
    worst_score_100: number | null;
    worst_diagnosis: string | null;
    audit_counts: AuditSummary["counts"] | null;
  };
  diagnostics: DiagnosticAction[];
  regions: RegionAction[];
  parallel_slots: ParallelSlot[];
}

export interface BuildActionMapInput {
  lint: LintReport;
  regions?: ReplayRegion[];
  audit?: AuditSummary | null;
  runDir?: string | null;
  sources?: Record<string, string | null>;
  topOffenders?: number;
}

function overlaps(a: string[], b: Set<string>): boolean {
  return a.some((f) => b.has(f));
}

/**
 * Parallel-slot grouping: slots run concurrently, so a file may be claimed by
 * exactly ONE slot. An action sharing a file with an existing slot must join
 * that slot (sequential work by one agent — never two agents on one file);
 * an action disjoint from every slot opens a new slot (parallel dispatch).
 * If an action bridges two slots, they merge. Labels stay N.1, N.2, … in
 * first-claim order, so `Stage N.1 / N.2 / N.3` maps 1:1 onto the slots.
 */
export function groupParallelSlots(actions: DiagnosticAction[]): ParallelSlot[] {
  // Keep the members alongside each slot: relabeling must go through the
  // actual action objects, never through code strings — duplicate codes
  // (e.g. two E001s) would otherwise both resolve to the first slot.
  interface SlotState { slot: ParallelSlot; files: Set<string>; members: DiagnosticAction[] }
  const states: SlotState[] = [];
  const place = (st: SlotState, a: DiagnosticAction) => {
    st.slot.codes.push(a.code);
    st.members.push(a);
    for (const f of a.owned_files) if (!st.slot.owned_files.includes(f)) st.slot.owned_files.push(f);
    for (const f of a.owned_files) st.files.add(f);
    st.slot.total_impact_weight += a.total_impact_weight;
    a.parallel_slot = st.slot.slot;
  };
  for (const a of actions) {
    const hits = states
      .map((st, i) => ({ i, hit: overlaps(a.owned_files, st.files) }))
      .filter((h) => h.hit)
      .map((h) => h.i);
    if (hits.length === 0) {
      const st: SlotState = { slot: { slot: `N.${states.length + 1}`, codes: [], owned_files: [], total_impact_weight: 0 }, files: new Set(), members: [] };
      states.push(st);
      place(st, a);
    } else {
      const [first, ...rest] = hits as [number, ...number[]];
      const st = states[first]!;
      // Bridge merge: fold every other hit slot into the first (descending, splice-safe).
      for (const other of [...rest].sort((x, y) => y - x)) {
        const os = states[other]!;
        st.slot.codes.push(...os.slot.codes);
        st.members.push(...os.members);
        for (const f of os.slot.owned_files) {
          if (!st.slot.owned_files.includes(f)) st.slot.owned_files.push(f);
          st.files.add(f);
        }
        st.slot.total_impact_weight += os.slot.total_impact_weight;
        states.splice(other, 1);
      }
      place(st, a);
    }
  }
  // Deterministic, impact-ranked order: slots sorted by their best
  // diagnostic (impact desc, weight desc, code asc), then relabeled N.1…
  // Members keep the sorted priority order from buildActionMap.
  const rankOf = (st: SlotState): DiagnosticAction =>
    st.members.reduce((best, m) => {
      const c = (m.impact_score - best.impact_score) || (m.total_impact_weight - best.total_impact_weight) || best.code.localeCompare(m.code);
      return c > 0 ? m : best;
    }, st.members[0]!);
  states.sort((x, y) => {
    const a = rankOf(x), b = rankOf(y);
    return (b.impact_score - a.impact_score) || (b.total_impact_weight - a.total_impact_weight) || a.code.localeCompare(b.code);
  });
  const slots = states.map((st, i) => {
    st.slot.slot = `N.${i + 1}`;
    for (const m of st.members) m.parallel_slot = st.slot.slot;
    return st.slot;
  });
  return slots;
}

export function buildActionMap(input: BuildActionMapInput): ActionMap {
  const topN = Number.isFinite(input.topOffenders) && (input.topOffenders as number) >= 0 ? Math.floor(input.topOffenders as number) : 5;
  const rawDiags = Array.isArray(input.lint?.diagnostics) ? input.lint.diagnostics : [];
  const diagnostics: DiagnosticAction[] = rawDiags.map((raw) => {
    // Runtime-tolerant: null / non-object entries become UNKNOWN diagnostics
    // instead of crashing the whole plan (zero silently dropped).
    const d = asRec(raw) as unknown as LintDiagnostic;
    const code = typeof d.code === "string" && d.code !== undefined ? d.code : "UNKNOWN";
    const offendersIn = Array.isArray(d.offenders) ? d.offenders : [];
    const offenders = offendersIn.map((rawOff) => {
      const off = asRec(rawOff);
      return {
        name: String(off.name ?? ""),
        detail: String(off.detail ?? ""),
        impact_weight: weightNum(off.impact_weight),
      };
    }).sort((x, y) => y.impact_weight - x.impact_weight || x.name.localeCompare(y.name));
    const own = DIAGNOSTIC_OWNERSHIP[code.toUpperCase()];
    return {
      rank: 0,
      code,
      slug: String(d.slug ?? ""),
      severity: String(d.severity ?? ""),
      pillar: String(d.pillar ?? ""),
      subsystem: own?.subsystem ?? String(d.pillar ?? "Unknown"),
      title: String(d.title ?? ""),
      impact_score: weightNum(d.impact_score),
      offender_count: offenders.length,
      total_impact_weight: offenders.reduce((s, o) => s + o.impact_weight, 0),
      top_offenders: offenders.slice(0, topN),
      owned_files: own ? [...own.owned_files] : [],
      test_commands: own ? [...own.test_commands] : [],
      parallel_slot: null,
    };
  });
  // Priority: impact_score desc, then total offender weight desc, then
  // code asc (deterministic). Full ties (duplicate codes+scores) keep
  // input order via the stable sort.
  diagnostics.sort(
    (a, b) =>
      b.impact_score - a.impact_score ||
      b.total_impact_weight - a.total_impact_weight ||
      a.code.localeCompare(b.code),
  );
  diagnostics.forEach((d, i) => { d.rank = i + 1; });
  const parallel_slots = groupParallelSlots(diagnostics);

  const codeByFile = new Map<string, string[]>();
  for (const d of diagnostics) {
    for (const f of d.owned_files) {
      const arr = codeByFile.get(f) ?? [];
      arr.push(d.code);
      codeByFile.set(f, arr);
    }
  }
  const rawRegions = Array.isArray(input.regions) ? input.regions : [];
  const regions: RegionAction[] = rawRegions
    .map((raw) => {
      const r = asRec(raw) as unknown as ReplayRegion;
      const name = typeof r.name === "string" ? r.name : "";
      const diagnosis = typeof r.diagnosis === "string" ? r.diagnosis : "NO_DIAGNOSIS";
      const score = metric(r.score_100);
      const deltaE = metric(r.delta_e);
      const owned = regionOwnedFiles(name, diagnosis);
      const related = new Set<string>();
      for (const f of owned) for (const c of codeByFile.get(f) ?? []) related.add(c);
      const unw = score === null ? (deltaE !== null && deltaE > 0 ? deltaE : 0) : Math.round(((100 - score) + (deltaE !== null && deltaE > 0 ? deltaE : 0)) * 1000) / 1000;
      return {
        rank: 0,
        name,
        score_100: score,
        ssim: metric(r.ssim),
        delta_e: deltaE,
        hf_ratio: metric(r.hf_ratio),
        edge_corr: metric(r.edge_corr),
        contrast_ratio: metric(r.contrast_ratio),
        luma_delta: metric(r.luma_delta),
        diagnosis,
        impact_weight: Math.max(0, Number.isFinite(unw) ? unw : 0),
        owned_files: owned,
        related_codes: [...related].sort(),
      };
    })
    .sort(
      (a, b) =>
        (a.score_100 ?? Number.POSITIVE_INFINITY) - (b.score_100 ?? Number.POSITIVE_INFINITY) ||
        a.name.localeCompare(b.name),
    );
  regions.forEach((r, i) => { r.rank = i + 1; });

  const worst = regions.find((r) => r.name !== "all") ?? regions[0] ?? null;
  const lintE = typeof input.lint?.error_count === "number" && Number.isFinite(input.lint.error_count) ? Math.max(0, input.lint.error_count) : diagnostics.filter((d) => /^E/i.test(d.code)).length;
  const lintW = typeof input.lint?.warning_count === "number" && Number.isFinite(input.lint.warning_count) ? Math.max(0, input.lint.warning_count) : diagnostics.filter((d) => /^W/i.test(d.code)).length;
  return {
    schema_version: 1,
    generated_from: {
      run_dir: input.runDir ?? null,
      capture_id: input.lint.capture_id,
      map_name: input.lint.map_name,
      engine_version: input.lint.engine_version,
      frame_index: input.lint.frame_index,
      sources: input.sources ?? {},
    },
    summary: {
      error_count: lintE,
      warning_count: lintW,
      diagnostic_count: diagnostics.length,
      failing_codes: diagnostics.map((d) => d.code),
      offender_count: diagnostics.reduce((s, d) => s + d.offender_count, 0),
      total_impact_weight: diagnostics.reduce((s, d) => s + d.total_impact_weight, 0),
      region_count: regions.length,
      worst_region: worst?.name ?? null,
      worst_score_100: worst?.score_100 ?? null,
      worst_diagnosis: worst?.diagnosis ?? null,
      audit_counts: input.audit?.counts ?? null,
    },
    diagnostics,
    regions,
    parallel_slots,
  };
}

export function formatActionMap(map: ActionMap): string {
  const lines: string[] = [
    `visual-diff-explorer schema=${map.schema_version} capture=${map.generated_from.capture_id ?? "?"} frame=${map.generated_from.frame_index ?? "?"}`,
    `summary: errors=${map.summary.error_count} warnings=${map.summary.warning_count} diagnostics=${map.summary.diagnostic_count} (${map.summary.failing_codes.join(",") || "none"}) regions=${map.summary.region_count} worst=${map.summary.worst_region ?? "?"}${map.summary.worst_score_100 !== null ? ` (${map.summary.worst_score_100}%)` : ""}`,
    "diagnostics (priority order):",
    ...map.diagnostics.map(
      (d) =>
        `  #${d.rank} ${d.code} [${d.parallel_slot ?? "-"}] impact=${d.impact_score} offenders=${d.offender_count} weight=${Math.round(d.total_impact_weight)} files=${d.owned_files.join(",") || "(unmapped)"}`,
    ),
    "worst regions:",
    ...map.regions.map(
      (r) => `  #${r.rank} ${r.name} ${r.score_100 ?? "?"}% ${r.diagnosis} related=${r.related_codes.join(",") || "none"}`,
    ),
    "parallel slots (disjoint owned files, safe to dispatch together):",
    ...map.parallel_slots.map((s) => `  ${s.slot}: ${s.codes.join(",")} weight=${Math.round(s.total_impact_weight)}`),
  ];
  return lines.join("\n");
}

// ============================================================================
// Atomic writer + run-dir discovery + CLI
// ============================================================================

/** Atomically write a JSON value: tmp file in the same dir, then rename. */
export function writeActionMapAtomic(outPath: string, value: unknown): void {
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

export interface VisualDiffOptions {
  runDir?: string;
  lintFile?: string;
  regionsJson?: string;
  regionsTxt?: string;
  auditFile?: string;
  outPath?: string;
  topOffenders?: number;
}

export function parseCliArgs(argv: string[]): VisualDiffOptions {
  const opts: VisualDiffOptions = {};
  const need = (i: number, flag: string): string => {
    const v = argv[i + 1];
    if (!v || v.startsWith("--")) throw new Error(`${flag} requires a value`);
    return v;
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]!;
    switch (a) {
      case "--run-dir": opts.runDir = need(i, a); i++; break;
      case "--lint-file": opts.lintFile = need(i, a); i++; break;
      case "--regions-json":
      case "--regions-file": opts.regionsJson = need(i, a); i++; break;
      case "--regions-txt": opts.regionsTxt = need(i, a); i++; break;
      case "--audit-file":
      case "--audit": opts.auditFile = need(i, a); i++; break;
      case "--out": opts.outPath = need(i, a); i++; break;
      case "--top": opts.topOffenders = Number(need(i, a)); i++; break;
      case "--help":
      case "-h": throw new HelpRequested();
      default: throw new Error(`unknown argument: ${a}\n${USAGE}`);
    }
  }
  return opts;
}

export class HelpRequested extends Error {
  constructor() { super("help"); this.name = "HelpRequested"; }
}

export const USAGE =
  "Usage: bun asa-render/tools/visual-diff-explorer.ts [--run-dir <proofDir>] [--lint-file <parity-lint.json>] [--regions-json <replay-regions.json>] [--regions-txt <replay-regions.txt>] [--audit-file <parity-audit.json>] [--out <action-map.json>] [--top <n>]";

export function runVisualDiffExplorer(opts: VisualDiffOptions): ActionMap {
  const sources: Record<string, string | null> = {
    parity_lint: null, replay_regions_json: null, replay_regions_txt: null, parity_audit: null,
  };
  const pick = (explicit: string | undefined, file: string): string | null => {
    if (explicit) return explicit;
    if (opts.runDir) {
      const p = path.join(opts.runDir, file);
      if (existsSync(p)) return p;
    }
    return null;
  };
  const lintPath = pick(opts.lintFile, "parity-lint.json");
  if (!lintPath) {
    throw new Error(
      `parity-lint.json not found (pass --run-dir <proofDir> or --lint-file <path>)\n${USAGE}`,
    );
  }
  if (!existsSync(lintPath)) throw new Error(`parity-lint.json not found: ${lintPath}`);
  sources.parity_lint = lintPath;
  const lint = parseLintReport(readFileSync(lintPath, "utf8"));

  let regions: ReplayRegion[] = [];
  const jsonPath = pick(opts.regionsJson, "replay-regions.json");
  const txtPath = pick(opts.regionsTxt, "replay-regions.txt");
  if (jsonPath && existsSync(jsonPath)) {
    sources.replay_regions_json = jsonPath;
    regions = parseRegionsJson(readFileSync(jsonPath, "utf8"));
  } else if (txtPath && existsSync(txtPath)) {
    sources.replay_regions_txt = txtPath;
    regions = parseRegionsTxt(readFileSync(txtPath, "utf8"));
  }

  let audit: AuditSummary | null = null;
  const auditPath = pick(opts.auditFile, "parity-audit.json");
  if (auditPath && existsSync(auditPath)) {
    sources.parity_audit = auditPath;
    audit = parseAuditSummary(readFileSync(auditPath, "utf8"));
  }

  const map = buildActionMap({
    lint, regions, audit,
    runDir: opts.runDir ?? path.dirname(path.resolve(lintPath)),
    sources,
    topOffenders: opts.topOffenders,
  });
  if (opts.outPath) writeActionMapAtomic(opts.outPath, map);
  return map;
}

if (import.meta.main) {
  try {
    const opts = parseCliArgs(process.argv.slice(2));
    const map = runVisualDiffExplorer(opts);
    console.log(formatActionMap(map));
    if (opts.outPath) console.log(`wrote ${opts.outPath}`);
  } catch (err) {
    if (err instanceof HelpRequested) {
      console.log(USAGE);
      console.log("Reads parity-lint.json + replay-regions.json/txt + parity-audit.json from a proof run");
      console.log("directory and writes a prioritized, file-mapped Fix Plan with disjoint parallel_slots[].");
    } else {
      console.error(err instanceof Error ? err.message : String(err));
      process.exitCode = 1;
    }
  }
}

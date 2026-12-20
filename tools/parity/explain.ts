// Stock-vs-Rust parity diff-explainer: turns any parity report (diff.ts JSON/text or a
// StockVsRustReport) plus optional ark-server boot_diag JSONL into every failing metric grouped by
// subsystem, ranked worst-first, each with its exact delta, allowed band and likely owning file —
// so a failing Stage 88.36-style report needs no ad-hoc inspection scripts to locate the subsystem.
import { TOLERANCE } from "./diff.ts";
import type { MetricDiff } from "./diff.ts";

export const SAVE_BAND_REL = 0.01;

export interface SubsystemDef {
  name: string;
  owners: string[];
  metrics: string[];
}

export const SUBSYSTEMS: SubsystemDef[] = [
  { name: "Wild Census & Classes", owners: ["games/evolved/ark-server/src/boot.rs"], metrics: ["dinos_end", "near_awake", "awake"] },
  { name: "Structures & Dedup", owners: ["games/evolved/ark-server/src/boot.rs", "games/evolved/ark-server/src/gameplay_world.rs"], metrics: ["structures_end"] },
  { name: "Supply Crates & Descent", owners: ["games/evolved/ark-server/src/gameplay_world.rs"], metrics: ["crates", "crates_moving_frac", "crate_spawns_per_min"] },
  { name: "Spawners & Refill Rate", owners: ["games/evolved/ark-server/src/gameplay_world.rs"], metrics: ["wild_spawns_per_min", "wild_gone_per_min"] },
  { name: "Stasis, Movement & Stuck Rate", owners: ["games/evolved/ark-handover/src/parity_probe.rs", "games/evolved/ark-server/src/gameplay_world.rs"], metrics: ["world_rate", "moving_frac", "speed", "near_moving_frac", "near_speed", "tamed_food_rate", "stuck_per_min"] },
  { name: "Physics & Navmesh", owners: ["games/evolved/ark-server/src/physics_bridge.rs"], metrics: ["crate_fall_rate"] },
  { name: "Save Export & Size", owners: ["games/evolved/ark-world/src/save_io.rs"], metrics: ["save_bytes", "save_mb"] },
];

export const VALIDITY_GROUP = "Run Validity";

const METRIC_GROUP = new Map<string, string>();
for (const s of SUBSYSTEMS) for (const m of s.metrics) METRIC_GROUP.set(m, s.name);

export function subsystemOf(metric: string): string {
  return METRIC_GROUP.get(metric) ?? VALIDITY_GROUP;
}

export interface DiagAnomaly {
  field: string;
  value: number | string;
  phase?: string;
  detail: string;
}

export interface ExplainedMetric extends MetricDiff {
  delta: number;
  band: number;
  severity: number;
  subsystem: string;
  owners: string[];
}

export interface ExplainedGroup {
  name: string;
  owners: string[];
  metrics: ExplainedMetric[];
  problems: string[];
  diag: DiagAnomaly[];
  failed_count: number;
  worst_severity: number;
}

export interface Explanation {
  schema: 1;
  pass: boolean;
  issues: number;
  total_metrics: number;
  failed_count: number;
  problem_count: number;
  diag_count: number;
  map?: string;
  run_id?: string;
  commit?: string;
  groups: ExplainedGroup[];
  diag: DiagAnomaly[];
  problems: string[];
}

/** Allowed half-band for one metric at these values (diff.ts TOLERANCE, or the save-size band). */
export function bandOf(metric: string, a: number, b: number): number {
  if (metric === "save_bytes" || metric === "save_mb") return Math.max(SAVE_BAND_REL * Math.abs(a), a === 0 ? 1 : 0);
  const t = (TOLERANCE as Record<string, { abs: number; rel: number; slowerOnly?: boolean }>)[metric];
  if (!t) return Math.abs(a) * 0.01 || 1;
  return t.slowerOnly ? t.abs : Math.max(t.abs, t.rel * Math.max(Math.abs(a), Math.abs(b)));
}

function ownersOf(name: string): string[] {
  if (name === VALIDITY_GROUP) return ["tools/parity/diff.ts", "tools/parity/probe.ts"];
  return SUBSYSTEMS.find((s) => s.name === name)?.owners ?? [];
}

function explainMetric(m: MetricDiff): ExplainedMetric {
  const band = bandOf(m.metric, m.a, m.b);
  const delta = m.b - m.a;
  const severity = band > 0 ? Math.abs(delta) / band : delta === 0 ? 0 : Number.POSITIVE_INFINITY;
  const subsystem = subsystemOf(m.metric);
  return { ...m, delta, band, severity, subsystem, owners: ownersOf(subsystem) };
}

const DIAG_FIELDS = ["unknown_classes", "missing_static", "runtime_missing", "boot_err"] as const;

/** Watched boot_diag anomalies: non-zero counters in any detail string, plus warn/fail phases and verdicts. */
export function parseBootDiag(text: string): DiagAnomaly[] {
  const out: DiagAnomaly[] = [];
  const seen = new Set<string>();
  const push = (a: DiagAnomaly) => {
    const k = `${a.field}|${a.value}|${a.phase ?? ""}|${a.detail}`;
    if (!seen.has(k)) { seen.add(k); out.push(a); }
  };
  for (const line of text.split(/\r?\n/)) {
    const t = line.trim();
    if (!t) continue;
    let obj: Record<string, unknown> | null = null;
    if (t.startsWith("{")) { try { obj = JSON.parse(t) as Record<string, unknown>; } catch { obj = null; } }
    const phase = obj && typeof obj.name === "string" ? obj.name : obj && typeof obj.phase === "string" ? obj.phase : undefined;
    const detail = obj && typeof obj.detail === "string" ? obj.detail : t;
    for (const f of DIAG_FIELDS) {
      const m = new RegExp(`${f}=(\\d+)`).exec(detail) ?? (obj && typeof obj[f] === "number" ? [`${f}=${obj[f]}`, String(obj[f])] : null);
      if (m && Number(m[1]) > 0) push({ field: f, value: Number(m[1]), phase, detail });
    }
    const cov = /static_cov=([\d.]+)%/.exec(detail);
    if (cov && Number(cov[1]) < 100) push({ field: "static_cov", value: Number(cov[1]), phase, detail });
    if (obj) {
      const status = String(obj.status ?? obj.severity ?? "");
      const event = String(obj.event ?? "");
      if ((event === "phase" || event === "verdict") && (status === "warn" || status === "warning" || status === "fail" || status === "error")) {
        push({ field: event === "verdict" ? "verdict" : "phase_status", value: status, phase, detail: typeof obj.reason === "string" ? obj.reason : detail });
      }
      if (event === "unhandled") push({ field: "unhandled", value: String(obj.kind ?? obj.name ?? "unhandled"), phase, detail });
    }
  }
  return out;
}

function diagGroup(a: DiagAnomaly): string {
  if (a.field === "unknown_classes" || a.field === "missing_static" || a.field === "runtime_missing" || a.field === "boot_err" || a.field === "static_cov") return "Wild Census & Classes";
  if (/nav|physics/.test(a.phase ?? a.detail)) return "Physics & Navmesh";
  return VALIDITY_GROUP;
}

const PROBLEM_GROUP_RULES: [RegExp, string][] = [
  [/supply|crate/i, "Supply Crates & Descent"],
  [/structure/i, "Structures & Dedup"],
  [/stuck|stasis|moved|moving|frozen|Route|route .* (dino|pawn)|viewer/i, "Stasis, Movement & Stuck Rate"],
  [/spawn|refill|zone/i, "Spawners & Refill Rate"],
  [/save/i, "Save Export & Size"],
  [/nav|physics/i, "Physics & Navmesh"],
  [/world|wild|dino/i, "Wild Census & Classes"],
];

export interface ExplainInput {
  metrics: MetricDiff[];
  problems: string[];
  pass?: boolean;
  map?: string;
  run_id?: string;
  commit?: string;
  diag?: string;
}

function saveMetric(a: number | null | undefined, b: number | null | undefined, name: "save_bytes" | "save_mb"): MetricDiff | null {
  if (a == null || b == null || !Number.isFinite(a) || !Number.isFinite(b)) return null;
  const band = bandOf(name, a, b);
  return { phase: "info", metric: name, a, b, ok: Math.abs(b - a) <= band, why: `exported save size within ${(SAVE_BAND_REL * 100).toFixed(0)}% of stock` };
}

type AnyObj = Record<string, unknown>;
const num = (v: unknown): number | null => (typeof v === "number" && Number.isFinite(v) ? v : null);

/** Parses a JSON report: StockVsRustReport, a ledger ParityRecord, or a bare ParityVerdict. */
export function parseExplainJson(text: string): ExplainInput {
  const j = JSON.parse(text) as AnyObj;
  const verdict = (j.verdict ?? {}) as AnyObj;
  const rawMetrics = (Array.isArray(j.world) ? j.world : Array.isArray(verdict.metrics) ? verdict.metrics : Array.isArray(j.metrics) ? j.metrics : []) as AnyObj[];
  const problems = (Array.isArray(verdict.problems) ? verdict.problems : Array.isArray(j.problems) ? j.problems : []).map(String);
  const metrics: MetricDiff[] = [];
  for (const [index, m] of rawMetrics.entries()) {
    const a = num(m?.a), b = num(m?.b);
    if (a === null || b === null || typeof m.ok !== "boolean" || typeof m.metric !== "string" || !m.metric.trim()) {
      problems.push(`Incomplete parity metric at row ${index + 1} (${m?.metric ?? "unnamed"})`);
      continue;
    }
    metrics.push({ phase: String(m.phase ?? "route"), metric: m.metric, a, b, ok: m.ok, why: String(m.why ?? "") });
  }
  const sa = j.side_a as AnyObj | undefined;
  const sb = j.side_b as AnyObj | undefined;
  const sm = saveMetric(sa ? num(sa.save_bytes) : null, sb ? num(sb.save_bytes) : null, "save_bytes")
    ?? saveMetric((j.resources as AnyObj | undefined)?.a ? num(((j.resources as AnyObj).a as AnyObj).save_mb) : null, (j.resources as AnyObj | undefined)?.b ? num(((j.resources as AnyObj).b as AnyObj).save_mb) : null, "save_mb");
  if (sm) metrics.push(sm);
  const diagParts: string[] = [];
  const rbd = j.rust_boot_diag as AnyObj | undefined;
  if (rbd) for (const [phase, detail] of Object.entries(rbd)) diagParts.push(JSON.stringify({ event: "phase", name: phase, detail: String(detail) }));
  return {
    metrics, problems,
    pass: typeof verdict.pass === "boolean" ? verdict.pass : typeof j.pass === "boolean" ? j.pass : undefined,
    map: typeof j.map === "string" ? j.map : undefined,
    run_id: typeof j.run_id === "string" ? j.run_id : typeof j.case === "string" ? j.case : undefined,
    commit: typeof j.commit === "string" ? j.commit : undefined,
    diag: diagParts.length ? diagParts.join("\n") : undefined,
  };
}

/** Parses a verdictTable() text report (and the StockVsRustReport `table` text, same row shape). */
export function parseExplainText(text: string): ExplainInput {
  const metrics: MetricDiff[] = [];
  const problems: string[] = [];
  const diagLines: string[] = [];
  let inDiag = false;
  for (const line of text.split(/\r?\n/)) {
    const t = line.trim();
    if (/Rust Boot Diagnostics/.test(t)) { inDiag = true; continue; }
    if (inDiag) {
      const m = /^(\S+)\s+(.*)$/.exec(t);
      if (m) diagLines.push(JSON.stringify({ event: "phase", name: m[1], detail: m[2] }));
      continue;
    }
    if (t.startsWith("INVALID ")) { problems.push(t.slice("INVALID ".length)); continue; }
    // verdictTable: "FAIL route dinos_end A ... B ... why"; StockVsRust table: "FAIL route   dinos_end  ..." columns.
    const m = /^(ok|FAIL|info)\s+(empty|route|info)\s+(\S+)\s+(.*)$/.exec(t);
    if (!m) {
      if (/^(ok|FAIL)\s+(empty|route)\b/.test(t)) problems.push("Incomplete parity row " + t);
      continue;
    }
    const rest = m[4]!;
    let a: number | null, b: number | null, why = "";
    const ab = /\bA\s+(\S+)\s+B\s+(\S+)\s*(.*)$/.exec(rest);
    if (ab) { a = num(Number(ab[1])); b = num(Number(ab[2])); why = ab[3] ?? ""; }
    else {
      const toks = rest.split(/\s+/).filter(Boolean);
      a = toks[0] === "-" ? null : num(Number(toks[0]));
      b = toks[1] === "-" ? null : num(Number(toks[1]));
      why = toks.slice(2).join(" ");
    }
    if (m[1] === "info") continue; // fps / moved dino-s: speed info, not parity
    if (a === null || b === null || !m[3] || m[3] === "A") {
      problems.push("Incomplete parity row " + t);
      continue;
    }
    metrics.push({ phase: m[2]!, metric: m[3]!, a, b, ok: m[1] === "ok", why });
  }
  const saveRow = /^Save bytes.*?(?:\bB\b|:)?\s*([\d.]+)\s+([\d.]+)/m.exec(text);
  const sm = saveRow ? saveMetric(num(Number(saveRow[1])), num(Number(saveRow[2])), "save_bytes") : null;
  if (sm && !metrics.some((x) => x.metric === "save_bytes")) metrics.push(sm);
  const verdictM = /^verdict=(\S+)/m.exec(text);
  const mapM = /\bmap=(\S+)/.exec(text);
  const runM = /\brun=(\S+)/.exec(text);
  return { metrics, problems, pass: verdictM ? verdictM[1] === "PASS" : undefined, map: mapM?.[1], run_id: runM?.[1], diag: diagLines.length ? diagLines.join("\n") : undefined };
}

/** Group + rank every failure in one report. `diagText` is --diag boot_diag JSONL (wins over embedded diag). */
export function explain(input: ExplainInput, diagText?: string): Explanation {
  const explained = input.metrics.map(explainMetric);
  const failing = explained.filter((m) => !m.ok);
  const diag = parseBootDiag(diagText ?? input.diag ?? "");
  const groups = new Map<string, ExplainedGroup>();
  const groupOf = (name: string): ExplainedGroup => {
    let g = groups.get(name);
    if (!g) { g = { name, owners: ownersOf(name), metrics: [], problems: [], diag: [], failed_count: 0, worst_severity: 0 }; groups.set(name, g); }
    return g;
  };
  for (const m of failing) {
    const g = groupOf(m.subsystem);
    g.metrics.push(m);
    g.failed_count++;
    g.worst_severity = Math.max(g.worst_severity, m.severity);
  }
  const problems = [...input.problems];
  const total = new Set(input.metrics.filter((m) => m.metric !== "save_bytes" && m.metric !== "save_mb").map((m) => `${m.phase}:${m.metric}`)).size;
  if (!total) problems.push("No comparable world metrics");
  if (input.pass === false && !failing.length && !problems.length) problems.push("Report verdict failed without a matching metric");
  for (const p of problems) {
    const name = PROBLEM_GROUP_RULES.find(([re]) => re.test(p))?.[1] ?? VALIDITY_GROUP;
    groupOf(name).problems.push(p);
  }
  for (const a of diag) groupOf(diagGroup(a)).diag.push(a);
  const ranked = [...groups.values()]
    .filter((g) => g.failed_count > 0 || g.problems.length > 0 || g.diag.length > 0)
    .sort((x, y) => y.worst_severity - x.worst_severity || (y.failed_count + y.problems.length + y.diag.length) - (x.failed_count + x.problems.length + x.diag.length) || x.name.localeCompare(y.name));
  for (const g of ranked) g.metrics.sort((x, y) => y.severity - x.severity || x.metric.localeCompare(y.metric));
  const issues = failing.length + problems.length + diag.length;
  return {
    schema: 1,
    pass: issues === 0 && (input.pass ?? true),
    issues,
    total_metrics: total,
    failed_count: failing.length,
    problem_count: problems.length,
    diag_count: diag.length,
    map: input.map, run_id: input.run_id, commit: input.commit,
    groups: ranked, diag, problems,
  };
}

const fmt = (n: number) => (Math.abs(n) >= 100 ? String(Math.round(n)) : String(Number(n.toFixed(3))));

export function explainText(e: Explanation): string {
  const head = `${e.issues} issue(s): ${e.failed_count} failed metric(s) of ${e.total_metrics}, ${e.problem_count} problem(s), ${e.diag_count} boot_diag anomalie(s) across ${e.groups.length} subsystem(s)${e.map ? ` [${e.map}${e.run_id ? ` ${e.run_id}` : ""}]` : ""}`;
  if (e.issues === 0) return `${head}\n0 issues — every metric within tolerance (${e.total_metrics}/${e.total_metrics} pass)`;
  const lines = [head];
  e.groups.forEach((g, i) => {
    lines.push(`\n${i + 1}. ${g.name} — ${g.failed_count} failed, ${g.problems.length} problem(s), ${g.diag.length} boot_diag anomalie(s); owners: ${g.owners.join(", ")}`);
    for (const m of g.metrics) lines.push(`   FAIL ${m.phase} ${m.metric}: stock ${fmt(m.a)} vs rust ${fmt(m.b)} (delta ${m.delta >= 0 ? "+" : ""}${fmt(m.delta)}, allowed ±${fmt(m.band)}${m.why ? `; ${m.why}` : ""}) -> ${m.owners.join(", ")}`);
    for (const p of g.problems) lines.push(`   PROBLEM ${p} -> ${g.owners.join(", ")}`);
    for (const d of g.diag) lines.push(`   boot_diag ${d.field}=${d.value}${d.phase ? ` (${d.phase})` : ""}: ${d.detail}`);
  });
  return lines.join("\n");
}

export function explainJson(e: Explanation): string {
  return JSON.stringify(e, null, 2);
}

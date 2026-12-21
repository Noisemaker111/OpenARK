#!/usr/bin/env bun
// Live-swap readout (ask 75): answers "is hot-swap the good way?" by summarizing structured swap records
// (`swap-log.jsonl`) and read-only live cluster observations (`openark server gate log`), comparing hot-swap
// against the alternative (full server restart / seamless handover) against pass limits chosen BEFORE
// looking at the results. Never touches or triggers any swap on the live game host.
//
//   openark reload swaps [--file <swap-log.jsonl>] [--no-live] [--json] [--html <out.html>]
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";

/**
 * Pass limits chosen upfront before inspecting live results (ask 75):
 * - MIN_LIVE_SWAPS: real cluster swaps with players online before giving a KEEP/FIX verdict.
 * - MAX_WORST_GAP_MS: matches reload_check::DEFAULT_BUDGET_MS (normal autosave fork is 58-95 ms).
 * - MAX_DROP_RATE: zero player drops tolerated on hot-swap.
 * - MAX_ROLLBACK_RATE / MAX_FALLBACK_RATE: at most 10% may roll back or fall back to handover/restart.
 * - MAX_MEDIAN_DURATION_MS: hot-swap must stay under 5 s median vs handover (~23 s outage) or full restart (~90-180 s).
 */
export const SWAP_LIMITS = {
  MIN_LIVE_SWAPS: 5,
  MAX_WORST_GAP_MS: 100.0,
  MAX_DROP_RATE: 0.0,
  MAX_ROLLBACK_RATE: 0.1,
  MAX_FALLBACK_RATE: 0.1,
  MAX_MEDIAN_DURATION_MS: 5000,
} as const;

/** Alternative baseline measured from TheIsland seamless handover (gate log 2026-12-21 03:06:48Z) and cold restart range. */
export const BASELINE = {
  handoverOutageMs: 23_305,
  coldRestartOutageRangeS: "90-180",
  coldRestartDropsPlayers: true,
} as const;

export interface SwapRecord {
  ts: string;
  ts_unix: number;
  actor: string;
  map: string;
  source: "live" | "testmap" | "reload-check" | "gate-log";
  mode: "hotswap" | "handover" | "restart";
  from_arkfix: string | null;
  to_arkfix: string | null;
  from_livemods: string | null;
  to_livemods: string | null;
  duration_ms: number | null;
  players_before: number | null;
  players_after: number | null;
  drops: number | null;
  worst_gap_ms: number | null;
  errors: string[];
  fell_back: boolean;
  rolled_back: boolean;
  ok: boolean;
  detail: string;
}

export interface SwapCheckRow {
  metric: string;
  limit: string;
  measured: string;
  status: "pass" | "fail" | "no_data";
}

export interface SwapSummary {
  total: number;
  liveHotSwaps: number;
  liveHotSwapsWithPlayers: number;
  liveHandovers: number;
  testSwaps: number;
  medianDurationMs: number | null;
  maxDurationMs: number | null;
  maxWorstGapMs: number | null;
  totalDrops: number | null;
  dropRate: number | null;
  rollbackRate: number | null;
  fallbackRate: number | null;
  checks: SwapCheckRow[];
  verdict: "not_enough_swaps" | "keep" | "fix_or_switch";
  verdictText: string;
}

function median(values: number[]): number | null {
  if (!values.length) return null;
  const s = [...values].sort((a, b) => a - b);
  const mid = Math.floor(s.length / 2);
  return s.length % 2 === 1 ? s[mid]! : (s[mid - 1]! + s[mid]!) / 2;
}

/** Parses append-only `swap-log.jsonl` records, skipping malformed lines. */
export function parseSwapJsonl(raw: string): SwapRecord[] {
  const out: SwapRecord[] = [];
  for (const line of raw.split(/\r?\n/)) {
    if (!line.trim()) continue;
    try {
      const r = JSON.parse(line) as Partial<SwapRecord>;
      if (!r.ts || !r.map || !r.mode) continue;
      out.push({
        ts: String(r.ts),
        ts_unix: Number(r.ts_unix ?? 0),
        actor: String(r.actor ?? ""),
        map: String(r.map),
        source: (r.source as SwapRecord["source"]) ?? "live",
        mode: r.mode,
        from_arkfix: r.from_arkfix ?? null,
        to_arkfix: r.to_arkfix ?? null,
        from_livemods: r.from_livemods ?? null,
        to_livemods: r.to_livemods ?? null,
        duration_ms: typeof r.duration_ms === "number" ? r.duration_ms : null,
        players_before: typeof r.players_before === "number" ? r.players_before : null,
        players_after: typeof r.players_after === "number" ? r.players_after : null,
        drops: typeof r.drops === "number" ? r.drops : null,
        worst_gap_ms: typeof r.worst_gap_ms === "number" ? r.worst_gap_ms : null,
        errors: Array.isArray(r.errors) ? r.errors.map(String) : [],
        fell_back: Boolean(r.fell_back),
        rolled_back: Boolean(r.rolled_back),
        ok: r.ok !== false,
        detail: String(r.detail ?? ""),
      });
    } catch {}
  }
  return out;
}

/**
 * Parses read-only historical `openark server gate log` rows honestly: any metric not recorded by
 * the pre-ask-75 gate log (`worst_gap_ms`, `players_after`, `duration_ms`) stays `null` — never invented.
 */
export function parseGateLogSwaps(raw: string): SwapRecord[] {
  const out: SwapRecord[] = [];
  for (const line of raw.split(/\r?\n/)) {
    const m = /^(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})\s+(.+?)\s+(\S+)\s+([0-9a-f]{12})\s+(\S+)\s+(.*)$/.exec(line);
    if (!m) continue;
    const [, y, mo, d, hh, mm, ss, actor, map, hash, result, detail] = m;
    if (!detail!.startsWith("promote ") && !detail!.startsWith("seamless handover")) continue;
    const ts = `${y}-${mo}-${d}T${hh}:${mm}:${ss}Z`;
    const isHandover = detail!.startsWith("seamless handover");
    const playersMatch = /players (\d+)/.exec(detail!) ?? /\((\d+) on/.exec(detail!);
    const outMsMatch = /out Some\((\d+)\)\s*ms/.exec(detail!);
    const playersBefore = /empty map/.test(detail!) ? 0 : playersMatch ? Number(playersMatch[1]) : null;
    const rolledBack = result!.includes("rolled_back");
    const ok = !rolledBack && result !== "refused";
    const isArkfix = detail!.startsWith("promote arkfix");
    const isLivemods = detail!.startsWith("promote livemods");
    out.push({
      ts,
      ts_unix: Math.floor(Date.parse(ts) / 1000) || 0,
      actor: actor!.trim(),
      map: map!,
      source: "gate-log",
      mode: isHandover ? "handover" : "hotswap",
      from_arkfix: null,
      to_arkfix: isArkfix || isHandover ? hash! : null,
      from_livemods: null,
      to_livemods: isLivemods ? hash! : null,
      duration_ms: outMsMatch ? Number(outMsMatch[1]) : null,
      players_before: playersBefore,
      players_after: null,
      drops: null,
      worst_gap_ms: null,
      errors: ok ? [] : [detail!],
      fell_back: isHandover,
      rolled_back: rolledBack,
      ok,
      detail: detail!.slice(0, 200),
    });
  }
  return out;
}

/** Summarizes swap records against SWAP_LIMITS and produces a plain-English verdict. */
export function summarizeSwaps(records: SwapRecord[], limits = SWAP_LIMITS): SwapSummary {
  const isLive = (r: SwapRecord) => r.source === "live" || r.source === "gate-log";
  const liveHot = records.filter((r) => isLive(r) && r.mode === "hotswap");
  const liveHotWithPlayers = liveHot.filter((r) => (r.players_before ?? 0) > 0);
  const liveHandovers = records.filter((r) => isLive(r) && r.mode === "handover");
  const testSwaps = records.filter((r) => !isLive(r));

  const durations = liveHot.map((r) => r.duration_ms).filter((v): v is number => v !== null);
  const gaps = liveHot.map((r) => r.worst_gap_ms).filter((v): v is number => v !== null);
  const dropRows = liveHot.filter((r) => r.drops !== null);
  const totalDrops = dropRows.length ? dropRows.reduce((s, r) => s + (r.drops ?? 0), 0) : null;
  const dropRate = dropRows.length ? dropRows.filter((r) => (r.drops ?? 0) > 0).length / dropRows.length : null;
  const rollbackRate = liveHot.length ? liveHot.filter((r) => r.rolled_back).length / liveHot.length : null;
  const fallbackDenom = liveHot.length + liveHandovers.length;
  const fallbackRate = fallbackDenom ? records.filter((r) => isLive(r) && r.fell_back).length / fallbackDenom : null;
  const medDur = median(durations);
  const maxDur = durations.length ? Math.max(...durations) : null;
  const maxGap = gaps.length ? Math.max(...gaps) : null;

  const check = (metric: string, limit: string, val: number | null, fmt: (v: number) => string, ok: (v: number) => boolean): SwapCheckRow =>
    val === null
      ? { metric, limit, measured: "no data yet", status: "no_data" }
      : { metric, limit, measured: fmt(val), status: ok(val) ? "pass" : "fail" };

  const checks: SwapCheckRow[] = [
    check("Live hot-swaps with players", `>= ${limits.MIN_LIVE_SWAPS}`, liveHotWithPlayers.length, (v) => `${v}`, (v) => v >= limits.MIN_LIVE_SWAPS),
    check("Worst lag spike (frame gap)", `<= ${limits.MAX_WORST_GAP_MS} ms`, maxGap, (v) => `${v.toFixed(1)} ms`, (v) => v <= limits.MAX_WORST_GAP_MS),
    check("Player drop rate", `<= ${(limits.MAX_DROP_RATE * 100).toFixed(0)}%`, dropRate, (v) => `${(v * 100).toFixed(1)}% (${totalDrops ?? 0} drop(s))`, (v) => v <= limits.MAX_DROP_RATE),
    check("Rollback rate", `<= ${(limits.MAX_ROLLBACK_RATE * 100).toFixed(0)}%`, rollbackRate, (v) => `${(v * 100).toFixed(1)}%`, (v) => v <= limits.MAX_ROLLBACK_RATE),
    check("Fallback-to-handover/restart rate", `<= ${(limits.MAX_FALLBACK_RATE * 100).toFixed(0)}%`, fallbackRate, (v) => `${(v * 100).toFixed(1)}%`, (v) => v <= limits.MAX_FALLBACK_RATE),
    check("Median swap duration", `<= ${limits.MAX_MEDIAN_DURATION_MS} ms`, medDur, (v) => `${Math.round(v)} ms`, (v) => v <= limits.MAX_MEDIAN_DURATION_MS),
  ];

  const sampleMet = liveHotWithPlayers.length >= limits.MIN_LIVE_SWAPS;
  const fails = checks.slice(1).filter((c) => c.status === "fail");
  const missing = checks.slice(1).filter((c) => c.status === "no_data");

  let verdict: SwapSummary["verdict"];
  let verdictText: string;
  if (!sampleMet || missing.length) {
    verdict = "not_enough_swaps";
    const why = [
      !sampleMet ? `${liveHotWithPlayers.length}/${limits.MIN_LIVE_SWAPS} live hot-swaps with players online` : "",
      missing.length ? `missing metrics: ${missing.map((m) => m.metric).join(", ")}` : "",
      fails.length ? `early warning: ${fails.map((f) => `${f.metric} (${f.measured})`).join(", ")}` : "",
    ]
      .filter(Boolean)
      .join("; ");
    verdictText = `not enough swaps yet (${why})`;
  } else if (fails.length) {
    verdict = "fix_or_switch";
    verdictText = `FIX OR SWITCH: ${fails.map((f) => `${f.metric} (${f.measured}, limit ${f.limit})`).join("; ")}`;
  } else {
    verdict = "keep";
    verdictText = `KEEP: hot-swap beats full restart (0 drops, worst gap ${maxGap!.toFixed(1)} ms, median ${Math.round(medDur!)} ms vs handover ${(BASELINE.handoverOutageMs / 1000).toFixed(1)} s and cold restart ${BASELINE.coldRestartOutageRangeS} s)`;
  }

  return {
    total: records.length,
    liveHotSwaps: liveHot.length,
    liveHotSwapsWithPlayers: liveHotWithPlayers.length,
    liveHandovers: liveHandovers.length,
    testSwaps: testSwaps.length,
    medianDurationMs: medDur,
    maxDurationMs: maxDur,
    maxWorstGapMs: maxGap,
    totalDrops,
    dropRate,
    rollbackRate,
    fallbackRate,
    checks,
    verdict,
    verdictText,
  };
}

export function formatSwapReadout(s: SwapSummary, records: SwapRecord[]): string {
  const lines = [
    "=== OpenARK Live-Swap Readout (hot-swap vs full restart) ===",
    `verdict: ${s.verdictText}`,
    `records: ${s.total} total (${s.liveHotSwaps} live hot-swap, ${s.liveHotSwapsWithPlayers} with players, ${s.liveHandovers} live handover, ${s.testSwaps} test/reload-check)`,
    "",
    "comparison vs alternative:",
    `  hot-swap (target):       median ${s.medianDurationMs === null ? "unrecorded" : `${Math.round(s.medianDurationMs)} ms`}, worst gap ${s.maxWorstGapMs === null ? "unrecorded" : `${s.maxWorstGapMs.toFixed(1)} ms`}, drops ${s.totalDrops ?? "unrecorded"}`,
    `  handover (measured):     ${(BASELINE.handoverOutageMs / 1000).toFixed(1)} s player move outage (TheIsland, 2026-12-21 gate log)`,
    `  cold full restart:       ${BASELINE.coldRestartOutageRangeS} s outage, kicks all players`,
    "",
    "pre-committed pass limits (chosen before reading results):",
  ];
  for (const c of s.checks) {
    const tag = c.status === "pass" ? "PASS" : c.status === "fail" ? "FAIL" : "WAIT";
    lines.push(`  [${tag}] ${c.metric.padEnd(36)} ${c.measured.padEnd(26)} (limit ${c.limit})`);
  }
  if (records.length) {
    lines.push("", "recent swaps:");
    for (const r of records.slice(-10).reverse()) {
      const gap = r.worst_gap_ms === null ? "-" : `${r.worst_gap_ms.toFixed(1)}ms`;
      const dur = r.duration_ms === null ? "-" : `${r.duration_ms}ms`;
      const ply = r.players_before === null ? "-" : r.players_after === null ? `${r.players_before}->?` : `${r.players_before}->${r.players_after}`;
      lines.push(`  ${r.ts}  ${r.source.padEnd(12)} ${r.mode.padEnd(8)} ${r.map.padEnd(13)} ${r.ok ? "ok  " : "FAIL"} dur=${dur.padEnd(7)} gap=${gap.padEnd(8)} ply=${ply}${r.rolled_back ? " [rollback]" : ""}${r.fell_back ? " [fallback]" : ""}`);
    }
  }
  return lines.join("\n");
}

export function renderSwapReadoutHtml(s: SwapSummary, records: SwapRecord[]): string {
  const esc = (x: string) => x.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  const badgeColor = s.verdict === "keep" ? "#22c55e" : s.verdict === "fix_or_switch" ? "#ef4444" : "#f59e0b";
  const rows = s.checks
    .map((c) => {
      const col = c.status === "pass" ? "#22c55e" : c.status === "fail" ? "#ef4444" : "#94a3b8";
      return `<tr><td>${esc(c.metric)}</td><td style="color:${col};font-weight:600">${c.status.toUpperCase()}</td><td>${esc(c.measured)}</td><td>${esc(c.limit)}</td></tr>`;
    })
    .join("\n");
  const recent = records
    .slice(-12)
    .reverse()
    .map((r) => `<tr><td>${esc(r.ts)}</td><td>${esc(r.source)}</td><td>${esc(r.mode)}</td><td>${esc(r.map)}</td><td>${r.ok ? "ok" : "FAIL"}</td><td>${r.duration_ms ?? "-"} ms</td><td>${r.worst_gap_ms === null ? "-" : `${r.worst_gap_ms.toFixed(1)} ms`}</td><td>${r.players_before ?? "-"}${r.players_after === null ? "" : ` &rarr; ${r.players_after}`}</td><td>${r.drops ?? "-"}</td></tr>`)
    .join("\n");
  return `<!doctype html>
<html><head><meta charset="utf-8"><title>OpenARK Live-Swap Readout</title>
<style>
body{font-family:system-ui,-apple-system,sans-serif;background:#0f172a;color:#e2e8f0;margin:0;padding:28px;max-width:1040px}
h1{font-size:22px;margin:0 0 8px}
.verdict{display:inline-block;padding:8px 14px;border-radius:8px;background:#1e293b;border-left:5px solid ${badgeColor};font-weight:600;margin:8px 0 20px}
.cards{display:grid;grid-template-columns:repeat(3,1fr);gap:14px;margin-bottom:22px}
.card{background:#1e293b;border-radius:10px;padding:14px}
.card h2{font-size:13px;text-transform:uppercase;color:#94a3b8;margin:0 0 6px}
.card .big{font-size:22px;font-weight:700}
.card .sub{font-size:12px;color:#cbd5e1;margin-top:4px}
table{width:100%;border-collapse:collapse;background:#1e293b;border-radius:10px;overflow:hidden;margin-bottom:22px}
th,td{padding:9px 12px;text-align:left;border-bottom:1px solid #334155;font-size:13px}
th{background:#0b1220;color:#94a3b8;font-weight:600}
</style></head><body>
<h1>OpenARK Live-Swap Readout: Is Hot-Swap the Good Way?</h1>
<div class="verdict">${esc(s.verdictText)}</div>
<div class="cards">
  <div class="card"><h2>Hot-Swap (measured)</h2><div class="big">${s.medianDurationMs === null ? "unrecorded" : `${Math.round(s.medianDurationMs)} ms`}</div><div class="sub">${s.liveHotSwaps} live hot-swaps (${s.liveHotSwapsWithPlayers} w/ players), ${s.testSwaps} test swaps, worst gap ${s.maxWorstGapMs === null ? "unrecorded" : `${s.maxWorstGapMs.toFixed(1)} ms`}</div></div>
  <div class="card"><h2>Seamless Handover</h2><div class="big">${(BASELINE.handoverOutageMs / 1000).toFixed(1)} s</div><div class="sub">Measured outage on TheIsland (Dec 21 gate log), ${s.liveHandovers} live handovers</div></div>
  <div class="card"><h2>Cold Full Restart</h2><div class="big">${BASELINE.coldRestartOutageRangeS} s</div><div class="sub">Kicks all players; requires full map reload</div></div>
</div>
<table><thead><tr><th>Pre-committed Check</th><th>Status</th><th>Measured</th><th>Limit</th></tr></thead><tbody>${rows}</tbody></table>
<table><thead><tr><th>Time</th><th>Source</th><th>Mode</th><th>Map</th><th>OK</th><th>Duration</th><th>Worst Gap</th><th>Players</th><th>Drops</th></tr></thead><tbody>${recent || '<tr><td colspan="9">No swaps recorded yet</td></tr>'}</tbody></table>
</body></html>`;
}

export async function swapsCli(args: string[]): Promise<number> {
  const opt = (f: string) => (args.indexOf(f) >= 0 ? args[args.indexOf(f) + 1] : undefined);
  const asJson = args.includes("--json");
  const noLive = args.includes("--no-live");
  const fileArg = opt("--file");
  const htmlOut = opt("--html");
  const root = resolve(import.meta.dir, "..");
  const records: SwapRecord[] = [];
  const files = fileArg ? [fileArg] : [resolve(root, "target", "swap-log.jsonl")];
  for (const f of files) {
    if (existsSync(f)) records.push(...parseSwapJsonl(readFileSync(f, "utf8")));
  }
  if (!noLive) {
    // Observation only: reads `openark server gate log` over HTTPS; never writes or runs tests on the live host.
    const p = spawnSync(process.execPath, [resolve(root, "tools", "openark.ts"), "server", "gate", "log", "200"], {
      cwd: root,
      encoding: "utf8",
      timeout: 30_000,
    });
    if (p.status === 0 && p.stdout) records.push(...parseGateLogSwaps(p.stdout));
  }
  records.sort((a, b) => a.ts_unix - b.ts_unix);
  const summary = summarizeSwaps(records);
  if (htmlOut) {
    mkdirSync(dirname(resolve(htmlOut)), { recursive: true });
    writeFileSync(htmlOut, renderSwapReadoutHtml(summary, records));
  }
  if (asJson) console.log(JSON.stringify({ limits: SWAP_LIMITS, baseline: BASELINE, summary, records }, null, 2));
  else console.log(formatSwapReadout(summary, records));
  return summary.verdict === "fix_or_switch" ? 1 : 0;
}

if (import.meta.main) process.exit(await swapsCli(process.argv.slice(2)));

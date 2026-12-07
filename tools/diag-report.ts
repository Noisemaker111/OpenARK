#!/usr/bin/env bun
/**
 * One-command 100x telemetry report across ALL clients (local + friend uploads on VPS)
 * and ALL VPS map servers. Shows Menu vs Loading vs In-Game bottlenecks, RHI draw counts,
 * full C++ caller chains, worst hitches, and server tick phases in one view.
 */
import { existsSync, readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";

const WIN64_DIR =
  process.env.ARK_WIN64_DIR ||
  "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK\\ShooterGame\\Binaries\\Win64";

interface PhaseReport {
  approx_s?: number;
  p50_ms?: number;
  p95_ms?: number;
  p99_ms?: number;
  max_ms?: number;
  gt_ms?: number;
  rt_ms?: number;
  gpu_ms?: number;
  bottleneck?: string;
  draws_pf?: number;
  mergeable_pf?: number;
  resolves_pf?: number;
  queries_pf?: number;
  gt_chains?: string[];
  rt_chains?: string[];
}

interface SessionReport {
  session_id: string;
  received_at?: string;
  machine?: string;
  gpu?: string;
  cpu_cores?: number;
  total_ram_gb?: number;
  peak_ram_mb?: number;
  duration_s?: number;
  exit_reason?: string;
  renderer?: string;
  maps?: string[];
  overall?: {
    frames?: number;
    p50_ms?: number;
    p95_ms?: number;
    p99_ms?: number;
    fps_median?: number;
    gt_ms?: number;
    rt_ms?: number;
    gpu_ms?: number;
    draws_pf?: number;
    mergeable_pf?: number;
    queries_pf?: number;
    rhi_ms?: number;
    hitches?: number;
  };
  phases?: {
    menu?: PhaseReport;
    loading?: PhaseReport;
    in_body?: PhaseReport;
  };
  top_rhi?: Array<{ name: string; calls_pf: number; us_pf: number }>;
  worst_hitches?: Array<{ t_ms: number; frame_ms: number; place: string; bottleneck: string; chain: string }>;
  errors?: string[];
}

function printSession(r: SessionReport, source: string) {
  const m = Math.floor((r.duration_s || 0) / 60);
  const s = (r.duration_s || 0) % 60;
  console.log(
    `\n[${source}] ${r.machine || "PC"} | ${r.gpu || "?"} (${r.cpu_cores || "?"}c, ${r.total_ram_gb || "?"}GB, peak ${r.peak_ram_mb || 0}MB) | ${m}m${s}s (${r.exit_reason || "?"}) | maps: ${(r.maps || []).join(",") || "menu"} | id=${r.session_id}`,
  );
  if (r.overall) {
    const o = r.overall;
    console.log(
      `  Overall: ${o.frames}f | p50 ${o.p50_ms}ms (${Math.round(o.fps_median || 0)} FPS) p95 ${o.p95_ms}ms p99 ${o.p99_ms}ms | GT ${o.gt_ms} RT ${o.rt_ms} GPU ${o.gpu_ms}ms | ${o.draws_pf} draws (${o.mergeable_pf} mergeable), ${o.queries_pf} q, ${o.rhi_ms}ms RHI | ${o.hitches} hitches`,
    );
  }
  for (const [label, p] of [
    ["IN_GAME", r.phases?.in_body],
    ["MENU", r.phases?.menu],
    ["LOADING", r.phases?.loading],
  ] as const) {
    if (!p || !p.approx_s) continue;
    console.log(
      `  ${label} (~${p.approx_s}s, bound by ${p.bottleneck}): p50/p95/max ${p.p50_ms}/${p.p95_ms}/${p.max_ms}ms | GT ${p.gt_ms} RT ${p.rt_ms} GPU ${p.gpu_ms}ms | ${p.draws_pf} draws (${p.mergeable_pf} mergeable), ${p.resolves_pf} res, ${p.queries_pf} q`,
    );
    for (const c of (p.gt_chains || []).slice(0, 4)) console.log(`    GT: ${c}`);
    for (const c of (p.rt_chains || []).slice(0, 3)) console.log(`    RT: ${c}`);
  }
  if (r.top_rhi && r.top_rhi.length > 0) {
    const top = r.top_rhi.slice(0, 4).map((x) => `${x.name} ${x.us_pf}us (${x.calls_pf}/f)`).join(" | ");
    console.log(`  Top RHI: ${top}`);
  }
  if (r.worst_hitches && r.worst_hitches.length > 0) {
    console.log("  Worst hitches:");
    for (const h of r.worst_hitches.slice(0, 5)) {
      console.log(`    [+${Math.round(h.t_ms / 1000)}s] ${h.frame_ms}ms (${h.place}, ${h.bottleneck}) ${h.chain}`);
    }
  }
  if (r.errors && r.errors.length > 0) {
    console.log(`  Errors: ${r.errors.join(" | ")}`);
  }
}

function summarizeClients() {
  console.log("=== CLIENT SESSION REPORTS (LOCAL + FRIENDS ON VPS) ===");
  const seen = new Set<string>();
  const localPath = `${WIN64_DIR}\\ark-session-report.json`;
  if (existsSync(localPath)) {
    try {
      const r = JSON.parse(readFileSync(localPath, "utf8")) as SessionReport;
      seen.add(r.session_id);
      printSession(r, "local");
    } catch {
      /* ignore partial file */
    }
  }
  try {
    const out = execFileSync(
      "ssh",
      ["ark", 'ls -t /srv/ark/client-reports/*.json 2>/dev/null | head -n 10 | while read f; do cat "$f"; echo ""; done'],
      { encoding: "utf8", timeout: 10000 },
    );
    for (const line of out.split(/\r?\n/)) {
      if (!line.trim().startsWith("{")) continue;
      try {
        const r = JSON.parse(line) as SessionReport;
        if (seen.has(r.session_id)) continue;
        seen.add(r.session_id);
        printSession(r, `vps ${r.received_at || ""}`.trim());
      } catch {
        /* ignore */
      }
    }
  } catch (e) {
    console.log(`(could not fetch VPS client reports: ${e instanceof Error ? e.message : e})`);
  }
  if (seen.size === 0) {
    console.log("(no session reports yet — play & close ARK with the new d3d11.dll to generate & upload automatically)");
  }
}

function summarizeServer() {
  console.log("\n=== VPS SERVER TICK-PHASE DIAGNOSTICS ===");
  try {
    const out = execFileSync(
      "ssh",
      ["ark", 'for f in /srv/ark/maps/*/server-diag.jsonl; do [ -f "$f" ] || continue; echo "MAP:$f"; tail -n 3 "$f"; done'],
      { encoding: "utf8", timeout: 10000 },
    );
    if (!out.trim()) {
      console.log("(no server-diag.jsonl yet)");
      return;
    }
    let curMap = "";
    for (const line of out.split(/\r?\n/)) {
      if (line.startsWith("MAP:")) {
        const m = line.match(/\/maps\/([^/]+)\//);
        curMap = m ? m[1] : line.slice(4);
      } else if (line.trim().startsWith("{")) {
        try {
          const d = JSON.parse(line);
          console.log(
            `  ${curMap} [${d.kind} t=${d.t_s}s]: ${d.tick_hz ?? "-"} Hz | mean ${d.mean_ms ?? d.tick_ms}ms p95 ${d.p95_ms ?? "-"}ms max ${d.max_ms ?? "-"}ms | hottest ${d.hottest_phase} (Pre ${d.pre_phys_ms}, Phys ${d.during_phys_ms}, Post ${d.post_phys_ms}, Work ${d.post_work_ms}ms) | ${d.hitches ?? 1} hitches`,
          );
        } catch {
          console.log(`  ${curMap}: ${line}`);
        }
      }
    }
  } catch (e) {
    console.log(`(could not reach VPS: ${e instanceof Error ? e.message : e})`);
  }
}

summarizeClients();
summarizeServer();

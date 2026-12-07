#!/usr/bin/env bun
/**
 * One-command client + server performance & hitch report.
 * Reads local `ark-render-diag.jsonl` and VPS `/srv/ark/maps/<map>/server-diag.jsonl`
 * and groups every hitch and spike by screen/map, bottleneck, and exact C++ caller chain.
 */
import { existsSync, readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";

const CLIENT_DIAG =
  process.env.ARK_CLIENT_DIAG ||
  "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK\\ShooterGame\\Binaries\\Win64\\ark-render-diag.jsonl";

interface ClientEvent {
  t_ms: number;
  kind: string;
  msg: string;
  frame_ms?: number;
  gt_ms?: number;
  rt_ms?: number;
  gpu_ms?: number;
  bottleneck?: string;
  map?: string;
  mode?: string;
  loading?: boolean;
  in_body?: boolean;
  ram_mb?: number;
  draws_pf?: number;
  resolves_pf?: number;
  queries_pf?: number;
  mergeable_pf?: number;
  gt_chains?: string[];
  rt_chains?: string[];
  top_gt?: string[];
  top_rt?: string[];
}

function summarizeClient() {
  if (!existsSync(CLIENT_DIAG)) {
    console.log(`Client diag not found at ${CLIENT_DIAG}`);
    return;
  }
  const all = readFileSync(CLIENT_DIAG, "utf8")
    .split(/\r?\n/)
    .filter(Boolean)
    .map((l) => {
      try {
        return JSON.parse(l) as ClientEvent;
      } catch {
        return null;
      }
    })
    .filter((x): x is ClientEvent => Boolean(x));

  // Take only the latest boot session.
  let lastBoot = 0;
  for (let i = all.length - 1; i >= 0; i--) {
    if (all[i].kind === "boot") {
      lastBoot = i;
      break;
    }
  }
  const evs = all.slice(lastBoot);
  const hb = evs.filter((e) => e.kind === "heartbeat");
  const hitches = evs.filter((e) => e.kind === "hitch");
  const errors = evs.filter((e) => e.kind === "net_failure" || e.kind === "travel_failure" || e.kind === "crash");

  console.log(`=== CLIENT LATEST SESSION (${evs.length} events: ${hb.length} heartbeats, ${hitches.length} hitches, ${errors.length} errors) ===`);
  if (hb.length > 0) {
    const avg = (k: keyof ClientEvent) =>
      hb.reduce((a, e) => a + (Number(e[k]) || 0), 0) / hb.length;
    const byBn = new Map<string, number>();
    for (const e of hb) {
      const b = e.bottleneck || "unknown";
      byBn.set(b, (byBn.get(b) || 0) + 1);
    }
    const bnStr = [...byBn.entries()]
      .sort((a, b) => b[1] - a[1])
      .map(([k, v]) => `${k} ${Math.round((v * 100) / hb.length)}%`)
      .join(", ");
    console.log(
      `Steady avg: frame ${avg("frame_ms").toFixed(1)}ms | GT ${avg("gt_ms").toFixed(2)}ms | RT ${avg("rt_ms").toFixed(2)}ms | GPU ${avg("gpu_ms").toFixed(2)}ms | Bound by: ${bnStr}`,
    );
    const last = hb[hb.length - 1];
    if (last.draws_pf !== undefined) {
      console.log(
        `Latest RHI: ${last.draws_pf} draws/f (${last.mergeable_pf} mergeable), ${last.resolves_pf} resolves/f, ${last.queries_pf} queries/f, RAM ${last.ram_mb} MB`,
      );
    }
  }

  // Group hitches and spikes by (map/state + bottleneck + top caller chain)
  const culprits = new Map<string, { count: number; maxMs: number; sample: string }>();
  for (const e of [...hitches, ...hb.filter((x) => (x.gt_ms || 0) >= 5 || (x.rt_ms || 0) >= 5)]) {
    const place = `${e.map || "?"}/${e.mode || "?"}${e.loading ? "/loading" : e.in_body ? "/in_body" : "/menu"}`;
    const bn = e.bottleneck || "?";
    const chain = (e.gt_chains?.[0] || e.rt_chains?.[0] || e.top_gt?.[0] || e.top_rt?.[0] || "no stack").replace(/\s*\(\d+%\)$/, "");
    const key = `${place} | ${bn} | ${chain}`;
    const prev = culprits.get(key) || { count: 0, maxMs: 0, sample: e.msg };
    prev.count += 1;
    prev.maxMs = Math.max(prev.maxMs, e.frame_ms || 0);
    culprits.set(key, prev);
  }
  if (culprits.size > 0) {
    console.log("\nTop bottlenecks & hitches (place | bottleneck | caller chain):");
    for (const [k, v] of [...culprits.entries()].sort((a, b) => b[1].count - a[1].count || b[1].maxMs - a[1].maxMs).slice(0, 10)) {
      console.log(`  x${v.count} (max ${v.maxMs}ms)  ${k}`);
    }
  }
  if (errors.length > 0) {
    console.log("\nErrors / crashes:");
    for (const e of errors) console.log(`  [+${e.t_ms}ms] ${e.kind}: ${e.msg}`);
  }
}

function summarizeServer() {
  console.log("\n=== VPS SERVER DIAGNOSTICS ===");
  try {
    const out = execFileSync(
      "ssh",
      ["ark", 'for f in /srv/ark/maps/*/server-diag.jsonl; do [ -f "$f" ] || continue; echo "MAP:$f"; tail -n 3 "$f"; done'],
      { encoding: "utf8", timeout: 10000 },
    );
    if (!out.trim()) {
      console.log("(no server-diag.jsonl yet — maps pick it up after libarkfix.so rebuild & next map restart)");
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
            `  ${curMap} [${d.kind} t=${d.t_s}s]: ${d.tick_hz} Hz | mean ${d.mean_ms}ms p95 ${d.p95_ms}ms max ${d.max_ms}ms | hottest ${d.hottest_phase} (Pre ${d.pre_phys_ms}, Phys ${d.during_phys_ms}, Post ${d.post_phys_ms}, Work ${d.post_work_ms}ms) | ${d.hitches} hitches`,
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

summarizeClient();
summarizeServer();

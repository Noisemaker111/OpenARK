#!/usr/bin/env bun
// loop-budget.ts — `openark loop-budget`: regression gate that fails (exit 1) when fast ARK
// dev-loop latencies or cross-platform coverage slip back (ask 105).
//
// Enforces hard upper bounds on:
//   1. `openark lookup` (unified engine fact lookup: client + server + linux + OpenARK usages) <= 1.5 s
//   2. `openark mod ui` (warm/cached preview render with real ARK HUD backdrop)               <= 1.5 s
//   3. `openark mod ui --fast` (1x draft preview render)                                       <= 1.0 s
//   4. `openark mod check --api` (cached static game-API check)                                <= 4.0 s
//   5. Multi-platform planner coverage (`dev-check` covers win-client, linux-server, api, hygiene, ts)
//   6. Door windows-client workspace isolation (no 2x lock contention when both workspaces run)
//
// Wired into `door.json` `after` (on `pc`), so any regression opens a GitHub issue immediately.
import path from "node:path";
import { fileURLToPath } from "node:url";
import { planDevChecks } from "./dev-check.ts";
import { checkCommands, loadSpec } from "./gate/windows-client.ts";
import { lookupEngine } from "./lookup.ts";
import { wantsJson } from "./openark-shared.ts";

const root = path.resolve(fileURLToPath(new URL("../", import.meta.url)));

export const LOOP_BUDGETS_MS = {
  lookup: 1_500,
  modUiWarm: 1_500,
  modUiFast: 1_000,
  modApiWarm: 4_000,
} as const;

export interface BudgetRow {
  id: string;
  ok: boolean;
  ms: number;
  budgetMs: number;
  note: string;
}

export interface BudgetReport {
  ok: boolean;
  rows: BudgetRow[];
  totalMs: number;
}

export function checkStaticInvariants(): BudgetRow[] {
  const rows: BudgetRow[] = [];

  // 1. Multi-platform planner must cover Windows client + Linux server + API + hygiene + TS.
  const t0 = performance.now();
  const plan = planDevChecks([
    "ark-render/crates/ark-render/src/pings.rs",
    "ark-render/crates/livemods/src/auto_engrams/live.rs",
    "tools/ship-artifacts.ts",
  ]);
  const hasWin = plan.remoteTasks.some((t) => t.id === "win-client");
  const hasLinux = plan.remoteTasks.some((t) => t.id === "linux-server");
  const hasApi = plan.runApi;
  const hasHygiene = plan.runHygiene;
  const hasTs = plan.tsRoots.includes("root");
  const covOk = hasWin && hasLinux && hasApi && hasHygiene && hasTs;
  rows.push({
    id: "multi-platform-coverage",
    ok: covOk,
    ms: Math.round(performance.now() - t0),
    budgetMs: 50,
    note: covOk ? "win-client + linux-server + api + hygiene + ts all covered" : "missing platform in planDevChecks",
  });

  // 2. Door windows-client must filter by `-p` crates so parallel workspaces never contend on target-win lock.
  const t1 = performance.now();
  const spec = loadSpec();
  const onlyRender = checkCommands(spec, "/t", ["ark-render"]);
  const onlyInstaller = checkCommands(spec, "/t", ["ark-patcher"]);
  const isoOk = onlyRender.length === 1 && onlyRender[0]!.ws === "ark-render" && onlyInstaller.length === 1 && onlyInstaller[0]!.ws === "installer";
  rows.push({
    id: "door-win-client-isolation",
    ok: isoOk,
    ms: Math.round(performance.now() - t1),
    budgetMs: 50,
    note: isoOk ? "per-workspace filtering active (zero lock contention)" : "windows-client checkCommands failed workspace isolation",
  });

  return rows;
}

async function timedSpawn(argv: string[]): Promise<{ code: number; ms: number; out: string }> {
  const t0 = performance.now();
  const p = Bun.spawn(argv, { cwd: root, stdout: "pipe", stderr: "pipe" });
  const [o, e] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
  return { code: await p.exited, ms: Math.round(performance.now() - t0), out: o + e };
}

export function evaluateBudget(id: string, ms: number, budgetMs: number, passed: boolean, detail: string): BudgetRow {
  const ok = passed && ms <= budgetMs;
  const note = !passed ? `FAILED (${detail})` : ms > budgetMs ? `${ms} ms > ${budgetMs} ms budget (${detail})` : detail;
  return { id, ok, ms, budgetMs, note };
}

export async function runLoopBudget(opts: { dryRun?: boolean } = {}): Promise<BudgetReport> {
  const t0 = performance.now();
  const rows: BudgetRow[] = [...checkStaticInvariants()];

  if (opts.dryRun) {
    return { ok: rows.every((r) => r.ok), rows, totalMs: Math.round(performance.now() - t0) };
  }

  // 1. Engine lookup speed (in-process)
  const lk = lookupEngine("AShooterWeapon", { match: "Equip", limit: 8 });
  const lkHasData = lk.warnings.length > 0 || (lk.fields.length > 0 && lk.methods.length > 0);
  rows.push(
    evaluateBudget(
      "lookup",
      lk.ms,
      LOOP_BUDGETS_MS.lookup,
      lkHasData,
      lk.warnings.length ? `skipped index (${lk.warnings[0]})` : `${lk.fields.length} fields, ${lk.methods.length} methods`,
    ),
  );

  // 2. Warm `openark mod ui day-badge` (ensure primed once, then time warm cached run)
  await timedSpawn([process.execPath, path.join(root, "tools/mod.ts"), "ui", "day-badge", "--json"]);
  const uiWarm = await timedSpawn([process.execPath, path.join(root, "tools/mod.ts"), "ui", "day-badge", "--json"]);
  rows.push(evaluateBudget("mod-ui-warm", uiWarm.ms, LOOP_BUDGETS_MS.modUiWarm, uiWarm.code === 0, uiWarm.code === 0 ? "real ARK HUD PNG" : `exit ${uiWarm.code}`));

  // 3. Fast 1x `openark mod ui day-badge --fast`
  const uiFast = await timedSpawn([process.execPath, path.join(root, "tools/mod.ts"), "ui", "day-badge", "--fast", "--json"]);
  rows.push(evaluateBudget("mod-ui-fast", uiFast.ms, LOOP_BUDGETS_MS.modUiFast, uiFast.code === 0, uiFast.code === 0 ? "1x draft PNG" : `exit ${uiFast.code}`));

  // 4. Cached `openark mod check --api` (prime once, then time cached run)
  await timedSpawn([process.execPath, path.join(root, "tools/mod.ts"), "check", "--api", "--json"]);
  const apiWarm = await timedSpawn([process.execPath, path.join(root, "tools/mod.ts"), "check", "--api", "--json"]);
  rows.push(evaluateBudget("mod-api-warm", apiWarm.ms, LOOP_BUDGETS_MS.modApiWarm, apiWarm.code === 0, apiWarm.code === 0 ? "static PDB API check" : `exit ${apiWarm.code}`));

  return { ok: rows.every((r) => r.ok), rows, totalMs: Math.round(performance.now() - t0) };
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const json = wantsJson(args);
  const dryRun = args.includes("--dry-run");
  const report = await runLoopBudget({ dryRun });
  if (json) {
    console.log(JSON.stringify(report, null, 2));
  } else {
    for (const r of report.rows) {
      const tag = r.ok ? "ok  " : "FAIL";
      console.log(`${tag} ${r.id.padEnd(26)} ${String(r.ms).padStart(5)} ms / ${String(r.budgetMs).padStart(5)} ms  ${r.note}`);
    }
    console.log(`loop-budget: ${report.ok ? "PASS" : "FAIL"} (${report.rows.filter((r) => r.ok).length}/${report.rows.length} within budget, total ${report.totalMs} ms)`);
  }
  process.exit(report.ok ? 0 : 1);
}

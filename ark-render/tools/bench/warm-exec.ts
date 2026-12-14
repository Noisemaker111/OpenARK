#!/usr/bin/env bun
// FIFO-queued runner for sending bench scripts to one shared PC warm client (`Step::Serve`) without cold-booting ARK.
/**
 *   bun tools/bench/warm-exec.ts <script-file|-> [options]
 *     --admin-password <pw>       substitute `{admin-password}` in the script (like run.ts)
 *     --connect <host:port?Pwd>   only prepend `join <url>` if warm client isn't already on that host:port
 *     --allow-quit                keep trailing `quit` lines (default strips `quit` so the shared client stays up)
 *     --wait                      wait for a starting warm client to become ready instead of failing immediately
 *     --max-secs <secs>           refuse scripts estimated longer than this (default 60; 0 disables)
 *     --quiet-after <secs>        liveness timeout with zero diag events (default 60)
 *     --cancel                    signal the active warm-client script to abort immediately (`ark-bench-cancel`)
 *     --out <dir>                 save events.jsonl / results here (default target/bench/<stamp>-<name>/warm)
 */
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import {
  acquireFifoLock,
  BENCH_FILES,
  readPcWarmReady,
  waitBenchResponse,
  waitPcWarmReady,
  writeBenchRequest,
} from "../lib/bench-ipc.ts";
import { arkWin64Dir } from "../lib/env.ts";
import { REPO, TARGET_DIR } from "../lib/ssh.ts";

/** Fps/frame-time fields a `result` row carries when the script measures frames. */
export const FPS_RESULT_FIELDS = ["fps_median", "ms_p95", "ms_p99", "game_ms", "render_ms", "gpu_ms"];

/** True when a result line reports fps/frame-time numbers (a `measure` row). */
export function resultHasFpsNumbers(line: string): boolean {
  return FPS_RESULT_FIELDS.some((f) => new RegExp(`(^| )${f}=`).test(line));
}

export function hostPortOf(connect: string): string {
  return connect.trim().split("?")[0].toLowerCase();
}

export function sameHostPort(a: string | undefined, b: string | undefined): boolean {
  if (!a || !b) return false;
  return hostPortOf(a) === hostPortOf(b);
}

export interface PrepOptions {
  adminPassword?: string;
  connect?: string;
  currentTarget?: string;
  allowQuit?: boolean;
}

export interface ScriptEstimate {
  totalSecs: number;
  breakdown: Array<{ line: string; secs: number }>;
}

/** Estimates scripted runtime in seconds before sending to the warm client, catching accidental multi-minute runs upfront. */
export function estimateScriptSeconds(body: string): ScriptEstimate {
  let totalSecs = 0;
  const breakdown: Array<{ line: string; secs: number }> = [];
  for (const raw of body.split(/\r?\n/)) {
    const line = raw.split("#")[0].trim();
    if (!line) continue;
    const parts = line.split(/\s+/);
    const cmd = parts[0].toLowerCase();
    let secs = 0;
    if (cmd === "wait") {
      secs = Math.max(0, Number(parts[1]) || 0);
    } else if (cmd === "measure") {
      secs = Math.max(0, Number(parts[2]) || 0);
    } else if (cmd === "fight") {
      secs = Math.max(0, Number(parts[1]) || 0);
    } else if (cmd === "attack") {
      const count = Math.max(0, Number(parts[1]) || 0);
      const hold = Math.max(0, Number(parts[3]) || 0.15);
      secs = count * (hold + 0.65);
    } else if (cmd === "shoot-reload") {
      const count = Math.max(0, Number(parts[1]) || 0);
      const hold = Math.max(0, Number(parts[3]) || 0.08);
      const delay = Math.max(0, Number(parts[4]) || 0);
      secs = count * (hold + delay + 0.55);
    }
    if (secs > 0) {
      totalSecs += secs;
      breakdown.push({ line, secs });
    }
  }
  return { totalSecs, breakdown };
}

export function prepareWarmScript(raw: string, opts: PrepOptions = {}): { body: string; switchedTarget: boolean; strippedQuit: boolean } {
  let text = raw.replace(/\r\n/g, "\n");
  if (text.includes("{admin-password}")) {
    if (!opts.adminPassword) throw new Error("script uses {admin-password}; pass --admin-password <pw>");
    text = text.replaceAll("{admin-password}", opts.adminPassword);
  }
  let strippedQuit = false;
  const lines = text.split("\n").filter((line) => {
    if (!opts.allowQuit && line.trim().toLowerCase() === "quit") {
      strippedQuit = true;
      return false;
    }
    return true;
  });
  let switchedTarget = false;
  if (opts.connect && !sameHostPort(opts.connect, opts.currentTarget)) {
    lines.unshift(`join ${opts.connect}`);
    switchedTarget = true;
  }
  return { body: lines.join("\n").trimEnd() + "\n", switchedTarget, strippedQuit };
}

if (import.meta.main) {
  const pcBin = arkWin64Dir();
  const statusPath = join(pcBin, BENCH_FILES.status);
  const targetPath = join(pcBin, BENCH_FILES.target);
  const cancelPath = join(pcBin, BENCH_FILES.cancel);
  const diagPath = join(pcBin, BENCH_FILES.diag);
  const resultsTxt = join(pcBin, BENCH_FILES.resultsTxt);

  const args = process.argv.slice(2);
  if (args.length === 0 || args.includes("--help") || args.includes("-h")) {
    const head = readFileSync(import.meta.path, "utf8").split("*/")[0];
    console.log(head.split("\n").filter((l) => l.startsWith(" *")).map((l) => l.slice(3)).join("\n"));
    process.exit(args.length === 0 ? 1 : 0);
  }

  const VALUED = ["--quiet-after", "--max-secs", "--admin-password", "--connect", "--out"];
  const opt = (n: string, d = "") => {
    const i = args.indexOf(n);
    return i >= 0 && i + 1 < args.length ? args[i + 1] : d;
  };
  const flag = (n: string) => args.includes(n);
  if (flag("--cancel")) {
    writeFileSync(cancelPath, `${Date.now()}\n`);
    console.log(`[warm-exec] wrote cancel signal (${cancelPath})`);
    process.exit(0);
  }
  const positional = args.filter((a, i) => !a.startsWith("--") && !VALUED.includes(args[i - 1]));
  const scriptArg = positional[0];
  if (!scriptArg) {
    console.error("Usage: bun tools/bench/warm-exec.ts <script-file|-> [--admin-password <pw>] [--connect <url>] [--wait] [--max-secs 60]");
    process.exit(1);
  }

  const quietAfter = Number(opt("--quiet-after", "60")) || 60;
  const maxSecsRaw = opt("--max-secs", "60");
  const maxSecs = maxSecsRaw === "0" ? 0 : Number(maxSecsRaw) || 60;
  const adminPassword = opt("--admin-password");
  const connect = opt("--connect");
  const allowQuit = flag("--allow-quit");
  const waitReady = flag("--wait");
  const rawBody = scriptArg === "-" ? readFileSync(0, "utf8") : readFileSync(resolve(scriptArg), "utf8");
  const scriptName = scriptArg === "-" ? "stdin" : basename(scriptArg, ".txt");

  const est = estimateScriptSeconds(rawBody);
  if (maxSecs > 0 && est.totalSecs > maxSecs) {
    const top = [...est.breakdown]
      .sort((a, b) => b.secs - a.secs)
      .slice(0, 4)
      .map((b) => `  ${b.secs.toFixed(1)}s  ${b.line}`)
      .join("\n");
    console.error(
      `[warm-exec] refused: script estimated ${est.totalSecs.toFixed(1)}s > ${maxSecs}s budget.\n` +
        `Shorten the script (or prove the logic in fast unit tests first) before running live, or pass --max-secs <n>.\n${top}`,
    );
    process.exit(2);
  }

  const startedAt = Date.now();
  const unlock = acquireFifoLock(pcBin, "ark-bench-exec", { wait: true, label: "warm-exec" });
  const queueMs = Date.now() - startedAt;
  const onSigInt = () => {
    try {
      writeFileSync(cancelPath, `${Date.now()}\n`);
    } catch {}
    unlock();
    process.exit(130);
  };
  process.on("SIGINT", onSigInt);
  try {
    const readyT0 = Date.now();
    let st0 = readPcWarmReady(pcBin);
    if (!st0 && waitReady) {
      console.log("[warm-exec] waiting for warm PC client to reach serving + in_body...");
      st0 = await waitPcWarmReady(pcBin, { timeoutMs: 300_000 });
    }
    if (!st0) {
      const detail = existsSync(statusPath) ? readFileSync(statusPath, "utf8").trim() : "missing ark-bench-status.json";
      console.error(`[warm-exec] warm client not ready (${detail}). Start one once with: bun tools/vps.ts warm up --pc --testmap <name>`);
      process.exit(1);
    }

    let currentTarget: string | undefined;
    if (existsSync(targetPath)) {
      try {
        const t = JSON.parse(readFileSync(targetPath, "utf8"));
        currentTarget = t.host_port || t.connect;
      } catch {}
    }

    const prep = prepareWarmScript(rawBody, { adminPassword, connect: connect || undefined, currentTarget, allowQuit });
    if (prep.strippedQuit) console.log("[warm-exec] stripped trailing quit so the shared warm client stays up");
    if (prep.switchedTarget) console.log(`[warm-exec] switching warm client to ${hostPortOf(connect)} (in-process, no exe restart)`);

    const stamp = new Date().toISOString().replace(/[:T]/g, "-").slice(0, 17).replace(/-(\d\d)-(\d\d)$/, "-$1$2");
    const outRoot = opt("--out") ? resolve(opt("--out")) : join(TARGET_DIR, "bench", `${stamp}-${scriptName}`);
    const outDir = join(outRoot, "warm");
    mkdirSync(outDir, { recursive: true });

    const readyMs = Date.now() - readyT0;
    const execT0 = Date.now();
    const diagOffset = existsSync(diagPath) ? statSync(diagPath).size : 0;
    const resTxtOffset = existsSync(resultsTxt) ? statSync(resultsTxt).size : 0;
    const id = `exec-${process.pid}-${Date.now()}`;
    writeBenchRequest(pcBin, id, prep.body, { clearCancel: true, clearRes: true });
    console.log(
      `[warm-exec] sent ${id} (${prep.body.trim().split("\n").length} lines, est=${est.totalSecs.toFixed(1)}s, queue=${(queueMs / 1000).toFixed(2)}s)`,
    );

    const capturedEvents: string[] = [];
    const interesting = new Set([
      "bench",
      "weapon_state",
      "weapon_stuck",
      "weapon_stuck_recovered",
      "weapon_stuck_timeout",
      "shoot_reload_round",
      "shoot_reload_result",
      "attack_round",
      "attack_result",
      "failed",
      "net_failure",
      "travel_failure",
    ]);

    let lastProgressAt = 0;
    let lastProgressKey = "";
    const outcome = await waitBenchResponse(pcBin, id, {
      quietAfterS: quietAfter,
      initialDiagOffset: diagOffset,
      onDiagLine: (line) => {
        capturedEvents.push(line);
        try {
          const ev = JSON.parse(line);
          if (interesting.has(ev.kind)) console.log(`[${ev.kind}] ${ev.msg ?? ""}`);
        } catch {}
      },
      onStatus: (st) => {
        if (st.busy && st.req_id === id && typeof st.est_remaining_s === "number") {
          const key = `${st.step_label}:${st.steps_left}`;
          if (key !== lastProgressKey || Date.now() - lastProgressAt >= 5000) {
            lastProgressKey = key;
            lastProgressAt = Date.now();
            process.stdout.write(
              `[warm-exec] step=${st.step_label} left=${st.steps_left} elapsed=${st.elapsed_s}s eta=${st.est_remaining_s}s\n`,
            );
          }
        }
      },
    });

    if (!outcome.ok) {
      console.error(`[warm-exec] ${outcome.error}`);
      process.exit(1);
    }

    const res = outcome.res;
    if (existsSync(resultsTxt)) {
      const fresh = readFileSync(resultsTxt).subarray(resTxtOffset).toString("utf8");
      const fpsRows = fresh.split("\n").filter((l) => l.startsWith("result ") && resultHasFpsNumbers(l));
      if (fpsRows.length) {
        console.log(`[warm-exec] fps/frame-time withheld: the warm client is a capped agent launch (30 fps default, Stage 70); rerun with --perf/--fps max to measure performance`);
        process.exit(1);
      }
    }
    if (prep.switchedTarget && res.ok) {
      writeFileSync(
        targetPath,
        JSON.stringify({ connect, host_port: hostPortOf(connect), updated_unix: Math.floor(Date.now() / 1000) }),
      );
    }
    writeFileSync(join(outDir, "events.jsonl"), capturedEvents.join("\n") + (capturedEvents.length ? "\n" : ""));
    if (existsSync(resultsTxt)) {
      const newBytes = readFileSync(resultsTxt).subarray(resTxtOffset).toString("utf8").trim();
      if (newBytes) {
        writeFileSync(join(outDir, BENCH_FILES.resultsTxt), newBytes + "\n");
        for (const l of newBytes.split("\n")) if (l.startsWith("result ")) console.log(l);
      }
    }
    const execMs = Date.now() - execT0;
    const totalMs = Date.now() - startedAt;
    const timing = { est_secs: Number(est.totalSecs.toFixed(1)), queue_ms: queueMs, ready_ms: readyMs, exec_ms: execMs, total_ms: totalMs };
    writeFileSync(join(outDir, "summary.json"), JSON.stringify({ renderer: "warm", timing, ...res }, null, 2));
    console.log(
      `[warm-exec] done ok=${res.ok} exec=${(execMs / 1000).toFixed(2)}s est=${est.totalSecs.toFixed(1)}s queue=${(queueMs / 1000).toFixed(2)}s total=${(totalMs / 1000).toFixed(2)}s ticks=${res.ticks}${res.error ? ` error=${res.error}` : ""}`,
    );
    console.log(`results: ${outRoot}`);
    process.exit(res.ok ? 0 : 1);
  } finally {
    process.off("SIGINT", onSigInt);
    unlock();
  }
}

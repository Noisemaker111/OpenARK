#!/usr/bin/env bun
// FIFO-queued runner for sending bench scripts to one shared PC warm client (`Step::Serve`) without cold-booting ARK.
/**
 * Send any bench script (fight.txt, crossbow-reload.txt, ad-hoc checks) to the active PC
 * warm client (`Step::Serve`), queueing in FIFO arrival order so multiple threads share one
 * live ARK process with zero cold-boot overhead.
 *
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
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, unlinkSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";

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

/**
 * Prepares a bench script for warm execution:
 * - substitutes `{admin-password}` (throwing if needed and missing)
 * - strips standalone `quit` lines unless `allowQuit` (so shared warm client stays alive)
 * - prepends `join <connect>` only when switching to a different server than `currentTarget`
 */
export interface ScriptEstimate {
  totalSecs: number;
  breakdown: Array<{ line: string; secs: number }>;
}

/**
 * Estimates scripted runtime in seconds BEFORE sending a script to the warm client, so
 * accidental multi-minute loops are caught in 0 ms instead of burning minutes in-game.
 */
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

function isPidAlive(pid: number): boolean {
  if (!pid || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

/** Acquires a FIFO lock (`<dir>/ark-bench-exec.lock` + `.queue`) so concurrent warm-exec calls serialize cleanly. */
function acquireExecLock(binDir: string): () => void {
  const lockPath = join(binDir, "ark-bench-exec.lock");
  const queueDir = join(binDir, "ark-bench-exec.queue");
  mkdirSync(queueDir, { recursive: true });
  const ticket = `${String(Date.now()).padStart(15, "0")}-${process.pid}`;
  writeFileSync(join(queueDir, ticket), "");
  const dropTicket = () => rmSync(join(queueDir, ticket), { force: true });
  process.on("exit", dropTicket);

  const firstAhead = () =>
    readdirSync(queueDir)
      .sort()
      .find((n) => {
        if (n >= ticket) return false;
        const p = Number(n.split("-")[1]);
        if (isPidAlive(p)) return true;
        rmSync(join(queueDir, n), { force: true });
        return false;
      });

  for (;;) {
    const ahead = firstAhead();
    let holder = ahead ? Number(ahead.split("-")[1]) : 0;
    if (!ahead) {
      try {
        writeFileSync(lockPath, String(process.pid), { flag: "wx" });
        break;
      } catch {
        try {
          holder = Number(readFileSync(lockPath, "utf8").trim()) || 0;
        } catch {
          Bun.sleepSync(50);
          continue;
        }
        if (!holder || !isPidAlive(holder)) {
          rmSync(lockPath, { force: true });
          continue;
        }
      }
    }
    console.log(`[warm-exec] queued behind warm-exec pid ${holder} (zero cold boot)...`);
    spawnSync("watch-run", ["wait", "--pid", String(holder), "--stall", "0", "--no-crash-check", "--quiet"], { stdio: "ignore", shell: true });
  }
  dropTicket();
  const unlock = () => {
    try {
      if (readFileSync(lockPath, "utf8").trim() === String(process.pid)) unlinkSync(lockPath);
    } catch {}
  };
  process.on("exit", unlock);
  return unlock;
}

if (import.meta.main) {
  const ARK_DIR = process.env.ARK_DIR || "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK";
  const PC_BIN = join(ARK_DIR, "ShooterGame", "Binaries", "Win64");
  const REPO = resolve(import.meta.dir, "..", "..");
  const STATUS_PATH = join(PC_BIN, "ark-bench-status.json");
  const TARGET_PATH = join(PC_BIN, "ark-bench-target.json");
  const REQ_PATH = join(PC_BIN, "ark-bench-req.txt");
  const RES_PATH = join(PC_BIN, "ark-bench-res.json");
  const CANCEL_PATH = join(PC_BIN, "ark-bench-cancel");
  const DIAG_PATH = join(PC_BIN, "ark-render-diag.jsonl");
  const RESULTS_TXT = join(PC_BIN, "ark-bench-results.txt");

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
    writeFileSync(CANCEL_PATH, `${Date.now()}\n`);
    console.log(`[warm-exec] wrote cancel signal (${CANCEL_PATH})`);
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
  const unlock = acquireExecLock(PC_BIN);
  const queueMs = Date.now() - startedAt;
  const onSigInt = () => {
    try {
      writeFileSync(CANCEL_PATH, `${Date.now()}\n`);
    } catch {}
    unlock();
    process.exit(130);
  };
  process.on("SIGINT", onSigInt);
  try {
    const readyT0 = Date.now();
    const readReadyStatus = () => {
      if (!existsSync(STATUS_PATH)) return null;
      try {
        const st = JSON.parse(readFileSync(STATUS_PATH, "utf8"));
        const age = Math.floor(Date.now() / 1000) - (st.unix_s || 0);
        if (st.serving && st.connected && st.in_body && age <= 20) return st;
      } catch {}
      return null;
    };

    let st0 = readReadyStatus();
    if (!st0 && waitReady) {
      console.log("[warm-exec] waiting for warm PC client to reach serving + in_body...");
      const waitDeadline = Date.now() + 300_000;
      while (!st0 && Date.now() < waitDeadline) {
        Bun.sleepSync(250);
        st0 = readReadyStatus();
      }
    }
    if (!st0) {
      const detail = existsSync(STATUS_PATH) ? readFileSync(STATUS_PATH, "utf8").trim() : "missing ark-bench-status.json";
      console.error(`[warm-exec] warm client not ready (${detail}). Start one once with: bun tools/vps.ts warm up --pc --testmap <name>`);
      process.exit(1);
    }

    let currentTarget: string | undefined;
    if (existsSync(TARGET_PATH)) {
      try {
        const t = JSON.parse(readFileSync(TARGET_PATH, "utf8"));
        currentTarget = t.host_port || t.connect;
      } catch {}
    }

    const prep = prepareWarmScript(rawBody, { adminPassword, connect: connect || undefined, currentTarget, allowQuit });
    if (prep.strippedQuit) console.log("[warm-exec] stripped trailing quit so the shared warm client stays up");
    if (prep.switchedTarget) console.log(`[warm-exec] switching warm client to ${hostPortOf(connect)} (in-process, no exe restart)`);

    const stamp = new Date().toISOString().replace(/[:T]/g, "-").slice(0, 17).replace(/-(\d\d)-(\d\d)$/, "-$1$2");
    const outRoot = opt("--out") ? resolve(opt("--out")) : join(REPO, "target", "bench", `${stamp}-${scriptName}`);
    const outDir = join(outRoot, "warm");
    mkdirSync(outDir, { recursive: true });

    const readyMs = Date.now() - readyT0;
    const execT0 = Date.now();
    rmSync(CANCEL_PATH, { force: true });
    let diagOffset = existsSync(DIAG_PATH) ? statSync(DIAG_PATH).size : 0;
    const resTxtOffset = existsSync(RESULTS_TXT) ? statSync(RESULTS_TXT).size : 0;
    const id = `exec-${process.pid}-${Date.now()}`;
    const tmp = `${REQ_PATH}.tmp`;
    writeFileSync(tmp, `#id=${id}\n${prep.body}`);
    renameSync(tmp, REQ_PATH);
    console.log(
      `[warm-exec] sent ${id} (${prep.body.trim().split("\n").length} lines, est=${est.totalSecs.toFixed(1)}s, queue=${(queueMs / 1000).toFixed(2)}s)`,
    );

    const capturedEvents: string[] = [];
    let lastEventAt = Date.now();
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

    function drainDiag() {
      if (!existsSync(DIAG_PATH)) return;
      const size = statSync(DIAG_PATH).size;
      if (size <= diagOffset) return;
      const buf = readFileSync(DIAG_PATH);
      const chunk = buf.subarray(diagOffset, size).toString("utf8");
      diagOffset = size;
      for (const line of chunk.split("\n")) {
        const t = line.trim();
        if (!t) continue;
        capturedEvents.push(t);
        lastEventAt = Date.now();
        try {
          const ev = JSON.parse(t);
          if (interesting.has(ev.kind)) {
            console.log(`[${ev.kind}] ${ev.msg ?? ""}`);
          }
        } catch {}
      }
    }

    let lastProgressAt = 0;
    let lastProgressKey = "";
    while (true) {
      drainDiag();
      if (existsSync(RES_PATH)) {
        try {
          const res = JSON.parse(readFileSync(RES_PATH, "utf8"));
          if (res.id === id) {
            drainDiag();
            if (prep.switchedTarget && res.ok) {
              writeFileSync(
                TARGET_PATH,
                JSON.stringify({ connect, host_port: hostPortOf(connect), updated_unix: Math.floor(Date.now() / 1000) }),
              );
            }
            writeFileSync(join(outDir, "events.jsonl"), capturedEvents.join("\n") + (capturedEvents.length ? "\n" : ""));
            if (existsSync(RESULTS_TXT)) {
              const newBytes = readFileSync(RESULTS_TXT).subarray(resTxtOffset).toString("utf8").trim();
              if (newBytes) {
                writeFileSync(join(outDir, "ark-bench-results.txt"), newBytes + "\n");
                for (const l of newBytes.split("\n")) if (l.startsWith("result ")) console.log(l);
              }
            }
            const execMs = Date.now() - execT0;
            const totalMs = Date.now() - startedAt;
            const timing = { est_secs: Number(est.totalSecs.toFixed(1)), queue_ms: queueMs, ready_ms: readyMs, exec_ms: execMs, total_ms: totalMs };
            writeFileSync(join(outDir, "summary.json"), JSON.stringify({ renderer: "warm", id, timing, ...res }, null, 2));
            console.log(
              `[warm-exec] done ok=${res.ok} exec=${(execMs / 1000).toFixed(2)}s est=${est.totalSecs.toFixed(1)}s queue=${(queueMs / 1000).toFixed(2)}s total=${(totalMs / 1000).toFixed(2)}s ticks=${res.ticks}${res.error ? ` error=${res.error}` : ""}`,
            );
            console.log(`results: ${outRoot}`);
            process.exit(res.ok ? 0 : 1);
          }
        } catch {}
      }
      if (existsSync(STATUS_PATH)) {
        try {
          const st = JSON.parse(readFileSync(STATUS_PATH, "utf8"));
          const age = Math.floor(Date.now() / 1000) - (st.unix_s || 0);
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
          if (age > 25 && Date.now() - lastEventAt > 25_000) {
            console.error(`[warm-exec] warm client stopped updating status (age ${age}s)`);
            process.exit(1);
          }
        } catch {}
      }
      if (Date.now() - lastEventAt > quietAfter * 1000) {
        console.error(`[warm-exec] no diag events for ${quietAfter}s`);
        process.exit(1);
      }
      Bun.sleepSync(50);
    }
  } finally {
    process.off("SIGINT", onSigInt);
    unlock();
  }
}

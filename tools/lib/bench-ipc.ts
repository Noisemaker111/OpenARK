// Typed client for ark-bench-{status,req,res,cancel,target}, warm metadata, event-driven directory waits, and FIFO queue locks.
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, unlinkSync, watch, writeFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { WINCLIENT_TS } from "./env.ts";
import { shQuote, sshRun } from "./ssh.ts";

export const BENCH_FILES = {
  status: "ark-bench-status.json",
  target: "ark-bench-target.json",
  req: "ark-bench-req.txt",
  res: "ark-bench-res.json",
  cancel: "ark-bench-cancel",
  diag: "ark-render-diag.jsonl",
  serverDiag: "ark-render-server-diag.jsonl",
  resultsTxt: "ark-bench-results.txt",
  script: "ark-bench.txt",
} as const;

/** Output logs, diagnostics, and reports copied out of Win64 after each bench run. */
export const BENCH_REPORT_FILES = [
  BENCH_FILES.resultsTxt,
  "ark-render.log",
  "ark-render-server.log",
  "ark-render-profile.txt",
  BENCH_FILES.diag,
  BENCH_FILES.serverDiag,
  "ark-session-report.txt",
  "ark-session-report.json",
] as const;

/** Everything the DLL or bench runner leaves next to ShooterGame.exe; removed before and after runs. */
export const BENCH_ARTIFACTS = [
  "d3d11.dll",
  BENCH_FILES.script,
  BENCH_FILES.status,
  BENCH_FILES.target,
  BENCH_FILES.req,
  BENCH_FILES.res,
  ...BENCH_REPORT_FILES,
  "ark-join-now.txt",
] as const;

export interface BenchStatus {
  serving?: boolean;
  connected?: boolean;
  in_body?: boolean;
  busy?: boolean;
  req_id?: string;
  map?: string;
  ticks?: number;
  unix_s?: number;
  step_label?: string;
  steps_left?: number;
  elapsed_s?: number;
  est_remaining_s?: number;
}

export interface BenchResponse {
  id: string;
  ok: boolean;
  connected?: boolean;
  in_body?: boolean;
  map?: string;
  ticks?: number;
  error?: string;
  [key: string]: unknown;
}

export interface WarmStatusResponse {
  active: boolean;
  unit?: string;
  win64?: string;
  testmap?: string;
  status?: BenchStatus | null;
}

export function isPidAlive(pid: number): boolean {
  if (!pid || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

export function readPcWarmStatus(binDir: string, maxAgeS = 20): BenchStatus | null {
  const statusPath = join(binDir, BENCH_FILES.status);
  if (!existsSync(statusPath)) return null;
  try {
    const st = JSON.parse(readFileSync(statusPath, "utf8")) as BenchStatus;
    const age = Math.floor(Date.now() / 1000) - (st.unix_s || 0);
    if (st.serving && age <= maxAgeS) return st;
  } catch {}
  return null;
}

export function readPcWarmReady(binDir: string, maxAgeS = 20): BenchStatus | null {
  const st = readPcWarmStatus(binDir, maxAgeS);
  return st && st.connected && st.in_body ? st : null;
}

/** Atomically writes `#id=<id>\n<body>` to `ark-bench-req.txt` (clearing any stale response/cancel first). */
export function writeBenchRequest(binDir: string, id: string, body: string, opts?: { clearCancel?: boolean; clearRes?: boolean }) {
  if (opts?.clearCancel) rmSync(join(binDir, BENCH_FILES.cancel), { force: true });
  if (opts?.clearRes) rmSync(join(binDir, BENCH_FILES.res), { force: true });
  const req = join(binDir, BENCH_FILES.req);
  const tmp = `${req}.tmp`;
  writeFileSync(tmp, `#id=${id}\n${body}`);
  renameSync(tmp, req);
}

export function requestPcWarmQuit(binDir: string): boolean {
  try {
    writeBenchRequest(binDir, "shutdown", "quit\n");
    return true;
  } catch {
    return false;
  }
}

/**
 * Watches `binDir` via OS filesystem notifications until `ark-bench-status.json` reports
 * `serving && connected && in_body` (age <= 20 s). Optionally tees `logPath` as it grows.
 */
export async function waitPcWarmReady(
  binDir: string,
  opts: { timeoutMs?: number; logPath?: string; onLog?: (chunk: string) => void } = {},
): Promise<BenchStatus | null> {
  const timeoutMs = opts.timeoutMs ?? 900_000;
  let lastLogSize = 0;
  const drainLog = () => {
    if (!opts.logPath || !opts.onLog || !existsSync(opts.logPath)) return;
    try {
      const txt = readFileSync(opts.logPath, "utf8");
      if (txt.length > lastLogSize) {
        opts.onLog(txt.slice(lastLogSize));
        lastLogSize = txt.length;
      }
    } catch {}
  };

  drainLog();
  const already = readPcWarmReady(binDir);
  if (already) return already;

  return await new Promise<BenchStatus | null>((resolveWait) => {
    let done = false;
    const watchers: ReturnType<typeof watch>[] = [];
    const finish = (st: BenchStatus | null) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      for (const w of watchers) {
        try {
          w.close();
        } catch {}
      }
      resolveWait(st);
    };
    const check = () => {
      drainLog();
      const st = readPcWarmReady(binDir);
      if (st) finish(st);
    };

    watchers.push(
      watch(binDir, (_, file) => {
        if (!file || file === BENCH_FILES.status) check();
      }),
    );
    if (opts.logPath) {
      const logDir = dirname(opts.logPath);
      const logName = basename(opts.logPath);
      if (existsSync(logDir) && logDir !== binDir) {
        watchers.push(
          watch(logDir, (_, file) => {
            if (!file || file === logName) drainLog();
          }),
        );
      }
    }
    const timer = setTimeout(() => finish(null), timeoutMs);
    check();
  });
}

/** Sends a zero-op ping to an active PC warm client and awaits `ark-bench-res.json` via `fs.watch`. */
export async function pingPcWarmClient(
  binDir: string,
  timeoutMs = 5000,
): Promise<{ ok: boolean; ms: number; note: string } | null> {
  if (!readPcWarmStatus(binDir)) return null;
  const t0 = performance.now();
  const id = `prove-${process.pid}-${Date.now()}`;
  const resPath = join(binDir, BENCH_FILES.res);

  const readMatch = (): BenchResponse | null => {
    if (!existsSync(resPath)) return null;
    try {
      const res = JSON.parse(readFileSync(resPath, "utf8")) as BenchResponse;
      if (res.id === id) return res;
    } catch {}
    return null;
  };

  const result = await new Promise<BenchResponse | null>((resolveWait) => {
    let settled = false;
    const finish = (res: BenchResponse | null) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try {
        watcher.close();
      } catch {}
      resolveWait(res);
    };
    const watcher = watch(binDir, (_, file) => {
      if (!file || file === BENCH_FILES.res) {
        const hit = readMatch();
        if (hit) finish(hit);
      }
    });
    const timer = setTimeout(() => finish(null), timeoutMs);
    writeBenchRequest(binDir, id, "", { clearRes: true });
    const immediate = readMatch();
    if (immediate) finish(immediate);
  });

  const ms = Math.round(performance.now() - t0);
  if (!result) return { ok: false, ms, note: `PC warm client did not answer ping within ${(timeoutMs / 1000).toFixed(0)} s` };
  const ok = Boolean(result.ok && result.connected && result.in_body);
  return {
    ok,
    ms,
    note: `PC warm client map=${result.map} connected=${result.connected} in_body=${result.in_body} tick=${result.ticks} (${ms}ms)`,
  };
}

/**
 * Watches `binDir` for `ark-bench-res.json` matching `id` while streaming new lines from
 * `ark-render-diag.jsonl` and enforcing silence/stale-status deadlines via OS `fs.watch`.
 */
export async function waitBenchResponse(
  binDir: string,
  id: string,
  opts: {
    quietAfterS: number;
    initialDiagOffset: number;
    onDiagLine?: (rawLine: string) => void;
    onStatus?: (st: BenchStatus) => void;
  },
): Promise<{ ok: true; res: BenchResponse } | { ok: false; error: string }> {
  const diagPath = join(binDir, BENCH_FILES.diag);
  const resPath = join(binDir, BENCH_FILES.res);
  const statusPath = join(binDir, BENCH_FILES.status);

  let diagOffset = opts.initialDiagOffset;
  let lastEventAt = Date.now();

  const drainDiag = () => {
    if (!existsSync(diagPath)) return;
    try {
      const size = statSync(diagPath).size;
      if (size <= diagOffset) return;
      const chunk = readFileSync(diagPath).subarray(diagOffset, size).toString("utf8");
      diagOffset = size;
      for (const line of chunk.split("\n")) {
        const t = line.trim();
        if (!t) continue;
        lastEventAt = Date.now();
        opts.onDiagLine?.(t);
      }
    } catch {}
  };

  return await new Promise((resolveWait) => {
    let settled = false;
    let silenceTimer: ReturnType<typeof setTimeout> | null = null;

    const finish = (outcome: { ok: true; res: BenchResponse } | { ok: false; error: string }) => {
      if (settled) return;
      settled = true;
      if (silenceTimer) clearTimeout(silenceTimer);
      try {
        watcher.close();
      } catch {}
      resolveWait(outcome);
    };

    const armSilenceTimer = () => {
      if (silenceTimer) clearTimeout(silenceTimer);
      const waitMs = Math.max(500, Math.min(opts.quietAfterS * 1000, 25_000));
      silenceTimer = setTimeout(() => {
        checkAll();
        if (settled) return;
        const quietMs = Date.now() - lastEventAt;
        if (existsSync(statusPath)) {
          try {
            const st = JSON.parse(readFileSync(statusPath, "utf8")) as BenchStatus;
            const age = Math.floor(Date.now() / 1000) - (st.unix_s || 0);
            if (age > 25 && quietMs > 25_000) {
              finish({ ok: false, error: `warm client stopped updating status (age ${age}s)` });
              return;
            }
          } catch {}
        }
        if (quietMs >= opts.quietAfterS * 1000) {
          finish({ ok: false, error: `no diag events for ${opts.quietAfterS}s` });
          return;
        }
        armSilenceTimer();
      }, waitMs);
    };

    const checkAll = () => {
      if (settled) return;
      drainDiag();
      if (existsSync(resPath)) {
        try {
          const res = JSON.parse(readFileSync(resPath, "utf8")) as BenchResponse;
          if (res.id === id) {
            drainDiag();
            finish({ ok: true, res });
            return;
          }
        } catch {}
      }
      if (existsSync(statusPath) && opts.onStatus) {
        try {
          opts.onStatus(JSON.parse(readFileSync(statusPath, "utf8")) as BenchStatus);
        } catch {}
      }
    };

    const watcher = watch(binDir, (_, file) => {
      if (!file || file === BENCH_FILES.res || file === BENCH_FILES.diag || file === BENCH_FILES.status) {
        checkAll();
        if (!settled) armSilenceTimer();
      }
    });

    armSilenceTimer();
    checkAll();
  });
}

/**
 * Acquires a FIFO lock (`<binDir>/<name>.lock` + `<name>.queue`) so concurrent runs
 * serialize in arrival order using `watch-run wait --pid` (zero sleep polling).
 */
export function acquireFifoLock(
  binDir: string,
  name: string,
  opts: { wait: boolean; label: string; onRefuse?: (holder: number) => never },
): () => void {
  const lockPath = join(binDir, `${name}.lock`);
  const queueDir = join(binDir, `${name}.queue`);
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
          // Lock file was removed mid-race by its departing owner; retry immediately.
          if (!existsSync(lockPath)) continue;
          holder = 0;
        }
        if (!holder || !isPidAlive(holder)) {
          try {
            rmSync(lockPath, { force: true });
          } catch {}
          continue;
        }
      }
    }
    if (!opts.wait) {
      dropTicket();
      if (opts.onRefuse) opts.onRefuse(holder);
      throw new Error(`another ${opts.label} (pid ${holder}) holds ${lockPath}`);
    }
    console.log(`[${opts.label}] queued behind pid ${holder}...`);
    spawnSync("watch-run", ["wait", "--pid", String(holder), "--stall", "0", "--no-crash-check", "--quiet"], {
      stdio: "ignore",
      shell: true,
    });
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

/** Queries a VPS Wine warm client's status via `winclient.ts warm-status` over the shared SSH mux. */
export async function queryVpsWarmStatus(tmName: string): Promise<WarmStatusResponse> {
  const ws = await sshRun(`bun ${shQuote(WINCLIENT_TS)} warm-status ${shQuote(tmName)} 2>/dev/null || true`, { capture: true });
  if (ws.status === 0 && String(ws.stdout).trim()) {
    try {
      return JSON.parse(String(ws.stdout).trim()) as WarmStatusResponse;
    } catch {}
  }
  return { active: false };
}

/**
 * Runs a bench script on a serving VPS Wine warm client and waits on `ark-bench-res.json`
 * via kernel inotify (`watch-run wait --log`), zero sleep polling.
 */
export async function runVpsWarmScript(
  vpsWin64: string,
  id: string,
  body: string,
  stallS = 180,
): Promise<{ status: number | null; note: string }> {
  const reqB64 = Buffer.from(`#id=${id}\n${body}`, "utf8").toString("base64");
  const cmd = [
    `W=${shQuote(vpsWin64)}`,
    `rm -f "$W/${BENCH_FILES.cancel}" "$W/${BENCH_FILES.res}"`,
    `printf '%s' ${shQuote(reqB64)} | base64 -d > "$W/${BENCH_FILES.req}.tmp"`,
    `mv "$W/${BENCH_FILES.req}.tmp" "$W/${BENCH_FILES.req}"`,
    `watch-run wait --log "$W/${BENCH_FILES.res}" --until ${shQuote(`"id":"${id}"`)} --stall ${stallS} --quiet`,
    `cat "$W/${BENCH_FILES.res}"`,
  ].join(" && ");
  const r = await sshRun(cmd, { capture: true });
  return { status: r.status, note: String(r.stdout || r.stderr).trim() };
}

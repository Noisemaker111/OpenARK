#!/usr/bin/env bun
// The PC smoke runner (Jon, Dec 21 22:22Z, ask 75): the 2 real-game checks (`client-join`, `server-reload`)
// run once per release candidate on Jon's own PC, ONLY when Jon is idle and not playing, and abort immediately
// if Jon comes back. Nothing steals mouse or keyboard, nothing changes Jon's ARK install, saves or settings,
// and nothing is left running. Never falls back to a separate ARK test host or the live game host.
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dir, "../..");

/** Minimum idle seconds before the PC smoke may start (5 min). */
export const MIN_IDLE_S = 300;
/** How often the running smoke re-checks presence to stop if Jon returns. */
export const PRESENCE_POLL_MS = 5_000;

export interface PresenceState {
  arkState: string;
  fg: string;
  inputIdleS: number;
  raw: string;
}

/** Parses `presence.cmd ark --exclude-path openark-accept` stdout into a typed state (null = unreadable -> fail-closed). */
export function parsePresence(out: string): PresenceState | null {
  const line = out.split(/\r?\n/).find((l) => /^ark\s+\S+/.test(l.trim()));
  if (!line) return null;
  const arkState = /^ark\s+(\S+)/.exec(line.trim())?.[1] ?? "";
  const fg = /\bfg=(\S+)/.exec(line)?.[1] ?? "unknown";
  const idleRaw = /\binput-idle=(\d+)s\b/.exec(line)?.[1];
  if (!arkState || idleRaw === undefined) return null;
  const inputIdleS = Number(idleRaw);
  if (!Number.isFinite(inputIdleS) || inputIdleS < 0) return null;
  return { arkState, fg, inputIdleS, raw: line.trim() };
}

/** Whether Jon's PC is idle enough to start the smoke. Fails closed if presence is unknown. */
export function canStartPcSmoke(p: PresenceState | null, minIdleS = MIN_IDLE_S): { ok: true } | { ok: false; why: string } {
  if (!p) return { ok: false, why: "presence could not be read; refusing to run on Jon's PC (fail-closed)" };
  if (p.fg.toLowerCase() === "ark" || ["active", "playing", "in-world", "busy"].includes(p.arkState.toLowerCase())) {
    return { ok: false, why: `Jon is playing ARK (ark=${p.arkState}, fg=${p.fg}); refusing to run PC smoke` };
  }
  if (p.inputIdleS < minIdleS) {
    return { ok: false, why: `Jon is active on this PC (input-idle=${p.inputIdleS}s < ${minIdleS}s); refusing to run PC smoke` };
  }
  return { ok: true };
}

/** Whether an already-running PC smoke must abort immediately because Jon came back. */
export function shouldAbortPcSmoke(p: PresenceState | null, prevIdleS: number): { abort: false } | { abort: true; why: string } {
  if (!p) return { abort: true, why: "presence check failed mid-run; stopping PC smoke to stay out of Jon's way" };
  if (p.fg.toLowerCase() === "ark" || ["active", "playing", "in-world", "busy"].includes(p.arkState.toLowerCase())) {
    return { abort: true, why: `Jon opened/focused ARK (ark=${p.arkState}, fg=${p.fg}); aborting PC smoke` };
  }
  if (p.inputIdleS < prevIdleS) {
    return { abort: true, why: `Jon returned to the PC (input-idle dropped ${prevIdleS}s -> ${p.inputIdleS}s); aborting PC smoke` };
  }
  return { abort: false };
}

export type LocalLinuxRuntime = { kind: "wsl"; detail: string } | { kind: "docker"; detail: string } | null;

/** Probes whether this Windows PC can run Linux `ShooterGameServer` + `.so` hot-swaps locally (WSL2 or Docker). */
export function detectLocalLinuxRuntime(): LocalLinuxRuntime {
  if (process.platform === "linux") return { kind: "wsl", detail: "native Linux host" };
  const wsl = spawnSync("wsl", ["--list", "--quiet"], { encoding: "buffer", timeout: 5_000 });
  if (wsl.status === 0) {
    // wsl.exe outputs UTF-16LE on Windows.
    const txt = Buffer.from(wsl.stdout ?? []).toString("utf16le").replace(/\0/g, "").trim();
    if (txt) return { kind: "wsl", detail: txt.split(/\r?\n/)[0]!.trim() };
  }
  const dk = spawnSync("docker", ["info", "--format", "{{.OSType}}"], { encoding: "utf8", timeout: 5_000 });
  if (dk.status === 0 && /linux/i.test(String(dk.stdout))) {
    return { kind: "docker", detail: "docker linux engine" };
  }
  return null;
}

export function readLocalPresence(): PresenceState | null {
  const r =
    process.platform === "win32"
      ? spawnSync("cmd", ["/c", "presence.cmd", "ark", "--exclude-path", "openark-accept"], { encoding: "utf8", timeout: 10_000 })
      : spawnSync("presence", ["ark", "--exclude-path", "openark-accept"], { encoding: "utf8", timeout: 10_000 });
  if (r.status !== 0) return null;
  return parsePresence(`${r.stdout ?? ""}\n${r.stderr ?? ""}`);
}

function captureDir(probeId: string): string {
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  const dir = join(root, "target", "bench", `${stamp}-pc-smoke-${probeId}`);
  mkdirSync(dir, { recursive: true });
  return dir;
}

/** Runs one real-game smoke probe on Jon's PC with idle gating, abort-on-return, and full cleanup. */
export async function pcSmokeStep(args: string[]): Promise<number> {
  const probeId = args.find((a, i) => !a.startsWith("--") && args[i - 1] !== "--min-idle-s") ?? "";
  if (probeId !== "client-join" && probeId !== "server-reload") {
    console.error("usage: openark ingame pc-smoke <client-join|server-reload> [--min-idle-s N] [--dry-run]");
    return 2;
  }
  const dryRun = args.includes("--dry-run");
  const mi = args.indexOf("--min-idle-s");
  const minIdleS = mi >= 0 ? Math.max(1, Number(args[mi + 1]) || MIN_IDLE_S) : MIN_IDLE_S;
  const out = captureDir(probeId);
  const logLines: string[] = [];
  const log = (s: string) => {
    logLines.push(s);
    console.log(s);
  };
  const writeLog = () => writeFileSync(join(out, "pc-smoke.txt"), `${logLines.join("\n")}\n`);

  const p0 = readLocalPresence();
  const start = canStartPcSmoke(p0, minIdleS);
  log(`[pc-smoke ${probeId}] host=local-pc presence=${p0?.raw ?? "unavailable"}`);
  if (!start.ok) {
    log(`[pc-smoke ${probeId}] REFUSED: ${start.why}`);
    writeLog();
    return 3;
  }

  if (probeId === "server-reload") {
    const rt = detectLocalLinuxRuntime();
    if (!rt) {
      log(`[pc-smoke server-reload] UNAVAILABLE: libarkfix.so and liblivemods.so require Linux ShooterGameServer, and this PC has neither WSL2 nor Docker installed.`);
      log(`[pc-smoke server-reload] Install WSL2 (with a local /srv/ark server copy) to run server-reload on this PC; refusing to fall back to a test host or the live game host.`);
      writeLog();
      return 1;
    }
    log(`[pc-smoke server-reload] local Linux runtime detected: ${rt.kind} (${rt.detail})`);
    if (dryRun) {
      log(`[pc-smoke server-reload] --dry-run: presence ok, runtime ok; nothing started`);
      writeLog();
      return 0;
    }
    // Note: once WSL2 + local Linux ShooterGameServer is provisioned at /srv/ark, run `ark reload-check` inside it and record into target/swap-log.jsonl.
    const check = spawnSync("wsl", ["-e", "test", "-x", "/srv/ark/server/ShooterGame/Binaries/Linux/ShooterGameServer"], { timeout: 10_000 });
    if (rt.kind !== "wsl" || check.status !== 0) {
      log(`[pc-smoke server-reload] UNAVAILABLE: local Linux runtime (${rt.kind}) has no /srv/ark/server/ShooterGame/Binaries/Linux/ShooterGameServer yet.`);
      writeLog();
      return 1;
    }
    log(`[pc-smoke server-reload] running ark reload-check on isolated WSL2 testmap ig-pc-smoke`);
    const rc = await runGuardedChild(
      "wsl",
      ["-e", "bash", "-lc", "/srv/ark/bin/ark reload-check ig-pc-smoke --bots 2 --json"],
      p0!.inputIdleS,
      () => {},
      log,
    );
    writeLog();
    return rc;
  }

  // client-join: isolated rig slot on hidden desktop `openark-accept` (never touches Jon's ARK (Stream), saves, or settings).
  const rigScript = join(root, "tools", "accept", "rig.ts");
  if (!existsSync(rigScript)) {
    log(`[pc-smoke client-join] FAILED: ${rigScript} not found`);
    writeLog();
    return 1;
  }
  if (dryRun) {
    log(`[pc-smoke client-join] --dry-run: presence ok (idle ${p0!.inputIdleS}s >= ${minIdleS}s); would run isolated rig-1 on hidden desktop openark-accept`);
    writeLog();
    return 0;
  }
  log(`[pc-smoke client-join] starting isolated rig-1 on hidden desktop openark-accept (no mouse/keyboard, Jon's ARK untouched)`);
  const cleanup = () => {
    spawnSync(process.execPath, [rigScript, "down", "--slot", "rig-1", "--owner", "pc-smoke"], { cwd: root, timeout: 60_000 });
  };
  let code = 1;
  try {
    code = await runGuardedChild(
      process.execPath,
      [rigScript, "up", "--slot", "rig-1", "--owner", "pc-smoke", "--ttl", "1800", "--wait"],
      p0!.inputIdleS,
      cleanup,
      log,
    );
    if (code === 0) {
      log(`[pc-smoke client-join] passed on local-pc`);
    } else {
      log(`[pc-smoke client-join] FAILED (exit ${code})`);
    }
  } finally {
    cleanup();
    log(`[pc-smoke client-join] cleanup complete (nothing left running)`);
    writeLog();
  }
  return code;
}

async function runGuardedChild(
  exe: string,
  argv: string[],
  startIdleS: number,
  onAbort: () => void,
  log: (s: string) => void,
): Promise<number> {
  const child = spawn(exe, argv, { cwd: root, stdio: ["ignore", "pipe", "pipe"], windowsHide: true });
  let prevIdle = startIdleS;
  let aborted = false;
  const onData = (buf: Buffer) => {
    for (const line of buf.toString("utf8").split(/\r?\n/)) if (line.trim()) log(line);
  };
  child.stdout?.on("data", onData);
  child.stderr?.on("data", onData);
  const poll = setInterval(() => {
    const p = readLocalPresence();
    const verdict = shouldAbortPcSmoke(p, prevIdle);
    if (verdict.abort) {
      aborted = true;
      log(`[pc-smoke] ABORT: ${verdict.why}`);
      try {
        child.kill();
      } catch {}
      onAbort();
    } else if (p) {
      prevIdle = p.inputIdleS;
    }
  }, PRESENCE_POLL_MS);
  const exitCode = await new Promise<number>((done) => child.on("exit", (c) => done(c ?? 1)));
  clearInterval(poll);
  return aborted ? 130 : exitCode;
}

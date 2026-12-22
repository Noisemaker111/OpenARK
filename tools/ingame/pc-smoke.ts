#!/usr/bin/env bun
// The PC smoke runner (Jon, Dec 21, ask 75 + lighter gate): only `client-join` runs once per release candidate
// on Jon's own PC, ONLY when Jon is idle and not playing, and aborts immediately if Jon comes back. Nothing steals
// mouse or keyboard, nothing changes Jon's ARK install, saves or settings, and nothing is left running. Never falls
// back to a separate ARK test host or the live game host. (`server-reload` was dropped: the release's own canary
// hot-swap covers it — one empty map first, logged, auto-rollback if wrong, then the rest.)
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { defaultRigHome, readLease, slotPaths } from "../accept/lease.ts";
import { bootFacts, hookFailures, lastBoot } from "../accept/scenarios.ts";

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

/** Parses `presence.cmd ark --exclude-path openark-accept [--json]` stdout into a typed state (null = unreadable -> fail-closed). */
export function parsePresence(out: string): PresenceState | null {
  const trimmed = out.trim();
  if (trimmed.startsWith("{")) {
    try {
      const j = JSON.parse(trimmed) as { state?: unknown; isForeground?: unknown; foreground?: { exe?: unknown }; inputIdleS?: unknown };
      if (typeof j.state !== "string" || !j.state || typeof j.inputIdleS !== "number" || !Number.isFinite(j.inputIdleS) || j.inputIdleS < 0) {
        return null;
      }
      const fg = j.isForeground === true ? "ark" : typeof j.foreground?.exe === "string" && j.foreground.exe ? j.foreground.exe : "nothing";
      return { arkState: j.state, fg, inputIdleS: j.inputIdleS, raw: `ark ${j.state} fg=${fg} input-idle=${Math.floor(j.inputIdleS)}s` };
    } catch {
      return null;
    }
  }
  const line = out.split(/\r?\n/).find((l) => /^ark\s+\S+/.test(l.trim()));
  if (!line) return null;
  const arkState = /^ark\s+(\S+)/.exec(line.trim())?.[1] ?? "";
  const fg = /\bfg=(\S+)/.exec(line)?.[1] ?? "unknown";
  const idleMatch = /\binput-idle=(\d+(?:\.\d+)?)(d|h|m|s)(?:(\d+)(m|s))?\b/.exec(line);
  if (!arkState || !idleMatch) return null;
  const unit = (u: string) => (u === "d" ? 86400 : u === "h" ? 3600 : u === "m" ? 60 : 1);
  let inputIdleS = Number(idleMatch[1]) * unit(idleMatch[2]!);
  if (idleMatch[3] && idleMatch[4]) inputIdleS += Number(idleMatch[3]) * unit(idleMatch[4]);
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

export function readLocalPresence(): PresenceState | null {
  const r =
    process.platform === "win32"
      ? spawnSync("cmd", ["/c", "presence.cmd", "ark", "--exclude-path", "openark-accept", "--json"], { encoding: "utf8", timeout: 10_000 })
      : spawnSync("presence", ["ark", "--exclude-path", "openark-accept", "--json"], { encoding: "utf8", timeout: 10_000 });
  if (r.status !== 0) return null;
  return parsePresence(`${r.stdout ?? ""}\n${r.stderr ?? ""}`);
}

function captureDir(probeId: string): string {
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  const dir = join(root, "target", "bench", `${stamp}-pc-smoke-${probeId}`);
  mkdirSync(dir, { recursive: true });
  return dir;
}

/** Checks that the real game boot ran the staged payload SHA with hooks attached and zero hook failures. */
export function verifySmokeBoot(boot: string, expectedSha12: string | null): { ok: true; facts: ReturnType<typeof bootFacts> } | { ok: false; why: string } {
  if (!boot.trim()) return { ok: false, why: "rig ark-render.log has no boot entry" };
  const failures = hookFailures(boot);
  if (failures.length) return { ok: false, why: `hook failure(s) in real exe: ${failures[0]!.trim().slice(0, 200)}` };
  const facts = bootFacts(boot);
  if (!facts.sha12 || facts.hooks <= 0) return { ok: false, why: `loader did not report active payload hooks (sha12=${facts.sha12 ?? "none"}, hooks=${facts.hooks})` };
  if (!expectedSha12 || facts.sha12 !== expectedSha12) {
    return { ok: false, why: `loaded payload sha12=${facts.sha12} does not match staged build sha12=${expectedSha12 ?? "none"}` };
  }
  return { ok: true, facts };
}

/** Runs the `client-join` smoke probe on Jon's PC with idle gating, abort-on-return, and full cleanup. */
export async function pcSmokeStep(args: string[]): Promise<number> {
  const probeId = args.find((a, i) => !a.startsWith("--") && args[i - 1] !== "--min-idle-s") ?? "";
  if (probeId !== "client-join") {
    console.error("usage: openark ingame pc-smoke client-join [--min-idle-s N] [--dry-run]");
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
  log(`[pc-smoke client-join] installing this tree's matched payload+loader and booting isolated rig-1 into TheIsland on hidden desktop openark-accept (no mouse/keyboard, Jon's ARK untouched)`);
  const cleanup = () => {
    spawnSync(process.execPath, [rigScript, "down", "--slot", "rig-1", "--owner", "pc-smoke"], { cwd: root, timeout: 60_000 });
  };
  let code = 1;
  try {
    const installLog: string[] = [];
    const installCode = await runGuardedChild(
      process.execPath,
      [rigScript, "install", "--slot", "rig-1", "--owner", "pc-smoke", "--ttl", "1800", "--wait"],
      p0!.inputIdleS,
      cleanup,
      (s) => {
        installLog.push(s);
        log(s);
      },
    );
    if (installCode !== 0) {
      log(`[pc-smoke client-join] FAILED during install (exit ${installCode})`);
      code = installCode;
      return code;
    }
    const rigHome = defaultRigHome();
    const rigPaths = slotPaths("rig-1", rigHome);
    const shaLine = [...installLog].reverse().find((l) => /\[rig-1\] rig has v\d+\.\d+\.\d+ ([0-9a-f]{12})/.test(l));
    const stagedSha =
      shaLine?.match(/\[rig-1\] rig has v\d+\.\d+\.\d+ ([0-9a-f]{12})/)?.[1] ??
      readLease("rig-1", rigHome)?.build?.payloadSha12 ??
      null;
    log(`[pc-smoke client-join] staged payload sha12=${stagedSha ?? "none"}`);
    code = await runGuardedChild(
      process.execPath,
      [rigScript, "up", "--slot", "rig-1", "--owner", "pc-smoke", "--ttl", "1800", "--map", "TheIsland", "--wait"],
      readLocalPresence()?.inputIdleS ?? p0!.inputIdleS,
      cleanup,
      log,
    );
    const rawLog = existsSync(rigPaths.logFile) ? readFileSync(rigPaths.logFile, "utf8") : "";
    const boot = lastBoot(rawLog);
    if (boot) writeFileSync(join(out, "ark-render-boot.txt"), `${boot}\n`);
    if (code !== 0) {
      log(`[pc-smoke client-join] FAILED during join/world boot (exit ${code})`);
    } else {
      const verified = verifySmokeBoot(boot, stagedSha);
      if (!verified.ok) {
        log(`[pc-smoke client-join] FAILED boot verification: ${verified.why}`);
        code = 1;
      } else {
        log(`[pc-smoke client-join] loader active: ${verified.facts.version ?? "?"} sha256=${verified.facts.sha12} hooks=${verified.facts.hooks} loadfix=${verified.facts.loadfix}`);
        log(`[pc-smoke client-join] passed on local-pc`);
      }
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

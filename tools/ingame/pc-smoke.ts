#!/usr/bin/env bun
// The smoke runner for `client-join` (Jon, Dec 21, ask 75 + 00:57Z correction): NEVER waits on PC idle time.
// Local work runs alongside whatever Jon is doing whenever measured CPU, RAM, and GPU room hold — on hidden
// desktop `openark-accept`, with isolated Goldberg Steam identity, never stealing focus, mouse, keyboard, or
// sound, never covering Jon's screen, and never closing or disturbing Jon's game or Steam session. If room or
// isolation cannot be guaranteed on this PC, it refuses and points at the off-PC Wine runner instead.
// (`server-reload` was dropped: the release's own canary hot-swap covers it.)
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { defaultRigHome, readLease, RIG_MIN_RAM_GIB, RIG_MIN_VRAM_MIB, slotPaths } from "../accept/lease.ts";
import { jonPids } from "../accept/rig.ts";
import { bootFacts, hookFailures, lastBoot } from "../accept/scenarios.ts";
import { GpuBrokerError, withGpuBrokerLease } from "../kit/gpu-broker.ts";

const root = resolve(import.meta.dir, "../..");

/** Room floors for launching isolated rig-1 alongside Jon's work/game (matches rig.ts RAM/VRAM floors + CPU headroom). */
export const MIN_RAM_GIB = RIG_MIN_RAM_GIB;
export const MIN_VRAM_MIB = RIG_MIN_VRAM_MIB;
export const MAX_START_CPU_PCT = 90;
/** Hard abort floors while running so Jon's game is never starved of memory or VRAM. */
export const ABORT_RAM_GIB = 4;
export const ABORT_VRAM_MIB = 1024;
/** How often the running smoke re-checks measured room. */
export const ROOM_POLL_MS = 5_000;

export interface RoomState {
  freeRamGiB: number;
  freeVramMiB: number | null;
  cpuPct: number | null;
  /** PIDs of Jon's own open ShooterGame.exe (Dec 12 rule: never launch a second copy on this PC if Jon's ARK is open). */
  jonArkPids?: number[];
  raw: string;
}

/** Whether measured CPU, memory, and GPU room allow starting `client-join` alongside Jon's session. Never checks idle time. */
export function canStartPcSmoke(r: RoomState | null): { ok: true } | { ok: false; why: string } {
  if (!r || !Number.isFinite(r.freeRamGiB) || r.freeRamGiB < 0) {
    return { ok: false, why: "could not measure free RAM/GPU room; refusing to start locally (run off-PC instead)" };
  }
  if (r.jonArkPids && r.jonArkPids.length > 0) {
    return { ok: false, why: `Jon's own ARK is open (pid ${r.jonArkPids.join(", ")}); refusing to launch another copy on this PC (Dec 12 rule)` };
  }
  if (r.freeRamGiB < MIN_RAM_GIB) {
    return { ok: false, why: `only ${r.freeRamGiB.toFixed(1)} GiB RAM free (need >= ${MIN_RAM_GIB} GiB); run off-PC instead` };
  }
  if (r.freeVramMiB === null || !Number.isFinite(r.freeVramMiB) || r.freeVramMiB < 0) {
    return { ok: false, why: "could not measure free VRAM; refusing to start locally (run off-PC instead)" };
  }
  if (r.freeVramMiB < MIN_VRAM_MIB) {
    return { ok: false, why: `only ${r.freeVramMiB} MiB VRAM free (need >= ${MIN_VRAM_MIB} MiB); run off-PC instead` };
  }
  if (r.cpuPct === null || !Number.isFinite(r.cpuPct) || r.cpuPct < 0) {
    return { ok: false, why: "could not measure CPU load; refusing to start locally (run off-PC instead)" };
  }
  if (r.cpuPct > MAX_START_CPU_PCT) {
    return { ok: false, why: `CPU at ${r.cpuPct.toFixed(0)}% (limit ${MAX_START_CPU_PCT}%); run off-PC instead` };
  }
  return { ok: true };
}

/** Whether an already-running local smoke must stop to keep Jon's game smooth. Never aborts on mouse/keyboard/focus activity. */
export function shouldAbortPcSmoke(r: RoomState | null): { abort: false } | { abort: true; why: string } {
  if (!r || !Number.isFinite(r.freeRamGiB) || r.freeRamGiB < 0) {
    return { abort: true, why: "lost room measurement (free RAM/GPU unavailable); stopping smoke to protect Jon's game" };
  }
  if (r.freeRamGiB < ABORT_RAM_GIB) {
    return { abort: true, why: `free RAM dropped to ${r.freeRamGiB.toFixed(1)} GiB (< ${ABORT_RAM_GIB} GiB); stopping smoke to protect Jon's game` };
  }
  if (r.freeVramMiB === null || !Number.isFinite(r.freeVramMiB) || r.freeVramMiB < 0) {
    return { abort: true, why: "lost VRAM measurement; stopping smoke to protect Jon's game" };
  }
  if (r.freeVramMiB < ABORT_VRAM_MIB) {
    return { abort: true, why: `free VRAM dropped to ${r.freeVramMiB} MiB (< ${ABORT_VRAM_MIB} MiB); stopping smoke to protect Jon's game` };
  }
  return { abort: false };
}

/** Measures current free RAM, free GPU VRAM, and CPU load averaged over 3 s on this PC. A single LoadPercentage
 *  reading mostly counted this query's own PowerShell start (72-91% on a PC averaging 34-41%). */
export function readLocalRoom(): RoomState | null {
  if (process.platform !== "win32") return null;
  const r = spawnSync(
    "powershell",
    [
      "-NoProfile",
      "-Command",
      "$os=Get-CimInstance Win32_OperatingSystem;$cpu=(Get-Counter '\\Processor(_Total)\\% Processor Time' -SampleInterval 3).CounterSamples[0].CookedValue;Write-Output (\"{0}|{1}\" -f ($os.FreePhysicalMemory/1MB),$cpu)",
    ],
    { encoding: "utf8", timeout: 10_000 },
  );
  if (r.status !== 0) return null;
  const [ramStr, cpuStr] = `${r.stdout ?? ""}`.trim().split("|");
  const freeRamGiB = Number(ramStr);
  const cpuPct = cpuStr !== undefined && cpuStr !== "" && Number.isFinite(Number(cpuStr)) ? Number(cpuStr) : null;
  if (!Number.isFinite(freeRamGiB) || freeRamGiB < 0) return null;
  let freeVramMiB: number | null = null;
  const g = spawnSync("nvidia-smi", ["--query-gpu=memory.free", "--format=csv,noheader,nounits"], { encoding: "utf8", timeout: 5_000 });
  if (g.status === 0) {
    const n = Number(`${g.stdout ?? ""}`.trim().split(/\r?\n/)[0]);
    if (Number.isFinite(n) && n >= 0) freeVramMiB = n;
  }
  const jonArkPids = jonPids();
  const raw = `ram_free=${freeRamGiB.toFixed(1)}GiB vram_free=${freeVramMiB ?? "?"}MiB cpu=${cpuPct !== null ? `${cpuPct.toFixed(0)}%` : "?"} jon_ark=[${jonArkPids.join(",")}]`;
  return { freeRamGiB, freeVramMiB, cpuPct, jonArkPids, raw };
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

export interface PcSmokeDeps {
  brokerUrl?: string;
  inheritedJobId?: string | null;
  readRoom?: () => RoomState | null;
  runChild?: (
    exe: string,
    argv: string[],
    onAbort: () => void,
    log: (s: string) => void,
    extraEnv?: Record<string, string>,
  ) => Promise<number>;
  cleanup?: () => void;
  readLog?: (logFile: string) => string;
  writeArtifacts?: boolean;
  rigScript?: string;
}

/** Runs the `client-join` smoke probe on Jon's PC when measured CPU/RAM/GPU room holds (no idle waiting). */
export async function pcSmokeStep(args: string[], deps: PcSmokeDeps = {}): Promise<number> {
  const probeId = args.find((a) => !a.startsWith("--")) ?? "";
  if (probeId !== "client-join") {
    console.error("usage: openark ingame pc-smoke client-join [--dry-run]");
    return 2;
  }
  const dryRun = args.includes("--dry-run");
  const writeArtifacts = deps.writeArtifacts !== false;
  const out = writeArtifacts ? captureDir(probeId) : "";
  const logLines: string[] = [];
  const log = (s: string) => {
    logLines.push(s);
    console.log(s);
  };
  const writeLog = () => {
    if (writeArtifacts) writeFileSync(join(out, "pc-smoke.txt"), `${logLines.join("\n")}\n`);
  };
  const readRoom = deps.readRoom ?? readLocalRoom;

  const initialRoom = readRoom();
  log(`[pc-smoke ${probeId}] host=local-pc room=${initialRoom?.raw ?? "unavailable"}`);
  // Fail fast when unmeasurable or when Jon's own ARK is open (Dec 12 rule) before queuing on gpu-broker.
  if (!initialRoom || !Number.isFinite(initialRoom.freeRamGiB) || initialRoom.freeRamGiB < 0) {
    const start = canStartPcSmoke(initialRoom);
    log(`[pc-smoke ${probeId}] REFUSED: ${start.ok ? "room unavailable" : start.why}`);
    writeLog();
    return 3;
  }
  if (initialRoom.jonArkPids && initialRoom.jonArkPids.length > 0) {
    const start = canStartPcSmoke(initialRoom);
    log(`[pc-smoke ${probeId}] REFUSED: ${start.ok ? "Jon's own ARK is open" : start.why}`);
    writeLog();
    return 3;
  }

  // client-join: isolated rig slot on hidden desktop `openark-accept` (never touches Jon's ARK (Stream), saves, or settings).
  const rigScript = deps.rigScript ?? join(root, "tools", "accept", "rig.ts");
  if (!deps.runChild && !existsSync(rigScript)) {
    log(`[pc-smoke client-join] FAILED: ${rigScript} not found`);
    writeLog();
    return 1;
  }
  if (dryRun) {
    const start = canStartPcSmoke(initialRoom);
    if (!start.ok) {
      log(`[pc-smoke ${probeId}] REFUSED: ${start.why}`);
      writeLog();
      return 3;
    }
    log(`[pc-smoke client-join] --dry-run: room ok (${initialRoom.raw}); would run isolated rig-1 on hidden desktop openark-accept`);
    writeLog();
    return 0;
  }

  const runChild = deps.runChild ?? runGuardedChild;
  const cleanup = deps.cleanup ?? (() => {
    spawnSync(process.execPath, [rigScript, "down", "--slot", "rig-1", "--owner", "pc-smoke"], { cwd: root, timeout: 60_000 });
  });
  const readLog = deps.readLog ?? ((logFile: string) => (existsSync(logFile) ? readFileSync(logFile, "utf8") : ""));

  let code = 1;
  try {
    code = await withGpuBrokerLease(
      {
        label: "openark-pc-smoke",
        pid: process.pid,
        summary: "openark ingame pc-smoke client-join",
        url: deps.brokerUrl,
        inheritedJobId: deps.inheritedJobId,
        log,
      },
      async (brokerLease) => {
        // Re-measure after acquiring pc:gpu so VRAM freed by the prior holder or yielded tenants counts.
        const room = brokerLease.state === "absent" ? initialRoom : readRoom();
        if (brokerLease.state !== "absent") {
          log(`[pc-smoke ${probeId}] gpu-broker=${brokerLease.state} room=${room?.raw ?? "unavailable"}`);
        }
        const start = canStartPcSmoke(room);
        if (!start.ok) {
          log(`[pc-smoke ${probeId}] REFUSED: ${start.why}`);
          return 3;
        }
        log(`[pc-smoke client-join] installing this tree's matched payload+loader and booting isolated rig-1 into TheIsland on hidden desktop openark-accept (no focus/mouse/keyboard, Jon's ARK untouched)`);
        let runCode = 1;
        try {
          const installLog: string[] = [];
          const installCode = await runChild(
            process.execPath,
            [rigScript, "install", "--slot", "rig-1", "--owner", "pc-smoke", "--ttl", "1800", "--wait"],
            cleanup,
            (s) => {
              installLog.push(s);
              log(s);
            },
            brokerLease.env,
          );
          if (installCode !== 0) {
            log(`[pc-smoke client-join] FAILED during install (exit ${installCode})`);
            runCode = installCode;
            return runCode;
          }
          const rigHome = defaultRigHome();
          const rigPaths = slotPaths("rig-1", rigHome);
          const shaLine = [...installLog].reverse().find((l) => /\[rig-1\] rig has v\d+\.\d+\.\d+ ([0-9a-f]{12})/.test(l));
          const stagedSha =
            shaLine?.match(/\[rig-1\] rig has v\d+\.\d+\.\d+ ([0-9a-f]{12})/)?.[1] ??
            readLease("rig-1", rigHome)?.build?.payloadSha12 ??
            null;
          log(`[pc-smoke client-join] staged payload sha12=${stagedSha ?? "none"}`);
          runCode = await runChild(
            process.execPath,
            [rigScript, "up", "--slot", "rig-1", "--owner", "pc-smoke", "--ttl", "1800", "--map", "TheIsland", "--wait"],
            cleanup,
            log,
            brokerLease.env,
          );
          const rawLog = readLog(rigPaths.logFile);
          const boot = lastBoot(rawLog);
          if (writeArtifacts && boot) writeFileSync(join(out, "ark-render-boot.txt"), `${boot}\n`);
          if (runCode !== 0) {
            log(`[pc-smoke client-join] FAILED during join/world boot (exit ${runCode})`);
          } else {
            const verified = verifySmokeBoot(boot, stagedSha);
            if (!verified.ok) {
              log(`[pc-smoke client-join] FAILED boot verification: ${verified.why}`);
              runCode = 1;
            } else {
              log(`[pc-smoke client-join] loader active: ${verified.facts.version ?? "?"} sha256=${verified.facts.sha12} hooks=${verified.facts.hooks} loadfix=${verified.facts.loadfix}`);
              log(`[pc-smoke client-join] passed on local-pc`);
            }
          }
        } finally {
          cleanup();
          log(`[pc-smoke client-join] cleanup complete (nothing left running)`);
        }
        return runCode;
      },
    );
  } catch (e) {
    if (e instanceof GpuBrokerError) {
      log(`[pc-smoke client-join] FAILED acquiring local GPU (${e.status} ${e.reason}): ${e.message}`);
      return e.status === 408 || e.status === 409 ? 3 : 1;
    }
    throw e;
  } finally {
    writeLog();
  }
  return code;
}

async function runGuardedChild(
  exe: string,
  argv: string[],
  onAbort: () => void,
  log: (s: string) => void,
  extraEnv: Record<string, string> = {},
): Promise<number> {
  const child = spawn(exe, argv, {
    cwd: root,
    env: { ...process.env, ...extraEnv },
    stdio: ["ignore", "pipe", "pipe"],
    windowsHide: true,
  });
  let aborted = false;
  const onData = (buf: Buffer) => {
    for (const line of buf.toString("utf8").split(/\r?\n/)) if (line.trim()) log(line);
  };
  child.stdout?.on("data", onData);
  child.stderr?.on("data", onData);
  const poll = setInterval(() => {
    const verdict = shouldAbortPcSmoke(readLocalRoom());
    if (verdict.abort) {
      aborted = true;
      log(`[pc-smoke] ABORT: ${verdict.why}`);
      try {
        child.kill();
      } catch {}
      onAbort();
    }
  }, ROOM_POLL_MS);
  const exitCode = await new Promise<number>((done) => child.on("exit", (c) => done(c ?? 1)));
  clearInterval(poll);
  return aborted ? 130 : exitCode;
}

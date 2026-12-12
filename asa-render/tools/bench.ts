// bench — Boot ASA dedicated server (TheIsland_WP, isolated AsaBench save), measure cold boot, RAM/VM, thread CPU, tick pacing, and SaveWorld latency.
import { appendFileSync, copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import net from "node:net";
import path from "node:path";
import { exec, fresh, main, need, onCleanup, step, verify, waitFor } from "../lib/run";
import { resolveLaunchVisibility, spawnHidden, type LaunchVisibility } from "../lib/hidden-launch";

interface BenchOpts {
  serverDir: string;
  map: string;
  saveDirName: string;
  sampleSec: number;
  cold: boolean;
  rconPort: number;
  port: number;
  queryPort: number;
  password: string;
  extraArgs: string[];
  useLoader: boolean;
  profileStacks: boolean;
  extraEnv: Record<string, string>;
  visibility: LaunchVisibility;
}

function parseArgs(args: string[]): BenchOpts {
  const root = process.env.ASA_SERVER_DIR ?? "C:\\Users\\Jk101\\asa-server";
  const opts: BenchOpts = {
    serverDir: path.join(root, "server"),
    map: "TheIsland_WP",
    saveDirName: "AsaBench",
    sampleSec: 30,
    cold: true,
    rconPort: 32330,
    port: 17777,
    queryPort: 37015,
    password: "asabench",
    extraArgs: [],
    useLoader: false,
    profileStacks: false,
    extraEnv: {},
    visibility: resolveLaunchVisibility(args, process.env),
  };
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--map" && args[i + 1]) opts.map = args[++i];
    else if (a === "--sample-sec" && args[i + 1]) opts.sampleSec = Number(args[++i]);
    else if (a === "--warm") opts.cold = false;
    else if (a === "--cold") opts.cold = true;
    else if (a === "--loader") opts.useLoader = true;
    else if (a === "--profile-stacks") {
      opts.useLoader = true;
      opts.profileStacks = true;
    } else if (a === "--env" && args[i + 1]) {
      const kv = args[++i];
      const eq = kv.indexOf("=");
      if (eq > 0) opts.extraEnv[kv.slice(0, eq)] = kv.slice(eq + 1);
    } else if (a === "--extra" && args[i + 1]) opts.extraArgs.push(args[++i]);
    else if (a === "--visible" || a === "--hidden") {
      // Handled by resolveLaunchVisibility(args, process.env)
    } else if (a === "--help" || a === "-h") {
      console.log(
        "Usage: bun tools/bench.ts [--map TheIsland_WP] [--sample-sec 30] [--cold|--warm] [--loader] [--profile-stacks] [--visible|--hidden] [--env K=V] [--extra <arg>]",
      );
      process.exit(0);
    }
  }
  return opts;
}

/** Persistent Source RCON client (zero external deps) for fast tick probing, SaveWorld, and graceful DoExit. */
class RconClient {
  private sock!: net.Socket;
  private buf = Buffer.alloc(0);
  private nextId = 10;
  private pending: { id: number; resolve: (r: { reply: string; ms: number }) => void; reject: (e: Error) => void; t0: number; reply: string; timer: ReturnType<typeof setTimeout> } | null = null;
  private authResolver: { resolve: () => void; reject: (e: Error) => void; timer: ReturnType<typeof setTimeout> } | null = null;

  async connect(host: string, port: number, password: string, timeoutMs = 15_000): Promise<void> {
    return new Promise((resolve, reject) => {
      this.sock = net.createConnection({ host, port });
      const timer = setTimeout(() => {
        this.sock.destroy();
        reject(new Error(`RCON connect/auth timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.authResolver = { resolve, reject, timer };

      this.sock.on("error", (err) => {
        if (this.authResolver) {
          clearTimeout(this.authResolver.timer);
          const r = this.authResolver;
          this.authResolver = null;
          r.reject(err);
        }
        if (this.pending) {
          clearTimeout(this.pending.timer);
          const p = this.pending;
          this.pending = null;
          p.reject(err);
        }
      });

      this.sock.on("connect", () => {
        this.sendPkt(1, 3, password); // SERVERDATA_AUTH
      });

      this.sock.on("data", (chunk) => {
        this.buf = Buffer.concat([this.buf, chunk as Buffer]);
        while (this.buf.length >= 4) {
          const len = this.buf.readInt32LE(0);
          if (len < 10 || len > 1024 * 1024) {
            this.sock.destroy();
            return;
          }
          if (this.buf.length < 4 + len) break;
          const id = this.buf.readInt32LE(4);
          const type = this.buf.readInt32LE(8);
          const body = this.buf.subarray(12, 4 + len - 2).toString("utf8");
          this.buf = this.buf.subarray(4 + len);

          if (this.authResolver && type === 2) {
            clearTimeout(this.authResolver.timer);
            const r = this.authResolver;
            this.authResolver = null;
            if (id === -1) r.reject(new Error("RCON auth failed (bad password)"));
            else r.resolve();
          } else if (this.pending && type === 0) {
            if (body.trim() === "Keep Alive") continue;
            this.pending.reply += body;
            clearTimeout(this.pending.timer);
            const p = this.pending;
            this.pending = null;
            p.resolve({ reply: p.reply.trim(), ms: performance.now() - p.t0 });
          }
        }
      });
    });
  }

  private sendPkt(id: number, type: number, body: string) {
    const b = Buffer.from(body, "utf8");
    const pkt = Buffer.alloc(14 + b.length);
    pkt.writeInt32LE(10 + b.length, 0);
    pkt.writeInt32LE(id, 4);
    pkt.writeInt32LE(type, 8);
    b.copy(pkt, 12);
    pkt[12 + b.length] = 0;
    pkt[13 + b.length] = 0;
    this.sock.write(pkt);
  }

  async cmd(command: string, timeoutMs = 30_000): Promise<{ reply: string; ms: number }> {
    const id = this.nextId++;
    const t0 = performance.now();
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending = null;
        reject(new Error(`RCON '${command}' timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.pending = { id, resolve, reject, t0, reply: "", timer };
      this.sendPkt(id, 2, command);
    });
  }

  close() {
    try {
      this.sock?.end();
      this.sock?.destroy();
    } catch {}
  }
}

function parseUeTimestampMs(ts: string): number | null {
  // Format: YYYY.MM.DD-HH.MM.SS:mmm
  const m = /^(\d{4})\.(\d{2})\.(\d{2})-(\d{2})\.(\d{2})\.(\d{2}):(\d{3})$/.exec(ts);
  if (!m) return null;
  return Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3]), Number(m[4]), Number(m[5]), Number(m[6]), Number(m[7]));
}

function percentile(sorted: number[], p: number): number {
  if (sorted.length === 0) return 0;
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
  return sorted[idx];
}

function parseLog(logText: string) {
  const lines = logText.split(/\r?\n/);
  const phases: { label: string; ts: string; rel_s: number | null; line: string }[] = [];
  const patterns: [string, RegExp][] = [
    ["log_open", /Log file open,/i],
    ["ark_version", /ARK Version:/i],
    ["cfcore_init", /LogCFCore: InternalSettings/i],
    ["mods_loaded", /LoadGameMods/i],
    ["primal_data", /Primal Game Data Took/i],
    ["perf_tunables", /ServerPerformanceTunables:/i],
    ["server_started", /has successfully started!/i],
    ["eos_ready", /EOS ownership validation initialized/i],
    ["gc_post_load", /Attempted GC & Defrag: Start: [1-9]/i],
    ["full_startup", /Full Startup:/i],
    ["struct_hiber", /StructureHibernation:/i],
    ["gc_post_spawn", /Attempted GC & Defrag: Start: (?:[5-9]|\d{2})\./i],
    ["advertising", /Server has completed startup and is now advertising for join/i],
    ["world_save", /World Save Complete/i],
  ];
  const seen = new Set<string>();
  let t0Ms: number | null = null;
  let fullStartupSec: number | null = null;
  let saveCompleteSec: number | null = null;
  let arkVersion = "unknown";
  const frameMarks: { tsMs: number; frameMod: number; line: string }[] = [];
  const warnings: string[] = [];
  const errors: string[] = [];
  const tunablesLines: string[] = [];

  for (const line of lines) {
    const m = /^\[(\d{4}\.\d{2}\.\d{2}-\d{2}\.\d{2}\.\d{2}:\d{3})\]\[\s*(\d+)\](.*)$/.exec(line);
    const ts = m?.[1] ?? "";
    const tsMs = ts ? parseUeTimestampMs(ts) : null;
    if (tsMs !== null && t0Ms === null) t0Ms = tsMs;
    const rel_s = tsMs !== null && t0Ms !== null ? Number(((tsMs - t0Ms) / 1000).toFixed(3)) : null;

    if (m && tsMs !== null) {
      frameMarks.push({ tsMs, frameMod: Number(m[2]), line: m[3] });
    }

    for (const [label, re] of patterns) {
      if (!seen.has(label) && re.test(line)) {
        seen.add(label);
        phases.push({ label, ts, rel_s, line: line.slice(0, 180) });
      }
    }
    const verM = /ARK Version:\s*([^\s]+)/.exec(line);
    if (verM) arkVersion = verM[1];
    const fsM = /Full Startup:\s*([0-9.]+)\s*seconds/i.exec(line);
    if (fsM) fullStartupSec = Number(fsM[1]);
    const swM = /World Save Complete\.\s*Took:\s*([0-9.]+)/i.exec(line);
    if (swM) saveCompleteSec = Number(swM[1]);
    if (line.includes("ServerPerformanceTunables")) tunablesLines.push(line);

    if (/\bError:/i.test(line) && errors.length < 30) errors.push(line.slice(0, 200));
    else if (/\bWarning:/i.test(line) && warnings.length < 30) warnings.push(line.slice(0, 200));
  }

  // Compute exact steady-state tick intervals from consecutive bench_probe_* lines (pure steady state, excludes SaveWorld/DoExit)
  const postMarks = frameMarks.filter((x) => x.line.includes("SERVER: bench_probe_"));
  const tickRates: number[] = [];
  const msPerTickSamples: number[] = [];
  let totalFrames = 0;
  let totalElapsedMs = 0;
  for (let i = 1; i < postMarks.length; i++) {
    const dt = postMarks[i].tsMs - postMarks[i - 1].tsMs;
    if (dt >= 400 && dt <= 15_000) {
      const df = (postMarks[i].frameMod - postMarks[i - 1].frameMod + 1000) % 1000;
      if (df > 0 && df < 900) {
        const fps = (df * 1000) / dt;
        tickRates.push(fps);
        msPerTickSamples.push(dt / df);
        totalFrames += df;
        totalElapsedMs += dt;
      }
    }
  }
  const sortedMs = [...msPerTickSamples].sort((a, b) => a - b);

  return {
    lineCount: lines.length,
    arkVersion,
    fullStartupSec,
    saveCompleteSec,
    phases,
    tunablesLines,
    errorCount: lines.filter((l) => /\bError:/i.test(l)).length,
    warningCount: lines.filter((l) => /\bWarning:/i.test(l)).length,
    sampleErrors: errors.slice(0, 10),
    sampleWarnings: warnings.slice(0, 10),
    tickStats: {
      windows: msPerTickSamples.length,
      totalFrames,
      totalElapsedS: Number((totalElapsedMs / 1000).toFixed(2)),
      avgFps: totalElapsedMs > 0 ? Number(((totalFrames * 1000) / totalElapsedMs).toFixed(2)) : null,
      avgMsPerTick: totalFrames > 0 ? Number((totalElapsedMs / totalFrames).toFixed(2)) : null,
      p50Ms: sortedMs.length ? Number(percentile(sortedMs, 50).toFixed(2)) : null,
      p95Ms: sortedMs.length ? Number(percentile(sortedMs, 95).toFixed(2)) : null,
      p99Ms: sortedMs.length ? Number(percentile(sortedMs, 99).toFixed(2)) : null,
      maxMs: sortedMs.length ? Number(sortedMs[sortedMs.length - 1].toFixed(2)) : null,
    },
  };
}

main("bench", async (args) => {
  const opts = parseArgs(args);
  const exe = path.join(opts.serverDir, "ShooterGame", "Binaries", "Win64", "ArkAscendedServer.exe");
  const asatool = path.resolve("../target/release/asatool.exe");
  const savedDir = path.join(opts.serverDir, "ShooterGame", "Saved");
  const saveDir = path.join(savedDir, opts.saveDirName);
  const altSavedArksDir = path.join(savedDir, "SavedArks", opts.saveDirName);
  const mapSavedArksDir = path.join(savedDir, "SavedArks", opts.map);
  const logsDir = path.join(savedDir, "Logs");
  const configDir = path.join(savedDir, "Config", "WindowsServer");
  const ueLogPath = path.join(logsDir, "ShooterGame.log");
  const runId = new Date().toISOString().replace(/[:.]/g, "-");
  const outDir = path.resolve(".runs/bench", runId);
  mkdirSync(outDir, { recursive: true });

  await need("PC is idle (compute status --fast)", async () => {
    const r = await exec(["compute", "status", "--fast"], { quiet: true });
    const pcLine = r.out.split(/\r?\n/).find((l) => l.startsWith("PC (")) ?? "";
    if (!pcLine.includes("idle")) return `PC is not idle: ${pcLine}`;
    return true;
  });

  await need("ArkAscendedServer.exe exists", () => existsSync(exe) || `missing ${exe}`);
  await need("no stray ArkAscendedServer.exe running", async () => {
    const r = await exec(
      ["powershell", "-NoProfile", "-Command", "(Get-Process ArkAscendedServer -ErrorAction SilentlyContinue).Count"],
      { quiet: true },
    );
    const n = Number(r.out.trim() || "0");
    return n === 0 || `${n} ArkAscendedServer.exe process(es) already running`;
  });

  const win64Dir = path.dirname(exe);
  const loaderDllSrc = path.resolve("../client/target/release/asa_loader.dll");
  const payloadDllSrc = path.resolve("target/release/asa_payload.dll");
  const installedVersionDll = path.join(win64Dir, "VERSION.dll");
  const installedPayloadDll = path.join(win64Dir, "asa_payload.dll");
  const stackProfilePath = path.join(outDir, "stack-profile.json");
  const phaseFilePath = path.join(outDir, "phase.txt");

  if (
    fresh(asatool, "../games/ascended/asatool/src", "../games/ascended/asatool/Cargo.toml", "../games/ascended/asa-abi/src") !== true ||
    (opts.useLoader &&
      (fresh(loaderDllSrc, "../client/crates/asa-loader/src", "../client/crates/asa-loader/Cargo.toml", "../games/ascended/asa-abi/src") !== true ||
        fresh(payloadDllSrc, "crates/asa-payload/src", "crates/asa-payload/Cargo.toml", "../games/ascended/asa-abi/src") !== true))
  ) {
    await step("build-workspace", async () => {
      await exec(["cargo", "build", "--release", "--workspace"]);
      await exec(["cargo", "build", "--release", "--manifest-path", "../client/Cargo.toml", "-p", "asa-loader"]);
    });
  }

  const cleanupLoaderFiles = () => {
    for (const f of ["asa-loader.log", "asa-diag.jsonl", "asa-crash.log"]) {
      const p = path.join(win64Dir, f);
      if (existsSync(p)) {
        try {
          copyFileSync(p, path.join(outDir, f));
        } catch {}
        try {
          rmSync(p, { force: true });
        } catch {}
      }
    }
    for (const p of [installedVersionDll, installedPayloadDll]) {
      if (existsSync(p)) {
        try {
          rmSync(p, { force: true });
        } catch {}
      }
    }
    try {
      for (const ent of readdirSync(win64Dir)) {
        if (ent.startsWith("asa_payload.live.") && ent.endsWith(".dll")) {
          rmSync(path.join(win64Dir, ent), { force: true });
        }
      }
    } catch {}
  };

  // Always start with zero stray loader artifacts in Win64
  cleanupLoaderFiles();

  if (opts.useLoader) {
    await step("verify-and-install-loader", async () => {
      await exec([asatool, "verify", exe]);
      copyFileSync(loaderDllSrc, installedVersionDll);
      copyFileSync(payloadDllSrc, installedPayloadDll);
      if (opts.profileStacks) {
        writeFileSync(phaseFilePath, "early\n");
      }
    });
  }

  await step("prepare-clean-save-and-log", async () => {
    if (opts.cold) {
      for (const d of [saveDir, altSavedArksDir, mapSavedArksDir]) {
        if (existsSync(d)) rmSync(d, { recursive: true, force: true });
      }
      if (existsSync(path.join(configDir, "GameUserSettings.ini"))) {
        rmSync(path.join(configDir, "GameUserSettings.ini"), { force: true });
      }
    }
    mkdirSync(logsDir, { recursive: true });
    if (existsSync(ueLogPath)) {
      rmSync(ueLogPath, { force: true });
    }
  });

  // Note: ServerAdminPassword MUST be the last URL option because ARK's URL parser reads it greedily to end-of-URL!
  const url = `${opts.map}?listen?Port=${opts.port}?QueryPort=${opts.queryPort}?RCONEnabled=True?RCONPort=${opts.rconPort}?AltSaveDirectoryName=${opts.saveDirName}?SessionName=AsaBenchLocal?ServerAdminPassword=${opts.password}`;
  const launchArgs = [
    exe,
    url,
    `-AltSaveDirectoryName=${opts.saveDirName}`,
    "-NoBattlEye",
    "-ServerGameLog",
    "-unattended",
    ...opts.extraArgs,
  ];

  const stdoutLog = path.join(outDir, "stdout.log");
  let serverPid = 0;
  let bootWallMs = 0;
  const rcon = new RconClient();

  const spawnEnv: Record<string, string> = { ...opts.extraEnv };
  if (opts.profileStacks) {
    spawnEnv.ASA_PROFILE_OUT = stackProfilePath;
    spawnEnv.ASA_PHASE_FILE = phaseFilePath;
    spawnEnv.ASA_PROFILE_MS = "2";
    spawnEnv.ASA_STALL_MS = "40";
  }

  const tBoot0 = performance.now();
  const proc = spawnHidden(launchArgs, {
    logFile: stdoutLog,
    cwd: win64Dir,
    env: spawnEnv,
    hidden: opts.visibility.hidden,
    consoleApp: true,
  });
  serverPid = proc.pid;
  console.log(
    `[bench] Launched ArkAscendedServer.exe PID=${serverPid} mode=${proc.mode} desktop=${proc.desktopName ?? "Default"} (${opts.visibility.reason})`,
  );

  onCleanup(async () => {
    rcon.close();
    if (serverPid) {
      try {
        const c = new RconClient();
        await c.connect("127.0.0.1", opts.rconPort, opts.password, 3000);
        await c.cmd("DoExit", 5000);
        c.close();
      } catch {}
      try {
        await proc.waitExit(8000);
      } catch {
        await proc.kill();
      }
    } else {
      proc.dispose();
    }
    cleanupLoaderFiles();
  });

  await step("wait-ue-log-created", async () => {
    await waitFor({ file: ueLogPath, pid: serverPid, stall: 60 });
  });

  if (opts.profileStacks) {
    await step("wait-full-startup-phase3", async () => {
      await waitFor({
        log: ueLogPath,
        until: "Full Startup:",
        failOn: "Fatal error!|Unhandled Exception:|Assertion failed:|LowLevelFatalError",
        pid: serverPid,
        stall: 120,
      });
      writeFileSync(phaseFilePath, "phase3\n");
    });
  }

  await step("wait-advertising-ready", async () => {
    // Wait for true cold boot completion ("advertising for join") AFTER WorldPartition + wild dino population + GC!
    await waitFor({
      log: ueLogPath,
      until: "Server has completed startup and is now advertising for join",
      failOn: "Fatal error!|Unhandled Exception:|Assertion failed:|LowLevelFatalError",
      pid: serverPid,
      stall: 240,
    });
    if (opts.profileStacks) {
      writeFileSync(phaseFilePath, "steady\n");
    }
    bootWallMs = performance.now() - tBoot0;
    console.log(`Server advertising & ready in ${(bootWallMs / 1000).toFixed(2)}s (pid=${serverPid})`);
  });

  let rconConnected = false;
  await step("connect-rcon", async () => {
    await waitFor({ port: `127.0.0.1:${opts.rconPort}`, pid: serverPid, stall: 30 });
    await rcon.connect("127.0.0.1", opts.rconPort, opts.password, 15_000);
    rconConnected = true;
    const lp = await rcon.cmd("ListPlayers", 10_000);
    console.log(`RCON authenticated; ListPlayers (${lp.ms.toFixed(1)}ms): "${lp.reply}"`);
  });

  // Run steady-state profiler AND concurrent RCON GameThread tick-latency probes (1 probe/s -> exact frame counter deltas + RTT p50/p95/p99!)
  const profJson = path.join(outDir, "profile-steady.json");
  const rconRtts: number[] = [];
  await step(`profile-steady-${opts.sampleSec}s`, async () => {
    const profPromise = exec([
      asatool,
      "profile",
      "--pid",
      String(serverPid),
      "--duration",
      String(opts.sampleSec),
      "--interval-ms",
      "1000",
      "--out",
      profJson,
    ]);

    // While asatool samples CPU/RAM/threads, send spaced RCON probes that execute on the GameThread
    // and log a frame-stamped line (`ServerChat` writes a timestamped + frame-numbered entry to ShooterGame.log!).
    // A 1 Hz sampling clock (not a wait): probes run until the profiler itself finishes, or the first RCON failure.
    const probeTask = new Promise<void>((resolve) => {
      if (!rconConnected) return resolve();
      let n = 0;
      let inflight: Promise<void> | null = null;
      let stopped = false;
      const probe = () => {
        if (inflight || stopped) return;
        n++;
        // ServerChat logs to ServerGameLog with UE frame counter without touching world state
        inflight = rcon
          .cmd(`ServerChat bench_probe_${n}`, 10_000)
          .then((r) => void rconRtts.push(r.ms), () => stop())
          .finally(() => {
            inflight = null;
          });
      };
      const timer = setInterval(probe, 1000);
      // Resolve only once no probe is in flight, so the next RCON command (SaveWorld) never overlaps one.
      const stop = () => {
        stopped = true;
        clearInterval(timer);
        (inflight ?? Promise.resolve()).then(() => resolve());
      };
      profPromise.then(stop, stop);
      probe();
    });

    await Promise.all([profPromise, probeTask]);
    if (opts.profileStacks) {
      writeFileSync(phaseFilePath, "done\n");
    }
  });

  // Capture SaveWorld latency & save file size on disk
  let saveWorldRconMs: number | null = null;
  let saveReply = "";
  let saveBytes = 0;
  let memReportPath = "";
  if (rconConnected) {
    await step("rcon-saveworld", async () => {
      const r = await rcon.cmd("SaveWorld", 90_000);
      saveWorldRconMs = r.ms;
      saveReply = r.reply;
      console.log(`SaveWorld RCON reply: "${saveReply}" in ${saveWorldRconMs.toFixed(1)}ms`);
    });

    // Try triggering UE5 MemReport -Full via RCON (captures UObject counts, FNamePool, Chaos, allocator stats if enabled)
    await step("try-memreport", async () => {
      try {
        const r = await rcon.cmd("MemReport -Full", 30_000);
        console.log(`MemReport RCON (${r.ms.toFixed(1)}ms): "${r.reply.slice(0, 160)}"`);
        const mrDir = path.join(savedDir, "Profiling", "MemReports");
        if (existsSync(mrDir)) {
          const walkNewest = (d: string): string[] => {
            const out: string[] = [];
            for (const ent of readdirSync(d, { withFileTypes: true })) {
              const p = path.join(d, ent.name);
              if (ent.isDirectory()) out.push(...walkNewest(p));
              else if (ent.name.endsWith(".memreport")) out.push(p);
            }
            return out;
          };
          const files = walkNewest(mrDir).sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs);
          if (files[0]) {
            memReportPath = files[0];
            console.log(`Found MemReport: ${memReportPath} (${(statSync(memReportPath).size / 1024).toFixed(1)} KB)`);
          }
        }
      } catch (e) {
        console.log(`MemReport skipped/unsupported: ${e}`);
      }
    });

    await step("graceful-shutdown", async () => {
      try {
        await rcon.cmd("DoExit", 15_000);
      } catch {}
      rcon.close();
      try {
        await proc.waitExit(15_000);
      } catch {
        await proc.kill();
      }
      serverPid = 0;
      cleanupLoaderFiles();
    });

    // Measure save file size on disk after flush/shutdown
    const walkSize = (d: string): number => {
      if (!existsSync(d)) return 0;
      let sum = 0;
      for (const ent of readdirSync(d, { withFileTypes: true })) {
        const p = path.join(d, ent.name);
        sum += ent.isDirectory() ? walkSize(p) : statSync(p).size;
      }
      return sum;
    };
    saveBytes = walkSize(saveDir) + walkSize(altSavedArksDir) + walkSize(mapSavedArksDir);
  }

  // Analyze UE5 log and archive structured results
  await step("analyze-and-record", async () => {
    const logText = existsSync(ueLogPath) ? readFileSync(ueLogPath, "utf8") : "";
    writeFileSync(path.join(outDir, "ShooterGame.log"), logText);
    const parsed = parseLog(logText);
    const prof = existsSync(profJson) ? JSON.parse(readFileSync(profJson, "utf8")) : {};
    const sortedRtt = [...rconRtts].sort((a, b) => a - b);

    console.log("\n=== BASELINE SUMMARY ===");
    console.log(`  ARK Version:      ${parsed.arkVersion}`);
    console.log(`  Boot Wall:        ${(bootWallMs / 1000).toFixed(2)}s | Log Full Startup: ${parsed.fullStartupSec ?? "N/A"}s`);
    console.log(`  WorkingSet:       ${((prof.working_set_bytes ?? 0) / 1024 ** 3).toFixed(2)} GB (Peak ${((prof.peak_working_set_bytes ?? 0) / 1024 ** 3).toFixed(2)} GB) | PrivateBytes: ${((prof.private_bytes ?? 0) / 1024 ** 3).toFixed(2)} GB`);
    console.log(`  CPU (all-thread): ${prof.cpu_pct_1core ?? "N/A"}% of 1 core (User ${prof.user_pct_1core ?? "N/A"}% / Kernel ${prof.kernel_pct_1core ?? "N/A"}%) | Threads: ${prof.thread_count ?? "N/A"}`);
    console.log(`  Tick Pacing:      avgFPS=${parsed.tickStats.avgFps ?? "N/A"} | avg=${parsed.tickStats.avgMsPerTick ?? "N/A"}ms | p50=${parsed.tickStats.p50Ms ?? "N/A"}ms | p95=${parsed.tickStats.p95Ms ?? "N/A"}ms | p99=${parsed.tickStats.p99Ms ?? "N/A"}ms | max=${parsed.tickStats.maxMs ?? "N/A"}ms (${parsed.tickStats.windows} windows)`);
    if (sortedRtt.length > 0) {
      console.log(`  RCON GameThread RTT (${sortedRtt.length} probes): p50=${percentile(sortedRtt, 50).toFixed(1)}ms | p95=${percentile(sortedRtt, 95).toFixed(1)}ms | p99=${percentile(sortedRtt, 99).toFixed(1)}ms | max=${sortedRtt[sortedRtt.length - 1].toFixed(1)}ms`);
    }
    console.log(`  SaveWorld:        RCON=${saveWorldRconMs !== null ? `${saveWorldRconMs.toFixed(1)}ms` : "N/A"} | Log=${parsed.saveCompleteSec !== null ? `${(parsed.saveCompleteSec * 1000).toFixed(1)}ms` : "N/A"} | SaveSize=${(saveBytes / (1024 * 1024)).toFixed(2)} MB`);
    console.log(`  Log Health:       ${parsed.lineCount} lines | ${parsed.errorCount} errors | ${parsed.warningCount} warnings`);
    console.log("  Boot Phases:");
    for (const p of parsed.phases) {
      console.log(`    [+${String(p.rel_s ?? "?").padStart(6)}s] ${p.label.padEnd(15)} ${p.line}`);
    }
    if (parsed.tunablesLines.length > 0) {
      console.log("  ServerPerformanceTunables:");
      for (const t of parsed.tunablesLines.slice(0, 8)) console.log(`    ${t}`);
    }

    const summary = {
      run: runId,
      ark_version: parsed.arkVersion,
      map: opts.map,
      cold: opts.cold,
      boot_wall_ms: Math.round(bootWallMs),
      full_startup_s: parsed.fullStartupSec,
      working_set_gb: Number(((prof.working_set_bytes ?? 0) / 1024 ** 3).toFixed(3)),
      peak_working_set_gb: Number(((prof.peak_working_set_bytes ?? 0) / 1024 ** 3).toFixed(3)),
      private_bytes_gb: Number(((prof.private_bytes ?? 0) / 1024 ** 3).toFixed(3)),
      cpu_pct_1core: prof.cpu_pct_1core ?? null,
      user_pct_1core: prof.user_pct_1core ?? null,
      kernel_pct_1core: prof.kernel_pct_1core ?? null,
      thread_count: prof.thread_count ?? null,
      tick_stats: parsed.tickStats,
      rcon_rtt_ms: sortedRtt.length
        ? {
            count: sortedRtt.length,
            p50: Number(percentile(sortedRtt, 50).toFixed(2)),
            p95: Number(percentile(sortedRtt, 95).toFixed(2)),
            p99: Number(percentile(sortedRtt, 99).toFixed(2)),
            max: Number(sortedRtt[sortedRtt.length - 1].toFixed(2)),
          }
        : null,
      save_world_rcon_ms: saveWorldRconMs !== null ? Number(saveWorldRconMs.toFixed(1)) : null,
      save_world_log_ms: parsed.saveCompleteSec !== null ? Number((parsed.saveCompleteSec * 1000).toFixed(1)) : null,
      save_bytes: saveBytes,
      memreport_path: memReportPath || null,
      log_errors: parsed.errorCount,
      log_warnings: parsed.warningCount,
      phases: parsed.phases,
    };
    writeFileSync(path.join(outDir, "summary.json"), JSON.stringify(summary, null, 2));

    const historyPath = path.resolve("bench-history.jsonl");
    const peakMb = Math.round((prof.peak_working_set_bytes ?? 0) / (1024 * 1024));
    const records = [
      { run: runId, stage: `${opts.map}:boot`, ms: Math.round(bootWallMs), bytes_in: 0, bytes_out: 0, items: 1, cpu_s: 0, peak_mb: peakMb },
      {
        run: runId,
        stage: `${opts.map}:steady_${opts.sampleSec}s`,
        ms: opts.sampleSec * 1000,
        bytes_in: 0,
        bytes_out: 0,
        items: prof.thread_count ?? 0,
        cpu_s: Number((((prof.cpu_pct_1core ?? 0) / 100) * opts.sampleSec).toFixed(2)),
        peak_mb: peakMb,
      },
    ];
    if (saveWorldRconMs !== null) {
      records.push({ run: runId, stage: `${opts.map}:saveworld`, ms: Math.round(saveWorldRconMs), bytes_in: 0, bytes_out: saveBytes, items: 1, cpu_s: 0, peak_mb: peakMb });
    }
    for (const r of records) appendFileSync(historyPath, JSON.stringify(r) + "\n");
  });

  await verify("no stray ArkAscendedServer.exe or VERSION.dll remains and profile written", async () => {
    const r = await exec(
      ["powershell", "-NoProfile", "-Command", "(Get-Process ArkAscendedServer -ErrorAction SilentlyContinue).Count"],
      { quiet: true },
    );
    const n = Number(r.out.trim() || "0");
    if (n !== 0) return `${n} ArkAscendedServer.exe still alive`;
    if (existsSync(installedVersionDll)) return "VERSION.dll still in Win64";
    if (existsSync(installedPayloadDll)) return "asa_payload.dll still in Win64";
    if (existsSync(path.join(outDir, "asa-crash.log"))) return `VEH crash log written: ${path.join(outDir, "asa-crash.log")}`;
    if (!existsSync(path.join(outDir, "summary.json"))) return "missing summary.json";
    return true;
  });
});

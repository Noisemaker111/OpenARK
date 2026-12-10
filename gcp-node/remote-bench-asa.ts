// remote-bench-asa.ts — Benchmark ASA Dedicated Server (TheIsland_WP) under Linux GE-Proton (Stock vs Patched VERSION.dll + asa_payload.dll).
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync } from "node:fs";
import net from "node:net";
import path from "node:path";

const T0 = performance.now();
const log = (msg: string) => {
  const s = ((performance.now() - T0) / 1000).toFixed(1).padStart(5, " ");
  console.error(`[asa-linux-bench +${s}s] ${msg}`);
};

class RconClient {
  private sock!: net.Socket;
  private buf = Buffer.alloc(0);
  private nextId = 10;
  private pending: {
    resolve: (r: { reply: string; ms: number }) => void;
    reject: (e: Error) => void;
    t0: number;
    reply: string;
    timer: ReturnType<typeof setTimeout>;
  } | null = null;
  private authResolver: {
    resolve: () => void;
    reject: (e: Error) => void;
    timer: ReturnType<typeof setTimeout>;
  } | null = null;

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
      this.sock.on("connect", () => this.sendPkt(1, 3, password));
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
            if (id === -1) r.reject(new Error("RCON auth failed"));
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
      this.pending = { resolve, reject, t0, reply: "", timer };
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

function findAsaPid(): number | null {
  for (const ent of readdirSync("/proc")) {
    if (!/^\d+$/.test(ent)) continue;
    try {
      const cmdline = readFileSync(`/proc/${ent}/cmdline`, "utf8").replace(/\0/g, " ");
      if (cmdline.includes("ArkAscendedServer.exe") && !cmdline.includes("proton")) {
        return Number(ent);
      }
    } catch {}
  }
  return null;
}

function readProcMemAndCpu(pid: number): {
  rssMb: number;
  hwmMb: number;
  anonMb: number;
  threads: number;
  cpuTicks: number;
} | null {
  try {
    const status = readFileSync(`/proc/${pid}/status`, "utf8");
    const getKb = (key: string) => {
      const m = new RegExp(`^${key}:\\s+(\\d+)\\s+kB`, "m").exec(status);
      return m ? Number(m[1]) : 0;
    };
    const thrM = /^Threads:\s+(\d+)/m.exec(status);
    const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
    const rp = stat.lastIndexOf(")");
    const fields = stat.slice(rp + 2).trim().split(/\s+/);
    // utime is field index 11 (14th field overall), stime is index 12 (15th)
    const utime = Number(fields[11] || 0);
    const stime = Number(fields[12] || 0);
    return {
      rssMb: getKb("VmRSS") / 1024,
      hwmMb: getKb("VmHWM") / 1024,
      anonMb: getKb("RssAnon") / 1024,
      threads: thrM ? Number(thrM[1]) : 0,
      cpuTicks: utime + stime,
    };
  } catch {
    return null;
  }
}

function sumWineGroupRssMb(): number {
  let totalKb = 0;
  for (const ent of readdirSync("/proc")) {
    if (!/^\d+$/.test(ent)) continue;
    try {
      const cmd = readFileSync(`/proc/${ent}/cmdline`, "utf8").replace(/\0/g, " ");
      if (cmd.includes("ArkAscendedServer.exe") || cmd.includes("wineserver") || cmd.includes("wine64")) {
        const status = readFileSync(`/proc/${ent}/status`, "utf8");
        const m = /^VmRSS:\s+(\d+)\s+kB/m.exec(status);
        if (m) totalKb += Number(m[1]);
      }
    } catch {}
  }
  return totalKb / 1024;
}

function parseUeTimestampMs(ts: string): number | null {
  const m = /^(\d{4})\.(\d{2})\.(\d{2})-(\d{2})\.(\d{2})\.(\d{2}):(\d{3})$/.exec(ts);
  if (!m) return null;
  return Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3]), Number(m[4]), Number(m[5]), Number(m[6]), Number(m[7]));
}

function percentile(sorted: number[], p: number): number {
  if (sorted.length === 0) return 0;
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
  return sorted[idx];
}

function parseUeLog(logText: string) {
  const lines = logText.split(/\r?\n/);
  const phases: Record<string, number> = {};
  const patterns: [string, RegExp][] = [
    ["log_open", /Log file open,/i],
    ["primal_data", /Primal Game Data Took/i],
    ["full_startup", /Full Startup:/i],
    ["advertising", /Server has completed startup and is now advertising for join/i],
    ["world_save", /World Save Complete/i],
  ];
  let t0Ms: number | null = null;
  let fullStartupSec: number | null = null;
  let saveCompleteSec: number | null = null;
  let arkVersion = "unknown";
  const frameMarks: { tsMs: number; frameMod: number; line: string }[] = [];

  for (const line of lines) {
    const m = /^\[(\d{4}\.\d{2}\.\d{2}-\d{2}\.\d{2}\.\d{2}:\d{3})\]\[\s*(\d+)\](.*)$/.exec(line);
    const tsMs = m ? parseUeTimestampMs(m[1]) : null;
    if (tsMs !== null && t0Ms === null) t0Ms = tsMs;
    const rel = tsMs !== null && t0Ms !== null ? Number(((tsMs - t0Ms) / 1000).toFixed(3)) : null;
    if (m && tsMs !== null) {
      frameMarks.push({ tsMs, frameMod: Number(m[2]), line: m[3] });
    }
    for (const [label, re] of patterns) {
      if (phases[label] === undefined && re.test(line) && rel !== null) {
        phases[label] = rel;
      }
    }
    const verM = /ARK Version:\s*([^\s]+)/.exec(line);
    if (verM) arkVersion = verM[1];
    const fsM = /Full Startup:\s*([0-9.]+)\s*seconds/i.exec(line);
    if (fsM) fullStartupSec = Number(fsM[1]);
    const swM = /World Save Complete\.\s*Took:\s*([0-9.]+)/i.exec(line);
    if (swM) saveCompleteSec = Number(swM[1]);
  }

  const postMarks = frameMarks.filter((x) => x.line.includes("SERVER: bench_probe_"));
  const msPerTickSamples: number[] = [];
  let totalFrames = 0;
  let totalElapsedMs = 0;
  for (let i = 1; i < postMarks.length; i++) {
    const dt = postMarks[i].tsMs - postMarks[i - 1].tsMs;
    if (dt >= 400 && dt <= 15_000) {
      const df = (postMarks[i].frameMod - postMarks[i - 1].frameMod + 1000) % 1000;
      if (df > 0 && df < 900) {
        msPerTickSamples.push(dt / df);
        totalFrames += df;
        totalElapsedMs += dt;
      }
    }
  }
  const sortedMs = [...msPerTickSamples].sort((a, b) => a - b);
  return {
    arkVersion,
    fullStartupSec,
    saveCompleteMs: saveCompleteSec !== null ? Number((saveCompleteSec * 1000).toFixed(1)) : null,
    phases,
    tickStats: {
      windows: msPerTickSamples.length,
      totalFrames,
      avgFps: totalElapsedMs > 0 ? Number(((totalFrames * 1000) / totalElapsedMs).toFixed(2)) : null,
      avgMsPerTick: totalFrames > 0 ? Number((totalElapsedMs / totalFrames).toFixed(2)) : null,
      p50Ms: sortedMs.length ? Number(percentile(sortedMs, 50).toFixed(2)) : null,
      p95Ms: sortedMs.length ? Number(percentile(sortedMs, 95).toFixed(2)) : null,
      maxMs: sortedMs.length ? Number(sortedMs[sortedMs.length - 1].toFixed(2)) : null,
    },
  };
}

async function killStrayWine(protonDir: string) {
  const wineserver = path.join(protonDir, "files", "bin", "wineserver");
  if (existsSync(wineserver)) {
    const p = Bun.spawn([wineserver, "-k"], {
      env: { ...process.env, WINEPREFIX: "/opt/asa-proton-compat/pfx" },
      stdout: "ignore",
      stderr: "ignore",
    });
    await p.exited;
  }
  const pk = Bun.spawn(["pkill", "-9", "-f", "ArkAscendedServer.exe"], { stdout: "ignore", stderr: "ignore" });
  await pk.exited;
  await Bun.sleep(500);
}

async function runSingleMode(opts: {
  mode: "stock" | "patched";
  protonDir: string;
  sampleSec: number;
  map: string;
}) {
  const serverDir = "/opt/asa-server";
  const win64Dir = path.join(serverDir, "ShooterGame", "Binaries", "Win64");
  const exePath = path.join(win64Dir, "ArkAscendedServer.exe");
  const savedDir = path.join(serverDir, "ShooterGame", "Saved");
  const logsDir = path.join(savedDir, "Logs");
  const ueLogPath = path.join(logsDir, "ShooterGame.log");
  const rconPort = 32330;
  const password = "asabench";

  await killStrayWine(opts.protonDir);

  // Clean previous loader artifacts & cold save dir
  for (const f of ["VERSION.dll", "asa_payload.dll", "asa-loader.log", "asa-diag.jsonl", "asa-crash.log"]) {
    rmSync(path.join(win64Dir, f), { force: true });
  }
  for (const ent of readdirSync(win64Dir)) {
    if (ent.startsWith("asa_payload.live.") && ent.endsWith(".dll")) {
      rmSync(path.join(win64Dir, ent), { force: true });
    }
  }
  for (const d of [
    path.join(savedDir, "AsaBench"),
    path.join(savedDir, "SavedArks", "AsaBench"),
    path.join(savedDir, "SavedArks", opts.map),
  ]) {
    rmSync(d, { recursive: true, force: true });
  }
  mkdirSync(logsDir, { recursive: true });
  rmSync(ueLogPath, { force: true });

  if (opts.mode === "patched") {
    copyFileSync("/opt/ark-gcp/asa_loader.dll", path.join(win64Dir, "VERSION.dll"));
    copyFileSync("/opt/ark-gcp/asa_payload.dll", path.join(win64Dir, "asa_payload.dll"));
  }

  const url = `${opts.map}?listen?Port=7777?QueryPort=27015?RCONEnabled=True?RCONPort=${rconPort}?AltSaveDirectoryName=AsaBench?SessionName=ArkGcpProto?ServerAdminPassword=${password}`;
  const env: Record<string, string> = {
    ...process.env,
    STEAM_COMPAT_DATA_PATH: "/opt/asa-proton-compat",
    STEAM_COMPAT_CLIENT_INSTALL_PATH: "/opt/asa-proton-client",
    PROTON_LOG: "0",
    WINEDEBUG: "-all",
    // Disable esync/fsync fallback issues only if needed; Ubuntu 24.04 kernel 6.8 supports futex2 fsync natively
  };
  if (opts.mode === "patched") {
    env.WINEDLLOVERRIDES = "version=n,b";
  }

  log(`=== Starting Linux GE-Proton ASA run: ${opts.mode.toUpperCase()} ===`);
  const tBoot0 = performance.now();
  const proc = Bun.spawn(
    [
      "python3",
      path.join(opts.protonDir, "proton"),
      "run",
      "./ArkAscendedServer.exe",
      url,
      "-AltSaveDirectoryName=AsaBench",
      "-NoBattlEye",
      "-ServerGameLog",
      "-unattended",
    ],
    {
      cwd: win64Dir,
      env,
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    },
  );

  let stderrBuf = "";
  let stdoutBuf = "";
  const drain = async (s: ReadableStream<Uint8Array>, isErr: boolean) => {
    const dec = new TextDecoder();
    for await (const c of s) {
      const txt = dec.decode(c, { stream: true });
      if (isErr) stderrBuf = (stderrBuf + txt).slice(-32_000);
      else stdoutBuf = (stdoutBuf + txt).slice(-32_000);
    }
  };
  drain(proc.stdout, false);
  drain(proc.stderr, true);

  let exited = false;
  let exitCode: number | null = null;
  proc.exited.then((c) => {
    exited = true;
    exitCode = c;
  });

  // 1. Wait for ShooterGame.log creation (up to 90s)
  let logCreated = false;
  const logDeadline = Date.now() + 90_000;
  while (Date.now() < logDeadline) {
    if (existsSync(ueLogPath)) {
      logCreated = true;
      break;
    }
    if (exited) break;
    await Bun.sleep(250);
  }
  if (!logCreated) {
    await killStrayWine(opts.protonDir);
    const loaderLog = existsSync(path.join(win64Dir, "asa-loader.log"))
      ? readFileSync(path.join(win64Dir, "asa-loader.log"), "utf8")
      : null;
    const crashLog = existsSync(path.join(win64Dir, "asa-crash.log"))
      ? readFileSync(path.join(win64Dir, "asa-crash.log"), "utf8")
      : null;
    return {
      mode: opts.mode,
      ok: false,
      error: `ShooterGame.log not created (exited=${exited}, exitCode=${exitCode})`,
      loaderLog,
      crashLog,
      stdoutTail: stdoutBuf.slice(-2000),
      stderrTail: stderrBuf.slice(-2000),
    };
  }
  log(`[${opts.mode}] ShooterGame.log created at ${((performance.now() - tBoot0) / 1000).toFixed(1)}s`);

  // 2. Wait for advertising line (up to 360s — stock on 4 vCPU can take ~180-240s)
  let advertised = false;
  let peakRssMb = 0;
  let peakGroupRssMb = 0;
  const advDeadline = Date.now() + 360_000;
  while (Date.now() < advDeadline) {
    const pid = findAsaPid();
    if (pid) {
      const m = readProcMemAndCpu(pid);
      if (m) peakRssMb = Math.max(peakRssMb, m.rssMb, m.hwmMb);
      peakGroupRssMb = Math.max(peakGroupRssMb, sumWineGroupRssMb());
    }
    try {
      const txt = readFileSync(ueLogPath, "utf8");
      if (txt.includes("Server has completed startup and is now advertising for join")) {
        advertised = true;
        break;
      }
    } catch {}
    if (exited) break;
    await Bun.sleep(500);
  }

  const bootWallSec = Number(((performance.now() - tBoot0) / 1000).toFixed(2));
  if (!advertised) {
    const logTail = existsSync(ueLogPath) ? readFileSync(ueLogPath, "utf8").slice(-3000) : "";
    const loaderLog = existsSync(path.join(win64Dir, "asa-loader.log"))
      ? readFileSync(path.join(win64Dir, "asa-loader.log"), "utf8")
      : null;
    await killStrayWine(opts.protonDir);
    return {
      mode: opts.mode,
      ok: false,
      bootWallSec,
      peakRssGb: Number((peakRssMb / 1024).toFixed(3)),
      error: `Did not reach advertising (exited=${exited}, exitCode=${exitCode})`,
      loaderLog,
      logTail,
      stderrTail: stderrBuf.slice(-2000),
    };
  }
  log(`[${opts.mode}] Advertising at ${bootWallSec}s! Connecting RCON for ${opts.sampleSec}s steady-state sample...`);

  // 3. Connect RCON + sample steady-state CPU/RAM/tick pacing for sampleSec
  const rcon = new RconClient();
  let rconConnected = false;
  for (let attempt = 0; attempt < 20; attempt++) {
    try {
      await rcon.connect("127.0.0.1", rconPort, password, 3000);
      rconConnected = true;
      break;
    } catch {
      await Bun.sleep(500);
    }
  }

  const asaPid = findAsaPid();
  const cpu0 = asaPid ? readProcMemAndCpu(asaPid) : null;
  const tSample0 = performance.now();
  const rssSamples: number[] = [];
  const groupRssSamples: number[] = [];
  const rconProbeRtts: number[] = [];

  for (let i = 0; i < opts.sampleSec; i++) {
    const tIter = performance.now();
    if (rconConnected) {
      try {
        const res = await rcon.cmd(`ServerChat bench_probe_${i}`, 8000);
        rconProbeRtts.push(res.ms);
      } catch {}
    }
    if (asaPid) {
      const m = readProcMemAndCpu(asaPid);
      if (m) {
        rssSamples.push(m.rssMb);
        peakRssMb = Math.max(peakRssMb, m.rssMb, m.hwmMb);
      }
      const g = sumWineGroupRssMb();
      groupRssSamples.push(g);
      peakGroupRssMb = Math.max(peakGroupRssMb, g);
    }
    const waitMs = Math.max(50, 1000 - (performance.now() - tIter));
    await Bun.sleep(waitMs);
  }
  const tSampleElapsedSec = (performance.now() - tSample0) / 1000;
  const cpu1 = asaPid ? readProcMemAndCpu(asaPid) : null;

  // CPU % (Linux CLK_TCK = 100 ticks/sec -> 100% = 1 full vCPU core; totalHostCpuPct divides by 4 vCPU)
  let cpuOneCorePct: number | null = null;
  let cpuHostPct: number | null = null;
  if (cpu0 && cpu1 && tSampleElapsedSec > 0) {
    const deltaTicks = cpu1.cpuTicks - cpu0.cpuTicks;
    const cpuSec = deltaTicks / 100; // Linux USER_HZ = 100
    cpuOneCorePct = Number(((cpuSec / tSampleElapsedSec) * 100).toFixed(2));
    cpuHostPct = Number(((cpuSec / (tSampleElapsedSec * 4)) * 100).toFixed(2));
  }

  // 4. Measure SaveWorld latency via RCON
  let saveWorldRconMs: number | null = null;
  if (rconConnected) {
    try {
      const sw = await rcon.cmd("SaveWorld", 30_000);
      saveWorldRconMs = Number(sw.ms.toFixed(1));
      await Bun.sleep(1000); // let UE flush log line
    } catch (e) {
      log(`[${opts.mode}] SaveWorld RCON error: ${e}`);
    }
    try {
      await rcon.cmd("DoExit", 5000);
    } catch {}
    rcon.close();
  }

  // Wait up to 10s for clean exit, then force cleanup
  const exitDeadline = Date.now() + 10_000;
  while (!exited && Date.now() < exitDeadline) {
    await Bun.sleep(250);
  }
  await killStrayWine(opts.protonDir);

  const logText = existsSync(ueLogPath) ? readFileSync(ueLogPath, "utf8") : "";
  const parsed = parseUeLog(logText);
  const loaderLog = existsSync(path.join(win64Dir, "asa-loader.log"))
    ? readFileSync(path.join(win64Dir, "asa-loader.log"), "utf8")
    : null;

  // Cleanup DLLs after patched run
  for (const f of ["VERSION.dll", "asa_payload.dll"]) {
    rmSync(path.join(win64Dir, f), { force: true });
  }

  const avgRssMb = rssSamples.length ? rssSamples.reduce((a, b) => a + b, 0) / rssSamples.length : 0;
  const avgGroupRssMb = groupRssSamples.length
    ? groupRssSamples.reduce((a, b) => a + b, 0) / groupRssSamples.length
    : 0;

  return {
    mode: opts.mode,
    ok: true,
    arkVersion: parsed.arkVersion,
    bootWallSec,
    fullStartupSec: parsed.fullStartupSec,
    logPhases: parsed.phases,
    ram: {
      steadyRssGb: Number((avgRssMb / 1024).toFixed(3)),
      peakRssGb: Number((peakRssMb / 1024).toFixed(3)),
      steadyWineGroupGb: Number((avgGroupRssMb / 1024).toFixed(3)),
      peakWineGroupGb: Number((peakGroupRssMb / 1024).toFixed(3)),
      threads: cpu1?.threads ?? null,
    },
    cpu: {
      oneCorePct: cpuOneCorePct,
      host4vCpuPct: cpuHostPct,
      sampleSec: Number(tSampleElapsedSec.toFixed(1)),
    },
    tickStats: parsed.tickStats,
    saveWorld: {
      logMs: parsed.saveCompleteMs,
      rconMs: saveWorldRconMs,
    },
    loaderActive: loaderLog ? loaderLog.includes("asa_payload_init") : false,
    loaderLogLines: loaderLog ? loaderLog.trim().split("\n").slice(0, 40) : [],
  };
}

async function main() {
  const args = process.argv.slice(2);
  let mode: "stock" | "patched" | "both" = "both";
  let sampleSec = 30;
  let map = "TheIsland_WP";
  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--mode" && args[i + 1]) mode = args[++i] as any;
    else if (args[i] === "--sample-sec" && args[i + 1]) sampleSec = Number(args[++i]);
    else if (args[i] === "--map" && args[i + 1]) map = args[++i];
  }

  const protonDir = readFileSync("/opt/ark-gcp/proton-path.txt", "utf8").trim();
  const modes: ("stock" | "patched")[] = mode === "both" ? ["patched", "stock"] : [mode];
  const results = [];
  for (const m of modes) {
    results.push(await runSingleMode({ mode: m, protonDir, sampleSec, map }));
  }
  console.log(JSON.stringify({ protonDir, map, results }, null, 2));
}

main().catch((err) => {
  console.error("BENCH FAILED:", err);
  process.exit(1);
});

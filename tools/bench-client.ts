#!/usr/bin/env bun
// Local Windows only. A Tiny install needs the VFS, so opts-off is never called stock.
import {
  appendFileSync,
  closeSync,
  cpSync,
  existsSync,
  mkdirSync,
  openSync,
  readSync,
  readFileSync,
  renameSync,
  statSync,
  writeFileSync,
  rmSync,
  readdirSync,
} from "node:fs";
import { join, resolve, sep } from "node:path";
import { parseArgs } from "node:util";
import { createHash } from "node:crypto";
import { prepare } from "./bench-client-build.ts";
import { checkedLeaves, symbolizeLeaves } from "./bench-client-stacks.ts";
import * as rig from "./accept/rig.ts";
import { deltaCm, parseGameState } from "./accept/rig-play.ts";
import { backgroundCpuPct, processMeter, systemCpu, type ProcessSample } from "./kit/process-sample-win32.ts";
import { gpuMeter } from "./kit/gpu-sample-win32.ts";

const root = rig.root;
const dir = join(root, "target", "bench-client");
const start = performance.now();
const elapsed = () => Math.round(performance.now() - start);
const run = new Date().toISOString().replace(/[:.]/g, "-");
const hash = (file: string) => createHash("sha256").update(readFileSync(file)).digest("hex");
type Variant = "opts-off" | "base" | "now";

export function options(args: string[]) {
  const { values: v } = parseArgs({
    args,
    options: {
      map: { type: "string", default: "TheIsland" },
      seconds: { type: "string", default: "15" },
      slot: { type: "string", default: "any" },
      variants: { type: "string" },
      compare: { type: "boolean" },
      "base-ref": { type: "string", default: "69df7a24" },
      "now-ref": { type: "string", default: "HEAD" },
      report: { type: "string" },
      symbols: { type: "string" },
      against: { type: "string" },
      "no-warmup": { type: "boolean" },
      "open-control": { type: "boolean" },
      "profile-walk": { type: "boolean" },
      "frames": { type: "boolean" },
      gpu: { type: "boolean" },
      "no-load-sampler": { type: "boolean" },
      "sampler-pairs": { type: "string" },
      help: { type: "boolean" },
    },
  });
  const seconds = Number(v.seconds);
  const pairs = Number(v["sampler-pairs"] ?? 0);
  const variants = (v.variants ?? (v.compare ? "now,base,opts-off" : "now"))
    .split(",")
    .map((x) => (x.trim() === "stock" ? "opts-off" : x.trim())) as Variant[];
  if (
    variants.some((x) => !["opts-off", "base", "now"].includes(x)) ||
    new Set(variants).size !== variants.length ||
    !Number.isInteger(seconds) ||
    seconds < 1 ||
    seconds > 60 ||
    !/^\w+$/.test(v.map) ||
    !["any", "rig-1", "rig-2"].includes(v.slot) ||
    (v.compare && v.variants) ||
    (v.symbols && !v.report) ||
    (v["sampler-pairs"] !== undefined && (!Number.isInteger(pairs) || pairs < 1 || pairs > 5 ||
      v.compare || v.variants || v.against || v.report || v["open-control"] || v["no-load-sampler"] || v["profile-walk"])) ||
    (v["profile-walk"] && (v.frames || v["no-load-sampler"])) ||
    (v.against && (v.compare || v.variants || v.report))
  )
    throw Error("Invalid benchmark options. See --help");
  return { ...v, seconds, variants, pairs };
}

/** Reverse order every other pair so the second boot is not always the same treatment. */
export function schedule(opts: ReturnType<typeof options>) {
  if (!opts.pairs) return opts.variants.map(variant => ({variant, pair: 0, disabled: Boolean(opts["no-load-sampler"])}));
  return Array.from({length: opts.pairs}, (_, i) =>
    (i % 2 ? [true, false] : [false, true]).map(disabled => ({variant: "now" as const, pair: i + 1, disabled}))).flat();
}

export interface DiagSummary {
  heartbeatCount: number;
  loadSamples: number;
  suspendedMs: number;
  loadMs: number;
  findPackageSharePct: number | null;
  openReadSharePct: number | null;
  gtMsMedian: number | null;
  rtMsMedian: number | null;
  gpuMsMedian: number | null;
  ramMedianMiB: number | null;
  hitches: number;
  maxFrameMs: number;
  l2Bytes: number | null;
}

const median = (xs: number[]): number | null => {
  if (!xs.length) return null;
  const s = [...xs].sort((a, b) => a - b);
  return s[Math.floor(s.length / 2)]!;
};

/** Pure parser over one run's diag delta (text from the pre-run byte offset). */
export function parseDiagDelta(text: string, map: string): DiagSummary {
  let suspendedMs = 0;
  let loadMs = 0;
  let samples = 0;
  let findPkgW = 0;
  let openReadW = 0;
  const gt: number[] = [],
    rt: number[] = [],
    gpu: number[] = [],
    ram: number[] = [];
  let hitches = 0,
    maxFrameMs = 0;
  let l2Bytes: number | null = null;
  for (const line of text.split("\n")) {
    if (!line) continue;
    let j: any;
    try {
      j = JSON.parse(line);
    } catch {
      continue;
    }
    if (
      j.kind === "load_profile" &&
      typeof j.label === "string" &&
      j.label
        .toLowerCase()
        .split("+")
        .some((s: string) => s.startsWith("load_map:") && s.split(/[/:?]/).at(-1) === map.toLowerCase())
    ) {
      loadMs += j.dur_ms ?? 0;
      samples += j.gt_samples ?? 0;
      suspendedMs += j.sampler_suspended_ms ?? 0;
      for (const t of j.top_gt ?? []) {
        const m = String(t).match(/^(.*) \((\d+(?:\.\d+)?)%\)$/);
        if (!m) continue;
        const w = ((j.gt_samples ?? 0) * Number(m[2])) / 100;
        if (m[1].includes("FindPackageFileWithoutExtension") || m[1] === "0x22db200") findPkgW += w;
        else if (m[1].includes("FWindowsPlatformFile::OpenRead")) openReadW += w;
      }
    } else if (j.kind === "heartbeat" && j.in_body && !j.loading) {
      if (j.gt_ms > 0) gt.push(j.gt_ms);
      if (j.rt_ms > 0) rt.push(j.rt_ms);
      if (j.gpu_ms > 0) gpu.push(j.gpu_ms);
      if (typeof j.ram_ws_bytes === "number" && j.ram_ws_bytes > 0) ram.push(j.ram_ws_bytes / 1048576);
      else if (typeof j.ram_mb === "number" && j.ram_mb > 0) ram.push(j.ram_mb);
    } else if (j.kind === "hitch") {
      hitches++;
      if (typeof j.frame_ms === "number") maxFrameMs = Math.max(maxFrameMs, j.frame_ms);
    } else if (j.kind === "stream_stats" && typeof j.l2_bytes === "number") {
      l2Bytes = j.l2_bytes;
    }
  }
  return {
    loadMs,
    heartbeatCount: gpu.length,
    loadSamples: samples,
    suspendedMs,
    findPackageSharePct: findPkgW ? (100 * findPkgW) / samples : null,
    openReadSharePct: openReadW ? (100 * openReadW) / samples : null,
    gtMsMedian: median(gt),
    rtMsMedian: median(rt),
    gpuMsMedian: median(gpu),
    ramMedianMiB: median(ram),
    hitches,
    maxFrameMs,
    l2Bytes,
  };
}

function offset(file: string) {
  return existsSync(file) ? statSync(file).size : 0;
}
export function delta(file: string, from: number) {
  const length = offset(file) - from;
  if (length < 0) throw Error("Diagnostics rotated during benchmark");
  const buf = Buffer.alloc(length);
  const fd = openSync(file, "r");
  try {
    return buf.toString("utf8", 0, readSync(fd, buf, 0, length, from));
  } finally {
    closeSync(fd);
  }
}

export function verifyLoad(text: string, map: string, sha: string, log = "") {
  const events = text.split("\n").flatMap((line) => {
    try {
      return [JSON.parse(line)];
    } catch {
      return [];
    }
  });
  const loaded = events.filter((e) => e.kind === "payload_loaded");
  const boots = events.filter((e) => e.kind === "boot");
  if (
    boots.length !== 1 ||
    loaded.length !== 1 ||
    loaded[0].sha256 !== sha ||
    !boots[0].cmd?.toLowerCase().includes(map.toLowerCase() + "?listen")
  )
    throw Error("Wrong map, ambiguous boot or payload mismatch");
  // Diag emission is best-effort. The same scope writes a separate human log.
  // Only accept lines for the PID of this boot, never the previous session.
  const records = Array.from(log.matchAll(/diag: LOAD_PROFILE (\S+) (\d+)ms samples=(\d+)(?: suspended=(\d+)ms)?.*?\| leaves: (.*)/g), (m) =>
    JSON.stringify({
      kind: "load_profile",
      label: m[1],
      dur_ms: Number(m[2]),
      gt_samples: Number(m[3]),
      sampler_suspended_ms: Number(m[4] ?? 0),
      top_gt: m[5].trim().split(", "),
    }),
  );
  const timings = [...log.matchAll(/diag: WINDOWS_OPEN (\S+) (\{[^\r\n]+\})/g)].filter(([, label]) =>
    label
      .toLowerCase()
      .split("+")
      .some((s) => s.startsWith("load_map:") && s.split(/[/:?]/).at(-1) === map.toLowerCase()),
  );
  const windowsOpen = timings.length === 1 ? JSON.parse(timings[0][2]) : null;
  const d = parseDiagDelta(text, map);
  if (!d.loadMs && records.length) Object.assign(d, parseDiagDelta(records.join("\n"), map), { l2Bytes: d.l2Bytes });
  if (!d.loadMs) throw Error("No matching map load");
  const loadProfile = events.find(e => e.kind === "load_profile" && e.dur_ms === d.loadMs &&
    typeof e.label === "string" && e.label.toLowerCase().split("+").some((part: string) =>
      part.startsWith("load_map:") && part.split(/[/:?]/).at(-1) === map.toLowerCase()));
  return {
    loadMs: d.loadMs,
    loadLeaves: checkedLeaves(loadProfile?.gt_leaves, d.loadSamples),
    mapCpuSeconds: loadProfile?.cpu_100ns > 0 ? loadProfile.cpu_100ns / 1e7 : null,
    loadSamples: d.loadSamples,
    suspendedMs: d.suspendedMs,
    windowsOpen,
    findPackageSharePct: d.findPackageSharePct,
    openReadSharePct: d.openReadSharePct,
    hooks: loaded[0].hooks,
    l2Bytes: d.l2Bytes,
  };
}

export function summarize(samples: ProcessSample[], seconds: number) {
  const a = samples[0],
    b = samples.at(-1);
  if (!a || !b || b.ms - a.ms < seconds * 1000 || b.cpu <= a.cpu || samples.some((s) => s.ws <= 0))
    throw Error("Incomplete process samples");
  return {
    segmentMs: Math.round(b.ms - a.ms),
    samples: samples.length,
    cpuSeconds: b.cpu - a.cpu,
    cpuCores: ((b.cpu - a.cpu) * 1000) / (b.ms - a.ms),
    wsMedianMiB: median(samples.map((s) => s.ws / 1048576)),
    wsPeakMiB: Math.max(...samples.map((s) => s.ws)) / 1048576,
    privateMiB: b.privateBytes / 1048576,
    processReadBytes: b.read - a.read,
    processWriteBytes: b.written - a.written,
  };
}

function resolveRef(ref: string) {
  const git = (...args: string[]) => rig.sh(["git", ...args]).trim();
  const sha = git("rev-parse", "--verify", "--end-of-options", ref + "^{commit}");
  // Reuse an existing ref checkout only if every non-benchmark input is identical.
  const refs = join(root, "target", "accept", "ref");
  if (existsSync(refs))
    for (const name of readdirSync(refs)) {
      if (!/^[a-f0-9]{12}$/.test(name) || !existsSync(join(refs, name, ".git"))) continue;
      if (
        !git(
          "diff",
          "--name-only",
          name,
          sha,
          "--",
          ".",
          ":!tools/bench-client*.ts",
          ":!tools/kit/process-sample-win32.ts",
          ":!README.md",
          ":!tools/perf-ledger.jsonl",
        ) &&
        git("-C", join(refs, name), "rev-parse", "HEAD").startsWith(name) &&
        !git("-C", join(refs, name), "status", "--porcelain")
      )
        return { sha, build: git("rev-parse", name) };
    }
  if (existsSync(join(refs, sha.slice(0, 12), ".git"))) throw Error("Pinned checkout changed, refusing stale build");
  return { sha, build: sha };
}

function stage<T>(variant: string, name: string, fn: () => T) {
  const t = elapsed();
  let ok = false;
  try {
    const result = fn();
    ok = true;
    return result;
  } finally {
    const ms = elapsed() - t;
    appendFileSync(
      join(dir, "stages.jsonl"),
      JSON.stringify({ run, variant, stage: name, ms, ok, elapsedMs: elapsed() }) + "\n",
    );
    console.log(`[+${(elapsed() / 1000).toFixed(2)}s] ${variant} ${name} ${ms}ms${ok ? "" : " FAILED"}`);
  }
}

// The game mutates saves on exit. Keep the original intact, give each boot its own
// copy, and retain the test output separately for diagnosis (also after failures).
function isolate(lease: rig.RigLease, variant: Variant, map: string) {
  const saved = join(lease.paths.dir, "ShooterGame", "Saved");
  const live = join(saved, "SavedArksLocal");
  const backup = join(saved, "bench-client-original");
  const output = join(lease.paths.home, "bench-client", run, variant);
  if (existsSync(backup)) throw Error("Interrupted benchmark, original save held at " + backup);
  mkdirSync(output, { recursive: true });
  const hadSave = existsSync(live);
  const save = join(live, map + ".ark");
  const fingerprint = existsSync(save) ? hash(save) : null;
  if (hadSave) renameSync(live, backup);
  const restore = (success = false) => {
    lease.assertValid();
    if (existsSync(live)) renameSync(live, join(output, "SavedArksLocal"));
    if (hadSave) renameSync(backup, live);
    if (fingerprint && hash(save) !== fingerprint) throw Error("Original world changed");
    // Only discard this invocation's throwaway copy after the original is back.
    if (success && resolve(output).startsWith(resolve(lease.paths.home, "bench-client", run) + sep))
      rmSync(output, { recursive: true, force: true });
  };
  try {
    if (hadSave) cpSync(backup, live, { recursive: true });
  } catch (e) {
    restore();
    throw e;
  }
  return { restore, fingerprint };
}

// A brand new survivor can be in_world while the introductory animation still
// owns input. Wait for movement from an actual key hold before timing the walk.
export function confirmMovement<T extends { pos: [number, number, number] | null }>(
  start: T,
  step: () => T,
  deadline: number,
): T {
  let last = start;
  do {
    const current = step();
    if (last.pos && current.pos && Math.hypot(current.pos[0] - last.pos[0], current.pos[1] - last.pos[1]) > 1)
      return current;
    last = current;
  } while (performance.now() < deadline);
  throw Error("Survivor never responded to forward input");
}

export function frameWindow(text: string, label: string, seconds: number) {
  const events = text.split("\n").flatMap((line) => {
    try {
      const event = JSON.parse(line);
      return event?.label === label ? [event] : [];
    } catch {
      return [];
    }
  });
  const frames = events.filter((event) => event.kind === "live_frames");
  const profiles = events.filter((event) => event.kind === "load_profile");
  const f = frames[0];
  if (frames.length !== 1 || profiles.length > 1 || !Number.isSafeInteger(f.frames) || f.frames < 1 ||
      !Number.isFinite(f.secs) || f.secs < seconds - 0.05 || f.secs > seconds + 1 ||
      ![f.p50_ms, f.p95_ms, f.p99_ms, f.gt_ms, f.rt_ms, f.gpu_ms].every(x => Number.isFinite(x) && x >= 0))
    throw Error("No complete frame window for " + label);
  return {
    frames: Number(f.frames), seconds: Number(f.secs), fps: f.frames / f.secs,
    p50Ms: Number(f.p50_ms), p95Ms: Number(f.p95_ms), p99Ms: Number(f.p99_ms),
    gameMs: Number(f.gt_ms), renderMs: Number(f.rt_ms), gpuTimelineMs: f.gpu_ms > 0 ? Number(f.gpu_ms) : null,
    cpuMsPerFrame: Number.isSafeInteger(f.cpu_100ns) && f.cpu_100ns > 0 ? f.cpu_100ns / 10000 / f.frames : null,
    gtSamples: Number(profiles[0]?.gt_samples ?? 0),
    leaves: checkedLeaves(profiles[0]?.gt_leaves, profiles[0]?.gt_samples),
    suspendedMs: Number(profiles[0]?.sampler_suspended_ms ?? 0),
    top: (profiles[0]?.top_gt ?? []) as string[],
    inclusive: (profiles[0]?.top_gt_incl ?? []) as string[],
  };
}

async function measure(
  lease: rig.RigLease,
  v: Variant,
  map: string,
  seconds: number,
  sha: string,
  opts: ReturnType<typeof options>,
  row: Partial<ReturnType<typeof verifyLoad>>,
) {
  const diag = join(lease.paths.win64, "ark-render-diag.jsonl");
  const before = offset(diag);
  const logBefore = offset(lease.paths.logFile);
  const env: Record<string, string> = v === "opts-off" ? { ARK_ALL_OPTS: "0", ARK_BENCH_NO_FIND_PKG: "1" } : {};
  const profileWalk = opts["profile-walk"];
  const countFrames = profileWalk || opts.frames;
  env.ARK_BENCH_NO_LOAD_SAMPLER = opts["no-load-sampler"] ? "1" : "0";
  env.ARK_BENCH_LEAVES = profileWalk ? "1" : "0";
  env.ARK_BENCH_OPEN_CONTROL = v === "now" && opts["open-control"] ? "1" : "0";
  const systemStart = systemCpu();
  const t = elapsed();
  const pid = stage(v, "launch-to-world", () => rig.up(lease, 600, [], lease.paths.desktop, true, { map, env }));
  const upMs = elapsed() - t;
  const game = (...args: string[]) => rig.openark(["game", ...args, "--pid", String(pid)], [0], undefined, lease);
  const state = () => {
    const s = parseGameState(game("state", "--json"));
    if (s.phase !== "in_world" || s.map?.toLowerCase() !== map.toLowerCase() || !s.pos)
      throw Error("Invalid player state: " + JSON.stringify(s));
    return s;
  };
  const meter = processMeter(pid);
  let gpu: ReturnType<typeof gpuMeter> | undefined;
  try {
    const world = meter.read();
    const startupBackgroundPct = backgroundCpuPct(systemStart, systemCpu(), world.cpu);
    const log = delta(lease.paths.logFile, offset(lease.paths.logFile) < logBefore ? 0 : logBefore);
    const anchor = log.lastIndexOf("openark-agent-" + pid + " serving");
    const load = verifyLoad(delta(diag, before), map, sha, anchor < 0 ? "" : log.slice(anchor));
    Object.assign(row, { ...load, pid, payload: sha, upMs });
    if (opts["no-load-sampler"] && (load.loadSamples || !delta(diag, before).includes("-arknoloadprofile")))
      throw Error("Load sampler control did not take effect");
    const from = stage(v, "spawn", () => {
      game("spawn");
      const initial = state();
      if (!delta(diag, before).includes('"screen":"character_creation"')) return initial;
      return confirmMovement(
        initial,
        () => {
          game("move", "--forward", "1", "--ms", "1000");
          return state();
        },
        performance.now() + 30000,
      );
    });
    const playableMs = elapsed();
    console.log("[bench] playable", from.map, from.pos, load);
    game("console", "t.MaxFPS 60");
    const playOffset = offset(diag);
    // The command may wait until the hold ends. Start sampling concurrently.
    const { cmd, env: slotEnv } = rig.openarkArgs(
      [
        "game",
        "move",
        "--forward",
        "1",
        "--ms",
        String(seconds * 1000),
        "--timeout",
        String(seconds + 15),
        "--pid",
        String(pid),
      ],
      lease,
    );
    const label = "walk-" + pid;
    if (opts.gpu) gpu = gpuMeter(pid);
    const playStart = systemCpu();
    if (countFrames) game("console", "arkprofile " + (profileWalk ? "start " : "frames ") + label);
    const move = Bun.spawn(cmd, {
      cwd: root,
      env: { ...process.env, ...slotEnv },
      stdout: "pipe",
      stderr: "pipe",
      timeout: (seconds + 20) * 1000,
    });
    const output = new Response(move.stdout).text(),
      errors = new Response(move.stderr).text();
    const samples = [meter.read()];
    const end = samples[0].ms + seconds * 1000;
    while (samples.at(-1)!.ms < end && (move.exitCode === null || move.exitCode === 0)) {
      await Bun.sleep(Math.max(1, Math.min(250, Math.ceil(end - performance.now()))));
      samples.push(meter.read());
      gpu?.read();
    }
    const exit = await move.exited;
    const playEnd = systemCpu();
    const gpuEngines = gpu?.close();
    if (countFrames) game("console", "arkprofile stop");
    if (exit !== 0) throw Error("Move failed: " + (await output) + (await errors));

    const metrics = summarize(samples, seconds);
    appendFileSync(
      join(dir, "stages.jsonl"),
      JSON.stringify({
        run,
        variant: v,
        stage: "play",
        ms: metrics.segmentMs,
        ok: true,
        cpu_s: metrics.cpuSeconds,
        peak_mb: metrics.wsPeakMiB,
        bytes_in: metrics.processReadBytes,
        bytes_out: metrics.processWriteBytes,
        items: metrics.samples,
        elapsedMs: elapsed(),
      }) + "\n",
    );
    const to = state();
    const movedCm = deltaCm(from.pos, to.pos);
    if (!movedCm) throw Error("Player did not move during the timed segment");
    const play = delta(diag, playOffset);
    if (/"kind":"(?:boot|payload_loaded|payload_swapped)"/.test(play)) throw Error("Build changed during segment");
    const { gtMsMedian, rtMsMedian, gpuMsMedian, heartbeatCount, hitches, maxFrameMs } = parseDiagDelta(play, map);
    const window = countFrames ? frameWindow(play, "live:" + label, seconds) : undefined;
    if (window && (window.gtSamples > 0) !== Boolean(profileWalk))
      throw Error("Unexpected walk sampler state");
    return {
      pid,
      payload: sha,
      upMs,
      commandToPlayerMs: playableMs,
      launchToPlayerMs: playableMs - t,
      ...load,
      startupCpuSeconds: world.cpu,
      startupBackgroundPct,
      playBackgroundPct: backgroundCpuPct(playStart, playEnd, metrics.cpuSeconds),
      startupPeakMiB: world.peak / 1048576,
      startupReadBytes: world.read,
      ...metrics,
      window,
      gpuEngines,
      walkMode: profileWalk ? "profile" : opts.frames ? "frames" : "process",
      loadSamplerDisabled: Boolean(opts["no-load-sampler"]),
      heartbeatCount,
      cpuMsPerFrame: window?.cpuMsPerFrame,
      from: from.pos,
      to: to.pos,
      movedCm,
      gtMsMedian,
      rtMsMedian,
      gpuMsMedian,
      hitches,
      maxFrameMs,
    };
  } finally {
    gpu?.close();
    meter.close();
  }
}

type Measurement = Awaited<ReturnType<typeof measure>>;
type Row = Partial<Measurement> & {
  pair?: number;
  recorded?: boolean;
  variant: Variant;
  ok: boolean;
  ref?: string;
  buildRef?: string;
  saveSha?: string | null;
  totalMs?: number;
  playableMs?: number;
  error?: string;
  reusedBuild?: boolean;
};

interface OpenStats {
  asset: number;
  asset_us: number;
  control?: number;
  control_us?: number;
}
export function openMeans(s: OpenStats) {
  if (!s.control || s.control >= s.asset || s.control_us === undefined || s.control_us > s.asset_us) return null;
  return { controlUs: s.control_us / s.control, eligibleUs: (s.asset_us - s.control_us) / (s.asset - s.control) };
}

export function report(rows: Row[]) {
  const seconds = (ms?: number) => (ms === undefined ? "-" : (ms / 1000).toFixed(2));
  console.table(
    rows.map((r) => ({
      variant: r.pair ? "pair " + r.pair + (r.loadSamplerDisabled ? " off" : " on") : r.variant,
      status: r.recorded ? "recorded" : r.ok ? "ok" : "incomplete",
      "to player s": seconds(r.playableMs),
      "map s": seconds(r.loadMs),
      "asset open s": r.windowsOpen ? (r.windowsOpen.asset_us / 1e6).toFixed(2) : "-",
      "play s": seconds(r.segmentMs),
      "play CPU s": r.cpuSeconds?.toFixed(2),
      "WS MiB": r.wsMedianMiB?.toFixed(0),
      frames: r.window?.frames ?? "-",
      "CPU ms/frame": r.cpuMsPerFrame?.toFixed(2) ?? "-",
      "p95 ms": r.window?.p95Ms ?? "-",
      "GPU timeline ms*": r.window?.gpuTimelineMs?.toFixed(2) ?? "-",
      "3D %": r.gpuEngines?.busy3dPct?.toFixed(1) ?? "-",
      "copy %": r.gpuEngines?.copyPct?.toFixed(2) ?? "-",
      "walk m": r.movedCm ? (r.movedCm / 100).toFixed(1) : "-",
      "total s": seconds(r.totalMs),
    })),
  );
  for (const r of rows) {
    if (r.gpuEngines) console.log(r.variant, "GPU intervals", r.gpuEngines.samples, r.gpuEngines.reason ?? "");
    if (r.startupBackgroundPct != null && r.playBackgroundPct != null)
      console.log(r.variant, "other CPU use | launch", r.startupBackgroundPct.toFixed(1) + "% | walk", r.playBackgroundPct.toFixed(1) + "%");
    const m = r.windowsOpen && openMeans(r.windowsOpen);
    if (m)
      console.log(
        r.variant,
        "mean Windows open time (us) | control",
        m.controlUs.toFixed(1),
        "| eligible for parallel opens",
        m.eligibleUs.toFixed(1),
      );
  }
  console.log("* GPU timeline time can include waits. A heartbeat alone is not a frame window. opts-off still runs the Tiny loader and VFS.");
  for (const pair of new Set(rows.map(r => r.pair).filter(Boolean))) {
    const on = rows.find(r => r.pair === pair && !r.loadSamplerDisabled);
    const off = rows.find(r => r.pair === pair && r.loadSamplerDisabled);
    if (on?.ok && off?.ok && on.loadMs && off.loadMs && on.loadSamples && off.loadSamples === 0
        && on.saveSha && on.saveSha === off.saveSha && on.payload && on.payload === off.payload)
      console.log("Pair", pair, "map time with sampler minus without (s)", ((on.loadMs-off.loadMs)/1000).toFixed(3));
  }
  const base = rows.find((r) => r.variant === "base");
  const now = rows.find((r) => r.variant === "now");
  if (base?.ok && now?.ok && base.loadMs && now.loadMs && base.saveSha && base.saveSha === now.saveSha &&
      Boolean(base.loadSamplerDisabled) === Boolean(now.loadSamplerDisabled))
    console.log("Current minus previous map load", ((now.loadMs - base.loadMs) / 1000).toFixed(3), "s");
}
interface Result {
  recorded?: Row[];
  run: string;
  map: string;
  slot: string;
  seconds: number;
  elapsedMs: number;
  rows: Row[];
}
export function readResult(file: string): Result {
  const data: Result = JSON.parse(readFileSync(file, "utf8"));
  if (
    !data.run ||
    !data.rows?.length ||
    data.rows.some(
      (r) => !r.ok || !r.segmentMs || r.segmentMs < data.seconds * 1000 || !r.cpuSeconds || !r.movedCm || !r.payload,
    )
  )
    throw Error("Incomplete benchmark. Cannot report as a comparison.");
  return data;
}
export function references(data: Result, map: string, slot: string, seconds: number, saveSha: string | null) {
  const refs = data.rows.filter((r) => r.variant === "base" || r.variant === "opts-off");
  if (
    data.map !== map ||
    data.slot !== slot ||
    data.seconds !== seconds ||
    !saveSha ||
    refs.length !== 2 ||
    refs[0].variant === refs[1].variant ||
    refs.some((r) => r.saveSha !== saveSha || !r.ok)
  )
    throw Error("Need a three-way run from the same rig, map, save and duration");
  return refs.map((r) => ({ ...r, recorded: true }));
}

async function main() {
  const opts = options(process.argv.slice(2));
  if (opts.help) {
    console.log(
      "bun tools/bench-client.ts [--report file.json | --against file.json] [--compare | --variants now,base,opts-off] [--open-control] [--seconds 15] [--map TheIsland] [--slot any|rig-1|rig-2] [--base-ref 69df7a24] [--now-ref HEAD]\nDefault: current commit only. --compare adds the previous build and Tiny with optional fixes off. One launch per leg.",
    );
    console.log("--frames counts actual frames during the walk. --profile-walk also samples game stacks. --no-load-sampler disables stack sampling for overhead checks. --report file.json --symbols output.json resolves all recorded leaves offline.");
    console.log("--sampler-pairs N alternates on/off order on the same save and signed payload with frame counts, 1 to 5 pairs.");
    console.log("--gpu measures the game's busiest 3D and copy engines separately on Windows during movement.");
    return;
  }
  if (opts.report) {
    const data = readResult(opts.report);
    console.log("Recorded", data.run, data.map, data.slot, "total", data.elapsedMs, "ms");
    report([...data.rows, ...(data.recorded ?? [])]);
    if (opts.symbols) {
      const rows = data.rows.map(r => ({
        variant: r.variant, pid: r.pid, payload: r.payload,
        load: r.loadLeaves && symbolizeLeaves(checkedLeaves(r.loadLeaves.rows, r.loadLeaves.samples)!),
        walk: r.window?.leaves && symbolizeLeaves(checkedLeaves(r.window.leaves.rows, r.window.leaves.samples)!),
      }));
      if (!rows.some(r => r.load || r.walk)) throw Error("No complete sample tables. Run --profile-walk on a supported build.");
      writeFileSync(opts.symbols, JSON.stringify({run: data.run, rows}, null, 2), { flag: "wx" });
    }
    return;
  }
  mkdirSync(dir, { recursive: true });
  const history = opts.against ? readResult(opts.against) : null;
  const slot = opts.slot === "any" && history ? history.slot : opts.slot;
  if (!["any", "rig-1", "rig-2"].includes(slot)) throw Error("Invalid rig slot");
  const refs = new Map<string, ReturnType<typeof resolveRef>>();
  for (const v of opts.variants) {
    const which = v === "base" ? "base" : "now";
    if (!refs.has(which)) refs.set(which, resolveRef(opts[which === "base" ? "base-ref" : "now-ref"]));
  }
  const lease = stage("all", "lease", () =>
    rig.acquire("bench-" + process.pid, opts.pairs ? 7200 : 1800, slot === "any" ? {} : { slot: slot as rig.RigSlotName, only: true }),
  );
  const rows: Row[] = [];
  let recorded: Row[] = [];
  const save = () =>
    writeFileSync(
      join(dir, run + ".json"),
      JSON.stringify(
        {
          run,
          map: opts.map,
          seconds: opts.seconds,
          slot: lease.slot,
          elapsedMs: elapsed(),
          rows,
          against: history?.run,
          recorded,
        },
        null,
        2,
      ),
    );
  try {
    const loader = join(lease.paths.win64, "d3d11.dll");
    const initialFiles = [
      loader,
      join(lease.paths.win64, "ark_symbols.bin"),
      ...[".ark-patcher-stream.json", ".ark-patcher-state.json"].map((x) => join(lease.paths.dir, x)),
    ];
    const payload = join(lease.paths.win64, "ark-payload");
    const managed = () =>
      (existsSync(payload) ? readdirSync(payload) : [])
        .filter((x) => /^payload-v\d+\.(dll|manifest\.json)$/.test(x) || ["state.json", "swap-now.txt"].includes(x))
        .map((x) => join(payload, x));
    const previous = new Map(
      [...initialFiles, ...managed()].map((file) => [file, existsSync(file) ? readFileSync(file) : null] as const),
    );
    try {
      for (const {variant, pair, disabled} of schedule(opts)) {
        const row: Row = { variant, ok: false, pair, loadSamplerDisabled: disabled };
        rows.push(row);
        const t = rows.length === 1 ? 0 : elapsed();
        try {
          const { sha, build } = refs.get(variant === "base" ? "base" : "now")!;
          Object.assign(row, { ref: sha, buildRef: build });
          if (rig.rigPid(lease.slot)) throw Error("Slot occupied, refusing to replace game");
          if (pair && rig.jonPids().length) throw Error("Player ARK opened during benchmark");
          const built = stage(variant, "build-and-stage", () => prepare(lease, build, dir));
          row.reusedBuild = built.reused;
          if (!((rig.freeVramMiB() ?? 0) >= 512)) throw Error("Cannot verify 512 MiB spare VRAM");
          const fixture = stage(variant, "copy-save", () => isolate(lease, variant, opts.map));
          row.saveSha = fixture.fingerprint;
          try {
            if (history) {
              recorded = references(history, opts.map, lease.slot, opts.seconds, row.saveSha);
              console.log("Historical comparison", history.run, "(only now is fresh)");
            }
            if (pair && (!row.saveSha || rows[0].saveSha !== row.saveSha || (rows.length > 1 && rows[0].payload !== built.sha12)))
              throw Error("Sampler pairs require an unchanged save and payload");
            Object.assign(
              row,
              await measure(lease, variant, opts.map, opts.seconds, built.sha12,
                pair ? { ...opts, frames: true, "no-load-sampler": disabled } : opts, row),
            );
            if (pair && !disabled && !row.loadSamples) throw Error("Missing enabled sampler control");
            row.playableMs = row.commandToPlayerMs! - t;
            save();
          } finally {
            stage(variant, "shutdown", () => rig.down(lease));
            fixture.restore(row.segmentMs !== undefined);
          }
          row.ok = true;
        } catch (e) {
          row.error = String(e);
          throw e;
        } finally {
          row.totalMs = elapsed() - t;
          save();
          if (row.error) console.error(row.error);
        }
      }
    } finally {
      lease.assertValid();
      if (!rig.rigPid(lease.slot)) {
        for (const file of managed()) if (!previous.has(file)) rmSync(file, { force: true });
        for (const [file, bytes] of previous) {
          if (!bytes) rmSync(file, { force: true });
          else if (!existsSync(file) || !readFileSync(file).equals(bytes)) writeFileSync(file, bytes);
        }
      }
    }
  } finally {
    lease.release();
    save();
    report([...rows, ...recorded]);
    console.log("[bench] total", elapsed(), "ms", join(dir, run + ".json"));
  }
}
if (import.meta.main) await main();

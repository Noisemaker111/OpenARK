#!/usr/bin/env bun
// Durable fast dev-loop CLI for the ASA Rust Vulkan renderer:
// - `replay` (~0.45 s cold / ~70 ms hot): builds with `--profile fast` (lto=false, cgu=16), hot-loads
//   live.wgsl on RTX 3070, runs Rayon-parallel deterministic RGBA byte parity (SSIM, CIELAB dE,
//   Laplacian HF sharpness, Sobel edge alignment, contrast, worst-64x64 tiles) + baseline delta.
// - `watch`: single persistent Vulkan + RefParityCache process (~70 ms per WGSL edit, zero respawn!).
// - `check`: `--profile fast` parallel test runner over dirty crates (`--all` runs full suite in parallel).
// - `live`: builds production `--release` (LTO) DLLs, runs hidden TheIsland_WP proof, refreshes snapshot.

import {
  appendFileSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  statSync,
  watch,
  writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";

const REPO = resolve(import.meta.dir, "../../..");
const RUNS_DIR = join(REPO, ".runs/renderer");
const DEFAULT_SCENE = join(RUNS_DIR, "island-scene.bin");
const DEFAULT_REF = join(RUNS_DIR, "island-ref.png");
const DEFAULT_DIFF_PNG = join(RUNS_DIR, "parity-diff.png");
const DEFAULT_REPORT = join(RUNS_DIR, "parity-report.json");
const DEFAULT_BASELINE = join(RUNS_DIR, "parity-baseline.json");
const PERF_JSONL = join(RUNS_DIR, "devloop-perf.jsonl");
const DEFAULT_WGSL = join(REPO, "crates/ark-vk-renderer/src/live.wgsl");
const FAST_REPLAY_BIN = join(REPO, "crates/ark-renderer-host/target/fast/ark_vk_replay.exe");

interface RegionMetric {
  name: string;
  score_100: number;
  ssim: number;
  delta_e: number;
  hf_ratio: number;
  edge_corr: number;
  contrast_ratio: number;
  luma_delta: number;
  chroma_ratio: number;
  mae_rgb: number;
  diagnosis: string;
}

interface ParityJson {
  width: number;
  height: number;
  gpu_ms: number;
  replay_ms?: number;
  diff_png?: string;
  regions: RegionMetric[];
  worst_tiles: Array<{
    x: number;
    y: number;
    region: string;
    ssim: number;
    delta_e: number;
    hf_ratio: number;
    edge_corr: number;
    luma_delta: number;
    diagnosis: string;
  }>;
}

const RUN_ID = `r-${Date.now().toString(36)}`;
const tStart = performance.now();
function stamp(): string {
  const s = (performance.now() - tStart) / 1000;
  const m = Math.floor(s / 60);
  const rem = (s - m * 60).toFixed(1).padStart(4, "0");
  return `[${String(m).padStart(2, "0")}:${rem}]`;
}

function log(msg: string) {
  console.log(`${stamp()} ${msg}`);
}

function fail(msg: string): never {
  console.error(`${stamp()} FAIL ${msg}`);
  process.exit(1);
}

function recordPerf(stage: string, ms: number, items = 0, extra: Record<string, unknown> = {}) {
  mkdirSync(RUNS_DIR, { recursive: true });
  const rec = {
    run: RUN_ID,
    ts: new Date().toISOString(),
    stage,
    ms: Number(ms.toFixed(1)),
    items,
    ...extra,
  };
  appendFileSync(PERF_JSONL, `${JSON.stringify(rec)}\n`);
}

function runSync(cmd: string[], envExtra: Record<string, string> = {}): { stdout: string; code: number } {
  const proc = Bun.spawnSync(cmd, {
    cwd: REPO,
    env: { ...process.env, ...envExtra },
    stdout: "pipe",
    stderr: "inherit",
  });
  const stdout = new TextDecoder().decode(proc.stdout);
  if (stdout.trim().length > 0) process.stdout.write(stdout);
  return { stdout, code: proc.exitCode ?? 1 };
}

async function runAsync(
  label: string,
  cmd: string[],
  envExtra: Record<string, string> = {},
): Promise<{ label: string; code: number; ms: number; stdout: string; stderr: string }> {
  const t0 = performance.now();
  const proc = Bun.spawn(cmd, {
    cwd: REPO,
    env: { ...process.env, ...envExtra },
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, code] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { label, code, ms: performance.now() - t0, stdout, stderr };
}

function newestMtime(paths: string[]): number {
  let latest = 0;
  for (const p of paths) {
    if (!existsSync(p)) continue;
    const mt = statSync(p).mtimeMs;
    if (mt > latest) latest = mt;
  }
  return latest;
}

function resolveRefPng(explicitRef?: string): string | undefined {
  if (explicitRef && existsSync(explicitRef)) return explicitRef;
  if (existsSync(DEFAULT_REF)) return DEFAULT_REF;
  if (!existsSync(RUNS_DIR)) return undefined;
  let bestPath: string | undefined;
  let bestMtime = 0;
  for (const entry of readdirSync(RUNS_DIR, { withFileTypes: true })) {
    if (!entry.isDirectory() || !entry.name.startsWith("island-")) continue;
    const candidate = join(RUNS_DIR, entry.name, "renderer-on.png");
    if (!existsSync(candidate)) continue;
    const mt = statSync(candidate).mtimeMs;
    if (mt > bestMtime) {
      bestMtime = mt;
      bestPath = candidate;
    }
  }
  return bestPath;
}

function needsReplayBuild(): boolean {
  if (!existsSync(FAST_REPLAY_BIN)) return true;
  const binTime = statSync(FAST_REPLAY_BIN).mtimeMs;
  const srcTime = newestMtime([
    join(REPO, "crates/ark-vk-renderer/Cargo.toml"),
    join(REPO, "crates/ark-vk-renderer/src/lib.rs"),
    join(REPO, "crates/ark-vk-renderer/src/live/mod.rs"),
    join(REPO, "crates/ark-vk-renderer/src/live/passes.rs"),
    join(REPO, "crates/ark-vk-renderer/src/live/pipelines.rs"),
    join(REPO, "crates/ark-vk-renderer/src/live/resources.rs"),
    join(REPO, "crates/ark-vk-renderer/src/parity.rs"),
    join(REPO, "crates/ark-vk-renderer/src/snapshot.rs"),
    join(REPO, "crates/ark-vk-renderer/src/bin/ark_vk_replay.rs"),
  ]);
  return srcTime > binTime;
}

function ensureReplayBuilt() {
  if (!needsReplayBuild()) {
    log("replay binary up to date (0.0s build — WGSL hot-loaded from disk)");
    return;
  }
  log("-> building ark_vk_replay (--profile fast, lto=false, cgu=16)");
  const t0 = performance.now();
  const res = runSync(
    [
      "cargo",
      "build",
      "--profile",
      "fast",
      "--manifest-path",
      "crates/ark-vk-renderer/Cargo.toml",
      "--bin",
      "ark_vk_replay",
    ],
    { CARGO_TARGET_DIR: "crates/ark-renderer-host/target" },
  );
  const ms = performance.now() - t0;
  recordPerf("build_replay_fast", ms, 1);
  if (res.code !== 0) fail(`cargo build ark_vk_replay exited ${res.code}`);
  log(`ok ark_vk_replay built (${(ms / 1000).toFixed(2)}s)`);
}

function printBaselineDelta(cur: ParityJson, base: ParityJson) {
  const baseMap = new Map(base.regions.map((r) => [r.name, r]));
  const dGpu = cur.gpu_ms - base.gpu_ms;
  console.log(
    `delta vs baseline: gpu_ms ${base.gpu_ms.toFixed(3)} -> ${cur.gpu_ms.toFixed(3)} (${dGpu >= 0 ? "+" : ""}${dGpu.toFixed(3)}ms)`,
  );
  for (const r of cur.regions) {
    const b = baseMap.get(r.name);
    if (!b) continue;
    const ds = r.score_100 - b.score_100;
    const dssim = r.ssim - b.ssim;
    const dde = r.delta_e - b.delta_e;
    const dhf = r.hf_ratio - b.hf_ratio;
    const tag = ds > 0.3 ? "BETTER" : ds < -0.3 ? "WORSE " : "SAME  ";
    console.log(
      `  [${tag}] ${r.name.padEnd(12)} score ${ds >= 0 ? "+" : ""}${ds.toFixed(1)}% | SSIM ${dssim >= 0 ? "+" : ""}${dssim.toFixed(3)} | dE ${dde >= 0 ? "+" : ""}${dde.toFixed(1)} | HF ${dhf >= 0 ? "+" : ""}${dhf.toFixed(2)}x`,
    );
  }
}

function cmdReplay(args: string[]): number {
  const wgsl = args.includes("--wgsl") ? args[args.indexOf("--wgsl") + 1] : DEFAULT_WGSL;
  const scene = args.includes("--scene") ? args[args.indexOf("--scene") + 1] : DEFAULT_SCENE;
  const explicitRef = args.includes("--ref") ? args[args.indexOf("--ref") + 1] : undefined;
  const diffOut = args.includes("--diff-out") ? args[args.indexOf("--diff-out") + 1] : DEFAULT_DIFF_PNG;
  const noDiff = args.includes("--no-diff");
  const saveBaseline = args.includes("--save-baseline");
  const gate = args.includes("--gate");
  const benchHot = args.includes("--bench-hot");
  const writePng = args.includes("--png");
  const jsonOnly = args.includes("--json");
  if (!existsSync(scene)) {
    fail(`missing scene snapshot ${scene} — run 'bun client/crates/asa-client-prof/render-dev.ts live' once`);
  }
  const refPng = resolveRefPng(explicitRef);
  ensureReplayBuilt();
  mkdirSync(dirname(DEFAULT_REPORT), { recursive: true });
  const cmd = [
    FAST_REPLAY_BIN,
    "--scene",
    scene,
    "--wgsl",
    wgsl,
    "--frames",
    "3",
    "--json-out",
    DEFAULT_REPORT,
  ];
  if (jsonOnly) cmd.push("--json");
  if (writePng) cmd.push("--out", join(RUNS_DIR, "replay.png"));
  if (refPng) {
    cmd.push("--ref", refPng);
    if (!noDiff) cmd.push("--diff-out", diffOut);
    if (writePng) cmd.push("--compare", join(RUNS_DIR, "compare.png"));
  }
  if (gate) cmd.push("--max-gpu-ms", "6.5");
  if (benchHot) cmd.push("--bench-hot");

  if (!jsonOnly) log(`-> byte-parity replay ${scene}${refPng ? ` vs ${refPng}` : ""}`);
  const t0 = performance.now();
  const res = runSync(cmd);
  const ms = performance.now() - t0;
  recordPerf("replay", ms, 1, { gate, benchHot, diff: !noDiff && Boolean(refPng) });
  if (res.code !== 0) {
    console.error(`${stamp()} FAIL ark_vk_replay exited ${res.code}`);
    return res.code;
  }
  if (!jsonOnly && existsSync(DEFAULT_REPORT)) {
    const cur = JSON.parse(readFileSync(DEFAULT_REPORT, "utf8")) as ParityJson;
    if (existsSync(DEFAULT_BASELINE) && !saveBaseline) {
      const base = JSON.parse(readFileSync(DEFAULT_BASELINE, "utf8")) as ParityJson;
      printBaselineDelta(cur, base);
    }
    if (saveBaseline || !existsSync(DEFAULT_BASELINE)) {
      writeFileSync(DEFAULT_BASELINE, JSON.stringify(cur, null, 2));
      log(`ok saved byte-parity baseline -> ${DEFAULT_BASELINE}`);
    }
  }
  if (!jsonOnly) {
    log(
      `ok byte-parity replay done (${(ms / 1000).toFixed(2)}s)${!noDiff && refPng ? ` | contact sheet -> ${diffOut}` : ""}`,
    );
  }
  return 0;
}

function cmdWatch(args: string[]) {
  const wgsl = args.includes("--wgsl") ? args[args.indexOf("--wgsl") + 1] : DEFAULT_WGSL;
  const scene = args.includes("--scene") ? args[args.indexOf("--scene") + 1] : DEFAULT_SCENE;
  const explicitRef = args.includes("--ref") ? args[args.indexOf("--ref") + 1] : undefined;
  const diffOut = args.includes("--diff-out") ? args[args.indexOf("--diff-out") + 1] : DEFAULT_DIFF_PNG;
  const noDiff = args.includes("--no-diff");
  if (!existsSync(scene)) fail(`missing scene snapshot ${scene}`);
  const refPng = resolveRefPng(explicitRef);
  ensureReplayBuilt();
  const cmd = [
    FAST_REPLAY_BIN,
    "--scene",
    scene,
    "--wgsl",
    wgsl,
    "--stdin",
    "--frames",
    "2",
    "--json-out",
    DEFAULT_REPORT,
  ];
  if (refPng) {
    cmd.push("--ref", refPng);
    if (!noDiff) cmd.push("--diff-out", diffOut);
  }
  log(`-> starting persistent warm GPU daemon (${wgsl}, OS fs.watch -> stdin, zero polling)`);
  const child = Bun.spawn(cmd, {
    cwd: REPO,
    stdin: "pipe",
    stdout: "inherit",
    stderr: "inherit",
  });
  let debounce: ReturnType<typeof setTimeout> | null = null;
  const watcher = watch(wgsl, () => {
    if (debounce) clearTimeout(debounce);
    debounce = setTimeout(() => {
      child.stdin.write("reload\n");
      child.stdin.flush();
    }, 60);
  });
  process.on("SIGINT", () => {
    watcher.close();
    child.stdin.write("quit\n");
    child.stdin.end();
    process.exit(0);
  });
}

function dirtyPaths(): string[] {
  const r = Bun.spawnSync(["git", "status", "--porcelain"], { cwd: REPO, stdout: "pipe" });
  const text = new TextDecoder().decode(r.stdout);
  return text
    .split(/\r?\n/)
    .map((l) => l.slice(3).trim())
    .filter(Boolean);
}

async function cmdCheck(args: string[]) {
  const runAll = args.includes("--all");
  const releaseMode = args.includes("--release");
  const profileArgs = releaseMode ? ["--release"] : ["--profile", "fast"];
  const profileDir = releaseMode ? "release" : "fast";
  const hostEnv = { CARGO_TARGET_DIR: "crates/ark-renderer-host/target" };
  const clientEnv = { CARGO_TARGET_DIR: "client/target" };

  const dirty = dirtyPaths();
  const touched = (prefix: string) => runAll || dirty.some((p) => p.startsWith(prefix));
  const touchedHost =
    runAll ||
    touched("crates/ark-simd/") ||
    touched("crates/ark-ue-bridge/") ||
    touched("crates/ark-vk-renderer/") ||
    touched("crates/ark-renderer-host/");
  const touchedClient = runAll || touched("client/crates/asa-client-prof/") || touched("client/crates/asa-client-loader/");

  const jobs: Array<() => Promise<{ label: string; code: number; ms: number; stdout: string; stderr: string }>> = [];

  // Host crates share CARGO_TARGET_DIR, so run the minimal needed subset cleanly while client runs in parallel!
  const runHostChain = async () => {
    const t0 = performance.now();
    const crates: string[] = [];
    if (touched("crates/ark-simd/")) crates.push("crates/ark-simd/Cargo.toml");
    if (touched("crates/ark-ue-bridge/")) crates.push("crates/ark-ue-bridge/Cargo.toml");
    if (touched("crates/ark-vk-renderer/")) crates.push("crates/ark-vk-renderer/Cargo.toml");
    if (touchedHost) crates.push("crates/ark-renderer-host/Cargo.toml");
    if (crates.length === 0) {
      return { label: "host-crates", code: 0, ms: 0, stdout: "skipped (no dirty host crates)\n", stderr: "" };
    }
    let out = "";
    let err = "";
    for (const m of crates) {
      const r = await runAsync(m, ["cargo", "test", ...profileArgs, "--manifest-path", m], hostEnv);
      out += `[${m} ${(r.ms / 1000).toFixed(2)}s]\n${r.stdout}`;
      err += r.stderr;
      recordPerf(`test_${m.split("/")[1]}`, r.ms, 1, { profile: profileDir });
      if (r.code !== 0) return { label: m, code: r.code, ms: performance.now() - t0, stdout: out, stderr: err };
    }
    return { label: `host(${crates.length})`, code: 0, ms: performance.now() - t0, stdout: out, stderr: err };
  };

  if (touchedHost) jobs.push(runHostChain);
  if (touchedClient) {
    jobs.push(async () => {
      // Only test our owned client renderer crates unless --all is requested!
      const cmd = runAll
        ? ["cargo", "test", "--release", "--manifest-path", "client/Cargo.toml"]
        : ["cargo", "test", "--release", "--manifest-path", "client/Cargo.toml", "-p", "asa-client-prof", "renderer::"];
      const r = await runAsync("client-tests", cmd, clientEnv);
      recordPerf("test_client", r.ms, 1, { runAll });
      return r;
    });
  }

  log(`-> parallel check (${profileDir}, ${runAll ? "ALL crates" : "dirty crates only"})`);
  const tAll = performance.now();
  const results = await Promise.all(jobs.map((fn) => fn()));
  for (const r of results) {
    if (r.code !== 0) {
      process.stderr.write(r.stderr);
      process.stdout.write(r.stdout);
      fail(`${r.label} failed (${(r.ms / 1000).toFixed(2)}s)`);
    }
    const summaryLines = r.stdout
      .split(/\r?\n/)
      .filter((l) => l.includes("test result:") || l.startsWith("[crates/"));
    log(`ok ${r.label} (${(r.ms / 1000).toFixed(2)}s) ${summaryLines.join(" | ")}`);
  }

  if (runAll || touchedHost) {
    const tDll = performance.now();
    const buildDll = runSync(
      ["cargo", "build", ...profileArgs, "--manifest-path", "crates/ark-renderer-host/Cargo.toml"],
      hostEnv,
    );
    if (buildDll.code !== 0) fail("ark-renderer-host DLL build failed");
    const hostDll = join(REPO, `crates/ark-renderer-host/target/${profileDir}/ark_renderer_host.dll`);
    const dt = runSync(
      [
        "cargo",
        "test",
        "--release",
        "--manifest-path",
        "client/Cargo.toml",
        "-p",
        "asa-client-prof",
        "dynamic_loader_uses_the_shipped_export_table_and_live_mode",
        "--",
        "--ignored",
      ],
      { ...clientEnv, ASA_RENDERER_HOST_PATH: hostDll },
    );
    recordPerf("test_shipped_dll", performance.now() - tDll, 1, { profile: profileDir });
    if (dt.code !== 0) fail("dynamic loader shipped DLL test failed");
  }

  const totalMs = performance.now() - tAll;
  recordPerf("check_total", totalMs, results.length, { profile: profileDir, runAll });
  log(`ok check complete in ${(totalMs / 1000).toFixed(2)}s`);
}

function cmdLive() {
  const hostEnv = { CARGO_TARGET_DIR: "crates/ark-renderer-host/target" };
  const clientEnv = { CARGO_TARGET_DIR: "client/target" };
  log("-> building production --release DLLs (ark-renderer-host + asa-client-loader + asa-client-prof)");
  const tBuild = performance.now();
  if (
    runSync(
      ["cargo", "build", "--release", "--manifest-path", "crates/ark-renderer-host/Cargo.toml"],
      hostEnv,
    ).code !== 0
  ) {
    fail("ark-renderer-host release build failed");
  }
  if (
    runSync(
      [
        "cargo",
        "build",
        "--release",
        "--manifest-path",
        "client/Cargo.toml",
        "-p",
        "asa-client-loader",
        "-p",
        "asa-client-prof",
      ],
      clientEnv,
    ).code !== 0
  ) {
    fail("client release build failed");
  }
  recordPerf("live_build_release", performance.now() - tBuild, 3);

  mkdirSync(RUNS_DIR, { recursive: true });
  log(`-> running live hidden proof + capturing scene snapshot -> ${DEFAULT_SCENE}`);
  const tLive = performance.now();
  const res = runSync(["bun", "client/crates/asa-client-prof/prove-renderer.ts"], {
    ASA_RENDERER_DUMP_SCENE: DEFAULT_SCENE,
  });
  recordPerf("live_prove", performance.now() - tLive, 1);
  if (res.code !== 0) fail(`prove-renderer.ts exited ${res.code}`);

  const match = res.stdout.match(/"output":"([^"]+)"/);
  if (match) {
    const runDir = match[1].replace(/\\\\/g, "\\");
    const refPng = join(runDir, "renderer-on.png");
    if (existsSync(refPng)) {
      copyFileSync(refPng, DEFAULT_REF);
      log(`ok refreshed reference ${DEFAULT_REF} from ${refPng}`);
    }
  }
  if (!existsSync(DEFAULT_SCENE)) {
    fail(`expected captured snapshot at ${DEFAULT_SCENE} but file was not written`);
  }
  const mb = (statSync(DEFAULT_SCENE).size / (1024 * 1024)).toFixed(1);
  log(`ok live proof & snapshot capture complete (${mb} MiB)`);
}

const sub = process.argv[2] ?? "replay";
const rest = process.argv.slice(3);
switch (sub) {
  case "replay": {
    const rc = cmdReplay(rest);
    if (rc !== 0) process.exit(rc);
    break;
  }
  case "watch":
    cmdWatch(rest);
    break;
  case "check":
    await cmdCheck(rest);
    break;
  case "live":
    cmdLive();
    break;
  default:
    console.error(
      "Usage: bun client/crates/asa-client-prof/render-dev.ts <replay|watch|check|live> [--all] [--gate] [--bench-hot] [--save-baseline] [--png] [--ref <png>] [--diff-out <png>] [--no-diff] [--json]",
    );
    process.exit(2);
}

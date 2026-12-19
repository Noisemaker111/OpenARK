#!/usr/bin/env bun
// Client benchmark CLI: stock (no payload) vs a base payload ref vs now, same rig slot,
// same map, same timed in-world segment. External process sampling (CPU seconds, working
// set) covers every variant; payload variants additionally yield sampler function shares,
// heartbeat GT/RT/GPU medians and hitch counts from the diag delta this run produced.
//
// Usage:
//   bun tools/bench-client.ts [--map TheIsland] [--seconds 15]
//                             [--variants stock,base,now]
//                             [--base-ref <sha>] [--now-ref <sha>] [--slot rig-1]
// Defaults: base = the commit before the streamfix integration branch, now = its HEAD.
// Results: target/bench-client/<stamp>.json (one file per invocation) + printed table.
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, statSync, unlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const ROOT = join(import.meta.dir, "..");
const OWNER = "bench-client";

export type VariantName = "stock" | "base" | "now";

export interface VariantResult {
  variant: VariantName;
  ref?: string;
  ok: boolean;
  error?: string;
  upSeconds?: number;
  segmentSeconds?: number;
  cpuSeconds?: number;
  wsPeakMiB?: number;
  wsMedianMiB?: number;
  // payload-only (null on stock)
  loadMs?: number | null;
  findPackageSharePct?: number | null;
  openReadSharePct?: number | null;
  gtMsMedian?: number | null;
  rtMsMedian?: number | null;
  gpuMsMedian?: number | null;
  ramMedianMiB?: number | null;
  hitches?: number | null;
  maxFrameMs?: number | null;
  l2Bytes?: number | null;
}

export interface DiagSummary {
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
  let loadMs = 0;
  let samples = 0;
  let findPkgW = 0;
  let openReadW = 0;
  const gt: number[] = [], rt: number[] = [], gpu: number[] = [], ram: number[] = [];
  let hitches = 0, maxFrameMs = 0;
  let l2Bytes: number | null = null;
  for (const line of text.split("\n")) {
    if (!line) continue;
    let j: any;
    try { j = JSON.parse(line); } catch { continue; }
    if (j.kind === "load_profile" && typeof j.label === "string" && j.label.includes(`load_map:/Game/Maps/${map}`)) {
      loadMs += j.dur_ms ?? 0;
      samples += j.gt_samples ?? 0;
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
    findPackageSharePct: samples ? (100 * findPkgW) / samples : null,
    openReadSharePct: samples ? (100 * openReadW) / samples : null,
    gtMsMedian: median(gt), rtMsMedian: median(rt), gpuMsMedian: median(gpu),
    ramMedianMiB: median(ram), hitches, maxFrameMs, l2Bytes,
  };
}

function sh(args: string[], opts: { timeoutS?: number; capture?: boolean } = {}): { code: number; out: string } {
  const r = spawnSync("bun.exe", ["tools/accept/rig.ts", ...args], {
    cwd: ROOT,
    encoding: "utf8",
    timeout: (opts.timeoutS ?? 120) * 1000,
    env: { ...process.env, OPENARK_OWNER: OWNER },
    maxBuffer: 64 * 1024 * 1024,
  });
  const out = `${r.stdout ?? ""}${r.stderr ?? ""}`;
  if (!opts.capture) process.stdout.write(out);
  return { code: r.status ?? 1, out };
}

const sleepMs = (ms: number) => new Promise((r) => setTimeout(r, ms));

interface SlotInfo { slot: string; win64: string; diag: string; exe: string }

function slotPaths(slot: string): SlotInfo {
  const { out } = sh(["paths", "--slot", slot], { capture: true });
  const line = out.split("\n").find((l) => l.includes(slot)) ?? out;
  const root = (line.match(/[A-Za-z]:\\[^\s]+/) ?? [])[0] ?? join(process.env.LOCALAPPDATA ?? "", "OpenARK-accept", slot, "ARK (Stream)");
  const win64 = join(root.replace(/^.*?ARK \(Stream\)/, (m) => m), "ShooterGame", "Binaries", "Win64");
  return { slot, win64, diag: join(win64, "ark-render-diag.jsonl"), exe: join(win64, "ShooterGame.exe") };
}

interface ProcSample { cpuS: number; wsMiB: number }

/** One external sample of the slot's ShooterGame process (works with no payload loaded). */
function sampleProc(exe: string): ProcSample | null {
  const esc = exe.replace(/'/g, "''");
  const r = spawnSync("powershell", ["-NoProfile", "-Command",
    `$p = Get-CimInstance Win32_Process -Filter "ExecutablePath='${esc}'" -ErrorAction SilentlyContinue | Select-Object -First 1; if ($p) { "{0}|{1}" -f [math]::Round(($p.KernelModeTime+$p.UserModeTime)/10000000,2), [math]::Round($p.WorkingSetSize/1048576,1) }`],
    { encoding: "utf8", timeout: 20000 });
  const m = (r.stdout ?? "").trim().match(/^([\d.]+)\|([\d.]+)/);
  return m ? { cpuS: Number(m[1]), wsMiB: Number(m[2]) } : null;
}

/** Builds OpenARK.exe into this checkout's accept target once (rig `up` requires it even for the stock leg). */
function ensureOpenarkExe(): void {
  const exe = join(ROOT, "target", "accept", "cargo", "fast", "ark-patcher.exe");
  if (existsSync(exe)) return;
  const cargo = join(process.env.USERPROFILE ?? "", ".cargo", "bin", "cargo.exe");
  const r = spawnSync(existsSync(cargo) ? cargo : "cargo.exe",
    ["build", "-q", "--profile", "fast", "--bin", "ark-patcher", "--target-dir", join(ROOT, "target", "accept", "cargo")],
    { cwd: join(ROOT, "installer"), encoding: "utf8", timeout: 600000, shell: false });
  if (r.status !== 0) throw new Error(`ark-patcher build failed (exit ${r.status}): ${String(r.stderr ?? "").slice(-500)}`);
}

/** Copies loader + symbols into the slot Win64 from wherever a ref build staged them
 *  (rig launch repairs missing files from THIS checkout's accept bin, but `install --ref`
 *  builds inside the ref checkout — bridge the two so launch never needs repair). */
function ensureLoaderStaged(info: SlotInfo, ref?: string): void {
  const roots = [
    join(ROOT, "target", "accept", "bin"),
    ...(ref ? [join(ROOT, "target", "accept", "ref", ref.slice(0, 12), "target", "accept", "bin")] : []),
  ];
  const findFile = (name: string): string | null => {
    const walk = (dir: string, depth: number): string | null => {
      if (depth < 0 || !existsSync(dir)) return null;
      for (const e of readdirSync(dir, { withFileTypes: true })) {
        const p = join(dir, e.name);
        if (e.isFile() && e.name === name) return p;
        if (e.isDirectory()) { const hit = walk(p, depth - 1); if (hit) return hit; }
      }
      return null;
    };
    for (const r of roots) { const hit = walk(r, 3); if (hit) return hit; }
    return null;
  };
  for (const f of ["d3d11.dll", "ark_symbols.bin"]) {
    const dest = join(info.win64, f);
    if (!existsSync(dest)) {
      const src = findFile(f);
      if (!src) throw new Error(`${f} not found under ${roots.join(", ")} after install`);
      copyFileSync(src, dest);
      console.log(`[bench] staged ${f} from ${src}`);
    }
  }
}

function stageVariant(info: SlotInfo, variant: VariantName, ref?: string): void {
  sh(["down", "--keep"], { capture: true });
  ensureOpenarkExe();
  // Undo a previous stock leg first: payload cache dir renamed aside (see below).
  const cacheDir = join(info.win64, "ark-payload");
  const cacheBak = join(info.win64, "ark-payload.stock-bak");
  if (!existsSync(cacheDir) && existsSync(cacheBak)) renameSync(cacheBak, cacheDir);
  if (variant === "stock") {
    // True stock gameplay: Tiny readiness needs the loader + symbols present, but the
    // payload cache moved aside means the loader activates nothing (payload_none path).
    // Install once so loader/symbols exist, then hide every payload copy.
    const inst = sh(["install", "--ref", ref ?? "6518c0fb"], { timeoutS: 1200, capture: true });
    if (inst.code !== 0) throw new Error(`rig install (for stock staging) failed (exit ${inst.code}): ${inst.out.slice(-600)}`);
    sh(["down", "--keep"], { capture: true });
    ensureLoaderStaged(info, ref ?? "6518c0fb");
    const dll = join(info.win64, "ark_payload.dll");
    if (existsSync(dll)) unlinkSync(dll);
    if (existsSync(cacheDir)) renameSync(cacheDir, cacheBak);
    console.log(`[bench] stock: payload cache hidden, loader inert`);
    return;
  }
  const r = sh(["install", "--ref", ref!], { timeoutS: 1200 });
  if (r.code !== 0) throw new Error(`rig install --ref ${ref} failed (exit ${r.code})`);
  ensureLoaderStaged(info, ref);
}

async function runVariant(info: SlotInfo, variant: VariantName, ref: string | undefined, map: string, seconds: number): Promise<VariantResult> {
  const res: VariantResult = { variant, ref, ok: false };
  try {
    stageVariant(info, variant, ref);
    const diagBefore = existsSync(info.diag) ? statSync(info.diag).size : 0;
    const samples: ProcSample[] = [];
    let stop = false;
    const sampler = (async () => {
      while (!stop) {
        const s = sampleProc(info.exe);
        if (s) samples.push(s);
        await sleepMs(500);
      }
    })();
    const t0 = Date.now();
    const up = sh(["up", "--map", map, "--timeout", "600"], { timeoutS: 660 });
    res.upSeconds = (Date.now() - t0) / 1000;
    if (up.code !== 0) throw new Error(`rig up failed (exit ${up.code})`);
    const segStart = Date.now();
    if (variant === "stock") {
      // No payload agent exists to walk with; hold the same in-world dwell externally.
      await sleepMs(seconds * 1000);
    } else {
      // t.MaxFPS 0 for the window only: at the 60fps cap, UE4's GGPUFrameTime includes the
      // Present() wait (~16.5ms), which would swamp real GPU cost in the comparison.
      const steps = ["console:t.MaxFPS 0", `console:arkprofile start bench${seconds}`, `walk:${seconds}`, "look:180", "console:arkprofile stop", "console:t.MaxFPS 60"];
      const play = sh(["play", "--json", ...steps], { timeoutS: seconds + 180, capture: true });
      if (play.code !== 0) console.log(`[bench] play segment exit ${play.code} (continuing to collect diag)\n${play.out.slice(-800)}`);
    }
    res.segmentSeconds = (Date.now() - segStart) / 1000;
    stop = true;
    await sampler;
    sh(["down", "--keep"], { capture: true });
    if (samples.length >= 2) {
      res.cpuSeconds = Math.max(0, samples[samples.length - 1]!.cpuS - samples[0]!.cpuS);
      res.wsPeakMiB = Math.max(...samples.map((s) => s.wsMiB));
      res.wsMedianMiB = median(samples.map((s) => s.wsMiB)) ?? undefined;
    }
    if (variant !== "stock" && existsSync(info.diag)) {
      const text = readFileSync(info.diag, "utf8").slice(diagBefore);
      const d = parseDiagDelta(text, map);
      res.loadMs = d.loadMs; res.findPackageSharePct = d.findPackageSharePct;
      res.openReadSharePct = d.openReadSharePct; res.gtMsMedian = d.gtMsMedian;
      res.rtMsMedian = d.rtMsMedian; res.gpuMsMedian = d.gpuMsMedian;
      res.ramMedianMiB = d.ramMedianMiB; res.hitches = d.hitches;
      res.maxFrameMs = d.maxFrameMs; res.l2Bytes = d.l2Bytes;
    }
    res.ok = true;
  } catch (e: any) {
    res.error = String(e?.message ?? e).slice(0, 500);
    try { sh(["down", "--keep"], { capture: true }); } catch { /* best effort */ }
  }
  return res;
}

const fmt = (v: number | null | undefined, digits = 1, unit = "") =>
  v === null || v === undefined ? "—" : `${v.toFixed(digits)}${unit}`;

function printTable(rows: VariantResult[]): void {
  const head = ["variant", "up_s", "cpu_s", "ws_peak_MB", "load_s", "findpkg%", "openread%", "gt_ms", "gpu_ms", "ram_MB", "hitch"];
  console.log(head.join("\t"));
  for (const r of rows) {
    console.log([
      r.variant, fmt(r.upSeconds), fmt(r.cpuSeconds), fmt(r.wsPeakMiB, 0),
      r.loadMs == null ? "—" : fmt(r.loadMs / 1000), fmt(r.findPackageSharePct), fmt(r.openReadSharePct),
      fmt(r.gtMsMedian, 2), fmt(r.gpuMsMedian, 2), fmt(r.ramMedianMiB, 0), r.hitches ?? "—",
    ].join("\t"));
  }
  const by = Object.fromEntries(rows.map((r) => [r.variant, r]));
  if (by.stock && by.now && by.stock.cpuSeconds != null && by.now.cpuSeconds != null) {
    console.log(`cpu_s now/stock = ${(by.now.cpuSeconds / Math.max(0.01, by.stock.cpuSeconds)).toFixed(2)}x · ws_peak now/stock = ${(by.now.wsPeakMiB! / Math.max(1, by.stock.wsPeakMiB!)).toFixed(2)}x · up_s delta = ${fmt((by.now.upSeconds ?? 0) - (by.stock.upSeconds ?? 0))}s`);
  }
}

async function main(): Promise<number> {
  const args = process.argv.slice(2);
  const take = (name: string, dflt: string) => {
    const i = args.indexOf(name);
    return i >= 0 && args[i + 1] ? args[i + 1]! : dflt;
  };
  const map = take("--map", "TheIsland");
  const seconds = Math.max(1, Number(take("--seconds", "15")) || 15);
  const variants = take("--variants", "stock,base,now").split(",").map((s) => s.trim()) as VariantName[];
  const refs: Record<string, string> = {
    base: take("--base-ref", "2028023d"),
    now: take("--now-ref", "6518c0fb"),
  };
  const slotPref = take("--slot", "any");
  const sess = sh(["session", slotPref, "--owner", OWNER, "--wait-timeout", "120"], { timeoutS: 180 });
  if (sess.code !== 0) { console.error("[bench] could not claim a rig slot"); return 2; }
  const slot = (sess.out.match(/rig-\d/) ?? ["rig-1"])[0]!;
  console.log(`[bench] slot ${slot} · map ${map} · segment ${seconds}s · variants ${variants.join(",")}`);
  const info = slotPaths(slot);
  const rows: VariantResult[] = [];
  for (const v of variants) {
    console.log(`\n[bench] === ${v} ${refs[v] ?? ""} ===`);
    rows.push(await runVariant(info, v, refs[v], map, seconds));
  }
  // Restore a hidden payload cache if the stock leg ran last.
  const cacheDir = join(info.win64, "ark-payload");
  const cacheBak = join(info.win64, "ark-payload.stock-bak");
  if (!existsSync(cacheDir) && existsSync(cacheBak)) renameSync(cacheBak, cacheDir);
  sh(["release"], { capture: true });
  printTable(rows);
  const stamp = new Date().toISOString().replace(/[:.]/g, "-");
  const outDir = join(ROOT, "target", "bench-client");
  mkdirSync(outDir, { recursive: true });
  const outFile = join(outDir, `${stamp}.json`);
  writeFileSync(outFile, JSON.stringify({ map, seconds, slot, at: new Date().toISOString(), rows }, null, 2));
  console.log(`[bench] wrote ${outFile}`);
  return rows.every((r) => r.ok) ? 0 : 1;
}

if (import.meta.main) {
  main().then((code) => process.exit(code)).catch((e) => { console.error(e); process.exit(1); });
}

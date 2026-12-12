// `vps.ts stream-service <plan|install|status|uninstall|prove>`: reversible, loopback-only
// staging install of the ark-stream HTTP origin on the VPS (`ark-stream-staging.service`,
// systemd --user as the `ark` user). It serves ONLY a synthetic fixture generated under
// `/srv/ark/ark-stream-staging/root` (never `/srv/ark/maps`, `/srv/ark/thin-origin` or any
// copyrighted asset), binds only `127.0.0.1`, needs no sudo/firewall, never touches live
// maps/panel/services, and never advertises (it does not write any `stream-origin.kv`).
// Mutations (`install`/`uninstall`) are dry-run unless `--apply` is given. `prove` runs the
// deterministic `bench-http` fixture before/after install, with and without `--prepack`.
import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { shQuote, SSH_HOST } from "../lib/ssh.ts";
import { remoteArtifactPath } from "./build.ts";
import {
  BENCH_JSON_MARKER,
  buildWatchRunSshArgs,
  extractMarkedJson,
  formatBench,
  portCollisions,
  STREAM_ORIGIN_PORT,
  type BenchReport,
} from "./stream-origin.ts";

export const STREAM_SERVICE_UNIT = "ark-stream-staging.service";
export const STREAM_SERVICE_PORT = 18792;
export const STREAM_SERVICE_DIR = "/srv/ark/ark-stream-staging";
export const STREAM_SERVICE_ROOT = `${STREAM_SERVICE_DIR}/root`;
export const STREAM_SERVICE_PACK = `${STREAM_SERVICE_DIR}/pack`;
export const STREAM_SERVICE_BIN = `${STREAM_SERVICE_DIR}/bin/ark-stream`;
export const STREAM_SERVICE_MARKER = "___STREAM_SERVICE___";
export const STREAM_FIXTURE_MARKER = "___STREAM_FIXTURE___";
export const LOOPBACK_HOST = "127.0.0.1";
/** Read-only existence check only: this tool must never write the production advertise KV. */
export const GLOBAL_ADVERTISE_KV = "/srv/ark/client/stream-origin.kv";
const FORBIDDEN_ROOT_PARTS = ["/srv/ark/maps", "/srv/ark/thin-origin", "/srv/ark/client", "/srv/ark/bin"];

export interface StreamServiceOptions {
  sub: "plan" | "install" | "status" | "uninstall" | "prove";
  port: number;
  json: boolean;
  dryRun: boolean;
  apply: boolean;
  prepack: boolean;
  fixtureMib: number;
  corpusMib: number;
  workers: number;
  requests: number;
  cacheMb: number;
  maxConns: number;
  rebuild: boolean;
}

export function streamServiceUsage(): string {
  return `Usage: bun tools/vps.ts stream-service <plan|install|status|uninstall|prove> [options]

  plan      Print the isolated loopback-only systemd user unit (${STREAM_SERVICE_UNIT}) and exact commands (installs nothing)
  install   Build ark-stream --release (repo vps tools), generate the synthetic fixture under ${STREAM_SERVICE_DIR},
            optionally prepack it, write the user unit, enable it, and verify 127.0.0.1-only health. Dry-run unless --apply.
  status    Read-only: unit state, listener address (must be loopback-only), /healthz + /metrics, fixture/pack stats
  uninstall Reverse install: disable+stop the staging unit, remove its unit file, delete ONLY ${STREAM_SERVICE_DIR}. Dry-run unless --apply.
  prove     Build (unless --no-build), then run 'ark-stream bench-http' twice on the deterministic synthetic fixture
            (no prepack, then --prepack) plus a loopback-service status check. Run it before and after install to
            compare the same fixture; the installed service is left running when healthy.

Safety: binds 127.0.0.1 only (no --bind-host option exists), systemd --user as ark (no sudo, no firewall changes),
synthetic fixture only (no real/copyrighted assets, never under /srv/ark/maps or /srv/ark/thin-origin), no
advertising (never writes ${GLOBAL_ADVERTISE_KV}), and no live map/panel/service is touched.

Options:
  --port <n>        Loopback HTTP port (default ${STREAM_SERVICE_PORT}; the production ${STREAM_ORIGIN_PORT} is rejected here)
  --fixture-mib <n> install: synthetic fixture size in MiB (default 32)
  --prepack         install: pre-compress the fixture with pack-origin (install default)
  --no-prepack      install: serve the raw fixture without a pack directory
  --corpus-mib <n>  prove: bench-http deterministic corpus size (default 64)
  --workers <n>     prove: concurrent keep-alive clients (default 8)
  --requests <n>    prove: requests per worker in the mixed phase (default 250)
  --cache-mb <n>    Server compressed block cache (default 256)
  --max-conns <n>   Connection cap (default 128)
  --apply           install/uninstall: actually mutate the VPS (without it, nothing changes)
  --no-build        prove: skip rebuilding ark-stream --release
  --dry-run         status/prove: print the remote command instead of running it
  --json            Machine-readable output`;
}

function numArg(flag: string, v: string | undefined, min: number, max: number): number {
  const n = Number(v);
  if (v === undefined || !Number.isInteger(n) || n < min || n > max) throw new Error(`${flag} needs an integer in ${min}..${max}, got '${v ?? ""}'`);
  return n;
}

export function parseStreamServiceArgs(args: string[]): StreamServiceOptions {
  const sub = args[0];
  if (sub !== "plan" && sub !== "install" && sub !== "status" && sub !== "uninstall" && sub !== "prove") {
    throw new Error(`stream-service needs plan|install|status|uninstall|prove, got '${sub ?? ""}'`);
  }
  const o: StreamServiceOptions = {
    sub: sub as StreamServiceOptions["sub"],
    port: STREAM_SERVICE_PORT,
    json: false,
    dryRun: false,
    apply: false,
    prepack: true,
    fixtureMib: 32,
    corpusMib: 64,
    workers: 8,
    requests: 250,
    cacheMb: 256,
    maxConns: 128,
    rebuild: true,
  };
  for (let i = 1; i < args.length; i++) {
    const a = args[i];
    const v = args[i + 1];
    switch (a) {
      case "--port":
        o.port = numArg(a, v, 1024, 65535);
        i++;
        break;
      case "--fixture-mib":
        o.fixtureMib = numArg(a, v, 4, 1024);
        i++;
        break;
      case "--corpus-mib":
        o.corpusMib = numArg(a, v, 4, 16_384);
        i++;
        break;
      case "--workers":
        o.workers = numArg(a, v, 1, 256);
        i++;
        break;
      case "--requests":
        o.requests = numArg(a, v, 1, 100_000);
        i++;
        break;
      case "--cache-mb":
        o.cacheMb = numArg(a, v, 0, 65536);
        i++;
        break;
      case "--max-conns":
        o.maxConns = numArg(a, v, 1, 100_000);
        i++;
        break;
      case "--prepack":
        o.prepack = true;
        break;
      case "--no-prepack":
        o.prepack = false;
        break;
      case "--apply":
        o.apply = true;
        break;
      case "--no-build":
        o.rebuild = false;
        break;
      case "--dry-run":
        o.dryRun = true;
        break;
      case "--json":
        o.json = true;
        break;
      default:
        throw new Error(`unknown stream-service option '${a}' (loopback-only: there is deliberately no --bind-host option)`);
    }
  }
  if (o.port === STREAM_ORIGIN_PORT) throw new Error(`port ${STREAM_ORIGIN_PORT} is the production stream origin; staging uses loopback tcp/${STREAM_SERVICE_PORT} by default`);
  const clash = portCollisions(o.port);
  if (clash.length) throw new Error(clash.join("; "));
  if ((o.sub === "install" || o.sub === "uninstall") && o.apply && o.dryRun) throw new Error(`${o.sub}: --apply and --dry-run conflict (mutations are dry-run by default)`);
  if (o.sub !== "install" && o.sub !== "uninstall" && o.apply) throw new Error("--apply is only valid with install|uninstall");
  return o;
}

export function assertStagingPath(p: string): void {
  const norm = p.replace(/\\/g, "/");
  if (norm.split("/").includes("..")) throw new Error(`refusing path with parent traversal (live tree escape): ${p}`);
  if (!norm.includes("ark-stream-staging")) throw new Error(`refusing path outside the isolated staging dir: ${p}`);
  for (const bad of FORBIDDEN_ROOT_PARTS) {
    if (norm === bad || norm.startsWith(`${bad}/`)) throw new Error(`refusing path under live tree ${bad}: ${p}`);
  }
}

export interface StreamServicePaths {
  dir: string;
  root: string;
  pack: string;
  bin: string;
  unitName: string;
  unitPath: string;
}

export function streamServicePaths(home = "/srv/ark"): StreamServicePaths {
  assertStagingPath(STREAM_SERVICE_ROOT);
  return {
    dir: STREAM_SERVICE_DIR,
    root: STREAM_SERVICE_ROOT,
    pack: STREAM_SERVICE_PACK,
    bin: STREAM_SERVICE_BIN,
    unitName: STREAM_SERVICE_UNIT,
    unitPath: `${home}/.config/systemd/user/${STREAM_SERVICE_UNIT}`,
  };
}

export function streamServiceExecStart(o: Pick<StreamServiceOptions, "port" | "cacheMb" | "maxConns" | "prepack">, paths = streamServicePaths()): string {
  const parts = [
    paths.bin,
    "serve",
    "--root",
    paths.root,
    "--bind",
    "none",
    "--http-bind",
    `${LOOPBACK_HOST}:${o.port}`,
    "--server-cache-mb",
    String(o.cacheMb),
    "--max-conns",
    String(o.maxConns),
    "--skip-sm4",
  ];
  if (o.prepack) parts.push("--pack-dir", paths.pack);
  return parts.join(" ");
}

/** systemd user unit: HTTP only, loopback bind, memory/task-capped, no ordering against map units. */
export function buildStreamServiceUnit(o: Pick<StreamServiceOptions, "port" | "cacheMb" | "maxConns" | "prepack">, paths = streamServicePaths()): string {
  const memMax = Math.max(512, o.cacheMb * 2 + 256);
  return [
    "[Unit]",
    `Description=ASE ark-stream loopback staging origin, synthetic fixture only (tcp/${LOOPBACK_HOST}:${o.port})`,
    "After=network-online.target",
    "Wants=network-online.target",
    "",
    "[Service]",
    "Type=simple",
    `ExecStart=${streamServiceExecStart(o, paths)}`,
    "Restart=on-failure",
    "RestartSec=3",
    "Nice=10",
    `MemoryHigh=${Math.round(memMax * 0.75)}M`,
    `MemoryMax=${memMax}M`,
    `TasksMax=${o.maxConns + 64}`,
    "LimitNOFILE=4096",
    "NoNewPrivileges=yes",
    "",
    "[Install]",
    "WantedBy=default.target",
    "",
  ].join("\n");
}

// ---------------------------------------------------------------------------
// Listener parsing / verdict (pure)
// ---------------------------------------------------------------------------

/** Local addresses (`ss -H -ltnp` column 4, port stripped) listening on `port`. */
export function parseSsListenerAddrs(ssOutput: string, port: number): string[] {
  const out: string[] = [];
  for (const line of ssOutput.split(/\r?\n/)) {
    const tok = line.trim().split(/\s+/);
    const local = tok[3] ?? "";
    if (!local.endsWith(`:${port}`)) continue;
    out.push(local.replace(/:\d+$/, ""));
  }
  return out;
}

export function isLoopbackAddr(addr: string): boolean {
  return addr === LOOPBACK_HOST || addr === "[::1]" || addr === "::1";
}

export function isLoopbackOnly(addrs: string[]): boolean {
  return addrs.length > 0 && addrs.every(isLoopbackAddr);
}

export interface StreamServiceStatus {
  unit: string;
  port: number;
  installed: boolean;
  active_state: string;
  sub_state: string;
  main_pid: number;
  n_restarts: number | null;
  memory_current_mib: number | null;
  rss_mib: number | null;
  listener_addrs: string[];
  port_owned_by_unit: boolean;
  loopback_only: boolean;
  fixture: { root: string; files: number; bytes: number; manifest_files: number | null; synthetic: boolean | null };
  pack_present: boolean;
  bin_present: boolean;
  bin_sha256_16: string | null;
  advertise_kv_present: boolean;
  healthz: Record<string, any> | null;
  metrics: Record<string, any> | null;
  http_error: string | null;
}

export function serviceVerdict(s: StreamServiceStatus): { ok: boolean; summary: string } {
  if (!s.installed) {
    return s.listener_addrs.length
      ? { ok: false, summary: `not installed, but tcp/${s.port} is already taken (${s.listener_addrs.join(", ")})` }
      : { ok: true, summary: `not installed; tcp/${s.port} is free` };
  }
  if (s.active_state !== "active") return { ok: false, summary: `installed but ${s.active_state}/${s.sub_state}` };
  if (!s.loopback_only) return { ok: false, summary: `EXPOSED: listener is not loopback-only (${s.listener_addrs.join(", ") || "none"})` };
  if (!s.port_owned_by_unit) return { ok: false, summary: `active, but pid ${s.main_pid} does not own tcp/${s.port}` };
  if (s.http_error || !s.healthz?.ok) return { ok: false, summary: `active, health check failed: ${s.http_error ?? "healthz not ok"}` };
  if (!(s.healthz.files > 0)) return { ok: false, summary: "active, but fixture catalog is empty" };
  return { ok: true, summary: `active, healthy, loopback-only, synthetic fixture files=${s.healthz.files}` };
}

export function formatServiceStatus(s: StreamServiceStatus): string {
  const v = serviceVerdict(s);
  const lines = [`stream-service ${s.unit} tcp/${LOOPBACK_HOST}:${s.port}: ${v.ok ? "OK" : "PROBLEM"} — ${v.summary}`];
  if (s.installed) {
    lines.push(`  unit: ${s.active_state}/${s.sub_state} pid=${s.main_pid} restarts=${s.n_restarts ?? "?"} mem=${s.memory_current_mib ?? "?"} MiB rss=${s.rss_mib ?? "?"} MiB`);
  }
  lines.push(`  listeners: ${s.listener_addrs.join(", ") || "none"} loopback_only=${s.loopback_only} owned_by_unit=${s.port_owned_by_unit}`);
  lines.push(`  fixture: ${s.fixture.files} files ${s.fixture.bytes} B under ${s.fixture.root} synthetic=${s.fixture.synthetic} pack_present=${s.pack_present} bin_present=${s.bin_present}${s.bin_sha256_16 ? ` bin_sha=${s.bin_sha256_16}` : ""}`);
  lines.push(`  advertise_kv_present=${s.advertise_kv_present} (read-only check; this service never writes it)`);
  const h = s.healthz;
  if (h) lines.push(`  healthz: files=${h.files} catalog=${String(h.catalog_sha256 ?? "").slice(0, 12)} fp=${h.catalog_fingerprint} prepacked=${h.prepacked} blocks=${h.blocks} conns=${h.active_conns}/${h.max_conns} up=${h.uptime_s}s`);
  if (s.http_error) lines.push(`  http_error: ${s.http_error}`);
  return lines.join("\n");
}

// ---------------------------------------------------------------------------
// Remote scripts (Bun on the VPS; every path guarded to the staging dir)
// ---------------------------------------------------------------------------

const FIXTURE_GEN_JS = `
function mulberry32(seed) {
  let a = seed >>> 0;
  return function () {
    a |= 0; a = (a + 0x6D2B79F5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
function fillBuf(buf, rng, seedByte) {
  for (let page = 0; page < buf.length; page += 4096) {
    const end = Math.min(page + 4096, buf.length);
    const kind = Math.floor(rng() * 100);
    for (let i = page; i < end; i++) {
      const j = i - page;
      if (kind < 40) buf[i] = ((j % 64) < 8 ? (seedByte + ((j >> 3) & 0xff)) : (j * 7) & 0xff);
      else if (kind < 75) buf[i] = [0, 1, 2, 4, 8, 16, 32, 64, 128, 255, 65, 83, 69, 84, 75, 78][Math.floor(rng() * 16) & 15];
      else buf[i] = Math.floor(rng() * 256);
    }
  }
}
function writeSynthetic(root, rel, size, rng) {
  const fs = require("node:fs");
  const path = require("node:path");
  const dest = path.join(root, rel);
  fs.mkdirSync(path.dirname(dest), { recursive: true });
  const chunk = Buffer.alloc(Math.min(size, 1024 * 1024));
  const fd = fs.openSync(dest, "w");
  try {
    let left = size;
    while (left > 0) {
      const n = Math.min(left, chunk.length);
      fillBuf(chunk.subarray(0, n), rng, dest.length & 0xff);
      fs.writeSync(fd, chunk, 0, n);
      left -= n;
    }
  } finally { fs.closeSync(fd); }
}
`;

/** Deterministic synthetic-fixture generator run on the VPS. Writes only under `root`. */
export function buildFixtureRemoteScript(root: string, mib: number, opts: { force?: boolean } = {}): string {
  assertStagingPath(root);
  const cfg = JSON.stringify({ root, mib, force: opts.force === true, marker: STREAM_FIXTURE_MARKER });
  return `
const fs = require("node:fs");
const path = require("node:path");
const cfg = ${cfg};
${FIXTURE_GEN_JS}
const out = { ok: false, root: cfg.root, mib: cfg.mib, synthetic: true, reused: false, files: 0, bytes: 0, error: null };
try {
  if (!cfg.root.includes("ark-stream-staging") || /\\/srv\\/ark\\/(maps|thin-origin|client|bin)(\\/|$)/.test(cfg.root)) throw new Error("fixture root guard failed: " + cfg.root);
  const stageDir = path.dirname(cfg.root);
  const manifestPath = path.join(stageDir, "fixture-manifest.json");
  const countTree = (dir) => { let files = 0, bytes = 0; const walk = (d) => { for (const e of fs.readdirSync(d, { withFileTypes: true })) { const p = path.join(d, e.name); if (e.isDirectory()) walk(p); else if (e.isFile()) { files++; bytes += fs.statSync(p).size; } } }; if (fs.existsSync(dir)) walk(dir); return { files, bytes }; };
  let reuse = false;
  try { const m = JSON.parse(fs.readFileSync(manifestPath, "utf8")); reuse = !cfg.force && m.synthetic === true && m.mib === cfg.mib && countTree(cfg.root).files > 0; } catch {}
  if (reuse) {
    const c = countTree(cfg.root);
    out.ok = true; out.reused = true; out.files = c.files; out.bytes = c.bytes;
  } else {
    fs.rmSync(cfg.root, { recursive: true, force: true });
    fs.mkdirSync(cfg.root, { recursive: true });
    const rng = mulberry32(0x5eed_a5e0);
    const target = Math.max(4, cfg.mib) * 1024 * 1024;
    const plan = [];
    plan.push({ rel: "ShooterGame/SeekFreeContent/PrimalEarth/BASE_ExtraResourcesContainer.uasset", size: Math.floor(target * 0.25) });
    const tileAvg = Math.floor((target * 0.40) / 64);
    for (const col of "ABCDEFGH") for (let row = 1; row <= 8; row++) {
      plan.push({ rel: "ShooterGame/SeekFreeContent/Maps/TheIslandSubMaps/" + col + row + "_Near.umap", size: Math.max(4096, Math.floor(tileAvg / 2 + rng() * tileAvg)) });
    }
    const pairBytes = Math.floor(target * 0.30);
    const nPairs = Math.max(8, Math.floor(pairBytes / (600 * 1024)));
    for (let i = 0; i < nPairs; i++) {
      const dir = "ShooterGame/Content/PrimalEarth/Dinos/D" + String(i).padStart(4, "0");
      plan.push({ rel: dir + "/T_D" + i + ".uasset", size: 4096 + Math.floor(rng() * 60 * 1024) });
      plan.push({ rel: dir + "/T_D" + i + ".ubulk", size: 128 * 1024 + Math.floor(rng() * 896 * 1024) });
    }
    for (let i = 0; i < 16; i++) plan.push({ rel: "Engine/Content/EngineMaterials/M_Engine" + i + ".uasset", size: 2048 + Math.floor(rng() * 30 * 1024) });
    for (const f of plan) writeSynthetic(cfg.root, f.rel, f.size, rng);
    const c = countTree(cfg.root);
    fs.writeFileSync(manifestPath, JSON.stringify({ synthetic: true, mib: cfg.mib, files: c.files, bytes: c.bytes, plan_files: plan.length }, null, 2) + "\\n");
    out.ok = true; out.files = c.files; out.bytes = c.bytes;
  }
} catch (e) { out.error = String(e && e.message || e); }
console.log(cfg.marker);
console.log(JSON.stringify(out));
`;
}

export interface FixtureResult { ok: boolean; root: string; mib: number; synthetic: boolean; reused: boolean; files: number; bytes: number; error: string | null }

/** Read-only status: systemctl show + ss listeners + loopback health + fixture/pack/bin facts. */
export function buildServiceStatusRemoteScript(o: Pick<StreamServiceOptions, "port">, paths = streamServicePaths()): string {
  assertStagingPath(paths.root);
  const cfg = JSON.stringify({ port: o.port, unit: paths.unitName, root: paths.root, pack: paths.pack, bin: paths.bin, marker: STREAM_SERVICE_MARKER, advertiseKv: GLOBAL_ADVERTISE_KV });
  return `
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const crypto = require("node:crypto");
const path = require("node:path");
const cfg = ${cfg};
const run = (cmd, args) => { const r = spawnSync(cmd, args, { encoding: "utf8", timeout: 8000 }); return (r.stdout || "").trim(); };
const show = run("systemctl", ["--user", "show", cfg.unit, "--no-pager", "-p", "LoadState,ActiveState,SubState,MainPID,NRestarts,MemoryCurrent"]);
const u = Object.fromEntries(show.split("\\n").filter((l) => l.includes("=")).map((l) => [l.slice(0, l.indexOf("=")), l.slice(l.indexOf("=") + 1)]));
const pid = Number(u.MainPID || 0) || 0;
const ssOut = run("ss", ["-H", "-ltnp"]);
const listenerAddrs = [];
let owned = false;
for (const line of ssOut.split("\\n")) {
  const tok = line.trim().split(/\\s+/);
  const local = tok[3] || "";
  if (!local.endsWith(":" + cfg.port)) continue;
  listenerAddrs.push(local.replace(/:\\d+$/, ""));
  if (pid > 0 && line.includes("pid=" + pid + ",")) owned = true;
}
const isLoop = (a) => a === "127.0.0.1" || a === "[::1]" || a === "::1";
let rss = null;
try { const m = fs.readFileSync("/proc/" + pid + "/status", "utf8").match(/VmRSS:\\s+(\\d+)/); if (pid && m) rss = Math.round(Number(m[1]) / 102.4) / 10; } catch {}
const countTree = (dir) => { let files = 0, bytes = 0; const walk = (d) => { try { for (const e of fs.readdirSync(d, { withFileTypes: true })) { const p = path.join(d, e.name); if (e.isDirectory()) walk(p); else if (e.isFile()) { files++; bytes += fs.statSync(p).size; } } } catch {} }; walk(dir); return { files, bytes }; };
let manifestFiles = null, synthetic = null;
try { const m = JSON.parse(fs.readFileSync(path.join(path.dirname(cfg.root), "fixture-manifest.json"), "utf8")); manifestFiles = m.files ?? null; synthetic = m.synthetic === true; } catch {}
let binSha = null;
try { binSha = crypto.createHash("sha256").update(fs.readFileSync(cfg.bin)).digest("hex").slice(0, 16); } catch {}
const fx = countTree(cfg.root);
const out = {
  unit: cfg.unit, port: cfg.port, installed: (u.LoadState || "") === "loaded",
  active_state: u.ActiveState || "unknown", sub_state: u.SubState || "unknown", main_pid: pid,
  n_restarts: u.NRestarts !== undefined && u.NRestarts !== "" ? Number(u.NRestarts) : null,
  memory_current_mib: (Number.isFinite(Number(u.MemoryCurrent)) && Number(u.MemoryCurrent) > 0 && Number(u.MemoryCurrent) < 2 ** 60) ? Math.round(Number(u.MemoryCurrent) / 104857.6) / 10 : null,
  rss_mib: rss, listener_addrs: listenerAddrs, port_owned_by_unit: owned,
  loopback_only: listenerAddrs.length > 0 && listenerAddrs.every(isLoop),
  fixture: { root: cfg.root, files: fx.files, bytes: fx.bytes, manifest_files: manifestFiles, synthetic },
  pack_present: fs.existsSync(cfg.pack) && fs.readdirSync(cfg.pack).length > 0,
  bin_present: fs.existsSync(cfg.bin), bin_sha256_16: binSha,
  advertise_kv_present: fs.existsSync(cfg.advertiseKv),
  healthz: null, metrics: null, http_error: null,
};
const get = async (p) => { const r = await fetch("http://127.0.0.1:" + cfg.port + p, { signal: AbortSignal.timeout(3000) }); if (!r.ok) throw new Error(p + " HTTP " + r.status); return r.json(); };
if (listenerAddrs.length) {
  try { out.healthz = await get("/healthz"); out.metrics = await get("/metrics"); } catch (e) { out.http_error = String(e && e.message || e); }
}
console.log(cfg.marker);
console.log(JSON.stringify(out));
`;
}

export interface InstallResult {
  ok: boolean;
  steps: string[];
  loopback_only: boolean;
  listeners: string[];
  healthz: { ok?: boolean; files?: number; prepacked?: boolean; catalog_fingerprint?: string } | null;
  bin_sha256_16: string | null;
  error: string | null;
}

/** Copies the built binary into staging, packs (optional), writes+enables the unit, verifies loopback health. Rolls back (stops unit) on verification failure. */
export function buildInstallRemoteScript(
  o: Pick<StreamServiceOptions, "port" | "cacheMb" | "maxConns" | "prepack">,
  artifact: string,
  paths = streamServicePaths(),
): string {
  assertStagingPath(paths.bin);
  assertStagingPath(paths.pack);
  const cfg = JSON.stringify({
    artifact,
    bin: paths.bin,
    root: paths.root,
    pack: paths.pack,
    unitPath: paths.unitPath,
    unitName: paths.unitName,
    unit: buildStreamServiceUnit(o, paths),
    prepack: o.prepack,
    port: o.port,
    marker: STREAM_SERVICE_MARKER,
  });
  return `
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const crypto = require("node:crypto");
const path = require("node:path");
const cfg = ${cfg};
const out = { ok: false, steps: [], loopback_only: false, listeners: [], healthz: null, bin_sha256_16: null, error: null };
const step = (s) => out.steps.push(s);
const run = (cmd, args, timeoutMs) => spawnSync(cmd, args, { encoding: "utf8", timeout: timeoutMs || 30000 });
let started = false;
try {
  if (!cfg.bin.includes("ark-stream-staging") || !fs.existsSync(cfg.artifact)) throw new Error("built artifact missing: " + cfg.artifact);
  fs.mkdirSync(path.dirname(cfg.bin), { recursive: true });
  fs.mkdirSync(cfg.root, { recursive: true });
  const tmpBin = cfg.bin + ".tmp." + process.pid;
  fs.copyFileSync(cfg.artifact, tmpBin);
  fs.chmodSync(tmpBin, 0o755);
  fs.renameSync(tmpBin, cfg.bin);
  out.bin_sha256_16 = crypto.createHash("sha256").update(fs.readFileSync(cfg.bin)).digest("hex").slice(0, 16);
  step("binary installed from " + cfg.artifact);
  if (cfg.prepack) {
    fs.rmSync(cfg.pack, { recursive: true, force: true });
    const pk = run(cfg.bin, ["pack-origin", "--root", cfg.root, "--out", cfg.pack, "--codec", "zstd", "--skip-sm4"], 600000);
    if (pk.status !== 0) throw new Error("pack-origin failed (" + pk.status + "): " + String(pk.stderr || pk.stdout || "").slice(-500));
    step("fixture prepacked");
  }
  fs.mkdirSync(path.dirname(cfg.unitPath), { recursive: true });
  const tmpUnit = cfg.unitPath + ".tmp." + process.pid;
  fs.writeFileSync(tmpUnit, cfg.unit);
  fs.renameSync(tmpUnit, cfg.unitPath);
  step("unit written");
  const reload = run("systemctl", ["--user", "daemon-reload"]);
  if (reload.status !== 0) throw new Error("daemon-reload failed: " + String(reload.stderr || "").slice(-300));
  const en = run("systemctl", ["--user", "enable", "--now", cfg.unitName]);
  if (en.status !== 0) throw new Error("enable --now failed: " + String(en.stderr || en.stdout || "").slice(-500));
  started = true;
  step("unit enabled+started");
  const waited = run("watch-run", ["wait", "--http", "http://127.0.0.1:" + cfg.port + "/healthz", "--stall", "30"], 45000);
  if (waited.status !== 0) throw new Error("healthz wait failed (" + waited.status + "): " + String(waited.stderr || waited.stdout || "").slice(-300));
  step("healthz ready (watch-run wait --http)");
  let health = null;
  try {
    const r = await fetch("http://127.0.0.1:" + cfg.port + "/healthz", { signal: AbortSignal.timeout(3000) });
    if (!r.ok) throw new Error("HTTP " + r.status);
    health = await r.json();
  } catch (e) { throw new Error("healthz fetch failed after wait: " + String(e && e.message || e)); }
  if (!health || health.ok !== true) throw new Error("healthz not ok after start");
  if (!(health.files > 0)) throw new Error("healthz catalog empty");
  if (cfg.prepack && health.prepacked !== true) throw new Error("healthz prepacked !== true after pack");
  if (!cfg.prepack && health.prepacked === true) throw new Error("healthz prepacked=true but --no-prepack was requested");
  out.healthz = { ok: health.ok, files: health.files, prepacked: health.prepacked, catalog_fingerprint: health.catalog_fingerprint };
  const ssOut = run("ss", ["-H", "-ltnp"]).stdout || "";
  for (const line of ssOut.split("\\n")) {
    const tok = line.trim().split(/\\s+/);
    const local = tok[3] || "";
    if (local.endsWith(":" + cfg.port)) out.listeners.push(local.replace(/:\\d+$/, ""));
  }
  out.loopback_only = out.listeners.length > 0 && out.listeners.every((a) => a === "127.0.0.1" || a === "[::1]" || a === "::1");
  if (!out.loopback_only) throw new Error("EXPOSED listener: " + out.listeners.join(","));
  step("verified loopback-only health");
  out.ok = true;
} catch (e) {
  out.error = String(e && e.message || e);
  if (started) { try { run("systemctl", ["--user", "stop", cfg.unitName]); step("rolled back: unit stopped after failure"); } catch {} }
}
console.log(cfg.marker);
console.log(JSON.stringify(out));
`;
}

export interface UninstallResult { ok: boolean; removed_unit: boolean; removed_dir: boolean; port_free: boolean; error: string | null }

/** Reversible teardown: disable+stop unit, remove unit file, delete ONLY the staging dir. */
export function buildUninstallRemoteScript(o: Pick<StreamServiceOptions, "port">, paths = streamServicePaths()): string {
  const cfg = JSON.stringify({ port: o.port, unitName: paths.unitName, unitPath: paths.unitPath, dir: paths.dir, marker: STREAM_SERVICE_MARKER });
  return `
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");
const cfg = ${cfg};
const out = { ok: false, removed_unit: false, removed_dir: false, port_free: false, error: null };
try {
  if (path.resolve(cfg.dir) !== "/srv/ark/ark-stream-staging") throw new Error("uninstall dir guard failed: " + cfg.dir);
  if (!cfg.unitPath.endsWith("/.config/systemd/user/" + cfg.unitName)) throw new Error("unit path guard failed: " + cfg.unitPath);
  spawnSync("systemctl", ["--user", "disable", "--now", cfg.unitName], { encoding: "utf8", timeout: 30000 });
  if (fs.existsSync(cfg.unitPath)) { fs.unlinkSync(cfg.unitPath); out.removed_unit = true; }
  spawnSync("systemctl", ["--user", "daemon-reload"], { encoding: "utf8", timeout: 30000 });
  if (fs.existsSync(cfg.dir)) { fs.rmSync(cfg.dir, { recursive: true, force: true }); }
  out.removed_dir = !fs.existsSync(cfg.dir);
  const ssOut = spawnSync("ss", ["-H", "-ltn"], { encoding: "utf8", timeout: 10000 }).stdout || "";
  out.port_free = !ssOut.split("\\n").some((l) => { const tok = l.trim().split(/\\s+/); return (tok[3] || "").endsWith(":" + cfg.port); });
  out.ok = out.removed_dir && out.port_free;
  if (!out.ok) out.error = "cleanup incomplete (removed_dir=" + out.removed_dir + " port_free=" + out.port_free + ")";
} catch (e) { out.error = String(e && e.message || e); }
console.log(cfg.marker);
console.log(JSON.stringify(out));
`;
}

export function buildBenchRemoteCommand(o: Pick<StreamServiceOptions, "corpusMib" | "workers" | "requests" | "prepack">, artifact: string): string {
  const parts = ["nice", "-n", "5", artifact, "bench-http", "--json", "--corpus-mib", String(o.corpusMib), "--workers", String(o.workers), "--requests", String(o.requests)];
  if (o.prepack) parts.push("--prepack");
  return parts.map(shQuote).join(" ");
}

// ---------------------------------------------------------------------------
// Plan / formatting
// ---------------------------------------------------------------------------

export interface ServicePlan {
  unit_name: string;
  unit_path: string;
  port: number;
  bind: string;
  root: string;
  pack: string;
  bin: string;
  prepack: boolean;
  fixture_mib: number;
  exec_start: string;
  unit: string;
  steps: string[];
}

export function planStreamService(o: StreamServiceOptions, sshHost = SSH_HOST, paths = streamServicePaths()): ServicePlan {
  const artifact = remoteArtifactPath("ark-stream", { profile: "release" });
  return {
    unit_name: paths.unitName,
    unit_path: paths.unitPath,
    port: o.port,
    bind: `${LOOPBACK_HOST}:${o.port} (loopback only; no external bind, no firewall change)`,
    root: paths.root,
    pack: paths.pack,
    bin: paths.bin,
    prepack: o.prepack,
    fixture_mib: o.fixtureMib,
    exec_start: streamServiceExecStart(o, paths),
    unit: buildStreamServiceUnit(o, paths),
    steps: [
      "bun tools/vps.ts stream-service prove --no-build  # optional BEFORE proof (benchmarks; installs nothing)",
      "bun tools/vps.ts build ark-stream --release",
      `bun tools/vps.ts stream-service install --apply --fixture-mib ${o.fixtureMib}${o.prepack ? "" : " --no-prepack"}  # fixture+unit+enable as ark user`,
      "bun tools/vps.ts stream-service status  # loopback-only verdict + health",
      "bun tools/vps.ts stream-service prove  # AFTER proof: same deterministic bench fixture, with and without --prepack",
      "bun tools/vps.ts stream-service uninstall --apply  # full reversal when done (dry-run without --apply)",
      `# built artifact on VPS: ${artifact} (host alias: ${sshHost})`,
    ],
  };
}

export function formatServicePlan(p: ServicePlan): string {
  return [
    `stream-service plan: ${p.unit_name} on ${p.bind}`,
    `  root=${p.root} pack=${p.pack} bin=${p.bin} prepack=${p.prepack} fixture=${p.fixture_mib} MiB`,
    "",
    `# ${p.unit_path}`,
    p.unit,
    "# Steps (mutating steps need --apply):",
    ...p.steps.map((s) => `  ${s}`),
  ].join("\n");
}

export function formatProve(noPack: BenchReport, packed: BenchReport, svc: StreamServiceStatus | null): string {
  const lines = [
    "stream-service prove (same deterministic bench-http fixture, before/after install):",
    formatBench(noPack),
    formatBench(packed),
  ];
  const phase = (r: BenchReport, name: string) => r.phases.find((p) => p.name === name);
  const a = phase(noPack, "mixed");
  const b = phase(packed, "mixed");
  if (a && b) {
    lines.push(
      `  comparison mixed: no-prepack ${a.rps.toFixed(0)} req/s ${a.mb_s.toFixed(1)} MB/s p95 ${a.p95_ms.toFixed(2)} ms | prepack ${b.rps.toFixed(0)} req/s ${b.mb_s.toFixed(1)} MB/s p95 ${b.p95_ms.toFixed(2)} ms`,
      `  comparison server: no-prepack rss=${noPack.server.rss_mib ?? "?"} MiB cpu=${noPack.server.cpu_s ?? "?"}s | prepack rss=${packed.server.rss_mib ?? "?"} MiB cpu=${packed.server.cpu_s ?? "?"}s pack_ms=${packed.server.pack_ms ?? "?"} blocks_ratio packed=${packed.blocks_wire_ratio.toFixed(2)}x no-pack=${noPack.blocks_wire_ratio.toFixed(2)}x`,
    );
  }
  lines.push(svc ? formatServiceStatus(svc) : "  service status: (not checked)");
  return lines.join("\n");
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

function runWatch(args: string[]): { stdout: string; stderr: string; status: number } {
  const res = spawnSync("watch-run", args, { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 });
  if (res.error) throw new Error(`failed to launch watch-run: ${res.error.message}`);
  return { stdout: res.stdout ?? "", stderr: res.stderr ?? "", status: res.status ?? 1 };
}

function runRemoteBun(script: string, timeoutSec = 120): string {
  const wr = buildWatchRunSshArgs(`bun -e ${shQuote(script)}`, { stallSec: 60, timeoutSec });
  const r = runWatch(wr);
  if (r.status !== 0 && !r.stdout.includes(STREAM_SERVICE_MARKER) && !r.stdout.includes(STREAM_FIXTURE_MARKER)) {
    throw new Error(`remote bun failed (exit ${r.status}): ${r.stderr.trim().slice(-800)}`);
  }
  return r.stdout;
}

async function buildArkStream(): Promise<number> {
  const build = spawnSync(process.execPath, [join(import.meta.dir, "..", "vps.ts"), "build", "ark-stream", "--release"], { stdio: ["ignore", 2, 2] });
  return build.status ?? 1;
}

export async function cmdStreamService(args: string[]): Promise<void> {
  if (args.length === 0 || args.includes("-h") || args.includes("--help")) {
    console.log(streamServiceUsage());
    process.exit(args.length === 0 ? 2 : 0);
  }
  let o: StreamServiceOptions;
  try {
    o = parseStreamServiceArgs(args);
  } catch (e) {
    console.error(`[stream-service] ${e instanceof Error ? e.message : String(e)}\n\n${streamServiceUsage()}`);
    process.exit(2);
  }
  const paths = streamServicePaths();

  if (o.sub === "plan") {
    const p = planStreamService(o);
    console.log(o.json ? JSON.stringify(p, null, 2) : formatServicePlan(p));
    process.exit(0);
  }

  if (o.sub === "status") {
    const script = buildServiceStatusRemoteScript(o, paths);
    if (o.dryRun) {
      console.log(`# status is read-only; remote command:\nwatch-run ssh ${SSH_HOST} -- bun -e ${shQuote(script)}`);
      process.exit(0);
    }
    try {
      const s = extractMarkedJson<StreamServiceStatus>(runRemoteBun(script, 60), STREAM_SERVICE_MARKER);
      console.log(o.json ? JSON.stringify({ ...s, verdict: serviceVerdict(s) }, null, 2) : formatServiceStatus(s));
      process.exit(serviceVerdict(s).ok ? 0 : 1);
    } catch (e) {
      console.error(`[stream-service] ${e instanceof Error ? e.message : String(e)}`);
      process.exit(1);
    }
  }

  if (o.sub === "install") {
    const p = planStreamService(o);
    if (!o.apply) {
      console.log(o.json ? JSON.stringify({ ok: true, dry_run: true, plan: p }, null, 2) : `${formatServicePlan(p)}\nstream-service install: DRY-RUN (nothing installed; pass --apply to mutate the VPS)`);
      process.exit(0);
    }
    const t0 = performance.now();
    const code = await buildArkStream();
    if (code !== 0) {
      console.error(`[stream-service] build ark-stream --release failed (exit ${code})`);
      process.exit(code);
    }
    try {
      const fx = extractMarkedJson<FixtureResult>(runRemoteBun(buildFixtureRemoteScript(paths.root, o.fixtureMib), 300), STREAM_FIXTURE_MARKER);
      if (!fx.ok || !fx.synthetic) throw new Error(`fixture generation failed: ${fx.error ?? "unknown"}`);
      const artifact = remoteArtifactPath("ark-stream", { profile: "release" });
      const res = extractMarkedJson<InstallResult>(runRemoteBun(buildInstallRemoteScript(o, artifact, paths), 900), STREAM_SERVICE_MARKER);
      console.error(`[stream-service] fixture files=${fx.files} bytes=${fx.bytes} reused=${fx.reused}; install+pack ${((performance.now() - t0) / 1000).toFixed(1)} s`);
      if (o.json) console.log(JSON.stringify({ ...res, fixture: fx }, null, 2));
      else console.log(`stream-service install: ${res.ok ? "OK" : "FAILED"} — steps: ${res.steps.join("; ")}${res.error ? `\n  error: ${res.error}` : ""}\n  healthz: ${JSON.stringify(res.healthz)} listeners=${res.listeners.join(",") || "none"} loopback_only=${res.loopback_only} bin_sha=${res.bin_sha256_16 ?? "?"}`);
      process.exit(res.ok ? 0 : 1);
    } catch (e) {
      console.error(`[stream-service] ${e instanceof Error ? e.message : String(e)}`);
      process.exit(1);
    }
  }

  if (o.sub === "uninstall") {
    if (!o.apply) {
      console.log(o.json ? JSON.stringify({ ok: true, dry_run: true, unit: paths.unitName, dir: paths.dir }, null, 2) : `stream-service uninstall: DRY-RUN (pass --apply to disable the unit, remove ${paths.unitPath}, and delete only ${paths.dir})`);
      process.exit(0);
    }
    try {
      const res = extractMarkedJson<UninstallResult>(runRemoteBun(buildUninstallRemoteScript(o, paths), 120), STREAM_SERVICE_MARKER);
      console.log(o.json ? JSON.stringify(res, null, 2) : `stream-service uninstall: ${res.ok ? "OK" : "FAILED"} — removed_unit=${res.removed_unit} removed_dir=${res.removed_dir} port_free=${res.port_free}${res.error ? ` error=${res.error}` : ""}`);
      process.exit(res.ok ? 0 : 1);
    } catch (e) {
      console.error(`[stream-service] ${e instanceof Error ? e.message : String(e)}`);
      process.exit(1);
    }
  }

  // prove: bench-http twice (same deterministic fixture), optional service status
  const artifact = remoteArtifactPath("ark-stream", { profile: "release" });
  const budgetSec = 180 + Math.ceil(o.corpusMib / 4);
  const cmds = [
    buildBenchRemoteCommand({ ...o, prepack: false }, artifact),
    buildBenchRemoteCommand({ ...o, prepack: true }, artifact),
  ];
  if (o.dryRun) {
    console.log(`${o.rebuild ? "bun tools/vps.ts build ark-stream --release\n" : ""}${cmds.map((c) => `watch-run ssh ${SSH_HOST} -- ${c}`).join("\n")}`);
    process.exit(0);
  }
  if (o.rebuild) {
    const code = await buildArkStream();
    if (code !== 0) {
      console.error(`[stream-service] build ark-stream --release failed (exit ${code})`);
      process.exit(code);
    }
  }
  try {
    const reports: BenchReport[] = [];
    for (const cmd of cmds) {
      const wr = buildWatchRunSshArgs(cmd, { stallSec: 90, timeoutSec: budgetSec });
      const r = runWatch(wr);
      reports.push(extractMarkedJson<BenchReport>(r.stdout, BENCH_JSON_MARKER));
    }
    const [noPack, packed] = reports as [BenchReport, BenchReport];
    let svc: StreamServiceStatus | null = null;
    try {
      svc = extractMarkedJson<StreamServiceStatus>(runRemoteBun(buildServiceStatusRemoteScript(o, paths), 60), STREAM_SERVICE_MARKER);
    } catch {
      svc = null;
    }
    const svcBad = svc?.installed ? !serviceVerdict(svc).ok : false;
    const ok = noPack.ok && packed.ok && !svcBad;
    if (o.json) console.log(JSON.stringify({ ok, bench_no_prepack: noPack, bench_prepack: packed, service: svc, verdict: svc ? serviceVerdict(svc) : null }, null, 2));
    else {
      console.log(formatProve(noPack, packed, svc));
      console.error(`[stream-service] prove ${ok ? "PASS" : "FAIL"} (bench no-prepack ok=${noPack.ok}, prepack ok=${packed.ok}, service_installed=${svc?.installed ?? "unknown"})`);
    }
    process.exit(ok ? 0 : 1);
  } catch (e) {
    console.error(`[stream-service] ${e instanceof Error ? e.message : String(e)}`);
    process.exit(1);
  }
}

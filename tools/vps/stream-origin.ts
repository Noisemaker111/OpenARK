// `vps.ts stream-origin <plan|status|smoke>`: isolated ark-stream HTTP origin unit (:8792), read-only status, loopback bench on the VPS.
import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { shQuote, SSH_HOST } from "../lib/ssh.ts";
import { remoteArtifactPath } from "./build.ts";

export const STREAM_ORIGIN_UNIT = "ark-stream-origin.service";
export const STREAM_ORIGIN_PORT = 8792;
export const STREAM_ORIGIN_BIN = "/srv/ark/bin/ark-stream";
export const STREAM_ORIGIN_ROOT = "/srv/ark/thin-origin";
export const STREAM_STATUS_MARKER = "___STREAM_ORIGIN_STATUS___";
export const BENCH_JSON_MARKER = "___ARK_STREAM_BENCH_JSON___";

/**
 * Ports other services on the box already use (from the 2026-12-09 `ss -ltnu` audit plus the ASA brief).
 * Only a fast offline guard: `stream-origin status` checks the live listener table, which is the authority.
 */
export const RESERVED_PORTS: Array<{ from: number; to: number; proto: "tcp" | "udp"; owner: string }> = [
  { from: 7777, to: 7899, proto: "udp", owner: "ASE map game ports (6 live maps + testmaps; ASA :7877)" },
  { from: 27015, to: 27050, proto: "udp", owner: "ASE Steam query ports" },
  { from: 32330, to: 32360, proto: "tcp", owner: "ASE RCON ports" },
  { from: 8080, to: 8080, proto: "tcp", owner: "ark-panel" },
  { from: 8790, to: 8790, proto: "tcp", owner: "ASA" },
  { from: 17780, to: 17780, proto: "tcp", owner: "ark-stream binary TCP RPC (docs/ASE_THIN_SERVER_ORIGIN.md)" },
  { from: 22, to: 22, proto: "tcp", owner: "sshd" },
  { from: 80, to: 80, proto: "tcp", owner: "web front (http)" },
  { from: 443, to: 443, proto: "tcp", owner: "web front (https)" },
  { from: 8443, to: 8443, proto: "tcp", owner: "web front (alt https)" },
];

export interface StreamOriginOptions {
  sub: "plan" | "status" | "smoke";
  port: number;
  json: boolean;
  root: string;
  bindHost: string;
  cacheMb: number;
  maxConns: number;
  corpusMib: number;
  workers: number;
  requests: number;
  dryRun: boolean;
}

export function streamOriginUsage(): string {
  return `Usage: bun tools/vps.ts stream-origin <plan|status|smoke> [options]

  plan    Print the isolated systemd user unit (${STREAM_ORIGIN_UNIT}) and exact install commands (installs nothing)
  status  Read-only: unit state, who listens on the port, /healthz + /metrics over loopback, RSS (watch-run ssh)
  smoke   Build ark-stream --release on the VPS, then run 'ark-stream bench-http' on loopback: parity + req/s,
          MB/s, p50/p95/p99, server RSS (synthetic corpus in /tmp, ephemeral port, never touches live maps)

Options:
  --port <n>          HTTP origin port (default ${STREAM_ORIGIN_PORT})
  --root <dir>        Read-only asset root for the unit (default ${STREAM_ORIGIN_ROOT})
  --bind-host <ip>    Unit bind address (default 0.0.0.0)
  --cache-mb <n>      Server compressed block cache (default 1024)
  --max-conns <n>     Connection cap (default 512)
  --corpus-mib <n>    smoke: synthetic corpus size (default 512)
  --workers <n>       smoke: concurrent keep-alive clients (default 8)
  --requests <n>      smoke: requests per worker in the mixed phase (default 250)
  --dry-run           status/smoke: print the remote command instead of running it
  --json              Machine-readable output`;
}

export function portCollisions(port: number, proto: "tcp" | "udp" = "tcp"): string[] {
  return RESERVED_PORTS.filter((r) => r.proto === proto && port >= r.from && port <= r.to).map(
    (r) => `${proto}/${port} is reserved for ${r.owner}`,
  );
}

export function parseStreamOriginArgs(args: string[]): StreamOriginOptions {
  const sub = args[0];
  if (sub !== "plan" && sub !== "status" && sub !== "smoke") {
    throw new Error(`stream-origin needs plan|status|smoke, got '${sub ?? ""}'`);
  }
  const o: StreamOriginOptions = {
    sub,
    port: STREAM_ORIGIN_PORT,
    json: false,
    root: STREAM_ORIGIN_ROOT,
    bindHost: "0.0.0.0",
    cacheMb: 1024,
    maxConns: 512,
    corpusMib: 512,
    workers: 8,
    requests: 250,
    dryRun: false,
  };
  const num = (flag: string, v: string | undefined, min: number, max: number): number => {
    const n = Number(v);
    if (v === undefined || !Number.isInteger(n) || n < min || n > max) {
      throw new Error(`${flag} needs an integer in ${min}..${max}, got '${v ?? ""}'`);
    }
    return n;
  };
  for (let i = 1; i < args.length; i++) {
    const a = args[i];
    const v = args[i + 1];
    switch (a) {
      case "--port":
        o.port = num(a, v, 1024, 65535);
        i++;
        break;
      case "--root":
        if (!v || !v.startsWith("/")) throw new Error("--root needs an absolute remote path");
        o.root = v;
        i++;
        break;
      case "--bind-host":
        if (!v || !/^[0-9a-fA-F:.]+$/.test(v)) throw new Error("--bind-host needs an IP address");
        o.bindHost = v;
        i++;
        break;
      case "--cache-mb":
        o.cacheMb = num(a, v, 0, 65536);
        i++;
        break;
      case "--max-conns":
        o.maxConns = num(a, v, 1, 100_000);
        i++;
        break;
      case "--corpus-mib":
        o.corpusMib = num(a, v, 4, 16_384);
        i++;
        break;
      case "--workers":
        o.workers = num(a, v, 1, 256);
        i++;
        break;
      case "--requests":
        o.requests = num(a, v, 1, 100_000);
        i++;
        break;
      case "--dry-run":
        o.dryRun = true;
        break;
      case "--json":
        o.json = true;
        break;
      default:
        throw new Error(`unknown stream-origin option '${a}'`);
    }
  }
  const clash = portCollisions(o.port);
  if (clash.length) throw new Error(clash.join("; "));
  return o;
}

export function streamOriginExecStart(o: Pick<StreamOriginOptions, "root" | "bindHost" | "port" | "cacheMb" | "maxConns">): string {
  const host = o.bindHost.includes(":") ? `[${o.bindHost}]` : o.bindHost;
  return [
    STREAM_ORIGIN_BIN,
    "serve",
    "--root",
    o.root,
    "--bind",
    "none",
    "--http-bind",
    `${host}:${o.port}`,
    "--server-cache-mb",
    String(o.cacheMb),
    "--max-conns",
    String(o.maxConns),
    "--skip-sm4",
  ].join(" ");
}

/** systemd user unit: HTTP only (`--bind none`), memory/task-capped, never ordered against map units. */
export function buildStreamOriginUnit(o: Pick<StreamOriginOptions, "root" | "bindHost" | "port" | "cacheMb" | "maxConns">): string {
  const memMax = Math.max(512, o.cacheMb * 2 + 256);
  return [
    "[Unit]",
    `Description=ASE thin-client read-only asset origin (ark-stream HTTP :${o.port})`,
    "After=network-online.target",
    "Wants=network-online.target",
    "",
    "[Service]",
    "Type=simple",
    `ExecStart=${streamOriginExecStart(o)}`,
    "Restart=on-failure",
    "RestartSec=3",
    "Nice=5",
    `MemoryHigh=${Math.round(memMax * 0.75)}M`,
    `MemoryMax=${memMax}M`,
    `TasksMax=${o.maxConns + 64}`,
    "LimitNOFILE=16384",
    "NoNewPrivileges=yes",
    "",
    "[Install]",
    "WantedBy=default.target",
    "",
  ].join("\n");
}

export interface StreamOriginPlan {
  unit_name: string;
  unit_path: string;
  port: number;
  collisions: string[];
  exec_start: string;
  unit: string;
  install_steps: string[];
  verify_steps: string[];
  client_origin: string;
}

export function planStreamOrigin(o: StreamOriginOptions, sshHost = SSH_HOST): StreamOriginPlan {
  const unitPath = `~/.config/systemd/user/${STREAM_ORIGIN_UNIT}`;
  const artifact = remoteArtifactPath("ark-stream", { profile: "release" });
  const unit = buildStreamOriginUnit(o);
  return {
    unit_name: STREAM_ORIGIN_UNIT,
    unit_path: unitPath,
    port: o.port,
    collisions: portCollisions(o.port),
    exec_start: streamOriginExecStart(o),
    unit,
    install_steps: [
      "bun tools/vps.ts build ark-stream --release",
      `ssh ${sshHost} ${shQuote(`install -Dm755 ${artifact} ${STREAM_ORIGIN_BIN} && test -d ${o.root}`)}`,
      `bun tools/vps.ts stream-origin plan --port ${o.port} --json | bun -e "process.stdout.write(JSON.parse(await Bun.stdin.text()).unit)" | ssh ${sshHost} ${shQuote(`mkdir -p ~/.config/systemd/user && cat > ${unitPath}`)}`,
      `ssh ${sshHost} ${shQuote(`systemctl --user daemon-reload && systemctl --user enable --now ${STREAM_ORIGIN_UNIT}`)}`,
    ],
    verify_steps: [
      `bun tools/vps.ts stream-origin status --port ${o.port}`,
      `bun tools/vps.ts stream-origin smoke`,
    ],
    client_origin: `http://<${sshHost} public IP>:${o.port}  (ark_payload: -arkstream=http://<ip>:${o.port})`,
  };
}

export function formatPlan(p: StreamOriginPlan): string {
  return [
    `stream-origin plan: ${p.unit_name} on tcp/${p.port} (${p.collisions.length ? `COLLIDES: ${p.collisions.join("; ")}` : "no collision with maps, ASA, panel, RCON or query ports"})`,
    "",
    `# ${p.unit_path}`,
    p.unit,
    "# Install (nothing above runs until you do):",
    ...p.install_steps.map((s) => `  ${s}`),
    "# Verify:",
    ...p.verify_steps.map((s) => `  ${s}`),
    `# Clients: ${p.client_origin}`,
  ].join("\n");
}

// ---------------------------------------------------------------------------
// status (read-only)
// ---------------------------------------------------------------------------

export interface StreamOriginStatus {
  unit: string;
  port: number;
  installed: boolean;
  active_state: string;
  sub_state: string;
  main_pid: number;
  n_restarts: number | null;
  memory_current_mib: number | null;
  rss_mib: number | null;
  listeners: string[];
  port_owner_is_unit: boolean;
  healthz: Record<string, unknown> | null;
  metrics: Record<string, unknown> | null;
  http_error: string | null;
}

/** Self-contained remote Bun script: systemctl show + ss + loopback /healthz,/metrics + /proc RSS. Writes nothing. */
export function buildStatusRemoteScript(port: number, unit = STREAM_ORIGIN_UNIT): string {
  const cfg = JSON.stringify({ port, unit, marker: STREAM_STATUS_MARKER });
  return `
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const cfg = ${cfg};
const run = (cmd, args) => { const r = spawnSync(cmd, args, { encoding: "utf8", timeout: 5000 }); return (r.stdout || "").trim(); };
const show = run("systemctl", ["--user", "show", cfg.unit, "--no-pager", "-p", "LoadState,ActiveState,SubState,MainPID,NRestarts,MemoryCurrent"]);
const u = Object.fromEntries(show.split("\\n").filter((l) => l.includes("=")).map((l) => [l.slice(0, l.indexOf("=")), l.slice(l.indexOf("=") + 1)]));
const pid = Number(u.MainPID || 0) || 0;
const listeners = run("ss", ["-H", "-ltnp"]).split("\\n").filter((l) => new RegExp(":" + cfg.port + "\\\\s").test(l + " "));
let rss = null;
try { const m = fs.readFileSync("/proc/" + pid + "/status", "utf8").match(/VmRSS:\\s+(\\d+)/); if (pid && m) rss = Math.round(Number(m[1]) / 102.4) / 10; } catch {}
const mem = Number(u.MemoryCurrent);
const out = {
  unit: cfg.unit, port: cfg.port, installed: (u.LoadState || "") === "loaded",
  active_state: u.ActiveState || "unknown", sub_state: u.SubState || "unknown", main_pid: pid,
  n_restarts: u.NRestarts !== undefined && u.NRestarts !== "" ? Number(u.NRestarts) : null,
  memory_current_mib: Number.isFinite(mem) && mem > 0 && mem < 2 ** 60 ? Math.round(mem / 104857.6) / 10 : null,
  rss_mib: rss, listeners, port_owner_is_unit: pid > 0 && listeners.some((l) => l.includes("pid=" + pid + ",")),
  healthz: null, metrics: null, http_error: null,
};
const get = async (p) => { const r = await fetch("http://127.0.0.1:" + cfg.port + p, { signal: AbortSignal.timeout(3000) }); if (!r.ok) throw new Error(p + " HTTP " + r.status); return r.json(); };
if (listeners.length) {
  try { out.healthz = await get("/healthz"); out.metrics = await get("/metrics"); } catch (e) { out.http_error = String(e && e.message || e); }
}
console.log(cfg.marker);
console.log(JSON.stringify(out));
`;
}

export function buildWatchRunSshArgs(remoteCmd: string, opts: { stallSec: number; timeoutSec: number }, sshHost = SSH_HOST): string[] {
  return [
    "ssh",
    "--stall",
    `${opts.stallSec}s`,
    "--timeout",
    `${opts.timeoutSec}s`,
    "--kill-after",
    "5s",
    "-o",
    "BatchMode=yes",
    sshHost,
    "--",
    remoteCmd,
  ];
}

export function extractMarkedJson<T>(stdout: string, marker: string): T {
  const idx = stdout.lastIndexOf(marker);
  if (idx < 0) throw new Error(`missing ${marker} in remote output:\n${stdout.trim().slice(-600)}`);
  const rest = stdout.slice(idx + marker.length).trim();
  const line = rest.split(/\r?\n/)[0];
  return JSON.parse(line) as T;
}

/** `ok` = nothing wrong; a not-installed unit with a free port is fine, a foreign listener is not. */
export function statusVerdict(s: StreamOriginStatus): { ok: boolean; summary: string } {
  if (!s.installed) {
    return s.listeners.length
      ? { ok: false, summary: `not installed, but tcp/${s.port} is already taken: ${s.listeners.join(" | ")}` }
      : { ok: true, summary: `not installed; tcp/${s.port} is free` };
  }
  if (s.active_state !== "active") return { ok: false, summary: `installed but ${s.active_state}/${s.sub_state}` };
  if (!s.port_owner_is_unit) return { ok: false, summary: `active, but pid ${s.main_pid} does not own tcp/${s.port}` };
  if (s.http_error || !s.healthz || s.healthz.ok !== true) return { ok: false, summary: `active, health check failed: ${s.http_error ?? "healthz not ok"}` };
  return { ok: true, summary: "active and healthy" };
}

export function formatStatus(s: StreamOriginStatus): string {
  const v = statusVerdict(s);
  const lines = [`stream-origin ${s.unit} tcp/${s.port}: ${v.ok ? "OK" : "PROBLEM"} — ${v.summary}`];
  if (s.installed) {
    lines.push(
      `  unit: ${s.active_state}/${s.sub_state} pid=${s.main_pid} restarts=${s.n_restarts ?? "?"} mem=${s.memory_current_mib ?? "?"} MiB rss=${s.rss_mib ?? "?"} MiB`,
    );
  }
  const h = s.healthz as Record<string, any> | null;
  const m = s.metrics as Record<string, any> | null;
  if (h) lines.push(`  healthz: files=${h.files} catalog=${String(h.catalog_sha256 ?? "").slice(0, 12)} blocks=${h.blocks} conns=${h.active_conns}/${h.max_conns} up=${h.uptime_s}s`);
  if (m) {
    const lat = m.latency_us ?? {};
    const bc = m.block_cache ?? {};
    lines.push(
      `  metrics: reqs=${m.requests?.total} bytes=${((m.bytes_served ?? 0) / 1048576).toFixed(1)} MiB p50=${lat.p50}us p95=${lat.p95}us cache_hit=${bc.hit_rate_pct}% 5xx=${m.requests?.server_errors_5xx}`,
    );
    const top = (m.per_map ?? []).slice(0, 5).map((r: any) => `${r.bucket}:${r.requests}`);
    if (top.length) lines.push(`  top maps: ${top.join(" ")}`);
  }
  return lines.join("\n");
}

// ---------------------------------------------------------------------------
// smoke (loopback bench on the VPS)
// ---------------------------------------------------------------------------

export interface BenchPhase {
  name: string;
  workers: number;
  requests: number;
  errors: number;
  wall_ms: number;
  rps: number;
  body_mib: number;
  mb_s: number;
  p50_ms: number;
  p95_ms: number;
  p99_ms: number;
  max_ms: number;
}

export interface BenchReport {
  ok: boolean;
  corpus: { files: number; bytes: number; gen_ms: number; grid_tiles: number; asset_pairs: number; big_file_mib: number };
  startup_ms: number;
  parity: { checks: number; passed: number; failures: string[] };
  phases: BenchPhase[];
  blocks_wire_ratio: number;
  warm_block_hit_rate_pct: number;
  server: { mode: string; pid: number; rss_mib: number | null; hwm_mib: number | null; threads: number | null; alive_at_end: boolean };
  crashes: number;
  healthz: Record<string, unknown>;
  metrics: Record<string, unknown>;
}

export function buildSmokeRemoteCommand(o: Pick<StreamOriginOptions, "corpusMib" | "workers" | "requests">, artifact: string): string {
  return [
    "nice",
    "-n",
    "5",
    artifact,
    "bench-http",
    "--json",
    "--corpus-mib",
    String(o.corpusMib),
    "--workers",
    String(o.workers),
    "--requests",
    String(o.requests),
  ]
    .map(shQuote)
    .join(" ");
}

export function formatBench(r: BenchReport): string {
  const lines = [
    `ark-stream loopback smoke: ${r.ok ? "PASS" : "FAIL"} | parity ${r.parity.passed}/${r.parity.checks} | crashes ${r.crashes} | corpus ${r.corpus.files} files ${(r.corpus.bytes / 1048576).toFixed(0)} MiB | startup ${r.startup_ms.toFixed(0)} ms`,
  ];
  for (const p of r.phases) {
    lines.push(
      `  ${p.name.padEnd(12)} ${String(p.workers).padStart(3)}w ${String(p.requests).padStart(6)} req ${p.rps.toFixed(0).padStart(7)} req/s ${p.mb_s.toFixed(1).padStart(8)} MB/s  p50 ${p.p50_ms.toFixed(2)} ms  p95 ${p.p95_ms.toFixed(2)} ms  p99 ${p.p99_ms.toFixed(2)} ms  err ${p.errors}`,
    );
  }
  lines.push(
    `  blocks Zstd wire ratio ${r.blocks_wire_ratio.toFixed(2)}x | warm block-cache hits ${r.warm_block_hit_rate_pct.toFixed(1)}% | server RSS ${r.server.rss_mib ?? "?"} MiB (peak ${r.server.hwm_mib ?? "?"} MiB, ${r.server.threads ?? "?"} threads)`,
  );
  for (const f of r.parity.failures) lines.push(`  PARITY FAIL: ${f}`);
  return lines.join("\n");
}

function runWatch(args: string[]): { stdout: string; stderr: string; status: number } {
  const res = spawnSync("watch-run", args, { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 });
  if (res.error) throw new Error(`failed to launch watch-run: ${res.error.message}`);
  return { stdout: res.stdout ?? "", stderr: res.stderr ?? "", status: res.status ?? 1 };
}

export async function cmdStreamOrigin(args: string[]): Promise<void> {
  if (args.length === 0 || args.includes("-h") || args.includes("--help")) {
    console.log(streamOriginUsage());
    process.exit(args.length === 0 ? 2 : 0);
  }
  let o: StreamOriginOptions;
  try {
    o = parseStreamOriginArgs(args);
  } catch (e) {
    console.error(`[stream-origin] ${e instanceof Error ? e.message : String(e)}\n\n${streamOriginUsage()}`);
    process.exit(2);
  }

  if (o.sub === "plan") {
    const p = planStreamOrigin(o);
    console.log(o.json ? JSON.stringify(p, null, 2) : formatPlan(p));
    process.exit(p.collisions.length ? 1 : 0);
  }

  if (o.sub === "status") {
    const wr = buildWatchRunSshArgs(`bun -e ${shQuote(buildStatusRemoteScript(o.port))}`, { stallSec: 20, timeoutSec: 30 });
    if (o.dryRun) {
      console.log(`watch-run ${wr.slice(0, -1).join(" ")} <bun status script>`);
      process.exit(0);
    }
    const r = runWatch(wr);
    try {
      const s = extractMarkedJson<StreamOriginStatus>(r.stdout, STREAM_STATUS_MARKER);
      console.log(o.json ? JSON.stringify({ ...s, verdict: statusVerdict(s) }, null, 2) : formatStatus(s));
      process.exit(statusVerdict(s).ok ? 0 : 1);
    } catch (e) {
      console.error(`[stream-origin] ${e instanceof Error ? e.message : String(e)}`);
      if (r.stderr.trim()) console.error(r.stderr.trim());
      process.exit(r.status || 1);
    }
  }

  // smoke
  const artifact = remoteArtifactPath("ark-stream", { profile: "release" });
  const remote = buildSmokeRemoteCommand(o, artifact);
  const budgetSec = 120 + Math.ceil(o.corpusMib / 8);
  const wr = buildWatchRunSshArgs(remote, { stallSec: 90, timeoutSec: budgetSec });
  if (o.dryRun) {
    console.log(`bun tools/vps.ts build ark-stream --release\nwatch-run ${wr.join(" ")}`);
    process.exit(0);
  }
  const t0 = performance.now();
  // Build in a child whose stdout goes to our stderr, so `--json` stdout is exactly one JSON document.
  const build = spawnSync(process.execPath, [join(import.meta.dir, "..", "vps.ts"), "build", "ark-stream", "--release"], {
    stdio: ["ignore", 2, 2],
  });
  const code = build.status ?? 1;
  if (code !== 0) {
    console.error(`[stream-origin] build failed (exit ${code})`);
    process.exit(code);
  }
  const tBuild = performance.now();
  const r = runWatch(wr);
  try {
    const rep = extractMarkedJson<BenchReport>(r.stdout, BENCH_JSON_MARKER);
    console.log(o.json ? JSON.stringify(rep, null, 2) : formatBench(rep));
    console.error(`[stream-origin] build ${((tBuild - t0) / 1000).toFixed(1)} s, bench ${((performance.now() - tBuild) / 1000).toFixed(1)} s`);
    process.exit(rep.ok ? 0 : 1);
  } catch (e) {
    console.error(`[stream-origin] ${e instanceof Error ? e.message : String(e)}`);
    if (r.stderr.trim()) console.error(r.stderr.trim().slice(-2000));
    process.exit(r.status || 1);
  }
}

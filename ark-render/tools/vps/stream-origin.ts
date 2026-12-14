// `vps.ts stream-origin <plan|status|smoke|advertise>`: isolated ark-stream HTTP origin unit (:8792), read-only status, loopback bench on the VPS, and the opt-in server advertise switch (`advertise --url https://… | --off`, dry-run unless `--apply`) that livemods reads from `/srv/ark/client/stream-origin.kv`.
import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { shQuote, SSH_HOST, SSH_OPTS, watchRunCommandArg } from "../lib/ssh.ts";
import { remoteArtifactPath } from "./build.ts";

export const STREAM_ORIGIN_UNIT = "ark-stream-origin.service";
export const STREAM_ORIGIN_PORT = 8792;
export const STREAM_ORIGIN_BIN = "/srv/ark/bin/ark-stream";
export const STREAM_ORIGIN_ROOT = "/srv/ark/thin-origin";
export const STREAM_STATUS_MARKER = "___STREAM_ORIGIN_STATUS___";
export const BENCH_JSON_MARKER = "___ARK_STREAM_BENCH_JSON___";
export const ADVERTISE_MARKER = "___STREAM_ORIGIN_ADVERTISE___";
/** Global opt-in KV livemods resolves after any per-map `stream-origin.kv` (helpers/ark-contracts GLOBAL_STREAM_ORIGIN_KV). */
export const GLOBAL_STREAM_ORIGIN_KV = "/srv/ark/client/stream-origin.kv";
export const STREAM_ORIGIN_MAPS_ROOT = "/srv/ark/maps";
/** Matches ark_contracts::stream_origin::MAX_ORIGIN_URL_LEN so an advertised URL always fits the A2S payload. */
export const MAX_ORIGIN_URL_LEN = 200;
export const ADVERTISE_ALLOWED_CODECS = ["texwire", "zstd", "lz4", "raw"] as const;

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
  sub: "plan" | "status" | "smoke" | "advertise";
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
  /** advertise only: normalized https:// origin root, or null when --off / n/a. */
  url: string | null;
  /** advertise only: remove the global KV (opt back out); per-map KVs and env still win if present. */
  off: boolean;
  /** advertise only: actually write/remove the remote KV. Without it advertise is a safe dry-run. */
  apply: boolean;
  /** advertise only: expected 16-hex catalog fingerprint the live /healthz must match. */
  fingerprint: string | null;
  healthTimeoutMs: number;
}

export function streamOriginUsage(): string {
  return `Usage: bun tools/vps.ts stream-origin <plan|status|smoke|advertise> [options]

  plan    Print the isolated systemd user unit (${STREAM_ORIGIN_UNIT}) and exact install commands (installs nothing)
  status  Read-only: unit state, who listens on the port, /healthz + /metrics over loopback, RSS (watch-run ssh)
  smoke   Build ark-stream --release on the VPS, then run 'ark-stream bench-http' on loopback: parity + req/s,
          MB/s, p50/p95/p99, server RSS (synthetic corpus in /tmp, ephemeral port, never touches live maps)
  advertise  Opt-in server switch livemods advertises to thin clients: '--url <https-origin>' writes
          ${GLOBAL_STREAM_ORIGIN_KV} (atomically, after probing <url>/healthz and pinning its catalog
          fingerprint/codecs), '--off' removes that global KV. SAFE DRY-RUN by default: nothing is
          written unless '--apply' is given. Per-map stream-origin.kv files and ARK_STREAM_ORIGIN_URL
          env still take precedence over / restore after the global KV (see crates/livemods stream_origin.rs).

Options:
  --port <n>          HTTP origin port (default ${STREAM_ORIGIN_PORT})
  --root <dir>        Read-only asset root for the unit (default ${STREAM_ORIGIN_ROOT})
  --bind-host <ip>    Unit bind address (default 0.0.0.0)
  --cache-mb <n>      Server compressed block cache (default 1024)
  --max-conns <n>     Connection cap (default 512)
  --corpus-mib <n>    smoke: synthetic corpus size (default 512)
  --workers <n>       smoke: concurrent keep-alive clients (default 8)
  --requests <n>      smoke: requests per worker in the mixed phase (default 250)
  --dry-run           status/smoke: print the remote command instead of running it; advertise: explicit dry-run (default)
  --url <https-url>   advertise: https origin root to advertise (no path/query/userinfo, <=${MAX_ORIGIN_URL_LEN} chars)
  --off               advertise: remove the global KV instead of writing one
  --apply             advertise: perform the write/remove on the VPS (without it, nothing changes)
  --fingerprint <hex> advertise --url: expected catalog fingerprint (1-16 hex digits); /healthz must match it exactly
  --health-timeout-ms <n> advertise --url: /healthz probe timeout (default 5000)
  --json              Machine-readable output`;
}

export function portCollisions(port: number, proto: "tcp" | "udp" = "tcp"): string[] {
  return RESERVED_PORTS.filter((r) => r.proto === proto && port >= r.from && port <= r.to).map(
    (r) => `${proto}/${port} is reserved for ${r.owner}`,
  );
}

export function parseStreamOriginArgs(args: string[]): StreamOriginOptions {
  const sub = args[0];
  if (sub !== "plan" && sub !== "status" && sub !== "smoke" && sub !== "advertise") {
    throw new Error(`stream-origin needs plan|status|smoke|advertise, got '${sub ?? ""}'`);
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
    url: null,
    off: false,
    apply: false,
    fingerprint: null,
    healthTimeoutMs: 5000,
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
      case "--url":
        o.url = validateAdvertiseUrl(v ?? "");
        i++;
        break;
      case "--off":
        o.off = true;
        break;
      case "--apply":
        o.apply = true;
        break;
      case "--fingerprint":
        o.fingerprint = normalizeCatalogFingerprint(v ?? "");
        i++;
        break;
      case "--health-timeout-ms":
        o.healthTimeoutMs = num(a, v, 500, 30_000);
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
  if (sub === "advertise") {
    if (o.off && o.url) throw new Error("advertise: --url and --off are mutually exclusive");
    if (!o.off && !o.url) throw new Error("advertise needs --url <https-origin> or --off");
    if (o.off && o.fingerprint) throw new Error("advertise: --fingerprint only applies with --url");
    if (o.apply && o.dryRun) throw new Error("advertise: --apply and --dry-run conflict (advertise is already dry-run by default)");
  } else if (o.url || o.off || o.apply || o.fingerprint) {
    throw new Error("--url/--off/--apply/--fingerprint are only valid with the advertise subcommand");
  }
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
    ...SSH_OPTS,
    sshHost,
    "--",
    watchRunCommandArg(remoteCmd),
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
// advertise (opt-in server switch: global stream-origin.kv, dry-run by default)
// ---------------------------------------------------------------------------

/** Validated origin to advertise, exactly as livemods parses it from `stream-origin.kv`. */
export interface AdvertisedOrigin {
  url: string;
  /** 16-char lowercase hex catalog fingerprint from the origin's /healthz (never all-zero). */
  catalogFingerprint: string;
  codecs: string[];
  prepacked: boolean;
  catalogSha256: string;
  files: number;
}

/**
 * HTTPS-only origin root. Mirrors ark_contracts sanitize_origin_url (length, delimiter and
 * control-char rejection) plus origin-root stricteness: no userinfo, path, query or fragment.
 * Returns the normalized `https://host[:port]` with no trailing slash.
 */
export function validateAdvertiseUrl(raw: string): string {
  if (typeof raw !== "string" || !raw.trim()) throw new Error("--url needs an https:// origin URL");
  const s = raw.trim().replace(/\/+$/, "");
  if (s.length > MAX_ORIGIN_URL_LEN) throw new Error(`--url exceeds ${MAX_ORIGIN_URL_LEN} chars (A2S payload limit)`);
  if (/[\s\u0000-\u001f\u007f|;"'\\]/.test(s)) throw new Error("--url contains whitespace, control or delimiter characters (| ; \" ' \\)");
  let u: URL;
  try {
    u = new URL(s);
  } catch {
    throw new Error(`--url is not a valid URL: '${raw}'`);
  }
  if (u.protocol !== "https:") throw new Error("--url must be https:// (plain http/tcp origins are not advertised)");
  if (u.username || u.password) throw new Error("--url must not contain userinfo");
  if (u.search || u.hash) throw new Error("--url must not contain a query or fragment");
  if (u.pathname !== "/" && u.pathname !== "") throw new Error("--url must be an origin root (no path)");
  if (!u.hostname) throw new Error("--url must contain a host");
  return `https://${u.host}`;
}

/** 64-bit catalog fingerprint as 16 lowercase hex chars (ark_contracts parse_fingerprint_hex, zero-padded). */
export function normalizeCatalogFingerprint(raw: string | number): string {
  if (typeof raw === "number") {
    if (!Number.isSafeInteger(raw) || raw < 0) throw new Error(`catalog fingerprint number is invalid: ${raw}`);
    return raw.toString(16).padStart(16, "0");
  }
  const hex = String(raw ?? "").trim().replace(/^0[xX]/, "");
  if (!/^[0-9a-fA-F]{1,16}$/.test(hex)) throw new Error(`catalog fingerprint must be 1-16 hex digits, got '${String(raw ?? "")}'`);
  return hex.toLowerCase().padStart(16, "0");
}

function normalizeAdvertiseCodecs(raw: unknown): string[] {
  if (!Array.isArray(raw)) throw new Error("healthz codecs must be an array");
  const out: string[] = [];
  for (const c of raw) {
    const v = String(c).trim().toLowerCase();
    if ((ADVERTISE_ALLOWED_CODECS as readonly string[]).includes(v) && !out.includes(v)) out.push(v);
  }
  return out;
}

/**
 * Validates a live origin /healthz body before anything is advertised: ok flag, non-empty catalog,
 * 64-hex catalog_sha256, a non-zero fingerprint matching any operator-pinned expectation, and a
 * codec list that includes zstd. Throws with the specific mismatch; never returns a partial origin.
 */
export function validateAdvertiseHealth(url: string, health: unknown, expectedFingerprint?: string | null): AdvertisedOrigin {
  const originUrl = validateAdvertiseUrl(url);
  if (!health || typeof health !== "object" || Array.isArray(health)) throw new Error("healthz body is not a JSON object");
  const h = health as Record<string, unknown>;
  if (h.ok !== true) throw new Error(`healthz ok is not true (got ${JSON.stringify(h.ok ?? null)})`);
  const files = h.files;
  if (typeof files !== "number" || !Number.isInteger(files) || files < 1) {
    throw new Error(`healthz catalog is empty or missing (files=${JSON.stringify(files ?? null)}); refusing to advertise an empty origin`);
  }
  const sha = h.catalog_sha256;
  if (typeof sha !== "string" || !/^[0-9a-fA-F]{64}$/.test(sha)) throw new Error("healthz catalog_sha256 must be 64 hex chars");
  let fingerprint: string;
  try {
    fingerprint = normalizeCatalogFingerprint(h.catalog_fingerprint as string);
  } catch {
    throw new Error(`healthz catalog_fingerprint is missing or invalid: ${JSON.stringify(h.catalog_fingerprint ?? null)}`);
  }
  if (/^0+$/.test(fingerprint)) throw new Error("healthz catalog_fingerprint is zero (unknown); refusing to advertise");
  if (expectedFingerprint) {
    const expected = normalizeCatalogFingerprint(expectedFingerprint);
    if (fingerprint !== expected) {
      throw new Error(`catalog fingerprint mismatch: healthz=${fingerprint} expected=${expected}; refusing to advertise a stale origin`);
    }
  }
  const codecs = normalizeAdvertiseCodecs(h.codecs);
  if (!codecs.includes("zstd")) throw new Error(`healthz codecs must include zstd (got ${codecs.join(",") || "none"})`);
  if (h.blocks !== undefined && h.blocks !== null && h.blocks !== "v1") {
    throw new Error(`healthz blocks capability is ${JSON.stringify(h.blocks)} (expected "v1" or null)`);
  }
  if (h.prepacked !== undefined && typeof h.prepacked !== "boolean") throw new Error("healthz prepacked must be a boolean");
  return {
    url: originUrl,
    catalogFingerprint: fingerprint,
    codecs,
    prepacked: h.prepacked === true,
    catalogSha256: sha.toLowerCase(),
    files,
  };
}

/** Renders the exact KV livemods `StreamOriginAdvertisement::from_kv` parses (keys fixed by that contract). */
export function buildAdvertiseKv(adv: AdvertisedOrigin): string {
  const url = validateAdvertiseUrl(adv.url);
  const fingerprint = normalizeCatalogFingerprint(adv.catalogFingerprint);
  if (/^0+$/.test(fingerprint)) throw new Error("refusing to write a zero catalog fingerprint");
  const codecs = normalizeAdvertiseCodecs(adv.codecs);
  if (!codecs.includes("zstd")) throw new Error("refusing to advertise codecs without zstd");
  return [
    `url=${url}`,
    `fingerprint=${fingerprint}`,
    `codecs=${codecs.join(",")}`,
    `prepacked=${adv.prepacked ? "1" : "0"}`,
    "",
  ].join("\n");
}

type AdvertiseFetch = (url: string, init?: { signal?: AbortSignal; redirect?: string; headers?: Record<string, string> }) => Promise<{
  ok: boolean;
  status: number;
  text(): Promise<string>;
}>;

/** Read-only GET <url>/healthz probe (no redirects, capped body). Throws on any transport/HTTP failure. */
export async function fetchAdvertiseHealth(
  url: string,
  opts: { timeoutMs?: number; fetchFn?: AdvertiseFetch } = {},
): Promise<unknown> {
  const doFetch = (opts.fetchFn ?? fetch) as AdvertiseFetch;
  const healthUrl = `${validateAdvertiseUrl(url)}/healthz`;
  let res: Awaited<ReturnType<AdvertiseFetch>>;
  try {
    res = await doFetch(healthUrl, {
      signal: AbortSignal.timeout(opts.timeoutMs ?? 5000),
      redirect: "error",
      headers: { accept: "application/json" },
    });
  } catch (e) {
    throw new Error(`health probe ${healthUrl} failed: ${e instanceof Error ? e.message : String(e)}`);
  }
  if (!res.ok) throw new Error(`health probe ${healthUrl} returned HTTP ${res.status}`);
  const text = await res.text();
  if (text.length > 65_536) throw new Error(`health probe ${healthUrl} body exceeds 64 KiB`);
  try {
    return JSON.parse(text) as unknown;
  } catch {
    throw new Error(`health probe ${healthUrl} did not return JSON`);
  }
}

export interface AdvertiseApplyResult {
  ok: boolean;
  action: "write" | "remove";
  path: string;
  existed_before: boolean;
  removed: boolean;
  bytes_written: number | null;
  verified: boolean;
  /** Per-map KVs that override the global one (reported, never touched by advertise). */
  per_map_overrides: string[];
  error: string | null;
}

/**
 * Self-contained remote Bun script for `--apply`: writes the KV via same-dir temp file + fsync +
 * rename (+ dir fsync), then reads it back and requires byte equality; `--off` unlinks the global
 * KV. Always prints one marked JSON line (including on error) so the caller can decide from `ok`.
 */
export function buildAdvertiseRemoteScript(
  action: "write" | "remove",
  kvContent: string | null,
  opts: { kvPath?: string; mapsRoot?: string } = {},
): string {
  const cfg = JSON.stringify({
    action,
    content: action === "write" ? kvContent : null,
    kvPath: opts.kvPath ?? GLOBAL_STREAM_ORIGIN_KV,
    mapsRoot: opts.mapsRoot ?? STREAM_ORIGIN_MAPS_ROOT,
    marker: ADVERTISE_MARKER,
  });
  return `
const fs = require("node:fs");
const path = require("node:path");
const cfg = ${cfg};
const out = {
  ok: false, action: cfg.action, path: cfg.kvPath, existed_before: false,
  removed: false, bytes_written: null, verified: false, per_map_overrides: [], error: null,
};
let tmp = null;
const fsyncDir = (dir) => { try { const fd = fs.openSync(dir, "r"); try { fs.fsyncSync(fd); } finally { fs.closeSync(fd); } } catch {} };
try {
  try {
    for (const name of fs.readdirSync(cfg.mapsRoot)) {
      const p = path.join(cfg.mapsRoot, name, "stream-origin.kv");
      if (fs.existsSync(p)) out.per_map_overrides.push(p);
    }
  } catch {}
  out.existed_before = fs.existsSync(cfg.kvPath);
  if (cfg.action === "write") {
    const dir = path.dirname(cfg.kvPath);
    fs.mkdirSync(dir, { recursive: true });
    tmp = cfg.kvPath + ".tmp." + process.pid;
    const fd = fs.openSync(tmp, "w", 0o644);
    try { fs.writeFileSync(fd, cfg.content, "utf8"); fs.fsyncSync(fd); } finally { fs.closeSync(fd); }
    fs.renameSync(tmp, cfg.kvPath);
    tmp = null;
    fsyncDir(dir);
    out.bytes_written = Buffer.byteLength(cfg.content, "utf8");
    out.verified = fs.readFileSync(cfg.kvPath, "utf8") === cfg.content;
    out.ok = out.verified;
    if (!out.ok) out.error = "read-back mismatch after rename";
  } else {
    if (out.existed_before) { fs.unlinkSync(cfg.kvPath); out.removed = true; fsyncDir(path.dirname(cfg.kvPath)); }
    out.verified = !fs.existsSync(cfg.kvPath);
    out.ok = out.verified;
    if (!out.ok) out.error = "KV still present after unlink";
  }
} catch (e) {
  out.error = String(e && e.message || e);
  if (tmp) { try { fs.unlinkSync(tmp); } catch {} }
}
console.log(cfg.marker);
console.log(JSON.stringify(out));
`;
}

export function formatAdvertiseDryRun(action: "write" | "remove", adv: AdvertisedOrigin | null, kv: string | null): string {
  if (action === "remove") {
    return [
      `stream-origin advertise --off: DRY-RUN (nothing written; pass --apply to remove)`,
      `  would remove ${GLOBAL_STREAM_ORIGIN_KV}`,
      `  note: any per-map stream-origin.kv or ARK_STREAM_ORIGIN_URL env still wins (livemods precedence); the apply run reports per-map overrides.`,
    ].join("\n");
  }
  if (!adv || !kv) throw new Error("formatAdvertiseDryRun write needs an origin and KV");
  return [
    `stream-origin advertise: DRY-RUN (nothing written; pass --apply to write atomically)`,
    `  target: ${GLOBAL_STREAM_ORIGIN_KV}`,
    `  origin: ${adv.url} fingerprint=${adv.catalogFingerprint} codecs=${adv.codecs.join(",")} prepacked=${adv.prepacked ? 1 : 0} files=${adv.files} catalog_sha256=${adv.catalogSha256.slice(0, 12)}…`,
    `  kv:\n${kv.trimEnd().split("\n").map((l) => `    ${l}`).join("\n")}`,
  ].join("\n");
}

export function formatAdvertiseResult(r: AdvertiseApplyResult): string {
  const lines = [
    `stream-origin advertise ${r.action}: ${r.ok ? "OK" : "FAILED"} — ${r.path} (existed_before=${r.existed_before}, verified=${r.verified}${r.bytes_written != null ? `, bytes=${r.bytes_written}` : ""}${r.removed ? ", removed=true" : ""})`,
  ];
  if (r.error) lines.push(`  error: ${r.error}`);
  if (r.per_map_overrides.length) {
    lines.push(`  note: per-map overrides still take precedence and were not touched: ${r.per_map_overrides.join(", ")}`);
  } else {
    lines.push(`  note: no per-map stream-origin.kv overrides found under ${STREAM_ORIGIN_MAPS_ROOT}`);
  }
  lines.push(`  note: env ARK_STREAM_ORIGIN_URL (if set on a map unit) still applies when the global KV is absent.`);
  lines.push(`  note: takes effect on the next livemods tick (inotify / 5s A2S refresh) on maps whose deployed liblivemods contains stream_origin.`);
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
  /** Mirrors `ServerFootprint` in crates/ark-stream/src/bench_http.rs. */
  server: {
    mode: string;
    pid: number;
    prepacked?: boolean;
    pack_ms?: number | null;
    rss_mib: number | null;
    hwm_mib: number | null;
    threads: number | null;
    cpu_s?: number | null;
    cpu_us_per_req?: number | null;
    alive_at_end: boolean;
  };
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

  if (o.sub === "advertise") {
    function fail(msg: string, extra: Record<string, unknown> = {}): never {
      console.error(`[stream-origin] ${msg}`);
      if (o.json) console.log(JSON.stringify({ ok: false, dry_run: !o.apply, action: o.off ? "remove" : "write", path: GLOBAL_STREAM_ORIGIN_KV, ...extra, error: msg }, null, 2));
      process.exit(1);
    }
    if (o.off) {
      if (!o.apply) {
        if (o.json) console.log(JSON.stringify({ ok: true, dry_run: true, action: "remove", path: GLOBAL_STREAM_ORIGIN_KV, kv: null }, null, 2));
        else console.log(formatAdvertiseDryRun("remove", null, null));
        process.exit(0);
      }
      const wr = buildWatchRunSshArgs(`bun -e ${shQuote(buildAdvertiseRemoteScript("remove", null))}`, { stallSec: 20, timeoutSec: 30 });
      const r = runWatch(wr);
      let res: AdvertiseApplyResult;
      try {
        res = extractMarkedJson<AdvertiseApplyResult>(r.stdout, ADVERTISE_MARKER);
      } catch (e) {
        fail(e instanceof Error ? e.message : String(e));
      }
      console.log(o.json ? JSON.stringify({ ...res, dry_run: false }, null, 2) : formatAdvertiseResult(res));
      process.exit(res.ok ? 0 : 1);
    }
    // --url path: probe + validate health BEFORE any write; dry-run stops here.
    let adv: AdvertisedOrigin;
    try {
      const health = await fetchAdvertiseHealth(o.url as string, { timeoutMs: o.healthTimeoutMs });
      adv = validateAdvertiseHealth(o.url as string, health, o.fingerprint);
    } catch (e) {
      fail(`advertise health validation failed (nothing written): ${e instanceof Error ? e.message : String(e)}`, { url: o.url });
    }
    const kv = buildAdvertiseKv(adv);
    const originJson = {
      url: adv.url,
      catalog_fingerprint: adv.catalogFingerprint,
      codecs: adv.codecs,
      prepacked: adv.prepacked,
      catalog_sha256: adv.catalogSha256,
      files: adv.files,
    };
    if (!o.apply) {
      if (o.json) console.log(JSON.stringify({ ok: true, dry_run: true, action: "write", path: GLOBAL_STREAM_ORIGIN_KV, origin: originJson, kv }, null, 2));
      else console.log(formatAdvertiseDryRun("write", adv, kv));
      process.exit(0);
    }
    const wr = buildWatchRunSshArgs(`bun -e ${shQuote(buildAdvertiseRemoteScript("write", kv))}`, { stallSec: 20, timeoutSec: 30 });
    const r = runWatch(wr);
    let res: AdvertiseApplyResult;
    try {
      res = extractMarkedJson<AdvertiseApplyResult>(r.stdout, ADVERTISE_MARKER);
    } catch (e) {
      fail(e instanceof Error ? e.message : String(e), { origin: originJson });
    }
    console.log(o.json ? JSON.stringify({ ...res, dry_run: false, origin: originJson }, null, 2) : formatAdvertiseResult(res));
    process.exit(res.ok ? 0 : 1);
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

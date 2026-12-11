// verify-rollout-readiness.ts — 100% READ-ONLY pre-flight for Phase 4 · Track 3 (promote ASA Wave 11 + ASE Wave 10 to 147.135.6.166, open :8792).
// NEVER restarts services, NEVER changes UFW, NEVER copies files to /srv/asa or /srv/ark, NEVER reads secret contents (stat-only).
// Usage:
//   bun asa-render/tools/verify-rollout-readiness.ts [--offline] [--out <path>] [--strict] [--host 147.135.6.166] [--ssh-user ubuntu] [--ssh-key <path>] [--json]
// Exit 0 when a report was written; --strict exits 1 when blockers exist.

import { existsSync, mkdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { exec, Failure, main, step } from "../lib/run";
import { DEFAULT_GAME_PORT, DEFAULT_MODSYNC_PORT, DEFAULT_SERVER_HOST, liveRconPasswordPath } from "./rcon";
import { buildSshCommonArgs, formatSshTarget, REPO_ROOT } from "./ship";

export const OPENARK_ROOT = path.resolve(REPO_ROOT, "..");
export const DEFAULT_HOST = process.env.ASA_VPS_HOST ?? DEFAULT_SERVER_HOST;
export const DEFAULT_SSH_USER = process.env.ASA_VPS_SSH_USER ?? "ubuntu";
export const DEFAULT_SSH_KEY = process.env.ASA_VPS_SSH_KEY ?? path.join(os.homedir(), ".ssh", "vps");
export const GAME_PORT = DEFAULT_GAME_PORT; // 7877
export const MODSYNC_PORT = DEFAULT_MODSYNC_PORT; // 8790
export const STREAM_PORT = 8792;
export const MIN_FREE_RAM_MB = 4096;
export const WARN_FREE_RAM_MB = 8192;
export const MIN_FREE_DISK_GB = 10;
export const WARN_FREE_DISK_GB = 20;
export const ASA_SERVER_SERVICE = "asa-wave9-server.service";
export const ASA_MODSYNC_SERVICE = "asa-modsync.service";
export const STREAM_USER_UNIT = "ark-stream-origin.service";
export const ASE_MAP_SERVICES = [
  "ark-map@Aberration_P.service",
  "ark-map@Extinction.service",
  "ark-map@Gen2.service",
  "ark-map@Genesis.service",
  "ark-map@Ragnarok.service",
  "ark-map@TheIsland.service",
] as const;

export interface RolloutOptions {
  offline: boolean;
  strict: boolean;
  json: boolean;
  out: string;
  host: string;
  sshUser: string;
  sshKey: string;
  secretPath: string;
}

export interface SecretPresence { path: string; present: boolean; non_empty: boolean; mode: string }
export interface ArtifactCheck { label: string; path: string; present: boolean; bytes: number }
export interface ShipDryRun { ok: boolean; exitCode: number; tail: string }
export interface DiskInfo { filesystem: string; size_gb: number; used_gb: number; avail_gb: number; use_pct: number; mount: string }
export interface RemoteVitals {
  hostname: string;
  uptime: string;
  mem_total_mb: number | null;
  mem_available_mb: number | null;
  disk_srv: DiskInfo | null;
  units: Record<string, string>;
  user_units: Record<string, string>;
  listeners: Record<number, string>;
  ufw: { active: boolean | null; rules: Record<number, string> };
}
export interface CheckResult { id: string; status: "pass" | "blocker" | "warning" | "skip"; detail: string }
export interface ReadinessInput {
  secret: SecretPresence;
  sshKeyPresent: boolean;
  artifacts: ArtifactCheck[];
  shipDryRuns: { asa: ShipDryRun | null; ase: ShipDryRun | null };
  remote: RemoteVitals | null;
  remoteError: string | null;
  offline: boolean;
}
export interface ReadinessReport {
  schema: string;
  generated_at: string;
  host: string;
  offline: boolean;
  ready_for_go: boolean;
  blockers: string[];
  warnings: string[];
  checks: CheckResult[];
  local: {
    secret: SecretPresence;
    ssh_key_present: boolean;
    artifacts: ArtifactCheck[];
    ship_dry_runs: { asa: ShipDryRun | null; ase: ShipDryRun | null };
  };
  remote: RemoteVitals | null;
  remote_error: string | null;
  rollout_steps_on_go: string[];
}

export function parseRolloutArgs(argv: string[], env: Record<string, string | undefined> = process.env): RolloutOptions {
  const opts: RolloutOptions = {
    offline: false, strict: false, json: false, out: "",
    host: env.ASA_VPS_HOST ?? DEFAULT_HOST,
    sshUser: env.ASA_VPS_SSH_USER ?? DEFAULT_SSH_USER,
    sshKey: env.ASA_VPS_SSH_KEY ?? DEFAULT_SSH_KEY,
    secretPath: liveRconPasswordPath(env),
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => { const v = argv[++i]; if (v === undefined) throw new Failure(`Missing value for ${a}`, 2); return v; };
    if (a === "--offline") opts.offline = true;
    else if (a === "--strict") opts.strict = true;
    else if (a === "--json") opts.json = true;
    else if (a === "--out") opts.out = next();
    else if (a === "--host") opts.host = next();
    else if (a === "--ssh-user") opts.sshUser = next();
    else if (a === "--ssh-key") opts.sshKey = next();
    else if (a === "--secret-path") opts.secretPath = next();
    else if (a === "-h" || a === "--help") {
      console.log("Usage: bun asa-render/tools/verify-rollout-readiness.ts [--offline] [--out <path>] [--strict] [--json] [--host 147.135.6.166]");
      process.exit(0);
    } else throw new Failure(`Unknown argument: ${a}`, 2);
  }
  return opts;
}

/** Stat-only secret check: existence + non-empty + permission bits. The secret bytes are never read. */
export function checkSecretPresence(secretPath: string): SecretPresence {
  if (!secretPath || !existsSync(secretPath)) return { path: secretPath, present: false, non_empty: false, mode: "" };
  const st = statSync(secretPath);
  return { path: secretPath, present: true, non_empty: st.size > 0, mode: (st.mode & 0o777).toString(8).padStart(3, "0") };
}

export function localArtifactCandidates(openarkRoot = OPENARK_ROOT): ArtifactCheck[] {
  const specs: Array<[string, string]> = [
    ["asa-wave11-payload", path.join(openarkRoot, "asa-render", "target", "release", "asa_payload.dll")],
    ["asa-wave11-loader", path.join(openarkRoot, "asa-render", "target", "release", "asa_loader.dll")],
    ["ase-wave10-payload", path.join(openarkRoot, "ark-render", "target", "release", "ark_payload.dll")],
    ["ase-stream-origin", path.join(openarkRoot, "ark-render", "target", "release", "ark-stream")],
  ];
  return specs.map(([label, p]) => {
    if (!existsSync(p)) return { label, path: p, present: false, bytes: 0 };
    return { label, path: p, present: true, bytes: statSync(p).size };
  });
}

/** The one remote command: strictly read-only probes (free/df/systemctl is-active/ss/ufw status/hostname). */
export function buildRemoteProbeCommand(): string {
  const units = [ASA_SERVER_SERVICE, ASA_MODSYNC_SERVICE, ...ASE_MAP_SERVICES].join(" ");
  return [
    `echo __MEM__; free -m`,
    `echo __DF__; df -BG /srv / 2>/dev/null`,
    `echo __UNITS__; for u in ${units}; do printf '%s=' "$u"; systemctl is-active "$u" 2>/dev/null || echo unknown; done`,
    `echo __USERUNITS__; printf '${STREAM_USER_UNIT}='; systemctl --user is-active ${STREAM_USER_UNIT} 2>/dev/null || echo inactive`,
    `echo __SS__; ss -H -ltnup 2>/dev/null || ss -H -ltn 2>/dev/null || true`,
    `echo __UFW__; (sudo -n ufw status 2>/dev/null || ufw status 2>/dev/null || echo 'ufw:unavailable')`,
    `echo __HOST__; hostname; uptime -p 2>/dev/null || uptime`,
  ].join("; ");
}

export function parseMemAvailableMb(freeMOutput: string): { totalMb: number | null; availableMb: number | null } {
  const line = freeMOutput.split(/\r?\n/).find((l) => /^Mem:/.test(l.trim()));
  if (!line) return { totalMb: null, availableMb: null };
  const nums = line.trim().split(/\s+/).slice(1).map(Number);
  return { totalMb: Number.isFinite(nums[0]) ? nums[0] : null, availableMb: Number.isFinite(nums[5]) ? nums[5] : null };
}

export function parseDfBg(dfOutput: string): DiskInfo[] {
  const out: DiskInfo[] = [];
  for (const line of dfOutput.split(/\r?\n/)) {
    const m = /^(\S+)\s+(\d+)G\s+(\d+)G\s+(\d+)G\s+(\d+)%\s+(\S+)$/.exec(line.trim());
    if (m) out.push({ filesystem: m[1], size_gb: Number(m[2]), used_gb: Number(m[3]), avail_gb: Number(m[4]), use_pct: Number(m[5]), mount: m[6] });
  }
  return out;
}

export function parseListeningPorts(ssOutput: string): Record<number, string> {
  const ports: Record<number, string> = {};
  for (const line of ssOutput.split(/\r?\n/)) {
    // TCP listeners say LISTEN; UDP game sockets (ASA :7877) say UNCONN. Both count as bound.
    if (!/\b(LISTEN|UNCONN)\b/.test(line)) continue;
    const m = /:(\d+)\s/.exec(line);
    if (m) ports[Number(m[1])] = line.trim();
  }
  return ports;
}

export function parseUfwStatus(ufwOutput: string): { active: boolean | null; rules: Record<number, string> } {
  const rules: Record<number, string> = {};
  let active: boolean | null = null;
  if (/Status:\s*active/i.test(ufwOutput)) active = true;
  else if (/Status:\s*inactive/i.test(ufwOutput)) active = false;
  for (const line of ufwOutput.split(/\r?\n/)) {
    const m = /(\d+)\/(tcp|udp)\b.*?\b(ALLOW|DENY|LIMIT|REJECT)\b/i.exec(line);
    if (m) rules[Number(m[1])] = m[3].toUpperCase();
  }
  return { active, rules };
}

export function parseRemoteProbe(raw: string): RemoteVitals {
  const sections: Record<string, string> = {};
  let current = "";
  for (const line of raw.split(/\r?\n/)) {
    const m = /^__(MEM|DF|UNITS|USERUNITS|SS|UFW|HOST)__$/.exec(line.trim());
    if (m) { current = m[1]; sections[current] = ""; continue; }
    if (current) sections[current] += line + "\n";
  }
  const mem = parseMemAvailableMb(sections.MEM ?? "");
  const disks = parseDfBg(sections.DF ?? "");
  const units: Record<string, string> = {};
  for (const line of (sections.UNITS ?? "").split(/\r?\n/)) {
    const m = /^([\w.@-]+)=(\S+)$/.exec(line.trim());
    if (m) units[m[1]] = m[2];
  }
  const userUnits: Record<string, string> = {};
  for (const line of (sections.USERUNITS ?? "").split(/\r?\n/)) {
    const m = /^([\w.@-]+)=(\S+)$/.exec(line.trim());
    if (m) userUnits[m[1]] = m[2];
  }
  const hostLines = (sections.HOST ?? "").split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
  return {
    hostname: hostLines[0] ?? "",
    uptime: hostLines.slice(1).join(" "),
    mem_total_mb: mem.totalMb,
    mem_available_mb: mem.availableMb,
    disk_srv: disks.find((d) => d.mount === "/srv") ?? disks[0] ?? null,
    units,
    user_units: userUnits,
    listeners: parseListeningPorts(sections.SS ?? ""),
    ufw: parseUfwStatus(sections.UFW ?? ""),
  };
}

export function rolloutStepsOnGo(host = DEFAULT_HOST): string[] {
  const target = `ubuntu@${host}`;
  return [
    "bun asa-render/tools/verify-rollout-readiness.ts --strict --out %TEMP%/opencode/rollout-readiness.json   # re-run this preflight; must print ready_for_go=true",
    "bun asa-render/tools/ship.ts --server --force   # ASA Wave 11: build asa-payload+asa-loader, atomic hot-upload asa_payload.dll (no service restart)",
    "bun ark-render/tools/vps.ts ship --dry-run --offline   # ASE Wave 10 preview, then on Go: bun ark-render/tools/vps.ts ship",
    `bun ark-render/tools/vps.ts build ark-stream --release   # then install ${STREAM_USER_UNIT} per: bun ark-render/tools/vps.ts stream-origin plan --json`,
    `ssh ${target} "sudo ufw allow 8792/tcp comment 'ark stream-origin' && systemctl --user daemon-reload && systemctl --user enable --now ${STREAM_USER_UNIT}"   # opens :8792 (only mutating step; run only on Go)`,
    "bun ark-render/tools/verify-rollout-readiness.ts --strict --out %TEMP%/opencode/rollout-readiness.json   # post-check: ASA/ASE active, :7877/:8790 listening, :8792 owned by stream-origin",
  ];
}

export function evaluateReadiness(input: ReadinessInput): Omit<ReadinessReport, "schema" | "generated_at" | "host" | "local" | "remote" | "remote_error" | "offline"> {
  const checks: CheckResult[] = [];
  const add = (id: string, status: CheckResult["status"], detail: string) => checks.push({ id, status, detail });

  if (input.secret.present && input.secret.non_empty) add("local-secret", "pass", `present at ${input.secret.path} (mode ${input.secret.mode || "?"}, content never read)`);
  else add("local-secret", "blocker", input.secret.present ? `secret file exists but is EMPTY: ${input.secret.path}` : `missing RCON secret file: ${input.secret.path} (expected ~/.openark/secrets/asa-rcon-password; never log its value)`);

  add("local-ssh-key", input.sshKeyPresent ? "pass" : "blocker", input.sshKeyPresent ? "SSH key present for read-only probe" : "SSH key missing; read-only probe to 147.135.6.166 cannot authenticate");

  const missingArtifacts = input.artifacts.filter((a) => !a.present);
  if (missingArtifacts.length === 0) add("local-artifacts", "pass", "ASA Wave 11 + ASE Wave 10 artifacts all built locally");
  else add("local-artifacts", "warning", `not built locally yet (rollout build steps produce them): ${missingArtifacts.map((a) => `${a.label}=${path.basename(a.path)}`).join(", ")}`);

  for (const [id, run] of [["asa-ship-dry-run", input.shipDryRuns.asa], ["ase-ship-dry-run", input.shipDryRuns.ase]] as const) {
    if (!run) add(id, "skip", "not run (offline mode)");
    else if (run.ok) add(id, "pass", `dry-run exit 0: ${run.tail}`);
    else add(id, "warning", `dry-run exit ${run.exitCode}: ${run.tail}`);
  }

  const r = input.remote;
  if (input.offline) {
    add("remote-probe", "skip", "--offline: SSH probe skipped by request");
  } else if (!r) {
    add("remote-probe", "blocker", `read-only SSH probe failed: ${input.remoteError ?? "unknown error"}`);
  } else {
    add("remote-probe", "pass", `reachable: ${r.hostname || "?"} (${r.uptime || "uptime unknown"})`);

    if (r.mem_available_mb === null) add("remote-ram", "warning", "could not parse free RAM from probe");
    else if (r.mem_available_mb < MIN_FREE_RAM_MB) add("remote-ram", "blocker", `only ${r.mem_available_mb} MiB RAM available (< ${MIN_FREE_RAM_MB} MiB floor for ASA+ASE rollout)`);
    else if (r.mem_available_mb < WARN_FREE_RAM_MB) add("remote-ram", "warning", `${r.mem_available_mb} MiB RAM available (tight; >${WARN_FREE_RAM_MB} MiB preferred)`);
    else add("remote-ram", "pass", `${r.mem_available_mb} MiB of ${r.mem_total_mb} MiB RAM available`);

    const disk = r.disk_srv;
    if (!disk) add("remote-disk", "warning", "could not parse /srv disk space from probe");
    else if (disk.avail_gb < MIN_FREE_DISK_GB) add("remote-disk", "blocker", `only ${disk.avail_gb} GiB free on ${disk.mount} (< ${MIN_FREE_DISK_GB} GiB floor)`);
    else if (disk.avail_gb < WARN_FREE_DISK_GB) add("remote-disk", "warning", `${disk.avail_gb} GiB free on ${disk.mount} (tight; >${WARN_FREE_DISK_GB} GiB preferred)`);
    else add("remote-disk", "pass", `${disk.avail_gb} GiB free on ${disk.mount} (${disk.use_pct}% used)`);

    const asaState = r.units[ASA_SERVER_SERVICE] ?? "unknown";
    if (asaState === "active") add("remote-asa-service", "pass", `${ASA_SERVER_SERVICE} is active`);
    else add("remote-asa-service", "blocker", `${ASA_SERVER_SERVICE} is '${asaState}' (expected active before promotion)`);
    const modsyncState = r.units[ASA_MODSYNC_SERVICE] ?? "unknown";
    if (modsyncState === "active") add("remote-modsync-service", "pass", `${ASA_MODSYNC_SERVICE} is active`);
    else add("remote-modsync-service", "warning", `${ASA_MODSYNC_SERVICE} is '${modsyncState}' (modsync expected active on :${MODSYNC_PORT})`);
    const inactiveMaps = ASE_MAP_SERVICES.filter((u) => r.units[u] !== "active");
    if (inactiveMaps.length === 0) add("remote-ase-maps", "pass", `all ${ASE_MAP_SERVICES.length} ASE map units active`);
    else add("remote-ase-maps", "warning", `ASE maps not active: ${inactiveMaps.map((u) => `${u}=${r.units[u] ?? "unknown"}`).join(", ")}`);

    if (r.listeners[GAME_PORT]) add("port-7877", "pass", `:${GAME_PORT} listening (ASA game)`);
    else add("port-7877", asaState === "active" ? "blocker" : "warning", `:${GAME_PORT} not listening while ASA service is '${asaState}'`);
    if (r.listeners[MODSYNC_PORT]) add("port-8790", "pass", `:${MODSYNC_PORT} listening (ASA modsync)`);
    else add("port-8790", modsyncState === "active" ? "warning" : "warning", `:${MODSYNC_PORT} not listening (modsync service '${modsyncState}')`);

    const streamListener = r.listeners[STREAM_PORT];
    const streamActive = r.user_units[STREAM_USER_UNIT] === "active";
    if (streamListener && (/ark-stream/i.test(streamListener) || streamActive)) add("port-8792", "pass", `:${STREAM_PORT} already listening and owned by ark-stream`);
    else if (streamListener) add("port-8792", "blocker", `:${STREAM_PORT} is occupied by another process (collision): ${streamListener.slice(0, 160)}`);
    else if (r.ufw.rules[STREAM_PORT] === "ALLOW") add("port-8792", "warning", `UFW allows :${STREAM_PORT} but nothing listens yet (stream-origin will bind it on Go)`);
    else add("port-8792", "warning", `:${STREAM_PORT} closed as expected pre-rollout; Go step opens UFW 8792/tcp + enables ${STREAM_USER_UNIT} (user unit currently '${r.user_units[STREAM_USER_UNIT] ?? "unknown"}'${streamActive ? ", ACTIVE" : ""})`);

    if (r.ufw.active === true) add("remote-ufw", "pass", `UFW active; rules seen for ${Object.keys(r.ufw.rules).join(", ") || "none of 7877/8790/8792"}`);
    else if (r.ufw.active === false) add("remote-ufw", "warning", "UFW reports inactive (Go step's ufw allow would be a no-op until enabled)");
    else add("remote-ufw", "warning", "could not read UFW status read-only (sudo -n ufw status unavailable)");
  }

  const blockers = checks.filter((c) => c.status === "blocker").map((c) => `${c.id}: ${c.detail}`);
  const warnings = checks.filter((c) => c.status === "warning").map((c) => `${c.id}: ${c.detail}`);
  return { ready_for_go: blockers.length === 0, blockers, warnings, checks, rollout_steps_on_go: rolloutStepsOnGo() };
}

export function writeReportAtomic(outPath: string, report: ReadinessReport): string {
  mkdirSync(path.dirname(path.resolve(outPath)), { recursive: true });
  const tmp = `${outPath}.tmp.${process.pid}`;
  try {
    writeFileSync(tmp, JSON.stringify(report, null, 2) + "\n", "utf8");
    renameSync(tmp, outPath);
  } catch (err) {
    rmSync(tmp, { force: true });
    throw err;
  }
  return outPath;
}

function runQuiet(argv: string[], cwd: string, timeoutMs = 120_000): ShipDryRun {
  const proc = Bun.spawnSync(argv, { cwd, stdout: "pipe", stderr: "pipe", timeout: timeoutMs, env: { ...process.env, ASA_NO_ISSUE_LOG: "1" } });
  const text = new TextDecoder().decode(proc.stdout) + new TextDecoder().decode(proc.stderr);
  const tail = text.split(/\r?\n/).map((l) => l.trim()).filter(Boolean).slice(-3).join(" | ").slice(0, 300);
  return { ok: proc.exitCode === 0, exitCode: proc.exitCode ?? 1, tail };
}

export function probeShipDryRuns(openarkRoot = OPENARK_ROOT): { asa: ShipDryRun; ase: ShipDryRun } {
  return {
    asa: runQuiet(["bun", path.join(openarkRoot, "asa-render", "tools", "ship.ts"), "--dry-run", "--json", "--server"], path.join(openarkRoot, "asa-render")),
    ase: runQuiet(["bun", path.join(openarkRoot, "ark-render", "tools", "vps.ts"), "ship", "--dry-run", "--offline"], openarkRoot),
  };
}

async function probeRemote(opts: RolloutOptions): Promise<RemoteVitals> {
  const target = formatSshTarget(opts.host, opts.sshUser);
  const argv = ["ssh", ...buildSshCommonArgs(opts.sshKey), "-o", "ConnectTimeout=15", target, "--", buildRemoteProbeCommand()];
  const res = await exec(argv, { quiet: true, _noIssueLog: true, signal: AbortSignal.timeout(60_000), ok: [0] });
  return parseRemoteProbe(res.out);
}

if (import.meta.main) {
  main("verify-rollout-readiness", async () => {
    const opts = parseRolloutArgs(process.argv.slice(2));
    const secret = checkSecretPresence(opts.secretPath);
    const sshKeyPresent = existsSync(opts.sshKey);
    const artifacts = localArtifactCandidates();
    const shipDryRuns = opts.offline ? { asa: null, ase: null } : await step("ship dry-runs (local, read-only)", () => probeShipDryRuns());

    let remote: RemoteVitals | null = null;
    let remoteError: string | null = null;
    if (!opts.offline) {
      try {
        remote = await step(`read-only SSH probe ${opts.host}`, () => probeRemote(opts));
      } catch (err) {
        remoteError = err instanceof Error ? err.message.split("\n")[0].slice(0, 300) : String(err);
      }
    }

    const evaluated = evaluateReadiness({ secret, sshKeyPresent, artifacts, shipDryRuns, remote, remoteError, offline: opts.offline });
    const report: ReadinessReport = {
      schema: "openark-rollout-readiness/v1",
      generated_at: new Date().toISOString(),
      host: opts.host,
      offline: opts.offline,
      ready_for_go: evaluated.ready_for_go,
      blockers: evaluated.blockers,
      warnings: evaluated.warnings,
      checks: evaluated.checks,
      local: { secret, ssh_key_present: sshKeyPresent, artifacts, ship_dry_runs: shipDryRuns },
      remote,
      remote_error: remoteError,
      rollout_steps_on_go: evaluated.rollout_steps_on_go,
    };

    if (opts.out) {
      await step(`write readiness report ${opts.out}`, () => writeReportAtomic(opts.out, report));
    }
    const summary = { ready_for_go: report.ready_for_go, blockers: report.blockers, warnings: report.warnings, checks: report.checks };
    if (opts.json || !opts.out) console.log(JSON.stringify(opts.json ? report : summary, null, 2));
    else console.log(`ready_for_go=${report.ready_for_go} blockers=${report.blockers.length} warnings=${report.warnings.length} -> ${opts.out}`);
    for (const b of report.blockers) console.error(`BLOCKER ${b}`);
    for (const w of report.warnings) console.error(`WARN ${w}`);

    if (opts.strict && !report.ready_for_go) {
      throw new Failure(`rollout NOT ready: ${report.blockers.length} blocker(s) (see --out report)`, 1);
    }
  }, { report: true });
}

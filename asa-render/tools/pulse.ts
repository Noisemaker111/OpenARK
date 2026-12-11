// pulse.ts — One-command (<1.5 s) Lead snapshot: git repos, slim ASA Steam install & ACF, latest bench-history, stray ASA/ASE procs, compute status --fast, optional --vps.
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { getOpenIssuesSummary, type OpenIssuesSummary } from "./issues";

export interface RepoStatus {
  name: string;
  path: string;
  exists: boolean;
  branch: string;
  head: string;
  dirtyCount: number;
  error?: string;
}

export interface ManifestStatus {
  path: string;
  exists: boolean;
  stateFlags: string | null;
  stateLabel: string;
  buildId: string | null;
  sizeOnDiskGb: number | null;
  autoUpdateBehavior: string | null;
}

export interface SteamClientStatus {
  dir: string;
  exists: boolean;
  sizeBytes: number;
  sizeGb: number;
  fileCount: number;
  manifest: ManifestStatus;
}

export interface BenchSummary {
  run: string;
  map: string;
  bootMs: number | null;
  peakMb: number | null;
  saveWorldMs: number | null;
  saveWorldMb: number | null;
  steadyCpuS: number | null;
  steadyTicks: number | null;
}

export interface ProcEntry {
  name: string;
  pid: number;
  mem: string;
}

export interface ComputeSummary {
  ok: boolean;
  pcLine: string | null;
  gcpLine: string | null;
  gcpVms: string | null;
  error?: string;
}

export interface VpsSummary {
  ok: boolean;
  summary: string;
  raw?: unknown;
  error?: string;
}

export interface PulseReport {
  timestamp: string;
  elapsedMs: number;
  repos: RepoStatus[];
  steamClient: SteamClientStatus;
  latestBench: BenchSummary | null;
  processes: {
    count: number;
    items: ProcEntry[];
  };
  compute: ComputeSummary;
  issues?: OpenIssuesSummary;
  vps?: VpsSummary;
}

const DEFAULT_ASA_REPO = path.resolve(import.meta.dir, "..");
const DEFAULT_ARK_REPO = path.resolve(DEFAULT_ASA_REPO, "..", "ark-render");
const DEFAULT_STEAM_CLIENT_DIR =
  process.env.ASA_CLIENT_DIR ??
  "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended";
const DEFAULT_STEAM_MANIFEST =
  process.env.ASA_STEAM_MANIFEST ??
  "C:\\Program Files (x86)\\Steam\\steamapps\\appmanifest_2399830.acf";

export function parseAcfManifest(text: string, manifestPath: string): ManifestStatus {
  const getField = (key: string): string | null => {
    const re = new RegExp(`"${key}"\\s+"([^"]*)"`, "i");
    const m = text.match(re);
    return m ? m[1] : null;
  };
  const stateFlags = getField("StateFlags");
  const buildId = getField("buildid");
  const sizeRaw = getField("SizeOnDisk");
  const autoUpdateBehavior = getField("AutoUpdateBehavior");
  const sizeBytes = sizeRaw ? Number(sizeRaw) : NaN;
  const sizeOnDiskGb = Number.isFinite(sizeBytes)
    ? Math.round((sizeBytes / 1024 ** 3) * 100) / 100
    : null;
  const stateLabel =
    stateFlags === "4"
      ? "FullyInstalled"
      : stateFlags === null
        ? "Unknown"
        : `Flags=${stateFlags}`;

  return {
    path: manifestPath,
    exists: true,
    stateFlags,
    stateLabel,
    buildId,
    sizeOnDiskGb,
    autoUpdateBehavior,
  };
}

export function parseBenchHistory(jsonlText: string): BenchSummary | null {
  const rows: Array<{
    run?: string;
    stage?: string;
    ms?: number;
    peak_mb?: number;
    bytes_out?: number;
    cpu_s?: number;
    items?: number;
  }> = [];

  for (const rawLine of jsonlText.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) continue;
    try {
      const obj = JSON.parse(line);
      if (obj && typeof obj.run === "string") {
        rows.push(obj);
      }
    } catch {
      // ignore malformed trailing lines
    }
  }
  if (rows.length === 0) return null;

  const latestRun = rows[rows.length - 1].run!;
  const runRows = rows.filter((r) => r.run === latestRun);
  let map = "unknown";
  let bootMs: number | null = null;
  let peakMb: number | null = null;
  let saveWorldMs: number | null = null;
  let saveWorldMb: number | null = null;
  let steadyCpuS: number | null = null;
  let steadyTicks: number | null = null;

  for (const r of runRows) {
    if (typeof r.peak_mb === "number") {
      peakMb = peakMb === null ? r.peak_mb : Math.max(peakMb, r.peak_mb);
    }
    const stage = r.stage ?? "";
    const colonIdx = stage.indexOf(":");
    const stageKind = colonIdx >= 0 ? stage.slice(colonIdx + 1) : stage;
    if (colonIdx > 0 && map === "unknown") {
      map = stage.slice(0, colonIdx);
    }
    if (stageKind === "boot" && typeof r.ms === "number") {
      bootMs = r.ms;
    } else if (stageKind === "saveworld" && typeof r.ms === "number") {
      saveWorldMs = r.ms;
      if (typeof r.bytes_out === "number" && r.bytes_out > 0) {
        saveWorldMb = Math.round((r.bytes_out / (1024 * 1024)) * 10) / 10;
      }
    } else if (stageKind.startsWith("steady")) {
      if (typeof r.cpu_s === "number") steadyCpuS = r.cpu_s;
      if (typeof r.items === "number") steadyTicks = r.items;
    }
  }

  return {
    run: latestRun,
    map,
    bootMs,
    peakMb,
    saveWorldMs,
    saveWorldMb,
    steadyCpuS,
    steadyTicks,
  };
}

export function parseTasklistCsv(csvText: string): ProcEntry[] {
  const out: ProcEntry[] = [];
  for (const rawLine of csvText.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || !line.startsWith('"')) continue;
    // CSV fields: "Image Name","PID","Session Name","Session#","Mem Usage"
    const cols: string[] = [];
    let cur = "";
    let inQuotes = false;
    for (let i = 0; i < line.length; i++) {
      const ch = line[i];
      if (ch === '"') {
        inQuotes = !inQuotes;
      } else if (ch === "," && !inQuotes) {
        cols.push(cur);
        cur = "";
      } else {
        cur += ch;
      }
    }
    cols.push(cur);
    if (cols.length < 2) continue;
    const name = cols[0];
    if (/^(ArkAscended|ShooterGame)/i.test(name)) {
      const pid = Number.parseInt(cols[1], 10);
      if (Number.isFinite(pid)) {
        out.push({ name, pid, mem: cols[4] ?? "" });
      }
    }
  }
  out.sort((a, b) => a.pid - b.pid);
  return out;
}

export function parseComputeStatus(text: string): ComputeSummary {
  const lines = text.split(/\r?\n/).map((l) => l.trim());
  let pcLine: string | null = null;
  let gcpLine: string | null = null;
  let gcpVms: string | null = null;

  for (let i = 0; i < lines.length; i++) {
    const l = lines[i];
    if (!pcLine && l.startsWith("PC (")) {
      pcLine = l;
    }
    if (!gcpLine && l.startsWith("GCP noisemaker-compute:")) {
      gcpLine = l;
      for (let j = i + 1; j < Math.min(i + 5, lines.length); j++) {
        if (lines[j].startsWith("VMs:")) {
          gcpVms = lines[j];
          break;
        }
      }
    }
  }
  return {
    ok: pcLine !== null || gcpLine !== null,
    pcLine,
    gcpLine,
    gcpVms,
  };
}

async function runCapture(
  argv: string[],
  cwd?: string,
): Promise<{ code: number; stdout: string; stderr: string }> {
  try {
    const proc = Bun.spawn(argv, {
      cwd,
      stdout: "pipe",
      stderr: "pipe",
    });
    const [stdout, stderr, code] = await Promise.all([
      new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
      proc.exited,
    ]);
    return { code, stdout, stderr };
  } catch (e) {
    return {
      code: -1,
      stdout: "",
      stderr: e instanceof Error ? e.message : String(e),
    };
  }
}

export function parseGitPorcelainV2(
  output: string,
  name: string,
  repoPath: string,
): RepoStatus {
  let branch = "?";
  let head = "?";
  let dirtyCount = 0;
  for (const rawLine of output.split(/\r?\n/)) {
    if (!rawLine) continue;
    if (rawLine.startsWith("# branch.oid ")) {
      const oid = rawLine.slice("# branch.oid ".length).trim();
      head = oid === "(initial)" ? "initial" : oid.slice(0, 7);
    } else if (rawLine.startsWith("# branch.head ")) {
      branch = rawLine.slice("# branch.head ".length).trim();
    } else if (!rawLine.startsWith("# ")) {
      dirtyCount++;
    }
  }
  return { name, path: repoPath, exists: true, branch, head, dirtyCount };
}

async function getRepoStatus(name: string, repoPath: string): Promise<RepoStatus> {
  if (!existsSync(repoPath)) {
    return { name, path: repoPath, exists: false, branch: "-", head: "-", dirtyCount: 0 };
  }
  const statusRes = await runCapture(["git", "status", "--porcelain=v2", "--branch"], repoPath);
  if (statusRes.code !== 0) {
    return {
      name,
      path: repoPath,
      exists: true,
      branch: "?",
      head: "?",
      dirtyCount: 0,
      error: statusRes.stderr.trim() || `git exit ${statusRes.code}`,
    };
  }
  return parseGitPorcelainV2(statusRes.stdout, name, repoPath);
}

function scanSteamClient(dir: string, manifestPath: string): SteamClientStatus {
  let sizeBytes = 0;
  let fileCount = 0;
  const exists = existsSync(dir);
  if (exists) {
    const stack = [dir];
    while (stack.length > 0) {
      const cur = stack.pop()!;
      let entries;
      try {
        entries = readdirSync(cur, { withFileTypes: true });
      } catch {
        continue;
      }
      for (const ent of entries) {
        const full = path.join(cur, ent.name);
        if (ent.isDirectory()) {
          stack.push(full);
        } else if (ent.isFile()) {
          try {
            sizeBytes += statSync(full).size;
            fileCount++;
          } catch {
            // ignore vanished file
          }
        }
      }
    }
  }

  let manifest: ManifestStatus;
  if (existsSync(manifestPath)) {
    try {
      manifest = parseAcfManifest(readFileSync(manifestPath, "utf8"), manifestPath);
    } catch {
      manifest = {
        path: manifestPath,
        exists: true,
        stateFlags: null,
        stateLabel: "Unreadable",
        buildId: null,
        sizeOnDiskGb: null,
        autoUpdateBehavior: null,
      };
    }
  } else {
    manifest = {
      path: manifestPath,
      exists: false,
      stateFlags: null,
      stateLabel: "Missing",
      buildId: null,
      sizeOnDiskGb: null,
      autoUpdateBehavior: null,
    };
  }

  return {
    dir,
    exists,
    sizeBytes,
    sizeGb: Math.round((sizeBytes / 1024 ** 3) * 100) / 100,
    fileCount,
    manifest,
  };
}

function readLatestBench(repoPath: string): BenchSummary | null {
  const histPath = path.join(repoPath, "bench-history.jsonl");
  if (!existsSync(histPath)) return null;
  try {
    return parseBenchHistory(readFileSync(histPath, "utf8"));
  } catch {
    return null;
  }
}

async function listStrayProcesses(): Promise<ProcEntry[]> {
  if (process.platform !== "win32") return [];
  const res = await runCapture(["tasklist", "/FO", "CSV", "/NH"]);
  if (res.code !== 0) return [];
  return parseTasklistCsv(res.stdout);
}

async function queryComputeFast(): Promise<ComputeSummary> {
  const computeExe = Bun.which("compute") ?? "compute";
  const res = await runCapture([computeExe, "status", "--fast"]);
  if (res.code !== 0 && !res.stdout) {
    return {
      ok: false,
      pcLine: null,
      gcpLine: null,
      gcpVms: null,
      error: res.stderr.trim() || `compute exit ${res.code}`,
    };
  }
  return parseComputeStatus(res.stdout);
}

async function queryVpsStatus(): Promise<VpsSummary> {
  const watchRun = Bun.which("watch-run.exe") ?? Bun.which("watch-run");
  const argv = watchRun
    ? [watchRun, "ssh", "ark", "ark status --json"]
    : ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5", "ark", "ark status --json"];
  const res = await runCapture(argv);
  if (res.code !== 0) {
    return {
      ok: false,
      summary: `ssh game-server failed (exit ${res.code})`,
      error: res.stderr.trim() || res.stdout.trim(),
    };
  }
  const text = res.stdout.trim();
  try {
    const parsed = JSON.parse(text);
    const maps = Array.isArray(parsed?.maps) ? parsed.maps : null;
    if (maps) {
      const up = maps.filter((m: { state?: string; active?: boolean }) => m.active || m.state === "running").length;
      const players = maps.reduce(
        (acc: number, m: { players?: number }) => acc + (typeof m.players === "number" ? m.players : 0),
        0,
      );
      return {
        ok: true,
        summary: `${up}/${maps.length} maps up, ${players} players`,
        raw: parsed,
      };
    }
    return { ok: true, summary: text.slice(0, 140), raw: parsed };
  } catch {
    return { ok: true, summary: text.split(/\r?\n/)[0]?.slice(0, 140) || "ok" };
  }
}

export function formatPlainReport(r: PulseReport): string {
  const lines: string[] = [];
  lines.push(`=== ARK LEAD PULSE (${r.elapsedMs} ms) ===`);

  const repoParts = r.repos.map((rp) => {
    if (!rp.exists) return `${rp.name}: missing`;
    const dirty = rp.dirtyCount === 0 ? "clean" : `${rp.dirtyCount} dirty`;
    return `${rp.name} ${rp.branch}@${rp.head} (${dirty})`;
  });
  lines.push(`Repos   : ${repoParts.join(" | ")}`);

  const sc = r.steamClient;
  const mf = sc.manifest;
  const mfStr = mf.exists
    ? `acf=${mf.stateLabel} build=${mf.buildId ?? "?"} disk=${mf.sizeOnDiskGb ?? "?"}GB autoUpd=${mf.autoUpdateBehavior ?? "?"}`
    : "acf=MISSING";
  lines.push(
    `Client  : ${sc.exists ? `${sc.sizeGb.toFixed(2)} GB (${sc.fileCount} files)` : "MISSING"} | ${mfStr}`,
  );

  if (r.latestBench) {
    const b = r.latestBench;
    const boot = b.bootMs !== null ? `boot=${b.bootMs}ms` : "boot=?";
    const peak = b.peakMb !== null ? `peak=${b.peakMb}MB` : "peak=?";
    const sw = b.saveWorldMs !== null ? `save=${b.saveWorldMs}ms` : "save=?";
    lines.push(`Bench   : ${b.map} (${b.run}) | ${boot} ${peak} ${sw}`);
  } else {
    lines.push("Bench   : no bench-history.jsonl entries");
  }

  if (r.processes.count === 0) {
    lines.push("Procs   : 0 stray (ArkAscended*/ShooterGame*)");
  } else {
    const pList = r.processes.items.map((p) => `${p.name}:${p.pid}`).join(", ");
    lines.push(`Procs   : ${r.processes.count} running [${pList}]`);
  }

  if (r.compute.ok) {
    if (r.compute.pcLine) lines.push(`Compute : ${r.compute.pcLine}`);
    if (r.compute.gcpLine) {
      const vmSuffix = r.compute.gcpVms ? ` | ${r.compute.gcpVms}` : "";
      lines.push(`GCP     : ${r.compute.gcpLine.replace(/^GCP\s+/, "")}${vmSuffix}`);
    }
  } else {
    lines.push(`Compute : unavailable (${r.compute.error ?? "no output"})`);
  }

  if (r.issues) {
    if (r.issues.openCount === 0) {
      lines.push("Issues  : 0 open");
    } else {
      const ids = r.issues.topOpenIds.join(", ");
      const more = r.issues.openCount > r.issues.topOpenIds.length ? ", ..." : "";
      lines.push(`Issues  : ${r.issues.openCount} open [${ids}${more}] -> bun tools/issues.ts list`);
    }
  }

  if (r.vps) {
    lines.push(`VPS     : ${r.vps.ok ? r.vps.summary : `ERR ${r.vps.summary}`}`);
  }

  return lines.join("\n");
}

function parseCliArgs(args: string[]) {
  let json = false;
  let vps = false;
  for (const a of args) {
    if (a === "--json") json = true;
    else if (a === "--vps") vps = true;
    else if (a === "--help" || a === "-h") {
      console.log("Usage: bun tools/pulse.ts [--json] [--vps]");
      process.exit(0);
    }
  }
  return { json, vps };
}

export async function collectPulse(opts: { includeVps?: boolean } = {}): Promise<PulseReport> {
  const t0 = performance.now();
  const steamClient = scanSteamClient(DEFAULT_STEAM_CLIENT_DIR, DEFAULT_STEAM_MANIFEST);
  const latestBench = readLatestBench(DEFAULT_ASA_REPO);
  const issues = getOpenIssuesSummary();

  const [asaRepo, arkRepo, procs, compute, vps] = await Promise.all([
    getRepoStatus("asa-render", DEFAULT_ASA_REPO),
    getRepoStatus("ark-render", DEFAULT_ARK_REPO),
    listStrayProcesses(),
    queryComputeFast(),
    opts.includeVps ? queryVpsStatus() : Promise.resolve(undefined),
  ]);

  const elapsedMs = Math.round(performance.now() - t0);
  const report: PulseReport = {
    timestamp: new Date().toISOString(),
    elapsedMs,
    repos: [asaRepo, arkRepo],
    steamClient,
    latestBench,
    processes: {
      count: procs.length,
      items: procs,
    },
    compute,
    issues,
  };
  if (vps !== undefined) {
    report.vps = vps;
  }
  return report;
}

if (import.meta.main) {
  const cfg = parseCliArgs(process.argv.slice(2));
  const report = await collectPulse({ includeVps: cfg.vps });
  if (cfg.json) {
    console.log(JSON.stringify(report, null, 2));
  } else {
    console.log(formatPlainReport(report));
  }
}

// Shared ARK_DIR, VPS host, canonical stage testmap naming, worktree-safe pdbscan resolution, and vps.ts info snapshot.
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join, resolve } from "node:path";
import { type CpuPriorityProbe, formatCpuPriorityLine, loadCpuPolicy, probeCpuPriority } from "../vps/cpu-priority.ts";
import { type DiskSnapshot, DISK_STATUS_SCRIPT, formatDiskLine, parseDiskSnapshot } from "../vps/disk.ts";
import { ARK_BIN, muxHealthy, readMuxState, REPO, shQuote, sharedTargetDir, SSH_HOST, sshRun, TARGET_DIR } from "./ssh.ts";
export { TARGET_DIR };

export const WINCLIENT = "/srv/ark/winclient";
export const WINCLIENT_TS = `${WINCLIENT}/winclient.ts`;
export const STAGING_ARKFIX_SO = "/srv/ark/gate/staging/libarkfix.so";
export const DEFAULT_ARK_DIR = "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK";
/** The live game host's public name: resolveVpsIp() falls back to it when neither ARK_VPS_IP nor the ssh alias names an address. */
export const GAME_HOSTNAME = "play.ark.noisemakerjon.com";

export const WINDOWS_ONLY_TESTS = [
  "ark-panel::pack::tests::generated_powershell_*",
  "ark-render",
  "arkpdb",
  "dxbc",
] as const;

/** Tiny Install's own ARK folder (streams Steam content; never the Steam install). */
export const TINY_ARK_DIR = "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK (Stream)";

/**
 * The first ARK folder that holds cooked game content (`ShooterGame/Content/PrimalEarth`).
 * resolveArkDir prefers the folder with the PDB, which on a Tiny-only PC is the PDB-only dev copy
 * under ~/.openark with no Content: asset tools that took it exported nothing (Dec 20).
 */
export function firstContentArkDir(candidates: (string | undefined)[], has: (p: string) => boolean = existsSync): string | null {
  return candidates.find((c) => c && has(join(c, "ShooterGame", "Content", "PrimalEarth"))) ?? null;
}

export function contentArkCandidates(): (string | undefined)[] {
  return [process.env.ARK_DIR, DEFAULT_ARK_DIR, "D:\\SteamLibrary\\steamapps\\common\\ARK", TINY_ARK_DIR, `${process.env.USERPROFILE ?? ""}\\.openark\\ase-dev\\ARK`];
}

export function resolveArkDir(): string {
  const candidates = [
    process.env.ARK_DIR,
    DEFAULT_ARK_DIR,
    "D:\\SteamLibrary\\steamapps\\common\\ARK",
    // Tiny-only PCs: dev copy of ShooterGame.pdb/.exe fetched from Steam's CDN (steam-content example fetch_files).
    `${process.env.USERPROFILE ?? ""}\\.openark\\ase-dev\\ARK`,
  ];
  // Prefer a folder that actually has the PDB (an uninstalled game can leave an empty ARK folder behind).
  for (const c of candidates) {
    if (c && existsSync(`${c}\\ShooterGame\\Binaries\\Win64\\ShooterGame.pdb`)) return c;
  }
  for (const c of candidates) {
    if (c && existsSync(c)) return c;
  }
  return process.env.ARK_DIR || DEFAULT_ARK_DIR;
}

export function arkWin64Dir(arkDir = resolveArkDir()): string {
  return join(arkDir, "ShooterGame", "Binaries", "Win64");
}

const vpsIpCache = new Map<string, string>();
export function resolveVpsIp(sshHost = SSH_HOST): string {
  if (process.env.ARK_VPS_IP) return process.env.ARK_VPS_IP;
  const hit = vpsIpCache.get(sshHost);
  if (hit) return hit;
  const res = spawnSync("ssh", ["-G", sshHost], { encoding: "utf8" });
  const line = (res.stdout || "").split(/\r?\n/).find((l) => l.startsWith("hostname "));
  const ip = line ? line.slice("hostname ".length).trim() : GAME_HOSTNAME;
  const finalIp = ip || GAME_HOSTNAME;
  vpsIpCache.set(sshHost, finalIp);
  return finalIp;
}

/** The address `ssh -G` connects to for `host` (the host itself when no alias names one). */
export function sshHostname(host: string): string {
  const res = spawnSync("ssh", ["-G", host], { encoding: "utf8" });
  const line = (res.stdout || "").split(/\r?\n/).find((l) => l.startsWith("hostname "));
  return (line ? line.slice("hostname ".length).trim() : "") || host;
}

/** Public names of the live game host. */
export const GAME_HOST_NAMES: readonly string[] = [GAME_HOSTNAME, "gameservers.noisemakerjon.com"];

/**
 * The live game host's ssh aliases. Fixed names, never `ARK_SSH_HOST`: a parity run's build child sets that to its own
 * test host, and the live host must stay the live host there too.
 */
export const LIVE_HOST_ALIASES: readonly string[] = ["ark", "vps"];

const hostnameCache = new Map<string, string>();
/** `sshHostname`, once per name per process: one live-host check asks for five names. */
export function cachedSshHostname(host: string): string {
  let hit = hostnameCache.get(host);
  if (hit === undefined) hostnameCache.set(host, (hit = sshHostname(host)));
  return hit;
}

/**
 * True when `host` (`[user@]name[:port]`) is the live game host, which runs Jon's live maps: one of its aliases or public
 * names, or any alias or address that resolves where one of them does. No test work or cleanup goes there: parity,
 * coverage and in-game probes refuse it (`refuseLiveHost`). `resolve` is `ssh -G`'s hostname (injected by tests).
 */
export function isLiveHost(host: string, resolve: (h: string) => string = cachedSshHostname): boolean {
  const bare = (host.includes("@") ? host.slice(host.lastIndexOf("@") + 1) : host).split(":")[0]!.trim().toLowerCase();
  if (!bare) return false;
  const names = [...LIVE_HOST_ALIASES, ...GAME_HOST_NAMES];
  if (names.includes(bare)) return true;
  const at = resolve(bare).toLowerCase();
  return names.some((n) => resolve(n).toLowerCase() === at);
}

/** `host`, or a throw when it is the live game host: `what` names the work refused ("a parity run"). */
export function refuseLiveHost(host: string, what: string, resolve: (h: string) => string = cachedSshHostname): string {
  if (isLiveHost(host, resolve)) {
    throw new Error(`refusing ${what} on ${host}: it is the live game host (${resolve(host)}), which runs the live maps; test work never goes there. Use the off-box test host (~/.openark/hosts.json offbox / ingame)`);
  }
  return host;
}

/** True when `host` (`[user@]name[:port]`) is the live game host: one of its public names, or any ssh alias or address that resolves to it. */
export function isLiveGameHost(host: string): boolean {
  const bare = (host.includes("@") ? host.slice(host.lastIndexOf("@") + 1) : host).split(":")[0]!.trim().toLowerCase();
  if (!bare) return false;
  if (GAME_HOST_NAMES.includes(bare)) return true;
  return sshHostname(bare).toLowerCase() === sshHostname(resolveVpsIp()).toLowerCase();
}

/** Canonical staging testmap name for a cluster map (`Valguero_P` -> `stage-valguerop`). */
export function stageTestmapName(mapArg: string): string {
  return `stage-${mapArg.toLowerCase().replace(/[^a-z0-9]/g, "")}`;
}

/** Resolves the main repository checkout from either the main checkout or any git worktree. */
export function mainCheckout(repoDir = REPO): string {
  const r = spawnSync("git", ["-C", repoDir, "rev-parse", "--path-format=absolute", "--git-common-dir", "--show-prefix"], {
    encoding: "utf8",
  });
  const [common, prefix = ""] = r.status === 0 ? r.stdout.trimEnd().split(/\r?\n/) : [];
  return common ? resolve(common, "..", prefix) : repoDir;
}

export interface PdbscanLocation {
  path: string;
  exists: boolean;
  fromMainCheckout: boolean;
}

/**
 * Resolves `pdbscan.exe` from any git worktree: prefers the current checkout's build,
 * then falls back to the main checkout's shared `<repo>/target/release/pdbscan.exe` via `--git-common-dir`.
 */
export function resolvePdbscanPath(repoDir = REPO, mainDir = mainCheckout(repoDir)): PdbscanLocation {
  const binName = process.platform === "win32" ? "pdbscan.exe" : "pdbscan";
  const local = join(sharedTargetDir(repoDir), "release", binName);
  if (existsSync(local)) return { path: local, exists: true, fromMainCheckout: false };
  const main = join(sharedTargetDir(mainDir), "release", binName);
  if (existsSync(main)) return { path: main, exists: true, fromMainCheckout: resolve(mainDir) !== resolve(repoDir) };
  return { path: main, exists: false, fromMainCheckout: resolve(mainDir) !== resolve(repoDir) };
}

export interface LiveMapInfo {
  map: string;
  active: boolean;
  pid: number | null;
  arkfix: {
    sha256?: string;
    gen?: number;
    ok?: boolean;
    hot_swap?: boolean;
    hot_swapped?: boolean;
    error?: string;
  } | null;
  livemods: {
    sha256?: string;
    gen?: number;
    ok?: boolean;
  } | null;
  pending_change: boolean;
  last_rollback: boolean;
}

export interface WarmClientInfo {
  testmap: string;
  unit: string;
  serving: boolean;
  in_body: boolean;
  map: string | null;
  age_s: number | null;
}

export interface VpsRemoteInfo {
  host: string;
  mem_available_mb: number | null;
  mem_total_mb: number | null;
  swap_used_mb: number | null;
  wine_installed_maps: string[];
  missing_cluster_maps: string[];
  live_maps: LiveMapInfo[];
  warm_clients: WarmClientInfo[];
  payload: {
    version: number | null;
    sha256: string | null;
    note: string | null;
    size: number | null;
  } | null;
  tools: Record<string, string | null>;
}

export interface VpsInfoSnapshot {
  elapsed_ms: number;
  vps: VpsRemoteInfo | null;
  /** Live cgroup weights and the slice of every ShooterGameServer (`vps.ts cpu-priority status`). */
  cpu_priority: CpuPriorityProbe | null;
  /** VPS `/` free space and `/srv/ark/dev-build-wt-*` footprint (`vps/disk.ts`); null offline/failed. */
  disk: DiskSnapshot | null;
  local: {
    repo: string;
    main_checkout: string;
    ark_dir: string;
    ark_dir_exists: boolean;
    d3d11_installed: boolean;
    ssh_mux_alive: boolean;
    pdbscan: PdbscanLocation;
    windows_only_tests: readonly string[];
  };
}

/** Parses `ark env --json` output into `VpsRemoteInfo`, tolerating older binaries that omit newer fields. */
export function parseVpsEnvJson(raw: string, fallbackHost: string): VpsRemoteInfo | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const p = JSON.parse(trimmed) as Partial<VpsRemoteInfo>;
    return {
      host: p.host || fallbackHost,
      mem_available_mb: p.mem_available_mb ?? null,
      mem_total_mb: p.mem_total_mb ?? null,
      swap_used_mb: p.swap_used_mb ?? null,
      wine_installed_maps: Array.isArray(p.wine_installed_maps) ? p.wine_installed_maps : [],
      missing_cluster_maps: Array.isArray(p.missing_cluster_maps) ? p.missing_cluster_maps : [],
      live_maps: Array.isArray(p.live_maps) ? p.live_maps : [],
      warm_clients: Array.isArray(p.warm_clients) ? p.warm_clients : [],
      payload: p.payload ?? null,
      tools: p.tools && typeof p.tools === "object" ? p.tools : {},
    };
  } catch {
    return null;
  }
}

/** Minimal fallback used only when the deployed `/srv/ark/bin/ark` predates `ark env --json`. */
const BUN_VPS_INFO_FALLBACK = `
const fs = require("node:fs");
const mem = {};
try {
  for (const l of fs.readFileSync("/proc/meminfo", "utf8").split("\\n")) {
    const p = l.trim().split(/\\s+/);
    if (p.length >= 2) mem[p[0].replace(/:$/, "")] = Math.floor(Number(p[1]) / 1024);
  }
} catch {}
const rj = (p) => { try { return JSON.parse(fs.readFileSync(p, "utf8")); } catch { return null; } };
const pl = rj("/srv/ark/client/payload-latest.json");
const tools = {
  bun: Bun.which("bun"),
  cargo: Bun.which("cargo"),
  watch_run: Bun.which("watch-run"),
  ark: Bun.which("ark") || (fs.existsSync("/srv/ark/bin/ark") ? "/srv/ark/bin/ark" : null),
  jq: Bun.which("jq"),
  wine: fs.existsSync("/srv/ark/winclient/wine/bin/wine") ? "/srv/ark/winclient/wine/bin/wine" : Bun.which("wine"),
};
console.log(JSON.stringify({
  mem_available_mb: mem.MemAvailable ?? null,
  mem_total_mb: mem.MemTotal ?? null,
  swap_used_mb: mem.SwapTotal != null && mem.SwapFree != null ? mem.SwapTotal - mem.SwapFree : null,
  payload: pl ? { version: pl.version ?? null, sha256: (pl.sha256 || "").slice(0, 12) || null, note: pl.note ?? null, size: pl.size ?? null } : null,
  tools,
}));
`.trim();

export async function collectVpsInfo(opts?: { offline?: boolean }): Promise<VpsInfoSnapshot> {
  const t0 = performance.now();
  const mainDir = mainCheckout(REPO);
  const arkDir = resolveArkDir();
  const pdbscan = resolvePdbscanPath(REPO, mainDir);
  const muxState = readMuxState();
  const muxOk = muxState ? await muxHealthy(muxState) : false;

  let vps: VpsRemoteInfo | null = null;
  let cpuPriority: CpuPriorityProbe | null = null;
  let disk: DiskSnapshot | null = null;
  if (!opts?.offline) {
    const [r, cpu, dk] = await Promise.all([
      sshRun(`${shQuote(ARK_BIN)} env --json`, { capture: true }),
      probeCpuPriority(),
      sshRun(`bash -c ${shQuote(DISK_STATUS_SCRIPT)}`, { capture: true }),
    ]);
    cpuPriority = cpu;
    if (dk.status === 0) disk = parseDiskSnapshot(String(dk.stdout));
    if (r.status === 0) {
      vps = parseVpsEnvJson(String(r.stdout), resolveVpsIp());
    } else {
      const fb = await sshRun(`bun -e ${shQuote(BUN_VPS_INFO_FALLBACK)}`, { capture: true });
      if (fb.status === 0) vps = parseVpsEnvJson(String(fb.stdout), resolveVpsIp());
    }
  }

  return {
    elapsed_ms: Math.round(performance.now() - t0),
    vps,
    cpu_priority: cpuPriority,
    disk,
    local: {
      repo: REPO,
      main_checkout: mainDir,
      ark_dir: arkDir,
      ark_dir_exists: existsSync(arkDir),
      d3d11_installed: existsSync(join(arkWin64Dir(arkDir), "d3d11.dll")),
      ssh_mux_alive: muxOk || Boolean(vps),
      pdbscan,
      windows_only_tests: WINDOWS_ONLY_TESTS,
    },
  };
}

export function formatVpsInfo(info: VpsInfoSnapshot): string {
  const lines: string[] = [];
  if (info.vps) {
    const v = info.vps;
    const ram =
      v.mem_available_mb !== null && v.mem_total_mb !== null
        ? `${(v.mem_available_mb / 1024).toFixed(1)} / ${(v.mem_total_mb / 1024).toFixed(1)} GiB free` +
          (v.swap_used_mb ? ` (swap ${v.swap_used_mb} MiB)` : "")
        : "unknown";
    lines.push(`VPS (${v.host}, ${info.elapsed_ms} ms): RAM ${ram}`);
    if (info.disk) lines.push(`  ${formatDiskLine(info.disk)}`);
    if (info.cpu_priority) lines.push(formatCpuPriorityLine(info.cpu_priority, loadCpuPolicy()));
    lines.push(
      `  Wine maps: ${v.wine_installed_maps.join(", ") || "(none)"}` +
        (v.missing_cluster_maps.length ? `  [missing live: ${v.missing_cluster_maps.join(", ")}]` : ""),
    );
    if (v.payload) {
      lines.push(
        `  Payload:   v${v.payload.version ?? "?"} (${v.payload.sha256 ?? "?"}${v.payload.note ? ` — ${v.payload.note}` : ""})`,
      );
    }
    if (v.live_maps.length) {
      lines.push("  Live maps:");
      for (const m of v.live_maps) {
        const state = m.active ? `up(pid=${m.pid})` : "down";
        const af = m.arkfix
          ? `arkfix=${m.arkfix.sha256 || "?"} g${m.arkfix.gen ?? "?"}${m.arkfix.ok === false ? " FAIL" : m.arkfix.hot_swapped ? " hot" : m.arkfix.hot_swap ? " swap-ready" : ""}`
          : "arkfix=none";
        const lm = m.livemods
          ? `livemods=${m.livemods.sha256 || "?"} g${m.livemods.gen ?? "?"}${m.livemods.ok === false ? " FAIL" : ""}`
          : "livemods=none";
        const flags = [m.pending_change ? "pending" : "", m.last_rollback ? "rollback" : ""].filter(Boolean).join(",");
        lines.push(`    ${m.map.padEnd(14)} ${state.padEnd(15)} ${af.padEnd(32)} ${lm}${flags ? ` [${flags}]` : ""}`);
      }
    }
    if (v.warm_clients.length) {
      const ws = v.warm_clients
        .map((w) => `${w.testmap}(${w.serving && w.in_body ? `ready ${w.map ?? ""}` : `stale age=${w.age_s ?? "?"}s`})`)
        .join(", ");
      lines.push(`  Warm:      ${ws}`);
    }
  } else {
    lines.push(`VPS: offline (${info.elapsed_ms} ms)`);
  }
  const l = info.local;
  lines.push(
    `Local: pdbscan=${l.pdbscan.exists ? l.pdbscan.path : `MISSING (${l.pdbscan.path})`}` +
      (l.pdbscan.fromMainCheckout ? " (via main checkout)" : ""),
  );
  lines.push(
    `  ARK_DIR=${l.ark_dir} (${l.ark_dir_exists ? "ok" : "missing"}, d3d11=${l.d3d11_installed ? "INSTALLED" : "clean"}) mux=${l.ssh_mux_alive ? "warm" : "cold"}`,
  );
  lines.push(`  Windows-only tests (skipped by vps.ts test): ${l.windows_only_tests.join(", ")}`);
  return lines.join("\n");
}

export async function cmdInfo(args: string[]) {
  const asJson = args.includes("--json");
  const offline = args.includes("--offline");
  const info = await collectVpsInfo({ offline });
  console.log(asJson ? JSON.stringify(info, null, 2) : formatVpsInfo(info));
}

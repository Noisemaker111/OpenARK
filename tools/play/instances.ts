#!/usr/bin/env bun
// instances.ts — `openark ps`: show every rig slot (`rig-1`, `rig-2`, `rig-3`) with its lease owner,
// branch, age, expiry and staged build pair, every running ARK on this PC (jon|rig|bench),
// and every VPS testmap with its owner, age and expiry.
import { existsSync } from "node:fs";
import { join } from "node:path";
import * as rig from "../accept/rig.ts";
import {
  defaultRigHome,
  detectRigSlot,
  formatDuration,
  isPidAlive,
  isRigExe,
  listSlotLeases,
  listTestmapLeases,
  slotPaths,
  testmapLeaseState,
  type BuildStamp,
  type LeaseStateKind,
  type RigSlotName,
} from "../accept/lease.ts";

export type Owner = "jon" | "rig" | "bench";

export interface ProcRow {
  pid: number;
  exe: string;
  owner: Owner;
  slot: RigSlotName | null;
  install: string;
  startTime: string | null;
  uptimeS: number | null;
}

export interface PsSlot {
  kind: "slot";
  slot: RigSlotName;
  state: LeaseStateKind;
  ready: boolean;
  owner: string | null;
  branch: string | null;
  pid: number | null;
  arkPid: number | null;
  since: string | null;
  expires: string | null;
  ageS: number | null;
  expiresInS: number | null;
  build: BuildStamp | null;
}

export interface PsInstance {
  kind: "client";
  owner: Owner;
  slot: RigSlotName | null;
  leaseOwner: string | null;
  leaseBranch: string | null;
  leaseExpires: string | null;
  pid: number;
  install: string;
  uptimeS: number | null;
  startedAt: string | null;
  presence: string | null;
}

export interface PsTestmap {
  kind: "testmap";
  owner: string;
  branch: string | null;
  name: string;
  map: string;
  state: string;
  gamePort: number;
  queryPort: number;
  since: string | null;
  expires: string | null;
  ageS: number | null;
  expiresInS: number | null;
  pid: number | null;
}

export type PsRow = PsSlot | PsInstance | PsTestmap;

export interface PsSnapshot {
  slots: PsSlot[];
  clients: PsInstance[];
  testmaps: PsTestmap[];
  instances: PsRow[];
}

const PS_HELP = `openark ps [--json] [--no-vps]
  List rig slots (rig-1, rig-2, rig-3) with lease owner, branch, age, expiry and build pair,
  running ARK client processes (jon|rig|bench), and VPS testmaps with owner, age and expiry.`;

/** Owner of one ARK by its exe path: a rig copy, a bench copy, or Jon's install. */
export function classifyOwner(exePath: string, home: string = defaultRigHome()): Owner {
  if (isRigExe(exePath, home)) return "rig";
  const p = exePath.toLowerCase().replace(/\//g, "\\");
  if (p.includes("\\openark-bench\\") || p.includes("\\bench\\")) return "bench";
  return "jon";
}

/** Install label for an exe path (rig-1 / rig-2 / rig-3 / tiny / steam / path). */
export function installLabel(exePath: string, home: string = defaultRigHome()): string {
  const slot = detectRigSlot(exePath, home);
  if (slot) return slot;
  const p = exePath.toLowerCase().replace(/\//g, "\\");
  if (p.includes("ark (stream)")) return "tiny";
  if (p.includes("steamapps")) return "steam";
  return exePath;
}

/** All running ShooterGame processes on this PC (pid + exe path). */
export function listArkProcesses(home: string = defaultRigHome()): ProcRow[] {
  let out = "";
  try {
    out = rig.sh(
      [
        "powershell",
        "-NoProfile",
        "-Command",
        "Get-Process ShooterGame -ErrorAction SilentlyContinue | ForEach-Object { try { \"$($_.Id)|$($_.Path)|$($_.StartTime.ToUniversalTime().ToString('o'))\" } catch {} }",
      ],
      { ok: [0, 1] },
    );
  } catch {
    return [];
  }
  const now = Date.now();
  return out
    .split(/\r?\n/)
    .filter(Boolean)
    .map((l) => {
      const [pidS, exe, start] = l.split("|") as [string, string, string?];
      const pid = Number(pidS);
      const startedAt = start ? new Date(start).getTime() : NaN;
      return {
        pid,
        exe: exe ?? "",
        owner: classifyOwner(exe ?? "", home),
        slot: detectRigSlot(exe ?? "", home),
        install: installLabel(exe ?? "", home),
        startTime: start ?? null,
        uptimeS: Number.isFinite(startedAt) ? Math.max(0, Math.floor((now - startedAt) / 1000)) : null,
      };
    });
}

/** `presence ark --exclude-path openark-accept` stdout (the only "is Jon playing" signal). */
export function presenceLine(): string {
  try {
    const r = Bun.spawnSync(["presence", "ark", "--exclude-path", "openark-accept"], { stdout: "pipe", stderr: "pipe" });
    return r.stdout.toString().split(/\r?\n/)[0]?.trim() ?? "";
  } catch {
    return "";
  }
}

export const presenceMayClose = (line: string): boolean => /may-close=(yes|true)/.test(line);
export const presenceActive = (line: string): boolean => line.includes("active");

/** Build slot rows (every `RIG_SLOTS` entry) combining on-disk leases and running slot processes. */
export function collectSlotRows(
  home: string = defaultRigHome(),
  procs: ProcRow[] = [],
  nowMs: number = Date.now(),
  alive: (pid: number) => boolean = isPidAlive,
): PsSlot[] {
  return listSlotLeases(home, nowMs, alive).map((info) => {
    const sp = slotPaths(info.slot, home);
    const arkProc = procs.find((p) => p.slot === info.slot);
    return {
      kind: "slot",
      slot: info.slot,
      state: info.state,
      ready: existsSync(join(sp.win64, "ShooterGame.exe")),
      owner: info.record?.owner ?? null,
      branch: info.record?.branch ?? null,
      pid: info.record?.pid ?? null,
      arkPid: arkProc?.pid ?? null,
      since: info.record?.since ?? null,
      expires: info.record?.expires ?? null,
      ageS: info.ageS,
      expiresInS: info.expiresInS,
      build: info.record?.build ?? null,
    };
  });
}

/** Every testmap on the VPS (with host + local lease owner, age and expiry), or local leases if `--no-vps`/offline. */
export function listTestmaps(
  home: string = defaultRigHome(),
  opts: { skipVps?: boolean; nowMs?: number } = {},
): PsTestmap[] {
  const nowMs = opts.nowMs ?? Date.now();
  const local = listTestmapLeases(home);
  const rows: PsTestmap[] = [];
  const seen = new Set<string>();

  if (!opts.skipVps) {
    try {
      const r = Bun.spawnSync(["bun", join(rig.root, "tools", "openark.ts"), "vps", "testmap", "list", "--json"], {
        cwd: rig.root,
        stdout: "pipe",
        stderr: "pipe",
      });
      if (r.exitCode === 0) {
        const parsed = JSON.parse(r.stdout.toString()) as {
          rows?: {
            name: string;
            state: string;
            owner: string;
            branch?: string | null;
            map: string;
            gamePort: number;
            queryPort: number;
            since?: string | null;
            expires?: string | null;
            ageS?: number | null;
            expiresInS?: number | null;
            pid?: number | null;
          }[];
        };
        for (const t of parsed.rows ?? []) {
          seen.add(t.name);
          rows.push({
            kind: "testmap",
            name: t.name,
            state: t.state,
            owner: t.owner,
            branch: t.branch ?? null,
            map: t.map,
            gamePort: t.gamePort,
            queryPort: t.queryPort,
            since: t.since ?? null,
            expires: t.expires ?? null,
            ageS: t.ageS ?? null,
            expiresInS: t.expiresInS ?? null,
            pid: t.pid ?? null,
          });
        }
      }
    } catch {}
  }

  for (const l of local) {
    if (seen.has(l.name)) continue;
    const st = testmapLeaseState(l, nowMs);
    const sinceMs = Date.parse(l.since);
    const expMs = Date.parse(l.expires);
    rows.push({
      kind: "testmap",
      name: l.name,
      state: opts.skipVps ? `local(${st})` : `unverified(${st})`,
      owner: l.owner,
      branch: l.branch,
      map: l.map ?? "-",
      gamePort: 0,
      queryPort: 0,
      since: l.since,
      expires: l.expires,
      ageS: Number.isFinite(sinceMs) ? Math.max(0, Math.floor((nowMs - sinceMs) / 1000)) : null,
      expiresInS: Number.isFinite(expMs) ? Math.floor((expMs - nowMs) / 1000) : null,
      pid: l.pid,
    });
  }
  return rows;
}

export function collectSnapshot(opts: { home?: string; skipVps?: boolean; procs?: ProcRow[]; presence?: string; nowMs?: number } = {}): PsSnapshot {
  const home = opts.home ?? defaultRigHome();
  const nowMs = opts.nowMs ?? Date.now();
  const procs = opts.procs ?? listArkProcesses(home);
  const presence = opts.presence ?? presenceLine();
  const slots = collectSlotRows(home, procs, nowMs);
  const slotByName = new Map(slots.map((s) => [s.slot, s]));

  const clients: PsInstance[] = procs.map((p) => {
    const slotInfo = p.slot ? slotByName.get(p.slot) : undefined;
    return {
      kind: "client",
      owner: p.owner,
      slot: p.slot,
      leaseOwner: slotInfo?.state === "active" ? slotInfo.owner : null,
      leaseBranch: slotInfo?.state === "active" ? slotInfo.branch : null,
      leaseExpires: slotInfo?.state === "active" ? slotInfo.expires : null,
      pid: p.pid,
      install: p.install,
      uptimeS: p.uptimeS,
      startedAt: p.startTime,
      presence: p.owner === "jon" ? presence : null,
    };
  });
  const testmaps = listTestmaps(home, { skipVps: opts.skipVps, nowMs });
  return { slots, clients, testmaps, instances: [...slots, ...clients, ...testmaps] };
}

function fmtExpiry(expiresInS: number | null): string {
  if (expiresInS === null) return "-";
  if (expiresInS <= 0) return `expired ${formatDuration(-expiresInS)} ago`;
  return `in ${formatDuration(expiresInS)}`;
}

export function formatPsSnapshot(snap: PsSnapshot): string {
  const lines: string[] = [];
  for (const s of snap.slots) {
    if (s.state === "free") {
      lines.push(`slot ${s.slot}  free (${s.ready ? "ready" : "not prepared"})${s.arkPid ? ` orphan-ark=${s.arkPid}` : ""}`);
      continue;
    }
    const statusTag = s.state === "active" ? "held" : `stale(${s.state})`;
    const build = s.build ? ` build=${s.build.version}(${s.build.loaderSha12}/${s.build.payloadSha12})` : "";
    const ark = s.arkPid ? ` ark=${s.arkPid}` : "";
    lines.push(
      `slot ${s.slot}  ${statusTag} owner=${s.owner ?? "?"} (${s.branch ?? "?"}) pid=${s.pid ?? "?"}${ark} age=${s.ageS !== null ? formatDuration(s.ageS) : "-"} expires=${fmtExpiry(s.expiresInS)}${build}`,
    );
  }
  for (const c of snap.clients) {
    const lease = c.leaseOwner ? ` lease=${c.leaseOwner}(${c.leaseBranch ?? "?"})` : "";
    lines.push(
      `client ${c.owner} pid=${c.pid} install=${c.install} up=${c.uptimeS !== null ? formatDuration(c.uptimeS) : "-"}${lease}${c.presence ? `\n  presence: ${c.presence}` : ""}`,
    );
  }
  for (const t of snap.testmaps) {
    const branch = t.branch ? ` (${t.branch})` : "";
    const ports = t.gamePort ? ` game=${t.gamePort} query=${t.queryPort}` : "";
    lines.push(
      `testmap ${t.name} state=${t.state} map=${t.map} owner=${t.owner}${branch} age=${t.ageS !== null ? formatDuration(t.ageS) : "-"} expires=${fmtExpiry(t.expiresInS)}${ports}`,
    );
  }
  return lines.join("\n");
}

export async function cmdPs(argv: string[]): Promise<number> {
  if (argv.includes("--help") || argv.includes("-h")) {
    console.log(PS_HELP);
    return 0;
  }
  const json = argv.includes("--json");
  const skipVps = argv.includes("--no-vps");
  const bad = argv.filter((a) => !["--json", "--no-vps"].includes(a));
  if (bad.length) {
    const msg = `ps: unknown option(s): ${bad.join(" ")}`;
    if (json) console.log(JSON.stringify({ ok: false, error: msg }));
    else console.error(msg);
    return 2;
  }
  const snap = collectSnapshot({ skipVps });
  if (json) console.log(JSON.stringify({ ok: true, ...snap }, null, 2));
  else console.log(formatPsSnapshot(snap));
  return 0;
}

export async function main(argv: string[]): Promise<number> {
  const [verb, ...rest] = argv;
  if (!verb || verb === "ps") return cmdPs(verb === "ps" ? rest : argv);
  console.error(PS_HELP);
  return 2;
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)));
}

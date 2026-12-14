// instances.ts — `openark ps` / `stop` / `game` targeting: classify every ARK
// on this PC by owner (jon|rig|bench), list VPS testmaps, and stop them
// without ever touching Jon's game unless presence says may-close.
import { join } from "node:path";
import * as rig from "../accept/rig.ts";
import { PlayError, errOut, gameState, isHelp, outOk, parseFlags, readSession, usageError } from "./test-session.ts";
import { PS_HELP, STOP_HELP, USAGES } from "./help.ts";

export type Owner = "jon" | "rig" | "bench";

export interface ProcRow {
  pid: number;
  exe: string;
  owner: Owner;
  install: string;
  startTime: string | null;
  uptimeS: number | null;
}

export interface PsInstance {
  kind: "client";
  owner: Owner;
  pid: number;
  install: string;
  map: string | null;
  server: string | null;
  phase: string | null;
  fps: number | null;
  fpsCap: string | null;
  uptimeS: number | null;
  startedAt: string | null;
  presence: string | null;
}

export interface PsTestmap {
  kind: "testmap";
  owner: string;
  name: string;
  map: string;
  state: string;
  gamePort: number;
  queryPort: number;
  mods: string[];
}

export type PsRow = PsInstance | PsTestmap;

/** Owner of one ARK by its exe path: the rig's copy, a bench copy, or Jon's install. */
export function classifyOwner(exePath: string, rigWin64: string = rig.rigWin64): Owner {
  const p = exePath.toLowerCase().replace(/\//g, "\\");
  const r = rigWin64.toLowerCase().replace(/\//g, "\\");
  if (p === `${r}\\shootergame.exe` || p.startsWith(`${r}\\`)) return "rig";
  if (p.includes("\\openark-bench\\") || p.includes("\\bench\\")) return "bench";
  return "jon";
}

/** Install label for an exe path (rig / tiny / steam / path). */
export function installLabel(exePath: string, rigDir: string = rig.rigDir): string {
  const p = exePath.toLowerCase().replace(/\//g, "\\");
  if (p.startsWith(rigDir.toLowerCase())) return "rig";
  if (p.includes("ark (stream)")) return "tiny";
  if (p.includes("steamapps")) return "steam";
  return exePath;
}

/** All running ShooterGame processes on this PC (pid + exe path). */
export function listArkProcesses(): ProcRow[] {
  let out = "";
  try {
    out = rig.sh(["powershell", "-NoProfile", "-Command",
      "Get-Process ShooterGame -ErrorAction SilentlyContinue | ForEach-Object { try { \"$($_.Id)|$($_.Path)|$($_.StartTime.ToUniversalTime().ToString('o'))\" } catch {} }"],
      { ok: [0, 1] });
  } catch {
    return [];
  }
  const now = Date.now();
  return out.split(/\r?\n/).filter(Boolean).map((l) => {
    const [pidS, exe, start] = l.split("|") as [string, string, string?];
    const pid = Number(pidS);
    const startedAt = start ? new Date(start).getTime() : NaN;
    return {
      pid,
      exe: exe ?? "",
      owner: classifyOwner(exe ?? ""),
      install: installLabel(exe ?? ""),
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

export const presenceMayClose = (line: string): boolean => /may-close=yes/.test(line);
export const presenceActive = (line: string): boolean => line.includes("active");

/** Every testmap on the VPS, from `ark testmap list` (text table). */
export function listTestmaps(): PsTestmap[] {
  const r = Bun.spawnSync(["bun", join(rig.root, "tools", "openark.ts"), "vps", "testmap", "list"], { cwd: rig.root, stdout: "pipe", stderr: "pipe" });
  const text = r.stdout.toString() + r.stderr.toString();
  const rows: PsTestmap[] = [];
  for (const line of text.split(/\r?\n/)) {
    const m = /^(\S+)\s+(\S+)\s+(\S+)\s+(\S+)\s+(\d+)\/(\d+)\/(\d+)\s+(\S+)$/.exec(line.trim());
    if (!m) continue;
    rows.push({ kind: "testmap", owner: m[3]!, name: m[1]!, state: m[2]!, map: m[4]!, gamePort: Number(m[5]), queryPort: Number(m[6]), mods: [] });
  }
  return rows;
}

function sessionCap(): string | null {
  return readSession()?.fpsCap ?? null;
}

async function collectRows(): Promise<PsRow[]> {
  const presence = presenceLine();
  const cap = sessionCap();
  const rows: PsRow[] = [];
  for (const p of listArkProcesses()) {
    let map: string | null = null;
    let server: string | null = null;
    let phase: string | null = null;
    let fps: number | null = null;
    const st = gameState(p.pid);
    if (st) {
      map = st.map ?? null;
      server = st.server ?? null;
      phase = st.phase ?? null;
      fps = typeof st.fps === "number" ? st.fps : null;
    }
    rows.push({
      kind: "client",
      owner: p.owner,
      pid: p.pid,
      install: p.install,
      map,
      server,
      phase,
      fps,
      fpsCap: p.owner === "rig" ? cap : null,
      uptimeS: p.uptimeS,
      startedAt: p.startTime,
      presence: p.owner === "jon" ? presence : null,
    });
  }
  for (const t of listTestmaps()) rows.push(t);
  return rows;
}

export async function cmdPs(argv: string[]): Promise<number> {
  const json = argv.includes("--json");
  try {
    const f = parseFlags(argv.filter((a) => a !== "--json"), { bools: ["json"] }, USAGES.ps!);
    if (f.positional.length) throw usageError(`ps takes no arguments, got '${f.positional.join(" ")}'`, USAGES.ps!);
    const rows = await collectRows();
    if (json) return outOk(true, { instances: rows }, "");
    if (!rows.length) return outOk(false, {}, "no ARK on this PC and no testmaps (next: openark launch client --test)");
    const lines = rows.map((r) =>
      r.kind === "client"
        ? `${r.owner} pid=${r.pid} install=${r.install} map=${r.map ?? "-"} phase=${r.phase ?? "-"} fps=${r.fps ?? "-"} cap=${r.fpsCap ?? "-"} up=${r.uptimeS ?? "-"}s${r.presence ? `\n  presence: ${r.presence}` : ""}`
        : `testmap ${r.name} owner=${r.owner} map=${r.map} state=${r.state} game=${r.gamePort} query=${r.queryPort}`,
    );
    return outOk(false, {}, lines.join("\n"));
  } catch (e) {
    return errOut(e, json);
  }
}

export async function cmdStop(argv: string[]): Promise<number> {
  const json = argv.includes("--json");
  try {
    const f = parseFlags(argv.filter((a) => a !== "--json"), { bools: ["json", "test"], values: ["pid", "testmap"] }, USAGES.stop!);
    const modes = [f.bools.has("test"), f.values.has("pid"), f.values.has("testmap")].filter(Boolean).length;
    if (modes > 1) throw usageError("stop takes one of --test | --pid N | --testmap <name>", USAGES.stop!);
    if (f.positional.length) throw usageError(`stop takes no positional arguments, got '${f.positional.join(" ")}'`, USAGES.stop!);

    if (f.values.has("testmap")) {
      const name = f.values.get("testmap")!;
      const r = Bun.spawnSync(["bun", join(rig.root, "tools", "openark.ts"), "vps", "testmap", "down", name, "--force"], { cwd: rig.root, stdout: "pipe", stderr: "pipe" });
      if (r.exitCode !== 0) {
        throw new PlayError(`testmap down failed for ${name}: ${r.stderr.toString().trim().split(/\r?\n/).slice(-1)[0] ?? r.exitCode}`, `openark vps testmap down ${name}`);
      }
      return outOk(json, { stopped: name, kind: "testmap" }, `testmap ${name} down`);
    }

    const presence = presenceLine();
    if (f.values.has("pid")) {
      const pid = Number(f.values.get("pid"));
      if (!Number.isInteger(pid) || pid <= 0) throw usageError(`--pid needs a number, got '${f.values.get("pid")}'`, USAGES.stop!);
      const row = listArkProcesses().find((p) => p.pid === pid);
      if (!row) return outOk(json, { stopped: pid, kind: "client" }, `pid ${pid} was not running`);
      if (row.owner === "jon" && !presenceMayClose(presence)) {
        throw new PlayError(`pid ${pid} is Jon's game (${row.install}); presence does not say may-close`, `openark ps (presence: ${presence || "unknown"})`);
      }
      const gone = stopPid(pid);
      return outOk(json, { stopped: pid, kind: "client", owner: row.owner }, gone ? `stopped pid ${pid} (${row.owner})` : `pid ${pid} is still running`);
    }

    // Default: the test (rig) game only.
    const pid = rig.rigPid();
    if (!pid) return outOk(json, { stopped: null, kind: "client" }, "test game was not running");
    const ok = stopRigGame(pid);
    return ok
      ? outOk(json, { stopped: pid, kind: "client", owner: "rig" }, `stopped test game pid ${pid}`)
      : outOk(json, { stopped: pid, kind: "client", owner: "rig", closed: false }, `test game pid ${pid} is still running (next: openark stop --test)`);
  } catch (e) {
    return errOut(e, json);
  }
}

/** Close one game pid through the rig exe (exit console, then stop --force). */
export function stopPid(pid: number): boolean {
  try {
    rig.openark(["game", "console", "exit", "--pid", String(pid), "--timeout", "5"], [0, 1]);
  } catch {}
  try {
    rig.openark(["stop", "--pid", String(pid), "--timeout", "20", "--force"], [0, 1]);
  } catch {
    return false;
  }
  const st = Bun.spawnSync(["powershell", "-NoProfile", "-Command", `(Get-Process -Id ${pid} -ErrorAction SilentlyContinue).Id`], { stdout: "pipe" });
  return st.stdout.toString().trim() === "";
}

export function stopRigGame(pid: number): boolean {
  try {
    rig.down();
  } catch {}
  return !listArkProcesses().some((p) => p.pid === pid);
}

export async function main(argv: string[]): Promise<number> {
  const [verb, ...rest] = argv;
  if (verb === "ps") {
    if (isHelp(rest)) {
      console.log(PS_HELP);
      return 0;
    }
    return cmdPs(rest);
  }
  if (verb === "stop") {
    if (isHelp(rest)) {
      console.log(STOP_HELP);
      return 0;
    }
    return cmdStop(rest);
  }
  console.error(USAGES.ps);
  return 2;
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)));
}

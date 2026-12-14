#!/usr/bin/env bun
// tiny-joins: per-map Tiny numbers measured from real joins (Stage 95), not modelled.
//
//   bun tools/tiny-joins.ts [--maps TheIsland,Ragnarok,...] [--slot rig-1|rig-2] [--out DIR] [--no-install]
//
// For each map: a cold Tiny (install files only, empty download cache: `ark-stream tiny-disk
// --cold-copy`) on a leased rig slot boots to the main menu, joins an isolated `--offpc-client`
// testmap of that map (no mods) and reaches the world. The game closes, the folder is audited
// (`ark-stream tiny-disk --json`), then a second launch rejoins the same testmap: its download
// should be 0 and the folder should hold each byte once. Numbers come from the game's own
// `stream_stats` milestones (`chunk_net_bytes` = Steam CDN bytes on the wire) in
// `Win64/ark-render-diag.jsonl`. Results: `<out>/tiny-joins.json` and `<out>/tiny-joins.md`.
//
// The slot's own Tiny folder is moved aside for the run and put back at the end (also on error).
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { acquireOrWait, install, openark, rigHome, say, sh, up, down } from "./accept/rig.ts";
import type { RigLease, RigSlotName } from "./accept/lease.ts";

const root = resolve(import.meta.dir, "..");
const HOST = "147.135.6.166";
/** Server map name per measured map (panel `config.rs` MAPS). */
export const MAPS: Record<string, string> = {
  TheIsland: "TheIsland",
  TheCenter: "TheCenter",
  ScorchedEarth: "ScorchedEarth_P",
  Ragnarok: "Ragnarok",
  Aberration: "Aberration_P",
  Extinction: "Extinction",
  Valguero: "Valguero_P",
  Genesis: "Genesis",
  CrystalIsles: "CrystalIsles",
  Gen2: "Gen2",
  LostIsland: "LostIsland",
  Fjordur: "Fjordur",
};

export type Milestone = { milestone: string; map: string; chunk_net_bytes?: number; raw_served_bytes: number; wire_fetched_bytes: number; t_ms: number };
export type Disk = { install_bytes: number; unpacked_bytes: number; cache_allocated: number; duplicate_wire_bytes: number };
export type Row = {
  map: string;
  menuNet: number | null;
  worldNet: number | null;
  gameReadToWorld: number | null;
  joinSeconds: number | null;
  diskAfter: number | null;
  duplicateAfter: number | null;
  rejoinNet: number | null;
  diskAfterRejoin: number | null;
  error?: string;
};

/** `stream_stats` milestones of the newest stream connection in a diag jsonl text. */
export function milestonesOf(text: string): Milestone[] {
  let rows: Milestone[] = [];
  for (const line of text.split(/\r?\n/)) {
    if (!line.trim()) continue;
    let e: Record<string, unknown>;
    try {
      e = JSON.parse(line);
    } catch {
      continue;
    }
    if (e.kind === "stream_connected") rows = [];
    if (e.kind === "stream_stats") rows.push(e as unknown as Milestone);
  }
  return rows;
}

/** One session's numbers: Steam bytes to the menu and to the world, game reads, join time. */
export function sessionNumbers(ms: Milestone[]) {
  const menu = ms.find((m) => m.milestone === "main_menu");
  const world = ms.find((m) => m.milestone === "world_spawn");
  const net = (m?: Milestone) => (m ? (m.chunk_net_bytes ?? m.wire_fetched_bytes) : null);
  return {
    menuNet: net(menu),
    worldNet: net(world),
    gameReadToWorld: world ? world.raw_served_bytes : null,
    joinSeconds: menu && world ? (world.t_ms - menu.t_ms) / 1000 : null,
  };
}

const gb = (b: number | null) => (b == null ? "-" : (b / 1e9).toFixed(2));

export function tableMd(rows: Row[]): string {
  const head = "| Map | Download to main menu (GB) | Download to in-world (GB) | Game read to in-world (GB) | Disk after (GB) | Duplicated (GB) | Re-join download (GB) | Disk after re-join (GB) |\n|---|---|---|---|---|---|---|---|";
  return [head, ...rows.map((r) => `| ${r.map} | ${gb(r.menuNet)} | ${gb(r.worldNet)} | ${gb(r.gameReadToWorld)} | ${gb(r.diskAfter)} | ${gb(r.duplicateAfter)} | ${gb(r.rejoinNet)} | ${gb(r.diskAfterRejoin)} |${r.error ? ` ${r.error}` : ""}`)].join("\n");
}

const arkStream = join(root, "target", "fast", "ark-stream.exe");

function audit(dir: string): Disk {
  const out = sh([arkStream, "tiny-disk", "--tiny", dir, "--json"]);
  return JSON.parse(out).before as Disk;
}

const total = (d: Disk) => d.install_bytes + d.unpacked_bytes + d.cache_allocated;

function vps(args: string[], stdin?: string): string {
  return sh(["bun.exe", join(root, "tools", "openark.ts"), "vps", ...args], { stdin });
}

function testmapStatus(name: string): { query_port: number; server_password?: string; state?: string } {
  const out = vps(["sh", "--cmd", `ark testmap status ${name} --json`]);
  return JSON.parse(out.slice(out.indexOf("{")));
}

/** The payload logs `world_spawn` on the same transition `game wait world` waits for; fails if the game exits. */
function waitWorldSpawn(diag: string, pid: number): void {
  sh(["watch-run", "wait", "--log", diag, "--until", '"milestone":"world_spawn"', "--fail-on", '"kind":"stream_failed"', "--pid", String(pid), "--stall", "300"]);
}

/** One launch: boot to the menu, join, reach the world; returns that session's milestones. */
function session(lease: RigLease, target: string, password: string | undefined): Milestone[] {
  const diag = join(lease.paths.win64, "ark-render-diag.jsonl");
  if (existsSync(diag)) rmSync(diag);
  const pid = up(lease, 1200);
  try {
    const pidArgs = ["--pid", String(pid)];
    const join_ = ["game", "join", target, ...pidArgs, "--timeout", "900"];
    if (password) openark([...join_, "--password-stdin"], [0], password, lease);
    else openark(join_, [0], undefined, lease);
    openark(["game", "wait", "world", ...pidArgs, "--timeout", "1800"], [0], undefined, lease);
    waitWorldSpawn(diag, pid);
  } finally {
    down(lease);
  }
  return milestonesOf(readFileSync(diag, "utf8"));
}

async function main(argv: string[]): Promise<number> {
  const { values } = parseArgs({
    args: argv,
    options: { maps: { type: "string" }, slot: { type: "string" }, out: { type: "string" }, "no-install": { type: "boolean" } },
  });
  const maps = values.maps ? values.maps.split(",").map((m) => m.trim()) : Object.keys(MAPS);
  for (const m of maps) if (!MAPS[m]) throw new Error(`unknown map ${m} (one of ${Object.keys(MAPS).join(", ")})`);
  const out = resolve(values.out ?? join(root, "target", "tiny-joins"));
  mkdirSync(out, { recursive: true });
  sh(["cargo.exe", "build", "-q", "--profile", "fast", "-p", "ark-stream", "--bin", "ark-stream"], { cwd: join(root, "ark-render") });

  const lease = await acquireOrWait("tiny-joins", 7200, { slot: values.slot as RigSlotName | undefined, wait: true });
  const dir = lease.paths.dir;
  const warm = `${dir}.warm-tiny-joins`;
  const template = join(rigHome, "tiny-joins", "cold");
  const rows: Row[] = [];
  try {
    if (!values["no-install"]) install(lease);
    if (existsSync(warm)) throw new Error(`${warm} exists: a previous run did not restore the slot; move it back to ${dir} first`);
    rmSync(template, { recursive: true, force: true });
    say(`cold template: ${sh([arkStream, "tiny-disk", "--tiny", dir, "--cold-copy", template]).trim()}`);
    renameSync(dir, warm);
    for (const map of maps) {
      const name = `t95-${map.toLowerCase()}`.slice(0, 20);
      const row: Row = { map, menuNet: null, worldNet: null, gameReadToWorld: null, joinSeconds: null, diskAfter: null, duplicateAfter: null, rejoinNet: null, diskAfterRejoin: null };
      rows.push(row);
      try {
        rmSync(dir, { recursive: true, force: true });
        sh(["robocopy", template, dir, "/MIR", "/NFL", "/NDL", "/NJH", "/NP"], { ok: [0, 1, 2, 3] });
        say(`[${map}] testmap ${name} up`);
        vps(["testmap", "up", name, "--owner", "tiny-joins", "--ttl", "7200", "--map", MAPS[map]!, "--mods", "", "--offpc-client", "--wait"]);
        const st = testmapStatus(name);
        const target = `${HOST}:${st.query_port}`;
        const cold = sessionNumbers(session(lease, target, st.server_password));
        Object.assign(row, cold);
        const d1 = audit(dir);
        row.diskAfter = total(d1);
        row.duplicateAfter = d1.duplicate_wire_bytes;
        const again = sessionNumbers(session(lease, target, st.server_password));
        row.rejoinNet = again.worldNet;
        row.diskAfterRejoin = total(audit(dir));
        say(`[${map}] ${JSON.stringify(row)}`);
      } catch (e) {
        row.error = (e as Error).message.split("\n")[0]!.slice(0, 200);
        say(`[${map}] failed: ${row.error}`);
      } finally {
        try {
          vps(["testmap", "down", name]);
        } catch {}
        writeFileSync(join(out, "tiny-joins.json"), JSON.stringify(rows, null, 2));
        writeFileSync(join(out, "tiny-joins.md"), tableMd(rows) + "\n");
      }
    }
  } finally {
    if (existsSync(warm)) {
      rmSync(dir, { recursive: true, force: true });
      renameSync(warm, dir);
    }
    lease.release();
  }
  console.log(tableMd(rows));
  return rows.some((r) => r.error) ? 1 : 0;
}

if (import.meta.main) {
  try {
    process.exit(await main(process.argv.slice(2)));
  } catch (e) {
    console.error(e instanceof Error ? e.message : String(e));
    process.exit(1);
  }
}


#!/usr/bin/env bun
// tiny-joins: per-map Tiny numbers measured from real joins (Stage 95), not modelled.
//
//   bun tools/tiny-joins.ts [--maps TheIsland,Ragnarok,...] [--slot rig-1|rig-2] [--out DIR] [--no-install] [--check]
//
// For each map: a cold Tiny (install files only, empty download cache: `ark-stream tiny-disk
// --cold-copy`) on a leased rig slot boots to the main menu, joins an isolated `--offpc-client`
// testmap of that map (no mods) and reaches the world. The game closes, the folder is audited
// (`ark-stream tiny-disk --json`), then a second launch rejoins the same testmap: its download
// should be 0 and the folder should hold each byte once. Numbers come from the game's own
// `stream_stats` milestones (`chunk_net_bytes` = Steam CDN bytes on the wire) in
// `Win64/ark-render-diag.jsonl`. Results: `<out>/tiny-joins.json` and `<out>/tiny-joins.md`.
//
// It runs in its own rig home (`%LOCALAPPDATA%\OpenARK-accept\tiny-joins-home`, via
// OPENARK_ACCEPT_RIG), so the shared accept slots and their warm caches are never touched, and
// the game still counts as a rig ARK (under OpenARK-accept), never as Jon's. The cold Tiny is
// made from Jon's Tiny folder, read only.
//
// `--check` is the rule as a test (accept scenario `tiny-keeps-what-it-loaded`, Jon Dec 14 2026:
// what the player loads is the game, never a parked cache): every measured map must reach the
// world cold, the re-join must fetch 0 bytes from Steam, the packed cache must hold nothing and
// nothing may be stored twice. Exit 1 names each broken rule.
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { RIG_MIN_VRAM_MIB, type RigLease, type RigSlotName } from "./accept/lease.ts";
import { installGoldbergIdentity, type RigIdentity } from "../ark-render/tools/bench/goldberg.ts";
import { ensureGoldbergDll } from "./accept/identity.ts";

/** Its own Steam identity and LAN port: the shared rig-1/rig-2 games may run at the same time. */
const IDENTITY: RigIdentity = { accountName: "openark-tiny-joins", steamId: "76561198999000095", listenPort: 47595, appId: 346110 };

type Rig = typeof import("./accept/rig.ts");
let rig: Rig;

const root = resolve(import.meta.dir, "..");
const HOST = "203.0.113.11";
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

export type Milestone = {
  milestone: string;
  map: string;
  chunk_net_bytes?: number;
  raw_served_bytes: number;
  wire_fetched_bytes: number;
  t_ms: number;
  mirror_blocks_served?: number;
  mirror_bytes_written?: number;
};
export type Disk = {
  install_bytes: number;
  unpacked_bytes: number;
  partial_bytes: number;
  cache_allocated: number;
  cache_files: number;
  duplicate_wire_bytes: number;
};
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
  /** Part files (sparse, allocated) and packed cache after the cold session. */
  partialAfter?: number | null;
  packedAfter?: number | null;
  /** Bytes the cold session wrote into files; blocks the re-join served from part files. */
  writtenCold?: number | null;
  rejoinServedFromParts?: number | null;
  /** Joins each launch needed before the world (more than 1: the server dropped a long load). */
  coldJoins?: number;
  rejoinJoins?: number;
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
    written: world?.mirror_bytes_written ?? null,
    servedFromParts: world?.mirror_blocks_served ?? null,
  };
}

/** The rule `--check` enforces; one line per broken part, empty when the row passes. */
export function ruleBreaks(r: Row): string[] {
  const out: string[] = [];
  if (r.error) out.push(`${r.map}: ${r.error}`);
  if (r.worldNet == null) out.push(`${r.map}: the cold session never reached the world`);
  if (r.rejoinNet == null) out.push(`${r.map}: the re-join never reached the world`);
  else if (r.rejoinNet !== 0) out.push(`${r.map}: the re-join fetched ${r.rejoinNet} bytes from Steam (want 0: every loaded block is on disk)`);
  if (r.packedAfter != null && r.packedAfter !== 0) out.push(`${r.map}: the packed cache holds ${r.packedAfter} bytes (want 0)`);
  if (r.duplicateAfter != null && r.duplicateAfter !== 0) out.push(`${r.map}: ${r.duplicateAfter} bytes stored twice`);
  return out;
}

const gb = (b: number | null) => (b == null ? "-" : (b / 1e9).toFixed(2));

export function tableMd(rows: Row[]): string {
  const head = "| Map | Download to main menu (GB) | Download to in-world (GB) | Game read to in-world (GB) | Disk after (GB) | Duplicated (GB) | Re-join download (GB) | Disk after re-join (GB) | Cold join to in-world (s) | Joins (cold, re-join) |\n|---|---|---|---|---|---|---|---|---|---|";
  const n = (v: number | null | undefined) => (v == null ? "-" : String(Math.round(v)));
  return [head, ...rows.map((r) => `| ${r.map} | ${gb(r.menuNet)} | ${gb(r.worldNet)} | ${gb(r.gameReadToWorld)} | ${gb(r.diskAfter)} | ${gb(r.duplicateAfter)} | ${gb(r.rejoinNet)} | ${gb(r.diskAfterRejoin)} | ${n(r.joinSeconds)} | ${n(r.coldJoins)}, ${n(r.rejoinJoins)} |${r.error ? ` ${r.error}` : ""}`)].join("\n");
}

const arkStream = join(root, "target", "fast", "ark-stream.exe");

function audit(dir: string): Disk {
  const out = rig.sh([arkStream, "tiny-disk", "--tiny", dir, "--json"], { timeoutS: 1800 });
  return JSON.parse(out).before as Disk;
}

const total = (d: Disk) => d.install_bytes + d.unpacked_bytes + d.partial_bytes + d.cache_allocated;

function vps(args: string[], stdin?: string): string {
  return rig.sh(["bun.exe", join(root, "tools", "openark.ts"), "vps", ...args], { stdin, timeoutS: 1200 });
}

function testmapStatus(name: string): { query_port: number; server_password?: string; state?: string } {
  const out = vps(["sh", "--cmd", `ark testmap status ${name} --json`]);
  return JSON.parse(out.slice(out.indexOf("{")));
}

/** The payload logs `world_spawn` when the pawn is in the world; fails if the game exits. A cold
 * TheIsland load holds the game thread for many minutes, so this waits on the log, not on a
 * game-thread round trip. */
function waitWorldSpawn(diag: string, pid: number): "world" | "dropped" | "creation" {
  const count = (needle: string) => (existsSync(diag) ? readFileSync(diag, "utf8").split("\n").filter((l) => l.includes(needle)).length : 0);
  const NET = '"kind":"net_failure"';
  const CREATION = '"screen":"character_creation"';
  const [net0, creation0] = [count(NET), count(CREATION)];
  try {
    rig.sh(["watch-run", "wait", "--log", diag, "--from-end", "--until", '"milestone":"world_spawn"|"screen":"character_creation"', "--fail-on", '"kind":"(stream_failed|net_failure)"', "--pid", String(pid), "--stall", "0"], { timeoutS: 3 * 3600 });
  } catch (e) {
    if (count(NET) > net0) return "dropped";
    throw e;
  }
  return count(CREATION) > creation0 ? "creation" : "world";
}

/** Joins a cold Tiny makes before it is in the world. A cold TheIsland load from Steam outlasts
 * the server's patience (Dec 14: 22.7 min, connection lost at the end); every block it read is
 * already in the files, so the next join loads from disk. Counted, never hidden. */
const MAX_JOINS = 3;

/** `game join` returns once the join is sent, but the game thread must take it first; a cold load
 * that starts at once holds the game thread past that wait (Dec 14: "timed out after 4000 ms
 * waiting for the game thread (op join)" with "Loading The Island" in the log). The world wait
 * decides how the join ends. */
function joinServer(lease: RigLease, target: string, pid: number, password: string | undefined): void {
  const args = ["game", "join", target, "--pid", String(pid), "--timeout", "300"];
  try {
    if (password) rig.openark([...args, "--password-stdin"], [0], password, lease);
    else rig.openark(args, [0], undefined, lease);
  } catch (e) {
    if (!/waiting for the game thread/.test((e as Error).message)) throw e;
    rig.say(`join taken; the game thread is loading the world`);
  }
}

/** The GPU holds two ARKs. While the shared accept slots run theirs, wait for them to exit
 * (process exit events, no polling), then start; another agent may win the race, so retry. */
let launchArgs: string[] = [];

function upWhenGpuFree(lease: RigLease): number {
  for (let attempt = 0; ; attempt++) {
    const vram = rig.freeVramMiB();
    if (vram !== null && vram < RIG_MIN_VRAM_MIB) {
      const shared = [...rig.runningArk()].filter(([, p]) => /\\OpenARK-accept\\rig-\d\\/i.test(p)).map(([pid]) => pid);
      rig.say(`only ${vram} MiB VRAM free: waiting for a shared rig ARK to exit (pids ${shared.join(", ") || "none"})`);
      if (shared.length) rig.sh(["watch-run", "wait", "--pid", String(shared[0]), "--exit", "--stall", "0"], { timeoutS: 4 * 3600 });
    }
    try {
      return rig.up(lease, 1200, launchArgs);
    } catch (e) {
      // A boot that failed (crash before the menu) must not leave its game behind.
      try {
        rig.down(lease);
      } catch {}
      if (attempt >= 20 || !/VRAM free/.test((e as Error).message)) throw e;
    }
  }
}

/** One launch: boot to the menu, join, reach the world; returns that session's milestones. */
function session(lease: RigLease, target: string, password: string | undefined): { milestones: Milestone[]; joins: number } {
  const diag = join(lease.paths.win64, "ark-render-diag.jsonl");
  if (existsSync(diag)) rmSync(diag);
  const pid = upWhenGpuFree(lease);
  let joins = 0;
  try {
    for (;;) {
      joins++;
      joinServer(lease, target, pid, password);
      let got = waitWorldSpawn(diag, pid);
      if (got === "creation") {
        // A fresh save has no character for this identity: spawn the default one.
        rig.openark(["game", "spawn", "--pid", String(pid), "--timeout", "300"], [0], undefined, lease);
        // The spawn may already have logged `world_spawn` (the wait reads from the end).
        got = readFileSync(diag, "utf8").includes('"milestone":"world_spawn"') ? "world" : waitWorldSpawn(diag, pid);
      }
      if (got === "world") break;
      if (got === "creation") throw new Error("character creation again after game spawn");
      rig.say(`join ${joins}: the server dropped the connection during the load`);
      if (joins >= MAX_JOINS) throw new Error(`no world after ${joins} joins (connection lost each time)`);
      // `game join` waits for the game thread, which is back in the main menu by then.
    }
  } finally {
    rig.down(lease);
  }
  return { milestones: milestonesOf(readFileSync(diag, "utf8")), joins };
}

async function main(argv: string[]): Promise<number> {
  const { values } = parseArgs({
    args: argv,
    options: { maps: { type: "string" }, slot: { type: "string" }, out: { type: "string" }, "no-install": { type: "boolean" }, check: { type: "boolean" }, "menu-only": { type: "boolean" }, "launch-args": { type: "string" }, env: { type: "string", multiple: true } },
  });
  // `--env K=V` reaches the game (OpenARK.exe passes its environment on), e.g. ARK_NO_MIRROR=1.
  for (const kv of values.env ?? []) process.env[kv.split("=")[0]!] = kv.slice(kv.indexOf("=") + 1);
  launchArgs = values["launch-args"] ? values["launch-args"].split(" ").filter(Boolean) : [];
  const maps = values.maps ? values.maps.split(",").map((m) => m.trim()) : Object.keys(MAPS);
  for (const m of maps) if (!MAPS[m]) throw new Error(`unknown map ${m} (one of ${Object.keys(MAPS).join(", ")})`);
  const out = resolve(values.out ?? join(root, "target", "tiny-joins"));
  mkdirSync(out, { recursive: true });
  const accept = join(process.env.LOCALAPPDATA ?? "", "OpenARK-accept");
  const home = join(accept, "tiny-joins-home");
  process.env.OPENARK_ACCEPT_RIG = home;
  rig = await import("./accept/rig.ts");
  rig.sh(["cargo.exe", "build", "-q", "--profile", "fast", "-p", "ark-stream", "--bin", "ark-stream"], { cwd: join(root, "ark-render"), timeoutS: 1800 });

  const slot = (values.slot ?? "rig-2") as RigSlotName;
  const lease = await rig.acquireOrWait("tiny-joins", 7200, { slot, wait: true });
  const dir = lease.paths.dir;
  const template = join(accept, "tiny-joins", "cold");
  /** A cold slot: template copy, Goldberg identity, rig settings, empty shared cache. */
  const fresh = (src: string) => {
    rmSync(dir, { recursive: true, force: true });
    rmSync(join(home, "stream-cache"), { recursive: true, force: true });
    rig.prepareSlot(slot, true, { srcTiny: src, home });
    installGoldbergIdentity(dir, ensureGoldbergDll(home, rig.say), IDENTITY);
  };
  const rows: Row[] = [];
  try {
    rmSync(template, { recursive: true, force: true });
    rig.say(`cold copy of Jon's Tiny: ${rig.sh([arkStream, "tiny-disk", "--tiny", rig.jonTiny(), "--cold-copy", template], { timeoutS: 1800 }).trim()}`);
    fresh(template);
    if (!values["no-install"]) rig.install(lease);
    // The template now carries this checkout's payload and the slot's identity.
    rmSync(template, { recursive: true, force: true });
    rig.say(`cold template: ${rig.sh([arkStream, "tiny-disk", "--tiny", dir, "--cold-copy", template], { timeoutS: 1800 }).trim()}`);
    for (const map of maps) {
      const name = `t95-${map.toLowerCase()}`.slice(0, 20);
      const row: Row = { map, menuNet: null, worldNet: null, gameReadToWorld: null, joinSeconds: null, diskAfter: null, duplicateAfter: null, rejoinNet: null, diskAfterRejoin: null };
      rows.push(row);
      try {
        fresh(template);
        rig.say(`[${map}] testmap ${name} up`);
        if (values["menu-only"]) {
          // Boot a cold Tiny to the main menu and close it (crash triage, A/B of launch args).
          upWhenGpuFree(lease);
          rig.down(lease);
          rig.say(`[${map}] cold boot reached the main menu`);
          continue;
        }
        vps(["testmap", "up", name, "--owner", "tiny-joins", "--ttl", "7200", "--map", MAPS[map]!, "--mods", "", "--offpc-client", "--wait"]);
        const st = testmapStatus(name);
        const target = `${HOST}:${st.query_port}`;
        // Keep the testmap's in-game clock inside 06:15-06:33 (Snapshot_8/Snapshot_9, the exact
        // 45-min ReflectionCaptures IBL bucket UE4 loads during LoadMap) across both sessions so
        // Session 2 never downloads a different hour's sky cubemap regardless of cold load time.
        // Run in a child process because `session()` blocks the parent event loop in `spawnSync`.
        const pinClock = () => {
          try {
            vps(["run", name, "settimeofday 06:15:00"]);
          } catch {}
        };
        pinClock();
        const openarkPath = join(root, "tools", "openark.ts");
        const clockKeeper = Bun.spawn(
          [
            "bun.exe",
            "-e",
            `setInterval(() => { Bun.spawnSync(["bun.exe", ${JSON.stringify(openarkPath)}, "vps", "run", ${JSON.stringify(name)}, "settimeofday 06:15:00"], { stdout: "ignore", stderr: "ignore" }); }, 45_000);`,
          ],
          { stdout: "ignore", stderr: "ignore" },
        );
        try {
          const first = session(lease, target, st.server_password);
          row.coldJoins = first.joins;
          const { written, servedFromParts: _, ...cold } = sessionNumbers(first.milestones);
          Object.assign(row, cold);
          row.writtenCold = written;
          const d1 = audit(dir);
          row.diskAfter = total(d1);
          row.duplicateAfter = d1.duplicate_wire_bytes;
          row.partialAfter = d1.partial_bytes;
          row.packedAfter = d1.cache_allocated;
          // Record this map's exact read-set (complete files + .arkpart.ranges) for parallel cold prefetch.
          try {
            const rsDir = join(out, "readsets");
            mkdirSync(rsDir, { recursive: true });
            const rsPath = join(rsDir, `${map.toLowerCase()}.rset`);
            const rsOut = rig.sh([arkStream, "readset", "extract", "--tiny", dir, "--map", map.toLowerCase(), "--out", rsPath], { timeoutS: 300 });
            rig.say(`[${map}] readset: ${rsOut.trim()}`);
          } catch (e) {
            rig.say(`[${map}] readset extract skipped: ${(e as Error).message}`);
          }
          pinClock();
          const second = session(lease, target, st.server_password);
          row.rejoinJoins = second.joins;
          const again = sessionNumbers(second.milestones);
          row.rejoinNet = again.worldNet;
          row.rejoinServedFromParts = again.servedFromParts;
          row.diskAfterRejoin = total(audit(dir));
          if (row.rejoinNet && row.rejoinNet > 0) {
            try {
              const rs2 = join(out, "readsets", `${map.toLowerCase()}-after-rejoin.rset`);
              rig.sh([arkStream, "readset", "extract", "--tiny", dir, "--map", map.toLowerCase(), "--out", rs2], { timeoutS: 300 });
            } catch {}
          }
          rig.say(`[${map}] ${JSON.stringify(row)}`);
        } finally {
          clockKeeper.kill();
        }
      } catch (e) {
        const msg = (e as Error).message;
        row.error = msg.trim().split("\n").pop()!.slice(0, 200);
        rig.say(`[${map}] failed: ${msg}`);
      } finally {
        try {
          vps(["testmap", "down", name, "--owner", "tiny-joins"]);
        } catch {}
        writeFileSync(join(out, "tiny-joins.json"), JSON.stringify(rows, null, 2));
        writeFileSync(join(out, "tiny-joins.md"), tableMd(rows) + "\n");
      }
    }
  } finally {
    lease.release();
  }
  console.log(tableMd(rows));
  if (!values.check) return rows.some((r) => r.error) ? 1 : 0;
  const breaks = rows.flatMap(ruleBreaks);
  for (const b of breaks) console.log(`RULE BROKEN ${b}`);
  if (!breaks.length) console.log(`RULE HOLDS for ${rows.map((r) => r.map).join(", ")}: re-join fetched 0 bytes, packed cache empty, nothing stored twice`);
  return breaks.length ? 1 : 0;
}

if (import.meta.main) {
  try {
    process.exit(await main(process.argv.slice(2)));
  } catch (e) {
    console.error(e instanceof Error ? e.message : String(e));
    process.exit(1);
  }
}


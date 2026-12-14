#!/usr/bin/env bun
// One players-on handover of a testmap with a networked rig player on it, timed from both sides
// (Stage 91): the server's stage line and the new process's first frames, and the rig client's
// reconnect from "told to reconnect" to "back in the world" (`hello`).
//
//   bun tools/accept/handover-timeline.ts --testmap <name> [--slot rig-2] [--label before] [--out file.json]
//
// Setup: a supervised `--from-save TheIsland` testmap (offpc by default, which the rig's Goldberg
// identity needs; tools/accept/identity.ts) and the rig slot in the world on it (`rig.ts up`, `rig.ts openark game join
// <host>:<qport>`, `game spawn`). Runs `ark gate handover <testmap>` on the game host.
import { readFileSync, statSync, watch, writeFileSync } from "node:fs";
import { sshExec } from "../../ark-render/tools/lib/ssh.ts";
import { slotPaths, type RigSlotName } from "./lease.ts";

/** One client event: ms since the reconnect was received. */
export interface ClientTimeline {
  a2s_ms?: number;
  open_ms?: number;
  ticket_ms?: number;
  welcome_ms?: number;
  load_map_start_ms?: number;
  load_map_ms?: number;
  load_map_end_ms?: number;
  stall_after_load_ms?: number;
  hello_ms?: number;
}

const STAMP = /^\[\+\s*(\d+)ms\]/;

/** Client stages from the rig's `ark-render.log` text after the handover started. */
export function parseClientTimeline(log: string): ClientTimeline | null {
  const lines = log.split(/\r?\n/);
  const at = (l: string) => Number(l.match(STAMP)?.[1] ?? NaN);
  const start = lines.findIndex((l) => l.includes("livemods: server handover; reconnecting"));
  if (start < 0) return null;
  const t0 = at(lines[start]!);
  const tl: ClientTimeline = {};
  const rel = (l: string) => at(l) - t0;
  for (const l of lines.slice(start + 1)) {
    if (!STAMP.test(l)) continue;
    if (tl.a2s_ms === undefined && /modsync: \S+ answered info=true owner=true/.test(l)) tl.a2s_ms = rel(l);
    else if (tl.open_ms === undefined && l.includes("arkjoin: switching to")) tl.open_ms = rel(l);
    else if (tl.ticket_ms === undefined && l.includes("autojoin: signed Steam auth ticket")) tl.ticket_ms = rel(l);
    else if (tl.welcome_ms === undefined && l.includes("modsync: ConvertIdToModInfo(")) tl.welcome_ms = rel(l);
    else if (tl.load_map_ms === undefined && /LOAD_PROFILE load_map:\S+ (\d+)ms/.test(l)) {
      tl.load_map_ms = Number(l.match(/LOAD_PROFILE load_map:\S+ (\d+)ms/)![1]);
      tl.load_map_end_ms = rel(l);
      tl.load_map_start_ms = tl.load_map_end_ms - tl.load_map_ms;
    } else if (l.includes("livemods: told the server 'hello")) {
      tl.hello_ms = rel(l);
      break;
    }
  }
  if (tl.hello_ms !== undefined && tl.load_map_end_ms !== undefined) tl.stall_after_load_ms = tl.hello_ms - tl.load_map_end_ms;
  return tl;
}

/** The panel's `... (split, 1 player(s)): warm N ms | ... | back 1/1 in N ms | ...` line as numbers. */
export function parseServerSummary(out: string): Record<string, number | string> | null {
  const line = out.split(/\r?\n/).reverse().find((l) => /\(\w+, \d+ player\(s\)\): warm \d+ ms/.test(l));
  if (!line) return null;
  const r: Record<string, number | string> = { mode: line.match(/\((\w+), \d+ player/)![1]! };
  for (const k of ["warm", "pause", "save", "delta", "swap", "rcon", "out"]) {
    const m = line.match(new RegExp(`\\| ${k} (\\d+) ms`)) ?? line.match(new RegExp(`: ${k} (\\d+) ms`));
    if (m) r[`${k}_ms`] = Number(m[1]);
  }
  const back = line.match(/back (\d+)\/(\d+) in (\d+) ms/);
  if (back) Object.assign(r, { players_back: Number(back[1]), players: Number(back[2]), back_ms: Number(back[3]) });
  r.lost = line.includes("nothing lost") ? "nothing lost" : line.split("| ").pop()!;
  const how = out.match(/: saved in \d+ ms \((.*)\)\s*$/m);
  if (how) r.save_how = how[1]!;
  return r;
}

/** The new process's own lines: delta load, first-pass cost, Steam ID before the swap. */
export function parseStandbyLines(journal: string): Record<string, number | string> {
  const r: Record<string, number | string> = {};
  const delta = journal.match(/handover delta applied \([^)]*\): load=([\d.]+) ms/);
  if (delta) r.delta_load_ms = Number(delta[1]);
  // Major faults: pages the game thread had to read back from zswap (the standby idles for minutes first).
  const dmaj = journal.match(/handover delta applied .*majflt=(\d+)/);
  if (dmaj) r.delta_majflt = Number(dmaj[1]);
  const fmaj = journal.match(/livemods: first pass .*majflt=(\d+)/);
  if (fmaj) r.first_pass_majflt = Number(fmaj[1]);
  const fp = journal.match(/livemods: first pass (\d+) ms \(slowest, ms: ([^)]*)\)/);
  if (fp) Object.assign(r, { livemods_first_pass_ms: Number(fp[1]), livemods_slowest: fp[2]! });
  const ready = journal.match(/handover ready at \S+ \S+ \(boot [\d.]+ s, owning_id=(\w+)\)/);
  if (ready) r.steam_id_before_swap = ready[1] === "none" ? "no" : "yes";
  return r;
}

/** Resolves once `file` (read from byte `from`) contains `needle`, or after `ms`. */
function waitForText(file: string, from: number, needle: string, ms: number): Promise<void> {
  const has = () => readFileSync(file).subarray(from).toString("utf8").includes(needle);
  if (has()) return Promise.resolve();
  return new Promise((resolve) => {
    const w = watch(file, () => {
      if (has()) done();
    });
    const t = setTimeout(done, ms);
    function done() {
      clearTimeout(t);
      w.close();
      resolve();
    }
  });
}

function flag(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

function row(name: string, v: number | undefined): string {
  return `  ${name.padEnd(34)} ${v === undefined ? "-" : `${(v / 1000).toFixed(2)} s`}`;
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const testmap = flag(args, "--testmap");
  const slot = (flag(args, "--slot") ?? "rig-2") as RigSlotName;
  if (!testmap) {
    console.error("usage: bun tools/accept/handover-timeline.ts --testmap <name> [--slot rig-2] [--label <x>] [--out <file.json>]");
    process.exit(2);
  }
  const logFile = slotPaths(slot).logFile;
  const mark = statSync(logFile).size;
  // The box's 1-minute load: the save and the standby's first frames slow down when other maps save at once.
  const h = sshExec(`cut -d' ' -f1 /proc/loadavg; timeout 600 /srv/ark/bin/ark gate handover ${testmap} 2>&1`, { capture: true });
  const serverOut = String(h.stdout ?? "");
  const pid = String(sshExec(`cat /srv/ark/testmaps/${testmap}/state/child.pid`, { capture: true }).stdout ?? "").trim();
  const journal = /^\d+$/.test(pid) ? String(sshExec(`journalctl _PID=${pid} --no-pager`, { capture: true }).stdout ?? "") : "";
  await waitForText(logFile, mark, "livemods: told the server 'hello", 60_000);
  const client = parseClientTimeline(readFileSync(logFile).subarray(mark).toString("utf8"));
  const result = {
    label: flag(args, "--label") ?? null,
    testmap,
    slot,
    server: parseServerSummary(serverOut),
    box_load: Number(serverOut.split(/\r?\n/, 1)[0]) || null,
    standby: parseStandbyLines(journal),
    client,
  };
  console.log(`handover ${testmap} with ${slot} (${result.label ?? "unlabelled"})`);
  console.log(serverOut.split(/\r?\n/).filter((l) => l.startsWith("[handover]")).slice(-1)[0] ?? "(no server summary)");
  console.log(`  save: ${result.server?.save_how ?? "?"} | box load ${result.box_load ?? "?"}`);
  console.log(`  standby: ${JSON.stringify(result.standby)}`);
  console.log("  client (from 'told to reconnect'):");
  for (const [k, v] of Object.entries(client ?? {})) console.log(row(k, v));
  const out = flag(args, "--out");
  if (out) writeFileSync(out, `${JSON.stringify(result, null, 2)}\n`);
  process.exit(result.server && client?.hello_ms !== undefined ? 0 : 1);
}

#!/usr/bin/env bun
// dino-walk.ts: the client dino_collision walk test on a leased rig slot, in a standalone TheIsland game
// (no server, no Steam session, safe while Jon plays). Summons 3 Rex, 3 Bronto and 2 Argy as tames,
// lets the payload's `-arkdinocoltest` harness walk back and forth across them for 12 s, and prints its
// numbers: which tamed bodies block the player (core_block), how close the player's centre got to each
// tame's centre (tamed_min_center_cm), crossings, backward snaps and ClientAdjustPosition counts.
//
//   bun tools/accept/dino-walk.ts [--from <checkout>] [--label <name>] [--owner <who>] [--ttl <sec>] [--no-install]
//
// --from stages another checkout's payload + loader (a before/after proof); OpenARK.exe is this checkout's.
// Standalone has no server, so client_adjust (rubber-band) counts stay 0 here by construction: they need a
// client joined to a server. Evidence: target/dino-walk/<stamp>-<label>/ (log lines + summary.json).
import { existsSync, mkdirSync, readFileSync, statSync, watch, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import * as rig from "./rig.ts";

const SUMMONS = [
  ...Array(3).fill("Rex_Character_BP_C"),
  ...Array(3).fill("Sauropod_Character_BP_C"),
  ...Array(2).fill("Argent_Character_BP_C"),
];

/** The walk-test numbers from `ark-render.log` lines (`dino_collision: ...`). */
export function parseWalk(lines: string[]): Record<string, unknown> {
  const kv = (l: string | undefined) =>
    Object.fromEntries([...(l ?? "").matchAll(/(\w+)=([^\s()]+)/g)].map((m) => [m[1]!, m[2]!]));
  const start = lines.find((l) => l.includes("walk_test START"));
  const done = lines.find((l) => l.includes("walk_test DONE"));
  const mins = lines.find((l) => l.includes("walk_test tamed_min_center_cm"));
  const tamedMin = Object.fromEntries(
    [...(mins ?? "").matchAll(/(\w+_C):(\d+)/g)].map((m, i) => [`${i}:${m[1]!.replace(/_Character_BP_C$/, "")}`, Number(m[2])]),
  );
  return { start: kv(start), done: kv(done), tamed_min_center_cm: tamedMin, restore: lines.filter((l) => l.includes("restore")).length };
}

/** Resolves with the first line holding `needle` appended to `file` after `from` bytes, or null after `timeoutS`. */
function waitForLine(file: string, from: number, needle: string, timeoutS: number): Promise<string | null> {
  return new Promise((done) => {
    const check = () => {
      if (!existsSync(file)) return false;
      const text = readFileSync(file, "utf8").slice(from);
      const hit = text.split(/\r?\n/).find((l) => l.includes(needle));
      if (hit) finish(hit);
      return Boolean(hit);
    };
    let w: ReturnType<typeof watch> | null = null;
    const timer = setTimeout(() => finish(null), timeoutS * 1000);
    function finish(v: string | null) {
      clearTimeout(timer);
      w?.close();
      done(v);
    }
    if (!check()) w = watch(resolve(file, ".."), () => void check());
  });
}

async function main(argv: string[]): Promise<number> {
  const opt = (n: string) => (argv.includes(n) ? argv[argv.indexOf(n) + 1] : undefined);
  const from = opt("--from") ? resolve(opt("--from")!) : rig.root;
  const label = opt("--label") ?? (from === rig.root ? "this" : "from");
  const owner = opt("--owner") ?? `dino-walk:${label}`;
  const ttl = Number(opt("--ttl") ?? 1800);
  const out = join(rig.root, "target", "dino-walk", `${new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19)}-${label}`);
  mkdirSync(out, { recursive: true });

  const lease = await rig.acquireOrWait(owner, ttl, { wait: true, waitTimeoutS: 3600 });
  try {
    if (!argv.includes("--no-install")) rig.install(lease, from);
    const log = lease.paths.logFile;
    const mark = existsSync(log) ? statSync(log).size : 0;
    const pid = rig.up(lease, 300, ["--switches", "-arkdinocoltest"]);
    const con = (c: string) => rig.say(`  console ${c}: ${rig.openark(["game", "console", c, "--pid", String(pid)], [0, 1], undefined, lease).trim().slice(0, 160)}`);
    con("open TheIsland");
    const goto = rig.openark(["game", "goto", "in-world", "--pid", String(pid), "--timeout", "600", "--json"], [0, 1], undefined, lease);
    rig.say(`  goto in-world: ${goto.replace(/\s+/g, " ").slice(0, 200)}`);
    for (const c of ["cheat God", "cheat InfiniteStats", "cheat SetTimeOfDay 12:00", "cheat LeaveMeAlone"]) con(c);
    for (const cls of SUMMONS) con(`cheat GMSummon "${cls}" 100`);
    const hit = await waitForLine(log, mark, "walk_test DONE", 240);
    const lines = readFileSync(log, "utf8").slice(mark).split(/\r?\n/).filter((l) => l.includes("dino_collision"));
    writeFileSync(join(out, "dino_collision.log"), `${lines.join("\n")}\n`);
    const summary = { label, from, payload: lease.paths.dir, finished: Boolean(hit), ...parseWalk(lines) };
    writeFileSync(join(out, "summary.json"), `${JSON.stringify(summary, null, 2)}\n`);
    console.log(JSON.stringify(summary, null, 2));
    rig.say(`evidence ${out}`);
    return hit ? 0 : 1;
  } finally {
    try {
      rig.down(lease);
    } finally {
      lease.release();
    }
  }
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));

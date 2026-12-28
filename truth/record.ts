#!/usr/bin/env bun
// The recorder: the only thing that starts the real ARK, and what checks a change to what the server is scored on.
// Only playing the real game and what comes of it (stock, client, cut, held, stage) needs Jon's PC, where the game and the
// recordings as they were made stay. `stage scorer` runs anywhere tools/server-box.sh has placed the pack.
//
//   bun truth/record.ts stock open <scene> | join | play | close | quit   records the real game on the real server: hidden, on a
//                                                              throwaway copy of the pack's world, never while Jon plays
//   bun truth/record.ts client up|restart|ab|capture [<options>]   the same for what the real game draws: the hidden
//                                                              rig game (rig.ts), or parity-capture.ts
//   bun truth/record.ts cut <recording dir> <name> <seconds>   puts the play of a pulled recording in the pack as <name>
//   bun truth/record.ts cut <recording dir> <name> <seconds> held   keeps it out of the pack, where no builder is shown it
//   bun truth/record.ts held [<folder>]                        how many of the held-out features this checkout's server matches
//   bun truth/record.ts stage [<scene> ...]                    takes the people out of the new recordings (names.txt beside them
//                                                              lists them), checks them and names them in pack.json; with
//                                                              scenes, trunk's recordings of every other scene stay. Then
//                                                              `bun tools/pack-store.ts push`
//   bun truth/record.ts stage scorer                           checks a changed scorer on the recordings as they are: stock
//                                                              against itself has to match everything, and no fake server may
//
// A change to truth/ comes in a pull request of its own, titled `Scorer change`; the merge queue plays it and lets nothing
// that matched be lost.
import { copyFileSync, cpSync, existsSync, linkSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { refuseWhilePlaying } from "../tools/net.ts";
import { ACCEPT, contentDir, filesUnder, MAKING, type Pack, packDir, scorer, serverHere, sha256, STORE, TOOK, whyNotRecord } from "./score.ts";

const ROOT = resolve(import.meta.dir, "..");
const PACK = MAKING;
/** The real server's own files for the next pack: the Island, the recorded mods, and what those and the saved worlds refer to. */
const NEXT_CONTENT = join(ACCEPT, "game-files", "making");
function run(cmd: string[], cwd = ROOT): string {
  const r = Bun.spawnSync(cmd, { cwd, stderr: "inherit", windowsHide: true });
  if (r.exitCode !== 0) throw new Error(`${cmd.slice(0, 4).join(" ")} failed`);
  return r.stdout.toString();
}

/** Recordings held out stay here and go nowhere else. */
const HELD = join(STORE, "raw", "to-hold-out");

function cut(from: string, name: string, seconds: string, held = false): void {
  if (held) for (const part of ["world", "worlds", "settings", "mods.txt", "layouts.txt"]) cpSync(join(MAKING, part), join(HELD, part), { recursive: true });
  const to = join(held ? HELD : PACK, "sessions", name);
  if (!/^[a-z0-9-]+$/.test(name) || existsSync(to)) throw new Error(`${name}: a new name in lower case`);
  if (existsSync(join(from, "after.txt")) !== name.endsWith("-after")) throw new Error(`${name}: a recording of a player coming back, and only that, is called <the first half>-after`);
  mkdirSync(to, { recursive: true });
  run([scorer(), "cut", join(from, "stock.jsonl"), seconds, join(to, "stock.jsonl")]);
  copyFileSync(join(from, "net-layout.txt"), join(to, "net-layout.txt"));
  console.log(run([scorer(), "learn", join(held ? HELD : PACK, "layouts.txt"), join(from, "net-layout.txt")]).trim());
  // Which world it started from, when that is not the pack's first one.
  if (existsSync(join(from, "world.txt"))) copyFileSync(join(from, "world.txt"), join(to, "world.txt"));
  // The half after the player came back goes with the first: `save-take1-after` with `save-take1`.
  if (name.endsWith("-after")) writeFileSync(join(to, "after.txt"), readFileSync(join(from, "after.txt"), "utf8").replace(/^.*/, name.slice(0, -"-after".length)));
  if (held) cpSync(from, join(HELD, `raw-${name}`), { recursive: true });
  console.log(held ? `${name} is held out, in ${HELD}` : `${name} is in the pack; stage it next`);
}

/** How this checkout's server does on the recordings held out. What it gets wrong there is not said, not even by name. */
async function held(folder = HELD): Promise<void> {
  const out = join(folder, "score.json");
  run([scorer(), "score", "--pack", folder, "--server", await serverHere(), "--content", NEXT_CONTENT, "--out", out]);
  const { matched, total } = JSON.parse(readFileSync(out, "utf8")) as { matched: number; total: number };
  console.log(`held out: ${matched} of ${total} recorded features match`);
}

/** Trunk's recordings, with those of `scenes` replaced by the new ones, which start from a world of their own. */
function swap(trunk: string, scenes: string[]): string {
  const mixed = join(STORE, "mixed");
  rmSync(mixed, { recursive: true, force: true });
  const of = (n: string) => scenes.some((s) => n.startsWith(`${s}-`));
  const ran = (dir: string) => readdirSync(join(dir, "sessions"));
  const fresh = ran(MAKING).filter(of);
  for (const s of scenes) if (!fresh.some((n) => n.startsWith(`${s}-`))) throw new Error(`no new recording of ${s}`);
  for (const f of ["mods.txt", ...filesUnder(join(trunk, "settings")).map((x) => `settings/${x}`)]) {
    if (!readFileSync(join(trunk, f)).equals(readFileSync(join(MAKING, f)))) throw new Error(`the new recordings were made with another ${f}`);
  }
  for (const f of ["mods.txt", "layouts.txt", "settings", "world", "worlds"]) cpSync(join(trunk, f), join(mixed, f), { recursive: true });
  for (const n of ran(trunk).filter((n) => !of(n))) cpSync(join(trunk, "sessions", n), join(mixed, "sessions", n), { recursive: true });
  for (const n of fresh) {
    const to = join(mixed, "sessions", n);
    cpSync(join(MAKING, "sessions", n), to, { recursive: true });
    const named = join(to, "world.txt");
    const from = existsSync(named) ? join("worlds", readFileSync(named, "utf8").trim()) : "world";
    const name = from === "world" ? "clean" : `clean-${basename(from)}`;
    writeFileSync(named, name);
    cpSync(join(MAKING, from), join(mixed, "worlds", name), { recursive: true });
  }
  return mixed;
}

/** A rule the real game breaks against itself is a broken rule, and so is one a fake server passes (src/fakes.rs). */
const check = (pack: string, content: string) => console.log(run([scorer(), "check", "--pack", pack, "--content", content]).trim());

const PACK_JSON = join(import.meta.dir, "pack.json");
const packHere = () => JSON.parse(readFileSync(PACK_JSON, "utf8")) as Pack;

/** `files` of `from` under `to`, which gets its name last, so a half-made one never looks whole. */
function keep(from: string, to: string, put: (from: string, to: string) => void): void {
  if (existsSync(to)) return;
  rmSync(`${to}.new`, { recursive: true, force: true });
  for (const f of filesUnder(from)) {
    mkdirSync(dirname(join(`${to}.new`, f)), { recursive: true });
    put(join(from, f), join(`${to}.new`, f));
  }
  renameSync(`${to}.new`, to);
}

function stage(scenes: string[]): void {
  const stripped = join(STORE, "stripped");
  rmSync(stripped, { recursive: true, force: true });
  console.log(run([scorer(), "strip", scenes.length ? swap(packDir(packHere().files), scenes) : MAKING, join(STORE, "names.txt"), stripped]).trim());
  check(stripped, NEXT_CONTENT);
  const files = Object.fromEntries(filesUnder(stripped).map((f) => [f, sha256(readFileSync(join(stripped, f)))]));
  const content = run([scorer(), "content", NEXT_CONTENT]).trim();
  const pack: Pack = { files, content, stored: sha256(JSON.stringify([files, content])).slice(0, 16) };
  keep(NEXT_CONTENT, contentDir(content), linkSync);
  keep(stripped, packDir(files), copyFileSync);
  writeFileSync(PACK_JSON, `${JSON.stringify(pack, null, 2)}\n`);
  // The recordings cannot be made again: a second copy, away from the one the scorer reads.
  cpSync(MAKING, join(homedir(), ".openark-recordings"), { recursive: true });
  console.log(`staged ${Object.keys(files).length} recording files. Next: bun tools/pack-store.ts push, then a pull request titled "Scorer change".`);
}

/** The seconds the merge queue's machine took to play the pack, the last time it did. */
function lastPlayed(): number | null {
  const runs = JSON.parse(run(["gh", "run", "list", "--workflow", "queue.yml", "--limit", "100", "--json", "databaseId"])) as { databaseId: number }[];
  for (const { databaseId } of runs) {
    // A run that is still going has no log yet.
    const log = Bun.spawnSync(["gh", "run", "view", String(databaseId), "--log"], { cwd: ROOT, stderr: "ignore", windowsHide: true }).stdout.toString();
    const said = TOOK.exec(log);
    if (said) return Number(said[1]);
  }
  return null;
}

/** Runs a tool that starts the game, and exits as it does. */
function play(tool: string[]): never {
  refuseWhilePlaying();
  process.exit(Bun.spawnSync(["bun", ...tool], { cwd: ROOT, stdio: ["inherit", "inherit", "inherit"], windowsHide: true }).exitCode);
}

// Waiting on the real game outlasts the five minutes a shell gives a command; this lets it finish outside and report back.
const starts = process.argv[2] === "stock" && ["open", "take"].includes(process.argv[3] ?? "");
if (starts) {
  const why = whyNotRecord(lastPlayed());
  if (why) {
    console.error(`recorder: the real game stays closed: ${why}. That comes first.`);
    process.exit(1);
  }
}
const longJob = join(homedir(), "Projects/tokens-and-context/tools/long-job.mjs");
if (existsSync(longJob)) await (await import(longJob)).longJob();

const [verb, ...rest] = process.argv.slice(2);
try {
  if (verb === "stock") await (await import("./scene.ts")).stock(rest);
  else if (verb === "client" && rest[0] === "capture") play(["tools/parity-capture.ts", ...rest.slice(1)]);
  else if (verb === "client" && ["up", "restart", "ab"].includes(rest[0] ?? "")) play(["tools/accept/rig.ts", ...rest]);
  else if (verb === "cut" && rest.length === 3) cut(rest[0]!, rest[1]!, rest[2]!);
  else if (verb === "cut" && rest.length === 4 && rest[3] === "held") cut(rest[0]!, rest[1]!, rest[2]!, true);
  else if (verb === "held" && rest.length <= 1) await held(rest[0]);
  else if (verb === "stage" && rest[0] === "scorer" && rest.length === 1) check(packDir(packHere().files), contentDir(packHere().content));
  else if (verb === "stage" && rest[0] !== "scorer") stage(rest);
  else throw new Error("usage: bun truth/record.ts stock open <scene>|join|play [<step>...]|close|quit | client up|restart|ab|capture [options] | cut <recording dir> <name> <seconds> [held] | held [<folder>] | stage [<scene> ...] | stage scorer");
} catch (e) {
  console.error(`recorder: ${(e as Error).message}`);
  process.exit(1);
}

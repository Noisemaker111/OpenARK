#!/usr/bin/env bun
// How much of the real ARK server this checkout's Blood server matches. Prints "ARK server: N of M recorded features match".
//
//   bun truth/score.ts                    the score
//   bun truth/score.ts --why <text>       what each matching feature name still gets wrong
//   bun truth/score.ts --family <name> [--server <exe>]   a quick look at one family while you work on it: plays only its
//                                         recordings, beside anyone else's, on your own build when you name one. Not the score
//   bun truth/score.ts --json            the score as one JSON line, every feature with its family, for HQ
//   bun truth/score.ts --base <commit>    also refuses (exit 1) any feature that commit matches and this checkout does not;
//                                         `door` runs this on every server change
//
// Sessions of the real game on the real server are replayed into the Blood server. Our own rig plays them by script, as one
// survivor on two saved worlds; no person is recorded. The recorder takes every name and address
// out of them before it signs, and puts them on the PC and the build runners; only their hashes are here (pack.json).
// `door` refuses a change to truth/ that the recorder did not sign.
import { createHash } from "node:crypto";
import { closeSync, copyFileSync, existsSync, mkdirSync, openSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const WINDOWS = process.platform === "win32";
/** What the last landing that played the whole pack scored, and the seconds its own playing took. `record.ts` starts no game until both are good on the runners. */
export type Landing = { matched: number; total: number; seconds: number; at: string };
export const LAST_LANDING = "last-landing.json";
/** Recording waits until the score is this good and a landing's score this quick: until then those two are the recorder's work. */
const GROWS_AT = 0.95;
const LANDING_BAR_S = 60;

/** Why the real server is not to be recorded now, from what the last landing scored on the build servers. There is no way around it. */
export function whyNotRecord(last: Landing | null): string | null {
  if (!last) return "no landing has said yet how long its score took, so nobody knows whether it is under the bar";
  const off: string[] = [];
  if (last.seconds > LANDING_BAR_S) off.push(`a landing's score takes ${last.seconds} s, ${(last.seconds - LANDING_BAR_S).toFixed(1)} s over the bar of ${LANDING_BAR_S} s`);
  const share = last.matched / last.total;
  if (!(share >= GROWS_AT)) off.push(`the score is ${last.matched} of ${last.total}, ${Math.ceil(last.total * GROWS_AT) - last.matched} short of where the pack grows (${GROWS_AT * 100}%)`);
  return off.length ? off.join("; and ") : null;
}

export const EXE = WINDOWS ? ".exe" : "";
/** Where the recorder puts it on a runner too, so it does not follow a test's own LOCALAPPDATA. */
export const ACCEPT = join(WINDOWS ? process.env.LOCALAPPDATA ?? tmpdir() : join(homedir(), ".local", "share"), "OpenARK-accept");
/** The recordings, the scorer that reads them, and every server build and score so far. */
export const STORE = join(ACCEPT, "truth");
/** The game files of one signed pack, in a folder of their own: a new set never changes what an older checkout scores with. */
export const contentDir = (content: string): string => join(ACCEPT, "game-files", content.slice(0, 16));
/** What a server build is made of. */
const SOURCES = ["blood-ark-server", "blood-ark-core", "blood-ark-bpvm"];

/** `scorer` is the program for this Windows PC and `linuxScorer` the same source built for the runners. */
export type Pack = { files: Record<string, string>; scorer: string; linuxScorer: string; content: string };
const scorerOf = (pack: Pack): string => (WINDOWS ? pack.scorer : pack.linuxScorer);
type Score = { matched: number; total: number; features: Record<string, string | null> };

export const sha256 = (b: string | Uint8Array): string => createHash("sha256").update(b).digest("hex");

export function filesUnder(dir: string, at = ""): string[] {
  return readdirSync(join(dir, at), { withFileTypes: true }).flatMap((e) => {
    const p = at ? `${at}/${e.name}` : e.name;
    return e.isDirectory() ? filesUnder(dir, p) : [p];
  }).sort();
}

/** The pack the recorder is making; signing copies it to a folder of its own. */
export const MAKING = join(STORE, "making");
/** Each signed pack keeps its own folder, so a checkout from before a new recording still scores with the pack it was signed with. */
export const packDir = (files: Pack["files"]): string => join(STORE, "packs", sha256(JSON.stringify(Object.entries(files).sort())).slice(0, 16));

function run(cmd: string[], cwd = ROOT, env: Record<string, string> = {}): string {
  const r = Bun.spawnSync(cmd, { cwd, env: { ...process.env, ...env }, stderr: "pipe", windowsHide: true });
  if (r.exitCode !== 0) throw new Error(`${cmd.slice(0, 4).join(" ")} failed:\n${`${r.stdout}${r.stderr}`.trim().split("\n").slice(-15).join("\n")}`);
  return r.stdout.toString();
}

/** The files to score: a commit's, or this checkout's as they are, saved to git or not. */
function treeOf(commit?: string): string {
  if (commit) return commit;
  const index = join(tmpdir(), `truth-index-${process.pid}`);
  try {
    const env = { GIT_INDEX_FILE: index };
    run(["git", "read-tree", "HEAD"], ROOT, env);
    run(["git", "add", "-A", "--", ...SOURCES], ROOT, env);
    return run(["git", "write-tree"], ROOT, env).trim();
  } finally {
    rmSync(index, { force: true });
  }
}

const listed = (tree: string): string => run(["git", "ls-tree", "-r", tree, "--", ...SOURCES]).split("\n").filter((l) => /\.(blood|c|h|lock)$/.test(l) && !l.endsWith("_tests.blood")).join("\n");

/** Names a server by what it is built from and the compiler that builds it, which is another program on Windows than on Linux. */
const sourceKey = (tree: string): string => sha256(listed(tree) + run(["blood", "--version"])).slice(0, 20);
/** Names it by its sources alone, for another machine to ask after. */
const anywhereKey = (tree: string): string => `any-${sha256(listed(tree)).slice(0, 20)}`;

/** One at a time, box-wide: `turn` for whole scores, which would slow each other past the limit, and `turn-build` for the build folder. */
async function turn(name = "turn"): Promise<() => void> {
  const lock = join(STORE, name);
  for (let told = false; ; await Bun.sleep(200)) {
    try {
      const fd = openSync(lock, "wx");
      writeFileSync(fd, String(process.pid));
      closeSync(fd);
      return () => rmSync(lock, { force: true });
    } catch {
      const owner = Number(existsSync(lock) ? readFileSync(lock, "utf8") : 0);
      let alive = owner > 0;
      try { process.kill(owner, 0); } catch { alive = false; }
      if (owner > 0 && !alive) rmSync(lock, { force: true });
      else if (!told) { console.error(name === "turn" ? "another score is running; waiting for it" : "another server is being built; waiting for it"); told = true; }
    }
  }
}

/** The server built from `tree`, kept by what it was built from. */
async function build(tree: string, key: string): Promise<string> {
  const kept = join(STORE, "servers", `${key}${EXE}`);
  if (existsSync(kept)) return kept;
  const done = await turn("turn-build");
  try {
    return existsSync(kept) ? kept : buildAlone(tree, kept);
  } finally {
    done();
  }
}

function buildAlone(tree: string, kept: string): string {
  console.error("building the server (this source has not been scored before)");
  // Always the same folder: a Blood store builds only the folder it was made in, and there a change rebuilds only itself.
  const source = join(STORE, "build");
  mkdirSync(source, { recursive: true });
  run(["git", `--work-tree=${source}`, "read-tree", "--reset", "-u", tree], ROOT, { GIT_INDEX_FILE: join(STORE, "build.index") });
  const fresh = join(STORE, "servers", `new-${process.pid}${EXE}`);
  // Blood's linker takes forward slashes only.
  run(["compute", "--here", "--", "blood", "build", "-o", fresh.replaceAll("\\", "/")], join(source, "blood-ark-server"));
  renameSync(fresh, kept);
  // The newest builds are the ones trunk and its open branches score with.
  const dir = join(STORE, "servers");
  const old = readdirSync(dir).map((f) => ({ f, at: statSync(join(dir, f)).mtimeMs })).sort((a, b) => b.at - a.at).slice(40);
  for (const { f } of old) rmSync(join(dir, f), { force: true });
  return kept;
}

/** A score belongs to one build and one pack, so it is the same every time and kept. */
const keptScore = (key: string, pack: Pack): string => join(STORE, "scores", `${key}-${sha256(JSON.stringify(pack)).slice(0, 12)}.json`);

function score(server: string, key: string, pack: Pack): Score {
  const kept = keptScore(key, pack);
  if (!existsSync(kept)) {
    run([join(STORE, "bin", `${scorerOf(pack)}${EXE}`), "score", "--pack", packDir(pack.files), "--server", server, "--content", contentDir(pack.content), "--content-hash", pack.content, "--out", `${kept}.new`]);
    renameSync(`${kept}.new`, kept);
  }
  return JSON.parse(readFileSync(kept, "utf8")) as Score;
}

export const SSH = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"];

/** The accounts on a machine that score: agents work as one and the merge queue as another, each with files of its own. */
export function accounts(runner: string): string[] {
  const asked = Bun.spawnSync([...SSH, runner, 'd=.local/share/OpenARK-accept/truth/packs; { test -d "$HOME/$d" && id -un; for h in /home/*; do sudo -n test -d "$h/$d" 2>/dev/null && sudo -n stat -c %U "$h/$d"; done; } | sort -u'], { windowsHide: true });
  const found = asked.stdout.toString().split("\n").filter((a) => /^[a-z_][a-z0-9_-]*$/.test(a));
  if (!found.length) throw new Error(`${runner}: no account there scores, or it did not answer: ${asked.stderr.toString().trim().slice(-200)}`);
  return found;
}

/** Door's own list; a runner reached some other way than ssh has no OpenARK server work. A runner itself has no such list. */
export function runners(): string[] {
  const list = join(homedir(), ".door", "config.json");
  return existsSync(list) ? (JSON.parse(readFileSync(list, "utf8")) as { runners: string[] }).runners.filter((r) => !r.includes(":")) : [];
}

/** The merge queue scores every landing, so trunk's score is fetched from there and not played a second time. */
async function fetchScore(tree: string, pack: Pack): Promise<void> {
  const kept = keptScore(sourceKey(tree), pack);
  const file = `.local/share/OpenARK-accept/truth/scores/${basename(keptScore(anywhereKey(tree), pack))}`;
  // The first to have it will do; where none has, it is played here.
  await Promise.any(runners().map(async (runner) => {
    const asked = Bun.spawn([...SSH, runner, `for h in "$HOME" /home/*; do cat "$h/${file}" 2>/dev/null && exit; sudo -n cat "$h/${file}" 2>/dev/null && exit; done`], { stdout: "pipe", stderr: "ignore", windowsHide: true });
    const said = await new Response(asked.stdout).text();
    if (!said) throw new Error(`${runner} has not scored it`);
    if (existsSync(kept)) return;
    const { matched, total } = JSON.parse(said) as Score;
    if (!(matched <= total)) throw new Error(`${runner} keeps no score in ${file}`);
    writeFileSync(`${kept}.${runner}`, said);
    renameSync(`${kept}.${runner}`, kept);
  })).catch(() => {});
}

/** Refuses to score with anything but what the recorder signed. */
function checkPack(pack: Pack): void {
  const dir = packDir(pack.files);
  if (!existsSync(dir)) throw new Error(`the recordings are not on this machine (${dir}): bun truth/record.ts share, on the recorder's PC, puts them there`);
  const here = Object.fromEntries(filesUnder(dir).map((f) => [f, sha256(readFileSync(join(dir, f)))]));
  const wrong = [...new Set([...Object.keys(pack.files), ...Object.keys(here)])].filter((f) => pack.files[f] !== here[f]);
  if (wrong.length) throw new Error(`REFUSED: the recordings are not the ones the recorder signed: ${wrong.join(", ")}`);
  if (!existsSync(contentDir(pack.content))) throw new Error(`the game files are not on this machine (${contentDir(pack.content)}): bun truth/record.ts share`);
  const exe = join(STORE, "bin", `${scorerOf(pack)}${EXE}`);
  if (!existsSync(exe) || sha256(readFileSync(exe)) !== scorerOf(pack)) throw new Error("REFUSED: the scorer is not the one the recorder signed");
  // The scorer itself hashes every byte of the game files while it plays (`--content-hash`).
}

/** The recordings that show one family: a scene's takes, or for a kind of feature every recording has (`state`), the shortest of each world. */
function recordingsOf(family: string, pack: Pack): string[] {
  const all = Object.keys(pack.files).map((f) => /^sessions\/([^/]+)\/stock\.jsonl$/.exec(f)?.[1]).filter((n) => n !== undefined);
  const scene = all.filter((n) => n === family || n.replace(/-take\d+$/, "") === family || (n.startsWith(`${family}-`) && !n.includes("-take")));
  if (scene.length) return scene;
  if (["joining", "shows", "state"].includes(family)) {
    const size = (n: string) => statSync(join(packDir(pack.files), "sessions", n, "stock.jsonl")).size;
    const world = (n: string) => pack.files[`sessions/${n}/world.txt`] ?? "";
    return [...new Set(all.map(world))].map((w) => all.filter((n) => world(n) === w).sort((a, b) => size(a) - size(b))[0]!);
  }
  const scenes = [...new Set(all.map((n) => n.replace(/-(take)?\d+$/, "")))];
  throw new Error(`no family is called ${family}: ${[...scenes, "joining", "shows", "state"].join(", ")}`);
}

/** What one family still gets wrong, in seconds. Stock stands in for the recordings it does not play, so this is no score. */
async function look(family: string, server: string | undefined, pack: Pack): Promise<number> {
  const t0 = performance.now();
  const names = recordingsOf(family, pack);
  const exe = server ? resolve(server) : await build(treeOf(), sourceKey(treeOf()));
  const out = join(tmpdir(), `truth-look-${process.pid}.json`);
  try {
    run([join(STORE, "bin", `${scorerOf(pack)}${EXE}`), "score", "--pack", packDir(pack.files), "--server", exe, "--content", contentDir(pack.content), "--only", names.join(","), "--out", out]);
    const { features } = JSON.parse(readFileSync(out, "utf8")) as Score;
    const wrong = Object.entries(features).filter(([, bad]) => bad !== null);
    for (const [name, bad] of wrong) console.log(`DIFFER ${name}: ${bad}`);
    console.log(`${names.join(", ")}: ${wrong.length} features differ (a quick look, not the score; ${((performance.now() - t0) / 1000).toFixed(1)} s)`);
    return 0;
  } finally {
    rmSync(out, { force: true });
  }
}

async function main(args: string[]): Promise<number> {
  const flag = (n: string) => (args.includes(n) ? args[args.indexOf(n) + 1] : undefined);
  const pack = JSON.parse(readFileSync(join(import.meta.dir, "pack.json"), "utf8")) as Pack;
  for (const d of ["servers", "scores"]) mkdirSync(join(STORE, d), { recursive: true });
  const family = flag("--family");
  if (family !== undefined) return look(family, flag("--server"), pack);
  const base = flag("--base");
  // The commit that brings the pack in has nothing before it to compare with.
  const compared = base !== undefined && Bun.spawnSync(["git", "cat-file", "-e", `${base}:truth/score.ts`], { cwd: ROOT, windowsHide: true, stderr: "ignore" }).exitCode === 0;
  if (compared && !existsSync(keptScore(sourceKey(base), pack))) await fetchScore(base, pack);
  // Reading scores that are already kept builds and plays nothing, so it waits for no one. The pack is checked either way.
  const allKept = [treeOf(), ...(compared ? [base] : [])].every((t) => existsSync(keptScore(sourceKey(t), pack)));
  const done = allKept ? () => {} : await turn();
  try {
    const mine = keptScore(sourceKey(treeOf()), pack);
    const plays = !existsSync(mine);
    if (plays) await serverHere();
    // Neither waiting for another score nor building the server is what a score takes.
    const t0 = performance.now();
    checkPack(pack);
    const now = await scoreTree(treeOf(), pack);
    const seconds = Math.round((performance.now() - t0) / 100) / 10;
    const why = flag("--why");
    if (why !== undefined) for (const [name, bad] of Object.entries(now.features)) if (name.includes(why)) console.log(bad === null ? `match  ${name}` : `DIFFER ${name}: ${bad}`);
    if (args.includes("--json")) {
      // A feature's first word is its family: joining, shows, state, answers, every, walks, makes.
      const features = Object.entries(now.features).map(([id, bad]) => ({ id, family: id.split(" ")[0], pass: bad === null }));
      console.log(JSON.stringify({ product: "OpenARK server", matched: now.matched, total: now.total, features }));
      return 0;
    }
    const said = `ARK server: ${now.matched} of ${now.total} recorded features match`;
    let lost: string[] = [];
    if (compared) {
      const was = await scoreTree(treeOf(base), pack);
      lost = Object.keys(now.features).filter((f) => was.features[f] === null && now.features[f] !== null);
      console.log(`${said}${lost.length ? ` (REFUSED: ${lost.length} that matched no longer do)` : ` (trunk: ${was.matched})`}`);
      for (const f of lost) console.log(`  LOST ${f}: ${now.features[f]}`);
    } else {
      console.log(said);
    }
    if (compared && plays) writeFileSync(join(STORE, LAST_LANDING), JSON.stringify({ matched: now.matched, total: now.total, seconds, at: new Date().toISOString() } satisfies Landing));
    console.error(`${seconds} s`);
    return lost.length ? 1 : 0;
  } finally {
    done();
  }
}

async function scoreTree(tree: string, pack: Pack): Promise<Score> {
  const key = sourceKey(tree);
  // A kept score needs no server (only the newest 40 builds stay).
  const said = score(existsSync(keptScore(key, pack)) ? "" : await build(tree, key), key, pack);
  copyFileSync(keptScore(key, pack), keptScore(anywhereKey(tree), pack));
  return said;
}

/** The server this checkout makes. */
export const serverHere = (): Promise<string> => build(treeOf(), sourceKey(treeOf()));

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)).catch((e: Error) => {
    console.error(`truth: ${e.message}`);
    return 2;
  }));
}

#!/usr/bin/env bun
// How much of the real ARK server this checkout's Blood server matches. Prints "ARK server: N of M recorded features match".
//
//   bun truth/score.ts                    what your change does, in seconds: plays a recording or two of what it touches and says
//                                         what is lost or won against trunk's score, which the merge queue keeps. Never refuses
//   bun truth/score.ts --why <text>       the full score, and       what each matching feature name still gets wrong
//   bun truth/score.ts --family <name> [--server <exe>]   a quick look at one family while you work on it: plays only its
//                                         recordings, beside anyone else's, on your own build when you name one. Not the score
//   bun truth/score.ts --json            the full score as one JSON line, every feature with its family, for HQ
//   bun truth/score.ts --base <commit>    also refuses (exit 1) any feature that commit matches and this checkout does not;
//                                         `door` runs this on every server change
//   bun truth/score.ts --help | -h         print this usage
//
// Sessions of the real game on the real server are replayed into the Blood server. Our own rig plays them by script, as one
// survivor on two saved worlds; no person is recorded. The recorder takes every name and address out of them and keeps
// them in our private store (tools/pack-store.ts); only their hashes are here (pack.json). The scorer is built from this
// checkout. What it is built from, and all of truth/, changes only in a pull request of its own (door.json `truthPack`).
import { createHash } from "node:crypto";
import { closeSync, copyFileSync, existsSync, mkdirSync, openSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const WINDOWS = process.platform === "win32";
/** Recording waits until a landing's score is this quick: until then that is the recorder's work. How good the score is does not
 *  matter: what players do that no recording has is not found by waiting for the rest to match. */
const LANDING_BAR_S = 60;

/** Why the real server is not to be recorded now, from the seconds the merge queue last took to play the pack. There is no way around it. */
export function whyNotRecord(seconds: number | null): string | null {
  if (seconds === null) return "the merge queue has not said yet how long its score took, so nobody knows whether it is under the bar";
  return seconds > LANDING_BAR_S ? `the merge queue's score takes ${seconds} s, ${(seconds - LANDING_BAR_S).toFixed(1)} s over the bar of ${LANDING_BAR_S} s` : null;
}
/** How the score says what playing it took. The recorder reads it in the queue's log. */
export const TOOK = /playing it took ([\d.]+) s/;

export const EXE = WINDOWS ? ".exe" : "";
/** Outside the checkout: the recordings and builds are shared by every checkout on a machine. */
export const ACCEPT = join(WINDOWS ? process.env.LOCALAPPDATA ?? tmpdir() : join(homedir(), ".local", "share"), "OpenARK-accept");
/** The recordings, and every scorer, server build and score so far. */
export const STORE = join(ACCEPT, "truth");
/** The game files of one pack, in a folder of their own: a new set never changes what an older checkout scores with. */
export const contentDir = (content: string): string => join(ACCEPT, "game-files", content.slice(0, 16));
/** The dedicated server's production CLI package (entry `blood_ark_server_bin.main`). */
export const SERVER_PACKAGE = "bin/blood-ark-server";
/** What a server build is made of: its package dependencies, including the shared frame and mod host. */
export const SOURCES = [SERVER_PACKAGE, "blood-ark-server", "blood-ark-core", "blood-ark-bpvm", "blood-ark-frame", "blood-ark-client/mod-host", "workspace.blood", "package.lock"];
/** What the scorer is built from. door.json locks all of it, so no change to the product can move what measures it. */
const SCORER = [
  "truth/openark-server", "games/evolved/ark-server-net", "games/evolved/ark-save", "games/evolved/ark-package", "games/evolved/ue-archive",
  ...["class_defaults", "net_layout", "net_record"].map((f) => `helpers/ark-contracts/src/${f}.rs`),
];

/** The recordings and the game files they are played with, by hash, and the name our private store keeps them under. */
export type Pack = { files: Record<string, string>; content: string; stored: string };
type Score = { matched: number; total: number; features: Record<string, string | null> };

export const sha256 = (b: string | Uint8Array): string => createHash("sha256").update(b).digest("hex");

export function filesUnder(dir: string, at = ""): string[] {
  return readdirSync(join(dir, at), { withFileTypes: true }).flatMap((e) => {
    const p = at ? `${at}/${e.name}` : e.name;
    return e.isDirectory() ? filesUnder(dir, p) : [p];
  }).sort();
}

/** The pack the recorder is making; staging copies it to a folder of its own. */
export const MAKING = join(STORE, "making");
/** Each pack keeps its own folder, so a checkout from before a new recording still scores with the pack it names. */
export const packDir = (files: Pack["files"]): string => join(STORE, "packs", sha256(JSON.stringify(Object.entries(files).sort())).slice(0, 16));

function run(cmd: string[], cwd = ROOT, env: Record<string, string> = {}): string {
  const r = Bun.spawnSync(cmd, { cwd, env: { ...process.env, ...env }, stderr: "pipe", windowsHide: true });
  if (r.exitCode !== 0) throw new Error(`${cmd.slice(0, 4).join(" ")} ${r.signalCode ? `was killed (${r.signalCode}${r.signalCode === "SIGKILL" ? ", most likely because this machine ran out of memory" : ""})` : "failed"}:\n${`${r.stdout}${r.stderr}`.trim().split("\n").slice(-15).join("\n")}`);
  return r.stdout.toString();
}

/** The files to score and to score with: a commit's, or this checkout's as they are, saved to git or not. */
export function treeOf(commit?: string): string {
  if (commit) return commit;
  const paths = [...SOURCES, ...SCORER];
  const changed = [
    ...run(["git", "diff", "--name-only", "--no-renames", "-z", "HEAD", "--", ...paths], ROOT).split("\0"),
    ...run(["git", "ls-files", "--others", "--exclude-standard", "-z", "--", ...paths], ROOT).split("\0"),
  ].filter((p) => p.length > 0);
  if (changed.length === 0) return run(["git", "rev-parse", "HEAD^{tree}"], ROOT).trim();
  const index = join(tmpdir(), `truth-index-${process.pid}`);
  try {
    const env = { GIT_INDEX_FILE: index };
    run(["git", "read-tree", "HEAD"], ROOT, env);
    if (changed.length > 500) run(["git", "add", "-A", "--", ...paths], ROOT, env);
    else run(["git", "add", "-A", "--", ...changed], ROOT, env);
    return run(["git", "write-tree"], ROOT, env).trim();
  } finally {
    rmSync(index, { force: true });
  }
}

const listed = (tree: string): string => run(["git", "ls-tree", "-r", tree, "--", ...SOURCES]).split("\n").filter((l) => /\.(blood|c|h|lock)$/.test(l) && !l.endsWith("_tests.blood")).join("\n");

/** Names a server by what it is built from and the compiler that builds it, which is another program on Windows than on Linux. */
export const sourceKey = (tree: string): string => sha256(listed(tree) + run(["blood", "--version"])).slice(0, 20);

let built: string | undefined;
let scorerId: string | undefined;
/** Names the scorer binary from its source and compiler without building it. */
const scorerKey = (): string => (scorerId ??= sha256(run(["git", "ls-tree", "-r", treeOf(), "--", ...SCORER]) + run(["rustc", "--version"], join(import.meta.dir, "openark-server"))).slice(0, 20));
const scorerPath = (key: string): string => join(STORE, "bin", `scorer-${key}${EXE}`);
/** The scorer this checkout holds, built once from its source and kept by it. */
export const scorer = (): string => (built ??= buildScorer());

function buildScorer(): string {
  const key = scorerKey();
  const kept = scorerPath(key);
  if (existsSync(kept)) return kept;
  console.error("building the scorer (this source has not been built before)");
  const target = join(STORE, "scorer");
  run(["compute", "--here", "--", "cargo", "build", "--release", "--locked"], join(import.meta.dir, "openark-server"), { CARGO_TARGET_DIR: target });
  mkdirSync(join(STORE, "bin"), { recursive: true });
  const fresh = join(STORE, "bin", `new-${process.pid}${EXE}`);
  copyFileSync(join(target, "release", `openark-server-truth${EXE}`), fresh);
  renameSync(fresh, kept);
  return kept;
}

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
  run(["compute", "--here", "--", "blood", "build", "-o", fresh.replaceAll("\\", "/")], join(source, SERVER_PACKAGE));
  renameSync(fresh, kept);
  // The newest builds are the ones trunk and its open branches score with.
  newest(join(STORE, "servers"), 40);
  return kept;
}

/** Keeps only the newest `count` files of a folder. */
function newest(dir: string, count: number): void {
  const old = readdirSync(dir).map((f) => ({ f, at: statSync(join(dir, f)).mtimeMs })).sort((a, b) => b.at - a.at).slice(count);
  for (const { f } of old) rmSync(join(dir, f), { force: true });
}

/** A score belongs to one build, one pack and one scorer, so it is the same every time and kept. */
export const keptScore = (key: string, pack: Pack): string => join(STORE, "scores", `${key}-${sha256(JSON.stringify([pack.files, pack.content, scorerPath(scorerKey())])).slice(0, 12)}.json`);

function score(server: string, key: string, pack: Pack): Score {
  const kept = keptScore(key, pack);
  if (!existsSync(kept)) {
    run([scorer(), "score", "--pack", packDir(pack.files), "--server", server, "--content", contentDir(pack.content), "--content-hash", pack.content, "--out", `${kept}.new`]);
    renameSync(`${kept}.new`, kept);
  }
  return JSON.parse(readFileSync(kept, "utf8")) as Score;
}

/** Refuses to score with anything but the recordings this checkout names. */
function checkPack(pack: Pack): void {
  const dir = packDir(pack.files);
  if (!existsSync(dir)) throw new Error(`the recordings are not on this machine (${dir}): bash tools/server-box.sh fetches them`);
  const here = Object.fromEntries(filesUnder(dir).map((f) => [f, sha256(readFileSync(join(dir, f)))]));
  const wrong = [...new Set([...Object.keys(pack.files), ...Object.keys(here)])].filter((f) => pack.files[f] !== here[f]);
  if (wrong.length) throw new Error(`REFUSED: the recordings are not the ones pack.json names: ${wrong.join(", ")}`);
  if (!existsSync(contentDir(pack.content))) throw new Error(`the game files are not on this machine (${contentDir(pack.content)}): bash tools/server-box.sh fetches them`);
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

/** Plays only `names`. Stock stands in for the other recordings, so this is no score. Kept: asked twice, or by two at once, it is played once. */
async function playOnly(names: string[], exe: string, pack: Pack): Promise<Score> {
  const asked = sha256(JSON.stringify([sha256(readFileSync(exe)), scorerPath(scorerKey()), pack.files, pack.content, names])).slice(0, 24);
  const dir = join(STORE, "looks");
  const kept = join(dir, `${asked}.json`);
  mkdirSync(dir, { recursive: true });
  const done = existsSync(kept) ? () => {} : await turn(`turn-${asked}`);
  try {
    if (!existsSync(kept)) {
      run([scorer(), "score", "--pack", packDir(pack.files), "--server", exe, "--content", contentDir(pack.content), "--only", names.join(","), "--out", `${kept}.new`]);
      renameSync(`${kept}.new`, kept);
      newest(dir, 100);
    }
    return JSON.parse(readFileSync(kept, "utf8")) as Score;
  } finally {
    done();
  }
}

/** What one family still gets wrong, in seconds. */
async function look(family: string, server: string | undefined, pack: Pack): Promise<number> {
  const t0 = performance.now();
  const names = recordingsOf(family, pack);
  const { features } = await playOnly(names, server ? resolve(server) : await serverHere(), pack);
  const wrong = Object.entries(features).filter(([, bad]) => bad !== null);
  for (const [name, bad] of wrong) console.log(`DIFFER ${name}: ${bad}`);
  console.log(`${names.join(", ")}: ${wrong.length} features differ (a quick look, not the score; ${((performance.now() - t0) / 1000).toFixed(1)} s)`);
  return 0;
}

/** What the merge queue keeps on the `score` branch of each trunk commit it made. */
type Published = { commit: string; matched: number; total: number; passed: string[] };

const git = (...args: string[]): string | null => {
  const r = Bun.spawnSync(["git", ...args], { cwd: ROOT, stderr: "ignore", windowsHide: true });
  return r.exitCode === 0 ? r.stdout.toString().trim() : null;
};

/** Trunk's kept score of the newest commit that this checkout has in its history. */
function published(): Published | null {
  git("fetch", "-q", "--depth", "60", "origin", "+refs/heads/score:refs/remotes/origin/score");
  for (const at of git("log", "--format=%H", "origin/score")?.split("\n") ?? []) {
    const score = JSON.parse(git("show", `${at}:score.json`) ?? "null") as Published | null;
    if (score?.passed && git("merge-base", "--is-ancestor", score.commit, "HEAD") !== null) return score;
  }
  return null;
}

/** A name's words in small letters: `ServerCraftItem` is server, craft, item. */
const words = (text: string): string[] => (text.match(/[A-Z]?[a-z]{2,}|[A-Z]{2,}(?![a-z])/g) ?? []).map((w) => w.toLowerCase());
/** `taming` and `tame`, `crafted` and `crafting`: one thing. */
const stem = (word: string): string => word.replace(/(ing|ed|es|e|s)$/, "");

/**
 * The scenes a change is about, at most two: those its changed lines and their functions name (`craft_queue` is about `crafting`),
 * or whose requests they name whole (`answers ServerCraftItem (station)`); one that many scenes send says little. With none, `walk`.
 */
export function scenesOf(diff: string, features: string[], scenes: string[]): string[] {
  const said = new Map<string, number>();
  const count = (w: string) => said.set(w, (said.get(w) ?? 0) + 1);
  for (const line of diff.split("\n")) {
    if (!/^(@@|\+\+\+|[+-](?![+-]))/.test(line)) continue;
    for (const w of new Set([...words(line).map(stem), ...(line.match(/\bServer[A-Z]\w+/g) ?? [])])) count(w);
  }
  const sends = new Map<string, string[]>();
  for (const f of features) {
    const [, request, scene] = /^answers (\w+) \(([\w-]+)\)$/.exec(f) ?? [];
    if (request && scene) sends.set(request, [...(sends.get(request) ?? []), scene]);
  }
  const weight = (s: string) => (said.get(stem(s)) ?? 0) + [...sends].reduce((n, [request, by]) => n + (by.includes(s) ? (said.get(request) ?? 0) / by.length : 0), 0);
  const best = scenes.map((s) => ({ s, n: weight(s) })).filter(({ n }) => n >= 1).sort((a, b) => b.n - a.n);
  // A second one only when it is about as near as the first.
  return best.length ? best.filter(({ n }, i) => i < 2 && n * 3 >= best[0]!.n).map(({ s }) => s) : ["walk"];
}

/** The plain command. Trunk is not played: the queue keeps what it matches. It plays every recording itself before a merge, so nothing is refused here. */
async function change(pack: Pack): Promise<number> {
  const t0 = performance.now();
  const trunk = published();
  if (!trunk) {
    console.log("no kept score of a trunk commit this checkout has: merge trunk, or name a family (--family)");
    return 0;
  }
  const count = `trunk at ${trunk.commit.slice(0, 9)} matches ${trunk.matched} of ${trunk.total}`;
  const tree = treeOf();
  if (listed(tree) === listed(trunk.commit)) {
    console.log(`ARK server: nothing it is built from has changed, so the score is trunk's (${count})`);
    return 0;
  }
  const key = sourceKey(tree);
  const kept = keptScore(key, pack);
  let names: string[] = [];
  let now: Score;
  if (existsSync(kept)) now = JSON.parse(readFileSync(kept, "utf8")) as Score;
  else {
    const scenes = [...new Set(Object.keys(pack.files).flatMap((f) => /^sessions\/([^/]+)-take1\/stock\.jsonl$/.exec(f)?.[1] ?? []))].sort();
    names = scenesOf(run(["git", "diff", "-U0", trunk.commit, tree, "--", ...SOURCES]), trunk.passed, scenes).map((s) => `${s}-take1`);
    now = await playOnly(names, await build(tree, key), pack);
  }
  const was = new Set(trunk.passed);
  const lost = Object.entries(now.features).filter(([f, bad]) => bad !== null && was.has(f));
  const wrong = Object.entries(now.features).filter(([f, bad]) => bad !== null && !was.has(f));
  // Where stock stood in, a feature matches by itself: only what a whole score says is won.
  const won = names.length ? [] : Object.entries(now.features).filter(([f, bad]) => bad === null && !was.has(f)).map(([f]) => f);
  for (const [f, bad] of wrong) console.log(`DIFFER ${f}: ${bad}`);
  for (const f of won) console.log(`  won ${f}`);
  for (const [f, bad] of lost) console.log(`  LOST ${f}: ${bad}`);
  const what = names.length ? `played ${names.join(" and ")}, which this change is nearest to (another: --family)` : `${now.matched} of ${now.total} recorded features match, ${won.length} won`;
  console.log(`ARK server: ${what}: ${lost.length} lost, ${wrong.length} wrong as on trunk (${count}). The queue plays the rest (${((performance.now() - t0) / 1000).toFixed(1)} s)`);
  return 0;
}

const USAGE = `usage: bun truth/score.ts [options]
  --json                         the full score as one JSON line
  --why <text>                   the full score, and what each matching feature still gets wrong
  --base <commit>                also refuse any feature that commit matches and this checkout does not
  --family <name>                a quick look at one family
  --server <exe>                 with --family, use this server build instead of building this checkout
  -h, --help                     show this help`;

type Options = { json: boolean; why?: string; base?: string; family?: string; server?: string };

/** Reads the whole command line before any file, cache or tool is touched. */
export function parseArgs(args: string[]): Options | "help" {
  if (args.includes("--help") || args.includes("-h")) return "help";
  const options: Options = { json: false };
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--json") {
      options.json = true;
      continue;
    }
    if (arg === "--why" || arg === "--base" || arg === "--family" || arg === "--server") {
      const value = args[++i];
      if (value === undefined || value === "" || value.startsWith("-")) throw new Error(`${arg} needs a value`);
      if (arg === "--why") options.why = value;
      else if (arg === "--base") options.base = value;
      else if (arg === "--family") options.family = value;
      else options.server = value;
      continue;
    }
    if (arg.startsWith("-")) throw new Error(`unknown option: ${arg}`);
    throw new Error(`unexpected argument: ${arg}`);
  }
  if (options.server !== undefined && options.family === undefined) throw new Error("--server needs --family");
  if (options.family !== undefined && (options.json || options.base !== undefined || options.why !== undefined)) {
    throw new Error("--family cannot be combined with --json, --base or --why");
  }
  return options;
}

/** For wrappers: prints help (0) or the usage error (2); 3 means the arguments are valid and scoring should run. */
export function cliPreflight(args: string[]): number {
  try {
    const parsed = parseArgs(args);
    if (parsed === "help") {
      console.log(USAGE);
      return 0;
    }
    return 3;
  } catch (e) {
    console.error(`truth: ${(e as Error).message}`);
    return 2;
  }
}

async function main(args: string[]): Promise<number> {
  const parsed = parseArgs(args);
  if (parsed === "help") {
    console.log(USAGE);
    return 0;
  }
  const { json, why, base, family, server } = parsed;
  const pack = JSON.parse(readFileSync(join(import.meta.dir, "pack.json"), "utf8")) as Pack;
  for (const d of ["servers", "scores"]) mkdirSync(join(STORE, d), { recursive: true });
  if (family !== undefined) return look(family, server, pack);
  if (!json && base === undefined && why === undefined) return change(pack);
  // The commit that brings the pack in has nothing before it to compare with.
  const compared = base !== undefined && Bun.spawnSync(["git", "cat-file", "-e", `${base}:truth/score.ts`], { cwd: ROOT, windowsHide: true, stderr: "ignore" }).exitCode === 0;
  const currentTree = treeOf();
  const currentKey = sourceKey(currentTree);
  const baseTree = compared ? base! : undefined;
  const baseKey = baseTree === undefined ? undefined : sourceKey(baseTree);
  // Reading scores that are already kept builds and plays nothing, so it waits for no one. The pack is checked either way.
  const allKept = [currentKey, ...(baseKey === undefined ? [] : [baseKey])].every((k) => existsSync(keptScore(k, pack)));
  const done = allKept ? () => {} : await turn();
  try {
    const mine = keptScore(currentKey, pack);
    const plays = !existsSync(mine);
    if (plays) await build(currentTree, currentKey);
    // Neither waiting for another score nor building the server is what a score takes.
    const t0 = performance.now();
    checkPack(pack);
    const now = await scoreTree(currentTree, pack, currentKey);
    const seconds = Math.round((performance.now() - t0) / 100) / 10;
    if (why !== undefined) for (const [name, bad] of Object.entries(now.features)) if (name.includes(why)) console.log(bad === null ? `match  ${name}` : `DIFFER ${name}: ${bad}`);
    if (json) {
      // A feature's first word is its family: joining, shows, state, answers, every, walks, makes.
      const features = Object.entries(now.features).map(([id, bad]) => ({ id, family: id.split(" ")[0], pass: bad === null }));
      console.log(JSON.stringify({ product: "OpenARK server", matched: now.matched, total: now.total, features }));
      return 0;
    }
    const said = `ARK server: ${now.matched} of ${now.total} recorded features match`;
    let lost: string[] = [];
    if (compared) {
      const was = await scoreTree(baseTree!, pack, baseKey!);
      lost = Object.keys(now.features).filter((f) => was.features[f] === null && now.features[f] !== null);
      console.log(`${said}${lost.length ? ` (REFUSED: ${lost.length} that matched no longer do)` : ` (trunk: ${was.matched})`}`);
      for (const f of lost) console.log(`  LOST ${f}: ${now.features[f]}`);
    } else {
      console.log(said);
    }
    if (plays) console.error(`playing it took ${seconds} s`);
    return lost.length ? 1 : 0;
  } finally {
    done();
  }
}

async function scoreTree(tree: string, pack: Pack, key = sourceKey(tree)): Promise<Score> {
  // A kept score needs no server (only the newest 40 builds stay).
  return score(existsSync(keptScore(key, pack)) ? "" : await build(tree, key), key, pack);
}

/** The server this checkout makes. */
export const serverHere = (): Promise<string> => {
  const tree = treeOf();
  return build(tree, sourceKey(tree));
};

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)).catch((e: Error) => {
    console.error(`truth: ${e.message}`);
    return 2;
  }));
}

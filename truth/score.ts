#!/usr/bin/env bun
// How much of the real ARK server this checkout's Blood server matches. Prints "ARK server: N of M recorded features match".
//
//   bun truth/score.ts                    the score
//   bun truth/score.ts --why <text>       what each matching feature name still gets wrong
//   bun truth/score.ts --json            the score as one JSON line, every feature with its family, for HQ
//   bun truth/score.ts --base <commit>    also refuses (exit 1) any feature that commit matches and this checkout does not;
//                                         `door` runs this on every server change
//
// Sessions of the real game on the real server are replayed into the Blood server. The recorder takes every name and address
// out of them before it signs, and puts them on the PC and the build runners; only their hashes are here (pack.json).
// `door` refuses a change to truth/ that the recorder did not sign.
import { createHash } from "node:crypto";
import { closeSync, existsSync, mkdirSync, openSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const WINDOWS = process.platform === "win32";
export const EXE = WINDOWS ? ".exe" : "";
/** Where the recorder puts it on a runner too, so it does not follow a test's own LOCALAPPDATA. */
export const ACCEPT = join(WINDOWS ? process.env.LOCALAPPDATA ?? tmpdir() : join(homedir(), ".local", "share"), "OpenARK-accept");
/** The recordings, the scorer that reads them, and every server build and score so far. */
export const STORE = join(ACCEPT, "truth");
export const CONTENT = join(ACCEPT, "server-content");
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

/** The game files the server reads, by name and size: hashing their 2 GB would take longer than the replay. */
export function contentPrint(): string {
  return sha256(filesUnder(CONTENT).map((f) => `${f} ${statSync(join(CONTENT, f)).size}`).join("\n"));
}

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

/** Names a server by what it is built from, so the same sources anywhere are the same server. */
function sourceKey(tree: string): string {
  const listed = run(["git", "ls-tree", "-r", tree, "--", ...SOURCES]).split("\n").filter((l) => /\.(blood|c|h|lock)$/.test(l) && !l.endsWith("_tests.blood"));
  return sha256(listed.join("\n") + run(["blood", "--version"])).slice(0, 20);
}

/** One score at a time: they share the build store, and two would slow each other past the limit. */
async function turn(): Promise<() => void> {
  const lock = join(STORE, "turn");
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
      else if (!told) { console.error("another score is running; waiting for it"); told = true; }
    }
  }
}

/** The server built from `tree`, kept by what it was built from. */
function build(tree: string, key: string): string {
  const kept = join(STORE, "servers", `${key}${EXE}`);
  if (existsSync(kept)) return kept;
  console.error("building the server (this source has not been scored before)");
  // Always the same folder: a Blood store builds only the folder it was made in, and there a change rebuilds only itself.
  const source = join(STORE, "source");
  mkdirSync(source, { recursive: true });
  run(["git", `--work-tree=${source}`, "read-tree", "--reset", "-u", tree], ROOT, { GIT_INDEX_FILE: join(STORE, "source.index") });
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

function score(server: string, key: string, pack: Pack): Score {
  // A score belongs to one build and one pack, so it is the same every time and kept.
  const kept = join(STORE, "scores", `${key}-${sha256(JSON.stringify(pack)).slice(0, 12)}.json`);
  if (!existsSync(kept)) {
    run([join(STORE, "bin", `${scorerOf(pack)}${EXE}`), "score", "--pack", packDir(pack.files), "--server", server, "--content", CONTENT, "--out", `${kept}.new`]);
    renameSync(`${kept}.new`, kept);
  }
  return JSON.parse(readFileSync(kept, "utf8")) as Score;
}

/** Refuses to score with anything but what the recorder signed. */
function checkPack(pack: Pack): void {
  const dir = packDir(pack.files);
  if (!existsSync(dir)) throw new Error(`the recordings are not on this machine (${dir}): bun truth/record.ts share, on the recorder's PC, puts them there`);
  const here = Object.fromEntries(filesUnder(dir).map((f) => [f, sha256(readFileSync(join(dir, f)))]));
  const wrong = [...new Set([...Object.keys(pack.files), ...Object.keys(here)])].filter((f) => pack.files[f] !== here[f]);
  if (wrong.length) throw new Error(`REFUSED: the recordings are not the ones the recorder signed: ${wrong.join(", ")}`);
  const exe = join(STORE, "bin", `${scorerOf(pack)}${EXE}`);
  if (!existsSync(exe) || sha256(readFileSync(exe)) !== scorerOf(pack)) throw new Error("REFUSED: the scorer is not the one the recorder signed");
  if (contentPrint() !== pack.content) throw new Error(`REFUSED: the game files in ${CONTENT} are not the ones the recorder signed`);
}

async function main(args: string[]): Promise<number> {
  const flag = (n: string) => (args.includes(n) ? args[args.indexOf(n) + 1] : undefined);
  const pack = JSON.parse(readFileSync(join(import.meta.dir, "pack.json"), "utf8")) as Pack;
  for (const d of ["servers", "scores"]) mkdirSync(join(STORE, d), { recursive: true });
  const t0 = performance.now();
  const done = await turn();
  try {
    checkPack(pack);
    const now = scoreTree(treeOf(), pack);
    const why = flag("--why");
    if (why !== undefined) for (const [name, bad] of Object.entries(now.features)) if (name.includes(why)) console.log(bad === null ? `match  ${name}` : `DIFFER ${name}: ${bad}`);
    if (args.includes("--json")) {
      // A feature's first word is its family: joining, shows, state, answers, every, walks, makes.
      const features = Object.entries(now.features).map(([id, bad]) => ({ id, family: id.split(" ")[0], pass: bad === null }));
      console.log(JSON.stringify({ product: "OpenARK server", matched: now.matched, total: now.total, features }));
      return 0;
    }
    const said = `ARK server: ${now.matched} of ${now.total} recorded features match`;
    const base = flag("--base");
    let lost: string[] = [];
    // The commit that brings the pack in has nothing before it to compare with.
    if (base && Bun.spawnSync(["git", "cat-file", "-e", `${base}:truth/score.ts`], { cwd: ROOT, windowsHide: true, stderr: "ignore" }).exitCode === 0) {
      const was = scoreTree(treeOf(base), pack);
      lost = Object.keys(now.features).filter((f) => was.features[f] === null && now.features[f] !== null);
      console.log(`${said}${lost.length ? ` (REFUSED: ${lost.length} that matched no longer do)` : ` (trunk: ${was.matched})`}`);
      for (const f of lost) console.log(`  LOST ${f}: ${now.features[f]}`);
    } else {
      console.log(said);
    }
    console.error(`${((performance.now() - t0) / 1000).toFixed(1)} s`);
    return lost.length ? 1 : 0;
  } finally {
    done();
  }
}

function scoreTree(tree: string, pack: Pack): Score {
  const key = sourceKey(tree);
  return score(build(tree, key), key, pack);
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)).catch((e: Error) => {
    console.error(`truth: ${e.message}`);
    return 2;
  }));
}

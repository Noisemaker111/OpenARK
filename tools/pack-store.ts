#!/usr/bin/env bun
// Keeps what the recorded score plays where a GitHub runner can read it and nobody outside can: the recordings and the list of
// game files (and, for a pack that still names one, its built scorer), on a ref of our private tokens-and-context repo that no ordinary clone fetches.
// No game file goes there: the runner downloads those from Steam (runner-content.sh).
//
//   bun tools/pack-store.ts push             after `record.ts stage`: stores this checkout's recordings, new ones only
//   bun tools/pack-store.ts ref [<commit>]   the ref that holds this checkout's pack, or a commit's
//   bun tools/pack-store.ts place <dir>      on a runner: puts a fetched ref's recordings and scorer where score.ts reads them
//   bun tools/pack-store.ts game <dir> <server>  on a runner: links the listed game files out of a downloaded server
import { createHash } from "node:crypto";
import { chmodSync, cpSync, existsSync, linkSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { contentDir, filesUnder, packDir, STORE, type Pack } from "../truth/score.ts";

const ROOT = resolve(import.meta.dir, "..");
const STORE_REPO = "https://github.com/Noisemaker111/tokens-and-context.git";

function git(cwd: string, ...args: string[]): string {
  const r = Bun.spawnSync(["git", ...args], { cwd, stderr: "pipe", windowsHide: true });
  if (r.exitCode !== 0) throw new Error(`git ${args[0]}: ${r.stderr.toString().trim().slice(-300)}`);
  return r.stdout.toString();
}

const packAt = (commit?: string): Stored => JSON.parse(commit ? git(ROOT, "show", `${commit}:truth/pack.json`) : readFileSync(join(ROOT, "truth", "pack.json"), "utf8")) as Stored;
/** A pack names the recordings it is stored as, so a change of the scorer alone stores nothing. One from before it did is named by all it says. */
type Stored = Pack & { stored?: string; linuxScorer?: string };
export const refOf = (pack: Stored): string => `refs/openark-pack/${pack.stored ?? createHash("sha256").update(JSON.stringify(pack)).digest("hex").slice(0, 16)}`;

function push(): void {
  const pack = packAt();
  const out = mkdtempSync(join(tmpdir(), "pack-store-"));
  try {
    cpSync(packDir(pack.files), join(out, "pack"), { recursive: true });
    if (pack.linuxScorer) cpSync(join(STORE, "bin", pack.linuxScorer), join(out, "scorer"));
    cpSync(join(ROOT, "truth", "pack.json"), join(out, "pack.json"));
    writeFileSync(join(out, "game-files.list"), filesUnder(contentDir(pack.content)).join("\n") + "\n");
    git(out, "init", "-q");
    git(out, "-c", "core.autocrlf=false", "add", "-A", "-f");
    git(out, "-c", "user.name=pack-store", "-c", "user.email=pack-store@localhost", "commit", "-qm", "recordings and game file list of one pack");
    git(out, "push", "-q", "-f", STORE_REPO, `HEAD:${refOf(pack)}`);
    console.log(`stored ${refOf(pack)}`);
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
}

function place(from: string): void {
  const pack = JSON.parse(readFileSync(join(from, "pack.json"), "utf8")) as Stored;
  cpSync(join(from, "pack"), packDir(pack.files), { recursive: true });
  if (!pack.linuxScorer) return;
  const scorer = join(STORE, "bin", pack.linuxScorer);
  mkdirSync(dirname(scorer), { recursive: true });
  cpSync(join(from, "scorer"), scorer);
  chmodSync(scorer, 0o755);
}

/** A file that is not there is left out and named: the scorer then refuses the content, which is the truth. */
function game(from: string, server: string): void {
  const to = contentDir((JSON.parse(readFileSync(join(from, "pack.json"), "utf8")) as Pack).content);
  const missing: string[] = [];
  for (const f of readFileSync(join(from, "game-files.list"), "utf8").split("\n").filter(Boolean)) {
    if (!existsSync(join(server, f))) {
      missing.push(f);
      continue;
    }
    mkdirSync(dirname(join(to, f)), { recursive: true });
    if (!existsSync(join(to, f))) linkSync(join(server, f), join(to, f));
  }
  if (missing.length) console.log(`${missing.length} listed game files are not in the download, such as ${missing.slice(0, 10).join(", ")}`);
}

if (import.meta.main) {
  const [verb, arg, server] = process.argv.slice(2);
  if (verb === "push") push();
  else if (verb === "ref") console.log(refOf(packAt(arg)));
  else if (verb === "place" && arg) place(arg);
  else if (verb === "game" && arg && server) game(arg, server);
  else throw new Error("usage: bun tools/pack-store.ts push | ref [<commit>] | place <dir> | game <dir> <server>");
}

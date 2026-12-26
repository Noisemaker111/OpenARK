#!/usr/bin/env bun
// windows-only: the real game and the recordings as they were made stay on this PC.
// The recorder: the only thing that starts the real ARK, and the only thing that can change what the server is scored on.
//
//   bun truth/record.ts stock open <scene> | join | play | close | quit   records the real game on the real server: hidden, on a
//                                                              throwaway copy of the pack's world, never while Jon plays
//   bun truth/record.ts client up|restart|ab|capture [<options>]   the same for what the real game draws: the hidden
//                                                              rig game (rig.ts), or parity-capture.ts
//   bun truth/record.ts cut <recording dir> <name> <seconds>   puts the play of a pulled recording in the pack as <name>
//   bun truth/record.ts cut <recording dir> <name> <seconds> held   leaves it out of the pack, for the signer to hold out
//   bun truth/record.ts held <folder>                          how many of a folder's held-out features this checkout's server
//                                                              matches; only the signer's account can read that folder
//   bun truth/record.ts stage                                  takes the people out of the pack (names.txt beside it lists them),
//                                                              checks it, builds its scorer, writes the manifest to sign, and
//                                                              shares them
//   bun truth/record.ts stage <scene> ...                      the same, with only those scenes' takes new: trunk's recordings
//                                                              of every other scene stay
//   bun truth/record.ts stage scorer                           the same for a scorer that plays trunk's recordings as they are
//   bun truth/record.ts share                                  puts the staged pack, scorer and game files on every build
//                                                              runner that lacks them (stage does this too)
//
// `door` lets a change to truth/ in only with the signature of truth/manifest. Nothing here can make one: the key is in a folder this
// account cannot open, and Jon approves each signature (tokens-and-context tools/sign-truth-pack.ps1).
import { copyFileSync, cpSync, existsSync, linkSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, relative, resolve } from "node:path";
import { refuseWhilePlaying } from "../tools/net.ts";
import { ACCEPT, contentDir, filesUnder, LAST_LANDING, type Landing, MAKING, type Pack, packDir, serverHere, sha256, STORE, whyNotRecord } from "./score.ts";

const ROOT = resolve(import.meta.dir, "..");
const PACK = MAKING;
/** The real server's own files for the next pack: the Island, the recorded mods, and what those and the saved worlds refer to. */
/** The last recordings all made with our own add-on loaded, which is what the scenes recorded again without it are compared with. */
const WITH_ADDON = join(STORE, "packs", "fd5f0baa7823e57a");
const NEXT_CONTENT = join(ACCEPT, "game-files", "making");
/** Everything the signature covers besides itself. */
const LOCKED = ["truth"];

function run(cmd: string[], cwd = ROOT): string {
  const r = Bun.spawnSync(cmd, { cwd, stderr: "inherit", windowsHide: true });
  if (r.exitCode !== 0) throw new Error(`${cmd.slice(0, 4).join(" ")} failed`);
  return r.stdout.toString();
}

const LINUX = "x86_64-unknown-linux-musl";

/** Where `cargo build` leaves the scorer. */
const BUILT = join(ROOT, "target", "release", "openark-server-truth.exe");

/** The scorer for this PC, or one static file any Linux runner can run. Built once from the same source, and kept. */
function scorer(linux = false): string {
  const crate = join(import.meta.dir, "openark-server");
  const meta = JSON.parse(run(["cargo", "metadata", "--format-version", "1", "--offline"], crate)) as { target_directory: string; packages: { source: string | null; manifest_path: string }[] };
  // Every crate of ours it is made of, and the lock file for the rest.
  const ours = meta.packages.filter((p) => p.source === null).map((p) => dirname(p.manifest_path)).sort();
  const files = ours.flatMap((dir) => run(["git", "ls-files", "-co", "--exclude-standard"], dir).trim().split("\n").map((f) => join(dir, f))).filter((f) => existsSync(f));
  const key = sha256(files.map((f) => `${relative(ROOT, f)} ${sha256(readFileSync(f))}`).join("\n") + run(["rustc", "--version"], crate)).slice(0, 20);
  const kept = join(STORE, "bin", `built-${key}${linux ? "" : ".exe"}`);
  if (existsSync(kept)) return kept;
  run(["compute", "--here", "--need", "local", "--", "cargo", "build", "--release", ...(linux ? ["--target", LINUX] : [])], crate);
  mkdirSync(dirname(kept), { recursive: true });
  copyFileSync(linux ? join(meta.target_directory, LINUX, "release", "openark-server-truth") : join(meta.target_directory, "release", "openark-server-truth.exe"), `${kept}.new`);
  renameSync(`${kept}.new`, kept);
  return kept;
}

/** Recordings held out wait here, never shared, until the signer moves them to the folder its key is in. */
const HELD = join(STORE, "raw", "to-hold-out");

function cut(from: string, name: string, seconds: string, held = false): void {
  if (held) for (const part of ["world", "worlds", "settings", "mods.txt"]) cpSync(join(MAKING, part), join(HELD, part), { recursive: true });
  const to = join(held ? HELD : PACK, "sessions", name);
  if (!/^[a-z0-9-]+$/.test(name) || existsSync(to)) throw new Error(`${name}: a new name in lower case`);
  if (existsSync(join(from, "after.txt")) !== name.endsWith("-after")) throw new Error(`${name}: a recording made after a restart, and only that, is called <the first half>-after`);
  mkdirSync(to, { recursive: true });
  run([existsSync(BUILT) ? BUILT : scorer(), "cut", join(from, "stock.jsonl"), seconds, join(to, "stock.jsonl")]);
  copyFileSync(join(from, "net-layout.txt"), join(to, "net-layout.txt"));
  // Which world it started from, when that is not the pack's first one.
  if (existsSync(join(from, "world.txt"))) copyFileSync(join(from, "world.txt"), join(to, "world.txt"));
  // The second half of a restart goes with its first half: `save-take1-after` with `save-take1`.
  if (name.endsWith("-after")) writeFileSync(join(to, "after.txt"), `${name.slice(0, -"-after".length)}\n`);
  if (held) cpSync(from, join(HELD, `raw-${name}`), { recursive: true });
  console.log(held ? `${name} waits in ${HELD} for the signer` : `${name} is in the pack; stage it next`);
}

/** How this checkout's server does on the recordings held out. What it gets wrong there is not said, not even by name. */
async function held(folder: string): Promise<void> {
  const out = join(folder, "score.json");
  run([scorer(), "score", "--pack", folder, "--server", await serverHere(), "--content", NEXT_CONTENT, "--out", out]);
  const { matched, total } = JSON.parse(readFileSync(out, "utf8")) as { matched: number; total: number };
  console.log(`held out: ${matched} of ${total} recorded features match`);
}

const SSH = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"];

/** The accounts on a machine that score: agents work as one and the merge queue as another, each with files of its own. */
function accounts(runner: string): string[] {
  const asked = Bun.spawnSync([...SSH, runner, 'd=.local/share/OpenARK-accept/truth/packs; { test -d "$HOME/$d" && id -un; for h in /home/*; do sudo -n test -d "$h/$d" 2>/dev/null && sudo -n stat -c %U "$h/$d"; done; } | sort -u'], { windowsHide: true });
  const found = asked.stdout.toString().split("\n").filter((a) => /^[a-z_][a-z0-9_-]*$/.test(a));
  if (!found.length) throw new Error(`${runner}: no account there scores, or it did not answer: ${asked.stderr.toString().trim().slice(-200)}`);
  return found;
}

/** Sends what a runner lacks of `files` (paths under ACCEPT). A file is the same when its name and size are; the scorer hashes the rest. */
async function send(runner: string, account: string, files: string[]): Promise<string> {
  const there = "$HOME/.local/share/OpenARK-accept";
  const asDoor = (cmd: string) => `if [ "$(id -un)" = ${account} ]; then exec bash -c '${cmd}'; else cd / && exec sudo -n -u ${account} -H bash -c '${cmd}'; fi`;
  const ssh = [...SSH, runner];
  const lacks = (): string[] => {
    const listed = Bun.spawnSync([...ssh, asDoor(`mkdir -p "${there}" && cd "${there}" && find . -type f -printf "%P %s\\n"`)], { windowsHide: true });
    if (listed.exitCode !== 0) throw new Error(`${runner} did not answer: ${listed.stderr.toString().trim().slice(-200)}`);
    const has = new Set(listed.stdout.toString().split("\n"));
    return files.filter((f) => !has.has(`${f} ${statSync(join(ACCEPT, f)).size}`));
  };
  // A server can say hundreds of packets in one tick. A socket only holds them where the machine lets it; elsewhere a session that
  // lost some is played again.
  Bun.spawnSync([...ssh, "[ $(cat /proc/sys/net/core/rmem_max) -ge 16777216 ] || echo net.core.rmem_max=16777216 | sudo -n tee /etc/sysctl.d/60-truth-replay.conf >/dev/null && sudo -n sysctl -qp /etc/sysctl.d/60-truth-replay.conf"], { windowsHide: true });
  let missing = lacks();
  // Every build runner has the real server's own files (door.json `runnerNeeds`), so the game's come from there.
  const game = /^game-files\/[^/]+\//.exec(files.find((f) => f.startsWith("game-files/")) ?? "")?.[0] ?? "game-files/";
  const theirs = missing.filter((f) => f.startsWith(game)).map((f) => f.slice(game.length));
  if (theirs.length) {
    const copy = Bun.spawn([...ssh, asDoor(`mkdir -p "${there}/${game}" && cd /srv/ark/server && xargs -d "\\n" cp --parents -t "${there}/${game}"`)], { stdin: new Blob([`${theirs.join("\n")}\n`]), stdout: "ignore", stderr: "inherit", windowsHide: true });
    if (await copy.exited) console.error(`${runner}: some game files could not be copied from its own server, so they are sent`);
    missing = lacks();
  }
  if (!missing.length) return `${runner} (${account}): has everything${theirs.length ? ` (${theirs.length} game files from its own server)` : ""}`;
  const tar = Bun.spawn(["C:/Windows/System32/tar.exe", "-cf", "-", "-C", ACCEPT, "-T", "-"], { stdin: new Blob([missing.join("\n")]), stdout: "pipe", stderr: "inherit", windowsHide: true });
  const put = Bun.spawn([...ssh, asDoor(`cd "${there}" && tar -xf - && chmod -R u+rwX,go-rwx truth/packs truth/bin && chmod +x truth/bin/*`)], { stdin: tar.stdout, stdout: "inherit", stderr: "inherit", windowsHide: true });
  if (await put.exited || await tar.exited) throw new Error(`sending to ${runner} failed`);
  return `${runner} (${account}): got ${missing.length} files`;
}

/** Every build runner scores with exactly what this PC staged. */
async function share(): Promise<void> {
  const pack = JSON.parse(readFileSync(join(import.meta.dir, "pack.json"), "utf8")) as Pack;
  const under = (dir: string) => filesUnder(dir).map((f) => `${relative(ACCEPT, dir).replaceAll("\\", "/")}/${f}`);
  const files = [...under(packDir(pack.files)), `truth/bin/${pack.linuxScorer}`, ...under(contentDir(pack.content))];
  // Door's own list; a runner reached some other way than ssh has no OpenARK server work.
  const { runners } = JSON.parse(readFileSync(join(homedir(), ".door", "config.json"), "utf8")) as { runners: string[] };
  const done = await Promise.allSettled(runners.filter((r) => !r.includes(":")).map(async (r) => (await Promise.all(accounts(r).map((a) => send(r, a, files)))).join("\n")));
  for (const d of done) console.log(d.status === "fulfilled" ? d.value : `NOT SHARED: ${(d.reason as Error).message}`);
  if (done.some((d) => d.status === "rejected")) process.exitCode = 1;
}

/** `same` keeps the recordings and game files that are on this checkout, and changes only what plays and compares them. */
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
  for (const f of ["mods.txt", "settings", "world", "worlds"]) cpSync(join(trunk, f), join(mixed, f), { recursive: true });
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

async function stage(same = false, scenes: string[] = []): Promise<void> {
  const exe = scorer();
  const now = JSON.parse(readFileSync(join(import.meta.dir, "pack.json"), "utf8")) as Pack;
  const PACK = same ? packDir(now.files) : join(STORE, "stripped");
  const CONTENT = same || scenes.length ? contentDir(now.content) : NEXT_CONTENT;
  if (!same) {
    rmSync(PACK, { recursive: true, force: true });
    console.log(run([exe, "strip", scenes.length ? swap(packDir(now.files), scenes) : MAKING, join(STORE, "names.txt"), PACK]).trim());
    // Until every scene is recorded again, what our add-on changed is not asked of a build from the recordings made with it.
    console.log(run([exe, "addon", WITH_ADDON, PACK, PACK, CONTENT]).trim());
  }
  // A rule the real game breaks against itself is a broken rule, and so is one a fake server passes (src/fakes.rs).
  console.log(run([exe, "check", "--pack", PACK, "--content", CONTENT]).trim());
  const id = sha256(readFileSync(exe));
  mkdirSync(join(STORE, "bin"), { recursive: true });
  copyFileSync(exe, join(STORE, "bin", `${id}.exe`));
  const linux = scorer(true);
  const linuxId = sha256(readFileSync(linux));
  copyFileSync(linux, join(STORE, "bin", linuxId));
  const pack: Pack = {
    files: Object.fromEntries(filesUnder(PACK).map((f) => [f, sha256(readFileSync(join(PACK, f)))])),
    scorer: id,
    linuxScorer: linuxId,
    content: run([exe, "content", CONTENT]).trim(),
  };
  const game = contentDir(pack.content);
  if (!existsSync(game)) {
    rmSync(`${game}.new`, { recursive: true, force: true });
    const made = new Set<string>();
    for (const f of filesUnder(CONTENT)) {
      const to = join(`${game}.new`, f);
      if (!made.has(dirname(to))) { mkdirSync(dirname(to), { recursive: true }); made.add(dirname(to)); }
      linkSync(join(CONTENT, f), to);
    }
    renameSync(`${game}.new`, game);
  }
  const kept = packDir(pack.files);
  if (!existsSync(kept)) {
    rmSync(`${kept}.new`, { recursive: true, force: true });
    for (const f of filesUnder(PACK)) {
      mkdirSync(dirname(join(`${kept}.new`, f)), { recursive: true });
      copyFileSync(join(PACK, f), join(`${kept}.new`, f));
    }
    renameSync(`${kept}.new`, kept);
  }
  writeFileSync(join(import.meta.dir, "pack.json"), `${JSON.stringify(pack, null, 2)}\n`);

  // The recordings cannot be made again: a second copy, away from the one the scorer reads.
  if (!same) cpSync(MAKING, join(homedir(), ".openark-recordings"), { recursive: true });
  const manifest = join(import.meta.dir, "manifest");
  // One past the last one landed, however often it is staged.
  const before = Number(/^(\d+) {2}serial$/m.exec(run(["git", "show", "origin/main:truth/manifest"]))?.[1] ?? 0);
  const block = (JSON.parse(readFileSync(join(ROOT, "door.json"), "utf8")) as { truthPack: unknown }).truthPack;
  run(["git", "add", "-A", "--", ...LOCKED, "door.json"]);
  // What git stores, so a checkout's line endings do not matter.
  const own = ["truth/manifest", "truth/manifest.sig"];
  const files = run(["git", "ls-files", "--", ...LOCKED]).trim().split("\n").filter((f) => !own.includes(f));
  const stored = (f: string) => sha256(new Uint8Array(Bun.spawnSync(["git", "cat-file", "blob", `:${f}`], { cwd: ROOT, windowsHide: true }).stdout));
  writeFileSync(manifest, [`${before + 1}  serial`, `${sha256(JSON.stringify(block))}  door.json truthPack`, ...files.map((f) => `${stored(f)}  ${f}`)].join("\n") + "\n");
  rmSync(`${manifest}.sig`, { force: true });
  run(["git", "add", "-A", "--", "truth"]);
  console.log(`staged, not signed: ${Object.keys(pack.files).length} recording files, scorer ${id.slice(0, 12)}, serial ${before + 1}. Jon approves the signature; then commit it as it is and land.`);
  await share();
}

function lastLanding(): Landing | null {
  const { runners } = JSON.parse(readFileSync(join(homedir(), ".door", "config.json"), "utf8")) as { runners: string[] };
  const found: Landing[] = [];
  const file = `.local/share/OpenARK-accept/truth/${LAST_LANDING}`;
  for (const runner of runners.filter((r) => !r.includes(":"))) {
    for (const a of accounts(runner)) {
      const r = Bun.spawnSync([...SSH, runner, `if [ "$(id -un)" = ${a} ]; then cat ~/${file}; else sudo -n cat ~${a}/${file}; fi 2>/dev/null || true`], { windowsHide: true });
      if (r.exitCode !== 0) throw new Error(`${runner} did not answer: ${r.stderr.toString().trim().slice(-200)}`);
      const said = r.stdout.toString().trim();
      if (said) found.push(JSON.parse(said) as Landing);
    }
  }
  return found.sort((x, y) => y.at.localeCompare(x.at))[0] ?? null;
}

/** Runs a tool that starts the game, and exits as it does. */
function play(tool: string[]): never {
  refuseWhilePlaying();
  process.exit(Bun.spawnSync(["bun", ...tool], { cwd: ROOT, stdio: ["inherit", "inherit", "inherit"], windowsHide: true }).exitCode);
}

// Waiting on the real game outlasts the five minutes a shell gives a command; this lets it finish outside and report back.
const starts = process.argv[2] === "stock" && ["open", "take"].includes(process.argv[3] ?? "");
if (starts) {
  const why = whyNotRecord(lastLanding());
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
  else if (verb === "held" && rest.length === 1) await held(rest[0]!);
  else if (verb === "stage" && rest[0] === "scorer" && rest.length === 1) await stage(true);
  else if (verb === "stage" && rest[0] !== "scorer") await stage(false, rest);
  else if (verb === "share" && !rest.length) await share();
  else throw new Error("usage: bun truth/record.ts stock open <scene>|join|play [<step>...]|close|quit | client up|restart|ab|capture [options] | cut <recording dir> <name> <seconds> [held] | held <folder> | stage [scorer] | share");
} catch (e) {
  console.error(`recorder: ${(e as Error).message}`);
  process.exit(1);
}

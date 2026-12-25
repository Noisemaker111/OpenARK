#!/usr/bin/env bun
// windows-only: the real game and the recordings as they were made stay on this PC.
// The recorder: the only thing that starts the real ARK, and the only thing that can change what the server is scored on.
//
//   bun truth/record.ts stock open <scene> | join | play | close | quit   records the real game on the real server: hidden, on a
//                                                              throwaway copy of the pack's world, never while Jon plays
//   bun truth/record.ts client up|restart|ab|capture [<options>]   the same for what the real game draws: the hidden
//                                                              rig game (rig.ts), or parity-capture.ts
//   bun truth/record.ts cut <recording dir> <name> <seconds>   puts the play of a pulled recording in the pack as <name>
//   bun truth/record.ts sign                                   takes the people out of the pack (names.txt beside it lists them),
//                                                              checks it, builds its scorer, signs both, and shares them
//   bun truth/record.ts share                                  puts the signed pack, scorer and game files on every build
//                                                              runner that lacks them (sign does this too)
//
// `door` lets a change to truth/ in only with this signature. The key is in ~/.openark-recorder, outside every checkout.
import { copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { refuseWhilePlaying } from "../tools/net.ts";
import { ACCEPT, CONTENT, filesUnder, MAKING, type Pack, packDir, sha256, STORE } from "./score.ts";

const ROOT = resolve(import.meta.dir, "..");
const PACK = MAKING;
const KEY = join(homedir(), ".openark-recorder", "key");
/** Everything the signature covers besides itself. */
const LOCKED = "truth";

function run(cmd: string[], cwd = ROOT): string {
  const r = Bun.spawnSync(cmd, { cwd, stderr: "inherit", windowsHide: true });
  if (r.exitCode !== 0) throw new Error(`${cmd.slice(0, 4).join(" ")} failed`);
  return r.stdout.toString();
}

const LINUX = "x86_64-unknown-linux-musl";

/** Where `cargo build` leaves the scorer. */
const BUILT = join(ROOT, "target", "release", "openark-server-truth.exe");

/** The scorer for this PC, or one static file any Linux runner can run. */
function scorer(linux = false): string {
  const crate = join(import.meta.dir, "openark-server");
  run(["compute", "--here", "--", "cargo", "build", "--release", ...(linux ? ["--target", LINUX] : [])], crate);
  const meta = JSON.parse(run(["cargo", "metadata", "--no-deps", "--format-version", "1"], crate)) as { target_directory: string };
  return linux ? join(meta.target_directory, LINUX, "release", "openark-server-truth") : join(meta.target_directory, "release", "openark-server-truth.exe");
}

function cut(from: string, name: string, seconds: string): void {
  const to = join(PACK, "sessions", name);
  if (!/^[a-z0-9-]+$/.test(name) || existsSync(to)) throw new Error(`${name}: a new name in lower case`);
  mkdirSync(to, { recursive: true });
  run([existsSync(BUILT) ? BUILT : scorer(), "cut", join(from, "stock.jsonl"), seconds, join(to, "stock.jsonl")]);
  copyFileSync(join(from, "net-layout.txt"), join(to, "net-layout.txt"));
  // Which world it started from, when that is not the pack's first one.
  if (existsSync(join(from, "world.txt"))) copyFileSync(join(from, "world.txt"), join(to, "world.txt"));
  console.log(`${name} is in the pack; sign it next`);
}

/** Sends what a runner lacks of `files` (paths under ACCEPT). A file is the same when its name and size are; the scorer hashes the rest. */
async function send(runner: string, files: string[]): Promise<string> {
  const there = "$HOME/.local/share/OpenARK-accept";
  // A machine can be reached as one account and have door run by another: the files belong to the one that runs it.
  const asDoor = (cmd: string) => `for h in /home/*; do u=$(stat -c %U "$h"); [ "$u" != "$(id -un)" ] && sudo -n -u "$u" test -f "$h/.door/config.json" 2>/dev/null && exec sudo -n -u "$u" -H bash -c '${cmd}'; done; exec bash -c '${cmd}'`;
  const ssh = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", runner];
  const listed = Bun.spawnSync([...ssh, asDoor(`mkdir -p "${there}" && cd "${there}" && find . -type f -printf "%P %s\\n"`)], { windowsHide: true });
  if (listed.exitCode !== 0) throw new Error(`${runner} did not answer: ${listed.stderr.toString().trim().slice(-200)}`);
  const has = new Set(listed.stdout.toString().split("\n"));
  const missing = files.filter((f) => !has.has(`${f} ${statSync(join(ACCEPT, f)).size}`));
  if (!missing.length) return `${runner}: has everything`;
  const tar = Bun.spawn(["C:/Windows/System32/tar.exe", "-cf", "-", "-C", ACCEPT, "-T", "-"], { stdin: new Blob([missing.join("\n")]), stdout: "pipe", stderr: "inherit", windowsHide: true });
  const put = Bun.spawn([...ssh, asDoor(`cd "${there}" && tar -xf - && chmod -R u+rwX,go-rwx truth && chmod +x truth/bin/*`)], { stdin: tar.stdout, stdout: "inherit", stderr: "inherit", windowsHide: true });
  if (await put.exited || await tar.exited) throw new Error(`sending to ${runner} failed`);
  return `${runner}: got ${missing.length} files`;
}

/** Every build runner scores with exactly what this PC signed. */
async function share(): Promise<void> {
  const pack = JSON.parse(readFileSync(join(import.meta.dir, "pack.json"), "utf8")) as Pack;
  const under = (dir: string) => filesUnder(dir).map((f) => `${relative(ACCEPT, dir).replaceAll("\\", "/")}/${f}`);
  const files = [...under(packDir(pack.files)), `truth/bin/${pack.linuxScorer}`, ...under(CONTENT)];
  // Door's own list; a runner reached some other way than ssh has no OpenARK server work.
  const { runners } = JSON.parse(readFileSync(join(homedir(), ".door", "config.json"), "utf8")) as { runners: string[] };
  const done = await Promise.allSettled(runners.filter((r) => !r.includes(":")).map((r) => send(r, files)));
  for (const d of done) console.log(d.status === "fulfilled" ? d.value : `NOT SHARED: ${(d.reason as Error).message}`);
  if (done.some((d) => d.status === "rejected")) process.exitCode = 1;
}

async function sign(): Promise<void> {
  const exe = scorer();
  const PACK = join(STORE, "stripped");
  rmSync(PACK, { recursive: true, force: true });
  console.log(run([exe, "strip", MAKING, join(STORE, "names.txt"), PACK]).trim());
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

  if (!existsSync(KEY)) {
    mkdirSync(join(KEY, ".."), { recursive: true });
    run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "openark-recorder", "-f", KEY]);
  }
  // The recordings cannot be made again: a second copy, away from the one the scorer reads.
  cpSync(MAKING, join(KEY, "..", "pack"), { recursive: true });
  writeFileSync(join(import.meta.dir, "recorder.pub"), readFileSync(`${KEY}.pub`));
  const manifest = join(import.meta.dir, "manifest");
  const before = existsSync(manifest) ? Number(/^(\d+) {2}serial$/m.exec(readFileSync(manifest, "utf8"))?.[1] ?? 0) : 0;
  const block = (JSON.parse(readFileSync(join(ROOT, "door.json"), "utf8")) as { truthPack: unknown }).truthPack;
  run(["git", "add", "-A", "--", LOCKED, "door.json"]);
  // What git stores, so a checkout's line endings do not matter.
  const own = [`${LOCKED}/manifest`, `${LOCKED}/manifest.sig`];
  const files = run(["git", "ls-files", "--", LOCKED]).trim().split("\n").filter((f) => !own.includes(f));
  const stored = (f: string) => sha256(new Uint8Array(Bun.spawnSync(["git", "cat-file", "blob", `:${f}`], { cwd: ROOT, windowsHide: true }).stdout));
  writeFileSync(manifest, [`${before + 1}  serial`, `${sha256(JSON.stringify(block))}  door.json truthPack`, ...files.map((f) => `${stored(f)}  ${f}`)].join("\n") + "\n");
  rmSync(`${manifest}.sig`, { force: true });
  run(["ssh-keygen", "-q", "-Y", "sign", "-f", KEY, "-n", "truth-pack", manifest]);
  run(["git", "add", "--", ...own]);
  console.log(`signed: ${Object.keys(pack.files).length} recording files, scorer ${id.slice(0, 12)}, serial ${before + 1}. Commit it as it is and land.`);
  await share();
}

/** Runs a tool that starts the game, and exits as it does. */
function play(tool: string[]): never {
  refuseWhilePlaying();
  process.exit(Bun.spawnSync(["bun", ...tool], { cwd: ROOT, stdio: ["inherit", "inherit", "inherit"], windowsHide: true }).exitCode);
}

const [verb, ...rest] = process.argv.slice(2);
try {
  if (verb === "stock") await (await import("./scene.ts")).stock(rest);
  else if (verb === "client" && rest[0] === "capture") play(["tools/parity-capture.ts", ...rest.slice(1)]);
  else if (verb === "client" && ["up", "restart", "ab"].includes(rest[0] ?? "")) play(["tools/accept/rig.ts", ...rest]);
  else if (verb === "cut" && rest.length === 3) cut(rest[0]!, rest[1]!, rest[2]!);
  else if (verb === "sign" && !rest.length) await sign();
  else if (verb === "share" && !rest.length) await share();
  else throw new Error("usage: bun truth/record.ts stock open <scene>|join|play [<step>...]|close|quit | client up|restart|ab|capture [options] | cut <recording dir> <name> <seconds> | sign | share");
} catch (e) {
  console.error(`recorder: ${(e as Error).message}`);
  process.exit(1);
}

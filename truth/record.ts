#!/usr/bin/env bun
// windows-only: the recordings stay on Jon's PC.
// The recorder: the only thing that starts the real ARK, and the only thing that can change what the server is scored on.
//
//   bun truth/record.ts stock open <scene> | join | play | close | quit   records the real game on the real server: hidden, on a
//                                                              throwaway copy of the pack's world, never while Jon plays
//   bun truth/record.ts client up|restart|ab|capture [<options>]   the same for what the real game draws: the hidden
//                                                              rig game (rig.ts), or parity-capture.ts
//   bun truth/record.ts cut <recording dir> <name> <seconds>   puts the play of a pulled recording in the pack as <name>
//   bun truth/record.ts sign                                   checks the pack, builds its scorer, and signs both
//
// `door` lets a change to truth/ in only with this signature. The key is in ~/.openark-recorder, outside every checkout.
import { copyFileSync, cpSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { refuseWhilePlaying } from "../tools/net.ts";
import { contentPrint, filesUnder, MAKING, type Pack, packDir, sha256, STORE } from "./score.ts";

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

function scorer(): string {
  const crate = join(import.meta.dir, "openark-server");
  run(["compute", "--here", "--", "cargo", "build", "--release"], crate);
  const meta = JSON.parse(run(["cargo", "metadata", "--no-deps", "--format-version", "1"], crate)) as { target_directory: string };
  return join(meta.target_directory, "release", "openark-server-truth.exe");
}

function cut(from: string, name: string, seconds: string): void {
  const to = join(PACK, "sessions", name);
  if (!/^[a-z0-9-]+$/.test(name) || existsSync(to)) throw new Error(`${name}: a new name in lower case`);
  mkdirSync(to, { recursive: true });
  run([scorer(), "cut", join(from, "stock.jsonl"), seconds, join(to, "stock.jsonl")]);
  copyFileSync(join(from, "net-layout.txt"), join(to, "net-layout.txt"));
  console.log(`${name} is in the pack; sign it next`);
}

function sign(): void {
  const exe = scorer();
  // A rule the real game breaks against itself is a broken rule.
  console.log(run([exe, "check", "--pack", PACK]).trim());
  const id = sha256(readFileSync(exe));
  mkdirSync(join(STORE, "bin"), { recursive: true });
  copyFileSync(exe, join(STORE, "bin", `${id}.exe`));
  const pack: Pack = {
    files: Object.fromEntries(filesUnder(PACK).map((f) => [f, sha256(readFileSync(join(PACK, f)))])),
    scorer: id,
    content: contentPrint(),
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
  cpSync(PACK, join(KEY, "..", "pack"), { recursive: true });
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
  else if (verb === "sign" && !rest.length) sign();
  else throw new Error("usage: bun truth/record.ts stock open <scene>|join|play [<step>...]|close|quit | client up|restart|ab|capture [options] | cut <recording dir> <name> <seconds> | sign");
} catch (e) {
  console.error(`recorder: ${(e as Error).message}`);
  process.exit(1);
}

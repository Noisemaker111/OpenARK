#!/usr/bin/env bun
/**
 * The live mod install test, end to end, as one command: a player is on the experiment
 * map with the DLL, the mod is added while they play, and both sides load it without a
 * restart.
 *
 *   bun tools/livemod/test.ts                       mod 1404697612 (Awesome SpyGlass), headless client
 *   bun tools/livemod/test.ts --mod <id> --renderer d3d11 --no-build --keep-map
 *
 * What it does, each step started by the event before it (no clocks):
 *   1. builds arkfix + livemods on the VPS (unless --no-build)
 *   2. follows the experiment map's own output over one SSH stream, then restarts that
 *      map with no mods (its own save and ports, never one of the panel's maps)
 *   3. on "Full Startup", joins it from this PC through tools/bench/run.ts
 *   4. when the server reports the DLL said hello, adds the mod to the map's list
 *   5. the client's script waits for its own `livemods_mounted` event, gives itself the
 *      mod's item (proof the content is there), and quits
 * It passes when the server mounted, the client reported mounted, and the client run
 * passed. Cleanup always runs, also on Ctrl+C: the client run takes its DLL out (and
 * `run.ts --cleanup` finishes that if it was killed), the follower stops, and the map
 * stops unless --keep-map.
 */
import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

const args = process.argv.slice(2);
const flag = (n: string) => args.includes(`--${n}`);
const opt = (n: string, d: string) => {
  const i = args.indexOf(`--${n}`);
  return i >= 0 && i + 1 < args.length ? args[i + 1] : d;
};
const mod = opt("mod", "1404697612");
const renderer = opt("renderer", "headless");
const repo = resolve(import.meta.dir, "..", "..");
const R = "/srv/ark/livemod/src";
const STATE = "/srv/ark/livemod/state";
const LOG = "/srv/ark/server/ShooterGame/Saved/Logs/LiveModTest.log";
const TAG = `livemodtest-${process.pid}`;
const t0 = Date.now();
const at = () => ((Date.now() - t0) / 1000).toFixed(1).padStart(6);
const say = (who: string, msg: string) => console.log(`[${who} ${at()}s] ${msg}`);
const ssh = (cmd: string) => spawnSync("ssh", ["ark", cmd], { encoding: "utf8" });
let secrets: string[] = [];
const redact = (s: string) => secrets.reduce((a, x) => (x ? a.split(x).join("***") : a), s);

// ---- cleanup that always runs ------------------------------------------------------
const kids: ChildProcess[] = [];
let cleaned = false;
function cleanup() {
  if (cleaned) return;
  cleaned = true;
  for (const k of kids) if (k.exitCode === null) k.kill();
  spawnSync("bun", [join(repo, "tools", "bench", "run.ts"), "--cleanup"], { stdio: "inherit" });
  ssh(`pkill -f ${TAG}; ${flag("keep-map") ? "true" : "systemctl --user stop ark-livemod; systemctl --user reset-failed ark-livemod 2>/dev/null; true"}`);
}
process.on("exit", cleanup);
for (const sig of ["SIGINT", "SIGTERM", "SIGBREAK"] as const) process.on(sig, () => (console.log(`\n${sig}: cleaning up`), cleanup(), process.exit(130)));

// A test that was killed outright never ran its cleanup: finish it first.
spawnSync("bun", [join(repo, "tools", "bench", "run.ts"), "--cleanup"], { stdio: "inherit" });
ssh("pkill -f 'livemodtest-[0-9]'; true");

// ---- 1. build ----------------------------------------------------------------------
if (!flag("no-build")) {
  say("test", "building arkfix + livemods on the VPS");
  const tar = `tar cf - Cargo.lock crates/arkfix/Cargo.toml crates/arkfix/src crates/livemods/Cargo.toml crates/livemods/src tools/livemod | ssh game-server "mkdir -p ${R} && cd ${R} && tar xf - && printf '[workspace]\\nresolver = \\"3\\"\\nmembers = [\\"crates/arkfix\\", \\"crates/livemods\\"]\\n' > Cargo.toml && RUSTFLAGS='-C force-frame-pointers=yes' nice ~/.cargo/bin/cargo build -q --release -p arkfix -p livemods"`;
  const bash = process.platform === "win32" && existsSync("C:\\Program Files\\Git\\bin\\bash.exe") ? "C:\\Program Files\\Git\\bin\\bash.exe" : "bash";
  if (spawnSync(bash, ["-c", tar], { cwd: repo, stdio: "inherit" }).status) process.exit(1);
}

// ---- 2. follow the map, then restart it with no mods ---------------------------------
const url = ssh(`cat /srv/ark/livemod/url.txt`).stdout.trim();
const pw = /\?ServerPassword=([^?]*)/.exec(url)?.[1] ?? "";
const admin = /\?ServerAdminPassword=([^?]*)/.exec(url)?.[1] ?? "";
secrets = [pw, admin];
// The TAG in the command line lets cleanup find these followers on the VPS.
// The remote side reads our SSH stdin; when this process dies, SSH closes, `cat` sees the
// end, and the trap stops both followers, so a killed test leaves nothing on the VPS.
const follower = spawn("ssh", ["-o", "ServerAliveInterval=15", "ark", `exec bash -c 'trap "kill 0" EXIT; journalctl --user -u ark-livemod -f -n0 -o cat | sed -u "s/^/J /" & tail -n0 -F ${LOG} 2>/dev/null | sed -u "s/^/L /" & cat >/dev/null' ${TAG}`], { stdio: ["pipe", "pipe", "inherit"] });
kids.push(follower);

const result = { started: 0, hello: 0, serverMounted: "", clientMounted: "", client: -1 };
let finish: (ok: boolean, why: string) => void = () => {};
const done = new Promise<[boolean, string]>((res) => (finish = (ok, why) => res([ok, why])));

let client: ChildProcess | undefined;
let added = false;
createInterface({ input: follower.stdout! }).on("line", (raw) => {
  const line = redact(raw.slice(2));
  if (raw.startsWith("L ") && /Full Startup/.test(line) && !result.started) {
    result.started = Date.now();
    say("server", line.replace(/^\[[^\]]*\]\[[^\]]*\]/, "").trim());
    startClient();
  }
  if (!raw.startsWith("J ")) return;
  if (/livemods|arkfix: (Server|ABase|AShooter)/.test(line)) say("server", line);
  if (/says hello/.test(line) && !added) {
    added = true;
    result.hello = Date.now();
    ssh(`printf '%s\\n' '${mod}' > ${STATE}/live-mods.txt.new && mv ${STATE}/live-mods.txt.new ${STATE}/live-mods.txt`);
    say("test", `the client's DLL answered; added mod ${mod} to the running map`);
  }
  const m = /livemods: mounted \[[^\]]*\] in (\d+) ms/.exec(line);
  if (m) result.serverMounted = `${m[1]} ms`;
  const c = /says mounted ([\d.]+)/.exec(line);
  if (c) result.clientMounted = `${Math.round(Number(c[1]))} ms`;
  if (/mount failed|needs a restart/.test(line)) finish(false, line);
  if (/Main process exited|Deactivated successfully|Failed with result/.test(line) && client) finish(false, `the map stopped: ${line}`);
});
follower.on("exit", () => finish(false, "lost the server's output (SSH ended)"));

say("test", "restarting the experiment map with no mods");
ssh(`systemctl --user stop ark-livemod; systemctl --user reset-failed ark-livemod 2>/dev/null; : > ${STATE}/live-mods.txt; rm -f ${STATE}/live-mods.json ${LOG}; systemd-run --user --unit=ark-livemod --property=KillSignal=SIGINT ${R}/tools/livemod/run.sh`);

// ---- 3 + 5. the client --------------------------------------------------------------
function startClient() {
  const script = join(repo, "target", "livemod-test.txt");
  mkdirSync(join(repo, "target"), { recursive: true });
  // One Blueprint path per line: items of the test mod the client gives itself once mounted.
  const list = join(repo, "tools", "livemod", "client-items.txt");
  const items = (existsSync(list) ? readFileSync(list, "utf8") : "")
    .split("\n")
    .filter((l) => l.trim() && !l.startsWith("#"))
    .map((l) => `cmd cheat GiveItem "${l.trim()}" 1 0 0`);
  writeFileSync(script, ["spawn", `cmd EnableCheats ${admin}`, "wait-event livemods_mounted livemods_failed", ...items, "wait 5", "quit", ""].join("\n"));
  const port = /\?Port=(\d+)/.exec(url)?.[1] ?? "7813";
  const qport = /\?QueryPort=(\d+)/.exec(url)?.[1] ?? "27034";
  say("test", `joining from this PC (${renderer})`);
  client = spawn("bun", [join(repo, "tools", "bench", "run.ts"), script, "--renderer", renderer, "--connect", `play.ark.noisemakerjon.com:${port}?Password=${pw}`, "--query-port", qport], { cwd: repo, stdio: ["ignore", "pipe", "inherit"] });
  kids.push(client);
  createInterface({ input: client.stdout! }).on("line", (l) => console.log(redact(l)));
  client.on("exit", (code) => {
    result.client = code ?? 1;
    const ok = code === 0 && !!result.serverMounted && !!result.clientMounted;
    finish(ok, ok ? "" : `client run exit ${code}, server mounted: ${result.serverMounted || "no"}, client mounted: ${result.clientMounted || "no"}`);
  });
}

const [ok, why] = await done;
const s = (t: number) => (t ? `${((t - t0) / 1000).toFixed(1)} s` : "never");
console.log(`\n${ok ? "\x1b[32mPASS\x1b[0m" : "\x1b[31mFAIL\x1b[0m"} live mod ${mod}: map up ${s(result.started)}, DLL hello ${s(result.hello)}, server mounted ${result.serverMounted || "no"}, client mounted ${result.clientMounted || "no"}${why ? `\n${why}` : ""}`);
cleanup();
process.exit(ok ? 0 : 1);

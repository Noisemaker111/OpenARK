// `openark net`: the ASE net protocol, module 3 of the native Rust server (games/evolved/ark-net).
//   openark net record [--map TheIsland] [--from-save] [--slot rig-1] [--secs 60] [--keep]
//       a stock testmap (a fresh world with no mods, or --from-save the map's save and mods; arkfix
//       mask 0, this checkout's arkfix + livemods) records every
//       datagram on its game port (arkfix netrec: net-record.req) while the rig player joins, spawns,
//       walks and looks around for --secs, writes the server's net layouts (net-layout.req) while
//       the player is still in, then disconnects; the recording and layouts are kept on the box
//       (they hold player and tribe names: never in Git). The rig slot is leased for the whole
//       session and gets this checkout's client first (rig.ts install).
//   openark net pull <kept recording>   copies a kept recording and its layouts to target/net/ on this PC
//   openark net convert <recording.bin> <out.jsonl> [--peer <ip:port>]
//       offline export for stock-compare. Keep both files private under ignored target/net/.
import { mkdirSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { defaultWorkspace } from "../ark-render/tools/vps/build.ts";
import { buildServerLibs } from "../ark-render/tools/vps/live.ts";
import { testmapLineScript } from "../ark-render/tools/vps/testmap.ts";
import { DEFAULT_VPS_IP } from "../ark-render/tools/lib/env.ts";
import { shQuote, sshPullFile, sshRun } from "../ark-render/tools/lib/ssh.ts";
import { acquireOrWait, down, install, openarkArgs, up } from "./accept/rig.ts";
import { assertJoinable } from "./accept/identity.ts";
import { RIG_SLOTS, type RigSlotName } from "./accept/lease.ts";
import { hex } from "./parity/cases.ts";
import { bootScript, bootVerdict, upWithMask } from "./parity/run.ts";

/** `ark_contracts::net_record` (helpers/ark-contracts/src/net_record.rs); a test keeps them equal. */
export const NET_RECORD_REQ = "net-record.req";
export const NET_RECORD_STOP = "net-record.stop";
export const NET_RECORD_BIN = "net-record.bin";
export const NET_RECORD_DONE = "arkfix: net record: stopped";
/** What arkfix logs once it records (ark-render/crates/arkfix/src/netrec.rs). */
export const RECORDING_LINE = "arkfix: net record: recording port ";
/** `ark_contracts::net_layout`: the class net caches, rep layouts and NetGUIDs, taken with the player in. */
export const NET_LAYOUT_REQ = "net-layout.req";
export const NET_LAYOUT_TXT = "net-layout.txt";
export const NET_LAYOUT_DONE = "arkfix: net layout: ";

const ROOT = resolve(import.meta.dir, "..");
const t0 = performance.now();
const say = (msg: string) => console.log(`  [${Math.round((performance.now() - t0) / 1000)}s] ${msg}`);

function flag(args: string[], name: string, dflt: string): string {
  const i = args.indexOf(name);
  return i >= 0 && args[i + 1] ? args[i + 1]! : dflt;
}

/** Bash on the box, its output echoed unless `echo` is false. */
export async function remote(cmd: string, echo = true): Promise<{ status: number; out: string }> {
  const r = await sshRun(`bash -c ${shQuote(cmd)} 2>&1`, { capture: true, onOutput: echo ? (c) => process.stdout.write(c) : undefined });
  return { status: r.status ?? 1, out: String(r.stdout) };
}

/** Bash on the box: writes `body` into testmap `name`'s state dir as `file`, renamed into place whole. */
export function placeScript(name: string, file: string, body: string): string {
  const st = `/srv/ark/testmaps/${name}/state`;
  return `printf '%s\\n' ${shQuote(body)} > ${st}/.${file} && mv ${st}/.${file} ${st}/${file}`;
}

/** Where `net record` keeps a recording on the box. */
export function keptRecording(map: string, stamp: string): string {
  return `${defaultWorkspace("")}-net/net-${map}-${stamp}.bin`;
}

/** The layout dump kept next to recording `bin`. */
export function layoutOf(bin: string): string {
  return bin.replace(/\.bin$/, ".layout.txt");
}

/** The ports and server password in `ark testmap status <name> --json` (the password goes to the rig on stdin, never printed). */
export function testmapAccess(json: string): { game: number; query: number; password: string } {
  const v = JSON.parse(json.slice(json.indexOf("{"))) as { game_port?: number; query_port?: number; server_password?: string };
  if (!v.game_port || !v.query_port) throw new Error("testmap status has no ports");
  return { game: v.game_port, query: v.query_port, password: v.server_password ?? "" };
}

/**
 * One rig player session on `addr` (host:query port) under one lease for its whole length, so no
 * other worker restages the slot between the install and the join: this checkout's client is
 * installed (`rig.ts install`), then the player joins, spawns (a new survivor on a fresh world),
 * walks and looks around for `secs`, runs `inWorld` while still connected, and disconnects.
 */
async function session(slot: RigSlotName, owner: string, addr: string, password: string, secs: number, inWorld: () => Promise<void>): Promise<void> {
  say(`[${slot}] taking the rig slot (waits for another worker's lease to end)`);
  const lease = await acquireOrWait(owner, 5400, { slot, wait: true });
  try {
    say(`[${slot}] installing this checkout's client`);
    install(lease);
    const pid = up(lease, 900);
    const game = (args: string[], must = true, input?: string) => {
      const pass = ["game", ...args, "--pid", String(pid)];
      assertJoinable(lease.paths.dir, pass);
      const { cmd, env } = openarkArgs(pass, lease);
      const p = Bun.spawnSync(cmd, { env: { ...process.env, ...env }, stdin: input === undefined ? "ignore" : Buffer.from(input), stdout: "inherit", stderr: "inherit" });
      if (p.exitCode && must) throw new Error(`game ${args[0]} failed (exit ${p.exitCode})`);
      return p.exitCode === 0;
    };
    say(`[${slot}] joining ${addr}`);
    game(["join", addr, "--password-stdin", "--timeout", "900"], true, `${password}\n`);
    say(`[${slot}] in the world; spawning`);
    game(["spawn", "--timeout", "300"]);
    const until = performance.now() + secs * 1000;
    for (let i = 0; performance.now() < until; i++) {
      game(["move", "--forward", i % 3 === 2 ? "-1" : "1", "--ms", "3000"], false);
      game(["look", "--yaw", String(((i * 70) % 360) - 180), "--pitch", String((i % 3) * 10 - 10)], false);
    }
    await inWorld();
    say(`[${slot}] disconnecting`);
    game(["disconnect", "--timeout", "120"], false);
  } finally {
    try {
      down(lease);
    } finally {
      lease.release();
    }
  }
}

async function record(args: string[]): Promise<number> {
  const map = flag(args, "--map", "TheIsland");
  const slot = flag(args, "--slot", "rig-1") as RigSlotName;
  if (!RIG_SLOTS.includes(slot)) throw new Error(`--slot must be one of ${RIG_SLOTS.join(", ")}`);
  const secs = Number(flag(args, "--secs", "60"));
  const stamp = new Date().toISOString().replace(/[-:]/g, "").slice(0, 15);
  const name = `netrec-${Math.random().toString(36).slice(2, 8)}`;
  const st = `/srv/ark/testmaps/${name}/state`;
  say("building arkfix + livemods (release) on the box");
  const build = await buildServerLibs();
  const mask = hex(0n);
  try {
    const fromSave = args.includes("--from-save");
    say(`starting ${name} (${map}, ${fromSave ? "from its save and mods" : "fresh world, no mods"}, arkfix mask ${mask}: stock, offpc so the rig can join)`);
    const libs = `--arkfix ${shQuote(build.arkfix)} --livemods ${shQuote(build.livemods)}`;
    const world = fromSave ? `--from-save ${map}` : "";
    if ((await remote(upWithMask(name, `--owner net-record --map ${map} ${world} --offpc-client ${libs}`, mask))).status) throw new Error(`${name} did not start`);
    const ports = testmapAccess((await remote(`ark testmap status ${name} --json`, false)).out);
    if ((await remote(placeScript(name, NET_RECORD_REQ, String(ports.game)))).status) throw new Error("the record request was not placed");
    say(`waiting for ${name} to record port ${ports.game} (from its first game-mode tick) and get ready`);
    if ((await remote(testmapLineScript(name, RECORDING_LINE, 900))).status) throw new Error(`${name} never started recording`);
    if ((await remote(`ark wait ${name} ready`)).status) throw new Error(`${name} never got ready`);
    const boot = bootVerdict((await remote(bootScript([name]), false)).out, [{ name, label: "stock", mask }], build.hashes);
    boot.lines.forEach(say);
    if (boot.errors.length) throw new Error(`${name} did not boot this checkout's build at mask ${mask}:\n  ${boot.errors.join("\n  ")}`);
    const layout = async () => {
      say("writing the net layouts while the player is in");
      if ((await remote(placeScript(name, NET_LAYOUT_REQ, "layout"))).status) throw new Error("the layout request was not placed");
      if ((await remote(testmapLineScript(name, NET_LAYOUT_DONE, 120))).status) throw new Error(`${name} never wrote its net layouts`);
    };
    await session(slot, "net-record", `${DEFAULT_VPS_IP}:${ports.query}`, ports.password, secs, layout);
    say("stopping the recording");
    if ((await remote(placeScript(name, NET_RECORD_STOP, "stop"))).status) throw new Error("the stop request was not placed");
    if ((await remote(testmapLineScript(name, NET_RECORD_DONE, 120))).status) throw new Error(`${name} never stopped recording`);
    const keep = keptRecording(map, stamp);
    const copy = `cp ${st}/${NET_RECORD_BIN} ${shQuote(keep)} && cp ${st}/${NET_LAYOUT_TXT} ${shQuote(layoutOf(keep))}`;
    if ((await remote(`mkdir -p ${shQuote(keep.replace(/\/[^/]+$/, ""))} && ${copy} && ls -la ${shQuote(keep)} ${shQuote(layoutOf(keep))}`)).status) throw new Error("the recording was not kept");
    say(`kept the recording and its layouts at ${keep} (openark net pull ${keep} copies both here)`);
    return 0;
  } finally {
    if (args.includes("--keep")) say(`kept ${name}: ark testmap down ${name} --purge`);
    else await remote(`ark testmap down ${name} --purge`, false);
  }
}

async function pull(file: string | undefined): Promise<number> {
  if (!file?.startsWith("/")) {
    console.error("usage: openark net pull <kept recording path on the box>");
    return 2;
  }
  const dir = join(ROOT, "target", "net");
  mkdirSync(dir, { recursive: true });
  for (const f of [file, layoutOf(file)]) {
    const out = join(dir, basename(f));
    console.log(`${out} (${await sshPullFile(f, out)} bytes)`);
  }
  return 0;
}

async function main(args: string[]): Promise<number> {
  const [verb, ...rest] = args;
  switch (verb) {
    case "record":
      return record(rest);
    case "pull":
      return pull(rest[0]);
    case "convert": {
      // Use the recorder's own binary contract. The dispatcher starts us in ark-render/.
      const cargo = process.platform === "win32" ? "cargo.exe" : "cargo";
      return Bun.spawn([cargo, "run", "--quiet", "--offline", "--profile", "fast", "-p", "ark-net",
        "--bin", "arknet", "--", "convert", ...rest], {
        cwd: ROOT, stdin: "ignore", stdout: "inherit", stderr: "inherit",
      }).exited;
    }
  }
  console.error("usage: openark net record [--map TheIsland] [--from-save] [--slot rig-1] [--secs 60] [--keep] | pull <kept recording> | convert <recording.bin> <out.jsonl> [--peer <ip:port>]");
  return 2;
}

if (import.meta.main) process.exitCode = await main(process.argv.slice(2));

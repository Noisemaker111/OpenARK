// `openark net`: the ASE net protocol, module 3 of the native Rust server (games/evolved/ark-net).
//   openark net record [--map TheIsland] [--from-save] [--slot rig-1] [--secs 60] [--keep] [--probe-only]
//   openark net record --fixture <pinned-case> --observer <stock-run-name> [--slot rig-1] [--secs 60] [--transfer-plan <private.json>]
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
import { existsSync, mkdirSync, readFileSync, unlinkSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { defaultWorkspace } from "../ark-render/tools/vps/build.ts";
import { buildServerLibs } from "../ark-render/tools/vps/live.ts";
import { testmapLineScript } from "../ark-render/tools/vps/testmap.ts";
import { DEFAULT_VPS_IP } from "../ark-render/tools/lib/env.ts";
import { shQuote, sshPullFile, sshRun } from "../ark-render/tools/lib/ssh.ts";
import { acquireOrWait, down, freeVramMiB, install, jonPids, openarkArgs, rigPid, up } from "./accept/rig.ts";
import { assertJoinable, goldbergSteamId } from "./accept/identity.ts";
import { presenceLine } from "./play/instances.ts";
import {roundTrip,type TransferRoute} from "./net-transfer.ts";
import { RIG_SLOTS, type RigLease, type RigSlotName } from "./accept/lease.ts";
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

/** A recording needs world entry. The send-only join mode uses a four
 * second pipe timeout even if --timeout requests a longer overall deadline. */
export function recordingJoin(addr:string):string[] {
  return ["join",addr,"--password-stdin","--wait","--timeout","900"];
}

// Falling back to a free slot would join as a different survivor.
export function recordingLease(slot: RigSlotName) {
  return { slot, only: true, wait: true };
}

// A pinned clone is only usable by the exact survivor. Reserve that slot
// before uploading private inputs or starting the server's finite TTL.
export async function withRecordingSlot<T>(slot:RigSlotName, owner:string, run:(lease:RigLease)=>Promise<T>) {
  say(`[${slot}] reserving the recording slot`);
  const lease = await acquireOrWait(owner, 5400, recordingLease(slot));
  try {
    if (rigPid(slot)) throw Error("Recording slot has a running client");
    return await run(lease);
  } finally {
    lease.release();
  }
}

/**
 * One rig player session on `addr` (host:query port) under one lease for its whole length, so no
 * other worker restages the slot between the install and the join: this checkout's client is
 * installed (`rig.ts install`), then the player joins, spawns (a new survivor on a fresh world),
 * walks and looks around for `secs`, runs `inWorld` while still connected, and disconnects.
 */
export async function session(lease: RigLease, addr: string, password: string, secs: number, inWorld: () => Promise<void>, profile?:string, route?:TransferRoute): Promise<void> {
  if (route && !profile) throw Error("Container actions require an isolated pinned survivor");
  lease.assertValid();
  const slot=lease.slot;
  const loader=join(lease.paths.win64,"d3d11.dll");
  let original:Buffer|undefined;
  let staged=false,launching=false;
  try {
    if (profile) {
      if (rigPid(slot) || goldbergSteamId(lease.paths.dir)!==profile) throw Error("Rig busy or identity differs from starting profile");
      assertJoinable(lease.paths.dir,["game","join",addr]);
      if (existsSync(loader)) original=readFileSync(loader);
    }
    say(`[${slot}] installing this checkout's client`);
    staged=true;
    install(lease);
    if (profile) {
      if (!/^ark closed\b/i.test(presenceLine()) || jonPids().length || rigPid(slot) ||
          goldbergSteamId(lease.paths.dir)!==profile || !((freeVramMiB()??0)>=512))
        throw Error("Joined recording requires a closed personal game, free rig and verified VRAM headroom");
    }
    launching=true;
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
    game(recordingJoin(addr), true, `${password}\n`);
    say(`[${slot}] in the world; spawning`);
    game(["spawn", "--timeout", "300"]);
    const until = performance.now() + secs * 1000;
    let transferError:unknown;
    if (route) {
      try {
        roundTrip(route,(...args)=>{
          const pass=["game",...args,"--pid",String(pid)];
          assertJoinable(lease.paths.dir,pass);
          const {cmd,env}=openarkArgs(pass,lease);
          const call=Bun.spawnSync(cmd,{env:{...process.env,...env},stdout:"pipe",stderr:"pipe",timeout:30000});
          if (call.exitCode!==0) throw Error(args[0]+" failed: "+call.stderr.toString().slice(-240));
          return call.stdout.toString();
        });
        say("Client observed the round trip. Check the stock wire receipts separately.");
      } catch (error) {transferError=error;}
    }
    for (let i = 0; !route && performance.now() < until; i++) {
      game(["move", "--forward", i % 3 === 2 ? "-1" : "1", "--ms", "3000"], false);
      game(["look", "--yaw", String(((i * 70) % 360) - 180), "--pitch", String((i % 3) * 10 - 10)], false);
    }
    await inWorld();
    say(`[${slot}] disconnecting`);
    game(["disconnect", "--timeout", "120"], false);
    if (transferError) throw transferError;
  } finally {
    if (launching) down(lease);
    if (profile && staged && !rigPid(slot)) {
      if (original) writeFileSync(loader,original);
      else if (existsSync(loader)) unlinkSync(loader);
    }
  }
}

export function convertRecording(args:string[]) {
  const cargo = process.platform === "win32" ? "cargo.exe" : "cargo";
  return Bun.spawn([cargo, "run", "--quiet", "--offline", "--profile", "fast", "-p", "ark-net",
    "--bin", "arknet", "--", "convert", ...args], {
    cwd: ROOT, stdin: "ignore", stdout: "inherit", stderr: "inherit",
  }).exited;
}

export function verifyProbe(lines:string, request:string, reply:string) {
  const rows=lines.trim().split("\n").map(s=>JSON.parse(s));
  if (rows.length!==2 || rows[0].dir!=="C2S" || rows[1].dir!=="S2C" ||
      rows[0].hex!==request || rows[1].hex!==reply || rows[0].peer!==rows[1].peer)
    throw Error("Recorder failed loopback byte comparison");
}

/** Run the normal SNS challenge on the isolated game port, without a login.
 * Stop and verify it separately so it can never satisfy a joined capture. */
export async function probeRecorder(name:string,port:number) {
  if (!/^netrec-[a-f0-9]+$/.test(name) || !Number.isInteger(port) || port<1 || port>65535) throw Error("Invalid recorder testmap");
  const dir=join(ROOT,"target","net",name);
  mkdirSync(dir,{recursive:true});
  const local=join(dir,"probe.bin");
  const probe=await remote(`python3 - <<'PY'
import os,socket,struct,time,json
s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM)
s.settimeout(5)
s.connect(("127.0.0.1",${port}))
cid=os.urandom(4)
req=(bytes.fromhex("2010000d")+cid+b'\\x19'+struct.pack('<Q',time.monotonic_ns()//1000)+b'\\x20\\x05').ljust(512,b'\\0')
s.send(req)
reply=s.recv(4096)
if not reply.startswith(b'\\x21\\x0d'+cid): raise ValueError("unexpected SNS response")
print(json.dumps([s.getsockname()[1], req.hex(), reply.hex()]))
PY`,false);
  if ((await remote(placeScript(name,NET_RECORD_STOP,"stop"))).status ||
      (await remote(testmapLineScript(name,NET_RECORD_DONE,120))).status) throw Error("Probe recorder did not stop");
  await sshPullFile(`/srv/ark/testmaps/${name}/state/${NET_RECORD_BIN}`,local);
  if (probe.status) throw Error("No matching loopback challenge response. Probe retained in "+dir);
  const [peer,request,reply]=JSON.parse(probe.out);
  if (await convertRecording([local,local+".jsonl","--peer","127.0.0.1:"+peer]))
    throw Error("Incomplete loopback recording. Probe retained in "+dir);
  verifyProbe(readFileSync(local+".jsonl","utf8"),request,reply);
  say("stock request and reply matched recorded bytes");
}

export async function restartRecorder(name:string,port:number) {
  if ((await remote(placeScript(name,NET_RECORD_REQ,String(port)))).status ||
      (await remote(testmapLineScript(name,RECORDING_LINE,120,2))).status)
    throw Error("Could not start a separate recording after loopback verification");
}

async function record(args: string[]): Promise<number> {
  const map = flag(args, "--map", "TheIsland");
  const slot = flag(args, "--slot", "rig-1") as RigSlotName;
  if (!RIG_SLOTS.includes(slot)) throw new Error(`--slot must be one of ${RIG_SLOTS.join(", ")}`);
  const secs = Number(flag(args, "--secs", "60"));
  if (args.includes("--fixture")) {
    const {recordFixture}=await import("./net-fixture.ts");
    return recordFixture(flag(args,"--fixture",""),flag(args,"--observer",""),slot,secs,args.includes("--probe-only"),flag(args,"--transfer-plan",""));
  }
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
    await probeRecorder(name,ports.game);
    if (args.includes("--probe-only")) return 0;
    await restartRecorder(name,ports.game);
    const layout = async () => {
      say("writing the net layouts while the player is in");
      if ((await remote(placeScript(name, NET_LAYOUT_REQ, "layout"))).status) throw new Error("the layout request was not placed");
      if ((await remote(testmapLineScript(name, NET_LAYOUT_DONE, 120))).status) throw new Error(`${name} never wrote its net layouts`);
    };
    await withRecordingSlot(slot, "net-record", lease=>session(lease, `${DEFAULT_VPS_IP}:${ports.query}`, ports.password, secs, layout));
    say("stopping the recording");
    if ((await remote(placeScript(name, NET_RECORD_STOP, "stop"))).status) throw new Error("the stop request was not placed");
    const stopped=await remote(testmapLineScript(name, NET_RECORD_DONE, 120,2));
    if (stopped.status) throw new Error(`${name} never stopped recording`);
    const keep = keptRecording(map, stamp);
    const copy = `cp ${st}/${NET_RECORD_BIN} ${shQuote(keep)} && cp ${st}/${NET_LAYOUT_TXT} ${shQuote(layoutOf(keep))}`;
    if ((await remote(`mkdir -p ${shQuote(keep.replace(/\/[^/]+$/, ""))} && ${copy} && ls -la ${shQuote(keep)} ${shQuote(layoutOf(keep))}`)).status) throw new Error("the recording was not kept");
    say(`kept the recording and its layouts at ${keep} (openark net pull ${keep} copies both here)`);
    if (!/\b[1-9]\d* in \([^)]*\), [1-9]\d* out \(/.test(stopped.out.trim().split("\n").at(-1)??""))
      throw Error("Joined recording missing a direction");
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
    case "convert": return convertRecording(rest);
  }
  console.error("usage: openark net record [--map TheIsland --from-save | --fixture <case> --observer <run>] [--probe-only] [--slot rig-1] [--secs 60] [--keep] | pull <kept recording> | convert <recording.bin> <out.jsonl> [--peer <ip:port>]");
  return 2;
}

if (import.meta.main) process.exitCode = await main(process.argv.slice(2));

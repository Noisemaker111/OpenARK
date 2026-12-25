// `openark net`: the ASE net protocol, module 3 of the native Rust server (games/evolved/ark-net).
//   openark net record --fixture <pinned-case> --observer <stock-run-name> [--slot rig-1] [--secs 60] [--transfer-plan <private.json>]
//       a stock testmap (a clone of a pinned save; arkfix mask 0) records every datagram on its game port while the rig
//       player joins and plays, and writes the server's net layouts while the player is still in. The recording holds
//       player and tribe names: never in Git. Recording for the server's score: bun truth/record.ts stock <scene>.
//       Nothing starts while Jon has a game open, and what is running closes when he opens one.
//   openark net pull <kept recording>   copies a kept recording and its layouts to target/net/ on this PC
//   openark net convert <recording.bin> <out.jsonl> [--peer <ip:port>]
//       offline export for stock-compare. Keep both files private under ignored target/net/.
import { existsSync, mkdirSync, readFileSync, unlinkSync, writeFileSync } from "node:fs";
import { flag } from "./openark-shared.ts";
import { basename, join, resolve } from "node:path";
import { defaultWorkspace } from "../ark-render/tools/vps/build.ts";
import { buildServerLibs } from "../ark-render/tools/vps/live.ts";
import { testmapLineScript } from "../ark-render/tools/vps/testmap.ts";
import { resolveVpsIp } from "../ark-render/tools/lib/env.ts";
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
  refuseWhilePlaying();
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
    refuseWhilePlaying();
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

/** A game nobody here started means Jon is playing: no recording starts, and one that is running ends. */
export function refuseWhilePlaying(): void {
  const say = (cmd: string[]) => Bun.spawnSync(cmd, { windowsHide: true, stderr: "ignore" }).stdout.toString();
  const playing = jonPids().map((p) => `ARK pid ${p}`);
  for (const game of ["ark", "minecraft"]) {
    // Anything but a plain "closed" (no answer, too) counts as playing.
    const line = say(["presence", game, "--exclude-path", "openark-accept"]).split("\n")[0]!.trim();
    if (!/^\w+ closed\b/i.test(line)) playing.push(line || `presence does not answer for ${game}`);
  }
  const app = /0x([0-9a-f]+)/i.exec(say(["reg", "query", "HKCU\\Software\\Valve\\Steam", "/v", "RunningAppID"]))?.[1];
  if (app && Number.parseInt(app, 16)) playing.push(`Steam app ${Number.parseInt(app, 16)}`);
  if (playing.length) throw new Error(`Jon has a game open (${playing.join("; ")}): nothing is recorded while he plays`);
}

const RECORD_USAGE = "usage: openark net record --fixture <case> --observer <run> [--probe-only] [--slot rig-1] [--secs 60] [--transfer-plan <private.json>]";

async function record(args: string[]): Promise<number> {
  const known = ["--fixture", "--observer", "--probe-only", "--slot", "--secs", "--transfer-plan"];
  // A recording boots a server beside the live maps: anything unclear prints this and starts nothing.
  if (args.some((a) => a.startsWith("-") && !known.includes(a)) || !flag(args, "--fixture", "")) {
    console.error(RECORD_USAGE);
    return 2;
  }
  const slot = flag(args, "--slot", "rig-1") as RigSlotName;
  if (!RIG_SLOTS.includes(slot)) throw new Error(`--slot must be one of ${RIG_SLOTS.join(", ")}`);
  refuseWhilePlaying();
  const {recordFixture}=await import("./net-fixture.ts");
  return recordFixture(flag(args,"--fixture",""),flag(args,"--observer",""),slot,Number(flag(args,"--secs","60")),args.includes("--probe-only"),flag(args,"--transfer-plan",""));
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
  console.error(`${RECORD_USAGE} | pull <kept recording> | convert <recording.bin> <out.jsonl> [--peer <ip:port>]`);
  return 2;
}

if (import.meta.main) process.exitCode = await main(process.argv.slice(2));

// `openark net convert <recording.bin> <out.jsonl> [--peer <ip:port>]`: offline export of an ASE net recording for
// offline replay, plus what the server recorder (bun truth/record.ts stock <scene>) uses. Recordings hold player and
// tribe names: keep both files private under ignored target/net/. Nothing here starts ARK.
import { resolve } from "node:path";
import { shQuote, sshRun } from "../ark-render/tools/lib/ssh.ts";
import { jonPids } from "./accept/rig.ts";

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

/** The ports and server password in `ark testmap status <name> --json` (the password goes to the rig on stdin, never printed). */
export function testmapAccess(json: string): { game: number; query: number; password: string } {
  const v = JSON.parse(json.slice(json.indexOf("{"))) as { game_port?: number; query_port?: number; server_password?: string };
  if (!v.game_port || !v.query_port) throw new Error("testmap status has no ports");
  return { game: v.game_port, query: v.query_port, password: v.server_password ?? "" };
}

export function convertRecording(args:string[]) {
  const cargo = process.platform === "win32" ? "cargo.exe" : "cargo";
  return Bun.spawn([cargo, "run", "--quiet", "--offline", "--profile", "fast", "-p", "ark-net",
    "--bin", "arknet", "--", "convert", ...args], {
    cwd: ROOT, stdin: "ignore", stdout: "inherit", stderr: "inherit",
  }).exited;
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

if (import.meta.main) {
  const [verb, ...rest] = process.argv.slice(2);
  if (verb === "convert") process.exitCode = await convertRecording(rest);
  else {
    console.error("usage: openark net convert <recording.bin> <out.jsonl> [--peer <ip:port>]");
    process.exitCode = 2;
  }
}

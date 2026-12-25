// Play once with the real client, then check every server fix against that session without the game.
//   bun tools/accept/replay.ts record <dir> --bin <server> [--save <dir>]
//       starts a loopback server on 27777 (RCON 27779) that logs every input; join with the rig client
//       (`rig.ts openark game console "open 127.0.0.1:27777"`), play each feature once, then
//       `replay.ts rcon doexit`
//   bun tools/accept/replay.ts rcon <command>...
//   bun tools/accept/replay.ts run <dir> --bin <server> [--grep <regex>] [--until <tick>]
//       feeds <dir>/server.log back into that build, from a copy of the save the recording started with, and
//       says which `[net-*]` tags the build now logs more or less often than the recording did, and which
//       channels now send the client something other than the golden run did
//   --bless: keep this run's outgoing bunches as <dir>/golden.out (bless the build before your change)
// A recording holds the players' names and chat: it stays on this PC, never in Git.
import { spawn, spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { connect } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const PASSWORD = "record"; // loopback only
const CONTENT = join(process.env.LOCALAPPDATA ?? tmpdir(), "OpenARK-accept", "server-content");

/** The arguments a recording and its replays share; only the ports, the world folders and record/replay differ. */
function serveArgs(dir: string, state: string, ports: [number, number, number]): string[] {
  return [
    "serve", "--game-port", `${ports[0]}`, "--query-port", `${ports[1]}`, "--rcon-port", `${ports[2]}`,
    "--admin-password", PASSWORD, "--server-name", "OpenARK Blood Replay", "--map", "TheIsland",
    "--map-dir", CONTENT, "--save-dir", join(state, "save"), "--cluster-dir", join(state, "cluster"),
    "--cluster-id", "replay", "--dynamic-config", join(dir, "dynamic.ini"),
  ];
}

/** `[net-xxx]` tag counts of a server log. */
export function netTags(log: string): Map<string, number> {
  const tags = new Map<string, number>();
  for (const m of log.matchAll(/^\[(net-[a-z0-9-]+)\]/gm)) tags.set(m[1]!, (tags.get(m[1]!) ?? 0) + 1);
  return tags;
}

export function tagDiff(recorded: string, replayed: string): string[] {
  const a = netTags(recorded), b = netTags(replayed);
  // Steam's layer (`net-sns`) sits below what is recorded.
  return [...new Set([...a.keys(), ...b.keys()])].sort()
    .filter((t) => t !== "net-sns" && a.get(t) !== b.get(t))
    .map((t) => `${t}: recorded ${a.get(t) ?? 0}, replayed ${b.get(t) ?? 0}`);
}

/** Outgoing `[out] <tick> <peer> <channel> <flags> <bits> <hash>` lines up to `until`, by peer and channel. */
function outStreams(log: string, until: number): Map<string, string[][]> {
  const streams = new Map<string, string[][]>();
  for (const line of log.split("\n")) {
    if (!line.startsWith("[out] ")) continue;
    const [, tick, peer, channel, flags, bits, hash] = line.trimEnd().split(" ");
    if (Number(tick) > until) continue;
    const key = `peer ${peer} channel ${channel}`;
    let s = streams.get(key);
    if (!s) streams.set(key, (s = []));
    s.push([tick!, flags!, bits!, hash!]);
  }
  return streams;
}

/** What the client now receives differently: one line per channel, earliest first. Ticks, flags and payloads count. */
export function outDiff(golden: string, now: string, until = Infinity): string[] {
  const a = outStreams(golden, until), b = outStreams(now, until);
  const rows: { tick: number; text: string }[] = [];
  for (const key of new Set([...a.keys(), ...b.keys()])) {
    const x = a.get(key) ?? [], y = b.get(key) ?? [];
    let i = 0;
    while (i < x.length && i < y.length && x[i]!.join() === y[i]!.join()) i++;
    if (i === x.length && i === y.length) continue;
    const show = (r?: string[]) => (r ? `tick ${r[0]} ${r[1]} ${r[2]} bits` : "nothing");
    const tick = Number((x[i] ?? y[i])![0]);
    rows.push({ tick, text: `${key}: ${x.length} -> ${y.length} bunches, first differs: was ${show(x[i])}, now ${show(y[i])}` });
  }
  return rows.sort((p, q) => p.tick - q.tick).map((r) => r.text);
}

async function record(dir: string, bin: string, save?: string): Promise<void> {
  const logPath = join(dir, "server.log");
  if (existsSync(logPath)) throw new Error(`${dir} already holds a recording; use a new folder`);
  mkdirSync(join(dir, "start", "save"), { recursive: true });
  mkdirSync(join(dir, "start", "cluster"), { recursive: true });
  if (save) cpSync(save, join(dir, "start", "save"), { recursive: true });
  cpSync(join(dir, "start"), join(dir, "live"), { recursive: true });
  writeFileSync(join(dir, "dynamic.ini"), "TamingSpeedMultiplier=20.0\nOverrideOfficialDifficulty=5.0\n");
  const out = openSync(logPath, "w");
  const args = [...serveArgs(dir, join(dir, "live"), [27777, 27778, 27779]), "--autosave-ticks", "900", "--record-net"];
  const server = spawn(bin, args, { detached: true, stdio: ["ignore", out, out], windowsHide: true });
  server.unref();
  const t0 = Date.now();
  const up = spawnSync("watch-run", ["wait", "--log", logPath, "--until", "^READY ", "--pid", `${server.pid}`, "--timeout", "60s"], { encoding: "utf8", windowsHide: true });
  if (up.status !== 0) throw new Error(`the server did not start:\n${readFileSync(logPath, "utf8").slice(-1500)}`);
  await rcon("forceupdatedynamicconfig");
  console.log(`recording into ${dir} (${((Date.now() - t0) / 1000).toFixed(1)}s to start)`);
}

/** `--until <tick>`: only the inputs up to that tick, to check something early in a long session. */
function replay(dir: string, bin: string, grep?: string, until?: number, bless?: boolean): void {
  const state = mkdtempSync(join(tmpdir(), "openark-replay-"));
  try {
    cpSync(join(dir, "start"), state, { recursive: true });
    const t0 = Date.now();
    let log_ = join(dir, "server.log");
    if (until !== undefined) {
      const kept = readFileSync(log_, "utf8").split("\n").filter((l) => l.startsWith("[rec] ") && Number(l.split(" ")[1]) <= until);
      log_ = join(state, "inputs.log");
      writeFileSync(log_, kept.join("\n"));
    }
    const args = [...serveArgs(dir, state, [27877, 27878, 27879]), "--replay-net", log_];
    const r = spawnSync(bin, args, { encoding: "utf8", maxBuffer: 1 << 29, timeout: 115_000, windowsHide: true });
    const log = `${r.stdout ?? ""}${r.stderr ?? ""}`;
    writeFileSync(join(dir, "replay.log"), log);
    const done = log.split("\n").find((l) => l.startsWith("REPLAY ok"));
    if (!done) throw new Error(`replay failed (exit ${r.status}):\n${log.slice(-1500)}`);
    console.log(`${done.trim()}; ${((Date.now() - t0) / 1000).toFixed(1)}s with server start`);
    if (until === undefined) {
      const diff = tagDiff(readFileSync(join(dir, "server.log"), "utf8"), log);
      console.log(diff.length ? diff.join("\n") : "every [net-*] tag as often as in the recording");
    }
    const golden = join(dir, "golden.out");
    const out = log.split("\n").filter((l) => l.startsWith("[out] ")).join("\n");
    if (bless) {
      if (until !== undefined) throw new Error("--bless takes the whole session, without --until");
      writeFileSync(golden, out);
      console.log(`blessed ${out.split("\n").length} outgoing bunches`);
    } else if (existsSync(golden)) {
      const sent = outDiff(readFileSync(golden, "utf8"), out, until);
      console.log(sent.length ? `the client is sent something else on ${sent.length} channel(s):\n${sent.slice(0, 12).join("\n")}` : "the client is sent exactly what the golden run sent");
    } else console.log("no golden.out: run the build before your change with --bless to compare what the client is sent");
    if (grep) console.log(log.split("\n").filter((l) => new RegExp(grep).test(l)).slice(-60).join("\n"));
  } finally {
    rmSync(state, { recursive: true, force: true });
  }
}

/** One Source RCON command on the recording server. */
export function rcon(command: string, port = 27779): Promise<string> {
  const packet = (id: number, kind: number, body: string) => {
    const b = Buffer.alloc(14 + Buffer.byteLength(body));
    b.writeInt32LE(b.length - 4, 0);
    b.writeInt32LE(id, 4);
    b.writeInt32LE(kind, 8);
    b.write(body, 12);
    return b;
  };
  return new Promise((done, fail) => {
    const sock = connect(port, "127.0.0.1", () => sock.write(packet(1, 3, PASSWORD)));
    let buf = Buffer.alloc(0), sent = false;
    sock.setTimeout(10_000, () => sock.destroy(new Error(`RCON ${command}: no reply`)));
    sock.on("error", fail);
    sock.on("data", (d: Buffer) => {
      buf = Buffer.concat([buf, d]);
      while (buf.length >= 4 && buf.length >= buf.readInt32LE(0) + 4) {
        const size = buf.readInt32LE(0) + 4;
        const id = buf.readInt32LE(4), kind = buf.readInt32LE(8), body = buf.toString("utf8", 12, size - 2);
        buf = buf.subarray(size);
        if (!sent && kind === 2) {
          if (id === -1) return sock.destroy(new Error("RCON password refused"));
          sent = true;
          sock.write(packet(2, 2, command));
        } else if (sent && id === 2) {
          sock.end();
          return done(body);
        }
      }
    });
  });
}

if (import.meta.main) {
  const [verb, ...rest] = process.argv.slice(2);
  const flag = (name: string) => {
    const i = rest.indexOf(name);
    return i < 0 ? undefined : rest[i + 1];
  };
  const bin = flag("--bin");
  if (verb === "rcon" && rest.length) for (const c of rest) console.log(await rcon(c));
  else if ((verb === "record" || verb === "run") && rest[0] && bin) {
    if (!existsSync(CONTENT)) throw new Error(`no server content at ${CONTENT} (copy the server's ShooterGame/Content there once)`);
    if (verb === "record") await record(resolve(rest[0]), resolve(bin), flag("--save"));
    else replay(resolve(rest[0]), resolve(bin), flag("--grep"), flag("--until") ? Number(flag("--until")) : undefined, rest.includes("--bless"));
  } else console.log("usage: bun tools/accept/replay.ts record <dir> --bin <server> [--save <dir>] | rcon <command>... | run <dir> --bin <server> [--grep <regex>] [--until <tick>] [--bless]");
}

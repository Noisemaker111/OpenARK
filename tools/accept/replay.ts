// Play each feature once with the real client, then check server fixes against those recordings without the game.
// A corpus is a folder with one recording per feature, each starting from a save, so one replays without the others.
//   bun tools/accept/replay.ts record <corpus> <feature> --bin <server> [--from <feature>]
//       starts a loopback server on 27777 (RCON 27779) that logs every input, from the save `--from` (default: the
//       last recorded feature; `fresh`: an empty world) ended with; join with the rig client, play that feature, `replay.ts rcon doexit`
//   bun tools/accept/replay.ts rcon <command>...
//   bun tools/accept/replay.ts run <corpus> [<feature>...] --bin <server> [--bless] [--grep <regex>] [--until <tick>]
//       feeds each recording back into that build (four at a time) and says which `[net-*]` tags it now logs more or
//       less often than the recording did, and which channels now send the client something other than the golden
//       run did. --bless keeps this run's outgoing bunches as golden (bless the build before your change)
//   bun tools/accept/replay.ts query <corpus> <regex>
//       no server: the lines of the last runs that match (an RPC, item, actor or feature name), with their tick and
//       what was sent to the client in it
// A recording holds the players' names and chat: it stays on this PC, never in Git.
import { spawn, spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, mkdtempSync, openSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { connect } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const PASSWORD = "record"; // loopback only
const CONTENT = join(process.env.LOCALAPPDATA ?? tmpdir(), "OpenARK-accept", "server-content");
const PARALLEL = 4;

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

/** `[tick, line, sent]` for every decision of a replayed log; movement is left out, it is most of the log. */
export type Event = [number, string, string];

export function indexLog(log: string): Event[] {
  const events: Event[] = [];
  const sent = new Map<number, string[]>();
  let waiting: Event[] = [];
  for (const line of log.split("\n")) {
    if (line.startsWith("[out] ")) {
      const [, tick, , channel, flags, bits] = line.split(" ");
      // A tick's decisions are logged before what that tick sends.
      for (const e of waiting) e[0] = Number(tick);
      waiting = [];
      let s = sent.get(Number(tick));
      if (!s) sent.set(Number(tick), (s = []));
      s.push(`ch${channel} ${flags} ${bits}b`);
    } else if ((line.startsWith("[net-") && !line.startsWith("[net-move]")) || line.startsWith("[NOT-1:1]")) {
      const e: Event = [0, line.trimEnd(), ""];
      events.push(e);
      waiting.push(e);
    }
  }
  for (const e of events) e[2] = (sent.get(e[0]) ?? []).slice(0, 12).join(", ");
  return events;
}

/** The recorded features of a corpus, oldest first. */
function features(corpus: string): string[] {
  if (!existsSync(corpus)) return [];
  const log = (f: string) => join(corpus, f, "server.log");
  return readdirSync(corpus).filter((f) => existsSync(log(f))).sort((a, b) => statSync(log(a)).mtimeMs - statSync(log(b)).mtimeMs);
}

export function query(corpus: string, pattern: string): string[] {
  const re = new RegExp(pattern, "i");
  const out: string[] = [];
  for (const f of features(corpus)) {
    const index = join(corpus, f, "index.json");
    if (!existsSync(index)) {
      out.push(`${f}: not replayed yet (run it once to index it)`);
      continue;
    }
    const events = JSON.parse(readFileSync(index, "utf8")) as Event[];
    const all = re.test(f);
    for (const [tick, line, sent] of events) {
      if (all ? line.startsWith("[NOT-1:1]") : !re.test(line)) continue;
      out.push(`${f} @${tick} ${line}${sent ? `  -> sent ${sent}` : ""}`);
    }
    if (all) out.push(`${f}: ${[...netTags(events.map((e) => e[1]).join("\n"))].map(([t, n]) => `${t} ${n}`).join(", ")}`);
  }
  return out;
}

async function record(corpus: string, feature: string, bin: string, from?: string): Promise<void> {
  const dir = join(corpus, feature);
  const logPath = join(dir, "server.log");
  if (existsSync(logPath)) throw new Error(`${dir} already holds a recording; use a new feature name`);
  // `--from fresh`: an empty world.
  const before = from === "fresh" ? undefined : (from ?? features(corpus).at(-1));
  const start = join(dir, "start");
  mkdirSync(join(start, "save"), { recursive: true });
  mkdirSync(join(start, "cluster"), { recursive: true });
  if (before) {
    const ended = join(corpus, before, "live");
    if (!existsSync(ended)) throw new Error(`${ended} is gone: nothing to start from`);
    cpSync(ended, start, { recursive: true });
  }
  cpSync(start, join(dir, "live"), { recursive: true });
  writeFileSync(join(dir, "dynamic.ini"), "TamingSpeedMultiplier=20.0\nOverrideOfficialDifficulty=5.0\n");
  const out = openSync(logPath, "w");
  const args = [...serveArgs(dir, join(dir, "live"), [27777, 27778, 27779]), "--autosave-ticks", "900", "--record-net"];
  const server = spawn(bin, args, { detached: true, stdio: ["ignore", out, out], windowsHide: true });
  server.unref();
  const t0 = Date.now();
  const up = spawnSync("watch-run", ["wait", "--log", logPath, "--until", "^READY ", "--pid", `${server.pid}`, "--timeout", "60s"], { encoding: "utf8", windowsHide: true });
  if (up.status !== 0) throw new Error(`the server did not start:\n${readFileSync(logPath, "utf8").slice(-1500)}`);
  await rcon("forceupdatedynamicconfig");
  console.log(`recording ${feature}${before ? ` from where ${before} ended` : ""} (${((Date.now() - t0) / 1000).toFixed(1)}s to start)`);
}

interface RunOptions { grep?: string; until?: number; bless?: boolean }

async function replay(dir: string, bin: string, slot: number, opts: RunOptions): Promise<string> {
  const state = mkdtempSync(join(tmpdir(), "openark-replay-"));
  try {
    cpSync(join(dir, "start"), state, { recursive: true });
    const t0 = Date.now();
    let input = join(dir, "server.log");
    if (opts.until !== undefined) {
      const kept = readFileSync(input, "utf8").split("\n").filter((l) => l.startsWith("[rec] ") && Number(l.split(" ")[1]) <= opts.until!);
      input = join(state, "inputs.log");
      writeFileSync(input, kept.join("\n"));
    }
    const port = 27877 + slot * 10;
    const p = Bun.spawn([bin, ...serveArgs(dir, state, [port, port + 1, port + 2]), "--replay-net", input], { stdout: "pipe", stderr: "pipe", windowsHide: true, signal: AbortSignal.timeout(115_000) });
    const [stdout, stderr] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
    const code = await p.exited;
    const log = `${stdout}${stderr}`.replaceAll("\r", "");
    writeFileSync(join(dir, "replay.log"), log);
    const done = log.split("\n").find((l) => l.startsWith("REPLAY ok"));
    if (!done) throw new Error(`replay of ${dir} failed (exit ${code}):\n${log.slice(-1500)}`);
    const report = [`${done.trim()}; ${((Date.now() - t0) / 1000).toFixed(1)}s with server start`];
    if (opts.until === undefined) {
      writeFileSync(join(dir, "index.json"), JSON.stringify(indexLog(log)));
      const diff = tagDiff(readFileSync(join(dir, "server.log"), "utf8").replaceAll("\r", ""), log);
      report.push(...(diff.length ? diff : ["every [net-*] tag as often as in the recording"]));
    }
    const golden = join(dir, "golden.out");
    const out = log.split("\n").filter((l) => l.startsWith("[out] ")).join("\n");
    // Recordings that logged what the live server sent say whether this replay is faithful to that run.
    const live = readFileSync(join(dir, "server.log"), "utf8").replaceAll("\r", "");
    if (live.includes("\n[out] ")) {
      const off = outDiff(live, out, opts.until);
      report.push(...(off.length ? [`differs from the live run on ${off.length} channel(s):`, ...off.slice(0, 6)] : ["sends exactly what the live run sent"]));
    }
    if (opts.bless) {
      writeFileSync(golden, out);
      report.push(`blessed ${out.split("\n").length} outgoing bunches`);
    } else if (existsSync(golden)) {
      const sent = outDiff(readFileSync(golden, "utf8"), out, opts.until);
      report.push(...(sent.length ? [`the client is sent something else on ${sent.length} channel(s):`, ...sent.slice(0, 12)] : ["the client is sent exactly what the golden run sent"]));
    } else report.push("no golden.out: run the build before your change with --bless to compare what the client is sent");
    if (opts.grep) report.push(...log.split("\n").filter((l) => new RegExp(opts.grep!).test(l)).slice(-60));
    return report.join("\n");
  } finally {
    rmSync(state, { recursive: true, force: true });
  }
}

/** Every named feature (all of them by default), `PARALLEL` at a time; false when one failed to replay. */
async function run(corpus: string, names: string[], bin: string, opts: RunOptions): Promise<boolean> {
  const all = features(corpus);
  const unknown = names.filter((n) => !all.includes(n));
  if (unknown.length || !all.length) throw new Error(`no recording ${unknown.join(", ")} in ${corpus} (has: ${all.join(", ") || "none"})`);
  const queue = names.length ? [...names] : all;
  let ok = true;
  await Promise.all(Array.from({ length: Math.min(PARALLEL, queue.length) }, async (_, slot) => {
    for (let f = queue.shift(); f; f = queue.shift()) {
      try {
        console.log(`== ${f}\n${await replay(join(corpus, f), bin, slot, opts)}`);
      } catch (e) {
        ok = false;
        console.log(`== ${f}\n${e instanceof Error ? e.message : e}`);
      }
    }
  }));
  return ok;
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
  const valued = ["--bin", "--from", "--grep", "--until"];
  const flag = (name: string) => {
    const i = rest.indexOf(name);
    return i < 0 ? undefined : rest[i + 1];
  };
  const words = rest.filter((a, i) => !a.startsWith("--") && !valued.includes(rest[i - 1] ?? ""));
  const [corpus, ...names] = words;
  const bin = flag("--bin");
  if (verb === "rcon" && rest.length) for (const c of rest) console.log(await rcon(c));
  else if (verb === "query" && corpus && names[0]) console.log(query(resolve(corpus), names[0]).slice(-80).join("\n") || "nothing matches");
  else if ((verb === "record" || verb === "run") && corpus && bin && (verb === "run" || names.length === 1)) {
    if (!existsSync(CONTENT)) throw new Error(`no server content at ${CONTENT} (copy the server's ShooterGame/Content there once)`);
    const until = flag("--until");
    if (until && rest.includes("--bless")) throw new Error("--bless takes the whole recording, without --until");
    if (verb === "record") await record(resolve(corpus), names[0]!, resolve(bin), flag("--from"));
    else if (!(await run(resolve(corpus), names, resolve(bin), { grep: flag("--grep"), until: until ? Number(until) : undefined, bless: rest.includes("--bless") }))) process.exit(1);
  } else console.log("usage: bun tools/accept/replay.ts record <corpus> <feature> --bin <server> [--from <feature>] | rcon <command>... | run <corpus> [<feature>...] --bin <server> [--bless] [--grep <regex>] [--until <tick>] | query <corpus> <regex>");
}

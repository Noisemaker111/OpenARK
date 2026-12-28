#!/usr/bin/env bun
// The one release: what is on main, live at once, under one version. Only on Jon's word: `openark ship` asks GitHub for it, and
// only .github/workflows/release.yml runs this.
//
//   bun tools/release.ts newest    everything on main now (waits until GitHub has built it)
//   bun tools/release.ts vX.Y.Z    that build again: the way back to an older one
//   bun tools/release.ts back      takes the last release back: the server and what players are offered, as before it
//
// The server goes first, with everyone playing: its libraries, website, mods and settings, and it answers from the running
// game (blood/panel/follow.blood). Players get their files and OpenARK.exe only then. When any part fails, all of it goes back:
// the server to what it ran, and players are offered what they were offered before.
import { cpSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { loadSigningKey } from "../ark-render/tools/publish-client-dll.ts";
import { versionCode } from "./release-version.ts";
import { type Build, buildsIn, changesSince, fetched, gh, namedVersion, readBuild, RELEASE, REPO, run, serverFiles, signedBuild, work } from "./server-build.ts";
import { DEFAULT_URL } from "./server-mcp.ts";

const ROOT = resolve(import.meta.dir, "..");
/** A changeover of every map with players on, and a way back. */
const TAKEN_WITHIN_MS = 80 * 60_000;
const BUILT_WITHIN_MS = 60 * 60_000;

export interface BoxSays { live?: { version?: string; left?: string } | null; refused?: { version?: string; why?: string } | null }
/** One release on GitHub that players' apps or games read. */
export interface Offer { tag: string; hidden: boolean; newest: boolean }

/** Everything a release touches. */
export interface World {
  /** null: this server cannot take releases yet. */
  server(): Promise<BoxSays | null>;
  giveServer(version: string, back: boolean): Promise<void>;
  offers(): Promise<Offer[]>;
  setOffer(o: Offer): Promise<void>;
  /** What a player's PC gets when it asks now. */
  playersGet(): Promise<{ files: string; app: string }>;
  wait(ms: number): Promise<void>;
  say(line: string): void;
}

/** The server's own answer about a build it was given; null while it is still at it. */
export function outcome(box: BoxSays, want: string): { ok: boolean; why: string } | null {
  if (box.live?.version === want) return { ok: true, why: `the server runs ${want}` };
  if (box.refused?.version === want) return { ok: false, why: `the server went back from ${want}: ${box.refused.why ?? "no reason given"}` };
  return null;
}

/** What players are offered once `want` is out: both its releases, none newer, the app's as the newest. */
export function offersFor(want: string, now: Offer[]): Offer[] {
  const of = (tag: string) => /^(?:payload-)?(v\d+\.\d+\.\d+)$/.exec(tag)?.[1];
  return now.flatMap((o): Offer[] => {
    const v = of(o.tag);
    if (!v) return [];
    if (v === want) return [{ tag: o.tag, hidden: false, newest: o.tag === want }];
    return !o.hidden && versionCode(v) > versionCode(want) ? [{ tag: o.tag, hidden: true, newest: false }] : [];
  });
}

/** What players are offered once `gone` is taken back and the server runs `now`: that build's, or what was newest before. */
export function offersWithout(gone: string, now: string, all: Offer[]): Offer[] {
  if (all.some((o) => o.tag === now)) return offersFor(now, all);
  const left = all.filter((o) => !o.hidden && !o.tag.endsWith(gone) && /^(?:payload-)?v\d+\.\d+\.\d+$/.test(o.tag));
  const newest = left.sort((a, b) => versionCode(b.tag.replace("payload-", "")) - versionCode(a.tag.replace("payload-", "")))[0];
  if (!newest) throw new Error(`nothing else to offer players than ${gone}`);
  return [{ ...newest, newest: true }, ...all.filter((o) => !o.hidden && [gone, `payload-${gone}`].includes(o.tag)).map((o) => ({ tag: o.tag, hidden: true, newest: false }))];
}

async function until<T>(w: World, within: number, every: number, look: () => Promise<T | null>): Promise<T | null> {
  for (let gone = 0; ; gone += every) {
    const got = await look();
    if (got !== null || gone >= within) return got;
    await w.wait(every);
  }
}

/** Puts `want` on the server and then before players, or leaves everything as it was and fails. */
export async function release(want: string, w: World): Promise<void> {
  const box = await w.server();
  if (!box) throw new Error("the server cannot take releases yet: ark-render/crates/panel/deploy/take-releases.sh sets that up once. Nothing changed.");
  const before = await w.offers();
  const next = offersFor(want, before);
  if (next.filter((o) => !o.hidden).length !== 2) throw new Error(`${want} lacks the players' files or the app on GitHub. Nothing changed.`);
  const was = box.live?.version;

  await w.giveServer(want, false);
  // Its website restarts on the way, so an unanswered question is no answer.
  const said = await until(w, TAKEN_WITHIN_MS, 10_000, async () => {
    const b = await w.server().catch(() => null);
    return b && outcome(b, want);
  });
  try {
    if (!said?.ok) throw new Error(said?.why ?? `the server did not take ${want} within ${TAKEN_WITHIN_MS / 60_000} min`);
    w.say(said.why);
    // The app last: it is what says there is something new.
    for (const o of [...next].sort((a, b) => Number(a.newest) - Number(b.newest))) await w.setOffer(o);
    const got = await until(w, 120_000, 5_000, async () => {
      const g = await w.playersGet().catch(() => null);
      return g && g.files === want && g.app === want ? g : null;
    });
    if (!got) throw new Error(`players do not get ${want} from GitHub`);
    w.say(`players get ${want}: the app and their files`);
    // The map ran on it all this while; a crash has sent it back by itself.
    const after = await until(w, 60_000, 5_000, () => w.server().catch(() => null));
    const now = after && outcome(after, want);
    if (!now?.ok) throw new Error(now?.why ?? "the server stopped answering");
    w.say(after?.live?.left ? `The running game does not hold everything, as before this release: ${after.live.left}` : "read back from the running game: it holds everything");
  } catch (e) {
    const failed: string[] = [];
    const back = next.map((o) => before.find((b) => b.tag === o.tag)!);
    const newest = before.find((b) => b.newest);
    if (newest && !back.some((b) => b.tag === newest.tag)) back.push(newest);
    for (const o of back.sort((a, b) => Number(a.newest) - Number(b.newest))) await w.setOffer(o).catch((x: Error) => failed.push(`${o.tag}: ${x.message}`));
    if (was !== want && !(said && !said.ok)) {
      try {
        await w.giveServer(want, true);
        const left = await until(w, TAKEN_WITHIN_MS, 10_000, async () => {
          const b = await w.server().catch(() => null);
          return b?.live?.version && b.live.version !== want ? b : null;
        });
        if (!left) failed.push(`the server still runs ${want}`);
      } catch (x) {
        failed.push(`the server: ${(x as Error).message}`);
      }
    }
    throw new Error(`${(e as Error).message}. ${failed.length ? `NOT everything went back: ${failed.join("; ")}` : "Everything is back as it was."}`);
  }
}

/** Takes the live release back. The server first; players are offered the older ones when it runs what it ran before. */
export async function takeBack(w: World): Promise<string> {
  const live = (await w.server())?.live?.version;
  const all = await w.offers();
  if (!live || !all.some((o) => o.tag === live)) throw new Error(`the server runs ${live ?? "nothing a release gave it"}: there is no release to take back. Nothing changed.`);
  await w.giveServer(live, true);
  const now = await until(w, TAKEN_WITHIN_MS, 10_000, async () => {
    const v = (await w.server().catch(() => null))?.live?.version;
    return v && v !== live ? v : null;
  });
  if (!now) throw new Error(`the server still runs ${live}; players are offered what they were`);
  w.say(`the server went back from ${live} to ${now === "before" ? "what it ran before its first release" : now}`);
  const next = offersWithout(live, now, all);
  // The one to offer first, so there is never none.
  for (const o of next.sort((a, b) => Number(a.hidden) - Number(b.hidden))) await w.setOffer(o);
  const offered = next.find((o) => o.newest)!.tag.replace("payload-", "");
  w.say(`players are offered ${offered}; a PC that already has ${live} keeps it`);
  return offered;
}

async function anonymous(name: string): Promise<Record<string, unknown>> {
  const r = await fetch(`https://github.com/${REPO}/releases/latest/download/${name}`, { signal: AbortSignal.timeout(20_000), cache: "no-store" });
  if (!r.ok) throw new Error(`${name}: ${r.status}`);
  return (await r.json()) as Record<string, unknown>;
}

const github: World = {
  async server() {
    const r = await fetch(`${DEFAULT_URL}/api/server.json`, { signal: AbortSignal.timeout(20_000) });
    if (r.status === 404) return null;
    if (!r.ok) throw new Error(`the server answered ${r.status}`);
    const v = (await r.json()) as BoxSays;
    return "live" in v ? v : null;
  },
  async giveServer(version, back) {
    const pointer = fetched(RELEASE, `build-${version}.json`);
    const given = join(work, "build.json");
    if (back) writeFileSync(given, signedBuild({ ...readBuild(pointer), back: true } satisfies Build, loadSigningKey().priv));
    else cpSync(pointer, given);
    gh("release", "upload", RELEASE, given, "--clobber");
  },
  async offers() {
    const all = JSON.parse(gh("release", "list", "--limit", "200", "--json", "tagName,isDraft,isLatest")) as { tagName: string; isDraft: boolean; isLatest: boolean }[];
    return all.map((r) => ({ tag: r.tagName, hidden: r.isDraft, newest: r.isLatest }));
  },
  async setOffer(o) {
    gh("release", "edit", o.tag, `--draft=${o.hidden}`, ...(o.hidden ? [] : [`--latest=${o.newest}`]));
  },
  async playersGet() {
    const [files, app] = await Promise.all([anonymous("ark-payload.manifest.json"), anonymous("version.json")]);
    return { files: files.version === versionCode(String(app.tag)) ? String(app.tag) : `code ${files.version}`, app: String(app.tag) };
  },
  wait: (ms) => Bun.sleep(ms),
  say: (line) => console.log(line),
};

/** The newest build, once it holds everything on main as main is now. */
async function newestOfMain(): Promise<string> {
  const main = run(["git", "rev-parse", "origin/main"]);
  const end = Date.now() + BUILT_WITHIN_MS;
  while (Date.now() < end) {
    const builds = buildsIn(serverFiles());
    if (builds.length) {
      const newest = namedVersion("newest", builds);
      const build = readBuild(fetched(RELEASE, `build-${newest}.json`));
      run(["git", "fetch", "-q", "origin", "main"]);
      const holds = Bun.spawnSync(["git", "merge-base", "--is-ancestor", main, build.commit], { cwd: ROOT }).exitCode === 0;
      if (holds || !changesSince(build, main).any) return newest;
    }
    const runs = JSON.parse(gh("run", "list", "--workflow", "build.yml", "--branch", "main", "--limit", "5", "--json", "status,conclusion,headSha")) as { status: string }[];
    if (!runs.some((r) => r.status !== "completed")) {
      console.log("main has work no build holds yet: building it");
      gh("workflow", "run", "build.yml", "--ref", "main");
    }
    await Bun.sleep(30_000);
  }
  throw new Error("GitHub did not build main within an hour: gh run list --workflow build.yml. Nothing changed.");
}

/** main says what is live. */
function recordOnMain(version: string): void {
  for (let i = 0; ; i++) {
    run(["git", "fetch", "-q", "origin", "main"]);
    run(["git", "checkout", "-q", "-B", "main", "origin/main"]);
    const path = join(ROOT, "server.json");
    const file = JSON.parse(readFileSync(path, "utf8")) as Record<string, unknown>;
    if (file.version === version) return;
    writeFileSync(path, `${JSON.stringify({ ...file, version }, null, 2)}\n`);
    run(["git", "-c", "user.name=github-actions[bot]", "-c", "user.email=41898282+github-actions[bot]@users.noreply.github.com", "commit", "-qm", `Released ${version}`, "--", "server.json"]);
    try {
      run(["git", "push", "-q", "origin", "HEAD:main"]);
      return;
    } catch (e) {
      if (i === 4) throw new Error(`${version} is live, but main does not say so yet: ${(e as Error).message}`);
    }
  }
}

if (import.meta.main) {
  try {
    const ask = process.argv[2];
    if (!ask) throw new Error("newest, vX.Y.Z or back");
    if (ask === "back") {
      recordOnMain(await takeBack(github));
      process.exit(0);
    }
    const want = ask === "newest" ? await newestOfMain() : namedVersion(ask, buildsIn(serverFiles()));
    await release(want, github);
    recordOnMain(want);
    console.log(`${want} is live: servers, settings, mods, website, players' files and the app`);
  } catch (e) {
    console.error(`::error::${(e as Error).message}`);
    process.exit(1);
  }
}

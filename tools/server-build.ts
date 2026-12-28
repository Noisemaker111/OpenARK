#!/usr/bin/env bun
// GitHub makes every merge into one signed build of everything the server and its players run, and the server takes it by
// itself (blood/panel/follow.blood). Only .github/workflows/build.yml runs this; `openark ship` says when.
//
//   bun tools/server-build.ts plan             what this commit has to compile (the rest comes from the build before)
//   bun tools/server-build.ts pack <compiled>  one archive for the server, one draft release for players
//   bun tools/server-build.ts name <version>   writes server.json's `version`: newest, latest (every merge) or vX.Y.Z
//   bun tools/server-build.ts live             gives the server the build server.json's `version` names, then players
//
// Release `server` holds the archives, `build-vX.Y.Z.json` beside each, and `build.json`: the one the server should run.
// Players' files stay a draft until the server runs that build, so a build the server sent back never reaches a player.
import { type KeyObject, sign } from "node:crypto";
import { appendFileSync, chmodSync, cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { buildSignedManifest, loadSigningKey } from "../ark-render/tools/publish-client-dll.ts";
import { requireSymbolsFresh, FROM_GAME } from "../ark-render/tools/symbols.ts";
import { inputsHash } from "./app-release.ts";
import { sha256File } from "./kit/fs.ts";
import { packMods, PAYLOAD_MODS, requireMods, withMods } from "./payload-mods.ts";
import { versionCode, versionLabel } from "./release-version.ts";
import { DEFAULT_URL } from "./server-mcp.ts";
import { lanePaths, payloadCode, payloadInputs } from "./ship-inputs.ts";

const ROOT = resolve(import.meta.dir, "..");
const REPO = "Noisemaker111/OpenARK";
const RELEASE = "server";
const SITE = "ark-render/crates/panel/static/dist";
const KEEP = 6;
/** A changeover of every map with players on, and a way back. */
const TAKEN_WITHIN_MS = 80 * 60_000;

/** `programs`: each compiled file's hash, so `openark ship --dry-run` can say which ones a release changes. */
export interface Build { version: string; commit: string; sha256: string; programs: Record<string, string> }
export interface Changes { any: boolean; server: boolean; panel: boolean; client: boolean }

/** What the server checks: the text it was given, signed as it is. */
export function signedBuild(build: Build, key: KeyObject): string {
  const text = JSON.stringify(build);
  return JSON.stringify({ build: text, sig: sign(null, Buffer.from(`openark-server-build-v1\n${text}`), key).toString("hex") });
}

/** One past every version ever given out, in either series: players' games never take a lower one. */
export function nextVersion(tags: string[]): string {
  const codes = tags.flatMap((t) => /^(?:payload-|build-|openark-server-)?(v\d+\.\d+\.\d+)(?:\.json|\.tar\.gz)?$/.exec(t)?.[1] ?? []).map(versionCode);
  return versionLabel(Math.max(0, ...codes) + 1);
}

/** The build the file names, or null when there is none like it. */
export function wantedVersion(asked: unknown, builds: string[]): string | null {
  const newest = [...builds].sort((a, b) => versionCode(b) - versionCode(a))[0] ?? null;
  return asked === "latest" ? newest : builds.find((b) => b === asked) ?? null;
}

const under = (file: string, paths: string[]) => paths.some((p) => file === p || file.startsWith(`${p}/`));

/** What the files changed since the last build ask for. `server.json` without its `version` is part of a build. */
export function changesOf(files: string[], root: string, fileChanged: boolean): Changes {
  const lanes = lanePaths(root);
  const code = payloadCode(root);
  const [server, panel, client] = [lanes.server, lanes.panel, code].map((paths) => files.some((f) => under(f, paths)));
  const rest = files.some((f) => under(f, [...lanes.mods, PAYLOAD_MODS]));
  return { any: server! || panel! || client! || rest || fileChanged, server: server!, panel: panel!, client: client! };
}

function run(cmd: string[], cwd = ROOT, quiet = false): string {
  const p = Bun.spawnSync(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) throw new Error(`${cmd.slice(0, 4).join(" ")} failed (${p.exitCode}): ${p.stderr.toString().trim().slice(-800)}`);
  if (!quiet) for (const l of p.stderr.toString().trim().split("\n").filter(Boolean)) console.log(`  ${l}`);
  return p.stdout.toString().trim();
}
const gh = (...args: string[]) => run(["gh", ...args, "-R", REPO], ROOT, true);

/** Names of the `server` release's files; it is made the first time. */
function serverFiles(): string[] {
  const p = Bun.spawnSync(["gh", "release", "view", RELEASE, "-R", REPO, "--json", "assets"], { stdout: "pipe", stderr: "pipe" });
  if (p.exitCode === 0) return (JSON.parse(p.stdout.toString()) as { assets: { name: string }[] }).assets.map((a) => a.name);
  if (!p.stderr.toString().includes("not found")) throw new Error(p.stderr.toString().trim());
  return [];
}
const buildsIn = (files: string[]) => files.flatMap((f) => /^build-(v\d+\.\d+\.\d+)\.json$/.exec(f)?.[1] ?? []);

const work = join(ROOT, "target", "server-build");
function fetched(release: string, name: string): string {
  mkdirSync(work, { recursive: true });
  gh("release", "download", release, "-p", name, "-D", work, "--clobber");
  return join(work, name);
}
const readBuild = (path: string) => JSON.parse((JSON.parse(readFileSync(path, "utf8")) as { build: string }).build) as Build;

const withoutVersion = (text: string) => { const { version: _, ...rest } = JSON.parse(text) as Record<string, unknown>; return JSON.stringify(rest); };

function plan(): Record<string, string> {
  requireSymbolsFresh();
  const files = serverFiles();
  const releases = JSON.parse(gh("release", "list", "--limit", "200", "--json", "tagName")) as { tagName: string }[];
  const version = nextVersion([...files, ...releases.map((r) => r.tagName)]);
  const last = wantedVersion("latest", buildsIn(files));
  const all = { version, build: "true", server: "true", panel: "true", client: "true", previous: last ?? "" };
  if (!last) return all;
  const { commit } = readBuild(fetched(RELEASE, `build-${last}.json`));
  const changed = run(["git", "diff", "--name-only", commit, "HEAD"]).split("\n").filter(Boolean);
  const c = changesOf(changed, ROOT, withoutVersion(run(["git", "show", `${commit}:server.json`])) !== withoutVersion(readFileSync(join(ROOT, "server.json"), "utf8")));
  return { ...all, build: String(c.any), server: String(c.server), panel: String(c.panel), client: String(c.client) };
}

/** What each compiled file is called, and its folder in the archive. */
export const COMPILED: Record<string, string> = {
  "openark-panel": "bin", ark: "bin", arkswarm: "bin", "ark-restore": "bin", "libarkfix.so": "lib", "liblivemods.so": "lib", "d3d11.dll": "client", "ark-payload.dll": "client",
};

/** Lays the archive out in `out`: this run's files, and the build before's for the rest. */
export function layOut(compiled: string, previous: string | null, out: string, root = ROOT): void {
  rmSync(out, { recursive: true, force: true });
  for (const [name, dir] of Object.entries(COMPILED)) {
    const [made, before] = [join(compiled, name), previous && join(previous, dir, name)];
    const from = existsSync(made) ? made : before && existsSync(before) ? before : null;
    if (!from) throw new Error(`${name} was not compiled, and there is no build before this one to take it from`);
    mkdirSync(join(out, dir), { recursive: true });
    cpSync(from, join(out, dir, name));
    if (dir !== "client") chmodSync(join(out, dir, name), 0o755);
  }
  const dll = join(out, "client", "ark-payload.dll");
  const swapped = withMods(readFileSync(dll), packMods(join(root, PAYLOAD_MODS)));
  if (typeof swapped === "string") throw new Error(swapped);
  writeFileSync(dll, swapped);
  requireMods(dll, root);
  cpSync(join(root, SITE), join(out, "site"), { recursive: true });
  for (const file of lanePaths(root).mods) {
    const to = join(out, "mods", file.slice(file.indexOf("/dist/") + 6));
    mkdirSync(dirname(to), { recursive: true });
    cpSync(join(root, file), to, { recursive: true });
  }
  cpSync(join(root, "server.json"), join(out, "server.json"));
}

function pack(compiled: string, publish: boolean): void {
  const p = JSON.parse(process.env.PLAN ?? "{}") as Record<string, string>;
  const version = p.version!;
  const code = versionCode(version);
  const { priv, pub } = loadSigningKey();
  let previous: string | null = null;
  if (p.previous) {
    previous = join(work, "previous");
    rmSync(previous, { recursive: true, force: true });
    mkdirSync(previous, { recursive: true });
    run(["tar", "-xzf", fetched(RELEASE, `openark-server-${p.previous}.tar.gz`), "-C", previous]);
  }
  const out = join(work, "archive");
  layOut(compiled, previous, out);
  const commit = run(["git", "rev-parse", "HEAD"]);
  const dll = readFileSync(join(out, "client/ark-payload.dll"));
  const note = `${run(["git", "log", "-1", "--format=%s"]).slice(0, 100)} git=${commit.slice(0, 12)}`;
  const manifest = `${JSON.stringify(buildSignedManifest(dll, code, note, priv, pub))}\n`;
  writeFileSync(join(out, "client/ark-payload.manifest.json"), manifest);
  const archive = join(work, `openark-server-${version}.tar.gz`);
  // Sorted, dateless and ownerless: the same files make the same archive.
  run(["tar", "--sort=name", "--mtime=@0", "--owner=0", "--group=0", "-czf", archive, "-C", out, "."]);
  const pointer = join(work, `build-${version}.json`);
  const programs = Object.fromEntries(Object.entries(COMPILED).map(([name, dir]) => [name, sha256File(join(out, dir, name))]));
  writeFileSync(pointer, signedBuild({ version, commit, sha256: sha256File(archive), programs }, priv));

  // The players' release: names and notes the app, the loader and older installs already read.
  const players = join(work, "players");
  rmSync(players, { recursive: true, force: true });
  mkdirSync(players, { recursive: true });
  const put = (name: string, from: string) => cpSync(from, join(players, name));
  for (const name of [`payload-v${code}.dll`, "ark-payload.dll"]) put(name, join(out, "client/ark-payload.dll"));
  for (const name of [`payload-v${code}.manifest.json`, "ark-payload.manifest.json"]) put(name, join(out, "client/ark-payload.manifest.json"));
  put("ark_symbols.bin", join(ROOT, FROM_GAME, "ark_symbols.bin"));
  put("d3d11.dll", join(out, "client/d3d11.dll"));
  const zip = `openark-bundle-v${code}.zip`;
  run(["zip", "-q", "-X", zip, "ark_symbols.bin", "d3d11.dll", `payload-v${code}.dll`, `payload-v${code}.manifest.json`], players);
  rmSync(join(players, "d3d11.dll"));
  console.log(`${version}: server ${(Bun.file(archive).size / 1e6).toFixed(1)} MB, players ${(dll.length / 1e6).toFixed(1)} MB\nprograms: ${Object.keys(programs).join(", ")}`);
  if (!publish) return;

  const app = (JSON.parse(gh("release", "list", "--exclude-pre-releases", "--exclude-drafts", "--limit", "100", "--json", "tagName")) as { tagName: string }[]).find((r) => /^v\d/.test(r.tagName))!.tagName;
  const notes = ["Signed game payload; installs from the app's Update, live in a running ARK.", "channel: payload-only", `min_app: ${app}`, `inputs: ${inputsHash(ROOT, payloadInputs(ROOT))}`, `sha256: ${sha256File(join(players, zip))}`].join("\n");
  const names = run(["ls", players]).split("\n").map((n) => join(players, n));
  gh("release", "create", `payload-${version}`, ...names, "--draft", "--target", commit, "--title", `Players' files ${version}`, "--notes", notes);
  if (!serverFiles().length) {
    const about = "What the live server runs. It takes `build.json` by itself; `server.json` in the repo says which build that is.";
    const made = Bun.spawnSync(["gh", "release", "view", RELEASE, "-R", REPO], { stdout: "ignore", stderr: "ignore" });
    if (made.exitCode !== 0) gh("release", "create", RELEASE, "--prerelease", "--target", commit, "--title", "Server builds", "--notes", about);
  }
  gh("release", "upload", RELEASE, archive);
  // Last: a build is one only when both its archives are there.
  gh("release", "upload", RELEASE, pointer);
}

/** `newest` pins the newest build there is; `latest` follows every merge. */
export function namedVersion(ask: string, builds: string[]): string {
  if (ask === "latest") return ask;
  const v = wantedVersion(ask === "newest" ? "latest" : ask, builds);
  if (!v) throw new Error(`there is no build ${ask}; there are ${builds.join(", ") || "none"}`);
  return v;
}

function name(ask: string): void {
  const path = join(ROOT, "server.json");
  const file = JSON.parse(readFileSync(path, "utf8")) as Record<string, unknown>;
  file.version = namedVersion(ask, buildsIn(serverFiles()));
  writeFileSync(path, `${JSON.stringify(file, null, 2)}\n`);
}

interface BoxSays { live?: { version?: string } | null; refused?: { version?: string; why?: string } | null }
async function boxSays(): Promise<BoxSays | null> {
  const r = await fetch(`${DEFAULT_URL}/api/server.json`, { signal: AbortSignal.timeout(20_000) });
  if (r.status === 404) return null;
  if (!r.ok) throw new Error(`the server answered ${r.status}`);
  const v = (await r.json()) as BoxSays;
  return "live" in v ? v : null;
}

/** What the server's own answer means for the build it was given; null while it is still at it. */
export function outcome(box: BoxSays, want: string): { ok: boolean; why: string } | null {
  if (box.live?.version === want) return { ok: true, why: `the server runs ${want}` };
  if (box.refused?.version === want) return { ok: false, why: `the server went back from ${want}: ${box.refused.why ?? "no reason given"}` };
  return null;
}

async function live(): Promise<void> {
  const asked = (JSON.parse(readFileSync(join(ROOT, "server.json"), "utf8")) as { version?: string }).version;
  const files = serverFiles();
  const builds = buildsIn(files);
  const want = wantedVersion(asked, builds);
  if (!want) return console.log(`server.json asks for ${asked}, which is not one of these builds: nothing changes. Waiting: ${wantedVersion("latest", builds) ?? "none"}`);
  if (!(await boxSays())) return console.log(`::warning::the server does not follow main yet, so ${want} waits`);
  const pointer = fetched(RELEASE, `build-${want}.json`);
  const given = join(work, "build.json");
  cpSync(pointer, given);
  gh("release", "upload", RELEASE, given, "--clobber");
  const end = Date.now() + TAKEN_WITHIN_MS;
  let said: { ok: boolean; why: string } | null = null;
  while (!said && Date.now() < end) {
    const box = await boxSays().catch(() => null); // its website restarts while it takes a build
    said = box && outcome(box, want);
    if (!said) await Bun.sleep(10_000);
  }
  if (!said?.ok) throw new Error(said?.why ?? `the server did not take ${want} within ${TAKEN_WITHIN_MS / 60_000} min`);
  console.log(said.why);
  gh("release", "edit", `payload-${want}`, "--draft=false", "--latest");
  console.log(`players get ${want}`);
}

/** Old builds nobody asks for: only this workflow's own archives and drafts. */
export function oldBuilds(builds: string[], keep: (string | undefined)[], n = KEEP): string[] {
  return [...builds].sort((a, b) => versionCode(b) - versionCode(a)).slice(n).filter((b) => !keep.includes(b));
}

function prune(): void {
  const builds = buildsIn(serverFiles());
  const now = serverFiles().includes("build.json") ? readBuild(fetched(RELEASE, "build.json")).version : undefined;
  const asked = (JSON.parse(readFileSync(join(ROOT, "server.json"), "utf8")) as { version?: string }).version;
  const drafts = (JSON.parse(gh("release", "list", "--limit", "200", "--json", "tagName,isDraft")) as { tagName: string; isDraft: boolean }[]).filter((r) => r.isDraft).map((r) => r.tagName);
  for (const v of oldBuilds(builds, [now, asked])) {
    gh("release", "delete-asset", RELEASE, `build-${v}.json`, "--yes");
    gh("release", "delete-asset", RELEASE, `openark-server-${v}.tar.gz`, "--yes");
    if (drafts.includes(`payload-${v}`)) gh("release", "delete", `payload-${v}`, "--yes");
    console.log(`removed the old build ${v}`);
  }
}

if (import.meta.main) {
  const [verb, dir] = process.argv.slice(2);
  try {
    if (verb === "plan") {
      const p = plan();
      console.log(p);
      if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, [...Object.entries(p), ["json", JSON.stringify(p)]].map(([k, v]) => `${k}=${v}\n`).join(""));
    } else if (verb === "pack" && dir) pack(resolve(dir), process.argv.includes("--publish"));
    else if (verb === "name" && dir) name(dir);
    else if (verb === "live") {
      await live();
      prune();
    } else {
      console.log(readFileSync(import.meta.path, "utf8").split("\n").slice(1, 12).map((l) => l.replace(/^\/\/ ?/, "")).join("\n"));
      process.exit(2);
    }
  } catch (e) {
    console.error(`::error::${(e as Error).message}`);
    process.exit(1);
  }
}

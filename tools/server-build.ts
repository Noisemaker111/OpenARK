#!/usr/bin/env bun
// GitHub makes main into one signed build, daily and at a release, under one version, of everything the server and its players run: server
// libraries, website, map tool, built-in mods, server.json, the players' files and OpenARK.exe. Making one shows it to nobody:
// `openark ship` releases it (tools/release.ts). Only .github/workflows/build.yml runs this.
//
//   bun tools/server-build.ts plan [full|client]      what this commit has to compile (the rest comes from the build before)
//   bun tools/server-build.ts pack <compiled> <out>   the server's archive and the players' signed files, which OpenARK.exe carries
//   bun tools/server-build.ts keep <out> <app> [--publish]   checks OpenARK.exe and keeps the whole build, hidden from players
//
// Release `server` on GitHub holds the archives with `build-vX.Y.Z.json` beside each, and `build.json`: the one the server
// should run. `vX.Y.Z` (the app) and `payload-vX.Y.Z` (the players' files) stay drafts until they are released.
import { type KeyObject, sign } from "node:crypto";
import { appendFileSync, chmodSync, cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { buildSignedManifest, loadSigningKey } from "../ark-render/tools/publish-client-dll.ts";
import { requireSymbolsFresh, FROM_GAME } from "../ark-render/tools/symbols.ts";
import { appFilesFor, appVersion } from "./app-files.ts";
import { sha256File } from "./kit/fs.ts";
import { packMods, PAYLOAD_MODS, requireMods, withMods } from "./payload-mods.ts";
import { versionCode, versionLabel } from "./release-version.ts";
import { MAP_PICTURES, lanePaths, payloadCode } from "./ship-inputs.ts";

const ROOT = resolve(import.meta.dir, "..");
export const REPO = "Noisemaker111/OpenARK";
export const RELEASE = "server";
const SITE = "ark-render/crates/panel/static/dist";
const KEEP = 6;
/** Released builds the server can still be given back. */
const KEEP_RELEASED = 3;

/** `programs`: each compiled file's hash, so `openark ship --dry-run` can say which ones a release changes.
 *  `back`: the release takes this build back. */
export interface Build { version: string; commit: string; sha256: string; programs: Record<string, string>; back?: true }
export interface Changes { any: boolean; server: boolean; panel: boolean; client: boolean }

/** What the server checks: the text it was given, signed as it is. */
export function signedBuild(build: Build, key: KeyObject): string {
  const text = JSON.stringify(build);
  return JSON.stringify({ build: text, sig: sign(null, Buffer.from(`openark-server-build-v1\n${text}`), key).toString("hex") });
}

/** One past every version ever given out, and the app's own in the sources: no game and no app takes a lower one. */
export function nextVersion(tags: string[]): string {
  const codes = tags.flatMap((t) => /^(?:payload-|build-|openark-server-)?(v\d+\.\d+\.\d+)(?:\.json|\.tar\.gz)?$/.exec(t)?.[1] ?? []).map(versionCode);
  return versionLabel(Math.max(0, ...codes) + 1);
}

const newestFirst = (builds: string[]) => [...builds].sort((a, b) => versionCode(b) - versionCode(a));

/** The build a release asks for: `newest`, or one there is. */
export function namedVersion(ask: string, builds: string[]): string {
  const v = ask === "newest" ? newestFirst(builds)[0] : builds.find((b) => b === ask);
  if (!v) throw new Error(`there is no build ${ask}; there are ${builds.join(", ") || "none"}`);
  return v;
}

const under = (file: string, paths: string[]) => paths.some((p) => file === p || file.startsWith(`${p}/`));

/** What the files changed since the last build ask for. `server.json` without its `version` is part of a build. */
export function changesOf(files: string[], root: string, fileChanged: boolean): Changes {
  const lanes = lanePaths(root);
  const code = payloadCode(root);
  const [server, panel, client] = [lanes.server, lanes.panel, code].map((paths) => files.some((f) => under(f, paths)));
  const rest = files.some((f) => under(f, [...lanes.mods, ...lanes.app, PAYLOAD_MODS, MAP_PICTURES]));
  return { any: server! || panel! || client! || rest || fileChanged, server: server!, panel: panel!, client: client! };
}

export function run(cmd: string[], cwd = ROOT, quiet = false): string {
  const p = Bun.spawnSync(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) throw new Error(`${cmd.slice(0, 4).join(" ")} failed (${p.exitCode}): ${p.stderr.toString().trim().slice(-800)}`);
  if (!quiet) for (const l of p.stderr.toString().trim().split("\n").filter(Boolean)) console.log(`  ${l}`);
  return p.stdout.toString().trim();
}
export const gh = (...args: string[]) => run(["gh", ...args, "-R", REPO], ROOT, true);

/** Names of the `server` release's files; it is made the first time. */
export function serverFiles(): string[] {
  const p = Bun.spawnSync(["gh", "release", "view", RELEASE, "-R", REPO, "--json", "assets"], { stdout: "pipe", stderr: "pipe" });
  if (p.exitCode === 0) return (JSON.parse(p.stdout.toString()) as { assets: { name: string }[] }).assets.map((a) => a.name);
  if (!p.stderr.toString().includes("not found")) throw new Error(p.stderr.toString().trim());
  return [];
}
export const buildsIn = (files: string[]) => files.flatMap((f) => /^build-(v\d+\.\d+\.\d+)\.json$/.exec(f)?.[1] ?? []);

export const work = join(ROOT, "target", "server-build");
export function fetched(release: string, name: string): string {
  mkdirSync(work, { recursive: true });
  gh("release", "download", release, "-p", name, "-D", work, "--clobber");
  return join(work, name);
}
export const readBuild = (path: string) => JSON.parse((JSON.parse(readFileSync(path, "utf8")) as { build: string }).build) as Build;

const withoutVersion = (text: string) => { const { version: _, ...rest } = JSON.parse(text) as Record<string, unknown>; return JSON.stringify(rest); };

/** Whether anything shipped changed between a build and `head`. */
export function changesSince(build: Build, head = "HEAD"): Changes {
  const changed = run(["git", "diff", "--name-only", build.commit, head]).split("\n").filter(Boolean);
  const file = (ref: string) => withoutVersion(run(["git", "show", `${ref}:server.json`]));
  return changesOf(changed, ROOT, file(build.commit) !== file(head));
}

export function plan(target = "full"): Record<string, string> {
  requireSymbolsFresh();
  // A manual payload compile produces only the two unsigned DLLs. No release
  // lookup, signing, archive reuse or publication on this path, even on main.
  if (target === "client") return { build: "false", client: "true", server: "false", panel: "false" };
  if (target !== "full") throw new Error("Unknown build target");
  const files = serverFiles();
  const releases = JSON.parse(gh("release", "list", "--limit", "200", "--json", "tagName")) as { tagName: string }[];
  const version = nextVersion([...files, ...releases.map((r) => r.tagName), appVersion(ROOT)]);
  const last = newestFirst(buildsIn(files))[0];
  const all = { version, build: "true", server: "true", panel: "true", client: "true", previous: last ?? "" };
  if (!last) return all;
  const c = changesSince(readBuild(fetched(RELEASE, `build-${last}.json`)));
  return { ...all, build: String(c.any), server: String(c.server), panel: String(c.panel), client: String(c.client) };
}

/** What each compiled file is called, and its folder in the archive. */
export const COMPILED: Record<string, string> = {
  "openark-server": "bin", "openark-panel": "bin", ark: "bin", arkswarm: "bin", "ark-restore": "bin", "libarkfix.so": "lib", "liblivemods.so": "lib", "d3d11.dll": "client", "ark-payload.dll": "client",
};

/** Lays the archive out in `out`: this run's files, and the build before's for the rest. */
export function layOut(compiled: string, previous: string | null, out: string, version: string, root = ROOT): void {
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
  cpSync(join(root, MAP_PICTURES), join(out, "maps-art"), { recursive: true });
  for (const file of lanePaths(root).mods) {
    const to = join(out, "mods", file.slice(file.indexOf("/dist/") + 6));
    mkdirSync(dirname(to), { recursive: true });
    cpSync(join(root, file), to, { recursive: true });
  }
  // The server's own copy names the build it came in.
  const file = JSON.parse(readFileSync(join(root, "server.json"), "utf8")) as Record<string, unknown>;
  writeFileSync(join(out, "server.json"), `${JSON.stringify({ ...file, version }, null, 2)}\n`);
}

/** What `pack` leaves for `keep`. */
interface Packed { version: string; commit: string; programs: Record<string, string> }

function pack(compiled: string, to: string): void {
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
  layOut(compiled, previous, out, version);
  const commit = run(["git", "rev-parse", "HEAD"]);
  const dll = readFileSync(join(out, "client/ark-payload.dll"));
  const note = `${run(["git", "log", "-1", "--format=%s"]).slice(0, 100)} git=${commit.slice(0, 12)}`;
  const manifest = `${JSON.stringify(buildSignedManifest(dll, code, note, priv, pub))}\n`;
  writeFileSync(join(out, "client/ark-payload.manifest.json"), manifest);
  const players = join(to, "players");
  rmSync(to, { recursive: true, force: true });
  mkdirSync(players, { recursive: true });
  const archive = join(to, `openark-server-${version}.tar.gz`);
  // Sorted, dateless and ownerless: the same files make the same archive.
  run(["tar", "--sort=name", "--mtime=@0", "--owner=0", "--group=0", "-czf", archive, "-C", out, "."]);
  const programs = Object.fromEntries(Object.entries(COMPILED).map(([name, dir]) => [name, sha256File(join(out, dir, name))]));

  // The players' release: names and notes the app, the loader and older installs already read.
  const put = (name: string, from: string) => cpSync(from, join(players, name));
  for (const name of [`payload-v${code}.dll`, "ark-payload.dll"]) put(name, join(out, "client/ark-payload.dll"));
  for (const name of [`payload-v${code}.manifest.json`, "ark-payload.manifest.json"]) put(name, join(out, "client/ark-payload.manifest.json"));
  put("ark_symbols.bin", join(ROOT, FROM_GAME, "ark_symbols.bin"));
  put("d3d11.dll", join(out, "client/d3d11.dll"));
  const zip = `openark-bundle-v${code}.zip`;
  run(["zip", "-q", "-X", zip, "ark_symbols.bin", "d3d11.dll", `payload-v${code}.dll`, `payload-v${code}.manifest.json`], players);
  rmSync(join(players, "d3d11.dll"));
  cpSync(join(players, zip), join(to, "bundle.zip"));
  writeFileSync(join(to, "packed.json"), JSON.stringify({ version, commit, programs } satisfies Packed));
  console.log(`${version}: server ${(Bun.file(archive).size / 1e6).toFixed(1)} MB, players ${(dll.length / 1e6).toFixed(1)} MB\nprograms: ${Object.keys(programs).join(", ")}`);
}

/** Every part of the build is there and belongs together: only then is there a build at all. */
function keep(packed: string, app: string, publish: boolean): void {
  const p = JSON.parse(readFileSync(join(packed, "packed.json"), "utf8")) as Packed;
  const players = join(packed, "players");
  const files = appFilesFor(app, players, p);
  const archive = join(packed, `openark-server-${p.version}.tar.gz`);
  const pointer = join(packed, `build-${p.version}.json`);
  const programs = { ...p.programs, "OpenARK.exe": sha256File(join(app, "OpenARK.exe")) };
  writeFileSync(pointer, signedBuild({ version: p.version, commit: p.commit, sha256: sha256File(archive), programs }, loadSigningKey().priv));
  console.log(`${p.version}: OpenARK.exe ${(Bun.file(join(app, "OpenARK.exe")).size / 1e6).toFixed(1)} MB; carries ${Object.keys(programs).join(", ")}`);
  if (!publish) return;

  const zip = `openark-bundle-v${versionCode(p.version)}.zip`;
  const newestApp = (JSON.parse(gh("release", "list", "--exclude-pre-releases", "--exclude-drafts", "--limit", "100", "--json", "tagName")) as { tagName: string }[]).find((r) => /^v\d/.test(r.tagName))!.tagName;
  const notes = ["Signed game payload; installs from the app's Update, live in a running ARK.", "channel: payload-only", `min_app: ${newestApp}`, `sha256: ${sha256File(join(players, zip))}`].join("\n");
  const names = run(["ls", players]).split("\n").map((n) => join(players, n));
  gh("release", "create", `payload-${p.version}`, ...names, "--draft", "--target", p.commit, "--title", `Players' files ${p.version}`, "--notes", notes);
  gh("release", "create", p.version, ...files, "--draft", "--target", p.commit, "--title", p.version, "--notes", `OpenARK ${p.version}`);
  if (!serverFiles().length) {
    const about = "What the live server runs. `build.json` names the released build; the server takes it by itself.";
    const made = Bun.spawnSync(["gh", "release", "view", RELEASE, "-R", REPO], { stdout: "ignore", stderr: "ignore" });
    if (made.exitCode !== 0) gh("release", "create", RELEASE, "--prerelease", "--target", p.commit, "--title", "Server builds", "--notes", about);
  }
  gh("release", "upload", RELEASE, archive);
  // Last: a build is one only when every part of it is there.
  gh("release", "upload", RELEASE, pointer);
  prune();
}

/** Old builds nobody asks for: never the live one, nor one players still have or could be given back. */
export function oldBuilds(builds: string[], keep: (string | undefined)[], n = KEEP): string[] {
  return newestFirst(builds).slice(n).filter((b) => !keep.includes(b));
}

function prune(): void {
  const files = serverFiles();
  const now = files.includes("build.json") ? readBuild(fetched(RELEASE, "build.json")).version : undefined;
  const releases = JSON.parse(gh("release", "list", "--limit", "200", "--json", "tagName,isDraft")) as { tagName: string; isDraft: boolean }[];
  const drafts = releases.filter((r) => r.isDraft).map((r) => r.tagName);
  const builds = buildsIn(files);
  const released = newestFirst(builds.filter((b) => releases.some((r) => r.tagName === b && !r.isDraft))).slice(0, KEEP_RELEASED);
  for (const v of oldBuilds(builds, [now, ...released])) {
    gh("release", "delete-asset", RELEASE, `build-${v}.json`, "--yes");
    gh("release", "delete-asset", RELEASE, `openark-server-${v}.tar.gz`, "--yes");
    for (const tag of [v, `payload-${v}`]) if (drafts.includes(tag)) gh("release", "delete", tag, "--yes");
    console.log(`removed the old build ${v}`);
  }
}

if (import.meta.main) {
  const [verb, a, b] = process.argv.slice(2);
  try {
    if (verb === "plan") {
      const p = plan(a);
      console.log(p);
      if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, [...Object.entries(p), ["json", JSON.stringify(p)]].map(([k, v]) => `${k}=${v}\n`).join(""));
    } else if (verb === "pack" && a && b) pack(resolve(a), resolve(b));
    else if (verb === "keep" && a && b) keep(resolve(a), resolve(b), process.argv.includes("--publish"));
    else {
      console.log(readFileSync(import.meta.path, "utf8").split("\n").slice(1, 12).map((l) => l.replace(/^\/\/ ?/, "")).join("\n"));
      process.exit(2);
    }
  } catch (e) {
    console.error(`::error::${(e as Error).message}`);
    process.exit(1);
  }
}

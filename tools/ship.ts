#!/usr/bin/env bun
// The one release, on Jon's word: everything on main live at once, under one version. The server, its settings and mods, the
// website, the players' files and OpenARK.exe. GitHub builds it when no build holds it yet (.github/workflows/build.yml) and does the rest
// (.github/workflows/release.yml, tools/release.ts); nothing runs here.
//
//   openark ship --dry-run   what players would get that they do not have, what was never tried in the real game, and each
//                            program it sends. Changes nothing: this is the list to show Jon
//   openark ship             releases main
//   openark ship back        takes the last release back: the server and players' offers as they were before it
//   openark ship vX.Y.Z      releases that build again
import { resolve } from "node:path";
import { versionCode } from "./release-version.ts";
import { type Build, COMPILED } from "./server-build.ts";
import { DEFAULT_URL } from "./server-mcp.ts";
import { type Lane, lanePaths, under } from "./ship-inputs.ts";

const REPO = "Noisemaker111/OpenARK";
const ROOT = resolve(import.meta.dir, "..");

/** The build an argument list asks for; null shows the plan. */
export function askedBuild(args: string[]): string | null {
  const [a] = args;
  if (args.length <= 1) {
    if (a === "--dry-run") return null;
    if (a === undefined) return "newest";
    if (a === "back" || /^v\d+\.\d+\.\d+$/.test(a)) return a;
  }
  throw new Error(`"${args.join(" ")}" is no release: nothing for all of main, back to undo the last one, vX.Y.Z for that build, or --dry-run`);
}

export interface Change { title: string; body: string; files: string[] }
export interface Told { lane: Lane; title: string; says: string[]; untried: string | null }

const plain = (s: string) => s.replace(/\*\*|`/g, "").replace(/\s+/g, " ").trim();
const paragraphs = (body: string) => body.split(/\n\s*\n/).map(plain);

const UNTRIED = [/\b(never|not)( yet| here| been)* (tried|run|seen|proven|looked at)\b/i, /\bonly the real game\b/i, /\bneeds? a real (ARK|game|map|client)\b/i];
/** What a change says was never tried in the real game, in its own words: from where it says so to the end of that paragraph. */
export function untriedIn(body: string): string | null {
  const found = paragraphs(body).flatMap((p) => {
    if (!/\breal\b|\bin(-| )game\b|\bARK\b/i.test(p)) return [];
    const sentences = p.replace(/^#+ /, "").split(/(?<=[.:;]) (?=[A-Z])/);
    const at = sentences.findIndex((x) => UNTRIED.some((re) => re.test(x)));
    return at < 0 ? [] : [sentences.slice(at).join(" ")];
  });
  return found.length ? found.join(" ") : null;
}

const ORDER: Lane[] = ["app", "mods", "server", "client", "panel"];
/** The changes that reach the server or its players, each where it lands first; the rest ship nothing. */
export function toldBy(changes: Change[], lanes: Record<Lane, string[]>): Told[] {
  return changes.flatMap((c) => {
    const lane = ORDER.find((l) => c.files.some((f) => lanes[l].some((p) => under(f, p))));
    if (!lane) return [];
    // One change can say several things, one line each.
    const says = paragraphs(c.body).filter((p) => /^Users see:/i.test(p)).flatMap((p) => p.split(/Users see:/i).map((x) => x.trim()).filter(Boolean));
    if (says.length && says.every((x) => /^nothing\b/i.test(x))) return [];
    return [{ lane, title: c.title, says, untried: untriedIn(c.body) }];
  });
}

const HEADS: Record<Lane, string> = { app: "The OpenARK app", mods: "Mods", server: "On the server", client: "In ARK on players' PCs", panel: "The website" };

/** A change nobody wrote up for people: a step of a longer piece of work, or one of the native client, which is still being made. */
const isStep = (t: Told) => !t.says.length && (!/\(#\d+\)$/.test(t.title) || /^(blood-ark-client|client): /.test(t.title));
const named = (t: Told) => t.title.replace(/ \(#\d+\)$/, "");

/** `newApp`: the app players have, when the released one is another program altogether. */
export function planText(told: Told[], newApp: string | null = null): string {
  const out: string[] = ["PLAYERS WOULD GET"];
  for (const lane of ORDER) {
    const here = told.filter((t) => t.lane === lane);
    if (!here.length) continue;
    out.push(`${HEADS[lane]}:`);
    if (lane === "app" && newApp) out.push(`  - A new app altogether takes the place of ${newApp}; the old one offers it as its update.`);
    const steps = here.filter(isStep).length;
    for (const t of here) if (!isStep(t)) out.push(...(t.says.length ? t.says : [named(t)]).map((x) => `  - ${x}`));
    if (steps) out.push(`  - and ${steps} smaller steps`);
  }
  if (!told.length) out.push("  nothing they do not have");
  out.push("", "NEVER TRIED IN THE REAL GAME");
  const untried = told.filter((t) => t.untried);
  for (const t of untried) out.push(`  - ${named(t)}: ${t.untried}`);
  const silent = told.filter((t) => !t.untried && !isStep(t));
  if (silent.length) out.push(`  These do not say, so take them as never tried:`, ...silent.map((t) => `  - ${named(t)}`));
  if (!told.length) out.push("  nothing new");
  return out.join("\n");
}

/** Every program a build carries, and which of them are not what runs now. Without a build that runs, all are sent. */
export function programsSent(next: Build["programs"], now: Build["programs"] | null): string[] {
  return [...Object.keys(COMPILED), "OpenARK.exe"].map((name) => {
    if (!next[name]) return `${name}  MISSING from this build`;
    return `${name}  ${!now ? "sent" : !now[name] ? "new" : now[name] === next[name] ? "same as now" : "changed"}`;
  });
}

async function out(...cmd: string[]): Promise<string> {
  const p = Bun.spawn(cmd, { cwd: ROOT, stdout: "pipe", stderr: "pipe", windowsHide: true });
  const [text, err, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
  if (code !== 0) throw new Error(`${cmd.slice(0, 3).join(" ")}: ${err.trim().slice(-400)}`);
  return text.trim();
}

async function programsOf(version: string): Promise<Build["programs"]> {
  const signed = JSON.parse(await out("gh", "release", "download", "server", "-R", REPO, "-p", `build-${version}.json`, "-O", "-")) as { build: string };
  return (JSON.parse(signed.build) as Build).programs;
}

async function changesBetween(from: string, to: string, paths: string[] = []): Promise<(Change & { id: string })[]> {
  const log = await out("git", "log", "--format=%x00%H%x01%s%x01%b%x01", "--name-only", `${from}..${to}`, ...(paths.length ? ["--", ...paths] : []));
  return log.split("\0").slice(1).map((c) => {
    const [id, title, body, files] = c.split("\x01") as [string, string, string, string];
    return { id, title, body, files: files.split("\n").filter(Boolean) };
  });
}

interface Running { live?: { version?: string; commit?: string } | null; refused?: { version?: string; why?: string } | null }

async function plan(): Promise<void> {
  const [box, assets, releases] = await Promise.all([
    fetch(`${DEFAULT_URL}/api/server.json`, { signal: AbortSignal.timeout(20_000) }).then(async (r) => {
      if (r.status === 404) return null;
      if (!r.ok) throw new Error(`the server answered ${r.status}`);
      return (await r.json()) as Running;
    }),
    out("gh", "release", "view", "server", "-R", REPO, "--json", "assets", "--jq", ".assets[].name").catch((e: Error) => {
      if (e.message.includes("not found")) return "";
      throw e;
    }),
    out("gh", "release", "list", "-R", REPO, "--limit", "200", "--exclude-drafts", "--exclude-pre-releases", "--json", "tagName", "--jq", ".[].tagName"),
  ]);
  const newest = assets.split("\n").flatMap((n) => /^build-(v\d+\.\d+\.\d+)\.json$/.exec(n)?.[1] ?? []).sort((a, b) => versionCode(b) - versionCode(a))[0];
  const live = box?.live;
  const top = (re: RegExp) => releases.split("\n").filter((t) => re.test(t)).sort((a, b) => versionCode(b.replace("payload-", "")) - versionCode(a.replace("payload-", "")))[0]!;
  const files = top(/^payload-v\d+\.\d+\.\d+$/);
  const app = top(/^v\d+\.\d+\.\d+$/);
  // GitHub's own tags: this checkout may hold older ones of the same name.
  const at = (tag: string) => `refs/released/${tag}`;
  await out("git", "fetch", "-q", "--no-tags", "origin", "+refs/heads/main:refs/remotes/origin/main", ...[files, app].map((t) => `+refs/tags/${t}:${at(t)}`));
  console.log(`players have ${files.replace("payload-", "")} in ARK and ${app} of the app`);
  console.log(live?.version && live.commit ? `the server runs ${live.version}` : `the server runs something from before releases; counted from ${files}`);
  if (box?.refused?.version) console.log(`it went back from ${box.refused.version}: ${box.refused.why}`);
  if (!box || !("live" in box)) console.log("the server cannot take a release yet: ark-render/crates/panel/deploy/take-releases.sh sets that up once");

  // Each part from what is out there of it now: the app was last released on its own.
  const lanes = lanePaths(ROOT);
  const seen = new Set<string>();
  const changes = [...(await changesBetween(live?.commit || at(files), "origin/main")), ...(await changesBetween(at(app), "origin/main", lanes.app))].filter((c) => !seen.has(c.id) && seen.add(c.id));
  const sameApp = Bun.spawnSync(["git", "cat-file", "-e", `${at(app)}:openark-blood-ui/package.blood`], { cwd: ROOT, stderr: "ignore" }).exitCode === 0;
  console.log(`\n${planText(toldBy(changes, lanes), sameApp ? null : app)}`);

  if (!newest) return console.log("\nGitHub has no build yet; a release makes one first");
  const now = live?.version && assets.includes(`build-${live.version}.json`) ? await programsOf(live.version) : null;
  console.log(`\nPROGRAMS IN THE NEWEST BUILD, ${newest}\n${programsSent(await programsOf(newest), now).map((l) => `  ${l}`).join("\n")}`);
}

if (import.meta.main) {
  try {
    const ask = askedBuild(process.argv.slice(2));
    if (!ask) await plan();
    else {
      await out("gh", "workflow", "run", "release.yml", "-R", REPO, "--ref", "main", "-f", `version=${ask}`);
      console.log(`${ask === "back" ? "taking the last release back" : `releasing ${ask === "newest" ? "main" : ask}`}; follow it with: gh run list -R ${REPO} --workflow release.yml`);
    }
  } catch (e) {
    console.error(`ship: ${(e as Error).message}`);
    process.exit(1);
  }
}

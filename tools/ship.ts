#!/usr/bin/env bun
// Says when players and the live server get what is on main. GitHub has already built it, and the server fetches it by itself
// (.github/workflows/build.yml, blood/panel/follow.blood): this only names the build in server.json's `version`.
//
//   openark ship --dry-run       what runs now, what waits, and what players would notice
//   openark ship                 the newest build, on the server and then on players' PCs
//   openark ship vX.Y.Z          that build: also the way back to an older one
//   openark ship --every-merge   from now on every merge goes live by itself; naming a build ends that
//
// A new OpenARK.exe is its own release: `openark app-release --full`.
import { resolve } from "node:path";
import { versionCode } from "./release-version.ts";
import { DEFAULT_URL } from "./server-mcp.ts";

const REPO = "Noisemaker111/OpenARK";
const ROOT = resolve(import.meta.dir, "..");

/** The build an argument list asks for; null shows the plan. */
export function askedBuild(args: string[]): string | null {
  if (args.length > 1) throw new Error("one of: --dry-run, vX.Y.Z, --every-merge, or nothing for the newest build");
  const [a] = args;
  if (a === "--dry-run") return null;
  if (a === undefined) return "newest";
  if (a === "--every-merge") return "latest";
  if (/^v\d+\.\d+\.\d+$/.test(a)) return a;
  throw new Error(`${a} is no build: vX.Y.Z, --every-merge or --dry-run`);
}

/** What players notice in these commits: each one's own `Users see:` line, newest first. */
export function usersSee(messages: string[]): string[] {
  return messages.flatMap((m) => {
    const at = m.search(/^Users see:/m);
    return at < 0 ? [] : [m.slice(at + 10).split(/\n\s*\n/)[0]!.replace(/\s+/g, " ").trim()];
  });
}

async function out(...cmd: string[]): Promise<string> {
  const p = Bun.spawn(cmd, { cwd: ROOT, stdout: "pipe", stderr: "pipe", windowsHide: true });
  const [text, err, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
  if (code !== 0) throw new Error(`${cmd.slice(0, 3).join(" ")}: ${err.trim().slice(-400)}`);
  return text.trim();
}

interface Running { live?: { version?: string; commit?: string } | null; refused?: { version?: string; why?: string } | null; file?: { version?: string } | null }

async function plan(): Promise<void> {
  const [box, assets] = await Promise.all([
    fetch(`${DEFAULT_URL}/api/server.json`, { signal: AbortSignal.timeout(20_000) }).then(async (r) => (r.ok ? ((await r.json()) as Running) : null)),
    out("gh", "release", "view", "server", "-R", REPO, "--json", "assets", "--jq", ".assets[].name").catch(() => ""),
    out("git", "fetch", "-q", "origin", "main"),
  ]);
  const newest = assets.split("\n").flatMap((n) => /^build-(v\d+\.\d+\.\d+)\.json$/.exec(n)?.[1] ?? []).sort((a, b) => versionCode(b) - versionCode(a))[0];
  const live = box?.live;
  console.log(live?.version ? `runs     ${live.version}` : "runs     a build from before the server followed main");
  console.log(`newest   ${newest ?? "no build yet"}`);
  console.log(`asked    ${JSON.parse(await out("git", "show", "origin/main:server.json")).version}`);
  if (box?.refused?.version) console.log(`went back from ${box.refused.version}: ${box.refused.why}`);
  if (!live?.commit || !newest || newest === live.version) return;
  const log = await out("git", "log", "--format=%B%x00", `${live.commit}..origin/main`);
  const lines = usersSee(log.split("\0"));
  console.log(lines.length ? `players would notice:\n${lines.map((l) => `  ${l}`).join("\n")}` : "players would notice nothing");
}

if (import.meta.main) {
  try {
    const ask = askedBuild(process.argv.slice(2));
    if (!ask) await plan();
    else {
      console.log(await out("gh", "workflow", "run", "build.yml", "-R", REPO, "--ref", "main", "-f", `version=${ask}`));
      console.log(`asked for ${ask}; the server and then players get it: gh run list -R ${REPO} --workflow build.yml`);
    }
  } catch (e) {
    console.error(`ship: ${(e as Error).message}`);
    process.exit(1);
  }
}

// What the box runs right now and which commit each piece was built from, in one read-only call (~0.3 s).
// `openark ship` and `vps panel` compare it with a checkout, so a build whose sources are already live is never made again.
import { shQuote, sshRun } from "../lib/ssh.ts";

export interface LiveBuild {
  /** releases/current.json: the commit of `openark-panel`, `ark` and `arkswarm`, and their hashes. */
  panel: { sha?: string; sha256?: string; ark_sha256?: string } | null;
  /** releases/live.json: the commit of the two libraries the maps run. */
  libs: { full_sha?: string; arkfix_sha256?: string; livemods_sha256?: string } | null;
  /** sha256 of the installed binaries and of the running website. */
  bins: { panel: string | null; ark: string | null; running: string | null };
  /** The client payload version the maps ask for. */
  payload: number;
  /** Mod ids the cluster loads. */
  listed: string[];
  /** Running maps only. */
  maps: { map: string; startedMs: number; arkfix: string | null; livemods: string | null;
    /** Mods this process reloaded in place: id -> when it read the files. */
    reloaded?: Record<string, number> }[];
  /** The files of Content/Mods asked for: git blob id and when the box got it. */
  mods: Record<string, { blob: string; ms: number }>;
}

function probeScript(modEntries: string[]): string {
  return `const fs = require("node:fs"), path = require("node:path"), crypto = require("node:crypto"), cp = require("node:child_process");
const json = (p) => { try { return JSON.parse(fs.readFileSync(p, "utf8")); } catch { return null; } };
const sha = (p) => { try { return crypto.createHash("sha256").update(fs.readFileSync(p)).digest("hex"); } catch { return null; } };
const A = "/srv/ark", root = A + "/server/ShooterGame/Content/Mods";
const boot = Number(/^btime (\\d+)/m.exec(fs.readFileSync("/proc/stat", "utf8"))[1]);
const maps = [];
const reloaded = (p, pid) => {
  let kv = "";
  try { kv = fs.readFileSync(p, "utf8"); } catch {}
  if (!kv.split("\\n").includes("pid=" + pid)) return {};
  return Object.fromEntries([...kv.matchAll(/^(\\d+)\\.at_ms=(\\d+)$/gm)].map((m) => [m[1], Number(m[2])]));
};
for (const map of fs.readdirSync(A + "/maps")) {
  const d = A + "/maps/" + map;
  try {
    const pid = Number(fs.readFileSync(d + "/child.pid", "utf8"));
    const stat = fs.readFileSync("/proc/" + pid + "/stat", "utf8");
    const ticks = Number(stat.slice(stat.lastIndexOf(")") + 2).split(" ")[19]);
    maps.push({ map, startedMs: (boot + ticks / 100) * 1000, arkfix: json(d + "/arkfix-loaded.json")?.sha256 ?? null, livemods: json(d + "/livemods-loaded.json")?.sha256 ?? null, reloaded: reloaded(d + "/live-mods-shown.kv", pid) });
  } catch {}
}
const mods = {};
const add = (rel) => {
  const p = path.join(root, rel), st = fs.statSync(p, { throwIfNoEntry: false });
  if (!st) return;
  if (st.isDirectory()) return fs.readdirSync(p).forEach((n) => add(rel + "/" + n));
  const b = fs.readFileSync(p);
  mods[rel] = { blob: crypto.createHash("sha1").update("blob " + b.length + "\\0").update(b).digest("hex"), ms: st.mtimeMs };
};
${JSON.stringify(modEntries)}.forEach(add);
const pid = cp.spawnSync("systemctl", ["show", "-p", "MainPID", "--value", "ark-panel"], { encoding: "utf8" }).stdout.trim();
console.log(JSON.stringify({
  panel: json(A + "/releases/current.json"), libs: json(A + "/releases/live.json"),
  bins: { panel: sha(A + "/bin/openark-panel"), ark: sha(A + "/bin/ark"), running: sha("/proc/" + pid + "/exe") },
  payload: json(A + "/client/payload-latest.json")?.version ?? 0, listed: ((json(A + "/server.json") ?? json(A + "/panel.json"))?.mods ?? []).map(String), maps, mods,
}));`;
}

export async function readLiveBuild(modEntries: string[] = [], run: typeof sshRun = sshRun): Promise<LiveBuild> {
  const r = await run(`/usr/local/bin/bun -e ${shQuote(probeScript(modEntries))}`, { capture: true });
  const line = String(r.stdout).split("\n").reverse().find((l) => l.startsWith("{"));
  if (r.status !== 0 || !line) throw new Error(`could not read what the box runs (exit ${r.status}): ${String(r.stderr || r.stdout).trim().slice(-400)}`);
  return JSON.parse(line) as LiveBuild;
}

/** The commit the website binaries came from; null when the record is not about the files that are there. */
export function panelCommit(l: LiveBuild): string | null {
  const c = l.panel;
  return c?.sha && c.sha256 === l.bins.panel && c.ark_sha256 === l.bins.ark && l.bins.running === l.bins.panel ? c.sha : null;
}

/** The commit of the libraries every running map has loaded; null when one runs something else. */
export function libsCommit(l: LiveBuild): string | null {
  const c = l.libs;
  return c?.full_sha && l.maps.every((m) => m.arkfix === c.arkfix_sha256 && m.livemods === c.livemods_sha256) ? c.full_sha : null;
}

/**
 * Files under `paths` that differ between `base` and `to` (default: the files on disk). Null when `base` is unknown
 * here: nothing can be skipped then.
 */
export async function changedFiles(root: string, base: string | null, paths: string[], to?: string): Promise<string[] | null> {
  if (!base) return null;
  const git = async (...a: string[]) => {
    const p = Bun.spawn(["git", "-C", root, ...a], { stdout: "pipe", stderr: "ignore", windowsHide: true });
    const out = await new Response(p.stdout).text();
    return (await p.exited) === 0 ? out : null;
  };
  const [diff, fresh] = await Promise.all([
    git("diff", "--name-only", base, ...(to ? [to] : []), "--", ...paths),
    to ? "" : git("ls-files", "-o", "--exclude-standard", "--", ...paths),
  ]);
  return diff === null || fresh === null ? null : `${diff}${fresh}`.split("\n").filter(Boolean);
}

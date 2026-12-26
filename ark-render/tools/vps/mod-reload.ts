// Running maps show new files of a mod they already loaded, with everyone on: `livemods` (mod_reload.rs) copies what changed
// onto the loaded classes and tells the players' clients to do the same. No restart, no handover. `vps panel` and
// `openark ship` call this after the files are in Content/Mods.
import { shQuote, sshRun } from "../lib/ssh.ts";
import type { LiveBuild } from "./live-build.ts";

const REMOTE_MAPS_ROOT = "/srv/ark/maps";
/** A rebuild of the game's merged data is sliced over ticks; an answer takes seconds, and a map that never answers is stuck. */
const ANSWER_WITHIN_MS = 60_000;

/** Running maps showing older files of a mod they load, and which mods. */
export function staleMods(live: LiveBuild): Record<string, string[]> {
  const newest: Record<string, number> = {};
  for (const [file, { ms }] of Object.entries(live.mods)) {
    const id = file.split(/[./]/)[0]!;
    if (live.listed.includes(id)) newest[id] = Math.max(newest[id] ?? 0, ms);
  }
  return Object.fromEntries(
    live.maps
      .map((m) => [m.map, Object.keys(newest).filter((id) => newest[id]! > Math.max(m.startedMs, m.reloaded?.[id] ?? 0))] as const)
      .filter(([, ids]) => ids.length),
  );
}

export interface ReloadAnswer { map: string; ok: boolean; changed?: number; objects?: number; ms?: number; error?: string }

/** Host-side: asks every map at once, waits for each answer, and takes back a request nobody answered. */
export function modReloadScript(want: Record<string, string[]>, request: string, mapsRoot = REMOTE_MAPS_ROOT, withinMs = ANSWER_WITHIN_MS): string {
  const js = `const fs = require("node:fs");
const want = ${JSON.stringify(want)}, id = ${JSON.stringify(request)}, end = Date.now() + ${withinMs};
const one = async (map) => {
  const dir = ${JSON.stringify(mapsRoot)} + "/" + map, req = dir + "/live-mod-reload.req";
  fs.writeFileSync(req + ".tmp", id + " " + want[map].join(",") + "\\n");
  fs.renameSync(req + ".tmp", req);
  while (Date.now() < end) {
    try {
      const a = JSON.parse(fs.readFileSync(dir + "/live-mod-reload.res", "utf8"));
      if (a.id === id) return { ...a, map };
    } catch {}
    await new Promise((r) => setTimeout(r, 50));
  }
  let taken = true;
  try { if (fs.readFileSync(req, "utf8").startsWith(id + " ")) { fs.rmSync(req); taken = false; } } catch {}
  return { map, ok: false, error: taken ? "took the request and never answered" : "never took the request: its livemods is older than in-place reload, or its game thread is stuck" };
};
Promise.all(Object.keys(want).map(one)).then((all) => console.log(JSON.stringify(all)));`;
  return `/usr/local/bin/bun -e ${shQuote(js)}`;
}

/** Reloads `want` in place. Throws with each map's reason when one refuses: that map still shows its old files, players on. */
export async function reloadMods(want: Record<string, string[]>, say: (s: string) => void, run: typeof sshRun = sshRun): Promise<ReloadAnswer[]> {
  if (!Object.keys(want).length) return [];
  const r = await run(modReloadScript(want, `r${Date.now()}`), { capture: true });
  const line = String(r.stdout).split("\n").reverse().find((l) => l.startsWith("["));
  if (r.status !== 0 || !line) throw new Error(`mod reload: exit ${r.status}: ${String(r.stderr || r.stdout).trim().slice(-400)}`);
  const all = JSON.parse(line) as ReloadAnswer[];
  for (const a of all.filter((a) => a.ok)) say(`mod reload ${a.map}: mods ${want[a.map]!.join(", ")} in place, ${a.changed} default(s) on ${a.objects} live object(s), longest tick ${a.ms} ms`);
  const refused = all.filter((a) => !a.ok);
  if (refused.length) throw new Error(`mod reload refused, players still on with the old files: ${refused.map((a) => `${a.map}: ${a.error}`).join("; ")}`);
  return all;
}

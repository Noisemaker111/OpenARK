// `openark vps events <map> [--since 1h] [--kind tame,kill,hit]` and `openark vps dino <map> <id1:id2|text>`:
// one typed, UTC-stamped query over what a map writes, instead of hand-written python over ssh.
//
// Workers answering "what happened to that dino / player" ran ~12 `python3 - <<EOF` scripts per
// investigation on the host, guessed file paths (`find / -name hitreg.jsonl`), reconciled three time
// bases by hand and flip-flopped four times on whether a dino was tamed or destroyed (rows D1, D2,
// D3, D19, D25, D26, D38). The files, per map, in `/srv/ark/maps/<Map>/` (testmaps:
// `/srv/ark/testmaps/<name>/`):
//   analytics/<YYYY-MM-DD>.jsonl  livemods analytics, one file per UTC day. `t` = unix ms, `k` = kind,
//                                 `p` = player (tribe name for tamedeath/dmg_tame), `c` = class/item,
//                                 `l` = level (a player's base + extra levels; a dino's level on tame,
//                                 kill and tamedeath), `v` = victim (kill) or summed value, `n` = count,
//                                 `a`/`b` = what/target, `w` = weapon, `by` = killer, `s` = session s.
//   hitreg.jsonl                  arrow hit registration verdicts; `t` = unix seconds (float).
//   witness.jsonl                 every wild dino removal: `t` = unix ms, `ids` = DinoID1:DinoID2,
//                                 `kind`, `class`, `name`, `level`, `cause`.
//   server-diag.jsonl             tick heartbeats/hitches; `t_s` = seconds since that process started
//                                 (no wall clock yet, so not joined here).
//   telemetry/<day>.jsonl         per-10 s tick telemetry (`timestamp_ms`), not events.
// World saves: `/srv/ark/server/ShooterGame/Saved/SavedArks/<Map>.ark` plus `<Map>_DD.MM.YYYY_HH.MM.SS.ark`
// backups (host clock is UTC); `Saved/<Map>/` holds an older copy (Dec 5), not the live save.
// There is no admin-command log yet (ForceTame/summon leave no row; D27 is a livemods change).
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { gunzipSync } from "node:zlib";
import { shQuote, sshRun } from "../lib/ssh.ts";

export interface EventRow {
  /** ISO UTC. */
  at: string;
  ms: number;
  src: "analytics" | "hitreg" | "witness";
  kind: string;
  who: string;
  what: string;
  detail: string;
  /** DinoID1:DinoID2 when the row names one dino. */
  ids?: string;
}

/** Analytics kinds that fire every minute or second: left out unless `--kind` names them. */
export const NOISY_KINDS = new Set(["pos", "cost"]);

/** `1h`, `30m`, `2d`, `90s`, an ISO time or unix seconds/ms -> unix ms. */
export function parseWhen(s: string, now = Date.now()): number {
  const rel = /^(\d+(?:\.\d+)?)([smhd])$/.exec(s.trim());
  if (rel) return now - Number(rel[1]) * { s: 1e3, m: 6e4, h: 3.6e6, d: 8.64e7 }[rel[2] as "s" | "m" | "h" | "d"];
  if (/^\d{10}(\.\d+)?$/.test(s)) return Number(s) * 1000;
  if (/^\d{13}$/.test(s)) return Number(s);
  const t = Date.parse(/[zZ]|[+-]\d\d:?\d\d$/.test(s) ? s : `${s}Z`);
  if (Number.isNaN(t)) throw new Error(`not a time: "${s}" (use 1h, 30m, 2d, 2026-12-14T18:00 (UTC) or unix seconds)`);
  return t;
}

/** UTC days (`YYYY-MM-DD`) covering [from, to]. */
export function utcDays(from: number, to: number): string[] {
  const out: string[] = [];
  for (let d = Date.UTC(new Date(from).getUTCFullYear(), new Date(from).getUTCMonth(), new Date(from).getUTCDate()); d <= to; d += 8.64e7) {
    out.push(new Date(d).toISOString().slice(0, 10));
  }
  return out;
}

const iso = (ms: number) => new Date(ms).toISOString().replace(/\.\d{3}Z$/, "Z");
const str = (v: unknown) => (v === undefined || v === null ? "" : String(v));

export function fromAnalytics(o: Record<string, unknown>): EventRow | null {
  const ms = Number(o.t);
  const kind = str(o.k);
  if (!ms || !kind) return null;
  const lvl = o.l !== undefined ? ` lvl ${o.l}` : "";
  const at = o.x !== undefined ? ` at ${o.x},${o.y},${o.z}` : "";
  let what = "";
  switch (kind) {
    case "tame": case "engram": what = `${str(o.c)}${lvl}`; break;
    case "tamedeath": what = `${str(o.c)}${lvl} killed by ${str(o.by)}${at}`; break;
    case "kill": what = `${str(o.v)}${lvl}${o.wild ? " (wild)" : ""} with ${str(o.w)}${at}`; break;
    case "death": what = `killed by ${str(o.by)} (${str(o.w)})${lvl}${at}`; break;
    case "join": case "lvl": what = `level ${str(o.l)}`; break;
    case "leave": what = `after ${str(o.s)} s`; break;
    case "levelup": what = `${str(o.stat)} on ${str(o.on)}`; break;
    case "pos": what = `${o.x},${o.y},${o.z}${o.ride ? ` riding ${str(o.ride)}` : ""}`; break;
    case "cost": what = `${str(o.us)} us/s, ${str(o.players)} players`; break;
    default: what = [str(o.a), str(o.b)].filter(Boolean).join(" -> ") + (o.n !== undefined ? ` x${o.n}` : "") + (o.v !== undefined ? ` = ${o.v}` : "");
  }
  return { at: iso(ms), ms, src: "analytics", kind, who: str(o.p), what, detail: "" };
}

export function fromHitreg(o: Record<string, unknown>): EventRow | null {
  const ms = Math.round(Number(o.t) * 1000);
  if (!ms) return null;
  return { at: iso(ms), ms, src: "hitreg", kind: "hit", who: str(o.by), what: `${str(o.verdict)} ${str(o.class)} ${str(o.bone)}`.trim(), detail: `range ${str(o.range_cm)} cm` };
}

export function fromWitness(o: Record<string, unknown>): EventRow | null {
  const ms = Number(o.t);
  if (!ms) return null;
  return {
    at: iso(ms), ms, src: "witness", kind: str(o.kind) || "removed", who: "", ids: str(o.ids),
    what: `${str(o.name) || str(o.class)} lvl ${str(o.level)} (${str(o.ids)}) at ${o.x},${o.y},${o.z}`,
    detail: str(o.cause),
  };
}

/** `<src>\t<json>` lines (as the host script prints them) -> rows. */
export function parseLines(text: string): EventRow[] {
  const rows: EventRow[] = [];
  for (const line of text.split("\n")) {
    const tab = line.indexOf("\t");
    if (tab < 0) continue;
    let o: Record<string, unknown>;
    try { o = JSON.parse(line.slice(tab + 1)); } catch { continue; }
    const src = line.slice(0, tab);
    const r = src === "analytics" ? fromAnalytics(o) : src === "hitreg" ? fromHitreg(o) : src === "witness" ? fromWitness(o) : null;
    if (r) rows.push(r);
  }
  return rows.sort((a, b) => a.ms - b.ms);
}

export interface EventFilter { from: number; to: number; kinds?: Set<string>; who?: string; dino?: string }

export function filterEvents(rows: EventRow[], f: EventFilter): EventRow[] {
  const who = f.who?.toLowerCase();
  const dinoIds = f.dino && /^\d+:\d+$/.test(f.dino) ? f.dino : undefined;
  const dinoText = f.dino && !dinoIds ? f.dino.toLowerCase() : undefined;
  return rows.filter((r) => {
    if (r.ms < f.from || r.ms > f.to) return false;
    if (f.kinds ? !f.kinds.has(r.kind) : NOISY_KINDS.has(r.kind)) return false;
    if (who && !r.who.toLowerCase().includes(who)) return false;
    if (dinoIds && r.ids !== dinoIds) return false;
    if (dinoText && !`${r.what} ${r.detail}`.toLowerCase().includes(dinoText)) return false;
    return true;
  });
}

export function formatRow(r: EventRow): string {
  return `${r.at}  ${r.kind.padEnd(10)} ${(r.who || "-").padEnd(16)} ${r.what}${r.detail ? `  [${r.detail.slice(0, 120)}]` : ""}`;
}

/** Host script: every source line for these days, prefixed with its source name, gzipped. */
export function eventsScript(map: string, days: string[]): string {
  const m = shQuote(map.replace(/[^A-Za-z0-9_.-]/g, ""));
  return [
    `d=/srv/ark/maps/${m}; [ -d "$d" ] || d=/srv/ark/testmaps/${m}; [ -d "$d" ] || { echo "no map or testmap named ${m.replace(/'/g, "")}" >&2; exit 3; }`,
    `cd "$d"; {`,
    ...days.map((day) => `  [ -f analytics/${day}.jsonl ] && sed 's/^/analytics\\t/' analytics/${day}.jsonl;`),
    `  [ -f hitreg.jsonl ] && sed 's/^/hitreg\\t/' hitreg.jsonl;`,
    `  [ -f witness.jsonl ] && sed 's/^/witness\\t/' witness.jsonl;`,
    `  true; } | gzip -c`,
  ].join("\n");
}

async function fetchEvents(map: string, from: number, to: number): Promise<EventRow[]> {
  const r = await sshRun(eventsScript(map, utcDays(from, to)), { capture: true, binary: true });
  if (r.status !== 0) throw new Error(String(r.stderr ?? "").trim() || `host exited ${r.status}`);
  return parseLines(gunzipSync(r.stdout as unknown as Buffer).toString("utf8"));
}

function opt(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

export const EVENTS_USAGE = "openark vps events <map|testmap> [--since 1h] [--until <time>] [--kind tame,kill,hit,...] [--player <name>] [--dino <id1:id2|text>] [--limit 200] [--json]";
export const DINO_USAGE = "openark vps dino <map|testmap> <id1:id2|name|class> [--since 7d] [--saves current|all|none] [--json]";

export async function cmdEvents(args: string[]): Promise<void> {
  const map = args[0];
  if (!map || map.startsWith("--")) throw new Error(`usage: ${EVENTS_USAGE}`);
  const now = Date.now();
  const from = parseWhen(opt(args, "--since") ?? "1h", now);
  const to = opt(args, "--until") ? parseWhen(opt(args, "--until")!, now) : now;
  const kinds = opt(args, "--kind") ? new Set(opt(args, "--kind")!.split(",").map((k) => k.trim()).filter(Boolean)) : undefined;
  const rows = filterEvents(await fetchEvents(map, from, to), { from, to, kinds, who: opt(args, "--player"), dino: opt(args, "--dino") });
  const limit = Number(opt(args, "--limit") ?? 200);
  const shown = rows.slice(-limit);
  if (args.includes("--json")) {
    console.log(JSON.stringify(shown));
    return;
  }
  console.log(`# ${map}: ${rows.length} events ${iso(from)} .. ${iso(to)} (UTC)${kinds ? ` kind ${[...kinds].join(",")}` : " (pos/cost hidden; --kind pos,cost shows them)"}${rows.length > shown.length ? `, last ${shown.length} shown (--limit)` : ""}`);
  for (const r of shown) console.log(formatRow(r));
}

/** Local arksave binary (release build in this checkout's shared target dir). */
function arksavePath(): string | undefined {
  const repo = path.resolve(import.meta.dir, "..", "..", "..");
  return ["release", "fast"].map((p) => path.join(repo, "target", p, process.platform === "win32" ? "arksave.exe" : "arksave")).find((p) => existsSync(p));
}

export async function cmdDino(args: string[]): Promise<void> {
  const [map, who] = args;
  if (!map || !who || who.startsWith("--")) throw new Error(`usage: ${DINO_USAGE}`);
  const now = Date.now();
  const from = parseWhen(opt(args, "--since") ?? "7d", now);
  const rows = filterEvents(await fetchEvents(map, from, now), { from, to: now, kinds: new Set(["tame", "tamedeath", "kill", "hit", "destroy", "removed", "death", "dmg_tame"]), dino: who });
  const json = args.includes("--json");
  const saves = opt(args, "--saves") ?? "current";
  const found: { save: string; lines: string[] }[] = [];
  if (saves !== "none") {
    const exe = arksavePath();
    if (!exe) throw new Error("arksave not built: cargo.exe build --release -p ark-save --bin arksave");
    const safe = map.replace(/[^A-Za-z0-9_.-]/g, "");
    const list = await sshRun(`cd /srv/ark/server/ShooterGame/Saved && ls -t SavedArks/${safe}.ark SavedArks/${safe}_*.ark TestMap_${safe}/*.ark 2>/dev/null`, { capture: true });
    const files = String(list.stdout).split("\n").map((s) => s.trim()).filter(Boolean);
    const pick = saves === "all" ? files : files.slice(0, 1);
    const tmp = mkdtempSync(path.join(os.tmpdir(), "vps-dino-"));
    try {
      for (const f of pick) {
        const r = await sshRun(`gzip -1 -c ${shQuote(`/srv/ark/server/ShooterGame/Saved/${f}`)}`, { capture: true, binary: true });
        if (r.status !== 0) { found.push({ save: f, lines: [`could not read: ${String(r.stderr)}`] }); continue; }
        const local = path.join(tmp, path.basename(f));
        writeFileSync(local, gunzipSync(r.stdout as unknown as Buffer));
        const out = spawnSync(exe, ["dinos", local, who], { encoding: "utf8" });
        found.push({ save: f, lines: `${out.stdout}${out.stderr}`.trim().split("\n") });
      }
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  }
  if (json) {
    console.log(JSON.stringify({ events: rows, saves: found }));
    return;
  }
  console.log(`# ${map} dino "${who}": ${rows.length} events since ${iso(from)} (UTC)`);
  for (const r of rows) console.log(formatRow(r));
  for (const s of found) {
    console.log(`# save ${s.save}`);
    for (const l of s.lines.slice(1)) console.log(l);
    console.log(`  ${s.lines[0]?.replace(/^.*?: /, "") ?? ""}`);
  }
}

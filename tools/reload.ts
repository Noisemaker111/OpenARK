#!/usr/bin/env bun
// openark reload: the one way a change reaches Jon's running game and his map, once it has landed.
//
//   openark reload [--since <sha>] [--quiet-s <s>] [--dry-run]   reload what landed on origin/main (run once after landings; door never starts it)
//   openark reload --at <sha> [--since <sha>] [--dry-run]         reload exactly <sha> (landed on origin/main), one round: no waiting for
//                                                                 landings and no second round for what lands meanwhile (a reload Jon
//                                                                 approved for one proven build, while other workers keep landing)
//   openark reload queue                                          record what landed as waiting for the next reload (`status` does it
//                                                                 first, so nobody has to run it). Reads only git, never the game, so a closed game never
//                                                                 blocks or fails a land; the reload itself stays Jon's call
//   openark reload --plan [--since <sha>]                         offline: what would ship per side and the card text; reads only git
//                                                                 (--dry-run also asks the live box who is online and for its promote plan)
//   openark reload status [<sha>...] [--json]                    per commit: live at, first used in game at, errors seen
//   openark reload watch                                         (background) follow the game and server logs for real use
//   openark reload audit [--json]                                exit 1 when Jon's game or a map took a build outside this pipeline
//
// Jon, Dec 20: "why does the dev loop and the workflow not know that its working perfectly in game, and ideally thats
// what a end of a session thing does no? like commit and then this happen". About eight workers each hot-reloaded into his
// game and The Island mid-task: one lag spike per worker, one worker's uncommitted build replaced another's, and nobody
// learned whether the change worked in play. So workers verify offline (`openark mod`, tests, testmaps), land, and this
// pipeline does the rest, one run at a time:
//   batch    waits until no land is running and the last land ended --quiet-s ago (default 60 s), so changes landing
//            close together go in as one reload; a run that ends with newer commits on origin/main goes again
//   build    a clean detached tree at origin/main (target/reload-tree): only committed, landed code, never a worktree's
//   plan     client leg when the commits touch the payload's inputs, server leg (`--server all`, so an empty map is the
//            canary) when they touch arkfix/livemods. Who is online never holds a leg back: a reload is seamless for every
//            player or it is a bug in the reload path (Jon, Dec 21)
//   reload   tools/dev.ts in that tree with OPENARK_RELOAD_RUN set (dev.ts refuses Jon's game and the maps without it)
//   announce <Win64>/ark-payload/reload-notice.json: which side, which feature, the commit's `Users see:` line (else its
//            subject), live or failed. The payload shows it on Jon's HUD (hud/reload_notice.rs)
//   record   target/reload-events.jsonl, one line per commit and event: live / failed / used / error
//   card     the first time the payload logs `reload card: showing <id>`, `reload watch` grabs the game window
//            (OpenARK's `game screenshot`, no input) into target/reload/card-<id>-<n>.png: the card drawn in the real
//            game, not a render. It keeps watching while a staged card has not been shown (ARK closed at reload), 24 h.
//   watch    a background `reload watch` follows ark-render.log and the server logs. A commit names what real use looks
//            like with a trailer `In-game: client: <regex>` or `In-game: server: <regex>`; the first matching line is its
//            `used` event. Errors (panics, failed hooks, rollbacks, crash files) after a reload are `error` events.
import { appendFileSync, closeSync, existsSync, type FSWatcher, mkdirSync, openSync, readFileSync, readdirSync, readSync, renameSync, rmSync, statSync, watch, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { HOT_CLIENT, primaryCheckoutRoot } from "./gate/real-use.ts";
import { type Ensure, clientCompileKey, ensure as ensureClientCompile, readProof } from "./gate/windows-client.ts";
import { spawnPersistent } from "../ark-render/tools/lib/ssh.ts";
import { pidAlive, readLock, releaseLock, takeLock } from "./lock.ts";

// ---------- pure helpers (tools/reload.test.ts) ----------

/** Inputs of the server libraries `openark dev --server` hot-swaps (arkfix + livemods and their path deps). */
export const HOT_SERVER = [
  "ark-render/crates/arkfix/",
  "ark-render/crates/livemods/",
  "ark-render/crates/arkhook/",
  "ark-render/crates/ark-net-fast/",
  "games/evolved/ark-server-abi/",
  "helpers/ark-contracts/",
  "helpers/ark-metrics/",
  "helpers/ark-modkit/",
  "helpers/game-toolkit/",
  "ark-render/Cargo.toml",
  "ark-render/Cargo.lock",
];

const under = (file: string, prefix: string) => (prefix.endsWith("/") ? file.startsWith(prefix) : file === prefix);

export interface Commit {
  sha: string;
  subject: string;
  body: string;
  files: string[];
}

export type Side = "client" | "server";

export function sidesOf(files: string[]): Side[] {
  const s: Side[] = [];
  if (files.some((f) => HOT_CLIENT.some((p) => under(f, p)) && !f.startsWith("tools/"))) s.push("client");
  if (files.some((f) => HOT_SERVER.some((p) => under(f, p)))) s.push("server");
  return s;
}

/** The commit's `Users see:` paragraph (it may wrap onto following lines, up to a blank line or a trailer), else null. */
export function usersSee(body: string): string | null {
  const m = /^Users see:[ \t]*(\S.*(?:\r?\n(?![ \t]*\r?\n)(?!\S[\w-]*: ).*)*)/im.exec(body);
  return m ? m[1]!.replace(/\s*\r?\n\s*/g, " ").trim() : null;
}

/** A `Users see:` that says players see nothing ("nothing; ...", "nothing unless ..."): not a line on the card. */
export const seesNothing = (c: Pick<Commit, "body">) => /^nothing\b/i.test(usersSee(c.body) ?? "");

/** The longest card line (two rows of the card at its width). */
export const WHAT_MAX = 150;

/** The commit's `Users see:` paragraph (first sentence), else its subject without the `feature:` prefix. */
export function whatsNew(c: Pick<Commit, "subject" | "body">): string {
  const see = usersSee(c.body);
  const raw = see ?? c.subject.replace(/^[\w./, -]+?(\([^)]*\))?:\s*/, "");
  const first = raw.split(/(?<=[.!?])\s+/)[0]!.replace(/\.$/, "");
  const s = first.charAt(0).toUpperCase() + first.slice(1);
  // The card wraps a line onto two rows (ark-ui reload_card); past this it would need a third.
  return s.length > WHAT_MAX ? `${s.slice(0, WHAT_MAX - 3).trimEnd()}...` : s;
}

/** The feature a commit changes: its subject's `feature:` / `feature(scope):` prefix, else the first changed crate or module. */
export function featureOf(c: Pick<Commit, "subject" | "files">): string {
  const m = /^([\w./-]+)(?:\(([^)]*)\))?:\s/.exec(c.subject);
  if (m) return (m[1] === "fix" || m[1] === "feat") && m[2] ? m[2] : m[1]!;
  for (const f of c.files) {
    const mod = /^ark-render\/crates\/ark-render\/src\/([\w-]+)/.exec(f) ?? /^ark-render\/crates\/([\w-]+)/.exec(f);
    if (mod) return mod[1]!.replace(/\.rs$/, "");
  }
  return "update";
}

export interface UseSignal { side: Side; re: string }

/** `In-game: client: <regex>` / `In-game: server: <regex>` trailers: the log line that shows the change was used in play. */
export function useSignals(body: string): UseSignal[] {
  const out: UseSignal[] = [];
  for (const m of body.matchAll(/^In-game:[ \t]*(client|server):[ \t]*(\S.*)$/gim)) {
    try {
      new RegExp(m[2]!.trim(), "i");
      out.push({ side: m[1]!.toLowerCase() as Side, re: m[2]!.trim() });
    } catch {}
  }
  return out;
}

export type NoticeState = "live" | "failed" | "waiting";
/** One card line. `side` "both": the commit changed the game and the maps (its state is the worse of the two). */
export interface NoticeItem { side: Side | "both"; feature: string; what: string; sha: string; state: NoticeState }
/** `<Win64>/ark-payload/reload-notice.json`; the payload draws it (ark-ui `reload_card`, payload `hud/reload_card.rs`). */
export interface Notice { id: string; at: string; items: NoticeItem[]; more?: number }

/** The card's line count: ark-ui's `reload_card::MAX_LINES` draws no more. */
export const CARD_LINES = 6;

/**
 * Features players meet in play (payload modules with in-game UI, gameplay features of the server mod). A commit known
 * only by its subject ranks above plumbing when its feature is one of these.
 */
export const PLAYER_FEATURES = new Set(["phone", "wheel", "map", "pings", "chat", "crafting", "hud", "shrink_gate", "weapons", "tame_call", "tamesummon", "map_social"]);

/** The feature names a subject's prefix gives ("pings, wheel: ..." -> pings, wheel; "fix(map): ..." -> fix, map). */
export const subjectFeatures = (subject: string): string[] => {
  const m = /^([\w./, -]+?)(?:\(([^)]*)\))?:\s/.exec(subject);
  return m ? [...m[1]!.split(/,\s*/), ...(m[2] ? m[2].split(/,\s*/) : [])].map((f) => f.trim().toLowerCase().replace(/-/g, "_")) : [];
};

const worse = (a: NoticeState, b: NoticeState): NoticeState => (a === "failed" || b === "failed" ? "failed" : a === "waiting" || b === "waiting" ? "waiting" : "live");

/**
 * The card: one line per commit (game and maps merged), the `max` that matter most to players, in landing order. A commit
 * whose `Users see:` says "nothing" has no line. Over `max` they rank:
 *   1. a feature new in this batch, written for players (a `Users see:` line)
 *   2. a commit whose subject names a player feature (wheel, map, ...: PLAYER_FEATURES) but says nothing for players
 *   3. a follow-up: written for players about a feature an earlier commit of the batch introduced (the phone's screen
 *      fix when the phone itself is new)
 *   4. the rest (plumbing)
 * and within a rank the newest win. So plumbing never pushes a feature off, and a fix to a feature players have not
 * seen yet never pushes off one they have.
 */
export function noticeItems(commits: Commit[], state: Record<Side, NoticeState | undefined>, max = CARD_LINES): NoticeItem[] {
  const items: (NoticeItem & { rank: number; i: number })[] = [];
  const seen = new Set<string>();
  for (const c of commits) {
    if (seesNothing(c)) continue;
    const sides = sidesOf(c.files).filter((s) => state[s]);
    if (!sides.length) continue;
    const feature = featureOf(c);
    const said = usersSee(c.body) !== null;
    // A follow-up: a later commit written for players about a feature an earlier one in this batch introduced.
    const followUp = said && seen.has(feature);
    if (said) seen.add(feature);
    const rank = said ? (followUp ? 3 : 1) : subjectFeatures(c.subject).some((f) => PLAYER_FEATURES.has(f)) ? 2 : 4;
    const st = sides.map((s) => state[s]!).reduce(worse);
    items.push({ side: sides.length > 1 ? "both" : sides[0]!, feature, what: whatsNew(c), sha: c.sha.slice(0, 8), state: st, rank, i: items.length });
  }
  const kept = new Set([...items].sort((a, b) => a.rank - b.rank || b.i - a.i).slice(0, max).map((x) => x.i));
  return items.filter((x) => kept.has(x.i)).map(({ rank: _, i: __, ...x }) => x);
}

/** The notice the payload reads: the card's lines and how many more changed. */
export function notice(id: string, at: string, commits: Commit[], state: Record<Side, NoticeState | undefined>): Notice {
  const all = noticeItems(commits, state, Infinity).length;
  const items = noticeItems(commits, state);
  return { id, at, items, ...(all > items.length ? { more: all - items.length } : {}) };
}

/**
 * `openark reload --plan`: what a reload from `from` to `target` would ship, per side, with the card text of every
 * commit (the card itself shows the last `max`). Pure; reads nothing live.
 */
export function planLines(from: { client?: string; server?: string }, target: string, client: Commit[], server: Commit[], max = CARD_LINES): string[] {
  const out: string[] = [];
  const short = (s?: string) => s?.slice(0, 10) ?? "-";
  out.push(`origin/main ${short(target)}`);
  const devArgs = ["openark dev", ...(client.length ? [] : ["--no-client"]), ...(server.length ? ["--server", "all"] : [])].join(" ");
  out.push(client.length || server.length ? `would run: ${devArgs} (in a clean tree at ${short(target)}, as openark reload)` : "nothing that runs in the game or on a map changed: nothing to reload");
  for (const [side, list, f] of [["client", client, from.client], ["server", server, from.server]] as const) {
    out.push(`${side}: ${list.length} commit(s) since ${short(f)}${list.length ? "" : " (leg skipped)"}`);
    for (const c of list) out.push(`  ${c.sha.slice(0, 10)} ${featureOf(c)}: ${whatsNew(c)}`);
  }
  const commits = [...new Map([...client, ...server].map((c) => [c.sha, c])).values()];
  const state = { client: client.length ? "live" : undefined, server: server.length ? "live" : undefined } as const;
  const all = noticeItems(commits, state, Infinity);
  if (all.length) {
    out.push(`card: ${all.length} line(s)${all.length > max ? `; it shows the ${max} that matter most to players, then "+${all.length - max} more"` : ""}`);
    for (const i of noticeItems(commits, state, max)) out.push(`  [${i.side}] ${i.what}`);
  }
  return out;
}

/**
 * A client leg ships only a client tree that passed the Windows client compile on a door runner
 * (tools/gate/windows-client.ts): the payload, its loader and ark-ui build only for Windows, and before Dec 21 a reload
 * was their first compile, inside Jon's game. No proof and no runner that can make one: the reload does not run.
 */
export function clientCompileGate(clientLeg: boolean, res: Ensure | null): { go: boolean; line: string } {
  if (!clientLeg) return { go: true, line: "client compile: no client leg" };
  if (!res) return { go: false, line: "reload REFUSED: the client tree was never checked by the Windows client compile" };
  return res.ok ? { go: true, line: `client compile: ${res.how}` } : { go: false, line: `reload REFUSED: ${res.why}` };
}

/**
 * Why `--at <sha>` cannot be the reload's target, or null. A pin is a commit already landed (an ancestor of origin/main), so
 * the reload still ships only landed code; it just does not take what lands after it.
 */
export function pinProblem(at: string | undefined, resolved: string | null, landed: boolean): string | null {
  if (at === undefined) return null;
  if (!at || at.startsWith("--")) return "--at needs a commit";
  if (!resolved) return `--at ${at}: no such commit here (git fetch origin main first)`;
  if (!landed) return `--at ${at}: ${resolved.slice(0, 10)} is not on origin/main; reload ships only landed commits`;
  return null;
}

/**
 * Whether a dev.ts row put the change where the player gets it. A client staged while ARK is closed (`restart-needed`,
 * "ARK not running here: ... loads at next launch") is: the staged payload is what loads at launch and draws the card,
 * so the card must say live, not failed (Dec 21: the first reload with ARK closed marked every client line failed).
 * A restart-needed for a running game (startup-only hooks, an old loader) is not: that game keeps the old code.
 */
export function rowLands(r: { state: string; reason: string }): boolean {
  return r.state === "live" || (r.state === "restart-needed" && /^ARK not running here: .*loads at next launch/.test(r.reason));
}

/** The notice id in the payload's `reload card: showing <id> (...)` log line, or null. */
export function cardShown(line: string): string | null {
  return /reload card: showing (\S+)/.exec(line)?.[1] ?? null;
}

/** A staged card not yet shown to the end keeps the watcher up (ARK was closed at reload): id of the notice, else null. */
export function cardWaiting(noticeText: string | null, seenText: string | null): string | null {
  if (!noticeText) return null;
  try {
    const id = (JSON.parse(noticeText) as { id?: unknown }).id;
    return typeof id === "string" && id && id !== seenText?.trim() ? id : null;
  } catch {
    return null;
  }
}

/** Wait reason before a batch may start, or null when it may: the last door landing on origin/main was under quietS ago. */
export function batchWait(lastLandMs: number | null, nowMs: number, quietS: number): string | null {
  if (lastLandMs !== null && nowMs - lastLandMs < quietS * 1000) {
    return `last landing was ${Math.round((nowMs - lastLandMs) / 1000)} s ago; waiting ${quietS} s of quiet so close landings go in together`;
  }
  return null;
}

export interface PlayerLine { map: string; name: string; folder: string | null }

/** `openark server players` output -> one entry per player, with the map heading it sits under. */
export function parsePlayers(out: string): PlayerLine[] {
  const res: PlayerLine[] = [];
  let map = "";
  for (const line of out.split(/\r?\n/)) {
    const h = /^(\S.*?) \((\d+)\)\s*$/.exec(line);
    if (h) {
      map = h[1]!;
      continue;
    }
    const p = /^\s{2,}(.+?)\s{2,}(\d{17})\s+(\S+)(?:\s+(.+))?$/.exec(line);
    if (p && map) res.push({ map, name: p[1]!.trim(), folder: p[4]?.trim() ?? null });
  }
  return res;
}

/** Players who are not Jon (Jon = the player whose game folder is this PC's Tiny). */
export function otherPlayers(players: PlayerLine[], jonWin64: string): PlayerLine[] {
  const norm = (s: string) => s.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
  return players.filter((p) => !p.folder || norm(p.folder) !== norm(jonWin64));
}

export interface LegPlan { client: boolean; server: boolean; held?: string }

/**
 * Which legs this reload runs. Who is online never holds one back (Jon, Dec 21: "the idea of the project is seamless for
 * all users this is core feature"): a server reload has to be seamless for every connected player, and a path that is
 * not is a bug to fix there (tools/reload.test.ts fails if this ever gates on players again).
 */
export function planLegs(clientCommits: number, serverCommits: number, _players: PlayerLine[] | string, _jonWin64: string): LegPlan {
  return { client: clientCommits > 0, server: serverCommits > 0 };
}

/** Client log lines after a reload that mean it is not healthy. */
export const CLIENT_ERROR = /panic at |hook failed|symbols? missing|hot-swap to v\d+ FAILED|payload_rollback|rolling back|\[ERROR\]/i;
/** Server log lines that mean a map is not healthy. */
export const SERVER_ERROR = /Fatal error|panicked at|Segmentation fault|Assertion failed|PROMOTE HALTED|rolled back/i;

export type ReloadEvent =
  | { event: "live" | "failed"; run: string; sha: string; subject: string; side: Side; at: string; why?: string; signals?: UseSignal[] }
  | { event: "used"; run: string; sha: string; side: Side; at: string; line: string }
  | { event: "error"; run: string; side: Side; at: string; line: string; shas: string[] }
  | { event: "deferred" | "refused"; run: string; sha: string; side: Side; at: string; why: string }
  | { event: "queued"; run: string; sha: string; subject: string; side: Side; at: string };

/** What a landing queues for the next reload: each commit that runs in the game or on a map, per side, unless that side already knows it. */
export function queueItems(commits: Commit[], events: ReloadEvent[]): { sha: string; subject: string; side: Side }[] {
  const known = new Set(events.flatMap((e) => ("sha" in e && e.event !== "used" ? [`${e.sha}:${e.side}`] : [])));
  return commits.flatMap((c) => sidesOf(c.files).filter((side) => !known.has(`${c.sha}:${side}`)).map((side) => ({ sha: c.sha, subject: c.subject, side })));
}

/**
 * Why args reaching the reload path are not a reload, or null. A leading word there is a typo or a subcommand that copy
 * predates (an older reload.ts read `queue` as "reload now"), so it is refused: it never reloads Jon's game.
 */
export function unknownCommand(args: string[]): string | null {
  return args[0] && !args[0].startsWith("-") ? `openark reload: unknown command ${args[0]} (see --help); nothing reloaded` : null;
}

/**
 * Where a queue run starts for one side: the trunk sha the last queue run saw, else that side's last reload, whichever is
 * still on trunk; null (just the newest landing) when neither is. Commits a side already knows are skipped by queueItems.
 */
export function queueFrom(side: Side, mark: string | undefined, st: ReloadState, onTrunk: (sha: string) => boolean): string | null {
  return [mark, st[side]?.sha].find((s): s is string => !!s && onTrunk(s)) ?? null;
}

export interface ReloadState { cutover?: string; client?: { sha: string; at: string }; server?: { sha: string; at: string } }

/**
 * Where each side's reload starts: --since, else that side's last reload. Never a queued commit: the queue records what a
 * landing owes the game, it does not move a reload's start, so `--at <sha>` still ships exactly start..<sha> and what landed
 * after the pin stays queued for the next reload.
 */
export function startPoints(since: string | undefined, st: ReloadState): Record<Side, string | undefined> {
  return { client: since ?? st.client?.sha, server: since ?? st.server?.sha };
}

/** Per commit: its newest live/failed, first use, and errors from runs that put it live. */
export function commitStatus(events: ReloadEvent[], sha: string) {
  const mine = events.filter((e) => ("sha" in e && sha.startsWith(e.sha.slice(0, Math.min(sha.length, e.sha.length)))) || (e.event === "error" && e.shas.some((s) => s.startsWith(sha) || sha.startsWith(s))));
  const live = mine.filter((e) => e.event === "live" || e.event === "failed" || e.event === "deferred" || e.event === "queued");
  return {
    reloads: live.map((e) => ({ side: e.side, event: e.event, at: e.at, ...("why" in e && e.why ? { why: e.why } : {}) })),
    used: mine.filter((e) => e.event === "used").map((e) => ({ side: e.side, at: e.at, line: (e as { line: string }).line })),
    errors: mine.filter((e) => e.event === "error").map((e) => ({ side: e.side, at: e.at, line: (e as { line: string }).line })),
  };
}

/** Commits that went live with a use signal and have not been seen used yet, within `maxAgeMs`. */
export function pendingUse(events: ReloadEvent[], nowMs: number, maxAgeMs: number): { sha: string; side: Side; re: RegExp; liveAt: number }[] {
  const used = new Set(events.filter((e) => e.event === "used").map((e) => `${(e as { sha: string }).sha}:${e.side}`));
  const out = new Map<string, { sha: string; side: Side; re: RegExp; liveAt: number }>();
  for (const e of events) {
    if (e.event !== "live" || !e.signals?.length) continue;
    const at = Date.parse(e.at);
    if (nowMs - at > maxAgeMs) continue;
    for (const s of e.signals) {
      if (s.side !== e.side || used.has(`${e.sha}:${s.side}`)) continue;
      out.set(`${e.sha}:${s.side}`, { sha: e.sha, side: s.side, re: new RegExp(s.re, "i"), liveAt: at });
    }
  }
  return [...out.values()];
}

/** dev.ts manifest notes the pipeline writes (`land <sha>`); anything else staged into Jon's game is out of pipeline. */
export const pipelineNote = (sha: string) => `land ${sha.slice(0, 10)}`;

export interface AuditInput {
  cutoverMs: number;
  manifests: { file: string; note: string; mtimeMs: number }[];
  promotes: { at: string; by: string; map: string; what: string }[];
}

/** Every reload into Jon's game or a map since the cutover that did not come from this pipeline. */
export function auditViolations(a: AuditInput): string[] {
  const v: string[] = [];
  for (const m of a.manifests) {
    if (m.mtimeMs >= a.cutoverMs && !m.note.startsWith("land ") && m.note.startsWith("dev ")) {
      v.push(`client: ${m.file} staged "${m.note}" at ${new Date(m.mtimeMs).toISOString()} outside openark reload`);
    }
  }
  for (const p of a.promotes) {
    const t = Date.parse(p.at);
    if (Number.isFinite(t) && t >= a.cutoverMs && /^dev:/.test(p.by)) v.push(`server: ${p.map} took ${p.what} from ${p.by} at ${p.at} outside openark reload`);
  }
  return v;
}

/** `openark server gate log` rows: `20261221-025011  dev:95d7d613 TheIsland  fda14665ba3a canary_ok  promote livemods ...`. */
export function parseGateLog(out: string): { at: string; by: string; map: string; what: string }[] {
  const rows: { at: string; by: string; map: string; what: string }[] = [];
  for (const line of out.split(/\r?\n/)) {
    // by and map are separated by one space (`dev:95d7d613 TheIsland`, `openark server (PC) TheIsland`): map is the last word.
    const m = /^(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})\s+(.+?)\s+(\S+)\s+([0-9a-f]{12})\s+(\S+)\s+(.*)$/.exec(line);
    if (!m) continue;
    rows.push({ at: `${m[1]}-${m[2]}-${m[3]}T${m[4]}:${m[5]}:${m[6]}Z`, by: m[7]!, map: m[8]!, what: `${m[10]} ${m[11]}`.slice(0, 120) });
  }
  return rows;
}

// ---------- side effects ----------

const root = primaryCheckoutRoot(resolve(import.meta.dir, ".."));
const stateDir = process.env.OPENARK_RELOAD_STATE_DIR ? resolve(process.env.OPENARK_RELOAD_STATE_DIR) : join(root, "target");
const files = {
  lock: join(stateDir, "reload.lock"),
  again: join(stateDir, "reload-again"),
  state: join(stateDir, "reload-state.json"),
  events: join(stateDir, "reload-events.jsonl"),
  watchLock: join(stateDir, "reload-watch.lock"),
  queue: join(stateDir, "reload-queue.json"),
  logs: join(stateDir, "reload"),
  tree: join(root, "target", "reload-tree"),
};
const bun = process.execPath;
const t0 = performance.now();
const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(6)}s] ${s}`);

function readState(): ReloadState {
  try {
    return JSON.parse(readFileSync(files.state, "utf8")) as ReloadState;
  } catch {
    return {};
  }
}
function writeState(s: ReloadState) {
  mkdirSync(stateDir, { recursive: true });
  writeFileSync(files.state, `${JSON.stringify(s, null, 2)}\n`);
}
export function readEvents(file = files.events): ReloadEvent[] {
  if (!existsSync(file)) return [];
  return readFileSync(file, "utf8").split(/\r?\n/).flatMap((l) => {
    if (!l.trim()) return [];
    try {
      return [JSON.parse(l) as ReloadEvent];
    } catch {
      return [];
    }
  });
}
function record(e: ReloadEvent) {
  mkdirSync(stateDir, { recursive: true });
  appendFileSync(files.events, `${JSON.stringify(e)}\n`);
}

function git(args: string[], cwd = root): string {
  const p = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
  if (p.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${p.stderr.toString().trim()}`);
  return p.stdout.toString().trim();
}

function commitsIn(from: string, to: string): Commit[] {
  const raw = git(["log", "--reverse", "--format=%H%x00%s%x00%B%x01", `${from}..${to}`]);
  return raw.split("\x01").map((s) => s.trim()).filter(Boolean).map((s) => {
    const [sha, subject, body] = s.split("\x00") as [string, string, string];
    const files = git(["show", "--name-only", "--format=", sha]).split(/\r?\n/).filter(Boolean);
    return { sha, subject, body: body ?? "", files };
  });
}

function tinyWin64(): string {
  let dir: string | undefined;
  try {
    dir = JSON.parse(readFileSync(join(process.env.LOCALAPPDATA ?? "", "OpenARK", "tiny-folder.json"), "utf8")) as string;
  } catch {}
  dir ??= "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK (Stream)";
  return join(dir, "ShooterGame", "Binaries", "Win64");
}

/** When origin/main last moved: door lands by rebasing onto trunk and fast-forwarding, so the tip's committer time is its landing. */
function lastLandMs(): number | null {
  try {
    git(["fetch", "-q", "origin", "main"]);
    return Number(git(["log", "-1", "--format=%ct", "origin/main"])) * 1000 || null;
  } catch {
    return null;
  }
}

/** Starts `cmd` in the background with its output in `log`; it outlives this process. */

/**
 * Resolves on the first change to any of `paths` (fs.watch) or at `ms`, whichever comes first. The deadline is itself
 * the event when one is known (the end of a quiet window, the next remote log read).
 */
function changeOrDeadline(paths: string[], ms: number): Promise<void> {
  return new Promise((done) => {
    const ws: FSWatcher[] = [];
    const finish = () => {
      clearTimeout(timer);
      for (const w of ws) w.close();
      done();
    };
    const timer = setTimeout(finish, Math.max(0, ms));
    for (const p of paths) {
      try {
        if (existsSync(p)) ws.push(watch(p, finish));
      } catch {}
    }
  });
}

async function waitForQuiet(quietS: number, dryRun: boolean) {
  const start = Date.now();
  let said = "";
  for (;;) {
    const lastEnd = lastLandMs();
    const why = batchWait(lastEnd, Date.now(), quietS);
    if (!why || dryRun) return;
    if (Date.now() - start > 30 * 60_000) {
      say(`batch: still waiting after 30 min (${why}); reloading what is on origin/main now`);
      return;
    }
    if (why !== said) say(`batch: ${why}`);
    said = why;
    // A quiet window ends at its deadline; a newer landing moves it (read again then).
    await changeOrDeadline([stateDir], Math.min(60_000, lastEnd === null ? 60_000 : lastEnd + quietS * 1000 - Date.now() + 50));
  }
}

/** A clean detached checkout of `sha` that only ever holds landed code (cargo keeps its target/ between runs). */
function prepareTree(sha: string) {
  if (!existsSync(join(files.tree, ".git"))) {
    git(["worktree", "add", "-q", "--detach", files.tree, sha]);
    const p = Bun.spawnSync([bun, "tools/openark.ts", "setup-worktree"], { cwd: files.tree, stdout: "pipe", stderr: "pipe" });
    if (p.exitCode !== 0) say(`  setup-worktree: ${(p.stdout.toString() + p.stderr.toString()).trim().split("\n").slice(-3).join(" | ")}`);
  } else {
    git(["reset", "-q", "--hard"], files.tree);
    git(["clean", "-qfd", "-e", "target/"], files.tree);
    git(["checkout", "-q", "--detach", sha], files.tree);
  }
  // Share the primary checkout's release build cache (deps, fingerprints): a cold payload build in a fresh tree took
  // ~22 min on Jon's PC while he played. Only target/release is linked (target/ holds this tree itself).
  const rel = join(files.tree, "target", "release");
  if (!existsSync(rel)) {
    mkdirSync(join(files.tree, "target"), { recursive: true });
    const p = Bun.spawnSync(["cmd", "/c", "mklink", "/J", rel, join(root, "target", "release")], { stdout: "pipe", stderr: "pipe" });
    if (p.exitCode !== 0) say(`  could not link the release build cache: ${(p.stdout.toString() + p.stderr.toString()).trim()}`);
  }
  // Without linked node_modules bun auto-installs on import, which stalled dev.ts for ~6 min in a fresh tree (Dec 21).
  for (const dir of [files.tree, join(files.tree, "ark-render")]) {
    const p = Bun.spawnSync([bun, "install", "--frozen-lockfile"], { cwd: dir, stdout: "pipe", stderr: "pipe", timeout: 300_000 });
    if (p.exitCode !== 0) throw new Error(`bun install in ${dir}: ${(p.stdout.toString() + p.stderr.toString()).trim().slice(-300)}`);
  }
}

function serverPlayers(): PlayerLine[] | string {
  const p = Bun.spawnSync([bun, "tools/openark.ts", "server", "players"], { cwd: root, stdout: "pipe", stderr: "pipe", timeout: 90_000 });
  if (p.exitCode !== 0) return `openark server players failed: ${(p.stdout.toString() + p.stderr.toString()).trim().slice(-200)}`;
  return parsePlayers(p.stdout.toString());
}

type Row = import("../ark-render/tools/vps/live.ts").LiveRow;

async function runDev(sha: string, run: string, legs: { client: boolean; server: boolean }, dryRun: boolean, onClientLive: () => void): Promise<{ rows: Row[]; log: string; code: number }> {
  mkdirSync(files.logs, { recursive: true });
  const log = join(files.logs, `${run}.dev.log`);
  const rowsFile = join(files.logs, `${run}.rows.json`);
  const args = [bun, "tools/dev.ts", ...(legs.client ? [] : ["--no-client"]), ...(legs.server ? ["--server", "all"] : []), ...(dryRun ? ["--dry-run"] : [])];
  say(`reload: ${args.slice(1).join(" ")} in ${files.tree} (output ${log})`);
  const p = Bun.spawn(args, {
    cwd: files.tree,
    stdout: "pipe",
    stderr: "pipe",
    env: { ...process.env, OPENARK_RELOAD_RUN: run, OPENARK_RELOAD_NOTE: pipelineNote(sha), OPENARK_DEV_ROWS: rowsFile },
  });
  const out: string[] = [];
  const pump = async (s: ReadableStream<Uint8Array>) => {
    const dec = new TextDecoder();
    for await (const chunk of s) {
      const t = dec.decode(chunk);
      out.push(t);
      appendFileSync(log, t);
      for (const l of t.split(/\r?\n/)) {
        if (/LIVE:|FAILED|failed|restart-needed|pending|live in gen|saved world/.test(l)) say(`  ${l.trim()}`);
        // dev.ts says LIVE the moment the swap is done; it then settles 15 s. The card shouldn't wait for that.
        if (/^\[\s*[\d.]+s\]\s+LIVE: /.test(l)) onClientLive();
      }
    }
  };
  await Promise.all([pump(p.stdout), pump(p.stderr)]);
  const code = await p.exited;
  let rows: Row[] = [];
  try {
    rows = JSON.parse(readFileSync(rowsFile, "utf8")) as Row[];
  } catch {}
  return { rows, log, code };
}

function writeNotice(win64: string, n: Notice) {
  const dir = join(win64, "ark-payload");
  if (!existsSync(dir)) return;
  const tmp = join(dir, "reload-notice.json.tmp");
  writeFileSync(tmp, `${JSON.stringify(n)}\n`);
  // rename over: the payload's watcher never sees a half-written notice
  renameSync(tmp, join(dir, "reload-notice.json"));
}

function ensureWatcher() {
  const held = readLock(files.watchLock);
  if (held && pidAlive(held.pid)) return `watcher already running (pid ${held.pid})`;
  // Outside the caller's job object: a plain detached child died with the agent shell that ran the reload (Dec 21: the
  // watcher started after Jon's first reload was gone at once, with an empty log). It writes its own log (--log),
  // since the persistent start cannot redirect output.
  const log = join(files.logs, "watch.log");
  mkdirSync(files.logs, { recursive: true });
  spawnPersistent(bun, [join(root, "tools", "reload.ts"), "watch", "--log", log], root);
  return `watcher started (log ${log})`;
}

async function reloadOnce(opts: { since?: string; quietS: number; dryRun: boolean; at?: string }): Promise<boolean> {
  const run = new Date().toISOString().replace(/[:.]/g, "-");
  if (!opts.at) await waitForQuiet(opts.quietS, opts.dryRun);
  git(["fetch", "-q", "origin", "main"]);
  const target = opts.at ?? git(["rev-parse", "origin/main"]);
  const st = readState();
  const from = startPoints(opts.since, st);
  const base = (side: Side) => from[side];
  const fromClient = base("client");
  const fromServer = base("server");
  if (!fromClient && !fromServer) {
    throw new Error("first run: pass --since <sha> (the last commit already in Jon's game and maps); later runs continue from target/reload-state.json");
  }
  const range = (side: Side) => {
    const f = base(side);
    if (!f) return [] as Commit[];
    try {
      return commitsIn(f, target).filter((c) => sidesOf(c.files).includes(side));
    } catch (e) {
      throw new Error(`cannot list ${f.slice(0, 10)}..${target.slice(0, 10)}: ${(e as Error).message}`);
    }
  };
  const clientCommits = range("client");
  const serverCommits = range("server");
  say(`reload ${run}: ${opts.at ? "pinned" : "origin/main"} ${target.slice(0, 10)}; client ${clientCommits.length} commit(s) since ${fromClient?.slice(0, 10) ?? "-"}, server ${serverCommits.length} since ${fromServer?.slice(0, 10) ?? "-"}`);
  const bySha = new Map([...clientCommits, ...serverCommits].map((c) => [c.sha, c]));
  for (const c of bySha.values()) say(`  ${c.sha.slice(0, 10)} [${sidesOf(c.files).join("+")}] ${c.subject}`);
  const now = () => new Date().toISOString();
  if (!clientCommits.length && !serverCommits.length) {
    if (!opts.dryRun) writeState({ ...st, cutover: st.cutover ?? now(), client: { sha: target, at: now() }, server: { sha: target, at: now() } });
    say("nothing that runs in the game or on a map changed: nothing to reload");
    return false;
  }

  const win64 = tinyWin64();
  const players = serverCommits.length ? serverPlayers() : [];
  const plan = planLegs(clientCommits.length, serverCommits.length, players, win64);
  if (typeof players === "string") say(`(who is online: ${players})`);
  else if (players.length) say(`online now: ${players.map((p) => `${p.name} (${p.map})`).join(", ")}`);
  if (plan.held) {
    say(`server leg held: ${plan.held}`);
    for (const c of serverCommits) if (!opts.dryRun) record({ event: "deferred", run, sha: c.sha, side: "server", at: now(), why: plan.held });
  }
  const legs = { client: plan.client, server: plan.server };
  if (!legs.client && !legs.server) return false;

  // The Windows client compile of this exact client tree, before anything touches the game. A dry run only looks.
  const gate = clientCompileGate(legs.client, legs.client ? ensureClientCompile(target, { compile: !opts.dryRun, say }) : null);
  say(gate.line);
  if (!gate.go) {
    if (opts.dryRun) return false;
    for (const c of clientCommits) record({ event: "refused", run, sha: c.sha, side: "client", at: now(), why: gate.line.slice(0, 400) });
    throw new Error(gate.line);
  }

  prepareTree(target);
  if (!opts.dryRun) {
    const pending = [...new Map([...clientCommits, ...(legs.server ? serverCommits : [])].map((c) => [c.sha, c])).values()];
    writeNotice(win64, notice(run, now(), pending, { client: legs.client ? "waiting" : undefined, server: legs.server ? "waiting" : undefined }));
  }
  const changed = [...new Map([...clientCommits, ...(legs.server ? serverCommits : [])].map((c) => [c.sha, c])).values()];
  const dev = await runDev(target, run, legs, opts.dryRun, () => {
    if (!opts.dryRun) writeNotice(win64, notice(run, now(), changed, { client: "live", server: legs.server ? "waiting" : undefined }));
  });
  const sideState = (side: Side): { ok: boolean; why: string } | undefined => {
    const rows = dev.rows.filter((r) => r.target.startsWith(side));
    if (!legs[side]) return undefined;
    if (!rows.length) return { ok: false, why: `no ${side} result (dev exit ${dev.code}, ${dev.log})` };
    const bad = rows.filter((r) => !rowLands(r));
    return bad.length ? { ok: false, why: bad.map((r) => `${r.target} ${r.state}: ${r.reason}`).join("; ").slice(0, 400) } : { ok: true, why: rows.map((r) => `${r.target}: ${r.reason}`).join("; ").slice(0, 400) };
  };
  const client = sideState("client");
  const server = sideState("server");
  if (opts.dryRun) {
    for (const r of dev.rows) say(`  dry run: ${r.target} ${r.state}: ${r.reason}`);
    return false;
  }
  const at = now();
  for (const [side, res, list] of [["client", client, clientCommits], ["server", server, serverCommits]] as const) {
    if (!res) continue;
    for (const c of list) {
      const signals = useSignals(c.body).filter((s) => s.side === side);
      record({ event: res.ok ? "live" : "failed", run, sha: c.sha, subject: c.subject.slice(0, 160), side, at, ...(res.ok ? {} : { why: res.why }), ...(signals.length ? { signals } : {}) });
    }
    say(`${side}: ${res.ok ? "LIVE" : "FAILED"} (${res.why})`);
  }
  const shown = notice(run, at, changed, {
    client: client ? (client.ok ? "live" : "failed") : undefined,
    server: server ? (server.ok ? "live" : "failed") : undefined,
  });
  writeNotice(win64, shown);
  say(`card on Jon's HUD: ${shown.items.map((i) => `[${i.side}] ${i.what} (${i.state})`).join(" | ")}${shown.more ? ` | +${shown.more} more` : ""}`);
  // A side moves on when it went live or had nothing to reload; a failed or deferred side is retried next run.
  const next: ReloadState = { ...readState(), cutover: st.cutover ?? at };
  if (client?.ok || !clientCommits.length) next.client = { sha: target, at };
  if (server?.ok || !serverCommits.length) next.server = { sha: target, at };
  writeState(next);
  say(ensureWatcher());
  return true;
}

// ---------- watch ----------

function readFrom(path: string, from: number, maxBytes = 4 << 20): { text: string; end: number } {
  if (!existsSync(path)) return { text: "", end: 0 };
  const size = statSync(path).size;
  const start = from > size ? 0 : from; // the log was rotated (game restarted)
  const len = Math.min(size - start, maxBytes);
  if (len <= 0) return { text: "", end: size };
  const buf = Buffer.alloc(len);
  const fd = openSync(path, "r");
  try {
    readSync(fd, buf, 0, len, start);
  } finally {
    closeSync(fd);
  }
  return { text: buf.toString("utf8"), end: start + len };
}

async function watchUse() {
  const lock = takeLock(files.watchLock, { pid: process.pid, run: "watch", at: new Date().toISOString() });
  if (!lock.ok) {
    console.log(`reload watch: ${lock.why}`);
    return;
  }
  process.on("exit", () => releaseLock(files.watchLock));
  const win64 = tinyWin64();
  const clientLog = join(win64, "ark-render.log");
  let off = existsSync(clientLog) ? statSync(clientLog).size : 0;
  const seenServer = new Set<string>();
  const errorsSaid = new Set<string>();
  let lastServerPoll = 0;
  let idleSince = Date.now();
  const started = Date.now();
  const shot = new Set<string>();
  const payloadDir = join(win64, "ark-payload");
  const readOr = (f: string) => (existsSync(f) ? readFileSync(f, "utf8") : null);
  say(`reload watch: following ${clientLog} and the server logs for real use and errors`);
  for (;;) {
    const events = readEvents();
    const pending = pendingUse(events, Date.now(), 24 * 3600_000);
    const recentLive = events.filter((e) => (e.event === "live") && Date.now() - Date.parse(e.at) < 3600_000) as Extract<ReloadEvent, { subject: string }>[];
    const staged = Date.now() - started < 24 * 3600_000 ? cardWaiting(readOr(join(payloadDir, "reload-notice.json")), readOr(join(payloadDir, "reload-notice.seen"))) : null;
    if (!pending.length && !recentLive.length && !staged) {
      if (Date.now() - idleSince > 30 * 60_000) return say("reload watch: nothing pending for 30 min; exiting");
    } else idleSince = Date.now();
    const run = recentLive.at(-1)?.run ?? "watch";

    const { text, end } = readFrom(clientLog, off);
    off = end;
    const clientLines = text.split(/\r?\n/).filter(Boolean);
    for (const id of clientLines.map(cardShown).filter((x): x is string => !!x)) {
      if (shot.has(id)) continue;
      shot.add(id);
      void captureCard(id);
    }
    for (const p of pending.filter((x) => x.side === "client")) {
      const hit = clientLines.find((l) => p.re.test(l));
      if (hit) {
        record({ event: "used", run, sha: p.sha, side: "client", at: new Date().toISOString(), line: hit.slice(0, 300) });
        say(`USED in game: ${p.sha.slice(0, 10)} (client): ${hit.slice(0, 160)}`);
      }
    }
    const liveClient = recentLive.filter((e) => e.side === "client");
    for (const l of clientLines.filter((x) => CLIENT_ERROR.test(x)).slice(0, 3)) {
      if (!liveClient.length || errorsSaid.has(l)) continue;
      errorsSaid.add(l);
      record({ event: "error", run, side: "client", at: new Date().toISOString(), line: l.slice(0, 300), shas: [...new Set(liveClient.map((e) => e.sha))] });
      say(`ERROR after reload (client): ${l.slice(0, 200)}`);
    }

    const serverPending = pending.filter((x) => x.side === "server");
    const liveServer = recentLive.filter((e) => e.side === "server");
    if ((serverPending.length || liveServer.length) && Date.now() - lastServerPoll > 30_000) {
      lastServerPoll = Date.now();
      const p = Bun.spawnSync([bun, "tools/openark.ts", "server", "logs", "--lines", "400"], { cwd: root, stdout: "pipe", stderr: "pipe", timeout: 90_000 });
      const lines = p.stdout.toString().split(/\r?\n/).filter((l) => l.trim() && !seenServer.has(l));
      const first = seenServer.size === 0;
      for (const l of lines) seenServer.add(l);
      // The first poll only sets the baseline: lines from before the reload are not use.
      if (!first) {
        for (const sp of serverPending) {
          const hit = lines.find((l) => sp.re.test(l));
          if (hit) {
            record({ event: "used", run, sha: sp.sha, side: "server", at: new Date().toISOString(), line: hit.slice(0, 300) });
            say(`USED in game: ${sp.sha.slice(0, 10)} (server): ${hit.slice(0, 160)}`);
          }
        }
        for (const l of lines.filter((x) => SERVER_ERROR.test(x)).slice(0, 3)) {
          if (!liveServer.length || errorsSaid.has(l)) continue;
          errorsSaid.add(l);
          record({ event: "error", run, side: "server", at: new Date().toISOString(), line: l.slice(0, 300), shas: [...new Set(liveServer.map((e) => e.sha))] });
          say(`ERROR after reload (server): ${l.slice(0, 200)}`);
        }
      }
    }
    // New game log lines or a new reload event wake this at once; otherwise the next map-log read is the deadline.
    await changeOrDeadline([clientLog, files.events], Math.max(1000, 30_000 - (Date.now() - lastServerPoll)));
  }
}

/** The card on screen in the real game: two grabs of the game window by OpenARK itself (no input), while it is up. */
async function captureCard(id: string) {
  const exe = ["target/fast/ark-patcher.exe", "target/release/ark-patcher.exe"].map((r) => join(root, r)).find((p) => existsSync(p));
  if (!exe) return say(`card ${id} is showing in game, but no ark-patcher.exe under target/ to capture it`);
  const safe = id.replace(/[^\w.-]/g, "-");
  for (const [n, waitMs] of [[1, 2_000], [2, 4_000]] as const) {
    await Bun.sleep(waitMs);
    const out = join(files.logs, `card-${safe}-${n}.png`);
    const p = Bun.spawnSync([exe, "game", "screenshot", out, "--timeout", "20"], { cwd: root, stdout: "pipe", stderr: "pipe", timeout: 40_000 });
    say(existsSync(out) ? `CARD in game: ${out}` : `card ${id}: screenshot ${n} failed: ${(p.stdout.toString() + p.stderr.toString()).trim().slice(0, 200)}`);
  }
}

// ---------- status / audit ----------

function status(shas: string[], json: boolean) {
  const events = readEvents();
  const list = shas.length ? shas : [...new Set(events.filter((e) => "sha" in e).map((e) => (e as { sha: string }).sha))].slice(-15);
  const out = list.map((s) => {
    const full = (() => {
      try {
        return git(["rev-parse", s]);
      } catch {
        return s;
      }
    })();
    const subject = (events.find((e) => "sha" in e && e.sha === full && "subject" in e) as { subject?: string } | undefined)?.subject ?? "";
    return { sha: full, subject, ...commitStatus(events, full) };
  });
  if (json) return console.log(JSON.stringify(out, null, 2));
  if (!out.length) console.log(`no reloads recorded yet (${files.events}); run openark reload after landing to put what landed into the game`);
  for (const c of out) {
    console.log(`${c.sha.slice(0, 10)} ${c.subject}`);
    if (!c.reloads.length) console.log("    not reloaded yet (lands -> openark reload puts it in Jon's game)");
    else if (c.reloads.every((r) => r.event === "queued")) console.log("    landed and waiting; openark reload (Jon's call) puts it in the game");
    for (const r of c.reloads) console.log(`    ${r.side.padEnd(6)} ${r.event.padEnd(8)} ${r.at}${"why" in r ? `  ${r.why}` : ""}`);
    for (const u of c.used) console.log(`    ${u.side.padEnd(6)} USED     ${u.at}  ${u.line.slice(0, 140)}`);
    for (const e of c.errors) console.log(`    ${e.side.padEnd(6)} ERROR    ${e.at}  ${e.line.slice(0, 140)}`);
    const st = c.reloads.at(-1);
    if (st?.event === "live" && !c.used.length) console.log("    not seen used in play yet" + (events.some((e) => e.event === "live" && e.sha === c.sha && e.signals?.length) ? " (watching)" : " (no `In-game:` trailer, so only errors are watched)"));
  }
}

function audit(json: boolean): number {
  const st = readState();
  if (!st.cutover) {
    console.log("reload audit: no pipeline reload has run yet (no cutover); nothing to audit");
    return 0;
  }
  const cutoverMs = Date.parse(st.cutover);
  const pdir = join(tinyWin64(), "ark-payload");
  const manifests = existsSync(pdir)
    ? readdirSync(pdir).filter((f) => /^payload-v\d+\.manifest\.json$/.test(f)).flatMap((f) => {
        try {
          const note = String((JSON.parse(readFileSync(join(pdir, f), "utf8")) as { note?: string }).note ?? "");
          return [{ file: join(pdir, f), note, mtimeMs: statSync(join(pdir, f)).mtimeMs }];
        } catch {
          return [];
        }
      })
    : [];
  const g = Bun.spawnSync([bun, "tools/openark.ts", "server", "gate", "log", "60"], { cwd: root, stdout: "pipe", stderr: "pipe", timeout: 90_000 });
  const promotes = g.exitCode === 0 ? parseGateLog(g.stdout.toString()) : [];
  const v = auditViolations({ cutoverMs, manifests, promotes });
  if (json) console.log(JSON.stringify({ cutover: st.cutover, violations: v, serverChecked: g.exitCode === 0 }));
  else {
    console.log(`reload audit since ${st.cutover}: ${v.length ? `${v.length} reload(s) outside the pipeline` : "every reload into Jon's game and the maps came from openark reload"}${g.exitCode === 0 ? "" : " (server gate log unreadable: client only)"}`);
    for (const x of v) console.log(`  ${x}`);
  }
  return v.length ? 1 : 0;
}

// ---------- queue ----------

/**
 * Record each landed commit that runs in the game or on a map as `queued`, so the next `openark reload`
 * (run when Jon asks) ships it and `openark reload status` shows it waiting. Only git and the event log: it never looks at
 * the game or the maps, never reloads anything, and exits 0 with nothing to queue.
 */
function queue(): string {
  git(["fetch", "-q", "origin", "main"]);
  const target = git(["rev-parse", "origin/main"]);
  const st = readState();
  let mark: string | undefined;
  try {
    mark = (JSON.parse(readFileSync(files.queue, "utf8")) as { sha?: string }).sha;
  } catch {}
  // A sha a history rewrite dropped is not a start (git log would fail).
  const onTrunk = (sha: string) => Bun.spawnSync(["git", "merge-base", "--is-ancestor", sha, target], { cwd: root, stdout: "ignore", stderr: "ignore" }).exitCode === 0;
  const events = readEvents();
  const ranges: string[] = [];
  const items = (["client", "server"] as const).flatMap((side) => {
    const from = queueFrom(side, mark, st, onTrunk) ?? `${target}^`;
    if (git(["rev-parse", from]) === target) return [];
    ranges.push(`${side} ${from.slice(0, 10)}..${target.slice(0, 10)}`);
    return queueItems(commitsIn(from, target), events).filter((i) => i.side === side);
  });
  const run = `queue-${new Date().toISOString().replace(/[:.]/g, "-")}`;
  const at = new Date().toISOString();
  for (const i of items) record({ event: "queued", run, ...i, at });
  mkdirSync(stateDir, { recursive: true });
  writeFileSync(files.queue, `${JSON.stringify({ sha: target, at }, null, 2)}\n`);
  const n = (side: Side) => items.filter((i) => i.side === side).length;
  const where = ranges.join(", ") || `nothing landed past ${target.slice(0, 10)}`;
  return (
    items.length
      ? `reload queued: ${n("client")} game and ${n("server")} map commit(s) (${where}). Nothing reloads until Jon asks: openark reload --plan shows what it ships, openark reload ships it`
      : `reload queue: nothing new that runs in the game or on a map (${where})`
  );
}

// ---------- plan ----------

/** Offline preview: git only (no lock, no tree, no game folder, no box). */
function plan(since?: string) {
  git(["fetch", "-q", "origin", "main"]);
  const target = git(["rev-parse", "origin/main"]);
  const from = startPoints(since, readState());
  if (!from.client && !from.server) throw new Error("no reload has run yet: pass --since <sha> (the last commit already in Jon's game and maps)");
  const list = (side: Side) => (from[side] ? commitsIn(from[side]!, target).filter((c) => sidesOf(c.files).includes(side)) : []);
  const client = list("client");
  for (const l of planLines(from, target, client, list("server"))) console.log(l);
  if (client.length) {
    // This PC's proofs only (offline): `openark client-compile verify` also asks the runners.
    const p = readProof(clientCompileKey(target));
    console.log(p ? `client compile: proven at ${p.sha.slice(0, 10)} on ${p.host} (${p.at})` : "client compile: no proof on this PC yet; the reload compiles it on a door runner first and refuses to run if that fails");
  }
}

// ---------- main ----------

async function main() {
  const args = process.argv.slice(2);
  const opt = (f: string) => (args.indexOf(f) >= 0 ? args[args.indexOf(f) + 1] : undefined);
  const json = args.includes("--json");
  if (args.includes("-h") || args.includes("--help")) {
    console.log("usage: openark reload [--at <sha>] [--since <sha>] [--quiet-s <s>] [--dry-run] | --plan [--since <sha>] | queue | status [<sha>...] [--json] | swaps [--json] [--html <out.html>] | watch | audit [--json]");
    return;
  }
  if (args[0] === "status") {
    queue(); // what landed since the last look shows as waiting
    return status(args.slice(1).filter((a) => !a.startsWith("--")), json);
  }
  if (args[0] === "swaps") {
    const { swapsCli } = await import("./swap-readout.ts");
    process.exit(await swapsCli(args.slice(1)));
  }
  if (args[0] === "audit") process.exit(audit(json));
  if (args[0] === "watch") {
    const log = opt("--log");
    if (log) {
      const to = (...a: unknown[]) => appendFileSync(log, `${a.map(String).join(" ")}\n`);
      console.log = to;
      console.error = to;
    }
    return watchUse();
  }
  if (args[0] === "queue") {
    if (args.length > 1) throw new Error(`reload queue takes no options (got ${args.slice(1).join(" ")}): it queues what landed since its last run, else since the last reload`);
    return console.log(queue());
  }
  if (args.includes("--plan")) return plan(opt("--since"));
  const unknown = unknownCommand(args);
  if (unknown) throw new Error(unknown);

  const dryRun = args.includes("--dry-run");
  const quietS = Number(opt("--quiet-s") ?? 60);
  const lock = takeLock(files.lock, { pid: process.pid, run: "reload", at: new Date().toISOString() });
  if (!lock.ok) {
    // One reload at a time: the running one goes again when it ends and sees this marker.
    writeFileSync(files.again, new Date().toISOString());
    console.log(`openark reload: one is running (${lock.why.replace(/another openark land/, "another reload")}); it takes what landed after it when it ends`);
    return;
  }
  process.on("exit", () => releaseLock(files.lock));
  let since = opt("--since");
  let at: string | undefined;
  if (args.includes("--at")) {
    git(["fetch", "-q", "origin", "main"]);
    const want = opt("--at") ?? "";
    let resolved: string | null = null;
    try {
      resolved = want && !want.startsWith("--") ? git(["rev-parse", "--verify", `${want}^{commit}`]) : null;
    } catch {}
    const landed = !!resolved && Bun.spawnSync(["git", "merge-base", "--is-ancestor", resolved, "origin/main"], { cwd: root }).exitCode === 0;
    const why = pinProblem(want, resolved, landed);
    if (why) throw new Error(why);
    at = resolved!;
    await reloadOnce({ since, quietS, dryRun, at });
    return;
  }
  for (let round = 0; round < 5; round++) {
    rmSync(files.again, { force: true });
    git(["fetch", "-q", "origin", "main"]);
    const before = git(["rev-parse", "origin/main"]);
    await reloadOnce({ since, quietS, dryRun });
    since = undefined;
    if (dryRun) return;
    git(["fetch", "-q", "origin", "main"]);
    if (git(["rev-parse", "origin/main"]) === before && !existsSync(files.again)) return;
    say("more landed during this reload: reloading again");
  }
}

if (import.meta.main) {
  try {
    await main();
  } catch (e) {
    console.error(`openark reload: ${(e as Error).message}`);
    process.exit(1);
  }
}

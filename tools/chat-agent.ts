#!/usr/bin/env bun
// openark chat: Jon's in-game chat as a control line for his own server, powered by Gemini Helium on Vertex AI.
//
//   openark chat watch [--maps <m1,m2>] [--interval-ms <n>] [--dry-run]   the loop (foreground; leave it running)
//   openark chat ask "<text>" --map <map> [--dry-run]                     one request through the same path, no chat
//   openark chat undo [--map <map>]                                       revert the last applied change on a map
//   openark chat log [--lines <n>]                                        the ledger (target/chat-agent/ledger.jsonl)
//
// In game, Jon types a global chat line starting with `ai` (`ai resources aren't spawning near my base`).
// Chat comes in through livemods' `chat_requests` tap (it copies `ai ...` lines with the sender's Steam64 into
// the map's chat-requests.jsonl; RCON `GetChat` is not used because the panel's `@bob` watcher drains that one
// shared buffer), read here through `openark vps sh`. The reply goes back with RCON `ServerChatTo "<steam id>"`
// over the panel's HTTPS API (server-mcp.ts).
//
// Two kinds of request:
//   settings  Helium picks live settings from the panel catalog (apply_mode "live" only), the change is
//             applied with `settings set --map <map>` (a per-map override; livemods hot-applies it to the
//             running GameMode/WorldSettings/GameState, no restart), and the reply names old -> new + `ai undo`.
//   mod       queued to target/chat-agent/mods.jsonl and built by `openark chat mod-run <id>` in its own
//             worktree off origin/main: Helium (opencode, google-vertex/gemini-helium) writes it, then
//             livemods tests + Linux check, fast-check, hygiene-check; it stops at "ready for in-game reload"
//             (reloads into the game run through the queued reload pipeline after landing). Chat hears each stage.
//
// Safety: only a panel admin's line is read; it applies only while that admin is the only player on that map
// (otherwise it waits, says so in chat and retries); undo is recorded for every change; never touches
// clients (no app-release, no train). Model: Vertex AI OpenAI-compatible endpoint, project GCP_VERTEX_PROJECT
// (default noisemaker-compute), credentials from gcloud application-default credentials on this PC.
import { appendFileSync, existsSync, mkdirSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { type Client, httpClient } from "./server-mcp.ts";

const root = resolve(import.meta.dir, "..");
const STATE_DIR = join(root, "target", "chat-agent");
const LEDGER = join(STATE_DIR, "ledger.jsonl");
const MODS = join(STATE_DIR, "mods.jsonl");
const MODEL = process.env.CHAT_AGENT_MODEL ?? "google/gemini-helium";
const VERTEX_PROJECT = process.env.GCP_VERTEX_PROJECT ?? "noisemaker-compute";
const VERTEX_URL = `https://aiplatform.googleapis.com/v1/projects/${VERTEX_PROJECT}/locations/global/endpoints/openapi/chat/completions`;

// ---------- pure helpers (tests: tools/chat-agent.test.ts) ----------

export interface ChatRequest {
  t: number;
  steam: string;
  text: string;
}

/** New bytes of chat-requests.jsonl -> records (bad or partial lines dropped). */
export function parseRequests(raw: string): ChatRequest[] {
  const out: ChatRequest[] = [];
  for (const line of raw.split("\n")) {
    if (!line.trim()) continue;
    try {
      const j = JSON.parse(line) as ChatRequest;
      if (typeof j.text === "string" && typeof j.steam === "string") out.push(j);
    } catch {}
  }
  return out;
}

/** The request after the `ai` trigger word, or null when the line is ordinary chat. */
export function requestOf(text: string): string | null {
  const m = text.trim().match(/^(?:!|@)?ai\b[\s,:!-]*(.*)$/i);
  if (!m) return null;
  const body = m[1]!.trim();
  return body.length > 0 ? body : null;
}

export interface CatalogItem {
  name: string;
  kind: string;
  default: string;
  apply_mode: string;
  topic?: string;
  file?: string;
  section?: string;
}

export interface Change {
  name: string;
  value: string;
}

export type Plan =
  | { kind: "settings"; changes: Change[]; reply: string }
  | { kind: "mod"; title: string; idea: string; reply: string }
  | { kind: "undo"; reply: string }
  | { kind: "answer"; reply: string }
  | { kind: "refuse"; reply: string };

const isNum = (v: string) => /^-?\d+(\.\d+)?$/.test(v.trim()) && Number.isFinite(Number(v));

/**
 * Checks a model plan against the catalog. Returns the plan or why it is refused (never trusts the model's names).
 * `writtenLive`: lowercase names the map's last live apply actually wrote (its `live-applied.json`); the panel
 * marks more settings "live" than livemods can write into the running game, so only these count as live.
 */
export function validatePlan(plan: unknown, catalog: CatalogItem[], writtenLive?: Set<string>): { ok: true; plan: Plan } | { ok: false; why: string } {
  if (!plan || typeof plan !== "object") return { ok: false, why: "model gave no plan" };
  const p = plan as Record<string, unknown>;
  const reply = typeof p.reply === "string" ? p.reply.slice(0, 300) : "";
  switch (p.kind) {
    case "settings": {
      const raw = Array.isArray(p.changes) ? p.changes : [];
      if (raw.length === 0) return { ok: false, why: "no setting picked" };
      if (raw.length > 4) return { ok: false, why: "more than 4 settings in one request" };
      const changes: Change[] = [];
      for (const c of raw as Array<Record<string, unknown>>) {
        const name = String(c?.name ?? "");
        const value = String(c?.value ?? "").trim();
        const item = catalog.find((i) => i.name.toLowerCase() === name.toLowerCase());
        if (!item) return { ok: false, why: `${name || "(blank)"} is not a server setting` };
        if (item.apply_mode !== "live") return { ok: false, why: `${item.name} needs a restart, not done from chat` };
        if (writtenLive && !writtenLive.has(item.name.toLowerCase())) return { ok: false, why: `${item.name} is not written live by this server (it would need a restart)` };
        if (item.kind === "number" && (!isNum(value) || Number(value) < 0 || Number(value) > 100_000)) {
          return { ok: false, why: `${item.name}=${value} is not a sane number` };
        }
        if (item.kind === "bool" && !/^(true|false)$/i.test(value)) return { ok: false, why: `${item.name}=${value} is not True/False` };
        if (item.kind !== "number" && item.kind !== "bool") return { ok: false, why: `${item.name} is a ${item.kind} setting; chat only changes numbers and switches` };
        changes.push({ name: item.name, value: item.kind === "bool" ? (/^true$/i.test(value) ? "True" : "False") : value });
      }
      return { ok: true, plan: { kind: "settings", changes, reply } };
    }
    case "mod": {
      const idea = typeof p.idea === "string" ? p.idea.trim() : "";
      const title = typeof p.title === "string" ? p.title.trim().slice(0, 60) : "";
      if (!idea || !title) return { ok: false, why: "mod idea without a title or description" };
      return { ok: true, plan: { kind: "mod", title, idea: idea.slice(0, 2000), reply } };
    }
    case "undo":
    case "answer":
    case "refuse":
      return { ok: true, plan: { kind: p.kind, reply } as Plan };
    default:
      return { ok: false, why: `unknown plan kind ${String(p.kind)}` };
  }
}

export interface Player {
  id: string;
  name: string;
}

/** Who may act (by Steam64, never by display name): a panel admin, alone on the map. `wait` names the others. */
export function safetyGate(steam: string, players: Player[], admins: string[]): { ok: true; who: Player } | { ok: false; wait: boolean; why: string } {
  const who = players.find((p) => p.id === steam);
  if (!who) return { ok: false, wait: false, why: `${steam} is not on this map` };
  if (!admins.includes(who.id)) return { ok: false, wait: false, why: `${who.name} is not a server admin` };
  const others = players.filter((p) => p.id !== who.id);
  if (others.length > 0) return { ok: false, wait: true, why: `${others.map((o) => o.name).join(", ")} ${others.length === 1 ? "is" : "are"} online` };
  return { ok: true, who };
}

/** Chat-safe text for `ServerChatTo`: one line, no quotes, bounded. */
export function chatSafe(text: string): string {
  return text.replace(/["\r\n\t]+/g, " ").replace(/\s+/g, " ").trim().slice(0, 240);
}

/** Current value for a setting on a map: the map override, else the cluster value, else the default. */
export function currentValue(setting: { maps?: Record<string, string>; cluster?: string | null; default?: string }, map: string): { value: string; from: "map" | "cluster" | "default" } {
  const m = setting.maps?.[map];
  if (m !== undefined && m !== null) return { value: String(m), from: "map" };
  if (setting.cluster !== undefined && setting.cluster !== null) return { value: String(setting.cluster), from: "cluster" };
  return { value: String(setting.default ?? ""), from: "default" };
}

export function systemPrompt(catalogLines: string, map: string): string {
  return [
    "You run an ARK: Survival Evolved (ASE) server for its owner, who types requests in in-game chat while playing.",
    `The owner is on map ${map}. Decide what the request is and answer with ONE JSON object, no prose:`,
    '- A tweak a server setting can do: {"kind":"settings","changes":[{"name":"<exact setting name from the list>","value":"<new value>"}],"reply":"<one short sentence for chat>"}',
    '- A new feature that needs code (new behaviour, commands, UI): {"kind":"mod","title":"<3-8 words>","idea":"<what to build, concrete, server-side>","reply":"<one short sentence>"}',
    '- Undo/revert the last change: {"kind":"undo","reply":""}',
    '- A question you can answer from the settings: {"kind":"answer","reply":"<short answer>"}',
    '- Anything unsafe, griefing other players, or impossible: {"kind":"refuse","reply":"<why, short>"}',
    "Rules: use only setting names from the list; prefer the smallest change that does what was asked; multipliers are relative to 1.0",
    "(lower radius multiplier = resources respawn closer to things); 'a lot' means a big step (e.g. 1.0 -> 0.1), 'a bit' a small one.",
    "Never set values that wipe or damage the world. Keep reply under 120 characters, plain words, no quotes.",
    "Live settings (name | kind | current value on this map | default | plain name):",
    catalogLines,
  ].join("\n");
}

/** First JSON object in a model reply (tolerates code fences). */
export function extractJson(text: string): unknown {
  const s = text.indexOf("{");
  const e = text.lastIndexOf("}");
  if (s < 0 || e <= s) return null;
  try {
    return JSON.parse(text.slice(s, e + 1));
  } catch {
    return null;
  }
}

// ---------- Vertex (Helium) ----------

let tokenCache: { token: string; until: number } | null = null;

/** OAuth access token from gcloud application-default credentials (refresh-token grant, cached ~50 min). */
async function vertexToken(): Promise<string> {
  if (tokenCache && Date.now() < tokenCache.until) return tokenCache.token;
  const adcPath = process.env.GOOGLE_APPLICATION_CREDENTIALS || join(process.env.APPDATA ?? join(homedir(), ".config"), "gcloud", "application_default_credentials.json");
  if (!existsSync(adcPath)) throw new Error(`no Vertex credentials: run \`gcloud auth application-default login\` (missing ${adcPath})`);
  const adc = JSON.parse(readFileSync(adcPath, "utf8")) as { type: string; client_id: string; client_secret: string; refresh_token: string };
  if (adc.type !== "authorized_user") throw new Error(`Vertex credentials at ${adcPath} are ${adc.type}; only authorized_user ADC is supported here`);
  const res = await fetch("https://oauth2.googleapis.com/token", {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams({ grant_type: "refresh_token", client_id: adc.client_id, client_secret: adc.client_secret, refresh_token: adc.refresh_token }),
  });
  const j = (await res.json()) as { access_token?: string; expires_in?: number; error?: string };
  if (!j.access_token) throw new Error(`Vertex token refresh failed: ${j.error ?? res.status}`);
  tokenCache = { token: j.access_token, until: Date.now() + Math.max(60, (j.expires_in ?? 3600) - 600) * 1000 };
  return j.access_token;
}

async function helium(system: string, user: string): Promise<{ text: string; ms: number }> {
  const t0 = Date.now();
  const res = await fetch(VERTEX_URL, {
    method: "POST",
    headers: { Authorization: `Bearer ${await vertexToken()}`, "Content-Type": "application/json" },
    body: JSON.stringify({
      model: MODEL,
      reasoning_effort: "low",
      max_tokens: 2000,
      messages: [
        { role: "system", content: system },
        { role: "user", content: user },
      ],
    }),
    signal: AbortSignal.timeout(45_000),
  });
  const body = await res.text();
  if (!res.ok) throw new Error(`Vertex ${MODEL} HTTP ${res.status}: ${body.slice(0, 300)}`);
  const j = JSON.parse(body) as { choices?: Array<{ message?: { content?: string } }> };
  return { text: j.choices?.[0]?.message?.content ?? "", ms: Date.now() - t0 };
}

// ---------- server (panel API) ----------

interface MapPlayers {
  map: string;
  title: string;
  players: Player[];
}

async function players(c: Client): Promise<MapPlayers[]> {
  const j = (await c.call("/api/v1/players", {})) as { maps: Array<{ map: string; title: string; players: Player[] }> };
  return j.maps.map((m) => ({ map: m.map, title: m.title, players: m.players.map((p) => ({ id: p.id, name: p.name })) }));
}

async function rcon(c: Client, map: string, command: string): Promise<string> {
  const j = (await c.call("/api/v1/run", { map, command })) as { replies?: Array<{ reply: string }> };
  return (j.replies ?? []).map((r) => r.reply).join("\n");
}

async function tell(c: Client, map: string, steamId: string, text: string, log: (l: string) => void): Promise<void> {
  const msg = chatSafe(`[AI] ${text}`);
  log(`chat -> ${steamId}: ${msg}`);
  await rcon(c, map, `ServerChatTo "${steamId}" ${msg}`);
}

interface SettingsAll {
  admins: string[];
  catalog: CatalogItem[];
  settings?: Record<string, string>;
  map_settings?: Record<string, Record<string, string>>;
}

async function settingsAll(c: Client): Promise<SettingsAll> {
  return (await c.call("/api/v1/settings/get", {})) as SettingsAll;
}

async function settingOne(c: Client, name: string): Promise<{ maps?: Record<string, string>; cluster?: string | null; default?: string }> {
  return (await c.call("/api/v1/settings/get", { name })) as { maps?: Record<string, string>; cluster?: string | null; default?: string };
}

async function friendlyNames(): Promise<Record<string, string>> {
  try {
    const m = await import("../ark-render/crates/panel/web/src/lib/arkData.ts");
    return m.FRIENDLY_NAMES as Record<string, string>;
  } catch {
    return {};
  }
}

export interface Receipt {
  mtime: number;
  applied: Set<string>;
}

/** The map's `live-applied.json` (livemods' receipt of the last live apply), read on the host. */
export function parseReceipt(text: string): Receipt | null {
  try {
    const j = JSON.parse(text) as { mtime_s?: number; mtime_ns?: number; applied?: string[] };
    return { mtime: (j.mtime_s ?? 0) * 1000 + Math.floor((j.mtime_ns ?? 0) / 1e6), applied: new Set((j.applied ?? []).map((a) => a.toLowerCase())) };
  } catch {
    return null;
  }
}

function receipt(map: string): Receipt | null {
  if (!/^[A-Za-z0-9_]+$/.test(map)) return null;
  const r = Bun.spawnSync(["bun", join(root, "tools", "openark.ts"), "vps", "cmd", "cat", `/srv/ark/maps/${map}/live-applied.json`], { stdout: "pipe", stderr: "pipe", timeout: 30_000 });
  const out = r.stdout.toString();
  const s = out.indexOf("{");
  return s >= 0 ? parseReceipt(out.slice(s)) : null;
}

const receiptCache = new Map<string, { at: number; r: Receipt }>();

function writtenLive(map: string): Set<string> | undefined {
  const hit = receiptCache.get(map);
  if (hit && Date.now() - hit.at < 10 * 60_000) return hit.r.applied;
  const r = receipt(map);
  if (r && r.applied.size > 0) receiptCache.set(map, { at: Date.now(), r });
  return r?.applied;
}

/** Waits (up to `ms`) for a newer receipt than `before` that names every changed setting. */
async function confirmApplied(map: string, before: number, names: string[], ms = 8000): Promise<Receipt | null> {
  const until = Date.now() + ms;
  while (Date.now() < until) {
    const r = receipt(map);
    if (r && r.mtime > before && names.every((n) => r.applied.has(n.toLowerCase()))) return r;
    await Bun.sleep(400); // watch-run: ok — the receipt is a file on the host; no push channel
  }
  return null;
}

// ---------- ledger ----------

interface LedgerRow {
  at: string;
  map: string;
  steamId: string;
  request: string;
  kind: string;
  changes?: Array<{ name: string; from: string; fromScope: string; to: string }>;
  undoOf?: string;
  modId?: string;
  ms?: Record<string, number>;
  verified?: { receiptMtime: string } | null;
  reply: string;
  ok: boolean;
  dryRun?: boolean;
}

function ledgerWrite(row: LedgerRow): void {
  mkdirSync(STATE_DIR, { recursive: true });
  appendFileSync(LEDGER, `${JSON.stringify(row)}\n`);
}

function ledgerRows(): LedgerRow[] {
  if (!existsSync(LEDGER)) return [];
  return readFileSync(LEDGER, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l) as LedgerRow);
}

/** Last applied settings row on a map that has not been undone yet. */
export function lastUndoable(rows: LedgerRow[], map: string): LedgerRow | null {
  const undone = new Set(rows.filter((r) => r.undoOf).map((r) => r.undoOf));
  for (let i = rows.length - 1; i >= 0; i--) {
    const r = rows[i]!;
    if (r.map === map && r.ok && !r.dryRun && r.kind === "settings" && r.changes?.length && !r.undoOf && !undone.has(r.at)) return r;
  }
  return null;
}

// ---------- one request ----------

interface Ctx {
  c: Client;
  dryRun: boolean;
  log: (l: string) => void;
}

async function applyChanges(ctx: Ctx, map: string, changes: Change[]): Promise<Array<{ name: string; from: string; fromScope: string; to: string }>> {
  const done: Array<{ name: string; from: string; fromScope: string; to: string }> = [];
  for (const ch of changes) {
    const before = currentValue(await settingOne(ctx.c, ch.name), map);
    const r = (await ctx.c.call("/api/v1/settings/set", { name: ch.name, value: ch.value, map, dry_run: ctx.dryRun })) as { ok?: boolean; live?: boolean; note?: string; restart_reasons?: string[] };
    if (!r.ok || !r.live) throw new Error(`${ch.name}: ${r.note ?? "not applied live"} ${(r.restart_reasons ?? []).join("; ")}`);
    ctx.log(`set ${ch.name} ${before.value} (${before.from}) -> ${ch.value} on ${map}${ctx.dryRun ? " [dry-run]" : ""}`);
    done.push({ name: ch.name, from: before.value, fromScope: before.from, to: ch.value });
  }
  return done;
}

async function undoLast(ctx: Ctx, map: string, steamId: string, request: string): Promise<string> {
  const last = lastUndoable(ledgerRows(), map);
  if (!last) return "Nothing to undo on this map.";
  for (const ch of last.changes ?? []) {
    // A map override that did not exist before is cleared ("default" removes the override), else the old value goes back.
    const value = ch.fromScope === "map" ? ch.from : "default";
    await ctx.c.call("/api/v1/settings/set", { name: ch.name, value, map, dry_run: ctx.dryRun });
    ctx.log(`undo ${ch.name} -> ${ch.fromScope === "map" ? ch.from : `cleared (back to ${ch.from})`} on ${map}`);
  }
  const reply = `Undone: ${(last.changes ?? []).map((c) => `${c.name} back to ${c.from}`).join(", ")}.`;
  ledgerWrite({ at: new Date().toISOString(), map, steamId, request, kind: "undo", undoOf: last.at, reply, ok: true });
  return reply;
}

/** Handles one chat request end to end and returns the chat reply. */
export async function handle(ctx: Ctx, req: { map: string; steamId: string; text: string; t0?: number }): Promise<string> {
  const t0 = req.t0 ?? Date.now();
  const ms: Record<string, number> = {};
  if (/^(undo|revert|put it back)\b/i.test(req.text)) return undoLast(ctx, req.map, req.steamId, req.text);

  const all = await settingsAll(ctx.c);
  const values = all;
  const names = await friendlyNames();
  const written = writtenLive(req.map);
  const live = all.catalog.filter((i) => i.apply_mode === "live" && (i.kind === "number" || i.kind === "bool") && (!written || written.has(i.name.toLowerCase())));
  const mapVals = values.map_settings?.[req.map] ?? {};
  const keyOf = (i: CatalogItem) => `${i.file}|${i.section}|${i.name}`;
  const lines = live
    .map((i) => {
      const cur = mapVals[keyOf(i)] ?? values.settings?.[keyOf(i)] ?? i.default;
      return `${i.name} | ${i.kind} | ${cur} | ${i.default} | ${names[i.name] ?? ""}`;
    })
    .join("\n");
  ms.context = Date.now() - t0;

  const out = await helium(systemPrompt(lines, req.map), req.text);
  ms.model = out.ms;
  ctx.log(`helium ${out.ms} ms: ${out.text.replace(/\s+/g, " ").slice(0, 300)}`);
  const v = validatePlan(extractJson(out.text), all.catalog, written);
  if (!v.ok) {
    const reply = `Not done: ${v.why}.`;
    ledgerWrite({ at: new Date().toISOString(), map: req.map, steamId: req.steamId, request: req.text, kind: "refuse", ms, reply, ok: false });
    return reply;
  }
  const plan = v.plan;
  if (plan.kind === "undo") return undoLast(ctx, req.map, req.steamId, req.text);
  if (plan.kind === "answer" || plan.kind === "refuse") {
    ledgerWrite({ at: new Date().toISOString(), map: req.map, steamId: req.steamId, request: req.text, kind: plan.kind, ms, reply: plan.reply, ok: plan.kind === "answer" });
    return plan.reply || (plan.kind === "refuse" ? "Not doing that." : "");
  }
  if (plan.kind === "mod") {
    const id = `m${Date.now().toString(36)}`;
    mkdirSync(STATE_DIR, { recursive: true });
    appendFileSync(MODS, `${JSON.stringify({ id, at: new Date().toISOString(), map: req.map, steamId: req.steamId, title: plan.title, idea: plan.idea, request: req.text })}\n`);
    if (!ctx.dryRun) {
      Bun.spawn(["bun", join(root, "tools", "chat-agent.ts"), "mod-run", id], { cwd: root, stdout: "ignore", stderr: "ignore", stdin: "ignore" }).unref();
    }
    const reply = `Mod queued (${id}): ${plan.title}. Building and checking it now; I'll say when it's ready for the in-game reload or why not.`;
    ledgerWrite({ at: new Date().toISOString(), map: req.map, steamId: req.steamId, request: req.text, kind: "mod", modId: id, ms, reply, ok: true });
    return reply;
  }
  const t1 = Date.now();
  const before = ctx.dryRun ? 0 : (receipt(req.map)?.mtime ?? 0);
  const done = await applyChanges(ctx, req.map, plan.changes);
  ms.apply = Date.now() - t1;
  const t2 = Date.now();
  const proof = ctx.dryRun ? null : await confirmApplied(req.map, before, done.map((d) => d.name));
  ms.verify = Date.now() - t2;
  ms.total = Date.now() - t0;
  const what = done.map((d) => `${d.name} ${d.from} -> ${d.to}`).join(", ");
  const status = ctx.dryRun ? "Would change" : proof ? "Changed live (server confirmed)" : "Saved, but the server did not confirm it live yet";
  const reply = `${plan.reply ? `${plan.reply} ` : ""}${status}: ${what}. Type: ai undo`;
  if (proof) ctx.log(`server receipt ${new Date(proof.mtime).toISOString()} names ${done.map((d) => d.name).join(", ")}`);
  ledgerWrite({ at: new Date().toISOString(), map: req.map, steamId: req.steamId, request: req.text, kind: "settings", changes: done, ms, verified: proof ? { receiptMtime: new Date(proof.mtime).toISOString() } : null, reply, ok: true, dryRun: ctx.dryRun });
  return reply;
}

// ---------- mod pipeline ----------

function sh(argv: string[], cwd: string, timeoutMs: number): { code: number; out: string } {
  const r = Bun.spawnSync(argv, { cwd, stdout: "pipe", stderr: "pipe", timeout: timeoutMs });
  return { code: r.exitCode ?? -1, out: `${r.stdout.toString()}\n${r.stderr.toString()}` };
}

const tail = (s: string, n = 6) => s.trim().split("\n").slice(-n).join(" | ").slice(0, 400);

/**
 * Builds one queued mod idea on its own branch: Helium writes it, then the repo's no-game checks. It stops at
 * "ready for in-game reload": hot reloads into the owner's game go through the one queued reload pipeline after
 * landing (HQ rule, 2026-12-21), never from here. `quiet` keeps progress out of in-game chat (offline runs).
 */
async function modRun(id: string, quiet = false): Promise<number> {
  const rows = existsSync(MODS) ? readFileSync(MODS, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
  const job = rows.find((r: { id: string }) => r.id === id) as { id: string; map: string; steamId: string; title: string; idea: string } | undefined;
  if (!job) {
    console.error(`no mod ${id} in ${MODS}`);
    return 2;
  }
  const c = httpClient();
  const logFile = join(STATE_DIR, `mod-${id}.log`);
  const log = (l: string) => {
    appendFileSync(logFile, `${new Date().toISOString()} ${l}\n`);
    console.log(l);
  };
  const say = (t: string) => (quiet ? Promise.resolve(log(`(chat) Mod ${id}: ${t}`)) : tell(c, job.map, job.steamId, `Mod ${id}: ${t}`, log).catch((e) => log(`chat failed: ${e}`)));
  const fail = async (stage: string, why: string) => {
    log(`REFUSED at ${stage}: ${why}`);
    await say(`refused at ${stage}: ${chatSafe(why).slice(0, 150)}`);
    appendFileSync(MODS, `${JSON.stringify({ id, state: "refused", stage, why: why.slice(0, 500), at: new Date().toISOString() })}\n`);
    return 1;
  };
  const wt = join(homedir(), ".t3", "worktrees", "OpenARK", `chatmod-${id}`);
  const branch = `chatmod/${id}`;
  const t0 = Date.now();

  log(`worktree ${wt}`);
  sh(["git", "fetch", "origin", "main"], root, 120_000);
  const add = sh(["git", "worktree", "add", "-b", branch, wt, "origin/main"], root, 120_000);
  if (add.code !== 0) return fail("worktree", tail(add.out));
  sh(["bun", "tools/openark.ts", "setup-worktree"], wt, 600_000);

  await say("writing the code (Helium)...");
  const brief = [
    `Implement this ARK server mod for the owner, as a small server-side feature: ${job.title}.`,
    `What he asked for: ${job.idea}`,
    "Read AGENTS.md first. Put the feature in ark-render/crates/livemods (a new module wired into lib.rs's tick, following an existing module such as wild_levels.rs or stacking/),",
    "server-side only: no client payload, no installer, no new tools/*.ts. Keep raw pointer/offset work inside existing ark_server_abi helpers.",
    "Add a #[cfg(test)] unit test for the pure logic. Then run `bun tools/openark.ts fast-check` and fix every error.",
    "Finish with ONE git commit on the current branch whose message says what the owner will see in game. Do not push. Do not run `openark dev`, `land` or `train`.",
  ].join("\n");
  const code = sh(["opencode", "run", "-m", "google-vertex/gemini-helium", brief], wt, 40 * 60_000);
  log(`opencode exit ${code.code}: ${tail(code.out)}`);
  const ahead = sh(["git", "rev-list", "--count", "origin/main..HEAD"], wt, 30_000).out.trim();
  if (code.code !== 0 || ahead === "0") return fail("code", code.code !== 0 ? tail(code.out) : "Helium made no commit");

  await say("code written, running the repo checks...");
  for (const [stage, argv, ms] of [
    ["livemods tests", ["cargo", "test", "-p", "livemods", "--lib", "--profile", "fast", "--manifest-path", "ark-render/Cargo.toml"], 30 * 60_000],
    ["livemods linux check", ["cargo", "check", "-p", "livemods", "--lib", "--profile", "fast", "--target", "x86_64-unknown-linux-gnu", "--manifest-path", "ark-render/Cargo.toml"], 30 * 60_000],
    ["fast-check", ["bun", "tools/openark.ts", "fast-check"], 30 * 60_000],
    ["hygiene-check", ["bun", "tools/openark.ts", "hygiene-check"], 30 * 60_000],
  ] as Array<[string, string[], number]>) {
    const r = sh(argv, wt, ms);
    log(`${stage} exit ${r.code}: ${tail(r.out)}`);
    if (r.code !== 0) return fail(stage, r.code === -1 && !r.out.trim() ? `timed out after ${ms / 60_000} min (not a check failure; retry: openark chat mod-run ${id})` : tail(r.out, 3));
  }

  const sha = sh(["git", "rev-parse", "HEAD"], wt, 30_000).out.trim();
  const mins = ((Date.now() - t0) / 60_000).toFixed(1);
  appendFileSync(MODS, `${JSON.stringify({ id, state: "ready", branch, sha, at: new Date().toISOString(), minutes: Number(mins) })}\n`);
  log(`READY for in-game reload after ${mins} min: ${branch} ${sha}`);
  await say(`built and passed the checks in ${mins} min. Ready for the in-game reload (${branch}).`);
  return 0;
}

// ---------- the loop ----------

/** Size of the map's request file and the bytes after `offset` (one host round trip). */
function readRequests(map: string, offset: number): { size: number; raw: string } | null {
  if (!/^[A-Za-z0-9_]+$/.test(map)) return null;
  const f = `/srv/ark/maps/${map}/chat-requests.jsonl`;
  const script = `s=$(stat -c %s ${f} 2>/dev/null || echo 0); echo "SIZE $s"; if [ "$s" -gt ${offset} ]; then tail -c +${offset + 1} ${f}; fi`;
  const r = Bun.spawnSync(["bun", join(root, "tools", "openark.ts"), "vps", "sh", "--cmd", script], { stdout: "pipe", stderr: "pipe", timeout: 30_000 });
  const out = r.stdout.toString();
  const m = out.match(/SIZE (\d+)\r?\n/);
  if (!m) return null;
  return { size: Number(m[1]), raw: out.slice((m.index ?? 0) + m[0].length) };
}

async function watchLoop(opts: { maps: string[] | null; intervalMs: number; dryRun: boolean }): Promise<number> {
  const c = httpClient();
  const log = (l: string) => console.log(`${new Date().toISOString().slice(11, 23)} ${l}`);
  const ctx: Ctx = { c, dryRun: opts.dryRun, log };
  let admins = (await settingsAll(c)).admins;
  const offsets = new Map<string, number>();
  const waiting = new Map<string, { map: string; steam: string; text: string; t: number; told: boolean }>();
  log(`watching chat requests (${opts.maps?.join(",") ?? "maps with an admin on"}), every ${opts.intervalMs} ms, model ${MODEL} on Vertex ${VERTEX_PROJECT}${opts.dryRun ? ", DRY RUN" : ""}`);
  let lastAdmins = Date.now();
  for (;;) {
    try {
      if (Date.now() - lastAdmins > 60_000) {
        admins = (await settingsAll(c)).admins;
        lastAdmins = Date.now();
      }
      const ps = await players(c);
      for (const m of ps) {
        if (opts.maps && !opts.maps.includes(m.map)) continue;
        if (!m.players.some((p) => admins.includes(p.id))) continue;
        const off = offsets.get(m.map);
        const got = readRequests(m.map, off ?? Number.MAX_SAFE_INTEGER);
        if (!got) continue;
        if (off === undefined || got.size < off) {
          // First look (skip old requests) or the file started over (read it whole next pass).
          offsets.set(m.map, off === undefined ? got.size : 0);
          continue;
        }
        offsets.set(m.map, got.size);
        const tSeen = Date.now();
        const queued = [...waiting.entries()].filter(([, w]) => w.map === m.map);
        for (const [k] of queued) waiting.delete(k);
        const fresh = parseRequests(got.raw).flatMap((r) => {
          const text = requestOf(r.text);
          return text ? [{ map: m.map, steam: r.steam, text, t: r.t, told: false }] : [];
        });
        for (const r of [...queued.map(([, w]) => w), ...fresh]) {
          const gate = safetyGate(r.steam, m.players, admins);
          if (!gate.ok) {
            log(`${m.map} ${r.steam}: "${r.text}" -> ${gate.wait ? "WAIT" : "DENY"} (${gate.why})`);
            if (gate.wait) {
              if (!r.told) await tell(c, m.map, r.steam, `Waiting: ${gate.why}. I'll apply it when you're alone on this map.`, log);
              waiting.set(`${m.map}|${r.steam}|${r.text}`, { ...r, told: true });
            }
            continue;
          }
          const lag = r.t ? tSeen - r.t : 0;
          log(`${m.map} ${gate.who.name}: "${r.text}" (sent ${r.t ? new Date(r.t).toISOString() : "?"}, seen ${lag} ms later)`);
          try {
            const reply = await handle(ctx, { map: m.map, steamId: gate.who.id, text: r.text, t0: tSeen });
            await tell(c, m.map, gate.who.id, reply, log);
            log(`done: ${Date.now() - tSeen} ms from seen to reply sent, ${r.t ? Date.now() - r.t : "?"} ms from chat sent`);
          } catch (e) {
            const msg = e instanceof Error ? e.message : String(e);
            log(`FAILED: ${msg}`);
            await tell(c, m.map, gate.who.id, `Not done: ${msg.slice(0, 160)}`, log).catch(() => {});
          }
        }
      }
    } catch (e) {
      log(`poll error: ${e instanceof Error ? e.message : String(e)}`);
    }
    await Bun.sleep(opts.intervalMs); // watch-run: ok — the request file lives on the host; no push channel
  }
}

function shooterGamePid(): string | null {
  const r = Bun.spawnSync(["tasklist", "/FI", "IMAGENAME eq ShooterGame.exe", "/FO", "CSV", "/NH"], { stdout: "pipe" });
  return r.stdout.toString().match(/"ShooterGame\.exe","(\d+)"/)?.[1] ?? null;
}

/** One JSON-line request/response on the payload's agent pipe. */
async function pipeRequest(path: string, req: unknown): Promise<string> {
  const net = await import("node:net");
  return new Promise((ok, bad) => {
    const sock = net.connect(path);
    let buf = "";
    const timer = setTimeout(() => {
      sock.destroy();
      bad(new Error("agent pipe timed out"));
    }, 15_000);
    sock.on("connect", () => sock.write(`${JSON.stringify(req)}\n`));
    sock.on("data", (d) => {
      buf += d.toString();
      if (buf.includes("\n")) {
        clearTimeout(timer);
        sock.end();
        ok(buf);
      }
    });
    sock.on("error", (e) => {
      clearTimeout(timer);
      bad(e);
    });
  });
}

function flag(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

export async function main(argv: string[]): Promise<number> {
  const [sub, ...rest] = argv;
  const dryRun = rest.includes("--dry-run");
  switch (sub) {
    case "watch": {
      const maps = flag(rest, "--maps")?.split(",").map((s) => s.trim()) ?? null;
      return watchLoop({ maps, intervalMs: Number(flag(rest, "--interval-ms") ?? 1000), dryRun });
    }
    case "ask": {
      const map = flag(rest, "--map") ?? "TheIsland";
      const text = rest.filter((a, i) => !a.startsWith("--") && rest[i - 1] !== "--map").join(" ");
      const c = httpClient();
      const admins = (await settingsAll(c)).admins;
      const t0 = Date.now();
      const reply = await handle({ c, dryRun, log: (l) => console.log(l) }, { map, steamId: admins[0] ?? "", text });
      console.log(`reply (${Date.now() - t0} ms): ${reply}`);
      return 0;
    }
    case "undo": {
      const map = flag(rest, "--map") ?? "TheIsland";
      const c = httpClient();
      console.log(await undoLast({ c, dryRun, log: (l) => console.log(l) }, map, "", "openark chat undo"));
      return 0;
    }
    case "log": {
      const n = Number(flag(rest, "--lines") ?? 20);
      for (const r of ledgerRows().slice(-n)) console.log(JSON.stringify(r));
      return 0;
    }
    case "mod-run":
      return modRun(rest[0] ?? "", rest.includes("--quiet"));
    case "inject": {
      // Proof path: one global chat line from the running ARK's own player, through the payload's agent pipe
      // (`chat` verb -> ServerSendChatMessage, the RPC typing uses); takes no keyboard or focus from the player.
      const text = rest.filter((a, i) => !a.startsWith("--") && rest[i - 1] !== "--pid").join(" ");
      const pid = flag(rest, "--pid") ?? shooterGamePid();
      if (!pid) {
        console.error("no running ShooterGame.exe");
        return 2;
      }
      const t0 = Date.now();
      const reply = await pipeRequest(`\\\\.\\pipe\\openark-agent-${pid}`, { op: "chat", text });
      console.log(`${new Date(t0).toISOString()} sent as pid ${pid} in ${Date.now() - t0} ms: ${reply.trim()}`);
      return /"ok":\s*true/.test(reply) ? 0 : 1;
    }
    default:
      console.log(readFileSync(import.meta.path, "utf8").split("\n").slice(1, 6).map((l) => l.replace(/^\/\/ ?/, "")).join("\n"));
      return sub ? 2 : 0;
  }
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));

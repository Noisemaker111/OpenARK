#!/usr/bin/env bun
// accept.json scenarios: each one builds this checkout into the rig (tools/accept/rig.ts), starts the rig's
// own ARK the way Jon's app does, and passes only on what the game itself reports (its log, its events, its
// screens). Jon's ARK is never started, stopped, clicked or joined. Join scenarios need his Steam account, so
// they defer (exit 3, "deferred: Steam account in use") while his ARK runs; watch.ts runs them when it closes.
//
//   bun tools/accept/scenarios.ts <id>        run one scenario (accept runs them: `accept run <id>`)
//   bun tools/accept/scenarios.ts list
//
// Evidence per run: target/accept/<id>/ (rig ark-render.log copy, events.jsonl, result.json).
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import * as rig from "./rig.ts";
import { arkStarts, jonArk, steamInUse } from "./jon.ts";

const { say } = rig;

// ---------- pure checks (tools/accept/scenarios.test.ts) ----------

/** The last boot in a payload log (the log appends across launches; each boot starts with `mode:`). */
export function lastBoot(log: string): string {
  const lines = log.split(/\r?\n/);
  let start = 0;
  lines.forEach((l, i) => {
    if (/\]\s+mode: /.test(l)) start = i;
  });
  return lines.slice(start).join("\n");
}

/** Lines where a payload module says its hook or engine symbol did not attach. */
export function hookFailures(boot: string): string[] {
  return boot.split("\n").filter((l) => /hook failed|symbols? missing|prologue (mismatch|differs)/i.test(l));
}

export type BootFacts = {
  mode: string | null;
  perfHooks: boolean;
  version: string | null;
  sha12: string | null;
  hooks: number;
  loadfix: number;
  modPanel: boolean;
  chat: boolean;
};

export function bootFacts(boot: string): BootFacts {
  const mode = boot.match(/\]\s+mode: (\w+) \(/);
  const active = boot.match(/loader: payload (v\d+) active \(sha256 ([0-9a-f]{12}), (\d+) hooks/);
  return {
    mode: mode?.[1] ?? null,
    perfHooks: /\]\s+mode: \w+ \([^)]*perf_hooks=true/.test(boot),
    version: active?.[1] ?? null,
    sha12: active?.[2] ?? null,
    hooks: Number(active?.[3] ?? 0),
    loadfix: boot.split("\n").filter((l) => /loadfix: .*(active|installed|folds)/.test(l)).length,
    modPanel: /mod_panel: hooked GetModDownloadStatus/.test(boot),
    chat: /chat: OpenARK chat replaces ARK's chat box/.test(boot),
  };
}

/** `v0.1.14` -> payload code `v1014` as the loader logs it (helpers/ark-contracts release.rs). */
export function payloadLabel(version: string): string {
  const m = version.match(/^v(\d+)\.(\d+)\.(\d+)$/);
  if (!m) throw new Error(`not a version: ${version}`);
  return `v${Number(m[1]) * 1_000_000 + Number(m[2]) * 1_000 + Number(m[3])}`;
}

export type Ev = { kind: string; value?: string; text?: string; dialog?: { kind: string; title?: string; message?: string }; ready?: number; total?: number };

/** A join's verdict from one event: pass on `connected`, fail on a dialog/disconnect/crash that ends it, else null. */
export function joinVerdict(e: Ev): { ok: boolean; why: string } | null {
  if (e.kind === "connected") return { ok: true, why: `in the world${e.value ? ` (${e.value})` : ""}` };
  if (e.kind === "dialog" && e.dialog && ["mod_mismatch", "password", "error"].includes(e.dialog.kind))
    return { ok: false, why: `${e.dialog.kind} dialog: ${e.dialog.title ?? ""} ${e.dialog.message ?? ""}`.trim() };
  if (e.kind === "disconnected") return { ok: false, why: `disconnected: ${e.text ?? ""}` };
  if (e.kind === "crash" || e.kind === "closed") return { ok: false, why: `${e.kind}: ${e.text ?? ""}` };
  return null;
}

/**
 * The join mod check as the payload logged it (modsync/modinfo.rs `lookup_line`): the mods the last server
 * listed, and each one the engine looked up with no GUID on the client side (`MISMATCH`) or no lookup at all.
 * A payload without the hook (or an older one that rolled back) logs no lookups, so every mod shows as unasked.
 */
export function modCheck(boot: string): { required: string[]; unasked: string[]; mismatched: string[] } {
  const runs = [...boot.matchAll(/modsync: \S+ runs \d+ mods \[([\d,]*)\]/g)].at(-1);
  const after = runs ? boot.slice(runs.index) : "";
  const required = runs?.[1] ? runs[1].split(",") : [];
  const asked = new Map([...after.matchAll(/ConvertIdToModInfo\((\d+)\) .*\[([^,\]]+)/g)].map((m) => [m[1]!, m[2]!]));
  return {
    required,
    unasked: required.filter((id) => !asked.has(id)),
    mismatched: required.filter((id) => asked.get(id)?.startsWith("MISMATCH")),
  };
}

/** The last `host:port` the client travelled to (UE4 `Browse`/`open` lines in ShooterGame.log). */
export function travelPorts(ueLog: string): number[] {
  return [...ueLog.matchAll(/(?:Browse|open|ClientTravel|Connecting to)\S*\s*:?\s*\S*?(\d{1,3}(?:\.\d{1,3}){3}|[a-z0-9.-]+\.[a-z]{2,}):(\d{2,5})/gi)].map((m) => Number(m[2]));
}

// ---------- runner ----------

const evidenceDir = (id: string) => join(rig.root, "target", "accept", id);

class Fail extends Error {}
/** The scenario cannot run now (Jon's ARK holds the Steam account); not a product failure. */
class Deferred extends Error {}
/** Exit code of a deferred scenario. accept records it as not passed; watch.ts and the gate know it waits for Jon. */
export const DEFERRED_EXIT = 3;
function expect(ok: unknown, what: string): void {
  if (!ok) throw new Fail(what);
  say(`ok  ${what}`);
}

function rigBoot(): string {
  return lastBoot(existsSync(rig.rigLog()) ? readFileSync(rig.rigLog(), "utf8") : "");
}

/** OpenARK chat is opt-in (`chat` opt); the rig turns it on so its hooks are checked on every boot. */
function enableChat(): void {
  const env = join(rig.rigWin64, "ark_opt_override.env");
  const text = existsSync(env) ? readFileSync(env, "utf8") : "";
  if (/^ARK_OPT_ENABLE=.*\bchat\b/m.test(text)) return;
  const line = text.match(/^ARK_OPT_ENABLE=(.*)$/m);
  writeFileSync(env, line ? text.replace(/^ARK_OPT_ENABLE=.*$/m, `ARK_OPT_ENABLE=${line[1]},chat`) : `${text}ARK_OPT_ENABLE=chat\n`);
}

/** Fresh build in the rig, fresh rig ARK at the main menu. */
function bootToMenu(): { built: rig.Built; pid: number } {
  const built = rig.install();
  enableChat();
  const pid = rig.up();
  return { built, pid };
}

function bootChecks(built: rig.Built): BootFacts {
  const boot = rigBoot();
  const f = bootFacts(boot);
  expect(f.version === payloadLabel(built.version) && f.sha12 === built.sha12, `the rig ARK runs this build: ${f.version} ${f.sha12} (built ${payloadLabel(built.version)} ${built.sha12})`);
  const failed = hookFailures(boot);
  expect(!failed.length, `no payload hook or engine symbol failed to attach${failed.length ? `:\n      ${failed.join("\n      ")}` : ""}`);
  return f;
}

type Server = { name: string; target: string; players: number | null };
const squash = (s: string) => s.toLowerCase().replace(/[\s_]/g, "").replace(/p$/, "");

/** A cluster map with nobody on it (the rig joins with Jon's Steam account; his ARK is closed, see main). */
function pickServer(prefer: string[]): Server {
  const out = JSON.parse(rig.openark(["servers", "--json"])) as { name?: string; map?: string; target?: string; players?: number | null }[];
  const list: Server[] = out.map((s) => ({ name: s.map ?? s.name ?? "?", target: s.target ?? "", players: s.players ?? null }));
  const free = list.filter((s) => s.target && s.players === 0);
  const pick = prefer.map((p) => free.find((s) => squash(s.name) === squash(p))).find(Boolean) ?? free[0];
  if (!pick) throw new Fail(`no empty cluster map to join (servers: ${list.map((s) => `${s.name} ${s.players}`).join(", ")})`);
  say(`target ${pick.name} (${pick.target}, ${pick.players} players)`);
  return pick;
}

/** Follow a game's events (CLI `game events --follow`), calling `on` for each one as the game writes it. */
function follow(pid: number, timeoutS: number, on: (e: Ev) => void) {
  const { cmd, env } = rig.openarkArgs(["game", "events", "--follow", "--pid", String(pid), "--timeout", String(timeoutS), "--json"]);
  const p = Bun.spawn(cmd, { env: { ...process.env, ...env }, stdout: "pipe", stderr: "pipe" });
  const ended = (async () => {
    const dec = new TextDecoder();
    let buf = "";
    for await (const chunk of p.stdout as unknown as AsyncIterable<Uint8Array>) {
      buf += dec.decode(chunk, { stream: true });
      let i;
      while ((i = buf.indexOf("\n")) >= 0) {
        const line = buf.slice(0, i).trim();
        buf = buf.slice(i + 1);
        if (!line.startsWith("{")) continue;
        try {
          on(JSON.parse(line) as Ev);
        } catch {}
      }
    }
    await p.exited;
  })();
  return { ended, stop: () => p.kill() };
}

const evLine = (e: Ev) =>
  `${e.kind}${e.value ? ` ${e.value}` : ""}${e.dialog ? ` [${e.dialog.kind}] ${e.dialog.title ?? ""}` : ""}${e.total ? ` ${e.ready}/${e.total}` : ""}${e.text ? ` ${e.text.slice(0, 120)}` : ""}`;

/**
 * Join `server` the way the app's Join button does (`OpenARK.exe join`: same checks, args and saved
 * password), on the hidden desktop, and follow the rig's events to the world or the first failure.
 * If Jon starts his ARK meanwhile, the join defers at once and main() closes the rig (his session wins).
 */
async function joinFromApp(server: Server, id: string, timeoutS = 1200): Promise<{ pid: number; events: Ev[] }> {
  // Subscribe first, then look: a launch between the two is never missed.
  const starts = arkStarts();
  await starts.ready;
  const busy = steamInUse(jonArk());
  if (busy) {
    starts.stop();
    throw new Deferred(busy);
  }
  // The app's Join uses the password saved for that map; the rig has Jon's saved ones plus the agents' cluster password.
  const pw = rig.joinPassword();
  const joinArgs = ["join", server.target, "--tiny", "--desktop", rig.DESKTOP, "--json", ...(pw ? ["--password-stdin"] : [])];
  let started: { pid: number; args: string[] };
  try {
    started = JSON.parse(rig.openark(joinArgs, [0], pw ? `${pw}\n` : undefined)) as { pid: number; args: string[] };
  } catch (e) {
    starts.stop();
    throw e;
  }
  say(`rig ARK pid ${started.pid} joining ${server.target}: ${started.args.join(" ")}`);
  const events: Ev[] = [];
  const t0 = Date.now();
  let settle: (v: { ok: boolean; why: string }) => void = () => {};
  const verdict = new Promise<{ ok: boolean; why: string }>((r) => (settle = r));
  let jonStarted: number | null = null;
  void starts.nextJon().then((jp) => {
    jonStarted = jp;
    settle({ ok: false, why: `Jon started ARK (pid ${jp})` });
  });
  const w = follow(started.pid, timeoutS, (e) => {
    events.push(e);
    say(`  rig ${evLine(e)}`);
    const v = joinVerdict(e);
    if (v) settle(v);
  });
  void w.ended.then(() => settle({ ok: false, why: `the rig's event stream ended (${timeoutS} s timeout or ARK closed) before the world` }));
  try {
    const v = await verdict;
    writeFileSync(join(evidenceDir(id), "events.jsonl"), events.map((e) => JSON.stringify(e)).join("\n") + "\n");
    if (jonStarted) throw new Deferred(`deferred: Jon started ARK (pid ${jonStarted}) during the rig join; the rig closes now and watch.ts reruns it when his game closes`);
    expect(v.ok, `join ${server.name}: ${v.why} after ${((Date.now() - t0) / 1000).toFixed(0)} s`);
    return { pid: started.pid, events };
  } finally {
    w.stop();
    starts.stop();
  }
}

type Timed = Ev & { t_ms?: number };
const recentEvents = (pid: number): Timed[] =>
  (JSON.parse(rig.openark(["game", "events", "--recent", "200", "--pid", String(pid), "--json"])) as { events: Timed[] }).events;

/**
 * Act, then the first `spec` event the game wrote after the action (null after `timeoutS`). The game may
 * write it before a waiter starts reading, so: this session's events after the mark, else `--until`, else
 * the events after the mark once more (covers an event written between the two).
 */
function afterAction(pid: number, spec: string, act: () => unknown, timeoutS = 30): Timed | null {
  const [kind, value] = spec.split(":");
  const want = (e: Ev) => e.kind === kind && (!value || e.value === value);
  const mark = Math.max(0, ...recentEvents(pid).map((e) => e.t_ms ?? 0));
  act();
  const since = () => recentEvents(pid).find((e) => (e.t_ms ?? 0) > mark && want(e)) ?? null;
  const early = since();
  if (early) return early;
  const r = JSON.parse(rig.openark(["game", "events", "--until", spec, "--pid", String(pid), "--timeout", String(timeoutS), "--json"], [0, 1]) || "{}") as { matched?: Timed };
  return r.matched ?? since();
}

/** The rig ARK's UE4 log (ShooterGame.log, rewritten each launch). */
function ueLog(): string {
  const f = join(rig.rigDir, "ShooterGame", "Saved", "Logs", "ShooterGame.log");
  return existsSync(f) ? readFileSync(f, "utf8") : "";
}

/** `steam`: the scenario joins a server with Jon's Steam account, so it only runs while his ARK is closed. */
type Scenario = { says: string; steam?: true; run: () => Promise<void> | void };

const SCENARIOS: Record<string, Scenario> = {
  "hooks-match-shipping-exe": {
    says: "v0.1.10 shipped the mod panel hook with the wrong prologue bytes; Jon found it by playing (Dec 13 2026)",
    run() {
      const { built } = bootToMenu();
      const f = bootChecks(built);
      expect(f.modPanel, "mod panel hooked GetModDownloadStatus in the real exe");
    },
  },
  "tiny-runs-with-fixes": {
    says: "Jon 12/13: Tiny had the fixes off since Dec 10",
    run() {
      const { built } = bootToMenu();
      const f = bootChecks(built);
      expect(f.mode === "both" && f.perfHooks, `Tiny boots with perf hooks and streaming (mode=${f.mode}, perf_hooks=${f.perfHooks})`);
      expect(f.hooks >= 90, `payload activated with ${f.hooks} hooks (>= 90)`);
      expect(f.loadfix >= 4, `${f.loadfix} loadfix CPU fixes active (>= 4)`);
    },
  },
  "tiny-not-stale": {
    says: "Jon 12/13: Tiny ran a stale copy, not the build that was released",
    run() {
      const { built, pid } = bootToMenu();
      bootChecks(built);
      const hello = rig.openark(["game", "hello", "--pid", String(pid), "--json"]);
      expect(hello.includes(payloadLabel(built.version).slice(1)), `the game's agent pipe answers with payload ${payloadLabel(built.version)}: ${hello.replace(/\s+/g, " ").slice(0, 160)}`);
      const symbols = readFileSync(join(rig.rigWin64, "ark_symbols.bin"));
      const fresh = readFileSync(join(rig.root, "target", "dev-symbols", "tiny.bin"));
      expect(symbols.equals(fresh), "the rig's ark_symbols.bin is the one exported for this build");
    },
  },
  "chat-and-click-real-exe": {
    says: "Lead 12/13: OpenARK chat and agent clicks must resolve in the real exe (chat logged 'symbols missing' in Jon's game)",
    run() {
      const { built, pid } = bootToMenu();
      const f = bootChecks(built);
      expect(f.chat, "OpenARK chat replaces ARK's chat box (every chat hook and engine call resolved)");
      const p = String(pid);
      const browser = afterAction(pid, "screen:server_browser", () => rig.openark(["game", "click", "servers", "--pid", p]));
      expect(browser, `click 'servers' opened the server browser (screen event: ${browser ? evLine(browser) : "none in 30 s"})`);
      const menu = afterAction(pid, "screen:main_menu", () => rig.openark(["game", "close", "--pid", p]));
      expect(menu, `close returned to the main menu (screen event: ${menu ? evLine(menu) : "none in 30 s"})`);
    },
  },
  "join-uses-game-port": {
    says: "Jon 12/13: join went to the query port 27015 and sat on a timeout",
    steam: true,
    async run() {
      rig.install();
      enableChat();
      const server = pickServer(["Ragnarok", "Aberration", "Extinction"]);
      const { pid } = await joinFromApp(server, "join-uses-game-port");
      const ports = travelPorts(ueLog());
      say(`  travelled to ports: ${ports.join(", ") || "-"}`);
      expect(!ports.includes(Number(server.target.split(":")[1])), `the client never travelled to the query port ${server.target.split(":")[1]}`);
      rig.openark(["game", "disconnect", "--pid", String(pid)]);
    },
  },
  "modded-join-no-mismatch": {
    says: "Jon 12/13: joining the modded server from Tiny ended on a mod mismatch",
    steam: true,
    async run() {
      rig.install();
      enableChat();
      const server = pickServer(["Aberration", "Ragnarok", "Extinction"]);
      const { events } = await joinFromApp(server, "modded-join-no-mismatch");
      expect(!events.some((e) => e.dialog?.kind === "mod_mismatch"), "no mod mismatch dialog on the way in");
    },
  },
  "app-join-theisland-7-mods": {
    says: "Jon 12/13: launch from the app and join TheIsland with all 7 cluster mods: no Mod Version Mismatch, every launch",
    steam: true,
    async run() {
      rig.install();
      enableChat();
      const server = pickServer(["TheIsland"]);
      expect(squash(server.name) === "theisland", `TheIsland is free to join (picked ${server.name})`);
      const { events, pid } = await joinFromApp(server, "app-join-theisland-7-mods");
      expect(!events.some((e) => e.dialog?.kind === "mod_mismatch"), "no mod mismatch dialog on the way in");
      const c = modCheck(rigBoot());
      expect(c.required.length >= 7, `TheIsland lists ${c.required.length} mods (>= 7): ${c.required.join(",")}`);
      expect(!c.unasked.length && !c.mismatched.length, `every mod answered the join check with a GUID (unasked ${c.unasked.join(",") || "-"}, zero GUID ${c.mismatched.join(",") || "-"})`);
      rig.openark(["game", "disconnect", "--pid", String(pid)]);
    },
  },
  "live-added-mod-reaches-tiny": {
    says: "Jon 12/13: a mod added live to the server (Structures Plus 731604991) must reach Tiny before the join",
    steam: true,
    async run() {
      const mod = process.env.ACCEPT_LIVE_MOD ?? "731604991";
      rig.install();
      enableChat();
      const mods = join(rig.rigDir, "ShooterGame", "Content", "Mods");
      rmSync(join(mods, mod), { recursive: true, force: true });
      rmSync(join(mods, `${mod}.mod`), { force: true });
      say(`removed mod ${mod} from the rig's Tiny: the join must fetch it`);
      const server = pickServer(["Ragnarok", "Extinction", "Genesis"]);
      const { events } = await joinFromApp(server, "live-added-mod-reaches-tiny");
      const listed = events.find((e) => e.kind === "mods")?.text ?? "";
      expect(listed.includes(mod), `${server.name} requires mod ${mod} (its list: ${listed || "-"})`);
      expect(existsSync(join(mods, `${mod}.mod`)) && existsSync(join(mods, mod)), `mod ${mod} is on disk in Tiny after the join (${readdirSync(mods).filter((n) => n.endsWith(".mod")).join(", ")})`);
    },
  },
  "update-button-offers-latest": {
    says: "Jon 12/13: the app showed no Update button when a newer OpenARK was out",
    run() {
      // An OpenARK.exe stamped with an old tag must find the newest public release, through the same
      // releases::check_available the app's Update button reads. Its own target dir keeps the real build.
      const dir = join(rig.root, "target", "accept-old-app");
      say("build OpenARK.exe stamped v0.1.0 (target/accept-old-app)");
      rig.sh(["cargo.exe", "build", "-q", "--profile", "fast", "--bin", "ark-patcher", "--target-dir", dir], { cwd: join(rig.root, "installer"), env: { OPENARK_RELEASE_TAG: "v0.1.0" } });
      const exe = join(dir, "fast", "ark-patcher.exe");
      const out = JSON.parse(rig.sh([exe, "update", "check", "--json"], { env: { LOCALAPPDATA: rig.rigAppData } })) as { current_version: string; update_available: boolean; latest?: { tag: string; kind: string } };
      const latest = rig.sh(["gh", "release", "list", "--repo", "Noisemaker111/OpenARK", "--exclude-pre-releases", "--limit", "1", "--json", "tagName", "--jq", ".[0].tagName"]).trim();
      expect(out.current_version.startsWith("v0.1.0"), `the old app reports ${out.current_version}`);
      expect(out.update_available && out.latest, `the old app offers an update (${out.latest?.kind} ${out.latest?.tag})`);
      const code = (t: string) => payloadLabel(t.replace(/^payload-/, ""));
      expect(out.latest && Number(code(out.latest.tag).slice(1)) >= Number(code(latest).slice(1)), `it offers the newest release (${out.latest?.tag}; GitHub latest ${latest})`);
    },
  },
};

export const ids = Object.keys(SCENARIOS);
/** Scenarios that wait for Jon's ARK to close (they log in with his Steam account). */
export const steamIds = ids.filter((id) => SCENARIOS[id]!.steam);

async function main(argv: string[]): Promise<number> {
  const id = argv[0];
  if (!id || id === "list") {
    for (const [k, s] of Object.entries(SCENARIOS)) console.log(`${k.padEnd(30)} ${s.says}`);
    return id ? 0 : 2;
  }
  const s = SCENARIOS[id];
  if (!s) {
    console.error(`unknown scenario ${id}; one of: ${ids.join(", ")}`);
    return 2;
  }
  const ev = evidenceDir(id);
  rmSync(ev, { recursive: true, force: true });
  mkdirSync(ev, { recursive: true });
  say(`scenario ${id}: ${s.says}`);
  // Checked before the build and the rig: with Jon's ARK open this answers in about a second, not a 65 s timeout.
  const busy = s.steam ? steamInUse(jonArk()) : null;
  if (busy) {
    writeFileSync(join(ev, "result.json"), JSON.stringify({ id, ok: false, deferred: true, why: busy }, null, 2));
    say(`DEFERRED ${id}: ${busy}`);
    return DEFERRED_EXIT;
  }
  const release = rig.lock(id);
  let result: { id: string; ok: boolean; deferred?: true; why: string } = { id, ok: false, why: "" };
  try {
    await s.run();
    result = { id, ok: true, why: "passed" };
  } catch (e) {
    const deferred = e instanceof Deferred;
    result = { id, ok: false, ...(deferred ? { deferred: true as const } : {}), why: e instanceof Error ? e.message : String(e) };
    console.error(`${deferred ? "DEFERRED" : "FAIL"} ${result.why}`);
    if (!(e instanceof Fail) && !deferred && e instanceof Error && e.stack) console.error(e.stack);
  } finally {
    try {
      rig.down();
    } catch (e) {
      console.error(`rig down failed: ${e}`);
    }
    if (existsSync(rig.rigLog())) copyFileSync(rig.rigLog(), join(ev, "ark-render.log"));
    writeFileSync(join(ev, "result.json"), JSON.stringify(result, null, 2));
    release();
  }
  say(`${result.ok ? "PASS" : result.deferred ? "DEFERRED" : "FAIL"} ${id}; evidence ${ev}`);
  return result.ok ? 0 : result.deferred ? DEFERRED_EXIT : 1;
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));

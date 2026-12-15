#!/usr/bin/env bun
// accept.json scenarios: each one builds this checkout into a leased rig slot (tools/accept/rig.ts), starts the
// slot's own ARK the way Jon's app does, and passes only on what the game itself reports (its log, its events,
// its screens). Jon's ARK is never started, stopped, clicked or joined, and no scenario logs in with his Steam
// account (tiny-keeps-what-it-loaded joins an --offpc-client testmap as the rig's Goldberg identity), so every
// one runs while he plays (Stage 82: nothing in the release path waits on his game or his Steam session).
//
//   bun tools/accept/scenarios.ts <id>        run one scenario (accept runs them: `accept run <id>`)
//   bun tools/accept/scenarios.ts list
//
// Evidence per run: target/accept/<id>/ (rig ark-render.log copy, events.jsonl, result.json).
//
// DEAD-END (Stage 82): the six Steam join scenarios logged in with Jon's Steam account, so they only ran with his
// ARK closed and held v0.1.14 for a night. Each bug they guarded now has an offline test or a sim scenario:
//   join-uses-game-port         installer/src/api/game_agent/tests.rs (game join sends the game port, query port only for A2S)
//   modded-join-no-mismatch     ark-render modsync/modinfo.rs real_client_file_matches_the_server_guid + modsync/tests.rs
//   app-join-theisland-7-mods   modsync/tests.rs a_split_rules_reply_with_seven_mods_lists_all_seven, rules_keep_advertised_hashes_and_repeat_join_needs_no_fetch
//   live-added-mod-reaches-tiny modsync/tests.rs wanted_mods_adds_what_the_engine_asked_for_after_the_advertised_list, unpack_workshop_mod_unpacks_z_tree_and_marks_local_mod_installed
//   goto-from-main-menu         installer/src/api/game_agent/tests.rs (game goto driven screen by screen over the fake pipe)
//   inworld-wheel-tames-craft   never passed (its craft verdict was hard-coded false: no agent craft verb); server behaviour is `openark sim run` (tools/sim/scenarios)
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import * as rig from "./rig.ts";
import { clearSession, ensureLoaderLoads, readSession, sessionMismatch, startIdleCloser, treeNow, writeSession } from "./session.ts";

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
    modPanel: /(?:mod_panel|join\/native_hide): hooked GetModDownloadStatus/.test(boot),
    chat: /chat: OpenARK chat replaces ARK's chat box/.test(boot),
  };
}

/** `v0.1.14` -> payload code `v1014` as the loader logs it (helpers/ark-contracts release.rs). */
export function payloadLabel(version: string): string {
  const m = version.match(/^v(\d+)\.(\d+)\.(\d+)$/);
  if (!m) throw new Error(`not a version: ${version}`);
  return `v${Number(m[1]) * 1_000_000 + Number(m[2]) * 1_000 + Number(m[3])}`;
}

export type Ev = { kind: string; value?: string; text?: string; dialog?: { kind: string; title?: string; message?: string }; ready?: number; total?: number; t_ms?: number };

// ---------- runner ----------

const evidenceDir = (id: string) => join(rig.root, "target", "accept", id);

class Fail extends Error {}
function expect(ok: unknown, what: string): void {
  if (!ok) throw new Fail(what);
  say(`ok  ${what}`);
}

function rigBoot(lease: rig.RigLease): string {
  return lastBoot(existsSync(lease.paths.logFile) ? readFileSync(lease.paths.logFile, "utf8") : "");
}

/** OpenARK chat is opt-in (`chat` opt); the rig turns it on so its hooks are checked on every boot. */
function enableChat(lease: rig.RigLease): void {
  const env = join(lease.paths.win64, "ark_opt_override.env");
  const text = existsSync(env) ? readFileSync(env, "utf8") : "";
  if (/^ARK_OPT_ENABLE=.*\bchat\b/m.test(text)) return;
  const line = text.match(/^ARK_OPT_ENABLE=(.*)$/m);
  writeFileSync(env, line ? text.replace(/^ARK_OPT_ENABLE=.*$/m, `ARK_OPT_ENABLE=${line[1]},chat`) : `${text}ARK_OPT_ENABLE=chat\n`);
}

/**
 * This checkout's build in the rig with its ARK at the main menu: the run's session (tools/accept/session.ts)
 * when an earlier scenario already built and booted this exact tree on this slot, else a fresh build and boot.
 */
function bootToMenu(lease: rig.RigLease): { built: rig.Built; pid: number } {
  const dir = lease.paths.dir;
  const tree = treeNow(rig.root);
  const s = readSession(dir);
  const why = sessionMismatch(s, tree, rig.rigPid(lease.slot));
  if (!why && s) {
    say(`[${lease.slot}] reusing this run's rig ARK pid ${s.pid} (${s.built.version} ${s.built.sha12}, booted ${s.at})`);
    return { built: s.built, pid: s.pid };
  }
  say(`[${lease.slot}] fresh build and boot: ${why}`);
  clearSession(dir);
  const built = rig.install(lease);
  enableChat(lease);
  const label = payloadLabel(built.version);
  const problem = ensureLoaderLoads(lease.paths.win64, Number(label.slice(1)));
  if (problem) say(`[${lease.slot}] the loader state would not load ${label} (${problem}); reset to ${label}`);
  const stale = rig.rigPid(lease.slot);
  if (stale) throw new Fail(`[${lease.slot}] rig ARK pid ${stale} still runs after install stopped it; it would run the old payload`);
  const pid = rig.up(lease);
  if (tree) writeSession(dir, { slot: lease.slot, tree, built, pid, at: new Date().toISOString() });
  return { built, pid };
}

function bootChecks(lease: rig.RigLease, built: rig.Built): BootFacts {
  const boot = rigBoot(lease);
  const f = bootFacts(boot);
  expect(f.version === payloadLabel(built.version) && f.sha12 === built.sha12, `the rig ARK runs this build: ${f.version} ${f.sha12} (built ${payloadLabel(built.version)} ${built.sha12})`);
  const failed = hookFailures(boot);
  expect(!failed.length, `no payload hook or engine symbol failed to attach${failed.length ? `:\n      ${failed.join("\n      ")}` : ""}`);
  return f;
}

const evLine = (e: Ev) =>
  `${e.kind}${e.value ? ` ${e.value}` : ""}${e.dialog ? ` [${e.dialog.kind}] ${e.dialog.title ?? ""}` : ""}${e.total ? ` ${e.ready}/${e.total}` : ""}${e.text ? ` ${e.text.slice(0, 120)}` : ""}`;

type Timed = Ev & { t_ms?: number };
const recentEvents = (lease: rig.RigLease, pid: number): Timed[] =>
  (JSON.parse(rig.openark(["game", "events", "--recent", "200", "--pid", String(pid), "--json"], [0], undefined, lease)) as { events: Timed[] }).events;

/**
 * Act, then the first `spec` event the game wrote after the action (null after `timeoutS`). The game may
 * write it before a waiter starts reading, so: this session's events after the mark, else `--until`, else
 * the events after the mark once more (covers an event written between the two).
 */
function afterAction(lease: rig.RigLease, pid: number, spec: string, act: () => unknown, timeoutS = 30): Timed | null {
  const [kind, value] = spec.split(":");
  const want = (e: Ev) => e.kind === kind && (!value || e.value === value);
  const mark = Math.max(0, ...recentEvents(lease, pid).map((e) => e.t_ms ?? 0));
  act();
  const since = () => recentEvents(lease, pid).find((e) => (e.t_ms ?? 0) > mark && want(e)) ?? null;
  const early = since();
  if (early) return early;
  const r = JSON.parse(rig.openark(["game", "events", "--until", spec, "--pid", String(pid), "--timeout", String(timeoutS), "--json"], [0, 1], undefined, lease) || "{}") as { matched?: Timed };
  return r.matched ?? since();
}

/** `ownRig`: the scenario runs in its own rig home under its own lease (tools/tiny-joins.ts), so it
 * holds no shared slot (no VRAM wait for one, no closing a shared slot's idle game). */
type Scenario =
  | { says: string; ownRig?: false; run: (lease: rig.RigLease) => Promise<void> | void }
  | { says: string; ownRig: true; run: () => Promise<void> | void };

const SCENARIOS: Record<string, Scenario> = {
  "hooks-match-shipping-exe": {
    says: "v0.1.10 shipped the mod panel hook with the wrong prologue bytes; Jon found it by playing (Dec 13 2026)",
    run(lease) {
      const { built } = bootToMenu(lease);
      const f = bootChecks(lease, built);
      expect(f.modPanel, "mod panel hooked GetModDownloadStatus in the real exe");
    },
  },
  "tiny-runs-with-fixes": {
    says: "Jon 12/13: Tiny had the fixes off since Dec 10",
    run(lease) {
      const { built } = bootToMenu(lease);
      const f = bootChecks(lease, built);
      expect(f.mode === "both" && f.perfHooks, `Tiny boots with perf hooks and streaming (mode=${f.mode}, perf_hooks=${f.perfHooks})`);
      expect(f.hooks >= 90, `payload activated with ${f.hooks} hooks (>= 90)`);
      expect(f.loadfix >= 4, `${f.loadfix} loadfix CPU fixes active (>= 4)`);
    },
  },
  "tiny-keeps-what-it-loaded": {
    says: "Jon 12/14: what the player loads is the game, never a parked cache; a re-join downloads nothing",
    ownRig: true,
    run() {
      // tools/tiny-joins.ts runs in its own rig home (a fresh Tiny, its own lease) and exits 1
      // naming each broken rule.
      const out = join(rig.root, "target", "accept", "tiny-keeps-what-it-loaded");
      const p = Bun.spawnSync(["bun.exe", join(rig.root, "tools", "tiny-joins.ts"), "--maps", "TheIsland", "--check", "--out", out], { stdout: "pipe", stderr: "pipe" });
      const text = p.stdout.toString() + p.stderr.toString();
      say(text.split(/\r?\n/).filter((l) => /RULE|\| TheIsland/.test(l)).join("\n"));
      expect(p.exitCode === 0, `fresh Tiny joins TheIsland, re-join fetches 0 bytes from Steam, packed cache empty, nothing stored twice (${out}\\tiny-joins.md)`);
    },
  },
  "tiny-not-stale": {
    says: "Jon 12/13: Tiny ran a stale copy, not the build that was released",
    run(lease) {
      const { built, pid } = bootToMenu(lease);
      bootChecks(lease, built);
      const hello = rig.openark(["game", "hello", "--pid", String(pid), "--json"], [0], undefined, lease);
      expect(hello.includes(payloadLabel(built.version).slice(1)), `the game's agent pipe answers with payload ${payloadLabel(built.version)}: ${hello.replace(/\s+/g, " ").slice(0, 160)}`);
      const symbols = readFileSync(join(lease.paths.win64, "ark_symbols.bin"));
      const fresh = readFileSync(join(rig.root, "target", "dev-symbols", "tiny.bin"));
      expect(symbols.equals(fresh), "the rig's ark_symbols.bin is the one exported for this build");
    },
  },
  "chat-and-click-real-exe": {
    says: "Lead 12/13: OpenARK chat and agent clicks must resolve in the real exe (chat logged 'symbols missing' in Jon's game)",
    run(lease) {
      const { built, pid } = bootToMenu(lease);
      const f = bootChecks(lease, built);
      expect(f.chat, "OpenARK chat replaces ARK's chat box (every chat hook and engine call resolved)");
      const p = String(pid);
      const browser = afterAction(lease, pid, "screen:server_browser", () => rig.openark(["game", "click", "servers", "--pid", p], [0], undefined, lease));
      expect(browser, `click 'servers' opened the server browser (screen event: ${browser ? evLine(browser) : "none in 30 s"})`);
      const menu = afterAction(lease, pid, "screen:main_menu", () => rig.openark(["game", "close", "--pid", p], [0], undefined, lease));
      expect(menu, `close returned to the main menu (screen event: ${menu ? evLine(menu) : "none in 30 s"})`);
    },
  },
  "update-button-offers-latest": {
    says: "Jon 12/13: the app showed no Update button when a newer OpenARK was out",
    run(lease) {
      // An OpenARK.exe stamped with an old tag must find the newest public release, through the same
      // releases::check_available the app's Update button reads. Its own target dir keeps the real build.
      const dir = join(rig.root, "target", "accept-old-app");
      say("build OpenARK.exe stamped v0.1.0 (target/accept-old-app)");
      rig.sh(["cargo.exe", "build", "-q", "--profile", "fast", "--bin", "ark-patcher", "--target-dir", dir], { cwd: join(rig.root, "installer"), env: { OPENARK_RELEASE_TAG: "v0.1.0" } });
      const exe = join(dir, "fast", "ark-patcher.exe");
      const out = JSON.parse(rig.sh([exe, "update", "check", "--json"], { env: { LOCALAPPDATA: lease.paths.appData } })) as { current_version: string; update_available: boolean; latest?: { tag: string; kind: string } };
      const latest = rig.sh(["gh", "release", "list", "--repo", "Noisemaker111/OpenARK", "--exclude-pre-releases", "--limit", "1", "--json", "tagName", "--jq", ".[0].tagName"]).trim();
      expect(out.current_version.startsWith("v0.1.0"), `the old app reports ${out.current_version}`);
      expect(out.update_available && out.latest, `the old app offers an update (${out.latest?.kind} ${out.latest?.tag})`);
      const code = (t: string) => payloadLabel(t.replace(/^payload-/, ""));
      expect(out.latest && Number(code(out.latest.tag).slice(1)) >= Number(code(latest).slice(1)), `it offers the newest release (${out.latest?.tag}; GitHub latest ${latest})`);
    },
  },
};

export const ids = Object.keys(SCENARIOS);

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
  let result: { id: string; ok: boolean; why: string } = { id, ok: false, why: "" };
  const attempt = async (run: () => Promise<void> | void) => {
    try {
      await run();
      result = { id, ok: true, why: "passed" };
    } catch (e) {
      result = { id, ok: false, why: e instanceof Error ? e.message : String(e) };
      console.error(`FAIL ${result.why}`);
      if (!(e instanceof Fail) && e instanceof Error && e.stack) console.error(e.stack);
    }
  };
  if (s.ownRig) {
    await attempt(s.run);
    writeFileSync(join(ev, "result.json"), JSON.stringify(result, null, 2));
    say(`${result.ok ? "PASS" : "FAIL"} ${id}; evidence ${ev}`);
    return result.ok ? 0 : 1;
  }
  const run = s.run;
  const lease = await rig.acquireOrWait(`accept:${id}`, rig.DEFAULT_LEASE_TTL_S, { wait: true });
  try {
    await attempt(() => run(lease));
  } finally {
    // A pass leaves the run's session game up for the next scenario (closed after an idle window); anything
    // else closes it, so a broken game is never reused.
    const s = readSession(lease.paths.dir);
    const pid = rig.rigPid(lease.slot);
    if (result.ok && s && pid !== null && s.pid === pid && !sessionMismatch(s, treeNow(rig.root), pid)) {
      say(`[${lease.slot}] leaving rig ARK pid ${pid} up for the next scenario (closes after an idle window)`);
      writeSession(lease.paths.dir, { ...s, idleSince: new Date().toISOString() });
      startIdleCloser(lease.slot, pid);
    } else {
      clearSession(lease.paths.dir);
      try {
        rig.down(lease);
      } catch (e) {
        console.error(`rig down failed: ${e}`);
      }
    }
    if (existsSync(lease.paths.logFile)) copyFileSync(lease.paths.logFile, join(ev, "ark-render.log"));
    writeFileSync(join(ev, "result.json"), JSON.stringify(result, null, 2));
    lease.release();
  }
  say(`${result.ok ? "PASS" : "FAIL"} ${id}; evidence ${ev}`);
  return result.ok ? 0 : 1;
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));

#!/usr/bin/env bun
// Live update accept (Stage 94): a running rig ARK one release behind takes the newest published
// OpenARK release from GitHub by itself and swaps it in live, with no click and no relaunch.
//
//   bun tools/accept/live-update.ts [--at menu|world] [--join <host:qport>] [--slot rig-1] [--off]
//                                   [--dll <ark_payload.dll>] [--settle 30] [--owner <who>] [--no-install]
//
// Waits for the slot's lease, installs this build's loader + payload into it (`rig.ts install`;
// --no-install keeps what is there), then, with ARK closed, re-signs the built payload one code below the newest published one (the code the
// game's live updater picks, `ark-render/src/self_update/release.rs`) and makes it the slot's
// only payload, with Live updates off (`OpenARK.exe update auto --set off`). It starts the game,
// goes to the screen (`menu`; `world`: a listen game on TheIsland; `--join`: a testmap, which
// needs an offpc testmap for the rig's Goldberg identity), then turns Live updates on: the game
// checks at once, downloads the release (payload, manifest, ark_symbols.bin; each checked against
// GitHub's sha256), stages it and the loader swaps it between frames. Pass when the log shows the
// swap to the published code and nothing crashes for --settle seconds.
// --off proves the opt-out instead: Live updates stay off, the game logs that it is off and no
// swap happens in 120 s.
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, watch } from "node:fs";
import { join, resolve } from "node:path";
import { recordInReceipt, settle, writeAtomic } from "../dev.ts";
import { versionLabel } from "../release-version.ts";
import { acquireOrWait, down, install, openark, up } from "./rig.ts";
import { RIG_SLOTS, type RigSlotName } from "./lease.ts";

const root = resolve(import.meta.dir, "..", "..");
const REPO = "Noisemaker111/OpenARK";

type Rel = { tag_name: string; draft: boolean; prerelease: boolean; body: string | null; assets: { name: string; digest?: string | null }[] };

/** Pure: the code the in-game live updater would pick from GitHub's release list (same rule as `release.rs`). */
export function publishedCode(rels: Rel[]): number | null {
  const out = new Set(rels.filter((r) => !r.draft && !r.prerelease).map((r) => r.tag_name));
  let best: number | null = null;
  for (const r of rels) {
    const m = r.tag_name.match(/^payload-v(\d+)\.(\d+)\.(\d+)$/);
    if (!m || r.draft) continue;
    const code = Number(m[1]) * 1_000_000 + Number(m[2]) * 1_000 + Number(m[3]);
    const published = (r.body ?? "").split("\n").some((l) => l.trim() === "channel: payload-only") || out.has(versionLabel(code));
    const files = [`payload-v${code}.dll`, `payload-v${code}.manifest.json`, "ark_symbols.bin"];
    const pinned = files.every((f) => r.assets.some((a) => a.name === f && a.digest?.startsWith("sha256:")));
    if (published && pinned && (best === null || code > best)) best = code;
  }
  return best;
}

/** Pure: the swap line for `from -> to` in loader log text. */
export function swapped(log: string, from: number, to: number): boolean {
  return log.includes(`loader: hot-swapped payload v${from} -> v${to} `);
}

function arg(args: string[], flag: string): string | undefined {
  const i = args.indexOf(flag);
  return i >= 0 ? args[i + 1] : undefined;
}

function waitForLog(log: string, offset: number, done: (text: string) => boolean, timeoutS: number): Promise<boolean> {
  return new Promise((resolveP) => {
    const check = () => {
      if (done(readFileSync(log, "utf8").slice(offset))) finish(true);
    };
    const watcher = watch(log, () => check());
    const timer = setTimeout(() => finish(false), timeoutS * 1000);
    function finish(ok: boolean) {
      clearTimeout(timer);
      watcher.close();
      resolveP(ok);
    }
    check();
  });
}

async function main(args: string[]): Promise<number> {
  const at = arg(args, "--at") ?? "menu";
  const joinAddr = arg(args, "--join");
  const off = args.includes("--off");
  const settleS = Number(arg(args, "--settle") ?? 30);
  const slot = (arg(args, "--slot") ?? "rig-1") as RigSlotName;
  if (!RIG_SLOTS.includes(slot)) throw new Error(`--slot must be one of ${RIG_SLOTS.join(", ")}`);
  const dll = readFileSync(resolve(arg(args, "--dll") ?? join(root, "target", "release", "ark_payload.dll")));

  const rels = JSON.parse(Bun.spawnSync(["gh", "api", `repos/${REPO}/releases?per_page=20`]).stdout.toString()) as Rel[];
  const to = publishedCode(rels);
  if (!to) throw new Error("no published payload release with pinned files on GitHub");
  const from = to - 1;
  const lease = await acquireOrWait(arg(args, "--owner") ?? "live-update", 3600, { slot, wait: true, waitTimeoutS: 3600 });
  // Other agents re-stage their own builds into shared slots: put this build's loader + payload in.
  if (args.includes("--no-install")) down(lease);
  else install(lease);
  const win64 = lease.paths.win64;
  const pdir = join(win64, "ark-payload");
  const log = join(win64, "ark-render.log");

  // This build as the only payload, one code below the published one.
  const { loadSigningKey, buildSignedManifest } = await import("../../ark-render/tools/publish-client-dll.ts");
  const { priv, pub } = loadSigningKey();
  for (const f of readdirSync(pdir)) {
    // Payload files stay (the install receipt lists some); the loader boots what state.json names.
    if (/^(ark_symbols-[0-9a-f]+\.bin|swap-now\.txt|state\.json)$/.test(f)) rmSync(join(pdir, f), { force: true });
  }
  const manifest = buildSignedManifest(dll, from, `live-update accept from ${versionLabel(from)}`, priv, pub);
  writeAtomic(join(pdir, `payload-v${from}.dll`), dll);
  writeAtomic(join(pdir, `payload-v${from}.manifest.json`), `${JSON.stringify(manifest)}\n`);
  writeAtomic(join(pdir, "state.json"), `${JSON.stringify({ highest_version: from, active_version: from, prev_version: 0, pending_probe: 0, failed_versions: [] })}\n`);
  // A previous run left the release's table in Win64: give this build its own back (as `openark dev` does).
  const { exportSymbols } = await import("../../ark-render/tools/symbols.ts");
  const { arkWin64Dir } = await import("../../ark-render/tools/lib/env.ts");
  const table = join(root, "target", "dev-symbols", `${slot}-live-update.bin`);
  mkdirSync(join(root, "target", "dev-symbols"), { recursive: true });
  console.log(`[live-update] ${exportSymbols(table, arkWin64Dir(), join(win64, "ShooterGame.exe"))}`);
  writeAtomic(join(win64, "ark_symbols.bin"), readFileSync(table));
  recordInReceipt(win64, "ark_symbols.bin", readFileSync(table));
  openark(["update", "auto", "--set", "off"], [0], undefined, lease);
  console.log(`[live-update] ${slot}: ${versionLabel(from)} (this build, ${manifest.sha256.slice(0, 12)}) staged; GitHub has ${versionLabel(to)}`);

  const offset = existsSync(log) ? statSync(log).size : 0;
  const pid = at === "world" && !joinAddr ? up(lease, 900, ["--map", "TheIsland"], lease.paths.desktop, false) : up(lease, 600);
  const game = (...a: string[]) => openark(["game", ...a, "--pid", String(pid)], [0], undefined, lease);
  if (joinAddr) {
    game("join", joinAddr);
    game("wait", "world", "--timeout", "900");
    openark(["game", "spawn", "--pid", String(pid)], [0, 1], undefined, lease);
  } else if (at === "world") {
    game("wait", "world", "--timeout", "900");
  }
  const where = joinAddr ? `testmap ${joinAddr}` : at;
  if (!(await waitForLog(log, offset, (t) => t.includes(`payload v${from} active`), 60))) throw new Error(`v${from} never went active (see ${log})`);

  if (off) {
    const saidOff = await waitForLog(log, offset, (t) => t.includes("live update: off"), 120);
    const moved = await waitForLog(log, offset, (t) => swapped(t, from, to), 120);
    const pass = saidOff && !moved;
    console.log(`[live-update] opt-out at ${where}: logged off=${saidOff}, swapped=${moved} -> ${pass ? "PASS" : "FAIL"}`);
    down(lease);
    openark(["update", "auto", "--set", "on"], [0], undefined, lease);
    return pass ? 0 : 1;
  }

  const t0 = Date.now();
  const diag = join(win64, "ark-render-diag.jsonl");
  const diagOffset = existsSync(diag) ? statSync(diag).size : 0;
  openark(["update", "auto", "--set", "on"], [0], undefined, lease);
  const ok = await waitForLog(log, offset, (t) => swapped(t, from, to), 300);
  const tail = readFileSync(log, "utf8").slice(offset).split(/\r?\n/).filter((l) => /live update:|hot-swap|rollback|REFUSED/.test(l));
  for (const l of tail.slice(-8)) console.log(`  ${l}`);
  if (!ok) {
    console.log(`[live-update] at ${where}: no swap to ${versionLabel(to)} in 300 s -> FAIL`);
    return 1;
  }
  const secs = ((Date.now() - t0) / 1000).toFixed(1);
  const s = await settle(win64, diagOffset, t0, settleS);
  console.log(`[live-update] at ${where}: ${versionLabel(from)} -> ${versionLabel(to)} live ${secs} s after Live updates went on, then ${s.kind} for ${settleS} s -> ${s.kind === "ok" ? "PASS" : "FAIL"}`);
  return s.kind === "ok" ? 0 : 1;
}

if (import.meta.main) {
  try {
    process.exit(await main(process.argv.slice(2)));
  } catch (e) {
    console.error(e instanceof Error ? e.message : String(e));
    process.exit(1);
  }
}

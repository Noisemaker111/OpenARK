#!/usr/bin/env bun
// Payload hot-swap soak on a rig slot: swap the payload N times in a row on one screen and
// count crashes, so "a live update never crashes the game" is a number, not a hope (Stage 86, 94).
//
//   bun tools/accept/swap-soak.ts --where <screen>[,<screen>...] [--swaps 20] [--slot rig-1] [--dll <ark_payload.dll>]
//                                 [--settle 8] [--map TheIsland] [--owner <who>] [--ttl <s>] [--bad] [--install]
//
// Several screens run in one process under one lease (it waits for the slot; --install puts this
// build's loader + payload in first), with --bad before each screen's swaps.
//
// Screens (SCREENS): `menu` (leaves the hosted game: the screen a hot swap crashed on,
// Dump-991477520), `world` (the hosted game), `inventory` (the inventory hub open), `fight` (god
// mode with summoned raptors on the player, re-summoned every 5 swaps), `loading` (each swap is
// staged as a map reload starts, so it lands on the first frame of the new world).
// The rig slot must hold a matched loader + payload (`bun tools/accept/rig.ts install`). The soak
// starts the slot's ARK as a listen host on --map when it isn't running. Each swap signs the dll
// (default target/release/ark_payload.dll) under the running version code and alternates it with
// a copy padded past its PE image (padded first: the slot runs the plain build), so every trigger
// carries new bytes and the loader swaps for
// real. After each swap it follows the game for --settle seconds; a crash file, a rollback or ARK
// exiting ends the soak (and closes the slot's ARK, which otherwise hangs in its crash handler).
// --bad first stages a deliberately broken payload (a signed DLL without the payload exports):
// the loader must fail its activation, roll back to the running payload and keep the game up;
// the good swaps follow. Exit 0 only when every swap went live and nothing crashed.
import { existsSync, readFileSync, statSync, watch } from "node:fs";
import { join, resolve } from "node:path";
import { crashReport, settle, waitForSwap, writeAtomic } from "../dev.ts";
import { acquireOrWait, down, install, openark, rigPid, up } from "./rig.ts";
import { RIG_SLOTS, type RigSlotName } from "./lease.ts";

const root = resolve(import.meta.dir, "..", "..");

export const SCREENS = ["menu", "world", "inventory", "fight", "loading"] as const;
export type Screen = (typeof SCREENS)[number];

/** Pure: the version code the running loader has active, from its ark-render.log text. */
export function activeCode(log: string): number | null {
  let code: number | null = null;
  for (const line of log.split(/\r?\n/)) {
    const m = line.match(/loader: payload v(\d+) active/) ?? line.match(/loader: hot-swapped payload v\d+ -> v(\d+)/);
    if (m) code = Number(m[1]);
  }
  return code;
}

/** Pure: the bytes for swap `i`: the dll, or the dll plus an overlay pad (ignored by LoadLibrary). */
export function swapBytes(dll: Buffer, i: number): Buffer {
  return i % 2 === 0 ? dll : Buffer.concat([dll, Buffer.alloc(16)]);
}

export type BadOutcome = "rolled-back" | "no-rollback" | "pending";

/** Pure: what a deliberately bad payload did, from the log text after its trigger. */
export function badOutcome(log: string, code: number): BadOutcome {
  if (log.includes(`-> v${code} (sha256`)) return "no-rollback";
  // The rollback line follows the FAILED line once the old payload is active again (~1.6 s).
  const failed = log.indexOf(`loader: hot-swap to v${code} FAILED`);
  return failed >= 0 && /loader: rollback to payload v\d+ succeeded/.test(log.slice(failed)) ? "rolled-back" : "pending";
}

/** Follows the log from `offset` until the bad payload's outcome is known or `timeoutS` passes. */
function waitForBad(log: string, offset: number, code: number, timeoutS: number): Promise<BadOutcome> {
  return new Promise((resolveP) => {
    const check = () => {
      const o = badOutcome(readFileSync(log, "utf8").slice(offset), code);
      if (o !== "pending") finish(o);
    };
    const watcher = watch(log, () => check());
    const timer = setTimeout(() => finish("pending"), timeoutS * 1000);
    function finish(o: BadOutcome) {
      clearTimeout(timer);
      watcher.close();
      resolveP(o);
    }
    check();
  });
}

function arg(args: string[], flag: string): string | undefined {
  const i = args.indexOf(flag);
  return i >= 0 ? args[i + 1] : undefined;
}

async function main(args: string[]): Promise<number> {
  const screens = (arg(args, "--where") ?? "").split(",").filter(Boolean) as Screen[];
  if (!screens.length || screens.some((w) => !SCREENS.includes(w))) {
    console.error(`usage: swap-soak --where <${SCREENS.join("|")}>[,...] [--swaps 20] [--slot rig-1] [--dll <path>] [--settle 8] [--map TheIsland] [--bad] [--install]`);
    return 2;
  }
  const swaps = Number(arg(args, "--swaps") ?? 20);
  const settleS = Number(arg(args, "--settle") ?? 8);
  const map = arg(args, "--map") ?? "TheIsland";
  const slot = (arg(args, "--slot") ?? "rig-1") as RigSlotName;
  if (!RIG_SLOTS.includes(slot)) throw new Error(`--slot must be one of ${RIG_SLOTS.join(", ")}`);
  const dllPath = resolve(arg(args, "--dll") ?? join(root, "target", "release", "ark_payload.dll"));
  const dll = readFileSync(dllPath);
  // One lease for every screen: other agents take a free slot between runs and re-stage it.
  const lease = await acquireOrWait(arg(args, "--owner") ?? "swap-soak", Number(arg(args, "--ttl") ?? 7200), { slot, wait: true, waitTimeoutS: 3600 });
  if (args.includes("--install")) install(lease);
  const win64 = lease.paths.win64;
  const log = join(win64, "ark-render.log");

  let pid = rigPid(slot);
  if (!pid) {
    // A --map launch loads straight into the hosted world; it never shows the main menu.
    pid = up(lease, 600, ["--map", map], lease.paths.desktop, false);
  }
  // The lease stays with this process (not the ARK pid), so the next soak on this slot takes it
  // over from a dead holder while the slot's ARK keeps running.
  const game = (...a: string[]) => openark(["game", ...a, "--pid", String(pid)], [0], undefined, lease);
  const tryGame = (...a: string[]) => openark(["game", ...a, "--pid", String(pid)], [0, 1], undefined, lease);
  const summon = () => {
    for (let k = 0; k < 3; k++) tryGame("console", "cheat summon Raptor_Character_BP_C");
  };
  const { loadSigningKey, buildSignedManifest } = await import("../../ark-render/tools/publish-client-dll.ts");
  const { priv, pub } = loadSigningKey();
  const pdir = join(win64, "ark-payload");
  const diagFile = join(win64, "ark-render-diag.jsonl");
  const stageBytes = (bytes: Buffer, code: number, note: string) => {
    const manifest = buildSignedManifest(bytes, code, note, priv, pub);
    writeAtomic(join(pdir, `payload-v${code}.dll`), bytes);
    writeAtomic(join(pdir, `payload-v${code}.manifest.json`), `${JSON.stringify(manifest)}\n`);
    writeAtomic(join(pdir, "swap-now.txt"), `${code}\n`);
    return manifest.sha256.slice(0, 12);
  };
  let atMenu = false;
  const results: string[] = [];

  for (const where of screens) {
    if (where === "menu") {
      if (!atMenu) {
        // `disconnect` works from any in-world screen (goto has no edge from character creation).
        game("disconnect");
        game("wait", "menu", "--timeout", "300");
        atMenu = true;
      }
    } else {
      if (atMenu) {
        tryGame("console", `open ${map}?listen`);
        atMenu = false;
      }
      game("wait", "world", "--timeout", "900");
      tryGame("spawn");
    }
    if (where === "inventory") game("action", "inventory");
    if (where === "fight") {
      tryGame("console", "cheat god");
      summon();
    }
    console.log(`[soak] ${slot} pid ${pid} at ${where}; ${swaps} swaps of ${dllPath} (${(dll.length / 1048576).toFixed(1)} MiB)`);

    if (args.includes("--bad")) {
      const code = activeCode(readFileSync(log, "utf8"));
      if (!code) throw new Error(`no active payload version in ${log}`);
      // A DLL without the payload exports: LoadLibrary succeeds, activation must not.
      const bad = readFileSync(join(process.env.SystemRoot ?? "C:\\Windows", "System32", "version.dll"));
      const offset = statSync(log).size;
      const diagOffset = existsSync(diagFile) ? statSync(diagFile).size : 0;
      const stagedAt = Date.now();
      stageBytes(bad, code, "soak bad payload");
      const outcome = await waitForBad(log, offset, code, 120);
      // The bad bytes sit at payload-v<code>.dll now; put this build back so a later boot loads it.
      const good = buildSignedManifest(dll, code, "soak restore after bad payload", priv, pub);
      writeAtomic(join(pdir, `payload-v${code}.dll`), dll);
      writeAtomic(join(pdir, `payload-v${code}.manifest.json`), `${JSON.stringify(good)}\n`);
      // The rollback is the expected path; what must not happen is a crash or ARK exiting.
      const s = await settle(win64, diagOffset, stagedAt, settleS);
      const stayedUp = s.kind === "ok" || s.kind === "rollback";
      console.log(`[soak] ${where}: bad payload ${outcome}; game after: ${stayedUp ? "up" : s.kind}`);
      results.push(`${where} bad payload: ${outcome}, game ${stayedUp ? "up" : s.kind}`);
      if (outcome !== "rolled-back" || !stayedUp) {
        if (s.kind === "crash") console.log(crashReport(win64) ?? s.files.join(", "));
        down(lease);
        console.log(`[soak] ${results.join("; ")} -> FAILED`);
        return 1;
      }
    }

    let live = 0;
    for (let i = 0; i < swaps; i++) {
      const code = activeCode(readFileSync(log, "utf8"));
      if (!code) throw new Error(`no active payload version in ${log}`);
      if (where === "fight" && i > 0 && i % 5 === 0) summon();
      const offset = statSync(log).size;
      const diagOffset = existsSync(diagFile) ? statSync(diagFile).size : 0;
      const stagedAt = Date.now();
      if (where === "loading") tryGame("console", `open ${map}?listen`);
      const sha12 = stageBytes(swapBytes(dll, i + 1), code, `soak ${i + 1}/${swaps}`);
      const p = await waitForSwap(log, offset, code, sha12, where === "loading" ? 900 : 120);
      const r = p.result;
      if (!r || r.kind !== "active") {
        const s = await settle(win64, diagOffset, stagedAt, 1);
        console.log(`[soak] swap ${i + 1}: ${r ? `${r.kind}: ${"why" in r ? r.why : ""}` : "no result in time"}; after: ${s.kind}`);
        if (s.kind === "crash") console.log(crashReport(win64) ?? s.files.join(", "));
        break;
      }
      if (where === "loading") tryGame("wait", "world", "--timeout", "600");
      const s = await settle(win64, diagOffset, stagedAt, settleS);
      if (s.kind !== "ok") {
        console.log(`[soak] swap ${i + 1}: live in ${r.ms} ms, then ${s.kind}${"files" in s ? ` ${s.files.join(", ")}` : ""}${"why" in s ? ` ${s.why}` : ""}`);
        if (s.kind === "crash") console.log(crashReport(win64) ?? "");
        break;
      }
      live++;
      console.log(`[soak] ${where} swap ${i + 1}/${swaps}: v${code} ${sha12} live in ${r.ms} ms (${r.hooks} hooks), no crash in ${settleS} s`);
    }
    results.push(`${where}: ${live}/${swaps} swaps live`);
    if (live < swaps) {
      // A crashed ARK sits in its crash handler holding the slot; close it so the next run starts clean.
      down(lease);
      console.log(`[soak] ${results.join("; ")} -> FAILED (see above)`);
      return 1;
    }
  }
  console.log(`[soak] ${results.join("; ")} -> 0 crashes`);
  return 0;
}

if (import.meta.main) {
  try {
    process.exit(await main(process.argv.slice(2)));
  } catch (e) {
    console.error(e instanceof Error ? e.message : String(e));
    process.exit(1);
  }
}

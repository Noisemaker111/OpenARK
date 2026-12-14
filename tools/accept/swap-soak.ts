#!/usr/bin/env bun
// Payload hot-swap soak on a rig slot: swap the payload N times in a row on one screen and
// count crashes, so "a live update never crashes the game" is a number, not a hope (Stage 86).
//
//   bun tools/accept/swap-soak.ts --where menu|world [--swaps 20] [--slot rig-1] [--dll <ark_payload.dll>]
//                                 [--settle 8] [--map TheIsland] [--owner <who>] [--ttl <s>]
//
// The rig slot must hold a matched loader + payload (`bun tools/accept/rig.ts install`). The soak
// starts the slot's ARK as a listen host on --map when it isn't running, then goes to the screen:
// `world` stays in the hosted game; `menu` leaves it for the main menu (the screen a hot swap
// crashed on: Dump-991477520). Each swap signs the dll (default target/release/ark_payload.dll)
// under the running version code and alternates it with a copy padded past its PE image, so
// every trigger carries new bytes and the loader swaps for real. After each swap it follows the
// game for --settle seconds; a crash file, a rollback or ARK exiting ends the soak (and closes
// the slot's ARK, which otherwise hangs in its crash handler).
// Exit 0 only when every swap went live and nothing crashed.
import { existsSync, readFileSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { crashReport, settle, waitForSwap, writeAtomic } from "../dev.ts";
import { acquire, down, openark, rigPid, up } from "./rig.ts";
import { RIG_SLOTS, type RigSlotName } from "./lease.ts";

const root = resolve(import.meta.dir, "..", "..");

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

function arg(args: string[], flag: string): string | undefined {
  const i = args.indexOf(flag);
  return i >= 0 ? args[i + 1] : undefined;
}

async function main(args: string[]): Promise<number> {
  const where = arg(args, "--where");
  if (where !== "menu" && where !== "world") {
    console.error("usage: swap-soak --where menu|world [--swaps 20] [--slot rig-1] [--dll <path>] [--settle 8] [--map TheIsland]");
    return 2;
  }
  const swaps = Number(arg(args, "--swaps") ?? 20);
  const settleS = Number(arg(args, "--settle") ?? 8);
  const map = arg(args, "--map") ?? "TheIsland";
  const slot = (arg(args, "--slot") ?? "rig-1") as RigSlotName;
  if (!RIG_SLOTS.includes(slot)) throw new Error(`--slot must be one of ${RIG_SLOTS.join(", ")}`);
  const dllPath = resolve(arg(args, "--dll") ?? join(root, "target", "release", "ark_payload.dll"));
  const dll = readFileSync(dllPath);
  const lease = acquire(arg(args, "--owner") ?? "swap-soak", Number(arg(args, "--ttl") ?? 3600), { slot });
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
  if (where === "menu") {
    // `disconnect` works from any in-world screen (goto has no edge from character creation).
    game("disconnect");
    game("wait", "menu", "--timeout", "300");
  } else {
    game("wait", "world", "--timeout", "600");
  }
  console.log(`[soak] ${slot} pid ${pid} at ${where}; ${swaps} swaps of ${dllPath} (${(dll.length / 1048576).toFixed(1)} MiB)`);

  const { loadSigningKey, buildSignedManifest } = await import("../../ark-render/tools/publish-client-dll.ts");
  const { priv, pub } = loadSigningKey();
  const pdir = join(win64, "ark-payload");
  let live = 0;
  for (let i = 0; i < swaps; i++) {
    const code = activeCode(readFileSync(log, "utf8"));
    if (!code) throw new Error(`no active payload version in ${log}`);
    const bytes = swapBytes(dll, i);
    const manifest = buildSignedManifest(bytes, code, `soak ${i + 1}/${swaps}`, priv, pub);
    const sha12 = manifest.sha256.slice(0, 12);
    const offset = statSync(log).size;
    const diagFile = join(win64, "ark-render-diag.jsonl");
    const diagOffset = existsSync(diagFile) ? statSync(diagFile).size : 0;
    const stagedAt = Date.now();
    writeAtomic(join(pdir, `payload-v${code}.dll`), bytes);
    writeAtomic(join(pdir, `payload-v${code}.manifest.json`), `${JSON.stringify(manifest)}\n`);
    writeAtomic(join(pdir, "swap-now.txt"), `${code}\n`);
    const p = await waitForSwap(log, offset, code, sha12, 120);
    const r = p.result;
    if (!r || r.kind !== "active") {
      const s = await settle(win64, diagOffset, stagedAt, 1);
      console.log(`[soak] swap ${i + 1}: ${r ? `${r.kind}: ${"why" in r ? r.why : ""}` : "no result in 120 s"}; after: ${s.kind}`);
      if (s.kind === "crash") console.log(crashReport(win64) ?? s.files.join(", "));
      break;
    }
    const s = await settle(win64, diagOffset, stagedAt, settleS);
    if (s.kind !== "ok") {
      console.log(`[soak] swap ${i + 1}: live in ${r.ms} ms, then ${s.kind}${"files" in s ? ` ${s.files.join(", ")}` : ""}${"why" in s ? ` ${s.why}` : ""}`);
      if (s.kind === "crash") console.log(crashReport(win64) ?? "");
      break;
    }
    live++;
    console.log(`[soak] swap ${i + 1}/${swaps}: v${code} ${sha12} live in ${r.ms} ms (${r.hooks} hooks), no crash in ${settleS} s`);
  }
  const crashed = live < swaps;
  // A crashed ARK sits in its crash handler holding the slot; close it so the next run starts clean.
  if (crashed) down(lease);
  console.log(`[soak] ${where}: ${live}/${swaps} swaps live, ${crashed ? "FAILED (see above)" : "0 crashes"}`);
  return crashed ? 1 : 0;
}

if (import.meta.main) {
  try {
    process.exit(await main(process.argv.slice(2)));
  } catch (e) {
    console.error(e instanceof Error ? e.message : String(e));
    process.exit(1);
  }
}

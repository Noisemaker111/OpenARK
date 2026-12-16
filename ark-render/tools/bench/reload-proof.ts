#!/usr/bin/env bun
// reload-proof.ts: reload desync in numbers, from a real game. The Wine client on the VPS joins its own
// testmap through a delayed network (`-arknetlag`) with this checkout's payload, fires and reloads a
// crossbow and a longneck against a wild creature, and reports what the player lived (the payload's
// `reload` events: animation, time left empty after it, clicks lost, double reloads) next to what the
// server did (weapon-sync.json: shots and reloads taken at once, late, or refused for good).
//
//   bun tools/bench/reload-proof.ts [--lag 150,30] [--livemods <so on the VPS>] [--rounds 30] [--no-build] [--keep]
//
// Refuses to start under 20 GB free on the VPS. The testmap has no wild dinos (the script spawns its target).
// Without --livemods the testmap runs the live server library (the "before"); with it, that build.
// The client runs from a private copy of the Wine game folder (game-reload-proof, a 54 MB symlink
// farm) holding this payload signed as v900, so the shared slots other runs use never see it.
// Evidence: target/bench/reload-proof/<stamp>/ (client diag, bench results, server weapon-sync, summary.json).
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { WINCLIENT, WINCLIENT_TS } from "../lib/env.ts";
import { ARK_BIN, REPO, shQuote, sshRun, TARGET_DIR } from "../lib/ssh.ts";

const TM = "reload-proof";
const GAME = `${WINCLIENT}/game-reload-proof`;
/** The private payload's version: above any release, so the loader keeps it over the server's. */
const CODE = 900;
/** Free memory the box must have before this starts a testmap and a client next to the live maps. */
const MIN_AVAIL_MB = 20_000;
const BP = (p: string) => `"Blueprint'/Game/PrimalEarth/${p}'"`;

/** The bench script the client runs after joining (winclient.ts prepends the join and EnableCheats). */
export function benchScript(rounds: number): string {
  const give = (path: string, n: number) => `cmd cheat GiveItem ${BP(path)} ${n} 0 0`;
  return [
    "spawn",
    // Again in the body: winclient's prepended EnableCheats lands on character creation and
    // does not stick to the spawned character's controller, so every cheat below silently
    // no-ops without this (live Dec 14: attach-ammo found no crossbow after the GiveItems).
    "cmd EnableCheats {admin-password}",
    "cmd cheat SetGodMode true",
    "cmd cheat SetInfiniteStats true",
    "cmd cheat SetTimeOfDay 12:00",
    "cmd cheat LeaveMeAlone",
    "drop-all",
    "wait 1",
    give("CoreBlueprints/Weapons/PrimalItem_WeaponCrossbow.PrimalItem_WeaponCrossbow", 1),
    give("CoreBlueprints/Weapons/PrimalItemAmmo_ArrowTranq.PrimalItemAmmo_ArrowTranq", rounds * 3),
    give("CoreBlueprints/Weapons/PrimalItem_WeaponOneShotRifle.PrimalItem_WeaponOneShotRifle", 1),
    give("CoreBlueprints/Weapons/PrimalItemAmmo_TranqDart.PrimalItemAmmo_TranqDart", rounds * 3),
    `cmd cheat SpawnDino ${BP("Dinos/Sauropod/Sauropod_Character_BP.Sauropod_Character_BP")} 800 0 0 150`,
    "wait 2",
    "attach-ammo ArrowTranq WeaponCrossbow",
    "wait 1",
    "equip WeaponCrossbow:WeapCrossbow",
    "wait 1",
    "weapon-state",
    `shoot-reload ${rounds} 500 0.08 0.02 Sauropod kite`,
    "weapon-state",
    // A fresh target for the longneck: the kiting phase can torpor, kill or strand the first
    // sauropod kilometres away, and the longneck phase then never lands its teleports.
    `cmd cheat SpawnDino ${BP("Dinos/Sauropod/Sauropod_Character_BP.Sauropod_Character_BP")} 800 0 0 150`,
    "wait 2",
    "equip Fists",
    "wait 1",
    "attach-ammo TranqDart WeaponOneShotRifle",
    "wait 1",
    "equip WeaponOneShotRifle:WeapOneShotRifle",
    "wait 1",
    "weapon-state",
    `shoot-reload ${rounds} 500 0.08 0.02 Sauropod`,
    "weapon-state",
    "quit",
    "",
  ].join("\n");
}

type Ev = { kind: string; [k: string]: unknown };

export interface Summary {
  lag: string;
  prediction_on: boolean;
  client: { reloads: number; ready: number; dead: number; dead_mean_ms: number; dead_p50_ms: number; dead_max_ms: number; fire_lost: number; restarts: number; stuck: number; predicted: number; overruled: number; refused: number };
  bench: Record<string, string>[];
  server: Record<string, number> | null;
}

/** Numbers from the client's diag log, its bench results and the server's weapon-sync.json. */
export function summarize(lag: string, diag: string, results: string, server: string): Summary {
  const evs: Ev[] = diag.split("\n").flatMap((l) => {
    try {
      return l.trim() ? [JSON.parse(l) as Ev] : [];
    } catch {
      return [];
    }
  });
  const reloads = evs.filter((e) => e.kind === "reload");
  const ready = reloads.filter((e) => e.outcome === "Ready");
  const dead = ready.map((e) => Number(e.dead_ms)).sort((a, b) => a - b);
  const sum = (k: string) => reloads.reduce((n, e) => n + Number(e[k] ?? 0), 0);
  const bench = results
    .split("\n")
    .filter((l) => l.startsWith("result name=shoot_reload"))
    .map((l) => Object.fromEntries(l.trim().split(/\s+/).slice(1).map((kv) => kv.split("=") as [string, string])));
  let srv: Record<string, number> | null = null;
  try {
    srv = server.trim() ? (JSON.parse(server) as Record<string, number>) : null;
  } catch {
    srv = null;
  }
  return {
    lag,
    prediction_on: evs.some((e) => e.kind === "reload_prediction" && (e as { msg?: string }).msg === "on"),
    client: {
      reloads: reloads.length,
      ready: ready.length,
      dead: dead.filter((d) => d >= 50).length,
      dead_mean_ms: dead.length ? Math.round(dead.reduce((a, b) => a + b, 0) / dead.length) : 0,
      dead_p50_ms: dead[Math.floor(dead.length / 2)] ?? 0,
      dead_max_ms: dead[dead.length - 1] ?? 0,
      fire_lost: sum("fire_lost"),
      restarts: sum("restarts"),
      stuck: reloads.filter((e) => e.outcome === "Stuck").length,
      predicted: reloads.filter((e) => e.predicted === true).length,
      overruled: evs.filter((e) => e.kind === "reload_overruled").length,
      refused: evs.filter((e) => e.kind === "reload_refused").length,
    },
    bench,
    server: srv,
  };
}

function say(s: string) {
  console.log(`[reload-proof] ${s}`);
}

/** The run dir a client run created, given the newest-before listing and the after listing
 * (both `ls -td` output, newest first). A client that dies before creating its run dir must
 * never let the bench summarize the previous run's leftover evidence (live Dec 14). */
export function pickRunDir(before: string, after: string): string | null {
  const prev = before.trim();
  for (const line of after.split("\n")) {
    const dir = line.trim();
    if (dir && dir !== prev) return dir;
  }
  return null;
}

async function run(cmd: string, what: string, stream = false): Promise<string> {
  const r = await sshRun(cmd, { capture: !stream, onOutput: stream ? (c) => process.stdout.write(c) : undefined });
  if (r.status !== 0) throw new Error(`${what} failed (exit ${r.status}):\n${String(r.stdout ?? "").slice(-2000)}`);
  return String(r.stdout ?? "");
}

async function main(argv: string[]): Promise<number> {
  const opt = (n: string) => (argv.includes(n) ? argv[argv.indexOf(n) + 1] : undefined);
  const lag = opt("--lag") ?? "150,30";
  const rounds = Number(opt("--rounds") ?? 30);
  const livemods = opt("--livemods");
  const stamp = new Date().toISOString().replace(/[:T]/g, "-").slice(0, 19);
  const out = join(TARGET_DIR, "bench", "reload-proof", `${stamp}${livemods ? "-after" : "-before"}`);
  mkdirSync(out, { recursive: true });

  if (!argv.includes("--no-build")) {
    say("build ark-render (release)");
    const p = Bun.spawnSync(["cargo.exe", "build", "--release", "-p", "ark-render", "--color", "never"], { cwd: REPO, stdout: "pipe", stderr: "pipe" });
    if (p.exitCode !== 0) throw new Error(`cargo build failed:\n${p.stderr.toString().slice(-3000)}`);
  }
  const dll = readFileSync(join(TARGET_DIR, "release", "ark_payload.dll"));
  const { loadSigningKey, buildSignedManifest } = await import("../publish-client-dll.ts");
  const { priv, pub } = loadSigningKey();
  const sha = Bun.spawnSync(["git", "rev-parse", "--short", "HEAD"], { cwd: REPO }).stdout.toString().trim();
  const manifest = buildSignedManifest(dll, CODE, `reload-proof ${sha}`, priv, pub);
  say(`payload v${CODE} ${manifest.sha256.slice(0, 12)} (${(dll.length / 1048576).toFixed(1)} MiB)`);

  const pdir = `${GAME}/ShooterGame/Binaries/Win64/ark-payload`;
  await run(`rm -rf ${GAME}.new && cp -a ${WINCLIENT}/game ${GAME}.new && rm -rf ${GAME} && mv ${GAME}.new ${GAME} && mkdir -p ${pdir}`, "private game copy");
  await sshRun(`cat > ${pdir}/payload-v${CODE}.dll`, { input: dll });
  await sshRun(`cat > ${pdir}/payload-v${CODE}.manifest.json`, { input: `${JSON.stringify(manifest)}\n` });
  await sshRun(`cat > ${pdir}/state.json`, { input: JSON.stringify({ highest_version: CODE, active_version: CODE, prev_version: 0, pending_probe: 0, failed_versions: [] }) });

  const ark = (...a: string[]) => [ARK_BIN, ...a].map(shQuote).join(" ");
  await sshRun(`${ark("testmap", "down", TM)} >/dev/null 2>&1 || true`);
  // A TheIsland testmap plus its Wine client need ~14 GB; the box also runs the live cluster
  // (Dec 13 2026: starting one at too little headroom stalled the whole box, live maps included).
  const availMb = Number((await run("awk '/MemAvailable/ {print int($2/1024)}' /proc/meminfo", "free memory")).trim());
  if (!(availMb >= MIN_AVAIL_MB)) throw new Error(`refusing: the VPS has ${availMb} MB available, under ${MIN_AVAIL_MB} MB for a testmap + client`);
  say(`testmap ${TM} up (TheIsland, ${livemods ? `livemods ${livemods}` : "live server libraries"})`);
  await run(ark("testmap", "up", TM, "--owner", "reload-proof", "--map", "TheIsland", "--mods", "", "--offpc-client", "--no-dinos", ...(livemods ? ["--livemods", livemods] : []), "--wait"), "testmap up");
  try {
    await sshRun(`mkdir -p ${WINCLIENT}/scripts && cat > ${WINCLIENT}/scripts/${TM}.txt`, { input: benchScript(rounds) });
    say(`client: ${rounds} crossbow (kiting) + ${rounds} longneck rounds, uplink delayed ${lag} ms`);
    const runsBefore = await run(`ls -td ${WINCLIENT}/runs/*-${TM}/ 2>/dev/null | head -1`, "runs before");
    const res = await sshRun(`WINCLIENT_GAME=${shQuote(GAME)} bun ${shQuote(WINCLIENT_TS)} run ${shQuote(`${WINCLIENT}/scripts/${TM}.txt`)} ${TM} ${shQuote(`-arknetlag=${lag}`)}`, { onOutput: (c) => process.stdout.write(c) });
    say(`client run exit ${res.status}`);
    const runsAfter = await run(`ls -td ${WINCLIENT}/runs/*-${TM}/ 2>/dev/null`, "find run");
    const runDir = pickRunDir(runsBefore, runsAfter);
    if (!runDir) throw new Error(`client run produced no run dir (exit ${res.status}); refusing to summarize a previous run's evidence`);
    const cat = async (f: string) => String((await sshRun(`cat ${shQuote(f)} 2>/dev/null`, { capture: true })).stdout ?? "");
    const status = JSON.parse(await run(ark("testmap", "status", TM, "--json"), "testmap status")) as { state_dir: string };
    const diag = await cat(`${runDir}ark-render-diag.jsonl`);
    const results = await cat(`${runDir}ark-bench-results.txt`);
    const server = await cat(`${status.state_dir}/weapon-sync.json`);
    writeFileSync(join(out, "ark-render-diag.jsonl"), diag);
    writeFileSync(join(out, "ark-bench-results.txt"), results);
    writeFileSync(join(out, "ark-render.log"), await cat(`${runDir}ark-render.log`));
    writeFileSync(join(out, "weapon-sync.json"), server);
    writeFileSync(join(out, "weapon-sync.jsonl"), await cat(`${status.state_dir}/weapon-sync.jsonl`));
    const s = summarize(lag, diag, results, server);
    writeFileSync(join(out, "summary.json"), `${JSON.stringify(s, null, 2)}\n`);
    console.log(JSON.stringify(s, null, 2));
    say(`evidence ${out}`);
    return res.status === 0 && s.client.reloads > 0 ? 0 : 1;
  } finally {
    if (!argv.includes("--keep")) await sshRun(`${ark("testmap", "down", TM)} >/dev/null 2>&1 || true`);
  }
}

if (import.meta.main) process.exit(await main(process.argv.slice(2)));

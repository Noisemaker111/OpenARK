#!/usr/bin/env bun
// play-proof.ts — Durable, event-driven live play proof via OpenARK.exe (zero polling, zero throwaway scripts).
//
// Usage:
//   bun tools/play-proof.ts <host:qport> [--password <pw>] [--map <name>] [--hold <sec>] [--move] [--out <dir>] [--keep-open]
import { existsSync, mkdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const REPO = resolve(import.meta.dir, "..");

function findOpenArkExe(): string {
  for (const rel of ["target/fast/ark-patcher.exe", "target/release/ark-patcher.exe", "target/debug/ark-patcher.exe"]) {
    const p = join(REPO, rel);
    if (existsSync(p)) return p;
  }
  throw new Error("ark-patcher.exe not found under target/{fast,release,debug}; build installer first");
}

function runExe(exe: string, args: string[], opts: { stdin?: string; timeoutMs?: number } = {}) {
  const r = Bun.spawnSync([exe, ...args], {
    stdout: "pipe",
    stderr: "pipe",
    timeout: opts.timeoutMs ?? 60_000,
    stdin: opts.stdin !== undefined ? new TextEncoder().encode(opts.stdin) : undefined,
  });
  return {
    code: r.exitCode ?? 1,
    stdout: r.stdout.toString().trim(),
    stderr: r.stderr.toString().trim(),
  };
}

function argVal(argv: string[], flag: string): string | undefined {
  const i = argv.indexOf(flag);
  return i >= 0 && i + 1 < argv.length ? argv[i + 1] : undefined;
}

if (import.meta.main) {
  const argv = process.argv.slice(2);
  const server = argv.find((a) => !a.startsWith("-"));
  if (!server) {
    console.error("Usage: bun tools/play-proof.ts <host:qport> [--password <pw>] [--map <Map>] [--hold <sec>] [--move] [--out <dir>] [--keep-open]");
    process.exit(2);
  }
  const password = argVal(argv, "--password");
  const mapName = argVal(argv, "--map");
  const holdSec = Number(argVal(argv, "--hold") ?? "15");
  const doMove = argv.includes("--move");
  const keepOpen = argv.includes("--keep-open");
  const outDir = argVal(argv, "--out") ?? join(REPO, "target", "play-proof");
  mkdirSync(outDir, { recursive: true });

  const exe = findOpenArkExe();
  const joinArgs = ["join", server, "--tiny", "--json"];
  if (password) joinArgs.push("--password-stdin");

  console.log(`[play-proof] join ${server} via ${exe}`);
  const joined = runExe(exe, joinArgs, { stdin: password ? `${password}\n` : undefined, timeoutMs: 60_000 });
  if (joined.code !== 0) {
    console.error(`[play-proof] join failed (exit ${joined.code}): ${joined.stderr || joined.stdout}`);
    process.exit(1);
  }
  const joinMeta = JSON.parse(joined.stdout);
  const pid = String(joinMeta.pid);
  const win64Dir = dirname(String(joinMeta.exe));
  const renderLog = join(win64Dir, "ark-render.log");
  const logStart = existsSync(renderLog) ? statSync(renderLog).size : 0;
  console.log(`[play-proof] launched pid=${pid} install=${joinMeta.install} exe=${joinMeta.exe}`);

  let failed = false;
  try {
    // Event-driven wait for world spawn (zero sleep polling!)
    const waited = runExe(exe, ["game", "wait", "world", "--pid", pid, "--timeout", "180", "--json"], {
      timeoutMs: 190_000,
    });
    if (waited.code !== 0) {
      console.error(`[play-proof] wait world FAILED: ${waited.stderr || waited.stdout}`);
      failed = true;
    } else {
      console.log(`[play-proof] world reached: ${waited.stdout}`);
      // Hold in-world to prove stability (no post-spawn ReceivedBunch / UNetConnection::Close disconnect).
      // Intentional timed soak window; `watch-run` is not applicable to an in-world hold timer.
      if (holdSec > 0) {
        console.log(`[play-proof] holding ${holdSec}s in world...`);
        await Bun.sleep(holdSec * 1000); // # watch-run: ok
      }
      const st1 = runExe(exe, ["game", "state", "--pid", pid, "--json"], { timeoutMs: 15_000 });
      console.log(`[play-proof] state1: ${st1.stdout || st1.stderr}`);
      const ui1 = runExe(exe, ["game", "ui", "--pid", pid, "--json"], { timeoutMs: 15_000 });
      console.log(`[play-proof] ui1: ${(ui1.stdout || ui1.stderr).slice(0, 400)}`);

      const shot1 = join(outDir, "play-proof-1.png");
      const s1 = runExe(exe, ["game", "screenshot", shot1, "--pid", pid, "--json"], { timeoutMs: 25_000 });
      console.log(`[play-proof] shot1: exit=${s1.code} ${s1.stdout || s1.stderr}`);

      if (doMove) {
        const mv = runExe(exe, ["game", "move", "--forward", "1", "--seconds", "2", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        console.log(`[play-proof] move: exit=${mv.code} ${mv.stdout || mv.stderr}`);
        await Bun.sleep(1000); // # watch-run: ok (allow post-move position replication settle)
        const st2 = runExe(exe, ["game", "state", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        console.log(`[play-proof] state2: ${st2.stdout || st2.stderr}`);
        const shot2 = join(outDir, "play-proof-2.png");
        const s2 = runExe(exe, ["game", "screenshot", shot2, "--pid", pid, "--json"], { timeoutMs: 25_000 });
        console.log(`[play-proof] shot2: exit=${s2.code} ${s2.stdout || s2.stderr}`);
      }

      if (mapName) {
        const rcon = Bun.spawnSync(["bun", "tools/openark.ts", "vps", "sh", "--cmd", `ark rcon ${mapName} ListPlayers`], {
          cwd: REPO,
          stdout: "pipe",
          stderr: "pipe",
        });
        console.log(`[play-proof] RCON ListPlayers: ${rcon.stdout.toString().trim()}`);
      }
    }
  } finally {
    if (!keepOpen) {
      const stopped = runExe(exe, ["stop", "--pid", pid, "--force"], { timeoutMs: 15_000 });
      console.log(`[play-proof] stop pid=${pid}: exit=${stopped.code}`);
      await Bun.sleep(1000); // # watch-run: ok (allow ark-render.log flush on process exit)
    }
    if (existsSync(renderLog)) {
      const fresh = readFileSync(renderLog, "utf8").slice(logStart);
      const hits = fresh
        .split(/\r?\n/)
        .filter((l) => /world_spawn|ReceivedBunch|UNetConnection::Close|net_close|failure|livemods|disconnect|buildfix|dino_collision/i.test(l));
      console.log(`[play-proof] key ark-render.log lines (${hits.length}):`);
      for (const h of hits) console.log("  " + h);
      if (hits.some((l) => l.includes("UNetConnection::Close") || l.includes("ReceivedBunch"))) {
        failed = true;
      }
    }
  }
  process.exit(failed ? 1 : 0);
}

#!/usr/bin/env bun
// play-proof.ts — Durable, event-driven live play proof via OpenARK.exe (zero polling, zero throwaway scripts).
//
// Usage:
//   bun tools/play-proof.ts <host:qport> [--password <pw>] [--map <name>] [--hold <sec>] [--move]
//                           [--scenario basic|full-play] [--out <dir>] [--keep-open]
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

interface GameState {
  phase?: string;
  map?: string;
  fps?: number;
  location?: [number, number, number] | null;
  rotation?: [number, number, number] | null;
  player?: { level?: number; engram_points?: number; stats?: unknown[] } | null;
}

function readState(exe: string, pid: string): GameState | null {
  const r = runExe(exe, ["game", "state", "--pid", pid, "--json"], { timeoutMs: 15_000 });
  if (r.code !== 0 || !r.stdout) return null;
  try {
    const j = JSON.parse(r.stdout);
    return (j.state ?? null) as GameState | null;
  } catch {
    return null;
  }
}

function readUiSummary(exe: string, pid: string): string {
  const r = runExe(exe, ["game", "ui", "--pid", pid, "--json"], { timeoutMs: 15_000 });
  if (r.code !== 0 || !r.stdout) return `<ui err: ${r.stderr || r.code}>`;
  try {
    const j = JSON.parse(r.stdout);
    const ui = j.ui ?? {};
    const screen = ui.screen ?? "?";
    const dlg = ui.dialog_text ? ` dialog=${JSON.stringify(ui.dialog_text)}` : "";
    const ctrls = Array.isArray(ui.controls) ? ui.controls.length : 0;
    return `screen=${screen} controls=${ctrls}${dlg}`;
  } catch {
    return r.stdout.slice(0, 200);
  }
}

function distCm(a: [number, number, number] | null | undefined, b: [number, number, number] | null | undefined): number {
  if (!a || !b) return 0;
  return Math.hypot(a[0] - b[0], a[1] - b[1], a[2] - b[2]);
}

function takeShot(exe: string, pid: string, path: string): boolean {
  const r = runExe(exe, ["game", "screenshot", path, "--pid", pid, "--json"], { timeoutMs: 25_000 });
  console.log(`[play-proof] shot ${path}: exit=${r.code}`);
  return r.code === 0;
}

if (import.meta.main) {
  const argv = process.argv.slice(2);
  const server = argv.find((a) => !a.startsWith("-"));
  if (!server) {
    console.error(
      "Usage: bun tools/play-proof.ts <host:qport> [--password <pw>] [--map <Map>] [--hold <sec>] [--move] [--scenario basic|full-play] [--out <dir>] [--keep-open]",
    );
    process.exit(2);
  }
  const password = argVal(argv, "--password");
  const mapName = argVal(argv, "--map");
  const scenario = argVal(argv, "--scenario") ?? "basic";
  const holdSec = Number(argVal(argv, "--hold") ?? (scenario === "full-play" ? "3" : "15"));
  const waitSec = Number(argVal(argv, "--wait-timeout") ?? "420");
  const doMove = argv.includes("--move") || scenario === "full-play";
  const keepOpen = argv.includes("--keep-open");
  const outDir = argVal(argv, "--out") ?? join(REPO, "target", "play-proof");
  mkdirSync(outDir, { recursive: true });

  const exe = findOpenArkExe();
  const joinArgs = ["join", server, "--tiny", "--json"];
  if (password) joinArgs.push("--password-stdin");

  console.log(`[play-proof] scenario=${scenario} join ${server} via ${exe}`);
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
    // Event-driven wait for world spawn (zero sleep polling)
    const waited = runExe(exe, ["game", "wait", "world", "--pid", pid, "--timeout", String(waitSec), "--json"], {
      timeoutMs: (waitSec + 15) * 1000,
    });
    if (waited.code !== 0) {
      console.error(`[play-proof] wait world FAILED: ${waited.stderr || waited.stdout}`);
      failed = true;
    } else {
      console.log(`[play-proof] world reached (${scenario})`);
      if (holdSec > 0) {
        console.log(`[play-proof] holding ${holdSec}s in world...`);
        await Bun.sleep(holdSec * 1000); // # watch-run: ok
      }

      const st0 = readState(exe, pid);
      console.log(
        `[play-proof] spawn state: phase=${st0?.phase} map=${st0?.map} level=${st0?.player?.level} fps=${st0?.fps?.toFixed(1)} pos=${JSON.stringify(st0?.location)} rot=${JSON.stringify(st0?.rotation)}`,
      );
      console.log(`[play-proof] spawn ui: ${readUiSummary(exe, pid)}`);
      takeShot(exe, pid, join(outDir, scenario === "full-play" ? "01-spawn.png" : "play-proof-1.png"));

      if (doMove) {
        if (scenario === "full-play") {
          // Turn toward open beach before walking so we don't test forward input into a base wall.
          const lk = runExe(exe, ["game", "look", "--yaw", "-166", "--pitch", "0", "--pid", pid, "--json"], { timeoutMs: 15_000 });
          console.log(`[play-proof] look open beach: exit=${lk.code}${lk.stderr ? " " + lk.stderr : ""}`);
          await Bun.sleep(400); // # watch-run: ok
        }
        const mv = runExe(exe, ["game", "move", "--forward", "1", "--ms", "2000", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        console.log(`[play-proof] move forward 2s: exit=${mv.code}${mv.stderr ? " " + mv.stderr : ""}`);
        await Bun.sleep(1000); // # watch-run: ok
        const st1 = readState(exe, pid);
        const delta = distCm(st0?.location, st1?.location);
        console.log(
          `[play-proof] after-walk: pos=${JSON.stringify(st1?.location)} delta_cm=${delta.toFixed(1)} fps=${st1?.fps?.toFixed(1)}`,
        );
        takeShot(exe, pid, join(outDir, scenario === "full-play" ? "02-after-walk.png" : "play-proof-2.png"));
        if (scenario === "full-play" && delta < 10.0) {
          console.error(`[play-proof] WALK_FAIL: player moved only ${delta.toFixed(1)} cm after 2s forward input!`);
          failed = true;
        }
      }

      if (scenario === "full-play") {
        // 3. Open player inventory (I), capture UI + screenshot, then close cleanly via Hub close button
        const invOpen = runExe(exe, ["game", "action", "inventory", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        await Bun.sleep(1500); // # watch-run: ok
        console.log(`[play-proof] inventory open: exit=${invOpen.code}${invOpen.stderr ? " " + invOpen.stderr : ""} ui=${readUiSummary(exe, pid)}`);
        takeShot(exe, pid, join(outDir, "03-inventory.png"));
        const invClose = runExe(exe, ["game", "click", "close", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        await Bun.sleep(800); // # watch-run: ok
        console.log(`[play-proof] inventory close: exit=${invClose.code} ui=${readUiSummary(exe, pid)}`);

        // 4. Engrams + hotbar + fire + chat console (in-world, right in front of tamed Pteranodon/Rex!)
        const eng = runExe(exe, ["game", "engrams", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        let engCount = 0;
        try {
          engCount = JSON.parse(eng.stdout)?.engrams?.length ?? 0;
        } catch {}
        console.log(`[play-proof] engrams: exit=${eng.code} count=${engCount}`);
        const hb = runExe(exe, ["game", "action", "hotbar:0", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        const fire = runExe(exe, ["game", "action", "fire", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        const chat = runExe(exe, ["game", "console", "say OpenARK full-play proof", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        console.log(`[play-proof] hotbar0=${hb.code} fire=${fire.code} chat=${chat.code}`);
        await Bun.sleep(800); // # watch-run: ok
        takeShot(exe, pid, join(outDir, "04-actions.png"));

        // 5. Aim directly at tamed Pteranodon in front of us and open its remote inventory (F)
        runExe(exe, ["game", "look", "--yaw", "-145", "--pitch", "-8", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        await Bun.sleep(400); // # watch-run: ok
        const accDino = runExe(exe, ["game", "console", "AccessInventory", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        await Bun.sleep(1200); // # watch-run: ok
        console.log(`[play-proof] AccessInventory(dino): exit=${accDino.code} ui=${readUiSummary(exe, pid)}`);
        takeShot(exe, pid, join(outDir, "05-remote-inv.png"));
        if (readUiSummary(exe, pid).includes("inventory")) {
          runExe(exe, ["game", "click", "close", "--pid", pid, "--json"], { timeoutMs: 15_000 });
          await Bun.sleep(600); // # watch-run: ok
        }

        // 6. Walk back onto base foundation, aim right at the green storage containers, and test AccessInventory + Use
        runExe(exe, ["game", "look", "--yaw", "14", "--pitch", "-8", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        await Bun.sleep(400); // # watch-run: ok
        runExe(exe, ["game", "move", "--forward", "1", "--ms", "1800", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        await Bun.sleep(600); // # watch-run: ok
        runExe(exe, ["game", "look", "--yaw", "68", "--pitch", "-24", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        await Bun.sleep(400); // # watch-run: ok
        const accBox = runExe(exe, ["game", "console", "AccessInventory", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        await Bun.sleep(1200); // # watch-run: ok
        console.log(`[play-proof] AccessInventory(box): exit=${accBox.code} ui=${readUiSummary(exe, pid)}`);
        takeShot(exe, pid, join(outDir, "06-use.png"));
        if (readUiSummary(exe, pid).includes("inventory")) {
          runExe(exe, ["game", "click", "close", "--pid", pid, "--json"], { timeoutMs: 15_000 });
          await Bun.sleep(600); // # watch-run: ok
        }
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
      await Bun.sleep(1000); // # watch-run: ok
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

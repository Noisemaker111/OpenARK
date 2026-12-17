#!/usr/bin/env bun
// play-proof.ts — Hard fail-red Playability Gate: durable, event-driven live play proof
// via OpenARK.exe. Every gate below either passes on the game's own facts (agent state +
// ark-render.log) or records a failure and the process exits 1 — there is no soft/diag
// mode and no exit=0 lie. `--skip-remote` is the ONLY opt-out, and only for empty-world
// runs where there is nothing to open.
//
// Usage:
//   bun tools/play-proof.ts <host:qport> [--password <pw>] [--map <name>] [--hold <sec>] [--move]
//                           [--scenario basic|full-play] [--out <dir>] [--keep-open] [--skip-remote]
import { closeSync, existsSync, mkdirSync, openSync, readSync, statSync } from "node:fs";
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

interface HudDiag {
  myhud?: boolean;
  player_hud?: boolean;
  player_hud_visible?: boolean;
  slot_list_present?: boolean;
  slot_list_visible?: boolean;
  b_hud_hidden?: boolean;
  b_force_hidden?: boolean;
  b_extra_hide?: boolean;
  b_extra_console_hide?: boolean;
  initialized_ui_scenes?: boolean;
  hub_visible?: boolean;
}

interface RemoteInventory {
  name?: string;
  item_count?: number;
}

interface GameState {
  phase?: string;
  map?: string;
  fps?: number;
  location?: [number, number, number] | null;
  rotation?: [number, number, number] | null;
  player?: { level?: number; engram_points?: number; stats?: unknown[] } | null;
  hud_visible?: boolean;
  hud?: HudDiag | null;
  equipped_weapon?: string | null;
  mounted_dino?: string | null;
  is_riding?: boolean;
  own_inventory_items?: number | null;
  remote_inventory?: RemoteInventory | null;
  is_falling?: boolean;
  movement_mode?: number | null;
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

function readUi(exe: string, pid: string): { screen?: string } | null {
  const r = runExe(exe, ["game", "ui", "--pid", pid, "--json"], { timeoutMs: 15_000 });
  if (r.code !== 0 || !r.stdout) return null;
  try {
    return (JSON.parse(r.stdout).ui ?? null) as { screen?: string } | null;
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

/** Reads new log text from a raw BYTE offset (statSync().size), never slicing decoded chars. */
function logSince(path: string, offset: number): string {
  if (!existsSync(path)) return "";
  const fd = openSync(path, "r");
  try {
    const size = statSync(path).size;
    if (offset >= size) return "";
    const buf = Buffer.alloc(size - offset);
    let read = 0;
    while (read < buf.length) {
      const n = readSync(fd, buf, read, buf.length - read, offset + read);
      if (n <= 0) break;
      read += n;
    }
    return buf.subarray(0, read).toString("utf8");
  } finally {
    closeSync(fd);
  }
}

if (import.meta.main) {
  const argv = process.argv.slice(2);
  const server = argv.find((a) => !a.startsWith("-"));
  if (!server) {
    console.error(
      "Usage: bun tools/play-proof.ts <host:qport> [--password <pw>] [--map <Map>] [--hold <sec>] [--move] [--scenario basic|full-play] [--out <dir>] [--keep-open] [--skip-remote]",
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
  const skipRemote = argv.includes("--skip-remote");
  const outDir = argVal(argv, "--out") ?? join(REPO, "target", "play-proof");
  mkdirSync(outDir, { recursive: true });

  // The gate: every failure is recorded here and the process exits 1 at the end.
  const failures: string[] = [];
  const fail = (tag: string, detail: string) => {
    const msg = `${tag}: ${detail}`;
    failures.push(msg);
    console.error(`[play-proof] FAIL ${msg}`);
  };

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

  // One agent action, verified: exit 0 AND `ok === true` in the JSON answer, or it fails.
  const act = (args: string[], label: string): Record<string, unknown> | null => {
    const r = runExe(exe, args, { timeoutMs: 15_000 });
    let j: Record<string, unknown> | null = null;
    try {
      j = JSON.parse(r.stdout) as Record<string, unknown>;
    } catch {}
    if (r.code !== 0 || j?.ok !== true) {
      fail("ACT_FAIL", `${label}: exit=${r.code} ok=${j?.ok} ${r.stderr || r.stdout.slice(0, 200)}`.trim());
      return j;
    }
    return j;
  };
  const game = (label: string, ...rest: string[]) => act(["game", ...rest, "--pid", pid, "--json"], label);
  const shot = (path: string) => {
    if (!takeShot(exe, pid, path)) fail("SHOT_FAIL", path);
  };
  // Poll agent state every `stepMs` for up to `totalMs`; first state satisfying `pred` wins.
  const pollState = async (totalMs: number, stepMs: number, pred: (st: GameState) => boolean): Promise<GameState | null> => {
    let last = readState(exe, pid);
    if (last && pred(last)) return last;
    for (let waited = stepMs; waited <= totalMs; waited += stepMs) {
      await Bun.sleep(stepMs); // # watch-run: ok
      last = readState(exe, pid);
      if (last && pred(last)) return last;
    }
    return last;
  };
  // Poll the UI screen until it matches; returns the last screen seen.
  const pollScreen = async (totalMs: number, stepMs: number, pred: (screen: string) => boolean): Promise<string> => {
    let screen = readUi(exe, pid)?.screen ?? "";
    if (pred(screen)) return screen;
    for (let waited = stepMs; waited <= totalMs; waited += stepMs) {
      await Bun.sleep(stepMs); // # watch-run: ok
      screen = readUi(exe, pid)?.screen ?? "";
      if (pred(screen)) return screen;
    }
    return screen;
  };

  try {
    // Event-driven wait for world spawn (zero sleep polling)
    const waited = runExe(exe, ["game", "wait", "world", "--pid", pid, "--timeout", String(waitSec), "--json"], {
      timeoutMs: (waitSec + 15) * 1000,
    });
    if (waited.code !== 0) {
      fail("WAIT_WORLD_FAIL", waited.stderr || waited.stdout);
    } else {
      console.log(`[play-proof] world reached (${scenario})`);
      if (holdSec > 0) {
        console.log(`[play-proof] holding ${holdSec}s in world...`);
        await Bun.sleep(holdSec * 1000); // # watch-run: ok
      }

      // --- Spawn gate (all scenarios) ---
      let st0 = readState(exe, pid);
      if (!st0) {
        fail("STATE_UNAVAILABLE", "game state returned nothing in-world");
      } else {
        if (st0.phase !== "in_world") fail("SPAWN_PHASE", `phase=${st0.phase} (want in_world)`);
        if (st0.hud_visible !== true) fail("HUD_BLIND", `hud_visible=${st0.hud_visible} hud=${JSON.stringify(st0.hud)}`);
        if (st0.own_inventory_items == null) {
          // Replication of the own inventory can lag the spawn: poll up to 5x1s.
          const rep = await pollState(5000, 1000, (s) => s.own_inventory_items != null);
          if (rep) st0 = rep;
          if (st0.own_inventory_items == null) fail("INV_UNREADABLE", `own_inventory_items=${st0.own_inventory_items} after 5s of replication polls`);
        }
      }
      console.log(
        `[play-proof] spawn state: phase=${st0?.phase} map=${st0?.map} level=${st0?.player?.level} fps=${st0?.fps?.toFixed(1)} pos=${JSON.stringify(st0?.location)} rot=${JSON.stringify(st0?.rotation)} hud_visible=${st0?.hud_visible} own_inv=${st0?.own_inventory_items} hud=${JSON.stringify(st0?.hud)}`,
      );
      console.log(`[play-proof] spawn ui: ${readUiSummary(exe, pid)}`);
      shot(join(outDir, scenario === "full-play" ? "01-spawn.png" : "play-proof-1.png"));

      if (doMove) {
        if (scenario === "full-play") {
          // Turn toward open beach before walking so we don't test forward input into a base wall.
          game("look open beach", "look", "--yaw", "-166", "--pitch", "0");
          await Bun.sleep(400); // # watch-run: ok
        }
        const walkLogStart = existsSync(renderLog) ? statSync(renderLog).size : 0;
        game("move forward 2s", "move", "--forward", "1", "--ms", "2000");
        await Bun.sleep(1000); // # watch-run: ok
        const st1 = readState(exe, pid);
        if (!st1) fail("STATE_UNAVAILABLE", "game state returned nothing after walk");
        const delta = distCm(st0?.location, st1?.location);
        console.log(
          `[play-proof] after-walk: pos=${JSON.stringify(st1?.location)} delta_cm=${delta.toFixed(1)} fps=${st1?.fps?.toFixed(1)}`,
        );
        shot(join(outDir, scenario === "full-play" ? "02-after-walk.png" : "play-proof-2.png"));

        if (scenario === "full-play") {
          // --- Walk gate: real travel, no rubber-band snap ---
          if (delta < 50) fail("WALK_FAIL", `player moved only ${delta.toFixed(1)} cm after 2s forward input (want >= 50)`);
          const snaps = logSince(renderLog, walkLogStart)
            .split(/\r?\n/)
            .filter((l) => /client_adjust/.test(l) && /big=[1-9]\d*/.test(l));
          if (snaps.length > 0) fail("WALK_CLIENT_ADJUST", `${snaps.length} big client_adjust snap(s) during walk, first: ${snaps[0]}`);

          // --- Jump gate: liftoff reads on the movement mode / Z ---
          const z0 = st1?.location?.[2];
          if (typeof z0 !== "number") {
            fail("JUMP_NO_LIFTOFF", `no spawn Z to measure from (${JSON.stringify(st1?.location)})`);
          } else {
            game("jump", "action", "jump");
            let maxZ = z0;
            let sawFalling = false;
            const deadline = Date.now() + 2000;
            while (Date.now() < deadline) {
              await Bun.sleep(120); // # watch-run: ok
              const sj = readState(exe, pid);
              if (!sj) continue;
              if (typeof sj.location?.[2] === "number") maxZ = Math.max(maxZ, sj.location[2]);
              if (sj.is_falling === true) sawFalling = true;
              if (maxZ - z0 >= 15 || sawFalling) break;
            }
            console.log(`[play-proof] jump: z0=${z0.toFixed(1)} maxZ=${maxZ.toFixed(1)} rise_cm=${(maxZ - z0).toFixed(1)} falling=${sawFalling}`);
            if (maxZ - z0 < 15 && !sawFalling) fail("JUMP_NO_LIFTOFF", `rise=${(maxZ - z0).toFixed(1)}cm saw_falling=${sawFalling} after game action jump`);
          }

          // --- Equip gate: hotbar slot 1 puts a weapon in hand ---
          game("hotbar:0", "action", "hotbar:0");
          const equipped = await pollState(2500, 250, (s) => typeof s.equipped_weapon === "string" && s.equipped_weapon.length > 0);
          console.log(`[play-proof] equip: equipped_weapon=${JSON.stringify(equipped?.equipped_weapon)}`);
          if (!equipped || typeof equipped.equipped_weapon !== "string" || equipped.equipped_weapon.length === 0) {
            fail("EQUIP_NO_WEAPON", `equipped_weapon=${JSON.stringify(equipped?.equipped_weapon)} after hotbar:0 (want a weapon class name)`);
          }
        }
      }

      if (scenario === "full-play") {
        // --- Own inventory gate: open (I) to the hub, close back to the world ---
        game("inventory open", "action", "inventory");
        const openScreen = await pollScreen(3000, 300, (s) => s.includes("inventory") || s.includes("hub"));
        console.log(`[play-proof] inventory open: screen=${openScreen} ui=${readUiSummary(exe, pid)}`);
        if (!(openScreen.includes("inventory") || openScreen.includes("hub"))) {
          fail("OWN_INV_NOT_OPEN", `screen=${openScreen} after game action inventory (want inventory/hub)`);
        }
        await Bun.sleep(450); // # watch-run: ok
        shot(join(outDir, "03-inventory.png"));
        game("inventory close", "click", "close");
        const closedScreen = await pollScreen(3000, 300, (s) => s.includes("in_world"));
        console.log(`[play-proof] inventory close: screen=${closedScreen} ui=${readUiSummary(exe, pid)}`);
        if (!closedScreen.includes("in_world")) fail("OWN_INV_CLOSE_FAIL", `screen=${closedScreen} after game click close (want in_world)`);
        await Bun.sleep(600); // # watch-run: ok
        const postInv = readState(exe, pid);
        console.log(`[play-proof] post-inv equip: equipped_weapon=${JSON.stringify(postInv?.equipped_weapon)}`);
        if (!postInv?.equipped_weapon) {
          fail("EQUIP_LOST_AFTER_INV", `equipped_weapon became ${JSON.stringify(postInv?.equipped_weapon)} after closing inventory`);
        }

        // Engrams + fire + chat (in-world, right in front of tamed Rex)
        const eng = game("engrams", "engrams");
        const engCount = Array.isArray(eng?.engrams) ? (eng.engrams as unknown[]).length : 0;
        console.log(`[play-proof] engrams: count=${engCount}`);
        game("fire", "action", "fire");
        game("chat console", "console", "say OpenARK full-play proof");
        await Bun.sleep(800); // # watch-run: ok
        shot(join(outDir, "04-actions.png"));

        const aimAt = (label: string, target: [number, number, number]) => {
          const cur = readState(exe, pid);
          const loc = cur?.location;
          if (!loc || loc.length < 3) return;
          const dx = target[0] - loc[0];
          const dy = target[1] - loc[1];
          const dz = target[2] - (loc[2] + 64);
          const horiz = Math.max(1, Math.hypot(dx, dy));
          const yaw = (Math.atan2(dy, dx) * 180) / Math.PI;
          const pitch = Math.max(-75, Math.min(75, (Math.atan2(dz, horiz) * 180) / Math.PI));
          console.log(`[play-proof] aim ${label}: dist=${Math.round(horiz)}cm yaw=${yaw.toFixed(1)} pitch=${pitch.toFixed(1)}`);
          game(`look at ${label}`, "look", "--yaw", yaw.toFixed(1), "--pitch", pitch.toFixed(1));
        };

        // --- Remote inventory gate: real TryAccessInventory/use against what we aim at.
        // A `false` from TryAccessInventory just means "not aimed at an opener yet", so
        // attempts run raw (no ACT_FAIL); the gate is the replicated remote inventory.
        const remoteGate = async (label: string, hard: boolean, shotPath: string, allowUseFallback = true) => {
          if (skipRemote) {
            console.log(`[play-proof] remote ${label}: skipped (--skip-remote)`);
            return;
          }
          const attempt = (name: string) => {
            const r = runExe(exe, ["game", "action", name, "--pid", pid, "--json"], { timeoutMs: 15_000 });
            console.log(`[play-proof] remote ${label}: ${name} attempt exit=${r.code} ${r.stdout.slice(0, 160)}`);
          };
          let opened: GameState | null = null;
          for (let i = 0; i < 3 && !opened; i++) {
            attempt("access-inventory");
            opened = await pollState(1200, 200, (s) => s.remote_inventory != null);
            if (!opened?.remote_inventory && allowUseFallback) {
              attempt("use");
              opened = await pollState(1200, 200, (s) => s.remote_inventory != null);
            }
          }
          if (!opened?.remote_inventory) {
            opened = await pollState(3000, 300, (s) => s.remote_inventory != null);
          }
          if (opened?.remote_inventory) {
            // Give UUI_Hub 1-2 frames to finish rendering before capturing the screenshot.
            await Bun.sleep(450); // # watch-run: ok
          }
          console.log(`[play-proof] remote ${label}: remote_inventory=${JSON.stringify(opened?.remote_inventory)} ui=${readUiSummary(exe, pid)}`);
          shot(shotPath);
          if (opened?.remote_inventory) {
            game("remote close", "click", "close");
            await Bun.sleep(600); // # watch-run: ok
          } else if (hard) {
            fail("REMOTE_INV_NOT_OPEN", `${label}: remote_inventory stayed null after access-inventory/use attempts (ui=${readUiSummary(exe, pid)})`);
          }
        };

        // 5. Walk right up to the tamed Pteranodon in front of us and sweep aim until F locks on;
        //    keep that exact aim for E (mount)!
        game("look at ptero", "look", "--yaw", "-142", "--pitch", "-2");
        await Bun.sleep(250); // # watch-run: ok
        let lockedAim: [number, number] = [-140, 0];
        let dinoOpened: GameState | null = null;
        for (let approach = 0; approach < 2 && !dinoOpened; approach++) {
          game(`step closer to dino #${approach}`, "move", "--forward", "1", "--ms", approach === 0 ? "700" : "450");
          await Bun.sleep(350); // # watch-run: ok
          for (const [yy, pp] of [[-140, 0], [-132, 0], [-148, -2], [-136, -6], [-126, 0]] as [number, number][]) {
            game(`aim ptero ${yy}/${pp}`, "look", "--yaw", String(yy), "--pitch", String(pp));
            await Bun.sleep(200); // # watch-run: ok
            const r = runExe(exe, ["game", "action", "access-inventory", "--pid", pid, "--json"], { timeoutMs: 15_000 });
            console.log(`[play-proof] remote dino (${yy}/${pp}): access-inventory exit=${r.code} ${r.stdout.slice(0, 120)}`);
            dinoOpened = await pollState(1200, 200, (s) => s.remote_inventory != null);
            if (dinoOpened?.remote_inventory) {
              lockedAim = [yy, pp];
              break;
            }
          }
        }
        if (dinoOpened?.remote_inventory) {
          await Bun.sleep(450); // # watch-run: ok
          console.log(`[play-proof] remote dino: remote_inventory=${JSON.stringify(dinoOpened.remote_inventory)} ui=${readUiSummary(exe, pid)}`);
          shot(join(outDir, "05-remote-inv.png"));
          game("remote dino close", "click", "close");
          await Bun.sleep(600); // # watch-run: ok
        } else {
          shot(join(outDir, "05-remote-inv.png"));
          fail("REMOTE_INV_NOT_OPEN", `dino: remote_inventory stayed null across aim sweep (ui=${readUiSummary(exe, pid)})`);
        }

        // Try mounting the exact locked-on tamed dino via real `use` (`E`)
        game("aim ptero mount", "look", "--yaw", String(lockedAim[0]), "--pitch", String(lockedAim[1]));
        await Bun.sleep(350); // # watch-run: ok
        const mountAttempt = runExe(exe, ["game", "action", "use", "--pid", pid, "--json"], { timeoutMs: 15_000 });
        console.log(`[play-proof] mount dino: use exit=${mountAttempt.code} ${mountAttempt.stdout.slice(0, 160)}`);
        const mounted = await pollState(2500, 250, (s) => s.is_riding === true || (typeof s.mounted_dino === "string" && s.mounted_dino.length > 0));
        console.log(`[play-proof] mount dino: is_riding=${mounted?.is_riding} mounted_dino=${JSON.stringify(mounted?.mounted_dino)}`);
        await Bun.sleep(400); // # watch-run: ok
        shot(join(outDir, "06-mount.png"));
        if (mounted?.is_riding || mounted?.mounted_dino) {
          // Dismount cleanly and verify first-person camera/controls return to survivor
          runExe(exe, ["game", "action", "use", "--pid", pid, "--json"], { timeoutMs: 15_000 });
          const dismounted = await pollState(3000, 250, (s) => s.is_riding !== true && !s.mounted_dino);
          console.log(`[play-proof] dismount dino: is_riding=${dismounted?.is_riding} mounted_dino=${JSON.stringify(dismounted?.mounted_dino)} pos=${JSON.stringify(dismounted?.location)}`);
          if (!dismounted) {
            fail("DISMOUNT_DINO_FAIL", "still riding dino after second E press");
          }
          await Bun.sleep(450); // # watch-run: ok
          shot(join(outDir, "06-dismount.png"));
        } else {
          fail("MOUNT_DINO_FAIL", `is_riding=${mounted?.is_riding} mounted_dino=${JSON.stringify(mounted?.mounted_dino)} after E on tamed dino`);
        }

        // 6. Walk back onto base foundation until within 220 cm of `Spoiler_54187` ([66575.9, 250545.4, -14255.0]), then test F!
        const BOX_POS: [number, number, number] = [66575.9, 250545.4, -14255.0];
        for (let step = 0; step < 4; step++) {
          const cur = readState(exe, pid);
          const d = distCm(cur?.location, BOX_POS);
          if (d <= 220) break;
          const walkMs = Math.min(2200, Math.max(450, Math.round((d / 850) * 1000)));
          aimAt(`base-step-${step}`, [66342.0, 250368.0, -14258.0]);
          await Bun.sleep(250); // # watch-run: ok
          game(`move to base #${step}`, "move", "--forward", "1", "--ms", String(walkMs));
          await Bun.sleep(450); // # watch-run: ok
        }
        aimAt("spoiler-box", BOX_POS);
        await Bun.sleep(400); // # watch-run: ok
        await remoteGate("box", true, join(outDir, "06-use.png"), true);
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
      const fresh = logSince(renderLog, logStart);
      const hits = fresh
        .split(/\r?\n/)
        .filter((l) => /world_spawn|ReceivedBunch|UNetConnection::Close|net_close|failure|livemods|disconnect|buildfix|dino_collision/i.test(l));
      console.log(`[play-proof] key ark-render.log lines (${hits.length}):`);
      for (const h of hits) console.log("  " + h);
      if (hits.some((l) => l.includes("UNetConnection::Close") || l.includes("ReceivedBunch"))) {
        fail("LOG_DISCONNECT", "ark-render.log shows UNetConnection::Close / ReceivedBunch failure during the run");
      }
    }
  }
  if (failures.length > 0) {
    console.error(`[play-proof] PLAYABILITY GATE FAILED (${failures.length}):`);
    for (const f of failures) console.error(`  ${f}`);
    process.exit(1);
  }
  console.log("[play-proof] PLAYABILITY GATE PASSED");
}

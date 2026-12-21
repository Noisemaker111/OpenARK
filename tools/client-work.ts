// Local joined ASE capture on an already leased, isolated server. All writes stay in the rig and ignored target.
import {
  closeSync,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  readSync,
  statSync,
  unlinkSync,
  watch,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { parseArgs } from "node:util";
import * as rig from "./accept/rig.ts";
import { parseGameState } from "./accept/rig-play.ts";
import { assertJoinable, goldbergSteamId, testmapJoin } from "./accept/identity.ts";
import { waitFor } from "./kit/run.ts";
import { threadWork } from "./kit/thread-work-win32.ts";
import { systemCpu, backgroundCpuPct, processMeter } from "./kit/process-sample-win32.ts";
import { presenceLine } from "./play/instances.ts";
import { readLease } from "./accept/lease.ts";
import { residentSet } from "./kit/resident-win32.ts";
import { checkedLeaves, symbolizeLeaves } from "./bench-client-stacks.ts";
import { gpuMeter } from "./kit/gpu-sample-win32.ts";
import { liveDifferences, playerPreset, settingsFile, stagePreset, type Preset } from "./client-work-settings.ts";

export function requireHeadroom() {
  const free = rig.freeVramMiB();
  if (!(free !== null && free >= 512)) throw Error("Insufficient or unverified VRAM headroom");
  return free;
}

function diagnostics(file: string, start: number) {
  const length = statSync(file).size - start;
  if (length < 0 || length > 64 * 1024 * 1024) throw Error("Unexpected diagnostics rotation or volume");
  const fd = openSync(file, "r");
  try {
    const b = Buffer.alloc(length);
    return b
      .toString("utf8", 0, readSync(fd, b, 0, length, start))
      .split("\n")
      .slice(0, -1)
      .flatMap((line) => {
        if (!line.trim()) return [];
        return [JSON.parse(line)];
      });
  } finally {
    closeSync(fd);
  }
}

export function measureWork(row: any, ticks: number) {
  if (
    row?.kind !== "live_frames" ||
    row.game_ticks !== ticks ||
    !Number.isSafeInteger(row.frames) ||
    row.frames <= 0 ||
    ![row.cycles, row.cpu_100ns, row.secs].every((n) => Number.isFinite(n) && n > 0)
  )
    throw Error("Incomplete game work counters");
  const frames = row.frame_source === "rhi_end_frame" ? Number(row.frames) : null;
  return {
    gameTicks: ticks,
    frames,
    cyclesPerTick: row.cycles / ticks,
    cpuMsPerTick: row.cpu_100ns / 10000 / ticks,
    cyclesPerFrame: frames ? row.cycles / frames : null,
    cpuMsPerFrame: frames ? row.cpu_100ns / 10000 / frames : null,
  };
}

async function capture(file: string, pid: number, game: (...args: string[]) => string, label: string, ticks: number) {
  const meter = processMeter(pid);
  const start = statSync(file).size;
  const threads = threadWork(pid);
  const background = systemCpu();
  const gpu = gpuMeter(pid, 100);
  const from = meter.read();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let watcher: ReturnType<typeof watch> | undefined;
  const samples = [from];
  let interval: ReturnType<typeof setInterval> | undefined;
  try {
    const row = await new Promise<any>((resolve, reject) => {
      timer = setTimeout(() => reject(Error("No complete work interval for " + label)), Math.max(60000, ticks * 200));
      watcher = watch(file, () => {
        try {
          const events = diagnostics(file, start);
          if (events.some((e) => ["boot", "payload_swapped", "world_disconnected"].includes(e.kind)))
            throw Error("Client changed during work");
          const done = events.find((e) => e.kind === "live_frames" && e.label === "live:" + label);
          if (done) resolve(done);
        } catch (e) {
          reject(e);
        }
      });
      const mode = label.startsWith("sample") ? "sample-work" : label.startsWith("sweep") ? "sweep-work" : "work";
      const reply = game("console", ["arkprofile", mode, label, ticks].join(" "));
      if (reply.includes("arkprofile:") && !reply.includes("arkprofile: work " + label))
        throw Error("Capture rejected: " + reply.slice(-300));
      // These are interval meter samples. Completion comes exclusively from the game tick event.
      interval = setInterval(() => {
        try {
          samples.push(meter.read());
          gpu.read();
        } catch (e) {
          reject(e);
        }
      }, 250);
    });
    const end = meter.read();
    gpu.read();
    const engines = gpu.close();
    const backgroundPct = backgroundCpuPct(background, systemCpu(), end.cpu - from.cpu);
    const threadCycles = threads.finish(row.tid, row.cycles);
    samples.push(end);
    const metrics = measureWork(row, ticks);
    if (label.startsWith("sweep") && row.sweep_views !== ticks) throw Error("Incomplete view sequence");
    const wallMs = gpu.sampledMs();
    return {
      label,
      ...metrics,
      row,
      engines,
      threadCycles,
      backgroundPct,
      meterWindowMs: wallMs,
      processWindowMs: end.ms - from.ms,
      outsideGameWindowMs: wallMs - row.secs * 1000,
      estimated3dBusyMsPerTick: engines.busy3dPct == null ? null : (engines.busy3dPct * wallMs) / 100 / ticks,
      estimated3dBusyMsPerFrame:
        !metrics.frames || engines.busy3dPct == null ? null : (engines.busy3dPct * wallMs) / 100 / metrics.frames,
      peakSampledWsMiB: Math.max(...samples.map((s) => s.ws)) / 2 ** 20,
      privateMiB: end.privateBytes / 2 ** 20,
      processReadBytes: end.read - from.read,
      processWriteBytes: end.written - from.written,
      renderer: diagnostics(file, start).filter((e) => e.kind === "render_work"),
    };
  } finally {
    clearInterval(interval);
    clearTimeout(timer);
    watcher?.close();
    threads.close();
    meter.close();
    gpu.close();
  }
}

function launchAllowed() {
  const state = presenceLine();
  if (!/^ark closed\b/im.test(state) || rig.jonPids().length) throw Error("Personal game must be closed");
  requireHeadroom();
}

// Subscribe before inspecting this launch's diagnostic tail. The generic event listener
// can miss the menu between its initial screen check and subscribing to the log.
export async function menu(file: string, start: number, timeoutMs = 600000) {
  return new Promise<void>((resolve, reject) => {
    const watcher = watch(join(file, ".."), (_, name) => {
      if (!name || file.endsWith(name.toString())) check();
    });
    const timer = setTimeout(() => finish(Error("Missing main menu in launch diagnostics")), timeoutMs);
    function finish(err?: Error) {
      clearTimeout(timer);
      watcher.close();
      if (err) reject(err);
      else resolve();
    }
    function check() {
      try {
        if (!existsSync(file)) return;
        const events = diagnostics(file, start);
        if (events.some((e) => e.kind === "ui_screen" && e.screen === "main_menu")) finish();
      } catch (e) {
        finish(e as Error);
      }
    }
    watcher.on("error", finish);
    check();
  });
}

async function run() {
  const { values: o } = parseArgs({
    args: process.argv.slice(2),
    options: {
      testmap: { type: "string" },
      slot: { type: "string" },
      owner: { type: "string" },
      ticks: { type: "string", default: "1200" },
      staged: { type: "boolean" },
      "heap-ab": { type: "boolean" },
      "menu-only": { type: "boolean" },
      ref: { type: "string" },
      repeat: { type: "string", default: "2" },
    },
  });
  const ticks = Number(o.ticks),
    repeat = Number(o.repeat);
  if (
    (!o["menu-only"] && !/^[a-z0-9-]+$/.test(o.testmap ?? "")) ||
    (o["menu-only"] && o.testmap) ||
    (o.ref && (o.staged || !/^[a-f0-9]{40}$/.test(o.ref))) ||
    !o.owner ||
    !(o.slot === "rig-1" || o.slot === "rig-2") ||
    !Number.isSafeInteger(ticks) ||
    ticks < 60 ||
    ticks > 3600 ||
    !Number.isSafeInteger(repeat) ||
    repeat < 2 ||
    repeat > 10
  )
    throw Error("client-work.ts --testmap <isolated-name> --slot rig-1|rig-2 --owner <owner> [--ticks 1200] [--repeat 2]");
  const server = o["menu-only"] ? null : testmapJoin(o.testmap!);
  const preset: Preset = playerPreset(readFileSync(settingsFile(rig.jonTiny()), "utf8"));
  const lease = rig.acquire(o.owner, 3600, { slot: o.slot, only: true });
  let restore: (() => void) | undefined;
  const loader = join(lease.paths.win64, "d3d11.dll");
  let staged = false,
    launching = false;
  let launchedPid: number | undefined;
  try {
    if (rig.rigPid(lease.slot) || !goldbergSteamId(lease.paths.dir)) throw Error("Need a stopped isolated rig");
    if (server) assertJoinable(lease.paths.dir, ["game", "join", server.target]);
    const dir = join(rig.root, "target", "client-work", new Date().toISOString().replaceAll(":", "-"));
    mkdirSync(dir, { recursive: true });
    console.log("Private evidence", dir);
    const save = (name: string, data: unknown) => writeFileSync(join(dir, name + ".json"), JSON.stringify(data, null, 2));
    launchAllowed();
    staged = true;
    if (!o.staged) rig.install(lease, o.ref ? { ref: o.ref } : {});
    const stamp = readLease(lease.slot, rig.rigHome)?.build;
    if (!stamp || !existsSync(loader)) throw Error("No signed installed session build");
    restore = stagePreset(settingsFile(lease.paths.dir), preset);
    const diag = join(lease.paths.win64, "ark-render-diag.jsonl");
    const before = existsSync(diag) ? statSync(diag).size : 0;
    launchAllowed();
    launching = true;
    const pid = rig.up(lease, 600, [], lease.paths.desktop, false, {
      env: { ARK_BENCH_RENDER_WORK: "1", ARK_BENCH_LEAVES: "1" },
    });
    launchedPid = pid;
    await menu(diag, before);
    const invoke = (args: string[], stdin?: string) => {
      const { cmd, env } = rig.openarkArgs(["game", ...args, "--pid", String(pid), "--json"], lease);
      return rig.sh(cmd, { env, stdin, timeoutS: 930 });
    };
    const game = (...args: string[]) => invoke(args);
    if (!JSON.parse(game("events", "--until", "screen:main_menu", "--timeout", "20")).matched) throw Error("Unverified menu");
    game("console", "t.MaxFPS 60");
    if (!server) {
      // Snapshot a stable menu at independent 600-frame RHI boundaries.
      // No server join is sent. The signed reference can be
      // any earlier build which emits render_work and stream_connected.
      const meter = processMeter(pid);
      try {
        const changes = new Map([[2400, "on"], [4200, "off"], [6000, "on"], [7800, "off"]]);
        let path = "native";
        for (let end = 1200; end <= (o["heap-ab"] ? 9600 : 2400); end += 600) {
          const row = await new Promise<any>((resolve, reject) => {
            const watcher = watch(diag, check);
            const timer = setTimeout(() => finish(Error("No menu RHI boundary")), 90000);
            function finish(e?: Error, value?: unknown) {
              clearTimeout(timer);
              watcher.close();
              if (e) reject(e);
              else resolve(value);
            }
            function check() {
              try {
                const events = diagnostics(diag, before);
                const render = events.find((e) => e.kind === "render_work" && e.frame_end === end);
                if (!render) return;
                const sample = meter.read();
                const stream = events.find((e) => e.kind === "stream_connected");
                if (!render.render_work_available || render.interval_frames !== 600 || !render.draws ||
                    !stream?.catalog_files || stream.l2_corrupt_recoveries !== 0 ||
                    events.filter((e) => e.kind === "ui_screen").at(-1)?.screen !== "main_menu" ||
                    events.some((e) => e.kind === "payload_swapped" || e.kind === "world_connected") ||
                    events.find((e) => e.kind === "payload_loaded")?.sha256 !== stamp!.payloadSha12)
                  throw Error("Menu capture failed identity, render or cache checks");
                finish(undefined, { render, stream, sample });
              } catch (e) { finish(e as Error); }
            }
            watcher.on("error", finish);
            check();
          });
          if (o["heap-ab"] && row.render.small_heap !== path) throw Error("Unverified allocation path");
          const resident = residentSet(pid);
          save("menu" + end, { ...row, pid, stamp, preset, resident, freeVramMiB: requireHeadroom() });
          console.log("Menu", end, "frames", row.render.draws, "draws", row.stream.catalog_files, "files",
            row.stream.l2_restored_blocks, "blocks", Math.round(row.sample.ws / 2 ** 20), "MiB resident",
            Math.round(row.sample.privateBytes / 2 ** 20), "MiB private");
          const change = changes.get(end);
          if (o["heap-ab"] && change) {
            game("console", "arkprofile small-heap " + change);
            path = change === "on" ? "pool" : "drain";
          }
        }
      } finally { meter.close(); }
      return;
    }
    const { target, password } = server;
    console.log("Joining isolated server", o.testmap);
    invoke(["join", target, "--password-stdin", "--wait", "--timeout", "900"], password + "\n");
    game("spawn", "--timeout", "300");
    const state = () => {
      const raw = game("state");
      const s = parseGameState(raw);
      if (s.phase !== "in_world" || !s.pos || !s.map) throw Error("Unverified survivor state: " + s.phase);
      const body = JSON.parse(raw);
      const v = body.state ?? body;
      return { ...s, rotation: v.rotation, inventory: v.own_inventory_items, riding: v.is_riding, mode: v.movement_mode };
    };
    const first = state();
    const settings = JSON.parse(game("settings"));
    if (settings.source !== "game") throw Error("Live settings unavailable");
    const live = Object.fromEntries(settings.settings);
    const boot = diagnostics(diag, before);
    const loaded = boot.filter((e) => e.kind === "payload_loaded");
    if (
      loaded.length !== 1 ||
      loaded[0].sha256 !== stamp.payloadSha12 ||
      !boot.some((e) => e.kind === "world_connected" && e.map === first.map)
    )
      throw Error("Missing joined map or signed payload receipt");
    const ready = boot.filter((e) => e.kind === "world_connected" || e.kind === "payload_loaded" || e.kind === "boot");
    save("session", {
      pid,
      slot: lease.slot,
      testmap: o.testmap,
      stamp,
      preset,
      live,
      first,
      ready: ready.map(({ kind, payload_version, active_version, map, mode }) => ({
        kind,
        payload_version,
        active_version,
        map,
        mode,
      })),
    });
    console.log("Joined", first.map, first.pos, live.ResolutionSizeX, live.ResolutionSizeY);
    game("console", "arkprofile stop");
    game("look", "--yaw", "0", "--pitch", "0");
    const window = async (name: string, n = ticks) => {
      lease.assertValid();
      const vram = requireHeadroom();
      const from = state();
      const data = await capture(diag, pid, game, name + "-" + pid, n);
      const to = state();
      const qualityFailures = liveDifferences(preset, live, data.row.quality ?? {});
      const events = diagnostics(diag, before);
      const screens = events.filter((e) => e.kind === "ui_screen");
      const screen = screens.at(-1)?.screen;
      const expected = name.toLowerCase().includes("inventory") ? "inventory" : "in_world";
      const profile = events.find((e) => e.kind === "load_profile" && e.label === data.row.label);
      const record = { ...data, from, to, qualityFailures, screen, freeVramMiB: vram, resident: residentSet(pid), profile };
      if (profile) save(name + "-profile", profile);
      save(name, record);
      console.log(
        name,
        screen,
        data.gameTicks,
        "ticks",
        data.frames,
        "frames",
        Math.round(data.cyclesPerTick),
        "cycles/tick",
        data.engines.busy3dPct,
        "% 3D",
        data.processReadBytes,
        "read bytes",
      );
      if (screen !== expected || events.some((e) => e.kind === "payload_swapped" || e.kind === "world_disconnected"))
        throw Error("Unverified screen " + screen + " or changed session");
      if (name.startsWith("sample") && !profile?.gt_samples) throw Error("Missing game-thread samples");
      if (!data.row.quality_stable || qualityFailures.length)
        throw Error("Unverified graphics settings: " + qualityFailures.join(", "));
      return data.row;
    };
    await window("warm", Math.min(600, ticks));
    await window("settle", Math.min(600, ticks));
    if (o["heap-ab"]) {
      let installed = false;
      const series = async (scene: "world" | "inventory" | "sweep") => {
        let i = 0;
        for (const on of [false, true, true, false, true, false, false, true]) {
          const label = scene + ++i;
          game("console", "arkprofile small-heap " + (on ? "on" : "off"));
          installed ||= on;
          const expected = on ? "pool" : installed ? "drain" : "native";
          const warm = await window("transition" + label, 90);
          if (warm.small_heap !== expected) throw Error("Expected " + expected + ", got " + warm.small_heap);
          if (scene === "sweep") game("look", "--yaw", "0", "--pitch", "0");
          const row = await window(label);
          if (row.small_heap !== expected) throw Error("Allocation path changed");
          if (i <= 2 || i === 8) game("screenshot", join(dir, label + ".png"));
        }
      };
      game("action", "inventory");
      await window("inventoryWarm", 180);
      await series("inventory");
      game("close");
      await window("return", 240);
      await series("world");
      await window("sweepWarm", 360);
      await series("sweep");
      return;
    }
    for (let i = 1; i <= repeat; i++) {
      await window("world" + i);
      game("screenshot", join(dir, "world" + i + ".png"));
    }
    game("action", "inventory");
    await window("inventoryWarm", 60);
    for (let i = 1; i <= repeat; i++) {
      await window("inventory" + i);
      game("screenshot", join(dir, "inventory" + i + ".png"));
    }
    game("close");
    await window("return", Math.min(360, ticks));
    game("look", "--yaw", "180", "--pitch", "0");
    await window("turnWarm", 120);
    await window("turn", Math.min(360, ticks));
    game("screenshot", join(dir, "turn.png"));
    await window("sweepWarm", Math.min(360, ticks));
    for (let i = 1; i <= repeat; i++) {
      game("look", "--yaw", "0", "--pitch", "0");
      await window("sweep" + i);
    }
    // The sampler suspends the game thread; keep those windows downstream of
    // all unsampled work, including the camera trajectory.
    game("look", "--yaw", "0", "--pitch", "0");
    await window("sampleWorld", Math.min(600, ticks));
    game("action", "inventory");
    await window("inventoryReopen", 60);
    await window("sampleInventory", Math.min(600, ticks));
    game("close");
    game("look", "--yaw", "180", "--pitch", "0");
    await window("sampleTurn", Math.min(600, ticks));
    for (const name of ["sampleWorld", "sampleInventory", "sampleTurn"]) {
      const profile = JSON.parse(readFileSync(join(dir, name + "-profile.json"), "utf8"));
      const leaves = checkedLeaves(profile.gt_leaves, profile.gt_samples);
      if (leaves) save(name + "-symbols", symbolizeLeaves(leaves));
    }
  } finally {
    try {
      try {
        if (launching) {
          const pid = launchedPid ?? rig.rigPid(lease.slot);
          rig.down(lease);
          // A PID can disappear from the slot's image listing before Windows unmaps its DLL.
          if (pid) await waitFor({ pid, exit: true, signal: AbortSignal.timeout(30000) });
        }
      } finally {
        lease.assertValid();
        if (!rig.rigPid(lease.slot)) {
          try {
            restore?.();
          } finally {
            if (staged && existsSync(loader)) unlinkSync(loader);
          }
        }
      }
    } finally {
      lease.release();
    }
  }
}
if (import.meta.main) await run();

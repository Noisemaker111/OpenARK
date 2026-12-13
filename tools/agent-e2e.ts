#!/usr/bin/env bun
// End-to-end driver for the in-game agent (`OpenARK.exe game *` over the payload pipe):
// launch Tiny -> hello -> settings get/set/restore -> console `stat fps` -> server browser ->
// join a cluster server -> spawn, move/look, level-up, learn, action, screenshots ->
// disconnect -> stop. Every step is timed; the JSON report lands in --report (default
// target/agent-e2e/report-<stamp>.json). Passwords travel by stdin or the app's saved
// store and are scrubbed from every line this script prints or writes.
//
//   bun tools/agent-e2e.ts [--dry-run] [--exe PATH] [--server host:qport|map]
//       [--password-env VAR | --saved-password] [--browser-search TEXT]
//       [--stat health] [--action emote:1] [--engram NAME] [--report PATH]
//
// --dry-run replaces ShooterGame with a fake pipe server run by this same file
// (OPENARK_AGENT_E2E_FAKE=1 child), so the whole sequence runs with no game installed.
// Live runs need OpenARK.exe built (`cargo build --profile fast --bin ark-patcher` in
// installer/) and no ShooterGame already running.
import { createServer, type Server, type Socket } from "node:net";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(import.meta.dir, "..");
const selfPath = fileURLToPath(import.meta.url);

// ---------------------------------------------------------------------------
// Fake agent pipe server (--dry-run child process; shapes mirror
// helpers/ark-contracts/src/agent.rs exactly).
// ---------------------------------------------------------------------------

function fakeState() {
  return {
    phase: "in_world",
    map: "TheIsland",
    server: "fake cluster (dry-run)",
    location: [1, 2, 3],
    rotation: [0, 0, 0],
    player: {
      level: 2,
      xp: 10,
      unspent_points: 1,
      engram_points: 3,
      stats: [
        ["health", 100, 100],
        ["stamina", 100, 100],
        ["weight", 50, 200],
      ],
    },
    fps: 60,
  };
}

function runFakeServer(): void {
  const pid = process.pid;
  const pipe = `\\\\.\\pipe\\openark-agent-${pid}`;
  const settings = new Map<string, string>([
    ["FOV", "90"],
    ["ResolutionSizeX", "1920"],
  ]);
  const learned = new Set<string>();
  const engrams = [
    { name: "Stone Pick", blueprint: "/Game/PrimalEarth/CoreBlueprints/Items/Tools/StonePick", level: 1, cost: 3, learned: false, learnable: true },
    { name: "Torch", blueprint: "/Game/PrimalEarth/CoreBlueprints/Items/Tools/Torch", level: 3, cost: 6, learned: true, learnable: false },
  ];
  const respond = (req: Record<string, unknown>): unknown => {
    switch (req.op) {
      case "hello":
        return { ok: true, text: `fake payload protocol 1 pid ${pid}` };
      case "state":
        return { ok: true, state: fakeState() };
      case "console":
        return { ok: true, text: `ran: ${String(req.command ?? "")}` };
      case "settings_get":
        return { ok: true, settings: [...settings.entries()] };
      case "settings_set": {
        for (const pair of (req.values as [string, string][]) ?? []) settings.set(pair[0], pair[1]);
        return { ok: true, text: "fake settings saved" };
      }
      case "browser_list":
        return {
          ok: true,
          servers: [
            { name: "Fake Island", address: "127.0.0.1:7777", map: "TheIsland", players: 3, max_players: 70, ping: 12, password: true },
            { name: "Fake Ragnarok", address: "127.0.0.1:7778", map: "Ragnarok", players: 0, max_players: 70, ping: 20, password: false },
          ],
        };
      case "join": {
        const hasPassword = typeof req.password === "string" && req.password.length > 0;
        return { ok: true, state: fakeState(), text: `fake join to ${String(req.address)} (password ${hasPassword ? "sent" : "none"})` };
      }
      case "engrams":
        return {
          ok: true,
          engrams: engrams
            .filter((e) => !req.learnable_only || e.learnable)
            .map((e) => ({ ...e, learned: learned.has(e.name) || e.learned })),
        };
      case "learn_engram": {
        const name = String(req.name ?? "");
        const row = engrams.find((e) => e.name === name || e.blueprint === name);
        if (!row) return { ok: false, error: `Unknown engram '${name}' (fake).` };
        learned.add(row.name);
        return { ok: true, text: `learned ${row.name} (fake): learned=true` };
      }
      case "wait_for":
        return { ok: true, text: `fake wait_for ${String(req.what)} satisfied` };
      default:
        return { ok: true, text: `fake ${String(req.op)} ok` };
    }
  };
  const server: Server = createServer((sock: Socket) => {
    let buf = "";
    sock.on("data", (chunk: Buffer) => {
      buf += chunk.toString("utf8");
      let nl: number;
      while ((nl = buf.indexOf("\n")) >= 0) {
        const line = buf.slice(0, nl);
        buf = buf.slice(nl + 1);
        let req: Record<string, unknown> = {};
        try {
          req = JSON.parse(line) as Record<string, unknown>;
        } catch {
          req = {};
        }
        sock.write(JSON.stringify(respond(req)) + "\n");
      }
    });
    sock.on("error", () => {});
  });
  // The pipe is persistent: one connection serves every command (the client reuses it too).
  server.listen(pipe, () => console.log(`FAKE_READY ${pid}`));
}

if (process.env.OPENARK_AGENT_E2E_FAKE === "1") {
  runFakeServer();
} else {
  main().catch((e) => {
    console.error(e instanceof Error ? e.message : String(e));
    process.exit(2);
  });
}

// ---------------------------------------------------------------------------
// Live/dry-run driver.
// ---------------------------------------------------------------------------

type StepStatus = "pass" | "fail" | "skip";
interface Step {
  name: string;
  status: StepStatus;
  ms: number;
  detail: string;
}

interface Opts {
  dryRun: boolean;
  exe: string;
  server?: string;
  passwordEnv?: string;
  savedPassword: boolean;
  browserSearch: string;
  stat: string;
  action: string;
  engram?: string;
  report?: string;
}

function parseArgs(argv: string[]): Opts {
  const FLAGS = ["--dry-run", "--saved-password", "--exe", "--server", "--password-env", "--browser-search", "--stat", "--action", "--engram", "--report"];
  const VALUE_FLAGS = new Set(FLAGS.slice(2));
  if (argv.includes("-h") || argv.includes("--help")) {
    // Usage lives in the header comment; never start a live run for a help request.
    console.log(readFileSync(selfPath, "utf8").split("\n").slice(1, 16).map((l) => l.replace(/^\/\/ ?/, "")).join("\n"));
    process.exit(0);
  }
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]!;
    if (!FLAGS.includes(a)) throw new Error(`unknown argument ${a} (see --help)`);
    if (VALUE_FLAGS.has(a)) i++;
  }
  const take = (flag: string): string | undefined => {
    const i = argv.indexOf(flag);
    if (i < 0) return undefined;
    const v = argv[i + 1];
    if (!v || v.startsWith("--")) throw new Error(`${flag} needs a value`);
    return v;
  };
  const exeCandidates = [
    process.env.OPENARK_EXE,
    join(root, "target", "fast", "ark-patcher.exe"),
    join(root, "target", "release", "ark-patcher.exe"),
    join(root, "target", "debug", "ark-patcher.exe"),
  ].filter((p): p is string => Boolean(p));
  return {
    dryRun: argv.includes("--dry-run"),
    exe: take("--exe") ?? exeCandidates.find((p) => existsSync(p)) ?? exeCandidates[1],
    server: take("--server"),
    passwordEnv: take("--password-env"),
    savedPassword: argv.includes("--saved-password"),
    browserSearch: take("--browser-search") ?? "",
    stat: take("--stat") ?? "health",
    action: take("--action") ?? "emote:1",
    engram: take("--engram"),
    report: take("--report"),
  };
}

async function main(): Promise<void> {
  const opts = parseArgs(process.argv.slice(2));
  if (!existsSync(opts.exe)) {
    throw new Error(
      `OpenARK.exe not found at ${opts.exe}. Build it with: cd installer && cargo build --profile fast --bin ark-patcher (or pass --exe).`,
    );
  }
  const stamp = new Date().toISOString().replace(/[:.]/g, "-");
  const reportDir = join(root, "target", "agent-e2e");
  mkdirSync(reportDir, { recursive: true });
  const reportPath = opts.report ?? join(reportDir, `report-${stamp}.json`);
  const shotsDir = join(dirname(reportPath), `shots-${stamp}`);
  mkdirSync(shotsDir, { recursive: true });

  const secrets: string[] = [];
  const scrub = (s: string): string => secrets.reduce((acc, secret) => (secret ? acc.split(secret).join("***") : acc), s);
  const steps: Step[] = [];
  const startedAt = new Date().toISOString();
  const t0 = Date.now();

  async function step(name: string, fn: () => Promise<string>): Promise<string> {
    const s0 = Date.now();
    try {
      const detail = await fn();
      steps.push({ name, status: "pass", ms: Date.now() - s0, detail: scrub(detail) });
      console.log(`ok   ${name} (${Date.now() - s0} ms)`);
      return detail;
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      steps.push({ name, status: "fail", ms: Date.now() - s0, detail: scrub(msg) });
      console.log(`FAIL ${name}: ${scrub(msg)}`);
      throw e;
    }
  }
  function skip(name: string, why: string): void {
    steps.push({ name, status: "skip", ms: 0, detail: why });
    console.log(`skip ${name}: ${why}`);
  }

  async function runExe(args: string[], stdinText?: string): Promise<{ code: number; stdout: string; stderr: string }> {
    const proc = Bun.spawn([opts.exe, ...args], { stdout: "pipe", stderr: "pipe", stdin: stdinText === undefined ? "ignore" : "pipe" });
    if (stdinText !== undefined && proc.stdin && typeof proc.stdin !== "number") {
      proc.stdin.write(stdinText.endsWith("\n") ? stdinText : stdinText + "\n");
      proc.stdin.end();
    }
    const [stdout, stderr] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
    return { code: await proc.exited, stdout, stderr };
  }
  function parseJson(text: string): unknown {
    const trimmed = text.trim();
    try {
      return JSON.parse(trimmed) as unknown;
    } catch {
      const start = trimmed.search(/[[{]/);
      if (start < 0) throw new Error(`no JSON in output: ${trimmed.slice(0, 200)}`);
      return JSON.parse(trimmed.slice(start)) as unknown;
    }
  }
  async function game<T>(args: string[], stdinText?: string): Promise<T> {
    const out = await runExe([...args, "--json"], stdinText);
    if (out.code !== 0) {
      throw new Error(`${args.join(" ")} exited ${out.code}: ${scrub((out.stderr || out.stdout).trim().slice(0, 400))}`);
    }
    return parseJson(out.stdout) as T;
  }

  let fakeProc: ReturnType<typeof Bun.spawn> | undefined;
  let pid: number | undefined;
  const pidArgs = (): string[] => (pid === undefined ? [] : ["--pid", String(pid)]);

  /** get -> set a changed value -> verify -> restore -> verify via `game settings <extra>`. */
  async function settingsRoundTrip(extra: string[], label: string): Promise<string> {
    const get = async (): Promise<[string, string][]> =>
      settingsRows(await game<{ settings?: [string, string][] }>(["game", "settings", ...extra]));
    const before = await get();
    if (before.length === 0) throw new Error("no settings returned");
    const [key, original] = before.find(([, v]) => Number.isFinite(Number(v))) ?? before[0];
    const changed = Number.isFinite(Number(original)) ? String(Number(original) + 1) : `${original}-e2e`;
    await game(["game", "settings", ...extra, "--set", `${key}=${changed}`]);
    if ((await get()).find(([k]) => k === key)?.[1] !== changed) throw new Error(`${key} did not change (${label})`);
    await game(["game", "settings", ...extra, "--set", `${key}=${original}`]);
    if ((await get()).find(([k]) => k === key)?.[1] !== original) throw new Error(`${key} was not restored (${label})`);
    return `${key}: ${original} -> ${changed} -> ${original}`;
  }
  function settingsRows(o: { settings?: [string, string][] }): [string, string][] {
    return o.settings ?? [];
  }

  try {
    if (!opts.dryRun) {
      const listing = Bun.spawnSync(["tasklist", "/FI", "IMAGENAME eq ShooterGame.exe", "/FO", "CSV", "/NH"], { stdout: "pipe" });
      const text = new TextDecoder().decode(listing.stdout ?? new Uint8Array());
      const running = [...text.matchAll(/^"ShooterGame\.exe","(\d+)"/gm)].map((m) => m[1]);
      if (running.length > 0) throw new Error(`ShooterGame.exe is already running (pid ${running.join(", ")}); close ARK or pass --dry-run.`);
    }

    // Settings INI while the game is closed (dry-run: a scratch ini under target/agent-e2e).
    if (opts.dryRun) {
      const iniPath = join(reportDir, "GameUserSettings.ini");
      writeFileSync(
        iniPath,
        "[/Script/Engine.GameUserSettings]\r\nResolutionSizeX=1280\r\nFOV=90\r\n[Scalability]\r\nsg.ResolutionQuality=100\r\n",
      );
      await step("settings (ini file)", async () => `${await settingsRoundTrip(["--ini", iniPath], "ini")} via ${iniPath.replace(root, ".")}`);
    } else {
      await step("settings (ini file)", async () => settingsRoundTrip(["--tiny"], "ini"));
    }

    // Launch (live) or spawn the fake pipe server (dry-run).
    if (opts.dryRun) {
      await step("launch (fake pipe server)", async () => {
        fakeProc = Bun.spawn([process.execPath, selfPath], {
          env: { ...process.env, OPENARK_AGENT_E2E_FAKE: "1" },
          stdout: "pipe",
          stderr: "pipe",
        });
        const ready = await new Promise<number>((resolveReady, rejectReady) => {
          const timer = setTimeout(() => rejectReady(new Error("fake server did not start in 15s")), 15_000);
          (async () => {
            const stdout = fakeProc!.stdout;
            if (!stdout || typeof stdout === "number") {
              clearTimeout(timer);
              rejectReady(new Error("fake server stdout unavailable"));
              return;
            }
            const reader = stdout.getReader();
            const dec = new TextDecoder();
            let buf = "";
            for (;;) {
              const { done, value } = await reader.read();
              if (done) break;
              buf += dec.decode(value, { stream: true });
              const m = buf.match(/FAKE_READY (\d+)/);
              if (m) {
                clearTimeout(timer);
                resolveReady(Number(m[1]));
                return;
              }
            }
            clearTimeout(timer);
            rejectReady(new Error("fake server exited before ready"));
          })();
        });
        pid = ready;
        return `fake pipe \\\\.\\pipe\\openark-agent-${pid}`;
      });
    } else {
      await step("launch Tiny (detached)", async () => {
        const out = await game<{ pid: number; exe: string }>(["launch", "--tiny"]);
        pid = out.pid;
        return `pid ${out.pid} (${out.exe.replace(root, ".")})`;
      });
    }
    if (pid === undefined) throw new Error("no game pid");

    await step("hello", async () => {
      const deadline = Date.now() + (opts.dryRun ? 15_000 : 180_000);
      let lastErr = "";
      while (Date.now() < deadline) {
        try {
          const out = await game<{ text?: string }>(["game", "hello", ...pidArgs(), "--timeout", "15"]);
          return out.text ?? "answered";
        } catch (e) {
          lastErr = e instanceof Error ? e.message : String(e);
          await Bun.sleep(3_000); // watch-run: ok — wait for the payload pipe to answer hello after launch
        }
      }
      throw new Error(`game never answered hello: ${lastErr}`);
    });

    const state = async () =>
      game<{ state?: { phase?: string; player?: { unspent_points?: number } } }>(["game", "state", ...pidArgs()]);

    await step("state", async () => {
      const out = await state();
      return `phase=${out.state?.phase ?? "?"} unspent=${out.state?.player?.unspent_points ?? "?"}`;
    });

    await step("settings (live game)", async () => settingsRoundTrip(pidArgs(), "live"));

    await step("console stat fps", async () => {
      const out = await game<{ text?: string }>(["game", "console", "stat fps", ...pidArgs()]);
      return (out.text ?? "ok").slice(0, 200);
    });

    let serverTarget = opts.server;
    if (!serverTarget) {
      const rows = await game<{ target: string; cluster: boolean }[]>(["servers"]);
      serverTarget = rows.find((r) => r.cluster)?.target ?? rows[0]?.target;
      if (!serverTarget) throw new Error("no server to join (pass --server)");
    }

    // The in-game browser is independent of joining (which uses the address), so a browser
    // failure is recorded and the run continues.
    await step("browser search", async () => {
      const out = await game<{ servers?: { name: string; address: string }[] }>([
        "game",
        "browser",
        ...(opts.browserSearch ? ["--search", opts.browserSearch] : []),
        ...pidArgs(),
        "--timeout",
        "90",
      ]);
      const rows = out.servers ?? [];
      return `${rows.length} row(s)${rows[0] ? `, first: ${rows[0].name} ${rows[0].address}` : ""}`;
    }).catch(() => "");

    const envPassword = opts.passwordEnv ? process.env[opts.passwordEnv] : undefined;
    if (envPassword) secrets.push(envPassword);
    await step("join", async () => {
      const args = ["game", "join", serverTarget!, ...pidArgs(), "--timeout", "240"];
      if (envPassword) {
        await game([...args, "--password-stdin"], envPassword);
        return `joined ${serverTarget} (password via stdin)`;
      }
      if (opts.dryRun) {
        secrets.push("dry-run-password");
        await game([...args, "--password", "dry-run-password"]);
        return `joined ${serverTarget} (fake, password arg)`;
      }
      if (opts.savedPassword) {
        await game([...args, "--use-saved-password"]);
        return `joined ${serverTarget} (saved password)`;
      }
      await game(args);
      return `joined ${serverTarget} (no password)`;
    });

    await step("wait world + spawn", async () => {
      await game(["game", "wait", "world", ...pidArgs(), "--timeout", "180"]);
      const out = await game<{ text?: string }>(["game", "spawn", ...pidArgs(), "--timeout", "180"]);
      return (out.text ?? "spawned").slice(0, 200);
    });

    await step("move + look", async () => {
      await game(["game", "move", "--forward", "1", "--ms", "800", ...pidArgs()]);
      await game(["game", "look", "--yaw", "45", "--pitch", "-5", ...pidArgs()]);
      const out = await state();
      return `phase=${out.state?.phase ?? "?"}`;
    });

    const points = (await state().catch(() => undefined))?.state?.player?.unspent_points ?? 0;
    if (points > 0) {
      await step("level-up", async () => {
        const out = await game<{ text?: string }>(["game", "level-up", opts.stat, ...pidArgs()]);
        return (out.text ?? `+1 ${opts.stat}`).slice(0, 200);
      });
    } else {
      skip("level-up", "no unspent points");
    }

    const learnables = (
      await game<{ engrams?: { name: string; learnable: boolean; learned: boolean }[] }>(["game", "engrams", "--learnable", ...pidArgs()])
    ).engrams?.filter((e) => e.learnable && !e.learned);
    const toLearn = opts.engram ?? learnables?.[0]?.name;
    if (toLearn) {
      await step("learn engram", async () => {
        const out = await game<{ text?: string }>(["game", "learn", toLearn, ...pidArgs()]);
        return (out.text ?? `learned ${toLearn}`).slice(0, 200);
      });
    } else {
      skip("learn engram", "nothing learnable (or --engram not given)");
    }

    await step("action", async () => {
      const out = await game<{ text?: string }>(["game", "action", opts.action, ...pidArgs()]);
      return (out.text ?? `action ${opts.action}`).slice(0, 200);
    });

    // Screenshots are captured by OpenARK from the game window itself (Stage 24.6 #4),
    // so in dry-run (fake pipe pid owns no window) the step writes a stub PNG instead.
    const takeScreenshot = async (path: string): Promise<string> => {
      if (opts.dryRun) {
        writeFileSync(path, Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII=", "base64"));
        return `${path.replace(root, ".")} (dry-run fake; no window to capture)`;
      }
      await game(["game", "screenshot", path, ...pidArgs()]);
      if (!existsSync(path)) throw new Error(`screenshot file missing: ${path}`);
      return path.replace(root, ".");
    };

    await step("screenshot (in world)", async () => takeScreenshot(join(shotsDir, "world.png")));

    await step("disconnect", async () => {
      const out = await game<{ text?: string }>(["game", "disconnect", ...pidArgs()]);
      return (out.text ?? "disconnected").slice(0, 200);
    });

    await step("screenshot (menu)", async () => takeScreenshot(join(shotsDir, "menu.png")));
  } catch (e) {
    console.log(`stopping early: ${scrub(e instanceof Error ? e.message : String(e))}`);
  } finally {
    if (opts.dryRun) {
      fakeProc?.kill();
    } else {
      const stop = await runExe(["stop", "--timeout", "30"]).catch(() => undefined);
      if (!stop || stop.code !== 0) {
        await runExe(["stop", "--force", "--timeout", "10"]).catch(() => undefined);
      }
      steps.push({
        name: "stop",
        status: stop?.code === 0 ? "pass" : "skip",
        ms: 0,
        detail: stop?.code === 0 ? "game closed" : "stop reported a problem; check `OpenARK.exe game status`",
      });
    }
  }

  const failed = steps.filter((s) => s.status === "fail");
  const report = {
    startedAt,
    mode: opts.dryRun ? "dry-run (fake pipe)" : "live",
    exe: opts.exe.replace(root, "."),
    totalMs: Date.now() - t0,
    steps,
    summary: {
      passed: steps.filter((s) => s.status === "pass").length,
      failed: failed.length,
      skipped: steps.filter((s) => s.status === "skip").length,
    },
  };
  writeFileSync(reportPath, JSON.stringify(report, null, 2) + "\n");
  console.log(`\nreport: ${reportPath.replace(root, ".")}`);
  console.log(`passed ${report.summary.passed} · failed ${report.summary.failed} · skipped ${report.summary.skipped} · ${report.totalMs} ms`);
  process.exit(report.summary.failed > 0 ? 1 : 0);
}

// `openark ingame code <probe>`: runs every non-smoke release-gate probe purely in code, simulation,
// or recorded server replay — zero ARK process, zero Wine, zero test host, zero network.
// Captures land in target/bench/<stamp>-ingame-code-<probe>/ so `openark ingame run` records them like any probe.
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dir, "../..");
const openark = join(root, "tools", "openark.ts");

export const CODE_PROBES = [
  "panel",
  "update-button",
  "client-tiny",
  "client-ping",
  "installer-join",
  "phone-server",
  "shrink-gate",
  "crafting",
] as const;
export type CodeProbeId = (typeof CODE_PROBES)[number];

export interface ReplayFixture {
  probe: string;
  captured_at: string;
  captured_from_sha: string;
  source_file: string;
  result: {
    pass: boolean;
    script?: string;
    name?: string;
    metrics?: Record<string, unknown>;
    notes?: string[];
  };
}

export interface ReplayVerdict {
  ok: boolean;
  summary: string;
  problems: string[];
}

/** Validates a recorded real-server capture honestly: a failed capture stays FAILED until fixed and re-recorded. */
export function evaluateReplay(fixture: ReplayFixture): ReplayVerdict {
  const problems: string[] = [];
  const r = fixture.result;
  if (r.pass !== true) {
    problems.push(`recorded real-server capture at ${fixture.captured_from_sha} FAILED (pass=false)`);
    for (const note of r.notes ?? []) problems.push(note);
    const m = (r.metrics ?? {}) as Record<string, Record<string, unknown>>;
    for (const [k, v] of Object.entries(m)) {
      if (v && typeof v === "object" && v.pass === false) {
        const extra = v.picks !== undefined ? ` (picks=${String(v.picks)})` : "";
        problems.push(`${k}: pass=false${extra}`);
      }
    }
  }
  if (fixture.probe === "phone-server") {
    const checks = (r.metrics?.checks ?? {}) as Record<string, boolean>;
    const failed = Object.entries(checks).filter(([, ok]) => ok !== true).map(([k]) => k);
    if (!Object.keys(checks).length) problems.push("phone-server replay has no rule checks");
    if (failed.length) problems.push(`phone-server rules failed: ${failed.join(", ")}`);
  }
  if (fixture.probe === "crafting") {
    const required = [
      "ownCraftFromOpenBox",
      "refusedOwnCraft",
      "ownCraftAfterClose",
      "smithyCraftFromPlayer",
      "ownCraftFromOpenArgentavis",
      "ownCraftFromOpenSmithy",
      "ownCraftFiveInARow",
      "smithyFiveInARow",
      "ownCraftNotEnoughInBox",
      "ownCraftBoxClosedMidBatch",
      "ownCraftBoxOutOfReachMidBatch",
    ];
    const m = (r.metrics ?? {}) as Record<string, Record<string, unknown>>;
    for (const k of required) {
      if (!m[k] || m[k]!.pass !== true) problems.push(`crafting case ${k} missing or failed`);
    }
    const five = m.ownCraftFiveInARow;
    if (five && five.picks !== 5) problems.push(`ownCraftFiveInARow picks=${String(five.picks)} (want 5)`);
    const sfive = m.smithyFiveInARow;
    if (sfive && sfive.picks !== 5) problems.push(`smithyFiveInARow picks=${String(sfive.picks)} (want 5)`);
    const shortBox = m.ownCraftNotEnoughInBox;
    if (shortBox && shortBox.picks !== 0) problems.push(`ownCraftNotEnoughInBox picks=${String(shortBox.picks)} (want 0)`);
    for (const k of ["ownCraftBoxClosedMidBatch", "ownCraftBoxOutOfReachMidBatch"]) {
      if (m[k] && m[k]!.picks !== 2) problems.push(`${k} picks=${String(m[k]!.picks)} (want 2)`);
    }
  }
  if (fixture.probe === "shrink-gate") {
    for (const who of ["raptor", "survivor"]) {
      const s = (r.metrics?.[who] ?? {}) as Record<string, number>;
      if (!(Math.abs((s.through ?? 0) - 0.1) < 0.01 && Math.abs((s.back ?? 0) - 1.0) < 0.01 && Math.abs((s.kept ?? 0) - 0.1) < 0.01)) {
        problems.push(`shrink-gate ${who} scale transition invalid: through=${String(s.through)} back=${String(s.back)} kept=${String(s.kept)}`);
      }
    }
  }
  return {
    ok: problems.length === 0,
    summary: problems.length === 0 ? `${fixture.probe} replay ok (captured at ${fixture.captured_from_sha})` : `${fixture.probe} replay FAILED: ${problems.join("; ")}`,
    problems,
  };
}

/** Validates the Tiny `ark-stream.json` fixture that the patcher writes next to ShooterGame.exe. */
export function validateStreamConfigFixture(raw: string): { ok: boolean; problems: string[] } {
  const problems: string[] = [];
  let cfg: Record<string, unknown>;
  try {
    cfg = JSON.parse(raw) as Record<string, unknown>;
  } catch (e) {
    return { ok: false, problems: [`invalid JSON: ${(e as Error).message}`] };
  }
  if (cfg.schema_version !== 1) problems.push(`schema_version=${String(cfg.schema_version)} (want 1)`);
  if (cfg.perf_hooks_enabled !== true) problems.push(`perf_hooks_enabled=${String(cfg.perf_hooks_enabled)} (want true)`);
  if (typeof cfg.origin_url !== "string" || !cfg.origin_url.startsWith("http")) problems.push("origin_url missing or not http(s)");
  if (typeof cfg.ram_mb !== "number" || cfg.ram_mb <= 0) problems.push(`ram_mb=${String(cfg.ram_mb)} (want > 0)`);
  return { ok: problems.length === 0, problems };
}

/** Evaluates a recorded GitHub release list fixture: v0.1.0 must find a newer non-draft, non-prerelease checksum-pinned exe. */
export function evaluateRecordedReleases(
  releases: { tag_name: string; draft: boolean; prerelease: boolean; assets?: { name: string; size: number; digest?: string | null }[] }[],
  currentTag = "v0.1.0",
): { ok: boolean; latest: string | null; problems: string[] } {
  const parseVer = (t: string) => {
    const m = /^v(\d+)\.(\d+)\.(\d+)$/.exec(t.trim());
    return m ? ([Number(m[1]), Number(m[2]), Number(m[3])] as const) : null;
  };
  const newer = (a: readonly [number, number, number], b: readonly [number, number, number]) =>
    a[0] !== b[0] ? a[0] > b[0] : a[1] !== b[1] ? a[1] > b[1] : a[2] > b[2];
  const cur = parseVer(currentTag);
  if (!cur) return { ok: false, latest: null, problems: [`invalid currentTag ${currentTag}`] };
  const valid = releases
    .filter((r) => !r.draft && !r.prerelease)
    .map((r) => ({ r, v: parseVer(r.tag_name) }))
    .filter((x): x is { r: (typeof releases)[number]; v: readonly [number, number, number] } => x.v !== null && newer(x.v, cur))
    .filter((x) => (x.r.assets ?? []).some((a) => /^OpenARK(-v\d+\.\d+\.\d+)?\.exe$/.test(a.name) && a.size > 0 && /^sha256:[0-9a-f]{64}$/i.test(a.digest ?? "")))
    .sort((a, b) => (newer(b.v, a.v) ? 1 : newer(a.v, b.v) ? -1 : 0));
  if (!valid.length) return { ok: false, latest: null, problems: [`no newer stable checksum-pinned release above ${currentTag}`] };
  return { ok: true, latest: valid[0]!.r.tag_name, problems: [] };
}

function captureDir(probe: string): string {
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  const dir = join(root, "target", "bench", `${stamp}-ingame-code-${probe}`);
  mkdirSync(dir, { recursive: true });
  return dir;
}

function runCmd(cmd: string[], cwd = root, env?: Record<string, string>): { status: number; out: string } {
  const r = spawnSync(cmd[0]!, cmd.slice(1), {
    cwd,
    encoding: "utf8",
    env: env ? { ...process.env, ...env } : process.env,
    maxBuffer: 1 << 26,
    timeout: 600_000,
  });
  return { status: r.status ?? 1, out: `${r.stdout ?? ""}${r.stderr ?? ""}` };
}

async function runPanelProbe(out: string, log: (s: string) => void): Promise<number> {
  // Build ark-panel locally (no test host, no ARK) and start `ark serve` on 127.0.0.1:0 in an isolated temp dir.
  log("[code panel] building ark-panel locally (fast profile, zero test host)");
  const manifest = join(root, "ark-render", "Cargo.toml");
  const build = runCmd(["cargo", "build", "--manifest-path", manifest, "-p", "ark-panel", "--profile", "fast"]);
  if (build.status !== 0) {
    writeFileSync(join(out, "build.log"), build.out);
    log(`[code panel] build failed (exit ${build.status})`);
    return 1;
  }
  const exe = join(root, "target", "fast", process.platform === "win32" ? "ark.exe" : "ark");
  if (!existsSync(exe)) {
    log(`[code panel] FAILED: built binary missing at ${exe}`);
    return 1;
  }
  const scratch = mkdtempSync(join(tmpdir(), "ingame-panel-local-"));
  const cfgPath = join(scratch, "panel.json");
  const arkDir = join(scratch, "ark");
  const runDir = join(scratch, "run");
  mkdirSync(runDir, { recursive: true });
  const env = {
    ARK_CONFIG: cfgPath,
    XDG_RUNTIME_DIR: runDir,
    DBUS_SESSION_BUS_ADDRESS: `unix:path=${join(runDir, "none")}`,
  };
  let child: ReturnType<typeof Bun.spawn> | null = null;
  try {
    const init = runCmd([exe, "init", arkDir, "ingame.invalid"], scratch, env);
    if (init.status !== 0) {
      log(`PANEL_INIT_FAILED: ${init.out.slice(0, 300)}`);
      return 1;
    }
    const cfg = JSON.parse(readFileSync(cfgPath, "utf8")) as Record<string, unknown>;
    const srv = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response("") });
    const port = srv.port;
    srv.stop(true);
    cfg.listen = `127.0.0.1:${port}`;
    cfg.maps = [];
    writeFileSync(cfgPath, JSON.stringify(cfg, null, 2));

    child = Bun.spawn([exe, "serve"], { cwd: scratch, env: { ...process.env, ...env }, stdout: "pipe", stderr: "pipe" });
    const authUrl = `http://127.0.0.1:${port}/api/auth/info`;
    const ready = runCmd(["watch-run", "wait", "--http", authUrl, "--stall", "20", "--quiet"], scratch, env);
    if (ready.status !== 0) {
      log("PANEL_AUTH_INFO_FAILED");
      return 1;
    }
    const authRes = await fetch(authUrl, { signal: AbortSignal.timeout(5000) });
    if (!authRes.ok) {
      log("PANEL_AUTH_INFO_FAILED");
      return 1;
    }
    const authText = await authRes.text();
    const idx = await fetch(`http://127.0.0.1:${port}/`, { signal: AbortSignal.timeout(3000) });
    const idxBytes = (await idx.arrayBuffer()).byteLength;
    const js = await fetch(`http://127.0.0.1:${port}/assets/app.js`, { signal: AbortSignal.timeout(3000) });
    const jsBytes = (await js.arrayBuffer()).byteLength;
    const lines = [
      `PANEL_AUTH_INFO ${authText.trim().slice(0, 400)}`,
      `PANEL_INDEX http=${idx.status} bytes=${idxBytes}`,
      `PANEL_APPJS http=${js.status} bytes=${jsBytes}`,
    ];
    for (const l of lines) log(l);
    writeFileSync(join(out, "panel.txt"), `${lines.join("\n")}\n`);
    writeFileSync(join(out, "auth.json"), `${authText.trim()}\n`);
    return idx.status === 200 && js.status === 200 && jsBytes > 0 ? 0 : 1;
  } finally {
    if (child) {
      try {
        child.kill();
      } catch {}
      try {
        await child.exited;
      } catch {}
    }
    try {
      rmSync(scratch, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    } catch {}
  }
}

export async function codeStep(args: string[]): Promise<number> {
  const probe = args.find((a) => !a.startsWith("--")) ?? "";
  if (!(CODE_PROBES as readonly string[]).includes(probe)) {
    console.error(`usage: openark ingame code <${CODE_PROBES.join("|")}>`);
    return 2;
  }
  const out = captureDir(probe);
  const lines: string[] = [];
  const log = (s: string) => {
    lines.push(s);
    console.log(s);
  };
  const finish = (code: number) => {
    writeFileSync(join(out, "code-probe.txt"), `${lines.join("\n")}\n`);
    return code;
  };

  if (probe === "panel") {
    return finish(await runPanelProbe(out, log));
  }

  if (probe === "update-button") {
    const fixturePath = join(root, "tools", "ingame", "files", "update-button", "releases.json");
    const releases = JSON.parse(readFileSync(fixturePath, "utf8"));
    const ev = evaluateRecordedReleases(releases, "v0.1.0");
    writeFileSync(join(out, "update-check.json"), JSON.stringify({ current_version: "v0.1.0", update_available: ev.ok, latest: ev.latest, problems: ev.problems }, null, 2) + "\n");
    log("update-button: current_version=v0.1.0");
    const rust = runCmd(["cargo", "test", "--manifest-path", join(root, "installer", "Cargo.toml"), "--lib", "releases::tests"]);
    writeFileSync(join(out, "cargo-test.log"), rust.out);
    const passedMatch = /test result: ok\. (\d+) passed/.exec(rust.out);
    log(`update-button: rust releases::tests exit=${rust.status} passed=${passedMatch?.[1] ?? "0"}`);
    if (ev.ok && rust.status === 0) {
      log(`update-button: update_available=true latest=${ev.latest}`);
      log("update-button: passed (recorded release list, zero Wine, zero network)");
      return finish(0);
    }
    for (const p of ev.problems) log(`update-button: FAILED: ${p}`);
    return finish(1);
  }

  if (probe === "client-tiny") {
    const fixturePath = join(root, "tools", "ingame", "files", "tiny", "ark-stream.json");
    const fv = validateStreamConfigFixture(readFileSync(fixturePath, "utf8"));
    writeFileSync(join(out, "stream-config-fixture.json"), JSON.stringify(fv, null, 2) + "\n");
    log(`client-tiny: ark-stream.json fixture ok=${fv.ok}`);
    const rust = runCmd(["cargo", "test", "--manifest-path", join(root, "ark-render", "Cargo.toml"), "-p", "ark-render", "--lib", "stream_config::"]);
    writeFileSync(join(out, "cargo-test.log"), rust.out);
    const passedMatch = /test result: ok\. (\d+) passed/.exec(rust.out);
    log(`client-tiny: stream_config tests exit=${rust.status} passed=${passedMatch?.[1] ?? "0"}`);
    if (fv.ok && rust.status === 0) {
      log("client-tiny: passed (ark-stream.json reader, zero game launch)");
      return finish(0);
    }
    for (const p of fv.problems) log(`client-tiny: FAILED: ${p}`);
    return finish(1);
  }

  if (probe === "client-ping") {
    const modCheck = runCmd([process.execPath, openark, "mod", "check", "--crate", "ark-ui"]);
    writeFileSync(join(out, "mod-check.log"), modCheck.out);
    log(`client-ping: mod check exit=${modCheck.status}`);
    const uiDir = join(out, "ui");
    mkdirSync(uiDir, { recursive: true });
    const ui = runCmd([process.execPath, openark, "mod", "ui", "tame-card", "--out", uiDir]);
    writeFileSync(join(out, "mod-ui.log"), ui.out);
    log(`client-ping: mod ui tame-card exit=${ui.status}`);
    const pingTests = runCmd(["cargo", "test", "--manifest-path", join(root, "ark-render", "Cargo.toml"), "-p", "ark-render", "--lib", "pings::tests"]);
    writeFileSync(join(out, "pings-test.log"), pingTests.out);
    const passedMatch = /test result: ok\. (\d+) passed/.exec(pingTests.out);
    log(`client-ping: pings::tests exit=${pingTests.status} passed=${passedMatch?.[1] ?? "0"}`);
    if (modCheck.status === 0 && ui.status === 0 && pingTests.status === 0) {
      log("client-ping: passed (ping rules + tame-card render, zero game launch)");
      return finish(0);
    }
    log("client-ping: FAILED");
    return finish(1);
  }

  if (probe === "installer-join") {
    const rust = runCmd(["cargo", "test", "--manifest-path", join(root, "installer", "Cargo.toml"), "--lib"]);
    writeFileSync(join(out, "installer-tests.log"), rust.out);
    const m = /test result: ok\. (\d+) passed; (\d+) failed/.exec(rust.out);
    log(`installer-join: installer tests exit=${rust.status} passed=${m?.[1] ?? "0"} failed=${m?.[2] ?? "?"}`);
    if (rust.status === 0 && /closing_the_window_during_a_join_watch_exits_cleanly \.\.\. ok/.test(rust.out)) {
      log("installer-join: closing_the_window_during_a_join_watch_exits_cleanly ... ok");
      log("installer-join: passed (fake-steamapps + unit tests, zero Wine, zero ARK)");
      return finish(0);
    }
    log("installer-join: FAILED");
    return finish(1);
  }

  // Recorded real-server replay probes: phone-server, shrink-gate, crafting.
  const fixturePath = join(root, "tools", "ingame", "files", "replays", `${probe}.json`);
  const fixture = JSON.parse(readFileSync(fixturePath, "utf8")) as ReplayFixture;
  const filter = probe === "phone-server" ? "tames" : probe === "shrink-gate" ? "shrink_gate" : "crafting";
  const modCheck = runCmd([process.execPath, openark, "mod", "check", filter, "--crate", "livemods"]);
  writeFileSync(join(out, "mod-check.log"), modCheck.out);
  log(`${probe}: mod check ${filter} exit=${modCheck.status}`);
  const replay = evaluateReplay(fixture);
  writeFileSync(join(out, "replay.json"), JSON.stringify({ fixture_sha: fixture.captured_from_sha, captured_at: fixture.captured_at, ...replay }, null, 2) + "\n");
  log(`${probe}: ${replay.summary}`);
  if (modCheck.status === 0 && replay.ok) {
    log(`ingame code ${probe}: passed`);
    return finish(0);
  }
  for (const p of replay.problems) log(`${probe}: PROBLEM: ${p}`);
  log(`ingame code ${probe}: FAILED`);
  return finish(1);
}

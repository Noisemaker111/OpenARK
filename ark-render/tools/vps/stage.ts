// Staging gate, HEAD-only deploy, off-PC Wine client runs, and client-sync orchestration.
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, posix, relative, resolve } from "node:path";
import { DETERMINISTIC_FAILURE_RE } from "../bench/winclient.ts";
import { queryVpsWarmStatus } from "../lib/bench-ipc.ts";
import { resolveArkDir, resolveVpsIp, stageTestmapName, WINCLIENT, WINCLIENT_TS } from "../lib/env.ts";
import { findRepoRoot, toPosixPath } from "../lib/repo-paths.ts";
import { checkPanelDistFreshness } from "../lib/panel-dist.ts";
import { ARK_BIN, holdTestmap, REPO, shQuote, SSH_HOST, SSH_OPTS, sshCommandArgs, sshRun, type SshResult, TARGET_DIR } from "../lib/ssh.ts";
import { runUsersSeeCheck } from "../check-users-see.ts";
import { defaultWorkspace, runBuild } from "./build.ts";

export { DETERMINISTIC_FAILURE_RE };

/** True when a client exit code or output indicates a preflight or deterministic failure that must never be retried. */
export function isNonRetryableClientFailure(exitCode: number | null, output = ""): boolean {
  if (exitCode === 2) return true;
  return (
    /PREFLIGHT_FAIL:|DETERMINISTIC_FAIL:|bounced back to MainMenu/i.test(output) ||
    DETERMINISTIC_FAILURE_RE.test(output)
  );
}

/** Whether a dropped client in a staging loop should be relaunched (never on preflight/deterministic failure or fast crash). */
export function shouldRetryClientLaunch(params: { exitCode: number | null; elapsedMs: number; output?: string }): boolean {
  if (isNonRetryableClientFailure(params.exitCode, params.output ?? "")) return false;
  if (params.elapsedMs < 30_000) return false;
  return true;
}

export interface WinclientSyncFile {
  /** Path relative to the entry directory (and to `/srv/ark/winclient/` on the VPS). */
  rel: string;
  /** Local absolute path. */
  abs: string;
  /** Repo-root-relative POSIX path. */
  repoPath: string;
}

export type WinclientSyncRunner = (
  remoteCmd: string,
  opts?: { input?: string | Buffer; capture?: boolean; binary?: boolean },
) => Promise<SshResult>;

const LOCAL_IMPORT_EXTS = [".ts", ".tsx", ".mts", ".js", ".mjs"] as const;
const TS_SCANNER = new Bun.Transpiler({ loader: "ts" });

function resolveLocalImport(fromFile: string, spec: string): string {
  const base = resolve(dirname(fromFile), spec);
  if (existsSync(base) && statSync(base).isFile()) return base;
  for (const ext of LOCAL_IMPORT_EXTS) {
    const candidate = `${base}${ext}`;
    if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
  }
  for (const ext of LOCAL_IMPORT_EXTS) {
    const candidate = join(base, `index${ext}`);
    if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
  }
  throw new Error(`Unresolved local import '${spec}' from ${fromFile}`);
}

/**
 * Walks `entryPath` and every transitive local relative import it depends on.
 * Returns dependencies first (sorted by relative path) and the entry file last so
 * remote uploads never swap `winclient.ts` before its imported modules exist.
 */
export function collectWinclientSyncFiles(entryPath = join(REPO, "tools", "bench", "winclient.ts")): WinclientSyncFile[] {
  const entryAbs = resolve(entryPath);
  const entryDir = dirname(entryAbs);
  const repoRoot = findRepoRoot(entryDir);
  const visited = new Map<string, WinclientSyncFile>();
  const queue = [entryAbs];

  while (queue.length > 0) {
    const cur = queue.shift()!;
    if (visited.has(cur)) continue;
    const rel = toPosixPath(relative(entryDir, cur));
    if (rel.startsWith("../") || rel === "..") {
      throw new Error(`Local import '${cur}' escapes ${entryDir} (${rel}); winclient remote modules must stay under ${entryDir}`);
    }
    visited.set(cur, {
      rel,
      abs: cur,
      repoPath: toPosixPath(relative(repoRoot, cur)),
    });

    const src = readFileSync(cur, "utf8").replace(/^#![^\r\n]*\r?\n/, "");
    for (const imp of TS_SCANNER.scanImports(src)) {
      if (!imp.path.startsWith("./") && !imp.path.startsWith("../")) continue;
      const target = resolveLocalImport(cur, imp.path);
      const targetRel = toPosixPath(relative(entryDir, target));
      if (targetRel.startsWith("../") || targetRel === "..") {
        throw new Error(
          `Local import '${imp.path}' from ${cur} escapes ${entryDir} (${targetRel}); winclient remote modules must stay under ${entryDir}`,
        );
      }
      if (!visited.has(target)) queue.push(target);
    }
  }

  const entry = visited.get(entryAbs)!;
  const deps = [...visited.values()]
    .filter((f) => f.abs !== entryAbs)
    .sort((a, b) => a.rel.localeCompare(b.rel));
  return [...deps, entry];
}

/** Syncs `tools/bench/winclient.ts`, every transitive local module it imports, and the 2-line `winclient.sh` shim onto the VPS. */
export async function syncWinclient(opts?: { entryPath?: string; runner?: WinclientSyncRunner }): Promise<number> {
  const run = opts?.runner ?? sshRun;
  const files = collectWinclientSyncFiles(opts?.entryPath);
  const entry = files[files.length - 1];
  const deps = files.slice(0, -1);

  for (const dep of deps) {
    const remotePath = `${WINCLIENT}/${dep.rel}`;
    const remoteDir = posix.dirname(remotePath);
    const mk = remoteDir !== WINCLIENT ? `mkdir -p ${shQuote(remoteDir)} && ` : "";
    const clean = readFileSync(dep.abs, "utf8").replace(/\r\n/g, "\n");
    const res = await run(
      `${mk}cat > ${shQuote(`${remotePath}.new`)} && mv ${shQuote(`${remotePath}.new`)} ${shQuote(remotePath)}`,
      { input: clean },
    );
    if (res.status !== 0) return res.status ?? 1;
  }

  const clean = readFileSync(entry.abs, "utf8").replace(/\r\n/g, "\n");
  const remoteEntry = `${WINCLIENT}/${entry.rel}`;
  const shim = '#!/usr/bin/env bash\n# Compatibility shim forwarding to the typed Bun runtime (tools/bench/winclient.ts).\nexec bun "$(dirname "$0")/winclient.ts" "$@"\n';
  const r = await run(
    [
      `cat > ${shQuote(`${remoteEntry}.new`)}`,
      `chmod +x ${shQuote(`${remoteEntry}.new`)}`,
      `mv ${shQuote(`${remoteEntry}.new`)} ${shQuote(remoteEntry)}`,
      `printf '%s' ${shQuote(shim)} > ${WINCLIENT}/winclient.sh.new`,
      `chmod +x ${WINCLIENT}/winclient.sh.new`,
      `mv ${WINCLIENT}/winclient.sh.new ${WINCLIENT}/winclient.sh`,
    ].join(" && "),
    { input: clean },
  );
  return r.status ?? 1;
}

/** Runs the "Users see:" check over what a deploy would push; true when it passes. */
export function usersSeeCheck(): boolean {
  const arkTip = spawnSync("git", ["rev-parse", "--verify", "refs/remotes/ark/rust-renderer"], { cwd: REPO, encoding: "utf8" });
  const tip = arkTip.status === 0 ? arkTip.stdout.trim() : "";
  // In-process, one `git log` for the whole range (no cold `bun` subprocess).
  return runUsersSeeCheck(tip ? { range: `${tip}..HEAD` } : { commit: "HEAD" }, REPO);
}

export function cmdDeploy(args: string[]) {
  const dryRun = args.includes("--dry-run");
  const t0 = performance.now();

  const git = (gargs: string[]) => spawnSync("git", gargs, { cwd: REPO, encoding: "utf8" });
  const branch = git(["rev-parse", "--abbrev-ref", "HEAD"]).stdout.trim();
  const sha = git(["rev-parse", "--short", "HEAD"]).stdout.trim();
  const subject = git(["log", "-1", "--pretty=%s", "HEAD"]).stdout.trim();
  const status = git(["status", "--porcelain"]).stdout.trim();

  console.log(`[deploy] branch=${branch} committed HEAD=${sha} ("${subject}")`);
  if (status) {
    const dirtyLines = status.split("\n").filter(Boolean);
    console.error(`[deploy] REFUSED: working tree has ${dirtyLines.length} uncommitted/untracked file(s):`);
    for (const l of dirtyLines.slice(0, 12)) console.error(`  ${l}`);
    if (dirtyLines.length > 12) console.error(`  ... and ${dirtyLines.length - 12} more`);
    console.error(
      "[deploy] Deploys must run from a clean committed checkout, never a dirty shared working tree.\n" +
        "         Commit/clean your tree or deploy from a clean worktree: git worktree add --detach ../ark-deploy HEAD",
    );
    process.exit(1);
  }

  if (!usersSeeCheck()) {
    console.error("[deploy] REFUSED: user-visible change check failed.");
    process.exit(1);
  }

  const dist = checkPanelDistFreshness(REPO);
  if (!dist.ok) {
    console.error(`[deploy] REFUSED: ${dist.message}`);
    process.exit(1);
  }

  console.log("[deploy] deploying committed HEAD only (git push ark HEAD:rust-renderer)");
  if (dryRun) {
    console.log("[deploy] --dry-run: clean tree + Users-see check passed; skipped push");
    return;
  }

  const push = spawnSync("git", ["push", "ark", "HEAD:rust-renderer"], { cwd: REPO, stdio: "inherit" });
  const ms = Math.round(performance.now() - t0);
  console.log(`[deploy] finished in ${(ms / 1000).toFixed(2)}s (exit ${push.status})`);
  process.exit(push.status ?? 1);
}

/**
 * `ark testmap hold` options for a staging copy. Who checks the change decides `--lan`
 * (bIsLanMatch), measured Dec 13 2026:
 * - arkswarm (`--no-client`) needs it: its ticketless bots get no reply to hello without it.
 * - a real client must not have it: a LAN copy never reads its query port, so the payload's
 *   modsync gets no A2S mod list and waits at the main menu.
 */
export function stageHoldArgs(map: string, swarm: boolean): string[] {
  return ["--owner", "staging", "--from-save", map, "--offpc-client", ...(swarm ? ["--lan"] : [])];
}

/** With a client attached the gate's verdict is that client (`--client-mode warm`), unless the caller chose. */
export function stageClientModeArgs(noClient: boolean, forwardArgs: string[]): string[] {
  return noClient || forwardArgs.includes("--client-mode") ? [] : ["--client-mode", "warm"];
}

/**
 * Full staging gate from the PC: ensures a staging testmap cloned from `--map <Map>`'s save
 * is up, connects a real GPU-free headless client to it (unless `--no-client`), runs
 * `ark stage ... --wait-client` on the VPS, and tears down the headless client cleanly.
 */
export async function runStage(args: string[]): Promise<number> {
  const noClient = args.includes("--no-client");
  const pcClient = args.includes("--pc-client");
  const ceIdx = args.indexOf("--client-extra");
  const clientExtra = ceIdx >= 0 ? (args[ceIdx + 1] || "").split(/\s+/).filter(Boolean) : [];
  const rest = args.filter((a, i) => a !== "--no-client" && a !== "--pc-client" && (ceIdx < 0 || (i !== ceIdx && i !== ceIdx + 1)));

  const firstOpt = rest.findIndex((a) => a.startsWith("--"));
  const positional = firstOpt < 0 ? rest : rest.slice(0, firstOpt);
  const forwardArgs = firstOpt < 0 ? [] : rest.slice(firstOpt);

  const changes: [string, string | null][] = [];
  if (positional.length === 1 && positional[0] === "all") changes.push(["all", null]);
  else {
    if (positional.length < 2 || positional.length % 2) {
      console.error("Usage: bun tools/vps.ts stage <kind> <artifact> [<kind> <artifact>...] | all --map <Map>");
      return 1;
    }
    for (let i = 0; i < positional.length; i += 2) changes.push([positional[i], positional[i + 1]]);
    // arkfix last because it may restart the server.
    changes.sort((a, b) => Number(a[0] === "arkfix") - Number(b[0] === "arkfix"));
  }

  const mapIdx = forwardArgs.indexOf("--map");
  if (mapIdx < 0 || !forwardArgs[mapIdx + 1]) {
    console.error("missing --map <Map> for 'bun tools/vps.ts stage'");
    return 1;
  }
  const mapArg = forwardArgs[mapIdx + 1];
  const tmIdx = forwardArgs.indexOf("--testmap");
  const tmName = tmIdx >= 0 && forwardArgs[tmIdx + 1] ? forwardArgs[tmIdx + 1] : stageTestmapName(mapArg);

  let warmReused = false;
  if (!noClient && !pcClient) {
    const w = await queryVpsWarmStatus(tmName);
    if (w.active && w.status?.serving && w.status?.in_body) {
      warmReused = true;
      console.log(`[stage] reusing warm client on '${tmName}' (in_body=true on ${w.status.map}, tick ${w.status.ticks})`);
    }
  }

  let held: { release: () => Promise<void> } | null = null;
  let winclientSynced = false;
  if (!noClient && !pcClient && !warmReused) {
    const sc = await syncWinclient();
    if (sc !== 0) return sc;
    winclientSynced = true;
    const pf = await sshRun(`bun ${shQuote(WINCLIENT_TS)} preflight ${shQuote(mapArg)} ${shQuote(tmName)}`);
    if (pf.status !== 0) return pf.status ?? 2;
  }
  if (!warmReused) {
    console.log(`[stage] holding staging copy '${tmName}' of ${mapArg}'s save...`);
    try {
      held = await holdTestmap(tmName, stageHoldArgs(mapArg, noClient));
    } catch (e) {
      console.error(String(e));
      return 1;
    }
  }
  const st = await sshRun([ARK_BIN, "testmap", "status", tmName, "--json"].map(shQuote).join(" "), { capture: true });
  const info = JSON.parse(String(st.stdout || "{}").trim());

  const clientScript = ["spawn", "wait 1800", "quit", ""].join("\n");
  let launch: () => ReturnType<typeof spawn> = () => spawn("true");
  let cleanup: () => void = () => {};
  const needClient = !noClient && !warmReused;
  if (needClient && pcClient) {
    const script = join(TARGET_DIR, `stage-client-${tmName}.txt`);
    mkdirSync(TARGET_DIR, { recursive: true });
    writeFileSync(script, clientScript);
    const host = resolveVpsIp();
    const connect = `${host}:${info.game_port}?Password=${info.server_password}`;
    console.log(`[stage] connecting the PC's headless client to testmap:${tmName} (${host}:${info.game_port})...`);
    launch = () =>
      spawn(
        "bun",
        [join(REPO, "tools", "bench", "run.ts"), script, "--renderer", "headless", "--no-build", "--connect", connect, "--query-port", String(info.query_port), "--wait"],
        { cwd: REPO, stdio: "inherit" },
      );
    cleanup = () => spawnSync("bun", [join(REPO, "tools", "bench", "run.ts"), "--cleanup"], { cwd: REPO, stdio: "ignore" });
  } else if (needClient) {
    if (!winclientSynced) {
      const sc = await syncWinclient();
      if (sc !== 0) return sc;
    }
    const script = `${WINCLIENT}/scripts/stage-client.txt`;
    await sshRun(`mkdir -p ${WINCLIENT}/scripts && cat > ${script}`, { input: clientScript });
    console.log(`[stage] connecting the VPS's headless client to testmap:${tmName}...`);
    // -tt: when this side goes, the remote run() is hung up and stops its own client.
    launch = () =>
      spawn("ssh", ["-tt", ...SSH_OPTS, SSH_HOST, ...sshCommandArgs(["bun", WINCLIENT_TS, "run", script, tmName, ...clientExtra].map(shQuote).join(" "))], {
        stdio: ["ignore", "pipe", "pipe"],
      });
  }

  let staging = true;
  let clientProc: ReturnType<typeof spawn> | null = null;
  const stopClient = () => {
    staging = false;
    if (clientProc && clientProc.exitCode === null) clientProc.kill();
    cleanup();
  };
  const onSigInt = () => {
    stopClient();
    process.exit(130);
  };
  process.on("SIGINT", onSigInt);

  if (needClient) {
    (async () => {
      while (staging) {
        const started = Date.now();
        let tailOutput = "";
        clientProc = launch();
        const proc = clientProc;
        const tee = (src: NodeJS.ReadableStream | null, dst: NodeJS.WriteStream) => {
          src?.on("data", (d: Buffer) => {
            dst.write(d);
            tailOutput = (tailOutput + d.toString("utf8")).slice(-8192);
          });
        };
        tee(proc.stdout, process.stdout);
        tee(proc.stderr, process.stderr);
        const exitCode = await new Promise<number | null>((res) => proc.on("exit", (c) => res(c)));
        if (!staging) break;
        if (!shouldRetryClientLaunch({ exitCode, elapsedMs: Date.now() - started, output: tailOutput })) {
          const why = isNonRetryableClientFailure(exitCode, tailOutput)
            ? "non-retryable/deterministic failure"
            : "stopped within 30 s of starting";
          console.error(`[stage] client exited (${exitCode}, ${why}); not starting it again`);
          break;
        }
        console.log("[stage] the client was dropped (server restart or lost connection); joining again...");
      }
    })();
  }

  let code: number | null = 0;
  try {
    for (const [kind, artifact] of changes) {
      const stageCmd = [ARK_BIN, "stage", kind, ...(artifact === null ? [] : [artifact]), ...forwardArgs, ...stageClientModeArgs(noClient, forwardArgs), "--testmap", tmName];
      if (needClient && !forwardArgs.includes("--wait-client")) stageCmd.push("--wait-client");
      console.log(`[stage] ${kind} ${artifact ?? "(staged libraries)"} on ${tmName}`);
      const stage = spawn("ssh", [...SSH_OPTS, SSH_HOST, ...sshCommandArgs(stageCmd.map(shQuote).join(" "))], { stdio: "inherit" });
      code = await new Promise<number | null>((res) => stage.on("exit", res));
      if (code !== 0) break;
    }
  } finally {
    process.off("SIGINT", onSigInt);
    if (needClient) stopClient();
    if (held) await held.release();
  }
  return code ?? 1;
}

export async function cmdStage(args: string[]) {
  process.exit(await runStage(args));
}

export async function cmdClient(args: string[]) {
  const valued = ["--testmap", "--map", "--extra", "--payload", "--tiny-mods", "--live-add", "--repeat", "--win64-file"];
  const opt = (n: string) => (args.indexOf(n) >= 0 ? args[args.indexOf(n) + 1] : undefined);
  const scriptArg = args.find((a, i) => !a.startsWith("--") && !valued.includes(args[i - 1]));
  if (!scriptArg) {
    console.error("Usage: bun tools/vps.ts client <script> [--map <Map>] [--testmap <name>] [--keep] [--no-build] [--extra \"<switches>\"] [--payload <signed-dir>] [--tiny-mods <ids>] [--live-add <ids>] [--repeat <n>] [--win64-file <file>]...");
    process.exit(1);
  }
  const scriptPath = existsSync(scriptArg) ? resolve(scriptArg) : join(REPO, "tools", "bench", `${scriptArg}.txt`);
  if (!existsSync(scriptPath)) {
    console.error(`no script ${scriptArg} (looked for ${scriptPath})`);
    process.exit(1);
  }
  const name = scriptPath.replace(/\\/g, "/").split("/").pop()!.replace(/\.txt$/, "");
  const mapArg = opt("--map") ?? "TheIsland";
  const tm = opt("--testmap") ?? "offpc";

  // The slot's loader runs the highest signed payload it has, so a build left unsigned never ran:
  // runs proved the published payload while reading as this checkout's (2026-12-21, a join fix
  // "tested" on the old code). A build is signed as v999.0.0 and staged unless --payload names one.
  let payloadDir = opt("--payload");
  // The loader the slot runs: this build's d3d11.dll, never the host's main-workspace one (before Dec 21 the slot got
  // /srv/ark/dev-build-dll's d3d11.dll whatever this checkout built, so a loader change was never what ran).
  let loaderEnv = "";
  if (!args.includes("--no-build")) {
    const b = await runBuild(["dll"]);
    if (b) process.exit(b);
    const loader = `${defaultWorkspace("dll")}/target/x86_64-pc-windows-msvc/release/d3d11.dll`;
    loaderEnv = `WINCLIENT_DLL=${shQuote(loader)} `;
    const h = await sshRun(`sha256sum ${shQuote(loader)}`, { capture: true });
    console.log(`[client] loader: this checkout's d3d11.dll sha256 ${String(h.stdout).trim().slice(0, 16)} (${loader})`);
    if (!payloadDir) {
      payloadDir = join(TARGET_DIR, "vps-client-payload");
      rmSync(payloadDir, { recursive: true, force: true });
      const s = spawnSync(process.execPath, [join(REPO, "tools", "publish-client-dll.ts"), "--sign-local", payloadDir, "--dll", join(TARGET_DIR, "vps", "ark_payload.dll"), "--tag", "v999.0.0"], { cwd: REPO, stdio: "inherit" });
      if (s.status) process.exit(s.status);
    }
  }
  console.log(payloadDir ? `[client] payload: ${payloadDir} (this checkout's build)` : "[client] payload: the published one (--no-build without --payload)");
  const sc = await syncWinclient();
  if (sc) process.exit(sc);
  const up = await sshRun(`mkdir -p ${WINCLIENT}/scripts && cat > ${WINCLIENT}/scripts/${shQuote(`${name}.txt`)}`, { input: readFileSync(scriptPath) });
  if (up.status) process.exit(up.status ?? 1);

  const ark = (...a: string[]) => [ARK_BIN, ...a].map(shQuote).join(" ");
  let held: { release: () => Promise<void> } | null = null;
  if (!opt("--testmap")) {
    const pf = await sshRun(`bun ${shQuote(WINCLIENT_TS)} preflight ${shQuote(mapArg)} ${shQuote(tm)}`);
    if (pf.status !== 0) process.exit(pf.status ?? 2);
    const upArgs = ["--owner", "offpc-client", "--map", mapArg, "--mods", "", "--offpc-client"];
    if (args.includes("--keep")) {
      const r = await sshRun(ark("testmap", "status", tm, "--json"), { capture: true });
      const online = r.status === 0 && String(r.stdout).includes('"online"');
      if (!online && (await sshRun(ark("testmap", "up", tm, ...upArgs, "--wait"))).status) process.exit(1);
    } else {
      console.log(`[client] holding testmap ${tm} (${mapArg}, no mods, lets the off-PC client in)`);
      held = await holdTestmap(tm, upArgs).catch((e) => {
        console.error(String(e));
        process.exit(1);
      });
    }
  }
  const extra = (opt("--extra") ?? "").split(/\s+/).filter(Boolean);
  // --payload <dir>: a locally signed payload folder (publish-client-dll.ts --sign-local), so
  // the off-PC client runs this checkout's client code; staged into the run's slot only.
  let payloadEnv = "";
  if (payloadDir) {
    const files = readdirSync(payloadDir).filter((n) => /^payload-v\d+\.(dll|manifest\.json)$/.test(n) || n === "state.json");
    if (!files.some((n) => n.endsWith(".dll"))) {
      console.error(`--payload ${payloadDir}: no signed payload-v<N>.dll (make one with publish-client-dll.ts --sign-local)`);
      process.exit(1);
    }
    const remote = `${WINCLIENT}/payloads/${name}`;
    const t = spawnSync("tar", ["-c", "-C", payloadDir, ...files], { maxBuffer: 1 << 30 });
    if (t.status !== 0) {
      console.error(`--payload: tar failed: ${String(t.stderr)}`);
      process.exit(1);
    }
    const up2 = await sshRun(`rm -rf ${shQuote(remote)} && mkdir -p ${shQuote(remote)} && tar -x -C ${shQuote(remote)}`, { input: t.stdout as Buffer });
    if (up2.status) process.exit(up2.status ?? 1);
    payloadEnv = `WINCLIENT_PAYLOAD=${shQuote(remote)} `;
  }
  // --tiny-mods <ids>: the slot lacks these mods and gets them itself (the payload's anonymous
  // SteamCMD job, unpacked into the slot's own Content/Mods), as Tiny does with ARK uninstalled in Steam.
  const tinyMods = opt("--tiny-mods");
  if (tinyMods) payloadEnv += `WINCLIENT_TINY_MODS=${shQuote(tinyMods)} `;
  // --live-add <ids>: added to the testmap's live-mods.txt once the in-world client's script
  // waits on livemods_mounted (a mod added while a player is on).
  const liveAdd = opt("--live-add");
  if (liveAdd) payloadEnv += `WINCLIENT_LIVE_ADD=${shQuote(liveAdd)} `;
  // The watchdog's phase budgets (WINCLIENT_BOOT_BUDGET_S, ..._MENU_, ..._JOIN_, ..._LOAD_, ..._SILENCE_, ..._RUN_)
  // follow this side's env: a cold Wine client on a busy host takes minutes to reach the menu, not the default 60 s.
  payloadEnv += budgetEnv(process.env);
  payloadEnv += loaderEnv;
  // --win64-file <file> (repeatable): copied next to ShooterGame.exe in this run's slot only (an ark-stream.json for
  // Tiny's mode, an ark_opt_override.env), removed after the run.
  const win64Files = args.flatMap((a, i) => (a === "--win64-file" && args[i + 1] ? [args[i + 1]!] : []));
  if (win64Files.length) {
    const remote = `${WINCLIENT}/win64-files/${name}`;
    const up3 = await sshRun(`rm -rf ${shQuote(remote)} && mkdir -p ${shQuote(remote)}`);
    if (up3.status) process.exit(up3.status ?? 1);
    for (const f of win64Files) {
      const put = await sshRun(`cat > ${shQuote(`${remote}/${f.replace(/\\/g, "/").split("/").pop()}`)}`, { input: readFileSync(f) });
      if (put.status) process.exit(put.status ?? 1);
    }
    payloadEnv += `WINCLIENT_WIN64_FILES=${shQuote(remote)} `;
    console.log(`[client] win64 files for this run: ${win64Files.map((f) => f.replace(/\\/g, "/").split("/").pop()).join(", ")}`);
  }
  const runCmd = payloadEnv + ["bun", WINCLIENT_TS, "run", `${WINCLIENT}/scripts/${name}.txt`, tm, ...extra].map(shQuote).join(" ");
  // --repeat <n>: n runs back to back on the same held testmap, then one line per run (did it
  // pass, seconds to the join and into the world) so a flaky step shows as a count, not a hunch.
  const repeat = Math.max(1, Number(opt("--repeat") ?? 1) || 1);
  const runs: ClientRun[] = [];
  let run = { status: 0 as number | null };
  for (let i = 1; i <= repeat; i++) {
    if (repeat > 1) console.log(`[client] run ${i}/${repeat}`);
    let out = "";
    const t0 = Date.now();
    run = await sshRun(runCmd, { onOutput: (b) => (out += b.toString("utf8")) });
    runs.push(clientRun(out, run.status ?? 1, (Date.now() - t0) / 1000));
  }
  await held?.release();
  if (repeat > 1) {
    console.log(clientRunsTable(runs));
    run = { status: runs.every((r) => r.ok) ? 0 : 1 };
  }

  const stamp = new Date().toISOString().replace(/[:T]/g, "-").slice(0, 17).replace(/-(\d\d)-(\d\d)$/, "-$1$2");
  const local = join(TARGET_DIR, "bench", `${stamp}-${name}`, "offpc");
  mkdirSync(local, { recursive: true });
  const tar = await sshRun(`cd "$(ls -d ${WINCLIENT}/runs/*/ | tail -1)" && tar -c .`, { capture: true, binary: true });
  if (tar.status === 0) {
    // Extract by working directory, never `-C C:\...`: GNU tar (Git's) reads `C:` as a remote host, so every run
    // from Windows lost the client's logs while saying they were copied (Dec 21).
    const x = spawnSync("tar", ["-x", "-f", "-"], { cwd: local, input: tar.stdout as Buffer, maxBuffer: 1 << 30 });
    if (x.status === 0) console.log(`[client] results copied to ${relative(REPO, local)} (${readdirSync(local).join(", ") || "empty"})`);
    else console.error(`[client] results NOT copied (tar exit ${x.status}): ${String(x.stderr).trim().slice(0, 300)}`);
  }
  process.exit(run.status ?? 1);
}

/** `WINCLIENT_<PHASE>_BUDGET_S=<n> ` for each budget set in `env` (whole seconds only), for the remote run's command line. */
export function budgetEnv(env: Record<string, string | undefined>): string {
  return Object.entries(env)
    .filter(([k, v]) => /^WINCLIENT_(BOOT|MENU|JOIN|LOAD|SILENCE|RUN)_BUDGET_S$/.test(k) && /^\d+$/.test(v ?? ""))
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([k, v]) => `${k}=${v} `)
    .join("");
}

export interface ClientRun {
  ok: boolean;
  wallS: number;
  /** Seconds after launch the watchdog saw the join sent, and the player in the world. */
  joinS: number | null;
  worldS: number | null;
  verdict: string;
}

/** One `winclient.ts run`'s outcome, read from its streamed watchdog lines. */
export function clientRun(out: string, status: number, wallS: number): ClientRun {
  const at = (phase: string) => {
    const m = out.match(new RegExp(`\\[\\s*(\\d+)s\\] \\[${phase}\\]`));
    return m ? Number(m[1]) : null;
  };
  const failed = out.match(/^FAILED: (.*)$/m)?.[1];
  return { ok: status === 0, wallS: Math.round(wallS), joinS: at("join_sent"), worldS: at("in_world"), verdict: status === 0 ? "ok" : (failed ?? `exit ${status}`) };
}

export function clientRunsTable(runs: ClientRun[]): string {
  const s = (v: number | null) => (v == null ? "-" : `${v}`);
  const lines = runs.map((r, i) => `  ${String(i + 1).padStart(2)}  ${r.ok ? "ok  " : "FAIL"}  join sent ${s(r.joinS).padStart(3)} s  in world ${s(r.worldS).padStart(3)} s  wall ${String(r.wallS).padStart(3)} s  ${r.verdict}`);
  const ok = runs.filter((r) => r.ok).length;
  return [`[client] ${ok}/${runs.length} runs passed`, ...lines].join("\n");
}

export async function cmdClientSync() {
  const game = resolveArkDir();
  const bin = join("ShooterGame", "Binaries", "Win64");
  const tree = [
    "Engine/Content",
    "Engine/Config",
    "Engine/Plugins",
    "Engine/GlobalShaderCache-PCD3D_SM4.bin",
    "Engine/GlobalShaderCache-PCD3D_SM5.bin",
    "ShooterGame/Config",
    "ShooterGame/AssetRegistry.bin",
    "ShooterGame/ShooterGame.uproject",
  ];
  const send = (dir: string, paths: string[], dest: string) => {
    const t = spawn("tar", ["-c", "-C", dir, ...paths], { stdio: ["ignore", "pipe", "inherit"] });
    const s = spawn("ssh", [...SSH_OPTS, SSH_HOST, ...sshCommandArgs(`mkdir -p ${shQuote(dest)} && tar -x -C ${shQuote(dest)}`)], { stdio: ["pipe", "inherit", "inherit"] });
    t.stdout.pipe(s.stdin);
    return new Promise<number>((done) => s.on("exit", (c) => done(c ?? 1)));
  };
  if (await send(join(game, bin), ["ShooterGame.exe", "ShooterGame.pdb"], `${WINCLIENT}/upload`)) process.exit(1);
  if (await send(game, tree, `${WINCLIENT}/upload/tree`)) process.exit(1);
  const sc = await syncWinclient();
  if (sc) process.exit(sc);
  const r = await sshRun(`bun ${shQuote(WINCLIENT_TS)} setup`);
  process.exit(r.status ?? 1);
}

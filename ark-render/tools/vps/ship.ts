// One-command ship (`vps.ts ship`): durable atomic `ark release` (thin push, parallel VPS build + ark-payload, 180B challenge-sign, systemd-run stage/canary/cluster/cutover, inotify watch) with legacy fallback and 1-command rollback.
import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { queryVpsWarmStatus } from "../lib/bench-ipc.ts";
import { stageTestmapName } from "../lib/env.ts";
import { checkPanelDistFreshness } from "../lib/panel-dist.ts";
import { checkModInfra, lockedOutBy, MANIFEST_FILE, parseManifest } from "../../../tools/mod-infra.ts";
import { repoRelativePath, toPosixPath } from "../lib/repo-paths.ts";
import { ARK_BIN, REPO, shQuote, sshRun, TARGET_DIR } from "../lib/ssh.ts";
import { checkWithLiveGuard, parseRollbackFlags, recordWithLiveGuard } from "../lib/live-guard.ts";
import {
  formatGzipRatio,
  signReleaseChallenges,
  type SigningChallenge,
} from "../publish-client-dll.ts";
import { dllMembers, remoteArtifactPath, runBuild } from "./build.ts";
import { runStage, usersSeeCheck } from "./stage.ts";
import { runWarm } from "./warm.ts";

/**
 * Default client build args for `ship`: builds `-p ark-render` ONLY (`ark_payload.dll`),
 * skipping static `ark-loader` (`d3d11.dll`), with `cgu=16, lto=false, opt-level="s"`.
 */
export const SHIP_DLL_BUILD_ARGS = ["ark-payload", "--release"] as const;

/** Derives repo-root-relative source directories whose change means a new client payload (`ark_payload.dll`) from `Cargo.toml` deps. */
export function clientPaths(repoDir = REPO): string[] {
  return dllMembers(repoDir).map((dir) => repoRelativePath(`${dir}/`, repoDir));
}

/** Source whose change means a new client payload (`ark_payload.dll`), relative to the git repo root. */
export const CLIENT_PATHS: readonly string[] = clientPaths();

export interface ShipFacts {
  headSha: string;
  liveSha: string | null;
  clientSha: string | null;
  changedSinceClient: string[] | null;
  skipClient: boolean;
}

export interface ShipPlan {
  deploy: boolean;
  buildClient: boolean;
  clientFiles: string[];
  why: string[];
}

export interface VpsPreflightSnapshot {
  repoTip: string | null;
  liveRelease: {
    release_sha?: string;
    full_sha?: string;
    previous_live_sha?: string | null;
    client_version?: number | null;
    client_sha256?: string | null;
  } | null;
  payloadLatest: {
    version?: number;
    sha256?: string;
    note?: string;
    size?: number;
  } | null;
  supportsRelease: boolean;
  supportsStaging: boolean;
  supportsThinPush: boolean;
  advertisePushOptions: boolean;
  /** Mod ids the cluster lists (panel.json). */
  liveMods: string[];
}

export interface ReleasePrepareJson {
  manifest: {
    release_sha: string;
    full_sha?: string;
    client_version?: number | null;
    client_sha256?: string | null;
    client_size?: number | null;
    client_gzip_size?: number | null;
    rollback_client_version?: number | null;
    signing_challenge?: SigningChallenge | null;
    rollback_signing_challenge?: SigningChallenge | null;
  };
  state: {
    release_sha: string;
    phase: string;
    phase_elapsed_ms?: Record<string, number>;
    artifact_hashes?: Record<string, string>;
    active_unit?: string | null;
    error?: string | null;
    started_at_ms?: number;
    updated_at_ms?: number;
  };
}

export interface ReleaseStatusJson {
  state: ReleasePrepareJson["state"];
  live?: VpsPreflightSnapshot["liveRelease"];
}

/** Single batched VPS pre-flight snippet executed over the persistent SSH mux (~150-250 ms; zero cold `git ls-remote`). */
export const VPS_PREFLIGHT_SCRIPT = `
const fs = require("node:fs");
const cp = require("node:child_process");
const arkBin = process.argv[1] || "/srv/ark/bin/ark";
const readJson = (p) => { try { return JSON.parse(fs.readFileSync(p, "utf8")); } catch { return null; } };
const tip = cp.spawnSync("git", ["--git-dir=/srv/ark/repo.git", "rev-parse", "refs/heads/rust-renderer"], { encoding: "utf8" });
const pushOpt = cp.spawnSync("git", ["--git-dir=/srv/ark/repo.git", "config", "--bool", "receive.advertisePushOptions"], { encoding: "utf8" });
const help = cp.spawnSync(arkBin, ["--help"], { encoding: "utf8" });
const helpText = (help.stdout || "") + "\\n" + (help.stderr || "");
const relHelp = cp.spawnSync(arkBin, ["release", "--help"], { encoding: "utf8" });
const relText = (relHelp.stdout || "") + "\\n" + (relHelp.stderr || "");
let hookText = "";
try { hookText = fs.readFileSync("/srv/ark/repo.git/hooks/post-receive", "utf8"); } catch {}
console.log(JSON.stringify({
  repoTip: tip.status === 0 ? tip.stdout.trim() || null : null,
  liveRelease: readJson("/srv/ark/releases/live.json"),
  payloadLatest: readJson("/srv/ark/client/payload-latest.json"),
  liveMods: readJson("/srv/ark/panel.json")?.mods ?? [],
  supportsRelease: /\\bark release prepare\\b/.test(relText) || /\\bark release\\b/.test(helpText),
  supportsStaging: /\\bark staging\\b/.test(helpText),
  supportsThinPush: hookText.includes("release=1") || hookText.includes("refs/releases/*"),
  advertisePushOptions: pushOpt.status === 0 && pushOpt.stdout.trim() === "true",
}));
`.trim();

/** Parses the JSON emitted by `VPS_PREFLIGHT_SCRIPT` (ignoring any preceding banner/noise lines). */
export function parsePreflightSnapshot(raw: string): VpsPreflightSnapshot | null {
  const line = raw
    .split(/\r?\n/)
    .reverse()
    .find((l) => l.trim().startsWith("{"));
  if (!line) return null;
  try {
    const o = JSON.parse(line) as Record<string, unknown>;
    if (!o || typeof o !== "object") return null;
    return {
      repoTip: typeof o.repoTip === "string" && o.repoTip.trim() ? o.repoTip.trim() : null,
      liveRelease:
        o.liveRelease && typeof o.liveRelease === "object"
          ? (o.liveRelease as VpsPreflightSnapshot["liveRelease"])
          : null,
      payloadLatest:
        o.payloadLatest && typeof o.payloadLatest === "object"
          ? (o.payloadLatest as VpsPreflightSnapshot["payloadLatest"])
          : null,
      supportsRelease: Boolean(o.supportsRelease),
      supportsStaging: Boolean(o.supportsStaging),
      supportsThinPush: Boolean(o.supportsThinPush),
      advertisePushOptions: Boolean(o.advertisePushOptions),
      liveMods: Array.isArray(o.liveMods) ? o.liveMods.map(String) : [],
    };
  } catch {
    return null;
  }
}

/** Parses pretty-printed JSON from `ark release prepare --json` even when preceded by Cargo/sync stdout lines. */
export function parsePrepareJson(raw: string): ReleasePrepareJson | null {
  const text = raw.trim();
  if (!text) return null;
  const starts: number[] = [];
  for (let i = 0; i < text.length; i++) {
    if (text[i] === "{" && (i === 0 || text[i - 1] === "\n")) {
      starts.push(i);
    }
  }
  for (let i = starts.length - 1; i >= 0; i--) {
    try {
      const parsed = JSON.parse(text.slice(starts[i])) as Partial<ReleasePrepareJson>;
      if (parsed && typeof parsed === "object" && parsed.manifest && parsed.state) {
        return parsed as ReleasePrepareJson;
      }
    } catch {}
  }
  return null;
}

/** Parses pretty-printed JSON from `ark release status --json`. */
export function parseReleaseStatusJson(raw: string): ReleaseStatusJson | null {
  const text = raw.trim();
  const idx = text.indexOf("{");
  if (idx < 0) return null;
  try {
    const parsed = JSON.parse(text.slice(idx)) as Partial<ReleaseStatusJson>;
    if (parsed && typeof parsed === "object" && parsed.state) {
      return parsed as ReleaseStatusJson;
    }
  } catch {}
  return null;
}

/** Decides whether `ship` uses the durable atomic `ark release` path or falls back to the legacy path. */
export function selectShipMode(
  preflight: VpsPreflightSnapshot | null,
  opts: { headSha: string; forceLegacy?: boolean; maps?: string },
): { atomic: boolean; reason: string } {
  if (opts.forceLegacy) {
    return { atomic: false, reason: "--legacy requested" };
  }
  if (!preflight) {
    return { atomic: true, reason: "offline dry-run (atomic ark release preview)" };
  }
  if (!preflight.supportsRelease) {
    return {
      atomic: false,
      reason: "VPS ark binary predates 'ark release'; using legacy path to deploy it first",
    };
  }
  if (opts.maps && opts.maps.toLowerCase() !== "all") {
    return {
      atomic: false,
      reason: `subset --maps ${opts.maps} requested; using legacy promote path`,
    };
  }
  const needsPush = preflight.repoTip !== opts.headSha;
  if (needsPush && !preflight.supportsThinPush) {
    return {
      atomic: false,
      reason: "VPS post-receive hook predates thin '-o release=1' push; using legacy path once to update hook",
    };
  }
  return { atomic: true, reason: "VPS supports durable atomic 'ark release'" };
}

function sameCommit(headSha: string, liveSha: string | null): boolean {
  if (!liveSha) return false;
  if (liveSha === headSha) return true;
  return liveSha.length >= 7 && headSha.startsWith(liveSha);
}

export function planShip(f: ShipFacts): ShipPlan {
  const why: string[] = [];
  const deploy = !sameCommit(f.headSha, f.liveSha);
  why.push(
    deploy
      ? `deploy: VPS runs ${f.liveSha?.slice(0, 9) ?? "unknown"}, HEAD is ${f.headSha.slice(0, 9)}`
      : "deploy: HEAD already live",
  );
  let clientChanged: boolean;
  let clientFiles: string[] = [];
  if (f.changedSinceClient === null) {
    clientChanged = true;
    why.push("client: live payload's commit unknown; build and compare bytes");
  } else {
    clientFiles = f.changedSinceClient.filter((p) => {
      const norm = toPosixPath(p);
      return CLIENT_PATHS.some((c) => norm.startsWith(c));
    });
    clientChanged = clientFiles.length > 0;
    why.push(
      clientChanged
        ? `client: ${clientFiles.length} client file(s) changed since payload ${f.clientSha?.slice(0, 9)}`
        : `client: unchanged since payload ${f.clientSha?.slice(0, 9)}`,
    );
  }
  const buildClient = clientChanged && !f.skipClient;
  if (clientChanged && f.skipClient) why.push("client: --skip-client");
  return { deploy, buildClient, clientFiles, why };
}

export function payloadGitSha(note: string | undefined): string | null {
  return /\bgit=([0-9a-f]{7,40})\b/.exec(note ?? "")?.[1] ?? null;
}

export interface PromotePlanJson {
  changes: { kind: string; hash: string; maps: string[]; blocked: boolean; passed: boolean }[];
  canaries: string[];
  in_place: string[];
  handover: string[];
  current: string[];
  /** An empty map (maybe outside --maps) already running these artifacts: the proven canary. */
  proven_by?: string | null;
  refusals: string[];
}

export function parsePromotePlan(out: string): PromotePlanJson | null {
  const line = out.split("\n").reverse().find((l) => l.trim().startsWith("{"));
  if (!line) return null;
  try {
    return JSON.parse(line) as PromotePlanJson;
  } catch {
    return null;
  }
}

export function stagingNeeds(p: PromotePlanJson): { stage: string[]; blocked: string[] } {
  const changing = p.changes.filter((c) => c.maps.length > 0);
  return {
    stage: changing.filter((c) => !c.passed && !c.blocked).map((c) => c.kind),
    blocked: changing.filter((c) => c.blocked).map((c) => `${c.kind} ${c.hash.slice(0, 12)}`),
  };
}

export function formatTimings(rows: [string, number | null][]): string {
  const w = Math.max(...rows.map(([n]) => n.length));
  return rows.map(([n, ms]) => `  ${n.padEnd(w)}  ${ms === null ? "skipped" : `${(ms / 1000).toFixed(2)} s`}`).join("\n");
}

function runPrefixed(label: string, cmd: string, args: string[]): Promise<number> {
  const p = spawn(cmd, args, { cwd: REPO, stdio: ["ignore", "pipe", "pipe"] });
  const pipe = (src: NodeJS.ReadableStream, dst: NodeJS.WriteStream) => {
    let buf = "";
    src.on("data", (d) => {
      buf += String(d);
      const lines = buf.split(/\r?\n/);
      buf = lines.pop() ?? "";
      for (const l of lines) dst.write(`[${label}] ${l}\n`);
    });
    src.on("end", () => buf && dst.write(`[${label}] ${buf}\n`));
  };
  pipe(p.stdout!, process.stdout);
  pipe(p.stderr!, process.stderr);
  return new Promise((done) => p.on("exit", (c) => done(c ?? 1)));
}

async function cmdShipRollback(rest: string[]) {
  const dryRun = rest.includes("--dry-run");
  const offline = rest.includes("--offline");
  const forward = rest.filter((a) => a !== "--dry-run" && a !== "--offline");
  if (dryRun) {
    console.log(`[ship] (dry run) would run: ${ARK_BIN} release rollback${forward.length ? ` ${forward.join(" ")}` : ""}`);
    if (!offline) {
      const st = await sshRun([ARK_BIN, "release", "status"].map(shQuote).join(" "));
      if (st.status !== 0) {
        console.log("[ship] (dry run) release status unavailable on VPS");
      }
    }
    return;
  }
  const t0 = performance.now();
  const r = await sshRun([ARK_BIN, "release", "rollback", ...forward].map(shQuote).join(" "));
  const ms = Math.round(performance.now() - t0);
  if (r.status !== 0) {
    console.error(`[ship] atomic rollback failed (exit ${r.status}) after ${(ms / 1000).toFixed(2)} s`);
    process.exit(r.status ?? 1);
  }
  const st = await sshRun("cat /srv/ark/releases/live.json 2>/dev/null || true", { capture: true });
  try {
    const parsed = JSON.parse(String(st.stdout).trim()) as { full_sha?: string; sha?: string; release_sha?: string };
    const sha = parsed.full_sha || parsed.sha || parsed.release_sha;
    if (sha) {
      const rb = parseRollbackFlags(rest);
      recordWithLiveGuard({ repo: REPO, target: "openark/server-libs", commit: sha, action: "rollback", reason: rb.reason || "vps.ts ship rollback" });
    }
  } catch {}
  console.log(`[ship] atomic rollback finished in ${(ms / 1000).toFixed(2)} s`);
}

export async function cmdShip(args: string[]) {
  if (args[0] === "rollback") {
    await cmdShipRollback(args.slice(1));
    return;
  }

  const has = (f: string) => args.includes(f);
  const opt = (n: string) => {
    const i = args.indexOf(n);
    return i >= 0 && i + 1 < args.length ? args[i + 1] : undefined;
  };
  const dryRun = has("--dry-run");
  const offline = has("--offline");
  if (offline && !dryRun) {
    console.error("--offline only goes with --dry-run");
    process.exit(1);
  }
  const skipClient = has("--skip-client");
  const withClient = has("--with-client");
  const forceLegacy = has("--legacy");
  const foreground = has("--foreground");
  const maps = opt("--maps");
  const stageMap = opt("--stage-map") ?? "TheIsland";
  const clientMode = opt("--client-mode") ?? (withClient ? "warm" : "swarm");
  const note = opt("--note");

  const t0 = performance.now();
  const timings: [string, number | null][] = [];
  const timed = async <T>(name: string, f: () => Promise<T>): Promise<T> => {
    const s = performance.now();
    const r = await f();
    timings.push([name, performance.now() - s]);
    return r;
  };
  const git = (g: string[]) => spawnSync("git", g, { cwd: REPO, encoding: "utf8" });
  // Annotated on the binding (not just the arrow) so TS narrows after `if (!x) fail(...)`.
  const fail: (msg: string) => never = (msg) => {
    console.error(`[ship] ${msg}`);
    process.exit(1);
  };

  const headSha = git(["rev-parse", "HEAD"]).stdout.trim();
  const shortSha = git(["rev-parse", "--short", "HEAD"]).stdout.trim() || headSha.slice(0, 9);
  const subject = git(["log", "-1", "--pretty=%s", "HEAD"]).stdout.trim();
  const dirty = git(["status", "--porcelain"]).stdout.trim();
  if (dirty) {
    const msg = `working tree has uncommitted files; ship deploys committed HEAD only:\n${dirty.split("\n").slice(0, 12).join("\n")}`;
    if (!dryRun) fail(`REFUSED: ${msg}`);
    console.log(`[ship] (dry run) would refuse: ${msg}`);
  }
  if (!usersSeeCheck()) {
    if (!dryRun) fail("REFUSED: user-visible change check failed");
    console.log("[ship] (dry run) would refuse: user-visible change check failed");
  }
  const modRoot = fileURLToPath(new URL("../../../", import.meta.url));
  const modProblems = checkModInfra(modRoot).filter((c) => !c.ok).map((c) => `${c.id}: ${c.detail}`);
  if (modProblems.length) {
    if (!dryRun) fail(`REFUSED: ${modProblems.join("\n")}`);
    console.log(`[ship] (dry run) would refuse: ${modProblems.join("; ")}`);
  }
  const dist = checkPanelDistFreshness(REPO);
  if (!dist.ok) {
    if (!dryRun) fail(`REFUSED: ${dist.message}`);
    console.log(`[ship] (dry run) would refuse: ${dist.message}`);
  }

  let preflight: VpsPreflightSnapshot | null = null;
  let liveSha: string | null = null;
  let payload: { version?: number; sha256?: string; note?: string } = {};

  if (offline) {
    liveSha = git(["rev-parse", "--verify", "refs/remotes/ark/rust-renderer"]).stdout.trim() || null;
  } else {
    const pfRes = await timed("preflight", () =>
      sshRun(`bun -e ${shQuote(VPS_PREFLIGHT_SCRIPT)} -- ${shQuote(ARK_BIN)}`, { capture: true }),
    );
    preflight = parsePreflightSnapshot(String(pfRes.stdout));
    if (!preflight) {
      const err = String(pfRes.stderr || pfRes.stdout).trim().split("\n").pop();
      fail(`batched VPS preflight failed (exit ${pfRes.status}): ${err}`);
    }
    liveSha = preflight.liveRelease?.full_sha || preflight.liveRelease?.release_sha || preflight.repoTip;
    payload = preflight.payloadLatest ?? {};
    const manifest = parseManifest(readFileSync(join(modRoot, MANIFEST_FILE), "utf8"));
    const locked = lockedOutBy(manifest, preflight.liveMods, payload.version ?? 0);
    if (locked.length) {
      if (!dryRun) fail(`REFUSED: players are locked out of the live maps: ${locked.join("; ")}`);
      console.log(`[ship] (dry run) would refuse: ${locked.join("; ")}`);
    }
  }

  const clientSha = payloadGitSha(payload.note);
  let changedSinceClient: string[] | null = null;
  if (clientSha) {
    const d = git(["diff", "--name-only", clientSha, "HEAD"]);
    if (d.status === 0) changedSinceClient = d.stdout.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
  }
  const plan = planShip({ headSha, liveSha, clientSha, changedSinceClient, skipClient });
  for (const w of plan.why) console.log(`[ship] ${w}`);

  const rb = parseRollbackFlags(args);
  let guardChecked: ReturnType<typeof checkWithLiveGuard> | null = null;
  if (!dryRun) {
    try {
      guardChecked = checkWithLiveGuard({
        repo: REPO,
        target: "openark/server-libs",
        commit: headSha,
        liveSha,
        requireClean: true,
        rollback: rb.rollback,
        reason: rb.reason,
        noFetch: rb.noFetch,
      });
    } catch (e) {
      fail(`REFUSED: ${(e as Error).message}`);
    }
    console.log(`[ship] live-guard ok: ${guardChecked.action} ${guardChecked.candidate?.slice(0, 9)} (live ${guardChecked.live?.slice(0, 9) ?? "none"})`);
  }
  const mode = selectShipMode(preflight, { headSha, forceLegacy, maps });
  console.log(`[ship] mode: ${mode.atomic ? "atomic (ark release)" : "legacy"} — ${mode.reason}`);

  if (mode.atomic) {
    await runAtomicReleaseShip({
      headSha,
      shortSha,
      subject,
      dryRun,
      offline,
      stageMap,
      clientMode,
      foreground,
      note,
      preflight,
      payload,
      plan,
      t0,
      timings,
      timed,
      fail,
    });
    if (guardChecked?.candidate) {
      recordWithLiveGuard({
        repo: REPO,
        target: "openark/server-libs",
        commit: guardChecked.candidate,
        prevCommit: guardChecked.live,
        action: rb.rollback ? "rollback" : "deploy",
        reason: rb.reason,
      });
    }
    return;
  }

  await runLegacyShip({
    headSha,
    dryRun,
    offline,
    maps,
    stageMap,
    note,
    payload,
    plan,
    t0,
    timings,
    timed,
    fail,
  });
  if (!dryRun && guardChecked?.candidate) {
    recordWithLiveGuard({
      repo: REPO,
      target: "openark/server-libs",
      commit: guardChecked.candidate,
      prevCommit: guardChecked.live,
      action: rb.rollback ? "rollback" : "deploy",
      reason: rb.reason,
    });
  }
}

async function runAtomicReleaseShip(ctx: {
  headSha: string;
  shortSha: string;
  subject: string;
  dryRun: boolean;
  offline: boolean;
  stageMap: string;
  clientMode: string;
  foreground: boolean;
  note?: string;
  preflight: VpsPreflightSnapshot | null;
  payload: { version?: number; sha256?: string; note?: string };
  plan: ShipPlan;
  t0: number;
  timings: [string, number | null][];
  timed: <T>(name: string, f: () => Promise<T>) => Promise<T>;
  fail: (msg: string) => never;
}) {
  const {
    headSha,
    shortSha,
    subject,
    dryRun,
    offline,
    stageMap,
    clientMode,
    foreground,
    note,
    preflight,
    payload,
    plan,
    t0,
    timings,
    timed,
  } = ctx;
  const fail: (msg: string) => never = ctx.fail;

  const fullNote = `${note ?? `ship ${shortSha}`} git=${headSha.slice(0, 12)}`;
  const remoteClientDll = remoteArtifactPath("ark-payload", { profile: "release" });
  const needsPush = !preflight || preflight.repoTip !== headSha;

  if (dryRun) {
    console.log(
      needsPush
        ? `[ship] would thin-push: git push ark -o release=1 HEAD:rust-renderer (0 early panel restart)`
        : `[ship] commit ${shortSha} already in /srv/ark/repo.git (skipping push)`,
    );
    const parallelSteps = [
      `ark release prepare --sha ${shortSha} --build --json`,
      plan.buildClient && `bun tools/vps.ts build ${[...SHIP_DLL_BUILD_ARGS, "--no-download"].join(" ")}`,
      clientMode === "swarm" && (!preflight || preflight.supportsStaging) && `ark staging up --map ${stageMap}`,
    ].filter(Boolean);
    console.log(`[ship] would run in parallel: ${parallelSteps.join(" + ")}`);
    if (plan.buildClient) {
      const nextVer = (payload.version ?? 0) + 1;
      console.log(
        `[ship] would challenge-sign on PC (<1 ms, 0 MB WAN): v${nextVer} (${remoteClientDll}) + forward-rollback v${nextVer + 1} (live v${payload.version ?? "?"})`,
      );
    }
    if (clientMode === "warm") {
      console.log(`[ship] --with-client: would ensure warm ShooterGame.exe on ${stageTestmapName(stageMap)} before staging`);
    }
    console.log(
      `[ship] would start durable VPS unit: ark release start --sha ${shortSha} --map ${stageMap} --client-mode ${clientMode} --skip-build${foreground ? " --foreground" : ""}`,
    );
    console.log(`[ship] would stream inotify watch: ark release watch --sha ${shortSha}`);
    if (offline) {
      console.log("[ship] --offline: VPS state not queried");
    }
    timings.push(["total", performance.now() - t0]);
    console.log(`[ship] dry run (nothing changed) ${shortSha}\n${formatTimings(timings)}`);
    return;
  }

  // 1. Thin non-mutating push (<50 ms hook, ZERO early live panel restart).
  if (needsPush) {
    await timed("push", async () => {
      if (preflight && !preflight.advertisePushOptions) {
        await sshRun("git --git-dir=/srv/ark/repo.git config receive.advertisePushOptions true", { capture: true });
      }
      const c = await runPrefixed("push", "git", ["push", "ark", "-o", "release=1", "HEAD:rust-renderer"]);
      if (c !== 0) fail(`thin push failed (exit ${c})`);
    });
  } else {
    timings.push(["push", null]);
  }

  // 2. Parallel Phase 1: server/panel release build + ark-payload build (0 MB download) + resident staging check.
  let prepared: ReleasePrepareJson | null = null;
  await timed("build", async () => {
    const prepCmd = [
      ARK_BIN,
      "release",
      "prepare",
      "--sha",
      shortSha,
      "--full-sha",
      headSha,
      "--subject",
      subject,
      "--note",
      fullNote,
      "--build",
      "--json",
    ]
      .map(shQuote)
      .join(" ");

    const jobs: Promise<void>[] = [
      timed("  server_build", async () => {
        const r = await sshRun(prepCmd, {
          capture: true,
          onOutput: (chunk) => {
            const text = chunk.toString("utf8");
            for (const line of text.split(/\r?\n/)) {
              if (/^\[release\]|^\s*Finished |^error/.test(line)) {
                console.log(`[release-build] ${line}`);
              }
            }
          },
        });
        if (r.status !== 0) {
          fail(`ark release prepare --build failed (exit ${r.status}): ${String(r.stderr || r.stdout).trim()}`);
        }
        prepared = parsePrepareJson(String(r.stdout));
        if (!prepared) {
          fail(`ark release prepare --json returned unparseable output:\n${String(r.stdout).slice(-600)}`);
        }
      }),
    ];

    if (plan.buildClient) {
      jobs.push(
        timed("  client_build", async () => {
          const c = await runBuild([...SHIP_DLL_BUILD_ARGS, "--no-download"]);
          if (c !== 0) fail(`client payload build failed (exit ${c})`);
        }),
      );
    }

    if (clientMode === "swarm" && preflight?.supportsStaging) {
      jobs.push(
        (async () => {
          const st = await sshRun([ARK_BIN, "staging", "up", "--map", stageMap].map(shQuote).join(" "));
          if (st.status !== 0) fail(`ark staging up --map ${stageMap} failed (exit ${st.status})`);
        })(),
      );
    }

    await Promise.all(jobs);
  });

  // If --with-client (warm mode), ensure real ShooterGame.exe warm client is ready before durable start.
  if (clientMode === "warm") {
    const tm = stageTestmapName(stageMap);
    const w = await queryVpsWarmStatus(tm);
    const warm = Boolean(w.active && w.status?.serving && w.status?.in_body);
    if (!warm) {
      const c = await timed("warm_up", () => runWarm(["up", "--map", stageMap]));
      if (c !== 0) fail(`warm up failed (exit ${c})`);
    }
  }

  // 3. Stage client DLL on VPS (0 MB WAN transfer) + local <1 ms Ed25519 challenge-sign (+ forward-rollback v(N+1)).
  let primarySig: string | null = null;
  let rollbackSig: string | null = null;
  if (plan.buildClient) {
    const shaCheck = await sshRun(`sha256sum ${shQuote(remoteClientDll)} | cut -d' ' -f1`, { capture: true });
    const builtClientSha = shaCheck.status === 0 ? String(shaCheck.stdout).trim().toLowerCase() : "";
    if (builtClientSha && payload.sha256 && builtClientSha === payload.sha256.toLowerCase()) {
      console.log(`[ship] client payload ${builtClientSha.slice(0, 12)} is already live (v${payload.version}); skipping client manifest`);
      timings.push(["sign", null]);
    } else {
      await timed("sign", async () => {
        const attachCmd = [
          ARK_BIN,
          "release",
          "prepare",
          "--sha",
          shortSha,
          "--full-sha",
          headSha,
          "--subject",
          subject,
          "--artifacts-dir",
          `/srv/ark/releases/${shortSha}`,
          "--client-dll",
          remoteClientDll,
          "--note",
          fullNote,
          "--json",
        ]
          .map(shQuote)
          .join(" ");
        const r = await sshRun(attachCmd, { capture: true });
        if (r.status !== 0) {
          fail(`ark release prepare (attach client DLL) failed (exit ${r.status}): ${String(r.stderr || r.stdout).trim()}`);
        }
        const withClientPrep = parsePrepareJson(String(r.stdout));
        if (!withClientPrep) {
          fail(`ark release prepare (attach client DLL) returned invalid JSON`);
        }
        prepared = withClientPrep;
        const tLocalSign0 = performance.now();
        const signed = signReleaseChallenges(withClientPrep);
        const localSignMs = (performance.now() - tLocalSign0).toFixed(2);
        if (!signed.primary) {
          fail("ark release prepare emitted no signing_challenge for staged client DLL");
        }
        primarySig = signed.primary.sig;
        rollbackSig = signed.rollback?.sig ?? null;
        const rawSize = withClientPrep.manifest.client_size ?? signed.primary.challenge.size;
        const gzSize = withClientPrep.manifest.client_gzip_size ?? 0;
        const sizeStr = gzSize > 0 ? formatGzipRatio(rawSize, gzSize) : `${(rawSize / 1024).toFixed(1)} KB`;
        console.log(
          `[ship] challenge-signed v${signed.primary.challenge.version}${signed.rollback ? ` + forward-rollback v${signed.rollback.challenge.version}` : ""} in ${localSignMs} ms (${sizeStr}, 0 MB WAN)`,
        );
      });
    }
  } else {
    timings.push(["sign", null]);
  }

  // 4. Start durable systemd-run release on VPS (survives PC SSH disconnect from this point on!).
  const startArgs = [
    ARK_BIN,
    "release",
    "start",
    "--sha",
    shortSha,
    "--map",
    stageMap,
    "--client-mode",
    clientMode,
    "--skip-build",
  ];
  if (primarySig) startArgs.push("--sig", primarySig);
  if (rollbackSig) startArgs.push("--rollback-sig", rollbackSig);
  if (foreground) startArgs.push("--foreground");

  const startRes = await sshRun(startArgs.map(shQuote).join(" "));
  if (startRes.status !== 0) {
    fail(`ark release start failed (exit ${startRes.status})`);
  }

  // 5. Stream inotify-backed live progress (`ark release watch --sha <sha>`, zero polling!).
  if (!foreground) {
    const watchRes = await sshRun([ARK_BIN, "release", "watch", "--sha", shortSha].map(shQuote).join(" "));
    if (watchRes.status !== 0) {
      fail(`release ${shortSha} did not reach live (exit ${watchRes.status}); inspect with: bun tools/vps.ts release status --sha ${shortSha}`);
    }
  }

  // 6. Read exact VPS per-phase timings from `ark release status --sha <sha> --json`.
  const statusRes = await sshRun([ARK_BIN, "release", "status", "--sha", shortSha, "--json"].map(shQuote).join(" "), {
    capture: true,
  });
  const parsedStatus = parseReleaseStatusJson(String(statusRes.stdout));
  const pe = parsedStatus?.state.phase_elapsed_ms ?? {};
  timings.push(["stage", pe.staging !== undefined ? pe.staging : null]);
  timings.push(["canary", pe.promoting_canary !== undefined ? pe.promoting_canary : null]);
  timings.push(["cluster", pe.promoting_cluster !== undefined ? pe.promoting_cluster : null]);
  timings.push(["cutover", pe.cutting_over !== undefined ? pe.cutting_over : null]);
  timings.push(["total", performance.now() - t0]);

  console.log(`[ship] shipped atomically ${shortSha}\n${formatTimings(timings)}`);
}

async function runLegacyShip(ctx: {
  headSha: string;
  dryRun: boolean;
  offline: boolean;
  maps?: string;
  stageMap: string;
  note?: string;
  payload: { version?: number; sha256?: string; note?: string };
  plan: ShipPlan;
  t0: number;
  timings: [string, number | null][];
  timed: <T>(name: string, f: () => Promise<T>) => Promise<T>;
  fail: (msg: string) => never;
}) {
  const { headSha, dryRun, offline, maps, stageMap, note, payload, plan, t0, timings, timed } = ctx;
  const fail: (msg: string) => never = ctx.fail;
  const payloadDll = join(TARGET_DIR, "vps", "ark_payload.dll");
  if (dryRun) {
    console.log(
      `[ship] would run in parallel: ${[plan.deploy && "git push ark HEAD:rust-renderer", plan.buildClient && `bun tools/vps.ts build ${SHIP_DLL_BUILD_ARGS.join(" ")}`].filter(Boolean).join(" + ") || "nothing"}`,
    );
  } else {
    await timed("build", async () => {
      const jobs: Promise<void>[] = [];
      if (plan.deploy)
        jobs.push(
          timed("  deploy", () => runPrefixed("deploy", "git", ["push", "ark", "HEAD:rust-renderer"])).then(
            (c) => void (c && fail(`deploy failed (exit ${c})`)),
          ),
        );
      if (plan.buildClient)
        jobs.push(
          timed("  client_build", () => runBuild([...SHIP_DLL_BUILD_ARGS])).then(
            (c) => void (c && fail(`client build failed (exit ${c})`)),
          ),
        );
      await Promise.all(jobs);
    });
  }

  const mapArgs = maps ? ["--maps", maps] : [];
  let promotePlan: PromotePlanJson | null = null;
  if (!offline) {
    const r = await sshRun([ARK_BIN, "promote", "all", ...mapArgs, "--dry-run", "--json"].map(shQuote).join(" "), {
      capture: true,
    });
    promotePlan = parsePromotePlan(String(r.stdout));
    if (!promotePlan) {
      const why = String(r.stderr || r.stdout).trim().split("\n").pop();
      if (!dryRun) fail(`could not read the rollout plan from the VPS: ${why}`);
      console.log(`[ship] rollout plan unavailable (${why}); the VPS's ark predates 'promote all' until the first deploy`);
    }
  } else {
    console.log("[ship] --offline: rollout plan not read from the VPS");
  }
  const needs = promotePlan ? stagingNeeds(promotePlan) : { stage: [], blocked: [] };
  if (promotePlan) {
    for (const c of promotePlan.changes)
      console.log(
        `[ship] ${c.kind} ${c.hash.slice(0, 12)}: ${c.maps.length ? `changes on ${c.maps.join(", ")}` : "already on every map"}${c.blocked ? " (BLOCKED)" : c.maps.length && !c.passed ? " (needs staging)" : ""}`,
      );
    console.log(
      `[ship] rollout: canary [${promotePlan.canaries.join(", ")}] -> in place [${promotePlan.in_place.join(", ")}], handover [${promotePlan.handover.join(", ")}]`,
    );
    if (dryRun && plan.deploy) console.log("[ship] (dry run) the plan above is for the libraries staged now; the deploy would stage HEAD's");
  }
  if (needs.blocked.length) fail(`REFUSED: blocked build(s) ${needs.blocked.join(", ")}; fix and ship a new build`);

  if (needs.stage.length) {
    const tm = stageTestmapName(stageMap);
    if (dryRun) {
      console.log(`[ship] would stage ${needs.stage.join(" + ")} with 'ark stage all' on testmap ${tm}`);
    } else {
      await timed("stage", async () => {
        const w = await queryVpsWarmStatus(tm);
        const warm = Boolean(w.active && w.status?.serving && w.status?.in_body);
        if (!warm) {
          const c = await timed("  warm_up", () => runWarm(["up", "--map", stageMap]));
          if (c) fail(`warm up failed (exit ${c})`);
        }
        const c = await runStage(["all", "--map", stageMap, "--testmap", tm]);
        if (!warm) await runWarm(["down", "--map", stageMap]);
        if (c) fail(`staging failed (exit ${c}); nothing was promoted`);
      });
    }
  } else timings.push(["stage", null]);

  const promoteNeeded = !promotePlan || promotePlan.changes.some((c) => c.maps.length > 0) || plan.deploy;
  if (dryRun) {
    console.log(promoteNeeded ? `[ship] would run: ark promote all${maps ? ` --maps ${maps}` : ""}` : "[ship] every map already runs both libraries; no promote");
  } else if (promoteNeeded) {
    const c = await timed("promote", async () => (await sshRun([ARK_BIN, "promote", "all", ...mapArgs].map(shQuote).join(" "))).status ?? 1);
    if (c) fail(`promote failed (exit ${c}); see the lines above for which map and why`);
  } else timings.push(["promote", null]);

  if (!plan.buildClient) timings.push(["client_publish", null]);
  else if (dryRun)
    console.log(`[ship] would publish ${relative(REPO, payloadDll)} (signed; live v${payload.version ?? "?"} -> next), note "git=${headSha.slice(0, 12)}"`);
  else {
    const bytes = readFileSync(payloadDll);
    const sha = createHash("sha256").update(bytes).digest("hex");
    if (sha === payload.sha256) {
      console.log(`[ship] client payload ${sha.slice(0, 12)} is already live (v${payload.version}); not publishing`);
      timings.push(["client_publish", null]);
    } else {
      // One version everywhere: a changed client payload ships as an app release (its tag is the payload version),
      // never as a free-numbered hot publish from here.
      console.log(`[ship] client payload ${sha.slice(0, 12)} differs from live v${payload.version}; ship it with: bun tools/openark.ts app-release --bump patch`);
      timings.push(["client_publish", null]);
    }
  }

  timings.push(["total", performance.now() - t0]);
  console.log(`[ship] ${dryRun ? "dry run (nothing changed)" : "shipped"} ${headSha.slice(0, 9)}\n${formatTimings(timings)}`);
}

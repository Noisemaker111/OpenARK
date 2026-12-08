// One-command ship (`vps.ts ship`): HEAD deploy, parallel client DLL build, staging, promote all, and signed payload publish.
import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { queryVpsWarmStatus } from "../lib/bench-ipc.ts";
import { stageTestmapName } from "../lib/env.ts";
import { ARK_BIN, REPO, shQuote, sshRun } from "../lib/ssh.ts";
import { runBuild } from "./build.ts";
import { runStage, usersSeeCheck } from "./stage.ts";
import { runWarm } from "./warm.ts";

/**
 * One-command ship (`vps.ts ship`):
 *   Aligned release order:
 *     1. Parallel: `git push ark HEAD:rust-renderer` (post-receive builds & stages `libarkfix.so` /
 *        `liblivemods.so` into `/srv/ark/gate/staging/` without touching live maps, and health-checks
 *        the restarted panel with automatic rollback) + `vps.ts build dll --release` (size-shrunk LTO).
 *     2. `ark stage all` on isolated warm testmap (proves staged server libs before any live map changes).
 *     3. `ark promote all` (canary -> in-place / handover across live maps).
 *     4. `publish-client-dll.ts` (Ed25519-signed `ark_payload.dll` published only after server promote succeeds).
 */
export const SHIP_DLL_BUILD_ARGS = ["dll", "--release"] as const;

/** Source whose change means a new client payload (ark_payload.dll). */
export const CLIENT_PATHS = [
  "crates/ark-contracts/",
  "crates/ark-render/",
  "crates/ark-loader/",
  "crates/ark-loader-abi/",
  "crates/arkpdb/",
  "crates/dxbc/",
];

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
  why: string[];
}

export function planShip(f: ShipFacts): ShipPlan {
  const why: string[] = [];
  const deploy = f.liveSha !== f.headSha;
  why.push(deploy ? `deploy: VPS runs ${f.liveSha?.slice(0, 9) ?? "unknown"}, HEAD is ${f.headSha.slice(0, 9)}` : "deploy: HEAD already live");
  let clientChanged: boolean;
  if (f.changedSinceClient === null) {
    clientChanged = true;
    why.push("client: live payload's commit unknown; build and compare bytes");
  } else {
    const touched = f.changedSinceClient.filter((p) => CLIENT_PATHS.some((c) => p.replace(/\\/g, "/").startsWith(c)));
    clientChanged = touched.length > 0;
    why.push(
      clientChanged
        ? `client: ${touched.length} client file(s) changed since payload ${f.clientSha?.slice(0, 9)}`
        : `client: unchanged since payload ${f.clientSha?.slice(0, 9)}`,
    );
  }
  const buildClient = clientChanged && !f.skipClient;
  if (clientChanged && f.skipClient) why.push("client: --skip-client");
  return { deploy, buildClient, why };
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

export async function cmdShip(args: string[]) {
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
  const keepWarm = has("--keep-warm");
  const maps = opt("--maps");
  const stageMap = opt("--stage-map") ?? "TheIsland";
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
  const fail = (msg: string): never => {
    console.error(`[ship] ${msg}`);
    process.exit(1);
  };

  const headSha = git(["rev-parse", "HEAD"]).stdout.trim();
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

  let liveSha: string | null = null;
  let payload: { version?: number; sha256?: string; note?: string } = {};
  if (offline) {
    liveSha = git(["rev-parse", "--verify", "refs/remotes/ark/rust-renderer"]).stdout.trim() || null;
  } else {
    const [remote, latest] = await Promise.all([
      Promise.resolve(git(["ls-remote", "ark", "refs/heads/rust-renderer"])),
      sshRun("cat /srv/ark/client/payload-latest.json 2>/dev/null || true", { capture: true }),
    ]);
    liveSha = remote.stdout.trim().split(/\s+/)[0] || null;
    try {
      payload = JSON.parse(String(latest.stdout).trim() || "{}");
    } catch {}
  }
  const clientSha = payloadGitSha(payload.note);
  let changedSinceClient: string[] | null = null;
  if (clientSha) {
    const d = git(["diff", "--name-only", clientSha, "HEAD"]);
    if (d.status === 0) changedSinceClient = d.stdout.split("\n").filter(Boolean);
  }
  const plan = planShip({ headSha, liveSha, clientSha, changedSinceClient, skipClient });
  for (const w of plan.why) console.log(`[ship] ${w}`);

  const payloadDll = join(REPO, "target", "vps", "ark_payload.dll");
  if (dryRun) {
    console.log(
      `[ship] would run in parallel: ${[plan.deploy && "git push ark HEAD:rust-renderer", plan.buildClient && `bun tools/vps.ts build ${SHIP_DLL_BUILD_ARGS.join(" ")}`].filter(Boolean).join(" + ") || "nothing"}`,
    );
  } else {
    await timed("build", async () => {
      const jobs: Promise<void>[] = [];
      if (plan.deploy)
        jobs.push(
          timed("  deploy", () => runPrefixed("deploy", "git", ["push", "ark", "HEAD:rust-renderer"])).then((c) => void (c && fail(`deploy failed (exit ${c})`))),
        );
      if (plan.buildClient)
        jobs.push(
          timed("  client_build", () => runBuild([...SHIP_DLL_BUILD_ARGS])).then((c) => void (c && fail(`client build failed (exit ${c})`))),
        );
      await Promise.all(jobs);
    });
  }

  const mapArgs = maps ? ["--maps", maps] : [];
  let promotePlan: PromotePlanJson | null = null;
  if (!offline) {
    const r = await sshRun([ARK_BIN, "promote", "all", ...mapArgs, "--dry-run", "--json"].map(shQuote).join(" "), { capture: true });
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
      console.log(`[ship] would stage ${needs.stage.join(" + ")} with 'ark stage all' on warm testmap ${tm}${keepWarm ? " (kept warm)" : ""}`);
    } else {
      await timed("stage", async () => {
        const w = await queryVpsWarmStatus(tm);
        const warm = Boolean(w.active && w.status?.serving && w.status?.in_body);
        if (!warm) {
          const c = await timed("  warm_up", () => runWarm(["up", "--map", stageMap]));
          if (c) fail(`warm up failed (exit ${c})`);
        }
        const c = await runStage(["all", "--map", stageMap, "--testmap", tm]);
        if (!warm && !keepWarm) await runWarm(["down", "--map", stageMap]);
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
      const fullNote = `${note ?? `ship ${headSha.slice(0, 9)}`} git=${headSha.slice(0, 12)}`;
      const c = await timed("client_publish", () =>
        runPrefixed("publish", "bun", [join(REPO, "tools", "publish-client-dll.ts"), "--no-build", "--dll", payloadDll, "--note", fullNote]),
      );
      if (c) fail(`client publish failed (exit ${c})`);
    }
  }

  timings.push(["total", performance.now() - t0]);
  console.log(`[ship] ${dryRun ? "dry run (nothing changed)" : "shipped"} ${headSha.slice(0, 9)}\n${formatTimings(timings)}`);
}

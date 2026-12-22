// Thin caller for the shared fleet monotonic deploy gate (`tokens-and-context/tools/live-guard.ts`).
// Holds zero ancestry logic of its own.
import { spawnSync } from "node:child_process";
import os from "node:os";
import path from "node:path";

export interface LiveGuardCheckResult {
  ok: boolean;
  code: number;
  target: string;
  candidate: string | null;
  live: string | null;
  trunk: string;
  trunkSha: string | null;
  action: "deploy" | "rollback";
  warnings: string[];
  errors: string[];
  elapsedMs: number;
}

export function liveGuardScript(): string {
  return process.env.LIVE_GUARD_SCRIPT?.trim() || path.join(os.homedir(), "Projects", "tokens-and-context", "tools", "live-guard.ts");
}

export function parseRollbackFlags(args: string[]): { rollback: boolean; reason?: string; noFetch: boolean } {
  const idx = args.indexOf("--reason");
  return {
    rollback: args.includes("--rollback"),
    reason: idx >= 0 && idx + 1 < args.length ? args[idx + 1] : undefined,
    noFetch: args.includes("--no-fetch"),
  };
}

export function checkWithLiveGuard(opts: {
  repo: string;
  target: string;
  commit?: string;
  liveSha?: string | null;
  requireClean?: boolean;
  exactTrunk?: boolean;
  rollback?: boolean;
  reason?: string;
  noFetch?: boolean;
}): LiveGuardCheckResult {
  const bunBin = process.platform === "win32" ? "bun.exe" : "bun";
  const args = [liveGuardScript(), "check", "--repo", opts.repo, "--target", opts.target, "--json"];
  if (opts.commit) args.push("--commit", opts.commit);
  if (opts.liveSha) args.push("--live-sha", opts.liveSha);
  if (opts.requireClean) args.push("--require-clean");
  if (opts.exactTrunk) args.push("--exact-trunk");
  if (opts.noFetch) args.push("--no-fetch");
  if (opts.rollback) {
    args.push("--rollback");
    if (opts.reason) args.push("--reason", opts.reason);
  }
  const r = spawnSync(bunBin, args, { encoding: "utf8", windowsHide: true });
  let parsed: LiveGuardCheckResult | null = null;
  try {
    parsed = JSON.parse((r.stdout || "").trim()) as LiveGuardCheckResult;
  } catch {}
  if (!parsed) {
    const detail = (r.stderr || r.stdout || `live-guard exited ${r.status ?? 1}`).trim();
    throw new Error(`live-guard failed for ${opts.target}: ${detail}`);
  }
  if (r.status !== 0 || !parsed.ok) {
    throw new Error((parsed.errors?.length ? parsed.errors : [`live-guard refused ${opts.target}`]).join("\n"));
  }
  return parsed;
}

export function recordWithLiveGuard(opts: {
  repo: string;
  target: string;
  commit: string;
  prevCommit?: string | null;
  action?: "deploy" | "rollback" | "auto-rollback";
  reason?: string;
  artifactSha256?: string;
}): void {
  const bunBin = process.platform === "win32" ? "bun.exe" : "bun";
  const args = [
    liveGuardScript(),
    "record",
    "--repo",
    opts.repo,
    "--target",
    opts.target,
    "--commit",
    opts.commit,
    "--action",
    opts.action ?? "deploy",
  ];
  if (opts.prevCommit) args.push("--prev", opts.prevCommit);
  if (opts.reason) args.push("--reason", opts.reason);
  if (opts.artifactSha256) args.push("--artifact-sha256", opts.artifactSha256);
  spawnSync(bunBin, args, { encoding: "utf8", windowsHide: true });
}

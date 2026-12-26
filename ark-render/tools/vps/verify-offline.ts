// Fast (<1s) offline repo checks and remote `ark gate verify` command builder for `vps live` and `vps ship`.
import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { checkModInfra } from "../../../tools/mod-infra.ts";
import { addedLinesVsMain, findOffsetArithmetic } from "../../../tools/offset-lint.ts";
import { shQuote } from "../lib/ssh.ts";

export interface OfflineCheckRow {
  name: string;
  ok: boolean;
  detail: string;
}

export interface OfflineRepoCheckReport {
  ok: boolean;
  checks: OfflineCheckRow[];
}

/**
 * Runs the fast offline repo lints that guard `arkfix` and `livemods` before any server binary is promoted:
 * 1. `mod-infra`: built-in mod lockstep, workshop deletion, save paths, config surface.
 * 2. `offset-lint`: no new raw offset arithmetic on game pointers vs `origin/main`.
 * 3. `wire-pdb-lint --source-only`: offline RPC/RepCmd wire schema consistency.
 */
export function runOfflineRepoChecks(repoRoot: string): OfflineRepoCheckReport {
  const checks: OfflineCheckRow[] = [];

  const modBad = checkModInfra(repoRoot).filter((c) => !c.ok);
  checks.push({
    name: "mod-infra",
    ok: modBad.length === 0,
    detail: modBad.length === 0 ? "ok" : modBad.map((c) => `${c.id}: ${c.detail}`).join("; "),
  });

  const added = addedLinesVsMain(repoRoot);
  if (added === null) {
    checks.push({ name: "offset-lint", ok: true, detail: "skipped (no git origin/main ref)" });
  } else {
    const hits = findOffsetArithmetic(added);
    checks.push({
      name: "offset-lint",
      ok: hits.length === 0,
      detail:
        hits.length === 0
          ? `ok (${added.length} added line(s) checked)`
          : `${hits.length} raw offset hit(s): ${hits.slice(0, 3).map((h) => `${h.file}:${h.line}`).join(", ")}`,
    });
  }

  const wireScript = join(repoRoot, "tools", "wire-pdb-lint.ts");
  const wire = spawnSync(process.execPath, [wireScript, "--source-only"], {
    cwd: repoRoot,
    encoding: "utf8",
  });
  const wireOut = `${wire.stdout ?? ""}\n${wire.stderr ?? ""}`.trim();
  checks.push({
    name: "wire-pdb-lint",
    ok: wire.status === 0,
    detail: wire.status === 0 ? "ok (--source-only)" : wireOut.split(/\r?\n/).slice(0, 4).join(" | ") || `exit ${wire.status}`,
  });

  return { ok: checks.every((c) => c.ok), checks };
}

export interface RemoteVerifyOpts {
  kinds: readonly string[];
  arkfix?: string;
  livemods?: string;
  by?: string;
}

/**
 * Builds the exact `ark gate verify` command that runs on the VPS (ELF exports, ShooterGameServer
 * prologues/GOT/globals, isolated `dlopen(RTLD_NOW)`+`dlsym`) and records verified passes in
 * `/srv/ark/gate/passes/` without ever booting `ShooterGameServer`.
 */
export function buildRemoteVerifyCommand(arkBin: string, opts: RemoteVerifyOpts): string {
  const unique = [...new Set(opts.kinds.filter((k) => k === "arkfix" || k === "livemods"))];
  if (unique.length === 0) {
    throw new Error("buildRemoteVerifyCommand requires at least one of arkfix or livemods");
  }
  const argv: string[] = [arkBin, "gate", "verify"];
  if (unique.length === 1) {
    const kind = unique[0]!;
    const libPath = kind === "arkfix" ? opts.arkfix : opts.livemods;
    if (libPath) {
      argv.push(kind, libPath);
    } else {
      argv.push("all");
    }
  } else {
    argv.push("all");
    if (opts.arkfix) argv.push("--arkfix", opts.arkfix);
    if (opts.livemods) argv.push("--livemods", opts.livemods);
  }
  if (opts.by) argv.push("--by", opts.by);
  return argv.map(shQuote).join(" ");
}

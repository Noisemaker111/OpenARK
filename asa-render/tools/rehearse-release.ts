// rehearse-release.ts — Dry-run rehearsal of the exact release.yml + check.yml pipeline.
// Runs every CI gate locally in rehearsal mode: root check, both TypeScript typechecks, the
// `openark release --dry-run` plan, the ark-patcher release build (or `--skip-build` reuse),
// staging of OpenARK.exe + OpenARK.exe.sha256 into a temp dir, SHA-256 verification, the
// pack-patcher isolated-Steam E2E, the forbidden-artifact audit, and temp cleanup.
// Rehearsal only: this tool NEVER runs git push/tag or gh release — asserted by assertRehearsalSafe.
// Usage:
//   bun tools/rehearse-release.ts [--out <report.json>] [--bump patch|minor] [--skip-build] [--keep-temp] [--rehearsal-dir <dir>]

import {
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { Failure, main, verify } from "../lib/run";
import { auditZeroCopyrightedGameFiles, sha256File } from "./pack-patcher.ts";

export const ASA_ROOT = path.resolve(import.meta.dir, "..");
export const REPO_ROOT = path.resolve(ASA_ROOT, "..");
export const ASE_ROOT = path.resolve(REPO_ROOT, "ark-render");
export const PATCHER_MANIFEST = path.join(ASA_ROOT, "crates", "ark-patcher", "Cargo.toml");
export const PATCHER_TARGET_DIR = path.join(ASA_ROOT, "crates", "ark-patcher", "target");
export const PATCHER_EXE_NAME = process.platform === "win32" ? "ark-patcher.exe" : "ark-patcher";
export const PATCHER_EXE_PATH = path.join(PATCHER_TARGET_DIR, "release", PATCHER_EXE_NAME);
export const RELEASE_EXE_NAME = "OpenARK.exe";
export const RELEASE_MANIFEST_NAME = "OpenARK.exe.sha256";
export const DEFAULT_REHEARSAL_DIR = path.join(tmpdir(), "opencode", "openark-release-rehearsal");
export const DEFAULT_OUT_PATH = path.join(tmpdir(), "opencode", "release-rehearsal.json");

export type ReleaseBump = "patch" | "minor";

export interface RehearseOptions {
  outPath: string;
  bump: ReleaseBump;
  skipBuild: boolean;
  keepTemp: boolean;
  rehearsalDir: string;
  /** Test seam: where the built ark-patcher exe is staged from. */
  patcherExePath?: string;
}

export interface CommandSpec {
  name: string;
  argv: string[];
  cwd: string;
  env?: Record<string, string>;
}

export interface CommandResult {
  code: number;
  stdout: string;
  stderr: string;
  ms: number;
}

export type CommandRunner = (cmd: CommandSpec) => Promise<CommandResult>;

export interface StepResult {
  name: string;
  ok: boolean;
  ms: number;
  detail?: string;
}

export interface RehearsalReport {
  all_passed: boolean;
  rehearsal_only: true;
  bump: ReleaseBump;
  skip_build: boolean;
  next_tag: string | null;
  exe_bytes: number | null;
  sha256: string | null;
  steps: StepResult[];
  generated_at: string;
}

export interface ReleasePlanSummary {
  nextTag: string;
  latestTag: string | null;
  workflowCommand: string;
}

export function parseArgs(argv: string[], cwd: string = process.cwd()): RehearseOptions {
  let outPath = DEFAULT_OUT_PATH;
  let bump: ReleaseBump = "minor";
  let skipBuild = false;
  let keepTemp = false;
  let rehearsalDir = DEFAULT_REHEARSAL_DIR;
  const value = (flag: string, i: number): string => {
    const next = argv[i];
    if (!next) throw new Failure(`${flag} requires a value`, 2);
    return next;
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]!;
    if (a === "--out" || a.startsWith("--out=")) {
      const v = a === "--out" ? value("--out", ++i) : a.slice("--out=".length);
      if (!v) throw new Failure("--out requires a file path", 2);
      outPath = path.isAbsolute(v) ? v : path.resolve(cwd, v);
    } else if (a === "--bump" || a.startsWith("--bump=")) {
      const v = a === "--bump" ? value("--bump", ++i) : a.slice("--bump=".length);
      if (v !== "patch" && v !== "minor") throw new Failure(`--bump must be patch|minor, got "${v}"`, 2);
      bump = v;
    } else if (a === "--skip-build") {
      skipBuild = true;
    } else if (a === "--keep-temp") {
      keepTemp = true;
    } else if (a === "--rehearsal-dir" || a.startsWith("--rehearsal-dir=")) {
      const v = a === "--rehearsal-dir" ? value("--rehearsal-dir", ++i) : a.slice("--rehearsal-dir=".length);
      if (!v) throw new Failure("--rehearsal-dir requires a directory path", 2);
      rehearsalDir = path.isAbsolute(v) ? v : path.resolve(cwd, v);
    } else if (a === "-h" || a === "--help") {
      console.log(
        "Usage: bun tools/rehearse-release.ts [--out <report.json>] [--bump patch|minor] [--skip-build] [--keep-temp] [--rehearsal-dir <dir>]",
      );
      process.exit(0);
    } else {
      throw new Failure(`Unknown argument: ${a}`, 2);
    }
  }
  return { outPath, bump, skipBuild, keepTemp, rehearsalDir };
}

/** Top-level argv prefixes that publish for real. A rehearsal must never contain any of them. */
export const FORBIDDEN_COMMAND_PREFIXES: readonly (readonly string[])[] = [
  ["git", "push"],
  ["git", "tag"],
  ["gh", "release", "create"],
  ["gh", "release", "upload"],
  ["gh", "release"],
];

/**
 * Fail closed if any planned command could publish, tag, or push.
 * Also refuses a release-plan command without --dry-run/--rehearsal, and any gh workflow
 * dispatch that is not a dry run.
 */
export function assertRehearsalSafe(commands: readonly CommandSpec[]): void {
  for (const cmd of commands) {
    const argv = cmd.argv;
    const joined = argv.join(" ");
    for (const prefix of FORBIDDEN_COMMAND_PREFIXES) {
      if (prefix.every((part, i) => argv[i] === part)) {
        throw new Failure(`rehearsal safety: forbidden publishing command "${joined}"`, 2);
      }
    }
    const isReleasePlan = argv.some((a) => a.endsWith("openark.ts")) && argv.includes("release");
    if (isReleasePlan && !argv.includes("--dry-run") && !argv.includes("--rehearsal")) {
      throw new Failure(`rehearsal safety: release plan without --dry-run: "${joined}"`, 2);
    }
    if (argv[0] === "gh" && argv.includes("workflow") && argv.includes("run") && joined.includes("dry_run=false")) {
      throw new Failure(`rehearsal safety: publishing workflow dispatch: "${joined}"`, 2);
    }
  }
}

function tscCommand(engineRoot: string): string[] {
  const candidates = [
    path.join(engineRoot, "node_modules", ".bin", process.platform === "win32" ? "tsc.exe" : "tsc"),
    path.join(engineRoot, "node_modules", ".bin", "tsc"),
  ];
  const found = candidates.find((c) => existsSync(c));
  return found ? [found, "--noEmit", "-p", engineRoot] : ["bunx", "tsc", "--noEmit", "-p", engineRoot];
}

/** The check.yml + release.yml gates that are plain commands, in order. */
export function buildGateCommands(opts: RehearseOptions): CommandSpec[] {
  const commands: CommandSpec[] = [
    { name: "root-check", argv: ["bun", "run", "check"], cwd: REPO_ROOT },
    { name: "typecheck-asa", argv: tscCommand(ASA_ROOT), cwd: REPO_ROOT },
    { name: "typecheck-ase", argv: tscCommand(ASE_ROOT), cwd: REPO_ROOT },
    {
      name: "release-plan-dry-run",
      argv: [
        "bun",
        path.join(REPO_ROOT, "tools", "openark.ts"),
        "release",
        "--bump",
        opts.bump,
        "--dry-run",
        "--json",
      ],
      cwd: REPO_ROOT,
    },
  ];
  assertRehearsalSafe(commands);
  return commands;
}

export function buildCargoCommand(): CommandSpec {
  const cmd: CommandSpec = {
    name: "build-ark-patcher-release",
    argv: ["cargo", "build", "--release", "--manifest-path", PATCHER_MANIFEST],
    cwd: REPO_ROOT,
    env: { CARGO_TARGET_DIR: PATCHER_TARGET_DIR },
  };
  assertRehearsalSafe([cmd]);
  return cmd;
}

export function buildPackPatcherCommand(rehearsalDir: string): CommandSpec {
  const cmd: CommandSpec = {
    name: "pack-patcher-e2e",
    argv: [
      "bun",
      path.join(ASA_ROOT, "tools", "pack-patcher.ts"),
      "--skip-build",
      "--out",
      path.join(rehearsalDir, "pack-out"),
    ],
    cwd: ASA_ROOT,
  };
  assertRehearsalSafe([cmd]);
  return cmd;
}

/** Parse `openark release --dry-run --json` stdout; refuses anything that is not a rehearsal plan. */
export function parseReleasePlan(stdout: string): ReleasePlanSummary {
  const start = stdout.indexOf("{");
  if (start < 0) throw new Failure(`release plan: no JSON object in output: ${stdout.slice(0, 200)}`, 1);
  let parsed: Record<string, unknown>;
  try {
    parsed = JSON.parse(stdout.slice(start)) as Record<string, unknown>;
  } catch {
    throw new Failure("release plan: output is not valid JSON", 1);
  }
  const nextTag = parsed.nextTag;
  if (typeof nextTag !== "string" || !/^v\d+\.\d+\.\d+$/.test(nextTag)) {
    throw new Failure(`release plan: missing/invalid nextTag (${String(nextTag)})`, 1);
  }
  if (parsed.mode !== "rehearsal" || parsed.rehearsal !== true) {
    throw new Failure(`release plan mode is "${String(parsed.mode)}", expected rehearsal; refusing to continue`, 1);
  }
  return {
    nextTag,
    latestTag: typeof parsed.latestTag === "string" ? parsed.latestTag : null,
    workflowCommand: typeof parsed.workflowCommand === "string" ? parsed.workflowCommand : "",
  };
}

export interface StagedRelease {
  exePath: string;
  manifestPath: string;
  sha256: string;
  exeBytes: number;
}

/** Stage OpenARK.exe + OpenARK.exe.sha256 (`<hash>  OpenARK.exe\n`, as sha256sum -c expects) into `<rehearsalDir>/dist-release`. */
export function stageRelease(exeSrc: string, rehearsalDir: string): StagedRelease {
  if (!existsSync(exeSrc)) throw new Failure(`ark-patcher exe not found at ${exeSrc} (build it first or drop --skip-build)`, 1);
  const dir = path.join(rehearsalDir, "dist-release");
  mkdirSync(dir, { recursive: true });
  const exePath = path.join(dir, RELEASE_EXE_NAME);
  copyFileSync(exeSrc, exePath);
  const sha256 = sha256File(exePath);
  const manifestPath = path.join(dir, RELEASE_MANIFEST_NAME);
  writeFileSync(manifestPath, `${sha256}  ${RELEASE_EXE_NAME}\n`, "utf8");
  return { exePath, manifestPath, sha256, exeBytes: statSync(exePath).size };
}

export interface Sha256VerifyResult {
  ok: boolean;
  expected: string;
  actual: string;
  filename: string;
}

/** Verify a `<hash>  <filename>` manifest against the staged exe bytes. */
export function verifySha256Manifest(exePath: string, manifestPath: string): Sha256VerifyResult {
  const actual = existsSync(exePath) ? sha256File(exePath) : "";
  const text = existsSync(manifestPath) ? readFileSync(manifestPath, "utf8") : "";
  const m = /^([0-9a-fA-F]{64})\s+\*?(\S+)\s*$/.exec(text.split(/\r?\n/)[0]?.trim() ?? "");
  const expected = m?.[1]?.toLowerCase() ?? "";
  const filename = m?.[2] ?? "";
  const nameOk = path.basename(filename) === path.basename(exePath);
  return { ok: Boolean(m) && nameOk && expected === actual && actual !== "", expected, actual, filename };
}

/** Forbidden game/legacy artifact audit over a staged/packaged tree (includes FORBIDDEN_LEGACY_FILENAMES). */
export function auditStagedRelease(dir: string): { ok: boolean; checked: number; violations: string[] } {
  return auditZeroCopyrightedGameFiles(dir);
}

export function listDirFiles(dir: string): string[] {
  if (!existsSync(dir)) return [];
  const out: string[] = [];
  for (const ent of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, ent.name);
    if (ent.isDirectory()) out.push(...listDirFiles(full).map((r) => `${ent.name}/${r}`));
    else if (ent.isFile()) out.push(ent.name);
  }
  return out.sort();
}

/** Write the JSON report atomically: temp file in the same directory, then rename over the target. */
export function writeReportAtomic(outPath: string, report: RehearsalReport): void {
  mkdirSync(path.dirname(outPath), { recursive: true });
  const tmp = `${outPath}.tmp-${process.pid}`;
  try {
    writeFileSync(tmp, `${JSON.stringify(report, null, 2)}\n`, "utf8");
    renameSync(tmp, outPath);
  } finally {
    rmSync(tmp, { force: true });
  }
}

const tail = (s: string, n = 600): string => s.trim().split(/\r?\n/).slice(-6).join(" | ").slice(-n);

export const defaultRunner: CommandRunner = async (cmd) => {
  const t0 = performance.now();
  const proc = Bun.spawn(cmd.argv, {
    cwd: cmd.cwd,
    env: { ...process.env, ...cmd.env },
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, code] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { code, stdout, stderr, ms: performance.now() - t0 };
};

interface NamedStep {
  name: string;
  run: () => Promise<string | void>;
}

/** Run steps in order, stopping at the first failure (fail-closed, like CI). Never throws. */
export async function runSteps(steps: readonly NamedStep[]): Promise<StepResult[]> {
  const results: StepResult[] = [];
  for (const s of steps) {
    const t0 = performance.now();
    try {
      const detail = await s.run();
      results.push({ name: s.name, ok: true, ms: performance.now() - t0, ...(detail ? { detail: String(detail) } : {}) });
    } catch (e) {
      results.push({
        name: s.name,
        ok: false,
        ms: performance.now() - t0,
        detail: (e instanceof Error ? e.message : String(e)).slice(0, 800),
      });
      break;
    }
  }
  return results;
}

async function runCommandChecked(cmd: CommandSpec, runner: CommandRunner): Promise<CommandResult> {
  const res = await runner(cmd);
  if (res.code !== 0) {
    const why = tail(res.stderr) || tail(res.stdout);
    throw new Failure(`${cmd.argv.join(" ")} exited ${res.code}${why ? `: ${why}` : ""}`, 1);
  }
  return res;
}

export async function runRehearsal(opts: RehearseOptions, runner: CommandRunner = defaultRunner): Promise<RehearsalReport> {
  const exeSrc = opts.patcherExePath ?? PATCHER_EXE_PATH;
  const state: { nextTag: string | null; staged: StagedRelease | null } = { nextTag: null, staged: null };
  const gateCommands = buildGateCommands(opts);
  const packCmd = buildPackPatcherCommand(opts.rehearsalDir);
  assertRehearsalSafe([...gateCommands, ...(opts.skipBuild ? [] : [buildCargoCommand()]), packCmd]);

  const steps: NamedStep[] = gateCommands.map((cmd) => ({
    name: cmd.name,
    run: async () => {
      const res = await runCommandChecked(cmd, runner);
      if (cmd.name === "release-plan-dry-run") {
        const plan = parseReleasePlan(res.stdout);
        state.nextTag = plan.nextTag;
        return `next_tag=${plan.nextTag} workflow="${plan.workflowCommand}"`;
      }
      return `${cmd.argv.join(" ")} (${Math.round(res.ms)}ms)`;
    },
  }));

  steps.push({
    name: "build-ark-patcher-release",
    run: async () => {
      if (opts.skipBuild) {
        if (!existsSync(exeSrc)) throw new Failure(`--skip-build but no exe at ${exeSrc}`, 1);
        return `reused existing ${exeSrc} (${statSync(exeSrc).size} bytes)`;
      }
      await runCommandChecked(buildCargoCommand(), runner);
      if (!existsSync(exeSrc)) throw new Failure(`cargo build produced no exe at ${exeSrc}`, 1);
      return exeSrc;
    },
  });

  steps.push({
    name: "stage-release-assets",
    run: async () => {
      state.staged = stageRelease(exeSrc, opts.rehearsalDir);
      return `${RELEASE_EXE_NAME} ${state.staged.exeBytes} bytes sha256=${state.staged.sha256}`;
    },
  });

  steps.push({
    name: "verify-sha256-manifest",
    run: async () => {
      if (!state.staged) throw new Failure("nothing staged", 1);
      const v = verifySha256Manifest(state.staged.exePath, state.staged.manifestPath);
      if (!v.ok) throw new Failure(`SHA-256 manifest mismatch: expected ${v.expected}, actual ${v.actual}, file ${v.filename}`, 1);
      return `sha256=${v.actual}`;
    },
  });

  steps.push({
    name: "pack-patcher-e2e",
    run: async () => {
      await runCommandChecked(packCmd, runner);
      return `pack-out=${path.join(opts.rehearsalDir, "pack-out")}`;
    },
  });

  steps.push({
    name: "forbidden-artifact-audit",
    run: async () => {
      const dirs = [path.join(opts.rehearsalDir, "dist-release"), path.join(opts.rehearsalDir, "pack-out")];
      const checked = dirs.reduce((n, d) => n + listDirFiles(d).length, 0);
      const violations = dirs.flatMap((d) => auditStagedRelease(d).violations);
      if (violations.length > 0) throw new Failure(`forbidden artifacts: ${violations.join("; ")}`, 1);
      for (const d of dirs) {
        if (!auditStagedRelease(d).ok) throw new Failure(`audit failed for ${d} (empty or missing tree)`, 1);
      }
      return `${checked} files checked, 0 violations`;
    },
  });

  steps.push({
    name: "cleanup-temp-rehearsal-dir",
    run: async () => {
      if (opts.keepTemp) return `kept ${opts.rehearsalDir}`;
      rmSync(opts.rehearsalDir, { recursive: true, force: true });
      return `removed ${opts.rehearsalDir}`;
    },
  });

  let results: StepResult[] = [];
  try {
    results = await runSteps(steps);
  } finally {
    if (!opts.keepTemp) rmSync(opts.rehearsalDir, { recursive: true, force: true });
  }

  const report: RehearsalReport = {
    all_passed: results.length === steps.length && results.every((r) => r.ok),
    rehearsal_only: true,
    bump: opts.bump,
    skip_build: opts.skipBuild,
    next_tag: state.nextTag,
    exe_bytes: state.staged?.exeBytes ?? null,
    sha256: state.staged?.sha256 ?? null,
    steps: results,
    generated_at: new Date().toISOString(),
  };
  writeReportAtomic(opts.outPath, report);
  return report;
}

if (import.meta.main) {
  main("rehearse-release", async (args) => {
    const opts = parseArgs(args);
    const report = await runRehearsal(opts);
    console.log(JSON.stringify(report, null, 2));
    if (!report.all_passed) {
      const failed = report.steps.filter((s) => !s.ok).map((s) => s.name).join(", ");
      throw new Failure(`release rehearsal failed at: ${failed || "unknown"} (report: ${opts.outPath})`, 1);
    }
    await verify("rehearsal report written atomically with all_passed=true", () =>
      existsSync(opts.outPath) ? JSON.parse(readFileSync(opts.outPath, "utf8")).all_passed === true : false,
    );
  });
}

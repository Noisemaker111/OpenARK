// rehearse-release.test.ts — pure-core + injected-runner tests for tools/rehearse-release.ts.
import { describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import {
  DEFAULT_OUT_PATH,
  RELEASE_EXE_NAME,
  assertRehearsalSafe,
  auditStagedRelease,
  buildGateCommands,
  buildPackPatcherCommand,
  parseArgs,
  parseReleasePlan,
  runRehearsal,
  runSteps,
  stageRelease,
  verifySha256Manifest,
  writeReportAtomic,
  type CommandRunner,
  type RehearseOptions,
  type RehearsalReport,
} from "./rehearse-release.ts";

function tmp(prefix: string): string {
  return mkdtempSync(path.join(tmpdir(), prefix));
}

const baseOpts = (over: Partial<RehearseOptions> = {}): RehearseOptions => ({
  outPath: path.join(tmpdir(), "rr-test-report.json"),
  bump: "minor",
  skipBuild: true,
  keepTemp: false,
  rehearsalDir: path.join(tmpdir(), "rr-test-rehearsal"),
  ...over,
});

describe("parseArgs", () => {
  test("defaults: minor bump, build on, temp report path", () => {
    const o = parseArgs([], "/repo");
    expect(o.bump).toBe("minor");
    expect(o.skipBuild).toBe(false);
    expect(o.keepTemp).toBe(false);
    expect(o.outPath).toBe(DEFAULT_OUT_PATH);
  });

  test("parses --out (both forms), --bump, --skip-build, --keep-temp, --rehearsal-dir", () => {
    const o = parseArgs(
      ["--out", "reports/r.json", "--bump=patch", "--skip-build", "--keep-temp", "--rehearsal-dir", "tmp-reh"],
      "/repo",
    );
    expect(o.outPath).toBe(path.resolve("/repo", "reports/r.json"));
    expect(o.bump).toBe("patch");
    expect(o.skipBuild).toBe(true);
    expect(o.keepTemp).toBe(true);
    expect(o.rehearsalDir).toBe(path.resolve("/repo", "tmp-reh"));
    expect(parseArgs(["--out=/abs/r.json"], "/repo").outPath).toBe("/abs/r.json");
  });

  test("rejects unknown args, bad bump, and missing values", () => {
    expect(() => parseArgs(["--bogus"], "/repo")).toThrow("Unknown argument");
    expect(() => parseArgs(["--bump", "major"], "/repo")).toThrow("patch|minor");
    expect(() => parseArgs(["--out"], "/repo")).toThrow("requires a value");
  });
});

describe("rehearsal safety", () => {
  test("gate + pack commands are CI-parity and contain no publishing command", () => {
    const gates = buildGateCommands(baseOpts());
    expect(gates.map((g) => g.name)).toEqual(["root-check", "typecheck-asa", "typecheck-ase", "release-plan-dry-run"]);
    expect(gates[0]!.argv).toEqual(["bun", "run", "check"]);
    const plan = gates[3]!;
    expect(plan.argv).toContain("--dry-run");
    expect(plan.argv).toContain("--json");
    expect(plan.argv).toContain("minor");
    const pack = buildPackPatcherCommand("/reh");
    expect(pack.argv).toContain("--skip-build");
    expect(() => assertRehearsalSafe([...gates, pack])).not.toThrow();
  });

  test("assertRehearsalSafe rejects git push/tag, gh release, and non-dry-run plans", () => {
    const mk = (argv: string[]) => ({ name: "x", argv, cwd: "/r" });
    expect(() => assertRehearsalSafe([mk(["git", "push", "origin", "main"])])).toThrow("forbidden publishing");
    expect(() => assertRehearsalSafe([mk(["git", "tag", "v1.0.0"])])).toThrow("forbidden publishing");
    expect(() => assertRehearsalSafe([mk(["gh", "release", "create", "v1"])])).toThrow("forbidden publishing");
    expect(() => assertRehearsalSafe([mk(["bun", "tools/openark.ts", "release", "--bump", "minor"])])).toThrow("--dry-run");
    expect(() =>
      assertRehearsalSafe([mk(["gh", "workflow", "run", "release.yml", "-f", "dry_run=false"])]),
    ).toThrow("publishing workflow");
  });
});

describe("stageRelease + verifySha256Manifest", () => {
  test("stages OpenARK.exe + manifest and verifies; tampering fails", () => {
    const dir = tmp("rr-stage-");
    try {
      const src = path.join(dir, "ark-patcher.exe");
      writeFileSync(src, "fake-patcher-bytes");
      const staged = stageRelease(src, path.join(dir, "reh"));
      expect(staged.exeBytes).toBe("fake-patcher-bytes".length);
      expect(readFileSync(staged.manifestPath, "utf8")).toBe(`${staged.sha256}  ${RELEASE_EXE_NAME}\n`);
      const v = verifySha256Manifest(staged.exePath, staged.manifestPath);
      expect(v.ok).toBe(true);
      expect(v.actual).toBe(staged.sha256);

      writeFileSync(staged.exePath, "tampered");
      expect(verifySha256Manifest(staged.exePath, staged.manifestPath).ok).toBe(false);

      writeFileSync(staged.exePath, "fake-patcher-bytes");
      writeFileSync(staged.manifestPath, `${"0".repeat(64)}  ${RELEASE_EXE_NAME}\n`);
      expect(verifySha256Manifest(staged.exePath, staged.manifestPath).ok).toBe(false);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("audit flags the frozen legacy renderer artifact", () => {
    const dir = tmp("rr-audit-");
    try {
      writeFileSync(path.join(dir, "ark_renderer_host.dll"), "legacy");
      const a = auditStagedRelease(dir);
      expect(a.ok).toBe(false);
      expect(a.violations.join(" ")).toContain("ark_renderer_host.dll");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("parseReleasePlan", () => {
  test("extracts nextTag from dry-run JSON and refuses publish plans", () => {
    const plan = parseReleasePlan(
      JSON.stringify({ nextTag: "v0.2.0", latestTag: "v0.1.0", mode: "rehearsal", rehearsal: true, workflowCommand: "gh workflow run release.yml --ref main -f bump=minor -f dry_run=true" }),
    );
    expect(plan.nextTag).toBe("v0.2.0");
    expect(() =>
      parseReleasePlan(JSON.stringify({ nextTag: "v0.2.0", mode: "publish", rehearsal: false })),
    ).toThrow("rehearsal");
    expect(() => parseReleasePlan("no json here")).toThrow("no JSON");
  });
});

describe("writeReportAtomic", () => {
  test("writes, overwrites, and leaves no temp file behind", () => {
    const dir = tmp("rr-report-");
    try {
      const out = path.join(dir, "nested", "report.json");
      const report = {
        all_passed: true,
        rehearsal_only: true,
        bump: "minor",
        skip_build: true,
        next_tag: "v1.0.0",
        exe_bytes: 3,
        sha256: "abc",
        steps: [],
        generated_at: "2026-01-01T00:00:00.000Z",
      } as RehearsalReport;
      writeReportAtomic(out, report);
      expect(JSON.parse(readFileSync(out, "utf8")).all_passed).toBe(true);
      writeReportAtomic(out, { ...report, all_passed: false });
      expect(JSON.parse(readFileSync(out, "utf8")).all_passed).toBe(false);
      expect(existsSync(`${out}.tmp-${process.pid}`)).toBe(false);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("runSteps failure propagation", () => {
  test("stops at the first failure and does not run later steps", async () => {
    const ran: string[] = [];
    const results = await runSteps([
      { name: "a", run: async () => { ran.push("a"); } },
      { name: "b", run: async () => { ran.push("b"); throw new Error("boom"); } },
      { name: "c", run: async () => { ran.push("c"); } },
    ]);
    expect(ran).toEqual(["a", "b"]);
    expect(results.map((r) => `${r.name}:${r.ok}`)).toEqual(["a:true", "b:false"]);
    expect(results[1]!.detail).toContain("boom");
  });
});

describe("runRehearsal (injected runner)", () => {
  const fakeRunner = (failTypecheck = false): CommandRunner => async (cmd) => {
    const joined = cmd.argv.join(" ");
    if (failTypecheck && joined.includes("--noEmit")) {
      return { code: 2, stdout: "", stderr: "type error", ms: 1 };
    }
    if (joined.includes("openark.ts")) {
      return {
        code: 0,
        stdout: JSON.stringify({ nextTag: "v0.1.0", latestTag: null, mode: "rehearsal", rehearsal: true, workflowCommand: "gh workflow run release.yml --ref main -f bump=minor -f dry_run=true" }),
        stderr: "",
        ms: 1,
      };
    }
    if (joined.includes("pack-patcher.ts")) {
      const outIdx = cmd.argv.indexOf("--out");
      const outDir = cmd.argv[outIdx + 1]!;
      mkdirSync(outDir, { recursive: true });
      writeFileSync(path.join(outDir, "ark-patcher.exe"), "fake-patcher-bytes");
      return { code: 0, stdout: "packed", stderr: "", ms: 1 };
    }
    return { code: 0, stdout: "ok", stderr: "", ms: 1 };
  };

  test("full pass: report fields, staging hash, temp cleanup", async () => {
    const dir = tmp("rr-full-");
    try {
      const exe = path.join(dir, "ark-patcher.exe");
      writeFileSync(exe, "fake-patcher-bytes");
      const reh = path.join(dir, "reh");
      const out = path.join(dir, "report.json");
      const report = await runRehearsal(baseOpts({ rehearsalDir: reh, outPath: out, patcherExePath: exe }), fakeRunner());
      expect(report.all_passed).toBe(true);
      expect(report.rehearsal_only).toBe(true);
      expect(report.next_tag).toBe("v0.1.0");
      expect(report.exe_bytes).toBe("fake-patcher-bytes".length);
      expect(report.sha256).toMatch(/^[0-9a-f]{64}$/);
      expect(report.steps.every((s) => s.ok)).toBe(true);
      expect(existsSync(reh)).toBe(false);
      expect(JSON.parse(readFileSync(out, "utf8")).all_passed).toBe(true);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("gate failure: all_passed=false, later steps skipped, report still written", async () => {
    const dir = tmp("rr-fail-");
    try {
      const exe = path.join(dir, "ark-patcher.exe");
      writeFileSync(exe, "fake-patcher-bytes");
      const out = path.join(dir, "report.json");
      const report = await runRehearsal(
        baseOpts({ rehearsalDir: path.join(dir, "reh"), outPath: out, patcherExePath: exe }),
        fakeRunner(true),
      );
      expect(report.all_passed).toBe(false);
      expect(report.next_tag).toBeNull();
      expect(report.steps).toHaveLength(2);
      expect(report.steps[1]!.ok).toBe(false);
      expect(existsSync(out)).toBe(true);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

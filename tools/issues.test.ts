// issues.test.ts — Offline + zero-image headless DOM proofs for tools/issues.ts, lib/run.ts auto-logging, and tools/pulse.ts Issues line.
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { exec as runExec, need as runNeed, step as runStep } from "../lib/run";
import {
  checkHtml,
  findIssue,
  fixIssue,
  formatIssueDetail,
  formatIssuesTable,
  getOpenIssuesSummary,
  loadIssues,
  recordIssue,
  scanLogs,
} from "./issues";
import { formatPlainReport, type PulseReport } from "./pulse";

const tmpRoot = mkdtempSync(path.join(os.tmpdir(), "asa-issues-test-"));

afterAll(() => {
  rmSync(tmpRoot, { recursive: true, force: true });
});

function listPngsRecursive(dir: string): string[] {
  const found: string[] = [];
  if (!existsSync(dir)) return found;
  const stack = [dir];
  while (stack.length > 0) {
    const cur = stack.pop()!;
    for (const ent of readdirSync(cur, { withFileTypes: true })) {
      const full = path.join(cur, ent.name);
      if (ent.isDirectory()) stack.push(full);
      else if (ent.isFile() && ent.name.toLowerCase().endsWith(".png")) found.push(full);
    }
  }
  return found;
}

describe("issues ledger lifecycle & deduplication", () => {
  test("dedupes identical fingerprints, increments count, formats list/show, and fixes/reopens", () => {
    const file = path.join(tmpRoot, "lifecycle.jsonl");

    const r1 = recordIssue({
      kind: "exec-fail",
      where: "tools/bench.ts :: connect-rcon @ rcon.exe",
      how: "bun tools/bench.ts --map TheIsland_WP",
      why: "exit 1 after 1.2s at 2026-12-09T04:15:32.548Z pid=4410: connection refused",
      file,
      now: "2026-12-09T04:15:32.000Z",
    });
    expect(r1.created).toBe(true);
    expect(r1.issue.id).toBe("ISS-001");
    expect(r1.issue.count).toBe(1);
    expect(r1.issue.status).toBe("open");

    // Same failure with different volatile timestamp/pid/duration must dedupe into ISS-001
    const r2 = recordIssue({
      kind: "exec-fail",
      where: "tools/bench.ts :: connect-rcon @ rcon.exe",
      how: "bun tools/bench.ts --map TheIsland_WP",
      why: "exit 1 after 3.8s at 2026-12-09T05:22:10.001Z pid=9982: connection refused",
      file,
      now: "2026-12-09T05:22:10.000Z",
    });
    expect(r2.created).toBe(false);
    expect(r2.issue.id).toBe("ISS-001");
    expect(r2.issue.count).toBe(2);
    expect(r2.issue.firstSeen).toBe("2026-12-09T04:15:32.000Z");
    expect(r2.issue.lastSeen).toBe("2026-12-09T05:22:10.000Z");

    const r3 = recordIssue({
      kind: "check-fail",
      where: "tools/check.ts :: asatool-verify-server (post)",
      how: "bun tools/check.ts",
      why: "post failed: prologue mismatch",
      file,
    });
    expect(r3.created).toBe(true);
    expect(r3.issue.id).toBe("ISS-002");

    expect(getOpenIssuesSummary(file)).toEqual({
      openCount: 2,
      totalCount: 2,
      topOpenIds: ["ISS-001", "ISS-002"],
    });

    const table = formatIssuesTable(loadIssues(file));
    expect(table).toContain("ISS-001");
    expect(table).toContain("ISS-002");
    expect(table).toContain("exec-fail");

    const fixed = fixIssue("iss-001", {
      commit: "abc1234",
      note: "wait for RCON port event before connecting",
      file,
    });
    expect(fixed).not.toBeNull();
    expect(fixed!.status).toBe("fixed");
    expect(fixed!.fixedBy).toBe("abc1234");
    expect(fixed!.fixNote).toBe("wait for RCON port event before connecting");
    expect(getOpenIssuesSummary(file).openCount).toBe(1);

    const detail = formatIssueDetail(findIssue("ISS-001", file)!);
    expect(detail).toContain("Where     : tools/bench.ts :: connect-rcon @ rcon.exe");
    expect(detail).toContain("How       : bun tools/bench.ts --map TheIsland_WP");
    expect(detail).toContain("FixNote   : wait for RCON port event before connecting");
    expect(detail).toContain("Guidance  :");

    // Re-encountering a fixed issue reopens it as a regression
    const reopened = recordIssue({
      kind: "exec-fail",
      where: "tools/bench.ts :: connect-rcon @ rcon.exe",
      how: "bun tools/bench.ts --map TheIsland_WP",
      why: "exit 1 after 2.1s at 2026-12-09T06:00:00.000Z pid=1111: connection refused",
      file,
    });
    expect(reopened.created).toBe(false);
    expect(reopened.issue.status).toBe("open");
    expect(reopened.issue.count).toBe(3);
  });

  test("pulse formatPlainReport renders Issues line for 0 open and N open", () => {
    const base: PulseReport = {
      timestamp: "2026-12-09T05:00:00.000Z",
      elapsedMs: 120,
      repos: [],
      steamClient: {
        dir: "C:\\Steam\\ASA",
        exists: true,
        sizeBytes: 1024,
        sizeGb: 0,
        fileCount: 1,
        manifest: {
          path: "C:\\Steam\\acf",
          exists: true,
          stateFlags: "4",
          stateLabel: "FullyInstalled",
          buildId: "1",
          sizeOnDiskGb: 1,
          autoUpdateBehavior: "1",
        },
      },
      latestBench: null,
      processes: { count: 0, items: [] },
      compute: { ok: true, pcLine: "PC: idle", gcpLine: null, gcpVms: null },
      issues: { openCount: 0, totalCount: 0, topOpenIds: [] },
    };
    expect(formatPlainReport(base)).toContain("Issues  : 0 open");

    base.issues = { openCount: 2, totalCount: 3, topOpenIds: ["ISS-001", "ISS-002"] };
    expect(formatPlainReport(base)).toContain(
      "Issues  : 2 open [ISS-001, ISS-002] -> bun tools/issues.ts list",
    );
  });
});

describe("lib/run.ts auto-logging", () => {
  test("auto-logs failing exec inside step and failing need into temp issues.jsonl, respects ASA_NO_ISSUE_LOG=1", async () => {
    const file = path.join(tmpRoot, "run-autolog.jsonl");
    const prevFile = process.env.ASA_ISSUES_FILE;
    const prevOptOut = process.env.ASA_NO_ISSUE_LOG;

    try {
      process.env.ASA_ISSUES_FILE = file;
      delete process.env.ASA_NO_ISSUE_LOG;

      // 1. Failing exec wrapped in step -> logs once as exec-fail
      let caughtExec = false;
      try {
        await runStep("synthetic-exec-step", async () => {
          await runExec([process.execPath, "-e", "console.error('synthetic boom'); process.exit(7)"], {
            quiet: true,
          });
        });
      } catch {
        caughtExec = true;
      }
      expect(caughtExec).toBe(true);

      // 2. Failing precondition need() -> logs once as check-fail
      let caughtNeed = false;
      try {
        await runNeed("synthetic precondition", () => "missing required artifact");
      } catch {
        caughtNeed = true;
      }
      expect(caughtNeed).toBe(true);

      const logged = loadIssues(file);
      expect(logged.length).toBe(2);
      expect(logged[0].kind).toBe("exec-fail");
      expect(logged[0].where).toContain("synthetic-exec-step");
      expect(logged[0].how).toContain("exit 7");
      expect(logged[0].why).toContain("synthetic boom");

      expect(logged[1].kind).toBe("check-fail");
      expect(logged[1].where).toContain("(pre)");
      expect(logged[1].why).toContain("missing required artifact");

      // 3. Opt-out via ASA_NO_ISSUE_LOG=1 must not append new issues
      process.env.ASA_NO_ISSUE_LOG = "1";
      let caughtSuppressed = false;
      try {
        await runNeed("suppressed precondition", () => "should not log");
      } catch {
        caughtSuppressed = true;
      }
      expect(caughtSuppressed).toBe(true);
      expect(loadIssues(file).length).toBe(2);
    } finally {
      if (prevFile === undefined) delete process.env.ASA_ISSUES_FILE;
      else process.env.ASA_ISSUES_FILE = prevFile;
      if (prevOptOut === undefined) delete process.env.ASA_NO_ISSUE_LOG;
      else process.env.ASA_NO_ISSUE_LOG = prevOptOut;
    }
  });
});

describe("scan-logs crash & error scanner", () => {
  test("parses EXCEPTION_ACCESS_VIOLATION + ArkAscended.exe+0x17ffc38 and enriches via asatool crash", () => {
    const scanDir = path.join(tmpRoot, "scan-runs");
    const runSub = path.join(scanDir, "client-proof");
    mkdirSync(runSub, { recursive: true });
    const issuesFile = path.join(tmpRoot, "scan-issues.jsonl");

    writeFileSync(
      path.join(runSub, "asa-crash.log"),
      [
        "Unhandled Exception: EXCEPTION_ACCESS_VIOLATION reading address 0x0000000000000000",
        "Stack trace:",
        "  #00 ArkAscended.exe+0x17ffc38",
        "  #01 ArkAscended.exe+0x00100000",
      ].join("\n"),
      "utf8",
    );

    writeFileSync(
      path.join(runSub, "ShooterGame.log"),
      [
        "[2026.12.09-04.10.00:000][  1]LogInit: Display: Starting",
        "[2026.12.09-04.10.05:123][  2]LogWindows: Error: Failed to load shader library GlobalShaderCache",
      ].join("\n"),
      "utf8",
    );

    writeFileSync(
      path.join(runSub, "last.json"),
      JSON.stringify({
        name: "verify-launch",
        code: 1,
        total: 12.4,
        steps: [
          { name: "install-loader", s: 0.1, ok: true },
          { name: "wait-main-menu", s: 12.3, ok: false },
        ],
      }),
      "utf8",
    );

    const res1 = scanLogs(scanDir, { file: issuesFile, repoRoot: tmpRoot });
    expect(res1.filesScanned).toBe(3);
    expect(res1.findings).toBe(3);
    expect(res1.created).toBe(3);
    expect(res1.deduped).toBe(0);

    const issues = loadIssues(issuesFile);
    const crash = issues.find((i) => i.kind === "crash");
    expect(crash).toBeDefined();
    expect(crash!.where).toContain("ArkAscended.exe+0x17ffc38");
    expect(crash!.how).toContain("asatool.exe crash client 0x17ffc38");
    expect(crash!.why).toContain("EXCEPTION_ACCESS_VIOLATION");

    // When local asatool.exe + client exe/index are present, verify real asatool crash enrichment!
    const asatoolExe = path.resolve(import.meta.dir, "..", "target", "release", "asatool.exe");
    const clientExe =
      process.env.ASA_CLIENT_EXE ??
      "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended\\ShooterGame\\Binaries\\Win64\\ArkAscended.exe";
    if (existsSync(asatoolExe) && existsSync(clientExe)) {
      expect(crash!.why).toContain("fn [0x017FF9A0..0x018007AE]");
      expect(crash!.why).toContain("insn: mov rax,[rdi]");
    }

    const gameErr = issues.find((i) => i.kind === "game-error");
    expect(gameErr).toBeDefined();
    expect(gameErr!.why).toContain("Failed to load shader library");

    const execFail = issues.find((i) => i.kind === "exec-fail");
    expect(execFail).toBeDefined();
    expect(execFail!.where).toContain("wait-main-menu");

    // Re-scanning must dedupe all 3
    const res2 = scanLogs(scanDir, { file: issuesFile, repoRoot: tmpRoot });
    expect(res2.created).toBe(0);
    expect(res2.deduped).toBe(3);
  });
});

describe("check-html zero-image DOM/layout UI verifier", () => {
  // This suite asserts issues get logged, so an ambient ASA_NO_ISSUE_LOG=1 (set by callers to keep runs quiet) must not leak in.
  const prevOptOut = process.env.ASA_NO_ISSUE_LOG;
  beforeAll(() => {
    delete process.env.ASA_NO_ISSUE_LOG;
  });
  afterAll(() => {
    if (prevOptOut !== undefined) process.env.ASA_NO_ISSUE_LOG = prevOptOut;
  });
  test("passes clean Voltage HTML and catches blank UI, 390px overflow, ellipsis truncation, and console.error with ZERO PNGs", async () => {
    const htmlDir = path.join(tmpRoot, "html-proof");
    mkdirSync(htmlDir, { recursive: true });
    const issuesFile = path.join(tmpRoot, "ui-issues.jsonl");

    // 1. Clean Voltage HTML (built with local `voltage build --embed` if available, else static V3 HTML)
    const cleanFile = path.join(htmlDir, "clean-voltage.html");
    const voltageBin = Bun.which("voltage.cmd") ?? Bun.which("voltage");
    if (voltageBin) {
      writeFileSync(
        cleanFile,
        [
          '<v-reply headline="ASA Zero-Image UI Check" sub="Measured">',
          "  <v-split>",
          '    <v-panel title="Server Bench" meta="TheIsland_WP">',
          '      <v-row-stat name="Cold boot" sub="steady" val="25.0s"></v-row-stat>',
          '      <v-row-stat name="Peak RAM" sub="measured" val="1563 MB" accent></v-row-stat>',
          "    </v-panel>",
          "  </v-split>",
          "</v-reply>",
        ].join("\n"),
        "utf8",
      );
      const build = Bun.spawnSync([voltageBin, "build", cleanFile, "--embed"], {
        stdout: "pipe",
        stderr: "pipe",
      });
      expect(build.exitCode).toBe(0);
    } else {
      writeFileSync(
        cleanFile,
        `<!doctype html><html><head><meta charset="utf-8"><style>body{margin:0;padding:16px;font-family:sans-serif}.v-reply{max-width:720px;box-sizing:border-box}</style></head><body><main class="v-reply"><h1>ASA Clean Card</h1><p>All metrics fit at 728px and 390px.</p></main></body></html>`,
        "utf8",
      );
    }

    const cleanRes = await checkHtml(cleanFile, {
      widths: [728, 390],
      file: issuesFile,
      repoRoot: htmlDir,
    });
    expect(cleanRes.ok).toBe(true);
    expect(cleanRes.violations.length).toBe(0);
    expect(loadIssues(issuesFile).length).toBe(0);

    // 2. Blank / hidden UI (display: none) -> ui-not-shown
    const blankFile = path.join(htmlDir, "broken-blank.html");
    writeFileSync(
      blankFile,
      `<!doctype html><html><body><div id="hud-root" style="display:none">Hidden HUD</div><v-reply></v-reply></body></html>`,
      "utf8",
    );
    const blankRes = await checkHtml(blankFile, {
      widths: [390],
      file: issuesFile,
      repoRoot: htmlDir,
    });
    expect(blankRes.ok).toBe(false);
    expect(blankRes.violations.some((v) => v.kind === "ui-not-shown")).toBe(true);
    expect(blankRes.loggedIssues.some((i) => i.kind === "ui-not-shown")).toBe(true);

    // 3. Horizontal overflow at 390px (fits 728px, overflows 390px) -> ui-overflow
    const overflowFile = path.join(htmlDir, "broken-overflow.html");
    writeFileSync(
      overflowFile,
      `<!doctype html><html><body style="margin:0"><div class="wide-panel" style="width:620px;background:#eee">Wide panel overflowing mobile viewport</div></body></html>`,
      "utf8",
    );
    const overflowRes = await checkHtml(overflowFile, {
      widths: [728, 390],
      file: issuesFile,
      repoRoot: htmlDir,
    });
    expect(overflowRes.ok).toBe(false);
    expect(overflowRes.widths[0].ok).toBe(true); // 728px passes
    expect(overflowRes.widths[1].ok).toBe(false); // 390px fails
    const ov = overflowRes.violations.find((v) => v.kind === "ui-overflow");
    expect(ov).toBeDefined();
    expect(ov!.width).toBe(390);
    expect(ov!.selector).toContain(".wide-panel");

    // 4. Truncated text (text-overflow: ellipsis) at 390px -> ui-truncated
    const truncFile = path.join(htmlDir, "broken-truncated.html");
    writeFileSync(
      truncFile,
      `<!doctype html><html><body style="margin:0;padding:12px"><div class="v-bar-note" style="width:120px;overflow:hidden;white-space:nowrap;text-overflow:ellipsis">TheIsland_WP steady tick latency clipped with ellipsis on mobile</div></body></html>`,
      "utf8",
    );
    const truncRes = await checkHtml(truncFile, {
      widths: [390],
      file: issuesFile,
      repoRoot: htmlDir,
    });
    expect(truncRes.ok).toBe(false);
    const tr = truncRes.violations.find((v) => v.kind === "ui-truncated");
    expect(tr).toBeDefined();
    expect(tr!.selector).toContain(".v-bar-note");
    expect(tr!.why).toContain("scrollWidth=");
    expect(tr!.why).toContain("TheIsland_WP steady tick latency");

    // 5. Console error + uncaught pageerror -> ui-console-error
    const errFile = path.join(htmlDir, "broken-console.html");
    writeFileSync(
      errFile,
      `<!doctype html><html><body><main>Rendered card</main><script>console.error("Failed to hydrate chart"); throw new Error("boom in widget");</script></body></html>`,
      "utf8",
    );
    const errRes = await checkHtml(errFile, {
      widths: [390],
      file: issuesFile,
      repoRoot: htmlDir,
    });
    expect(errRes.ok).toBe(false);
    const consoleErrs = errRes.violations.filter((v) => v.kind === "ui-console-error");
    expect(consoleErrs.length).toBeGreaterThanOrEqual(2);
    expect(consoleErrs.some((v) => v.why.includes("Failed to hydrate chart"))).toBe(true);
    expect(consoleErrs.some((v) => v.why.includes("boom in widget"))).toBe(true);

    // Verify all 4 UI issue kinds were auto-logged into issues.jsonl with exact where/how/why
    const allUiIssues = loadIssues(issuesFile);
    const kinds = new Set(allUiIssues.map((i) => i.kind));
    expect(kinds.has("ui-not-shown")).toBe(true);
    expect(kinds.has("ui-overflow")).toBe(true);
    expect(kinds.has("ui-truncated")).toBe(true);
    expect(kinds.has("ui-console-error")).toBe(true);

    // Proof of ZERO PNGs created anywhere in our test directory
    expect(listPngsRecursive(tmpRoot)).toEqual([]);
  }, 20_000);
});

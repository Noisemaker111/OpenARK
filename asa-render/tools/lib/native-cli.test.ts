import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { NativeCliError, diagnosticTail, runNativeJsonCli } from "./native-cli.ts";

/**
 * A fake native CLI: sprays driver-style garbage on stdout, optionally
 * writes a JSON report to whichever `--out`-style flag it was handed,
 * and exits with a mode-dependent code. Run under the same bun binary
 * that runs the tests, so no real native binary (or GPU) is involved.
 */
const FAKE_CLI_SOURCE = `
import { writeFileSync } from "node:fs";

const argv = process.argv.slice(2);
const mode = argv[0] ?? "dirty";
const flagIdx = argv.findIndex((a) => a === "--out" || a === "--summary-out");
const outPath = flagIdx >= 0 ? argv[flagIdx + 1] : undefined;

const writeReport = (value) => {
  if (outPath) writeFileSync(outPath, JSON.stringify(value));
};

switch (mode) {
  case "dirty": {
    console.log("VULKAN_VALIDATION: vkQueueSubmit: queue is idle (harmless driver chatter)");
    console.log("{\\"truncated\\": this is not the real JSON payload}");
    console.log("info: dxil-spirv compiled 97 translation units");
    writeReport({ ok: true, value: 42 });
    process.exit(0);
  }
  case "fail": {
    for (let n = 1; n <= 30; n++) console.error("stderr filler line " + n);
    console.error("FATAL exact-reason-xyz: device lost");
    console.log("discarding partial framebuffer copy");
    writeReport({ ok: false, stage: "written-before-fail" });
    process.exit(3);
  }
  case "missing": {
    console.log("did all the work but never wrote the report");
    process.exit(0);
  }
  case "corrupt": {
    if (outPath) writeFileSync(outPath, "this is {not json");
    process.exit(0);
  }
  case "env": {
    console.log("env probe chatter");
    writeReport({ marker: process.env.NATIVE_CLI_TEST_MARKER ?? null });
    process.exit(0);
  }
  default: {
    console.error("unknown fake mode: " + mode);
    process.exit(9);
  }
}
`;

let fakeDir: string;
let fakeCli: string;

beforeAll(() => {
  fakeDir = mkdtempSync(path.join(os.tmpdir(), "native-cli-test-"));
  fakeCli = path.join(fakeDir, "fake-native-cli.ts");
  writeFileSync(fakeCli, FAKE_CLI_SOURCE, "utf8");
});

afterAll(() => {
  rmSync(fakeDir, { recursive: true, force: true });
});

async function captureError(run: () => Promise<unknown>): Promise<NativeCliError> {
  try {
    await run();
  } catch (err) {
    expect(err).toBeInstanceOf(NativeCliError);
    return err as NativeCliError;
  }
  throw new Error("expected runNativeJsonCli to throw, but it resolved");
}

describe("runNativeJsonCli", () => {
  test("dirty stdout pollution still yields clean parsed JSON from --out file", async () => {
    const result = await runNativeJsonCli<{ ok: boolean; value: number }>({
      cmd: process.execPath,
      args: [fakeCli, "dirty"],
    });

    expect(result.report).toEqual({ ok: true, value: 42 });
    expect(result.exitCode).toBe(0);
    // Raw driver chatter is preserved for diagnostics but never parsed.
    expect(result.stdout).toContain("VULKAN_VALIDATION");
    expect(result.stdout).toContain("not the real JSON payload");
    // Temp report file is cleaned up after a successful run.
    expect(existsSync(result.outPath)).toBe(false);
  });

  test("non-zero exit throws with exact exit code and diagnostic tail, never blind exit 1", async () => {
    const err = await captureError(() =>
      runNativeJsonCli({ cmd: process.execPath, args: [fakeCli, "fail"] }),
    );

    expect(err.exitCode).toBe(3);
    expect(err.message).toContain("exited with code 3");
    expect(err.message).toContain("FATAL exact-reason-xyz: device lost");
    // Tail is capped at the last 25 non-empty stderr lines: the first
    // filler lines are sliced away, the fatal line survives.
    expect(err.stderrTail.length).toBe(25);
    expect(err.stderrTail[err.stderrTail.length - 1]).toBe(
      "FATAL exact-reason-xyz: device lost",
    );
    expect(err.stderrTail.join("\n")).not.toContain("stderr filler line 1\n");
    expect(err.stdoutTail).toContain("discarding partial framebuffer copy");
    // The report written before the failure is attached, not discarded.
    expect(err.report).toEqual({ ok: false, stage: "written-before-fail" });
    expect(existsSync(err.outPath)).toBe(false);
  });

  test("missing --out file on exit 0 fails closed with a clear diagnostic", async () => {
    const err = await captureError(() =>
      runNativeJsonCli({ cmd: process.execPath, args: [fakeCli, "missing"] }),
    );

    expect(err.exitCode).toBe(0);
    expect(err.message).toContain("did not write its --out file");
    expect(err.message).toContain("did all the work but never wrote the report");
    expect(err.report).toBeUndefined();
    expect(existsSync(err.outPath)).toBe(false);
  });

  test("corrupt --out file fails closed with parse diagnostic and snippet", async () => {
    const err = await captureError(() =>
      runNativeJsonCli({ cmd: process.execPath, args: [fakeCli, "corrupt"] }),
    );

    expect(err.exitCode).toBe(0);
    expect(err.message).toContain("wrote invalid JSON");
    expect(err.message).toContain("this is {not json");
    expect(existsSync(err.outPath)).toBe(false);
  });

  test("custom outFlag and env passthrough (translate --summary-out shape)", async () => {
    const result = await runNativeJsonCli<{ marker: string | null }>({
      cmd: process.execPath,
      args: [fakeCli, "env"],
      outFlag: "--summary-out",
      env: { NATIVE_CLI_TEST_MARKER: "marker-123" },
    });

    expect(result.report).toEqual({ marker: "marker-123" });
    expect(existsSync(result.outPath)).toBe(false);
  });

  test("spawn failure throws structured error instead of a blind crash", async () => {
    const missingBin = path.join(os.tmpdir(), "native-cli-test-no-such-binary.exe");
    const err = await captureError(() =>
      runNativeJsonCli({ cmd: missingBin, args: ["whatever"] }),
    );

    expect(err.exitCode).toBeNull();
    expect(err.message).toContain("failed to run");
    expect(err.cmdLine).toContain("native-cli-test-no-such-binary");
    expect(existsSync(err.outPath)).toBe(false);
  });
});

describe("diagnosticTail", () => {
  test("drops blank lines and keeps only the last N non-empty lines", () => {
    const text = "\n  \nalpha\n\nbeta\n" + Array.from({ length: 30 }, (_, i) => `line-${i}`).join("\n") + "\n\n";
    const tail = diagnosticTail(text, 25);
    expect(tail.length).toBe(25);
    expect(tail[tail.length - 1]).toBe("line-29");
    expect(tail).not.toContain("alpha");
    expect(diagnosticTail("  \n\n")).toEqual([]);
  });
});

// `vps build` exits with cargo's failure and its last line says so (workers read it through `| tail`).
import { afterEach, describe, expect, spyOn, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { SshResult } from "../lib/ssh.ts";
import { runBuild, workspaceManifestScript } from "./build.ts";

describe("remote workspace manifest", () => {
  const bash = Bun.which("bash");
  test.skipIf(!bash)("a crate with its own [workspace] is excluded even when the target does not list it", () => {
    // Dec 14: `vps build livemods` listed arkfix (all Linux members) but not arkfix's path dep
    // crates/ark-net-fast, which has its own [workspace]: "multiple workspace roots found".
    const ws = mkdtempSync(join(tmpdir(), "vps-manifest-"));
    try {
      for (const [c, toml] of [
        ["arkfix", '[package]\nname = "arkfix"\n'],
        ["livemods", '[package]\nname = "livemods"\n'],
        ["ark-net-fast", '[package]\nname = "ark-net-fast"\n\n[workspace]\n'],
      ]) {
        mkdirSync(join(ws, "crates", c!), { recursive: true });
        writeFileSync(join(ws, "crates", c!, "Cargo.toml"), toml!);
      }
      const r = spawnSync(bash!, ["-c", workspaceManifestScript(["crates/arkfix", "crates/livemods"])], { cwd: ws, encoding: "utf8" });
      expect(r.stderr).toBe("");
      expect(r.status).toBe(0);
      const toml = readFileSync(join(ws, "Cargo.toml"), "utf8");
      expect(toml).toContain('members = ["crates/arkfix", "crates/livemods"]');
      expect(toml).toContain('exclude = ["crates/ark-net-fast"]');
      // Listed and found by the scan: excluded once.
      spawnSync(bash!, ["-c", workspaceManifestScript(["crates/arkfix", "crates/ark-net-fast"])], { cwd: ws });
      expect(readFileSync(join(ws, "Cargo.toml"), "utf8")).toContain('exclude = ["crates/ark-net-fast"]\n');
    } finally {
      rmSync(ws, { recursive: true, force: true });
    }
  });
});

describe("vps build result", () => {
  const logs: string[] = [];
  const log = spyOn(console, "log").mockImplementation((...a: unknown[]) => void logs.push(a.join(" ")));
  const err = spyOn(console, "error").mockImplementation(() => {});
  afterEach(() => {
    logs.length = 0;
  });

  test("a failing remote cargo makes the build exit non-zero and end on FAILED", async () => {
    let script = "";
    const failingCargo = async (cmd: string): Promise<SshResult> => {
      script = cmd;
      return { status: 101, stdout: "", stderr: "error: could not compile `livemods`" };
    };
    const code = await runBuild(["livemods"], undefined, failingCargo);
    expect(code).toBe(101);
    expect(logs.at(-1)).toContain("build FAILED (exit 101)");
    // The remote script stops at the first failing step: cargo's exit is the script's exit.
    expect(script).toContain("set -euo pipefail");
    expect(script).not.toMatch(/cargo build[^\n]*\|\|/);
  });

  test("a passing build ends on `build ok`", async () => {
    const ok = async (): Promise<SshResult> => ({ status: 0, stdout: "", stderr: "" });
    expect(await runBuild(["livemods"], undefined, ok)).toBe(0);
    expect(logs.at(-1)).toContain("build ok");
  });

  test("a lost connection (no exit code) is a failure, not a pass", async () => {
    const dropped = async (): Promise<SshResult> => ({ status: null, stdout: "", stderr: "" });
    expect(await runBuild(["livemods"], undefined, dropped)).toBe(1);
    expect(logs.at(-1)).toContain("build FAILED (exit 1)");
    log.mockClear();
    err.mockClear();
  });
});

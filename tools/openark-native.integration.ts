// openark-native.integration.ts — compiler-dependent integration test proving that inside a Linux
// InstaBox (.t3box) worker checkout, `tools/openark.ts` builds the workspace-current `blood/cli`,
// bypasses stale installed `openark-cli` binaries, matches Bun fallback for `symbols`/`files`/`search`,
// and preserves `mod-pack` arguments and exit codes.
// Intentionally named `*.integration.ts` (not `*.test.ts`) so `bun tools/check.ts --no-rust` does
// not require Blood on docs-only or unrelated TS changes; async trunk CI
// (`.github/workflows/trunk.yml`) runs this file with Blood installed whenever `tools/openark.ts`,
// `tools/openark-native*.ts`, `blood/cli/`, `blood-ark-core/`, `workspace.blood`, or `package.lock`
// changes.
import { describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(fileURLToPath(new URL("../", import.meta.url)));
const OPENARK_SCRIPT = path.join(REPO_ROOT, "tools", "openark.ts");
const LIVE_TIMEOUT_MS = 120_000;

function runOpenark(args: string[], envOverrides: Record<string, string | undefined> = {}, cwd = REPO_ROOT) {
  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries(process.env)) {
    if (v !== undefined) env[k] = v;
  }
  for (const [k, v] of Object.entries(envOverrides)) {
    if (v === undefined) delete env[k];
    else env[k] = v;
  }
  const proc = Bun.spawnSync([process.execPath, OPENARK_SCRIPT, ...args], {
    cwd,
    env,
    stdout: "pipe",
    stderr: "pipe",
  });
  return {
    code: proc.exitCode,
    out: proc.stdout.toString(),
    err: proc.stderr.toString(),
  };
}

describe("tools/openark.ts workspace Blood CLI integration", () => {
  test("bypasses stale installed openark-cli in worker checkout, matches Bun fallback, and preserves mod-pack exit codes", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-stale-int-"));
    try {
      const fakeBinDir = path.join(tmp, "bin");
      mkdirSync(fakeBinDir, { recursive: true });
      const stale = path.join(fakeBinDir, "openark-cli");
      writeFileSync(stale, "#!/usr/bin/env sh\necho STALE_IMAGE_CLI >&2\nexit 97\n");
      chmodSync(stale, 0o755);

      const staleEnv = {
        OPENARK_CLI_RUNTIME: undefined,
        OPENARK_USE_BUN: undefined,
        OPENARK_CLI_BIN: undefined,
        T3CODE_BOX_UNIT: "instabox:test",
        PATH: `${fakeBinDir}:${process.env.PATH ?? ""}`,
      };
      const bunEnv = { OPENARK_CLI_RUNTIME: "bun" };

      const symBun = runOpenark(["symbols", "ark-render/crates/panel/src/main.rs", "--max=5", "--json"], bunEnv);
      const filesBun = runOpenark(["files", "ark-render/crates/panel/src/api", "--json"], bunEnv);
      const hitBun = runOpenark(["search", "wantsJson", "tools/openark-shared.ts", "--json"], bunEnv);
      const missBun = runOpenark(["search", "ZZZ_NO_SUCH_SYMBOL_987654", "tools/openark-shared.ts", "--json"], bunEnv);

      const symNat = runOpenark(["symbols", "ark-render/crates/panel/src/main.rs", "--max=5", "--json"], staleEnv);
      expect(symNat.code).toBe(0);
      expect(symNat.err).not.toContain("STALE_IMAGE_CLI");
      expect(JSON.parse(symNat.out)).toEqual(JSON.parse(symBun.out));

      const filesNat = runOpenark(["files", "ark-render/crates/panel/src/api", "--json"], staleEnv);
      expect(filesNat.code).toBe(0);
      expect(filesNat.err).not.toContain("STALE_IMAGE_CLI");
      expect(JSON.parse(filesNat.out)).toEqual(JSON.parse(filesBun.out));

      const hitNat = runOpenark(["search", "wantsJson", "tools/openark-shared.ts", "--json"], staleEnv);
      expect(hitNat.code).toBe(0);
      expect(hitNat.err).not.toContain("STALE_IMAGE_CLI");
      expect(JSON.parse(hitNat.out)).toEqual(JSON.parse(hitBun.out));

      const missNat = runOpenark(["search", "ZZZ_NO_SUCH_SYMBOL_987654", "tools/openark-shared.ts", "--json"], staleEnv);
      expect(missNat.code).toBe(1);
      expect(JSON.parse(missNat.out)).toEqual(JSON.parse(missBun.out));

      const modPackUsage = runOpenark(["mod-pack"], staleEnv);
      expect(modPackUsage.code).toBe(2);
      expect(modPackUsage.err).toContain("usage: openark-cli mod-pack");
      expect(modPackUsage.err).not.toContain("STALE_IMAGE_CLI");

      const modIn = path.join(tmp, "mod-in");
      const modOut = path.join(tmp, "mod-out.zip");
      mkdirSync(modIn, { recursive: true });
      writeFileSync(path.join(modIn, "mod.json"), '{"name":"smoke"}\n');
      const modPackOk = runOpenark(["mod-pack", modIn, modOut], staleEnv);
      expect(modPackOk.code).toBe(0);
      expect(modPackOk.err).not.toContain("STALE_IMAGE_CLI");
      expect(JSON.parse(modPackOk.out).output ?? JSON.parse(modPackOk.out)).toBeTruthy();
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  }, LIVE_TIMEOUT_MS);
});

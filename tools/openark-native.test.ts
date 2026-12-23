// openark-native.test.ts — unit & live parity tests for native Blood `openark-cli` delegation
// and Bun fallback in tools/openark.ts.
import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  buildNativeInvocation,
  isNativeDisabled,
  isNativeSubcommand,
  NATIVE_SUBCOMMANDS,
  resolveNativeCli,
  tryNativeCli,
} from "./openark-native.ts";

const REPO_ROOT = path.resolve(fileURLToPath(new URL("../", import.meta.url)));
const OPENARK_SCRIPT = path.join(REPO_ROOT, "tools", "openark.ts");
const LIVE_TIMEOUT_MS = 60_000;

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

describe("resolveNativeCli", () => {
  test("OPENARK_CLI_RUNTIME=bun disables native delegation regardless of PATH or ~/.local/bin", () => {
    expect(isNativeDisabled({ OPENARK_CLI_RUNTIME: "bun" })).toBe(true);
    expect(isNativeDisabled({ OPENARK_CLI_RUNTIME: " BUN " })).toBe(true);
    expect(isNativeDisabled({ OPENARK_CLI_RUNTIME: "blood" })).toBe(false);
    expect(isNativeDisabled({})).toBe(false);

    const resolved = resolveNativeCli({
      env: { OPENARK_CLI_RUNTIME: "bun" },
      which: () => "/usr/local/bin/openark-cli",
      exists: () => true,
      homeDir: "/home/tester",
    });
    expect(resolved).toBeNull();
  });

  test("prefers openark-cli on PATH when present", () => {
    const winBin = "D:\\fakehome\\.local\\bin\\openark-cli.exe";
    expect(
      resolveNativeCli({
        env: {},
        platform: "win32",
        which: (cmd) => (cmd === "openark-cli" ? winBin : null),
        exists: (p) => p === winBin,
        homeDir: "D:\\fakehome",
      }),
    ).toBe(winBin);
  });

  test("falls back to ~/.local/bin/openark-cli(.exe) when not on PATH", () => {
    const linuxExpected = path.join("/home/tester", ".local", "bin", "openark-cli");
    expect(
      resolveNativeCli({
        env: {},
        platform: "linux",
        which: () => null,
        exists: (p) => p === linuxExpected,
        homeDir: "/home/tester",
      }),
    ).toBe(linuxExpected);

    const winExpected = path.join("D:\\fakehome", ".local", "bin", "openark-cli.exe");
    expect(
      resolveNativeCli({
        env: {},
        platform: "win32",
        which: () => null,
        exists: (p) => p === winExpected,
        homeDir: "D:\\fakehome",
      }),
    ).toBe(winExpected);
  });

  test("returns null when binary is missing from both PATH and ~/.local/bin", () => {
    expect(
      resolveNativeCli({
        env: {},
        platform: "linux",
        which: () => null,
        exists: () => false,
        homeDir: "/home/empty",
      }),
    ).toBeNull();
  });

  test("honors OPENARK_CLI_BIN explicit override and empty-string disable", () => {
    expect(
      resolveNativeCli({
        env: { OPENARK_CLI_BIN: "/custom/openark-cli" },
        exists: (p) => p === "/custom/openark-cli",
      }),
    ).toBe("/custom/openark-cli");
    expect(
      resolveNativeCli({
        env: { OPENARK_CLI_BIN: "" },
        which: () => "/usr/local/bin/openark-cli",
        exists: () => true,
      }),
    ).toBeNull();
  });
});

describe("buildNativeInvocation", () => {
  const repoRoot = path.resolve("/repo");
  const cwd = path.resolve("/repo");

  test("supports only the 7 verified local subcommands and leaves compute/TS/PDB commands in Bun", () => {
    expect([...NATIVE_SUBCOMMANDS]).toEqual([
      "hygiene-check",
      "maps-check",
      "offset-lint",
      "stock-drift",
      "symbols",
      "files",
      "search",
    ]);
    for (const cmd of NATIVE_SUBCOMMANDS) expect(isNativeSubcommand(cmd)).toBe(true);
    for (const nonNative of ["verify", "pdb", "vps", "dev-check", "env", "pack", "release", "fast-check"]) {
      expect(isNativeSubcommand(nonNative)).toBe(false);
      expect(buildNativeInvocation(nonNative, [], { repoRoot, cwd })).toBeNull();
    }
  });

  test("hygiene-check delegates normal & --rules invocations, falls back to Bun for --tighten or invalid args", () => {
    expect(buildNativeInvocation("hygiene-check", [], { repoRoot, cwd })).toEqual({
      args: ["hygiene-check", repoRoot],
      cwd: repoRoot,
    });
    expect(buildNativeInvocation("hygiene-check", ["--json"], { repoRoot, cwd })).toEqual({
      args: ["hygiene-check", repoRoot, "--json"],
      cwd: repoRoot,
    });
    expect(buildNativeInvocation("hygiene-check", ["--rules", "README.md", "--json"], { repoRoot, cwd })).toEqual({
      args: ["hygiene-check", repoRoot, "--rules", "README.md", "--json"],
      cwd: repoRoot,
    });
    expect(buildNativeInvocation("hygiene-check", ["--tighten"], { repoRoot, cwd })).toBeNull();
    expect(buildNativeInvocation("hygiene-check", ["unexpected"], { repoRoot, cwd })).toBeNull();
    expect(buildNativeInvocation("hygiene-check", ["--rules"], { repoRoot, cwd })).toBeNull();
  });

  test("maps-check, offset-lint, stock-drift forward repoRoot and flags", () => {
    expect(buildNativeInvocation("maps-check", ["--json"], { repoRoot, cwd })).toEqual({
      args: ["maps-check", repoRoot, "--json"],
      cwd,
    });
    expect(buildNativeInvocation("offset-lint", ["--json"], { repoRoot, cwd })).toEqual({
      args: ["offset-lint", repoRoot, "--json"],
      cwd,
    });
    expect(buildNativeInvocation("stock-drift", ["games/evolved/ark-movement/src", "--json"], { repoRoot, cwd })).toEqual({
      args: ["stock-drift", "--root", repoRoot, "games/evolved/ark-movement/src", "--json"],
      cwd,
    });
  });

  test("symbols, files, search require positional args where expected and handle absolute paths safely", () => {
    expect(buildNativeInvocation("symbols", [], { repoRoot, cwd })).toBeNull();
    expect(buildNativeInvocation("search", [], { repoRoot, cwd })).toBeNull();
    expect(buildNativeInvocation("symbols", ["ark-render/crates/panel/src", "--max=5", "--json"], { repoRoot, cwd })).toEqual({
      args: ["symbols", "ark-render/crates/panel/src", "--max=5", "--json"],
      cwd,
    });
    expect(buildNativeInvocation("files", ["--json"], { repoRoot, cwd })).toEqual({
      args: ["files", "--json"],
      cwd,
    });
    expect(buildNativeInvocation("search", ["wantsJson", "tools/openark-shared.ts", "--json"], { repoRoot, cwd })).toEqual({
      args: ["search", "wantsJson", "tools/openark-shared.ts", "--json"],
      cwd,
    });

    // In-cwd absolute path is normalized to relative; out-of-cwd absolute path falls back to Bun.
    const inCwdAbs = path.join(cwd, "tools", "openark-shared.ts");
    expect(buildNativeInvocation("search", ["wantsJson", inCwdAbs], { repoRoot, cwd })).toEqual({
      args: ["search", "wantsJson", "tools/openark-shared.ts"],
      cwd,
    });
    const outOfCwdAbs = path.resolve(cwd, "..", "outside-file.ts");
    expect(buildNativeInvocation("search", ["wantsJson", outOfCwdAbs], { repoRoot, cwd })).toBeNull();
  });
});

describe("tryNativeCli", () => {
  test("invokes native binary and returns exact exit code, or returns null on bun/missing fallback", async () => {
    const seen: Array<{ bin: string; args: string[]; cwd: string }> = [];
    const code = await tryNativeCli("offset-lint", ["--json"], {
      repoRoot: "/repo",
      cwd: "/repo",
      env: {},
      which: () => "/bin/openark-cli",
      exists: () => true,
      spawn: async (bin, args, cwd) => {
        seen.push({ bin, args, cwd });
        return 1;
      },
    });
    expect(code).toBe(1);
    expect(seen).toEqual([{ bin: "/bin/openark-cli", args: ["offset-lint", path.resolve("/repo"), "--json"], cwd: path.resolve("/repo") }]);

    // OPENARK_CLI_RUNTIME=bun bypasses native spawn
    const bunFallback = await tryNativeCli("offset-lint", ["--json"], {
      repoRoot: "/repo",
      cwd: "/repo",
      env: { OPENARK_CLI_RUNTIME: "bun" },
      which: () => "/bin/openark-cli",
      exists: () => true,
      spawn: async () => {
        throw new Error("should not spawn when OPENARK_CLI_RUNTIME=bun");
      },
    });
    expect(bunFallback).toBeNull();

    // Missing binary bypasses native spawn
    const missingFallback = await tryNativeCli("offset-lint", ["--json"], {
      repoRoot: "/repo",
      cwd: "/repo",
      env: {},
      which: () => null,
      exists: () => false,
      homeDir: "/empty",
      spawn: async () => {
        throw new Error("should not spawn when binary missing");
      },
    });
    expect(missingFallback).toBeNull();
  });
});

describe("tools/openark.ts live native delegation & Bun fallback", () => {
  test("hygiene-check passes identically across native Blood, OPENARK_CLI_RUNTIME=bun, and missing-binary fallback", () => {
    const nativeRun = runOpenark(["hygiene-check", "--json"], { OPENARK_CLI_RUNTIME: undefined, OPENARK_CLI_BIN: undefined });
    const bunRun = runOpenark(["hygiene-check", "--json"], { OPENARK_CLI_RUNTIME: "bun", OPENARK_CLI_BIN: undefined });
    const missingRun = runOpenark(["hygiene-check", "--json"], { OPENARK_CLI_RUNTIME: undefined, OPENARK_CLI_BIN: "" });

    expect(nativeRun.code).toBe(0);
    expect(bunRun.code).toBe(0);
    expect(missingRun.code).toBe(0);

    const nativeJson = JSON.parse(nativeRun.out);
    const bunJson = JSON.parse(bunRun.out);
    const missingJson = JSON.parse(missingRun.out);

    expect(nativeJson.ok).toBe(true);
    expect(bunJson.ok).toBe(true);
    expect(missingJson.ok).toBe(true);
    expect(nativeJson.violations).toEqual([]);
    expect(bunJson.violations).toEqual([]);
    expect(missingJson.violations).toEqual([]);

    // Confirm native path actually ran Blood when openark-cli is installed (Blood includes files_scanned; Bun does not).
    if (resolveNativeCli()) {
      expect(typeof nativeJson.files_scanned).toBe("number");
      expect(bunJson.files_scanned).toBeUndefined();
      expect(missingJson.files_scanned).toBeUndefined();
    }

    // Plain output also passes with exit 0 in both runtimes.
    const nativePlain = runOpenark(["hygiene-check"], { OPENARK_CLI_RUNTIME: undefined, OPENARK_CLI_BIN: undefined });
    const bunPlain = runOpenark(["hygiene-check"], { OPENARK_CLI_RUNTIME: "bun", OPENARK_CLI_BIN: undefined });
    expect(nativePlain.code).toBe(0);
    expect(bunPlain.code).toBe(0);
    if (resolveNativeCli()) {
      expect(nativePlain.out).toContain("hygiene-check: ok=true");
      expect(bunPlain.out).toContain("HYGIENE-CHECK PASS");
    }
  }, LIVE_TIMEOUT_MS);

  test("maps-check, offset-lint, and stock-drift match between native Blood and Bun fallback", () => {
    for (const cmdArgs of [
      ["maps-check", "--json"],
      ["offset-lint", "--json"],
      ["stock-drift", "games/evolved/ark-movement/src/collision.rs", "--json"],
    ]) {
      const nat = runOpenark(cmdArgs, { OPENARK_CLI_RUNTIME: undefined, OPENARK_CLI_BIN: undefined });
      const bun = runOpenark(cmdArgs, { OPENARK_CLI_RUNTIME: "bun", OPENARK_CLI_BIN: undefined });
      expect(nat.code).toBe(0);
      expect(bun.code).toBe(0);
      expect(JSON.parse(nat.out).ok).toBe(true);
      expect(JSON.parse(bun.out).ok).toBe(true);
    }
  }, LIVE_TIMEOUT_MS);

  test("symbols, files, and search match across native Blood, OPENARK_CLI_RUNTIME=bun, and empty-PATH missing-binary fallback", () => {
    const emptyHome = mkdtempSync(path.join(os.tmpdir(), "openark-nobin-"));
    try {
      const noBinEnv = {
        OPENARK_CLI_RUNTIME: undefined,
        OPENARK_CLI_BIN: undefined,
        PATH: "",
        Path: "",
        HOME: emptyHome,
        USERPROFILE: emptyHome,
      };

      // symbols
      const symNat = runOpenark(["symbols", "ark-render/crates/panel/src/main.rs", "--max=5", "--json"]);
      const symBun = runOpenark(["symbols", "ark-render/crates/panel/src/main.rs", "--max=5", "--json"], { OPENARK_CLI_RUNTIME: "bun" });
      const symMissing = runOpenark(["symbols", "ark-render/crates/panel/src/main.rs", "--max=5", "--json"], noBinEnv);
      expect(symNat.code).toBe(0);
      expect(symBun.code).toBe(0);
      expect(symMissing.code).toBe(0);
      expect(JSON.parse(symNat.out)).toEqual(JSON.parse(symBun.out));
      expect(JSON.parse(symMissing.out)).toEqual(JSON.parse(symBun.out));

      // files
      const filesNat = runOpenark(["files", "ark-render/crates/panel/src/api", "--json"]);
      const filesBun = runOpenark(["files", "ark-render/crates/panel/src/api", "--json"], { OPENARK_CLI_RUNTIME: "bun" });
      const filesMissing = runOpenark(["files", "ark-render/crates/panel/src/api", "--json"], noBinEnv);
      expect(filesNat.code).toBe(0);
      expect(filesBun.code).toBe(0);
      expect(filesMissing.code).toBe(0);
      expect(JSON.parse(filesNat.out)).toEqual(JSON.parse(filesBun.out));
      expect(JSON.parse(filesMissing.out)).toEqual(JSON.parse(filesBun.out));

      // search (hit -> exit 0, miss -> exit 1)
      const hitNat = runOpenark(["search", "wantsJson", "tools/openark-shared.ts", "--json"]);
      const hitBun = runOpenark(["search", "wantsJson", "tools/openark-shared.ts", "--json"], { OPENARK_CLI_RUNTIME: "bun" });
      const hitMissing = runOpenark(["search", "wantsJson", "tools/openark-shared.ts", "--json"], noBinEnv);
      expect(hitNat.code).toBe(0);
      expect(hitBun.code).toBe(0);
      expect(hitMissing.code).toBe(0);
      expect(JSON.parse(hitNat.out)).toEqual(JSON.parse(hitBun.out));
      expect(JSON.parse(hitMissing.out)).toEqual(JSON.parse(hitBun.out));

      const missNat = runOpenark(["search", "ZZZ_NO_SUCH_SYMBOL_987654", "tools/openark-shared.ts", "--json"]);
      const missBun = runOpenark(["search", "ZZZ_NO_SUCH_SYMBOL_987654", "tools/openark-shared.ts", "--json"], { OPENARK_CLI_RUNTIME: "bun" });
      expect(missNat.code).toBe(1);
      expect(missBun.code).toBe(1);
      expect(JSON.parse(missNat.out)).toEqual(JSON.parse(missBun.out));
    } finally {
      rmSync(emptyHome, { recursive: true, force: true });
    }
  }, LIVE_TIMEOUT_MS);
});

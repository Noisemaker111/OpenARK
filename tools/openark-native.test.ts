// openark-native.test.ts — unit & live tests for workspace-current Blood `openark-cli` resolution,
// atomic caching, invalidation, stale-binary bypass in Linux InstaBox worker checkouts, and Bun fallback.
import { describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  buildNativeInvocation,
  computeNativeCliKey,
  ensureWorkspaceNativeCli,
  execNativeCli,
  isNativeDisabled,
  isWorkerCheckout,
  NativeCliBuildError,
  resolveNativeCli,
  tryNativeCli,
} from "./openark-native.ts";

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

function makeFakeBlood(dir: string, versionText: string): string {
  const bin = path.join(dir, "blood");
  writeFileSync(bin, `#!/usr/bin/env sh\nif [ "$1" = "--version" ]; then echo "${versionText}"; exit 0; fi\nexit 1\n`);
  chmodSync(bin, 0o755);
  return bin;
}

function makeFakeWorkspace(root: string): void {
  mkdirSync(path.join(root, "blood", "cli"), { recursive: true });
  mkdirSync(path.join(root, "blood-ark-core"), { recursive: true });
  writeFileSync(path.join(root, "workspace.blood"), "Workspace { members: [\"blood/cli\", \"blood-ark-core\"] }\n");
  writeFileSync(path.join(root, "package.lock"), "Lock { deps: [] }\n");
  writeFileSync(path.join(root, "blood", "cli", "package.blood"), "Package { name: \"openark_cli\" }\n");
  writeFileSync(path.join(root, "blood", "cli", "main.blood"), "fn main() {}\n");
  writeFileSync(path.join(root, "blood", "cli", "cli_tests.blood"), "test \"a\" {}\n");
  writeFileSync(path.join(root, "blood-ark-core", "package.blood"), "Package { name: \"blood_ark_core\" }\n");
  writeFileSync(path.join(root, "blood-ark-core", "main.blood"), "fn core() {}\n");
  writeFileSync(path.join(root, "README.md"), "# docs\n");
}

describe("isWorkerCheckout", () => {
  test("detects Linux InstaBox (.t3box) worker checkouts and rejects PC/OVH/missing-cli", () => {
    const repo = "/work/OpenARK";
    const hasCli = (p: string) => p === path.join(repo, "blood", "cli", "package.blood");
    const hasT3Box = (p: string) => hasCli(p) || p === path.join("/srv/t3", ".t3box");

    expect(isWorkerCheckout(repo, { platform: "linux", env: { T3CODE_BOX_UNIT: "instabox:abc" }, homeDir: "/srv/t3", exists: hasCli })).toBe(true);
    expect(isWorkerCheckout(repo, { platform: "linux", env: { GIT_CONFIG_GLOBAL: "/srv/t3/.t3box/gitconfig" }, homeDir: "/srv/t3", exists: hasCli })).toBe(true);
    expect(isWorkerCheckout(repo, { platform: "linux", env: {}, homeDir: "/srv/t3", exists: hasT3Box })).toBe(true);

    // Never on Windows PC or macOS
    expect(isWorkerCheckout(repo, { platform: "win32", env: { T3CODE_BOX_UNIT: "instabox:abc" }, homeDir: "C:\\Users\\jon", exists: hasCli })).toBe(false);
    expect(isWorkerCheckout(repo, { platform: "darwin", env: { T3CODE_BOX_UNIT: "instabox:abc" }, homeDir: "/Users/jon", exists: hasCli })).toBe(false);

    // Never on OVH (/srv/ark present)
    expect(isWorkerCheckout(repo, { platform: "linux", env: { T3CODE_BOX_UNIT: "instabox:abc" }, homeDir: "/srv/t3", exists: (p) => hasCli(p) || p === "/srv/ark" })).toBe(false);

    // Never outside an OpenARK checkout with blood/cli/package.blood
    expect(isWorkerCheckout(repo, { platform: "linux", env: { T3CODE_BOX_UNIT: "instabox:abc" }, homeDir: "/srv/t3", exists: () => false })).toBe(false);
  });
});

describe("resolveNativeCli", () => {
  test("OPENARK_CLI_RUNTIME=bun and OPENARK_USE_BUN=1 disable native delegation", () => {
    expect(isNativeDisabled({ OPENARK_CLI_RUNTIME: "bun" })).toBe(true);
    expect(isNativeDisabled({ OPENARK_CLI_RUNTIME: " BUN " })).toBe(true);
    expect(isNativeDisabled({ OPENARK_USE_BUN: "1" })).toBe(true);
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

  test("prefers openark-cli on PATH when outside a worker checkout", () => {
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

  test("falls back to ~/.local/bin/openark-cli(.exe) when not on PATH outside a worker checkout", () => {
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

  test("never returns stale PATH or ~/.local/bin binary inside a worker checkout", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-worker-"));
    try {
      const repo = path.join(tmp, "repo");
      makeFakeWorkspace(repo);
      const stale = path.join(tmp, "stale-openark-cli");
      writeFileSync(stale, "#!/bin/sh\necho STALE\nexit 99\n");
      chmodSync(stale, 0o755);
      const bloodBin = makeFakeBlood(tmp, "blood 0.0.19 (#test)");

      const resolved = resolveNativeCli({
        repoRoot: repo,
        platform: "linux",
        homeDir: tmp,
        env: { T3CODE_BOX_UNIT: "instabox:test", OPENARK_CLI_CACHE_DIR: path.join(tmp, "cache") },
        which: (cmd) => (cmd === "openark-cli" ? stale : cmd === "blood" ? bloodBin : null),
      });
      expect(resolved).toBeNull();
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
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

describe("computeNativeCliKey & ensureWorkspaceNativeCli", () => {
  test("invalidates on compiler, blood/cli, blood-ark-core, workspace.blood, and package.lock; ignores unrelated and *_tests.blood edits", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-key-"));
    try {
      const repo = path.join(tmp, "repo");
      makeFakeWorkspace(repo);
      const bloodBin = makeFakeBlood(tmp, "blood 0.0.19 (#aaa)");
      const opts = { platform: "linux" as const, homeDir: tmp, env: {}, which: (c: string) => (c === "blood" ? bloodBin : null) };

      const base = computeNativeCliKey(repo, opts).key;

      // Unrelated edit and *_tests.blood edit keep the exact same key
      writeFileSync(path.join(repo, "README.md"), "# changed docs\n");
      writeFileSync(path.join(repo, "blood", "cli", "cli_tests.blood"), "test \"b\" {}\n");
      expect(computeNativeCliKey(repo, opts).key).toBe(base);

      // blood/cli source edit changes key
      writeFileSync(path.join(repo, "blood", "cli", "main.blood"), "fn main() { /* v2 */ }\n");
      const afterCli = computeNativeCliKey(repo, opts).key;
      expect(afterCli).not.toBe(base);

      // blood-ark-core edit changes key
      writeFileSync(path.join(repo, "blood-ark-core", "main.blood"), "fn core() { /* v2 */ }\n");
      const afterCore = computeNativeCliKey(repo, opts).key;
      expect(afterCore).not.toBe(afterCli);

      // workspace.blood edit changes key
      writeFileSync(path.join(repo, "workspace.blood"), "Workspace { members: [\"blood/cli\"] }\n");
      const afterWs = computeNativeCliKey(repo, opts).key;
      expect(afterWs).not.toBe(afterCore);

      // package.lock edit changes key
      writeFileSync(path.join(repo, "package.lock"), "Lock { deps: [\"x\"] }\n");
      const afterLock = computeNativeCliKey(repo, opts).key;
      expect(afterLock).not.toBe(afterWs);

      // Compiler version change changes key
      makeFakeBlood(tmp, "blood 0.0.20 (#bbb)");
      expect(computeNativeCliKey(repo, opts).key).not.toBe(afterLock);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("builds atomically on first use, reuses cached binary, and fails loudly without leaving temp files", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-build-"));
    try {
      const repo = path.join(tmp, "repo");
      const cache = path.join(tmp, "cache");
      makeFakeWorkspace(repo);
      const bloodBin = makeFakeBlood(tmp, "blood 0.0.19 (#aaa)");
      let buildCalls = 0;
      const logs: string[] = [];
      const opts = {
        platform: "linux" as const,
        homeDir: tmp,
        env: { OPENARK_CLI_CACHE_DIR: cache, T3CODE_BOX_UNIT: "instabox:test" },
        which: (c: string) => (c === "blood" ? bloodBin : null),
        stderr: (m: string) => logs.push(m),
        build: (_r: string, _b: string, tmpOut: string) => {
          buildCalls++;
          writeFileSync(tmpOut, "#!/bin/sh\necho OK\n");
          return { code: 0, output: "" };
        },
      };

      const first = ensureWorkspaceNativeCli(repo, opts);
      const second = ensureWorkspaceNativeCli(repo, opts);
      expect(second).toBe(first);
      expect(buildCalls).toBe(1);
      expect(logs.length).toBe(1);
      expect(readdirSync(path.dirname(first))).toEqual(["openark-cli"]);

      // Source edit triggers clean rebuild; failing build cleans up tmp file and throws
      writeFileSync(path.join(repo, "blood", "cli", "main.blood"), "fn main() { broken }\n");
      expect(() =>
        ensureWorkspaceNativeCli(repo, {
          ...opts,
          build: (_r, _b, tmpOut) => {
            writeFileSync(tmpOut, "partial");
            return { code: 2, output: "compile boom" };
          },
        }),
      ).toThrow(NativeCliBuildError);

      const errLogs: string[] = [];
      return execNativeCli(["pdb", "where"], repo, {
        repoRoot: repo,
        ...opts,
        stderr: (m: string) => errLogs.push(m),
        build: () => ({ code: 3, output: "boom" }),
      }).then((code) => {
        expect(code).toBe(3);
        expect(errLogs.some((m) => m.includes("boom"))).toBe(true);
      });
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

describe("buildNativeInvocation", () => {
  const repoRoot = path.resolve("/repo");
  const cwd = path.resolve("/repo");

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

describe("tools/openark.ts live native delegation, stale bypass & Bun fallback", () => {
  test("--help and non-native commands do not compile a workspace Blood CLI", () => {
    const freshCache = mkdtempSync(path.join(os.tmpdir(), "openark-nocache-"));
    try {
      const env = { OPENARK_CLI_CACHE_DIR: freshCache };
      for (const [args, expectedCode] of [
        [["--help"], 0],
        [["commands", "--json"], 0],
        [["asset", "--help"], 0],
        [["mod-pack", "--help"], 0],
        [["pdb", "--help"], 0],
        [["pdb", "help"], 0],
        [["have", "--help"], 0],
        [["vps", "--help"], 0],
        [["mod", "--help"], 0],
        [["symbols", "--help"], 0],
        [["lookup", "--help"], 2], // existing Bun tools/lookup.ts usage exit code
        [["server", "--help"], 1], // existing Bun tools/server-mcp.ts usage exit code
      ] as const) {
        const res = runOpenark([...args], env);
        expect(res.code).toBe(expectedCode);
        expect(res.err).not.toContain("building workspace Blood CLI");
      }
      expect(readdirSync(freshCache)).toEqual([]);
    } finally {
      rmSync(freshCache, { recursive: true, force: true });
    }
  });

  test("bypasses stale installed openark-cli in worker checkout and matches Bun fallback", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-stale-"));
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
      const disabledEnv = { OPENARK_CLI_BIN: "" };
      const bunEnv = { OPENARK_CLI_RUNTIME: "bun" };

      // Always verify Bun fallback modes match each other
      const symBun = runOpenark(["symbols", "ark-render/crates/panel/src/main.rs", "--max=5", "--json"], bunEnv);
      const symDisabled = runOpenark(["symbols", "ark-render/crates/panel/src/main.rs", "--max=5", "--json"], disabledEnv);
      const filesBun = runOpenark(["files", "ark-render/crates/panel/src/api", "--json"], bunEnv);
      const filesDisabled = runOpenark(["files", "ark-render/crates/panel/src/api", "--json"], disabledEnv);
      const hitBun = runOpenark(["search", "wantsJson", "tools/openark-shared.ts", "--json"], bunEnv);
      const hitDisabled = runOpenark(["search", "wantsJson", "tools/openark-shared.ts", "--json"], disabledEnv);
      const missBun = runOpenark(["search", "ZZZ_NO_SUCH_SYMBOL_987654", "tools/openark-shared.ts", "--json"], bunEnv);
      expect(symBun.code).toBe(0);
      expect(symDisabled.code).toBe(0);
      expect(JSON.parse(symDisabled.out)).toEqual(JSON.parse(symBun.out));
      expect(filesBun.code).toBe(0);
      expect(filesDisabled.code).toBe(0);
      expect(JSON.parse(filesDisabled.out)).toEqual(JSON.parse(filesBun.out));
      expect(hitBun.code).toBe(0);
      expect(hitDisabled.code).toBe(0);
      expect(JSON.parse(hitDisabled.out)).toEqual(JSON.parse(hitBun.out));
      expect(missBun.code).toBe(1);

      // Actual stale-bypass test: must run with Blood installed (CI installs Blood for these paths)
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

      // mod-pack preserves native CLI args and exit codes (and bypasses stale image binary)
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

      // pdb and mod-pack reach the explicit native CLI directly rather than TS fallback
      const pdbStub = path.join(fakeBinDir, "pdb-spy-cli");
      writeFileSync(pdbStub, '#!/usr/bin/env sh\necho "NATIVE_PDB:$*"\nexit 42\n');
      chmodSync(pdbStub, 0o755);
      const pdbSpy = runOpenark(["pdb", "server", "symbols", "SetOwner", "--limit", "3"], { OPENARK_CLI_BIN: pdbStub });
      expect(pdbSpy.code).toBe(42);
      expect(pdbSpy.out.trim()).toBe(`NATIVE_PDB:pdb --root ${REPO_ROOT} server symbols SetOwner --limit 3`);
      const modPackSpy = runOpenark(["mod-pack", "in-dir", "out.zip"], { OPENARK_CLI_BIN: pdbStub });
      expect(modPackSpy.code).toBe(42);
      expect(modPackSpy.out.trim()).toBe("NATIVE_PDB:mod-pack in-dir out.zip");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  }, LIVE_TIMEOUT_MS);

  test("worker checkout fails loudly with missing-compiler diagnostic instead of running stale binary", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "openark-noblood-"));
    try {
      const fakeBinDir = path.join(tmp, "bin");
      const emptyHome = path.join(tmp, "home");
      mkdirSync(fakeBinDir, { recursive: true });
      mkdirSync(emptyHome, { recursive: true });
      const stale = path.join(fakeBinDir, "openark-cli");
      writeFileSync(stale, "#!/usr/bin/env sh\necho STALE_IMAGE_CLI >&2\nexit 97\n");
      chmodSync(stale, 0o755);

      const res = runOpenark(["symbols", "ark-render/crates/panel/src/main.rs", "--max=5", "--json"], {
        OPENARK_CLI_RUNTIME: undefined,
        OPENARK_USE_BUN: undefined,
        OPENARK_CLI_BIN: undefined,
        T3CODE_BOX_UNIT: "instabox:test",
        HOME: emptyHome,
        USERPROFILE: emptyHome,
        PATH: fakeBinDir,
      });
      expect(res.code).toBe(1);
      expect(res.err).not.toContain("STALE_IMAGE_CLI");
      expect(res.err).toContain("blood compiler not found");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

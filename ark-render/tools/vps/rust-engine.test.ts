// `--engine rust|cpp` handover wiring + off-box `build ark-server`: parsing, the
// production-map guard, dry-run command construction, and help parity. All offline.
import { afterEach, describe, expect, spyOn, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { runBuild } from "./build.ts";
import { vpsHelp } from "./help.ts";
import { cmdLiveHandover } from "./live.ts";
import {
  arkServerBuildPlanLines,
  arkServerBuildScript,
  arkServerUploadScript,
  assertRustEngineAllowed,
  buildArkServerOffBox,
  handoverCommand,
  handoverDryRunLines,
  isClusterMapName,
  parseArkServerBuildArgs,
  parseHandoverArgs,
  runArkServerBuild,
  rustServerRemoteBin,
  uploadArkServer,
  type ArkServerBuild,
} from "./rust-engine.ts";

const ARK = "/srv/ark/live/gate-test/ark";

describe("parseHandoverArgs", () => {
  test("defaults to cpp with the legacy command when --engine is omitted", () => {
    const p = parseHandoverArgs(["TheIsland"]);
    expect(p.engine).toBe("cpp");
    expect(p.engineExplicit).toBe(false);
    expect(p.waitPlayers).toBe("600");
    const cmd = handoverCommand(ARK, p);
    expect(cmd).toContain("'gate' 'handover' 'TheIsland'");
    expect(cmd).not.toContain("--engine");
  });

  test("parses --engine rust before the target name (value is not mistaken for the name)", () => {
    const p = parseHandoverArgs(["--engine", "rust", "bench1"]);
    expect(p.name).toBe("bench1");
    expect(p.engine).toBe("rust");
    expect(p.engineExplicit).toBe(true);
  });

  test("parses --engine=<v>, --wait-players and --fast", () => {
    const p = parseHandoverArgs(["bench1", "--engine=cpp", "--wait-players=30", "--fast"]);
    expect(p.engine).toBe("cpp");
    expect(p.waitPlayers).toBe("30");
    expect(p.profile).toBe("fast");
  });

  test("rejects invalid engine, missing values, unknown flags, extra positionals", () => {
    expect(() => parseHandoverArgs(["bench1", "--engine", "java"])).toThrow(/--engine must be 'rust' or 'cpp'/);
    expect(() => parseHandoverArgs(["bench1", "--engine"])).toThrow(/missing value for '--engine'/);
    expect(() => parseHandoverArgs(["bench1", "--bogus"])).toThrow(/unknown option '--bogus'/);
    expect(() => parseHandoverArgs(["bench1", "extra"])).toThrow(/unexpected extra argument/);
    expect(() => parseHandoverArgs(["bench1", "--wait-players", "soon"])).toThrow(/invalid --wait-players/);
    expect(() => parseHandoverArgs(["--engine", "rust"])).toThrow(/usage:/);
  });

  test("testmap: prefix and --testmap both mark an explicit testmap target", () => {
    const a = parseHandoverArgs(["testmap:bench1", "--engine", "rust"]);
    expect(a.name).toBe("bench1");
    expect(a.explicitTestmap).toBe(true);
    const b = parseHandoverArgs(["--testmap", "bench1", "--engine", "rust"]);
    expect(b.name).toBe("bench1");
    expect(b.explicitTestmap).toBe(true);
    expect(() => parseHandoverArgs(["other", "--testmap", "bench1"])).toThrow(/conflicting targets/);
  });
});

describe("production-map safety guard", () => {
  test("recognizes cluster maps loosely, like the panel", () => {
    for (const m of ["TheIsland", "the island", "island", "Ragnarok", "rag", "Aberration_P", "Gen2", "gen1", "Genesis Part 1", "Fjordur"]) {
      expect(isClusterMapName(m)).toBe(true);
    }
    for (const m of ["bench1", "rigauth", "modtest"]) expect(isClusterMapName(m)).toBe(false);
  });

  test("refuses --engine rust on a cluster map without --allow-prod-rust", () => {
    const p = parseHandoverArgs(["TheIsland", "--engine", "rust"]);
    expect(() => assertRustEngineAllowed(p)).toThrow(/REFUSED: --engine rust on production cluster map 'TheIsland'.*--allow-prod-rust/s);
    expect(() => handoverDryRunLines(p)).toThrow(/REFUSED/);
  });

  test("allows rust with --allow-prod-rust, on testmaps, and cpp anywhere", () => {
    assertRustEngineAllowed(parseHandoverArgs(["TheIsland", "--engine", "rust", "--allow-prod-rust"]));
    assertRustEngineAllowed(parseHandoverArgs(["bench1", "--engine", "rust"]));
    assertRustEngineAllowed(parseHandoverArgs(["testmap:bench1", "--engine", "rust"]));
    assertRustEngineAllowed(parseHandoverArgs(["--testmap", "bench1", "--engine", "rust"]));
    assertRustEngineAllowed(parseHandoverArgs(["TheIsland", "--engine", "cpp"]));
    assertRustEngineAllowed(parseHandoverArgs(["TheIsland"]));
  });
});

describe("handover command construction", () => {
  test("--engine cpp goes through ark handover --engine cpp (rollback)", () => {
    const p = parseHandoverArgs(["TheIsland", "--engine", "cpp"]);
    const cmd = handoverCommand(ARK, p);
    expect(cmd).toContain(`'${ARK}' 'handover' 'TheIsland' '--engine' 'cpp' '--wait-players' '600' '--json'`);
    expect(cmd).not.toContain("'gate' 'handover'");
    expect(cmd).not.toContain("ARK_RUST_SERVER_BIN");
  });

  test("--engine rust carries ARK_RUST_SERVER_BIN at the uploaded path", () => {
    const p = parseHandoverArgs(["bench1", "--engine", "rust"]);
    const remote = rustServerRemoteBin("/srv/ark/dev-build-live");
    expect(remote).toBe("/srv/ark/dev-build-live/bin/ark-server");
    const cmd = handoverCommand(ARK, p, remote);
    expect(cmd).toContain(`ARK_RUST_SERVER_BIN='/srv/ark/dev-build-live/bin/ark-server'`);
    expect(cmd).toContain(`'handover' 'bench1' '--engine' 'rust'`);
    expect(() => handoverCommand(ARK, p)).toThrow(/needs the uploaded ark-server path/);
  });

  test("dry-run lines for rust show build, upload and the exact command; cpp shows no upload", () => {
    const rust = parseHandoverArgs(["bench1", "--engine", "rust", "--dry-run"]);
    const lines = handoverDryRunLines(rust, ARK, "/ws-live/bin/ark-server");
    expect(lines.join("\n")).toContain("build games/evolved/ark-server (release) off-box");
    expect(lines.join("\n")).toContain("upload to /ws-live/bin/ark-server");
    expect(lines.at(-1)).toContain("ARK_RUST_SERVER_BIN='/ws-live/bin/ark-server'");
    const lines2 = handoverDryRunLines(rust, ARK);
    expect(lines2.join("\n")).toContain("upload to <live-workspace>/bin/ark-server");

    const cpp = parseHandoverArgs(["bench1", "--engine", "cpp", "--dry-run"]);
    const cppLines = handoverDryRunLines(cpp, ARK).join("\n");
    expect(cppLines).toContain("'--engine' 'cpp'");
    expect(cppLines).not.toContain("ARK_RUST_SERVER_BIN");
    expect(cppLines).not.toContain("upload");
  });

  test("--rust-bin dry-run uses the given host path and skips the build", () => {
    const p = parseHandoverArgs(["bench1", "--engine", "rust", "--rust-bin", "/srv/ark/bin/ark-server", "--dry-run"]);
    const lines = handoverDryRunLines(p, ARK).join("\n");
    expect(lines).toContain("using existing host binary /srv/ark/bin/ark-server (--rust-bin), no build");
    expect(lines).toContain("ARK_RUST_SERVER_BIN='/srv/ark/bin/ark-server'");
    expect(lines).not.toContain("off-box");
  });
});

describe("cmdLiveHandover dry-run / guard (no build, no ssh)", () => {
  const err = spyOn(console, "error").mockImplementation(() => {});
  afterEach(() => err.mockClear());

  test("testmap rust dry-run prints the plan and exits 0", async () => {
    const said: string[] = [];
    const code = await cmdLiveHandover(["testmap:bench1", "--engine", "rust", "--dry-run"], (s) => said.push(s));
    expect(code).toBe(0);
    expect(said.join("\n")).toContain("--engine");
    expect(said.join("\n")).toContain("ARK_RUST_SERVER_BIN=");
  });

  test("cluster rust dry-run is refused with exit 2 before any build", async () => {
    const code = await cmdLiveHandover(["TheIsland", "--engine", "rust", "--dry-run"], () => {});
    expect(code).toBe(2);
  });

  test("invalid args exit 2", async () => {
    expect(await cmdLiveHandover(["bench1", "--engine", "java"], () => {})).toBe(2);
    expect(await cmdLiveHandover([], () => {})).toBe(2);
  });
});

describe("off-box ark-server build script", () => {
  test("release script builds --bin ark-server for the box triple from the synced crates", () => {
    const s = arkServerBuildScript("release", "target/vps-rust-build/x");
    expect(s).toContain("cargo build --manifest-path");
    expect(s).toContain("--target x86_64-unknown-linux-gnu --release --bin ark-server");
    expect(s).toContain("games/evolved/ark-server");
    expect(s).toContain("helpers/ark-contracts");
    expect(s).toContain("ARK_SERVER_SHA256");
  });

  test("fast script uses the fast profile dir", () => {
    const s = arkServerBuildScript("fast", "out");
    expect(s).toContain("--profile fast --bin ark-server");
    expect(s).toContain("/fast/ark-server");
  });

  test("upload script writes stdin atomically to a tmp file then moves into place", () => {
    const s = arkServerUploadScript("/ws/bin/ark-server");
    expect(s).toContain("cat > '/ws/bin/ark-server.tmp.$$'");
    expect(s).toContain("chmod 755 '/ws/bin/ark-server.tmp.$$'");
    expect(s).toContain("mv -f '/ws/bin/ark-server.tmp.$$' '/ws/bin/ark-server'");
  });
});

describe("buildArkServerOffBox (injected compute)", () => {
  const dir = mkdtempSync(join(tmpdir(), "ark-server-build-"));
  afterEach(() => rmSync(dir, { recursive: true, force: true }));

  test("fails closed when compute has no machine (no game-host fallback)", async () => {
    await expect(
      buildArkServerOffBox("release", {
        say: () => {},
        runCompute: async () => ({ code: 69, log: "compute: degraded: no machine" }),
        boxGlibc: async () => "2.39",
      }),
    ).rejects.toThrow(/no machine.*refusing to build on the game host/s);
  });

  test("happy path returns the local binary hash via the injected runner", async () => {
    const { mkdirSync } = await import("node:fs");
    const fakeRun = async (args: string[], cwd: string) => {
      const outRel = args[args.indexOf("--out") + 1]!.replace(/\*\*$/, "");
      mkdirSync(join(cwd, outRel), { recursive: true });
      writeFileSync(join(cwd, outRel, "ark-server"), "fake-ark-server");
      return { code: 0, log: "compute: ran on boat:bx_1 (boat)\nARK_SERVER_GLIBC GLIBC_2.39" };
    };
    const built = await buildArkServerOffBox("release", {
      say: () => {},
      runCompute: fakeRun,
      boxGlibc: async () => "2.39",
      label: () => `test-happy-${process.pid}`,
    });
    expect(built.place).toBe("boat");
    expect(built.sizeBytes).toBe("fake-ark-server".length);
    expect(built.sha256).toMatch(/^[0-9a-f]{64}$/);
    rmSync(join(dir, "..", "..", "nope"), { recursive: true, force: true });
    // Clean the materialized output under the repo target dir.
    const { readdirSync } = await import("node:fs");
    expect(readdirSync(join(built.localPath, ".."))).toContain("ark-server");
    rmSync(join(built.localPath, ".."), { recursive: true, force: true });

    await expect(
      buildArkServerOffBox("release", {
        say: () => {},
        runCompute: async () => ({ code: 1, log: "error: boom" }),
        boxGlibc: async () => "2.39",
        label: () => "test-fail",
      }),
    ).rejects.toThrow(/failed \(exit 1\)/);
  });
});

describe("uploadArkServer (injected ssh)", () => {
  test("verifies the remote SHA-256 matches the local file", async () => {
    const dir = mkdtempSync(join(tmpdir(), "ark-server-upload-"));
    try {
      const bin = join(dir, "ark-server");
      writeFileSync(bin, "fake-ark-server");
      const { createHash } = await import("node:crypto");
      const sha = createHash("sha256").update("fake-ark-server").digest("hex");
      const seen: string[] = [];
      const fakeRun = (async (cmd: string) => {
        seen.push(cmd);
        return { status: 0, stdout: `${sha}  /ws/bin/ark-server\n`, stderr: "" };
      }) as never;
      const got = await uploadArkServer(bin, "/ws/bin/ark-server", fakeRun);
      expect(got.sha256).toBe(sha);
      expect(seen[0]).toContain("cat > '/ws/bin/ark-server.tmp.$$'");
      expect(seen[0]).toContain("mv -f '/ws/bin/ark-server.tmp.$$' '/ws/bin/ark-server'");
      const badRun = (async () => ({ status: 0, stdout: "deadbeef\n", stderr: "" })) as never;
      await expect(uploadArkServer(bin, "/ws/bin/ark-server", badRun)).rejects.toThrow(/SHA-256 mismatch/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("vps build ark-server", () => {
  const logs: string[] = [];
  const log = spyOn(console, "log").mockImplementation((...a: unknown[]) => void logs.push(a.join(" ")));
  const err = spyOn(console, "error").mockImplementation(() => {});
  afterEach(() => {
    logs.length = 0;
    log.mockClear();
    err.mockClear();
  });

  test("parses profile/install options and refuses production install paths", () => {
    expect(parseArkServerBuildArgs(["ark-server"])).toEqual({ profile: "release", dryRun: false, installDest: undefined });
    expect(parseArkServerBuildArgs(["ark-server", "--fast", "--testmap", "bench1"]).installDest).toBe("/srv/ark/testmaps/bench1/ark-server");
    expect(() => parseArkServerBuildArgs(["ark-server", "--install-to", "/srv/ark/bin/ark-server"])).toThrow(/REFUSED.*production path/);
    expect(() => parseArkServerBuildArgs(["ark-server", "livemods"])).toThrow(/takes no other target/);
  });

  test("--dry-run prints the plan and never builds or uploads", async () => {
    const boom = async (): Promise<never> => {
      throw new Error("must not run");
    };
    const code = await runArkServerBuild(["ark-server", "--dry-run", "--testmap", "bench1"], { build: boom as never, upload: boom as never });
    expect(code).toBe(0);
    expect(logs.join("\n")).toContain("build ark-server (release)");
    expect(logs.join("\n")).toContain("upload ark-server to /srv/ark/testmaps/bench1/ark-server");
    expect(arkServerBuildPlanLines(parseArkServerBuildArgs(["ark-server"])).join("\n")).toContain("install: none");
  });

  test("real build uploads when --testmap is given, with injected builder/uploader", async () => {
    const dir = mkdtempSync(join(tmpdir(), "ark-server-real-"));
    try {
      const bin = join(dir, "ark-server");
      writeFileSync(bin, "fake-ark-server");
      const built: ArkServerBuild = { localPath: bin, sha256: "abc", sizeBytes: 15, place: "boat:x", ms: 1, glibc: "2.39", compiled: [] };
      const uploads: Array<[string, string]> = [];
      const code = await runArkServerBuild(["ark-server", "--testmap", "bench1"], {
        build: async () => built,
        upload: (async (local: string, remote: string) => {
          uploads.push([local, remote]);
          return { sha256: "abc", sizeBytes: 15 };
        }) as never,
      });
      expect(code).toBe(0);
      expect(uploads).toEqual([[bin, "/srv/ark/testmaps/bench1/ark-server"]]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("runBuild refuses to combine ark-server with other targets and handles --dry-run", async () => {
    const noSsh = async (): Promise<never> => {
      throw new Error("must not ssh");
    };
    expect(await runBuild(["ark-server", "livemods"], undefined, noSsh as never)).toBe(1);
    expect(await runBuild(["ark-server", "--dry-run"], undefined, noSsh as never)).toBe(0);
    expect(logs.join("\n")).toContain("build ok target=ark-server profile=release (dry-run)");
    expect(await runBuild(["livemods", "--dry-run"], undefined, noSsh as never)).toBe(1);
  });
});

describe("help parity", () => {
  test("live help documents --engine and the prod guard; build help documents ark-server", () => {
    expect(vpsHelp("live")).toContain("--engine rust|cpp");
    expect(vpsHelp("live")).toContain("--allow-prod-rust");
    expect(vpsHelp("live")).toContain("--dry-run");
    expect(vpsHelp("build")).toContain("ark-server");
  });
});

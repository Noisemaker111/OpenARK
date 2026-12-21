// native-check.test.ts — offline tests for tools/native-check.ts (no network, no cargo, no compute).
import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { REGISTRY } from "./openark.ts";
import { resolveVpsIp } from "../ark-render/tools/lib/env.ts";
import { createHash } from "node:crypto";
import {
  buildNativeCheckScript,
  buildOutputs,
  collectUploadFiles,
  discoverNativeCrates,
  isProtectedUploadHost,
  nativeComputeArgs,
  parseNativeCheckArgs,
  parseUploadTarget,
  profileArgs,
  repoRoot,
  serverOutStage,
  sha256Hex,
  shQuote,
  uploadArtifacts,
  uploadPlanLine,
  validateOutPath,
  type NativeCheckOptions,
  type UploadFile,
} from "./native-check.ts";

const root = repoRoot();
const crates = discoverNativeCrates(root);
const FIXTURE = ["--crates", "ark-server,ark-handover", "--profile", "fast", "--clippy", "--build-server", "--out", "target/parity/ark-server"];

function parse(args: string[]): NativeCheckOptions {
  return parseNativeCheckArgs(args, crates);
}

function decodeComputeScript(argvTail: string[]): string {
  const payload = argvTail.at(-1) ?? "";
  const m = /^echo ([A-Za-z0-9+/=]+) \| base64 -d \| bash$/.exec(payload);
  if (!m) throw new Error(`unexpected bash -c payload: ${payload.slice(0, 80)}`);
  return Buffer.from(m[1]!, "base64").toString("utf8");
}

function findSh(): string | null {
  const probe = spawnSync("sh", ["-c", "exit 0"], { encoding: "utf8" });
  if (probe.status === 0) return "sh";
  for (const cand of ["C:\\Program Files\\Git\\bin\\sh.exe", "C:\\Program Files\\Git\\usr\\bin\\sh.exe"]) {
    if (existsSync(cand)) return cand;
  }
  return null;
}

function shSyntaxOk(script: string): void {
  expect(script).not.toContain("\r");
  expect(script).not.toContain("\\");
  const sh = findSh();
  if (!sh) throw new Error("no POSIX sh found on this box (expected git sh or a Linux CI sh)");
  const dir = mkdtempSync(path.join(os.tmpdir(), "native-check-"));
  try {
    const file = path.join(dir, "remote.sh");
    writeFileSync(file, script);
    const res = spawnSync(sh, ["-n", file], { encoding: "utf8" });
    expect(res.status).toBe(0);
    expect(res.stderr).toBe("");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

describe("discoverNativeCrates", () => {
  test("finds every standalone games/evolved crate workspace", () => {
    expect(crates.length).toBeGreaterThanOrEqual(19);
    const names = crates.map((c) => c.name);
    expect(names).toContain("ue-archive");
    expect(names).toContain("ark-server");
    expect(names).toEqual([...names].sort((a, b) => a.localeCompare(b)));
    for (const c of crates) {
      expect(c.manifest).toBe(`${c.dir}/Cargo.toml`);
      expect(existsSync(path.join(root, c.manifest))).toBe(true);
    }
  });

  test("registers the ark-render server crates alongside games/evolved", () => {
    const byName = new Map(crates.map((c) => [c.name, c]));
    expect(byName.get("ark-panel")).toMatchObject({ manifest: "ark-render/crates/panel/Cargo.toml", workspace: "ark-render" });
    expect(byName.get("livemods")).toMatchObject({ manifest: "ark-render/crates/livemods/Cargo.toml", workspace: "ark-render" });
    expect(byName.get("arkfix")).toMatchObject({ manifest: "ark-render/crates/arkfix/Cargo.toml", workspace: "ark-render" });
    // `--crates all`/default stay focused on games/evolved.
    const gamesOnly = crates.filter((c) => c.workspace === "games/evolved").map((c) => c.name);
    expect(gamesOnly).not.toContain("ark-panel");
    expect(parse([]).crates).toEqual(gamesOnly);
    expect(parse(["--crates", "all"]).crates).toEqual(gamesOnly);
    expect(parse(["--crates", "ark-server,ark-panel,livemods"]).crates).toEqual(["ark-server", "ark-panel", "livemods"]);
  });
});

describe("parseNativeCheckArgs", () => {
  test("defaults: all games/evolved crates, fast profile, no clippy/build", () => {
    const o = parse([]);
    expect(o.crates).toEqual(crates.filter((c) => c.workspace === "games/evolved").map((c) => c.name));
    expect(o).toMatchObject({ profile: "fast", clippy: false, buildServer: false, build: [], upload: null, dryRun: false });
  });

  test("parses the full fixture (= and space forms)", () => {
    expect(parse(FIXTURE)).toMatchObject({
      crates: ["ark-server", "ark-handover"],
      profile: "fast",
      clippy: true,
      buildServer: true,
      out: "target/parity/ark-server",
    });
    expect(parse(["--crates=ark-ai", "--profile=release"]).crates).toEqual(["ark-ai"]);
    expect(parse(["--crates=all"]).crates).toHaveLength(crates.filter((c) => c.workspace === "games/evolved").length);
  });

  test("validation rejects unknown crates, flags, profiles and unsafe paths", () => {
    expect(() => parse(["--crates", "nope-crate"])).toThrow(/unknown crate/);
    expect(() => parse(["--frobnicate"])).toThrow(/unknown option/);
    expect(() => parse(["--profile", "ludicrous"])).toThrow(/--profile must be/);
    expect(() => parse(["--crates", "all,ark-ai"])).toThrow(/cannot be combined/);
    expect(() => parse(["--crates"])).toThrow(/needs a value/);
    expect(() => parse(["--out", "../escape/ark-server"])).toThrow(/repo-relative/);
    expect(() => parse(["--out", "C:\\abs\\ark-server"])).toThrow(/repo-relative/);
    expect(validateOutPath("target/parity/ark-server")).toBe("target/parity/ark-server");
    expect(validateOutPath("target\\parity\\ark-server")).toBe("target/parity/ark-server");
  });

  test("--out implies --build-server; duplicates collapse", () => {
    expect(parse(["--out", "target/x/ark-server"]).buildServer).toBe(true);
    expect(parse(["--out", "target/x/ark-server"]).build).toEqual(["ark-server"]);
    expect(parse(["--crates", "ark-ai,ark-ai"]).crates).toEqual(["ark-ai"]);
  });

  test("--build takes a validated comma list; --build-server is its ark-server alias", () => {
    const multi = parse(["--build", "ark-server,ark-panel,livemods", "--out", "target/stage-test"]);
    expect(multi.build).toEqual(["ark-server", "ark-panel", "livemods"]);
    expect(multi.buildServer).toBe(true);
    expect(multi.out).toBe("target/stage-test");
    expect(parse(["--build=arkfix"]).build).toEqual(["arkfix"]);
    expect(parse(["--build=arkfix"]).out).toBe("target/native-check");
    expect(parse(["--build-server"]).build).toEqual(["ark-server"]);
    expect(parse(["--build-server"]).buildServer).toBe(true);
    expect(parse(["--build", "ark-panel,ark-panel,arkfix"]).build).toEqual(["ark-panel", "arkfix"]);
    expect(() => parse(["--build", "bogus-bin"])).toThrow(/unknown build target/);
    expect(() => parse(["--build"])).toThrow(/needs a value/);
  });

  test("--upload parses a safe target and refuses the live game host without --allow-live-host", () => {
    expect(parse(["--build", "ark-server", "--upload", "parity-host:/tmp/bin"]).upload).toEqual({ host: "parity-host", remoteDir: "/tmp/bin" });
    expect(parseUploadTarget("parity-host:/tmp/bin/")).toEqual({ host: "parity-host", remoteDir: "/tmp/bin" });
    for (const host of ["ark", resolveVpsIp(), "play.ark.noisemakerjon.com"]) {
      expect(isProtectedUploadHost(host)).toBe(true);
      expect(() => parse(["--build", "ark-server", "--upload", `${host}:/srv/ark/bin`])).toThrow(/--allow-live-host/);
      expect(parse(["--build", "ark-server", "--allow-live-host", "--upload", `${host}:/srv/ark/bin`]).upload).toEqual({ host, remoteDir: "/srv/ark/bin" });
    }
    expect(isProtectedUploadHost("parity-host")).toBe(false);
    expect(() => parse(["--upload", "parity-host:/tmp/bin"])).toThrow(/needs a staged artifact/);
    expect(() => parse(["--build", "ark-server", "--upload", "parity-host:relative/bin"])).toThrow(/absolute POSIX/);
    expect(() => parse(["--build", "ark-server", "--upload", "parity-host:/tmp/bin;rm -rf /"])).toThrow(/not safe/);
    expect(() => parse(["--build", "ark-server", "--upload", "parity-host:/tmp/a b"])).toThrow(/not safe/);
    expect(() => parse(["--build", "ark-server", "--allow-live-host"])).toThrow(/only makes sense/);
  });

  test("the older --allow-<name>-box spelling still allows the live host, and nothing looser does", () => {
    const host = "ark";
    expect(parse(["--build", "ark-server", "--allow-old-name-box", "--upload", `${host}:/srv/ark/bin`]).upload).toEqual({ host, remoteDir: "/srv/ark/bin" });
    expect(() => parse(["--build", "ark-server", "--allow-box", "--upload", `${host}:/srv/ark/bin`])).toThrow();
  });
});

describe("profileArgs", () => {
  test("fast is the cheap iteration profile; release/debug map plainly", () => {
    expect(profileArgs("fast")).toEqual(["--profile", "fast"]);
    expect(profileArgs("release")).toEqual(["--release"]);
    expect(profileArgs("debug")).toEqual([]);
  });
});

describe("buildNativeCheckScript", () => {
  test("one POSIX script: rustup bootstrap, per-crate test+clippy, fail accumulation", () => {
    const opts = parse(FIXTURE);
    const script = buildNativeCheckScript(opts, crates);
    expect(script.startsWith("#!/bin/sh\n")).toBe(true);
    expect(script).toContain("cargo --version >/dev/null 2>&1 || rustup default stable >/dev/null 2>&1 || true");
    expect(script).toContain("rustup component add clippy");
    expect(script).toContain("cargo test --manifest-path 'games/evolved/ark-server/Cargo.toml' --profile fast");
    expect(script).toContain("cargo test --manifest-path 'games/evolved/ark-handover/Cargo.toml' --profile fast");
    expect(script).toContain("cargo clippy --manifest-path 'games/evolved/ark-server/Cargo.toml' --all-targets --profile fast -- -D warnings");
    expect(script).toContain("NATIVE_CHECK_RESULT crate=ark-server kind=test status=$status seconds=$((end - start))");
    expect(script).toContain("NATIVE_CHECK_RESULT crate=ark-handover kind=clippy status=$status seconds=$((end - start))");
    expect(script).toContain("cargo build --manifest-path 'games/evolved/ark-server/Cargo.toml' --profile fast --bin ark-server");
    expect(script).toContain("cp \"$BIN\" \"$PWD/target/parity/ark-server\"");
    expect(script.trimEnd().endsWith("exit \"$fail\"")).toBe(true);
  });

  test("without --clippy/--build-server those steps are absent entirely", () => {
    const script = buildNativeCheckScript(parse(["--crates", "ark-ai"]), crates);
    expect(script).not.toContain("cargo clippy");
    expect(script).not.toContain("rustup component add clippy");
    expect(script).not.toContain("cargo build");
    expect(script).not.toContain("--out");
  });

  test("release/debug profiles reach cargo correctly", () => {
    expect(buildNativeCheckScript(parse(["--crates=ark-ai", "--profile=release"]), crates))
      .toContain("cargo test --manifest-path 'games/evolved/ark-ai/Cargo.toml' --release");
    const dbg = buildNativeCheckScript(parse(["--crates=ark-ai", "--profile=debug"]), crates);
    expect(dbg).toContain("cargo test --manifest-path 'games/evolved/ark-ai/Cargo.toml'\n");
    expect(dbg).not.toContain("--profile");
    expect(dbg).not.toContain("--release");
  });

  test("multi-target --build stages every artifact + sha256sums.txt into --out dir", () => {
    const opts = parse(["--crates", "ark-server,ark-panel,livemods", "--profile", "release", "--build", "ark-server,ark-panel,livemods", "--out", "target/stage-test"]);
    const script = buildNativeCheckScript(opts, crates);
    expect(script).toContain("cargo build --manifest-path 'games/evolved/ark-server/Cargo.toml' --release --bin ark-server");
    expect(script).toContain("cargo build --manifest-path 'ark-render/crates/panel/Cargo.toml' --release -p ark-panel");
    expect(script).toContain("cargo build --manifest-path 'ark-render/crates/livemods/Cargo.toml' --release -p livemods");
    expect(script).toContain('cp "$BIN" "$PWD/target/stage-test/ark-server"');
    expect(script).toContain('cp "$BIN" "$PWD/target/stage-test/ark"');
    expect(script).toContain('cp "$BIN" "$PWD/target/stage-test/liblivemods.so"');
    expect(script).toContain('chmod 755 "$PWD/target/stage-test/ark-server"');
    expect(script).toContain('chmod 755 "$PWD/target/stage-test/ark"');
    expect(script).not.toContain('chmod 755 "$PWD/target/stage-test/liblivemods.so"');
    expect(script).toContain('for f in ark-server ark liblivemods.so; do');
    expect(script).toContain('sha256sum "$f") >> "$PWD/target/stage-test/sha256sums.txt"');
    expect(script).toContain("NATIVE_CHECK_RESULT crate=ark-panel kind=build status=$status");
    expect(buildOutputs(opts.out, opts.build)).toEqual({
      stageDir: "target/stage-test",
      outputs: [
        { target: "ark-server", artifact: "ark-server", dest: "target/stage-test/ark-server", executable: true },
        { target: "ark-panel", artifact: "ark", dest: "target/stage-test/ark", executable: true },
        { target: "livemods", artifact: "liblivemods.so", dest: "target/stage-test/liblivemods.so", executable: false },
      ],
    });
    const tail = nativeComputeArgs(script, opts);
    expect(tail).toContain("target/stage-test/**");
    shSyntaxOk(script);
  });

  test("passes sh -n and carries no PowerShell-quoting pitfalls", () => {
    const script = buildNativeCheckScript(parse(FIXTURE), crates);
    // Structural pitfalls: CRs, backslash-escaped quotes, unquoted manifest paths.
    expect(script).not.toContain("\r");
    expect(script).not.toContain('\\');
    for (const c of crates) {
      if (script.includes(c.manifest)) expect(script).toContain(`'${c.manifest}'`);
    }
    const sh = findSh();
    if (!sh) throw new Error("no POSIX sh found on this box (expected git sh or a Linux CI sh)");
    const dir = mkdtempSync(path.join(os.tmpdir(), "native-check-"));
    try {
      const file = path.join(dir, "remote.sh");
      writeFileSync(file, script);
      const res = spawnSync(sh, ["-n", file], { encoding: "utf8" });
      expect(res.status).toBe(0);
      expect(res.stderr).toBe("");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("shQuote is safe for hostile values", () => {
    expect(shQuote("plain")).toBe("'plain'");
    expect(shQuote("a'b")).toBe(`'a'\\''b'`);
    expect(shQuote("$(rm -rf ~);`id`")).toBe("'$(rm -rf ~);`id`'");
  });
});

describe("nativeComputeArgs", () => {
  test("exactly one compute run; --out pull-back only with --build-server", () => {
    const opts = parse(FIXTURE);
    const script = buildNativeCheckScript(opts, crates);
    const tail = nativeComputeArgs(script, opts);
    expect(tail.filter((a) => a === "run")).toHaveLength(1);
    expect(tail).toContain("--need");
    expect(tail).toContain("quiet,os=linux,tool=cargo");
    expect(tail).toContain("--out");
    expect(tail).toContain("target/parity/**");
    expect(serverOutStage(opts.out)).toEqual({ stageDir: "target/parity", file: "target/parity/ark-server" });
    expect(decodeComputeScript(tail)).toBe(script);

    const plain = parse(["--crates", "ark-ai"]);
    const plainTail = nativeComputeArgs(buildNativeCheckScript(plain, crates), plain);
    expect(plainTail).not.toContain("--out");
    expect(plainTail).not.toContain("**");
  });

  test("argv elements are shell-free: no local quoting of the script survives", () => {
    const opts = parse(FIXTURE);
    const tail = nativeComputeArgs(buildNativeCheckScript(opts, crates), opts);
    // Every element except the base64 decode payload is a plain safe token.
    for (const a of tail.slice(0, -1)) expect(a).toMatch(/^[A-Za-z0-9_.,/*=-]+$/);
    expect(tail.at(-2)).toBe("-c");
    expect(tail.at(-3)).toBe("bash");
  });
});

describe("uploadArtifacts (mocked runner, offline)", () => {
  function stagingFixture(): { dir: string; files: UploadFile[] } {
    const dir = mkdtempSync(path.join(os.tmpdir(), "native-check-stage-"));
    const mk = (name: string, body: string, executable: boolean): UploadFile => {
      const localPath = path.join(dir, name);
      writeFileSync(localPath, body);
      return { localPath, name, sha256: createHash("sha256").update(body).digest("hex"), executable };
    };
    return { dir, files: [mk("ark-server", "server-bytes", true), mk("ark", "panel-bytes", true), mk("liblivemods.so", "livemods-bytes", false)] };
  }

  function mockRunner(corrupt?: string) {
    const calls: { host: string; cmd: string; input?: Buffer }[] = [];
    const remoteHashes = new Map<string, string>();
    const runner = async (host: string, cmd: string, input?: Buffer) => {
      calls.push({ host, cmd, input });
      if (cmd.startsWith("cat >")) {
        const name = /\/([^'/]+)\.tmp\./.exec(cmd)?.[1]!;
        remoteHashes.set(name, sha256Hex(input ?? Buffer.alloc(0)));
        return { status: 0, stdout: "", stderr: "" };
      }
      if (cmd.startsWith("sha256sum")) {
        const quoted = /'([^']+)'/.exec(cmd)?.[1] ?? "";
        const name = quoted.split("/").at(-1)!;
        const hash = name === corrupt ? "0".repeat(64) : remoteHashes.get(name) ?? "";
        return { status: 0, stdout: `${hash}  ${quoted}\n`, stderr: "" };
      }
      return { status: 0, stdout: "", stderr: "" };
    };
    return { calls, runner };
  }

  test("mkdir, atomic tmp.$$ -> mv, chmod +x on executables only, sha256sum verify per file", async () => {
    const { dir, files } = stagingFixture();
    try {
      const { calls, runner } = mockRunner();
      await uploadArtifacts("parity-host", "/tmp/bin", files, runner);
      expect(calls[0]).toMatchObject({ host: "parity-host", cmd: "mkdir -p '/tmp/bin'" });
      const uploads = calls.filter((c) => c.cmd.startsWith("cat >"));
      expect(uploads).toHaveLength(3);
      expect(uploads[0]!.cmd).toContain("'/tmp/bin/ark-server.tmp.'$$");
      expect(uploads[0]!.cmd).toContain("mv -f");
      expect(uploads[0]!.cmd).toContain("chmod +x '/tmp/bin/ark-server'");
      expect(uploads[0]!.input?.toString()).toBe("server-bytes");
      expect(uploads[1]!.cmd).toContain("chmod +x '/tmp/bin/ark'");
      expect(uploads[2]!.cmd).not.toContain("chmod +x");
      expect(uploads[2]!.cmd).toContain("mv -f");
      const verifies = calls.filter((c) => c.cmd.startsWith("sha256sum"));
      expect(verifies.map((c) => c.cmd)).toEqual(["sha256sum '/tmp/bin/ark-server'", "sha256sum '/tmp/bin/ark'", "sha256sum '/tmp/bin/liblivemods.so'"]);
      expect(uploadPlanLine({ host: "parity-host", remoteDir: "/tmp/bin" }, ["ark-server", "ark-panel", "livemods"])).toContain("parity-host:/tmp/bin");
      // collectUploadFiles hashes the staged bytes the same way.
      const outputs = buildOutputs("target/stage-test", ["ark-server", "ark-panel", "livemods"]).outputs;
      const staged = outputs.map((o) => ({ ...o, dest: path.relative(root, path.join(dir, o.artifact)).split(path.sep).join("/") }));
      expect(collectUploadFiles(root, staged).map((f) => f.sha256)).toEqual(files.map((f) => f.sha256));
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("detects a remote SHA-256 mismatch and stops", async () => {
    const { dir, files } = stagingFixture();
    try {
      const { runner } = mockRunner("ark");
      await expect(uploadArtifacts("parity-host", "/tmp/bin", files, runner)).rejects.toThrow(/SHA-256 mismatch for ark/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("a failed remote step surfaces as a clear upload error", async () => {
    const { dir, files } = stagingFixture();
    try {
      const runner = async () => ({ status: 255, stdout: "", stderr: "connection refused" });
      await expect(uploadArtifacts("parity-host", "/tmp/bin", files, runner)).rejects.toThrow(/mkdir -p \/tmp\/bin failed.*connection refused/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("openark registry + dry-run integration", () => {
  test("native-check is registered with ownsFlags (dispatcher passes --dry-run through)", () => {
    const entry = REGISTRY.find((e) => e.name === "native-check");
    expect(entry?.script?.ark).toBe("../tools/native-check.ts");
    expect(entry?.ownsFlags).toBe(true);
  });

  test("openark native-check --dry-run prints the exact single compute argv + script", () => {
    const res = spawnSync(process.execPath, [path.join(root, "tools", "openark.ts"), "native-check", "--dry-run", ...FIXTURE], {
      cwd: root,
      encoding: "utf8",
      timeout: 60_000,
    });
    expect(res.status).toBe(0);
    const out = res.stdout;
    expect(out).toContain("one compute call");
    const argvLine = out.split(/\r?\n/).find((l) => l.startsWith("argv: "));
    expect(argvLine).toBeDefined();
    const argv = JSON.parse(argvLine!.slice("argv: ".length)) as string[];
    expect(argv.filter((a) => a === "run")).toHaveLength(1);
    expect(argv).toContain("quiet,os=linux,tool=cargo");
    expect(argv).toContain("target/parity/**");
    const script = decodeComputeScript(argv.slice(argv.indexOf("run")));
    expect(script).toContain("cargo test --manifest-path 'games/evolved/ark-server/Cargo.toml' --profile fast");
    expect(script).toContain("cargo test --manifest-path 'games/evolved/ark-handover/Cargo.toml' --profile fast");
    expect(script).toContain("-- -D warnings");
    expect(script).toContain("cp \"$BIN\" \"$PWD/target/parity/ark-server\"");
    // The printed script section matches the script inside the argv, byte for byte.
    expect(out).toContain(script.trimEnd());
  });

  test("brief command dry-run: one compute call, 3 builds, upload plan, zero remote calls", () => {
    const res = spawnSync(process.execPath, [path.join(root, "tools", "openark.ts"), "native-check", "--crates", "ark-server,ark-panel,livemods", "--profile", "release", "--build", "ark-server,ark-panel,livemods", "--upload", "parity-host:/tmp/bin", "--dry-run"], {
      cwd: root, encoding: "utf8", timeout: 60_000,
    });
    expect(res.status).toBe(0);
    expect(res.stdout).toContain("native-check upload plan: parity-host:/tmp/bin");
    expect(res.stdout).toContain("SHA-256 verified");
    expect(res.stdout).toContain("cargo build --manifest-path 'ark-render/crates/panel/Cargo.toml' --release -p ark-panel");
    expect(res.stdout).toContain("cargo build --manifest-path 'ark-render/crates/livemods/Cargo.toml' --release -p livemods");
    expect(res.stdout).toContain("sha256sums.txt");
    const argvLine = res.stdout.split(/\r?\n/).find((l) => l.startsWith("argv: "));
    const argv = JSON.parse(argvLine!.slice("argv: ".length)) as string[];
    expect(argv.filter((a) => a === "run")).toHaveLength(1);
    expect(argv).toContain("target/native-check/**");
  });

  test("dry-run upload to the live game host is refused (exit 2) without --allow-live-host", () => {
    const res = spawnSync(process.execPath, [path.join(root, "tools", "native-check.ts"), "--build", "ark-server", "--upload", "ark:/srv/ark/bin", "--dry-run"], {
      cwd: root, encoding: "utf8", timeout: 60_000,
    });
    expect(res.status).toBe(2);
    expect(res.stderr).toContain("--allow-live-host");
  });

  test("unknown crate fails closed (exit 2) instead of running anything", () => {
    const res = spawnSync(process.execPath, [path.join(root, "tools", "native-check.ts"), "--crates", "bogus"], {
      cwd: root, encoding: "utf8", timeout: 60_000,
    });
    expect(res.status).toBe(2);
    expect(res.stderr).toContain("unknown crate");
  });
});

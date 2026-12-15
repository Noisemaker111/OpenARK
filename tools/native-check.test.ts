// native-check.test.ts — offline tests for tools/native-check.ts (no network, no cargo, no compute).
import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { REGISTRY } from "./openark.ts";
import {
  buildNativeCheckScript,
  discoverNativeCrates,
  nativeComputeArgs,
  parseNativeCheckArgs,
  profileArgs,
  repoRoot,
  serverOutStage,
  shQuote,
  validateOutPath,
  type NativeCheckOptions,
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

describe("discoverNativeCrates", () => {
  test("finds every standalone games/evolved crate workspace", () => {
    expect(crates.length).toBeGreaterThanOrEqual(16);
    const names = crates.map((c) => c.name);
    expect(names).toContain("ue-archive");
    expect(names).toContain("ark-server");
    expect(names).toEqual([...names].sort((a, b) => a.localeCompare(b)));
    for (const c of crates) {
      expect(c.manifest).toBe(`games/evolved/${c.dir}/Cargo.toml`);
      expect(existsSync(path.join(root, c.manifest))).toBe(true);
    }
  });
});

describe("parseNativeCheckArgs", () => {
  test("defaults: all crates, fast profile, no clippy/build", () => {
    const o = parse([]);
    expect(o.crates).toEqual(crates.map((c) => c.name));
    expect(o).toMatchObject({ profile: "fast", clippy: false, buildServer: false, dryRun: false });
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
    expect(parse(["--crates=all"]).crates).toHaveLength(crates.length);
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
    expect(parse(["--crates", "ark-ai,ark-ai"]).crates).toEqual(["ark-ai"]);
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

  test("unknown crate fails closed (exit 2) instead of running anything", () => {
    const res = spawnSync(process.execPath, [path.join(root, "tools", "native-check.ts"), "--crates", "bogus"], {
      cwd: root, encoding: "utf8", timeout: 60_000,
    });
    expect(res.status).toBe(2);
    expect(res.stderr).toContain("unknown crate");
  });
});

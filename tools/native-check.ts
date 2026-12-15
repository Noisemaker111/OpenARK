#!/usr/bin/env bun
// native-check.ts — one-command batched cloud Linux test/clippy/build for the native server crates.
//
// Why this exists (Stage 122): logic debugging used to burn dozens of separate
// `compute run` calls — one per crate, many dying instantly on a missing default
// rustup toolchain or on Windows PowerShell quoting mangling the remote command.
// This tool collapses all of that into ONE `compute run` call:
//   - the remote work is a single POSIX `sh` script (see buildNativeCheckScript),
//   - it crosses to the Linux box base64-encoded inside a single argv element and is
//     spawned as an argv array (never through a local shell), so there is no local
//     quoting layer left to get wrong,
//   - it auto-selects a rustup toolchain when none is default, and installs the
//     clippy component only when clippy was requested and is absent,
//   - every requested crate still runs (clean per-crate pass/fail + timing summary),
//     and the call exits nonzero if anything failed.
//
// Usage: openark native-check [--crates <a,b|all>] [--profile <fast|debug|release>]
//                              [--clippy] [--build-server [--out <path>]] [--dry-run] [--json]
import { existsSync, readFileSync, readdirSync } from "node:fs";
import path from "node:path";
import { delimiter, join } from "node:path";

export const NATIVE_CHECK_NEED = "quiet,os=linux,tool=cargo";
export const NATIVE_CHECK_USAGE =
  "Usage: openark native-check [--crates <c1,c2|all>] [--profile <fast|debug|release>] [--clippy] [--build-server [--out <path>]] [--dry-run] [--json]";
export const DEFAULT_OUT_PATH = "target/native-check/ark-server";
export const NATIVE_CHECK_SERVER_BIN = "ark-server";

export type NativeProfile = "fast" | "debug" | "release";

export interface NativeCrate {
  /** Cargo package name (first `name = "..."` in the manifest). */
  name: string;
  /** Directory name under games/evolved/. */
  dir: string;
  /** Repo-relative manifest path, POSIX separators. */
  manifest: string;
}

export interface NativeCheckOptions {
  crates: string[];
  profile: NativeProfile;
  clippy: boolean;
  buildServer: boolean;
  /** Local destination file for the ark-server binary (POSIX, repo-relative). */
  out: string;
  dryRun: boolean;
  json: boolean;
  help: boolean;
}

export function repoRoot(): string {
  return path.resolve(import.meta.dir, "..");
}

/** POSIX single-quote escaping: immune to $, `, ", \, (, ), |, ;, spaces, newlines. */
export function shQuote(arg: string): string {
  return `'${arg.replace(/'/g, `'\\''`)}'`;
}

/** Every standalone crate workspace under games/evolved/<dir>/Cargo.toml, sorted by package name. */
export function discoverNativeCrates(root: string = repoRoot()): NativeCrate[] {
  const base = path.join(root, "games", "evolved");
  const crates: NativeCrate[] = [];
  let dirs: string[];
  try {
    dirs = readdirSync(base, { withFileTypes: true }).filter((d) => d.isDirectory()).map((d) => d.name);
  } catch {
    return crates;
  }
  for (const dir of dirs.sort()) {
    const manifestAbs = path.join(base, dir, "Cargo.toml");
    if (!existsSync(manifestAbs)) continue;
    const text = readFileSync(manifestAbs, "utf8");
    const name = /^name\s*=\s*"([^"]+)"/m.exec(text)?.[1] ?? dir;
    crates.push({ name, dir, manifest: `games/evolved/${dir}/Cargo.toml` });
  }
  crates.sort((a, b) => a.name.localeCompare(b.name));
  return crates;
}

const CRATE_NAME_RE = /^[a-z0-9][a-z0-9_-]*$/;
const PROFILES: readonly NativeProfile[] = ["fast", "debug", "release"];

/** Normalizes a --out path to a safe repo-relative POSIX path (no `..`, no absolute/drive prefix). */
export function validateOutPath(raw: string): string {
  const posix = raw.replace(/\\/g, "/").trim();
  if (!posix || posix.startsWith("/") || /^[a-zA-Z]:/.test(posix) || posix.split("/").includes("..")) {
    throw new Error(`--out must be a repo-relative path without "..": ${raw}`);
  }
  if (/[\s'"`$\\;&|<>*?~]/.test(posix)) {
    throw new Error(`--out contains characters that are not safe in a path: ${raw}`);
  }
  return posix.replace(/^\.\//, "").replace(/\/+$/, "");
}

/** Directory (repo-relative) that compute --out pulls back, and the binary file inside it. */
export function serverOutStage(out: string): { stageDir: string; file: string } {
  const file = out.endsWith(`/${NATIVE_CHECK_SERVER_BIN}`) ? out : `${out}/${NATIVE_CHECK_SERVER_BIN}`;
  const stageDir = file.slice(0, file.length - NATIVE_CHECK_SERVER_BIN.length).replace(/\/+$/, "") || ".";
  return { stageDir, file };
}

export function parseNativeCheckArgs(args: string[], available: readonly NativeCrate[]): NativeCheckOptions {
  const opts: NativeCheckOptions = {
    crates: available.map((c) => c.name),
    profile: "fast",
    clippy: false,
    buildServer: false,
    out: DEFAULT_OUT_PATH,
    dryRun: false,
    json: false,
    help: false,
  };
  let cratesArg: string | null = null;
  let outArg: string | null = null;
  const takeValue = (flag: string, i: number, arg: string): [string, number] => {
    const eq = arg.indexOf("=");
    if (eq >= 0) return [arg.slice(eq + 1), i];
    const next = args[i + 1];
    if (next === undefined || next.startsWith("--")) throw new Error(`${flag} needs a value`);
    return [next, i + 1];
  };
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--help" || arg === "-h") opts.help = true;
    else if (arg === "--dry-run") opts.dryRun = true;
    else if (arg === "--json") opts.json = true;
    else if (arg === "--clippy") opts.clippy = true;
    else if (arg === "--build-server") opts.buildServer = true;
    else if (arg === "--crates" || arg.startsWith("--crates=")) {
      const [v, ni] = takeValue("--crates", i, arg);
      i = ni;
      cratesArg = v;
    } else if (arg === "--profile" || arg.startsWith("--profile=")) {
      const [v, ni] = takeValue("--profile", i, arg);
      i = ni;
      if (!(PROFILES as readonly string[]).includes(v)) {
        throw new Error(`--profile must be one of ${PROFILES.join("|")} (got "${v}")`);
      }
      opts.profile = v as NativeProfile;
    } else if (arg === "--out" || arg.startsWith("--out=")) {
      const [v, ni] = takeValue("--out", i, arg);
      i = ni;
      outArg = v;
    } else {
      throw new Error(`unknown option "${arg}"`);
    }
  }
  if (cratesArg !== null) {
    const wanted = cratesArg.split(",").map((s) => s.trim()).filter(Boolean);
    if (!wanted.length) throw new Error("--crates needs at least one crate name (or all)");
    if (wanted.includes("all")) {
      if (wanted.length > 1) throw new Error('--crates "all" cannot be combined with other crates');
      opts.crates = available.map((c) => c.name);
    } else {
      const known = new Set(available.map((c) => c.name));
      const unknown = wanted.filter((w) => !CRATE_NAME_RE.test(w) || !known.has(w));
      if (unknown.length) {
        throw new Error(`unknown crate(s): ${[...new Set(unknown)].join(", ")} (available: ${available.map((c) => c.name).join(", ")})`);
      }
      opts.crates = [...new Set(wanted)];
    }
  }
  if (!opts.crates.length) throw new Error("no native crates discovered under games/evolved/*/Cargo.toml");
  if (outArg !== null) {
    opts.out = validateOutPath(outArg);
    opts.buildServer = true; // --out only makes sense when pulling the built binary back
  }
  return opts;
}

/** Cargo profile flags for a profile choice. `fast` is the logic-debugging default (no --release rebuilds). */
export function profileArgs(profile: NativeProfile): string[] {
  if (profile === "release") return ["--release"];
  if (profile === "fast") return ["--profile", "fast"];
  return [];
}

function profileDir(profile: NativeProfile): string {
  return profile === "release" ? "release" : profile === "fast" ? "fast" : "debug";
}

/**
 * The ONE remote POSIX sh script: toolchain bootstrap, then every requested crate's
 * test (and optional clippy) in this single session, then the optional ark-server
 * build copied into the --out staging dir. Per-step `NATIVE_CHECK_RESULT` lines carry
 * crate/kind/status/seconds; the script exits 1 if anything failed, 127 if cargo is
 * still unavailable after the rustup bootstrap. No bashisms: runs under plain `sh -n`.
 */
export function buildNativeCheckScript(opts: NativeCheckOptions, crates: readonly NativeCrate[]): string {
  const byName = new Map(crates.map((c) => [c.name, c]));
  const selected = opts.crates.map((name) => byName.get(name)).filter((c): c is NativeCrate => c !== undefined);
  if (selected.length !== opts.crates.length) throw new Error("crate selection does not match discovered crates");
  // Profile tokens are internal constants (--profile/--release/fast), safe unquoted; paths get shQuote.
  const pArgs = profileArgs(opts.profile).join(" ");
  const pSuffix = pArgs ? ` ${pArgs}` : "";
  const lines: string[] = [
    "#!/bin/sh",
    "# Generated by `openark native-check`: batched Linux tests/clippy/build in one compute session.",
    "export PATH=\"$HOME/.cargo/bin:$PATH\"",
    "cargo --version >/dev/null 2>&1 || rustup default stable >/dev/null 2>&1 || true",
    "if ! cargo --version >/dev/null 2>&1; then",
    "  echo \"native-check: cargo unavailable even after rustup default stable\" >&2",
    "  exit 127",
    "fi",
  ];
  if (opts.clippy) {
    lines.push(
      "if ! command -v cargo-clippy >/dev/null 2>&1; then",
      "  rustup component add clippy >/dev/null 2>&1 || true",
      "fi",
    );
  }
  lines.push("fail=0");
  const step = (crate: NativeCrate, kind: "test" | "clippy") => {
    const isClippy = kind === "clippy";
    const cmd = isClippy
      ? `cargo clippy --manifest-path ${shQuote(crate.manifest)} --all-targets${pSuffix} -- -D warnings`
      : `cargo test --manifest-path ${shQuote(crate.manifest)}${pSuffix}`;
    lines.push(
      `echo "== native-check ${kind} ${crate.name} (profile=${opts.profile}) =="`,
      "start=$(date +%s)",
      cmd,
      "rc=$?",
      "end=$(date +%s)",
      "if [ \"$rc\" -eq 0 ]; then status=pass; else status=fail; fail=1; fi",
      `echo "NATIVE_CHECK_RESULT crate=${crate.name} kind=${kind} status=$status seconds=$((end - start))"`,
    );
  };
  for (const crate of selected) {
    step(crate, "test");
    if (opts.clippy) step(crate, "clippy");
  }
  if (opts.buildServer) {
    const server = byName.get(NATIVE_CHECK_SERVER_BIN);
    if (!server) throw new Error("ark-server crate not discovered; cannot --build-server");
    const { stageDir, file } = serverOutStage(opts.out);
    const dirs = [...new Set([profileDir(opts.profile), "fast", "release", "debug"])]
      .map((d) => `"$TD/${d}/${NATIVE_CHECK_SERVER_BIN}"`)
      .join(" ");
    lines.push(
      `echo "== native-check build-server ${NATIVE_CHECK_SERVER_BIN} (profile=${opts.profile}) =="`,
      "start=$(date +%s)",
      `cargo build --manifest-path ${shQuote(server.manifest)}${pSuffix} --bin ${NATIVE_CHECK_SERVER_BIN}`,
      "rc=$?",
      "end=$(date +%s)",
      "if [ \"$rc\" -eq 0 ]; then status=pass; else status=fail; fail=1; fi",
      `echo "NATIVE_CHECK_RESULT crate=${NATIVE_CHECK_SERVER_BIN} kind=build-server status=$status seconds=$((end - start))"`,
      "if [ \"$rc\" -eq 0 ]; then",
      "  TD=${CARGO_TARGET_DIR:-target}",
      "  BIN=''",
      `  for cand in ${dirs}; do`,
      "    if [ -z \"$BIN\" ] && [ -f \"$cand\" ]; then BIN=\"$cand\"; fi",
      "  done",
      "  if [ -z \"$BIN\" ]; then",
      "    echo \"native-check: built ark-server binary not found under $TD\" >&2",
      "    fail=1",
      "  else",
      `    mkdir -p "$PWD/${stageDir}"`,
      `    cp "$BIN" "$PWD/${file}"`,
      `    chmod 755 "$PWD/${file}"`,
      "  fi",
      "fi",
    );
  }
  lines.push(
    "if [ \"$fail\" -eq 0 ]; then echo \"native-check: PASS\"; else echo \"native-check: FAIL\" >&2; fi",
    "exit \"$fail\"",
    "",
  );
  return lines.join("\n");
}

/**
 * The single `compute run` argv tail (after the compute executable): one call,
 * `--need quiet,os=linux,tool=cargo`, optional `--out <stageDir>/**` pull-back, and
 * the script as base64 inside one `bash -c` argv element. Spawned as an argv array,
 * so no local shell (PowerShell included) ever re-parses it.
 */
export function nativeComputeArgs(script: string, opts: Pick<NativeCheckOptions, "buildServer" | "out">): string[] {
  const b64 = Buffer.from(script, "utf8").toString("base64");
  const args = ["run", "--need", NATIVE_CHECK_NEED];
  if (opts.buildServer) args.push("--out", `${serverOutStage(opts.out).stageDir}/**`);
  args.push("bash", "-c", `echo ${b64} | base64 -d | bash`);
  return args;
}

/**
 * Resolves the compute launcher: on Windows the PATH entry is a .cmd shim, which
 * would hand the remote script to cmd.exe's own parsing; node runs compute.mjs with
 * argv as given (same trap as tools/parity/rust-engine.ts). Null: not installed.
 */
export function nativeComputeCommand(root: string = repoRoot(), env: NodeJS.ProcessEnv = process.env): string[] | null {
  void root;
  if (process.platform !== "win32") return ["compute"];
  for (const dir of String(env.PATH ?? env.Path ?? "").split(delimiter).filter(Boolean)) {
    for (const name of ["compute.cmd", "compute"]) {
      const p = join(dir, name);
      if (!existsSync(p)) continue;
      const m = readFileSync(p, "utf8").match(/node\s+"([^"]*compute\.mjs)"/);
      if (m) return ["node", m[1]!.replace(/^\/([a-z])\//i, "$1:/")];
    }
  }
  return null;
}

export async function cmdNativeCheck(args: string[]): Promise<number> {
  const root = repoRoot();
  const available = discoverNativeCrates(root);
  let opts: NativeCheckOptions;
  try {
    opts = parseNativeCheckArgs(args, available);
  } catch (error) {
    console.error(`native-check: ${(error as Error).message}\n${NATIVE_CHECK_USAGE}`);
    return 2;
  }
  if (opts.help) {
    console.log(`${NATIVE_CHECK_USAGE}\n\nBatched cloud Linux cargo test/clippy/build for games/evolved crates in ONE compute run.\nCrates: ${available.map((c) => c.name).join(", ")}`);
    return 0;
  }
  const script = buildNativeCheckScript(opts, available);
  const computeArgs = nativeComputeArgs(script, opts);
  const compute = nativeComputeCommand(root);
  const argv = compute ? [...compute, ...computeArgs] : ["compute", ...computeArgs];
  if (opts.dryRun) {
    if (opts.json) {
      console.log(JSON.stringify({ need: NATIVE_CHECK_NEED, crates: opts.crates, profile: opts.profile, clippy: opts.clippy, buildServer: opts.buildServer, out: opts.buildServer ? opts.out : undefined, argv, script }, null, 1));
    } else {
      console.log(`native-check dry run: exactly one compute call (need ${NATIVE_CHECK_NEED})`);
      console.log(`argv: ${JSON.stringify(argv)}`);
      console.log("--- remote script (sh) ---");
      console.log(script);
    }
    return 0;
  }
  if (!compute) {
    console.error("native-check: compute CLI is not installed on PATH; refusing to run cargo locally");
    return 127;
  }
  console.log(`native-check: ${opts.crates.length} crate(s), profile=${opts.profile}${opts.clippy ? ", clippy" : ""}${opts.buildServer ? `, build-server -> ${opts.out}` : ""} — one compute run (${NATIVE_CHECK_NEED})`);
  const proc = Bun.spawn(argv, { cwd: root, stdout: "inherit", stderr: "inherit", stdin: "inherit" });
  return proc.exited;
}

if (import.meta.main) {
  process.exit(await cmdNativeCheck(process.argv.slice(2)));
}

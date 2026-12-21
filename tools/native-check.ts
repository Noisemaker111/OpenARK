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
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import path from "node:path";
import { delimiter, join } from "node:path";
import { GAME_HOST_NAMES, isLiveGameHost } from "../ark-render/tools/lib/env.ts";
import { SSH_OPTS, sshCommandArgs } from "../ark-render/tools/lib/ssh.ts";

export const NATIVE_CHECK_NEED = "quiet,os=linux,tool=cargo";
export const NATIVE_CHECK_USAGE =
  "Usage: openark native-check [--crates <c1,c2|all>] [--profile <fast|debug|release>] [--clippy] [--build-server|--build <t1,t2,...> [--out <path>]] [--upload <host>:<remote_dir> [--allow-live-host]] [--dry-run] [--json]";
export const DEFAULT_OUT_PATH = "target/native-check/ark-server";
export const DEFAULT_STAGE_DIR = "target/native-check";
export const NATIVE_CHECK_SERVER_BIN = "ark-server";

export type NativeProfile = "fast" | "debug" | "release";

export interface NativeCrate {
  /** Cargo package name (first `name = "..."` in the manifest). */
  name: string;
  /** Repo-relative crate directory, POSIX separators (e.g. `games/evolved/ark-server`). */
  dir: string;
  /** Repo-relative manifest path, POSIX separators. */
  manifest: string;
  /** Which workspace the crate belongs to; `--crates all` covers only `games/evolved`. */
  workspace: "games/evolved" | "ark-render";
}

export interface BuildTargetDef {
  /** Build target name accepted by `--build` (== crate name for every server binary). */
  target: string;
  /** Cargo package built (`-p <pkg>` inside the ark-render workspace). */
  crateName: string;
  /** Repo-relative manifest path, POSIX separators. */
  manifest: string;
  /** Artifact file name produced in the target dir. */
  artifact: string;
  /** Extra cargo args selecting the artifact (`--bin ark-server` / `-p <pkg>`). */
  buildArgs: string[];
  /** Executables get `chmod +x`/`755` locally-on-remote and on upload; cdylibs do not. */
  executable: boolean;
}

/** Every Linux server binary `native-check` can build remotely (Stage 125). */
export const BUILD_TARGETS: Record<string, BuildTargetDef> = {
  "ark-server": {
    target: "ark-server",
    crateName: "ark-server",
    manifest: "games/evolved/ark-server/Cargo.toml",
    artifact: "ark-server",
    buildArgs: ["--bin", "ark-server"],
    executable: true,
  },
  "ark-panel": {
    target: "ark-panel",
    crateName: "ark-panel",
    manifest: "ark-render/crates/panel/Cargo.toml",
    artifact: "ark",
    buildArgs: ["-p", "ark-panel"],
    executable: true,
  },
  livemods: {
    target: "livemods",
    crateName: "livemods",
    manifest: "ark-render/crates/livemods/Cargo.toml",
    artifact: "liblivemods.so",
    buildArgs: ["-p", "livemods"],
    executable: false,
  },
  arkfix: {
    target: "arkfix",
    crateName: "arkfix",
    manifest: "ark-render/crates/arkfix/Cargo.toml",
    artifact: "libarkfix.so",
    buildArgs: ["-p", "arkfix"],
    executable: false,
  },
};
export const BUILDABLE_TARGETS: readonly string[] = ["ark-server", "ark-panel", "livemods", "arkfix"];


export interface UploadTarget {
  host: string;
  remoteDir: string;
}

export interface NativeCheckOptions {
  crates: string[];
  profile: NativeProfile;
  clippy: boolean;
  /** Kept for backwards compatibility: true iff `build` includes `ark-server`. */
  buildServer: boolean;
  /** Build targets requested via `--build`/`--build-server` (empty = no remote build). */
  build: string[];
  /**
   * Local destination (POSIX, repo-relative). Legacy single-`ark-server` builds treat it
   * as the binary file path (default `target/native-check/ark-server`); multi-target or
   * non-server builds treat it as the staging directory holding every artifact.
   */
  out: string;
  upload: UploadTarget | null;
  allowLiveHost: boolean;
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

/** Extra Linux server crates inside the ark-render workspace (`ark-panel`, `livemods`, `arkfix`). */
const EXTRA_SERVER_CRATE_DIRS: readonly string[] = ["panel", "livemods", "arkfix"];

function crateNameFromManifest(manifestAbs: string, fallback: string): string {
  const text = readFileSync(manifestAbs, "utf8");
  return /^name\s*=\s*"([^"]+)"/m.exec(text)?.[1] ?? fallback;
}

/**
 * Every standalone crate workspace under games/evolved/<dir>/Cargo.toml, plus the
 * 3 Linux server crates of the ark-render workspace (`ark-panel`, `livemods`,
 * `arkfix`) when their manifests exist. Sorted by package name. `--crates all`
 * (and the default) still covers only the games/evolved crates; the ark-render
 * server crates are selected explicitly by name.
 */
export function discoverNativeCrates(root: string = repoRoot()): NativeCrate[] {
  const crates: NativeCrate[] = [];
  const base = path.join(root, "games", "evolved");
  let dirs: string[] = [];
  try {
    dirs = readdirSync(base, { withFileTypes: true }).filter((d) => d.isDirectory()).map((d) => d.name);
  } catch {
    dirs = [];
  }
  for (const dir of dirs.sort()) {
    const manifestAbs = path.join(base, dir, "Cargo.toml");
    if (!existsSync(manifestAbs)) continue;
    crates.push({
      name: crateNameFromManifest(manifestAbs, dir),
      dir: `games/evolved/${dir}`,
      manifest: `games/evolved/${dir}/Cargo.toml`,
      workspace: "games/evolved",
    });
  }
  for (const dir of EXTRA_SERVER_CRATE_DIRS) {
    const manifestAbs = path.join(root, "ark-render", "crates", dir, "Cargo.toml");
    if (!existsSync(manifestAbs)) continue;
    crates.push({
      name: crateNameFromManifest(manifestAbs, dir),
      dir: `ark-render/crates/${dir}`,
      manifest: `ark-render/crates/${dir}/Cargo.toml`,
      workspace: "ark-render",
    });
  }
  crates.sort((a, b) => a.name.localeCompare(b.name));
  return crates;
}

/** The games/evolved crates `--crates all` and the default selection cover. */
export function defaultCrateNames(available: readonly NativeCrate[]): string[] {
  return available.filter((c) => c.workspace === "games/evolved").map((c) => c.name);
}

/** True for the live game host (by public name, ssh alias or address), which an upload must refuse by default. */
export function isProtectedUploadHost(host: string): boolean {
  return isLiveGameHost(host);
}

/** Parses/validates `--upload <host>:<absolute_posix_remote_dir>` (format only; guard is separate). */
export function parseUploadTarget(raw: string): UploadTarget {
  const sep = raw.indexOf(":");
  if (sep <= 0) throw new Error(`--upload must be <host>:<remote_dir> (got "${raw}")`);
  const host = raw.slice(0, sep);
  const remoteDir = raw.slice(sep + 1);
  if (!/^(?:[A-Za-z0-9_-]+@)?[A-Za-z0-9][A-Za-z0-9.-]*$/.test(host)) {
    throw new Error(`--upload host is not a safe host name: ${raw}`);
  }
  if (!remoteDir.startsWith("/") || remoteDir.length < 2 || remoteDir.split("/").includes("..")) {
    throw new Error(`--upload remote_dir must be an absolute POSIX path without "..": ${raw}`);
  }
  if (/[\s'"`$\\;&|<>*?~\n]/.test(remoteDir)) {
    throw new Error(`--upload remote_dir contains characters that are not safe in a path: ${raw}`);
  }
  return { host, remoteDir: remoteDir.replace(/\/+$/, "") };
}

/** Raises when `target` is the live game host and `--allow-live-host` was not passed. */
export function assertUploadAllowed(target: UploadTarget, allowLiveHost: boolean): void {
  if (!allowLiveHost && isProtectedUploadHost(target.host)) {
    throw new Error(
      `--upload to the live game host "${target.host}" is refused by default; pass --allow-live-host only when you mean it (its ssh aliases, address and ${GAME_HOST_NAMES.join(", ")} are protected)`,
    );
  }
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

export interface BuildOutput {
  target: string;
  artifact: string;
  /** Repo-relative staged destination (`<stageDir>/<artifact>` in multi mode). */
  dest: string;
  executable: boolean;
}

/**
 * Staging layout for a build list. Legacy single `ark-server` builds keep the
 * historical file-shaped `--out` (`.../ark-server`); everything else treats
 * `--out` as the staging directory every artifact is copied into.
 */
export function buildOutputs(out: string, build: readonly string[]): { stageDir: string; outputs: BuildOutput[] } {
  const defs = build.map((t) => BUILD_TARGETS[t]).filter((d): d is BuildTargetDef => d !== undefined);
  if (build.length === 1 && build[0] === "ark-server") {
    const { stageDir, file } = serverOutStage(out);
    return { stageDir, outputs: [{ target: "ark-server", artifact: "ark-server", dest: file, executable: true }] };
  }
  return {
    stageDir: out,
    outputs: defs.map((d) => ({ target: d.target, artifact: d.artifact, dest: `${out}/${d.artifact}`, executable: d.executable })),
  };
}

export function parseNativeCheckArgs(args: string[], available: readonly NativeCrate[]): NativeCheckOptions {
  const opts: NativeCheckOptions = {
    crates: defaultCrateNames(available),
    profile: "fast",
    clippy: false,
    buildServer: false,
    build: [],
    out: DEFAULT_OUT_PATH,
    upload: null,
    allowLiveHost: false,
    dryRun: false,
    json: false,
    help: false,
  };
  let cratesArg: string | null = null;
  let outArg: string | null = null;
  let buildArg: string | null = null;
  let uploadArg: string | null = null;
  let buildServerFlag = false;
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
    // the flag's older machine-named spelling (any --allow-<name>-box) stays a hidden alias, so scripts written then still work
    else if (arg === "--allow-live-host" || /^--allow-[a-z0-9-]+-box$/.test(arg)) opts.allowLiveHost = true;
    else if (arg === "--build-server") buildServerFlag = true;
    else if (arg === "--build" || arg.startsWith("--build=")) {
      const [v, ni] = takeValue("--build", i, arg);
      i = ni;
      buildArg = v;
    } else if (arg === "--upload" || arg.startsWith("--upload=")) {
      const [v, ni] = takeValue("--upload", i, arg);
      i = ni;
      uploadArg = v;
    }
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
      opts.crates = defaultCrateNames(available);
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
  // Resolve --build / --build-server into one ordered, de-duplicated target list.
  const buildTargets: string[] = [];
  if (buildArg !== null) {
    const wanted = buildArg.split(",").map((s) => s.trim()).filter(Boolean);
    if (!wanted.length) throw new Error("--build needs at least one target (ark-server,ark-panel,livemods,arkfix)");
    const unknown = wanted.filter((w) => !BUILDABLE_TARGETS.includes(w));
    if (unknown.length) {
      throw new Error(`unknown build target(s): ${[...new Set(unknown)].join(", ")} (buildable: ${BUILDABLE_TARGETS.join(", ")})`);
    }
    for (const w of wanted) if (!buildTargets.includes(w)) buildTargets.push(w);
  }
  if (buildServerFlag && !buildTargets.includes("ark-server")) buildTargets.unshift("ark-server");
  if (outArg !== null) {
    opts.out = validateOutPath(outArg);
    if (!buildTargets.length) buildTargets.push("ark-server"); // --out only makes sense pulling a built binary back
  } else if (buildTargets.length && !(buildTargets.length === 1 && buildTargets[0] === "ark-server")) {
    opts.out = DEFAULT_STAGE_DIR; // multi/non-server builds stage into a directory, not the legacy file path
  }
  opts.build = buildTargets;
  opts.buildServer = buildTargets.includes("ark-server");
  if (uploadArg !== null) {
    opts.upload = parseUploadTarget(uploadArg);
    assertUploadAllowed(opts.upload, opts.allowLiveHost);
    if (!opts.build.length) {
      throw new Error("--upload needs a staged artifact: pass --build <targets> (or --build-server/--out) too");
    }
  } else if (opts.allowLiveHost) {
    throw new Error("--allow-live-host only makes sense together with --upload");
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
  const buildList = opts.build.length ? opts.build : opts.buildServer ? [NATIVE_CHECK_SERVER_BIN] : [];
  if (buildList.length) {
    const { stageDir, outputs } = buildOutputs(opts.out, buildList);
    const pDirs = [...new Set([profileDir(opts.profile), "fast", "release", "debug"])];
    for (const output of outputs) {
      const def = BUILD_TARGETS[output.target]!;
      const crate = byName.get(def.crateName);
      if (!crate) throw new Error(`${def.crateName} crate not discovered; cannot build ${def.target}`);
      const extra = def.buildArgs.join(" ");
      const cands: string[] = [];
      for (const d of pDirs) {
        cands.push(`"$TD/${d}/${def.artifact}"`);
        if (def.target === "ark-server") cands.push(`"$PWD/games/evolved/ark-server/target/${d}/${def.artifact}"`);
        else {
          cands.push(`"$PWD/ark-render/target/${d}/${def.artifact}"`);
          cands.push(`"$PWD/${crate.dir}/target/${d}/${def.artifact}"`);
        }
      }
      lines.push(
        `echo "== native-check build ${def.target} (profile=${opts.profile}) =="`,
        "start=$(date +%s)",
        `cargo build --manifest-path ${shQuote(def.manifest)}${pSuffix} ${extra}`,
        "rc=$?",
        "end=$(date +%s)",
        "if [ \"$rc\" -eq 0 ]; then status=pass; else status=fail; fail=1; fi",
        `echo "NATIVE_CHECK_RESULT crate=${def.target} kind=build status=$status seconds=$((end - start))"`,
        "if [ \"$rc\" -eq 0 ]; then",
        "  TD=${CARGO_TARGET_DIR:-target}",
        "  BIN=''",
        `  for cand in ${cands.join(" ")}; do`,
        "    if [ -z \"$BIN\" ] && [ -f \"$cand\" ]; then BIN=\"$cand\"; fi",
        "  done",
        "  if [ -z \"$BIN\" ]; then",
        `    echo "native-check: built ${def.artifact} artifact not found under $TD" >&2`,
        "    fail=1",
        "  else",
        `    mkdir -p "$PWD/${stageDir}"`,
        `    cp "$BIN" "$PWD/${output.dest}"`,
      );
      if (def.executable) lines.push(`    chmod 755 "$PWD/${output.dest}"`);
      lines.push("  fi", "fi");
    }
    // One checksum manifest in the stage dir, covering exactly the built artifacts.
    const sumsFiles = outputs.map((o) => o.artifact).join(" ");
    lines.push(
      `if [ -d "$PWD/${stageDir}" ]; then`,
      `  : > "$PWD/${stageDir}/sha256sums.txt"`,
      `  for f in ${sumsFiles}; do`,
      `    if [ -f "$PWD/${stageDir}/$f" ]; then (cd "$PWD/${stageDir}" && sha256sum "$f") >> "$PWD/${stageDir}/sha256sums.txt"; fi`,
      "  done",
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
export function nativeComputeArgs(script: string, opts: Pick<NativeCheckOptions, "buildServer" | "build" | "out">): string[] {
  const b64 = Buffer.from(script, "utf8").toString("base64");
  const args = ["run", "--need", NATIVE_CHECK_NEED];
  const buildList = opts.build?.length ? opts.build : opts.buildServer ? [NATIVE_CHECK_SERVER_BIN] : [];
  if (buildList.length) args.push("--out", `${buildOutputs(opts.out, buildList).stageDir}/**`);
  args.push("bash", "-c", `echo ${b64} | base64 -d | bash`);
  return args;
}

// ---------------------------------------------------------------------------
// Atomic SHA-256-verified upload (`--upload <host>:<remote_dir>`)
// ---------------------------------------------------------------------------

export interface UploadFile {
  /** Local staged file to stream. */
  localPath: string;
  /** Bare file name placed under the remote dir. */
  name: string;
  /** Expected lowercase SHA-256 of the local bytes. */
  sha256: string;
  executable: boolean;
}

export interface UploadRunResult {
  status: number | null;
  stdout: string;
  stderr: string;
}

/** Injectable remote runner: runs `remoteCmd` on `host`, optionally streaming `input` to its stdin. */
export type UploadRunner = (host: string, remoteCmd: string, input?: Buffer) => Promise<UploadRunResult> | UploadRunResult;

/** Default runner: plain `ssh` with the repo SSH_OPTS and base64-safe command transport. */
export const sshUploadRunner: UploadRunner = (host, remoteCmd, input) => {
  const r = spawnSync("ssh", [...SSH_OPTS, host, ...sshCommandArgs(remoteCmd)], {
    input,
    encoding: "utf8",
    stdio: ["pipe", "pipe", "pipe"],
    maxBuffer: 64 * 1024 * 1024,
  });
  return { status: r.status, stdout: String(r.stdout ?? ""), stderr: String(r.stderr ?? "") };
};

function checkUploadResult(what: string, r: UploadRunResult): void {
  if (r.status !== 0) {
    throw new Error(`upload: ${what} failed (ssh exit ${r.status ?? "null"}): ${(r.stderr || r.stdout).trim()}`);
  }
}

/**
 * Streams every file to `<remoteDir>/<name>` atomically (`<name>.tmp.$$` then
 * `mv -f` in the same remote shell), `chmod +x` on executables, and verifies the
 * remote `sha256sum` against the local SHA-256 for every file. Throws on the
 * first failed step or checksum mismatch (never leaves a half-moved file: the
 * move is the atomic commit point, after the bytes are fully received).
 */
export async function uploadArtifacts(
  host: string,
  remoteDir: string,
  files: readonly UploadFile[],
  runner: UploadRunner = sshUploadRunner,
): Promise<void> {
  checkUploadResult(`mkdir -p ${remoteDir}`, await runner(host, `mkdir -p ${shQuote(remoteDir)}`));
  for (const file of files) {
    const data = readFileSync(file.localPath);
    const tmp = `${shQuote(`${remoteDir}/${file.name}.tmp.`)}$$`;
    const dest = shQuote(`${remoteDir}/${file.name}`);
    let cmd = `cat > ${tmp} && mv -f ${tmp} ${dest}`;
    if (file.executable) cmd += ` && chmod +x ${dest}`;
    checkUploadResult(`upload ${file.name}`, await runner(host, cmd, data));
    const verify = await runner(host, `sha256sum ${dest}`);
    checkUploadResult(`sha256sum ${file.name}`, verify);
    const remoteSha = verify.stdout.trim().split(/\s+/)[0]?.toLowerCase() ?? "";
    if (remoteSha !== file.sha256.toLowerCase()) {
      throw new Error(`upload: SHA-256 mismatch for ${file.name}: local ${file.sha256.toLowerCase()} != remote ${remoteSha || "(empty)"}`);
    }
  }
}

export function sha256Hex(data: Buffer): string {
  return createHash("sha256").update(data).digest("hex");
}

/** Local upload inputs for the staged build outputs (reads + hashes each staged file). */
export function collectUploadFiles(root: string, outputs: readonly BuildOutput[]): UploadFile[] {
  return outputs.map((o) => {
    const localPath = join(root, ...o.dest.split("/"));
    return { localPath, name: o.artifact, sha256: sha256Hex(readFileSync(localPath)), executable: o.executable };
  });
}

/** One-line dry-run upload plan (no remote calls): target, files, and the guarantees. */
export function uploadPlanLine(upload: UploadTarget, build: readonly string[]): string {
  const names = build.map((t) => BUILD_TARGETS[t]?.artifact ?? t).join(", ");
  return `native-check upload plan: ${upload.host}:${upload.remoteDir} <- ${names} (atomic <name>.tmp.$$ -> mv -f, chmod +x executables, SHA-256 verified)`;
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
    console.log(`${NATIVE_CHECK_USAGE}\n\nBatched cloud Linux cargo test/clippy/build in ONE compute run.\n--crates all (default) covers games/evolved crates only; ark-panel/livemods/arkfix are selected explicitly.\nCrates: ${available.map((c) => c.name).join(", ")}\nBuild targets: ${BUILDABLE_TARGETS.join(", ")}`);
    return 0;
  }
  const script = buildNativeCheckScript(opts, available);
  const computeArgs = nativeComputeArgs(script, opts);
  const compute = nativeComputeCommand(root);
  const argv = compute ? [...compute, ...computeArgs] : ["compute", ...computeArgs];
  if (opts.dryRun) {
    if (opts.json) {
      console.log(JSON.stringify({ need: NATIVE_CHECK_NEED, crates: opts.crates, profile: opts.profile, clippy: opts.clippy, buildServer: opts.buildServer, build: opts.build, out: opts.build.length ? opts.out : undefined, upload: opts.upload, argv, script }, null, 1));
    } else {
      console.log(`native-check dry run: exactly one compute call (need ${NATIVE_CHECK_NEED})`);
      console.log(`argv: ${JSON.stringify(argv)}`);
      console.log("--- remote script (sh) ---");
      console.log(script);
      if (opts.upload) console.log(uploadPlanLine(opts.upload, opts.build));
    }
    return 0;
  }
  if (!compute) {
    console.error("native-check: compute CLI is not installed on PATH; refusing to run cargo locally");
    return 127;
  }
  console.log(`native-check: ${opts.crates.length} crate(s), profile=${opts.profile}${opts.clippy ? ", clippy" : ""}${opts.build.length ? `, build ${opts.build.join(",")} -> ${opts.out}` : ""} — one compute run (${NATIVE_CHECK_NEED})`);
  const proc = Bun.spawn(argv, { cwd: root, stdout: "inherit", stderr: "inherit", stdin: "inherit" });
  const exited = await proc.exited;
  if (exited !== 0 || !opts.upload) return exited;
  try {
    const { outputs } = buildOutputs(opts.out, opts.build);
    const files = collectUploadFiles(root, outputs);
    console.log(`native-check: uploading ${files.length} artifact(s) to ${opts.upload.host}:${opts.upload.remoteDir} (SHA-256 verified)`);
    await uploadArtifacts(opts.upload.host, opts.upload.remoteDir, files);
    console.log("native-check: upload verified");
    return 0;
  } catch (error) {
    console.error(`native-check: ${(error as Error).message}`);
    return 1;
  }
}

if (import.meta.main) {
  process.exit(await cmdNativeCheck(process.argv.slice(2)));
}

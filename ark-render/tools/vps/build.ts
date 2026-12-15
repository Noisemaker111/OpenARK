// Delta-sync source pack, remote VPS Cargo build/check/test/sh/sync/pull/prune runner, and worktree workspace lifecycle.
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { gzipSync } from "node:zlib";
import { mainCheckout, WINDOWS_ONLY_TESTS } from "../lib/env.ts";
import { BUN_DELTA_UNPACK, packDeltaFiles, REPO, shQuote, sshRun, TARGET_DIR } from "../lib/ssh.ts";
import { computeCargoBuild, prebuiltOnBox, type OffBoxBuilder } from "./offbox.ts";
import { runArkServerBuild, type RunArkServerBuildDeps } from "./rust-engine.ts";
import {
  collectTransitiveDeps,
  crateArtifacts,
  CrateMeta,
  discoverWorkspace,
  isWindowsOnlyCrate,
  LINUX_DEPLOY_PACKAGES,
  pathsForCrate,
  testBinPackageMap,
} from "./workspace.ts";
import { diskGuardPrelude, pruneWorkspacesScript } from "./disk.ts";
import { workspaceManifestScript, WORKSPACE_TOML } from "./manifest.ts";

export { workspaceManifestScript, WORKSPACE_TOML };

export {
  collectTransitiveDeps,
  crateArtifacts,
  discoverWorkspace,
  isWindowsOnlyCrate,
  LINUX_DEPLOY_PACKAGES,
  parseCrateToml,
  parseWorkspaceMembers,
  pathsForCrate,
  testBinPackageMap,
} from "./workspace.ts";
export type { CrateMeta, WorkspaceGraph } from "./workspace.ts";

export interface TargetSpec {
  packages: string[];
  members: string[];
  paths: string[];
  artifacts: Array<{ pkg: string; file: string }>;
  framePointers: boolean;
  /** Cross-compile for this target (the client DLL: Windows, linked by rust-lld against xwin's MSVC libs). */
  triple?: string;
  env?: string;
  /** Extra Cargo CLI arguments applied ONLY to `cargo build --release` when `--release`/`--shrink` is explicitly passed. */
  buildCargoArgs?: string[];
  /** Maps Cargo test binary stems (e.g. `d3d11`, `ark_payload`, `ark`) back to their package name. */
  testBins?: Record<string, string>;
  /** Standalone crate with its own `[workspace]` + `Cargo.lock` (e.g. `crates/ark-texwire/Cargo.toml`): tested via `--manifest-path`. */
  manifestPath?: string;
}

/** Remote target dir shared by every standalone crate so their registry deps compile once. */
export const STANDALONE_TARGET_DIR = "target-standalone";

/** Bash that runs `cargo test` for one standalone crate in the synced workspace `$WS`. */
export function standaloneTestCommand(spec: Pick<TargetSpec, "manifestPath">, profile: "fast" | "release", cargoTestExtra: string[] = []): string {
  if (!spec.manifestPath) throw new Error("standaloneTestCommand needs a standalone spec");
  // Standalone manifests define no `fast` profile: dev (lld-linked) for the inner loop, --release on request.
  const env = cargoEnv({ framePointers: true }, profile);
  const releaseFlag = profile === "release" ? " --release" : "";
  const extraDash = cargoTestExtra.length ? " -- " + cargoTestExtra.map(shQuote).join(" ") : "";
  return `CARGO_TARGET_DIR="$WS/${STANDALONE_TARGET_DIR}" ${env} nice -n 5 cargo test --manifest-path ${shQuote(spec.manifestPath)}${releaseFlag} --no-fail-fast${extraDash} 2>&1`;
}

/**
 * Release-only Cargo overrides for Windows client DLLs (applied ONLY with `--release` / `--shrink`, e.g. `ship` & `publish-client-dll`).
 * Measured on 12-vCPU EPYC VPS with `kache`: `cgu=16, lto=false` compiles a real `ark-render` edit in 13.18 s (0.42 s kache hit)
 * at 2,122.0 KB raw / 886.4 KB gzip (+6.2% over the 834.7 KB `cgu=1` baseline — faster and 1.5 KB smaller gzip than `cgu=16, lto="thin"`).
 */
export const DLL_RELEASE_CARGO_ARGS = [
  "--config",
  'profile.release.opt-level="s"',
  "--config",
  "profile.release.lto=false",
  "--config",
  'profile.release.strip="symbols"',
  "--config",
  "profile.release.codegen-units=16",
  "--config",
  'profile.release.panic="abort"',
  "--config",
  "profile.release.debug=false",
];

/** MSVC import libraries on the VPS, from `xwin splat` (see docs/benchmark.md, "Off the PC"). */
const XWIN = "/srv/ark/xwin";
const BASE_SYNC_PATHS = ["Cargo.lock", ".cargo/config.toml"];

/** Delta-packs a VPS workspace payload from exactly the given files. */
export function packWorkspaceFiles(files: string[], repoDir: string = REPO): { buf: Buffer; rawBytes: number; wireBytes: number; files: string[] } {
  return { ...packDeltaFiles(repoDir, files), files };
}

function buildWindowsRustflags(workspace: string): string {
  return `-Lnative=${XWIN}/crt/lib/x86_64 -Lnative=${XWIN}/sdk/lib/um/x86_64 -Lnative=${XWIN}/sdk/lib/ucrt/x86_64 --remap-path-prefix=${workspace}=/arkws`;
}

/** Resolves extra Cargo build flags: LTO/size-shrink runs ONLY when `--release`/`--shrink` is explicitly requested. */
export function resolveBuildCargoArgs(
  spec: Pick<TargetSpec, "buildCargoArgs">,
  opts: { profile: "fast" | "release"; shrink: boolean },
): string[] {
  if (opts.profile === "release" && opts.shrink && spec.buildCargoArgs?.length) {
    return [...spec.buildCargoArgs];
  }
  return [];
}

/** All non-Windows workspace members discovered from `Cargo.toml`, so switching Linux targets never rewrites the remote manifest. */
export function linuxMembers(repoDir = REPO): string[] {
  const graph = discoverWorkspace(repoDir);
  return graph.members.filter((m) => !isWindowsOnlyCrate(graph, m)).map((m) => m.dir);
}

/** All members in the Windows DLL workspace (`ark-loader`, `ark-render`, and their transitive local deps). */
export function dllMembers(repoDir = REPO): string[] {
  const graph = discoverWorkspace(repoDir);
  const roots = ["ark-loader", "ark-render"]
    .map((n) => graph.byName.get(n)?.dir)
    .filter((d): d is string => Boolean(d));
  return collectTransitiveDeps(graph, roots).map((m) => m.dir);
}

function buildSpecFromRoots(
  graph: ReturnType<typeof discoverWorkspace>,
  rootMetas: CrateMeta[],
  opts?: { forceWindows?: boolean; enableDllShrink?: boolean },
): TargetSpec {
  const closure = collectTransitiveDeps(
    graph,
    rootMetas.map((m) => m.dir),
  );
  const isWin = opts?.forceWindows ?? rootMetas.some((m) => isWindowsOnlyCrate(graph, m));
  const packages = [...new Set(rootMetas.map((m) => m.pkg))];
  const members = closure.map((m) => m.dir);
  const paths = [...new Set([...BASE_SYNC_PATHS, ...closure.flatMap(pathsForCrate)])];
  const artifacts = rootMetas.flatMap((m) => crateArtifacts(m, isWin));
  const shrinkable =
    opts?.enableDllShrink ??
    (isWin && rootMetas.some((m) => m.pkg === "ark-loader" || m.pkg === "ark-render"));

  return {
    packages,
    members,
    paths,
    artifacts,
    framePointers: !isWin,
    triple: isWin ? "x86_64-pc-windows-msvc" : undefined,
    buildCargoArgs: shrinkable ? DLL_RELEASE_CARGO_ARGS : undefined,
    testBins: testBinPackageMap(closure),
  };
}

/**
 * Auto-derives a `TargetSpec` from root `Cargo.toml` and each crate's `Cargo.toml`
 * (including all transitive local `path = "..."` deps).
 * Shorthand aliases `dll`, `panel`, and `all` remain 100% compatible.
 */
export function targetSpec(name: string, repoDir = REPO): TargetSpec {
  const graph = discoverWorkspace(repoDir);

  if (name === "ark-payload") {
    const found = graph.byName.get("ark-render");
    if (!found) {
      throw new Error(`Target 'ark-payload' requires crates/ark-render in ${repoDir}`);
    }
    return buildSpecFromRoots(graph, [found], { forceWindows: true, enableDllShrink: true });
  }

  if (name === "dll") {
    const roots = ["ark-loader", "ark-render"]
      .map((n) => graph.byName.get(n))
      .filter((m): m is CrateMeta => Boolean(m));
    if (roots.length === 0) {
      throw new Error(`Target 'dll' requires crates/ark-loader or crates/ark-render in ${repoDir}`);
    }
    return buildSpecFromRoots(graph, roots, { forceWindows: true, enableDllShrink: true });
  }

  if (name === "all") {
    const roots = LINUX_DEPLOY_PACKAGES.map((n) => graph.byName.get(n)).filter((m): m is CrateMeta => Boolean(m));
    if (roots.length === 0) {
      throw new Error(`Target 'all' found no Linux deploy crates in ${repoDir}`);
    }
    return buildSpecFromRoots(graph, roots, { forceWindows: false, enableDllShrink: false });
  }

  const found = graph.byName.get(name);
  if (found?.standalone) {
    return {
      packages: [found.pkg],
      members: [],
      paths: [...new Set([...BASE_SYNC_PATHS, ...pathsForCrate(found)])],
      artifacts: crateArtifacts(found, false),
      framePointers: true,
      testBins: testBinPackageMap([found]),
      manifestPath: `${found.dir}/Cargo.toml`,
    };
  }
  if (found) {
    return buildSpecFromRoots(graph, [found]);
  }

  const known = [
    ...new Set([...graph.members.map((m) => m.pkg), ...graph.standalone.map((m) => m.pkg), "ark-payload", "dll", "all"]),
  ].sort();
  throw new Error(`Unknown build target '${name}'. Discovered workspace targets: ${known.join(", ")}`);
}

/** Combines one or more `vps build` targets into a single Cargo invocation. */
export function combineTargetSpecs(names: string[], repoDir = REPO): TargetSpec {
  if (names.length === 0) return targetSpec("livemods", repoDir);
  if (names.length === 1) return targetSpec(names[0]!, repoDir);
  const specs = names.map((n) => targetSpec(n, repoDir));
  const triples = new Set(specs.map((s) => s.triple ?? ""));
  if (triples.size > 1) throw new Error(`Cannot mix Windows and Linux build targets: ${names.join(", ")}`);
  if (specs.some((s) => s.manifestPath)) {
    throw new Error(`Cannot combine standalone crate with other targets: ${names.join(", ")}`);
  }
  const seenArt = new Set<string>();
  const artifacts: Array<{ pkg: string; file: string }> = [];
  for (const s of specs) {
    for (const a of s.artifacts) {
      const k = `${a.pkg}:${a.file}`;
      if (!seenArt.has(k)) {
        seenArt.add(k);
        artifacts.push(a);
      }
    }
  }
  const testBins: Record<string, string> = {};
  for (const s of specs) Object.assign(testBins, s.testBins);
  return {
    packages: [...new Set(specs.flatMap((s) => s.packages))],
    members: [...new Set(specs.flatMap((s) => s.members))],
    paths: [...new Set(specs.flatMap((s) => s.paths))],
    artifacts,
    framePointers: specs.some((s) => s.framePointers),
    triple: specs[0]!.triple,
    env: specs.find((s) => s.env)?.env,
    buildCargoArgs: specs.find((s) => s.buildCargoArgs)?.buildCargoArgs,
    testBins,
  };
}

/** Files a remote workspace build sends: the target's own paths plus every workspace member. The
 *  manifest lists every member, so a member not sent kept a stale Cargo.toml on the box (Dec 14:
 *  `vps test arkfix` failed on livemods' and panel's pre-helpers `../ark-contracts` paths), and the
 *  standalone crates members depend on by path (Dec 14: `vps test livemods panel` failed to load
 *  arkfix's `crates/ark-net-fast`, which the workspace excludes). */
export function workspaceFiles(paths: Iterable<string>, members: Iterable<string>, repoDir = REPO): string[] {
  const out: string[] = [];
  for (const p of workspaceRoots(paths, members, repoDir)) collectFiles(p, out, repoDir);
  return [...new Set(out)];
}

/**
 * The files and dirs (relative to ark-render) workspaceFiles collects from. The box keeps `../` crates
 * in a shared `/srv/ark/helpers`, so members' `../` deps are left out unless `allDeps` (a fresh copy,
 * as compute builds, has nothing shared: ark-stream's ../helpers/steam-content was missing, Dec 14).
 */
export function workspaceRoots(paths: Iterable<string>, members: Iterable<string>, repoDir = REPO, allDeps = false): string[] {
  const memberDirs = [...members];
  const withDeps = collectTransitiveDeps(discoverWorkspace(repoDir), memberDirs).map((m) => m.dir);
  return [...new Set([...paths, ...[...memberDirs, ...withDeps].filter((m) => allDeps || !m.startsWith("../"))])];
}

export function collectFiles(relPath: string, out: string[], repoDir = REPO) {
  const full = join(repoDir, relPath);
  if (!existsSync(full)) return;
  const st = statSync(full);
  if (st.isFile()) {
    out.push(relPath.replace(/\\/g, "/"));
    return;
  }
  if (!st.isDirectory()) return;
  for (const entry of readdirSync(full, { withFileTypes: true })) {
    if (entry.name === "target" || entry.name === "node_modules" || entry.name === ".git") continue;
    collectFiles(join(relPath, entry.name), out, repoDir);
  }
}

// ---------------------------------------------------------------------------
// Remote workspaces: one per checkout, synced by content hash, pruned when idle.
// ---------------------------------------------------------------------------

export const MAIN_WORKSPACE = "/srv/ark/dev-build";
export const WORKTREE_PREFIX = "/srv/ark/dev-build-wt-";
export const WORKSPACE_IDLE_HOURS = 4;

function normPath(p: string): string {
  return p.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
}

/**
 * The VPS workspace for a checkout: the main checkout builds in `/srv/ark/dev-build`
 * (`-dll` for the client DLL), any other worktree in `/srv/ark/dev-build-wt-<hash>` keyed
 * by its path, so parallel threads never overwrite each other's sources or artifacts.
 */
export function devWorkspace(repo: string, mainRepo: string, flavor: "" | "dll" = ""): string {
  const suffix = flavor ? `-${flavor}` : "";
  if (normPath(repo) === normPath(mainRepo)) return `${MAIN_WORKSPACE}${suffix}`;
  const h = createHash("sha256").update(normPath(repo)).digest("hex").slice(0, 8);
  return `${WORKTREE_PREFIX}${h}${suffix}`;
}

export function defaultWorkspace(flavor: "" | "dll" = ""): string {
  return devWorkspace(REPO, mainCheckout(REPO), flavor);
}

/**
 * Bash that enters `workspace`, runs the disk guard (build lock + LRU/idle/floor pruning,
 * see disk.ts), unpacks the delta payload from stdin and writes the manifest only when it
 * changed. Leaves `$t_sync` (ms) set.
 *
 * No target/ seeding: measured Dec 13 2026, `cp -a` of the main target cost 4.5 GB and
 * 4.8 s per worktree, while an empty-start build restored registry crates from the shared
 * kache store in 9.7 s into a 128 MB target/ (arkfix). Parallel worktrees keep their own
 * workspace + lock, so builds stay parallel; the guard bounds total disk instead.
 */
export function syncPrelude(workspace: string, members: string[], label: string): string {
  return `set -euo pipefail
WS=${shQuote(workspace)}
t_sync0=$(date +%s%3N)
${diskGuardPrelude(label, { idleMinutes: WORKSPACE_IDLE_HOURS * 60 })}mkdir -p "$WS"
cd "$WS"
touch .last-used
bun -e ${shQuote(BUN_DELTA_UNPACK)} -- workspace "$WS" ${shQuote(label)}
${workspaceManifestScript(members)}t_sync=$(( $(date +%s%3N) - t_sync0 ))
`;
}

/**
 * Builds the remote Cargo environment prefix with `CARGO_INCREMENTAL=0`, `SCCACHE_BASEDIRS`,
 * and `--remap-path-prefix=<ws>=/arkws` so every worktree shares VPS `sccache` hits.
 */
export function cargoEnv(
  spec: Pick<TargetSpec, "triple" | "framePointers" | "env">,
  profile: "fast" | "release",
  workspace = "$WS",
): string {
  const sccacheEnv = `CARGO_INCREMENTAL=0 SCCACHE_BASEDIRS="${workspace}"`;
  if (spec.env) {
    return `${sccacheEnv} ${spec.env}`;
  }
  if (spec.triple) {
    return [
      sccacheEnv,
      "ARK_DIR=/srv/ark/winclient/game",
      "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=rust-lld",
      `CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS="${buildWindowsRustflags(workspace)}"`,
      `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="--remap-path-prefix=${workspace}=/arkws"`,
    ].join(" ");
  }
  const useLld = profile === "fast";
  const lld = useLld ? "-C link-arg=-B$LLD_DIR -C link-arg=-fuse-ld=lld" : "";
  const lldDir = useLld ? 'LLD_DIR="$(rustc --print sysroot)/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld"; ' : "";
  const flags = [
    spec.framePointers ? "-C force-frame-pointers=yes" : "",
    lld,
    `--remap-path-prefix=${workspace}=/arkws`,
  ]
    .filter(Boolean)
    .join(" ");
  return `${lldDir}${sccacheEnv} RUSTFLAGS="${flags}"`;
}

/** Bash setup that locates `wine64`/`wine`, prepares a shared cached Wine test prefix (avoiding 45 s per-run wineboot), and exports Cargo's Windows test runner. */
export function buildWineTestRunnerSnippet(): string {
  return [
    'WINE_BIN="$(command -v wine64 || true)"',
    '[ -n "$WINE_BIN" ] || { [ -x /srv/ark/winclient/wine/bin/wine ] && WINE_BIN=/srv/ark/winclient/wine/bin/wine; }',
    '[ -n "$WINE_BIN" ] || WINE_BIN="$(command -v wine || true)"',
    'if [ -z "$WINE_BIN" ]; then echo "[vps] ERROR: neither wine64 nor wine found on VPS" >&2; exit 127; fi',
    'WINE_TEST_PREFIX="${ARK_WINE_TEST_PREFIX:-/srv/ark/.cache/wine-test-prefix}"',
    'mkdir -p "$(dirname "$WINE_TEST_PREFIX")"',
    'if [ ! -f "$WINE_TEST_PREFIX/.init-ok" ]; then',
    '  flock "$WINE_TEST_PREFIX.lock" bash -c \'set -e; [ -f "$1/.init-ok" ] && exit 0; mkdir -p "$1"; WINEDEBUG=-all WINEPREFIX="$1" WINEDLLOVERRIDES=mscoree,mshtml= "$2" cmd /c exit 0 >/dev/null 2>&1 || true; touch "$1/.init-ok"\' _ "$WINE_TEST_PREFIX" "$WINE_BIN"',
    "fi",
    'export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER="env WINEDEBUG=-all WINEPREFIX=$WINE_TEST_PREFIX WINEDLLOVERRIDES=mscoree,mshtml= $WINE_BIN"',
  ].join("\n");
}

function formatExtraExports(extraEnv?: Record<string, string>): string {
  if (!extraEnv || Object.keys(extraEnv).length === 0) return "";
  return (
    Object.entries(extraEnv)
      .map(([k, v]) => `export ${k}=${shQuote(v)}`)
      .join("\n") + "\n"
  );
}

/** Computes the deterministic VPS path of a target's primary built artifact. */
export function remoteArtifactPath(
  target: string,
  opts?: { profile?: "fast" | "release"; workspace?: string; repoDir?: string },
): string {
  const spec = targetSpec(target, opts?.repoDir ?? REPO);
  const profile = opts?.profile ?? (spec.triple ? "release" : "fast");
  const ws = opts?.workspace || defaultWorkspace(spec.triple ? "dll" : "");
  const profileDir = (spec.triple ? `${spec.triple}/` : "") + (profile === "release" ? "release" : "fast");
  const file = spec.artifacts[0]?.file ?? "ark_payload.dll";
  return `${ws}/target/${profileDir}/${file}`;
}

/**
 * Runs `vps.ts build` in-process and returns its exit code (0 on success). The last line says
 * `build ok` or `build FAILED (exit N)`: workers read builds through `| tail`, and a summary line
 * that looked the same either way read as success (Dec 13). `run` is the ssh runner (tests fake it).
 */
export async function runBuild(
  args: string[],
  extraEnv?: Record<string, string>,
  run: typeof sshRun = sshRun,
  offbox: OffBoxBuilder = computeCargoBuild,
  arkServerDeps?: RunArkServerBuildDeps,
): Promise<number> {
  const targets: string[] = [];
  let profile: "fast" | "release" | "" = "";
  let shrink = false;
  let payloadOnly = false;
  let noDownload = false;
  let workspace = "";
  let installTo = "";
  let testmap = "";
  let runTests = false;
  let dryRun = false;

  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (a === "--fast") {
      profile = "fast";
      shrink = false;
    } else if (a === "--release" || a === "--shrink") {
      profile = "release";
      shrink = true;
    } else if (a === "--payload-only") payloadOnly = true;
    else if (a === "--no-download") noDownload = true;
    else if (a === "--test") runTests = true;
    else if (a === "--dry-run") dryRun = true;
    else if (a === "--workspace" && i + 1 < args.length) workspace = args[++i]!;
    else if (a === "--install-to" && i + 1 < args.length) installTo = args[++i]!;
    else if (a === "--testmap" && i + 1 < args.length) testmap = args[++i]!;
    else if (!a.startsWith("-")) targets.push(a);
    else {
      console.error(`Unknown option: ${a}`);
      return 1;
    }
  }

  if (targets.length === 0) targets.push("livemods");
  if (payloadOnly && targets.length === 1 && targets[0] === "dll") targets[0] = "ark-payload";

  // `ark-server` is a standalone crate outside the ark-render workspace: build it off-box on
  // cloud compute (rust-engine.ts), never in the workspace above and never with cargo here.
  if (targets.includes("ark-server")) {
    if (targets.length > 1) {
      console.error(`'ark-server' builds on its own (off-box); do not combine it with: ${targets.filter((t) => t !== "ark-server").join(", ")}`);
      return 1;
    }
    if (extraEnv) {
      console.error("'ark-server' build does not take extra env");
      return 1;
    }
    return runArkServerBuild(args, arkServerDeps);
  }
  if (dryRun) {
    console.error("--dry-run is supported by 'build ark-server' (and 'live'); for other build targets drop it");
    return 1;
  }

  const target = targets.join(",");

  const tStart = performance.now();
  let spec: TargetSpec;
  try {
    spec = combineTargetSpecs(targets);
  } catch (e) {
    console.error(String(e instanceof Error ? e.message : e));
    return 1;
  }
  if (spec.manifestPath) {
    console.error(`'${target}' is a standalone crate (${spec.manifestPath}); only 'vps.ts test ${target}' supports it`);
    return 1;
  }

  // Client DLLs default to fast release (parallel CGUs, no LTO -> ~18-22s); pass --release/--shrink for size-shrunk LTO builds.
  profile ||= spec.triple ? "release" : "fast";
  workspace ||= defaultWorkspace(spec.triple ? "dll" : "");
  const wsMembers = spec.triple ? [...new Set([...dllMembers(), ...spec.members])] : [...new Set([...linuxMembers(), ...spec.members])];

  // Linux crates of the ark-render workspace compile on compute; the box only receives the files (offbox.ts).
  const offBoxOk = !spec.triple && !spec.manifestPath && !runTests && !extraEnv && spec.members.length > 0 && spec.artifacts.length > 0;
  const off = offBoxOk
    ? await offbox({
        packages: spec.packages,
        profile,
        artifacts: spec.artifacts.map((a) => a.file),
        env: cargoEnv(spec, profile),
        roots: workspaceRoots(spec.paths, wsMembers, REPO, true),
        members: wsMembers,
      })
    : null;
  let files: string[];
  let buf: Buffer;
  let rawBytes: number;
  let wireBytes: number;
  try {
    files = off ? off.files : workspaceFiles(spec.paths, wsMembers);
    ({ buf, rawBytes, wireBytes } = off ? packDeltaFiles(off.root, off.files) : packWorkspaceFiles(files));
  } finally {
    if (off) rmSync(off.root, { recursive: true, force: true });
  }
  const tPack = performance.now();

  const pkgFlags = spec.packages.map((p) => `-p ${shQuote(p)}`).join(" ");
  const profileDir = (spec.triple ? `${spec.triple}/` : "") + (profile === "release" ? "release" : "fast");
  const profileFlag = (profile === "release" ? "--release" : "--profile fast") + (spec.triple ? ` --target ${spec.triple}` : "");
  const extraCargoArgs = resolveBuildCargoArgs(spec, { profile, shrink });
  const buildExtraFlags = extraCargoArgs.length ? " " + extraCargoArgs.map((a) => shQuote(a)).join(" ") : "";
  const env = cargoEnv(spec, profile);

  const installPairs: Array<{ file: string; dst: string }> = [];
  if (installTo) {
    if (spec.artifacts.length > 1) {
      console.error(`REFUSED: --install-to takes one artifact, but '${target}' produces ${spec.artifacts.length} (${spec.artifacts.map((a) => a.file).join(", ")})`);
      return 1;
    }
    if (spec.artifacts.length === 1) installPairs.push({ file: spec.artifacts[0]!.file, dst: installTo });
  } else if (testmap) {
    for (const a of spec.artifacts) installPairs.push({ file: a.file, dst: `/srv/ark/testmaps/${testmap}/${a.file}` });
  }

  for (const { dst } of installPairs) {
    const normDst = dst.replace(/\\/g, "/");
    if (
      normDst.startsWith("/srv/ark/bin/") ||
      normDst === "/srv/ark/bin" ||
      normDst.startsWith("/srv/ark/maps/") ||
      normDst.startsWith("/usr/local/bin/")
    ) {
      console.error(
        `REFUSED: cannot install a working-tree build to production path '${dst}'.\n` +
          `Install into a testmap (--testmap <name>), or commit cleanly and run: bun tools/vps.ts deploy + ark stage + ark promote.`,
      );
      return 1;
    }
  }

  const installCmd = installPairs.length
    ? installPairs
        .map(
          ({ file, dst }) => `
t_inst0=$(date +%s%3N)
mkdir -p $(dirname ${shQuote(dst)})
cp ${shQuote(`${workspace}/target/${profileDir}/${file}`)} ${shQuote(`${dst}.new`)}
mv ${shQuote(`${dst}.new`)} ${shQuote(dst)}
t_inst1=$(date +%s%3N)
echo "[vps] installed ${file} -> ${dst} ($((t_inst1 - t_inst0)) ms)"`,
        )
        .join("\n") + "\n"
    : "";

  const testCmd = runTests
    ? spec.triple
      ? `
${buildWineTestRunnerSnippet()}
t_tst0=$(date +%s%3N)
${env} nice -n 5 cargo test ${profileFlag} ${pkgFlags} --lib
t_tst1=$(date +%s%3N)
echo "[vps] cargo test: $((t_tst1 - t_tst0)) ms"
`
      : `
t_tst0=$(date +%s%3N)
${env} nice -n 5 cargo test ${profileFlag} ${pkgFlags}
t_tst1=$(date +%s%3N)
echo "[vps] cargo test: $((t_tst1 - t_tst0)) ms"
`
    : "";

  const lsCmd = spec.artifacts.length
    ? `ls -lh ${spec.artifacts.map((a) => shQuote(`target/${profileDir}/${a.file}`)).join(" ")}`
    : "";

  const remoteStatsCmd =
    noDownload && spec.triple && spec.artifacts.length
      ? spec.artifacts
          .map(
            (a) =>
              `f=${shQuote(`target/${profileDir}/${a.file}`)}; raw=$(stat -c%s "$f"); gz=$(gzip -9 -c "$f" | wc -c); sha=$(sha256sum "$f" | cut -d' ' -f1); echo "[vps] ${a.file} @ ${workspace}/$f ($(awk "BEGIN{printf \\"%.1f\\", $raw/1024}") KB raw -> $(awk "BEGIN{printf \\"%.1f\\", $gz/1024}") KB gzip) sha256 $sha"`,
          )
          .join("\n")
      : "";

  const buildCmd = off
    ? `${prebuiltOnBox(spec.packages, spec.artifacts.map((a) => a.file), profile)}
echo "[vps] build (${profileFlag} ${spec.packages.join(",")}) on ${off.place}: ${off.ms} ms; the box got the files"`
    : `t2=$(date +%s%3N)
${env} nice -n 5 cargo build ${profileFlag}${buildExtraFlags} ${pkgFlags}
t3=$(date +%s%3N)
echo "[vps] build (${profileFlag}${extraCargoArgs.length ? " +shrink" : ""} ${spec.packages.join(",")}): $((t3 - t2)) ms"`;

  const remoteScript = `${syncPrelude(workspace, wsMembers, "vps")}echo "[vps] unpack: $t_sync ms"
${formatExtraExports(extraEnv)}${buildCmd}
${testCmd}${installCmd}
${remoteStatsCmd || lsCmd}
`;

  const compiled = new Set<string>(off?.compiled ?? []);
  let pending = "";
  const r = await run(`bash -c ${shQuote(remoteScript)}`, {
    input: buf,
    onOutput: (chunk) => {
      pending += chunk.toString("utf8");
      const lines = pending.split(/\r?\n/);
      pending = lines.pop() ?? "";
      for (const line of lines) {
        const m = line.match(/^\s*Compiling (\S+) v/);
        if (m) compiled.add(m[1]!);
      }
    },
  });
  let status = r.status ?? 1;
  if (status === 0 && spec.triple && !noDownload) {
    for (const a of spec.artifacts) {
      const got = await run(`cat ${shQuote(`${workspace}/target/${profileDir}/${a.file}`)}`, { capture: true, binary: true });
      if (got.status !== 0) {
        console.error(`[vps.ts] could not download ${a.file} (exit ${got.status})`);
        status = got.status ?? 1;
        break;
      }
      const local = join(TARGET_DIR, "vps", a.file);
      mkdirSync(join(TARGET_DIR, "vps"), { recursive: true });
      const bufOut = got.stdout as Buffer;
      writeFileSync(local, bufOut);
      const gzOut = gzipSync(bufOut, { level: 9 });
      console.log(
        `[vps.ts] ${a.file} -> ${relative(REPO, local)} (${(bufOut.length / 1024).toFixed(1)} KB raw -> ${(gzOut.length / 1024).toFixed(1)} KB gzip, ${(bufOut.length / Math.max(1, gzOut.length)).toFixed(2)}x) sha256 ${createHash("sha256").update(bufOut).digest("hex")}`,
      );
    }
  }
  const tEnd = performance.now();
  const totalMs = Math.round(tEnd - tStart);
  const packMs = Math.round(tPack - tStart);
  const profileLabel = `${profile}${extraCargoArgs.length ? "+shrink" : ""}`;
  const rebuilt = compiled.size > 0 ? ` rebuilt: ${[...compiled].join(", ")}` : " (up to date)";
  console.log(
    `[vps.ts] build ${status === 0 ? "ok" : `FAILED (exit ${status})`} target=${target} profile=${profileLabel} files=${files.length} (raw ${(rawBytes / 1024).toFixed(1)} KB -> wire ${(wireBytes / 1024).toFixed(1)} KB) pack=${packMs}ms total=${totalMs}ms (${(totalMs / 1000).toFixed(2)}s)${rebuilt}`,
  );
  return status;
}

export async function cmdBuild(args: string[]) {
  process.exit(await runBuild(args));
}

export const DEFAULT_TEST_TARGETS = ["arkfix", "livemods", "panel"];

export function defaultTestTargets(repoDir = REPO): string[] {
  const graph = discoverWorkspace(repoDir);
  const targets: string[] = [];
  for (const shared of ["ark-contracts", "ark-metrics", "ark-server-abi"]) {
    if (graph.byName.has(shared)) targets.push(shared);
  }
  targets.push(...DEFAULT_TEST_TARGETS);
  if (graph.byName.has("arkswarm")) targets.push("arkswarm");
  return targets;
}

export interface CrateTests {
  crate: string;
  passed: number;
  failed: number;
  ignored: number;
}

export interface TestSummary {
  crates: CrateTests[];
  failures: string[];
}

/**
 * Per-package totals from `cargo test` output. Each test binary's results go to the package
 * its `Running` line names (`deps/livemods-<hash>`, or a binary/lib in `bins`: `ark` is
 * `ark-panel`, `d3d11` is `ark-loader`, `ark_payload` is `ark-render`); an integration-test
 * binary (named after its file) and `Doc-tests <crate>` count for the package before it.
 */
export function summarizeCargoTest(output: string, packages: string[], bins: Record<string, string> = {}): TestSummary {
  const byBin = new Map([...packages.map((p): [string, string] => [p.replace(/-/g, "_"), p]), ...Object.entries(bins)]);
  const crates = new Map<string, CrateTests>();
  const failures: string[] = [];
  let current = "";
  for (const line of output.split(/\r?\n/)) {
    const run = line.match(/^\s*Running .*\((?:.*[\\/])?([A-Za-z0-9_]+)-[0-9a-f]+(?:\.exe)?\)\s*$/);
    const doc = line.match(/^\s*Doc-tests (\S+)\s*$/);
    if (run || doc) {
      const name = run ? run[1] : doc![1];
      current = byBin.get(name) ?? (current || name);
      continue;
    }
    const res = line.match(/^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored/);
    if (res && current) {
      const c = crates.get(current) ?? { crate: current, passed: 0, failed: 0, ignored: 0 };
      c.passed += Number(res[1]);
      c.failed += Number(res[2]);
      c.ignored += Number(res[3]);
      crates.set(current, c);
      continue;
    }
    const fail = line.match(/^test (\S+) \.\.\. FAILED$/);
    if (fail) failures.push(`${current}: ${fail[1]}`);
  }
  const order = (c: string) => (packages.indexOf(c) < 0 ? packages.length : packages.indexOf(c));
  return { crates: [...crates.values()].sort((a, b) => order(a.crate) - order(b.crate)), failures };
}

export function formatTestSummary(s: TestSummary): string {
  const lines = s.crates.map((c) => {
    const parts = [`${c.passed} passed`];
    if (c.failed) parts.push(`${c.failed} FAILED`);
    if (c.ignored) parts.push(`${c.ignored} ignored`);
    return `${c.crate}: ${parts.join(", ")}`;
  });
  for (const f of s.failures) lines.push(`  FAILED ${f}`);
  return lines.join("\n");
}

export function isProgressLine(line: string): boolean {
  return /^\[vps\]/.test(line) || /^\s*Finished /.test(line) || /^error(\[E\d+\])?:/.test(line);
}

async function runTestGroup(
  specs: TargetSpec[],
  opts: {
    isWin: boolean;
    workspace: string;
    profile: "fast" | "release";
    cargoTestExtra: string[];
  },
): Promise<{ ok: boolean; status: number }> {
  const ws = opts.workspace || defaultWorkspace(opts.isWin ? "dll" : "");
  const packages = [...new Set(specs.flatMap((s) => s.packages))];
  const wsMembers = opts.isWin
    ? [...new Set([...dllMembers(), ...specs.flatMap((s) => s.members)])]
    : [...new Set([...linuxMembers(), ...specs.flatMap((s) => s.members)])];
  const { buf, wireBytes } = packWorkspaceFiles(workspaceFiles(specs.flatMap((s) => s.paths), wsMembers));

  const env = cargoEnv(
    {
      triple: opts.isWin ? "x86_64-pc-windows-msvc" : undefined,
      framePointers: !opts.isWin,
    },
    opts.profile,
  );
  const profileFlag = opts.profile === "release" ? "--release" : "--profile fast";
  const targetFlag = opts.isWin ? " --target x86_64-pc-windows-msvc" : "";
  const libFlag = opts.isWin ? " --lib" : "";
  const pkgFlags = packages.map((p) => `-p ${shQuote(p)}`).join(" ");
  const extraDash = opts.cargoTestExtra.length ? " -- " + opts.cargoTestExtra.map(shQuote).join(" ") : "";
  const winePrelude = opts.isWin ? `${buildWineTestRunnerSnippet()}\n` : "";

  const remoteScript = `${syncPrelude(ws, wsMembers, "vps")}echo "[vps] ${ws}: sync ${(wireBytes / 1024).toFixed(0)} KB in $t_sync ms"
${winePrelude}t0=$(date +%s%3N)
set +e
${env} nice -n 5 cargo test ${profileFlag}${targetFlag} --no-fail-fast ${pkgFlags}${libFlag}${extraDash} 2>&1
rc=$?
echo "[vps] cargo test (${packages.join(", ")}${opts.isWin ? " via wine" : ""}): $(( $(date +%s%3N) - t0 )) ms, exit $rc"
exit $rc
`;
  let pending = "";
  const r = await sshRun(`bash -c ${shQuote(remoteScript)}`, {
    input: buf,
    capture: true,
    onOutput: (chunk) => {
      pending += chunk.toString("utf8");
      const lines = pending.split("\n");
      pending = lines.pop() ?? "";
      for (const l of lines) if (isProgressLine(l)) console.log(l.trimEnd());
    },
  });
  const out = String(r.stdout) + String(r.stderr);
  const bins: Record<string, string> = {};
  for (const s of specs) {
    if (s.testBins) Object.assign(bins, s.testBins);
    for (const a of s.artifacts) {
      if (!a.file.startsWith("lib")) bins[a.file.replace(/\.(?:exe|dll)$/, "")] = a.pkg;
    }
  }
  const summary = summarizeCargoTest(out, packages, bins);
  const missing = packages.filter((p) => !summary.crates.some((c) => c.crate === p));
  if (r.status !== 0 || missing.length) {
    console.log(out);
    if (missing.length) console.log(`[vps.ts] no test results for: ${missing.join(", ")}`);
  }
  const formatted = formatTestSummary(summary);
  if (formatted) console.log(formatted);
  return { ok: r.status === 0 && !missing.length, status: r.status ?? 1 };
}

/** Syncs the shared Linux workspace plus one standalone crate and runs its own `cargo test --manifest-path`. */
async function runStandaloneTest(
  spec: TargetSpec,
  opts: { workspace: string; profile: "fast" | "release"; cargoTestExtra: string[] },
): Promise<{ ok: boolean; status: number }> {
  const ws = opts.workspace || defaultWorkspace("");
  const { buf, wireBytes } = packWorkspaceFiles(workspaceFiles(spec.paths, linuxMembers()));
  const pkg = spec.packages[0];
  const remoteScript = `${syncPrelude(ws, linuxMembers(), "vps")}echo "[vps] ${ws}: sync ${(wireBytes / 1024).toFixed(0)} KB in $t_sync ms"
t0=$(date +%s%3N)
set +e
${standaloneTestCommand(spec, opts.profile, opts.cargoTestExtra)}
rc=$?
echo "[vps] cargo test (${pkg}, standalone ${spec.manifestPath}): $(( $(date +%s%3N) - t0 )) ms, exit $rc"
exit $rc
`;
  let pending = "";
  const r = await sshRun(`bash -c ${shQuote(remoteScript)}`, {
    input: buf,
    capture: true,
    onOutput: (chunk) => {
      pending += chunk.toString("utf8");
      const lines = pending.split("\n");
      pending = lines.pop() ?? "";
      for (const l of lines) if (isProgressLine(l)) console.log(l.trimEnd());
    },
  });
  const out = String(r.stdout) + String(r.stderr);
  const summary = summarizeCargoTest(out, [pkg], spec.testBins ?? {});
  const missing = !summary.crates.some((c) => c.crate === pkg);
  if (r.status !== 0 || missing) {
    console.log(out);
    if (missing) console.log(`[vps.ts] no test results for: ${pkg}`);
  }
  const formatted = formatTestSummary(summary);
  if (formatted) console.log(formatted);
  return { ok: r.status === 0 && !missing, status: r.status ?? 1 };
}

export async function cmdTest(args: string[]) {
  const dashIdx = args.indexOf("--");
  const ownArgs = dashIdx >= 0 ? args.slice(0, dashIdx) : args;
  const cargoTestExtra = dashIdx >= 0 ? args.slice(dashIdx + 1) : [];

  const targets: string[] = [];
  let workspace = "";
  let profile: "fast" | "release" = "fast";
  let forceWin = false;
  for (let i = 0; i < ownArgs.length; i++) {
    const a = ownArgs[i];
    if (a === "--workspace" && i + 1 < ownArgs.length) workspace = ownArgs[++i];
    else if (a === "--release") profile = "release";
    else if (a === "--fast") profile = "fast";
    else if (a === "--win") forceWin = true;
    else if (!a.startsWith("-")) targets.push(a);
    else {
      console.error(`Unknown option for test: ${a}`);
      process.exit(1);
    }
  }

  const usedDefault = targets.length === 0;
  if (usedDefault) targets.push(...defaultTestTargets());
  let specs: TargetSpec[];
  try {
    specs = targets.map((t) => {
      const s = targetSpec(t);
      return forceWin ? { ...s, triple: "x86_64-pc-windows-msvc", framePointers: false } : s;
    });
  } catch (e) {
    console.error(String(e instanceof Error ? e.message : e));
    process.exit(1);
  }

  const tStart = performance.now();
  const standaloneSpecs = specs.filter((s) => s.manifestPath);
  const linuxSpecs = specs.filter((s) => !s.triple && !s.manifestPath);
  const winSpecs = specs.filter((s) => Boolean(s.triple) && !s.manifestPath);
  let allOk = true;

  if (linuxSpecs.length) {
    const res = await runTestGroup(linuxSpecs, { isWin: false, workspace, profile, cargoTestExtra });
    if (!res.ok) allOk = false;
  }
  for (const s of standaloneSpecs) {
    const res = await runStandaloneTest(s, { workspace, profile, cargoTestExtra });
    if (!res.ok) allOk = false;
  }
  if (winSpecs.length) {
    const res = await runTestGroup(winSpecs, { isWin: true, workspace, profile, cargoTestExtra });
    if (!res.ok) allOk = false;
  }

  if (usedDefault) {
    console.log(
      `[vps.ts] note: Windows-only tests skipped in default Linux run (${WINDOWS_ONLY_TESTS.join(", ")}); run 'bun tools/vps.ts test dll' to execute them via Wine`,
    );
  }
  console.log(`[vps.ts] test ${allOk ? "ok" : "FAILED"} in ${((performance.now() - tStart) / 1000).toFixed(1)} s`);
  process.exit(allOk ? 0 : 1);
}

/** Fast remote `cargo check` (type-check + borrow-check without linking, ~5 s warm for `check dll`). */
export async function cmdCheck(args: string[]) {
  const targets: string[] = [];
  let workspace = "";
  let profile: "fast" | "release" = "fast";
  let includeTests = true;
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--workspace" && i + 1 < args.length) workspace = args[++i];
    else if (a === "--release") profile = "release";
    else if (a === "--fast") profile = "fast";
    else if (a === "--no-tests") includeTests = false;
    else if (!a.startsWith("-")) targets.push(a);
    else {
      console.error(`Unknown option for check: ${a}`);
      process.exit(1);
    }
  }
  if (targets.length === 0) targets.push(...defaultTestTargets());

  let specs: TargetSpec[];
  try {
    specs = targets.map((t) => targetSpec(t));
  } catch (e) {
    console.error(String(e instanceof Error ? e.message : e));
    process.exit(1);
  }
  const standaloneTargets = specs.filter((s) => s.manifestPath).map((s) => s.packages[0]);
  if (standaloneTargets.length) {
    console.error(`standalone crate(s) ${standaloneTargets.join(", ")} live outside the shared workspace; use 'vps.ts test ${standaloneTargets.join(" ")}'`);
    process.exit(1);
  }

  const tStart = performance.now();
  const groups: Array<{ isWin: boolean; specs: TargetSpec[] }> = [];
  const linuxSpecs = specs.filter((s) => !s.triple);
  const winSpecs = specs.filter((s) => Boolean(s.triple));
  if (linuxSpecs.length) groups.push({ isWin: false, specs: linuxSpecs });
  if (winSpecs.length) groups.push({ isWin: true, specs: winSpecs });

  let ok = true;
  for (const g of groups) {
    const ws = workspace || defaultWorkspace(g.isWin ? "dll" : "");
    const packages = [...new Set(g.specs.flatMap((s) => s.packages))];
    const wsMembers = g.isWin
      ? [...new Set([...dllMembers(), ...g.specs.flatMap((s) => s.members)])]
      : [...new Set([...linuxMembers(), ...g.specs.flatMap((s) => s.members)])];
    const { buf, wireBytes } = packWorkspaceFiles(workspaceFiles(g.specs.flatMap((s) => s.paths), wsMembers));
    const env = cargoEnv({ triple: g.isWin ? "x86_64-pc-windows-msvc" : undefined, framePointers: !g.isWin }, profile);
    const profileFlag = profile === "release" ? "--release" : "--profile fast";
    const targetFlag = g.isWin ? " --target x86_64-pc-windows-msvc" : "";
    const testsFlag = includeTests ? (g.isWin ? " --lib --tests" : " --tests") : "";
    const pkgFlags = packages.map((p) => `-p ${shQuote(p)}`).join(" ");

    const remoteScript = `${syncPrelude(ws, wsMembers, "vps")}echo "[vps] ${ws}: sync ${(wireBytes / 1024).toFixed(0)} KB in $t_sync ms"
t0=$(date +%s%3N)
${env} nice -n 5 cargo check ${profileFlag}${targetFlag}${testsFlag} ${pkgFlags}
echo "[vps] cargo check (${packages.join(", ")}): $(( $(date +%s%3N) - t0 )) ms"
`;
    const r = await sshRun(`bash -c ${shQuote(remoteScript)}`, { input: buf });
    if (r.status !== 0) ok = false;
  }
  console.log(`[vps.ts] check ${ok ? "ok" : "FAILED"} in ${((performance.now() - tStart) / 1000).toFixed(2)} s`);
  process.exit(ok ? 0 : 1);
}

/** Delta-syncs target crate sources to the worktree's VPS workspace without running Cargo. */
export async function cmdSync(args: string[]) {
  const targets: string[] = [];
  let workspace = "";
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--workspace" && i + 1 < args.length) workspace = args[++i];
    else if (!a.startsWith("-")) targets.push(a);
    else {
      console.error(`Unknown option for sync: ${a}`);
      process.exit(1);
    }
  }
  if (targets.length === 0) targets.push(...defaultTestTargets());

  let specs: TargetSpec[];
  try {
    specs = targets.map((t) => targetSpec(t));
  } catch (e) {
    console.error(String(e instanceof Error ? e.message : e));
    process.exit(1);
  }
  const standaloneTargets = specs.filter((s) => s.manifestPath).map((s) => s.packages[0]);
  if (standaloneTargets.length) {
    console.error(`standalone crate(s) ${standaloneTargets.join(", ")} live outside the shared workspace; use 'vps.ts test ${standaloneTargets.join(" ")}'`);
    process.exit(1);
  }

  const tStart = performance.now();
  const groups: Array<{ isWin: boolean; specs: TargetSpec[] }> = [];
  const linuxSpecs = specs.filter((s) => !s.triple);
  const winSpecs = specs.filter((s) => Boolean(s.triple));
  if (linuxSpecs.length) groups.push({ isWin: false, specs: linuxSpecs });
  if (winSpecs.length) groups.push({ isWin: true, specs: winSpecs });

  for (const g of groups) {
    const ws = workspace || defaultWorkspace(g.isWin ? "dll" : "");
    const wsMembers = g.isWin
      ? [...new Set([...dllMembers(), ...g.specs.flatMap((s) => s.members)])]
      : [...new Set([...linuxMembers(), ...g.specs.flatMap((s) => s.members)])];
    const files = workspaceFiles(g.specs.flatMap((s) => s.paths), wsMembers);
    const { buf, rawBytes, wireBytes } = packWorkspaceFiles(files);
    const remoteScript = `${syncPrelude(ws, wsMembers, "vps")}echo "[vps] synced ${ws} (${files.length} files, raw ${(rawBytes / 1024).toFixed(1)} KB -> wire ${(wireBytes / 1024).toFixed(1)} KB) in $t_sync ms"\n`;
    const r = await sshRun(`bash -c ${shQuote(remoteScript)}`, { input: buf });
    if (r.status !== 0) process.exit(r.status ?? 1);
  }
  console.log(`[vps.ts] sync ok in ${((performance.now() - tStart) / 1000).toFixed(2)} s`);
}

/** Binary-safe file download from VPS over the SSH mux (immune to PowerShell pipe/CRLF corruption). */
export async function cmdPull(args: string[]) {
  let workspace = "";
  let dll = false;
  const positional: string[] = [];
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--dll") dll = true;
    else if (a === "--workspace" && i + 1 < args.length) workspace = args[++i];
    else if (!a.startsWith("-")) positional.push(a);
    else {
      console.error(`Unknown option for pull: ${a}`);
      process.exit(1);
    }
  }
  if (positional.length < 2) {
    console.error("Usage: bun tools/vps.ts pull [--dll] [--workspace <dir>] <remote-path> <local-path>");
    process.exit(1);
  }
  const [rawRemote, rawLocal] = positional;
  const ws = workspace || defaultWorkspace(dll ? "dll" : "");
  const remotePath = rawRemote.startsWith("/") ? rawRemote : `${ws}/${rawRemote.replace(/^\/+/, "")}`;
  const localPath = resolve(rawLocal);

  const t0 = performance.now();
  const r = await sshRun(`cat ${shQuote(remotePath)}`, { capture: true, binary: true });
  if (r.status !== 0) {
    const err = Buffer.isBuffer(r.stderr) ? r.stderr.toString("utf8").trim() : String(r.stderr).trim();
    console.error(`[vps.ts] pull failed for ${remotePath} (exit ${r.status})${err ? `: ${err}` : ""}`);
    process.exit(r.status ?? 1);
  }
  const data = Buffer.isBuffer(r.stdout) ? r.stdout : Buffer.from(String(r.stdout), "utf8");
  mkdirSync(dirname(localPath), { recursive: true });
  writeFileSync(localPath, data);
  const sha = createHash("sha256").update(data).digest("hex").slice(0, 16);
  console.log(
    `[vps.ts] pulled ${remotePath} -> ${localPath} (${(data.length / 1024).toFixed(1)} KB, sha256 ${sha}) in ${Math.round(performance.now() - t0)} ms`,
  );
}

/**
 * Runs a shell script on the VPS inside the current worktree's workspace (`WS`), with `PATH`,
 * `ARK_DIR`, `CARGO_INCREMENTAL=0`, `SCCACHE_BASEDIRS`, and (with `--dll`) `WIN_ENV` pre-exported.
 * Reads from `--cmd <script>` or stdin, stripping BOM and `\r\n` -> `\n` to eliminate PowerShell 5.1 traps.
 */
export async function cmdSh(args: string[]) {
  const dashIdx = args.indexOf("--");
  const ownArgs = dashIdx >= 0 ? args.slice(0, dashIdx) : args;
  const scriptArgs = dashIdx >= 0 ? args.slice(dashIdx + 1) : [];

  let dll = false;
  let workspace = "";
  let inlineCmd: string | null = null;
  for (let i = 0; i < ownArgs.length; i++) {
    const a = ownArgs[i];
    if (a === "--dll" || a === "--workspace-dll") dll = true;
    else if (a === "--workspace" && i + 1 < ownArgs.length) workspace = ownArgs[++i];
    else if (a === "--cmd" && i + 1 < ownArgs.length) inlineCmd = ownArgs[++i];
    else {
      console.error(`Unknown option for sh: ${a}`);
      process.exit(1);
    }
  }

  const ws = workspace || defaultWorkspace(dll ? "dll" : "");
  const isDllWs = dll || ws.endsWith("-dll");
  const raw = inlineCmd !== null ? inlineCmd : readFileSync(0, "utf8");
  const clean = raw.replace(/^\uFEFF/, "").replace(/\r\n/g, "\n");
  const winFlags = buildWindowsRustflags(ws);

  const preamble = [
    `export WS=${shQuote(ws)}`,
    'export ARK_DIR="/srv/ark/winclient/game"',
    "export CARGO_INCREMENTAL=0",
    `export SCCACHE_BASEDIRS=${shQuote(ws)}`,
    ...(isDllWs
      ? [
          "export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=rust-lld",
          `export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS=${shQuote(winFlags)}`,
          `export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS=${shQuote(`--remap-path-prefix=${ws}=/arkws`)}`,
          `export WIN_ENV=${shQuote(`ARK_DIR=/srv/ark/winclient/game CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=rust-lld CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS="${winFlags}"`)}`,
        ]
      : [`export RUSTFLAGS=${shQuote(`--remap-path-prefix=${ws}=/arkws`)}`]),
    'mkdir -p "$WS" && cd "$WS"',
    "",
  ].join("\n");

  const quotedArgs = scriptArgs.map(shQuote).join(" ");
  const remote = quotedArgs ? `bash -s -- ${quotedArgs}` : "bash -s";
  const r = await sshRun(remote, { input: preamble + clean });
  process.exit(r.status ?? 1);
}

/**
 * Prunes stale `/srv/ark/dev-build-wt-*` (and optionally legacy `/srv/ark/dev-build-*`) workspaces
 * on the VPS, skipping any with a running build; `--releases` also prunes old `/srv/ark/releases`
 * dirs beyond the kept set (see disk.ts). The three main workspaces are never pruned.
 */
export async function cmdPrune(args: string[]) {
  let hours = WORKSPACE_IDLE_HOURS;
  let includeLegacy = false;
  let dryRun = false;
  let releases = false;
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--hours" && i + 1 < args.length) {
      hours = Number(args[++i]);
      if (!Number.isFinite(hours) || hours < 0) {
        console.error(`Invalid --hours value: ${args[i]}`);
        process.exit(1);
      }
    } else if (a === "--all" || a === "--legacy") includeLegacy = true;
    else if (a === "--releases") releases = true;
    else if (a === "--dry-run") dryRun = true;
    else {
      console.error(`Unknown option for prune: ${a}`);
      process.exit(1);
    }
  }

  const mins = Math.round(hours * 60);
  const script = pruneWorkspacesScript({
    pattern: includeLegacy ? "/srv/ark/dev-build-*" : `${WORKTREE_PREFIX}*`,
    keep: [defaultWorkspace(""), defaultWorkspace("dll")],
    idleMinutes: mins,
    dryRun,
    releases,
  });
  const r = await sshRun(`bash -c ${shQuote(script)}`);
  process.exit(r.status ?? 1);
}

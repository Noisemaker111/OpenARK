// gate/plan.ts — what the one test gate (tools/check.ts) runs: found on disk, never a hand list.
//
// TypeScript: every `*.test.ts` in the repo, each file its own `bun test` process.
// Rust: every Cargo workspace in the repo (any Cargo.toml with `[workspace]`), built once with
// `cargo test --no-run`, then every test binary it produced runs as its own suite.
// A crate or workspace that only builds or only means something on one OS says so in its own
// Cargo.toml (`[package.metadata.openark] test-os = ["linux"]` or
// `[workspace.metadata.openark] test-os = ["windows"]`); the gate skips it elsewhere by name, so
// nothing compiles to "0 tests" silently.
import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";

export type GateOs = "windows" | "linux" | "macos";

export function gateOs(platform: NodeJS.Platform = process.platform): GateOs {
  return platform === "win32" ? "windows" : platform === "darwin" ? "macos" : "linux";
}

/** Directories no test or crate lives in (build output, deps, VCS, scratch). */
const SKIP_DIRS = new Set(["node_modules", "target", ".git", ".runs", ".tear-failures", ".wrangler"]);

function walk(root: string, visit: (rel: string, name: string) => void, dir = "") {
  for (const e of readdirSync(path.join(root, dir), { withFileTypes: true })) {
    const rel = dir ? `${dir}/${e.name}` : e.name;
    if (e.isDirectory()) {
      if (!SKIP_DIRS.has(e.name) && !e.name.startsWith(".")) walk(root, visit, rel);
    } else visit(rel, e.name);
  }
}

/** Every `*.test.ts` in the repo, repo-relative with forward slashes, sorted. */
export function tsTestFiles(root: string): string[] {
  const out: string[] = [];
  walk(root, (rel, name) => {
    if (name.endsWith(".test.ts")) out.push(rel);
  });
  return out.sort();
}

export interface CargoWorkspace {
  /** Repo-relative workspace dir ("." for the root workspace). */
  dir: string;
  manifest: string;
  /** Packages this OS skips, with the OSes they do run on. */
  excluded: { name: string; os: string[] }[];
  /** Set when the whole workspace does not run on this OS. */
  skip?: string;
  /** `[workspace.metadata.openark] test-features`: features the tests need (never `--all-features`: release-only ones need build env). */
  features: string[];
  /** Repo-relative dirs of the packages in it. */
  packages: string[];
  /** Test only these packages (`-p` each) instead of the whole workspace: the PC part (pcWorkspaces). */
  only?: string[];
}

interface Manifest {
  package?: { name?: string; metadata?: { openark?: { "test-os"?: string[] } } };
  workspace?: { members?: string[]; metadata?: { openark?: { "test-os"?: string[]; "test-features"?: string[] } } };
}

function readManifest(file: string): Manifest {
  return Bun.TOML.parse(readFileSync(file, "utf8")) as Manifest;
}

/** Every Cargo workspace in the repo with what this OS skips in it. */
export function cargoWorkspaces(root: string, os: GateOs = gateOs()): CargoWorkspace[] {
  const manifests: string[] = [];
  walk(root, (rel, name) => {
    if (name === "Cargo.toml" && /^\[workspace\]/m.test(readFileSync(path.join(root, rel), "utf8"))) manifests.push(rel);
  });
  return manifests.sort().map((manifest) => {
    const dir = path.posix.dirname(manifest);
    const m = readManifest(path.join(root, manifest));
    const wsOs = m.workspace?.metadata?.openark?.["test-os"];
    const ws: CargoWorkspace = { dir, manifest, excluded: [], packages: [], features: m.workspace?.metadata?.openark?.["test-features"] ?? [] };
    if (wsOs && !wsOs.includes(os)) ws.skip = `runs on ${wsOs.join("/")} only`;
    const memberDirs = (m.workspace?.members ?? []).map((d) => path.posix.join(dir, d));
    for (const memberDir of [dir, ...memberDirs]) {
      const file = path.join(root, memberDir, "Cargo.toml");
      if (!existsSync(file)) continue;
      const pkg = readManifest(file).package;
      if (pkg?.name) ws.packages.push(memberDir);
      const pkgOs = pkg?.metadata?.openark?.["test-os"];
      if (pkg?.name && pkgOs && !pkgOs.includes(os)) ws.excluded.push({ name: pkg.name, os: pkgOs });
    }
    return ws;
  });
}

/**
 * Doc examples rustdoc would compile or run: a ``` fence in a `///` or `//!` comment whose info
 * string is empty or Rust (`rust`, `no_run`, `should_panic`, `compile_fail`, `edition…`), not
 * `ignore`/`text`/other languages. `cargo test --doc` rebuilds every library in non-test mode
 * (~90 s for ark-render), so a workspace without one skips it, by name.
 */
export function runnableDocExamples(root: string, ws: CargoWorkspace): string[] {
  const out: string[] = [];
  for (const pkg of ws.packages) {
    const src = path.posix.join(pkg, "src");
    if (existsSync(path.join(root, src))) scanDocExamples(root, src, out);
  }
  return out;
}

function scanDocExamples(root: string, dir: string, out: string[]) {
  walk(path.join(root, dir), (rel, name) => {
    if (!name.endsWith(".rs")) return;
    let open = false;
    for (const l of readFileSync(path.join(root, dir, rel), "utf8").split("\n")) {
      const m = /^\s*\/\/[\/!]\s*```\s*([\w,-]*)/.exec(l);
      if (!m) continue;
      if (!open) {
        const info = m[1]!.split(",").filter(Boolean);
        if (info.every((t) => /^(rust|no_run|should_panic|compile_fail|edition\d+)$/.test(t))) {
          out.push(path.posix.join(dir, rel));
          return;
        }
      }
      open = !open;
    }
  });
}

/** `cargo test` arguments shared by the build (`--no-run`) and the doctest run. */
export function cargoTestArgs(ws: CargoWorkspace): string[] {
  // With -p, a `pkg/feature` for an unselected package is an error: keep only the selected packages' features.
  const features = ws.only ? ws.features.filter((f) => ws.only!.includes(f.split("/")[0]!)) : ws.features;
  ws = { ...ws, features };
  return [
    "test", "--manifest-path", ws.manifest,
    ...(ws.only ? ws.only.flatMap((p) => ["-p", p]) : ["--workspace"]),
    "--profile", "fast",
    ...(ws.features.length ? ["--features", ws.features.join(",")] : []),
    ...(ws.only ? [] : ws.excluded.flatMap((e) => ["--exclude", e.name])),
  ];
}

// ---------- where each part of the gate runs (gate/compute.ts) ----------
//
// The gate runs through compute in two parts at once. The Linux part is tools/check.ts on a Linux box (compute sends
// it to cloud-box/boat/GCP): every TS test, tsc, hygiene, clippy and every Rust workspace Linux builds, with the
// Linux-only crates native. The PC part (`check.ts --part pc`, compute --here, queued for a PC slot) runs only what a
// Linux box cannot: packages whose test-os leaves out Linux, packages with Windows-only code in their own sources
// (`cfg(windows)` outside test files, or `[target.'cfg(windows)'.*dependencies]`), the TS tests that branch on
// Windows, and the lints that need ShooterGame.pdb or PC-only tools.

const WINDOWS_CFG = /cfg\(\s*(?:all\(|any\()?\s*(?:windows|target_os\s*=\s*"windows")/;

/** Whether a package's own non-test sources (or its manifest) carry Windows-only code. */
export function hasWindowsCode(root: string, pkgDir: string): boolean {
  const manifest = path.join(root, pkgDir, "Cargo.toml");
  if (existsSync(manifest) && /\[target\.'cfg\((?:windows|target_os\s*=\s*"windows")\)'\./.test(readFileSync(manifest, "utf8"))) return true;
  let found = false;
  const src = path.join(root, pkgDir, "src");
  if (!existsSync(src)) return false;
  walk(src, (rel, name) => {
    if (found || !name.endsWith(".rs") || /(^|\/)tests(\/|\.rs$)|_tests\.rs$/.test(rel)) return;
    if (WINDOWS_CFG.test(readFileSync(path.join(src, rel), "utf8"))) found = true;
  });
  return found;
}

function packageName(root: string, dir: string): string | null {
  const file = path.join(root, dir, "Cargo.toml");
  return existsSync(file) ? (readManifest(file).package?.name ?? null) : null;
}

/**
 * The Windows gate's workspaces narrowed to the PC part: a workspace Linux skips whole stays whole; otherwise only
 * its packages Linux excludes or that carry Windows-only code (`only`); a workspace with none is skipped by name.
 */
export function pcWorkspaces(root: string): CargoWorkspace[] {
  const linux = new Map(cargoWorkspaces(root, "linux").map((w) => [w.dir, w]));
  return cargoWorkspaces(root, "windows").map((ws) => {
    if (ws.skip) return ws;
    const lin = linux.get(ws.dir);
    if (lin?.skip) return ws;
    const winExcluded = new Set(ws.excluded.map((e) => e.name));
    const only = new Set(lin?.excluded.map((e) => e.name) ?? []);
    for (const dir of ws.packages) {
      const name = packageName(root, dir);
      if (name && !winExcluded.has(name) && hasWindowsCode(root, dir)) only.add(name);
    }
    if (!only.size) return { ...ws, skip: "no Windows-only package or code: the Linux part tests it" };
    const names = [...only].sort();
    return { ...ws, only: names, packages: ws.packages.filter((d) => names.includes(packageName(root, d) ?? "")) };
  });
}

/** TS tests that branch on Windows or are marked for this PC: the PC part runs them too (the Linux part runs all). */
export function pcTsTestFiles(root: string): string[] {
  return tsTestFiles(root).filter((f) => /win32|this PC|windows-only/.test(readFileSync(path.join(root, f), "utf8")));
}

/**
 * Linux-only crates (a Cargo.toml under ark-render/crates saying `test-os = ["linux"]`): a Windows
 * gate can't build them, so its Linux lane runs them on the box (gate/linux.ts).
 */
export function linuxCrates(root: string): { name: string; dir: string }[] {
  const r = Bun.spawnSync(["git", "ls-files", "ark-render/crates/*/Cargo.toml"], { cwd: root });
  const out: { name: string; dir: string }[] = [];
  for (const file of r.stdout.toString().split("\n").filter(Boolean)) {
    const toml = readFileSync(path.join(root, file), "utf8");
    if (!/test-os\s*=\s*\[\s*"linux"\s*\]/.test(toml)) continue;
    const dir = file.replace(/\/Cargo\.toml$/, "");
    out.push({ name: /^name\s*=\s*"([^"]+)"/m.exec(toml)?.[1] ?? dir.split("/").pop()!, dir });
  }
  return out;
}

/** Shared code the Linux crates build from: a change there needs them run too. */
export const LINUX_SHARED = ["helpers/", "games/", "Cargo.lock", "ark-render/Cargo.lock", "ark-render/Cargo.toml", "rust-toolchain"];

// A standalone game crate has its own workspace. Its tests and implementation
// still run locally. Only omit the extra plugin builds when Cargo confirms it
// isn't even in the render workspace's full Linux dependency graph.
export function linuxPackages(root:string, crates:{dir:string}[]): Set<string> | undefined {
  try {
    const result=Bun.spawnSync([Bun.which("cargo.exe") ?? "cargo","metadata","--manifest-path","ark-render/Cargo.toml",
      "--locked","--offline","--all-features","--filter-platform","x86_64-unknown-linux-gnu","--format-version","1"],
      {cwd:root,timeout:10000});
    if (result.exitCode!==0) return;
    const data=JSON.parse(result.stdout.toString());
    if (!data.resolve?.nodes?.length) return;
    const dirs=new Set<string>();
    for (const pkg of data.packages) {
      if (pkg.source===null) dirs.add(path.relative(root,path.dirname(pkg.manifest_path)).replaceAll("\\","/"));
    }
    if (crates.every(c=>dirs.has(c.dir))) return dirs;
  } catch { /* Missing toolchain, unresolved dependencies or invalid output. Keep the full lane. */ }
}

/** The Linux-only crates a change to `changed` (repo-relative paths) needs run. */
export function linuxCratesTouched(crates: { name: string; dir: string }[], changed: string[], root?:string): { name: string; dir: string }[] {
  const gameRust=/^(games\/evolved\/[^/]+)\/(?:src|tests)\/.+\.rs$/;
  const packages=root && changed.some(f=>gameRust.test(f)) ? linuxPackages(root,crates) : undefined;
  const shared = changed.some(f=>{
    const dir=gameRust.exec(f)?.[1];
    if (dir && root && packages && existsSync(path.join(root,dir,"Cargo.toml")) &&
        ![...packages].some(p=>p===dir || p.startsWith(dir+"/"))) return false;
    return LINUX_SHARED.some(s=>f.startsWith(s));
  });
  return crates.filter((c) => shared || changed.some((f) => f.startsWith(`${c.dir}/`)));
}

/** Files this checkout changes against origin/main: its commits since the merge base, plus anything
 *  uncommitted or new. Empty when there is no origin/main (a fresh clone with no remote). */
export function changedSinceMain(root: string): string[] {
  const git = (...a: string[]) => {
    const r = Bun.spawnSync(["git", ...a], { cwd: root });
    return r.exitCode === 0 ? r.stdout.toString().split("\n").map((l) => l.trim()).filter(Boolean) : null;
  };
  const committed = git("diff", "--name-only", "origin/main...HEAD");
  if (!committed) return [];
  return [...new Set([...committed, ...(git("diff", "--name-only", "HEAD") ?? []), ...(git("ls-files", "-o", "--exclude-standard") ?? [])])].sort();
}

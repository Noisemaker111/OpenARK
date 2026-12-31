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
import { shippedCrates } from "../ship-inputs.ts";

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
  /** Test just these packages; all of them when absent. */
  only?: string[];
  /** Repo-relative workspace dir ("." for the root workspace). */
  dir: string;
  manifest: string;
  /** Packages this OS skips, with the OSes they do run on. */
  excluded: { name: string; os: string[] }[];
  /** Set when the whole workspace does not run on this OS. */
  skip?: string;
  /** `[workspace.metadata.openark] test-features`: features the tests need (never `--all-features`: release-only ones need build env). */
  features: string[];
  /** It defines `[profile.fast]`; cargo refuses the name where nobody did (the truth pack's own workspace, whose manifest is locked). */
  fast: boolean;
  /** Repo-relative dirs of the packages in it. */
  packages: string[];
}

interface Manifest {
  package?: { name?: string; metadata?: { openark?: { "test-os"?: string[] } } };
  workspace?: { members?: string[]; metadata?: { openark?: { "test-os"?: string[]; "test-features"?: string[]; paused?: boolean } } };
  profile?: Record<string, unknown>;
}

function readManifest(file: string): Manifest {
  return Bun.TOML.parse(readFileSync(file, "utf8")) as Manifest;
}

/** Every Cargo workspace in the repo with what this OS skips in it, the paused ones whole. */
export function cargoWorkspaces(root: string, os: GateOs = gateOs()): CargoWorkspace[] {
  const manifests: string[] = [];
  walk(root, (rel, name) => {
    if (name === "Cargo.toml" && /^\[workspace\]/m.test(readFileSync(path.join(root, rel), "utf8"))) manifests.push(rel);
  });
  return manifests.sort().map((manifest) => {
    const dir = path.posix.dirname(manifest);
    const m = readManifest(path.join(root, manifest));
    const wsOs = m.workspace?.metadata?.openark?.["test-os"];
    const ws: CargoWorkspace = { dir, manifest, excluded: [], packages: [], fast: "fast" in (m.profile ?? {}), features: m.workspace?.metadata?.openark?.["test-features"] ?? [] };
    if (m.workspace?.metadata?.openark?.paused) ws.skip = "paused: replaced by Blood, kept as source to port from";
    else if (wsOs && !wsOs.includes(os)) ws.skip = `runs on ${wsOs.join("/")} only`;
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
  // Cargo refuses `pkg/feature` when `pkg` is not one of the `-p` packages.
  const features = ws.features.filter((f) => !ws.only || !f.includes("/") || ws.only.includes(f.split("/")[0]!));
  return [
    "test", "--manifest-path", ws.manifest, ...(ws.only ? ws.only.flatMap((name) => ["-p", name]) : ["--workspace"]), ...(ws.fast ? ["--profile", "fast"] : []),
    ...(features.length ? ["--features", features.join(",")] : []),
    ...(ws.only ? [] : ws.excluded.flatMap((e) => ["--exclude", e.name])),
  ];
}

export interface CargoPackage { name: string; dir: string; needs: string[] }

/** The packages owning a changed file and every package built from one of them. A changed lock file or toolchain reaches all. */
export function reachedPackages(packages: CargoPackage[], changed: string[]): Set<string> {
  if (changed.some((f) => /(^|\/)(Cargo\.lock|rust-toolchain(\.toml)?|\.cargo\/.*)$/.test(f))) return new Set(packages.map((p) => p.dir));
  const inside = (f: string, dir: string) => dir === "." || f.startsWith(`${dir}/`);
  const reached = new Set<string>();
  for (const f of changed) {
    const owner = packages.filter((p) => inside(f, p.dir)).sort((a, b) => b.dir.length - a.dir.length)[0];
    if (owner && (owner.dir !== "." || /\.(rs|toml)$/.test(f))) reached.add(owner.dir);
  }
  for (let grew = true; grew; ) {
    grew = false;
    for (const p of packages) if (!reached.has(p.dir) && p.needs.some((d) => reached.has(d))) grew = !!reached.add(p.dir);
  }
  return reached;
}

/**
 * What a change has to test: of the crates it reaches, those something we ship is built from, and those of a paused product
 * only when the change is in that product. #245 (client) built the paused Rust server for 283 s because one crate is shared.
 */
export function testedPackages(packages: CargoPackage[], changed: string[], shipped: string[]): Set<string> {
  const live = new Set(shipped);
  const owner = (f: string) => packages.filter((p) => p.dir !== "." && f.startsWith(`${p.dir}/`)).sort((a, b) => b.dir.length - a.dir.length)[0];
  const own = reachedPackages(packages, changed.filter((f) => owner(f) && !live.has(owner(f)!.dir)));
  return new Set([...reachedPackages(packages, changed)].filter((d) => live.has(d) || d === "." || own.has(d)));
}

/** Only what the change reaches: each workspace keeps the packages to test, or is skipped when there are none. */
export function onlyReached(root: string, workspaces: CargoWorkspace[], changed: string[]): CargoWorkspace[] {
  const rel = (p: string) => path.relative(root, p).replaceAll("\\", "/") || ".";
  const read = workspaces.map((ws) => {
    const r = Bun.spawnSync(["cargo", "metadata", "--no-deps", "--format-version", "1", "--manifest-path", ws.manifest], { cwd: root, windowsHide: true });
    if (r.exitCode !== 0) throw new Error(`cargo metadata ${ws.manifest}: ${r.stderr.toString().trim()}`);
    const meta = JSON.parse(r.stdout.toString()) as { packages: { name: string; manifest_path: string; dependencies: { path?: string }[] }[] };
    return meta.packages.map((p) => ({ name: p.name, dir: rel(path.dirname(p.manifest_path)), needs: p.dependencies.flatMap((d) => (d.path ? [rel(d.path)] : [])) }));
  });
  const packages = read.flat();
  const reached = testedPackages(packages, changed, shippedCrates(root));
  return workspaces.map((ws, i) => {
    const only = read[i].filter((p) => reached.has(p.dir) && !ws.excluded.some((e) => e.name === p.name)).map((p) => p.name);
    return { ...ws, only, skip: ws.skip ?? (only.length ? undefined : "nothing here is built from this change") };
  });
}

/**
 * Linux-only crates (a Cargo.toml under ark-render/crates saying `test-os = ["linux"]`): a Windows
 * gate can't build them, so the hosted Linux run does (tools/check.ts).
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

/** Files changed between two explicit commits (pre-push / land), using their merge base.
 *  Throws when either commit is missing or they share no history; never returns an empty
 *  change set for an invalid revision (fail closed). */
export function changedBetween(root: string, base: string, head: string): string[] {
  const git = (args: string[]): string | null => {
    const r = Bun.spawnSync(["git", ...args], { cwd: root, stdout: "pipe", stderr: "pipe" });
    return r.exitCode === 0 ? r.stdout.toString() : null;
  };
  const verify = (rev: string, label: string): string => {
    if (!rev || rev.startsWith("-")) throw new Error(`invalid ${label} revision: ${rev || "(empty)"}`);
    const r = git(["rev-parse", "--verify", `${rev}^{commit}`]);
    const sha = r?.trim();
    if (!sha) throw new Error(`unknown ${label} commit: ${rev}`);
    return sha;
  };
  const baseSha = verify(base, "base");
  const headSha = verify(head, "head");
  if (baseSha === headSha) return [];
  const mb = git(["merge-base", baseSha, headSha])?.trim();
  if (!mb) throw new Error(`no merge base between ${baseSha} and ${headSha}`);
  const diff = git(["diff", "--name-only", "--no-renames", "-z", `${mb}`, headSha]);
  if (diff === null) throw new Error(`git diff failed for ${baseSha}..${headSha}`);
  return [...new Set(diff.split("\0").map((l) => l.trim()).filter(Boolean))].sort();
}

/** True when a checkout's HEAD is the expected commit and no tracked file is dirty. */
export function cleanCheckoutAt(root: string, head: string): { ok: boolean; detail?: string } {
  const git = (args: string[]): string | null => {
    const r = Bun.spawnSync(["git", ...args], { cwd: root, stdout: "pipe", stderr: "pipe" });
    return r.exitCode === 0 ? r.stdout.toString() : null;
  };
  const want = git(["rev-parse", "--verify", `${head}^{commit}`])?.trim();
  if (!want) return { ok: false, detail: `unknown head commit: ${head}` };
  const at = git(["rev-parse", "HEAD"])?.trim();
  if (at !== want) return { ok: false, detail: `working tree HEAD ${at ?? "?"} is not head ${want}` };
  const dirty = git(["status", "--porcelain", "--untracked-files=no"]);
  if (dirty === null) return { ok: false, detail: "git status failed" };
  if (dirty.trim()) return { ok: false, detail: "tracked working tree changes are present" };
  return { ok: true };
}

/** Files this checkout changes against `base`: its commits since the merge base, plus anything
 *  uncommitted or new. Empty when there is no such commit (a fresh clone with no remote). */
export function changedSince(root: string, base: string): string[] {
  const git = (...a: string[]) => {
    const r = Bun.spawnSync(["git", ...a], { cwd: root });
    return r.exitCode === 0 ? r.stdout.toString().split("\n").map((l) => l.trim()).filter(Boolean) : null;
  };
  const committed = git("diff", "--name-only", `${base}...HEAD`);
  if (!committed) return [];
  return [...new Set([...committed, ...(git("diff", "--name-only", "HEAD") ?? []), ...(git("ls-files", "-o", "--exclude-standard") ?? [])])].sort();
}

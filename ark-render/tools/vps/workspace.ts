// Auto-derives Cargo workspace members, transitive local path deps, target triples, and build artifacts from Cargo.toml.
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { basename, dirname, join, relative, resolve } from "node:path";
import { REPO } from "../lib/ssh.ts";

export interface CrateMeta {
  /** Package name from `[package] name = "..."`. */
  pkg: string;
  /** Repo-relative POSIX directory path, e.g. `crates/arkswarm`. */
  dir: string;
  /** Basename of `dir`, e.g. `panel` for `crates/panel`. */
  dirName: string;
  /** Rust `[lib] name` (or normalized package name if `src/lib.rs` exists). */
  libName?: string;
  /** Crate types from `[lib] crate-type = [...]`. */
  crateTypes: string[];
  /** Explicit `[[bin]]` names plus `src/bin/<name>.rs` stems. */
  bins: string[];
  /** Direct local workspace dependency directories (`crates/<dep>`). */
  localDeps: string[];
  /** True when the crate directly depends on `windows` or `windows-sys`. */
  directWindowsDep: boolean;
  /** Declares its own `[workspace]` (e.g. `crates/ark-texwire`): built/tested via `--manifest-path`, never a member. */
  standalone?: boolean;
  /** A repo-root workspace member no ark-render crate depends on (`../games/evolved/ark-package`):
   *  built/tested via `--manifest-path` inside the host's parent workspace. */
  rootOnly?: boolean;
  /** Repo-relative files outside `src/` that `src/` pulls in with `include_str!`/`include_bytes!`. */
  assets?: string[];
}

export interface WorkspaceGraph {
  /** All workspace members in root `Cargo.toml` order. */
  members: CrateMeta[];
  /** `crates/*` packages outside the root workspace that declare their own `[workspace]`. */
  standalone: CrateMeta[];
  /** Lookup by repo-relative dir (`crates/panel`). */
  byDir: Map<string, CrateMeta>;
  /** Lookup by package name (`ark-panel`) or directory basename (`panel`). */
  byName: Map<string, CrateMeta>;
}

/** Non-Rust paths a crate needs on the host that no `include_str!` names (`includedAssets` finds those). */
export const CRATE_EXTRA_PATHS: Record<string, string[]> = {
  "ark-panel": ["crates/panel/static"],
};

/**
 * Repo-relative files a crate's `src/` pulls in with `include_str!`/`include_bytes!` from outside
 * `src/` (a key beside Cargo.toml, a fixture under the repo root's `tools/`). The host build needs
 * them synced like the sources; a hand list missed `livemods`' `tools/parity/fixture.jsonl` (Dec 14)
 * and every Linux livemods test failed to compile until someone copied it onto the host.
 */
export function includedAssets(relDir: string, repoDir: string): string[] {
  const srcDir = join(repoDir, relDir, "src");
  const inSrc = `${relDir}/src/`;
  const out = new Set<string>();
  const walk = (dir: string) => {
    for (const ent of readdirSync(dir, { withFileTypes: true })) {
      const p = join(dir, ent.name);
      if (ent.isDirectory()) walk(p);
      else if (ent.name.endsWith(".rs")) {
        for (const m of readFileSync(p, "utf8").matchAll(/include_(?:str|bytes)!\(\s*"([^"]+)"\s*\)/g)) {
          const abs = resolve(dirname(p), m[1]!);
          const rel = relative(repoDir, abs).replace(/\\/g, "/");
          if (!rel.startsWith(inSrc) && existsSync(abs)) out.add(rel);
        }
      }
    }
  };
  if (existsSync(srcDir)) walk(srcDir);
  return [...out].sort();
}

/** Linux server deploy targets built by `vps.ts build all`. */
export const LINUX_DEPLOY_PACKAGES = ["arkfix", "offpc", "livemods", "ark-panel", "modharness"] as const;

function stripTomlComment(line: string): string {
  let inSingle = false;
  let inDouble = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (ch === "'" && !inDouble) inSingle = !inSingle;
    else if (ch === '"' && !inSingle && line[i - 1] !== "\\") inDouble = !inDouble;
    else if (ch === "#" && !inSingle && !inDouble) return line.slice(0, i);
  }
  return line;
}

function parseTomlStringArray(raw: string): string[] {
  const out: string[] = [];
  const re = /"([^"]*)"|'([^']*)'/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(raw)) !== null) {
    out.push(m[1] ?? m[2]);
  }
  return out;
}

/** Parses `[workspace] members = [...]` from root `Cargo.toml` (supports single-line and multi-line arrays). */
export function parseWorkspaceMembers(toml: string): string[] {
  let inWorkspace = false;
  let collecting = false;
  let buf = "";

  for (const rawLine of toml.split(/\r?\n/)) {
    const line = stripTomlComment(rawLine).trim();
    if (!line) continue;
    if (line.startsWith("[")) {
      if (collecting) break;
      inWorkspace = line === "[workspace]";
      continue;
    }
    if (!inWorkspace) continue;
    if (!collecting) {
      const m = line.match(/^members\s*=\s*(.*)$/);
      if (m) {
        buf = m[1];
        if (buf.includes("]")) return parseTomlStringArray(buf);
        collecting = true;
      }
    } else {
      buf += " " + line;
      if (line.includes("]")) return parseTomlStringArray(buf);
    }
  }
  return collecting ? parseTomlStringArray(buf) : [];
}

/** Canonical repoDir-relative POSIX dir for a path dep (handles `../` escapes to sibling roots like `helpers/`). */
function canonicalDepDir(repoDir: string, fromDirRel: string, depRel: string): string {
  return relative(repoDir, resolve(repoDir, fromDirRel, depRel))
    .replace(/\\/g, "/")
    .replace(/^\.\//, "");
}

/** Parses a single crate's `Cargo.toml` into `CrateMeta` (<0.2 ms per crate). */
export function parseCrateToml(toml: string, relDir: string, repoDir: string): CrateMeta {
  const normDir = relDir.replace(/\\/g, "/").replace(/\/+$/, "");
  const dirName = basename(normDir);
  let section = "";
  let pkg = dirName;
  let libName: string | undefined;
  let crateTypes: string[] = [];
  const bins: string[] = [];
  const localDeps = new Set<string>();
  let directWindowsDep = false;

  const isDepSection = (sec: string) =>
    sec === "dependencies" ||
    sec === "dev-dependencies" ||
    sec === "build-dependencies" ||
    /^target\..+\.(?:dependencies|dev-dependencies|build-dependencies)$/.test(sec);

  for (const rawLine of toml.split(/\r?\n/)) {
    const line = stripTomlComment(rawLine).trim();
    if (!line) continue;
    if (line.startsWith("[[") && line.endsWith("]]")) {
      section = line.slice(2, -2).trim();
      continue;
    }
    if (line.startsWith("[") && line.endsWith("]")) {
      section = line.slice(1, -1).trim();
      continue;
    }

    if (section === "package") {
      const m = line.match(/^name\s*=\s*(?:"([^"]+)"|'([^']+)')/);
      if (m) pkg = m[1] ?? m[2];
    } else if (section === "lib") {
      const nm = line.match(/^name\s*=\s*(?:"([^"]+)"|'([^']+)')/);
      if (nm) libName = nm[1] ?? nm[2];
      const ct = line.match(/^crate-type\s*=\s*(\[.*\])/);
      if (ct) crateTypes = parseTomlStringArray(ct[1]);
    } else if (section === "bin") {
      const nm = line.match(/^name\s*=\s*(?:"([^"]+)"|'([^']+)')/);
      if (nm) bins.push(nm[1] ?? nm[2]);
    } else if (isDepSection(section)) {
      const keyMatch = line.match(/^([A-Za-z0-9_-]+)\s*=/);
      if (keyMatch && (keyMatch[1] === "windows" || keyMatch[1] === "windows-sys")) {
        directWindowsDep = true;
      }
      const pathMatch = line.match(/\bpath\s*=\s*(?:"([^"]+)"|'([^']+)')/);
      if (pathMatch) {
        const depRel = pathMatch[1] ?? pathMatch[2];
        const resolved = canonicalDepDir(repoDir, normDir, depRel.replace(/\\/g, "/"));
        localDeps.add(resolved);
      }
    } else if (section.startsWith("dependencies.") || section.startsWith("dev-dependencies.") || section.startsWith("build-dependencies.")) {
      const depKey = section.split(".").pop() ?? "";
      if (depKey === "windows" || depKey === "windows-sys") directWindowsDep = true;
      const pathMatch = line.match(/^path\s*=\s*(?:"([^"]+)"|'([^']+)')/);
      if (pathMatch) {
        const depRel = pathMatch[1] ?? pathMatch[2];
        const resolved = canonicalDepDir(repoDir, normDir, depRel.replace(/\\/g, "/"));
        localDeps.add(resolved);
      }
    }
  }

  // Detect implicit binaries in `src/bin/*.rs` and implicit lib `src/lib.rs`.
  const crateAbs = join(repoDir, normDir);
  if (!libName && existsSync(join(crateAbs, "src", "lib.rs"))) {
    libName = pkg.replace(/-/g, "_");
  }
  // Cargo's implicit binary: `src/main.rs` builds a bin named after the package when no `[[bin]]` is declared.
  if (bins.length === 0 && existsSync(join(crateAbs, "src", "main.rs"))) {
    bins.push(pkg);
  }
  const srcBinDir = join(crateAbs, "src", "bin");
  if (existsSync(srcBinDir)) {
    try {
      for (const ent of readdirSync(srcBinDir, { withFileTypes: true })) {
        if (ent.isFile() && ent.name.endsWith(".rs")) {
          const stem = ent.name.slice(0, -3);
          if (!bins.includes(stem)) bins.push(stem);
        }
      }
    } catch {}
  }

  return {
    pkg,
    dir: normDir,
    dirName,
    libName,
    crateTypes,
    bins,
    localDeps: [...localDeps],
    directWindowsDep,
    assets: includedAssets(normDir, repoDir),
  };
}

/**
 * Discovers all workspace crates and their local path dependency graph from root `Cargo.toml`
 * (or falls back to scanning `crates/<crate>/Cargo.toml` in minimal fixtures without a root manifest).
 */
export function discoverWorkspace(repoDir = REPO): WorkspaceGraph {
  const rootTomlPath = join(repoDir, "Cargo.toml");
  let memberDirs: string[] = [];
  if (existsSync(rootTomlPath)) {
    memberDirs = parseWorkspaceMembers(readFileSync(rootTomlPath, "utf8"));
  }
  if (memberDirs.length === 0) {
    const cratesRoot = join(repoDir, "crates");
    if (existsSync(cratesRoot)) {
      for (const ent of readdirSync(cratesRoot, { withFileTypes: true })) {
        if (ent.isDirectory() && existsSync(join(cratesRoot, ent.name, "Cargo.toml"))) {
          memberDirs.push(`crates/${ent.name}`);
        }
      }
      memberDirs.sort();
    }
  }

  const members: CrateMeta[] = [];
  const byDir = new Map<string, CrateMeta>();
  const byName = new Map<string, CrateMeta>();

  for (const rel of memberDirs) {
    const norm = rel.replace(/\\/g, "/").replace(/\/+$/, "");
    const tomlPath = join(repoDir, norm, "Cargo.toml");
    if (!existsSync(tomlPath)) continue;
    const meta = parseCrateToml(readFileSync(tomlPath, "utf8"), norm, repoDir);
    members.push(meta);
    byDir.set(meta.dir, meta);
    byName.set(meta.pkg, meta);
    if (!byName.has(meta.dirName)) byName.set(meta.dirName, meta);
  }

  const standalone: CrateMeta[] = [];
  const cratesRoot = join(repoDir, "crates");
  if (existsSync(cratesRoot)) {
    for (const ent of readdirSync(cratesRoot, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
      const rel = `crates/${ent.name}`;
      const tomlPath = join(cratesRoot, ent.name, "Cargo.toml");
      if (!ent.isDirectory() || byDir.has(rel) || !existsSync(tomlPath)) continue;
      const toml = readFileSync(tomlPath, "utf8");
      if (!/^\s*\[workspace\]\s*$/m.test(toml)) continue;
      const meta = { ...parseCrateToml(toml, rel, repoDir), standalone: true };
      standalone.push(meta);
      byDir.set(meta.dir, meta);
      if (!byName.has(meta.pkg)) byName.set(meta.pkg, meta);
      if (!byName.has(meta.dirName)) byName.set(meta.dirName, meta);
    }
  }

  // External sibling-root crates (e.g. `../helpers/ark-metrics`, `../games/evolved/arkpdb`)
  // reached via `path = "../../../..."` deps escaping this workspace root: register them
  // (BFS over localDeps) so transitive closures and by-name target specs still find them.
  const externalQueue: string[] = [];
  const enqueueExternal = (deps: string[]) => {
    for (const dep of deps) {
      if (dep.startsWith("../") && !byDir.has(dep) && !externalQueue.includes(dep)) externalQueue.push(dep);
    }
  };
  for (const m of members) enqueueExternal(m.localDeps);
  while (externalQueue.length > 0) {
    const dep = externalQueue.shift()!;
    if (byDir.has(dep)) continue;
    const tomlPath = join(repoDir, dep, "Cargo.toml");
    if (!existsSync(tomlPath)) continue;
    const meta = parseCrateToml(readFileSync(tomlPath, "utf8"), dep, repoDir);
    members.push(meta);
    byDir.set(meta.dir, meta);
    if (!byName.has(meta.pkg)) byName.set(meta.pkg, meta);
    if (!byName.has(meta.dirName)) byName.set(meta.dirName, meta);
    enqueueExternal(meta.localDeps);
  }

  // Repo-root workspace members nothing here depends on (ark-package, ark-save): `vps build/test
  // ark-package` said "did not match any packages" and workers wrote their own remote builders (Dec 14).
  const rootToml = join(repoDir, "..", "Cargo.toml");
  if (existsSync(rootToml)) {
    for (const m of parseWorkspaceMembers(readFileSync(rootToml, "utf8"))) {
      const dep = `../${m.replace(/\\/g, "/").replace(/\/+$/, "")}`;
      if (byDir.has(dep) || !existsSync(join(repoDir, dep, "Cargo.toml"))) continue;
      const meta = { ...parseCrateToml(readFileSync(join(repoDir, dep, "Cargo.toml"), "utf8"), dep, repoDir), rootOnly: true };
      members.push(meta);
      byDir.set(meta.dir, meta);
      if (!byName.has(meta.pkg)) byName.set(meta.pkg, meta);
      if (!byName.has(meta.dirName)) byName.set(meta.dirName, meta);
    }
    // A root-only crate's own path deps that no ark-render crate reached (ue-archive under ark-save).
    for (const m of [...members.filter((x) => x.rootOnly)]) {
      for (const dep of m.localDeps) {
        if (byDir.has(dep) || !existsSync(join(repoDir, dep, "Cargo.toml"))) continue;
        const meta = { ...parseCrateToml(readFileSync(join(repoDir, dep, "Cargo.toml"), "utf8"), dep, repoDir), rootOnly: true };
        members.push(meta);
        byDir.set(meta.dir, meta);
        if (!byName.has(meta.pkg)) byName.set(meta.pkg, meta);
      }
    }
  }

  return { members, standalone, byDir, byName };
}

/** Collects `roots` plus every transitive local `path = "..."` dependency in stable topological order. */
export function collectTransitiveDeps(graph: WorkspaceGraph, rootDirs: string[]): CrateMeta[] {
  const visited = new Set<string>();
  const out: CrateMeta[] = [];

  const visit = (dir: string) => {
    if (visited.has(dir)) return;
    visited.add(dir);
    const meta = graph.byDir.get(dir);
    if (!meta) return;
    for (const dep of meta.localDeps) visit(dep);
    out.push(meta);
  };

  for (const d of rootDirs) visit(d);
  return out;
}

/** True when `crate` directly or transitively depends on `windows` or `windows-sys`. */
export function isWindowsOnlyCrate(graph: WorkspaceGraph, meta: CrateMeta): boolean {
  const closure = collectTransitiveDeps(graph, [meta.dir]);
  return closure.some((c) => c.directWindowsDep);
}

/** Returns expected compiled artifact filenames for a crate (`.dll`/`.so` for cdylib, binary name for `[[bin]]`). */
export function crateArtifacts(meta: CrateMeta, isWindows: boolean): Array<{ pkg: string; file: string }> {
  const out: Array<{ pkg: string; file: string }> = [];
  if (meta.crateTypes.includes("cdylib")) {
    const stem = meta.libName || meta.pkg.replace(/-/g, "_");
    out.push({ pkg: meta.pkg, file: isWindows ? `${stem}.dll` : `lib${stem}.so` });
  }
  for (const b of meta.bins) {
    out.push({ pkg: meta.pkg, file: isWindows ? `${b}.exe` : b });
  }
  return out;
}

/** Maps test binary stems (e.g. `d3d11`, `ark_payload`, `ark`) back to their Cargo package name. */
export function testBinPackageMap(metas: CrateMeta[]): Record<string, string> {
  const map: Record<string, string> = {};
  for (const m of metas) {
    if (m.libName) map[m.libName] = m.pkg;
    map[m.pkg.replace(/-/g, "_")] = m.pkg;
    for (const b of m.bins) map[b] = m.pkg;
  }
  return map;
}

/** Syncable source/manifest/asset paths for a crate directory. */
export function pathsForCrate(meta: CrateMeta): string[] {
  const paths = [
    `${meta.dir}/Cargo.toml`,
    `${meta.dir}/build.rs`,
    `${meta.dir}/src`,
    `${meta.dir}/tests`,
    `${meta.dir}/examples`,
    `${meta.dir}/benches`,
  ];
  if (meta.standalone) paths.push(`${meta.dir}/Cargo.lock`);
  const extra = CRATE_EXTRA_PATHS[meta.pkg];
  if (extra) paths.push(...extra);
  if (meta.assets) paths.push(...meta.assets);
  return paths;
}

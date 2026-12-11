#!/usr/bin/env bun
// openark.ts — OpenARK's root CLI, engine selection, and command registry. See docs/CLI.md.
import { copyFileSync, existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, statSync } from "node:fs";
import { homedir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { cmdHandoff, handoffUsage } from "./openark-handoff";

// ---------- symbols ----------

export interface SymbolHit {
  file: string;
  line: number;
  kind: string;
  name: string;
  vis: string;
}

const SYMBOL_RE =
  /^(\s*)(pub(?:\s*\([^)]*\))?)\s+(?:unsafe\s+)?(?:async\s+)?(fn|struct|enum|const|trait|type|static|mod)\s+([A-Za-z0-9_]+)/;

export function parseSymbols(text: string): Array<Omit<SymbolHit, "file">> {
  const hits: Array<Omit<SymbolHit, "file">> = [];
  const lines = text.split(/\r?\n/);
  for (let i = 0; i < lines.length; i++) {
    const m = SYMBOL_RE.exec(lines[i] ?? "");
    if (m) hits.push({ line: i + 1, vis: (m[2] ?? "").trim(), kind: m[3] ?? "", name: m[4] ?? "" });
  }
  return hits;
}

async function rsFiles(targets: string[]): Promise<string[]> {
  const out: string[] = [];
  for (const t of targets) {
    const abs = path.resolve(t);
    if (abs.endsWith(".rs")) {
      if (existsSync(abs)) out.push(abs);
      continue;
    }
    try {
      for await (const rel of new Bun.Glob("**/*.rs").scan({ cwd: abs, onlyFiles: true })) {
        out.push(path.join(abs, rel));
      }
    } catch {
      // missing/unreadable dir — treat as no files
    }
  }
  out.sort();
  return out;
}

export async function scanSymbolsRich(
  targets: string[],
  maxLines = 250,
): Promise<{ hits: SymbolHit[]; files: number; truncated: boolean }> {
  const files = await rsFiles(targets);
  const hits: SymbolHit[] = [];
  let truncated = false;
  for (const f of files) {
    const rel = path.relative(process.cwd(), f).replace(/\\/g, "/");
    for (const h of parseSymbols(await Bun.file(f).text())) {
      if (hits.length >= maxLines) {
        truncated = true;
        break;
      }
      hits.push({ file: rel, ...h });
    }
    if (truncated) break;
  }
  return { hits, files: files.length, truncated };
}

export async function scanSymbols(
  targets: string[],
  maxLines = 250,
): Promise<{ lines: string[]; files: number; truncated: boolean }> {
  const rich = await scanSymbolsRich(targets, maxLines);
  return {
    lines: rich.hits.map((h) => `${h.file}:${h.line} ${h.vis} ${h.kind} ${h.name}`),
    files: rich.files,
    truncated: rich.truncated,
  };
}

// ---------- artifacts ----------

export function artifactRoots(cwd: string = process.cwd()): string[] {
  return [...new Set([path.resolve(cwd), ...Object.values(openarkRoots())])];
}

export function artifactGlobs(root: string, stems: string[], all: boolean): string[] {
  const r = root.replace(/\\/g, "/"); // Bun.Glob needs forward slashes on Windows
  const pats: string[] = [];
  for (const stem of stems) {
    for (const name of [stem, `lib${stem}`]) {
      pats.push(`${r}/target/release/${name}.*`);
      pats.push(`${r}/client/target/release/${name}.*`);
      pats.push(`${r}/crates/*/target/release/${name}.*`);
      pats.push(`${r}/client/crates/*/target/release/${name}.*`);
      if (all) {
        pats.push(`${r}/target/release/deps/${name}.*`);
        pats.push(`${r}/client/target/release/deps/${name}.*`);
      }
    }
  }
  return pats;
}

export interface ArtifactHit {
  file: string;
  ext: string;
  size: number;
  mtimeMs: number;
  sha256: string;
}

export async function findArtifacts(stem: string, all = false, roots = artifactRoots()): Promise<ArtifactHit[]> {
  const stems = [...new Set([stem, stem.replace(/-/g, "_")])];
  const found = new Map<string, ArtifactHit>();
  for (const root of roots) {
    for (const pat of artifactGlobs(root, stems, all)) {
      let rels: string[] = [];
      try {
        for await (const rel of new Bun.Glob(pat).scan({ onlyFiles: true })) rels.push(rel);
      } catch {
        continue; // literal prefix dir missing in this root — normal
      }
      for (const rel of rels) {
        const abs = (path.isAbsolute(rel) ? rel : path.join(root, rel)).replace(/\//g, path.sep);
        let st: ReturnType<typeof statSync>;
        try {
          st = statSync(abs);
        } catch {
          continue;
        }
        const ext = path.extname(abs).slice(1).toLowerCase();
        if (!["dll", "exe", "rlib", "pdb", "so", "dylib"].includes(ext)) continue;
        const prev = found.get(ext);
        if (prev && !all) continue;
        const key = all ? abs : ext;
        const hasher = new Bun.CryptoHasher("sha256");
        hasher.update(await Bun.file(abs).arrayBuffer());
        const hit: ArtifactHit = {
          file: abs,
          ext,
          size: st.size,
          mtimeMs: st.mtimeMs,
          sha256: hasher.digest("hex").slice(0, 12),
        };
        if (all) found.set(key, hit);
        else if (!prev || hit.mtimeMs > prev.mtimeMs) found.set(key, hit);
      }
    }
  }
  return [...found.values()].sort((a, b) => b.mtimeMs - a.mtimeMs);
}

export function humanSize(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${(n / (1024 * 1024)).toFixed(2)} MiB`;
}

// ---------- verify ----------

export interface CargoSummary {
  ok: boolean;
  testResults: string[];
  errors: string[];
  failedTests: string[];
  warnings: number;
}

export function summarizeCargoOutput(out: string): CargoSummary {
  const lines = out.split(/\r?\n/);
  const testResults = lines.filter((l) => /test result:/.test(l)).map((l) => l.trim());
  const failedTests = lines.filter((l) => /^test .* FAILED$/.test(l.trim())).map((l) => l.trim());
  const errors: string[] = [];
  for (let i = 0; i < lines.length && errors.length < 20; i++) {
    const l = lines[i] ?? "";
    if (/^error(\[|:)/.test(l)) {
      errors.push(l.trim());
      const next = (lines[i + 1] ?? "").trim();
      if (/^-->/.test(next)) errors.push(next);
    }
  }
  const warnings = lines.filter((l) => /^warning(\[|:)/.test(l)).length;
  const ok = errors.length === 0 && !testResults.some((t) => /FAILED/.test(t)) && failedTests.length === 0;
  return { ok, testResults, errors, failedTests, warnings };
}

export function verifyCommands(
  manifestPath: string,
  opts: { xwin: boolean; local: boolean; cwd: string },
): string[][] {
  const rel = path.relative(opts.cwd, manifestPath).replace(/\\/g, "/");
  const cargoTest = ["cargo", "test", "--manifest-path", rel || manifestPath];
  const cargoXwin = ["cargo", "xwin", "check", "--manifest-path", rel || manifestPath, "--target", "x86_64-pc-windows-msvc", "--tests"];
  const seq = opts.xwin ? [cargoTest, cargoXwin] : [cargoTest];
  if (opts.local) return seq;
  // Baked-in working syntax (discovered the hard way by 3 subagents on 2026-12-10).
  // The cross= need gates ONLY the xwin step — plain cargo test must not carry it,
  // or the fleet refuses/degrades the run when no cross worker is free.
  return seq.map((argv) => {
    const need = argv.includes("xwin") ? ["--need", "cross=x86_64-pc-windows-msvc"] : [];
    return ["compute", "run", "--no-paid", ...need, "--", "env", "RUSTFLAGS=-D warnings", ...argv];
  });
}

export async function resolveManifest(arg: string, cwd: string = process.cwd(), engineRoot?: string): Promise<{ manifest: string; pkg: string } | null> {
  const abs = path.resolve(cwd, arg);
  const candidates: string[] = [];
  if (existsSync(abs) && abs.endsWith(".toml")) candidates.push(abs);
  else if (existsSync(path.join(abs, "Cargo.toml"))) candidates.push(path.join(abs, "Cargo.toml"));
  else if (existsSync(path.join(abs, "src"))) candidates.push(path.join(abs, "Cargo.toml"));
  if (!candidates.length) {
    for (const root of engineRoot ? [engineRoot] : artifactRoots(cwd)) {
      for (const pat of ["crates/*/Cargo.toml", "client/crates/*/Cargo.toml", "client/Cargo.toml", "Cargo.toml"]) {
        try {
          for await (const rel of new Bun.Glob(pat).scan({ cwd: root, onlyFiles: true })) {
            candidates.push(path.join(root, rel));
          }
        } catch {
          // pattern root missing in this repo — skip
        }
      }
    }
  }
  for (const toml of candidates) {
    if (engineRoot && !underRoot(engineRoot, toml)) continue;
    if (!existsSync(toml)) continue;
    const text = await Bun.file(toml).text();
    const m = /^name\s*=\s*"([^"]+)"/m.exec(text);
    const pkg = m?.[1] ?? path.basename(path.dirname(toml));
    if (arg === pkg || path.resolve(cwd, arg) === path.dirname(toml) || toml === abs) {
      return { manifest: toml, pkg };
    }
  }
  return null;
}

async function runCapture(argv: string[], cwd: string): Promise<{ code: number; out: string }> {
  const proc = Bun.spawn(argv, { cwd, stdout: "pipe", stderr: "pipe" });
  const [so, se, code] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { code, out: `${so}\n${se}` };
}

async function runCaptureTimeout(argv: string[], timeoutMs: number): Promise<{ code: number; out: string }> {
  const proc = Bun.spawn(argv, { stdout: "pipe", stderr: "pipe" });
  const timer = setTimeout(() => {
    try {
      proc.kill();
    } catch {
      // already exited
    }
  }, timeoutMs);
  try {
    const [so, se, code] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text(), proc.exited]);
    return { code, out: `${so}\n${se}` };
  } finally {
    clearTimeout(timer);
  }
}

// ---------- search (replaces rg/Select-String/grep fragmentation: 466 calls on 2026-12-10) ----------

export interface SearchHit {
  file: string;
  line: number;
  text: string;
}

const SEARCH_EXTS = new Set([".rs", ".ts", ".mts", ".cts", ".js", ".mjs", ".toml", ".md", ".json", ".wgsl", ".c", ".h", ".cpp"]);
const SEARCH_SKIP_DIRS = new Set(["target", "node_modules", ".git", "dist", ".runs", ".t3"]);

export function compileSearch(pattern: string): RegExp {
  try {
    return new RegExp(pattern);
  } catch {
    return new RegExp(pattern.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  }
}

export function findMatchesInText(file: string, text: string, pattern: string, max: number): SearchHit[] {
  const re = compileSearch(pattern);
  const hits: SearchHit[] = [];
  const lines = text.split(/\r?\n/);
  for (let i = 0; i < lines.length && hits.length < max; i++) {
    const line = lines[i] ?? "";
    if (re.test(line)) hits.push({ file, line: i + 1, text: line.trim().slice(0, 180) });
  }
  return hits;
}

async function collectSearchFiles(targets: string[]): Promise<string[]> {
  const out: string[] = [];
  const walk = async (p: string): Promise<void> => {
    let entries: import("node:fs").Dirent[];
    try {
      const { readdirSync } = await import("node:fs");
      entries = readdirSync(p, { withFileTypes: true });
    } catch {
      return;
    }
    for (const e of entries) {
      const full = path.join(p, e.name);
      if (e.isDirectory()) {
        if (!SEARCH_SKIP_DIRS.has(e.name)) await walk(full);
      } else if (SEARCH_EXTS.has(path.extname(e.name).toLowerCase())) {
        out.push(full);
      }
    }
  };
  for (const t of targets) {
    const abs = path.resolve(t);
    if (!existsSync(abs)) continue;
    if (abs.endsWith(path.sep) || !/\.[a-z0-9]+$/i.test(abs)) await walk(abs);
    else out.push(abs);
  }
  out.sort();
  return out;
}

export async function searchPaths(pattern: string, targets: string[], max: number): Promise<{ hits: SearchHit[]; files: number; truncated: boolean }> {
  const files = await collectSearchFiles(targets);
  const hits: SearchHit[] = [];
  let truncated = false;
  for (const f of files) {
    let st: import("node:fs").Stats;
    try {
      const { statSync: ss } = await import("node:fs");
      st = ss(f);
    } catch {
      continue;
    }
    if (st.size > 512 * 1024) continue;
    const text = await Bun.file(f).text();
    if (text.slice(0, 2048).includes("\0")) continue; // binary sniff
    const rel = path.relative(process.cwd(), f).replace(/\\/g, "/");
    for (const h of findMatchesInText(rel, text, pattern, max - hits.length)) {
      hits.push(h);
      if (hits.length >= max) {
        truncated = true;
        break;
      }
    }
    if (truncated) break;
  }
  return { hits, files: files.length, truncated };
}

// ---------- env (replaces ssh/which/compute-status probe chains: 64+101+25 calls on 2026-12-10) ----------

export interface EnvFacts {
  platform: string;
  arch: string;
  bun: string | null;
  cwd: string;
  repos: Record<RepoId, string | null>;
  which: Record<string, string | null>;
  computeStatus: string[] | { error: string };
  gpu: string | null;
  remote?: string[] | { error: string };
}

export async function collectEnv(remote: boolean): Promise<EnvFacts> {
  const roots = openarkRoots();
  const which: Record<string, string | null> = {};
  for (const name of ["bun", "cargo", "compute", "ssh", "rg", "git"]) {
    which[name] = Bun.which(name);
  }
  let computeStatus: EnvFacts["computeStatus"] = { error: "compute not on PATH" };
  if (which.compute) {
    const r = await runCaptureTimeout([which.compute, "status", "--fast"], 20_000).catch((e) => ({ code: -1, out: String(e) }));
    computeStatus = r.out.split(/\r?\n/).map((l) => l.trim()).filter(Boolean).slice(0, 6);
    if (!computeStatus.length) computeStatus = { error: `compute status exited ${r.code} with no output` };
  }
  let gpu: string | null = null;
  if (which["nvidia-smi"] || Bun.which("nvidia-smi")) {
    const r = await runCaptureTimeout(["nvidia-smi", "--query-gpu=name,utilization.gpu,memory.used,memory.total", "--format=csv,noheader"], 10_000).catch(() => null);
    gpu = r ? (r.out.split(/\r?\n/).find(Boolean)?.trim() ?? null) : null;
  }
  let remoteFacts: EnvFacts["remote"];
  if (remote) {
    if (!which.ssh) remoteFacts = { error: "ssh not on PATH" };
    else {
      // NOTE: there is no `dev-box` ssh alias on this PC (probes to it always
      // DNS-fail — a top repeated failure); the real alias is `ark`.
      const r = await runCaptureTimeout([which.ssh, "ark", "hostname; which cargo cargo-xwin spirv-val; ls /usr/share/vulkan/icd.d/lvp_icd.json 2>/dev/null; echo ok"], 30_000).catch((e) => ({ code: -1, out: String(e) }));
      const lines = r.out.split(/\r?\n/).map((l) => l.trim()).filter(Boolean).slice(0, 8);
      remoteFacts = lines.length ? lines : { error: `ssh ark exited ${r.code}: ${r.out.slice(0, 160)}` };
    }
  }
  return {
    platform: process.platform,
    arch: process.arch,
    bun: process.versions.bun ?? null,
    cwd: process.cwd(),
    repos: { asa: roots.asa ?? null, ark: roots.ark ?? null },
    which,
    computeStatus,
    gpu,
    ...(remoteFacts !== undefined ? { remote: remoteFacts } : {}),
  };
}

// ---------- registry (delegations to existing tools) ----------

export type RepoId = "asa" | "ark";

export interface Delegation {
  name: string;
  group: string;
  blurb: string;
  /** repo -> script path relative to that repo root (either-repo commands list both) */
  script?: Partial<Record<RepoId, string>>;
  /** argv prefix inserted before user args (e.g. ark ship lives under vps.ts ship) */
  prefix?: string[];
  /** built binary relative path in its repo (pdb/tool) */
  bin?: { repo: RepoId; path: string };
}

export const REGISTRY: Delegation[] = [
  // build & check
  { name: "check", group: "build", blurb: "full offline gate (tests + tsc + repo-check)", script: { asa: "tools/check.ts", ark: "tools/check.ts" } },
  { name: "manifest", group: "build", blurb: "ASA build manifest + index (<1s warm)", script: { asa: "tools/manifest.ts" } },
  // run & prove
  { name: "grind", group: "run", blurb: "6-cell perf matrix runner + ledger", script: { asa: "tools/grind.ts", ark: "tools/grind.ts" } },
  { name: "bench", group: "run", blurb: "boot/measure server or client bench", script: { asa: "tools/bench.ts", ark: "tools/bench/run.ts" } },
  { name: "perf", group: "run", blurb: "1-command client perf diff + audits", script: { asa: "tools/perf.ts" } },
  { name: "parity", group: "run", blurb: "shared strict pixel comparison (ark-render-lint check)", bin: { repo: "asa", path: "target/release/ark-render-lint" }, prefix: ["check", "--strict"] },
  { name: "prove", group: "run", blurb: "renderer proof (capture DXIL passes, pixel gate)", script: { asa: "client/crates/asa-client-prof/prove-renderer.ts" } },
  { name: "play", group: "run", blurb: "guarded interactive play launcher", script: { asa: "tools/play.ts" } },
  { name: "pulse", group: "run", blurb: "lead snapshot: git, installs, procs, compute", script: { asa: "tools/pulse.ts" } },
  { name: "recon", group: "run", blurb: "inspect server exe PE/UE5/paks", script: { asa: "tools/recon.ts" } },
  // server & live
  { name: "vps", group: "server", blurb: "ASE cluster/host operations (build/test/ship/...)", script: { ark: "tools/vps.ts" } },
  { name: "server", group: "server", blurb: "ASA dedicated server + modsync manager", script: { asa: "tools/vps-asa.ts" } },
  { name: "ship", group: "server", blurb: "ship payloads live (asa: ship.ts, ark: vps.ts ship)", script: { asa: "tools/ship.ts", ark: "tools/vps.ts" }, prefix: [] },
  { name: "rcon", group: "server", blurb: "direct RCON to a dedicated server", script: { asa: "tools/rcon.ts" } },
  { name: "save", group: "server", blurb: "inspect a .ark save file", script: { asa: "tools/inspect-save.ts" } },
  { name: "setup-server", group: "server", blurb: "download/validate ASA server via SteamCMD", script: { asa: "tools/setup-server.ts" } },
  { name: "ram", group: "server", blurb: "server RAM audit + heap profiles", script: { ark: "tools/ram-audit.ts" } },
  { name: "issues", group: "server", blurb: "structured issue ledger + log scanner", script: { asa: "tools/issues.ts" } },
  // package & install
  { name: "thin", group: "package", blurb: "thin-client installer: pack/setup (asa or ase)", script: { asa: "tools/install-thin.ts", ark: "tools/install-ase-thin.ts" } },
  { name: "patcher", group: "package", blurb: "ark-patcher packager + release zip", script: { asa: "tools/pack-patcher.ts" } },
  { name: "live", group: "package", blurb: "ark-live hot-reload/mod-sync packager + prover", script: { asa: "tools/pack-live.ts" } },
  { name: "publish-dll", group: "package", blurb: "sign + publish client loader/payload DLLs", script: { ark: "tools/publish-client-dll.ts" } },
  { name: "seed", group: "package", blurb: "ASE thin seed (minimal Steam depot fetch)", script: { ark: "tools/ase-thin-seed.ts" } },
  // data & binaries
  { name: "assets", group: "data", blurb: "cooked asset catalog/search/export", script: { ark: "tools/ark-assets.ts" } },
  { name: "sdk", group: "data", blurb: "ARK SDK/binary index CLI (client+server+linux)", script: { ark: "tools/ark-sdk.ts" } },
  { name: "maps", group: "data", blurb: "rectified map PNG art generation/upload", script: { ark: "tools/gen-map-art.ts" } },
  { name: "panel-data", group: "data", blurb: "panel settings audit (game exe vs settings.json)", script: { ark: "tools/gen-panel-data.ts" } },
  { name: "pdb", group: "data", blurb: "pdbscan: symbol/class/vtable/xref queries", bin: { repo: "ark", path: "target/release/pdbscan" } },
  { name: "tool", group: "data", blurb: "asatool: index/lint/verify ASA binaries", bin: { repo: "asa", path: "target/release/asatool" } },
  // meta & setup
  { name: "setup-worktree", group: "meta", blurb: "worktree bootstrap (links, junctions, cache)", script: { ark: "tools/worktree-setup.ts" } },
  { name: "timeacct", group: "meta", blurb: "agent wall-time accounting from transcripts", script: { ark: "tools/timeacct.ts" } },
  { name: "users-see", group: "meta", blurb: "enforce 'Users see:' line on UI/gameplay changes", script: { ark: "tools/check-users-see.ts" } },
  { name: "usage", group: "meta", blurb: "rank agent tool/command usage + failures from transcripts", script: { asa: "tools/usage.ts" } },
];

const INTERNAL: Record<string, { blurb: string; usage: string }> = {
  commands: { blurb: "list commands and their engine targets", usage: "openark commands [--json]" },
  pack: { blurb: "one-screen brief pack: git + symbols + artifacts for a crate", usage: "openark pack <crate|path> [--engine=asa|ase] [--json]" },
  handoff: { blurb: "current track and saved worktree handoff", usage: handoffUsage },
  symbols: { blurb: "pub fn/struct/enum/const map for .rs files", usage: "openark symbols <path...> [--max=N] [--json]" },
  files: { blurb: ".rs files + line counts", usage: "openark files <path> [--json]" },
  artifacts: { blurb: "newest built dll/exe/rlib/pdb by stem (+sha256)", usage: "openark artifacts <stem> [--engine=asa|ase] [--all] [--json]" },
  verify: { blurb: "remote cargo test (+xwin) for one crate, summary only", usage: "openark verify <crate|path> [--engine=asa|ase] [--xwin] [--local] [--dry-run] [--json]" },
  search: { blurb: "capped regex search over repo files (one dialect for rg/grep/Select-String)", usage: "openark search <pattern> [path...] [--max=N] [--files] [--json]" },
  env: { blurb: "local + compute + GPU (+ optional dev-box) environment facts, one call", usage: "openark env [--remote] [--json]" },
  "prune-worktrees": { blurb: "fail-closed pruner for clean, merged worktrees (+branches); dry-run by default", usage: "openark prune-worktrees [--dry-run|--apply] [--min-age-min <N>] [--branch <name>] [--json]" },
  "fast-check": { blurb: "canonical --lib cargo checks (warnings=deny workspaces, never toggles RUSTFLAGS)", usage: "openark fast-check [--remote] [--dry-run] [--json]" },
  release: { blurb: "preview or trigger the GitHub Release workflow (tag + OpenARK.exe); dry-run mutates nothing", usage: "openark release [--bump patch|minor] [--dry-run] [--rehearsal] [--json]" },
  "build-live-dlls": { blurb: "build the cutover (default) or --real-shader live DLLs+exe set (host MSVC, no --target); fail-closed on missing outputs", usage: "openark build-live-dlls [--cutover|--real-shader] [--dry-run] [--seed-from <mainRoot>] [--json]" },
  "north-star-check": { blurb: "fail-closed lint of the NORTH_STAR.md 200+ FPS contract (workspace members + render-dev.ts)", usage: "openark north-star-check [--json]" },
};

export function openarkRoots(fromFile: string = import.meta.url): Partial<Record<RepoId, string>> {
  const root = fileURLToPath(new URL("../", fromFile));
  const out: Partial<Record<RepoId, string>> = {};
  for (const id of ["asa", "ark"] as RepoId[]) {
    const dir = path.join(root, id === "asa" ? "asa-render" : "ark-render");
    if (existsSync(dir)) out[id] = dir;
  }
  return out;
}

function underRoot(root: string, file: string): boolean {
  const rel = path.relative(root, file);
  return rel !== ".." && !rel.startsWith(`..${path.sep}`) && !path.isAbsolute(rel);
}

function cwdRepoId(roots: Partial<Record<RepoId, string>>, cwd: string = process.cwd()): RepoId | null {
  for (const id of ["asa", "ark"] as RepoId[]) {
    const r = roots[id];
    if (r && underRoot(r, cwd)) return id;
  }
  return null;
}

export function pickRepo(
  entry: Delegation,
  roots: Partial<Record<RepoId, string>>,
  flag: RepoId | null,
  cwd: string = process.cwd(),
): RepoId | null {
  const available = (["asa", "ark"] as RepoId[]).filter(
    (id) => roots[id] && (entry.script?.[id] || entry.bin?.repo === id),
  );
  if (!available.length) return null;
  if (flag) return available.includes(flag) ? flag : null;
  const fromCwd = cwdRepoId(roots, cwd);
  if (fromCwd && available.includes(fromCwd)) return fromCwd;
  return available[0] ?? null;
}

function readDispatchFlags(args: string[]) {
  const rest: string[] = [];
  let repo: RepoId | null = null;
  let dryRun = false;
  let help = false;
  const json = args.slice(0, args.includes("--") ? args.indexOf("--") : undefined).includes("--json");
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--") {
      return { repo, dryRun, help, json, rest: rest.concat(args.slice(i + 1)) };
    }
    const selector = /^(--engine|--repo)(?:=(.*))?$/.exec(arg);
    if (selector) {
      const value = selector[2] ?? args[++i];
      const alternate = selector[1] === "--engine" ? "ase" : "ark";
      const selected = value === "asa" ? "asa" : value === alternate ? "ark" : null;
      if (!selected) throw new Error(`expected ${selector[1]}=asa|${alternate}`);
      if (repo && repo !== selected) throw new Error("conflicting engine flags");
      repo = selected;
    } else if (arg === "--dry-run") dryRun = true;
    else if (arg === "--help" || arg === "-h") help = true;
    else rest.push(arg);
  }
  return { repo, dryRun, help, json, rest };
}

function commandError(message: string, json: boolean, code = 2): number {
  if (json) console.log(JSON.stringify({ error: message }));
  else console.error(`openark: ${message}`);
  return code;
}

function engineName(repo: RepoId) {
  return repo === "ark" ? "ase" : "asa";
}

async function delegate(entry: Delegation, flags: ReturnType<typeof readDispatchFlags>): Promise<number> {
  const { repo: flagRepo, rest, dryRun, help, json } = flags;
  const roots = openarkRoots();
  const repo = pickRepo(entry, roots, flagRepo);
  if (!repo || !roots[repo]) {
    const selected = flagRepo ? ` for engine ${engineName(flagRepo)}` : "";
    return commandError(`no ${entry.name} implementation${selected}`, json);
  }
  const root = roots[repo];
  const prefix = entry.name === "ship" && repo === "ark" ? ["ship"] : (entry.prefix ?? []);
  const target = entry.bin
    ? path.join(root, entry.bin.path) + (process.platform === "win32" ? ".exe" : "")
    : path.join(root, entry.script![repo]!);
  const cwd = entry.name === "parity" ? process.cwd() : root;
  const executable = entry.bin ? [target] : [process.execPath, target];
  const argv = [...executable, ...prefix, ...rest];
  if (help || dryRun) {
    const details = { command: entry.name, engine: engineName(repo), cwd, argv };
    if (json) console.log(JSON.stringify(details, null, 1));
    else if (help) console.log(`Usage: openark ${entry.name} [--engine=asa|ase] [--dry-run] [args...]
${entry.blurb}
Target: ${target}
Working directory: ${cwd}
Engine-specific arguments: docs/CLI.md`);
    else console.log(`cwd: ${cwd}\nargv: ${JSON.stringify(argv)}`);
    return 0;
  }
  if (!existsSync(target)) {
    const reason = entry.bin ? "binary not built" : "script missing";
    return commandError(`${entry.name}: ${reason}: ${target}`, json);
  }
  const proc = Bun.spawn(argv, { cwd, stdout: "inherit", stderr: "inherit", stdin: "inherit" });
  return proc.exited;
}

// ---------- internal subcommands ----------

function wantsJson(args: string[]): boolean {
  return args.includes("--json");
}

async function cmdSymbols(args: string[]): Promise<number> {
  const max = Number(args.find((a) => a.startsWith("--max="))?.slice(6) ?? 250);
  const targets = args.filter((a) => !a.startsWith("--"));
  if (!targets.length) {
    console.log(`usage: ${INTERNAL.symbols?.usage}`);
    return 2;
  }
  const rich = await scanSymbolsRich(targets, Number.isFinite(max) ? max : 250);
  if (wantsJson(args)) {
    console.log(JSON.stringify({ symbols: rich.hits, files: rich.files, truncated: rich.truncated }, null, 1));
    return 0;
  }
  for (const h of rich.hits) console.log(`${h.file}:${h.line} ${h.vis} ${h.kind} ${h.name}`);
  console.log(`# ${rich.hits.length} symbols in ${rich.files} files${rich.truncated ? " (truncated)" : ""}`);
  return 0;
}

async function cmdFiles(args: string[]): Promise<number> {
  const targets = args.filter((a) => !a.startsWith("--"));
  const files = await rsFiles(targets.length ? targets : ["."]);
  const rows: Array<{ path: string; lines: number }> = [];
  for (const f of files) {
    const text = await Bun.file(f).text();
    rows.push({ path: path.relative(process.cwd(), f).replace(/\\/g, "/"), lines: text.split(/\r?\n/).length });
  }
  rows.sort((a, b) => b.lines - a.lines);
  if (wantsJson(args)) {
    console.log(JSON.stringify(rows.slice(0, 80), null, 1));
    return 0;
  }
  for (const r of rows.slice(0, 80)) console.log(`${String(r.lines).padStart(6)}  ${r.path}`);
  console.log(`# ${rows.length} files`);
  return 0;
}

async function cmdArtifacts(args: string[], root?: string): Promise<number> {
  const all = args.includes("--all");
  const stem = args.find((a) => !a.startsWith("--"));
  if (!stem) {
    console.log(`usage: ${INTERNAL.artifacts?.usage}`);
    return 2;
  }
  const hits = await findArtifacts(stem, all, root ? [root] : undefined);
  if (wantsJson(args)) {
    console.log(JSON.stringify(hits, null, 1));
    return hits.length ? 0 : 1;
  }
  if (!hits.length) {
    console.log(`no artifacts for stem "${stem}" in release roots (try --all)`);
    return 1;
  }
  for (const h of hits) {
    console.log(`${h.file}  ${humanSize(h.size)}  ${new Date(h.mtimeMs).toISOString()}  sha256:${h.sha256}`);
  }
  return 0;
}

async function cmdVerify(args: string[], root?: string): Promise<number> {
  const dry = args.includes("--dry-run");
  const local = args.includes("--local");
  const xwin = args.includes("--xwin");
  const json = wantsJson(args);
  const target = args.find((a) => !a.startsWith("--"));
  if (!target) {
    console.log(`usage: ${INTERNAL.verify?.usage}`);
    return 2;
  }
  const resolved = await resolveManifest(target, process.cwd(), root);
  if (!resolved) {
    console.log(json ? JSON.stringify({ ok: false, error: `cannot resolve manifest for "${target}"` }) : `cannot resolve manifest for "${target}" (tried crates/*/Cargo.toml, client/crates/*/Cargo.toml)`);
    return 2;
  }
  const cmds = verifyCommands(resolved.manifest, { xwin, local, cwd: process.cwd() });
  if (dry) {
    if (json) console.log(JSON.stringify({ cwd: process.cwd(), argv: cmds }, null, 1));
    else for (const c of cmds) console.log(c.join(" "));
    return 0;
  }
  let allOk = true;
  const runs: Array<{ kind: string; code: number; ok: boolean; summary: CargoSummary }> = [];
  for (const argv of cmds) {
    const kind = argv.includes("xwin") ? "xwin" : "test";
    if (!json) console.log(`$ ${argv.join(" ")}`);
    const { code, out } = await runCapture(argv, process.cwd());
    const s = summarizeCargoOutput(out);
    const ok = code === 0 && s.ok;
    allOk = allOk && ok;
    runs.push({ kind, code, ok, summary: s });
    if (!json) {
      console.log(`== ${ok ? "PASS" : "FAIL"} (${argv[0]} ${kind}) warnings=${s.warnings}`);
      for (const t of s.testResults) console.log(`   ${t}`);
      for (const t of s.failedTests.slice(0, 10)) console.log(`   ${t}`);
      for (const e of s.errors) console.log(`   ${e}`);
      if (!ok && !s.errors.length && code !== 0) {
        for (const l of out.split(/\r?\n/).filter(Boolean).slice(-15)) console.log(`   ${l}`);
      }
    }
  }
  if (json) {
    console.log(JSON.stringify({ ok: allOk, pkg: resolved.pkg, manifest: path.relative(process.cwd(), resolved.manifest).replace(/\\/g, "/"), runs }, null, 1));
  } else {
    console.log(allOk ? "VERIFY PASS" : "VERIFY FAIL");
  }
  return allOk ? 0 : 1;
}

async function cmdSearch(args: string[]): Promise<number> {
  const max = Number(args.find((a) => a.startsWith("--max="))?.slice(6) ?? 40);
  const filesOnly = args.includes("--files");
  const json = wantsJson(args);
  const positional = args.filter((a) => !a.startsWith("--"));
  const [pattern, ...paths] = positional;
  if (!pattern) {
    console.log(`usage: ${INTERNAL.search?.usage}`);
    return 2;
  }
  const { hits, files, truncated } = await searchPaths(pattern, paths.length ? paths : ["."], Number.isFinite(max) && max > 0 ? max : 40);
  if (filesOnly) {
    const names = [...new Set(hits.map((h) => h.file))];
    console.log(json ? JSON.stringify({ files: names, matches: hits.length, scanned: files, truncated }, null, 1) : names.join("\n") || "(no matches)");
    return hits.length ? 0 : 1;
  }
  if (json) {
    console.log(JSON.stringify({ matches: hits, scanned: files, truncated }, null, 1));
    return hits.length ? 0 : 1;
  }
  for (const h of hits) console.log(`${h.file}:${h.line} ${h.text}`);
  if (!hits.length) console.log("(no matches)");
  console.log(`# ${hits.length} matches in ${files} files${truncated ? " (capped — raise --max)" : ""}`);
  return hits.length ? 0 : 1;
}

async function cmdEnv(args: string[]): Promise<number> {
  const facts = await collectEnv(args.includes("--remote"));
  if (wantsJson(args)) {
    console.log(JSON.stringify(facts, null, 1));
    return 0;
  }
  console.log(`platform=${facts.platform}/${facts.arch} bun=${facts.bun ?? "?"} cwd=${facts.cwd}`);
  console.log(`repos: asa=${facts.repos.asa ?? "-"} ark=${facts.repos.ark ?? "-"}`);
  for (const [name, p] of Object.entries(facts.which)) console.log(`which ${name}: ${p ?? "NOT FOUND"}`);
  console.log("compute status --fast:");
  if (Array.isArray(facts.computeStatus)) for (const l of facts.computeStatus) console.log(`  ${l}`);
  else console.log(`  unavailable: ${facts.computeStatus.error}`);
  console.log(`gpu: ${facts.gpu ?? "none/unavailable"}`);
  if (facts.remote !== undefined) {
    console.log("ssh ark (dev-box):");
    if (Array.isArray(facts.remote)) for (const l of facts.remote) console.log(`  ${l}`);
    else console.log(`  unavailable: ${facts.remote.error}`);
  }
  return 0;
}

function gitOut(args: string[], cwd: string): string {
  try {
    const r = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
    return new TextDecoder().decode(r.stdout ?? new Uint8Array()).trim();
  } catch {
    return "";
  }
}

async function cmdPack(args: string[], root?: string): Promise<number> {
  const json = wantsJson(args);
  const target = args.find((a) => !a.startsWith("--")) ?? root ?? ".";
  const resolved = await resolveManifest(target, process.cwd(), root);
  const dir = resolved ? path.dirname(resolved.manifest) : path.resolve(target);
  if ((root && !underRoot(root, dir)) || !existsSync(dir) || !statSync(dir).isDirectory()) {
    return commandError(`cannot find crate or directory "${target}" in the selected search scope`, json);
  }
  const pkg = resolved?.pkg ?? path.basename(dir);
  const status = gitOut(["status", "-sb"], dir).split(/\r?\n/).filter(Boolean).slice(0, 16);
  const log = gitOut(["log", "--oneline", "-3"], dir).split(/\r?\n/).filter(Boolean);
  const srcDir = existsSync(path.join(dir, "src")) ? path.join(dir, "src") : dir;
  const sym = await scanSymbolsRich([srcDir], 120);
  const hits = await findArtifacts(pkg, false, root ? [root] : undefined);
  if (json) {
    console.log(JSON.stringify({ pkg, dir: path.relative(process.cwd(), dir).replace(/\\/g, "/") || ".", status, log, symbols: sym.hits, symbolsTruncated: sym.truncated, artifacts: hits }, null, 1));
    return 0;
  }
  console.log(`## pack ${pkg} (${path.relative(process.cwd(), dir).replace(/\\/g, "/") || "."})`);
  if (status.length) console.log(status.join("\n"));
  if (log.length) console.log(log.join("\n"));
  console.log(`## symbols (${sym.hits.length}${sym.truncated ? "+" : ""})`);
  for (const h of sym.hits) console.log(`${h.file}:${h.line} ${h.vis} ${h.kind} ${h.name}`);
  if (!sym.hits.length) console.log("(none)");
  console.log(`## artifacts (${hits.length})`);
  for (const h of hits) console.log(`${path.basename(h.file)}  ${humanSize(h.size)}  sha256:${h.sha256}  ${h.file}`);
  if (!hits.length) console.log(`(none built yet — openark verify ${pkg})`);
  return 0;
}

// ---------- prune-worktrees & fast-check ----------

export interface WorktreeEntry {
  path: string;
  head: string | null;
  /** Short branch name (`refs/heads/` stripped), or null for detached/bare entries. */
  branch: string | null;
  bare: boolean;
  detached: boolean;
  locked: boolean;
  prunableByGit: boolean;
}

/** Parses `git worktree list --porcelain` blocks (blank-line separated). */
export function parseWorktreeListPorcelain(text: string): WorktreeEntry[] {
  const entries: WorktreeEntry[] = [];
  let cur: WorktreeEntry | null = null;
  const flush = () => {
    if (cur) entries.push(cur);
    cur = null;
  };
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trimEnd();
    if (!line) {
      flush();
      continue;
    }
    if (line.startsWith("worktree ")) {
      flush();
      cur = { path: line.slice("worktree ".length).trim(), head: null, branch: null, bare: false, detached: false, locked: false, prunableByGit: false };
    } else if (!cur) {
      continue;
    } else if (line.startsWith("HEAD ")) cur.head = line.slice(5).trim();
    else if (line.startsWith("branch ")) cur.branch = line.slice(7).trim().replace(/^refs\/heads\//, "");
    else if (line === "bare") cur.bare = true;
    else if (line === "detached") cur.detached = true;
    else if (line.startsWith("locked")) cur.locked = true;
    else if (line.startsWith("prunable")) cur.prunableByGit = true;
  }
  flush();
  return entries;
}

/** Parses `git branch --merged <ref>` output into short branch names (strips `*`/`+` markers). */
export function parseMergedBranches(text: string): Set<string> {
  const out = new Set<string>();
  for (const raw of text.split(/\r?\n/)) {
    const name = raw.trim().replace(/^[*+]\s+/, "");
    if (name && !name.startsWith("(")) out.add(name);
  }
  return out;
}

export interface PruneSkip {
  path: string;
  branch: string | null;
  reason: string;
}

function normWorktreePath(p: string): string {
  return path.resolve(p).replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
}

/** Default freshness guard for prune-worktrees: worktrees younger than this are never pruned implicitly. */
export const DEFAULT_MIN_AGE_MIN = 30;

/** Directories skipped when scanning a worktree for its newest file mtime (build/vendor trees dominate and say nothing about agent activity). */
const AGE_SCAN_SKIP_DIRS = new Set([".git", "target", "node_modules", ".runs", ".t3", "dist"]);
const AGE_SCAN_MAX_ENTRIES = 50_000;

/**
 * Newest activity timestamp (ms) in a worktree: the `.git` file/dir mtime plus
 * the newest regular-file mtime outside build/vendor trees. A brand-new
 * worktree has HEAD == main and a clean tree, so without this it looks exactly
 * like a finished merged worktree. Returns null when nothing can be stat'ed
 * (callers must fail closed on null).
 */
export function worktreeLastActivityMs(worktreePath: string): number | null {
  let newest: number | null = null;
  const consider = (ms: number) => {
    if (Number.isFinite(ms) && (newest === null || ms > newest)) newest = ms;
  };
  try {
    consider(lstatSync(path.join(worktreePath, ".git")).mtimeMs);
  } catch {
    // no .git entry — the file scan below may still find activity
  }
  const stack = [worktreePath];
  let scanned = 0;
  while (stack.length && scanned < AGE_SCAN_MAX_ENTRIES) {
    const dir = stack.pop() as string;
    let entries: import("node:fs").Dirent[];
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const e of entries) {
      if (++scanned >= AGE_SCAN_MAX_ENTRIES) break;
      if (e.isDirectory() && AGE_SCAN_SKIP_DIRS.has(e.name)) continue;
      const p = path.join(dir, e.name);
      try {
        const st = lstatSync(p);
        if (st.isDirectory() && !st.isSymbolicLink()) stack.push(p);
        else if (!st.isDirectory()) consider(st.mtimeMs);
      } catch {
        // vanished mid-scan — contributes nothing
      }
    }
  }
  return newest;
}

/** Age of a worktree in ms (`nowMs - lastActivity`), or null when unknown (fail closed). */
export function worktreeAgeMs(worktreePath: string, nowMs: number = Date.now()): number | null {
  const last = worktreeLastActivityMs(worktreePath);
  return last === null ? null : Math.max(0, nowMs - last);
}

export interface PruneWorktreesArgs {
  apply: boolean;
  dryRun: boolean;
  /** Single branch to target (bypasses the freshness guard for that branch only); null = no targeting. */
  branchOnly: string | null;
  minAgeMin: number;
}

/** Parses `prune-worktrees` flags; throws on anything malformed so the caller can fail closed with exit 2. */
export function parsePruneWorktreesArgs(args: string[]): PruneWorktreesArgs {
  const out: PruneWorktreesArgs = { apply: false, dryRun: false, branchOnly: null, minAgeMin: DEFAULT_MIN_AGE_MIN };
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--json" || arg === "--dry-run") {
      if (arg === "--dry-run") out.dryRun = true;
    } else if (arg === "--apply") out.apply = true;
    else if (arg === "--branch" || arg.startsWith("--branch=")) {
      const value = arg === "--branch" ? args[++i] : arg.slice("--branch=".length);
      if (!value || value.startsWith("--")) throw new Error("--branch requires a branch name");
      out.branchOnly = value;
    } else if (arg === "--min-age-min" || arg.startsWith("--min-age-min=")) {
      const raw = arg === "--min-age-min" ? args[++i] : arg.slice("--min-age-min=".length);
      const value = raw === undefined ? NaN : Number(raw);
      if (!Number.isFinite(value) || value < 0) throw new Error(`--min-age-min requires a non-negative number (got "${raw ?? ""}")`);
      out.minAgeMin = value;
    } else throw new Error(`unexpected argument "${arg}"`);
  }
  if (out.apply && out.dryRun) throw new Error("--apply and --dry-run are mutually exclusive");
  return out;
}

/**
 * Fail-closed selection: a worktree is prunable ONLY when it has a branch that
 * `git branch --merged main` reports (HEAD is an ancestor of `main`), its tree
 * is 100% clean, it is unlocked, it is not on branch `main`, and it is neither the main checkout (first
 * porcelain entry / `mainPath`) nor the currently running checkout.
 *
 * Freshness guard: when `minAgeMin`/`minAgeMs` is given, worktrees whose age
 * (per `ageMsOf`, default {@link worktreeAgeMs}) is below the minimum — or
 * whose age is unknown — are skipped as `too-fresh`. A brand-new worktree has
 * HEAD == main and a clean tree before its first edit, so merged+clean alone
 * cannot distinguish it from a finished worktree. The ONE exception: when
 * `branchOnly` explicitly names a branch, that single (still merged+clean)
 * worktree bypasses the freshness guard, and every other branch is skipped
 * as `not targeted branch` — so a Lead can prune one just-merged worktree
 * immediately without ever touching any other running worktree.
 */
export function selectPrunableWorktrees(opts: {
  worktrees: WorktreeEntry[];
  mergedBranches: ReadonlySet<string> | string[];
  mainPath?: string | null;
  currentPath?: string | null;
  isClean: (p: string) => boolean;
  exists?: (p: string) => boolean;
  /** Minimum worktree age in minutes; omit (with `minAgeMs`) to disable the freshness guard. */
  minAgeMin?: number;
  /** Minimum worktree age in ms; takes precedence over `minAgeMin`. */
  minAgeMs?: number;
  /** Age probe per worktree path; null (unknown) fails closed as `too-fresh`. Defaults to {@link worktreeAgeMs}. */
  ageMsOf?: (p: string) => number | null;
  /** Target exactly one branch (see above); null/omit considers every branch. */
  branchOnly?: string | null;
}): { prunable: WorktreeEntry[]; skipped: PruneSkip[] } {
  const merged = opts.mergedBranches instanceof Set ? opts.mergedBranches : new Set(opts.mergedBranches);
  // Probes must fail closed: a throwing/non-boolean/NaN probe result skips the
  // worktree, never crashes selection and never makes it prunable.
  const exists = (p: string): boolean => {
    try { return (opts.exists ?? (() => true))(p) === true; } catch { return false; }
  };
  const isClean = (p: string): boolean => {
    try { return opts.isClean(p) === true; } catch { return false; }
  };
  const ageMsOf = opts.ageMsOf ?? ((p: string) => worktreeAgeMs(p));
  const safeAgeMsOf = (p: string): number | null => {
    try {
      const age = ageMsOf(p);
      return typeof age === "number" && Number.isFinite(age) ? age : null;
    } catch { return null; }
  };
  let minAgeMs = opts.minAgeMs ?? (opts.minAgeMin === undefined ? undefined : opts.minAgeMin * 60_000);
  // NaN min-age (e.g. minAgeMin: NaN) must fail closed, not silently disable the guard.
  if (minAgeMs !== undefined && Number.isNaN(minAgeMs)) minAgeMs = Infinity;
  const branchOnly = opts.branchOnly ?? null;
  const mainNorm = normWorktreePath(opts.mainPath ?? opts.worktrees[0]?.path ?? "");
  const currentNorm = opts.currentPath ? normWorktreePath(opts.currentPath) : null;
  const prunable: WorktreeEntry[] = [];
  const skipped: PruneSkip[] = [];
  for (const w of opts.worktrees) {
    const skip = (reason: string) => skipped.push({ path: w.path, branch: w.branch, reason });
    if (w.bare) skip("bare");
    else if (w.locked) skip("locked");
    else if (!w.branch || w.detached) skip("detached (no branch)");
    else if (normWorktreePath(w.path) === mainNorm) skip("main checkout");
    else if (w.branch === "main") skip("main branch");
    else if (currentNorm && normWorktreePath(w.path) === currentNorm) skip("current checkout");
    else if (branchOnly !== null && w.branch !== branchOnly) skip("not targeted branch");
    else if (!merged.has(w.branch)) skip("unmerged");
    else if (!exists(w.path)) skip("missing");
    else if (!isClean(w.path)) skip("dirty");
    else if (
      minAgeMs !== undefined && minAgeMs > 0 && w.branch !== branchOnly &&
      (() => { const age = safeAgeMsOf(w.path); return age === null || age < minAgeMs; })()
    ) skip("too-fresh");
    else prunable.push(w);
  }
  return { prunable, skipped };
}

/** Recursive byte size; symlinks/junctions are counted by their own size, never followed. */
export function dirSizeBytes(root: string): number {
  let total = 0;
  const stack = [root];
  while (stack.length) {
    const dir = stack.pop() as string;
    let entries: import("node:fs").Dirent[];
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const e of entries) {
      const p = path.join(dir, e.name);
      try {
        const st = lstatSync(p);
        if (st.isSymbolicLink() || !st.isDirectory()) total += st.size;
        else stack.push(p);
      } catch {
        // vanished mid-scan — contributes nothing
      }
    }
  }
  return total;
}

function gitCapture(args: string[], cwd: string): { code: number; out: string } {
  try {
    const r = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
    return { code: r.exitCode ?? 1, out: new TextDecoder().decode(r.stdout ?? new Uint8Array()) };
  } catch (e) {
    return { code: 1, out: String(e) };
  }
}

async function cmdPruneWorktrees(args: string[]): Promise<number> {
  const json = wantsJson(args);
  let parsed: PruneWorktreesArgs;
  try {
    parsed = parsePruneWorktreesArgs(args);
  } catch (e) {
    return commandError(`prune-worktrees: ${(e as Error).message}`, json);
  }
  const { apply, branchOnly, minAgeMin } = parsed;
  const minAgeMs = minAgeMin * 60_000;
  const history = gitCapture(["rev-parse", "--show-toplevel"], process.cwd());
  if (history.code !== 0) return commandError("prune-worktrees: not inside a git checkout", json);
  const repoRoot = history.out.trim();
  const list = gitCapture(["worktree", "list", "--porcelain"], repoRoot);
  if (list.code !== 0) return commandError(`prune-worktrees: git worktree list failed (${list.out.trim().slice(0, 200)})`, json);
  const mergedRun = gitCapture(["branch", "--merged", "main"], repoRoot);
  if (mergedRun.code !== 0) return commandError("prune-worktrees: git branch --merged main failed (no local main branch?) — refusing to guess", json);
  const worktrees = parseWorktreeListPorcelain(list.out);
  const mergedBranches = parseMergedBranches(mergedRun.out);
  const statusOf = (p: string) => gitCapture(["status", "--porcelain"], p);
  const { prunable, skipped } = selectPrunableWorktrees({
    worktrees,
    mergedBranches,
    mainPath: worktrees[0]?.path ?? repoRoot,
    currentPath: repoRoot,
    exists: (p) => existsSync(p),
    isClean: (p) => {
      const s = statusOf(p);
      return s.code === 0 && s.out.trim() === "";
    },
    minAgeMs,
    ageMsOf: (p) => worktreeAgeMs(p),
    branchOnly,
  });
  const candidates = prunable.map((w) => ({ path: w.path, branch: w.branch as string, sizeBytes: dirSizeBytes(w.path) }));
  const totalBytes = candidates.reduce((a, c) => a + c.sizeBytes, 0);
  const totalMiB = Math.round((totalBytes / (1024 * 1024)) * 10) / 10;
  const failures: string[] = [];
  if (apply) {
    for (const c of candidates) {
      // Re-verify at removal time: the tree may have been dirtied since planning.
      const s = statusOf(c.path);
      if (!existsSync(c.path) || s.code !== 0 || s.out.trim() !== "" || !mergedBranches.has(c.branch)) {
        failures.push(`${c.path}: no longer clean+merged at removal time, kept`);
        continue;
      }
      if (c.branch !== branchOnly && minAgeMs > 0) {
        const age = worktreeAgeMs(c.path);
        if (typeof age !== "number" || !Number.isFinite(age) || age < minAgeMs) {
          failures.push(`${c.path}: too-fresh at removal time, kept`);
          continue;
        }
      }
      const rm = gitCapture(["worktree", "remove", c.path], repoRoot);
      if (rm.code !== 0) {
        failures.push(`${c.path}: git worktree remove failed (${rm.out.trim().slice(0, 200)})`);
        continue;
      }
      const bd = gitCapture(["branch", "-d", c.branch], repoRoot);
      if (bd.code !== 0) failures.push(`${c.branch}: worktree removed but git branch -d failed (${bd.out.trim().slice(0, 200)})`);
    }
  }
  if (json) {
    console.log(JSON.stringify({
      dryRun: !apply,
      apply,
      branchOnly,
      minAgeMin,
      count: candidates.length,
      totalBytes,
      totalMiB,
      totalGiB: Math.round((totalBytes / (1024 * 1024 * 1024)) * 100) / 100,
      prunable: candidates,
      skipped,
      ...(failures.length ? { failures } : {}),
    }, null, 1));
  } else if (apply) {
    for (const c of candidates) console.log(`removed ${c.path} (${c.branch}, ${humanSize(c.sizeBytes)})`);
    for (const f of failures) console.log(`kept: ${f}`);
    console.log(`prune-worktrees: ${candidates.length - failures.length}/${candidates.length} pruned, ${totalMiB} MiB reclaimed`);
  } else {
    console.log(`prune-worktrees (dry-run): ${candidates.length} prunable worktree(s), ${totalMiB} MiB (${(totalBytes / (1024 * 1024 * 1024)).toFixed(2)} GiB) reclaimable — pass --apply to remove (min-age ${minAgeMin}m${branchOnly ? `, branch ${branchOnly}` : ""})`);
    for (const c of candidates) console.log(`  ${c.path}  ${c.branch}  ${humanSize(c.sizeBytes)}`);
    const byReason = new Map<string, number>();
    for (const s of skipped) byReason.set(s.reason, (byReason.get(s.reason) ?? 0) + 1);
    console.log(`skipped ${skipped.length}: ${[...byReason.entries()].map(([r, n]) => `${r} ×${n}`).join(", ") || "none"}`);
  }
  return failures.length ? 1 : 0;
}

/** Canonical fast-check manifests: the `--lib`-checkable OpenARK workspaces (all carry `warnings = "deny"` lints where applicable). */
export const FAST_CHECK_MANIFESTS = [
  "asa-render/client/Cargo.toml",
  "asa-render/crates/ark-dxil-vk/Cargo.toml",
  "asa-render/crates/ark-swapchain-interop/Cargo.toml",
  "asa-render/crates/ark-patcher/Cargo.toml",
] as const;

/**
 * Fast canonical checks: `cargo check --lib` per workspace, NEVER toggling
 * `RUSTFLAGS` (that busts every fingerprint and the kache/sccache hit rate;
 * warning-clean workspaces deny warnings via `[lints.rust]` instead).
 */
export function fastCheckCommands(cwd: string, opts: { remote?: boolean } = {}): string[][] {
  return FAST_CHECK_MANIFESTS.map((manifest) => {
    const rel = path.relative(cwd, path.resolve(cwd, manifest)).replace(/\\/g, "/") || manifest;
    const argv = ["cargo", "check", "--lib", "--manifest-path", rel];
    return opts.remote ? ["compute", "run", "--no-paid", "--", ...argv] : argv;
  });
}

async function cmdFastCheck(args: string[]): Promise<number> {
  const remote = args.includes("--remote");
  const dry = args.includes("--dry-run");
  const json = wantsJson(args);
  const root = fileURLToPath(new URL("../", import.meta.url));
  const cmds = fastCheckCommands(root, { remote });
  if (dry) {
    if (json) console.log(JSON.stringify({ cwd: root, argv: cmds, rustflagsToggled: false }, null, 1));
    else for (const c of cmds) console.log(c.join(" "));
    return 0;
  }
  let allOk = true;
  const runs: Array<{ argv: string[]; code: number; ok: boolean; warnings: number; errors: string[] }> = [];
  for (const argv of cmds) {
    if (!json) console.log(`$ ${argv.join(" ")}`);
    const { code, out } = await runCapture(argv, root);
    const s = summarizeCargoOutput(out);
    const ok = code === 0 && s.ok;
    allOk = allOk && ok;
    runs.push({ argv, code, ok, warnings: s.warnings, errors: s.errors });
    if (!json) {
      console.log(`== ${ok ? "PASS" : "FAIL"} warnings=${s.warnings} (${argv[argv.length - 1]})`);
      for (const e of s.errors) console.log(`   ${e}`);
      if (!ok && !s.errors.length && code !== 0) {
        for (const l of out.split(/\r?\n/).filter(Boolean).slice(-15)) console.log(`   ${l}`);
      }
    }
  }
  if (json) console.log(JSON.stringify({ ok: allOk, rustflagsToggled: false, runs }, null, 1));
  else console.log(allOk ? "FAST-CHECK PASS" : "FAST-CHECK FAIL");
  return allOk ? 0 : 1;
}

// ---------- build-live-dlls ----------

export interface LiveDllTargetSpec {
  id: string;
  /** Manifest + crate dir, relative to the repo root. */
  manifest: string;
  crateDir: string;
  /** Expected output, relative to the repo root (host-default `target/release/`, never a `--target` dir). */
  output: string;
  /** Cargo argv suffix after `cargo build --release` (manifest flag appended by the plan builder). */
  cargoArgs: string[];
  /** May be seeded (copied) from the main checkout when its crate has no diff vs `main`. */
  seedable: boolean;
}

/** The exact 4 binaries `prove-renderer.ts` needs. NO `--target` anywhere: host MSVC default -> `target/release/`. */
export const REAL_SHADER_LIVE_DLL_TARGETS: LiveDllTargetSpec[] = [
  { id: "asa_client_loader", manifest: "asa-render/client/Cargo.toml", crateDir: "asa-render/client/crates/asa-client-loader", output: "asa-render/client/target/release/asa_client_loader.dll", cargoArgs: ["-p", "asa-client-loader", "--lib"], seedable: true },
  { id: "asa_client_prof", manifest: "asa-render/client/Cargo.toml", crateDir: "asa-render/client/crates/asa-client-prof", output: "asa-render/client/target/release/asa_client_prof.dll", cargoArgs: ["-p", "asa-client-prof", "--lib"], seedable: false },
  { id: "ark_vk_pipeline", manifest: "asa-render/crates/ark-vk-pipeline/Cargo.toml", crateDir: "asa-render/crates/ark-vk-pipeline", output: "asa-render/crates/ark-vk-pipeline/target/release/ark_vk_pipeline.dll", cargoArgs: ["-p", "ark-vk-pipeline", "--lib"], seedable: false },
  { id: "asa_client_stream", manifest: "asa-render/client-stream/Cargo.toml", crateDir: "asa-render/client-stream", output: "asa-render/client-stream/target/release/asa-client-stream.exe", cargoArgs: ["-p", "asa-client-stream"], seedable: true },
];

/** Back-compat alias: the original live set is the real-shader set. */
export const LIVE_DLL_TARGETS: LiveDllTargetSpec[] = REAL_SHADER_LIVE_DLL_TARGETS;

export type BuildLiveDllsMode = "cutover" | "real-shader";

/**
 * The cutover set (default): the 200+ FPS clean-sheet Rust Vulkan 3D stack —
 * client loader/prof/stream plus `ark-renderer-host` and `ark_vk_replay` built
 * from the `asa-render` workspace manifest. NO `--target` anywhere.
 */
export const CUTOVER_LIVE_DLL_TARGETS: LiveDllTargetSpec[] = [
  { id: "asa_client_loader", manifest: "asa-render/client/Cargo.toml", crateDir: "asa-render/client/crates/asa-client-loader", output: "asa-render/client/target/release/asa_client_loader.dll", cargoArgs: ["-p", "asa-client-loader", "--lib"], seedable: true },
  { id: "asa_client_prof", manifest: "asa-render/client/Cargo.toml", crateDir: "asa-render/client/crates/asa-client-prof", output: "asa-render/client/target/release/asa_client_prof.dll", cargoArgs: ["-p", "asa-client-prof", "--lib"], seedable: false },
  { id: "ark_renderer_host", manifest: "asa-render/Cargo.toml", crateDir: "asa-render/crates/ark-renderer-host", output: "asa-render/target/release/ark_renderer_host.dll", cargoArgs: ["-p", "ark-renderer-host", "--lib"], seedable: true },
  { id: "ark_vk_replay", manifest: "asa-render/Cargo.toml", crateDir: "asa-render/crates/ark-vk-renderer", output: "asa-render/target/release/ark_vk_replay.exe", cargoArgs: ["-p", "ark-vk-renderer", "--bin", "ark_vk_replay"], seedable: true },
  { id: "asa_client_stream", manifest: "asa-render/client-stream/Cargo.toml", crateDir: "asa-render/client-stream", output: "asa-render/client-stream/target/release/asa-client-stream.exe", cargoArgs: ["-p", "asa-client-stream"], seedable: true },
];

/** `ARK_DXIL_SPIRV_LIB_DIR`: honor an existing value, else default to the prebuilt dxil-spirv cache under the home dir. */
export function defaultDxilSpirvLibDir(env: Record<string, string | undefined>, home: string = homedir()): string {
  const existing = env.ARK_DXIL_SPIRV_LIB_DIR?.trim();
  return existing || path.join(home, ".cache", "openark", "dxil-spirv-win64-lib");
}

export interface BuildLiveDllsArgs {
  dryRun: boolean;
  seedFrom: string | null;
  json: boolean;
  /** Binary set to build; defaults to the cutover (200+ FPS Rust Vulkan) stack. */
  mode: BuildLiveDllsMode;
}

/** Parses `build-live-dlls` flags; throws on anything malformed so the caller can fail closed with exit 2. */
export function parseBuildLiveDllsArgs(args: string[]): BuildLiveDllsArgs {
  const out: BuildLiveDllsArgs = { dryRun: false, seedFrom: null, json: false, mode: "cutover" };
  let modeSeen = false;
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--json") out.json = true;
    else if (arg === "--dry-run") out.dryRun = true;
    else if (arg === "--cutover" || arg === "--real-shader") {
      if (modeSeen && out.mode !== (arg === "--cutover" ? "cutover" : "real-shader")) throw new Error("--cutover and --real-shader are mutually exclusive");
      modeSeen = true;
      out.mode = arg === "--cutover" ? "cutover" : "real-shader";
    }
    else if (arg === "--seed-from" || arg.startsWith("--seed-from=")) {
      const value = arg === "--seed-from" ? args[++i] : arg.slice("--seed-from=".length);
      if (!value || value.startsWith("--")) throw new Error("--seed-from requires a mainRoot path");
      out.seedFrom = value;
    } else throw new Error(`unexpected argument "${arg}"`);
  }
  return out;
}

export interface LiveDllSeedCopy { id: string; from: string; to: string }

export interface LiveDllPlanTarget extends LiveDllTargetSpec {
  argv: string[];
  /** Absolute expected output path. */
  outputAbs: string;
  env: Record<string, string>;
  seeded: boolean;
}

export interface BuildLiveDllsPlan {
  root: string;
  mode: BuildLiveDllsMode;
  seedFrom: string | null;
  targets: LiveDllPlanTarget[];
  seedCopies: LiveDllSeedCopy[];
  outputs: string[];
}

/**
 * Seed copy plan: seedable targets only, whose source binary exists in `seedRoot`
 * and whose crate has no diff vs `main` in this checkout. Seeding from the
 * checkout itself is a no-op (never copy a file onto itself).
 */
export function planSeedCopies(root: string, seedRoot: string | null, opts: {
  exists?: (p: string) => boolean;
  hasDiff?: (crateDirRel: string) => boolean;
  /** Target set to seed from; defaults to the real-shader set (back-compat). */
  targets?: LiveDllTargetSpec[];
} = {}): LiveDllSeedCopy[] {
  if (!seedRoot) return [];
  const seedAbs = path.resolve(seedRoot);
  if (path.resolve(root) === seedAbs) return [];
  const exists = opts.exists ?? existsSync;
  const hasDiff = opts.hasDiff ?? (() => true); // unknown diff fails closed: no seeding
  const copies: LiveDllSeedCopy[] = [];
  for (const t of opts.targets ?? LIVE_DLL_TARGETS) {
    if (!t.seedable) continue;
    if (hasDiff(t.crateDir)) continue;
    const from = path.join(seedAbs, t.output);
    if (!exists(from)) continue;
    copies.push({ id: t.id, from, to: path.join(path.resolve(root), t.output) });
  }
  return copies;
}

/**
 * Full build-live-dlls plan: exact cargo argv per target (never `--target`),
 * `ARK_DXIL_SPIRV_LIB_DIR` defaulted for the pipeline build, and the seed copy
 * plan. Pure given `exists`/`hasDiff` probes (tests inject fakes).
 */
export function buildLiveDllsPlan(root: string, opts: {
  env?: Record<string, string | undefined>;
  homeDir?: string;
  seedFrom?: string | null;
  exists?: (p: string) => boolean;
  hasDiff?: (crateDirRel: string) => boolean;
  /** Binary set to plan; defaults to `cutover` (the 200+ FPS Rust Vulkan stack). */
  mode?: BuildLiveDllsMode;
} = {}): BuildLiveDllsPlan {
  const rootAbs = path.resolve(root);
  const env = opts.env ?? {};
  const mode: BuildLiveDllsMode = opts.mode ?? "cutover";
  const specs = mode === "real-shader" ? REAL_SHADER_LIVE_DLL_TARGETS : CUTOVER_LIVE_DLL_TARGETS;
  const seedFrom = opts.seedFrom ? path.resolve(opts.seedFrom) : null;
  const seedCopies = planSeedCopies(rootAbs, seedFrom, { ...opts, targets: specs });
  const seededIds = new Set(seedCopies.map((c) => c.id));
  const pipelineEnv = { ARK_DXIL_SPIRV_LIB_DIR: defaultDxilSpirvLibDir(env, opts.homeDir) };
  const targets: LiveDllPlanTarget[] = specs.map((t) => ({
    ...t,
    argv: ["cargo", "build", "--release", ...t.cargoArgs, "--manifest-path", t.manifest],
    outputAbs: path.join(rootAbs, t.output),
    env: t.id === "ark_vk_pipeline" ? pipelineEnv : {},
    seeded: seededIds.has(t.id),
  }));
  return { root: rootAbs, mode, seedFrom, targets, seedCopies, outputs: targets.map((t) => t.outputAbs) };
}

/** Main-checkout path from `git worktree list --porcelain` entries (first entry), or null when none. */
export function mainCheckoutPath(worktrees: WorktreeEntry[]): string | null {
  return worktrees.find((w) => !w.bare)?.path ?? null;
}

/** True when the crate differs from `main` (committed diff, staged, or dirty/untracked). Git failure fails closed as "differs". */
export function crateHasDiffVsMain(root: string, crateDirRel: string): boolean {
  const diff = gitCapture(["diff", "--quiet", "main", "--", crateDirRel], root);
  if (diff.code !== 0) return true;
  const status = gitCapture(["status", "--porcelain", "--", crateDirRel], root);
  return status.code !== 0 || status.out.trim() !== "";
}

async function cmdBuildLiveDlls(args: string[]): Promise<number> {
  const json = wantsJson(args);
  let parsed: BuildLiveDllsArgs;
  try {
    parsed = parseBuildLiveDllsArgs(args);
  } catch (e) {
    return commandError(`build-live-dlls: ${(e as Error).message}`, json);
  }
  const root = fileURLToPath(new URL("../", import.meta.url));
  let seedFrom = parsed.seedFrom ? path.resolve(parsed.seedFrom) : null;
  if (!seedFrom) {
    const list = gitCapture(["worktree", "list", "--porcelain"], root);
    if (list.code === 0) {
      const mainPath = mainCheckoutPath(parseWorktreeListPorcelain(list.out));
      if (mainPath && path.resolve(mainPath) !== path.resolve(root)) seedFrom = path.resolve(mainPath);
    }
  }
  const plan = buildLiveDllsPlan(root, {
    env: process.env,
    seedFrom,
    mode: parsed.mode,
    hasDiff: (rel) => crateHasDiffVsMain(root, rel),
  });
  if (parsed.dryRun) {
    if (json) {
      console.log(JSON.stringify({ dryRun: true, mode: plan.mode, root: plan.root, seedFrom: plan.seedFrom, targets: plan.targets, seedCopies: plan.seedCopies, outputs: plan.outputs }, null, 1));
    } else {
      for (const c of plan.seedCopies) console.log(`seed cp ${c.from} -> ${c.to}`);
      if (!plan.seedCopies.length && plan.seedFrom) console.log(`seed: none (no unchanged, present seedable binaries under ${plan.seedFrom})`);
      for (const t of plan.targets) {
        const envPrefix = Object.entries(t.env).map(([k, v]) => `${k}=${v} `).join("");
        console.log(t.seeded ? `seeded (skip build): ${t.outputAbs}` : `$ ${envPrefix}${t.argv.join(" ")}`);
        console.log(`  output: ${t.outputAbs}`);
      }
    }
    return 0;
  }
  const failures: string[] = [];
  for (const c of plan.seedCopies) {
    try {
      mkdirSync(path.dirname(c.to), { recursive: true });
      copyFileSync(c.from, c.to);
      console.log(`seeded ${c.id}: ${c.to}`);
    } catch (e) {
      failures.push(`seed copy for ${c.id} failed (${(e as Error).message})`);
    }
  }
  if (!failures.length) {
    for (const t of plan.targets) {
      if (t.seeded) continue;
      console.log(`$ ${Object.entries(t.env).map(([k, v]) => `${k}=${v} `).join("")}${t.argv.join(" ")}`);
      const proc = Bun.spawn(t.argv, { cwd: root, stdout: "inherit", stderr: "inherit", stdin: "inherit", env: { ...process.env, ...t.env } });
      const code = await proc.exited;
      if (code !== 0) failures.push(`${t.id}: cargo exited ${code}`);
    }
  }
  const missing = plan.outputs.filter((o) => !existsSync(o));
  for (const m of missing) failures.push(`expected output missing after build: ${m}`);
  if (json) {
    console.log(JSON.stringify({ ok: failures.length === 0, mode: plan.mode, root: plan.root, seedFrom: plan.seedFrom, targets: plan.targets, seedCopies: plan.seedCopies, outputs: plan.outputs, missing, failures }, null, 1));
  } else if (failures.length) {
    for (const f of failures) console.error(`openark: build-live-dlls: ${f}`);
    console.log("BUILD-LIVE-DLLS FAIL");
  } else {
    for (const o of plan.outputs) console.log(`built: ${o}`);
    console.log("BUILD-LIVE-DLLS PASS");
  }
  return failures.length ? 1 : 0;
}

// ---------- release ----------

export type ReleaseBump = "patch" | "minor";

export interface Semver { major: number; minor: number; patch: number }

/** Strict canonical `vX.Y.Z` parse (no leading zeros, no prerelease/build suffixes, safe-integer components only); returns null for anything else. */
export function parseVersionTag(tag: string): Semver | null {
  if (typeof tag !== "string") return null;
  const m = /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.exec(tag.trim());
  if (!m) return null;
  const major = Number(m[1]);
  const minor = Number(m[2]);
  const patch = Number(m[3]);
  if (!Number.isSafeInteger(major) || !Number.isSafeInteger(minor) || !Number.isSafeInteger(patch)) return null;
  return { major, minor, patch };
}

/** Highest strict `vX.Y.Z` tag among `tags`, normalized to `vX.Y.Z`; null when none qualify. */
export function latestReleaseTag(tags: Iterable<string>): string | null {
  let best: Semver | null = null;
  for (const tag of tags) {
    const v = parseVersionTag(tag);
    if (!v) continue;
    if (!best || v.major > best.major || (v.major === best.major && (v.minor > best.minor || (v.minor === best.minor && v.patch > best.patch)))) best = v;
  }
  return best ? `v${best.major}.${best.minor}.${best.patch}` : null;
}

/** Next release tag: no prior tag -> v0.1.0 (first release); otherwise bump patch, or minor resetting patch. */
export function computeNextReleaseTag(latestTag: string | null | undefined, bump: ReleaseBump): string {
  if (bump !== "patch" && bump !== "minor") throw new Error(`invalid release bump "${String(bump)}" (expected patch|minor)`);
  if (latestTag === null || latestTag === undefined) return "v0.1.0";
  if (typeof latestTag !== "string") throw new Error(`invalid latest release tag "${String(latestTag)}" (expected vX.Y.Z)`);
  if (!latestTag.trim()) return "v0.1.0";
  const v = parseVersionTag(latestTag);
  if (!v) throw new Error(`invalid latest release tag "${latestTag}" (expected vX.Y.Z)`);
  if (bump === "patch") {
    if (v.patch >= Number.MAX_SAFE_INTEGER) throw new Error(`version overflow: cannot bump patch of "${latestTag}" past Number.MAX_SAFE_INTEGER`);
    return `v${v.major}.${v.minor}.${v.patch + 1}`;
  }
  if (v.minor >= Number.MAX_SAFE_INTEGER) throw new Error(`version overflow: cannot bump minor of "${latestTag}" past Number.MAX_SAFE_INTEGER`);
  return `v${v.major}.${v.minor + 1}.0`;
}

/** Standard `<sha256>  <filename>\n` manifest line (two spaces, as `sha256sum -c` expects). */
export function formatSha256Manifest(sha256: string, filename = "OpenARK.exe"): string {
  const norm = sha256.trim().toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(norm)) throw new Error(`invalid SHA-256 digest "${sha256}" (expected 64 hex chars)`);
  if (!filename || /[\s/\\]/.test(filename)) throw new Error(`invalid manifest filename "${filename}" (expected a bare filename)`);
  return `${norm}  ${filename}\n`;
}

/** A `git status --porcelain` output represents a clean tree only when it prints nothing at all. */
export function isCleanGitTree(porcelainStatus: string): boolean {
  return porcelainStatus.trim() === "";
}

/** Rehearsal whenever this run must never tag/publish: local dry-run, explicit rehearsal, or any non-main branch. */
export function releaseMode(opts: { branch: string | null | undefined; dryRun?: boolean; rehearsal?: boolean }): "rehearsal" | "publish" {
  return opts.dryRun || opts.rehearsal || opts.branch !== "main" ? "rehearsal" : "publish";
}

export function releaseWorkflowCommand(bump: ReleaseBump, dryRun: boolean, ref = "main"): string {
  return `gh workflow run release.yml --ref ${ref} -f bump=${bump} -f dry_run=${dryRun ? "true" : "false"}`;
}

export interface ReleasePlan {
  bump: ReleaseBump;
  latestTag: string | null;
  nextTag: string;
  mode: "rehearsal" | "publish";
  rehearsal: boolean;
  dryRun: boolean;
  branch: string | null;
  headSha: string | null;
  clean: boolean;
  ghReady: boolean;
  /** Command for the effective mode (dry_run=true in rehearsal); previews never execute it. */
  workflowCommand: string;
  /** The live publish command (dry_run=false on main), shown alongside a preview. */
  publishCommand: string;
  /** Blockers for a live publish; empty for dry-run/rehearsal previews (checks are still recorded). */
  errors: string[];
}

export function planRelease(opts: {
  bump: ReleaseBump;
  latestTag: string | null;
  branch: string | null;
  headSha: string | null;
  clean: boolean;
  ghReady: boolean;
  dryRun?: boolean;
  rehearsal?: boolean;
}): ReleasePlan {
  const mode = releaseMode(opts);
  const rehearsal = mode === "rehearsal";
  const errors: string[] = [];
  if (mode === "publish") {
    if (!opts.clean) errors.push("git working tree is not clean");
    if (!opts.ghReady) errors.push("gh CLI not found on PATH");
  }
  return {
    bump: opts.bump,
    latestTag: opts.latestTag,
    nextTag: computeNextReleaseTag(opts.latestTag, opts.bump),
    mode,
    rehearsal,
    dryRun: !!opts.dryRun,
    branch: opts.branch,
    headSha: opts.headSha,
    clean: opts.clean,
    ghReady: opts.ghReady,
    workflowCommand: releaseWorkflowCommand(opts.bump, rehearsal),
    publishCommand: releaseWorkflowCommand(opts.bump, false),
    errors,
  };
}

async function cmdRelease(args: string[]): Promise<number> {
  const json = wantsJson(args);
  let bump: string = "patch";
  let dryRun = false;
  let rehearsal = false;
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--json") continue;
    else if (arg === "--dry-run") dryRun = true;
    else if (arg === "--rehearsal") rehearsal = true;
    else if (arg === "--bump") {
      const next = args[++i];
      if (!next) return commandError("release: --bump requires patch|minor", json);
      bump = next;
    } else if (arg.startsWith("--bump=")) bump = arg.slice("--bump=".length);
    else if (arg === "--help" || arg === "-h") { console.log(`Usage: ${INTERNAL.release?.usage}`); return 0; }
    else return commandError(`release: unexpected argument "${arg}"`, json);
  }
  if (bump !== "patch" && bump !== "minor") return commandError(`release: invalid --bump "${bump}" (expected patch|minor)`, json);

  const root = fileURLToPath(new URL("../", import.meta.url));
  const tagsRun = gitCapture(["tag", "--list", "v*", "--sort=-v:refname"], root);
  if (tagsRun.code !== 0) return commandError(`release: git tag failed (${tagsRun.out.trim().slice(0, 200)})`, json);
  const headRun = gitCapture(["rev-parse", "HEAD"], root);
  const branchRun = gitCapture(["branch", "--show-current"], root);
  const statusRun = gitCapture(["status", "--porcelain"], root);
  const plan = planRelease({
    bump: bump as ReleaseBump,
    latestTag: latestReleaseTag(tagsRun.out.split(/\r?\n/)),
    branch: branchRun.code === 0 && branchRun.out.trim() ? branchRun.out.trim() : "HEAD",
    headSha: headRun.code === 0 && headRun.out.trim() ? headRun.out.trim() : null,
    clean: statusRun.code === 0 && isCleanGitTree(statusRun.out),
    ghReady: Bun.which("gh") !== null,
    dryRun,
    rehearsal,
  });

  if (dryRun) {
    if (json) console.log(JSON.stringify(plan, null, 1));
    else {
      console.log(`release plan (${plan.mode}${plan.rehearsal ? ", no tag/publish" : ""}):`);
      console.log(`  latest tag:  ${plan.latestTag ?? "(none)"}`);
      console.log(`  next tag:    ${plan.nextTag}`);
      console.log(`  commit:      ${plan.headSha ?? "(unknown)"}`);
      console.log(`  branch:      ${plan.branch ?? "(unknown)"}  clean: ${plan.clean}  gh: ${plan.ghReady ? "ready" : "NOT FOUND"}`);
      console.log(`  workflow:    ${plan.workflowCommand}`);
      if (plan.mode === "rehearsal") console.log(`  publish was: ${plan.publishCommand}`);
      console.log("  dry-run: nothing mutated, GitHub Actions not triggered");
    }
    return 0;
  }
  if (plan.errors.length) {
    if (json) console.log(JSON.stringify({ ...plan, error: plan.errors.join("; ") }, null, 1));
    else console.error(`openark: release: ${plan.errors.join("; ")}`);
    return 2;
  }
  if (!plan.ghReady) return commandError("release: gh CLI not found on PATH", json);
  const ref = plan.mode === "publish" || !plan.branch || plan.branch === "HEAD" ? "main" : plan.branch;
  const argv = ["gh", "workflow", "run", "release.yml", "--ref", ref, "-f", `bump=${plan.bump}`, "-f", `dry_run=${plan.rehearsal ? "true" : "false"}`];
  console.log(`$ ${argv.join(" ")}`);
  const proc = Bun.spawn(argv, { cwd: root, stdout: "inherit", stderr: "inherit", stdin: "inherit" });
  return proc.exited;
}

// ---------- north-star-check ----------

export interface NorthStarCheck {
  id: string;
  ok: boolean;
  detail: string;
}

export interface NorthStarCheckReport {
  ok: boolean;
  checks: NorthStarCheck[];
  violations: string[];
}

/** Workspace members the North Star contract requires in `asa-render/Cargo.toml`. */
export const NORTH_STAR_REQUIRED_MEMBERS = ["crates/ark-vk-renderer", "crates/ark-renderer-host"] as const;

/**
 * Pure, fail-closed structural lint of the NORTH_STAR.md contract:
 * 1. `NORTH_STAR.md` exists and carries the `200+ FPS` / `<= 5.0 ms` floor.
 * 2. `asa-render/Cargo.toml` lists both required renderer crates as members.
 * 3. `asa-render/client/crates/asa-client-prof/render-dev.ts` exists.
 * `exists`/`readFile` are injectable so unit tests can prove fail-closed
 * behavior on fixture trees without touching the real checkout.
 */
export function checkNorthStar(root: string, opts: {
  exists?: (p: string) => boolean;
  readFile?: (p: string) => string;
} = {}): NorthStarCheckReport {
  const exists = opts.exists ?? existsSync;
  const readFile = opts.readFile ?? ((p: string) => readFileSync(p, "utf8"));
  const checks: NorthStarCheck[] = [];
  const add = (id: string, ok: boolean, detail: string) => {
    checks.push({ id, ok, detail });
  };

  const northStarPath = path.join(root, "NORTH_STAR.md");
  if (!exists(northStarPath)) {
    add("north-star-floor", false, `missing ${northStarPath.replace(/\\/g, "/")}`);
  } else {
    let text = "";
    try {
      text = readFile(northStarPath);
    } catch {
      text = "";
    }
    const missing = ["200+ FPS", "<= 5.0 ms"].filter((s) => !text.includes(s));
    add(
      "north-star-floor",
      missing.length === 0,
      missing.length === 0 ? "NORTH_STAR.md carries the 200+ FPS (<= 5.0 ms) floor" : `NORTH_STAR.md missing contract text: ${missing.join(", ")}`,
    );
  }

  const cargoPath = path.join(root, "asa-render", "Cargo.toml");
  let cargoText = "";
  if (exists(cargoPath)) {
    try {
      cargoText = readFile(cargoPath);
    } catch {
      cargoText = "";
    }
  }
  for (const member of NORTH_STAR_REQUIRED_MEMBERS) {
    const id = member === "crates/ark-vk-renderer" ? "ark-vk-renderer-member" : "ark-renderer-host-member";
    const present = cargoText.includes(`"${member}"`);
    add(id, present, present ? `asa-render/Cargo.toml lists "${member}"` : `asa-render/Cargo.toml missing workspace member "${member}"`);
  }

  const renderDevPath = path.join(root, "asa-render", "client", "crates", "asa-client-prof", "render-dev.ts");
  const renderDevPresent = exists(renderDevPath);
  add("render-dev-exists", renderDevPresent, renderDevPresent ? "render-dev.ts present" : `missing ${renderDevPath.replace(/\\/g, "/")}`);

  const violations = checks.filter((c) => !c.ok).map((c) => `${c.id}: ${c.detail}`);
  return { ok: violations.length === 0, checks, violations };
}

async function cmdNorthStarCheck(args: string[]): Promise<number> {
  const json = wantsJson(args);
  for (const arg of args) {
    if (arg !== "--json") return commandError(`north-star-check: unexpected argument "${arg}"`, json);
  }
  const root = fileURLToPath(new URL("../", import.meta.url));
  const report = checkNorthStar(root);
  if (json) {
    console.log(JSON.stringify(report, null, 1));
  } else if (report.ok) {
    console.log("NORTH-STAR-CHECK PASS");
    for (const c of report.checks) console.log(`  ok ${c.id}: ${c.detail}`);
  } else {
    for (const c of report.checks) console.log(`  ${c.ok ? "ok" : "VIOLATION"} ${c.id}: ${c.detail}`);
    console.log("NORTH-STAR-CHECK FAIL");
  }
  return report.ok ? 0 : 1;
}

// ---------- main ----------

export function suiteHelp(): string {
  const lines: string[] = ["openark — the OpenARK command suite", "", "internal:"];
  for (const [name, meta] of Object.entries(INTERNAL)) lines.push(`  ${name.padEnd(18)} ${meta.blurb}`);
  const groups = [...new Set(REGISTRY.map((e) => e.group))];
  for (const g of groups) {
    lines.push(`\n${g}:`);
    for (const e of REGISTRY.filter((x) => x.group === g)) {
      lines.push(`  ${e.name.padEnd(18)} ${e.blurb}`);
    }
  }
  lines.push("", "--engine=asa|ase selects an engine. --help describes a command without running it.");
  lines.push("--dry-run previews a delegated invocation. --json formats previews and supported reports.");
  lines.push("Command guide: docs/CLI.md");
  return lines.join("\n");
}

const internalFlags: Record<string, string[]> = {
  commands: [], pack: [], symbols: ["--max"], files: [], artifacts: ["--all"], verify: ["--local", "--xwin"],
  search: ["--max", "--files"], env: ["--remote"], "prune-worktrees": ["--apply", "--dry-run", "--branch", "--min-age-min"], "fast-check": ["--remote", "--dry-run"],
  release: ["--bump", "--rehearsal", "--dry-run"],
  "build-live-dlls": ["--dry-run", "--seed-from", "--cutover", "--real-shader"],
  "north-star-check": [],
};

export async function main(argv: string[]): Promise<number> {
  const [command, ...args] = argv[0] === "help" && argv[1] ? [argv[1], "--help", ...argv.slice(2)] : argv;
  if (!command || command === "--help" || command === "-h" || command === "help") {
    console.log(suiteHelp());
    return 0;
  }
  const cmd = command === "sym" ? "symbols" : command === "art" ? "artifacts" : command;
  let flags: ReturnType<typeof readDispatchFlags>;
  try {
    flags = readDispatchFlags(args);
  } catch (error) {
    return commandError((error as Error).message, wantsJson(args));
  }
  const { repo, dryRun, help, json, rest } = flags;
  const roots = openarkRoots();
  if (cmd === "check" && !repo && !cwdRepoId(roots)) {
    const cwd = fileURLToPath(new URL("../", import.meta.url));
    const check = fileURLToPath(new URL("./check.ts", import.meta.url));
    if (help) {
      console.log("Usage: openark check [--engine=asa|ase] [--dry-run]\nFrom the root, runs the shared offline check.");
      return 0;
    }
    if (dryRun) {
      const plan = { cwd, argv: [process.execPath, check] };
      console.log(json ? JSON.stringify(plan, null, 1) : `cwd: ${cwd}\nargv: ${JSON.stringify(plan.argv)}`);
      return 0;
    }
    if (rest.length) return commandError("root check takes no arguments. Select an engine for engine-specific flags.", json);
    return Bun.spawn([process.execPath, check], { cwd, stdout: "inherit", stderr: "inherit" }).exited;
  }
  const entry = REGISTRY.find((candidate) => candidate.name === cmd);
  if (entry) return delegate(entry, flags);
  const meta = INTERNAL[cmd];
  if (!meta || !Object.hasOwn(INTERNAL, cmd)) return commandError(`unknown command "${cmd}"\n\n${suiteHelp()}`, json);
  if (help) {
    console.log(`Usage: ${meta.usage}`);
    return 0;
  }
  if (repo && !["pack", "artifacts", "verify"].includes(cmd)) {
    return commandError(`${cmd} does not take --engine`, json);
  }
  const root = repo ? roots[repo] : undefined;
  if (repo && !root) return commandError(`engine ${engineName(repo)} not found`, json);
  if (dryRun && !["handoff", "verify", "prune-worktrees", "fast-check", "release", "build-live-dlls"].includes(cmd)) {
    return commandError(`${cmd} does not take --dry-run`, json);
  }
  if (cmd !== "handoff") {
    for (const arg of rest) {
      if (!arg.startsWith("--") || arg === "--json") continue;
      const max = /^--max=[1-9]\d*$/.test(arg) && internalFlags[cmd]?.includes("--max");
      const valued = (internalFlags[cmd] ?? []).some((f) => arg.startsWith(`${f}=`));
      if (!max && !valued && (arg === "--max" || !internalFlags[cmd]?.includes(arg))) {
        return commandError(`invalid option "${arg}" for ${cmd}. See openark ${cmd} --help.`, json);
      }
    }
  }
  if (dryRun) rest.push("--dry-run");
  switch (cmd) {
    case "commands": {
      if (rest.some((arg) => arg !== "--json")) return commandError("commands takes only --json", json);
      if (!json) console.log(suiteHelp());
      else console.log(JSON.stringify({
        shared: Object.entries(INTERNAL).map(([name, meta]) => ({ name, ...meta })),
        delegated: REGISTRY.map(({ name, group, blurb, script, bin }) => ({
          name, group, blurb,
          targets: bin ? { [engineName(bin.repo)]: bin.path } :
            Object.fromEntries(Object.entries(script ?? {}).map(([repo, target]) => [engineName(repo as RepoId), target])),
        })),
      }, null, 1));
      return 0;
    }
    case "pack":
      return cmdPack(rest, root);
    case "handoff":
      return cmdHandoff(rest, fileURLToPath(new URL("../STATE.md", import.meta.url)));
    case "symbols":
      return cmdSymbols(rest);
    case "files":
      return cmdFiles(rest);
    case "artifacts":
      return cmdArtifacts(rest, root);
    case "verify":
      return cmdVerify(rest, root);
    case "search":
      return cmdSearch(rest);
    case "env":
      return cmdEnv(rest);
    case "prune-worktrees":
      return cmdPruneWorktrees(rest);
    case "fast-check":
      return cmdFastCheck(rest);
    case "release":
      return cmdRelease(rest);
    case "build-live-dlls":
      return cmdBuildLiveDlls(rest);
    case "north-star-check":
      return cmdNorthStarCheck(rest);
  }
  return commandError(`missing command handler for ${cmd}`, json);
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)));
}

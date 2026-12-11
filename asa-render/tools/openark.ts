#!/usr/bin/env bun
// openark.ts — the OpenARK command suite. One name for every durable tool in
// both repos: internal commands are implemented here; everything else is a
// registered delegation to the existing script/binary (single source of
// truth stays in the owning tool — see docs/OPENARK_CLI.md).
//
//   openark pack <crate|path> [--json]          one-screen brief: git + symbols + artifacts
//   openark symbols <path...> [--max=N] [--json]
//   openark files <path> [--json]
//   openark artifacts <stem> [--all] [--json]
//   openark verify <crate|path> [--xwin] [--local] [--dry-run] [--json]
//   openark <registered> [args...]              delegates (check, grind, vps, pdb, ...)
//
// Standard flags everywhere: --json (machine output), --dry-run, --repo=asa|ark, --help.
import { existsSync, statSync } from "node:fs";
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
  const cands = [
    cwd, path.join(cwd, "asa-render"), path.join(cwd, "ark-render"),
    path.dirname(cwd), path.join(cwd, "..", "asa-render"), path.join(cwd, "..", "ark-render"),
  ];
  const roots: string[] = [];
  for (const c of cands) {
    const abs = path.resolve(c);
    if (existsSync(abs) && !roots.includes(abs)) roots.push(abs);
  }
  return roots;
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

export async function findArtifacts(stem: string, all = false): Promise<ArtifactHit[]> {
  const stems = [...new Set([stem, stem.replace(/-/g, "_")])];
  const found = new Map<string, ArtifactHit>();
  for (const root of artifactRoots()) {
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

export async function resolveManifest(arg: string, cwd: string = process.cwd()): Promise<{ manifest: string; pkg: string } | null> {
  const abs = path.resolve(cwd, arg);
  const candidates: string[] = [];
  if (existsSync(abs) && abs.endsWith(".toml")) candidates.push(abs);
  else if (existsSync(path.join(abs, "Cargo.toml"))) candidates.push(path.join(abs, "Cargo.toml"));
  else if (existsSync(path.join(abs, "src"))) candidates.push(path.join(abs, "Cargo.toml"));
  if (!candidates.length) {
    for (const root of artifactRoots(cwd)) {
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
      // NOTE: there is no `build-box` ssh alias on this PC (probes to it always
      // DNS-fail — a top repeated failure); the real alias is `ark`.
      const r = await runCaptureTimeout([which.ssh, "ark", "hostname; which cargo cargo-xwin spirv-val; ls /usr/share/vulkan/icd.d/lvp_icd.json 2>/dev/null; echo ok"], 30_000).catch((e) => ({ code: -1, out: String(e) }));
      const lines = r.out.split(/\r?\n/).map((l) => l.trim()).filter(Boolean).slice(0, 8);
      remoteFacts = lines.length ? lines : { error: `ssh game-server exited ${r.code}: ${r.out.slice(0, 160)}` };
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
  { name: "verify", group: "build", blurb: "internal: remote cargo test summary for one crate (see below)" },
  { name: "manifest", group: "build", blurb: "ASA build manifest + index (<1s warm)", script: { asa: "tools/manifest.ts" } },
  // run & prove
  { name: "grind", group: "run", blurb: "6-cell perf matrix runner + ledger", script: { asa: "tools/grind.ts", ark: "tools/grind.ts" } },
  { name: "bench", group: "run", blurb: "boot/measure server or client bench", script: { asa: "tools/bench.ts", ark: "tools/bench/run.ts" } },
  { name: "perf", group: "run", blurb: "1-command client perf diff + audits", script: { asa: "tools/perf.ts" } },
  { name: "parity", group: "run", blurb: "exact-parity pixel differential oracle", script: { asa: "tools/parity-oracle.ts", ark: "tools/parity-oracle.ts" } },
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
  { name: "pdb", group: "data", blurb: "pdbscan: symbol/class/vtable/xref queries (<1s)", bin: { repo: "ark", path: "target/release/pdbscan.exe" } },
  { name: "tool", group: "data", blurb: "asatool: index/lint/verify ASA binaries", bin: { repo: "asa", path: "target/release/asatool.exe" } },
  // meta & setup
  { name: "setup-worktree", group: "meta", blurb: "worktree bootstrap (links, junctions, cache)", script: { ark: "tools/worktree-setup.ts" } },
  { name: "timeacct", group: "meta", blurb: "agent wall-time accounting from transcripts", script: { ark: "tools/timeacct.ts" } },
  { name: "users-see", group: "meta", blurb: "enforce 'Users see:' line on UI/gameplay changes", script: { ark: "tools/check-users-see.ts" } },
  { name: "usage", group: "meta", blurb: "rank agent tool/command usage + failures from transcripts", script: { asa: "tools/usage.ts", ark: "tools/usage.ts" } },
];

const INTERNAL: Record<string, { blurb: string; usage: string }> = {
  pack: { blurb: "one-screen brief pack: git + symbols + artifacts for a crate", usage: "openark pack <crate|path> [--json]" },
  handoff: { blurb: "current track and saved worktree handoff", usage: handoffUsage },
  symbols: { blurb: "pub fn/struct/enum/const map for .rs files", usage: "openark symbols <path...> [--max=N] [--json]" },
  files: { blurb: ".rs files + line counts", usage: "openark files <path> [--json]" },
  artifacts: { blurb: "newest built dll/exe/rlib/pdb by stem (+sha256)", usage: "openark artifacts <stem> [--all] [--json]" },
  verify: { blurb: "remote cargo test (+xwin) for one crate, summary only", usage: "openark verify <crate|path> [--xwin] [--local] [--dry-run] [--json]" },
  search: { blurb: "capped regex search over repo files (one dialect for rg/grep/Select-String)", usage: "openark search <pattern> [path...] [--max=N] [--files] [--json]" },
  env: { blurb: "local + compute + GPU (+ optional build-box) environment facts, one call", usage: "openark env [--remote] [--json]" },
};

export function openarkRoots(fromFile: string = import.meta.url): Partial<Record<RepoId, string>> {
  const here = path.dirname(fileURLToPath(fromFile)); // .../<repo>/tools
  const repoRoot = path.dirname(here);
  const parent = path.dirname(repoRoot);
  const out: Partial<Record<RepoId, string>> = {};
  const base = path.basename(repoRoot);
  if (base === "asa-render") out.asa = repoRoot;
  if (base === "ark-render") out.ark = repoRoot;
  for (const id of ["asa", "ark"] as RepoId[]) {
    const sib = path.join(parent, id === "asa" ? "asa-render" : "ark-render");
    if (!out[id] && existsSync(sib)) out[id] = sib;
  }
  return out;
}

function cwdRepoId(roots: Partial<Record<RepoId, string>>, cwd: string = process.cwd()): RepoId | null {
  const c = cwd.toLowerCase();
  for (const id of ["asa", "ark"] as RepoId[]) {
    const r = roots[id];
    if (r && c.startsWith(r.toLowerCase())) return id;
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
  if (flag && available.includes(flag)) return flag;
  const fromCwd = cwdRepoId(roots, cwd);
  if (fromCwd && available.includes(fromCwd)) return fromCwd;
  return available[0] ?? null;
}

function parseRepoFlag(args: string[]): { repo: RepoId | null; rest: string[] } {
  const rest: string[] = [];
  let repo: RepoId | null = null;
  for (let i = 0; i < args.length; i++) {
    const a = args[i] ?? "";
    if (a === "--repo" && (args[i + 1] === "asa" || args[i + 1] === "ark")) {
      repo = args[i + 1] as RepoId;
      i++;
    } else if (a === "--repo=asa" || a === "--repo=ark") {
      repo = a.slice(7) as RepoId;
    } else rest.push(a);
  }
  return { repo, rest };
}

async function delegate(entry: Delegation, args: string[]): Promise<number> {
  const { repo: flagRepo, rest } = parseRepoFlag(args);
  const roots = openarkRoots();
  const repo = pickRepo(entry, roots, flagRepo);
  if (!repo || !roots[repo]) {
    console.log(`openark ${entry.name}: no repo checkout found (looked in ${JSON.stringify(roots)})`);
    return 2;
  }
  const root = roots[repo];
  let argv: string[];
  if (entry.bin) {
    const exe = path.join(root, entry.bin.path);
    if (!existsSync(exe)) {
      console.log(`openark ${entry.name}: binary not built: ${exe} (build it first, e.g. openark verify or cargo build)`);
      return 2;
    }
    argv = [exe, ...rest];
  } else {
    const script = entry.script?.[repo];
    if (!script) {
      console.log(`openark ${entry.name}: no ${repo} implementation registered`);
      return 2;
    }
    const abs = path.join(root, script);
    if (!existsSync(abs)) {
      console.log(`openark ${entry.name}: missing script ${abs}`);
      return 2;
    }
    const prefix = entry.name === "ship" && repo === "ark" ? ["ship"] : (entry.prefix ?? []);
    argv = ["bun", abs, ...prefix, ...rest];
  }
  const proc = Bun.spawn(argv, { cwd: root, stdout: "inherit", stderr: "inherit", stdin: "inherit" });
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

async function cmdArtifacts(args: string[]): Promise<number> {
  const all = args.includes("--all");
  const stem = args.find((a) => !a.startsWith("--"));
  if (!stem) {
    console.log(`usage: ${INTERNAL.artifacts?.usage}`);
    return 2;
  }
  const hits = await findArtifacts(stem, all);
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

async function cmdVerify(args: string[]): Promise<number> {
  const dry = args.includes("--dry-run");
  const local = args.includes("--local");
  const xwin = args.includes("--xwin");
  const json = wantsJson(args);
  const target = args.find((a) => !a.startsWith("--"));
  if (!target) {
    console.log(`usage: ${INTERNAL.verify?.usage}`);
    return 2;
  }
  const resolved = await resolveManifest(target);
  if (!resolved) {
    console.log(json ? JSON.stringify({ ok: false, error: `cannot resolve manifest for "${target}"` }) : `cannot resolve manifest for "${target}" (tried crates/*/Cargo.toml, client/crates/*/Cargo.toml)`);
    return 2;
  }
  const cmds = verifyCommands(resolved.manifest, { xwin, local, cwd: process.cwd() });
  if (dry) {
    for (const c of cmds) console.log(c.join(" "));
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
    console.log("ssh game-server (build-box):");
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

async function cmdPack(args: string[]): Promise<number> {
  const json = wantsJson(args);
  const target = args.find((a) => !a.startsWith("--")) ?? ".";
  const resolved = await resolveManifest(target);
  const dir = resolved ? path.dirname(resolved.manifest) : path.resolve(target);
  const pkg = resolved?.pkg ?? path.basename(dir);
  const status = gitOut(["status", "-sb"], dir).split(/\r?\n/).filter(Boolean).slice(0, 16);
  const log = gitOut(["log", "--oneline", "-3"], dir).split(/\r?\n/).filter(Boolean);
  const srcDir = existsSync(path.join(dir, "src")) ? path.join(dir, "src") : dir;
  const sym = await scanSymbolsRich([srcDir], 120);
  const hits = await findArtifacts(pkg);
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

// ---------- main ----------

export function suiteHelp(): string {
  const lines: string[] = ["openark — the OpenARK command suite", "", "internal:"];
  for (const [name, meta] of Object.entries(INTERNAL)) lines.push(`  ${name.padEnd(18)} ${meta.blurb}`);
  const groups = [...new Set(REGISTRY.map((e) => e.group))];
  for (const g of groups) {
    lines.push(`\n${g}:`);
    for (const e of REGISTRY.filter((x) => x.group === g && x.name !== "verify")) {
      lines.push(`  ${e.name.padEnd(18)} ${e.blurb}`);
    }
  }
  lines.push("", "standard flags: --json  --dry-run  --repo=asa|ark  --help");
  lines.push("delegated commands pass all other args through untouched (`openark <cmd> --help` shows that tool's own usage).");
  lines.push("full map: docs/OPENARK_CLI.md");
  return lines.join("\n");
}

export async function main(argv: string[]): Promise<number> {
  const [cmd, ...rest] = argv;
  if (!cmd || cmd === "--help" || cmd === "-h" || cmd === "help") {
    console.log(suiteHelp());
    return 0;
  }
  switch (cmd) {
    case "pack":
      return cmdPack(rest);
    case "handoff":
      return cmdHandoff(rest, fileURLToPath(new URL("../../STATE.md", import.meta.url)));
    case "symbols":
    case "sym":
      return cmdSymbols(rest);
    case "files":
      return cmdFiles(rest);
    case "artifacts":
    case "art":
      return cmdArtifacts(rest);
    case "verify":
      return cmdVerify(rest);
    case "search":
      return cmdSearch(rest);
    case "env":
      return cmdEnv(rest);
  }
  const entry = REGISTRY.find((e) => e.name === cmd);
  if (entry) return delegate(entry, rest);
  console.log(`openark: unknown command "${cmd}"\n\n${suiteHelp()}`);
  return 2;
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)));
}

#!/usr/bin/env bun
// openark.ts — OpenARK's root CLI, engine selection, and command registry.
// 4thwall check: this PC — every verb drives this PC's worktree, rig, PDB or the box over ssh, so compute's
// hook never moves `bun tools/openark.ts ...` to a Linux box.
import { existsSync, statSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { cmdHandoff, handoffUsage } from "./openark-handoff";
import { commandError, gitOut, humanSize, runCapture, runCaptureTimeout, wantsJson } from "./openark-shared";
export { humanSize };
import { cmdFastCheck, cmdPruneWorktrees } from "./openark-ops";
export * from "./openark-ops";
import { cmdHygieneCheck, cmdMapsCheck, cmdOffsetLint, cmdStockDrift } from "./openark-hygiene";
export { BANNED_DOC_PHRASES, HYGIENE_DOC_FILES, checkHygiene } from "./openark-hygiene";
import { buildNativeInvocation, isNativeDisabled, tryNativeCli } from "./openark-native";
export { buildNativeInvocation, isNativeDisabled, isNativeSubcommand, NATIVE_SUBCOMMANDS, resolveNativeCli, tryNativeCli } from "./openark-native";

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
      // One shared repo-root target/ (`.cargo/config.toml`): engine/standalone roots find artifacts in the parent's target/.
      pats.push(`${r}/../target/release/${name}.*`);
      if (all) {
        pats.push(`${r}/target/release/deps/${name}.*`);
        pats.push(`${r}/../target/release/deps/${name}.*`);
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
    return ["compute", "run", "--no-paid", ...need, "--", ...argv];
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
      for (const pat of ["crates/*/Cargo.toml", "../crates/*/Cargo.toml", "Cargo.toml", "../Cargo.toml"]) {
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
    // Always go through `openark vps sh` (never raw ssh) so host routing stays in one place.
    const selfScript = path.join(import.meta.dir, "openark.ts");
    const r = await runCaptureTimeout(
      [process.execPath, selfScript, "vps", "sh", "--cmd", "hostname; which cargo cargo-xwin spirv-val; ls /usr/share/vulkan/icd.d/lvp_icd.json 2>/dev/null; echo ok"],
      30_000,
    ).catch((e) => ({ code: -1, out: String(e) }));
    const lines = r.out.split(/\r?\n/).map((l) => l.trim()).filter(Boolean).slice(0, 8);
    remoteFacts = lines.length ? lines : { error: `openark vps sh exited ${r.code}: ${r.out.slice(0, 160)}` };
  }
  return {
    platform: process.platform,
    arch: process.arch,
    bun: process.versions.bun ?? null,
    cwd: process.cwd(),
    repos: { ark: roots.ark ?? null },
    which,
    computeStatus,
    gpu,
    ...(remoteFacts !== undefined ? { remote: remoteFacts } : {}),
  };
}

// ---------- registry (delegations to existing tools) ----------

export type RepoId = "ark";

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
  /** The script handles --dry-run/--help itself; the launcher passes them through. */
  ownsFlags?: boolean;
}

export const REGISTRY: Delegation[] = [
  // build & check
  { name: "dev-check", group: "build", blurb: "fast first check after ANY edit: auto-detects changed files and checks game API, hygiene, Windows client, Linux server + tests, and TS in parallel (all errors at once)", script: { ark: "../tools/dev-check.ts" }, ownsFlags: true },
  { name: "loop-budget", group: "build", blurb: "regression gate for fast ARK dev-loop latencies (lookup, mod ui, mod api) and multi-platform coverage (fails closed on slip)", script: { ark: "../tools/loop-budget.ts" }, ownsFlags: true },
  { name: "ship-artifacts", group: "build", blurb: "content-addressed build-once-ship-unchanged artifact cache (`key|verify|show <win-client|linux-server|panel> [<rev>]`)", script: { ark: "../tools/ship-artifacts.ts" }, ownsFlags: true },
  { name: "check", group: "build", blurb: "the one test gate: every TS + Rust test in parallel, tsc, lints, 10 slowest tests", script: { ark: "../tools/check.ts" } },
  { name: "native-check", group: "build", blurb: "batched cloud Linux cargo test (+clippy, +ark-server build) for games/evolved crates in ONE compute run: `--crates <a,b|all> --profile <fast|debug|release> [--clippy] [--build-server [--out <path>]] [--dry-run]`", script: { ark: "../tools/native-check.ts" }, ownsFlags: true },
  { name: "train", group: "package", blurb: "ship what landed to players when Jon says: `status` lists what waits (hotfixes first, player-facing vs not), `--dry-run` the plan; ships server (vps live) -> panel -> maps healthy -> client (app-release); ledger target/train.jsonl", script: { ark: "../tools/train.ts" }, ownsFlags: true },
  { name: "ingame", group: "package", blurb: "the release proof the train requires (ask 75 + lighter gate + room-based PC smoke): non-smoke probes run as code/simulation/replays (`code <id>`); only `client-join` runs on Jon's PC when CPU/RAM/GPU room holds (`pc-smoke client-join`, no idle wait); `verify [<rev>]`, `plan`, `run [--probe <id>]`, `show`, `host`, `score`", script: { ark: "../tools/ingame/ingame.ts" }, ownsFlags: true },
  { name: "app-release", group: "package", blurb: "release to players: payload-only (no exe, no site) when app sources are unchanged, else payload + CI exe + verify + site", script: { ark: "../tools/app-release.ts" }, ownsFlags: true },
  { name: "client-compile", group: "build", blurb: "the Windows client compile (payload, loader, installer for x86_64-pc-windows-msvc on a door runner, never this PC): `verify [<rev>]` exits 0 when that client tree passed, `ensure [<rev>]` compiles it now if not (reload requires it), `key [<rev>]`, `provision` (pinned ShooterGame.pdb + target on every runner, then warm every door slot at origin/main for the Windows and Linux door compiles); the door runs it before every client land", script: { ark: "../tools/gate/windows-client.ts" }, ownsFlags: true },
  { name: "installer-test", group: "build", blurb: "OpenARK.exe Rust tests with live log, heartbeat, timeout and game-launch guard", script: { ark: "../tools/installer-test.ts" } },
  { name: "rust-loop", group: "build", blurb: "Start with plan for the saved offline score and ordered Rust server goals. Use port for the movement scoreboard (stock functions copied and checked line by line), score [--refresh | --json] on its own, drift to check gameplay numbers against the decompiled stock function, quick [--api] for RPCs, focus <scenario> [--watch] for unit tests during edits, check for tests, audit for saves or serve/status/stop for isolated validation.", script: { ark: "../tools/rust-loop.ts" }, ownsFlags: true },
  // run & prove
  { name: "mod", group: "run", blurb: "build/add an ARK mod without launching ARK (2 min make, 5 s add): `new <name> --kind ui|server` scaffolds + stamps `Mod-started:`, `clock` fails past 2 min, `add-clock` fails past 5 s, `ui [scene]` renders UI to PNG, `check [filter]` runs the game-API pass and pure Rust tests", script: { ark: "../tools/mod.ts" }, ownsFlags: true },
  { name: "reload", group: "run", blurb: "after a land: put what landed into Jon's game and every map once (batched, one at a time, seamless for all players), show the what-changed card, record live/used/error per commit; status [<sha>] reads it, swaps [--html] reads live/test swap logs vs full restart, audit flags reloads outside it", script: { ark: "../tools/reload.ts" }, ownsFlags: true },
  { name: "dev", group: "run", blurb: "live sync, no release or restart: payload into the running Tiny ARK (--full: Steam install), --server <maps>: arkfix + livemods hot-swapped on maps; ends with a per-target table", script: { ark: "../tools/dev.ts" }, ownsFlags: true },
  { name: "grind", group: "run", blurb: "6-cell perf matrix runner + ledger", script: { ark: "tools/grind.ts" } },
  { name: "parity", group: "run", blurb: "A/B perf changes against stock on testmaps from one save, started at one world time, concurrent lockless waves with disjoint CPU pinning + per-unit PSI: world diff + CPU/RAM/disk into tools/parity/records/ (list | run <case>... [--background] | status | wait <id> | down <id> | diff | gate)", script: { ark: "../tools/parity/run.ts" }, ownsFlags: true },
  { name: "tiny-bench", group: "run", blurb: "Tiny Install stage charts, metrics and recorded sessions", script: { ark: "../tools/tiny-bench.ts" } },
  { name: "bench", group: "run", blurb: "boot/measure server or client bench", script: { ark: "tools/bench/run.ts" } },
  { name: "perf-loop", group: "run", blurb: "client performance work without launching ARK: `record` (one hidden rig session, only when no ARK of the player's is open) saves real frames, call stacks and memory per scene at the pinned settings; `play` shows FPS and freezes in the player's own last hour; `scenes` lists them", script: { ark: "../tools/perf-loop.ts" }, ownsFlags: true },
  { name: "load-profile", group: "run", blurb: "ranked game-thread table for ARK's synchronous map/mods loads (--win64 <dir> [--map <name>] [--json])", script: { ark: "../tools/load-profile.ts" }, ownsFlags: true },
  { name: "ps", group: "run", blurb: "rig slots (rig-1/rig-2), running ARK processes and VPS testmaps with lease owner, branch, age and expiry", script: { ark: "../tools/play/instances.ts" }, prefix: ["ps"], ownsFlags: true },
  { name: "agent-e2e", group: "run", blurb: "end-to-end in-game agent driver: launch -> settings/console/browser/join/play steps with timed JSON report (--dry-run uses a fake pipe)", script: { ark: "../tools/agent-e2e.ts" }, ownsFlags: true },
  { name: "sim", group: "run", blurb: "Tier-0 cooked-asset & formula simulator: inspect uassets, taming, sweeps, supply crates, live calibration (no game launch)", script: { ark: "../tools/sim/sim.ts" }, ownsFlags: true },
  // server & live
  { name: "live", group: "server", blurb: "one truth read live from running maps, panel & clients vs cluster/wanted.json (`--brief`, `diff`, `check`, `watch`, `gaps`, `--json`)", script: { ark: "../tools/live-truth.ts" }, ownsFlags: true },
  { name: "sweep", group: "server", blurb: "30 s in-place sweep across all servers, settings & connected clients (`plan`, `sim`, `rollback`, `status`, `--dry-run`, `--audience jon|all`)", script: { ark: "../tools/sweep.ts" }, ownsFlags: true },
  { name: "server", group: "server", blurb: "every server owner action over HTTPS, no SSH: `openark server <cmd>` (help lists them), `openark server mcp` (MCP stdio)", script: { ark: "../tools/server-mcp.ts" }, ownsFlags: true },
  { name: "vps", group: "server", blurb: "ASE cluster/host operations; no args lists every verb with an example (never raw ssh to the game host)", script: { ark: "tools/vps.ts" }, ownsFlags: true },
  { name: "ship", group: "server", blurb: "ship ASE payloads live (vps.ts ship)", script: { ark: "tools/vps.ts" }, prefix: [] },
  { name: "ram", group: "server", blurb: "server RAM audit + heap profiles", script: { ark: "tools/ram-audit.ts" } },
  { name: "compat-scenarios", group: "server", blurb: "list, show, run offline tests or evaluate capture evidence for player scenarios", script: { ark: "../tools/compat-scenarios.ts" }, ownsFlags: true },
  { name: "stock-observe", group: "server", blurb: "record native actor transitions and links on a private Island clone, review <run-dir> or verify <run-dir> <starting.ark>", script: { ark: "../tools/stock-observe.ts" }, ownsFlags: true },
  { name: "stock-compare", group: "server", blurb: "moves: replay movement for all scored captures in ~30 s and group differing replies; moves --at <ts> shows stock vs Rust side by side. Also pin recordings and loop through gameplay, comparisons and cold rejoins. Compare ASE sessions, replay on a clone, or review <run-dir>", script: { ark: "../tools/stock-compare.ts" }, ownsFlags: true },
  { name: "chat", group: "server", blurb: "Jon's in-game chat as a control line for his server (Gemini Helium on Vertex): `ai <request>` changes live settings on his map in seconds or queues a mod idea through build, checks and hot swap; only while he is alone on the map (watch | ask <text> --map <map> [--dry-run] | undo | log | mod-run <id>)", script: { ark: "../tools/chat-agent.ts" }, ownsFlags: true },
  { name: "server-ledger", group: "server", blurb: "static completeness ledger for the pure-Rust ASE server vs the true PDB denominator (338+ Server* / Client*+Multicast* RPCs, GetLifetimeReplicatedProps classes): `--json [--category <area>] [--only <MISSING_FROM_LAYOUT|NOOP_OR_DROPPED|HARDCODED_STUB|STATE_ONLY|LIVE_WIRED>]`", script: { ark: "../tools/server-ledger.ts" }, ownsFlags: true },
  { name: "diag-reports", group: "server", blurb: "opt-in client diagnostics + server crash/restart reports (--since 24h|7d, --crash, --json, --file)", script: { ark: "../tools/diag-reports.ts" } },
  // package & install
  { name: "thin", group: "package", blurb: "ASE thin-client installer: pack/setup", script: { ark: "tools/install-ase-thin.ts" } },
  { name: "publish-dll", group: "package", blurb: "sign + publish ASE client loader/payload DLLs", script: { ark: "tools/publish-client-dll.ts" } },
  { name: "seed", group: "package", blurb: "ASE thin seed (minimal Steam depot fetch)", script: { ark: "tools/ase-thin-seed.ts" } },
  // data & binaries
  { name: "lookup", group: "data", blurb: "instant (<150 ms) unified ARK engine lookup: client + server offsets, symbols, vtables, linux.rs, decompile signature (--src for pseudo-C), and existing OpenARK bindings", script: { ark: "../tools/lookup.ts" }, ownsFlags: true },
  { name: "assets", group: "data", blurb: "cooked asset catalog/search/export", script: { ark: "tools/ark-assets.ts" } },
  { name: "sdk", group: "data", blurb: "ARK SDK/binary index CLI (client+server+linux)", script: { ark: "tools/ark-sdk.ts" } },
  { name: "pkg", group: "data", blurb: "ASE cooked packages through arkpkg on the game host's Content, byte for byte (roundtrip | props | fields | show <file>) and class defaults against a stock testmap (defaults)", script: { ark: "../tools/pkg.ts" }, ownsFlags: true },
  { name: "map", group: "data", blurb: "the generated PDB map: every type, field offset, enum, vtable slot, function and global of the client and server PDBs as Rust crates in the private openark-engine repo, Linux offsets from the server's reflection data (gen [client|server|all] | linux | check | where)", script: { ark: "../tools/map.ts" }, ownsFlags: true },
  { name: "decompile", group: "data", blurb: "private Ghidra analysis (gen, resume, audit or retry <server|client>, where). Read a completed function with openark pdb client src <name>", script: { ark: "../tools/decompile.ts" }, ownsFlags: true },
  { name: "difftest", group: "server", blurb: "a Rust port of one server function (openark-engine ports/<name>) against stock on real calls: live in a testmap, or record once and replay in ~1 s (<port> | record <port> | replay <port>)", script: { ark: "../tools/difftest.ts" }, ownsFlags: true },
  { name: "floor", group: "server", blurb: "what a stock server holds, measured, for the native Rust server's estimate: RSS by mapping, jemalloc heap by subsystem, UObjects by class on a stock testmap (ram [--map TheIsland] [--from-save])", script: { ark: "../tools/floor.ts" }, ownsFlags: true },
  { name: "net", group: "data", blurb: "Record an ASE testmap session with the rig, pull its private recording, or convert <recording.bin> <out.jsonl> [--peer <ip:port>] for offline replay", script: { ark: "../tools/net.ts" }, ownsFlags: true },
  { name: "maps", group: "data", blurb: "rectified map PNG art generation/upload", script: { ark: "tools/gen-map-art.ts" } },
  { name: "panel-data", group: "data", blurb: "panel settings audit (game exe vs settings.json)", script: { ark: "tools/gen-panel-data.ts" } },
  // meta & setup
  { name: "have", group: "meta", blurb: "one way in for 'I want to do X, what do we already have?': live CLIs, crates, scripts, overlaps, openark-engine, unlanded branches & sibling repos (`<words...>`, `--domains`, `--audit`, `--check`)", script: { ark: "../tools/have.ts" }, ownsFlags: true },
  { name: "setup-worktree", group: "meta", blurb: "worktree bootstrap (links, junctions, cache)", script: { ark: "tools/worktree-setup.ts" } },
  { name: "timeacct", group: "meta", blurb: "agent wall-time accounting from transcripts", script: { ark: "tools/timeacct.ts" } },
  { name: "users-see", group: "meta", blurb: "enforce 'Users see:' line on UI/gameplay changes", script: { ark: "tools/check-users-see.ts" } },
  { name: "usage", group: "meta", blurb: "rank agent tool/command usage + failures from transcripts", script: { ark: "../tools/usage.ts" } },
];

const INTERNAL: Record<string, { blurb: string; usage: string }> = {
  commands: { blurb: "list commands and their engine targets", usage: "openark commands [--json]" },
  asset: { blurb: "dump a cooked .uasset/.umap: every tagged value, bones, material params, references (native Blood, read-only)", usage: "openark asset dump <file.uasset|/Game/Path|Name>... [--filter <substr>] [--inherit] [--json] [--content <dir>]" },
  pack: { blurb: "one-screen brief pack: git + symbols + artifacts for a crate", usage: "openark pack <crate|path> [--engine=ase] [--json]" },
  handoff: { blurb: "list/read ephemeral handoff docs (%TEMP%/opencode/openark-handoffs; quick same-repo jobs use concise inline prompts)", usage: handoffUsage },
  symbols: { blurb: "pub fn/struct/enum/const map for .rs files", usage: "openark symbols <path...> [--max=N] [--json]" },
  files: { blurb: ".rs files + line counts", usage: "openark files <path> [--json]" },
  artifacts: { blurb: "newest built dll/exe/rlib/pdb by stem (+sha256)", usage: "openark artifacts <stem> [--engine=ase] [--all] [--json]" },
  verify: { blurb: "remote cargo test (+xwin) for one crate, summary only", usage: "openark verify <crate|path> [--engine=ase] [--xwin] [--local] [--dry-run] [--json]" },
  search: { blurb: "capped regex search over repo files (one dialect for rg/grep/Select-String)", usage: "openark search <pattern> [path...] [--max=N] [--files] [--json]" },
  env: { blurb: "local + compute + GPU (+ optional game host) environment facts, one call", usage: "openark env [--remote] [--json]" },
  "prune-worktrees": { blurb: "fail-closed pruner for clean, merged worktrees (+branches); dry-run by default", usage: "openark prune-worktrees [--dry-run|--apply] [--min-age-min <N>] [--branch <name>] [--json]" },
  "fast-check": { blurb: "canonical --lib cargo checks (warnings=deny workspaces, never toggles RUSTFLAGS)", usage: "openark fast-check [--remote] [--dry-run] [--json]" },
  "hygiene-check": { blurb: "fail-closed root docs + docs/, doc-drift, rails ratchet, FString and new raw-offset-arithmetic gate (no line-count limits)", usage: "openark hygiene-check [--json] [--tighten] | --rules <path> (rails counts and banned patterns for one file)" },
  "maps-check": { blurb: "validate README capability-map, tools/have-map.json, and panel static/dist freshness", usage: "openark maps-check [repo_root] [--json]" },
  "offset-lint": { blurb: "check branch diff vs origin/main for new raw offset arithmetic on game pointers", usage: "openark offset-lint [repo_root] [--json]" },
  "stock-drift": { blurb: "ratchet uncited float literals in server/movement gameplay code against tools/hygiene-drift-baseline.json", usage: "openark stock-drift [path...] [--json]" },
  pdb: { blurb: "native binary-decompile (zero Java) + pdbscan fallback for client|server|payload: src, struct, fields, symbols, search, disasm, sym, xrefs", usage: "openark pdb <client|server|payload> <src|struct|fields|symbols|search|disasm|sym|xrefs> <arg...> [--out <file>] | where (openark pdb help: verbs + examples)" },
  hook: { blurb: "native Blood runtime-hook (zero V8/Frida): inject, hook, trace, read/write memory, symbols, unhook in live processes", usage: "openark hook server [Class::Method...] [--seconds N] | <inject|hook|trace|events|read|write|symbols|unhook|list|modules|ping|lib> [args...]" },
};

export function openarkRoots(fromFile: string = import.meta.url): Partial<Record<RepoId, string>> {
  const root = fileURLToPath(new URL("../", fromFile));
  const out: Partial<Record<RepoId, string>> = {};
  for (const id of ["ark"] as RepoId[]) {
    const dir = path.join(root, "ark-render");
    if (existsSync(dir)) out[id] = dir;
  }
  return out;
}

function underRoot(root: string, file: string): boolean {
  const rel = path.relative(root, file);
  return rel !== ".." && !rel.startsWith(`..${path.sep}`) && !path.isAbsolute(rel);
}

function cwdRepoId(roots: Partial<Record<RepoId, string>>, cwd: string = process.cwd()): RepoId | null {
  for (const id of ["ark"] as RepoId[]) {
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
  const available = (["ark"] as RepoId[]).filter(
    (id) => roots[id] && (entry.script?.[id] || entry.bin?.repo === id),
  );
  if (!available.length) return null;
  if (flag) return available.includes(flag) ? flag : null;
  const fromCwd = cwdRepoId(roots, cwd);
  if (fromCwd && available.includes(fromCwd)) return fromCwd;
  return available[0] ?? null;
}

/** Dispatcher flags before `--`; a command that owns its flags also keeps `--` itself, which its
 *  parser may use (`sim run x -- --seconds 150` dropped it, so the scenario never got its args). */
export function readDispatchFlags(args: string[], ownsFlags = false) {
  const rest: string[] = [];
  let repo: RepoId | null = null;
  let dryRun = false;
  let help = false;
  const json = args.slice(0, args.includes("--") ? args.indexOf("--") : undefined).includes("--json");
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--") {
      return { repo, dryRun, help, json, rest: rest.concat(args.slice(ownsFlags ? i : i + 1)) };
    }
    const selector = /^(--engine|--repo)(?:=(.*))?$/.exec(arg);
    if (selector) {
      const value = selector[2] ?? args[++i];
      const alternate = selector[1] === "--engine" ? "ase" : "ark";
      const selected = value === alternate ? "ark" : null;
      if (!selected) throw new Error(`expected ${selector[1]}=${alternate}`);
      if (repo && repo !== selected) throw new Error("conflicting engine flags");
      repo = selected;
    } else if (!ownsFlags && arg === "--dry-run") dryRun = true;
    else if (!ownsFlags && (arg === "--help" || arg === "-h")) help = true;
    else rest.push(arg);
  }
  return { repo, dryRun, help, json, rest };
}

function engineName(repo: RepoId) {
  return "ase";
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
    ? path.resolve(root, entry.bin.path) + (process.platform === "win32" ? ".exe" : "")
    : path.join(root, entry.script![repo]!);
  const cwd = root;
  const executable = entry.bin ? [target] : [process.execPath, target];
  const argv = [...executable, ...prefix, ...rest];
  if (help || dryRun) {
    const details = { command: entry.name, engine: engineName(repo), cwd, argv };
    if (json) console.log(JSON.stringify(details, null, 1));
    else if (help) console.log(`Usage: openark ${entry.name} [--engine=ase] [--dry-run] [args...]
${entry.blurb}
Target: ${target}
Working directory: ${cwd}`);
    else console.log(`cwd: ${cwd}\nargv: ${JSON.stringify(argv)}`);
    return 0;
  }
  if (!existsSync(target)) {
    const reason = entry.bin ? "binary not built" : "script missing";
    return commandError(`${entry.name}: ${reason}: ${target}`, json);
  }
  // Scripts run from their repo root; OPENARK_CALLER_CWD lets them resolve path arguments as typed.
  const env = { ...process.env, OPENARK_CALLER_CWD: process.env.OPENARK_CALLER_CWD ?? process.cwd() };
  const proc = Bun.spawn(argv, { cwd, env, stdout: "inherit", stderr: "inherit", stdin: "inherit" });
  return proc.exited;
}

// ---------- internal subcommands ----------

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
    console.log(json ? JSON.stringify({ ok: false, error: `cannot resolve manifest for "${target}"` }) : `cannot resolve manifest for "${target}" (tried crates/*/Cargo.toml)`);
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
  console.log(`repos: ark=${facts.repos.ark ?? "-"}`);
  for (const [name, p] of Object.entries(facts.which)) console.log(`which ${name}: ${p ?? "NOT FOUND"}`);
  console.log("compute status --fast:");
  if (Array.isArray(facts.computeStatus)) for (const l of facts.computeStatus) console.log(`  ${l}`);
  else console.log(`  unavailable: ${facts.computeStatus.error}`);
  console.log(`gpu: ${facts.gpu ?? "none/unavailable"}`);
  if (facts.remote !== undefined) {
    console.log("game host (via openark vps):");
    if (Array.isArray(facts.remote)) for (const l of facts.remote) console.log(`  ${l}`);
    else console.log(`  unavailable: ${facts.remote.error}`);
  }
  return 0;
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
  const briefPath = path.join(fileURLToPath(new URL("../", import.meta.url)), "target", "live-brief.txt");
  if (existsSync(briefPath)) {
    try {
      const ageMs = Date.now() - statSync(briefPath).mtimeMs;
      const text = (await Bun.file(briefPath).text()).trim();
      if (text) console.log(`\n## live truth (${Math.round(ageMs / 1000)}s old — refresh: openark live --brief)\n${text}`);
    } catch {}
  }
  return 0;
}

// ---------- main ----------

/** Everything by name plus its blurb: `openark help all` and `openark commands`. */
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
  lines.push("", "--engine=ase selects the ASE engine. --help describes a command without running it.");
  lines.push("--dry-run previews a delegated invocation. --json formats previews and supported reports.");
  return lines.join("\n");
}

const EVERYDAY = `openark: OpenARK's dev commands, run inside the repo. openark <name> --help explains one without running it.

Everyday:
  openark have <words>                              # what already exists for it: look before building
  openark pdb client src UPrimalItem::Use           # what stock does, decompiled (server code: pdb server src <name>)
  openark asset dump Raptor_Character_BP --inherit  # every cooked value, socket and bone: never type one by hand
  openark lookup APrimalDinoCharacter               # offsets, symbols, vtables, signatures, our bindings
  openark check                                     # the shared offline check; Blood code: blood-t3 <pkg> -- test`;

const commandNames = (): string[] => [...Object.keys(INTERNAL), ...REGISTRY.map((e) => e.name)];

/** `openark --help`: one screen. */
export function shortHelp(): string {
  const groups = new Map<string, string[]>([["repo", Object.keys(INTERNAL)]]);
  for (const e of REGISTRY) groups.set(e.group, [...(groups.get(e.group) ?? []), e.name]);
  const lines = [EVERYDAY, "", "All commands:"];
  for (const [group, names] of groups) {
    let line = `  ${`${group}:`.padEnd(9)}`;
    for (const name of names) {
      if (line.length + name.length > 116) {
        lines.push(line.trimEnd());
        line = " ".repeat(11);
      }
      line += `${name} `;
    }
    lines.push(line.trimEnd());
  }
  lines.push("openark help all    every command with its description");
  return lines.join("\n");
}

/** A misspelled command gets the nearest real one, not the whole catalogue. */
export function unknownCommandMessage(cmd: string): string {
  const distance = (a: string, b: string): number => {
    const row = Array.from({ length: b.length + 1 }, (_, i) => i);
    for (let i = 1; i <= a.length; i++) {
      let prev = row[0]!;
      row[0] = i;
      for (let j = 1; j <= b.length; j++) {
        const up = row[j]!;
        row[j] = Math.min(up + 1, row[j - 1]! + 1, prev + (a[i - 1] === b[j - 1] ? 0 : 1));
        prev = up;
      }
    }
    return row[b.length]!;
  };
  const scored = commandNames().map((n) => [cmd.length > 2 && (n.startsWith(cmd) || n.endsWith(`-${cmd}`)) ? 1 : distance(cmd, n), n] as const);
  const [d, near] = scored.sort((a, b) => a[0] - b[0])[0]!;
  const hint = d <= 2 ? ` Did you mean \`openark ${near}\`? (\`openark ${near} --help\`)` : "";
  return `unknown command "${cmd}".${hint} Everyday: openark have <words> | pdb client src <Class::Method> | lookup <name> | check. All: openark --help`;
}

const internalFlags: Record<string, string[]> = {
  commands: [], pack: [], symbols: ["--max"], files: [], artifacts: ["--all"], verify: ["--local", "--xwin"],
  search: ["--max", "--files"], env: ["--remote"], "prune-worktrees": ["--apply", "--dry-run", "--branch", "--min-age-min"], "fast-check": ["--remote", "--dry-run"],
  "hygiene-check": ["--tighten", "--rules"],
  "maps-check": [],
  "offset-lint": [],
  "stock-drift": [],
};

const NATIVE_VPS_SUBS = new Set([
  "", "help", "-h", "--help", "cmd", "sh", "exec", "run-script", "pull",
  "promote", "release", "staging", "rollback", "gate", "wait", "run",
]);
const NATIVE_MOD_SUBS = new Set([
  "", "help", "-h", "--help", "new", "clock", "add-clock", "studio", "ui",
]);

function resolveBloodCliBin(env: Record<string, string | undefined> = process.env): string | null {
  if ((env.OPENARK_USE_BUN ?? "").trim() === "1" || isNativeDisabled(env)) return null;
  if (env.OPENARK_CLI_BIN !== undefined) {
    const override = env.OPENARK_CLI_BIN.trim();
    return override && existsSync(override) ? override : null;
  }
  const binName = process.platform === "win32" ? "openark-cli.exe" : "openark-cli";
  const onPath = Bun.which("openark-cli");
  if (onPath && existsSync(onPath)) return onPath;
  const home = env.HOME ?? env.USERPROFILE ?? os.homedir();
  if (home) {
    for (const candidate of [
      path.join(home, ".local", "bin", binName),
      path.join(home, ".cache", "blood-bins", binName),
    ]) {
      if (existsSync(candidate)) return candidate;
    }
  }
  return null;
}

async function execBloodCli(args: string[], cwd: string): Promise<number | null> {
  const bin = resolveBloodCliBin();
  if (!bin) return null;
  try {
    const env = { ...process.env, OPENARK_CALLER_CWD: process.env.OPENARK_CALLER_CWD ?? process.cwd() };
    const proc = Bun.spawn([bin, ...args], { cwd, env, stdout: "inherit", stderr: "inherit", stdin: "inherit" });
    return await proc.exited;
  } catch {
    return null;
  }
}

async function tryBloodRegistryCommand(
  cmd: string,
  flags: ReturnType<typeof readDispatchFlags>,
  repoRoot: string,
): Promise<number | null> {
  const { repo, dryRun, help, rest } = flags;
  if (repo) return null;
  if (cmd === "lookup" || cmd === "have") {
    return execBloodCli([cmd, "--root", repoRoot, ...rest], process.cwd());
  }
  if (cmd === "server") {
    return execBloodCli(["server", ...rest], process.cwd());
  }
  if (cmd === "setup-worktree" && !dryRun && !help) {
    const arkRoot = path.join(repoRoot, "ark-render");
    const cwd = existsSync(arkRoot) ? arkRoot : repoRoot;
    return execBloodCli(["setup-worktree", ...rest], cwd);
  }
  if (cmd === "vps") {
    const sub = (rest[0] ?? "").replace(/^[A-Za-z]:[\\/]Program Files[\\/]Git(?=[\\/])/, "");
    const offlineInfo = sub === "info" && rest.includes("--offline");
    if (NATIVE_VPS_SUBS.has(sub) || offlineInfo) {
      return execBloodCli(["vps", "--root", repoRoot, ...rest], process.cwd());
    }
    return null;
  }
  if (cmd === "mod") {
    const sub = rest[0] ?? "";
    if (NATIVE_MOD_SUBS.has(sub)) {
      return execBloodCli(["mod", "--root", repoRoot, ...rest], process.cwd());
    }
    return null;
  }
  return null;
}

export async function main(argv: string[]): Promise<number> {
  const [command, ...args] = argv[0] === "help" && argv[1] ? [argv[1], "--help", ...argv.slice(2)] : argv;
  if (command === "all" && argv[0] === "help") {
    console.log(suiteHelp());
    return 0;
  }
  if (!command || command === "--help" || command === "-h" || command === "help") {
    console.log(shortHelp());
    return 0;
  }
  const cmd = command === "sym" ? "symbols" : command === "art" ? "artifacts" : command;
  const repoRoot = path.resolve(fileURLToPath(new URL("../", import.meta.url)));
  if (cmd === "asset") {
    const code = await execBloodCli(["asset", ...args], process.cwd());
    if (code !== null) return code;
    return commandError("asset needs the native openark-cli (from the repo root: blood build openark_cli.main -o ~/.local/bin/openark-cli)", wantsJson(args));
  }
  if (cmd === "status") {
    const code = await execBloodCli(["status", repoRoot, ...args], repoRoot);
    if (code !== null) return code;
  }
  let flags: ReturnType<typeof readDispatchFlags>;
  try {
    flags = readDispatchFlags(args, REGISTRY.some((e) => e.name === cmd && e.ownsFlags));
  } catch (error) {
    return commandError((error as Error).message, wantsJson(args));
  }
  const { repo, dryRun, help, json, rest } = flags;
  const roots = openarkRoots();
  if (cmd === "check" && !repo && !cwdRepoId(roots)) {
    const cwd = fileURLToPath(new URL("../", import.meta.url));
    const check = fileURLToPath(new URL("./check.ts", import.meta.url));
    if (help) {
      console.log("Usage: openark check [--engine=ase] [--dry-run]\nFrom the root, runs the shared offline check.");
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
  if (entry) {
    const nativeRegCode = await tryBloodRegistryCommand(cmd, flags, repoRoot);
    if (nativeRegCode !== null) return nativeRegCode;
    return delegate(entry, flags);
  }
  const meta = INTERNAL[cmd];
  if (!meta || !Object.hasOwn(INTERNAL, cmd)) return commandError(unknownCommandMessage(cmd), json);
  if (help) {
    console.log(`Usage: ${meta.usage}`);
    return 0;
  }
  if (repo && !["pack", "artifacts", "verify"].includes(cmd)) {
    return commandError(`${cmd} does not take --engine`, json);
  }
  const root = repo ? roots[repo] : undefined;
  if (repo && !root) return commandError(`engine ${engineName(repo)} not found`, json);
  if (dryRun && !["handoff", "verify", "prune-worktrees", "fast-check"].includes(cmd)) {
    return commandError(`${cmd} does not take --dry-run`, json);
  }
  if (cmd !== "handoff" && cmd !== "pdb" && cmd !== "hook") {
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
  if (cmd === "pdb") {
    const pdbCode = await execBloodCli(["pdb", "--root", repoRoot, ...rest], process.cwd());
    if (pdbCode !== null) return pdbCode;
  } else if (cmd === "hook") {
    const hookCode = await execBloodCli(["hook", ...rest], process.cwd());
    if (hookCode !== null) return hookCode;
    const rhBin = process.env.OPENARK_RUNTIME_HOOK || Bun.which("runtime-hook") || path.join(os.homedir(), ".local", "bin", process.platform === "win32" ? "runtime-hook.exe" : "runtime-hook");
    if (!existsSync(rhBin)) {
      return commandError("openark hook: runtime-hook is not installed (install from https://github.com/Noisemaker111/runtime-hook into ~/.local/bin)", json, 1);
    }
    const proc = Bun.spawnSync([rhBin, ...rest], { stdout: "inherit", stderr: "inherit", stdin: "inherit" });
    return proc.exitCode ?? 1;
  } else {
    // The native hygiene-check has no mod infra rules; they run here first.
    if (cmd === "hygiene-check" && !rest.some((a) => a.startsWith("--rules"))) {
      const bad = (await import("./mod-infra")).checkModInfra(repoRoot).filter((c) => !c.ok);
      if (bad.length) {
        for (const c of bad) console.error(`VIOLATION ${c.id}: ${c.detail}`);
        return 1;
      }
    }
    const inv = buildNativeInvocation(cmd, rest, { repoRoot, cwd: process.cwd() });
    if (inv) {
      const bloodCode = await execBloodCli(inv.args, inv.cwd);
      if (bloodCode !== null) return bloodCode;
    } else if ((process.env.OPENARK_USE_BUN ?? "").trim() !== "1") {
      const nativeCode = await tryNativeCli(cmd, rest, { repoRoot, cwd: process.cwd() });
      if (nativeCode !== null) return nativeCode;
    }
  }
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
      return cmdHandoff(rest);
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
    case "hygiene-check":
      return cmdHygieneCheck(rest);
    case "maps-check":
      return cmdMapsCheck(rest);
    case "offset-lint":
      return cmdOffsetLint(rest);
    case "stock-drift":
      return cmdStockDrift(rest);
    case "pdb":
      return (await import("./openark-pdb")).cmdPdb(rest);
  }
  return commandError(`missing command handler for ${cmd}`, json);
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)));
}

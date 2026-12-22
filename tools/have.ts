#!/usr/bin/env bun
// have.ts — `openark have`: one fast, live-checked way in for "I want to do X, what do we already have?"
//
// Reads directly from live sources (never a static prose index or daemon, respecting ask 92):
//   - tools/openark.ts (REGISTRY + INTERNAL commands)
//   - ark-render/tools/vps/help.ts (VPS_VERBS)
//   - every Cargo.toml in the repo (+ crate doc comments)
//   - unregistered standalone scripts under tools/ and ark-render/tools/ (+ header comments)
//   - tools/have-map.json (6 domains + overlaps + sibling disambiguation; verified by hygiene-check)
//   - openark-engine/ (map, decompile, portmap notes, ports — via tools/map.ts engineRepo())
//   - unlanded local branches ahead of origin/main + linked worktrees + ~/Projects siblings
//
// Usage:
//   openark have <words...> [--limit <n>] [--json]
//   openark have [--domains] [--json]
//   openark have --audit [--json]
//   openark have --check [--json]
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { mainCheckout } from "../ark-render/tools/lib/env.ts";
import { VPS_VERBS } from "../ark-render/tools/vps/help.ts";
import { engineRepo } from "./map.ts";
import { checkHaveMap, loadCommandSets } from "./openark-hygiene.ts";
import { commandError, flagValue, gitOut, wantsJson } from "./openark-shared.ts";

const ROOT = path.resolve(fileURLToPath(new URL("../", import.meta.url)));
const HAVE_MAP_REL = "tools/have-map.json";
const SKIP_DIRS = new Set([".git", "target", "node_modules", "dist", ".runs", ".cache", "__pycache__"]);

export interface HaveDomain {
  id: string;
  title: string;
  summary: string;
  keywords: string[];
  startWith: string[];
  crates: string[];
  paths: string[];
  reuseBeforeBuilding: string[];
}

export interface HaveOverlap {
  id: string;
  area: string;
  status: string;
  summary: string;
  canonical: string;
  note: string;
}

export interface HaveSibling {
  name: string;
  role: string;
  arkRelated: boolean;
  what: string;
}

export interface HaveMap {
  domains: HaveDomain[];
  overlaps: HaveOverlap[];
  siblings: HaveSibling[];
}

export interface LiveCrate {
  name: string;
  relPath: string;
  doc: string;
}

export interface LiveCommand {
  cmd: string;
  group: string;
  blurb: string;
  source: "openark" | "vps";
  target?: string;
}

export interface LiveScript {
  relPath: string;
  base: string;
  doc: string;
  registered: boolean;
  isShim: boolean;
}

export interface LiveBranch {
  branch: string;
  date: string;
  sha: string;
  subject: string;
  ahead?: number;
}

export interface EngineHits {
  path: string;
  present: boolean;
  portmapNotes: string[];
  ports: string[];
  hasClientMap: boolean;
  hasServerMap: boolean;
  hasServerDecompile: boolean;
  hasClientDecompile: boolean;
}

export function loadHaveMap(root = ROOT): HaveMap {
  const p = path.join(root, HAVE_MAP_REL);
  return JSON.parse(readFileSync(p, "utf8")) as HaveMap;
}

function walkLimited(dir: string, visit: (abs: string, name: string) => void): void {
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return;
  }
  for (const e of entries) {
    if (e.isDirectory()) {
      if (!SKIP_DIRS.has(e.name)) walkLimited(path.join(dir, e.name), visit);
    } else if (e.isFile()) {
      visit(path.join(dir, e.name), e.name);
    }
  }
}

function firstDocComment(filePath: string): string {
  if (!existsSync(filePath)) return "";
  try {
    const lines = readFileSync(filePath, "utf8").split(/\r?\n/, 10);
    for (const raw of lines) {
      const s = raw.trim();
      if (!s || s.startsWith("#!") || s.startsWith("/*") || s === "/**" || s === "*" || s === "*/") continue;
      if (s.startsWith("//!")) return s.slice(3).trim();
      if (s.startsWith("//")) return s.slice(2).trim();
      if (s.startsWith("*")) return s.slice(1).trim();
      break;
    }
  } catch {}
  return "";
}

/** Live scan of every Cargo package (excluding workspace-only root manifests). */
export function scanCrates(root = ROOT): LiveCrate[] {
  const crates: LiveCrate[] = [];
  walkLimited(root, (abs, name) => {
    if (name !== "Cargo.toml") return;
    let text = "";
    try {
      text = readFileSync(abs, "utf8");
    } catch {
      return;
    }
    const nm = /^name\s*=\s*"([^"]+)"/m.exec(text)?.[1];
    if (!nm) return;
    const dir = path.dirname(abs);
    const relPath = path.relative(root, dir).replace(/\\/g, "/");
    let doc = /^description\s*=\s*"([^"]+)"/m.exec(text)?.[1] ?? "";
    if (!doc) doc = firstDocComment(path.join(dir, "src", "lib.rs"));
    if (!doc) doc = firstDocComment(path.join(dir, "src", "main.rs"));
    if (!doc) {
      for (const l of text.split(/\r?\n/)) {
        const s = l.trim();
        if (s.startsWith("# ")) {
          doc = s.slice(2).trim();
          break;
        }
      }
    }
    crates.push({ name: nm, relPath, doc: doc.slice(0, 140) });
  });
  return crates.sort((a, b) => a.name.localeCompare(b.name));
}

/** Reads INTERNAL and REGISTRY from tools/openark.ts plus VPS_VERBS from ark-render/tools/vps/help.ts. */
export async function scanCommands(root = ROOT): Promise<{ commands: LiveCommand[]; registeredScripts: Set<string> }> {
  const registeredScripts = new Set<string>();
  const commands: LiveCommand[] = [];

  if (path.resolve(root) === ROOT) {
    const oa = await import("./openark.ts");
    const openarkSrc = readFileSync(path.join(root, "tools", "openark.ts"), "utf8");
    for (const m of openarkSrc.matchAll(/^\s+"?([a-z0-9-]+)"?:\s*\{\s*blurb:\s*"([^"]+)"/gm)) {
      commands.push({ cmd: `openark ${m[1]}`, group: "internal", blurb: m[2]!, source: "openark" });
    }
    for (const entry of oa.REGISTRY) {
      const target = entry.script?.ark ? path.posix.normalize(`ark-render/${entry.script.ark}`) : undefined;
      if (target) registeredScripts.add(target);
      commands.push({ cmd: `openark ${entry.name}`, group: entry.group, blurb: entry.blurb, source: "openark", target });
    }
    for (const v of VPS_VERBS) {
      commands.push({ cmd: `openark vps ${v.verb}`, group: `vps:${v.group}`, blurb: v.what, source: "vps", target: "ark-render/tools/vps.ts" });
    }
  } else {
    // Fixture-friendly text fallback
    const oaPath = path.join(root, "tools", "openark.ts");
    if (existsSync(oaPath)) {
      const txt = readFileSync(oaPath, "utf8");
      for (const m of txt.matchAll(/\{ name: "([a-z0-9-]+)", group: "([^"]+)", blurb: "([^"]+)"(?:, script: \{ ark: "([^"]+)" \})?/g)) {
        const target = m[4] ? path.posix.normalize(`ark-render/${m[4]}`) : undefined;
        if (target) registeredScripts.add(target);
        commands.push({ cmd: `openark ${m[1]}`, group: m[2]!, blurb: m[3]!, source: "openark", target });
      }
    }
  }
  return { commands, registeredScripts };
}

/** Live scan of runnable scripts under tools/ and ark-render/tools/ (non-test). */
export function scanScripts(root = ROOT, registeredScripts = new Set<string>()): LiveScript[] {
  const out: LiveScript[] = [];
  for (const sub of ["tools", "ark-render/tools"]) {
    const absSub = path.join(root, sub);
    if (!existsSync(absSub)) continue;
    walkLimited(absSub, (abs, name) => {
      if (!/\.(ts|mjs|sh|ps1)$/.test(name) || /\.test\.ts$/.test(name)) return;
      const relPath = path.relative(root, abs).replace(/\\/g, "/");
      const doc = firstDocComment(abs);
      let isShim = false;
      try {
        const st = statSync(abs);
        if (st.size < 1200) {
          const text = readFileSync(abs, "utf8");
          isShim = /\b(?:thin shim|thin re-export shim|compatibility entry point)\b/i.test(text);
        }
      } catch {}
      out.push({
        relPath,
        base: name,
        doc: doc.slice(0, 140),
        registered: registeredScripts.has(relPath),
        isShim,
      });
    });
  }
  return out.sort((a, b) => a.relPath.localeCompare(b.relPath));
}

export function scanEngine(root = ROOT): EngineHits {
  const eng = engineRepo(process.env, mainCheckout(root));
  if (!existsSync(eng)) {
    return {
      path: eng,
      present: false,
      portmapNotes: [],
      ports: [],
      hasClientMap: false,
      hasServerMap: false,
      hasServerDecompile: false,
      hasClientDecompile: false,
    };
  }
  const safeList = (rel: string) => {
    const d = path.join(eng, rel);
    try {
      return readdirSync(d).sort();
    } catch {
      return [];
    }
  };
  return {
    path: eng,
    present: true,
    portmapNotes: safeList("portmap/notes").filter((f) => f.endsWith(".md")).map((f) => f.replace(/\.md$/, "")),
    ports: safeList("ports").filter((f) => existsSync(path.join(eng, "ports", f, "Cargo.toml"))),
    hasClientMap: existsSync(path.join(eng, "map", "client", "index", "types.tsv")),
    hasServerMap: existsSync(path.join(eng, "map", "server", "index", "types.tsv")),
    hasServerDecompile: existsSync(path.join(eng, "decompile", "server", "index.tsv")),
    hasClientDecompile: existsSync(path.join(eng, "decompile", "client", "index.tsv")),
  };
}

/** Fast (<40 ms) list of local branches containing commits not on origin/main. */
export function scanUnlandedBranches(root = ROOT): LiveBranch[] {
  const out = gitOut(
    [
      "for-each-ref",
      "--no-merged=origin/main",
      "--sort=-committerdate",
      "--format=%(refname:short)\t%(committerdate:short)\t%(objectname:short)\t%(subject)",
      "refs/heads",
    ],
    root,
  );
  if (!out) return [];
  return out
    .split(/\r?\n/)
    .filter(Boolean)
    .map((line) => {
      const [branch = "", date = "", sha = "", subject = ""] = line.split("\t");
      return { branch, date, sha, subject };
    });
}

export function scanWorktreeCount(root = ROOT): number {
  const out = gitOut(["worktree", "list", "--porcelain"], root);
  if (!out) return 0;
  return out.split(/\r?\n/).filter((l) => l.startsWith("worktree ")).length;
}

function readGitBranchFast(absPath: string): string {
  try {
    const headPath = path.join(absPath, ".git", "HEAD");
    if (!existsSync(headPath)) return "";
    const head = readFileSync(headPath, "utf8").trim();
    const m = /^ref:\s+refs\/heads\/(.+)$/.exec(head);
    return m ? m[1]! : "(detached)";
  } catch {
    return "";
  }
}

export function scanSiblingDirs(
  root = ROOT,
  map: HaveMap,
  opts: { includeDates?: boolean } = {},
): Array<HaveSibling & { absPath: string; present: boolean; branch?: string; lastDate?: string }> {
  const projectsDir = path.dirname(mainCheckout(root));
  return map.siblings.map((s) => {
    const absPath = path.join(projectsDir, s.name);
    const present = existsSync(absPath);
    if (!present || !existsSync(path.join(absPath, ".git"))) {
      return { ...s, absPath, present };
    }
    const branch = readGitBranchFast(absPath) || "(detached)";
    const lastDate = opts.includeDates ? gitOut(["log", "-1", "--format=%cd", "--date=short"], absPath) : undefined;
    return { ...s, absPath, present, branch, lastDate };
  });
}

/** Re-export checkHaveMap from openark-hygiene.ts (single source of truth). */
export { checkHaveMap };

/** Find same-basename script collisions across tools/ and ark-render/tools/. */
export function findSameBasenameDuplicates(scripts: LiveScript[]): Array<{ base: string; paths: string[] }> {
  const byBase = new Map<string, string[]>();
  for (const s of scripts) {
    if (s.base === "mod.rs") continue;
    const arr = byBase.get(s.base) ?? [];
    arr.push(s.relPath);
    byBase.set(s.base, arr);
  }
  return [...byBase.entries()]
    .filter(([, paths]) => paths.length > 1)
    .map(([base, paths]) => ({ base, paths: paths.sort() }))
    .sort((a, b) => a.base.localeCompare(b.base));
}

function tokenize(query: string): string[] {
  return [...new Set(query.toLowerCase().split(/[^a-z0-9._-]+/).filter((t) => t.length >= 2))];
}

function scoreText(text: string, tokens: string[], weight = 1): number {
  const lc = text.toLowerCase();
  const words = lc.split(/[^a-z0-9._-]+/).filter(Boolean);
  let s = 0;
  for (const t of tokens) {
    if (lc === t) s += 8 * weight;
    else if (words.includes(t)) s += 4 * weight;
    else if (words.some((w) => w.startsWith(t) || (t.length >= 4 && w.endsWith(t)))) s += 2 * weight;
    else if (t.length >= 5 && lc.includes(t)) s += 1 * weight;
  }
  return s;
}

export interface HaveQueryResult {
  query: string;
  ms: number;
  domains: HaveDomain[];
  overlaps: HaveOverlap[];
  commands: LiveCommand[];
  crates: LiveCrate[];
  scripts: LiveScript[];
  branches: LiveBranch[];
  siblings: Array<HaveSibling & { absPath: string; present: boolean; branch?: string; lastDate?: string }>;
  engine: { path: string; present: boolean; matchingNotes: string[]; matchingPorts: string[]; maps: string[] };
}

export async function queryHave(query: string, opts: { root?: string; limit?: number } = {}): Promise<HaveQueryResult> {
  const t0 = performance.now();
  const root = opts.root ?? ROOT;
  const limit = opts.limit ?? 8;
  const tokens = tokenize(query);
  const map = loadHaveMap(root);
  const [{ commands, registeredScripts }, crates, branches, engine] = await Promise.all([
    scanCommands(root),
    Promise.resolve(scanCrates(root)),
    Promise.resolve(scanUnlandedBranches(root)),
    Promise.resolve(scanEngine(root)),
  ]);
  const scripts = scanScripts(root, registeredScripts);
  const siblings = scanSiblingDirs(root, map);

  const scoredDomains = map.domains
    .map((d) => {
      const kwScore = tokens.reduce((acc, t) => acc + (d.keywords.includes(t) ? 10 : d.keywords.some((k) => k.includes(t) || t.includes(k)) ? 4 : 0), 0);
      const txtScore = scoreText(`${d.id} ${d.title} ${d.summary}`, tokens, 2);
      const pathScore = scoreText(d.paths.join(" ") + " " + d.crates.join(" ") + " " + d.startWith.join(" "), tokens, 1);
      return { d, score: kwScore + txtScore + pathScore };
    })
    .filter((x) => x.score > 0)
    .sort((a, b) => b.score - a.score);
  const matchedDomainIds = new Set(scoredDomains.slice(0, 2).map((x) => x.d.id));

  const overlaps = map.overlaps
    .filter((o) => matchedDomainIds.has(o.area) || scoreText(`${o.id} ${o.summary} ${o.canonical} ${o.note}`, tokens) > 0)
    .slice(0, 6);

  const topCommands = commands
    .map((c) => ({ c, score: scoreText(c.cmd, tokens, 4) + scoreText(c.blurb, tokens, 1.5) }))
    .filter((x) => x.score > 0)
    .sort((a, b) => b.score - a.score)
    .slice(0, limit)
    .map((x) => x.c);

  const topCrates = crates
    .map((c) => ({ c, score: scoreText(c.name, tokens, 4) + scoreText(c.relPath, tokens, 1) + scoreText(c.doc, tokens, 1.5) }))
    .filter((x) => x.score > 0)
    .sort((a, b) => b.score - a.score)
    .slice(0, limit)
    .map((x) => x.c);

  const topScripts = scripts
    .map((s) => ({ s, score: scoreText(s.relPath, tokens, 3) + scoreText(s.doc, tokens, 1.5) }))
    .filter((x) => x.score > 0)
    .sort((a, b) => b.score - a.score)
    .slice(0, limit)
    .map((x) => x.s);

  const topBranches = branches
    .map((b) => ({ b, score: scoreText(`${b.branch} ${b.subject}`, tokens, 2) }))
    .filter((x) => x.score > 0)
    .sort((a, b) => b.score - a.score)
    .slice(0, 6)
    .map((x) => x.b);

  const topSiblings = siblings
    .filter((s) => scoreText(`${s.name} ${s.what}`, tokens, 2) > 0 || (s.arkRelated && tokens.some((t) => ["repo", "repos", "clone", "folder", "sibling"].includes(t))))
    .slice(0, 6);

  const matchingNotes = engine.portmapNotes.filter((n) => scoreText(n, tokens) > 0);
  const matchingPorts = engine.ports.filter((p) => scoreText(p, tokens) > 0);
  const maps = [
    engine.hasClientMap ? "client-map" : "",
    engine.hasServerMap ? "server-map" : "",
    engine.hasClientDecompile ? "client-decompile" : "",
    engine.hasServerDecompile ? "server-decompile" : "",
  ].filter(Boolean);

  return {
    query,
    ms: Math.round(performance.now() - t0),
    domains: scoredDomains.slice(0, 2).map((x) => x.d),
    overlaps,
    commands: topCommands,
    crates: topCrates,
    scripts: topScripts,
    branches: topBranches,
    siblings: topSiblings,
    engine: { path: engine.path, present: engine.present, matchingNotes, matchingPorts, maps },
  };
}

function formatQuery(r: HaveQueryResult): string {
  const lines: string[] = [`have "${r.query}"  (${r.ms} ms)`];
  if (r.domains.length) {
    for (const d of r.domains) {
      lines.push(`\n[${d.id}] ${d.title} — ${d.summary}`);
      lines.push(`  start:  ${d.startWith.join(" | ")}`);
      if (d.crates.length) lines.push(`  crates: ${d.crates.join(", ")}`);
      for (const tip of d.reuseBeforeBuilding) lines.push(`  reuse:  ${tip}`);
    }
  }
  if (r.overlaps.length) {
    lines.push(`\nwatch out / overlaps (${r.overlaps.length}):`);
    for (const o of r.overlaps) {
      lines.push(`  [${o.status}] ${o.id}: ${o.summary}`);
      lines.push(`    canonical: ${o.canonical} — ${o.note}`);
    }
  }
  if (r.commands.length) {
    lines.push(`\ncommands (${r.commands.length}):`);
    for (const c of r.commands) lines.push(`  ${c.cmd.padEnd(28)} ${c.blurb.slice(0, 96)}`);
  }
  if (r.crates.length) {
    lines.push(`\ncrates (${r.crates.length}):`);
    for (const c of r.crates) lines.push(`  ${c.name.padEnd(20)} ${c.relPath.padEnd(36)} ${c.doc.slice(0, 68)}`);
  }
  if (r.scripts.length) {
    lines.push(`\nscripts (${r.scripts.length}):`);
    for (const s of r.scripts) {
      const tag = s.registered ? "[cli]" : s.isShim ? "[shim]" : "[tool]";
      lines.push(`  ${tag} ${s.relPath.padEnd(42)} ${s.doc.slice(0, 68)}`);
    }
  }
  if (r.engine.present && (r.engine.matchingNotes.length || r.engine.matchingPorts.length || r.domains.some((d) => d.id === "rewrite"))) {
    lines.push(`\nopenark-engine (${r.engine.path}): ${r.engine.maps.join(", ") || "empty"}`);
    if (r.engine.matchingNotes.length) lines.push(`  portmap notes: ${r.engine.matchingNotes.join(", ")}`);
    if (r.engine.matchingPorts.length) lines.push(`  ports: ${r.engine.matchingPorts.join(", ")}`);
  }
  if (r.branches.length) {
    lines.push(`\nunlanded local branches ahead of origin/main (${r.branches.length}):`);
    for (const b of r.branches) lines.push(`  ${b.date} ${b.sha} ${b.branch.padEnd(38)} ${b.subject.slice(0, 64)}`);
  }
  if (r.siblings.length) {
    lines.push(`\nsibling folders (${r.siblings.length}):`);
    for (const s of r.siblings) lines.push(`  ${s.name.padEnd(22)} [${s.role}]${s.present && s.branch ? ` (${s.branch}, ${s.lastDate ?? "?"})` : ""} ${s.what}`);
  }
  if (!r.domains.length && !r.commands.length && !r.crates.length && !r.scripts.length && !r.branches.length && !r.siblings.length) {
    lines.push("  (no matches — try `openark have --domains` or `openark lookup <Class|Method>` for engine symbols)");
  }
  return lines.join("\n");
}

async function formatDomains(root: string, json: boolean): Promise<number> {
  const map = loadHaveMap(root);
  const [{ commands, registeredScripts }, crates, branches, wtCount, engine] = await Promise.all([
    scanCommands(root),
    Promise.resolve(scanCrates(root)),
    Promise.resolve(scanUnlandedBranches(root)),
    Promise.resolve(scanWorktreeCount(root)),
    Promise.resolve(scanEngine(root)),
  ]);
  const scripts = scanScripts(root, registeredScripts);
  const siblings = scanSiblingDirs(root, map);
  const summary = {
    counts: {
      commands: commands.length,
      crates: crates.length,
      scripts: scripts.length,
      unlandedBranches: branches.length,
      worktrees: wtCount,
      enginePresent: engine.present,
      staleSiblings: siblings.filter((s) => s.present && s.role.startsWith("stale")).map((s) => s.name),
    },
    domains: map.domains,
    overlaps: map.overlaps,
    siblings,
  };
  if (json) {
    console.log(JSON.stringify(summary, null, 2));
    return 0;
  }
  console.log(
    `openark have — ${commands.length} CLI verbs, ${crates.length} crates, ${scripts.length} scripts, ` +
      `${branches.length} unlanded local branches, ${wtCount} worktrees, openark-engine=${engine.present ? "yes" : "no"}`,
  );
  console.log("\nDomains (run `openark have <words>` to search everything, `--audit` for duplicates/drift):");
  for (const d of map.domains) {
    console.log(`  ${d.id.padEnd(13)} ${d.title}`);
    console.log(`                ${d.startWith.slice(0, 6).join(" | ")}`);
  }
  const stale = siblings.filter((s) => s.present && s.role.startsWith("stale"));
  if (stale.length) console.log(`\nStale sibling folders in ~/Projects: ${stale.map((s) => `${s.name} (${s.role})`).join(", ")}`);
  console.log("Not ARK: modding-accelerator (Minecraft), jonpatch (BO3), rust-craft (fleet Rust tools), vigil (standalone anticheat).");
  return 0;
}

async function cmdAudit(root: string, json: boolean): Promise<number> {
  const map = loadHaveMap(root);
  const [{ registeredScripts }, branches, wtCount, engine] = await Promise.all([
    scanCommands(root),
    Promise.resolve(scanUnlandedBranches(root)),
    Promise.resolve(scanWorktreeCount(root)),
    Promise.resolve(scanEngine(root)),
  ]);
  const scripts = scanScripts(root, registeredScripts);
  const sameBasename = findSameBasenameDuplicates(scripts);
  const shims = scripts.filter((s) => s.isShim).map((s) => s.relPath);
  const siblings = scanSiblingDirs(root, map, { includeDates: true });
  const staleSiblings = siblings.filter((s) => s.present && s.role.startsWith("stale"));
  const mapProblems = checkHaveMap(root);
  const audit = {
    ok: mapProblems.length === 0,
    mapProblems,
    sameBasename,
    shims,
    overlaps: map.overlaps,
    staleSiblings,
    unlandedBranchCount: branches.length,
    worktreeCount: wtCount,
    recentUnlanded: branches.slice(0, 12),
    engine,
  };
  if (json) {
    console.log(JSON.stringify(audit, null, 2));
    return audit.ok ? 0 : 1;
  }
  console.log(`openark have --audit (map check: ${audit.ok ? "ok" : `${mapProblems.length} error(s)`})`);
  for (const p of mapProblems) console.log(`  MAP ERROR: ${p}`);
  console.log(`\nSame-basename scripts (${sameBasename.length}):`);
  for (const d of sameBasename) console.log(`  ${d.base.padEnd(20)} ${d.paths.join(" | ")}`);
  console.log(`\nCompatibility shims (${shims.length}):`);
  for (const s of shims) console.log(`  ${s}`);
  console.log(`\nTracked overlaps & traps (${map.overlaps.length}):`);
  for (const o of map.overlaps) console.log(`  [${o.status}] ${o.id} (${o.area}) -> ${o.canonical}`);
  console.log(`\nStale sibling folders (${staleSiblings.length}):`);
  for (const s of staleSiblings) console.log(`  ${s.name.padEnd(22)} ${s.role.padEnd(16)} ${s.branch ?? "-"} ${s.lastDate ?? ""}`);
  console.log(`\nUnlanded local branches ahead of origin/main: ${branches.length}  (linked worktrees: ${wtCount})`);
  for (const b of branches.slice(0, 10)) console.log(`  ${b.date} ${b.sha} ${b.branch.padEnd(38)} ${b.subject.slice(0, 58)}`);
  return audit.ok ? 0 : 1;
}

export async function main(args: string[]): Promise<number> {
  const json = wantsJson(args);
  if (args.includes("--help") || args.includes("-h")) {
    console.log("usage: openark have [<words...>] [--domains] [--audit] [--check] [--limit <n>] [--json]");
    console.log("Live map of everything OpenARK already has (CLIs, crates, scripts, openark-engine, unlanded branches, sibling repos).");
    return 0;
  }
  if (args.includes("--check")) {
    const problems = checkHaveMap(ROOT);
    if (json) console.log(JSON.stringify({ ok: problems.length === 0, problems }, null, 2));
    else if (problems.length === 0) console.log(`have-map: ok (${HAVE_MAP_REL} paths, crates, and commands are real)`);
    else {
      for (const p of problems) console.log(`have-map ERROR: ${p}`);
    }
    return problems.length === 0 ? 0 : 1;
  }
  if (args.includes("--audit")) return cmdAudit(ROOT, json);
  const rawLimit = flagValue(args, "--limit");
  const limit = rawLimit && Number.isFinite(Number(rawLimit)) && Number(rawLimit) > 0 ? Number(rawLimit) : 10;
  const valueFlags = new Set(["--limit"]);
  const words = args.filter((a, i, arr) => !a.startsWith("--") && !valueFlags.has(arr[i - 1] ?? ""));
  if (!words.length || args.includes("--domains")) return formatDomains(ROOT, json);
  const res = await queryHave(words.join(" "), { root: ROOT, limit });
  if (json) console.log(JSON.stringify(res, null, 2));
  else console.log(formatQuery(res));
  return res.domains.length + res.commands.length + rTotal(res) > 0 ? 0 : 1;
}

function rTotal(r: HaveQueryResult): number {
  return r.crates.length + r.scripts.length + r.branches.length + r.siblings.length + r.engine.matchingNotes.length + r.engine.matchingPorts.length;
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)).catch((e) => commandError(String(e), wantsJson(process.argv.slice(2)))));
}

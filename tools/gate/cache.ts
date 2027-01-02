// gate/cache.ts — content-addressed reuse of exact successful suite results.
// Only an exact match of suite contract, every input file, environment, platform and tool
// dependency is a hit. Missing/dirty/invalid entries run the suite (fail closed).
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, realpathSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import type { Counts, Suite, SuiteResult } from "./run.ts";
import { closureFor, type RepoGraph, type Closure } from "./affected.ts";

const posix = path.posix;
const SCHEMA = 1;
// Environment keys that change per shell/systemd/agent invocation without changing test inputs.
const VOLATILE_ENV = new Set([
  "_", "SHLVL", "OLDPWD", "PWD", "RANDOM", "SECONDS", "LINENO", "PPID",
  "INVOCATION_ID", "JOURNAL_STREAM", "SYSTEMD_EXEC_PID", "WINDOWID",
  "OPENCODE_SERVER_PASSWORD",
  // check.ts's process runner forces plain output; that formatting flag is not a check input.
  "FORCE_COLOR", "NO_COLOR", "CLICOLOR", "CLICOLOR_FORCE",
]);
const FIXED_TOOLS = [
  "bun", "bunx", "blood", "node", "git", "bash", "sh", "cargo", "rustc", "rustup",
  "repo-check", "portmap", "perl", "python3", "tsc", "npx",
];

// Hashing a >5 MB compiler/runtime binary once per (real, size, mtime, ctime, ino) is enough;
// small tools are hashed every time so a rewritten script always invalidates the cache.
const bigFileHashes = new Map<string, string>();
const BIG_FILE_CACHE_PATH = path.join(process.env.TMPDIR ?? "/var/tmp", "openark-tool-hash-cache-v1.json");
let bigFileCacheLoaded = false;
let bigFileCacheDirty = false;
function loadBigFileCache(): void {
  if (bigFileCacheLoaded) return;
  bigFileCacheLoaded = true;
  try {
    const raw = JSON.parse(readFileSync(BIG_FILE_CACHE_PATH, "utf8")) as Record<string, string>;
    if (raw && typeof raw === "object") {
      for (const [k, v] of Object.entries(raw)) {
        if (typeof v === "string" && /^[0-9a-f]{64}$/.test(v)) bigFileHashes.set(k, v);
      }
    }
  } catch {
    // Missing or corrupt memo just recomputes exact hashes.
  }
}
function saveBigFileCache(): void {
  if (!bigFileCacheDirty) return;
  bigFileCacheDirty = false;
  try {
    const obj: Record<string, string> = {};
    for (const [k, v] of bigFileHashes) obj[k] = v;
    const tmp = `${BIG_FILE_CACHE_PATH}.${process.pid}.${Date.now()}.tmp`;
    writeFileSync(tmp, JSON.stringify(obj));
    renameSync(tmp, BIG_FILE_CACHE_PATH);
  } catch {
    // Best-effort memo write.
  }
}
function hashFileExact(real: string, size: number, mtimeMs: number): string {
  if (size < 5 * 1024 * 1024) return sha256(readFileSync(real));
  loadBigFileCache();
  let key = `${real}\0${size}\0${mtimeMs}`;
  try {
    const st = statSync(real);
    key = `${real}\0${st.size}\0${st.mtimeMs}\0${st.ctimeMs}\0${st.ino}`;
  } catch {
    // Fall back to passed metadata.
  }
  const cached = bigFileHashes.get(key);
  if (cached) return cached;
  const h = sha256(readFileSync(real));
  bigFileHashes.set(key, h);
  bigFileCacheDirty = true;
  return h;
}

function sha256(data: string | Uint8Array): string {
  const h = createHash("sha256");
  if (typeof data === "string") h.update(data);
  else h.update(data);
  return h.digest("hex");
}

function gitBlobHash(buf: Uint8Array): string {
  const h = createHash("sha1");
  h.update(`blob ${buf.length}\0`);
  h.update(buf);
  return h.digest("hex");
}

function gitOut(root: string, args: string[]): string | null {
  try {
    const r = Bun.spawnSync(["git", ...args], { cwd: root, stdout: "pipe", stderr: "pipe" });
    return r.exitCode === 0 ? r.stdout.toString() : null;
  } catch {
    return null;
  }
}

interface RepoState {
  fingerprint: string;
  ids: Map<string, string>;
}

/**
 * Content identity of the whole working tree visible to git: tracked file blob hashes from the
 * index, overridden with actual working-tree/blob hashes where the worktree differs, plus
 * non-ignored untracked files. Independent of commit/index representation, so an uncommitted
 * manual run and the same tree after committing have the same fingerprint. Null when git fails.
 */
function readRepoState(root: string): RepoState | null {
  const ls = gitOut(root, ["ls-files", "-s", "-z"]);
  if (ls === null) return null;
  const ids = new Map<string, string>();
  for (const rec of ls.split("\0")) {
    if (!rec) continue;
    const tab = rec.indexOf("\t");
    if (tab < 0) continue;
    const meta = rec.slice(0, tab).trim().split(/\s+/);
    const file = rec.slice(tab + 1);
    if (meta.length < 3) continue;
    const stage = meta[2];
    if (stage !== "0") continue;
    ids.set(file, meta[1]!);
  }
  const dirty = new Set<string>();
  const diff = gitOut(root, ["diff", "--name-only", "-z", "HEAD"]);
  if (diff !== null) for (const f of diff.split("\0")) if (f) dirty.add(f);
  const others = gitOut(root, ["ls-files", "--others", "--exclude-standard", "-z"]);
  if (others !== null) for (const f of others.split("\0")) if (f) dirty.add(f);
  for (const f of dirty) {
    const abs = path.join(root, f);
    try {
      ids.set(f, gitBlobHash(readFileSync(abs)));
    } catch {
      ids.set(f, "missing");
    }
  }
  const lines = [...ids.entries()].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)).map(([f, oid]) => `${f}\0${oid}`);
  return { fingerprint: sha256(`repo-state-v1\n${lines.join("\n")}`), ids };
}

export function repoStateFingerprint(root: string): string | null {
  return readRepoState(root)?.fingerprint ?? null;
}

function whichInPath(name: string, pathEnv: string): string | null {
  const dirs = pathEnv.split(path.delimiter).filter(Boolean);
  const exts = process.platform === "win32" ? (process.env.PATHEXT ?? ".EXE;.CMD;.BAT;.COM").split(";").filter(Boolean) : [""];
  for (const dir of dirs) {
    for (const ext of exts) {
      const candidate = path.join(dir, `${name}${ext}`);
      try {
        if (statSync(candidate).isFile()) return candidate;
      } catch {
        // next
      }
    }
  }
  return null;
}

export interface CacheContext {
  root: string;
  dir: string;
  graph: RepoGraph;
  enabled: boolean;
  envKey: string;
  baseKey: string;
  repoState: string | null;
  repoIds: Map<string, string> | null;
  fileHashes: Map<string, string>;
  toolHashes: Map<string, string>;
  env: Record<string, string | undefined>;
}

function envFingerprint(root: string, env: Record<string, string | undefined>): string {
  const entries = Object.entries(env)
    .filter(([k, v]) => v !== undefined && !VOLATILE_ENV.has(k))
    .map(([k, v]) => {
      // A worker box id's suffix changes when a box is recreated; isWorkerCheckout only reads
      // whether it starts with "instabox:". Keep semantic changes, ignore the random suffix.
      if (k === "T3CODE_BOX_UNIT" && v?.trim().startsWith("instabox:")) return [k, "instabox"] as const;
      return [k, v] as const;
    })
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    .map(([k, v]) => `${k}=${v}`);
  return sha256(`env-v3\n${entries.join("\0")}\nroot=${path.resolve(root)}`);
}

function fileHash(ctx: Pick<CacheContext, "root" | "fileHashes" | "repoIds">, rel: string): string {
  const n = rel.replaceAll("\\", "/");
  const memo = ctx.fileHashes.get(n);
  if (memo !== undefined) return memo;
  const oid = ctx.repoIds?.get(n);
  if (oid !== undefined) {
    ctx.fileHashes.set(n, oid);
    return oid;
  }
  let h: string;
  try {
    h = sha256(readFileSync(path.join(ctx.root, n)));
  } catch {
    h = "missing";
  }
  ctx.fileHashes.set(n, h);
  return h;
}

function toolFingerprint(ctx: Pick<CacheContext, "toolHashes" | "env">, name: string): string {
  const memo = ctx.toolHashes.get(name);
  if (memo !== undefined) return memo;
  const pathEnv = ctx.env.PATH ?? ctx.env.Path ?? "";
  let out = `${name}:missing`;
  const found = path.isAbsolute(name) ? name : whichInPath(name, pathEnv);
  if (found) {
    try {
      const real = realpathSync(found);
      const st = statSync(real);
      out = `${name}:${real}:${st.size}:${hashFileExact(real, st.size, st.mtimeMs)}`;
    } catch {
      out = `${name}:unreadable:${found}`;
    }
  }
  ctx.toolHashes.set(name, out);
  return out;
}

function discoveredTools(files: string[], root: string, env: Record<string, string | undefined>): string[] {
  const names = new Set<string>(FIXED_TOOLS);
  for (const f of files) {
    if (!/\.(?:ts|tsx|mts|cts|js|jsx|mjs|cjs|sh)$/.test(f)) continue;
    let text = "";
    try {
      text = readFileSync(path.join(root, f), "utf8");
    } catch {
      continue;
    }
    for (const m of text.matchAll(/\bwhich\s*\(\s*["']([^"']+)["']/g)) names.add(m[1]!);
    for (const m of text.matchAll(/\b(?:spawn|spawnSync|execFile|execFileSync)\s*\(\s*\[?\s*["']([^"'/\\]+)["']/g)) names.add(m[1]!);
  }
  // Environment variables that point at an executable file are tool dependencies too.
  for (const [k, v] of Object.entries(env)) {
    if (!v || VOLATILE_ENV.has(k)) continue;
    if (!/^([A-Z0-9_]*(?:_BIN|_EXE|_CMD|_PATH|_TOOL|_CLI))$/.test(k)) continue;
    if (path.isAbsolute(v) && existsSync(v)) names.add(v);
  }
  return [...names].sort();
}

function cacheDirFor(root: string, env: Record<string, string | undefined>, override?: string): string {
  return override ?? (env.OPENARK_CHECK_CACHE_DIR?.trim() || path.join(path.resolve(root), "target", "openark-check-cache"));
}

export function createCacheContext(
  root: string,
  graph: RepoGraph,
  opts: { env?: Record<string, string | undefined>; cacheDir?: string; enabled?: boolean } = {},
): CacheContext {
  const env = opts.env ?? process.env;
  const enabled = opts.enabled ?? !/^(1|true|yes)$/i.test((env.OPENARK_CHECK_NO_CACHE ?? "").trim());
  const dir = cacheDirFor(root, env, opts.cacheDir);
  const state = readRepoState(root);
  const ctx: CacheContext = {
    root,
    dir,
    graph,
    enabled,
    env,
    envKey: envFingerprint(root, env),
    baseKey: "",
    repoState: state?.fingerprint ?? null,
    repoIds: state?.ids ?? null,
    fileHashes: new Map(),
    toolHashes: new Map(),
  };
  const exe = process.execPath;
  let exeFp = exe;
  try {
    const real = realpathSync(exe);
    const st = statSync(real);
    exeFp = `${real}:${st.size}:${hashFileExact(real, st.size, st.mtimeMs)}`;
  } catch {
    // keep path
  }
  saveBigFileCache();
  ctx.baseKey = sha256(
    [
      `schema=${SCHEMA}`,
      `platform=${process.platform}`,
      `arch=${process.arch}`,
      `bun=${process.versions.bun ?? ""}`,
      `exec=${exeFp}`,
      `env=${ctx.envKey}`,
    ].join("\n"),
  );
  return ctx;
}

function normalizeCmd(cmd: string[]): string[] {
  return cmd.map((a) => (a.startsWith("--reporter-outfile=") ? "--reporter-outfile=<junit>" : a));
}

function suiteContract(suite: Suite): string {
  return JSON.stringify({
    name: suite.name,
    cmd: normalizeCmd(suite.cmd),
    cwd: suite.cwd,
    timeoutMs: suite.timeoutMs,
  });
}

/** Test file named by a tsSuites suite, or null for another suite. */
export function tsTestFileOf(suite: Suite): string | null {
  const m = /^ts\s{3}(.+\.test\.ts)$/.exec(suite.name);
  return m ? m[1]! : null;
}

export type CacheKeySpec =
  | { kind: "test"; testFile: string }
  | { kind: "repo"; extra?: string };

export function suiteCacheKey(ctx: CacheContext, suite: Suite, spec: CacheKeySpec): string | null {
  if (!ctx.enabled) return null;
  if (spec.kind === "test") {
    if (!spec.testFile || !existsSync(path.join(ctx.root, spec.testFile))) return null;
    const closure: Closure = closureFor(ctx.graph, spec.testFile);
    const files = new Set<string>(closure.files);
    const addDir = (dir: string) => {
      for (const f of ctx.graph.files) if (f === dir || f.startsWith(`${dir}/`)) files.add(f);
    };
    for (const d of closure.dirs) addDir(d);
    for (const g of closure.globs) {
      try {
        const glob = new Bun.Glob(g);
        for (const f of ctx.graph.files) if (glob.match(f)) files.add(f);
      } catch {
        return null;
      }
    }
    const sorted = [...files].sort();
    const inputs = sorted.map((f) => `${f}\0${fileHash(ctx, f)}`);
    const env = { ...ctx.env };
    for (const k of Object.keys(suite.env ?? {})) delete env[k];
    const envKey = envFingerprint(ctx.root, env);
    const sandboxKeys = Object.keys(suite.env ?? {}).sort().join(",");
    const tools = discoveredTools(sorted, ctx.root, ctx.env).map((t) => toolFingerprint(ctx, t));
    return sha256(
      [
        ctx.baseKey,
        `test=${spec.testFile}`,
        `contract=${suiteContract(suite)}`,
        `env=${envKey}`,
        `sandbox=${sandboxKeys}`,
        `tools=${tools.join("|")}`,
        `inputs=\n${inputs.join("\n")}`,
      ].join("\n"),
    );
  }
  if (!ctx.repoState) return null;
  const env = { ...ctx.env };
  for (const k of Object.keys(suite.env ?? {})) delete env[k];
  const envKey = envFingerprint(ctx.root, env);
  const tools = discoveredTools([], ctx.root, ctx.env).map((t) => toolFingerprint(ctx, t));
  const nodeModulesMeta = ["node_modules/typescript/package.json", "node_modules/@types/bun/package.json"]
    .map((f) => `${f}\0${existsSync(path.join(ctx.root, f)) ? fileHash(ctx, f) : "missing"}`)
    .join("\n");
  return sha256(
    [
      ctx.baseKey,
      `repo=${ctx.repoState}`,
      `contract=${suiteContract(suite)}`,
      `env=${envKey}`,
      `tools=${tools.join("|")}`,
      `node_modules=\n${nodeModulesMeta}`,
      `extra=${spec.extra ?? ""}`,
    ].join("\n"),
  );
}

interface CachedRecord {
  schema: number;
  key: string;
  name: string;
  ok: boolean;
  ms: number;
  counts?: Counts;
  savedAt: string;
}

function validCounts(c: unknown): c is Counts {
  if (!c || typeof c !== "object") return false;
  const x = c as Record<string, unknown>;
  if (![x.pass, x.fail, x.skip].every((n) => typeof n === "number" && Number.isFinite(n) && n >= 0)) return false;
  if (x.fail !== 0) return false;
  if (!Array.isArray(x.times)) return false;
  return x.times.every((t) => t && typeof t === "object" && typeof (t as { test?: unknown }).test === "string" && typeof (t as { ms?: unknown }).ms === "number" && Number.isFinite((t as { ms: number }).ms));
}

function cacheFile(ctx: CacheContext, key: string): string {
  return path.join(ctx.dir, `v${SCHEMA}-${key}.json`);
}

export function readCachedResult(ctx: CacheContext, key: string, suite: Suite): SuiteResult | null {
  if (!ctx.enabled) return null;
  try {
    const file = cacheFile(ctx, key);
    if (!existsSync(file)) return null;
    const rec = JSON.parse(readFileSync(file, "utf8")) as CachedRecord;
    if (!rec || rec.schema !== SCHEMA || rec.key !== key || rec.name !== suite.name) return null;
    if (rec.ok !== true) return null;
    if (suite.name.startsWith("ts ") && !validCounts(rec.counts)) return null;
    if (rec.counts && !validCounts(rec.counts)) return null;
    if (typeof rec.ms !== "number" || !Number.isFinite(rec.ms) || rec.ms < 0) return null;
    return {
      name: suite.name,
      ok: true,
      ms: 0,
      counts: rec.counts,
      output: "",
      timedOut: false,
      cached: true,
    };
  } catch {
    return null;
  }
}

export function writeCachedResult(ctx: CacheContext, key: string, suite: Suite, result: SuiteResult): boolean {
  if (!ctx.enabled) return false;
  if (!result.ok || result.timedOut) return false;
  if (result.counts && result.counts.fail !== 0) return false;
  if (suite.name.startsWith("ts ") && !result.counts) return false;
  try {
    mkdirSync(ctx.dir, { recursive: true });
    const file = cacheFile(ctx, key);
    const tmp = `${file}.${process.pid}.${Date.now()}.${Math.random().toString(16).slice(2)}.tmp`;
    const rec: CachedRecord = {
      schema: SCHEMA,
      key,
      name: suite.name,
      ok: true,
      ms: result.ms,
      ...(result.counts ? { counts: result.counts } : {}),
      savedAt: new Date().toISOString(),
    };
    writeFileSync(tmp, JSON.stringify(rec));
    renameSync(tmp, file);
    return true;
  } catch {
    try {
      // Best-effort cleanup of a partial temp file; cache write failure never fails a passed suite.
    } catch {}
    return false;
  }
}

/**
 * Content-addressed key for a whole-worktree static command (e.g. openark hygiene-check)
 * that has no test-module closure. Covers every working-tree file, environment, platform and
 * host tool dependency; returns null (uncacheable) when git/repo state cannot be read.
 */
export interface StaticCacheKeyOptions {
  /** Which repo paths' content the command reads. When omitted, all working-tree content keys it.
   *  The full path list is always included so added/deleted files invalidate. */
  content?: (relPath: string) => boolean;
}

export function staticCacheKey(
  root: string,
  name: string,
  extra = "",
  env: Record<string, string | undefined> = process.env,
  opts: StaticCacheKeyOptions = {},
): string | null {
  if (/^(1|true|yes)$/i.test((env.OPENARK_CHECK_NO_CACHE ?? "").trim())) return null;
  const abs = path.resolve(root);
  const state = readRepoState(abs);
  if (!state) return null;
  let repoInput = state.fingerprint;
  if (opts.content) {
    const entries = [...state.ids.entries()].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
    const paths = entries.map(([f]) => f).join("\0");
    const contents = entries.filter(([f]) => opts.content!(f)).map(([f, oid]) => `${f}\0${oid}`).join("\n");
    repoInput = `${sha256(paths)}\n${sha256(contents)}`;
  }

  const toolCtx: Pick<CacheContext, "toolHashes" | "env"> = { toolHashes: new Map(), env };
  const tools = [...new Set(FIXED_TOOLS)].sort().map((t) => toolFingerprint(toolCtx, t));
  let exeFp = process.execPath;
  try {
    const real = realpathSync(process.execPath);
    const st = statSync(real);
    exeFp = `${real}:${st.size}:${hashFileExact(real, st.size, st.mtimeMs)}`;
  } catch {
    // keep path
  }
  saveBigFileCache();
  return sha256(
    [
      "static-v1",
      `name=${name}`,
      `extra=${extra}`,
      `repo=${repoInput}`,
      `env=${envFingerprint(abs, env)}`,
      `platform=${process.platform}/${process.arch}`,
      `bun=${process.versions.bun ?? ""}`,
      `exec=${exeFp}`,
      `tools=${tools.join("|")}`,
    ].join("\n"),
  );
}

interface NamedCacheRecord {
  schema: number;
  name: string;
  key: string;
  ok: true;
  output: string;
  ms: number;
  savedAt: string;
}

function namedCacheFile(root: string, env: Record<string, string | undefined>, key: string): string {
  return path.join(cacheDirFor(root, env), `static-v1-${key}.json`);
}

export function readStaticCache(
  root: string,
  name: string,
  key: string,
  env: Record<string, string | undefined> = process.env,
): { output: string; ms: number } | null {
  try {
    const file = namedCacheFile(root, env, key);
    if (!existsSync(file)) return null;
    const rec = JSON.parse(readFileSync(file, "utf8")) as NamedCacheRecord;
    if (!rec || rec.schema !== SCHEMA || rec.key !== key || rec.name !== name || rec.ok !== true) return null;
    if (typeof rec.output !== "string" || typeof rec.ms !== "number" || !Number.isFinite(rec.ms) || rec.ms < 0) return null;
    return { output: rec.output, ms: rec.ms };
  } catch {
    return null;
  }
}

export function writeStaticCache(
  root: string,
  name: string,
  key: string,
  output: string,
  ms: number,
  env: Record<string, string | undefined> = process.env,
): boolean {
  try {
    mkdirSync(cacheDirFor(root, env), { recursive: true });
    const file = namedCacheFile(root, env, key);
    const tmp = `${file}.${process.pid}.${Date.now()}.${Math.random().toString(16).slice(2)}.tmp`;
    const rec: NamedCacheRecord = { schema: SCHEMA, name, key, ok: true, output, ms, savedAt: new Date().toISOString() };
    writeFileSync(tmp, JSON.stringify(rec));
    renameSync(tmp, file);
    return true;
  } catch {
    return false;
  }
}

export function clearCacheEntry(ctx: CacheContext, key: string): void {
  try {
    rmSync(cacheFile(ctx, key), { force: true });
  } catch {
    // best-effort
  }
}

/** Exported for tests that need to inspect filename handling without touching internals. */
export function cacheCacheFileForTest(ctx: CacheContext, key: string): string {
  return cacheFile(ctx, key);
}

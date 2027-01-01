// gate/affected.ts — real TypeScript module graph plus cross-process/config references,
// used by check.ts and the result cache to identify each test's exact input closure.
import { readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";

const SOURCE_EXTS = new Set([".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"]);
const RESOLVE_EXTS = [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".json"];
const SKIP_DIRS = new Set(["node_modules", "target", ".git", ".runs", ".tear-failures", ".wrangler", ".blood", "build", ".cache"]);
const REGEX_AFTER_WORD = new Set([
  "return", "case", "throw", "else", "do", "typeof", "void", "delete", "in", "of", "new",
  "yield", "await", "instanceof", "as", "satisfies",
]);

const posix = path.posix;
const norm = (p: string) => p.replaceAll("\\", "/").replace(/^\.\//, "");

function walkFiles(root: string): { files: string[]; dirs: string[] } {
  const files: string[] = [];
  const dirs: string[] = [];
  const walk = (relDir: string) => {
    let entries: import("node:fs").Dirent[];
    try {
      entries = readdirSync(path.join(root, relDir), { withFileTypes: true });
    } catch {
      return;
    }
    for (const e of entries) {
      const rel = relDir ? `${relDir}/${e.name}` : e.name;
      if (e.isDirectory()) {
        if (SKIP_DIRS.has(e.name)) continue;
        dirs.push(norm(rel));
        walk(rel);
      } else if (e.isFile()) {
        files.push(norm(rel));
      }
    }
  };
  walk("");
  files.sort();
  dirs.sort();
  return { files, dirs };
}

export interface StringLiteral {
  value: string;
  start: number;
  end: number;
  template: boolean;
}

export interface TsScan {
  code: string;
  literals: StringLiteral[];
}

/**
 * Small JS/TS lexer sufficient for dependency discovery: removes comments, recognizes regex
 * literals so quotes/slashes inside them are not mistaken for strings/comments, and returns
 * string literals (non-dynamic templates included).
 */
export function scanTsSource(text: string): TsScan {
  let code = "";
  const literals: StringLiteral[] = [];
  let i = 0;
  const n = text.length;
  let last = ""; // last significant punctuation/word marker; "" = start/regex allowed
  const regexAllowed = () => last === "" || /^[([{,;:!?&|=+\-*%^~<>]$/.test(last) || REGEX_AFTER_WORD.has(last);

  const readQuoted = (quote: string, start: number): { raw: string; value: string } => {
    let raw = quote;
    let value = "";
    i++;
    while (i < n) {
      const ch = text[i]!;
      raw += ch;
      i++;
      if (ch === "\\" && i < n) {
        const next = text[i]!;
        raw += next;
        value += next === "n" ? "\n" : next === "r" ? "\r" : next === "t" ? "\t" : next;
        i++;
        continue;
      }
      if (ch === quote) break;
      value += ch;
    }
    void start;
    return { raw, value };
  };

  while (i < n) {
    const c = text[i]!;
    const d = text[i + 1];
    if (c === "/" && d === "/") {
      while (i < n && text[i] !== "\n") {
        code += " ";
        i++;
      }
      continue;
    }
    if (c === "/" && d === "*") {
      code += "  ";
      i += 2;
      while (i < n && !(text[i] === "*" && text[i + 1] === "/")) {
        code += text[i] === "\n" ? "\n" : " ";
        i++;
      }
      if (i < n) {
        code += "  ";
        i += 2;
      }
      continue;
    }
    if (c === "'" || c === '"') {
      const start = i;
      const { raw, value } = readQuoted(c, start);
      code += raw;
      literals.push({ value, start, end: i, template: false });
      last = "v";
      continue;
    }
    if (c === "`") {
      const start = i;
      let raw = "`";
      let value = "";
      let dynamic = false;
      i++;
      while (i < n) {
        const ch = text[i]!;
        raw += ch;
        i++;
        if (ch === "\\" && i < n) {
          const next = text[i]!;
          raw += next;
          value += next === "n" ? "\n" : next === "r" ? "\r" : next === "t" ? "\t" : next;
          i++;
          continue;
        }
        if (ch === "$" && text[i] === "{") {
          dynamic = true;
          raw += "{";
          i++;
          let depth = 1;
          let tq: string | null = null;
          while (i < n && depth > 0) {
            const tc = text[i]!;
            raw += tc;
            i++;
            if (tq) {
              if (tc === "\\" && i < n) {
                raw += text[i]!;
                i++;
              } else if (tc === tq) tq = null;
              continue;
            }
            if (tc === "'" || tc === '"' || tc === "`") tq = tc;
            else if (tc === "{") depth++;
            else if (tc === "}") depth--;
          }
          continue;
        }
        if (ch === "`") break;
        value += ch;
      }
      code += raw;
      if (!dynamic) literals.push({ value, start, end: i, template: true });
      last = "v";
      continue;
    }
    if (c === "/" && regexAllowed()) {
      let raw = "/";
      i++;
      let inClass = false;
      while (i < n) {
        const ch = text[i]!;
        raw += ch;
        i++;
        if (ch === "\\" && i < n) {
          raw += text[i]!;
          i++;
          continue;
        }
        if (ch === "[") inClass = true;
        else if (ch === "]") inClass = false;
        else if (ch === "/" && !inClass) break;
      }
      while (i < n && /[a-z]/i.test(text[i]!)) {
        raw += text[i]!;
        i++;
      }
      code += raw;
      last = "v";
      continue;
    }
    if (/[A-Za-z_$]/.test(c)) {
      const m = /^[A-Za-z_$][A-Za-z0-9_$]*/.exec(text.slice(i));
      const word = m?.[0] ?? c;
      code += word;
      i += word.length;
      last = REGEX_AFTER_WORD.has(word) ? word : "v";
      continue;
    }
    if (/[0-9]/.test(c)) {
      const m = /^(?:0[xXbBoO][0-9a-fA-F_]+|\d[\d_]*(?:\.[\d_]*)?(?:[eE][+-]?\d+)?)/.exec(text.slice(i));
      const num = m?.[0] ?? c;
      code += num;
      i += num.length;
      last = "v";
      continue;
    }
    if (/\s/.test(c)) {
      code += c;
      i++;
      continue;
    }
    code += c;
    i++;
    last = c;
  }
  return { code, literals };
}

/** Remove // and /* comments while keeping strings and regexes intact. */
export function stripTsComments(text: string): string {
  return scanTsSource(text).code;
}

/** String literals in comment-stripped TS/JS source (template literals without ${...} only). */
export function extractStringLiterals(code: string): StringLiteral[] {
  return scanTsSource(code).literals;
}

/** Balanced `path.join(...)` / `resolve(...)` call argument texts, including nested calls. */
function findPathJoinCalls(code: string): string[] {
  const out: string[] = [];
  const re = /\b(?:path\.)?(?:join|resolve)\s*\(/g;
  for (const m of code.matchAll(re)) {
    const open = (m.index ?? 0) + m[0].length - 1;
    let depth = 0;
    let i = open;
    let quote: string | null = null;
    for (; i < code.length; i++) {
      const c = code[i]!;
      if (quote) {
        if (c === "\\") {
          i++;
          continue;
        }
        if (c === quote) quote = null;
        continue;
      }
      if (c === "'" || c === '"' || c === "`") {
        quote = c;
        continue;
      }
      if (c === "(") depth++;
      else if (c === ")") {
        depth--;
        if (depth === 0) {
          out.push(code.slice(open + 1, i));
          break;
        }
      }
    }
  }
  return out;
}

function importSpecifiers(code: string): string[] {
  const specs = new Set<string>();
  for (const m of code.matchAll(/\b(?:import|export)\s+(?:type\s+)?(?:[^;"'`]*?\s+from\s*)?["']([^"']+)["']/g)) specs.add(m[1]!);
  for (const m of code.matchAll(/\b(?:import|require)\s*\(\s*["']([^"']+)["']\s*\)/g)) specs.add(m[1]!);
  return [...specs];
}

function resolveModule(fromFile: string, spec: string, fileSet: Set<string>): string | null {
  if (!spec.startsWith(".")) return null;
  const base = posix.normalize(posix.join(posix.dirname(fromFile), spec));
  const cands = [base, ...RESOLVE_EXTS.map((e) => base + e), ...RESOLVE_EXTS.map((e) => `${base}/index${e}`)];
  for (const c of cands) if (fileSet.has(c)) return c;
  return RESOLVE_EXTS.some((e) => spec.endsWith(e)) ? base : `${base}.ts`;
}

interface FileDeps {
  imports: string[];
  refs: string[];
  dirs: string[];
  globs: string[];
  /** Registry dispatches (`script: { ark: "..." }`): followed only when the test mentions the command. */
  conditional: { cmd: string; ref: string }[];
}

function looksLikePath(s: string): boolean {
  if (!s || s.length > 300 || s.includes("\0")) return false;
  if (/[\s<>|$?*{}]/.test(s)) return false;
  if (s.startsWith("http:") || s.startsWith("https:") || s.startsWith("node:") || s.startsWith("bun:") || s.startsWith("data:")) return false;
  if (s.includes("\\")) return false;
  return s.includes("/") || /\.[A-Za-z0-9]{1,8}$/.test(s);
}

interface RefTargets {
  refs: Set<string>;
  dirs: Set<string>;
  virtual: Set<string>;
}

function addExisting(c: string, allFiles: Set<string>, allDirs: Set<string>, out: RefTargets, allowDir = true): boolean {
  c = norm(c);
  if (!c || c === "." || c.startsWith("../") || c.startsWith("/")) return false;
  if (allFiles.has(c)) {
    out.refs.add(c);
    return true;
  }
  if (allDirs.has(c)) {
    // Only an explicitly path-shaped reference names a directory input (blood/cli); a bare
    // word like "sim" must not turn into tools/sim just because it sits in tools/.
    if (allowDir && c.includes("/")) out.dirs.add(c);
    return true;
  }
  return false;
}

function resolveRef(raw: string, fromFile: string, allFiles: Set<string>, allDirs: Set<string>, out: RefTargets) {
  const value = raw.trim();
  if (!value || value.length > 300 || value.includes("\0")) return;
  if (value.startsWith("/")) return;
  const bases = value.startsWith("../") || value.startsWith("./")
    ? [posix.dirname(fromFile)]
    : [posix.dirname(fromFile), ".", "ark-render"];
  let found = false;
  for (const base of bases) {
    const joined = base === "." ? value : posix.join(base, value);
    if (addExisting(joined, allFiles, allDirs, out, value.includes("/"))) found = true;
  }
  if (found) return;
  if (!looksLikePath(value)) return;
  // Keep missing/deleted relative paths as dependencies so deleting a referenced file selects
  // the test that used it, but avoid inventing unrelated root-prefixed virtual paths.
  if (value.startsWith("../") || value.startsWith("./")) {
    const joined = norm(posix.join(posix.dirname(fromFile), value));
    if (!joined.startsWith("../")) out.virtual.add(joined);
  } else if (value.includes("/")) {
    const joined = norm(value);
    if (!joined.startsWith("../")) out.virtual.add(joined);
  }
}

function analyzeSource(sourceFile: string, text: string, fileSet: Set<string>, dirSet: Set<string>): { deps: FileDeps; literals: string[] } {
  const { code, literals } = scanTsSource(text);
  const imports = new Set<string>();
  for (const spec of importSpecifiers(code)) {
    const resolved = resolveModule(sourceFile, spec, fileSet);
    if (resolved) imports.add(resolved);
  }
  const refs = new Set<string>();
  const dirs = new Set<string>();
  const globs = new Set<string>();
  const conditional: { cmd: string; ref: string }[] = [];
  // Registry entries delegate to sibling scripts with `script: { ark: "../tools/x.ts" }`.
  // Keep those contextual to the command so unrelated test files that only import openark.ts
  // do not inherit every registered command's implementation.
  const scriptValues = new Set<string>();
  for (const m of code.matchAll(/name:\s*["']([^"']+)["'][^\n]*?script:\s*\{\s*ark:\s*["']([^"']+)["']/g)) {
    const cmd = m[1]!;
    const raw = m[2]!;
    scriptValues.add(raw);
    const targets = new Set<string>();
    for (const base of [posix.dirname(sourceFile), ".", "ark-render"]) {
      const joined = base === "." ? raw : posix.join(base, raw);
      const c = norm(joined);
      if (fileSet.has(c)) targets.add(c);
    }
    for (const ref of targets) conditional.push({ cmd, ref });
  }
  const out: RefTargets = { refs, dirs, virtual: new Set() };
  const isOpenarkRegistry = sourceFile === "tools/openark.ts";
  if (isOpenarkRegistry && fileSet.has("tools/check.ts")) conditional.push({ cmd: "check", ref: "tools/check.ts" });
  for (const lit of literals) {
    if (lit.value.startsWith("/")) continue;
    if (scriptValues.has(lit.value)) continue;
    // In openark.ts every other .ts literal is a command entrypoint (self or check.ts); static
    // imports are already captured above and dispatched scripts are conditional on the command.
    if (isOpenarkRegistry && /\.(?:ts|tsx|mts|cts|js|jsx|mjs|cjs)$/.test(lit.value)) continue;
    resolveRef(lit.value, sourceFile, fileSet, dirSet, out);
  }
  for (const args of findPathJoinCalls(code)) {
    const vals = extractStringLiterals(args).map((l) => l.value);
    if (!vals.length) continue;
    const combined = norm(vals.join("/"));
    if (combined.startsWith("/")) continue;
    let found = false;
    for (const base of [posix.dirname(sourceFile), ".", "ark-render"]) {
      const joined = base === "." ? combined : posix.join(base, combined);
      if (addExisting(joined, fileSet, dirSet, out, combined.includes("/"))) found = true;
    }
    if (!found && combined.includes("/") && looksLikePath(combined)) {
      for (const base of [posix.dirname(sourceFile), "."]) {
        const joined = norm(base === "." ? combined : posix.join(base, combined));
        if (!joined.startsWith("../")) out.virtual.add(joined);
      }
    }
  }
  for (const m of code.matchAll(/\b(?:new\s+)?Bun\.Glob\s*\(\s*["']([^"']+)["']/g)) {
    const pat = m[1]!;
    if (pat && !pat.startsWith("/")) globs.add(norm(pat));
  }
  for (const v of out.virtual) refs.add(v);
  return {
    deps: { imports: [...imports], refs: [...refs], dirs: [...dirs], globs: [...globs], conditional },
    literals: literals.map((l) => l.value),
  };
}

/** Pure glob match used for affected-file checks (Bun.Glob is the runtime implementation). */
export function matchesGlob(pattern: string, file: string): boolean {
  try {
    return new Bun.Glob(pattern).match(file);
  } catch {
    // Fail toward running a test if a glob cannot be evaluated.
    return true;
  }
}

export interface Closure {
  /** Files whose content/tree membership is part of this test's inputs. */
  files: Set<string>;
  dirs: Set<string>;
  globs: Set<string>;
}

export interface RepoGraph {
  root: string;
  files: string[];
  fileSet: Set<string>;
  dirSet: Set<string>;
  deps: Map<string, FileDeps>;
  literals: Map<string, string[]>;
  tests: string[];
}

const CONFIG_FILES = ["package.json", "tsconfig.json", "bun.lock", "bun.lockb"];

function addPackageConfigs(files: Set<string>, fileSet: Set<string>) {
  const packageDirs = new Set<string>(["."]);
  for (const f of files) {
    let d = posix.dirname(f);
    while (true) {
      if (fileSet.has(d === "." ? "package.json" : `${d}/package.json`)) packageDirs.add(d);
      if (d === ".") break;
      const next = posix.dirname(d);
      if (next === d) break;
      d = next;
    }
  }
  for (const dir of packageDirs) {
    for (const name of CONFIG_FILES) {
      const rel = dir === "." ? name : `${dir}/${name}`;
      if (fileSet.has(rel)) files.add(rel);
    }
  }
}

export function buildRepoGraph(root: string): RepoGraph {
  const { files, dirs } = walkFiles(root);
  const fileSet = new Set(files);
  const dirSet = new Set(dirs);
  const deps = new Map<string, FileDeps>();
  const literals = new Map<string, string[]>();
  for (const file of files) {
    const ext = posix.extname(file).toLowerCase();
    if (!SOURCE_EXTS.has(ext) || file.endsWith(".d.ts")) continue;
    let text = "";
    try {
      text = readFileSync(path.join(root, file), "utf8");
    } catch {
      continue;
    }
    const analyzed = analyzeSource(file, text, fileSet, dirSet);
    deps.set(file, analyzed.deps);
    literals.set(file, analyzed.literals);
  }
  const tests = files.filter((f) => f.endsWith(".test.ts"));
  return { root, files, fileSet, dirSet, deps, literals, tests };
}

export function closureFor(graph: RepoGraph, entry: string): Closure {
  const files = new Set<string>();
  const dirs = new Set<string>();
  const globs = new Set<string>();
  const tokens = new Set<string>();
  const stack = [norm(entry)];
  const drain = () => {
    while (stack.length) {
      const f = stack.pop()!;
      if (files.has(f)) continue;
      files.add(f);
      const d = graph.deps.get(f);
      if (!d) continue;
      // Only the test entry's own literals name commands it invokes; implementation modules can
      // mention unrelated command words as ordinary data.
      if (f === norm(entry)) for (const lit of graph.literals.get(f) ?? []) tokens.add(lit);
      for (const imp of d.imports) if (!files.has(imp)) stack.push(imp);
      for (const ref of d.refs) {
        if (files.has(ref)) continue;
        if (graph.deps.has(ref)) stack.push(ref);
        else files.add(ref);
      }
      for (const dir of d.dirs) dirs.add(dir);
      for (const glob of d.globs) globs.add(glob);
    }
  };
  drain();
  const mentions = (cmd: string) => {
    for (const lit of tokens) if (lit === cmd || lit.startsWith(`${cmd} `)) return true;
    return false;
  };
  for (let grew = true; grew; ) {
    grew = false;
    for (const f of [...files]) {
      const d = graph.deps.get(f);
      if (!d?.conditional.length) continue;
      for (const c of d.conditional) {
        if (!mentions(c.cmd) || files.has(c.ref)) continue;
        stack.push(c.ref);
        grew = true;
      }
    }
    if (grew) drain();
  }
  addPackageConfigs(files, graph.fileSet);
  return { files, dirs, globs };
}

export interface GraphWithClosures extends RepoGraph {
  closureOf(testFile: string): Closure;
  affected(changed: string[]): string[];
}

export function indexRepoGraph(root: string): GraphWithClosures {
  const graph = buildRepoGraph(root);
  const cache = new Map<string, Closure>();
  const closureOf = (testFile: string) => {
    const n = norm(testFile);
    let c = cache.get(n);
    if (!c) {
      c = closureFor(graph, n);
      cache.set(n, c);
    }
    return c;
  };
  const affected = (changed: string[]) => {
    const changedSet = new Set(changed.map(norm));
    if (!changedSet.size) return [];
    return graph.tests.filter((t) => {
      const c = closureOf(t);
      for (const f of c.files) if (changedSet.has(f)) return true;
      for (const dir of c.dirs) {
        for (const ch of changedSet) if (ch === dir || ch.startsWith(`${dir}/`)) return true;
      }
      for (const glob of c.globs) {
        for (const ch of changedSet) if (matchesGlob(glob, ch)) return true;
      }
      return false;
    });
  };
  return { ...graph, closureOf, affected };
}

/** Expand a closure to the repo files whose content it depends on. */
export function closureFiles(graph: RepoGraph, closure: Closure): string[] {
  const out = new Set<string>(closure.files);
  for (const dir of closure.dirs) {
    const prefix = `${dir}/`;
    for (const f of graph.files) if (f === dir || f.startsWith(prefix)) out.add(f);
  }
  for (const glob of closure.globs) {
    for (const f of graph.files) if (matchesGlob(glob, f)) out.add(f);
  }
  return [...out].sort();
}

/** Repo-relative paths for a test's exact input closure (existing files plus deleted deps). */
export function testInputFiles(graph: RepoGraph, testFile: string): string[] {
  const closure = closureFor(graph, testFile);
  const files = closureFiles(graph, closure);
  const n = norm(testFile);
  if (!files.includes(n) && fileExists(graph.root, n)) {
    files.push(n);
    files.sort();
  }
  return files;
}

/** Is a changed file's dependency known to affect `testFile`? */
export function testDependsOn(graph: RepoGraph, testFile: string, changedFile: string): boolean {
  const ch = norm(changedFile);
  const c = closureFor(graph, testFile);
  if (c.files.has(ch)) return true;
  for (const dir of c.dirs) if (ch === dir || ch.startsWith(`${dir}/`)) return true;
  for (const glob of c.globs) if (matchesGlob(glob, ch)) return true;
  return false;
}

/** Static filesystem helpers used by tests. */
export function readRepoFiles(root: string): string[] {
  return walkFiles(root).files;
}

export function fileExists(root: string, rel: string): boolean {
  try {
    return statSync(path.join(root, rel)).isFile();
  } catch {
    return false;
  }
}

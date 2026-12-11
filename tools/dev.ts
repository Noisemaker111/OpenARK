#!/usr/bin/env bun
// dev.ts — one-call preflight/verify for agents (replaces read/grep/compute-discovery loops).
//
//   bun tools/dev.ts ctx <crate|path>        git status+log, symbol map, built artifacts (one screen)
//   bun tools/dev.ts sym <path...>           pub fn/struct/enum/const/type lines for .rs files
//   bun tools/dev.ts files <path>            .rs files + line counts
//   bun tools/dev.ts art <stem> [--all]      newest dll/exe/rlib/pdb by stem in release roots (+sha256)
//   bun tools/dev.ts verify <pkg|path> [--xwin] [--local] [--dry-run]
//                                            cargo test (+ optional xwin check) via compute, summary only
//
// Design rule: every subcommand prints a capped, scannable summary — children get the
// answer in ONE call instead of 10–50 reads/probes. Pure helpers are exported for tests.
import { existsSync, statSync } from "node:fs";
import path from "node:path";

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
    const glob = new Bun.Glob("**/*.rs");
    try {
      for await (const rel of glob.scan({ cwd: abs, onlyFiles: true })) {
        out.push(path.join(abs, rel));
      }
    } catch {
      // missing/unreadable dir — treat as no files
    }
  }
  out.sort();
  return out;
}

export async function scanSymbols(
  targets: string[],
  maxLines = 250,
): Promise<{ lines: string[]; files: number; truncated: boolean }> {
  const files = await rsFiles(targets);
  const lines: string[] = [];
  let truncated = false;
  for (const f of files) {
    const rel = path.relative(process.cwd(), f).replace(/\\/g, "/");
    const hits = parseSymbols(await Bun.file(f).text());
    if (!hits.length) continue;
    for (const h of hits) {
      if (lines.length >= maxLines) {
        truncated = true;
        break;
      }
      lines.push(`${rel}:${h.line} ${h.vis} ${h.kind} ${h.name}`);
    }
    if (truncated) break;
  }
  return { lines, files: files.length, truncated };
}

// ---------- artifacts ----------

export function artifactRoots(cwd: string = process.cwd()): string[] {
  const cands = [cwd, path.dirname(cwd), path.join(cwd, "..", "asa-render"), path.join(cwd, "..", "ark-render")];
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
      const glob = new Bun.Glob(pat);
      let rels: string[] = [];
      try {
        for await (const rel of glob.scan({ onlyFiles: true })) rels.push(rel);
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

// ---------- subcommands ----------

async function cmdSym(args: string[]): Promise<number> {
  const max = Number(args.find((a) => a.startsWith("--max="))?.slice(6) ?? 250);
  const targets = args.filter((a) => !a.startsWith("--"));
  if (!targets.length) {
    console.log("usage: bun tools/dev.ts sym <path...> [--max=N]");
    return 2;
  }
  const { lines, files, truncated } = await scanSymbols(targets, Number.isFinite(max) ? max : 250);
  console.log(lines.join("\n") || "(no pub symbols)");
  console.log(`# ${lines.length} symbols in ${files} files${truncated ? " (truncated)" : ""}`);
  return 0;
}

async function cmdFiles(args: string[]): Promise<number> {
  const targets = args.filter((a) => !a.startsWith("--"));
  const files = await rsFiles(targets.length ? targets : ["."]);
  const rows: Array<[string, number]> = [];
  for (const f of files) {
    const text = await Bun.file(f).text();
    rows.push([path.relative(process.cwd(), f).replace(/\\/g, "/"), text.split(/\r?\n/).length]);
  }
  rows.sort((a, b) => b[1] - a[1]);
  for (const [f, n] of rows.slice(0, 80)) console.log(`${String(n).padStart(6)}  ${f}`);
  console.log(`# ${rows.length} files`);
  return 0;
}

async function cmdArt(args: string[]): Promise<number> {
  const all = args.includes("--all");
  const stem = args.find((a) => !a.startsWith("--"));
  if (!stem) {
    console.log("usage: bun tools/dev.ts art <stem> [--all]");
    return 2;
  }
  const hits = await findArtifacts(stem, all);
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
  const target = args.find((a) => !a.startsWith("--"));
  if (!target) {
    console.log("usage: bun tools/dev.ts verify <pkg|path> [--xwin] [--local] [--dry-run]");
    return 2;
  }
  const resolved = await resolveManifest(target);
  if (!resolved) {
    console.log(`cannot resolve manifest for "${target}" (tried crates/*/Cargo.toml, client/crates/*/Cargo.toml)`);
    return 2;
  }
  const cmds = verifyCommands(resolved.manifest, { xwin, local, cwd: process.cwd() });
  if (dry) {
    for (const c of cmds) console.log(c.join(" "));
    return 0;
  }
  let allOk = true;
  for (const argv of cmds) {
    console.log(`$ ${argv.join(" ")}`);
    const { code, out } = await runCapture(argv, process.cwd());
    const s = summarizeCargoOutput(out);
    const ok = code === 0 && s.ok;
    allOk = allOk && ok;
    console.log(`== ${ok ? "PASS" : "FAIL"} (${argv[0]} ${argv.includes("xwin") ? "xwin" : "test"}) warnings=${s.warnings}`);
    for (const t of s.testResults) console.log(`   ${t}`);
    for (const t of s.failedTests.slice(0, 10)) console.log(`   ${t}`);
    for (const e of s.errors) console.log(`   ${e}`);
    if (!ok && !s.errors.length && code !== 0) {
      const tail = out.split(/\r?\n/).filter(Boolean).slice(-15);
      for (const l of tail) console.log(`   ${l}`);
    }
  }
  console.log(allOk ? "VERIFY PASS" : "VERIFY FAIL");
  return allOk ? 0 : 1;
}

function gitOut(args: string[], cwd: string): string {
  try {
    const r = Bun.spawnSync(["git", ...args], { cwd, stdout: "pipe", stderr: "pipe" });
    return new TextDecoder().decode(r.stdout ?? new Uint8Array()).trim();
  } catch {
    return "";
  }
}

async function cmdCtx(args: string[]): Promise<number> {
  const target = args.find((a) => !a.startsWith("--")) ?? ".";
  const resolved = await resolveManifest(target);
  const dir = resolved ? path.dirname(resolved.manifest) : path.resolve(target);
  const pkg = resolved?.pkg ?? path.basename(dir);
  const status = gitOut(["status", "-sb"], dir);
  const log = gitOut(["log", "--oneline", "-3"], dir);
  console.log(`## ctx ${pkg} (${path.relative(process.cwd(), dir).replace(/\\/g, "/") || "."})`);
  if (status) console.log(status.split(/\r?\n/).slice(0, 16).join("\n"));
  if (log) console.log(log);
  const srcDir = existsSync(path.join(dir, "src")) ? path.join(dir, "src") : dir;
  const sym = await scanSymbols([srcDir], 120);
  console.log(`## symbols (${sym.lines.length}${sym.truncated ? "+" : ""})`);
  console.log(sym.lines.join("\n") || "(none)");
  const hits = await findArtifacts(pkg);
  console.log(`## artifacts (${hits.length})`);
  for (const h of hits) console.log(`${path.basename(h.file)}  ${humanSize(h.size)}  sha256:${h.sha256}  ${h.file}`);
  if (!hits.length) console.log("(none built yet — bun tools/dev.ts verify " + pkg + ")");
  return 0;
}

const USAGE = `dev — one-call preflight/verify for agents
  bun tools/dev.ts ctx <crate|path>
  bun tools/dev.ts sym <path...> [--max=N]
  bun tools/dev.ts files <path>
  bun tools/dev.ts art <stem> [--all]
  bun tools/dev.ts verify <pkg|path> [--xwin] [--local] [--dry-run]`;

export async function main(argv: string[]): Promise<number> {
  const [cmd, ...rest] = argv;
  switch (cmd) {
    case "sym":
      return cmdSym(rest);
    case "files":
      return cmdFiles(rest);
    case "art":
      return cmdArt(rest);
    case "verify":
      return cmdVerify(rest);
    case "ctx":
      return cmdCtx(rest);
    default:
      console.log(USAGE);
      return cmd ? 2 : 0;
  }
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)));
}

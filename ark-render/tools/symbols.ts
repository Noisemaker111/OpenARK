#!/usr/bin/env bun
// symbols.ts — every engine symbol the payload names resolves in ShooterGame.pdb (`bun ark-render/tools/symbols.ts`).
//
// A wrong or runtime-built name compiles, then resolves to nothing in the game and the feature
// stays off quietly. Tiny has no PDB: it resolves through `ark_symbols.bin`, which holds only the
// `?mangled` / `__imp_*` / `??_7Class@@` string literals written out in the payload source.
// 1. Offline: a `?...` literal holding `{` is a `format!` template; the names it builds never reach
//    ark_symbols.bin, so it fails here (write each name out, as `agent/play.rs` SYMS_USE_SLOT does).
// 2. Where ShooterGame.pdb exists, `cargo run -p arkpdb --example payload_symbols` looks up every
//    literal (the same scan that builds ark_symbols.bin) and fails on any the PDB lacks.
// A `?...` string that is not a symbol says so on its line: `// not-a-symbol`.
// `examples/benchcheck.rs` is not scanned: its `?...` strings are substring patterns over vtable slots.
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { arkDir, PAYLOAD_SRC } from "./prologues.ts";

const REPO = resolve(import.meta.dir, "..", "..");
export const MARKER = "// not-a-symbol";

/** `file:line name` for each `?...{...}` literal on a line without the marker. */
export function templateNames(files: { path: string; text: string }[]): string[] {
  const out: string[] = [];
  for (const f of files) {
    f.text.split("\n").forEach((line, i) => {
      if (line.includes(MARKER)) return;
      for (const m of line.matchAll(/"(\?[^"\s\\]*\{[^"\s\\]*)"/g)) out.push(`${f.path}:${i + 1} ${m[1]}`);
    });
  }
  return out;
}

function rustFiles(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) =>
    e.isDirectory() ? rustFiles(join(dir, e.name)) : e.name.endsWith(".rs") ? [join(dir, e.name)] : [],
  );
}

export function payloadFiles(src = PAYLOAD_SRC) {
  return rustFiles(src).map((p) => ({ path: relative(REPO, p).replace(/\\/g, "/"), text: readFileSync(p, "utf8").replace(/\r\n/g, "\n") }));
}

/** Sources whose `?...` literals go into ark_symbols.bin (the release and `openark dev` export the same set). */
export const EXPORT_SOURCES = ["ark-render/crates/ark-render/src", "games/evolved", "ark-render/crates/ark-render/examples/benchcheck.rs"];

/**
 * `pdbscan export-symbols`: writes `outBin`, the compact table of every engine symbol the payload
 * source names, read from the PDB in `win64` and keyed to `exe` (the ShooterGame.exe it will load
 * into; default the one beside the PDB). Every built payload needs a fresh one: a table from an
 * older payload lacks the names newer code calls, and those features stay off on Tiny.
 */
export async function exportSymbols(outBin: string, win64: string, exe = join(win64, "ShooterGame.exe")): Promise<string> {
  const p = Bun.spawn(
    ["cargo.exe", "run", "-q", "--release", "--manifest-path", "games/evolved/arkpdb/Cargo.toml", "--bin", "pdbscan", "--",
      join(win64, "ShooterGame.pdb"), "export-symbols", exe, outBin,
      ...EXPORT_SOURCES.flatMap((d) => ["--src", join(REPO, d)])],
    { cwd: REPO, stdout: "pipe", stderr: "pipe" },
  );
  const text = (await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()])).join("").trim();
  if ((await p.exited) !== 0 || !existsSync(outBin)) throw new Error(`symbol export failed:\n${text.slice(-1500)}`);
  return text.split("\n").at(-1)?.slice(0, 160) ?? "";
}

if (import.meta.main) {
  const templates = templateNames(payloadFiles());
  for (const t of templates) console.log(`BAD  ${t} (a format! template: ark_symbols.bin holds only literal names, write each one out)`);
  if (templates.length) process.exit(1);
  const game = arkDir();
  const cargo = Bun.which("cargo");
  if (!game || !cargo) {
    console.log(`[symbols] PDB check skipped: ${game ? "cargo not on PATH" : "no ShooterGame.pdb (set ARK_DIR to the game folder)"}`);
    process.exit(0);
  }
  const bin = join(game, "ShooterGame", "Binaries", "Win64");
  const p = Bun.spawnSync(
    [cargo, "run", "--quiet", "--profile", "fast", "-p", "arkpdb", "--example", "payload_symbols", "--", bin, relative(REPO, PAYLOAD_SRC)],
    { cwd: REPO, stdout: "inherit", stderr: "inherit" },
  );
  process.exit(p.exitCode ?? 1);
}

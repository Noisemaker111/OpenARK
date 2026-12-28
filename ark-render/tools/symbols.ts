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
// `--write` reads what the payload needs from the game's debug file into `crates/ark-render/generated/` (types, and the
// address table players' games load). GitHub builds the payload from those: it never has the game. Code that names a new
// symbol or binding needs a fresh one, and the test beside this file says so.
// A `?...` string that is not a symbol says so on its line: `// not-a-symbol`.
// `examples/benchcheck.rs` is not scanned: its `?...` strings are substring patterns over vtable slots.
import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { fetchBoxEngine } from "../../tools/pdb-fast.ts";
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
    [Bun.which("cargo") ?? "cargo", "run", "-q", "--release", "--manifest-path", "games/evolved/arkpdb/Cargo.toml", "--bin", "pdbscan", "--",
      join(win64, "ShooterGame.pdb"), "export-symbols", exe, outBin,
      ...EXPORT_SOURCES.flatMap((d) => ["--src", join(REPO, d)])],
    { cwd: REPO, stdout: "pipe", stderr: "pipe" },
  );
  const text = (await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()])).join("").trim();
  if ((await p.exited) !== 0 || !existsSync(outBin)) throw new Error(`symbol export failed:\n${text.slice(-1500)}`);
  return text.split("\n").at(-1)?.slice(0, 160) ?? "";
}

export const FROM_GAME = "ark-render/crates/ark-render/generated";
const NEEDS = "needs.sha256";

/** One hash of everything the files in FROM_GAME were read for: every symbol the payload names, and the bindings' list. */
export function neededFromGame(root = REPO): string {
  const files = EXPORT_SOURCES.flatMap((d) => (d.endsWith(".rs") ? [join(root, d)] : rustFiles(join(root, d))));
  const names = new Set(files.flatMap((f) => [...readFileSync(f, "utf8").matchAll(/"((?:\?|__imp_)[^"\s\\]+)"/g)].map((m) => m[1]!)));
  const bindings = readFileSync(join(root, "games/evolved/arkpdb/src/bindings.rs"), "utf8").replace(/\r\n/g, "\n");
  return createHash("sha256").update([...names].sort().join("\n")).update(bindings).digest("hex");
}

/** Throws when the code asks the game's debug file for something the committed files were not made with. */
export function requireSymbolsFresh(root = REPO): void {
  const had = readFileSync(join(root, FROM_GAME, NEEDS), "utf8").trim();
  if (had !== neededFromGame(root)) {
    throw new Error("the payload names engine symbols or bindings its committed files lack: run `bun ark-render/tools/symbols.ts --write` (a T3 box fetches the game's debug file by itself) and commit ark-render/crates/ark-render/generated");
  }
}

async function writeFromGame(win64: string): Promise<void> {
  const out = join(REPO, FROM_GAME);
  const p = Bun.spawnSync([Bun.which("cargo") ?? "cargo", "run", "-q", "--release", "--manifest-path", "games/evolved/arkpdb/Cargo.toml", "--example", "game_bindings", "--", join(win64, "ShooterGame.pdb"), "--emit", out], { cwd: REPO, stdout: "inherit", stderr: "inherit" });
  if (p.exitCode !== 0) throw new Error("the bindings do not match the game");
  console.log(await exportSymbols(join(out, "ark_symbols.bin"), win64));
  writeFileSync(join(out, NEEDS), `${neededFromGame()}\n`);
}

if (import.meta.main) {
  const templates = templateNames(payloadFiles());
  for (const t of templates) console.log(`BAD  ${t} (a format! template: ark_symbols.bin holds only literal names, write each one out)`);
  if (templates.length) process.exit(1);
  const write = process.argv.includes("--write");
  const game = arkDir() ?? (write && fetchBoxEngine() ? arkDir() : undefined);
  const cargo = Bun.which("cargo");
  if ((!game || !cargo) && write) throw new Error("--write needs cargo and ShooterGame.pdb (set ARK_DIR to the game folder)");
  if (!game || !cargo) {
    console.log(`[symbols] PDB check skipped: ${game ? "cargo not on PATH" : "no ShooterGame.pdb (set ARK_DIR to the game folder)"}`);
    process.exit(0);
  }
  const bin = join(game, "ShooterGame", "Binaries", "Win64");
  if (write) {
    await writeFromGame(bin);
    process.exit(0);
  }
  const p = Bun.spawnSync(
    [cargo, "run", "--quiet", "--profile", "fast", "-p", "arkpdb", "--example", "payload_symbols", "--", bin, relative(REPO, PAYLOAD_SRC)],
    { cwd: REPO, stdout: "inherit", stderr: "inherit" },
  );
  process.exit(p.exitCode ?? 1);
}

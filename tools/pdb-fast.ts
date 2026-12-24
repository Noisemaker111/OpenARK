// `openark pdb <client|server> src|symbols|struct|disasm` through `binary-decompile` (Blood driving
// Ghidra's C++ decompiler: no Java, no kept project) whenever it is installed. Every function here
// returns undefined when it cannot answer (not installed, no exe + PDB on this machine, broken setup,
// too slow), and the caller carries on with the Ghidra / pdbscan path.
//
// `openark-cli` runs this file for those four verbs; OPENARK_BINARY_DECOMPILE=off turns it off.
import { existsSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { resolveArkDir } from "../ark-render/tools/lib/env.ts";

export type FastTarget = "client" | "server";

/** Very large functions can run for minutes; past this the older path gets its turn. */
const LIMIT_S = Number(process.env.OPENARK_BINARY_DECOMPILE_LIMIT_S) || 60;

export function fastBin(): string | undefined {
  const set = process.env.OPENARK_BINARY_DECOMPILE;
  if (set === "off") return;
  return set || Bun.which("binary-decompile", { PATH: process.env.PATH ?? "" }) || undefined;
}

/** The first ARK folder holding both the target's exe and its PDB. */
export function fastImage(target: FastTarget): { exe: string; pdb: string } | undefined {
  const stem = target === "client" ? "ShooterGame" : "ShooterGameServer";
  const dirs = [process.env.ARK_DIR, resolveArkDir(), join(homedir(), ".openark", "ase-dev", "ARK"), "/srv/ark/server"];
  for (const dir of dirs) {
    if (!dir) continue;
    const base = join(dir, "ShooterGame", "Binaries", "Win64", stem);
    if (existsSync(`${base}.exe`) && existsSync(`${base}.pdb`)) return { exe: `${base}.exe`, pdb: `${base}.pdb` };
  }
}

function run(bin: string, args: string[]) {
  // coreutils `timeout` also kills the decompiler process binary-decompile starts.
  const guard = process.platform === "win32" ? null : Bun.which("timeout");
  const p = Bun.spawnSync(guard ? [guard, String(LIMIT_S), bin, ...args] : [bin, ...args], {
    stdout: "pipe", stderr: "pipe", ...(guard ? {} : { timeout: LIMIT_S * 1000 }),
  });
  return { code: p.exitCode ?? 1, out: String(p.stdout), err: String(p.stderr).trim() };
}

/** `0x<address>  name` lines of a "close matches" or "names N addresses" error. */
function candidates(err: string) {
  return [...err.matchAll(/^\s+(0x[0-9a-f]+)\s+(.+)$/gim)].map((m) => ({ address: m[1]!, line: `${m[1]}  ${m[2]}` }));
}

function emit(text: string, out?: string) {
  if (!out) return void process.stdout.write(text);
  writeFileSync(resolve(process.env.OPENARK_CALLER_CWD ?? process.cwd(), out), text);
  console.log(`wrote ${text.split("\n").filter(Boolean).length} lines to ${out}`);
}

/** Pseudo-C of a function; a part of a name lists the matches, like the index reader does. */
export function fastSource(target: FastTarget, query: string, out?: string): number | undefined {
  const bin = fastBin(), image = bin && fastImage(target);
  if (!bin || !image) return;
  const t0 = performance.now();
  const decompile = (names: string[]) => run(bin, ["decompile", image.exe, "--pdb", image.pdb, ...names]);
  let r = decompile([query]);
  if (r.code) {
    const near = candidates(r.err);
    const listed = /no symbol named|names \d+ addresses/.test(r.err);
    if (listed && near.length && near.length <= 3) r = decompile(near.map((c) => c.address));
    else if (listed && near.length) {
      emit(near.map((c) => c.line).join("\n") + "\n", out);
      return 0;
    } else if (listed) {
      console.error(`no function matches ${JSON.stringify(query)} (openark pdb ${target} search ${query} lists symbols)`);
      return 1;
    }
  }
  if (r.code) {
    const why = r.code === 124 ? `no answer in ${LIMIT_S} s (very large function; \`openark pdb ${target} disasm ${query}\` is instant)` : r.err;
    console.error(`binary-decompile: ${why}\ntrying the Ghidra path`);
    return;
  }
  const secs = ((performance.now() - t0) / 1000).toFixed(1);
  emit(`// decompiled from ${image.exe} by binary-decompile in ${secs} s\n${r.out.trimEnd()}\n`, out);
  return 0;
}

/** The binary-decompile arguments for `symbols`/`search`, `struct`/`fields` and `disasm`, or undefined when the request
 *  uses something only pdbscan understands (`--context`, a multi-function disasm count, ...). */
export function fastArgs(verb: string, args: string[], image: { exe: string; pdb: string }): string[] | undefined {
  const [what, flag, n, ...more] = args;
  if (!what || what.startsWith("--") || more.length) return;
  const limit = (name: string, as: string) => flag === undefined ? [] : flag === name && /^\d+$/.test(n ?? "") ? [as, n!] : undefined;
  if (verb === "struct" || verb === "fields") return flag === undefined ? ["struct", image.pdb, what] : undefined;
  if (verb === "symbols" || verb === "search") {
    const tail = limit("--limit", "--limit");
    return tail && ["symbols", image.pdb, "--filter", what, ...tail];
  }
  if (verb === "disasm") {
    const tail = flag === "--count" ? limit("--count", "--count") : limit("--lines", "--count");
    return tail && ["disasm", image.exe, "--pdb", image.pdb, what, ...tail];
  }
}

export function fastQuery(target: FastTarget, verb: string, args: string[], out?: string): number | undefined {
  const bin = fastBin(), image = bin && fastImage(target);
  const argv = image && fastArgs(verb, args, image);
  if (!bin || !image || !argv) return;
  const r = run(bin, argv);
  if (r.code) {
    console.error(`${r.err || `binary-decompile exited ${r.code}`}\ntrying pdbscan`);
    return;
  }
  console.log(`# pdb: ${image.pdb}  (binary-decompile, Windows ${target}: PE RVAs, MSVC layout)`);
  emit(r.out, out);
  return 0;
}

if (import.meta.main) process.exitCode = await (await import("./openark-pdb.ts")).cmdPdb(process.argv.slice(2));
